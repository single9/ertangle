//! Measurement helpers (T188): a Noise link with no multiplexing, no flow control and no
//! driver, only the handshake plus the same reader and writer tasks the mux uses. It isolates
//! what the mux layer costs on top of the raw async transport.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::net::TcpListener;
use tokio::sync::mpsc as tmpsc;
use tokio::task::JoinHandle;

use super::conn::{dial_once, handshake_responder, writer_task, Conn, RecordSource, Sealer};
use super::{LinkAuth, NetError, NetRuntime, Timing};

/// One raw link: `send` queues plaintext records, the reader counts received bytes.
pub struct RawLink {
    tx: tmpsc::Sender<Vec<u8>>,
    // Held so the writer's control queue stays open and idle.
    _ctl: tmpsc::UnboundedSender<Vec<u8>>,
    received: Arc<AtomicU64>,
    first_ns: Arc<AtomicU64>,
    base: Instant,
    tasks: Vec<JoinHandle<()>>,
}

impl RawLink {
    /// Queues one record (at most one Noise record of plaintext); blocks while the queue is full.
    pub fn send(&self, chunk: Vec<u8>) -> Result<(), NetError> {
        self.tx.blocking_send(chunk).map_err(|_| NetError::LinkDown)
    }

    /// Bytes received so far.
    pub fn received(&self) -> u64 {
        self.received.load(Ordering::Acquire)
    }

    /// When the first byte arrived.
    pub fn first_byte_at(&self) -> Option<Instant> {
        match self.first_ns.load(Ordering::Acquire) {
            0 => None,
            ns => Some(self.base + Duration::from_nanos(ns)),
        }
    }
}

impl Drop for RawLink {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

fn start(conn: Conn, timing: &Timing) -> RawLink {
    let (rd, wr) = conn.tcp.into_split();
    let (tx, data_rx) = tmpsc::channel(timing.queue.max(1));
    let (ctl, ctl_rx) = tmpsc::unbounded_channel();
    let received = Arc::new(AtomicU64::new(0));
    let first_ns = Arc::new(AtomicU64::new(0));
    let base = Instant::now();
    let mut src = RecordSource::new(rd, Arc::clone(&conn.transport));
    let (rx_count, rx_first) = (Arc::clone(&received), Arc::clone(&first_ns));
    let reader = tokio::spawn(async move {
        while let Ok(n) = src.next().await {
            let ns = u64::try_from(base.elapsed().as_nanos())
                .unwrap_or(u64::MAX)
                .max(1);
            // Only the first record sets it.
            let _ = rx_first.compare_exchange(0, ns, Ordering::AcqRel, Ordering::Acquire);
            rx_count.fetch_add(u64::try_from(n).unwrap_or(0), Ordering::AcqRel);
        }
    });
    let writer = tokio::spawn(writer_task(
        wr,
        Sealer::new(conn.transport),
        ctl_rx,
        data_rx,
        timing.write,
    ));
    RawLink {
        tx,
        _ctl: ctl,
        received,
        first_ns,
        base,
        tasks: vec![reader, writer],
    }
}

impl NetRuntime {
    /// Dials `addr` once and returns the raw link (blocks until the handshake finishes).
    pub fn raw_connect(
        &self,
        addr: &str,
        auth: &LinkAuth,
        timing: &Timing,
    ) -> Result<RawLink, NetError> {
        let conn = self.handle().block_on(dial_once(addr, auth, timing))?;
        let _guard = self.handle().enter();
        Ok(start(conn, timing))
    }

    /// Binds `addr` and accepts exactly one raw link; `on_ready` runs once the socket is bound.
    pub fn raw_accept(
        &self,
        addr: &str,
        auth: &LinkAuth,
        timing: &Timing,
        on_ready: impl FnOnce(),
    ) -> Result<RawLink, NetError> {
        let conn = self.handle().block_on(async {
            let listener = TcpListener::bind(addr).await?;
            on_ready();
            let (tcp, _) = listener.accept().await?;
            tcp.set_nodelay(true)?;
            handshake_responder(tcp, auth, timing).await
        })?;
        let _guard = self.handle().enter();
        Ok(start(conn, timing))
    }
}
