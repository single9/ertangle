//! Scratch sessions: agents running in a throwaway directory under `<state dir>/scratch/` instead of
//! a project checkout. The directory and the transcript go away with the session.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use ertangle_core::{now_millis, Attachment, Event, Session, SessionId, State};

use crate::{lock, Shared};
use tr::tr;

const SCRATCH_DIR: &str = "scratch";
const MB: u64 = 1024 * 1024;
const HOUR_MS: u64 = 3600 * 1000;
/// Attachments go below the working directory, so a sender cannot plant agent config files in it.
const ATTACHMENT_DIR: &str = "attachments";

/// A place under the session limit, held until the session shows up as live.
pub(crate) struct ScratchSlot {
    shared: Arc<Shared>,
    id: String,
}

impl Drop for ScratchSlot {
    fn drop(&mut self) {
        lock(&self.shared.scratch_reserved).remove(&self.id);
    }
}

/// Total size of the files under `path`; a missing path (or one deleted during the walk) is empty.
/// Symlinks are counted as links, never followed.
fn dir_size(path: &Path) -> io::Result<u64> {
    let gone_is_zero = |e: io::Error| match e.kind() {
        io::ErrorKind::NotFound => Ok(0),
        _ => Err(e),
    };
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(e) => return gone_is_zero(e),
    };
    let mut total: u64 = 0;
    for entry in entries {
        let entry = entry?;
        let size = match entry.file_type() {
            Ok(t) if t.is_dir() => dir_size(&entry.path()),
            _ => entry.metadata().map(|m| m.len()).or_else(gone_is_zero),
        };
        total = total.saturating_add(size.or_else(gone_is_zero)?);
    }
    Ok(total)
}

fn over_size_message(used: u64, max_mb: u64) -> String {
    tr!(
        "scratch 目錄已超過 scratch_max_mb：使用 {used} MB (上限 {max} MB)",
        used = used / MB,
        max = max_mb
    )
}

/// Deletes `dir` only when it is a real directory directly under `root`.
fn remove_scratch_dir(root: &Path, dir: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let is_inside = meta.is_dir() && dir.canonicalize()?.parent() == Some(&root.canonicalize()?);
    if !is_inside {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "not a scratch directory",
        ));
    }
    fs::remove_dir_all(dir)
}

/// Writes the content carried by each attachment into `dir`, under its bare file name.
fn write_attachments(dir: &Path, attachments: &[Attachment]) -> io::Result<()> {
    if attachments.is_empty() {
        return Ok(());
    }
    let dir = dir.join(ATTACHMENT_DIR);
    create_private_dir(&dir)?;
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

/// Creates a session's directory (owner only) and copies the spawn attachments into it. Call after
/// the session is recorded, so the orphan purge never sees an unowned directory.
pub(crate) fn create_scratch_dir(dir: &Path, attachments: &[Attachment]) -> io::Result<()> {
    create_private_dir(dir)?;
    write_attachments(dir, attachments)
}

/// Whether `event` carries what a scratch session said or did.
pub(crate) fn is_scratch_content(state: &State, event: &Event) -> bool {
    let session = match event {
        Event::UserPrompt { session, .. }
        | Event::PromptDelivered { session, .. }
        | Event::TurnLost { session }
        | Event::Output { session, .. }
        | Event::OutputAppend { session, .. }
        | Event::ToolCall { session, .. }
        | Event::CheckpointUpdated { session, .. }
        | Event::QueueChanged { session, .. }
        | Event::PermissionResolved { session, .. }
        | Event::QuestionResolved { session, .. }
        | Event::SessionTitle { session, .. }
        | Event::PromptSuggestion { session, .. } => session,
        Event::PermissionRequested { request } => &request.session,
        Event::QuestionRequested { question } => &question.session,
        _ => return false,
    };
    state.sessions.get(session).is_some_and(|s| s.scratch)
}

/// A copy of `state` fit for the event log: without the content of scratch sessions.
pub(crate) fn loggable(state: &State) -> State {
    let mut state = state.clone();
    // They describe this run only: a later daemon may well open the port.
    state.listener_warnings.clear();
    let scratch: Vec<String> = state
        .sessions
        .values()
        .filter(|s| s.scratch)
        .map(|s| s.id.clone())
        .collect();
    for sid in &scratch {
        if let Some(s) = state.sessions.get_mut(sid) {
            s.title = None;
            s.prompt_suggestion = None;
        }
        state.remove_transcript(sid);
        state.checkpoints.remove(sid);
        state.queues.remove(sid);
        state.pending_prompts.remove(sid);
        state.pending_permissions.retain(|_, p| &p.session != sid);
        state.pending_questions.retain(|_, q| &q.session != sid);
    }
    state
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

    /// Whether `dir` lies under the scratch root, so a session working there is a scratch one.
    pub(crate) fn is_scratch_path(&self, dir: &Path) -> bool {
        self.scratch_root()
            .is_some_and(|root| dir.starts_with(root))
    }

    /// Directory of scratch session `id`.
    pub(crate) fn scratch_dir(&self, id: &str) -> Result<PathBuf, String> {
        self.scratch_root()
            .map(|root| root.join(id))
            .ok_or_else(|| tr!("此 daemon 無法建立 scratch session"))
    }

    /// Claims a place for scratch session `id` under the limits, for a spawn or a resume.
    pub(crate) fn reserve_scratch(self: &Arc<Self>, id: &str) -> Result<ScratchSlot, String> {
        let Some(root) = self.scratch_root() else {
            return Err(tr!("此 daemon 無法建立 scratch session"));
        };
        let cfg = self.xhost_config().cross_host;
        let used = dir_size(&root).map_err(|e| tr!("無法檢查 scratch 目錄：{e}", e = e))?;
        let max_mb = cfg.scratch_max_mb();
        if used >= max_mb.saturating_mul(MB) {
            return Err(over_size_message(used, max_mb));
        }
        // Counted and claimed under one lock, so concurrent spawns cannot all pass.
        let mut reserved = lock(&self.scratch_reserved);
        let mut running: HashSet<String> = {
            let inner = lock(&self.inner);
            inner
                .state
                .sessions
                .values()
                .filter(|s| s.scratch && s.status.is_live() && !inner.is_dormant(s))
                .map(|s| s.id.clone())
                .collect()
        };
        running.extend(reserved.iter().cloned());
        // A session being resumed does not count against itself.
        running.remove(id);
        let max_sessions = cfg.scratch_max_sessions();
        if running.len() >= max_sessions {
            return Err(tr!(
                "scratch session 已達上限 scratch_max_sessions：{live} 個執行中 (上限 {max})",
                live = running.len(),
                max = max_sessions
            ));
        }
        reserved.insert(id.to_string());
        Ok(ScratchSlot {
            shared: Arc::clone(self),
            id: id.to_string(),
        })
    }

    /// Whether another session works in `session`'s directory, or will once its quota resets.
    fn has_live_sharer(&self, session: &Session) -> bool {
        lock(&self.inner).state.sessions.values().any(|s| {
            s.id != session.id
                && s.cwd == session.cwd
                && (s.status.is_live() || s.quota_wait.is_some())
        })
    }

    /// Once nothing runs in a removed scratch session's directory, deletes it together with the
    /// ended sessions (handoffs, children) that shared it.
    pub(crate) fn discard_scratch(&self, session: &Session) {
        if !session.scratch || self.has_live_sharer(session) {
            return;
        }
        let Some(root) = self.scratch_root() else {
            return;
        };
        let sharers: Vec<String> = lock(&self.inner)
            .state
            .sessions
            .values()
            .filter(|s| s.id != session.id && s.scratch && s.cwd == session.cwd)
            .map(|s| s.id.clone())
            .collect();
        for sid in sharers {
            self.remove_session_record(&sid);
        }
        if let Err(e) = remove_scratch_dir(&root, Path::new(&session.cwd)) {
            tracing::warn!("無法刪除 scratch 目錄 {}：{e}", session.cwd);
        }
    }

    /// Removes a stopped scratch session together with its transcript and directory.
    /// Returns `false` when `sid` is not a scratch session.
    pub(crate) fn drop_scratch_session(&self, sid: &SessionId) -> bool {
        let session = lock(&self.inner).state.sessions.get(sid).cloned();
        let Some(session) = session.filter(|s| s.scratch) else {
            return false;
        };
        // The relay origin is kept, so a peer's later `rm` still finds the session gone.
        self.remove_session_record(&session.id);
        self.discard_scratch(&session);
        true
    }

    /// `kill` on a scratch session whose agent already exited: there is nothing to stop, only to
    /// clean up. Returns `false` for live or non-scratch sessions.
    pub(crate) fn drop_ended_scratch(&self, session: &str) -> bool {
        let sid = self.resolve_session(session);
        // Held across the check and the removal, so a resume cannot slip in between.
        let reserved = lock(&self.scratch_reserved);
        let ended = lock(&self.inner)
            .state
            .sessions
            .get(&sid)
            .filter(|s| s.scratch && !s.status.is_live())
            .cloned();
        let Some(ended) = ended.filter(|_| !reserved.contains(&sid)) else {
            return false;
        };
        self.remove_session_record(&ended.id);
        drop(reserved);
        self.discard_scratch(&ended);
        true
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
        let in_use: HashSet<PathBuf> = lock(&self.inner)
            .state
            .sessions
            .values()
            .map(|s| PathBuf::from(&s.cwd))
            .collect();
        for dir in dirs.iter().filter(|d| !in_use.contains(*d)) {
            if let Err(e) = remove_scratch_dir(&root, dir) {
                tracing::warn!("無法刪除孤立的 scratch 目錄 {}：{e}", dir.display());
            }
        }
    }

    /// Periodic cleanup: expired sessions, orphan directories and the disk-usage warning.
    pub(crate) fn sweep_scratch(&self) {
        let Some(root) = self.scratch_root() else {
            return;
        };
        let cfg = self.xhost_config().cross_host;
        let ttl_ms = cfg.scratch_ttl_hours().saturating_mul(HOUR_MS);
        let now = now_millis();
        let scratch: Vec<Session> = lock(&self.inner)
            .state
            .sessions
            .values()
            .filter(|s| s.scratch)
            .cloned()
            .collect();
        let (live, ended): (Vec<&Session>, Vec<&Session>) =
            scratch.iter().partition(|s| s.status.is_live());
        for session in ended {
            // A record whose directory is still worked in stays, e.g. the source of a handoff.
            let is_expired = now.saturating_sub(session.ended_or_created_ms()) >= ttl_ms
                && session.quota_wait.is_none()
                && !self.has_live_sharer(session);
            if is_expired {
                self.drop_ended_scratch(&session.id);
            }
        }
        self.purge_orphan_scratch();
        let max_mb = cfg.scratch_max_mb();
        let used = match dir_size(&root) {
            Ok(used) => used,
            Err(e) => {
                tracing::warn!("無法檢查 scratch 目錄 {}：{e}", root.display());
                return;
            }
        };
        if used < max_mb.saturating_mul(MB) {
            return;
        }
        let note = over_size_message(used, max_mb);
        for session in live {
            if session.status_note.as_deref() != Some(note.as_str()) {
                self.emit(Event::SessionNote {
                    session: session.id.clone(),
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
        create_scratch_dir(&inner, &files).unwrap();
        let files = inner.join(ATTACHMENT_DIR);
        assert_eq!(fs::read_to_string(files.join("escape.txt")).unwrap(), "hi");
        assert_eq!(fs::read(files.join("pic.png")).unwrap(), [1, 2, 3]);
        assert!(!inner.join("escape.txt").exists());
        assert_eq!(dir_size(&dir).unwrap(), 5);
        assert!(
            dir_size(&files.join("escape.txt")).is_err(),
            "not silently empty"
        );
    }
}
