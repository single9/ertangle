//! Worktree and code review request handlers.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use ertangle_core::{
    now_millis, BusMessage, Event, MsgKind, ReviewComment, Session, SessionStatus, Target,
    WorktreeInfo,
};
use ertangle_protocol::{Frame, MergeStrategy};
use tr::tr;

use crate::git::{
    compute_worktree_diff, compute_worktree_diff_with_options, create_worktree_pr,
    discard_worktree_change, gc_block_reason, git_output, git_status_summary,
    merge_worktree_strategy, prepare_conflict_in_worktree, remove_worktree, session_repo,
    DiffOptions, MergeConflict,
};
use crate::handlers::session::{resume_session, send_prompt};
use crate::{lock, new_id, ClientTx, Shared};

pub(crate) fn collect_worktrees(shared: &Shared) -> Vec<WorktreeInfo> {
    let sessions: Vec<Session> = lock(&shared.inner)
        .state
        .sessions_sorted()
        .into_iter()
        .filter(|s| s.branch.is_some())
        .cloned()
        .collect();
    let mut out = Vec::with_capacity(sessions.len());
    for s in sessions {
        let path = Path::new(&s.cwd);
        let (changed_files, summary) = if path.is_dir() {
            git_status_summary(path)
        } else {
            (0, tr!("(已移除)"))
        };
        out.push(WorktreeInfo {
            session: s.id,
            label: s.label,
            path: s.cwd,
            branch: s.branch.unwrap_or_default(),
            live: s.status.is_live(),
            changed_files,
            summary,
        });
    }
    out
}

pub(crate) fn handle_list(shared: &Arc<Shared>, reply: &ClientTx) {
    let worktrees = collect_worktrees(shared);
    let _ = reply.send(Frame::Worktrees { worktrees });
}

pub(crate) fn handle_diff(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    opts: DiffOptions,
) {
    let sid = shared.resolve_session(&session);
    let sess = lock(&shared.inner).state.sessions.get(&sid).cloned();
    match sess {
        Some(s) if s.scratch => {
            let _ = reply.send(Frame::error(crate::xhost_spawn::scratch_no_branch()));
        }
        Some(s) => match compute_worktree_diff_with_options(Path::new(&s.cwd), &opts) {
            Ok(diff) => {
                let _ = reply.send(Frame::Diff {
                    session: s.id,
                    branch: s.branch,
                    cwd: s.cwd,
                    diff,
                });
            }
            Err(e) => {
                let _ = reply.send(Frame::error(tr!("取得 diff 失敗：{e}", e = e)));
            }
        },
        None => {
            if let Some(worker) = crate::xhost_spawn::lookup_remote_worker(shared, &session) {
                crate::xhost_spawn::handle_remote_diff(shared, reply, &worker, opts);
                return;
            }
            let _ = reply.send(Frame::error(tr!(
                "找不到 session {session}",
                session = session
            )));
        }
    }
}

pub(crate) fn handle_discard(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    file: String,
    patch: Option<String>,
) {
    let sid = shared.resolve_session(&session);
    let sess = lock(&shared.inner).state.sessions.get(&sid).cloned();
    match sess {
        Some(s) => {
            let wt_dir = Path::new(&s.cwd);
            match discard_worktree_change(wt_dir, &file, patch.as_deref()) {
                Ok(msg) => {
                    if let Ok(diff) = compute_worktree_diff(wt_dir) {
                        let _ = reply.send(Frame::Diff {
                            session: s.id,
                            branch: s.branch,
                            cwd: s.cwd,
                            diff,
                        });
                    }
                    let _ = reply.send(Frame::ok_note(msg));
                }
                Err(e) => {
                    let _ = reply.send(Frame::error(tr!("退回變更失敗：{e}", e = e)));
                }
            }
        }
        None => {
            let _ = reply.send(Frame::error(tr!(
                "找不到 session {session}",
                session = session
            )));
        }
    }
}

static AUTO_MERGE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Serializes an automatic merge for a worker whose task just completed when
/// `[git] auto_merge_queue` is enabled (T107).
pub(crate) fn spawn_auto_merge_if_enabled(shared: &Arc<Shared>, sid: &str) {
    let Some(s) = lock(&shared.inner).state.sessions.get(sid).cloned() else {
        return;
    };
    if s.branch.is_none() {
        return;
    }
    let repo = session_repo(&shared.default_cwd(), &s);
    let cfg = crate::config::Config::load(&crate::paths::config_dir(), &repo);
    if !cfg.git.auto_merge_queue() {
        return;
    }
    let strategy = cfg.git.merge_strategy(None);
    let sh = shared.clone();
    let sid = sid.to_string();
    std::thread::spawn(move || {
        // Runs detached, so nobody else sees the error: log it.
        if let Err(e) = run_auto_merge(&sh, &sid, strategy) {
            tracing::warn!(session = %sid, error = %e, "auto-merge failed");
        }
    });
}

/// Executes one serialized auto-merge inside `AUTO_MERGE_LOCK` (also callable directly in tests).
pub(crate) fn run_auto_merge(
    shared: &Arc<Shared>,
    sid: &str,
    strategy: MergeStrategy,
) -> anyhow::Result<String> {
    let _guard = AUTO_MERGE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = lock(&shared.inner).state.sessions.get(sid).cloned() else {
        anyhow::bail!("session not found");
    };
    if s.branch.is_none() {
        anyhow::bail!("session has no dedicated worktree branch");
    }
    let contract_tasks: Vec<(String, ertangle_core::TaskContract, bool)> = {
        let inner = lock(&shared.inner);
        inner
            .state
            .tasks
            .values()
            .filter(|t| t.assignee.as_deref() == Some(sid))
            .filter_map(|t| {
                t.contract
                    .as_ref()
                    .filter(|c| !c.is_empty())
                    .map(|c| (t.id.clone(), c.clone(), t.created_by.is_none()))
            })
            .collect()
    };
    let wt_dir = Path::new(&s.cwd);
    if wt_dir.is_dir() {
        let sandbox = super::session::session_outer_sandbox(shared, &s);
        for (task_id, contract, allow_custom) in contract_tasks {
            let eval = crate::contract::evaluate_task_contract(
                wt_dir,
                &contract,
                allow_custom,
                sandbox.as_ref(),
            );
            if !eval.violations.is_empty() {
                let reason = format!(
                    "contract violation(s) on task {task_id}: {}",
                    eval.violations.join("; ")
                );
                let target = s.parent.clone().unwrap_or_else(|| s.id.clone());
                // Best-effort notification; the merge error is still returned below.
                let _ = shared.deliver_message(
                    Some(s.id.clone()),
                    Target::Direct(target),
                    ertangle_core::MsgKind::Chat,
                    format!("MERGE_FAILED {} {reason}", s.label),
                    None,
                );
                anyhow::bail!(reason);
            }
        }
    }
    let repo = session_repo(&shared.default_cwd(), &s);
    if let Some(reason) = super::review::merge_gate(shared, &repo, &s) {
        let target = s.parent.clone().unwrap_or_else(|| s.id.clone());
        // Passive notice; the verdict handler retries the merge on approval.
        let _ = shared.deliver_message(
            Some(s.id.clone()),
            Target::Direct(target),
            ertangle_core::MsgKind::Status,
            reason.clone(),
            None,
        );
        anyhow::bail!(reason);
    }
    match merge_worktree_strategy(&repo, &s, strategy, false) {
        Ok(msg) => {
            shared.record_merge(&repo, &s);
            shared.sweep_workers();
            if let Some(parent) = s.parent.clone() {
                let _ = shared.deliver_message(
                    Some(s.id.clone()),
                    Target::Direct(parent),
                    ertangle_core::MsgKind::Status,
                    format!("MERGE_DONE {} {msg}", s.label),
                    None,
                );
            }
            Ok(msg)
        }
        Err(e) => {
            let reason = e.to_string();
            let target = s.parent.clone().unwrap_or_else(|| s.id.clone());
            let _ = shared.deliver_message(
                Some(s.id.clone()),
                Target::Direct(target),
                ertangle_core::MsgKind::Chat,
                format!("MERGE_FAILED {} {reason}", s.label),
                None,
            );
            Err(e)
        }
    }
}

/// Before an idle worker gets a new task, brings its clean, fully merged worktree up to the
/// main workspace so it does not start from a stale base. Best-effort.
pub(crate) fn refresh_idle_worktree(shared: &Arc<Shared>, sid: &str) {
    let session = {
        let inner = lock(&shared.inner);
        let target = inner.state.successor_of(sid);
        inner.state.sessions.get(&target).cloned()
    };
    let Some(s) = session else {
        return;
    };
    let idle = matches!(s.status, SessionStatus::Idle | SessionStatus::Sleeping);
    if (!idle && s.status.is_live()) || shared.cwd_running_by_other(&s).is_some() {
        return;
    }
    let repo = session_repo(&shared.default_cwd(), &s);
    if let Err(e) = crate::git::fast_forward_worktree(&repo, &s) {
        tracing::warn!(session = %s.id, error = %e, "worktree fast-forward failed");
    }
}

/// Options of a [`ertangle_protocol::Request::WorktreeMerge`].
pub(crate) struct MergeOpts {
    pub dry_run: bool,
    pub resolve: bool,
    pub auto_resolve: bool,
    pub requester: Option<String>,
    pub strategy: Option<MergeStrategy>,
}

pub(crate) fn handle_merge(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    opts: MergeOpts,
) {
    let sid = shared.resolve_session(&session);
    let sess = lock(&shared.inner).state.sessions.get(&sid).cloned();
    let Some(s) = sess else {
        if let Some(worker) = crate::xhost_spawn::lookup_remote_worker(shared, &session) {
            crate::xhost_spawn::handle_remote_merge(
                shared,
                reply,
                &worker,
                opts.dry_run,
                opts.strategy,
            );
            return;
        }
        let _ = reply.send(Frame::error(tr!(
            "找不到 session {session}",
            session = session
        )));
        return;
    };
    if s.scratch {
        let _ = reply.send(Frame::error(crate::xhost_spawn::scratch_no_branch()));
        return;
    }
    let frame = match merge_or_resolve(shared, &s, &opts) {
        Ok(note) => Frame::ok_note(note),
        Err(message) => Frame::error(message),
    };
    let _ = reply.send(frame);
}

impl Shared {
    /// Remembers the commit `s` was merged at, so it is not offered for merging again.
    fn record_merge(self: &Arc<Self>, repo: &Path, s: &Session) {
        let tip = s
            .branch
            .as_deref()
            .and_then(|branch| crate::git::branch_tip(repo, branch));
        self.emit(Event::SessionMerged {
            session: s.id.clone(),
            // Without a branch there is nothing left to merge.
            tip: Some(tip.unwrap_or_default()),
        });
    }

    /// After a turn of a merged session, checks in the background whether it has new work.
    pub(crate) fn recheck_merged_branch(self: &Arc<Self>, sid: &str) {
        let is_merged = lock(&self.inner)
            .state
            .sessions
            .get(sid)
            .is_some_and(|s| s.merged_tip.is_some());
        if is_merged {
            let (shared, sid) = (self.clone(), sid.to_string());
            std::thread::spawn(move || shared.withdraw_stale_merge(&sid));
        }
    }

    /// Withdraws the merged mark of `sid` when its branch or worktree changed since the merge.
    pub(crate) fn withdraw_stale_merge(self: &Arc<Self>, sid: &str) {
        let Some(s) = self.session_snapshot(sid) else {
            return;
        };
        let Some(tip) = s.merged_tip.as_deref() else {
            return;
        };
        let repo = session_repo(&self.default_cwd(), &s);
        if !crate::git::has_work_since(&repo, &s, tip) {
            return;
        }
        let mut inner = lock(&self.inner);
        // Another merge may have finished while git ran.
        let is_same_merge = inner
            .state
            .sessions
            .get(sid)
            .is_some_and(|now| now.merged_tip == s.merged_tip);
        if is_same_merge {
            self.emit_locked(
                &mut inner,
                Event::SessionMerged {
                    session: s.id.clone(),
                    tip: None,
                },
            );
        }
    }
}

/// Merges `s`; on conflict resolves it mechanically or hands it to the worker.
fn merge_or_resolve(
    shared: &Arc<Shared>,
    s: &Session,
    opts: &MergeOpts,
) -> std::result::Result<String, String> {
    let repo = session_repo(&shared.default_cwd(), s);
    let git_cfg = crate::config::Config::load(&crate::paths::config_dir(), &repo).git;
    let strategy = git_cfg.merge_strategy(opts.strategy);
    let merge = || merge_worktree_strategy(&repo, s, strategy, opts.dry_run);
    let merged = |msg: String| {
        if !opts.dry_run {
            shared.record_merge(&repo, s);
            // A merged, finished worker can be archived right away.
            let sh = shared.clone();
            std::thread::spawn(move || {
                sh.sweep_workers();
            });
        }
        msg
    };
    let failed = |e: anyhow::Error| tr!("合併失敗：{e}", e = e);
    let mut err = match merge() {
        Ok(msg) => return Ok(merged(msg)),
        Err(e) => e,
    };
    let resolve = opts.resolve || (opts.auto_resolve && git_cfg.auto_resolve_conflicts());
    let wt_dir = Path::new(&s.cwd);
    // A rebase would replay the original commits and drop the resolving merge commit.
    if resolve && strategy != MergeStrategy::Rebase {
        if let Some(conflict) = err.downcast_ref::<MergeConflict>() {
            match crate::automerge::try_auto_resolve(wt_dir, &conflict.target) {
                Ok(Some(files)) => match merge() {
                    Ok(msg) => {
                        return Ok(merged(tr!(
                            "{msg} (已自動解決衝突：{files})",
                            msg = msg,
                            files = files.join(", ")
                        )))
                    }
                    Err(e) => err = e,
                },
                Ok(None) => {}
                Err(e) => return Err(failed(e)),
            }
        }
    }
    let Some(conflict) = err.downcast_ref::<MergeConflict>() else {
        return Err(failed(err));
    };
    if resolve {
        return delegate_conflict(shared, s, conflict, strategy, opts.requester.as_deref());
    }
    let files = conflict.files.join(", ");
    Err(if opts.auto_resolve || opts.requester.is_some() {
        tr!(
            "合併衝突 ({files})；worktree：{path}。以 resolve=true (CLI：--resolve) 重試可交由 worker 解衝突",
            files = files,
            path = s.cwd
        )
    } else {
        tr!(
            "合併衝突 ({files})；輸入 :merge --resolve 交由 Agent 自動解衝突",
            files = files
        )
    })
}

/// Leaves conflict markers in the worktree and wakes (or resumes) the worker to fix them.
fn delegate_conflict(
    shared: &Arc<Shared>,
    s: &Session,
    conflict: &MergeConflict,
    strategy: MergeStrategy,
    requester: Option<&str>,
) -> std::result::Result<String, String> {
    let wt_dir = Path::new(&s.cwd);
    let unreachable_worker = |reason: String| {
        tr!(
            "合併衝突 ({files})，無法交由 {label} 處理：{reason}。請在 worktree {path} 合併 {target}、解決衝突並 commit 後重新合併",
            files = conflict.files.join(", "),
            label = s.label,
            reason = reason,
            path = s.cwd,
            target = conflict.target
        )
    };
    let alive = shared.control(&s.id).is_some();
    if !alive && s.native_id.is_none() {
        return Err(unreachable_worker(tr!("session 已結束且無法接續")));
    }

    let abort = || {
        let cmd = if strategy == MergeStrategy::Rebase {
            "rebase"
        } else {
            "merge"
        };
        // Abort the failed command; ignore any error
        let _ = Command::new("git")
            .arg("-C")
            .arg(wt_dir)
            .args([cmd, "--abort"])
            .output();
    };
    let prepared = if strategy == MergeStrategy::Rebase {
        // Trigger rebase conflict in worktree; ignore non-zero exit code
        let _ = git_output(wt_dir, &["rebase", &conflict.target]);
        Ok(conflict.files.clone())
    } else {
        prepare_conflict_in_worktree(wt_dir, &conflict.target)
    };
    let conflicts = match prepared {
        Ok(conflicts) => conflicts,
        Err(prep_err) => {
            abort();
            return Err(tr!(
                "在 worktree 建立衝突標記失敗：{prep_err}",
                prep_err = prep_err
            ));
        }
    };

    let conflict_list = conflicts
        .iter()
        .map(|f| format!("- {f}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut prompt = match strategy {
        MergeStrategy::Rebase => format!(
            "[ertangle merge conflict]\nRebasing branch `{branch}` onto `{target}` hit Git conflicts. Conflict markers are left in your working directory.\n\nConflicted files:\n{conflict_list}\n\nResolve them:\n1. Inspect the conflict markers (<<<<<<<, =======, >>>>>>>) and keep the correct changes.\n2. `git add` the resolved files and run the project tests.\n3. Run `git rebase --continue`, then report with ertangle_status.",
            branch = conflict.branch,
            target = conflict.target,
        ),
        _ => format!(
            "[ertangle merge conflict]\nMerging branch `{branch}` into `{target}` hit Git conflicts. Conflict markers are left in your working directory.\n\nConflicted files:\n{conflict_list}\n\nResolve them:\n1. Inspect the conflict markers (<<<<<<<, =======, >>>>>>>) and keep the correct changes.\n2. Run the project tests and checks.\n3. Commit, then report with ertangle_status.",
            branch = conflict.branch,
            target = conflict.target,
        ),
    };
    let requester = requester
        .map(|r| shared.resolve_session(r))
        .or_else(|| s.parent.clone())
        .filter(|r| *r != s.id);
    if let Some(to) = &requester {
        let task_id = conflict_task_id(shared, &s.id);
        // This asks for a second `TASK_DONE`, which has to wake the requester again.
        crate::report_dedupe::forget(&mut lock(&shared.inner).report_wakes, &task_id);
        prompt.push_str(&format!(
            "\n4. After committing, send `TASK_DONE {task_id} conflicts resolved` with ertangle_send (to=\"{to}\", or `ertangle send {to}`), then end your turn."
        ));
    }

    let from = Some(ertangle_core::PROMPT_FROM_ERTANGLE);
    let sent = if alive {
        send_prompt(shared, &s.id, &prompt, &[], from)
    } else {
        resume_session(shared, &s.id, Some(prompt), from.map(str::to_string)).map(|_| ())
    };
    if let Err(send_err) = sent {
        abort();
        return Err(unreachable_worker(send_err.to_string()));
    }
    let files = conflicts.join(", ");
    Ok(match requester {
        Some(_) => tr!(
            "已將衝突委派給 {label}，衝突檔案：{files}。請等它回報 TASK_DONE 後重新合併",
            label = s.label,
            files = files
        ),
        None => tr!(
            "已將衝突委派給 {label}，衝突檔案：{files}",
            label = s.label,
            files = files
        ),
    })
}

/// The task the worker is on, preferring unfinished ones; falls back to its session id.
fn conflict_task_id(shared: &Shared, sid: &str) -> String {
    let inner = lock(&shared.inner);
    let mine = || {
        inner
            .state
            .tasks
            .values()
            .filter(|t| t.assignee.as_deref() == Some(sid))
    };
    mine()
        .find(|t| t.status != ertangle_core::TaskStatus::Done)
        .or_else(|| mine().next())
        .map_or_else(|| sid.to_string(), |t| t.id.clone())
}

pub(crate) fn handle_pr(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    title: String,
    body: String,
) {
    let sid = shared.resolve_session(&session);
    let sess = lock(&shared.inner).state.sessions.get(&sid).cloned();
    match sess {
        Some(s) => match create_worktree_pr(&s, &title, &body) {
            Ok(url) => {
                let _ = reply.send(Frame::ok_note(url));
            }
            Err(e) => {
                let _ = reply.send(Frame::error(tr!("建立 PR 失敗：{e}", e = e)));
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

pub(crate) fn handle_gc(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: Option<String>,
    force: bool,
) {
    let target_sid = session.map(|s| shared.resolve_session(&s));
    let default_cwd = shared.default_cwd();
    let candidates: Vec<Session> = {
        let inner = lock(&shared.inner);
        inner
            .state
            .sessions
            .values()
            .filter(|s| {
                s.branch.is_some()
                    && match &target_sid {
                        Some(id) => &s.id == id,
                        None => !s.status.is_live(),
                    }
            })
            .cloned()
            .collect()
    };
    let mut removed = 0usize;
    let mut skipped: Vec<String> = Vec::new();
    let mut can_force = false;
    // Multiple sessions sharing a worktree (handoff) are only cleaned once.
    let mut seen_cwd = std::collections::HashSet::new();
    for s in candidates {
        let repo = session_repo(&default_cwd, &s);
        if !seen_cwd.insert(s.cwd.clone()) || crate::git::worktree_gone(&repo, &s) {
            continue;
        }
        // Not even with `force`: the resume needs the worktree.
        if shared.is_waiting_for_quota(&s.id) {
            skipped.push(tr!(
                "{label} ({reason})",
                label = s.label,
                reason = crate::sweep::waiting_reason()
            ));
            continue;
        }
        if let Some(user) = shared.cwd_in_use_by_other(&s) {
            skipped.push(tr!(
                "{label} (worktree 仍被 {user} 使用)",
                label = s.label,
                user = user
            ));
            continue;
        }
        if !force {
            if let Some(reason) = gc_block_reason(&repo, &s) {
                skipped.push(tr!("{label} ({reason})", label = s.label, reason = reason));
                can_force = true;
                continue;
            }
        }
        match remove_worktree(&repo, &s, force) {
            Ok(()) => removed += 1,
            Err(e) => skipped.push(tr!("{label} (移除失敗：{e})", label = s.label, e = e)),
        }
    }
    let mut note = tr!("已清理 {removed} 個 worktree", removed = removed);
    if !skipped.is_empty() {
        note.push_str(&tr!(
            "；略過 {count} 個：{list}",
            count = skipped.len(),
            list = skipped.join("、")
        ));
        if can_force {
            note.push_str(&tr!(" (可用 --force 強制移除)"));
        }
    }
    let _ = reply.send(Frame::ok_note(note));
}

pub(crate) fn handle_comment(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    location: String,
    comment: String,
) {
    let sid = shared.resolve_session(&session);
    let review = ReviewComment {
        id: new_id("rev"),
        session: sid.clone(),
        location: location.clone(),
        comment: comment.clone(),
        ts: now_millis(),
    };
    shared.emit(Event::ReviewCommented { review });
    let message = BusMessage {
        id: new_id("msg"),
        from: "reviewer".into(),
        to: Target::Direct(sid.clone()),
        kind: MsgKind::Chat,
        body: format!("[review @ {location}] {comment}"),
        reply_to: None,
        ts: now_millis(),
        project_root: None,
    };
    shared.emit(Event::BusMessage { message });

    if let Some((target_id, ctl)) = shared.control(&sid) {
        shared.wake_if_sleeping(&target_id, &ctl);
        let prompt = format!(
            "[ertangle code review comment]\nLocation: {location}\nComment: {comment}\nFix the code at that location accordingly."
        );
        // Ignore if target session has exited or cannot receive input
        let _ = ctl.send_input(&prompt);
    }
    let _ = reply.send(Frame::ok_note(tr!("已送出審查註解")));
}
