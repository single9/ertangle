//! Resumes sessions that ran out of quota once it resets. A waiting session is marked in state
//! ([`ertangle_core::Session::quota_wait`]); it has no agent process and keeps its tasks and prompts.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Local, TimeZone};
use ertangle_core::{
    Event, MsgKind, PendingPrompt, ResumeEta, Session, SessionId, State, Target, TaskId, TaskStatus,
};
use ertangle_protocol::Frame;
use tr::tr;

use crate::config::Config;
use crate::handlers;
use crate::{config_dir, lock, QueuedPrompt, Shared, MAX_QUEUE_LEN};

/// Resumes that may hit the limit again, without finishing a turn, before the daemon gives up.
pub(crate) const MAX_QUOTA_RESUMES: u32 = 3;

/// A wait ending further away than this is reported, so the work can be moved elsewhere.
const LONG_WAIT_MS: u64 = 6 * 60 * 60 * 1000;

/// Prompt of the daemon's resume (in English to save tokens).
pub(crate) const QUOTA_RESUME_PROMPT: &str = "Your agent quota ran out and interrupted your turn; it has reset now. Your work so far is intact in your working directory. Recover context with `git status` / `git diff` instead of re-exploring the repository, check `ertangle_inbox` for messages that arrived meanwhile, then continue the task you were working on and report as instructed.";

/// Whether a session hitting its limit may wait, going by its own record and the setting.
fn may_wait(s: &Session, is_enabled: bool) -> bool {
    is_enabled && s.native_id.is_some() && !s.over_budget && s.quota_resumes < MAX_QUOTA_RESUMES
}

/// How many ancestors `session` has, so parents are resumed before their children.
fn depth(state: &State, session: &Session) -> usize {
    let mut seen = HashSet::new();
    let mut current = session;
    while let Some(parent) = current
        .parent
        .as_deref()
        .and_then(|p| state.sessions.get(p))
    {
        if !seen.insert(&parent.id) {
            break;
        }
        current = parent;
    }
    seen.len()
}

/// The due sessions to resume in this pass: at most one per agent, shallowest first.
fn pick_due(state: &State, now_ms: u64) -> Vec<SessionId> {
    let mut picked: BTreeMap<&str, (usize, u64, &SessionId)> = BTreeMap::new();
    for s in state.sessions.values() {
        let agent = s.kind.id();
        let Some(eta) = s.quota_resume_eta(state.quotas.get(agent), now_ms) else {
            continue;
        };
        if eta.at_ms > now_ms {
            continue;
        }
        let since = s.quota_wait.as_ref().map_or(0, |w| w.since_ms);
        let key = (depth(state, s), since, &s.id);
        picked
            .entry(agent)
            .and_modify(|best| *best = (*best).min(key))
            .or_insert(key);
    }
    picked.into_values().map(|(_, _, id)| id.clone()).collect()
}

/// `HH:MM`, with the date when `is_dated` or it is not today.
fn clock<Tz: TimeZone>(at: &DateTime<Tz>, now: &DateTime<Tz>, is_dated: bool) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let format = if !is_dated && at.date_naive() == now.date_naive() {
        "%H:%M"
    } else {
        "%m/%d %H:%M"
    };
    at.format(format).to_string()
}

fn is_long(eta: ResumeEta, now_ms: u64) -> bool {
    eta.is_reset_known && eta.at_ms.saturating_sub(now_ms) > LONG_WAIT_MS
}

fn local_time(at_ms: u64, now_ms: u64, is_dated: bool) -> Option<String> {
    let local = |ms: u64| {
        let ms = i64::try_from(ms).ok()?;
        Local.timestamp_millis_opt(ms).single()
    };
    Some(clock(&local(at_ms)?, &local(now_ms)?, is_dated))
}

fn wait_note(eta: ResumeEta, now_ms: u64) -> Option<String> {
    let time = local_time(eta.at_ms, now_ms, is_long(eta, now_ms))?;
    Some(if eta.is_reset_known {
        tr!("額度用完，預計 {time} 自動接續", time = time)
    } else {
        tr!("額度用完，{time} 再試", time = time)
    })
}

impl Shared {
    fn wait_enabled(&self, s: &Session) -> bool {
        Config::load(&config_dir(), std::path::Path::new(&s.cwd))
            .agent_spawn
            .resume_after_quota()
    }

    fn session_record(&self, sid: &str) -> Option<Session> {
        lock(&self.inner).state.sessions.get(sid).cloned()
    }

    fn is_waiting_for_quota(&self, sid: &str) -> bool {
        lock(&self.inner)
            .state
            .sessions
            .get(sid)
            .is_some_and(|s| s.quota_wait.is_some())
    }

    /// Whether a session hitting its limit now should wait for the reset.
    pub(crate) fn should_wait_for_quota(&self, sid: &str) -> bool {
        let Some(s) = self.session_record(sid) else {
            return false;
        };
        may_wait(&s, self.wait_enabled(&s)) && self.auto_handoff_target(&s).is_none()
    }

    /// Whether `event` reports on the process that was stopped when the wait began.
    pub(crate) fn is_from_stopped_agent(&self, sid: &str, event: &Event) -> bool {
        matches!(
            event,
            Event::SessionStatus { .. }
                | Event::SessionExited { .. }
                | Event::SessionLimited { .. }
                | Event::SessionNote { .. }
        ) && self.is_waiting_for_quota(sid)
    }

    /// Stops the agent of a session that just started waiting.
    pub(crate) fn enter_quota_wait(self: &Arc<Self>, sid: &SessionId) {
        let entry = lock(&self.inner).sessions.remove(sid);
        if let Some(entry) = entry {
            // Ignore kill error: the process may already be gone.
            let _ = entry.ctl.kill();
        }
        let now = ertangle_core::now_millis();
        self.refresh_quota_note(sid, now);
        self.report_long_wait(sid, now);
    }

    /// Reports a wait that turns out to be long, once: blocks the `doing` tasks and tells the
    /// parent, so the work can be reassigned meanwhile.
    fn report_long_wait(self: &Arc<Self>, sid: &str, now_ms: u64) {
        let (until_ms, until, parent, tasks) = {
            let mut inner = lock(&self.inner);
            let Some(s) = inner.state.sessions.get(sid) else {
                return;
            };
            if s.quota_wait
                .as_ref()
                .is_none_or(|w| w.long_until_ms.is_some())
            {
                return;
            }
            let quota = inner.state.quotas.get(s.kind.id());
            let Some(eta) = s
                .quota_resume_eta(quota, now_ms)
                .filter(|eta| is_long(*eta, now_ms))
            else {
                return;
            };
            let Some(until) = local_time(eta.at_ms, now_ms, true) else {
                return;
            };
            let parent = s.parent.clone();
            let tasks: Vec<_> = inner
                .state
                .tasks
                .values()
                .filter(|t| t.assignee.as_deref() == Some(sid) && t.status == TaskStatus::Doing)
                .cloned()
                .collect();
            let ids: Vec<TaskId> = tasks.iter().map(|t| t.id.clone()).collect();
            self.emit_locked(
                &mut inner,
                Event::QuotaWaitLong {
                    session: sid.to_string(),
                    until_ms: eta.at_ms,
                    until: until.clone(),
                    tasks: ids,
                },
            );
            for mut task in tasks.clone() {
                task.status = TaskStatus::Blocked;
                task.updated_ms = now_ms;
                self.emit_locked(&mut inner, Event::TaskChanged { task });
            }
            (eta.at_ms, until, parent, tasks)
        };
        tracing::info!(session = sid, until_ms, "long quota wait");
        for task in tasks {
            let Some(to) = parent.clone().or(task.created_by) else {
                continue;
            };
            if to == sid || to == "human" {
                continue;
            }
            // Ignore delivery failure (e.g. the parent is gone).
            let _ = self.deliver_message(
                Some(sid.to_string()),
                Target::Direct(to),
                MsgKind::Chat,
                format!("TASK_BLOCKED {} quota until {until}", task.id),
                None,
            );
        }
    }

    /// Returns the tasks blocked for a long wait to `doing`, unless they moved on meanwhile.
    pub(crate) fn unblock_quota_tasks(&self, sid: &str) {
        let mut inner = lock(&self.inner);
        let Some(ids) = inner
            .state
            .sessions
            .get(sid)
            .and_then(|s| s.quota_wait.as_ref())
            .map(|w| w.blocked_tasks.clone())
        else {
            return;
        };
        for id in ids {
            let Some(mut task) = inner.state.tasks.get(&id).cloned() else {
                continue;
            };
            if task.status != TaskStatus::Blocked || task.assignee.as_deref() != Some(sid) {
                continue;
            }
            task.status = TaskStatus::Doing;
            task.updated_ms = ertangle_core::now_millis();
            self.emit_locked(&mut inner, Event::TaskChanged { task });
        }
    }

    /// Writes the expected resume time into the session note, when it changed.
    pub(crate) fn refresh_quota_note(&self, sid: &str, now_ms: u64) {
        let note = {
            let inner = lock(&self.inner);
            let Some(s) = inner.state.sessions.get(sid) else {
                return;
            };
            s.quota_resume_eta(inner.state.quotas.get(s.kind.id()), now_ms)
                // A due session keeps the note it has until it is resumed.
                .filter(|eta| eta.at_ms > now_ms)
                .and_then(|eta| wait_note(eta, now_ms))
                .filter(|note| s.status_note.as_deref() != Some(note.as_str()))
        };
        if let Some(note) = note {
            self.emit(Event::SessionNote {
                session: sid.to_string(),
                note,
            });
        }
    }

    /// Says why a limit no longer leads to a wait after repeated resumes.
    pub(crate) fn note_resume_gave_up(&self, sid: &str) {
        let gave_up = self
            .session_record(sid)
            .is_some_and(|s| s.quota_resumes >= MAX_QUOTA_RESUMES);
        if gave_up {
            self.emit(Event::SessionNote {
                session: sid.to_string(),
                note: tr!(
                    "額度用完，已自動接續 {n} 次仍失敗；請手動 :resume",
                    n = MAX_QUOTA_RESUMES
                ),
            });
        }
    }

    /// Ends a wait without resuming: files the pending prompts, drops the queue and blocks the
    /// tasks as for any ended session. Returns whether the session was waiting.
    pub(crate) fn end_quota_wait(self: &Arc<Self>, sid: &str) -> bool {
        if !self.is_waiting_for_quota(sid) {
            return false;
        }
        let sid = sid.to_string();
        self.unblock_quota_tasks(&sid);
        self.emit(Event::QuotaWaitDropped {
            session: sid.clone(),
        });
        self.emit(Event::SessionNote {
            session: sid.clone(),
            note: tr!("額度用完，已取消自動接續"),
        });
        lock(&self.inner).pending_nudge.remove(&sid);
        self.clear_queue_for_ended(&sid, false);
        self.block_tasks_for_ended_session(&sid, "limited");
        handlers::review::on_reviewer_ended(self, &sid, "limited");
        true
    }

    /// Ends the wait ahead of a resume and returns the prompts the old process never took.
    pub(crate) fn take_quota_wait(&self, sid: &str, auto: bool) -> Option<Vec<PendingPrompt>> {
        let (waiting, resumes, pending) = {
            let inner = lock(&self.inner);
            let s = inner.state.sessions.get(sid)?;
            let pending = inner.state.pending_prompts.get(sid).cloned();
            (s.quota_wait.is_some(), s.quota_resumes, pending)
        };
        if !waiting && resumes == 0 {
            return None;
        }
        self.unblock_quota_tasks(sid);
        self.emit(Event::QuotaWaitResumed {
            session: sid.to_string(),
            auto,
        });
        waiting.then(|| pending.unwrap_or_default())
    }

    /// Puts back what [`Self::take_quota_wait`] took, after the resume failed.
    pub(crate) fn restore_quota_wait(&self, sid: &str, taken: Option<Vec<PendingPrompt>>) {
        let Some(pending) = taken else {
            return;
        };
        self.emit(Event::QuotaWaitStarted {
            session: sid.to_string(),
        });
        for p in pending {
            self.emit(Event::UserPrompt {
                session: sid.to_string(),
                text: p.text,
                from: p.from,
                pending: true,
            });
        }
    }

    /// Queues the undelivered prompts ahead of what was queued after them.
    pub(crate) fn requeue_prompts(
        self: &Arc<Self>,
        sid: &SessionId,
        taken: Option<Vec<PendingPrompt>>,
    ) {
        let Some(pending) = taken else {
            return;
        };
        let items: Vec<String> = {
            let mut inner = lock(&self.inner);
            let queue = inner.queues.entry(sid.clone()).or_default();
            for p in pending.into_iter().rev() {
                queue.push_front(QueuedPrompt {
                    text: p.text.clone(),
                    attachments: Vec::new(),
                    raw_text: p.text,
                });
            }
            queue.iter().map(|p| p.raw_text.clone()).collect()
        };
        if items.is_empty() {
            return;
        }
        self.emit(Event::QueueChanged {
            session: sid.clone(),
            items,
        });
        // A resume without a prompt leaves the session idle, with no turn end to send them.
        self.flush_queue_if_idle(sid);
    }

    /// Holds a prompt for a waiting session. `None` when it is not waiting.
    pub(crate) fn queue_for_waiting(
        &self,
        sid: &str,
        text: &str,
        attachments: &[ertangle_core::Attachment],
    ) -> Option<Frame> {
        if !self.is_waiting_for_quota(sid) {
            return None;
        }
        let items: Vec<String> = {
            let mut inner = lock(&self.inner);
            let queue = inner.queues.entry(sid.to_string()).or_default();
            if queue.len() >= MAX_QUEUE_LEN {
                return Some(Frame::error(tr!(
                    "排隊已滿 (上限 {max} 則)",
                    max = MAX_QUEUE_LEN
                )));
            }
            queue.push_back(QueuedPrompt {
                text: text.to_string(),
                attachments: attachments.to_vec(),
                raw_text: text.to_string(),
            });
            queue.iter().map(|p| p.raw_text.clone()).collect()
        };
        self.emit(Event::QueueChanged {
            session: sid.to_string(),
            items,
        });
        Some(Frame::ok_note(tr!("已排入佇列，額度重置並接續後送出")))
    }

    /// One pass: ends waits that no longer apply, refreshes the notes and resumes what is due.
    pub(crate) fn run_quota_resumes(self: &Arc<Self>, now_ms: u64) {
        let waiting: Vec<Session> = lock(&self.inner)
            .state
            .sessions
            .values()
            .filter(|s| s.quota_wait.is_some())
            .cloned()
            .collect();
        if waiting.is_empty() {
            return;
        }
        for s in &waiting {
            if !self.wait_enabled(s) || s.native_id.is_none() || self.still_over_limit(&s.id) {
                self.end_quota_wait(&s.id);
            } else {
                self.refresh_quota_note(&s.id, now_ms);
                self.report_long_wait(&s.id, now_ms);
            }
        }
        let due = pick_due(&lock(&self.inner).state, now_ms);
        for sid in due {
            self.resume_after_quota(&sid);
        }
    }

    fn resume_after_quota(self: &Arc<Self>, sid: &str) {
        let _guard = lock(&self.resume_lock);
        // Killed, removed or resumed by hand since the pass looked.
        if !self.is_waiting_for_quota(sid) {
            return;
        }
        let resumed = handlers::session::resume_session_as(
            self,
            sid,
            Some(QUOTA_RESUME_PROMPT.to_string()),
            Some(ertangle_core::PROMPT_FROM_ERTANGLE.to_string()),
            true,
        );
        if let Err(e) = resumed {
            self.end_quota_wait(sid);
            self.emit(Event::SessionNote {
                session: sid.to_string(),
                note: tr!("額度重置後自動接續失敗：{e}", e = e),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_waits_only_when_it_can_be_resumed() {
        let mut s = crate::tests::restart_session("w1", ertangle_core::SessionStatus::Busy);
        s.native_id = Some("native".into());
        assert!(may_wait(&s, true));
        assert!(!may_wait(&s, false), "setting off");
        s.quota_resumes = MAX_QUOTA_RESUMES;
        assert!(!may_wait(&s, true), "gave up");
        s.quota_resumes = 0;
        s.over_budget = true;
        assert!(!may_wait(&s, true), "over budget");
        s.over_budget = false;
        s.native_id = None;
        assert!(!may_wait(&s, true), "no conversation");
    }

    #[test]
    fn the_time_shows_its_date_only_when_not_today() {
        let at = |s: &str| DateTime::parse_from_rfc3339(s).expect("time");
        let now = at("2026-01-02T03:00:00+00:00");
        let today = at("2026-01-02T05:00:00+00:00");
        assert_eq!(clock(&today, &now, false), "05:00");
        assert_eq!(clock(&today, &now, true), "01/02 05:00");
        let tomorrow = at("2026-01-03T05:00:00+00:00");
        assert_eq!(clock(&tomorrow, &now, false), "01/03 05:00");
    }
}
