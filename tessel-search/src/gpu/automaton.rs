//! What a pattern is to the card: a table of states, or bits that are shifted; or the reason why it
//! has no such form.
//!
//! The meaning of a pattern is that of PCRE2 on each line alone. Two cases:
//! - exact: the parser of the regex crate reads the pattern as PCRE2 does, so what the card finds
//!   is the answer;
//! - else a wider form of the pattern finds at least every line that matches, and PCRE2 decides
//!   each of them.
//!
//! A pattern becomes positions first, one for each byte that it can read (Glushkov's automaton),
//! with ^, $, \b and \B as conditions on the edges. The table of states and the bits both come from
//! them, each inside a limit, so that a pattern without a small form is known in a few
//! milliseconds.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Mutex;

use regex_syntax::hir::{
    Class, ClassBytes, ClassBytesRange, ClassUnicode, ClassUnicodeRange, Hir, HirKind, Look,
    Repetition,
};

use crate::grams::sure_text;
use crate::search::{classes_read_alike, compile};

type Res<T> = Result<T, String>;

// ----------------------------------------------------------------------------------------- program

/// A kernel of kernels/search.cu.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum Kernel {
    Direct = 0,
    Wide = 1,
    Shift = 2,
    ShiftLoops = 3,
    ShiftJumps = 4,
}

pub const KERNELS: [(Kernel, &std::ffi::CStr); 5] = [
    (Kernel::Direct, c"direct"),
    (Kernel::Wide, c"wide"),
    (Kernel::Shift, c"shift"),
    (Kernel::ShiftLoops, c"shift_loops"),
    (Kernel::ShiftJumps, c"shift_jumps"),
];

/// Words of the table that go with a launch: SMALL and LARGE in kernels/search.cu.
const SMALL: usize = 960;
const LARGE: usize = 7680;
/// Bytes of shared memory that a table of one column for each byte may take: 48 KB is what a launch
/// gives, less what the threads keep of their own there.
const DIRECT: usize = 46 << 10;

/// A pattern in the form that one of the kernels reads.
#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    pub kernel: Kernel,
    /// What the card finds is the answer. Else PCRE2 must check each line of it.
    pub exact: bool,
    /// The parameters of the kernel after Common, as words.
    pub params: Vec<u32>,
    /// Bytes of shared memory that a block needs beside 4 for each thread.
    pub shared: u32,
}

impl Kernel {
    /// Words of the parameters after Common that the kernel declares: more than a program fills.
    pub fn words(self) -> usize {
        match self {
            Kernel::Direct => 4 + SMALL,
            Kernel::Wide => 4 + LARGE,
            Kernel::Shift | Kernel::ShiftLoops | Kernel::ShiftJumps => 2 * (4 + 8 + 256) + 2,
        }
    }
}

impl Program {
    /// Err: why the card does not search this pattern. Not for a pattern that PCRE2 refuses:
    /// compile that first.
    pub fn new(pattern: &str) -> Res<Program> {
        Program::build(pattern, false)
    }

    /// every: also a pattern that matches in each line. The CPU is done with that one after the
    /// first lines.
    pub fn build(pattern: &str, every: bool) -> Res<Program> {
        let plain = as_ascii(pattern)?;
        let plain = sets_of(&plain).unwrap_or(plain);
        if let Some(hir) = alike(&plain) {
            let nfa = Nfa::new(&hir)?;
            if !every
                && nfa
                    .empty
                    .iter()
                    .any(|mask| mask & (START | END) != START | END)
            {
                return Err("it matches in every line".into());
            }
            return of_nfas(std::slice::from_ref(&nfa), !gives_nothing_back(pattern));
        }
        // What the line must hold: all of it in one automaton, or else one part of it.
        let all: Vec<Nfa> = needs(&plain)
            .unwrap_or_default()
            .iter()
            .filter_map(|hir| Nfa::new(hir).ok())
            .collect();
        let parts = all.iter().map(std::slice::from_ref);
        let mut why = "a syntax that only PCRE2 reads".to_string();
        for some in std::iter::once(&all[..])
            .chain(parts)
            .filter(|some| !some.is_empty())
        {
            match of_nfas(some, false) {
                Ok(program) => return Ok(program),
                Err(no) => why = no,
            }
        }
        let (text, any_case) = sure_text(pattern).ok_or(why)?;
        let byte = |b: &u8| {
            let both = if any_case {
                [b.to_ascii_lowercase(), b.to_ascii_uppercase()]
            } else {
                [*b; 2]
            };
            Hir::class(Class::Bytes(ClassBytes::new(
                both.map(|b| ClassBytesRange::new(b, b)),
            )))
        };
        of_nfas(
            &[Nfa::new(&Hir::concat(text.iter().map(byte).collect()))?],
            false,
        )
    }
}

/// The table of states, or the bits when the table is too large.
fn of_nfas(all: &[Nfa], exact: bool) -> Res<Program> {
    let why = match Dfa::new(all, MOST_STATES) {
        Ok(dfa) if !exact && dfa.finds_all() => return Err("each line can match".into()),
        Ok(dfa) => match dfa.program(exact) {
            Some(program) => return Ok(program),
            None => format!(
                "{} states x {} columns are too many",
                dfa.states(),
                dfa.columns
            ),
        },
        Err(why) => why,
    };
    match all {
        [one] => Shift::new(one)
            .map(|bits| bits.program(exact))
            .map_err(|no| format!("{why}; {no}")),
        _ => Err(why),
    }
}

fn push64(words: &mut Vec<u32>, value: u64) {
    words.extend([value as u32, (value >> 32) as u32]);
}

// ------------------------------------------------------------------------------- reading a pattern

/// PCRE2 reads bytes here, not characters, so a character that is not ASCII is the sequence of its
/// bytes, also in a class.
fn as_ascii(pattern: &str) -> Res<String> {
    let b = pattern.as_bytes();
    if b.windows(2).any(|w| w[0] == b'\\' && !w[1].is_ascii()) {
        return Err("a backslash before a character that is not ASCII".into());
    }
    let mut out = String::with_capacity(pattern.len());
    for byte in b {
        if byte.is_ascii() {
            out.push(char::from(*byte));
        } else {
            out.push_str(&format!("\\x{byte:02X}"));
        }
    }
    Ok(out)
}

/// The pattern for one line, when the regex crate reads it as PCRE2 does: the settings of
/// fast_regex in src/search.rs.
fn alike(pattern: &str) -> Option<Hir> {
    if !reads_alike(pattern) || pcre_only(pattern) {
        return None;
    }
    let hir = regex_syntax::ParserBuilder::new()
        .unicode(false)
        .utf8(false)
        .multi_line(true)
        .build()
        .parse(pattern)
        .ok()?;
    Some(one_line(&hir))
}

/// The same pattern without the newline, so that it finds in a text of many lines what it finds in
/// each line alone. The start and the end of the text become those of the line.
fn one_line(hir: &Hir) -> Hir {
    match hir.kind() {
        HirKind::Empty => Hir::empty(),
        HirKind::Literal(text) if text.0.contains(&b'\n') => Hir::fail(),
        HirKind::Literal(_) => hir.clone(),
        HirKind::Class(Class::Bytes(class)) => {
            let mut class = class.clone();
            class.difference(&ClassBytes::new([ClassBytesRange::new(b'\n', b'\n')]));
            Hir::class(Class::Bytes(class))
        }
        HirKind::Class(Class::Unicode(class)) => {
            let mut class = class.clone();
            class.difference(&ClassUnicode::new([ClassUnicodeRange::new('\n', '\n')]));
            Hir::class(Class::Unicode(class))
        }
        HirKind::Look(Look::Start) => Hir::look(Look::StartLF),
        HirKind::Look(Look::End) => Hir::look(Look::EndLF),
        HirKind::Look(look) => Hir::look(*look),
        HirKind::Repetition(rep) => Hir::repetition(rep.with(one_line(&rep.sub))),
        HirKind::Capture(capture) => one_line(&capture.sub),
        HirKind::Concat(subs) => Hir::concat(subs.iter().map(one_line).collect()),
        HirKind::Alternation(subs) => Hir::alternation(subs.iter().map(one_line).collect()),
    }
}

/// Syntax that Rust's parser reads as something else, or only the first half of.
fn pcre_only(pattern: &str) -> bool {
    const ONLY: [&str; 12] = [
        "(?!", "(?=", "(?<!", "(?<=", "(?>", "(?R", "*+", "++", "?+", "}+", "\\G", "\\K",
    ];
    ONLY.iter().any(|text| pattern.contains(text))
}

/// The checks of fast_regex in src/search.rs, and one more.
fn reads_alike(pattern: &str) -> bool {
    // Not in fast_regex, where PCRE2 decides each line: Rust reads \x{C3} as the character U+00C3
    // (two bytes), PCRE2 as the byte C3.
    const DIFFERENT: [&str; 5] = ["\\<", "\\>", "\\b{", "\\v", "\\x{"];
    pattern.is_ascii()
        && !DIFFERENT.iter().any(|escape| pattern.contains(escape))
        && classes_read_alike(pattern.as_bytes())
}

/// PCRE2 takes `\h` and `\v` for a part of `\s`: in `\S+\h` the `\S+` gives nothing back. But A0 and 85
/// are no `\s`, and many characters end with them: "voilà" alone has no match for it. So PCRE2
/// checks each line.
fn gives_nothing_back(pattern: &str) -> bool {
    pattern.contains("\\S") && (pattern.contains("\\h") || pattern.contains("\\v"))
}

/// The bytes that an escape such as \p{Lu} or \h reads, as members of a class. PCRE2 gives them,
/// once for each escape.
fn escaped(escape: &str, any_case: bool) -> Option<String> {
    static KNOWN: Mutex<BTreeMap<String, Option<String>>> = Mutex::new(BTreeMap::new());
    let alone = format!("{}\\A{escape}\\z", if any_case { "(?i)" } else { "" });
    let mut known = KNOWN.lock().ok()?;
    if let Some(members) = known.get(&alone) {
        return members.clone();
    }
    let find = || {
        let regex = compile(&alone).ok()?;
        let mut out = String::new();
        for b in 0..=255u8 {
            if regex.is_match(&[b]).ok()? {
                out.push_str(&format!("\\x{b:02X}"));
            }
        }
        (!out.is_empty()).then_some(out)
    };
    let members = find();
    known.insert(alone, members.clone());
    members
}

/// The pattern with these escapes written as bytes. None: it has none, or a form that this does not
/// know for certain.
fn sets_of(pattern: &str) -> Option<String> {
    let b = pattern.as_bytes();
    if !pattern.is_ascii()
        || !b
            .windows(2)
            .any(|w| w[0] == b'\\' && b"pPhHvV".contains(&w[1]))
    {
        return None;
    }
    let (any_case, rest) = match pattern.strip_prefix("(?i)") {
        Some(rest) => (true, rest),
        None => (false, pattern),
    };
    if flags_with_i(rest) {
        return None;
    }
    let mut out = String::new();
    let (mut at, mut in_class) = (0, false);
    while at < b.len() {
        match b[at] {
            b'\\' => {
                let next = *b.get(at + 1)?;
                let end = match next {
                    b'p' | b'P' if b.get(at + 2) == Some(&b'{') => {
                        at + 3 + pattern[at + 3..].find('}')? + 1
                    }
                    b'p' | b'P' => at + 3,
                    b'Q' => return None,
                    _ => at + 2,
                };
                let escape = pattern.get(at..end)?;
                if b"pPhHvV".contains(&next) {
                    let members = escaped(escape, any_case)?;
                    out.push_str(&if in_class {
                        members
                    } else {
                        format!("[{members}]")
                    });
                } else {
                    out.push_str(escape);
                }
                at = end;
                continue;
            }
            b'[' if !in_class => {
                in_class = true;
                let first = at + 1 + usize::from(b.get(at + 1) == Some(&b'^'));
                let end = first + usize::from(b.get(first) == Some(&b']'));
                out.push_str(&pattern[at..end]);
                at = end;
                continue;
            }
            b']' => in_class = false,
            _ => {}
        }
        out.push(char::from(b[at]));
        at += 1;
    }
    Some(out)
}

/// Whether a flag group turns case on or off somewhere.
fn flags_with_i(pattern: &str) -> bool {
    pattern.match_indices("(?").any(|(at, _)| {
        let flags = pattern[at + 2..]
            .bytes()
            .take_while(|c| c.is_ascii_alphabetic() || *c == b'-');
        flags.into_iter().any(|c| c == b'i') && !pattern[at + 2..].starts_with('<')
    })
}

/// The end of the class that opens at at, past its bracket.
fn class_end(b: &[u8], mut at: usize) -> Option<usize> {
    at += 1;
    at += usize::from(b.get(at) == Some(&b'^'));
    at += usize::from(b.get(at) == Some(&b']'));
    loop {
        match b.get(at)? {
            b'\\' => at += 2,
            b'[' if b.get(at + 1) == Some(&b':') => {
                at += 4 + memchr::memmem::find(&b[at + 2..], b":]")?
            }
            b']' => return Some(at + 1),
            _ => at += 1,
        }
    }
}

// ----------------------------------------------------- a pattern that only PCRE2 reads, made wider

enum Node {
    Set(Bytes),
    Cat(Vec<Node>),
    Alt(Vec<Node>),
    Rep(Box<Node>, u32, Option<u32>),
    Group(usize, Box<Node>),
    Look {
        ahead: bool,
        not: bool,
        node: Box<Node>,
    },
    Back(usize, bool),
    Place(u8),
}

/// Reads what the regex crate does not: look-arounds, back references, atomic groups and possessive
/// counts. None at a syntax that this does not know for certain.
struct Parser<'a> {
    b: &'a [u8],
    at: usize,
    groups: usize,
    any_case: bool,
    depth: usize,
}

/// The bytes of one class or escape, from the parser of the regex crate, which reads these forms as
/// PCRE2 does.
fn set_of(text: &[u8], any_case: bool) -> Option<Bytes> {
    let hir = regex_syntax::ParserBuilder::new()
        .unicode(false)
        .utf8(false)
        .case_insensitive(any_case)
        .build()
        .parse(std::str::from_utf8(text).ok()?)
        .ok()?;
    let n = Nfa::new(&one_line(&hir)).ok()?;
    (n.reads.len() == 1 && n.empty.is_empty()).then(|| n.reads[0])
}

impl Parser<'_> {
    fn eat(&mut self, text: &[u8]) -> bool {
        let found = self.b[self.at..].starts_with(text);
        self.at += if found { text.len() } else { 0 };
        found
    }

    fn alternatives(&mut self) -> Option<Node> {
        self.depth += 1;
        if self.depth > 50 {
            return None;
        }
        let mut all = vec![self.sequence()?];
        while self.eat(b"|") {
            all.push(self.sequence()?);
        }
        self.depth -= 1;
        Some(if all.len() == 1 {
            all.remove(0)
        } else {
            Node::Alt(all)
        })
    }

    fn sequence(&mut self) -> Option<Node> {
        let mut all = Vec::new();
        while self.at < self.b.len() && !b"|)".contains(&self.b[self.at]) {
            let Some(mut node) = self.atom()? else {
                continue;
            };
            while let Some((least, most, end)) = self.count()? {
                if matches!(node, Node::Place(_) | Node::Look { .. }) {
                    return None;
                }
                self.at = end;
                // Lazy or possessive: a line matches or not in the same way, or it matches less
                // often.
                let _ = self.eat(b"?") || self.eat(b"+");
                node = Node::Rep(Box::new(node), least, most);
            }
            all.push(node);
        }
        Some(Node::Cat(all))
    }

    /// The count at this place: least, most and where it ends. Outer None: a form that is not known
    /// for certain.
    fn count(&self) -> Option<Option<(u32, Option<u32>, usize)>> {
        let rest = &self.b[self.at..];
        Some(match rest.first() {
            Some(b'*') => Some((0, None, self.at + 1)),
            Some(b'+') => Some((1, None, self.at + 1)),
            Some(b'?') => Some((0, Some(1), self.at + 1)),
            Some(b'{') => {
                let end = rest.iter().position(|b| *b == b'}')?;
                let text = std::str::from_utf8(&rest[1..end]).ok()?;
                let number = |t: &str| {
                    t.bytes()
                        .all(|b| b.is_ascii_digit())
                        .then(|| t.parse::<u32>().ok())
                        .flatten()
                };
                let (least, most) = match text.split_once(',') {
                    None => (number(text)?, Some(number(text)?)),
                    Some((a, "")) => (number(a)?, None),
                    Some((a, b)) => (number(a)?, Some(number(b)?)),
                };
                if most.is_some_and(|m| m < least) || least > 1000 || most.is_some_and(|m| m > 1000)
                {
                    return None;
                }
                Some((least, most, self.at + end + 1))
            }
            _ => None,
        })
    }

    /// Outer None: a syntax that is not known. Inner None: nothing to match, such as (?i).
    fn atom(&mut self) -> Option<Option<Node>> {
        let from = self.at;
        let byte = self.b[from];
        self.at += 1;
        Some(Some(match byte {
            b'^' => Node::Place(START),
            b'$' => Node::Place(END),
            b'.' => {
                // No line holds a newline, so (?s) changes nothing.
                Node::Set([!(1 << 10), u64::MAX, u64::MAX, u64::MAX])
            }
            b'[' => {
                self.at = class_end(self.b, from)?;
                Node::Set(set_of(&self.b[from..self.at], self.any_case)?)
            }
            b'\\' => {
                let next = *self.b.get(self.at)?;
                self.at += 1;
                match next {
                    b'b' => Node::Place(WORD),
                    b'B' => Node::Place(NO_WORD),
                    b'A' => Node::Place(START),
                    b'z' | b'Z' => Node::Place(END),
                    b'1'..=b'9' => {
                        if self.b.get(self.at).is_some_and(u8::is_ascii_digit) {
                            return None;
                        }
                        Node::Back(usize::from(next - b'0'), self.any_case)
                    }
                    b'd' | b'D' | b'w' | b'W' | b's' | b'S' | b't' | b'r' | b'f' | b'n' => {
                        Node::Set(set_of(&self.b[from..self.at], self.any_case)?)
                    }
                    b'x' => {
                        let hex = self.b.get(self.at..self.at + 2)?;
                        if !hex.iter().all(u8::is_ascii_hexdigit) {
                            return None;
                        }
                        self.at += 2;
                        Node::Set(set_of(&self.b[from..self.at], self.any_case)?)
                    }
                    p if p.is_ascii_punctuation() => Node::Set(set_of(&[b'\\', p], false)?),
                    _ => return None,
                }
            }
            b'(' => return self.group(),
            b'*' | b'+' | b'?' => return None,
            b'{' => return None, // a brace that is no count: rare, and its rules changed between versions
            other => {
                let mut set: Bytes = [0; 4];
                for b in [
                    other,
                    other.to_ascii_lowercase(),
                    other.to_ascii_uppercase(),
                ] {
                    if b == other || self.any_case {
                        set[usize::from(b) / 64] |= 1 << (b % 64);
                    }
                }
                Node::Set(set)
            }
        }))
    }

    fn group(&mut self) -> Option<Option<Node>> {
        let any_case = self.any_case;
        let look = [
            (&b"?="[..], true, false),
            (b"?!", true, true),
            (b"?<=", false, false),
            (b"?<!", false, true),
        ];
        let node = if let Some((_, ahead, not)) = look.into_iter().find(|l| self.eat(l.0)) {
            Node::Look {
                ahead,
                not,
                node: Box::new(self.alternatives()?),
            }
        } else if self.eat(b"?>") || self.eat(b"?:") {
            self.alternatives()?
        } else if self.b.get(self.at) == Some(&b'?') && self.b.get(self.at + 1) != Some(&b'<') {
            self.at += 1;
            let mut on = true;
            loop {
                let flag = *self.b.get(self.at)?;
                self.at += 1;
                match flag {
                    b'-' => on = false,
                    b'i' => self.any_case = on,
                    b's' => {}
                    b'm' if on => {}
                    // The flags hold to the end of the group around them, which puts them back.
                    b')' => return Some(None),
                    b':' => break,
                    _ => return None,
                }
            }
            self.alternatives()?
        } else {
            if self.eat(b"?<") {
                self.at += self.b[self.at..].iter().position(|b| *b == b'>')? + 1;
            } else if self.b.get(self.at) == Some(&b'*') {
                return None;
            }
            self.groups += 1;
            let index = self.groups;
            Node::Group(index, Box::new(self.alternatives()?))
        };
        self.any_case = any_case;
        self.eat(b")").then_some(Some(node))
    }
}

fn read(pattern: &str) -> Option<Node> {
    if !reads_alike(pattern) {
        return None;
    }
    let mut p = Parser {
        b: pattern.as_bytes(),
        at: 0,
        groups: 0,
        any_case: false,
        depth: 0,
    };
    let node = p.alternatives()?;
    (p.at == pattern.len()).then_some(node)
}

fn groups_of<'a>(node: &'a Node, out: &mut Vec<(usize, &'a Node)>) {
    match node {
        Node::Cat(all) | Node::Alt(all) => all.iter().for_each(|n| groups_of(n, out)),
        Node::Rep(n, ..) => groups_of(n, out),
        Node::Group(i, n) => {
            out.push((*i, n));
            groups_of(n, out);
        }
        Node::Look { node, .. } => groups_of(node, out),
        Node::Set(_) | Node::Back(..) | Node::Place(_) => {}
    }
}

/// A pattern of the regex crate that matches wherever this one does: no look-around, and a back
/// reference is its group again. copy: this is such a second copy, which must not ask for its
/// place; whether its letters match in any case. left: how many pieces more it may have, since back
/// references inside the groups that others name multiply.
fn wider(
    node: &Node,
    groups: &[(usize, &Node)],
    copy: Option<bool>,
    depth: usize,
    left: &Cell<usize>,
) -> Option<Hir> {
    left.set(left.get().checked_sub(1)?);
    if depth > 60 {
        return None;
    }
    let deeper = |n: &Node| wider(n, groups, copy, depth + 1, left);
    Some(match node {
        Node::Set(set) => {
            let folded = |b: u8| {
                copy == Some(true)
                    && (has(set, b.to_ascii_lowercase()) || has(set, b.to_ascii_uppercase()))
            };
            let ranges = (0..=255u8)
                .filter(|b| has(set, *b) || folded(*b))
                .map(|b| ClassBytesRange::new(b, b));
            Hir::class(Class::Bytes(ClassBytes::new(ranges)))
        }
        Node::Cat(all) => Hir::concat(all.iter().map(deeper).collect::<Option<_>>()?),
        Node::Alt(all) => Hir::alternation(all.iter().map(deeper).collect::<Option<_>>()?),
        Node::Rep(n, least, most) => Hir::repetition(Repetition {
            min: *least,
            max: *most,
            greedy: true,
            sub: Box::new(deeper(n)?),
        }),
        Node::Group(_, n) => deeper(n)?,
        Node::Look { .. } => Hir::empty(),
        Node::Place(_) if copy.is_some() => Hir::empty(),
        Node::Place(mask) => Hir::look(match *mask {
            START => Look::StartLF,
            END => Look::EndLF,
            WORD => Look::WordAscii,
            _ => Look::WordAsciiNegate,
        }),
        Node::Back(group, any_case) => {
            let (_, text) = groups.iter().find(|g| g.0 == *group)?;
            wider(
                text,
                groups,
                Some(*any_case || copy == Some(true)),
                depth + 10,
                left,
            )?
        }
    })
}

/// What each line that matches a pattern holds, as patterns of their own: the pattern without its
/// look-arounds, and for each positive one in its top row the text before it with the text that it
/// asks for (behind: that text with the one after it).
fn needs(pattern: &str) -> Option<Vec<Hir>> {
    let node = read(pattern)?;
    let mut groups = Vec::new();
    groups_of(&node, &mut groups);
    let left = Cell::new(MOST_PIECES);
    let wide = |n: &Node| wider(n, &groups, None, 0, &left);
    let mut out = vec![wide(&node)?];
    if let Node::Cat(all) = &node {
        for (i, n) in all.iter().enumerate() {
            if let Node::Look {
                ahead,
                not: false,
                node,
            } = n
            {
                let near = if *ahead { &all[..i] } else { &all[i + 1..] };
                let mut parts = near.iter().map(wide).collect::<Option<Vec<_>>>()?;
                parts.insert(if *ahead { parts.len() } else { 0 }, wide(node)?);
                out.push(Hir::concat(parts));
            }
        }
    }
    out.truncate(4);
    Some(out)
}

// --------------------------------------------------------------------------------------- positions

/// Conditions at the place between two bytes.
const START: u8 = 1; // the start of the line
const END: u8 = 2; // the end of the line
const WORD: u8 = 4; // \b
const NO_WORD: u8 = 8; // \B

/// More positions or edges than this is no pattern for the card.
const MOST: usize = 512;
const MOST_EDGES: usize = 1 << 14;
/// Nor than this many pieces, when each copy of a repeat counts: one that reads nothing makes no position.
const MOST_PIECES: usize = 1 << 12;

type Bytes = [u64; 4];
/// A target and the conditions that must hold.
type Edge = (u16, u8);

#[derive(Default)]
struct Nfa {
    /// The bytes that each position reads.
    reads: Vec<Bytes>,
    first: Vec<Edge>,
    follow: Vec<Vec<Edge>>,
    /// The conditions under which a match ends after a position: each entry is enough.
    last: Vec<Vec<u8>>,
    /// The conditions under which the empty text matches.
    empty: Vec<u8>,
    edges: usize,
    pieces: usize,
}

struct Piece {
    empty: Vec<u8>,
    first: Vec<Edge>,
    last: Vec<Edge>,
}

fn has(bytes: &Bytes, b: u8) -> bool {
    bytes[usize::from(b) / 64] >> (b % 64) & 1 == 1
}

/// Adds a condition unless a weaker one is there. \b and \B together never hold.
fn add(all: &mut Vec<u8>, mask: u8) {
    if mask & (WORD | NO_WORD) != WORD | NO_WORD && !all.iter().any(|m| m & mask == *m) {
        all.retain(|m| m & mask != mask);
        all.push(mask);
    }
}

fn add_edge(all: &mut Vec<Edge>, to: u16, mask: u8) -> bool {
    if mask & (WORD | NO_WORD) == WORD | NO_WORD
        || all.iter().any(|(t, m)| *t == to && m & mask == *m)
    {
        return false;
    }
    all.push((to, mask));
    true
}

impl Nfa {
    fn new(hir: &Hir) -> Res<Nfa> {
        let mut n = Nfa::default();
        let all = n.piece(hir)?;
        n.first = all.first;
        n.empty = all.empty;
        n.last = vec![Vec::new(); n.reads.len()];
        for (p, mask) in all.last {
            add(&mut n.last[usize::from(p)], mask);
        }
        if n.first.is_empty() && n.empty.is_empty() {
            return Err("the pattern matches no line".into());
        }
        Ok(n)
    }

    fn position(&mut self, reads: Bytes) -> Res<Piece> {
        if self.reads.len() >= MOST {
            return Err(format!("more than {MOST} positions"));
        }
        let at = self.reads.len() as u16;
        self.reads.push(reads);
        self.follow.push(Vec::new());
        Ok(Piece {
            empty: Vec::new(),
            first: vec![(at, 0)],
            last: vec![(at, 0)],
        })
    }

    fn link(&mut self, last: &[Edge], first: &[Edge]) -> Res<()> {
        for (p, a) in last {
            for (q, b) in first {
                self.edges += usize::from(add_edge(&mut self.follow[usize::from(*p)], *q, a | b));
            }
            if self.edges > MOST_EDGES {
                return Err(format!("more than {MOST_EDGES} edges"));
            }
        }
        Ok(())
    }

    fn join(&mut self, a: Piece, b: Piece) -> Res<Piece> {
        self.link(&a.last, &b.first)?;
        let mut out = Piece {
            empty: Vec::new(),
            first: a.first,
            last: b.last,
        };
        for x in &a.empty {
            for (q, m) in &b.first {
                add_edge(&mut out.first, *q, x | m);
            }
            for y in &b.empty {
                add(&mut out.empty, x | y);
            }
        }
        for y in &b.empty {
            for (p, m) in &a.last {
                add_edge(&mut out.last, *p, y | m);
            }
        }
        Ok(out)
    }

    fn piece(&mut self, hir: &Hir) -> Res<Piece> {
        self.pieces += 1;
        if self.pieces > MOST_PIECES {
            return Err(format!("more than {MOST_PIECES} pieces"));
        }
        let nothing = || Piece {
            empty: vec![0],
            first: Vec::new(),
            last: Vec::new(),
        };
        match hir.kind() {
            HirKind::Empty => Ok(nothing()),
            HirKind::Literal(text) => {
                let mut out = nothing();
                for b in text.0.iter() {
                    let mut reads = [0; 4];
                    reads[usize::from(*b) / 64] = 1 << (b % 64);
                    let next = self.position(reads)?;
                    out = self.join(out, next)?;
                }
                Ok(out)
            }
            HirKind::Class(Class::Bytes(class)) => {
                let mut reads = [0u64; 4];
                for r in class.ranges() {
                    (r.start()..=r.end()).for_each(|b| reads[usize::from(b) / 64] |= 1 << (b % 64));
                }
                if reads == [0; 4] {
                    return Ok(Piece {
                        empty: Vec::new(),
                        first: Vec::new(),
                        last: Vec::new(),
                    });
                }
                self.position(reads)
            }
            HirKind::Class(Class::Unicode(class)) => {
                // The parser gives this form to some classes of ASCII too.
                if class.ranges().iter().any(|r| r.end() > '\x7F') {
                    return Err("a class of characters, not of bytes".into());
                }
                let mut reads = [0u64; 4];
                for r in class.ranges() {
                    (r.start() as u8..=r.end() as u8)
                        .for_each(|b| reads[usize::from(b) / 64] |= 1 << (b % 64));
                }
                self.position(reads)
            }
            HirKind::Look(look) => {
                let mask = match look {
                    Look::StartLF => START,
                    Look::EndLF => END,
                    Look::WordAscii => WORD,
                    Look::WordAsciiNegate => NO_WORD,
                    other => return Err(format!("no form for {other:?}")),
                };
                Ok(Piece {
                    empty: vec![mask],
                    first: Vec::new(),
                    last: Vec::new(),
                })
            }
            HirKind::Capture(c) => self.piece(&c.sub),
            HirKind::Concat(subs) => {
                let mut out = nothing();
                for sub in subs {
                    let next = self.piece(sub)?;
                    out = self.join(out, next)?;
                }
                Ok(out)
            }
            HirKind::Alternation(subs) => {
                let mut out = Piece {
                    empty: Vec::new(),
                    first: Vec::new(),
                    last: Vec::new(),
                };
                for sub in subs {
                    let next = self.piece(sub)?;
                    next.empty.into_iter().for_each(|m| add(&mut out.empty, m));
                    next.first
                        .into_iter()
                        .for_each(|(q, m)| _ = add_edge(&mut out.first, q, m));
                    next.last
                        .into_iter()
                        .for_each(|(p, m)| _ = add_edge(&mut out.last, p, m));
                }
                Ok(out)
            }
            HirKind::Repetition(rep) => {
                let mut out = nothing();
                let once = rep.max.is_none() && rep.min > 0;
                for _ in 0..rep.min - u32::from(once) {
                    let next = self.piece(&rep.sub)?;
                    out = self.join(out, next)?;
                }
                match rep.max {
                    None => {
                        let mut again = self.piece(&rep.sub)?;
                        let (last, first) = (again.last.clone(), again.first.clone());
                        self.link(&last, &first)?;
                        if !once {
                            again.empty = vec![0];
                        }
                        self.join(out, again)
                    }
                    Some(max) => {
                        // x{2,4} is x x (x (x)?)?: each copy leads only to the next one.
                        let copies: Vec<Piece> = (rep.min..max)
                            .map(|_| self.piece(&rep.sub))
                            .collect::<Res<_>>()?;
                        let mut rest = nothing();
                        for copy in copies.into_iter().rev() {
                            rest = self.join(copy, rest)?;
                            rest.empty = vec![0];
                        }
                        self.join(out, rest)
                    }
                }
            }
        }
    }
}

// --------------------------------------------------------------------------------- table of states

/// The first states, as in kernels/search.cu.
const MATCHED: u16 = 0;
const FRESH: u16 = 1;
const SKIP: u16 = 2;
const HIT: u16 = 3;
const FIRST: usize = 4;

/// More states than this is no automaton for the card. A pattern that explodes reaches it in less
/// than 1 ms.
const MOST_STATES: usize = 1024;

struct Dfa {
    /// The column of each byte. The newline has its own one, the last.
    class: [u8; 256],
    columns: usize,
    /// states * columns entries.
    rows: Vec<u16>,
}

const WORDS: usize = MOST / 64;
type Set = [u64; WORDS];

/// What the byte before a place is, and what the byte after it is.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Side {
    /// The start of the line before, its end after.
    Edge = 0,
    Word = 1,
    Other = 2,
}

fn holds(before: Side, after: Side) -> u8 {
    let word = (before == Side::Word) != (after == Side::Word);
    let if_so = |yes: bool, mask: u8| if yes { mask } else { 0 };
    if_so(before == Side::Edge, START)
        | if_so(after == Side::Edge, END)
        | if word { WORD } else { NO_WORD }
}

/// A fast hash for sets of positions. The table is short, so collisions that someone aims at cost
/// little.
#[derive(Default)]
struct Mix(u64);
impl Hasher for Mix {
    fn write(&mut self, bytes: &[u8]) {
        for part in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..part.len()].copy_from_slice(part);
            self.write_u64(u64::from_le_bytes(word));
        }
    }
    fn write_u64(&mut self, x: u64) {
        self.0 = (self.0.rotate_left(23) ^ x).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    fn finish(&self) -> u64 {
        self.0 ^ self.0 >> 32
    }
}

/// The targets of some edges: those without a condition as one set.
struct Targets {
    free: Set,
    bound: Vec<Edge>,
}

impl Targets {
    fn of(edges: &[Edge]) -> Targets {
        let mut free = [0; WORDS];
        for (q, _) in edges.iter().filter(|e| e.1 == 0) {
            free[usize::from(*q) / 64] |= 1 << (q % 64);
        }
        Targets {
            free,
            bound: edges.iter().filter(|e| e.1 != 0).copied().collect(),
        }
    }

    fn add_to(&self, set: &mut Set, now: u8) {
        set.iter_mut().zip(&self.free).for_each(|(a, b)| *a |= b);
        for (q, _) in self.bound.iter().filter(|(_, m)| m & now == *m) {
            set[usize::from(*q) / 64] |= 1 << (q % 64);
        }
    }
}

struct Part {
    /// The positions of this part.
    own: Set,
    first: Targets,
    empty: Vec<u8>,
    anchored: bool,
}

fn members(set: &Set) -> impl Iterator<Item = usize> + '_ {
    set.iter().enumerate().flat_map(|(i, word)| {
        let mut left = *word;
        std::iter::from_fn(move || {
            (left != 0).then(|| {
                let bit = left.trailing_zeros() as usize;
                left &= left - 1;
                i * 64 + bit
            })
        })
    })
}

/// The classes of bytes that no position tells apart. The newline has the last one.
fn classes(n: &Nfa, words: bool) -> ([u8; 256], usize) {
    let word = std::array::from_fn(|i| {
        (0..64)
            .filter(|b| ((i * 64 + b) as u8).is_ascii_alphanumeric() || i * 64 + b == 95)
            .fold(0u64, |w, b| w | 1 << b)
    });
    let mut sets = n.reads.clone();
    if words {
        sets.push(word);
    }
    sets.sort_unstable();
    sets.dedup();
    let mut class = [0u16; 256];
    let mut count = 1u16;
    for set in &sets {
        // Each class splits in the bytes inside and outside of the set.
        let mut inside = [u16::MAX; 256];
        let mut seen = [0u8; 256];
        for b in 0..=255u8 {
            seen[usize::from(class[usize::from(b)])] |= 1 << u8::from(has(set, b));
        }
        for b in (0..=255u8).filter(|b| has(set, *b)) {
            let c = usize::from(class[usize::from(b)]);
            if seen[c] == 3 {
                if inside[c] == u16::MAX {
                    inside[c] = count;
                    count += 1;
                }
                class[usize::from(b)] = inside[c];
            }
        }
    }
    // Numbers without a gap, and the newline last.
    let mut names = [u16::MAX; 257];
    let mut next = 0;
    let mut out = [0u8; 256];
    for b in (0..=255u8).filter(|b| *b != b'\n') {
        let c = usize::from(class[usize::from(b)]);
        if names[c] == u16::MAX {
            names[c] = next;
            next += 1;
        }
        out[usize::from(b)] = names[c] as u8;
    }
    out[10] = next as u8;
    (out, usize::from(next) + 1)
}

impl Dfa {
    fn states(&self) -> usize {
        self.rows.len() / self.columns
    }

    /// The automaton of the lines in which each of these matches somewhere: one pattern, or what a
    /// line must hold for a pattern with look-arounds. Err: why there is none inside the limit.
    fn new(all: &[Nfa], most_states: usize) -> Res<Dfa> {
        // One set of positions for all of them; done is a bit for each one that has matched.
        let mut n = Nfa::default();
        let mut parts = Vec::new();
        for one in all {
            let at = n.reads.len() as u16;
            let moved = |e: &Edge| (e.0 + at, e.1);
            n.reads.extend(&one.reads);
            n.follow.extend(
                one.follow
                    .iter()
                    .map(|to| to.iter().map(moved).collect::<Vec<_>>()),
            );
            n.last.extend(one.last.iter().cloned());
            let mut own = [0u64; WORDS];
            if n.reads.len() > MOST || all.len() > 4 {
                return Err(format!("more than {MOST} positions"));
            }
            (usize::from(at)..n.reads.len()).for_each(|p| own[p / 64] |= 1 << (p % 64));
            parts.push(Part {
                own,
                first: Targets::of(&one.first.iter().map(moved).collect::<Vec<_>>()),
                empty: one.empty.clone(),
                // When each match starts at the start of the line, an empty set after it is the end
                // of the search.
                anchored: one.first.iter().all(|e| e.1 & START != 0)
                    && one.empty.iter().all(|m| m & START != 0),
            });
        }
        let everything = (1u8 << parts.len()) - 1;
        let uses = |mask: u8| {
            let edges = all
                .iter()
                .flat_map(|n| &n.first)
                .chain(n.follow.iter().flatten())
                .any(|e| e.1 & mask != 0);
            edges
                || n.last
                    .iter()
                    .flatten()
                    .chain(all.iter().flat_map(|n| &n.empty))
                    .any(|m| m & mask != 0)
        };
        let words = uses(WORD | NO_WORD);
        let (class, columns) = classes(&n, words);
        if columns > 255 {
            return Err("more than 255 classes of bytes".into());
        }
        let newline = columns - 1;
        // For each class: the positions that read it, and what it is for \b.
        let mut reading = vec![[0u64; WORDS]; newline];
        let mut side = vec![Side::Other; newline];
        let mut known = [false; 256];
        for b in (0..=255u8).filter(|b| *b != b'\n') {
            let c = usize::from(class[usize::from(b)]);
            if !std::mem::replace(&mut known[c], true) {
                for (p, _) in n.reads.iter().enumerate().filter(|(_, r)| has(r, b)) {
                    reading[c][p / 64] |= 1 << (p % 64);
                }
                if words && (b.is_ascii_alphanumeric() || b == b'_') {
                    side[c] = Side::Word;
                }
            }
        }
        let follow: Vec<Targets> = n.follow.iter().map(|e| Targets::of(e)).collect();
        // The positions after which a match ends at once, and those where it asks for the next
        // byte.
        let (mut ends, mut asks) = ([0u64; WORDS], [0u64; WORDS]);
        for (p, masks) in n.last.iter().enumerate().filter(|(_, m)| !m.is_empty()) {
            let set = if masks.contains(&0) {
                &mut ends
            } else {
                &mut asks
            };
            set[p / 64] |= 1 << (p % 64);
        }
        // The parts that match once these positions are reached.
        let reached = |set: &Set, of: &Set, done: u8| {
            parts.iter().enumerate().fold(done, |done, (i, part)| {
                let hit = set
                    .iter()
                    .zip(of)
                    .zip(&part.own)
                    .any(|((a, b), c)| a & b & c != 0);
                done | u8::from(hit) << i
            })
        };

        let mut ids: HashMap<(Set, Side, u8), u16, BuildHasherDefault<Mix>> = HashMap::default();
        let mut todo: Vec<(Set, Side, u8)> = Vec::new();
        let mut rows: Vec<u16> = Vec::with_capacity(columns * 64);
        rows.resize(2 * columns, 0);
        for state in [SKIP, HIT] {
            rows.extend((0..newline).map(|_| state));
            rows.push(if state == HIT { MATCHED } else { FRESH });
        }
        let mut at = 0;
        let mut now = ([0u64; WORDS], Side::Edge, 0u8);
        loop {
            let (set, before, done) = now;
            // For each kind of next byte: the parts that have matched here, and the positions that
            // may read it.
            let next: [(u8, Set); 3] = [Side::Edge, Side::Word, Side::Other].map(|after| {
                if after == Side::Word && !words {
                    return (done, [0; WORDS]);
                }
                let holding = holds(before, after);
                let ok = |m: &u8| m & holding == *m;
                let mut asked = set;
                asked.iter_mut().zip(&asks).for_each(|(a, b)| *a &= b);
                let mut holds_now = [0; WORDS];
                members(&asked)
                    .filter(|p| n.last[*p].iter().any(ok))
                    .for_each(|p| holds_now[p / 64] |= 1 << (p % 64));
                let mut done = reached(&holds_now, &holds_now, done);
                for (i, part) in parts.iter().enumerate() {
                    done |= u8::from(part.empty.iter().any(ok)) << i;
                }
                let mut to = [0; WORDS];
                if after != Side::Edge && done != everything {
                    members(&set).for_each(|p| follow[p].add_to(&mut to, holding));
                    // A part that has matched asks for nothing more.
                    for (i, part) in parts.iter().enumerate() {
                        if done >> i & 1 == 1 {
                            to.iter_mut().zip(&part.own).for_each(|(a, b)| *a &= !b);
                        } else {
                            part.first.add_to(&mut to, holding);
                        }
                    }
                }
                (done, to)
            });
            let start = rows.len();
            for c in 0..newline {
                let (done, to) = &next[side[c] as usize];
                rows.push(if *done == everything {
                    HIT
                } else {
                    let mut to = *to;
                    to.iter_mut().zip(&reading[c]).for_each(|(a, b)| *a &= b);
                    let now = reached(&to, &ends, *done);
                    // A part that can only start at the start of the line, and is lost there.
                    let lost = |(i, part): (usize, &Part)| {
                        part.anchored
                            && now >> i & 1 == 0
                            && to.iter().zip(&part.own).all(|(a, b)| a & b == 0)
                    };
                    if now == everything {
                        HIT
                    } else if parts.iter().enumerate().any(lost) {
                        SKIP
                    } else {
                        for (_, part) in parts.iter().enumerate().filter(|(i, _)| now >> i & 1 == 1)
                        {
                            to.iter_mut().zip(&part.own).for_each(|(a, b)| *a &= !b);
                        }
                        let key = (to, side[c], now);
                        let fresh = (ids.len() + FIRST) as u16;
                        *ids.entry(key).or_insert_with(|| {
                            todo.push(key);
                            fresh
                        })
                    }
                });
            }
            rows.push(if next[0].0 == everything {
                MATCHED
            } else {
                FRESH
            });
            if at == 0 && start == 4 * columns {
                // The first state is the row of MATCHED and FRESH.
                let row = rows.split_off(start);
                rows[..columns].copy_from_slice(&row);
                rows[columns..2 * columns].copy_from_slice(&row);
            }
            if ids.len() + FIRST > most_states {
                return Err(format!("no automaton with {most_states} states"));
            }
            let Some(more) = todo.get(at) else { break };
            now = *more;
            at += 1;
        }
        Ok(Dfa {
            class,
            columns,
            rows,
        })
    }

    /// Whether it leads from each start of a line to a match, whatever the first byte is: such a
    /// table sorts nothing out.
    fn finds_all(&self) -> bool {
        self.rows[..self.columns]
            .iter()
            .all(|state| *state == HIT || *state == MATCHED)
    }

    /// None: the table is longer than what goes with a launch.
    fn program(&self, exact: bool) -> Option<Program> {
        let (states, mut table) = (self.states(), self.class.to_vec());
        let small = states * 256 <= DIRECT && 256 + self.rows.len() <= SMALL * 4;
        if small {
            table.extend(self.rows.iter().map(|state| *state as u8));
        } else if 256 + self.rows.len() * 2 <= LARGE * 4 {
            table.extend(self.rows.iter().flat_map(|state| state.to_le_bytes()));
        } else {
            return None;
        }
        table.resize(table.len().next_multiple_of(4), 0);
        let mut params = vec![
            table.len() as u32 / 4,
            self.columns as u32,
            states as u32,
            u32::from(self.usual()),
        ];
        params.extend(
            table
                .as_chunks()
                .0
                .iter()
                .map(|word| u32::from_le_bytes(*word)),
        );
        let (kernel, shared) = if small {
            (Kernel::Direct, states * 256)
        } else {
            (Kernel::Wide, table.len())
        };
        Some(Program {
            kernel,
            exact,
            params,
            shared: shared as u32,
        })
    }

    /// The state that most bytes of a source text lead to, except the one after a newline. It is a
    /// guess that the kernel checks: a bad one costs time and never a line.
    fn usual(&self) -> u16 {
        let mut counts = vec![0u32; self.states()];
        let mut state = FRESH;
        for byte in SAMPLE {
            state = self.rows
                [usize::from(state) * self.columns + usize::from(self.class[usize::from(*byte)])];
            counts[usize::from(state)] += 1;
        }
        // A line that comes in as a match needs no guess: its owner knows.
        [MATCHED, FRESH, HIT]
            .iter()
            .for_each(|state| counts[usize::from(*state)] = 0);
        (0..counts.len())
            .max_by_key(|state| counts[*state])
            .unwrap_or(0) as u16
    }
}

const SAMPLE: &[u8] = b"local function onTouched(part: BasePart, amount: number?)\n\tif not part.Parent then\n\t\treturn nil
\tend\n\tself._count += (amount or 1) * 2\nexport async function readAll(path: string): Promise<void> {\n    const names = [];
    for (const name of await list(path, { deep: true })) names.push(name.trim().toLowerCase());\n}\n## The rules of the app
- A long line of text, with words that people read, ends here. It has `code` in it, and a number such as 1024.\n
        \"version\": \"0.4.12\", // see https://example.com/a/b?c=d\n    let mut out = Vec::with_capacity(size + 1);\n";

// --------------------------------------------------------------------------- bits that are shifted

/// Edges that are neither to the next position nor to the same one.
const JUMPS: usize = 4;

/// A pattern as bits: one bit for each position, all of them moved with a shift (Shift-And). It
/// needs no states, so a pattern whose table explodes, such as [ab][^c]{24}[xyz], costs no more
/// than another one.
struct Shift {
    /// The positions that read each byte.
    reads: [u64; 256],
    /// The positions that can begin at each byte.
    start: u64,
    /// The positions that follow the one before them, and those that follow themselves.
    next: u64,
    loops: u64,
    /// From these bits to those.
    jumps: Vec<(u64, u64)>,
    /// The line matches when one of these is reached.
    ends: u64,
    /// How many bytes back the bits can depend on. None: on all of the line.
    memory: Option<usize>,
}

impl Shift {
    /// Bit 0 reads the newline before a line, bits 1 to n are the positions, bit n + 1 reads the
    /// newline after a line.
    fn new(n: &Nfa) -> Res<Shift> {
        let count = n.reads.len();
        if count > 62 {
            return Err(format!("{count} positions are more than 62"));
        }
        let every = n.first.iter().chain(n.follow.iter().flatten()).map(|e| e.1);
        if every
            .chain(n.last.iter().flatten().copied())
            .chain(n.empty.iter().copied())
            .any(|m| m & (WORD | NO_WORD) != 0)
        {
            return Err("\\b has no form in bits".into());
        }
        let mut s = Shift {
            reads: [0; 256],
            start: 0,
            next: 0,
            loops: 0,
            jumps: Vec::new(),
            ends: 0,
            memory: Some(count + 2),
        };
        for b in (0..=255u8).filter(|b| *b != b'\n') {
            s.reads[usize::from(b)] = n
                .reads
                .iter()
                .enumerate()
                .filter(|(_, r)| has(r, b))
                .fold(0, |all, (p, _)| all | 2 << p);
        }
        s.reads[10] = 1 | 2 << count;
        let mut edge = |from: usize, to: usize| {
            if to == from + 1 {
                s.next |= 1 << to;
            } else if to == from {
                s.loops |= 1 << to;
            } else {
                match s
                    .jumps
                    .iter_mut()
                    .find(|j: &&mut (u64, u64)| j.0 == 1 << from)
                {
                    Some(j) => j.1 |= 1 << to,
                    None => s.jumps.push((1 << from, 1 << to)),
                }
            }
        };
        let end = count + 1;
        for (q, mask) in &n.first {
            match *mask {
                0 => s.start |= 2 << q,
                START => {
                    s.start |= 1;
                    edge(0, usize::from(*q) + 1);
                }
                _ => {} // a byte after the end of the line: never
            }
        }
        for (p, edges) in n.follow.iter().enumerate() {
            edges
                .iter()
                .filter(|e| e.1 == 0)
                .for_each(|(q, _)| edge(p + 1, usize::from(*q) + 1));
        }
        for (p, masks) in n.last.iter().enumerate() {
            for mask in masks {
                match *mask {
                    0 => s.ends |= 2 << p,
                    END => {
                        s.ends |= 1 << end;
                        edge(p + 1, end);
                    }
                    _ => {}
                }
            }
        }
        for mask in &n.empty {
            if *mask != START | END {
                return Err("the empty text matches in every line".into());
            }
            s.start |= 1;
            s.ends |= 1 << end;
            edge(0, end);
        }
        // Sources with the same targets share a jump: in a.{3,9}b seven places lead to the b.
        let mut shared: Vec<(u64, u64)> = Vec::new();
        for (from, to) in std::mem::take(&mut s.jumps) {
            match shared.iter_mut().find(|j| j.1 == to) {
                Some(j) => j.0 |= from,
                None => shared.push((from, to)),
            }
        }
        s.jumps = shared;
        if s.jumps.len() > JUMPS {
            return Err(format!("{} jumps are more than {JUMPS}", s.jumps.len()));
        }
        // "next" holds for a target whatever its source is, so a target of a next edge has no other
        // neighbour before it: the position before it always leads to it. That is so by
        // construction: next has the bit only for the edge p to p + 1.
        if s.loops != 0
            || s.jumps
                .iter()
                .any(|(from, to)| to.trailing_zeros() <= 63 - from.leading_zeros())
        {
            s.memory = None;
        }
        Ok(s)
    }

    fn program(&self, exact: bool) -> Program {
        let mut params = Vec::with_capacity(Kernel::Shift.words());
        let jump = |i: usize| self.jumps.get(i).copied().unwrap_or((0, 0));
        [self.start, self.next, self.loops, self.ends]
            .iter()
            .for_each(|bits| push64(&mut params, *bits));
        (0..JUMPS).for_each(|i| push64(&mut params, jump(i).0));
        (0..JUMPS).for_each(|i| push64(&mut params, jump(i).1));
        params.extend([self.memory.unwrap_or(64).div_ceil(16) as u32, 0]);
        self.reads
            .iter()
            .for_each(|bits| push64(&mut params, *bits));
        let kernel = match (self.memory, self.jumps.is_empty()) {
            (_, false) => Kernel::ShiftJumps,
            (None, true) => Kernel::ShiftLoops,
            (Some(_), true) => Kernel::Shift,
        };
        Program {
            kernel,
            exact,
            params,
            shared: 0,
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// The lines of a text that the kernels find, one byte after the other: what they do without
    /// chunks.
    pub fn lines(program: &Program, text: &[u8]) -> Vec<usize> {
        let mut out = Vec::new();
        let mut start = 0;
        let bytes: Vec<u8> = program
            .params
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect();
        let number = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        let mut state = usize::from(FRESH);
        let (mut bits, mut found) = (1, false);
        for (at, byte) in text.iter().chain(b"\n").enumerate() {
            let hit = if matches!(program.kernel, Kernel::Direct | Kernel::Wide) {
                let table = &bytes[16..];
                let cell =
                    state * program.params[1] as usize + usize::from(table[usize::from(*byte)]);
                state = match program.kernel {
                    Kernel::Direct => usize::from(table[256 + cell]),
                    _ => usize::from(u16::from_le_bytes([
                        table[256 + 2 * cell],
                        table[257 + 2 * cell],
                    ])),
                };
                state == usize::from(MATCHED)
            } else {
                let [first, next, loops, ends] = [0, 8, 16, 24].map(number);
                let jumps = (0..JUMPS)
                    .filter(|j| bits & number(32 + 8 * j) != 0)
                    .fold(0, |to, j| to | number(64 + 8 * j));
                bits = ((bits << 1 & next) | first | bits & loops | jumps)
                    & number(104 + 8 * usize::from(*byte));
                found |= bits & ends != 0;
                found && *byte == b'\n'
            };
            if hit {
                out.push(start);
            }
            if *byte == b'\n' {
                (start, found) = (at + 1, false);
            }
        }
        out.retain(|start| *start < text.len());
        out
    }

    const TEXTS: [&[u8]; 5] = [
        b"a\nab\n\nfoo\r\nfoo_bar aab 42\n aabfoo \n(b)\tEND\nfooa\n\n_1_\xC3\xA9\xFF\0x",
        b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab\nabbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb1\nab ab\r\n",
        b"\n\n",
        b"end",
        b"x = foo(bar, 42)\n\tlocal a_b = Foo.bar  \n\xC3\x89t\xC3\xA9 a\xC2\xA0b\n",
    ];

    #[test]
    fn the_card_finds_the_lines_that_pcre2_finds() {
        const EXACT: [&str; 29] = [
            "a",
            "foo",
            "(?i)foo_b",
            r"\(",
            r"fo\w+r",
            "foo|end|42",
            "^",
            "$",
            "^$",
            "a*",
            "^ab",
            "ab$",
            r"ab\r$",
            r"end\s*$",
            r"\bfoo\b",
            r"\Bfoo",
            "[^a]b",
            r"\d+\s",
            "a.{3,9}b",
            "(a|b)(foo)+",
            r"\Aab",
            r"b\z",
            r"\w{300}",
            r"[^\x00-\x7F]",
            "é",
            r"\p{Lu}",
            r"a\hb",
            "[ab]{40,}",
            "^a.{30,}b$",
        ];
        const WIDER: [&str; 8] = [
            r"(?=a)a+b",
            "(?<!a)b",
            r"(\w)\1",
            "a++b",
            r"foo\K_",
            "(?>a+)b",
            r"foo(?!_).*\d",
            r"(\w+)\s\1",
        ];
        const BITS: [&str; 4] = [
            "[ab][^c]{24}[ab]",
            "[ab][^c]{24}[ab]1$",
            r"[ab][^(]{25,}\d",
            "^foo|[ab][^c]{24,27}(?:1|ab)",
        ];
        for (patterns, exact) in [(&EXACT[..], true), (&WIDER, false), (&BITS, true)] {
            for pattern in patterns {
                let program =
                    Program::build(pattern, true).unwrap_or_else(|why| panic!("{pattern}: {why}"));
                assert_eq!(program.exact, exact, "{pattern}");
                assert!(program.params.len() <= program.kernel.words(), "{pattern}");
                let regex = compile(pattern).unwrap();
                for text in TEXTS {
                    let mut start = 0;
                    let mut want = Vec::new();
                    for line in text.split(|byte| *byte == b'\n') {
                        if start < text.len() && regex.is_match(line).unwrap() {
                            want.push(start);
                        }
                        start += line.len() + 1;
                    }
                    let mut got = lines(&program, text);
                    if !exact {
                        assert!(
                            want.iter().all(|line| got.contains(line)),
                            "{pattern}: {want:?} in {got:?}"
                        );
                        got.clone_from(&want);
                    }
                    assert_eq!(got, want, "{pattern} ({:?})", program.kernel);
                }
            }
        }
        assert_ne!(
            Program::build(BITS[0], true).unwrap().kernel,
            Kernel::Direct
        );
    }

    #[test]
    fn a_pattern_without_a_small_form_is_left_to_the_cpu() {
        for pattern in ["a*", r"\w{800}", r"a\nb", r"\x{C3}.", r"(?R)?"] {
            assert!(Program::new(pattern).is_err(), "{pattern}");
        }
    }

    #[test]
    fn a_byte_that_is_blank_and_no_space_is_left_to_pcre2() {
        let text = "voil\u{e0}\n\u{4f60}\u{597d}\na b\n\u{2820}\n".as_bytes();
        for pattern in [
            r"\S+\h",
            r"(?i)\S+\h",
            r"\h+\S",
            r"\S+\v",
            r"\v+\S",
            r"(?:\S)+[a\h]",
            r"[^\s]+\h",
            r"[[:^space:]]+\v",
            r"[\S]+\h",
        ] {
            let program = Program::build(pattern, true).unwrap();
            let regex = compile(pattern).unwrap();
            let mut start = 0;
            let mut want = Vec::new();
            for line in text.split(|byte| *byte == b'\n') {
                if start < text.len() && regex.is_match(line).unwrap() {
                    want.push(start);
                }
                start += line.len() + 1;
            }
            let got = lines(&program, text);
            let all = want.iter().all(|line| got.contains(line));
            assert!(
                all && (!program.exact || got == want),
                "{pattern}: {got:?}, PCRE2 {want:?}"
            );
        }
    }

    #[test]
    fn a_pattern_that_the_regex_crate_reads_in_another_way_is_not_exact() {
        for pattern in [r"(?x)[^a b]", "(?x)a+ +a", "1[[:<:]]", "[[:a]x[b:]]"] {
            assert!(compile(pattern).is_ok(), "{pattern}");
            let exact = Program::build(pattern, true).is_ok_and(|program| program.exact);
            assert!(!exact, "{pattern}");
        }
    }

    #[test]
    fn a_short_pattern_that_grows_without_end_is_given_up_early() {
        // Each back reference holds the groups of the ones before it: 10 to the power of 6 copies of an "a".
        let copies = (1..=6).rev().fold("a".to_string(), |inner, group| {
            format!("({inner}){}", format!("\\{group}").repeat(10))
        });
        // A repeat of what reads nothing makes no position, so the limit of positions never ends it.
        for pattern in [copies.as_str(), r"(?:\n{65535}){1000}"] {
            assert!(compile(pattern).is_ok(), "{pattern}");
            let hir = needs(pattern).map(|all| all.iter().map(Nfa::new).all(|nfa| nfa.is_err()));
            assert_ne!(hir, Some(false), "{pattern}");
            assert!(Program::new(pattern).is_err(), "{pattern}");
        }
    }
}
