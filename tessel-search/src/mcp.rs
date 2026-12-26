//! The MCP server: `search`, `map`, `files` and `links` (JSON-RPC 2.0, one message per line).
//! `changes` answers too and is on no list: it is for a program that keeps answers of its own about
//! the folder, as Tessel Tools keeps git's, and a model has no use for it.
//! Each root a call names has an index that a file watcher keeps current, so a call walks and
//! reads nothing that did not change since the last one.

use std::fmt::Write;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use memchr::memmem;
use rayon::prelude::*;
use serde_json::{json, Value};
use tessel_search::index::{self, Change, Files};
use tessel_search::names::{tail_of, Mapped, Names};
use tessel_search::search::{bring, Found, Mode, Part};
use tessel_search::walk::Rules;

use crate::feed::{Activity, Feed};
use crate::json::write_text;
use crate::roots;

/// Protocol versions this server speaks, newest first.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
/// The most characters one result holds; the rest is counted, not sent.
const MAX_CHARS: usize = 40_000;
const NARROW: &str = "narrow the pattern, path or glob.";
/// Whether the file system takes two names that differ only in case for one file.
const FOLDS_CASE: bool = cfg!(any(windows, target_os = "macos"));

/// The tools for one client, whose folder is the root of a call that names none.
pub struct Server {
    default_root: PathBuf,
    feed: Arc<Feed>,
}

impl Server {
    pub fn new(default_root: PathBuf, feed: Arc<Feed>) -> Server {
        Server { default_root, feed }
    }

    /// The answer to one line of input, or None for a notification.
    pub fn handle_line(&self, line: &str) -> Option<Value> {
        match serde_json::from_str::<Value>(line) {
            Err(error) => Some(failure(
                Value::Null,
                -32700,
                &format!("Parse error: {error}"),
            )),
            Ok(Value::Array(batch)) => {
                // Asked at one moment, so one look at the folder answers them all.
                let asked = Instant::now();
                let answers: Vec<Value> = batch
                    .par_iter()
                    .filter_map(|one| self.handle_since(one, asked))
                    .collect();
                (!answers.is_empty()).then_some(Value::Array(answers))
            }
            Ok(message) => self.handle(&message),
        }
    }

    /// Adds the answer to one line of input to `out`, as the text of what `handle_line` returns; false
    /// for a notification. The answer to a call is written as it is, not built as a value first.
    pub fn answer_line(&self, line: &str, out: &mut Vec<u8>) -> bool {
        let asked = Instant::now();
        let message = match serde_json::from_str::<Value>(line) {
            Ok(message @ Value::Object(_)) => message,
            _ => {
                let answer = self.handle_line(line);
                out.extend(
                    answer
                        .iter()
                        .flat_map(|answer| answer.to_string().into_bytes()),
                );
                return answer.is_some();
            }
        };
        let (text, is_error) = match self.tool_call(&message, asked) {
            Some(Ok(text)) => (text, false),
            Some(Err(Failed(text))) => (text, true),
            Some(Err(Unknown(_))) | None => {
                let answer = self.handle_since(&message, asked);
                out.extend(
                    answer
                        .iter()
                        .flat_map(|answer| answer.to_string().into_bytes()),
                );
                return answer.is_some();
            }
        };
        out.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":");
        out.extend_from_slice(message["id"].to_string().as_bytes());
        out.extend_from_slice(b",\"result\":{\"content\":[{\"type\":\"text\",\"text\":");
        write_text(out, &text);
        out.extend_from_slice(b"}],\"isError\":");
        out.extend_from_slice(if is_error { b"true}}" } else { b"false}}" });
        true
    }

    /// What a call of a tool gives; None for a message that is not one.
    fn tool_call(&self, message: &Value, asked: Instant) -> Option<Result<String, CallError>> {
        message.get("id")?;
        if message.get("method")?.as_str()? != "tools/call" {
            return None;
        }
        let params = message.get("params").unwrap_or(&Value::Null);
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let empty = json!({});
        let arguments = params.get("arguments").unwrap_or(&empty);
        Some(self.call(name, arguments, asked))
    }

    /// The answer to one message, or None for a notification.
    pub fn handle(&self, message: &Value) -> Option<Value> {
        self.handle_since(message, Instant::now())
    }

    fn handle_since(&self, message: &Value, asked: Instant) -> Option<Value> {
        let id = message.get("id").cloned();
        if let Some(called) = self.tool_call(message, asked) {
            return Some(match called {
                Ok(text) => success(id?, tool_result(text, false)),
                Err(Unknown(text)) => failure(id?, -32602, &text),
                Err(Failed(text)) => success(id?, tool_result(text, true)),
            });
        }
        let method = message.get("method").and_then(Value::as_str);
        let (Some(id), Some(method)) = (id, method) else {
            // A notification, or a response to a request this server never sends.
            return None;
        };
        let params = message.get("params").unwrap_or(&Value::Null);
        Some(match method {
            "initialize" => success(id, self.initialize(params)),
            "ping" => success(id, json!({})),
            "tools/list" => success(id, json!({ "tools": self.tools() })),
            _ => failure(id, -32601, &format!("Method not found: {method}")),
        })
    }

    fn initialize(&self, params: &Value) -> Value {
        let asked = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or(PROTOCOL_VERSIONS[0]);
        let version = PROTOCOL_VERSIONS
            .iter()
            .find(|known| **known == asked)
            .copied()
            .unwrap_or(PROTOCOL_VERSIONS[0]);
        json!({
            "protocolVersion": version,
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "tessel-search", "version": env!("CARGO_PKG_VERSION") },
            "instructions": format!(
                "Fast code search, file listing, code map and import links of a folder, kept \
                 current by a file watcher. Prefer these tools to shell grep, find and ls. Paths \
                 are relative to the root: {} unless a call gives `root`.",
                self.default_root.display()
            ),
        })
    }

    fn tools(&self) -> Value {
        let root = format!(
            "Absolute path of the folder to work in. Default: {}.",
            self.default_root.display()
        );
        let path = "A folder or file relative to the root; the whole root when left out.";
        let glob = "Only files whose path matches this glob, such as *.rs, src/**/*.ts or *.{c,h}; a glob without / matches the file name, and a leading / names the root.";
        json!([
            {
                "name": "search",
                "title": "Search code",
                "description": "Searches the text of every file under a path that the ignore files keep (.gitignore, .ignore, .git/info/exclude), in any folder, git or not, as `git grep -P` does: a Perl-compatible regex, one result block per file with `line:text` matches and `line-text` context. UTF-8 and UTF-16 text; binary files are skipped. A few milliseconds a call: the folder is indexed and a file watcher keeps it current.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "pattern": { "type": "string", "description": "A Perl-compatible regular expression, or plain text with fixed_strings." },
                        "path": { "type": "string", "description": path },
                        "glob": { "type": "string", "description": glob },
                        "output": { "type": "string", "enum": ["lines", "count", "files"], "description": "lines (default): the matching lines; count: path:count per file; files: the paths only." },
                        "context": { "type": "integer", "minimum": 0, "maximum": 20, "description": "Lines of context around each match (lines output)." },
                        "ignore_case": { "type": "boolean", "description": "Match without regard to case." },
                        "fixed_strings": { "type": "boolean", "description": "Take the pattern as plain text, not a regex." },
                        "root": { "type": "string", "description": root }
                    },
                    "required": ["pattern"]
                },
                "annotations": { "readOnlyHint": true, "openWorldHint": false }
            },
            {
                "name": "map",
                "title": "Code map",
                "description": "The symbols of each source file under a path (functions, methods, classes, types, constants) with their line, and what each file imports. Languages: Luau, Lua, TypeScript, JavaScript, Python, Rust, Go, C#, Java, C and C++. With query, only the symbols and files whose name holds it, as path:line kind name.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": path },
                        "query": { "type": "string", "description": "Only symbols and files whose name holds this text, whatever its case." },
                        "glob": { "type": "string", "description": glob },
                        "root": { "type": "string", "description": root }
                    }
                },
                "annotations": { "readOnlyHint": true, "openWorldHint": false }
            },
            {
                "name": "files",
                "title": "List files",
                "description": "The files under a path that the ignore files keep, sorted, one per line.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": path },
                        "glob": { "type": "string", "description": glob },
                        "root": { "type": "string", "description": root }
                    }
                },
                "annotations": { "readOnlyHint": true, "openWorldHint": false }
            },
            {
                "name": "links",
                "title": "Import links",
                "description": "What a source file imports and which files import it, as files of the root: read it before you change or move a module. Imports of libraries are left out. Luau, TypeScript, JavaScript, Python, Rust, Java, C and C++.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "The file, relative to the root." },
                        "root": { "type": "string", "description": root }
                    },
                    "required": ["path"]
                },
                "annotations": { "readOnlyHint": true, "openWorldHint": false }
            }
        ])
    }

    fn call(&self, name: &str, arguments: &Value, asked: Instant) -> Result<String, CallError> {
        let text = |key: &str| arguments.get(key).and_then(Value::as_str);
        let root = match text("root") {
            Some(root) if !root.is_empty() => PathBuf::from(root),
            _ => self.default_root.clone(),
        };
        if !matches!(name, "search" | "map" | "files" | "links" | "changes") {
            return Err(Unknown(format!("Unknown tool: {name}")));
        }
        let gone = || Failed(format!("The root {} is not a folder.", root.display()));
        // A folder that has such an index passed both checks when it was opened.
        if !index::watches(&root, Rules::Any) {
            if !root.is_dir() {
                return Err(gone());
            }
            roots::check(&root).map_err(Failed)?;
        }
        let failed = |error: String| match root.is_dir() {
            true => Failed(error),
            false => gone(),
        };
        if name == "changes" {
            let index = index::shared(&root, Rules::Any);
            // A program from before the count of the refs answers the plain number: it does not see
            // the refs of a worktree, and the caller must know.
            if arguments.get("refs") == Some(&Value::Bool(true)) {
                // The same for a write to a file that is still open: the answer says that it was looked for.
                let files = arguments.get("files") == Some(&Value::Bool(true));
                let counted = if files {
                    index.counts_of_files()
                } else {
                    index.counts()
                };
                let (count, refs) = counted.map_err(Failed)?;
                return Ok(json!({ "count": count, "refs": refs, "files": files }).to_string());
            }
            let Some(since) = arguments.get("since").and_then(Value::as_u64) else {
                return index.changes().map(|n| n.to_string()).map_err(failed);
            };
            let (count, changed) = index.changed_since(since).map_err(failed)?;
            let changed = changed.map(|changes| {
                let named = |change: &Change| json!({ "path": change.path, "made": change.made });
                changes.iter().map(named).collect::<Vec<Value>>()
            });
            return Ok(json!({ "count": count, "changed": changed }).to_string());
        }
        let scope = scope_of(&root, text("path")).map_err(failed)?;
        let index = index::shared(&root, Rules::Any);
        let snapshot = index.snapshot_since(asked).map_err(failed)?;
        if name == "links" {
            let Some(path) = scope else {
                return Err(Failed("links needs the path of a file.".to_string()));
            };
            let graph = index.graph(&snapshot).map_err(Failed)?;
            let Ok(at) = snapshot.binary_search_by(|entry| entry.path.as_str().cmp(&path)) else {
                return Err(Failed(format!("{path} is not a file of the index.")));
            };
            self.feed
                .tell(&root, || Activity::read("links", &path, [path.as_str()]));
            let list = |title: &str, files: Vec<&str>| {
                format!("{title} ({}):\n{}", files.len(), files.join("\n"))
            };
            let at = at as u32;
            return Ok(bounded(format!(
                "{}\n\n{}",
                list("Imports", graph.imports(at).collect()),
                list("Imported by", graph.importers(at).collect())
            )));
        }
        let within = index::within(&snapshot, scope.as_deref());
        let glob = text("glob")
            .filter(|glob| !glob.is_empty())
            .map(Glob::new)
            .transpose()
            .map_err(Failed)?;
        match name {
            "files" => Ok(match &glob {
                None => list_files(&snapshot, within),
                Some(glob) => list_files(&snapshot, glob.among(snapshot.names(), within)),
            }),
            "search" => {
                let Some(pattern) = text("pattern").filter(|pattern| !pattern.is_empty()) else {
                    return Err(Failed("search needs a pattern.".to_string()));
                };
                let flag = |key: &str| arguments.get(key).and_then(Value::as_bool) == Some(true);
                let mut regex = if flag("fixed_strings") {
                    regex::escape(pattern)
                } else {
                    pattern.to_string()
                };
                if flag("ignore_case") {
                    regex = format!("(?i){regex}");
                }
                let mode = match text("output") {
                    None => Mode::Lines,
                    Some(output) => Mode::parse(output).ok_or_else(|| {
                        Failed(format!("output is lines, count or files, not {output}."))
                    })?,
                };
                let context = arguments
                    .get("context")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    .min(20) as usize;
                let wanted = glob.as_ref().map(|glob| |name: &str| glob.matches(name));
                let part = Part {
                    files: &snapshot,
                    within,
                    wanted: wanted.as_ref().map(|wanted| wanted as _),
                };
                let mut output = Output::new(mode, context);
                let whole = index
                    .search_each(part, &regex, mode, MAX_CHARS, &mut |found| {
                        output.add(&found)
                    })
                    .map_err(Failed)?;
                self.feed.tell(&root, || {
                    let paths = output.files.iter().map(|path| path.as_str());
                    Activity::read("search", pattern, paths)
                });
                Ok(output.end(whole))
            }
            _ => {
                let query = text("query").unwrap_or("");
                let (text, found) =
                    map(&root, &snapshot, within, glob.as_ref(), query).map_err(Failed)?;
                self.feed.tell(&root, || {
                    let found = found.iter().filter(|_| !query.is_empty());
                    Activity::read("map", query, found.map(|at| snapshot[*at].path.as_str()))
                });
                Ok(text)
            }
        }
    }
}

/// The map of the files `within`, and the places of those it tells of.
fn map(
    root: &Path,
    files: &Files,
    within: Range<usize>,
    glob: Option<&Glob>,
    query: &str,
) -> Result<(String, Vec<usize>), String> {
    let query = query.to_lowercase();
    let wanted = glob.map(|glob| |at: usize| glob.matches(files.names().get(at)));
    let wanted = wanted
        .as_ref()
        .map(|wanted| wanted as &dyn Fn(usize) -> bool);
    let parts = files.symbols(root, within.clone(), wanted)?;
    let mut found: Vec<Mapped> = Vec::new();
    for (symbols, elsewhere) in &parts {
        let here = |file: &Mapped| {
            elsewhere.binary_search(&file.at).is_err()
                && wanted.is_none_or(|wanted| wanted(file.at))
        };
        match query.is_empty() {
            true => found.extend(
                (symbols.files(within.clone()))
                    .filter(|file| file.symbols > 0 || file.requires)
                    .filter(here),
            ),
            false => found.extend(symbols.find(&query, within.clone()).filter(here)),
        }
    }
    if parts.len() > 1 {
        found.sort_by_key(|file| file.at);
    }
    let mut out = Bounded::default();
    for file in &found {
        if out.left > 0 {
            out.left += match file.names {
                _ if query.is_empty() => 1 + file.symbols + usize::from(file.requires),
                Some(names) => lines_with(names, &query),
                None => file.symbols.max(1),
            };
            continue;
        }
        let entry = &files[file.at];
        let outline = &entry.outline(root)?.outline;
        let path = &entry.path;
        if query.is_empty() {
            out.line(|text| text.push_str(path));
            for symbol in &outline.symbols {
                let (line, kind, name) = (symbol.line, symbol.kind, &symbol.name);
                out.line(|text| push(text, format_args!("  {line}:{kind} {name}")));
            }
            if !outline.requires.is_empty() {
                out.line(|text| {
                    push(
                        text,
                        format_args!("  requires {}", outline.requires.join(", ")),
                    )
                });
            }
            continue;
        }
        let mut names = file.names.map(str::lines);
        for symbol in &outline.symbols {
            let name = names.as_mut().map(|names| names.next().unwrap_or(""));
            if name.is_none_or(|name| name.contains(&query)) {
                let (line, kind, name) = (symbol.line, symbol.kind, &symbol.name);
                out.line(|text| push(text, format_args!("{path}:{line} {kind} {name}")));
            }
        }
        if outline.symbols.is_empty() {
            out.line(|text| text.push_str(path));
        }
    }
    let places = found.iter().map(|file| file.at).collect();
    Ok((out.end("No symbol."), places))
}

fn push(text: &mut String, more: std::fmt::Arguments) {
    // A string takes all that is written to it.
    let _ = text.write_fmt(more);
}

/// How many lines of `text` hold `query`.
fn lines_with(text: &str, query: &str) -> usize {
    let (finder, bytes) = (memmem::Finder::new(query), text.as_bytes());
    let (mut count, mut from) = (0, 0);
    while let Some(at) = finder.find(&bytes[from..]) {
        let end = memchr::memchr(b'\n', &bytes[from + at..]);
        // A query with a line end in it is in no line.
        count += usize::from(end.is_none_or(|end| end >= query.len()));
        let Some(end) = end else { break };
        from += at + end + 1;
    }
    count
}

fn list_files(files: &Files, mut places: impl Iterator<Item = usize>) -> String {
    let mut out = Bounded::default();
    let mut near = Vec::new();
    while out.left == 0 {
        // Some at a time, each asked for before the first is waited for.
        near.clear();
        near.extend(places.by_ref().take(32).map(|at| &files[at].path));
        if near.is_empty() {
            break;
        }
        near.iter().for_each(|path| bring(*path));
        near.iter().for_each(|path| bring(path.as_ptr()));
        for path in &near {
            out.line(|text| text.push_str(path));
        }
    }
    out.left += places.count();
    out.end("No file.")
}

/// Lines up to MAX_CHARS; past it they are only counted.
#[derive(Default)]
struct Bounded {
    text: String,
    left: usize,
}

impl Bounded {
    /// Adds what `write` adds to the text as a line.
    fn line(&mut self, write: impl FnOnce(&mut String)) {
        if self.left > 0 {
            self.left += 1;
            return;
        }
        let end = self.text.len();
        if end > 0 {
            self.text.push('\n');
        }
        write(&mut self.text);
        // The first line has room for a line end too, though none stands before it.
        if self.text.len() + usize::from(end == 0) > MAX_CHARS {
            self.text.truncate(end);
            self.left = 1;
        }
    }

    fn end(self, empty: &str) -> String {
        match (self.text.is_empty(), self.left) {
            (true, 0) => empty.to_string(),
            (_, 0) => self.text,
            (_, left) => format!("{}\n[{left} more lines not shown: {NARROW}]", self.text),
        }
    }
}

/// The output of a search, up to MAX_CHARS. The files past it are counted and never written.
struct Output<'a> {
    mode: Mode,
    context: usize,
    text: Vec<u8>,
    /// Where the part of each file starts in the text.
    starts: Vec<usize>,
    /// Every file found.
    files: Vec<&'a String>,
    /// How many of the files the text shows, once it is cut.
    shown: Option<usize>,
}

impl<'a> Output<'a> {
    fn new(mode: Mode, context: usize) -> Output<'a> {
        Output {
            mode,
            context,
            text: Vec::with_capacity(MAX_CHARS + 1024),
            starts: Vec::new(),
            files: Vec::new(),
            shown: None,
        }
    }

    fn add(&mut self, found: &Found<'a, '_>) {
        let found = match found {
            Found::Match(found) => found,
            Found::More(entry) => return self.files.push(&entry.path),
        };
        self.files.push(&found.entry.path);
        if self.shown.is_some() {
            return;
        }
        if !self.starts.is_empty() {
            let separator: &[u8] = match self.mode {
                Mode::Lines => b"\n\n",
                Mode::Count | Mode::Files => b"\n",
            };
            self.text.extend_from_slice(separator);
        }
        self.starts.push(self.text.len());
        found.write(&mut self.text, self.mode, self.context, MAX_CHARS);
        if self.text.len() <= MAX_CHARS {
            return;
        }
        let text = String::from_utf8_lossy(&self.text);
        let mut cut = MAX_CHARS;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        let cut = text[..cut].rfind('\n').unwrap_or(cut);
        let length = text[..cut].trim_end().len();
        self.text.truncate(length);
        // The cut can take whole files away: this one where it falls in its path, and the one
        // before it where it falls between the two.
        self.shown = Some(self.starts.partition_point(|start| *start < length));
    }

    /// The text, given whether every file that matches was added.
    fn end(self, whole: bool) -> String {
        if self.files.is_empty() {
            return "No match.".to_string();
        }
        // Every part of it was written as text.
        let mut text = String::from_utf8(self.text)
            .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
        if let Some(shown) = self.shown {
            let files = self.files.len() - shown;
            let or_more = if whole { "" } else { " or more" };
            text.push_str(&format!(
                "\n[Cut here: {files}{or_more} more files match and are not shown: {NARROW}]"
            ));
        }
        text
    }
}

enum CallError {
    /// The request names no tool this server has: a protocol error.
    Unknown(String),
    /// The tool ran and failed: its message goes back as the result, for the model to read.
    Failed(String),
}

use CallError::{Failed, Unknown};

fn success(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

pub fn failure(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tool_result(text: String, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}

/// `path` as the index names folders: relative to the root, with `/`, without `./` or a
/// trailing `/`. An absolute path must lie under the root.
pub(crate) fn scope_of(root: &Path, path: Option<&str>) -> Result<Option<String>, String> {
    let Some(path) = path.map(str::trim).filter(|path| !path.is_empty()) else {
        return Ok(None);
    };
    let mut relative = path.replace('\\', "/");
    if Path::new(path).is_absolute() {
        let base = root.to_string_lossy().replace('\\', "/");
        let base = base.trim_end_matches('/');
        let folds = cfg!(any(windows, target_os = "macos"));
        let under = relative.len() >= base.len()
            && relative.is_char_boundary(base.len())
            && if folds {
                relative[..base.len()].eq_ignore_ascii_case(base)
            } else {
                relative[..base.len()] == *base
            }
            && matches!(relative.as_bytes().get(base.len()), None | Some(b'/'));
        if !under {
            return Err(format!("{path} is not under the root {}.", root.display()));
        }
        relative = relative[base.len()..].to_string();
    }
    let parts: Vec<&str> = relative
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    if parts.contains(&"..") {
        return Err(format!(
            "{path} leaves the root; give `root` to work in another folder."
        ));
    }
    Ok((!parts.is_empty()).then(|| parts.join("/")))
}

/// A glob over the relative path, or over the file name when it holds no `/`. A leading `/` holds it to the root.
struct Glob {
    kind: Kind,
    /// The last bytes that a path can end with, as `names::tail_of` gives them, after which of them count.
    tails: Vec<(u64, u64)>,
    /// Whether those alone tell a match.
    by_tail: bool,
}

enum Kind {
    /// `*.rs`, `src/**/*.{ts,tsx}`: a folder and the ends of the name, compared as they are.
    Ends(String, Vec<String>),
    /// Any other glob, after the plain text that every path it matches starts and ends with: to
    /// compare that is many times faster than globset.
    Any(String, String, GlobSet),
}

/// The folder and the ends of a glob such as `*.rs`, `**/*.rs` or `src/**/*.{ts,tsx}`.
fn ends_of(glob: &str) -> Option<(String, Vec<String>)> {
    let (folder, name) = glob.rsplit_once("**/")?;
    let end = name.strip_prefix('*')?;
    let plain = |text: &str| !text.contains(['*', '?', '[', ']', '{', '}', '\\', ',', '!']);
    let ends = match end.strip_suffix('}').and_then(|end| end.split_once('{')) {
        Some((before, choices)) if plain(before) => choices
            .split(',')
            .map(|choice| format!("{before}{choice}"))
            .collect(),
        _ => vec![end.to_string()],
    };
    let fits = plain(folder)
        && (folder.is_empty() || folder.ends_with('/'))
        && ends.iter().all(|end| plain(end) && !end.contains('/'));
    fits.then(|| (folder.to_string(), ends))
}

/// Which bytes of a path's `tail_of` count for the end `end`, and what they are in a path that has it.
fn tail_with(end: &str) -> (u64, u64) {
    let most = end.len().min(8) as u32;
    let mask = u64::MAX.checked_shl(64 - 8 * most).unwrap_or(0);
    (mask, tail_of(end) & mask)
}

/// The plain text a path that a valid glob matches starts with, and the one it ends with.
fn sure_ends(glob: &str) -> (String, String) {
    let special = ['*', '?', '[', ']', '{', '}', '\\'];
    let start = glob.split(special).next().unwrap_or("");
    let end = glob.rsplit(special).next().unwrap_or("");
    // `**/` can stand for no folder at all, so for no `/` before the name.
    (start.to_string(), end.trim_start_matches('/').to_string())
}

impl Glob {
    fn new(glob: &str) -> Result<Glob, String> {
        // The index holds the path in lower case, so a glob without regard to case is one over
        // it: a plain comparison, where globset would run a regex on each file.
        let wanted = if FOLDS_CASE {
            glob.to_lowercase()
        } else {
            glob.to_string()
        };
        // A leading / names the root, as in an ignore file: /*.ts is the .ts files of the root alone.
        let wanted = match wanted.strip_prefix('/') {
            Some(from_root) => from_root.to_string(),
            None if wanted.contains('/') => wanted,
            None => format!("**/{wanted}"),
        };
        if let Some((folder, ends)) = ends_of(&wanted) {
            return Ok(Glob {
                tails: ends.iter().map(|end| tail_with(end)).collect(),
                // A shorter name is filled with NUL, which no name holds but a glob can.
                by_tail: folder.is_empty()
                    && ends.iter().all(|end| end.len() <= 8 && !end.contains('\0')),
                kind: Kind::Ends(folder, ends),
            });
        }
        GlobBuilder::new(&wanted)
            .literal_separator(true)
            .build()
            .and_then(|glob| GlobSetBuilder::new().add(glob).build())
            .map(|set| {
                let (start, end) = sure_ends(&wanted);
                Glob {
                    tails: vec![tail_with(&end)],
                    by_tail: false,
                    kind: Kind::Any(start, end, set),
                }
            })
            .map_err(|error| format!("The glob {glob} is not valid: {error}"))
    }

    /// The places in `within` of the paths it matches.
    fn among<'a>(
        &'a self,
        names: &'a Names,
        within: Range<usize>,
    ) -> impl Iterator<Item = usize> + 'a {
        within.filter(|at| {
            let tail = names.tails[*at];
            let ends = self.tails.iter().any(|(mask, end)| tail & mask == *end);
            ends && (self.by_tail || self.matches(names.get(*at)))
        })
    }

    /// Whether it matches a path, given as `Files::names` does.
    fn matches(&self, path: &str) -> bool {
        match &self.kind {
            Kind::Ends(folder, ends) => {
                ends.iter().any(|end| path.ends_with(end.as_str()))
                    && path.starts_with(folder.as_str())
            }
            Kind::Any(start, end, set) => {
                path.starts_with(start.as_str())
                    && path.ends_with(end.as_str())
                    && set.is_match(path)
            }
        }
    }
}

/// At most MAX_CHARS of `text`, cut at a line end, with the count of the lines left out.
fn bounded(text: String) -> String {
    if text.len() <= MAX_CHARS {
        return text;
    }
    let mut cut = MAX_CHARS;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let cut = text[..cut].rfind('\n').unwrap_or(cut);
    let left = text[cut..].lines().filter(|line| !line.is_empty()).count();
    format!("{}\n[{left} more lines not shown: {NARROW}]", &text[..cut])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tessel_search::index::Index;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let root = std::env::temp_dir()
                .join(format!("tessel-search-mcp-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).expect("folder");
            Folder(root)
        }

        fn write(&self, file: &str, text: &str) {
            let place = self.0.join(file);
            fs::create_dir_all(place.parent().expect("a file has a folder")).expect("folder");
            fs::write(place, text).expect("file");
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn call(server: &Server, id: u64, name: &str, arguments: Value) -> Value {
        server
            .handle(&json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": arguments } }))
            .expect("a request gets an answer")
    }

    fn output_of(index: &Index, part: Part, pattern: &str, mode: Mode) -> String {
        let mut output = Output::new(mode, 0);
        let whole = index
            .search_each(part, pattern, mode, MAX_CHARS, &mut |found| {
                output.add(&found)
            })
            .expect("search");
        output.end(whole)
    }

    fn text_of(answer: &Value) -> &str {
        answer["result"]["content"][0]["text"]
            .as_str()
            .expect("a text result")
    }

    #[test]
    fn a_root_that_goes_away_is_told_and_one_that_comes_back_is_searched() {
        let folder = Folder::new("goes");
        let server = Server::new(folder.0.clone(), Arc::default());
        let files = |id| call(&server, id, "files", json!({}));
        for name in ["a.txt", "b.txt", "", "c.txt"] {
            fs::create_dir_all(&folder.0).expect("folder");
            if !name.is_empty() {
                folder.write(name, "one\n");
            }
            assert_eq!(text_of(&files(1)).contains(".txt"), !name.is_empty());
            fs::remove_dir_all(&folder.0).expect("remove");
            let above = || call(&server, 4, "files", json!({ "path": ".." }));
            for answer in [files(2), above(), files(3)] {
                assert_eq!(answer["result"]["isError"], true);
                assert!(text_of(&answer).ends_with("is not a folder."), "{answer}");
            }
        }
    }

    #[test]
    fn the_handshake_lists_the_read_only_tools_and_ignores_notifications() {
        let server = Server::new(PathBuf::from("."), Arc::default());
        let started = server
            .handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } } }))
            .expect("answer");
        assert_eq!(started["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(started["result"]["serverInfo"]["name"], "tessel-search");
        assert!(server
            .handle(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .is_none());
        let listed = server
            .handle(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
            .expect("answer");
        let names: Vec<&str> = listed["result"]["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .map(|tool| tool["name"].as_str().expect("name"))
            .collect();
        assert_eq!(names, ["search", "map", "files", "links"]);
        let unknown = server
            .handle(&json!({ "jsonrpc": "2.0", "id": 3, "method": "resources/list" }))
            .expect("answer");
        assert_eq!(unknown["error"]["code"], -32601);
        let bad = server.handle_line("{not json").expect("answer");
        assert_eq!(bad["error"]["code"], -32700);
    }

    #[test]
    fn an_answer_written_as_text_is_the_text_of_the_answer_built_as_a_value() {
        let folder = Folder::new("written");
        folder.write("a.txt", "say \"one\"\n\tand \\ two\u{1}\nção\n");
        let server = Server::new(folder.0.clone(), Arc::default());
        let call = |id: &str, name: &str, arguments: &str| {
            format!(
                r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"{name}","arguments":{arguments}}}}}"#
            )
        };
        for line in [
            call("1", "search", r#"{"pattern":"."}"#),
            call("1.50", "search", r#"{"pattern":"none"}"#),
            call(r#""\u0041\n""#, "search", r#"{"pattern":"("}"#),
            call("null", "files", "{}"),
            call(r#"[1,{"b":2,"a":1}]"#, "files", r#"{"path":".."}"#),
            call("2", "none", "{}"),
            call("2", "search", "3"),
            format!("[{},{}]", call("3", "files", "{}"), call("4", "map", "{}")),
            r#"{"id":5,"method":"tools/call"}"#.to_string(),
            r#"{"id":5,"method":"ping"}"#.to_string(),
            r#"{"method":"tools/call","params":{"name":"files"}}"#.to_string(),
            "7".to_string(),
            "[]".to_string(),
            "{no".to_string(),
        ] {
            let built = server.handle_line(&line).map(|answer| answer.to_string());
            let mut written = Vec::new();
            let answers = server.answer_line(&line, &mut written);
            let written = String::from_utf8(written).expect("text");
            assert_eq!(answers.then_some(written), built, "{line}");
        }
    }

    #[test]
    fn a_batch_is_answered_in_its_order() {
        let folder = Folder::new("batch");
        folder.write("a.txt", "one\n");
        folder.write("b.txt", "two\n");
        let server = Server::new(folder.0.clone(), Arc::default());
        let ask = |id: u64, pattern: &str| json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": "search", "arguments": { "pattern": pattern, "output": "files" } } });
        let batch = json!([ask(1, "one"), ask(2, "two"), ask(3, "none")]).to_string();
        let answers = server.handle_line(&batch).expect("answers");
        let texts: Vec<(u64, &str)> = answers
            .as_array()
            .expect("a list")
            .iter()
            .map(|answer| (answer["id"].as_u64().expect("id"), text_of(answer)))
            .collect();
        assert_eq!(texts, [(1, "a.txt"), (2, "b.txt"), (3, "No match.")]);
    }

    #[test]
    fn the_tools_search_list_and_map_a_folder_outside_git() {
        let folder = Folder::new("tools");
        folder.write(".gitignore", "build/\n");
        folder.write("src/lib.rs", "pub fn alpha() {}\npub struct Beta;\n");
        folder.write("src/app.py", "def gamma():\n    return 1\n");
        folder.write("build/out.rs", "pub fn alpha() {}\n");
        let server = Server::new(folder.0.clone(), Arc::default());

        let found = call(&server, 1, "search", json!({ "pattern": "fn alpha" }));
        assert_eq!(text_of(&found), "src/lib.rs\n1:pub fn alpha() {}");
        let counted = call(
            &server,
            2,
            "search",
            json!({ "pattern": "ALPHA", "ignore_case": true, "output": "count" }),
        );
        assert_eq!(text_of(&counted), "src/lib.rs:1");
        for n in 0..500 {
            folder.write(&format!("many/{n}.txt"), &"wide line\n".repeat(30));
        }
        let wide = call(&server, 10, "search", json!({ "pattern": "wide" }));
        assert!(text_of(&wide).starts_with("many/0.txt\n1:wide line\n"));
        let more = |mode: &str| {
            let arguments = json!({ "pattern": "wide", "output": mode });
            text_of(&call(&server, 11, "search", arguments)).contains("[Cut here: ")
        };
        assert!(more("lines"));
        assert!(!more("count") && !more("files"));
        let fixed = call(
            &server,
            3,
            "search",
            json!({ "pattern": "alpha()", "fixed_strings": true, "output": "files" }),
        );
        assert_eq!(text_of(&fixed), "src/lib.rs");
        let none = call(&server, 4, "search", json!({ "pattern": "zqxj" }));
        assert_eq!(text_of(&none), "No match.");

        let listed = call(&server, 5, "files", json!({ "glob": "*.py" }));
        assert_eq!(text_of(&listed), "src/app.py");
        let all = call(&server, 6, "files", json!({ "path": "src" }));
        assert_eq!(text_of(&all), "src/app.py\nsrc/lib.rs");
        for (glob, files) in [
            ("src/*.{py,rs}", "src/app.py\nsrc/lib.rs"),
            ("src/**/lib.*", "src/lib.rs"),
            ("*/none.rs", "No file."),
            (
                "SRC/**/*.{rs,toml}",
                if FOLDS_CASE { "src/lib.rs" } else { "No file." },
            ),
            ("**/*pp.py", "src/app.py"),
            ("build/**/*.rs", "No file."),
            ("/*.rs", "No file."),
            ("/src/*.rs", "src/lib.rs"),
        ] {
            let listed = call(&server, 9, "files", json!({ "glob": glob }));
            assert_eq!(text_of(&listed), files, "{glob}");
        }

        let mapped = call(&server, 7, "map", json!({ "query": "gam" }));
        assert_eq!(text_of(&mapped), "src/app.py:1 function gamma");
        folder.write("src/app.py", "\n\ndef gamma_two():\n    return 2\n");
        let again = call(&server, 8, "map", json!({ "query": "gam" }));
        assert_eq!(text_of(&again), "src/app.py:3 function gamma_two");
    }

    /// What a map tells, by one look at each file.
    fn map_of_each(root: &Path, files: &Files, query: &str, glob: Option<&str>) -> String {
        let glob = glob.map(|glob| Glob::new(glob).expect("glob"));
        let mut lines = Vec::new();
        for entry in files.iter() {
            let path = &entry.path;
            if !entry.code
                || glob
                    .as_ref()
                    .is_some_and(|glob| !glob.matches(&entry.lower))
            {
                continue;
            }
            let outline = &entry.outline(root).expect("outline").outline;
            let symbols = outline.symbols.iter();
            if query.is_empty() {
                if outline.symbols.is_empty() && outline.requires.is_empty() {
                    continue;
                }
                lines.push(path.clone());
                lines.extend(symbols.map(|s| format!("  {}:{} {}", s.line, s.kind, s.name)));
                if !outline.requires.is_empty() {
                    lines.push(format!("  requires {}", outline.requires.join(", ")));
                }
                continue;
            }
            let in_path = path.to_lowercase().contains(query);
            let found = symbols.filter(|s| in_path || s.name.to_lowercase().contains(query));
            lines.extend(found.map(|s| format!("{path}:{} {} {}", s.line, s.kind, s.name)));
            lines.extend((in_path && outline.symbols.is_empty()).then(|| path.clone()));
        }
        let mut text = String::new();
        for (at, line) in lines.iter().enumerate() {
            if text.len() + line.len() + 1 > MAX_CHARS {
                let left = lines.len() - at;
                return format!("{text}\n[{left} more lines not shown: {NARROW}]");
            }
            text.push_str(if at == 0 { "" } else { "\n" });
            text.push_str(line);
        }
        match lines.is_empty() {
            true => "No symbol.".to_string(),
            false => text,
        }
    }

    #[test]
    fn a_map_tells_of_the_symbols_it_keeps_as_by_one_look_at_each_file() {
        let folder = Folder::new("symbols");
        let code = |n: usize, name: &str| {
            let mut text = format!("use crate::other{n};\n");
            for at in 0..n % 40 {
                text.push_str(&format!("pub fn {name}_{at}_of_file_{n}() {{}}\n"));
            }
            text
        };
        for n in 0..200 {
            folder.write(&format!("part{}/File{n}.rs", n % 7), &code(n, "Alpha"));
        }
        folder.write("part1/empty.rs", "\n");
        folder.write("part1/notes.txt", "fn alpha() {}\n");
        let server = Server::new(folder.0.clone(), Arc::default());
        let check = |when: &str| {
            let index = Index::open(&folder.0, Rules::Any);
            let files = index.snapshot().expect("files");
            for (query, glob) in [
                ("", None),
                ("alpha", None),
                ("alpha_7_", None),
                ("file19", None),
                ("empty", None),
                ("beta", Some("*.rs")),
                ("_3_of", Some("part2/*")),
                ("", Some("**/*1.rs")),
                ("rs\nalpha", None),
                ("none", None),
            ] {
                let mut asked = json!({ "query": query });
                if let Some(glob) = glob {
                    asked["glob"] = json!(glob);
                }
                let told = call(&server, 1, "map", asked);
                let expected = map_of_each(&folder.0, &files, query, glob);
                assert_eq!(text_of(&told), expected, "{when}: {query:?} {glob:?}");
            }
        };
        check("first");
        folder.write("part3/File3.rs", &code(9, "Beta"));
        folder.write("part1/File1.rs", "");
        check("two files changed");
        for n in 0..100 {
            folder.write(&format!("part{}/File{n}.rs", n % 7), &code(n + 1, "Beta"));
        }
        check("many files changed");
        folder.write("part0/new.rs", "pub fn beta() {}\n");
        check("a new file");
    }

    #[test]
    fn a_cut_search_tells_how_many_files_are_left_the_same_cold_and_warm() {
        let folder = Folder::new("cut");
        for n in 0..500 {
            let some = if n % 2 == 0 { "some line\n" } else { "none\n" };
            folder.write(
                &format!("{n}.txt"),
                &["every line\n", some].concat().repeat(20),
            );
        }
        let ask = |pattern: &str| {
            let index = Index::open(&folder.0, Rules::Any);
            let read = || {
                let files = index.snapshot().expect("files");
                output_of(&index, (&*files).into(), pattern, Mode::Lines)
            };
            let cold = read();
            index.warm().expect("warm");
            assert_eq!(read(), cold);
            let shown = cold.lines().filter(|line| line.ends_with(".txt")).count();
            (shown, cold.lines().last().expect("a line").to_string())
        };
        let (shown, told) = ask("some");
        assert!((50..250).contains(&shown));
        let left = 250 - shown;
        assert!(told.starts_with(&format!("[Cut here: {left} more files match")));
        let (shown, told) = ask("every");
        let left = 500 - shown;
        assert!(left > 200 && told.starts_with(&format!("[Cut here: {left} more files match")));
    }

    #[test]
    fn a_file_that_the_cut_takes_away_counts_as_one_of_those_not_shown() {
        let folder = Folder::new("cut-between");
        // 221 of these paths, each with a line end after it, end one byte past the limit.
        for n in 0..230 {
            folder.write(&format!("{n:0180}"), "line\n");
        }
        let server = Server::new(folder.0.clone(), Arc::default());
        let arguments = json!({ "pattern": "line", "output": "files" });
        let answer = call(&server, 1, "search", arguments);
        let (shown, told) = text_of(&answer).rsplit_once('\n').expect("a cut");
        assert_eq!(shown.lines().count(), 220);
        assert!(told.starts_with("[Cut here: 10 more files match"));
    }

    #[test]
    fn a_glob_is_asked_only_of_files_that_can_match_and_a_bad_one_is_told_first() {
        let folder = Folder::new("glob");
        for n in 0..20 {
            let text = if n < 4 { "needle\n" } else { "other\n" };
            folder.write(&format!("{n}.{}", ["rs", "py"][n % 2]), text);
        }
        let index = Index::open(&folder.0, Rules::Any);
        index.warm().expect("warm");
        let files = index.snapshot().expect("files");
        let glob = Glob::new("*.py").expect("glob");
        let asked = std::cell::RefCell::new(Vec::new());
        let wanted = |name: &str| {
            asked.borrow_mut().push(name.to_string());
            glob.matches(name)
        };
        let part = Part {
            wanted: Some(&wanted),
            ..Part::from(&*files)
        };
        let told = output_of(&index, part, "needle", Mode::Files);
        assert_eq!(told, "1.py\n3.py");
        assert_eq!(asked.into_inner(), ["0.rs", "1.py", "2.rs", "3.py"]);

        let server = Server::new(folder.0.clone(), Arc::default());
        for bad in [
            json!({ "glob": "[" }),
            json!({ "glob": "[", "pattern": "(" }),
            json!({ "glob": "[", "pattern": "needle", "output": "none" }),
        ] {
            let told = call(&server, 1, "search", bad);
            assert!(text_of(&told).starts_with("The glob [ is not valid"));
        }
    }

    #[test]
    fn a_glob_with_a_nul_names_no_short_file() {
        let folder = Folder::new("nul");
        folder.write("a.ts", "one\n");
        let server = Server::new(folder.0.clone(), Arc::default());
        for (glob, told) in [("*a.ts", "a.ts"), ("*\0a.ts", "No file.")] {
            let answer = call(&server, 1, "files", json!({ "glob": glob }));
            assert_eq!(text_of(&answer), told);
        }
    }

    #[test]
    fn the_sure_ends_of_a_glob_turn_away_no_path_it_matches() {
        let globs = [
            "**/lib.rs",
            "a/**/b.rs",
            "a/**",
            "a/b.rs",
            "a/*/b.rs",
            "a/{b,c/d}.rs",
            "{a,b}/**/*.{rs,ts}",
            "a/[bc]*.rs",
            "a/b].rs",
            "**/b?rs",
            "ab*ba",
            "**/[!x]*",
        ];
        let paths = [
            "a/b.rs",
            "a/c/b.rs",
            "a/c/d.rs",
            "a/b",
            "b/a/x.ts",
            "lib.rs",
            "a/lib.rs",
            "a/b].rs",
            "b.rs",
            "aba",
            "abba",
            "x",
            "a/c/d/e/b.rs",
            "alib.rs",
        ];
        let mut matched = 0;
        for glob in globs {
            let built = GlobBuilder::new(glob).literal_separator(true).build();
            let set = built.expect("glob").compile_matcher();
            let (start, end) = sure_ends(glob);
            for path in paths.iter().filter(|path| set.is_match(path)) {
                assert!(
                    path.starts_with(&start) && path.ends_with(&end),
                    "{glob} {path}"
                );
                matched += 1;
            }
        }
        assert!(matched > 20);
    }

    #[test]
    fn a_program_that_keeps_answers_reads_the_change_count_and_no_model_sees_it() {
        let folder = Folder::new("changes");
        folder.write("a.txt", "a\n");
        let server = Server::new(folder.0.clone(), Arc::default());
        let count = |id: u64| -> u64 {
            let answer = call(&server, id, "changes", json!({}));
            text_of(&answer).parse().expect("a number")
        };
        let first = count(1);
        assert_eq!(count(2), first);
        folder.write("a.txt", "b\n");
        assert!(count(3) > first);
        let named = call(&server, 4, "changes", json!({ "since": first }));
        let named: Value = serde_json::from_str(text_of(&named)).expect("JSON");
        assert_eq!(named["changed"][0]["path"], "a.txt");
        let lost = call(&server, 5, "changes", json!({ "since": 1 }));
        assert!(text_of(&lost).contains("\"changed\":null"));
        let both = call(&server, 6, "changes", json!({ "refs": true }));
        let both: Value = serde_json::from_str(text_of(&both)).expect("JSON");
        assert_eq!(both["count"], count(7));
        assert!(both["refs"].is_u64());
        assert_eq!(both["files"], false);
        let looked = call(
            &server,
            8,
            "changes",
            json!({ "refs": true, "files": true }),
        );
        let looked: Value = serde_json::from_str(text_of(&looked)).expect("JSON");
        assert_eq!(looked["files"], true);
        assert!(!server.tools().to_string().contains("\"changes\""));
    }

    #[test]
    fn a_bad_call_is_a_tool_error_the_model_can_read() {
        let folder = Folder::new("errors");
        folder.write("a.txt", "a\n");
        let server = Server::new(folder.0.clone(), Arc::default());
        let bad = call(&server, 1, "search", json!({ "pattern": "(" }));
        assert_eq!(bad["result"]["isError"], true);
        let outside = call(&server, 2, "files", json!({ "path": "../x" }));
        assert_eq!(outside["result"]["isError"], true);
        let missing = call(&server, 3, "files", json!({ "root": "Z:/no/such/folder" }));
        assert_eq!(missing["result"]["isError"], true);
        let broad = std::env::temp_dir();
        let drive = broad.ancestors().last().expect("a drive");
        let refused = call(&server, 5, "files", json!({ "root": drive }));
        assert!(text_of(&refused).contains("a whole drive"));
        let unknown = call(&server, 4, "grep", json!({}));
        assert_eq!(unknown["error"]["code"], -32602);
    }

    #[test]
    fn paths_and_results_are_normalised_and_bounded() {
        let root = if cfg!(windows) {
            PathBuf::from(r"C:\Work\Repo")
        } else {
            PathBuf::from("/work/repo")
        };
        assert_eq!(scope_of(&root, Some("./src/")), Ok(Some("src".to_string())));
        assert_eq!(scope_of(&root, Some(".")), Ok(None));
        let inside = if cfg!(windows) {
            r"c:\work\repo\src\a.rs"
        } else {
            "/work/repo/src/a.rs"
        };
        assert_eq!(
            scope_of(&root, Some(inside)),
            Ok(Some("src/a.rs".to_string()))
        );
        assert!(scope_of(&root, Some("src/../../x")).is_err());
        let long = (0..10_000)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let cut = bounded(long);
        assert!(cut.len() < MAX_CHARS + 100);
        assert!(cut.ends_with("more lines not shown: narrow the pattern, path or glob.]"));
    }
}
