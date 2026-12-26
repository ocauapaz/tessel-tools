//! The files of a folder, walked in parallel: every file the ignore rules keep.
//!
//! With [`Rules::Git`] the folder is a git checkout and the walk lists what
//! `git ls-files --others --exclude-standard` would consider (`.gitignore` of each folder,
//! `.git/info/exclude`, the global excludes file), outside `.git` and outside embedded
//! repositories. Tessel takes the tracked files from `git ls-files --cached` and the rest from
//! here, so git's 250 ms untracked walk becomes about 50 ms.
//!
//! With [`Rules::Any`] the folder is any folder: the same files are left out where there is a
//! git repository, and `.gitignore` and `.ignore` files hold outside one too (also those of the
//! folders above the root). Embedded repositories are walked as ordinary folders.
//!
//! Each file comes with its size and time, which Windows gives with the folder listing at no cost.

use std::path::Path;
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

/// What the walk found, as parallel lists: a size of -1 is a link, whose stat the runtime takes
/// itself. `dirs` holds the folders the walk kept inside the walked folder.
#[derive(Default)]
pub struct Walked {
    pub paths: Vec<String>,
    pub sizes: Vec<f64>,
    pub mtimes: Vec<f64>,
    pub dirs: Vec<String>,
}

/// Which ignore rules a walk follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Rules {
    /// git's own: the root must be a checkout, and embedded repositories are left out.
    Git,
    /// Any folder: `.gitignore` and `.ignore` files hold, git or not.
    Any,
}

/// How far a walk goes below the walked folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depth {
    /// Every file below it.
    Deep,
    /// Its own files and the folders in it, not what those folders hold.
    Shallow,
}

/// The prefix of the files the index writes to learn that the watcher is up to date; a walk
/// never lists them.
pub const COOKIE_PREFIX: &str = ".tessel-search-cookie-";

fn relative(root: &Path, path: &Path) -> Option<String> {
    let rest = path.strip_prefix(root).ok()?.to_str()?;
    Some(if cfg!(windows) {
        rest.replace('\\', "/")
    } else {
        rest.to_string()
    })
}

/// Whether a walk limited to `folder` keeps this path: the folder, what is under it, and the
/// folders above it, which the walk enters only to read their ignore files.
fn within(folder: &str, path: &str, is_dir: bool) -> bool {
    let under = |outer: &str, inner: &str| {
        inner.len() > outer.len()
            && inner.starts_with(outer)
            && inner.as_bytes()[outer.len()] == b'/'
    };
    folder.is_empty()
        || path.is_empty()
        || path == folder
        || under(folder, path)
        || (is_dir && under(path, folder))
}

/// Whether `path` lies strictly inside `folder` (`""` is the root).
fn inside(folder: &str, path: &str) -> bool {
    !path.is_empty()
        && (folder.is_empty()
            || (path.len() > folder.len()
                && path.starts_with(folder)
                && path.as_bytes()[folder.len()] == b'/'))
}

/// The walk of a whole git checkout, or of one folder of it (`a/b`, relative to `root`) with the
/// same ignore rules: the rules of the folders above it still apply.
pub fn walk_files(root: &Path, folder: Option<&str>) -> Result<Walked, String> {
    walk(root, folder, Rules::Git, Depth::Deep)
}

/// The walk of `root`, or of one folder of it, by `rules`, to `depth`.
pub fn walk(
    root: &Path,
    folder: Option<&str>,
    rules: Rules,
    depth: Depth,
) -> Result<Walked, String> {
    let folder = folder.unwrap_or("").trim_matches('/').to_string();
    let base = root.to_path_buf();
    match rules {
        Rules::Git if !root.join(".git").exists() => {
            return Err(format!(
                "{} is not the root of a git checkout",
                root.display()
            ))
        }
        Rules::Any if !root.is_dir() => return Err(format!("{} is not a folder", root.display())),
        _ => {}
    }
    let any = rules == Rules::Any;
    let found = Mutex::new(Walked::default());
    let scope = folder.clone();
    let mut walker = ignore::WalkBuilder::new(root);
    walker
        .hidden(false)
        .ignore(any)
        .parents(any)
        .git_ignore(true)
        .git_exclude(true)
        .git_global(true)
        .require_git(!any)
        // git sets core.ignorecase where the file system ignores case, and its ignore rules follow it.
        .ignore_case_insensitive(cfg!(any(windows, target_os = "macos")))
        .follow_links(false)
        .filter_entry(move |entry| {
            let name = entry.file_name();
            if name == ".git"
                || name
                    .to_str()
                    .is_some_and(|name| name.starts_with(COOKIE_PREFIX))
            {
                return false;
            }
            let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
            if !scope.is_empty()
                && !relative(&base, entry.path()).is_some_and(|path| within(&scope, &path, is_dir))
            {
                return false;
            }
            // An embedded repository or a submodule: git lists the folder, never its files.
            any || !(is_dir && entry.depth() > 0 && entry.path().join(".git").exists())
        });
    let visit = |entry: Result<ignore::DirEntry, ignore::Error>| {
        // An unreadable folder is passed over, as git passes it over.
        let Ok(entry) = entry else { return };
        let Some(kind) = entry.file_type() else {
            return;
        };
        let Some(path) = relative(root, entry.path()) else {
            return;
        };
        let locked = || {
            found
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        };
        if kind.is_dir() {
            if inside(&folder, &path) {
                locked().dirs.push(path);
            }
            return;
        }
        if !(kind.is_file() || kind.is_symlink()) {
            return;
        }
        let stat = if kind.is_file() {
            entry.metadata().ok()
        } else {
            None
        };
        let (size, mtime) = stat.map_or((-1.0, 0.0), |meta| {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0.0, |time| time.as_secs_f64() * 1000.0);
            (meta.len() as f64, mtime)
        });
        let mut found = locked();
        found.paths.push(path);
        found.sizes.push(size);
        found.mtimes.push(mtime);
    };
    if depth == Depth::Deep {
        walker.build_parallel().run(|| {
            Box::new(|entry| {
                visit(entry);
                ignore::WalkState::Continue
            })
        });
    } else {
        // One folder is read before other threads would have started, and seen that none needs them.
        let names = folder.split('/').filter(|name| !name.is_empty()).count();
        walker.max_depth(Some(names + 1)).build().for_each(visit);
    }
    Ok(found
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    #[test]
    fn the_walk_keeps_what_git_ignore_rules_keep() {
        let root = std::env::temp_dir().join(format!("tessel-native-walk-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src/deep")).expect("folder");
        fs::create_dir_all(root.join("build")).expect("folder");
        fs::create_dir_all(root.join("nested/.git")).expect("folder");
        Command::new("git")
            .arg("init")
            .arg("-q")
            .current_dir(&root)
            .status()
            .expect("git init");
        fs::write(root.join(".gitignore"), "build/\n*.log\n").expect("file");
        fs::write(root.join("src/deep/a.ts"), "a").expect("file");
        fs::write(root.join("src/.env"), "b").expect("file");
        fs::write(root.join("src/x.log"), "c").expect("file");
        fs::write(root.join("build/out.js"), "d").expect("file");
        fs::write(root.join("nested/inner.ts"), "e").expect("file");
        fs::write(root.join(".git/info/exclude"), "secret.txt\n").expect("file");
        fs::write(root.join("secret.txt"), "f").expect("file");
        fs::create_dir_all(root.join("srcx")).expect("folder");
        fs::write(root.join("srcx/b.ts"), "g").expect("file");
        let sorted = |folder: Option<&str>| {
            let mut paths = walk_files(&root, folder).expect("walk").paths;
            paths.sort();
            paths
        };
        assert_eq!(
            sorted(None),
            vec![".gitignore", "src/.env", "src/deep/a.ts", "srcx/b.ts"]
        );
        // A folder's walk keeps the ignore rules above it (`*.log`) and nothing beside it (`srcx`).
        assert_eq!(sorted(Some("src")), vec!["src/.env", "src/deep/a.ts"]);
        assert_eq!(sorted(Some("src/deep/")), vec!["src/deep/a.ts"]);
        assert_eq!(sorted(Some("src/deep/a.ts")), vec!["src/deep/a.ts"]);
        assert!(sorted(Some("nested")).is_empty());
        let walked = walk_files(&root, None).expect("walk");
        let at = walked
            .paths
            .iter()
            .position(|path| path == "src/deep/a.ts")
            .expect("listed");
        assert_eq!(walked.sizes[at], 1.0);
        assert!(walked.mtimes[at] > 0.0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn any_folder_keeps_its_ignore_files_and_walks_embedded_repositories() {
        let root = std::env::temp_dir().join(format!("tessel-search-any-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for folder in ["src/deep", "out", "nested/.git", "notes"] {
            fs::create_dir_all(root.join(folder)).expect("folder");
        }
        fs::write(root.join(".gitignore"), "out/\n").expect("file");
        fs::write(root.join(".ignore"), "*.tmp\n").expect("file");
        fs::write(root.join("src/a.py"), "a").expect("file");
        fs::write(root.join("src/deep/b.rs"), "b").expect("file");
        fs::write(root.join("src/c.tmp"), "c").expect("file");
        fs::write(root.join("out/d.js"), "d").expect("file");
        fs::write(root.join("nested/e.go"), "e").expect("file");
        fs::write(root.join(format!("{COOKIE_PREFIX}1")), "").expect("file");
        let sorted = |folder: Option<&str>, depth: Depth| {
            let walked = walk(&root, folder, Rules::Any, depth).expect("walk");
            let mut paths = walked.paths;
            let mut dirs = walked.dirs;
            paths.sort();
            dirs.sort();
            (paths, dirs)
        };
        assert_eq!(
            sorted(None, Depth::Deep),
            (
                vec![
                    ".gitignore",
                    ".ignore",
                    "nested/e.go",
                    "src/a.py",
                    "src/deep/b.rs"
                ]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>(),
                vec!["nested", "notes", "src", "src/deep"]
                    .into_iter()
                    .map(String::from)
                    .collect::<Vec<_>>()
            )
        );
        // A shallow walk lists a folder's own files and its folders, never what they hold.
        assert_eq!(
            sorted(Some("src"), Depth::Shallow),
            (vec!["src/a.py".to_string()], vec!["src/deep".to_string()])
        );
        assert_eq!(
            sorted(None, Depth::Shallow),
            (
                vec![".gitignore".to_string(), ".ignore".to_string()],
                vec!["nested".to_string(), "notes".to_string(), "src".to_string()]
            )
        );
        assert!(walk(&root.join("src/a.py"), None, Rules::Any, Depth::Deep).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_folder_outside_git_is_an_error() {
        assert!(walk_files(
            &std::env::temp_dir().join("tessel-native-no-such-checkout"),
            None
        )
        .is_err());
    }
}
