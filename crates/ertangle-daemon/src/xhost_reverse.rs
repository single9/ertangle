//! The reverse direction of a relay connection (T181): the dialed daemon sends requests back over
//! it, so the dialer needs no listener. This file holds the routes of both ends and the choice of
//! link toward a host; framing and request matching live in [`crate::xhost_mux`].

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ertangle_protocol::{Frame, Request};
use tr::tr;

use crate::config::{Config, RemoteHostCfg};
use crate::noise::decode_public_key;
use crate::xhost::audit_entry;
use crate::xhost_mux::{Mux, Verdict};
use crate::xhost_noise::Identity;
use crate::xhost_pool::{HostConn, ReverseHandler};
use crate::{lock, AuthResult, ClientTx, Shared};

/// How long a reverse-capable inbound connection may stay silent. The dialer pings whenever it
/// has heard nothing for the heartbeat interval (15 s), so silence means it is gone.
pub(crate) const REVERSE_IDLE: Duration = Duration::from_secs(60);
/// How often the daemon reconciles its kept-open links with the configuration.
const LINK_SYNC_INTERVAL: Duration = Duration::from_secs(5);

/// One authenticated inbound peer connection, usable as a way back to that peer.
pub(crate) struct ReverseRoute {
    /// Name of the peer in `[cross_host.peers]`.
    peer: String,
    tx: ClientTx,
    mux: Mutex<Mux>,
    timeout: Duration,
    closed: AtomicBool,
}

impl ReverseRoute {
    fn offline(&self) -> String {
        offline(&self.peer)
    }

    /// Sends the request built by `make` back to the dialer and waits for its reply.
    fn request_ack(&self, timeout: Duration, make: impl FnOnce(String) -> Request) -> Verdict {
        let (req_id, rx) = {
            let mut mux = lock(&self.mux);
            // Checked under the lock `close` drains with, so no slot is left behind.
            if self.closed.load(Ordering::SeqCst) {
                return Err(self.offline());
            }
            mux.register()
        };
        let frame = Frame::RelayRequest {
            request: Box::new(make(req_id.clone())),
        };
        if !self.tx.send(frame) {
            lock(&self.mux).forget(&req_id);
            return Err(self.offline());
        }
        rx.recv_timeout(timeout).unwrap_or_else(|_| {
            lock(&self.mux).forget(&req_id);
            Err(tr!("主機「{h}」未在時限內回覆 (timed_out)", h = self.peer))
        })
    }

    /// Delivers a [`Request::RelayReply`] to whoever sent the request.
    pub(crate) fn resolve(&self, req_id: &str, ok: bool, message: Option<String>) {
        let verdict = if ok {
            Ok(message)
        } else {
            Err(tr!(
                "主機「{h}」拒絕：{m}",
                h = self.peer,
                m = message.unwrap_or_default()
            ))
        };
        if !lock(&self.mux).resolve(req_id, verdict) {
            tracing::warn!(host = %self.peer, %req_id, "收到未知請求 ID 的回覆，已忽略");
        }
    }
}

fn offline(host: &str) -> String {
    tr!(
        "主機「{h}」無法連線，訊息未送達 (不排隊、不重試): {e}",
        h = host,
        e = tr!("對方目前未連線至本機")
    )
}

/// Keeps a [`ReverseRoute`] registered for as long as its connection is served.
pub(crate) struct RouteGuard {
    shared: Arc<Shared>,
    route: Arc<ReverseRoute>,
}

impl RouteGuard {
    pub(crate) fn register(shared: &Arc<Shared>, peer: &str, tx: &ClientTx) -> Self {
        let mut rt = lock(&shared.xhost);
        let route = Arc::new(ReverseRoute {
            peer: peer.to_string(),
            tx: tx.clone(),
            mux: Mutex::default(),
            timeout: rt.timing.unwrap_or_default().request,
            closed: AtomicBool::new(false),
        });
        rt.routes.push(route.clone());
        Self {
            shared: shared.clone(),
            route,
        }
    }

    pub(crate) fn route(&self) -> &ReverseRoute {
        &self.route
    }
}

impl Drop for RouteGuard {
    fn drop(&mut self) {
        lock(&self.shared.xhost)
            .routes
            .retain(|r| !Arc::ptr_eq(r, &self.route));
        let reason = self.route.offline();
        {
            let mut mux = lock(&self.route.mux);
            self.route.closed.store(true, Ordering::SeqCst);
            mux.fail_all(&reason);
        }
        let cfg = self.shared.xhost_config();
        let mut names = cfg.remotes_of_peer(&self.route.peer);
        if !names.contains(&self.route.peer) {
            names.push(self.route.peer.clone());
        }
        for name in names {
            self.shared.fail_pending_asks(&name, &reason);
        }
    }
}

/// The way chosen toward a host for one exchange.
pub(crate) enum HostLink {
    /// Our own connection to its listener.
    Pooled(Arc<HostConn>),
    /// Its connection to ours.
    Reverse(Arc<ReverseRoute>),
    /// It has no address and is not connected to us.
    Offline(String),
}

impl HostLink {
    pub(crate) fn request(&self, make: impl FnOnce(String) -> Request) -> Result<(), String> {
        self.request_ack(make).map(|_| ())
    }

    pub(crate) fn request_ack(&self, make: impl FnOnce(String) -> Request) -> Verdict {
        match self {
            Self::Pooled(c) => c.request_ack(make),
            Self::Reverse(r) => r.request_ack(r.timeout, make),
            Self::Offline(e) => Err(e.clone()),
        }
    }

    pub(crate) fn request_ack_timeout(
        &self,
        timeout: Duration,
        make: impl FnOnce(String) -> Request,
    ) -> Verdict {
        match self {
            Self::Pooled(c) => c.request_ack_timeout(timeout, make),
            Self::Reverse(r) => r.request_ack(timeout, make),
            Self::Offline(e) => Err(e.clone()),
        }
    }

    /// The reverse direction carries lines only, so it never takes binary chunks.
    pub(crate) fn peer_binary(&self) -> bool {
        matches!(self, Self::Pooled(c) if c.peer_binary())
    }

    pub(crate) fn request_ack_blob(
        &self,
        make: impl FnOnce(String) -> Request,
        blob: Option<Vec<u8>>,
    ) -> Verdict {
        match (self, blob) {
            (Self::Pooled(c), blob) => c.request_ack_blob(make, blob),
            (_, None) => self.request_ack(make),
            (_, Some(_)) => Err(tr!("此連線不支援二進位區塊")),
        }
    }
}

/// The paired host whose `[cross_host.peers]` record pins `key`.
fn peer_with_key(cfg: &Config, key: &[u8; 32]) -> Option<String> {
    cfg.cross_host
        .peers
        .iter()
        .find(|(_, p)| p.public_key.as_deref().and_then(decode_public_key).as_ref() == Some(key))
        .map(|(name, _)| name.clone())
}

impl Shared {
    /// The link to use toward `host`: our established connection, else its connection to us,
    /// else a new connection to its address.
    pub(crate) fn host_link(self: &Arc<Self>, host: &str, remote: &RemoteHostCfg) -> HostLink {
        let pooled = lock(&self.xhost).pool.get(host).cloned();
        let up = pooled
            .filter(|c| c.is_up() && c.same_target(&remote.addr, &self.link_auth(host, remote)));
        if let Some(c) = up {
            return HostLink::Pooled(c);
        }
        if let Some(route) = self.reverse_route(host) {
            return HostLink::Reverse(route);
        }
        if remote.addr.is_empty() {
            return HostLink::Offline(offline(host));
        }
        HostLink::Pooled(self.host_conn(host, remote))
    }

    /// The newest inbound connection of the peer that `[remotes.<host>]` leads to.
    fn reverse_route(&self, host: &str) -> Option<Arc<ReverseRoute>> {
        let cfg = self.xhost_config();
        let routes = lock(&self.xhost).routes.clone();
        routes
            .into_iter()
            .rev()
            .find(|r| r.peer == host || cfg.remotes_of_peer(&r.peer).iter().any(|n| n == host))
    }

    /// What serves the requests the dialed host sends back; `key` is the one it must prove.
    pub(crate) fn reverse_handler(self: &Arc<Self>, key: [u8; 32]) -> ReverseHandler {
        let weak = Arc::downgrade(self);
        Arc::new(move |req, tx| {
            if let Some(shared) = weak.upgrade() {
                shared.serve_reverse(&key, req, tx);
            }
        })
    }

    /// A request received over our own connection, authorized as if the host had dialed us.
    fn serve_reverse(self: &Arc<Self>, key: &[u8; 32], req: Request, tx: &ClientTx) {
        let req_id = match &req {
            Request::BusRelay { req_id, .. } => req_id.clone(),
            Request::XferRelay {
                req_id,
                blob_len: None,
                ..
            }
            | Request::XHostSpawnRelay { req_id, .. }
            | Request::XHostFetchRelay { req_id, .. }
            | Request::XHostKillRelay { req_id, .. }
            | Request::XHostPairRelay { req_id, .. }
            | Request::RelayPing { req_id } => Some(req_id.clone()),
            _ => None,
        };
        let Some(req_id) = req_id else {
            // Only relay requests travel this way; anything else has no id to answer.
            let mut entry = audit_entry("relay_gate", "rejected", "", "", "");
            entry.reason = Some("reverse_relay_only".into());
            self.audit(entry);
            return;
        };
        let host = peer_with_key(&self.xhost_config(), key);
        let authenticated = host.filter(|h| {
            matches!(
                self.authenticate_noise(&Identity::Peer(h.clone())),
                AuthResult::PeerToken { .. }
            )
        });
        let Some(host) = authenticated else {
            let mut entry = audit_entry("relay_auth", "rejected", "", "", "");
            entry.reason = Some("revoked".into());
            self.audit(entry);
            // The link may be gone already.
            tx.send(Frame::relay_ack(
                req_id,
                false,
                Some(tr!("遠端認證失敗：token 不符")),
            ));
            return;
        };
        tx.set_peer_host(&host);
        let _english = ertangle_core::i18n::agent_scope();
        // As on the listener: a panicking request must not take the link down.
        let handled =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.handle(tx, req)));
        if handled.is_err() {
            tracing::error!("處理反向請求時 panic");
            tx.send(Frame::relay_ack(
                req_id,
                false,
                Some(tr!("daemon 處理請求時發生內部錯誤")),
            ));
        }
    }

    /// Closes kept connections whose `[remotes]` entry was disabled or removed, so revoking or
    /// forgetting a host ends both directions at once.
    pub(crate) fn retire_links(&self) {
        let cfg = self.xhost_config();
        let retired: Vec<Arc<HostConn>> = {
            let mut rt = lock(&self.xhost);
            let gone: Vec<String> = rt
                .pool
                .keys()
                .filter(|h| !cfg.remotes.get(*h).is_some_and(|r| r.enabled))
                .cloned()
                .collect();
            gone.iter().filter_map(|h| rt.pool.remove(h)).collect()
        };
        for conn in retired {
            conn.close();
        }
    }

    /// Opens a connection to every paired host we have an address for, so it can reach us
    /// whenever we are online, not only after we first talked to it.
    pub(crate) fn sync_links(self: &Arc<Self>) {
        self.retire_links();
        let cfg = self.xhost_config();
        for (name, remote) in &cfg.remotes {
            let wanted = remote.enabled
                && !remote.addr.is_empty()
                && remote.public_key.is_some()
                && cfg.paired_peer_of_remote(name).is_some();
            if wanted {
                // Creating (or keeping) the pooled connection is all that is needed.
                self.host_conn(name, remote);
            }
        }
    }

    /// Runs [`Self::sync_links`] periodically for the life of the daemon.
    pub(crate) fn start_link_keeper(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name("xhost-links".into())
            .spawn(move || {
                while let Some(shared) = weak.upgrade() {
                    shared.sync_links();
                    drop(shared);
                    std::thread::sleep(LINK_SYNC_INTERVAL);
                }
            });
        if let Err(e) = spawned {
            tracing::warn!("無法啟動跨主機連線維持執行緒：{e}");
        }
    }
}
