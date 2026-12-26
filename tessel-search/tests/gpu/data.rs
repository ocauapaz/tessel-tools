//! The texts and patterns of a check of the card, and the reference: PCRE2 on each line alone.

use std::path::Path;

use pcre2::bytes::Regex;
use rayon::prelude::*;
use tessel_search::gpu::answer::{Told, Unsure};
use tessel_search::search::compile;
use tessel_search::walk;

pub type Res<T> = Result<T, String>;

/// The patterns of the measurements: words, regular expressions, some without any plain text, some
/// in any case, and some that only PCRE2 reads.
pub const PATTERNS: [(&str, &str); 46] = [
    ("lit1", "blenderToolDefinition"),
    ("lit2", "testLabel"),
    ("lit3", "modelRigMeshes"),
    ("lit4", "AlreadyClaimed"),
    ("lit5", "Legendary"),
    ("lit6", "TweenService"),
    ("lit7", "FYAGameConfig"),
    ("lit8", "Disconnect"),
    ("lit9", "ReplicatedStorage"),
    ("lit10", "framework"),
    ("re1", r"function\s+\w+admin"),
    ("re2", r"\binstance\b\s*[=(]"),
    ("re3", "(RepoDeps|setUserAgentOverride|language)"),
    ("re4", r"^\s*local\s+anch\w*"),
    ("re5", r"return\s+\w+\.\w+\[\w+\]"),
    ("re6", r#"import .*from ['"]node:\w+['"]"#),
    ("re7", r#"[A-Z]\w+Service:Get\w+\(['"]"#),
    ("re8", r"\.new\([0-9.]+, *[0-9.]+, *[0-9.]+\)"),
    ("re9", r"error\([^)]{40,}\)"),
    ("re10", r"async \w+\(.*\): Promise<\w+>"),
    ("no1", r"\b[0-9a-f]{40}\b"),
    ("no2", r"\d{4}-\d{2}-\d{2}"),
    ("no3", r"\w{48,}"),
    ("no4", r"[^\x00-\x7F]{6,}"),
    ("no5", r"^\t{7,}\S"),
    ("no6", r"\S[ \t]{2,}\r?$"),
    (
        "no7",
        r"\b[A-Z][a-z]+[A-Z][a-z]+[A-Z][a-z]+[A-Z][a-z]+[A-Z][a-z]+\b",
    ),
    ("no8", "^.{230,250}$"),
    ("no9", r"[a-z]\d[a-z]\d[a-z]\d"),
    ("no10", r"\([^()]*\([^()]*\([^()]*\([^()]*\)"),
    ("real1", r"function \w+Service"),
    ("real2", "(?i)todo|fixme|hack:"),
    ("real3", r"require\(.*(Config|Types)\)"),
    ("real4", r"local\s+\w+\s*=\s*game:GetService\("),
    ("real5", r"\.(Position|CFrame)\s*=[^=]"),
    ("ci1", "(?i)Legendary"),
    ("ci2", "(?i)profilestore"),
    ("ci3", r"(?i)\bnot found\b"),
    ("hard1", r"(?<!local )function \w+Grep"),
    ("hard2", r"\b(\w{4,}) \1\b"),
    ("hard3", r"(\w+)\.(\w+) = \1\.\2"),
    ("hard4", r"^(?=.*server)(?=.*client).*\d"),
    ("hard5", r"\p{Lu}\p{Ll}+Controller"),
    ("hard6", r"[ab][^c]{24}[xyz]\d"),
    ("hard7", "(?>[A-Z]+_)[A-Z]+_ID"),
    ("hard8", r"end\r$"),
];

/// The different texts below a folder that a search would hold: no binary file, none over 8 MB, and
/// 256 MB in all.
pub fn texts_below(root: &Path) -> Res<Vec<Vec<u8>>> {
    let paths = walk::walk(root, None, walk::Rules::Any, walk::Depth::Deep)?.paths;
    let read = |path: &String| {
        let text = std::fs::read(root.join(path)).ok()?;
        let binary = text[..text.len().min(8000)].contains(&0);
        (!binary && text.len() <= 8 << 20).then_some(text)
    };
    let mut texts: Vec<Vec<u8>> = paths.par_iter().filter_map(read).collect();
    texts.par_sort_unstable();
    texts.dedup();
    let mut bytes = 0;
    texts.retain(|text| {
        bytes += text.len();
        bytes <= 256 << 20
    });
    Ok(texts)
}

/// This repository, or this crate alone where the crate stands outside of it.
pub fn own_folder() -> &'static Path {
    let crate_folder = Path::new(env!("CARGO_MANIFEST_DIR"));
    let above = crate_folder.ancestors().nth(2);
    above
        .filter(|root| root.join(".git").exists())
        .unwrap_or(crate_folder)
}

/// Lines, each as its text and the byte with which it starts.
pub type Lines = Vec<(u32, u32)>;

/// Each line that matches.
pub fn truth<T: AsRef<[u8]> + Sync>(regex: &Regex, texts: &[T]) -> Res<Lines> {
    let parts: Res<Vec<Lines>> = texts
        .par_iter()
        .enumerate()
        .map_init(
            || regex.clone(),
            |regex, (i, text)| {
                let (text, mut out, mut from) = (text.as_ref(), Vec::new(), 0);
                while from < text.len() {
                    let to =
                        memchr::memchr(b'\n', &text[from..]).map_or(text.len(), |at| from + at);
                    if regex.is_match(&text[from..to]).map_err(|e| e.to_string())? {
                        out.push((i as u32, from as u32));
                    }
                    from = to + 1;
                }
                Ok(out)
            },
        )
        .collect();
    Ok(parts?.concat())
}

fn matches<T: AsRef<[u8]>>(regex: &Regex, texts: &[T], line: (u32, u32)) -> Res<bool> {
    let text = &texts[line.0 as usize].as_ref()[line.1 as usize..];
    let end = memchr::memchr(b'\n', text).unwrap_or(text.len());
    regex.is_match(&text[..end]).map_err(|e| e.to_string())
}

/// Holds an answer of the card against the reference, after PCRE2 has decided the lines that the
/// card was not sure of. Gives how many these were. Err: where the two differ.
pub fn compare<T: AsRef<[u8]>>(
    regex: &Regex,
    texts: &[T],
    want: &Lines,
    told: &Told,
) -> Res<usize> {
    match told {
        Told::Lines(answer) => {
            if let Some(count) = answer.count().filter(|count| *count != want.len()) {
                return Err(format!("the sure count is {count}, not {}", want.len()));
            }
            let mut lines: Lines = Vec::with_capacity(answer.starts.len());
            for (text, starts) in answer.lines() {
                lines.extend(starts.iter().map(|start| (text, *start)));
            }
            let checked: Vec<u32> = match &answer.unsure {
                Unsure::Some(some) => some.clone(),
                Unsure::All => (0..lines.len() as u32).collect(),
            };
            let mut wrong = vec![false; lines.len()];
            for at in &checked {
                wrong[*at as usize] = !matches(regex, texts, lines[*at as usize])?;
            }
            let mut wrong = wrong.into_iter();
            lines.retain(|_| !wrong.next().unwrap_or(false));
            differ(want, &lines)?;
            Ok(checked.len())
        }
        Told::Texts { hit, unsure, whole } => {
            let mut named = hit.clone();
            for (text, start) in unsure {
                if hit[*text as usize] {
                    return Err(format!("text {text} has a hit and a line that is not sure"));
                }
                named[*text as usize] |= matches(regex, texts, (*text, *start))?;
            }
            let of = |named: Vec<bool>| -> Lines {
                let some = named.into_iter().enumerate().filter(|(_, named)| *named);
                some.map(|(text, _)| (text as u32, 0)).collect()
            };
            let mut wanted = vec![false; texts.len()];
            want.iter().for_each(|line| wanted[line.0 as usize] = true);
            if *whole {
                differ(&of(wanted), &of(named))?;
            } else if hit
                .iter()
                .zip(&wanted)
                .any(|(hit, wanted)| *hit && !*wanted)
            {
                return Err("a text without a match has a hit".into());
            }
            Ok(unsure.len())
        }
    }
}

fn differ(want: &Lines, got: &Lines) -> Res<()> {
    if want == got {
        return Ok(());
    }
    let only = |x: &Lines, y: &Lines| -> Lines {
        let of = x.iter().filter(|line| y.binary_search(line).is_err());
        of.copied().collect()
    };
    let (missing, extra) = (only(want, got), only(got, want));
    let few = |x: &Lines| x[..x.len().min(4)].to_vec();
    Err(format!(
        "{} missing {:?}, {} too many {:?}",
        missing.len(),
        few(&missing),
        extra.len(),
        few(&extra)
    ))
}

/// The pattern as PCRE2 reads it, with a limit: some random ones need minutes there. A search in
/// which it gives up is left out.
pub fn bounded(pattern: &str) -> Option<Regex> {
    compile(&format!("(*LIMIT_MATCH=50000){pattern}")).ok()
}

/// xorshift64*: the same numbers in each run.
pub struct Random(pub u64);

impl Random {
    pub fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % n
    }
}
