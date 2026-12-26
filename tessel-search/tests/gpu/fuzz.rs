//! Random texts and patterns, and random orders of put, free, trim and search, against PCRE2 on
//! each line.

use tessel_search::gpu::answer::Fault;
use tessel_search::gpu::automaton::Program;
use tessel_search::gpu::engine::{Config, Engine};
use tessel_search::gpu::layout::{Shape, Slot};
use tessel_search::gpu::Side;

use crate::data::{bounded, compare, truth, Random, Res, PATTERNS};

/// Patterns that looked for trouble in the studies before this one.
const KNOWN: &[&str] = &[
    "a",
    "ab",
    "foo",
    "foo_bar",
    "aabfoo",
    "(?i)foo",
    "(?i)foo_b",
    "zzzz",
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
    r"^\s*$",
    r"\bfoo\b",
    r"\Bfoo",
    "[^a]b",
    r"\d+\s",
    r"[^\x00-\x7F]+",
    r"a\nb",
    r"a\s+b",
    r"\Aab",
    r"b\z",
    "(?s)a.b",
    "a.{3,9}b",
    "(a|b)(foo)+",
    "x{0}a",
    "(?<!a)b",
    "a(?=b)",
    "foo(?!_)",
    r"(\w)\1",
    r"\b(\w+) \1\b",
    "(?>a+)b",
    "a++b",
    r"foo\K_bar",
    "[ab].{20}[AB]",
    r"\x00",
    "(?i)END|Foo",
    "(?<=foo)_",
    r"(?<=a|b)\d",
    "(?<!foo|b)a",
    "(?<=^ab)b",
    r"^(?=.*foo)(?=.*end).*\d",
    "^(?!.*foo).*ab",
    r"(?=(\w+))\1_",
    r"(?!(a)b)a\d",
    r"(a|ab)(b|)\2\d",
    "(?>a|ab)b",
    "(?>a*)ab",
    "(?:ab|a)++b",
    "a?+ab",
    r"\w*+\s",
    r"(\w)(?:\1|b)+?\d",
    r"(a+?)\1$",
    r"^(\w+?)\1$",
    "(a*)*b(?=b)",
    "(?:a|b)*?(?=foo)f",
    r"(a|b|)+\1o",
    r"((a|b)c?){2,3}\2",
    r"(?:(a)|(b)|f)+\1",
    r"(?i)(foo)\1",
    "(?i)(?<=O)_B",
    r"\b(?=\w{5})\w*a\b",
    r"(?!\s)\W(?<!\()\w",
    r"(?<=\bfoo)\b",
    r"[^a](?![\w ])",
    r"(.)(.)(.)\3\2\1",
    r"(\d+)(?:.*)\1$",
    r"(?<x>ab)\1",
    "(?s:a.)(?=b)",
    r"(foo(?=_))(_bar)?\s(?!\1)",
    r"(?=a)(?=.b)..\S",
    r"\p{Lu}\p{Ll}+",
    r"[\p{Lu}_]\P{L}",
    r"(?i)\p{Lu}o",
    r"a\hb",
    r"[^\h]\h{2,}",
    r"(\w)(\w)\2\1",
    r"(?i)(a|b)\1",
    r"(\bfoo\b).*\1",
    r"((a)|b)+\2",
    r"(?:(?i)a(b))\1",
    r"(a*)b\1$",
    r"(?s)(o.)\1",
    r"(\w+)\s\1",
    "foo_barfoo_bar",
    "(?i)aabFOO",
    "[ab]{17}",
    "[ab]{40,}",
    r"[ab][^c]{24}[AB]\w",
    r"foo[^)]{40,}\)",
    "^.{39,41}$",
    r"\b\w{33,}\b",
    "^[^f]*$",
    r"(foo|end)\b.*\b(42|ab)\b",
    r"\x{C3}\x{A9}",
    "[^a]$",
    "é",
    "aé+",
    "[éb]a",
    "(?i)é|FOO",
    r"[^\x80-\xFF]é",
    "^$|é",
];

const PIECES: [&[u8]; 22] = [
    b"a",
    b"b",
    b"ab",
    b"aab",
    b"A",
    b"B",
    b" ",
    b"\t",
    b"(",
    b")",
    b"foo",
    b"Foo",
    b"fo",
    b"foo_bar",
    b"1",
    b"42",
    b"\xC3\xA9",
    b"\xFF",
    b"_",
    b"end",
    b"\r",
    b"x",
];

/// A text of this length: few letters, so that short patterns match often and nearly match more
/// often.
fn text(r: &mut Random, length: usize, chunk: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(length + 8);
    let long = r.below(4) == 0;
    while out.len() < length {
        let line = match r.below(12) {
            0 | 1 => 0,
            2 => [15, 16, 17, 39, 40, 41, 63, 64, 65][r.below(9)],
            3 => (chunk * (1 + r.below(2)) + 2).saturating_sub(r.below(5)),
            4 if long => r.below(chunk * 12),
            5 if long => chunk + 256 + r.below(64),
            _ => r.below(90),
        };
        let end = out.len() + line;
        // Some lines are of one kind of byte, as a long run of a class is.
        let one = (r.below(5) == 0).then(|| r.below(PIECES.len()));
        while out.len() < end {
            out.extend_from_slice(PIECES[one.unwrap_or_else(|| r.below(PIECES.len()))]);
        }
        out.truncate(end);
        // And with a start and an end of its own, a match goes over all of the run and over several
        // chunks.
        if one.is_some() && line > 8 && r.below(3) > 0 {
            for at in [end - line, end - 1] {
                out[at] = b"abAB1f_)"[r.below(8)];
            }
        }
        out.extend_from_slice([&b"\n"[..], b"\n", b"\r\n"][r.below(3)]);
    }
    out.truncate(length);
    // A NUL in the first 8,000 bytes makes a file binary: such a text never comes here.
    for _ in 0..if length > 8000 { 1 + r.below(20) } else { 0 } {
        out[8000 + r.below(length - 8000)] = 0;
    }
    if r.below(2) == 0 {
        if let Some(last) = out.last_mut() {
            *last = b'\n';
        }
    }
    out
}

/// Most often near a border of a chunk or of a block.
fn length(r: &mut Random, shape: Shape) -> usize {
    let (chunk, block) = (shape.chunk as usize, (shape.chunk * shape.block) as usize);
    let near = |r: &mut Random, size: usize, most: usize| {
        (size * r.below(most + 1) + 2).saturating_sub(r.below(5))
    };
    match r.below(8) {
        0 => r.below(40),
        1 => near(r, block, 3).min(3 * block),
        2 | 3 => near(r, chunk, (3 * shape.block as usize).min(40)).min(3 * block),
        4 => r.below(3 * block + 1),
        _ => r.below((12 * chunk).min(3 * block)),
    }
}

/// A pattern from small parts. Many are nonsense, and some PCRE2 refuses: those are left out.
fn pattern(r: &mut Random, depth: usize) -> String {
    const ATOMS: [&str; 34] = [
        "a",
        "b",
        "A",
        "foo",
        "_",
        "1",
        " ",
        ".",
        "[ab]",
        "[^a]",
        r"\w",
        r"\d",
        r"\s",
        r"\S",
        r"\W",
        r"\b",
        r"\B",
        "^",
        "$",
        r"\r",
        "é",
        r"\xFF",
        "[a-f]",
        "[^ab ]",
        r"\(",
        "end",
        "x",
        r"\x00",
        r"\h",
        r"\p{Lu}",
        "[[:alpha:]]",
        r"\D",
        "[^\\w]",
        "4",
    ];
    const COUNTS: [&str; 16] = [
        "", "", "", "", "", "*", "+", "?", "{2}", "{1,3}", "{2,}", "*?", "+?", "{0,2}?", "{17}",
        "{5,40}",
    ];
    let mut out = String::new();
    for _ in 0..1 + r.below(4) {
        let part = match r.below(if depth == 0 { 8 } else { 16 }) {
            0..=7 => ATOMS[r.below(ATOMS.len())].to_string(),
            8 => format!("(?:{})", pattern(r, depth - 1)),
            9 => format!("({})", pattern(r, depth - 1)),
            10 => format!("(?:{}|{})", pattern(r, depth - 1), pattern(r, depth - 1)),
            11 => format!("({}|{}|)", pattern(r, depth - 1), pattern(r, depth - 1)),
            12 => format!("(?i:{})", pattern(r, depth - 1)),
            13 => format!("[{}é_]", ["ab", "^x", "0-9"][r.below(3)]),
            14 => format!(
                "(?{}{})",
                ["=", "!", ">"][r.below(3)],
                pattern(r, depth - 1)
            ),
            _ => [
                "(?<=a)", "(?<!foo)", r"(a|b)\1", "a++", r"(\w)\1", "(?<=^a)",
            ][r.below(6)]
            .to_string(),
        };
        let place = ["^", "$", r"\b", r"\B"].contains(&part.as_str())
            || part.starts_with("(?=")
            || part.starts_with("(?!");
        out.push_str(&part);
        if !place {
            out.push_str(COUNTS[r.below(COUNTS.len())]);
            if r.below(40) == 0 {
                out.push('+');
            }
        }
    }
    if depth > 0 && r.below(12) == 0 {
        out.insert_str(0, "(?i)");
    }
    out
}

/// A pattern with a long count: its table has too many states, so it goes to the bits.
fn counted(r: &mut Random) -> String {
    const CLASSES: [&str; 12] = [
        "[ab]",
        "[^a]",
        r"\w",
        "[^(]",
        "[^)]",
        ".",
        r"\S",
        "[a-f]",
        "[AB]",
        "a",
        r"\W",
        "[^\\x80-\\xFF]",
    ];
    let class = |r: &mut Random| CLASSES[r.below(CLASSES.len())];
    let few = 17 + r.below(24);
    let count = [
        format!("{{{few}}}"),
        format!("{{{few},}}"),
        format!("{{{few},{}}}", few + 1 + r.below(3)),
    ][r.below(3)]
    .clone();
    let end = ["", "$", r"\w", "?b", "+x", "|foo", "(?:foo|a)", r"\r?$"][r.below(8)];
    let start = ["", "", "^", "foo", "(?i)", r"\s*", "^foo|", "^[ab]{3}|"][r.below(8)];
    format!("{start}{}{}{count}{}{end}", class(r), class(r), class(r))
}

/// What a run did, so that one that did nothing shows it.
#[derive(Debug, Default)]
pub struct Count {
    pub searches: usize,
    pub lines: usize,
    /// Lines that PCRE2 had to decide after the card.
    pub checked: usize,
    /// Patterns that the card does not take, and searches in which PCRE2 gave up.
    pub refused: usize,
    pub given_up: usize,
    pub puts: usize,
    /// Searches of a freed slot, each of them refused.
    pub stale: usize,
    pub full: usize,
    pub trimmed: u32,
}

/// A pattern as PCRE2 and as the card reads it.
struct One {
    pattern: String,
    regex: pcre2::bytes::Regex,
    program: Program,
}

fn programs(patterns: impl IntoIterator<Item = String>, count: &mut Count) -> Vec<One> {
    let mut out = Vec::new();
    for pattern in patterns {
        let Some(regex) = bounded(&pattern) else {
            continue; // PCRE2 refuses it, so no search gets so far
        };
        match Program::build(&pattern, true) {
            Ok(program) => out.push(One {
                pattern,
                regex,
                program,
            }),
            Err(_) => count.refused += 1,
        }
    }
    out
}

/// One search against the reference.
fn check(
    engine: &mut Engine,
    one: &One,
    slots: &[Slot],
    texts: &[&[u8]],
    count: &mut Count,
) -> Res<()> {
    let Ok(want) = truth(&one.regex, texts) else {
        count.given_up += 1;
        return Ok(());
    };
    let told = engine.search(&one.program, slots);
    // More lines to check than the card is asked for: that is an answer too, and the CPU has the
    // question.
    if let (Err(Fault::TooMany(_)), false) = (&told, one.program.exact) {
        return Ok(());
    }
    let checked = told
        .map_err(|fault| format!("{fault:?}"))
        .and_then(|told| compare(&one.regex, texts, &want, &told));
    let kernel = one.program.kernel;
    count.checked += checked.map_err(|why| format!("{:?} ({kernel:?}): {why}", one.pattern))?;
    count.searches += 1;
    count.lines += want.len();
    Ok(())
}

/// Blocks so small that a long text goes over several of them, and launches so short that a search
/// needs many. chunk: that of the kernels. With 32 bytes a border of a chunk stands at almost every
/// byte.
pub fn shapes(chunk: u32) -> Vec<Config> {
    let base = Config::new(256 << 20);
    let of = |block, threads, launch, stage| Config {
        shape: Shape { chunk, block },
        threads,
        launch,
        stage,
        most: 128,
        ..base
    };
    vec![
        of(32, 32, 32, 7),
        of(32, 64, 256, 1000),
        of(64, 32, 96, 33),
        of(32, 128, 128, 64),
        of(32, 256, base.launch, base.stage),
    ]
}

fn put_all(engine: &mut Engine, texts: &[Vec<u8>]) -> Res<Vec<Slot>> {
    let slots: Result<Vec<Slot>, Fault> = texts.iter().map(|text| engine.put(text)).collect();
    slots.map_err(|fault| format!("{fault:?}"))
}

/// At least so many random pairs of a pattern and a text, on each shape, and every pattern of
/// PATTERNS and KNOWN.
pub fn pairs(engine: &mut Engine, shape: Shape, wanted: usize, r: &mut Random) -> Res<Count> {
    let mut count = Count::default();
    let mut known: Vec<String> = KNOWN
        .iter()
        .copied()
        .chain(PATTERNS.map(|(_, pattern)| pattern))
        .map(String::from)
        .collect();
    let mut pairs = 0;
    while pairs < wanted || !known.is_empty() {
        let texts: Vec<Vec<u8>> = (0..8)
            .map(|_| {
                let length = length(r, shape);
                text(r, length, shape.chunk as usize)
            })
            .collect();
        let slots = put_all(engine, &texts)?;
        count.puts += texts.len();
        let lines: Vec<&[u8]> = texts.iter().map(Vec::as_slice).collect();
        let mut some: Vec<String> = (0..24)
            .map(|i| if i < 20 { pattern(r, 2) } else { counted(r) })
            .collect();
        some.extend(known.drain(..known.len().min(20)));
        for one in programs(some, &mut count) {
            check(engine, &one, &slots, &lines, &mut count)?;
            pairs += lines.len();
        }
        slots.iter().for_each(|slot| _ = engine.free(*slot));
    }
    Ok(count)
}

/// A text of each length from 0 to three blocks, so that each kind of end stands at each place.
pub fn lengths(engine: &mut Engine, shape: Shape, step: usize, r: &mut Random) -> Res<Count> {
    let mut count = Count::default();
    let few = [
        "b$",
        "^$",
        r"foo|\bend",
        "[ab][^c]{24}[AB]",
        r"a[^(]{40,}\)",
        r"(\w)\1\w",
    ];
    let few = programs(few.map(String::from), &mut count);
    let most = (3 * shape.chunk * shape.block) as usize;
    let all: Vec<usize> = (0..=most).step_by(step).collect();
    for some in all.chunks(24) {
        let texts: Vec<Vec<u8>> = some
            .iter()
            .map(|length| text(r, *length, shape.chunk as usize))
            .collect();
        let slots = put_all(engine, &texts)?;
        count.puts += texts.len();
        let texts: Vec<&[u8]> = texts.iter().map(Vec::as_slice).collect();
        for one in &few {
            check(engine, one, &slots, &texts, &mut count)
                .map_err(|why| format!("lengths from {}: {why}", some[0]))?;
        }
        slots.iter().for_each(|slot| _ = engine.free(*slot));
    }
    Ok(count)
}

/// Random orders of put, free, trim and search, in which the place of a freed text is taken again.
/// The engine must have few blocks, so that it is often full.
pub fn sequences(engine: &mut Engine, shape: Shape, wanted: usize, r: &mut Random) -> Res<Count> {
    let mut count = Count::default();
    let all = programs(KNOWN.iter().map(|p| p.to_string()), &mut count);
    let mut held: Vec<(Slot, Vec<u8>)> = Vec::new();
    let mut gone: Vec<Slot> = Vec::new();
    for sequence in 0..wanted {
        let fault = |e: Fault| format!("sequence {sequence}, {shape:?}: {e:?}");
        let mut last: Vec<usize> = Vec::new();
        for _ in 0..6 + r.below(20) {
            match r.below(10) {
                0..=3 => {
                    let length = length(r, shape);
                    let text = text(r, length, shape.chunk as usize);
                    match engine.put(&text) {
                        Ok(slot) => {
                            count.puts += 1;
                            held.push((slot, text));
                        }
                        Err(Fault::Full(_)) => {
                            count.full += 1;
                            for (slot, _) in held.drain(..held.len().div_ceil(2)) {
                                engine.free(slot);
                                gone.push(slot);
                            }
                            last.clear();
                        }
                        Err(e) => return Err(fault(e)),
                    }
                }
                4 | 5 if !held.is_empty() => {
                    let at = r.below(held.len());
                    // Now and then the same question before and after it.
                    let all_slots: Vec<Slot> = if r.below(3) == 0 {
                        held.iter().map(|(slot, _)| *slot).collect()
                    } else {
                        Vec::new()
                    };
                    let program = &all[0].program;
                    if !all_slots.is_empty() {
                        engine.search(program, &all_slots).map_err(fault)?;
                    }
                    let (slot, _) = held.swap_remove(at);
                    if !engine.free(slot) {
                        return Err("a slot was gone before it was freed".into());
                    }
                    if !all_slots.is_empty()
                        && engine.search(program, &all_slots) != Err(Fault::Stale)
                    {
                        return Err("a slot was read after it was freed".into());
                    }
                    gone.push(slot);
                    last.clear();
                }
                6 if r.below(4) == 0 => count.trimmed += engine.trim().map_err(fault)?,
                7 if !gone.is_empty() => {
                    // A freed slot names nothing, also when its place is taken again and it stands
                    // among good ones.
                    let mut slots: Vec<Slot> = held.iter().map(|(slot, _)| *slot).collect();
                    slots.push(gone[r.below(gone.len())]);
                    if engine.free(slots[slots.len() - 1])
                        || engine.search(&all[0].program, &slots) != Err(Fault::Stale)
                    {
                        return Err("a freed slot was read again".into());
                    }
                    count.stale += 1;
                }
                _ => {
                    // Some texts in any order; half of the time the same as in the last search.
                    if last.is_empty() || r.below(2) == 0 {
                        last = (0..held.len()).filter(|_| r.below(3) > 0).collect();
                        for i in (1..last.len()).rev() {
                            last.swap(i, r.below(i + 1));
                        }
                    }
                    let slots: Vec<Slot> = last.iter().map(|i| held[*i].0).collect();
                    let texts: Vec<&[u8]> = last.iter().map(|i| held[*i].1.as_slice()).collect();
                    let one = &all[r.below(all.len())];
                    check(engine, one, &slots, &texts, &mut count)
                        .map_err(|why| format!("sequence {sequence}, {shape:?}: {why}"))?;
                }
            }
        }
    }
    held.iter().for_each(|(slot, _)| _ = engine.free(*slot));
    Ok(count)
}
