//! Cross-host worker spawn, human confirmation, trust persistence, and branch fetch/merge (T154).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::{Deserialize, Serialize};
use tr::tr;

use crate::config::CrossHostCfg;
use crate::git::{apply_diff_options, git_output, has_uncommitted, DiffOptions, MergeConflict};
use crate::handlers::session::{ask_user_question, handle_spawn_with, SpawnOverrides};
use crate::xfer::{build_bundle, hash_file, staging_root, valid_branch};
use crate::xfer_codec::{sha256_hex, CHUNK_SIZE};
use crate::xhost::{
    audit_entry, basename, clip_reason, is_old_receiver_rejection, resolve_receive_project,
    XHostError,
};
use crate::{lock, ClientTx, Shared};
use ertangle_core::{new_id, PermissionPolicy, Role, UserQuestion};
use ertangle_protocol::{Frame, MergeStrategy, Request, SpawnRequest};

/// Synthetic session id used for daemon-level cross-host spawn confirmation questions.
pub(crate) const XHOST_SPAWN_QUESTION_SESSION: &str = "xhost-spawn";

/// Timeout for cross-host spawn relay when waiting for human confirmation on the receiver TUI.
const SPAWN_RELAY_TIMEOUT: Duration = Duration::from_secs(310);

const FETCH_OUT_DIR: &str = "fetch_out";
const FETCH_IN_DIR: &str = "fetch_in";

/// Tracks a worker spawned on a remote host so `ertangle_diff` / `ertangle_merge` can fetch its branch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RemoteWorker {
    pub(crate) session_id: String,
    pub(crate) host: String,
    pub(crate) local_root: String,
    pub(crate) remote_root: String,
    pub(crate) branch: Option<String>,
    pub(crate) label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SpawnAckPayload {
    session_id: String,
    branch: Option<String>,
    label: String,
    cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_root: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum FetchReq {
    Begin { branch: String, bases: Vec<String> },
    Chunk { xfer_id: String, seq: u32 },
    Cleanup { xfer_id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum FetchReply {
    Meta {
        xfer_id: String,
        total_size: u64,
        total_chunks: u32,
        sha256: String,
    },
    Chunk {
        seq: u32,
        sha256: String,
        data_b64: String,
    },
    Done,
    Rejected {
        reason: String,
    },
}

// ---------------------------------------------------------------------------
// Trusted host persistence ("always allow" + revocable)
// ---------------------------------------------------------------------------

fn trust_store_path(shared: &Shared) -> PathBuf {
    if let Some(p) = lock(&shared.xhost).trust_path.clone() {
        return p;
    }
    crate::paths::state_dir().join("xhost_trusted_hosts.json")
}

pub(crate) fn load_trusted_hosts(path: &Path) -> BTreeSet<String> {
    let Ok(raw) = fs::read_to_string(path) else {
        return BTreeSet::new();
    };
    serde_json::from_str::<BTreeSet<String>>(&raw).unwrap_or_default()
}

fn save_trusted_hosts(path: &Path, hosts: &BTreeSet<String>) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(hosts)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

pub(crate) fn is_host_trusted(shared: &Shared, host: &str) -> bool {
    let path = trust_store_path(shared);
    load_trusted_hosts(&path).contains(host)
}

pub(crate) fn trust_host(shared: &Shared, host: &str) -> anyhow::Result<()> {
    let path = trust_store_path(shared);
    let mut hosts = load_trusted_hosts(&path);
    hosts.insert(host.to_string());
    save_trusted_hosts(&path, &hosts)
}

pub(crate) fn revoke_trusted_host(shared: &Shared, host: &str) -> anyhow::Result<bool> {
    let path = trust_store_path(shared);
    let mut hosts = load_trusted_hosts(&path);
    let removed = hosts.remove(host);
    if removed {
        save_trusted_hosts(&path, &hosts)?;
    }
    Ok(removed)
}

/// Handles `Request::XHostTrust`: list or revoke hosts allowed to spawn without confirmation.
pub(crate) fn handle_xhost_trust(shared: &Arc<Shared>, reply: &ClientTx, revoke: Option<String>) {
    match revoke {
        None => {
            let hosts = load_trusted_hosts(&trust_store_path(shared));
            let msg = if hosts.is_empty() {
                tr!("目前沒有已信任的跨主機 spawn 來源")
            } else {
                let list = hosts.into_iter().collect::<Vec<_>>().join(", ");
                tr!("已信任的跨主機 spawn 來源：{hosts}", hosts = list)
            };
            let _ = reply.send(Frame::ok_note(msg));
        }
        Some(host) => {
            let host = host.trim().to_string();
            if host.is_empty() {
                let _ = reply.send(Frame::error(tr!("主機名稱不可為空")));
                return;
            }
            match revoke_trusted_host(shared, &host) {
                Ok(true) => {
                    let entry = audit_entry("spawn_trust", "revoked", &host, "", "");
                    shared.audit(entry);
                    let _ = reply.send(Frame::ok_note(tr!(
                        "已撤銷主機 '{host}' 的跨主機 spawn 永久信任",
                        host = host
                    )));
                }
                Ok(false) => {
                    let _ = reply.send(Frame::ok_note(tr!(
                        "主機 '{host}' 不在永久信任清單中",
                        host = host
                    )));
                }
                Err(e) => {
                    let _ = reply.send(Frame::error(tr!("撤銷信任失敗：{e}", e = e)));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Cross-host spawn: sender (A) and receiver (B)
// ---------------------------------------------------------------------------

fn resolve_spawn_local_root(shared: &Shared, spawn: &SpawnRequest, project_part: &str) -> String {
    if let Some(cwd) = spawn.cwd.as_deref().filter(|s| !s.trim().is_empty()) {
        return cwd.trim_end_matches('/').to_string();
    }
    if let Some(parent) = spawn.parent.as_deref() {
        let pid = shared.resolve_session(parent);
        if let Some(root) = lock(&shared.inner)
            .state
            .sessions
            .get(&pid)
            .map(|s| s.project_root().to_string())
        {
            return root;
        }
    }
    if Path::new(project_part).is_absolute() && Path::new(project_part).is_dir() {
        return project_part.trim_end_matches('/').to_string();
    }
    shared
        .default_cwd()
        .to_string_lossy()
        .trim_end_matches('/')
        .to_string()
}

/// Sender side of cross-host `ertangle_spawn` (`project = "project@host"`).
pub(crate) fn send_cross_spawn(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    spawn: SpawnRequest,
    target: &str,
) {
    let cfg = shared.xhost_config();
    let Some((project, host)) = target
        .rsplit_once('@')
        .map(|(p, h)| (p.trim(), h.trim()))
        .filter(|(_, h)| !h.is_empty())
    else {
        let _ = reply.send(Frame::error(tr!(
            "跨主機 spawn 目標格式應為 project@host 或 @host: '{t}'",
            t = target
        )));
        return;
    };
    let Some(remote) = cfg.remotes.get(host).filter(|r| r.enabled) else {
        let _ = reply.send(Frame::error(tr!(
            "未登記的主機: '{h}' (請先於 :remotes 登記)",
            h = host
        )));
        return;
    };
    if spawn.permission == Some(PermissionPolicy::Bypass) {
        let mut entry = audit_entry("spawn_send", "rejected", host, project, "");
        entry.reason = Some("bypass_forbidden".into());
        shared.audit(entry);
        let _ = reply.send(Frame::error(tr!("跨主機 spawn 不允許要求 bypass 權限")));
        return;
    }
    let local_root = resolve_spawn_local_root(shared, &spawn, project);
    let (remote_root, project_name) = if project.is_empty() {
        (String::new(), Some(String::new()))
    } else if let Ok(mapped) = cfg
        .cross_host
        .remote_path(project, host)
        .or_else(|_| cfg.cross_host.remote_path(&local_root, host))
    {
        (mapped.to_string(), None)
    } else {
        (String::new(), Some(basename(project).to_string()))
    };
    let origin_host = cfg.cross_host.local_host_name();
    let mut forwarded = spawn;
    forwarded.project = None;
    forwarded.parent = None;
    forwarded.cwd = if remote_root.is_empty() {
        None
    } else {
        Some(remote_root.clone())
    };
    forwarded.worktree = true;

    let conn = shared.host_conn(host, remote);
    let shared_bg = Arc::clone(shared);
    let reply_bg = reply.clone();
    let host_owned = host.to_string();
    let project_owned = project.to_string();
    let local_owned = local_root.clone();
    let remote_owned = remote_root.clone();
    std::thread::spawn(move || {
        let req_project_name = project_name.clone();
        let res =
            conn.request_ack_timeout(SPAWN_RELAY_TIMEOUT, |req_id| Request::XHostSpawnRelay {
                origin_host,
                origin_project: local_owned.clone(),
                project_root: remote_owned.clone(),
                req_id,
                spawn: Box::new(forwarded),
                project_name: req_project_name,
            });
        match res {
            Ok(Some(msg)) => {
                if let Ok(ack) = serde_json::from_str::<SpawnAckPayload>(&msg) {
                    let mut entry = audit_entry(
                        "spawn_send",
                        "ok",
                        &host_owned,
                        &local_owned,
                        &ack.session_id,
                    );
                    entry.id = Some(ack.session_id.clone());
                    shared_bg.audit(entry);

                    let branch_str = ack.branch.clone().unwrap_or_default();
                    let sid = ack.session_id.clone();
                    let resolved_remote_root = ack.project_root.unwrap_or(remote_owned);
                    lock(&shared_bg.xhost).remote_workers.insert(
                        sid.clone(),
                        RemoteWorker {
                            session_id: sid.clone(),
                            host: host_owned.clone(),
                            local_root: local_owned,
                            remote_root: resolved_remote_root,
                            branch: ack.branch,
                            label: ack.label,
                        },
                    );
                    let note = if branch_str.is_empty() {
                        tr!(
                            "已於主機 '{host}' 建立遠端 session {id}",
                            host = host_owned,
                            id = sid
                        )
                    } else {
                        tr!(
                            "已於主機 '{host}' 建立遠端 session {id} (branch: {branch})",
                            host = host_owned,
                            id = sid,
                            branch = branch_str
                        )
                    };
                    let _ = reply_bg.send(Frame::ok_note(note));
                } else {
                    let mut entry = audit_entry("spawn_send", "ok", &host_owned, &local_owned, "");
                    entry.reason = Some(clip_reason(&msg));
                    shared_bg.audit(entry);
                    let _ = reply_bg.send(Frame::ok_note(msg));
                }
            }
            Ok(None) => {
                let entry = audit_entry("spawn_send", "ok", &host_owned, &local_owned, "");
                shared_bg.audit(entry);
                let _ = reply_bg.send(Frame::ok());
            }
            Err(e) => {
                let err_msg = if project_name.is_some() && is_old_receiver_rejection(&e) {
                    let missing = if project_owned.is_empty() {
                        local_owned.clone()
                    } else {
                        project_owned
                    };
                    let base = XHostError::NoMapping {
                        project: missing,
                        host: host_owned.clone(),
                    };
                    format!(
                        "{base} ({})",
                        tr!("遠端主機版本過舊，不支援自動解析專案名稱，請升級遠端 ertangle 或於發送端設定 [cross_host.project_map]")
                    )
                } else {
                    e
                };
                let mut entry =
                    audit_entry("spawn_send", "rejected", &host_owned, &local_owned, "");
                entry.reason = Some(clip_reason(&err_msg));
                shared_bg.audit(entry);
                let _ = reply_bg.send(Frame::error(err_msg));
            }
        }
    });
}

/// Validates receiver policy (`allow_spawn`, `allow_projects`, no `bypass`) and caps permission.
pub(crate) fn validate_remote_spawn(
    cfg: &CrossHostCfg,
    project_root: &str,
    requested_perm: Option<PermissionPolicy>,
) -> Result<PermissionPolicy, (&'static str, String)> {
    if !cfg.allow_spawn {
        return Err((
            "allow_spawn_disabled",
            tr!("接收端未開放跨主機 spawn (請於接收端 config.toml 設定 [cross_host].allow_spawn = true)"),
        ));
    }
    cfg.check_receive(project_root)
        .map_err(|e| ("allowlist", e.to_string()))?;
    if requested_perm == Some(PermissionPolicy::Bypass) {
        return Err(("bypass_forbidden", tr!("跨主機 spawn 不可要求 bypass 權限")));
    }
    let max_perm = cfg.effective_max_spawn_permission();
    Ok(requested_perm.unwrap_or(max_perm).min_policy(max_perm))
}

/// Receiver side of [`Request::XHostSpawnRelay`]: checks opt-in, allowlist, permission cap,
/// prompts TUI on first spawn from `origin_host`, spawns worker, and returns session metadata.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors Request::XHostSpawnRelay fields"
)]
pub(crate) fn handle_xhost_spawn_relay(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    origin_host: String,
    origin_project: String,
    project_root: String,
    project_name: Option<String>,
    req_id: String,
    spawn: SpawnRequest,
) {
    let cfg = shared.xhost_config();
    if let Err((code, msg)) = crate::xhost::verify_relay_origin(
        &cfg.cross_host,
        reply.peer_host().as_deref(),
        &origin_host,
    ) {
        let mut entry = audit_entry("spawn_recv", "rejected", &origin_host, &project_root, "");
        entry.reason = Some(code.to_string());
        shared.audit(entry);
        let _ = reply.send(Frame::relay_ack(req_id, false, Some(msg)));
        return;
    }
    if !cfg.cross_host.allow_spawn {
        let mut entry = audit_entry("spawn_recv", "rejected", &origin_host, &project_root, "");
        entry.reason = Some("allow_spawn_disabled".into());
        shared.audit(entry);
        let _ = reply.send(Frame::relay_ack(
            req_id,
            false,
            Some(tr!(
                "接收端未開放跨主機 spawn (請於接收端 config.toml 設定 [cross_host].allow_spawn = true)"
            )),
        ));
        return;
    }
    let (project_root, resolve_reason) =
        match resolve_receive_project(&cfg.cross_host, &project_root, project_name.as_deref()) {
            Ok(res) => res,
            Err((code, msg)) => {
                let audit_proj = project_name.as_deref().unwrap_or(&project_root);
                let mut entry = audit_entry("spawn_recv", "rejected", &origin_host, audit_proj, "");
                entry.reason = Some(code.to_string());
                shared.audit(entry);
                let _ = reply.send(Frame::relay_ack(req_id, false, Some(msg)));
                return;
            }
        };
    let capped_perm = match validate_remote_spawn(&cfg.cross_host, &project_root, spawn.permission)
    {
        Ok(p) => p,
        Err((code, msg)) => {
            let mut entry = audit_entry("spawn_recv", "rejected", &origin_host, &project_root, "");
            entry.reason = Some(code.to_string());
            shared.audit(entry);
            let _ = reply.send(Frame::relay_ack(req_id, false, Some(msg)));
            return;
        }
    };

    let shared_bg = Arc::clone(shared);
    let reply_bg = reply.clone();
    // Run on a background thread so human confirmation does not block the relay read/heartbeat loop.
    std::thread::spawn(move || {
        if !is_host_trusted(&shared_bg, &origin_host) {
            let opt_once = tr!("允許本次");
            let opt_always = tr!("總是允許該主機");
            let opt_reject = tr!("拒絕");
            let preview: String = spawn
                .prompt
                .as_deref()
                .unwrap_or("")
                .chars()
                .take(120)
                .collect();
            let q = UserQuestion {
                id: new_id("qst"),
                session: XHOST_SPAWN_QUESTION_SESSION.to_string(),
                header: Some(tr!("跨主機 Spawn ({host})", host = origin_host)),
                question: tr!(
                    "遠端主機「{host}」(來源：{origin_proj}) 要求在「{proj}」啟動 worker。\nprompt：{prompt}",
                    host = origin_host,
                    origin_proj = origin_project,
                    proj = project_root,
                    prompt = preview
                ),
                options: vec![
                    ertangle_core::QuestionOption::new(
                        opt_once.clone(),
                        Some(&tr!("僅允許此次跨主機 spawn")),
                    ),
                    ertangle_core::QuestionOption::new(
                        opt_always.clone(),
                        Some(&tr!("記住並永久允許此主機 (可用 ertangle xhost-trust revoke 撤銷)")),
                    ),
                    ertangle_core::QuestionOption::new(
                        opt_reject.clone(),
                        Some(&tr!("拒絕此次 spawn 請求")),
                    ),
                ],
                multi_select: false,
                custom: false,
                group: None,
            };
            let answers = ask_user_question(&shared_bg, XHOST_SPAWN_QUESTION_SESSION, q);
            let chosen = answers.first().map(String::as_str);
            if chosen == Some(opt_always.as_str()) {
                if let Err(e) = trust_host(&shared_bg, &origin_host) {
                    tracing::warn!("儲存跨主機信任主機失敗: {e}");
                }
            } else if chosen != Some(opt_once.as_str()) {
                let mut entry =
                    audit_entry("spawn_recv", "rejected", &origin_host, &project_root, "");
                entry.reason = Some("human_rejected".into());
                shared_bg.audit(entry);
                let _ = reply_bg.send(Frame::relay_ack(
                    req_id,
                    false,
                    Some(tr!("接收端使用者已拒絕跨主機 spawn")),
                ));
                return;
            }
        }

        let mut local_spawn = spawn;
        local_spawn.cwd = Some(project_root.clone());
        local_spawn.project = None;
        local_spawn.parent = None;
        local_spawn.role = Some(local_spawn.role.unwrap_or(Role::Worker));
        local_spawn.permission = Some(capped_perm);
        local_spawn.worktree = true;

        let (tx, rx) = crate::client_channel(None);
        handle_spawn_with(&shared_bg, &tx, local_spawn, SpawnOverrides::default());
        match rx.rx.recv() {
            Ok(Frame::Ok { note }) => {
                let sid = note
                    .as_deref()
                    .and_then(|n| {
                        n.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                            .find(|w| w.starts_with("ses_"))
                    })
                    .unwrap_or("")
                    .to_string();
                let (branch, label, cwd) = lock(&shared_bg.inner)
                    .state
                    .sessions
                    .get(&sid)
                    .map(|s| (s.branch.clone(), s.label.clone(), s.cwd.clone()))
                    .unwrap_or_else(|| (None, sid.clone(), project_root.clone()));

                let mut entry = audit_entry("spawn_recv", "ok", &origin_host, &project_root, &sid);
                entry.id = Some(sid.clone());
                entry.reason = resolve_reason.map(str::to_string);
                shared_bg.audit(entry);

                let payload = serde_json::to_string(&SpawnAckPayload {
                    session_id: sid,
                    branch,
                    label,
                    cwd,
                    project_root: Some(project_root),
                })
                .unwrap_or_else(|_| note.unwrap_or_default());
                let _ = reply_bg.send(Frame::relay_ack(req_id, true, Some(payload)));
            }
            Ok(Frame::Error { message }) => {
                let mut entry =
                    audit_entry("spawn_recv", "rejected", &origin_host, &project_root, "");
                entry.reason = Some(clip_reason(&message));
                shared_bg.audit(entry);
                let _ = reply_bg.send(Frame::relay_ack(req_id, false, Some(message)));
            }
            _ => {
                let mut entry =
                    audit_entry("spawn_recv", "rejected", &origin_host, &project_root, "");
                entry.reason = Some("spawn_no_reply".into());
                shared_bg.audit(entry);
                let _ = reply_bg.send(Frame::relay_ack(
                    req_id,
                    false,
                    Some(tr!("建立遠端 session 時未收到回覆")),
                ));
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Cross-host branch fetch (T153 bundle pull) + diff + merge
// ---------------------------------------------------------------------------

fn local_bases(repo: &Path) -> Vec<String> {
    let Ok(out) = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-list", "--max-count=64", "--branches", "--tags"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

fn send_fetch_reply(reply: &ClientTx, req_id: String, ok: bool, msg: &FetchReply) {
    let json = serde_json::to_string(msg).unwrap_or_default();
    let _ = reply.send(Frame::relay_ack(req_id, ok, Some(json)));
}

/// Receiver (worker host B) side of [`Request::XHostFetchRelay`]: builds a `git bundle` of
/// committed changes on `branch` relative to `bases` and serves chunks.
pub(crate) fn handle_xhost_fetch_relay(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    origin_host: &str,
    project_root: &str,
    req_id: String,
    payload: &str,
) {
    let cfg = shared.xhost_config();
    if let Err((code, msg)) = crate::xhost::verify_relay_origin(
        &cfg.cross_host,
        reply.peer_host().as_deref(),
        origin_host,
    ) {
        let mut entry = audit_entry("xhost_fetch", "rejected", origin_host, project_root, "");
        entry.reason = Some(code.to_string());
        shared.audit(entry);
        send_fetch_reply(reply, req_id, false, &FetchReply::Rejected { reason: msg });
        return;
    }
    if !cfg.cross_host.allow_spawn {
        send_fetch_reply(
            reply,
            req_id,
            false,
            &FetchReply::Rejected {
                reason: tr!("接收端未開放跨主機 spawn/fetch"),
            },
        );
        return;
    }
    if let Err(e) = cfg.cross_host.check_receive(project_root) {
        send_fetch_reply(
            reply,
            req_id,
            false,
            &FetchReply::Rejected {
                reason: e.to_string(),
            },
        );
        return;
    }
    let req: FetchReq = match serde_json::from_str(payload) {
        Ok(r) => r,
        Err(e) => {
            send_fetch_reply(
                reply,
                req_id,
                false,
                &FetchReply::Rejected {
                    reason: e.to_string(),
                },
            );
            return;
        }
    };
    let out_dir = staging_root(&cfg.cross_host).join(FETCH_OUT_DIR);
    match req {
        FetchReq::Begin { branch, bases } => {
            if !valid_branch(&branch) {
                send_fetch_reply(
                    reply,
                    req_id,
                    false,
                    &FetchReply::Rejected {
                        reason: tr!("無效的分支名稱: '{b}'", b = branch),
                    },
                );
                return;
            }
            if let Err(e) = fs::create_dir_all(&out_dir) {
                send_fetch_reply(
                    reply,
                    req_id,
                    false,
                    &FetchReply::Rejected {
                        reason: e.to_string(),
                    },
                );
                return;
            }
            let xfer_id = new_id("xfer");
            let bundle = out_dir.join(format!("{xfer_id}.bundle"));
            if let Err(e) = build_bundle(Path::new(project_root), &branch, &bases, &bundle) {
                let mut entry = audit_entry(
                    "xhost_fetch",
                    "rejected",
                    origin_host,
                    project_root,
                    &branch,
                );
                entry.reason = Some(clip_reason(&e));
                shared.audit(entry);
                send_fetch_reply(reply, req_id, false, &FetchReply::Rejected { reason: e });
                return;
            }
            let size = match fs::metadata(&bundle) {
                Ok(m) if m.len() <= cfg.cross_host.max_transfer_bytes() => m.len(),
                Ok(m) => {
                    let _ = fs::remove_file(&bundle);
                    let msg = tr!(
                        "bundle {size} 位元組超過單一傳輸上限 {max}",
                        size = m.len(),
                        max = cfg.cross_host.max_transfer_bytes()
                    );
                    send_fetch_reply(reply, req_id, false, &FetchReply::Rejected { reason: msg });
                    return;
                }
                Err(e) => {
                    send_fetch_reply(
                        reply,
                        req_id,
                        false,
                        &FetchReply::Rejected {
                            reason: e.to_string(),
                        },
                    );
                    return;
                }
            };
            let sha256 = match hash_file(&bundle) {
                Ok(h) => h,
                Err(e) => {
                    let _ = fs::remove_file(&bundle);
                    send_fetch_reply(reply, req_id, false, &FetchReply::Rejected { reason: e });
                    return;
                }
            };
            let total_chunks = u32::try_from(size.div_ceil(CHUNK_SIZE as u64)).unwrap_or(u32::MAX);
            let mut entry = audit_entry("xhost_fetch", "ok", origin_host, project_root, &branch);
            entry.size = Some(size);
            entry.sha256 = Some(sha256.clone());
            entry.id = Some(xfer_id.clone());
            shared.audit(entry);
            send_fetch_reply(
                reply,
                req_id,
                true,
                &FetchReply::Meta {
                    xfer_id,
                    total_size: size,
                    total_chunks,
                    sha256,
                },
            );
        }
        FetchReq::Chunk { xfer_id, seq } => {
            if !xfer_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                send_fetch_reply(
                    reply,
                    req_id,
                    false,
                    &FetchReply::Rejected {
                        reason: tr!("無效的傳輸 ID"),
                    },
                );
                return;
            }
            let bundle = out_dir.join(format!("{xfer_id}.bundle"));
            match read_bundle_chunk(&bundle, seq) {
                Ok(data) => {
                    let sha256 = sha256_hex(&data);
                    let data_b64 = B64.encode(&data);
                    send_fetch_reply(
                        reply,
                        req_id,
                        true,
                        &FetchReply::Chunk {
                            seq,
                            sha256,
                            data_b64,
                        },
                    );
                }
                Err(e) => {
                    send_fetch_reply(reply, req_id, false, &FetchReply::Rejected { reason: e });
                }
            }
        }
        FetchReq::Cleanup { xfer_id } => {
            if xfer_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                let _ = fs::remove_file(out_dir.join(format!("{xfer_id}.bundle")));
            }
            send_fetch_reply(reply, req_id, true, &FetchReply::Done);
        }
    }
}

fn read_bundle_chunk(path: &Path, seq: u32) -> Result<Vec<u8>, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(path).map_err(|e| e.to_string())?;
    let off = u64::from(seq)
        .checked_mul(CHUNK_SIZE as u64)
        .ok_or_else(|| "chunk offset overflow".to_string())?;
    f.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; CHUNK_SIZE];
    let n = f.read(&mut buf).map_err(|e| e.to_string())?;
    buf.truncate(n);
    Ok(buf)
}

fn fetch_rpc(
    shared: &Arc<Shared>,
    host: &str,
    remote_root: &str,
    req: &FetchReq,
) -> Result<FetchReply, String> {
    let cfg = shared.xhost_config();
    let remote = cfg
        .remotes
        .get(host)
        .filter(|r| r.enabled)
        .ok_or_else(|| tr!("未登記的主機: '{h}'", h = host))?;
    let origin_host = cfg.cross_host.local_host_name();
    let payload = serde_json::to_string(req).map_err(|e| e.to_string())?;
    let conn = shared.host_conn(host, remote);
    let raw = conn
        .request_ack(|req_id| Request::XHostFetchRelay {
            origin_host,
            project_root: remote_root.to_string(),
            req_id,
            payload,
        })?
        .ok_or_else(|| tr!("對端未回傳 fetch 資料"))?;
    let reply: FetchReply = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    if let FetchReply::Rejected { reason } = reply {
        return Err(reason);
    }
    Ok(reply)
}

/// Fetches a remote worker's committed branch from `worker.host` via T153 bundle chunks
/// and imports it into `worker.local_root` at `refs/ertangle/xfer/<host>/<branch>`.
pub(crate) fn fetch_remote_branch(
    shared: &Arc<Shared>,
    worker: &RemoteWorker,
) -> Result<String, String> {
    let branch = worker.branch.as_deref().ok_or_else(|| {
        tr!(
            "遠端 session {id} 沒有 worktree 分支",
            id = worker.session_id
        )
    })?;
    let local_repo = Path::new(&worker.local_root);
    let bases = local_bases(local_repo);
    let meta = fetch_rpc(
        shared,
        &worker.host,
        &worker.remote_root,
        &FetchReq::Begin {
            branch: branch.to_string(),
            bases,
        },
    )?;
    let FetchReply::Meta {
        xfer_id,
        total_size,
        total_chunks,
        sha256,
    } = meta
    else {
        return Err(tr!("對端回覆格式不符"));
    };

    let cfg = shared.xhost_config();
    let in_dir = staging_root(&cfg.cross_host)
        .join(FETCH_IN_DIR)
        .join(&xfer_id);
    fs::create_dir_all(&in_dir).map_err(|e| e.to_string())?;
    let bundle_path = in_dir.join("bundle");

    let res = (|| -> Result<String, String> {
        let mut out = fs::File::create(&bundle_path).map_err(|e| e.to_string())?;
        let mut size_acc = 0u64;
        for seq in 0..total_chunks {
            let chunk_reply = fetch_rpc(
                shared,
                &worker.host,
                &worker.remote_root,
                &FetchReq::Chunk {
                    xfer_id: xfer_id.clone(),
                    seq,
                },
            )?;
            let FetchReply::Chunk {
                sha256: c_sha,
                data_b64,
                ..
            } = chunk_reply
            else {
                return Err(tr!("對端區塊回覆格式不符"));
            };
            let bytes = B64.decode(&data_b64).map_err(|e| e.to_string())?;
            if sha256_hex(&bytes) != c_sha {
                return Err(tr!("區塊 #{seq} SHA-256 驗證失敗", seq = seq));
            }
            use std::io::Write;
            out.write_all(&bytes).map_err(|e| e.to_string())?;
            size_acc = size_acc.saturating_add(bytes.len() as u64);
        }
        drop(out);
        if size_acc != total_size || hash_file(&bundle_path)? != sha256 {
            return Err(tr!("整體 bundle 雜湊或大小不符"));
        }
        let bundle_str = bundle_path.to_string_lossy().to_string();
        let verify = Command::new("git")
            .arg("-C")
            .arg(local_repo)
            .args(["bundle", "verify", &bundle_str])
            .output()
            .map_err(|e| e.to_string())?;
        if !verify.status.success() {
            return Err(String::from_utf8_lossy(&verify.stderr).trim().to_string());
        }
        let refname = format!("refs/ertangle/xfer/{}/{}", worker.host, branch);
        let fetch = Command::new("git")
            .arg("-C")
            .arg(local_repo)
            .args([
                "fetch",
                "--quiet",
                &bundle_str,
                &format!("+refs/heads/{branch}:{refname}"),
            ])
            .output()
            .map_err(|e| e.to_string())?;
        if !fetch.status.success() {
            return Err(String::from_utf8_lossy(&fetch.stderr).trim().to_string());
        }
        Ok(refname)
    })();

    let _ = fs::remove_dir_all(&in_dir);
    let _ = fetch_rpc(
        shared,
        &worker.host,
        &worker.remote_root,
        &FetchReq::Cleanup { xfer_id },
    );
    res
}

/// Resolves a session reference (`ses_...` or `ses_...@host`) to a tracked remote worker if present.
pub(crate) fn lookup_remote_worker(shared: &Shared, session: &str) -> Option<RemoteWorker> {
    let sid = session.split_once('@').map_or(session, |(s, _)| s);
    let rt = lock(&shared.xhost);
    if let Some(w) = rt.remote_workers.get(sid) {
        return Some(w.clone());
    }
    rt.remote_workers.values().find(|w| w.label == sid).cloned()
}

/// Handles `ertangle_diff` for a cross-host spawned worker by fetching its bundle and diffing `HEAD...<refname>`.
pub(crate) fn handle_remote_diff(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    worker: &RemoteWorker,
    opts: DiffOptions,
) {
    let refname = match fetch_remote_branch(shared, worker) {
        Ok(r) => r,
        Err(e) => {
            let _ = reply.send(Frame::error(tr!("取回遠端分支失敗：{e}", e = e)));
            return;
        }
    };
    let repo = Path::new(&worker.local_root);
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .args(["diff", &format!("HEAD...{refname}")]);
    let clean_paths: Vec<&str> = opts
        .paths
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if !clean_paths.is_empty() {
        cmd.arg("--");
        cmd.args(&clean_paths);
    }
    let raw = match cmd.output() {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).to_string(),
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
            let _ = reply.send(Frame::error(tr!("取得遠端 diff 失敗：{e}", e = err)));
            return;
        }
        Err(e) => {
            let _ = reply.send(Frame::error(tr!("取得遠端 diff 失敗：{e}", e = e)));
            return;
        }
    };
    let diff = apply_diff_options(&raw, &opts);
    let _ = reply.send(Frame::Diff {
        session: worker.session_id.clone(),
        branch: worker.branch.clone(),
        cwd: worker.local_root.clone(),
        diff,
    });
}

/// Handles `ertangle_merge` for a cross-host spawned worker: fetches its committed bundle and
/// merges the fetched ref into `worker.local_root`, recording a T155 `xhost_merge` audit entry.
pub(crate) fn handle_remote_merge(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    worker: &RemoteWorker,
    dry_run: bool,
    strategy: Option<MergeStrategy>,
) {
    let branch_name = worker.branch.clone().unwrap_or_default();
    let refname = match fetch_remote_branch(shared, worker) {
        Ok(r) => r,
        Err(e) => {
            let mut entry = audit_entry(
                "xhost_merge",
                "rejected",
                &worker.host,
                &worker.local_root,
                &branch_name,
            );
            entry.reason = Some(clip_reason(&e));
            entry.id = Some(worker.session_id.clone());
            shared.audit(entry);
            let _ = reply.send(Frame::error(tr!("取回遠端分支失敗：{e}", e = e)));
            return;
        }
    };

    let repo = Path::new(&worker.local_root);
    let strategy = crate::config::Config::load(&crate::paths::config_dir(), repo)
        .git
        .merge_strategy(strategy);
    match merge_fetched_ref(repo, &refname, &worker.label, strategy, dry_run) {
        Ok(msg) => {
            if !dry_run {
                let mut entry = audit_entry(
                    "xhost_merge",
                    "ok",
                    &worker.host,
                    &worker.local_root,
                    &branch_name,
                );
                entry.id = Some(worker.session_id.clone());
                shared.audit(entry);
            }
            let _ = reply.send(Frame::ok_note(msg));
        }
        Err(e) => {
            let mut entry = audit_entry(
                "xhost_merge",
                "rejected",
                &worker.host,
                &worker.local_root,
                &branch_name,
            );
            entry.reason = Some(clip_reason(&e.to_string()));
            entry.id = Some(worker.session_id.clone());
            shared.audit(entry);
            let _ = reply.send(Frame::error(tr!("合併遠端分支失敗：{e}", e = e)));
        }
    }
}

fn merge_fetched_ref(
    main_repo: &Path,
    refname: &str,
    label: &str,
    strategy: MergeStrategy,
    dry_run: bool,
) -> anyhow::Result<String> {
    if has_uncommitted(main_repo)? {
        anyhow::bail!(
            "{}",
            tr!("主工作區有未 commit 的變更，請先 commit 或 stash 後再合併")
        );
    }
    let count_out = git_output(
        main_repo,
        &["rev-list", "--count", &format!("HEAD..{refname}")],
    )?;
    let ahead: usize = String::from_utf8_lossy(&count_out.stdout)
        .trim()
        .parse()
        .unwrap_or(0);
    if ahead == 0 {
        return Ok(tr!("遠端分支沒有新 commit，無需合併"));
    }
    if dry_run {
        return Ok(tr!(
            "dry-run：可合併遠端 {label} 的 {ahead} 筆 commit (策略：{s})",
            label = label,
            ahead = ahead,
            s = strategy.to_string()
        ));
    }
    let msg = format!("Merge remote worker {label} ({refname})");
    let out = match strategy {
        MergeStrategy::Merge => git_output(main_repo, &["merge", "--no-ff", "-m", &msg, refname])?,
        MergeStrategy::Squash => {
            let sq = git_output(main_repo, &["merge", "--squash", refname])?;
            if sq.status.success() {
                git_output(main_repo, &["commit", "-m", &msg])?
            } else {
                sq
            }
        }
        MergeStrategy::Rebase => {
            // Apply the remote branch commits onto HEAD via cherry-pick range.
            git_output(main_repo, &["cherry-pick", &format!("HEAD..{refname}")])?
        }
    };
    if !out.status.success() {
        let _ = git_output(main_repo, &["merge", "--abort"]);
        let _ = git_output(main_repo, &["cherry-pick", "--abort"]);
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(anyhow::Error::new(MergeConflict {
            branch: refname.to_string(),
            target: "HEAD".to_string(),
            files: vec![err],
        }));
    }
    Ok(tr!(
        "已合併遠端 {label} 的 {ahead} 筆 commit (策略：{s})",
        label = label,
        ahead = ahead,
        s = strategy.to_string()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ertangle_core::PermissionPolicy;

    #[test]
    fn validate_remote_spawn_rejects_disabled_allowlist_and_bypass_and_caps_permission() {
        let mut cfg = CrossHostCfg::default();
        assert_eq!(
            validate_remote_spawn(&cfg, "/srv/api", None).unwrap_err().0,
            "allow_spawn_disabled"
        );

        cfg.allow_spawn = true;
        assert_eq!(
            validate_remote_spawn(&cfg, "/srv/api", None).unwrap_err().0,
            "allowlist"
        );

        cfg.allow_projects = vec!["/srv/api".into()];
        assert_eq!(
            validate_remote_spawn(&cfg, "/srv/api", Some(PermissionPolicy::Bypass))
                .unwrap_err()
                .0,
            "bypass_forbidden"
        );

        assert_eq!(
            validate_remote_spawn(&cfg, "/srv/api", Some(PermissionPolicy::Auto)),
            Ok(PermissionPolicy::Auto)
        );
        cfg.max_spawn_permission = Some(PermissionPolicy::Ask);
        assert_eq!(
            validate_remote_spawn(&cfg, "/srv/api", Some(PermissionPolicy::Auto)),
            Ok(PermissionPolicy::Ask)
        );
        assert_eq!(
            validate_remote_spawn(&cfg, "/srv/api", None),
            Ok(PermissionPolicy::Ask)
        );
    }

    #[test]
    fn trust_store_roundtrip_and_revoke() {
        let dir = std::env::temp_dir().join(format!("ertangle-trust-test-{}", new_id("tmp")));
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("trusted.json");
        assert!(load_trusted_hosts(&path).is_empty());

        let mut set = BTreeSet::new();
        set.insert("alpha".to_string());
        set.insert("beta".to_string());
        save_trusted_hosts(&path, &set).expect("save");
        let loaded = load_trusted_hosts(&path);
        assert!(loaded.contains("alpha"));
        assert!(loaded.contains("beta"));

        set.remove("alpha");
        save_trusted_hosts(&path, &set).expect("save after revoke");
        let loaded2 = load_trusted_hosts(&path);
        assert!(!loaded2.contains("alpha"));
        assert!(loaded2.contains("beta"));
        let _ = fs::remove_dir_all(&dir);
    }
}
