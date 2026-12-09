//! Worktree and code review request handlers.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use ertangle_core::{
    now_millis, BusMessage, Event, MsgKind, ReviewComment, Session, Target, WorktreeInfo,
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
        let _ = run_auto_merge(&sh, &sid, strategy);
    });
}

/// Executes one serialized auto-merge inside `AUTO_MERGE_LOCK` (also callable directly in tests).
pub(crate) fn run_auto_merge(
    shared: &Arc<Shared>,
    sid: &str,
    strategy: MergeStrategy,
) -> std::result::Result<String, String> {
    let _guard = AUTO_MERGE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = lock(&shared.inner).state.sessions.get(sid).cloned() else {
        return Err("session not found".to_string());
    };
    if s.branch.is_none() {
        return Err("session has no dedicated worktree branch".to_string());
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
        for (task_id, contract, allow_custom) in contract_tasks {
            let eval = crate::contract::evaluate_task_contract(wt_dir, &contract, allow_custom);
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
                return Err(reason);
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
        return Err(reason);
    }
    match merge_worktree_strategy(&repo, &s, strategy, false) {
        Ok(msg) => {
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
            Err(reason)
        }
    }
}

pub(crate) fn handle_merge(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: String,
    dry_run: bool,
    resolve: bool,
    strategy: Option<MergeStrategy>,
) {
    let sid = shared.resolve_session(&session);
    let sess = lock(&shared.inner).state.sessions.get(&sid).cloned();
    let default_cwd = shared.default_cwd();
    match sess {
        Some(s) => {
            let repo = session_repo(&default_cwd, &s);
            let strategy = crate::config::Config::load(&crate::paths::config_dir(), &repo)
                .git
                .merge_strategy(strategy);
            match merge_worktree_strategy(&repo, &s, strategy, dry_run) {
                Ok(msg) => {
                    let _ = reply.send(Frame::ok_note(msg));
                    if !dry_run {
                        // A merged, finished worker can be archived right away.
                        let sh = shared.clone();
                        std::thread::spawn(move || {
                            sh.sweep_workers();
                        });
                    }
                }
                Err(e) => {
                    if let Some(conflict) = e.downcast_ref::<MergeConflict>() {
                        if resolve {
                            let wt_dir = Path::new(&s.cwd);
                            let prep_res = if strategy == MergeStrategy::Rebase {
                                // Trigger rebase conflict in worktree; ignore non-zero exit code
                                let _ = git_output(wt_dir, &["rebase", &conflict.target]);
                                let conflicts = if !conflict.files.is_empty() {
                                    conflict.files.clone()
                                } else {
                                    git_output(wt_dir, &["diff", "--name-only", "--diff-filter=U"])
                                        .map(|o| {
                                            String::from_utf8_lossy(&o.stdout)
                                                .lines()
                                                .map(str::trim)
                                                .filter(|s| !s.is_empty())
                                                .map(str::to_string)
                                                .collect::<Vec<_>>()
                                        })
                                        .unwrap_or_default()
                                };
                                Ok(conflicts)
                            } else {
                                prepare_conflict_in_worktree(wt_dir, &conflict.target)
                            };

                            match prep_res {
                                Ok(conflicts) => {
                                    let prompt = match strategy {
                                    MergeStrategy::Rebase => format!(
                                        "[ertangle 衝突解決通知]\n在嘗試將分支「{branch}」rebase 至主分支「{target}」時發生 Git 衝突。\n已在你的工作目錄保留合併衝突標記。\n\n衝突檔案：\n{conflict_list}\n\n請執行以下步驟解決衝突：\n1. 檢視衝突檔案中的衝突標記 (<<<<<<<, =======, >>>>>>>)，根據上下文保留正確修改。\n2. 解決衝突後，使用 git add 標記已解決，並執行專案測試確保功能正常。\n3. 確認完成後執行 git rebase --continue 完成 rebase，並透過 ertangle_status 回報進度。",
                                        branch = conflict.branch,
                                        target = conflict.target,
                                        conflict_list = conflicts
                                            .iter()
                                            .map(|f| format!("- {f}"))
                                            .collect::<Vec<_>>()
                                            .join("\n"),
                                    ),
                                    _ => format!(
                                        "[ertangle 衝突解決通知]\n在嘗試將分支「{branch}」合併至主分支「{target}」時發生 Git 合併衝突。\n已在你的工作目錄保留合併衝突標記。\n\n衝突檔案：\n{conflict_list}\n\n請執行以下步驟解決衝突：\n1. 檢視衝突檔案中的衝突標記 (<<<<<<<, =======, >>>>>>>)，根據上下文保留正確修改。\n2. 解決衝突後，執行專案的測試與檢查以確保功能正常。\n3. 確認完成後進行 commit，並透過 ertangle_status 回報進度。",
                                        branch = conflict.branch,
                                        target = conflict.target,
                                        conflict_list = conflicts
                                            .iter()
                                            .map(|f| format!("- {f}"))
                                            .collect::<Vec<_>>()
                                            .join("\n"),
                                    ),
                                };

                                    let send_res = if shared.control(&s.id).is_some() {
                                        send_prompt(
                                            shared,
                                            &s.id,
                                            &prompt,
                                            &[],
                                            Some(ertangle_core::PROMPT_FROM_ERTANGLE),
                                        )
                                    } else if s.native_id.is_some() {
                                        resume_session(
                                            shared,
                                            &s.id,
                                            Some(prompt),
                                            Some(ertangle_core::PROMPT_FROM_ERTANGLE.to_string()),
                                        )
                                        .map(|_| ())
                                    } else {
                                        Err(anyhow::anyhow!(tr!(
                                            "session {label} 已結束且無對話 id，無法自動接續解衝突",
                                            label = s.label
                                        )))
                                    };

                                    match send_res {
                                        Ok(()) => {
                                            let note = tr!(
                                                "已將衝突委派給 {label}，衝突檔案：{files}",
                                                label = s.label,
                                                files = conflicts.join(", ")
                                            );
                                            let _ = reply.send(Frame::ok_note(note));
                                        }
                                        Err(send_err) => {
                                            let abort_cmd = if strategy == MergeStrategy::Rebase {
                                                "rebase"
                                            } else {
                                                "merge"
                                            };
                                            // Abort the failed command; ignore any error
                                            let _ = Command::new("git")
                                                .arg("-C")
                                                .arg(wt_dir)
                                                .args([abort_cmd, "--abort"])
                                                .output();
                                            let _ = reply.send(Frame::error(tr!(
                                                "委派解衝突失敗，已還原 worktree：{send_err}",
                                                send_err = send_err
                                            )));
                                        }
                                    }
                                }
                                Err(prep_err) => {
                                    let abort_cmd = if strategy == MergeStrategy::Rebase {
                                        "rebase"
                                    } else {
                                        "merge"
                                    };
                                    // Abort the failed command; ignore any error
                                    let _ = Command::new("git")
                                        .arg("-C")
                                        .arg(wt_dir)
                                        .args([abort_cmd, "--abort"])
                                        .output();
                                    let _ = reply.send(Frame::error(tr!(
                                        "在 worktree 建立衝突標記失敗：{prep_err}",
                                        prep_err = prep_err
                                    )));
                                }
                            }
                        } else {
                            let msg = tr!(
                                "合併衝突 ({files})；輸入 :merge --resolve 交由 Agent 自動解衝突",
                                files = conflict.files.join(", ")
                            );
                            let _ = reply.send(Frame::error(msg));
                        }
                    } else {
                        let _ = reply.send(Frame::error(tr!("合併失敗：{e}", e = e)));
                    }
                }
            }
        }
        None => {
            if let Some(worker) = crate::xhost_spawn::lookup_remote_worker(shared, &session) {
                crate::xhost_spawn::handle_remote_merge(shared, reply, &worker, dry_run, strategy);
                return;
            }
            let _ = reply.send(Frame::error(tr!(
                "找不到 session {session}",
                session = session
            )));
        }
    }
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
    // Multiple sessions sharing a worktree (handoff) are only cleaned once.
    let mut seen_cwd = std::collections::HashSet::new();
    for s in candidates {
        let repo = session_repo(&default_cwd, &s);
        if !seen_cwd.insert(s.cwd.clone()) || crate::git::worktree_gone(&repo, &s) {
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
            "；略過 {count} 個：{list} (可用 --force 強制移除)",
            count = skipped.len(),
            list = skipped.join("、")
        ));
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
            "[ertangle 程式碼審查註解]\n位置：{location}\n意見：{comment}\n請針對上述位置與審查意見修正程式碼。"
        );
        // Ignore if target session has exited or cannot receive input
        let _ = ctl.send_input(&prompt);
    }
    let _ = reply.send(Frame::ok_note(tr!("已送出審查註解")));
}
