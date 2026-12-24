//! Deferred spawns: a task holds a [`PendingSpawn`] that the daemon runs through the normal spawn
//! path once the watched quota allows it. The spec lives on the task, so it survives restarts.

use std::sync::{Arc, Mutex, TryLockError};
use std::time::Duration;

use ertangle_core::{
    now_millis, Event, MsgKind, PendingSpawn, SpawnCondition, State, Target, Task, TaskStatus,
};
use ertangle_protocol::{Frame, SpawnRequest, Transport};
use tr::tr;

use super::session::{handle_spawn_with, Refusal, SpawnOverrides};
use super::task::TASK_OPS;
use crate::{client_channel, lock, ClientTx, Shared};

/// Delay before the first evaluation, so the socket listens before an agent starts.
const FIRST_DELAY: Duration = Duration::from_secs(5);
/// Windows reset without any quota event when no agent of that kind is running, so also poll.
const INTERVAL: Duration = Duration::from_secs(30);
const TASK_PREFIX: &str = "[Assigned task_id:";

/// Validates `spawn` and stores it on the task, unassigning an ended worker.
fn store(shared: &Arc<Shared>, id: &str, mut spawn: Box<PendingSpawn>) -> Result<(), String> {
    if spawn.prompt.trim().is_empty() {
        return Err(tr!("延後啟動需要 prompt"));
    }
    if !(0.0..=100.0).contains(&spawn.when.max_used_percent) {
        return Err(tr!("max_used_percent 必須介於 0 到 100"));
    }
    spawn.requested_by = spawn.requested_by.map(|r| shared.resolve_session(&r));
    let _serial = lock(&TASK_OPS);
    let task = {
        let inner = lock(&shared.inner);
        let state = &inner.state;
        let mut task = state
            .tasks
            .get(id)
            .cloned()
            .ok_or_else(|| tr!("找不到任務 {id}", id = id))?;
        if task.status == TaskStatus::Done {
            return Err(tr!("任務 {id} 已完成，無法延後啟動", id = id));
        }
        let busy = task
            .assignee
            .as_ref()
            .and_then(|a| state.sessions.get(a))
            .is_some_and(|s| s.status.is_live());
        if busy {
            return Err(tr!("任務 {id} 的負責人仍在執行中，無法延後啟動", id = id));
        }
        if let Some(requester) = spawn
            .requested_by
            .as_ref()
            .and_then(|r| state.sessions.get(r))
        {
            spawn.permission_cap = Some(requester.permission);
            if task.project_root.is_none() {
                task.project_root = Some(requester.project_root().to_string());
            }
        }
        task.assignee = None;
        task.status = if state.unfinished_deps(&task).is_empty() {
            TaskStatus::Todo
        } else {
            TaskStatus::Blocked
        };
        task.spawn = Some(spawn);
        task.updated_ms = now_millis();
        task
    };
    shared.emit(Event::TaskChanged { task });
    Ok(())
}

/// `Request::TaskSetSpawn`.
pub(super) fn handle_set_spawn(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    id: String,
    spawn: Option<Box<PendingSpawn>>,
) {
    let result = match spawn {
        Some(spawn) => {
            store(shared, &id, spawn).map(|()| tr!("已設定任務 {id} 的延後啟動", id = id.as_str()))
        }
        None => cancel(shared, &id),
    };
    match result {
        Ok(note) => {
            let _ = reply.send(Frame::ok_note(note));
            shared.trigger_deferred_spawns();
        }
        Err(e) => {
            let _ = reply.send(Frame::error(e));
        }
    }
}

fn cancel(shared: &Arc<Shared>, id: &str) -> Result<String, String> {
    let _serial = lock(&TASK_OPS);
    let mut task = lock(&shared.inner)
        .state
        .tasks
        .get(id)
        .cloned()
        .ok_or_else(|| tr!("找不到任務 {id}", id = id))?;
    if task.spawn.take().is_some() {
        task.updated_ms = now_millis();
        shared.emit(Event::TaskChanged { task });
    }
    Ok(tr!("已取消任務 {id} 的延後啟動", id = id))
}

/// Runs the spawn path and returns the new session id, or the error message and, when waiting
/// could help, why it was refused.
fn try_spawn(
    shared: &Arc<Shared>,
    request: SpawnRequest,
    permission_cap: Option<ertangle_core::PermissionPolicy>,
) -> Result<(String, String), (String, Option<Refusal>)> {
    let refusal = Arc::new(Mutex::new(None));
    let overrides = SpawnOverrides {
        permission_cap,
        refusal: Some(Arc::clone(&refusal)),
        ..Default::default()
    };
    let (tx, rx) = client_channel(None);
    handle_spawn_with(shared, &tx, request, overrides);
    let message = match rx.rx.try_recv() {
        Ok(Frame::Ok { note }) => {
            let note = note.unwrap_or_default();
            match crate::mcp::extract_prefixed_id(&note, "ses_") {
                Some(id) => return Ok((id.to_string(), note)),
                None => "spawn reply carried no session id".to_string(),
            }
        }
        Ok(Frame::Error { message }) => message,
        _ => "spawn produced no reply".to_string(),
    };
    let why = lock(&refusal).take();
    Err((message, why))
}

/// `Request::SpawnDeferrable`.
pub(super) fn handle_spawn_deferrable(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    spawn: SpawnRequest,
    task_id: String,
    max_used_percent: Option<f32>,
) {
    if spawn.project.as_deref().is_some_and(|p| p.contains('@')) {
        // Cross-host spawns reply asynchronously and are gated by the peer.
        handle_spawn_with(shared, reply, spawn, SpawnOverrides::default());
        return;
    }
    let message = match try_spawn(shared, spawn.clone(), None) {
        Ok((_, note)) => {
            let _ = reply.send(Frame::ok_note(note));
            return;
        }
        Err((
            _,
            Some(Refusal::Quota {
                agent,
                warn_percent,
            }),
        )) => {
            let max = max_used_percent.unwrap_or(warn_percent);
            let pending = Box::new(PendingSpawn {
                kind: Some(agent.clone()),
                model: spawn.model,
                label: spawn.label,
                prompt: spawn.prompt.unwrap_or_default(),
                effort: spawn.effort,
                role: spawn.role,
                worktree: spawn.worktree,
                permission: spawn.permission,
                budget_usd: spawn.budget_usd,
                channels: spawn.channels,
                requested_by: spawn.parent,
                permission_cap: None,
                when: SpawnCondition {
                    agent: agent.clone(),
                    max_used_percent: max,
                },
            });
            match store(shared, &task_id, pending) {
                Ok(()) => {
                    let _ = reply.send(Frame::ok_note(tr!(
                        "已延後啟動：任務 {id} 將在 {agent} 配額降到 {max}% 以下時自動建立 session",
                        id = task_id,
                        agent = agent.id(),
                        max = format!("{max:.0}")
                    )));
                    return;
                }
                Err(e) => e,
            }
        }
        Err((message, _)) => message,
    };
    let _ = reply.send(Frame::error(message));
}

/// Whether the task's spawn may run now.
fn is_due(state: &State, task: &Task) -> bool {
    task.status == TaskStatus::Todo
        && task
            .spawn
            .as_ref()
            .is_some_and(|s| s.is_ready(&state.quotas, now_millis()))
}

/// Builds the spawn request for a stored spec.
fn request_for(state: &State, task: &Task, spec: &PendingSpawn) -> SpawnRequest {
    // A handed-off requester is replaced by its successor.
    let parent = spec.requested_by.as_ref().map(|r| state.successor_of(r));
    // Without a known parent the project would fall back to the daemon's directory.
    let cwd = match &parent {
        Some(p) if state.sessions.contains_key(p) => None,
        _ => task.project_root.clone(),
    };
    let prompt = if spec.prompt.starts_with(TASK_PREFIX) {
        spec.prompt.clone()
    } else {
        format!("{TASK_PREFIX} {}]\n\n{}", task.id, spec.prompt)
    };
    SpawnRequest {
        kind: Some(spec.kind.clone().unwrap_or_else(|| spec.when.agent.clone())),
        cwd,
        label: spec.label.clone(),
        role: spec.role.clone(),
        prompt: Some(prompt),
        worktree: spec.worktree,
        transport: Transport::Auto,
        permission: spec.permission,
        parent,
        model: spec.model.clone(),
        effort: spec.effort.clone(),
        attachments: Vec::new(),
        inherit_from: None,
        scratch: false,
        args: Vec::new(),
        budget_usd: spec.budget_usd,
        channels: spec.channels.clone(),
        project: None,
    }
}

impl Shared {
    /// Runs every due deferred spawn. Refusals that can clear (quota, `max_children`) stay
    /// pending; any other failure drops the spec and blocks the task.
    pub(crate) fn run_deferred_spawns(self: &Arc<Self>) {
        let _run = lock(&self.deferred_run);
        let due: Vec<String> = {
            let inner = lock(&self.inner);
            inner
                .state
                .tasks
                .values()
                .filter(|t| is_due(&inner.state, t))
                .map(|t| t.id.clone())
                .collect()
        };
        for id in due {
            self.fire_deferred(&id);
        }
    }

    fn fire_deferred(self: &Arc<Self>, id: &str) {
        let (request, spec) = {
            let inner = lock(&self.inner);
            let Some(task) = inner
                .state
                .tasks
                .get(id)
                .filter(|t| is_due(&inner.state, t))
            else {
                return;
            };
            let Some(spec) = task.spawn.clone() else {
                return;
            };
            (request_for(&inner.state, task, &spec), spec)
        };
        match try_spawn(self, request, spec.permission_cap) {
            Ok((session, _)) => self.finish_deferred(id, Ok(session)),
            Err((message, None)) => self.finish_deferred(id, Err(message)),
            Err((message, Some(_))) => {
                tracing::debug!(task = id, %message, "deferred spawn still refused");
            }
        }
    }

    /// Binds the new session (or records the failure) and tells the task creator.
    fn finish_deferred(self: &Arc<Self>, id: &str, outcome: Result<String, String>) {
        let creator = {
            let _serial = lock(&TASK_OPS);
            let Some(mut task) = lock(&self.inner).state.tasks.get(id).cloned() else {
                return;
            };
            task.spawn = None;
            match &outcome {
                Ok(session) => {
                    task.assignee = Some(session.clone());
                    task.status = TaskStatus::Doing;
                }
                Err(_) => task.status = TaskStatus::Blocked,
            }
            task.updated_ms = now_millis();
            let creator = task.created_by.clone();
            self.emit(Event::TaskChanged { task });
            creator
        };
        let Some(creator) = creator.filter(|c| c != "human") else {
            return;
        };
        let body = match outcome {
            Ok(session) => format!("TASK_SPAWNED {id} {session}"),
            Err(e) => format!("TASK_BLOCKED {id} deferred spawn failed: {e}"),
        };
        // Ignore delivery failure (e.g. the creator is gone)
        let _ = self.deliver_message(
            Some("ertangle".into()),
            Target::Direct(creator),
            MsgKind::Chat,
            body,
            None,
        );
    }

    /// Evaluates in the background after a change that may release a spawn. Spawning can block on
    /// a user confirmation, so it never runs on the caller's thread.
    pub(crate) fn trigger_deferred_spawns(self: &Arc<Self>) {
        let pending = lock(&self.inner)
            .state
            .tasks
            .values()
            .any(|t| t.spawn.is_some());
        // A run already in progress is enough; the periodic pass catches anything it missed.
        if !pending || matches!(self.deferred_run.try_lock(), Err(TryLockError::WouldBlock)) {
            return;
        }
        let shared = Arc::clone(self);
        std::thread::spawn(move || shared.run_deferred_spawns());
    }

    /// Starts the periodic evaluation (also the one run after a daemon restart).
    pub(crate) fn spawn_deferred_runner(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        std::thread::spawn(move || {
            std::thread::sleep(FIRST_DELAY);
            while let Some(shared) = weak.upgrade() {
                shared.run_deferred_spawns();
                shared.run_quota_resumes(now_millis());
                drop(shared);
                std::thread::sleep(INTERVAL);
            }
        });
    }
}
