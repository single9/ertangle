//! The next prompt offered in an empty input: the agent's own prediction, or else one of a few
//! local heuristics that cost no tokens.

use ertangle_core::{
    Session, SessionStatus, State, TaskStatus, COMMAND_PROMPT_MARK, OTHER_PROMPT_MARK,
    USER_PROMPT_MARK,
};

use tr::tr;

use crate::app::App;

/// The suggestion for the selected session, if any.
pub(crate) fn for_selected(app: &App) -> Option<String> {
    let sid = app.selected_id()?;
    suggest(&app.state, &sid, app.prompt_suggestions)
}

/// [`for_selected`], unless the empty input says something more important (a cold cache).
pub(crate) fn offered(app: &App) -> Option<String> {
    let session = app.state.sessions.get(&app.selected_id()?)?;
    if app.is_cache_cold_hint(session, ertangle_core::now_millis()) {
        return None;
    }
    for_selected(app)
}

fn suggest(state: &State, sid: &str, enabled: bool) -> Option<String> {
    let session = state.sessions.get(sid).filter(|_| enabled)?;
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
                && matches!(c.status, SessionStatus::Idle | SessionStatus::Exited)
        })
        .max_by_key(|c| {
            let has_done_task = state
                .tasks
                .values()
                .any(|t| t.status == TaskStatus::Done && t.assignee.as_ref() == Some(&c.id));
            let active_ms = c.last_turn_ms.max(c.ended_ms).unwrap_or(c.created_ms);
            (has_done_task, active_ms)
        })
}

/// Whether the latest tool result since the last prompt is a failure.
fn last_tool_failed(state: &State, sid: &str) -> bool {
    let Some(lines) = state.transcripts.get(sid) else {
        return false;
    };
    let is_prompt = |line: &str| {
        [USER_PROMPT_MARK, OTHER_PROMPT_MARK, COMMAND_PROMPT_MARK]
            .iter()
            .any(|mark| line.starts_with(mark))
    };
    let (mut called, mut failed) = (false, false);
    for line in lines {
        if is_prompt(line) {
            (called, failed) = (false, false);
        } else if line.starts_with("▸ ") {
            called = true;
        } else if called && line.starts_with("  ✗") {
            failed = true;
        } else if called && line.starts_with("  ✓") {
            failed = false;
        }
    }
    failed
}

#[cfg(test)]
mod tests;
