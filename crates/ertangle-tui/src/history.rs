//! Input history (Up/Down recall, persisted across restarts).

use std::io::Write;
use std::path::PathBuf;

/// Maximum number of entries retained per history kind.
const MAX_ENTRIES: usize = 500;

/// History for one input kind (prompt or command).
#[derive(Default)]
pub(crate) struct History {
    entries: Vec<String>,
    /// Currently recalled index; `None` = editing draft.
    pos: Option<usize>,
    /// Content being typed before starting recall.
    draft: String,
    path: Option<PathBuf>,
}

impl History {
    /// Load from file (one JSON string per line); when `path` is `None`, kept in memory only (for tests).
    pub(crate) fn load(path: Option<PathBuf>) -> Self {
        let mut entries: Vec<String> = path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|s| {
                s.lines()
                    .filter_map(|l| serde_json::from_str::<String>(l).ok())
                    .collect()
            })
            .unwrap_or_default();
        if entries.len() > MAX_ENTRIES {
            entries.drain(..entries.len() - MAX_ENTRIES);
        }
        History {
            entries,
            pos: None,
            draft: String::new(),
            path,
        }
    }

    /// Record a submitted entry. Blank entries and consecutive duplicates are skipped.
    pub(crate) fn push(&mut self, text: &str) {
        self.pos = None;
        self.push_unsent(text);
    }

    /// Record text that was not submitted. A recall in progress goes on where it is.
    pub(crate) fn push_unsent(&mut self, text: &str) {
        let t = text.trim();
        if t.is_empty() || self.entries.last().map(String::as_str) == Some(t) {
            return;
        }
        self.entries.push(t.to_string());
        if self.entries.len() > MAX_ENTRIES {
            self.entries.remove(0);
            self.pos = self.pos.map(|i| i.saturating_sub(1));
        }
        if let Some(p) = &self.path {
            if let Some(dir) = p.parent() {
                // Directory creation failure will be handled when opening the file below.
                let _ = std::fs::create_dir_all(dir);
            }
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
            {
                // History write failure does not affect the main flow.
                let _ = writeln!(f, "{}", serde_json::Value::String(t.to_string()));
            }
        }
    }

    /// Move backward (older). `current` is the current input box text, saved as draft on first recall.
    pub(crate) fn prev(&mut self, current: &str) -> Option<String> {
        if self.entries.is_empty() {
            return None;
        }
        let next = match self.pos {
            None => {
                self.draft = current.to_string();
                self.entries.len().saturating_sub(1)
            }
            Some(0) => 0,
            Some(i) => i.saturating_sub(1),
        };
        self.pos = Some(next);
        self.entries.get(next).cloned()
    }

    /// Move forward (newer); moving past the newest entry returns to the draft.
    pub(crate) fn next(&mut self) -> Option<String> {
        let i = self.pos?;
        if i + 1 < self.entries.len() {
            self.pos = Some(i + 1);
            self.entries.get(i + 1).cloned()
        } else {
            self.pos = None;
            Some(std::mem::take(&mut self.draft))
        }
    }

    /// Submitted entries, newest first.
    pub(crate) fn newest_first(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().rev().map(String::as_str)
    }

    /// What was typed before the recall in progress; `None` without a recall, or when the recalled
    /// entry was edited since.
    pub(crate) fn take_unsent(&mut self, current: &str) -> Option<String> {
        let recalled = self.entries.get(self.pos?)?;
        (recalled == current).then(|| std::mem::take(&mut self.draft))
    }

    /// Whether `current` is an entry being recalled, not edited since.
    pub(crate) fn is_recalled(&self, current: &str) -> bool {
        self.pos
            .and_then(|i| self.entries.get(i))
            .is_some_and(|entry| entry == current)
    }

    pub(crate) fn reset(&mut self) {
        self.pos = None;
    }
}

/// History file path.
pub(crate) fn history_path(kind: &str) -> PathBuf {
    crate::paths::state_dir().join(format!("history-{kind}.jsonl"))
}
