//! Where each text stands on the card, and the form in which it goes there. Plain data: no call to
//! the driver.
//!
//! The pool is made of blocks of the same size, each an allocation of its own. A block is made of
//! chunks. A text gets a slot: whole chunks that follow one another, over the border of blocks when
//! it is long. The last byte of a text is a newline (one is added when it has none) and newlines
//! fill its last chunk, so the kernels need not know what stands beside it.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};

/// Chunks of a tile: kernels/search.cu reads one row of all of them at once.
pub const LANES: u32 = 32;
/// Blocks at most: BLOCKS in kernels/search.cu.
pub const BLOCKS: u32 = 256;
/// Bytes of Common, the first part of the parameters of each kernel.
pub const COMMON: usize = 104;

/// Sizes that the kernels and the pool share.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    /// Bytes of a chunk: CHUNK in the kernels. A power of 2.
    pub chunk: u32,
    /// Chunks of a block: a power of 2, whole tiles.
    pub block: u32,
}

impl Shape {
    /// How many chunks a text of this length takes, its last newline included. An empty text has no
    /// line and takes none.
    pub fn chunks(&self, text: &[u8]) -> usize {
        (text.len() + usize::from(added(text))).div_ceil(self.chunk as usize)
    }
}

/// Whether the text needs a newline at its end.
fn added(text: &[u8]) -> bool {
    text.last().is_some_and(|byte| *byte != b'\n')
}

/// A text in the pool. After free() it names nothing, also when another text takes its number, and
/// also in the pool of an engine that was opened later.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Slot {
    index: u32,
    generation: u32,
}

impl Slot {
    /// The slot as one number, never 0: a text keeps it in an atomic, where 0 is no slot.
    pub fn bits(self) -> u64 {
        u64::from(self.generation) << 32 | u64::from(self.index)
    }

    /// None for 0, which is no slot.
    pub fn of(bits: u64) -> Option<Slot> {
        (bits != 0).then_some(Slot {
            index: bits as u32,
            generation: (bits >> 32) as u32,
        })
    }
}

/// Counts every text that got a place, over all pools of this process: a pool that counted for
/// itself would give a slot of the pool before it out again, for another text. Never 0, so that
/// bits() never is.
fn generation() -> u32 {
    static TAKEN: AtomicU32 = AtomicU32::new(1);
    match TAKEN.fetch_add(1, Ordering::Relaxed) {
        0 => generation(),
        number => number,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Place {
    pub first: u32,
    pub chunks: u32,
    /// Bytes of the text, without a newline that was added.
    pub length: u32,
    generation: u32,
}

pub struct Pool {
    pub shape: Shape,
    /// Blocks that the pool may have.
    most: u32,
    present: Vec<bool>,
    /// Runs of chunks that no text holds: the first one of each, and how many. ponytail: the first
    /// run that is long enough, found one by one; a tree by length when there are many thousand
    /// runs.
    free: BTreeMap<u32, u32>,
    places: Vec<Option<Place>>,
    idle: Vec<u32>,
}

fn give(free: &mut BTreeMap<u32, u32>, first: u32, chunks: u32) {
    let (mut first, mut chunks) = (first, chunks);
    if let Some((at, length)) = free.range(..first).next_back().map(|(a, l)| (*a, *l)) {
        if at + length == first {
            free.remove(&at);
            (first, chunks) = (at, length + chunks);
        }
    }
    if let Some(length) = free.remove(&(first + chunks)) {
        chunks += length;
    }
    free.insert(first, chunks);
}

fn fit(free: &BTreeMap<u32, u32>, chunks: u32) -> Option<u32> {
    free.iter()
        .find(|(_, length)| **length >= chunks)
        .map(|(first, _)| *first)
}

impl Pool {
    pub fn new(shape: Shape, most: u32) -> Pool {
        Pool {
            shape,
            most: most.min(BLOCKS),
            present: vec![false; BLOCKS as usize],
            free: BTreeMap::new(),
            places: Vec::new(),
            idle: Vec::new(),
        }
    }

    /// The blocks that must be added before a text of so many chunks has a place: most often none.
    /// None: it has no place inside the limit, whatever is added.
    pub fn wants(&self, chunks: u32) -> Option<Vec<u32>> {
        let mut added = Vec::new();
        if chunks == 0 || fit(&self.free, chunks).is_some() {
            return Some(added);
        }
        let mut trial = self.free.clone();
        let absent = (0..self.most).filter(|block| !self.present[*block as usize]);
        for block in absent {
            give(&mut trial, block * self.shape.block, self.shape.block);
            added.push(block);
            if fit(&trial, chunks).is_some() {
                return Some(added);
            }
        }
        None
    }

    pub fn add(&mut self, block: u32) {
        self.present[block as usize] = true;
        give(&mut self.free, block * self.shape.block, self.shape.block);
    }

    /// Takes the blocks without a text out of the pool, and says which they were.
    pub fn trim(&mut self) -> Vec<u32> {
        let size = self.shape.block;
        let mut gone = Vec::new();
        for block in (0..BLOCKS).filter(|block| self.present[*block as usize]) {
            let first = block * size;
            let run = self.free.range(..=first).next_back().map(|(a, l)| (*a, *l));
            let Some((at, length)) = run.filter(|(at, length)| at + length >= first + size) else {
                continue;
            };
            self.free.remove(&at);
            if at < first {
                self.free.insert(at, first - at);
            }
            if at + length > first + size {
                self.free.insert(first + size, at + length - first - size);
            }
            gone.push(block);
        }
        gone.iter()
            .for_each(|block| self.present[*block as usize] = false);
        gone
    }

    pub fn blocks(&self) -> u32 {
        self.present.iter().filter(|here| **here).count() as u32
    }

    /// A place for a text. None: wants() names blocks that were not added.
    pub fn take(&mut self, text: &[u8]) -> Option<(Slot, Place)> {
        let chunks = self.shape.chunks(text) as u32;
        let first = if chunks == 0 {
            0
        } else {
            fit(&self.free, chunks)?
        };
        if chunks > 0 {
            let length = self.free.remove(&first)?;
            if length > chunks {
                self.free.insert(first + chunks, length - chunks);
            }
        }
        let index = self.idle.pop().unwrap_or_else(|| {
            self.places.push(None);
            self.places.len() as u32 - 1
        });
        let generation = generation();
        let place = Place {
            first,
            chunks,
            length: text.len() as u32,
            generation,
        };
        self.places[index as usize] = Some(place);
        Some((Slot { index, generation }, place))
    }

    pub fn place(&self, slot: Slot) -> Option<Place> {
        self.places
            .get(slot.index as usize)?
            .filter(|place| place.generation == slot.generation)
    }

    /// Gives the chunks of a text back. false: the slot names nothing any more.
    pub fn free(&mut self, slot: Slot) -> bool {
        let Some(place) = self.place(slot) else {
            return false;
        };
        self.places[slot.index as usize] = None;
        self.idle.push(slot.index);
        if place.chunks > 0 {
            give(&mut self.free, place.first, place.chunks);
        }
        true
    }
}

/// What the card must know of a chunk, as kernels/search.cu reads it: its number in the pool, how
/// many bytes before it the line starts that comes in (0: a line starts with it), how many of its
/// bytes are text, and nothing.
pub type Entry = [u32; 4];

/// The chunks of a text one after the other, for as long as there is room for more: a long text
/// takes several turns.
pub struct Feed<'a> {
    text: &'a [u8],
    shape: Shape,
    place: Place,
    next: u32,
    /// Where the line starts that is open at the next chunk.
    line: usize,
}

impl<'a> Feed<'a> {
    pub fn new(text: &'a [u8], shape: Shape, place: Place) -> Feed<'a> {
        Feed {
            text,
            shape,
            place,
            next: 0,
            line: 0,
        }
    }

    pub fn left(&self) -> usize {
        (self.place.chunks - self.next) as usize
    }

    /// Writes the next chunk.
    pub fn write(&mut self, out: &mut [u8]) -> Entry {
        let size = self.shape.chunk as usize;
        let from = self.next as usize * size;
        let part = &self.text[from.min(self.text.len())..(from + size).min(self.text.len())];
        out[..part.len()].copy_from_slice(part);
        out[part.len()..size].fill(b'\n');
        let entry = [
            self.place.first + self.next,
            (from - self.line) as u32,
            (self.text.len() + usize::from(added(self.text)) - from).min(size) as u32,
            0,
        ];
        if let Some(at) = memchr::memrchr(b'\n', part) {
            self.line = from + at + 1;
        }
        self.next += 1;
        entry
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHAPE: Shape = Shape {
        chunk: 32,
        block: 32,
    };

    fn put(pool: &mut Pool, length: usize) -> Option<(Slot, Place)> {
        let text = vec![b'a'; length];
        for block in pool.wants(pool.shape.chunks(&text) as u32)? {
            pool.add(block);
        }
        pool.take(&text)
    }

    #[test]
    fn a_text_gets_room_for_its_last_newline() {
        assert_eq!(SHAPE.chunks(b""), 0);
        assert_eq!(SHAPE.chunks(&[b'a'; 31]), 1);
        assert_eq!(SHAPE.chunks(&[b'a'; 32]), 2);
        assert_eq!(SHAPE.chunks(&[b'\n'; 32]), 1);
    }

    #[test]
    fn a_long_text_stands_in_several_blocks_and_the_limit_holds() {
        let mut pool = Pool::new(SHAPE, 4);
        let (_, long) = put(&mut pool, 3 * 32 * 32 - 1).unwrap();
        assert_eq!((long.first, long.chunks, pool.blocks()), (0, 96, 3));
        assert!(put(&mut pool, 2 * 32 * 32).is_none());
        assert_eq!(pool.blocks(), 3, "a text that has no place adds nothing");
        assert_eq!(put(&mut pool, 40).unwrap().1.first, 96);
    }

    #[test]
    fn a_freed_slot_names_nothing_and_its_room_is_used_again() {
        let mut pool = Pool::new(SHAPE, 2);
        let (a, at) = put(&mut pool, 100).unwrap();
        let (b, _) = put(&mut pool, 100).unwrap();
        assert!(pool.free(a) && !pool.free(a));
        let (c, again) = put(&mut pool, 90).unwrap();
        assert_eq!(again.first, at.first);
        assert!(pool.place(a).is_none() && pool.place(c).is_some() && pool.place(b).is_some());
    }

    /// After the card was loaded again, a text can still have the slot of the pool before.
    #[test]
    fn a_slot_of_one_pool_names_nothing_in_another() {
        let mut old = Pool::new(SHAPE, 2);
        let slots: Vec<Slot> = (0..3).map(|_| put(&mut old, 100).unwrap().0).collect();
        let mut new = Pool::new(SHAPE, 2);
        let again: Vec<Slot> = (0..3).map(|_| put(&mut new, 50).unwrap().0).collect();
        for slot in &slots {
            assert!(new.place(*slot).is_none() && !new.free(*slot));
        }
        for slot in slots.iter().chain(&again) {
            assert_ne!(slot.bits(), 0);
            assert_eq!(Slot::of(slot.bits()), Some(*slot));
        }
        assert!(again.iter().all(|slot| new.place(*slot).is_some()));
        assert_eq!(Slot::of(0), None);
    }

    #[test]
    fn empty_blocks_leave_and_come_back() {
        let mut pool = Pool::new(SHAPE, 4);
        let (a, _) = put(&mut pool, 1000).unwrap();
        let (b, _) = put(&mut pool, 2000).unwrap();
        assert_eq!(pool.blocks(), 3);
        assert!(pool.free(a));
        assert_eq!(pool.trim(), [0]);
        assert!(pool.free(b));
        assert_eq!(pool.trim(), [1, 2]);
        assert!(pool.free.is_empty());
        assert_eq!(put(&mut pool, 100).unwrap().1.first, 0);
    }

    /// Any order of put, free and trim: no chunk has two texts, and at the end all of it is free
    /// again.
    #[test]
    fn random_orders_never_give_a_chunk_twice() {
        let mut seed = 7u64;
        let mut below = |n: u64| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % n
        };
        let mut pool = Pool::new(SHAPE, 6);
        let mut held: Vec<(Slot, Place)> = Vec::new();
        for _ in 0..20_000 {
            match below(5) {
                0..=2 => held.extend(put(&mut pool, below(3000) as usize)),
                3 if !held.is_empty() => {
                    let (slot, _) = held.swap_remove(below(held.len() as u64) as usize);
                    assert!(pool.free(slot));
                }
                _ => drop(pool.trim()),
            }
            let mut runs: Vec<(u32, u32)> = held
                .iter()
                .map(|(_, p)| (p.first, p.chunks))
                .filter(|r| r.1 > 0)
                .collect();
            runs.extend(pool.free.iter().map(|(a, l)| (*a, *l)));
            runs.sort_unstable();
            assert!(runs.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0));
            assert_eq!(runs.iter().map(|r| r.1).sum::<u32>(), pool.blocks() * 32);
        }
        held.iter().for_each(|(slot, _)| assert!(pool.free(*slot)));
        pool.trim();
        assert_eq!((pool.blocks(), pool.free.len()), (0, 0));
    }

    #[test]
    fn chunks_know_the_line_that_comes_in() {
        let text = [b"ab\n".to_vec(), vec![b'x'; 70], b"\nend".to_vec()].concat();
        let place = Place {
            first: 5,
            chunks: SHAPE.chunks(&text) as u32,
            length: text.len() as u32,
            generation: 0,
        };
        let mut feed = Feed::new(&text, SHAPE, place);
        let (mut entries, mut bytes) = (Vec::new(), Vec::new());
        while feed.left() > 0 {
            let mut chunk = [0; 32];
            entries.push(feed.write(&mut chunk));
            bytes.extend(chunk);
        }
        assert_eq!(entries, [[5, 0, 32, 0], [6, 29, 32, 0], [7, 61, 14, 0]]);
        assert_eq!(bytes[..text.len()], text);
        assert!(bytes[text.len()..].iter().all(|b| *b == b'\n'));
    }
}
