//! Transport of host-to-host links: a `Noise_IKpsk2` connection carrying multiplexed streams
//! with per-stream flow control, on a small tokio runtime.
//!
//! The daemon core stays synchronous. It reaches the runtime only through channels and shared
//! credit counters, and sees every stream as a blocking byte stream ([`StreamHandle`]).
//!
//! Data path of a write (no round trip to the runtime): the caller waits for flow-control
//! credit on its own thread (a `Condvar` in [`CreditCell`]), frames the chunk and hands it to
//! the connection's bounded writer queue; the single writer task seals a batch of queued frames
//! and writes them at once. Control frames use a separate unbounded queue that the writer drains
//! first, so the driver never blocks and a stalled stream cannot stall the link.
//!
//! Ordering rules: a stream's `Open` goes out before its data; its `Close` goes out behind its
//! data; control frames overtake data; receive credit is restored before the `Credit` frame that
//! lets the peer use it.
//!
//! Guard rails: no lock is held across an `.await`, one writer task per connection, every wait
//! has a timeout or is ended by the heartbeat closing the link, and blocking calls must not run
//! on a runtime thread (checked by a debug assertion).
//!
//! Layers: [`wire`] (pure framing, credit windows, stream table) -> `conn` (Noise handshake,
//! reader/writer tasks, link driver) -> this file (sync-facing handles).
#![warn(clippy::await_holding_lock)]

mod conn;
pub mod wire;

use std::io;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::runtime::{Builder, Handle, Runtime};
use tokio::sync::mpsc as tmpsc;
use tokio::sync::mpsc::error::{SendTimeoutError, TrySendError};

use crate::noise::HandshakeError;
pub use crate::noise::{Psk, StaticKey};
use wire::{Frame, RecvBudget, RecvWindow, SendWindow};

/// Why a network operation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    /// A wait on the network layer ran out of time.
    Timeout,
    /// The link dropped.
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

impl From<NetError> for io::Error {
    fn from(e: NetError) -> Self {
        let kind = match e {
            NetError::Timeout => io::ErrorKind::TimedOut,
            NetError::Closed => io::ErrorKind::BrokenPipe,
            NetError::LinkDown => io::ErrorKind::ConnectionReset,
            _ => io::ErrorKind::Other,
        };
        io::Error::new(kind, e)
    }
}

/// Timing and sizing knobs; tests shrink the timings.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// TCP connect.
    pub connect: Duration,
    /// Whole Noise handshake, and the wait for an initiator's first record.
    pub handshake: Duration,
    /// One socket write.
    pub write: Duration,
    /// Default limit of a core-side wait (open a stream, wait for credit or queue room).
    pub request: Duration,
    /// Time between heartbeat pings.
    pub heartbeat_interval: Duration,
    /// The link is dead when nothing arrived for `heartbeat_interval` plus this.
    pub heartbeat_timeout: Duration,
    /// Frames the writer queue of one connection holds before callers block.
    pub queue: usize,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(5),
            handshake: crate::noise::HANDSHAKE_TIMEOUT,
            write: Duration::from_secs(5),
            request: Duration::from_secs(5),
            heartbeat_interval: Duration::from_secs(15),
            heartbeat_timeout: Duration::from_secs(10),
            queue: 64,
        }
    }
}

/// Credentials of an outbound `Noise_IKpsk2` link.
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
    Open {
        window: u32,
        reply: std::sync::mpsc::SyncSender<Result<StreamHandle, NetError>>,
    },
    /// The local side closed `id`. `frame_sent` is `false` when the `Close` frame could not be
    /// queued behind the stream's data and the driver must send it.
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

/// Blocking calls on a runtime thread would stall every link sharing it.
fn assert_off_runtime() {
    debug_assert!(
        Handle::try_current().is_err(),
        "blocking transport call on a runtime thread"
    );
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
        assert_off_runtime();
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

/// State shared between a [`LinkHandle`] and its driver.
#[derive(Default)]
pub(crate) struct LinkShared {
    pub(crate) up: AtomicBool,
    /// A record of the peer was opened: with `IKpsk2` only then is the PSK proven.
    pub(crate) confirmed: AtomicBool,
}

/// Messages from the driver to one stream's reader.
pub(crate) enum StreamMsg {
    Data(Vec<u8>),
    Closed,
}

/// The core's handle to one connection. Dropping it closes the connection.
pub struct LinkHandle {
    cmd: CmdTx,
    shared: Arc<LinkShared>,
    timing: Timing,
}

impl LinkHandle {
    /// Whether the connection is still established.
    pub fn is_up(&self) -> bool {
        self.shared.up.load(Ordering::Acquire)
    }

    /// Whether the peer has proven the PSK by sending a record that opened.
    pub fn is_confirmed(&self) -> bool {
        self.shared.confirmed.load(Ordering::Acquire)
    }

    /// Opens a stream with a receive window of `window` bytes in each direction.
    pub fn open_stream(&self, window: u32) -> Result<StreamHandle, NetError> {
        assert_off_runtime();
        let (reply, rx) = std::sync::mpsc::sync_channel(1);
        self.cmd
            .send(Cmd::Open { window, reply })
            .map_err(|_| NetError::LinkDown)?;
        match rx.recv_timeout(self.timing.request) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => Err(NetError::Timeout),
            Err(RecvTimeoutError::Disconnected) => Err(NetError::LinkDown),
        }
    }

    /// Drops the connection; every stream on it fails.
    pub fn close(&self) {
        // The driver may already have ended.
        let _ = self.cmd.send(Cmd::Shutdown);
    }
}

impl Drop for LinkHandle {
    fn drop(&mut self) {
        self.close();
    }
}

/// Streams the peer opens on one link.
pub struct Incoming(Receiver<StreamHandle>);

impl Incoming {
    /// Waits up to `timeout` for the next stream; `Ok(None)` when none came in time and
    /// [`NetError::LinkDown`] once the link ended.
    pub fn accept(&self, timeout: Duration) -> Result<Option<StreamHandle>, NetError> {
        assert_off_runtime();
        match self.0.recv_timeout(timeout) {
            Ok(s) => Ok(Some(s)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(NetError::LinkDown),
        }
    }
}

/// Receive side of a stream; one reader at a time.
struct ReadState {
    rx: Receiver<StreamMsg>,
    /// The part of the last chunk the caller has not taken yet.
    rest: Vec<u8>,
    pos: usize,
    window: RecvWindow,
    eof: bool,
}

/// Everything a new [`StreamHandle`] is wired to.
pub(crate) struct StreamWiring {
    pub(crate) id: u32,
    pub(crate) cmd: CmdTx,
    pub(crate) out: DataTx,
    pub(crate) ctl: CtlTx,
    pub(crate) rx: Receiver<StreamMsg>,
    pub(crate) credit: Arc<CreditCell>,
    pub(crate) budget: Arc<RecvBudget>,
    pub(crate) window: u32,
    pub(crate) timing: Timing,
    pub(crate) handle: Handle,
}

/// One multiplexed stream, used like a blocking socket. All methods take `&self`, so clones of
/// an `Arc` can read, write and shut down from different threads. Never call it from async code.
pub struct StreamHandle {
    id: u32,
    cmd: CmdTx,
    out: DataTx,
    ctl: CtlTx,
    read: Mutex<ReadState>,
    /// Keeps the chunks of concurrent writes from interleaving.
    write: Mutex<()>,
    credit: Arc<CreditCell>,
    budget: Arc<RecvBudget>,
    closed: AtomicBool,
    /// Milliseconds; 0 means no limit.
    read_timeout: AtomicU64,
    write_timeout: AtomicU64,
    default_timeout: Duration,
    handle: Handle,
}

fn millis(t: Option<Duration>) -> u64 {
    t.map_or(0, |d| {
        u64::try_from(d.as_millis()).unwrap_or(u64::MAX).max(1)
    })
}

impl StreamHandle {
    pub(crate) fn new(w: StreamWiring) -> Self {
        Self {
            id: w.id,
            cmd: w.cmd,
            out: w.out,
            ctl: w.ctl,
            read: Mutex::new(ReadState {
                rx: w.rx,
                rest: Vec::new(),
                pos: 0,
                window: RecvWindow::new(w.window),
                eof: false,
            }),
            write: Mutex::new(()),
            credit: w.credit,
            budget: w.budget,
            closed: AtomicBool::new(false),
            read_timeout: AtomicU64::new(0),
            write_timeout: AtomicU64::new(0),
            default_timeout: w.timing.request,
            handle: w.handle,
        }
    }

    /// The stream id (odd: opened by the dialing side).
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Limits each [`StreamHandle::read`]; `None` waits until data, close or link loss (the
    /// heartbeat ends a dead link).
    pub fn set_read_timeout(&self, t: Option<Duration>) {
        self.read_timeout.store(millis(t), Ordering::Release);
    }

    /// Limits each wait of a write; `None` uses [`Timing::request`].
    pub fn set_write_timeout(&self, t: Option<Duration>) {
        self.write_timeout.store(millis(t), Ordering::Release);
    }

    fn write_limit(&self) -> Duration {
        match self.write_timeout.load(Ordering::Acquire) {
            0 => self.default_timeout,
            ms => Duration::from_millis(ms),
        }
    }

    /// Queues an encoded frame for the writer task, waiting at most `limit` for room.
    fn queue(&self, frame: Vec<u8>, limit: Duration) -> Result<(), NetError> {
        assert_off_runtime();
        match self.out.try_send(frame) {
            Ok(()) => Ok(()),
            Err(TrySendError::Closed(_)) => Err(NetError::LinkDown),
            Err(TrySendError::Full(frame)) => self
                .handle
                .block_on(self.out.send_timeout(frame, limit))
                .map_err(|e| match e {
                    SendTimeoutError::Timeout(_) => NetError::Timeout,
                    SendTimeoutError::Closed(_) => NetError::LinkDown,
                }),
        }
    }

    /// Sends all of `data`, blocking while the peer has granted no credit or the writer queue
    /// is full. After a timeout the stream is closed: part of `data` may already be out.
    pub fn send(&self, data: &[u8]) -> Result<(), NetError> {
        let _order = guard(&self.write);
        let limit = self.write_limit();
        let mut rest = data;
        while !rest.is_empty() {
            let sent = self.credit.take(rest.len(), limit).and_then(|n| {
                let (head, tail) = rest.split_at_checked(n).ok_or(NetError::Closed)?;
                self.queue(Frame::data_frame(self.id, head), limit)?;
                Ok(tail)
            });
            match sent {
                Ok(tail) => rest = tail,
                Err(e) => {
                    if e == NetError::Timeout {
                        self.close();
                    }
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// Whether the peer has neither closed the stream nor left anything unread on it. A stream
    /// that is not quiet must be discarded: the probe may have taken a chunk from it.
    pub(crate) fn is_quiet(&self) -> bool {
        let st = guard(&self.read);
        !self.closed.load(Ordering::Acquire)
            && !st.eof
            && st.pos >= st.rest.len()
            && matches!(st.rx.try_recv(), Err(TryRecvError::Empty))
    }

    /// Copies received bytes into `buf`; `Ok(0)` once the stream is closed.
    pub fn recv(&self, buf: &mut [u8]) -> Result<usize, NetError> {
        assert_off_runtime();
        let mut st = guard(&self.read);
        loop {
            let pending = st.rest.get(st.pos..).unwrap_or_default();
            if !pending.is_empty() {
                let n = pending.len().min(buf.len());
                if let (Some(dst), Some(src)) = (buf.get_mut(..n), pending.get(..n)) {
                    dst.copy_from_slice(src);
                }
                st.pos = st.pos.saturating_add(n);
                self.consumed(&mut st.window, n);
                return Ok(n);
            }
            if st.eof || self.closed.load(Ordering::Acquire) {
                return Ok(0);
            }
            let msg = match self.read_timeout.load(Ordering::Acquire) {
                0 => st.rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                ms => st.rx.recv_timeout(Duration::from_millis(ms)),
            };
            match msg {
                Ok(StreamMsg::Data(bytes)) => {
                    st.rest = bytes;
                    st.pos = 0;
                }
                Ok(StreamMsg::Closed) => st.eof = true,
                Err(RecvTimeoutError::Timeout) => return Err(NetError::Timeout),
                // Our own close drops the sender too.
                Err(RecvTimeoutError::Disconnected) if self.closed.load(Ordering::Acquire) => {
                    return Ok(0)
                }
                Err(RecvTimeoutError::Disconnected) => return Err(NetError::LinkDown),
            }
        }
    }

    /// Returns credit for `n` bytes the application took.
    fn consumed(&self, window: &mut RecvWindow, n: usize) {
        if let Some(credit) = window.consumed(n) {
            // Restored before the frame is sent, so the peer's next data is never refused.
            self.budget.restore(credit);
            // The link may be gone; the next read reports it.
            let _ = self.ctl.send(
                Frame::Credit {
                    id: self.id,
                    n: credit,
                }
                .encode(),
            );
        }
    }

    /// Closes both directions and wakes a blocked reader or writer. The `Close` frame is queued
    /// behind the stream's own data so the peer sees every byte before it.
    pub fn close(&self) {
        // Inside the runtime (a handle dropped by the driver) blocking is forbidden.
        self.finish(Handle::try_current().is_err());
    }

    /// Like [`StreamHandle::close`], but never blocks: with a full writer queue the `Close`
    /// frame may overtake queued data. For kicking a stuck stream.
    pub fn abort(&self) {
        self.finish(false);
    }

    fn finish(&self, may_block: bool) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.credit.kill(NetError::Closed);
        let frame = Frame::Close { id: self.id }.encode();
        let queued = if may_block {
            self.queue(frame, self.write_limit()).is_ok()
        } else {
            self.out.try_send(frame).is_ok()
        };
        // The driver may already have ended.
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

/// The network runtime, shut down when dropped.
pub struct NetRuntime {
    rt: Option<Runtime>,
    handle: Handle,
}

impl NetRuntime {
    /// Starts the runtime with `workers` threads.
    pub fn start(workers: usize) -> io::Result<Self> {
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

    /// Dials `addr` and completes the `IKpsk2` handshake.
    pub fn connect(
        &self,
        addr: std::net::SocketAddr,
        auth: &LinkAuth,
        timing: Timing,
    ) -> Result<(LinkHandle, Incoming), NetError> {
        assert_off_runtime();
        let conn = self.handle.block_on(conn::dial(addr, auth, &timing))?;
        Ok(self.run(conn, true, timing))
    }

    /// Completes the responder side of `IKpsk2` on an accepted socket whose preamble is still
    /// unread. `peer_by_key` maps the initiator's static key to its PSK.
    ///
    /// The PSK is only proven by the initiator's first record, so the caller must not treat the
    /// link as authenticated before a stream arrives (see [`LinkHandle::is_confirmed`]).
    pub fn accept<T: Send>(
        &self,
        tcp: TcpStream,
        local: &StaticKey,
        peer_by_key: impl FnOnce(&[u8; 32]) -> Result<(Psk, T), &'static str> + Send,
        timing: Timing,
    ) -> Result<(LinkHandle, Incoming, T), HandshakeError> {
        assert_off_runtime();
        let (conn, identity) =
            self.handle
                .block_on(conn::respond(tcp, local, peer_by_key, &timing))?;
        let (link, incoming) = self.run(conn, false, timing);
        Ok((link, incoming, identity))
    }

    fn run(&self, conn: conn::Conn, dialer: bool, timing: Timing) -> (LinkHandle, Incoming) {
        let (cmd, cmd_rx) = tmpsc::unbounded_channel();
        let (inc_tx, inc_rx): (Sender<StreamHandle>, _) = std::sync::mpsc::channel();
        let shared = Arc::new(LinkShared::default());
        shared.up.store(true, Ordering::Release);
        self.handle.spawn(conn::drive(conn::DriveArgs {
            conn,
            dialer,
            timing,
            shared: Arc::clone(&shared),
            cmd_tx: cmd.clone(),
            cmd_rx,
            incoming: inc_tx,
        }));
        let link = LinkHandle {
            cmd,
            shared,
            timing,
        };
        (link, Incoming(inc_rx))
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
