//! Outlines of the languages Tessel's code map does not hold: Python, Rust, Go, C#, Java, C and
//! C++. Light line patterns, no parser: a declaration is named where it starts a line, and a
//! method where it sits one level inside a class (or a Rust `impl`), found by indentation.

use std::sync::OnceLock;

use regex::bytes::{Captures, Regex, RegexBuilder};

use crate::outline::{Outline, Symbol};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Python,
    Rust,
    Go,
    CSharp,
    Java,
    C,
}

impl Language {
    pub fn of(file: &str) -> Option<Language> {
        let extension = file.rsplit_once('.')?.1.to_ascii_lowercase();
        Some(match extension.as_str() {
            "py" | "pyi" | "pyw" => Language::Python,
            "rs" => Language::Rust,
            "go" => Language::Go,
            "cs" => Language::CSharp,
            "java" => Language::Java,
            "c" | "h" | "cc" | "cpp" | "cxx" | "c++" | "hh" | "hpp" | "hxx" | "ino" => Language::C,
            _ => return None,
        })
    }
}

/// One line pattern: the kind it names (None: it only opens a container), whether what it names
/// holds methods, and the text between the names of its groups (`Type.Method`).
struct Rule {
    regex: Regex,
    kind: Option<&'static str>,
    container: bool,
    join: &'static str,
}

struct Rules {
    comments: &'static [&'static str],
    /// The deepest indentation at which a declaration counts.
    decl_indent: usize,
    decls: Vec<Rule>,
    members: Vec<Rule>,
    member_join: &'static str,
    imports: Vec<Regex>,
    /// Go's `import ( ... )`: the line that opens it, and the pattern of each import inside.
    import_block: Option<(Regex, Regex)>,
}

/// Words that start a statement, never a declaration: a member pattern that reads one as a type
/// or a name is wrong.
const STATEMENTS: [&str; 24] = [
    "return",
    "new",
    "await",
    "throw",
    "else",
    "case",
    "goto",
    "yield",
    "if",
    "for",
    "while",
    "switch",
    "catch",
    "using",
    "lock",
    "foreach",
    "do",
    "delete",
    "sizeof",
    "typeof",
    "nameof",
    "co_return",
    "co_await",
    "assert",
];

fn pattern(source: &str) -> Regex {
    RegexBuilder::new(source)
        .unicode(false)
        .build()
        .expect("the outline patterns are constants that compile")
}

fn rule(source: &str, kind: &'static str) -> Rule {
    Rule {
        regex: pattern(source),
        kind: Some(kind),
        container: false,
        join: ".",
    }
}

fn container(source: &str, kind: Option<&'static str>) -> Rule {
    Rule {
        regex: pattern(source),
        kind,
        container: true,
        join: ".",
    }
}

const SLASH_COMMENTS: &[&str] = &["//", "/*", "*"];

fn python() -> Rules {
    Rules {
        comments: &["#"],
        decl_indent: 0,
        decls: vec![
            rule(r"^(?:async\s+)?def\s+([A-Za-z_]\w*)", "function"),
            container(r"^class\s+([A-Za-z_]\w*)", Some("class")),
            rule(r"^([A-Z][A-Z0-9_]*)\s*(?::[^=]*)?=", "const"),
        ],
        members: vec![rule(r"^(?:async\s+)?def\s+([A-Za-z_]\w*)", "method")],
        member_join: ".",
        imports: vec![
            pattern(r"^import\s+([\w.]+)"),
            pattern(r"^from\s+(\.*[\w.]*)\s+import\b"),
        ],
        import_block: None,
    }
}

fn rust() -> Rules {
    const VIS: &str = r"(?:pub(?:\([^)]*\))?\s+)?";
    let function =
        format!(r#"^{VIS}(?:(?:const|async|unsafe|extern(?:\s+"[^"]*")?)\s+)*fn\s+([A-Za-z_]\w*)"#);
    Rules {
        comments: SLASH_COMMENTS,
        decl_indent: 0,
        decls: vec![
            rule(&function, "function"),
            rule(
                &format!(r"^{VIS}(?:struct|enum|union)\s+([A-Za-z_]\w*)"),
                "type",
            ),
            container(
                &format!(r"^{VIS}(?:unsafe\s+)?trait\s+([A-Za-z_]\w*)"),
                Some("type"),
            ),
            container(
                r"^(?:unsafe\s+)?impl\b(?:\s*<[^{]*?>)?\s+(?:[^{]*?\s+for\s+)?&?(?:dyn\s+)?([A-Za-z_][\w:]*)",
                None,
            ),
            rule(&format!(r"^{VIS}type\s+([A-Za-z_]\w*)"), "type"),
            rule(
                &format!(r"^{VIS}(?:const|static)\s+(?:mut\s+)?([A-Za-z_]\w*)"),
                "const",
            ),
            rule(&format!(r"^{VIS}mod\s+([A-Za-z_]\w*)"), "module"),
            rule(r"^macro_rules!\s*([A-Za-z_]\w*)", "macro"),
        ],
        members: vec![rule(&function, "method")],
        member_join: "::",
        imports: vec![
            pattern(r"^(?:pub(?:\([^)]*\))?\s+)?use\s+([^;{\s]+?)(?:::\{|::\*|;|\s|$)"),
            pattern(r"^(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_]\w*)\s*;"),
        ],
        import_block: None,
    }
}

fn go() -> Rules {
    Rules {
        comments: SLASH_COMMENTS,
        decl_indent: 0,
        decls: vec![
            rule(
                r"^func\s+\(\s*(?:[A-Za-z_]\w*\s+)?\*?\s*([A-Za-z_]\w*)[^)]*\)\s*([A-Za-z_]\w*)",
                "method",
            ),
            rule(r"^func\s+([A-Za-z_]\w*)", "function"),
            rule(r"^type\s+([A-Za-z_]\w*)", "type"),
            rule(r"^(?:const|var)\s+([A-Za-z_]\w*)", "const"),
        ],
        members: Vec::new(),
        member_join: ".",
        imports: vec![pattern(r#"^import\s+(?:[\w.]+\s+)?"([^"]+)""#)],
        import_block: Some((
            pattern(r"^import\s*\(\s*$"),
            pattern(r#"^(?:[\w.]+\s+)?"([^"]+)""#),
        )),
    }
}

fn csharp() -> Rules {
    const MODS: &str = r"(?:(?:public|private|protected|internal|static|sealed|abstract|partial|readonly|unsafe|new|file|ref)\s+)*";
    Rules {
        comments: SLASH_COMMENTS,
        decl_indent: 8,
        decls: vec![
            container(
                &format!(
                    r"^(?:\[[^\]]*\]\s*)*{MODS}(?:class|struct|interface|record(?:\s+(?:class|struct))?)\s+([A-Za-z_]\w*)"
                ),
                Some("class"),
            ),
            rule(&format!(r"^{MODS}enum\s+([A-Za-z_]\w*)"), "type"),
            rule(
                &format!(r"^{MODS}delegate\s+[\w<>\[\],.? ]+?\s+([A-Za-z_]\w*)\s*[<(]"),
                "type",
            ),
            rule(r"^(?:file\s+)?namespace\s+([\w.]+)", "module"),
        ],
        members: vec![
            rule(
                r"^(?:\[[^\]]*\]\s*)*(?:(?:public|private|protected|internal|static|virtual|override|abstract|sealed|async|extern|unsafe|new|partial|readonly)\s+)*[A-Za-z_][\w<>\[\],.?]*\s+([A-Za-z_]\w*)\s*(?:<[^>]*>)?\s*\(",
                "method",
            ),
            rule(
                r"^(?:\[[^\]]*\]\s*)*(?:(?:public|private|protected|internal|static)\s+)+([A-Za-z_]\w*)\s*\(",
                "method",
            ),
        ],
        member_join: ".",
        imports: vec![pattern(
            r"^(?:global\s+)?using\s+(?:static\s+)?(?:[A-Za-z_]\w*\s*=\s*)?([\w.]+)\s*;",
        )],
        import_block: None,
    }
}

fn java() -> Rules {
    const MODS: &str =
        r"(?:(?:public|private|protected|static|final|abstract|sealed|non-sealed|strictfp)\s+)*";
    Rules {
        comments: SLASH_COMMENTS,
        decl_indent: 0,
        decls: vec![container(
            &format!(
                r"^(?:@\w+(?:\([^)]*\))?\s+)*{MODS}(?:class|interface|enum|record|@interface)\s+([A-Za-z_]\w*)"
            ),
            Some("class"),
        )],
        members: vec![
            rule(
                r"^(?:@\w+(?:\([^)]*\))?\s+)*(?:(?:public|private|protected|static|final|abstract|synchronized|native|default|strictfp)\s+)*(?:<[^>]+>\s+)?[A-Za-z_][\w<>\[\],.?]*\s+([A-Za-z_]\w*)\s*\(",
                "method",
            ),
            rule(
                r"^(?:@\w+(?:\([^)]*\))?\s+)*(?:public|private|protected)\s+([A-Za-z_]\w*)\s*\(",
                "method",
            ),
        ],
        member_join: ".",
        imports: vec![pattern(r"^import\s+(?:static\s+)?([\w.*]+)\s*;")],
        import_block: None,
    }
}

fn c() -> Rules {
    const PREFIX: &str = r"(?:template\s*<[^>]*>\s*)?(?:(?:static|inline|extern|virtual|explicit|constexpr|consteval|friend|const|unsigned|signed|struct|enum)\s+)*";
    Rules {
        comments: SLASH_COMMENTS,
        decl_indent: 0,
        decls: vec![
            rule(r"^#\s*define\s+([A-Za-z_]\w*)", "macro"),
            container(
                r"^(?:template\s*<[^>]*>\s*)?(?:typedef\s+)?(?:class|struct)\s+(?:[A-Z_]+\s+)?([A-Za-z_]\w*)\s*(?:final\s*)?(?:\{|:[^:]|$)",
                Some("class"),
            ),
            rule(
                r"^(?:typedef\s+)?(?:union|enum(?:\s+class|\s+struct)?)\s+([A-Za-z_]\w*)\s*(?:\{|:|$)",
                "type",
            ),
            rule(r"^typedef\s+[^(;]*\(\s*\*\s*([A-Za-z_]\w*)\s*\)", "type"),
            rule(r"^typedef\s+[^;]*?\b([A-Za-z_]\w*)\s*;", "type"),
            rule(r"^namespace\s+([A-Za-z_][\w:]*)", "module"),
            rule(
                &format!(
                    r"^{PREFIX}(?:[A-Za-z_][\w:<>,]*[\s*&]+)*?([A-Za-z_~]\w*(?:::~?[A-Za-z_]\w*)*)\s*\([^;]*$"
                ),
                "function",
            ),
        ],
        members: vec![rule(
            &format!(r"^{PREFIX}(?:[A-Za-z_][\w:<>,]*[\s*&]+)*?(~?[A-Za-z_]\w*)\s*\("),
            "method",
        )],
        member_join: "::",
        imports: vec![pattern(r#"^#\s*include\s*[<"]([^>"]+)[>"]"#)],
        import_block: None,
    }
}

fn rules(language: Language) -> &'static Rules {
    static ALL: OnceLock<[Rules; 6]> = OnceLock::new();
    let all = ALL.get_or_init(|| [python(), rust(), go(), csharp(), java(), c()]);
    &all[language as usize]
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The names a match gives, joined: one group, or `Type` and `Method` for a Go method.
fn name_of(found: &Captures, join: &str) -> String {
    found
        .iter()
        .skip(1)
        .flatten()
        .map(|group| text(group.as_bytes()))
        .collect::<Vec<_>>()
        .join(join)
}

/// The indentation of a line, a tab as four spaces, and the line after it.
fn indentation(line: &[u8]) -> (usize, &[u8]) {
    let mut width = 0;
    for (index, byte) in line.iter().enumerate() {
        match byte {
            b' ' => width += 1,
            b'\t' => width += 4,
            _ => return (width, &line[index..]),
        }
    }
    (width, &[])
}

fn first_word(line: &[u8]) -> &[u8] {
    let end = line
        .iter()
        .position(|byte| !(byte.is_ascii_alphanumeric() || *byte == b'_'))
        .unwrap_or(line.len());
    &line[..end]
}

fn is_statement(word: &[u8]) -> bool {
    STATEMENTS
        .iter()
        .any(|statement| statement.as_bytes() == word)
}

/// A class being read: its name, its indentation, and the indentation of its members once a
/// first one is seen.
struct Open {
    name: String,
    indent: usize,
    members: Option<usize>,
}

pub fn outline(language: Language, source: &[u8]) -> Outline {
    let source = source.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(source);
    let rules = rules(language);
    let mut symbols = Vec::new();
    let mut requires = Vec::new();
    let mut open: Option<Open> = None;
    let mut in_import_block = false;
    for (index, raw) in source.split(|byte| *byte == b'\n').enumerate() {
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        let (indent, line) = indentation(raw);
        if line.is_empty()
            || rules
                .comments
                .iter()
                .any(|comment| line.starts_with(comment.as_bytes()))
        {
            continue;
        }
        if in_import_block {
            if line.starts_with(b")") {
                in_import_block = false;
            } else if let Some((_, item)) = &rules.import_block {
                requires.extend(item.captures(line).map(|found| text(&found[1])));
            }
            continue;
        }
        let access = line.ends_with(b":")
            && [b"public".as_slice(), b"private", b"protected"].contains(&first_word(line));
        if access {
            continue;
        }
        // A line as shallow as the class closes it; an opening brace on its own line does not.
        if open
            .as_ref()
            .is_some_and(|class| indent <= class.indent && !line.starts_with(b"{"))
        {
            open = None;
        }
        let mut named = None;
        if let Some(class) = open.as_mut() {
            if indent > class.indent {
                let members = *class.members.get_or_insert(indent);
                if indent == members && !is_statement(first_word(line)) {
                    named = rules.members.iter().find_map(|rule| {
                        let found = rule.regex.captures(line)?;
                        let name = name_of(&found, rule.join);
                        (!is_statement(name.as_bytes())).then(|| {
                            (
                                format!("{}{}{name}", class.name, rules.member_join),
                                rule.kind,
                            )
                        })
                    });
                }
            }
        }
        if named.is_none() && indent <= rules.decl_indent && !is_statement(first_word(line)) {
            for rule in &rules.decls {
                let Some(found) = rule.regex.captures(line) else {
                    continue;
                };
                let name = name_of(&found, rule.join);
                if rule.container {
                    let short = name.rsplit("::").next().unwrap_or(&name).to_string();
                    open = Some(Open {
                        name: short,
                        indent,
                        members: None,
                    });
                }
                named = Some((name, rule.kind));
                break;
            }
        }
        if let Some((name, Some(kind))) = named {
            symbols.push(Symbol {
                name,
                kind,
                line: index + 1,
            });
        }
        if let Some((opens, _)) = &rules.import_block {
            if opens.is_match(line) {
                in_import_block = true;
                continue;
            }
        }
        if indent <= rules.decl_indent.max(4) {
            requires.extend(
                rules
                    .imports
                    .iter()
                    .find_map(|import| import.captures(line))
                    .map(|found| text(&found[1])),
            );
        }
    }
    let mut seen = std::collections::HashSet::new();
    requires.retain(|module| seen.insert(module.clone()));
    Outline { symbols, requires }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(file: &str, source: &str) -> (Vec<String>, Vec<String>) {
        let found = outline(
            Language::of(file).expect("a known language"),
            source.as_bytes(),
        );
        (
            found
                .symbols
                .iter()
                .map(|symbol| format!("{} {} {}", symbol.line, symbol.kind, symbol.name))
                .collect(),
            found.requires,
        )
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn python_names_functions_classes_methods_constants_and_imports() {
        let source = "\u{feff}import os\nfrom .core import walk\nLIMIT = 3\n\n@dataclass\nclass Index:\n    \"\"\"Doc.\"\"\"\n    def __init__(self):\n        def inner():\n            pass\n    async def search(self, q):\n        return q\n\ndef main():\n    pass\n";
        assert_eq!(
            named("tool/index.py", source),
            (
                strings(&[
                    "3 const LIMIT",
                    "6 class Index",
                    "8 method Index.__init__",
                    "11 method Index.search",
                    "14 function main",
                ]),
                strings(&["os", ".core"])
            )
        );
    }

    #[test]
    fn rust_names_items_impl_methods_and_uses() {
        let source = "use std::path::Path;\nuse crate::walk::{walk, Rules};\nmod langs;\n\npub(crate) const LIMIT: usize = 3;\npub struct Index {\n    files: Vec<String>,\n}\n\nimpl<T: Into<String>> From<T> for Index {\n    fn from(value: T) -> Self {\n        todo!()\n    }\n}\n\nimpl Index {\n    pub async fn search(&self) {}\n}\n\npub trait Source {\n    fn read(&self);\n}\n\nmacro_rules! ok { () => {} }\npub fn main() {}\n";
        assert_eq!(
            named("src/lib.rs", source),
            (
                strings(&[
                    "3 module langs",
                    "5 const LIMIT",
                    "6 type Index",
                    "11 method Index::from",
                    "17 method Index::search",
                    "20 type Source",
                    "21 method Source::read",
                    "24 macro ok",
                    "25 function main",
                ]),
                strings(&["std::path::Path", "crate::walk", "langs"])
            )
        );
    }

    #[test]
    fn go_names_functions_methods_types_and_import_blocks() {
        let source = "package main\n\nimport (\n\t\"fmt\"\n\tre \"regexp\"\n)\nimport \"os\"\n\ntype Index struct {\n\tfiles []string\n}\n\nfunc (i *Index) Search(q string) error {\n\treturn nil\n}\n\nfunc main() {\n}\n";
        assert_eq!(
            named("main.go", source),
            (
                strings(&["9 type Index", "13 method Index.Search", "17 function main"]),
                strings(&["fmt", "regexp", "os"])
            )
        );
    }

    #[test]
    fn csharp_names_classes_methods_and_usings() {
        let source = "using System;\nusing IO = System.IO;\n\nnamespace Game.Shop\n{\n    public sealed class Store : IStore\n    {\n        private readonly int count;\n\n        public Store(int count)\n        {\n            this.count = count;\n            return;\n        }\n\n        public async Task<bool> Buy<T>(string id)\n        {\n            if (id == null) return false;\n            Console.WriteLine(id);\n        }\n    }\n\n    public enum Kind { A, B }\n}\n";
        assert_eq!(
            named("Shop/Store.cs", source),
            (
                strings(&[
                    "4 module Game.Shop",
                    "6 class Store",
                    "10 method Store.Store",
                    "16 method Store.Buy",
                    "23 type Kind",
                ]),
                strings(&["System", "System.IO"])
            )
        );
    }

    #[test]
    fn java_names_classes_methods_and_imports() {
        let source = "package game;\n\nimport java.util.List;\nimport static java.lang.Math.*;\n\n@Service\npublic final class Store {\n    private final int count = 0;\n\n    public Store() {}\n\n    @Override\n    public <T> List<T> items(String id) throws Exception {\n        return List.of();\n    }\n}\n";
        assert_eq!(
            named("Store.java", source),
            (
                strings(&[
                    "7 class Store",
                    "10 method Store.Store",
                    "13 method Store.items"
                ]),
                strings(&["java.util.List", "java.lang.Math.*"])
            )
        );
    }

    #[test]
    fn c_names_functions_types_macros_classes_and_includes() {
        let source = "#include <stdio.h>\n#include \"index.h\"\n#define LIMIT 3\n\ntypedef struct Node {\n    int value;\n} Node;\n\ntypedef void (*callback)(int);\n\nstatic const char *name_of(int id)\n{\n    return \"x\";\n}\n\nint main(int argc, char **argv) {\n    printf(\"x\");\n}\n\nclass Store : public Base {\npublic:\n    Store();\n    virtual ~Store();\n    bool buy(const std::string &id) const;\n};\n\nvoid Store::reset() {\n}\nint x = compute(3);\n";
        assert_eq!(
            named("src/main.cpp", source),
            (
                strings(&[
                    "3 macro LIMIT",
                    "5 class Node",
                    "9 type callback",
                    "11 function name_of",
                    "16 function main",
                    "20 class Store",
                    "22 method Store::Store",
                    "23 method Store::~Store",
                    "24 method Store::buy",
                    "27 function Store::reset",
                ]),
                strings(&["stdio.h", "index.h"])
            )
        );
    }

    #[test]
    fn an_unknown_extension_has_no_language() {
        assert_eq!(Language::of("README.md"), None);
        assert_eq!(Language::of("Makefile"), None);
        assert_eq!(Language::of("x.HPP"), Some(Language::C));
    }
}
