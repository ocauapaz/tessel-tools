//! A search that the graphics card answers: the texts it is asked for, and the lines it tells as the
//! matches of the files.
//!
//! The card holds texts, each one once, and knows no path. So the glob, the lines that PCRE2 alone
//! can decide, their numbers and the cut come after it, and only for files with a hit. A file whose
//! text is not on the card is searched as ever. Whatever goes wrong, the CPU does the whole search:
//! no answer depends on the card.

use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::sync::{Mutex, PoisonError};

use memchr::memchr;
use pcre2::bytes::Regex;
use rayon::prelude::*;

use super::{
    held, reads_too_much, Allowed, Doc, Goal, Hit, Item, Lists, Matched, Matcher, Matches,
};
use super::{Mode, Of, Part, Search, Source};
use crate::gpu::answer::{Answer, Told, Unsure, DENSE};
#[cfg(not(test))]
use crate::gpu::keeper;
use crate::gpu::layout::Slot;
use crate::grams;
use crate::index::{Files, Known, UNLISTED};
use crate::postings::Postings;
#[cfg(test)]
use tests::keeper;

/// The most text that can match, each one once, for which the CPU is as fast as the card: for plain
/// text, and for any other pattern.
const PLAIN: u64 = 2 << 20;
const OTHER: u64 = 512 << 10;

/// The most lines with a match for which the card is as fast as the CPU: it tells each line, and the
/// CPU needs only the first of a file. For plain text, and for a pattern of which one byte, or a few,
/// can be a match: no other has so many.
const PLAIN_LINES: u64 = 192 << 10;
const BYTE_LINES: u64 = 320 << 10;
const SHORT_LINES: u64 = 600 << 10;
/// How common a pattern is, so many pieces of the texts tell, or the first `LOOK` of them where it is
/// far from the limit. Each one has up to so many bytes, or a quarter of them and so many lines with a
/// match.
const PIECES: usize = 64;
const LOOK: usize = 16;
const PIECE: usize = 1024;
const PIECE_LINES: u64 = 8;

/// So many questions that the card gave back are remembered, and each one for so many searches: the
/// files change.
const GIVEN_BACK: usize = 32;
const ASK_AGAIN: usize = 64;

/// So many lines are checked by the calling thread alone: on a busy PC the others come late.
const ALONE_LINES: usize = 2048;

/// A file that cannot match, in the row of a question.
const NONE: u32 = u32::MAX;
/// A file whose text is not on the card.
const REST: u32 = u32::MAX - 1;

/// What the card gives a search.
pub(super) enum Way<'a> {
    /// The answer.
    Done(Matches<'a>),
    /// The places of the files with a match, all of them: the CPU reads those that the output shows.
    Known(Vec<usize>),
    /// Nothing: the CPU does the search.
    Cpu,
}

/// Whether the card is faster with so much text that can match.
fn route(bytes: u64, plain: bool) -> bool {
    bytes > if plain { PLAIN } else { OTHER }
}

/// A question that the card gave back, because it found more lines than PCRE2 may check after it.
/// `is_common` tells most of them from a few pieces of the texts. Near the limit it can be wrong, and
/// each search would go to the card and come back.
#[derive(PartialEq)]
struct GivenBack {
    base: String,
    within: Range<usize>,
    pattern: String,
}

/// The last ones, with the searches for which each still counts.
static GIVEN: Mutex<VecDeque<(GivenBack, usize)>> = Mutex::new(VecDeque::new());

impl GivenBack {
    fn remember(self) {
        let mut given = GIVEN.lock().unwrap_or_else(PoisonError::into_inner);
        given.retain(|(one, _)| *one != self);
        given.truncate(GIVEN_BACK - 1);
        given.push_front((self, ASK_AGAIN));
    }

    /// Whether the card gave it back a short time ago.
    fn is_known(&self) -> bool {
        let mut given = GIVEN.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(at) = given.iter().position(|(one, _)| one == self) else {
            return false;
        };
        given[at].1 -= 1;
        if given[at].1 == 0 {
            given.remove(at);
        }
        true
    }
}

/// The numbers of the texts with a block that can match, in order.
fn with_blocks<'a>(
    postings: &'a Postings,
    allowed: &'a Option<Allowed>,
) -> Box<dyn Iterator<Item = u32> + 'a> {
    let Some(allowed) = allowed else {
        return Box::new(0..postings.texts() as u32);
    };
    let mut last = None;
    let texts = allowed.blocks().map(|block| postings.text_of(block));
    Box::new(texts.filter(move |text| last.replace(*text) != Some(*text)))
}

pub(super) fn search<'a>(
    search: &Search,
    part: &Part<'a>,
    pattern: &str,
    lists: &Lists,
    mode: Mode,
    enough: usize,
) -> Way<'a> {
    let cpu = |why: &'static str| {
        keeper::cpu(why);
        Way::Cpu
    };
    let matcher = &search.matcher;
    let Lists {
        postings,
        allowed,
        row,
    } = lists;
    let listed = &row.texts;
    let goes = |bytes| route(bytes, matcher.plain);
    // The files of the part have no more than all the lists do: most searches need no closer look.
    // Common ones have enough after a few texts, and the rest is not counted.
    let mut most = 0;
    let enough_text = with_blocks(postings, allowed).any(|number| {
        most += u64::from(postings.size(number));
        goes(most)
    });
    if !enough_text {
        return cpu(keeper::FEW);
    }
    if !keeper::ready() {
        return cpu("not loaded");
    }
    let asked = GivenBack {
        base: search.base.clone(),
        within: part.within.clone(),
        pattern: pattern.to_string(),
    };
    if asked.is_known() {
        return cpu("too many lines before");
    }
    let here = &listed[part.within.clone()];
    let size = |number| u64::from(postings.size(number));
    let mut can_match = vec![false; postings.texts()];
    with_blocks(postings, allowed).for_each(|number| can_match[number as usize] = true);
    let texts = Texts::of(here, postings.texts(), |n| can_match[n as usize], size);
    let on_card = |number: &u32| postings.slot(*number) != 0;
    if !goes(texts.numbers().filter(on_card).map(size).sum()) {
        return cpu(keeper::FEW);
    }
    if is_common(part, matcher, &texts, size) {
        return cpu("very common");
    }
    let own = |place: usize| match part.files[part.within.start + place].doc.get() {
        None => Some(0),
        Some(doc) if !doc.may_match(&matcher.need) => None,
        Some(Doc::Held(kept)) => Some(kept.slot()),
        Some(_) => Some(0),
    };
    let question = texts.question(here, |number| postings.slot(number), own);
    let rest = part.within.clone().zip(&question.row);
    let rest: Vec<usize> = (rest.filter(|(_, text)| **text == REST))
        .map(|(at, _)| at)
        .collect();
    if reads_too_much(rest.iter().map(|at| &part.files[*at])) {
        return cpu("not read");
    }
    match keeper::ask(pattern, &question.slots) {
        Ok(told) => finish(search, part, &question, told, mode, enough)
            .unwrap_or_else(|| cpu("PCRE2 gave up")),
        Err(why) => {
            if why == keeper::MANY {
                asked.remember();
            }
            Way::Cpu
        }
    }
}

/// Whether so many lines match that the CPU is the faster one. A few pieces of the texts tell it.
fn is_common(part: &Part, matcher: &Matcher, texts: &Texts, size: impl Fn(u32) -> u64) -> bool {
    let limit = if matcher.plain {
        PLAIN_LINES
    } else if matcher.rust_reads() {
        match grams::shortest(&matcher.pattern) {
            Some(0 | 1) => BYTE_LINES,
            Some(2 | 3) => SHORT_LINES,
            _ => return false,
        }
    } else {
        // PCRE2 checks each line that the card finds, and the card gives it no more than these.
        u64::from(DENSE)
    };
    // A line has 16 bytes or more, taken over the texts of a folder.
    if texts.bytes / 16 < limit {
        return false;
    }
    // Text that so many lines have is in a good part of the texts.
    let has_text = matcher.plain || !matcher.rust_reads();
    if has_text && texts.count * 5 < part.within.len() {
        return false;
    }
    let Some(fast) = matcher.fast() else {
        return false;
    };
    let pieces = texts.pieces(size);
    // The lines with a match in a MB of each piece, together.
    let (mut with, mut in_mb) = (0, 0);
    for n in 0..PIECES {
        // In an order that has each part of the texts among the first ones.
        let (number, from) = pieces[n * 27 % PIECES];
        let text = text_at(part.files, part.within.start + texts.place(number));
        let from = text.len().min(from as usize);
        let (found, bytes) = count(fast, &text[from..text.len().min(from + PIECE)]);
        with += usize::from(found > 0);
        in_mb += (found << 20) / bytes.max(1);
        let seen = n + 1;
        if seen % LOOK == 0 {
            let far = if seen < PIECES { 2 } else { 1 };
            let lines = (in_mb / seen as u64 * texts.bytes) >> 20;
            // The CPU reads a text up to its first match: it is fast where most of them have one.
            let in_most = !matcher.rust_reads() || with * 8 >= seen * 5;
            if in_most && lines >= limit * far {
                return true;
            }
            if lines * far < limit {
                return false;
            }
        }
    }
    false
}

/// How many lines of a piece of a text have a match, and the bytes read to know it.
fn count(fast: &regex::bytes::Regex, piece: &[u8]) -> (u64, u64) {
    let (mut lines, mut at) = (0, 0);
    while lines < PIECE_LINES || at < PIECE / 4 {
        let Some(found) = fast.find_at(piece, at) else {
            at = piece.len();
            break;
        };
        lines += 1;
        at = found.start() + line_at(piece, found.start()).len() + 1;
        if at >= piece.len() {
            break;
        }
    }
    (lines, at as u64)
}

/// The texts of the posting lists that a part of the files has and that can match.
struct Texts {
    /// By the number of a text `REST` for one of them, else `NONE`.
    marks: Vec<u32>,
    /// By the number of a text the place of a file with it, in the part.
    places: Vec<u32>,
    /// How many they are, and their bytes.
    count: usize,
    bytes: u64,
}

impl Texts {
    fn of(
        listed: &[Known],
        texts: usize,
        can_match: impl Fn(u32) -> bool,
        size: impl Fn(u32) -> u64,
    ) -> Texts {
        let (mut marks, mut places) = (vec![NONE; texts], vec![0; texts]);
        let (mut count, mut bytes) = (0, 0);
        for (place, number) in listed.iter().enumerate() {
            if let Some(mark) = marks.get_mut(*number as usize) {
                if *mark == NONE && can_match(*number) {
                    *mark = REST;
                    places[*number as usize] = place as u32;
                    count += 1;
                    bytes += size(*number);
                }
            }
        }
        Texts {
            marks,
            places,
            count,
            bytes,
        }
    }

    fn numbers(&self) -> impl Iterator<Item = u32> + '_ {
        let marks = self.marks.iter().enumerate();
        marks.filter_map(|(number, mark)| (*mark == REST).then_some(number as u32))
    }

    fn place(&self, number: u32) -> usize {
        self.places[number as usize] as usize
    }

    /// The number of a text and a byte of it, `PIECES` times: as far from one another as if the texts
    /// were one.
    fn pieces(&self, size: impl Fn(u32) -> u64) -> Vec<(u32, u64)> {
        let step = self.bytes / PIECES as u64;
        let (mut pieces, mut start, mut next) = (Vec::with_capacity(PIECES + 1), 0, step / 2);
        for number in self.numbers() {
            let end = start + size(number);
            while next < end {
                pieces.push((number, next - start));
                next += step;
            }
            start = end;
        }
        pieces
    }

    /// `slot` tells that of a text of the lists. `own` tells that of the file at a place, where the
    /// lists do not have it, and None where it cannot match.
    fn question(
        self,
        listed: &[Known],
        slot: impl Fn(u32) -> u64,
        own: impl Fn(usize) -> Option<u64>,
    ) -> Question {
        let mut marks = self.marks;
        let mut slots = Vec::new();
        for (number, mark) in marks.iter_mut().enumerate() {
            if *mark == REST {
                if let Some(slot) = Slot::of(slot(number as u32)) {
                    *mark = slots.len() as u32;
                    slots.push(slot);
                }
            }
        }
        let mut new = HashMap::new();
        let row = listed.iter().enumerate().map(|(place, number)| {
            if let Some(mark) = marks.get(*number as usize) {
                return *mark;
            }
            let own = (*number == UNLISTED).then(|| own(place)).flatten();
            own.map_or(NONE, |bits| match Slot::of(bits) {
                None => REST,
                Some(slot) => *new.entry(bits).or_insert_with(|| {
                    slots.push(slot);
                    slots.len() as u32 - 1
                }),
            })
        });
        let row = row.collect();
        Question { slots, row }
    }
}

/// What a search asks the card.
struct Question {
    /// The texts, each one once: those of the posting lists in the order of their numbers, so that two
    /// searches of the same files ask for the same list and the card gets it once.
    slots: Vec<Slot>,
    /// For each file the place of its text in `slots`, `REST` or `NONE`.
    row: Vec<u32>,
}

/// The answer of a search, from what the card told. None where the CPU must do it: PCRE2 gave up on a
/// line, and it alone knows what a search tells then.
fn finish<'a>(
    search: &Search,
    part: &Part<'a>,
    question: &Question,
    told: Told,
    mode: Mode,
    enough: usize,
) -> Option<Way<'a>> {
    let lines = matches!(told, Told::Lines(_)) && mode != Mode::Files;
    let rest = rest(search, part, question, !lines)?;
    let matcher = &search.matcher;
    match told {
        Told::Lines(answer) => {
            join(part, question, &answer, rest, matcher, mode, enough).map(Way::Done)
        }
        Told::Texts {
            hit,
            unsure,
            whole: true,
        } => {
            let rest = rest.iter().map(|(at, _)| *at);
            known(part, question, &hit, &unsure, rest, matcher).map(Way::Known)
        }
        Told::Texts { whole: false, .. } => Some(Way::Cpu),
    }
}

/// The files with a match whose text is not on the card: one that is too big to hold, past the limit,
/// or that just changed.
fn rest<'a>(
    search: &Search,
    part: &Part<'a>,
    question: &Question,
    first_only: bool,
) -> Option<Vec<(usize, Matched<'a>)>> {
    let matcher = &search.matcher;
    let files = part.files;
    let rest = part.within.clone().zip(&question.row);
    let places: Vec<usize> = rest
        .filter(|(at, text)| **text == REST && is_wanted(part, *at))
        .map(|(at, _)| at)
        .collect();
    let item = |at: &usize| Item {
        of: Of::Entry(&files[*at]),
        blocks: None,
    };
    let items: Vec<Item> = places.iter().map(item).collect();
    let goal = Goal {
        first_only,
        room: usize::MAX,
    };
    let asked: Vec<&Item> = items.iter().collect();
    let alone = matcher.alone_bytes();
    let held = |at: &usize| Some(files[*at].doc.get()?.text()?.len());
    let alone = (places.iter().map(held).sum::<Option<usize>>()).is_some_and(|held| held <= alone);
    let (found, failed) = search.ask_each(&asked, alone, |item, fast, hits| {
        search.matched(item, fast, goal, hits)
    });
    if failed.is_some() {
        return None;
    }
    let found = places.into_iter().zip(found);
    Some(
        found
            .filter_map(|(at, matched)| Some((at, matched?)))
            .collect(),
    )
}

fn is_wanted(part: &Part, at: usize) -> bool {
    part.wanted
        .is_none_or(|wanted| wanted(part.files.names().get(at)))
}

fn text_at(files: &Files, at: usize) -> &[u8] {
    held(&files[at].doc).map_or(&[], |kept| &kept.bytes)
}

/// The line of a text that starts at a byte of it.
fn line_at(text: &[u8], start: usize) -> &[u8] {
    let rest = &text[start..];
    &rest[..memchr(b'\n', rest).unwrap_or(rest.len())]
}

/// Which of these lines match alone, each one told by the place of a file and its first byte. None
/// where PCRE2 gives up on one.
fn checked(files: &Files, matcher: &Matcher, lines: &[(usize, u32)]) -> Option<Vec<bool>> {
    let holds = |regex: Option<&Regex>, (at, start): &(usize, u32)| {
        let line = line_at(text_at(files, *at), *start as usize);
        match regex {
            Some(regex) => regex.is_match(line).ok(),
            // A pattern that is nothing but texts has no PCRE2.
            None => {
                let (goal, mut hits) = (
                    Goal {
                        first_only: true,
                        room: usize::MAX,
                    },
                    Vec::new(),
                );
                let asked = matcher.lines(None, line, 0..line.len(), goal, &mut hits);
                asked.ok().map(|_| !hits.is_empty())
            }
        }
    };
    let regex = matcher.regex.as_ref();
    if lines.len() <= ALONE_LINES {
        return lines.iter().map(|line| holds(regex, line)).collect();
    }
    lines
        .par_iter()
        .with_min_len(128)
        // Each thread its own clone: threads that share one wait on its pool.
        .map_init(|| regex.cloned(), |regex, line| holds(regex.as_ref(), line))
        .collect()
}

/// The files, in their order, that the glob allows and that can have a match: with what `group` has
/// for the text of each, or `REST` for one of `rest`, of which the glob was asked.
fn places(
    part: &Part,
    row: &[u32],
    group: &[u32],
    rest: impl Iterator<Item = usize>,
) -> Vec<(usize, u32)> {
    let mut rest = rest.peekable();
    let mut places = Vec::new();
    for (at, text) in part.within.clone().zip(row) {
        let group = match *text {
            NONE => NONE,
            REST => rest.next_if_eq(&at).map_or(NONE, |_| REST),
            text => group[text as usize],
        };
        if group == REST || group != NONE && is_wanted(part, at) {
            places.push((at, group));
        }
    }
    places
}

/// The matches of the files, from the lines that the card found and those in `rest`. None as in
/// `finish`.
fn join<'a>(
    part: &Part<'a>,
    question: &Question,
    answer: &Answer,
    rest: Vec<(usize, Matched<'a>)>,
    matcher: &Matcher,
    mode: Mode,
    enough: usize,
) -> Option<Matches<'a>> {
    let files = part.files;
    // The place in the answer of each text that has lines.
    let mut group = vec![NONE; question.slots.len()];
    for (at, (text, _)) in answer.texts.iter().enumerate() {
        group[*text as usize] = at as u32;
    }
    let lines_of = |group: usize| {
        let from = group.checked_sub(1).map_or(0, |last| answer.texts[last].1);
        from as usize..answer.texts[group].1 as usize
    };
    let at_rest = rest.iter().map(|(at, _)| *at);
    let places = places(part, &question.row, &group, at_rest);
    let refused = refused(files, answer, &places, lines_of, matcher)?;
    let holds = |line: &usize| refused.is_empty() || !refused[*line];

    let mut rest = rest.into_iter();
    let (mut shown, mut more, mut written) = (Vec::new(), Vec::new(), 0);
    for (at, group) in places {
        let matched = if group == REST {
            rest.next()?.1
        } else {
            let mut lines = lines_of(group as usize).filter(holds).peekable();
            if lines.peek().is_none() {
                continue;
            }
            if written > enough {
                more.push(&files[at]);
                continue;
            }
            let most = if mode == Mode::Files { 1 } else { usize::MAX };
            let kept = held(&files[at].doc)?;
            let starts = lines.take(most).map(|line| answer.starts[line] as usize);
            Matched {
                hits: hits(&kept.bytes, starts, mode),
                source: Source::Held(kept),
            }
        };
        if written > enough {
            more.push(&files[at]);
            continue;
        }
        written += files[at].path.len();
        if mode == Mode::Lines {
            written += matched.hits.iter().map(Hit::least_bytes).sum::<usize>();
        }
        shown.push((&files[at], matched));
    }
    Some(Matches {
        files: shown,
        more,
        whole: true,
    })
}

/// For each line of an answer whether PCRE2 says that it does not match; empty where it refuses
/// none. It is asked once for each line that the card is not sure of, in a text that a file needs.
fn refused(
    files: &Files,
    answer: &Answer,
    places: &[(usize, u32)],
    lines_of: impl Fn(usize) -> Range<usize>,
    matcher: &Matcher,
) -> Option<Vec<bool>> {
    if matches!(&answer.unsure, Unsure::Some(lines) if lines.is_empty()) {
        return Some(Vec::new());
    }
    let mut file_of = vec![None; answer.texts.len()];
    for (at, group) in places.iter().filter(|(_, group)| *group != REST) {
        file_of[*group as usize].get_or_insert(*at);
    }
    let (mut lines, mut asked) = (Vec::new(), Vec::new());
    let mut ask = |file: usize, line: usize| {
        lines.push(line);
        asked.push((file, answer.starts[line]));
    };
    match &answer.unsure {
        Unsure::All => {
            for (group, file) in file_of.iter().enumerate() {
                if let Some(file) = file {
                    lines_of(group).for_each(|line| ask(*file, line));
                }
            }
        }
        Unsure::Some(unsure) => {
            for line in unsure {
                let group = answer.texts.partition_point(|(_, end)| end <= line);
                if let Some(file) = file_of[group] {
                    ask(file, *line as usize);
                }
            }
        }
    }
    let mut refused = Vec::new();
    for (line, holds) in lines.into_iter().zip(checked(files, matcher, &asked)?) {
        if !holds {
            refused.resize(answer.starts.len(), false);
            refused[line] = true;
        }
    }
    Some(refused)
}

/// The lines of a text that start at these bytes. Only `Mode::Lines` shows them, so the others get
/// no end.
fn hits(text: &[u8], starts: impl Iterator<Item = usize>, mode: Mode) -> Vec<Hit> {
    let end = |start| match mode {
        Mode::Lines => start + line_at(text, start).len(),
        Mode::Count | Mode::Files => start,
    };
    starts
        .map(|start| Hit {
            start,
            end: end(start),
        })
        .collect()
}

/// The files with a match, in their order, where the card told only which texts have one. None as in
/// `finish`.
fn known(
    part: &Part,
    question: &Question,
    hit: &[bool],
    unsure: &[(u32, u32)],
    rest: impl Iterator<Item = usize>,
    matcher: &Matcher,
) -> Option<Vec<usize>> {
    const SURE: u32 = 0;
    const OPEN: u32 = 1;
    let mut group: Vec<u32> = hit
        .iter()
        .map(|hit| if *hit { SURE } else { NONE })
        .collect();
    for (text, _) in unsure {
        let group = &mut group[*text as usize];
        if *group == NONE {
            *group = OPEN;
        }
    }
    let mut places = places(part, &question.row, &group, rest);
    let text_of = |at: usize| question.row[at - part.within.start];
    let mut file_of = HashMap::new();
    for (at, _) in places.iter().filter(|(_, group)| *group == OPEN) {
        file_of.entry(text_of(*at)).or_insert(*at);
    }
    if !file_of.is_empty() {
        let asked = unsure.iter().filter_map(|(text, start)| {
            let file = file_of.get(text)?;
            Some((*text, (*file, *start)))
        });
        let (texts, lines): (Vec<u32>, Vec<(usize, u32)>) = asked.unzip();
        for (text, holds) in texts.into_iter().zip(checked(part.files, matcher, &lines)?) {
            if holds {
                group[text as usize] = SURE;
            }
        }
        places.retain(|(at, was)| *was != OPEN || group[text_of(*at) as usize] == SURE);
    }
    Some(places.into_iter().map(|(at, _)| at).collect())
}

#[cfg(test)]
mod tests {
    use super::super::{collected, read, search_part, write_file};
    use super::*;
    use crate::index::BINARY;
    use crate::texts::{self, Kept};
    use std::cell::Cell;
    use std::path::Path;
    use std::rc::Rc;
    use std::sync::Arc;

    /// In the place of the card's own keeper: what a test gives its thread for a card.
    pub(super) mod keeper {
        use super::{Slot, Told};
        use std::cell::RefCell;

        type Card = Box<dyn Fn(&str, &[Slot]) -> Result<Told, &'static str>>;

        thread_local! {
            pub static CARD: RefCell<Option<Card>> = const { RefCell::new(None) };
            /// Why the CPU did the last search.
            pub static WHY: RefCell<Option<&'static str>> = const { RefCell::new(None) };
        }

        pub const FEW: &str = "few";
        pub const MANY: &str = "many";

        pub fn ready() -> bool {
            CARD.with_borrow(Option::is_some)
        }

        pub fn ask(pattern: &str, texts: &[Slot]) -> Result<Told, &'static str> {
            CARD.with_borrow(|card| card.as_ref().ok_or("no card")?(pattern, texts))
        }

        pub fn cpu(why: &'static str) {
            WHY.set(Some(why));
        }
    }

    /// More than any output here has.
    const UNCUT: usize = 1 << 40;

    struct Random(u64);

    impl Random {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as usize % n
        }

        /// Once in `n` times.
        fn once_in(&mut self, n: usize) -> bool {
            self.below(n) == 0
        }

        fn pick<T: Copy>(&mut self, of: &[T]) -> T {
            of[self.below(of.len())]
        }
    }

    fn held(text: &[u8]) -> Arc<Kept> {
        texts::keep(text.to_vec()).unwrap_or_else(|_| panic!("not held"))
    }

    fn text(random: &mut Random) -> Vec<u8> {
        const WORDS: [&[u8]; 22] = [
            b"local ",
            b"foo",
            b"bar",
            b"end",
            b"x",
            b" ",
            b"\t",
            b"=",
            b"42",
            b"7",
            b"\"a\"",
            b"aa",
            b"\xc3\xa9",
            b"\xff",
            b"\r",
            b"Foo",
            b"(",
            b")",
            b"foo bar",
            b"--",
            b"_",
            b"\n",
        ];
        let mut text = Vec::new();
        for _ in 0..random.pick(&[0, 1, 3, 8, 30]) {
            for _ in 0..random.pick(&[0, 1, 2, 5, 9, 40]) {
                text.extend(random.pick(&WORDS));
            }
            text.extend(random.pick::<&[u8]>(&[b"\n", b"\n", b"\n", b"\r\n"]));
        }
        if random.once_in(3) {
            text.pop();
        }
        text
    }

    fn pattern(random: &mut Random) -> String {
        const WHOLE: [&str; 24] = [
            "foo",
            "local",
            "(?i)foo",
            "o",
            "",
            "^",
            "$",
            "^$",
            r"\r$",
            r"\bfoo\b",
            r"\d+",
            r"\s+$",
            "foo|bar",
            r"(\w)\1",
            r"(\w+) \1",
            "(?<!x)foo",
            "(?<=foo )bar",
            "foo(?=.*end)",
            "foo(?!.*end)",
            r"^(?!local).*foo",
            r"\Afoo",
            r"end\z",
            "[^\\x00-\\x7F]",
            r"(?>fo+)b",
        ];
        const PARTS: [&str; 20] = [
            "foo", "bar", "a", "x", r"\w", r"\d", r"\s", ".", "[a-f]", "[^o]", "(o|a)", "(foo|=)",
            r"\b", "^", "$", r"\(", "end", " ", "(?=b)", "(?<!o)",
        ];
        const TIMES: [&str; 9] = ["", "", "", "", "*", "+", "?", "{2}", "{1,3}"];
        if random.once_in(3) {
            return random.pick(&WHOLE).to_string();
        }
        (0..=random.below(4))
            .map(|_| [random.pick(&PARTS), random.pick(&TIMES)].concat())
            .collect()
    }

    /// Files that stand on no disk, and what the posting lists and the card have of them.
    struct Corpus {
        files: Files,
        texts: Vec<Arc<Kept>>,
        listed: Vec<Known>,
        /// By the number of a text, 0 where it is not on the card.
        slots: Vec<u64>,
    }

    impl Corpus {
        fn new(random: &mut Random) -> Corpus {
            let texts: Vec<Arc<Kept>> = (0..random.pick(&[1, 4, 20, 60]))
                .map(|_| held(&text(random)))
                .collect();
            let far = random.pick(&[2, 5, 1000]);
            let slots = (0..texts.len() as u64)
                .map(|n| match random.once_in(far) {
                    true => 0,
                    false => 7 << 32 | n,
                })
                .collect();
            let mut listed = Vec::new();
            let mut named = Vec::new();
            for n in 0..random.pick(&[1, 7, 40, 40, 450]) {
                let path = format!("{}/{n:03}.{}", n % 3, random.pick(&["rs", "ts", "lua"]));
                let number = random.below(texts.len());
                let (doc, known) = match random.below(20) {
                    0 => (Doc::Binary, BINARY),
                    1 | 2 => (Doc::Held(Arc::clone(&texts[number])), UNLISTED),
                    _ => (Doc::Held(Arc::clone(&texts[number])), number as u32),
                };
                named.push((path, doc));
                listed.push(known);
            }
            Corpus {
                files: Files::of_docs(named),
                texts,
                listed,
                slots,
            }
        }

        fn number_at(&self, at: usize) -> usize {
            let Some(Doc::Held(kept)) = self.files[at].doc.get() else {
                panic!("no text");
            };
            let same = |text: &Arc<Kept>| Arc::ptr_eq(text, kept);
            self.texts.iter().position(same).expect("a text")
        }

        fn question(&self, part: &Part, matcher: &Matcher) -> Question {
            let listed = &self.listed[part.within.clone()];
            let own = |place: usize| {
                let at = part.within.start + place;
                let doc = part.files[at].doc.get()?;
                (doc.may_match(&matcher.need)).then(|| self.slots[self.number_at(at)])
            };
            let can_match = |number| matcher.need.allows(&self.texts[number as usize].grams);
            Texts::of(listed, self.texts.len(), can_match, |_| 0).question(
                listed,
                |number| self.slots[number as usize],
                own,
            )
        }

        /// The text of each slot of a question.
        fn asked(&self, question: &Question) -> Vec<&[u8]> {
            let of = |slot: &Slot| &*self.texts[slot.bits() as u32 as usize].bytes;
            question.slots.iter().map(of).collect()
        }
    }

    /// The bytes at which the lines of a text start.
    fn starts(text: &[u8]) -> Vec<u32> {
        let mut starts = vec![0];
        starts.extend(memchr::memchr_iter(b'\n', text).map(|at| at as u32 + 1));
        starts.retain(|start| (*start as usize) < text.len());
        starts
    }

    /// What a card that makes no fault can tell: `wide` as for a pattern that PCRE2 alone reads.
    fn told_lines(texts: &[&[u8]], matcher: &Matcher, wide: bool, random: &mut Random) -> Answer {
        let mut answer = Answer {
            texts: Vec::new(),
            starts: Vec::new(),
            unsure: Unsure::All,
        };
        let mut unsure = Vec::new();
        for (at, text) in texts.iter().enumerate() {
            let hits = all_lines(matcher, text);
            for start in starts(text) {
                let hit = (hits.binary_search_by_key(&(start as usize), |hit| hit.start)).is_ok();
                let open = random.once_in(6);
                if hit || open {
                    if open {
                        unsure.push(answer.starts.len() as u32);
                    }
                    answer.starts.push(start);
                }
            }
            let end = answer.starts.len() as u32;
            if end > answer.texts.last().map_or(0, |(_, end)| *end) {
                answer.texts.push((at as u32, end));
            }
        }
        if !wide {
            answer.unsure = Unsure::Some(unsure);
        }
        answer
    }

    /// Which texts have a hit, and the lines to check in the others.
    fn told_texts(answer: &Answer, texts: usize) -> (Vec<bool>, Vec<(u32, u32)>) {
        let mut hit = vec![false; texts];
        let mut open = Vec::new();
        let mut from = 0;
        for (text, end) in &answer.texts {
            let of = |line: &u32| match &answer.unsure {
                Unsure::All => true,
                Unsure::Some(unsure) => unsure.binary_search(line).is_ok(),
            };
            let lines = from..*end;
            from = *end;
            if lines.clone().all(|line| of(&line)) {
                open.extend(lines.map(|line| (*text, answer.starts[line as usize])));
            } else {
                hit[*text as usize] = true;
            }
        }
        (hit, open)
    }

    /// Each line of a text that matches, as the CPU finds them.
    fn all_lines(matcher: &Matcher, text: &[u8]) -> Vec<Hit> {
        let (goal, mut hits) = (
            Goal {
                first_only: false,
                room: usize::MAX,
            },
            Vec::new(),
        );
        let asked = matcher.lines(None, text, 0..text.len(), goal, &mut hits);
        asked.expect("scan");
        hits
    }

    fn search_of(matcher: Matcher) -> Search<'static> {
        Search {
            base: String::new(),
            matcher,
            allowed: None,
        }
    }

    /// The output as the MCP server writes it: cut at `enough` bytes, with the number of files past it.
    fn shown(found: &Matches, mode: Mode, context: usize, enough: usize) -> String {
        let mut out = String::new();
        for (at, (entry, matched)) in found.files.iter().enumerate() {
            out.push_str("\n\n");
            let mut part = Vec::new();
            let (path, source, hits) = (&entry.path, &matched.source, &matched.hits);
            write_file(&mut part, path, source, hits, mode, context, enough);
            out.push_str(&String::from_utf8_lossy(&part));
            if out.len() > enough {
                let mut cut = enough;
                while !out.is_char_boundary(cut) {
                    cut -= 1;
                }
                out.truncate(cut);
                let more = found.files.len() - at + found.more.len();
                return format!("{out} and {more} more, whole: {}", found.whole);
            }
        }
        out
    }

    /// The files with a match, those past the cut too.
    fn names<'a>(found: &Matches<'a>) -> Vec<&'a str> {
        let shown = found.files.iter().map(|(entry, _)| *entry);
        let all = shown.chain(found.more.iter().copied());
        all.map(|entry| entry.path.as_str()).collect()
    }

    /// What a case had in it: files with a match, a cut, a text that is not on the card, a line that the
    /// card is not sure of, and one of those that does not match.
    type Had = [bool; 5];

    /// One pattern on one corpus. None: PCRE2 does not take the pattern.
    fn case(corpus: &Corpus, random: &mut Random) -> Option<Had> {
        let pattern = pattern(random);
        let search = search_of(Matcher::new(&pattern, None).ok()?);
        let matcher = &search.matcher;
        let from = random.pick(&[0, 0, corpus.files.len() / 3]);
        let within =
            from..corpus.files.len() - random.pick(&[0, 0, (corpus.files.len() - from) / 2]);
        let glob = random.pick(&["", "", ".ts", "1/"]);
        let wanted = |name: &str| name.contains(glob);
        let part = || Part {
            files: &corpus.files,
            within: within.clone(),
            wanted: (!glob.is_empty()).then_some(&wanted as _),
        };
        let mode = random.pick(&[Mode::Lines, Mode::Lines, Mode::Count, Mode::Files]);
        let enough = random.pick(&[0, 60, 700, 4000, UNCUT]);
        let context = random.pick(&[0, 0, 1, 3]);
        let label = format!("{pattern:?} {mode:?} {within:?} {glob:?} cut at {enough}");
        let ask = |enough| -> Matches {
            search_part(Path::new(""), part(), &pattern, mode, enough).expect("search")
        };
        let all = ask(UNCUT);
        let cut = ask(enough);
        assert_eq!(names(&cut), names(&all), "{label}");

        let on_cpu = part;
        let part = part();
        let question = corpus.question(&part, matcher);
        let asked = corpus.asked(&question);
        let answer = told_lines(&asked, matcher, random.once_in(3), random);
        let (hit, open) = told_texts(&answer, asked.len());
        let lines: usize = asked
            .iter()
            .map(|text| all_lines(matcher, text).len())
            .sum();
        let open_lines = answer.unsure != Unsure::Some(Vec::new());
        let wrong_lines = lines < answer.starts.len();
        let finish = |told| finish(&search, &part, &question, told, mode, enough);
        let Some(Way::Done(found)) = finish(Told::Lines(answer)) else {
            panic!("{label}");
        };
        assert_eq!(names(&found), names(&all), "{label}");
        let cpu = shown(&cut, mode, context, enough);
        assert_eq!(shown(&found, mode, context, enough), cpu, "{label}");

        let told = Told::Texts {
            hit,
            unsure: open,
            whole: true,
        };
        let Some(Way::Known(known)) = finish(told) else {
            panic!("{label}");
        };
        let paths: Vec<&str> = (known.iter().map(|at| &*corpus.files[*at].path)).collect();
        assert_eq!(paths, names(&all), "{label}");
        let read = collected(|show| read(&search, on_cpu(), None, Some(known), mode, enough, show));
        let read = read.expect("search");
        assert_eq!(names(&read), names(&all), "{label}");
        assert_eq!(shown(&read, mode, context, enough), cpu, "{label}");
        let had = [
            !all.files.is_empty(),
            !found.more.is_empty(),
            question.row.contains(&REST),
            open_lines,
            wrong_lines,
        ];
        Some(had)
    }

    /// So many cases on each of eight threads.
    fn compare(cases: usize) {
        let run = |seed: u64| {
            let mut random = Random(0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(seed));
            let (mut done, mut sums) = (0, [0; 5]);
            while done < cases {
                let corpus = Corpus::new(&mut random);
                for had in (0..40).filter_map(|_| case(&corpus, &mut random)) {
                    done += 1;
                    for (sum, had) in sums.iter_mut().zip(had) {
                        *sum += usize::from(had);
                    }
                }
            }
            sums
        };
        let sums = std::thread::scope(|scope| {
            let threads: Vec<_> = (1..=8).map(|seed| scope.spawn(move || run(seed))).collect();
            let ended = threads.into_iter().map(|thread| thread.join());
            ended.fold([0; 5], |sums, one| {
                let one = one.expect("each case is equal");
                std::array::from_fn(|at| sums[at] + one[at])
            })
        });
        // The generator makes what it is there for.
        println!("{} cases: {sums:?}", cases * 8);
        assert!(sums.iter().all(|sum| *sum > cases / 20), "{sums:?}");
    }

    #[test]
    fn what_the_card_tells_gives_the_files_and_lines_that_the_cpu_finds() {
        compare(250);
    }

    #[test]
    #[ignore = "takes a minute"]
    fn what_the_card_tells_gives_what_the_cpu_finds_in_many_cases() {
        compare(12_500);
    }

    #[test]
    fn little_text_goes_to_the_cpu() {
        assert!(!route(PLAIN, true) && route(PLAIN + 1, true));
        assert!(!route(OTHER, false) && route(OTHER + 1, false));
    }

    /// Whether `pattern` is very common in `files` files, of which one in `with` has the text `some`
    /// and the others `other`.
    fn common(pattern: &str, files: usize, with: usize, some: &str, other: &str) -> bool {
        const SIZE: usize = 64 << 10;
        let text = |line: &str| held(line.repeat(SIZE / line.len()).as_bytes());
        let texts = [text(some), text(other)];
        let of = |n: usize| &texts[(n % with).min(1)];
        let named = (0..files).map(|n| (n.to_string(), Doc::Held(Arc::clone(of(n)))));
        let files = Files::of_docs(named.collect());
        let listed: Vec<Known> = (0..files.len() as u32).collect();
        let matcher = Matcher::new(pattern, None).expect("pattern");
        let size = |number: u32| of(number as usize).bytes.len() as u64;
        let texts = Texts::of(&listed, files.len(), |_| true, size);
        is_common(&Part::from(&files), &matcher, &texts, size)
    }

    #[test]
    fn a_pattern_in_very_many_lines_of_most_files_goes_to_the_cpu() {
        let line = |bytes: usize| format!("{}=\n", " ".repeat(bytes - 2));
        let none = " ".repeat(20) + "\n";
        // Of 80 texts with 64 KB, 196,608 lines are lines of 27 bytes.
        assert!(common("=", 80, 1, &line(25), &none));
        assert!(!common("=", 80, 1, &line(29), &none));
        // Twice as many lines, but in one file of two.
        assert!(!common("=", 160, 2, &line(12), &none));
        // Less text than can have so many.
        assert!(!common("=", 40, 1, "=\n", &none));
        // One byte: in 100 texts, 327,680 lines are lines of 20 bytes.
        assert!(common("[=~]", 100, 1, &line(18), &none));
        assert!(!common("[=~]", 100, 1, &line(22), &none));
        // A few bytes: in 160 texts, 614,400 lines are lines of 17 bytes.
        assert!(common("[ ][=~]", 160, 1, &line(16), &none));
        assert!(!common("[ ][=~]", 160, 1, &line(19), &none));
        // More bytes, which no such text has by chance, and a line end, for which the CPU reads each
        // line whole.
        assert!(!common("[ ]{3}[=~]", 160, 1, &line(16), &none));
        assert!(!common("[=~]$", 160, 1, &line(16), &none));
        // One that PCRE2 alone reads: in 80 texts, 32,768 lines are lines of 160 bytes.
        assert!(common("(?<!~)  =", 80, 1, &line(140), &none));
        assert!(!common("(?<!~)  =", 80, 1, &line(185), &none));
        assert!(common("(?<!~)  =", 160, 2, &line(140), &none));
    }

    #[test]
    fn a_search_asks_the_card_where_it_is_faster_and_tells_the_same() {
        let _alone = texts::alone_with_the_card();
        let root = std::env::temp_dir().join(format!("tessel-search-way-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("folder");
        for n in 0..450 {
            let rare = ["a needle", "no"][n % 2];
            let text = format!("{rare} {n}\n{}", "k = 1\n".repeat(1700));
            std::fs::write(
                root.join(format!("{n:03}.{}", ["rs", "ts"][n % 3 / 2])),
                text,
            )
            .expect("file");
        }
        let index = crate::index::Index::open(&root, crate::walk::Rules::Any);
        index.warm().expect("warm");
        texts::build();
        let wanted = |name: &str| name.ends_with(".rs");
        // The answer, why the CPU gave it, and how many texts the card was asked for.
        let ask = |pattern: &str, within: Range<usize>, enough| {
            let files = index.snapshot().expect("files");
            let part = Part {
                files: &files,
                within,
                wanted: Some(&wanted),
            };
            keeper::WHY.set(None);
            ASKED.set(0);
            let found = index.search(part, pattern, Mode::Lines, enough);
            let text = shown(&found.expect("search"), Mode::Lines, 0, enough);
            (text, keeper::WHY.take(), ASKED.get())
        };
        thread_local!(static ASKED: Cell<usize> = const { Cell::new(0) });
        let questions = [
            (r"needle \d", 0..450, UNCUT),
            (r"needle \d", 0..450, 900),
            (r"needle \d*[24]$", 100..400, UNCUT),
            (r"(?<!a )\bno \d", 0..450, 900),
            ("k = ", 0..280, UNCUT),
            ("k = ", 0..280, 900),
        ];
        let on_cpu = questions
            .clone()
            .map(|(pattern, within, enough)| ask(pattern, within, enough));
        assert!(on_cpu.iter().all(|(text, _, _)| text.len() > 500));
        assert!(on_cpu
            .iter()
            .all(|(_, why, asked)| (*why, *asked) == (Some("not loaded"), 0)));

        // A card that has none of the texts yet.
        keeper::CARD.set(Some(Box::new(|_, _| panic!("asked"))));
        assert_eq!(ask(r"needle \d", 0..450, UNCUT).1, Some("few"));
        keeper::CARD.set(None);

        // New files, which the posting lists do not have, behind a part that starts in the middle.
        for n in 450..480 {
            let text = format!("{}a needle {n}\n", "k = 1\n".repeat(1700));
            std::fs::write(root.join(format!("{n}.rs")), text).expect("file");
        }
        let new_on_cpu = ask(r"\bn\w+ \d", 380..480, UNCUT).0;
        let all_on_cpu = ask(r"needle \d", 0..480, UNCUT).0;

        // Each text gets a slot, but for one of ten.
        let files = index.snapshot().expect("files");
        let mut on_card = Vec::new();
        for (n, entry) in files.iter().enumerate() {
            let Some(Doc::Held(kept)) = entry.doc.get() else {
                panic!("not held");
            };
            if n % 10 > 0 {
                texts::show(kept, 7 << 32 | on_card.len() as u64);
                on_card.push(Arc::clone(kept));
            }
        }
        for lines in [true, false] {
            let on_card = on_card.clone();
            let card = move |pattern: &str, slots: &[Slot]| {
                ASKED.set(slots.len());
                let text = |slot: &Slot| &*on_card[slot.bits() as u32 as usize].bytes;
                let asked: Vec<&[u8]> = slots.iter().map(text).collect();
                let matcher = Matcher::new(pattern, None).expect("pattern");
                let answer = told_lines(&asked, &matcher, false, &mut Random(9));
                let (hit, unsure) = told_texts(&answer, asked.len());
                Ok(match lines {
                    true => Told::Lines(answer),
                    false => Told::Texts {
                        hit,
                        unsure,
                        whole: true,
                    },
                })
            };
            keeper::CARD.set(Some(Box::new(card)));
            for ((pattern, within, enough), cpu) in questions.clone().into_iter().zip(&on_cpu) {
                let (text, why, asked) = ask(pattern, within, enough);
                // Not assert_eq: the texts are long.
                assert!(text == cpu.0, "{pattern}");
                assert!(why.is_none() && asked > 100, "{pattern}: {why:?} {asked}");
            }
            let (text, why, asked) = ask(r"\bn\w+ \d", 380..480, UNCUT);
            assert!(
                text == new_on_cpu && why.is_none() && asked > 50,
                "{why:?} {asked}"
            );
            // Too little text, and too many lines.
            for (pattern, why) in [("a needle 12", "few"), ("=", "very common")] {
                let (_, told, asked) = ask(pattern, 0..450, 900);
                assert_eq!((told, asked), (Some(why), 0), "{pattern}");
            }
        }

        // A new file that no search has read, with more text than a search reads for a number.
        let big = std::fs::File::create(root.join("big.rs")).expect("file");
        big.set_len(texts::MAX_BYTES as u64 + 1).expect("length");
        drop(big);
        let (text, why, asked) = ask(r"needle \d", 0..481, UNCUT);
        assert_eq!((why, asked), (Some("not read"), 0));
        assert!(text == all_on_cpu);
        // It is no text, as a search knows from now on.
        assert_eq!(ask(r"needle \d", 0..481, UNCUT).1, None);

        // The card gives no answer, or stopped.
        for told in [Err("late"), Ok(false)] {
            let told = move |_: &str, slots: &[Slot]| {
                told.map(|whole| Told::Texts {
                    hit: vec![false; slots.len()],
                    unsure: Vec::new(),
                    whole,
                })
            };
            keeper::CARD.set(Some(Box::new(told)));
            assert!(ask(r"needle \d", 0..481, UNCUT).0 == all_on_cpu);
        }

        // It found too many lines: the same question goes to the CPU at once for a while, and another
        // one does not.
        let times = Rc::new(Cell::new(0));
        let count = Rc::clone(&times);
        let too_many = move |_: &str, _: &[Slot]| {
            count.set(count.get() + 1);
            Err(keeper::MANY)
        };
        keeper::CARD.set(Some(Box::new(too_many)));
        for search in 0..=ASK_AGAIN {
            let (text, why, _) = ask(r"needle \d", 0..481, UNCUT);
            assert!(text == all_on_cpu);
            assert_eq!(why, (search > 0).then_some("too many lines before"));
        }
        assert_eq!(times.get(), 1);
        ask(r"needle \d", 0..481, UNCUT);
        assert_eq!(times.get(), 2, "it is asked again after so many searches");
        ask(r"needle  *\d", 0..481, UNCUT);
        ask(r"needle \d", 0..480, UNCUT);
        assert_eq!(times.get(), 4, "another pattern, and other files");
        keeper::CARD.set(None);
        on_card.iter().for_each(|kept| texts::show(kept, 0));
        drop((files, index));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_question_names_each_text_once_in_the_order_of_the_lists() {
        let [a, b, c, new] = [7u64 << 32, 7 << 32 | 1, 7 << 32 | 2, 9 << 32 | 1];
        // Text 3 is not on the card, and text 4 cannot match.
        let slots = [a, b, c, 0, 8 << 32];
        let listed = [
            2, 0, UNLISTED, BINARY, 2, 3, 4, UNLISTED, UNLISTED, UNLISTED, 0,
        ];
        let own = |place: usize| match place {
            2 | 8 => Some(new),
            7 => Some(0),
            _ => None,
        };
        let texts = Texts::of(&listed, slots.len(), |number| number != 4, |n| 10 << n);
        assert_eq!(texts.numbers().collect::<Vec<u32>>(), [0, 2, 3]);
        assert_eq!((texts.count, texts.bytes), (3, 10 + 40 + 80));
        let question = texts.question(&listed, |number| slots[number as usize], own);
        let named: Vec<u64> = question.slots.iter().map(|slot| slot.bits()).collect();
        assert_eq!(named, [a, c, new]);
        let row = [1, 0, 2, NONE, 1, REST, NONE, REST, 2, NONE, 0];
        assert_eq!(question.row, row);
    }

    fn all_of<'a>(files: &'a Files) -> Part<'a> {
        Part::from(files)
    }

    fn paths_of(way: Option<Way>) -> Option<Vec<String>> {
        match way? {
            Way::Done(found) => Some(names(&found).into_iter().map(String::from).collect()),
            _ => None,
        }
    }

    #[test]
    fn a_text_that_is_not_on_the_card_is_read_and_stands_in_its_place() {
        let root = std::env::temp_dir().join(format!("tessel-search-card-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("folder");
        // The second is too big to hold, the third is read by no search yet.
        let mut big = vec![b'x'; 9 << 20];
        big.extend(b"\nneedle\n");
        let write = |name: &str, text: &[u8]| std::fs::write(root.join(name), text).expect("file");
        write("a.txt", b"a needle\n");
        write("b.txt", &big);
        let index = crate::index::Index::open(&root, crate::walk::Rules::Any);
        index.warm().expect("warm");
        write("c.txt", b"one\ntwo needle\n");
        write("d.txt", b"no\n");
        write("e.txt", b"needle\n");
        let files = index.snapshot().expect("files");
        assert!(matches!(files[1].doc.get(), Some(Doc::OnDisk(_))) && files[2].doc.get().is_none());
        let base = root.to_string_lossy();
        let question = Question {
            slots: vec![Slot::of(1 << 32).expect("a slot")],
            row: vec![0, REST, REST, REST, NONE],
        };
        let search = Search {
            base: base.to_string(),
            matcher: Matcher::new("needle", None).expect("pattern"),
            allowed: None,
        };
        let part = Part {
            wanted: None,
            ..all_of(&files)
        };
        let told = Told::Lines(Answer {
            texts: vec![(0, 1)],
            starts: vec![0],
            unsure: Unsure::Some(Vec::new()),
        });
        let way = finish(&search, &part, &question, told, Mode::Lines, UNCUT);
        let Some(Way::Done(found)) = way else {
            panic!("no answer");
        };
        let text = shown(&found, Mode::Lines, 0, UNCUT);
        let lines = "\n\na.txt\n1:a needle\n\nb.txt\n2:needle\n\nc.txt\n2:two needle";
        assert_eq!(text, lines);
        let told = Told::Texts {
            hit: vec![false],
            unsure: vec![(0, 0)],
            whole: true,
        };
        let way = finish(&search, &part, &question, told, Mode::Lines, 0);
        assert!(matches!(way, Some(Way::Known(places)) if places == [0, 1, 2]));
        drop(files);
        drop(index);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_line_that_pcre2_gives_up_on_is_left_to_the_cpu() {
        let hard = [b"x".repeat(60).as_slice(), b"\nxy\n"].concat();
        let pattern = "(x+x+)+(?<=x)[yz]";
        let search = search_of(Matcher::new(pattern, None).expect("pattern"));
        let regex = search.matcher.regex.as_ref().expect("not a text");
        assert!(regex.is_match(&hard[..60]).is_err());
        let files = Files::of_docs(vec![("a".to_string(), Doc::Held(held(&hard)))]);
        let part = all_of(&files);
        let question = Question {
            slots: vec![Slot::of(1 << 32).expect("a slot")],
            row: vec![0],
        };
        let ask = |unsure: Vec<u32>| {
            let answer = Answer {
                texts: vec![(0, 2)],
                starts: vec![0, 61],
                unsure: Unsure::Some(unsure),
            };
            finish(
                &search,
                &part,
                &question,
                Told::Lines(answer),
                Mode::Lines,
                UNCUT,
            )
        };
        assert!(ask(vec![0]).is_none());
        assert_eq!(paths_of(ask(vec![1])), Some(vec!["a".to_string()]));
        let told = Told::Texts {
            hit: vec![false],
            unsure: vec![(0, 0), (0, 61)],
            whole: true,
        };
        assert!(finish(&search, &part, &question, told, Mode::Lines, UNCUT).is_none());
        assert!(search_part(Path::new(""), all_of(&files), pattern, Mode::Lines, UNCUT).is_err());
    }

    #[test]
    fn many_unsure_lines_are_checked_by_all_threads() {
        let text = "yes\nno\n".repeat(ALONE_LINES);
        let files = Files::of_docs(vec![("a".to_string(), Doc::Held(held(text.as_bytes())))]);
        let lines: Vec<(usize, u32)> = starts(text.as_bytes()).iter().map(|at| (0, *at)).collect();
        assert!(lines.len() > ALONE_LINES);
        let matcher = Matcher::new("yes", None).expect("pattern");
        let holds = checked(&files, &matcher, &lines).expect("checked");
        assert!(holds.chunks(2).all(|two| two == [true, false]));
    }
}
