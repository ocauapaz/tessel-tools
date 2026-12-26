//! A folder's files kept in memory and kept current by a file watcher, so a search or a listing
//! after the first walks nothing.
//!
//! On an NTFS drive each query first empties the queue of the folder's watch (`watch.rs`), which has
//! every change made before the query, so the index then holds the folder as it is. Elsewhere it
//! writes a cookie file and waits for the watcher to report it (as watchman does): every change made
//! before the query was reported before the cookie. A changed file is stat'ed again; a file or folder
//! the index does not know is placed by a shallow walk of the nearest folder it knows, so the ignore
//! rules decide as in a full walk. A change to an ignore file, a lost event (a watch tells of one,
//! notify 9 tells of it) or a late cookie walks the whole folder again. In a checkout on
//! Windows without such a watch the query touches a file kept open instead of a new cookie each time
//! (`Markers`). Without a watcher (it could not start), every query walks.
//!
//! A worktree keeps its refs outside its folder, in the common git folder of the repository, so
//! that folder is watched too (`Outside`), with a queue of its own that the query empties as well.
//! Without such queues Windows gives no order between the reports of two folders, so a query then
//! waits for a mark in each.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::{File, FileTimes, OpenOptions};
use std::ops::{Deref, Range};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use notify::event::ModifyKind;
use notify::{Event, EventKind, RecursiveMode, Watcher};
use rayon::prelude::*;

use crate::graph::Graph;
use crate::names::{Names, Symbols};
use crate::outline::{self, Outline};
use crate::postings::Postings;
use crate::search::{self, Doc, Found, Matches, Mode, Part, Stamp};
#[cfg(windows)]
use crate::tracked::Tracked;
use crate::walk::{self, Depth, Rules, Walked, COOKIE_PREFIX};
use crate::watch::Watch;

/// How long a query waits for its cookie before it walks the whole folder instead.
const COOKIE_WAIT: Duration = Duration::from_millis(500);
/// How many folders a process keeps indexed; the one used longest ago goes first.
const MAX_INDEXES: usize = 8;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A path with `/` separators, and none at its end.
fn slashed(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    text.trim_end_matches('/').to_string()
}

/// A path with `/` separators, and its lower case where the file system ignores case.
pub(crate) fn comparable(path: &Path) -> String {
    let text = slashed(path);
    if FOLDS_CASE {
        text.to_lowercase()
    } else {
        text
    }
}

/// `path` relative to the root (whose comparable form is `root`), with `/` separators.
fn relative(root: &str, path: &Path) -> Option<String> {
    let compared = comparable(path);
    if compared == root {
        return Some(String::new());
    }
    compared.strip_prefix(root)?.strip_prefix('/')?;
    // In its own case, as the tree has it. Found by the number of folders above it, not of bytes:
    // a letter can take more of those in the other case.
    let above = root.matches('/').count() + 1;
    let below = slashed(path).splitn(above + 1, '/').last()?.to_string();
    Some(below)
}

fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn stamp_of(meta: &std::fs::Metadata) -> Stamp {
    if meta.file_type().is_symlink() {
        return Stamp {
            size: -1.0,
            mtime: 0.0,
        };
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |time| time.as_secs_f64() * 1000.0);
    Stamp {
        size: meta.len() as f64,
        mtime,
    }
}

/// One file as it was when the index last saw it. A change makes a new entry, so what is kept
/// here is always of this content.
pub struct Entry {
    pub path: String,
    /// The path in lower case, for globs and queries that ignore case.
    pub lower: String,
    pub stamp: Stamp,
    /// Whether the file is of a language that has outlines.
    pub code: bool,
    /// What a search keeps of the file, read at its first use.
    pub(crate) doc: OnceLock<Doc>,
    outline: OnceLock<Outlined>,
}

/// A file's outline, with the names of its symbols joined in lower case: one scan of them tells
/// whether a query is in any.
#[derive(Default)]
pub struct Outlined {
    pub outline: Outline,
    pub names: String,
}

impl Entry {
    fn new(path: String, stamp: Stamp) -> Arc<Entry> {
        Arc::new(Entry {
            lower: path.to_lowercase(),
            code: outline::has_outline(&path),
            path,
            stamp,
            doc: OnceLock::new(),
            outline: OnceLock::new(),
        })
    }

    /// The stamp, unless the walk could not read it (a link).
    pub(crate) fn known_stamp(&self) -> Option<Stamp> {
        Some(self.stamp).filter(|stamp| stamp.size >= 0.0)
    }

    /// The file's outline, read at its first use; an empty one for a file that is gone or that
    /// is not code.
    pub fn outline(&self, root: &Path) -> Result<&Outlined, String> {
        if let Some(kept) = self.outline.get() {
            return Ok(kept);
        }
        let outline = if self.code {
            search::with_text(root, self, |text| outline::outline_for(&self.path, text))?
                .unwrap_or_default()
        } else {
            Outline::default()
        };
        let mut names = String::new();
        for symbol in &outline.symbols {
            names.push_str(&symbol.name.to_lowercase());
            names.push('\n');
        }
        Ok(self.outline.get_or_init(|| Outlined { outline, names }))
    }

    pub(crate) fn has_outline(&self) -> bool {
        self.outline.get().is_some()
    }

    /// The memory its text and filter take.
    pub fn held_bytes(&self) -> usize {
        self.doc.get().map_or(0, |doc| doc.bytes())
    }
}

/// A list of files, and where the posting lists have the text of each.
#[derive(Default)]
pub struct Files {
    entries: Vec<Arc<Entry>>,
    /// Read from the entries at the first search with each posting lists.
    listed: Mutex<Option<Listed>>,
    /// The paths as the file system compares them, read from the entries at the first glob.
    names: OnceLock<Arc<Names>>,
    /// Those of each file, read at the first map once all have an outline.
    symbols: Mutex<Option<SymbolsThen>>,
}

/// The symbols of a list, and the places of the files that have another entry since.
pub type SymbolsThen = (Arc<Symbols>, Vec<usize>);

/// With more changed files than this, the symbols of a list are read again: until then, each map reads
/// those of the changed ones by themselves.
const MAX_CHANGED: usize = 64;

/// What the posting lists of one generation know of each file of a list.
#[derive(Clone)]
struct Listed {
    generation: u32,
    row: Arc<Row>,
    /// The places of the files that no search had read when the row was last used: the lists can hold
    /// the text of one already, from another folder.
    unread: Vec<usize>,
}

/// The files of a list by what posting lists know of them.
#[derive(Clone, Default)]
pub(crate) struct Row {
    /// What they know of each file.
    pub texts: Vec<Known>,
    /// The blocks of the text of each, for one that is in the lists.
    pub blocks: Vec<Range<u32>>,
    /// Where the places of each text of the lists start in `places`, and where the last ones end.
    starts: Vec<u32>,
    /// The places of the files of each text. A file that changed since is still at its old text.
    places: Vec<u32>,
    /// The places of the files that are not in the lists.
    pub unlisted: Vec<u32>,
}

impl Row {
    fn of(texts: Vec<Known>, postings: &Postings) -> Row {
        let count = postings.texts();
        let listed = |text: &Known| (*text as usize) < count;
        let mut starts = vec![0u32; count + 1];
        for text in texts.iter().filter(|text| listed(text)) {
            starts[*text as usize] += 1;
        }
        let mut end = 0;
        for start in &mut starts {
            end += std::mem::replace(start, end);
        }
        let mut places = vec![0u32; end as usize];
        let mut next = starts.clone();
        let mut unlisted = Vec::new();
        for (at, text) in texts.iter().enumerate() {
            if listed(text) {
                let next = &mut next[*text as usize];
                places[*next as usize] = at as u32;
                *next += 1;
            } else if *text == UNLISTED {
                unlisted.push(at as u32);
            }
        }
        let blocks = texts.iter().map(|text| match listed(text) {
            true => postings.blocks_of(*text),
            false => 0..0,
        });
        Row {
            blocks: blocks.collect(),
            texts,
            starts,
            places,
            unlisted,
        }
    }

    /// Whether more than one file has a text of the lists.
    pub fn is_shared(&self, text: Known) -> bool {
        self.starts[text as usize + 1] - self.starts[text as usize] > 1
    }

    /// The places of the files that have a text of the lists.
    pub fn places(&self, text: Known) -> impl Iterator<Item = usize> + '_ {
        let text_at = text as usize;
        self.places[self.starts[text_at] as usize..self.starts[text_at + 1] as usize]
            .iter()
            .map(|at| *at as usize)
            .filter(move |at| self.texts[*at] == text)
    }
}

/// What posting lists know of a file: the number of its text in them, or one of the two below. As one
/// row of numbers it is read in microseconds, where to go to each entry takes milliseconds.
pub(crate) type Known = u32;
/// Not in the lists: its own filter tells whether it can match.
pub(crate) const UNLISTED: Known = u32::MAX;
/// A binary file, which never matches.
pub(crate) const BINARY: Known = u32::MAX - 1;

impl Files {
    /// The paths as the file system compares them: in lower case where that ignores case.
    pub fn names(&self) -> &Names {
        self.names.get_or_init(|| {
            Arc::new(Names::of(self.entries.iter().map(
                |entry| match FOLDS_CASE {
                    true => entry.lower.as_str(),
                    false => entry.path.as_str(),
                },
            )))
        })
    }

    /// The symbols of the files `within` that are `wanted`, in parts: with each, the places of the files
    /// that another part has.
    pub fn symbols(
        &self,
        root: &Path,
        within: Range<usize>,
        wanted: Option<&dyn Fn(usize) -> bool>,
    ) -> Result<Vec<SymbolsThen>, String> {
        let asked = |at: &usize| within.contains(at) && wanted.is_none_or(|wanted| wanted(*at));
        let mut kept = lock(&self.symbols).clone();
        // One file or a small folder is read from its entries sooner than all are looked at.
        if kept.is_none() && within.len() > MAX_CHANGED {
            let whole = within.len() == self.len() && wanted.is_none();
            let ready = |entry: &Arc<Entry>| !entry.code || entry.has_outline();
            if whole || self.iter().all(ready) {
                let places = Vec::from_iter(0..self.len());
                let all = Arc::new(Symbols::of(root, self, &places)?);
                kept = Some((all, Vec::new()));
                *lock(&self.symbols) = kept.clone();
            }
        }
        let Some((all, mut changed)) = kept else {
            let places = Vec::from_iter(within.clone().filter(asked));
            return Ok(vec![(Arc::new(Symbols::of(root, self, &places)?), vec![])]);
        };
        changed.sort_unstable();
        let again = Vec::from_iter(changed.iter().copied().filter(asked));
        let mut parts = vec![(all, changed)];
        if !again.is_empty() {
            let again = Symbols::of(root, self, &again)?;
            parts.push((Arc::new(again), Vec::new()));
        }
        Ok(parts)
    }

    /// What `postings` know of each file.
    pub(crate) fn listed(&self, postings: &Postings) -> Arc<Row> {
        let mut listed = lock(&self.listed);
        let kept = listed.take();
        let mut now = kept
            .filter(|kept| kept.generation == postings.generation)
            .unwrap_or_else(|| Listed {
                generation: postings.generation,
                row: Arc::default(),
                unread: (0..self.entries.len()).collect(),
            });
        let new = now.row.starts.is_empty();
        let mut texts = new.then(|| vec![UNLISTED; self.entries.len()]);
        now.unread.retain(|at| {
            let Some(doc) = self.entries[*at].doc.get() else {
                return true;
            };
            let known = match doc {
                Doc::Binary => BINARY,
                Doc::Held(kept) => kept.number_in(postings.generation).unwrap_or(UNLISTED),
                Doc::OnDisk(_) => UNLISTED,
            };
            // Most files read after the lists were made are not in them, and the row stays.
            if known != UNLISTED {
                texts.get_or_insert_with(|| now.row.texts.clone())[*at] = known;
            }
            false
        });
        if let Some(texts) = texts {
            now.row = Arc::new(Row::of(texts, postings));
        }
        Arc::clone(&listed.insert(now).row)
    }

    /// Puts another entry of the same path at a place.
    fn replace(&mut self, at: usize, entry: Arc<Entry>) {
        self.entries[at] = entry;
        if let Some(listed) = lock(&self.listed).as_mut() {
            let row = Arc::make_mut(&mut listed.row);
            if row.texts[at] != UNLISTED {
                row.texts[at] = UNLISTED;
                row.unlisted.push(at as u32);
            }
            // A file can be there twice, which does no harm: to look for it first took 0.6 s for a
            // checkout that changes 60,000 files at once.
            listed.unread.push(at);
            if listed.unread.len() > 2 * self.entries.len() {
                listed.unread.sort_unstable();
                listed.unread.dedup();
            }
        }
        let mut symbols = lock(&self.symbols);
        if let Some((_, changed)) = symbols.as_mut() {
            if !changed.contains(&at) {
                changed.push(at);
            }
            if changed.len() > MAX_CHANGED {
                *symbols = None;
            }
        }
    }
}

#[cfg(all(test, feature = "cli"))]
impl Files {
    /// Files that no disk has, already read.
    pub(crate) fn of_docs(docs: Vec<(String, Doc)>) -> Files {
        let entry = |(path, doc): (String, Doc)| {
            let stamp = Stamp {
                size: doc.bytes() as f64,
                mtime: 0.0,
            };
            let entry = Entry::new(path, stamp);
            let _ = entry.doc.set(doc);
            entry
        };
        Files::from(Vec::from_iter(docs.into_iter().map(entry)))
    }
}

impl From<Vec<Arc<Entry>>> for Files {
    fn from(entries: Vec<Arc<Entry>>) -> Files {
        Files {
            entries,
            ..Files::default()
        }
    }
}

impl Clone for Files {
    fn clone(&self) -> Files {
        Files {
            entries: self.entries.clone(),
            listed: Mutex::new(lock(&self.listed).clone()),
            names: self.names.clone(),
            symbols: Mutex::new(lock(&self.symbols).clone()),
        }
    }
}

impl Deref for Files {
    type Target = [Arc<Entry>];

    fn deref(&self) -> &[Arc<Entry>] {
        &self.entries
    }
}

/// Every file of a root at one moment, sorted by path.
pub type Snapshot = Arc<Files>;

/// The places of the entries of `folder` (all with None, or a single file) in a snapshot.
pub fn within(snapshot: &Snapshot, folder: Option<&str>) -> Range<usize> {
    let folder = folder.unwrap_or("").trim_matches('/');
    if folder.is_empty() {
        return 0..snapshot.len();
    }
    if let Ok(at) = snapshot.binary_search_by(|entry| entry.path.as_str().cmp(folder)) {
        return at..at + 1;
    }
    let inside = format!("{folder}/");
    let from = snapshot.partition_point(|entry| entry.path < inside);
    from..from + snapshot[from..].partition_point(|entry| entry.path.starts_with(&inside))
}

/// What the watcher reported since the last query.
#[derive(Default)]
struct Pending {
    /// Each path that changed, from the root and with `/` separators, and whether something was made,
    /// removed or renamed there.
    paths: HashMap<String, bool>,
    full: bool,
    cookies: HashSet<String>,
}

struct Shared {
    pending: Mutex<Pending>,
    arrived: Condvar,
    /// Every change the watcher saw under the root, ignored files and `.git` included: while it
    /// stays the same, so does what git would answer about the checkout.
    changes: AtomicU64,
    /// Those of them that can change what git answers about commits, refs and settings alone: in a
    /// git folder, and not an index.
    refs: AtomicU64,
    /// The last of those changes. Written with `changes` while `pending` is locked.
    recent: Mutex<Recent>,
}

/// How many of the last changes an index can name.
const MAX_RECENT: usize = 512;

/// A path that changed. `made`: something was made, removed or renamed there, or may have been; else
/// a file's content or times changed, or a folder's, which every change in it moves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub made: bool,
}

/// The changes past the count `from`, oldest first, each with its count; none past it is missing.
struct Recent {
    from: u64,
    changes: VecDeque<(u64, Change)>,
}

impl Recent {
    fn note(&mut self, count: u64, path: String, made: bool) {
        let change = Change { path, made };
        // One write is several events. The later count keeps it in every answer that needs it.
        if let Some((at, last)) = self.changes.back_mut() {
            if *last == change {
                *at = count;
                return;
            }
        }
        if self.changes.len() >= MAX_RECENT {
            if let Some((dropped, _)) = self.changes.pop_front() {
                self.from = dropped;
            }
        }
        self.changes.push_back((count, change));
    }

    /// Something changed that the watcher could not name.
    fn lose(&mut self, count: u64) {
        self.from = count;
        self.changes.clear();
    }

    /// Each path that changed past `since`, or None where they are not all known.
    fn since(&self, since: u64) -> Option<Vec<Change>> {
        if since < self.from {
            return None;
        }
        let mut found: BTreeMap<&str, bool> = BTreeMap::new();
        for (_, change) in self.changes.iter().filter(|(count, _)| *count > since) {
            *found.entry(&change.path).or_default() |= change.made;
        }
        let change = |(path, made): (&str, bool)| Change {
            path: path.to_string(),
            made,
        };
        Some(found.into_iter().map(change).collect())
    }
}

impl Shared {
    /// Counts a change: of this path, or one the watcher could not name. `refs`: git's answers
    /// about its commits can be others now.
    fn count(&self, change: Option<(String, bool)>, refs: bool) {
        let count = self.changes.fetch_add(1, Ordering::Relaxed) + 1;
        if refs {
            self.refs.fetch_add(1, Ordering::Relaxed);
        }
        let mut recent = lock(&self.recent);
        match change {
            Some((path, made)) => recent.note(count, path, made),
            None => recent.lose(count),
        }
    }
}

/// Where a new index starts to count changes: past every count an earlier index of the folder reached
/// (one this process closed to make room, or one of a process that ended), so a caller that kept a
/// count of that one never takes it for this one's. Microseconds stay below 2^53, for JavaScript.
fn first_count() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_micros() as u64)
}

/// What a change inside a git folder can change of git's answers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GitChange {
    Nothing,
    /// The answers that read the index: a status, a diff of the files.
    Index,
    /// Any answer.
    Refs,
}

/// What a change of `rest` (relative to a git folder) can change of the answers for the checkout
/// whose own part of it is `own` (`worktrees/x`, or `""` for the main checkout). A lock file and a
/// new object change none, until the ref or index they are for is renamed into place. Nor does the
/// index of another worktree, nor a folder's own time, which every lock made in it moves on Windows.
/// A `.git` that comes or goes (`rest` is empty) does: the folder it is in is a repository or not.
fn git_change(rest: &str, own: &str, made: bool) -> GitChange {
    let rest = rest.to_ascii_lowercase();
    let worktree = rest.strip_prefix("worktrees/");
    let folder_of_worktree = |rest: &str| !rest.contains('/');
    if rest.ends_with(".lock")
        || rest == "objects"
        || rest.starts_with("objects/")
        || (!made
            && (rest.is_empty() || rest == "worktrees" || worktree.is_some_and(folder_of_worktree)))
    {
        return GitChange::Nothing;
    }
    match rest.strip_suffix("index") {
        Some("") if own.is_empty() => GitChange::Index,
        Some("") => GitChange::Nothing,
        Some(of) if of.strip_suffix('/').is_some_and(|of| of == own) => GitChange::Index,
        Some(_) if worktree.is_some_and(|inside| inside.matches('/').count() == 1) => {
            GitChange::Nothing
        }
        _ => GitChange::Refs,
    }
}

/// The text and the time of a `.git` file: another one can name another git folder.
type DotGit = (String, Option<SystemTime>);

/// The `.git` file of a worktree, a submodule or a checkout whose git folder is elsewhere; None
/// where `.git` is a folder, or there is none.
fn dot_git(root: &Path) -> Option<DotGit> {
    let place = root.join(".git");
    let meta = std::fs::metadata(&place)
        .ok()
        .filter(|meta| meta.is_file())?;
    let text = std::fs::read_to_string(&place).unwrap_or_default();
    Some((text, meta.modified().ok()))
}

/// Where git keeps what a checkout with a `.git` file shows.
#[derive(Clone)]
struct Outside {
    /// The git folder of the whole repository, which holds a worktree's own one.
    common: PathBuf,
    comparable_common: String,
    /// The checkout's own git folder in it (`worktrees/x`), or `""`.
    own: String,
}

impl Outside {
    /// Reads where a `.git` file leads, as git does; None where that is not one folder in another.
    fn of(root: &Path, dot_git: &DotGit) -> Option<Outside> {
        let named = dot_git.0.strip_prefix("gitdir:")?.trim();
        let own = std::fs::canonicalize(root.join(named)).ok()?;
        let common = match std::fs::read_to_string(own.join("commondir")) {
            Ok(text) => std::fs::canonicalize(own.join(text.trim())).ok()?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => own.clone(),
            Err(_) => return None,
        };
        let comparable_common = comparable(&common);
        Some(Outside {
            own: relative(&comparable_common, &own)?.to_ascii_lowercase(),
            comparable_common,
            common,
        })
    }
}

/// Takes in a change of `rest`: a path from the root, or from the common git folder of `outside` where
/// `in_common`. `name` is the last part of the whole path.
fn note(
    shared: &Shared,
    pending: &mut Pending,
    outside: Option<&Outside>,
    in_common: bool,
    (rest, name): (String, &str),
    made: bool,
) {
    let (rest, in_git) = match outside {
        // Named as if the git folder were in the checkout.
        Some(outside) if in_common => {
            let change = git_change(&rest, &outside.own, made);
            (format!(".git/{rest}"), Some(change))
        }
        _ => {
            let mut parts = rest.split('/');
            let change = parts
                .any(|part| part.eq_ignore_ascii_case(".git"))
                .then(|| parts.collect::<Vec<_>>().join("/"))
                .map(|inside| git_change(&inside, "", made));
            // The `.git` file of a worktree: another one leads to other refs.
            let change = match change {
                Some(_) if outside.is_some() && rest == ".git" => Some(GitChange::Refs),
                change => change,
            };
            (rest, change)
        }
    };
    if let Some(change) = in_git {
        // A `.git` that comes or goes in a folder: git lists its files or not.
        let repository = made && name.eq_ignore_ascii_case(".git");
        if repository || rest.to_ascii_lowercase().ends_with(".git/info/exclude") {
            pending.full = true;
        }
        if change != GitChange::Nothing {
            shared.count(Some((rest, made)), change == GitChange::Refs);
        }
        return;
    }
    if name == ".gitignore" || name == ".ignore" {
        pending.full = true;
    }
    shared.count(Some((rest.clone(), made)), false);
    *pending.paths.entry(rest).or_default() |= made;
}

fn on_event(shared: &Shared, root: &str, outside: Option<&Outside>, result: notify::Result<Event>) {
    let mut pending = lock(&shared.pending);
    match result {
        Err(_) => {
            pending.full = true;
            shared.count(None, true);
        }
        Ok(event) => {
            if event.need_rescan() {
                pending.full = true;
                shared.count(None, true);
            }
            if !matches!(event.kind, EventKind::Access(_)) {
                let made = !matches!(
                    event.kind,
                    EventKind::Modify(
                        ModifyKind::Any | ModifyKind::Data(_) | ModifyKind::Metadata(_)
                    )
                );
                for path in event.paths {
                    let name = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("");
                    if name.starts_with(COOKIE_PREFIX) {
                        // The end of a marker that something deleted is no report of its touch.
                        if !matches!(event.kind, EventKind::Remove(_)) {
                            pending.cookies.insert(name.to_string());
                        }
                        continue;
                    }
                    let in_common =
                        outside.and_then(|outside| relative(&outside.comparable_common, &path));
                    let common = in_common.is_some();
                    if let Some(rest) = in_common.or_else(|| relative(root, &path)) {
                        note(shared, &mut pending, outside, common, (rest, name), made);
                    }
                }
            }
        }
    }
    drop(pending);
    shared.arrived.notify_all();
}

/// Starts to report the changes under `root` and in `outside` to `shared`, and tells whether it
/// can watch the second.
fn watch(
    root: &Path,
    outside: Option<&Outside>,
    shared: &Arc<Shared>,
) -> notify::Result<(notify::RecommendedWatcher, bool)> {
    let (shared, compared, named) = (Arc::clone(shared), comparable(root), outside.cloned());
    let mut watcher = notify::recommended_watcher(move |result| {
        on_event(&shared, &compared, named.as_ref(), result);
    })?;
    watcher.watch(root, RecursiveMode::Recursive)?;
    let sees_outside = outside.is_some_and(|outside| {
        watcher
            .watch(&outside.common, RecursiveMode::Recursive)
            .is_ok()
    });
    Ok((watcher, sees_outside))
}

/// What a caller asked the files of.
enum Asked {
    /// The caller's own list, joined by NUL.
    Files(String),
    /// A folder, less the files of another list.
    Except(Option<String>, Arc<Excluded>),
}

/// How many answers a tree keeps: those of a few searches that run at once.
const MAX_LISTS: usize = 6;

/// The files and folders the walk keeps, and the paths it was seen to leave out.
#[derive(Default)]
struct Tree {
    files: BTreeMap<String, Arc<Entry>>,
    /// The files as one list, made again after a change.
    snapshot: Option<Snapshot>,
    dirs: BTreeSet<String>,
    /// Each with whether it was a folder.
    ignored: HashMap<String, bool>,
    walked: bool,
    /// Files the walk leaves out that a search asked for (a committed `Packages/`), stamped from
    /// a listing of their folder and kept until the watcher reports a change there.
    outside: BTreeMap<String, Arc<Entry>>,
    /// The folders `outside` holds a listing of.
    outside_dirs: BTreeSet<String>,
    /// The last lists asked for, oldest first, kept until a file of the tree changes: finding
    /// thousands of files one by one cost more than the search of their text.
    lists: Vec<(Asked, Snapshot)>,
    /// When the last look of `snapshot_since` at the folder began.
    settled: Option<Instant>,
}

/// The keys of a sorted map strictly inside `folder` (`""` is the root).
fn under<V>(map: &BTreeMap<String, V>, folder: &str) -> Vec<String> {
    if folder.is_empty() {
        return map.keys().cloned().collect();
    }
    let start = format!("{folder}/");
    map.range(start.clone()..)
        .take_while(|(key, _)| key.starts_with(&start))
        .map(|(key, _)| key.clone())
        .collect()
}

fn dirs_under(dirs: &BTreeSet<String>, folder: &str) -> Vec<String> {
    if folder.is_empty() {
        return dirs.iter().cloned().collect();
    }
    let start = format!("{folder}/");
    dirs.range(start.clone()..)
        .take_while(|dir| dir.starts_with(&start))
        .cloned()
        .collect()
}

impl Tree {
    /// The tree of a whole walk; a file whose stamp did not change keeps its entry of `old`.
    fn of(walked: Walked, mut old: Tree) -> Tree {
        let mut tree = Tree {
            walked: true,
            ..Tree::default()
        };
        tree.add(walked, &mut old.files);
        tree
    }

    fn add(&mut self, walked: Walked, old: &mut BTreeMap<String, Arc<Entry>>) {
        self.changed();
        for (index, path) in walked.paths.into_iter().enumerate() {
            let stamp = Stamp {
                size: walked.sizes[index],
                mtime: walked.mtimes[index],
            };
            let entry = old
                .remove(&path)
                .filter(|entry| entry.stamp == stamp)
                .unwrap_or_else(|| Entry::new(path.clone(), stamp));
            self.files.insert(path, entry);
        }
        self.dirs.extend(walked.dirs);
    }

    /// Forgets the lists made of the files as they were.
    fn changed(&mut self) {
        self.snapshot = None;
        self.lists.clear();
    }

    /// One file has a new entry, which takes the old one's place in the kept list.
    fn replaced(&mut self, new: Arc<Entry>) {
        self.lists.clear();
        if let Some(list) = &mut self.snapshot {
            // Whoever still reads the list as it was keeps it: it is copied then.
            let list = Arc::make_mut(list);
            match list.binary_search_by(|entry| entry.path.cmp(&new.path)) {
                Ok(at) => list.replace(at, new),
                Err(_) => self.snapshot = None,
            }
        }
    }

    fn kept(&self, is: impl Fn(&Asked) -> bool) -> Option<Snapshot> {
        let found = self.lists.iter().find(|(asked, _)| is(asked));
        found.map(|(_, list)| Arc::clone(list))
    }

    fn keep(&mut self, asked: Asked, list: &Snapshot) {
        if self.lists.len() >= MAX_LISTS {
            self.lists.remove(0);
        }
        self.lists.push((asked, Arc::clone(list)));
    }

    fn snapshot(&mut self) -> Snapshot {
        let files = &self.files;
        Arc::clone(
            self.snapshot.get_or_insert_with(|| {
                Arc::new(Files::from(Vec::from_iter(files.values().cloned())))
            }),
        )
    }

    fn is_ignored(&self, path: &str) -> bool {
        if self.ignored.is_empty() {
            return false;
        }
        let mut at = path;
        loop {
            if self.ignored.contains_key(at) {
                return true;
            }
            match at.rsplit_once('/') {
                Some((parent, _)) => at = parent,
                None => return false,
            }
        }
    }

    /// Forgets a path and all it held.
    fn remove(&mut self, path: &str) {
        if self.files.remove(path).is_some() {
            self.changed();
        }
        if self.dirs.remove(path) {
            self.changed();
            for file in under(&self.files, path) {
                self.files.remove(&file);
            }
            for dir in dirs_under(&self.dirs, path) {
                self.dirs.remove(&dir);
            }
        }
        let inside = format!("{path}/");
        self.ignored
            .retain(|ignored, _| ignored != path && !ignored.starts_with(&inside));
    }

    /// Lists `folder` (of `root`) into `outside`: a listing gives each file's size and time
    /// with no call of its own on Windows, where a stat opens the file.
    fn list_outside(&mut self, root: &Path, folder: &str) {
        if let Ok(entries) = std::fs::read_dir(root.join(folder)) {
            for entry in entries.flatten() {
                let is_file = entry.file_type().is_ok_and(|kind| kind.is_file());
                if let (true, Ok(meta), Some(name)) =
                    (is_file, entry.metadata(), entry.file_name().to_str())
                {
                    let path = if folder.is_empty() {
                        name.to_string()
                    } else {
                        format!("{folder}/{name}")
                    };
                    let stamp = stamp_of(&meta);
                    // One the watcher reported is no longer here: the same stamp is the same file.
                    if self
                        .outside
                        .get(&path)
                        .is_none_or(|kept| kept.stamp != stamp)
                    {
                        self.outside.insert(path.clone(), Entry::new(path, stamp));
                    }
                }
            }
        }
        self.outside_dirs.insert(folder.to_string());
    }

    /// Forgets what `outside` held of a path the watcher reported, and the listing of its folder.
    fn forget_outside(&mut self, path: &str) {
        let held = self.outside.len() + self.outside_dirs.len();
        self.forget_outside_of(path);
        if self.outside.len() + self.outside_dirs.len() != held {
            self.lists.clear();
        }
    }

    fn forget_outside_of(&mut self, path: &str) {
        if path.is_empty() {
            self.outside.clear();
            self.outside_dirs.clear();
            return;
        }
        self.outside.remove(path);
        for file in under(&self.outside, path) {
            self.outside.remove(&file);
        }
        self.outside_dirs.remove(path);
        for dir in dirs_under(&self.outside_dirs, path) {
            self.outside_dirs.remove(&dir);
        }
        self.outside_dirs.remove(parent_of(path));
    }

    fn known_dir(&self, path: &str) -> bool {
        path.is_empty() || self.dirs.contains(path)
    }

    /// The nearest folder above `path` that the tree holds.
    fn nearest_known<'a>(&self, path: &'a str) -> &'a str {
        let mut at = parent_of(path);
        while !self.known_dir(at) {
            at = parent_of(at);
        }
        at
    }

    /// Puts a shallow walk of `folder` in place of what the tree held directly in it, and
    /// returns the folders in it that the tree did not hold.
    fn replace_shallow(&mut self, folder: &str, walked: Walked) -> Vec<String> {
        let direct = |path: &str| parent_of(path) == folder;
        let mut old = BTreeMap::new();
        for file in under(&self.files, folder) {
            if direct(&file) {
                if let Some(entry) = self.files.remove(&file) {
                    old.insert(file, entry);
                }
            }
        }
        let kept_dirs: HashSet<&String> = walked.dirs.iter().collect();
        for dir in dirs_under(&self.dirs, folder) {
            if direct(&dir) && !kept_dirs.contains(&dir) {
                self.remove(&dir);
            }
        }
        let new_dirs = walked
            .dirs
            .iter()
            .filter(|dir| !self.dirs.contains(*dir))
            .cloned()
            .collect();
        self.add(walked, &mut old);
        new_dirs
    }

    /// Puts a deep walk of `folder` in place of all the tree held in it.
    fn replace_deep(&mut self, folder: &str, walked: Walked) {
        let mut old = BTreeMap::new();
        for file in under(&self.files, folder) {
            if let Some(entry) = self.files.remove(&file) {
                old.insert(file, entry);
            }
        }
        for dir in dirs_under(&self.dirs, folder) {
            self.dirs.remove(&dir);
        }
        self.dirs.insert(folder.to_string());
        self.add(walked, &mut old);
    }
}

/// Two files kept open in `.git`: to touch one tells the watcher as much as to make and delete a
/// cookie, in an eighth of the time. They take turns. The watcher reports in order, so once a
/// query saw the touch of one, every earlier report of the other has arrived, and the next report
/// of that one is of the next touch.
struct Markers {
    files: [(String, File); 2],
    next: usize,
    used: Instant,
}

/// How long the markers stay open unused: Windows does not rename a folder with an open file in it.
const MARKER_IDLE: Duration = Duration::from_secs(30);

impl Markers {
    fn open(dir: &Path, number: u64) -> std::io::Result<Markers> {
        let open = |turn: char| {
            let name = format!("{COOKIE_PREFIX}{}-{number}{turn}", std::process::id());
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                const GENERIC_WRITE: u32 = 0x4000_0000;
                const DELETE: u32 = 0x0001_0000;
                const SHARE_ALL: u32 = 7;
                const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x100;
                // Windows deletes it when it closes, also when this process is killed.
                const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
                options
                    .access_mode(GENERIC_WRITE | DELETE)
                    .share_mode(SHARE_ALL)
                    .attributes(FILE_ATTRIBUTE_TEMPORARY)
                    .custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
            }
            Ok::<_, std::io::Error>((name.clone(), options.open(dir.join(name))?))
        };
        Ok(Markers {
            files: [open('a')?, open('b')?],
            next: 0,
            used: Instant::now(),
        })
    }

    /// Touches the marker whose turn it is and returns its name; None when it cannot.
    fn touch(&mut self, shared: &Shared) -> Option<String> {
        let (name, file) = &self.files[self.next];
        lock(&shared.pending).cookies.remove(name);
        file.set_times(FileTimes::new().set_modified(SystemTime::now()))
            .ok()?;
        self.next = 1 - self.next;
        self.used = Instant::now();
        Some(name.clone())
    }

    /// Closes the markers once no query used them for `MARKER_IDLE`.
    fn close_when_idle(markers: &Arc<Mutex<Option<Markers>>>) {
        let markers = Arc::downgrade(markers);
        std::thread::spawn(move || {
            while let Some(kept) = {
                std::thread::sleep(MARKER_IDLE);
                markers.upgrade()
            } {
                let mut kept = lock(&kept);
                if kept
                    .as_ref()
                    .is_none_or(|kept| kept.used.elapsed() >= MARKER_IDLE)
                {
                    *kept = None;
                    return;
                }
            }
        });
    }
}

/// Removes the empty folders that a process killed in the middle of a query left in a worktree's
/// root. One of a query that runs now can go too: the watcher reports that it was made all the same.
fn remove_old_marks(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(COOKIE_PREFIX)
        {
            let _ = std::fs::remove_dir(entry.path());
        }
    }
}

/// The queue of changes of a root and, for a worktree, that of the common git folder: a query empties
/// both, so it knows every change made before it in either.
struct Watches {
    root: Watch,
    common: Option<Watch>,
}

impl Watches {
    /// None unless each folder can have one.
    fn open(
        root: &Path,
        outside: Option<&Outside>,
        open: impl Fn(&Path, &Path) -> Option<Watch>,
    ) -> Option<Watches> {
        let git = root.join(".git");
        let probe_in = if git.is_dir() { &*git } else { root };
        let common = match outside {
            // A git folder in the checkout under another name: both queues would tell of its files.
            Some(outside) if relative(&comparable(root), &outside.common).is_some() => return None,
            Some(outside) => Some(open(&outside.common, &outside.common)?),
            None => None,
        };
        let root = open(root, probe_in)?;
        Some(Watches { root, common })
    }

    fn ended(&self) -> bool {
        self.root.ended() || self.common.as_ref().is_some_and(Watch::ended)
    }
}

/// One folder's index.
pub struct Index {
    root: PathBuf,
    rules: Rules,
    tree: Mutex<Tree>,
    shared: Arc<Shared>,
    /// What a query asks for the changes, where the folder can have one. Else it waits for `watcher`.
    watch: Option<Mutex<Watches>>,
    watcher: Mutex<Option<notify::RecommendedWatcher>>,
    watch_error: Option<String>,
    cookie_dir: PathBuf,
    /// The `.git` file the index was opened with.
    dot_git: Option<DotGit>,
    /// The other folder where the refs are watched, so that a query waits for a mark in the root
    /// as well.
    outside: Option<Outside>,
    /// The checkout's own index file, in `.git` or in the watched folder outside.
    #[cfg(windows)]
    git_index: Option<PathBuf>,
    #[cfg(windows)]
    tracked: Mutex<Tracked>,
    /// Whether queries touch files kept open in `cookie_dir`, not make one each.
    keeps_markers: bool,
    markers: Arc<Mutex<Option<Markers>>>,
    /// How many times a query waited for the watcher.
    sequence: AtomicU64,
    /// The links of the snapshot they were last asked for.
    graph: Mutex<Option<Arc<Graph>>>,
}

impl Index {
    /// Starts watching `root`; the first query walks it.
    pub fn open(root: &Path, rules: Rules) -> Index {
        Index::watched_by(root, rules, Watch::open)
    }

    fn watched_by(
        root: &Path,
        rules: Rules,
        open_watch: impl Fn(&Path, &Path) -> Option<Watch>,
    ) -> Index {
        let first = first_count();
        let shared = Arc::new(Shared {
            pending: Mutex::new(Pending::default()),
            arrived: Condvar::new(),
            changes: AtomicU64::new(first),
            refs: AtomicU64::new(first),
            recent: Mutex::new(Recent {
                from: first,
                changes: VecDeque::new(),
            }),
        });
        let dot_git = dot_git(root);
        let named = dot_git.as_ref().and_then(|file| Outside::of(root, file));
        let own = Watches::open(root, named.as_ref(), open_watch);
        let started = own
            .is_none()
            .then(|| watch(root, named.as_ref(), &shared))
            .transpose();
        let (watcher, watch_error, sees_outside) = match started {
            Ok(None) => (None, None, true),
            Ok(Some((watcher, sees_outside))) => (Some(watcher), None, sees_outside),
            Err(error) => (None, Some(error.to_string()), false),
        };
        // Where the other folder cannot be watched the files are still followed, and `counts` moves.
        let outside = named.filter(|_| sees_outside);
        // A cookie in `.git` reaches no other program's watcher; elsewhere it goes in the root.
        let git = root.join(".git");
        if outside.is_some() {
            remove_old_marks(root);
        }
        let in_git = outside.is_some() || git.is_dir();
        #[cfg(windows)]
        let git_index = match &outside {
            Some(outside) => Some(outside.common.join(&outside.own).join("index")),
            None => in_git.then(|| git.join("index")),
        };
        let cookie_dir = match &outside {
            Some(outside) => outside.common.clone(),
            None if in_git => git,
            None => root.to_path_buf(),
        };
        Index {
            root: root.to_path_buf(),
            rules,
            tree: Mutex::new(Tree::default()),
            shared,
            watch: own.map(Mutex::new),
            watcher: Mutex::new(watcher),
            watch_error,
            cookie_dir,
            dot_git,
            outside,
            #[cfg(windows)]
            git_index,
            #[cfg(windows)]
            tracked: Mutex::default(),
            keeps_markers: cfg!(windows) && in_git,
            markers: Arc::default(),
            sequence: AtomicU64::new(0),
            graph: Mutex::new(None),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Why the index walks on every query, when its watcher could not start.
    pub fn watch_error(&self) -> Option<&str> {
        self.watch_error.as_deref()
    }

    /// Whether it sees each change on its own, and need not wait for a watcher to report a cookie.
    pub(crate) fn has_watch(&self) -> bool {
        self.watch.is_some()
    }

    /// What the watches have of the changes made before this call, after those left for it.
    fn drained(&self, watches: &mut Watches) -> Pending {
        let mut pending = std::mem::take(&mut *lock(&self.shared.pending));
        let outside = self.outside.as_ref();
        let mut take_in = |watch: &mut Watch, in_common: bool| {
            watch.drain(|report| {
                let name = report.path.rsplit('/').next().unwrap_or("").to_string();
                // Another process that indexes the folder writes them, or this one as it opens a watch.
                if !name.starts_with(COOKIE_PREFIX) {
                    let changed = (report.path, &*name);
                    let made = report.made;
                    note(
                        &self.shared,
                        &mut pending,
                        outside,
                        in_common,
                        changed,
                        made,
                    );
                }
            })
        };
        let mut whole = take_in(&mut watches.root, false);
        if let Some(common) = &mut watches.common {
            whole &= take_in(common, true);
        }
        if !whole {
            // Before the walk that this asks for, so that it misses no change made during it.
            if watches.ended() {
                if let Some(again) = Watches::open(&self.root, outside, Watch::open) {
                    *watches = again;
                }
            }
            pending.full = true;
            self.shared.count(None, true);
        }
        pending
    }

    /// Takes every change made before this call: from the watch, or once the watcher has reported them.
    fn settle(&self) -> Pending {
        if let Some(watch) = &self.watch {
            self.sequence.fetch_add(1, Ordering::Relaxed);
            return self.drained(&mut lock(watch));
        }
        if lock(&self.watcher).is_none() {
            return Pending {
                full: true,
                ..Pending::default()
            };
        }
        self.sequence.fetch_add(1, Ordering::Relaxed);
        // One count for the process: the indexes of two worktrees leave their marks in one folder.
        static MARKS: AtomicU64 = AtomicU64::new(0);
        let number = MARKS.fetch_add(1, Ordering::Relaxed);
        let mut markers = lock(&self.markers);
        let touched = markers.as_mut().and_then(|kept| kept.touch(&self.shared));
        let marked = touched.is_some();
        if !marked && self.keeps_markers {
            // Opened before the cookie below: once the cookie is seen, so is all their making.
            // Where they cannot be opened, every query makes a cookie.
            let had = markers.is_some();
            *markers = Markers::open(&self.cookie_dir, number).ok();
            if markers.is_some() && !had {
                Markers::close_when_idle(&self.markers);
            }
        }
        let name =
            touched.unwrap_or_else(|| format!("{COOKIE_PREFIX}{}-{number}", std::process::id()));
        let place = self.cookie_dir.join(&name);
        // In a worktree's root the mark is an empty folder: a `git status` that runs now lists none.
        let in_root = self
            .outside
            .as_ref()
            .map(|_| format!("{COOKIE_PREFIX}{}-{number}r", std::process::id()));
        let root_place = in_root.as_ref().map(|name| self.root.join(name));
        let wrote = (marked || std::fs::write(&place, b"").is_ok())
            && root_place
                .as_ref()
                .is_none_or(|place| std::fs::create_dir(place).is_ok());
        let deadline = Instant::now() + COOKIE_WAIT;
        let mut late = false;
        let mut pending = lock(&self.shared.pending);
        if !wrote {
            // A folder this process cannot write to: it cannot prove the watcher is current.
            pending.full = true;
        }
        let arrived = |pending: &Pending| {
            pending.cookies.contains(&name)
                && in_root
                    .as_ref()
                    .is_none_or(|name| pending.cookies.contains(name))
        };
        while wrote && !arrived(&pending) {
            let left = deadline.saturating_duration_since(Instant::now());
            late = left.is_zero();
            if late {
                pending.full = true;
                // A marker that something deleted is never seen again.
                *markers = None;
                break;
            }
            pending = self
                .shared
                .arrived
                .wait_timeout(pending, left)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
        let taken = std::mem::take(&mut *pending);
        drop(pending);
        // The cookie is only a marker: a walk never lists one that stays behind.
        if !marked {
            let _ = std::fs::remove_file(&place);
        }
        if let Some(place) = root_place {
            let _ = std::fs::remove_dir(place);
        }
        if late {
            // A folder can be another one of the same name now (a worktree made again), of which
            // this watcher tells nothing. The walk that follows sees what was made before the new one.
            // Where it cannot start, the old one stays, and the next late cookie tries again.
            if let Ok((watcher, sees_outside)) =
                watch(&self.root, self.outside.as_ref(), &self.shared)
            {
                if sees_outside || self.outside.is_none() {
                    *lock(&self.watcher) = Some(watcher);
                    // What the old one had still to tell is lost. This query can be a search, so
                    // the change is counted here and not only where a count is asked for.
                    let _reports = lock(&self.shared.pending);
                    self.shared.count(None, true);
                }
            }
        }
        taken
    }

    fn walk(&self, folder: Option<&str>, depth: Depth) -> Result<Walked, String> {
        walk::walk(&self.root, folder, self.rules, depth)
    }

    fn refresh(&self, tree: &mut Tree, pending: Pending) -> Result<(), String> {
        if pending.full || !tree.walked {
            // A file that the watcher named is read again, also where its size and time are the same,
            // and so are those of a folder that can have taken the place of another.
            for (path, made) in &pending.paths {
                if *made || !tree.dirs.contains(path) {
                    tree.remove(path);
                }
            }
            let walked = self.walk(None, Depth::Deep)?;
            *tree = Tree::of(walked, std::mem::take(tree));
            return Ok(());
        }
        // Each with whether it is a folder.
        let mut unknown = Vec::new();
        for (rel, made) in pending.paths {
            tree.forget_outside(&rel);
            // What the rules say of a file holds for each file of its name, not for a folder.
            let place = self.root.join(&rel);
            let is_dir = || std::fs::symlink_metadata(&place).is_ok_and(|meta| meta.is_dir());
            let was_dir = tree.dirs.contains(&rel) || tree.ignored.get(&rel) == Some(&true);
            if made && (was_dir || (tree.ignored.contains_key(&rel) && is_dir())) {
                // Another folder can stand there now, with files that no report names, or a file.
                tree.remove(&rel);
            }
            if rel.is_empty() || tree.is_ignored(&rel) {
                continue;
            }
            match std::fs::symlink_metadata(&place) {
                Ok(meta) if meta.is_dir() => {
                    if !tree.dirs.contains(&rel) {
                        unknown.push((rel, true));
                    }
                }
                // A new entry even where the stamp reads the same: two quick writes can share one.
                Ok(meta) => match tree.files.get_mut(&rel) {
                    Some(entry) => {
                        *entry = Entry::new(entry.path.clone(), stamp_of(&meta));
                        let new = Arc::clone(entry);
                        tree.replaced(new);
                    }
                    None => unknown.push((rel, false)),
                },
                Err(_) => tree.remove(&rel),
            }
        }
        // Each new path is placed by one shallow walk of the nearest folder the tree holds.
        let mut by_folder: BTreeMap<String, Vec<(String, bool)>> = BTreeMap::new();
        for (rel, is_dir) in unknown {
            let folder = tree.nearest_known(&rel).to_string();
            by_folder.entry(folder).or_default().push((rel, is_dir));
        }
        let mut left_out = HashMap::new();
        for (folder, paths) in by_folder {
            if !tree.known_dir(&folder) {
                continue;
            }
            let scope = (!folder.is_empty()).then_some(folder.as_str());
            let walked = self.walk(scope, Depth::Shallow)?;
            let new_dirs = tree.replace_shallow(&folder, walked);
            for dir in &new_dirs {
                // Most new folders hold files alone, and one folder is read in half the time.
                let mut inside = self.walk(Some(dir), Depth::Shallow)?;
                if !inside.dirs.is_empty() {
                    inside = self.walk(Some(dir), Depth::Deep)?;
                }
                tree.replace_deep(dir, inside);
            }
            for (rel, is_dir) in paths {
                let top = match folder.as_str() {
                    "" => rel.split('/').next().unwrap_or(&rel).to_string(),
                    _ => {
                        let rest = &rel[folder.len() + 1..];
                        format!("{folder}/{}", rest.split('/').next().unwrap_or(rest))
                    }
                };
                if !tree.files.contains_key(&top) && !tree.dirs.contains(&top) {
                    let is_dir = is_dir || top != rel;
                    left_out.insert(top, is_dir);
                }
            }
        }
        if !left_out.is_empty() {
            self.leave_out(tree, left_out);
        }
        Ok(())
    }

    /// Keeps the names that a walk did not find as those the ignore rules leave out. One that was
    /// made or removed while the walk ran can be missing for that alone: the next query looks again.
    fn leave_out(&self, tree: &mut Tree, mut names: HashMap<String, bool>) {
        let later = self.settle();
        for (path, _) in later.paths.iter().filter(|(_, made)| **made) {
            names.remove(path);
        }
        if !later.full {
            tree.ignored.extend(names);
        }
        // These changes are for the next query.
        let mut pending = lock(&self.shared.pending);
        pending.full |= later.full;
        for (path, made) in later.paths {
            *pending.paths.entry(path).or_default() |= made;
        }
    }

    /// How many changes the watcher saw under the root, once it reported every change made
    /// before this call. Two equal counts mean nothing in the folder changed between them,
    /// ignored files and `.git` included (lock files and new objects aside). When the watcher
    /// cannot vouch for that (it did not start, or fell behind) the count moves on every call.
    pub fn changes(&self) -> Result<u64, String> {
        self.counts().map(|(count, _)| count)
    }

    /// The count of `changes`, and how many of them can change what git answers about commits, refs
    /// and settings alone (`git diff main...HEAD`, `git log`): an edit of a file moves only the first.
    pub fn counts(&self) -> Result<(u64, u64), String> {
        self.changed_since(u64::MAX)
            .map(|(count, _)| (count, self.shared.refs.load(Ordering::Relaxed)))
    }

    /// `counts`, for an answer that reads the files themselves (a status, a diff). Windows reports a
    /// write only when the program closes the file, so each file git tracks is looked at too: one that
    /// is not as it was at the last look counts as a change. Where git's index does not name every
    /// file, the count moves on every call.
    pub fn counts_of_files(&self) -> Result<(u64, u64), String> {
        #[cfg(windows)]
        {
            let index = self.git_index.as_ref();
            match index.and_then(|index| lock(&self.tracked).look(&self.root, index)) {
                Some(changed) => {
                    let _reports = lock(&self.shared.pending);
                    for path in changed {
                        self.shared.count(Some((path, false)), false);
                    }
                }
                // Not `count`: the watcher named all that it saw.
                None => {
                    self.shared.changes.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        self.counts()
    }

    /// Whether the refs of the checkout are in a folder this index does not see, so that its counts
    /// move on every call.
    fn misses_refs(&self) -> bool {
        self.dot_git.is_some() && self.outside.is_none()
    }

    /// The count of `changes`, and each path that changed past the count `since`: None where the
    /// index cannot name them all (too many, or the watcher lost some).
    pub fn changed_since(&self, since: u64) -> Result<(u64, Option<Vec<Change>>), String> {
        let mut tree = lock(&self.tree);
        let pending = self.settle();
        if pending.full || self.misses_refs() {
            let _reports = lock(&self.shared.pending);
            self.shared.count(None, true);
        }
        self.refresh(&mut tree, pending)?;
        if let Some(watch) = &self.watch {
            // The end of a walk is a change too: a folder with a new file gets its new time as the walk
            // closes it. Its count must not come later, as if something had changed since.
            let pending = self.drained(&mut lock(watch));
            self.refresh(&mut tree, pending)?;
        }
        let _reports = lock(&self.shared.pending);
        let count = self.shared.changes.load(Ordering::Relaxed);
        Ok((count, lock(&self.shared.recent).since(since)))
    }

    /// Every file, once the index holds every change made before this call.
    pub fn snapshot(&self) -> Result<Snapshot, String> {
        self.snapshot_since(Instant::now())
    }

    /// Every file, once the index holds every change made before `asked`: questions asked together
    /// wait for the watcher once.
    pub fn snapshot_since(&self, asked: Instant) -> Result<Snapshot, String> {
        let mut tree = lock(&self.tree);
        if tree.settled.is_none_or(|settled| settled < asked) {
            let settled = Instant::now();
            let pending = self.settle();
            self.refresh(&mut tree, pending)?;
            tree.settled = Some(settled);
        }
        Ok(tree.snapshot())
    }

    /// The files of `folder` (all with None, or a single file), sorted, with their stamps.
    pub fn files(&self, folder: Option<&str>) -> Result<(Vec<String>, Vec<Stamp>), String> {
        let snapshot = self.snapshot()?;
        Ok(snapshot[within(&snapshot, folder)]
            .iter()
            .map(|entry| (entry.path.clone(), entry.stamp))
            .unzip())
    }

    /// The files of `folder` without those `exclude` holds.
    pub fn entries_except(
        &self,
        folder: Option<&str>,
        exclude: &Arc<Excluded>,
    ) -> Result<Snapshot, String> {
        let mut tree = lock(&self.tree);
        let pending = self.settle();
        self.refresh(&mut tree, pending)?;
        let same = |asked: &Asked| matches!(asked, Asked::Except(of, less) if of.as_deref() == folder && Arc::ptr_eq(less, exclude));
        if let Some(kept) = tree.kept(same) {
            return Ok(kept);
        }
        let snapshot = tree.snapshot();
        let mut buffer = String::new();
        let left: Vec<Arc<Entry>> = snapshot[within(&snapshot, folder)]
            .iter()
            .filter(|entry| !exclude.contains(&entry.path, &mut buffer))
            .cloned()
            .collect();
        let left = Arc::new(Files::from(left));
        if !exclude.0.is_empty() {
            let asked = Asked::Except(folder.map(str::to_string), Arc::clone(exclude));
            tree.keep(asked, &left);
        }
        Ok(left)
    }

    /// The entry of each file of a list joined by NUL, in its order. A file the index does not
    /// hold (a tracked file the ignore rules leave out, such as a committed `Packages/`) has one
    /// too, stamped from the disk; one that is gone, a folder or a link has a size of -1, and a
    /// search asks the disk for it.
    pub fn entries_of(&self, files: &str) -> Result<Snapshot, String> {
        let mut tree = lock(&self.tree);
        let pending = self.settle();
        self.refresh(&mut tree, pending)?;
        if let Some(kept) = tree.kept(|asked| matches!(asked, Asked::Files(list) if list == files))
        {
            return Ok(kept);
        }
        let snapshot = tree.snapshot();
        // Both lists are sorted as a rule, so the next file is the next entry; the map has the
        // others.
        let mut at = 0;
        let listed: Vec<(&str, Option<Arc<Entry>>)> = files
            .split('\0')
            .filter(|file| !file.is_empty())
            .map(|file| {
                while snapshot.get(at).is_some_and(|entry| *entry.path < *file) {
                    at += 1;
                }
                let next = snapshot.get(at).filter(|entry| entry.path == file);
                (file, next.or_else(|| tree.files.get(file)).cloned())
            })
            .collect();
        // Listed under the lock: a change after the listing stays pending, so the next query
        // forgets what this one kept.
        let unlisted: BTreeSet<&str> = listed
            .iter()
            .filter(|(file, entry)| entry.is_none() && !tree.outside.contains_key(*file))
            .map(|(file, _)| parent_of(file))
            .filter(|folder| !tree.outside_dirs.contains(*folder))
            .collect();
        for folder in unlisted {
            tree.list_outside(&self.root, folder);
        }
        let entries: Vec<Arc<Entry>> = listed
            .into_iter()
            .map(|(file, entry)| {
                entry
                    .or_else(|| tree.outside.get(file).cloned())
                    .unwrap_or_else(|| {
                        let unread = Stamp {
                            size: -1.0,
                            mtime: 0.0,
                        };
                        Entry::new(file.to_string(), unread)
                    })
            })
            .collect();
        let entries = Arc::new(Files::from(entries));
        tree.keep(Asked::Files(files.to_string()), &entries);
        Ok(entries)
    }

    /// The files of `part` with a match, for an output in `mode` cut at `enough` bytes: past it, the
    /// search only looks which files match.
    pub fn search<'a>(
        &self,
        part: Part<'a>,
        pattern: &str,
        mode: Mode,
        enough: usize,
    ) -> Result<Matches<'a>, String> {
        search::search_part(&self.root, part, pattern, mode, enough)
    }

    /// Goes through the files that `search` finds, as `search::search_each` does.
    pub fn search_each<'a>(
        &self,
        part: Part<'a>,
        pattern: &str,
        mode: Mode,
        enough: usize,
        show: &mut dyn FnMut(Found<'a, '_>),
    ) -> Result<bool, String> {
        search::search_each(&self.root, part, pattern, mode, enough, show)
    }

    /// Reads every file now, so that the first search and the first map find all they need kept.
    pub fn warm(&self) -> Result<(), String> {
        let snapshot = self.snapshot()?;
        snapshot.par_iter().try_for_each(|entry| {
            search::with_text(&self.root, entry, |_| ())?;
            entry.outline(&self.root).map(|_| ())
        })
    }

    /// The import links of a snapshot of this index, kept until another one is asked for.
    pub fn graph(&self, snapshot: &Snapshot) -> Result<Arc<Graph>, String> {
        let last = lock(&self.graph).clone();
        let kept = match last {
            Some(graph) if Arc::ptr_eq(&graph.files, snapshot) => return Ok(graph),
            Some(graph) => graph.still(&self.root, snapshot),
            None => None,
        };
        // Not under the lock: the calls of a batch run on rayon's threads, and one that waits there
        // for its part of the work can take up another call, which wants the same lock.
        let graph = Arc::new(match kept {
            Some(graph) => graph,
            None => Graph::of(&self.root, snapshot)?,
        });
        *lock(&self.graph) = Some(Arc::clone(&graph));
        Ok(graph)
    }
}

/// Whether the file system takes two names that differ only in case for one file.
const FOLDS_CASE: bool = cfg!(any(windows, target_os = "macos"));

/// Writes `file` into `into` as git compares names: it ignores the case of ASCII letters only, so
/// a file whose accented letters changed case is another one to it.
fn fold_into(file: &str, into: &mut String) {
    into.clear();
    into.push_str(file);
    if FOLDS_CASE {
        into.make_ascii_lowercase();
    }
}

/// Files to leave out of a walk, compared as git compares names. Build it once
/// for a list that seldom changes (a checkout's tracked files) and keep it.
#[derive(Default)]
pub struct Excluded(HashSet<String>);

impl Excluded {
    pub fn new<'a>(files: impl IntoIterator<Item = &'a str>) -> Excluded {
        let mut buffer = String::new();
        Excluded(
            files
                .into_iter()
                .map(|file| {
                    fold_into(file, &mut buffer);
                    buffer.clone()
                })
                .collect(),
        )
    }

    /// Whether `file` is left out; `buffer` is scratch space a caller reuses across calls.
    pub fn contains(&self, file: &str, buffer: &mut String) -> bool {
        if self.0.is_empty() {
            return false;
        }
        fold_into(file, buffer);
        self.0.contains(buffer.as_str())
    }
}

type Kept = HashMap<(String, Rules), (Arc<Index>, Instant)>;

fn indexes() -> MutexGuard<'static, Kept> {
    static INDEXES: OnceLock<Mutex<Kept>> = OnceLock::new();
    lock(INDEXES.get_or_init(Mutex::default))
}

/// The index of `root` this process keeps, when one is open.
pub fn existing(root: &Path, rules: Rules) -> Option<Arc<Index>> {
    indexes()
        .get(&(comparable(root), rules))
        .map(|(index, _)| Arc::clone(index))
}

/// Whether an index of `root` is open that sees on its own when the folder goes, so that nobody has to
/// ask the system for it before each question.
pub fn watches(root: &Path, rules: Rules) -> bool {
    existing(root, rules).is_some_and(|index| index.has_watch())
}

/// The indexes open now: the root, the files and the bytes of text each holds, where a text that two
/// of them share counts for both. An index that is at work is told as empty, not waited for.
pub fn open_roots() -> Vec<(PathBuf, usize, usize)> {
    let open: Vec<Arc<Index>> = indexes()
        .values()
        .map(|(index, _)| Arc::clone(index))
        .collect();
    open.iter()
        .map(|index| {
            let snapshot = index
                .tree
                .try_lock()
                .map(|tree| tree.snapshot.clone().unwrap_or_default())
                .unwrap_or_default();
            let bytes = snapshot.iter().map(|entry| entry.held_bytes()).sum();
            (index.root.clone(), snapshot.len(), bytes)
        })
        .collect()
}

/// The index of `root` this process keeps, opened at its first use.
pub fn shared(root: &Path, rules: Rules) -> Arc<Index> {
    let mut indexes = indexes();
    let key = (comparable(root), rules);
    if let Some((index, used)) = indexes.get_mut(&key) {
        // A `.git` file that was written again (`git worktree move`, a worktree made anew at the
        // same place) can lead to another folder than the one that is watched. So can the first
        // one in a folder that had none.
        if index.dot_git == dot_git(root) {
            *used = Instant::now();
            return Arc::clone(index);
        }
        indexes.remove(&key);
    }
    if indexes.len() >= MAX_INDEXES {
        if let Some(oldest) = indexes
            .iter()
            .min_by_key(|(_, (_, used))| *used)
            .map(|(key, _)| key.clone())
        {
            indexes.remove(&oldest);
        }
    }
    let index = Arc::new(Index::open(root, rules));
    indexes.insert(key, (Arc::clone(&index), Instant::now()));
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::RemoveKind;
    use std::fs;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let root = std::env::temp_dir()
                .join(format!("tessel-search-index-{name}-{}", std::process::id()));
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

    fn by_cookies(root: &Path, rules: Rules) -> Index {
        Index::watched_by(root, rules, |_, _| None)
    }

    /// With a watch of its own where the folder can have one, and as elsewhere.
    const WAYS: [fn(&Path, Rules) -> Index; 2] = [Index::open, by_cookies];

    /// The index of a folder that can have no watch of its own: its queries write cookies.
    fn without_watch(folder: &Folder) -> Index {
        let index = by_cookies(&folder.0, Rules::Any);
        assert!(index.watch.is_none() && lock(&index.watcher).is_some());
        index
    }

    fn listed(index: &Index, folder: Option<&str>) -> Vec<String> {
        index.files(folder).expect("files").0
    }

    fn sizes(index: &Index, files: &str) -> Vec<f64> {
        let entries = index.entries_of(files).expect("entries");
        entries.iter().map(|entry| entry.stamp.size).collect()
    }

    fn fresh(folder: &Folder) -> Vec<String> {
        let mut paths = walk::walk(&folder.0, None, Rules::Any, Depth::Deep)
            .expect("walk")
            .paths;
        paths.sort();
        paths
    }

    #[test]
    fn the_index_follows_every_change_as_a_fresh_walk_sees_it() {
        let folder = Folder::new("follow");
        folder.write(".gitignore", "out/\n*.log\n");
        folder.write("src/a.rs", "fn a() {}\n");
        folder.write("src/deep/b.rs", "fn b() {}\n");
        folder.write("out/x.js", "x\n");
        let index = Index::open(&folder.0, Rules::Any);
        assert!(index.watch_error().is_none());
        assert_eq!(listed(&index, None), fresh(&folder));

        // A new file, a changed file, an ignored file, a file in an ignored folder.
        folder.write("src/c.rs", "fn c() {}\n");
        folder.write("src/a.rs", "fn renamed() {}\n");
        folder.write("src/run.log", "log\n");
        folder.write("out/y.js", "y\n");
        assert_eq!(listed(&index, None), fresh(&folder));
        let matching = |pattern: &str| {
            let files = index.snapshot().expect("files");
            let found = index
                .search(Part::from(&*files), pattern, Mode::Files, usize::MAX)
                .expect("search");
            found
                .files
                .into_iter()
                .map(|(entry, _)| entry.path.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(matching("renamed"), vec!["src/a.rs"]);
        // The same size in the same moment: the watcher's report alone tells the text is new.
        folder.write("src/a.rs", "fn remaned() {}\n");
        assert!(matching("renamed").is_empty());
        assert_eq!(matching("remaned"), vec!["src/a.rs"]);

        // A folder moved in whole, a deleted folder, a new folder with files.
        let outside =
            std::env::temp_dir().join(format!("tessel-search-moved-{}", std::process::id()));
        let _ = fs::remove_dir_all(&outside);
        fs::create_dir_all(outside.join("inner")).expect("folder");
        fs::write(outside.join("inner/m.py"), "def m(): pass\n").expect("file");
        fs::rename(&outside, folder.0.join("src/moved")).expect("move");
        fs::remove_dir_all(folder.0.join("src/deep")).expect("remove");
        folder.write("lib/new/n.go", "package n\n");
        assert_eq!(listed(&index, None), fresh(&folder));
        assert_eq!(
            listed(&index, Some("src/moved")),
            vec!["src/moved/inner/m.py"]
        );
        assert_eq!(listed(&index, Some("src/c.rs")), vec!["src/c.rs"]);

        // A changed ignore file: what it ignored before now shows.
        folder.write(".gitignore", "*.log\n");
        assert_eq!(listed(&index, None), fresh(&folder));
        assert!(listed(&index, None).contains(&"out/y.js".to_string()));
    }

    #[test]
    fn the_change_count_moves_only_when_the_folder_changes() {
        let folder = Folder::new("changes");
        folder.write(".gitignore", "Packages/\n");
        folder.write(".git/HEAD", "ref: refs/heads/main\n");
        folder.write("src/a.rs", "fn a() {}\n");
        folder.write("Packages/p.lua", "return 1\n");
        let index = Index::open(&folder.0, Rules::Git);
        let first = index.changes().expect("count");
        assert_eq!(index.changes().expect("count"), first, "nothing changed");

        folder.write("Packages/p.lua", "return 2\n");
        let ignored = index.changes().expect("count");
        assert!(
            ignored > first,
            "a file the ignore rules leave out still counts"
        );

        folder.write(".git/index.lock", "");
        fs::remove_file(folder.0.join(".git/index.lock")).expect("remove");
        folder.write(".git/objects/ab/cdef", "x");
        assert_eq!(
            index.changes().expect("count"),
            ignored,
            "a lock file and a new object do not"
        );

        folder.write(".git/HEAD", "ref: refs/heads/other\n");
        let head = index.changes().expect("count");
        assert!(head > ignored, "a new HEAD does");
        folder.write("src/a.rs", "fn b() {}\n");
        assert!(
            index.changes().expect("count") > head,
            "a changed file does"
        );
    }

    /// A checkout and a worktree of it, as `git worktree add` lays them out.
    fn linked(name: &str) -> (Folder, Folder) {
        let main = Folder::new(name);
        main.write(".git/HEAD", "ref: refs/heads/main\n");
        main.write(".git/refs/heads/main", "1\n");
        main.write(".git/worktrees/x/HEAD", "ref: refs/heads/x\n");
        main.write(".git/worktrees/x/commondir", "../..\n");
        main.write(".git/worktrees/y/HEAD", "ref: refs/heads/y\n");
        let tree = Folder::new(&format!("{name}-linked"));
        let own = main.0.join(".git/worktrees/x");
        tree.write(".git", &format!("gitdir: {}\n", own.display()));
        tree.write("a.txt", "a\n");
        (main, tree)
    }

    #[test]
    fn a_worktree_counts_the_changes_of_its_own_git_folder_and_of_the_common_one() {
        let (main, tree) = linked("linked");
        let index = Index::open(&tree.0, Rules::Git);
        let mut last = index.counts().expect("counts");
        assert_eq!(index.counts().expect("counts"), last, "nothing changed");
        let mut moved = |what: &str, all: bool, refs: bool| {
            let now = index.counts().expect("counts");
            assert_eq!((now.0 > last.0, now.1 > last.1), (all, refs), "{what}");
            last = now;
        };
        main.write(".git/refs/heads/x", "2\n");
        moved("a ref of the common folder", true, true);
        main.write(".git/packed-refs", "3\n");
        moved("packed refs", true, true);
        main.write(".git/worktrees/x/HEAD", "ref: refs/heads/z\n");
        moved("its own HEAD", true, true);
        main.write(".git/worktrees/x/index", "i\n");
        moved("its own index", true, false);
        main.write(".git/info/exclude", "*.log\n");
        moved("the shared ignore rules", true, true);
        tree.write("a.txt", "b\n");
        moved("a file", true, false);
        main.write(".git/index", "i\n");
        moved("the index of the main checkout", false, false);
        main.write(".git/worktrees/y/index", "i\n");
        moved("the index of another worktree", false, false);
        main.write(".git/worktrees/x/index.lock", "");
        fs::remove_file(main.0.join(".git/worktrees/x/index.lock")).expect("remove");
        main.write(".git/objects/ab/cdef", "x");
        moved("a lock and an object", false, false);
        main.write("b.txt", "b\n");
        moved("a file of the main checkout", false, false);
        fs::rename(
            main.0.join(".git/worktrees/y"),
            main.0.join(".git/worktrees/w"),
        )
        .expect("rename");
        moved("another worktree is moved", true, true);
    }

    #[test]
    fn a_worktree_whose_git_file_names_another_folder_is_opened_again() {
        let (main, tree) = linked("repointed");
        let before = shared(&tree.0, Rules::Git);
        let first = before.changes().expect("count");
        assert!(Arc::ptr_eq(&before, &shared(&tree.0, Rules::Git)));
        main.write(".git/worktrees/y/commondir", "../..\n");
        let own = main.0.join(".git/worktrees/y");
        tree.write(".git", &format!("gitdir: {}\n", own.display()));
        let after = shared(&tree.0, Rules::Git);
        assert!(!Arc::ptr_eq(&before, &after));
        let second = after.changes().expect("count");
        assert!(second > first);
        main.write(".git/worktrees/y/index", "i\n");
        assert!(after.changes().expect("count") > second, "its index now");
    }

    #[test]
    fn a_worktree_whose_git_folder_is_gone_counts_on_every_call() {
        let (main, tree) = linked("gone");
        fs::remove_dir_all(main.0.join(".git")).expect("remove");
        let index = Index::open(&tree.0, Rules::Any);
        let first = index.changes().expect("count");
        assert!(index.changes().expect("count") > first);
    }

    #[test]
    fn a_worktree_is_current_on_every_query_and_shows_git_no_file_of_ours() {
        for open in WAYS {
            let (main, tree) = linked("linked-burst");
            let index = open(&tree.0, Rules::Git);
            let mut last = index.changes().expect("count");
            let seen = Mutex::new(Vec::new());
            let done = std::sync::atomic::AtomicBool::new(false);
            std::thread::scope(|scope| {
                // What a `git status` that runs at the same time could list.
                scope.spawn(|| {
                    while !done.load(Ordering::Relaxed) {
                        for entry in fs::read_dir(&tree.0).expect("dir").flatten() {
                            let is_file = entry.file_type().is_ok_and(|kind| kind.is_file());
                            let name = entry.file_name().to_string_lossy().into_owned();
                            if is_file && name.starts_with(COOKIE_PREFIX) {
                                lock(&seen).push(name);
                            }
                        }
                    }
                });
                for n in 0..200 {
                    if n % 2 == 0 {
                        main.write(".git/refs/heads/x", &format!("{n}\n"));
                    } else {
                        tree.write("a.txt", &format!("{n}\n"));
                    }
                    let now = index.changes().expect("count");
                    assert!(now > last, "change {n}");
                    last = now;
                }
                done.store(true, Ordering::Relaxed);
            });
            assert!(lock(&seen).is_empty(), "{:?}", lock(&seen));
            drop(index);
            assert_eq!(fs::read_dir(&tree.0).expect("dir").count(), 2);
        }
    }

    #[test]
    fn a_folder_that_becomes_a_worktree_is_opened_again() {
        let (main, tree) = linked("late");
        let text = fs::read_to_string(tree.0.join(".git")).expect("read");
        fs::remove_file(tree.0.join(".git")).expect("remove");
        // No checkout yet, which is an error, and the index stays open.
        assert!(shared(&tree.0, Rules::Git).changes().is_err());
        tree.write(".git", &text);
        let first = shared(&tree.0, Rules::Git).changes().expect("count");
        main.write(".git/worktrees/x/index", "i\n");
        let now = shared(&tree.0, Rules::Git).changes().expect("count");
        assert!(now > first, "its index is in the other folder");
    }

    #[test]
    fn a_nested_git_file_that_comes_or_goes_is_counted() {
        for open in WAYS {
            let folder = Folder::new("nested-git-file");
            folder.write(".git/HEAD", "ref: refs/heads/main\n");
            folder.write("in/a.txt", "a\n");
            folder.write("in/.git", "gitdir: ../elsewhere\n");
            let index = open(&folder.0, Rules::Git);
            let first = index.changes().expect("count");
            fs::remove_file(folder.0.join("in/.git")).expect("remove");
            let gone = index.changes().expect("count");
            assert!(gone > first, "gone");
            folder.write("in/.git", "gitdir: ../elsewhere\n");
            assert!(index.changes().expect("count") > gone, "back");
        }
    }

    fn run_git(folder: &Path, args: &[&str]) {
        let run = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "core.autocrlf=false", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(folder)
            .output()
            .expect("git runs");
        let said = String::from_utf8_lossy(&run.stderr).into_owned();
        assert!(run.status.success(), "git {args:?}: {said}");
    }

    #[test]
    fn a_write_to_a_file_that_stays_open_is_counted() {
        for open in WAYS {
            use std::io::{Seek, SeekFrom, Write};
            let main = Folder::new("held");
            let nested = format!("in/{}/{}/b.txt", "long".repeat(40), "name".repeat(40));
            main.write("a.txt", "1234\n");
            main.write(&nested, "1234\n");
            run_git(&main.0, &["init", "-q"]);
            run_git(&main.0, &["config", "core.longpaths", "true"]);
            run_git(&main.0, &["add", "."]);
            run_git(&main.0, &["commit", "-qm", "a"]);
            let tree = Folder::new("held-tree");
            fs::remove_dir_all(&tree.0).expect("remove");
            let place = tree.0.display().to_string();
            run_git(&main.0, &["worktree", "add", "-q", &place]);
            for version in ["2", "4"] {
                for root in [&main.0, &tree.0] {
                    run_git(root, &["update-index", "--index-version", version]);
                    let index = open(root, Rules::Git);
                    for file in ["a.txt", &nested] {
                        // The long form of the path, for the name of more than 260 characters.
                        let long = fs::canonicalize(root).expect("root");
                        let file = long.join(file.replace('/', std::path::MAIN_SEPARATOR_STR));
                        let mut open = OpenOptions::new().write(true).open(file).expect("open");
                        // Past the write before, which the next look counts once more.
                        std::thread::sleep(Duration::from_millis(100));
                        index.counts_of_files().expect("count");
                        let mut last = index.counts_of_files().expect("count");
                        assert_eq!(
                            index.counts_of_files().expect("count"),
                            last,
                            "nothing written"
                        );
                        for _ in 0..3 {
                            open.seek(SeekFrom::Start(0)).expect("seek");
                            open.write_all(b"4321\n").expect("write");
                            let now = index.counts_of_files().expect("count");
                            assert!(now.0 > last.0 && now.1 == last.1, "version {version}");
                            last = now;
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_checkout_whose_index_does_not_name_every_file_moves_the_count() {
        let folder = Folder::new("split");
        for n in 0..40 {
            folder.write(&format!("{n}.txt"), "a\n");
        }
        run_git(&folder.0, &["init", "-q"]);
        run_git(&folder.0, &["add", "."]);
        run_git(&folder.0, &["update-index", "--split-index"]);
        let index = Index::open(&folder.0, Rules::Git);
        let first = index.counts_of_files().expect("count").0;
        // Elsewhere the watcher reports each write when it is made.
        assert_eq!(
            index.counts_of_files().expect("count").0 > first,
            cfg!(windows)
        );
        run_git(&folder.0, &["update-index", "--no-split-index"]);
        let whole = index.counts_of_files().expect("count");
        assert_eq!(index.counts_of_files().expect("count"), whole);
    }

    #[test]
    fn a_worktree_loses_the_marks_a_killed_process_left() {
        for open in WAYS {
            let (_main, tree) = linked("old-marks");
            let old = tree.0.join(format!("{COOKIE_PREFIX}1-2r"));
            fs::create_dir(&old).expect("create");
            let index = open(&tree.0, Rules::Git);
            assert!(!old.exists());
            let first = index.changes().expect("count");
            assert_eq!(index.changes().expect("count"), first);
        }
    }

    #[test]
    fn a_worktree_has_a_watch_of_its_own_where_its_checkout_has_one() {
        let (main, tree) = linked("linked-watch");
        let has = |folder: &Folder| Index::open(&folder.0, Rules::Git).has_watch();
        assert_eq!(has(&tree), has(&main));
    }

    #[test]
    fn a_checkout_does_not_count_the_index_of_a_worktree() {
        for open in WAYS {
            let (main, _tree) = linked("main-of-linked");
            let index = open(&main.0, Rules::Git);
            let first = index.counts().expect("counts");
            main.write(".git/worktrees/x/index", "i\n");
            assert_eq!(index.counts().expect("counts"), first);
            main.write(".git/worktrees/x/HEAD", "ref: refs/heads/z\n");
            let head = index.counts().expect("counts");
            assert!(head.0 > first.0 && head.1 > first.1);
            main.write(".git/index", "i\n");
            let own = index.counts().expect("counts");
            assert!(own.0 > head.0 && own.1 == head.1);
        }
    }

    #[test]
    fn the_index_names_what_changed_past_a_count() {
        for open in WAYS {
            let folder = Folder::new("named");
            folder.write(".git/HEAD", "ref: refs/heads/main\n");
            folder.write("src/a.rs", "fn a() {}\n");
            let index = open(&folder.0, Rules::Git);
            let first = index.changes().expect("count");
            assert_eq!(index.changed_since(first), Ok((first, Some(Vec::new()))));
            assert_eq!(
                index.changed_since(1).expect("changes").1,
                None,
                "nothing is known from before the index"
            );

            folder.write("src/a.rs", "fn b() {}\n");
            folder.write(".git/HEAD", "ref: refs/heads/other\n");
            let (second, changed) = index.changed_since(first).expect("changes");
            let changed = changed.expect("each change");
            let of = |changes: &[Change], path: &str| {
                let found = changes.iter().find(|change| change.path == path);
                found.map(|change| change.made)
            };
            assert_eq!(of(&changed, "src/a.rs"), Some(false));
            assert_eq!(of(&changed, ".git/HEAD"), Some(false));

            fs::rename(folder.0.join("src"), folder.0.join("lib")).expect("rename");
            let (third, changed) = index.changed_since(second).expect("changes");
            let changed = changed.expect("each change");
            assert_eq!(of(&changed, "src"), Some(true));
            assert_eq!(of(&changed, "lib"), Some(true));
            assert_eq!(of(&changed, "src/a.rs"), None, "an earlier change");

            for at in 0..MAX_RECENT {
                folder.write(&format!("many/{at}.txt"), "x\n");
            }
            let (last, changed) = index.changed_since(third).expect("changes");
            assert!(last > third);
            assert_eq!(changed, None, "more than it keeps");
            assert_eq!(index.changed_since(last), Ok((last, Some(Vec::new()))));
        }
    }

    #[test]
    fn a_folder_opened_again_never_counts_from_a_count_it_had() {
        let folder = Folder::new("reopened");
        folder.write("a.rs", "fn a() {}\n");
        let index = Index::open(&folder.0, Rules::Any);
        index.changes().expect("count");
        folder.write("a.rs", "fn b() {}\n");
        let last = index.changes().expect("count");
        drop(index);
        let again = Index::open(&folder.0, Rules::Any);
        assert!(again.changes().expect("count") > last);
    }

    #[test]
    fn many_quick_changes_end_as_a_fresh_walk() {
        for open in WAYS {
            let folder = Folder::new("burst");
            folder.write("keep.txt", "k\n");
            let index = open(&folder.0, Rules::Any);
            assert_eq!(listed(&index, None), fresh(&folder));
            for round in 0..20 {
                folder.write(&format!("d{}/f{round}.txt", round % 4), "x\n");
                if round % 3 == 0 {
                    let _ = fs::remove_dir_all(folder.0.join(format!("d{}", (round + 1) % 4)));
                }
                assert_eq!(listed(&index, None), fresh(&folder), "round {round}");
            }
        }
    }

    #[test]
    fn many_files_that_change_at_once_are_put_in_their_places_in_no_time() {
        const FILES: usize = 60_000;
        let stamp = Stamp {
            size: 1.0,
            mtime: 0.0,
        };
        let entry = |n: usize| Entry::new(format!("{n}.txt"), stamp);
        let mut files = Files::from(Vec::from_iter((0..FILES).map(entry)));
        let postings = Postings::of(&[]);
        for at in (0..FILES).step_by(2) {
            files[at].doc.get_or_init(|| Doc::Binary);
        }
        assert_eq!(files.listed(&postings).texts[..2], [BINARY, UNLISTED]);
        let new = Vec::from_iter((0..FILES).map(entry));
        let started = Instant::now();
        for (at, entry) in new.into_iter().enumerate() {
            files.replace(at, entry);
        }
        // 43 s where each looks through all those before it.
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
        assert_eq!(files.listed(&postings).texts[..2], [UNLISTED, UNLISTED]);
        // One file again and again, with no search between.
        for _ in 0..3 * FILES {
            files.replace(0, entry(0));
        }
        let unread = lock(&files.listed).as_ref().map(|kept| kept.unread.len());
        assert!(unread.expect("a list") <= 2 * FILES);
        files[0].doc.get_or_init(|| Doc::Binary);
        assert_eq!(files.listed(&postings).texts[..2], [BINARY, UNLISTED]);
    }

    #[test]
    fn an_edit_changes_one_entry_of_the_kept_list_and_no_list_someone_reads() {
        let folder = Folder::new("one-entry");
        for name in ["a.txt", "b.txt", "c.txt"] {
            folder.write(name, "x\n");
        }
        let index = Index::open(&folder.0, Rules::Any);
        let names = |files: &Snapshot| {
            Vec::from_iter((0..files.len()).map(|at| files.names().get(at).to_string()))
        };
        let first = index.snapshot().expect("files");
        assert_eq!(names(&first), ["a.txt", "b.txt", "c.txt"]);
        let others = [0, 2].map(|at| Arc::clone(&first[at]));
        drop(first);
        assert!(keeps_its_list(&index, || folder.write("b.txt", "longer\n")));
        let second = index.snapshot().expect("files");
        assert_eq!(second[1].stamp.size, 7.0);
        assert!(Arc::ptr_eq(&second[0], &others[0]) && Arc::ptr_eq(&second[2], &others[1]));

        folder.write("b.txt", "longest\n");
        let third = index.snapshot().expect("files");
        assert_eq!((second[1].stamp.size, third[1].stamp.size), (7.0, 8.0));
        folder.write("bb.txt", "new\n");
        assert_eq!(names(&third), ["a.txt", "b.txt", "c.txt"]);
        let more = index.snapshot().expect("files");
        assert_eq!(names(&more), ["a.txt", "b.txt", "bb.txt", "c.txt"]);
    }

    #[test]
    fn a_search_through_posting_lists_sees_every_change_made_before_it() {
        let folder = Folder::new("postings");
        let words = ["qzalpha", "qzbravo", "qzcharlie", "other text"];
        let mut seed = 7u32;
        let mut random = move |below: usize| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as usize % below
        };
        // What the folder holds, as this test wrote it.
        let mut texts = BTreeMap::new();
        for n in 0..200 {
            let (file, text) = (
                format!("d{}/f{n}.txt", n % 7),
                format!("{}\n", words[random(4)]),
            );
            folder.write(&file, &text);
            texts.insert(file, text);
        }
        let index = Index::open(&folder.0, Rules::Any);
        index.warm().expect("warm");
        crate::texts::build();
        let done = AtomicU64::new(0);
        std::thread::scope(|scope| {
            // The lists change under the questions, at any moment of one.
            scope.spawn(|| {
                let started = Instant::now();
                while done.load(Ordering::Relaxed) == 0 && started.elapsed().as_secs() < 60 {
                    crate::texts::build();
                    std::thread::sleep(Duration::from_millis(20));
                }
            });
            for round in 0..100 {
                let n = random(300);
                let file = format!("d{}/f{n}.txt", n % 7);
                if random(4) == 0 {
                    let _ = fs::remove_file(folder.0.join(&file));
                    texts.remove(&file);
                } else {
                    let text = format!("{}\n{}\n", words[random(4)], words[random(4)]);
                    folder.write(&file, &text);
                    texts.insert(file, text);
                }
                let files = index.snapshot().expect("files");
                for pattern in ["qzalpha", "qz(bravo|charlie)", "[xz]", "zzzz"] {
                    let found = index
                        .search((&*files).into(), pattern, Mode::Count, usize::MAX)
                        .expect("search");
                    let found: Vec<(&str, usize)> = (found.files.iter())
                        .map(|(entry, matched)| (entry.path.as_str(), matched.count()))
                        .collect();
                    let regex = search::compile(pattern).expect("pattern");
                    let matches = |line: &&str| regex.is_match(line.as_bytes()).expect("match");
                    let held: Vec<(&str, usize)> = (texts.iter())
                        .map(|(file, text)| (file.as_str(), text.lines().filter(matches).count()))
                        .filter(|(_, count)| *count > 0)
                        .collect();
                    assert_eq!(found, held, "{pattern} in round {round}");
                }
            }
            done.store(1, Ordering::Relaxed);
        });
    }

    #[test]
    fn a_file_read_after_the_first_search_of_its_list_gets_its_place_in_the_posting_lists() {
        let text = b"a text the lists have before its second folder is read\n";
        let Ok(kept) = crate::texts::keep(text.to_vec()) else {
            panic!("not held");
        };
        let started = Instant::now();
        loop {
            crate::texts::build();
            let postings = crate::texts::postings().expect("built");
            let stamp = Stamp {
                size: text.len() as f64,
                mtime: 0.0,
            };
            let files = Files::from(vec![Entry::new("a.txt".to_string(), stamp)]);
            assert_eq!(files.listed(&postings).texts, [UNLISTED]);
            files[0].doc.get_or_init(|| Doc::Held(Arc::clone(&kept)));
            // Another test can have made newer lists meanwhile.
            if files.listed(&postings).texts[0] != UNLISTED {
                break;
            }
            assert!(started.elapsed().as_secs() < 10, "never listed");
        }
    }

    #[test]
    fn two_folders_share_a_text_until_one_of_them_changes_it() {
        let folders = ["share-a", "share-b"].map(Folder::new);
        let index = folders.each_ref().map(|folder| {
            folder.write("same.txt", "the same text in both\n");
            Index::open(&folder.0, Rules::Any)
        });
        let text = |at: usize| {
            index[at].warm().expect("warm");
            let files = index[at].snapshot().expect("files");
            match files[0].doc.get() {
                Some(Doc::Held(kept)) => Arc::clone(kept),
                _ => panic!("not held"),
            }
        };
        assert!(Arc::ptr_eq(&text(0), &text(1)));
        folders[1].write("same.txt", "the other text in one\n");
        assert_eq!(*text(0).bytes, *b"the same text in both\n");
        assert_eq!(*text(1).bytes, *b"the other text in one\n");
    }

    #[test]
    fn a_walk_less_some_files_and_their_stamps_come_from_the_index() {
        let folder = Folder::new("except");
        folder.write("src/a.rs", "a\n");
        folder.write("src/B.rs", "bb\n");
        folder.write("src/c.rs", "ccc\n");
        let index = Index::open(&folder.0, Rules::Any);
        let exclude = Arc::new(Excluded::new(["src/a.rs", "src/b.rs"]));
        let left = || {
            let left = index.entries_except(Some("src"), &exclude).expect("walk");
            left.iter()
                .map(|entry| entry.path.clone())
                .collect::<Vec<_>>()
        };
        let expected: Vec<&str> = if FOLDS_CASE {
            vec!["src/c.rs"]
        } else {
            vec!["src/B.rs", "src/c.rs"]
        };
        assert_eq!(left(), expected);
        // In the order asked, sorted or not.
        assert_eq!(sizes(&index, "src/c.rs\0src/none.rs"), vec![4.0, -1.0]);
        assert_eq!(
            sizes(&index, "src/c.rs\0src/a.rs\0src/B.rs"),
            vec![4.0, 2.0, 3.0]
        );
        // A list kept from before follows each change.
        folder.write("src/c.rs", "ccccc\n");
        folder.write("src/none.rs", "n\n");
        assert_eq!(sizes(&index, "src/c.rs\0src/none.rs"), vec![6.0, 2.0]);
        assert_eq!(left().len(), expected.len() + 1);
        fs::remove_file(folder.0.join("src/c.rs")).expect("remove");
        assert_eq!(sizes(&index, "src/c.rs\0src/none.rs"), vec![-1.0, 2.0]);
        assert_eq!(left().len(), expected.len());
    }

    #[test]
    fn a_name_with_a_large_accented_letter_keeps_its_case() {
        let folder = Folder::new("accents-case");
        folder.write("a.txt", "a\n");
        let index = Index::open(&folder.0, Rules::Any);
        assert_eq!(listed(&index, None), ["a.txt"]);
        folder.write("Área/AÇÃO É.TXT", "1\n");
        assert_eq!(listed(&index, None), ["a.txt", "Área/AÇÃO É.TXT"]);
        folder.write("Área/AÇÃO É.TXT", "333\n");
        assert_eq!(listed(&index, None), ["a.txt", "Área/AÇÃO É.TXT"]);
        assert_eq!(sizes(&index, "Área/AÇÃO É.TXT"), vec![4.0]);
        let of = |name: &str| folder.0.join("Área").join(name);
        fs::rename(of("AÇÃO É.TXT"), of("ação é.txt")).expect("rename");
        assert_eq!(listed(&index, None), ["a.txt", "Área/ação é.txt"]);
        fs::rename(of("ação é.txt"), of("AÇÃO É.TXT")).expect("rename back");
        assert_eq!(listed(&index, None), ["a.txt", "Área/AÇÃO É.TXT"]);
        fs::remove_file(of("AÇÃO É.TXT")).expect("remove");
        assert_eq!(listed(&index, None), ["a.txt"]);
    }

    #[test]
    fn a_walk_leaves_out_what_git_takes_for_one_file() {
        let left_out = |tracked: &str, walked: &str| {
            Excluded::new([tracked]).contains(walked, &mut String::new())
        };
        assert_eq!(left_out("é/b c.txt", "é/B C.TXT"), FOLDS_CASE);
        // git compares only the letters of ASCII without case, so to git these are two files.
        assert!(!left_out("ação é.txt", "AÇÃO É.TXT"));
    }

    #[test]
    fn a_file_the_index_ignores_is_stamped_from_the_disk() {
        let folder = Folder::new("ignored");
        folder.write(".gitignore", "Packages/\n");
        folder.write("Packages/p.lua", "five\n");
        folder.write("src/a.rs", "a\n");
        let index = Index::open(&folder.0, Rules::Any);
        assert!(!listed(&index, None).contains(&"Packages/p.lua".to_string()));
        // A real stamp lets the text kept of the file serve the next search; a folder is no file.
        assert_eq!(sizes(&index, "Packages/p.lua\0Packages"), vec![5.0, -1.0]);
        let text_of = |pattern: &str| {
            let entries = index.entries_of("Packages/p.lua\0src/a.rs").expect("list");
            let found = index.search(Part::from(&*entries), pattern, Mode::Files, usize::MAX);
            found.expect("search").files.len()
        };
        assert_eq!((text_of("five"), text_of("a")), (1, 1));

        // The kept listing follows a change, a new file and a removed one, as the watcher reports them.
        folder.write("Packages/p.lua", "eleven\n");
        folder.write("Packages/q.lua", "q\n");
        assert_eq!(
            sizes(&index, "Packages/p.lua\0Packages/q.lua"),
            vec![7.0, 2.0]
        );
        assert_eq!((text_of("five"), text_of("eleven")), (0, 1));
        // The same size in the same moment is still another text.
        folder.write("Packages/p.lua", "twelve\n");
        assert_eq!((text_of("eleven"), text_of("twelve")), (0, 1));
        fs::remove_file(folder.0.join("Packages/q.lua")).expect("remove");
        assert_eq!(sizes(&index, "Packages/q.lua"), vec![-1.0]);
        assert_eq!(sizes(&index, ""), Vec::<f64>::new());
    }

    /// Whether the list of the files is still the same one after a change. Tried again: on a busy PC
    /// the watcher can tell of a change too late, and the index then walks the folder for a new list.
    fn keeps_its_list(index: &Index, change: impl Fn()) -> bool {
        let list = || {
            let files = index.snapshot().expect("files");
            files.names();
            // Held, so that no other list can have its place in memory.
            let names = files.names.get().cloned().expect("names");
            (Arc::as_ptr(&files), names)
        };
        (0..5).any(|_| {
            let before = list();
            change();
            let after = list();
            before.0 == after.0 && Arc::ptr_eq(&before.1, &after.1)
        })
    }

    /// The files whose text holds a word.
    fn holding(index: &Index, word: &str) -> Vec<String> {
        let files = index.snapshot().expect("files");
        let found = index.search(Part::from(&*files), word, Mode::Files, usize::MAX);
        let found = found.expect("search").files.into_iter();
        found.map(|(entry, _)| entry.path.clone()).collect()
    }

    /// Writes a file with the time of another one.
    fn write_as_old_as(folder: &Folder, file: &str, text: &str, other: &str) {
        let time = fs::metadata(folder.0.join(other)).and_then(|meta| meta.modified());
        folder.write(file, text);
        let written = OpenOptions::new().write(true).open(folder.0.join(file));
        written
            .and_then(|written| written.set_modified(time?))
            .expect("time");
    }

    #[test]
    fn a_folder_that_takes_the_place_of_another_is_read_again() {
        let folder = Folder::new("swap");
        folder.write("dist/in/a.txt", "old word\n");
        folder.write("dist/gone.txt", "old word\n");
        let index = Index::open(&folder.0, Rules::Any);
        assert_eq!(holding(&index, "old").len(), 2);
        for (round, old, new) in [(1, "old", "new"), (2, "new", "odd"), (3, "odd", "own")] {
            write_as_old_as(
                &folder,
                "next/in/a.txt",
                &format!("{new} word\n"),
                "dist/in/a.txt",
            );
            folder.write(&format!("next/b{round}.txt"), &format!("{new} word\n"));
            assert_eq!(holding(&index, new).len(), 2);
            // As a build does it: the old folder moves away or is removed, and the new one moves in.
            if round == 2 {
                fs::remove_dir_all(folder.0.join("dist")).expect("remove");
            } else {
                let away = folder.0.join(format!("prev{round}"));
                fs::rename(folder.0.join("dist"), away).expect("rename");
            }
            fs::rename(folder.0.join("next"), folder.0.join("dist")).expect("rename");
            let told = holding(&index, new);
            assert_eq!(told, [format!("dist/b{round}.txt"), "dist/in/a.txt".into()]);
            assert!(!holding(&index, old)
                .iter()
                .any(|file| file.starts_with("dist/")));
            assert_eq!(listed(&index, None), fresh(&folder));
        }
    }

    #[test]
    fn a_name_that_was_left_out_is_looked_at_again_when_something_is_made_there() {
        let folder = Folder::new("left-out");
        folder.write(".gitignore", "build/\n*.log\n");
        folder.write("build/x.txt", "word\n");
        folder.write("src/run.log", "word\n");
        let index = Index::open(&folder.0, Rules::Any);
        assert_eq!(listed(&index, None), [".gitignore"]);
        // Both are seen to be left out.
        folder.write("build/y.txt", "word\n");
        folder.write("src/run.log", "word word\n");
        assert!(holding(&index, "word").is_empty());
        let left_out = || {
            let mut left_out: Vec<String> = lock(&index.tree).ignored.keys().cloned().collect();
            left_out.sort();
            left_out
        };
        assert_eq!(left_out(), ["build", "src/run.log"]);

        fs::remove_dir_all(folder.0.join("build")).expect("remove");
        assert!(holding(&index, "word").is_empty());
        folder.write("build", "word\n");
        assert_eq!(holding(&index, "word"), ["build"]);
        // Another file of a name that is left out changes nothing: no folder is walked for it.
        assert!(keeps_its_list(&index, || {
            fs::remove_file(folder.0.join("src/run.log")).expect("remove");
            folder.write("src/run.log", "word\n");
        }));
        assert_eq!(left_out(), ["src/run.log"]);
        // A folder of that name is left out by the same rule, and a file by none.
        fs::rename(folder.0.join("src/run.log"), folder.0.join("src/run")).expect("rename");
        assert_eq!(holding(&index, "word"), ["build", "src/run"]);
        folder.write("src/run.log/in.txt", "word\n");
        assert_eq!(holding(&index, "word"), ["build", "src/run"]);
        assert_eq!(listed(&index, None), fresh(&folder));
    }

    #[test]
    fn a_name_that_comes_and_goes_while_a_folder_is_read_is_not_left_out_for_that() {
        let folder = Folder::new("comes-and-goes");
        folder.write("a.txt", "a\n");
        let index = Index::open(&folder.0, Rules::Any);
        for round in 0..3 {
            for (name, file) in [("file", "file"), ("dir", "dir/in.txt")].map(|(name, file)| {
                (
                    format!("{name}{round}"),
                    file.replacen(name, &format!("{name}{round}"), 1),
                )
            }) {
                let place = folder.0.join(&name);
                std::thread::scope(|scope| {
                    let other = scope.spawn(|| {
                        let started = Instant::now();
                        while started.elapsed().as_millis() < 100 {
                            if name == file {
                                let _ =
                                    fs::write(&place, "x").and_then(|()| fs::remove_file(&place));
                            } else {
                                let _ =
                                    fs::create_dir(&place).and_then(|()| fs::remove_dir(&place));
                            }
                        }
                    });
                    while !other.is_finished() {
                        index.snapshot().expect("files");
                    }
                });
                folder.write(&file, "comes back\n");
                assert!(holding(&index, "comes back").contains(&file), "{file}");
            }
        }
        assert_eq!(listed(&index, None), fresh(&folder));
    }

    #[test]
    fn an_edit_of_equal_size_and_time_is_seen_when_an_ignore_file_changes_with_it() {
        let folder = Folder::new("equal-stamp");
        folder.write("a.txt", "first\n");
        folder.write("dist/b.txt", "first\n");
        folder.write("next/b.txt", "first\n");
        let index = Index::open(&folder.0, Rules::Any);
        assert_eq!(holding(&index, "first").len(), 3);
        write_as_old_as(&folder, "a.txt", "other\n", "a.txt");
        write_as_old_as(&folder, "next/b.txt", "other\n", "dist/b.txt");
        assert_eq!(holding(&index, "other"), ["a.txt", "next/b.txt"]);
        write_as_old_as(&folder, "a.txt", "third\n", "a.txt");
        fs::remove_dir_all(folder.0.join("dist")).expect("remove");
        fs::rename(folder.0.join("next"), folder.0.join("dist")).expect("rename");
        folder.write(".gitignore", "*.log\n");
        assert_eq!(holding(&index, "third"), ["a.txt"]);
        assert_eq!(holding(&index, "other"), ["dist/b.txt"]);
        assert_eq!(holding(&index, "first"), Vec::<String>::new());
    }

    #[test]
    fn a_folder_that_was_removed_and_made_again_is_watched_again() {
        for open in WAYS {
            for git in [false, true] {
                let folder = Folder::new("made-again");
                let make = |text: &str| {
                    let place = folder.0.join(if git { ".git" } else { "" });
                    let started = Instant::now();
                    // Windows keeps the name until the last one that has the folder open closes it.
                    while let Err(error) = fs::create_dir_all(&place) {
                        assert!(started.elapsed().as_secs() < 10, "{error}");
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    folder.write("a.txt", text);
                };
                make("1");
                let index = open(&folder.0, Rules::Any);
                assert_eq!(sizes(&index, "a.txt"), [1.0]);
                fs::remove_dir_all(&folder.0).expect("remove");
                make("22");
                assert_eq!(sizes(&index, "a.txt"), [2.0]);
                // One that waits for a watcher of the folder that is gone waits its whole time.
                let is_quick = |size: usize| {
                    folder.write("a.txt", &"x".repeat(size));
                    let started = Instant::now();
                    assert_eq!(sizes(&index, "a.txt"), [size as f64]);
                    started.elapsed() < COOKIE_WAIT
                };
                assert!((3..8).any(is_quick), "with .git: {git}");
            }
        }
    }

    #[test]
    fn a_change_of_which_the_watcher_that_was_replaced_told_nothing_is_counted() {
        let folder = Folder::new("lost-report");
        folder.write("a.txt", "1");
        let elsewhere = Folder::new("lost-report-elsewhere");
        let index = without_watch(&folder);
        assert_eq!(sizes(&index, "a.txt"), [1.0]);
        let before = index.counts().expect("counts");
        assert_eq!(index.counts().expect("counts"), before, "nothing changed");
        // As a watcher whose reports still wait when a query gives it up.
        let (silent, _) = watch(&elsewhere.0, None, &index.shared).expect("watch");
        *lock(&index.watcher) = Some(silent);
        folder.write("a.txt", "22");
        // A search starts the new watcher. The question after it finds nothing late any more.
        assert_eq!(sizes(&index, "a.txt"), [2.0]);
        let now = index.counts().expect("counts");
        assert!(now.0 > before.0 && now.1 > before.1, "{before:?} {now:?}");
        assert_eq!(index.counts().expect("counts"), now, "counted once");
    }

    #[test]
    fn a_worktree_or_its_git_folder_made_again_is_watched_again() {
        for open in WAYS {
            let (main, tree) = linked("linked-again");
            let index = open(&tree.0, Rules::Git);
            let again = |place: &Path| {
                fs::remove_dir_all(place).expect("remove");
                let started = Instant::now();
                while let Err(error) = fs::create_dir_all(place) {
                    assert!(started.elapsed().as_secs() < 10, "{error}");
                    std::thread::sleep(Duration::from_millis(10));
                }
            };
            let moves = |refs: bool, change: &dyn Fn()| {
                let before = index.counts().expect("counts");
                change();
                let now = index.counts().expect("counts");
                assert!(now.0 > before.0 && (!refs || now.1 > before.1));
            };
            let is_quick = || {
                let started = Instant::now();
                let before = index.counts().expect("counts");
                let same = index.counts().expect("counts") == before;
                same && started.elapsed() < COOKIE_WAIT
            };
            let own = main.0.join(".git/worktrees/x");
            for round in 0..2 {
                moves(false, &|| {
                    again(&tree.0);
                    tree.write(".git", &format!("gitdir: {}\n", own.display()));
                    tree.write("a.txt", &"x".repeat(round + 5));
                });
                assert_eq!(sizes(&index, "a.txt"), [round as f64 + 5.0]);
                assert!((0..5).any(|_| is_quick()), "the worktree, round {round}");
                moves(true, &|| {
                    again(&main.0.join(".git"));
                    main.write(".git/worktrees/x/HEAD", "ref: refs/heads/x\n");
                    main.write(".git/worktrees/x/commondir", "../..\n");
                });
                assert!((0..5).any(|_| is_quick()), "its git folder, round {round}");
                moves(true, &|| main.write(".git/refs/heads/x", "2\n"));
                moves(false, &|| tree.write("a.txt", &"y".repeat(round + 9)));
            }
        }
    }

    #[test]
    fn a_root_whose_small_letters_take_other_bytes_is_cut_off_whole() {
        // In small letters İ takes three bytes, not two, and the Kelvin sign one, not three.
        for root in ["C:/İ/PROJ", "C:/\u{212A}/Área", "C:/plain"] {
            let compared = comparable(Path::new(root));
            let of = |path: String| relative(&compared, Path::new(&path));
            for below in ["a.txt", "İ/Ação É.TXT", "\u{212A}/İİ"] {
                assert_eq!(of(format!("{root}/{below}")).as_deref(), Some(below));
            }
            assert_eq!(of(root.to_string()).as_deref(), Some(""));
            assert_eq!(of(format!("{root}x/a.txt")), None);
        }
        let folder = Folder::new("RAIZ-İÁ");
        folder.write("İb/AÇÃO.txt", "1");
        let index = Index::open(&folder.0, Rules::Any);
        assert_eq!(listed(&index, None), ["İb/AÇÃO.txt"]);
        for size in [2, 3] {
            let before = index.changes().expect("count");
            folder.write("İb/AÇÃO.txt", &"x".repeat(size));
            assert!(index.changes().expect("count") > before);
            assert_eq!(sizes(&index, "İb/AÇÃO.txt"), [size as f64]);
        }
        fs::remove_file(folder.0.join("İb/AÇÃO.txt")).expect("remove");
        assert_eq!(listed(&index, None), [""; 0]);
    }

    #[test]
    fn every_change_of_a_name_with_an_accented_capital_is_seen() {
        for open in WAYS {
            let folder = Folder::new("accents");
            folder.write("Água.txt", "1");
            folder.write("ÁREA/İb.txt", "1");
            let index = open(&folder.0, Rules::Any);
            assert_eq!(sizes(&index, "Água.txt\0ÁREA/İb.txt"), [1.0, 1.0]);
            for size in 2..5 {
                for file in ["Água.txt", "ÁREA/İb.txt", "ÁREA/Çc.txt"] {
                    folder.write(file, &"x".repeat(size));
                    assert_eq!(sizes(&index, file), [size as f64], "{file}");
                }
                assert_eq!(listed(&index, None), fresh(&folder));
            }
            fs::remove_file(folder.0.join("Água.txt")).expect("remove");
            fs::remove_dir_all(folder.0.join("ÁREA")).expect("remove");
            assert_eq!(listed(&index, None), Vec::<String>::new());
        }
    }

    #[test]
    fn relative_paths_keep_their_case_where_a_letter_takes_other_bytes_in_the_other_case() {
        let root = comparable(Path::new("C:/İ/Repo"));
        for below in ["ÁREA/Água.txt", "İİ/a.txt", "a/İ"] {
            let path = format!("C:/İ/Repo/{below}");
            assert_eq!(relative(&root, Path::new(&path)), Some(below.to_string()));
        }
        assert_eq!(
            relative(&root, Path::new("C:/İ/Repo/")),
            Some(String::new())
        );
        assert_eq!(
            relative(&root, Path::new("C:/İ/Repo/Á/")),
            Some("Á".to_string())
        );
        assert_eq!(relative(&root, Path::new("C:/İ/Repository")), None);
    }

    #[test]
    fn relative_paths_ignore_the_case_of_the_root_where_the_file_system_does() {
        let root = comparable(Path::new("C:/Work/Repo"));
        assert_eq!(
            relative(&root, Path::new("C:/Work/Repo/Src/A.rs")),
            Some("Src/A.rs".to_string())
        );
        assert_eq!(
            relative(&root, Path::new("C:/Work/Repo")),
            Some(String::new())
        );
        assert_eq!(relative(&root, Path::new("C:/Work/Repository/a")), None);
        if cfg!(windows) {
            assert_eq!(
                relative(&root, Path::new(r"c:\work\repo\Src\A.rs")),
                Some("Src/A.rs".to_string())
            );
        }
    }

    #[test]
    fn a_checkout_is_current_on_every_query_of_a_quick_run_and_after_its_markers_are_lost() {
        let folder = Folder::new("markers");
        fs::create_dir_all(folder.0.join(".git")).expect("folder");
        fs::write(folder.0.join("a.txt"), "0").expect("file");
        let index = without_watch(&folder);
        for n in 1..200 {
            fs::write(folder.0.join("a.txt"), "x".repeat(n)).expect("file");
            assert_eq!(sizes(&index, "a.txt"), [n as f64], "query {n}");
            if n % 50 == 0 {
                // Something cleans `.git`: the next queries must still see every change.
                for entry in fs::read_dir(folder.0.join(".git")).expect("dir").flatten() {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        drop(index);
        let left = fs::read_dir(folder.0.join(".git")).expect("dir").count();
        assert_eq!(left, 0, "markers left behind");
    }

    #[test]
    fn the_end_of_a_marker_is_not_taken_for_its_touch() {
        let folder = Folder::new("marker-end");
        let index = Index::open(&folder.0, Rules::Any);
        let name = format!("{COOKIE_PREFIX}test");
        let seen_after = |kind: EventKind| {
            let event = Event::new(kind).add_path(folder.0.join(&name));
            on_event(&index.shared, &comparable(index.root()), None, Ok(event));
            lock(&index.shared.pending).cookies.contains(&name)
        };
        assert!(!seen_after(EventKind::Remove(RemoveKind::Any)));
        assert!(seen_after(EventKind::Modify(ModifyKind::Any)));
    }

    #[test]
    fn a_folder_outside_git_never_keeps_a_marker() {
        let folder = Folder::new("no-marker");
        fs::write(folder.0.join("a.txt"), "0").expect("file");
        for index in [without_watch(&folder), Index::open(&folder.0, Rules::Any)] {
            for _ in 0..3 {
                index.snapshot().expect("snapshot");
                assert_eq!(fs::read_dir(&folder.0).expect("dir").count(), 1);
            }
        }
    }

    #[test]
    fn a_question_from_any_thread_has_every_change_made_before_it() {
        let folder = Folder::new("any-thread");
        folder.write("deep/a.txt", "0");
        for index in [without_watch(&folder), Index::open(&folder.0, Rules::Any)] {
            // The threads take turns, so each reads what another asked the system for, and most of the
            // others run meanwhile: the queue must not hold a report back for that.
            let turn = AtomicU64::new(1);
            std::thread::scope(|scope| {
                for thread in 0..4 {
                    let (index, folder, turn) = (&index, &folder, &turn);
                    scope.spawn(move || loop {
                        let now = turn.load(Ordering::Acquire);
                        if now >= 200 {
                            break;
                        }
                        if now % 4 != thread {
                            std::hint::spin_loop();
                            continue;
                        }
                        folder.write("deep/a.txt", &"x".repeat(now as usize));
                        let seen = sizes(index, "deep/a.txt");
                        turn.store(now + 1, Ordering::Release);
                        assert_eq!(seen, [now as f64]);
                    });
                }
            });
        }
    }

    #[test]
    fn a_folder_put_in_the_place_of_the_root_is_read_as_it_is() {
        let folder = Folder::new("root-moves");
        let (root, away) = (folder.0.join("root"), folder.0.join("away"));
        folder.write("root/old.txt", "old\n");
        let index = Index::open(&root, Rules::Any);
        assert_eq!(listed(&index, None), ["old.txt"]);
        for round in 0..3 {
            if round == 1 {
                fs::remove_dir_all(&root).expect("remove");
            } else {
                fs::rename(&root, away.with_extension(round.to_string())).expect("rename");
            }
            assert!(index.snapshot().is_err(), "there is none");
            let name = format!("new{round}.txt");
            folder.write(&format!("root/{name}"), "new\n");
            assert_eq!(listed(&index, None), [name.as_str()]);
            folder.write("root/more.txt", "more\n");
            assert_eq!(listed(&index, None), ["more.txt", name.as_str()]);
        }
    }

    #[test]
    fn the_links_are_built_outside_their_lock() {
        let folder = Folder::new("links-lock");
        for n in 0..2_000 {
            folder.write(&format!("m{n}.ts"), &format!("import \"./m{}\";\n", n + 1));
        }
        let index = Index::open(&folder.0, Rules::Any);
        let snapshot = index.snapshot().expect("snapshot");
        std::thread::scope(|scope| {
            let built = scope.spawn(|| index.graph(&snapshot).expect("graph").links.len());
            while snapshot.iter().all(|entry| entry.outline.get().is_none()) {
                std::thread::yield_now();
            }
            // It waits for rayon's threads now, and each of them can take up a call that wants the lock.
            assert!(index.graph.try_lock().is_ok());
            assert_eq!(built.join().expect("build"), 1_999);
        });
    }

    #[test]
    fn queries_asked_together_share_one_look_at_the_folder() {
        let folder = Folder::new("together");
        fs::write(folder.0.join("a.txt"), "0").expect("file");
        let index = Index::open(&folder.0, Rules::Any);
        let looks = || index.sequence.load(Ordering::Relaxed);
        let asked = Instant::now();
        let first = index.snapshot_since(asked).expect("snapshot");
        let one = looks();
        let second = index.snapshot_since(asked).expect("snapshot");
        assert_eq!(looks(), one);
        assert!(Arc::ptr_eq(&first, &second));
        // A change after that needs a new look, which a later question takes.
        fs::write(folder.0.join("b.txt"), "0").expect("file");
        let later = index.snapshot_since(Instant::now()).expect("snapshot");
        assert_eq!((looks(), later.len()), (one + 1, 2));
    }
}
