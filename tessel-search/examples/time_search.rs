//! Times a search of the files a list names (one per line), with stamps, as Tessel sends it.
use std::time::Instant;
use tessel_search::search::{search_files, Mode, Stamp};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let root = std::path::PathBuf::from(&args[1]);
    let files: Vec<String> = std::fs::read_to_string(&args[2])
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    let stamps: Vec<Stamp> = files
        .iter()
        .map(|f| match std::fs::metadata(root.join(f)) {
            Ok(m) => Stamp {
                size: m.len() as f64,
                mtime: m
                    .modified()
                    .unwrap()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs_f64()
                    * 1000.0,
            },
            Err(_) => Stamp {
                size: -1.0,
                mtime: 0.0,
            },
        })
        .collect();
    for pattern in ["zqxjv", "NoProfile", "function\\s+\\w+Grep"] {
        let mut times = Vec::new();
        for _ in 0..15 {
            let at = Instant::now();
            let found =
                search_files(&root, &files, Some(&stamps), pattern, Mode::Lines, 0).unwrap();
            times.push((at.elapsed().as_secs_f64() * 1000.0, found.len()));
        }
        times.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        println!(
            "{pattern:24} first? p50 {:.1} p90 {:.1} hits {}",
            times[7].0, times[13].0, times[0].1
        );
    }
}
