//! Which files can hold a match, told without reading their text.
//!
//! [`Grams`] is a small bitmap of a text's three-byte sequences (in lower case), and [`Need`] is
//! what a pattern requires of it: `export (type|interface)` needs the sequences of `export ` and
//! those of `type` or of `interface`. A file whose bitmap lacks one is passed over. The bitmap
//! can say "maybe" of a file with no match, never "no" of a file with one.

use std::cell::RefCell;

use regex_syntax::hir::{Class, Hir, HirKind};

use crate::find::MOST_TEXTS;

/// The bits of the largest bitmap, as a power of two: 128 KB, for a text of any size.
const SPACE_BITS: u32 = 20;
/// Bits kept for each distinct sequence: one sequence alone then passes a wrong file about one
/// time in ten, and the seven of a nine-letter word almost never.
const BITS_PER_GRAM: usize = 8;

/// How many places the space has.
pub const SLOTS: usize = 1 << SPACE_BITS;

fn fold(byte: u8) -> u8 {
    byte.to_ascii_lowercase()
}

/// The place of three folded bytes (the low 24 bits of `word`) in the whole space.
fn slot(word: u32) -> u32 {
    (word & 0x00FF_FFFF).wrapping_mul(0x9E37_79B1) >> (32 - SPACE_BITS)
}

/// The places of the sequences of a text on one line in lower case.
pub fn slots_of(text: &[u8]) -> Vec<u32> {
    let slot = |three: &[u8]| {
        slot(u32::from(three[0]) << 16 | u32::from(three[1]) << 8 | u32::from(three[2]))
    };
    text.windows(3).map(slot).collect()
}

/// The three-byte sequences a text holds.
#[derive(Default)]
pub struct Grams {
    bits: Box<[u64]>,
}

struct Scratch {
    seen: Vec<u64>,
    slots: Vec<u32>,
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::new(Scratch {
        seen: vec![0; SLOTS / 64],
        slots: Vec::new(),
    });
}

/// Hands `read` the place of each sequence inside the lines of `text`, once: a match never spans two
/// lines.
pub fn with_slots<T>(text: &[u8], read: impl FnOnce(&[u32]) -> T) -> T {
    SCRATCH.with_borrow_mut(|Scratch { seen, slots }| {
        slots.clear();
        let mut word = 0u32;
        let mut length = 0u32;
        for byte in text {
            if *byte == b'\n' {
                length = 0;
                continue;
            }
            word = word << 8 | u32::from(fold(*byte));
            length += 1;
            if length >= 3 {
                let slot = slot(word);
                let place = &mut seen[slot as usize >> 6];
                let bit = 1u64 << (slot & 63);
                if *place & bit == 0 {
                    *place |= bit;
                    slots.push(slot);
                }
            }
        }
        for slot in slots.iter() {
            seen[*slot as usize >> 6] = 0;
        }
        read(slots)
    })
}

impl Grams {
    pub fn of(text: &[u8]) -> Grams {
        with_slots(text, |slots| {
            let size = (slots.len() * BITS_PER_GRAM)
                .next_power_of_two()
                .clamp(64, SLOTS);
            let mut bits = vec![0u64; size / 64].into_boxed_slice();
            for slot in slots {
                let at = *slot as usize & (size - 1);
                bits[at >> 6] |= 1 << (at & 63);
            }
            Grams { bits }
        })
    }

    fn holds(&self, slot: u32) -> bool {
        let at = slot as usize & (self.bits.len() * 64).wrapping_sub(1);
        self.bits
            .get(at >> 6)
            .is_some_and(|word| word >> (at & 63) & 1 == 1)
    }

    /// The memory the bitmap takes.
    pub fn bytes(&self) -> usize {
        self.bits.len() * 8
    }
}

/// What a text must hold for a pattern to match in it.
#[derive(Debug, PartialEq, Eq)]
pub enum Need {
    /// Nothing known: every text may match.
    Any,
    /// Each of these sequences.
    Grams(Vec<u32>),
    All(Vec<Need>),
    One(Vec<Need>),
}

impl Need {
    /// What a pattern needs that Rust's `regex` reads as PCRE2 does (no Unicode, multi-line).
    #[cfg(test)]
    pub fn of_regex(pattern: &str) -> Need {
        parse(pattern).map_or(Need::Any, |hir| need_of(&hir))
    }

    /// What any PCRE2 pattern needs: the plain text outside its groups and classes. A syntax
    /// this does not read for certain makes it `Any`.
    pub fn of_pcre(pattern: &str) -> Need {
        let Some(runs) = plain_runs(pattern.as_bytes()) else {
            return Need::Any;
        };
        let mut parts = Vec::new();
        for mut run in runs {
            run.make_ascii_lowercase();
            flush(&mut run, &mut parts);
        }
        all(parts)
    }

    pub fn allows(&self, grams: &Grams) -> bool {
        match self {
            Need::Any => true,
            Need::Grams(slots) => slots.iter().all(|slot| grams.holds(*slot)),
            Need::All(needs) => needs.iter().all(|need| need.allows(grams)),
            Need::One(needs) => needs.iter().any(|need| need.allows(grams)),
        }
    }
}

fn all(mut needs: Vec<Need>) -> Need {
    needs.retain(|need| *need != Need::Any);
    match needs.len() {
        0 => Need::Any,
        1 => needs.remove(0),
        _ => Need::All(needs),
    }
}

fn one(needs: Vec<Need>) -> Need {
    if needs.contains(&Need::Any) {
        Need::Any
    } else {
        Need::One(needs)
    }
}

/// Ends a run of folded text: its sequences, when it has one.
fn flush(run: &mut Vec<u8>, parts: &mut Vec<Need>) {
    if run.len() >= 3 {
        parts.push(Need::Grams(slots_of(run)));
    }
    run.clear();
}

fn need_of(hir: &Hir) -> Need {
    let mut run = Vec::new();
    let mut parts = Vec::new();
    gather(hir, &mut run, &mut parts);
    flush(&mut run, &mut parts);
    all(parts)
}

fn gather(hir: &Hir, run: &mut Vec<u8>, parts: &mut Vec<Need>) {
    match hir.kind() {
        // An assertion takes no text: what stands before and after it is side by side.
        HirKind::Empty | HirKind::Look(_) => {}
        HirKind::Literal(literal) => run.extend(literal.0.iter().copied().map(fold)),
        HirKind::Class(class) => match only_letter(class) {
            Some(letter) => run.push(letter),
            None => flush(run, parts),
        },
        HirKind::Capture(capture) => gather(&capture.sub, run, parts),
        HirKind::Concat(subs) => {
            for sub in subs {
                gather(sub, run, parts);
            }
        }
        HirKind::Repetition(repetition) => {
            flush(run, parts);
            if repetition.min > 0 {
                parts.push(need_of(&repetition.sub));
            }
        }
        HirKind::Alternation(subs) => {
            flush(run, parts);
            parts.push(one(subs.iter().map(need_of).collect()));
        }
    }
}

/// The letter a class stands for when it holds only its two cases, as `(?i)` writes each one.
fn only_letter(class: &Class) -> Option<u8> {
    let mut letter = None;
    let mut take = |from: u32, to: u32| {
        (from..=to.min(from + 2)).all(|value| {
            u8::try_from(value).is_ok_and(|byte| {
                byte.is_ascii() && *letter.get_or_insert(fold(byte)) == fold(byte)
            })
        })
    };
    let alike = match class {
        Class::Bytes(class) => class
            .iter()
            .all(|range| take(u32::from(range.start()), u32::from(range.end()))),
        Class::Unicode(class) => class
            .iter()
            .all(|range| take(u32::from(range.start()), u32::from(range.end()))),
    };
    letter.filter(|_| alike)
}

/// One of the texts of a pattern, and whether a word must start and end with it.
pub type Bounded = (Vec<u8>, [bool; 2]);

/// The longest pattern read as `Texts`: far below what makes PCRE2 refuse one.
const MOST_PATTERN: usize = 1000;

/// A pattern that is nothing but texts on one line, such as `foo`, `(?i)foo|bar` or
/// `\b(foo|bar)\b`: a line matches where it holds one of them. PCRE2 refuses none of these.
#[derive(Debug, PartialEq, Eq)]
pub struct Texts {
    pub any_case: bool,
    pub texts: Vec<Bounded>,
}

impl Texts {
    pub fn of(pattern: &str) -> Option<Texts> {
        #[derive(PartialEq)]
        enum Token {
            Byte(u8),
            Edge,
            Open,
            Close,
            Or,
        }

        let mut left = pattern.as_bytes();
        if left.len() > MOST_PATTERN {
            return None;
        }
        let mut any_case = false;
        while let Some(rest) = left.strip_prefix(b"(?i)") {
            (left, any_case) = (rest, true);
        }
        let mut tokens = Vec::with_capacity(left.len());
        while let Some((byte, rest)) = left.split_first() {
            left = rest;
            tokens.push(match byte {
                b'\\' => {
                    let (escaped, rest) = left.split_first()?;
                    left = rest;
                    match escaped {
                        b'b' => Token::Edge,
                        // An escaped mark is that mark; a letter or a digit means something else.
                        b' ' => Token::Byte(b' '),
                        mark if mark.is_ascii_punctuation() => Token::Byte(*mark),
                        _ => return None,
                    }
                }
                b'(' => {
                    left = match left.first()? {
                        b'?' => left.strip_prefix(b"?:")?,
                        b'*' => return None,
                        _ => left,
                    };
                    Token::Open
                }
                b')' => Token::Close,
                b'|' => Token::Or,
                b'[' | b'{' | b'.' | b'*' | b'+' | b'?' | b'^' | b'$' => return None,
                b'\t' | b' '..=b'~' | 0x80.. => Token::Byte(*byte),
                _ => return None,
            });
        }
        // One group around all the texts, with an edge before and after it.
        let mut around = [false; 2];
        let mut inside = &tokens[..];
        if tokens.contains(&Token::Open) {
            if let [Token::Edge, rest @ ..] = inside {
                (inside, around[0]) = (rest, true);
            }
            if let [rest @ .., Token::Edge] = inside {
                (inside, around[1]) = (rest, true);
            }
            let [Token::Open, rest @ .., Token::Close] = inside else {
                return None;
            };
            inside = rest;
        }
        let texts = inside.split(|token| *token == Token::Or).map(|mut part| {
            let mut bounds = around;
            if let [Token::Edge, rest @ ..] = part {
                (part, bounds[0]) = (rest, true);
            }
            if let [rest @ .., Token::Edge] = part {
                (part, bounds[1]) = (rest, true);
            }
            let bytes = part.iter().map(|token| match token {
                Token::Byte(byte) => Some(*byte),
                _ => None,
            });
            let text: Vec<u8> = bytes.collect::<Option<_>>()?;
            (!text.is_empty()).then_some((text, bounds))
        });
        let texts: Vec<Bounded> = texts.collect::<Option<_>>()?;
        (texts.len() <= MOST_TEXTS).then_some(Texts { any_case, texts })
    }

    /// What a file must hold of them.
    pub fn need(&self) -> Need {
        let need = |(text, _): &Bounded| {
            let mut parts = Vec::new();
            flush(&mut text.to_ascii_lowercase(), &mut parts);
            all(parts)
        };
        match &self.texts[..] {
            [text] => need(text),
            texts => one(texts.iter().map(need).collect()),
        }
    }
}

/// A text, and whether it may be there in another case.
pub type Sure = (Vec<u8>, bool);

/// The shortest text worth a look for the lines that hold it.
const LEAST_TEXT: usize = 3;

/// What a pattern that Rust's `regex` reads as PCRE2 does tells of the lines it matches.
pub struct Read {
    /// Text alone, in either case, on one line: Rust finds it with no doubt, and PCRE2 is not asked.
    pub plain: bool,
    pub need: Need,
    /// Each such line holds one of these; none where the pattern names no text.
    pub texts: Vec<Sure>,
    /// Whether PCRE2 tells of any line of usual length in no time that it does not match: no
    /// repetition inside another, and few in all.
    pub quick: bool,
}

impl Read {
    /// `weigh` tells how many places a text (in lower case) stands in, roughly: the rarest are
    /// chosen.
    pub fn of(pattern: &str, weigh: &dyn Fn(&[u8]) -> usize) -> Option<Read> {
        let hir = parse(pattern)?;
        Some(Read {
            need: need_of(&hir),
            plain: is_plain(&hir),
            texts: rarest(&hir, weigh).map_or_else(Vec::new, |(_, texts)| texts),
            // A letter by its number is UTF-8 to Rust and a byte to PCRE2: where a line holds the byte,
            // both must be asked, and Rust first.
            quick: !pattern.contains(r"\x{") && repetitions(&hir).is_some_and(|count| count <= 3),
        })
    }
}

fn is_plain(hir: &Hir) -> bool {
    match hir.kind() {
        HirKind::Literal(literal) => !literal.0.contains(&b'\n'),
        HirKind::Class(class) => only_letter(class).is_some_and(|letter| letter != b'\n'),
        HirKind::Concat(subs) => subs.iter().all(is_plain),
        _ => false,
    }
}

/// How many parts of a pattern repeat without an end; None where one is inside another.
fn repetitions(hir: &Hir) -> Option<usize> {
    let sum = |subs: &[Hir]| subs.iter().map(repetitions).sum();
    match hir.kind() {
        HirKind::Capture(capture) => repetitions(&capture.sub),
        HirKind::Concat(subs) | HirKind::Alternation(subs) => sum(subs),
        HirKind::Repetition(repetition) => match (repetitions(&repetition.sub)?, repetition.max) {
            (inside, Some(0 | 1)) => Some(inside),
            (0, _) => Some(1),
            _ => None,
        },
        _ => Some(0),
    }
}

/// The rarest texts of which every match holds one, with their weight.
fn rarest(hir: &Hir, weigh: &dyn Fn(&[u8]) -> usize) -> Option<(usize, Vec<Sure>)> {
    let mut finding = Finding {
        weigh,
        run: Vec::new(),
        any_case: false,
        best: None,
    };
    finding.read(hir);
    finding.end_run();
    finding.best
}

struct Finding<'a> {
    weigh: &'a dyn Fn(&[u8]) -> usize,
    /// The text read last, as far as it goes.
    run: Vec<u8>,
    any_case: bool,
    best: Option<(usize, Vec<Sure>)>,
}

impl Finding<'_> {
    fn offer(&mut self, weight: usize, texts: Vec<Sure>) {
        if self.best.as_ref().is_none_or(|best| weight < best.0) {
            self.best = Some((weight, texts));
        }
    }

    fn end_run(&mut self) {
        let run = std::mem::take(&mut self.run);
        let any_case = std::mem::take(&mut self.any_case);
        if run.len() >= LEAST_TEXT {
            let weight = (self.weigh)(&run.to_ascii_lowercase());
            self.offer(weight, vec![(run, any_case)]);
        }
    }

    fn read(&mut self, hir: &Hir) {
        match hir.kind() {
            HirKind::Empty | HirKind::Look(_) => {}
            HirKind::Literal(literal) => self.run.extend(&literal.0),
            HirKind::Class(class) => match only_letter(class) {
                Some(letter) => {
                    self.run.push(letter);
                    self.any_case = true;
                }
                None => self.end_run(),
            },
            HirKind::Capture(capture) => self.read(&capture.sub),
            HirKind::Concat(subs) => subs.iter().for_each(|sub| self.read(sub)),
            HirKind::Repetition(repetition) => {
                self.end_run();
                if repetition.min > 0 {
                    if let Some((weight, texts)) = rarest(&repetition.sub, self.weigh) {
                        self.offer(weight, texts);
                    }
                }
            }
            HirKind::Alternation(subs) => {
                self.end_run();
                let each: Option<Vec<_>> = subs.iter().map(|sub| rarest(sub, self.weigh)).collect();
                if let Some(each) = each {
                    let weight = each.iter().map(|(weight, _)| weight).sum();
                    let texts: Vec<Sure> = each.into_iter().flat_map(|(_, texts)| texts).collect();
                    if texts.len() <= MOST_TEXTS {
                        self.offer(weight, texts);
                    }
                }
            }
        }
    }
}

/// Whether Rust's `regex` reads the pattern at all.
pub fn is_read(pattern: &str) -> bool {
    parse(pattern).is_some()
}

/// The fewest bytes that a match has. None where Rust's `regex` does not read the pattern, and for one
/// with a line end, which it looks for from each byte before it.
#[cfg(feature = "cli")]
pub fn shortest(pattern: &str) -> Option<usize> {
    let hir = parse(pattern)?;
    let of = hir.properties();
    (of.minimum_len()).filter(|_| !of.look_set().contains(regex_syntax::hir::Look::EndLF))
}

/// The pattern as Rust's `regex` reads it for the search (no Unicode, multi-line).
fn parse(pattern: &str) -> Option<Hir> {
    regex_syntax::ParserBuilder::new()
        .unicode(false)
        .utf8(false)
        .multi_line(true)
        .build()
        .parse(pattern)
        .ok()
}

/// The end of the character class that opens at `at`, past its `]`.
fn class_end(pattern: &[u8], mut at: usize) -> Option<usize> {
    at += 1;
    at += usize::from(pattern.get(at) == Some(&b'^'));
    at += usize::from(pattern.get(at) == Some(&b']'));
    loop {
        match pattern.get(at)? {
            b'\\' => at += 2,
            b'[' if matches!(pattern.get(at + 1), Some(b':' | b'.' | b'=')) => {
                let close = [*pattern.get(at + 1)?, b']'];
                at += 2 + memchr::memmem::find(&pattern[at + 2..], &close)? + 2;
            }
            b']' => return Some(at + 1),
            _ => at += 1,
        }
    }
}

/// The end of the group that opens at `at`, past its `)`.
fn group_end(pattern: &[u8], mut at: usize) -> Option<usize> {
    let mut depth = 0usize;
    loop {
        match pattern.get(at)? {
            b'\\' => at += 2,
            b'[' => at = class_end(pattern, at)?,
            b'(' => {
                depth += 1;
                at += 1;
            }
            b')' => {
                depth -= 1;
                at += 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => at += 1,
        }
    }
}

/// The longest text that stands in every line a PCRE2 pattern matches, and whether it may be
/// there in another case; None when no text of three bytes is certain.
pub fn sure_text(pattern: &str) -> Option<(Vec<u8>, bool)> {
    let text = plain_runs(pattern.as_bytes())?
        .into_iter()
        .max_by_key(Vec::len)
        .filter(|run| run.len() >= 3)?;
    Some((text, flagged(pattern.as_bytes(), b'i')))
}

/// Whether a group of the pattern sets (or clears) an option.
pub(crate) fn flagged(pattern: &[u8], option: u8) -> bool {
    memchr::memmem::find_iter(pattern, b"(?").any(|at| {
        pattern[at + 2..]
            .iter()
            .take_while(|byte| byte.is_ascii_alphabetic() || matches!(byte, b'-' | b'^'))
            .any(|flag| *flag == option)
    })
}

/// The runs of plain text every match holds; None where the pattern's syntax is not certain.
fn plain_runs(pattern: &[u8]) -> Option<Vec<Vec<u8>>> {
    let holds = |text: &[u8]| memchr::memmem::find(pattern, text).is_some();
    // Verbs (`(*UTF)`), quoted text and comments, which can hold an unpaired bracket.
    if holds(b"(*") || holds(b"\\Q") || holds(b"(?#") {
        return None;
    }
    // The `x` flag makes spaces and `#` mean something else.
    if flagged(pattern, b'x') {
        return None;
    }
    let mut run: Vec<u8> = Vec::new();
    let mut runs = Vec::new();
    let mut at = 0;
    while let Some(byte) = pattern.get(at) {
        match byte {
            b'|' => return None,
            b'\\' => {
                let escaped = *pattern.get(at + 1)?;
                if !escaped.is_ascii_alphanumeric() {
                    run.push(escaped);
                } else if b"dDwWsSbBhHvVRAzZGKtnrfea".contains(&escaped) {
                    runs.push(std::mem::take(&mut run));
                } else {
                    // `\x41`, `\p{L}`, `\k<name>`, `\1`: what follows is not text.
                    return None;
                }
                at += 2;
            }
            b'[' => {
                runs.push(std::mem::take(&mut run));
                at = class_end(pattern, at)?;
            }
            b'(' => {
                runs.push(std::mem::take(&mut run));
                at = group_end(pattern, at)?;
            }
            b'*' | b'?' | b'{' => {
                // The character before it may be there no time at all.
                run.pop();
                runs.push(std::mem::take(&mut run));
                at += 1;
                if *byte == b'{' {
                    let count = pattern[at..]
                        .iter()
                        .take_while(|byte| byte.is_ascii_digit() || matches!(byte, b',' | b' '))
                        .count();
                    if pattern.get(at + count) == Some(&b'}') {
                        at += count + 1;
                    }
                }
            }
            b'.' | b'^' | b'$' | b'+' => {
                runs.push(std::mem::take(&mut run));
                at += 1;
            }
            _ => {
                run.push(*byte);
                at += 1;
            }
        }
    }
    runs.push(run);
    Some(runs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allows(need: &Need, text: &str) -> bool {
        need.allows(&Grams::of(text.as_bytes()))
    }

    #[test]
    fn a_regex_passes_over_a_text_without_what_it_needs() {
        let need = Need::of_regex(r"export (type|interface) \w+Stamp");
        assert!(allows(&need, "export interface FileStamp {"));
        assert!(allows(&need, "export type FileStamp ="));
        assert!(!allows(&need, "export const FileStamp ="));
        assert!(!allows(&need, "export type FileSize ="));
        assert!(!allows(&Need::of_regex("zqxjv"), "nothing like it"));
    }

    #[test]
    fn case_is_folded_on_both_sides() {
        assert!(allows(&Need::of_regex("(?i)noprofile"), "-NoProfile"));
        assert!(allows(&Need::of_regex("NoProfile"), "-noprofile"));
        assert!(!allows(&Need::of_regex("(?i)noprofile"), "profile no"));
    }

    #[test]
    fn what_may_be_absent_is_not_needed() {
        for pattern in ["(function)?", "function*|x", "a.c", "fo", r"\w+", "(abc|)"] {
            assert_eq!(Need::of_regex(pattern), Need::Any, "{pattern}");
        }
        assert!(allows(&Need::of_regex("colou?r"), "color"));
        assert!(allows(&Need::of_regex("ab{0}cde"), "acde"));
    }

    #[test]
    fn a_pcre_pattern_needs_its_plain_text_alone() {
        let need = Need::of_pcre(r"(?<!local )function\s+Start(?!ed)");
        assert!(allows(&need, "function  Start("));
        assert!(!allows(&need, "function  Stop("));
        assert!(allows(&Need::of_pcre(r"(?=x)colou?r\("), "color("));
        assert!(allows(&Need::of_pcre(r"abcd{0,2}efg(?!h)"), "abcefg"));
        for pattern in [
            "foo(?!x)|bar",
            r"(?<=a)\x41bcd",
            r"(?x) a b c (?!d)",
            r"\Qa(b\E(?!x)",
            "(*UTF)abc(?!d)",
        ] {
            assert_eq!(Need::of_pcre(pattern), Need::Any, "{pattern}");
        }
    }

    #[test]
    fn a_regex_names_the_rarest_texts_of_which_each_match_holds_one() {
        let read = |pattern: &str| {
            // The longer, the rarer.
            let read = Read::of(pattern, &|text| 100 - text.len()).expect("a pattern");
            let texts = read.texts.into_iter().map(|(text, any_case)| {
                let text = String::from_utf8(text).expect("text");
                format!("{text}{}", if any_case { "~" } else { "" })
            });
            (texts.collect::<Vec<_>>().join(" "), read.quick)
        };
        for (pattern, texts, quick) in [
            (r"(local|function)\s+\w*Grep\w*", "Grep", true),
            (r"^def (alpha|beta)\(", "def ", true),
            (r"x(alpha|gamma)\d", "alpha gamma", true),
            (r"(?i)get\w+Name", "name~", true),
            (r"(abcd)?ef", "", true),
            (r"(abcd)+ef", "abcd", true),
            (r"a(bcd|\d)", "", true),
            (r"(\w+\s)+end;", "end;", false),
            (r"a.*b.*c.*d.*eee", "eee", false),
            (r"\bfoo\b.*[bB]ar$", "foo", true),
            (r"foo.*\x{e9}", "foo", false),
        ] {
            assert_eq!(read(pattern), (texts.to_string(), quick), "{pattern}");
        }
    }

    #[test]
    fn a_pattern_of_nothing_but_texts_is_read_as_them() {
        let read = |pattern: &str| {
            let Texts { any_case, texts } = Texts::of(pattern)?;
            let texts = texts.into_iter().map(|(text, bounds)| {
                let text = String::from_utf8(text).expect("text");
                match bounds {
                    [false, false] => text,
                    [true, false] => format!("<{text}"),
                    [false, true] => format!("{text}>"),
                    [true, true] => format!("<{text}>"),
                }
            });
            Some((any_case, texts.collect::<Vec<_>>().join(" ")))
        };
        for (pattern, any_case, texts) in [
            ("foo", false, "foo"),
            ("(?i)foo.bar".replace('.', r"\.").as_str(), true, "foo.bar"),
            (r"a\\b|c d", false, r"a\b c d"),
            (r"\bfoo\b|bar\b", false, "<foo> bar>"),
            (r"\b(foo|\bbar)\b", false, "<foo> <bar>"),
            ("(?:foo|ção)", false, "foo ção"),
            (r"\<div\>=]}", false, "<div>=]}"),
        ] {
            let expected = Some((any_case, texts.to_string()));
            assert_eq!(read(pattern), expected, "{pattern}");
        }
        for other in [
            "", "a|", "(a)(b)", "(a", "a)", "((a))", "x(a|b)", r"\d", r"a\", "a{2}", "[a]", "a+",
            "^a", "a$", "(?s)a", "(*UTF)a", "a\nb", r"a\bb", r"\b", "(|a)", r"a\nb",
        ] {
            assert_eq!(read(other), None, "{other}");
        }
        assert_eq!(read(&"a|".repeat(MOST_TEXTS)), None);
        assert_eq!(Texts::of("foo|ab").expect("texts").need(), Need::Any);
        let need = Texts::of("Foo|BARN").expect("texts").need();
        assert_eq!(need, Need::of_regex("(?i)foo|barn"));
    }

    #[test]
    fn a_sequence_across_two_lines_is_not_held() {
        assert!(!allows(&Need::of_regex("abc"), "ab\nc"));
        assert!(!allows(&Need::of_regex("abc"), ""));
    }
}
