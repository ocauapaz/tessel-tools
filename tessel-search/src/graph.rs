//! Which file imports which, read from the outlines: the links of the `links` tool and of the
//! brain page. An import names a module, not a file, so each language's names are looked up among
//! the files of the root; a name that fits none of them (a library) makes no link.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use rayon::prelude::*;

use crate::index::{Entry, Snapshot};

/// The links between the files of a snapshot.
pub struct Graph {
    pub files: Snapshot,
    /// `(from, to)`, as places in `files`: `from` imports `to`. Sorted, each pair once.
    pub links: Vec<(u32, u32)>,
    /// The same as `(to, from)`, sorted.
    back: Vec<(u32, u32)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Luau,
    Script,
    Python,
    Rust,
    C,
    Java,
}

impl Family {
    /// The family of a path in lower case. Go and C# import packages, which are no file.
    fn of(lower: &str) -> Option<Family> {
        Some(match lower.rsplit_once('.')?.1 {
            "luau" | "lua" => Family::Luau,
            "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => Family::Script,
            "py" | "pyi" | "pyw" => Family::Python,
            "rs" => Family::Rust,
            "c" | "h" | "cc" | "cpp" | "cxx" | "c++" | "hh" | "hpp" | "hxx" | "ino" => Family::C,
            "java" => Family::Java,
            _ => return None,
        })
    }
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

/// The path without its extension, and without the name of a file that stands for its folder
/// (`init.luau`, `index.ts`, `mod.rs`, `__init__.py`).
fn module_of(lower: &str) -> &str {
    let name_at = lower.rfind('/').map_or(0, |at| at + 1);
    let cut = |at: usize| &lower[..at];
    let stem = lower[name_at..]
        .rfind('.')
        .map_or(lower, |dot| cut(name_at + dot));
    // Rojo's `init.server.luau` and `Name.client.luau`, and TypeScript's `name.d.ts`.
    let stem = [".server", ".client", ".d"]
        .iter()
        .find_map(|end| stem.strip_suffix(end))
        .unwrap_or(stem);
    match stem.rsplit_once('/') {
        Some((folder, "init" | "index" | "mod" | "__init__")) => folder,
        _ => stem,
    }
}

fn last_word(module: &str) -> &str {
    module.rsplit('/').next().unwrap_or(module)
}

/// How many folders two paths share from the root.
fn shared_folders(a: &str, b: &str) -> usize {
    parent(a)
        .split('/')
        .zip(parent(b).split('/'))
        .take_while(|(a, b)| a == b && !a.is_empty())
        .count()
}

/// `folder/name` with its `.` and `..` parts taken away; None when it leaves the root.
fn join(folder: &str, name: &str) -> Option<String> {
    let mut parts: Vec<&str> = folder.split('/').filter(|part| !part.is_empty()).collect();
    for part in name.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

struct Module<'a> {
    at: u32,
    lower: &'a str,
    module: &'a str,
    family: Family,
}

/// The modules by the last word of their name.
struct Names<'a>(HashMap<&'a str, Vec<Module<'a>>>);

impl Names<'_> {
    /// The module nearest to `from` whose name ends with `wanted` (`a/b`). One in another part
    /// of the root counts only when nothing else has that name.
    fn nearest(&self, from: &str, family: Family, wanted: &str) -> Option<u32> {
        let mut best: Option<(usize, u32)> = None;
        let mut count = 0;
        for found in self.0.get(last_word(wanted))? {
            let ends = found
                .module
                .strip_suffix(wanted)
                .is_some_and(|before| before.is_empty() || before.ends_with('/'));
            if found.family != family || !ends || found.lower == from {
                continue;
            }
            count += 1;
            let near = shared_folders(from, found.lower);
            if best.is_none_or(|(nearest, _)| near > nearest) {
                best = Some((near, found.at));
            }
        }
        best.filter(|(near, _)| *near > 0 || count == 1)
            .map(|(_, at)| at)
    }

    /// The module with exactly this name.
    fn exact(&self, family: Family, module: &str) -> Option<u32> {
        self.0
            .get(last_word(module))?
            .iter()
            .find(|found| found.family == family && found.module == module)
            .map(|found| found.at)
    }

    fn resolve(&self, from: &str, family: Family, name: &str) -> Option<u32> {
        let name = name.to_lowercase().replace('\\', "/");
        match family {
            Family::Luau => self.nearest(from, family, &name),
            Family::Script => {
                let bare = [".js", ".mjs", ".cjs", ".jsx", ".ts", ".tsx", ".mts", ".cts"]
                    .iter()
                    .find_map(|end| name.strip_suffix(end))
                    .unwrap_or(&name);
                if bare.starts_with('.') {
                    let module = join(parent(from), bare)?;
                    let folder = module.strip_suffix("/index").unwrap_or(&module);
                    return self.exact(family, folder);
                }
                // An alias such as `@/stores/chat`; a name of one part is a library.
                let (_, rest) = bare.split_once('/')?;
                (rest.contains('/') || bare.starts_with("@/") || bare.starts_with("~/"))
                    .then(|| self.nearest(from, family, rest))
                    .flatten()
            }
            Family::Python => {
                let dots = name.len() - name.trim_start_matches('.').len();
                let module = name[dots..].replace('.', "/");
                if dots == 0 {
                    return self.nearest(from, family, &module);
                }
                let up = "../".repeat(dots - 1);
                self.exact(family, &join(parent(from), &format!("{up}{module}"))?)
            }
            Family::Rust => {
                // The longest part of the path that names a module: what follows is an item in it.
                let parts: Vec<&str> = name
                    .split("::")
                    .map(|part| part.trim())
                    .take_while(|part| !part.is_empty() && !part.starts_with(['{', '*']))
                    .filter(|part| !matches!(*part, "crate" | "super" | "self"))
                    .collect();
                let inner = ["crate::", "super::", "self::"]
                    .iter()
                    .any(|start| name.starts_with(start));
                (1..=parts.len())
                    .rev()
                    .filter(|count| inner || *count > 1 || parts.len() == 1)
                    .find_map(|count| self.nearest(from, family, &parts[..count].join("/")))
            }
            Family::C => {
                let module = module_of(&name);
                join(parent(from), module)
                    .and_then(|near| self.header(&near))
                    .or_else(|| self.nearest(from, family, module))
            }
            Family::Java => self.nearest(from, family, &name.replace('.', "/")),
        }
    }

    /// A C header with exactly this name, rather than the source file beside it.
    fn header(&self, module: &str) -> Option<u32> {
        self.0
            .get(last_word(module))?
            .iter()
            .find(|found| {
                found.family == Family::C
                    && found.module == module
                    && found
                        .lower
                        .rsplit_once('.')
                        .is_some_and(|(_, end)| end.starts_with('h'))
            })
            .map(|found| found.at)
    }
}

impl Graph {
    /// The links of a snapshot; the files whose outline is not kept yet are read.
    pub fn of(root: &Path, files: &Snapshot) -> Result<Graph, String> {
        let mut names: HashMap<&str, Vec<Module>> = HashMap::new();
        for (at, entry) in files.iter().enumerate() {
            let Some(family) = Family::of(&entry.lower) else {
                continue;
            };
            let module = module_of(&entry.lower);
            names.entry(last_word(module)).or_default().push(Module {
                at: at as u32,
                lower: &entry.lower,
                module,
                family,
            });
        }
        let names = Names(names);
        let links: Vec<Vec<(u32, u32)>> = files
            .par_iter()
            .enumerate()
            .with_min_len(64)
            .map(|(at, entry)| {
                let Some(family) = Family::of(&entry.lower) else {
                    return Ok(Vec::new());
                };
                let mut found: Vec<(u32, u32)> = entry
                    .outline(root)?
                    .outline
                    .requires
                    .iter()
                    .filter_map(|name| names.resolve(&entry.lower, family, name))
                    .filter(|to| *to != at as u32)
                    .map(|to| (at as u32, to))
                    .collect();
                found.sort_unstable();
                found.dedup();
                Ok(found)
            })
            .collect::<Result<_, String>>()?;
        let links: Vec<(u32, u32)> = links.into_iter().flatten().collect();
        let mut back: Vec<(u32, u32)> = links.iter().map(|(from, to)| (*to, *from)).collect();
        back.sort_unstable();
        Ok(Graph {
            files: files.clone(),
            links,
            back,
        })
    }

    /// The links of a later snapshot, where they are the same: it has the same files, and those that
    /// changed import what they did. After most edits that is so.
    pub fn still(&self, root: &Path, files: &Snapshot) -> Option<Graph> {
        let same = |(before, now): (&Arc<Entry>, &Arc<Entry>)| {
            let requires = |entry: &Arc<Entry>| {
                let kept = entry.outline(root).ok()?;
                Some(kept.outline.requires.clone())
            };
            Arc::ptr_eq(before, now)
                || before.path == now.path
                    && before.has_outline()
                    && requires(before) == requires(now)
        };
        // In parallel: a change of branch leaves thousands of files to read again.
        let all = files.len() == self.files.len()
            && self.files.par_iter().zip(files.par_iter()).all(same);
        all.then(|| Graph {
            files: files.clone(),
            links: self.links.clone(),
            back: self.back.clone(),
        })
    }

    /// The files that the file at `at` imports.
    pub fn imports(&self, at: u32) -> impl Iterator<Item = &str> {
        self.linked(&self.links, at)
    }

    /// The files that import the file at `at`.
    pub fn importers(&self, at: u32) -> impl Iterator<Item = &str> {
        self.linked(&self.back, at)
    }

    /// The files that `links` has beside the file at `at`.
    fn linked<'a>(&'a self, links: &'a [(u32, u32)], at: u32) -> impl Iterator<Item = &'a str> {
        let from = links.partition_point(|link| link.0 < at);
        let linked = links[from..].iter().take_while(move |link| link.0 == at);
        linked.map(|link| self.path(link.1))
    }

    fn path(&self, at: u32) -> &str {
        &self.files[at as usize].path
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::Index;
    use crate::walk::Rules;
    use std::fs;

    #[test]
    fn imports_lead_to_the_files_they_name() {
        let root = std::env::temp_dir().join(format!("tessel-search-graph-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (file, text) in [
            ("web/app.ts", "import { a } from \"./lib/a.js\";\nimport x from \"react\";\nimport s from \"@/lib/b\";\n"),
            ("web/lib/a.ts", "import \"..\";\nexport const a = 1;\n"),
            ("web/lib/b.ts", "import { a } from \"./a\";\n"),
            ("web/index.ts", "export const i = 1;\n"),
            ("game/Server/init.server.luau", "local Net = require(script.Parent.Net)\n"),
            ("game/Net.luau", "return {}\n"),
            ("other/Net.luau", "return {}\n"),
            ("tool/src/main.rs", "use crate::walk::Rules;\nuse std::path::Path;\n"),
            ("tool/src/walk.rs", "pub enum Rules {}\n"),
            ("py/pkg/run.py", "from .util import go\nimport os\n"),
            ("py/pkg/util.py", "def go(): pass\n"),
        ] {
            let place = root.join(file);
            fs::create_dir_all(place.parent().expect("folder")).expect("folder");
            fs::write(place, text).expect("file");
        }
        let index = Index::open(&root, Rules::Any);
        let files = index.snapshot().expect("files");
        let graph = Graph::of(&root, &files).expect("graph");
        let at = |path: &str| {
            files
                .iter()
                .position(|entry| entry.path == path)
                .expect("a file of the fixture") as u32
        };
        let imports = |path: &str| graph.imports(at(path)).collect::<Vec<_>>();
        assert_eq!(imports("web/app.ts"), ["web/lib/a.ts", "web/lib/b.ts"]);
        assert_eq!(imports("web/lib/a.ts"), ["web/index.ts"]);
        assert_eq!(imports("game/Server/init.server.luau"), ["game/Net.luau"]);
        assert_eq!(imports("tool/src/main.rs"), ["tool/src/walk.rs"]);
        assert_eq!(imports("py/pkg/run.py"), ["py/pkg/util.py"]);
        let importers: Vec<_> = graph.importers(at("web/lib/a.ts")).collect();
        assert_eq!(importers, ["web/app.ts", "web/lib/b.ts"]);

        // The links of the last snapshot are taken for the next one only where they are the same.
        let mut last = graph;
        for (file, text, same) in [
            (
                "web/lib/a.ts",
                "import \"..\";\nexport const b = 2;\n",
                true,
            ),
            ("web/lib/b.ts", "import { a } from \"../index\";\n", false),
            ("game/Net.luau", "return { 1 }\n", true),
            ("py/pkg/other.py", "from .util import go\n", false),
        ] {
            fs::write(root.join(file), text).expect("file");
            let files = index.snapshot().expect("files");
            assert_eq!(last.still(&root, &files).is_some(), same, "{file}");
            let kept = index.graph(&files).expect("graph");
            last = Graph::of(&root, &files).expect("graph");
            assert_eq!(
                (&kept.links, &kept.back),
                (&last.links, &last.back),
                "{file}"
            );
        }
        drop(index);
        let _ = fs::remove_dir_all(&root);
    }
}
