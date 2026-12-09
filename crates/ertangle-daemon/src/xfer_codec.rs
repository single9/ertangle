//! Wire format of resumable bundle transfers (T153).
//!
//! Everything the resume logic exchanges is a [`WireMsg`]; how a message becomes bytes on the
//! relay connection is hidden behind [`ChunkCodec`]. Today that is JSON with base64 chunk data
//! inside the existing line frames ([`JsonBase64`]); a binary-frame or TLS transport can later
//! implement the trait without touching `xfer.rs`.

use base64::engine::general_purpose::STANDARD;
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
        #[serde(with = "b64")]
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

mod b64 {
    use super::STANDARD;
    use base64::Engine;
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(v))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        STANDARD.decode(text).map_err(serde::de::Error::custom)
    }
}

/// Turns [`WireMsg`] into the opaque payload carried by `Request::XferRelay` / `RelayAck.message`.
pub(crate) trait ChunkCodec: Send + Sync {
    fn encode(&self, msg: &WireMsg) -> Result<String, String>;
    fn decode(&self, payload: &str) -> Result<WireMsg, String>;
}

/// JSON text with base64 chunk data; works inside the existing newline-delimited frames.
pub(crate) struct JsonBase64;

impl ChunkCodec for JsonBase64 {
    fn encode(&self, msg: &WireMsg) -> Result<String, String> {
        serde_json::to_string(msg).map_err(|e| e.to_string())
    }

    fn decode(&self, payload: &str) -> Result<WireMsg, String> {
        serde_json::from_str(payload).map_err(|e| e.to_string())
    }
}

/// The codec in use; the single place to change when the wire format is swapped.
pub(crate) fn codec() -> &'static dyn ChunkCodec {
    &JsonBase64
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

fn hex(bytes: &[u8]) -> String {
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

/// Expected byte length of chunk `seq` in a transfer of `size` bytes.
pub(crate) fn expected_chunk_len(size: u64, seq: u32) -> u64 {
    let start = u64::from(seq).saturating_mul(CHUNK_SIZE as u64);
    size.saturating_sub(start).min(CHUNK_SIZE as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_hash() {
        let m = WireMsg::Chunk {
            xfer_id: "x".into(),
            seq: 3,
            sha256: sha256_hex(b"abc"),
            data: b"abc".to_vec(),
        };
        let text = codec().encode(&m).unwrap();
        assert!(text.contains("YWJj"));
        assert_eq!(codec().decode(&text).unwrap(), m);
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(codec().decode("{\"t\":\"nope\"}").is_err());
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
