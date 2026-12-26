//! The search finds the same lines as ripgrep (any folder) and `git grep -P` (a git checkout)
//! on a fixture with ignore files, hidden files, encodings and line ends. A tool that is not
//! installed skips its half, with a line on stderr.
//!
//! `TESSEL_SEARCH_PARITY_ROOT=<folder>` runs the same comparison on a real folder too.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tessel_search::search::{search_files, Mode};
use tessel_search::walk::{walk, Depth, Rules};

const PATTERNS: [&str; 9] = [
    r"fn \w+",
    "^import",
    "TODO|FIXME",
    "(?i)hello",
    r"\bword\b",
    "end$",
    r"\d{3,}",
    "caf\u{e9}",
    "zqxjv",
];

/// Each matching line as `path:line`.
type Hits = BTreeSet<String>;

fn ours(root: &Path, rules: Rules, pattern: &str) -> Hits {
    let files = walk(root, None, rules, Depth::Deep).expect("walk").paths;
    let blocks = search_files(root, &files, None, pattern, Mode::Lines, 0).expect("search");
    let mut hits = Hits::new();
    for block in blocks {
        for line in block.text.lines().skip(1) {
            let number = line.split(':').next().expect("a line number");
            hits.insert(format!("{}:{number}", block.path));
        }
    }
    hits
}

/// `path:line:text` lines of a tool, as `path:line`.
fn theirs(output: &[u8]) -> Hits {
    String::from_utf8_lossy(output)
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, ':');
            let path = parts.next()?.replace('\\', "/");
            let number = parts.next()?;
            number
                .parse::<u64>()
                .ok()
                .map(|_| format!("{}:{number}", path.trim_start_matches("./")))
        })
        .collect()
}

fn ripgrep(root: &Path, pattern: &str) -> Option<Hits> {
    let output = Command::new("rg")
        .current_dir(root)
        .args([
            "--pcre2",
            "--hidden",
            "--no-require-git",
            "--no-config",
            "--glob",
            "!.git",
            "--line-number",
            "--with-filename",
            "--no-heading",
            "--color",
            "never",
            "--",
            pattern,
            ".",
        ])
        .output()
        .ok()?;
    // 1 is "no match"; anything else is a failure of the tool, not of this search.
    assert!(
        output.status.code() == Some(0) || output.status.code() == Some(1),
        "rg failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(theirs(&output.stdout))
}

fn git_grep(root: &Path, pattern: &str) -> Option<Hits> {
    let output = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "core.quotePath=false",
            // A user's submodule.recurse=true refuses --untracked.
            "-c",
            "submodule.recurse=false",
            "grep",
            "--untracked",
            "-I",
            "-n",
            "-P",
            "-e",
            pattern,
        ])
        .output()
        .ok()?;
    assert!(
        output.status.code() == Some(0) || output.status.code() == Some(1),
        "git grep failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(theirs(&output.stdout))
}

fn have(tool: &str) -> bool {
    let found = Command::new(tool).arg("--version").output().is_ok();
    if !found {
        eprintln!("{tool} is not installed: its parity check is skipped");
    }
    found
}

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn utf16le(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

fn fixture(git: bool) -> Fixture {
    let root = std::env::temp_dir().join(format!(
        "tessel-search-parity-{}-{}",
        if git { "git" } else { "plain" },
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let write = |file: &str, bytes: &[u8]| {
        let place = root.join(file);
        fs::create_dir_all(place.parent().expect("folder")).expect("folder");
        fs::write(place, bytes).expect("file");
    };
    write(".gitignore", b"build/\n*.log\n");
    write(
        "src/main.rs",
        b"fn main() {}\nfn helper_word() {}\n// TODO: word here\nlet n = 12345;\n",
    );
    write(
        "src/app.py",
        b"import os\nimport sys\ndef hello():\n    return 'Hello World'\n",
    );
    write(
        "src/crlf.txt",
        b"first line end\r\nsecond word end\r\nFIXME later\r\n",
    );
    write(
        "src/bom.ts",
        b"\xEF\xBB\xBFimport x from 'y';\nconst caf\xC3\xA9 = 1;\n",
    );
    write("docs/notes.md", b"hello there\nno match here\n987 items\n");
    write(".hidden/config.txt", b"word and hello\n");
    write("build/out.rs", b"fn ignored() {}\n");
    write("run.log", b"TODO in a log\n");
    write("bin/data.bin", b"fn binary\0\x01\x02 hello\n");
    write("deep/a/b/c/d.go", b"package d\nfunc Hello() {} // word\n");
    if !git {
        write(
            "src/wide.txt",
            &utf16le("hello from utf16\nfn wide() end\n"),
        );
    }
    if git {
        let ok = Command::new("git")
            .current_dir(&root)
            .args(["init", "-q"])
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        assert!(ok, "git init failed");
        let ok = Command::new("git")
            .current_dir(&root)
            .args(["add", "src", "docs", ".gitignore"])
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        assert!(ok, "git add failed");
    }
    Fixture(root)
}

#[test]
fn the_search_matches_ripgrep_in_a_folder_outside_git() {
    if !have("rg") {
        return;
    }
    let folder = fixture(false);
    for pattern in PATTERNS {
        let expected = ripgrep(&folder.0, pattern).expect("rg ran");
        assert_eq!(ours(&folder.0, Rules::Any, pattern), expected, "{pattern}");
    }
    // Both read UTF-16 with a BOM as text.
    assert!(ours(&folder.0, Rules::Any, "utf16").contains("src/wide.txt:1"));
}

#[test]
fn the_search_matches_git_grep_in_a_checkout() {
    if !have("git") {
        return;
    }
    let folder = fixture(true);
    for pattern in PATTERNS {
        let mut expected = git_grep(&folder.0, pattern).expect("git ran");
        // The one difference, on purpose and as ripgrep does: a UTF-8 BOM is not text, so the
        // first line of src/bom.ts starts with `import`. git grep sees the BOM's bytes there.
        if pattern == "^import" {
            assert!(expected.insert("src/bom.ts:1".to_string()));
        }
        assert_eq!(ours(&folder.0, Rules::Git, pattern), expected, "{pattern}");
    }
}

#[test]
fn the_search_matches_ripgrep_on_a_real_folder_when_asked() {
    let Some(root) = std::env::var_os("TESSEL_SEARCH_PARITY_ROOT") else {
        return;
    };
    if !have("rg") {
        return;
    }
    let root = PathBuf::from(root);
    for pattern in ["TODO|FIXME", r"fn \w+\(", "^import ", r"\bnativeGrep\b"] {
        let expected = ripgrep(&root, pattern).expect("rg ran");
        let found = ours(&root, Rules::Any, pattern);
        let missing: Vec<_> = expected.difference(&found).take(10).collect();
        let extra: Vec<_> = found.difference(&expected).take(10).collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "{pattern}: {} lines rg found and we did not (first: {missing:?}), {} we found and rg did not (first: {extra:?})",
            expected.difference(&found).count(),
            found.difference(&expected).count()
        );
    }
}
