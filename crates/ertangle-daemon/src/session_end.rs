//! What happens to the task board when a session ends: blocks or releases its tasks and tells the creator why.

use std::path::Path;
use std::sync::Arc;

use ertangle_core::{
    format_remaining, now_millis, Event, MsgKind, Session, Target, Task, TaskStatus,
};

use crate::git::{git_output, session_repo};
use crate::{lock, Shared};

/// Longest slice of an adapter's rate-limit text quoted in a notice.
const LIMIT_TEXT_CHARS: usize = 120;

fn agent_and_model(s: &Session) -> String {
    format!(
        "{} model={}",
        s.kind.id(),
        s.model.as_deref().unwrap_or("default")
    )
}

/// The quota window that stopped `s` (with its reset time), or `None` when no window is near its limit.
fn quota_window_hit(state: &ertangle_core::State, s: &Session, now: u64) -> Option<String> {
    let quota = state.quotas.get(s.kind.id())?;
    let window = quota
        .live_windows_for(s.model.as_deref(), now)
        .max_by(|a, b| a.used_percent.total_cmp(&b.used_percent))
        .filter(|w| quota.reached || w.used_percent >= crate::quota_watch::DEFAULT_WARN_PERCENT)?;
    let reset = window
        .resets_at_ms
        .map(|r| format!(", resets {}", format_remaining(r.saturating_sub(now))))
        .unwrap_or_default();
    Some(format!(
        "{} {:.0}%{reset}",
        window.name, window.used_percent
    ))
}

/// `limited: <kind> model=<model>, <limit hit>` for a session stopped by a budget, quota or rate limit.
fn limit_reason(state: &ertangle_core::State, s: &Session, detail: &str, now: u64) -> String {
    let hit = if s.over_budget {
        "budget".to_string()
    } else {
        quota_window_hit(state, s, now).unwrap_or_else(|| {
            let text: String = detail
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(LIMIT_TEXT_CHARS)
                .collect();
            if text.is_empty() {
                "rate limit".to_string()
            } else {
                text
            }
        })
    };
    format!("limited: {}, {hit}", agent_and_model(s))
}

impl Shared {
    /// Whether `s` hit its limit before producing anything: no commit on its worktree branch,
    /// or (without a branch, or when git cannot tell) no completed turn.
    fn stopped_early(&self, s: &Session) -> bool {
        if let Some(branch) = s.branch.as_deref() {
            let repo = session_repo(&self.default_cwd(), s);
            if let Some(ahead) = commits_ahead(&repo, branch) {
                return ahead == 0;
            }
        }
        !lock(&self.inner).turn_completed.contains(&s.id)
    }

    /// Flips open `Doing` tasks assigned to an ended session to `Blocked` and notifies each task's creator (or its handoff successor).
    pub(crate) fn block_tasks_for_ended_session(self: &Arc<Self>, sid: &str, reason: &str) {
        let reason = {
            let inner = lock(&self.inner);
            match inner.state.sessions.get(sid) {
                Some(s) if s.over_budget => {
                    format!(
                        "{reason}: {}",
                        limit_reason(&inner.state, s, "", now_millis())
                    )
                }
                _ => reason.to_string(),
            }
        };
        self.end_session_tasks(sid, &format!("ended ({reason})"), false);
    }

    /// Like [`Self::block_tasks_for_ended_session`] for a session that hit a limit; `detail` is the
    /// adapter's rate-limit text. A session that stopped early was a bad pick, so its tasks go back to
    /// `todo` unassigned.
    pub(crate) fn block_tasks_for_limited_session(self: &Arc<Self>, sid: &str, detail: &str) {
        let (session, reason) = {
            let inner = lock(&self.inner);
            let Some(s) = inner.state.sessions.get(sid) else {
                return;
            };
            (
                s.clone(),
                limit_reason(&inner.state, s, detail, now_millis()),
            )
        };
        // Runs git, so the state lock must not be held.
        let early = self.stopped_early(&session);
        self.end_session_tasks(sid, &format!("ended ({reason})"), early);
    }

    /// Flips `Doing` tasks of a session that was stopped at its limit (but still lives) to `Blocked`.
    /// Returns whether another session was told.
    pub(crate) fn block_tasks_stopped_at_limit(self: &Arc<Self>, sid: &str, what: &str) -> bool {
        self.end_session_tasks(sid, what, false)
    }

    /// `what` completes "assignee <label> …" in the notice. Returns whether a creator was told.
    fn end_session_tasks(self: &Arc<Self>, sid: &str, what: &str, release: bool) -> bool {
        let (label, notifications) = {
            let mut inner = lock(&self.inner);
            if inner.handing_off.contains(sid)
                || inner
                    .state
                    .sessions
                    .get(sid)
                    // A waiting session goes on with its tasks after the quota resets.
                    .is_some_and(|s| s.quota_wait.is_some())
                || inner
                    .state
                    .sessions
                    .get(sid)
                    .is_some_and(|s| s.handed_off_to.is_some())
            {
                return false;
            }
            let label = inner
                .state
                .sessions
                .get(sid)
                .map_or_else(|| sid.to_string(), |s| s.label.clone());
            let open: Vec<Task> = inner
                .state
                .tasks
                .values()
                .filter(|t| {
                    t.assignee.as_deref() == Some(sid)
                        && (t.status == TaskStatus::Doing
                            || (release && t.status == TaskStatus::Todo))
                })
                .cloned()
                .collect();
            if open.is_empty() {
                return false;
            }
            let now = now_millis();
            let mut notifications = Vec::new();
            for mut task in open {
                if release {
                    task.status = TaskStatus::Todo;
                    task.assignee = None;
                } else {
                    task.status = TaskStatus::Blocked;
                }
                task.updated_ms = now;
                if let Some(creator) = task.created_by.clone() {
                    if creator != sid {
                        notifications.push((task.id.clone(), creator));
                    }
                }
                self.emit_locked(&mut inner, Event::TaskChanged { task });
            }
            (label, notifications)
        };
        let released = if release {
            "; task returned to todo, unassigned"
        } else {
            ""
        };
        let told = !notifications.is_empty();
        for (task_id, creator) in notifications {
            let body = format!("TASK_BLOCKED {task_id} assignee {label} {what}{released}");
            // Notify task creator (deliver_message follows handed_off_to chains); ignore delivery errors.
            let _ = self.deliver_message(
                Some(sid.to_string()),
                Target::Direct(creator),
                MsgKind::Chat,
                body,
                None,
            );
        }
        told
    }
}

/// Commits on `branch` that the main checkout's `HEAD` does not have; `None` when git cannot tell.
fn commits_ahead(repo: &Path, branch: &str) -> Option<u64> {
    let range = format!("HEAD..{branch}");
    let out = git_output(repo, &["rev-list", "--count", &range]).ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}
