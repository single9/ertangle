//! Async side: Noise `IKpsk2` handshake, per-connection reader/writer tasks, the link driver
//! and the reconnecting dial manager.
//!
//! One connection = three tasks: a reader (socket -> decrypted frames), a driver (owns all
//! protocol state: stream table, pending writes, heartbeat) and a writer (the only task that
//! touches the socket's write half and the send nonce).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use snow::StatelessTransportState;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc as tmpsc;
use tokio::time::{interval, sleep, timeout, MissedTickBehavior};

use super::wire::{
    encode_record, next_backoff, Action, Frame, RecordReader, RecvWindow, StreamTable,
};
use super::{
    Cmd, CmdTx, LinkAuth, LinkHandle, LinkShared, NetError, StreamHandle, StreamMsg, Timing,
};
use crate::noise::{
    builder, framed, read_message, write_message, Pattern, MAX_MESSAGE, MAX_PLAINTEXT,
};

/// A handshaken connection.
struct Conn {
    tcp: TcpStream,
    transport: Arc<StatelessTransportState>,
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
async fn handshake_initiator(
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
async fn handshake_responder(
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

/// Socket -> decrypted frames. Ends on EOF, error or a record that fails authentication.
async fn reader_task(
    mut rd: OwnedReadHalf,
    transport: Arc<StatelessTransportState>,
    frames: tmpsc::Sender<Result<Vec<u8>, NetError>>,
) {
    let mut records = RecordReader::default();
    let mut buf = vec![0u8; 16 * 1024];
    let mut nonce: u64 = 0;
    loop {
        let n = match rd.read(&mut buf).await {
            Ok(0) => {
                // The driver may already have gone away.
                let _ = frames.send(Err(NetError::LinkDown)).await;
                return;
            }
            Ok(n) => n,
            Err(e) => {
                let _ = frames.send(Err(e.into())).await;
                return;
            }
        };
        records.push(buf.get(..n).unwrap_or_default());
        while let Some(rec) = records.next_record() {
            let mut plain = vec![0u8; rec.len()];
            let opened = transport.read_message(nonce, &rec, &mut plain);
            let item = match opened {
                Ok(len) => {
                    plain.truncate(len);
                    nonce = nonce.saturating_add(1);
                    Ok(plain)
                }
                Err(_) => Err(NetError::Protocol("record failed authentication")),
            };
            let stop = item.is_err();
            if frames.send(item).await.is_err() || stop {
                return;
            }
        }
    }
}

/// The only writer of one connection: frames -> encrypted records -> socket.
async fn writer_task(
    mut wr: OwnedWriteHalf,
    transport: Arc<StatelessTransportState>,
    mut out: tmpsc::UnboundedReceiver<Vec<u8>>,
    write_timeout: Duration,
) {
    let mut nonce: u64 = 0;
    while let Some(plain) = out.recv().await {
        let mut sealed = vec![0u8; plain.len().saturating_add(16).min(MAX_MESSAGE)];
        let Ok(n) = transport.write_message(nonce, &plain, &mut sealed) else {
            return;
        };
        nonce = nonce.saturating_add(1);
        sealed.truncate(n);
        let Some(record) = encode_record(&sealed) else {
            return;
        };
        match timeout(write_timeout, wr.write_all(&record)).await {
            Ok(Ok(())) => {}
            // Dropping `out` tells the driver the link is dead.
            _ => return,
        }
    }
    // Orderly end: best-effort FIN.
    let _ = wr.shutdown().await;
}

/// Per-stream state the driver keeps.
struct StreamIo {
    to_app: Sender<StreamMsg>,
    window: RecvWindow,
    pending: VecDeque<PendingWrite>,
    local_closed: bool,
    peer_closed: bool,
}

struct PendingWrite {
    data: Vec<u8>,
    sent: usize,
    cancelled: Arc<AtomicBool>,
    reply: std::sync::mpsc::SyncSender<Result<(), NetError>>,
}

/// Everything the driver owns for one connection.
struct Driver {
    table: StreamTable,
    streams: HashMap<u32, StreamIo>,
    out: tmpsc::UnboundedSender<Vec<u8>>,
    cmd_tx: CmdTx,
    incoming: Sender<StreamHandle>,
    timing: Timing,
}

impl Driver {
    fn send(&self, frame: &Frame) -> Result<(), NetError> {
        if frame.encode().len() > MAX_PLAINTEXT {
            return Err(NetError::Protocol("frame too large"));
        }
        self.out
            .send(frame.encode())
            .map_err(|_| NetError::LinkDown)
    }

    fn new_stream(&mut self, id: u32) -> StreamHandle {
        let (tx, rx) = std::sync::mpsc::channel();
        self.streams.insert(
            id,
            StreamIo {
                to_app: tx,
                window: RecvWindow::default(),
                pending: VecDeque::new(),
                local_closed: false,
                peer_closed: false,
            },
        );
        StreamHandle::new(id, self.cmd_tx.clone(), rx, self.timing)
    }

    /// Sends as much queued data of `id` as its credit allows.
    fn pump(&mut self, id: u32) -> Result<(), NetError> {
        loop {
            let Some(io) = self.streams.get_mut(&id) else {
                return Ok(());
            };
            let Some(front) = io.pending.front_mut() else {
                return Ok(());
            };
            if front.cancelled.load(Ordering::Acquire) {
                io.pending.pop_front();
                continue;
            }
            let remaining = front.data.len().saturating_sub(front.sent);
            let granted = self.table.take_credit(id, remaining).unwrap_or(0);
            if granted == 0 {
                return Ok(()); // out of credit: a Credit frame resumes this
            }
            let end = front.sent.saturating_add(granted);
            let chunk = front.data.get(front.sent..end).unwrap_or_default().to_vec();
            front.sent = end;
            let done = front.sent >= front.data.len();
            if done {
                // The caller may have timed out already.
                let _ = front.reply.send(Ok(()));
                io.pending.pop_front();
            }
            self.send(&Frame::Data { id, bytes: chunk })?;
        }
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
            Cmd::Write {
                id,
                data,
                cancelled,
                reply,
            } => match self.streams.get_mut(&id) {
                Some(io) if !io.local_closed => {
                    io.pending.push_back(PendingWrite {
                        data,
                        sent: 0,
                        cancelled,
                        reply,
                    });
                    self.pump(id)?;
                }
                _ => {
                    let _ = reply.send(Err(NetError::Closed));
                }
            },
            Cmd::Consumed { id, n } => {
                let credit = self.streams.get_mut(&id).and_then(|s| s.window.consumed(n));
                if let Some(c) = credit {
                    self.table.restore_credit(id, c);
                    self.send(&Frame::Credit { id, n: c })?;
                }
            }
            Cmd::CloseStream(id) => {
                if let Some(io) = self.streams.get_mut(&id) {
                    if !io.local_closed {
                        io.local_closed = true;
                        for p in io.pending.drain(..) {
                            let _ = p.reply.send(Err(NetError::Closed));
                        }
                        self.send(&Frame::Close { id })?;
                    }
                }
                self.finish_if_both_closed(id);
            }
            Cmd::Shutdown => return Ok(true),
        }
        Ok(false)
    }

    fn inbound(&mut self, raw: &[u8]) -> Result<(), NetError> {
        let frame = Frame::decode(raw).map_err(|_| NetError::Protocol("undecodable frame"))?;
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
            Action::Credited(id) => self.pump(id)?,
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

    /// Fails everything still waiting; stream readers see their channel disconnect.
    fn fail_all(&mut self) {
        for (_, io) in self.streams.drain() {
            for p in io.pending {
                let _ = p.reply.send(Err(NetError::LinkDown));
            }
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
    let (out_tx, out_rx) = tmpsc::unbounded_channel();
    let reader = tokio::spawn(reader_task(rd, Arc::clone(&conn.transport), frames_tx));
    let writer = tokio::spawn(writer_task(wr, conn.transport, out_rx, timing.write));
    let mut d = Driver {
        table: StreamTable::new(dialer),
        streams: HashMap::new(),
        out: out_tx,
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
                Some(Ok(raw)) => {
                    last_rx = Instant::now();
                    ping_sent = None;
                    if let Err(e) = d.inbound(&raw) {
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
                Some(Cmd::Write { reply, .. }) => {
                    let _ = reply.send(Err(NetError::Offline));
                }
                Some(Cmd::Consumed { .. } | Cmd::CloseStream(_)) => {}
            },
        }
    }
}

async fn dial_once(addr: &str, auth: &LinkAuth, t: &Timing) -> Result<Conn, NetError> {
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
