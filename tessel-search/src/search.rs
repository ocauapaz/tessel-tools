//! The search: what `git grep --untracked -I -P` prints for a list of files, in the same shape,
//! searched in parallel. Tessel asks git for the files (so pathspecs, ignores and untracked
//! files mean what they did) and joins the blocks this returns.
//!
//! Where it differs from git on purpose: a UTF-8 byte order mark is left out of the first line,
//! and a UTF-16 file with a byte order mark is searched as its text, where git takes it for a
//! binary file.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use pcre2::bytes::{Regex, RegexBuilder};
use rayon::prelude::*;

use crate::find::{Next, Text as Sought};
use crate::grams::{self, Grams, Need};
use crate::index::{self, Entry, Files, Row};
use crate::postings::{Allowed, Postings};
use crate::texts::{self, FxHasher, Kept, Mark, BLOCK};

#[cfg(feature = "cli")]
mod card;

/// How many leading bytes decide that a file is binary, as git's `buffer_is_binary`.
const BINARY_PROBE: usize = 8000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// `-n --heading --break [-C n]`: the path, then `12:text` matches and `11-text` context.
    Lines,
    /// `-c`: `path:count`.
    Count,
    /// `-l`: the path.
    Files,
}

impl Mode {
    pub fn parse(value: &str) -> Option<Mode> {
        match value {
            "lines" => Some(Mode::Lines),
            "count" => Some(Mode::Count),
            "files" => Some(Mode::Files),
            _ => None,
        }
    }
}

/// One file's part of the output, without the line end after it.
pub struct Block {
    pub path: String,
    pub text: String,
}

/// git compiles `-P` with PCRE2_MULTILINE, and for a pattern of ASCII alone without UTF.
pub fn compile(pattern: &str) -> Result<Regex, String> {
    let build = |pattern: &str| {
        RegexBuilder::new()
            .multi_line(true)
            .jit_if_available(true)
            .build(pattern)
            .map_err(|error| error.to_string())
    };
    let regex = build(pattern)?;
    if skips_a_way(pattern) {
        return build(&format!("(*NO_START_OPT){pattern}"));
    }
    Ok(regex)
}

/// Whether PCRE2's compiled code can skip a match. In `items?[0-9]{0,2}|end` its look for a start reads
/// the class that can be absent, and then takes the `e` of the next way for a letter that repeats
/// (`scan_prefix` of pcre2_jit_compile.c, 10.46): it finds no `end`. A way is a branch, or what comes
/// after a piece that can be absent too.
fn skips_a_way(pattern: &str) -> bool {
    let counts = pattern.split('{').skip(1);
    let from_none = counts.filter(|count| count.trim_start().starts_with([',', '0']));
    match from_none.count() {
        0 => false,
        1 => pattern.contains('[') && pattern.contains(['|', '?', '*']),
        _ => pattern.contains('['),
    }
}

/// A file's size and time as the runtime's walk read them. A cached text is used only while
/// the walk still reads the same pair, so the cache costs no system call of its own.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stamp {
    pub size: f64,
    pub mtime: f64,
}

/// What a search keeps of a file: its text, which other files with the same one share, or the filter
/// alone, that tells most patterns have no match in it without reading that text.
#[derive(Clone)]
pub enum Doc {
    Binary,
    Held(Arc<Kept>),
    /// Too big to hold, or past the limit: read again where the filter lets it through.
    OnDisk(Arc<Grams>),
}

impl Doc {
    /// What to keep of a text, and the text when that does not hold it.
    fn of(text: Text) -> (Doc, Option<Text>) {
        match text {
            Text::Read(bytes) => match texts::keep(bytes) {
                Ok(kept) => (Doc::Held(kept), None),
                Err((bytes, grams)) => (Doc::OnDisk(Arc::new(grams)), Some(Text::Read(bytes))),
            },
            mapped => (
                Doc::OnDisk(Arc::new(Grams::of(mapped.bytes()))),
                Some(mapped),
            ),
        }
    }

    fn text(&self) -> Option<&[u8]> {
        match self {
            Doc::Held(kept) => Some(&kept.bytes),
            Doc::Binary | Doc::OnDisk(_) => None,
        }
    }

    fn grams(&self) -> Option<&Grams> {
        match self {
            Doc::Binary => None,
            Doc::Held(kept) => Some(&kept.grams),
            Doc::OnDisk(grams) => Some(grams),
        }
    }

    /// The memory of the text it holds and its filter, which other files can share.
    pub fn bytes(&self) -> usize {
        self.text().map_or(0, <[u8]>::len) + self.grams().map_or(0, Grams::bytes)
    }

    /// Whether a match is possible, told by the filter alone.
    fn may_match(&self, need: &Need) -> bool {
        self.grams().is_some_and(|grams| need.allows(grams))
    }
}

type FxBuild = std::hash::BuildHasherDefault<FxHasher>;

/// By root, then by the file's path below it, so a lookup builds no path.
type DocCache = HashMap<String, HashMap<String, (Stamp, Doc), FxBuild>>;

/// What the searches of a caller with its own file list keep between them: opening and reading
/// thousands of files is most of a search's time on Windows. The index keeps its own.
fn cache() -> std::sync::MutexGuard<'static, DocCache> {
    static CACHE: OnceLock<Mutex<DocCache>> = OnceLock::new();
    CACHE
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Files of at least this many bytes are mapped, never read into memory nor cached.
const MAP_BYTES: u64 = 16 * 1024 * 1024;

/// A text to match: read into memory, or a big file mapped (with the bytes of a mark to skip).
enum Text {
    Read(Vec<u8>),
    Mapped(memmap2::Mmap, usize),
}

impl Text {
    fn bytes(&self) -> &[u8] {
        match self {
            Text::Read(bytes) => bytes,
            Text::Mapped(map, skip) => &map[*skip..],
        }
    }
}

/// What a search read of a file: its text and the file's size, a binary file, or nothing there.
enum OnDisk {
    Text(Text, u64),
    Binary,
    Gone,
}

/// How a file's first bytes say its text is written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Encoding {
    Plain,
    Utf8Mark,
    Utf16Le,
    Utf16Be,
    Binary,
}

fn encoding_of(head: &[u8]) -> Encoding {
    if head.starts_with(&[0xEF, 0xBB, 0xBF]) {
        Encoding::Utf8Mark
    } else if head.starts_with(&[0xFF, 0xFE, 0, 0]) {
        // UTF-32 has the same first two bytes; it is rare enough to stay binary.
        Encoding::Binary
    } else if head.starts_with(&[0xFF, 0xFE]) {
        Encoding::Utf16Le
    } else if head.starts_with(&[0xFE, 0xFF]) {
        Encoding::Utf16Be
    } else if memchr::memchr(0, &head[..head.len().min(BINARY_PROBE)]).is_some() {
        Encoding::Binary
    } else {
        Encoding::Plain
    }
}

/// The text as UTF-8 (other text as it is), without its byte order mark.
fn decode(mut bytes: Vec<u8>, encoding: Encoding) -> Vec<u8> {
    let utf16 = |bytes: &[u8], unit: fn([u8; 2]) -> u16| {
        let units = bytes[2..].as_chunks::<2>().0.iter().map(|pair| unit(*pair));
        char::decode_utf16(units)
            .map(|decoded| decoded.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect::<String>()
            .into_bytes()
    };
    match encoding {
        Encoding::Utf8Mark => {
            bytes.drain(..3);
            bytes
        }
        Encoding::Utf16Le => utf16(&bytes, u16::from_le_bytes),
        Encoding::Utf16Be => utf16(&bytes, u16::from_be_bytes),
        Encoding::Plain | Encoding::Binary => bytes,
    }
}

fn read_file(place: &Path, file: &str) -> Result<OnDisk, String> {
    match read_text(place) {
        Ok(found) => Ok(found),
        // git lists a tracked file deleted from the folder, and a submodule as a folder: grep skips both.
        Err(error) if error.kind() == ErrorKind::NotFound || place.is_dir() => Ok(OnDisk::Gone),
        Err(error) => Err(format!("Could not read {file}: {error}")),
    }
}

/// A file to search.
struct Item<'a> {
    of: Of<'a>,
    /// The blocks of its text in the posting lists, where they tell which ones can hold a match.
    blocks: Option<Range<u32>>,
}

enum Of<'a> {
    Entry(&'a Entry),
    /// A file of a caller's own list, and the place of what searches keep of it.
    File(&'a str, Option<Stamp>, &'a OnceLock<Doc>),
}

impl<'a> Item<'a> {
    fn file(&self) -> &'a str {
        match self.of {
            Of::Entry(entry) => &entry.path,
            Of::File(file, ..) => file,
        }
    }

    fn stamp(&self) -> Option<Stamp> {
        match self.of {
            Of::Entry(entry) => entry.known_stamp(),
            Of::File(_, stamp, _) => stamp,
        }
    }

    fn doc(&self) -> &'a OnceLock<Doc> {
        match self.of {
            Of::Entry(entry) => &entry.doc,
            Of::File(.., doc) => doc,
        }
    }
}

/// A line that matches: where its text starts and ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Hit {
    start: usize,
    end: usize,
}

enum Source<'a> {
    Held(&'a Kept),
    /// Read by this search, and held.
    Read(Arc<Kept>),
    Once(Text),
}

impl Source<'_> {
    fn bytes(&self) -> &[u8] {
        match self {
            Source::Held(kept) => &kept.bytes,
            Source::Read(kept) => &kept.bytes,
            Source::Once(text) => text.bytes(),
        }
    }

    /// Places of the text whose line number is known.
    fn marks(&self) -> &[Mark] {
        match self {
            Source::Held(kept) => &kept.marks,
            Source::Read(kept) => &kept.marks,
            Source::Once(_) => &[],
        }
    }
}

/// A file's text with the lines of it that match.
pub struct Matched<'a> {
    source: Source<'a>,
    hits: Vec<Hit>,
}

impl Matched<'_> {
    /// How many lines match; 1 at most where the search asked for the files alone.
    pub fn count(&self) -> usize {
        self.hits.len()
    }

    /// The file's part of the output.
    pub fn text(&self, file: &str, mode: Mode, context: usize) -> String {
        let mut out = Vec::new();
        write_file(
            &mut out,
            file,
            &self.source,
            &self.hits,
            mode,
            context,
            usize::MAX,
        );
        // What is no text became the replacement character as it was written.
        String::from_utf8_lossy(&out).into_owned()
    }
}

/// Adds a file's part to an output that is cut at `limit` bytes: once it is longer than that, the
/// rest is left out.
fn write_file(
    out: &mut Vec<u8>,
    file: &str,
    source: &Source,
    hits: &[Hit],
    mode: Mode,
    context: usize,
    limit: usize,
) {
    out.extend_from_slice(file.as_bytes());
    match mode {
        Mode::Files => {}
        Mode::Count => write_number(out, b':', hits.len(), b""),
        Mode::Lines => write_lines(out, source, hits, context, limit),
    }
}

/// Adds a number between what stands before and after it.
fn write_number(out: &mut Vec<u8>, before: u8, mut number: usize, after: &[u8]) {
    let mut digits = [0u8; 22];
    let mut at = digits.len() - after.len();
    digits[at..].copy_from_slice(after);
    loop {
        at -= 1;
        digits[at] = b'0' + (number % 10) as u8;
        number /= 10;
        if number == 0 {
            break;
        }
    }
    at -= 1;
    digits[at] = before;
    out.extend_from_slice(&digits[at..]);
}

/// Adds a part of a text, with the replacement character for what is no text.
fn write_text(out: &mut Vec<u8>, bytes: &[u8]) {
    if bytes.is_ascii() {
        out.extend_from_slice(bytes);
    } else {
        out.extend_from_slice(String::from_utf8_lossy(bytes).as_bytes());
    }
}

impl Hit {
    fn least_bytes(&self) -> usize {
        self.end - self.start + 3
    }
}

/// Reads a file. What it holds is kept only when it is still the file the stamp names: one that
/// changed after the walk is read again next time. Of one whose text is known not to be held, only
/// the text comes back: to try to hold it again in each search costs more than the search.
fn load(base: &str, item: &Item) -> Result<(Option<Doc>, Option<Text>), String> {
    let file = item.file();
    let stamp = item.stamp().filter(|_| item.doc().get().is_none());
    Ok(
        match read_file(Path::new(&format!("{base}/{file}")), file)? {
            OnDisk::Gone => (None, None),
            OnDisk::Binary => (stamp.map(|_| Doc::Binary), None),
            OnDisk::Text(text, size) => {
                if stamp.is_some_and(|stamp| size as f64 == stamp.size) {
                    let (doc, text) = Doc::of(text);
                    (Some(doc), text)
                } else {
                    (None, Some(text))
                }
            }
        },
    )
}

/// How much of a file a search looks for.
#[derive(Clone, Copy)]
struct Goal {
    /// The first line that matches alone.
    first_only: bool,
    /// The bytes of matching lines past which no more are shown, so none past them is looked for.
    room: usize,
}

/// A search and what each part of it reads.
struct Search<'a> {
    base: String,
    matcher: Matcher,
    /// What the posting lists let through, for the items that they have.
    allowed: Option<&'a Allowed>,
}

impl Search<'_> {
    /// Finds the lines of one file, and returns its text where there are any. What it reads of the
    /// file stays with the item.
    fn examine<'a>(
        &self,
        item: &Item<'a>,
        fast: Option<&regex::bytes::Regex>,
        goal: Goal,
        hits: &mut Vec<Hit>,
    ) -> Result<Option<Source<'a>>, String> {
        hits.clear();
        let need = &self.matcher.need;
        let source = if let Some(Doc::Held(kept)) = item.doc().get() {
            // The lists tell more than the file's own filter.
            (item.blocks.is_some() || need.allows(&kept.grams)).then_some(Source::Held(kept))
        } else {
            let (doc, text) = load(&self.base, item)?;
            if let Some(doc) = &doc {
                let _ = item.doc().set(doc.clone());
            }
            match (text, doc) {
                (Some(text), _) => Some(Source::Once(text)),
                (None, Some(Doc::Held(kept))) if need.allows(&kept.grams) => {
                    Some(Source::Read(kept))
                }
                _ => None,
            }
        };
        let Some(source) = source else {
            return Ok(None);
        };
        let bytes = source.bytes();
        let ended = match (&source, &item.blocks, self.allowed) {
            (Source::Held(kept), Some(blocks), Some(allowed)) => {
                ranges(kept, blocks.clone(), allowed).try_for_each(|within| {
                    match self.matcher.lines(fast, bytes, within, goal, hits) {
                        Ok(true) => Ok(()),
                        Ok(false) => Err(None),
                        Err(error) => Err(Some(error)),
                    }
                })
            }
            _ => self
                .matcher
                .lines(fast, bytes, 0..bytes.len(), goal, hits)
                .map(|_| ())
                .map_err(Some),
        };
        if let Err(Some(error)) = ended {
            return Err(format!("The pattern failed on {}: {error}", item.file()));
        }
        Ok((!hits.is_empty()).then_some(source))
    }

    /// What the search finds of one file, with lines of its own.
    fn matched<'a>(
        &self,
        item: &Item<'a>,
        fast: Option<&regex::bytes::Regex>,
        goal: Goal,
        hits: &mut Vec<Hit>,
    ) -> Result<Option<Matched<'a>>, String> {
        let source = self.examine(item, fast, goal, hits)?;
        Ok(source.map(|source| Matched {
            source,
            hits: std::mem::take(hits),
        }))
    }

    /// Asks `one` about each file, up to the first that fails: `alone`, or by all threads. What is found
    /// does not hang on which thread was the fastest. `one` is given space for the lines of a file.
    fn ask_each<'a: 'i, 'i, T: Send>(
        &self,
        items: &[&'i Item<'a>],
        alone: bool,
        one: impl Fn(&Item<'a>, Option<&regex::bytes::Regex>, &mut Vec<Hit>) -> Result<T, String> + Sync,
    ) -> Asked<T> {
        /// The files that a thread takes up at a time.
        const TOGETHER: usize = 8;
        let fast = self.matcher.fast.get().and_then(Option::as_ref);
        let ask = |fast: Option<&regex::bytes::Regex>, group: &[&Item<'a>]| {
            bring_near(group.iter().copied(), self.allowed);
            let (mut found, mut hits) = (Vec::with_capacity(group.len()), Vec::new());
            for item in group {
                match one(item, fast, &mut hits) {
                    Ok(one) => found.push(one),
                    Err(error) => return (found, Some(error)),
                }
            }
            (found, None)
        };
        // Too few to share: one more thread to wake is one more to wait for.
        let groups: Vec<Asked<T>> = if alone || items.len() < TOGETHER {
            let (mut groups, mut left) = (Vec::new(), items.chunks(2 * TOGETHER));
            while groups
                .last()
                .is_none_or(|(_, failed): &Asked<T>| failed.is_none())
            {
                let Some(group) = left.next() else { break };
                groups.push(ask(fast, group));
            }
            groups
        } else {
            let first_failed = AtomicUsize::new(usize::MAX);
            let groups = items.par_chunks(TOGETHER).enumerate();
            groups
                // Each thread its own clone of Rust's regex: threads that share one wait on its pool.
                .map_init(
                    || fast.cloned(),
                    |fast, (at, group)| {
                        if at > first_failed.load(Ordering::Relaxed) {
                            return (Vec::new(), None);
                        }
                        let asked = ask(fast.as_ref(), group);
                        if asked.1.is_some() {
                            first_failed.fetch_min(at, Ordering::Relaxed);
                        }
                        asked
                    },
                )
                .collect()
        };
        let (mut all, mut failed) = (Vec::with_capacity(items.len()), None);
        for (found, failure) in groups {
            all.extend(found);
            failed = failure;
            if failed.is_some() {
                break;
            }
        }
        (all, failed)
    }

    /// Which of the files match, as places in the list, up to the first that fails. It is all that a cut
    /// output tells of the files past its end, so an engine that knows it sooner can take the place of
    /// this. A text that several of them have is asked once; `count` is how many texts the lists have.
    fn matching(&self, files: &[Candidate], count: usize) -> Asked<usize> {
        let mut items: Vec<&Item> = Vec::with_capacity(files.len());
        // For each text of the lists, 0 or the place past its first file in `items`.
        let mut item_with = vec![0u32; count];
        let mut item_at = Vec::with_capacity(files.len());
        let mut bytes = 0;
        for file in files {
            let known = file.text.map(|text| &mut item_with[text as usize]);
            if let Some(place) = known.as_ref().filter(|place| ***place > 0) {
                item_at.push(**place as usize - 1);
                continue;
            }
            item_at.push(items.len());
            items.push(&file.item);
            bytes += file.bytes;
            if let Some(place) = known {
                *place = items.len() as u32;
            }
        }
        let goal = Goal {
            first_only: true,
            room: usize::MAX,
        };
        let alone = bytes <= self.matcher.alone_bytes();
        let (found, failed) = self.ask_each(&items, alone, |item, fast, hits| {
            Ok(self.examine(item, fast, goal, hits)?.is_some())
        });
        let asked = files.iter().zip(item_at);
        let matching = asked
            .take_while(|(_, item)| *item < found.len())
            .filter(|(_, item)| found[*item])
            .map(|(file, _)| file.at);
        (matching.collect(), failed)
    }
}

/// What is found of the files asked about, in their order, up to the first that fails, and why that
/// one did.
type Asked<T> = (Vec<T>, Option<String>);

/// The parts of a text that can hold a match: its blocks that the lists let through, those side by
/// side as one.
fn ranges<'a>(
    kept: &'a Kept,
    blocks: Range<u32>,
    allowed: &'a Allowed,
) -> impl Iterator<Item = Range<usize>> + 'a {
    let start = blocks.start;
    let place = move |block: u32| match kept.marks.get((block - start) as usize) {
        Some(mark) => mark.at as usize,
        None => kept.bytes.len(),
    };
    let mut left = blocks;
    std::iter::from_fn(move || {
        let first = left.find(|block| allowed.holds(*block))?;
        let end = left
            .find(|block| !allowed.holds(*block))
            .unwrap_or(left.end);
        Some(place(first)..place(end))
    })
}

fn base_of(root: &Path) -> String {
    root.to_string_lossy()
        .trim_end_matches(['/', '\\'])
        .to_string()
}

/// Each file that has a match, in the order given. With `stamps` (one per file, a negative
/// size for one the walk did not read), a file whose stamp is unchanged is matched from the
/// cache, and a file read here is kept for the next search.
pub fn search_files(
    root: &Path,
    files: &[String],
    stamps: Option<&[Stamp]>,
    pattern: &str,
    mode: Mode,
    context: usize,
) -> Result<Vec<Block>, String> {
    let matcher = Matcher::new(pattern, None)?;
    if stamps.is_some_and(|stamps| stamps.len() != files.len()) {
        return Err("A search needs one stamp per file".to_string());
    }
    let base = base_of(root);
    // The files the filter lets through, with the texts kept of them; a file to read has none.
    let listed = {
        let cache = cache();
        let kept = cache.get(&base);
        files
            .iter()
            .enumerate()
            .filter_map(|(index, file)| {
                let stamp = stamps
                    .map(|stamps| stamps[index])
                    .filter(|stamp| stamp.size >= 0.0);
                let doc = stamp
                    .and_then(|stamp| kept?.get(file.as_str()).filter(|kept| kept.0 == stamp))
                    .map(|(_, doc)| doc);
                if doc.is_some_and(|doc| !doc.may_match(&matcher.need)) {
                    return None;
                }
                let doc = doc.filter(|doc| doc.text().is_some());
                Some((
                    file,
                    stamp,
                    doc.cloned().map_or_else(OnceLock::new, OnceLock::from),
                ))
            })
            .collect::<Vec<_>>()
    };
    let items: Vec<Item> = listed
        .iter()
        .map(|(file, stamp, doc)| Item {
            of: Of::File(file, *stamp, doc),
            blocks: None,
        })
        .collect();
    let to_read: Vec<&Item> = items
        .iter()
        .filter(|item| item.doc().get().is_none())
        .collect();
    let search = Search {
        base,
        matcher,
        allowed: None,
    };
    let goal = Goal {
        first_only: mode == Mode::Files,
        room: usize::MAX,
    };
    let held: Option<usize> = items
        .iter()
        .map(|item| item.doc().get()?.text().map(<[u8]>::len))
        .sum();
    let alone = held.is_some_and(|bytes| bytes <= search.matcher.alone_bytes());
    let asked: Vec<&Item> = items.iter().collect();
    let (found, failed) = search.ask_each(&asked, alone, |item, fast, hits| {
        search.matched(item, fast, goal, hits)
    });
    if let Some(error) = failed {
        return Err(error);
    }
    if to_read.iter().any(|item| item.doc().get().is_some()) {
        let mut cache = cache();
        let kept = cache.entry(search.base).or_default();
        for item in to_read {
            if let (Some(stamp), Some(doc)) = (item.stamp(), item.doc().get()) {
                kept.insert(item.file().to_string(), (stamp, doc.clone()));
            }
        }
    }
    Ok(items
        .iter()
        .zip(found)
        .filter_map(|(item, matched)| {
            Some(Block {
                path: item.file().to_string(),
                text: matched?.text(item.file(), mode, context),
            })
        })
        .collect())
}

/// A search of no more files than this does not look at the posting lists.
const FEW_FILES: usize = 64;

/// How much text the first step of a count that would read too much asks about; each step after it four
/// times more.
const FIRST_STEP_BYTES: f64 = 512.0 * 1024.0;

/// How many files past the end of its output a search looks for before it may end without the rest:
/// where one of them fails, or where there is too much to read (`reads_too_much`).
const MORE_FILES: usize = 200;

/// The most text that no search has read yet, and the most that each one reads again as it is not
/// held, that is read only to count the files past an output. The first is as much as is held.
const COUNT_NEW_BYTES: f64 = texts::MAX_BYTES as f64;
const COUNT_AGAIN_BYTES: f64 = 16.0 * 1024.0 * 1024.0;

/// The entries that have a match, in the order given.
pub struct Matches<'a> {
    /// All that the output shows, and those read with the last of them.
    pub files: Vec<(&'a Arc<Entry>, Matched<'a>)>,
    /// The ones after them, when the output is cut.
    pub more: Vec<&'a Arc<Entry>>,
    /// False when more can match than these.
    pub whole: bool,
}

/// The entries that have a match, matched from what each entry keeps. Once the output in `mode`
/// is sure to be longer than `enough` bytes, the entries left are only asked whether they match:
/// each one, or in a folder with too much text to read, those up to the step that finds enough.
pub fn search_entries<'a>(
    root: &Path,
    files: &'a Files,
    pattern: &str,
    mode: Mode,
    enough: usize,
) -> Result<Matches<'a>, String> {
    search_part(root, Part::from(files), pattern, mode, enough)
}

/// The files of a list that a search is about.
pub struct Part<'a> {
    pub files: &'a Files,
    pub within: Range<usize>,
    /// Tells by its `Files::name` whether a file is one of them: asked only of those that can hold a
    /// match.
    pub wanted: Option<&'a dyn Fn(&str) -> bool>,
}

impl<'a> From<&'a Files> for Part<'a> {
    /// All of them.
    fn from(files: &'a Files) -> Part<'a> {
        Part {
            files,
            within: 0..files.len(),
            wanted: None,
        }
    }
}

/// What the posting lists tell of the files of a search.
struct Lists {
    postings: Arc<Postings>,
    row: Arc<Row>,
    /// The blocks to read; None for all of them.
    allowed: Option<Allowed>,
}

/// Which files of a list can hold a match, told for 64 of them at a time.
enum Can<'a> {
    /// The bitmap of them.
    Known(Vec<u64>),
    /// Those with a text of a bitmap by its number in the lists, and the bitmap of those that are not in
    /// the lists.
    Listed(Vec<u64>, &'a [index::Known], Vec<u64>),
    /// All but the binary ones.
    Text(&'a [index::Known]),
    /// Those that this lets through.
    Asked(Box<dyn Fn(usize) -> bool + 'a>),
}

/// The places, in order, of the files that can hold a match.
struct Places<'a> {
    can: Can<'a>,
    within: Range<usize>,
    /// The next word of the bitmap, and what is left of the last one.
    word: usize,
    left: u64,
}

impl<'a> Places<'a> {
    fn new(within: Range<usize>, can: Can<'a>) -> Places<'a> {
        Places {
            can,
            word: within.start / 64,
            within,
            left: 0,
        }
    }

    /// The bits of a word that has a place in `within`.
    fn read(&self, word: usize) -> u64 {
        let start = word * 64;
        let places = start.max(self.within.start)..(start + 64).min(self.within.end);
        let inside = |bits: u64| {
            let bits = bits & u64::MAX << (places.start - start);
            bits & u64::MAX >> (start + 64 - places.end)
        };
        let ask = |can: &dyn Fn(usize) -> bool| {
            let bit = |at: usize| u64::from(can(at)) << (at - start);
            places.clone().fold(0, |bits, at| bits | bit(at))
        };
        match &self.can {
            Can::Known(words) => inside(words[word]),
            Can::Listed(allowed, texts, unlisted) => {
                let texts = &texts[start..texts.len().min(start + 64)];
                // A number past the last text stands for a file that is not in the lists.
                let last = allowed.len() - 1;
                let bits = texts.iter().rev().fold(0, |bits, text| {
                    let word = allowed[(*text as usize / 64).min(last)];
                    bits << 1 | word >> (text % 64) & 1
                });
                inside(bits | unlisted[word])
            }
            Can::Text(texts) => ask(&|at| texts[at] != index::BINARY),
            Can::Asked(can) => ask(can),
        }
    }
}

impl Iterator for Places<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        while self.left == 0 {
            if self.word * 64 >= self.within.end {
                return None;
            }
            self.left = self.read(self.word);
            self.word += 1;
        }
        let bit = self.left.trailing_zeros() as usize;
        self.left &= self.left - 1;
        Some((self.word - 1) * 64 + bit)
    }
}

impl Lists {
    /// Which files can hold a match. `own_filter` tells it of one that is not in the lists.
    fn can_match(&self, own_filter: impl Fn(usize) -> bool) -> Can<'_> {
        let Some(allowed) = &self.allowed else {
            return Can::Text(&self.row.texts);
        };
        let mut words = vec![0u64; self.row.texts.len().div_ceil(64)];
        let mut add = |at: usize| words[at / 64] |= 1 << (at % 64);
        let unlisted = self.row.unlisted.iter().map(|at| *at as usize);
        unlisted.filter(|at| own_filter(*at)).for_each(&mut add);
        // With many blocks to read, each file is asked as the search comes to it: most such searches
        // end long before the last one.
        if allowed.count > self.row.texts.len() / 32 {
            // One word more than the texts take, for those files that have none of them.
            let mut texts = vec![0u64; self.postings.texts().div_ceil(64) + 1];
            for text in allowed.blocks().map(|block| self.postings.text_of(block)) {
                texts[text as usize / 64] |= 1 << (text % 64);
            }
            return Can::Listed(texts, &self.row.texts, words);
        }
        let mut last = None;
        for block in allowed.blocks() {
            let text = self.postings.text_of(block);
            if last.replace(text) != Some(text) {
                self.row.places(text).for_each(&mut add);
            }
        }
        Can::Known(words)
    }

    /// The number of a file's text in the lists where other files have the same one, the blocks of it
    /// that tell what to read, and how much that is; None for a file that is not in the lists.
    fn of(&self, at: usize) -> Option<(Option<u32>, Option<Range<u32>>, usize)> {
        let text = self.row.texts[at];
        if text == index::UNLISTED {
            return None;
        }
        let shared = self.row.is_shared(text).then_some(text);
        let blocks = self.row.blocks[at].clone();
        Some(match &self.allowed {
            None => (shared, None, blocks.len() * BLOCK),
            Some(allowed) => {
                let read = allowed.count(blocks.clone()) * BLOCK;
                (shared, Some(blocks), read)
            }
        })
    }
}

/// A file that has a match, as a search comes to it.
pub struct Match<'a, 's> {
    pub entry: &'a Arc<Entry>,
    source: Source<'a>,
    hits: &'s [Hit],
}

impl<'a> Match<'a, '_> {
    /// Adds the file's part to an output that is cut at `limit` bytes: once it is longer than that,
    /// the rest is left out.
    pub fn write(&self, out: &mut Vec<u8>, mode: Mode, context: usize, limit: usize) {
        let file = &self.entry.path;
        write_file(out, file, &self.source, self.hits, mode, context, limit);
    }

    /// A length the file's part of the output is never shorter than.
    fn least_bytes(&self, mode: Mode) -> usize {
        let lines = match mode {
            Mode::Lines => self.hits.iter().map(Hit::least_bytes).sum(),
            Mode::Count | Mode::Files => 0,
        };
        self.entry.path.len() + lines
    }
}

/// A file that a search finds.
pub enum Found<'a, 's> {
    Match(Match<'a, 's>),
    /// One past the end of the output: it was only asked whether it matches.
    More(&'a Arc<Entry>),
}

/// `search_entries` of a part of a list.
pub fn search_part<'a>(
    root: &Path,
    part: Part<'a>,
    pattern: &str,
    mode: Mode,
    enough: usize,
) -> Result<Matches<'a>, String> {
    collected(|show| search_each(root, part, pattern, mode, enough, show))
}

/// The files that a search hands out, as lists.
fn collected<'a>(
    search: impl FnOnce(&mut dyn FnMut(Found<'a, '_>)) -> Result<bool, String>,
) -> Result<Matches<'a>, String> {
    let (mut files, mut more) = (Vec::new(), Vec::new());
    let whole = search(&mut |found| match found {
        Found::Match(found) => {
            let hits = found.hits.to_vec();
            let source = found.source;
            files.push((found.entry, Matched { source, hits }));
        }
        Found::More(entry) => more.push(entry),
    })?;
    Ok(Matches { files, more, whole })
}

/// What is kept of a file's text, once it was read.
fn held(doc: &OnceLock<Doc>) -> Option<&Kept> {
    match doc.get() {
        Some(Doc::Held(kept)) => Some(kept),
        _ => None,
    }
}

fn size_of(entry: &Entry) -> f64 {
    entry.known_stamp().map_or(0.0, |stamp| stamp.size)
}

/// Whether to ask each of these files, which the posting lists do not have, is to read too much of the
/// disk for a count.
fn reads_too_much<'a>(unlisted: impl Iterator<Item = &'a Arc<Entry>>) -> bool {
    let (mut new, mut again) = (0.0, 0.0);
    for entry in unlisted {
        match entry.doc.get() {
            None => new += size_of(entry),
            Some(Doc::OnDisk(_)) => again += size_of(entry),
            Some(Doc::Held(_) | Doc::Binary) => {}
        }
    }
    new > COUNT_NEW_BYTES || again > COUNT_AGAIN_BYTES
}

/// Where each step but the first starts, for a search of `places` in steps of `FIRST_STEP_BYTES` and
/// then four times more each.
fn step_starts(files: &Files, places: impl Iterator<Item = usize>) -> Vec<usize> {
    let (mut starts, mut bytes, mut step) = (Vec::new(), 0.0, FIRST_STEP_BYTES);
    for at in places {
        if bytes >= step {
            starts.push(at);
            (bytes, step) = (0.0, step * 4.0);
        }
        bytes += size_of(&files[at]);
    }
    starts
}

/// A file that can hold a match.
struct Candidate<'a> {
    /// Its place in the list.
    at: usize,
    item: Item<'a>,
    /// The number of its text in the posting lists, where other files have the same one.
    text: Option<u32>,
    /// How much of it is to read.
    bytes: usize,
}

/// How many files are brought near at a time, and how many bytes of the first block of each: past
/// those, the processor sees by itself where the reading goes.
const NEAR: usize = 16;
const NEAR_BYTES: usize = 512;

/// Asks the processor to bring a place of memory near, for a read soon after.
pub fn bring<T>(place: *const T) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: a prefetch reads nothing that the program sees and faults at no address.
    unsafe {
        use std::arch::x86_64::{_mm_prefetch, _MM_HINT_T0};
        _mm_prefetch::<_MM_HINT_T0>(place.cast());
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = place;
}

/// Brings near what a search reads of a few files, each step for all of them: to wait for each place
/// in turn, from the entry to the text, took longer than to look for the pattern there.
fn bring_near<'a: 'i, 'i>(
    items: impl Iterator<Item = &'i Item<'a>> + Clone,
    allowed: Option<&Allowed>,
) {
    for item in items.clone() {
        if let Of::Entry(entry) = item.of {
            bring(&entry.path);
        }
        bring(item.doc());
    }
    let kept = |item: &'i Item<'a>| held(item.doc()).map(|kept| (item, kept));
    for item in items.clone() {
        bring(item.file().as_ptr());
        if let Some((_, kept)) = kept(item) {
            bring(&kept.bytes);
            bring(&kept.marks);
        }
    }
    // Where the first block to read is in the marks of the text.
    let first = |item: &Item| match (&item.blocks, allowed) {
        (Some(blocks), Some(allowed)) => {
            let mut left = blocks.clone();
            left.position(|block| allowed.holds(block)).unwrap_or(0)
        }
        _ => 0,
    };
    for (item, kept) in items.clone().filter_map(kept) {
        bring(kept.marks.as_ptr().wrapping_add(first(item)));
    }
    for (item, kept) in items.filter_map(kept) {
        let Some(mark) = kept.marks.get(first(item)) else {
            continue;
        };
        let from = &kept.bytes[mark.at as usize..];
        for line in from[..from.len().min(NEAR_BYTES)].chunks(64) {
            bring(line.as_ptr());
        }
    }
}

/// The lines found so far in each text that more than one file has.
#[derive(Default)]
struct Told {
    /// For each text of the posting lists, 0 or the place past its lines in `lines`.
    texts: Vec<u32>,
    lines: Vec<Range<usize>>,
    hits: Vec<Hit>,
}

impl Told {
    fn get(&self, text: u32) -> Option<&[Hit]> {
        let at = self.texts.get(text as usize)?.checked_sub(1)?;
        Some(&self.hits[self.lines[at as usize].clone()])
    }

    /// `count` is how many texts there are.
    fn keep(&mut self, text: u32, hits: &[Hit], count: usize) {
        self.texts.resize(count, 0);
        let start = self.hits.len();
        self.hits.extend_from_slice(hits);
        self.lines.push(start..self.hits.len());
        self.texts[text as usize] = self.lines.len() as u32;
    }
}

/// What a search has shown so far.
struct Shown<'s, 'a> {
    files: &'a Files,
    mode: Mode,
    show: &'s mut dyn FnMut(Found<'a, '_>),
    /// The output is sure to be longer than `written` bytes, and is cut past `enough`.
    written: usize,
    enough: usize,
    /// How many files had a match.
    matched: usize,
    /// The place of the last of them that the output needs, and how many are past it.
    last: usize,
    past: usize,
}

impl<'a> Shown<'_, 'a> {
    fn add(&mut self, at: usize, source: Source<'a>, hits: &[Hit]) {
        let entry = &self.files[at];
        self.matched += 1;
        if self.written > self.enough {
            self.past += 1;
            return (self.show)(Found::More(entry));
        }
        let found = Match {
            entry,
            source,
            hits,
        };
        self.last = at;
        self.written += found.least_bytes(self.mode);
        (self.show)(Found::Match(found));
    }
}

/// Goes through the files of a part of a list that have a match, in order, and hands each one to
/// `show`. Once the output in `mode` is sure to be longer than `enough` bytes, the files left are only
/// asked whether they match: each one, or in a folder with too much text to read, those up to the step
/// that finds enough. Returns false when more can match than those.
pub fn search_each<'a>(
    root: &Path,
    part: Part<'a>,
    pattern: &str,
    mode: Mode,
    enough: usize,
    show: &mut dyn FnMut(Found<'a, '_>),
) -> Result<bool, String> {
    // A few files are asked in less time than the lists.
    let postings = (part.within.len() > FEW_FILES)
        .then(texts::postings)
        .flatten();
    let matcher = Matcher::new(pattern, postings.as_deref())?;
    let lists = postings.map(|postings| Lists {
        row: part.files.listed(&postings),
        allowed: postings.allowed(&matcher.need),
        postings,
    });
    let search = Search {
        base: base_of(root),
        matcher,
        allowed: lists.as_ref().and_then(|lists| lists.allowed.as_ref()),
    };
    #[cfg(feature = "cli")]
    let known = match (lists.as_ref())
        .map(|lists| card::search(&search, &part, pattern, lists, mode, enough))
    {
        Some(card::Way::Done(found)) => {
            for (entry, Matched { source, hits }) in found.files {
                let hits = &hits;
                show(Found::Match(Match {
                    entry,
                    source,
                    hits,
                }));
            }
            found
                .more
                .into_iter()
                .for_each(|entry| show(Found::More(entry)));
            return Ok(found.whole);
        }
        Some(card::Way::Known(places)) => Some(places),
        Some(card::Way::Cpu) | None => None,
    };
    #[cfg(not(feature = "cli"))]
    let known: Option<Vec<usize>> = None;
    read(&search, part, lists.as_ref(), known, mode, enough, show)
}

/// Searches the texts of a part of a list. `known` has the places of the files with a match, all of
/// them, where the card told them: then only those that the output shows are read.
fn read<'a>(
    search: &Search,
    part: Part<'a>,
    lists: Option<&Lists>,
    known: Option<Vec<usize>>,
    mode: Mode,
    enough: usize,
    show: &mut dyn FnMut(Found<'a, '_>),
) -> Result<bool, String> {
    let matcher = &search.matcher;
    let own_filter = |at: usize| {
        let doc = part.files[at].doc.get();
        doc.is_none_or(|doc| doc.may_match(&matcher.need))
    };
    let all_match = known.is_some();
    let can_match = match (known, &lists) {
        (Some(places), _) => {
            let mut words = vec![0u64; part.files.len().div_ceil(64)];
            (places.iter()).for_each(|at| words[at / 64] |= 1 << (at % 64));
            Can::Known(words)
        }
        (None, None) => Can::Asked(Box::new(own_filter)),
        (None, Some(lists)) => lists.can_match(own_filter),
    };
    let places = Places::new(part.within.clone(), can_match);
    let wanted = |at: &usize| {
        let name = |at: usize| part.files.names().get(at);
        part.wanted.is_none_or(|wanted| wanted(name(*at)))
    };
    let mut left = places.filter(wanted).map(|at| {
        let entry = &part.files[at];
        let (text, blocks, bytes) = match lists.as_ref().and_then(|lists| lists.of(at)) {
            Some(listed) => listed,
            // To read one from the disk takes as long as to search a lot of text: after an edit it is
            // one file, for the calling thread, and in a folder not read yet work for all threads.
            None => {
                let unread = entry.doc.get().is_none();
                let reading = usize::from(unread) * matcher.alone_bytes() / 4;
                (None, None, reading + entry.stamp.size.max(0.0) as usize)
            }
        };
        Candidate {
            at,
            item: Item {
                of: Of::Entry(entry),
                blocks,
            },
            text,
            bytes,
        }
    });
    let mut near: VecDeque<Candidate> = VecDeque::with_capacity(NEAR);
    let mut told = Told::default();
    let count = lists.as_ref().map_or(0, |lists| lists.postings.texts());
    let mut hits = Vec::new();
    let mut shown = Shown {
        files: part.files,
        mode,
        show,
        written: 0,
        enough,
        matched: 0,
        last: 0,
        past: 0,
    };
    let mut asked = 0u32;
    // The files that the output does not need, once it is cut.
    let mut unasked = Vec::new();
    // What the calling thread still reads alone, and what all of them read next.
    let mut alone = matcher.alone_bytes();
    let mut step = match enough {
        usize::MAX => usize::MAX,
        _ => 4 * alone,
    };
    let fast = matcher.fast.get().and_then(Option::as_ref);
    while shown.written <= enough {
        if near.is_empty() {
            near.extend(left.by_ref().take(NEAR));
            if alone > 0 {
                bring_near(near.iter().map(|file| &file.item), search.allowed);
            }
        }
        let Some(file) = near.pop_front() else {
            break;
        };
        let goal = Goal {
            first_only: mode == Mode::Files,
            room: match mode {
                Mode::Lines => enough - shown.written,
                Mode::Count | Mode::Files => usize::MAX,
            },
        };
        if file.bytes <= alone {
            // One file at a time, so that the end of the search is seen at once.
            alone -= file.bytes;
            asked += 1;
            let (source, lines) = match file.text.and_then(|text| told.get(text)) {
                // The lines of a text that another file has too.
                Some(known) => (held(file.item.doc()).map(Source::Held), known),
                None => {
                    let source = search.examine(&file.item, fast, goal, &mut hits)?;
                    if let Some(text) = file.text {
                        told.keep(text, &hits, count);
                    }
                    (source, &hits[..])
                }
            };
            if let Some(source) = source.filter(|_| !lines.is_empty()) {
                shown.add(file.at, source, lines);
            }
            continue;
        }
        alone = 0;
        // The files that still need a match, and the share of the files so far that had one, tell
        // how many to ask: a step that reads far past the end of the answer costs more than one more.
        let most = match shown.matched {
            0 => usize::MAX,
            matched => {
                let missing = matched as f64 * (enough - shown.written) as f64;
                let missing = missing / shown.written.max(1) as f64;
                let most = missing * f64::from(asked) / matched as f64 * 1.25;
                (most as usize).saturating_add(16)
            }
        };
        let mut read = file.bytes;
        let mut now = vec![file];
        while read < step && now.len() < most {
            let Some(file) = near.pop_front().or_else(|| left.next()) else {
                break;
            };
            read = read.saturating_add(file.bytes);
            now.push(file);
        }
        step = step.saturating_mul(4);
        asked += now.len() as u32;
        // Each text once: a file whose text another one of the step has waits for that one.
        let mut texts = HashSet::<u32, FxBuild>::default();
        let waits = |file: &Candidate| {
            file.text
                .is_some_and(|text| told.get(text).is_some() || !texts.insert(text))
        };
        let waits: Vec<bool> = now.iter().map(waits).collect();
        let items = now.iter().zip(&waits).filter(|(_, waits)| !**waits);
        let items: Vec<&Item> = items.map(|(file, _)| &file.item).collect();
        let (results, failed) = search.ask_each(&items, false, |item, fast, hits| {
            search.matched(item, fast, goal, hits)
        });
        let (mut results, mut done) = (results.into_iter(), 0);
        for (file, waits) in now.iter().zip(waits) {
            if waits {
                let known = file.text.and_then(|text| told.get(text)).unwrap_or(&[]);
                // A file is only gone to when it has something to show: most do not.
                if let Some(kept) = held(file.item.doc()).filter(|_| !known.is_empty()) {
                    shown.add(file.at, Source::Held(kept), known);
                }
            } else {
                // None for the one that failed.
                let Some(result) = results.next() else { break };
                if let Some(text) = file.text {
                    let hits = result.as_ref().map_or(&[][..], |result| &result.hits);
                    told.keep(text, hits, count);
                }
                if let Some(Matched { source, hits }) = result {
                    shown.add(file.at, source, &hits);
                }
            }
            done += 1;
        }
        if let Some(error) = failed {
            if shown.written <= enough {
                return Err(error);
            }
            // Past the output, a file whose first match is found before it fails does not fail.
            unasked = now.split_off(done);
        }
    }
    if shown.written <= enough {
        return Ok(true);
    }

    // The output is cut: of the files left, only which of them match.
    unasked.extend(near.drain(..).chain(left));
    if all_match {
        for file in &unasked {
            (shown.show)(Found::More(&part.files[file.at]));
        }
        return Ok(true);
    }
    let mut left = unasked.as_slice();
    // What the lists know is held, or binary.
    let is_too_much = |files: &[Candidate]| {
        let unlisted = files.iter().filter(|file| {
            let known = lists.as_ref().map(|lists| lists.row.texts[file.at]);
            known.is_none_or(|known| known == index::UNLISTED)
        });
        reads_too_much(unlisted.map(|file| &part.files[file.at]))
    };
    let (mut filled, mut starts) = (usize::MAX, Vec::new());
    if is_too_much(left) {
        // The rest of the step that filled the output is asked in any case, and is no reason to end.
        let can_match = match &lists {
            Some(lists) => lists.can_match(own_filter),
            None => Can::Asked(Box::new(own_filter)),
        };
        let places = Places::new(part.within.clone(), can_match).filter(wanted);
        let ends = step_starts(part.files, places);
        filled = (ends.into_iter().find(|end| *end > shown.last)).unwrap_or(usize::MAX);
        if is_too_much(&left[left.partition_point(|file| file.at < filled)..]) {
            // The steps are those of the files' own filters: lists of the same texts let fewer through.
            let places = part.within.filter(|at| own_filter(*at) && wanted(at));
            starts = step_starts(part.files, places);
            starts.retain(|start| *start > shown.last);
        }
    }
    let (mut more, mut failed, mut before) = (0, None, None);
    let ends = [filled].into_iter().chain(starts).chain([usize::MAX]);
    for (step, end) in ends.enumerate() {
        let (now, after) = left.split_at(left.partition_point(|file| file.at < end));
        let (found, failure) = search.matching(now, count);
        more += found.len();
        for at in found {
            (shown.show)(Found::More(&part.files[at]));
        }
        failed = failure;
        left = after;
        // Those of the step that filled the output do not count to end the search.
        let enough = before.is_some_and(|before| more - before >= MORE_FILES);
        if enough || failed.is_some() || left.is_empty() {
            break;
        }
        if step > 0 {
            before.get_or_insert(more);
        }
    }
    match failed {
        // A search that found this many past its output tells of them, and not of the failure.
        Some(error) if shown.past + more < MORE_FILES => Err(error),
        failed => Ok(failed.is_none() && left.is_empty()),
    }
}

/// Reads an entry and keeps what a search needs of it, then hands its text to `read`; None when
/// the file is gone or binary.
pub fn with_text<T>(
    root: &Path,
    entry: &Entry,
    read: impl FnOnce(&[u8]) -> T,
) -> Result<Option<T>, String> {
    match entry.doc.get() {
        Some(Doc::Binary) => return Ok(None),
        Some(Doc::Held(kept)) => return Ok(Some(read(&kept.bytes))),
        Some(Doc::OnDisk(_)) | None => {}
    }
    let item = Item {
        of: Of::Entry(entry),
        blocks: None,
    };
    let (doc, text) = load(&base_of(root), &item)?;
    let found = match (&text, &doc) {
        (Some(text), _) => Some(read(text.bytes())),
        (None, Some(doc)) => doc.text().map(read),
        (None, None) => None,
    };
    if let Some(doc) = doc {
        let _ = entry.doc.set(doc);
    }
    Ok(found)
}

/// A file's text, or a binary file. The first `BINARY_PROBE` bytes decide, so an image or a
/// video is read no further: reading them whole was most of a search's time. A big file is
/// mapped, so a log of gigabytes costs no memory of its own.
fn read_text(place: &Path) -> std::io::Result<OnDisk> {
    let mut file = File::open(place)?;
    let size = file.metadata().map_or(0, |meta| meta.len());
    if size >= MAP_BYTES {
        // SAFETY: the map is only read, and dropped when this search ends. A program that
        // truncates the file meanwhile can make a read of the map fail; Windows refuses that
        // truncation while the map is open.
        let map = unsafe { memmap2::Mmap::map(&file)? };
        let size = map.len() as u64;
        return Ok(match encoding_of(&map[..map.len().min(BINARY_PROBE)]) {
            Encoding::Binary => OnDisk::Binary,
            Encoding::Plain => OnDisk::Text(Text::Mapped(map, 0), size),
            Encoding::Utf8Mark => OnDisk::Text(Text::Mapped(map, 3), size),
            utf16 => OnDisk::Text(Text::Read(decode(map.to_vec(), utf16)), size),
        });
    }
    let mut bytes = Vec::with_capacity((size as usize).min(BINARY_PROBE));
    (&mut file)
        .take(BINARY_PROBE as u64)
        .read_to_end(&mut bytes)?;
    let encoding = encoding_of(&bytes);
    if encoding == Encoding::Binary {
        return Ok(OnDisk::Binary);
    }
    bytes.reserve((size as usize).saturating_sub(bytes.len()));
    file.read_to_end(&mut bytes)?;
    let read = bytes.len() as u64;
    Ok(OnDisk::Text(Text::Read(decode(bytes, encoding)), read))
}

/// How a search finds the lines that match.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Scan {
    /// Each line alone: for a pattern that can tell where its subject ends (`\z`, a
    /// lookbehind, a negative lookahead, `(?s)`, `\K`, a possessive or atomic group), where a match of
    /// the whole text could miss a line that matches alone.
    Lines,
    /// The whole text, which jumps from one candidate line to the next. `verify` checks each
    /// candidate alone: a positive lookahead can look past the end of its line.
    Whole { verify: bool },
}

impl Scan {
    fn of(pattern: &str) -> Scan {
        // `\K` starts a match in a line where the pattern did not. `\R` and `\X` read `\r\n` as one
        // piece. `(*nla:` and the like are look-arounds by name, `(?(` can ask one.
        const BOUND: [&str; 16] = [
            "(?!", "(?<", "(?>", "\\A", "\\z", "\\Z", "\\G", "*+", "++", "?+", "}+", "\\K", "\\R",
            "\\X", "(*", "(?(",
        ];
        // `(?s)`: a dot goes on into the next line. `(?-m)` and `(?^)`: an anchor holds only at an
        // end of the subject.
        let own_ends = pattern.match_indices("(?").any(|(at, _)| {
            let flags = pattern[at + 2..]
                .split(|c: char| !c.is_ascii_alphabetic() && c != '-' && c != '^')
                .next()
                .unwrap_or_default();
            let (_, off) = flags.split_once('-').unwrap_or_default();
            flags.contains('s') || flags.starts_with('^') || off.contains('m')
        });
        // A lookahead gives nothing back: what a group in it read past the end of its line stays read.
        let ahead = pattern.contains("(?=");
        let refers = |pair: &[u8]| pair[0] == b'\\' && matches!(pair[1], b'1'..=b'9' | b'g' | b'k');
        let keeps =
            ahead && (pattern.contains("(?P=") || pattern.as_bytes().windows(2).any(refers));
        if own_ends || keeps || BOUND.iter().any(|bound| pattern.contains(bound)) {
            Scan::Lines
        } else {
            Scan::Whole { verify: ahead }
        }
    }
}

/// Whether each character class of the pattern means the same to PCRE2 and to Rust's `regex`:
/// Rust reads a `[` inside a class as a nested class and `&&`, `--` and `~~` as set operations,
/// where PCRE2 reads them as members.
pub(crate) fn classes_read_alike(pattern: &[u8]) -> bool {
    // With the x flag Rust leaves out the spaces and the comments inside a class too, and takes
    // `a+ +` for two repeats.
    if grams::flagged(pattern, b'x') {
        return false;
    }
    let mut at = 0;
    let mut in_class = false;
    while at < pattern.len() {
        let byte = pattern[at];
        if byte == b'\\' {
            at += 2;
            continue;
        }
        if in_class {
            if pattern[at..].starts_with(b"[:") {
                // A POSIX class such as `[:alpha:]` reads alike. Not `[:<:]`, the start of a word
                // to PCRE2.
                let name = pattern[at + 2..]
                    .iter()
                    .take_while(|byte| byte.is_ascii_alphabetic() || **byte == b'^')
                    .count();
                if name == 0 || !pattern[at + 2 + name..].starts_with(b":]") {
                    return false;
                }
                at += name + 4;
                continue;
            }
            match byte {
                b']' => in_class = false,
                b'[' => return false,
                b'&' | b'-' | b'~' if pattern.get(at + 1) == Some(&byte) => return false,
                _ => {}
            }
            at += 1;
        } else {
            at += 1;
            if byte == b'[' {
                in_class = true;
                at += usize::from(pattern.get(at) == Some(&b'^'));
                // A `]` first in a class is one of its members.
                at += usize::from(pattern.get(at) == Some(&b']'));
            }
        }
    }
    true
}

/// Whether PCRE2 and Rust's `regex` read the pattern alike.
fn read_alike(pattern: &str) -> bool {
    const DIFFERENT: [&str; 4] = ["\\<", "\\>", "\\b{", "\\v"];
    pattern.is_ascii()
        && !DIFFERENT.iter().any(|escape| pattern.contains(escape))
        && classes_read_alike(pattern.as_bytes())
        && grams::is_read(pattern)
}

/// The pattern compiled for Rust's `regex`, whose literal and SIMD search finds candidate
/// lines many times faster than PCRE2: only where both read the pattern alike (ASCII, no
/// syntax that means something else to each), so it finds every line PCRE2 would. PCRE2 still
/// decides each line.
fn fast_regex(pattern: &str) -> Option<regex::bytes::Regex> {
    if !read_alike(pattern) {
        return None;
    }
    regex::bytes::RegexBuilder::new(pattern)
        .unicode(false)
        .multi_line(true)
        .build()
        .ok()
}

/// What finds the candidate lines of a pattern that only PCRE2 reads: the text that stands in
/// each line it matches.
#[cfg(feature = "cli")]
fn text_regex(pattern: &str) -> Option<regex::bytes::Regex> {
    let (text, any_case) = grams::sure_text(pattern)?;
    regex::bytes::RegexBuilder::new(&regex::escape(std::str::from_utf8(&text).ok()?))
        .unicode(false)
        .case_insensitive(any_case)
        .build()
        .ok()
}

/// Rust's regex makes any pattern up to this long that it reads and that counts no repeat.
const SURELY_SMALL: usize = 4096;

/// A line up to this long is told apart by PCRE2 at once where the pattern is quick to (`Read`).
const QUICK_LINE: usize = 512;

/// How long one search lets PCRE2 deny lines at once, in microseconds: some patterns take it far
/// longer than Rust's regex, and what is in the lines tells which. Most lines are denied in less than
/// `SLOW_DENIAL`, where Rust's regex takes longer, and do not count.
const DENIAL_LIMIT: usize = 1000;
const SLOW_DENIAL: usize = 4;

/// A search made ready: what finds the lines that can match, and what decides each one.
struct Matcher {
    pattern: String,
    /// PCRE2's reading, which has the last word; None for a pattern that is nothing but texts.
    regex: Option<Regex>,
    /// Texts of which each line that matches holds one: they find the candidates. None where the
    /// pattern names no text.
    texts: Vec<Sought>,
    /// Rust's reading, made at its first use, where it reads the pattern as PCRE2 does. It finds the
    /// candidates where there is no text to look for.
    fast: OnceLock<Option<regex::bytes::Regex>>,
    alike: bool,
    /// The pattern is one text and nothing more: PCRE2 is not asked, and the CPU finds it fastest.
    plain: bool,
    /// What the card's look at a few pieces counts with (`fast()`), apart from what a search uses.
    #[cfg(feature = "cli")]
    counts: OnceLock<Option<regex::bytes::Regex>>,
    /// Whether PCRE2 is quick to tell that a line does not match.
    quick: bool,
    /// The time it took to do so where it was not, as `DENIAL_LIMIT` counts it.
    denying: AtomicUsize,
    scan: Scan,
    /// What a file must hold to have a match.
    need: Need,
}

impl Matcher {
    /// `postings` tell which text of the pattern is the rarest.
    fn new(pattern: &str, postings: Option<&Postings>) -> Result<Matcher, String> {
        let sought = |texts: Vec<grams::Sure>| {
            let one = |(text, any_case): grams::Sure| Sought::new(&text, any_case, [false; 2]);
            texts.into_iter().map(one).collect::<Vec<_>>()
        };
        if let Some(plain) = grams::Texts::of(pattern) {
            let need = plain.need();
            let texts = plain.texts.iter();
            return Ok(Matcher {
                pattern: pattern.to_string(),
                regex: None,
                texts: texts
                    .map(|(text, bounds)| Sought::new(text, plain.any_case, *bounds))
                    .collect(),
                fast: OnceLock::new(),
                alike: false,
                plain: matches!(&plain.texts[..], [(_, [false, false])]),
                #[cfg(feature = "cli")]
                counts: OnceLock::new(),
                quick: true,
                denying: AtomicUsize::new(0),
                scan: Scan::Whole { verify: false },
                need,
            });
        }
        let regex = compile(pattern)?;
        let scan = Scan::of(pattern);
        let weigh = |text: &[u8]| match postings {
            Some(postings) => postings.count(&grams::slots_of(text)),
            None => 1000 / text.len(),
        };
        let read = (matches!(scan, Scan::Whole { .. }) && read_alike(pattern))
            .then(|| grams::Read::of(pattern, &weigh))
            .flatten();
        let fast = OnceLock::new();
        // What Rust refuses for its size it still reads: no file is searched that cannot match.
        let mut need = None;
        if let Some(read) = read {
            // Rust can refuse a pattern that it reads, for its size: one with a counted repeat, or a very
            // long one. Then PCRE2 alone tells of each line, and on which ones it gives up.
            let small = pattern.len() <= SURELY_SMALL && !pattern.contains('{');
            if small && !read.texts.is_empty() && !read.plain
                || fast.get_or_init(|| fast_regex(pattern)).is_some()
            {
                return Ok(Matcher {
                    pattern: pattern.to_string(),
                    regex: Some(regex),
                    texts: sought(read.texts),
                    fast,
                    alike: true,
                    plain: read.plain,
                    #[cfg(feature = "cli")]
                    counts: OnceLock::new(),
                    quick: read.quick,
                    denying: AtomicUsize::new(0),
                    scan,
                    need: read.need,
                });
            }
            need = Some(read.need);
        }
        Ok(Matcher {
            pattern: pattern.to_string(),
            regex: Some(regex),
            texts: sought(grams::sure_text(pattern).into_iter().collect()),
            fast,
            alike: false,
            plain: false,
            #[cfg(feature = "cli")]
            counts: OnceLock::new(),
            quick: true,
            denying: AtomicUsize::new(0),
            scan,
            need: need.unwrap_or_else(|| Need::of_pcre(pattern)),
        })
    }

    /// Less than this is searched by the calling thread alone: waking the others takes longer, and on
    /// a busy machine the answer waits for the last of them to get its turn.
    fn alone_bytes(&self) -> usize {
        match self.texts.is_empty() {
            true => 256 * 1024,
            false => 4 * 1024 * 1024,
        }
    }

    /// Whether Rust's regex, where it reads the pattern, finds a match in a line.
    fn may_match(&self, line: &[u8]) -> bool {
        let fast = self.fast.get_or_init(|| fast_regex(&self.pattern));
        fast.as_ref().is_none_or(|fast| fast.is_match(line))
    }

    /// Whether a line that holds one of the texts matches.
    fn decide(&self, line: &[u8]) -> Result<bool, pcre2::Error> {
        let Some(regex) = &self.regex else {
            return Ok(true);
        };
        if !self.alike {
            return regex.is_match(line);
        }
        if self.plain {
            return Ok(self.may_match(line));
        }
        // PCRE2 can take very long to tell that a line does not match, and give up; Rust's regex
        // cannot, but to make it takes longer than all the rest of most searches.
        let at_once = self.quick
            && line.len() <= QUICK_LINE
            && self.denying.load(Ordering::Relaxed) < DENIAL_LIMIT;
        if !at_once {
            return Ok(self.may_match(line) && regex.is_match(line)?);
        }
        let started = Instant::now();
        let decided = regex.is_match(line);
        if !matches!(decided, Ok(true)) {
            let took = started.elapsed().as_micros() as usize;
            if took >= SLOW_DENIAL {
                self.denying.fetch_add(took, Ordering::Relaxed);
            }
        }
        match decided {
            Err(_) if !self.may_match(line) => Ok(false),
            decided => decided,
        }
    }

    /// `lines` where a text finds the candidates: `find` gives the next place of one.
    fn lines_with(
        &self,
        mut find: impl FnMut(usize) -> Option<usize>,
        bytes: &[u8],
        within: Range<usize>,
        goal: Goal,
        hits: &mut Vec<Hit>,
    ) -> Result<bool, pcre2::Error> {
        // Only a pattern that PCRE2 is not asked about can leave lines unread: it has no error.
        let mut room = match self.regex {
            None => goal.room,
            Some(_) => usize::MAX,
        };
        let (mut at, end) = (within.start, within.end);
        while at < end {
            let Some(place) = find(at) else {
                break;
            };
            let before = memchr::memrchr(b'\n', &bytes[at..place]);
            let start = before.map_or(at, |index| at + index + 1);
            let after = memchr::memchr(b'\n', &bytes[place..end]);
            let line_end = after.map_or(end, |index| place + index);
            if self.decide(&bytes[start..line_end])? {
                let hit = Hit {
                    start,
                    end: line_end,
                };
                hits.push(hit);
                if goal.first_only || hit.least_bytes() > room {
                    return Ok(false);
                }
                room -= hit.least_bytes();
            }
            at = line_end + 1;
        }
        Ok(true)
    }

    /// Adds the lines in a part of a text (whole lines) that match alone, as far as `goal` asks;
    /// false once it is reached. `fast` is this thread's own copy of Rust's regex.
    fn lines(
        &self,
        fast: Option<&regex::bytes::Regex>,
        bytes: &[u8],
        within: Range<usize>,
        goal: Goal,
        hits: &mut Vec<Hit>,
    ) -> Result<bool, pcre2::Error> {
        // `at` is always the start of a line.
        let (mut at, end) = (within.start, within.end);
        let end_of = |start: usize| {
            memchr::memchr(b'\n', &bytes[start..end]).map_or(end, |index| start + index)
        };
        let start_of = |at: usize, place: usize| {
            memchr::memrchr(b'\n', &bytes[at..place]).map_or(at, |index| at + index + 1)
        };
        if let [text] = &self.texts[..] {
            return self.lines_with(|at| text.find(bytes, at, end), bytes, within, goal, hits);
        }
        if !self.texts.is_empty() {
            let mut next = Next::new(&self.texts);
            return self.lines_with(|at| next.find(bytes, at, end), bytes, within, goal, hits);
        }
        // Nothing but texts has no PCRE2, and its texts are looked for above.
        let Some(regex) = &self.regex else {
            return Ok(true);
        };
        if self.scan == Scan::Lines && fast.is_none() {
            while at < end {
                let line_end = end_of(at);
                if regex.is_match(&bytes[at..line_end])? {
                    hits.push(Hit {
                        start: at,
                        end: line_end,
                    });
                    if goal.first_only {
                        return Ok(false);
                    }
                }
                at = line_end + 1;
            }
            return Ok(true);
        }
        // What stands past the part is not read.
        let part = &bytes[..end];
        while at < end {
            let found = match fast {
                Some(fast) => fast
                    .find_at(part, at)
                    .map(|found| (found.start(), found.end())),
                None => regex
                    .find_at(part, at)?
                    .map(|found| (found.start(), found.end())),
            };
            let Some((place, found_end)) = found else {
                break;
            };
            let start = start_of(at, place);
            if start >= end {
                break;
            }
            let line_end = end_of(start);
            let alone = fast.is_none()
                && self.scan == Scan::Whole { verify: false }
                && found_end <= line_end;
            if alone || self.plain && fast.is_some() || regex.is_match(&bytes[start..line_end])? {
                hits.push(Hit {
                    start,
                    end: line_end,
                });
                if goal.first_only {
                    return Ok(false);
                }
            }
            at = line_end + 1;
        }
        Ok(true)
    }

    /// Whether Rust's regex reads the pattern as PCRE2 does.
    #[cfg(feature = "cli")]
    fn rust_reads(&self) -> bool {
        self.alike || self.regex.is_none()
    }

    /// One regex for the lines that can match, where only their number counts. It is built at its
    /// first use, which takes longer than all else before a search.
    #[cfg(feature = "cli")]
    fn fast(&self) -> Option<&regex::bytes::Regex> {
        let build = || {
            let own = self.rust_reads().then(|| fast_regex(&self.pattern));
            own.flatten().or_else(|| text_regex(&self.pattern))
        };
        self.counts.get_or_init(build).as_ref()
    }
}

/// Counts the lines of a text from the last place whose line is known: the start of a block, or the
/// line asked for last.
struct Numbers<'a> {
    bytes: &'a [u8],
    marks: &'a [Mark],
    last: (usize, usize),
}

impl Numbers<'_> {
    /// The index of the line that starts at `at`, which never goes back.
    fn of(&mut self, at: usize) -> usize {
        while let [mark, rest @ ..] = self.marks {
            if mark.at as usize > at {
                break;
            }
            self.last = self.last.max((mark.at as usize, mark.line as usize));
            self.marks = rest;
        }
        let (from, line) = self.last;
        let line = line + memchr::memchr_iter(b'\n', &self.bytes[from..at]).count();
        self.last = (at, line);
        line
    }
}

/// What to write of a line where `length` bytes are written already: a line of megabytes is not copied
/// whole to be cut. Four bytes past the limit end every character that starts before it.
fn shown(bytes: &[u8], line: Range<usize>, length: usize, limit: usize) -> &[u8] {
    let room = limit.saturating_sub(length).saturating_add(4);
    &bytes[line.start..line.end.min(line.start.saturating_add(room))]
}

/// Each match with `context` lines around it, a line end before each; `--` where shown lines skip
/// some. Nothing more once `out` is longer than `limit`.
fn write_lines(out: &mut Vec<u8>, source: &Source, hits: &[Hit], context: usize, limit: usize) {
    let bytes = source.bytes();
    let mut numbers = Numbers {
        bytes,
        marks: source.marks(),
        last: (0, 0),
    };
    if context == 0 {
        for hit in hits {
            if out.len() > limit {
                return;
            }
            write_number(out, b'\n', numbers.of(hit.start) + 1, b":");
            write_text(out, shown(bytes, hit.start..hit.end, out.len(), limit));
        }
        return;
    }
    // The line after the last one shown, and where it starts.
    let mut next: Option<(usize, usize)> = None;
    let mut ahead = 0;
    for hit in hits {
        if out.len() > limit {
            return;
        }
        let hit_line = numbers.of(hit.start);
        let first = hit_line.saturating_sub(context);
        let (mut line, mut at) = match next {
            Some(next) if next.0 >= first => next,
            _ => {
                let mut at = hit.start;
                for _ in first..hit_line {
                    at = memchr::memrchr(b'\n', &bytes[..at - 1]).map_or(0, |index| index + 1);
                }
                if next.is_some() && context > 0 {
                    out.extend_from_slice(b"\n--");
                }
                (first, at)
            }
        };
        while line <= hit_line + context && at < bytes.len() {
            while hits.get(ahead).is_some_and(|hit| hit.start < at) {
                ahead += 1;
            }
            let matched = hits.get(ahead).filter(|hit| hit.start == at);
            let end = matched.map_or_else(
                || memchr::memchr(b'\n', &bytes[at..]).map_or(bytes.len(), |index| at + index),
                |hit| hit.end,
            );
            let mark = if matched.is_some() { b":" } else { b"-" };
            write_number(out, b'\n', line + 1, mark);
            write_text(out, shown(bytes, at..end, out.len(), limit));
            at = end + 1;
            line += 1;
        }
        next = Some((line, at));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::Index;
    use crate::walk::Rules;
    use std::fs;
    use std::path::PathBuf;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str, files: &[(&str, &[u8])]) -> Folder {
            let root =
                std::env::temp_dir().join(format!("tessel-native-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            for (file, bytes) in files {
                let place = root.join(file);
                fs::create_dir_all(place.parent().expect("a file has a folder")).expect("folder");
                fs::write(place, bytes).expect("file");
            }
            Folder(root)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn names(files: &[&str]) -> Vec<String> {
        files.iter().map(|file| file.to_string()).collect()
    }

    fn texts(blocks: Vec<Block>) -> Vec<String> {
        blocks.into_iter().map(|block| block.text).collect()
    }

    #[test]
    fn a_pattern_that_sees_past_a_line_finds_what_it_finds_in_each_line_alone() {
        let text = b"a\r\nb\r\na\nb\naa\n b\nx\n";
        for pattern in [
            r"\s\Kb",
            r"a\R$",
            r"a\X$",
            r"a(*nla:\s)",
            r"(*plb:\s)b",
            r"a(*COMMIT)a|b",
            r"(*atomic:a\s*)$",
            r"(?(?=a\s)x|a)",
            r"(?=(a\s*))\1$",
            r"(?=(a\s*))\g1$",
        ] {
            let matcher = Matcher::new(pattern, None).expect("pattern");
            let (goal, mut found) = (
                Goal {
                    first_only: false,
                    room: usize::MAX,
                },
                Vec::new(),
            );
            let asked = matcher.lines(None, text, 0..text.len(), goal, &mut found);
            asked.expect("lines");
            let line_of = |hit: &Hit| memchr::memchr_iter(b'\n', &text[..hit.start]).count();
            let found: Vec<usize> = found.iter().map(line_of).collect();
            let alone = compile(pattern).expect("pattern");
            let lines = text
                .strip_suffix(b"\n")
                .expect("an end")
                .split(|byte| *byte == b'\n');
            let want: Vec<usize> = (lines.enumerate())
                .filter(|(_, line)| alone.is_match(line).expect("a line"))
                .map(|(number, _)| number)
                .collect();
            assert_eq!(found, want, "{pattern}");
        }
    }
    #[test]
    fn lines_show_matches_context_and_gaps_like_git() {
        let folder = Folder::new(
            "lines",
            &[(
                "a.txt",
                b"one\r\ntwo hit\r\nthree\r\nfour\r\nfive\r\nsix\r\nseven hit\r\n",
            )],
        );
        let blocks = search_files(&folder.0, &names(&["a.txt"]), None, "hit", Mode::Lines, 1)
            .expect("search");
        assert_eq!(
            texts(blocks),
            vec!["a.txt\n1-one\r\n2:two hit\r\n3-three\r\n--\n6-six\r\n7:seven hit\r"]
        );
    }

    #[test]
    fn an_output_stops_past_its_limit_with_the_bytes_the_whole_one_starts_with() {
        // Characters of one to four bytes and one that is no text, so a cut falls inside each.
        let line = "a\u{e9}\u{20ac}\u{1f600}".repeat(30);
        let text = [line.as_bytes(), b"\xF0\x9F\n", line.as_bytes(), b"\n"].concat();
        let matcher = Matcher::new("a", None).expect("pattern");
        let found = Matched {
            hits: lines_of(&matcher, &text, false),
            source: Source::Once(Text::Read(text)),
        };
        let written = |limit: usize| {
            let mut out = Vec::new();
            write_file(
                &mut out,
                "a.txt",
                &found.source,
                &found.hits,
                Mode::Lines,
                1,
                limit,
            );
            String::from_utf8(out).expect("text")
        };
        let whole = found.text("a.txt", Mode::Lines, 1);
        assert!(whole.contains('\u{fffd}'));
        for limit in 0..whole.len() + 8 {
            let out = written(limit);
            if whole.len() <= limit {
                assert_eq!(out, whole);
                continue;
            }
            assert!(out.len() > limit && out.len() < limit + 32, "limit {limit}");
            let mut cut = limit;
            while !whole.is_char_boundary(cut) {
                cut -= 1;
            }
            assert!(out.is_char_boundary(cut), "limit {limit}");
            assert_eq!(out[..cut], whole[..cut], "limit {limit}");
        }
    }

    #[test]
    fn adjacent_context_joins_without_a_separator() {
        let folder = Folder::new("join", &[("a.txt", b"a hit\nb\nc hit\nd\n")]);
        let blocks = search_files(&folder.0, &names(&["a.txt"]), None, "hit", Mode::Lines, 1)
            .expect("search");
        assert_eq!(texts(blocks), vec!["a.txt\n1:a hit\n2-b\n3:c hit\n4-d"]);
    }

    #[test]
    fn counts_files_binaries_and_missing_files() {
        let folder = Folder::new(
            "modes",
            &[
                ("x/a.lua", b"local function a()\nlocal function b()\n"),
                ("bin.dat", b"local function\0"),
            ],
        );
        let files = names(&["x/a.lua", "bin.dat", "gone.lua"]);
        let count = search_files(
            &folder.0,
            &files,
            None,
            r"^local\s+function\s+\w+",
            Mode::Count,
            0,
        )
        .expect("count");
        assert_eq!(texts(count), vec!["x/a.lua:2"]);
        let listed =
            search_files(&folder.0, &files, None, "function", Mode::Files, 0).expect("files");
        assert_eq!(texts(listed), vec!["x/a.lua"]);
    }

    #[test]
    fn only_a_nul_within_the_probe_makes_a_file_binary() {
        let mut late = vec![b'x'; BINARY_PROBE];
        late.extend_from_slice(b"\nhit\0\n");
        let mut early = b"hit\0".to_vec();
        early.extend(vec![b'x'; BINARY_PROBE * 4]);
        let folder = Folder::new("probe", &[("late.dat", &late), ("early.dat", &early)]);
        let files = names(&["late.dat", "early.dat"]);
        let listed = search_files(&folder.0, &files, None, "hit", Mode::Count, 0).expect("count");
        assert_eq!(texts(listed), vec!["late.dat:1"]);
    }

    #[test]
    fn a_stamped_file_is_matched_from_the_cache_until_its_stamp_changes() {
        let folder = Folder::new("cache", &[("a.txt", b"old\n"), ("bin.dat", b"old\0")]);
        let files = names(&["a.txt", "bin.dat"]);
        let first = [
            Stamp {
                size: 4.0,
                mtime: 1.0,
            },
            Stamp {
                size: 4.0,
                mtime: 1.0,
            },
        ];
        let search = |stamps: Option<&[Stamp]>| {
            texts(
                search_files(&folder.0, &files, stamps, "old|new", Mode::Files, 0).expect("search"),
            )
        };
        assert_eq!(search(Some(&first)), vec!["a.txt"]);
        // The same stamps: the kept text answers, even though the files changed under it.
        fs::write(folder.0.join("a.txt"), b"xyz\n").expect("file");
        fs::write(folder.0.join("bin.dat"), b"new\n").expect("file");
        assert_eq!(search(Some(&first)), vec!["a.txt"]);
        // A new stamp, or none, reads the files again.
        assert!(search(None).contains(&"bin.dat".to_string()));
        let second = [
            Stamp {
                size: 4.0,
                mtime: 2.0,
            },
            Stamp {
                size: 4.0,
                mtime: 2.0,
            },
        ];
        assert_eq!(search(Some(&second)), vec!["bin.dat"]);
        // A negative size is a file the walk did not read: never cached.
        let unknown = [
            Stamp {
                size: -1.0,
                mtime: 0.0,
            },
            Stamp {
                size: -1.0,
                mtime: 0.0,
            },
        ];
        fs::write(folder.0.join("a.txt"), b"new\n").expect("file");
        assert_eq!(search(Some(&unknown)), vec!["a.txt", "bin.dat"]);
        assert!(search_files(&folder.0, &files, Some(&first[..1]), "x", Mode::Files, 0).is_err());
    }

    #[test]
    fn line_anchors_hold_on_every_line_and_pcre_lookarounds_work() {
        let folder = Folder::new(
            "anchors",
            &[("a.ts", b"x\nexport const a = 1;\nconst b = 2;\n")],
        );
        let blocks = search_files(
            &folder.0,
            &names(&["a.ts"]),
            None,
            r"^(?!export)const\s+\w+(?= =)",
            Mode::Lines,
            0,
        )
        .expect("search");
        assert_eq!(texts(blocks), vec!["a.ts\n3:const b = 2;"]);
    }

    /// The lines a matcher finds, in the whole text at once and in each of its lines alone.
    fn lines_of(matcher: &Matcher, text: &[u8], first_only: bool) -> Vec<Hit> {
        let goal = Goal {
            first_only,
            room: usize::MAX,
        };
        let fast = matcher.fast.get().and_then(Option::as_ref);
        let mut hits = Vec::new();
        let ended = matcher.lines(fast, text, 0..text.len(), goal, &mut hits);
        assert_eq!(ended.expect("scan"), !first_only || hits.is_empty());
        if !first_only {
            let (mut at, mut by_part) = (0, Vec::new());
            for line in text.split_inclusive(|byte| *byte == b'\n') {
                let within = at..at + line.len();
                at = within.end;
                let ended = matcher.lines(fast, text, within, goal, &mut by_part);
                assert!(ended.expect("scan"));
            }
            assert_eq!(by_part, hits);
        }
        hits
    }

    /// Every way to look for the lines of a pattern finds those that PCRE2 matches alone.
    fn assert_lines(pattern: &str, text: &[u8]) {
        let regex = compile(pattern).expect("pattern");
        let mut expected = Vec::new();
        let mut start = 0;
        for line in text.split_inclusive(|byte| *byte == b'\n') {
            let end = start + line.strip_suffix(b"\n").unwrap_or(line).len();
            if regex.is_match(&text[start..end]).expect("match") {
                expected.push(Hit { start, end });
            }
            start += line.len();
        }
        let as_made = || Matcher::new(pattern, None).expect("pattern");
        let without_texts = || Matcher {
            regex: Some(compile(pattern).expect("pattern")),
            texts: Vec::new(),
            ..as_made()
        };
        let by_rust = without_texts();
        if by_rust.alike {
            by_rust.fast.get_or_init(|| fast_regex(pattern));
        }
        let slow_to_tell = Matcher {
            quick: false,
            ..as_made()
        };
        for matcher in [as_made(), slow_to_tell, without_texts(), by_rust] {
            for first_only in [false, true] {
                let count = if first_only { 1 } else { usize::MAX };
                let label = format!("{pattern:?} on {:?}", String::from_utf8_lossy(text));
                assert_eq!(
                    lines_of(&matcher, text, first_only),
                    expected[..count.min(expected.len())],
                    "{label}"
                );
            }
            if !expected.is_empty() {
                assert!(matcher.need.allows(&Grams::of(text)), "{pattern:?}");
            }
        }
    }

    #[test]
    fn the_whole_text_scan_finds_the_lines_a_line_by_line_scan_finds() {
        let texts: [&[u8]; 6] = [
            b"",
            b"a\n",
            b"no end",
            b"foo bar\nfoo\nbar foo\n\nfoo  \nxfoo\r\nfoo=1\nend foo",
            b"\n\n\nfoo\n\n",
            b"const a = 1;\nexport const b = 2;\n  const c = 3;\nfoo\nbar\n",
        ];
        let patterns = [
            "foo",
            "^foo$",
            r"foo\s*$",
            r"foo\s+bar",
            "^",
            "$",
            "",
            r"\bfoo\b",
            "foo(?=\\s)",
            "foo(?!\\s)",
            r"(?<=x)foo",
            r"\Afoo",
            r"foo\z",
            "(?s)foo.bar",
            "(?-m)^foo",
            "(?-m)foo$",
            "(?m)^foo$",
            r"^\s*const\s+\w+",
            "a|b|c",
            "x?",
            r"\w*+=",
            r"[a-c]o+",
            r"(?i)FOO",
            r"\d+;",
            r"[[:alpha:]]oo",
            r"(?<!x)foo",
            r"(?<!x)(?i)FOO(?!=)",
            r"(?<=const )\w+ = \d",
            r"^(?!export).*const",
            r"(?>const) b|foo(?! )",
            "foo|bar",
            "(?i)Foo|NST",
            r"\bfoo\b|\bend\b",
            r"\b(foo|b|1;)\b",
            r"(foo|bar)\b.*(foo|end)",
            r"foo\s*=|const",
            r"(\w+\s?)+foo",
            r"(foo\s+)+bar",
        ];
        #[cfg(feature = "cli")]
        assert!(Matcher::new(r"(?<!x)foo", None)
            .expect("pattern")
            .fast()
            .is_some());
        for pattern in patterns {
            for text in texts {
                assert_lines(pattern, text);
            }
        }
        assert_eq!(Scan::of("foo"), Scan::Whole { verify: false });
        assert_eq!(Scan::of("foo(?=x)"), Scan::Whole { verify: true });
        assert_eq!(Scan::of("(?i)foo"), Scan::Whole { verify: false });
        assert_eq!(Scan::of("(?is)foo"), Scan::Lines);
    }

    #[test]
    fn rust_regex_finds_candidates_only_where_it_reads_the_pattern_as_pcre2_does() {
        for alike in [
            "foo",
            r"^\s*fn\s+\w+",
            "[]a]",
            "[^]-]x",
            "[[:digit:]]-[a-z]",
            "a--b",
        ] {
            assert!(read_alike(alike) && fast_regex(alike).is_some(), "{alike}");
        }
        for different in [
            "[a&&b]",
            "[a[bc]]",
            "[a--b]",
            r"\<div",
            r"\v",
            "ção",
            r"(?<=x)y",
            r"(a)\1",
            r"\Qa.b\E",
            "(?x)[a b]",
            "[[:<:]]a",
            "[[:a]x[b:]]",
        ] {
            assert!(!read_alike(different), "{different}");
        }
    }

    #[test]
    fn a_marked_utf8_or_utf16_file_is_searched_as_its_text() {
        let utf16 = |text: &str, big: bool| {
            let mut bytes = if big {
                vec![0xFE, 0xFF]
            } else {
                vec![0xFF, 0xFE]
            };
            for unit in text.encode_utf16() {
                bytes.extend(if big {
                    unit.to_be_bytes()
                } else {
                    unit.to_le_bytes()
                });
            }
            bytes
        };
        let le = utf16("name = \"João\"\r\nother\r\n", false);
        let be = utf16("other\nname = 2\n", true);
        let folder = Folder::new(
            "encodings",
            &[
                ("mark.txt", b"\xEF\xBB\xBFname = 1\n"),
                ("le.txt", &le),
                ("be.txt", &be),
                ("utf32.txt", b"\xFF\xFE\0\0n\0\0\0"),
            ],
        );
        let files = names(&["mark.txt", "le.txt", "be.txt", "utf32.txt"]);
        let blocks =
            search_files(&folder.0, &files, None, "^name", Mode::Lines, 0).expect("search");
        assert_eq!(
            texts(blocks),
            vec![
                "mark.txt\n1:name = 1",
                "le.txt\n1:name = \"João\"\r",
                "be.txt\n2:name = 2"
            ]
        );
    }

    /// The files that match, and whether they are all.
    type Told = (Vec<String>, bool);

    /// What a search tells whose output is cut at `enough` bytes.
    fn cut(index: &Index, part: Part, pattern: &str, enough: usize) -> Result<Told, String> {
        let found = index.search(part, pattern, Mode::Lines, enough)?;
        let shown = found.files.iter().map(|(entry, _)| *entry);
        let paths = shown.chain(found.more).map(|entry| entry.path.clone());
        Ok((paths.collect(), found.whole))
    }

    /// What `ask` tells of a folder that nothing read yet, then of one that is read, then with
    /// posting lists of its texts.
    fn cold_and_warm<T>(folder: &Folder, ask: impl Fn(&Index, &Files) -> T) -> [T; 3] {
        let index = Index::open(&folder.0, Rules::Any);
        let ask = || ask(&index, &index.snapshot().expect("files"));
        let cold = ask();
        index.warm().expect("warm");
        let warm = ask();
        crate::texts::build();
        [cold, warm, ask()]
    }

    #[test]
    fn a_cut_search_tells_each_file_past_its_output_whatever_was_read_and_whatever_shares_a_text() {
        // Three texts in all, each of them in files that the glob takes and in others.
        let text = |n: usize| {
            let word = ["needle", "needle here", "other"][n % 3];
            format!("{word}\n").repeat(200)
        };
        let named: Vec<(String, String)> = (0..900)
            .map(|n| (format!("{n:04}.{}", ["rs", "py"][n % 2]), text(n)))
            .collect();
        let files: Vec<(&str, &[u8])> = (named.iter())
            .map(|(file, text)| (file.as_str(), text.as_bytes()))
            .collect();
        let folder = Folder::new("cut-shared", &files);
        let expected: Vec<String> = (named.iter().enumerate())
            .filter(|(n, (file, _))| n % 3 < 2 && file.ends_with(".py"))
            .map(|(_, (file, _))| file.clone())
            .collect();
        let wanted = |name: &str| name.ends_with(".py");
        for enough in [0, 5_000, 200_000, usize::MAX] {
            let told = cold_and_warm(&folder, |index, files| {
                let part = Part {
                    wanted: Some(&wanted),
                    ..Part::from(files)
                };
                cut(index, part, "needle", enough).expect("search")
            });
            assert_eq!(told, [(); 3].map(|()| (expected.clone(), true)), "{enough}");
        }
    }

    #[test]
    fn a_file_that_fails_far_past_the_output_ends_the_count_and_not_the_search() {
        const FILES: usize = 500;
        // PCRE2 gives up on a line of the second kind.
        let pattern = r"^ok$|(?!x)(\w+\s?)+zq$";
        let fails = format!("{}!\n", "a".repeat(40));
        // In one step of the search, and in several.
        for padding in [0, 4_000] {
            for (at, text) in [
                (100, fails.clone()),
                (400, fails.clone()),
                (400, format!("ok\n{fails}")),
            ] {
                let good = format!("ok\n{}\n", "x".repeat(padding));
                let named: Vec<String> = (0..FILES).map(|n| format!("{n:04}.txt")).collect();
                let files: Vec<(&str, &[u8])> = (named.iter().enumerate())
                    .map(|(n, file)| (file.as_str(), if n == at { &text } else { &good }))
                    .map(|(file, text)| (file, text.as_bytes()))
                    .collect();
                let folder = Folder::new("cut-fails", &files);
                let told = cold_and_warm(&folder, |index, files| {
                    cut(index, Part::from(files), pattern, 50)
                });
                for told in told {
                    match told {
                        Err(error) => assert!(at == 100 && error.contains("0100.txt"), "{error}"),
                        Ok(told) => {
                            let told_of = if text.starts_with("ok") { FILES } else { at };
                            assert!(at > 100);
                            assert_eq!(told, (named[..told_of].to_vec(), told_of == FILES));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_count_that_would_read_too_much_ends_at_the_step_that_finds_enough() {
        let named: Vec<String> = (0..600).map(|n| format!("{n:04}.txt")).collect();
        let text = "needle in a text\n".repeat(480);
        let files: Vec<(&str, &[u8])> = (named.iter())
            .map(|file| (file.as_str(), text.as_bytes()))
            .collect();
        let folder = Folder::new("cut-steps", &files);
        // No text, which only a read of it can tell.
        let big = File::create(folder.0.join("big.bin")).expect("file");
        big.set_len(texts::MAX_BYTES as u64 + 1).expect("length");
        drop(big);
        let [cold, warm, listed] = cold_and_warm(&folder, |index, files| {
            cut(index, Part::from(files), "needle", 100).expect("search")
        });
        let (paths, whole) = cold;
        assert!(!whole && (MORE_FILES..500).contains(&paths.len()));
        assert_eq!(paths, named[..paths.len()]);
        assert_eq!([warm, listed], [(); 2].map(|()| (named.clone(), true)));
    }

    #[test]
    fn a_big_file_of_the_step_that_fills_the_output_does_not_end_the_count() {
        let named: Vec<String> = (0..600).map(|n| format!("{n:04}.txt")).collect();
        let text = "needle in a text\n".repeat(480);
        let files: Vec<(&str, &[u8])> = (named.iter())
            .map(|file| (file.as_str(), text.as_bytes()))
            .collect();
        let folder = Folder::new("cut-filled", &files);
        // No text, which only a read of it can tell.
        let big = File::create(folder.0.join("0000.txt.bin")).expect("file");
        big.set_len(texts::MAX_BYTES as u64 + 1).expect("length");
        drop(big);
        let told = cold_and_warm(&folder, |index, files| {
            cut(index, Part::from(files), "needle", 100).expect("search")
        });
        assert_eq!(told, [(); 3].map(|()| (named.clone(), true)));
    }

    #[test]
    fn a_text_that_is_not_held_is_read_and_its_filter_not_made_again() {
        let text = b"a needle in a text that no other test has\n";
        let folder = Folder::new("not-held", &[("a.txt", text)]);
        let doc = OnceLock::from(Doc::OnDisk(Arc::new(Grams::of(text))));
        let stamp = Stamp {
            size: text.len() as f64,
            mtime: 0.0,
        };
        let item = Item {
            of: Of::File("a.txt", Some(stamp), &doc),
            blocks: None,
        };
        let search = Search {
            base: base_of(&folder.0),
            matcher: Matcher::new("needle", None).expect("pattern"),
            allowed: None,
        };
        let goal = Goal {
            first_only: false,
            room: usize::MAX,
        };
        for _ in 0..2 {
            let found = search.examine(&item, None, goal, &mut Vec::new());
            let source = found.expect("search").expect("a match");
            // There is room for the text now: one that is held again counts as a new text.
            assert!(matches!(source, Source::Once(_)));
            assert!(matches!(doc.get(), Some(Doc::OnDisk(_))));
        }
    }

    #[test]
    fn a_big_file_is_mapped_and_searched_whole() {
        let mut big = vec![b'x'; MAP_BYTES as usize];
        big.extend_from_slice(b"\nneedle\n");
        let folder = Folder::new("big", &[("big.log", &big)]);
        let files = names(&["big.log"]);
        let stamps = [Stamp {
            size: big.len() as f64,
            mtime: 1.0,
        }];
        let count = search_files(&folder.0, &files, Some(&stamps), "needle", Mode::Count, 0)
            .expect("count");
        assert_eq!(texts(count), vec!["big.log:1"]);
        // A mapped file is never cached: a change shows at once, with the same stamp.
        fs::write(folder.0.join("big.log"), b"none\n").expect("file");
        let again = search_files(&folder.0, &files, Some(&stamps), "needle", Mode::Count, 0)
            .expect("count");
        assert!(again.is_empty());
    }

    #[test]
    fn a_class_counted_from_none_hides_no_line() {
        for pattern in [
            "items?[0-9]{0,2}|end",
            r"items?[0-9]{,2}?|\bend",
            "(?x) items? [0-9] { 0, 3 } | end",
            "(?i)(?:foo_ba[ab]{0,2}+|END)$",
            "[_x]?end[0-9]{0,2}",
        ] {
            let regex = compile(pattern).expect("pattern");
            for line in ["end", "x end"] {
                let found = regex.is_match(line.as_bytes()).expect("match");
                assert!(found, "{pattern}: {line}");
            }
        }
        let refused = compile("a[b]{0,2}|(").expect_err("no group end");
        assert!(refused.contains("offset 11"), "{refused}");
    }
    #[test]
    fn a_letter_by_its_number_is_found_as_its_text() {
        let folder = Folder::new("number", &[("a.txt", "x\ncaf\u{e9}\n".as_bytes())]);
        for pattern in [r"\x{e9}", r"caf\x{e9}", r"(?i)CAF\x{e9}", "[c]af"] {
            let found = search_files(&folder.0, &names(&["a.txt"]), None, pattern, Mode::Lines, 0);
            assert_eq!(
                found.map(texts).map(|found| found.len()),
                Ok(1),
                "{pattern}"
            );
        }
    }

    #[test]
    fn a_letter_by_its_number_beside_a_text_is_no_byte_in_any_line() {
        let long = "x".repeat(QUICK_LINE);
        let lines = [b"foo \xe9\n".to_vec(), format!("{long} foo ").into_bytes()].concat();
        let lines = [&lines[..], b"\xe9\nfoo \xc3\xa9\n"].concat();
        let folder = Folder::new("number-byte", &[("a.txt", &lines)]);
        for pattern in [r"foo.*\x{e9}", r"(?i)FOO.*\x{e9}$"] {
            let found = search_files(&folder.0, &names(&["a.txt"]), None, pattern, Mode::Lines, 0);
            assert_eq!(found.map(texts), Ok(Vec::new()), "{pattern}");
        }
    }

    #[test]
    fn a_pattern_that_pcre2_denies_slowly_is_left_to_rust() {
        // Each line takes PCRE2 millions of steps to deny, and the pattern repeats nothing twice.
        let line = format!("foo {}\n", "a".repeat(26));
        let folder = Folder::new(
            "denied",
            &[("a.txt", (line.repeat(500) + "foo a!\n").as_bytes())],
        );
        let pattern = format!("foo.*{}[;!]", "a?".repeat(26));
        let matcher = Matcher::new(&pattern, None).expect("pattern");
        assert!(matcher.quick && matcher.alike);
        for _ in 0..500 {
            assert_eq!(matcher.decide(line.trim_end().as_bytes()).ok(), Some(false));
        }
        // It was asked of no more than a few lines after the first.
        let took = matcher.denying.load(Ordering::Relaxed);
        assert!(took >= DENIAL_LIMIT);
        let asked = matcher.decide(line.trim_end().as_bytes());
        assert_eq!(
            (asked.ok(), matcher.denying.load(Ordering::Relaxed)),
            (Some(false), took)
        );
        let found = search_files(
            &folder.0,
            &names(&["a.txt"]),
            None,
            &pattern,
            Mode::Count,
            0,
        );
        assert_eq!(found.map(texts).map(|found| found.len()), Ok(1));
    }

    #[test]
    fn a_pattern_that_rust_refuses_for_its_size_fails_on_the_same_lines_as_without_its_texts() {
        // PCRE2 gives up on the line, which holds none of the texts. It is asked where the file has them.
        let line = format!("{}!\n", "a".repeat(40));
        let both = format!("{line}!needle !okay\n");
        let files = [("a.txt", both.as_bytes()), ("b.txt", line.as_bytes())];
        let folder = Folder::new("refused", &files);
        let search_in = |file: &str, pattern: &str| {
            search_files(&folder.0, &names(&[file]), None, pattern, Mode::Lines, 0).map(texts)
        };
        let search = |pattern: &str| search_in("a.txt", pattern);
        let big = r"(?:\w{0,999}){0,999}";
        for pattern in [
            format!("{big}(?:needle|okay)"),
            format!("{big}needle|{big}okay"),
        ] {
            assert!(read_alike(&pattern) && fast_regex(&pattern).is_none());
            let failed = search(&pattern).expect_err("PCRE2 gives up");
            assert!(
                failed.starts_with("The pattern failed on a.txt"),
                "{failed}"
            );
            let need = Matcher::new(&pattern, None).expect("pattern").need;
            assert!(!need.allows(&Grams::of(line.as_bytes())), "{pattern}");
        }
        // The longest pattern of no repeat that is taken as one that Rust makes.
        assert!(fast_regex(&r"\W".repeat(SURELY_SMALL / 2)).is_some());
        // Rust makes this one, and tells that no line matches.
        let found = search_in("b.txt", r"(?:\w+\s?)+(?:needle|okay)");
        assert_eq!(found, Ok(Vec::new()));
    }

    #[test]
    fn a_bad_pattern_is_an_error() {
        assert!(compile("(unclosed").is_err());
    }
}
