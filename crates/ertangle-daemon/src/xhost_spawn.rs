//! Cross-host worker spawn, human confirmation, trust persistence, and branch fetch/merge (T154).

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::{Deserialize, Serialize};
use tr::tr;

use crate::config::{Config, CrossHostCfg};
use crate::git::{
    apply_diff_options, git_output, git_toplevel, has_uncommitted, DiffOptions, MergeConflict,
};
use crate::handlers::session::{
    ask_user_question, handle_spawn_with, stop_session, SpawnOverrides,
};
use crate::util::random_bytes;
use crate::xfer::{build_bundle, hash_file, staging_root, valid_branch};
use crate::xfer_codec::{sha256_hex, CHUNK_SIZE};
use crate::xhost::{
    audit_entry, basename, clip_reason, is_old_receiver_rejection, norm, XHostError,
};
use crate::xhost_clone::{clone_target, git_clone, origin_url, strip_credentials, valid_clone_url};
use crate::{lock, ClientTx, Shared};
use ertangle_core::{
    new_id, now_millis, Event, PermissionPolicy, QuestionOption, RemoteParent, Role, UserQuestion,
};
use ertangle_protocol::{
    Frame, MergeStrategy, PairBeginReply, PairOp, PairSubmitReply, Request, SpawnRequest,
    XHostConfigOp, XHostPeerStatus, XHostStatus,
};

/// Synthetic session id used for daemon-level cross-host spawn confirmation questions.
pub(crate) const XHOST_SPAWN_QUESTION_SESSION: &str = "xhost-spawn";
/// Synthetic session id used for cross-host pairing code notices and code-entry prompts (T161).
pub(crate) const XHOST_PAIR_QUESTION_SESSION: &str = "xhost-pair";

/// Timeout for cross-host spawn relay when waiting for human confirmation on the receiver TUI.
// Covers the receiver's human answering and, possibly, a clone.
const SPAWN_RELAY_TIMEOUT: Duration = Duration::from_secs(900);

/// Pairing code lifetime and how long the receiver keeps it valid (T161).
pub(crate) const PAIR_TTL_MS: u64 = 60_000;
pub(crate) const PAIR_TTL_SECS: u64 = 60;
/// Wrong-code submissions accepted before a pairing request is considered exhausted (T161).
/// Any wrong code already invalidates it; the counter bounds hostile retries and is audited.
const PAIR_MAX_ATTEMPTS: u32 = 3;

const KILL_RELAY_TIMEOUT: Duration = Duration::from_secs(30);

const FETCH_OUT_DIR: &str = "fetch_out";
const FETCH_IN_DIR: &str = "fetch_in";

/// Tracks a worker spawned on a remote host so `ertangle_diff` / `ertangle_merge` can fetch its branch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RemoteWorker {
    /// A scratch session: there is no branch to fetch.
    #[serde(default)]
    pub(crate) scratch: bool,
    pub(crate) session_id: String,
    pub(crate) host: String,
    pub(crate) local_root: String,
    pub(crate) remote_root: String,
    pub(crate) branch: Option<String>,
    pub(crate) label: String,
    /// Local session that asked for this worker (`None` when a human did); it may kill it.
    #[serde(default)]
    pub(crate) parent: Option<String>,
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
// Cross-host pairing (T161)
// ---------------------------------------------------------------------------

/// Receiver-side pairing request: the code the human reads on B, its expiry, and the id of the
/// session-less question that displays it (dismissed on success, failure, or expiry).
#[derive(Debug, Clone)]
pub(crate) struct PairState {
    pub(crate) code: String,
    pub(crate) origin_host: String,
    pub(crate) attempts: u32,
    pub(crate) expires_at: u64,
    pub(crate) question_id: String,
}

/// Milliseconds since the epoch, honouring the test clock override.
pub(crate) fn pair_now(shared: &Shared) -> u64 {
    lock(&shared.xhost).clock_ms.unwrap_or_else(now_millis)
}

/// 64 random bits from the OS, falling back to UUID v4 (also CSPRNG-backed).
fn random_u64() -> u64 {
    random_bytes::<8>()
        .map(u64::from_le_bytes)
        .unwrap_or_else(|_| uuid::Uuid::new_v4().as_u128() as u64)
}

/// A fresh 6-digit pairing code (`000000`..=`999999`).
pub(crate) fn generate_pair_code() -> String {
    format!("{:06}", random_u64() % 1_000_000)
}

/// Constant-time string comparison (both operands have the same length here).
fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Removes expired pairing requests and dismisses their code questions, auditing each expiry.
fn prune_expired_pairs(shared: &Arc<Shared>) -> usize {
    let now = pair_now(shared);
    let expired: Vec<(String, PairState)> = {
        let mut rt = lock(&shared.xhost);
        let ids: Vec<String> = rt
            .pairs
            .iter()
            .filter(|(_, p)| now >= p.expires_at)
            .map(|(id, _)| id.clone())
            .collect();
        ids.into_iter()
            .filter_map(|id| rt.pairs.remove_entry(&id))
            .collect()
    };
    for (pair_id, state) in &expired {
        let mut entry = audit_entry("pair_expired", "rejected", &state.origin_host, "", "");
        entry.reason = Some("expired".into());
        entry.id = Some(pair_id.clone());
        shared.audit(entry);
        resolve_pair_question(shared, &state.question_id, Vec::new());
    }
    expired.len()
}

/// Resolves (dismisses) a pairing code question, waking its waiter if a client answers it.
pub(crate) fn resolve_pair_question(shared: &Arc<Shared>, question_id: &str, answers: Vec<String>) {
    lock(&shared.inner).question_waiters.remove(question_id);
    shared.emit(Event::QuestionResolved {
        session: XHOST_PAIR_QUESTION_SESSION.to_string(),
        id: question_id.to_string(),
        answers,
    });
}

/// Builds B's display-only pairing code notice (T161). The Web UI renders this session-less
/// `xhost-pair` question as a large monospace code, so keep the 6-digit code in the question text.
/// `grant` is the access the pairing will give (T164); `None` when no key is issued.
pub(crate) fn pair_notice_question(
    origin_host: &str,
    code: &str,
    grant: Option<bool>,
) -> UserQuestion {
    let mut question = tr!(
        "主機「{host}」要求與本機配對。\n請在該主機輸入配對碼：{code}\n配對碼 {ttl} 秒內有效；輸入錯誤或逾時後請重新發起配對。",
        host = origin_host,
        code = code,
        ttl = PAIR_TTL_SECS
    );
    if let Some(full_control) = grant {
        question.push('\n');
        question.push_str(&if full_control {
            tr!("配對後此主機將取得完整控制權")
        } else {
            tr!("配對後此主機僅限跨主機轉送")
        });
    }
    UserQuestion {
        id: new_id("qst"),
        session: XHOST_PAIR_QUESTION_SESSION.to_string(),
        header: Some(tr!("跨主機配對 ({host})", host = origin_host)),
        question,
        options: vec![QuestionOption::new(
            tr!("關閉"),
            Some(&tr!("關閉此配對提示")),
        )],
        multi_select: false,
        custom: false,
        group: None,
    }
}

/// Emits B's session-less pairing code notice. It is display-only: the daemon never blocks on it,
/// but a client may answer the single "關閉" option to dismiss it.
pub(crate) fn emit_pair_question(
    shared: &Arc<Shared>,
    origin_host: &str,
    code: &str,
    grant: Option<bool>,
) -> String {
    let question = pair_notice_question(origin_host, code, grant);
    let question_id = question.id.clone();
    // Register a throwaway waiter so answering "關閉" resolves cleanly instead of failing with
    // "session not found"; the daemon never waits on it.
    let (tx, _rx) = std::sync::mpsc::channel();
    lock(&shared.inner)
        .question_waiters
        .insert(question_id.clone(), tx);
    shared.emit(Event::QuestionRequested { question });
    question_id
}

/// Watches one pairing request so its code question is dismissed even when nobody submits a code.
fn watch_pair_expiry(shared: &Arc<Shared>) {
    let sh = Arc::clone(shared);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(PAIR_TTL_MS));
        prune_expired_pairs(&sh);
    });
}

/// Receiver (B) step 1: mint a code, show it, and return the pairing id the sender submits it with.
fn begin_pairing(shared: &Arc<Shared>, origin_host: &str) -> PairBeginReply {
    prune_expired_pairs(shared);
    let pair_id = new_id("pair");
    let code = generate_pair_code();
    let question_id = emit_pair_question(shared, origin_host, &code, None);
    let state = PairState {
        code,
        origin_host: origin_host.to_string(),
        attempts: 0,
        expires_at: pair_now(shared).saturating_add(PAIR_TTL_MS),
        question_id,
    };
    lock(&shared.xhost).pairs.insert(pair_id.clone(), state);

    let mut entry = audit_entry("pair_request", "ok", origin_host, "", "");
    entry.id = Some(pair_id.clone());
    shared.audit(entry);
    watch_pair_expiry(shared);
    PairBeginReply {
        pair_id,
        expires_in_secs: PAIR_TTL_SECS,
    }
}

/// Receiver (B) step 2: verify the submitted code. Any failure (wrong code, stale request, wrong
/// origin) invalidates it, so a fresh `Begin` is required; success records the host as paired.
fn submit_pairing(
    shared: &Arc<Shared>,
    origin_host: &str,
    pair_id: &str,
    code: &str,
) -> PairSubmitReply {
    let now = pair_now(shared);
    let Some(state) = lock(&shared.xhost).pairs.get(pair_id).cloned() else {
        let mut entry = audit_entry("pair_failed", "rejected", origin_host, "", "");
        entry.reason = Some("unknown_pair".into());
        entry.id = Some(pair_id.to_string());
        shared.audit(entry);
        return PairSubmitReply {
            ok: false,
            reason: Some("unknown_pair".into()),
            message: Some(tr!("配對請求不存在或已失效，請重新發起配對")),
        };
    };
    if now >= state.expires_at {
        lock(&shared.xhost).pairs.remove(pair_id);
        resolve_pair_question(shared, &state.question_id, Vec::new());
        let mut entry = audit_entry("pair_expired", "rejected", origin_host, "", "");
        entry.reason = Some("expired".into());
        entry.id = Some(pair_id.to_string());
        shared.audit(entry);
        return PairSubmitReply {
            ok: false,
            reason: Some("expired".into()),
            message: Some(tr!("配對碼已逾時，請重新發起配對")),
        };
    }
    let invalidate = |reason: &str, message: String| -> PairSubmitReply {
        lock(&shared.xhost).pairs.remove(pair_id);
        resolve_pair_question(shared, &state.question_id, Vec::new());
        let mut entry = audit_entry("pair_failed", "rejected", origin_host, "", "");
        entry.reason = Some(reason.to_string());
        entry.id = Some(pair_id.to_string());
        shared.audit(entry);
        PairSubmitReply {
            ok: false,
            reason: Some(reason.to_string()),
            message: Some(message),
        }
    };

    if state.attempts >= PAIR_MAX_ATTEMPTS {
        return invalidate(
            "too_many_attempts",
            tr!("配對嘗試次數過多，配對碼已失效，請重新發起配對"),
        );
    }
    if state.origin_host != origin_host {
        return invalidate(
            "origin_mismatch",
            tr!(
                "配對來源主機不符：配對碼屬於「{owner}」，但請求來自「{host}」",
                owner = state.origin_host,
                host = origin_host
            ),
        );
    }
    if !ct_eq(code.trim(), &state.code) {
        let attempts = state.attempts.saturating_add(1);
        return invalidate(
            "invalid_code",
            tr!(
                "配對碼錯誤 (第 {attempts}/{max} 次嘗試)，配對碼已失效，請於接收端重新發起配對",
                attempts = attempts,
                max = PAIR_MAX_ATTEMPTS
            ),
        );
    }

    lock(&shared.xhost).pairs.remove(pair_id);
    resolve_pair_question(shared, &state.question_id, vec![tr!("已配對")]);
    match shared.trust_peer(origin_host) {
        Ok(()) => {
            let mut entry = audit_entry("pair_ok", "ok", origin_host, "", "");
            entry.id = Some(pair_id.to_string());
            shared.audit(entry);
            PairSubmitReply {
                ok: true,
                reason: None,
                message: Some(tr!("已與主機「{host}」完成配對", host = origin_host)),
            }
        }
        Err(e) => {
            let mut entry = audit_entry("pair_failed", "rejected", origin_host, "", "");
            entry.reason = Some("persist_failed".into());
            entry.id = Some(pair_id.to_string());
            shared.audit(entry);
            PairSubmitReply {
                ok: false,
                reason: Some("persist_failed".into()),
                message: Some(tr!("儲存已配對主機失敗：{e}", e = e)),
            }
        }
    }
}

/// Receiver (B) side of [`Request::XHostPairRelay`].
pub(crate) fn handle_xhost_pair_relay(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    origin_host: String,
    req_id: String,
    op: PairOp,
) {
    let origin_host = match shared.relay_origin(reply, &origin_host) {
        Ok(host) => host,
        Err((code, msg)) => {
            let mut entry = audit_entry("pair_failed", "rejected", &origin_host, "", "");
            entry.reason = Some(code.to_string());
            shared.audit(entry);
            let payload = serde_json::to_string(&PairSubmitReply {
                ok: false,
                reason: Some(code.to_string()),
                message: Some(msg),
            })
            .unwrap_or_default();
            let _ = reply.send(Frame::relay_ack(req_id, false, Some(payload)));
            return;
        }
    };
    let payload = match op {
        PairOp::Begin => serde_json::to_string(&begin_pairing(shared, &origin_host)),
        PairOp::Submit { pair_id, code } => {
            serde_json::to_string(&submit_pairing(shared, &origin_host, &pair_id, &code))
        }
    }
    .unwrap_or_default();
    let _ = reply.send(Frame::relay_ack(req_id, true, Some(payload)));
}

/// Registers `host` and returns the connection used for pairing RPCs.
fn pair_conn(
    shared: &Arc<Shared>,
    host: &str,
) -> Result<(String, Arc<crate::xhost_pool::HostConn>), String> {
    let cfg = shared.xhost_config();
    let remote = cfg
        .remotes
        .get(host)
        .filter(|r| r.enabled)
        .ok_or_else(|| tr!("未登記的主機：「{h}」", h = host))?;
    let origin_host = cfg.cross_host.local_host_name();
    let conn = shared.host_conn(host, remote);
    Ok((origin_host, conn))
}

/// Sender (A) side: starts pairing with `host` and returns the pairing id plus TTL.
pub(crate) fn begin_pair_with_host(
    shared: &Arc<Shared>,
    host: &str,
) -> Result<PairBeginReply, String> {
    let (origin_host, conn) = pair_conn(shared, host)?;
    let raw = conn
        .request_ack(|req_id| Request::XHostPairRelay {
            origin_host,
            req_id,
            pair_op: PairOp::Begin,
        })?
        .ok_or_else(|| tr!("對端未回傳配對資訊"))?;
    serde_json::from_str(&raw).map_err(|e| tr!("配對回覆格式不符：{e}", e = e))
}

/// Sender (A) side: submits `code` for `pair_id` to `host`.
pub(crate) fn submit_pair_with_host(
    shared: &Arc<Shared>,
    host: &str,
    pair_id: &str,
    code: &str,
) -> Result<PairSubmitReply, String> {
    let (origin_host, conn) = pair_conn(shared, host)?;
    let raw = conn
        .request_ack(|req_id| Request::XHostPairRelay {
            origin_host,
            req_id,
            pair_op: PairOp::Submit {
                pair_id: pair_id.to_string(),
                code: code.to_string(),
            },
        })?
        .ok_or_else(|| tr!("對端未回傳配對結果"))?;
    serde_json::from_str(&raw).map_err(|e| tr!("配對回覆格式不符：{e}", e = e))
}

/// Address mode of `XHostPair` (T162): ask the host at `addr` to show a code.
fn begin_pake_pairing(shared: &Arc<Shared>, reply: &ClientTx, host: &str, addr: &str) {
    match crate::xhost_pake::begin_with_addr(shared, host, addr) {
        Ok((pair_id, ttl)) => {
            let mut entry = audit_entry("pair_request", "ok", host, "", "");
            entry.id = Some(pair_id.clone());
            shared.audit(entry);
            let _ = reply.send(Frame::XHostPair {
                ok: true,
                pair_id: Some(pair_id),
                full_control: false,
                message: Some(tr!(
                    "請於主機「{host}」的 TUI 或 Web UI 讀取 {ttl} 秒內有效的 6 位數配對碼，接著輸入以完成配對",
                    host = host,
                    ttl = ttl
                )),
            });
        }
        Err(e) => {
            let mut entry = audit_entry("pair_failed", "rejected", host, "", "");
            entry.reason = Some(clip_reason(&e));
            shared.audit(entry);
            let _ = reply.send(Frame::error(tr!("發起配對失敗：{e}", e = e)));
        }
    }
}

fn finish_pake_pairing(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    session: crate::xhost_pake::ClientPake,
    pair_id: &str,
    code: &str,
) {
    let host = session.name.clone();
    let result = crate::xhost_pake::finish_with_code(shared, session, code);
    let mut entry = match &result {
        Ok(_) => audit_entry("pair_ok", "ok", &host, "", ""),
        Err(e) => {
            let mut entry = audit_entry("pair_failed", "rejected", &host, "", "");
            entry.reason = Some(clip_reason(&e.to_string()));
            entry
        }
    };
    entry.id = Some(pair_id.to_string());
    shared.audit(entry);
    let (ok, full_control, message) = match result {
        Ok((message, full_control)) => (true, full_control, message),
        Err(e) => (false, false, tr!("配對失敗：{m}", m = e)),
    };
    let _ = reply.send(Frame::XHostPair {
        ok,
        pair_id: None,
        full_control,
        message: Some(message),
    });
}

/// Local client handler for [`Request::XHostPair`]: start pairing or submit the code.
pub(crate) fn handle_xhost_pair(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    host: String,
    pair_id: Option<String>,
    code: Option<String>,
    addr: Option<String>,
) {
    let host = host.trim().to_string();
    if host.is_empty() {
        let _ = reply.send(Frame::error(tr!("主機名稱不可為空")));
        return;
    }
    match (&code, &pair_id) {
        (None, _) => {
            if let Some(addr) = addr {
                return begin_pake_pairing(shared, reply, &host, addr.trim());
            }
        }
        (Some(code), Some(pair_id)) => {
            if let Some(session) = crate::xhost_pake::take_client_session(shared, pair_id, &host) {
                return finish_pake_pairing(shared, reply, session, pair_id, code);
            }
        }
        _ => {}
    }
    match code {
        None => match begin_pair_with_host(shared, &host) {
            Ok(begin) => {
                let mut entry = audit_entry("pair_request", "ok", &host, "", "");
                entry.id = Some(begin.pair_id.clone());
                shared.audit(entry);
                let _ = reply.send(Frame::XHostPair {
                    ok: true,
                    pair_id: Some(begin.pair_id),
                    full_control: false,
                    message: Some(tr!(
                        "請於主機「{host}」的 TUI 或 Web UI 讀取 {ttl} 秒內有效的 6 位數配對碼，接著輸入以完成配對",
                        host = host,
                        ttl = begin.expires_in_secs
                    )),
                });
            }
            Err(e) => {
                let mut entry = audit_entry("pair_failed", "rejected", &host, "", "");
                entry.reason = Some(clip_reason(&e));
                shared.audit(entry);
                let _ = reply.send(Frame::error(tr!("發起配對失敗：{e}", e = e)));
            }
        },
        Some(code) => {
            let Some(pair_id) = pair_id.filter(|p| !p.trim().is_empty()) else {
                let _ = reply.send(Frame::error(tr!("提交配對碼需要配對請求 ID (pair_id)")));
                return;
            };
            match submit_pair_with_host(shared, &host, &pair_id, &code) {
                Ok(result) if result.ok => {
                    let mut entry = audit_entry("pair_ok", "ok", &host, "", "");
                    entry.id = Some(pair_id);
                    shared.audit(entry);
                    let _ = reply.send(Frame::XHostPair {
                        ok: true,
                        pair_id: None,
                        full_control: false,
                        message: Some(
                            result
                                .message
                                .unwrap_or_else(|| tr!("已與主機「{host}」完成配對", host = host)),
                        ),
                    });
                }
                Ok(result) => {
                    let reason = result.reason.unwrap_or_else(|| "failed".to_string());
                    let mut entry = audit_entry("pair_failed", "rejected", &host, "", "");
                    entry.reason = Some(reason);
                    entry.id = Some(pair_id);
                    shared.audit(entry);
                    let _ = reply.send(Frame::XHostPair {
                        ok: false,
                        pair_id: None,
                        full_control: false,
                        message: result.message,
                    });
                }
                Err(e) => {
                    let mut entry = audit_entry("pair_failed", "rejected", &host, "", "");
                    entry.reason = Some(clip_reason(&e));
                    shared.audit(entry);
                    let _ = reply.send(Frame::error(tr!("提交配對碼失敗：{e}", e = e)));
                }
            }
        }
    }
}

/// Starts pairing automatically after a spawn was rejected as `not_paired`, asks the human on A
/// for the code shown on B, submits it, and reports the outcome on the original reply channel.
fn auto_pair_after_not_paired(shared: &Arc<Shared>, host: &str, reply: &ClientTx) {
    let begin = match begin_pair_with_host(shared, host) {
        Ok(b) => b,
        Err(e) => {
            let mut entry = audit_entry("pair_failed", "rejected", host, "", "");
            entry.reason = Some(clip_reason(&e));
            shared.audit(entry);
            let _ = reply.send(Frame::error(tr!("自動配對失敗：{e}", e = e)));
            return;
        }
    };
    let question = UserQuestion {
        id: new_id("qst"),
        session: XHOST_PAIR_QUESTION_SESSION.to_string(),
        header: Some(tr!("輸入 {host} 上顯示的配對碼", host = host)),
        question: tr!(
            "主機「{host}」尚未配對。\n請讀取該主機 TUI 或 Web UI 顯示的 6 位數配對碼並輸入；配對碼 {ttl} 秒內有效。",
            host = host,
            ttl = begin.expires_in_secs
        ),
        options: Vec::new(),
        multi_select: false,
        custom: true,
        group: None,
    };
    let answers = ask_user_question(shared, XHOST_PAIR_QUESTION_SESSION, question);
    let Some(code) = answers
        .first()
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty())
    else {
        let mut entry = audit_entry("pair_failed", "rejected", host, "", "");
        entry.reason = Some("no_code".into());
        shared.audit(entry);
        let _ = reply.send(Frame::error(tr!(
            "未輸入配對碼，已取消配對 (可稍後執行 ertangle xhost pair {host})",
            host = host
        )));
        return;
    };
    match submit_pair_with_host(shared, host, &begin.pair_id, &code) {
        Ok(result) if result.ok => {
            let mut entry = audit_entry("pair_ok", "ok", host, "", "");
            entry.id = Some(begin.pair_id);
            shared.audit(entry);
            let _ = reply.send(Frame::ok_note(result.message.unwrap_or_else(|| {
                tr!(
                    "已與主機「{host}」完成配對，請重新執行跨主機 spawn",
                    host = host
                )
            })));
        }
        Ok(result) => {
            let reason = result.reason.unwrap_or_else(|| "failed".to_string());
            let mut entry = audit_entry("pair_failed", "rejected", host, "", "");
            entry.reason = Some(reason);
            entry.id = Some(begin.pair_id);
            shared.audit(entry);
            let _ = reply.send(Frame::error(tr!(
                "配對失敗：{m}",
                m = result
                    .message
                    .unwrap_or_else(|| tr!("請重新執行 ertangle xhost pair {host}", host = host))
            )));
        }
        Err(e) => {
            let mut entry = audit_entry("pair_failed", "rejected", host, "", "");
            entry.reason = Some(clip_reason(&e));
            shared.audit(entry);
            let _ = reply.send(Frame::error(tr!("提交配對碼失敗：{e}", e = e)));
        }
    }
}

// ---------------------------------------------------------------------------
// Cross-host settings ([cross_host] read/write) (T161)
// ---------------------------------------------------------------------------

/// Applies a `[cross_host]` mutation to an in-memory config (used for the test override and for
/// keeping the returned status consistent with the file just written).
fn apply_xhost_config_op(cfg: &mut Config, op: &XHostConfigOp) {
    match op {
        XHostConfigOp::Status => {}
        XHostConfigOp::SetAllowSpawn { enabled } => cfg.cross_host.allow_spawn = *enabled,
        XHostConfigOp::AllowProject { path } => {
            if !cfg.cross_host.is_allowed(path) {
                cfg.cross_host.allow_projects.push(path.clone());
            }
        }
        XHostConfigOp::DenyProject { path } => {
            let want = norm(path);
            cfg.cross_host.allow_projects.retain(|p| norm(p) != want);
        }
        XHostConfigOp::SetMaxSpawnPermission { permission } => {
            cfg.cross_host.max_spawn_permission = Some(*permission);
        }
        XHostConfigOp::SetPairFullControl { enabled } => {
            cfg.cross_host.pair_full_control = Some(*enabled);
        }
        XHostConfigOp::SetRequireEncryption { enabled } => {
            cfg.remote.require_encryption = *enabled;
        }
        XHostConfigOp::SetPeerFullControl { host, enabled } => {
            if let Some(peer) = cfg.cross_host.peers.get_mut(host) {
                peer.full_control = *enabled;
            }
        }
    }
}

/// Builds the current [`XHostStatus`] from the config.
fn current_xhost_status(shared: &Arc<Shared>) -> XHostStatus {
    let cfg = shared.xhost_config();
    XHostStatus {
        pair_full_control: cfg.cross_host.pair_full_control(),
        peers: cfg
            .cross_host
            .peers
            .iter()
            .map(|(host, peer)| XHostPeerStatus {
                host: host.clone(),
                full_control: peer.full_control,
            })
            .collect(),
        allow_spawn: cfg.cross_host.allow_spawn,
        max_spawn_permission: cfg.cross_host.effective_max_spawn_permission(),
        allow_projects: cfg.cross_host.allow_projects.clone(),
        trusted_hosts: crate::xhost_peers::trusted_hosts(&cfg.cross_host),
        require_encryption: cfg.remote.require_encryption,
        public_key: shared.noise_key().ok().map(|k| k.public_base64()),
        web_devices: shared
            .web_device_infos()
            .into_iter()
            .filter(|d| !d.revoked)
            .map(|d| d.name.unwrap_or(d.host))
            .collect(),
    }
}

/// Local client handler for [`Request::XHostConfig`]: read or change `[cross_host]`.
pub(crate) fn handle_xhost_config(shared: &Arc<Shared>, reply: &ClientTx, op: XHostConfigOp) {
    let path = shared.xhost_config_path();
    let applied = match &op {
        XHostConfigOp::Status => Ok(()),
        XHostConfigOp::SetAllowSpawn { enabled } => {
            Config::set_cross_host_allow_spawn(&path, *enabled)
        }
        XHostConfigOp::AllowProject { path: project } => {
            Config::cross_host_allow_project(&path, project)
        }
        XHostConfigOp::DenyProject { path: project } => {
            Config::cross_host_deny_project(&path, project)
        }
        XHostConfigOp::SetMaxSpawnPermission { permission } => {
            Config::set_cross_host_max_spawn_permission(&path, *permission)
        }
        XHostConfigOp::SetPairFullControl { enabled } => {
            Config::set_cross_host_pair_full_control(&path, *enabled)
        }
        XHostConfigOp::SetRequireEncryption { enabled } => {
            Config::set_require_encryption(&path, *enabled)
        }
        XHostConfigOp::SetPeerFullControl { host, enabled } => {
            shared.set_peer_full_control(host, *enabled)
        }
    };
    if let Err(e) = applied {
        let _ = reply.send(Frame::error(tr!("更新跨主機設定失敗：{e}", e = e)));
        return;
    }
    {
        let mut rt = lock(&shared.xhost);
        if let Some(cfg) = rt.cfg_override.as_mut() {
            apply_xhost_config_op(cfg, &op);
        }
    }
    // The grant is fixed at `Hello`, so a downgrade has to drop what is already open (T165).
    if let XHostConfigOp::SetPeerFullControl {
        host,
        enabled: false,
    } = &op
    {
        shared.close_peer_conns(host);
    }
    let _ = reply.send(Frame::XHostStatus {
        status: current_xhost_status(shared),
    });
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

/// Name of the project containing `local_root`, which may be a subdirectory or an ertangle
/// worktree of it.
fn own_project_name(local_root: &str) -> String {
    let top = git_toplevel(Path::new(local_root)).map_or_else(
        || local_root.to_string(),
        |p| p.to_string_lossy().into_owned(),
    );
    let main = top
        .split_once("/.ertangle/wt/")
        .map_or(top.as_str(), |(m, _)| m);
    basename(main).to_string()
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
            "跨主機 spawn 目標格式應為 project@host 或 @host:「{t}」",
            t = target
        )));
        return;
    };
    let Some(remote) = cfg.remotes.get(host).filter(|r| r.enabled) else {
        let _ = reply.send(Frame::error(tr!(
            "未登記的主機：「{h}」 (請先於 :remotes 登記)",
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
    // `@host` means "my own project over there", so it is looked up by the sender's project root.
    let key = if project.is_empty() {
        local_root.as_str()
    } else {
        project
    };
    let scratch = spawn.scratch;
    let (remote_root, project_name) = if scratch {
        (String::new(), None)
    } else if let Ok(mapped) = cfg
        .cross_host
        .remote_path(key, host)
        .or_else(|_| cfg.cross_host.remote_path(&local_root, host))
    {
        (mapped.to_string(), None)
    } else if project.is_empty() {
        (String::new(), Some(own_project_name(&local_root)))
    } else {
        (String::new(), Some(basename(project).to_string()))
    };
    let origin_host = cfg.cross_host.local_host_name();
    let parent = spawn.parent.as_deref().map(|p| shared.resolve_session(p));
    let mut forwarded = spawn;
    forwarded.project = None;
    forwarded.parent = None;
    forwarded.cwd = if remote_root.is_empty() {
        None
    } else {
        Some(remote_root.clone())
    };
    forwarded.worktree = !scratch;

    let origin_label = parent.as_deref().and_then(|p| {
        lock(&shared.inner)
            .state
            .sessions
            .get(p)
            .map(|s| s.label.clone())
    });
    let conn = shared.host_conn(host, remote);
    let shared_bg = Arc::clone(shared);
    let reply_bg = reply.clone();
    let host_owned = host.to_string();
    let project_owned = project.to_string();
    let local_owned = local_root.clone();
    let remote_owned = remote_root.clone();
    std::thread::spawn(move || {
        let req_project_name = project_name.clone();
        // Only the caller's own repository may stand in for the requested name.
        let git_remote = req_project_name
            .as_deref()
            .filter(|name| *name == own_project_name(&local_owned))
            .and_then(|_| origin_url(&local_owned));
        let res =
            conn.request_ack_timeout(SPAWN_RELAY_TIMEOUT, |req_id| Request::XHostSpawnRelay {
                origin_host,
                origin_project: local_owned.clone(),
                project_root: remote_owned.clone(),
                req_id,
                spawn: Box::new(forwarded),
                project_name: req_project_name,
                git_remote,
                origin_session: parent.clone(),
                origin_label,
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
                    lock(&shared_bg.xhost).track_remote_worker(RemoteWorker {
                        session_id: sid.clone(),
                        host: host_owned.clone(),
                        local_root: local_owned,
                        remote_root: resolved_remote_root,
                        branch: ack.branch,
                        label: ack.label,
                        parent,
                        scratch,
                    });
                    shared_bg.publish_remote_workers();
                    let note = if branch_str.is_empty() {
                        tr!(
                            "已於主機「{host}」建立遠端 session {id}",
                            host = host_owned,
                            id = sid
                        )
                    } else {
                        tr!(
                            "已於主機「{host}」建立遠端 session {id} (branch: {branch})",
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
                let not_paired = err_msg.contains("not_paired");
                let mut entry =
                    audit_entry("spawn_send", "rejected", &host_owned, &local_owned, "");
                entry.reason = Some(if not_paired {
                    "not_paired".to_string()
                } else {
                    clip_reason(&err_msg)
                });
                shared_bg.audit(entry);
                if not_paired {
                    let _ = reply_bg.send(Frame::error(tr!(
                        "not_paired: 主機「{host}」尚未配對。已開始配對流程，請完成後重新執行跨主機 spawn (或先執行 ertangle xhost pair {host})",
                        host = host_owned
                    )));
                    auto_pair_after_not_paired(&shared_bg, &host_owned, &reply_bg);
                } else {
                    let _ = reply_bg.send(Frame::error(err_msg));
                }
            }
        }
    });
}

/// Receiver policy for a spawn from a paired host. `bypass` is always refused; the returned flag
/// says whether the human must consent because `allow_spawn` is off or the project is not listed.
/// A `full_control` peer (T164) could do all of this over remote control, so it is never asked.
pub(crate) fn reception_policy(
    cfg: &CrossHostCfg,
    project_root: &str,
    requested_perm: Option<PermissionPolicy>,
    full_control: bool,
) -> Result<(PermissionPolicy, bool), (&'static str, String)> {
    if requested_perm == Some(PermissionPolicy::Bypass) {
        return Err(("bypass_forbidden", tr!("跨主機 spawn 不可要求 bypass 權限")));
    }
    let max_perm = cfg.effective_max_spawn_permission();
    let capped = requested_perm.unwrap_or(max_perm).min_policy(max_perm);
    let needs_consent =
        !full_control && (!cfg.allow_spawn || cfg.check_receive(project_root).is_err());
    Ok((capped, needs_consent))
}

/// Whether `path` is an existing directory containing a git repository (a `.git` dir or file).
fn is_git_project_dir(path: &str) -> bool {
    let p = Path::new(path);
    p.is_dir() && p.join(".git").exists()
}

/// Project roots this daemon knows from its sessions, deduped and normalized.
pub(crate) fn known_project_roots(shared: &Shared) -> Vec<String> {
    let inner = lock(&shared.inner);
    let mut roots: BTreeSet<String> = BTreeSet::new();
    for session in inner.state.sessions.values() {
        let root = norm(session.project_root());
        if !root.is_empty() {
            roots.insert(root.to_string());
        }
    }
    roots.into_iter().collect()
}

/// Outcome of resolving a spawn's receiver project before any human prompt.
pub(crate) enum SpawnProjectResolution {
    /// A single project root was resolved.
    Resolved {
        root: String,
        reason: Option<&'static str>,
    },
    /// Several similar candidates exist; the receiving human must pick one.
    NeedChoice {
        name: String,
        candidates: Vec<String>,
        /// The candidates only resemble the name; none matches it exactly.
        similar: bool,
    },
}

/// Resolves the receiver project for a spawn sent by a paired host. Allowlisted roots and names
/// keep the old behavior; otherwise an existing git project is accepted (and needs consent), and a
/// name-only request may match a project this daemon already knows by basename (or a similar name),
/// in which case an ambiguous match is returned as [`SpawnProjectResolution::NeedChoice`].
pub(crate) fn resolve_spawn_project(
    shared: &Shared,
    cfg: &CrossHostCfg,
    project_root: &str,
    project_name: Option<&str>,
) -> Result<SpawnProjectResolution, (&'static str, String)> {
    let explicit = project_root.trim();
    if !explicit.is_empty() {
        let root = norm(explicit).to_string();
        if cfg.check_receive(&root).is_ok() {
            return Ok(SpawnProjectResolution::Resolved { root, reason: None });
        }
        if is_git_project_dir(&root) {
            return Ok(SpawnProjectResolution::Resolved {
                root,
                reason: Some("unlisted_git_project"),
            });
        }
        return Err(("allowlist", XHostError::NotAllowlisted(root).to_string()));
    }
    let Some(name) = project_name else {
        return Ok(SpawnProjectResolution::Resolved {
            root: String::new(),
            reason: None,
        });
    };
    let allowlisted = || -> Vec<String> {
        cfg.allow_projects
            .iter()
            .map(|p| norm(p).to_string())
            .collect()
    };
    let trimmed = name.trim();
    // Host-only requests keep the old behavior: resolve against the allowlist only.
    if trimmed.is_empty() {
        return match cfg.resolve_by_name(name) {
            Ok(root) => Ok(SpawnProjectResolution::Resolved {
                root,
                reason: Some("resolved_by_name"),
            }),
            Err(e @ XHostError::NoAllowlistedMatch { .. }) => {
                Err(("no_allowlisted_match", e.to_string()))
            }
            Err(e) => Err(("ambiguous_name", e.to_string())),
        };
    }
    let target = basename(trimmed).to_lowercase();

    // Candidates come from the allowlist plus project roots this daemon already knows.
    let mut all: Vec<String> = cfg
        .allow_projects
        .iter()
        .map(|p| norm(p).to_string())
        .collect();
    all.extend(known_project_roots(shared));
    all.sort();
    all.dedup();

    let exact: Vec<String> = all
        .iter()
        .filter(|root| basename(root).to_lowercase() == target)
        .cloned()
        .collect();
    match exact.len() {
        1 => {
            let root = exact.into_iter().next().unwrap_or_default();
            let reason = if cfg.is_allowed(&root) {
                "resolved_by_name"
            } else {
                "resolved_known_project"
            };
            return Ok(SpawnProjectResolution::Resolved {
                root,
                reason: Some(reason),
            });
        }
        0 => {}
        _ => {
            return Ok(SpawnProjectResolution::NeedChoice {
                name: target,
                candidates: exact,
                similar: false,
            });
        }
    }

    // No exact basename: a similar name is only ever a suggestion for the receiving human.
    let similar: Vec<String> = all
        .iter()
        .filter(|root| basename(root).to_lowercase().contains(&target))
        .cloned()
        .collect();
    if similar.is_empty() {
        return Err((
            "no_allowlisted_match",
            XHostError::NoAllowlistedMatch {
                name: target,
                candidates: allowlisted(),
            }
            .to_string(),
        ));
    }
    Ok(SpawnProjectResolution::NeedChoice {
        name: target,
        candidates: similar,
        similar: true,
    })
}

/// Offers to clone a project this host lacks and allows it. `None` when there is nothing to
/// offer or the human declined, so the original "no match" error stands.
fn clone_for_spawn(
    shared: &Arc<Shared>,
    cfg: &CrossHostCfg,
    origin_host: &str,
    name: &str,
    url: &str,
) -> Option<Result<String, String>> {
    let target = clone_target(cfg.clone_dir.as_deref(), basename(name.trim()))?;
    if !valid_clone_url(url) {
        return None;
    }
    let url = strip_credentials(url);
    let dir = target.display().to_string();
    let opt_clone = tr!("clone 並啟動");
    let opt_deny = tr!("拒絕");
    let question = UserQuestion {
        id: new_id("qst"),
        session: XHOST_SPAWN_QUESTION_SESSION.to_string(),
        header: Some(tr!("跨主機 Spawn ({host})", host = origin_host)),
        question: tr!(
            "主機「{host}」要求啟動 worker，但本機沒有專案「{name}」。\n要將 {url} clone 到 {dir} 嗎？",
            host = origin_host,
            name = name,
            url = url,
            dir = dir
        ),
        options: vec![
            QuestionOption::new(opt_clone.clone(), Some(&tr!("clone 後加入允許清單"))),
            QuestionOption::new(opt_deny, Some(&tr!("拒絕此次跨主機 spawn"))),
        ],
        multi_select: false,
        custom: false,
        group: None,
    };
    let answers = ask_user_question(shared, XHOST_SPAWN_QUESTION_SESSION, question);
    if answers.first() != Some(&opt_clone) {
        return None;
    }
    Some(git_clone(&url, &target).and_then(|()| {
        allow_cloned_project(shared, &dir)
            .map(|()| dir.clone())
            .map_err(|e| tr!("儲存設定失敗：{e}", e = e))
    }))
}

fn allow_cloned_project(shared: &Shared, root: &str) -> anyhow::Result<()> {
    Config::cross_host_allow_project(&shared.xhost_config_path(), root)?;
    if let Some(cfg) = lock(&shared.xhost).cfg_override.as_mut() {
        if !cfg.cross_host.is_allowed(root) {
            cfg.cross_host.allow_projects.push(root.to_string());
        }
    }
    Ok(())
}

/// Asks the receiving human which candidate project a name-only spawn refers to. Returns `None`
/// on deny/timeout.
fn ask_project_choice(
    shared: &Arc<Shared>,
    origin_host: &str,
    name: &str,
    candidates: &[String],
) -> Option<String> {
    let opt_deny = tr!("拒絕");
    let mut options: Vec<QuestionOption> = candidates
        .iter()
        .map(|path| QuestionOption::new(path.clone(), None))
        .collect();
    options.push(QuestionOption::new(
        opt_deny.clone(),
        Some(&tr!("拒絕此次跨主機 spawn")),
    ));
    let question = UserQuestion {
        id: new_id("qst"),
        session: XHOST_SPAWN_QUESTION_SESSION.to_string(),
        header: Some(tr!("跨主機 Spawn ({host})", host = origin_host)),
        question: tr!(
            "主機「{host}」要求啟動 worker，但專案名稱「{name}」無法確定是哪個專案。\n請選擇要使用的專案路徑：",
            host = origin_host,
            name = name
        ),
        options,
        multi_select: false,
        custom: false,
        group: None,
    };
    let answers = ask_user_question(shared, XHOST_SPAWN_QUESTION_SESSION, question);
    let chosen = answers.first()?;
    if chosen == &opt_deny {
        return None;
    }
    candidates.iter().find(|path| *path == chosen).cloned()
}

/// Human decision on a spawn-consent question.
enum ConsentDecision {
    Once,
    Always,
    Deny,
}

/// Asks the human on B whether a paired host may spawn into `project_root`.
fn ask_spawn_consent(
    shared: &Arc<Shared>,
    origin_host: &str,
    origin_project: &str,
    project_root: &str,
    spawn: &SpawnRequest,
) -> ConsentDecision {
    let question = tr!(
            "已配對的主機「{host}」(來源：{origin_proj}) 要求在「{proj}」啟動 worker。\n允許一次、永久允許此專案，或拒絕？\nprompt：{prompt}",
            host = origin_host,
            origin_proj = origin_project,
            proj = project_root,
            prompt = prompt_preview(spawn)
    );
    ask_consent(
        shared,
        origin_host,
        question,
        tr!("總是允許此專案"),
        tr!("將此專案加入 allow_projects 並開啟 allow_spawn"),
    )
}

/// Asks the human on B whether a paired host may start a scratch session.
fn ask_scratch_consent(
    shared: &Arc<Shared>,
    origin_host: &str,
    origin_project: &str,
    spawn: &SpawnRequest,
) -> ConsentDecision {
    let question = tr!(
        "已配對的主機「{host}」(來源：{origin_proj}) 要求啟動 scratch session (拋棄式目錄，不使用任何專案)。\n允許一次、永久允許，或拒絕？\nprompt：{prompt}",
        host = origin_host,
        origin_proj = origin_project,
        prompt = prompt_preview(spawn)
    );
    ask_consent(
        shared,
        origin_host,
        question,
        tr!("總是允許 scratch"),
        tr!("開啟 allow_scratch"),
    )
}

fn prompt_preview(spawn: &SpawnRequest) -> String {
    spawn
        .prompt
        .as_deref()
        .unwrap_or("")
        .chars()
        .take(120)
        .collect()
}

fn ask_consent(
    shared: &Arc<Shared>,
    origin_host: &str,
    text: String,
    opt_always: String,
    always_description: String,
) -> ConsentDecision {
    let opt_once = tr!("允許本次");
    let opt_deny = tr!("拒絕");
    let question = UserQuestion {
        id: new_id("qst"),
        session: XHOST_SPAWN_QUESTION_SESSION.to_string(),
        header: Some(tr!("跨主機 Spawn ({host})", host = origin_host)),
        question: text,
        options: vec![
            QuestionOption::new(opt_once.clone(), Some(&tr!("僅允許此次跨主機 spawn"))),
            QuestionOption::new(opt_always.clone(), Some(&always_description)),
            QuestionOption::new(opt_deny.clone(), Some(&tr!("拒絕此次 spawn 請求"))),
        ],
        multi_select: false,
        custom: false,
        group: None,
    };
    let answers = ask_user_question(shared, XHOST_SPAWN_QUESTION_SESSION, question);
    match answers.first().map(String::as_str) {
        Some(a) if a == opt_always => ConsentDecision::Always,
        Some(a) if a == opt_once => ConsentDecision::Once,
        _ => ConsentDecision::Deny,
    }
}

/// Persists "always allow this project": appends it to `allow_projects` and enables `allow_spawn`
/// in the global config, keeping a test override in sync so the next spawn already sees it.
fn persist_spawn_consent(shared: &Arc<Shared>, project_root: &str) -> anyhow::Result<()> {
    let path = shared.xhost_config_path();
    Config::cross_host_allow_project(&path, project_root)?;
    Config::set_cross_host_allow_spawn(&path, true)?;
    let mut rt = lock(&shared.xhost);
    if let Some(cfg) = rt.cfg_override.as_mut() {
        if !cfg.cross_host.is_allowed(project_root) {
            cfg.cross_host.allow_projects.push(project_root.to_string());
        }
        cfg.cross_host.allow_spawn = true;
    }
    Ok(())
}

/// Persists "always allow scratch sessions", keeping a test override in sync.
fn persist_scratch_consent(shared: &Arc<Shared>) -> anyhow::Result<()> {
    Config::set_cross_host_allow_scratch(&shared.xhost_config_path(), true)?;
    if let Some(cfg) = lock(&shared.xhost).cfg_override.as_mut() {
        cfg.cross_host.allow_scratch = true;
    }
    Ok(())
}

/// Receiver side of [`Request::XHostSpawnRelay`]: verifies pairing, resolves the project, asks for
/// consent when `allow_spawn`/the allowlist says so, spawns the worker, and returns metadata.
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
    git_remote: Option<String>,
    spawner: Option<(String, String)>,
    req_id: String,
    spawn: SpawnRequest,
) {
    let cfg = shared.xhost_config();
    let origin_host = match shared.relay_origin(reply, &origin_host) {
        Ok(host) => host,
        Err((code, msg)) => {
            let mut entry = audit_entry("spawn_recv", "rejected", &origin_host, &project_root, "");
            entry.reason = Some(code.to_string());
            shared.audit(entry);
            let _ = reply.send(Frame::relay_ack(req_id, false, Some(msg)));
            return;
        }
    };
    // A forbidden permission never needs pairing or consent.
    if spawn.permission == Some(PermissionPolicy::Bypass) {
        let mut entry = audit_entry("spawn_recv", "rejected", &origin_host, &project_root, "");
        entry.reason = Some("bypass_forbidden".into());
        shared.audit(entry);
        let _ = reply.send(Frame::relay_ack(
            req_id,
            false,
            Some(tr!("跨主機 spawn 不可要求 bypass 權限")),
        ));
        return;
    }
    if !crate::xhost_peers::is_host_trusted(&cfg.cross_host, &origin_host) {
        let mut entry = audit_entry("spawn_recv", "rejected", &origin_host, &project_root, "");
        entry.reason = Some("not_paired".into());
        shared.audit(entry);
        let _ = reply.send(Frame::relay_ack(
            req_id,
            false,
            Some(tr!(
                "not_paired: 來源主機「{host}」尚未與本機配對。請先於來源主機執行 ertangle xhost pair {host}，或在來源主機重新發起 spawn 以自動配對",
                host = origin_host
            )),
        ));
        return;
    }
    // Only the connection authenticated with the peer's own key counts, not a claimed origin.
    let full_control = reply.peer_host().is_some()
        && cfg
            .cross_host
            .peers
            .get(&origin_host)
            .is_some_and(|p| p.full_control);
    let mut spawn = spawn;
    sanitize_peer_spawn(&mut spawn, full_control);
    let remote_parent = remote_parent(&origin_host, &origin_project, spawner);
    let shared_bg = Arc::clone(shared);
    let reply_bg = reply.clone();
    // Run resolution/consent/spawn on a background thread so a human choice or confirmation does not
    // block the relay read/heartbeat loop.
    std::thread::spawn(move || {
        let audit_proj = project_name.clone().unwrap_or_else(|| project_root.clone());
        if spawn.scratch {
            let request = PeerRequest {
                shared: &shared_bg,
                reply: &reply_bg,
                origin_host: &origin_host,
                remote_parent,
                req_id,
            };
            spawn_scratch_for_peer(
                request,
                &cfg.cross_host,
                &origin_project,
                full_control,
                spawn,
            );
            return;
        }
        let mut cloned = None;
        let (project_root, resolve_reason) = match resolve_spawn_project(
            &shared_bg,
            &cfg.cross_host,
            &project_root,
            project_name.as_deref(),
        ) {
            Ok(SpawnProjectResolution::Resolved { root, reason }) => (root, reason),
            Ok(SpawnProjectResolution::NeedChoice {
                name,
                candidates,
                similar,
            }) => {
                let reason = if similar {
                    "asked_similar"
                } else {
                    "resolved_by_user_choice"
                };
                match ask_project_choice(&shared_bg, &origin_host, &name, &candidates) {
                    Some(root) => (root, Some(reason)),
                    None => {
                        let mut entry =
                            audit_entry("spawn_recv", "rejected", &origin_host, &audit_proj, "");
                        entry.reason = Some(reason.into());
                        shared_bg.audit(entry);
                        let _ = reply_bg.send(Frame::relay_ack(
                            req_id,
                            false,
                            Some(tr!("接收端使用者未選擇專案，已拒絕跨主機 spawn")),
                        ));
                        return;
                    }
                }
            }
            Err((code, msg)) => {
                let offer = project_name
                    .as_deref()
                    .zip(git_remote.as_deref())
                    .filter(|_| code == "no_allowlisted_match")
                    .and_then(|(name, url)| {
                        clone_for_spawn(&shared_bg, &cfg.cross_host, &origin_host, name, url)
                    });
                let (code, msg) = match offer {
                    Some(Ok(root)) => {
                        // The human just approved this very spawn along with the clone.
                        cloned = Some(root);
                        (code, msg)
                    }
                    Some(Err(e)) => ("clone_failed", e),
                    None => (code, msg),
                };
                match &cloned {
                    Some(root) => (root.clone(), Some("cloned")),
                    None => {
                        let mut entry =
                            audit_entry("spawn_recv", "rejected", &origin_host, &audit_proj, "");
                        entry.reason = Some(code.to_string());
                        shared_bg.audit(entry);
                        let _ = reply_bg.send(Frame::relay_ack(req_id, false, Some(msg)));
                        return;
                    }
                }
            }
        };
        let (capped_perm, needs_consent) = match reception_policy(
            &cfg.cross_host,
            &project_root,
            spawn.permission,
            full_control,
        ) {
            Ok(p) => p,
            Err((code, msg)) => {
                let mut entry =
                    audit_entry("spawn_recv", "rejected", &origin_host, &project_root, "");
                entry.reason = Some(code.to_string());
                shared_bg.audit(entry);
                let _ = reply_bg.send(Frame::relay_ack(req_id, false, Some(msg)));
                return;
            }
        };
        if needs_consent && cloned.is_none() {
            match ask_spawn_consent(
                &shared_bg,
                &origin_host,
                &origin_project,
                &project_root,
                &spawn,
            ) {
                ConsentDecision::Once => {}
                ConsentDecision::Always => {
                    if let Err(e) = persist_spawn_consent(&shared_bg, &project_root) {
                        tracing::warn!("儲存跨主機 spawn 同意設定失敗：{e}");
                    }
                }
                ConsentDecision::Deny => {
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
        }

        let mut local_spawn = spawn;
        local_spawn.cwd = Some(project_root.clone());
        local_spawn.permission = Some(capped_perm);
        local_spawn.worktree = true;
        let request = PeerRequest {
            shared: &shared_bg,
            reply: &reply_bg,
            origin_host: &origin_host,
            remote_parent,
            req_id,
        };
        spawn_and_ack(request, Some(project_root), resolve_reason, local_spawn);
    });
}

/// The peer's spawner as stored on the new session. Its names end up in a prompt, so anything
/// that does not look like a session id and a one-line label is dropped.
fn remote_parent(
    origin_host: &str,
    origin_project: &str,
    spawner: Option<(String, String)>,
) -> Option<RemoteParent> {
    let (session, label) = spawner?;
    let is_id = session.starts_with("ses_")
        && session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_');
    let label: String = label
        .chars()
        .filter(|c| !c.is_control() && *c != '`')
        .take(64)
        .collect();
    (is_id && !label.trim().is_empty()).then(|| RemoteParent {
        host: origin_host.to_string(),
        session,
        label,
        project: origin_project.to_string(),
    })
}

/// Strips what only this host's own user may set. A full-control peer can already do anything.
fn sanitize_peer_spawn(spawn: &mut SpawnRequest, full_control: bool) {
    // Names a session here, whose directory the worker would take over.
    spawn.inherit_from = None;
    if !full_control {
        // Extra CLI arguments could switch the agent's own permission checks off.
        spawn.args.clear();
    }
}

/// The relay request being answered.
struct PeerRequest<'a> {
    shared: &'a Arc<Shared>,
    reply: &'a ClientTx,
    origin_host: &'a str,
    remote_parent: Option<RemoteParent>,
    req_id: String,
}

impl PeerRequest<'_> {
    /// Audits the refusal under `reason` and tells the peer `message`.
    fn refuse(self, project: &str, reason: String, message: String) {
        let mut entry = audit_entry("spawn_recv", "rejected", self.origin_host, project, "");
        entry.reason = Some(reason);
        self.shared.audit(entry);
        let _ = self
            .reply
            .send(Frame::relay_ack(self.req_id, false, Some(message)));
    }

    /// Audits the started session, records its owner and sends the peer its metadata.
    fn accept(
        self,
        note: Option<String>,
        project_root: Option<String>,
        resolve_reason: Option<&str>,
    ) {
        let audit_proj = project_root
            .clone()
            .unwrap_or_else(|| "scratch".to_string());
        let sid = note
            .as_deref()
            .and_then(|n| {
                n.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .find(|w| w.starts_with("ses_"))
            })
            .unwrap_or("")
            .to_string();
        let (branch, label, cwd) = lock(&self.shared.inner)
            .state
            .sessions
            .get(&sid)
            .map(|s| (s.branch.clone(), s.label.clone(), s.cwd.clone()))
            .unwrap_or_else(|| (None, sid.clone(), audit_proj.clone()));

        // Remembered so that only this origin may later kill the session.
        lock(&self.shared.xhost).record_relay_origin(sid.clone(), self.origin_host.to_string());

        let mut entry = audit_entry("spawn_recv", "ok", self.origin_host, &audit_proj, &sid);
        entry.id = Some(sid.clone());
        entry.reason = resolve_reason.map(str::to_string);
        self.shared.audit(entry);

        let payload = serde_json::to_string(&SpawnAckPayload {
            session_id: sid,
            branch,
            label,
            cwd,
            project_root,
        })
        .unwrap_or_else(|_| note.unwrap_or_default());
        let _ = self
            .reply
            .send(Frame::relay_ack(self.req_id, true, Some(payload)));
    }
}

/// Starts the worker a peer asked for and answers its relay request with the new session.
fn spawn_and_ack(
    request: PeerRequest<'_>,
    project_root: Option<String>,
    resolve_reason: Option<&str>,
    mut spawn: SpawnRequest,
) {
    spawn.project = None;
    spawn.parent = None;
    spawn.role = Some(spawn.role.unwrap_or(Role::Worker));
    let audit_proj = project_root
        .clone()
        .unwrap_or_else(|| "scratch".to_string());

    if let (Some(parent), Some(prompt)) = (&request.remote_parent, spawn.prompt.as_mut()) {
        let to = parent.address();
        prompt.push_str(&format!(
            "\n\nYou were started from {to}; report there with ertangle_send to `{to}` or ertangle_task_update report."
        ));
    }

    let (tx, rx) = crate::client_channel(None);
    let overrides = SpawnOverrides {
        remote_parent: request.remote_parent.clone(),
        ..SpawnOverrides::default()
    };
    handle_spawn_with(request.shared, &tx, spawn, overrides);
    match rx.rx.recv() {
        Ok(Frame::Ok { note }) => request.accept(note, project_root, resolve_reason),
        Ok(Frame::Error { message }) => {
            request.refuse(&audit_proj, clip_reason(&message), message);
        }
        _ => request.refuse(
            &audit_proj,
            "spawn_no_reply".into(),
            tr!("建立遠端 session 時未收到回覆"),
        ),
    }
}

/// A peer's scratch spawn: no project to resolve, only consent unless the host is trusted for it.
fn spawn_scratch_for_peer(
    request: PeerRequest<'_>,
    cfg: &CrossHostCfg,
    origin_project: &str,
    full_control: bool,
    mut spawn: SpawnRequest,
) {
    if !cfg.allow_scratch && !full_control {
        let shared = request.shared;
        match ask_scratch_consent(shared, request.origin_host, origin_project, &spawn) {
            ConsentDecision::Once => {}
            ConsentDecision::Always => {
                if let Err(e) = persist_scratch_consent(shared) {
                    tracing::warn!("儲存跨主機 spawn 同意設定失敗：{e}");
                }
            }
            ConsentDecision::Deny => {
                request.refuse(
                    "scratch",
                    "human_rejected".into(),
                    tr!("接收端使用者已拒絕跨主機 spawn"),
                );
                return;
            }
        }
    }
    let max_perm = cfg.effective_max_spawn_permission();
    spawn.permission = Some(spawn.permission.unwrap_or(max_perm).min_policy(max_perm));
    spawn.cwd = None;
    spawn.worktree = false;
    spawn_and_ack(request, None, Some("scratch"), spawn);
}

// ---------------------------------------------------------------------------
// Cross-host kill: sender (A) and receiver (B)
// ---------------------------------------------------------------------------

/// Sender side of killing a worker previously spawned on another host.
/// Asks the worker's host to terminate it; `forget` also stops tracking it once that succeeded.
pub(crate) fn send_cross_kill(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    worker: RemoteWorker,
    forget: bool,
) {
    let cfg = shared.xhost_config();
    let Some(remote) = cfg.remotes.get(&worker.host).filter(|r| r.enabled) else {
        let _ = reply.send(Frame::error(tr!(
            "未登記的主機：「{h}」 (請先於 :remotes 登記)",
            h = worker.host
        )));
        return;
    };
    let origin_host = cfg.cross_host.local_host_name();
    let conn = shared.host_conn(&worker.host, remote);
    let shared_bg = Arc::clone(shared);
    let reply_bg = reply.clone();
    std::thread::spawn(move || {
        let session = worker.session_id.clone();
        let res = conn.request_ack_timeout(KILL_RELAY_TIMEOUT, |req_id| Request::XHostKillRelay {
            origin_host,
            req_id,
            session: session.clone(),
        });
        let outcome = if res.is_ok() { "ok" } else { "rejected" };
        let mut entry = audit_entry(
            "kill_send",
            outcome,
            &worker.host,
            &worker.local_root,
            &session,
        );
        match res {
            Ok(_) => {
                shared_bg.audit(entry);
                if forget {
                    lock(&shared_bg.xhost).forget_remote_worker(&session);
                    shared_bg.publish_remote_workers();
                }
                let _ = reply_bg.send(Frame::ok_note(tr!(
                    "已終止主機「{host}」上的遠端 session {id}",
                    host = worker.host,
                    id = session
                )));
            }
            Err(e) => {
                entry.reason = Some(clip_reason(&e));
                shared_bg.audit(entry);
                let _ = reply_bg.send(Frame::error(tr!(
                    "無法終止主機「{host}」上的遠端 session {id}：{e}",
                    host = worker.host,
                    id = session,
                    e = e
                )));
            }
        }
    });
}

/// The session now doing `session`'s work: the end of its handoff chain.
fn current_successor(shared: &Shared, session: &str) -> String {
    let inner = lock(&shared.inner);
    let mut seen = std::collections::HashSet::new();
    let mut current = session.to_string();
    while seen.insert(current.clone()) {
        match inner
            .state
            .sessions
            .get(&current)
            .and_then(|s| s.handed_off_to.clone())
        {
            Some(next) => current = next,
            None => break,
        }
    }
    current
}

/// Receiver side of [`Request::XHostKillRelay`]: a paired host may only kill the sessions it
/// spawned here.
pub(crate) fn handle_xhost_kill_relay(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    origin_host: &str,
    req_id: String,
    session: &str,
) {
    let verified = shared.relay_origin(reply, origin_host);
    let origin_host = verified
        .as_ref()
        .map_or(origin_host, String::as_str)
        .to_string();
    let origin_host = origin_host.as_str();
    let result = verified.clone().and_then(|_| {
        let owned = lock(&shared.xhost)
            .relay_origins
            .get(session)
            .is_some_and(|origin| origin == origin_host);
        if !owned {
            return Err((
                "not_owner",
                tr!(
                    "此 session 並非由主機「{h}」建立，拒絕終止",
                    h = origin_host
                ),
            ));
        }
        let current = current_successor(shared, session);
        if let Some(stopped) = stop_session(shared, &current) {
            shared.drop_scratch_session(&stopped);
        } else if !shared.drop_ended_scratch(&current) {
            if lock(&shared.inner).state.sessions.contains_key(&current) {
                return Err((
                    "not_found",
                    tr!("找不到 session {session}", session = session),
                ));
            }
            // Already gone: nothing to stop, and nothing left to own.
            lock(&shared.xhost).forget_relay_origin(session);
        }
        Ok(())
    });
    let outcome = if result.is_ok() { "ok" } else { "rejected" };
    let mut entry = audit_entry("kill_recv", outcome, origin_host, "", session);
    // Ownership stays until `rm`: a killed session can be resumed and killed again.
    let message = match result {
        Ok(_) => None,
        Err((code, msg)) => {
            entry.reason = Some(code.to_string());
            Some(msg)
        }
    };
    shared.audit(entry);
    let _ = reply.send(Frame::relay_ack(req_id, message.is_none(), message));
}

// ---------------------------------------------------------------------------
// Cross-host branch fetch (T153 bundle pull) + diff + merge
// ---------------------------------------------------------------------------

/// Why `diff` / `merge` do not apply to a scratch session.
pub(crate) fn scratch_no_branch() -> String {
    tr!("scratch session 沒有分支；請透過訊息或檔案傳輸分享成果")
}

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
    let origin_host = match shared.relay_origin(reply, origin_host) {
        Ok(host) => host,
        Err((code, msg)) => {
            let mut entry = audit_entry("xhost_fetch", "rejected", origin_host, project_root, "");
            entry.reason = Some(code.to_string());
            shared.audit(entry);
            send_fetch_reply(reply, req_id, false, &FetchReply::Rejected { reason: msg });
            return;
        }
    };
    let origin_host = origin_host.as_str();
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
                        reason: tr!("無效的分支名稱：「{b}」", b = branch),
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
        .ok_or_else(|| tr!("未登記的主機：「{h}」", h = host))?;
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
    if worker.scratch {
        let _ = reply.send(Frame::error(scratch_no_branch()));
        return;
    }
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
    if worker.scratch {
        let _ = reply.send(Frame::error(scratch_no_branch()));
        return;
    }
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

    #[test]
    fn a_peer_cannot_pass_cli_args_or_borrow_a_local_directory() {
        let request: SpawnRequest = serde_json::from_value(serde_json::json!({
            "args": ["--dangerously-skip-permissions"],
            "inherit_from": "ses_local",
        }))
        .unwrap();
        for full_control in [false, true] {
            let mut spawn = request.clone();
            sanitize_peer_spawn(&mut spawn, full_control);
            assert_eq!(spawn.inherit_from, None);
            assert_eq!(spawn.args.is_empty(), !full_control);
        }
    }
    use ertangle_core::PermissionPolicy;

    #[test]
    fn reception_policy_needs_consent_and_caps_permission() {
        let mut cfg = CrossHostCfg::default();
        // Paired host, default deny: consent required, cap is the default (`auto`).
        assert_eq!(
            reception_policy(&cfg, "/srv/api", None, false),
            Ok((PermissionPolicy::Auto, true))
        );

        cfg.allow_spawn = true;
        // Allowlist still empty: consent required.
        assert_eq!(
            reception_policy(&cfg, "/srv/api", None, false),
            Ok((PermissionPolicy::Auto, true))
        );

        cfg.allow_projects = vec!["/srv/api".into()];
        // Paired + opted in + allowlisted: no prompt.
        assert_eq!(
            reception_policy(&cfg, "/srv/api", Some(PermissionPolicy::Auto), false),
            Ok((PermissionPolicy::Auto, false))
        );
        assert_eq!(
            reception_policy(&cfg, "/srv/api", Some(PermissionPolicy::Bypass), false)
                .unwrap_err()
                .0,
            "bypass_forbidden"
        );

        cfg.max_spawn_permission = Some(PermissionPolicy::Ask);
        assert_eq!(
            reception_policy(&cfg, "/srv/api", Some(PermissionPolicy::Auto), false),
            Ok((PermissionPolicy::Ask, false))
        );
        assert_eq!(
            reception_policy(&cfg, "/srv/api", None, false),
            Ok((PermissionPolicy::Ask, false))
        );
        // A non-allowlisted project always needs consent, even when spawning is enabled.
        assert_eq!(
            reception_policy(&cfg, "/srv/other", None, false),
            Ok((PermissionPolicy::Ask, true))
        );
    }

    #[test]
    fn reception_policy_never_asks_a_full_control_peer_but_still_caps() {
        let cfg = CrossHostCfg {
            max_spawn_permission: Some(PermissionPolicy::Ask),
            ..Default::default()
        };
        assert_eq!(
            reception_policy(&cfg, "/srv/api", Some(PermissionPolicy::Auto), true),
            Ok((PermissionPolicy::Ask, false))
        );
        assert_eq!(
            reception_policy(&cfg, "/srv/api", Some(PermissionPolicy::Bypass), true)
                .unwrap_err()
                .0,
            "bypass_forbidden"
        );
    }

    #[test]
    fn pair_codes_are_six_digits_and_compare_in_constant_time() {
        for _ in 0..64 {
            let code = generate_pair_code();
            assert_eq!(code.len(), 6, "{code}");
            assert!(code.chars().all(|c| c.is_ascii_digit()), "{code}");
        }
        assert!(ct_eq("123456", "123456"));
        assert!(!ct_eq("123456", "123457"));
        assert!(!ct_eq("123456", "12345"));
        assert!(!ct_eq("", "0"));
    }
}
