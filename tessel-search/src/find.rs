//! Finds plain text in a file, in one case or in any: what most searches ask for, with nothing to
//! compile first.

use memchr::memmem;

/// A text to find, and whether a word must start or end where it does.
pub struct Text {
    finder: Finder,
    length: usize,
    starts_word: bool,
    ends_word: bool,
}

enum Finder {
    Exact(Box<memmem::Finder<'static>>),
    AnyCase(AnyCase),
}

/// A byte of a word, as `\b` of a pattern without Unicode reads it.
fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Whether one of the bytes on two sides of a place is of a word and the other is not.
fn is_edge(before: Option<&u8>, after: Option<&u8>) -> bool {
    before.is_some_and(|byte| is_word(*byte)) != after.is_some_and(|byte| is_word(*byte))
}

impl Text {
    /// `text` has a byte at least.
    pub fn new(text: &[u8], any_case: bool, [starts_word, ends_word]: [bool; 2]) -> Text {
        let finder = if any_case && text.iter().any(u8::is_ascii_alphabetic) {
            Finder::AnyCase(AnyCase::new(text))
        } else {
            Finder::Exact(Box::new(memmem::Finder::new(text).into_owned()))
        };
        Text {
            finder,
            length: text.len(),
            starts_word,
            ends_word,
        }
    }

    /// The first place from `from` on where the text stands whole before `to`.
    pub fn find(&self, bytes: &[u8], mut from: usize, to: usize) -> Option<usize> {
        loop {
            let part = &bytes[from..to];
            let at = from
                + match &self.finder {
                    Finder::Exact(finder) => finder.find(part),
                    Finder::AnyCase(finder) => finder.find(part),
                }?;
            let end = at + self.length;
            let starts =
                !self.starts_word || is_edge(at.checked_sub(1).map(|at| &bytes[at]), bytes.get(at));
            let ends = !self.ends_word || is_edge(bytes.get(end - 1), bytes.get(end));
            if starts && ends {
                return Some(at);
            }
            from = at + 1;
        }
    }
}

/// A text in any case. Two of its bytes, the rarest, are compared at many places at a time.
struct AnyCase {
    lower: Vec<u8>,
    /// Where the two bytes stand in the text.
    first: usize,
    second: usize,
}

/// How often a byte stands in code, roughly: the lower, the fewer places are looked at whole.
fn frequency(lower: u8) -> u8 {
    match lower {
        b' ' | b'e' | b't' => 9,
        b'a' | b'n' | b'r' | b'i' | b'o' | b's' => 8,
        b'l' | b'c' | b'd' | b'u' | b'p' | b'm' => 6,
        b'f' | b'g' | b'h' | b'y' | b'b' | b'.' | b'_' | b'"' | b',' | b'(' | b')' => 4,
        b'v' | b'w' | b'k' | b'x' | b'-' | b'/' | b'0'..=b'9' | b'=' | b':' | b';' => 2,
        _ => 1,
    }
}

impl AnyCase {
    fn new(text: &[u8]) -> AnyCase {
        let lower = text.to_ascii_lowercase();
        let rarest = |other_than: Option<usize>| {
            (0..lower.len())
                .filter(|at| other_than.is_none_or(|other| lower[*at] != lower[other]))
                .min_by_key(|at| frequency(lower[*at]))
        };
        let first = rarest(None).unwrap_or(0);
        AnyCase {
            second: rarest(Some(first)).unwrap_or(first),
            first,
            lower,
        }
    }

    fn is_at(&self, bytes: &[u8], at: usize) -> bool {
        bytes[at..]
            .get(..self.lower.len())
            .is_some_and(|here| here.eq_ignore_ascii_case(&self.lower))
    }

    fn find(&self, bytes: &[u8]) -> Option<usize> {
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: this processor has AVX2.
            return unsafe { self.find_wide(bytes) };
        }
        self.find_from(bytes, 0)
    }

    /// One place at a time, from `from` on.
    fn find_from(&self, bytes: &[u8], from: usize) -> Option<usize> {
        let byte = self.lower[self.first];
        let last = bytes.len().checked_sub(self.lower.len())?;
        let mut at = from;
        while at <= last {
            let part = &bytes[at + self.first..=last + self.first];
            at += memchr::memchr2(byte, byte.to_ascii_uppercase(), part)?;
            if self.is_at(bytes, at) {
                return Some(at);
            }
            at += 1;
        }
        None
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn find_wide(&self, bytes: &[u8]) -> Option<usize> {
        use std::arch::x86_64::*;

        const WIDTH: usize = 32;
        // Setting this bit makes an ASCII letter lower case. Another byte with it set can read as one
        // that it is not, which the look at the whole text finds.
        let pair = [self.first, self.second].map(|place| {
            let byte = self.lower[place];
            let bit = if byte.is_ascii_alphabetic() { 0x20 } else { 0 };
            let (bit, byte) = (_mm256_set1_epi8(bit), _mm256_set1_epi8(byte as i8));
            (place, bit, byte)
        });
        let ends = bytes.len().checked_sub(self.lower.len())? + 1;
        let mut at = 0;
        while at + 2 * WIDTH <= ends {
            let masks = [at, at + WIDTH].map(|at| {
                let [first, second] = pair.map(|(place, bit, byte)| {
                    // SAFETY: `at + WIDTH` places are before `ends`, and `place` is in the text that
                    // fits at each of them, so all 32 bytes are inside `bytes`.
                    let here = unsafe { _mm256_loadu_si256(bytes.as_ptr().add(at + place).cast()) };
                    _mm256_cmpeq_epi8(_mm256_or_si256(here, bit), byte)
                });
                _mm256_movemask_epi8(_mm256_and_si256(first, second)) as u32
            });
            let mut places = u64::from(masks[0]) | u64::from(masks[1]) << WIDTH;
            while places != 0 {
                let place = at + places.trailing_zeros() as usize;
                if self.is_at(bytes, place) {
                    return Some(place);
                }
                places &= places - 1;
            }
            at += 2 * WIDTH;
        }
        self.find_from(bytes, at)
    }
}

/// The most texts one search looks for side by side.
pub const MOST_TEXTS: usize = 16;

/// The next place of any of a few texts, for a caller that goes through a file from start to end.
pub struct Next<'a> {
    texts: &'a [Text],
    /// The next place of each, from where it was last asked; the end of the file for none.
    places: [usize; MOST_TEXTS],
}

impl<'a> Next<'a> {
    /// `texts` are MOST_TEXTS at most.
    pub fn new(texts: &'a [Text]) -> Next<'a> {
        Next {
            texts,
            places: [0; MOST_TEXTS],
        }
    }

    /// The first place of one of them from `from` on, before `to`. `from` never goes back, and `to`
    /// stays.
    pub fn find(&mut self, bytes: &[u8], from: usize, to: usize) -> Option<usize> {
        let mut first = usize::MAX;
        for (text, place) in self.texts.iter().zip(&mut self.places) {
            if *place < from || (*place == 0 && from == 0) {
                *place = text.find(bytes, from, to).unwrap_or(usize::MAX);
            }
            first = first.min(*place);
        }
        (first != usize::MAX).then_some(first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The place by definition.
    fn slow(bytes: &[u8], text: &[u8], any_case: bool, bounds: [bool; 2]) -> Option<usize> {
        (0..bytes.len()).find(|at| {
            let Some(here) = bytes[*at..].get(..text.len()) else {
                return false;
            };
            let same = if any_case {
                here.eq_ignore_ascii_case(text)
            } else {
                here == text
            };
            let end = at + text.len();
            let before = at.checked_sub(1).and_then(|at| bytes.get(at));
            same && (!bounds[0] || is_edge(before, bytes.get(*at)))
                && (!bounds[1] || is_edge(bytes.get(end - 1), bytes.get(end)))
        })
    }

    #[test]
    fn a_text_is_found_where_it_stands_at_every_length_and_place() {
        // Letters, a byte that differs from one by the case bit alone, a word byte and no text.
        let alphabet = b"aAbB[{_ \xC3\n";
        let mut state = 7u32;
        let mut random = |below: usize| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 16) as usize % below
        };
        let mut found = 0;
        for round in 0..20_000 {
            let bytes: Vec<u8> = (0..random(200)).map(|_| alphabet[random(10)]).collect();
            let text: Vec<u8> = (0..1 + random(4)).map(|_| alphabet[random(9)]).collect();
            let any_case = round % 2 == 0;
            let bounds = [round % 3 == 0, round % 5 == 0];
            let finder = Text::new(&text, any_case, bounds);
            let expected = slow(&bytes, &text, any_case, bounds);
            assert_eq!(
                finder.find(&bytes, 0, bytes.len()),
                expected,
                "{text:?} {bytes:?}"
            );
            found += usize::from(expected.is_some());
            if any_case && !bytes.is_empty() {
                let alone = AnyCase::new(&text);
                let expected = slow(&bytes, &text, true, [false; 2]);
                assert_eq!(alone.find_from(&bytes, 0), expected, "{text:?} {bytes:?}");
            }
        }
        assert!(found > 5_000);
    }

    #[test]
    fn the_next_of_a_few_texts_is_the_first_of_them() {
        let bytes = b"three one two one\ntwo three";
        let texts =
            ["one", "two", "three"].map(|text| Text::new(text.as_bytes(), false, [true; 2]));
        let mut next = Next::new(&texts);
        let mut places = Vec::new();
        let mut at = 0;
        while let Some(place) = next.find(bytes, at, bytes.len()) {
            places.push(place);
            at = place + 1;
        }
        assert_eq!(places, [0, 6, 10, 14, 18, 22]);
        assert_eq!(Next::new(&texts).find(bytes, 1, 5), None);
    }
}
