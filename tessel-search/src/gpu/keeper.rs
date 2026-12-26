//! The card in the life of the background process: when it is loaded, which texts stand on it, who
//! may ask it, and when it goes.
//!
//! One thread, the keeper, does all that takes time: it opens the card at the first search that
//! wants it, brings the texts there, and looks at the VRAM policy (vram.rs) twice a second while
//! the card is loaded. The thread of a search asks the card itself. It never waits for the keeper,
//! and for another search only PATIENCE; without an answer from the card the CPU has the whole
//! question.
//!
//! It is off until the user says "tessel-search gpu on". The word stands in the switch file, which
//! also protects from a fault that takes the whole PC down: while the card is opened it says
//! "starting", and a process that finds that word there leaves the card alone.
//!
//! Order of the locks: the card, then the texts or the state. Nobody waits for the card with one of
//! these two in hand.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};
use std::thread::Thread;
use std::time::{Duration, Instant};

use super::answer::{Fault, Told};
use super::automaton::Program;
use super::layout::Slot;
use super::vram::{
    after, decide, may_open, resting, slow, Card, CardTime, Now, Order, Past, Why, MB,
};
use super::Side;
use crate::search::compile;
use crate::texts::{self, Kept};

/// All the VRAM that may be ours. It holds the texts of texts.rs; the policy can allow less.
const LIMIT: u64 = 512 * MB;
/// How often the policy is asked while the card is loaded.
const LOOK: Duration = Duration::from_millis(500);
/// How long a search waits for the one before it. That one holds the card for about 1 ms, and the
/// CPU needs 1 to 300 ms for a question that came here.
const PATIENCE: Duration = Duration::from_millis(8);
/// The wait after the policy gave no room: nothing was wrong, so it is no drop, and nothing
/// doubles.
const AGAIN: u64 = 60_000;
/// How many texts go to the card in one turn while searches wait for it.
const TURN: usize = 256;
const NEVER: u64 = u64::MAX;

/// A reason to give cpu(): so little text that the CPU is faster. The status does not count it
/// among the questions that the card gave back.
pub const FEW: &str = "few";
/// What ask() says where the card found more lines than PCRE2 may check after it.
pub const MANY: &str = "too many lines to check";
const CARD: &str = "card";

pub struct Status {
    /// ready, starting, waiting (it loads at the next search with much text), resting (not before
    /// some time), stopped (not before "gpu on") or off.
    pub state: &'static str,
    pub text: String,
}

impl Status {
    fn of(state: &'static str, text: &str) -> Status {
        Status {
            state,
            text: format!("GPU search: {text}"),
        }
    }
}

// -------------------------------------------------------------------------------------- the switch

/// What the switch file says.
#[derive(Clone, Debug, PartialEq)]
pub enum Switch {
    On,
    /// The process that opened the card ended before it was done.
    Starting,
    /// And why, when it was not the user.
    Off(String),
}

impl Switch {
    /// The first word counts. Without a file, and with any other word, the card is off.
    pub fn parse(text: &str) -> Switch {
        let text = text.trim();
        let (word, why) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        match word {
            "on" => Switch::On,
            "starting" => Switch::Starting,
            _ => Switch::Off(why.trim().to_string()),
        }
    }

    fn read(file: &Path) -> Switch {
        Switch::parse(&std::fs::read_to_string(file).unwrap_or_default())
    }

    /// On the disk when this returns, not only in the memory of Windows: it must outlive a fault of
    /// the whole PC.
    fn write(&self, file: &Path) -> Result<(), String> {
        let text = match self {
            Switch::On => "on\n".to_string(),
            Switch::Starting => "starting\n".to_string(),
            Switch::Off(why) => format!("off {}\n", why.replace(['\r', '\n'], " ")),
        };
        let write = || {
            if let Some(folder) = file.parent() {
                std::fs::create_dir_all(folder)?;
            }
            let mut file = std::fs::File::create(file)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()
        };
        write().map_err(|error| format!("could not write {}: {error}", file.display()))
    }

    /// The status of a process that has nothing loaded and tries nothing.
    fn status(&self) -> Status {
        match self {
            Switch::On => Status::of("waiting", "on, it loads at the next search of much text"),
            Switch::Starting => Status::of(
                "stopped",
                "stopped: the last start of the card did not come to its end. \"gpu on\" tries again",
            ),
            Switch::Off(why) if why.is_empty() => Status::of("off", "off"),
            Switch::Off(why) => Status::of("stopped", &format!("stopped: {why}")),
        }
    }
}

/// "off" and "status" when no background process runs: nothing is loaded then, so the file is all
/// there is.
pub fn without_process(file: &Path, word: &str) -> Result<Status, String> {
    if word == "off" {
        Switch::Off(String::new()).write(file)?;
    }
    Ok(Switch::read(file).status())
}

// -------------------------------------------------------------------------------------- the keeper

/// How far the keeper is with a card that is not loaded.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Rest,
    /// A search or the user wants the card.
    Wanted,
    /// It is being opened, and the switch file says "starting".
    Opening,
    /// The process ends: nothing more is opened.
    Left,
}

struct State {
    file: PathBuf,
    /// On, also while the file says "starting" because of us.
    switch: Switch,
    phase: Phase,
    past: Past,
    /// Why the card went the last time, or was not opened.
    why: String,
    /// What a search met that the keeper must carry out.
    fault: Option<(Why, String)>,
    last_fault: Option<String>,
    /// The last measured time that was looked at.
    timed: CardTime,
    /// The last reading.
    seen: Option<(Card, Now)>,
}

impl State {
    /// Writes the switch, or remembers why that failed. false: it failed.
    fn write(&mut self, switch: &Switch) -> bool {
        let written = switch.write(&self.file);
        if let Err(why) = &written {
            self.last_fault = Some(why.clone());
        }
        written.is_ok()
    }
}

type Open = Box<dyn Fn() -> Result<Box<dyn Side>, Fault> + Send + Sync>;
/// Milliseconds on a clock that only goes forward.
type Clock = Box<dyn Fn() -> u64 + Send + Sync>;

pub struct Keeper {
    open: Open,
    clock: Clock,
    card: Mutex<Option<Box<dyn Side>>>,
    /// A search may ask the card.
    ready: AtomicBool,
    /// From when on a search that finds no card wakes the keeper to load it.
    next: AtomicU64,
    /// When a search last had the card.
    used: AtomicU64,
    /// How often the card was late since its last answer to a search.
    late: AtomicU32,
    state: Mutex<State>,
    /// Who answered the searches, and why. Not in the state, which is held while the switch file
    /// goes to the disk: each search counts itself.
    counts: Mutex<BTreeMap<&'static str, u64>>,
    thread: OnceLock<Thread>,
}

impl Keeper {
    fn new(file: PathBuf, open: Open, clock: Clock) -> Keeper {
        let switch = Switch::read(&file);
        Keeper {
            open,
            clock,
            card: Mutex::new(None),
            ready: AtomicBool::new(false),
            next: AtomicU64::new(if switch == Switch::On { 0 } else { NEVER }),
            used: AtomicU64::new(0),
            late: AtomicU32::new(0),
            state: Mutex::new(State {
                file,
                switch,
                phase: Phase::Rest,
                past: Past::default(),
                why: String::new(),
                fault: None,
                last_fault: None,
                timed: CardTime::default(),
                seen: None,
            }),
            counts: Mutex::default(),
            thread: OnceLock::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn counts(&self) -> MutexGuard<'_, BTreeMap<&'static str, u64>> {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wake(&self) {
        if let Some(thread) = self.thread.get() {
            thread.unpark();
        }
    }

    // ------------------------------------------------------------------------ the side of a search

    fn ready(&self) -> bool {
        if self.ready.load(Ordering::Acquire) {
            return true;
        }
        let next = self.next.load(Ordering::Relaxed);
        if next != NEVER && (self.clock)() >= next {
            // Only the first of many searches wakes the keeper.
            let order = Ordering::Relaxed;
            if self
                .next
                .compare_exchange(next, NEVER, order, order)
                .is_ok()
            {
                let mut state = self.state();
                // The user can have said "off" since then.
                if state.switch == Switch::On && state.phase == Phase::Rest {
                    state.phase = Phase::Wanted;
                    self.wake();
                }
            }
        }
        false
    }

    fn cpu(&self, why: &'static str) {
        *self.counts().entry(why).or_default() += 1;
    }

    fn ask(&self, pattern: &str, wanted: &[Slot]) -> Result<Told, &'static str> {
        let told = self.search(pattern, wanted);
        self.cpu(told.as_ref().err().copied().unwrap_or(CARD));
        told
    }

    fn search(&self, pattern: &str, wanted: &[Slot]) -> Result<Told, &'static str> {
        let program = Program::new(pattern).map_err(|_| "pattern")?;
        let start = Instant::now();
        let mut card = loop {
            match self.card.try_lock() {
                Ok(card) => break card,
                Err(TryLockError::Poisoned(error)) => {
                    self.unknown(error);
                    return Err("broken");
                }
                Err(TryLockError::WouldBlock) if start.elapsed() < PATIENCE => {
                    std::thread::yield_now()
                }
                Err(TryLockError::WouldBlock) => return Err("busy"),
            }
        };
        let told = card.as_mut().ok_or("not loaded")?.search(&program, wanted);
        self.used.store((self.clock)(), Ordering::Relaxed);
        if told.is_ok() {
            self.late.store(0, Ordering::Relaxed);
        }
        // With the card still in hand, so that the keeper does not find the same fault and count it
        // once more.
        told.map_err(|fault| match fault {
            Fault::Full(_) => "full",
            Fault::Stale => "stale",
            Fault::TooMany(_) => MANY,
            Fault::Late(why) => {
                self.failed(Why::Slow, why);
                "late"
            }
            Fault::Broken(why) | Fault::Unfit(why) => {
                self.failed(Why::Fault, why);
                "broken"
            }
        })
    }

    /// No search asks the card any more, and the keeper takes it away.
    fn failed(&self, why: Why, text: String) {
        self.ready.store(false, Ordering::Release);
        self.state().fault.get_or_insert((why, text));
        self.wake();
    }

    /// A thread panicked with the card in its hands, so nobody knows what stands on it.
    fn unknown(&self, error: PoisonError<MutexGuard<'_, Option<Box<dyn Side>>>>) {
        let mut card = error.into_inner();
        self.card.clear_poison();
        self.failed(Why::Fault, "a thread ended while it had the card".into());
        let side = card.take();
        drop(card);
        drop(side);
    }

    /// Puts a card there, or takes it away, and gives the one from before. A search that has it
    /// ends first.
    fn put_card(&self, side: Option<Box<dyn Side>>) -> Option<Box<dyn Side>> {
        self.card.clear_poison();
        let mut card = self.card.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::replace(&mut *card, side)
    }

    // ------------------------------------------------------------------------ the side of the user

    fn command(&self, word: &str) -> Status {
        let mut state = self.state();
        match word {
            "on" if self.ready.load(Ordering::Acquire) => {}
            "on" => {
                state.switch = Switch::On;
                // What went wrong before counts no more: the user asks for another try.
                state.past = Past::default();
                self.late.store(0, Ordering::Relaxed);
                if state.phase == Phase::Opening {
                    // An "off" since the start of that wrote its word there.
                    state.write(&Switch::Starting);
                } else {
                    state.phase = Phase::Wanted;
                    state.write(&Switch::On);
                }
                self.next.store(NEVER, Ordering::Relaxed);
            }
            "off" => {
                state.switch = Switch::Off(String::new());
                // A card that is being opened goes when that is done.
                if state.phase == Phase::Wanted {
                    state.phase = Phase::Rest;
                }
                let written = state.write(&Switch::Off(String::new()));
                self.ready.store(false, Ordering::Release);
                self.next.store(NEVER, Ordering::Relaxed);
                if !written {
                    self.wake();
                    let why = state.last_fault.as_deref().unwrap_or_default();
                    let text = format!("off only until the background process ends: {why}");
                    return Status::of("stopped", &text);
                }
            }
            _ => {}
        }
        let status = self.status(&state);
        drop(state);
        self.wake();
        status
    }

    fn status(&self, state: &State) -> Status {
        let (ms, next) = ((self.clock)(), self.next.load(Ordering::Relaxed));
        let mut status = if self.ready.load(Ordering::Acquire) {
            Status::of("ready", "ready")
        } else if state.switch != Switch::On {
            state.switch.status()
        } else if state.phase != Phase::Rest {
            Status::of("starting", "starting")
        } else if may_open(&state.past, ms) == Err(Why::Fault) {
            Switch::Off(format!("{} (too many faults)", state.why)).status()
        } else if next != NEVER && next > ms {
            let left = (next - ms).div_ceil(1000);
            let text = format!("resting: {}, next try in {left} s", state.why);
            Status::of("resting", &text)
        } else {
            state.switch.status()
        };
        let mut line = |text: String| {
            status.text.push('\n');
            status.text.push_str(&text);
        };
        // Only while it is loaded: the last reading of a card that goes is no longer true.
        if let (Some((card, now)), "ready") = (&state.seen, status.state) {
            let gb = |bytes: u64| bytes as f64 / (1u64 << 30) as f64;
            line(format!(
                "Card: {:.1} GB, {} GB/s, driver {}; {:.1} GB free, {} MB ours, limit {} MB",
                gb(card.total),
                card.bandwidth,
                card.driver,
                gb(now.free),
                now.used / MB,
                LIMIT / MB
            ));
            let (here, bytes, all) = texts::postings().map_or((0, 0, 0), |lists| {
                let (here, bytes) = lists.on_card();
                (here, bytes, lists.texts())
            });
            line(format!(
                "Texts: {here} of {all} on the card, {} MB",
                bytes / MB
            ));
        }
        let counts = self.counts();
        let count = |why| counts.get(why).copied().unwrap_or(0);
        line(format!(
            "Searches: {} on the card, {} with little text on the CPU",
            count(CARD),
            count(FEW)
        ));
        let back = (counts.iter()).filter(|(why, _)| ![CARD, FEW].contains(why));
        let (mut sum, mut reasons) = (0, Vec::new());
        for (why, count) in back {
            sum += count;
            reasons.push(format!("{why} {count}"));
        }
        let reasons = match reasons.is_empty() {
            true => String::new(),
            false => format!(" ({})", reasons.join(", ")),
        };
        line(format!(
            "Sent back to the CPU: {sum}{reasons}; last fault: {}",
            state.last_fault.as_deref().unwrap_or("none")
        ));
        status
    }

    /// Before this process ends. One that ends while it opens the card did not fail at it.
    fn leave(&self) {
        let mut state = self.state();
        if state.phase == Phase::Opening && state.switch == Switch::On {
            state.write(&Switch::On);
        }
        state.phase = Phase::Left;
    }

    // ---------------------------------------------------------------------- the side of the keeper

    /// What the thread does until the process ends.
    fn keep(&self) {
        loop {
            match self.step() {
                None => std::thread::park(),
                Some(time) => std::thread::park_timeout(time),
            }
        }
    }

    /// One turn, and how long to sleep after it. None: until somebody wakes the thread.
    fn step(&self) -> Option<Duration> {
        let (on, wanted, fault) = {
            let mut state = self.state();
            let wanted = state.phase == Phase::Wanted;
            (state.switch == Switch::On, wanted, state.fault.take())
        };
        if let Some((why, text)) = fault {
            self.give_back(Some(why), text);
        } else if self.loaded() {
            if !on || wanted {
                // Wanted and loaded: switched off and on again before this thread had its turn.
                self.give_back(None, String::new());
            } else {
                self.look();
            }
        }
        if wanted {
            self.load();
        }
        self.loaded().then_some(LOOK)
    }

    fn loaded(&self) -> bool {
        match self.card.lock() {
            Ok(card) => card.is_some(),
            Err(error) => {
                self.unknown(error);
                false
            }
        }
    }

    fn load(&self) {
        {
            let mut state = self.state();
            if state.phase != Phase::Wanted {
                return;
            }
            state.phase = Phase::Rest;
            if state.switch != Switch::On || may_open(&state.past, (self.clock)()).is_err() {
                let why = state.why.clone();
                return self.rests(&mut state, None, why, 0);
            }
            // Without that word on the disk a fault of the whole PC would come back at each start.
            if !state.write(&Switch::Starting) {
                let why = state.last_fault.clone().unwrap_or_default();
                return self.rests(&mut state, None, why, AGAIN);
            }
            state.phase = Phase::Opening;
        }
        let loaded = (self.open)().and_then(|mut side| {
            self_test(&mut *side)?;
            bring(&mut *side, &texts::follow(true))?;
            side.flush()?;
            let seen = (side.card(), side.look()?);
            Ok((side, seen))
        });
        match loaded {
            Ok((side, seen)) => {
                self.put_card(Some(side));
                self.used.store((self.clock)(), Ordering::Relaxed);
                let mut state = self.state();
                state.phase = Phase::Rest;
                (state.seen, state.timed) = (Some(seen), CardTime::default());
                if state.switch == Switch::On {
                    state.write(&Switch::On);
                    return self.ready.store(true, Ordering::Release);
                }
                // Switched off meanwhile, and the file says so already.
                drop(state);
                self.give_back(None, String::new());
            }
            Err(fault) => {
                texts::follow(false);
                let mut state = self.state();
                if let (Fault::Unfit(why), Switch::On) = (&fault, &state.switch) {
                    state.switch = Switch::Off(why.clone());
                }
                if state.switch != Switch::Off(String::new()) {
                    let switch = state.switch.clone();
                    state.write(&switch);
                }
                let (why, text) = kind(fault);
                // Without a "why" the policy had no room, which is no drop: nothing doubles.
                self.rests(&mut state, why, text, if why.is_none() { AGAIN } else { 0 });
            }
        }
    }

    /// A look at the card and at the user, and what the policy makes of it.
    fn look(&self) {
        let seen = match self.card.lock() {
            Ok(mut card) => card.as_mut().map(|side| {
                let now = side.look()?;
                Ok((side.card(), now, side.card_time()))
            }),
            Err(error) => return self.unknown(error),
        };
        let (card, now, time) = match seen {
            None => return,
            Some(Ok(seen)) => seen,
            Some(Err(fault)) => {
                let (why, text) = kind(fault);
                return self.give_back(why, text);
            }
        };
        // The clock of the child starts anew with each child, and that of "searched" is ours.
        let now = Now {
            ms: (self.clock)(),
            ..now
        };
        let order = {
            let mut state = self.state();
            state.past.searched = self.used.load(Ordering::Relaxed);
            if time != state.timed {
                let again = state.past.slow + 1;
                state.past.slow = if slow(&time, card.bandwidth) {
                    again
                } else {
                    0
                };
                state.timed = time;
            }
            state.seen = Some((card, now));
            decide(&card, &now, &state.past, 0)
        };
        match order {
            Order::Keep => {
                if let Err(fault) = self.carry() {
                    let (why, text) = kind(fault);
                    self.give_back(why, text);
                }
            }
            Order::Drop(why) => self.give_back(Some(why), format!("{why:?}")),
            // ponytail: with 512 MB at most there is little to give back in parts. If several
            // checkouts lose the card too often, free the texts of one root here instead.
            Order::Shrink(_) | Order::Cpu(_) | Order::Load => {
                self.give_back(Some(Why::Pressure), "Pressure".into());
            }
        }
    }

    /// Brings the texts that came since the last turn, and frees the places of those that went.
    fn carry(&self) -> Result<(), Fault> {
        let (born, gone) = texts::moves();
        let gone: Vec<Slot> = gone.into_iter().filter_map(Slot::of).collect();
        self.with_card(|side| {
            gone.iter().for_each(|slot| _ = side.free(*slot));
            Ok(())
        })?;
        for (turn, some) in born.chunks(TURN).enumerate() {
            if turn > 0 {
                // A search that waits for the card looks for it all the time, but a lock that comes
                // free for less than a microsecond is one that it does not see.
                std::thread::sleep(Duration::from_millis(1));
            }
            self.with_card(|side| bring(side, some))?;
        }
        if !gone.is_empty() {
            self.with_card(|side| side.trim().map(drop))?;
        }
        Ok(())
    }

    fn with_card(
        &self,
        work: impl FnOnce(&mut dyn Side) -> Result<(), Fault>,
    ) -> Result<(), Fault> {
        match self.card.lock() {
            Ok(mut card) => card.as_mut().map_or(Ok(()), |side| work(&mut **side)),
            Err(error) => {
                self.unknown(error);
                Ok(())
            }
        }
    }

    /// Takes the card away. why: None when the user said it.
    fn give_back(&self, why: Option<Why>, text: String) {
        self.ready.store(false, Ordering::Release);
        // The end of the engine, which ends its process, is not under a lock.
        drop(self.put_card(None));
        texts::follow(false);
        self.rests(&mut self.state(), why, text, 0);
    }

    /// Writes down that no card is there, and from when on a search may load one. why: what the
    /// policy must remember of it. wait: at least so long.
    fn rests(&self, state: &mut State, why: Option<Why>, text: String, wait: u64) {
        let ms = (self.clock)();
        // Late once more with no answer since then: that is no busy PC but a card that hangs, and
        // each time that Windows resets such a card the desktop stops.
        let why = match why {
            Some(Why::Slow) if self.late.fetch_add(1, Ordering::Relaxed) > 0 => Some(Why::Fault),
            why => why,
        };
        if let Some(why) = why {
            state.past = after(&state.past, Order::Drop(why), ms);
            if matches!(why, Why::Fault | Why::Slow) {
                state.last_fault = Some(text.clone());
            }
        }
        (state.why, state.seen, state.fault) = (text, None, None);
        if state.phase == Phase::Opening {
            state.phase = Phase::Rest;
        }
        let next = match may_open(&state.past, ms) {
            _ if state.switch != Switch::On || state.phase != Phase::Rest => NEVER,
            Err(Why::Fault) => NEVER,
            _ => ms + wait.max(resting(&state.past, ms)),
        };
        self.next.store(next, Ordering::Relaxed);
    }
}

/// What the policy must remember of a fault, and its text. None: nothing went wrong, the card is
/// only not for us.
fn kind(fault: Fault) -> (Option<Why>, String) {
    match fault {
        Fault::Full(why) | Fault::Unfit(why) => (None, why),
        Fault::Late(why) => (Some(Why::Slow), why),
        Fault::Broken(why) => (Some(Why::Fault), why),
        fault => (Some(Why::Fault), format!("{fault:?}")),
    }
}

/// Puts texts on the card and says where they stand. One that has no room there stays with the CPU.
/// ponytail: until the card is loaded again. Ask again for the ones left out when a drop frees much
/// of the pool.
fn bring(side: &mut dyn Side, some: &[Arc<Kept>]) -> Result<(), Fault> {
    for kept in some {
        let slot = match side.put(&kept.bytes) {
            Ok(slot) => slot.bits(),
            // Also in place of the slot that it had on a card before this one.
            Err(Fault::Full(_)) => 0,
            Err(fault) => return Err(fault),
        };
        texts::show(kept, slot);
    }
    Ok(())
}

/// Whether this card with this driver finds what PCRE2 finds, before any search relies on it: with
/// a table of states and with bits, in lines that go over the borders of chunks and in one without
/// a newline.
fn self_test(side: &mut dyn Side) -> Result<(), Fault> {
    let long: String = (0..90)
        .map(|n| {
            let (end, word) = (
                ["x", "c", "y"][n % 3],
                ["foo_7", "foo", "a foo1"][n % 5 % 3],
            );
            format!("{n:03} b{}{end} and then {word}\r\n", "-".repeat(24))
        })
        .collect();
    let texts = [
        long.as_str(),
        "\nfoo9\n\nfoo\n",
        "afoo1\nb------------------------z foo2",
    ];
    let wrong = |pattern: &str| Fault::Unfit(format!("the card gave a wrong answer to {pattern}"));
    let slots = (texts.iter())
        .map(|text| side.put(text.as_bytes()))
        .collect::<Result<Vec<Slot>, Fault>>()?;
    for pattern in [r"\bfoo\w*\d", "[ab][^c]{24}[xyz]"] {
        let program = Program::new(pattern).map_err(Fault::Unfit)?;
        let regex = compile(pattern).map_err(Fault::Unfit)?;
        let mut want = Vec::new();
        for (at, text) in texts.iter().enumerate() {
            let mut start = 0;
            for line in text.split_inclusive('\n') {
                let alone = line.strip_suffix('\n').unwrap_or(line);
                if regex
                    .is_match(alone.as_bytes())
                    .map_err(|_| wrong(pattern))?
                {
                    want.push((at as u32, start));
                }
                start += line.len() as u32;
            }
        }
        let Told::Lines(answer) = side.search(&program, &slots)? else {
            return Err(wrong(pattern));
        };
        let got: Vec<(u32, u32)> = answer
            .lines()
            .flat_map(|(text, starts)| starts.iter().map(move |start| (text, *start)))
            .collect();
        if answer.count() != Some(want.len()) || got != want {
            return Err(wrong(pattern));
        }
    }
    slots.iter().for_each(|slot| _ = side.free(*slot));
    Ok(())
}

// ------------------------------------------------------------------ that of the background process

static KEEPER: OnceLock<Keeper> = OnceLock::new();

fn open() -> Result<Box<dyn Side>, Fault> {
    #[cfg(windows)]
    {
        // Before the process that would open the card: while a game has the screen, one would start
        // each minute for nothing.
        let now = super::vram::live::user(0).map_err(Fault::Broken)?;
        if now.full_screen || now.battery || now.away {
            return Err(Fault::Full(
                "a full-screen program, the battery or another session".into(),
            ));
        }
        super::engine::Engine::open(LIMIT).map(|engine| Box::new(engine) as Box<dyn Side>)
    }
    #[cfg(not(windows))]
    Err(Fault::Unfit("it needs Windows and an NVIDIA card".into()))
}

/// Lets this process use the card, when the switch file says so. Once.
pub fn start(switch: PathBuf) {
    let start = Instant::now();
    let clock = Box::new(move || start.elapsed().as_millis() as u64);
    if KEEPER
        .set(Keeper::new(switch, Box::new(open), clock))
        .is_err()
    {
        return;
    }
    std::thread::spawn(|| {
        let Some(keeper) = KEEPER.get() else { return };
        _ = keeper.thread.set(std::thread::current());
        loop {
            let run = std::panic::AssertUnwindSafe(|| keeper.keep());
            _ = std::panic::catch_unwind(run);
            // Nobody looked at the policy for a moment, so nothing may stay on the card. "gpu on"
            // tries again.
            keeper.state().switch = Switch::Off("a fault in the thread that looks after it".into());
            keeper.give_back(None, String::new());
        }
    });
}

/// Before the process ends.
pub fn leave() {
    if let Some(keeper) = KEEPER.get() {
        keeper.leave();
    }
}

/// What the user says: on, off, or any other word to read the status. Never waits for the card.
pub fn command(word: &str) -> Option<Status> {
    KEEPER.get().map(|keeper| keeper.command(word))
}

/// Whether a search may ask the card now. When not, and the card may be loaded, that begins.
pub fn ready() -> bool {
    KEEPER.get().is_some_and(Keeper::ready)
}

/// The lines of these texts that match, or why the CPU has the question. The reason is counted.
pub fn ask(pattern: &str, texts: &[Slot]) -> Result<Told, &'static str> {
    KEEPER.get().ok_or("not loaded")?.ask(pattern, texts)
}

/// Counts a question that did not come to the card, with the reason.
pub fn cpu(why: &'static str) {
    if let Some(keeper) = KEEPER.get() {
        keeper.cpu(why);
    }
}

#[cfg(test)]
mod tests {
    use super::super::answer::{Answer, Unsure};
    use super::super::automaton::tests::lines;
    use super::super::layout::{Pool, Shape};
    use super::*;

    const MINUTE: u64 = 60_000;

    /// What the stand-in does, and what was done to it. The test and the keeper share it.
    struct Paper {
        pool: Pool,
        texts: BTreeMap<u64, Vec<u8>>,
        /// What the next call of this name says.
        next: BTreeMap<&'static str, Fault>,
        now: Now,
        time: CardTime,
        lies: bool,
        /// It has no room for a text of this length.
        no_room_for: usize,
        opened: usize,
        ended: usize,
        trimmed: usize,
        panics: bool,
    }

    impl Paper {
        fn fault(&mut self, call: &'static str) -> Result<(), Fault> {
            self.next.remove(call).map_or(Ok(()), Err)
        }
    }

    type Shared = Arc<Mutex<Paper>>;

    fn paper(shared: &Shared) -> MutexGuard<'_, Paper> {
        shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A card that is none: it finds with the same program, one byte after the other, what the
    /// kernels find.
    struct StandIn(Shared);

    impl Drop for StandIn {
        fn drop(&mut self) {
            let mut paper = paper(&self.0);
            paper.ended += 1;
            paper.texts.clear();
        }
    }

    impl Side for StandIn {
        fn put(&mut self, text: &[u8]) -> Result<Slot, Fault> {
            let mut paper = paper(&self.0);
            paper.fault("put")?;
            if text.len() == paper.no_room_for {
                return Err(Fault::Full("no room".into()));
            }
            let chunks = paper.pool.shape.chunks(text) as u32;
            for block in paper.pool.wants(chunks).expect("room") {
                paper.pool.add(block);
            }
            let (slot, _) = paper.pool.take(text).expect("a place");
            paper.texts.insert(slot.bits(), text.to_vec());
            Ok(slot)
        }

        fn free(&mut self, slot: Slot) -> bool {
            let mut paper = paper(&self.0);
            paper.texts.remove(&slot.bits());
            paper.pool.free(slot)
        }

        fn flush(&mut self) -> Result<(), Fault> {
            paper(&self.0).fault("flush")
        }

        fn trim(&mut self) -> Result<u32, Fault> {
            let mut paper = paper(&self.0);
            paper.trimmed += 1;
            paper.fault("trim").map(|()| 0)
        }

        fn look(&mut self) -> Result<Now, Fault> {
            let mut paper = paper(&self.0);
            paper.fault("look").map(|()| paper.now)
        }

        fn card(&self) -> Card {
            Card {
                total: 12 << 30,
                capability: (8, 9),
                driver: 621,
                bandwidth: 504,
                display: true,
            }
        }

        fn card_time(&self) -> CardTime {
            paper(&self.0).time
        }

        fn search(&mut self, program: &Program, wanted: &[Slot]) -> Result<Told, Fault> {
            let mut paper = paper(&self.0);
            assert!(!paper.panics, "a fault that a test planted");
            paper.fault("search")?;
            let mut answer = Answer {
                texts: Vec::new(),
                starts: Vec::new(),
                unsure: Unsure::Some(Vec::new()),
            };
            for (at, slot) in wanted.iter().enumerate() {
                let text = paper.texts.get(&slot.bits()).ok_or(Fault::Stale)?;
                let found = lines(program, text);
                if !found.is_empty() {
                    let starts = found
                        .iter()
                        .map(|start| *start as u32 + u32::from(paper.lies));
                    answer.starts.extend(starts);
                    answer.texts.push((at as u32, answer.starts.len() as u32));
                }
            }
            Ok(Told::Lines(answer))
        }
    }

    type Meanwhile = Arc<Mutex<Option<Box<dyn Fn(&Keeper) + Send>>>>;

    /// A keeper with a stand-in, a clock that the test sets, and a switch file of its own. It lives
    /// until the test process ends, so that what it opens can call it.
    struct Bench {
        keeper: &'static Keeper,
        paper: Shared,
        clock: Arc<AtomicU64>,
        file: PathBuf,
        /// What Engine::open says instead of an engine.
        no: Arc<Mutex<Option<Fault>>>,
        /// What happens while the card is opened.
        meanwhile: Meanwhile,
        /// No other test may follow the texts, or give them slots.
        _alone: MutexGuard<'static, ()>,
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            self.keeper.command("off");
            self.keeper.step();
            let _ = std::fs::remove_dir_all(self.file.parent().unwrap());
        }
    }

    impl Bench {
        /// word: what the switch file says at the start.
        fn new(name: &str, word: &str) -> Bench {
            let alone = texts::alone_with_the_card();
            let file = format!("tessel-search-gpu-{name}-{}", std::process::id());
            let file = std::env::temp_dir().join(file).join("gpu");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, word).unwrap();
            let shape = Shape {
                chunk: 2048,
                block: 8192,
            };
            let paper: Shared = Arc::new(Mutex::new(Paper {
                pool: Pool::new(shape, 255),
                texts: BTreeMap::new(),
                next: BTreeMap::new(),
                now: Now {
                    ms: 0,
                    free: 7 << 30,
                    budget: 11 << 30,
                    used: 170 * MB,
                    full_screen: false,
                    battery: false,
                    away: false,
                },
                time: CardTime::default(),
                lies: false,
                no_room_for: usize::MAX,
                opened: 0,
                ended: 0,
                trimmed: 0,
                panics: false,
            }));
            let clock = Arc::new(AtomicU64::new(1_000));
            let no: Arc<Mutex<Option<Fault>>> = Arc::default();
            let meanwhile: Meanwhile = Arc::default();
            let itself: Arc<OnceLock<&'static Keeper>> = Arc::default();
            let open = {
                let (paper, itself) = (Arc::clone(&paper), Arc::clone(&itself));
                let (no, meanwhile) = (Arc::clone(&no), Arc::clone(&meanwhile));
                move || {
                    if let Some(run) = &*meanwhile.lock().unwrap() {
                        run(itself.get().unwrap());
                    }
                    if let Some(fault) = no.lock().unwrap().clone() {
                        return Err(fault);
                    }
                    super::tests::paper(&paper).opened += 1;
                    Ok(Box::new(StandIn(Arc::clone(&paper))) as Box<dyn Side>)
                }
            };
            let time = Arc::clone(&clock);
            let keeper = Keeper::new(
                file.clone(),
                Box::new(open),
                Box::new(move || time.load(Ordering::Relaxed)),
            );
            let keeper: &'static Keeper = Box::leak(Box::new(keeper));
            assert!(itself.set(keeper).is_ok());
            Bench {
                keeper,
                paper,
                clock,
                file,
                no,
                meanwhile,
                _alone: alone,
            }
        }

        /// One that has the card already.
        fn loaded(name: &str) -> Bench {
            let bench = Bench::new(name, "on");
            assert!(!bench.keeper.ready());
            bench.keeper.step();
            assert!(bench.keeper.ready());
            bench
        }

        fn paper(&self) -> MutexGuard<'_, Paper> {
            paper(&self.paper)
        }

        /// How often the card was opened, and how often it ended.
        fn tally(&self) -> (usize, usize) {
            let paper = self.paper();
            (paper.opened, paper.ended)
        }

        fn wait(&self, ms: u64) {
            self.clock.fetch_add(ms, Ordering::Relaxed);
        }

        fn word(&self) -> String {
            std::fs::read_to_string(&self.file)
                .unwrap()
                .trim()
                .to_string()
        }

        fn state(&self) -> &'static str {
            self.keeper.command("status").state
        }

        fn count(&self, why: &str) -> u64 {
            self.keeper.counts().get(why).copied().unwrap_or(0)
        }

        /// Whether the card answers a question about this text, and rightly.
        fn answers(&self, kept: &Kept) -> bool {
            let slots: Vec<Slot> = Slot::of(kept.slot()).into_iter().collect();
            match self.keeper.ask(r"\bneedle\d", &slots).ok() {
                Some(Told::Lines(answer)) => {
                    assert_eq!((answer.starts, answer.texts), (vec![4], vec![(0, 1)]));
                    true
                }
                other => {
                    assert_eq!(other, None);
                    false
                }
            }
        }
    }

    fn held(name: &str) -> Arc<Kept> {
        let text = format!("hay\nneedle7 of {name}\nneedles\n");
        texts::keep(text.into_bytes()).unwrap_or_else(|_| panic!("not held"))
    }

    #[test]
    fn the_first_word_of_the_switch_file_counts() {
        for (text, switch) in [
            ("on", Switch::On),
            (" on\r\n", Switch::On),
            ("on since today", Switch::On),
            ("starting\n", Switch::Starting),
            ("off\n", Switch::Off("".into())),
            ("off a weak card\n", Switch::Off("a weak card".into())),
            ("", Switch::Off("".into())),
            ("only", Switch::Off("".into())),
            ("ON", Switch::Off("".into())),
        ] {
            assert_eq!(Switch::parse(text), switch, "{text:?}");
        }
    }

    #[test]
    fn a_search_loads_the_card_which_then_answers_like_pcre2() {
        let bench = Bench::new("loads", "on");
        let kept = held("loads");
        assert_eq!((bench.state(), kept.slot()), ("waiting", 0));
        assert_eq!(bench.keeper.step(), None, "nobody wants it yet");
        assert_eq!(bench.paper().opened, 0);
        assert!(!bench.keeper.ready() && !bench.keeper.ready());
        assert_eq!(bench.state(), "starting");
        assert_eq!(bench.keeper.step(), Some(LOOK));
        assert_eq!((bench.state(), bench.word().as_str()), ("ready", "on"));
        assert!(kept.slot() != 0 && bench.keeper.ready() && bench.answers(&kept));
        assert_eq!((bench.count(CARD), bench.paper().opened), (1, 1));
        let status = bench.keeper.command("status").text;
        assert!(status.contains("Searches: 1 on the card"), "{status}");
        assert!(
            status.contains("504 GB/s, driver 621; 7.0 GB free, 170 MB ours"),
            "{status}"
        );
    }

    #[test]
    fn texts_that_come_and_go_are_brought_and_freed() {
        let bench = Bench::loaded("moves");
        let kept = held("moves");
        assert_eq!(kept.slot(), 0, "until the next turn the CPU reads it");
        bench.keeper.step();
        assert!(bench.answers(&kept));
        let bits = kept.slot();
        assert!(bench.paper().texts.contains_key(&bits));
        let trimmed = bench.paper().trimmed;
        drop(kept);
        // A build of the posting lists that another test began can hold it for a moment.
        let start = Instant::now();
        while bench.paper().texts.contains_key(&bits) {
            assert!(start.elapsed() < Duration::from_secs(60), "never freed");
            bench.keeper.step();
        }
        assert!(bench.paper().trimmed > trimmed);
    }

    #[test]
    fn a_text_without_room_stays_with_the_cpu() {
        let bench = Bench::new("room", "on");
        let kept = held("room");
        texts::show(&kept, 7 << 32); // the slot of a card before this one
        bench.paper().no_room_for = kept.bytes.len();
        bench.keeper.ready();
        bench.keeper.step();
        assert!(bench.keeper.ready());
        assert_eq!(kept.slot(), 0);
    }

    #[test]
    fn a_fault_of_one_question_leaves_the_card_for_the_next() {
        let bench = Bench::loaded("question");
        let kept = held("question");
        bench.keeper.step();
        for (fault, why) in [
            (Fault::Full("x".into()), "full"),
            (Fault::Stale, "stale"),
            (Fault::TooMany(40_000), "too many lines to check"),
        ] {
            bench.paper().next.insert("search", fault);
            assert!(!bench.answers(&kept), "{why}");
            assert_eq!(bench.count(why), 1);
            assert!(bench.keeper.ready() && bench.answers(&kept), "{why}");
        }
        assert_eq!(bench.keeper.ask("a*", &[]), Err("pattern"));
        assert_eq!(bench.count("pattern"), 1);
        let status = bench.keeper.command("status").text;
        let back = "Sent back to the CPU: 4 (full 1, pattern 1, stale 1, \
                    too many lines to check 1); last fault: none";
        assert!(status.ends_with(back), "{status}");
    }

    #[test]
    fn a_card_that_failed_goes_and_comes_back_after_a_wait() {
        for (call, fault, why) in [
            ("search", Fault::Late("no answer in 400 ms".into()), "late"),
            (
                "search",
                Fault::Broken("the process ended".into()),
                "broken",
            ),
            ("look", Fault::Late("no answer in 5000 ms".into()), ""),
            ("look", Fault::Broken("the driver failed".into()), ""),
        ] {
            let bench = Bench::loaded("failed");
            let kept = held("failed");
            bench.keeper.step();
            bench.paper().next.insert(call, fault.clone());
            if call == "search" {
                assert!(!bench.answers(&kept));
                assert!(!bench.keeper.ready(), "no other search asks it");
                assert_eq!(bench.count(why), 1);
            }
            assert_eq!(bench.keeper.step(), None);
            assert_eq!((bench.paper().ended, bench.state()), (1, "resting"));
            let (Fault::Late(text) | Fault::Broken(text)) = &fault else {
                unreachable!()
            };
            let status = bench.keeper.command("status").text;
            assert!(status.contains(&format!("last fault: {text}")), "{status}");
            bench.wait(MINUTE - 1);
            assert!(!bench.keeper.ready());
            bench.keeper.step();
            assert_eq!(bench.paper().opened, 1, "it rests for a minute");
            bench.wait(1);
            assert!(!bench.keeper.ready());
            bench.keeper.step();
            assert!(bench.keeper.ready() && bench.answers(&kept));
            assert_eq!((bench.paper().opened, bench.word().as_str()), (2, "on"));
        }
    }

    #[test]
    fn three_faults_or_a_card_that_hangs_end_it_and_a_busy_pc_never_does() {
        let late = Fault::Late("no answer".into());
        for (fault, answers, times, last) in [
            (
                Fault::Broken("the driver failed".into()),
                true,
                3,
                "stopped",
            ),
            (late.clone(), true, 9, "resting"),
            // Late each time with no answer in between is a card that hangs.
            (late, false, 4, "stopped"),
        ] {
            let bench = Bench::loaded("three");
            let kept = held("three");
            for time in 1..=times {
                if answers {
                    bench.keeper.step();
                    assert!(bench.answers(&kept));
                }
                bench.paper().next.insert("look", fault.clone());
                bench.keeper.step();
                assert!(!bench.keeper.ready());
                if time < times {
                    bench.wait(32 * MINUTE);
                    bench.keeper.ready();
                    bench.keeper.step();
                    assert_eq!(bench.state(), "ready");
                }
            }
            assert_eq!(bench.state(), last);
            assert_eq!(bench.word(), "on", "the next process may try");
            // The user may try again too.
            assert_eq!(bench.keeper.command("on").state, "starting");
            bench.keeper.step();
            assert_eq!(bench.state(), "ready");
        }
    }

    #[test]
    fn a_search_waits_a_moment_for_another_one_and_then_leaves() {
        let bench = Bench::loaded("busy");
        let kept = held("busy");
        bench.keeper.step();
        let card = bench.keeper.card.lock().unwrap();
        let start = Instant::now();
        assert!(!bench.answers(&kept));
        assert!(start.elapsed() >= PATIENCE && start.elapsed() < Duration::from_secs(5));
        assert_eq!(bench.count("busy"), 1);
        drop(card);
        assert!(bench.answers(&kept));
    }

    #[test]
    fn a_search_does_not_wait_while_the_switch_file_is_written() {
        let bench = Bench::new("write", "off");
        let keeper = bench.keeper;
        // The keeper and the commands hold this until the word is on the disk.
        let state = keeper.state();
        let (say, hear) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            keeper.cpu(FEW);
            _ = say.send(());
        });
        let counted = hear.recv_timeout(Duration::from_secs(2));
        drop(state);
        assert_eq!(counted, Ok(()), "the search waited for the disk");
        assert_eq!(bench.count(FEW), 1);
    }

    #[test]
    fn a_thread_that_panics_with_the_card_takes_only_the_card_with_it() {
        let bench = Bench::loaded("panics");
        let kept = held("panics");
        bench.keeper.step();
        bench.paper().panics = true;
        let slots = [Slot::of(kept.slot()).unwrap()];
        let ask = std::panic::AssertUnwindSafe(|| bench.keeper.ask("needle", &slots));
        assert!(std::panic::catch_unwind(ask).is_err());
        bench.paper().panics = false;
        assert!(!bench.answers(&kept) && !bench.keeper.ready());
        assert_eq!((bench.count("broken"), bench.paper().ended), (1, 1));
        bench.keeper.step();
        assert_eq!(bench.state(), "resting");
        bench.wait(MINUTE);
        bench.keeper.ready();
        bench.keeper.step();
        assert!(bench.answers(&kept));
    }

    #[test]
    fn the_policy_takes_the_card_away() {
        type Change = fn(&mut Paper);
        let cases: [(&str, Change); 5] = [
            ("FullScreen", |paper| paper.now.full_screen = true),
            ("Battery", |paper| paper.now.battery = true),
            ("Away", |paper| paper.now.away = true),
            ("Pressure", |paper| paper.now.free = 1 << 30),
            // Less than a quarter is free and we hold over 256 MB: the policy asks for a part, and
            // all of it goes.
            ("Pressure", |paper| {
                (paper.now.free, paper.now.used) = (2 << 30, 400 * MB);
            }),
        ];
        for (why, change) in cases {
            let bench = Bench::loaded("policy");
            change(&mut bench.paper());
            assert_eq!(bench.keeper.step(), None, "{why}");
            assert_eq!(
                (bench.paper().ended, bench.state()),
                (1, "resting"),
                "{why}"
            );
            assert!(!bench.keeper.ready());
            let status = bench.keeper.command("status").text;
            let resting = format!("GPU search: resting: {why}, next try in 60 s\n");
            assert!(status.starts_with(&resting), "{status}");
            assert!(status.ends_with("last fault: none"), "{status}");
            // And nothing more is written down for a card that is gone.
            let kept = held("policy");
            assert_eq!((texts::moves().0.len(), kept.slot()), (0, 0));
        }
    }

    #[test]
    fn ten_minutes_without_a_search_free_the_card_and_the_next_search_loads_it() {
        let bench = Bench::loaded("idle");
        let kept = held("idle");
        bench.keeper.step();
        bench.wait(9 * MINUTE);
        assert!(bench.answers(&kept));
        bench.wait(10 * MINUTE - 1);
        assert_eq!(bench.keeper.step(), Some(LOOK));
        bench.wait(1);
        assert_eq!(bench.keeper.step(), None);
        assert_eq!((bench.paper().ended, bench.state()), (1, "waiting"));
        assert!(!bench.keeper.ready());
        bench.keeper.step();
        assert!(bench.keeper.ready() && bench.answers(&kept));
    }

    #[test]
    fn three_slow_searches_in_a_row_free_the_card() {
        let bench = Bench::loaded("slow");
        let time = |ms| CardTime {
            ms,
            bytes: 78_000_000,
            lines: 10,
        };
        for (at, ms) in [9.0, 9.1, 0.3, 9.2, 9.3].into_iter().enumerate() {
            bench.paper().time = time(ms);
            assert_eq!(bench.keeper.step(), Some(LOOK), "{at}");
            assert_eq!(bench.keeper.step(), Some(LOOK), "one time counts once");
        }
        bench.paper().time = time(9.4);
        assert_eq!(bench.keeper.step(), None);
        assert_eq!(bench.state(), "resting");
    }

    #[test]
    fn what_the_opening_of_the_card_says_decides_when_it_is_tried_again() {
        let no = |text: &str| text.to_string();
        for (fault, state, word, again) in [
            (Fault::Full(no("no room")), "resting", "on", MINUTE),
            (
                Fault::Unfit(no("a weak\ncard")),
                "stopped",
                "off a weak card",
                NEVER,
            ),
            (Fault::Broken(no("no answer")), "resting", "on", MINUTE),
            (Fault::Late(no("no answer")), "resting", "on", MINUTE),
        ] {
            let bench = Bench::new("opening", "on");
            *bench.no.lock().unwrap() = Some(fault.clone());
            bench.keeper.ready();
            bench.keeper.step();
            assert_eq!(
                (bench.state(), bench.word().as_str()),
                (state, word),
                "{fault:?}"
            );
            assert_eq!(bench.count("not loaded"), 0);
            *bench.no.lock().unwrap() = None;
            for (wait, loads) in [(MINUTE - 1, false), (1, again == MINUTE)] {
                bench.wait(wait);
                assert!(!bench.keeper.ready());
                bench.keeper.step();
                assert_eq!(bench.keeper.ready(), loads, "{fault:?} after {wait}");
            }
            if again == NEVER {
                // Nor does the next process try it.
                assert_eq!(Switch::read(&bench.file), Switch::Off("a weak card".into()));
                assert_eq!(bench.keeper.command("on").state, "starting");
                bench.keeper.step();
                assert_eq!((bench.state(), bench.word().as_str()), ("ready", "on"));
            }
        }
    }

    #[test]
    fn a_card_that_gives_a_wrong_answer_is_not_used() {
        let bench = Bench::new("lies", "on");
        bench.paper().lies = true;
        bench.keeper.ready();
        bench.keeper.step();
        assert_eq!((bench.state(), bench.paper().ended), ("stopped", 1));
        assert!(bench.word().starts_with("off the card gave a wrong answer"));
        assert!(!bench.keeper.ready());
    }

    #[test]
    fn the_file_says_starting_only_while_the_card_is_opened() {
        let bench = Bench::new("starting", "on");
        let file = bench.file.clone();
        *bench.meanwhile.lock().unwrap() = Some(Box::new(move |keeper| {
            assert_eq!(Switch::read(&file), Switch::Starting);
            // The process ends in good order meanwhile: that is no fault of the card.
            keeper.leave();
            assert_eq!(Switch::read(&file), Switch::On);
        }));
        bench.keeper.ready();
        bench.keeper.step();
        assert_eq!((bench.state(), bench.word().as_str()), ("ready", "on"));
        bench.keeper.leave();
        assert_eq!(bench.word(), "on");
    }

    #[test]
    fn a_process_that_ends_opens_no_card_any_more() {
        let bench = Bench::new("ends", "on");
        assert!(!bench.keeper.ready());
        // A search wants the card, but the thread had no turn yet. The next process must find "on".
        bench.keeper.leave();
        let file = bench.file.clone();
        *bench.meanwhile.lock().unwrap() = Some(Box::new(move |_| {
            assert_ne!(
                Switch::read(&file),
                Switch::Starting,
                "and the process ends here"
            );
        }));
        bench.keeper.step();
        assert_eq!((bench.word().as_str(), bench.paper().opened), ("on", 0));
    }

    #[test]
    fn a_process_that_finds_starting_leaves_the_card_alone_until_the_user_says_on() {
        let bench = Bench::new("found", "starting");
        assert!(!bench.keeper.ready());
        assert_eq!(bench.keeper.step(), None);
        bench.keeper.leave();
        assert_eq!(
            (bench.state(), bench.word().as_str()),
            ("stopped", "starting")
        );
        assert_eq!(bench.paper().opened, 0);
        assert_eq!(bench.keeper.command("on").state, "starting");
        assert_eq!(bench.word(), "on");
        bench.keeper.step();
        assert_eq!(bench.state(), "ready");
    }

    #[test]
    fn off_takes_the_card_away_also_when_it_is_being_opened() {
        let bench = Bench::loaded("off");
        assert!(bench.keeper.command("status").text.contains("\nCard: "));
        let off = bench.keeper.command("off");
        assert_eq!(off.state, "off");
        assert!(!off.text.contains("Card: "), "a reading from before");
        assert!(!bench.keeper.ready());
        assert_eq!((bench.keeper.step(), bench.word().as_str()), (None, "off"));
        assert_eq!(bench.paper().ended, 1);
        bench.wait(60 * MINUTE);
        assert!(!bench.keeper.ready());
        assert_eq!(bench.keeper.step(), None);

        *bench.meanwhile.lock().unwrap() = Some(Box::new(|keeper| {
            assert_eq!(keeper.command("off").state, "off");
        }));
        bench.keeper.command("on");
        bench.keeper.step();
        assert_eq!((bench.state(), bench.word().as_str()), ("off", "off"));
        assert_eq!(bench.tally(), (2, 2));

        // Off and on again before the thread had its turn: the card is loaded anew.
        *bench.meanwhile.lock().unwrap() = None;
        bench.keeper.command("on");
        bench.keeper.step();
        bench.keeper.command("off");
        bench.keeper.command("on");
        bench.keeper.step();
        assert_eq!((bench.state(), bench.word().as_str()), ("ready", "on"));
        assert_eq!(bench.tally(), (4, 3));
    }

    #[test]
    fn an_off_that_the_disk_does_not_take_is_told() {
        let bench = Bench::loaded("no-off");
        // No file can be written where a folder stands.
        std::fs::remove_file(&bench.file).unwrap();
        std::fs::create_dir(&bench.file).unwrap();
        let status = bench.keeper.command("off");
        assert_eq!(status.state, "stopped");
        assert!(status.text.contains("could not write"), "{}", status.text);
        bench.keeper.step();
        assert_eq!(bench.tally(), (1, 1));
    }

    #[test]
    fn without_a_process_the_file_is_the_status() {
        let folder = format!("tessel-search-gpu-alone-{}", std::process::id());
        let file = std::env::temp_dir().join(folder).join("deep").join("gpu");
        let of = |word| without_process(&file, word).unwrap().state;
        assert_eq!(of("status"), "off");
        assert!(!file.exists());
        Switch::On.write(&file).unwrap();
        assert_eq!(of("status"), "waiting");
        assert_eq!((of("off"), of("status")), ("off", "off"));
        std::fs::remove_dir_all(file.parent().unwrap().parent().unwrap()).unwrap();
        // The place of the file is a folder: said, and no card is opened.
        let bench = Bench::new("folder", "on");
        std::fs::remove_file(&bench.file).unwrap();
        std::fs::create_dir(&bench.file).unwrap();
        bench.keeper.ready();
        bench.keeper.step();
        assert_eq!((bench.paper().opened, bench.state()), (0, "resting"));
    }
}
