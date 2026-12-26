//! The `tessel-search` executable: the MCP server and the background process behind it, the
//! brain page, the installer, and the library's walk, search and outlines from a command line.

mod client;
mod feed;
#[cfg(windows)]
mod handoff;
mod install;
mod json;
mod mcp;
mod process;
mod roots;
mod serve;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[cfg(windows)]
use tessel_search::gpu::{cuda, engine};
use tessel_search::{outline, search, walk};

const USAGE: &str = "tessel-search: fast code search, file listing and code map of any folder.

Usage:
  tessel-search mcp [--root <folder>]     Run the MCP server on stdio (tools: search, map, files,
                                          links); it starts the background process
  tessel-search brain [folder]            Open the page that shows a folder's index
  tessel-search stop                      Stop the background process
  tessel-search gpu on | off | status     Search on the graphics card too: off until switched on,
                                          and only for a strong NVIDIA card on Windows
  tessel-search install [--client claude|codex|cursor]... [--dry-run] [--no-copy]
                                          Add the MCP server to Claude Code, Codex and Cursor
  tessel-search uninstall [--client ...]... [--dry-run]
  tessel-search files [folder]
  tessel-search search <pattern> [folder] [--count | --files] [-C <lines>]
  tessel-search map [folder]
  tessel-search --version

Paths are relative to the current folder, which is the root. install finds the clients this
user has, copies this executable to ~/.tessel-search/bin and backs up each file it changes.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(output) => {
            if !output.is_empty() {
                println!("{output}");
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(2)
        }
    }
}

fn run(args: &[String]) -> Result<String, String> {
    let root = std::env::current_dir().map_err(|error| error.to_string())?;
    match args.first().map(String::as_str) {
        Some("mcp") => {
            let server_root = match args.get(1).map(String::as_str) {
                None => root,
                Some("--root") => PathBuf::from(args.get(2).ok_or("--root needs a folder")?),
                Some(other) => return Err(format!("Unknown option {other}\n\n{USAGE}")),
            };
            client::serve(&server_root).map(|()| String::new())
        }
        // Started by `mcp` and `brain`.
        Some("serve") => serve::serve().map(|()| String::new()),
        Some("stop") => client::stop().map(|stopped| {
            if stopped {
                "Stopped."
            } else {
                "It was not running."
            }
            .to_string()
        }),
        Some("gpu") => match args.get(1).map(String::as_str) {
            Some(word @ ("on" | "off" | "status")) => client::gpu(word),
            _ => Err(USAGE.to_string()),
        },
        // Started by the background process, which it shares memory with: so only by the same
        // build.
        #[cfg(windows)]
        Some(engine::CHILD) => match args.get(1) {
            Some(id) if *id == engine::id() => cuda::serve(&args[2..]),
            _ => Err("Another build of tessel-search started this one.".to_string()),
        },
        Some("brain") => {
            let folder = args.get(1).map_or(root.clone(), |folder| root.join(folder));
            roots::check(&folder)?;
            if !folder.is_dir() {
                return Err(format!("{} is not a folder.", folder.display()));
            }
            client::start(&folder)?;
            let address = serve::page(&folder)?;
            process::open_browser(&address)?;
            Ok(address)
        }
        Some("install") => {
            let options = install::options(&args[1..])?;
            let exe = std::env::current_exe().map_err(|error| error.to_string())?;
            let report = install::install(&install::home()?, &exe, &options)?;
            if !options.dry_run {
                // The next client starts the version installed now.
                client::stop()?;
            }
            Ok(report)
        }
        Some("uninstall") => {
            let options = install::options(&args[1..])?;
            install::uninstall(&install::home()?, &options)
        }
        Some("--version" | "-V") => Ok(format!("tessel-search {}", env!("CARGO_PKG_VERSION"))),
        Some("files") => files(&root, args.get(1).map(String::as_str)).map(|list| list.join("\n")),
        Some("search") => search_command(&root, &args[1..]),
        Some("map") => map(&root, args.get(1).map(String::as_str)),
        _ => Err(USAGE.to_string()),
    }
}

fn files(root: &Path, folder: Option<&str>) -> Result<Vec<String>, String> {
    let folder = mcp::scope_of(root, folder)?;
    let mut paths = walk::walk(root, folder.as_deref(), walk::Rules::Any, walk::Depth::Deep)?.paths;
    paths.sort_unstable();
    Ok(paths)
}

fn search_command(root: &Path, args: &[String]) -> Result<String, String> {
    let mut mode = search::Mode::Lines;
    let mut context = 0;
    let mut positional = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--count" => mode = search::Mode::Count,
            "--files" => mode = search::Mode::Files,
            "-C" => {
                context = rest
                    .next()
                    .and_then(|value| value.parse().ok())
                    .ok_or("-C needs a number of lines")?;
            }
            _ => positional.push(arg.as_str()),
        }
    }
    let (pattern, folder) = match positional.as_slice() {
        [pattern] => (*pattern, None),
        [pattern, folder] => (*pattern, Some(*folder)),
        _ => return Err(USAGE.to_string()),
    };
    let list = files(root, folder)?;
    let blocks = search::search_files(root, &list, None, pattern, mode, context)?;
    let separator = if mode == search::Mode::Lines {
        "\n\n"
    } else {
        "\n"
    };
    Ok(blocks
        .into_iter()
        .map(|block| block.text)
        .collect::<Vec<_>>()
        .join(separator))
}

fn map(root: &Path, folder: Option<&str>) -> Result<String, String> {
    let list: Vec<String> = files(root, folder)?
        .into_iter()
        .filter(|file| outline::has_outline(file))
        .collect();
    let outlines = outline::outline_files(&PathBuf::from(root), &list)?;
    let mut lines = Vec::new();
    for (file, found) in list.iter().zip(outlines) {
        let Some(found) = found else { continue };
        if found.symbols.is_empty() && found.requires.is_empty() {
            continue;
        }
        lines.push(file.clone());
        lines.extend(
            found
                .symbols
                .iter()
                .map(|symbol| format!("  {}:{} {}", symbol.line, symbol.kind, symbol.name)),
        );
        if !found.requires.is_empty() {
            lines.push(format!("  requires {}", found.requires.join(", ")));
        }
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_found_by_each_way_to_name_it() {
        let root = std::env::temp_dir().join(format!("tessel-search-cli-{}", std::process::id()));
        std::fs::create_dir_all(root.join("src")).expect("a folder");
        std::fs::write(root.join("src/one.txt"), "one\n").expect("a file");
        let whole = root.to_string_lossy().into_owned();
        let inner = root.join("src").to_string_lossy().into_owned();
        for folder in [".", "./src", "src/", "src", &whole, &inner] {
            assert_eq!(
                files(&root, Some(folder)),
                Ok(vec!["src/one.txt".into()]),
                "{folder}"
            );
        }
        assert!(files(&root, Some("..")).is_err());
        std::fs::remove_dir_all(&root).expect("no folder");
    }
}
