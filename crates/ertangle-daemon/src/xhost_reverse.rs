//! The reverse direction of a relay link (T181): the dialed daemon opens streams back over it,
//! so the dialer needs no listener. This file holds the inbound links requests can be sent over,
//! what serves them on the dialing side and the choice of link toward a host.

use std::io::BufReader;
use std::sync::Arc;
use std::time::Duration;

use ertangle_protocol::{decode_line, Frame, Request};
use tr::tr;

use crate::async_net::LinkHandle;
use crate::config::{Config, HostCfg};
use crate::noise::{decode_public_key, Pattern};
use crate::server::{read_line_capped, read_xfer_blob, serve_conn, spawn_writer, MAX_LINE_LEN};
use crate::xhost::audit_entry;
use crate::xhost_link::{unreachable_host, HostConn, Requests, StreamHandler, Verdict};
use crate::xhost_noise::{Identity, Session};
use crate::{client_channel, lock, AuthResult, ClientTx, ConnStream, Shared};

/// How often the daemon reconciles its kept-open links with the configuration.
const LINK_SYNC_INTERVAL: Duration = Duration::from_secs(5);

fn offline(host: &str) -> String {
    unreachable_host(host, &tr!("對方目前未連線至本機"))
}

/// Keeps an inbound link registered as a way back to its host for as long as it is served.
pub(crate) struct RouteGuard {
    shared: Arc<Shared>,
    route: Arc<Requests>,
}

impl RouteGuard {
    pub(crate) fn register(shared: &Arc<Shared>, peer: &str, link: LinkHandle) -> Self {
        let mut rt = lock(&shared.xhost);
        let timing = rt.timing.unwrap_or_default();
        let route = Arc::new(Requests::new(peer, link, false, &timing));
        rt.routes.push(route.clone());
        Self {
            shared: shared.clone(),
            route,
        }
    }
}

impl Drop for RouteGuard {
    fn drop(&mut self) {
        lock(&self.shared.xhost)
            .routes
            .retain(|r| !Arc::ptr_eq(r, &self.route));
        // Requests still holding the route fail now rather than at their timeout.
        self.route.link().close();
        self.shared
            .fail_pending_asks(self.route.host(), &offline(self.route.host()));
    }
}

/// The way chosen toward a host for one exchange.
pub(crate) enum HostLink {
    /// Our own link to its listener.
    Pooled(Arc<HostConn>),
    /// Its link to ours.
    Reverse(Arc<Requests>),
    /// It has no address and is not connected to us.
    Offline(String),
}

impl HostLink {
    /// Opens a stream to the host's daemon that behaves like a direct client connection.
    pub(crate) fn open_client(&self) -> Result<ConnStream, String> {
        match self {
            Self::Pooled(c) => c.open_client(),
            Self::Reverse(r) => r.open_client(),
            Self::Offline(e) => Err(e.clone()),
        }
    }

    pub(crate) fn request(&self, make: impl FnOnce(String) -> Request) -> Result<(), String> {
        self.request_ack(make).map(|_| ())
    }

    pub(crate) fn request_ack(&self, make: impl FnOnce(String) -> Request) -> Verdict {
        match self {
            Self::Pooled(c) => c.request_ack(make),
            Self::Reverse(r) => r.exchange(r.timeout(), make, None),
            Self::Offline(e) => Err(e.clone()),
        }
    }

    pub(crate) fn request_ack_timeout(
        &self,
        timeout: Duration,
        make: impl FnOnce(String) -> Request,
    ) -> Verdict {
        self.request_ack_blob(timeout, make, None)
    }

    pub(crate) fn request_ack_blob(
        &self,
        timeout: Duration,
        make: impl FnOnce(String) -> Request,
        blob: Option<Vec<u8>>,
    ) -> Verdict {
        match self {
            Self::Pooled(c) => c.request_ack_blob(timeout, make, blob),
            Self::Reverse(r) => r.exchange(timeout, make, blob),
            Self::Offline(e) => Err(e.clone()),
        }
    }
}

/// The paired host whose `[hosts]` record pins `key`.
fn peer_with_key(cfg: &Config, key: &[u8; 32]) -> Option<String> {
    cfg.hosts
        .iter()
        .find(|(_, p)| p.public_key.as_deref().and_then(decode_public_key).as_ref() == Some(key))
        .map(|(name, _)| name.clone())
}

impl Shared {
    /// The link to use toward `host`: our established connection, else its connection to us,
    /// else a new connection to its address.
    pub(crate) fn host_link(self: &Arc<Self>, host: &str, remote: &HostCfg) -> HostLink {
        let pooled = lock(&self.xhost).pool.get(host).cloned();
        let up =
            pooled.filter(|c| c.is_up() && c.same_target(&remote.addr, &self.link_auth(remote)));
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

    /// The newest inbound link of the paired host `host`.
    fn reverse_route(&self, host: &str) -> Option<Arc<Requests>> {
        let routes = lock(&self.xhost).routes.clone();
        routes
            .into_iter()
            .rev()
            .find(|r| r.host() == host && r.is_up())
    }

    /// What serves the streams the dialed host opens back; `key` is the one it must prove.
    pub(crate) fn reverse_handler(self: &Arc<Self>, key: [u8; 32]) -> StreamHandler {
        let weak = Arc::downgrade(self);
        Arc::new(move |stream| {
            if let Some(shared) = weak.upgrade() {
                if let Err(e) = shared.serve_reverse_stream(&key, stream) {
                    tracing::debug!("反向串流結束：{e}");
                }
            }
        })
    }

    /// Reads the requests of one stream the dialed host opened, one at a time.
    fn serve_reverse_stream(
        self: &Arc<Self>,
        key: &[u8; 32],
        stream: ConnStream,
    ) -> std::io::Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let blob_stream = stream.try_clone()?;
        let mut line = String::new();
        if read_line_capped(&mut reader, &mut line, MAX_LINE_LEN)? == 0 {
            return Ok(());
        }
        if matches!(
            decode_line::<Request>(line.trim()),
            Ok(Request::ClientStream)
        ) {
            return self.serve_reverse_client(key, stream, reader);
        }
        let (tx, rx) = client_channel(stream.try_clone().ok());
        spawn_writer(stream, rx);
        let mut first = true;
        loop {
            if !std::mem::replace(&mut first, false) {
                line.clear();
                if read_line_capped(&mut reader, &mut line, MAX_LINE_LEN)? == 0 {
                    return Ok(());
                }
            }
            let Ok(req) = decode_line::<Request>(line.trim()) else {
                continue;
            };
            let blob = match &req {
                Request::XferRelay {
                    blob_len: Some(len),
                    payload,
                    ..
                } => match read_xfer_blob(&mut reader, &blob_stream, *len, payload) {
                    Ok(blob) => Some(blob),
                    // The byte stream cannot be resynchronised after a bad blob.
                    Err(e) => {
                        tracing::warn!("二進位區塊被拒：{e}");
                        tx.send(Frame::error(tr!("二進位區塊被拒：{e}", e = e)));
                        return Ok(());
                    }
                },
                _ => None,
            };
            self.serve_reverse(key, req, blob, &tx);
        }
    }

    /// Serves a stream of our own link as a client connection of the host at its other end,
    /// exactly as if that host had dialed us.
    fn serve_reverse_client(
        self: &Arc<Self>,
        key: &[u8; 32],
        stream: ConnStream,
        reader: BufReader<ConnStream>,
    ) -> std::io::Result<()> {
        let Some(host) = peer_with_key(&self.xhost_config(), key) else {
            let mut entry = audit_entry("client_stream", "rejected", "", "", "reverse");
            entry.reason = Some("revoked".into());
            self.audit(entry);
            return Ok(());
        };
        let session = Session {
            identity: Identity::Peer(host),
            pattern: Pattern::IkLink,
        };
        self.open_as_client_stream(&stream, Some(&session), "reverse")?;
        serve_conn(Arc::clone(self), stream, reader, Some(session), true)
            .map_err(|e| std::io::Error::other(e.to_string()))
    }

    /// A request received over our own connection, authorized as if the host had dialed us.
    fn serve_reverse(
        self: &Arc<Self>,
        key: &[u8; 32],
        req: Request,
        blob: Option<Vec<u8>>,
        tx: &ClientTx,
    ) {
        let req_id = match &req {
            Request::BusRelay { req_id, .. } => req_id.clone(),
            Request::XferRelay { req_id, .. }
            | Request::XHostSpawnRelay { req_id, .. }
            | Request::XHostFetchRelay { req_id, .. }
            | Request::XHostKillRelay { req_id, .. }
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
                AuthResult::Peer { .. }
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
        let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match req {
            Request::XferRelay {
                origin_host,
                project_root,
                project_name,
                req_id,
                payload,
                blob_len: Some(_),
            } => self.handle_xfer_relay(
                tx,
                &origin_host,
                crate::xfer::ProjectRef {
                    root: &project_root,
                    name: project_name.as_deref(),
                },
                req_id,
                &payload,
                blob,
            ),
            req => self.handle(tx, req),
        }));
        if handled.is_err() {
            tracing::error!("處理反向請求時 panic");
            tx.send(Frame::relay_ack(
                req_id,
                false,
                Some(tr!("daemon 處理請求時發生內部錯誤")),
            ));
        }
    }

    /// Closes kept connections whose `[hosts]` record was disabled or removed, so disabling or
    /// forgetting a host ends both directions at once.
    pub(crate) fn retire_links(&self) {
        let cfg = self.xhost_config();
        let retired: Vec<Arc<HostConn>> = {
            let mut rt = lock(&self.xhost);
            let gone: Vec<String> = rt
                .pool
                .keys()
                .filter(|h| !cfg.hosts.get(*h).is_some_and(|r| r.enabled))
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
        for (name, remote) in &cfg.hosts {
            let wanted = remote.enabled && !remote.addr.is_empty() && remote.public_key.is_some();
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
