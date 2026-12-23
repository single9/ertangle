//! Picking up a newly installed binary after the daemon restarted.

use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

/// Identity of the executable this process was started from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BinaryStamp {
    pub(crate) path: PathBuf,
    file: (u64, u64, i64, i64, u64),
}

impl BinaryStamp {
    pub(crate) fn current() -> Option<Self> {
        Self::of(ertangle_daemon::current_exe_path().ok()?)
    }

    pub(crate) fn of(path: PathBuf) -> Option<Self> {
        let m = std::fs::metadata(&path).ok()?;
        let file = (m.dev(), m.ino(), m.mtime(), m.mtime_nsec(), m.len());
        Some(Self { path, file })
    }

    /// Whether another file is now installed at the same path. A missing file counts as
    /// unchanged, as there is nothing to run.
    pub(crate) fn changed(&self) -> bool {
        Self::of(self.path.clone()).is_some_and(|now| now.file != self.file)
    }
}

/// What the TUI does once the local daemon is back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AfterRestart {
    Nothing,
    /// Re-execute this TUI.
    Reload,
    /// Tell the user to reopen the TUI.
    Hint,
}

/// Only the TUI that asked for the restart reloads, and only if no typed text would be lost.
pub(crate) fn after_restart(issued: bool, changed: bool, input_empty: bool) -> AfterRestart {
    match (changed, issued && input_empty) {
        (false, _) => AfterRestart::Nothing,
        (true, true) => AfterRestart::Reload,
        (true, false) => AfterRestart::Hint,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reloads_only_when_issued_changed_and_input_empty() {
        assert_eq!(after_restart(true, true, true), AfterRestart::Reload);
        assert_eq!(after_restart(false, true, true), AfterRestart::Hint);
        assert_eq!(after_restart(true, true, false), AfterRestart::Hint);
        assert_eq!(after_restart(true, false, true), AfterRestart::Nothing);
    }

    #[test]
    fn detects_a_replaced_binary_but_not_a_removed_one() {
        let dir = ertangle_test_support::temp_dir("ertangle-reload");
        let path = dir.join("bin");
        std::fs::write(&path, "old").unwrap();
        let stamp = BinaryStamp::of(path.clone()).unwrap();
        assert!(!stamp.changed());
        let next = dir.join("next");
        std::fs::write(&next, "new!").unwrap();
        std::fs::rename(&next, &path).unwrap();
        assert!(stamp.changed());
        std::fs::remove_file(&path).unwrap();
        assert!(!stamp.changed());
    }
}
