//! Scratch sessions: agents running in a throwaway directory under `<state dir>/scratch/` instead of
//! a project checkout. The directory and the transcript go away with the session.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use ertangle_core::{now_millis, Attachment, Event, Session};

use crate::{lock, Shared};
use tr::tr;

const SCRATCH_DIR: &str = "scratch";
const MB: u64 = 1024 * 1024;
const HOUR_MS: u64 = 3600 * 1000;

/// Total size of the files under `path`. Symlinks are counted as links, never followed.
fn dir_size(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| match entry.file_type() {
            Ok(t) if t.is_dir() => dir_size(&entry.path()),
            _ => entry.metadata().map_or(0, |m| m.len()),
        })
        .fold(0, u64::saturating_add)
}

/// Deletes `dir` only when it is a real directory directly under `root`.
fn remove_scratch_dir(root: &Path, dir: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let inside = meta.is_dir() && dir.canonicalize()?.parent() == Some(&root.canonicalize()?);
    if !inside {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "not a scratch directory",
        ));
    }
    fs::remove_dir_all(dir)
}

/// Writes the content carried by each attachment into `dir`, under its bare file name.
fn write_attachments(dir: &Path, attachments: &[Attachment]) -> io::Result<()> {
    for attachment in attachments {
        let Some(name) = Path::new(&attachment.name).file_name() else {
            continue;
        };
        let content = match (&attachment.data, &attachment.text) {
            (Some(data), _) => B64
                .decode(data)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
            (None, Some(text)) => text.clone().into_bytes(),
            (None, None) => continue,
        };
        fs::write(dir.join(name), content)?;
    }
    Ok(())
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

impl Shared {
    /// Enables scratch sessions under `state_dir` and drops directories no session refers to.
    pub(crate) fn init_scratch(&self, state_dir: &Path) {
        *lock(&self.scratch_root) = Some(state_dir.join(SCRATCH_DIR));
        self.purge_orphan_scratch();
    }

    pub(crate) fn scratch_root(&self) -> Option<PathBuf> {
        lock(&self.scratch_root).clone()
    }

    /// Directory for the new scratch session `id`, or why the limits refuse one. Nothing is created.
    pub(crate) fn reserve_scratch(&self, id: &str) -> Result<PathBuf, String> {
        let Some(root) = self.scratch_root() else {
            return Err(tr!("此 daemon 無法建立 scratch session"));
        };
        let cfg = self.xhost_config().cross_host;
        let live = lock(&self.inner)
            .state
            .sessions
            .values()
            .filter(|s| s.scratch && s.status.is_live())
            .count();
        let max_sessions = cfg.scratch_max_sessions();
        if live >= max_sessions {
            return Err(tr!(
                "scratch session 已達上限 scratch_max_sessions：{live} 個執行中 (上限 {max})",
                live = live,
                max = max_sessions
            ));
        }
        let used = dir_size(&root);
        let max_mb = cfg.scratch_max_mb();
        if used >= max_mb.saturating_mul(MB) {
            return Err(tr!(
                "scratch 目錄已超過 scratch_max_mb：使用 {used} MB (上限 {max} MB)",
                used = used / MB,
                max = max_mb
            ));
        }
        Ok(root.join(id))
    }

    /// Creates the reserved directory (owner only) and copies the spawn attachments into it. Call
    /// after the session is recorded, so the orphan purge never sees an unowned directory.
    pub(crate) fn create_scratch(dir: &Path, attachments: &[Attachment]) -> io::Result<()> {
        create_private_dir(dir)?;
        write_attachments(dir, attachments)
    }

    /// Deletes the directory of a removed scratch session unless another session still works in it.
    pub(crate) fn discard_scratch(&self, session: &Session) {
        if !session.scratch {
            return;
        }
        let shared_dir = lock(&self.inner)
            .state
            .sessions
            .values()
            .any(|s| s.id != session.id && s.cwd == session.cwd);
        let Some(root) = self.scratch_root().filter(|_| !shared_dir) else {
            return;
        };
        if let Err(e) = remove_scratch_dir(&root, Path::new(&session.cwd)) {
            tracing::warn!("無法刪除 scratch 目錄 {}：{e}", session.cwd);
        }
    }

    /// Removes a stopped scratch session together with its transcript and directory.
    /// Returns `false` when `sid` is not a scratch session.
    pub(crate) fn drop_scratch_session(self: &Arc<Self>, sid: &str) -> bool {
        let session = lock(&self.inner).state.sessions.get(sid).cloned();
        let Some(session) = session.filter(|s| s.scratch) else {
            return false;
        };
        self.emit(Event::SessionRemoved {
            session: session.id.clone(),
        });
        lock(&self.inner).pending_nudge.remove(&session.id);
        lock(&self.xhost).forget_relay_origin(&session.id);
        self.clear_queue_for_ended(&session.id, true);
        self.discard_scratch(&session);
        true
    }

    /// `kill` on a scratch session whose agent already exited: there is nothing to stop, only to
    /// clean up. Returns `false` for live or non-scratch sessions.
    pub(crate) fn drop_ended_scratch(self: &Arc<Self>, session: &str) -> bool {
        let sid = self.resolve_session(session);
        let ended = lock(&self.inner)
            .state
            .sessions
            .get(&sid)
            .is_some_and(|s| !s.status.is_live());
        ended && self.drop_scratch_session(&sid)
    }

    /// Deletes directories under the scratch root that no session works in.
    pub(crate) fn purge_orphan_scratch(&self) {
        let Some(root) = self.scratch_root() else {
            return;
        };
        // Listed before reading the sessions: a directory is only created once its session exists.
        let Ok(entries) = fs::read_dir(&root) else {
            return;
        };
        let dirs: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
        let used: HashSet<PathBuf> = lock(&self.inner)
            .state
            .sessions
            .values()
            .map(|s| PathBuf::from(&s.cwd))
            .collect();
        for dir in dirs.iter().filter(|d| !used.contains(*d)) {
            if let Err(e) = remove_scratch_dir(&root, dir) {
                tracing::warn!("無法刪除孤立的 scratch 目錄 {}：{e}", dir.display());
            }
        }
    }

    /// Periodic cleanup: expired sessions, orphan directories and the disk-usage warning.
    pub(crate) fn sweep_scratch(self: &Arc<Self>) {
        let Some(root) = self.scratch_root() else {
            return;
        };
        let cfg = self.xhost_config().cross_host;
        let ttl_ms = cfg.scratch_ttl_hours().saturating_mul(HOUR_MS);
        let now = now_millis();
        let (expired, live): (Vec<Session>, Vec<Session>) = {
            let inner = lock(&self.inner);
            let scratch = inner.state.sessions.values().filter(|s| s.scratch);
            (
                scratch
                    .clone()
                    .filter(|s| {
                        !s.status.is_live() && now.saturating_sub(s.ended_or_created_ms()) >= ttl_ms
                    })
                    .cloned()
                    .collect(),
                scratch.filter(|s| s.status.is_live()).cloned().collect(),
            )
        };
        for session in expired {
            self.drop_scratch_session(&session.id);
        }
        self.purge_orphan_scratch();
        let max_mb = cfg.scratch_max_mb();
        let used = dir_size(&root);
        if used < max_mb.saturating_mul(MB) {
            return;
        }
        let note = tr!(
            "scratch 目錄已超過 scratch_max_mb：使用 {used} MB (上限 {max} MB)",
            used = used / MB,
            max = max_mb
        );
        for session in live {
            if session.status_note.as_deref() != Some(note.as_str()) {
                self.emit(Event::SessionNote {
                    session: session.id,
                    note: note.clone(),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_directories_directly_under_the_root_are_removed() {
        let base = ertangle_test_support::temp_dir("scratch-guard");
        let root = base.join("scratch");
        let outside = base.join("keep");
        fs::create_dir_all(root.join("a").join("b")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("file"), "x").unwrap();

        for dir in [&outside, &root, &root.join("a").join("b"), &root.join("..")] {
            assert!(remove_scratch_dir(&root, dir).is_err(), "{}", dir.display());
        }
        #[cfg(unix)]
        {
            let link = root.join("link");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert!(remove_scratch_dir(&root, &link).is_err());
            std::os::unix::fs::symlink(&outside, root.join("a").join("out")).unwrap();
        }
        remove_scratch_dir(&root, &root.join("a")).unwrap();
        assert!(!root.join("a").exists());
        assert!(outside.join("file").is_file(), "symlinks are not followed");
    }

    #[test]
    fn attachments_are_written_under_their_bare_name() {
        let dir = ertangle_test_support::temp_dir("scratch-attach");
        let inner = dir.join("in");
        let files = [
            Attachment {
                name: "../escape.txt".into(),
                text: Some("hi".into()),
                ..Attachment::default()
            },
            Attachment {
                name: "pic.png".into(),
                data: Some(B64.encode([1u8, 2, 3])),
                ..Attachment::default()
            },
        ];
        Shared::create_scratch(&inner, &files).unwrap();
        assert_eq!(fs::read_to_string(inner.join("escape.txt")).unwrap(), "hi");
        assert_eq!(fs::read(inner.join("pic.png")).unwrap(), [1, 2, 3]);
        assert!(!dir.join("escape.txt").exists());
        assert_eq!(dir_size(&dir), 5);
    }
}
