//! Task management request handlers.

use std::path::Path;
use std::sync::{Arc, Mutex};

use ertangle_core::{
    now_millis, Amendment, Event, MsgKind, State, Target, Task, TaskContract, TaskStatus,
};
use ertangle_protocol::Frame;
use tr::tr;

use crate::bus::quota_exhausted;
use crate::{lock, new_id, ClientTx, Shared};

/// Process one task request at a time: another task update must not interleave between
/// "check dependencies -> write state -> unblock downstream tasks", otherwise unblocking may be missed or notifications duplicated.
pub(super) static TASK_OPS: Mutex<()> = Mutex::new(());

/// Body of an assignment message. Includes prerequisite titles and assignees when present so the assignee knows whom to ask.
fn assignment_body(state: &State, task: &Task) -> String {
    let mut body = format!(
        "[ertangle task assigned id={}]\nTitle: {}\nStatus: {}\nAssigned by: {}\nDetail: {}\n",
        task.id,
        task.title,
        task.status.id(),
        task.created_by.as_deref().unwrap_or("human"),
        if task.detail.is_empty() {
            "(none)"
        } else {
            &task.detail
        }
    );
    let deps: Vec<&Task> = task
        .depends_on
        .iter()
        .filter_map(|id| state.tasks.get(id))
        .collect();
    if !deps.is_empty() {
        body.push_str("Prerequisites:\n");
        for d in deps {
            let owner = d
                .assignee
                .as_ref()
                .map(|a| match state.sessions.get(a) {
                    Some(s) => s.label.clone(),
                    None => a.clone(),
                })
                .unwrap_or_else(|| "unassigned".into());
            body.push_str(&format!(
                "- {} \"{}\" ({}, owner: {owner})\n",
                d.id,
                d.title,
                d.status.id()
            ));
        }
        body.push('\n');
    }
    if let Some(c) = task.contract.as_ref().filter(|c| !c.is_empty()) {
        body.push_str("Task contract:\n");
        if !c.allowed_paths.is_empty() {
            body.push_str(&format!(
                "- allowed_paths: {}\n",
                c.allowed_paths.join(", ")
            ));
        }
        if !c.forbidden_paths.is_empty() {
            body.push_str(&format!(
                "- forbidden_paths: {}\n",
                c.forbidden_paths.join(", ")
            ));
        }
        if let Some(cmd) = c.verify_cmd.as_deref().filter(|s| !s.trim().is_empty()) {
            body.push_str(&format!("- verify_cmd: {cmd}\n"));
        }
        if let Some(max) = c.max_diff_lines {
            body.push_str(&format!("- max_diff_lines: {max}\n"));
        }
        if c.require_clean_tree {
            body.push_str("- require_clean_tree: true\n");
        }
    }
    body.trim_end().to_string()
}

/// Prefix of the note line that reports a delivery problem (parsed by the MCP layer).
pub(crate) const WARNING_PREFIX: &str = "warning: ";

/// Why an assignee will not act on an assignment.
struct Unreachable {
    label: String,
    reason: String,
}

impl Unreachable {
    /// The `warning:` line appended to the reply of the call that assigned the task.
    fn warning(&self) -> String {
        format!(
            "{WARNING_PREFIX}assignee {} is unreachable ({}); reassign the task or spawn a new worker",
            self.label, self.reason
        )
    }
}

/// Delivers the assignment to the assignee (an idle assignee is woken). Self-assignment
/// does not notify. A dead (failed/exited) assignee is auto-resumed with the assignment
/// as its prompt. Returns why the assignee cannot be woken, if so.
fn notify_assignee(shared: &Arc<Shared>, task: &Task) -> Option<Unreachable> {
    let target = task.assignee.clone().filter(|a| !a.is_empty())?;
    if task.created_by.as_ref() == Some(&target) {
        return None;
    }
    super::worktree::refresh_idle_worktree(shared, &target);
    let (body, label, live, blocker) = {
        let inner = lock(&shared.inner);
        let state = &inner.state;
        let session = state.sessions.get(&target);
        let successor = state.successor_of(&target);
        // The bus reroutes to a usable successor, so only a session without one is stuck.
        let handed_off = successor != target
            && state.sessions.get(&successor).is_some_and(|s| {
                s.status.is_live() && !s.over_budget && !quota_exhausted(state, &successor)
            });
        let blocker = match session {
            Some(s) if s.over_budget => Some("over_budget"),
            Some(_) if quota_exhausted(state, &target) => Some("quota exhausted"),
            _ => None,
        }
        .filter(|_| !handed_off);
        (
            assignment_body(state, task),
            session.map_or_else(|| target.clone(), |s| s.label.clone()),
            session.is_some_and(|s| s.status.is_live()),
            blocker,
        )
    };
    let unreachable = |reason: String| Some(Unreachable { label, reason });
    // Resuming a session that is over a limit would only run into it again.
    if !live && blocker.is_none() {
        return match crate::handlers::session::resume_session(
            shared,
            &target,
            Some(body),
            Some(ertangle_core::PROMPT_FROM_ERTANGLE.to_string()),
        ) {
            Ok(_) => None,
            Err(e) => {
                let status = lock(&shared.inner).state.sessions.get(&target).map_or_else(
                    || "unknown".into(),
                    |s| format!("{:?}", s.status).to_lowercase(),
                );
                unreachable(format!("{status}, could not be resumed: {e}"))
            }
        };
    }
    // Ignore handoff message delivery failure (e.g. target session no longer exists)
    let _ = shared.deliver_message(
        task.created_by.clone(),
        Target::Direct(target),
        MsgKind::Handoff,
        body,
        None,
    );
    blocker.and_then(|b| unreachable(b.to_string()))
}

/// Tells the task creator that an automatically unblocked task has nobody to run it.
fn report_unreachable(shared: &Arc<Shared>, task: &Task, why: &Unreachable) {
    let Some(creator) = task.created_by.clone().filter(|c| c != "human") else {
        return;
    };
    // Ignore delivery failure (e.g. the creator is gone)
    let _ = shared.deliver_message(
        Some("ertangle".into()),
        Target::Direct(creator),
        MsgKind::Chat,
        format!(
            "TASK_BLOCKED {} assignee {} unreachable ({})",
            task.id, why.label, why.reason
        ),
        None,
    );
}

/// Whether a task is still waiting on prerequisites (`blocked` with unfinished dependencies).
fn waiting_on_deps(state: &State, task: &Task) -> bool {
    task.status == TaskStatus::Blocked && !state.unfinished_deps(task).is_empty()
}

/// Context usage (in tokens) at or above which assigning a task to an existing session warns the caller.
pub(crate) const LARGE_CONTEXT_ASSIGN_THRESHOLD: u64 = 100_000;

/// Returns a short English note when `assignee` already holds a large context, so the caller
/// knows every turn of the new task will re-read it. Returns `None` when context is unknown
/// or below [`LARGE_CONTEXT_ASSIGN_THRESHOLD`].
fn large_context_note(state: &State, assignee: &str) -> Option<String> {
    let used = state.sessions.get(assignee)?.context?.used;
    if used < LARGE_CONTEXT_ASSIGN_THRESHOLD {
        return None;
    }
    Some(format!(
        "assignee context is {} tokens: every call of this task re-reads it. For unrelated work a new worker is cheaper.",
        ertangle_core::human_tokens(used)
    ))
}

/// Appends an optional line to the reply note.
fn append_note(note: String, extra: Option<String>) -> String {
    match extra {
        Some(line) => format!("{note}\n{line}"),
        None => note,
    }
}

pub(crate) struct CreateTaskArgs {
    pub(crate) title: String,
    pub(crate) detail: String,
    pub(crate) assignee: Option<String>,
    pub(crate) created_by: Option<String>,
    pub(crate) depends_on: Vec<String>,
    pub(crate) project_root: Option<String>,
    pub(crate) contract: Option<TaskContract>,
}

pub(crate) fn handle_create(shared: &Arc<Shared>, reply: &ClientTx, args: CreateTaskArgs) {
    let CreateTaskArgs {
        title,
        detail,
        assignee,
        created_by,
        depends_on,
        project_root,
        contract,
    } = args;
    let _serial = lock(&TASK_OPS);
    let assignee = assignee
        .map(|a| shared.resolve_session(&a))
        .filter(|a| !a.is_empty());
    let created_by = created_by.map(|c| shared.resolve_session(&c));
    let mut deps: Vec<String> = Vec::new();
    for d in depends_on {
        let d = d.trim().to_string();
        if !d.is_empty() && !deps.contains(&d) {
            deps.push(d);
        }
    }

    let id = new_id("task");
    let mut task = Task {
        id: id.clone(),
        title,
        detail,
        status: TaskStatus::Todo,
        assignee,
        created_by,
        depends_on: deps,
        project_root: project_root.filter(|p| !p.trim().is_empty()),
        contract: contract.filter(|c| !c.is_empty()),
        review_round: 0,
        review_verdict: None,
        pending_done_after_review: false,
        amendments: Vec::new(),
        spawn: None,
        updated_ms: now_millis(),
    };
    let (waiting, context_note): (Vec<String>, Option<String>) = {
        let inner = lock(&shared.inner);
        if task.project_root.is_none() {
            task.project_root = task
                .assignee
                .as_deref()
                .and_then(|a| inner.state.sessions.get(a))
                .or_else(|| {
                    task.created_by
                        .as_deref()
                        .and_then(|c| inner.state.sessions.get(c))
                })
                .map(|s| s.project_root().to_string());
        }
        let missing: Vec<&str> = task
            .depends_on
            .iter()
            .filter(|d| !inner.state.tasks.contains_key(*d))
            .map(|d| d.as_str())
            .collect();
        if !missing.is_empty() {
            let _ = reply.send(Frame::error(tr!(
                "找不到前置任務：{list}",
                list = missing.join("、")
            )));
            return;
        }
        let waiting = inner
            .state
            .unfinished_deps(&task)
            .iter()
            .map(|t| t.id.clone())
            .collect();
        let context_note = task
            .created_by
            .as_deref()
            .filter(|caller| *caller != "human")
            .and_then(|caller| {
                task.assignee
                    .as_deref()
                    .filter(|assignee| *assignee != caller)
            })
            .and_then(|assignee| large_context_note(&inner.state, assignee));
        (waiting, context_note)
    };
    if !waiting.is_empty() {
        task.status = TaskStatus::Blocked;
    }
    shared.emit(ertangle_core::Event::TaskChanged { task: task.clone() });

    if waiting.is_empty() {
        // Deliver a handoff message on assignment so an idle assignee is woken up.
        let warning = notify_assignee(shared, &task).map(|u| u.warning());
        let note = append_note(
            append_note(tr!("已建立任務 {id}", id = id), warning),
            context_note,
        );
        let _ = reply.send(Frame::ok_note(note));
    } else {
        // Still waiting on prerequisites: skip notifying assignee now; `unblock_dependents` will notify once dependencies finish.
        let note = tr!(
            "已建立任務 {id} (blocked：等待 {waiting} 完成後自動解鎖並通知負責人)",
            id = id,
            waiting = waiting.join("、")
        );
        let _ = reply.send(Frame::ok_note(append_note(note, context_note)));
    }
}

/// Fields of a `Request::TaskUpdate`.
pub(crate) struct UpdateArgs {
    pub(crate) id: String,
    pub(crate) status: Option<TaskStatus>,
    pub(crate) assignee: Option<String>,
    pub(crate) detail: Option<String>,
    pub(crate) amend: Option<String>,
    pub(crate) ack_amendments: Vec<String>,
    pub(crate) actor: Option<String>,
}

/// Acknowledges the listed amendments (`all` = every open one). Errors on unknown ids.
fn ack_amendments(task: &mut Task, ids: &[String], now: u64) -> Result<(), String> {
    for id in ids {
        if id.eq_ignore_ascii_case("all") {
            continue;
        }
        if !task
            .amendments
            .iter()
            .any(|a| a.id.eq_ignore_ascii_case(id))
        {
            return Err(tr!("任務 {task} 沒有修訂 {id}", task = task.id, id = id));
        }
    }
    let all = ids.iter().any(|i| i.eq_ignore_ascii_case("all"));
    for a in task.amendments.iter_mut().filter(|a| a.is_open()) {
        if all || ids.iter().any(|i| i.eq_ignore_ascii_case(&a.id)) {
            a.acked_ms = Some(now);
        }
    }
    Ok(())
}

/// Appends amendment `A<n>` and returns its id.
fn append_amendment(task: &mut Task, text: String, author: Option<String>, now: u64) -> String {
    let id = format!("A{}", task.amendments.len().saturating_add(1));
    task.amendments.push(Amendment {
        id: id.clone(),
        text,
        author,
        created_ms: now,
        acked_ms: None,
    });
    id
}

/// Handoff telling the assignee about a new amendment (no-op without an assignee).
fn notify_amendment(
    shared: &Arc<Shared>,
    task: &Task,
    amendment: &Amendment,
    from: Option<String>,
) {
    let Some(target) = task.assignee.clone().filter(|a| !a.is_empty()) else {
        return;
    };
    // Ignore delivery failure (e.g. the assignee no longer exists); the amendment stays on the task.
    let _ = shared.deliver_message(
        from,
        Target::Direct(target),
        MsgKind::Handoff,
        format!(
            "TASK_AMENDED {} {}: {}",
            task.id, amendment.id, amendment.text
        ),
        None,
    );
}

/// The error listing amendments the worker has not acknowledged yet.
fn open_amendments_error(task: &Task) -> String {
    let list: Vec<String> = task
        .open_amendments()
        .iter()
        .map(|a| format!("{}: {}", a.id, a.text))
        .collect();
    tr!(
        "任務 {id} 還有未確認的修訂，請實作後用 ack_amendments 確認：\n- {list}",
        id = task.id,
        list = list.join("\n- ")
    )
}

pub(crate) fn handle_update(shared: &Arc<Shared>, reply: &ClientTx, args: UpdateArgs) {
    let UpdateArgs {
        id,
        status,
        assignee,
        detail,
        amend,
        ack_amendments: acks,
        actor,
    } = args;
    let _serial = lock(&TASK_OPS);
    let actor = actor.map(|a| shared.resolve_session(&a));
    let resolved_assignee = assignee.map(|a| shared.resolve_session(&a));
    let existing = lock(&shared.inner).state.tasks.get(&id).cloned();
    match existing {
        Some(mut task) => {
            let previous_assignee = task.assignee.clone();
            let was_done = task.status == TaskStatus::Done;
            let was_review = task.status == TaskStatus::Review;
            let now_ms = now_millis();
            if let Err(e) = ack_amendments(&mut task, &acks, now_ms) {
                let _ = reply.send(Frame::error(e));
                return;
            }
            let new_amendment = amend
                .filter(|t| !t.trim().is_empty())
                .map(|text| append_amendment(&mut task, text, actor.clone(), now_ms));
            if matches!(status, Some(TaskStatus::Review | TaskStatus::Done))
                && !task.open_amendments().is_empty()
            {
                // The creator (or a human, who has no session) may force-close.
                let force = actor.is_none() || actor == task.created_by;
                if !force {
                    let _ = reply.send(Frame::error(open_amendments_error(&task)));
                    return;
                }
                for a in task.amendments.iter_mut().filter(|a| a.is_open()) {
                    a.acked_ms = Some(now_ms);
                }
            }
            if let Some(st) = status {
                super::review::reset_on_status_change(&mut task, st);
                task.status = st;
            }
            if let Some(a) = resolved_assignee {
                task.assignee = if a.is_empty() { None } else { Some(a) };
            }
            if let Some(d) = detail {
                task.detail = d;
            }
            // A manual assignment or completion supersedes the waiting spawn.
            if task.assignee.is_some() || task.status == TaskStatus::Done {
                task.spawn = None;
            }
            task.updated_ms = now_millis();

            // Notify only on reassignment to avoid waking the assignee on every status update.
            let newly_assigned = task.assignee.is_some() && task.assignee != previous_assignee;
            let task_id = task.id.clone();
            let now_done = task.status == TaskStatus::Done;
            let now_review = task.status == TaskStatus::Review;

            if (now_done && !was_done) || (now_review && !was_review) {
                if let (Some(contract), Some(assignee_id)) = (
                    task.contract.as_ref().filter(|c| !c.is_empty()),
                    task.assignee.clone(),
                ) {
                    let wt_cwd = lock(&shared.inner)
                        .state
                        .sessions
                        .get(&assignee_id)
                        .map(|s| s.cwd.clone());
                    if let Some(cwd) = wt_cwd.filter(|c| Path::new(c).is_dir()) {
                        let eval = crate::contract::evaluate_task_contract(
                            Path::new(&cwd),
                            contract,
                            task.created_by.is_none(),
                        );
                        if let Some(snap) = eval.check {
                            let mut cp = lock(&shared.inner)
                                .state
                                .checkpoints
                                .get(&assignee_id)
                                .cloned()
                                .unwrap_or_default();
                            cp.merge_update(None, None, None, Some(snap), false, now_millis());
                            shared.emit(Event::CheckpointUpdated {
                                session: assignee_id,
                                checkpoint: cp,
                            });
                        }
                        if !eval.violations.is_empty() {
                            let _ = reply.send(Frame::error(format!(
                                "task contract violation(s) for {task_id}:\n- {}",
                                eval.violations.join("\n- ")
                            )));
                            return;
                        }
                    }
                }
            }

            // `on_task_done`: hold unreviewed work in `review` until approved.
            let intercepted =
                now_done && !was_done && super::review::needs_review_before_done(shared, &task);
            if intercepted {
                task.status = TaskStatus::Review;
                task.pending_done_after_review = true;
            }
            let now_done = now_done && !intercepted;
            let now_review = now_review || intercepted;

            shared.emit(ertangle_core::Event::TaskChanged { task: task.clone() });
            if let Some(a) = new_amendment
                .as_ref()
                .and_then(|id| task.amendments.iter().find(|a| &a.id == id))
            {
                notify_amendment(shared, &task, a, actor.clone().or(task.created_by.clone()));
            }

            // Do not notify while still waiting on prerequisites: `unblock_dependents` will notify the assignee on unblock.
            let mut warning = None;
            if newly_assigned && !waiting_on_deps(&lock(&shared.inner).state, &task) {
                warning = notify_assignee(shared, &task).map(|u| u.warning());
            }
            let context_note = if newly_assigned {
                actor
                    .as_deref()
                    .filter(|caller| *caller != "human")
                    .and_then(|caller| {
                        task.assignee
                            .as_deref()
                            .filter(|assignee| *assignee != caller)
                    })
                    .and_then(|assignee| {
                        let inner = lock(&shared.inner);
                        large_context_note(&inner.state, assignee)
                    })
            } else {
                None
            };
            if now_done && !was_done {
                unblock_dependents(shared, &task_id);
                if let Some(assignee) = task.assignee.as_ref() {
                    super::worktree::spawn_auto_merge_if_enabled(shared, assignee);
                }
            }
            if now_review && (!was_review || intercepted) {
                super::review::on_task_review(shared, &task);
            }

            let mut note = tr!("已更新任務 {task_id}", task_id = task_id);
            if intercepted {
                note.push_str(&tr!(" (等待程式碼審查，核准後才會標記為 done)"));
            }
            let note = append_note(append_note(note, warning), context_note);
            let _ = reply.send(Frame::ok_note(note));
        }
        None => {
            let _ = reply.send(Frame::error(tr!("找不到任務 {id}", id = id)));
        }
    }
}

pub(crate) fn handle_delete(shared: &Arc<Shared>, reply: &ClientTx, id: String) {
    let _serial = lock(&TASK_OPS);
    let exists = lock(&shared.inner).state.tasks.contains_key(&id);
    if !exists {
        let _ = reply.send(Frame::error(tr!("找不到任務 {id}", id = id)));
        return;
    }
    shared.emit(ertangle_core::Event::TaskDeleted { id: id.clone() });
    let _ = reply.send(Frame::ok_note(tr!("已刪除任務 {id}", id = id)));
}

/// After `done_id` completes, transitions any `blocked` task that depends on it and has all
/// prerequisites done back to `todo` and notifies its assignee.
///
/// Cannot distinguish "waiting on dependencies" from "manually marked blocked": any `blocked` task
/// with dependencies is unblocked once all its dependencies are done.
pub(super) fn unblock_dependents(shared: &Arc<Shared>, done_id: &str) {
    let ready: Vec<Task> = {
        let inner = lock(&shared.inner);
        inner
            .state
            .tasks
            .values()
            .filter(|t| {
                t.status == TaskStatus::Blocked
                    && t.depends_on.iter().any(|d| d == done_id)
                    && inner.state.unfinished_deps(t).is_empty()
            })
            .cloned()
            .collect()
    };
    for mut task in ready {
        task.status = TaskStatus::Todo;
        task.updated_ms = now_millis();
        shared.emit(ertangle_core::Event::TaskChanged { task: task.clone() });
        if let Some(why) = notify_assignee(shared, &task) {
            report_unreachable(shared, &task, &why);
        }
    }
    shared.trigger_deferred_spawns();
}
