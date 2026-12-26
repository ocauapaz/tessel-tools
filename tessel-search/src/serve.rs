//! The background process: one for the user, whatever the number of clients. It holds every
//! index, so a new session finds its folder already read, and the text is in memory once. It
//! answers the MCP clients (`client.rs`) and the brain page on one port of this machine alone.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tessel_search::gpu::keeper;
use tessel_search::index::{self, Snapshot};
use tessel_search::search::Mode;
use tessel_search::walk::Rules;

use crate::feed::Feed;
#[cfg(windows)]
use crate::handoff::{self, Loan, Pipes, Room};
use crate::install;
use crate::mcp::Server;
use crate::roots;

/// The first word of an MCP client's connection; anything else is a browser's.
pub const HELLO: &str = "TESSEL-SEARCH ";
const DEFAULT_PORT: u16 = 58_790;
/// How long the process stays with no client and no page open.
const IDLE: Duration = Duration::from_secs(30 * 60);
/// The longest request line or header line a browser may send.
const MAX_LINE: u64 = 16 * 1024;
const PAGE: &str = include_str!("../web/brain.html");

pub fn port() -> Result<u16, String> {
    match std::env::var("TESSEL_SEARCH_PORT") {
        Err(_) => Ok(DEFAULT_PORT),
        Ok(value) => value
            .parse()
            .map_err(|_| format!("TESSEL_SEARCH_PORT is not a port: {value}")),
    }
}

pub fn address(port: u16) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)
}

/// The switch file of the search on the graphics card, for the process on this port. None: that one
/// never uses the card. Only the user's own process does, on the default port, because each one
/// that did would take the VRAM again. `TESSEL_SEARCH_GPU_FILE` names another file for a test or a
/// measurement, and with it a process on any port may.
pub fn gpu_switch(port: u16) -> Result<Option<PathBuf>, String> {
    let named = std::env::var_os("TESSEL_SEARCH_GPU_FILE");
    switch_of(port, named, install::home)
}

fn switch_of(
    port: u16,
    named: Option<OsString>,
    home: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<Option<PathBuf>, String> {
    if let Some(file) = named.filter(|file| !file.is_empty()).map(PathBuf::from) {
        // The client and the background process work in different folders.
        return if file.is_absolute() {
            Ok(Some(file))
        } else {
            let file = file.display();
            Err(format!(
                "TESSEL_SEARCH_GPU_FILE is not an absolute path: {file}"
            ))
        };
    }
    if port != DEFAULT_PORT {
        return Ok(None);
    }
    Ok(Some(home()?.join(".tessel-search").join("gpu")))
}

/// What a process that never uses the card says of it.
pub fn no_card() -> String {
    format!("GPU search: off, only the background process on port {DEFAULT_PORT} uses the card")
}

/// The address of a folder's brain page.
pub fn page(root: &Path) -> Result<String, String> {
    let root: String = root
        .to_string_lossy()
        .replace('\\', "/")
        .bytes()
        .map(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'.' | b'-' | b'_' => {
                char::from(byte).to_string()
            }
            byte => format!("%{byte:02X}"),
        })
        .collect();
    Ok(format!("http://127.0.0.1:{}/?root={root}", port()?))
}

/// Adds the answer to one line of a client to a buffer; false for a line that wants none.
pub type Answer = dyn Fn(&str, &mut Vec<u8>) -> bool + Send + Sync;

struct Host {
    port: u16,
    feed: Arc<Feed>,
    /// The clients and pages connected now.
    open: AtomicUsize,
    last_closed: Mutex<Instant>,
    /// The pipes that clients lent, for a stop.
    #[cfg(windows)]
    lent: Mutex<Vec<std::sync::Weak<Pipes>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Counts a connection until it is dropped.
struct Guest<'a>(&'a Host);

impl<'a> Guest<'a> {
    fn new(host: &'a Host) -> Guest<'a> {
        host.open.fetch_add(1, Ordering::SeqCst);
        Guest(host)
    }
}

impl Drop for Guest<'_> {
    fn drop(&mut self) {
        *lock(&self.0.last_closed) = Instant::now();
        self.0.open.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Runs the process until it has been idle for `IDLE` or a client stops it. When another one
/// already has the port, there is nothing to do.
pub fn serve() -> Result<(), String> {
    let port = port()?;
    let started = Instant::now();
    let listener = loop {
        match TcpListener::bind(address(port)) {
            Ok(listener) => break listener,
            // A client that looks whether the port is free holds it for a moment.
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                if started.elapsed() > Duration::from_millis(200) {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => return Err(format!("Could not listen on port {port}: {error}")),
        }
    };
    crate::process::answer_first();
    // Without a home folder there is no switch, so the card stays off; `tessel-search gpu` says
    // why.
    if let Ok(Some(switch)) = gpu_switch(port) {
        keeper::start(switch);
    }
    let host = host_on(listener)?;
    loop {
        std::thread::sleep(Duration::from_secs(30));
        let idle = lock(&host.last_closed).elapsed();
        if host.open.load(Ordering::SeqCst) == 0 && idle >= IDLE {
            keeper::leave();
            // A client can come at this moment.
            #[cfg(windows)]
            keep_pipes(&host);
            return Ok(());
        }
    }
}

/// Before this process ends: what clients lent is read no more, and no other pipes are taken. A
/// request that was read when a thread ends in the middle of that read would be lost.
#[cfg(windows)]
fn keep_pipes(host: &Host) {
    let lent = lock(&host.lent);
    // One wait for all of them: `stop` in the client gives up after ten seconds.
    let until = Instant::now() + handoff::STOP_WAIT;
    for pipes in lent.iter().filter_map(std::sync::Weak::upgrade) {
        let left = until.saturating_duration_since(Instant::now());
        // Never none: each read must still be ended.
        pipes.stop(left.max(Duration::from_millis(50)));
    }
    std::mem::forget(lent);
}

/// Answers every connection of `listener`, each on its own thread.
fn host_on(listener: TcpListener) -> Result<Arc<Host>, String> {
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let host = Arc::new(Host {
        port,
        feed: Arc::new(Feed::default()),
        open: AtomicUsize::new(0),
        last_closed: Mutex::new(Instant::now()),
        #[cfg(windows)]
        lent: Mutex::default(),
    });
    let accepting = Arc::clone(&host);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let host = Arc::clone(&accepting);
            std::thread::spawn(move || {
                let _guest = Guest::new(&host);
                // A connection that broke has no one left to tell.
                let _ = answer(&host, stream);
            });
        }
    });
    Ok(host)
}

fn answer(host: &Host, stream: TcpStream) -> std::io::Result<()> {
    stream.set_nodelay(true)?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut first = String::new();
    (&mut reader).take(MAX_LINE).read_line(&mut first)?;
    match first.strip_prefix(HELLO) {
        Some(hello) => answer_client(host, hello, reader, stream),
        None => answer_browser(host, &first, reader, stream),
    }
}

/// Reads a folder ahead of its first call, in the background.
fn warm(root: &Path) {
    if roots::check(root).is_err() || !root.is_dir() {
        return;
    }
    let root = root.to_path_buf();
    std::thread::spawn(move || {
        let index = index::shared(&root, Rules::Any);
        // What fails here fails again, and is told, in the call that needs it.
        if index.warm().is_ok() {
            let _ = index
                .snapshot()
                .and_then(|snapshot| index.graph(&snapshot).map(|_| ()));
        }
    });
}

fn answer_client(
    host: &Host,
    hello: &str,
    mut reader: BufReader<TcpStream>,
    mut stream: TcpStream,
) -> std::io::Result<()> {
    let hello: Value = serde_json::from_str(hello).map_err(std::io::Error::other)?;
    let mut greeting = json!({ "version": env!("CARGO_PKG_VERSION") });
    let gpu = hello["gpu"].as_str();
    if let Some(word) = gpu {
        greeting["gpu"] = match keeper::command(word) {
            Some(status) => json!({ "state": status.state, "text": status.text }),
            None => json!({ "state": "off", "text": no_card() }),
        };
    }
    // A client of a version that lends its pipes asks for the place to lend them in.
    #[cfg(windows)]
    let room = if hello["handoff"] == handoff::LAYOUT {
        let room = Room::new().map(Arc::new);
        // Without a section the lines go over the connection, and the client tells why.
        greeting["handoff"] = room
            .as_ref()
            .map_or_else(|error| json!(error.to_string()), |room| room.place());
        room.ok()
    } else {
        None
    };
    writeln!(stream, "{greeting}")?;
    if gpu.is_some() {
        return Ok(());
    }
    if hello["stop"] == true {
        // The client closes once it has read the line above, which an exit now could lose.
        let _ = reader.read_line(&mut String::new());
        keeper::leave();
        #[cfg(windows)]
        keep_pipes(host);
        std::process::exit(0);
    }
    let root = PathBuf::from(hello["root"].as_str().unwrap_or(""));
    warm(&root);
    let server = Server::new(root, Arc::clone(&host.feed));
    let answered: Arc<Answer> = Arc::new(move |line, answer| server.answer_line(line, answer));
    // Kept from one answer to the next.
    let mut answer = Vec::new();
    // Dropped before the connection, whose end tells the client that it has its pipes back.
    #[cfg(windows)]
    let mut _loan: Option<Loan> = None;
    for line in reader.lines() {
        let line = line?;
        #[cfg(windows)]
        if let Some(room) = room.as_ref().filter(|_| line == handoff::LENT) {
            // Before the new one: its end stops every read of this process on the same pipe.
            drop(_loan.take());
            // Held from before the first read, so that a stop finds the pipes or keeps them unread.
            let mut lent = lock(&host.lent);
            match Loan::take(room, &answered, &stream) {
                Some(Ok(loan)) => {
                    lent.retain(|pipes| pipes.strong_count() > 0);
                    lent.push(loan.pipes());
                    drop(lent);
                    _loan = Some(loan);
                    continue;
                }
                Some(Err(error)) => {
                    writeln!(stream, "{error}")?;
                    continue;
                }
                None => {}
            }
        }
        answer.clear();
        if answered(&line, &mut answer) {
            answer.push(b'\n');
            stream.write_all(&answer)?;
        }
    }
    Ok(())
}

fn percent_decoded(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((byte, after)) = rest.split_first() {
        let code = after
            .get(..2)
            .and_then(|two| std::str::from_utf8(two).ok())
            .and_then(|two| u8::from_str_radix(two, 16).ok());
        match (byte, code) {
            (b'%', Some(code)) => {
                bytes.push(code);
                rest = &after[2..];
            }
            (b'+', _) => {
                bytes.push(b' ');
                rest = after;
            }
            _ => {
                bytes.push(*byte);
                rest = after;
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Whether the page that asks is this process's own. Another site can make a browser send a
/// request here, or name a host that leads here, and must read nothing.
fn own_page(port: u16, headers: &HashMap<String, String>) -> bool {
    let own = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    let host = headers.get("host").is_some_and(|host| own.contains(host));
    let origin = headers.get("origin").is_none_or(|origin| {
        own.iter()
            .any(|own| origin.strip_prefix("http://") == Some(own))
    });
    let site = headers
        .get("sec-fetch-site")
        .is_none_or(|site| site == "same-origin" || site == "none");
    host && origin && site
}

fn answer_browser(
    host: &Host,
    first: &str,
    mut reader: BufReader<TcpStream>,
    mut stream: TcpStream,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut headers = HashMap::new();
    for _ in 0..100 {
        let mut line = String::new();
        (&mut reader).take(MAX_LINE).read_line(&mut line)?;
        let Some((name, value)) = line.trim_end().split_once(':') else {
            break;
        };
        headers.insert(name.to_ascii_lowercase(), value.trim().to_string());
    }
    let mut words = first.split(' ');
    let (method, target) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    if method != "GET" || !own_page(host.port, &headers) {
        return respond(&mut stream, "403 Forbidden", "text/plain", b"Forbidden");
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let query: HashMap<&str, String> = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(name, value)| (name, percent_decoded(value)))
        .collect();
    let root = || -> Result<PathBuf, String> {
        let root = PathBuf::from(query.get("root").ok_or("root is missing")?);
        roots::check(&root)?;
        if root.is_dir() {
            Ok(root)
        } else {
            Err(format!("{} is not a folder.", root.display()))
        }
    };
    let found = match path {
        "/" => {
            let page = PAGE.as_bytes();
            return respond(&mut stream, "200 OK", "text/html; charset=utf-8", page);
        }
        "/api/roots" => Ok(open_roots()),
        "/api/graph" => root().and_then(|root| graph(&root)),
        "/api/outline" => root().and_then(|root| {
            let path = query.get("path").ok_or("path is missing")?;
            outline(&root, path)
        }),
        "/api/search" => root().and_then(|root| {
            let text = query.get("text").ok_or("text is missing")?;
            search(&root, text)
        }),
        "/api/events" => match root() {
            Ok(root) => return events(host, &root, stream),
            Err(error) => Err(error),
        },
        _ => return respond(&mut stream, "404 Not Found", "text/plain", b"Not found"),
    };
    let (status, body) = match found {
        Ok(body) => ("200 OK", body),
        Err(error) => ("400 Bad Request", json!({ "error": error })),
    };
    let body = body.to_string();
    respond(&mut stream, status, "application/json", body.as_bytes())
}

fn respond(stream: &mut TcpStream, status: &str, kind: &str, body: &[u8]) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
         Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; \
         style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)
}

fn open_roots() -> Value {
    let roots = index::open_roots().into_iter().map(|(root, files, bytes)| {
        json!({ "root": root.to_string_lossy(), "files": files, "bytes": bytes })
    });
    json!({ "version": env!("CARGO_PKG_VERSION"), "roots": roots.collect::<Vec<_>>() })
}

fn graph(root: &Path) -> Result<Value, String> {
    let started = Instant::now();
    let index = index::shared(root, Rules::Any);
    index.warm()?;
    let snapshot = index.snapshot()?;
    let graph = index.graph(&snapshot)?;
    let mut symbols = Vec::with_capacity(snapshot.len());
    for entry in snapshot.iter() {
        symbols.push(entry.outline(root)?.outline.symbols.len());
    }
    Ok(json!({
        "root": root.to_string_lossy(),
        "files": snapshot.iter().map(|entry| entry.path.as_str()).collect::<Vec<_>>(),
        "sizes": snapshot.iter().map(|entry| entry.stamp.size.max(0.0) as u64).collect::<Vec<_>>(),
        "symbols": symbols,
        "links": graph.links.iter().flat_map(|(from, to)| [*from, *to]).collect::<Vec<u32>>(),
        "bytes": snapshot.iter().map(|entry| entry.held_bytes()).sum::<usize>(),
        "ms": started.elapsed().as_secs_f64() * 1000.0,
    }))
}

fn outline(root: &Path, path: &str) -> Result<Value, String> {
    let snapshot = index::shared(root, Rules::Any).snapshot()?;
    let at = snapshot
        .binary_search_by(|entry| entry.path.as_str().cmp(path))
        .map_err(|_| format!("{path} is not a file of the index."))?;
    let kept = snapshot[at].outline(root)?;
    let symbols = kept
        .outline
        .symbols
        .iter()
        .take(500)
        .map(|symbol| json!([symbol.line, symbol.kind, symbol.name]))
        .collect::<Vec<_>>();
    Ok(json!({ "symbols": symbols }))
}

/// The files that hold a text, in either case.
fn search(root: &Path, text: &str) -> Result<Value, String> {
    if text.is_empty() {
        return Err("text is empty".to_string());
    }
    let started = Instant::now();
    let index = index::shared(root, Rules::Any);
    let snapshot = index.snapshot()?;
    let pattern = format!("(?i){}", regex::escape(text));
    let found = index.search((&*snapshot).into(), &pattern, Mode::Files, usize::MAX)?;
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    Ok(json!({
        "files": found.files.iter().map(|(entry, _)| entry.path.as_str()).collect::<Vec<_>>(),
        "ms": ms,
    }))
}

/// The files that differ between two snapshots, both sorted: changed or new ones, and gone ones.
fn differences(old: &Snapshot, new: &Snapshot) -> (Vec<String>, Vec<String>) {
    let (mut changed, mut gone) = (Vec::new(), Vec::new());
    let (mut a, mut b) = (0, 0);
    loop {
        match (old.get(a), new.get(b)) {
            (None, None) => return (changed, gone),
            (Some(before), after) if after.is_none_or(|after| before.path < after.path) => {
                gone.push(before.path.clone());
                a += 1;
            }
            (Some(before), Some(after)) if before.path == after.path => {
                if !Arc::ptr_eq(before, after) {
                    changed.push(after.path.clone());
                }
                a += 1;
                b += 1;
            }
            (_, Some(after)) => {
                changed.push(after.path.clone());
                b += 1;
            }
            // The second arm took every case with a file left in the old list alone.
            (Some(_), None) => a += 1,
        }
    }
}

/// What happens in a root, as server-sent events, until the page closes.
fn events(host: &Host, root: &Path, mut stream: TcpStream) -> std::io::Result<()> {
    stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\n\
          Connection: close\r\n\r\n: open\n\n",
    )?;
    let heard = host.feed.listen();
    let index = index::shared(root, Rules::Any);
    let mut seen = index.snapshot().map_err(std::io::Error::other)?;
    let mut send = |event: &str| write!(stream, "data: {event}\n\n");
    let mut last = Instant::now();
    loop {
        match heard.recv_timeout(Duration::from_millis(500)) {
            Ok(event) => send(&event)?,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
        if last.elapsed() < Duration::from_secs(1) {
            continue;
        }
        last = Instant::now();
        let now = index.snapshot().map_err(std::io::Error::other)?;
        let (changed, gone) = if Arc::ptr_eq(&seen, &now) {
            Default::default()
        } else {
            differences(&seen, &now)
        };
        seen = now;
        // An empty event too: it is how a closed page is found.
        send(
            &json!({
                "kind": "change", "root": root.to_string_lossy(), "total": changed.len() + gone.len(),
                "changed": &changed[..changed.len().min(400)], "gone": &gone[..gone.len().min(400)],
            })
            .to_string(),
        )?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Running {
        host: Arc<Host>,
        root: PathBuf,
    }

    impl Running {
        fn new(name: &str) -> Running {
            let root = std::env::temp_dir()
                .join(format!("tessel-search-serve-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("src")).expect("folder");
            fs::write(
                root.join("src/a.ts"),
                "import \"./b\";\nexport const a = 1;\n",
            )
            .expect("a");
            fs::write(root.join("src/b.ts"), "export const bee = 1;\n").expect("b");
            let listener = TcpListener::bind(address(0)).expect("a port");
            let host = host_on(listener).expect("host");
            Running { host, root }
        }

        fn open(&self) -> TcpStream {
            TcpStream::connect(address(self.host.port)).expect("connection")
        }

        fn get(&self, target: &str, headers: &str) -> String {
            let mut stream = self.open();
            let port = self.host.port;
            write!(
                stream,
                "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{headers}\r\n"
            )
            .expect("request");
            let mut answer = String::new();
            stream.read_to_string(&mut answer).expect("answer");
            answer
        }

        fn query(&self) -> String {
            self.root
                .to_string_lossy()
                .replace('\\', "%5C")
                .replace(':', "%3A")
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn a_client_calls_tools_over_the_port() {
        let running = Running::new("client");
        let mut stream = running.open();
        let mut reader = BufReader::new(stream.try_clone().expect("stream"));
        let mut line = String::new();
        writeln!(
            stream,
            "{HELLO}{}",
            json!({ "version": "0", "root": running.root })
        )
        .expect("hello");
        reader.read_line(&mut line).expect("greeting");
        let greeting: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(greeting["version"], env!("CARGO_PKG_VERSION"));
        let call = json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": "links", "arguments": { "path": "src/b.ts" } } });
        writeln!(stream, "{call}").expect("call");
        line.clear();
        reader.read_line(&mut line).expect("answer");
        let answer: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(answer["id"], 7);
        assert_eq!(
            answer["result"]["content"][0]["text"],
            "Imports (0):\n\n\nImported by (1):\nsrc/a.ts"
        );
    }

    #[test]
    fn a_process_without_a_switch_file_says_that_it_never_uses_the_card() {
        let running = Running::new("gpu");
        for word in ["on", "off", "status"] {
            let mut stream = running.open();
            writeln!(stream, "{HELLO}{}", json!({ "version": "0", "gpu": word })).expect("hello");
            // One line, then the end: such a client asks nothing more.
            let mut answer = String::new();
            stream.read_to_string(&mut answer).expect("answer");
            let greeting: Value = serde_json::from_str(&answer).expect("json");
            assert_eq!(greeting["version"], env!("CARGO_PKG_VERSION"));
            assert_eq!(greeting["gpu"]["state"], "off");
            assert_eq!(greeting["gpu"]["text"], no_card());
        }
    }

    #[test]
    fn only_the_users_own_process_has_the_switch_of_the_home_folder() {
        let absolute = std::env::temp_dir().join("a-switch");
        let home = || Ok(PathBuf::from("home"));
        let of = |port, named: Option<&Path>| switch_of(port, named.map(OsString::from), home);
        let own = Path::new("home").join(".tessel-search").join("gpu");
        assert_eq!(of(DEFAULT_PORT, None), Ok(Some(own.clone())));
        assert_eq!(of(DEFAULT_PORT, Some(Path::new(""))), Ok(Some(own)));
        assert_eq!(of(DEFAULT_PORT + 1, None), Ok(None));
        for port in [DEFAULT_PORT, DEFAULT_PORT + 1] {
            assert_eq!(of(port, Some(&absolute)), Ok(Some(absolute.clone())));
            assert!(of(port, Some(Path::new("a-switch"))).is_err());
        }
    }

    #[test]
    fn the_page_reads_the_graph_and_another_site_reads_nothing() {
        let running = Running::new("page");
        assert!(running.get("/", "").contains("text/html"));
        let target = format!("/api/graph?root={}", running.query());
        let answer = running.get(&target, "");
        let body = answer.split_once("\r\n\r\n").expect("body").1;
        let graph: Value = serde_json::from_str(body).expect("json");
        assert_eq!(graph["files"], json!(["src/a.ts", "src/b.ts"]));
        assert_eq!(graph["links"], json!([0, 1]));
        let found = running.get(
            &format!("/api/search?root={}&text=BEE", running.query()),
            "",
        );
        assert!(found.contains("src/b.ts"), "{found}");
        for foreign in [
            "Origin: https://evil.example\r\n",
            "Sec-Fetch-Site: cross-site\r\n",
        ] {
            assert!(
                running.get(&target, foreign).starts_with("HTTP/1.1 403"),
                "{foreign}"
            );
        }
        let mut stream = running.open();
        write!(
            stream,
            "GET {target} HTTP/1.1\r\nHost: evil.example\r\n\r\n"
        )
        .expect("request");
        let mut answer = String::new();
        stream.read_to_string(&mut answer).expect("answer");
        assert!(answer.starts_with("HTTP/1.1 403"));
        assert!(running
            .get("/api/graph?root=C%3A%5C", "")
            .starts_with("HTTP/1.1 400"));
    }

    #[test]
    fn an_open_page_hears_a_change() {
        let running = Running::new("events");
        let mut stream = running.open();
        write!(
            stream,
            "GET /api/events?root={} HTTP/1.1\r\nHost: localhost:{}\r\n\r\n",
            running.query(),
            running.host.port
        )
        .expect("request");
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .expect("timeout");
        let mut lines = BufReader::new(stream).lines().map_while(Result::ok);
        // The first event says the page's snapshot is taken.
        assert!(lines.any(|line| line.starts_with("data: ")));
        fs::write(running.root.join("src/c.ts"), "export const c = 1;\n").expect("c");
        assert!(lines.any(|line| line.contains("src/c.ts")));
    }
}
