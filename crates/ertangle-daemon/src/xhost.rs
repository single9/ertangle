//! Cross-host addressing (`project@host:target`), project mapping and receive allowlist (T151).
//!
//! Pure resolution helpers only: nothing here is wired into bus routing yet, so single-daemon
//! behavior is unchanged. Defaults deny everything; the root-commit hash is a hint, never applied.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use crate::config::{Config, CrossHostCfg, RemoteHostCfg};
use crate::{lock, ClientTx, ConnStream, Shared};
use ertangle_core::{new_id, now_millis, MsgId, MsgKind, SessionId, Target};
use ertangle_protocol::{decode_line, encode_line, Frame, Request};
use std::io::{BufRead, BufReader, Write};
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
    NoMapping { project: String, host: String },
    NotAllowlisted(String),
}

impl std::fmt::Display for XHostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed(a) => write!(
                f,
                "{}",
                tr!(
                    "跨主機位址格式錯誤: '{a}' (應為 project@host:target)",
                    a = a
                )
            ),
            Self::UnknownHost(h) => write!(
                f,
                "{}",
                tr!("未登記的主機: '{h}' (請先於 :remotes 登記)", h = h)
            ),
            Self::NoMapping { project, host } => write!(
                f,
                "{}",
                tr!(
                    "專案 '{p}' 未設定主機 '{h}' 的對應路徑 ([cross_host.project_map])",
                    p = project,
                    h = host
                )
            ),
            Self::NotAllowlisted(p) => write!(
                f,
                "{}",
                tr!(
                    "專案 '{p}' 未開放接收跨主機訊息 ([cross_host].allow_projects)",
                    p = p
                )
            ),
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

fn norm(p: &str) -> &str {
    let t = p.trim_end_matches('/');
    if t.is_empty() {
        p
    } else {
        t
    }
}

fn basename(p: &str) -> &str {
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

/// Connect / IO timeout for one relay attempt; an unreachable host fails fast instead of queueing.
const RELAY_TIMEOUT: Duration = Duration::from_secs(5);
/// How many message-id -> hop entries the receiver remembers (for reply hop counting).
const HOP_MEMORY: usize = 2048;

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
    /// Test hook: use this config instead of reading the global `config.toml`.
    pub(crate) cfg_override: Option<Config>,
    send_rl: RateLimiter,
    recv_rl: RateLimiter,
    hops: HashMap<String, u32>,
    hop_order: VecDeque<String>,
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
    pub(crate) to: Target,
    pub(crate) kind: MsgKind,
    pub(crate) body: String,
    pub(crate) id: MsgId,
    pub(crate) reply_to: Option<MsgId>,
    pub(crate) hops: u32,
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
    let target = match to {
        Target::Direct(s) => s.clone(),
        Target::Channel(c) => format!("#{c}"),
        Target::Broadcast => "*".to_string(),
    };
    match parse_cross_addr(&format!("{project}:{target}"), remotes) {
        Ok(Some(a)) => Some(Ok(a)),
        Ok(None) => None,
        Err(e) => Some(Err(e)),
    }
}

impl Shared {
    fn xhost_config(&self) -> Config {
        if let Some(c) = lock(&self.xhost).cfg_override.clone() {
            return c;
        }
        Config::load_file(&crate::config_dir().join("config.toml"))
    }

    /// Whether `project` + `to` is a cross-host address (so the caller routes it via [`Self::send_cross`]).
    pub(crate) fn is_cross_send(&self, project: Option<&str>, to: &Target) -> bool {
        project.is_some_and(|p| p.contains('@'))
            && cross_addr_for(project, to, &self.xhost_config().remotes).is_some()
    }

    /// Sender side: forwards one message to the remote daemon and returns its id and a note.
    /// Offline hosts fail immediately; nothing is queued or retried.
    pub(crate) fn send_cross(
        &self,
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
        if matches!(to, Target::Broadcast) {
            return Err(tr!("跨主機不支援廣播，請指定收件者或頻道"));
        }
        let remote_root = cfg
            .resolve_cross_project(&addr)
            .map_err(|e| e.to_string())?;
        let remote = cfg
            .remotes
            .get(&addr.host)
            .filter(|r| r.enabled)
            .ok_or_else(|| XHostError::UnknownHost(addr.host.clone()).to_string())?;
        let (from_label, hops) = {
            let mut rt = lock(&self.xhost);
            let hops = reply_to
                .as_deref()
                .and_then(|r| rt.hops.get(r))
                .map_or(1, |h| h.saturating_add(1));
            if hops > cfg.cross_host.max_hops() {
                return Err(tr!(
                    "偵測到跨主機訊息迴圈 (跳數 {hops} 超過上限 {max})，已丟棄",
                    hops = hops,
                    max = cfg.cross_host.max_hops()
                ));
            }
            if !rt.send_rl.allow(
                &addr.host,
                cfg.cross_host.rate_limit_per_min(),
                now_millis(),
            ) {
                return Err(tr!(
                    "跨主機訊息速率超過上限 (主機 '{h}'，每分鐘 {n} 則)",
                    h = addr.host,
                    n = cfg.cross_host.rate_limit_per_min()
                ));
            }
            drop(rt);
            let inner = lock(&self.inner);
            let label = from
                .as_deref()
                .and_then(|f| inner.state.resolve_session_id(f))
                .and_then(|id| inner.state.sessions.get(&id).map(|s| s.label.clone()))
                .unwrap_or_else(|| "human".to_string());
            (label, hops)
        };
        let id = new_id("msg");
        let req = Request::BusRelay {
            origin_host: cfg.cross_host.local_host_name(),
            from: from_label,
            project_root: remote_root,
            to: to.clone(),
            kind,
            body,
            id: id.clone(),
            reply_to,
            hops,
        };
        relay_request(&addr.host, remote, &req)?;
        Ok((id, tr!("已轉送至主機 {h}", h = addr.host)))
    }

    /// Receiver side of [`Request::BusRelay`]: allowlist, loop and rate checks, then local delivery.
    pub(crate) fn handle_bus_relay(self: &Arc<Self>, reply: &ClientTx, m: RelayMsg) {
        let cfg = self.xhost_config();
        let result = (|| -> std::result::Result<MsgId, String> {
            cfg.cross_host
                .check_receive(&m.project_root)
                .map_err(|e| e.to_string())?;
            if m.hops > cfg.cross_host.max_hops() {
                return Err(tr!(
                    "偵測到跨主機訊息迴圈 (跳數 {hops} 超過上限 {max})，已丟棄",
                    hops = m.hops,
                    max = cfg.cross_host.max_hops()
                ));
            }
            if !lock(&self.xhost).recv_rl.allow(
                &m.origin_host,
                cfg.cross_host.rate_limit_per_min(),
                now_millis(),
            ) {
                return Err(tr!(
                    "跨主機訊息速率超過上限 (來源 '{h}'，每分鐘 {n} 則)",
                    h = m.origin_host,
                    n = cfg.cross_host.rate_limit_per_min()
                ));
            }
            let from = format!("{}@{}", m.from, m.origin_host);
            let (id, _) = self.deliver_message_inner(
                Some(from),
                m.to,
                m.kind,
                m.body,
                m.reply_to,
                Some(m.project_root),
                Some(m.id),
            )?;
            lock(&self.xhost).remember_hops(&id, m.hops);
            Ok(id)
        })();
        let _ = reply.send(match result {
            Ok(id) => Frame::ok_note(tr!("已送出訊息 {msg_id}", msg_id = id)),
            Err(e) => Frame::error(e),
        });
    }
}

/// Connects to `remote` with its token, sends `req` on a relay-only connection and waits for the verdict.
fn relay_request(
    host: &str,
    remote: &RemoteHostCfg,
    req: &Request,
) -> std::result::Result<(), String> {
    let offline = |e: &dyn std::fmt::Display| {
        tr!(
            "主機 '{h}' 無法連線，訊息未送達 (不排隊、不重試): {e}",
            h = host,
            e = e
        )
    };
    let sock = remote
        .addr
        .trim()
        .to_socket_addrs()
        .map_err(|e| offline(&e))?
        .next()
        .ok_or_else(|| offline(&"no address"))?;
    let tcp = TcpStream::connect_timeout(&sock, RELAY_TIMEOUT).map_err(|e| offline(&e))?;
    let _ = tcp.set_read_timeout(Some(RELAY_TIMEOUT));
    let _ = tcp.set_write_timeout(Some(RELAY_TIMEOUT));
    let mut writer = ConnStream::Tcp(tcp);
    let reader_half = writer.try_clone().map_err(|e| offline(&e))?;
    let mut reader = BufReader::new(reader_half);
    let hello = Request::Hello {
        client: RELAY_CLIENT.into(),
        since: None,
        token: remote.resolve_token(),
        epoch: None,
    };
    for r in [&hello, req] {
        let line = encode_line(r).map_err(|e| e.to_string())?;
        writer
            .write_all(line.as_bytes())
            .and_then(|()| writer.flush())
            .map_err(|e| offline(&e))?;
    }
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => {
                return Err(tr!(
                    "主機 '{h}' 已斷線，未收到確認 (timed_out，不自動重試)",
                    h = host
                ))
            }
            Ok(_) => {}
        }
        match decode_line::<Frame>(line.trim()) {
            Ok(Frame::Ok { .. }) => return Ok(()),
            Ok(Frame::Error { message, .. }) => {
                return Err(tr!("主機 '{h}' 拒絕: {m}", h = host, m = message))
            }
            _ => {}
        }
    }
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
}
