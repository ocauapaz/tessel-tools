//! The texts this process holds, each one once: the files of two checkouts of one repository, or of
//! two folders of one, are mostly the same, and share one text and one filter.

use std::collections::HashMap;
use std::hash::Hasher;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;

use crate::grams::Grams;
use crate::postings::Postings;

/// The most bytes of text held together; past it, a new text is read each time and the ones held
/// stay (emptying them made every search read the whole folder again once its text outgrew it).
pub const MAX_BYTES: usize = 256 * 1024 * 1024;
/// The largest text held: a bigger one is read each time. One big text file read again in each
/// search was the longest task of a search's threads.
const MAX_TEXT: usize = 8 * 1024 * 1024;

/// How many new texts make the posting lists worth another build. Until then each new one is asked by
/// its own bitmap, as every text is where a process holds fewer.
const NEW_TEXTS: usize = 512;
/// New texts come in bursts (a folder read ahead): a build waits for the end of one, this long at a
/// time, and no longer than `MAX_WAITS` of them.
const WAIT: Duration = Duration::from_millis(100);
const MAX_WAITS: usize = 50;

/// How long a block of a text is, at least: it ends with a line, and the posting lists tell for each
/// one what it holds. Shorter blocks leave less to read and make longer lists.
pub const BLOCK: usize = 2048;

/// The hash and the length of a text. A few of the texts that differ in some digits alone have one
/// hash: each after the first is held at the next key that is free (`next`).
type Key = (u64, usize);

/// The key to try after `key`, where another text has that one. When the text there ends, one at a
/// key after it can be held a second time: that costs memory, and changes no answer.
fn next(key: Key) -> Key {
    (key.0.wrapping_add(1), key.1)
}

/// A text, with the filter that tells most patterns have no match in it.
pub struct Kept {
    pub bytes: Box<[u8]>,
    pub grams: Grams,
    /// Where each of its blocks starts.
    pub marks: Box<[Mark]>,
    key: Key,
    /// The generation of the last posting lists it is in (0 for none), then its number in them.
    listed: AtomicU64,
    /// Its slot on the graphics card, 0 for none. Only `show` writes it.
    #[cfg(feature = "cli")]
    slot: AtomicU64,
}

/// The start of a line, and how many lines are before it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mark {
    pub at: u32,
    pub line: u32,
}

/// Where the blocks of a text of MAX_TEXT at most start.
fn marks_of(bytes: &[u8]) -> Box<[Mark]> {
    let mut last = Mark::default();
    let mut marks = vec![last];
    // What is left is not split into one block and a small rest.
    while bytes.len() - last.at as usize > BLOCK + BLOCK / 2 {
        let start = last.at as usize;
        let least = start + BLOCK - 1;
        let Some(end) = memchr::memchr(b'\n', &bytes[least..]) else {
            break;
        };
        let next = least + end + 1;
        if next == bytes.len() {
            break;
        }
        let lines = memchr::memchr_iter(b'\n', &bytes[start..next]).count();
        last = Mark {
            at: next as u32,
            line: last.line + lines as u32,
        };
        marks.push(last);
    }
    marks.into_boxed_slice()
}

impl Kept {
    #[cfg(feature = "cli")]
    pub fn slot(&self) -> u64 {
        self.slot.load(Ordering::Relaxed)
    }

    /// Its blocks, in order: together they are the whole text.
    pub fn blocks(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        let ends = self.marks[1..].iter().map(|mark| mark.at as usize);
        let ends = ends.chain([self.bytes.len()]);
        self.marks
            .iter()
            .zip(ends)
            .map(|(mark, end)| mark.at as usize..end)
    }

    /// Its number in the posting lists of `generation`; None when it is not in those.
    pub fn number_in(&self, generation: u32) -> Option<u32> {
        let listed = self.listed.load(Ordering::Relaxed);
        (listed >> 32 == u64::from(generation)).then_some(listed as u32)
    }
}

#[derive(Default)]
struct Texts {
    by_key: HashMap<Key, Weak<Kept>>,
    /// The bytes of all of them.
    bytes: usize,
    postings: Option<Arc<Postings>>,
    /// The texts held since the last build of the posting lists began.
    new: usize,
    building: bool,
    #[cfg(feature = "cli")]
    moves: Moves,
}

/// What the graphics card must learn of the texts: which came, and which are gone. An edit, a
/// rename, a folder read again and a folder forgotten all end in one of the two, so nothing else
/// tells it anything.
#[cfg(feature = "cli")]
#[derive(Default)]
struct Moves {
    /// Whether a card is loaded. Without one nothing is kept here.
    followed: bool,
    /// Weak, or a text that was deleted again would stay until the card had seen it.
    born: Vec<Weak<Kept>>,
    /// The slots of the texts that ended.
    gone: Vec<u64>,
}

#[cfg(feature = "cli")]
impl Texts {
    /// Writes the slot of a text into the posting lists, when it is in the last ones.
    fn place_in_lists(&self, kept: &Kept, slot: u64) {
        if let Some(postings) = &self.postings {
            if let Some(number) = kept.number_in(postings.generation) {
                postings.show(number, slot);
            }
        }
    }
}

/// Never drop a `Kept` while this is locked: its end takes the lock too.
fn texts() -> MutexGuard<'static, Texts> {
    static TEXTS: OnceLock<Mutex<Texts>> = OnceLock::new();
    TEXTS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The text held with these bytes: the one there is, or this one. The bytes and their filter come
/// back when they are too many to hold.
pub fn keep(bytes: Vec<u8>) -> Result<Arc<Kept>, (Vec<u8>, Grams)> {
    if bytes.len() > MAX_TEXT {
        let grams = Grams::of(&bytes);
        return Err((bytes, grams));
    }
    let mut hasher = FxHasher::default();
    hasher.write(&bytes);
    let mut key = (hasher.finish(), bytes.len());
    // The bytes are not compared under the lock: a second folder reads mostly texts that are held.
    loop {
        let held = texts().by_key.get(&key).and_then(Weak::upgrade);
        match held {
            Some(held) if *held.bytes == *bytes => return Ok(held),
            Some(_) => key = next(key),
            None => break,
        }
    }
    let grams = Grams::of(&bytes);
    let marks = marks_of(&bytes);
    let bytes = bytes.into_boxed_slice();
    // The last use of one of them can end here, which takes the lock: declared before it.
    let mut others = Vec::new();
    let mut texts = texts();
    // Another thread can have held this text meanwhile, or another one in its place.
    while let Some(held) = texts.by_key.get(&key).and_then(Weak::upgrade) {
        if held.bytes == bytes {
            return Ok(held);
        }
        others.push(held);
        key = next(key);
    }
    if texts.bytes + bytes.len() <= MAX_BYTES {
        texts.bytes += bytes.len();
        let kept = Arc::new(Kept {
            bytes,
            grams,
            marks,
            key,
            listed: AtomicU64::new(0),
            #[cfg(feature = "cli")]
            slot: AtomicU64::new(0),
        });
        texts.by_key.insert(key, Arc::downgrade(&kept));
        #[cfg(feature = "cli")]
        if texts.moves.followed {
            texts.moves.born.push(Arc::downgrade(&kept));
        }
        texts.new += 1;
        if texts.new >= NEW_TEXTS && !texts.building {
            texts.building = true;
            drop(texts);
            let building = Building;
            // Not on rayon's threads, where a question that waits for its own part could take it up.
            // Where the system refuses a thread, the next new text asks for one again.
            let _ = std::thread::Builder::new().spawn(move || build_after_burst(building));
        }
        return Ok(kept);
    }
    Err((bytes.into_vec(), grams))
}

/// The posting lists of the texts held, when there are any yet.
pub fn postings() -> Option<Arc<Postings>> {
    texts().postings.clone()
}

/// The one build that runs. Another can begin once this is gone, also where the build failed or got
/// no thread.
struct Building;

impl Drop for Building {
    fn drop(&mut self) {
        texts().building = false;
    }
}

fn build_after_burst(building: Building) {
    loop {
        let mut new = 0;
        for _ in 0..MAX_WAITS {
            std::thread::sleep(WAIT);
            let before = std::mem::replace(&mut new, texts().new);
            if before == new {
                break;
            }
        }
        build();
        let mut texts = texts();
        if texts.new < NEW_TEXTS {
            // Under the same lock, or the texts that come between the two would get no build.
            texts.building = false;
            std::mem::forget(building);
            return;
        }
    }
}

/// Makes the posting lists of the texts held now. A search that runs meanwhile uses the last ones.
pub fn build() {
    let held: Vec<Arc<Kept>> = {
        let mut texts = texts();
        texts.new = 0;
        texts.by_key.values().filter_map(Weak::upgrade).collect()
    };
    let mut postings = Postings::of(&held);
    let mut texts = texts();
    postings.generation = texts
        .postings
        .as_ref()
        .map_or(1, |last| last.generation + 1);
    for (number, kept) in held.iter().enumerate() {
        let listed = u64::from(postings.generation) << 32 | number as u64;
        kept.listed.store(listed, Ordering::Relaxed);
        // It can have got or lost its place on the card since the lists were begun.
        #[cfg(feature = "cli")]
        postings.show(number as u32, kept.slot());
    }
    let last = texts.postings.replace(Arc::new(postings));
    // Unlocked before the end of `held`, which can hold the last use of a text.
    drop(texts);
    drop(last);
}

/// Starts or stops the queue for the graphics card. Started: every text there is, and from now on
/// `moves` tells what comes and goes, with none lost between the two.
#[cfg(feature = "cli")]
pub fn follow(followed: bool) -> Vec<Arc<Kept>> {
    let mut texts = texts();
    texts.moves = Moves {
        followed,
        ..Moves::default()
    };
    if followed {
        texts.by_key.values().filter_map(Weak::upgrade).collect()
    } else {
        Vec::new()
    }
}

/// The texts that came and the slots of those that went since the last call.
#[cfg(feature = "cli")]
pub fn moves() -> (Vec<Arc<Kept>>, Vec<u64>) {
    let mut texts = texts();
    let born = std::mem::take(&mut texts.moves.born);
    let gone = std::mem::take(&mut texts.moves.gone);
    (born.iter().filter_map(Weak::upgrade).collect(), gone)
}

/// Says where a text stands on the graphics card now, 0 for nowhere: to the text, and to the
/// posting lists when it is in them.
#[cfg(feature = "cli")]
pub fn show(kept: &Kept, slot: u64) {
    let texts = texts();
    kept.slot.store(slot, Ordering::Relaxed);
    texts.place_in_lists(kept, slot);
}

/// The queue for the graphics card is one for the process: a test that follows it, or that gives
/// texts a slot of its own, holds this, or another test would take its texts and change its slots.
#[cfg(all(test, feature = "cli"))]
pub fn alone_with_the_card() -> MutexGuard<'static, ()> {
    static ALONE: Mutex<()> = Mutex::new(());
    ALONE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Drop for Kept {
    fn drop(&mut self) {
        let mut texts = texts();
        texts.bytes -= self.bytes.len();
        #[cfg(feature = "cli")]
        if texts.moves.followed && self.slot() != 0 {
            texts.moves.gone.push(self.slot());
            // The lists name it until the next build.
            texts.place_in_lists(self, 0);
        }
        // The same text, held again since the last user of this one let it go, stays.
        if (texts.by_key.get(&self.key)).is_some_and(|held| held.strong_count() == 0) {
            texts.by_key.remove(&self.key);
        }
    }
}

/// rustc's FxHash: one rotate, xor and multiply per word. SipHash over the paths of thousands
/// of cached files cost more than matching their text.
#[derive(Default, Clone, Copy)]
pub struct FxHasher(u64);

impl FxHasher {
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for FxHasher {
    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for word in words {
            self.add(u64::from_le_bytes(*word));
        }
        for byte in rest {
            self.add(u64::from(*byte));
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(bytes: &[u8]) -> Arc<Kept> {
        keep(bytes.to_vec()).unwrap_or_else(|_| panic!("not held"))
    }

    /// A build of the posting lists that another test began holds every text until it ends.
    fn assert_gone(keys: &[Key]) {
        let started = std::time::Instant::now();
        while keys.iter().any(|key| texts().by_key.contains_key(key)) {
            assert!(started.elapsed() < Duration::from_secs(60), "still held");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn equal_texts_are_one_until_its_last_user_lets_it_go() {
        let first = held(b"one text of this test\n");
        let second = held(b"one text of this test\n");
        let other = held(b"two text of this test\n");
        assert!(Arc::ptr_eq(&first, &second) && !Arc::ptr_eq(&first, &other));
        let key = first.key;
        drop(first);
        assert!(texts().by_key.contains_key(&key));
        drop(second);
        assert_gone(&[key]);
        assert_eq!(
            *held(b"one text of this test\n").bytes,
            *b"one text of this test\n"
        );
    }

    #[test]
    fn the_blocks_of_a_text_are_whole_lines_and_know_their_number() {
        let line = |length: usize| [&vec![b'x'; length][..], b"\n"].concat();
        for bytes in [
            Vec::new(),
            line(0),
            line(20).repeat(500),
            line(BLOCK * 3),
            [line(BLOCK * 3), line(5).repeat(900), b"no end".to_vec()].concat(),
            [line(1), vec![b'y'; BLOCK * 2]].concat(),
            line(BLOCK - 1).repeat(3),
        ] {
            let kept = held(&bytes);
            let mut end = 0;
            for (mark, block) in kept.marks.iter().zip(kept.blocks()) {
                assert_eq!(block.start, end);
                assert!(end == 0 || (bytes[end - 1] == b'\n' && !block.is_empty()));
                let lines = bytes[..end].iter().filter(|byte| **byte == b'\n').count();
                assert_eq!(mark.line as usize, lines);
                end = block.end;
            }
            assert_eq!(end, bytes.len());
            assert!(kept.marks.len() <= 1 + bytes.len() / BLOCK);
        }
        assert!(held(&line(20).repeat(500)).marks.len() > 3);
    }

    #[test]
    fn two_texts_of_one_hash_and_length_are_both_held() {
        let texts = [b"short 113\n", b"short 198\n"];
        let hash = |text: &[u8]| {
            let mut hasher = FxHasher::default();
            hasher.write(text);
            hasher.finish()
        };
        assert_eq!(hash(texts[0]), hash(texts[1]));
        let kept = texts.map(|text| held(text));
        for (text, kept) in texts.iter().zip(&kept) {
            assert_eq!(*kept.bytes, **text);
            assert!(Arc::ptr_eq(kept, &held(*text)), "held twice");
        }
        let keys = kept.each_ref().map(|kept| kept.key);
        drop(kept);
        assert_gone(&keys);
    }

    #[test]
    fn a_text_too_big_to_hold_comes_back_with_its_filter() {
        let big = vec![b'x'; MAX_TEXT + 1];
        let Err((bytes, grams)) = keep(big) else {
            panic!("held");
        };
        assert_eq!(bytes.len(), MAX_TEXT + 1);
        assert!(grams.bytes() > 0);
    }

    /// Whether this is a process where `test` runs alone. If not, it runs it in one: the lists that
    /// another test builds have the texts of every test.
    fn is_alone(test: &str) -> bool {
        const ALONE: &str = "TESSEL_SEARCH_TEST_ALONE";
        if std::env::var_os(ALONE).is_some() {
            return true;
        }
        let program = std::env::current_exe().expect("this program");
        let mut again = std::process::Command::new(program);
        let ran = again.args(["--exact", test]).env(ALONE, "1").output();
        let ran = ran.expect("a process");
        let told = String::from_utf8_lossy(&ran.stdout);
        assert!(ran.status.success() && told.contains("1 passed"), "{told}");
        false
    }

    /// Holds as many new texts as make a build worth it, and waits for their lists.
    fn assert_lists_come() {
        let mine: Vec<Arc<Kept>> = (0..NEW_TEXTS)
            .map(|n| held(format!("new text {n} to list\n").as_bytes()))
            .collect();
        let started = std::time::Instant::now();
        while !postings().is_some_and(|postings| {
            let listed = |kept: &Arc<Kept>| kept.number_in(postings.generation).is_some();
            mine.iter().all(listed)
        }) {
            assert!(started.elapsed() < Duration::from_secs(60), "never built");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(feature = "cli")]
    #[test]
    fn the_card_learns_of_each_text_that_comes_and_goes_once() {
        let _alone = alone_with_the_card();
        let has = |born: &[Arc<Kept>], kept: &Arc<Kept>| {
            born.iter().filter(|one| Arc::ptr_eq(one, kept)).count()
        };
        let before = held(b"a text from before the card\n");
        assert_eq!(has(&moves().0, &before), 0, "nobody follows yet");
        assert_eq!(has(&follow(true), &before), 1);
        let after = held(b"a text after it\n");
        let twice = held(b"a text after it\n");
        let never = held(b"a text that nobody sees\n").key;
        assert_gone(&[never]);
        let (born, _) = moves();
        assert_eq!((has(&born, &after), has(&born, &before)), (1, 0));
        assert!(born.iter().all(|kept| kept.key != never));
        assert_eq!(has(&moves().0, &after), 0, "told once");
        drop((born, twice));

        show(&after, 5 << 32 | 1);
        let (first, second) = (before.key, after.key);
        drop((before, after));
        assert_gone(&[first, second]);
        // The one without a slot has no place to give back.
        assert_eq!(moves().1, [5 << 32 | 1]);
        assert!(moves().1.is_empty());

        let last = held(b"a text that outlives the card\n");
        show(&last, 6 << 32);
        assert!(follow(false).is_empty());
        let key = last.key;
        drop((last, held(b"a text after the card\n")));
        assert_gone(&[key]);
        let (born, gone) = moves();
        assert!(born.is_empty() && gone.is_empty());
    }

    #[cfg(feature = "cli")]
    #[test]
    fn no_text_falls_between_the_first_look_and_the_queue() {
        let _alone = alone_with_the_card();
        let start = std::sync::Barrier::new(2);
        for round in 0..200 {
            std::thread::scope(|scope| {
                let comes = scope.spawn(|| {
                    start.wait();
                    held(format!("a text of round {round}\n").as_bytes())
                });
                start.wait();
                let first = follow(true);
                let kept = comes.join().expect("a text");
                let (born, _) = moves();
                let seen = first.iter().chain(&born);
                assert_eq!(seen.filter(|one| Arc::ptr_eq(one, &kept)).count(), 1);
            });
        }
        follow(false);
    }

    #[cfg(feature = "cli")]
    #[test]
    fn the_posting_lists_know_where_a_text_stands_on_the_card() {
        let _alone = alone_with_the_card();
        let texts: Vec<Arc<Kept>> = (0..3)
            .map(|n| held(format!("text {n} of the lists of a card\n").as_bytes()))
            .collect();
        show(&texts[0], 7 << 32);
        // A build of another test can put new lists in the place of these: then the numbers are
        // theirs.
        let slots = || loop {
            let postings = postings().expect("lists");
            let of = |kept: &Arc<Kept>| {
                let number = kept.number_in(postings.generation)?;
                assert_eq!(postings.size(number) as usize, kept.bytes.len());
                Some(postings.slot(number))
            };
            if let Some(slots) = texts.iter().map(of).collect::<Option<Vec<u64>>>() {
                break slots;
            }
        };
        build();
        assert_eq!(slots(), [7 << 32, 0, 0]);
        show(&texts[1], 8 << 32);
        show(&texts[0], 0);
        assert_eq!(slots(), [0, 8 << 32, 0]);
        build();
        assert_eq!(slots(), [0, 8 << 32, 0]);
        assert!(postings().expect("lists").on_card().0 >= 1);
        // A text that is gone has no place, also while the lists still name it.
        follow(true);
        let (postings, number) = loop {
            let postings = postings().expect("lists");
            if let Some(number) = texts[1].number_in(postings.generation) {
                break (postings, number);
            }
        };
        assert_eq!(postings.slot(number), 8 << 32);
        let key = texts[1].key;
        drop(texts);
        assert_gone(&[key]);
        let last = super::postings().expect("lists");
        assert!(last.generation != postings.generation || postings.slot(number) == 0);
        follow(false);
    }

    #[test]
    fn many_new_texts_get_posting_lists_that_no_one_asked_for() {
        if is_alone("texts::tests::many_new_texts_get_posting_lists_that_no_one_asked_for") {
            assert_lists_come();
        }
    }

    #[test]
    fn a_build_that_fails_leaves_room_for_the_next_one() {
        if is_alone("texts::tests::a_build_that_fails_leaves_room_for_the_next_one") {
            texts().building = true;
            let building = Building;
            let failed = std::thread::spawn(move || {
                let _building = building;
                panic!("a build that fails");
            });
            assert!(failed.join().is_err());
            assert_lists_come();
        }
    }

    #[test]
    fn threads_that_hold_and_drop_the_same_texts_leave_none() {
        let text = |n: usize| format!("text {n} of many threads\n").into_bytes();
        let keys = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        let mut keys = Vec::new();
                        for round in 0..2_000 {
                            let kept = held(&text(round % 7));
                            assert_eq!(*kept.bytes, *text(round % 7));
                            keys.push(kept.key);
                        }
                        keys
                    })
                })
                .collect();
            let ended = threads
                .into_iter()
                .map(|thread| thread.join().expect("keys"));
            ended.flatten().collect::<Vec<Key>>()
        });
        assert_gone(&keys);
    }
}
