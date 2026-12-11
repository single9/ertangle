//! Web / phone devices paired with one-time links (T176): the pending pairing secrets, the
//! device records (token hashes only) and the live connections behind them.

use std::collections::HashMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::bail;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ertangle_core::now_millis;
use ertangle_protocol::PeerInfo;
use serde::{Deserialize, Serialize};
use tr::tr;

use crate::server::token_matches;
use crate::util::random_bytes;
use crate::xfer_codec::sha256_hex;
use crate::xhost::audit_entry;
use crate::{lock, ClientTx, Shared};

const DEVICES_FILE: &str = "web_devices.json";
/// `PeerInfo::source` of a Web device.
pub const WEB_DEVICE_KIND: &str = ertangle_protocol::WEB_DEVICE_SOURCE;
/// Prefix that tells a device id apart from a paired host name.
pub const WEB_DEVICE_PREFIX: &str = "web:";
/// How long a pairing link stays valid.
pub const PAIR_TTL_MS: u64 = 5 * 60 * 1000;
/// Unused pairing links kept at once; the oldest is dropped beyond this.
const MAX_PENDING: usize = 16;
const MAX_NAME_CHARS: usize = 60;
/// `last_seen` is written to disk at most this often per device.
const SEEN_WRITE_INTERVAL_MS: u64 = 60_000;

/// One paired device as stored on disk. The token itself is never stored.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Device {
    pub(crate) id: String,
    pub(crate) kind: String,
    pub(crate) name: String,
    pub(crate) token_sha256: String,
    pub(crate) created_ms: u64,
    #[serde(default)]
    pub(crate) last_seen_ms: Option<u64>,
    #[serde(default)]
    pub(crate) revoked: bool,
}

/// A freshly paired device and its token, which is returned to the browser once.
pub(crate) struct Paired {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) token: String,
}

/// An unused pairing link.
struct PendingSecret {
    /// SHA-256 of the secret.
    hash: String,
    expires_ms: u64,
}

/// A live WebSocket of a paired device.
struct WebConn {
    device: String,
    tx: ClientTx,
}

/// Runtime state of Web devices.
#[derive(Default)]
pub(crate) struct WebDevices {
    /// Unused pairing links.
    pending: Vec<PendingSecret>,
    devices: Vec<Device>,
    /// `None` keeps the records in memory only (tests).
    path: Option<PathBuf>,
    next_conn: u64,
    conns: HashMap<u64, WebConn>,
}

/// `N` bytes from the OS random source, base64url encoded.
fn random_text<const N: usize>() -> anyhow::Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(random_bytes::<N>()?))
}

fn clean_name(raw: &str) -> String {
    let name: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    let name = name.trim();
    if name.is_empty() {
        "Web".to_string()
    } else {
        name.to_string()
    }
}

fn save(path: Option<&Path>, devices: &[Device]) -> anyhow::Result<()> {
    let Some(path) = path else {
        return Ok(());
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(serde_json::to_string(devices)?.as_bytes())?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

impl WebDevices {
    fn load(&mut self, state_dir: &Path) {
        let path = state_dir.join(DEVICES_FILE);
        match std::fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str(&raw) {
                Ok(devices) => self.devices = devices,
                Err(e) => tracing::warn!("讀取 {path:?} 失敗：{e}"),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!("讀取 {path:?} 失敗：{e}"),
        }
        self.path = Some(path);
    }

    fn persist(&self) -> anyhow::Result<()> {
        save(self.path.as_deref(), &self.devices)
    }

    /// Issues a single-use pairing secret valid for [`PAIR_TTL_MS`].
    fn issue(&mut self, now_ms: u64) -> anyhow::Result<String> {
        let secret = random_text::<16>()?;
        self.pending.retain(|p| p.expires_ms > now_ms);
        if self.pending.len() >= MAX_PENDING {
            self.pending.remove(0);
        }
        self.pending.push(PendingSecret {
            hash: sha256_hex(secret.as_bytes()),
            expires_ms: now_ms.saturating_add(PAIR_TTL_MS),
        });
        Ok(secret)
    }

    /// Consumes `secret` and creates a device record; `None` when unknown or expired.
    fn pair(&mut self, secret: &str, name: &str, now_ms: u64) -> anyhow::Result<Option<Paired>> {
        self.pending.retain(|p| p.expires_ms > now_ms);
        let hash = sha256_hex(secret.as_bytes());
        let found = self
            .pending
            .iter()
            .position(|p| token_matches(Some(&hash), &p.hash));
        let Some(index) = found else {
            return Ok(None);
        };
        self.pending.remove(index);
        let token = random_text::<32>()?;
        let id: String = sha256_hex(random_text::<16>()?.as_bytes())
            .chars()
            .take(8)
            .collect();
        let name = clean_name(name);
        self.devices.push(Device {
            id: id.clone(),
            kind: WEB_DEVICE_KIND.to_string(),
            name: name.clone(),
            token_sha256: sha256_hex(token.as_bytes()),
            created_ms: now_ms,
            last_seen_ms: Some(now_ms),
            revoked: false,
        });
        if let Err(e) = self.persist() {
            self.devices.pop();
            return Err(e);
        }
        Ok(Some(Paired { id, name, token }))
    }

    /// The id of the active device owning `token`; updates its `last_seen`.
    fn authenticate(&mut self, token: &str, now_ms: u64) -> Option<String> {
        let hash = sha256_hex(token.as_bytes());
        let device = self
            .devices
            .iter_mut()
            .find(|d| !d.revoked && token_matches(Some(&hash), &d.token_sha256))?;
        let due = device
            .last_seen_ms
            .is_none_or(|at| now_ms.saturating_sub(at) >= SEEN_WRITE_INTERVAL_MS);
        let id = device.id.clone();
        if due {
            device.last_seen_ms = Some(now_ms);
            if let Err(e) = self.persist() {
                tracing::warn!("寫入 Web 裝置清單失敗：{e}");
            }
        }
        Some(id)
    }

    fn is_active(&self, id: &str) -> bool {
        self.devices.iter().any(|d| d.id == id && !d.revoked)
    }

    /// Resolves `web:<id>`, `<id>` or an unambiguous device name to an id.
    fn resolve(&self, target: &str) -> anyhow::Result<String> {
        let id = target.strip_prefix(WEB_DEVICE_PREFIX).unwrap_or(target);
        if let Some(d) = self.devices.iter().find(|d| d.id == id) {
            return Ok(d.id.clone());
        }
        let mut named = self.devices.iter().filter(|d| d.name == target);
        match (named.next(), named.next()) {
            (Some(d), None) => Ok(d.id.clone()),
            (Some(_), Some(_)) => bail!(tr!(
                "有多個名為「{name}」的 Web 裝置，請改用 id",
                name = target
            )),
            _ => bail!(tr!("沒有 Web 裝置「{name}」", name = target)),
        }
    }

    fn set_revoked(&mut self, id: &str, revoked: bool) -> anyhow::Result<()> {
        if let Some(d) = self.devices.iter_mut().find(|d| d.id == id) {
            d.revoked = revoked;
        }
        self.persist()
    }

    fn forget(&mut self, id: &str) -> anyhow::Result<()> {
        self.devices.retain(|d| d.id != id);
        self.persist()
    }

    fn conns_of(&self, id: &str) -> Vec<ClientTx> {
        self.conns
            .values()
            .filter(|c| c.device == id)
            .map(|c| c.tx.clone())
            .collect()
    }

    fn infos(&self) -> Vec<PeerInfo> {
        self.devices
            .iter()
            .map(|d| PeerInfo {
                host: format!("{WEB_DEVICE_PREFIX}{}", d.id),
                name: Some(d.name.clone()),
                full_control: true,
                revoked: d.revoked,
                has_token: true,
                connected: self.conns.values().any(|c| c.device == d.id),
                last_seen_ms: d.last_seen_ms,
                paired_at: Some(d.created_ms),
                source: Some(WEB_DEVICE_KIND.to_string()),
                ..Default::default()
            })
            .collect()
    }
}

/// How a `/api/pair`, WebSocket or HTTP credential was accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WebAuth {
    /// The daemon's long-lived remote token (`[web].accept_master_token`).
    Master,
    /// A paired device, by id.
    Device(String),
}

impl Shared {
    /// Daemon start: loads the paired Web devices.
    pub(crate) fn init_web_devices(&self, state_dir: &Path) {
        lock(&self.xhost).web.load(state_dir);
    }

    pub(crate) fn accepts_master_token(&self) -> bool {
        self.xhost_config().web.accept_master_token.unwrap_or(true)
    }

    /// Whether the Web server must see a token before serving files or WebSocket frames.
    pub(crate) fn web_requires_auth(&self) -> bool {
        self.auth_token().is_some() || !self.accepts_master_token()
    }

    /// Checks a token presented to the Web server.
    pub(crate) fn authenticate_web(&self, given: Option<&str>) -> Option<WebAuth> {
        let given = given?;
        if self.accepts_master_token()
            && self
                .auth_token()
                .is_some_and(|expected| token_matches(Some(given), &expected))
        {
            return Some(WebAuth::Master);
        }
        lock(&self.xhost)
            .web
            .authenticate(given, now_millis())
            .map(WebAuth::Device)
    }

    pub(crate) fn issue_web_pair_secret(&self) -> anyhow::Result<String> {
        lock(&self.xhost).web.issue(now_millis())
    }

    /// Exchanges a pairing secret for a device token; `None` when the secret is not valid.
    pub(crate) fn pair_web_device(
        &self,
        secret: &str,
        name: &str,
    ) -> anyhow::Result<Option<Paired>> {
        let paired = lock(&self.xhost).web.pair(secret, name, now_millis())?;
        if let Some(p) = &paired {
            self.audit(audit_entry("web_pair", "ok", &p.name, "", ""));
        }
        Ok(paired)
    }

    /// Tracks a live WebSocket of a device so that revoking can close it.
    pub(crate) fn bind_web_conn(&self, device: &str, tx: &ClientTx) -> u64 {
        let mut rt = lock(&self.xhost);
        let conn = rt.web.next_conn;
        rt.web.next_conn = conn.wrapping_add(1);
        rt.web.conns.insert(
            conn,
            WebConn {
                device: device.to_string(),
                tx: tx.clone(),
            },
        );
        conn
    }

    pub(crate) fn unbind_web_conn(&self, conn: u64) {
        lock(&self.xhost).web.conns.remove(&conn);
    }

    pub(crate) fn web_device_active(&self, id: &str) -> bool {
        lock(&self.xhost).web.is_active(id)
    }

    pub(crate) fn web_device_infos(&self) -> Vec<PeerInfo> {
        lock(&self.xhost).web.infos()
    }

    /// Revokes (or restores) a device by `web:<id>`, id or name; revoking closes its sockets.
    pub(crate) fn set_web_device_revoked(&self, target: &str, revoked: bool) -> anyhow::Result<()> {
        let (result, closing) = {
            let mut rt = lock(&self.xhost);
            let id = rt.web.resolve(target)?;
            let result = rt.web.set_revoked(&id, revoked);
            let closing = if revoked {
                rt.web.conns_of(&id)
            } else {
                Vec::new()
            };
            (result, closing)
        };
        for tx in closing {
            tx.disconnect();
        }
        result
    }

    pub(crate) fn forget_web_device(&self, target: &str) -> anyhow::Result<()> {
        let (result, closing) = {
            let mut rt = lock(&self.xhost);
            let id = rt.web.resolve(target)?;
            let closing = rt.web.conns_of(&id);
            (rt.web.forget(&id), closing)
        };
        for tx in closing {
            tx.disconnect();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_is_single_use_and_expires() {
        let mut web = WebDevices::default();
        let secret = web.issue(1_000).unwrap();
        assert!(URL_SAFE_NO_PAD.decode(&secret).unwrap().len() >= 16);
        assert!(web.pair("wrong", "p", 1_000).unwrap().is_none());
        assert!(web.pair(&secret, "p", 1_000).unwrap().is_some());
        assert!(web.pair(&secret, "p", 1_000).unwrap().is_none(), "reused");

        let late = web.issue(1_000).unwrap();
        assert!(web.pair(&late, "p", 1_000 + PAIR_TTL_MS).unwrap().is_none());
    }

    #[test]
    fn record_holds_only_a_hash_and_survives_reload() {
        let dir = ertangle_test_support::temp_dir("web_devices");
        let mut web = WebDevices::default();
        web.load(&dir);
        let secret = web.issue(1).unwrap();
        let paired = web.pair(&secret, " ph\u{7}one ", 2).unwrap().unwrap();
        assert_eq!(paired.name, "phone");
        let raw = std::fs::read_to_string(dir.join(DEVICES_FILE)).unwrap();
        assert!(!raw.contains(&paired.token) && !raw.contains(&secret));
        assert!(raw.contains(&sha256_hex(paired.token.as_bytes())));
        assert!(raw.contains(WEB_DEVICE_KIND));

        let mut reloaded = WebDevices::default();
        reloaded.load(&dir);
        assert_eq!(reloaded.authenticate(&paired.token, 3), Some(paired.id));
    }

    #[test]
    fn pairing_rolls_back_when_the_record_cannot_be_saved() {
        let dir = ertangle_test_support::temp_dir("web_devices_rollback");
        let blocker = dir.join("not-a-dir");
        std::fs::write(&blocker, "x").unwrap();
        let mut web = WebDevices {
            path: Some(blocker.join(DEVICES_FILE)),
            ..Default::default()
        };
        let secret = web.issue(1).unwrap();
        assert!(web.pair(&secret, "phone", 1).is_err());
        assert!(web.devices.is_empty());
    }

    #[test]
    fn revoked_devices_fail_to_authenticate_and_names_resolve() {
        let mut web = WebDevices::default();
        let a = web.issue(1).unwrap();
        let a = web.pair(&a, "phone", 1).unwrap().unwrap();
        let b = web.issue(1).unwrap();
        let b = web.pair(&b, "phone", 1).unwrap().unwrap();
        assert!(web.resolve("phone").is_err(), "ambiguous name");
        assert!(web.resolve("nope").is_err());
        assert_eq!(web.resolve(&format!("web:{}", b.id)).unwrap(), b.id);
        web.set_revoked(&a.id, true).unwrap();
        assert_eq!(web.authenticate(&a.token, 2), None);
        assert!(!web.is_active(&a.id));
        web.forget(&a.id).unwrap();
        assert_eq!(web.resolve("phone").unwrap(), b.id);
    }
}
