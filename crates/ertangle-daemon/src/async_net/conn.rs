//! Async side: Noise `IKpsk2` handshake, per-connection reader/writer tasks, the link driver
//! and the reconnecting dial manager.
//!
//! v2: stream data never passes through the driver on the way out. Callers queue encoded
//! frames straight to the writer task, which seals and writes them in batches.
//!
//! One connection = three tasks: a reader (socket -> decrypted frames), a driver (owns all
//! protocol state: stream table, pending writes, heartbeat) and a writer (the only task that
//! touches the socket's write half and the send nonce).

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use snow::StatelessTransportState;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc as tmpsc;
use tokio::time::{interval, sleep, timeout, MissedTickBehavior};

use super::wire::{next_backoff, Action, Frame, RecordReader, RecvBudget, StreamTable};
use super::{
    Cmd, CmdTx, CreditCell, DataTx, LinkAuth, LinkHandle, LinkShared, NetError, StreamHandle,
    StreamMsg, Timing,
};
use crate::noise::{
    builder, framed, read_message, write_message, Pattern, MAX_MESSAGE, MAX_PLAINTEXT,
};

/// A handshaken connection.
pub(crate) struct Conn {
    pub(crate) tcp: TcpStream,
    pub(crate) transport: Arc<StatelessTransportState>,
}

fn crypto(_: snow::Error) -> NetError {
    NetError::Handshake("crypto")
}

fn hs_err(e: crate::noise::HandshakeError) -> NetError {
    match e {
        crate::noise::HandshakeError::Failed(r) => NetError::Handshake(r),
        crate::noise::HandshakeError::Legacy => NetError::Handshake("legacy"),
        crate::noise::HandshakeError::Io(e) => NetError::Io(e.to_string()),
    }
}

async fn read_frame(tcp: &mut TcpStream) -> Result<Vec<u8>, NetError> {
    let mut len = [0u8; 2];
    tcp.read_exact(&mut len).await?;
    let mut body = vec![0u8; usize::from(u16::from_be_bytes(len))];
    tcp.read_exact(&mut body).await?;
    Ok(body)
}

/// Initiator side of `IKpsk2`, byte-compatible with `noise::connect_ik`.
pub(crate) async fn handshake_initiator(
    mut tcp: TcpStream,
    auth: &LinkAuth,
    t: &Timing,
) -> Result<Conn, NetError> {
    let run = async {
        let preamble = Pattern::IkPsk2.preamble();
        let mut hs = builder(Pattern::IkPsk2, &preamble)
            .map_err(hs_err)?
            .local_private_key(&auth.local.private)
            .map_err(crypto)?
            .remote_public_key(&auth.remote_public)
            .map_err(crypto)?
            .psk(2, &auth.psk.0)
            .map_err(crypto)?
            .build_initiator()
            .map_err(crypto)?;
        let first = framed(&write_message(&mut hs).map_err(hs_err)?).map_err(hs_err)?;
        let mut wire = preamble;
        wire.extend_from_slice(&first);
        tcp.write_all(&wire).await?;
        let reply = read_frame(&mut tcp).await?;
        read_message(&mut hs, &reply).map_err(hs_err)?;
        Ok::<_, NetError>(hs)
    };
    let hs = timeout(t.handshake, run)
        .await
        .map_err(|_| NetError::Timeout)??;
    let transport = hs.into_stateless_transport_mode().map_err(crypto)?;
    Ok(Conn {
        tcp,
        transport: Arc::new(transport),
    })
}

/// Responder side of `IKpsk2` for one expected paired host.
pub(crate) async fn handshake_responder(
    mut tcp: TcpStream,
    auth: &LinkAuth,
    t: &Timing,
) -> Result<Conn, NetError> {
    let run = async {
        let want = Pattern::IkPsk2.preamble();
        let mut preamble = vec![0u8; want.len()];
        tcp.read_exact(&mut preamble).await?;
        if preamble != want {
            return Err(NetError::Handshake("bad_preamble"));
        }
        let first = read_frame(&mut tcp).await?;
        let mut hs = builder(Pattern::IkPsk2, &preamble)
            .map_err(hs_err)?
            .local_private_key(&auth.local.private)
            .map_err(crypto)?
            .build_responder()
            .map_err(crypto)?;
        read_message(&mut hs, &first).map_err(hs_err)?;
        if hs.get_remote_static() != Some(auth.remote_public.as_slice()) {
            return Err(NetError::Handshake("unknown_key"));
        }
        hs.set_psk(2, &auth.psk.0).map_err(crypto)?;
        let reply = framed(&write_message(&mut hs).map_err(hs_err)?).map_err(hs_err)?;
        tcp.write_all(&reply).await?;
        Ok::<_, NetError>(hs)
    };
    let hs = timeout(t.handshake, run)
        .await
        .map_err(|_| NetError::Timeout)??;
    let transport = hs.into_stateless_transport_mode().map_err(crypto)?;
    Ok(Conn {
        tcp,
        transport: Arc::new(transport),
    })
}

const READ_BUF_MAX: usize = 64 * 1024;

/// Reads length-prefixed Noise records off the socket and opens them into a reused buffer.
pub(crate) struct RecordSource {
    rd: OwnedReadHalf,
    transport: Arc<StatelessTransportState>,
    records: RecordReader,
    buf: Vec<u8>,
    plain: Vec<u8>,
    nonce: u64,
}

impl RecordSource {
    pub(crate) fn new(rd: OwnedReadHalf, transport: Arc<StatelessTransportState>) -> Self {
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
    pub(crate) async fn next(&mut self) -> Result<usize, NetError> {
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
    pub(crate) fn plain(&self, n: usize) -> &[u8] {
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
pub(crate) struct Sealer {
    transport: Arc<StatelessTransportState>,
    nonce: u64,
    pub(crate) wire: Vec<u8>,
}

impl Sealer {
    pub(crate) fn new(transport: Arc<StatelessTransportState>) -> Self {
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
pub(crate) async fn writer_task(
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
    to_app: Sender<StreamMsg>,
    credit: Arc<CreditCell>,
    local_closed: bool,
    peer_closed: bool,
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

    fn new_stream(&mut self, id: u32) -> StreamHandle {
        let (tx, rx) = std::sync::mpsc::channel();
        let credit = Arc::new(CreditCell::new(self.timing.window));
        self.streams.insert(
            id,
            StreamIo {
                to_app: tx,
                credit: Arc::clone(&credit),
                local_closed: false,
                peer_closed: false,
            },
        );
        let budget = self
            .table
            .budget(id)
            .unwrap_or_else(|| Arc::new(RecvBudget::new(0)));
        StreamHandle::new(
            id,
            self.cmd_tx.clone(),
            (self.data_tx.clone(), self.ctl.clone()),
            rx,
            credit,
            budget,
            self.timing,
        )
    }

    fn finish_if_both_closed(&mut self, id: u32) {
        let both = self
            .streams
            .get(&id)
            .is_some_and(|s| s.local_closed && s.peer_closed);
        if both {
            self.streams.remove(&id);
            self.table.remove(id);
        }
    }

    /// `Ok(true)` asks to shut the link down.
    fn command(&mut self, cmd: Cmd) -> Result<bool, NetError> {
        match cmd {
            Cmd::Open(reply) => {
                let Some(id) = self.table.open_local() else {
                    // The caller may have timed out already.
                    let _ = reply.send(Err(NetError::Protocol("stream ids exhausted")));
                    return Ok(false);
                };
                let handle = self.new_stream(id);
                self.send(&Frame::Open { id })?;
                let _ = reply.send(Ok(handle));
            }
            Cmd::CloseStream { id, frame_sent } => {
                if let Some(io) = self.streams.get_mut(&id) {
                    io.local_closed = true;
                    io.credit.kill(NetError::Closed);
                    if !frame_sent {
                        self.send(&Frame::Close { id })?;
                    }
                }
                self.finish_if_both_closed(id);
            }
            Cmd::Shutdown => return Ok(true),
        }
        Ok(false)
    }

    fn inbound(&mut self, frame: Frame) -> Result<(), NetError> {
        match self.table.on_frame(frame) {
            Action::Opened(id) => {
                let handle = self.new_stream(id);
                // The core may have stopped accepting; the stream then just closes.
                let _ = self.incoming.send(handle);
            }
            Action::Deliver { id, bytes } => {
                if let Some(io) = self.streams.get(&id) {
                    // The app may have dropped its handle; its Drop closes the stream.
                    let _ = io.to_app.send(StreamMsg::Data(bytes));
                }
            }
            Action::Credited { id, n } => {
                if let Some(io) = self.streams.get(&id) {
                    io.credit.grant(n);
                }
            }
            Action::Closed(id) => {
                if let Some(io) = self.streams.get_mut(&id) {
                    io.peer_closed = true;
                    let _ = io.to_app.send(StreamMsg::Closed);
                }
                self.finish_if_both_closed(id);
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

/// Why a driven connection ended.
enum Ended {
    /// `Shutdown` was requested: do not reconnect.
    Closed,
    /// The link failed.
    Down(NetError),
}

/// Runs one handshaken connection until it fails or is shut down.
async fn drive(
    conn: Conn,
    dialer: bool,
    timing: Timing,
    cmd_tx: CmdTx,
    cmd_rx: &mut tmpsc::UnboundedReceiver<Cmd>,
    incoming: Sender<StreamHandle>,
) -> Ended {
    let (rd, wr) = conn.tcp.into_split();
    let (frames_tx, mut frames_rx) = tmpsc::channel(64);
    let (ctl_tx, ctl_rx) = tmpsc::unbounded_channel();
    let (data_tx, data_rx) = tmpsc::channel(timing.queue.max(1));
    let reader = tokio::spawn(reader_task(
        RecordSource::new(rd, Arc::clone(&conn.transport)),
        frames_tx,
    ));
    let writer = tokio::spawn(writer_task(
        wr,
        Sealer::new(conn.transport),
        ctl_rx,
        data_rx,
        timing.write,
    ));
    let mut d = Driver {
        table: StreamTable::new(dialer, timing.window),
        streams: HashMap::new(),
        ctl: ctl_tx,
        data_tx,
        cmd_tx,
        incoming,
        timing,
    };
    let tick = timing.heartbeat_interval.min(timing.heartbeat_timeout) / 2;
    let mut ticker = interval(tick.max(Duration::from_millis(1)));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last_rx = Instant::now();
    let mut ping_sent: Option<Instant> = None;
    let mut pings: u64 = 0;
    let ended = loop {
        tokio::select! {
            frame = frames_rx.recv() => match frame {
                Some(Ok(frame)) => {
                    last_rx = Instant::now();
                    ping_sent = None;
                    if let Err(e) = d.inbound(frame) {
                        break Ended::Down(e);
                    }
                }
                Some(Err(e)) => break Ended::Down(e),
                None => break Ended::Down(NetError::LinkDown),
            },
            cmd = cmd_rx.recv() => match cmd {
                Some(cmd) => match d.command(cmd) {
                    Ok(false) => {}
                    Ok(true) => break Ended::Closed,
                    Err(e) => break Ended::Down(e),
                },
                None => break Ended::Closed,
            },
            _ = ticker.tick() => {
                if let Some(sent) = ping_sent {
                    if sent.elapsed() >= timing.heartbeat_timeout {
                        break Ended::Down(NetError::Timeout);
                    }
                } else if last_rx.elapsed() >= timing.heartbeat_interval {
                    pings = pings.saturating_add(1);
                    if let Err(e) = d.send(&Frame::Ping(pings)) {
                        break Ended::Down(e);
                    }
                    ping_sent = Some(Instant::now());
                }
            }
        }
    };
    d.fail_all();
    reader.abort();
    writer.abort();
    ended
}

/// Answers every command with `Offline` for `delay`; returns `true` if shut down meanwhile.
async fn reject_for(delay: Duration, cmd_rx: &mut tmpsc::UnboundedReceiver<Cmd>) -> bool {
    let wake = sleep(delay);
    tokio::pin!(wake);
    loop {
        tokio::select! {
            _ = &mut wake => return false,
            cmd = cmd_rx.recv() => match cmd {
                None | Some(Cmd::Shutdown) => return true,
                Some(Cmd::Open(reply)) => {
                    let _ = reply.send(Err(NetError::Offline));
                }
                Some(Cmd::CloseStream { .. }) => {}
            },
        }
    }
}

pub(crate) async fn dial_once(addr: &str, auth: &LinkAuth, t: &Timing) -> Result<Conn, NetError> {
    let tcp = timeout(t.connect, TcpStream::connect(addr))
        .await
        .map_err(|_| NetError::Timeout)??;
    tcp.set_nodelay(true)?;
    handshake_initiator(tcp, auth, t).await
}

/// Keeps one link to `addr` up: connect, serve, back off, repeat, until shut down.
pub(crate) async fn manage_dial(
    addr: String,
    auth: LinkAuth,
    timing: Timing,
    shared: Arc<LinkShared>,
    cmd_tx: CmdTx,
    mut cmd_rx: tmpsc::UnboundedReceiver<Cmd>,
    incoming: Sender<StreamHandle>,
) {
    let mut delay = timing.backoff_base;
    loop {
        match dial_once(&addr, &auth, &timing).await {
            Ok(conn) => {
                shared.up.store(true, Ordering::Release);
                shared.connects.fetch_add(1, Ordering::AcqRel);
                let ended = drive(
                    conn,
                    true,
                    timing,
                    cmd_tx.clone(),
                    &mut cmd_rx,
                    incoming.clone(),
                )
                .await;
                shared.up.store(false, Ordering::Release);
                match ended {
                    Ended::Closed => return,
                    Ended::Down(why) => tracing::debug!("async link to {addr} down: {why}"),
                }
                delay = timing.backoff_base;
            }
            Err(_) => delay = next_backoff(delay, timing.backoff_max),
        }
        if reject_for(delay, &mut cmd_rx).await {
            return;
        }
    }
}

/// Accepts connections and hands each authenticated one to the core as a [`LinkHandle`].
pub(crate) async fn accept_loop(
    listener: TcpListener,
    auth: LinkAuth,
    timing: Timing,
    links: Sender<LinkHandle>,
) {
    loop {
        let Ok((tcp, _)) = listener.accept().await else {
            return;
        };
        let (auth, links) = (auth.clone(), links.clone());
        tokio::spawn(async move {
            if tcp.set_nodelay(true).is_err() {
                return;
            }
            let Ok(conn) = handshake_responder(tcp, &auth, &timing).await else {
                return;
            };
            let (cmd, mut cmd_rx) = tmpsc::unbounded_channel();
            let (inc_tx, incoming) = std::sync::mpsc::channel();
            let shared = Arc::new(LinkShared::default());
            shared.up.store(true, Ordering::Release);
            shared.connects.fetch_add(1, Ordering::AcqRel);
            let handle = LinkHandle {
                cmd: cmd.clone(),
                shared: Arc::clone(&shared),
                incoming,
                timing,
            };
            if links.send(handle).is_err() {
                return;
            }
            drive(conn, false, timing, cmd, &mut cmd_rx, inc_tx).await;
            shared.up.store(false, Ordering::Release);
        });
    }
}
