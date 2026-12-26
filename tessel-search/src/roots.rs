//! Which folders are indexed. A drive or the home folder holds far more than a project: indexed
//! whole because a client happened to start there, it takes the machine's memory for nothing.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

fn comparable(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let text = text.trim_start_matches("//?/").trim_end_matches('/');
    if cfg!(any(windows, target_os = "macos")) {
        text.to_lowercase()
    } else {
        text.to_string()
    }
}

/// Whether `path` is `outer` or lies in it.
fn within(outer: &str, path: &str) -> bool {
    path.strip_prefix(outer)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn refusal(root: &Path, home: Option<&Path>, system: &[PathBuf]) -> Option<String> {
    let compared = comparable(root);
    let what = if !compared.contains('/') {
        "a whole drive"
    } else if home.is_some_and(|home| within(&compared, &comparable(home))) {
        "your home folder"
    } else if system
        .iter()
        .any(|folder| within(&comparable(folder), &compared))
    {
        "a system folder"
    } else {
        return None;
    };
    Some(format!(
        "{} is {what}, which is not indexed. Give `root`: the absolute path of a project folder in it.",
        root.display()
    ))
}

/// An error, for the model to read, when the folder is too broad to index.
pub fn check(root: &Path) -> Result<(), String> {
    // Most calls name the root of the one before. What it is compared with stays as the process began.
    static LAST: Mutex<Option<PathBuf>> = Mutex::new(None);
    let last = || LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if last().as_deref().map(Path::as_os_str) == Some(root.as_os_str()) {
        return Ok(());
    }
    let folder = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let home = folder("USERPROFILE").or_else(|| folder("HOME"));
    let system: Vec<PathBuf> = ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(folder)
        .collect();
    refusal(root, home.as_deref(), &system).map_or(Ok(()), Err)?;
    *last() = Some(root.to_path_buf());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drive_the_home_and_system_folders_are_refused_and_a_project_is_not() {
        let home = PathBuf::from("C:/Users/dev");
        let system = [PathBuf::from("C:/Windows")];
        let refused = |root: &str| refusal(Path::new(root), Some(&home), &system).is_some();
        for broad in [
            "C:/",
            "C:/Users",
            "C:/Users/dev",
            "C:/Users/dev/",
            "C:/Windows/System32",
            "/",
        ] {
            assert!(refused(broad), "{broad}");
        }
        for project in ["C:/Users/dev/game", "C:/Users/developer", "E:/game"] {
            assert!(!refused(project), "{project}");
        }
        if cfg!(windows) {
            assert!(refused(r"c:\users\DEV"));
        }
    }

    #[test]
    fn a_root_that_is_fine_says_nothing_of_the_next_one() {
        let project = std::env::temp_dir().join("tessel-search-roots");
        let broad = project.ancestors().last().expect("a drive");
        for _ in 0..2 {
            assert_eq!(check(&project), Ok(()));
            assert_eq!(check(&project), Ok(()));
            assert!(check(broad).is_err());
        }
    }
}
