//! Pure framing and multiplexing logic: no sockets, no runtime, no locks.
//!
//! Everything here is synchronous and deterministic so the same code can back the async link
//! and a future blocking one, and so it can be unit tested without a network.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

/// Per-stream receive window of control and view streams (request / reply lines).
pub const WINDOW_CONTROL: u32 = 64 << 10;
/// Per-stream receive window of bulk transfers, and the largest window a peer may ask for.
pub const WINDOW_BULK: u32 = 4 << 20;
/// Concurrent streams one link may hold; each inbound one costs a thread.
pub const MAX_STREAMS: usize = 256;
/// Largest payload of one `Data` frame: with its 5-byte header it fits one Noise record.
pub const MAX_CHUNK: usize = 60 * 1024;

/// One multiplexed-link frame (the plaintext of one Noise record).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// The sender opens stream `id`; `window` is the receive window of both directions.
    Open { id: u32, window: u32 },
    /// Payload for stream `id`; consumes the sender's credit.
    Data { id: u32, bytes: Vec<u8> },
    /// The receiver of `id` consumed data and grants `n` more bytes of credit.
    Credit { id: u32, n: u32 },
    /// The sender closed stream `id` in both directions; the receiver answers with its own.
    Close { id: u32 },
    /// Heartbeat request.
    Ping(u64),
    /// Heartbeat answer.
    Pong(u64),
}

/// Why bytes are not a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// Truncated or has trailing bytes.
    Malformed,
    /// Unknown frame type byte.
    UnknownType,
}

const T_OPEN: u8 = 1;
const T_DATA: u8 = 2;
const T_CREDIT: u8 = 3;
const T_CLOSE: u8 = 4;
const T_PING: u8 = 5;
const T_PONG: u8 = 6;

impl Frame {
    /// The encoded `Data` frame for `payload`, built in one allocation.
    pub fn data_frame(id: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(payload.len().saturating_add(5));
        out.push(T_DATA);
        out.extend_from_slice(&id.to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    /// Wire form: a type byte, then big-endian fields; `Data` carries its bytes to the end.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Frame::Open { id, window } => {
                out.push(T_OPEN);
                out.extend_from_slice(&id.to_be_bytes());
                out.extend_from_slice(&window.to_be_bytes());
            }
            Frame::Data { id, bytes } => {
                out.push(T_DATA);
                out.extend_from_slice(&id.to_be_bytes());
                out.extend_from_slice(bytes);
            }
            Frame::Credit { id, n } => {
                out.push(T_CREDIT);
                out.extend_from_slice(&id.to_be_bytes());
                out.extend_from_slice(&n.to_be_bytes());
            }
            Frame::Close { id } => {
                out.push(T_CLOSE);
                out.extend_from_slice(&id.to_be_bytes());
            }
            Frame::Ping(n) => {
                out.push(T_PING);
                out.extend_from_slice(&n.to_be_bytes());
            }
            Frame::Pong(n) => {
                out.push(T_PONG);
                out.extend_from_slice(&n.to_be_bytes());
            }
        }
        out
    }

    /// Parses one frame; the whole slice must be consumed.
    pub fn decode(raw: &[u8]) -> Result<Frame, WireError> {
        let (&kind, rest) = raw.split_first().ok_or(WireError::Malformed)?;
        let id_of = |b: &[u8]| -> Result<u32, WireError> {
            b.first_chunk::<4>()
                .map(|c| u32::from_be_bytes(*c))
                .ok_or(WireError::Malformed)
        };
        match kind {
            T_CLOSE => {
                if rest.len() != 4 {
                    return Err(WireError::Malformed);
                }
                Ok(Frame::Close { id: id_of(rest)? })
            }
            T_DATA => Ok(Frame::Data {
                id: id_of(rest)?,
                bytes: rest.get(4..).unwrap_or_default().to_vec(),
            }),
            T_OPEN | T_CREDIT => {
                if rest.len() != 8 {
                    return Err(WireError::Malformed);
                }
                let n = rest
                    .get(4..)
                    .and_then(|b| b.first_chunk::<4>())
                    .map(|c| u32::from_be_bytes(*c))
                    .ok_or(WireError::Malformed)?;
                let id = id_of(rest)?;
                Ok(if kind == T_OPEN {
                    Frame::Open { id, window: n }
                } else {
                    Frame::Credit { id, n }
                })
            }
            T_PING | T_PONG => {
                let n = rest
                    .first_chunk::<8>()
                    .filter(|_| rest.len() == 8)
                    .map(|c| u64::from_be_bytes(*c))
                    .ok_or(WireError::Malformed)?;
                Ok(if kind == T_PING {
                    Frame::Ping(n)
                } else {
                    Frame::Pong(n)
                })
            }
            _ => Err(WireError::UnknownType),
        }
    }
}

/// Prefixes `body` with its `u16` big-endian length (the Noise record framing of `noise.rs`).
pub fn encode_record(body: &[u8]) -> Option<Vec<u8>> {
    let len = u16::try_from(body.len()).ok()?;
    let mut out = len.to_be_bytes().to_vec();
    out.extend_from_slice(body);
    Some(out)
}

/// Reassembles length-prefixed records from arbitrary chunks of bytes without moving the
/// bytes of a record more than once.
#[derive(Default)]
pub struct RecordReader {
    buf: Vec<u8>,
    start: usize,
}

impl RecordReader {
    /// Appends received bytes (compacting what was already consumed).
    pub fn push(&mut self, chunk: &[u8]) {
        if self.start > 0 {
            self.buf.drain(..self.start);
            self.start = 0;
        }
        self.buf.extend_from_slice(chunk);
    }

    /// The next complete record, if any, borrowed from the internal buffer.
    pub fn next_record(&mut self) -> Option<&[u8]> {
        let pending = self.buf.get(self.start..)?;
        let len = usize::from(u16::from_be_bytes(*pending.first_chunk::<2>()?));
        let end = len.checked_add(2)?;
        if pending.len() < end {
            return None;
        }
        let from = self.start.checked_add(2)?;
        let to = self.start.checked_add(end)?;
        self.start = to;
        self.buf.get(from..to)
    }
}

/// Credit the local sender may still spend on one stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendWindow(u32);

impl SendWindow {
    /// A window of `bytes`.
    pub fn new(bytes: u32) -> Self {
        SendWindow(bytes)
    }

    /// Spends up to `want` bytes (never more than [`MAX_CHUNK`]); the amount actually granted.
    pub fn take(&mut self, want: usize) -> usize {
        let n = want
            .min(MAX_CHUNK)
            .min(usize::try_from(self.0).unwrap_or(usize::MAX));
        // `n <= self.0`, so the conversion cannot fail.
        self.0 = self.0.saturating_sub(u32::try_from(n).unwrap_or(u32::MAX));
        n
    }

    /// The peer granted `n` more bytes.
    pub fn grant(&mut self, n: u32) {
        self.0 = self.0.saturating_add(n);
    }

    /// Bytes that may be sent right now.
    pub fn available(&self) -> u32 {
        self.0
    }
}

/// Tracks bytes the local application consumed, to decide when to return credit.
#[derive(Debug, Clone, Copy)]
pub struct RecvWindow {
    consumed: u32,
    batch: u32,
}

impl RecvWindow {
    /// Credit is returned once a quarter of `window` has been consumed (batching keeps credit
    /// frames rare while the sender never starves).
    pub fn new(window: u32) -> Self {
        Self {
            consumed: 0,
            batch: (window / 4).max(1),
        }
    }

    /// The application consumed `n` bytes; `Some(credit)` once a batch is worth returning.
    pub fn consumed(&mut self, n: usize) -> Option<u32> {
        self.consumed = self
            .consumed
            .saturating_add(u32::try_from(n).unwrap_or(u32::MAX));
        if self.consumed >= self.batch {
            return Some(std::mem::take(&mut self.consumed));
        }
        None
    }
}

/// What the stream table asks its owner to do after an inbound frame.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    /// A peer-opened stream appeared.
    Opened { id: u32, window: u32 },
    /// Deliver `bytes` to the application of stream `id`.
    Deliver { id: u32, bytes: Vec<u8> },
    /// The peer granted `n` bytes of credit on `id`; blocked senders may proceed.
    Credited { id: u32, n: u32 },
    /// The peer closed `id`.
    Closed(u32),
    /// Answer a heartbeat.
    Pong(u64),
    /// Nothing to do.
    None,
    /// The peer broke the protocol (data beyond credit, unknown stream); drop the link.
    Violation(&'static str),
}

/// Bytes the peer may still send on one stream. Shared between the driver (which spends it as
/// data arrives) and the application thread (which restores it as data is consumed), so
/// returning credit needs no round trip through the driver.
#[derive(Debug)]
pub struct RecvBudget(AtomicU32);

impl RecvBudget {
    /// A budget of `window` bytes.
    pub fn new(window: u32) -> Self {
        Self(AtomicU32::new(window))
    }

    /// Spends `len` bytes; `false` (nothing spent) when the peer overran its credit.
    pub fn try_consume(&self, len: u32) -> bool {
        let mut cur = self.0.load(Ordering::Acquire);
        loop {
            let Some(next) = cur.checked_sub(len) else {
                return false;
            };
            match self
                .0
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return true,
                Err(seen) => cur = seen,
            }
        }
    }

    /// The application consumed `n` bytes; the peer may send that much more.
    pub fn restore(&self, n: u32) {
        let mut cur = self.0.load(Ordering::Acquire);
        loop {
            match self.0.compare_exchange_weak(
                cur,
                cur.saturating_add(n),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(seen) => cur = seen,
            }
        }
    }

    /// Bytes the peer may still send.
    pub fn left(&self) -> u32 {
        self.0.load(Ordering::Acquire)
    }
}

/// Receive-side accounting of one stream (send credit lives with the writers, see `mod.rs`).
#[derive(Debug)]
struct StreamState {
    budget: Arc<RecvBudget>,
    local_closed: bool,
    peer_closed: bool,
}

/// All streams of one link. Pure bookkeeping: no I/O.
///
/// A stream stays in the table until both ends sent `Close`. Frames that race with the removal
/// (data queued behind a `Close`) name an id that was in use once, and are ignored.
#[derive(Debug)]
pub struct StreamTable {
    streams: HashMap<u32, StreamState>,
    /// Next id for locally opened streams; the dialing side uses odd ids, the other even,
    /// so both may open streams without colliding.
    next_local: u32,
    /// Highest id the peer opened so far.
    last_remote: u32,
}

impl StreamTable {
    /// `dialer` picks the id parity of locally opened streams.
    pub fn new(dialer: bool) -> Self {
        Self {
            streams: HashMap::new(),
            next_local: if dialer { 1 } else { 2 },
            last_remote: 0,
        }
    }

    fn insert(&mut self, id: u32, window: u32) {
        self.streams.insert(
            id,
            StreamState {
                budget: Arc::new(RecvBudget::new(window)),
                local_closed: false,
                peer_closed: false,
            },
        );
    }

    /// Allocates a local stream; `None` when ids or stream slots are exhausted.
    pub fn open_local(&mut self, window: u32) -> Option<u32> {
        if self.streams.len() >= MAX_STREAMS {
            return None;
        }
        let id = self.next_local;
        self.next_local = id.checked_add(2)?;
        self.insert(id, window);
        Some(id)
    }

    fn is_local_id(&self, id: u32) -> bool {
        id % 2 == self.next_local % 2
    }

    /// Whether `id` named a stream at some point.
    fn was_used(&self, id: u32) -> bool {
        if self.is_local_id(id) {
            id < self.next_local
        } else {
            id != 0 && id <= self.last_remote
        }
    }

    /// The receive budget of `id`, to hand to the application side of the stream.
    pub fn budget(&self, id: u32) -> Option<Arc<RecvBudget>> {
        self.streams.get(&id).map(|s| Arc::clone(&s.budget))
    }

    /// The local side closed `id`.
    pub fn close_local(&mut self, id: u32) {
        if let Some(s) = self.streams.get_mut(&id) {
            s.local_closed = true;
            if s.peer_closed {
                self.streams.remove(&id);
            }
        }
    }

    /// Applies one inbound frame.
    pub fn on_frame(&mut self, frame: Frame) -> Action {
        match frame {
            Frame::Open { id, window } => {
                if id == 0 || self.is_local_id(id) || id <= self.last_remote {
                    return Action::Violation("bad stream id");
                }
                if window == 0 || window > WINDOW_BULK {
                    return Action::Violation("bad stream window");
                }
                if self.streams.len() >= MAX_STREAMS {
                    return Action::Violation("too many streams");
                }
                self.last_remote = id;
                self.insert(id, window);
                Action::Opened { id, window }
            }
            Frame::Data { id, bytes } => {
                let used = self.was_used(id);
                let Some(s) = self.streams.get_mut(&id) else {
                    return if used {
                        Action::None
                    } else {
                        Action::Violation("data on unknown stream")
                    };
                };
                let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
                if s.peer_closed || !s.budget.try_consume(len) {
                    return Action::Violation("data beyond credit");
                }
                Action::Deliver { id, bytes }
            }
            // A late credit for a stream we already closed is harmless.
            Frame::Credit { id, n } if self.streams.contains_key(&id) => Action::Credited { id, n },
            Frame::Credit { .. } => Action::None,
            Frame::Close { id } => {
                let Some(s) = self.streams.get_mut(&id) else {
                    return Action::None;
                };
                s.peer_closed = true;
                if s.local_closed {
                    self.streams.remove(&id);
                }
                Action::Closed(id)
            }
            Frame::Ping(n) => Action::Pong(n),
            Frame::Pong(_) => Action::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        for f in [
            Frame::Open { id: 7, window: 9 },
            Frame::Data {
                id: 7,
                bytes: b"hello".to_vec(),
            },
            Frame::Data {
                id: 1,
                bytes: Vec::new(),
            },
            Frame::Credit { id: 9, n: 4096 },
            Frame::Close { id: 7 },
            Frame::Ping(u64::MAX),
            Frame::Pong(3),
        ] {
            assert_eq!(Frame::decode(&f.encode()), Ok(f));
        }
    }

    #[test]
    fn data_frame_helper_matches_the_encoder() {
        let want = Frame::Data {
            id: 9,
            bytes: b"xyz".to_vec(),
        }
        .encode();
        assert_eq!(Frame::data_frame(9, b"xyz"), want);
    }

    #[test]
    fn malformed_frames_are_rejected() {
        assert_eq!(Frame::decode(&[]), Err(WireError::Malformed));
        assert_eq!(Frame::decode(&[T_OPEN, 0, 0]), Err(WireError::Malformed));
        assert_eq!(
            Frame::decode(&[T_OPEN, 0, 0, 0, 1, 9]),
            Err(WireError::Malformed)
        );
        assert_eq!(Frame::decode(&[T_PING, 1, 2]), Err(WireError::Malformed));
        assert_eq!(Frame::decode(&[99, 0]), Err(WireError::UnknownType));
        assert_eq!(Frame::decode(&[T_DATA, 0]), Err(WireError::Malformed));
    }

    #[test]
    fn records_reassemble_across_arbitrary_chunking() {
        let mut wire = encode_record(b"abc").unwrap_or_default();
        wire.extend(encode_record(b"").unwrap_or_default());
        wire.extend(encode_record(b"defgh").unwrap_or_default());
        let mut r = RecordReader::default();
        let mut got = Vec::new();
        for byte in &wire {
            r.push(std::slice::from_ref(byte));
            while let Some(rec) = r.next_record() {
                got.push(rec.to_vec());
            }
        }
        // Several records arriving in one chunk.
        let mut all = RecordReader::default();
        all.push(&wire);
        let mut together = Vec::new();
        while let Some(rec) = all.next_record() {
            together.push(rec.to_vec());
        }
        assert_eq!(together, got);
        assert_eq!(got, vec![b"abc".to_vec(), Vec::new(), b"defgh".to_vec()]);
        assert!(encode_record(&vec![0u8; 70_000]).is_none());
    }

    #[test]
    fn send_window_caps_chunks_and_blocks_at_zero() {
        let mut w = SendWindow::new(WINDOW_CONTROL);
        assert_eq!(w.take(1_000_000), MAX_CHUNK);
        let mut total = MAX_CHUNK;
        while w.available() > 0 {
            total += w.take(usize::MAX);
        }
        assert_eq!(total, WINDOW_CONTROL as usize);
        assert_eq!(w.take(10), 0);
        w.grant(5);
        assert_eq!(w.take(10), 5);
    }

    #[test]
    fn recv_window_batches_credit() {
        let mut w = RecvWindow::new(1000);
        assert_eq!(w.consumed(10), None);
        assert_eq!(w.consumed(240), Some(250));
        assert_eq!(w.consumed(1), None);
    }

    fn data(id: u32, len: usize) -> Frame {
        Frame::Data {
            id,
            bytes: vec![0; len],
        }
    }

    fn open(id: u32) -> Frame {
        Frame::Open { id, window: 100 }
    }

    #[test]
    fn stream_table_enforces_the_window_each_stream_was_opened_with() {
        let mut dialer = StreamTable::new(true);
        let mut listener = StreamTable::new(false);
        let a = dialer.open_local(100).unwrap_or(0);
        let b = listener.open_local(100).unwrap_or(0);
        assert_eq!((a % 2, b % 2), (1, 0));
        assert_eq!(
            listener.on_frame(open(a)),
            Action::Opened { id: a, window: 100 }
        );
        assert!(matches!(
            listener.on_frame(data(a, 100)),
            Action::Deliver { .. }
        ));
        assert!(matches!(
            listener.on_frame(data(a, 1)),
            Action::Violation(_)
        ));
        let budget = listener
            .budget(a)
            .unwrap_or_else(|| Arc::new(RecvBudget::new(0)));
        budget.restore(10);
        assert!(matches!(
            listener.on_frame(data(a, 10)),
            Action::Deliver { .. }
        ));
        assert_eq!(
            listener.on_frame(Frame::Credit { id: a, n: 5 }),
            Action::Credited { id: a, n: 5 }
        );
        assert_eq!(
            listener.on_frame(Frame::Credit { id: 77, n: 1 }),
            Action::None
        );
        assert_eq!(listener.on_frame(Frame::Ping(4)), Action::Pong(4));
    }

    #[test]
    fn stream_table_rejects_bad_opens_and_tolerates_frames_behind_a_close() {
        let mut t = StreamTable::new(false);
        assert!(matches!(t.on_frame(data(9, 1)), Action::Violation(_)));
        assert!(
            matches!(t.on_frame(open(2)), Action::Violation(_)),
            "parity"
        );
        let big = Frame::Open {
            id: 1,
            window: WINDOW_BULK + 1,
        };
        assert!(matches!(t.on_frame(big), Action::Violation(_)));
        assert!(matches!(t.on_frame(open(1)), Action::Opened { .. }));
        assert!(
            matches!(t.on_frame(open(1)), Action::Violation(_)),
            "reused"
        );
        t.close_local(1);
        assert_eq!(t.on_frame(Frame::Close { id: 1 }), Action::Closed(1));
        assert!(t.budget(1).is_none());
        // Data still queued when the other side's Close went out is dropped quietly.
        assert_eq!(t.on_frame(data(1, 1)), Action::None);
        // Data after the peer's own Close is a violation while the stream is still known.
        assert!(matches!(t.on_frame(open(3)), Action::Opened { .. }));
        assert_eq!(t.on_frame(Frame::Close { id: 3 }), Action::Closed(3));
        assert!(matches!(t.on_frame(data(3, 1)), Action::Violation(_)));
    }

    #[test]
    fn stream_table_caps_concurrent_streams() {
        let mut t = StreamTable::new(true);
        for _ in 0..MAX_STREAMS {
            assert!(t.open_local(1).is_some());
        }
        assert!(t.open_local(1).is_none());
    }
}
