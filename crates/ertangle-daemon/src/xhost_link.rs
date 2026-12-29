//! Cross-host relay over a multiplexed link (T152b, T189).
//!
//! [`Requests`] sends relay requests over an established link, whichever side dialed it: every
//! request has a stream to itself while it waits, so nothing has to be matched up, and finished
//! streams are reused. [`HostConn`] keeps the link to one host's listener, owned by a manager
//! thread that connects, serves the streams the host opens and reconnects with exponential
//! backoff, more slowly while the host refuses us. An offline host fails immediately (no queue);
//! a disconnect fails every in-flight request at once.

use crate::async_net::wire::{WINDOW_BULK, WINDOW_CONTROL};
use crate::async_net::{self, Incoming, LinkHandle, NetError, NetRuntime};
use crate::client::ConnStream;
use crate::noise::{derive_psk, StaticKey};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::ToSocketAddrs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::lock;
use crate::xhost::RELAY_CLIENT;
use ertangle_protocol::{decode_line, encode_line, Frame, Request};
use tr::tr;

/// Idle streams kept for the next request.
const IDLE_STREAMS: usize = 4;
/// How long a write on either end of a client stream may stall before the viewer is dropped.
pub(crate) const CLIENT_WRITE_TIMEOUT: Duration = Duration::from_secs(60);

/// The outcome of one request: the acknowledgement's `message`, or why it failed.
pub(crate) type Verdict = Result<Option<String>, String>;

/// Timing knobs; tests shrink them, production uses [`Timing::default`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    /// TCP connect and write timeout.
    pub(crate) io: Duration,
    /// How long one request waits for its acknowledgement.
    pub(crate) request: Duration,
    /// Time between heartbeat pings.
    pub(crate) heartbeat_interval: Duration,
    /// The link is dead when nothing arrived for the interval plus this.
    pub(crate) heartbeat_timeout: Duration,
    /// First reconnect delay.
    pub(crate) backoff_base: Duration,
    /// Reconnect delay ceiling.
    pub(crate) backoff_max: Duration,
    /// Reconnect delay ceiling while the host refuses the handshake (e.g. it disabled us).
    pub(crate) refused_max: Duration,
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
            refused_max: Duration::from_secs(600),
        }
    }
}

/// Doubles `prev`, capped at `t.refused_max` when the host `refused` us, else `t.backoff_max`.
pub(crate) fn next_backoff(prev: Duration, refused: bool, t: &Timing) -> Duration {
    let max = if refused {
        t.refused_max
    } else {
        t.backoff_max
    };
    prev.saturating_mul(2).min(max)
}

/// Why a connection attempt failed.
struct ConnectError {
    reason: String,
    /// The host answered but did not accept the handshake, so retrying soon will not help.
    refused: bool,
}

impl From<String> for ConnectError {
    fn from(reason: String) -> Self {
        Self {
            reason,
            refused: false,
        }
    }
}

impl From<NetError> for ConnectError {
    fn from(e: NetError) -> Self {
        let reason = if e == NetError::Handshake("closed") {
            tr!("對端拒絕連線，請在對端的 :hosts 確認本機仍在清單中且未停用")
        } else {
            tr!("加密交握失敗：{e}", e = e)
        };
        Self {
            reason,
            refused: matches!(e, NetError::Handshake(_)),
        }
    }
}

/// The failure of a request that was in flight when the link to `host` dropped.
fn dropped(host: &str, reason: &str) -> String {
    tr!(
        "主機「{h}」已斷線 (timed_out，不自動重試): {r}",
        h = host,
        r = reason
    )
}

/// The failure of a request that never left.
pub(crate) fn unreachable_host(host: &str, e: &dyn std::fmt::Display) -> String {
    tr!(
        "主機「{h}」無法連線，訊息未送達 (不排隊、不重試): {e}",
        h = host,
        e = e
    )
}

/// One stream carrying requests and their acknowledgements.
struct ReqStream {
    window: u32,
    writer: ConnStream,
    reader: BufReader<ConnStream>,
}

impl ReqStream {
    /// Whether the peer has neither closed it nor sent anything unasked.
    fn is_fresh(&self) -> bool {
        matches!(&self.writer, ConnStream::Mux(s) if s.is_quiet())
    }

    fn write(&mut self, line: &str, blob: Option<&[u8]>) -> std::io::Result<()> {
        self.writer.write_all(line.as_bytes())?;
        blob.map_or(Ok(()), |b| self.writer.write_all(b))
    }
}

/// Relay requests over one established link.
pub(crate) struct Requests {
    host: String,
    link: LinkHandle,
    idle: Mutex<Vec<ReqStream>>,
    seq: AtomicU64,
    /// The dialer's streams introduce themselves; the listener's are known by the link.
    greet: bool,
    io: Duration,
    timeout: Duration,
}

impl Requests {
    pub(crate) fn new(host: &str, link: LinkHandle, greet: bool, timing: &Timing) -> Self {
        Self {
            host: host.to_string(),
            link,
            idle: Mutex::default(),
            seq: AtomicU64::new(0),
            greet,
            io: timing.io,
            timeout: timing.request,
        }
    }

    pub(crate) fn host(&self) -> &str {
        &self.host
    }

    pub(crate) fn is_up(&self) -> bool {
        self.link.is_up()
    }

    pub(crate) fn link(&self) -> &LinkHandle {
        &self.link
    }

    /// How long a request waits unless told otherwise.
    pub(crate) fn timeout(&self) -> Duration {
        self.timeout
    }

    fn open(&self, window: u32) -> Result<ReqStream, String> {
        let offline = |e: &dyn std::fmt::Display| unreachable_host(&self.host, e);
        let stream = self.link.open_stream(window).map_err(|e| offline(&e))?;
        let writer = ConnStream::Mux(Arc::new(stream));
        // A stuck write must not outlast the request.
        writer
            .set_write_timeout(Some(self.io))
            .map_err(|e| offline(&e))?;
        let reader = BufReader::new(writer.try_clone().map_err(|e| offline(&e))?);
        let mut stream = ReqStream {
            window,
            writer,
            reader,
        };
        if self.greet {
            let hello = Request::Hello {
                client: RELAY_CLIENT.into(),
                since: None,
                // The handshake already proved the token.
                token: None,
                epoch: None,
                caps: Vec::new(),
            };
            let line = encode_line(&hello).map_err(|e| e.to_string())?;
            stream.write(&line, None).map_err(|e| offline(&e))?;
        }
        Ok(stream)
    }

    fn take(&self, window: u32) -> Result<ReqStream, String> {
        {
            let mut idle = lock(&self.idle);
            idle.retain(ReqStream::is_fresh);
            if let Some(i) = idle.iter().position(|s| s.window == window) {
                return Ok(idle.swap_remove(i));
            }
        }
        self.open(window)
    }

    fn put_back(&self, stream: ReqStream) {
        let mut idle = lock(&self.idle);
        if idle.len() < IDLE_STREAMS {
            idle.push(stream);
        }
    }

    /// A stream carrying a whole client connection to the peer's daemon. The transcript replay
    /// can be large, hence the bulk window.
    pub(crate) fn open_client(&self) -> Result<ConnStream, String> {
        let offline = |e: &dyn std::fmt::Display| unreachable_host(&self.host, e);
        let line = encode_line(&Request::ClientStream).map_err(|e| e.to_string())?;
        let stream = self
            .link
            .open_stream(WINDOW_BULK)
            .map_err(|e| offline(&e))?;
        let mut stream = ConnStream::Mux(Arc::new(stream));
        stream.write_all(line.as_bytes()).map_err(|e| offline(&e))?;
        Ok(stream)
    }

    /// Opens a stream ahead of the first request, so the peer learns who the link is.
    fn greet_now(&self) -> Result<(), String> {
        let stream = self.open(WINDOW_CONTROL)?;
        self.put_back(stream);
        Ok(())
    }

    /// Sends the request built by `make` (given a fresh request id), writing `blob` raw right
    /// after the line (the request must carry its length), and waits for its acknowledgement.
    pub(crate) fn exchange(
        &self,
        timeout: Duration,
        make: impl FnOnce(String) -> Request,
        blob: Option<Vec<u8>>,
    ) -> Verdict {
        let req_id = format!("r{}", self.seq.fetch_add(1, Ordering::Relaxed));
        let line = encode_line(&make(req_id.clone())).map_err(|e| e.to_string())?;
        let window = if blob.is_some() {
            WINDOW_BULK
        } else {
            WINDOW_CONTROL
        };
        let mut stream = self.take(window)?;
        // On any failure the stream is dropped, so a late reply cannot reach another request.
        stream.write(&line, blob.as_deref()).map_err(|e| {
            if self.link.is_up() {
                unreachable_host(&self.host, &e)
            } else {
                dropped(&self.host, &e.to_string())
            }
        })?;
        let verdict = self.wait_ack(&mut stream, &req_id, timeout)?;
        self.put_back(stream);
        verdict
    }

    /// The outer error means the stream is unusable, the inner one that the peer said no.
    fn wait_ack(
        &self,
        stream: &mut ReqStream,
        req_id: &str,
        timeout: Duration,
    ) -> Result<Verdict, String> {
        let rejected = |m: String| tr!("主機「{h}」拒絕：{m}", h = self.host, m = m);
        let timed_out = || tr!("主機「{h}」未在時限內回覆 (timed_out)", h = self.host);
        let deadline = Instant::now() + timeout;
        let mut line = String::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(timed_out());
            }
            stream
                .writer
                .set_read_timeout(Some(left))
                .map_err(|e| e.to_string())?;
            line.clear();
            match stream.reader.read_line(&mut line) {
                Ok(0) => return Err(dropped(&self.host, &tr!("對端關閉連線"))),
                Ok(_) => {}
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    return Err(timed_out())
                }
                Err(e) => return Err(dropped(&self.host, &e.to_string())),
            }
            match decode_line::<Frame>(line.trim()) {
                Ok(Frame::RelayAck {
                    req_id: id,
                    ok,
                    message,
                }) if id == req_id => {
                    return Ok(if ok {
                        Ok(message)
                    } else {
                        Err(rejected(message.unwrap_or_default()))
                    });
                }
                Ok(Frame::Error { message }) => return Err(rejected(message)),
                _ => tracing::warn!(host = %self.host, "收到未知請求 ID 的回覆，已忽略"),
            }
        }
    }
}

/// Callback invoked (from the manager thread) with the reason when an established link drops.
pub(crate) type OnDown = Arc<dyn Fn(&str) + Send + Sync>;

/// Serves one stream the dialed host opened, on a thread of its own.
pub(crate) type StreamHandler = Arc<dyn Fn(ConnStream) + Send + Sync>;

/// Credentials of one host link. Not `Debug`: it holds the token.
#[derive(Default)]
pub(crate) struct LinkAuth {
    pub(crate) token: Option<String>,
    pub(crate) remote_key: Option<[u8; 32]>,
    pub(crate) local_key: Option<Arc<StaticKey>>,
    /// The runtime the link runs on.
    pub(crate) net: Option<Arc<NetRuntime>>,
    /// What serves the streams the host opens.
    pub(crate) on_stream: Option<StreamHandler>,
}

enum Phase {
    Connecting,
    Up(Arc<Requests>),
    Down {
        retry_at: Instant,
        /// From when on a request may bring the retry forward; `None`: nothing retries.
        wake_at: Option<Instant>,
        reason: String,
    },
}

struct State {
    phase: Phase,
    closed: bool,
    /// Successful connections so far (observability and tests).
    connects: u64,
}

struct Inner {
    host: String,
    addr: String,
    auth: LinkAuth,
    timing: Timing,
    state: Mutex<State>,
    cv: Condvar,
    on_down: OnDown,
}

/// Handle to the link dialed to one host; dropping it closes the link and stops the manager.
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
        auth: LinkAuth,
        timing: Timing,
        on_down: OnDown,
    ) -> Self {
        let inner = Arc::new(Inner {
            host: host.to_string(),
            addr: addr.trim().to_string(),
            auth,
            timing,
            state: Mutex::new(State {
                phase: Phase::Connecting,
                closed: false,
                connects: 0,
            }),
            cv: Condvar::new(),
            on_down,
        });
        let worker = inner.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("xhost-{host}"))
            .spawn(move || worker.run());
        if let Err(e) = spawned {
            lock(&inner.state).phase = Phase::Down {
                retry_at: Instant::now() + timing.backoff_max,
                wake_at: None,
                reason: e.to_string(),
            };
        }
        Self { inner }
    }

    /// Whether this handle was built for the same endpoint and credentials.
    pub(crate) fn same_target(&self, addr: &str, auth: &LinkAuth) -> bool {
        self.inner.addr == addr.trim() && self.inner.auth.token == auth.token
    }

    /// Closes the link for good; the manager thread ends.
    pub(crate) fn close(&self) {
        lock(&self.inner.state).closed = true;
        self.inner.cv.notify_all();
        self.inner.drop_link();
    }

    /// Whether the link is established right now.
    pub(crate) fn is_up(&self) -> bool {
        matches!(&lock(&self.inner.state).phase, Phase::Up(r) if r.is_up())
    }

    /// Successful connections so far.
    #[cfg(test)]
    pub(crate) fn connects(&self) -> u64 {
        lock(&self.inner.state).connects
    }

    /// Simulates a network drop.
    #[cfg(test)]
    pub(crate) fn kill_for_test(&self) {
        self.inner.drop_link();
    }

    /// [`Requests::open_client`] on the established link.
    pub(crate) fn open_client(&self) -> Result<ConnStream, String> {
        self.inner.ready()?.open_client()
    }

    /// Sends the request built by `make` and waits for its ack. Fails immediately when the
    /// host is down; fails as soon as the link drops mid-flight.
    #[cfg(test)]
    pub(crate) fn request(&self, make: impl FnOnce(String) -> Request) -> Result<(), String> {
        self.request_ack(make).map(|_| ())
    }

    /// Sends the request and returns the acknowledgement's `message`, within the link's usual
    /// request timeout.
    pub(crate) fn request_ack(&self, make: impl FnOnce(String) -> Request) -> Verdict {
        self.request_ack_timeout(self.inner.timing.request, make)
    }

    /// Like [`Self::request_ack`] with a custom timeout (e.g. remote spawn awaiting human confirm).
    pub(crate) fn request_ack_timeout(
        &self,
        timeout: Duration,
        make: impl FnOnce(String) -> Request,
    ) -> Verdict {
        self.request_ack_blob(timeout, make, None)
    }

    /// Like [`Self::request_ack_timeout`], with `blob` raw after the request line (used by
    /// transfers).
    pub(crate) fn request_ack_blob(
        &self,
        timeout: Duration,
        make: impl FnOnce(String) -> Request,
        blob: Option<Vec<u8>>,
    ) -> Verdict {
        self.inner.ready()?.exchange(timeout, make, blob)
    }
}

impl Inner {
    /// The established link, waiting out a connection attempt, or why there is none.
    fn ready(&self) -> Result<Arc<Requests>, String> {
        let deadline = Instant::now() + self.timing.io + Duration::from_secs(1);
        let mut state = lock(&self.state);
        let now = Instant::now();
        if matches!(state.phase, Phase::Down { wake_at: Some(at), .. } if at <= now) {
            // The host may have accepted us again since the last, long delayed attempt.
            state.phase = Phase::Connecting;
            self.cv.notify_all();
        }
        while matches!(state.phase, Phase::Connecting) && !state.closed {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = self
                .cv
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        match &state.phase {
            Phase::Up(requests) => Ok(Arc::clone(requests)),
            Phase::Connecting => Err(unreachable_host(&self.host, &"connect timed out")),
            Phase::Down {
                retry_at, reason, ..
            } => {
                let wait = retry_at.saturating_duration_since(Instant::now()).as_secs();
                let why = tr!("{r}；約 {s} 秒後重試連線", r = reason, s = wait);
                Err(unreachable_host(&self.host, &why))
            }
        }
    }

    fn drop_link(&self) {
        if let Phase::Up(requests) = &lock(&self.state).phase {
            requests.link().close();
        }
    }

    fn is_closed(&self) -> bool {
        lock(&self.state).closed
    }

    /// Manager loop: connect, serve, back off, repeat until closed.
    fn run(self: Arc<Self>) {
        let mut delay = self.timing.backoff_base;
        while !self.is_closed() {
            match self.connect() {
                Ok(incoming) => {
                    self.serve(&incoming);
                    delay = self.timing.backoff_base;
                    let reason = tr!("對端關閉連線");
                    self.go_down(&reason, delay);
                    (self.on_down)(&dropped(&self.host, &reason));
                }
                Err(e) => {
                    self.go_down(&e.reason, delay);
                    delay = next_backoff(delay, e.refused, &self.timing);
                }
            }
            self.sleep_until_retry();
        }
    }

    fn sleep_until_retry(&self) {
        let mut state = lock(&self.state);
        loop {
            let Phase::Down { retry_at, .. } = &state.phase else {
                return;
            };
            let left = retry_at.saturating_duration_since(Instant::now());
            if state.closed || left.is_zero() {
                break;
            }
            state = self
                .cv
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        if !state.closed {
            state.phase = Phase::Connecting;
        }
    }

    fn connect(&self) -> Result<Incoming, ConnectError> {
        let auth = &self.auth;
        // Host links only ever run between paired hosts: the pinned key is the pairing.
        let Some(pinned) = auth.remote_key else {
            return Err(tr!(
                "not_paired: 尚未與對端主機配對，請先執行 ertangle xhost pair 完成配對"
            )
            .into());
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
        let sock = self
            .addr
            .to_socket_addrs()
            .map_err(|e| e.to_string())?
            .next()
            .ok_or_else(|| "no address".to_string())?;
        let t = self.timing;
        let timing = async_net::Timing {
            connect: t.io,
            write: t.io,
            request: t.request,
            heartbeat_interval: t.heartbeat_interval,
            heartbeat_timeout: t.heartbeat_timeout,
            ..async_net::Timing::default()
        };
        let (link, incoming) = net.connect(sock, &link_auth, timing)?;
        let requests = Arc::new(Requests::new(&self.host, link, true, &t));
        requests.greet_now()?;
        let mut state = lock(&self.state);
        if state.closed {
            return Err("closed".to_string().into());
        }
        state.phase = Phase::Up(requests);
        state.connects = state.connects.saturating_add(1);
        drop(state);
        self.cv.notify_all();
        Ok(incoming)
    }

    /// Hands the streams the host opens to their threads until the link ends.
    fn serve(&self, incoming: &Incoming) {
        // Closing wakes this through the link; the tick only bounds the wait.
        let tick = Duration::from_secs(60);
        while !self.is_closed() {
            let stream = match incoming.accept(tick) {
                Ok(Some(stream)) => ConnStream::Mux(Arc::new(stream)),
                Ok(None) => continue,
                Err(_) => return,
            };
            let Some(handler) = self.auth.on_stream.clone() else {
                continue;
            };
            let spawned = std::thread::Builder::new()
                .name(format!("xhost-rev-{}", self.host))
                .spawn(move || handler(stream));
            if let Err(e) = spawned {
                tracing::warn!("無法建立串流執行緒：{e}");
            }
        }
    }

    /// Marks the link down and wakes everyone waiting on it.
    fn go_down(&self, reason: &str, delay: Duration) {
        self.drop_link();
        let now = Instant::now();
        lock(&self.state).phase = Phase::Down {
            retry_at: now + delay,
            wake_at: Some(now + delay.min(self.timing.backoff_max)),
            reason: reason.to_string(),
        };
        self.cv.notify_all();
    }
}

#[cfg(test)]
mod tests;
