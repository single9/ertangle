//! Paired hosts: the `[hosts.<name>]` record, the live inbound connections behind it, and the
//! operations that manage them (disable, enable, rename, forget).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use ertangle_core::now_millis;
use ertangle_protocol::{Frame, PeerInfo, XHostPeersOp};
use tr::tr;

use crate::config::{Config, HostCfg};
use crate::web_devices::WEB_DEVICE_PREFIX;
use crate::xhost::audit_entry;
use crate::{lock, ClientTx, Shared};

const SEEN_FILE: &str = "xhost_peers_seen.json";
/// `last_seen` is written to disk at most this often per host.
const SEEN_WRITE_INTERVAL_MS: u64 = 60_000;

struct LiveConn {
    host: String,
    tx: ClientTx,
    dropped: Arc<AtomicBool>,
}

/// Runtime state of paired hosts; never stored in `config.toml`.
#[derive(Default)]
pub(crate) struct PeerRegistry {
    next_id: u64,
    conns: HashMap<u64, LiveConn>,
    seen: BTreeMap<String, u64>,
    /// When each host's `last_seen` was last persisted.
    written: HashMap<String, u64>,
    /// `None` keeps `last_seen` in memory only (tests).
    seen_path: Option<PathBuf>,
}

impl PeerRegistry {
    /// Records activity of `host`; returns the snapshot to persist when one is due.
    fn touch(&mut self, host: &str, now_ms: u64) -> Option<(PathBuf, BTreeMap<String, u64>)> {
        self.seen.insert(host.to_string(), now_ms);
        let path = self.seen_path.clone()?;
        let due = self
            .written
            .get(host)
            .is_none_or(|at| now_ms.saturating_sub(*at) >= SEEN_WRITE_INTERVAL_MS);
        if !due {
            return None;
        }
        self.written.insert(host.to_string(), now_ms);
        Some((path, self.seen.clone()))
    }

    fn is_connected(&self, host: &str) -> bool {
        self.conns.values().any(|c| c.host == host)
    }
}

fn write_seen(snapshot: Option<(PathBuf, BTreeMap<String, u64>)>) {
    let Some((path, seen)) = snapshot else {
        return;
    };
    let write = || -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string(&seen)?)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    };
    if let Err(e) = write() {
        tracing::warn!("寫入 {path:?} 失敗：{e}");
    }
}

/// Registration of one server connection as a paired host; unregisters on drop.
pub(crate) struct PeerConn<'a> {
    shared: &'a Arc<Shared>,
    bound: Option<(u64, String, Arc<AtomicBool>)>,
}

impl<'a> PeerConn<'a> {
    pub(crate) fn new(shared: &'a Arc<Shared>) -> Self {
        Self {
            shared,
            bound: None,
        }
    }

    pub(crate) fn bind(&mut self, host: &str, tx: &ClientTx) {
        let dropped = Arc::new(AtomicBool::new(false));
        let (id, snapshot) = {
            let mut rt = lock(&self.shared.xhost);
            let id = rt.peers.next_id;
            rt.peers.next_id = id.wrapping_add(1);
            rt.peers.conns.insert(
                id,
                LiveConn {
                    host: host.to_string(),
                    tx: tx.clone(),
                    dropped: Arc::clone(&dropped),
                },
            );
            (id, rt.peers.touch(host, now_millis()))
        };
        write_seen(snapshot);
        self.bound = Some((id, host.to_string(), dropped));
    }

    /// Whether the host was revoked, forgotten or downgraded since this connection bound.
    pub(crate) fn dropped(&self) -> bool {
        self.bound
            .as_ref()
            .is_some_and(|(_, _, d)| d.load(Ordering::SeqCst))
    }

    /// Updates `last_seen` of the bound paired host.
    pub(crate) fn note_request(&mut self) {
        if let Some((_, host, _)) = &self.bound {
            let snapshot = lock(&self.shared.xhost).peers.touch(host, now_millis());
            write_seen(snapshot);
        }
    }
}

impl Drop for PeerConn<'_> {
    fn drop(&mut self) {
        let Some((id, host, _)) = self.bound.take() else {
            return;
        };
        let snapshot = {
            let mut rt = lock(&self.shared.xhost);
            rt.peers.conns.remove(&id);
            // A forgotten host must not reappear through its closing connection.
            if rt.peers.seen.contains_key(&host) {
                rt.peers.touch(&host, now_millis())
            } else {
                None
            }
        };
        write_seen(snapshot);
    }
}

/// Longest alias derived from an announced name; leaves room for a numeric suffix.
const ALIAS_MAX_LEN: usize = 60;

/// Turns whatever a host calls itself into a name usable as a TOML key and file name.
pub(crate) fn sanitize_alias(announced: &str) -> String {
    let mapped: String = announced
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .take(ALIAS_MAX_LEN)
        .collect();
    match mapped.trim_matches(['.', '-']) {
        "" => "host".to_string(),
        name => name.to_string(),
    }
}

/// The alias already given to the host holding `key`.
pub(crate) fn alias_by_key(cfg: &Config, key: &str) -> Option<String> {
    cfg.host_by_key(key).map(str::to_string)
}

/// The alias for a host that calls itself `announced` and holds `key`: the one it already has,
/// else its sanitized name, suffixed while another key (or the reserved `local`) holds it.
pub(crate) fn alias_for(cfg: &Config, announced: &str, key: Option<&str>) -> String {
    if let Some(alias) = key.and_then(|k| alias_by_key(cfg, k)) {
        return alias;
    }
    let base = sanitize_alias(announced);
    let taken = |name: &str| {
        name == "local"
            || cfg
                .hosts
                .get(name)
                .and_then(|h| h.public_key.as_deref())
                .is_some_and(|existing| Some(existing) != key)
    };
    std::iter::once(base.clone())
        .chain((2..1000).map(|i| format!("{base}-{i}")))
        .find(|name| !taken(name))
        .unwrap_or(base)
}

impl Shared {
    /// Daemon start: loads persisted `last_seen` times.
    pub(crate) fn init_xhost_peers(&self, state_dir: &Path) {
        let seen_path = state_dir.join(SEEN_FILE);
        let seen = fs::read_to_string(&seen_path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        {
            let mut rt = lock(&self.xhost);
            rt.peers.seen = seen;
            rt.peers.seen_path = Some(seen_path);
        }
    }

    /// Keeps the in-memory test config in step with a `[hosts]` write.
    fn mirror_hosts(&self, f: impl FnOnce(&mut BTreeMap<String, HostCfg>)) {
        if let Some(cfg) = lock(&self.xhost).cfg_override.as_mut() {
            f(&mut cfg.hosts);
        }
    }

    /// Drops every live connection bound to `host`.
    pub(crate) fn close_peer_conns(&self, host: &str) {
        let closing: Vec<ClientTx> = {
            let rt = lock(&self.xhost);
            rt.peers
                .conns
                .values()
                .filter(|c| c.host == host)
                .map(|c| {
                    c.dropped.store(true, Ordering::SeqCst);
                    c.tx.clone()
                })
                .collect()
        };
        for tx in closing {
            tx.disconnect();
        }
        // The link it dialed to us goes too, or we could still send requests over it.
        for route in lock(&self.xhost).routes.iter().filter(|r| r.host() == host) {
            route.link().close();
        }
    }

    /// Every paired host with its runtime state.
    pub(crate) fn peer_infos(&self) -> Vec<PeerInfo> {
        let cfg = self.xhost_config();
        let devices = self.web_device_infos();
        let rt = lock(&self.xhost);
        cfg.hosts
            .iter()
            .map(|(host, h)| PeerInfo {
                host: host.clone(),
                disabled: !h.enabled,
                connected: rt.peers.is_connected(host),
                last_seen_ms: rt.peers.seen.get(host).copied(),
                paired_at: h.paired_at,
                addr: Some(h.addr.clone()).filter(|a| !a.is_empty()),
                source: None,
                name: None,
                fingerprint: h.public_key.as_deref().map(|k| {
                    let digest = crate::xfer_codec::sha256_hex(k.as_bytes());
                    digest.get(..16).unwrap_or(&digest).to_string()
                }),
            })
            .chain(devices)
            .collect()
    }

    fn known_host(&self, host: &str) -> anyhow::Result<HostCfg> {
        self.xhost_config()
            .hosts
            .get(host)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!(tr!("沒有已配對的主機「{host}」", host = host)))
    }

    fn audit_peer(&self, op: &str, host: &str, error: Option<&anyhow::Error>) {
        let outcome = if error.is_some() { "rejected" } else { "ok" };
        let mut entry = audit_entry(op, outcome, host, "", "");
        entry.reason = error.map(|e| crate::xhost::clip_reason(&e.to_string()));
        self.audit(entry);
    }

    /// Enables or disables the record of `host`. Disabling closes its connections in both
    /// directions and stops dialing it; enabling lets the link keeper dial it again.
    fn set_host_enabled(&self, host: &str, enabled: bool) -> anyhow::Result<()> {
        self.known_host(host)?;
        Config::set_host_enabled(&self.xhost_config_path(), host, enabled)?;
        self.mirror_hosts(|hosts| {
            if let Some(h) = hosts.get_mut(host) {
                h.enabled = enabled;
            }
        });
        if !enabled {
            self.close_peer_conns(host);
        }
        self.retire_links();
        Ok(())
    }

    /// Gives the host known as `old` the alias `new` everywhere this daemon refers to it.
    pub(crate) fn rename_host(&self, old: &str, new: &str) -> anyhow::Result<()> {
        if old == new {
            return Ok(());
        }
        if !crate::xhost_pake::valid_pair_host(new) {
            anyhow::bail!(tr!("主機名稱格式不符"));
        }
        let cfg = self.xhost_config();
        if !cfg.hosts.contains_key(old) {
            anyhow::bail!(tr!("沒有已配對的主機「{host}」", host = old));
        }
        if cfg.hosts.contains_key(new) {
            anyhow::bail!(tr!("名稱「{host}」已被使用", host = new));
        }
        Config::rename_host(&self.xhost_config_path(), old, new)?;
        let snapshot = {
            let mut rt = lock(&self.xhost);
            if let Some(over) = rt.cfg_override.as_mut() {
                if let Some(host) = over.hosts.remove(old) {
                    over.hosts.insert(new.to_string(), host);
                }
            }
            rt.rename_worker_host(old, new);
            if let Some(seen) = rt.peers.seen.remove(old) {
                rt.peers.seen.insert(new.to_string(), seen);
            }
            rt.peers.written.remove(old);
            rt.peers
                .seen_path
                .clone()
                .map(|p| (p, rt.peers.seen.clone()))
        };
        write_seen(snapshot);
        self.publish_remote_workers();
        self.close_peer_conns(old);
        self.retire_links();
        Ok(())
    }

    /// Deletes the record of `host` with its key file, and closes both directions of its
    /// connections.
    fn forget_host(&self, host: &str) -> anyhow::Result<()> {
        let record = self.known_host(host)?;
        let path = self.xhost_config_path();
        Config::remove_host(&path, host)?;
        self.mirror_hosts(|hosts| {
            hosts.remove(host);
        });
        self.close_peer_conns(host);
        self.retire_links();
        let snapshot = {
            let mut rt = lock(&self.xhost);
            rt.peers.seen.remove(host);
            rt.peers.written.remove(host);
            rt.peers
                .seen_path
                .clone()
                .map(|p| (p, rt.peers.seen.clone()))
        };
        write_seen(snapshot);
        remove_paired_key(&path, host, &record)
    }
}

/// Deletes the key file pairing wrote for `host`. A hand-configured `token_file` is not ours.
fn remove_paired_key(config_path: &Path, host: &str, record: &HostCfg) -> anyhow::Result<()> {
    let Some(file) = record.token_file.as_deref().map(Path::new) else {
        return Ok(());
    };
    let dir = config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("tokens");
    if file != dir.join(format!("{host}.token")) {
        return Ok(());
    }
    remove_file_if_present(file)
}

fn remove_file_if_present(file: &Path) -> anyhow::Result<()> {
    match fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(anyhow::anyhow!(tr!("刪除 token 檔失敗：{e}", e = e)))
        }
        _ => Ok(()),
    }
}

/// Local client handler for [`Request::XHostPeers`].
pub(crate) fn handle_xhost_peers(shared: &Arc<Shared>, reply: &ClientTx, op: XHostPeersOp) {
    let device = |host: &str| host.starts_with(WEB_DEVICE_PREFIX);
    let (audit, result) = match &op {
        XHostPeersOp::List => (None, Ok(())),
        XHostPeersOp::Disable { host } => (
            Some(("host_disable", host)),
            if device(host) {
                shared.set_web_device_revoked(host, true)
            } else {
                shared.set_host_enabled(host, false)
            },
        ),
        XHostPeersOp::Enable { host } => (
            Some(("host_enable", host)),
            if device(host) {
                shared.set_web_device_revoked(host, false)
            } else {
                shared.set_host_enabled(host, true)
            },
        ),
        XHostPeersOp::Rename { host, new_name } => (
            Some(("host_rename", host)),
            if device(host) {
                Err(anyhow::anyhow!(tr!("Web 裝置無法重新命名")))
            } else {
                shared.rename_host(host, new_name)
            },
        ),
        XHostPeersOp::Forget { host } => (
            Some(("host_forget", host)),
            if device(host) {
                shared.forget_web_device(host)
            } else {
                shared.forget_host(host)
            },
        ),
    };
    if let Some((name, host)) = audit {
        shared.audit_peer(name, host, result.as_ref().err());
    }
    let frame = match result {
        Ok(()) => Frame::XHostPeers {
            peers: shared.peer_infos(),
        },
        Err(e) => Frame::error(tr!("管理已配對主機失敗：{e}", e = e)),
    };
    let _ = reply.send(frame);
}
