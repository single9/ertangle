//! Resumes sessions that ran out of quota once it resets. A waiting session is marked in state
//! ([`ertangle_core::Session::quota_wait`]); it has no agent process and keeps its tasks and prompts.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use ertangle_core::{
    format_remaining, Event, MsgKind, PendingPrompt, ResumeEta, ResumeKind, Session, SessionId,
    State, Target, Task, TaskStatus,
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

/// Retries without a known reset stop this long after the first of them.
const GIVE_UP_MS: u64 = 24 * 60 * 60 * 1000;

/// Prompt of the daemon's resume (in English to save tokens).
pub(crate) const QUOTA_RESUME_PROMPT: &str = "Your agent quota ran out and interrupted your turn; it has reset now. Your work so far is intact in your working directory. Recover context with `git status` / `git diff` instead of re-exploring the repository, check `ertangle_inbox` for messages that arrived meanwhile, then continue the task you were working on and report as instructed.";

fn wait_enabled_in(config_dir: &Path, s: &Session) -> bool {
    Config::load(config_dir, Path::new(&s.cwd))
        .agent_spawn
        .resume_after_quota()
}

/// Whether a session hitting its limit may wait, going by its own record and the setting.
fn may_wait(s: &Session, is_enabled: bool) -> bool {
    let failures = s.quota_streak.map_or(0, |streak| streak.failures);
    is_enabled && s.native_id.is_some() && !s.over_budget && failures < MAX_QUOTA_RESUMES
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

fn is_long(eta: ResumeEta, now_ms: u64) -> bool {
    eta.is_reset_known && eta.at_ms.saturating_sub(now_ms) > LONG_WAIT_MS
}

/// `YYYY-MM-DDTHH:MM:SSZ`, for agents on any host.
fn utc_rfc3339(ms: u64) -> String {
    let secs = ms / 1000;
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Howard Hinnant's civil-from-days, counting the year from March.
    let z = days.saturating_add(719_468);
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// What a long wait turned out to affect.
struct LongWait {
    until_ms: u64,
    parent: Option<SessionId>,
    tasks: Vec<Task>,
}

impl Shared {
    fn session_record(&self, sid: &str) -> Option<Session> {
        lock(&self.inner).state.sessions.get(sid).cloned()
    }

    pub(crate) fn is_waiting_for_quota(&self, sid: &str) -> bool {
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
        may_wait(&s, wait_enabled_in(&config_dir(), &s)) && self.auto_handoff_target(&s).is_none()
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
        self.persist_queue(sid);
        self.note_waiting(sid);
        self.report_long_wait(sid, ertangle_core::now_millis());
    }

    /// Reports a wait that turns out to be long, once: blocks the `doing` tasks and tells the
    /// parent, so the work can be reassigned meanwhile.
    fn report_long_wait(self: &Arc<Self>, sid: &str, now_ms: u64) {
        let Some(wait) = self.block_for_long_wait(sid, now_ms) else {
            return;
        };
        self.tell_long_wait(sid, wait, now_ms);
    }

    /// Marks the wait as long and blocks its tasks, if it is long and was not marked yet.
    fn block_for_long_wait(&self, sid: &str, now_ms: u64) -> Option<LongWait> {
        let mut inner = lock(&self.inner);
        let s = inner.state.sessions.get(sid)?;
        if s.quota_wait.as_ref()?.long_until_ms.is_some() {
            return None;
        }
        let quota = inner.state.quotas.get(s.kind.id());
        let eta = s
            .quota_resume_eta(quota, now_ms)
            .filter(|eta| is_long(*eta, now_ms))?;
        let parent = s.parent.clone();
        let tasks: Vec<Task> = inner
            .state
            .tasks
            .values()
            .filter(|t| t.assignee.as_deref() == Some(sid) && t.status == TaskStatus::Doing)
            .cloned()
            .collect();
        self.emit_locked(
            &mut inner,
            Event::QuotaWaitLong {
                session: sid.to_string(),
                until_ms: eta.at_ms,
                tasks: tasks.iter().map(|t| t.id.clone()).collect(),
            },
        );
        for mut task in tasks.clone() {
            task.status = TaskStatus::Blocked;
            task.updated_ms = now_ms;
            self.emit_locked(&mut inner, Event::TaskChanged { task });
        }
        Some(LongWait {
            until_ms: eta.at_ms,
            parent,
            tasks,
        })
    }

    /// Sends one `TASK_BLOCKED` per task to the parent, or to the task's creator.
    fn tell_long_wait(self: &Arc<Self>, sid: &str, wait: LongWait, now_ms: u64) {
        let until = utc_rfc3339(wait.until_ms);
        let left = format_remaining(wait.until_ms.saturating_sub(now_ms));
        for task in wait.tasks {
            let Some(to) = wait.parent.clone().or(task.created_by) else {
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
                format!("TASK_BLOCKED {} quota until {until} (in {left})", task.id),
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

    /// Says in the session note that it waits. Clients work out the time from the session's data.
    fn note_waiting(&self, sid: &str) {
        self.emit(Event::SessionNote {
            session: sid.to_string(),
            note: tr!("額度用完，額度重置後自動接續 (resume_after_quota)"),
        });
    }

    /// Says why a limit no longer leads to a wait after repeated resumes.
    pub(crate) fn note_resume_gave_up(&self, sid: &str) {
        let gave_up = self
            .session_record(sid)
            .and_then(|s| s.quota_streak)
            .is_some_and(|streak| streak.failures >= MAX_QUOTA_RESUMES);
        if gave_up {
            self.emit(Event::SessionNote {
                session: sid.to_string(),
                note: tr!(
                    "額度用完，已自動接續 {n} 次仍失敗。請手動 :resume (resume_after_quota)",
                    n = MAX_QUOTA_RESUMES
                ),
            });
        }
    }

    /// Ends a wait without resuming: files the pending prompts, drops the queue and blocks the
    /// tasks as for any ended session, then says `note`. Returns whether the session was waiting.
    pub(crate) fn end_quota_wait(self: &Arc<Self>, sid: &str, note: String) -> bool {
        let sid = sid.to_string();
        {
            // Decided and done under the resume lock: a resume cannot come in between.
            let _guard = lock(&self.resume_lock);
            if !self.is_waiting_for_quota(&sid) {
                return false;
            }
            self.unblock_quota_tasks(&sid);
            self.file_waiting_queue(&sid);
            self.emit(Event::QuotaWaitDropped {
                session: sid.clone(),
            });
            self.emit(Event::SessionNote {
                session: sid.clone(),
                note,
            });
            lock(&self.inner).pending_nudge.remove(&sid);
            self.block_tasks_for_ended_session(&sid, "limited");
        }
        handlers::review::on_reviewer_ended(self, &sid, "limited");
        true
    }

    /// Writes the queue of a waiting session to its transcript, as it will not be sent.
    pub(crate) fn file_waiting_queue(&self, sid: &str) {
        if !self.is_waiting_for_quota(sid) {
            return;
        }
        let queued: Vec<(String, Option<String>, Option<u64>)> = lock(&self.inner)
            .queues
            .get(sid)
            .map(|q| {
                q.iter()
                    .map(|p| (p.raw_text.clone(), p.from.clone(), p.sent_ms))
                    .collect()
            })
            .unwrap_or_default();
        for (text, from, sent_ms) in queued {
            self.emit(Event::UserPrompt {
                session: sid.to_string(),
                text,
                from,
                pending: true,
                sent_ms,
                shell: false,
            });
        }
        self.clear_queue_for_ended(&sid.to_string(), true);
    }

    /// Ends the wait ahead of a resume and returns the prompts the old process never took.
    pub(crate) fn take_quota_wait(
        &self,
        sid: &str,
        kind: ResumeKind,
    ) -> Option<Vec<PendingPrompt>> {
        let (waiting, has_streak, pending) = {
            let inner = lock(&self.inner);
            let s = inner.state.sessions.get(sid)?;
            let pending = inner.state.pending_prompts.get(sid).cloned();
            (s.quota_wait.is_some(), s.quota_streak.is_some(), pending)
        };
        if !waiting && !has_streak {
            return None;
        }
        self.unblock_quota_tasks(sid);
        self.emit(Event::QuotaWaitResumed {
            session: sid.to_string(),
            by: kind,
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
                sent_ms: p.sent_ms,
                shell: false,
            });
        }
    }

    /// Queues the undelivered prompts ahead of what was queued after them, and sends the first
    /// when the resume left the session idle. Call it without `resume_lock`.
    pub(crate) fn deliver_resumed(self: &Arc<Self>, resumed: handlers::session::Resumed) -> String {
        let handlers::session::Resumed {
            sid,
            label,
            undelivered,
        } = resumed;
        let Some(pending) = undelivered else {
            return label;
        };
        let items: Vec<String> = {
            let mut inner = lock(&self.inner);
            let queue = inner.queues.entry(sid.clone()).or_default();
            for p in pending.into_iter().rev() {
                queue.push_front(QueuedPrompt {
                    sent_ms: p.sent_ms,
                    text: p.text.clone(),
                    from: p.from,
                    attachments: Vec::new(),
                    raw_text: p.text,
                });
            }
            queue.iter().map(|p| p.raw_text.clone()).collect()
        };
        if !items.is_empty() {
            self.emit(Event::QueueChanged {
                session: sid.clone(),
                items,
            });
            // A resume without a prompt leaves the session idle, with no turn end to send them.
            self.flush_queue_if_idle(&sid);
        }
        label
    }

    /// Moves queued prompts into the logged pending list, so they survive a daemon restart.
    /// Stops at the first with attachments, which are too large for the event log.
    fn persist_queue(&self, sid: &str) {
        let (moved, left) = {
            let mut inner = lock(&self.inner);
            let Some(queue) = inner.queues.get_mut(sid) else {
                return;
            };
            let count = queue
                .iter()
                .take_while(|p| p.attachments.is_empty())
                .count();
            let moved: Vec<QueuedPrompt> = queue.drain(..count).collect();
            let left: Vec<String> = queue.iter().map(|p| p.raw_text.clone()).collect();
            if left.is_empty() {
                inner.queues.remove(sid);
            }
            (moved, left)
        };
        if moved.is_empty() {
            return;
        }
        for p in moved {
            self.emit(Event::UserPrompt {
                session: sid.to_string(),
                text: p.raw_text,
                from: p.from,
                pending: true,
                sent_ms: p.sent_ms,
                shell: false,
            });
        }
        self.emit(Event::QueueChanged {
            session: sid.to_string(),
            items: left,
        });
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
        let (held, queued) = {
            let inner = lock(&self.inner);
            (
                inner.state.pending_prompts.get(sid).map_or(0, Vec::len),
                inner.queues.get(sid).map_or(0, |q| q.len()),
            )
        };
        if held.saturating_add(queued) >= MAX_QUEUE_LEN {
            return Some(Frame::error(tr!(
                "排隊已滿 (上限 {max} 則)",
                max = MAX_QUEUE_LEN
            )));
        }
        // Behind a queued prompt it has to queue too, to keep the order.
        if attachments.is_empty() && queued == 0 {
            self.emit(Event::UserPrompt {
                session: sid.to_string(),
                text: text.to_string(),
                from: None,
                pending: true,
                sent_ms: None,
                shell: false,
            });
        } else {
            let items: Vec<String> = {
                let mut inner = lock(&self.inner);
                let queue = inner.queues.entry(sid.to_string()).or_default();
                queue.push_back(QueuedPrompt {
                    sent_ms: Some(ertangle_core::now_millis()),
                    text: text.to_string(),
                    from: None,
                    attachments: attachments.to_vec(),
                    raw_text: text.to_string(),
                });
                queue.iter().map(|p| p.raw_text.clone()).collect()
            };
            self.emit(Event::QueueChanged {
                session: sid.to_string(),
                items,
            });
        }
        Some(Frame::ok_note(tr!("已排入佇列，額度重置並接續後送出")))
    }

    /// One pass: ends waits that no longer apply, refreshes the notes and resumes what is due.
    pub(crate) fn run_quota_resumes(self: &Arc<Self>, now_ms: u64) {
        self.run_quota_resumes_with(&config_dir(), now_ms);
    }

    /// [`Self::run_quota_resumes`] reading the global settings from `config_dir`.
    pub(crate) fn run_quota_resumes_with(self: &Arc<Self>, config_dir: &Path, now_ms: u64) {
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
            if !wait_enabled_in(config_dir, s)
                || s.native_id.is_none()
                || self.still_over_limit(&s.id)
            {
                self.end_quota_wait(&s.id, tr!("額度用完，已取消自動接續 (resume_after_quota)"));
            } else if self.is_past_giving_up(&s.id, now_ms) {
                self.end_quota_wait(
                    &s.id,
                    tr!(
                        "額度用完，重試超過 24 小時仍無法接續，請手動 :resume (resume_after_quota)"
                    ),
                );
            } else {
                self.report_long_wait(&s.id, now_ms);
            }
        }
        let due = pick_due(&lock(&self.inner).state, now_ms);
        for sid in due {
            self.resume_after_quota(&sid, now_ms);
        }
    }

    /// Whether retries without a known reset have gone on for too long. One that is due is still
    /// made, as the host may have been asleep until now.
    fn is_past_giving_up(&self, sid: &str, now_ms: u64) -> bool {
        let inner = lock(&self.inner);
        let Some(s) = inner.state.sessions.get(sid) else {
            return false;
        };
        let is_guessing = s
            .quota_resume_eta(inner.state.quotas.get(s.kind.id()), now_ms)
            .is_some_and(|eta| !eta.is_reset_known && eta.at_ms > now_ms);
        is_guessing
            && s.quota_streak
                .and_then(|k| k.retrying_since_ms)
                .is_some_and(|since| now_ms.saturating_sub(since) >= GIVE_UP_MS)
    }

    fn resume_after_quota(self: &Arc<Self>, sid: &str, now_ms: u64) {
        let resumed = {
            let _guard = lock(&self.resume_lock);
            // Killed, removed or resumed since the pass picked it.
            let eta =
                {
                    let inner = lock(&self.inner);
                    inner.state.sessions.get(sid).and_then(|s| {
                        s.quota_resume_eta(inner.state.quotas.get(s.kind.id()), now_ms)
                    })
                };
            let Some(eta) = eta else {
                return;
            };
            let kind = if eta.is_reset_known {
                ResumeKind::AfterReset
            } else {
                ResumeKind::Retry
            };
            handlers::session::resume_session_locked(
                self,
                sid,
                Some(QUOTA_RESUME_PROMPT.to_string()),
                Some(ertangle_core::PROMPT_FROM_ERTANGLE.to_string()),
                kind,
            )
        };
        match resumed {
            Ok(resumed) => {
                self.deliver_resumed(resumed);
            }
            Err(e) => {
                self.end_quota_wait(
                    sid,
                    tr!("額度重置後自動接續失敗：{e} (resume_after_quota)", e = e),
                );
            }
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
        s.quota_streak = Some(ertangle_core::QuotaStreak {
            since_ms: 0,
            failures: MAX_QUOTA_RESUMES,
            retries: 0,
            retrying_since_ms: None,
        });
        assert!(!may_wait(&s, true), "gave up");
        s.quota_streak = None;
        s.over_budget = true;
        assert!(!may_wait(&s, true), "over budget");
        s.over_budget = false;
        s.native_id = None;
        assert!(!may_wait(&s, true), "no conversation");
    }

    #[test]
    fn agents_get_utc_timestamps() {
        assert_eq!(utc_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_rfc3339(951_827_696_000), "2000-02-29T12:34:56Z");
        assert_eq!(utc_rfc3339(1_798_761_599_000), "2026-12-31T23:59:59Z");
    }
}
