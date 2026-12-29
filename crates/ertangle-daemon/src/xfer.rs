//! Resumable cross-host `git bundle` transfer (T153).
//!
//! The sender builds a bundle of a committed branch (relative to what the receiver already has),
//! announces it (`Begin`), streams 1 MiB hashed chunks and asks the receiver to verify and import
//! it (`Finish`). The receiver stages chunks on disk, so after a reconnect it can report exactly
//! which chunks are missing and the sender resends only those. Everything travels as
//! [`WireMsg`] through the [`codec`](crate::xfer_codec::codec); this module never looks at bytes
//! on the wire, so the format can be replaced without touching the resume logic.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::config::{CrossHostCfg, HostCfg};
use crate::xfer_codec::{
    chunk_count, chunk_offset, decode, encode, expected_chunk_len, sha256_hex, Encoded, StreamHash,
    WireMsg, CHUNK_SIZE,
};
use crate::xhost::{audit_entry, clip_reason};
use crate::{lock, ClientTx, Shared};
use ertangle_core::{new_id, MsgKind, Target};
use ertangle_protocol::{Frame, Request};
use tr::tr;

/// Most receiver object ids offered to the sender as "bases" (bounds the reply size).
const MAX_BASES: usize = 200;
/// Sub-directory of the staging root holding outgoing bundles (never treated as a transfer).
const OUT_DIR: &str = "out";
/// How long the query made before a transfer starts may take; a caller is waiting for it.
const START_TIMEOUT: Duration = Duration::from_secs(5);
/// How long one request of a running transfer may take. Moving a 1 MiB chunk, or verifying and
/// importing the bundle, can outlast an ordinary request on a busy host or a slow network, and
/// giving up early only resends data the receiver is still working on. A dead link does not have
/// to wait this long: its heartbeat closes it, which fails the request at once.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// Receiver side: staging on disk
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Meta {
    total_size: u64,
    total_chunks: u32,
    sha256: String,
    branch: String,
}

/// Staging root: `<state dir>/xfer`.
pub(crate) fn staging_root(cfg: &CrossHostCfg) -> PathBuf {
    cfg.staging_dir()
}

fn valid_xfer_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn read_meta(dir: &Path) -> Option<Meta> {
    serde_json::from_slice(&fs::read(dir.join("meta.json")).ok()?).ok()
}

fn part_path(dir: &Path, seq: u32) -> PathBuf {
    dir.join(format!("{seq}.part"))
}

fn missing_chunks(dir: &Path, meta: &Meta) -> Vec<u32> {
    (0..meta.total_chunks)
        .filter(|s| !part_path(dir, *s).is_file())
        .collect()
}

/// Newest modification time among a staged transfer's files (its last sign of progress).
fn last_progress(dir: &Path) -> Option<SystemTime> {
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| e.metadata().ok()?.modified().ok())
        .max()
}

/// Bytes reserved by in-progress (not yet imported) transfers.
fn staged_total(root: &Path) -> u64 {
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("meta.json").is_file() && !e.path().join("done").is_file())
        .filter_map(|e| read_meta(&e.path()))
        .fold(0u64, |acc, m| acc.saturating_add(m.total_size))
}

/// Removes staged transfers (and outgoing bundles) without progress for `ttl`; returns how many.
pub(crate) fn purge_stale(root: &Path, ttl: Duration, now: SystemTime) -> usize {
    let mut removed = 0usize;
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let path = entry.path();
        let stale = |p: &Path| {
            last_progress(p)
                .or_else(|| fs::metadata(p).ok()?.modified().ok())
                .is_some_and(|t| now.duration_since(t).unwrap_or_default() >= ttl)
        };
        if path.file_name().is_some_and(|n| n == OUT_DIR) {
            for f in fs::read_dir(&path).into_iter().flatten().flatten() {
                let old = f
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .is_some_and(|t| now.duration_since(t).unwrap_or_default() >= ttl);
                if old && fs::remove_file(f.path()).is_ok() {
                    removed = removed.saturating_add(1);
                }
            }
        } else if path.is_dir() && stale(&path) && fs::remove_dir_all(&path).is_ok() {
            removed = removed.saturating_add(1);
        }
    }
    removed
}

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub(crate) fn valid_branch(branch: &str) -> bool {
    !branch.is_empty()
        && !branch.starts_with('-')
        && Command::new("git")
            .args(["check-ref-format", &format!("refs/heads/{branch}")])
            .output()
            .is_ok_and(|o| o.status.success())
}

fn rejected(reason: String, retry: bool) -> WireMsg {
    WireMsg::Rejected { reason, retry }
}

/// What the receiver answers and, for the TUI, an optional progress line.
pub(crate) struct RecvOutcome {
    pub(crate) reply: WireMsg,
    pub(crate) progress: Option<String>,
}

/// Receiver side of one transfer message for `project_root`. Enforces the allowlist first.
pub(crate) fn recv_step(
    cfg: &CrossHostCfg,
    project_root: &str,
    msg: WireMsg,
    now: SystemTime,
) -> RecvOutcome {
    let plain = |reply| RecvOutcome {
        reply,
        progress: None,
    };
    let root = staging_root(cfg);
    if let Err(e) = fs::create_dir_all(&root) {
        return plain(rejected(
            tr!("無法建立暫存目錄：{e}", e = e.to_string()),
            false,
        ));
    }
    purge_stale(
        &root,
        Duration::from_secs(cfg.staging_ttl_hours().saturating_mul(3600)),
        now,
    );
    match msg {
        WireMsg::Bases => plain(recv_bases(Path::new(project_root))),
        WireMsg::Begin {
            xfer_id,
            branch,
            total_size,
            total_chunks,
            sha256,
        } => plain(recv_begin(
            cfg,
            &root,
            &xfer_id,
            Meta {
                total_size,
                total_chunks,
                sha256,
                branch,
            },
        )),
        WireMsg::Chunk {
            xfer_id,
            seq,
            sha256,
            data,
        } => recv_chunk(&root, &xfer_id, seq, &sha256, &data),
        WireMsg::Finish { xfer_id } => plain(recv_finish(&root, &xfer_id, project_root)),
        other => plain(rejected(
            tr!("非預期的訊息：{m}", m = format!("{other:?}")),
            false,
        )),
    }
}

/// What the receiver should audit about an incoming transfer message, captured before it is consumed.
struct RecvAuditInfo {
    begin: Option<(String, u64, String, String)>,
    finish: bool,
}

fn recv_audit_prefix(msg: &WireMsg) -> RecvAuditInfo {
    match msg {
        WireMsg::Begin {
            xfer_id,
            branch,
            total_size,
            sha256,
            ..
        } => RecvAuditInfo {
            begin: Some((xfer_id.clone(), *total_size, sha256.clone(), branch.clone())),
            finish: false,
        },
        WireMsg::Finish { .. } => RecvAuditInfo {
            begin: None,
            finish: true,
        },
        _ => RecvAuditInfo {
            begin: None,
            finish: false,
        },
    }
}

/// Audit entry for the receiver's reply: transfer start/complete, or any rejection. Chunks and
/// base listings are not audited when they succeed (too noisy); sizes and hashes only.
fn recv_audit(
    origin_host: &str,
    project_root: &str,
    info: RecvAuditInfo,
    reply: &WireMsg,
) -> Option<ertangle_core::XHostAudit> {
    let mk = |op: &str, outcome: &str| audit_entry(op, outcome, origin_host, project_root, "");
    match reply {
        WireMsg::Rejected { reason, .. } => {
            let mut e = mk("xfer_recv_fail", "rejected");
            e.reason = Some(clip_reason(reason));
            if let Some((id, size, sha, branch)) = info.begin {
                e.id = Some(id);
                e.size = Some(size);
                e.sha256 = Some(sha);
                e.target = branch;
            }
            Some(e)
        }
        WireMsg::Done { .. } if info.finish => Some(mk("xfer_recv_complete", "ok")),
        _ => info.begin.map(|(id, size, sha, branch)| {
            let mut e = mk("xfer_recv_start", "ok");
            e.id = Some(id);
            e.size = Some(size);
            e.sha256 = Some(sha);
            e.target = branch;
            e
        }),
    }
}

fn recv_bases(repo: &Path) -> WireMsg {
    let mut shas: Vec<String> = git(repo, &["for-each-ref", "--format=%(objectname)"])
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    if let Ok(head) = git(repo, &["rev-parse", "HEAD"]) {
        shas.push(head);
    }
    shas.sort();
    shas.dedup();
    shas.truncate(MAX_BASES);
    WireMsg::BaseList { shas }
}

fn recv_begin(cfg: &CrossHostCfg, root: &Path, id: &str, meta: Meta) -> WireMsg {
    if !valid_xfer_id(id) || !valid_branch(&meta.branch) {
        return rejected(tr!("傳輸 ID 或分支名稱不合法"), false);
    }
    if meta.total_chunks != chunk_count(meta.total_size) {
        return rejected(tr!("區塊數與內容大小不符"), false);
    }
    if meta.total_size > cfg.max_transfer_bytes() {
        return rejected(
            tr!(
                "傳輸內容 {size} 位元組超過單一傳輸上限 {max}",
                size = meta.total_size,
                max = cfg.max_transfer_bytes()
            ),
            false,
        );
    }
    let dir = root.join(id);
    if dir.is_dir() {
        // Resume: the reservation already exists, so it is not counted against the cap again.
        let Some(old) = read_meta(&dir) else {
            return rejected(tr!("暫存資料毀損，請重新開始傳輸"), false);
        };
        if old != meta {
            return rejected(tr!("傳輸 ID 衝突：內容描述與先前不同"), false);
        }
        if let Ok(refname) = fs::read_to_string(dir.join("done")) {
            return WireMsg::Done { refname };
        }
        return WireMsg::Missing {
            missing: missing_chunks(&dir, &old),
        };
    }
    if staged_total(root).saturating_add(meta.total_size) > cfg.staging_cap_bytes() {
        return rejected(
            tr!(
                "接收端暫存容量不足 (上限 {cap} 位元組)",
                cap = cfg.staging_cap_bytes()
            ),
            false,
        );
    }
    let written = fs::create_dir_all(&dir)
        .map_err(|e| e.to_string())
        .and_then(|()| serde_json::to_vec(&meta).map_err(|e| e.to_string()))
        .and_then(|b| fs::write(dir.join("meta.json"), b).map_err(|e| e.to_string()));
    if let Err(e) = written {
        let _ = fs::remove_dir_all(&dir); // best-effort cleanup of a half-created reservation
        return rejected(tr!("無法建立暫存：{e}", e = e), false);
    }
    WireMsg::Missing {
        missing: (0..meta.total_chunks).collect(),
    }
}

fn recv_chunk(root: &Path, id: &str, seq: u32, sha256: &str, data: &[u8]) -> RecvOutcome {
    let plain = |reply| RecvOutcome {
        reply,
        progress: None,
    };
    let dir = root.join(id);
    let Some(meta) = valid_xfer_id(id).then(|| read_meta(&dir)).flatten() else {
        return plain(rejected(tr!("未知的傳輸 ID，請重新開始"), false));
    };
    if dir.join("done").is_file() {
        return plain(WireMsg::Missing {
            missing: Vec::new(),
        });
    }
    if seq >= meta.total_chunks || data.len() as u64 != expected_chunk_len(meta.total_size, seq) {
        return plain(rejected(
            tr!("區塊 {seq} 的序號或長度不合法", seq = seq),
            false,
        ));
    }
    if sha256_hex(data) != sha256 {
        return plain(rejected(tr!("區塊 {seq} 雜湊不符", seq = seq), true));
    }
    let tmp = dir.join(format!("{seq}.tmp"));
    let stored = fs::write(&tmp, data).and_then(|()| fs::rename(&tmp, part_path(&dir, seq)));
    if let Err(e) = stored {
        return plain(rejected(tr!("寫入區塊失敗：{e}", e = e.to_string()), true));
    }
    let missing = missing_chunks(&dir, &meta);
    let have = meta.total_chunks.saturating_sub(missing.len() as u32);
    RecvOutcome {
        progress: Some(tr!(
            "接收 {id}: {have}/{total} 塊",
            id = id,
            have = have,
            total = meta.total_chunks
        )),
        reply: WireMsg::Missing { missing },
    }
}

fn recv_finish(root: &Path, id: &str, project_root: &str) -> WireMsg {
    let dir = root.join(id);
    let Some(meta) = valid_xfer_id(id).then(|| read_meta(&dir)).flatten() else {
        return rejected(tr!("未知的傳輸 ID，請重新開始"), false);
    };
    if let Ok(refname) = fs::read_to_string(dir.join("done")) {
        return WireMsg::Done { refname };
    }
    let missing = missing_chunks(&dir, &meta);
    if !missing.is_empty() {
        return WireMsg::Missing { missing };
    }
    let bundle = dir.join("bundle");
    if let Err(e) = assemble(&dir, &meta, &bundle) {
        return rejected(e, false);
    }
    let refname = format!("refs/ertangle/xfer/{}", meta.branch);
    let repo = Path::new(project_root);
    let bundle_arg = bundle.to_string_lossy().to_string();
    let imported = git(repo, &["bundle", "verify", &bundle_arg]).and_then(|_| {
        git(
            repo,
            &[
                "fetch",
                "--quiet",
                &bundle_arg,
                &format!("+refs/heads/{0}:{refname}", meta.branch),
            ],
        )
    });
    // Chunks and the assembled bundle are no longer needed either way.
    for seq in 0..meta.total_chunks {
        let _ = fs::remove_file(part_path(&dir, seq)); // best-effort; the staging purge catches leftovers
    }
    let _ = fs::remove_file(&bundle); // best-effort, same reason
    match imported {
        Ok(_) => {
            if let Err(e) = fs::write(dir.join("done"), &refname) {
                return rejected(tr!("無法記錄完成狀態：{e}", e = e.to_string()), false);
            }
            WireMsg::Done { refname }
        }
        Err(e) => rejected(tr!("bundle 驗證或匯入失敗：{e}", e = e), false),
    }
}

/// Chunks listed in a mismatch log line.
const LOGGED_CHUNKS: u32 = 32;

/// `seq@offset+len:hash` of one chunk, comparable between the two ends of a transfer.
fn chunk_digest(seq: u32, data: &[u8]) -> String {
    let mut sha = sha256_hex(data);
    sha.truncate(12);
    format!("{seq}@{}+{}:{sha}", chunk_offset(seq), data.len())
}

/// The sender's bundle as it is now, for a transfer the receiver refused at `Finish`: a hash
/// that differs from the announced one means the file changed while it was being sent.
fn describe_bundle(path: &Path, announced: &str) -> String {
    let now = hash_file(path).unwrap_or_else(|e| e);
    format!("sender bundle now sha256 {now}, announced {announced}")
}

/// The first chunks of the sender's bundle, comparable with the receiver's log line.
fn bundle_digests(path: &Path, total_chunks: u32) -> String {
    let chunks: Vec<String> = (0..total_chunks.min(LOGGED_CHUNKS))
        .map(|seq| read_chunk(path, seq).map_or_else(|e| e, |d| chunk_digest(seq, &d)))
        .collect();
    chunks.join(" ")
}

/// Concatenates the chunks into `bundle` and verifies size and whole-content hash.
fn assemble(dir: &Path, meta: &Meta, bundle: &Path) -> Result<(), String> {
    let mut out = File::create(bundle).map_err(|e| e.to_string())?;
    let mut hash = StreamHash::default();
    let mut size: u64 = 0;
    let mut chunks = Vec::new();
    for seq in 0..meta.total_chunks {
        let data = fs::read(part_path(dir, seq)).map_err(|e| e.to_string())?;
        hash.update(&data);
        if seq < LOGGED_CHUNKS {
            chunks.push(chunk_digest(seq, &data));
        }
        size = size.saturating_add(data.len() as u64);
        out.write_all(&data).map_err(|e| e.to_string())?;
    }
    let actual = hash.finish_hex();
    if size != meta.total_size || actual != meta.sha256 {
        let _ = fs::remove_file(bundle); // best-effort; the bundle is invalid anyway
        let detail = format!(
            "size {size}/{}, sha256 {actual}, expected {}",
            meta.total_size, meta.sha256
        );
        tracing::warn!(
            "assembled transfer does not match: {detail}, chunks {}",
            chunks.join(" ")
        );
        return Err(format!(
            "{} [{detail}]",
            tr!("整體內容雜湊或大小不符，已拒絕")
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Sender side
// ---------------------------------------------------------------------------

/// Where a sent transfer stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SendStatus {
    Running,
    Failed(String),
    Done(String),
}

/// An outgoing transfer kept in memory (the bundle itself lives in the staging `out/` dir).
#[derive(Debug, Clone)]
pub(crate) struct SendState {
    pub(crate) host: String,
    /// Name of the project on the receiving host, which resolves it.
    pub(crate) project: String,
    pub(crate) branch: String,
    pub(crate) bundle: PathBuf,
    pub(crate) size: u64,
    pub(crate) total_chunks: u32,
    pub(crate) sha256: String,
    /// Chunks the receiver holds (taken from its report, so resends are never counted twice).
    pub(crate) have_chunks: u32,
    /// Chunks actually transmitted, including resends after bad chunks.
    pub(crate) sent_chunks: u32,
    pub(crate) attempts: u32,
    pub(crate) status: SendStatus,
    pub(crate) notify: Option<String>,
}

/// Why one transfer attempt ended.
enum Attempt {
    /// Transient (network, bad chunk): back off and try again.
    Retry(String),
    /// The receiver refused or local data is unusable: stop and report.
    Fatal(String),
}

/// Builds the bundle of `branch` relative to the receiver's `bases`; refuses without a common ancestor.
pub(crate) fn build_bundle(
    repo: &Path,
    branch: &str,
    bases: &[String],
    out: &Path,
) -> Result<(), String> {
    if !valid_branch(branch) {
        return Err(tr!("分支名稱不合法：{b}", b = branch));
    }
    let tip = format!("refs/heads/{branch}");
    git(
        repo,
        &["rev-parse", "--verify", &format!("{tip}^{{commit}}")],
    )
    .map_err(|_| tr!("找不到已提交的分支「{b}」 (只傳送已提交內容)", b = branch))?;
    let common: Vec<&String> = bases
        .iter()
        .filter(|s| s.chars().all(|c| c.is_ascii_hexdigit()) && !s.is_empty())
        .filter(|s| git(repo, &["merge-base", &tip, s]).is_ok())
        .collect();
    if common.is_empty() {
        return Err(tr!(
            "與接收端沒有共同祖先，無法自動打包缺少的 commit，已拒絕"
        ));
    }
    let out_arg = out.to_string_lossy().to_string();
    let mut args = vec!["bundle", "create", &out_arg, &tip, "--not"];
    args.extend(common.iter().map(|s| s.as_str()));
    git(repo, &args).map_err(|e| {
        if e.contains("empty bundle") {
            tr!("接收端已有全部 commit，沒有需要傳送的內容")
        } else {
            tr!("建立 bundle 失敗：{e}", e = e)
        }
    })?;
    Ok(())
}

/// SHA-256 of a whole file, streamed.
pub(crate) fn hash_file(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let mut hash = StreamHash::default();
    let mut buf = vec![0u8; CHUNK_SIZE];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        let Some(slice) = buf.get(..n).filter(|s| !s.is_empty()) else {
            break;
        };
        hash.update(slice);
    }
    Ok(hash.finish_hex())
}

fn read_chunk(path: &Path, seq: u32) -> Result<Vec<u8>, String> {
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let start = u64::from(seq).saturating_mul(CHUNK_SIZE as u64);
    f.seek(SeekFrom::Start(start)).map_err(|e| e.to_string())?;
    let mut data = Vec::new();
    f.take(CHUNK_SIZE as u64)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    Ok(data)
}

/// The project a relayed transfer names: a root path and/or a name the receiver resolves.
#[derive(Clone, Copy)]
pub(crate) struct ProjectRef<'a> {
    pub root: &'a str,
    pub name: Option<&'a str>,
}

impl Shared {
    pub(crate) fn xfer_broadcast(&self, text: String) {
        let frame = Frame::XferProgress { text };
        lock(&self.inner)
            .clients
            .retain(|c| c.send_bounded(frame.clone()));
    }

    /// Resolves a local project: an absolute directory, or a session project root's basename.
    fn local_project_root(&self, project: &str) -> Option<String> {
        if Path::new(project).is_absolute() && Path::new(project).is_dir() {
            return Some(project.trim_end_matches('/').to_string());
        }
        lock(&self.inner)
            .state
            .sessions
            .values()
            .map(|s| s.project_root().to_string())
            .find(|r| Path::new(r).file_name().is_some_and(|n| n == project))
    }

    /// One request/reply exchange with `host`; `Err` is transient (offline, timeout, bad reply).
    fn xfer_request(
        self: &Arc<Self>,
        host: &str,
        remote: &HostCfg,
        origin_host: &str,
        project: &str,
        msg: &WireMsg,
        timeout: Duration,
    ) -> Result<WireMsg, String> {
        let conn = self.host_link(host, remote);
        let Encoded { payload, blob } = encode(msg)?;
        let blob_len = match &blob {
            Some(b) => Some(u32::try_from(b.len()).map_err(|_| tr!("區塊過大"))?),
            None => None,
        };
        let (origin_host, project) = (origin_host.to_string(), project.to_string());
        let ack = conn.request_ack_blob(
            timeout,
            move |req_id| Request::XferRelay {
                origin_host,
                project_root: String::new(),
                project_name: Some(project),
                req_id,
                payload,
                blob_len,
            },
            blob,
        )?;
        decode(&ack.ok_or_else(|| tr!("對端未回傳內容"))?, None)
    }

    /// Local entry point: bundle `branch` of the local project and start sending it to
    /// `target` (`project@host`). Size and ancestry are checked before anything is transferred.
    pub(crate) fn xfer_start(
        self: &Arc<Self>,
        target: &str,
        branch: &str,
        notify: Option<String>,
    ) -> Result<String, String> {
        let cfg = self.xhost_config();
        let (project, host) = target
            .rsplit_once('@')
            .filter(|(p, h)| !p.is_empty() && !h.is_empty())
            .ok_or_else(|| tr!("目標格式應為 project@host：「{t}」", t = target))?;
        let remote = cfg.hosts.get(host).filter(|r| r.enabled).ok_or_else(|| {
            tr!(
                "未登記的主機：「{h}」 (請先以 ertangle hosts pair 配對)",
                h = host
            )
        })?;
        let local_root = self
            .local_project_root(project)
            .ok_or_else(|| tr!("找不到本機專案「{p}」", p = project))?;
        // The receiving host resolves the project by name.
        let remote_root = crate::xhost::basename(&local_root).to_string();
        let origin = cfg.cross_host.local_host_name();
        let refuse = |code: &str, msg: String| -> String {
            let mut e = audit_entry("xfer_start", "rejected", host, &local_root, branch);
            e.reason = Some(clip_reason(code));
            self.audit(e);
            msg
        };
        let bases = match self
            .xfer_request(
                host,
                remote,
                &origin,
                &remote_root,
                &WireMsg::Bases,
                START_TIMEOUT,
            )
            .map_err(|e| refuse(&e, e.clone()))?
        {
            WireMsg::BaseList { shas } => shas,
            WireMsg::Rejected { reason, .. } => {
                return Err(refuse(
                    &reason,
                    tr!("主機「{h}」拒絕：{r}", h = host, r = reason),
                ))
            }
            _ => return Err(refuse("bad_reply", tr!("對端回覆格式不符"))),
        };
        let id = new_id("xfer");
        let out_dir = staging_root(&cfg.cross_host).join(OUT_DIR);
        fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
        let bundle = out_dir.join(format!("{id}.bundle"));
        build_bundle(Path::new(&local_root), branch, &bases, &bundle)
            .map_err(|e| refuse(&e, e.clone()))?;
        let checked = fs::metadata(&bundle)
            .map_err(|e| e.to_string())
            .and_then(|m| {
                if m.len() > cfg.cross_host.max_transfer_bytes() {
                    Err(tr!(
                        "bundle {size} 位元組超過單一傳輸上限 {max}，未開始傳輸",
                        size = m.len(),
                        max = cfg.cross_host.max_transfer_bytes()
                    ))
                } else {
                    Ok(m.len())
                }
            })
            .and_then(|size| hash_file(&bundle).map(|h| (size, h)));
        let (size, sha256) = match checked {
            Ok(v) => v,
            Err(e) => {
                let _ = fs::remove_file(&bundle); // best-effort; refused before transfer
                return Err(refuse(&e, e.clone()));
            }
        };
        let mut started = audit_entry("xfer_start", "ok", host, &local_root, branch);
        started.size = Some(size);
        started.sha256 = Some(sha256.clone());
        started.id = Some(id.clone());
        self.audit(started);
        lock(&self.xhost).xfers.insert(
            id.clone(),
            SendState {
                host: host.to_string(),
                project: remote_root,
                branch: branch.to_string(),
                bundle,
                size,
                total_chunks: chunk_count(size),
                sha256,
                have_chunks: 0,
                sent_chunks: 0,
                attempts: 0,
                status: SendStatus::Running,
                notify,
            },
        );
        self.spawn_xfer_driver(&id);
        Ok(id)
    }

    /// Manual resume of a transfer that exhausted its automatic retries.
    pub(crate) fn xfer_resume(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let audit = {
            let mut rt = lock(&self.xhost);
            let st = rt
                .xfers
                .get_mut(id)
                .ok_or_else(|| tr!("未知的傳輸 ID: {id}", id = id))?;
            if !matches!(st.status, SendStatus::Failed(_)) {
                return Err(tr!("傳輸 {id} 並未處於失敗狀態", id = id));
            }
            if !st.bundle.is_file() {
                return Err(tr!("暫存的 bundle 已被清除，請重新開始傳輸"));
            }
            st.status = SendStatus::Running;
            st.attempts = 0;
            let mut e = audit_entry("xfer_resume", "ok", &st.host, &st.project, &st.branch);
            e.size = Some(st.size);
            e.sha256 = Some(st.sha256.clone());
            e.id = Some(id.to_string());
            e
        };
        self.audit(audit);
        self.spawn_xfer_driver(id);
        Ok(())
    }

    fn spawn_xfer_driver(self: &Arc<Self>, id: &str) {
        let shared = self.clone();
        let xfer_id = id.to_string();
        let spawned = std::thread::Builder::new()
            .name(format!("xfer-{id}"))
            .spawn(move || shared.drive_xfer(&xfer_id));
        if let Err(e) = spawned {
            self.finish_xfer(id, Err(e.to_string()));
        }
    }

    /// Runs attempts with exponential backoff until done, fatal, or out of retries.
    fn drive_xfer(self: &Arc<Self>, id: &str) {
        let cfg = self.xhost_config();
        let max = cfg.cross_host.xfer_retry_attempts();
        let timing = lock(&self.xhost).timing.unwrap_or_default();
        let mut delay = timing.backoff_base;
        for attempt in 1..=max {
            if let Some(st) = lock(&self.xhost).xfers.get_mut(id) {
                st.attempts = attempt;
            }
            match self.xfer_attempt(id) {
                Ok(refname) => return self.finish_xfer(id, Ok(refname)),
                Err(Attempt::Fatal(reason)) => return self.finish_xfer(id, Err(reason)),
                Err(Attempt::Retry(reason)) if attempt >= max => {
                    let why = tr!(
                        "自動重試 {n} 次後仍失敗，可手動接續：{r}",
                        n = max,
                        r = reason
                    );
                    return self.finish_xfer(id, Err(why));
                }
                Err(Attempt::Retry(_)) => {
                    std::thread::sleep(delay);
                    delay = crate::xhost_link::next_backoff(delay, false, &timing);
                }
            }
        }
    }

    fn finish_xfer(self: &Arc<Self>, id: &str, outcome: Result<String, String>) {
        let (notify, branch, host, mut entry) = {
            let mut rt = lock(&self.xhost);
            let Some(st) = rt.xfers.get_mut(id) else {
                return;
            };
            st.status = match &outcome {
                Ok(r) => SendStatus::Done(r.clone()),
                Err(e) => SendStatus::Failed(e.clone()),
            };
            if outcome.is_ok() {
                let _ = fs::remove_file(&st.bundle); // best-effort; the receiver has everything
            }
            let mut e = audit_entry("xfer_complete", "ok", &st.host, &st.project, &st.branch);
            e.size = Some(st.size);
            e.sha256 = Some(st.sha256.clone());
            e.id = Some(id.to_string());
            (st.notify.clone(), st.branch.clone(), st.host.clone(), e)
        };
        if let Err(reason) = &outcome {
            entry.op = "xfer_fail".into();
            entry.outcome = "failed".into();
            entry.reason = Some(clip_reason(reason));
        }
        self.audit(entry);
        // The progress line is for the human watching; the message goes into an agent's chat.
        let (shown, body) = match outcome {
            Ok(refname) => (
                tr!(
                    "跨主機傳輸完成 {id}: 分支 {branch} 已送達 {host} ({refname})",
                    id = id,
                    branch = branch,
                    host = host,
                    refname = refname
                ),
                format!("Cross-host transfer {id} done: branch {branch} delivered to {host} ({refname})"),
            ),
            Err(reason) => (
                tr!(
                    "跨主機傳輸失敗 {id}: 分支 {branch} → {host}: {reason} (可用 xfer_resume 接續)",
                    id = id,
                    branch = branch,
                    host = host,
                    reason = reason
                ),
                format!("Cross-host transfer {id} failed: branch {branch} → {host}: {reason} (resume with xfer_resume)"),
            ),
        };
        self.xfer_broadcast(shown);
        let to = notify.map_or(Target::Broadcast, Target::Direct);
        if let Err(e) = self.deliver_message_inner(
            Some(crate::xhost::XHOST_SYSTEM_SENDER.to_string()),
            to,
            MsgKind::Status,
            body,
            None,
            None,
            None,
        ) {
            tracing::warn!("傳輸狀態訊息送出失敗：{e}");
        }
    }

    /// One pass: (re)announce, send what the receiver is missing, finish.
    fn xfer_attempt(self: &Arc<Self>, id: &str) -> Result<String, Attempt> {
        let Some(st) = lock(&self.xhost).xfers.get(id).cloned() else {
            return Err(Attempt::Fatal(tr!("未知的傳輸 ID: {id}", id = id)));
        };
        let cfg = self.xhost_config();
        let remote = cfg
            .hosts
            .get(&st.host)
            .filter(|r| r.enabled)
            .ok_or_else(|| Attempt::Fatal(tr!("未登記的主機：「{h}」", h = st.host)))?;
        let origin = cfg.cross_host.local_host_name();
        let rq = |m: &WireMsg| {
            self.xfer_request(&st.host, remote, &origin, &st.project, m, TRANSFER_TIMEOUT)
                .map_err(Attempt::Retry)
        };
        let refused = |reason: String, retry: bool| {
            let why = tr!("主機「{h}」拒絕：{r}", h = st.host, r = reason);
            if retry {
                Attempt::Retry(why)
            } else {
                Attempt::Fatal(why)
            }
        };
        let missing = match rq(&WireMsg::Begin {
            xfer_id: id.to_string(),
            branch: st.branch.clone(),
            total_size: st.size,
            total_chunks: st.total_chunks,
            sha256: st.sha256.clone(),
        })? {
            WireMsg::Done { refname } => return Ok(refname),
            WireMsg::Missing { missing } => missing,
            WireMsg::Rejected { reason, retry } => return Err(refused(reason, retry)),
            _ => return Err(Attempt::Fatal(tr!("對端回覆格式不符"))),
        };
        self.xfer_progress(id, &st.host, st.total_chunks, &missing, false);
        let mut sent_this_attempt = 0u32;
        for seq in missing {
            let data = read_chunk(&st.bundle, seq).map_err(Attempt::Fatal)?;
            let reply = rq(&WireMsg::Chunk {
                xfer_id: id.to_string(),
                seq,
                sha256: sha256_hex(&data),
                data,
            })?;
            sent_this_attempt = sent_this_attempt.saturating_add(1);
            match reply {
                WireMsg::Missing { missing } => {
                    self.xfer_progress(id, &st.host, st.total_chunks, &missing, true);
                }
                WireMsg::Rejected { reason, retry } => return Err(refused(reason, retry)),
                _ => return Err(Attempt::Fatal(tr!("對端回覆格式不符"))),
            }
            if self.test_interrupt(&st.host, sent_this_attempt) {
                return Err(Attempt::Retry("interrupted".into()));
            }
        }
        match rq(&WireMsg::Finish {
            xfer_id: id.to_string(),
        })? {
            WireMsg::Done { refname } => Ok(refname),
            WireMsg::Missing { .. } => Err(Attempt::Retry(tr!("接收端仍有缺漏的區塊"))),
            WireMsg::Rejected { reason, retry } => {
                let local = describe_bundle(&st.bundle, &st.sha256);
                tracing::warn!(
                    "transfer {id} refused at finish: {local}, chunks {}",
                    bundle_digests(&st.bundle, st.total_chunks)
                );
                Err(refused(format!("{reason} [{local}]"), retry))
            }
            _ => Err(Attempt::Fatal(tr!("對端回覆格式不符"))),
        }
    }

    /// Updates counters from the receiver's missing list and pushes a progress line to the TUI.
    fn xfer_progress(&self, id: &str, host: &str, total: u32, missing: &[u32], sent_one: bool) {
        let have = total.saturating_sub(missing.len() as u32);
        if let Some(st) = lock(&self.xhost).xfers.get_mut(id) {
            st.have_chunks = have;
            if sent_one {
                st.sent_chunks = st.sent_chunks.saturating_add(1);
            }
        }
        self.xfer_broadcast(tr!(
            "傳輸 {id} → {host}: {have}/{total} 塊",
            id = id,
            host = host,
            have = have,
            total = total
        ));
    }

    #[cfg(test)]
    fn test_interrupt(&self, host: &str, sent: u32) -> bool {
        let limit = lock(&self.xhost).xfer_interrupt_after;
        if limit.is_some_and(|n| sent >= n) {
            lock(&self.xhost).xfer_interrupt_after = None;
            if let Some(c) = self.xhost_conn_for_test(host) {
                c.kill_for_test();
            }
            return true;
        }
        false
    }

    #[cfg(not(test))]
    fn test_interrupt(&self, _host: &str, _sent: u32) -> bool {
        false
    }

    /// Receiver side of [`Request::XferRelay`].
    pub(crate) fn handle_xfer_relay(
        self: &Arc<Self>,
        reply: &ClientTx,
        origin_host: &str,
        project: ProjectRef<'_>,
        req_id: String,
        payload: &str,
        blob: Option<Vec<u8>>,
    ) {
        let ProjectRef {
            root: project_root,
            name: project_name,
        } = project;
        let cfg = self.xhost_config();
        let guard = lock(&self.xhost).xfer_lock.clone();
        let audit;
        #[cfg(test)]
        if blob.is_some() {
            lock(&self.xhost).xfer_blob_frames += 1;
        }
        let verified = self.relay_origin(reply, origin_host);
        let origin_host = verified
            .as_ref()
            .map_or(origin_host, String::as_str)
            .to_string();
        let origin_host = origin_host.as_str();
        let outcome = match verified {
            Err((code, msg)) => {
                let mut e =
                    audit_entry("xfer_recv_fail", "rejected", origin_host, project_root, "");
                e.reason = Some(code.to_string());
                audit = Some(e);
                RecvOutcome {
                    reply: rejected(msg, false),
                    progress: None,
                }
            }
            Ok(_) => {
                match crate::xhost::resolve_peer_project_no_ask(self, project_root, project_name)
                    .and_then(|(root, _)| {
                        decode(payload, blob)
                            .map(|msg| (root, msg))
                            .map_err(|e| ("bad_message", e))
                    }) {
                    Ok((project_root, msg)) => {
                        let pre = recv_audit_prefix(&msg);
                        let _serial = lock(&guard);
                        let out = recv_step(&cfg.cross_host, &project_root, msg, SystemTime::now());
                        audit = recv_audit(origin_host, &project_root, pre, &out.reply);
                        out
                    }
                    Err((code, e)) => {
                        let mut entry = audit_entry(
                            "xfer_recv_fail",
                            "rejected",
                            origin_host,
                            project_root,
                            "",
                        );
                        entry.reason = Some(code.to_string());
                        audit = Some(entry);
                        RecvOutcome {
                            reply: rejected(e, false),
                            progress: None,
                        }
                    }
                }
            }
        };
        if let Some(e) = audit {
            self.audit(e);
        }
        if let Some(text) = outcome.progress {
            self.xfer_broadcast(text);
        }
        let ack = match encode(&outcome.reply) {
            Ok(e) => Frame::relay_ack(req_id, true, Some(e.payload)),
            Err(e) => Frame::relay_ack(req_id, false, Some(e)),
        };
        let _ = reply.send(ack); // the peer may have disconnected already
    }

    pub(crate) fn handle_xfer_start(
        self: &Arc<Self>,
        reply: &ClientTx,
        target: &str,
        branch: &str,
        from: Option<String>,
    ) {
        let frame = match self.xfer_start(target, branch, from) {
            Ok(id) => Frame::ok_note(tr!("已開始傳輸 {id}", id = id)),
            Err(e) => Frame::error(e),
        };
        let _ = reply.send(frame); // client may have gone away
    }

    pub(crate) fn handle_xfer_resume(self: &Arc<Self>, reply: &ClientTx, id: &str) {
        let frame = match self.xfer_resume(id) {
            Ok(()) => Frame::ok_note(tr!("已接續傳輸 {id}", id = id)),
            Err(e) => Frame::error(e),
        };
        let _ = reply.send(frame); // client may have gone away
    }

    #[cfg(test)]
    pub(crate) fn xfer_cfg_for_test(&self) -> CrossHostCfg {
        self.xhost_config().cross_host
    }

    /// Test/observability accessor for an outgoing transfer.
    #[cfg(test)]
    pub(crate) fn xfer_state_for_test(&self, id: &str) -> Option<SendState> {
        lock(&self.xhost).xfers.get(id).cloned()
    }
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;

    #[test]
    fn a_mismatched_assembly_names_both_hashes_and_sizes() {
        let dir = ertangle_test_support::temp_dir("ertangle-xfer-assemble");
        fs::write(part_path(&dir, 0), b"abc").unwrap();
        let meta = Meta {
            total_size: 3,
            total_chunks: 1,
            sha256: sha256_hex(b"abd"),
            branch: "b".into(),
        };
        let bundle = dir.join("bundle");
        let err = assemble(&dir, &meta, &bundle).unwrap_err();
        for part in ["size 3/3", &sha256_hex(b"abc"), &meta.sha256] {
            assert!(err.contains(part), "{err} lacks {part}");
        }
        assert!(!bundle.exists());
    }

    #[test]
    fn a_refused_bundle_is_rehashed_on_the_sender() {
        let path = ertangle_test_support::temp_dir("ertangle-xfer-describe").join("bundle");
        fs::write(&path, b"changed").unwrap();
        let text = describe_bundle(&path, "announced");
        for part in [&sha256_hex(b"changed"), "announced"] {
            assert!(text.contains(part), "{text} lacks {part}");
        }
        assert_eq!(bundle_digests(&path, 1), chunk_digest(0, b"changed"));
    }
}
