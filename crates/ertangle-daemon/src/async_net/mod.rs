//! T188 spike (v2): the cross-host network layer on a small tokio runtime.
//!
//! The daemon core stays synchronous. This module owns a `multi_thread` runtime of
//! [`NET_WORKERS`] threads; the core talks to it only through channels and shared credit
//! counters, and every blocking wait on the core side carries a timeout or is bounded by a
//! timeout elsewhere (socket write timeout, credit wait, heartbeat).
//!
//! Data path of a stream write (no round trip to the runtime):
//! `StreamHandle::write` waits for flow-control credit on the caller thread (a `Condvar`, the
//! only wait that can last), frames the chunk and hands it to the link's bounded writer queue;
//! the single writer task of the connection seals a batch of queued frames and writes them
//! with one `write_all`. Control frames (credit, heartbeat, open) use a separate unbounded
//! queue that the writer drains first, so the driver never blocks on a full data queue.
//!
//! Guard rails: no lock is held across an `.await` (the only locks are the short `Condvar`
//! sections of [`CreditCell`], never touched while awaiting), exactly one writer task per
//! connection, every network wait on the async side is wrapped in `tokio::time::timeout`.
//!
//! Layers: [`wire`] (pure framing, credit windows, stream table) -> `conn` (Noise handshake,
//! reader/writer tasks, link driver) -> this file (sync-facing handles).
#![warn(clippy::await_holding_lock)]

pub mod bench;
mod conn;
pub mod wire;

use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::runtime::{Builder, Handle, Runtime};
use tokio::sync::mpsc as tmpsc;

pub use crate::noise::{Psk, StaticKey};
use wire::{Frame, RecvBudget, RecvWindow, SendWindow};

/// Worker threads of the network runtime: enough that a connection's reader and writer (and
/// both directions of a loopback test) run in parallel.
pub const NET_WORKERS: usize = 2;

/// Why a network operation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    /// The link is not connected (a reconnect may be pending).
    Offline,
    /// A wait on the network layer ran out of time.
    Timeout,
    /// The link dropped while the operation was in flight.
    LinkDown,
    /// The stream was closed.
    Closed,
    /// Socket or runtime failure.
    Io(String),
    /// The peer broke the protocol.
    Protocol(&'static str),
    /// The Noise handshake did not complete.
    Handshake(&'static str),
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetError::Offline => f.write_str("link offline"),
            NetError::Timeout => f.write_str("timed out"),
            NetError::LinkDown => f.write_str("link dropped"),
            NetError::Closed => f.write_str("stream closed"),
            NetError::Io(e) => write!(f, "io: {e}"),
            NetError::Protocol(p) => write!(f, "protocol violation: {p}"),
            NetError::Handshake(h) => write!(f, "handshake failed: {h}"),
        }
    }
}

impl std::error::Error for NetError {}

impl From<io::Error> for NetError {
    fn from(e: io::Error) -> Self {
        NetError::Io(e.to_string())
    }
}

/// Timing and sizing knobs; tests shrink the timings.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// TCP connect.
    pub connect: Duration,
    /// Whole Noise handshake.
    pub handshake: Duration,
    /// One socket write.
    pub write: Duration,
    /// How long a core-side call (open a stream, wait for credit) may block.
    pub request: Duration,
    /// Idle time before a heartbeat ping.
    pub heartbeat_interval: Duration,
    /// Silence after a ping before the link is declared dead.
    pub heartbeat_timeout: Duration,
    /// First reconnect delay.
    pub backoff_base: Duration,
    /// Reconnect delay ceiling.
    pub backoff_max: Duration,
    /// Per-stream flow-control window in bytes; must be equal on both ends of a link.
    pub window: u32,
    /// Frames the writer queue of one connection holds before callers block.
    pub queue: usize,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(5),
            handshake: Duration::from_secs(10),
            write: Duration::from_secs(5),
            request: Duration::from_secs(5),
            heartbeat_interval: Duration::from_secs(15),
            heartbeat_timeout: Duration::from_secs(10),
            backoff_base: Duration::from_secs(1),
            backoff_max: Duration::from_secs(30),
            window: wire::DEFAULT_WINDOW,
            queue: 64,
        }
    }
}

/// Credentials of one `Noise_IKpsk2` link.
#[derive(Clone)]
pub struct LinkAuth {
    /// This host's static key.
    pub local: Arc<StaticKey>,
    /// The other host's pinned static key.
    pub remote_public: [u8; 32],
    /// The pairing token's derived PSK.
    pub psk: Psk,
}

/// What a core-side caller asks the driver to do. Data never travels this way.
pub(crate) enum Cmd {
    Open(std::sync::mpsc::SyncSender<Result<StreamHandle, NetError>>),
    /// The local side of `id` is finished. `frame_sent` is `false` when the `Close` frame
    /// could not be queued behind the stream's data and the driver must send it.
    CloseStream {
        id: u32,
        frame_sent: bool,
    },
    Shutdown,
}

pub(crate) type CmdTx = tmpsc::UnboundedSender<Cmd>;
/// Encoded frames from stream writers to the connection's writer task.
pub(crate) type DataTx = tmpsc::Sender<Vec<u8>>;
/// Encoded control frames; drained by the writer ahead of data and never full.
pub(crate) type CtlTx = tmpsc::UnboundedSender<Vec<u8>>;

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Send credit of one stream, shared by the writing thread and the driver (which grants).
pub(crate) struct CreditCell {
    state: Mutex<(SendWindow, Option<NetError>)>,
    cv: Condvar,
}

impl CreditCell {
    pub(crate) fn new(window: u32) -> Self {
        Self {
            state: Mutex::new((SendWindow::new(window), None)),
            cv: Condvar::new(),
        }
    }

    /// The peer returned `n` bytes of credit.
    pub(crate) fn grant(&self, n: u32) {
        guard(&self.state).0.grant(n);
        self.cv.notify_all();
    }

    /// Fails every present and future [`CreditCell::take`] with `why`.
    pub(crate) fn kill(&self, why: NetError) {
        guard(&self.state).1.get_or_insert(why);
        self.cv.notify_all();
    }

    /// Spends up to `want` bytes of credit, waiting at most `timeout` for any.
    fn take(&self, want: usize, timeout: Duration) -> Result<usize, NetError> {
        let deadline = Instant::now() + timeout;
        let mut st = guard(&self.state);
        loop {
            if let Some(why) = &st.1 {
                return Err(why.clone());
            }
            let n = st.0.take(want);
            if n > 0 {
                return Ok(n);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(NetError::Timeout);
            }
            st = self
                .cv
                .wait_timeout(st, left)
                .map(|(g, _)| g)
                .unwrap_or_else(|e| e.into_inner().0);
        }
    }
}

/// State shared between a [`LinkHandle`] and its tasks.
#[derive(Default)]
pub(crate) struct LinkShared {
    pub(crate) up: AtomicBool,
    pub(crate) connects: AtomicU64,
}

/// Messages from the driver to one stream's reader.
pub(crate) enum StreamMsg {
    Data(Vec<u8>),
    Closed,
}

/// The core's handle to one host link. Dropping it closes the link.
pub struct LinkHandle {
    pub(crate) cmd: CmdTx,
    pub(crate) shared: Arc<LinkShared>,
    pub(crate) incoming: Receiver<StreamHandle>,
    pub(crate) timing: Timing,
}

impl LinkHandle {
    /// Whether a connection is currently established.
    pub fn is_up(&self) -> bool {
        self.shared.up.load(Ordering::Acquire)
    }

    /// Successful connections so far.
    pub fn connects(&self) -> u64 {
        self.shared.connects.load(Ordering::Acquire)
    }

    /// Opens a stream to the peer; fails fast while offline.
    pub fn open_stream(&self) -> Result<StreamHandle, NetError> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.cmd
            .send(Cmd::Open(tx))
            .map_err(|_| NetError::Offline)?;
        match rx.recv_timeout(self.timing.request) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => Err(NetError::Timeout),
            Err(RecvTimeoutError::Disconnected) => Err(NetError::LinkDown),
        }
    }

    /// Waits up to `timeout` for a stream the peer opened.
    pub fn accept_stream(&self, timeout: Duration) -> Result<StreamHandle, NetError> {
        match self.incoming.recv_timeout(timeout) {
            Ok(s) => Ok(s),
            Err(RecvTimeoutError::Timeout) => Err(NetError::Timeout),
            Err(RecvTimeoutError::Disconnected) => Err(NetError::LinkDown),
        }
    }

    /// Closes the link and stops reconnecting.
    pub fn close(&self) {
        // The network runtime may already be gone.
        let _ = self.cmd.send(Cmd::Shutdown);
    }
}

impl Drop for LinkHandle {
    fn drop(&mut self) {
        self.close();
    }
}

/// One multiplexed stream, usable from synchronous code (never call it from async code:
/// `write` blocks).
pub struct StreamHandle {
    id: u32,
    cmd: CmdTx,
    out: DataTx,
    ctl: CtlTx,
    rx: Receiver<StreamMsg>,
    credit: Arc<CreditCell>,
    budget: Arc<RecvBudget>,
    recv: RecvWindow,
    timing: Timing,
    closed: AtomicBool,
}

impl StreamHandle {
    pub(crate) fn new(
        id: u32,
        cmd: CmdTx,
        queues: (DataTx, CtlTx),
        rx: Receiver<StreamMsg>,
        credit: Arc<CreditCell>,
        budget: Arc<RecvBudget>,
        timing: Timing,
    ) -> Self {
        Self {
            id,
            cmd,
            out: queues.0,
            ctl: queues.1,
            rx,
            credit,
            budget,
            recv: RecvWindow::new(timing.window),
            timing,
            closed: AtomicBool::new(false),
        }
    }

    /// The stream id (odd: opened by the dialing side).
    pub fn id(&self) -> u32 {
        self.id
    }

    fn queue(&self, frame: Vec<u8>) -> Result<(), NetError> {
        self.out
            .blocking_send(frame)
            .map_err(|_| NetError::LinkDown)
    }

    /// Takes credit for up to `want` bytes; a timeout closes the stream (what was queued
    /// before it cannot be retracted, so the stream would be corrupt for the peer anyway).
    fn credit_for(&self, want: usize) -> Result<usize, NetError> {
        let got = self.credit.take(want, self.timing.request);
        if got == Err(NetError::Timeout) {
            self.close();
        }
        got
    }

    /// Sends all of `data`, blocking only while the peer has granted no credit (at most
    /// `Timing::request` per wait) or the writer queue is full.
    pub fn write(&mut self, data: &[u8]) -> Result<(), NetError> {
        let mut rest = data;
        while !rest.is_empty() {
            let n = self.credit_for(rest.len())?;
            let (head, tail) = rest.split_at_checked(n).ok_or(NetError::Closed)?;
            self.queue(Frame::data_frame(self.id, head))?;
            rest = tail;
        }
        Ok(())
    }

    /// Like [`StreamHandle::write`] but takes ownership: a chunk that fits one frame and the
    /// available credit reuses the buffer's allocation instead of copying into a new one.
    pub fn write_owned(&mut self, data: Vec<u8>) -> Result<(), NetError> {
        if data.is_empty() {
            return Ok(());
        }
        if data.len() > wire::MAX_CHUNK {
            return self.write(&data);
        }
        let n = self.credit_for(data.len())?;
        if n == data.len() {
            return self.queue(Frame::data_frame_owned(self.id, data));
        }
        let (head, tail) = data.split_at_checked(n).ok_or(NetError::Closed)?;
        self.queue(Frame::data_frame(self.id, head))?;
        self.write(tail)
    }

    /// The next chunk of data; `Ok(None)` once the peer closed its side.
    pub fn read(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, NetError> {
        match self.rx.recv_timeout(timeout) {
            Ok(StreamMsg::Data(bytes)) => {
                if let Some(n) = self.recv.consumed(bytes.len()) {
                    // Straight to the writer's control queue: no hop through the driver. The
                    // budget is restored first so the peer's next data is never refused.
                    self.budget.restore(n);
                    // The link may be gone; the next read reports it.
                    let _ = self.ctl.send(Frame::Credit { id: self.id, n }.encode());
                }
                Ok(Some(bytes))
            }
            Ok(StreamMsg::Closed) => Ok(None),
            Err(RecvTimeoutError::Timeout) => Err(NetError::Timeout),
            Err(RecvTimeoutError::Disconnected) => Err(NetError::LinkDown),
        }
    }

    /// Ends the local side of the stream. The `Close` frame is queued behind the stream's own
    /// data so the peer sees every byte before it.
    pub fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.credit.kill(NetError::Closed);
        let frame = Frame::Close { id: self.id }.encode();
        // Inside the runtime (a handle dropped by the driver) blocking is forbidden.
        let queued = if Handle::try_current().is_ok() {
            self.out.try_send(frame).is_ok()
        } else {
            self.out.blocking_send(frame).is_ok()
        };
        // The runtime may already be gone.
        let _ = self.cmd.send(Cmd::CloseStream {
            id: self.id,
            frame_sent: queued,
        });
    }
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        self.close();
    }
}

/// Accepted links of one listener.
pub struct Listener {
    addr: SocketAddr,
    links: Receiver<LinkHandle>,
}

impl Listener {
    /// The bound address.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Waits up to `timeout` for the next authenticated inbound link.
    pub fn accept(&self, timeout: Duration) -> Result<LinkHandle, NetError> {
        match self.links.recv_timeout(timeout) {
            Ok(l) => Ok(l),
            Err(RecvTimeoutError::Timeout) => Err(NetError::Timeout),
            Err(RecvTimeoutError::Disconnected) => Err(NetError::LinkDown),
        }
    }
}

/// The network runtime: [`NET_WORKERS`] threads, shut down when dropped.
pub struct NetRuntime {
    rt: Option<Runtime>,
    handle: Handle,
}

impl NetRuntime {
    /// Starts the runtime with [`NET_WORKERS`] worker threads.
    pub fn start() -> io::Result<Self> {
        Self::start_with(NET_WORKERS)
    }

    /// Starts the runtime with `workers` threads.
    pub fn start_with(workers: usize) -> io::Result<Self> {
        let rt = Builder::new_multi_thread()
            .worker_threads(workers.max(1))
            .thread_name("net-rt")
            .enable_all()
            .build()?;
        let handle = rt.handle().clone();
        Ok(Self {
            rt: Some(rt),
            handle,
        })
    }

    pub(crate) fn handle(&self) -> &Handle {
        &self.handle
    }

    /// Keeps a link to `addr` up, reconnecting with backoff, until the handle is dropped.
    pub fn dial(&self, addr: String, auth: LinkAuth, timing: Timing) -> LinkHandle {
        let (cmd, cmd_rx) = tmpsc::unbounded_channel();
        let (inc_tx, incoming) = std::sync::mpsc::channel();
        let shared = Arc::new(LinkShared::default());
        let task = conn::manage_dial(
            addr,
            auth,
            timing,
            Arc::clone(&shared),
            cmd.clone(),
            cmd_rx,
            inc_tx,
        );
        self.handle.spawn(task);
        LinkHandle {
            cmd,
            shared,
            incoming,
            timing,
        }
    }

    /// Accepts authenticated links from the one paired host `auth` describes.
    pub fn listen(&self, addr: &str, auth: LinkAuth, timing: Timing) -> io::Result<Listener> {
        let std_listener = std::net::TcpListener::bind(addr)?;
        std_listener.set_nonblocking(true)?;
        let local = std_listener.local_addr()?;
        let (tx, links) = std::sync::mpsc::channel();
        let _guard = self.handle.enter();
        let listener = tokio::net::TcpListener::from_std(std_listener)?;
        self.handle
            .spawn(conn::accept_loop(listener, auth, timing, tx));
        Ok(Listener { addr: local, links })
    }
}

impl Drop for NetRuntime {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            // Tasks are cancelled; a stuck one must not hold up the daemon.
            rt.shutdown_timeout(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests;
