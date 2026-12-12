//! Persistent cross-host relay connections (T152b).
//!
//! One long-lived TCP connection per registered remote host, owned by a manager thread that
//! connects, reads acknowledgements, sends heartbeats and reconnects with exponential backoff.
//! Requests are multiplexed by request id (`Request::BusRelay.req_id` / `Frame::RelayAck`), so
//! messages, ask replies and later transfer chunks share the connection. An offline host fails
//! immediately (no queue); a disconnect fails every in-flight request at once.

use crate::async_net::wire::WINDOW_BULK;
use crate::async_net::{self, LinkHandle, NetRuntime};
use crate::client::ConnStream;
use crate::noise::{derive_psk, StaticKey};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::ToSocketAddrs;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::xhost::RELAY_CLIENT;
use crate::xhost_mux::{Mux, Verdict};
use crate::{client_channel, lock, ClientTx};
use ertangle_protocol::{decode_line, encode_line, Frame, Request};
use tr::tr;

/// Timing knobs; tests shrink them, production uses [`Timing::default`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    /// TCP connect and write timeout.
    pub(crate) io: Duration,
    /// How long one request waits for its acknowledgement.
    pub(crate) request: Duration,
    /// Idle time before a heartbeat ping is sent.
    pub(crate) heartbeat_interval: Duration,
    /// Silence after a ping before the connection is declared dead.
    pub(crate) heartbeat_timeout: Duration,
    /// First reconnect delay.
    pub(crate) backoff_base: Duration,
    /// Reconnect delay ceiling.
    pub(crate) backoff_max: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            io: Duration::from_secs(5),
            request: Duration::from_secs(5),
            heartbeat_interval: Duration::from_secs(15),
            heartbeat_timeout: Duration::from_secs(10),
            backoff_base: Duration::from_secs(1),
            backoff_max: Duration::from_secs(30),
        }
    }
}

/// Doubles `prev`, capped at `t.backoff_max`.
pub(crate) fn next_backoff(prev: Duration, t: &Timing) -> Duration {
    prev.saturating_mul(2).min(t.backoff_max)
}

/// Callback invoked (from the manager thread) with the reason when an established link drops.
pub(crate) type OnDown = Arc<dyn Fn(&str) + Send + Sync>;

enum Phase {
    Connecting,
    Up,
    Down { retry_at: Instant, reason: String },
}

/// Serves one request the dialed host sent back, answering on the given channel.
pub(crate) type ReverseHandler = Arc<dyn Fn(Request, &ClientTx) + Send + Sync>;

struct Link {
    phase: Phase,
    mux: Mux,
    closed: bool,
    /// Successful connections so far (observability and tests).
    connects: u64,
    /// Acks whose request id matched nothing in flight.
    mismatched: u64,
}

/// Credentials of one host link. Not `Debug`: it holds the token.
#[derive(Default)]
pub(crate) struct LinkAuth {
    pub(crate) token: Option<String>,
    pub(crate) remote_key: Mutex<Option<[u8; 32]>>,
    pub(crate) local_key: Option<Arc<StaticKey>>,
    /// The runtime the link runs on.
    pub(crate) net: Option<Arc<NetRuntime>>,
    /// Set when the host may send requests back over this connection (needs a pinned key).
    pub(crate) on_request: Option<ReverseHandler>,
}

impl From<Option<String>> for LinkAuth {
    fn from(token: Option<String>) -> Self {
        Self {
            token,
            ..Self::default()
        }
    }
}

struct Inner {
    host: String,
    addr: String,
    auth: LinkAuth,
    timing: Timing,
    link: Mutex<Link>,
    cv: Condvar,
    /// The established link; dropping it closes it.
    link_handle: Mutex<Option<LinkHandle>>,
    /// Write half of the control stream; the mutex also serializes whole-line writes from concurrent senders.
    writer: Mutex<Option<ConnStream>>,
    /// Requests from the host, queued for the thread that serves them.
    inbound: Mutex<Option<Sender<Request>>>,
    on_down: OnDown,
}

/// Handle to one host's connection; dropping it closes the connection and stops the manager.
pub(crate) struct HostConn {
    inner: Arc<Inner>,
}

impl Drop for HostConn {
    fn drop(&mut self) {
        self.close();
    }
}

impl HostConn {
    /// Starts the manager thread; the first connection attempt runs in the background.
    pub(crate) fn spawn(
        host: &str,
        addr: &str,
        auth: impl Into<LinkAuth>,
        timing: Timing,
        on_down: OnDown,
    ) -> Self {
        let inner = Arc::new(Inner {
            host: host.to_string(),
            addr: addr.trim().to_string(),
            auth: auth.into(),
            timing,
            link: Mutex::new(Link {
                phase: Phase::Connecting,
                mux: Mux::default(),
                closed: false,
                connects: 0,
                mismatched: 0,
            }),
            cv: Condvar::new(),
            link_handle: Mutex::new(None),
            writer: Mutex::new(None),
            inbound: Mutex::new(None),
            on_down,
        });
        let worker = inner.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("xhost-{host}"))
            .spawn(move || worker.run());
        if let Err(e) = spawned {
            let mut link = lock(&inner.link);
            link.phase = Phase::Down {
                retry_at: Instant::now() + timing.backoff_max,
                reason: e.to_string(),
            };
        }
        Self { inner }
    }

    /// Whether this handle was built for the same endpoint and credentials.
    pub(crate) fn same_target(&self, addr: &str, auth: &LinkAuth) -> bool {
        self.inner.addr == addr.trim() && self.inner.auth.token == auth.token
    }

    /// Closes the connection for good; the manager thread ends.
    pub(crate) fn close(&self) {
        lock(&self.inner.link).closed = true;
        self.inner.cv.notify_all();
        self.inner.shutdown_socket();
    }

    /// Whether the connection is established right now.
    pub(crate) fn is_up(&self) -> bool {
        matches!(lock(&self.inner.link).phase, Phase::Up)
    }

    /// Successful connections so far.
    #[cfg(test)]
    pub(crate) fn connects(&self) -> u64 {
        lock(&self.inner.link).connects
    }

    /// Simulates a network drop.
    #[cfg(test)]
    pub(crate) fn kill_for_test(&self) {
        self.inner.shutdown_socket();
    }

    /// Acks that matched no in-flight request id.
    #[cfg(test)]
    pub(crate) fn mismatched(&self) -> u64 {
        lock(&self.inner.link).mismatched
    }

    /// Sends the request built by `make` (given a fresh request id) and waits for its ack.
    /// Fails immediately when the host is down; fails as soon as the link drops mid-flight.
    #[cfg(test)]
    pub(crate) fn request(&self, make: impl FnOnce(String) -> Request) -> Result<(), String> {
        self.request_ack(make).map(|_| ())
    }

    /// Like [`Self::request`] but returns the acknowledgement's `message` (used by transfers).
    pub(crate) fn request_ack(&self, make: impl FnOnce(String) -> Request) -> Verdict {
        self.request_ack_blob(make, None)
    }

    /// Like [`Self::request_ack`] with a custom timeout (e.g. remote spawn awaiting human confirm).
    pub(crate) fn request_ack_timeout(
        &self,
        timeout: Duration,
        make: impl FnOnce(String) -> Request,
    ) -> Verdict {
        self.request_ack_blob_timeout(timeout, make, None)
    }

    /// Like [`Self::request_ack`], writing `blob` raw right after the request line (the request
    /// must carry its length). Line and blob go out under one lock so frames never interleave.
    pub(crate) fn request_ack_blob(
        &self,
        make: impl FnOnce(String) -> Request,
        blob: Option<Vec<u8>>,
    ) -> Verdict {
        self.request_ack_blob_timeout(self.inner.timing.request, make, blob)
    }

    fn request_ack_blob_timeout(
        &self,
        timeout: Duration,
        make: impl FnOnce(String) -> Request,
        blob: Option<Vec<u8>>,
    ) -> Verdict {
        let inner = &self.inner;
        let (req_id, rx) = inner.register()?;
        let line = match encode_line(&make(req_id.clone())) {
            Ok(l) => l,
            Err(e) => {
                lock(&inner.link).mux.forget(&req_id);
                return Err(e.to_string());
            }
        };
        if let Err(e) = inner.write_frame(&line, blob.as_deref()) {
            lock(&inner.link).mux.forget(&req_id);
            inner.shutdown_socket();
            return Err(inner.offline(&e));
        }
        match rx.recv_timeout(timeout) {
            Ok(v) => v,
            Err(RecvTimeoutError::Timeout) => {
                lock(&inner.link).mux.forget(&req_id);
                Err(tr!("主機「{h}」未在時限內回覆 (timed_out)", h = inner.host))
            }
            Err(RecvTimeoutError::Disconnected) => Err(inner.offline(&"link closed")),
        }
    }
}

impl Inner {
    fn offline(&self, e: &dyn std::fmt::Display) -> String {
        tr!(
            "主機「{h}」無法連線，訊息未送達 (不排隊、不重試): {e}",
            h = self.host,
            e = e
        )
    }

    fn dropped(&self, reason: &str) -> String {
        tr!(
            "主機「{h}」已斷線 (timed_out，不自動重試): {r}",
            h = self.host,
            r = reason
        )
    }

    fn shutdown_socket(&self) {
        // Closing the link first releases a writer blocked on the stream.
        if let Some(link) = lock(&self.link_handle).as_ref() {
            link.close();
        }
        if let Some(s) = lock(&self.writer).as_ref() {
            // Wakes the blocked reader; the socket may already be closed.
            s.shutdown();
        }
    }

    fn write_line(&self, line: &str) -> Result<(), String> {
        self.write_frame(line, None)
    }

    fn write_frame(&self, line: &str, blob: Option<&[u8]>) -> Result<(), String> {
        let mut guard = lock(&self.writer);
        let s = guard.as_mut().ok_or_else(|| "not connected".to_string())?;
        s.write_all(line.as_bytes())
            .and_then(|()| blob.map_or(Ok(()), |b| s.write_all(b)))
            .and_then(|()| s.flush())
            .map_err(|e| e.to_string())
    }

    /// Reserves a request id and its reply slot, or fails fast when the host is not up.
    fn register(&self) -> Result<(String, Receiver<Verdict>), String> {
        let deadline = Instant::now() + self.timing.io + Duration::from_secs(1);
        let mut link = lock(&self.link);
        while matches!(link.phase, Phase::Connecting) && !link.closed {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            link = self
                .cv
                .wait_timeout(link, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        match &link.phase {
            Phase::Up => {}
            Phase::Connecting => return Err(self.offline(&"connect timed out")),
            Phase::Down { retry_at, reason } => {
                let wait = retry_at.saturating_duration_since(Instant::now()).as_secs();
                return Err(self.offline(&tr!("{r}；約 {s} 秒後重試連線", r = reason, s = wait)));
            }
        }
        Ok(link.mux.register())
    }

    fn is_closed(&self) -> bool {
        lock(&self.link).closed
    }

    /// Manager loop: connect, serve, back off, repeat until closed.
    fn run(self: Arc<Self>) {
        let mut delay = self.timing.backoff_base;
        while !self.is_closed() {
            match self.connect() {
                Ok(stream) => {
                    let reason = self.serve(stream);
                    delay = self.timing.backoff_base;
                    self.go_down(&reason, delay, true);
                }
                Err(e) => {
                    self.go_down(&e, delay, false);
                    delay = next_backoff(delay, &self.timing);
                }
            }
            self.sleep_until_retry();
        }
    }

    fn sleep_until_retry(&self) {
        let mut link = lock(&self.link);
        loop {
            let Phase::Down { retry_at, .. } = &link.phase else {
                return;
            };
            let now = Instant::now();
            if link.closed || now >= *retry_at {
                break;
            }
            let wait = *retry_at - now;
            link = self
                .cv
                .wait_timeout(link, wait)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        if !link.closed {
            link.phase = Phase::Connecting;
        }
    }

    fn connect(self: &Arc<Self>) -> Result<ConnStream, String> {
        let sock = self
            .addr
            .to_socket_addrs()
            .map_err(|e| e.to_string())?
            .next()
            .ok_or_else(|| "no address".to_string())?;
        let auth = &self.auth;
        // Host links only ever run between paired hosts: the pinned key is the pairing.
        let Some(pinned) = *lock(&auth.remote_key) else {
            return Err(tr!(
                "not_paired: 尚未與對端主機配對，請先執行 ertangle xhost pair 完成配對"
            ));
        };
        let token = auth
            .token
            .as_deref()
            .ok_or_else(|| tr!("加密連線需要 token，請先設定或配對"))?;
        let link_auth = async_net::LinkAuth {
            local: auth
                .local_key
                .clone()
                .ok_or_else(|| tr!("無法讀取本機 Noise 金鑰"))?,
            remote_public: pinned,
            psk: derive_psk(token).map_err(|e| e.to_string())?,
        };
        let net = auth.net.as_ref().ok_or_else(|| "no runtime".to_string())?;
        let t = self.timing;
        let timing = async_net::Timing {
            connect: t.io,
            write: t.io,
            request: t.request,
            heartbeat_interval: t.heartbeat_interval,
            heartbeat_timeout: t.heartbeat_timeout,
            ..async_net::Timing::default()
        };
        let failed = |e| tr!("加密交握失敗：{e}", e = e);
        // The peer's streams are not served yet: it sends requests over the control stream.
        let (link, _incoming) = net.connect(sock, &link_auth, timing).map_err(failed)?;
        let stream = link.open_stream(WINDOW_BULK).map_err(failed)?;
        let mut writer = ConnStream::Mux(Arc::new(stream));
        // Best effort; a stuck write is caught by request timeouts.
        let _ = writer.set_write_timeout(Some(t.io));
        let reader = writer.try_clone().map_err(|e| e.to_string())?;
        *lock(&self.link_handle) = Some(link);
        // The handshake proved the host's own key, so its requests are known to be its.
        let reverse = auth.on_request.clone();
        let mut caps = Vec::new();
        if reverse.is_some() {
            caps.push(ertangle_protocol::CAP_REVERSE.to_string());
        }
        let hello = Request::Hello {
            client: RELAY_CLIENT.into(),
            since: None,
            // The handshake already proved the token.
            token: None,
            epoch: None,
            caps,
        };
        let line = encode_line(&hello).map_err(|e| e.to_string())?;
        writer
            .write_all(line.as_bytes())
            .and_then(|()| writer.flush())
            .map_err(|e| e.to_string())?;
        let generation = {
            let mut link = lock(&self.link);
            if link.closed {
                return Err("closed".into());
            }
            link.phase = Phase::Up;
            link.connects = link.connects.saturating_add(1);
            link.connects
        };
        if let Some(handler) = reverse {
            let closer = writer.try_clone().map_err(|e| e.to_string())?;
            self.serve_requests(handler, closer, generation)?;
        }
        *lock(&self.writer) = Some(writer);
        self.cv.notify_all();
        Ok(reader)
    }

    /// Starts the threads answering the requests of this connection: one serves them in
    /// order (the reader must stay free for acks), one writes the replies back.
    fn serve_requests(
        self: &Arc<Self>,
        handler: ReverseHandler,
        closer: ConnStream,
        generation: u64,
    ) -> Result<(), String> {
        let (req_tx, req_rx) = channel::<Request>();
        let (reply_tx, reply_rx) = client_channel(Some(closer));
        let name = format!("xhost-rev-{}", self.host);
        std::thread::Builder::new()
            .name(name.clone())
            .spawn(move || {
                for req in req_rx {
                    handler(req, &reply_tx);
                }
            })
            .map_err(|e| e.to_string())?;
        let inner = Arc::downgrade(self);
        std::thread::Builder::new()
            .name(name)
            .spawn(move || {
                for frame in reply_rx {
                    let Frame::RelayAck {
                        req_id,
                        ok,
                        message,
                        ..
                    } = frame
                    else {
                        continue;
                    };
                    let Some(inner) = inner.upgrade() else { break };
                    // Request ids restart with each connection: a late reply stays unsent.
                    if lock(&inner.link).connects != generation {
                        break;
                    }
                    let reply = Request::RelayReply {
                        req_id,
                        ok,
                        message,
                    };
                    let sent = encode_line(&reply)
                        .map_err(|e| e.to_string())
                        .and_then(|l| inner.write_line(&l));
                    if sent.is_err() {
                        inner.shutdown_socket();
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        *lock(&self.inbound) = Some(req_tx);
        Ok(())
    }

    /// Reads acks and drives heartbeats until the link dies; returns the reason.
    fn serve(&self, stream: ConnStream) -> String {
        let t = self.timing;
        let tick = t.heartbeat_interval.min(t.heartbeat_timeout);
        let _ = stream.set_read_timeout(Some(tick)); // without it only a closed socket is noticed
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let mut last_rx = Instant::now();
        let mut ping_sent: Option<Instant> = None;
        let mut pings: u64 = 0;
        loop {
            if self.is_closed() {
                return "closing".into();
            }
            match reader.read_line(&mut line) {
                Ok(0) => return tr!("對端關閉連線"),
                Ok(_) => {
                    last_rx = Instant::now();
                    ping_sent = None;
                    let verdict = self.handle_frame(line.trim());
                    line.clear();
                    if let Err(reason) = verdict {
                        return reason;
                    }
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    if let Some(sent) = ping_sent {
                        if sent.elapsed() >= t.heartbeat_timeout {
                            return tr!("心跳逾時");
                        }
                    } else if last_rx.elapsed() >= t.heartbeat_interval {
                        pings = pings.saturating_add(1);
                        let ping = Request::RelayPing {
                            req_id: format!("hb{pings}"),
                        };
                        let sent = encode_line(&ping)
                            .map_err(|e| e.to_string())
                            .and_then(|l| self.write_line(&l));
                        if let Err(e) = sent {
                            return e;
                        }
                        ping_sent = Some(Instant::now());
                    }
                }
                Err(e) => return e.to_string(),
            }
        }
    }

    /// Routes one frame; `Err` means the connection must be dropped.
    fn handle_frame(&self, raw: &str) -> Result<(), String> {
        match decode_line::<Frame>(raw) {
            Ok(Frame::RelayAck {
                req_id,
                ok,
                message,
            }) => {
                if req_id.starts_with("hb") {
                    return Ok(()); // heartbeat answer: receiving anything already reset the timer
                }
                let verdict = if ok {
                    Ok(message)
                } else {
                    Err(tr!(
                        "主機「{h}」拒絕：{m}",
                        h = self.host,
                        m = message.unwrap_or_default()
                    ))
                };
                let mut link = lock(&self.link);
                if !link.mux.resolve(&req_id, verdict) {
                    link.mismatched = link.mismatched.saturating_add(1);
                    tracing::warn!(host = %self.host, %req_id, "收到未知請求 ID 的回覆，已忽略");
                }
                Ok(())
            }
            Ok(Frame::RelayRequest { request }) => {
                // Dropped when we never offered to serve any.
                if let Some(tx) = lock(&self.inbound).as_ref() {
                    // The serving thread only ends with the connection.
                    let _ = tx.send(*request);
                }
                Ok(())
            }
            Ok(Frame::Error { message }) => {
                Err(tr!("主機「{h}」拒絕：{m}", h = self.host, m = message))
            }
            _ => Ok(()),
        }
    }

    /// Marks the link down, fails everything in flight and (for established links) notifies.
    fn go_down(&self, reason: &str, delay: Duration, was_up: bool) {
        self.shutdown_socket();
        *lock(&self.writer) = None;
        *lock(&self.link_handle) = None;
        *lock(&self.inbound) = None;
        let msg = self.dropped(reason);
        {
            let mut link = lock(&self.link);
            link.phase = Phase::Down {
                retry_at: Instant::now() + delay,
                reason: reason.to_string(),
            };
            link.mux.fail_all(&msg);
        }
        self.cv.notify_all();
        if was_up {
            (self.on_down)(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::OnceLock;

    const TOKEN: &str = "pool-test-token";

    /// `(server key, client key)` shared by every test: host links are always Noise IK.
    fn keys() -> &'static (Arc<StaticKey>, Arc<StaticKey>) {
        static KEYS: OnceLock<(Arc<StaticKey>, Arc<StaticKey>)> = OnceLock::new();
        KEYS.get_or_init(|| {
            let make = || Arc::new(StaticKey::generate().unwrap());
            (make(), make())
        })
    }

    fn net() -> Arc<NetRuntime> {
        static NET: OnceLock<Arc<NetRuntime>> = OnceLock::new();
        NET.get_or_init(|| Arc::new(NetRuntime::start(1).unwrap()))
            .clone()
    }

    fn auth() -> LinkAuth {
        let (server, client) = keys();
        LinkAuth {
            token: Some(TOKEN.to_string()),
            remote_key: Mutex::new(Some(*server.public())),
            local_key: Some(Arc::clone(client)),
            net: Some(net()),
            on_request: None,
        }
    }

    /// Accepts the link as the remote daemon and returns its control stream.
    fn accept_link(tcp: std::net::TcpStream) -> Option<(LinkHandle, ConnStream)> {
        let psk = derive_psk(TOKEN).ok()?;
        let (link, incoming, ()) = net()
            .accept(
                tcp,
                &keys().0,
                |_| Ok((psk, ())),
                async_net::Timing::default(),
            )
            .ok()?;
        let stream = incoming.accept(Duration::from_secs(5)).ok()??;
        Some((link, ConnStream::Mux(Arc::new(stream))))
    }

    fn fast() -> Timing {
        Timing {
            io: Duration::from_millis(500),
            request: Duration::from_millis(800),
            heartbeat_interval: Duration::from_millis(60),
            heartbeat_timeout: Duration::from_millis(150),
            backoff_base: Duration::from_millis(40),
            backoff_max: Duration::from_millis(160),
        }
    }

    fn noop() -> OnDown {
        Arc::new(|_| {})
    }

    fn relay_req(id: String) -> Request {
        Request::RelayPing { req_id: id }
    }

    fn ack(id: &str, ok: bool) -> String {
        let f = Frame::RelayAck {
            req_id: id.into(),
            ok,
            message: (!ok).then(|| "nope".to_string()),
        };
        encode_line(&f).unwrap()
    }

    fn wait_for(mut cond: impl FnMut() -> bool) {
        for _ in 0..200 {
            if cond() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("condition not met in time");
    }

    /// Server that acks every non-hello request via `answer(req_id, count)`; `None` = stay silent.
    fn serve_with(
        answer: impl Fn(&str, u64) -> Option<String> + Send + Sync + 'static,
    ) -> (String, Arc<AtomicU64>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let accepts = Arc::new(AtomicU64::new(0));
        let acc = accepts.clone();
        let answer = Arc::new(answer);
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                acc.fetch_add(1, Ordering::SeqCst);
                let answer = answer.clone();
                std::thread::spawn(move || {
                    let Some((_link, s)) = accept_link(s) else {
                        return;
                    };
                    let mut w = s.try_clone().unwrap();
                    let mut n = 0u64;
                    for l in BufReader::new(s).lines().map_while(Result::ok) {
                        let Ok(Request::RelayPing { req_id }) = decode_line::<Request>(&l) else {
                            continue;
                        };
                        n += 1;
                        if let Some(out) = answer(&req_id, n) {
                            let _ = w.write_all(out.as_bytes());
                        }
                    }
                });
            }
        });
        (addr, accepts)
    }

    #[test]
    fn backoff_doubles_and_caps() {
        let t = fast();
        let d1 = next_backoff(t.backoff_base, &t);
        assert_eq!(d1, Duration::from_millis(80));
        assert_eq!(next_backoff(d1, &t), Duration::from_millis(160));
        assert_eq!(next_backoff(Duration::from_millis(160), &t), t.backoff_max);
    }

    #[test]
    fn many_requests_share_one_connection() {
        let (addr, accepts) = serve_with(|id, _| Some(ack(id, true)));
        let c = HostConn::spawn("gpu", &addr, auth(), Timing::default(), noop());
        for _ in 0..10 {
            c.request(relay_req).unwrap();
        }
        assert_eq!(accepts.load(Ordering::SeqCst), 1);
        assert_eq!(c.connects(), 1);
    }

    #[test]
    fn rejected_request_reports_remote_message() {
        let (addr, _) = serve_with(|id, _| Some(ack(id, false)));
        let c = HostConn::spawn("gpu", &addr, auth(), Timing::default(), noop());
        let e = c.request(relay_req).unwrap_err();
        assert!(e.contains("nope"), "{e}");
    }

    #[test]
    fn disconnect_fails_in_flight_request_immediately() {
        let (addr, _) = serve_with(|_, _| None);
        let notified = Arc::new(Mutex::new(Vec::<String>::new()));
        let n2 = notified.clone();
        let c = HostConn::spawn(
            "gpu",
            &addr,
            auth(),
            Timing {
                request: Duration::from_secs(30),
                heartbeat_interval: Duration::from_secs(30),
                heartbeat_timeout: Duration::from_secs(30),
                ..fast()
            },
            Arc::new(move |r| n2.lock().unwrap().push(r.to_string())),
        );
        let c = Arc::new(c);
        let c2 = c.clone();
        let t0 = Instant::now();
        let h = std::thread::spawn(move || c2.request(relay_req));
        std::thread::sleep(Duration::from_millis(200));
        c.inner.shutdown_socket();
        let e = h.join().unwrap().unwrap_err();
        assert!(e.contains("timed_out"), "{e}");
        assert!(t0.elapsed() < Duration::from_secs(5));
        wait_for(|| !notified.lock().unwrap().is_empty());
    }

    #[test]
    fn offline_host_fails_fast_then_fails_without_connecting_during_backoff() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        drop(l);
        let c = HostConn::spawn(
            "gpu",
            &addr,
            auth(),
            Timing {
                backoff_base: Duration::from_secs(30),
                backoff_max: Duration::from_secs(30),
                ..fast()
            },
            noop(),
        );
        let t0 = Instant::now();
        assert!(c.request(relay_req).is_err());
        assert!(c.request(relay_req).unwrap_err().contains("重試"));
        assert!(t0.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn reconnects_after_disconnect_and_keeps_working() {
        // Server drops the first connection after its first request, then behaves.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            for (i, s) in listener.incoming().flatten().enumerate() {
                std::thread::spawn(move || {
                    let Some((_link, s)) = accept_link(s) else {
                        return;
                    };
                    let mut w = s.try_clone().unwrap();
                    for l in BufReader::new(s).lines().map_while(Result::ok) {
                        if let Ok(Request::RelayPing { req_id }) = decode_line::<Request>(&l) {
                            if i == 0 {
                                return; // drop without answering
                            }
                            let _ = w.write_all(ack(&req_id, true).as_bytes());
                        }
                    }
                });
            }
        });
        let c = HostConn::spawn("gpu", &addr, auth(), fast(), noop());
        assert!(c.request(relay_req).is_err());
        wait_for(|| c.request(relay_req).is_ok());
        assert_eq!(c.connects(), 2);
    }

    #[test]
    fn heartbeat_timeout_drops_silent_connection() {
        let (addr, accepts) = serve_with(|_, _| None);
        let c = HostConn::spawn("gpu", &addr, auth(), fast(), noop());
        wait_for(|| accepts.load(Ordering::SeqCst) >= 2 && c.connects() >= 2);
        assert!(c.connects() >= 2);
    }

    #[test]
    fn heartbeat_answers_keep_connection_alive() {
        let (addr, accepts) = serve_with(|id, _| Some(ack(id, true)));
        let c = HostConn::spawn("gpu", &addr, auth(), fast(), noop());
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(accepts.load(Ordering::SeqCst), 1);
        c.request(relay_req).unwrap();
    }

    #[test]
    fn mismatched_request_id_is_ignored_and_request_times_out() {
        let (addr, _) = serve_with(|id, _| {
            if id.starts_with("hb") {
                return Some(ack(id, true));
            }
            Some(ack("r999", true))
        });
        let c = HostConn::spawn(
            "gpu",
            &addr,
            auth(),
            Timing {
                request: Duration::from_millis(300),
                ..Timing::default()
            },
            noop(),
        );
        let e = c.request(relay_req).unwrap_err();
        assert!(e.contains("timed_out"), "{e}");
        assert_eq!(c.mismatched(), 1);
    }

    #[test]
    fn drop_stops_the_manager_and_closes_socket() {
        let (addr, _) = serve_with(|id, _| Some(ack(id, true)));
        let c = HostConn::spawn("gpu", &addr, auth(), fast(), noop());
        c.request(relay_req).unwrap();
        let inner = c.inner.clone();
        drop(c);
        wait_for(|| Arc::strong_count(&inner) == 1);
    }
}
