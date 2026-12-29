//! Async side of a link: the `Noise_IKpsk2` handshake, the per-connection reader and writer
//! tasks and the link driver.
//!
//! One connection = three tasks: a reader (socket -> decrypted frames), a driver (owns the
//! protocol state: stream table, heartbeat) and a writer (the only task that touches the
//! socket's write half and the send nonce). Stream data never passes through the driver on the
//! way out: callers queue encoded frames straight to the writer.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use snow::StatelessTransportState;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;
use tokio::sync::mpsc as tmpsc;
use tokio::time::{interval, timeout, MissedTickBehavior};

use super::wire::{Action, Frame, RecordReader, RecvBudget, StreamTable};
use super::{
    Cmd, CmdTx, CreditCell, DataTx, LinkAuth, LinkShared, NetError, Psk, StaticKey, StreamHandle,
    StreamMsg, StreamWiring, Timing,
};
use crate::noise::{
    builder, framed, read_message, write_message, HandshakeError, Pattern, MAX_MESSAGE,
    MAX_PLAINTEXT,
};

/// A handshaken connection.
pub(crate) struct Conn {
    tcp: TcpStream,
    transport: Arc<StatelessTransportState>,
}

impl Conn {
    fn new(tcp: TcpStream, hs: snow::HandshakeState) -> Result<Self, HandshakeError> {
        Ok(Self {
            tcp,
            transport: Arc::new(hs.into_stateless_transport_mode()?),
        })
    }
}

async fn read_frame(tcp: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 2];
    tcp.read_exact(&mut len).await?;
    let mut body = vec![0u8; usize::from(u16::from_be_bytes(len))];
    tcp.read_exact(&mut body).await?;
    Ok(body)
}

/// Initiator side of a link handshake ([`Pattern::IkLink`]).
async fn initiate(mut tcp: TcpStream, auth: &LinkAuth) -> Result<Conn, HandshakeError> {
    let preamble = Pattern::IkLink.preamble();
    let mut hs = builder(Pattern::IkLink, &preamble)?
        .local_private_key(&auth.local.private)?
        .remote_public_key(&auth.remote_public)?
        .psk(2, &auth.psk.0)?
        .build_initiator()?;
    let first = framed(&write_message(&mut hs)?)?;
    let mut wire = preamble;
    wire.extend_from_slice(&first);
    tcp.write_all(&wire).await?;
    // A peer that does not accept us closes the connection without an answer.
    let reply = read_frame(&mut tcp).await.map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::ConnectionAborted => HandshakeError::Failed("closed"),
        _ => HandshakeError::Io(e),
    })?;
    read_message(&mut hs, &reply)?;
    Conn::new(tcp, hs)
}

/// Connects to `addr` and runs the initiator handshake.
pub(super) async fn dial(addr: SocketAddr, auth: &LinkAuth, t: &Timing) -> Result<Conn, NetError> {
    let tcp = timeout(t.connect, TcpStream::connect(addr))
        .await
        .map_err(|_| NetError::Timeout)??;
    tcp.set_nodelay(true)?;
    timeout(t.handshake, initiate(tcp, auth))
        .await
        .map_err(|_| NetError::Timeout)?
        .map_err(|e| match e {
            HandshakeError::Failed(reason) => NetError::Handshake(reason),
            HandshakeError::Legacy => NetError::Handshake("legacy"),
            HandshakeError::Io(e) => NetError::Io(e.to_string()),
        })
}

/// Responder side of a link handshake; the failure reasons match `noise::accept`.
pub(super) async fn respond<T>(
    tcp: std::net::TcpStream,
    local: &StaticKey,
    peer_by_key: impl FnOnce(&[u8; 32]) -> Result<(Psk, T), &'static str>,
    t: &Timing,
) -> Result<(Conn, T), HandshakeError> {
    tcp.set_nonblocking(true)?;
    let mut tcp = TcpStream::from_std(tcp)?;
    tcp.set_nodelay(true)?;
    let run = async move {
        let want = Pattern::IkLink.preamble();
        let mut preamble = vec![0u8; want.len()];
        tcp.read_exact(&mut preamble).await?;
        if preamble != want {
            return Err(HandshakeError::Failed("bad_preamble"));
        }
        let first = read_frame(&mut tcp).await?;
        let mut hs = builder(Pattern::IkLink, &preamble)?
            .local_private_key(&local.private)?
            .build_responder()?;
        read_message(&mut hs, &first).map_err(|_| HandshakeError::Failed("bad_message"))?;
        let remote: [u8; 32] = hs
            .get_remote_static()
            .and_then(|k| k.try_into().ok())
            .ok_or(HandshakeError::Failed("no_static_key"))?;
        let (psk, identity) = peer_by_key(&remote).map_err(HandshakeError::Failed)?;
        hs.set_psk(2, &psk.0)?;
        let reply = framed(&write_message(&mut hs)?)?;
        tcp.write_all(&reply).await?;
        Ok((Conn::new(tcp, hs)?, identity))
    };
    timeout(t.handshake, run)
        .await
        .map_err(|_| HandshakeError::Io(io::ErrorKind::TimedOut.into()))?
}

const READ_BUF_MAX: usize = 64 * 1024;

/// Reads length-prefixed Noise records off the socket and opens them into a reused buffer.
struct RecordSource {
    rd: OwnedReadHalf,
    transport: Arc<StatelessTransportState>,
    records: RecordReader,
    buf: Vec<u8>,
    plain: Vec<u8>,
    nonce: u64,
}

impl RecordSource {
    fn new(rd: OwnedReadHalf, transport: Arc<StatelessTransportState>) -> Self {
        Self {
            rd,
            transport,
            records: RecordReader::default(),
            // Grown on demand so an idle link holds a few KiB, not hundreds.
            buf: vec![0u8; 4 * 1024],
            plain: Vec::new(),
            nonce: 0,
        }
    }

    /// Waits for the next record and opens it; the plaintext length (see [`Self::plain`]).
    async fn next(&mut self) -> Result<usize, NetError> {
        loop {
            if let Some(rec) = self.records.next_record() {
                if self.plain.len() < rec.len() {
                    self.plain.resize(rec.len().clamp(4 * 1024, MAX_MESSAGE), 0);
                }
                let n = self
                    .transport
                    .read_message(self.nonce, rec, &mut self.plain)
                    .map_err(|_| NetError::Protocol("record failed authentication"))?;
                self.nonce = self.nonce.saturating_add(1);
                return Ok(n);
            }
            let n = self.rd.read(&mut self.buf).await?;
            if n == 0 {
                return Err(NetError::LinkDown);
            }
            self.records.push(self.buf.get(..n).unwrap_or_default());
            if n == self.buf.len() && n < READ_BUF_MAX {
                // A full read: more is probably waiting, use a bigger buffer next time.
                self.buf.resize(n.saturating_mul(2).min(READ_BUF_MAX), 0);
            }
        }
    }

    /// The first `n` bytes of the last opened record.
    fn plain(&self, n: usize) -> &[u8] {
        self.plain.get(..n).unwrap_or_default()
    }
}

/// Socket -> decoded frames. Ends on EOF, error or a record that fails authentication.
async fn reader_task(mut src: RecordSource, frames: tmpsc::Sender<Result<Frame, NetError>>) {
    loop {
        let item = match src.next().await {
            Ok(n) => {
                Frame::decode(src.plain(n)).map_err(|_| NetError::Protocol("undecodable frame"))
            }
            Err(e) => Err(e),
        };
        let stop = item.is_err();
        // The driver may already have gone away.
        if frames.send(item).await.is_err() || stop {
            return;
        }
    }
}

/// Seals plaintext frames into Noise records appended to one reusable wire buffer.
struct Sealer {
    transport: Arc<StatelessTransportState>,
    nonce: u64,
    wire: Vec<u8>,
}

impl Sealer {
    fn new(transport: Arc<StatelessTransportState>) -> Self {
        Self {
            transport,
            nonce: 0,
            wire: Vec::new(),
        }
    }

    fn seal(&mut self, plain: &[u8]) -> Result<(), NetError> {
        if plain.len() > MAX_PLAINTEXT {
            return Err(NetError::Protocol("frame too large"));
        }
        let start = self.wire.len();
        let body = start.saturating_add(2);
        self.wire
            .resize(body.saturating_add(plain.len()).saturating_add(16), 0);
        let dst = self
            .wire
            .get_mut(body..)
            .ok_or(NetError::Protocol("wire buffer"))?;
        let n = self
            .transport
            .write_message(self.nonce, plain, dst)
            .map_err(|_| NetError::Protocol("noise encryption failed"))?;
        self.nonce = self.nonce.saturating_add(1);
        self.wire.truncate(body.saturating_add(n));
        let len = u16::try_from(n).map_err(|_| NetError::Protocol("record too long"))?;
        if let Some(head) = self.wire.get_mut(start..body) {
            head.copy_from_slice(&len.to_be_bytes());
        }
        Ok(())
    }
}

const CTL_BATCH: usize = 64;
const DATA_BATCH: usize = 16;

/// The only writer of one connection. Control frames go first (so an `Open` precedes the
/// data of its stream); everything pending is sealed into one buffer and written at once.
/// Ends when the data queue closes or a write fails or times out.
async fn writer_task(
    mut wr: OwnedWriteHalf,
    mut sealer: Sealer,
    mut ctl_rx: tmpsc::UnboundedReceiver<Vec<u8>>,
    mut data_rx: tmpsc::Receiver<Vec<u8>>,
    write_timeout: Duration,
) {
    let mut ctl: Vec<Vec<u8>> = Vec::new();
    let mut data: Vec<Vec<u8>> = Vec::new();
    let mut ctl_open = true;
    loop {
        ctl.clear();
        data.clear();
        sealer.wire.clear();
        tokio::select! {
            biased;
            n = ctl_rx.recv_many(&mut ctl, CTL_BATCH), if ctl_open => {
                if n == 0 {
                    ctl_open = false;
                    continue;
                }
            }
            n = data_rx.recv_many(&mut data, DATA_BATCH) => {
                if n == 0 {
                    return;
                }
            }
        }
        while ctl.len() < CTL_BATCH {
            match ctl_rx.try_recv() {
                Ok(f) => ctl.push(f),
                Err(_) => break,
            }
        }
        while data.len() < DATA_BATCH {
            match data_rx.try_recv() {
                Ok(f) => data.push(f),
                Err(_) => break,
            }
        }
        for frame in ctl.iter().chain(data.iter()) {
            if sealer.seal(frame).is_err() {
                return;
            }
        }
        match timeout(write_timeout, wr.write_all(&sealer.wire)).await {
            Ok(Ok(())) => {}
            // Dropping the receivers tells every writer the link is dead.
            _ => return,
        }
    }
}

/// Per-stream state the driver keeps.
struct StreamIo {
    /// `None` once either side closed: further data is dropped.
    to_app: Option<Sender<StreamMsg>>,
    credit: Arc<CreditCell>,
}

/// Everything the driver owns for one connection.
struct Driver {
    table: StreamTable,
    streams: HashMap<u32, StreamIo>,
    /// Control frames, drained by the writer ahead of data.
    ctl: tmpsc::UnboundedSender<Vec<u8>>,
    /// Handed to every stream so its writes go straight to the writer task.
    data_tx: DataTx,
    cmd_tx: CmdTx,
    incoming: Sender<StreamHandle>,
    timing: Timing,
}

impl Driver {
    fn send(&self, frame: &Frame) -> Result<(), NetError> {
        self.ctl
            .send(frame.encode())
            .map_err(|_| NetError::LinkDown)
    }

    fn new_stream(&mut self, id: u32, window: u32) -> StreamHandle {
        let (tx, rx) = std::sync::mpsc::channel();
        let credit = Arc::new(CreditCell::new(window));
        self.streams.insert(
            id,
            StreamIo {
                to_app: Some(tx),
                credit: Arc::clone(&credit),
            },
        );
        // The table holds every stream just opened; the fallback only refuses data.
        let budget = self
            .table
            .budget(id)
            .unwrap_or_else(|| Arc::new(RecvBudget::new(0)));
        StreamHandle::new(StreamWiring {
            id,
            cmd: self.cmd_tx.clone(),
            out: self.data_tx.clone(),
            ctl: self.ctl.clone(),
            rx,
            credit,
            budget,
            window,
            timing: self.timing,
            handle: tokio::runtime::Handle::current(),
        })
    }

    /// Drops the stream's state once the table has forgotten it.
    fn forget_if_done(&mut self, id: u32) {
        if self.table.budget(id).is_none() {
            self.streams.remove(&id);
        }
    }

    /// `Ok(true)` asks to shut the link down.
    fn command(&mut self, cmd: Cmd) -> Result<bool, NetError> {
        match cmd {
            Cmd::Open { window, reply } => {
                let Some(id) = self.table.open_local(window) else {
                    // The caller may have timed out already.
                    let _ = reply.send(Err(NetError::Protocol("too many streams")));
                    return Ok(false);
                };
                // Queued before the handle exists, so it precedes the stream's data.
                self.send(&Frame::Open { id, window })?;
                let _ = reply.send(Ok(self.new_stream(id, window)));
            }
            Cmd::CloseStream { id, frame_sent } => {
                if let Some(io) = self.streams.get_mut(&id) {
                    io.to_app = None;
                    io.credit.kill(NetError::Closed);
                    if !frame_sent {
                        self.send(&Frame::Close { id })?;
                    }
                }
                self.table.close_local(id);
                self.forget_if_done(id);
            }
            Cmd::Shutdown => return Ok(true),
        }
        Ok(false)
    }

    fn inbound(&mut self, frame: Frame) -> Result<(), NetError> {
        match self.table.on_frame(frame) {
            Action::Opened { id, window } => {
                let handle = self.new_stream(id, window);
                // Nobody accepting any more: dropping the handle closes the stream.
                let _ = self.incoming.send(handle);
            }
            Action::Deliver { id, bytes } => {
                if let Some(tx) = self.streams.get(&id).and_then(|io| io.to_app.as_ref()) {
                    // The app may have dropped its handle; its Drop closes the stream.
                    let _ = tx.send(StreamMsg::Data(bytes));
                }
            }
            Action::Credited { id, n } => {
                if let Some(io) = self.streams.get(&id) {
                    io.credit.grant(n);
                }
            }
            Action::Closed(id) => {
                if let Some(io) = self.streams.get_mut(&id) {
                    if let Some(tx) = io.to_app.take() {
                        let _ = tx.send(StreamMsg::Closed);
                    }
                    io.credit.kill(NetError::Closed);
                }
                self.forget_if_done(id);
            }
            Action::Pong(n) => self.send(&Frame::Pong(n))?,
            Action::None => {}
            Action::Violation(why) => return Err(NetError::Protocol(why)),
        }
        Ok(())
    }

    /// Wakes every writer blocked on credit; readers see their channel disconnect.
    fn fail_all(&mut self) {
        for (_, io) in self.streams.drain() {
            io.credit.kill(NetError::LinkDown);
        }
    }
}

pub(super) struct DriveArgs {
    pub(super) conn: Conn,
    pub(super) dialer: bool,
    pub(super) timing: Timing,
    pub(super) shared: Arc<LinkShared>,
    pub(super) cmd_tx: CmdTx,
    pub(super) cmd_rx: tmpsc::UnboundedReceiver<Cmd>,
    pub(super) incoming: Sender<StreamHandle>,
}

/// Runs one connection until it fails or is shut down.
pub(super) async fn drive(mut args: DriveArgs) {
    let timing = args.timing;
    let (rd, wr) = args.conn.tcp.into_split();
    let (frames_tx, mut frames_rx) = tmpsc::channel(64);
    let (ctl_tx, ctl_rx) = tmpsc::unbounded_channel();
    let (data_tx, data_rx) = tmpsc::channel(timing.queue.max(1));
    let reader = tokio::spawn(reader_task(
        RecordSource::new(rd, Arc::clone(&args.conn.transport)),
        frames_tx,
    ));
    let writer = tokio::spawn(writer_task(
        wr,
        Sealer::new(args.conn.transport),
        ctl_rx,
        data_rx,
        timing.write,
    ));
    let mut d = Driver {
        table: StreamTable::new(args.dialer),
        streams: HashMap::new(),
        ctl: ctl_tx,
        data_tx,
        cmd_tx: args.cmd_tx,
        incoming: args.incoming,
        timing,
    };
    let why = run(
        &mut d,
        &args.shared,
        &mut frames_rx,
        &mut args.cmd_rx,
        args.dialer,
    )
    .await;
    tracing::debug!("跨主機連線結束：{why}");
    args.shared.up.store(false, Ordering::Release);
    d.fail_all();
    reader.abort();
    writer.abort();
}

/// The driver loop; returns why the link ended.
async fn run(
    d: &mut Driver,
    shared: &LinkShared,
    frames_rx: &mut tmpsc::Receiver<Result<Frame, NetError>>,
    cmd_rx: &mut tmpsc::UnboundedReceiver<Cmd>,
    dialer: bool,
) -> NetError {
    let timing = d.timing;
    let tick = timing
        .heartbeat_interval
        .min(timing.heartbeat_timeout)
        .min(timing.handshake)
        / 2;
    let mut ticker = interval(tick.max(Duration::from_millis(1)));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let started = Instant::now();
    let mut last_rx = started;
    let mut last_ping = started;
    let mut pings: u64 = 0;
    // The first record is what proves the PSK to the responder: send one at once.
    if dialer {
        if let Err(e) = d.send(&Frame::Ping(pings)) {
            return e;
        }
    }
    loop {
        tokio::select! {
            frame = frames_rx.recv() => match frame {
                Some(Ok(frame)) => {
                    shared.confirmed.store(true, Ordering::Release);
                    last_rx = Instant::now();
                    if let Err(e) = d.inbound(frame) {
                        return e;
                    }
                }
                Some(Err(e)) => return e,
                None => return NetError::LinkDown,
            },
            cmd = cmd_rx.recv() => match cmd {
                Some(cmd) => match d.command(cmd) {
                    Ok(false) => {}
                    Ok(true) => return NetError::Closed,
                    Err(e) => return e,
                },
                None => return NetError::Closed,
            },
            _ = ticker.tick() => {
                if !shared.confirmed.load(Ordering::Acquire) && started.elapsed() >= timing.handshake {
                    return NetError::Timeout;
                }
                let silent_for = timing.heartbeat_interval.saturating_add(timing.heartbeat_timeout);
                if last_rx.elapsed() >= silent_for {
                    return NetError::Timeout;
                }
                // Sent even while frames arrive: during a one-way bulk transfer only the
                // receiver's pings reach the sender in time, ours queue behind its data.
                if last_ping.elapsed() >= timing.heartbeat_interval {
                    pings = pings.saturating_add(1);
                    if let Err(e) = d.send(&Frame::Ping(pings)) {
                        return e;
                    }
                    last_ping = Instant::now();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
