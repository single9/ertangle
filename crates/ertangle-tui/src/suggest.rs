//! The next prompt offered in an empty input: the agent's own prediction, or else one of a few
//! local heuristics that cost no tokens.

use ertangle_core::{
    Role, Session, SessionStatus, State, TaskStatus, COMMAND_PROMPT_MARK, OTHER_PROMPT_MARK,
    USER_PROMPT_MARK,
};

use tr::tr;

use crate::app::App;

/// The suggestion for the selected session, unless the empty input has something more important
/// to say (a cold cache).
pub(crate) fn offered(app: &App) -> Option<String> {
    let sid = app.selected_id()?;
    let session = app.state.sessions.get(&sid)?;
    if app.is_cache_cold_hint(session, ertangle_core::now_millis()) {
        return None;
    }
    suggest(&app.state, &sid, app.prompt_suggestions)
}

pub(crate) fn suggest(state: &State, sid: &str, is_enabled: bool) -> Option<String> {
    let session = state.sessions.get(sid).filter(|_| is_enabled)?;
    let is_unavailable = matches!(
        session.status,
        SessionStatus::Starting
            | SessionStatus::Busy
            | SessionStatus::WaitingApproval
            | SessionStatus::Exited
    );
    if is_unavailable || session.is_stopped_at_limit() {
        return None;
    }
    if let Some(native) = session.prompt_suggestion.as_ref().filter(|s| !s.is_empty()) {
        return Some(native.clone());
    }
    if let Some(child) = finished_child(state, sid) {
        return Some(tr!(
            "審查並合併 {label} 的變更",
            label = child.display_name()
        ));
    }
    if session.status == SessionStatus::Failed && session.limit_hit.is_none() {
        return Some(tr!("檢查失敗原因並修正"));
    }
    if session.status == SessionStatus::Idle && last_tool_failed(state, sid) {
        return Some(tr!("修正失敗的指令並重新驗證"));
    }
    None
}

/// A child with its own branch that stopped working; one with a done task, then the most
/// recently active, first.
fn finished_child<'a>(state: &'a State, sid: &str) -> Option<&'a Session> {
    state
        .sessions
        .values()
        .filter(|c| {
            c.parent.as_deref() == Some(sid)
                && c.branch.is_some()
                && c.handed_off_to.is_none()
                && c.role != Role::Reviewer
                && c.merged_tip.is_none()
                && has_work(state, &c.id)
                && matches!(c.status, SessionStatus::Idle | SessionStatus::Exited)
        })
        .max_by_key(|c| {
            let active_ms = c.last_turn_ms.max(c.ended_ms).unwrap_or(c.created_ms);
            (has_done_task(state, &c.id), active_ms)
        })
}

fn has_done_task(state: &State, sid: &str) -> bool {
    state
        .tasks
        .values()
        .any(|t| t.status == TaskStatus::Done && t.assignee.as_deref() == Some(sid))
}

/// Whether the session has done anything: a done task, a tool call or output of its own.
/// Indented lines are left out, as they continue a prompt or report a result.
fn has_work(state: &State, sid: &str) -> bool {
    has_done_task(state, sid)
        || state.transcripts.get(sid).is_some_and(|lines| {
            lines
                .iter()
                .any(|l| !l.trim().is_empty() && !l.starts_with("  ") && !is_prompt(l))
        })
}

fn is_prompt(line: &str) -> bool {
    [USER_PROMPT_MARK, OTHER_PROMPT_MARK, COMMAND_PROMPT_MARK]
        .iter()
        .any(|mark| line.starts_with(mark))
}

/// Whether the latest tool result since the last prompt is a failure.
fn last_tool_failed(state: &State, sid: &str) -> bool {
    let Some(lines) = state.transcripts.get(sid) else {
        return false;
    };
    // Backwards, as this runs on every redraw and a transcript can be long.
    let mut latest_failed = None;
    for line in lines.iter().rev() {
        if is_prompt(line) {
            return false;
        }
        if line.starts_with("▸ ") {
            // A result counts only below a call; otherwise it is prose.
            if let Some(has_failed) = latest_failed {
                return has_failed;
            }
        } else if latest_failed.is_none() {
            if line.starts_with("  ✗") {
                latest_failed = Some(true);
            } else if line.starts_with("  ✓") {
                latest_failed = Some(false);
            }
        }
    }
    false
}

#[cfg(test)]
mod tests;
