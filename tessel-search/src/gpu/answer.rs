//! What the card tells of a pattern: the lines, or only which texts have one. Plain data, and the
//! way to it from the places that the card writes, so every system can test it.

/// More lines than this are not put in order: the card then tells only which texts have one, and
/// the CPU writes the part of the answer that is shown. Also the most lines that PCRE2 checks after
/// the card: with more, the CPU has the whole question.
pub const DENSE: u32 = 32_768;

/// The answer to a search.
#[derive(Clone, Debug, PartialEq)]
pub enum Told {
    /// Every line that matches.
    Lines(Answer),
    /// More than DENSE lines.
    Texts {
        /// By the place of the text in the question: whether it has a line that matches.
        hit: Vec<bool>,
        /// Lines that PCRE2 must check, as the place of the text and the byte with which the line
        /// starts: only in texts without a hit, for which nothing else is known.
        unsure: Vec<(u32, u32)>,
        /// false: the card stopped, so "hit" names some of the texts that match and not all, and
        /// "unsure" is no help.
        whole: bool,
    },
}

/// Why the card gave no answer. The CPU then has the whole question.
#[derive(Clone, Debug, PartialEq)]
pub enum Fault {
    /// The text has no place inside the limit, or the VRAM policy gave none. The engine goes on.
    Full(String),
    /// This PC has no card for this, and will not have one while this process lives.
    Unfit(String),
    /// A slot that was freed, or one of an engine that is gone.
    Stale,
    /// Too many lines for PCRE2 to check: about so many.
    TooMany(u32),
    /// The process that owns the card lives and gave no answer in time, as on a very busy PC. Drop
    /// the engine.
    Late(String),
    /// That process ended, or the driver failed. Drop the engine: that ends the process and gives
    /// the VRAM back.
    Broken(String),
}

/// Which lines of an answer PCRE2 must check before they count.
#[derive(Clone, Debug, PartialEq)]
pub enum Unsure {
    /// These, by their place in Answer::starts: lines that no thread of the card read to their end.
    /// Most often none or a few.
    Some(Vec<u32>),
    /// All of them: the pattern is one that only PCRE2 reads, and the card searched for a wider
    /// one.
    All,
}

/// Lines that match or can match, each once, in the order of the texts that the search asked for.
/// No other line matches.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    /// The texts that have such lines: the place of the text in the question, and where its lines
    /// end in "starts".
    pub texts: Vec<(u32, u32)>,
    /// For each line the byte of its text with which it starts.
    pub starts: Vec<u32>,
    pub unsure: Unsure,
}

impl Answer {
    /// The number of lines that match, when no line needs a check.
    pub fn count(&self) -> Option<usize> {
        matches!(&self.unsure, Unsure::Some(lines) if lines.is_empty()).then_some(self.starts.len())
    }

    /// Each text that has lines, with the starts of its lines.
    pub fn lines(&self) -> impl Iterator<Item = (u32, &[u32])> {
        let mut from = 0;
        self.texts.iter().map(move |(text, end)| {
            (
                *text,
                &self.starts[std::mem::replace(&mut from, *end as usize)..*end as usize],
            )
        })
    }
}

/// Where the texts of a question stand in its list of chunks.
pub struct Asked<'a> {
    /// The first chunk of each text, then the number of chunks.
    pub firsts: &'a [u32],
    /// The text of each chunk.
    pub of_chunk: &'a [u32],
    /// Bytes of a chunk, a power of 2.
    pub chunk: u32,
}

impl Asked<'_> {
    /// Which text has this place, and the byte of it. None: no text has it.
    fn text(&self, place: u32, length: impl Fn(usize) -> u32) -> Option<(u32, u32)> {
        let text = *self.of_chunk.get((place / self.chunk) as usize)?;
        let start = place - self.firsts[text as usize] * self.chunk;
        (start < length(text as usize)).then_some((text, start))
    }

    /// Which texts have a line that matches. found and open: as in answer(). whole: found names
    /// every line. Err: a place that no text has.
    pub fn texts(
        &self,
        found: &[u32],
        open: &[u32],
        whole: bool,
        length: impl Fn(usize) -> u32,
    ) -> Result<Told, u32> {
        // Up to a million places, so no more than one store for each: without a look at the length
        // of the text, and with a shift, because the size of a chunk is a power of 2.
        let shift = self.chunk.trailing_zeros();
        let mut chunks = vec![false; self.of_chunk.len()];
        for place in found {
            *chunks.get_mut((place >> shift) as usize).ok_or(*place)? = true;
        }
        let mut hit = vec![false; self.firsts.len().saturating_sub(1)];
        for (text, _) in self.of_chunk.iter().zip(&chunks).filter(|(_, hit)| **hit) {
            hit[*text as usize] = true;
        }
        let mut unsure = Vec::new();
        for place in open {
            let line = self.text(*place, &length).ok_or(*place)?;
            if !hit[line.0 as usize] {
                unsure.push(line);
            }
        }
        // The same line can come from two threads.
        unsure.sort_unstable();
        unsure.dedup();
        Ok(Told::Texts { hit, unsure, whole })
    }
}

/// What the card found, as lines of each text. found and open: places in the texts that were asked
/// for, put one after the other in chunks, in any order and perhaps twice. firsts: the first chunk
/// of each text, then the number of chunks. Err: a place that no text has.
pub fn answer(
    found: &[u32],
    open: &[u32],
    firsts: &[u32],
    chunk: u32,
    length: impl Fn(usize) -> u32,
) -> Result<Answer, u32> {
    let chunks = firsts.last().copied().unwrap_or(0);
    let mut starts = Vec::with_capacity(found.len() + open.len());
    starts.extend_from_slice(found);
    order(&mut starts, found, chunk, chunks);
    let mut unsure = open.to_vec();
    unsure.sort_unstable();
    unsure.dedup();
    // A line that is open for one thread can be one that another thread found.
    unsure.retain(|place| starts.binary_search(place).is_err());
    // Each of them goes to its place among the others, from the last one on.
    let mut end = starts.len();
    starts.resize(end + unsure.len(), 0);
    for (i, place) in unsure.iter_mut().enumerate().rev() {
        let at = starts[..end].partition_point(|other| other < place);
        starts.copy_within(at..end, at + i + 1);
        starts[at + i] = *place;
        (*place, end) = ((at + i) as u32, at);
    }
    let mut texts = Vec::new();
    let mut at = 0;
    while at < starts.len() {
        let place = u64::from(starts[at]);
        let text =
            firsts.partition_point(|first| u64::from(*first) * u64::from(chunk) <= place) - 1;
        // Past the last chunk of the last text.
        if text + 1 == firsts.len() {
            return Err(place as u32);
        }
        let from = firsts[text] * chunk;
        let end = from + length(text);
        while at < starts.len() && starts[at] < end {
            starts[at] -= from;
            at += 1;
        }
        if texts.last().is_some_and(|(_, last)| *last == at as u32) || texts.is_empty() && at == 0 {
            return Err(place as u32);
        }
        texts.push((text as u32, at as u32));
    }
    Ok(Answer {
        texts,
        starts,
        unsure: Unsure::Some(unsure),
    })
}

/// Puts places in their order, each once. out: a copy of them.
fn order(out: &mut Vec<u32>, places: &[u32], chunk: u32, chunks: u32) {
    if out.len() < 4096 {
        out.sort_unstable();
    } else {
        // A bucket for each chunk: a thread finds the lines of its own chunk in their order, so
        // little is left to move.
        let bucket = |place: u32| (place / chunk).min(chunks) as usize;
        let mut next = vec![0u32; chunks as usize + 2];
        places
            .iter()
            .for_each(|place| next[bucket(*place) + 1] += 1);
        (1..next.len()).for_each(|i| next[i] += next[i - 1]);
        for place in places {
            let to = &mut next[bucket(*place)];
            out[*to as usize] = *place;
            *to += 1;
        }
        for i in 1..out.len() {
            let mut at = i;
            while at > 0 && out[at - 1] > out[at] {
                out.swap(at - 1, at);
                at -= 1;
            }
        }
    }
    out.dedup();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_become_lines_of_their_texts_each_once() {
        // Texts of 40, 0 and 20 bytes in chunks of 32.
        let lengths = [40, 0, 20];
        let of = |found: &[u32], open: &[u32]| {
            answer(found, open, &[0, 2, 2, 3], 32, |text| lengths[text])
        };
        let got = of(&[70, 35, 0, 35], &[64, 0, 5, 5]).unwrap();
        assert_eq!(
            (got.texts.as_slice(), got.starts.as_slice()),
            (&[(0, 3), (2, 5)][..], &[0, 5, 35, 0, 6][..])
        );
        assert_eq!(got.unsure, Unsure::Some(vec![1, 3]));
        assert_eq!(got.count(), None);
        assert_eq!(
            got.lines().collect::<Vec<_>>(),
            [(0, &[0, 5, 35][..]), (2, &[0, 6][..])]
        );
        assert_eq!(of(&[], &[]).unwrap().count(), Some(0));
        assert_eq!(
            of(&[45], &[]),
            Err(45),
            "the rest of a last chunk is no text"
        );
        assert_eq!(of(&[90], &[]), Err(90));
        assert_eq!(of(&[], &[96]), Err(96), "past the last text");
    }

    #[test]
    fn many_places_are_put_in_their_order() {
        let mut seed = 5u64;
        let places: Vec<u32> = (0..20_000)
            .map(|_| {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                (seed >> 40) as u32 % (300 * 2048)
            })
            .collect();
        let mut want = places.clone();
        want.sort_unstable();
        want.dedup();
        let mut got = places.clone();
        order(&mut got, &places, 2048, 300);
        assert_eq!(got, want);
    }

    #[test]
    fn many_lines_become_the_texts_that_have_one() {
        // Texts of 40, 0, 20 and 30 bytes in chunks of 32.
        let lengths = [40, 0, 20, 30];
        let asked = Asked {
            firsts: &[0, 2, 2, 3, 4],
            of_chunk: &[0, 0, 2, 3],
            chunk: 32,
        };
        let of = |found: &[u32], open: &[u32], whole| {
            asked.texts(found, open, whole, |text| lengths[text])
        };
        // A line that no thread read to its end counts only where nothing else is known of the
        // text.
        assert_eq!(
            of(&[0, 35, 0], &[5, 101, 96, 101], true),
            Ok(Told::Texts {
                hit: vec![true, false, false, false],
                unsure: vec![(3, 0), (3, 5)],
                whole: true
            })
        );
        assert_eq!(
            of(&[70], &[], false),
            Ok(Told::Texts {
                hit: vec![false, false, true, false],
                unsure: vec![],
                whole: false
            })
        );
        assert_eq!(of(&[128], &[], true), Err(128));
        assert_eq!(
            of(&[0], &[90], true),
            Err(90),
            "the rest of a last chunk is no text"
        );
    }
}
