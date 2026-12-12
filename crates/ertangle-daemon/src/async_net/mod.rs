//! T188 spike: the cross-host network layer on a tokio `current_thread` runtime.
//!
//! The daemon core stays synchronous. This module owns ONE runtime thread; the core talks to
//! it only through channels: commands go in over an unbounded tokio channel (their volume is
//! bounded by the credit windows and by callers blocking for a reply), events and stream data
//! come back over `std::sync::mpsc`, and every blocking wait on the core side carries a timeout.
//!
//! Guard rails: no lock is held across an `.await` (the module has no locks at all, only
//! atomics), every connection has exactly one writer task, and every network wait on the async
//! side is wrapped in `tokio::time::timeout`.
//!
//! Layers: [`wire`] (pure framing, credit windows, stream table) -> `conn` (Noise handshake,
//! reader/writer tasks, link driver) -> this file (sync-facing handles).
#![warn(clippy::await_holding_lock)]

mod conn;
pub mod wire;

use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use tokio::runtime::{Builder, Handle};
use tokio::sync::{mpsc as tmpsc, Notify};

pub use crate::noise::{Psk, StaticKey};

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

/// Timing knobs; tests shrink them.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// TCP connect.
    pub connect: Duration,
    /// Whole Noise handshake.
    pub handshake: Duration,
    /// One socket write.
    pub write: Duration,
    /// How long a core-side request (open, write) waits for the network thread.
    pub request: Duration,
    /// Idle time before a heartbeat ping.
    pub heartbeat_interval: Duration,
    /// Silence after a ping before the link is declared dead.
    pub heartbeat_timeout: Duration,
    /// First reconnect delay.
    pub backoff_base: Duration,
    /// Reconnect delay ceiling.
    pub backoff_max: Duration,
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

/// What a core-side caller asks the network thread to do.
pub(crate) enum Cmd {
    Open(std::sync::mpsc::SyncSender<Result<StreamHandle, NetError>>),
    Write {
        id: u32,
        data: Vec<u8>,
        cancelled: Arc<AtomicBool>,
        reply: std::sync::mpsc::SyncSender<Result<(), NetError>>,
    },
    Consumed {
        id: u32,
        n: usize,
    },
    CloseStream(u32),
    Shutdown,
}

pub(crate) type CmdTx = tmpsc::UnboundedSender<Cmd>;

/// State shared between a [`LinkHandle`] and its tasks.
#[derive(Default)]
pub(crate) struct LinkShared {
    pub(crate) up: AtomicBool,
    pub(crate) connects: AtomicU64,
}

/// Messages from the network thread to one stream's reader.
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
        // The network thread may already be gone.
        let _ = self.cmd.send(Cmd::Shutdown);
    }
}

impl Drop for LinkHandle {
    fn drop(&mut self) {
        self.close();
    }
}

/// One multiplexed stream, usable from synchronous code.
pub struct StreamHandle {
    id: u32,
    cmd: CmdTx,
    rx: Receiver<StreamMsg>,
    timing: Timing,
    broken: bool,
}

impl StreamHandle {
    pub(crate) fn new(id: u32, cmd: CmdTx, rx: Receiver<StreamMsg>, timing: Timing) -> Self {
        Self {
            id,
            cmd,
            rx,
            timing,
            broken: false,
        }
    }

    /// The stream id (odd: opened by the dialing side).
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Sends all of `data`, waiting for flow-control credit as needed. After a timeout the
    /// stream is broken (part of `data` may have been sent) and is closed.
    pub fn write(&mut self, data: &[u8]) -> Result<(), NetError> {
        if self.broken {
            return Err(NetError::Closed);
        }
        let (reply, rx) = std::sync::mpsc::sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let cmd = Cmd::Write {
            id: self.id,
            data: data.to_vec(),
            cancelled: Arc::clone(&cancelled),
            reply,
        };
        self.cmd.send(cmd).map_err(|_| NetError::LinkDown)?;
        match rx.recv_timeout(self.timing.request) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => {
                cancelled.store(true, Ordering::Release);
                self.broken = true;
                // The network thread may already be gone.
                let _ = self.cmd.send(Cmd::CloseStream(self.id));
                Err(NetError::Timeout)
            }
            Err(RecvTimeoutError::Disconnected) => Err(NetError::LinkDown),
        }
    }

    /// The next chunk of data; `Ok(None)` once the peer closed its side.
    pub fn read(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, NetError> {
        match self.rx.recv_timeout(timeout) {
            Ok(StreamMsg::Data(bytes)) => {
                // The network thread may already be gone; then the next read reports it.
                let _ = self.cmd.send(Cmd::Consumed {
                    id: self.id,
                    n: bytes.len(),
                });
                Ok(Some(bytes))
            }
            Ok(StreamMsg::Closed) => Ok(None),
            Err(RecvTimeoutError::Timeout) => Err(NetError::Timeout),
            Err(RecvTimeoutError::Disconnected) => Err(NetError::LinkDown),
        }
    }

    /// Ends the local side of the stream.
    pub fn close(&self) {
        // The network thread may already be gone.
        let _ = self.cmd.send(Cmd::CloseStream(self.id));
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

/// The single network thread: a `current_thread` tokio runtime parked until dropped.
pub struct NetRuntime {
    handle: Handle,
    stop: Arc<Notify>,
    thread: Option<JoinHandle<()>>,
}

impl NetRuntime {
    /// Starts the runtime thread.
    pub fn start() -> io::Result<Self> {
        let rt = Builder::new_current_thread().enable_all().build()?;
        let handle = rt.handle().clone();
        let stop = Arc::new(Notify::new());
        let parked = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("net-rt".into())
            .spawn(move || rt.block_on(parked.notified()))?;
        Ok(Self {
            handle,
            stop,
            thread: Some(thread),
        })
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
        self.stop.notify_one();
        if let Some(t) = self.thread.take() {
            // A panicked runtime thread has nothing left to clean up.
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests;
