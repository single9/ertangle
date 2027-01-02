//! Session lifecycle and control request handlers (Spawn, Prompt, Kill, Sleep, Wake, Permission, etc.).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::bail;

use ertangle_adapter::sandbox::{maybe_wrap_command, OuterSandboxMode, OuterSandboxSpec};
use ertangle_adapter::{spawn as spawn_adapter, AgentEvent, SessionSpec};
use ertangle_core::{
    now_millis, redact_secrets, Artifact, BusMessage, Cost, Decision, Event, LimitKind, MsgKind,
    PendingPrompt, ResumeKind, Role, Session, SessionId, SessionStatus, Target, Task, TaskStatus,
};
use ertangle_protocol::{Frame, ParentChange, ShellExecStatus, ShellHistoryQuery, SpawnRequest};
use tr::tr;

use crate::config;
use crate::git::{git_toplevel, make_worktree};
use crate::paths::{config_dir, socket_path};
use crate::permission::{denial_for_agent, DENIED_BY_USER, DENIED_UNANSWERED};
use crate::quota_watch::lock_set;
use crate::shell_history::LiveOutputBuffer;
use crate::{lock, new_id, ClientTx, QueuedPrompt, SessionEntry, Shared, MAX_QUEUE_LEN};

/// RAII guard that rolls back `handing_off` and blocks the source session's `Doing`
/// tasks if `handle_spawn` exits early or fails to launch the handoff successor.
struct HandoffGuard {
    shared: Arc<Shared>,
    from: String,
    is_completed: bool,
}

impl HandoffGuard {
    fn new(shared: &Arc<Shared>, from: String) -> Self {
        Self {
            shared: Arc::clone(shared),
            from,
            is_completed: false,
        }
    }

    fn complete(mut self) {
        self.is_completed = true;
    }
}

impl Drop for HandoffGuard {
    fn drop(&mut self) {
        if self.is_completed {
            return;
        }
        if lock(&self.shared.inner).handing_off.remove(&self.from) {
            self.shared
                .block_tasks_for_ended_session(&self.from, "handoff_failed");
        }
    }
}

/// Transfers open (`!Done`) tasks from `from` to `to` on same-role handoff and clears `handing_off`.
/// On cross-role handoff, any remaining `Doing` tasks on `from` are flipped to `Blocked`.
fn transfer_open_tasks_on_handoff(shared: &Arc<Shared>, from: &str, to: &str) {
    // Tasks blocked for a long quota wait carry over as the work in progress they are.
    shared.unblock_quota_tasks(from);
    let is_same_role = {
        let mut inner = lock(&shared.inner);
        let new_role = inner.state.sessions.get(to).map(|s| &s.role);
        let old_role = inner.state.sessions.get(from).map(|s| &s.role);
        let is_same_role = old_role.is_some() && old_role == new_role;
        if is_same_role {
            let open_tasks: Vec<Task> = inner
                .state
                .tasks
                .values()
                .filter(|t| {
                    t.status != TaskStatus::Done
                        && (t.assignee.as_deref() == Some(from)
                            || t.created_by.as_deref() == Some(from))
                })
                .cloned()
                .collect();
            let now = now_millis();
            for mut task in open_tasks {
                if task.assignee.as_deref() == Some(from) {
                    task.assignee = Some(to.to_string());
                }
                if task.created_by.as_deref() == Some(from) {
                    task.created_by = Some(to.to_string());
                }
                task.updated_ms = now;
                shared.emit_locked(&mut inner, Event::TaskChanged { task });
            }
        }
        inner.handing_off.remove(from);
        is_same_role
    };
    if !is_same_role {
        shared.block_tasks_for_ended_session(from, "exited");
    }
}

pub(crate) fn handle_spawn(shared: &Arc<Shared>, reply: &ClientTx, spawn: SpawnRequest) {
    handle_spawn_with(shared, reply, spawn, SpawnOverrides::default());
}

/// `scratch@host` is shorthand for `scratch: true` with `@host`.
fn expand_scratch_address(mut spawn: SpawnRequest) -> SpawnRequest {
    let host = spawn
        .project
        .as_deref()
        .and_then(|p| p.trim().strip_prefix("scratch@"));
    if let Some(host) = host {
        spawn.project = Some(format!("@{host}"));
        spawn.scratch = true;
    }
    spawn
}

/// Daemon-internal spawn constraints that clients cannot request over the protocol.
#[derive(Debug, Clone, Default)]
pub(crate) struct SpawnOverrides {
    /// Skip the `[agent_spawn] worktree` default.
    pub(crate) no_worktree: bool,
    /// Force the read-only outer OS sandbox.
    pub(crate) read_only_sandbox: bool,
    /// Extra permission ceiling, on top of the parent's.
    pub(crate) permission_cap: Option<ertangle_core::PermissionPolicy>,
    /// Receives why the spawn was refused, when waiting could change the answer.
    pub(crate) refusal: Option<Arc<std::sync::Mutex<Option<Refusal>>>>,
    /// The session on another host this one is spawned for.
    pub(crate) remote_parent: Option<ertangle_core::RemoteParent>,
}

/// A spawn refusal that is expected to clear by itself.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Refusal {
    Quota {
        agent: ertangle_core::AgentKind,
        warn_percent: f32,
    },
    ChildLimit,
}

impl SpawnOverrides {
    fn refuse(&self, why: Refusal) {
        if let Some(slot) = &self.refusal {
            *lock(slot) = Some(why);
        }
    }
}

pub(crate) fn handle_spawn_with(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    spawn: SpawnRequest,
    overrides: SpawnOverrides,
) {
    let spawn = expand_scratch_address(spawn);
    if let Some(proj) = spawn.project.as_deref().filter(|s| s.contains('@')) {
        let target = proj.to_string();
        crate::xhost_spawn::send_cross_spawn(shared, reply, spawn, &target);
        return;
    }
    let handoff_guard = spawn
        .inherit_from
        .as_deref()
        .map(|src| HandoffGuard::new(shared, shared.resolve_session(src)));
    let id = new_id("ses");
    // Where the parent works and which project it belongs to. A scratch parent works in its
    // scratch directory while still belonging to the project that started it.
    let parent_place = spawn.parent.as_ref().and_then(|p| {
        let pid = shared.resolve_session(p);
        let inner = lock(&shared.inner);
        let s = inner.state.sessions.get(&pid)?;
        let dir = if s.scratch { &s.cwd } else { s.project_root() };
        Some((PathBuf::from(dir), s.project_root().to_string()))
    });
    let mut cwd = spawn
        .cwd
        .as_ref()
        .map(PathBuf::from)
        // If unspecified, inherit the parent session's project; finally fall back to the daemon's startup directory.
        .or_else(|| parent_place.as_ref().map(|(dir, _)| dir.clone()))
        .unwrap_or_else(|| shared.default_cwd());
    if spawn.scratch {
        match shared.scratch_dir(&id) {
            Ok(dir) => cwd = dir,
            Err(e) => {
                let _ = reply.send(Frame::error(e));
                return;
            }
        }
    }
    let mut branch = None;
    let mut repo_root = None;
    let mut remote_parent = overrides.remote_parent.clone();
    // Handoff: reuse the source session's working directory, branch, and repo (do not create a new worktree).
    if let Some(src) = &spawn.inherit_from {
        let sid = shared.resolve_session(src);
        if let Some(s) = lock(&shared.inner).state.sessions.get(&sid) {
            cwd = PathBuf::from(&s.cwd);
            branch = s.branch.clone();
            repo_root = s.repo_root.clone();
            remote_parent = s.remote_parent.clone();
        }
    }

    // A child or successor working in a scratch directory is a scratch session itself.
    let is_scratch = spawn.scratch || shared.is_scratch_path(&cwd);
    // A scratch session has no repo of its own. It stays in its parent's project, so the bus,
    // the project's settings and the session list keep treating the two as one project.
    if is_scratch && repo_root.is_none() {
        repo_root = parent_place.map(|(_, project)| project);
    }
    // A handoff replaces its source, so it needs no place of its own.
    let _slot = match is_scratch && spawn.inherit_from.is_none() {
        true => match shared.reserve_scratch(&id) {
            Ok(slot) => Some(slot),
            Err(e) => {
                let _ = reply.send(Frame::error(e));
                return;
            }
        },
        false => None,
    };

    let parent = spawn.parent.as_ref().map(|p| shared.resolve_session(p));

    let global_dir = config_dir();
    let has_config = |dir: &Path| dir.join(".ertangle").join("config.toml").is_file();
    let scratch_project = repo_root.as_deref().filter(|_| is_scratch).map(Path::new);
    let cfg_dir = if has_config(&cwd) {
        cwd.clone()
    } else if let Some(project) = scratch_project.filter(|p| has_config(p)) {
        project.to_path_buf()
    } else if shared
        .default_cwd()
        .join(".ertangle")
        .join("config.toml")
        .is_file()
    {
        shared.default_cwd()
    } else {
        cwd.clone()
    };
    let cfg = config::Config::load(&global_dir, &cfg_dir);
    let role = cfg.resolve_role(spawn.role.as_ref(), parent.is_some());
    let label = spawn
        .label
        .clone()
        .unwrap_or_else(|| ertangle_core::default_label(&role, &id));
    // `worker_order` skips agents that are over or near quota, then falls back to the existing resolution order.
    let parent_kind = parent.as_ref().and_then(|pid| {
        lock(&shared.inner)
            .state
            .sessions
            .get(pid)
            .map(|s| s.kind.clone())
    });
    let (spawn_quotas, spawn_auth) = if parent.is_some() {
        let inner = lock(&shared.inner);
        (
            Some(inner.state.quotas.clone()),
            inner.state.auth_statuses.clone(),
        )
    } else {
        (None, std::collections::BTreeMap::new())
    };
    let warn = cfg
        .handoff
        .warn_percent
        .unwrap_or(crate::quota_watch::DEFAULT_WARN_PERCENT);
    let (mut kind, mut spawn_note) = if let Some(quotas) = &spawn_quotas {
        let snapshot = config::WorkerQuotaSnapshot {
            quotas,
            auth_statuses: &spawn_auth,
            warn_percent: warn,
            now_ms: now_millis(),
        };
        if spawn.inherit_from.is_none() {
            match cfg.resolve_spawn_kind_strict(
                spawn.kind.as_ref(),
                &role,
                ertangle_adapter::is_installed,
                snapshot,
            ) {
                Ok(res) => res,
                Err(e) => {
                    // Ignore send error if caller disconnected before receiving the spawn error.
                    let _ = reply.send(Frame::error(e));
                    return;
                }
            }
        } else {
            cfg.resolve_kind_with_quotas(
                spawn.kind.as_ref(),
                &role,
                parent_kind.as_ref(),
                ertangle_adapter::is_installed,
                snapshot,
            )
        }
    } else {
        (
            cfg.resolve_kind(spawn.kind.as_ref(), &role, parent_kind.as_ref()),
            None,
        )
    };
    let mut resolved = cfg.resolve(
        &kind,
        &role,
        spawn.model.as_deref(),
        spawn.effort.as_deref(),
        &spawn.args,
        spawn.permission,
    );

    // Agent-spawned session: check if model/effort exceeds the no-confirm allowlist (avoid auto-spawning high-cost sessions).
    let mut spawn = spawn;
    if parent.is_some() && spawn.inherit_from.is_none() {
        // Tight quota or unavailable auth: switch to a fallback agent or reject directly.
        let quotas = spawn_quotas.unwrap_or_default();
        let fallback =
            cfg.fallback_with_models(&cfg.handoff.fallback, &role, spawn.model.as_deref());
        match crate::quota_watch::check_spawn_quota(
            &kind,
            resolved.model.as_deref(),
            &quotas,
            &spawn_auth,
            &fallback,
            warn,
            now_millis(),
        ) {
            crate::quota_watch::SpawnQuota::Ok(n) => {
                if let Some(n) = n {
                    spawn_note = Some(match spawn_note.take() {
                        Some(prev) => format!("{prev}; {n}"),
                        None => n,
                    });
                }
            }
            crate::quota_watch::SpawnQuota::Fallback(k, m, n) => {
                kind = k;
                if m.is_some() {
                    spawn.model = m;
                }
                spawn_note = Some(match spawn_note.take() {
                    Some(prev) => format!("{prev}; {n}"),
                    None => n,
                });
                resolved = cfg.resolve(
                    &kind,
                    &role,
                    spawn.model.as_deref(),
                    spawn.effort.as_deref(),
                    &spawn.args,
                    spawn.permission,
                );
            }
            crate::quota_watch::SpawnQuota::Reject(e) => {
                overrides.refuse(Refusal::Quota {
                    agent: kind.clone(),
                    warn_percent: warn,
                });
                let e = format!("{e} To start it automatically after the reset, retry with `defer_until_quota: true`.");
                let _ = reply.send(Frame::error(e));
                return;
            }
        }
    }
    // When `parent` is set, check child agent depth, concurrency, and tree-wide budget limits.
    let mut parent_remaining_usd: Option<f64> = None;
    if let Some(pid) = &parent {
        let inner = lock(&shared.inner);
        if spawn.inherit_from.is_none() {
            let depth = if inner.state.sessions.contains_key(pid) {
                inner.state.session_depth(pid).saturating_add(1)
            } else {
                1
            };
            if let Some(max_depth) = cfg.limits.max_depth {
                if depth > max_depth {
                    let _ = reply.send(Frame::error(tr!(
                        "超過子 agent 層數上限 max_depth：目前第 {depth} 層 (上限 {max_depth})",
                        depth = depth,
                        max_depth = max_depth
                    )));
                    return;
                }
            }
            {
                let max_children = cfg
                    .limits
                    .max_children
                    .unwrap_or_else(|| cfg.agent_spawn.max_live_children());
                let live_children = inner.state.live_children_count(pid);
                if live_children >= max_children {
                    overrides.refuse(Refusal::ChildLimit);
                    let _ = reply.send(Frame::error(tr!(
                        "已達直接子 agent 數量上限 max_children：目前 {live_children} 個執行中 (上限 {max_children})",
                        live_children = live_children,
                        max_children = max_children
                    )));
                    return;
                }
            }
            if let Some(tree_usd) = cfg.limits.tree_usd {
                let tree_spent = inner.state.tree_cost_usd(pid);
                if tree_spent >= tree_usd {
                    let _ = reply.send(Frame::error(tr!(
                        "已達整棵樹成本上限 tree_usd：目前已花費 ${spent} (上限 ${limit})",
                        spent = format!("{tree_spent:.2}"),
                        limit = format!("{tree_usd:.2}")
                    )));
                    return;
                }
            }
        }
        if let Some(p_sess) = inner.state.sessions.get(pid) {
            if p_sess.over_budget {
                let _ = reply.send(Frame::error(tr!(
                    "父 session {label} 已達成本上限 session_usd (over_budget)，無法產生子 agent",
                    label = p_sess.label
                )));
                return;
            }
            if let Some(p_limit) = p_sess.budget_usd {
                let rem = (p_limit - p_sess.cost.usd).max(0.0);
                if rem <= 0.0 {
                    let _ = reply.send(Frame::error(tr!(
                        "父 session {label} 剩餘預算 session_usd 為 $0.00 (已花費 ${spent} / 上限 ${limit})，無法產生子 agent",
                        label = p_sess.label,
                        spent = format!("{:.2}", p_sess.cost.usd),
                        limit = format!("{p_limit:.2}")
                    )));
                    return;
                }
                parent_remaining_usd = Some(rem);
            }
        }
    }

    if let Some(pid) = &parent {
        if spawn.inherit_from.is_none() {
            let pol = &cfg.agent_spawn;
            // The confirmation is read by a human even when an agent asked for the spawn.
            let ui = ertangle_core::i18n::ui_scope();
            let check =
                cfg.check_spawn(&role, resolved.model.as_deref(), resolved.effort.as_deref());
            let exceeds = !matches!(check, config::SpawnCheck::Fine);
            let must_ask = pol.confirm() == "always" || (pol.confirm() == "costly" && exceeds);
            if must_ask {
                let reasons = check.reason_text();
                let detail = tr!(
                    "agent {pid} 要建立 {kind} session：model={model} effort={effort}\n原因：{reasons}\n任務：{task}",
                    pid = pid,
                    kind = kind,
                    model = resolved.model.clone().unwrap_or_else(|| tr!("預設")),
                    effort = resolved.effort.clone().unwrap_or_else(|| tr!("預設")),
                    reasons = reasons,
                    task = spawn
                        .prompt
                        .as_deref()
                        .unwrap_or("")
                        .chars()
                        .take(200)
                        .collect::<String>(),
                );
                let d = ask_user(shared, pid, tr!("建立子 agent"), detail, false);
                drop(ui);
                if d.decision == Decision::Deny {
                    let _ = reply.send(Frame::error(tr!(
                        "使用者拒絕 (或逾時未回應)建立這個 session；請改用較便宜的 model／較低的 effort，或請使用者自己建立"
                    )));
                    return;
                }
            } else if let config::SpawnCheck::Exceeds {
                effort_too_high,
                model_not_allowed,
                reasons,
            } = check
            {
                // confirm = never: downgrade effort, reject model directly.
                if model_not_allowed {
                    let _ = reply.send(Frame::error(tr!(
                        "{reasons} (agent_spawn.confirm = never)",
                        reasons = reasons.join("；")
                    )));
                    return;
                }
                if effort_too_high {
                    let max = pol.max_effort().to_string();
                    let n = tr!("effort 已調降為 {max}", max = max);
                    spawn_note = Some(match spawn_note.take() {
                        Some(q) => format!("{q}; {n}"),
                        None => n,
                    });
                    resolved.effort = Some(max);
                }
            }
        }
    }

    // Agent-spawned sessions use a worktree by default (`[agent_spawn] worktree`); skip if not inside a git repo.
    let forced_worktree = !overrides.no_worktree
        && !is_scratch
        && parent.is_some()
        && spawn.inherit_from.is_none()
        && cfg.agent_spawn.worktree()
        && git_toplevel(&cwd).is_some();
    if (spawn.worktree && !is_scratch) || forced_worktree {
        let root = git_toplevel(&cwd).unwrap_or_else(|| cwd.clone());
        match make_worktree(&root, &id) {
            Ok((dir, br)) => {
                repo_root = Some(root.to_string_lossy().to_string());
                cwd = dir;
                branch = Some(br);
            }
            Err(e) => {
                let _ = reply.send(Frame::error(tr!("建立 worktree 失敗：{e}", e = e)));
                return;
            }
        }
    }

    // Child agent permission cannot exceed parent session or configured cap (safeguard, not a security boundary).
    let mut permission = resolved.permission;
    let mut downgraded = None;
    if let Some(pid) = &parent {
        let parent_perm = lock(&shared.inner)
            .state
            .sessions
            .get(pid)
            .map(|p| p.permission);
        let mut cap = parent_perm;
        if let Some(m) = resolved.max_agent_permission {
            cap = Some(cap.map_or(m, |c| c.min_policy(m)));
        }
        if let Some(cap) = cap {
            let clamped = permission.min_policy(cap);
            if clamped != permission {
                downgraded = Some((permission, clamped));
                permission = clamped;
            }
        }
    }
    if let Some(cap) = overrides.permission_cap {
        permission = permission.min_policy(cap);
    }

    // Resolve effective budget limit for this session; child limit cannot exceed config or parent's remaining budget.
    let mut budget_usd = cfg.resolve_budget_usd(&role, spawn.budget_usd);
    if parent.is_some() {
        if let Some(cfg_cap) = resolved.session_usd {
            budget_usd = Some(budget_usd.map_or(cfg_cap, |b| b.min(cfg_cap)));
        }
        if let Some(rem) = parent_remaining_usd {
            budget_usd = Some(budget_usd.map_or(rem, |b| b.min(rem)));
        }
    }

    // A successor still does the same work; nothing of a scratch session is kept.
    let title = spawn
        .inherit_from
        .as_ref()
        .filter(|_| !is_scratch)
        .and_then(|source| {
            let source = shared.resolve_session(source);
            lock(&shared.inner)
                .state
                .sessions
                .get(&source)?
                .title
                .clone()
        });
    let session = Session {
        id: id.clone(),
        title,
        kind: kind.clone(),
        label,
        cwd: cwd.to_string_lossy().to_string(),
        branch,
        role,
        status: SessionStatus::Starting,
        model: resolved.model.clone(),
        cost: Default::default(),
        parent: parent.clone(),
        created_ms: now_millis(),
        transport: String::new(),
        status_note: None,
        repo_root,
        context: None,
        native_id: None,
        permission,
        budget_usd,
        over_budget: false,
        limit_hit: None,
        token_limit: None,
        token_limit_manual: false,
        handed_off_to: None,
        scratch: is_scratch,
        remote_parent,
        last_turn_ms: None,
        quota_wait: None,
        quota_streak: None,
        prompt_suggestion: None,
        merged_tip: None,
        effort: resolved.effort.clone(),
        slash_commands: Vec::new(),
        command_info: Vec::new(),
        active_tools: Vec::new(),
        bg_procs: Vec::new(),
        tool_calls: 0,
        ended_ms: None,
        channels: spawn
            .channels
            .iter()
            .filter_map(|c| ertangle_core::normalize_channel(c))
            .collect(),
    };
    shared.emit(Event::SessionStarted {
        session: session.clone(),
    });
    // Created only now, so the orphan purge never sees it without a session. Children and handoffs
    // reuse an existing directory.
    let owns_scratch_dir = spawn.scratch && spawn.inherit_from.is_none();
    if owns_scratch_dir {
        if let Err(e) = crate::scratch::create_scratch_dir(&cwd, &spawn.attachments) {
            shared.drop_scratch_session(&id);
            let _ = reply.send(Frame::error(tr!("建立 scratch 目錄失敗：{e}", e = e)));
            return;
        }
    }
    let worktree_note = (session.branch.is_some() && spawn.inherit_from.is_none())
        .then(|| shared_worktree_note(&session, &resolved.env));
    let launch = Launch {
        id: id.clone(),
        kind: kind.clone(),
        cwd,
        transport: spawn.transport,
        resolved,
        permission,
        prompt: spawn.prompt.clone(),
        // Handoff briefings are built by ertangle; agent-spawned sessions get their initial prompt from parent; otherwise from user.
        prompt_from: if spawn.inherit_from.is_some() {
            Some(ertangle_core::PROMPT_FROM_ERTANGLE.to_string())
        } else {
            parent.clone()
        },
        attachments: spawn.attachments.clone(),
        resume: None,
        cost_base: Default::default(),
    };
    if overrides.read_only_sandbox {
        // Recorded before launch (and consulted again on resume).
        lock(&shared.inner).review.sandboxed.insert(id.clone());
    }
    match launch_session(shared, launch) {
        Ok(()) => {
            // Handoff: transfer open tasks (or block untransferred Doing tasks on cross-role handoff)
            // before emitting SessionHandedOff so `block_tasks_for_ended_session` isn't skipped by `handed_off_to`.
            if let Some(guard) = handoff_guard {
                let from = guard.from.clone();
                transfer_open_tasks_on_handoff(shared, &from, &id);
                let inherited_cp = {
                    lock(&shared.inner)
                        .state
                        .checkpoints
                        .get(&from)
                        .filter(|c| !c.is_empty())
                        .cloned()
                };
                if let Some(cp) = inherited_cp {
                    shared.emit(Event::CheckpointUpdated {
                        session: id.clone(),
                        checkpoint: cp,
                    });
                }
                shared.file_waiting_queue(&from);
                shared.emit(Event::SessionHandedOff {
                    from: from.clone(),
                    to: id.clone(),
                });
                guard.complete();
                // Unread messages from the old session are already included in the handoff briefing; do not nudge the successor again (T25).
                lock(&shared.inner).pending_nudge.remove(&from);
            }
            // Child sessions run in the same project, so only the first one says it.
            if parent.is_none() {
                note_ignored_project_keys(shared, &id, &global_dir, &cfg_dir);
            }
            // Messages that arrived while it was starting; not every adapter reports the first `Idle`.
            shared.nudge_unread_if_idle(&id);
            let mut note = tr!("已建立 session {id}", id = id);
            if let Some((from, to)) = downgraded {
                note.push_str(&tr!(
                    "(權限由 {from} 調降為 {to}：不得高於父 session／設定上限)",
                    from = from.id(),
                    to = to.id()
                ));
            }
            note.push_str(&format!(
                " kind={} model={}",
                kind.id(),
                session.model.as_deref().unwrap_or("default")
            ));
            if let Some(n) = &worktree_note {
                note.push_str(n);
            }
            if let Some(n) = &spawn_note {
                note.push_str(&tr!("({n})", n = n));
            }
            if forced_worktree && !spawn.worktree {
                note.push_str(&tr!("(依 agent_spawn.worktree 使用獨立 worktree)"));
            }
            if spawn.inherit_from.is_some() {
                note.push_str(&tr!(" (權限：{perm})", perm = permission.id()));
            }
            let _ = reply.send(Frame::ok_note(note));
        }
        Err(e) => {
            drop(handoff_guard);
            // Launch failed: leave no trace. Clean up the newly created worktree and branch, and remove the session.
            // During handoff, the worktree belongs to the source session and must not be deleted just because the new agent failed to start.
            if session.branch.is_some() && spawn.inherit_from.is_none() {
                let repo = session
                    .repo_root
                    .as_deref()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| shared.default_cwd());
                // Clean up failed worktree; ignore if directory does not exist
                let _ = crate::git::remove_worktree(&repo, &session, true);
            }
            shared.emit(Event::SessionRemoved {
                session: id.clone(),
            });
            if owns_scratch_dir {
                shared.discard_scratch(&session);
            }
            let _ = reply.send(Frame::error(tr!("啟動 agent 失敗：{e}", e = e)));
        }
    }
}

/// Tells the user which keys of the project's config are ignored, as the project is not trusted.
pub(crate) fn note_ignored_project_keys(
    shared: &Shared,
    session: &str,
    global_dir: &Path,
    project: &Path,
) {
    let keys = config::Config::ignored_project_keys(global_dir, project);
    if keys.is_empty() {
        return;
    }
    shared.emit(Event::SessionNote {
        session: session.to_string(),
        note: tr!(
            "未信任此專案，已忽略專案設定 {keys}。要套用請在 :settings 開啟「信任此專案」",
            keys = keys.join(", ")
        ),
    });
}

/// Information needed to launch (or resume) an agent process; `Session` itself must already exist in state.
struct Launch {
    id: String,
    kind: ertangle_core::AgentKind,
    cwd: PathBuf,
    transport: ertangle_protocol::Transport,
    resolved: config::Resolved,
    permission: ertangle_core::PermissionPolicy,
    prompt: Option<String>,
    /// Source of initial prompt (`UserPrompt.from`): `None` = user.
    prompt_from: Option<String>,
    attachments: Vec<ertangle_core::Attachment>,
    /// Native agent conversation ID for resuming; `None` starts a fresh conversation.
    resume: Option<String>,
    /// Cost accumulated before resume: when an agent's cost is per-process cumulative, the new process adds this base.
    cost_base: Cost,
}

/// Returns the cost base to carry over when relaunching an existing session's agent process.
///
/// Codex reports thread-cumulative totals across `thread/resume`, so adding a base would double
/// count. Claude Code and ACP-based adapters (Antigravity, Copilot, OpenCode, Custom) report
/// per-process cumulative totals starting at 0, so they carry forward the prior settled cost.
pub(crate) fn relaunch_cost_base(kind: &ertangle_core::AgentKind, cost: Cost) -> Cost {
    match kind {
        ertangle_core::AgentKind::Codex => Cost::default(),
        ertangle_core::AgentKind::ClaudeCode
        | ertangle_core::AgentKind::Antigravity
        | ertangle_core::AgentKind::Copilot
        | ertangle_core::AgentKind::OpenCode
        | ertangle_core::AgentKind::Custom(_) => Cost {
            pending_tokens: 0,
            ..cost
        },
    }
}

/// Outer OS sandbox of a session, `None` when it runs unsandboxed.
fn build_outer_sandbox(
    shared: &Shared,
    id: &str,
    kind: &ertangle_core::AgentKind,
    cwd: &Path,
    cfg: &config::Config,
    cargo_target: Option<PathBuf>,
) -> Option<OuterSandboxSpec> {
    let mode = if lock(&shared.inner).review.sandboxed.contains(id) {
        OuterSandboxMode::ReadOnly
    } else {
        cfg.sandbox.mode()
    };
    if mode == OuterSandboxMode::Off {
        return None;
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let runtime_dir = crate::paths::runtime_dir();
    let mut extra_rw_paths =
        ertangle_adapter::sandbox::default_agent_rw_paths(kind, &home, Some(&runtime_dir));
    extra_rw_paths.extend(cargo_target);
    extra_rw_paths.extend(
        cfg.sandbox
            .extra_rw_paths
            .iter()
            .filter(|p| !p.trim().is_empty())
            .map(PathBuf::from),
    );
    Some(OuterSandboxSpec {
        mode,
        worktree: cwd.to_path_buf(),
        extra_rw_paths,
        allow_network: cfg.sandbox.allow_network(),
    })
}

/// Sandbox for commands the daemon runs on behalf of `s`, the same as the one its agent runs in.
pub(crate) fn session_outer_sandbox(
    shared: &Shared,
    s: &ertangle_core::Session,
) -> Option<OuterSandboxSpec> {
    let cwd = Path::new(&s.cwd);
    let cfg = config::Config::load(&config_dir(), cwd);
    let cargo_target = shared_cargo_target(&cfg, s).map(PathBuf::from);
    build_outer_sandbox(shared, &s.id, &s.kind, cwd, &cfg, cargo_target)
}

/// Shared by spawn and resume: builds `SessionSpec` -> starts adapter -> registers `SessionEntry` -> spawns ingest thread.
/// Emits `Idle` (and initial prompt echo) on success; leaves state untouched on failure so the caller decides how to clean up.
fn launch_session(shared: &Arc<Shared>, launch: Launch) -> anyhow::Result<()> {
    let Launch {
        id,
        kind,
        cwd,
        transport,
        resolved,
        permission,
        prompt,
        prompt_from,
        attachments,
        resume,
        cost_base,
    } = launch;
    // Collaboration instructions (T20): rebuilt on both spawn and resume, since resumed agents do not retain the previous system prompt.
    let system_append = {
        let inner = lock(&shared.inner);
        crate::collab::for_session(&inner.state, &id, &config_dir(), &cwd)
    };
    // After an upgrade, the old daemon's `current_exe()` has ` (deleted)`, which causes the agent's MCP server to fail to start.
    let mcp_exe = crate::current_exe_path().ok();
    let mut env = vec![
        ("ERTANGLE_SESSION".to_string(), id.clone()),
        (
            "ERTANGLE_SOCKET".to_string(),
            socket_path().to_string_lossy().to_string(),
        ),
    ];
    let mut path_prefixes: Vec<String> = Vec::new();
    if let Some(exe) = &mcp_exe {
        env.push((
            "ERTANGLE_BIN".to_string(),
            exe.to_string_lossy().to_string(),
        ));
        if let Some(bin_dir) = exe.parent() {
            path_prefixes.push(bin_dir.to_string_lossy().to_string());
        }
    }
    let venv_dir = cwd.join(".venv");
    let venv_bin = venv_dir.join("bin");
    if venv_bin.is_dir() {
        path_prefixes.push(venv_bin.to_string_lossy().to_string());
        if std::env::var_os("VIRTUAL_ENV").is_none() {
            env.push((
                "VIRTUAL_ENV".to_string(),
                venv_dir.to_string_lossy().to_string(),
            ));
        }
    }
    let node_bin = cwd.join("node_modules").join(".bin");
    if node_bin.is_dir() {
        path_prefixes.push(node_bin.to_string_lossy().to_string());
    }
    if !path_prefixes.is_empty() {
        let current_path = std::env::var("PATH").unwrap_or_default();
        env.push((
            "PATH".to_string(),
            format!("{}:{current_path}", path_prefixes.join(":")),
        ));
    }
    for (k, v) in [
        ("DOTNET_NOLOGO", "1"),
        ("DOTNET_CLI_TELEMETRY_OPTOUT", "1"),
        ("DOTNET_SKIP_FIRST_TIME_EXPERIENCE", "1"),
    ] {
        if std::env::var_os(k).is_none() {
            env.push((k.to_string(), v.to_string()));
        }
    }

    // Agents in worktrees share a single cargo target: avoids redundant builds, and cargo's directory lock
    // serializes builds/tests across workers without saturating CPU. Placed before `resolved.env` so config can override it.
    let loaded_cfg = config::Config::load(&config_dir(), &cwd);
    let shared_target = lock(&shared.inner)
        .state
        .sessions
        .get(&id)
        .and_then(|s| shared_cargo_target(&loaded_cfg, s));
    if let Some(t) = shared_target {
        env.push((CARGO_TARGET_ENV.to_string(), t));
    }
    env.extend(resolved.env.iter().cloned());
    let cargo_target = env
        .iter()
        .find(|(k, _)| k == CARGO_TARGET_ENV)
        .map(|(_, v)| PathBuf::from(v));
    let outer_sandbox = build_outer_sandbox(shared, &id, &kind, &cwd, &loaded_cfg, cargo_target);
    // Suggestions are for a person's input box, which spawned workers do not have.
    let is_top_level = lock(&shared.inner)
        .state
        .sessions
        .get(&id)
        .is_some_and(|s| s.parent.is_none() && s.remote_parent.is_none());
    let (tx, rx) = mpsc::channel();
    let spec = SessionSpec {
        effort: resolved.effort.clone(),
        id: id.clone(),
        kind,
        cwd,
        transport,
        bin: resolved.bin,
        args: resolved.args.clone(),
        model: resolved.model.clone(),
        env,
        permission,
        allowed_tools: resolved.allowed_tools.clone(),
        disallowed_tools: resolved.disallowed_tools.clone(),
        read_only: resolved.read_only,
        sandbox: resolved.sandbox.clone(),
        outer_sandbox,
        mcp_exe,
        system_append,
        initial_prompt: prompt.clone(),
        initial_attachments: attachments.clone(),
        resume,
        prompt_suggestions: loaded_cfg.sessions.prompt_suggestions() && is_top_level,
        prior_usd: cost_base.usd,
        prior_reported_usd: cost_base.reported_usd,
        cols: 120,
        rows: 40,
    };

    let ctl = spawn_adapter(spec, tx)?;
    let transport = ctl.transport().to_string();
    let run = new_id("run");
    {
        // Register before emitting Idle: late events from an old process are blocked from this moment on (see ingest thread below).
        let mut inner = lock(&shared.inner);
        if let Some(s) = inner.state.sessions.get_mut(&id) {
            s.transport = transport.clone();
        }
        inner.sessions.insert(
            id.clone(),
            SessionEntry {
                ctl: Arc::from(ctl),
                run: run.clone(),
            },
        );
    }
    let has_initial_prompt = prompt.as_deref().is_some_and(|p| !p.trim().is_empty());
    shared.emit(Event::SessionStatus {
        session: id.clone(),
        status: if has_initial_prompt {
            SessionStatus::Busy
        } else {
            SessionStatus::Idle
        },
    });
    if transport != "pty" {
        if let Some(prompt) = prompt.as_deref().filter(|p| !p.trim().is_empty()) {
            shared.emit(Event::UserPrompt {
                session: id.clone(),
                text: with_attachment_summary(prompt, &attachments),
                from: prompt_from.clone(),
                pending: false,
                sent_ms: None,
                shell: false,
            });
        }
    }
    if prompt_from.is_none() {
        if let Some(prompt) = prompt.as_deref() {
            shared.title_from_prompt(&id, prompt);
        }
    }

    let shared_worker = shared.clone();
    std::thread::spawn(move || {
        for mut ev in rx {
            // This session was resumed into a new process: late events (especially `Exited`) from the old process must not be applied,
            // otherwise the newly resumed session would be marked exited and lose its new control handle.
            // `ingest_from` checks again under the lock that applies the event.
            let superseded = lock(&shared_worker.inner).is_replaced_run(&id, &run);
            if superseded {
                break;
            }
            if let AgentEvent::Cost(c) = &mut ev {
                c.accumulate(cost_base);
            }
            shared_worker.ingest_from(&id, Some(&run), ev);
        }
    });
    Ok(())
}

/// Resume: reconnects an exited or archived session to its original native agent conversation under the same ertangle session id.
pub(crate) fn resume_session(
    shared: &Arc<Shared>,
    sid_or_label: &str,
    prompt: Option<String>,
    prompt_from: Option<String>,
) -> anyhow::Result<String> {
    let resumed = {
        let _guard = lock(&shared.resume_lock);
        resume_session_locked(
            shared,
            sid_or_label,
            prompt,
            prompt_from,
            ResumeKind::Manual,
        )?
    };
    Ok(shared.deliver_resumed(resumed))
}

/// A session that was just resumed, with what still has to be sent to it.
pub(crate) struct Resumed {
    pub(crate) sid: SessionId,
    pub(crate) label: String,
    pub(crate) undelivered: Option<Vec<PendingPrompt>>,
}

/// [`resume_session`] for a caller holding `resume_lock`, which every path that launches a
/// resumed agent or ends a quota wait takes. The daemon's own kinds need a wait to still be there.
pub(crate) fn resume_session_locked(
    shared: &Arc<Shared>,
    sid_or_label: &str,
    prompt: Option<String>,
    prompt_from: Option<String>,
    kind: ResumeKind,
) -> anyhow::Result<Resumed> {
    let Some((mut s, is_archived)) = lock(&shared.inner)
        .state
        .resolve_resumable_session(sid_or_label)
    else {
        bail!(
            "{}",
            tr!("找不到 session {session}", session = sid_or_label)
        );
    };
    let sid = s.id.clone();
    if lock(&shared.inner).handing_off.contains(&sid) {
        bail!("{}", tr!("{label} 正在交接，不能接續", label = s.label));
    }
    // Killed, removed or resumed since the daemon picked it.
    if kind != ResumeKind::Manual && s.quota_wait.is_none() {
        bail!("{}", tr!("{label} 已不在等待額度", label = s.label));
    }
    if s.status.is_live() && !is_archived && !shared.is_dormant(&sid) {
        bail!("{}", tr!("{label} 仍在執行，不需要接續", label = s.label));
    }
    let _slot = match s.scratch {
        true => {
            let slot = shared.reserve_scratch(&sid).map_err(anyhow::Error::msg)?;
            // The sweep may have removed it before the place was claimed.
            if lock(&shared.inner)
                .state
                .resolve_resumable_session(&sid)
                .is_none()
            {
                bail!(
                    "{}",
                    tr!("找不到 session {session}", session = sid_or_label)
                );
            }
            Some(slot)
        }
        false => None,
    };
    let Some(native_id) = s.native_id.clone() else {
        bail!(
            "{}",
            tr!(
                "{label} 沒有可接續的對話 id (PTY、舊版 log，或 agent 還沒回報就結束了)；請改用交接 (handoff)",
                label = s.label
            )
        );
    };
    let mut cwd = PathBuf::from(&s.cwd);
    if !cwd.is_dir() {
        if let Some(root) = s
            .repo_root
            .as_deref()
            // A scratch session never moves into the project it belongs to.
            .filter(|_| !s.scratch)
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
        {
            if let Some(branch) = &s.branch {
                // Running in the main repo instead would lose the branch record, so the
                // worker could never be merged again.
                crate::git::restore_worktree(&root, &cwd, branch)
                    .map_err(|e| anyhow::anyhow!(tr!("建立 worktree 失敗：{e}", e = e)))?;
            } else {
                cwd = root;
                s.cwd = cwd.to_string_lossy().to_string();
            }
        } else {
            bail!(
                "{}",
                tr!(
                    "{label} 的工作目錄 {cwd} 已不存在，無法接續",
                    label = s.label,
                    cwd = s.cwd
                )
            );
        }
    }
    // After handoff, old and new sessions share a worktree; prevent two agents from editing the same directory concurrently.
    if let Some(user) = s
        .branch
        .as_ref()
        .and_then(|_| shared.cwd_running_by_other(&s))
    {
        bail!(
            "{}",
            tr!(
                "worktree 正由 {user} 使用，不能接續 {label}",
                user = user,
                label = s.label
            )
        );
    }
    // Reload bin, args, env, and tool limits from config; keep the session's original model and permission.
    let mut resolved = config::Config::load(&config_dir(), &cwd).resolve(
        &s.kind,
        &s.role,
        s.model.as_deref(),
        None,
        &[],
        Some(s.permission),
    );
    resolved.permission = s.permission;
    // Only Codex reports thread-cumulative tokens across `thread/resume`; Claude and ACP adapters
    // report per-process cumulative totals starting at 0, so they carry forward `s.cost`.
    let cost_base = relaunch_cost_base(&s.kind, s.cost);
    if is_archived {
        s.status = SessionStatus::Starting;
        shared.emit(Event::SessionStarted { session: s.clone() });
    }
    let launch = Launch {
        id: sid.clone(),
        kind: s.kind.clone(),
        cwd,
        transport: ertangle_protocol::Transport::Structured,
        resolved,
        permission: s.permission,
        prompt: prompt.filter(|p| !p.trim().is_empty()),
        prompt_from,
        attachments: vec![],
        resume: Some(native_id),
        cost_base,
    };
    // Ends a quota wait before the new process reports, and takes over what it never received.
    let undelivered = shared.take_quota_wait(&sid, kind);
    if let Err(e) = launch_session(shared, launch) {
        shared.restore_quota_wait(&sid, undelivered);
        if is_archived {
            shared.emit(Event::SessionRemoved { session: sid });
        }
        return Err(e);
    }
    // Clear stale notes such as "resumable via :resume".
    if s.status_note.is_some() {
        shared.emit(Event::SessionNote {
            session: sid.clone(),
            note: String::new(),
        });
    }
    Ok(Resumed {
        sid,
        label: s.label,
        undelivered,
    })
}

pub(crate) fn handle_resume(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    prompt: Option<String>,
) {
    match resume_session(shared, &session, prompt, None) {
        Ok(label) => {
            let _ = reply.send(Frame::ok_note(tr!("已接續 {label}", label = label)));
        }
        Err(e) => {
            let _ = reply.send(Frame::error(tr!(
                "接續 {session} 失敗：{e}",
                session = session,
                e = e
            )));
        }
    }
}

/// Reset context: kills the agent process and restarts with a fresh native conversation (without resume) under the same ertangle session id.
/// Rejected while busy or awaiting approval unless `force` is set; returns the label on success.
pub(crate) fn clear_session(
    shared: &Arc<Shared>,
    session: &str,
    force: bool,
) -> anyhow::Result<String> {
    let Some((sid, ctl)) = shared.control(session) else {
        bail!(
            "{}",
            tr!("找不到執行中的 session {session}", session = session)
        );
    };
    let Some(s) = lock(&shared.inner).state.sessions.get(&sid).cloned() else {
        bail!(
            "{}",
            tr!("找不到執行中的 session {session}", session = session)
        );
    };
    if matches!(
        s.status,
        SessionStatus::Busy | SessionStatus::WaitingApproval | SessionStatus::Starting
    ) && !force
    {
        bail!(
            "{}",
            tr!("{label} 正忙碌，請先中斷或使用 force", label = s.label)
        );
    }
    let cwd = PathBuf::from(&s.cwd);
    if !cwd.is_dir() {
        bail!(
            "{}",
            tr!(
                "{label} 的工作目錄 {cwd} 已不存在",
                label = s.label,
                cwd = s.cwd
            )
        );
    }
    shared.wake_if_sleeping(&sid, &ctl);
    // Kill old process on session clear; ignore kill error
    let _ = ctl.kill();
    // Remove control handle first: late events (including `Exited`) from the old process will be blocked by `launch_session`'s run generation check.
    lock(&shared.inner).sessions.remove(&sid);
    shared.emit(Event::SessionCleared {
        session: sid.clone(),
    });
    let resolved = config::Config::load(&config_dir(), &cwd).resolve(
        &s.kind,
        &s.role,
        s.model.as_deref(),
        None,
        &[],
        Some(s.permission),
    );
    let transport = if s.transport == "pty" {
        ertangle_protocol::Transport::Pty
    } else {
        ertangle_protocol::Transport::Structured
    };
    let launch = Launch {
        id: sid.clone(),
        kind: s.kind.clone(),
        cwd,
        transport,
        permission: s.permission,
        resolved,
        prompt: None,
        prompt_from: None,
        attachments: vec![],
        resume: None,
        cost_base: Default::default(),
    };
    if let Err(e) = launch_session(shared, launch) {
        // Old process is dead and new one failed to start: mark as exited to avoid leaving a phantom live session.
        shared.emit(Event::SessionExited {
            session: sid.clone(),
            code: None,
        });
        shared.block_tasks_for_ended_session(&sid, "exited");
        return Err(e);
    }
    shared.emit(Event::SessionNote {
        session: sid,
        note: tr!("上下文已重設"),
    });
    Ok(s.label)
}

pub(crate) fn handle_clear(shared: &Arc<Shared>, reply: &ClientTx, session: String, force: bool) {
    match clear_session(shared, &session, force) {
        Ok(label) => {
            let _ = reply.send(Frame::ok_note(tr!(
                "已重設 {label} 的上下文",
                label = label
            )));
        }
        Err(e) => {
            let _ = reply.send(Frame::error(tr!(
                "重設 {session} 失敗：{e}",
                session = session,
                e = e
            )));
        }
    }
}

/// Actually sends a prompt to the target session (shared by `handle_prompt` and queue auto-dispatch).
pub(crate) fn send_prompt(
    shared: &Arc<Shared>,
    sid: &str,
    text: &str,
    attachments: &[ertangle_core::Attachment],
    from: Option<&str>,
) -> anyhow::Result<()> {
    send_prompt_sent_at(shared, sid, text, attachments, from, None)
}

/// [`send_prompt`] for a prompt that was sent at `sent_ms` and waited in the queue since.
pub(crate) fn send_prompt_sent_at(
    shared: &Arc<Shared>,
    sid: &str,
    text: &str,
    attachments: &[ertangle_core::Attachment],
    from: Option<&str>,
    sent_ms: Option<u64>,
) -> anyhow::Result<()> {
    shared.wake_dormant(&shared.resolve_session(sid))?;
    let Some((sid, ctl)) = shared.control(sid) else {
        anyhow::bail!("{}", tr!("找不到 session {session}", session = sid));
    };
    shared.wake_if_sleeping(&sid, &ctl);
    let (is_pty, was_idle, turn_running) = {
        let inner = lock(&shared.inner);
        let sess = inner.state.sessions.get(&sid);
        let status = sess.map(|s| s.status);
        (
            sess.is_some_and(|s| s.transport == "pty"),
            status == Some(SessionStatus::Idle),
            matches!(
                status,
                Some(SessionStatus::Busy | SessionStatus::WaitingApproval)
            ),
        )
    };
    let shown = with_attachment_summary(text, attachments);
    if !is_pty {
        // Sent while a turn runs: the agent takes it later (Claude between tool calls, ACP after
        // the turn), so it stays pending until the agent echoes it or the turn ends. Any other
        // status (Starting, Failed, just woken) has no turn to wait for: shown at once.
        shared.emit(Event::UserPrompt {
            session: sid.clone(),
            text: shown.clone(),
            from: from.map(str::to_string),
            pending: turn_running,
            sent_ms,
            shell: false,
        });
        if was_idle {
            shared.emit(Event::SessionStatus {
                session: sid.clone(),
                status: SessionStatus::Busy,
            });
        }
    }
    if let Err(e) = ctl.send_input_with(text, attachments) {
        if !is_pty {
            if turn_running {
                // Settle the pending row now so the note below follows it.
                shared.emit(Event::PromptDelivered {
                    session: sid.clone(),
                    text: shown,
                    new_turn: false,
                });
            }
            shared.emit(Event::Output {
                session: sid.clone(),
                text: format!("⚠ {}\n", tr!("上面這則訊息未送出：{e}", e = e)),
            });
        }
        if !is_pty && was_idle {
            // No turn ran, so the prompt cache is as old as before. Only `Busy` -> `Idle` moves
            // the idle clock in clients, log replay and `ertangle stats`, older ones included:
            // going through `Starting` keeps it.
            for status in [SessionStatus::Starting, SessionStatus::Idle] {
                shared.emit(Event::SessionStatus {
                    session: sid.clone(),
                    status,
                });
            }
        }
        return Err(e);
    }
    Ok(())
}

pub(crate) fn handle_prompt(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    text: String,
    attachments: Vec<ertangle_core::Attachment>,
    queue: bool,
) {
    if let Err(e) = shared.wake_dormant(&shared.resolve_session(&session)) {
        let _ = reply.send(Frame::error(tr!("喚醒失敗：{e}", e = e)));
        return;
    }
    let Some((sid, _)) = shared.control(&session) else {
        let sid = shared.resolve_session(&session);
        if let Some(note) = shared.queue_for_waiting(&sid, &text, &attachments) {
            // The prompt is queued either way; a client that is gone does not need the note.
            let _ = reply.send(note);
            return;
        }
        let resumable = lock(&shared.inner)
            .state
            .sessions
            .get(&sid)
            .map(|s| s.native_id.is_some());
        let msg = match resumable {
            Some(true) => {
                tr!(
                    "{session} 已結束；可用 :resume (或 `ertangle resume`)接續原對話",
                    session = session
                )
            }
            Some(false) => tr!("{session} 已結束，且沒有可接續的對話 id", session = session),
            None => tr!("找不到 session {session}", session = session),
        };
        let _ = reply.send(Frame::error(msg));
        return;
    };
    // Over budget (T17): reject both immediate sends and queuing; already-queued items stay until the limit is raised.
    if shared.still_over_limit(&sid) {
        let help = lock(&shared.inner)
            .state
            .sessions
            .get(&sid)
            .map(crate::limits::limit_help)
            .unwrap_or_default();
        let _ = reply.send(Frame::error(help));
        return;
    }
    let mut clean_attachments = attachments;
    lock(&shared.inner).consecutive_wait_timeouts.remove(&sid);
    let raw_text = clean_attachments
        .iter()
        .find_map(|a| a.raw_prompt.clone())
        .unwrap_or_else(|| text.clone());
    for a in &mut clean_attachments {
        a.raw_prompt = None;
    }
    // Taken up front so concurrent prompts cannot both attach it; restored if this one is rejected.
    let pending = lock(&shared.shell_history).take_pending_prompt(&sid);
    // Without the shell output that may be put in front of it.
    let typed = text.clone();
    let text = match pending.as_ref().map(|p| p.prefix()) {
        Some(prefix) if text.trim().is_empty() => prefix,
        Some(prefix) => format!("{prefix}\n\n{text}"),
        None => text,
    };
    let restore_pending = || {
        if let Some(pending) = pending {
            lock(&shared.shell_history).restore_pending_prompt(pending);
        }
    };

    if queue {
        let (send_now, enqueue_res) = {
            let mut inner = lock(&shared.inner);
            let is_idle = inner
                .state
                .sessions
                .get(&sid)
                .is_some_and(|s| s.status == SessionStatus::Idle);
            let q_empty = inner.queues.get(&sid).is_none_or(|q| q.is_empty());
            if is_idle && q_empty {
                (true, Ok(Vec::new()))
            } else {
                let q = inner.queues.entry(sid.clone()).or_default();
                if q.len() >= MAX_QUEUE_LEN {
                    (
                        false,
                        Err(tr!("排隊已滿 (上限 {max} 則)", max = MAX_QUEUE_LEN)),
                    )
                } else {
                    q.push_back(QueuedPrompt {
                        sent_ms: Some(ertangle_core::now_millis()),
                        from: None,
                        text: text.clone(),
                        attachments: clean_attachments.clone(),
                        raw_text,
                    });
                    let items: Vec<String> = q.iter().map(|p| p.raw_text.clone()).collect();
                    (false, Ok(items))
                }
            }
        };
        if !send_now {
            match enqueue_res {
                Ok(items) => {
                    let n = items.len();
                    shared.title_from_prompt(&sid, &typed);
                    shared.emit(Event::QueueChanged {
                        session: sid,
                        items,
                    });
                    let _ = reply.send(Frame::ok_note(tr!(
                        "已排隊 (共 {n} 則，閒下來自動送出)",
                        n = n
                    )));
                }
                Err(msg) => {
                    restore_pending();
                    let _ = reply.send(Frame::error(msg));
                }
            }
            return;
        }
    }

    match send_prompt(shared, &sid, &text, &clean_attachments, None) {
        Ok(()) => {
            shared.title_from_prompt(&sid, &typed);
            let _ = reply.send(Frame::ok());
        }
        Err(e) => {
            restore_pending();
            let _ = reply.send(Frame::error(tr!("送 prompt 失敗：{e}", e = e)));
        }
    }
}

/// Maximum wall-clock time for a shell command started by `Request::Exec`.
const EXEC_TIMEOUT: Duration = Duration::from_secs(60);
/// Output caps: 64 KB and 200 lines, whichever is hit first.
const EXEC_MAX_BYTES: usize = 64 * 1024;
const EXEC_MAX_LINES: usize = 200;

/// Result of a shell command run in a session's working directory.
pub(crate) struct ShellOutcome {
    pub(crate) output: String,
    /// `output` redacted before truncation, for history and prompt attachments.
    pub(crate) redacted_output: String,
    /// Exit code as text, or `timeout` / `?` when unavailable.
    pub(crate) code: String,
    /// Numeric exit code when the process exited normally.
    pub(crate) exit_code: Option<i32>,
    pub(crate) timed_out: bool,
    pub(crate) spawn_error: Option<String>,
}

/// Trim a captured output to the configured byte/line caps without splitting a UTF-8 character.
fn truncate_shell_output(mut text: String) -> String {
    let mut truncated = false;
    if text.len() > EXEC_MAX_BYTES {
        let mut end = EXEC_MAX_BYTES;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        truncated = true;
    }
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() > EXEC_MAX_LINES {
        if let Some(sub) = lines.get(..EXEC_MAX_LINES) {
            text = sub.join("\n");
        }
        truncated = true;
    }
    if truncated {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("...(truncated)");
    }
    text
}

/// Drain a child pipe into a byte vector while optionally mirroring chunks into `live_buf`.
pub(crate) fn drain_pipe(pipe: Option<impl Read>, live_buf: Option<LiveOutputBuffer>) -> Vec<u8> {
    let mut bytes = Vec::new();
    let Some(mut pipe) = pipe else {
        return bytes;
    };
    let mut chunk = [0u8; 4096];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if let Some(slice) = chunk.get(..n) {
                    bytes.extend_from_slice(slice);
                    if let Some(ref live) = live_buf {
                        live.append(slice);
                    }
                }
            }
        }
    }
    bytes
}

/// Run `sh -c <command>` in `cwd` with a custom timeout (used in tests).
#[cfg(test)]
pub(crate) fn run_shell_in_timeout(
    cwd: &str,
    session: &str,
    command: &str,
    sandbox: Option<&OuterSandboxSpec>,
    timeout: Duration,
) -> ShellOutcome {
    run_shell_in_timeout_with_live(cwd, session, command, sandbox, timeout, None)
}

pub(crate) fn run_shell_in_timeout_with_live(
    cwd: &str,
    session: &str,
    command: &str,
    sandbox: Option<&OuterSandboxSpec>,
    timeout: Duration,
    live_buf: Option<LiveOutputBuffer>,
) -> ShellOutcome {
    let spawn_failed = |e: String| ShellOutcome {
        output: String::new(),
        redacted_output: String::new(),
        code: "?".into(),
        exit_code: None,
        timed_out: false,
        spawn_error: Some(e),
    };
    let args = vec!["-c".to_string(), command.to_string()];
    let (prog, args) = match maybe_wrap_command("sh", args, sandbox) {
        Ok(wrapped) => wrapped,
        Err(e) => return spawn_failed(e.to_string()),
    };
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("ERTANGLE_SESSION", session);

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return spawn_failed(e.to_string()),
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_live = live_buf.clone();
    let out_reader = std::thread::spawn(move || drain_pipe(stdout, out_live));
    let err_reader = std::thread::spawn(move || drain_pipe(stderr, live_buf));
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                timed_out = true;
                #[cfg(unix)]
                {
                    if ertangle_adapter::signal_pgid(child.id(), "-KILL").is_err() {
                        // Force-kill child process on command timeout; ignore kill result
                        let _ = child.kill();
                    }
                }
                #[cfg(not(unix))]
                {
                    // Force-kill child process on command timeout; ignore kill result
                    let _ = child.kill();
                }
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break None,
        }
    };
    let out_bytes = out_reader.join().unwrap_or_default();
    let err_bytes = err_reader.join().unwrap_or_default();
    let mut combined = out_bytes;
    if !err_bytes.is_empty() {
        if !combined.is_empty() && !combined.ends_with(b"\n") {
            combined.push(b'\n');
        }
        combined.extend_from_slice(&err_bytes);
    }
    let combined = String::from_utf8_lossy(&combined).into_owned();
    // Redact first: a secret split by truncation would no longer match.
    let redacted_output = truncate_shell_output(redact_secrets(&combined));
    let output = truncate_shell_output(combined);
    let exit_code = if timed_out {
        None
    } else {
        status.and_then(|s| s.code())
    };
    let code = if timed_out {
        "timeout".to_string()
    } else {
        exit_code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "?".to_string())
    };
    ShellOutcome {
        output,
        redacted_output,
        code,
        exit_code,
        timed_out,
        spawn_error: None,
    }
}

/// Transcript rendering for a shell command: fenced output plus the exit code.
fn format_shell_transcript(output: &str, code: &str) -> String {
    if output.trim().is_empty() {
        format!("`[exit {code}]`")
    } else {
        format!("```text\n{output}\n```\n[exit {code}]")
    }
}

/// Execute a shell command in a session's cwd (T74, T118). Runs on a background thread so a slow
/// command never blocks other daemon requests; records bounded redacted history for MCP queries
/// and optionally queues a redacted summary for the session's next prompt (`!! <cmd>`).
///
/// The command runs in the session's sandbox, narrowed by the sandbox of `caller` (the session that
/// asked), so that an agent cannot use the unsandboxed daemon to leave its own.
pub(crate) fn handle_exec(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    command: String,
    attach_to_prompt: bool,
    caller: Option<String>,
) {
    let command = command.trim();
    if command.is_empty() {
        let _ = reply.send(Frame::error(tr!("命令不可為空")));
        return;
    }
    let sid = shared.resolve_session(&session);
    let find = |id: &str| {
        let state = &lock(&shared.inner).state;
        state
            .sessions
            .get(id)
            .or_else(|| state.archived_sessions.get(id))
            .cloned()
    };
    let Some(target) = find(&sid) else {
        let _ = reply.send(Frame::error(tr!(
            "找不到 session {session}",
            session = session
        )));
        return;
    };
    let cwd = target.cwd.clone();
    if !Path::new(&cwd).is_dir() {
        let _ = reply.send(Frame::error(tr!("找不到工作目錄：{cwd}", cwd = cwd)));
        return;
    }

    let mut sandbox = session_outer_sandbox(shared, &target);
    let caller_sandbox = caller
        .filter(|c| *c != sid)
        .and_then(|c| find(&c))
        .and_then(|c| session_outer_sandbox(shared, &c));
    if let Some(outer) = caller_sandbox {
        sandbox = Some(outer.narrow(sandbox, Path::new(&cwd)));
    }

    let prefix = if attach_to_prompt { "!!" } else { "!" };
    shared.emit(Event::UserPrompt {
        session: sid.clone(),
        text: format!("{prefix} {command}"),
        from: None,
        pending: false,
        sent_ms: None,
        shell: true,
    });

    let (exec_id, live_buf) =
        lock(&shared.shell_history).start(sid.clone(), command, attach_to_prompt);

    let shared = shared.clone();
    let reply = reply.clone();
    let exec_sid = sid.clone();
    let exec_command = command.to_string();
    std::thread::spawn(move || {
        let outcome = run_shell_in_timeout_with_live(
            &cwd,
            &exec_sid,
            &exec_command,
            sandbox.as_ref(),
            EXEC_TIMEOUT,
            Some(live_buf),
        );
        if let Some(e) = outcome.spawn_error {
            lock(&shared.shell_history).finish(&exec_id, ShellExecStatus::Failed, None, "?", &e);
            shared.emit(Event::Output {
                session: exec_sid,
                text: format!("⚠ {e}\n[exit ?]"),
            });
            let _ = reply.send(Frame::error(tr!("執行命令失敗：{e}", e = e)));
            return;
        }
        let status = if outcome.timed_out {
            ShellExecStatus::TimedOut
        } else {
            ShellExecStatus::Exited
        };
        lock(&shared.shell_history).finish(
            &exec_id,
            status,
            outcome.exit_code,
            &outcome.code,
            &outcome.redacted_output,
        );
        shared.emit(Event::Output {
            session: exec_sid,
            text: format_shell_transcript(&outcome.output, &outcome.code),
        });
        let summary = format!("[exit {}]", outcome.code);
        let note = if outcome.output.trim().is_empty() {
            summary
        } else {
            format!("{}\n{}", outcome.output, summary)
        };
        let note = if outcome.timed_out {
            format!("{note} ({})", tr!("超過 60 秒，已終止"))
        } else {
            note
        };
        let note = if attach_to_prompt {
            format!("{note} ({})", tr!("將附加至下一個 prompt"))
        } else {
            note
        };
        let _ = reply.send(Frame::ok_note(note));
    });
}

/// Query bounded in-memory history of user `!` / `!!` shell executions (T118).
pub(crate) fn handle_shell_history(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    mut query: ShellHistoryQuery,
) {
    query.session = query
        .session
        .filter(|s| !s.is_empty() && s != "*")
        .map(|s| shared.resolve_session(&s));
    let entries = lock(&shared.shell_history).query(&query);
    // A send error only means the querying client disconnected; nobody is left to tell.
    let _ = reply.send(Frame::ShellHistory { entries });
}

pub(crate) fn handle_queue_clear(shared: &Arc<Shared>, reply: &ClientTx, session: String) {
    let sid = shared.resolve_session(&session);
    let (exists, count, had_state) = {
        let mut inner = lock(&shared.inner);
        let exists = inner.state.sessions.contains_key(&sid);
        let count = inner.queues.remove(&sid).map_or(0, |q| q.len());
        let had_state = inner.state.queues.contains_key(&sid);
        (exists, count, had_state)
    };
    if !exists {
        let _ = reply.send(Frame::error(tr!(
            "找不到 session {session}",
            session = session
        )));
        return;
    }
    if count > 0 || had_state {
        shared.emit(Event::QueueChanged {
            session: sid.clone(),
            items: Vec::new(),
        });
    }
    // Messages held back by the queue have nothing left to wait for.
    shared.nudge_unread_if_idle(&sid);
    let _ = reply.send(Frame::ok_note(tr!(
        "已清空 {count} 則排隊 prompt",
        count = count
    )));
}

pub(crate) fn handle_queue_pop(shared: &Arc<Shared>, reply: &ClientTx, session: String) {
    let sid = shared.resolve_session(&session);
    let (exists, popped) = {
        let mut inner = lock(&shared.inner);
        if !inner.state.sessions.contains_key(&sid) {
            (false, None)
        } else {
            let item = inner.queues.get_mut(&sid).and_then(|q| q.pop_back());
            let items: Vec<String> = inner
                .queues
                .get(&sid)
                .map(|q| q.iter().map(|p| p.raw_text.clone()).collect())
                .unwrap_or_default();
            if items.is_empty() {
                inner.queues.remove(&sid);
            }
            (true, item.map(|p| (p.raw_text, items)))
        }
    };
    if !exists {
        let _ = reply.send(Frame::error(tr!(
            "找不到 session {session}",
            session = session
        )));
        return;
    }
    match popped {
        Some((raw_text, items)) => {
            let is_empty = items.is_empty();
            shared.emit(Event::QueueChanged {
                session: sid.clone(),
                items,
            });
            // Messages held back by the queue have nothing left to wait for.
            if is_empty {
                shared.nudge_unread_if_idle(&sid);
            }
            let _ = reply.send(Frame::ok_note(raw_text));
        }
        None => {
            let _ = reply.send(Frame::ok());
        }
    }
}

/// Prompt echo for the transcript: original text followed by a one-line summary for each attachment.
fn with_attachment_summary(text: &str, atts: &[ertangle_core::Attachment]) -> String {
    let mut out = text.to_string();
    for a in atts {
        out.push('\n');
        out.push_str(&a.summary());
    }
    out
}

/// Handoff: stops the old session, builds a briefing, and hands off to a new agent reusing the same working directory.
#[expect(
    clippy::too_many_arguments,
    reason = "處理交接處理程序需要多項設定與狀態參數"
)]
pub(crate) fn handle_handoff(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    kind: ertangle_core::AgentKind,
    model: Option<String>,
    effort: Option<String>,
    note: Option<String>,
    role: Option<Role>,
    parent: Option<ParentChange>,
    force: bool,
) {
    let sid = shared.resolve_session(&session);
    let Some(src) = lock(&shared.inner).state.sessions.get(&sid).cloned() else {
        // Clear any pre-inserted guard (e.g. from `quota_watch`) so it never leaks.
        lock(&shared.inner).handing_off.remove(&sid);
        let _ = reply.send(Frame::error(tr!(
            "找不到 session {session}",
            session = session
        )));
        return;
    };

    let old_role = src.role.clone();
    let old_parent = src.parent.clone();
    let new_role = role.unwrap_or_else(|| old_role.clone());
    let new_parent = match parent {
        Some(ParentChange::None) => None,
        Some(ParentChange::Session(pid)) => Some(shared.resolve_session(&pid)),
        Some(ParentChange::Keep) => old_parent.clone(),
        None => {
            if new_role == Role::Coordinator {
                None
            } else {
                old_parent.clone()
            }
        }
    };
    let role_changed = new_role != old_role;

    // Check demotion guard (Decision 6): reject demoting a coordinator with live child sessions unless `force` is set
    let live_children: Vec<Session> = {
        let inner = lock(&shared.inner);
        inner
            .state
            .sessions
            .values()
            .filter(|s| s.parent.as_deref() == Some(&sid) && s.status.is_live())
            .cloned()
            .collect()
    };
    if old_role == Role::Coordinator
        && new_role != Role::Coordinator
        && !live_children.is_empty()
        && !force
    {
        lock(&shared.inner).handing_off.remove(&sid);
        let _ = reply.send(Frame::error(tr!(
            "無法將仍有執行中子 session 的 coordinator 降級；請先結束子 session 或加上 --force"
        )));
        return;
    }

    // Suppress task-blocking on the old session's exit until handoff finishes transferring tasks.
    {
        // Under the resume lock, so the daemon cannot be resuming it meanwhile.
        let _guard = lock(&shared.resume_lock);
        lock(&shared.inner).handing_off.insert(sid.clone());
    }

    // Promote worker to coordinator (Decision 5):
    // unfinished tasks assigned to the old session return to `todo` (unassigned), and send `TASK_BLOCKED` to the old parent
    if role_changed && new_role == Role::Coordinator {
        if let Some(parent_id) = &old_parent {
            let open_tasks: Vec<Task> = {
                let inner = lock(&shared.inner);
                inner
                    .state
                    .tasks
                    .values()
                    .filter(|t| t.assignee.as_deref() == Some(&sid) && t.status != TaskStatus::Done)
                    .cloned()
                    .collect()
            };
            for mut task in open_tasks {
                task.status = TaskStatus::Todo;
                task.assignee = None;
                task.updated_ms = now_millis();
                shared.emit(Event::TaskChanged { task: task.clone() });
                let body = format!("TASK_BLOCKED {} promoted to coordinator by user", task.id);
                // Notify parent when promoting session to coordinator; ignore if parent no longer exists
                let _ = shared.deliver_message(
                    Some(sid.clone()),
                    Target::Direct(parent_id.clone()),
                    MsgKind::Chat,
                    body,
                    None,
                );
            }
        }
    }

    // Stop the old agent if still running so two agents do not edit the same directory concurrently.
    if let Some((_, ctl)) = shared.control(&sid) {
        // Remove control handle first, so a limit the old agent still reports starts no quota wait.
        lock(&shared.inner).sessions.remove(&sid);
        // Kill old agent process before promotion; ignore kill error
        let _ = ctl.kill();
        shared.emit(Event::SessionExited {
            session: sid.clone(),
            code: None,
        });
        shared.clear_queue_for_ended(&sid, false);
    }
    let wt = std::path::Path::new(&src.cwd);
    let mut git_note = String::new();
    if src.branch.is_some() && wt.is_dir() {
        if let Err(e) = crate::git::auto_commit_worktree(wt, &src.label) {
            git_note = format!("(auto-commit failed: {e})\n");
        }
    }
    let (_, status) = crate::git::git_status_summary(wt);
    let log = crate::git::git_output(wt, &["log", "--oneline", "-8"])
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let stat = crate::git::git_output(wt, &["diff", "--stat", "HEAD~1", "HEAD"])
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let git_summary = format!(
        "{git_note}Working tree: {status}\nRecent commits:\n{log}\nLast commit changes:\n{stat}\n"
    );
    let brief = {
        let inner = lock(&shared.inner);
        let after = inner.state.inbox_cursors.get(&sid).cloned();
        let unread = inner.state.inbox_for(&sid, after.as_deref());
        crate::handoff::build_handoff_brief(
            &inner.state,
            &src,
            &git_summary,
            note.as_deref(),
            &unread,
            &new_role,
            new_parent.as_deref(),
            &live_children,
        )
    };
    let mut attachments = Vec::new();
    if wt.is_dir() {
        let diff_opts = crate::git::DiffOptions {
            max_lines: Some(200),
            fold_generated: true,
            ..Default::default()
        };
        if let Ok(diff) = crate::git::compute_worktree_diff_with_options(wt, &diff_opts) {
            let text = crate::handoff::cap_handoff_diff(diff);
            attachments.push(ertangle_core::Attachment {
                name: "handoff.diff".into(),
                mime: "text/plain".into(),
                size: text.len() as u64,
                text: Some(text),
                ..Default::default()
            });
        }
    }

    if role_changed {
        shared.emit(Event::SessionNote {
            session: sid.clone(),
            note: tr!(
                "已交接給 {kind} (角色變更為 {role})",
                kind = kind.id(),
                role = new_role.id()
            ),
        });
    } else {
        shared.emit(Event::SessionNote {
            session: sid.clone(),
            note: tr!("已交接給 {kind}", kind = kind.id()),
        });
    }

    // Permission inheritance (Decision 4): do not inherit on role change (including manual bypass); let `handle_spawn` re-resolve for the new role;
    // handoffs without role change (including auto quota handoff) preserve the existing permission.
    let permission = if role_changed {
        None
    } else {
        Some(src.permission)
    };

    handle_spawn(
        shared,
        reply,
        SpawnRequest {
            kind: Some(kind.clone()),
            cwd: Some(src.cwd.clone()),
            label: Some(format!("{}→{}", src.label, kind.id())),
            role: Some(new_role),
            prompt: Some(brief),
            worktree: false,
            transport: Default::default(),
            permission,
            parent: new_parent,
            model,
            effort,
            attachments,
            inherit_from: Some(sid),
            scratch: false,
            args: vec![],
            budget_usd: None,
            channels: Vec::new(),
            project: None,
        },
    );
}

pub(crate) fn handle_budget(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    budget_usd: f64,
) {
    if !budget_usd.is_finite() || budget_usd <= 0.0 {
        let _ = reply.send(Frame::error(tr!("預算上限必須為大於 0 的數字")));
        return;
    }
    let sid = shared.resolve_session(&session);
    let sess = lock(&shared.inner).state.sessions.get(&sid).cloned();
    let Some(s) = sess else {
        let _ = reply.send(Frame::error(tr!(
            "找不到 session {session}",
            session = session
        )));
        return;
    };
    // A cost limit does not lift these, the session would be stopped again at once.
    let lifts = match s.limit_hit.map(|h| h.kind) {
        Some(LimitKind::Tokens) => false,
        Some(LimitKind::TreeUsd) => shared.tree_limit_lifted(&s),
        Some(LimitKind::Usd) | None => true,
    };
    if !lifts {
        let _ = reply.send(Frame::error(crate::limits::limit_help(&s)));
        return;
    }
    if budget_usd <= s.cost.usd {
        let _ = reply.send(Frame::error(tr!(
            "新的上限 (${budget})必須高於目前已花費金額 (${spent})",
            budget = format!("{budget_usd:.2}"),
            spent = format!("{:.2}", s.cost.usd)
        )));
        return;
    }
    lock_set(&shared.budget_warned).remove(&sid);
    shared.emit(Event::SessionBudget {
        session: sid.clone(),
        budget_usd: Some(budget_usd),
    });
    // Resume the cut-off turn, or send queued prompts (T19) and unread messages (T25) held meanwhile.
    shared.resume_after_limit(&sid, s.limit_hit);
    let _ = reply.send(Frame::ok_note(tr!(
        "已將 {label} 的預算上限設為 ${budget}",
        label = s.label,
        budget = format!("{budget_usd:.2}")
    )));
}

/// Sets a session's token limit (`0` = none) and resumes it when the limit had stopped it.
pub(crate) fn handle_token_limit(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    tokens: u64,
) {
    let sid = shared.resolve_session(&session);
    let sess = lock(&shared.inner).state.sessions.get(&sid).cloned();
    let Some(s) = sess else {
        let _ = reply.send(Frame::error(tr!(
            "找不到 session {session}",
            session = session
        )));
        return;
    };
    if s.cost.usd > 0.0 {
        let _ = reply.send(Frame::error(tr!(
            "{label} 會回報成本，請改用美元上限：`ertangle budget {label} <金額>`",
            label = s.label
        )));
        return;
    }
    if s.limit_hit.is_some_and(|h| h.kind != LimitKind::Tokens) {
        let _ = reply.send(Frame::error(crate::limits::limit_help(&s)));
        return;
    }
    let used = s.effective_tokens();
    if tokens > 0 && tokens <= used {
        let _ = reply.send(Frame::error(tr!(
            "新的上限 ({limit}) 必須高於目前用量 ({used})",
            limit = ertangle_core::human_tokens(tokens),
            used = ertangle_core::human_tokens(used)
        )));
        return;
    }
    lock_set(&shared.budget_warned).remove(&sid);
    shared.emit(Event::SessionTokenLimit {
        session: sid.clone(),
        tokens,
        manual: true,
    });
    shared.resume_after_limit(&sid, s.limit_hit);
    let note = if tokens == 0 {
        tr!("已取消 {label} 的 token 上限", label = s.label)
    } else {
        tr!(
            "已將 {label} 的 token 上限設為 {limit}",
            label = s.label,
            limit = ertangle_core::human_tokens(tokens)
        )
    };
    let _ = reply.send(Frame::ok_note(note));
}

pub(crate) fn handle_cancel(shared: &Arc<Shared>, reply: &ClientTx, session: String) {
    match shared.control(&session) {
        Some((_, ctl)) => {
            // Cancel session execution; ignore if process has already exited
            let _ = ctl.cancel();
            let _ = reply.send(Frame::ok());
        }
        None => {
            let _ = reply.send(Frame::error(tr!(
                "找不到 session {session}",
                session = session
            )));
        }
    }
}

pub(crate) fn handle_send_now(shared: &Arc<Shared>, reply: &ClientTx, session: String) {
    let Some((sid, ctl)) = shared.control(&session) else {
        let _ = reply.send(Frame::error(tr!(
            "找不到 session {session}",
            session = session
        )));
        return;
    };
    let (is_pty, has_pending) = {
        let inner = lock(&shared.inner);
        let is_pty = inner
            .state
            .sessions
            .get(&sid)
            .is_some_and(|s| s.transport == "pty")
            || ctl.transport() == "pty";
        let has_pending = inner
            .state
            .pending_prompts
            .get(&sid)
            .is_some_and(|list| !list.is_empty());
        (is_pty, has_pending)
    };
    if is_pty {
        let _ = reply.send(Frame::error(tr!(
            "PTY session 不支援立即送出等待中的提示詞"
        )));
        return;
    }
    if !has_pending {
        let _ = reply.send(Frame::ok_note(tr!("沒有等待送達的提示詞")));
        return;
    }
    match ctl.send_now() {
        Ok(()) => {
            let _ = reply.send(Frame::ok_note(tr!(
                "已中斷目前回合，正在送出等待中的提示詞"
            )));
        }
        Err(e) => {
            let _ = reply.send(Frame::error(e.to_string()));
        }
    }
}

pub(crate) fn handle_remove(shared: &Arc<Shared>, reply: &ClientTx, session: String, force: bool) {
    let sid = shared.resolve_session(&session);
    let sess = lock(&shared.inner).state.sessions.get(&sid).cloned();
    let Some(s) = sess else {
        if let Some(worker) = crate::xhost_spawn::lookup_remote_worker(shared, &session) {
            if worker.scratch {
                // Nothing is left to review, so removing means erasing it over there.
                crate::xhost_spawn::send_cross_kill(shared, reply, worker, true);
                return;
            }
            lock(&shared.xhost).forget_remote_worker(&worker.session_id);
            shared.publish_remote_workers();
            let _ = reply.send(Frame::ok_note(tr!(
                "已停止追蹤主機「{host}」上的遠端 session {id}",
                host = worker.host,
                id = worker.session_id
            )));
        } else {
            let _ = reply.send(Frame::error(tr!(
                "找不到 session {session}",
                session = session
            )));
        }
        return;
    };
    // A live status without a control handle is stale (the agent process is gone but no exit
    // event arrived, e.g. after an ACP prompt timeout); it must not block removal. `Starting` is
    // excluded because the handle is registered slightly after the session record appears.
    let stale =
        s.status.is_live() && s.status != SessionStatus::Starting && shared.control(&sid).is_none();
    if s.status.is_live() && !stale {
        let _ = reply.send(Frame::error(tr!("session 仍在執行，請先結束 (kill)")));
        return;
    }
    // Shared worktree check only applies to sessions with a branch: regular sessions sharing the main repo's
    // cwd is normal, and removing a record touches no files so it should not be blocked by another running session.
    if s.branch.is_some() {
        if let Some(user) = shared.cwd_in_use_by_other(&s) {
            let _ = reply.send(Frame::error(tr!(
                "worktree 仍被 {user} 使用，不能移除",
                user = user
            )));
            return;
        }
    }
    // Shared worktree (handoff): only remove the record while other sessions still reference it; leave worktree and branch for the last one.
    let sharers = if s.branch.is_some() {
        shared.cwd_shared_with(&s)
    } else {
        Vec::new()
    };
    if !sharers.is_empty() {
        if !cancel_wait_to_remove(shared, reply, &s) {
            return;
        }
        shared.emit(Event::SessionRemoved {
            session: sid.clone(),
        });
        lock(&shared.xhost).forget_relay_origin(&sid);
        shared.clear_queue_for_ended(&sid, true);
        let _ = reply.send(Frame::ok_note(tr!(
            "已移除 {label} (worktree 仍由 {sharers} 參照，保留)",
            label = s.label,
            sharers = sharers.join("、")
        )));
        return;
    }
    if s.branch.is_some() {
        let repo = crate::git::session_repo(&shared.default_cwd(), &s);
        if !force {
            if let Some(reason) = crate::git::gc_block_reason(&repo, &s) {
                let _ = reply.send(Frame::error(tr!(
                    "{label} ({reason})：請先 merge，或用 force 強制移除",
                    label = s.label,
                    reason = reason
                )));
                return;
            }
        }
        if !cancel_wait_to_remove(shared, reply, &s) {
            return;
        }
        if let Err(e) = crate::git::remove_worktree(&repo, &s, force) {
            let _ = reply.send(Frame::error(tr!("移除 worktree 失敗：{e}", e = e)));
            return;
        }
    } else if !cancel_wait_to_remove(shared, reply, &s) {
        return;
    }
    shared.emit(Event::SessionRemoved {
        session: sid.clone(),
    });
    lock(&shared.inner).pending_nudge.remove(&sid);
    // A peer's `rm` of a scratch session must still find it was its own.
    if !s.scratch {
        lock(&shared.xhost).forget_relay_origin(&sid);
    }
    shared.clear_queue_for_ended(&sid, true);
    shared.discard_scratch(&s);
    let _ = reply.send(Frame::ok_note(tr!("已移除 {label}", label = s.label)));
}

/// Ends the quota wait `s` had when its removal began, before anything of it is removed, so that
/// the daemon cannot resume it meanwhile. Replies with an error and returns `false` when the
/// daemon was faster.
fn cancel_wait_to_remove(shared: &Arc<Shared>, reply: &ClientTx, s: &Session) -> bool {
    if s.quota_wait.is_none() || shared.end_quota_wait(&s.id, cancelled_note()) {
        return true;
    }
    let is_live = lock(&shared.inner)
        .state
        .sessions
        .get(&s.id)
        .is_some_and(|now| now.status.is_live());
    if is_live {
        let _ = reply.send(Frame::error(tr!("session 仍在執行，請先結束 (kill)")));
    }
    !is_live
}

fn cancelled_note() -> String {
    tr!("額度用完，已取消自動接續")
}

/// Kills a live session's agent process and marks it exited. Returns the resolved id, or
/// `None` when the session does not exist or is still starting up.
pub(crate) fn stop_session(
    shared: &Arc<Shared>,
    session: &str,
) -> Option<ertangle_core::SessionId> {
    // A waiting session has no process: killing it cancels the wait and keeps the session.
    let waiting = shared.resolve_session(session);
    if shared.end_quota_wait(&waiting, cancelled_note()) {
        return Some(waiting);
    }
    if let Some((sid, ctl)) = shared.control(session) {
        // Remove control handle first: the process exit event takes a moment to arrive, and prompts arriving
        // in the meantime must not be written into an already-killed process (which would flip the exited session back to busy and block resume).
        // A limit it still reports no longer starts a wait either.
        lock(&shared.inner).sessions.remove(&sid);
        // Kill session process; ignore if process has already exited
        let _ = ctl.kill();
        shared.emit(Event::SessionExited {
            session: sid.clone(),
            code: None,
        });
        shared.clear_queue_for_ended(&sid, false);
        shared.block_tasks_for_ended_session(&sid, "exited");
        // It may have hit its limit just before the handle was removed.
        shared.end_quota_wait(&sid, cancelled_note());
        return Some(sid);
    }
    // It hit its limit since the check above.
    if shared.end_quota_wait(&waiting, cancelled_note()) {
        return Some(waiting);
    }
    // The not-yet-registered window while spawning is `Starting`; any other live status without a
    // control handle is stale (e.g. an ACP prompt timeout can lose the process without an exit
    // event). Mark it exited so `kill` succeeds and `rm` can drop the record.
    let sid = shared.resolve_session(session);
    let stale = lock(&shared.inner)
        .state
        .sessions
        .get(&sid)
        .is_some_and(|s| s.status.is_live() && s.status != SessionStatus::Starting);
    if !stale {
        return None;
    }
    shared.emit(Event::SessionExited {
        session: sid.clone(),
        code: None,
    });
    shared.clear_queue_for_ended(&sid, false);
    shared.block_tasks_for_ended_session(&sid, "exited");
    Some(sid)
}

pub(crate) fn handle_kill(shared: &Arc<Shared>, reply: &ClientTx, session: String) {
    kill_session(shared, reply, session, false);
}

/// Kills a local or remote session. `settle` also removes the worktree when nothing in it is
/// needed any more, and tells the caller what happened to it.
fn kill_session(shared: &Arc<Shared>, reply: &ClientTx, session: String, settle: bool) {
    match stop_session(shared, &session) {
        Some(sid) => {
            // A killed scratch session leaves nothing behind.
            shared.drop_scratch_session(&sid);
            let note = if settle {
                shared.settle_killed_worker(&sid)
            } else {
                None
            };
            let _ = reply.send(Frame::Ok { note });
        }
        None if shared.drop_ended_scratch(&session) => {
            let _ = reply.send(Frame::ok());
        }
        None => match crate::xhost_spawn::lookup_remote_worker(shared, &session) {
            Some(worker) => crate::xhost_spawn::send_cross_kill(shared, reply, worker, false),
            None => {
                let _ = reply.send(Frame::error(tr!(
                    "找不到 session {session}",
                    session = session
                )));
            }
        },
    }
}

/// Whether `ancestor` spawned `session`, directly or through intermediate sessions.
fn spawned_by(shared: &Shared, session: &str, ancestor: &str) -> bool {
    let inner = lock(&shared.inner);
    let mut seen = std::collections::HashSet::new();
    let mut current = session;
    while seen.insert(current) {
        let Some(parent) = inner
            .state
            .sessions
            .get(current)
            .and_then(|s| s.parent.as_deref())
        else {
            return false;
        };
        if parent == ancestor {
            return true;
        }
        current = parent;
    }
    false
}

/// Kill on behalf of an agent: only sessions it spawned (transitively), here or on another host.
pub(crate) fn handle_kill_spawned(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    caller: &str,
    session: &str,
) {
    let caller = shared.resolve_session(caller);
    let sid = shared.resolve_session(session);
    if sid == caller {
        let _ = reply.send(Frame::error(tr!("不可終止自己的 session")));
        return;
    }
    let denied = || {
        Frame::error(tr!(
            "只能終止自己啟動的 session：{session}",
            session = session
        ))
    };
    if lock(&shared.inner).state.sessions.contains_key(&sid) {
        if spawned_by(shared, &sid, &caller) {
            kill_session(shared, reply, sid, true);
        } else {
            let _ = reply.send(denied());
        }
        return;
    }
    let Some(worker) = crate::xhost_spawn::lookup_remote_worker(shared, session) else {
        let _ = reply.send(Frame::error(tr!(
            "找不到 session {session}",
            session = session
        )));
        return;
    };
    let owned = worker
        .parent
        .as_deref()
        .is_some_and(|p| p == caller || spawned_by(shared, p, &caller));
    if owned {
        crate::xhost_spawn::send_cross_kill(shared, reply, worker, false);
    } else {
        let _ = reply.send(denied());
    }
}

pub(crate) fn handle_kill_bg_proc(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    pid: Option<u32>,
    force: bool,
) {
    let Some((sid, ctl)) = shared.control(&session) else {
        let _ = reply.send(Frame::error(tr!(
            "找不到 session {session}",
            session = session
        )));
        return;
    };

    let Some(root_pid) = ctl.pid() else {
        let _ = reply.send(Frame::error(tr!("無法取得 session 主處理程序 PID")));
        return;
    };

    let sig = if force { "-KILL" } else { "-TERM" };

    if let Some(target_pid) = pid {
        // Only allow killing processes launched by this session's tool commands; infrastructure like MCP servers is excluded.
        if !crate::procs::is_killable(root_pid, target_pid) {
            let _ = reply.send(Frame::error(tr!(
                "PID {pid} 不屬於 session {sid} 的後代處理程序",
                pid = target_pid,
                sid = sid
            )));
            return;
        }

        if let Err(e) = ertangle_adapter::signal_pid(target_pid, sig) {
            let _ = reply.send(Frame::error(tr!(
                "終止 PID {pid} 失敗：{e}",
                pid = target_pid,
                e = e
            )));
            return;
        }
    } else {
        // `pid: None` cleans up all processes launched by this session's tool commands (excluding infrastructure like MCP servers)
        for dpid in crate::procs::killable_pids(root_pid) {
            // Clean up background process; ignore signal send error
            let _ = ertangle_adapter::signal_pid(dpid, sig);
        }
    }

    // Re-probe and update events
    shared.scan_bg_procs_for_session(&sid);
    let _ = reply.send(Frame::ok());
}

pub(crate) fn handle_config(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    model: Option<String>,
    effort: Option<String>,
) {
    let model = model.filter(|m| !m.trim().is_empty());
    let effort = effort.filter(|e| !e.trim().is_empty());
    if model.is_none() && effort.is_none() {
        let _ = reply.send(Frame::error(tr!("請指定 model 或 effort")));
        return;
    }
    let Some((sid, ctl)) = shared.control(&session) else {
        let _ = reply.send(Frame::error(tr!(
            "找不到 session {session}",
            session = session
        )));
        return;
    };
    match ctl.set_config(model.as_deref(), effort.as_deref()) {
        Ok(applied) => {
            if let Some(m) = applied.or(model.clone()) {
                shared.emit(Event::SessionModel {
                    session: sid.clone(),
                    model: m,
                });
            }
            if let Some(e) = &effort {
                shared.emit(Event::SessionEffort {
                    session: sid.clone(),
                    effort: e.clone(),
                });
            }
            let mut parts = Vec::new();
            if let Some(m) = &model {
                parts.push(format!("model={m}"));
            }
            if let Some(e) = &effort {
                parts.push(format!("effort={e}"));
            }
            let _ = reply.send(Frame::ok_note(tr!(
                "{sid} 已切換 {parts} (下一個回合起生效)",
                sid = sid,
                parts = parts.join(" ")
            )));
        }
        Err(e) => {
            let _ = reply.send(Frame::error(tr!("切換失敗：{e}", e = e)));
        }
    }
}

pub(crate) fn handle_sleep(shared: &Arc<Shared>, reply: &ClientTx, session: String) {
    match shared.control(&session) {
        Some((sid, ctl)) => match ctl.sleep() {
            Ok(()) => {
                shared.emit(Event::SessionStatus {
                    session: sid.clone(),
                    status: SessionStatus::Sleeping,
                });
                let _ = reply.send(Frame::ok_note(tr!("已休眠 {sid}", sid = sid)));
            }
            Err(e) => {
                let _ = reply.send(Frame::error(tr!("休眠失敗：{e}", e = e)));
            }
        },
        None => {
            let _ = reply.send(Frame::error(tr!(
                "找不到 session {session}",
                session = session
            )));
        }
    }
}

pub(crate) fn handle_wake(shared: &Arc<Shared>, reply: &ClientTx, session: String) {
    let sid = shared.resolve_session(&session);
    if shared.is_dormant(&sid) {
        let _ = reply.send(match shared.wake_dormant(&sid) {
            Ok(()) => Frame::ok_note(tr!("已喚醒 {sid}", sid = sid)),
            Err(e) => Frame::error(tr!("喚醒失敗：{e}", e = e)),
        });
        return;
    }
    match shared.control(&session) {
        Some((sid, ctl)) => match ctl.wake() {
            Ok(()) => {
                shared.emit(Event::SessionStatus {
                    session: sid.clone(),
                    status: SessionStatus::Idle,
                });
                if !shared.flush_queue_if_idle(&sid) {
                    shared.nudge_unread_if_idle(&sid);
                }
                let _ = reply.send(Frame::ok_note(tr!("已喚醒 {sid}", sid = sid)));
            }
            Err(e) => {
                let _ = reply.send(Frame::error(tr!("喚醒失敗：{e}", e = e)));
            }
        },
        None => {
            let _ = reply.send(Frame::error(tr!(
                "找不到 session {session}",
                session = session
            )));
        }
    }
}

pub(crate) fn handle_permission(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    req: String,
    decision: Decision,
) {
    // The daemon remembers the approval itself. The agent only hears a plain "allow": what it
    // would remember on its own may be broader, and it would no longer ask here.
    let answer = match decision {
        Decision::AllowAlways => {
            shared.remember_approval(&req);
            Decision::Allow
        }
        other => other,
    };
    // MCP approval request: forward the decision to the waiting `handle_approval_ask`.
    let waiter = lock(&shared.inner).approval_waiters.remove(&req);
    if let Some(tx) = waiter {
        // Deliver approval decision to waiter; ignore if waiter timed out and exited
        let _ = tx.send(answer);
        shared.emit(Event::PermissionResolved {
            session: shared.resolve_session(&session),
            req,
            decision,
            reason: None,
        });
        let _ = reply.send(Frame::ok());
        return;
    }
    match shared.control(&session) {
        Some((sid, ctl)) => match ctl.resolve_permission(&req, answer) {
            Ok(()) => {
                shared.emit(Event::PermissionResolved {
                    session: sid,
                    req,
                    decision,
                    reason: None,
                });
                let _ = reply.send(Frame::ok());
            }
            Err(e) => {
                let _ = reply.send(Frame::error(tr!("核准回覆失敗：{e}", e = e)));
            }
        },
        None => {
            let _ = reply.send(Frame::error(tr!(
                "找不到 session {session}",
                session = session
            )));
        }
    }
}

/// MCP `ertangle_approve`: applies rules and policy first; if inconclusive, sends an approval request and waits for reply (timeout denies).
pub(crate) fn handle_mcp_permission(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    title: String,
    detail: String,
) {
    let sid = shared.resolve_session(&session);
    let answer = ask_user(shared, &sid, title, detail, true);
    let _ = reply.send(Frame::PermissionDecision {
        decision: answer.decision,
        reason: answer.reason,
    });
}

/// Legacy MCP approval call compatibility (replies `Ok` with string).
pub(crate) fn handle_approval_ask(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    tool: String,
    input: String,
) {
    let sid = shared.resolve_session(&session);
    let d = ask_user(shared, &sid, tool, input, true);
    let word = match d.decision {
        Decision::Deny => "deny",
        _ => "allow",
    };
    let _ = reply.send(Frame::ok_note(word));
}

/// How an approval request ended, with what to tell the agent about a denial.
pub(crate) struct Answer {
    pub(crate) decision: Decision,
    pub(crate) reason: Option<String>,
}

/// How long a request waits for a person; [`DENIED_UNANSWERED`] names it too.
pub(crate) const APPROVAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Requests approval from the user and blocks until answered ([`APPROVAL_TIMEOUT`] denies).
/// When `use_policy` is true, lets the policy engine auto-decide first (used for agent tool approvals);
/// pass `false` for confirmations that must always ask a human (e.g. spawn).
pub(crate) fn ask_user(
    shared: &Arc<Shared>,
    sid: &str,
    title: String,
    detail: String,
    use_policy: bool,
) -> Answer {
    let sid = sid.to_string();
    let p = ertangle_core::PermissionRequest {
        req: ertangle_core::new_id("perm"),
        session: sid.clone(),
        title,
        detail,
        risks: Vec::new(),
        note: None,
        once_only: !use_policy,
    };
    if use_policy {
        if let Some(ruling) = shared.auto_decision(&sid, &p) {
            shared.emit_ruling(&sid, &p.req, &ruling);
            return Answer {
                decision: ruling.decision,
                reason: ruling.denial.as_ref().map(denial_for_agent),
            };
        }
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let timeout = {
        let mut inner = lock(&shared.inner);
        inner.approval_waiters.insert(p.req.clone(), tx);
        inner.approval_timeout
    };
    let req = p.req.clone();
    shared.request_approval(p);
    match rx.recv_timeout(timeout) {
        Ok(decision) => Answer {
            decision,
            reason: (decision == Decision::Deny).then(|| DENIED_BY_USER.to_string()),
        },
        Err(_) => {
            lock(&shared.inner).approval_waiters.remove(&req);
            shared.emit(Event::PermissionResolved {
                session: sid,
                req,
                decision: Decision::Deny,
                reason: Some(tr!("已拒絕：5 分鐘內沒有人回覆核准請求")),
            });
            Answer {
                decision: Decision::Deny,
                reason: Some(DENIED_UNANSWERED.to_string()),
            }
        }
    }
}

/// Ask the user an interactive question and block until answered (5-minute timeout, treated as abandoned).
pub(crate) fn ask_user_question(
    shared: &Arc<Shared>,
    sid: &str,
    question: ertangle_core::UserQuestion,
) -> Vec<String> {
    const QUESTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
    let (tx, rx) = std::sync::mpsc::channel();
    let q_id = question.id.clone();
    let sid_str = sid.to_string();
    lock(&shared.inner)
        .question_waiters
        .insert(q_id.clone(), tx);
    shared.emit(Event::QuestionRequested { question });
    match rx.recv_timeout(QUESTION_TIMEOUT) {
        Ok(answers) => answers,
        Err(_) => {
            lock(&shared.inner).question_waiters.remove(&q_id);
            shared.emit(Event::QuestionResolved {
                session: sid_str,
                id: q_id,
                answers: Vec::new(),
            });
            Vec::new()
        }
    }
}

/// MCP `ertangle_question`: ask a question and wait for the human answer.
pub(crate) fn handle_mcp_question(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    question: String,
    header: Option<String>,
    options: Vec<String>,
    multi_select: bool,
) {
    let sid = shared.resolve_session(&session);
    let q_options = options
        .into_iter()
        .map(ertangle_core::QuestionOption::plain)
        .collect();
    let q = ertangle_core::UserQuestion {
        id: ertangle_core::new_id("qst"),
        session: sid.clone(),
        question,
        header,
        options: q_options,
        multi_select,
        custom: true,
        group: None,
    };
    let answers = ask_user_question(shared, &sid, q);
    let _ = reply.send(Frame::QuestionAnswer { answers });
}

/// Answer an interactive question from a human.
///
/// Grouped questions are resolved only by their own answers: clients send `[]` for
/// siblings they skip, so no sibling is auto-cleared here.
pub(crate) fn handle_answer_question(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    id: String,
    answers: Vec<String>,
) {
    let sid = shared.resolve_session(&session);
    let waiter = lock(&shared.inner).question_waiters.remove(&id);
    if let Some(tx) = waiter {
        // Deliver answers to waiter; ignore if waiter timed out and exited
        let _ = tx.send(answers.clone());
        shared.emit(Event::QuestionResolved {
            session: sid,
            id,
            answers,
        });
        let _ = reply.send(Frame::ok());
        return;
    }
    match shared.control(&session) {
        Some((real_sid, ctl)) => match ctl.resolve_question(&id, &answers) {
            Ok(()) => {
                shared.emit(Event::QuestionResolved {
                    session: real_sid,
                    id,
                    answers,
                });
                let _ = reply.send(Frame::ok());
            }
            Err(e) => {
                let _ = reply.send(Frame::error(tr!("問題回覆失敗：{e}", e = e)));
            }
        },
        None => {
            let _ = reply.send(Frame::error(tr!(
                "找不到 session {session}",
                session = session
            )));
        }
    }
}

/// Renames a live, ended, or archived session's display label.
pub(crate) fn handle_label(shared: &Arc<Shared>, reply: &ClientTx, session: String, label: String) {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        let _ = reply.send(Frame::error(tr!("標籤不可為空")));
        return;
    }
    let sid = {
        let inner = lock(&shared.inner);
        inner
            .state
            .resolve_session_id(&session)
            .or_else(|| {
                inner
                    .state
                    .resolve_resumable_session(&session)
                    .map(|(s, _)| s.id)
            })
            .filter(|id| {
                inner.state.sessions.contains_key(id)
                    || inner.state.archived_sessions.contains_key(id)
            })
    };
    let Some(sid) = sid else {
        let _ = reply.send(Frame::error(tr!(
            "找不到 session {session}",
            session = session
        )));
        return;
    };
    shared.emit(Event::SessionLabel {
        session: sid,
        label: trimmed.to_string(),
    });
    let _ = reply.send(Frame::ok_note(tr!("已重新命名為 {label}", label = trimmed)));
}

pub(crate) fn handle_note(shared: &Arc<Shared>, reply: &ClientTx, session: String, note: String) {
    let sid = shared.resolve_session(&session);
    shared.emit(Event::SessionNote { session: sid, note });
    let _ = reply.send(Frame::ok());
}

pub(crate) fn handle_artifact(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    kind: ertangle_core::ArtifactKind,
    path: String,
    note: String,
) {
    let sid = shared.resolve_session(&session);
    let id = new_id("art");
    let ts = now_millis();
    let artifact = Artifact {
        id: id.clone(),
        session: sid.clone(),
        kind,
        path: path.clone(),
        note: note.clone(),
        ts,
    };
    shared.emit(Event::ArtifactShared { artifact });
    let summary = if note.is_empty() {
        format!("[{}] {}", kind.id(), path)
    } else {
        format!("[{}] {} — {}", kind.id(), path, note)
    };
    let project_root = lock(&shared.inner)
        .state
        .sessions
        .get(&sid)
        .map(|s| s.project_root().to_string());
    let message = BusMessage {
        id: new_id("msg"),
        from: sid,
        to: Target::Broadcast,
        kind: MsgKind::Artifact,
        body: summary,
        reply_to: None,
        ts,
        project_root,
    };
    shared.emit(Event::BusMessage { message });
    let _ = reply.send(Frame::ok_note(tr!("已分享產出 {id}", id = id)));
}

const CARGO_TARGET_ENV: &str = "CARGO_TARGET_DIR";
/// Linked paths named in a spawn reply before the rest is only counted.
const MAX_LINKS_IN_NOTE: usize = 12;

/// Shared cargo target a session gets from ertangle, unless disabled or already set for the daemon.
fn shared_cargo_target(cfg: &config::Config, s: &ertangle_core::Session) -> Option<String> {
    if !cfg.agent_spawn.shared_cargo_target() || std::env::var_os(CARGO_TARGET_ENV).is_some() {
        return None;
    }
    shared_cargo_target_dir(s)
}

/// What a new worktree shares with the main workspace, as ` linked=… CARGO_TARGET_DIR=…`.
/// `agent_env` is the configured environment, which overrides the shared directory.
pub(crate) fn shared_worktree_note(
    s: &ertangle_core::Session,
    agent_env: &[(String, String)],
) -> String {
    let cwd = Path::new(&s.cwd);
    let mut note = linked_paths_note(&crate::git::read_provisioned_links(cwd));
    let target = agent_env
        .iter()
        .rev()
        .find(|(k, _)| k == CARGO_TARGET_ENV)
        .map(|(_, v)| v.clone())
        .or_else(|| shared_cargo_target(&config::Config::load(&config_dir(), cwd), s));
    if let Some(dir) = target {
        note.push_str(&format!(" {CARGO_TARGET_ENV}={dir}"));
    }
    note
}

pub(crate) fn linked_paths_note(links: &[String]) -> String {
    if links.is_empty() {
        return String::new();
    }
    let named: Vec<&str> = links
        .iter()
        .take(MAX_LINKS_IN_NOTE)
        .map(String::as_str)
        .collect();
    let more = match links.len().saturating_sub(MAX_LINKS_IN_NOTE) {
        0 => String::new(),
        n => format!(",+{n}"),
    };
    format!(" linked={}{more}", named.join(","))
}

/// Shared cargo target directory for worktree sessions (`<repo>/.ertangle/target`); `None` if not in a worktree or not a Cargo project.
pub(crate) fn shared_cargo_target_dir(s: &ertangle_core::Session) -> Option<String> {
    s.branch.as_ref()?;
    let root = std::path::Path::new(s.repo_root.as_deref()?);
    if root == std::path::Path::new(&s.cwd) || !root.join("Cargo.toml").is_file() {
        return None;
    }
    Some(
        root.join(".ertangle")
            .join("target")
            .to_string_lossy()
            .to_string(),
    )
}
