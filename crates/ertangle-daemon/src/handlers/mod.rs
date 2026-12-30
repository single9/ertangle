//! Request dispatch module.

mod deferred;
pub(crate) mod review;
pub(crate) mod session;
pub(crate) mod task;
pub(crate) mod worktree;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ertangle_protocol::{Frame, Request};
use tr::tr;

use crate::{lock, AuthResult, ClientTx, Shared, VERSION};

/// Cold-cache hint thresholds of the projects with sessions that differ from `default`.
fn cold_hints_by_project(shared: &Shared, default: u64) -> BTreeMap<String, u64> {
    let roots: BTreeSet<String> = lock(&shared.inner)
        .state
        .sessions
        .values()
        .map(|s| s.project_root().to_string())
        .collect();
    let config_dir = crate::config_dir();
    roots
        .into_iter()
        .filter_map(|root| {
            let tokens = crate::config::Config::load(&config_dir, Path::new(&root))
                .auto_compact
                .cold_hint_min_tokens();
            (tokens != default).then_some((root, tokens))
        })
        .collect()
}

pub(crate) fn dispatch(shared: &Arc<Shared>, reply: &ClientTx, req: Request) {
    match req {
        Request::Hello {
            client,
            since,
            token,
            epoch,
            caps,
        } => {
            if shared.auth_token().is_some() {
                let auth = reply
                    .transport_identity()
                    .map(|id| shared.authenticate_noise(&id))
                    .unwrap_or_else(|| shared.authenticate_hello(token.as_deref()));
                match auth {
                    AuthResult::SharedToken => {}
                    AuthResult::Peer { host } => reply.set_peer_host(&host),
                    AuthResult::Rejected { .. } => {
                        let _ = reply.send(Frame::error(tr!("遠端認證失敗：token 不符")));
                        return;
                    }
                }
            }
            if client == "auth" || client == crate::xhost::RELAY_CLIENT {
                return;
            }
            reply.set_caps(&caps);
            let cold_hint_min_tokens =
                crate::config::Config::load(&crate::config_dir(), &shared.default_cwd())
                    .auto_compact
                    .cold_hint_min_tokens();
            let cold_hint_by_project = if client == "web" {
                cold_hints_by_project(shared, cold_hint_min_tokens)
            } else {
                Default::default()
            };
            let _ = reply.send(Frame::Ready {
                pid: std::process::id(),
                version: VERSION.to_string(),
                epoch: shared.epoch.clone(),
                cold_hint_min_tokens,
                cold_hint_by_project,
            });
            // Mismatched (or missing) epoch means the client's seq belongs to a different log, so incremental sync is disallowed.
            let since = since.filter(|_| epoch.as_deref() == Some(shared.epoch.as_str()));

            // M4 incremental event sync: if `since` is within the backlog range, only replay delta events.
            let mut inner = lock(&shared.inner);
            let can_incremental = since.is_some_and(|s| {
                inner
                    .backlog
                    .front()
                    .is_some_and(|first| s + 1 >= first.seq)
                    || s == inner.seq
            });
            if let (Some(since_seq), true) = (since, can_incremental) {
                for rec in inner.backlog.iter().filter(|r| r.seq > since_seq) {
                    let _ = reply.send(Frame::Record {
                        record: Box::new(rec.clone()),
                    });
                }
            } else {
                let snap = inner.state.clone();
                let _ = reply.send(Frame::Snapshot {
                    state: Box::new(snap),
                });
            }
            if !inner.clients.iter().any(|c| c.same_channel(reply)) {
                inner.clients.push(reply.clone());
            }
        }

        Request::Snapshot => {
            let snap = shared.snapshot();
            let _ = reply.send(Frame::Snapshot {
                state: Box::new(snap),
            });
        }

        Request::StateSummary => {
            // Client may have disconnected before reading the reply.
            let _ = reply.send(Frame::Snapshot {
                state: Box::new(shared.state_summary()),
            });
        }

        Request::RefreshAuth => {
            shared.refresh_auth_statuses();
            // Client may have disconnected before reading the reply.
            let _ = reply.send(Frame::ok_note(tr!("已重新偵測登入狀態")));
        }

        Request::RemoteInfo => {
            let _ = reply.send(Frame::RemoteInfo {
                info: shared.remote_info(),
            });
        }

        Request::Shutdown => {
            let _ = reply.send(Frame::ok_note(tr!("daemon 關閉中")));
            let shared = shared.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(150));
                shared.shutdown();
            });
        }

        Request::Restart => {
            let _ = reply.send(Frame::ok_note(tr!("daemon 重啟中")));
            let shared = shared.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(150));
                shared.restart();
            });
        }

        // Session
        Request::Spawn(spawn) => session::handle_spawn(shared, reply, spawn),
        Request::Prompt {
            session,
            text,
            attachments,
            queue,
        } => session::handle_prompt(shared, reply, session, text, attachments, queue),
        Request::Exec {
            session,
            command,
            attach_to_prompt,
        } => session::handle_exec(shared, reply, session, command, attach_to_prompt),
        Request::ShellHistory(query) => session::handle_shell_history(shared, reply, query),
        Request::QueueClear { session } => session::handle_queue_clear(shared, reply, session),
        Request::QueuePop { session } => session::handle_queue_pop(shared, reply, session),
        Request::Cancel { session } => session::handle_cancel(shared, reply, session),
        Request::SendNow { session } => session::handle_send_now(shared, reply, session),
        Request::Kill { session } => session::handle_kill(shared, reply, session),
        Request::KillSpawned { caller, session } => {
            session::handle_kill_spawned(shared, reply, &caller, &session)
        }
        Request::KillBgProc {
            session,
            pid,
            force,
        } => session::handle_kill_bg_proc(shared, reply, session, pid, force),
        Request::Resume { session, prompt } => {
            session::handle_resume(shared, reply, session, prompt)
        }
        Request::Handoff {
            session,
            kind,
            model,
            effort,
            note,
            role,
            parent,
            force,
        } => session::handle_handoff(
            shared, reply, session, kind, model, effort, note, role, parent, force,
        ),
        Request::SessionRemove { session, force } => {
            session::handle_remove(shared, reply, session, force)
        }
        Request::Clear { session, force } => session::handle_clear(shared, reply, session, force),
        Request::Sleep { session } => session::handle_sleep(shared, reply, session),
        Request::Wake { session } => session::handle_wake(shared, reply, session),
        Request::SessionConfig {
            session,
            model,
            effort,
        } => session::handle_config(shared, reply, session, model, effort),
        Request::SessionBudget {
            session,
            budget_usd,
        } => session::handle_budget(shared, reply, session, budget_usd),
        Request::SessionTokenLimit { session, tokens } => {
            session::handle_token_limit(shared, reply, session, tokens)
        }
        Request::McpPermission {
            session,
            title,
            detail,
        } => session::handle_mcp_permission(shared, reply, session, title, detail),
        Request::ApprovalAsk {
            session,
            tool,
            input,
        } => session::handle_approval_ask(shared, reply, session, tool, input),
        Request::Permission {
            session,
            req,
            decision,
        } => session::handle_permission(shared, reply, session, req, decision),
        Request::McpQuestion {
            session,
            question,
            header,
            options,
            multi_select,
        } => session::handle_mcp_question(
            shared,
            reply,
            session,
            question,
            header,
            options,
            multi_select,
        ),
        Request::AnswerQuestion {
            session,
            id,
            answers,
        } => session::handle_answer_question(shared, reply, session, id, answers),
        Request::SessionLabel { session, label } => {
            session::handle_label(shared, reply, session, label)
        }
        Request::SessionNote { session, note } => {
            session::handle_note(shared, reply, session, note)
        }
        Request::CheckpointUpdate {
            session,
            verified_facts,
            ruled_out,
            next_step,
            replace,
        } => {
            let sid = shared.resolve_session(&session);
            let mut cp = lock(&shared.inner)
                .state
                .checkpoints
                .get(&sid)
                .cloned()
                .unwrap_or_default();
            cp.merge_update(
                verified_facts,
                ruled_out,
                next_step,
                None,
                replace,
                ertangle_core::now_millis(),
            );
            shared.emit(ertangle_core::Event::CheckpointUpdated {
                session: sid,
                checkpoint: cp,
            });
            let _ = reply.send(Frame::ok());
        }
        Request::ArtifactShare {
            session,
            kind,
            path,
            note,
        } => session::handle_artifact(shared, reply, session, kind, path, note),

        // Bus
        Request::BusSend {
            from,
            to,
            kind,
            body,
            reply_to,
            project,
        } => shared.handle_bus_send(
            reply,
            crate::bus::BusSendParams {
                from,
                to,
                kind,
                body,
                reply_to,
                project,
            },
        ),
        Request::BusRelay {
            origin_host,
            from,
            project_root,
            to,
            kind,
            body,
            id,
            reply_to,
            hops,
            req_id,
            project_name,
        } => shared.handle_bus_relay(
            reply,
            crate::xhost::RelayMsg {
                origin_host,
                from,
                project_root,
                project_name,
                to,
                kind,
                body,
                id,
                reply_to,
                hops,
                req_id,
            },
        ),
        Request::XferRelay {
            origin_host,
            project_root,
            project_name,
            req_id,
            payload,
            blob_len,
        } => {
            // A blob frame is consumed by the connection reader (it must read the raw bytes
            // that follow the line); reaching this point with one means an unsupported path.
            if blob_len.is_some() {
                let _ = reply.send(Frame::error(tr!("此連線不支援二進位區塊")));
            } else {
                shared.handle_xfer_relay(
                    reply,
                    &origin_host,
                    crate::xfer::ProjectRef {
                        root: &project_root,
                        name: project_name.as_deref(),
                    },
                    req_id,
                    &payload,
                    None,
                );
            }
        }
        Request::XferStart {
            target,
            branch,
            from,
        } => shared.handle_xfer_start(reply, &target, &branch, from),
        Request::XferResume { xfer_id } => shared.handle_xfer_resume(reply, &xfer_id),
        Request::XHostSpawnRelay {
            origin_host,
            origin_project,
            project_root,
            req_id,
            spawn,
            project_name,
            origin_session,
            origin_label,
        } => crate::xhost_spawn::handle_xhost_spawn_relay(
            shared,
            reply,
            origin_host,
            origin_project,
            project_root,
            project_name,
            origin_session.zip(origin_label),
            req_id,
            *spawn,
        ),
        Request::XHostFetchRelay {
            origin_host,
            project_root,
            req_id,
            payload,
        } => crate::xhost_spawn::handle_xhost_fetch_relay(
            shared,
            reply,
            &origin_host,
            &project_root,
            req_id,
            &payload,
        ),
        Request::XHostKillRelay {
            origin_host,
            req_id,
            session,
        } => crate::xhost_spawn::handle_xhost_kill_relay(
            shared,
            reply,
            &origin_host,
            req_id,
            &session,
        ),
        Request::XHostPair {
            host,
            pair_id,
            code,
            addr,
        } => crate::xhost_spawn::handle_xhost_pair(shared, reply, host, pair_id, code, addr),
        // `server.rs` serves these on unauthenticated remote connections only.
        Request::PairInit { .. } | Request::PairConfirm { .. } => {
            let _ = reply.send(Frame::error(tr!("配對訊息僅限尚未認證的遠端連線")));
        }
        // `server.rs` consumes these where they are allowed.
        Request::ClientStream => {
            let _ = reply.send(Frame::error(tr!("串流用途只能在主機連結串流的第一行宣告")));
        }
        Request::ProxyHost { .. } => {
            let _ = reply.send(Frame::error(tr!(
                "主機代理僅限本機連線，且必須是連線的第一個請求"
            )));
        }
        Request::XHostConfig => crate::xhost_spawn::handle_xhost_config(shared, reply),
        Request::XHostPeers { peers_op } => {
            crate::xhost_peers::handle_xhost_peers(shared, reply, peers_op)
        }
        Request::RelayPing { req_id } => {
            let _ = reply.send(Frame::relay_ack(req_id, true, None));
        }
        Request::BusInbox {
            session,
            unread_only,
            channel,
        } => shared.handle_bus_inbox(reply, session, unread_only, channel),
        Request::BusWait {
            session,
            from,
            reply_to,
            timeout_ms,
            channel,
        } => shared.handle_bus_wait(reply, session, from, reply_to, timeout_ms, channel),
        Request::BusSubscribe {
            session,
            add,
            remove,
        } => shared.handle_bus_subscribe(reply, session, add, remove),

        // Task
        Request::TaskCreate {
            title,
            detail,
            assignee,
            created_by,
            depends_on,
            project_root,
            contract,
        } => task::handle_create(
            shared,
            reply,
            task::CreateTaskArgs {
                title,
                detail,
                assignee,
                created_by,
                depends_on,
                project_root,
                contract,
            },
        ),
        Request::TaskUpdate {
            id,
            status,
            assignee,
            detail,
            amend,
            ack_amendments,
            actor,
        } => task::handle_update(
            shared,
            reply,
            task::UpdateArgs {
                id,
                status,
                assignee,
                detail,
                amend,
                ack_amendments,
                actor,
            },
        ),
        Request::TaskDelete { id } => task::handle_delete(shared, reply, id),
        Request::TaskSetSpawn { id, spawn } => deferred::handle_set_spawn(shared, reply, id, spawn),
        Request::SpawnDeferrable {
            spawn,
            task_id,
            max_used_percent,
        } => deferred::handle_spawn_deferrable(shared, reply, spawn, task_id, max_used_percent),
        Request::ReviewSubmit {
            task_id,
            session,
            verdict,
            summary,
        } => review::handle_review_submit(shared, reply, task_id, session, verdict, summary),

        // Worktree & Review
        Request::WorktreeList => worktree::handle_list(shared, reply),
        Request::WorktreeDiff {
            session,
            stat_only,
            paths,
            max_lines,
            fold_generated,
        } => worktree::handle_diff(
            shared,
            reply,
            session,
            crate::git::DiffOptions {
                stat_only,
                paths,
                max_lines,
                fold_generated,
            },
        ),
        Request::WorktreeDiscard {
            session,
            file,
            patch,
        } => worktree::handle_discard(shared, reply, session, file, patch),
        Request::WorktreeMerge {
            session,
            dry_run,
            resolve,
            auto_resolve,
            requester,
            strategy,
        } => worktree::handle_merge(
            shared,
            reply,
            session,
            worktree::MergeOpts {
                dry_run,
                resolve,
                auto_resolve,
                requester,
                strategy,
            },
        ),
        Request::WorktreePr {
            session,
            title,
            body,
        } => worktree::handle_pr(shared, reply, session, title, body),
        Request::WorktreeGc { session, force } => {
            worktree::handle_gc(shared, reply, session, force)
        }
        Request::Prune { project } => crate::sweep::handle_prune(shared, reply, project),
        Request::ReviewComment {
            session,
            location,
            comment,
        } => worktree::handle_comment(shared, reply, session, location, comment),

        Request::ListModels { kind } => list_models(shared, reply, kind),
        // Web Support
        Request::WebControl { enabled, addr } => match enabled {
            None => {
                let info = shared.web_info();
                let _ = reply.send(Frame::ok_note(info));
            }
            Some(true) => {
                shared.cancel_web_retry();
                let addr_spec = addr.as_deref().unwrap_or("tailscale");
                match shared.start_web(addr_spec, false) {
                    Ok(url) => {
                        let _ = reply.send(Frame::ok_note(tr!("Web 版已啟動：{url}", url = url)));
                    }
                    Err(e) => {
                        let _ = reply.send(Frame::error(tr!("啟動 Web 版失敗：{e}", e = e)));
                    }
                }
            }
            Some(false) => {
                shared.cancel_web_retry();
                let stopped = shared.stop_web();
                let msg = if stopped {
                    tr!("已停止 Web 版")
                } else {
                    tr!("Web 版未在執行")
                };
                let _ = reply.send(Frame::ok_note(msg));
            }
        },
        Request::WebPairLink => {
            let frame = match shared.web_pair_link() {
                Ok(url) => Frame::WebPairLink { url },
                Err(e) => Frame::error(tr!("建立 Web 配對連結失敗：{e}", e = e)),
            };
            let _ = reply.send(frame);
        }
        Request::WebRevoke { target } => {
            let result = shared.set_web_device_revoked(&target, true);
            let mut entry = crate::xhost::audit_entry("web_revoke", "ok", &target, "", "");
            if let Err(e) = &result {
                entry.outcome = "rejected".into();
                entry.reason = Some(crate::xhost::clip_reason(&e.to_string()));
            }
            shared.audit(entry);
            let _ = reply.send(match result {
                Ok(()) => Frame::ok_note(tr!("已撤銷 Web 裝置「{name}」", name = target)),
                Err(e) => Frame::error(tr!("撤銷 Web 裝置失敗：{e}", e = e)),
            });
        }
        Request::KeepAwake { enabled } => {
            let lock = crate::power::WakeLock::acquire(enabled);
            let active = lock.is_active();
            *crate::lock(&shared.wake_lock) = lock;
            let msg = if !enabled {
                tr!("已停用防休眠")
            } else if active {
                tr!("已啟用防休眠")
            } else {
                tr!("防休眠無法啟用，詳情請看 daemon 記錄")
            };
            let _ = reply.send(Frame::ok_note(msg));
        }
    }
}

/// `ListModels`: built-in/CLI-discovered list + `model`/`models` from `config.toml`.
/// Querying the CLI can take several seconds, so run it on a background thread to avoid blocking this connection.
fn list_models(shared: &Arc<Shared>, reply: &ClientTx, kind: String) {
    let Some(agent) = ertangle_core::AgentKind::parse(&kind) else {
        let _ = reply.send(Frame::error(tr!("未知的 agent：{kind}", kind = kind)));
        return;
    };
    let reply = reply.clone();
    let cwd = shared.default_cwd();
    std::thread::spawn(move || {
        let (models, problem) = model_list(&agent, &cwd);
        let _ = reply.send(Frame::Models {
            kind,
            models,
            problem,
        });
    });
}

pub(crate) fn model_list(
    agent: &ertangle_core::AgentKind,
    cwd: &std::path::Path,
) -> (Vec<ertangle_protocol::ModelInfo>, Option<String>) {
    use ertangle_protocol::ModelInfo;
    let mut out = vec![ModelInfo {
        id: String::new(),
        label: tr!("預設 (依 config.toml)"),
    }];
    let mut problem = None;
    if matches!(agent, ertangle_core::AgentKind::ClaudeCode) {
        out.extend(
            ertangle_adapter::models::CLAUDE_MODELS
                .iter()
                .map(|(id, name)| ModelInfo {
                    id: id.to_string(),
                    label: ertangle_core::tr_dyn!(name),
                }),
        );
    } else {
        let query = ertangle_adapter::models::query_models_detailed(agent);
        problem = query.problem;
        if query.models.is_empty() && matches!(agent, ertangle_core::AgentKind::Antigravity) {
            out.extend(
                ertangle_adapter::models::ANTIGRAVITY_MODELS
                    .iter()
                    .map(|(id, name)| ModelInfo {
                        id: id.to_string(),
                        label: ertangle_core::tr_dyn!(name),
                    }),
            );
        } else {
            out.extend(
                query
                    .models
                    .into_iter()
                    .map(|(label, id)| ModelInfo { id, label }),
            );
        }
    }
    let cfg = crate::config::Config::load(&crate::paths::config_dir(), cwd);
    if let Some(a) = cfg.agents.get(agent.id()) {
        for m in a.model.iter().chain(a.models.iter()) {
            if !out.iter().any(|x| &x.id == m) {
                out.push(ModelInfo {
                    id: m.clone(),
                    label: m.clone(),
                });
            }
        }
    }
    (out, problem)
}
