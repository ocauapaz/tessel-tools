//! The search on the graphics card, on a real card. Every test here is ignored, because the machine
//! of the CI has no card. To run them:
//!
//!     cargo test --release --test gpu -- --ignored --test-threads=1
//!
//! Without a strong NVIDIA card they FAIL and say why; so they do while the VRAM policy says no, as
//! when a program runs in full screen. The kernels in the executable read chunks of 2,048 bytes.
//! After a change of kernels/search.cu run examples/gpu_lab.rs too: it compiles them for chunks of
//! 32 bytes, where a border stands at almost every byte.
#![cfg(all(windows, feature = "cli"))]

mod data;
mod fuzz;

use std::cell::Cell;
use std::ffi::c_void;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use data::Random;
use tessel_search::gpu::answer::Fault;
use tessel_search::gpu::automaton::Program;
use tessel_search::gpu::engine::{spawn, Config, Engine};
use tessel_search::gpu::vram::MB;
use tessel_search::gpu::{Side, PTX};
use tessel_search::search::compile;

const EXE: &str = env!("CARGO_BIN_EXE_tessel-search");

/// One test at a time has the card, also when somebody forgets --test-threads.
fn card() -> MutexGuard<'static, ()> {
    static CARD: Mutex<()> = Mutex::new(());
    CARD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An engine with the real executable as its other side, and the number of that process.
fn open(config: Config) -> (Engine, u32) {
    let process = Cell::new(0);
    let engine = Engine::with(config, PTX, |section, wake| {
        let (child, job) = spawn(Command::new(EXE), section, wake)?;
        process.set(child.id());
        Ok(Some((child, job)))
    });
    match engine {
        Ok(engine) => (engine, process.get()),
        Err(fault) => panic!("there is no search on the card here: {fault:?}"),
    }
}

/// A process that this test started, by its number.
struct Process(*mut c_void);

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(access: u32, inherit: i32, process: u32) -> *mut c_void;
    fn TerminateProcess(process: *mut c_void, code: u32) -> i32;
    fn WaitForSingleObject(handle: *mut c_void, ms: u32) -> u32;
    fn CloseHandle(handle: *mut c_void) -> i32;
}

#[link(name = "ntdll")]
extern "system" {
    fn NtSuspendProcess(process: *mut c_void) -> i32;
}

impl Process {
    fn of(number: u32) -> Process {
        // SAFETY: SYNCHRONIZE, PROCESS_TERMINATE and PROCESS_SUSPEND_RESUME of a process of ours.
        let handle = unsafe { OpenProcess(0x0010_0801, 0, number) };
        assert!(!handle.is_null(), "no process {number}");
        Process(handle)
    }

    fn ends_in(&self, ms: u32) -> bool {
        // SAFETY: the handle is ours.
        unsafe { WaitForSingleObject(self.0, ms) == 0 }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: the handle is ours, and nobody uses it after this.
        unsafe { CloseHandle(self.0) };
    }
}

fn show(name: &str, count: &fuzz::Count) {
    println!("{name}: {count:?}");
    assert!(
        count.searches > 100 && count.lines > 1000,
        "{name} did little"
    );
}

#[test]
#[ignore = "needs an NVIDIA card"]
fn random_patterns_find_in_random_texts_what_pcre2_finds() {
    let _card = card();
    let mut random = Random(0x5EED);
    for config in fuzz::shapes(2048) {
        let (mut engine, _) = open(config);
        engine.measure = 5;
        let pairs = fuzz::pairs(&mut engine, config.shape, 2_000, &mut random);
        show("pairs", &pairs.unwrap());
    }
    let config = fuzz::shapes(2048).remove(0);
    let (mut engine, _) = open(config);
    let lengths = fuzz::lengths(&mut engine, config.shape, 331, &mut random);
    show("lengths", &lengths.unwrap());
}

#[test]
#[ignore = "needs an NVIDIA card"]
fn texts_that_come_and_go_in_any_order_are_never_mixed_up() {
    let _card = card();
    let mut random = Random(0xF00D);
    for config in fuzz::shapes(2048) {
        let (mut engine, _) = open(Config { most: 6, ..config });
        let count = fuzz::sequences(&mut engine, config.shape, 60, &mut random).unwrap();
        show("sequences", &count);
        assert!(count.stale > 10 && count.full > 10 && count.trimmed > 0);
    }
}

#[test]
#[ignore = "needs an NVIDIA card"]
fn the_patterns_of_the_measurements_find_in_this_repository_what_pcre2_finds() {
    let _card = card();
    let texts = data::texts_below(data::own_folder()).unwrap();
    let (mut engine, _) = open(Config::new(512 * MB));
    let slots: Result<Vec<_>, Fault> = texts.iter().map(|text| engine.put(text)).collect();
    let slots = slots.unwrap();
    let mut on_card = 0;
    for (id, pattern) in data::PATTERNS {
        let program = match Program::build(pattern, true) {
            Ok(program) => program,
            Err(why) => panic!("{id} {pattern}: {why}"),
        };
        let regex = compile(pattern).unwrap();
        let told = match engine.search(&program, &slots) {
            // PCRE2 would have to check too many lines, so the CPU has this question.
            Err(Fault::TooMany(lines)) if !program.exact => {
                println!("{id}: {lines} lines to check");
                continue;
            }
            told => told.unwrap(),
        };
        let want = data::truth(&regex, &texts).unwrap();
        let checked = data::compare(&regex, &texts, &want, &told);
        let checked = checked.unwrap_or_else(|why| panic!("{id} {pattern}: {why}"));
        println!("{id}: {} lines, {checked} of them checked", want.len());
        on_card += 1;
    }
    println!("{on_card} patterns on the card, {} texts", texts.len());
    assert!(on_card >= 40);
}

#[test]
#[ignore = "needs an NVIDIA card"]
fn a_process_that_ends_or_hangs_is_a_fault_and_no_wrong_answer() {
    let _card = card();
    let program = Program::new("needle").unwrap();
    for hangs in [false, true] {
        let (mut engine, number) = open(Config::new(256 * MB));
        let slot = engine.put(b"hay\nneedle\n").unwrap();
        assert!(engine.search(&program, &[slot]).is_ok());
        let child = Process::of(number);
        // SAFETY: the process is the child of this test.
        unsafe {
            if hangs {
                NtSuspendProcess(child.0);
            } else {
                TerminateProcess(child.0, 7);
            }
        }
        let start = Instant::now();
        let told = engine.search(&program, &[slot]);
        println!("hangs {hangs}: {told:?} after {:?}", start.elapsed());
        match &told {
            Err(Fault::Late(_)) => assert!(hangs),
            Err(Fault::Broken(_)) => assert!(!hangs),
            _ => panic!("a dead process gave {told:?}"),
        }
        assert_eq!(
            engine.search(&program, &[slot]),
            told,
            "and nothing more is asked"
        );
        drop(engine);
        assert!(child.ends_in(5_000), "it outlived its engine");
    }
}

#[test]
#[ignore = "needs an NVIDIA card"]
fn blocks_without_a_text_go_back_to_the_card() {
    let _card = card();
    let (mut engine, _) = open(Config::new(256 * MB));
    let empty = engine.look().unwrap().used;
    let texts: Vec<Vec<u8>> = (0..5u8).map(|n| vec![b'a' + n; 8 << 20]).collect();
    let slots: Vec<_> = texts.iter().map(|text| engine.put(text).unwrap()).collect();
    engine.flush().unwrap();
    let full = engine.look().unwrap().used;
    assert!(
        full >= empty + 40 * MB,
        "{} to {} MB",
        empty / MB,
        full / MB
    );
    assert!(slots.iter().all(|slot| engine.free(*slot)));
    let blocks = engine.blocks();
    assert_eq!(engine.trim(), Ok(blocks));
    let after = engine.look().unwrap().used;
    println!(
        "{} MB, {} MB with texts, {} MB after",
        empty / MB,
        full / MB,
        after / MB
    );
    assert!(after <= empty + 2 * MB && engine.blocks() == 0);
}

/// A background process of its own: another port, home folder and switch file than those of the
/// user.
struct Own {
    port: u16,
    home: PathBuf,
}

impl Own {
    fn new() -> Own {
        let home = std::env::temp_dir().join(format!("tessel-search-card-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        // Free now, and nobody asks Windows for that very one before we do.
        let port = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = port.local_addr().unwrap().port();
        Own { port, home }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(EXE);
        command
            .args(args)
            .env("TESSEL_SEARCH_PORT", self.port.to_string())
            .env("TESSEL_SEARCH_GPU_FILE", self.home.join("gpu"))
            .env("USERPROFILE", &self.home)
            .env("HOME", &self.home);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        let output = self.command(args).output().unwrap();
        println!("{args:?}: {}", String::from_utf8_lossy(&output.stdout));
        println!("{}", String::from_utf8_lossy(&output.stderr));
        output
    }

    /// What it says with exit code 0.
    fn says(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn word(&self) -> String {
        std::fs::read_to_string(self.home.join("gpu")).unwrap_or_default()
    }
}

impl Drop for Own {
    fn drop(&mut self) {
        self.run(&["stop"]);
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

#[test]
#[ignore = "needs an NVIDIA card"]
fn the_command_switches_the_card_on_and_off() {
    let _card = card();
    let own = Own::new();
    assert_eq!(own.says(&["gpu", "status"]).trim(), "GPU search: off");
    assert_eq!(own.word(), "", "to ask changes nothing");
    let on = own.says(&["gpu", "on"]);
    assert!(on.starts_with("GPU search: ready"), "{on}");
    assert_eq!(own.word().trim(), "on");
    let status = own.says(&["gpu", "status"]);
    assert!(
        status.contains("Card: ") && status.contains("last fault: none"),
        "{status}"
    );
    // Longer than a look at the policy takes to come: the card stays.
    std::thread::sleep(Duration::from_millis(1500));
    assert!(own
        .says(&["gpu", "status"])
        .starts_with("GPU search: ready"));
    assert!(own.says(&["gpu", "off"]).starts_with("GPU search: off"));
    assert_eq!(own.word().trim(), "off");
    assert_eq!(own.says(&["stop"]).trim(), "Stopped.");
    assert_eq!(own.says(&["gpu", "status"]).trim(), "GPU search: off");
    assert_eq!(own.run(&["gpu", "maybe"]).status.code(), Some(2));
    // Another build shares no memory with this one.
    let other = own.run(&["gpu-child", "0123456789abcdef", "1", "2", "3"]);
    assert_eq!(other.status.code(), Some(2));
}

#[test]
#[ignore = "needs an NVIDIA card"]
fn the_texts_of_a_folder_stand_on_the_card_and_follow_its_changes() {
    let _card = card();
    let own = Own::new();
    let folder = own.home.join("folder");
    std::fs::create_dir_all(&folder).unwrap();
    // Enough of them for the posting lists, which the status counts by.
    for n in 0..700 {
        std::fs::write(
            folder.join(format!("{n}.txt")),
            format!("hay {n}\nneedle\n"),
        )
        .unwrap();
    }
    assert!(own.says(&["gpu", "on"]).starts_with("GPU search: ready"));
    let mut client = own
        .command(&["mcp", "--root", folder.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut to = client.stdin.take().unwrap();
    let mut from = BufReader::new(client.stdout.take().unwrap());
    let mut ask = |tool: &str, arguments: String| {
        let params = format!(r#"{{"name":"{tool}","arguments":{arguments}}}"#);
        writeln!(
            to,
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{params}}}"#
        )
        .unwrap();
        let mut answer = String::new();
        from.read_line(&mut answer).unwrap();
        answer
    };
    let files_with = |word: &str| format!(r#"{{"pattern":"{word}","output":"files"}}"#);
    let count = |answer: String| answer.matches(".txt").count();
    assert_eq!(count(ask("search", files_with("needle"))), 700);
    let on_card = |wanted: &str| {
        let start = Instant::now();
        while !own.says(&["gpu", "status"]).contains(wanted) {
            assert!(start.elapsed() < Duration::from_secs(30), "never {wanted}");
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    on_card("Texts: 700 of 700 on the card");
    for n in 0..5 {
        std::fs::write(folder.join(format!("{n}.txt")), format!("other {n}\n")).unwrap();
    }
    assert_eq!(count(ask("search", files_with("needle"))), 695);
    assert_eq!(count(ask("search", files_with("other"))), 5);
    // The import graph holds the files as they were when it was made: only a new one lets the old
    // texts go.
    ask("links", r#"{"path":"1.txt"}"#.into());
    // The lists still name these five, which have no place there any more.
    on_card("Texts: 695 of 700 on the card");
    drop(to);
    client.wait().unwrap();
}
