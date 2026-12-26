//! Times the search with and without the graphics card, as an MCP client sees it, and compares the
//! answers.
//!
//! gpu_mcp <tessel-search executable> <root> [rounds]
//!
//! It starts two background processes of its own, one with the card, asks both the same questions in
//! turn and stops them. An answer that differs is an error, and so is a kind of question that is meant
//! for the card and went to the CPU most of the time: its times would say nothing.

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// Who answers a kind of question where there is a card.
#[derive(Clone, Copy, PartialEq)]
enum By {
    Card,
    /// The router knows before the card that the CPU is as fast.
    Cpu,
    /// It depends on the folder.
    Either,
}

/// A kind of question: its name, the arguments of the search beside the pattern, and its patterns.
type Kind = (&'static str, By, &'static str, &'static [&'static str]);

const KINDS: [Kind; 16] = [
    ("no match", By::Cpu, "{}", &["zqxjv", "qzwvk"]),
    ("rare word", By::Either, "{}", &["TODO", "deprecated"]),
    ("40 hex digits", By::Card, "{}", &[r"\b[0-9a-f]{40}\b"]),
    ("date", By::Card, "{}", &[r"\d{4}-\d{2}-\d{2}"]),
    ("function name", By::Either, "{}", &[r"function\s+\w+Grep"]),
    (
        "lookbehind",
        By::Either,
        "{}",
        &[r"(?<!local )function \w+"],
    ),
    ("common word", By::Either, "{}", &["function", "return"]),
    (
        "common word, count",
        By::Either,
        r#"{"output":"count"}"#,
        &["function"],
    ),
    (
        "common word, files",
        By::Either,
        r#"{"output":"files"}"#,
        &["function"],
    ),
    (
        "any case, context",
        By::Either,
        r#"{"ignore_case":true,"context":2}"#,
        &["error"],
    ),
    (
        "glob",
        By::Card,
        r#"{"glob":"**/*.{rs,ts,luau}"}"#,
        &[r"[a-z]\d[a-z]\d[a-z]\d"],
    ),
    ("repeated class", By::Card, "{}", &[r"[ab][^c]{24}[xyz]\d"]),
    (
        "back reference",
        By::Card,
        "{}",
        &[r"(\w+)\.(\w+) = \1\.\2"],
    ),
    // Not one kind: the CPU needs twice the time for the second one, and the middle of two groups of
    // times says nothing.
    ("very common text", By::Either, "{}", &["e"]),
    ("very common class", By::Either, "{}", &[r"\d+"]),
    // No text to look for in a few pieces, so only the card can tell that PCRE2 has too much to check:
    // it is asked once.
    ("comes back", By::Either, "{}", &[r"(?<!x)\d+"]),
];

/// The MCP server and the background process behind it, on a port of its own.
struct Side {
    exe: PathBuf,
    port: u16,
    mcp: Child,
    to: ChildStdin,
    from: BufReader<ChildStdout>,
}

impl Side {
    fn start(exe: &Path, root: &str, switch: Option<&Path>) -> Res<Side> {
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
            .local_addr()?
            .port();
        let mut command = Command::new(exe);
        command
            .args(["mcp", "--root", root])
            .env("TESSEL_SEARCH_PORT", port.to_string())
            .env_remove("TESSEL_SEARCH_GPU_FILE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if let Some(switch) = switch {
            command.env("TESSEL_SEARCH_GPU_FILE", switch);
        }
        let mut mcp = command.spawn()?;
        let to = mcp.stdin.take().ok_or("no stdin")?;
        let from = BufReader::new(mcp.stdout.take().ok_or("no stdout")?);
        Ok(Side {
            exe: exe.to_path_buf(),
            port,
            mcp,
            to,
            from,
        })
    }

    /// The answer to a search, and the milliseconds it took.
    fn ask(&mut self, arguments: &Value) -> Res<(f64, String)> {
        let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "search", "arguments": arguments } });
        let line = format!("{call}\n");
        let mut answer = String::new();
        let asked = Instant::now();
        self.to.write_all(line.as_bytes())?;
        self.to.flush()?;
        self.from.read_line(&mut answer)?;
        let ms = asked.elapsed().as_secs_f64() * 1000.0;
        let answer: Value = serde_json::from_str(&answer)?;
        let text = answer["result"]["content"][0]["text"].as_str();
        Ok((ms, text.ok_or("an answer with no text")?.to_string()))
    }

    /// What the background process says of the card: its state, and the text for a person.
    fn card(&self) -> Res<(String, String)> {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port))?;
        let hello = json!({ "version": env!("CARGO_PKG_VERSION"), "gpu": "status" });
        writeln!(stream, "TESSEL-SEARCH {hello}")?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line)?;
        let greeting: Value = serde_json::from_str(&line)?;
        let of = |key: &str| greeting["gpu"][key].as_str().map(str::to_string);
        of("state")
            .zip(of("text"))
            .ok_or_else(|| "this tessel-search knows no card".into())
    }

    /// How many searches the card answered.
    fn answered(&self) -> Res<usize> {
        let (_, text) = self.card()?;
        let count = text
            .split_once("Searches: ")
            .and_then(|(_, rest)| rest.split_once(" on the card"))
            .ok_or("the status names no searches")?;
        Ok(count.0.replace(',', "").parse()?)
    }
}

impl Drop for Side {
    fn drop(&mut self) {
        let _ = Command::new(&self.exe)
            .arg("stop")
            .env("TESSEL_SEARCH_PORT", self.port.to_string())
            .stdout(Stdio::null())
            .status();
        let _ = self.mcp.kill();
        let _ = self.mcp.wait();
    }
}

/// The time of all processors so far: idle, and all of it.
#[cfg(windows)]
fn processors() -> (u64, u64) {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemTimes(idle: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    }
    let (mut idle, mut kernel, mut user) = (0, 0, 0);
    // SAFETY: three numbers of the size of a FILETIME. The kernel's time holds the idle time.
    unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
    (idle, kernel + user)
}

#[cfg(not(windows))]
fn processors() -> (u64, u64) {
    (0, 0)
}

fn at(times: &mut [f64], share: f64) -> f64 {
    times.sort_by(f64::total_cmp);
    times[((times.len() - 1) as f64 * share).round() as usize]
}

fn arguments(kind: &Kind, round: usize) -> Res<Value> {
    let (_, _, rest, patterns) = kind;
    let mut arguments: Value = serde_json::from_str(rest)?;
    arguments["pattern"] = patterns[round % patterns.len()].into();
    Ok(arguments)
}

fn measure(exe: &Path, root: &str, rounds: usize, switch: &Path) -> Res<bool> {
    std::fs::write(switch, "on")?;
    let mut cpu = Side::start(exe, root, None)?;
    let mut card = Side::start(exe, root, Some(switch))?;
    // The first round reads the folder, and the posting lists come a moment after it.
    for round in 0..2 {
        for kind in &KINDS {
            for patterns in 0..kind.3.len() {
                let asked = arguments(kind, patterns)?;
                cpu.ask(&asked)?;
                card.ask(&asked)?;
            }
        }
        std::thread::sleep(Duration::from_secs(3 - round));
    }
    let started = Instant::now();
    loop {
        let (state, text) = card.card()?;
        if state == "ready" {
            println!("{text}\n");
            break;
        }
        if state != "starting" && started.elapsed() > Duration::from_secs(10)
            || started.elapsed() > Duration::from_secs(60)
        {
            return Err(format!("the card is not ready\n{text}").into());
        }
        card.ask(&arguments(&KINDS[2], 0)?)?;
        std::thread::sleep(Duration::from_millis(250));
    }

    let mut times = vec![(Vec::new(), Vec::new(), 0); KINDS.len()];
    let mut good = true;
    let before = processors();
    for round in 0..rounds {
        for (kind, (on_cpu, on_card, answered)) in KINDS.iter().zip(&mut times) {
            let asked = arguments(kind, round)?;
            let count = card.answered()?;
            // Who is asked first changes from round to round.
            let ((slow, one), (fast, other)) = if round % 2 == 0 {
                (cpu.ask(&asked)?, card.ask(&asked)?)
            } else {
                let fast = card.ask(&asked)?;
                (cpu.ask(&asked)?, fast)
            };
            *answered += card.answered()? - count;
            on_cpu.push(slow);
            on_card.push(fast);
            if one != other {
                good = false;
                println!("DIFFERENT: {asked}");
            }
        }
    }
    let after = processors();
    println!("| Question | CPU, p50 / p95 | Card, p50 / p95 | Answered by the card |");
    println!("|---|---|---|---|");
    for ((name, by, ..), (on_cpu, on_card, answered)) in KINDS.iter().zip(&mut times) {
        println!(
            "| {name} | {:.2} / {:.2} ms | {:.2} / {:.2} ms | {answered} of {rounds} |",
            at(on_cpu, 0.5),
            at(on_cpu, 0.95),
            at(on_card, 0.5),
            at(on_card, 0.95),
        );
        // A busy PC, and a card that takes new texts, give some of them back.
        if *by == By::Card && *answered * 2 < rounds || *by == By::Cpu && *answered > 0 {
            good = false;
            println!("WRONG WAY: {name}");
        }
    }
    let all = (after.1 - before.1).max(1) as f64;
    let idle = (after.0 - before.0) as f64;
    println!("\nProcessors busy: {:.0}%", 100.0 * (1.0 - idle / all));
    println!("{}", card.card()?.1);
    Ok(good)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(exe), Some(root)) = (args.first(), args.get(1)) else {
        eprintln!("gpu_mcp <tessel-search executable> <root> [rounds]");
        return ExitCode::from(2);
    };
    let Ok(rounds) = args.get(2).map_or(Ok(25), |rounds| rounds.parse()) else {
        eprintln!("rounds is a number");
        return ExitCode::from(2);
    };
    let switch = std::env::temp_dir().join(format!("tessel-search-gpu-{}", std::process::id()));
    let ended = measure(Path::new(exe), root, rounds, &switch);
    let _ = std::fs::remove_file(&switch);
    match ended {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(2)
        }
    }
}
