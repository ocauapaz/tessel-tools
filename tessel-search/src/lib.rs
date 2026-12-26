//! tessel-search: the files of a folder, a search of their text and an outline of their code,
//! read in parallel. Tessel's addon uses it in process; the `tessel-search` executable (feature
//! `cli`) serves the same work as a CLI and an MCP server.

#![deny(clippy::all)]

mod find;
#[cfg(feature = "cli")]
pub mod gpu;
mod grams;
pub mod graph;
pub mod index;
pub mod langs;
pub mod names;
pub mod outline;
mod postings;
pub mod search;
mod texts;
#[cfg(windows)]
mod tracked;
pub mod walk;
mod watch;
