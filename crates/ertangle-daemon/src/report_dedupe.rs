//! One wake per task report (T191): the first `TASK_DONE` / `TASK_BLOCKED` of a task wakes its
//! recipient, later copies from the same sender stay in the inbox.

use std::collections::HashMap;

use ertangle_core::{SessionId, State, Task, TaskId, TaskStatus};

/// `(sender, reported status, task)` of a report that already reached a recipient.
pub(crate) type ReportWakes = HashMap<ReportKey, SessionId>;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ReportKey {
    from: SessionId,
    done: bool,
    task: TaskId,
}

impl ReportKey {
    fn status(done: bool) -> TaskStatus {
        if done {
            TaskStatus::Done
        } else {
            TaskStatus::Blocked
        }
    }

    /// The key of `body` when it is a task report.
    pub(crate) fn parse(from: &str, body: &str) -> Option<Self> {
        let mut words = strip_reroute_note(body).split_whitespace();
        let done = match words.next()? {
            "TASK_DONE" => true,
            "TASK_BLOCKED" => false,
            _ => return None,
        };
        let task = words.next().filter(|w| w.starts_with("task_"))?;
        Some(Self {
            from: from.to_string(),
            done,
            task: task.to_string(),
        })
    }

    /// Whether `recipient` (or a predecessor) already got this report and the task is still
    /// in the reported state.
    pub(crate) fn is_duplicate(&self, wakes: &ReportWakes, state: &State, recipient: &str) -> bool {
        wakes
            .get(self)
            .is_some_and(|r| r == recipient || state.successor_of(r) == recipient)
            && state
                .tasks
                .get(&self.task)
                .is_some_and(|t| t.status == Self::status(self.done))
    }
}

/// `body` without the `(originally to ..., handed off)` line added on reroute.
pub(crate) fn strip_reroute_note(body: &str) -> &str {
    body.strip_prefix("(originally to ")
        .and_then(|rest| rest.split_once(", handed off)\n"))
        .map_or(body, |(_, original)| original)
}

/// Lets the next report of `task` wake again.
pub(crate) fn forget(wakes: &mut ReportWakes, task: &str) {
    wakes.retain(|k, _| k.task != task);
}

/// `recipient` wrote to `reporter` after its reports (e.g. asked for a follow-up by chat): the
/// next report answers that message, so it is not a copy and wakes again.
pub(crate) fn on_message_to_reporter(
    wakes: &mut ReportWakes,
    state: &State,
    reporter: &str,
    recipient: &str,
) {
    wakes.retain(|k, r| {
        k.from != reporter || (r != recipient && state.successor_of(r) != recipient)
    });
}

/// Forgets reports made stale by a task change: it left the reported state (reopened) or got
/// an amendment.
pub(crate) fn on_task_changed(wakes: &mut ReportWakes, prev: &Task, next: &Task) {
    if next.amendments.len() > prev.amendments.len() {
        forget(wakes, &next.id);
        return;
    }
    wakes.retain(|k, _| {
        let status = ReportKey::status(k.done);
        k.task != next.id || prev.status != status || next.status == status
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_only_task_reports() {
        let key = ReportKey::parse("ses_w", "TASK_DONE task_1 ok");
        assert_eq!(
            key,
            ReportKey::parse(
                "ses_w",
                "TASK_DONE task_1 ok\nREVIEW_SUGGESTED task_1: 620 lines changed. Ask the user before merging."
            )
        );
        assert_eq!(
            key,
            ReportKey::parse(
                "ses_w",
                "(originally to ses_a, handed off)\nTASK_DONE task_1 more"
            )
        );
        assert!(key.is_some());
        for body in [
            "TASK_DONE",
            "TASK_DONE abc",
            "ACK",
            "see TASK_DONE task_1",
            "",
        ] {
            assert_eq!(ReportKey::parse("ses_w", body), None, "{body}");
        }
    }

    #[test]
    fn forget_drops_only_the_named_task() {
        let mut wakes = ReportWakes::new();
        for body in ["TASK_DONE task_1", "TASK_DONE task_2"] {
            if let Some(key) = ReportKey::parse("ses_w", body) {
                wakes.insert(key, "ses_boss".into());
            }
        }
        forget(&mut wakes, "task_1");
        assert_eq!(wakes.len(), 1);
    }
}
