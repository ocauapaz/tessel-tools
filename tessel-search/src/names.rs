//! The paths and the symbols of a list of files, each in one text. To read such a text takes
//! microseconds, where to go to each file for its name takes milliseconds.

use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use memchr::memmem;
use rayon::prelude::*;

use crate::index::Entry;

/// The paths of a list as the file system compares them.
#[derive(Default)]
pub struct Names {
    text: String,
    /// Where each path starts in `text`, and where the last one ends.
    starts: Vec<u32>,
    /// The `tail_of` each path.
    pub tails: Vec<u64>,
}

impl Names {
    pub fn of<'a>(names: impl Iterator<Item = &'a str>) -> Names {
        let (count, _) = names.size_hint();
        let mut all = Names {
            text: String::with_capacity(count * 64),
            starts: Vec::with_capacity(count + 1),
            tails: Vec::with_capacity(count),
        };
        all.starts.push(0);
        for name in names {
            all.text.push_str(name);
            all.starts.push(all.text.len() as u32);
            all.tails.push(tail_of(name));
        }
        all
    }

    pub fn get(&self, at: usize) -> &str {
        &self.text[self.starts[at] as usize..self.starts[at + 1] as usize]
    }
}

/// The last eight bytes of a name as a number, the last one highest: that alone tells whether the name
/// ends with a short text.
pub fn tail_of(name: &str) -> u64 {
    let bytes = name.as_bytes();
    match bytes.last_chunk() {
        Some(last) => u64::from_le_bytes(*last),
        None => (bytes.iter()).fold(0, |tail, byte| tail >> 8 | u64::from(*byte) << 56),
    }
}

/// The path of each code file of a list and the names of its symbols, one to a line in lower case.
#[derive(Default)]
pub struct Symbols {
    text: String,
    files: Vec<Code>,
}

struct Code {
    /// The place of the file in the list.
    at: u32,
    /// Where its path starts in the text, and where the names of its symbols do.
    path: u32,
    names: u32,
    symbols: u32,
    requires: bool,
}

/// A file of a map.
pub struct Mapped<'a> {
    /// Its place in the list.
    pub at: usize,
    /// How many symbols it has, and whether it imports something.
    pub symbols: usize,
    pub requires: bool,
    /// The names of its symbols, one to a line, where the query is in those and not in its path.
    pub names: Option<&'a str>,
}

impl Symbols {
    /// Those of the files at `places`, in order. An outline that is not kept yet is read.
    pub fn of(root: &Path, entries: &[Arc<Entry>], places: &[usize]) -> Result<Symbols, String> {
        let code = || places.iter().filter(|at| entries[**at].code);
        let missing: Vec<&usize> = code().filter(|at| !entries[**at].has_outline()).collect();
        let read = |at: &&usize| entries[**at].outline(root).map(|_| ());
        match missing.len() {
            // A few are read before another thread wakes.
            0..=3 => missing.iter().try_for_each(read)?,
            _ => missing.par_iter().try_for_each(read)?,
        }
        let mut all = Symbols::default();
        for at in code() {
            let entry = &entries[*at];
            let kept = entry.outline(root)?;
            let path = all.text.len() as u32;
            all.text.push_str(&entry.lower);
            all.text.push('\n');
            all.files.push(Code {
                at: *at as u32,
                path,
                names: all.text.len() as u32,
                symbols: kept.outline.symbols.len() as u32,
                requires: !kept.outline.requires.is_empty(),
            });
            all.text.push_str(&kept.names);
        }
        Ok(all)
    }

    fn part(&self, within: Range<usize>) -> Range<usize> {
        let before = |at: usize| self.files.partition_point(|file| (file.at as usize) < at);
        before(within.start)..before(within.end)
    }

    /// The files `within`, in order.
    pub fn files(&self, within: Range<usize>) -> impl Iterator<Item = Mapped<'_>> + '_ {
        self.files[self.part(within)]
            .iter()
            .map(|file| file.mapped())
    }

    /// The files `within` whose path, or the name of a symbol, holds `query` (in lower case), in order.
    pub fn find<'a>(
        &'a self,
        query: &'a str,
        within: Range<usize>,
    ) -> impl Iterator<Item = Mapped<'a>> + 'a {
        let finder = memmem::Finder::new(query);
        let Range { start, end } = self.part(within);
        let starts = |file: usize| match self.files.get(file) {
            Some(file) => file.path as usize,
            None => self.text.len(),
        };
        let (mut file, mut from, last) = (start, starts(start), starts(end));
        std::iter::from_fn(move || loop {
            let hit = from + finder.find(&self.text.as_bytes()[from..last])?;
            let next = |file: &Code| file.path as usize <= hit;
            file += self.files[file..end].partition_point(next).max(1) - 1;
            let found = &self.files[file];
            let names = found.names as usize;
            if hit < names && hit + query.len() >= names {
                // A query with a line end in it, over the end of the path: that is no name.
                from = names;
                continue;
            }
            from = starts(file + 1);
            return Some(Mapped {
                names: (hit >= names).then(|| &self.text[names..from]),
                ..found.mapped()
            });
        })
    }
}

impl Code {
    fn mapped<'a>(&self) -> Mapped<'a> {
        Mapped {
            at: self.at as usize,
            symbols: self.symbols as usize,
            requires: self.requires,
            names: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tail_tells_the_end_of_a_name() {
        let names = ["a/b.luau", "x.rs", "s", "", "caf\u{e9}.ts"];
        let all = Names::of(names.iter().copied());
        for (at, name) in names.iter().enumerate() {
            assert_eq!(all.get(at), *name);
            for end in [
                ".luau",
                "b.luau",
                "x.rs",
                "ax.rs",
                "s",
                "a/b.luau",
                "\u{e9}.ts",
            ] {
                let shift = 64 - 8 * end.len();
                let ends = all.tails[at] >> shift == tail_of(end) >> shift;
                assert_eq!(ends, name.ends_with(end), "{name} {end}");
            }
        }
    }
}
