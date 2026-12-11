//! Cross-host addressing (`project@host:target`), project mapping and receive allowlist (T151).
//!
//! Pure resolution helpers only: nothing here is wired into bus routing yet, so single-daemon
//! behavior is unchanged. Defaults deny everything; the root-commit hash is a hint, never applied.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use crate::config::{Config, CrossHostCfg, RemoteHostCfg};
use crate::xhost_pool::{HostConn, OnDown, Timing};
use crate::{lock, ClientTx, Shared};
use ertangle_core::{new_id, now_millis, MsgId, MsgKind, SessionId, Target};
use ertangle_core::{BusMessage, Event, XHostAudit};
use ertangle_protocol::{Frame, Request};
use tr::tr;

/// `Hello.client` value that marks a relay-only connection (may send nothing but `BusRelay`).
pub(crate) const RELAY_CLIENT: &str = "xhost-relay";

/// A parsed `project@host:target` address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrossAddr {
    pub project: String,
    pub host: String,
    pub target: String,
}

/// Why a cross-host address or project could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XHostError {
    Malformed(String),
    UnknownHost(String),
    NoMapping {
        project: String,
        host: String,
    },
    NotAllowlisted(String),
    NoAllowlistedMatch {
        name: String,
        candidates: Vec<String>,
    },
    AmbiguousProjectName {
        name: String,
        candidates: Vec<String>,
    },
}

fn format_allowlist_candidates(candidates: &[String]) -> String {
    candidates
        .iter()
        .map(|p| format!("{} ({})", basename(p), norm(p)))
        .collect::<Vec<_>>()
        .join(", ")
}

impl std::fmt::Display for XHostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed(a) => write!(
                f,
                "{}",
                tr!(
                    "跨主機位址格式錯誤：「{a}」 (應為 project@host:target)",
                    a = a
                )
            ),
            Self::UnknownHost(h) => write!(
                f,
                "{}",
                tr!("未登記的主機：「{h}」 (請先於 :remotes 登記)", h = h)
            ),
            Self::NoMapping { project, host } => write!(
                f,
                "{}",
                tr!(
                    "專案「{p}」未設定主機「{h}」的對應路徑 (請於發送端 config.toml 設定 [cross_host.project_map]，或於接收端將專案加入 [cross_host].allow_projects)",
                    p = project,
                    h = host
                )
            ),
            Self::NotAllowlisted(p) => write!(
                f,
                "{}",
                tr!(
                    "專案「{p}」未開放接收跨主機訊息 (請於接收端 config.toml 設定 [cross_host].allow_projects)",
                    p = p
                )
            ),
            Self::NoAllowlistedMatch { name, candidates } => {
                if candidates.is_empty() {
                    write!(
                        f,
                        "{}",
                        tr!("接收端未開放任何專案，請於接收端 config.toml 設定 [cross_host].allow_projects")
                    )
                } else {
                    let list = format_allowlist_candidates(candidates);
                    write!(
                        f,
                        "{}",
                        tr!(
                            "接收端找不到符合「{name}」的開放專案；已開放專案：{list}。請指定上述專案名稱，或於發送端 config.toml 設定 [cross_host.project_map]",
                            name = name,
                            list = list
                        )
                    )
                }
            }
            Self::AmbiguousProjectName { name, candidates } => {
                let list = format_allowlist_candidates(candidates);
                if name.is_empty() {
                    write!(
                        f,
                        "{}",
                        tr!(
                            "未指定專案名稱，且接收端開放了多個專案：{list}。請改用 project@host 指定專案，或於發送端 config.toml 設定 [cross_host.project_map]",
                            list = list
                        )
                    )
                } else {
                    write!(
                        f,
                        "{}",
                        tr!(
                            "專案名稱「{name}」在接收端對應到多個開放專案：{list}。請於發送端 config.toml 的 [cross_host.project_map] 設定明確路徑",
                            name = name,
                            list = list
                        )
                    )
                }
            }
        }
    }
}

impl std::error::Error for XHostError {}

/// Parses `project@host:target`. Returns `Ok(None)` when the head (before the first `:`) has no
/// `@`, i.e. the address is an ordinary local one and must be routed as before. Hosts must be
/// registered in `remotes`.
pub fn parse_cross_addr(
    input: &str,
    remotes: &BTreeMap<String, RemoteHostCfg>,
) -> Result<Option<CrossAddr>, XHostError> {
    let Some((head, target)) = input.split_once(':') else {
        return Ok(None);
    };
    let Some((project, host)) = head.rsplit_once('@') else {
        return Ok(None);
    };
    let (project, host, target) = (project.trim(), host.trim(), target.trim());
    if project.is_empty() || host.is_empty() || target.is_empty() {
        return Err(XHostError::Malformed(input.to_string()));
    }
    if !remotes.contains_key(host) {
        return Err(XHostError::UnknownHost(host.to_string()));
    }
    Ok(Some(CrossAddr {
        project: project.to_string(),
        host: host.to_string(),
        target: target.to_string(),
    }))
}

pub(crate) fn norm(p: &str) -> &str {
    let t = p.trim_end_matches('/');
    if t.is_empty() {
        p
    } else {
        t
    }
}

pub(crate) fn basename(p: &str) -> &str {
    norm(p).rsplit('/').next().unwrap_or(p)
}

impl CrossHostCfg {
    /// Receive side: whether `project_root` is listed in `allow_projects` (default deny).
    pub fn is_allowed(&self, project_root: &str) -> bool {
        let want = norm(project_root);
        self.allow_projects.iter().any(|p| norm(p) == want)
    }

    /// Receive side check returning a typed error.
    pub fn check_receive(&self, project_root: &str) -> Result<(), XHostError> {
        if self.is_allowed(project_root) {
            Ok(())
        } else {
            Err(XHostError::NotAllowlisted(project_root.to_string()))
        }
    }

    /// Receive side: resolves an unresolved project name (or empty string for `@host`) against
    /// `allow_projects` by unique basename match. Never widens beyond `allow_projects`.
    pub fn resolve_by_name(&self, name: &str) -> Result<String, XHostError> {
        let candidates: Vec<String> = self
            .allow_projects
            .iter()
            .map(|p| norm(p).to_string())
            .collect();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return match candidates.len() {
                0 => Err(XHostError::NoAllowlistedMatch {
                    name: String::new(),
                    candidates,
                }),
                1 => Ok(candidates.into_iter().next().unwrap_or_default()),
                _ => Err(XHostError::AmbiguousProjectName {
                    name: String::new(),
                    candidates,
                }),
            };
        }
        let target = basename(trimmed);
        let matches: Vec<String> = candidates
            .iter()
            .filter(|p| basename(p) == target)
            .cloned()
            .collect();
        match matches.len() {
            1 => Ok(matches.into_iter().next().unwrap_or_default()),
            0 => Err(XHostError::NoAllowlistedMatch {
                name: target.to_string(),
                candidates,
            }),
            _ => Err(XHostError::AmbiguousProjectName {
                name: target.to_string(),
                candidates: matches,
            }),
        }
    }

    /// Send side: the project path on `host` for a local project (matched by root path or
    /// basename). Missing mapping is an error; nothing is guessed.
    pub fn remote_path(&self, local_project: &str, host: &str) -> Result<&str, XHostError> {
        let key_match = |k: &str| norm(k) == norm(local_project) || k == basename(local_project);
        self.project_map
            .iter()
            .filter(|(k, _)| key_match(k))
            .find_map(|(_, hosts)| hosts.get(host))
            .map(String::as_str)
            .ok_or_else(|| XHostError::NoMapping {
                project: local_project.to_string(),
                host: host.to_string(),
            })
    }
}

impl Config {
    /// Maps a parsed address to the project path on the destination host using `[cross_host]`.
    pub fn resolve_cross_project(&self, addr: &CrossAddr) -> Result<String, XHostError> {
        if !self.remotes.contains_key(&addr.host) {
            return Err(XHostError::UnknownHost(addr.host.clone()));
        }
        self.cross_host
            .remote_path(&addr.project, &addr.host)
            .map(str::to_string)
    }
}

/// Hash of the repository's first root commit, used only as a "possibly the same project" hint.
pub fn root_commit_hash(repo: &Path) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-list", "--max-parents=0", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .min()
        .map(str::to_string)
}

/// Hint only: both sides report the same root commit. Callers must never auto-apply a mapping
/// from this; the user maps projects explicitly.
pub fn root_commit_hint(local: Option<&str>, remote: Option<&str>) -> bool {
    matches!((local, remote), (Some(a), Some(b)) if !a.is_empty() && a == b)
}

// ---------------------------------------------------------------------------
// Message forwarding (T152)
// ---------------------------------------------------------------------------

/// Sender name of the synthetic message that fails an in-flight cross-host `ask` (T152b).
pub const XHOST_SYSTEM_SENDER: &str = "xhost";
/// How many failed asks are remembered so a late `BusWait` still learns why it will never be answered.
const FAILED_ASK_MEMORY: usize = 256;
/// Pending asks older than this can no longer be waited on (matches the maximum wait).
const PENDING_ASK_TTL_MS: u64 = 10 * 60 * 1000;
/// How many message-id -> hop entries the receiver remembers (for reply hop counting).
const HOP_MEMORY: usize = 2048;

/// Longest reason text kept in an audit entry.
const AUDIT_REASON_MAX: usize = 200;

/// Builds an audit entry with the identifying fields set; callers fill in the optional ones.
pub(crate) fn audit_entry(
    op: &str,
    outcome: &str,
    host: &str,
    project: &str,
    target: &str,
) -> XHostAudit {
    XHostAudit {
        op: op.to_string(),
        host: host.to_string(),
        project: project.to_string(),
        target: target.to_string(),
        outcome: outcome.to_string(),
        reason: None,
        size: None,
        sha256: None,
        id: None,
    }
}

/// Bounds a free-form reason so a hostile peer cannot bloat the log.
pub(crate) fn clip_reason(reason: &str) -> String {
    reason.chars().take(AUDIT_REASON_MAX).collect()
}

/// Audit entry for one message: size and hash only, never the body.
fn msg_audit(
    op: &str,
    outcome: &str,
    (host, project, target): (&str, &str, &str),
    body: &str,
    id: Option<&str>,
    reason: Option<&str>,
) -> XHostAudit {
    XHostAudit {
        size: Some(body.len() as u64),
        sha256: Some(crate::xfer_codec::sha256_hex(body.as_bytes())),
        id: id.map(str::to_string),
        reason: reason.map(clip_reason),
        ..audit_entry(op, outcome, host, project, target)
    }
}

/// Sliding one-minute window counter per key (remote host name).
#[derive(Default)]
pub(crate) struct RateLimiter {
    stamps: HashMap<String, VecDeque<u64>>,
}

impl RateLimiter {
    /// Records one event for `key`; `false` when `limit` events already happened in the last minute.
    pub(crate) fn allow(&mut self, key: &str, limit: u32, now_ms: u64) -> bool {
        let q = self.stamps.entry(key.to_string()).or_default();
        while q
            .front()
            .is_some_and(|t| now_ms.saturating_sub(*t) >= 60_000)
        {
            q.pop_front();
        }
        if q.len() >= limit as usize {
            return false;
        }
        q.push_back(now_ms);
        true
    }
}

/// Mutable cross-host state kept in `Shared`.
#[derive(Default)]
pub(crate) struct Runtime {
    /// This daemon's Noise static key, once loaded (T163).
    pub(crate) noise_key: Option<std::sync::Arc<crate::noise::StaticKey>>,
    /// Test hook: use this config instead of reading the global `config.toml`.
    pub(crate) cfg_override: Option<Config>,
    /// Live connections and last-seen times of paired hosts (T165).
    pub(crate) peers: crate::xhost_peers::PeerRegistry,
    /// Paired Web devices and unused pairing links (T176).
    pub(crate) web: crate::web_devices::WebDevices,
    send_rl: RateLimiter,
    recv_rl: RateLimiter,
    hops: HashMap<String, u32>,
    hop_order: VecDeque<String>,
    /// One managed long-lived connection per remote host (T152b).
    pub(crate) pool: HashMap<String, Arc<HostConn>>,
    /// Inbound peer connections requests can be sent back over, oldest first (T181).
    pub(crate) routes: Vec<Arc<crate::xhost_reverse::ReverseRoute>>,
    /// Test hook: connection timing override.
    pub(crate) timing: Option<Timing>,
    /// Asks sent to a host whose reply has not arrived: question id -> (host, sent at ms).
    pending_asks: HashMap<String, (String, u64)>,
    /// Asks failed by a disconnect: question id -> reason (bounded by `FAILED_ASK_MEMORY`).
    failed_asks: HashMap<String, String>,
    failed_order: VecDeque<String>,
    /// Outgoing bundle transfers by id (T153).
    pub(crate) xfers: HashMap<String, crate::xfer::SendState>,
    /// Serializes receiver-side staging operations (T153).
    pub(crate) xfer_lock: Arc<std::sync::Mutex<()>>,
    /// Test hook: drop the connection after this many chunks of an attempt, once.
    #[cfg(test)]
    pub(crate) xfer_interrupt_after: Option<u32>,
    /// Test hook: behave like a peer without `xfer-bin` (always send JSON+base64 chunks).
    #[cfg(test)]
    pub(crate) xfer_force_json: bool,
    /// Test counter: binary chunk frames accepted by the receiver side.
    #[cfg(test)]
    pub(crate) xfer_blob_frames: u32,
    /// Cross-host workers spawned by this daemon: remote session id -> metadata (T154).
    pub(crate) remote_workers: HashMap<String, crate::xhost_spawn::RemoteWorker>,
    /// Receiver side: session id -> host that spawned it over the relay (may kill it).
    pub(crate) relay_origins: HashMap<String, String>,
    /// Where `remote_workers` and `relay_origins` are saved (`None`: memory only).
    pub(crate) workers_path: Option<std::path::PathBuf>,
    /// Pending pairing requests on this (receiver) daemon: pair id -> state (T161).
    pub(crate) pairs: HashMap<String, crate::xhost_spawn::PairState>,
    /// The one unauthenticated PAKE pairing awaiting confirmation on this daemon (T162).
    pub(crate) pending_pake: Option<crate::xhost_pake::PendingPake>,
    /// Recent `PairInit` times per source IP, for rate limiting (T162).
    pub(crate) pair_inits: HashMap<std::net::IpAddr, Vec<u64>>,
    /// Pairings this daemon initiated that await the user's code: pair id -> session (T162).
    pub(crate) client_pakes: HashMap<String, crate::xhost_pake::ClientPake>,
    /// Test hook: overrides "now" (milliseconds since the epoch) for pairing TTL checks (T161).
    pub(crate) clock_ms: Option<u64>,
    /// Optional override for the config file read/written by `[cross_host]` edits (used in tests).
    pub(crate) config_path: Option<std::path::PathBuf>,
}

impl Runtime {
    #[cfg(test)]
    pub(crate) fn remember_hops_for_test(&mut self, id: &str, hops: u32) {
        self.remember_hops(id, hops);
    }

    fn remember_hops(&mut self, id: &str, hops: u32) {
        if self.hops.insert(id.to_string(), hops).is_none() {
            self.hop_order.push_back(id.to_string());
        }
        while self.hop_order.len() > HOP_MEMORY {
            if let Some(old) = self.hop_order.pop_front() {
                self.hops.remove(&old);
            }
        }
    }
}

/// Everything a relay needs besides the connection.
pub(crate) struct RelayMsg {
    pub(crate) origin_host: String,
    pub(crate) from: String,
    pub(crate) project_root: String,
    pub(crate) project_name: Option<String>,
    pub(crate) to: Target,
    pub(crate) kind: MsgKind,
    pub(crate) body: String,
    pub(crate) id: MsgId,
    pub(crate) reply_to: Option<MsgId>,
    pub(crate) hops: u32,
    /// Present on multiplexed connections: answer with `Frame::RelayAck` carrying this id.
    pub(crate) req_id: Option<String>,
}

/// Detects an old receiver that rejected an empty `project_root` because it does not understand `project_name`.
pub(crate) fn is_old_receiver_rejection(err: &str) -> bool {
    err.contains("''") && err.contains("allow_projects")
}

/// Resolves the target project root on the receiver: explicit `project_root` passes through to
/// `check_receive`; an empty `project_root` with `project_name` resolves against `allow_projects`.
pub(crate) fn resolve_receive_project(
    cfg: &CrossHostCfg,
    project_root: &str,
    project_name: Option<&str>,
) -> std::result::Result<(String, Option<&'static str>), (&'static str, String)> {
    if !project_root.is_empty() {
        return Ok((project_root.to_string(), None));
    }
    let Some(name) = project_name else {
        return Ok((String::new(), None));
    };
    match cfg.resolve_by_name(name) {
        Ok(resolved) => Ok((resolved, Some("resolved_by_name"))),
        Err(e @ XHostError::NoAllowlistedMatch { .. }) => {
            Err(("no_allowlisted_match", e.to_string()))
        }
        Err(e @ XHostError::AmbiguousProjectName { .. }) => Err(("ambiguous_name", e.to_string())),
        Err(e) => Err(("allowlist", e.to_string())),
    }
}

/// The `[remotes]` name under which `host` can be reached: its own name, or the entry pinned
/// to the same key as the paired host calling itself `host`.
fn remote_name_for(cfg: &Config, host: &str) -> Option<String> {
    if cfg.remotes.contains_key(host) {
        return Some(host.to_string());
    }
    let key = cfg.cross_host.peers.get(host)?.public_key.as_deref()?;
    cfg.remotes
        .iter()
        .find(|(_, r)| r.public_key.as_deref() == Some(key))
        .map(|(name, _)| name.clone())
}

/// [`resolve_receive_project`] for a full-control peer, which could reach any project here over
/// remote control anyway: a name also matches a project this daemon merely knows about.
fn resolve_full_control_project(
    shared: &Shared,
    cfg: &CrossHostCfg,
    project_root: &str,
    project_name: Option<&str>,
) -> std::result::Result<(String, Option<&'static str>), (&'static str, String)> {
    let err = match resolve_receive_project(cfg, project_root, project_name) {
        Ok(found) => return Ok(found),
        Err(err) => err,
    };
    let want = basename(project_name.unwrap_or_default()).to_lowercase();
    let mut matches = crate::xhost_spawn::known_project_roots(shared)
        .into_iter()
        .filter(|root| basename(root).to_lowercase() == want);
    match (matches.next(), matches.next()) {
        (Some(root), None) => Ok((root, Some("resolved_known_project"))),
        _ => Err(err),
    }
}

/// Synthetic message delivered to a waiter whose cross-host ask was failed by a disconnect.
fn ask_failure_message(session: &str, reply_to: &str, reason: &str) -> BusMessage {
    BusMessage {
        id: new_id("msg"),
        from: XHOST_SYSTEM_SENDER.to_string(),
        to: Target::Direct(session.to_string()),
        kind: MsgKind::Status,
        body: reason.to_string(),
        reply_to: Some(reply_to.to_string()),
        ts: now_millis(),
        project_root: None,
    }
}

/// Address-style label of a bus target (`session`, `#channel`, `*`).
pub(crate) fn cross_target_label(to: &Target) -> String {
    match to {
        Target::Direct(s) => s.clone(),
        Target::Channel(c) => format!("#{c}"),
        Target::Broadcast => "*".to_string(),
    }
}

/// Returns the cross-host address when `project` (from `parse_scoped`) names a registered remote.
pub(crate) fn cross_addr_for(
    project: Option<&str>,
    to: &Target,
    remotes: &BTreeMap<String, RemoteHostCfg>,
) -> Option<Result<CrossAddr, XHostError>> {
    let project = project?;
    if !project.contains('@') {
        return None;
    }
    let target = cross_target_label(to);
    match parse_cross_addr(&format!("{project}:{target}"), remotes) {
        Ok(Some(a)) => Some(Ok(a)),
        Ok(None) => None,
        Err(e) => Some(Err(e)),
    }
}

impl Shared {
    /// Path of the global config file this daemon reads and writes (`[cross_host]` is global-only).
    pub(crate) fn xhost_config_path(&self) -> std::path::PathBuf {
        lock(&self.xhost)
            .config_path
            .clone()
            .unwrap_or_else(|| crate::config_dir().join("config.toml"))
    }

    pub(crate) fn xhost_config(&self) -> Config {
        if let Some(c) = lock(&self.xhost).cfg_override.clone() {
            return c;
        }
        Config::load_file(&self.xhost_config_path())
    }

    /// Whether `project` + `to` is a cross-host address (so the caller routes it via [`Self::send_cross`]).
    pub(crate) fn is_cross_send(&self, project: Option<&str>, to: &Target) -> bool {
        project.is_some_and(|p| p.contains('@'))
            && cross_addr_for(project, to, &self.xhost_config().remotes).is_some()
    }

    /// Turns a `label@host` recipient (the form remote senders are displayed in) into the
    /// cross-host address `<sender's project>@host` + `label`, so a received message can be
    /// answered by its `from` value. `None` when `to` is not of that form, names a local session,
    /// the host is not in `[remotes]`, or the sender is not a session.
    pub(crate) fn reply_route(&self, from: Option<&str>, to: &Target) -> Option<(String, Target)> {
        let Target::Direct(addr) = to else {
            return None;
        };
        if let Some(route) = from.and_then(|f| self.remote_parent_route(f, addr)) {
            return Some(route);
        }
        if let Some(route) = self.remote_worker_route(from, addr) {
            return Some(route);
        }
        let (label, host) = addr.rsplit_once('@')?;
        if label.is_empty() {
            return None;
        }
        let host = remote_name_for(&self.xhost_config(), host)?;
        let inner = lock(&self.inner);
        if inner.state.resolve_session_id(addr).is_some() {
            return None;
        }
        let sender = inner.state.resolve_session_id(from?)?;
        let root = inner.state.sessions.get(&sender)?.project_root();
        Some((format!("{root}@{host}"), Target::Direct(label.to_string())))
    }

    /// The route to the spawner on another host, when `addr` names it: `parent`, its session id,
    /// or `label@host`. The project is the spawner's own, as the sender's may not exist there.
    fn remote_parent_route(&self, from: &str, addr: &str) -> Option<(String, Target)> {
        let (sender, parent) = {
            let inner = lock(&self.inner);
            let sender = inner.state.resolve_session_id(from)?;
            let parent = inner.state.sessions.get(&sender)?.remote_parent.clone()?;
            if inner.state.resolve_session_id(addr).is_some() {
                return None;
            }
            (sender, parent)
        };
        // Follows a renamed host, which the session's own record does not.
        let origin = lock(&self.xhost)
            .relay_origins
            .get(&sender)
            .cloned()
            .unwrap_or_else(|| parent.host.clone());
        let named = addr.rsplit_once('@').is_some_and(|(who, host)| {
            (who == parent.label || who == parent.session)
                && (host == parent.host || host == origin)
        });
        if !(named || addr == "parent" || addr == parent.session) {
            return None;
        }
        let host = remote_name_for(&self.xhost_config(), &origin).unwrap_or(origin);
        let project = Some(parent.project.as_str())
            .filter(|p| !p.is_empty())
            .unwrap_or("parent");
        Some((format!("{project}@{host}"), Target::Direct(parent.session)))
    }

    /// The route to a worker spawned on another host, when `addr` is its session id, label or
    /// `label@host`. A local session of that name wins; the sender's own workers win a tie.
    fn remote_worker_route(&self, from: Option<&str>, addr: &str) -> Option<(String, Target)> {
        let cfg = self.xhost_config();
        let (name, host) = match addr.rsplit_once('@') {
            Some((name, host)) => (name, Some(host)),
            None => (addr, None),
        };
        let sender = {
            let inner = lock(&self.inner);
            if inner.state.resolve_session_id(addr).is_some() {
                return None;
            }
            from.and_then(|f| inner.state.resolve_session_id(f))
        };
        let mut found: Vec<_> = lock(&self.xhost)
            .remote_workers
            .values()
            .filter(|w| w.session_id == name || w.label == name)
            .filter(|w| {
                host.is_none_or(|h| {
                    h == w.host || remote_name_for(&cfg, h).as_ref() == Some(&w.host)
                })
            })
            .cloned()
            .collect();
        if found.iter().any(|w| w.parent == sender) {
            found.retain(|w| w.parent == sender);
        }
        let [worker] = found.as_slice() else {
            return None;
        };
        // The receiver finds the worker by id, so this only has to be a well-formed address.
        let project = Some(worker.remote_root.as_str())
            .filter(|p| !p.is_empty())
            .unwrap_or("worker");
        Some((
            format!("{project}@{}", worker.host),
            Target::Direct(worker.session_id.clone()),
        ))
    }

    /// The local session `to` names that the peer `host` spawned here, with its project.
    fn worker_for_peer(&self, host: &str, to: &Target) -> Option<(SessionId, String)> {
        let Target::Direct(wanted) = to else {
            return None;
        };
        let origins = lock(&self.xhost).relay_origins.clone();
        let inner = lock(&self.inner);
        let mut found: Vec<_> = inner
            .state
            .sessions
            .values()
            .filter(|s| s.id == *wanted || s.label == *wanted)
            .filter(|s| {
                // A handoff successor has no recorded origin, only the parent it inherited.
                let origin = origins
                    .get(&s.id)
                    .or_else(|| s.remote_parent.as_ref().map(|p| &p.host));
                origin.is_some_and(|o| o == host)
            })
            .collect();
        if found.iter().any(|s| s.status.is_live()) {
            found.retain(|s| s.status.is_live());
        }
        match found.as_slice() {
            [s] => Some((s.id.clone(), s.project_root().to_string())),
            _ => None,
        }
    }

    /// The local session `to` names that spawned a worker on the peer `host`, with its project.
    /// That relationship alone lets the peer's messages reach it.
    fn spawner_for_peer(
        &self,
        cfg: &Config,
        host: &str,
        to: &Target,
    ) -> Option<(SessionId, String)> {
        let Target::Direct(wanted) = to else {
            return None;
        };
        let alias = remote_name_for(cfg, host);
        let spawners: Vec<String> = lock(&self.xhost)
            .remote_workers
            .values()
            .filter(|w| w.host == host || alias.as_ref() == Some(&w.host))
            .filter_map(|w| w.parent.clone())
            .collect();
        let inner = lock(&self.inner);
        let mut found = inner
            .state
            .sessions
            .values()
            .filter(|s| spawners.contains(&s.id) && (s.id == *wanted || s.label == *wanted));
        let first = found.next()?;
        found
            .next()
            .is_none()
            .then(|| (first.id.clone(), first.project_root().to_string()))
    }

    /// Sender side: forwards one message to the remote daemon and returns its id and a note.
    /// Offline hosts fail immediately; nothing is queued or retried.
    pub(crate) fn send_cross(
        self: &Arc<Self>,
        from: Option<SessionId>,
        to: &Target,
        kind: MsgKind,
        body: String,
        reply_to: Option<MsgId>,
        project: &str,
    ) -> std::result::Result<(MsgId, String), String> {
        let cfg = self.xhost_config();
        let addr = match cross_addr_for(Some(project), to, &cfg.remotes) {
            Some(Ok(a)) => a,
            Some(Err(e)) => return Err(e.to_string()),
            None => return Err(XHostError::Malformed(project.to_string()).to_string()),
        };
        let who = (
            addr.host.as_str(),
            addr.project.as_str(),
            addr.target.as_str(),
        );
        let reject = |code: &str, msg: String| -> String {
            self.audit(msg_audit(
                "msg_send",
                "rejected",
                who,
                &body,
                None,
                Some(code),
            ));
            msg
        };
        if matches!(to, Target::Broadcast) {
            return Err(reject(
                "broadcast",
                tr!("跨主機不支援廣播，請指定收件者或頻道"),
            ));
        }
        let (remote_root, project_name) = match cfg.resolve_cross_project(&addr) {
            Ok(root) => (root, None),
            Err(XHostError::NoMapping { .. }) => {
                (String::new(), Some(basename(&addr.project).to_string()))
            }
            Err(e) => return Err(reject("unknown_host", e.to_string())),
        };
        let remote = cfg
            .remotes
            .get(&addr.host)
            .filter(|r| r.enabled)
            .ok_or_else(|| {
                reject(
                    "unknown_host",
                    XHostError::UnknownHost(addr.host.clone()).to_string(),
                )
            })?;
        // Decided under the lock, audited after it is released (emit takes the `inner` lock).
        let gate: std::result::Result<u32, (&str, String)> = {
            let mut rt = lock(&self.xhost);
            let hops = reply_to
                .as_deref()
                .and_then(|r| rt.hops.get(r))
                .map_or(1, |h| h.saturating_add(1));
            if hops > cfg.cross_host.max_hops() {
                Err((
                    "hop_loop",
                    tr!(
                        "偵測到跨主機訊息迴圈 (跳數 {hops} 超過上限 {max})，已丟棄",
                        hops = hops,
                        max = cfg.cross_host.max_hops()
                    ),
                ))
            } else if !rt.send_rl.allow(
                &addr.host,
                cfg.cross_host.rate_limit_per_min(),
                now_millis(),
            ) {
                Err((
                    "rate_limit",
                    tr!(
                        "跨主機訊息速率超過上限 (主機「{h}」，每分鐘 {n} 則)",
                        h = addr.host,
                        n = cfg.cross_host.rate_limit_per_min()
                    ),
                ))
            } else {
                Ok(hops)
            }
        };
        let hops = gate.map_err(|(code, msg)| reject(code, msg))?;
        let from_label = {
            let inner = lock(&self.inner);
            from.as_deref()
                .and_then(|f| inner.state.resolve_session_id(f))
                .and_then(|id| inner.state.sessions.get(&id).map(|s| s.label.clone()))
                .unwrap_or_else(|| "human".to_string())
        };
        let id = new_id("msg");
        let origin_host = cfg.cross_host.local_host_name();
        let is_ask = matches!(kind, MsgKind::Question);
        let conn = self.host_link(&addr.host, remote);
        // Registered before sending so a disconnect during the request still fails the ask.
        if is_ask {
            let now = now_millis();
            let mut rt = lock(&self.xhost);
            rt.pending_asks
                .retain(|_, (_, at)| now.saturating_sub(*at) < PENDING_ASK_TTL_MS);
            rt.pending_asks.insert(id.clone(), (addr.host.clone(), now));
        }
        let sent_id = id.clone();
        let audit_body = (
            body.len() as u64,
            crate::xfer_codec::sha256_hex(body.as_bytes()),
        );
        let has_project_name = project_name.is_some();
        let sent = conn.request(move |req_id| Request::BusRelay {
            origin_host,
            from: from_label,
            project_root: remote_root,
            to: to.clone(),
            kind,
            body,
            id: sent_id,
            reply_to,
            hops,
            req_id: Some(req_id),
            project_name,
        });
        let mut entry = audit_entry("msg_send", "ok", who.0, who.1, who.2);
        entry.size = Some(audit_body.0);
        entry.sha256 = Some(audit_body.1);
        entry.id = Some(id.clone());
        if let Err(e) = sent {
            lock(&self.xhost).pending_asks.remove(&id);
            let err_msg = if has_project_name && is_old_receiver_rejection(&e) {
                let base = XHostError::NoMapping {
                    project: addr.project.clone(),
                    host: addr.host.clone(),
                };
                format!(
                    "{base} ({})",
                    tr!("遠端主機版本過舊，不支援自動解析專案名稱，請升級遠端 ertangle 或於發送端設定 [cross_host.project_map]")
                )
            } else {
                e
            };
            entry.outcome = "failed".into();
            entry.reason = Some(clip_reason(&err_msg));
            self.audit(entry);
            return Err(err_msg);
        }
        self.audit(entry);
        Ok((id, tr!("已轉送至主機 {h}", h = addr.host)))
    }

    /// Appends one cross-host audit entry to the event log (secrets redacted by the log writer).
    pub(crate) fn audit(&self, entry: XHostAudit) {
        self.emit(Event::XHostAudit { audit: entry });
    }

    /// The pooled connection for `host`, (re)created when absent or when its address or token changed.
    pub(crate) fn host_conn(self: &Arc<Self>, host: &str, remote: &RemoteHostCfg) -> Arc<HostConn> {
        let auth = self.link_auth(host, remote);
        let mut rt = lock(&self.xhost);
        if let Some(c) = rt.pool.get(host) {
            if c.same_target(&remote.addr, &auth) {
                return c.clone();
            }
        }
        let weak = Arc::downgrade(self);
        let name = host.to_string();
        let on_down: OnDown = Arc::new(move |reason| {
            if let Some(shared) = weak.upgrade() {
                shared.fail_pending_asks(&name, reason);
            }
        });
        let timing = rt.timing.unwrap_or_default();
        let conn = Arc::new(HostConn::spawn(host, &remote.addr, auth, timing, on_down));
        rt.pool.insert(host.to_string(), conn.clone());
        conn
    }

    #[cfg(test)]
    pub(crate) fn xhost_conn_for_test(&self, host: &str) -> Option<Arc<HostConn>> {
        lock(&self.xhost).pool.get(host).cloned()
    }

    /// Fails every in-flight ask to `host` at once: its waiter gets a synthetic message that
    /// `ertangle_ask` turns into `timed_out` plus the reason (T152b).
    pub(crate) fn fail_pending_asks(&self, host: &str, reason: &str) {
        let ids: Vec<String> = {
            let mut rt = lock(&self.xhost);
            let ids: Vec<String> = rt
                .pending_asks
                .iter()
                .filter(|(_, (h, _))| h == host)
                .map(|(id, _)| id.clone())
                .collect();
            for id in &ids {
                rt.pending_asks.remove(id);
                rt.failed_asks.insert(id.clone(), reason.to_string());
                rt.failed_order.push_back(id.clone());
            }
            while rt.failed_order.len() > FAILED_ASK_MEMORY {
                if let Some(old) = rt.failed_order.pop_front() {
                    rt.failed_asks.remove(&old);
                }
            }
            ids
        };
        if ids.is_empty() {
            return;
        }
        let mut inner = lock(&self.inner);
        let waiters = std::mem::take(&mut inner.waiters);
        for w in waiters {
            match w.reply_to.as_deref().filter(|r| ids.iter().any(|i| i == r)) {
                Some(id) => {
                    // Waiter may have timed out already.
                    let _ = w.tx.send(ask_failure_message(&w.session, id, reason));
                }
                None => inner.waiters.push(w),
            }
        }
    }

    /// Synthetic failure message when `reply_to` names an ask that a disconnect already failed.
    pub(crate) fn failed_ask_message(&self, session: &str, reply_to: &str) -> Option<BusMessage> {
        let rt = lock(&self.xhost);
        rt.failed_asks
            .get(reply_to)
            .map(|reason| ask_failure_message(session, reply_to, reason))
    }

    /// Receiver side of [`Request::BusRelay`]: peer verification, allowlist, loop and rate checks, then local delivery.
    pub(crate) fn handle_bus_relay(self: &Arc<Self>, reply: &ClientTx, mut m: RelayMsg) {
        let origin = self.relay_origin(reply, &m.origin_host);
        if let Ok(host) = &origin {
            m.origin_host.clone_from(host);
        }
        let cfg = self.xhost_config();
        let peer_host = reply.peer_host();
        let m_req_id = m.req_id.clone();
        let reply_to = m.reply_to.clone();
        let target = cross_target_label(&m.to);
        let (size, hash) = (
            m.body.len() as u64,
            crate::xfer_codec::sha256_hex(m.body.as_bytes()),
        );
        let mut resolved_project = m.project_root.clone();
        let mut resolve_reason: Option<&'static str> = None;
        let result = (|| -> std::result::Result<MsgId, (&'static str, String)> {
            origin?;
            // Only the connection authenticated with the peer's own key counts.
            let full_control = peer_host.is_some()
                && cfg
                    .cross_host
                    .peers
                    .get(&m.origin_host)
                    .is_some_and(|p| p.full_control);
            let resolve = |root: &str, name: Option<&str>| {
                if full_control {
                    resolve_full_control_project(self, &cfg.cross_host, root, name)
                } else {
                    resolve_receive_project(&cfg.cross_host, root, name)
                }
            };
            // A spawner and its worker may always talk, but only over a connection
            // authenticated with the peer's own key.
            let related = peer_host.as_deref().and_then(|_| {
                self.spawner_for_peer(&cfg, &m.origin_host, &m.to)
                    .map(|found| (found, "spawner"))
                    .or_else(|| {
                        self.worker_for_peer(&m.origin_host, &m.to)
                            .map(|found| (found, "worker"))
                    })
            });
            let is_related = related.is_some();
            let (project_root, res_reason) = match related {
                Some(((session, root), reason)) => {
                    m.to = Target::Direct(session);
                    (root, Some(reason))
                }
                None => resolve(&m.project_root, m.project_name.as_deref())?,
            };
            resolved_project = project_root.clone();
            resolve_reason = res_reason;
            if !full_control && !is_related {
                cfg.cross_host
                    .check_receive(&project_root)
                    .map_err(|e| ("allowlist", e.to_string()))?;
            }
            if m.hops > cfg.cross_host.max_hops() {
                return Err((
                    "hop_loop",
                    tr!(
                        "偵測到跨主機訊息迴圈 (跳數 {hops} 超過上限 {max})，已丟棄",
                        hops = m.hops,
                        max = cfg.cross_host.max_hops()
                    ),
                ));
            }
            if !lock(&self.xhost).recv_rl.allow(
                &m.origin_host,
                cfg.cross_host.rate_limit_per_min(),
                now_millis(),
            ) {
                return Err((
                    "rate_limit",
                    tr!(
                        "跨主機訊息速率超過上限 (來源「{h}」，每分鐘 {n} 則)",
                        h = m.origin_host,
                        n = cfg.cross_host.rate_limit_per_min()
                    ),
                ));
            }
            let from = format!("{}@{}", m.from, m.origin_host);
            let (id, _) = self
                .deliver_message_inner(
                    Some(from),
                    m.to.clone(),
                    m.kind,
                    m.body.clone(),
                    m.reply_to,
                    Some(project_root),
                    Some(m.id.clone()),
                )
                .map_err(|e| ("delivery", e))?;
            {
                let mut rt = lock(&self.xhost);
                rt.remember_hops(&id, m.hops);
                if let Some(r) = reply_to.as_deref() {
                    rt.pending_asks.remove(r); // the awaited answer arrived
                }
            }
            Ok(id)
        })();
        let mut entry = audit_entry("msg_recv", "ok", &m.origin_host, &resolved_project, &target);
        entry.size = Some(size);
        entry.sha256 = Some(hash);
        entry.id = Some(m.id.clone());
        entry.reason = resolve_reason.map(str::to_string);
        let result = result.map_err(|(code, msg)| {
            entry.outcome = "rejected".into();
            entry.reason = Some(code.to_string());
            msg
        });
        self.audit(entry);
        let frame = match (m_req_id, result) {
            (Some(req_id), Ok(_)) => Frame::relay_ack(req_id, true, None),
            (Some(req_id), Err(e)) => Frame::relay_ack(req_id, false, Some(e)),
            (None, Ok(id)) => Frame::ok_note(tr!("已送出訊息 {msg_id}", msg_id = id)),
            (None, Err(e)) => Frame::error(e),
        };
        let _ = reply.send(frame);
    }
}

impl Shared {
    /// The paired host a relay frame really comes from (see [`verify_relay_origin`]).
    pub(crate) fn relay_origin(
        &self,
        reply: &ClientTx,
        claimed: &str,
    ) -> std::result::Result<String, (&'static str, String)> {
        let cfg = self.xhost_config();
        let origin = verify_relay_origin(&cfg.cross_host, reply.peer_host().as_deref(), claimed)?;
        if origin != claimed {
            self.note_announced_name(&origin, claimed);
        }
        Ok(origin)
    }
}

/// Verifies that the relay connection's authenticated identity (if any) matches `origin_host`
/// and that `origin_host` is not revoked (T157).
pub(crate) fn verify_relay_origin(
    cfg: &CrossHostCfg,
    authenticated_host: Option<&str>,
    origin_host: &str,
) -> std::result::Result<String, (&'static str, String)> {
    if let Some(auth_host) = authenticated_host {
        // The connection proved who this is; the frame's own claim is only a display name.
        let still_valid = cfg
            .peers
            .get(auth_host)
            .is_some_and(|p| !p.revoked && p.resolve_token().is_some());
        if !still_valid {
            return Err((
                "revoked",
                tr!("來源主機「{h}」的金鑰已撤銷或移除", h = auth_host),
            ));
        }
        return Ok(auth_host.to_string());
    }
    if let Some(peer) = cfg.peers.get(origin_host) {
        if peer.revoked {
            return Err((
                "revoked",
                tr!("來源主機「{h}」的金鑰已撤銷", h = origin_host),
            ));
        }
        if peer.resolve_token().is_some() {
            return Err((
                "origin_mismatch",
                tr!(
                    "來源主機「{h}」已設定獨立金鑰，不允許使用共享 token 冒名轉送",
                    h = origin_host
                ),
            ));
        }
    }
    Ok(origin_host.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remotes() -> BTreeMap<String, RemoteHostCfg> {
        let cfg = Config::parse("[remotes.gpu]\naddr = \"gpu:7420\"\n").unwrap();
        cfg.remotes
    }

    #[test]
    fn parses_registered_host() {
        let a = parse_cross_addr("api@gpu:coordinator", &remotes())
            .unwrap()
            .unwrap();
        assert_eq!(
            a,
            CrossAddr {
                project: "api".into(),
                host: "gpu".into(),
                target: "coordinator".into()
            }
        );
        let b = parse_cross_addr("/w/api@gpu:#topic", &remotes())
            .unwrap()
            .unwrap();
        assert_eq!(
            (b.project.as_str(), b.target.as_str()),
            ("/w/api", "#topic")
        );
    }

    #[test]
    fn local_addresses_pass_through() {
        for s in [
            "api:coordinator",
            "coordinator",
            "*:*",
            "alice@x",
            "api:a@b",
        ] {
            assert_eq!(parse_cross_addr(s, &remotes()), Ok(None), "{s}");
        }
    }

    #[test]
    fn unknown_host_and_malformed_rejected() {
        assert_eq!(
            parse_cross_addr("api@nope:w", &remotes()),
            Err(XHostError::UnknownHost("nope".into()))
        );
        for s in ["@gpu:w", "api@:w", "api@gpu:", "api@gpu: "] {
            assert!(
                matches!(
                    parse_cross_addr(s, &remotes()),
                    Err(XHostError::Malformed(_))
                ),
                "{s}"
            );
        }
    }

    #[test]
    fn allowlist_defaults_to_deny() {
        let c = Config::parse("").unwrap();
        assert!(!c.cross_host.is_allowed("/w/api"));
        assert_eq!(
            c.cross_host.check_receive("/w/api"),
            Err(XHostError::NotAllowlisted("/w/api".into()))
        );
        let c = Config::parse("[cross_host]\nallow_projects = [\"/w/api/\"]\n").unwrap();
        assert!(c.cross_host.is_allowed("/w/api"));
        assert!(!c.cross_host.is_allowed("/w/web"));
    }

    #[test]
    fn project_map_resolution_and_errors() {
        let c = Config::parse(
            "[remotes.gpu]\naddr = \"g:1\"\n[cross_host.project_map.api]\ngpu = \"/srv/api\"\n[cross_host.project_map.\"/w/web\"]\ngpu = \"/srv/web\"\n",
        )
        .unwrap();
        let addr = |p: &str, h: &str| CrossAddr {
            project: p.into(),
            host: h.into(),
            target: "t".into(),
        };
        assert_eq!(
            c.resolve_cross_project(&addr("/w/api", "gpu")).as_deref(),
            Ok("/srv/api")
        );
        assert_eq!(
            c.resolve_cross_project(&addr("/w/web/", "gpu")).as_deref(),
            Ok("/srv/web")
        );
        assert!(matches!(
            c.resolve_cross_project(&addr("/w/other", "gpu")),
            Err(XHostError::NoMapping { .. })
        ));
        assert_eq!(
            c.resolve_cross_project(&addr("api", "nope")),
            Err(XHostError::UnknownHost("nope".into()))
        );
    }

    #[test]
    fn cross_host_is_global_only() {
        let g = Config::parse("").unwrap();
        let l = Config::parse("[cross_host]\nallow_projects = [\"/x\"]\n").unwrap();
        assert!(Config::layered(g, l).cross_host.allow_projects.is_empty());
    }

    #[test]
    fn root_commit_hint_only_on_equal_hashes() {
        assert!(root_commit_hint(Some("abc"), Some("abc")));
        assert!(!root_commit_hint(Some("abc"), Some("abd")));
        assert!(!root_commit_hint(None, Some("abc")));
        assert!(!root_commit_hint(Some(""), Some("")));
    }

    #[test]
    fn root_commit_hash_none_outside_repo() {
        let d = ertangle_test_support::temp_dir("ertangle-xhost-norepo");
        assert_eq!(root_commit_hash(&d.join("missing")), None);
    }

    #[test]
    fn resolve_by_name_matches_unique_basename_and_handles_host_only() {
        let cfg = Config::parse("[cross_host]\nallow_projects = [\"/srv/work/ertangle/\"]\n")
            .unwrap()
            .cross_host;
        assert_eq!(
            cfg.resolve_by_name("ertangle").as_deref(),
            Ok("/srv/work/ertangle")
        );
        assert_eq!(
            cfg.resolve_by_name("/local/path/ertangle/").as_deref(),
            Ok("/srv/work/ertangle")
        );
        assert_eq!(cfg.resolve_by_name("").as_deref(), Ok("/srv/work/ertangle"));

        let err = cfg.resolve_by_name("other").unwrap_err();
        assert!(
            matches!(err, XHostError::NoAllowlistedMatch { .. }),
            "{err:?}"
        );
        let msg = err.to_string();
        assert!(msg.contains("ertangle (/srv/work/ertangle)"), "{msg}");
    }

    #[test]
    fn resolve_by_name_rejects_empty_and_ambiguous_allowlist() {
        let empty = CrossHostCfg::default();
        assert!(matches!(
            empty.resolve_by_name("ertangle"),
            Err(XHostError::NoAllowlistedMatch { ref candidates, .. }) if candidates.is_empty()
        ));
        assert!(matches!(
            empty.resolve_by_name(""),
            Err(XHostError::NoAllowlistedMatch { ref candidates, .. }) if candidates.is_empty()
        ));

        let multi = Config::parse(
            "[cross_host]\nallow_projects = [\"/srv/a/api\", \"/srv/b/api\", \"/srv/web\"]\n",
        )
        .unwrap()
        .cross_host;
        assert_eq!(multi.resolve_by_name("web").as_deref(), Ok("/srv/web"));

        let ambig = multi.resolve_by_name("api").unwrap_err();
        assert!(
            matches!(ambig, XHostError::AmbiguousProjectName { .. }),
            "{ambig:?}"
        );
        let ambig_msg = ambig.to_string();
        assert!(
            ambig_msg.contains("/srv/a/api") && ambig_msg.contains("/srv/b/api"),
            "{ambig_msg}"
        );

        let host_only = multi.resolve_by_name("").unwrap_err();
        assert!(
            matches!(host_only, XHostError::AmbiguousProjectName { ref name, .. } if name.is_empty()),
            "{host_only:?}"
        );
        let host_msg = host_only.to_string();
        assert!(host_msg.contains("/srv/web"), "{host_msg}");
    }

    #[test]
    fn old_receiver_rejection_helper_matches_only_empty_project_allowlist_error() {
        assert!(is_old_receiver_rejection(
            "主機 'gpu' 拒絕：專案 '' 未開放接收跨主機訊息 ([cross_host].allow_projects)"
        ));
        assert!(is_old_receiver_rejection(
            "Host 'gpu' rejected: Project '' is not allowlisted ([cross_host].allow_projects)"
        ));
        assert!(!is_old_receiver_rejection(
            "專案 'ertangle' 未開放接收跨主機訊息 ([cross_host].allow_projects)"
        ));
    }
}
