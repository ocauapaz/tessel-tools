//! A client's session with the real program, on a port of its own: it outlives the background
//! process, and its end is the end of its pipes.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

const EXE: &str = env!("CARGO_BIN_EXE_tessel-search");

struct Place {
    root: PathBuf,
    port: String,
}

impl Place {
    fn new(name: &str) -> Place {
        let root = std::env::temp_dir().join(format!(
            "tessel-search-session-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("folder");
        fs::write(root.join("a.ts"), "export const bee = 1;\n").expect("file");
        let free = TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = free.local_addr().expect("address").port().to_string();
        Place { root, port }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(EXE);
        command
            .args(args)
            .current_dir(&self.root)
            .env("TESSEL_SEARCH_PORT", &self.port);
        command
    }

    /// A background process of the test's own, so that it can be killed.
    fn background(&self) -> Child {
        self.command(&["serve"]).spawn().expect("serve")
    }

    fn stop(&self) -> bool {
        self.command(&["stop"]).status().expect("stop").success()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.stop();
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct Client {
    process: Child,
    requests: ChildStdin,
    answers: BufReader<ChildStdout>,
}

impl Client {
    fn new(place: &Place) -> Client {
        let mut process = place
            .command(&["mcp"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("mcp");
        let requests = process.stdin.take().expect("stdin");
        let answers = BufReader::new(process.stdout.take().expect("stdout"));
        Client {
            process,
            requests,
            answers,
        }
    }

    fn send(&mut self, id: u32, pattern: &str) {
        writeln!(
            self.requests,
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"tools/call\",\"params\":{{\"name\":\"search\",\"arguments\":{{\"pattern\":\"{pattern}\"}}}}}}"
        )
        .expect("request");
    }

    fn answer(&mut self) -> String {
        let mut line = String::new();
        self.answers.read_line(&mut line).expect("answer");
        line
    }

    /// Its end, after which it starts no background process again.
    fn end(mut self) {
        drop(self.requests);
        self.process.wait().expect("its end");
    }

    fn finds(&mut self, id: u32) {
        self.send(id, "bee");
        let answer = self.answer();
        assert!(answer.contains(&format!("\"id\":{id},")), "{answer}");
        assert!(answer.contains("a.ts"), "{answer}");
    }
}

#[test]
fn a_session_outlives_the_background_process() {
    let place = Place::new("outlives");
    let mut background = place.background();
    // Up before the client, which would start one of its own.
    let address = format!("127.0.0.1:{}", place.port)
        .parse()
        .expect("address");
    while TcpStream::connect_timeout(&address, Duration::from_millis(50)).is_err() {}
    let mut client = Client::new(&place);
    client.finds(1);
    background.kill().expect("kill");
    background.wait().expect("its end");
    client.finds(2);
    assert!(place.stop());
    client.finds(3);
    // More than the section holds, then as before.
    let long = "x".repeat(100_000);
    client.send(4, &long);
    assert!(client.answer().contains("\"id\":4,"));
    client.finds(5);
    assert!(place.stop());
    for id in 6..12 {
        client.send(id, "bee");
    }
    let mut answers: Vec<String> = (6..12).map(|_| client.answer()).collect();
    answers.sort_by_key(|answer| answer.len());
    for id in 6..12 {
        let named = |answer: &&String| answer.contains(&format!("\"id\":{id},"));
        assert_eq!(answers.iter().filter(named).count(), 1, "{id}: {answers:?}");
    }
    client.end();
}

#[test]
fn the_end_of_a_client_ends_its_pipes() {
    let place = Place::new("ends");
    for kill in [false, true] {
        let mut client = Client::new(&place);
        client.finds(1);
        let mut rest = String::new();
        if kill {
            client.process.kill().expect("kill");
        } else {
            drop(client.requests);
        }
        // It ends only when nobody holds the other end, the background process neither.
        client.answers.read_to_string(&mut rest).expect("the end");
        assert_eq!(rest, "");
        assert_eq!(client.process.wait().expect("its end").success(), !kill);
    }
}
