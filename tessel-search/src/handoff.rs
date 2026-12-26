//! A client's own pipes in the background process. The client lends the two pipes that its caller
//! made (Claude Code), so a call wakes this process alone, and the answer is written where the
//! caller reads it: nothing goes through the client, and no thread spins. The client only waits
//! on its connection, and works with its pipes itself when this process ends.
//!
//! What was read and has no answer yet stays in a section of memory that both processes hold, so
//! a client whose background process ended asks it again.

use std::ffi::c_void;
use std::fs::File;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::ops::Range;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError, Weak};
use std::time::Duration;

use serde_json::{json, Value};

use crate::serve::Answer;

/// The layout of the section, told in the hello and in the section: a process of another layout
/// leaves the pipes where they are, and each line goes over the connection.
pub const LAYOUT: u64 = 1;
/// What a client sends when its pipes wait in the section. It counts only if they do.
pub const LENT: &str = "TESSEL-SEARCH LENT";
/// The words that end it: the caller closed its pipe, or a request is longer than the section.
pub const OVER: &str = "over";
pub const BACK: &str = "back";

/// The requests of one client that are answered at a time.
const THREADS: usize = 8;
const SIZE: usize = 64 * 1024;
const LOG: usize = SIZE - std::mem::size_of::<Head>();
/// How long a stop waits for the answers that their callers do not read.
pub const STOP_WAIT: Duration = Duration::from_secs(1);
const TURN: Duration = Duration::from_millis(1);

const PAGE_READWRITE: u32 = 4;
const FILE_MAP_WRITE: u32 = 2;
const FILE_TYPE_PIPE: u32 = 3;
const PROCESS_DUP_HANDLE: u32 = 0x40;
const DUPLICATE_SAME_ACCESS: u32 = 2;

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileMappingW(
        file: RawHandle,
        security: *const c_void,
        protect: u32,
        size_high: u32,
        size_low: u32,
        name: *const u16,
    ) -> RawHandle;
    fn MapViewOfFile(
        section: RawHandle,
        access: u32,
        offset_high: u32,
        offset_low: u32,
        size: usize,
    ) -> *mut c_void;
    fn UnmapViewOfFile(view: *const c_void) -> i32;
    fn GetCurrentProcess() -> RawHandle;
    fn OpenProcess(access: u32, inherit: i32, process: u32) -> RawHandle;
    fn DuplicateHandle(
        source_process: RawHandle,
        source: RawHandle,
        target_process: RawHandle,
        target: *mut RawHandle,
        access: u32,
        inherit: i32,
        options: u32,
    ) -> i32;
    fn CancelIoEx(file: RawHandle, overlapped: *const c_void) -> i32;
    fn GetFileType(file: RawHandle) -> u32;
}

#[link(name = "kernelbase", kind = "raw-dylib")]
extern "system" {
    fn CompareObjectHandles(first: RawHandle, second: RawHandle) -> i32;
}

/// The start of the section. The log follows it: what was read from the caller, and zeros in the
/// place of each line that has its answer and of what is free.
#[repr(C)]
struct Head {
    layout: AtomicU64,
    /// The client's process and its two pipes there, or 0.
    client: AtomicU64,
    pipes: [AtomicU64; 2],
    /// How many bytes the client had read before it lent them.
    read: AtomicU32,
    /// Whether an answer is on its way into the caller's pipe.
    writing: AtomicU32,
}

/// The section of one client. Its handle has no name, so only a process that may take handles out
/// of this one, which is a process with every right to it, can lend pipes through it.
pub struct Room {
    head: *mut Head,
    section: OwnedHandle,
}

// SAFETY: the head holds atomics alone, and the log has one user at a time: see log.
unsafe impl Send for Room {}
// SAFETY: as above.
unsafe impl Sync for Room {}

impl Drop for Room {
    fn drop(&mut self) {
        // SAFETY: the view is this value's own, and nothing borrows from it past its life.
        unsafe { UnmapViewOfFile(self.head.cast()) };
    }
}

fn last_error<T>() -> std::io::Result<T> {
    Err(std::io::Error::last_os_error())
}

fn process(id: u64) -> std::io::Result<OwnedHandle> {
    // SAFETY: plain values; a null result is an error, and any other one is a new handle.
    unsafe {
        let process = OpenProcess(PROCESS_DUP_HANDLE, 0, id as u32);
        if process.is_null() {
            return last_error();
        }
        Ok(OwnedHandle::from_raw_handle(process))
    }
}

/// A handle of our own to what a handle of another process names.
fn pulled(process: &OwnedHandle, handle: u64) -> std::io::Result<OwnedHandle> {
    let mut ours: RawHandle = std::ptr::null_mut();
    // SAFETY: the process handle is open, and the result is a new handle that nobody else owns.
    unsafe {
        let copied = DuplicateHandle(
            process.as_raw_handle(),
            handle as RawHandle,
            GetCurrentProcess(),
            &mut ours,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        );
        if copied == 0 {
            return last_error();
        }
        Ok(OwnedHandle::from_raw_handle(ours))
    }
}

impl Room {
    /// A new section, in the background process.
    pub fn new() -> std::io::Result<Room> {
        // SAFETY: a section of the page file (the handle -1), which starts as zeros.
        let room = unsafe {
            let section = CreateFileMappingW(
                -1isize as RawHandle,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                SIZE as u32,
                std::ptr::null(),
            );
            if section.is_null() {
                return last_error();
            }
            Room::view(OwnedHandle::from_raw_handle(section))?
        };
        room.head().layout.store(LAYOUT, Ordering::Release);
        Ok(room)
    }

    fn view(section: OwnedHandle) -> std::io::Result<Room> {
        // SAFETY: a new view of the whole section; the call fails when the section is shorter or
        // the handle is none of a section.
        let view = unsafe { MapViewOfFile(section.as_raw_handle(), FILE_MAP_WRITE, 0, 0, SIZE) };
        if view.is_null() {
            return last_error();
        }
        Ok(Room {
            head: view.cast(),
            section,
        })
    }

    /// Where a client finds it, for the greeting.
    pub fn place(&self) -> Value {
        json!({ "process": std::process::id(), "section": self.section.as_raw_handle() as u64 })
    }

    /// The section that a greeting offers, in the client.
    pub fn at(place: &Value) -> std::io::Result<Room> {
        if let Some(error) = place.as_str() {
            return Err(std::io::Error::other(error));
        }
        let number = |name: &str| place[name].as_u64().unwrap_or(0);
        let room = Room::view(pulled(&process(number("process"))?, number("section"))?)?;
        if room.head().layout.load(Ordering::Acquire) != LAYOUT {
            return Err(std::io::Error::other("the section is not one of its own"));
        }
        Ok(room)
    }

    fn head(&self) -> &Head {
        // SAFETY: the view is as long as SIZE and lives as long as self; every bit pattern is a
        // valid Head, and all of it is atomic.
        unsafe { &*self.head }
    }

    /// The log. One thread uses a part of it at a time: the one with the lock on the input for
    /// what it reads, the one that answers a line for that line, and the client only while the
    /// background process has none of its pipes.
    fn log(&self) -> *mut u8 {
        // SAFETY: the log starts right after the head, inside the view.
        unsafe { self.head.add(1).cast() }
    }

    fn read(&self, part: Range<usize>) -> Vec<u8> {
        debug_assert!(part.end <= LOG);
        // SAFETY: inside the log, and this caller's own part.
        unsafe { std::slice::from_raw_parts(self.log().add(part.start), part.len()) }.to_vec()
    }

    /// Marks a line as answered.
    fn blank(&self, line: Range<usize>) {
        debug_assert!(line.end <= LOG);
        // SAFETY: inside the log, and this caller's own line.
        unsafe { std::ptr::write_bytes(self.log().add(line.start), 0, line.len()) };
    }

    /// Puts our own pipes and what was already read from them in the section, in the client. False
    /// when they are no two pipes, or what was read does not fit.
    pub fn lend(&self, read: &[u8]) -> bool {
        let pipes = [
            std::io::stdin().as_raw_handle(),
            std::io::stdout().as_raw_handle(),
        ];
        // A pipe that waits for a request on one side cannot take an answer on the other, when
        // both are the same one.
        // SAFETY: the standard handles of this process; one that is not valid only fails the call.
        let two = unsafe {
            pipes
                .iter()
                .all(|pipe| GetFileType(*pipe) == FILE_TYPE_PIPE)
                && CompareObjectHandles(pipes[0], pipes[1]) == 0
        };
        two && read.len() < LOG && {
            self.put(std::process::id(), pipes, read);
            true
        }
    }

    fn put(&self, client: u32, pipes: [RawHandle; 2], read: &[u8]) {
        let head = self.head();
        // SAFETY: it fits, and the background process has none of the pipes now.
        unsafe { std::ptr::copy_nonoverlapping(read.as_ptr(), self.log(), read.len()) };
        head.read.store(read.len() as u32, Ordering::Relaxed);
        for (place, pipe) in head.pipes.iter().zip(pipes) {
            place.store(pipe as u64, Ordering::Relaxed);
        }
        head.client.store(client.into(), Ordering::Release);
    }

    /// What was read and has no answer, in the client once it has its pipes back, and whether an
    /// answer was cut while it was written. The whole log is asked: the last bytes can be there
    /// before anything counts them, when that process was killed.
    pub fn unanswered(&self) -> (Vec<u8>, bool) {
        let head = self.head();
        head.client.store(0, Ordering::Relaxed);
        let mut read = self.read(0..LOG);
        read.retain(|byte| *byte != 0);
        self.blank(0..LOG);
        (read, head.writing.swap(0, Ordering::Acquire) == 1)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The lock, once the call that keeps it on this end of a pipe is cancelled; None after `wait`.
fn reclaimed<'a, T>(
    mutex: &'a Mutex<T>,
    end: Option<&File>,
    wait: Duration,
) -> Option<MutexGuard<'a, T>> {
    let started = std::time::Instant::now();
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) if started.elapsed() > wait => return None,
            Err(TryLockError::WouldBlock) => {}
        }
        if let Some(end) = end {
            // SAFETY: the handle is open; this ends the calls on that pipe and no other one, so
            // never a read of a file that a search makes.
            unsafe { CancelIoEx(end.as_raw_handle(), std::ptr::null()) };
        }
        std::thread::sleep(TURN);
    }
}

struct Input {
    pipe: File,
    /// The bytes of the log that threads took, and the bytes that were read.
    taken: usize,
    end: usize,
}

/// The pipes of one client and the threads that answer on them.
pub struct Pipes {
    answer: Arc<Answer>,
    room: Arc<Room>,
    link: TcpStream,
    /// Nothing more is read.
    ended: AtomicBool,
    /// A thread panicked, so the client gets its pipes back with what was not answered.
    broken: AtomicBool,
    /// The lines that were taken and have no answer yet.
    open: AtomicUsize,
    /// The thread that reads holds it, and the next one waits for it.
    input: Mutex<Option<Input>>,
    output: Mutex<Option<File>>,
    /// Handles of their own to both pipes, to cancel a call that waits on one of them.
    ends: Mutex<Option<[File; 2]>>,
}

/// Ends the work on the pipes when the connection is gone, and with it the client.
pub struct Loan(Arc<Pipes>);

impl Drop for Loan {
    fn drop(&mut self) {
        self.0.close();
    }
}

impl Loan {
    /// Takes the pipes that wait in the section and answers on them; None when there are none.
    pub fn take(
        room: &Arc<Room>,
        answer: &Arc<Answer>,
        link: &TcpStream,
    ) -> Option<std::io::Result<Loan>> {
        let head = room.head();
        let client = match head.client.swap(0, Ordering::Acquire) {
            0 => return None,
            client => client,
        };
        let pipe = |at: usize| {
            let client = process(client)?;
            pulled(&client, head.pipes[at].load(Ordering::Relaxed)).map(File::from)
        };
        Some((|| {
            let pipes = Arc::new(Pipes {
                answer: Arc::clone(answer),
                room: Arc::clone(room),
                link: link.try_clone()?,
                ended: AtomicBool::new(false),
                broken: AtomicBool::new(false),
                open: AtomicUsize::new(0),
                input: Mutex::new(Some(Input {
                    pipe: pipe(0)?,
                    taken: 0,
                    end: (head.read.load(Ordering::Relaxed) as usize).min(LOG),
                })),
                output: Mutex::new(Some(pipe(1)?)),
                ends: Mutex::new(Some([pipe(0)?, pipe(1)?])),
            });
            let loan = Loan(Arc::clone(&pipes));
            for _ in 0..THREADS {
                let pipes = Arc::clone(&pipes);
                std::thread::Builder::new().spawn(move || pipes.work())?;
            }
            Ok(loan)
        })())
    }

    pub fn pipes(&self) -> Weak<Pipes> {
        Arc::downgrade(&self.0)
    }
}

/// Gives the client its pipes back when a thread panics: it asks again, and tells a second failure.
struct Fuse<'a>(&'a Pipes);

impl Drop for Fuse<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.close();
            // The client reads its pipes again once it sees this end.
            let _ = self.0.link.shutdown(Shutdown::Both);
        }
    }
}

/// Counts a line as done, a panic included: the end of the pipes waits for each line.
struct Open<'a>(&'a Pipes);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            // First, so that the log is not emptied: the client asks this line again.
            self.0.broken.store(true, Ordering::Release);
            self.0.ended.store(true, Ordering::Release);
        }
        self.0.open.fetch_sub(1, Ordering::Release);
    }
}

impl Pipes {
    fn work(&self) {
        let _fuse = Fuse(self);
        let mut answer = Vec::new();
        while let Some(line) = self.next() {
            let _open = Open(self);
            let request = self.room.read(line.clone());
            let request = String::from_utf8_lossy(&request);
            // Less its end, which the place in the error of a bad request counts.
            let request = request.lines().next().unwrap_or("");
            answer.clear();
            if (self.answer)(request, &mut answer) {
                answer.push(b'\n');
                self.write(&answer, line);
            } else {
                self.room.blank(line);
            }
        }
    }

    /// The place of the next request in the log; None when there is no more for this thread.
    fn next(&self) -> Option<Range<usize>> {
        let mut input = lock(&self.input);
        loop {
            let Input { pipe, taken, end } = input.as_mut()?;
            // Asked after each read: what a read brought is in the log before the pipes go.
            if self.ended.load(Ordering::Acquire) {
                return None;
            }
            // SAFETY: what is read and not taken belongs to the holder of the lock.
            let fresh =
                unsafe { std::slice::from_raw_parts(self.room.log().add(*taken), *end - *taken) };
            if let Some(length) = memchr::memchr(b'\n', fresh) {
                let line = *taken..*taken + length + 1;
                let empty = fresh[..length].trim_ascii().is_empty();
                *taken = line.end;
                if empty {
                    self.room.blank(line);
                    continue;
                }
                self.open.fetch_add(1, Ordering::Relaxed);
                return Some(line);
            }
            let answered = self.open.load(Ordering::Acquire) == 0;
            if fresh.is_empty() && answered && !self.ended.load(Ordering::Acquire) {
                (*taken, *end) = (0, 0);
            }
            if *end == LOG {
                self.finish(BACK);
                return None;
            }
            // SAFETY: the rest of the log is free, and belongs to the holder of the lock.
            let free =
                unsafe { std::slice::from_raw_parts_mut(self.room.log().add(*end), LOG - *end) };
            // To read nothing waits for the caller and takes nothing: a process that is killed while
            // it waits loses no byte, and what the next call takes is in the log when it returns.
            let waited = pipe.read(&mut free[..0]);
            match waited.and_then(|_| pipe.read(free)) {
                Ok(0) | Err(_) if self.ended.load(Ordering::Acquire) => return None,
                // The last line may have no line end.
                Ok(0) | Err(_) if *taken < *end => {
                    let line = *taken..*end;
                    *taken = *end;
                    self.open.fetch_add(1, Ordering::Relaxed);
                    return Some(line);
                }
                Ok(0) | Err(_) => {
                    self.finish(OVER);
                    return None;
                }
                Ok(read) => *end += read,
            }
        }
    }

    /// Tells the client that this is over, after the last answer. The caller holds the input.
    fn finish(&self, word: &str) {
        self.ended.store(true, Ordering::Release);
        while self.open.load(Ordering::Acquire) > 0 {
            std::thread::sleep(TURN);
        }
        if !self.broken.load(Ordering::Acquire) {
            self.tell(word);
        }
    }

    fn tell(&self, word: &str) {
        // A client that is gone needs no word, and its connection ends the rest.
        let _ = (&self.link).write_all(format!("{word}\n").as_bytes());
    }

    fn write(&self, answer: &[u8], line: Range<usize>) {
        let mut output = lock(&self.output);
        let Some(pipe) = output.as_mut() else {
            return;
        };
        let writing = &self.room.head().writing;
        writing.store(1, Ordering::Release);
        let written = pipe.write_all(answer);
        if written.is_err() && self.broken.load(Ordering::Acquire) {
            // `close` ended this write, and not the caller: the client asks the line again.
            *output = None;
            return;
        }
        self.room.blank(line);
        writing.store(0, Ordering::Release);
        if written.is_err() {
            // The caller reads no more.
            *output = None;
            self.tell(OVER);
        }
    }

    /// Closes every handle to the client's pipes: the caller waits for the last one of its output.
    fn close(&self) {
        self.ended.store(true, Ordering::Release);
        let mut ends = lock(&self.ends);
        let Some([input, output]) = ends.take() else {
            return;
        };
        if let Some(mut open) = reclaimed(&self.output, Some(&output), Duration::MAX) {
            *open = None;
        }
        drop(output);
        if let Some(mut open) = reclaimed(&self.input, Some(&input), Duration::MAX) {
            *open = None;
        }
    }

    /// Before this process ends: nothing more is read, and an answer on its way is written whole.
    pub fn stop(&self, wait: Duration) {
        self.ended.store(true, Ordering::Release);
        // One that closes at this moment waits for its last search, which can be long. It has no client
        // any more, or one that has its lines in the log.
        let Ok(ends) = self.ends.try_lock() else {
            return;
        };
        let input = ends.as_ref().map(|[input, _]| input);
        std::mem::forget(reclaimed(&self.input, input, wait));
        std::mem::forget(reclaimed(&self.output, None, wait));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{pipe, BufRead, BufReader, PipeReader, PipeWriter};
    use std::net::TcpListener;
    use std::sync::mpsc;

    /// A caller with its two pipes, and the client between it and the background process.
    struct Session {
        requests: Option<PipeWriter>,
        answers: BufReader<PipeReader>,
        link: BufReader<TcpStream>,
        client: Room,
        loan: Option<Loan>,
        /// The client's own handles.
        ends: Option<(PipeReader, PipeWriter)>,
    }

    impl Session {
        fn new(answer: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> Session {
            let (input, requests) = pipe().expect("pipe");
            let (answers, output) = pipe().expect("pipe");
            let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
            let link = TcpStream::connect(listener.local_addr().expect("address")).expect("link");
            let (daemon, _) = listener.accept().expect("client");
            let room = Arc::new(Room::new().expect("section"));
            let client = Room::at(&room.place()).expect("the same section");
            let answer: Arc<Answer> = Arc::new(move |line, out| {
                let text = answer(line);
                out.extend(text.iter().flat_map(|text| text.bytes()));
                text.is_some()
            });
            assert!(
                Loan::take(&room, &answer, &daemon).is_none(),
                "no pipes yet"
            );
            let pipes = [input.as_raw_handle(), output.as_raw_handle()];
            client.put(std::process::id(), pipes, b"");
            let loan = Loan::take(&room, &answer, &daemon)
                .expect("pipes")
                .expect("loan");
            Session {
                requests: Some(requests),
                answers: BufReader::new(answers),
                link: BufReader::new(link),
                client,
                loan: Some(loan),
                ends: Some((input, output)),
            }
        }

        fn send(&mut self, text: &str) {
            let requests = self.requests.as_mut().expect("open");
            requests.write_all(text.as_bytes()).expect("request");
        }

        fn answer(&mut self) -> String {
            let mut line = String::new();
            self.answers.read_line(&mut line).expect("answer");
            line
        }

        fn word(&mut self) -> String {
            let mut word = String::new();
            self.link.read_line(&mut word).expect("word");
            word.trim_end().to_string()
        }
    }

    fn echo(line: &str) -> Option<String> {
        (!line.starts_with("note")).then(|| format!("\"{line}\""))
    }

    #[test]
    fn requests_are_answered_on_the_callers_own_pipes_until_it_closes_them() {
        let mut session = Session::new(echo);
        session.send("one\n");
        assert_eq!(session.answer(), "\"one\"\n");
        session.send("\n  \r\nnote\n tw");
        std::thread::sleep(Duration::from_millis(20));
        session.send("o \r\nlast");
        assert_eq!(session.answer(), "\" two \"\n");
        session.requests = None;
        assert_eq!(session.answer(), "\"last\"\n");
        assert_eq!(session.word(), OVER);
        // The caller waits for the last handle of its output.
        session.loan = None;
        session.ends = None;
        assert_eq!(session.answer(), "");
    }

    #[test]
    fn a_slow_request_holds_up_no_other_one() {
        let (fast, told) = mpsc::channel::<()>();
        let (fast, told) = (Mutex::new(fast), Mutex::new(told));
        let mut session = Session::new(move |line| {
            match line.trim_end() {
                "slow" => lock(&told).recv().expect("the other one ends first"),
                _ => lock(&fast).send(()).expect("the slow one waits"),
            }
            echo(line)
        });
        session.send("slow\nfast\n");
        let mut answers = [session.answer(), session.answer()];
        answers.sort();
        assert_eq!(answers, ["\"fast\"\n", "\"slow\"\n"]);
    }

    #[test]
    fn a_client_whose_background_process_ends_has_what_was_not_answered() {
        let (release, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let mut session = Session::new(move |line| {
            if line.starts_with("held") {
                let _ = lock(&held).recv();
            }
            echo(line)
        });
        session.send("first\nheld\nsecond\nha");
        let mut answers = [session.answer(), session.answer()];
        answers.sort();
        assert_eq!(answers, ["\"first\"\n", "\"second\"\n"]);
        let pipes = Arc::clone(&session.loan.as_ref().expect("loan").0);
        pipes.stop(STOP_WAIT);
        let (read, torn) = session.client.unanswered();
        assert_eq!(String::from_utf8(read).expect("text"), "held\nha");
        assert!(!torn);
        // The process would be gone now. What comes next stays in the pipe, for the client.
        session.send("lf\n");
        let mut rest = [0; 3];
        let ends = session.ends.as_mut().expect("ends");
        ends.0.read_exact(&mut rest).expect("rest");
        assert_eq!(&rest, b"lf\n");
        drop(release);
        // stop keeps its locks, as a process that ends does, so nothing can close the loan.
        std::mem::forget(session.loan.take());
    }

    #[test]
    fn a_request_longer_than_the_section_goes_back_to_the_client() {
        let mut session = Session::new(echo);
        let long = "x".repeat(LOG);
        session.send("one\n");
        assert_eq!(session.answer(), "\"one\"\n");
        session.send(&long);
        assert_eq!(session.word(), BACK);
        let (mut read, torn) = session.client.unanswered();
        // Less than all of it where the place of the first line was not free yet.
        let left = long.len() - read.len();
        let ends = session.ends.as_mut().expect("ends");
        (&mut ends.0)
            .take(left as u64)
            .read_to_end(&mut read)
            .expect("rest");
        assert!(read == long.as_bytes() && !torn);
    }

    #[test]
    fn a_panic_gives_the_pipes_back_with_the_request() {
        let mut session = Session::new(|line| panic!("planned: {line}"));
        session.send("bad\n");
        assert_eq!(session.word(), "", "the link ends");
        assert_eq!(session.client.unanswered().0, b"bad\n");
        // No handle is left with the background process, though its connection is not dropped yet.
        session.ends = None;
        assert_eq!(session.answer(), "");
    }

    #[test]
    fn a_panic_while_the_caller_closes_gives_the_request_back_too() {
        let (release, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let mut session = Session::new(move |line| {
            let _ = lock(&held).recv();
            panic!("planned: {line}")
        });
        session.send("bad\n");
        session.requests = None;
        std::thread::sleep(Duration::from_millis(20));
        drop(release);
        assert_eq!(session.word(), "");
        assert_eq!(session.client.unanswered().0, b"bad\n");
    }

    #[test]
    fn a_section_of_another_layout_or_of_nobody_is_refused() {
        let room = Room::new().expect("section");
        room.head().layout.store(LAYOUT + 1, Ordering::Relaxed);
        assert!(Room::at(&room.place()).is_err());
        assert!(Room::at(&json!({ "process": std::process::id(), "section": 0 })).is_err());
        assert!(Room::at(&json!({})).is_err());
        let told = Room::at(&json!("no memory")).err().expect("an error");
        assert_eq!(told.to_string(), "no memory");
    }

    #[test]
    fn a_second_loan_outlives_the_end_of_the_first() {
        let (input, mut requests) = pipe().expect("pipe");
        let (answers, output) = pipe().expect("pipe");
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let link = TcpStream::connect(listener.local_addr().expect("address")).expect("link");
        let (daemon, _) = listener.accept().expect("client");
        let room = Arc::new(Room::new().expect("section"));
        let client = Room::at(&room.place()).expect("the same section");
        let answer: Arc<Answer> = Arc::new(|line, out| {
            out.extend(line.as_bytes());
            true
        });
        let pipes = [input.as_raw_handle(), output.as_raw_handle()];
        let mut words = BufReader::new(link);
        let mut answers = BufReader::new(answers);
        client.put(std::process::id(), pipes, "x".repeat(LOG).as_bytes());
        let first = Loan::take(&room, &answer, &daemon)
            .expect("pipes")
            .expect("loan");
        let mut word = String::new();
        words.read_line(&mut word).expect("word");
        assert_eq!(word.trim_end(), BACK);
        client.unanswered();
        // The thread that gave the pipes back, and is not off its lock yet.
        let old = Arc::clone(&first.0);
        let (held, holds) = mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _guard = lock(&old.input);
            held.send(()).expect("told");
            std::thread::sleep(Duration::from_millis(30));
        });
        holds.recv().expect("held");
        client.put(std::process::id(), pipes, b"");
        // First, as `answer_client` does it: its end stops every read of this process on the pipe.
        drop(first);
        let _second = Loan::take(&room, &answer, &daemon)
            .expect("pipes")
            .expect("loan");
        holder.join().expect("holder");
        requests.write_all(b"still there\n").expect("request");
        words
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(500)))
            .expect("limit");
        word.clear();
        let told = words.read_line(&mut word);
        assert!(
            told.is_err(),
            "the client was told {word:?}, though its caller closed nothing"
        );
        let mut line = String::new();
        answers.read_line(&mut line).expect("answer");
        assert_eq!(line, "still there\n");
    }

    #[test]
    fn a_client_that_cannot_be_opened_keeps_its_line() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let link = TcpStream::connect(listener.local_addr().expect("address")).expect("link");
        let room = Arc::new(Room::new().expect("section"));
        let client = Room::at(&room.place()).expect("the same section");
        let answer: Arc<Answer> = Arc::new(|_, _| true);
        // One of more rights (the system), and one that is not there.
        for process in [4, 0x7fff_fff0] {
            client.put(process, [std::ptr::null_mut(); 2], b"kept\n");
            let taken = Loan::take(&room, &answer, &link).expect("pipes");
            assert!(taken.is_err());
            assert_eq!(client.unanswered(), (b"kept\n".to_vec(), false));
        }
    }

    #[test]
    fn a_panic_leaves_the_answer_that_waits_for_its_reader_to_the_client() {
        let mut session = Session::new(|line| {
            if line == "bad" {
                std::thread::sleep(Duration::from_millis(100));
                panic!("planned");
            }
            Some("y".repeat(1 << 20))
        });
        session.send("big\nbad\n");
        let word = session.word();
        let (read, torn) = session.client.unanswered();
        assert_eq!(
            (
                word.as_str(),
                String::from_utf8(read).expect("text").as_str(),
                torn
            ),
            ("", "big\nbad\n", true)
        );
    }
}
