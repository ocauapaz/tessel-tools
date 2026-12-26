//! The MCP server a client starts: a thin link from its stdio to the background process
//! (`serve.rs`), which it starts when there is none. On Windows it lends its own pipes to that
//! process (`handoff.rs`) and only waits; what it cannot lend it carries over the connection.

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tessel_search::gpu::keeper;

#[cfg(windows)]
use crate::handoff::{self, Room};
use crate::mcp::failure;
use crate::process;
use crate::serve::{address, gpu_switch, no_card, port, HELLO};

/// How long the background process has to start, on a busy machine.
const START_WAIT: Duration = Duration::from_secs(10);
/// How long a port in use may answer with an error before it counts as another program's, and an
/// older version may take it back in an update.
const HANDS_WAIT: Duration = Duration::from_secs(3);
/// How long the graphics card has to start: 0.3 to 3 s, and the background process gives up after
/// 30.
const CARD_WAIT: Duration = Duration::from_secs(40);

struct Link {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    version: String,
    /// How the search on the graphics card is, in one word and in full, when the hello asked for
    /// it.
    gpu: Option<(String, String)>,
    /// Where the background process takes our pipes; None when it takes none.
    #[cfg(windows)]
    room: Option<Room>,
}

/// Who has the pipes after `Link::lend`.
#[cfg(windows)]
enum Pipes {
    /// This process, to carry the next line itself.
    Ours,
    /// This process, because the background process ended.
    Orphaned,
    /// Nobody: the caller closed them.
    Closed,
}

impl Link {
    /// Connects to the background process; None when nothing listens.
    fn open(hello: &Value) -> Result<Option<Link>, String> {
        let port = port()?;
        // Windows takes two seconds to refuse a connection to a free port, and no time to bind it.
        if TcpListener::bind(address(port)).is_ok() {
            return Ok(None);
        }
        let wait = Duration::from_secs(2);
        let stream = TcpStream::connect_timeout(&address(port).into(), wait)
            .map_err(|error| format!("Could not connect to port {port}: {error}"))?;
        Link::greet(stream, hello).map(Some)
    }

    /// Says who connects, and reads the version of the process that answers.
    fn greet(mut stream: TcpStream, hello: &Value) -> Result<Link, String> {
        let port = port()?;
        let failed = |error: std::io::Error| {
            format!(
                "Port {port} is taken by something that is not tessel-search ({error}). Set \
                 TESSEL_SEARCH_PORT to a free port."
            )
        };
        stream.set_nodelay(true).map_err(failed)?;
        writeln!(stream, "{HELLO}{hello}").map_err(failed)?;
        let mut reader = BufReader::new(stream.try_clone().map_err(failed)?);
        // Set and cleared on the handle that reads: Windows keeps a limit for each handle, so one
        // cleared on `stream` stays on its copy and cuts every answer that takes longer.
        let limit = Some(Duration::from_secs(5));
        reader.get_ref().set_read_timeout(limit).map_err(failed)?;
        let mut line = String::new();
        reader.read_line(&mut line).map_err(failed)?;
        let greeting: Value =
            serde_json::from_str(&line).map_err(|error| failed(std::io::Error::other(error)))?;
        reader.get_ref().set_read_timeout(None).map_err(failed)?;
        let word = |value: &Value| value.as_str().unwrap_or("").to_string();
        let gpu = &greeting["gpu"];
        Ok(Link {
            stream,
            reader,
            version: word(&greeting["version"]),
            gpu: (gpu.is_object()).then(|| (word(&gpu["state"]), word(&gpu["text"]))),
            #[cfg(windows)]
            room: greeting
                .get("handoff")
                .and_then(|place| Room::at(place).map_err(|error| told(&error)).ok()),
        })
    }

    /// Lends our pipes to the background process until it ends or gives them back. `read` is what
    /// was read and not asked yet, before and after.
    #[cfg(windows)]
    fn lend(&mut self, read: &mut Vec<u8>) -> Pipes {
        let Some(room) = self.room.as_ref().filter(|room| room.lend(read)) else {
            return Pipes::Ours;
        };
        let mut word = String::new();
        // An error is the same end: that process is gone, or closed its side of everything.
        let _ = writeln!(self.stream, "{}", handoff::LENT);
        let _ = self.reader.read_line(&mut word);
        let torn;
        (*read, torn) = room.unanswered();
        if torn {
            // Half an answer can be in the pipe: the next one starts on a line of its own. Where
            // the pipe holds none or a whole one, the caller reads an empty batch.
            println!("[]");
        }
        match word.trim_end() {
            handoff::OVER => Pipes::Closed,
            handoff::BACK => Pipes::Ours,
            "" => Pipes::Orphaned,
            error => {
                told(&error);
                self.room = None;
                Pipes::Ours
            }
        }
    }

    /// Connects, starting the background process when there is none. In an update the port changes hands:
    /// the old process ends on us, or another client that looks whether the port is free holds it.
    fn ensure(hello: &Value) -> Result<Link, String> {
        let started = Instant::now();
        loop {
            match Link::open_or_start(hello) {
                Err(_) if started.elapsed() < HANDS_WAIT => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                done => return done,
            }
        }
    }

    fn open_or_start(hello: &Value) -> Result<Link, String> {
        if let Some(link) = Link::open(hello)? {
            return Ok(link);
        }
        process::start_background()?;
        let started = Instant::now();
        while started.elapsed() < START_WAIT {
            // Not `open`: to bind the port here can take it from the process that starts.
            let wait = Duration::from_millis(100);
            match TcpStream::connect_timeout(&address(port()?).into(), wait) {
                Ok(stream) => return Link::greet(stream, hello),
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        Err("The background process of tessel-search did not start.".to_string())
    }

    /// Sends one request and reads its answer.
    fn ask(&mut self, request: &str) -> std::io::Result<String> {
        self.stream.write_all(format!("{request}\n").as_bytes())?;
        let mut answer = String::new();
        if self.reader.read_line(&mut answer)? == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        Ok(answer)
    }

    /// Waits for the end of the process that was asked to stop. Its end closes the connection; the
    /// port does not tell it, because another process can hold it at once.
    fn ended(mut self) -> std::io::Result<()> {
        // The process waits for our end before it goes.
        self.stream.shutdown(Shutdown::Write)?;
        self.reader.get_ref().set_read_timeout(Some(START_WAIT))?;
        match self.reader.read_line(&mut String::new()) {
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                Err(error)
            }
            // Windows resets the connection of a process that ends.
            _ => Ok(()),
        }
    }
}

/// Tells the client's log why each line takes the longer way.
#[cfg(windows)]
fn told(error: &dyn std::fmt::Display) {
    eprintln!("tessel-search: the background process cannot take the pipes: {error}");
}

fn version_of(text: &str) -> Vec<u32> {
    text.split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

/// Stops the background process; false when none runs.
pub fn stop() -> Result<bool, String> {
    let Some(link) = Link::open(&json!({ "stop": true }))? else {
        return Ok(false);
    };
    link.ended()
        .map(|()| true)
        .map_err(|error| format!("The background process of tessel-search did not stop: {error}"))
}

/// Connects for a new session. An older background process gives way to this version; a newer
/// one, or one of this version, is used as it is.
fn connect(hello: &Value) -> Result<Link, String> {
    let mut older: Option<Instant> = None;
    loop {
        let link = Link::ensure(hello)?;
        // An older session that asks at this moment can start its own version again first.
        if version_of(&link.version) >= version_of(env!("CARGO_PKG_VERSION"))
            || older.get_or_insert_with(Instant::now).elapsed() > HANDS_WAIT
        {
            return Ok(link);
        }
        drop(link);
        stop()?;
    }
}

fn hello(root: &Path) -> Value {
    let hello = json!({ "version": env!("CARGO_PKG_VERSION"), "root": root.to_string_lossy() });
    #[cfg(windows)]
    let hello = {
        let mut hello = hello;
        hello["handoff"] = handoff::LAYOUT.into();
        hello
    };
    hello
}

/// Makes sure the background process runs, and that it reads `root`.
pub fn start(root: &Path) -> Result<(), String> {
    connect(&hello(root)).map(drop)
}

/// Switches the search on the graphics card on or off, or tells how it is (`status`). Err also when
/// the card is not ready after `on`.
pub fn gpu(word: &str) -> Result<String, String> {
    let hello = |word| json!({ "version": env!("CARGO_PKG_VERSION"), "gpu": word });
    let link = match word {
        "on" => Some(connect(&hello("on"))?),
        _ => Link::open(&hello(word))?,
    };
    let Some(link) = link else {
        return match gpu_switch(port()?)? {
            Some(switch) => keeper::without_process(&switch, word).map(|status| status.text),
            None => Ok(no_card()),
        };
    };
    // Its version does not tell: a build between two releases has the number of the last one.
    let (mut state, mut text) = link.gpu.ok_or(
        "The background process is older than this command. Run `tessel-search stop`, then try again.",
    )?;
    let started = Instant::now();
    while word == "on" && state == "starting" && started.elapsed() < CARD_WAIT {
        std::thread::sleep(Duration::from_millis(250));
        let link = Link::open(&hello("status"))?;
        (state, text) = link
            .and_then(|link| link.gpu)
            .ok_or("The background process ended while the card started.")?;
    }
    // An "off" that did not come to the disk is "stopped".
    if word == "on" && state != "ready" || word == "off" && state != "off" {
        return Err(text);
    }
    Ok(text)
}

/// Whether a message wants an answer, as the background process sees it: a notification has no id,
/// and a response no method.
fn request_id(line: &str) -> Option<Value> {
    let wanted = |message: &Value| {
        message.get("method").and_then(Value::as_str)?;
        message.get("id").cloned()
    };
    match serde_json::from_str::<Value>(line) {
        Ok(Value::Array(batch)) => batch.iter().find_map(wanted),
        Ok(message) => wanted(&message),
        // The background process answers a line that is no JSON with the error it has.
        Err(_) => Some(Value::Null),
    }
}

/// The next line of what was read, and then of `input`; None at its end.
fn next_line(input: &mut impl BufRead, read: &mut Vec<u8>) -> std::io::Result<Option<String>> {
    let mut seen = 0;
    let end = loop {
        if let Some(at) = memchr::memchr(b'\n', &read[seen..]) {
            break seen + at + 1;
        }
        seen = read.len();
        let more = input.fill_buf()?;
        let length = more.len();
        if length == 0 {
            break seen;
        }
        // All of it, so that nothing stays in the buffer when the pipes are lent.
        read.extend_from_slice(more);
        input.consume(length);
    };
    let rest = read.split_off(end);
    let line = String::from_utf8(std::mem::replace(read, rest)).map_err(std::io::Error::other)?;
    Ok((!line.is_empty()).then_some(line))
}

/// Reads requests from stdin and answers on stdout until stdin closes.
pub fn serve(root: &Path) -> Result<(), String> {
    let hello = hello(root);
    // Connected before the first request, so the folder is read while the client starts.
    let mut link = connect(&hello);
    let mut stdin = std::io::stdin().lock();
    let mut stdout = std::io::stdout();
    let mut read = Vec::new();
    loop {
        #[cfg(windows)]
        if let Ok(open) = &mut link {
            match open.lend(&mut read) {
                Pipes::Ours => {}
                Pipes::Orphaned => link = Err("The background process ended.".to_string()),
                Pipes::Closed => return Ok(()),
            }
        }
        let line = next_line(&mut stdin, &mut read).map_err(|error| error.to_string())?;
        let Some(line) = line else {
            return Ok(());
        };
        // Less its end, which the place in the error of a bad request counts.
        let line = line.lines().next().unwrap_or("");
        if line.trim().is_empty() {
            continue;
        }
        let Some(id) = request_id(line) else {
            continue;
        };
        let asked = match &mut link {
            Ok(open) => open.ask(line).map_err(|error| error.to_string()),
            Err(error) => Err(error.clone()),
        };
        let answer = asked.or_else(|_| {
            // It stopped since (an update, the user): every tool only reads, so ask again once.
            link = Link::ensure(&hello);
            match &mut link {
                Ok(open) => open.ask(line).map_err(|error| error.to_string()),
                Err(error) => Err(error.clone()),
            }
        });
        let answer = answer.unwrap_or_else(|error| {
            // An answer that still comes on this link would be read as the next request's.
            link = Err(error.clone());
            format!(
                "{}\n",
                failure(id, -32603, &format!("tessel-search: {error}"))
            )
        });
        stdout
            .write_all(answer.as_bytes())
            .and_then(|()| stdout.flush())
            .map_err(|error| error.to_string())?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_number_and_notifications_want_no_answer() {
        assert!(version_of("0.10.0") > version_of("0.9.9"));
        assert!(version_of("") < version_of("0.2.0"));
        assert_eq!(request_id("{\"id\":3,\"method\":\"ping\"}"), Some(json!(3)));
        assert_eq!(
            request_id("{\"method\":\"notifications/initialized\"}"),
            None
        );
        assert_eq!(request_id("{\"id\":3,\"result\":{}}"), None);
        assert_eq!(request_id("[{\"id\":3}]"), None);
        let batch = "[{\"method\":\"note\"},{\"id\":4,\"method\":\"ping\"}]";
        assert_eq!(request_id(batch), Some(json!(4)));
        assert_eq!(request_id("{bad"), Some(Value::Null));
    }

    #[test]
    fn a_line_comes_whole_and_the_reader_keeps_nothing_back() {
        let mut input = BufReader::with_capacity(4, "one\ntwo\r\nlast".as_bytes());
        let mut read = b"half ".to_vec();
        let mut next = |read: &mut Vec<u8>| {
            let line = next_line(&mut input, read).expect("text");
            assert!(input.buffer().is_empty());
            line
        };
        assert_eq!(next(&mut read).as_deref(), Some("half one\n"));
        assert_eq!(next(&mut read).as_deref(), Some("two\r\n"));
        assert_eq!(next(&mut read).as_deref(), Some("last"));
        assert_eq!(next(&mut read), None);
    }

    #[test]
    fn a_link_waits_for_a_slow_answer() {
        let listener = TcpListener::bind(address(0)).expect("a port");
        let place = listener.local_addr().expect("address");
        let daemon = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("client");
            let mut reader = BufReader::new(stream.try_clone().expect("stream"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("hello");
            writeln!(stream, "{}", json!({ "version": "0.0.0" })).expect("greeting");
            line.clear();
            reader.read_line(&mut line).expect("request");
            // Longer than the greeting may take.
            std::thread::sleep(Duration::from_millis(5_500));
            stream.write_all(line.as_bytes()).expect("answer");
        });
        let stream = TcpStream::connect(place).expect("connection");
        let mut link = Link::greet(stream, &json!({})).expect("link");
        assert_eq!(link.ask("slow").expect("answer"), "slow\n");
        daemon.join().expect("daemon");
    }

    #[test]
    fn a_stop_ends_with_the_process_and_not_with_its_port() {
        // Held to the end of the test, as by the process that another client starts at once.
        let listener = TcpListener::bind(address(0)).expect("a port");
        let stream =
            TcpStream::connect(listener.local_addr().expect("address")).expect("connection");
        let daemon = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("client");
            let mut reader = BufReader::new(stream.try_clone().expect("stream"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("hello");
            writeln!(stream, "{}", json!({ "version": "0.0.0" })).expect("greeting");
            line.clear();
            assert_eq!(reader.read_line(&mut line).expect("the client's end"), 0);
            listener
        });
        let link = Link::greet(stream, &json!({ "stop": true })).expect("link");
        let started = Instant::now();
        link.ended().expect("end");
        assert!(started.elapsed() < Duration::from_secs(5));
        daemon.join().expect("daemon");
    }
}
