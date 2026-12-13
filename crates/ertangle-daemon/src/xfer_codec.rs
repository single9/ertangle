//! Wire format of resumable bundle transfers (T153).
//!
//! Everything the resume logic exchanges is a [`WireMsg`], sent as a JSON line; a chunk's bytes
//! follow the line as a raw blob (T156), so there is no base64 form.

use std::io::{ErrorKind, Read};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Size of one transfer chunk (the last chunk of a transfer may be shorter).
pub(crate) const CHUNK_SIZE: usize = 1024 * 1024;

/// One message of the transfer protocol (requests and replies share the enum).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub(crate) enum WireMsg {
    /// Sender -> receiver: which commits does the receiver already have?
    Bases,
    /// Sender -> receiver: announce (or re-announce after a reconnect) a transfer.
    Begin {
        xfer_id: String,
        branch: String,
        total_size: u64,
        total_chunks: u32,
        /// SHA-256 (hex) of the whole bundle.
        sha256: String,
    },
    /// Sender -> receiver: one chunk with its own hash.
    Chunk {
        xfer_id: String,
        seq: u32,
        sha256: String,
        /// Never in the JSON header; the bytes travel as the blob.
        #[serde(skip)]
        data: Vec<u8>,
    },
    /// Sender -> receiver: all chunks sent, verify and import.
    Finish { xfer_id: String },
    /// Receiver -> sender: object ids of the receiver's refs and HEAD.
    BaseList { shas: Vec<String> },
    /// Receiver -> sender: chunks still missing (empty = everything arrived).
    Missing { missing: Vec<u32> },
    /// Receiver -> sender: the bundle was verified and imported under `refname`.
    Done { refname: String },
    /// Receiver -> sender: refused; `retry` tells whether trying again can help.
    Rejected { reason: String, retry: bool },
}

/// Largest blob a binary chunk frame may announce: one chunk plus slack for implementations
/// that frame slightly larger pieces. Checked before any buffer is allocated.
pub(crate) const MAX_BLOB_LEN: usize = CHUNK_SIZE + 4096;

/// Overall time a peer gets to deliver one blob once its header line arrived, so a stalled or
/// trickling sender cannot hold the connection thread.
pub(crate) const BLOB_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// A message turned into wire parts: the opaque text payload plus, for binary chunk frames, the
/// raw bytes that follow the request line.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Encoded {
    pub(crate) payload: String,
    pub(crate) blob: Option<Vec<u8>>,
}

/// Turns a [`WireMsg`] into the opaque payload carried by `Request::XferRelay` /
/// `RelayAck.message`; a chunk's bytes become the raw trailing blob.
pub(crate) fn encode(msg: &WireMsg) -> Result<Encoded, String> {
    let payload = serde_json::to_string(msg).map_err(|e| e.to_string())?;
    let blob = match msg {
        WireMsg::Chunk { data, .. } => Some(data.clone()),
        _ => None,
    };
    Ok(Encoded { payload, blob })
}

/// The inverse of [`encode`]: a chunk needs its blob, anything else must not have one.
pub(crate) fn decode(payload: &str, blob: Option<Vec<u8>>) -> Result<WireMsg, String> {
    let msg: WireMsg = serde_json::from_str(payload).map_err(|e| e.to_string())?;
    match (msg, blob) {
        (
            WireMsg::Chunk {
                xfer_id,
                seq,
                sha256,
                ..
            },
            Some(data),
        ) => Ok(WireMsg::Chunk {
            xfer_id,
            seq,
            sha256,
            data,
        }),
        (WireMsg::Chunk { .. }, None) => Err("chunk without a binary blob".into()),
        (msg, None) => Ok(msg),
        (_, Some(_)) => Err("binary blob without a chunk header".into()),
    }
}

/// Checks a received blob against the hash in its header; a mismatch means the stream is
/// corrupt, so the caller closes the connection instead of answering.
pub(crate) fn verify_blob(payload: &str, blob: &[u8]) -> Result<(), String> {
    match serde_json::from_str::<WireMsg>(payload) {
        Ok(WireMsg::Chunk { sha256, .. }) if sha256_hex(blob) == sha256 => Ok(()),
        Ok(WireMsg::Chunk { seq, sha256, .. }) => Err(format!(
            "chunk hash mismatch: seq {seq}, offset {}, len {}, expected {sha256}, got {}",
            chunk_offset(seq),
            blob.len(),
            sha256_hex(blob)
        )),
        Ok(_) => Err("binary blob without a chunk header".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// Reads exactly `len` bytes with an overall deadline and bounded buffering. `len` must have been
/// validated against [`MAX_BLOB_LEN`] by the caller; this re-checks so it can never allocate more.
/// `set_timeout` arms the socket's per-read timeout with the time left (the reader cannot know the
/// concrete stream type).
pub(crate) fn read_blob<R: Read>(
    r: &mut R,
    len: usize,
    deadline: Instant,
    mut set_timeout: impl FnMut(Duration),
) -> Result<Vec<u8>, String> {
    if len > MAX_BLOB_LEN {
        return Err(format!("blob length {len} exceeds limit {MAX_BLOB_LEN}"));
    }
    let mut out = Vec::with_capacity(len);
    let mut buf = [0u8; 16 * 1024];
    while out.len() < len {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("blob read timed out".into());
        }
        set_timeout(left);
        let want = (len - out.len()).min(buf.len());
        let Some(window) = buf.get_mut(..want) else {
            return Err("internal buffer error".into());
        };
        match r.read(window) {
            Ok(0) => return Err("truncated blob".into()),
            Ok(n) => out.extend_from_slice(window.get(..n).unwrap_or_default()),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return Err("blob read timed out".into());
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(out)
}

/// Lowercase hex SHA-256 of `bytes`.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// Incremental SHA-256 for whole-file hashing without loading the file.
#[derive(Default)]
pub(crate) struct StreamHash(Sha256);

impl StreamHash {
    pub(crate) fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    pub(crate) fn finish_hex(self) -> String {
        hex(&self.0.finalize())
    }
}

/// Lowercase hex.
pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}"); // writing to a String cannot fail
        s
    })
}

/// Number of chunks needed for `size` bytes (at least one so empty content still has a chunk 0).
pub(crate) fn chunk_count(size: u64) -> u32 {
    let n = size.div_ceil(CHUNK_SIZE as u64).max(1);
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Byte offset of chunk `seq` in the transferred content.
pub(crate) fn chunk_offset(seq: u32) -> u64 {
    u64::from(seq).saturating_mul(CHUNK_SIZE as u64)
}

/// Expected byte length of chunk `seq` in a transfer of `size` bytes.
pub(crate) fn expected_chunk_len(size: u64, seq: u32) -> u64 {
    let start = u64::from(seq).saturating_mul(CHUNK_SIZE as u64);
    size.saturating_sub(start).min(CHUNK_SIZE as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(data: &[u8]) -> WireMsg {
        WireMsg::Chunk {
            xfer_id: "x".into(),
            seq: 3,
            sha256: sha256_hex(data),
            data: data.to_vec(),
        }
    }

    #[test]
    fn chunk_bytes_travel_as_a_blob_outside_the_json() {
        let m = chunk(&[0, 255, 7, 8]);
        let e = encode(&m).unwrap();
        assert_eq!(e.blob.as_deref(), Some(&[0u8, 255, 7, 8][..]));
        assert!(!e.payload.contains("data"));
        assert_eq!(decode(&e.payload, e.blob.clone()).unwrap(), m);
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn decode_pairs_blobs_with_chunks_only() {
        let e = encode(&chunk(b"abc")).unwrap();
        // no base64 form: a chunk without its blob is refused
        assert!(decode(&e.payload, None).is_err());
        assert!(decode("{\"t\":\"bases\"}", Some(vec![1])).is_err());
        assert_eq!(decode("{\"t\":\"bases\"}", None).unwrap(), WireMsg::Bases);
        assert!(decode("{\"t\":\"nope\"}", None).is_err());
    }

    #[test]
    fn empty_chunk_survives() {
        let m = chunk(b"");
        let e = encode(&m).unwrap();
        assert_eq!(decode(&e.payload, e.blob).unwrap(), m);
    }

    #[test]
    fn verify_blob_detects_mismatch() {
        let e = encode(&chunk(b"abc")).unwrap();
        assert!(verify_blob(&e.payload, b"abc").is_ok());
        let err = verify_blob(&e.payload, b"abd").unwrap_err();
        for part in ["seq 3", "len 3", &sha256_hex(b"abc"), &sha256_hex(b"abd")] {
            assert!(err.contains(part), "{err} lacks {part}");
        }
        assert!(verify_blob("{\"t\":\"bases\"}", b"abc").is_err());
    }

    #[test]
    fn read_blob_rejects_oversize_without_allocating_or_reading() {
        struct Boom;
        impl Read for Boom {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("must not read"))
            }
        }
        let far = Instant::now() + Duration::from_secs(5);
        let err = read_blob(&mut Boom, usize::MAX, far, |_| {}).unwrap_err();
        assert!(err.contains("exceeds"), "{err}");
        let err = read_blob(&mut Boom, MAX_BLOB_LEN + 1, far, |_| {}).unwrap_err();
        assert!(err.contains("exceeds"), "{err}");
    }

    #[test]
    fn read_blob_reads_truncated_and_stalled_streams_safely() {
        let far = Instant::now() + Duration::from_secs(5);
        assert_eq!(
            read_blob(&mut &b"hello"[..], 5, far, |_| {}).unwrap(),
            b"hello"
        );
        let err = read_blob(&mut &b"hel"[..], 5, far, |_| {}).unwrap_err();
        assert!(err.contains("truncated"), "{err}");
        let past = Instant::now();
        assert!(read_blob(&mut &b"hello"[..], 5, past, |_| {}).is_err());
        struct Stall;
        impl Read for Stall {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(ErrorKind::WouldBlock.into())
            }
        }
        assert!(read_blob(&mut Stall, 5, far, |_| {}).is_err());
    }

    #[test]
    fn chunk_math() {
        assert_eq!(chunk_count(0), 1);
        assert_eq!(chunk_count(CHUNK_SIZE as u64), 1);
        assert_eq!(chunk_count(CHUNK_SIZE as u64 + 1), 2);
        assert_eq!(expected_chunk_len(CHUNK_SIZE as u64 + 5, 1), 5);
        assert_eq!(expected_chunk_len(10, 4), 0);
    }
}
