//! Which blocks of the texts hold each three-byte sequence: the filter of `grams.rs` turned around, so
//! a search reads the parts of the files that can match alone. To ask the bitmap of each file was most
//! of the time of a search for a word, and to read a long file for the one block that can hold the word
//! was most of what was left. The lists name the blocks by number and hold no text.

use std::ops::Range;
#[cfg(feature = "cli")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::grams::{with_slots, Need, SLOTS};
use crate::texts::Kept;

/// The most blocks of one part, so that a number in its lists takes 16 bits.
const PART: usize = 1 << 16;

/// With more blocks left than this, not every list is read.
const MANY: usize = 64;

/// The lists of the texts held at one moment.
pub struct Postings {
    /// Tells these lists, and the numbers they gave, from every other.
    pub generation: u32,
    /// The first block of each text, by its number, and where those of the last one end.
    firsts: Vec<u32>,
    /// The text of each block.
    texts: Vec<u32>,
    parts: Vec<Part>,
    /// The bytes of each text, by its number: with the slots, all that a search asks of a text
    /// before the graphics card has it.
    #[cfg(feature = "cli")]
    sizes: Vec<u32>,
    /// The slot of each text on the graphics card, by its number; 0 for none. `texts::show` keeps
    /// it.
    #[cfg(feature = "cli")]
    slots: Vec<AtomicU64>,
}

struct Part {
    /// How many words a bitmap of the part's blocks has. A list as long as that is one: it takes
    /// less memory, and less time to read, than the numbers would.
    words: usize,
    /// Where the list of each slot starts in `lists`, and where the last one ends.
    starts: Vec<u32>,
    lists: Vec<u16>,
}

impl Part {
    /// Reads each block twice: to size the lists, then to fill them.
    fn of(blocks: &[&[u8]]) -> Part {
        let words = blocks.len().div_ceil(16);
        let mut starts = vec![0u32; SLOTS + 1];
        for block in blocks {
            with_slots(block, |slots| {
                slots.iter().for_each(|slot| starts[*slot as usize] += 1);
            });
        }
        let mut end = 0;
        for start in &mut starts {
            let length = (*start).min(words as u32);
            *start = end;
            end += length;
        }
        let mut lists = vec![0u16; end as usize];
        let mut next = starts.clone();
        for (number, block) in blocks.iter().enumerate() {
            with_slots(block, |slots| {
                for slot in slots {
                    let slot = *slot as usize;
                    let start = starts[slot] as usize;
                    if starts[slot + 1] as usize - start == words {
                        lists[start + number / 16] |= 1 << (number % 16);
                    } else {
                        lists[next[slot] as usize] = number as u16;
                        next[slot] += 1;
                    }
                }
            });
        }
        Part {
            words,
            starts,
            lists,
        }
    }

    /// The list of a slot, or the bitmap that stands for a long one.
    fn list(&self, slot: u32) -> &[u16] {
        let slot = slot as usize;
        &self.lists[self.starts[slot] as usize..self.starts[slot + 1] as usize]
    }

    /// The blocks that hold every one of `slots`, as numbers, where one of the lists is of numbers.
    fn common(&self, slots: &[u32]) -> Option<Vec<u16>> {
        let lists = slots.iter().map(|slot| self.list(*slot)).enumerate();
        let mut lists: Vec<(usize, &[u16])> = lists.collect();
        lists.sort_unstable_by_key(|(_, list)| list.len());
        let ((at, shortest), others) = lists.split_first()?;
        if shortest.len() == self.words {
            return None;
        }
        let mut left = shortest.to_vec();
        // The bytes of the text that a sequence read so far has.
        let mut read = vec![false; slots.len() + 2];
        read[*at..at + 3].fill(true);
        let mut bits = Vec::new();
        for (at, list) in others {
            if left.is_empty() {
                break;
            }
            // Where the sequences around one are, it is too, most often: its list takes longer to read
            // than the few blocks that it would take out.
            let place = *at..at + 3;
            if left.len() > MANY && read[place.clone()].iter().all(|read| *read) {
                continue;
            }
            read[place].fill(true);
            if list.len() == self.words {
                left.retain(|number| has(list, *number));
            } else if left.len() * 8 < list.len() {
                let mut from = 0;
                left.retain(|number| {
                    from += list[from..].partition_point(|other| other < number);
                    list.get(from) == Some(number)
                });
            } else {
                bits.clear();
                bits.resize(self.words, 0u16);
                for number in &left {
                    bits[usize::from(number / 16)] |= 1 << (number % 16);
                }
                left.clear();
                left.extend(list.iter().filter(|number| has(&bits, **number)));
            }
        }
        Some(left)
    }

    /// Takes out of `left`, a bitmap of the part's blocks, those that lack what `need` asks.
    fn narrow(&self, need: &Need, left: &mut [u16]) {
        match need {
            Need::Any => {}
            Need::Grams(slots) => match self.common(slots) {
                Some(numbers) => {
                    let mut both = vec![0; left.len()];
                    for number in numbers {
                        let word = usize::from(number / 16);
                        both[word] |= left[word] & 1 << (number % 16);
                    }
                    left.copy_from_slice(&both);
                }
                None => {
                    for slot in slots {
                        left.iter_mut()
                            .zip(self.list(*slot))
                            .for_each(|(left, holds)| *left &= holds);
                    }
                }
            },
            Need::All(needs) => needs.iter().for_each(|need| self.narrow(need, left)),
            Need::One(needs) => {
                let mut any = vec![0; left.len()];
                for need in needs {
                    let mut one = left.to_vec();
                    self.narrow(need, &mut one);
                    any.iter_mut().zip(one).for_each(|(any, one)| *any |= one);
                }
                left.copy_from_slice(&any);
            }
        }
    }
}

fn has(bits: &[u16], number: u16) -> bool {
    bits[usize::from(number / 16)] >> (number % 16) & 1 == 1
}

/// The blocks, by number, that a search has to read.
pub struct Allowed {
    words: Vec<u64>,
    /// How many they are.
    pub count: usize,
}

impl Allowed {
    /// From a bitmap of all blocks.
    fn new(bits: &[u16]) -> Allowed {
        let word = |four: &[u16]| {
            let bits = four.iter().rev();
            bits.fold(0, |word, bits| word << 16 | u64::from(*bits))
        };
        let words: Vec<u64> = bits.chunks(4).map(word).collect();
        Allowed {
            count: words.iter().map(|word| word.count_ones() as usize).sum(),
            words,
        }
    }

    pub fn holds(&self, block: u32) -> bool {
        self.words[block as usize / 64] >> (block % 64) & 1 == 1
    }

    /// Up to 64 of the bits from `from` on, the first `length` of them.
    fn bits(&self, from: u32, length: u32) -> u64 {
        let (word, bit) = (from as usize / 64, from % 64);
        let low = self.words.get(word).map_or(0, |word| word >> bit);
        // Shifted twice, for a shift by all 64 is none.
        let high = self
            .words
            .get(word + 1)
            .map_or(0, |word| word << 1 << (63 - bit));
        (low | high) & (u64::MAX >> (64 - length.clamp(1, 64)))
    }

    /// How many of `blocks` are among them.
    pub fn count(&self, blocks: Range<u32>) -> usize {
        blocks
            .clone()
            .step_by(64)
            .map(|from| self.bits(from, blocks.end - from).count_ones() as usize)
            .sum()
    }

    /// Each of them, in order.
    pub fn blocks(&self) -> impl Iterator<Item = u32> + '_ {
        let words = self.words.iter().enumerate();
        words.flat_map(|(at, word)| ones(*word).map(move |bit| at as u32 * 64 + bit))
    }
}

/// The places of the bits of a word that are set, in order.
pub fn ones(mut word: u64) -> impl Iterator<Item = u32> {
    std::iter::from_fn(move || {
        let bit = (word != 0).then(|| word.trailing_zeros())?;
        word &= word - 1;
        Some(bit)
    })
}

impl Postings {
    /// The lists of `texts`, whose places in it are their numbers. They have no generation yet.
    pub fn of(texts: &[Arc<Kept>]) -> Postings {
        Postings::in_parts(texts, PART)
    }

    /// In parts of `size` blocks, a multiple of the 16 that a word of a bitmap has.
    fn in_parts(texts: &[Arc<Kept>], size: usize) -> Postings {
        let mut firsts = Vec::with_capacity(texts.len() + 1);
        let mut owners = Vec::new();
        let mut blocks = Vec::new();
        for (number, text) in texts.iter().enumerate() {
            firsts.push(blocks.len() as u32);
            blocks.extend(text.blocks().map(|range| &text.bytes[range]));
            owners.resize(blocks.len(), number as u32);
        }
        firsts.push(blocks.len() as u32);
        Postings {
            generation: 0,
            firsts,
            texts: owners,
            parts: blocks.chunks(size).map(Part::of).collect(),
            #[cfg(feature = "cli")]
            sizes: texts.iter().map(|text| text.bytes.len() as u32).collect(),
            #[cfg(feature = "cli")]
            slots: texts.iter().map(|text| text.slot().into()).collect(),
        }
    }

    /// The blocks that hold what `need` asks: each one with a match, and few others. None where it
    /// asks for nothing, which is every block.
    pub fn allowed(&self, need: &Need) -> Option<Allowed> {
        if *need == Need::Any {
            return None;
        }
        let mut all = Vec::with_capacity(self.texts.len().div_ceil(16));
        for part in &self.parts {
            let start = all.len();
            all.resize(start + part.words, u16::MAX);
            part.narrow(need, &mut all[start..]);
        }
        // The last word has places for blocks that there are none of.
        if let (Some(last), over @ 1..) = (all.last_mut(), self.texts.len() % 16) {
            *last &= (1 << over) - 1;
        }
        Some(Allowed::new(&all))
    }

    /// In how many blocks the rarest of some sequences is, roughly.
    pub fn count(&self, slots: &[u32]) -> usize {
        let least = |part: &Part| {
            let lists = slots.iter().map(|slot| part.list(*slot).len());
            lists.min().unwrap_or(part.words)
        };
        self.parts.iter().map(least).sum()
    }

    /// How many texts the lists have.
    pub fn texts(&self) -> usize {
        self.firsts.len() - 1
    }

    /// The text of a block.
    pub fn text_of(&self, block: u32) -> u32 {
        self.texts[block as usize]
    }

    /// The blocks of a text.
    pub fn blocks_of(&self, text: u32) -> Range<u32> {
        self.firsts[text as usize]..self.firsts[text as usize + 1]
    }
}

#[cfg(feature = "cli")]
impl Postings {
    pub fn size(&self, number: u32) -> u32 {
        self.sizes[number as usize]
    }

    /// The slot of a text on the graphics card, 0 for none.
    pub fn slot(&self, number: u32) -> u64 {
        self.slots[number as usize].load(Ordering::Relaxed)
    }

    /// Only under the lock of `texts.rs`, so that the row and the text itself never disagree.
    pub fn show(&self, number: u32, slot: u64) {
        self.slots[number as usize].store(slot, Ordering::Relaxed);
    }

    /// How many of the texts stand on the graphics card, and their bytes.
    pub fn on_card(&self) -> (usize, u64) {
        (0..self.texts() as u32)
            .filter(|number| self.slot(*number) != 0)
            .fold((0, 0), |(texts, bytes), number| {
                (texts + 1, bytes + u64::from(self.size(number)))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::texts;

    /// Whether a text holds what `need` asks, read from its own sequences.
    fn holds(need: &Need, slots: &[u32]) -> bool {
        match need {
            Need::Any => true,
            Need::Grams(asked) => asked.iter().all(|slot| slots.contains(slot)),
            Need::All(needs) => needs.iter().all(|need| holds(need, slots)),
            Need::One(needs) => needs.iter().any(|need| holds(need, slots)),
        }
    }

    #[test]
    fn the_lists_let_through_the_texts_that_hold_what_a_pattern_needs_and_no_other() {
        let words = [
            "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf",
        ];
        // A word of place n is in one text of n + 1, so some lists are short and others bitmaps.
        let texts: Vec<Arc<Kept>> = (0..200usize)
            .map(|at| {
                let held = words
                    .iter()
                    .enumerate()
                    .filter(|(n, _)| at % (n * n + 1) == 0);
                let line: Vec<&str> = held.map(|(_, word)| *word).collect();
                // Each eighth text is of a few blocks, and its words are in the last one alone.
                let before = "a line before it\n".repeat(if at % 8 == 0 { at * 5 } else { 0 });
                let text = format!("{before}{} postings {at}\n", line.join(" "));
                texts::keep(text.into_bytes()).unwrap_or_else(|_| panic!("not held"))
            })
            .collect();
        for size in [16, 48, PART] {
            let postings = Postings::in_parts(&texts, size);
            for pattern in [
                "a",
                "alpha",
                "GOLF",
                "(?i)Golf",
                "charlie.*foxtrot",
                "bravo|golf",
                "(alpha|zzzz) (postings|golf)",
                "zzzz",
                "postings 1",
            ] {
                let need = Need::of_regex(pattern);
                let Some(allowed) = postings.allowed(&need) else {
                    assert_eq!(need, Need::Any);
                    continue;
                };
                let (mut held, mut wanted) = (Vec::new(), 0);
                for (number, text) in texts.iter().enumerate() {
                    let numbers = postings.blocks_of(number as u32);
                    assert_eq!(numbers.len(), text.blocks().count());
                    for (block, range) in numbers.zip(text.blocks()) {
                        let expected = with_slots(&text.bytes[range], |slots| holds(&need, slots));
                        let label = format!("{pattern} in text {number}, parts of {size}");
                        assert_eq!(postings.text_of(block), number as u32);
                        // Not every list is read where many blocks are left.
                        assert!(allowed.holds(block) || !expected, "{label}");
                        assert!(!expected || need.allows(&text.grams), "{label}");
                        held.extend(allowed.holds(block).then_some(block));
                        wanted += usize::from(expected);
                    }
                }
                assert_eq!(allowed.blocks().collect::<Vec<_>>(), held, "{pattern}");
                assert!(
                    held.len() <= wanted.max(MANY),
                    "{pattern} lets {held:?} through"
                );
                assert_eq!(allowed.count, held.len());
                let count = postings.texts.len() as u32;
                for (from, to) in [(0, count), (3, 17), (5, 9), (16, 48), (31, 33), (7, 7)] {
                    let inside = held.iter().filter(|block| (from..to).contains(*block));
                    assert_eq!(allowed.count(from..to), inside.count());
                }
            }
        }
    }
}
