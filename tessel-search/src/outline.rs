//! The code map's outlines. Luau and TypeScript are a port of `luauOutline` and `tsOutline` in
//! Tessel's `runtime/repo/code-map.ts`, which stays the reference: each change there is made
//! here too, and `runtime/native/tessel-native.parity.ts` holds the two to the same answer over
//! every file of the checkout. The other languages are in `langs.rs`.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::OnceLock;

use memchr::memmem;
use rayon::prelude::*;
use regex::bytes::{Regex, RegexBuilder};

use crate::langs::Language;

pub struct Symbol {
    pub name: String,
    pub kind: &'static str,
    pub line: usize,
}

#[derive(Default)]
pub struct Outline {
    pub symbols: Vec<Symbol>,
    pub requires: Vec<String>,
}

/// Words of a require path that never name the module itself.
const NOT_A_MODULE: [&[u8]; 6] = [
    b"WaitForChild",
    b"FindFirstChild",
    b"script",
    b"Parent",
    b"game",
    b"GetService",
];

struct Patterns {
    comment: Regex,
    luau_type: Regex,
    luau_local_function: Regex,
    luau_function: Regex,
    luau_assigned_function: Regex,
    ts_function: Regex,
    ts_arrow: Regex,
    ts_class: Regex,
    ts_type: Regex,
    ts_exported_const: Regex,
    ts_imports: [Regex; 3],
}

/// ASCII classes (`\w`, `\s`, `\b`), as JavaScript's patterns without the `u` flag have them.
fn pattern(source: &str) -> Regex {
    RegexBuilder::new(source)
        .unicode(false)
        .build()
        .expect("the outline patterns are constants that compile")
}

fn patterns() -> &'static Patterns {
    static PATTERNS: OnceLock<Patterns> = OnceLock::new();
    PATTERNS.get_or_init(|| Patterns {
        comment: pattern(r"^\s*--"),
        luau_type: pattern(r"^(?:export\s+)?type\s+([A-Za-z_]\w*)"),
        luau_local_function: pattern(r"^local\s+function\s+([A-Za-z_]\w*)\s*[(<]"),
        luau_function: pattern(r"^function\s+([A-Za-z_][\w.]*(?::[A-Za-z_]\w*)?)\s*[(<]"),
        luau_assigned_function: pattern(r"^(?:local\s+)?([A-Za-z_][\w.]*)\s*=\s*function\s*[(<]"),
        ts_function: pattern(
            r"^(?:export\s+)?(?:default\s+)?(?:async\s+)?function\s*\*?\s*([A-Za-z_$][\w$]*)",
        ),
        ts_arrow: pattern(
            r"^(?:export\s+)?(?:const|let)\s+([A-Za-z_$][\w$]*)\s*(?::[^=]*)?=\s*(?:async\s+)?(?:\([^)]*\)|[A-Za-z_$][\w$]*)\s*(?::[^=]*?)?=>",
        ),
        ts_class: pattern(
            r"^(?:export\s+)?(?:default\s+)?(?:abstract\s+)?class\s+([A-Za-z_$][\w$]*)",
        ),
        ts_type: pattern(r"^(?:export\s+)?(?:declare\s+)?(?:type|interface)\s+([A-Za-z_$][\w$]*)"),
        ts_exported_const: pattern(r"^export\s+(?:const|let)\s+([A-Za-z_$][\w$]*)"),
        ts_imports: [
            pattern(r#"\bfrom\s+["']([^"']+)["']"#),
            pattern(r#"^import\s+["']([^"']+)["']"#),
            pattern(r#"\brequire\(\s*["']([^"']+)["']\s*\)"#),
        ],
    })
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The lines as `text.split(/\r?\n/)` gives them.
fn lines_of(text: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    let mut start = 0;
    for end in memchr::memchr_iter(b'\n', text) {
        let cut = if end > start && text[end - 1] == b'\r' {
            end - 1
        } else {
            end
        };
        lines.push(&text[start..cut]);
        start = end + 1;
    }
    lines.push(&text[start..]);
    lines
}

/// Whether a line starts with a letter or `_`, as every top-level declaration does.
fn starts_like_a_declaration(line: &[u8]) -> bool {
    matches!(line.first(), Some(first) if first.is_ascii_alphabetic() || *first == b'_')
}

fn unique(values: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .into_iter()
        .filter(|value| seen.insert(value.clone()))
        .collect()
}

/// The text inside each `require(...)` of a line, with nested calls kept whole.
fn require_arguments(line: &[u8]) -> Vec<&[u8]> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(offset) = memmem::find(&line[from..], b"require(") {
        let at = from + offset;
        let mut depth = 0i32;
        for index in at + "require".len()..line.len() {
            if line[index] == b'(' {
                depth += 1;
            } else if line[index] == b')' {
                depth -= 1;
                if depth == 0 {
                    found.push(&line[at + "require(".len()..index]);
                    break;
                }
            }
        }
        from = at + 1;
    }
    found
}

/// The module a Luau require names: the last word of its path.
fn required_module(argument: &[u8]) -> Option<String> {
    let path = memmem::find(argument, b"::").map_or(argument, |at| &argument[..at]);
    path.split(|byte| !(byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'-'))
        .rfind(|word| !word.is_empty() && !NOT_A_MODULE.iter().any(|skip| **skip == **word))
        .map(text)
}

fn luau_outline(source: &[u8]) -> Outline {
    let p = patterns();
    let mut symbols = Vec::new();
    let mut requires = Vec::new();
    for (index, line) in lines_of(source).into_iter().enumerate() {
        if p.comment.is_match(line) {
            continue;
        }
        if starts_like_a_declaration(line) {
            if let Some(found) = p.luau_type.captures(line) {
                symbols.push(Symbol {
                    name: text(&found[1]),
                    kind: "type",
                    line: index + 1,
                });
            } else if let Some(found) = p
                .luau_local_function
                .captures(line)
                .or_else(|| p.luau_function.captures(line))
                .or_else(|| p.luau_assigned_function.captures(line))
            {
                let name = text(&found[1]);
                let kind = if name.contains(':') {
                    "method"
                } else {
                    "function"
                };
                symbols.push(Symbol {
                    name,
                    kind,
                    line: index + 1,
                });
            }
        }
        requires.extend(
            require_arguments(line)
                .into_iter()
                .filter_map(required_module),
        );
    }
    Outline {
        symbols,
        requires: unique(requires),
    }
}

fn ts_outline(source: &[u8]) -> Outline {
    let p = patterns();
    let mut symbols = Vec::new();
    let mut requires = Vec::new();
    for (index, line) in lines_of(source).into_iter().enumerate() {
        if starts_like_a_declaration(line) {
            // In the order a line is named: a function before a class, a type, a constant.
            let named = p
                .ts_function
                .captures(line)
                .or_else(|| p.ts_arrow.captures(line))
                .map(|found| (text(&found[1]), "function"))
                .or_else(|| {
                    p.ts_class
                        .captures(line)
                        .map(|found| (text(&found[1]), "class"))
                })
                .or_else(|| {
                    p.ts_type
                        .captures(line)
                        .map(|found| (text(&found[1]), "type"))
                })
                .or_else(|| {
                    p.ts_exported_const
                        .captures(line)
                        .map(|found| (text(&found[1]), "const"))
                });
            if let Some((name, kind)) = named {
                symbols.push(Symbol {
                    name,
                    kind,
                    line: index + 1,
                });
            }
        }
        // Each import pattern needs one of these words on the line.
        if memmem::find(line, b"from").is_none()
            && memmem::find(line, b"require(").is_none()
            && !line.starts_with(b"import")
        {
            continue;
        }
        for import in &p.ts_imports {
            if let Some(found) = import.captures(line) {
                requires.push(text(&found[1]));
            }
        }
    }
    Outline {
        symbols,
        requires: unique(requires),
    }
}

/// Whether `outline_for` reads this file's language.
pub fn has_outline(file: &str) -> bool {
    is_luau(file) || is_script(file) || Language::of(file).is_some()
}

fn is_luau(file: &str) -> bool {
    let lower = file.to_ascii_lowercase();
    lower.ends_with(".lua") || lower.ends_with(".luau")
}

fn is_script(file: &str) -> bool {
    let lower = file.to_ascii_lowercase();
    [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"]
        .iter()
        .any(|extension| lower.ends_with(extension))
}

/// A file's outline by its extension; TypeScript's for a file of no language this knows, as
/// Tessel's code map asks only for Luau and TypeScript files.
pub fn outline_for(file: &str, source: &[u8]) -> Outline {
    if is_luau(file) {
        luau_outline(source)
    } else if let Some(language) = Language::of(file) {
        crate::langs::outline(language, source)
    } else {
        ts_outline(source)
    }
}

/// Each file's outline, in parallel, in the order given; `None` for a file that is gone.
pub fn outline_files(root: &Path, files: &[String]) -> Result<Vec<Option<Outline>>, String> {
    files
        .par_iter()
        .map(|file| match std::fs::read(root.join(file)) {
            Ok(source) => Ok(Some(outline_for(file, &source))),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("Could not read {file} for the code map: {error}")),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(outline: &Outline) -> Vec<(String, &'static str, usize)> {
        outline
            .symbols
            .iter()
            .map(|s| (s.name.clone(), s.kind, s.line))
            .collect()
    }

    #[test]
    fn luau_outline_names_top_level_declarations_and_requires() {
        let source = b"--!strict\r\nlocal Loader = require(script.Parent.Loader)\r\nexport type Data = {}\r\nlocal function helper()\r\nend\r\nfunction Service:Start()\r\n  local function inner() end\r\nend\r\n-- function commented()\r\nService.run = function(x)\r\nend\r\nlocal Remote = require(game:GetService(\"ReplicatedStorage\"):WaitForChild(\"Net\")) :: any\r\n";
        let outline = outline_for("Server/Service.luau", source);
        assert_eq!(
            named(&outline),
            vec![
                ("Data".into(), "type", 3),
                ("helper".into(), "function", 4),
                ("Service:Start".into(), "method", 6),
                ("Service.run".into(), "function", 10),
            ]
        );
        assert_eq!(
            outline.requires,
            vec!["Loader".to_string(), "Net".to_string()]
        );
    }

    #[test]
    fn ts_outline_names_functions_classes_types_and_imports() {
        let source = b"import { a } from \"./a\";\nimport \"./side\";\nexport default async function* stream() {}\nexport const add = (x: number): number => x + 1;\nexport abstract class Base {}\nexport interface Shape {}\nexport const LIMIT = 3;\nconst b = require(\"./b\");\n";
        let outline = outline_for("src/index.ts", source);
        assert_eq!(
            named(&outline),
            vec![
                ("stream".into(), "function", 3),
                ("add".into(), "function", 4),
                ("Base".into(), "class", 5),
                ("Shape".into(), "type", 6),
                ("LIMIT".into(), "const", 7),
            ]
        );
        assert_eq!(
            outline.requires,
            vec!["./a".to_string(), "./side".to_string(), "./b".to_string()]
        );
    }
}
