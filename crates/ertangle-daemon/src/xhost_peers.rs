//! Paired (inbound) hosts (T165): the `[cross_host.peers.<host>]` record, the live connections
//! behind it, and the operations that manage them.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::Context;
use ertangle_core::now_millis;
use ertangle_protocol::{Frame, PeerInfo, Request, XHostPeersOp};
use tr::tr;

use crate::config::{
    Config, CrossHostCfg, CrossHostPeerCfg, PEER_SOURCE_MIGRATED, PEER_SOURCE_PAIRING,
};
use crate::web_devices::WEB_DEVICE_PREFIX;
use crate::xhost::audit_entry;
use crate::{lock, ClientTx, Shared};

/// Pre-T165 trust store, relative to the state directory.
const LEGACY_TRUST_FILE: &str = "xhost_trusted_hosts.json";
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

    /// Updates `last_seen`, and binds a shared-token relay connection to the paired host it
    /// names. That name is only claimed, so it never grants anything.
    pub(crate) fn note_request(&mut self, tx: &ClientTx, req: &Request) {
        if let Some((_, host, _)) = &self.bound {
            let snapshot = lock(&self.shared.xhost).peers.touch(host, now_millis());
            write_seen(snapshot);
            return;
        }
        let (Request::BusRelay { origin_host, .. }
        | Request::XferRelay { origin_host, .. }
        | Request::XHostSpawnRelay { origin_host, .. }
        | Request::XHostFetchRelay { origin_host, .. }
        | Request::XHostKillRelay { origin_host, .. }
        | Request::XHostPairRelay { origin_host, .. }) = req
        else {
            return;
        };
        let claimable = || {
            self.shared
                .xhost_config()
                .cross_host
                .peers
                .get(origin_host)
                .is_some_and(|p| !p.revoked && !p.has_token())
        };
        if claimable() {
            self.bind(origin_host, tx);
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

/// Whether `host` may spawn without the pairing prompt.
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
    let peer = cfg
        .cross_host
        .peers
        .iter()
        .find(|(_, p)| p.public_key.as_deref() == Some(key));
    let remote = || {
        cfg.remotes
            .iter()
            .find(|(_, r)| r.public_key.as_deref() == Some(key))
    };
    peer.map(|(name, _)| name.clone())
        .or_else(|| remote().map(|(name, _)| name.clone()))
}

/// The alias for a host that calls itself `announced` and holds `key`: the one it already has,
/// else its sanitized name, suffixed while another key (or the reserved `local`) holds it.
pub(crate) fn alias_for(cfg: &Config, announced: &str, key: Option<&str>) -> String {
    if let Some(alias) = key.and_then(|k| alias_by_key(cfg, k)) {
        return alias;
    }
    let base = sanitize_alias(announced);
    let other_key = |existing: Option<&str>| existing.is_some_and(|e| Some(e) != key);
    let taken = |name: &str| {
        name == "local"
            || other_key(
                cfg.cross_host
                    .peers
                    .get(name)
                    .and_then(|p| p.public_key.as_deref()),
            )
            || other_key(cfg.remotes.get(name).and_then(|r| r.public_key.as_deref()))
    };
    std::iter::once(base.clone())
        .chain((2..1000).map(|i| format!("{base}-{i}")))
        .find(|name| !taken(name))
        .unwrap_or(base)
}

pub(crate) fn is_host_trusted(cfg: &CrossHostCfg, host: &str) -> bool {
    cfg.peers.get(host).is_some_and(|p| p.trusted && !p.revoked)
}

pub(crate) fn trusted_hosts(cfg: &CrossHostCfg) -> Vec<String> {
    cfg.peers
        .keys()
        .filter(|h| is_host_trusted(cfg, h))
        .cloned()
        .collect()
}

impl Shared {
    /// Daemon start: loads persisted `last_seen` times and migrates the pre-T165 trust store.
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
        if let Err(e) = self.migrate_trusted_hosts(&state_dir.join(LEGACY_TRUST_FILE)) {
            tracing::warn!("移轉信任主機清單失敗：{e:#}");
        }
    }

    /// Moves the hosts of `legacy` into `[cross_host.peers]`, then renames it to
    /// `<name>.migrated`. A missing file is a no-op; an unreadable one is left in place.
    pub(crate) fn migrate_trusted_hosts(&self, legacy: &Path) -> anyhow::Result<()> {
        let raw = match fs::read_to_string(legacy) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e).with_context(|| format!("{legacy:?}")),
        };
        let hosts: BTreeSet<String> =
            serde_json::from_str(&raw).with_context(|| format!("{legacy:?}"))?;
        let path = self.xhost_config_path();
        for host in &hosts {
            Config::set_cross_host_peer_trusted(&path, host, PEER_SOURCE_MIGRATED, None)?;
            self.mirror_peers(|peers| {
                let peer = peers.entry(host.clone()).or_default();
                peer.trusted = true;
                peer.source = Some(PEER_SOURCE_MIGRATED.into());
            });
        }
        let mut done = legacy.as_os_str().to_owned();
        done.push(".migrated");
        fs::rename(legacy, &done).with_context(|| format!("{legacy:?}"))?;
        Ok(())
    }

    /// Keeps the in-memory test config in step with a `[cross_host.peers]` write.
    fn mirror_peers(&self, f: impl FnOnce(&mut BTreeMap<String, CrossHostPeerCfg>)) {
        if let Some(cfg) = lock(&self.xhost).cfg_override.as_mut() {
            f(&mut cfg.cross_host.peers);
        }
    }

    /// Records a completed pairing of a host that uses the shared token.
    pub(crate) fn trust_peer(&self, host: &str) -> anyhow::Result<()> {
        let at = now_millis();
        Config::set_cross_host_peer_trusted(
            &self.xhost_config_path(),
            host,
            PEER_SOURCE_PAIRING,
            Some(at),
        )?;
        self.mirror_peers(|peers| {
            let peer = peers.entry(host.to_string()).or_default();
            peer.trusted = true;
            peer.paired_at = Some(at);
            peer.source = Some(PEER_SOURCE_PAIRING.into());
        });
        Ok(())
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
    }

    /// Every paired host with its runtime state.
    pub(crate) fn peer_infos(&self) -> Vec<PeerInfo> {
        let cfg = self.xhost_config();
        let devices = self.web_device_infos();
        let rt = lock(&self.xhost);
        cfg.cross_host
            .peers
            .iter()
            .map(|(host, p)| PeerInfo {
                host: host.clone(),
                full_control: p.full_control,
                revoked: p.revoked,
                trusted: p.trusted,
                has_token: p.has_token(),
                connected: rt.peers.is_connected(host),
                last_seen_ms: rt.peers.seen.get(host).copied(),
                paired_at: p.paired_at,
                source: p.source.clone(),
                name: None,
                announced_name: p.announced_name.clone(),
                fingerprint: p.public_key.as_deref().map(|k| {
                    let digest = crate::xfer_codec::sha256_hex(k.as_bytes());
                    digest.get(..16).unwrap_or(&digest).to_string()
                }),
            })
            .chain(devices)
            .collect()
    }

    fn known_peer(&self, host: &str) -> anyhow::Result<CrossHostPeerCfg> {
        self.xhost_config()
            .cross_host
            .peers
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

    fn set_peer_revoked(&self, host: &str, revoked: bool) -> anyhow::Result<()> {
        self.known_peer(host)?;
        Config::set_cross_host_peer_revoked(&self.xhost_config_path(), host, revoked)?;
        self.mirror_peers(|peers| {
            if let Some(peer) = peers.get_mut(host) {
                peer.revoked = revoked;
            }
        });
        if revoked {
            self.close_peer_conns(host);
        }
        self.set_peer_remotes_enabled(host, !revoked)
    }

    /// Writes `[cross_host.peers.<host>].full_control` and audits it. The caller drops the
    /// connections of a downgraded host once its config view is current.
    pub(crate) fn set_peer_full_control(&self, host: &str, enabled: bool) -> anyhow::Result<()> {
        let result = self.known_peer(host).and_then(|peer| {
            if !peer.has_token() {
                anyhow::bail!(tr!(
                    "主機「{host}」使用共用 token，沒有可調整的控制權",
                    host = host
                ));
            }
            Config::set_cross_host_peer_full_control(&self.xhost_config_path(), host, enabled)?;
            Ok(())
        });
        self.audit_peer("peer_full_control", host, result.as_ref().err());
        result
    }

    /// Remembers what the paired host `alias` now calls itself, for display only.
    pub(crate) fn note_announced_name(&self, alias: &str, announced: &str) {
        let name: String = announced
            .chars()
            .filter(|c| !c.is_control())
            .take(ALIAS_MAX_LEN)
            .collect();
        let known = self.xhost_config().cross_host.peers.get(alias).cloned();
        if name.is_empty() || known.is_none_or(|p| p.announced_name.as_deref() == Some(&name)) {
            return;
        }
        tracing::info!("已配對主機「{alias}」目前自稱「{name}」");
        if let Err(e) =
            Config::set_cross_host_peer_announced(&self.xhost_config_path(), alias, &name)
        {
            tracing::warn!("儲存主機自稱名稱失敗：{e}");
            return;
        }
        self.mirror_peers(|peers| {
            if let Some(peer) = peers.get_mut(alias) {
                peer.announced_name = Some(name);
            }
        });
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
        let has_peer = cfg.cross_host.peers.contains_key(old);
        // An entry pinned to the same key under another name moves too, if unambiguous.
        let remote = if cfg.remotes.contains_key(old) {
            Some(old.to_string())
        } else {
            let mut linked = cfg.remotes_of_peer(old);
            linked.pop().filter(|_| linked.is_empty())
        };
        if !has_peer && remote.is_none() {
            anyhow::bail!(tr!("沒有已配對的主機「{host}」", host = old));
        }
        let remote_taken = cfg.remotes.contains_key(new) && remote.as_deref() != Some(new);
        if cfg.cross_host.peers.contains_key(new) || remote_taken {
            anyhow::bail!(tr!("名稱「{host}」已被使用", host = new));
        }
        Config::rename_host(&self.xhost_config_path(), old, remote.as_deref(), new)?;
        let snapshot = {
            let mut rt = lock(&self.xhost);
            if let Some(over) = rt.cfg_override.as_mut() {
                if let Some(peer) = over.cross_host.peers.remove(old) {
                    over.cross_host.peers.insert(new.to_string(), peer);
                }
                if let Some(entry) = remote.as_deref().and_then(|r| over.remotes.remove(r)) {
                    over.remotes.insert(new.to_string(), entry);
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
        Ok(())
    }

    /// Enables or disables the way back to `host`, so revoking cuts both directions.
    fn set_peer_remotes_enabled(&self, host: &str, enabled: bool) -> anyhow::Result<()> {
        let cfg = self.xhost_config();
        let path = self.xhost_config_path();
        for name in cfg.remotes_of_peer(host) {
            let Some(mut remote) = cfg.remotes.get(&name).cloned() else {
                continue;
            };
            remote.enabled = enabled;
            Config::save_remote(&path, &name, &remote)?;
            if let Some(over) = lock(&self.xhost).cfg_override.as_mut() {
                over.remotes.insert(name, remote);
            }
        }
        self.retire_links();
        Ok(())
    }

    /// Deletes the `[remotes]` entries leading to `host`, with the token files made for them.
    fn remove_peer_remotes(&self, host: &str) -> anyhow::Result<()> {
        let cfg = self.xhost_config();
        let path = self.xhost_config_path();
        let tokens = path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("tokens");
        for name in cfg.remotes_of_peer(host) {
            Config::remove_remote(&path, &name)?;
            if let Some(over) = lock(&self.xhost).cfg_override.as_mut() {
                over.remotes.remove(&name);
            }
            let own = tokens.join(format!("{name}.token"));
            let ours = cfg
                .remotes
                .get(&name)
                .and_then(|r| r.token_file.as_deref())
                .is_some_and(|f| Path::new(f) == own);
            if ours {
                remove_file_if_present(&own)?;
            }
        }
        self.retire_links();
        Ok(())
    }

    /// Removes the record, its paired key file and its live connections.
    fn forget_peer(&self, host: &str) -> anyhow::Result<()> {
        let peer = self.known_peer(host)?;
        let path = self.xhost_config_path();
        // Looked up first: matching by pinned key needs the peer record.
        self.remove_peer_remotes(host)?;
        Config::remove_cross_host_peer(&path, host)?;
        self.mirror_peers(|peers| {
            peers.remove(host);
        });
        self.close_peer_conns(host);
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
        remove_paired_key(&path, host, &peer)
    }
}

/// Deletes the key file pairing wrote for `host`. A hand-configured `token_file` is not ours.
fn remove_paired_key(
    config_path: &Path,
    host: &str,
    peer: &CrossHostPeerCfg,
) -> anyhow::Result<()> {
    let Some(file) = peer.token_file.as_deref().map(Path::new) else {
        return Ok(());
    };
    let dir = config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("tokens");
    if file != dir.join(format!("peer-{host}.token")) {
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
        XHostPeersOp::Revoke { host } => (
            Some(("peer_revoke", host)),
            if device(host) {
                shared.set_web_device_revoked(host, true)
            } else {
                shared.set_peer_revoked(host, true)
            },
        ),
        XHostPeersOp::Unrevoke { host } => (
            Some(("peer_unrevoke", host)),
            if device(host) {
                shared.set_web_device_revoked(host, false)
            } else {
                shared.set_peer_revoked(host, false)
            },
        ),
        XHostPeersOp::Rename { host, new_name } => (
            Some(("peer_rename", host)),
            if device(host) {
                Err(anyhow::anyhow!(tr!("Web 裝置無法重新命名")))
            } else {
                shared.rename_host(host, new_name)
            },
        ),
        XHostPeersOp::Forget { host } => (
            Some(("peer_forget", host)),
            if device(host) {
                shared.forget_web_device(host)
            } else {
                shared.forget_peer(host)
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

/// Withdraws the spawn trust of `host`. A shared-token host has nothing else to keep, so its
/// record goes with it. Returns whether the host was trusted.
fn untrust(shared: &Shared, host: &str) -> anyhow::Result<bool> {
    let cfg = shared.xhost_config();
    let Some(peer) = cfg.cross_host.peers.get(host).filter(|p| p.trusted) else {
        return Ok(false);
    };
    let path = shared.xhost_config_path();
    if peer.has_token() || peer.revoked {
        Config::clear_cross_host_peer_trusted(&path, host)?;
        shared.mirror_peers(|peers| {
            if let Some(peer) = peers.get_mut(host) {
                peer.trusted = false;
            }
        });
    } else {
        shared.forget_peer(host)?;
    }
    Ok(true)
}

/// Handles `Request::XHostTrust`: list or revoke hosts allowed to spawn without confirmation.
pub(crate) fn handle_xhost_trust(shared: &Arc<Shared>, reply: &ClientTx, revoke: Option<String>) {
    let Some(host) = revoke else {
        let hosts = trusted_hosts(&shared.xhost_config().cross_host);
        let msg = if hosts.is_empty() {
            tr!("目前沒有已信任的跨主機 spawn 來源")
        } else {
            tr!(
                "已信任的跨主機 spawn 來源：{hosts}",
                hosts = hosts.join(", ")
            )
        };
        let _ = reply.send(Frame::ok_note(msg));
        return;
    };
    let host = host.trim();
    if host.is_empty() {
        let _ = reply.send(Frame::error(tr!("主機名稱不可為空")));
        return;
    }
    let frame = match untrust(shared, host) {
        Ok(true) => {
            shared.audit(audit_entry("spawn_trust", "revoked", host, "", ""));
            Frame::ok_note(tr!(
                "已撤銷主機「{host}」的跨主機 spawn 永久信任",
                host = host
            ))
        }
        Ok(false) => Frame::ok_note(tr!("主機「{host}」不在永久信任清單中", host = host)),
        Err(e) => Frame::error(tr!("撤銷信任失敗：{e}", e = e)),
    };
    let _ = reply.send(frame);
}
