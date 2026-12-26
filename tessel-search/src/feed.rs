//! What the tools do, told live to the open brain pages. With no page open it costs nothing.

use std::path::Path;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, MutexGuard};

use serde_json::{json, Value};

/// The most files one event names: the page lights these up and counts the rest.
const MAX_FILES: usize = 400;

/// A call that read files of a root.
pub struct Activity {
    tool: &'static str,
    query: String,
    files: Vec<String>,
    total: usize,
}

impl Activity {
    pub fn read<'a>(
        tool: &'static str,
        query: &str,
        files: impl IntoIterator<Item = &'a str>,
    ) -> Activity {
        let mut files = files.into_iter();
        let named: Vec<String> = files.by_ref().take(MAX_FILES).map(String::from).collect();
        Activity {
            tool,
            query: query.chars().take(200).collect(),
            total: named.len() + files.count(),
            files: named,
        }
    }
}

#[derive(Default)]
pub struct Feed {
    pages: Mutex<Vec<Sender<String>>>,
}

impl Feed {
    fn pages(&self) -> MutexGuard<'_, Vec<Sender<String>>> {
        self.pages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The events from now on, one JSON text each.
    pub fn listen(&self) -> Receiver<String> {
        let (sender, receiver) = channel();
        self.pages().push(sender);
        receiver
    }

    pub fn tell(&self, root: &Path, activity: impl FnOnce() -> Activity) {
        let mut pages = self.pages();
        if pages.is_empty() {
            return;
        }
        let Activity {
            tool,
            query,
            files,
            total,
        } = activity();
        let event: Value = json!({
            "kind": "read", "root": root.to_string_lossy(), "tool": tool, "query": query,
            "files": files, "total": total,
        });
        let event = event.to_string();
        // A page that closed has dropped its receiver.
        pages.retain(|page| page.send(event.clone()).is_ok());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_hears_what_was_read_and_a_closed_one_is_forgotten() {
        let feed = Feed::default();
        feed.tell(Path::new("/r"), || panic!("no page: nothing is built"));
        let page = feed.listen();
        let many: Vec<String> = (0..MAX_FILES + 5).map(|n| n.to_string()).collect();
        feed.tell(Path::new("/r"), || {
            Activity::read("search", "x", many.iter().map(String::as_str))
        });
        let event: Value = serde_json::from_str(&page.recv().expect("event")).expect("json");
        assert_eq!(event["total"], MAX_FILES + 5);
        assert_eq!(event["files"].as_array().expect("files").len(), MAX_FILES);
        drop(page);
        feed.tell(Path::new("/r"), || Activity::read("map", "", []));
        assert!(feed.pages().is_empty());
    }
}
