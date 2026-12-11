//! Persistent cross-host relay connections (T152b).
//!
//! One long-lived TCP connection per registered remote host, owned by a manager thread that
//! connects, reads acknowledgements, sends heartbeats and reconnects with exponential backoff.
//! Requests are multiplexed by request id (`Request::BusRelay.req_id` / `Frame::RelayAck`), so
//! messages, ask replies and later transfer chunks share the connection. An offline host fails
//! immediately (no queue); a disconnect fails every in-flight request at once.

use crate::client::{dial, exchange_keys, ConnStream, Transport};
use crate::noise::{decode_public_key, Pattern, StaticKey};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::lock;
use crate::xhost::RELAY_CLIENT;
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

type Verdict = Result<Option<String>, String>;

struct Link {
    phase: Phase,
    pending: HashMap<String, SyncSender<Verdict>>,
    next_req: u64,
    closed: bool,
    /// Successful connections so far (observability and tests).
    connects: u64,
    /// Acks whose request id matched nothing in flight.
    mismatched: u64,
    /// The peer's acks advertised `xfer-bin` on this connection (T156); reset on reconnect.
    peer_binary: bool,
}

/// Something the link learned that the daemon should record.
pub(crate) enum LinkEvent {
    PlaintextFallback,
    /// The remote's static key, to be pinned.
    KeyLearned(String),
}

pub(crate) type OnLinkEvent = Arc<dyn Fn(LinkEvent) + Send + Sync>;

/// Credentials of one host link. Not `Debug`: it holds the token.
#[derive(Default)]
pub(crate) struct LinkAuth {
    pub(crate) token: Option<String>,
    pub(crate) remote_key: Mutex<Option<[u8; 32]>>,
    pub(crate) local_key: Option<Arc<StaticKey>>,
    pub(crate) require_encryption: bool,
    pub(crate) on_event: Option<OnLinkEvent>,
}

impl LinkAuth {
    fn notify(&self, event: LinkEvent) {
        if let Some(f) = &self.on_event {
            f(event);
        }
    }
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
    /// Write half; the mutex also serializes whole-line writes from concurrent senders.
    writer: Mutex<Option<ConnStream>>,
    on_down: OnDown,
}

/// Handle to one host's connection; dropping it closes the connection and stops the manager.
pub(crate) struct HostConn {
    inner: Arc<Inner>,
}

impl Drop for HostConn {
    fn drop(&mut self) {
        lock(&self.inner.link).closed = true;
        self.inner.cv.notify_all();
        self.inner.shutdown_socket();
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
                pending: HashMap::new(),
                next_req: 0,
                closed: false,
                connects: 0,
                mismatched: 0,
                peer_binary: false,
            }),
            cv: Condvar::new(),
            writer: Mutex::new(None),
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
        self.inner.addr == addr.trim()
            && self.inner.auth.token == auth.token
            && self.inner.auth.require_encryption == auth.require_encryption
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

    /// Whether the peer advertised binary chunk frames (known after its first ack).
    pub(crate) fn peer_binary(&self) -> bool {
        lock(&self.inner.link).peer_binary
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
                lock(&inner.link).pending.remove(&req_id);
                return Err(e.to_string());
            }
        };
        if let Err(e) = inner.write_frame(&line, blob.as_deref()) {
            lock(&inner.link).pending.remove(&req_id);
            inner.shutdown_socket();
            return Err(inner.offline(&e));
        }
        match rx.recv_timeout(timeout) {
            Ok(v) => v,
            Err(RecvTimeoutError::Timeout) => {
                lock(&inner.link).pending.remove(&req_id);
                Err(tr!("主機 '{h}' 未在時限內回覆 (timed_out)", h = inner.host))
            }
            Err(RecvTimeoutError::Disconnected) => Err(inner.offline(&"link closed")),
        }
    }
}

impl Inner {
    fn offline(&self, e: &dyn std::fmt::Display) -> String {
        tr!(
            "主機 '{h}' 無法連線，訊息未送達 (不排隊、不重試): {e}",
            h = self.host,
            e = e
        )
    }

    fn dropped(&self, reason: &str) -> String {
        tr!(
            "主機 '{h}' 已斷線 (timed_out，不自動重試): {r}",
            h = self.host,
            r = reason
        )
    }

    fn shutdown_socket(&self) {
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
    fn register(&self) -> Result<(String, std::sync::mpsc::Receiver<Verdict>), String> {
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
        let id = link.next_req.checked_add(1).unwrap_or(1);
        link.next_req = id;
        let req_id = format!("r{id}");
        let (tx, rx) = sync_channel(1);
        link.pending.insert(req_id.clone(), tx);
        Ok((req_id, rx))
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

    fn connect(&self) -> Result<ConnStream, String> {
        let sock = self
            .addr
            .to_socket_addrs()
            .map_err(|e| e.to_string())?
            .next()
            .ok_or_else(|| "no address".to_string())?;
        let open = || {
            let tcp =
                TcpStream::connect_timeout(&sock, self.timing.io).map_err(|e| e.to_string())?;
            let _ = tcp.set_nodelay(true); // latency hint only
            Ok(tcp)
        };
        let auth = &self.auth;
        let pinned = *lock(&auth.remote_key);
        let dialed = dial(
            open,
            auth.token.as_deref(),
            pinned.as_ref(),
            auth.local_key.as_deref(),
            auth.require_encryption,
        )?;
        let mut writer = dialed.stream;
        // Best effort; a stuck write is caught by request timeouts.
        let _ = writer.set_write_timeout(Some(self.timing.io));
        let reader = writer.try_clone().map_err(|e| e.to_string())?;
        let encrypted = matches!(dialed.transport, Transport::Noise(_));
        let hello = Request::Hello {
            client: RELAY_CLIENT.into(),
            since: None,
            // The handshake already proved the token.
            token: auth.token.clone().filter(|_| !encrypted),
            epoch: None,
            caps: vec![ertangle_protocol::CAP_XFER_BIN.to_string()],
        };
        let line = encode_line(&hello).map_err(|e| e.to_string())?;
        writer
            .write_all(line.as_bytes())
            .and_then(|()| writer.flush())
            .map_err(|e| e.to_string())?;
        if dialed.transport == Transport::Fallback {
            auth.notify(LinkEvent::PlaintextFallback);
        }
        if dialed.transport == Transport::Noise(Pattern::NnPsk0) && pinned.is_none() {
            if let Some(key) = auth.local_key.as_deref() {
                let theirs =
                    exchange_keys(&writer, &key.public_base64()).map_err(|e| e.to_string())?;
                if let Some((theirs, raw)) =
                    theirs.and_then(|t| decode_public_key(&t).map(|raw| (t, raw)))
                {
                    *lock(&auth.remote_key) = Some(raw);
                    auth.notify(LinkEvent::KeyLearned(theirs));
                }
            }
        }
        {
            let mut link = lock(&self.link);
            if link.closed {
                return Err("closed".into());
            }
            link.phase = Phase::Up;
            link.peer_binary = false; // learned again from the first ack
            link.connects = link.connects.saturating_add(1);
        }
        *lock(&self.writer) = Some(writer);
        self.cv.notify_all();
        Ok(reader)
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
                caps,
            }) => {
                lock(&self.link).peer_binary =
                    caps.iter().any(|c| c == ertangle_protocol::CAP_XFER_BIN);
                if req_id.starts_with("hb") {
                    return Ok(()); // heartbeat answer: receiving anything already reset the timer
                }
                let mut link = lock(&self.link);
                match link.pending.remove(&req_id) {
                    Some(tx) => {
                        let verdict = if ok {
                            Ok(message)
                        } else {
                            Err(tr!(
                                "主機 '{h}' 拒絕: {m}",
                                h = self.host,
                                m = message.unwrap_or_default()
                            ))
                        };
                        // Receiver gave up (request timeout) is fine.
                        let _ = tx.send(verdict);
                    }
                    None => {
                        link.mismatched = link.mismatched.saturating_add(1);
                        tracing::warn!(host = %self.host, %req_id, "收到未知請求 ID 的回覆，已忽略");
                    }
                }
                Ok(())
            }
            Ok(Frame::Error { message }) => {
                Err(tr!("主機 '{h}' 拒絕: {m}", h = self.host, m = message))
            }
            _ => Ok(()),
        }
    }

    /// Marks the link down, fails everything in flight and (for established links) notifies.
    fn go_down(&self, reason: &str, delay: Duration, was_up: bool) {
        self.shutdown_socket();
        *lock(&self.writer) = None;
        let drained: Vec<SyncSender<Verdict>> = {
            let mut link = lock(&self.link);
            link.phase = Phase::Down {
                retry_at: Instant::now() + delay,
                reason: reason.to_string(),
            };
            link.pending.drain().map(|(_, tx)| tx).collect()
        };
        self.cv.notify_all();
        let msg = self.dropped(reason);
        for tx in drained {
            // Waiter may have timed out already.
            let _ = tx.send(Err(msg.clone()));
        }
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
            caps: Vec::new(),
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
        let c = HostConn::spawn("gpu", &addr, None, Timing::default(), noop());
        for _ in 0..10 {
            c.request(relay_req).unwrap();
        }
        assert_eq!(accepts.load(Ordering::SeqCst), 1);
        assert_eq!(c.connects(), 1);
    }

    #[test]
    fn rejected_request_reports_remote_message() {
        let (addr, _) = serve_with(|id, _| Some(ack(id, false)));
        let c = HostConn::spawn("gpu", &addr, None, Timing::default(), noop());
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
            None,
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
            None,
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
        let c = HostConn::spawn("gpu", &addr, None, fast(), noop());
        assert!(c.request(relay_req).is_err());
        wait_for(|| c.request(relay_req).is_ok());
        assert_eq!(c.connects(), 2);
    }

    #[test]
    fn heartbeat_timeout_drops_silent_connection() {
        let (addr, accepts) = serve_with(|_, _| None);
        let c = HostConn::spawn("gpu", &addr, None, fast(), noop());
        wait_for(|| accepts.load(Ordering::SeqCst) >= 2);
        assert!(c.connects() >= 2);
    }

    #[test]
    fn heartbeat_answers_keep_connection_alive() {
        let (addr, accepts) = serve_with(|id, _| Some(ack(id, true)));
        let c = HostConn::spawn("gpu", &addr, None, fast(), noop());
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
            None,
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
        let c = HostConn::spawn("gpu", &addr, None, fast(), noop());
        c.request(relay_req).unwrap();
        let inner = c.inner.clone();
        drop(c);
        wait_for(|| Arc::strong_count(&inner) == 1);
    }
}
