//! Pure framing and multiplexing logic: no sockets, no runtime, no locks.
//!
//! Everything here is synchronous and deterministic so the same code can back the async link
//! and a future blocking one, and so it can be unit tested without a network.

use std::collections::HashMap;
use std::time::Duration;

/// Bytes of per-stream credit granted to the peer up front.
pub const INITIAL_WINDOW: u32 = 64 * 1024;
/// Largest payload of one `Data` frame (fits one Noise record with the frame header).
pub const MAX_CHUNK: usize = 16 * 1024;

/// One multiplexed-link frame (the plaintext of one Noise record).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// The sender opens stream `id`.
    Open { id: u32 },
    /// Payload for stream `id`; consumes the sender's credit.
    Data { id: u32, bytes: Vec<u8> },
    /// The receiver of `id` consumed data and grants `n` more bytes of credit.
    Credit { id: u32, n: u32 },
    /// Orderly end of stream `id` (no more data from the sender).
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
    /// Wire form: a type byte, then big-endian fields; `Data` carries its bytes to the end.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Frame::Open { id } => {
                out.push(T_OPEN);
                out.extend_from_slice(&id.to_be_bytes());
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
            T_OPEN | T_CLOSE => {
                if rest.len() != 4 {
                    return Err(WireError::Malformed);
                }
                let id = id_of(rest)?;
                Ok(if kind == T_OPEN {
                    Frame::Open { id }
                } else {
                    Frame::Close { id }
                })
            }
            T_DATA => Ok(Frame::Data {
                id: id_of(rest)?,
                bytes: rest.get(4..).unwrap_or_default().to_vec(),
            }),
            T_CREDIT => {
                if rest.len() != 8 {
                    return Err(WireError::Malformed);
                }
                let n = rest
                    .get(4..)
                    .and_then(|b| b.first_chunk::<4>())
                    .map(|c| u32::from_be_bytes(*c))
                    .ok_or(WireError::Malformed)?;
                Ok(Frame::Credit {
                    id: id_of(rest)?,
                    n,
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

/// Reassembles length-prefixed records from arbitrary chunks of bytes.
#[derive(Default)]
pub struct RecordReader {
    buf: Vec<u8>,
}

impl RecordReader {
    /// Appends received bytes.
    pub fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
    }

    /// The next complete record, if any.
    pub fn next_record(&mut self) -> Option<Vec<u8>> {
        let len = usize::from(u16::from_be_bytes(*self.buf.first_chunk::<2>()?));
        let end = len.checked_add(2)?;
        if self.buf.len() < end {
            return None;
        }
        let record = self.buf.get(2..end)?.to_vec();
        self.buf.drain(..end);
        Some(record)
    }
}

/// Credit the local sender may still spend on one stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendWindow(u32);

impl Default for SendWindow {
    fn default() -> Self {
        SendWindow(INITIAL_WINDOW)
    }
}

impl SendWindow {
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
#[derive(Debug, Default, Clone, Copy)]
pub struct RecvWindow {
    consumed: u32,
}

impl RecvWindow {
    /// The application consumed `n` bytes; `Some(credit)` once at least half the window is
    /// worth returning (batching keeps credit frames rare).
    pub fn consumed(&mut self, n: usize) -> Option<u32> {
        self.consumed = self
            .consumed
            .saturating_add(u32::try_from(n).unwrap_or(u32::MAX));
        if self.consumed >= INITIAL_WINDOW / 2 {
            return Some(std::mem::take(&mut self.consumed));
        }
        None
    }
}

/// Doubles `prev`, capped at `max` (reconnect delay).
pub fn next_backoff(prev: Duration, max: Duration) -> Duration {
    prev.saturating_mul(2).min(max)
}

/// What the stream table asks its owner to do after an inbound frame.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    /// A peer-opened stream appeared.
    Opened(u32),
    /// Deliver `bytes` to the application of stream `id`.
    Deliver { id: u32, bytes: Vec<u8> },
    /// The peer granted credit; blocked senders of `id` may proceed.
    Credited(u32),
    /// The peer closed `id`.
    Closed(u32),
    /// Answer a heartbeat.
    Pong(u64),
    /// Nothing to do.
    None,
    /// The peer broke the protocol (data beyond credit, unknown stream); drop the link.
    Violation(&'static str),
}

#[derive(Debug, Default)]
struct StreamState {
    send: SendWindow,
    /// Bytes the peer may still send to us before it needs more credit.
    recv_credit: u32,
    peer_closed: bool,
}

/// All streams of one link. Pure bookkeeping: no I/O.
#[derive(Debug, Default)]
pub struct StreamTable {
    streams: HashMap<u32, StreamState>,
    /// Next id for locally opened streams; the dialing side uses odd ids, the other even,
    /// so both may open streams without colliding.
    next_local: u32,
}

impl StreamTable {
    /// `dialer` picks the id parity of locally opened streams.
    pub fn new(dialer: bool) -> Self {
        Self {
            streams: HashMap::new(),
            next_local: if dialer { 1 } else { 2 },
        }
    }

    /// Allocates a local stream; `None` when ids are exhausted.
    pub fn open_local(&mut self) -> Option<u32> {
        let id = self.next_local;
        self.next_local = id.checked_add(2)?;
        self.streams.insert(
            id,
            StreamState {
                recv_credit: INITIAL_WINDOW,
                ..StreamState::default()
            },
        );
        Some(id)
    }

    /// Spends send credit of `id` (see [`SendWindow::take`]); `None` for an unknown stream.
    pub fn take_credit(&mut self, id: u32, want: usize) -> Option<usize> {
        self.streams.get_mut(&id).map(|s| s.send.take(want))
    }

    /// Whether `id` exists.
    pub fn contains(&self, id: u32) -> bool {
        self.streams.contains_key(&id)
    }

    /// Forgets `id` (both directions finished).
    pub fn remove(&mut self, id: u32) {
        self.streams.remove(&id);
    }

    /// Ids of all live streams.
    pub fn ids(&self) -> Vec<u32> {
        self.streams.keys().copied().collect()
    }

    /// Applies one inbound frame.
    pub fn on_frame(&mut self, frame: Frame) -> Action {
        match frame {
            Frame::Open { id } => {
                if self.streams.contains_key(&id) {
                    return Action::Violation("duplicate stream id");
                }
                self.streams.insert(
                    id,
                    StreamState {
                        recv_credit: INITIAL_WINDOW,
                        ..StreamState::default()
                    },
                );
                Action::Opened(id)
            }
            Frame::Data { id, bytes } => {
                let Some(s) = self.streams.get_mut(&id) else {
                    return Action::Violation("data on unknown stream");
                };
                let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
                if s.peer_closed || len > s.recv_credit {
                    return Action::Violation("data beyond credit");
                }
                s.recv_credit = s.recv_credit.saturating_sub(len);
                Action::Deliver { id, bytes }
            }
            Frame::Credit { id, n } => match self.streams.get_mut(&id) {
                Some(s) => {
                    s.send.grant(n);
                    Action::Credited(id)
                }
                // A late credit for a stream we already closed is harmless.
                None => Action::None,
            },
            Frame::Close { id } => match self.streams.get_mut(&id) {
                Some(s) => {
                    s.peer_closed = true;
                    Action::Closed(id)
                }
                None => Action::None,
            },
            Frame::Ping(n) => Action::Pong(n),
            Frame::Pong(_) => Action::None,
        }
    }

    /// The application consumed `n` bytes of `id`; the credit to send back, if due.
    pub fn restore_credit(&mut self, id: u32, n: u32) -> Option<u32> {
        let s = self.streams.get_mut(&id)?;
        s.recv_credit = s.recv_credit.saturating_add(n);
        Some(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        for f in [
            Frame::Open { id: 7 },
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
                got.push(rec);
            }
        }
        assert_eq!(got, vec![b"abc".to_vec(), Vec::new(), b"defgh".to_vec()]);
        assert!(encode_record(&vec![0u8; 70_000]).is_none());
    }

    #[test]
    fn send_window_caps_chunks_and_blocks_at_zero() {
        let mut w = SendWindow::default();
        assert_eq!(w.take(1_000_000), MAX_CHUNK);
        let mut total = MAX_CHUNK;
        while w.available() > 0 {
            total += w.take(usize::MAX);
        }
        assert_eq!(total, INITIAL_WINDOW as usize);
        assert_eq!(w.take(10), 0);
        w.grant(5);
        assert_eq!(w.take(10), 5);
    }

    #[test]
    fn recv_window_batches_credit() {
        let mut w = RecvWindow::default();
        assert_eq!(w.consumed(10), None);
        assert_eq!(
            w.consumed((INITIAL_WINDOW / 2) as usize),
            Some(INITIAL_WINDOW / 2 + 10)
        );
        assert_eq!(w.consumed(1), None);
    }

    #[test]
    fn stream_table_enforces_credit_and_ids() {
        let mut dialer = StreamTable::new(true);
        let mut listener = StreamTable::new(false);
        let a = dialer.open_local().unwrap_or(0);
        let b = listener.open_local().unwrap_or(0);
        assert_eq!((a % 2, b % 2), (1, 0));
        assert_eq!(listener.on_frame(Frame::Open { id: a }), Action::Opened(a));
        assert!(matches!(
            listener.on_frame(Frame::Open { id: a }),
            Action::Violation(_)
        ));
        let ok = Frame::Data {
            id: a,
            bytes: vec![0; MAX_CHUNK],
        };
        assert!(matches!(listener.on_frame(ok), Action::Deliver { .. }));
        let big = Frame::Data {
            id: a,
            bytes: vec![0; INITIAL_WINDOW as usize],
        };
        assert!(matches!(listener.on_frame(big), Action::Violation(_)));
        assert!(matches!(
            listener.on_frame(Frame::Data {
                id: 99,
                bytes: vec![1]
            }),
            Action::Violation(_)
        ));
        assert_eq!(listener.restore_credit(a, 10), Some(10));
        assert_eq!(listener.on_frame(Frame::Ping(4)), Action::Pong(4));
        assert_eq!(
            listener.on_frame(Frame::Credit { id: 77, n: 1 }),
            Action::None
        );
        assert_eq!(listener.on_frame(Frame::Close { id: a }), Action::Closed(a));
        assert!(matches!(
            listener.on_frame(Frame::Data {
                id: a,
                bytes: vec![1]
            }),
            Action::Violation(_)
        ));
    }

    #[test]
    fn backoff_doubles_and_caps() {
        let max = Duration::from_secs(30);
        assert_eq!(
            next_backoff(Duration::from_secs(1), max),
            Duration::from_secs(2)
        );
        assert_eq!(next_backoff(Duration::from_secs(20), max), max);
    }
}
