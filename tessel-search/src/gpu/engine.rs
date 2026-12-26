//! The side of the background process: which text stands where on the card, what a search asks, and
//! what its answer means. It holds no text and never calls the driver. All that touches the card is
//! in cuda.rs, in a child process: a fault of the driver, a call that hangs or a lost card ends
//! that process and no search.
//!
//! The two sides share one section of memory. The card itself writes the answer and its number
//! there, so the child has no part in the way back; the way there is an event. Lines longer than a
//! chunk and the 256 bytes after it can come back as not sure, and PCRE2 then decides them: no
//! length of a line or of a text is a fault.

use std::ffi::c_void;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::answer::{answer, Answer, Asked, Fault, Told, Unsure, DENSE};
use super::automaton::Program;
use super::layout::{Entry, Feed, Pool, Shape, Slot, COMMON, LANES};
use super::vram::{slow, Card, CardTime, Now, MB};
use super::{hash, Side, PTX};

pub type Handle = *mut c_void;

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileMappingW(
        file: Handle,
        security: *const c_void,
        protect: u32,
        high: u32,
        low: u32,
        name: *const u16,
    ) -> Handle;
    fn MapViewOfFile(section: Handle, access: u32, high: u32, low: u32, size: usize) -> Handle;
    fn UnmapViewOfFile(view: Handle) -> i32;
    fn CreateEventW(security: *const c_void, manual: i32, initial: i32, name: *const u16)
        -> Handle;
    fn SetEvent(event: Handle) -> i32;
    fn CreateJobObjectW(security: *const c_void, name: *const u16) -> Handle;
    fn SetInformationJobObject(
        job: Handle,
        class: i32,
        information: *const c_void,
        length: u32,
    ) -> i32;
    fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
    fn CloseHandle(handle: Handle) -> i32;
}

/// The argument with which this executable starts as the child: serve() of cuda.rs runs then.
pub const CHILD: &str = "gpu-child";

/// The word after it, which names this build. An update puts a new file at the path of the
/// background process that runs, and the child would start from that one: with another id it ends
/// at once. The two sides share plain memory, so they must be one program. The version alone does
/// not tell, since two builds between releases have the same, nor do the sizes: two numbers that
/// changed places have them too.
pub fn id() -> String {
    let sources = concat!(
        include_str!("engine.rs"),
        include_str!("cuda.rs"),
        include_str!("layout.rs"),
        include_str!("vram.rs")
    );
    let text = format!("{} {sources} {PTX}", env!("CARGO_PKG_VERSION"));
    format!("{:016x}", hash(&text))
}

/// What the card holds of ours beside the text: the context (66 MB), the kernels and the buffers.
/// Measured.
const BESIDE: u64 = 84 * MB;

/// Sizes of the pool and of the shared memory. Tests use small ones, so that a border stands at
/// almost every byte.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub shape: Shape,
    /// Blocks of the pool at most.
    pub most: u32,
    /// Threads of a thread block.
    pub threads: u32,
    /// Chunks that one launch reads at most: whole thread blocks.
    pub launch: u32,
    /// Chunks that go to the card at once.
    pub stage: u32,
    /// Lines of an answer at most, and those that are not sure.
    pub lines: u32,
    pub open: u32,
    /// Bytes of the kernels, which the child finds where the chunks go later.
    pub ptx: u32,
}

impl Config {
    /// limit: the VRAM that may be ours in all.
    pub fn new(limit: u64) -> Config {
        let shape = Shape {
            chunk: 2048,
            block: 8192,
        };
        Config {
            shape,
            // Under 4 GB, so that a place in the texts is a u32.
            most: (limit.saturating_sub(BESIDE) / (16 * MB)).min(255) as u32,
            threads: 256,
            launch: 40_960,
            stage: 2048,
            lines: 1 << 20,
            open: 1 << 16,
            ptx: PTX.len() as u32,
        }
    }

    /// Chunks of the largest pool, and so of the longest list.
    pub fn chunks(&self) -> usize {
        self.most as usize * self.shape.block as usize
    }

    fn parts(&self) -> [usize; 6] {
        [
            PARAMS,
            self.stage as usize * std::mem::size_of::<Entry>(),
            (self.stage as usize * self.shape.chunk as usize).max(self.ptx as usize + 1),
            self.chunks() * 4,
            self.lines as usize * 4,
            self.open as usize * 4,
        ]
    }

    /// Where a part of the shared memory starts: the parts stand one after the other, each on a
    /// page of its own.
    pub fn at(&self, part: Part) -> usize {
        self.parts()[..part as usize]
            .iter()
            .fold(PAGE, |at, size| at + size.next_multiple_of(PAGE))
    }

    fn size(&self) -> usize {
        self.parts()
            .iter()
            .fold(PAGE, |at, size| at + size.next_multiple_of(PAGE))
    }
}

const PAGE: usize = 4096;
/// Bytes of the parameters of the largest kernel, on whole pages.
const PARAMS: usize = 32 << 10;

/// The parts of the shared memory after its head.
#[derive(Clone, Copy)]
pub enum Part {
    /// The parameters of the launch: the child fills in Common, the program is behind it.
    Params = 0,
    Entries = 1,
    Chunks = 2,
    List = 3,
    Lines = 4,
    Open = 5,
}

/// The start of the shared memory. Each side writes only its own part, on cache lines of its own.
#[repr(C, align(64))]
pub struct Head {
    pub config: Config,
    /// The daemon: the number of its request, then the request.
    pub ask: Apart<AtomicU32>,
    pub request: Request,
    /// The child: the last request that it is done with, and how that went.
    pub done: Apart<AtomicU32>,
    pub report: Report,
    /// The card: the last request that it is done with, how many lines it found and how many it
    /// left open.
    pub flag: Apart<[AtomicU32; 4]>,
}

#[repr(C, align(64))]
pub struct Apart<T>(pub T);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Request {
    pub what: u32,
    pub block: u32,
    /// Chunks to bring to the card.
    pub placed: u32,
    /// Chunks to search: the length of the list. 0: only bring.
    pub chunks: u32,
    /// The list is another one than that of the last search.
    pub listed: u32,
    pub kernel: u32,
    pub shared: u32,
    /// Take the time on the card.
    pub measure: u32,
}

/// What a request asks for.
pub const RUN: u32 = 0;
pub const ADD: u32 = 1;
pub const DROP: u32 = 2;
pub const LOOK: u32 = 3;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Report {
    pub code: u32,
    pub length: u32,
    pub text: [u8; 1024],
    /// The card and the PC as the child last read them.
    pub now: Now,
    /// What does not change of the card.
    pub card: Card,
    /// Time of the last measured search on the card, in microseconds, its chunks and the lines that
    /// it found.
    pub card_us: f32,
    pub card_chunks: u32,
    pub card_lines: u32,
}

/// How a request went.
pub const WELL: u32 = 0;
/// No room on the card, or no permission of the VRAM policy. The child goes on.
pub const REFUSED: u32 = 1;
/// The child ends.
pub const BROKEN: u32 = 2;
/// The child ends, and another one would find the same: no strong card, no driver.
pub const UNFIT: u32 = 3;

/// A view of the shared memory.
pub struct Shared {
    pub at: *mut u8,
}

// SAFETY: each part of it has one writer at a time, which the numbers in the head hand over.
unsafe impl Send for Shared {}

impl Shared {
    /// # Safety
    /// The section must be one that Engine::open made.
    pub unsafe fn of(section: Handle) -> Result<Shared, String> {
        // SAFETY: the caller's.
        let at = unsafe { MapViewOfFile(section, 6, 0, 0, 0) }; // FILE_MAP_READ | FILE_MAP_WRITE
        if at.is_null() {
            return Err(format!(
                "MapViewOfFile: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(Shared { at: at.cast() })
    }

    pub fn head(&self) -> *mut Head {
        self.at.cast()
    }

    pub fn config(&self) -> Config {
        // SAFETY: the head is written before a child knows of the section, and its config never
        // changes.
        unsafe { (*self.head()).config }
    }

    pub fn part(&self, part: Part) -> *mut u8 {
        // SAFETY: the section is as long as the config says.
        unsafe { self.at.add(self.config().at(part)) }
    }

    fn cell(&self, of: impl FnOnce(&Head) -> &AtomicU32) -> &AtomicU32 {
        // SAFETY: only atomic cells of the head are lent as references.
        of(unsafe { &*self.head() })
    }

    pub fn ask(&self) -> &AtomicU32 {
        self.cell(|head| &head.ask.0)
    }

    pub fn done(&self) -> &AtomicU32 {
        self.cell(|head| &head.done.0)
    }

    pub fn flag(&self, word: usize) -> &AtomicU32 {
        self.cell(|head| &head.flag.0[word])
    }

    pub fn size(&self) -> usize {
        self.config().size()
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: the view is ours.
        unsafe { UnmapViewOfFile(self.at.cast()) };
    }
}

struct Owned(Handle);

// SAFETY: a kernel handle may be used from any thread.
unsafe impl Send for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle is ours.
        unsafe { CloseHandle(self.0) };
    }
}

impl Owned {
    fn new(what: &str, handle: Handle) -> Result<Owned, String> {
        if handle.is_null() {
            return Err(format!("{what}: {}", std::io::Error::last_os_error()));
        }
        Ok(Owned(handle))
    }
}

pub struct Engine {
    shared: Shared,
    wake: Owned,
    child: Option<Child>,
    /// Ends the child when its last handle closes, so also when this process ends in any way.
    _job: Option<Owned>,
    config: Config,
    pool: Pool,
    number: u32,
    /// Chunks that wait to be brought to the card, with the next search or when there is no room
    /// for more.
    staged: usize,
    /// A text was freed since they began to wait, so one of them can go to a place that is taken
    /// again.
    reused: bool,
    /// The texts of the last search and the first place of each one in the list of chunks.
    asked: Vec<Slot>,
    firsts: Vec<u32>,
    /// The text of each chunk of that list.
    of_chunk: Vec<u32>,
    known: bool,
    /// Every search is measured when this is 1, one of 32 when it is 32.
    pub measure: u32,
    /// The last measured search was slow. Then each one is measured, so that three in a row take
    /// three and not a hundred.
    doubt: bool,
    /// How long a search may take: RUN_LIMIT. A test on a full PC gives its other side more.
    limit: Duration,
    /// Late or Broken: what ended it.
    ended: Option<Fault>,
}

/// A request that brings chunks or searches: the card needs less than 5 ms, a busy PC sometimes
/// 100.
const RUN_LIMIT: Duration = Duration::from_millis(400);
/// A request in which the driver allocates or frees memory.
const CALL_LIMIT: Duration = Duration::from_secs(5);
/// A look at the card: 0.3 ms, and it allocates nothing. The keeper has the card in its hand for this
/// time, so a child that hangs costs each search PATIENCE until then, and keeps the VRAM.
const LOOK_LIMIT: Duration = Duration::from_secs(1);
/// From the start of the child until the kernels are ready: 1 to 2 s when the driver must compile
/// them first.
const START_LIMIT: Duration = Duration::from_secs(30);

/// The child before this one. One that hangs in the driver keeps its VRAM until it ends, so no other
/// may start beside it.
static LAST: Mutex<Option<Child>> = Mutex::new(None);

impl Engine {
    /// Starts the child and waits until the card is ready, for a second or more: call it on a
    /// thread that nobody waits for. limit: the VRAM that may be ours in all.
    pub fn open(limit: u64) -> Result<Engine, Fault> {
        if let Some(last) = &mut *LAST.lock().unwrap_or_else(PoisonError::into_inner) {
            let start = Instant::now();
            while !matches!(last.try_wait(), Ok(Some(_))) {
                if start.elapsed() > CALL_LIMIT {
                    let why = "the process that had the card before does not end";
                    return Err(Fault::Broken(why.into()));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        Engine::with(Config::new(limit), PTX, |section, wake| {
            let exe = std::env::current_exe().map_err(|error| error.to_string())?;
            spawn(Command::new(exe), section, wake).map(Some)
        })
    }

    /// start: brings the other side to life, a process or for a test a thread.
    pub fn with(
        config: Config,
        ptx: &str,
        start: impl FnOnce(Handle, Handle) -> Result<Option<(Child, Handle)>, String>,
    ) -> Result<Engine, Fault> {
        let broken = Fault::Broken;
        let config = Config {
            ptx: ptx.len() as u32,
            ..config
        };
        let Shape { chunk, block } = config.shape;
        if config.most == 0
            || !chunk.is_power_of_two()
            || !block.is_power_of_two()
            || block % LANES != 0
            || config.lines < DENSE
            // The kernels are compiled for one size of chunk, and with another one they would give
            // a wrong answer.
            || !ptx.lines().next().is_some_and(|line| line.contains(&format!("CHUNK {chunk},")))
        {
            return Err(Fault::Unfit(format!("no pool with {config:?}")));
        }
        let size = config.size() as u64;
        // SAFETY: a section of the page file (the handle -1) and an event, both without a name and
        // not inherited.
        let (section, wake) = unsafe {
            let none = std::ptr::null();
            let section = CreateFileMappingW(
                -1isize as Handle,
                none,
                4,
                (size >> 32) as u32,
                size as u32,
                none.cast(),
            );
            (
                Owned::new("CreateFileMappingW", section).map_err(broken)?,
                Owned::new("CreateEventW", CreateEventW(none, 0, 0, none.cast()))
                    .map_err(broken)?,
            )
        };
        // SAFETY: the section is new, and nobody else has it yet.
        let shared = unsafe {
            let shared = Shared::of(section.0).map_err(broken)?;
            (*shared.head()).config = config;
            std::ptr::copy_nonoverlapping(ptx.as_ptr(), shared.part(Part::Chunks), ptx.len());
            shared
        };
        let started = start(section.0, wake.0).map_err(broken)?;
        let (child, job) =
            started.map_or((None, None), |(child, job)| (Some(child), Some(Owned(job))));
        let mut engine = Engine {
            shared,
            wake,
            child,
            _job: job,
            config,
            pool: Pool::new(config.shape, config.most),
            number: 1,
            staged: 0,
            reused: false,
            asked: Vec::new(),
            firsts: Vec::new(),
            of_chunk: Vec::new(),
            known: false,
            measure: 32,
            doubt: false,
            limit: RUN_LIMIT,
            ended: None,
        };
        // The section stays open until the child has it: it is done with its start as with a first
        // request.
        engine.wait(1, true, START_LIMIT)?;
        Ok(engine)
    }

    fn report(&self) -> Report {
        // SAFETY: the child writes it before it stores the number of the request, which was read.
        unsafe { std::ptr::read_volatile(&raw const (*self.shared.head()).report) }
    }

    /// Waits for the end of a request: by the child, or else by the card itself.
    fn wait(&mut self, number: u32, child: bool, limit: Duration) -> Result<(), Fault> {
        let start = Instant::now();
        let mut turns = 0u32;
        loop {
            if !child && self.shared.flag(0).load(Ordering::Acquire) == number {
                return Ok(());
            }
            if self.shared.done().load(Ordering::Acquire) == number {
                let report = self.report();
                let text =
                    || String::from_utf8_lossy(&report.text[..report.length as usize]).into_owned();
                match report.code {
                    WELL if child => return Ok(()),
                    WELL => {} // the launch is on its way
                    REFUSED => return Err(Fault::Full(text())),
                    UNFIT => return Err(self.end(Fault::Unfit(text()))),
                    _ => return Err(self.end(Fault::Broken(text()))),
                }
            }
            turns += 1;
            if !turns.is_multiple_of(512) {
                std::hint::spin_loop();
                continue;
            }
            let time = start.elapsed();
            if let Some(Ok(Some(status))) = self.child.as_mut().map(Child::try_wait) {
                let why = format!("the process that owns the card ended: {status}");
                return Err(self.end(Fault::Broken(why)));
            }
            if time > limit {
                let why = format!("no answer in {} ms", time.as_millis());
                return Err(self.end(Fault::Late(why)));
            }
            if time > Duration::from_millis(20) {
                std::thread::sleep(Duration::from_millis(1));
            } else if time > Duration::from_millis(1) {
                std::thread::yield_now();
            }
        }
    }

    /// Nothing more can be asked after this: an answer that came late would be taken for that of
    /// the next question.
    fn end(&mut self, fault: Fault) -> Fault {
        self.ended.insert(fault).clone()
    }

    fn ask(&mut self, request: Request, child: bool, limit: Duration) -> Result<(), Fault> {
        if let Some(fault) = &self.ended {
            return Err(fault.clone());
        }
        self.number = self.number.wrapping_add(1).max(1);
        // SAFETY: the child reads the request after its number, and it is done with the one before.
        unsafe {
            std::ptr::write_volatile(&raw mut (*self.shared.head()).request, request);
            self.shared.ask().store(self.number, Ordering::Release);
            SetEvent(self.wake.0);
        }
        self.wait(self.number, child, limit)
    }

    pub fn blocks(&self) -> u32 {
        self.pool.blocks()
    }

    /// Makes the list of chunks, unless it is that of the last search. Err: a slot names nothing.
    fn list(&mut self, wanted: &[Slot]) -> Result<bool, Fault> {
        if self.known && self.asked == wanted {
            return Ok(false);
        }
        self.known = false;
        self.firsts.clear();
        self.of_chunk.clear();
        let list = self.shared.part(Part::List).cast::<u32>();
        let (mut at, most) = (0, self.config.chunks());
        for (text, slot) in wanted.iter().enumerate() {
            let place = self.pool.place(*slot).ok_or(Fault::Stale)?;
            self.firsts.push(at as u32);
            if at + place.chunks as usize > most {
                return Err(Fault::Full(
                    "a text was asked for more than once, and the list has no room".into(),
                ));
            }
            for chunk in place.first..place.first + place.chunks {
                // SAFETY: the list has room for "most" chunks.
                unsafe { list.add(at).write(chunk) };
                at += 1;
            }
            self.of_chunk.resize(at, text as u32);
        }
        self.firsts.push(at as u32);
        self.asked.clear();
        self.asked.extend_from_slice(wanted);
        self.known = true;
        Ok(true)
    }
}

impl Side for Engine {
    fn put(&mut self, text: &[u8]) -> Result<Slot, Fault> {
        let full = |why: &str| Fault::Full(why.to_string());
        let chunks = self.config.shape.chunks(text);
        if chunks > self.config.chunks() {
            return Err(full("the text is longer than the pool"));
        }
        let added = self
            .pool
            .wants(chunks as u32)
            .ok_or_else(|| full("the pool is at its limit"))?;
        for block in added {
            self.ask(
                Request {
                    what: ADD,
                    block,
                    ..Request::default()
                },
                true,
                CALL_LIMIT,
            )?;
            self.pool.add(block);
        }
        if self.reused {
            self.flush()?;
        }
        let (slot, place) = self.pool.take(text).ok_or_else(|| full("no place"))?;
        let size = self.config.shape.chunk as usize;
        let mut feed = Feed::new(text, self.config.shape, place);
        while feed.left() > 0 {
            if self.staged == self.config.stage as usize {
                self.flush()?;
            }
            // SAFETY: both parts have room for "stage" chunks, and the card is done with those
            // before.
            unsafe {
                let chunk = self.shared.part(Part::Chunks).add(self.staged * size);
                let entry = feed.write(std::slice::from_raw_parts_mut(chunk, size));
                self.shared
                    .part(Part::Entries)
                    .cast::<Entry>()
                    .add(self.staged)
                    .write(entry);
            }
            self.staged += 1;
        }
        Ok(slot)
    }

    fn flush(&mut self) -> Result<(), Fault> {
        self.reused = false;
        if self.staged == 0 {
            return Ok(());
        }
        let request = Request {
            placed: self.staged as u32,
            ..Request::default()
        };
        self.staged = 0;
        self.ask(request, false, self.limit)
    }

    fn free(&mut self, slot: Slot) -> bool {
        self.reused = self.reused || self.staged > 0;
        self.known = false;
        self.pool.free(slot)
    }

    fn trim(&mut self) -> Result<u32, Fault> {
        self.flush()?;
        let gone = self.pool.trim();
        for block in &gone {
            self.ask(
                Request {
                    what: DROP,
                    block: *block,
                    ..Request::default()
                },
                true,
                CALL_LIMIT,
            )?;
        }
        Ok(gone.len() as u32)
    }

    fn look(&mut self) -> Result<Now, Fault> {
        self.ask(
            Request {
                what: LOOK,
                ..Request::default()
            },
            true,
            LOOK_LIMIT,
        )?;
        self.doubt = slow(&self.card_time(), self.card().bandwidth);
        Ok(self.report().now)
    }

    fn card_time(&self) -> CardTime {
        let report = self.report();
        CardTime {
            ms: report.card_us / 1000.0,
            bytes: u64::from(report.card_chunks) * u64::from(self.config.shape.chunk),
            lines: report.card_lines.min(self.config.lines),
        }
    }

    fn card(&self) -> Card {
        self.report().card
    }

    fn search(&mut self, program: &Program, wanted: &[Slot]) -> Result<Told, Fault> {
        let listed = self.list(wanted)?;
        let chunks = self.firsts.last().copied().unwrap_or(0);
        if chunks == 0 {
            return Ok(Told::Lines(Answer {
                texts: Vec::new(),
                starts: Vec::new(),
                unsure: Unsure::Some(Vec::new()),
            }));
        }
        // SAFETY: a program is never longer than the parameters of its kernel, and Common stands
        // before it.
        unsafe {
            let params = self.shared.part(Part::Params).add(COMMON).cast::<u32>();
            std::ptr::copy_nonoverlapping(program.params.as_ptr(), params, program.params.len());
        }
        let request = Request {
            what: RUN,
            placed: self.staged as u32,
            chunks,
            listed: u32::from(listed),
            kernel: program.kernel as u32,
            shared: program.shared,
            measure: u32::from(self.doubt || self.number.is_multiple_of(self.measure)),
            block: 0,
        };
        (self.staged, self.reused) = (0, false);
        self.ask(request, false, self.limit)?;
        let (found, open) = (
            self.shared.flag(1).load(Ordering::Relaxed),
            self.shared.flag(2).load(Ordering::Relaxed),
        );
        // With more lines than there is room for the threads stop, wherever they are: the counter
        // goes on, and what they leave open then is no line.
        let whole = found <= self.config.lines;
        let open = if whole { open } else { 0 };
        let to_check = if program.exact {
            open
        } else {
            found.saturating_add(open)
        };
        if to_check > DENSE.min(self.config.open) {
            return Err(Fault::TooMany(to_check));
        }
        // SAFETY: the card wrote so many numbers before the flag that was read.
        let (found, open) = unsafe {
            let part = |part, n| {
                std::slice::from_raw_parts(self.shared.part(part).cast::<u32>(), n as usize)
            };
            (
                part(Part::Lines, found.min(self.config.lines)),
                part(Part::Open, open),
            )
        };
        let chunk = self.config.shape.chunk;
        let length = |text: usize| {
            let place = self.pool.place(wanted[text]);
            place.map_or(0, |place| place.length)
        };
        let told = if found.len() > DENSE as usize {
            let asked = Asked {
                firsts: &self.firsts,
                of_chunk: &self.of_chunk,
                chunk,
            };
            asked.texts(found, open, whole, length)
        } else {
            answer(found, open, &self.firsts, chunk, length).map(|answer| {
                Told::Lines(Answer {
                    unsure: if program.exact {
                        answer.unsure
                    } else {
                        Unsure::All
                    },
                    ..answer
                })
            })
        };
        told.map_err(|place| {
            let why = format!("the card named a line at {place}, which no text has");
            self.end(Fault::Broken(why))
        })
    }
}

/// Starts the child with the numbers of our handles: it copies them for itself, so no other process
/// inherits them. command: this executable. Gives the child and the job that ends it with us.
pub fn spawn(
    mut command: Command,
    section: Handle,
    wake: Handle,
) -> Result<(Child, Handle), String> {
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x0000_8000;

    // JOBOBJECT_EXTENDED_LIMIT_INFORMATION: 144 bytes, LimitFlags at 16.
    let mut limits = [0u64; 18];
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u64 = 0x2000;
    limits[2] = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: a job without a name, and a buffer of the size of its type.
    let job = unsafe {
        let job = Owned::new(
            "CreateJobObjectW",
            CreateJobObjectW(std::ptr::null(), std::ptr::null()),
        )?;
        if SetInformationJobObject(job.0, 9, limits.as_ptr().cast(), 144) == 0 {
            return Err(format!(
                "SetInformationJobObject: {}",
                std::io::Error::last_os_error()
            ));
        }
        job
    };
    let mut child = command
        .args([CHILD, &id()])
        .args([std::process::id() as usize, section as usize, wake as usize].map(|n| n.to_string()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW | ABOVE_NORMAL_PRIORITY_CLASS)
        .spawn()
        .map_err(|error| format!("the process that owns the card did not start: {error}"))?;
    // SAFETY: both handles are open.
    if unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle()) } == 0 {
        let error = std::io::Error::last_os_error();
        let _ = child.kill();
        return Err(format!("AssignProcessToJobObject: {error}"));
    }
    let handle = job.0;
    std::mem::forget(job);
    Ok((child, handle))
}

impl Drop for Engine {
    /// The end of the child gives the VRAM back in about 10 ms.
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // Not waited for: a thread that hangs in the driver would hold us too.
            let _ = child.kill();
            *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some(child);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parts_of_the_shared_memory_do_not_meet() {
        let config = Config::new(512 * MB);
        assert_eq!(config.most, 26);
        assert!(std::mem::size_of::<Head>() <= PAGE);
        for (kernel, _) in super::super::automaton::KERNELS {
            assert!(COMMON + 4 * kernel.words() <= PARAMS);
        }
        let parts = [
            Part::Params,
            Part::Entries,
            Part::Chunks,
            Part::List,
            Part::Lines,
            Part::Open,
        ];
        let mut at = PAGE;
        for (part, size) in parts.into_iter().zip(config.parts()) {
            assert!(config.at(part) >= at && config.at(part).is_multiple_of(PAGE));
            at = config.at(part) + size;
        }
        assert!(config.size() >= at);
        assert_eq!(Config::new(u64::MAX).most, 255);
    }

    /// What the other side does with one request.
    enum Say {
        /// The child is done with it, with this code and text.
        Child(u32, &'static str),
        /// The card is: so many places of lines and of lines that are open. The numbers can be
        /// larger than what it wrote.
        Card(Vec<u32>, Vec<u32>, [u32; 2]),
        Nothing,
    }

    fn lines(found: &[u32], open: &[u32]) -> Say {
        let counts = [found.len() as u32, open.len() as u32];
        Say::Card(found.to_vec(), open.to_vec(), counts)
    }

    /// An engine whose other side is a thread without a card: it answers one request after the
    /// other from the list, the start of the engine first.
    fn engine(says: Vec<Say>) -> Result<Engine, Fault> {
        Engine::with(Config::new(256 * MB), PTX, |section, _| {
            // SAFETY: the section is the one that the engine just made.
            let shared = unsafe { Shared::of(section)? };
            std::thread::spawn(move || {
                let shared = shared;
                for (at, say) in says.into_iter().enumerate() {
                    let number = at as u32 + 1;
                    let start = Instant::now();
                    while number > 1 && shared.ask().load(Ordering::Acquire) != number {
                        if start.elapsed() > Duration::from_secs(20) {
                            return;
                        }
                        std::thread::yield_now();
                    }
                    answer_one(&shared, number, say);
                }
            });
            Ok(None)
        })
    }

    fn answer_one(shared: &Shared, number: u32, say: Say) {
        match say {
            Say::Nothing => {}
            Say::Child(code, text) => {
                // SAFETY: only this thread writes the report, and before the number.
                unsafe {
                    let report = &raw mut (*shared.head()).report;
                    (&raw mut (*report).code).write_volatile(code);
                    (&raw mut (*report).length).write_volatile(text.len() as u32);
                    let to = (&raw mut (*report).text).cast::<u8>();
                    std::ptr::copy_nonoverlapping(text.as_ptr(), to, text.len());
                }
                shared.done().store(number, Ordering::Release);
            }
            Say::Card(found, open, counts) => {
                for (part, places) in [(Part::Lines, &found), (Part::Open, &open)] {
                    // SAFETY: a test gives fewer places than the part has room for.
                    unsafe {
                        let to = shared.part(part).cast::<u32>();
                        std::ptr::copy_nonoverlapping(places.as_ptr(), to, places.len());
                    }
                }
                shared.flag(1).store(counts[0], Ordering::Relaxed);
                shared.flag(2).store(counts[1], Ordering::Relaxed);
                shared.flag(0).store(number, Ordering::Release);
            }
        }
    }

    const START: Say = Say::Child(WELL, "");

    /// The engine with two texts of 3,000 and 100 bytes, and the slots of both.
    fn with_texts(mut says: Vec<Say>) -> (Engine, Vec<Slot>) {
        // The start, the block for the first text, then the test's own.
        says.splice(0..0, [START, Say::Child(WELL, "")]);
        let mut engine = engine(says).expect("an engine");
        engine.limit = Duration::from_secs(20);
        let texts = [vec![b'a'; 3000], vec![b'b'; 100]];
        let slots = texts.map(|text| engine.put(&text).expect("a place"));
        (engine, slots.to_vec())
    }

    fn exact() -> Program {
        let program = Program::new("ab").expect("a program");
        assert!(program.exact);
        program
    }

    /// Matches at least where a letter comes twice: PCRE2 must check each line.
    fn wider() -> Program {
        let program = Program::new(r"(\w)\1").expect("a program");
        assert!(!program.exact);
        program
    }

    #[test]
    fn an_answer_of_the_card_becomes_lines_or_the_texts_that_have_them() {
        // The first text takes the chunks 0 and 1, so the second one starts at 4096.
        let many: Vec<u32> = (0..=DENSE).map(|n| n % 3000).collect();
        let most = Config::new(256 * MB).lines;
        let (mut engine, slots) = with_texts(vec![
            lines(&[4096, 7], &[4100]),
            lines(&[7], &[]),
            lines(&many, &[4195, 5, 4195]),
            Say::Card(
                vec![4096; most as usize],
                vec![9_000_000],
                [most + 9, DENSE + 1],
            ),
        ]);
        let answer = |texts: &[(u32, u32)], starts: &[u32], unsure| {
            Ok(Told::Lines(Answer {
                texts: texts.to_vec(),
                starts: starts.to_vec(),
                unsure,
            }))
        };
        assert_eq!(
            engine.search(&exact(), &slots),
            answer(&[(0, 1), (1, 3)], &[7, 0, 4], Unsure::Some(vec![2]))
        );
        assert_eq!(
            engine.search(&wider(), &slots),
            answer(&[(0, 1)], &[7], Unsure::All)
        );
        let texts = |hit: [bool; 2], unsure: &[(u32, u32)], whole| {
            Ok(Told::Texts {
                hit: hit.to_vec(),
                unsure: unsure.to_vec(),
                whole,
            })
        };
        assert_eq!(
            engine.search(&exact(), &slots),
            texts([true, false], &[(1, 99)], true)
        );
        // The card stopped: its counter says more than it wrote, and the open places are none.
        assert_eq!(
            engine.search(&exact(), &slots),
            texts([false, true], &[], false)
        );
    }

    #[test]
    fn more_lines_than_pcre2_should_check_are_left_to_the_cpu() {
        let (mut engine, slots) = with_texts(vec![
            Say::Card(vec![], vec![], [DENSE, 1]),
            Say::Card(vec![], vec![], [3, DENSE + 1]),
            lines(&[7], &[]),
        ]);
        let many = Err(Fault::TooMany(DENSE + 1));
        assert_eq!(engine.search(&wider(), &slots), many);
        assert_eq!(engine.search(&exact(), &slots), many);
        assert!(engine.search(&exact(), &slots).is_ok());
    }

    #[test]
    fn a_line_that_no_text_has_ends_the_engine() {
        // The second text has 100 bytes, and only newlines after them.
        for (found, open) in [(vec![4196], vec![]), (vec![], vec![6144])] {
            let (mut engine, slots) = with_texts(vec![lines(&found, &open), lines(&[7], &[])]);
            for _ in 0..2 {
                let told = engine.search(&exact(), &slots);
                assert!(matches!(told, Err(Fault::Broken(_))), "{told:?}");
            }
        }
    }

    #[test]
    fn what_the_child_says_becomes_the_fault_of_its_kind() {
        let open = |code| engine(vec![Say::Child(code, "why")]).err();
        assert_eq!(open(REFUSED), Some(Fault::Full("why".into())));
        assert_eq!(open(UNFIT), Some(Fault::Unfit("why".into())));
        assert_eq!(open(BROKEN), Some(Fault::Broken("why".into())));

        // No room for one text is no end of the engine.
        let says = vec![START, Say::Child(REFUSED, "full"), Say::Child(WELL, "")];
        let mut one = engine(says).unwrap();
        assert_eq!(one.put(b"text"), Err(Fault::Full("full".into())));
        assert!(one.put(b"text").is_ok());

        let (mut one, slots) = with_texts(vec![Say::Child(BROKEN, "driver"), lines(&[7], &[])]);
        for _ in 0..2 {
            let told = one.search(&exact(), &slots);
            assert_eq!(told, Err(Fault::Broken("driver".into())));
        }
        assert!(one.free(slots[0]), "what needs no card still goes");
        assert_eq!(one.search(&exact(), &slots), Err(Fault::Stale));
    }

    #[test]
    fn a_child_that_lives_and_says_nothing_is_late_and_stays_so() {
        let (mut engine, slots) = with_texts(vec![Say::Nothing, lines(&[7], &[])]);
        engine.limit = RUN_LIMIT;
        let start = Instant::now();
        let told = engine.search(&exact(), &slots);
        assert!(matches!(told, Err(Fault::Late(_))), "{told:?}");
        assert!(start.elapsed() >= RUN_LIMIT && start.elapsed() < Duration::from_secs(5));
        // Its answer would be taken for that of the next question.
        let start = Instant::now();
        assert_eq!(engine.search(&exact(), &slots), told);
        assert!(start.elapsed() < RUN_LIMIT);
    }

    #[test]
    fn a_child_that_hangs_in_a_look_is_given_up_after_a_moment() {
        let mut engine = engine(vec![START, Say::Nothing]).expect("engine");
        let start = Instant::now();
        let seen = engine.look();
        assert!(matches!(seen, Err(Fault::Late(_))), "{seen:?}");
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "{:?}",
            start.elapsed()
        );
    }

    #[test]
    fn a_child_that_ended_is_broken_and_not_waited_for() {
        let start = Instant::now();
        let opened = Engine::with(Config::new(256 * MB), PTX, |section, wake| {
            // It ends at once, whatever words come after.
            let mut command = Command::new("cmd");
            command.args(["/d", "/c", "exit", "7", "&"]);
            spawn(command, section, wake).map(Some)
        });
        assert!(matches!(opened.err(), Some(Fault::Broken(why)) if why.contains("ended")));
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn kernels_for_another_size_of_chunk_are_refused() {
        let mut config = Config::new(256 * MB);
        config.shape.chunk = 1024;
        let opened = Engine::with(config, PTX, |_, _| panic!("a child was started"));
        assert!(matches!(opened.err(), Some(Fault::Unfit(_))));
    }
}
