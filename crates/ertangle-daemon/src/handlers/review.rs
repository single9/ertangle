//! Automatic code review (T124): reviewer dispatch, verdict state machine, and merge gate.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Arc;

use ertangle_core::{
    now_millis, Event, MsgKind, ReviewVerdict, Role, Session, SessionId, SessionStatus, Target,
    Task, TaskStatus,
};
use ertangle_protocol::{Frame, SpawnRequest};
use tr::tr;

use super::session::SpawnOverrides;
use super::task::{unblock_dependents, TASK_OPS};
use crate::config::{Config, ReviewMode};
use crate::git::{git_output, git_toplevel, session_repo};
use crate::{client_channel, lock, ClientTx, Shared};

/// Diff hash used when the reviewed work has no computable git diff.
const NO_DIFF: &str = "-";

/// Replaces `handle_spawn` in tests so no real agent process is needed.
#[cfg(test)]
pub(crate) type TestSpawner =
    fn(&Arc<Shared>, &SpawnRequest, SpawnOverrides) -> Result<SessionId, String>;

/// In-memory review bookkeeping (not persisted).
#[derive(Default)]
pub(crate) struct ReviewState {
    /// Reviewers spawned by the daemon.
    pub(crate) ephemeral_reviewers: HashSet<SessionId>,
    /// Sessions that must always launch in the read-only sandbox.
    pub(crate) sandboxed: HashSet<SessionId>,
    /// `(task_id | session_id, diff_hash)` -> assigned reviewer (`None` while spawning).
    pub(crate) in_flight: HashMap<(String, String), Option<SessionId>>,
    /// Last diff reviewed per session (`on_turn_with_diff`).
    pub(crate) last_reviewed_diff_hash: HashMap<SessionId, String>,
    #[cfg(test)]
    pub(crate) test_spawner: Option<TestSpawner>,
    #[cfg(test)]
    pub(crate) test_installed: Option<fn(&ertangle_core::AgentKind) -> bool>,
}

/// One review to dispatch.
struct Job {
    /// Task id, or session id for advisory reviews.
    key: String,
    diff_hash: String,
    /// Session whose work is reviewed.
    subject: Option<Session>,
    /// Session informed about skips and escalations.
    owner: Option<SessionId>,
    prompt: String,
    cfg: Config,
}

/// Hash of the uncommitted changes in `s.cwd` (for worktree sessions, everything not yet in the
/// main branch). `None` when `cwd` is not a git repo or there is nothing to review.
pub(crate) fn diff_hash(repo: &Path, s: &Session) -> Option<String> {
    let cwd = Path::new(&s.cwd);
    if !cwd.is_dir() {
        return None;
    }
    git_toplevel(cwd)?;
    let stdout = |dir: &Path, args: &[&str]| {
        git_output(dir, args)
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    let base = s
        .branch
        .as_ref()
        .and_then(|_| stdout(repo, &["rev-parse", "HEAD"]))
        .and_then(|head| stdout(cwd, &["merge-base", head.trim(), "HEAD"]))
        .map_or_else(|| "HEAD".to_string(), |b| b.trim().to_string());
    const SCOPE: [&str; 3] = ["--", ".", ":(exclude).ertangle"];
    let run = |head: &[&str]| stdout(cwd, &[head, &SCOPE].concat()).unwrap_or_default();
    let status = run(&["status", "--porcelain"]);
    let mut diff = run(&["diff", &base]);
    if diff.is_empty() {
        // Repositories without any commit have no `HEAD`.
        diff = run(&["diff"]);
    }
    if status.trim().is_empty() && diff.is_empty() {
        return None;
    }
    let mut hasher = DefaultHasher::new();
    status.hash(&mut hasher);
    diff.hash(&mut hasher);
    // Untracked files are absent from `git diff`; include their size and mtime.
    for file in run(&["ls-files", "--others", "--exclude-standard"]).lines() {
        if let Ok(meta) = std::fs::metadata(cwd.join(file)) {
            meta.len().hash(&mut hasher);
            meta.modified().ok().hash(&mut hasher);
        }
    }
    Some(format!("{:016x}", hasher.finish()))
}

fn session(shared: &Shared, id: &str) -> Option<Session> {
    lock(&shared.inner).state.sessions.get(id).cloned()
}

fn config_for(shared: &Shared, s: Option<&Session>) -> Config {
    match s {
        Some(s) => shared.session_config(s),
        None => Config::load(&crate::paths::config_dir(), &shared.default_cwd()),
    }
}

fn session_diff_hash(shared: &Shared, s: &Session) -> Option<String> {
    diff_hash(&session_repo(&shared.default_cwd(), s), s)
}

/// Coordinator responsible for a task: its creator, else the assignee's parent.
fn task_owner(shared: &Shared, task: &Task) -> Option<SessionId> {
    task.created_by
        .clone()
        .filter(|c| Some(c) != task.assignee.as_ref() && session(shared, c).is_some())
        .or_else(|| {
            task.assignee
                .as_deref()
                .and_then(|a| session(shared, a))
                .and_then(|s| s.parent)
        })
}

fn send(shared: &Arc<Shared>, from: Option<SessionId>, to: SessionId, kind: MsgKind, body: String) {
    if let Err(e) = shared.deliver_message(from, Target::Direct(to), kind, body, None) {
        tracing::warn!("審查訊息投遞失敗：{e}");
    }
}

/// Tells the owner, or the user (via a session note) when there is none.
fn notify_owner(
    shared: &Arc<Shared>,
    owner: Option<&SessionId>,
    subject: Option<&str>,
    kind: MsgKind,
    body: String,
) {
    if let Some(sid) = subject.filter(|s| session(shared, s).is_some()) {
        shared.emit(Event::SessionNote {
            session: sid.to_string(),
            note: body.clone(),
        });
    }
    let to = owner.cloned().unwrap_or_else(|| "human".to_string());
    send(shared, subject.map(str::to_string), to, kind, body);
}

/// Clears review results that a manual status change makes stale.
pub(super) fn reset_on_status_change(task: &mut Task, next: TaskStatus) {
    if next == task.status || next == TaskStatus::Done {
        return;
    }
    if task.status == TaskStatus::Done {
        task.review_round = 0;
    }
    task.review_verdict = None;
    task.pending_done_after_review = false;
}

/// Whether an `on_task_done` transition must be held for review.
pub(super) fn needs_review_before_done(shared: &Shared, task: &Task) -> bool {
    if task.review_verdict == Some(ReviewVerdict::Approve) {
        return false;
    }
    let Some(worker) = task.assignee.as_deref().and_then(|a| session(shared, a)) else {
        return false;
    };
    worker.role != Role::Reviewer
        && worker.branch.is_some()
        && config_for(shared, Some(&worker)).review.mode() == ReviewMode::OnTaskDone
        && session_diff_hash(shared, &worker).is_some()
}

fn review_prompt(
    cfg: &Config,
    header: String,
    subject: Option<&Session>,
    submit_args: &str,
) -> String {
    let mut body = header;
    if let Some(s) = subject {
        body.push_str(&format!(
            "\n\n1. ertangle_diff(session=\"{id}\", stat_only=true)\n2. ertangle_diff(session=\"{id}\", paths=[...]) for relevant files only",
            id = s.id
        ));
    }
    let focus = cfg.review.focus();
    if !focus.is_empty() {
        body.push_str(&format!("\nFocus: {}", focus.join(", ")));
    }
    body.push_str(&format!(
        "\nConclude with exactly one ertangle_review_submit({submit_args}, summary=...), then terminate your turn immediately (no pleasantries)."
    ));
    body
}

/// Handles a task entering `review`. With `mode = off` only a live Reviewer is notified (T34).
pub(super) fn on_task_review(shared: &Arc<Shared>, task: &Task) {
    let worker = task.assignee.as_deref().and_then(|a| session(shared, a));
    let creator = task.created_by.as_deref().and_then(|c| session(shared, c));
    let cfg = config_for(shared, worker.as_ref().or(creator.as_ref()));
    let mode = cfg.review.mode();
    if mode != ReviewMode::Off && worker.as_ref().is_some_and(|w| w.role == Role::Reviewer) {
        return;
    }
    let worker_label = worker
        .as_ref()
        .map(|s| s.label.clone())
        .or_else(|| task.assignee.clone())
        .unwrap_or_else(|| "unknown".into());
    let branch = worker
        .as_ref()
        .and_then(|s| s.branch.clone())
        .unwrap_or_else(|| "unknown".into());
    let header = format!(
        "[ertangle review request id={id}]\nTask: {title}\nWorker: {worker_label}\nBranch: {branch}\nStatus: review",
        id = task.id,
        title = task.title,
    );
    let prompt = review_prompt(
        &cfg,
        header,
        worker.as_ref(),
        &format!(
            "task_id=\"{}\", verdict=approve|request_changes|comment",
            task.id
        ),
    );
    if mode == ReviewMode::Off {
        let project = worker.as_ref().or(creator.as_ref());
        if let Some(reviewer) = find_reviewer(
            shared,
            project.map(Session::project_root),
            worker.as_ref(),
            cfg.review.prefer_different_agent(),
        ) {
            send(
                shared,
                task.assignee.clone(),
                reviewer,
                MsgKind::Handoff,
                prompt,
            );
        }
        return;
    }
    let diff_hash = worker
        .as_ref()
        .and_then(|w| session_diff_hash(shared, w))
        .unwrap_or_else(|| NO_DIFF.to_string());
    dispatch(
        shared,
        Job {
            key: task.id.clone(),
            diff_hash,
            owner: task_owner(shared, task),
            subject: worker.or(creator),
            prompt,
            cfg,
        },
    );
}

/// A live Reviewer in `project`, preferring a different `AgentKind` than `subject` (when
/// `prefer_different_agent` is `true`) and one that is not busy.
fn find_reviewer(
    shared: &Shared,
    project: Option<&str>,
    subject: Option<&Session>,
    prefer_different_agent: bool,
) -> Option<SessionId> {
    lock(&shared.inner)
        .state
        .sessions
        .values()
        .filter(|s| {
            s.role == Role::Reviewer
                && s.status.is_live()
                && !s.over_budget
                && subject.is_none_or(|w| w.id != s.id)
                && project.is_none_or(|p| s.project_root() == p)
        })
        .min_by_key(|s| {
            let same_kind = prefer_different_agent && subject.is_some_and(|w| s.kind == w.kind);
            (
                same_kind,
                s.status == SessionStatus::Busy,
                s.created_ms,
                s.id.clone(),
            )
        })
        .map(|s| s.id.clone())
}

/// Reserves the dedup key; `false` when the same diff is already being reviewed.
fn reserve(shared: &Shared, key: &(String, String)) -> bool {
    let mut inner = lock(&shared.inner);
    let busy = match inner.review.in_flight.get(key) {
        Some(None) => true,
        Some(Some(r)) => inner
            .state
            .sessions
            .get(r)
            .is_some_and(|s| s.status.is_live()),
        None => false,
    };
    if !busy {
        inner.review.in_flight.insert(key.clone(), None);
    }
    !busy
}

fn dispatch(shared: &Arc<Shared>, job: Job) {
    let key = (job.key.clone(), job.diff_hash.clone());
    if !reserve(shared, &key) {
        return;
    }
    let project = job.subject.as_ref().map(|s| s.project_root().to_string());
    if let Some(reviewer) = find_reviewer(
        shared,
        project.as_deref(),
        job.subject.as_ref(),
        job.cfg.review.prefer_different_agent(),
    ) {
        lock(&shared.inner)
            .review
            .in_flight
            .insert(key, Some(reviewer.clone()));
        let from = job.subject.as_ref().map(|s| s.id.clone());
        send(shared, from, reviewer, MsgKind::Handoff, job.prompt);
        return;
    }
    if !job.cfg.review.spawn_if_missing() {
        skip(
            shared,
            &job,
            "no live reviewer and spawn_if_missing = false",
        );
        return;
    }
    // Spawning may block on user confirmation, so it must not hold up the caller.
    let shared = shared.clone();
    std::thread::spawn(move || match spawn_reviewer(&shared, &job) {
        Ok(reviewer) => {
            let mut inner = lock(&shared.inner);
            inner.review.ephemeral_reviewers.insert(reviewer.clone());
            // A verdict may already have cleared the reservation.
            if let Some(slot) = inner.review.in_flight.get_mut(&key) {
                *slot = Some(reviewer);
            }
        }
        Err(reason) => skip(&shared, &job, &reason),
    });
}

/// Releases the reservation and reports why no review will happen.
fn skip(shared: &Arc<Shared>, job: &Job, reason: &str) {
    {
        let mut inner = lock(&shared.inner);
        inner
            .review
            .in_flight
            .remove(&(job.key.clone(), job.diff_hash.clone()));
        // Let the next idle turn retry the same diff.
        if let Some(s) = &job.subject {
            if job.key == s.id {
                inner.review.last_reviewed_diff_hash.remove(&s.id);
            }
        }
    }
    let body = format!("REVIEW_SKIPPED {} {reason}", job.key);
    tracing::warn!("{body}");
    let subject = job.subject.as_ref().map(|s| s.id.as_str());
    notify_owner(shared, job.owner.as_ref(), subject, MsgKind::Chat, body);
}

/// Spawns an ephemeral Reviewer; `[limits]`, budget, and quota checks are those of a normal child spawn.
fn spawn_reviewer(shared: &Arc<Shared>, job: &Job) -> Result<SessionId, String> {
    let subject = job.subject.as_ref();
    let parent = job
        .owner
        .clone()
        .filter(|o| session(shared, o).is_some_and(|s| s.status.is_live()))
        .or_else(|| subject.map(|s| s.id.clone()));
    let (quotas, auth_statuses, parent_kind) = {
        let inner = lock(&shared.inner);
        let parent_kind = parent
            .as_deref()
            .and_then(|pid| inner.state.sessions.get(pid).map(|s| s.kind.clone()));
        (
            inner.state.quotas.clone(),
            inner.state.auth_statuses.clone(),
            parent_kind,
        )
    };
    let warn_percent = job
        .cfg
        .handoff
        .warn_percent
        .unwrap_or(crate::quota_watch::DEFAULT_WARN_PERCENT);
    #[cfg(test)]
    let installed_fn = lock(&shared.inner)
        .review
        .test_installed
        .unwrap_or(ertangle_adapter::is_installed);
    #[cfg(not(test))]
    let installed_fn = ertangle_adapter::is_installed;
    let exclude_kind = job
        .cfg
        .review
        .prefer_different_agent()
        .then(|| subject.map(|s| &s.kind))
        .flatten();
    let (kind, fallback_note) = job.cfg.resolve_reviewer_kind_with_quotas(
        parent_kind.as_ref(),
        exclude_kind,
        installed_fn,
        crate::config::WorkerQuotaSnapshot {
            quotas: &quotas,
            auth_statuses: &auth_statuses,
            warn_percent,
            now_ms: now_millis(),
        },
    );
    if let Some(note) = &fallback_note {
        tracing::info!("{note}");
    }
    let request = SpawnRequest {
        kind: Some(kind),
        cwd: subject.map(|s| s.project_root().to_string()),
        label: Some(format!("reviewer/{}", job.key)),
        role: Some(Role::Reviewer),
        prompt: Some(job.prompt.clone()),
        worktree: false,
        transport: Default::default(),
        permission: None,
        parent,
        model: None,
        effort: None,
        attachments: Vec::new(),
        inherit_from: None,
        scratch: false,
        args: Vec::new(),
        budget_usd: None,
        channels: Vec::new(),
        project: None,
    };
    let overrides = SpawnOverrides {
        no_worktree: true,
        read_only_sandbox: job.cfg.review.read_only_sandbox(),
        ..Default::default()
    };
    #[cfg(test)]
    {
        let hook = lock(&shared.inner).review.test_spawner;
        if let Some(hook) = hook {
            return hook(shared, &request, overrides);
        }
    }
    let (tx, rx) = client_channel(None);
    super::session::handle_spawn_with(shared, &tx, request, overrides);
    match rx.rx.try_recv() {
        Ok(Frame::Ok { note }) => note
            .as_deref()
            .and_then(|n| crate::mcp::extract_prefixed_id(n, "ses_"))
            .map(str::to_string)
            .ok_or_else(|| "spawn reply carried no session id".to_string()),
        Ok(Frame::Error { message }) => Err(message),
        _ => Err("spawn produced no reply".to_string()),
    }
}

/// Applies a verdict (`Request::ReviewSubmit`).
pub(crate) fn handle_review_submit(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    task_id: Option<String>,
    target: Option<String>,
    verdict: ReviewVerdict,
    summary: String,
) {
    let _serial = lock(&TASK_OPS);
    let target = target
        .filter(|s| !s.is_empty())
        .map(|s| shared.resolve_session(&s));
    let task = {
        let inner = lock(&shared.inner);
        match (&task_id, &target) {
            (Some(id), _) => inner.state.tasks.get(id).cloned(),
            (None, Some(sid)) => inner
                .state
                .tasks
                .values()
                .filter(|t| t.assignee.as_ref() == Some(sid) && t.status == TaskStatus::Review)
                .max_by_key(|t| (t.pending_done_after_review, t.updated_ms))
                .cloned(),
            (None, None) => None,
        }
    };
    if let Some(id) = task_id.as_ref().filter(|_| task.is_none()) {
        let _ = reply.send(Frame::error(tr!("找不到任務 {id}", id = id)));
        return;
    }
    // An advisory comment on a session must not consume a pending task review.
    let task = task.filter(|_| task_id.is_some() || verdict != ReviewVerdict::Comment);
    let key = match (&task, &target) {
        (Some(t), _) => t.id.clone(),
        (None, Some(sid)) if session(shared, sid).is_some() => sid.clone(),
        _ => {
            let _ = reply.send(Frame::error(tr!("審查結果需要有效的任務或 session")));
            return;
        }
    };
    lock(&shared.inner)
        .review
        .in_flight
        .retain(|(k, _), _| k != &key);
    match task {
        Some(task) => apply_task_verdict(shared, task, verdict, &summary),
        None => {
            // Passive `Status`: waking the author would create an edit -> review loop.
            let body = format!("REVIEW_{} {key} {summary}", verdict_tag(verdict));
            notify_owner(shared, Some(&key), Some(&key), MsgKind::Status, body);
        }
    }
    let _ = reply.send(Frame::ok_note(tr!("已提交審查結果 {key}", key = key)));
}

fn verdict_tag(verdict: ReviewVerdict) -> &'static str {
    match verdict {
        ReviewVerdict::Approve => "APPROVED",
        ReviewVerdict::RequestChanges => "CHANGES",
        ReviewVerdict::Comment => "COMMENT",
    }
}

fn save(shared: &Shared, task: &mut Task) {
    task.updated_ms = now_millis();
    shared.emit(Event::TaskChanged { task: task.clone() });
}

fn apply_task_verdict(shared: &Arc<Shared>, mut task: Task, verdict: ReviewVerdict, summary: &str) {
    let owner = task_owner(shared, &task);
    let assignee = task.assignee.clone();
    let id = task.id.clone();
    match verdict {
        ReviewVerdict::Approve => {
            task.review_verdict = Some(verdict);
            if task.pending_done_after_review {
                task.pending_done_after_review = false;
                task.status = TaskStatus::Done;
            }
            save(shared, &mut task);
            let body = format!("REVIEW_APPROVED {id} {summary}");
            notify_owner(
                shared,
                owner.as_ref(),
                assignee.as_deref(),
                MsgKind::Chat,
                body,
            );
            if task.status == TaskStatus::Done {
                unblock_dependents(shared, &id);
                if let Some(a) = &assignee {
                    super::worktree::spawn_auto_merge_if_enabled(shared, a);
                }
            }
        }
        ReviewVerdict::RequestChanges => {
            let worker = assignee.as_deref().and_then(|a| session(shared, a));
            let max = config_for(shared, worker.as_ref()).review.max_rounds();
            task.review_round = task.review_round.saturating_add(1);
            task.review_verdict = Some(verdict);
            task.pending_done_after_review = false;
            if task.review_round > max {
                task.status = TaskStatus::Blocked;
                save(shared, &mut task);
                let body = format!("REVIEW_ESCALATED {id} max rounds reached: {summary}");
                notify_owner(
                    shared,
                    owner.as_ref(),
                    assignee.as_deref(),
                    MsgKind::Chat,
                    body,
                );
                return;
            }
            task.status = TaskStatus::Doing;
            save(shared, &mut task);
            let body = format!(
                "REVIEW_CHANGES {id} (round {}/{max}) {summary}",
                task.review_round
            );
            if let Err(reason) = deliver_rework(shared, worker.as_ref(), body) {
                task.status = TaskStatus::Blocked;
                save(shared, &mut task);
                let body =
                    format!("REVIEW_ESCALATED {id} worker unavailable ({reason}): {summary}");
                notify_owner(
                    shared,
                    owner.as_ref(),
                    assignee.as_deref(),
                    MsgKind::Chat,
                    body,
                );
            }
        }
        ReviewVerdict::Comment => {
            let body = format!("REVIEW_COMMENT {id} {summary}");
            let to = assignee.clone().or(owner);
            notify_owner(
                shared,
                to.as_ref(),
                assignee.as_deref(),
                MsgKind::Status,
                body,
            );
        }
    }
}

/// Sends requested changes to the worker, resuming it when it has exited.
fn deliver_rework(
    shared: &Arc<Shared>,
    worker: Option<&Session>,
    body: String,
) -> Result<(), String> {
    let worker = worker.ok_or_else(|| "no assignee session".to_string())?;
    if worker.status.is_live() {
        return shared
            .deliver_message(
                None,
                Target::Direct(worker.id.clone()),
                MsgKind::Handoff,
                body,
                None,
            )
            .map(|_| ());
    }
    super::session::resume_session(
        shared,
        &worker.id,
        Some(body),
        Some(ertangle_core::PROMPT_FROM_ERTANGLE.to_string()),
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// Archives a daemon-spawned Reviewer whose reviews are all submitted. Returns `true` if archived.
pub(crate) fn maybe_archive_ephemeral_reviewer(shared: &Arc<Shared>, sid: &SessionId) -> bool {
    let finished = {
        let inner = lock(&shared.inner);
        inner.review.ephemeral_reviewers.contains(sid)
            && !inner
                .review
                .in_flight
                .values()
                .any(|r| r.as_ref() == Some(sid))
    };
    if !finished {
        return false;
    }
    let Some(s) = session(shared, sid) else {
        return false;
    };
    if !shared.session_config(&s).review.auto_archive_ephemeral() {
        return false;
    }
    if let Err(e) = shared.retire_session(&s) {
        tracing::warn!("無法封存審查者 {sid}：{e}");
        return false;
    }
    lock(&shared.inner).review.ephemeral_reviewers.remove(sid);
    true
}

/// Cleans up in-flight review state when a Reviewer session exits without submitting a verdict.
pub(crate) fn on_reviewer_ended(shared: &Arc<Shared>, sid: &SessionId, reason: &str) {
    enum EndedTarget {
        Task(Box<Task>),
        Session(String),
    }

    let targets: Vec<(String, EndedTarget)> = {
        let mut inner = lock(&shared.inner);
        inner.review.ephemeral_reviewers.remove(sid);
        let mut removed = Vec::new();
        inner.review.in_flight.retain(|(key, _), reviewer| {
            if reviewer.as_ref() == Some(sid) {
                removed.push(key.clone());
                false
            } else {
                true
            }
        });
        removed
            .into_iter()
            .filter_map(|key| {
                if let Some(task) = inner.state.tasks.get(&key).cloned() {
                    Some((key, EndedTarget::Task(Box::new(task))))
                } else if inner.state.sessions.contains_key(&key) {
                    inner.review.last_reviewed_diff_hash.remove(&key);
                    Some((key.clone(), EndedTarget::Session(key)))
                } else {
                    None
                }
            })
            .collect()
    };

    for (key, target) in targets {
        match target {
            EndedTarget::Task(task) => {
                let owner = task_owner(shared, &task);
                let assignee = task.assignee.clone();
                let body =
                    format!("REVIEW_SKIPPED {key} reviewer ended without verdict ({reason})");
                notify_owner(
                    shared,
                    owner.as_ref(),
                    assignee.as_deref(),
                    MsgKind::Chat,
                    body,
                );
            }
            EndedTarget::Session(subject_sid) => {
                tracing::warn!(
                    "advisory reviewer {sid} ended without verdict for {subject_sid} ({reason})"
                );
            }
        }
    }
}

/// `on_turn_with_diff`: requests an advisory review when an idle session has new changes.
pub(crate) fn on_turn_with_diff(shared: &Arc<Shared>, sid: &SessionId) {
    let Some(s) = session(shared, sid) else {
        return;
    };
    if s.role == Role::Reviewer {
        return;
    }
    let cfg = shared.session_config(&s);
    if cfg.review.mode() != ReviewMode::OnTurnWithDiff {
        return;
    }
    let Some(hash) = session_diff_hash(shared, &s) else {
        return;
    };
    {
        let mut inner = lock(&shared.inner);
        let last = inner
            .review
            .last_reviewed_diff_hash
            .insert(sid.clone(), hash.clone());
        if last.as_ref() == Some(&hash) {
            return;
        }
    }
    let header = format!(
        "[ertangle review request session={sid}]\nSession: {label}\nAdvisory review of the current changes.",
        label = s.label
    );
    let prompt = review_prompt(
        &cfg,
        header,
        Some(&s),
        &format!("session=\"{sid}\", verdict=comment"),
    );
    dispatch(
        shared,
        Job {
            key: sid.clone(),
            diff_hash: hash,
            owner: s.parent.clone(),
            subject: Some(s),
            prompt,
            cfg,
        },
    );
}

/// `gate_merge`: the reason to defer auto-merging `s`, if any of its tasks lacks approval.
pub(super) fn merge_gate(shared: &Shared, repo: &Path, s: &Session) -> Option<String> {
    let cfg = Config::load(&crate::paths::config_dir(), repo);
    if cfg.review.mode() == ReviewMode::Off || !cfg.review.gate_merge() {
        return None;
    }
    let unapproved = lock(&shared.inner).state.tasks.values().any(|t| {
        t.assignee.as_deref() == Some(s.id.as_str())
            && t.review_verdict != Some(ReviewVerdict::Approve)
    });
    (unapproved && diff_hash(repo, s).is_some())
        .then(|| format!("MERGE_DEFERRED {} awaiting code review", s.label))
}
