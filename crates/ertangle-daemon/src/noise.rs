//! Noise transport for remote TCP connections (T163).
//!
//! Two patterns are used. Paired hosts run `Noise_IKpsk2` (the initiator pins the responder's
//! static key, and the per-host token is the PSK); everything else that holds a token runs
//! `Noise_NNpsk0`. The Unix socket is never wrapped.
//!
//! Wire format: [`MAGIC`], one pattern byte and a newline, then `u16` big-endian length-prefixed
//! records for the two handshake messages and all transport data. The newline makes a daemon
//! without Noise answer with a plaintext JSON error, which is how the connect side recognises it.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use base64::Engine;
use hkdf::Hkdf;
use sha2::Sha256;
use snow::resolvers::{CryptoResolver, DefaultResolver};
use snow::{Builder, HandshakeState, StatelessTransportState};

/// First bytes of every Noise connection.
pub(crate) const MAGIC: &[u8; 8] = b"ERTNOISE";
const PREAMBLE_LEN: usize = MAGIC.len() + 2;
/// Noise caps a message at 65535 bytes, 16 of which are the authentication tag.
pub(crate) const MAX_MESSAGE: usize = 65535;
pub(crate) const MAX_PLAINTEXT: usize = MAX_MESSAGE - 16;
/// How long either side waits for a handshake message.
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const KEY_LEN: usize = 32;
/// Attempts at producing a first message without a newline byte (about 2 are needed on average).
const MAX_INIT_ATTEMPTS: usize = 128;

/// Which handshake a connection used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pattern {
    /// `Noise_IKpsk2`: paired hosts.
    IkPsk2,
    /// `Noise_NNpsk0`: token only.
    NnPsk0,
    /// `Noise_IKpsk2` of a host-to-host link, whose records carry multiplexed streams (T189).
    /// Its own preamble byte is part of the prologue, so it cannot be used as a client session.
    IkLink,
}

impl Pattern {
    pub fn name(self) -> &'static str {
        match self {
            Pattern::IkPsk2 => "IKpsk2",
            Pattern::NnPsk0 => "NNpsk0",
            Pattern::IkLink => "IKpsk2-link",
        }
    }

    pub(crate) fn byte(self) -> u8 {
        match self {
            Pattern::IkPsk2 => 1,
            Pattern::NnPsk0 => 2,
            Pattern::IkLink => 3,
        }
    }

    /// The patterns of a blocking connection; [`Pattern::IkLink`] is served by `async_net`.
    fn from_byte(b: u8) -> Option<Self> {
        match b {
            1 => Some(Pattern::IkPsk2),
            2 => Some(Pattern::NnPsk0),
            _ => None,
        }
    }

    pub(crate) fn params(self) -> &'static str {
        match self {
            Pattern::IkPsk2 | Pattern::IkLink => "Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s",
            Pattern::NnPsk0 => "Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s",
        }
    }

    pub(crate) fn preamble(self) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.push(self.byte());
        out.push(b'\n');
        out
    }
}

/// Why a handshake did not complete. The reason strings are safe to audit: no key material.
#[derive(Debug)]
pub enum HandshakeError {
    /// The peer answered in plaintext: it does not speak Noise.
    Legacy,
    Io(io::Error),
    Failed(&'static str),
}

impl std::fmt::Display for HandshakeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HandshakeError::Legacy => f.write_str("peer does not speak Noise"),
            HandshakeError::Io(e) => write!(f, "{e}"),
            HandshakeError::Failed(reason) => write!(f, "handshake failed: {reason}"),
        }
    }
}

impl std::error::Error for HandshakeError {}

impl From<io::Error> for HandshakeError {
    fn from(e: io::Error) -> Self {
        HandshakeError::Io(e)
    }
}

impl From<snow::Error> for HandshakeError {
    fn from(_: snow::Error) -> Self {
        HandshakeError::Failed("crypto")
    }
}

/// A 32-byte pre-shared key. `Debug` is redacted and equality is constant time.
#[derive(Clone)]
pub struct Psk(pub(crate) [u8; KEY_LEN]);

impl std::fmt::Debug for Psk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Psk(<redacted>)")
    }
}

impl PartialEq for Psk {
    fn eq(&self, other: &Self) -> bool {
        self.0
            .iter()
            .zip(other.0.iter())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
    }
}

impl Eq for Psk {}

/// Derives the PSK for a token of any length (HKDF-SHA256).
pub fn derive_psk(token: &str) -> Result<Psk, HandshakeError> {
    let mut out = [0u8; KEY_LEN];
    Hkdf::<Sha256>::new(None, token.as_bytes())
        .expand(b"ertangle-noise-psk-v1", &mut out)
        .map_err(|_| HandshakeError::Failed("kdf"))?;
    Ok(Psk(out))
}

/// A static public key in its configuration / wire form.
pub fn encode_public_key(key: &[u8; KEY_LEN]) -> String {
    base64::engine::general_purpose::STANDARD.encode(key)
}

/// Parses [`encode_public_key`] output; `None` for anything else.
pub fn decode_public_key(text: &str) -> Option<[u8; KEY_LEN]> {
    base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .ok()?
        .try_into()
        .ok()
}

/// This host's long-term X25519 keypair.
#[derive(Clone)]
pub struct StaticKey {
    pub(crate) private: [u8; KEY_LEN],
    public: [u8; KEY_LEN],
}

impl std::fmt::Debug for StaticKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StaticKey")
            .field("public", &self.public_base64())
            .finish_non_exhaustive()
    }
}

impl StaticKey {
    fn from_private(private: [u8; KEY_LEN]) -> io::Result<Self> {
        let mut dh = DefaultResolver
            .resolve_dh(&snow::params::DHChoice::Curve25519)
            .ok_or_else(|| io::Error::other("X25519 unavailable"))?;
        dh.set(&private);
        let public = dh
            .pubkey()
            .try_into()
            .map_err(|_| io::Error::other("bad public key length"))?;
        Ok(Self { private, public })
    }

    /// A fresh keypair that is not persisted.
    pub fn generate() -> io::Result<Self> {
        let params = Pattern::IkPsk2
            .params()
            .parse()
            .map_err(|_| io::Error::other("bad Noise parameters"))?;
        let pair = Builder::new(params)
            .generate_keypair()
            .map_err(|e| io::Error::other(e.to_string()))?;
        let private = pair
            .private
            .as_slice()
            .try_into()
            .map_err(|_| io::Error::other("bad private key length"))?;
        Self::from_private(private)
    }

    /// Reads the key at `path` (0600 or 0400), creating it on first use.
    pub fn load_or_create(path: &Path) -> io::Result<Self> {
        match Self::load(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            other => return other,
        }
        let key = Self::generate()?;
        if let Some(dir) = path.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
        }
        // Written aside and linked into place, so a concurrent reader never sees a partial file
        // and the first writer wins.
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        let hex = crate::xfer_codec::hex(&key.private);
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .and_then(|mut f| f.write_all(hex.as_bytes()).and_then(|()| f.sync_all()))
            .and_then(|()| std::fs::hard_link(&tmp, path));
        // Best effort: the temporary name is ours and no longer needed either way.
        let _ = std::fs::remove_file(&tmp);
        match written {
            Ok(()) => Ok(key),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Self::load(path),
            Err(e) => Err(e),
        }
    }

    fn load(path: &Path) -> io::Result<Self> {
        // Checked first so a missing file stays distinguishable from a rejected one.
        std::fs::metadata(path)?;
        let hex = crate::read_token_file(path).map_err(|e| io::Error::other(e.to_string()))?;
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "malformed static key file");
        if hex.len() != KEY_LEN * 2 || !hex.is_ascii() {
            return Err(bad());
        }
        let mut private = [0u8; KEY_LEN];
        for (i, byte) in private.iter_mut().enumerate() {
            let pair = hex.get(i * 2..i * 2 + 2).ok_or_else(bad)?;
            *byte = u8::from_str_radix(pair, 16).map_err(|_| bad())?;
        }
        Self::from_private(private)
    }

    pub fn public(&self) -> &[u8; KEY_LEN] {
        &self.public
    }

    pub fn public_base64(&self) -> String {
        encode_public_key(&self.public)
    }
}

// ---------------------------------------------------------------------------
// Transport stream
// ---------------------------------------------------------------------------

#[derive(Default)]
struct SendState {
    nonce: u64,
    /// A partly written record cannot be resumed, so the stream is dead after one.
    broken: bool,
}

#[derive(Default)]
struct RecvState {
    nonce: u64,
    /// The record being received; kept across read timeouts so no byte is lost.
    raw: Vec<u8>,
    plain: Vec<u8>,
    pos: usize,
}

struct Session {
    transport: StatelessTransportState,
    send: Mutex<SendState>,
    recv: Mutex<RecvState>,
}

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn corrupt(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// A TCP stream carrying Noise records. Clones share one session, so one clone can read while
/// another writes.
pub struct NoiseStream {
    tcp: TcpStream,
    session: Arc<Session>,
}

impl NoiseStream {
    fn new(tcp: TcpStream, hs: HandshakeState) -> Result<Self, HandshakeError> {
        Ok(Self {
            tcp,
            session: Arc::new(Session {
                transport: hs.into_stateless_transport_mode()?,
                send: Mutex::default(),
                recv: Mutex::default(),
            }),
        })
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            tcp: self.tcp.try_clone()?,
            session: Arc::clone(&self.session),
        })
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.tcp.set_read_timeout(timeout)
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.tcp.set_write_timeout(timeout)
    }

    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.tcp.peer_addr()
    }

    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        self.tcp.shutdown(how)
    }

    /// The underlying socket (ciphertext side).
    pub fn socket(&self) -> &TcpStream {
        &self.tcp
    }
}

impl Read for NoiseStream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let mut st = guard(&self.session.recv);
        loop {
            let ready = st.plain.get(st.pos..).unwrap_or_default();
            if !ready.is_empty() {
                let n = ready.len().min(out.len());
                if let (Some(dst), Some(src)) = (out.get_mut(..n), ready.get(..n)) {
                    dst.copy_from_slice(src);
                }
                st.pos = st.pos.saturating_add(n);
                return Ok(n);
            }
            let body_len = match st.raw.first_chunk::<2>() {
                Some(len) => usize::from(u16::from_be_bytes(*len)),
                None => 0,
            };
            let need = body_len.saturating_add(2);
            let have = st.raw.len();
            if have < need {
                st.raw.resize(need, 0);
                let read = match st.raw.get_mut(have..) {
                    Some(rest) => self.tcp.read(rest),
                    None => Ok(0),
                };
                st.raw
                    .truncate(have.saturating_add(*read.as_ref().unwrap_or(&0)));
                if read? == 0 {
                    return if have == 0 {
                        Ok(0)
                    } else {
                        Err(io::ErrorKind::UnexpectedEof.into())
                    };
                }
                continue;
            }
            let mut plain = vec![0u8; body_len];
            let body = st.raw.get(2..).unwrap_or_default();
            let n = self
                .session
                .transport
                .read_message(st.nonce, body, &mut plain)
                .map_err(|_| corrupt("noise record failed authentication"))?;
            plain.truncate(n);
            st.nonce = st
                .nonce
                .checked_add(1)
                .ok_or_else(|| corrupt("noise nonce exhausted"))?;
            st.raw.clear();
            st.plain = plain;
            st.pos = 0;
        }
    }
}

impl Write for NoiseStream {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let chunk = data.get(..data.len().min(MAX_PLAINTEXT)).unwrap_or(data);
        let mut st = guard(&self.session.send);
        if st.broken {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let mut record = vec![0u8; chunk.len().saturating_add(2 + 16)];
        let body = record
            .get_mut(2..)
            .ok_or_else(|| corrupt("record buffer too small"))?;
        let n = self
            .session
            .transport
            .write_message(st.nonce, chunk, body)
            .map_err(|_| corrupt("noise encryption failed"))?;
        let len = u16::try_from(n).map_err(|_| corrupt("record too long"))?;
        if let Some(head) = record.get_mut(..2) {
            head.copy_from_slice(&len.to_be_bytes());
        }
        record.truncate(n.saturating_add(2));
        st.nonce = st
            .nonce
            .checked_add(1)
            .ok_or_else(|| corrupt("noise nonce exhausted"))?;
        if let Err(e) = self.tcp.write_all(&record) {
            st.broken = true;
            return Err(e);
        }
        Ok(chunk.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

// ---------------------------------------------------------------------------
// Handshake
// ---------------------------------------------------------------------------

pub(crate) fn framed(msg: &[u8]) -> Result<Vec<u8>, HandshakeError> {
    let len = u16::try_from(msg.len()).map_err(|_| HandshakeError::Failed("oversize"))?;
    let mut out = len.to_be_bytes().to_vec();
    out.extend_from_slice(msg);
    Ok(out)
}

fn read_frame(tcp: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 2];
    tcp.read_exact(&mut len)?;
    let mut body = vec![0u8; usize::from(u16::from_be_bytes(len))];
    tcp.read_exact(&mut body)?;
    Ok(body)
}

/// Reads message 2; a leading `{` is a plaintext daemon's JSON error.
fn read_reply(tcp: &mut TcpStream) -> Result<Vec<u8>, HandshakeError> {
    let mut first = [0u8; 1];
    if tcp.peek(&mut first)? == 0 {
        return Err(HandshakeError::Failed("closed"));
    }
    if first == *b"{" {
        return Err(HandshakeError::Legacy);
    }
    Ok(read_frame(tcp)?)
}

pub(crate) fn write_message(hs: &mut HandshakeState) -> Result<Vec<u8>, HandshakeError> {
    let mut buf = vec![0u8; MAX_MESSAGE];
    let n = hs.write_message(&[], &mut buf)?;
    buf.truncate(n);
    Ok(buf)
}

pub(crate) fn read_message(hs: &mut HandshakeState, msg: &[u8]) -> Result<(), HandshakeError> {
    let mut buf = vec![0u8; MAX_MESSAGE];
    hs.read_message(msg, &mut buf)?;
    Ok(())
}

pub(crate) fn builder<'a>(
    pattern: Pattern,
    prologue: &'a [u8],
) -> Result<Builder<'a>, HandshakeError> {
    let params = pattern.params().parse()?;
    Ok(Builder::new(params).prologue(prologue)?)
}

fn initiate(
    mut tcp: TcpStream,
    pattern: Pattern,
    mut build: impl FnMut(&[u8]) -> Result<HandshakeState, HandshakeError>,
) -> Result<NoiseStream, HandshakeError> {
    tcp.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    tcp.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let preamble = pattern.preamble();
    let mut attempts = 0;
    let (mut hs, first) = loop {
        let mut hs = build(&preamble)?;
        let frame = framed(&write_message(&mut hs)?)?;
        attempts += 1;
        // A newline inside the message would make a plaintext daemon parse a second "line" and
        // reset the connection before its error reply can be read.
        if !frame.contains(&b'\n') || attempts >= MAX_INIT_ATTEMPTS {
            break (hs, frame);
        }
    };
    let mut wire = preamble;
    wire.extend_from_slice(&first);
    tcp.write_all(&wire)?;
    tcp.flush()?;
    let reply = read_reply(&mut tcp)?;
    read_message(&mut hs, &reply)?;
    tcp.set_read_timeout(None)?;
    tcp.set_write_timeout(None)?;
    NoiseStream::new(tcp, hs)
}

/// Initiator side of `IKpsk2`: `remote` is the responder's pinned static key.
pub fn connect_ik(
    tcp: TcpStream,
    local: &StaticKey,
    remote: &[u8; KEY_LEN],
    psk: &Psk,
) -> Result<NoiseStream, HandshakeError> {
    initiate(tcp, Pattern::IkPsk2, |prologue| {
        Ok(builder(Pattern::IkPsk2, prologue)?
            .local_private_key(&local.private)?
            .remote_public_key(remote)?
            .psk(2, &psk.0)?
            .build_initiator()?)
    })
}

/// Initiator side of `NNpsk0`.
pub fn connect_nn(tcp: TcpStream, psk: &Psk) -> Result<NoiseStream, HandshakeError> {
    initiate(tcp, Pattern::NnPsk0, |prologue| {
        Ok(builder(Pattern::NnPsk0, prologue)?
            .psk(0, &psk.0)?
            .build_initiator()?)
    })
}

/// Responder side. `peer_by_key` maps an IKpsk2 initiator's static key to its PSK;
/// `nn_candidates` lists the PSKs to try for NNpsk0. Nothing is sent unless one matches.
///
/// With IKpsk2 the PSK is only proven by the initiator's first transport record, so the caller
/// must not treat the connection as authenticated before it has read one.
pub fn accept<T>(
    mut tcp: TcpStream,
    local: &StaticKey,
    peer_by_key: impl FnOnce(&[u8; KEY_LEN]) -> Result<(Psk, T), &'static str>,
    nn_candidates: impl FnOnce() -> Vec<(Psk, T)>,
) -> Result<(NoiseStream, Pattern, T), HandshakeError> {
    tcp.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    tcp.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let mut preamble = [0u8; PREAMBLE_LEN];
    tcp.read_exact(&mut preamble)?;
    let pattern = preamble
        .get(MAGIC.len())
        .and_then(|b| Pattern::from_byte(*b))
        .filter(|p| p.preamble() == preamble)
        .ok_or(HandshakeError::Failed("bad_preamble"))?;
    let first = read_frame(&mut tcp)?;
    let (mut hs, identity) = match pattern {
        Pattern::IkPsk2 => {
            let mut hs = builder(pattern, &preamble)?
                .local_private_key(&local.private)?
                .build_responder()?;
            read_message(&mut hs, &first).map_err(|_| HandshakeError::Failed("bad_message"))?;
            let remote: [u8; KEY_LEN] = hs
                .get_remote_static()
                .and_then(|k| k.try_into().ok())
                .ok_or(HandshakeError::Failed("no_static_key"))?;
            let (psk, identity) = peer_by_key(&remote).map_err(HandshakeError::Failed)?;
            hs.set_psk(2, &psk.0)?;
            (hs, identity)
        }
        Pattern::NnPsk0 => {
            let mut matched = None;
            // Every candidate is tried so timing does not reveal which one matched.
            for (psk, identity) in nn_candidates() {
                let mut hs = builder(pattern, &preamble)?
                    .psk(0, &psk.0)?
                    .build_responder()?;
                if read_message(&mut hs, &first).is_ok() && matched.is_none() {
                    matched = Some((hs, identity));
                }
            }
            matched.ok_or(HandshakeError::Failed("unknown_token"))?
        }
        Pattern::IkLink => return Err(HandshakeError::Failed("bad_preamble")),
    };
    let reply = framed(&write_message(&mut hs)?)?;
    tcp.write_all(&reply)?;
    tcp.flush()?;
    tcp.set_read_timeout(None)?;
    tcp.set_write_timeout(None)?;
    Ok((NoiseStream::new(tcp, hs)?, pattern, identity))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn pair() -> io::Result<(TcpStream, TcpStream)> {
        let l = TcpListener::bind("127.0.0.1:0")?;
        let a = TcpStream::connect(l.local_addr()?)?;
        Ok((a, l.accept()?.0))
    }

    /// T163 step 0: the responder can bind psk2 after reading message 1.
    #[test]
    fn snow_allows_late_psk2_binding() -> TestResult {
        let (a, b) = (StaticKey::generate()?, StaticKey::generate()?);
        let psk = derive_psk("t")?;
        let mut init = builder(Pattern::IkPsk2, b"p")?
            .local_private_key(&a.private)?
            .remote_public_key(b.public())?
            .psk(2, &psk.0)?
            .build_initiator()?;
        let mut resp = builder(Pattern::IkPsk2, b"p")?
            .local_private_key(&b.private)?
            .build_responder()?;
        read_message(&mut resp, &write_message(&mut init)?)?;
        assert_eq!(resp.get_remote_static(), Some(a.public().as_slice()));
        resp.set_psk(2, &psk.0)?;
        read_message(&mut init, &write_message(&mut resp)?)?;
        assert!(init.is_handshake_finished() && resp.is_handshake_finished());
        Ok(())
    }

    fn serve(
        sock: TcpStream,
        key: StaticKey,
        known: [u8; KEY_LEN],
        token: &str,
    ) -> std::thread::JoinHandle<Result<(NoiseStream, Pattern, &'static str), HandshakeError>> {
        let psk = derive_psk(token);
        std::thread::spawn(move || {
            let psk = psk?;
            let nn = psk.clone();
            accept(
                sock,
                &key,
                |k| (*k == known).then_some((psk, "peer")).ok_or("unknown_key"),
                || vec![(derive_psk("other").unwrap_or(nn.clone()), "x"), (nn, "y")],
            )
        })
    }

    #[test]
    fn both_patterns_carry_large_data() -> TestResult {
        let (a, b) = (StaticKey::generate()?, StaticKey::generate()?);
        for ik in [true, false] {
            let (c, s) = pair()?;
            let server = serve(s, b.clone(), *a.public(), "tok");
            let psk = derive_psk("tok")?;
            let mut client = if ik {
                connect_ik(c, &a, b.public(), &psk)?
            } else {
                connect_nn(c, &psk)?
            };
            let (mut srv, pattern, who) = server.join().map_err(|_| "panicked")??;
            assert_eq!(pattern == Pattern::IkPsk2, ik);
            assert_eq!(who, if ik { "peer" } else { "y" });
            let data: Vec<u8> = (0..200_000u32).map(|i| i.to_le_bytes()[0]).collect();
            let sent = data.clone();
            let writer = std::thread::spawn(move || client.write_all(&sent));
            let mut got = vec![0u8; data.len()];
            srv.read_exact(&mut got)?;
            writer.join().map_err(|_| "panicked")??;
            assert_eq!(got, data);
        }
        Ok(())
    }

    #[test]
    fn bad_credentials_fail() -> TestResult {
        let (a, b, other) = (
            StaticKey::generate()?,
            StaticKey::generate()?,
            StaticKey::generate()?,
        );
        let good = derive_psk("tok")?;
        let bad = derive_psk("nope")?;
        // NNpsk0 wrong token: closed without a reply.
        let (c, s) = pair()?;
        let server = serve(s, b.clone(), *a.public(), "tok");
        assert!(matches!(
            connect_nn(c, &bad),
            Err(HandshakeError::Failed("closed") | HandshakeError::Io(_))
        ));
        assert!(server.join().map_err(|_| "panicked")?.is_err());
        // IKpsk2: unknown initiator key, and the wrong responder key.
        for (local, remote) in [(&other, b.public()), (&a, other.public())] {
            let (c, s) = pair()?;
            let server = serve(s, b.clone(), *a.public(), "tok");
            assert!(connect_ik(c, local, remote, &good).is_err());
            assert!(server.join().map_err(|_| "panicked")?.is_err());
        }
        // IKpsk2 wrong token: the initiator rejects message 2.
        let (c, s) = pair()?;
        let server = serve(s, b.clone(), *a.public(), "tok");
        assert!(connect_ik(c, &a, b.public(), &bad).is_err());
        let (mut srv, _, _) = server.join().map_err(|_| "panicked")??;
        assert!(matches!(srv.read(&mut [0u8; 8]), Ok(0) | Err(_)));
        Ok(())
    }

    #[test]
    fn a_link_handshake_cannot_be_used_as_a_client_session_or_back() -> TestResult {
        let (a, b) = (StaticKey::generate()?, StaticKey::generate()?);
        let psk = derive_psk("tok")?;
        for (from, to) in [
            (Pattern::IkLink, Pattern::IkPsk2),
            (Pattern::IkPsk2, Pattern::IkLink),
        ] {
            let (sent, expected) = (from.preamble(), to.preamble());
            let mut initiator = builder(from, &sent)?
                .local_private_key(&a.private)?
                .remote_public_key(b.public())?
                .psk(2, &psk.0)?
                .build_initiator()?;
            let first = write_message(&mut initiator)?;
            let mut responder = builder(to, &expected)?
                .local_private_key(&b.private)?
                .build_responder()?;
            assert!(read_message(&mut responder, &first).is_err());
        }
        // The blocking responder does not even read a link's first message.
        let (mut c, s) = pair()?;
        let server = serve(s, b, *a.public(), "tok");
        c.write_all(&Pattern::IkLink.preamble())?;
        assert!(matches!(
            server.join().map_err(|_| "panicked")?,
            Err(HandshakeError::Failed("bad_preamble"))
        ));
        Ok(())
    }

    #[test]
    fn plaintext_peer_is_recognised() -> TestResult {
        let (c, mut s) = pair()?;
        let server = std::thread::spawn(move || -> io::Result<()> {
            let mut byte = [0u8; 1];
            while byte != *b"\n" {
                s.read_exact(&mut byte)?;
            }
            s.write_all(b"{\"tag\":\"error\"}\n")?;
            // Hold the socket open until the client is done.
            let _ = io::copy(&mut s, &mut io::sink());
            Ok(())
        });
        assert!(matches!(
            connect_nn(c, &derive_psk("t")?),
            Err(HandshakeError::Legacy)
        ));
        server.join().map_err(|_| "panicked")??;
        Ok(())
    }

    #[test]
    fn tampered_record_and_truncation_are_errors() -> TestResult {
        let psk = derive_psk("tok")?;
        let key = StaticKey::generate()?;
        let (c, s) = pair()?;
        let server = serve(s, key, [0; KEY_LEN], "tok");
        let client = connect_nn(c, &psk)?;
        let (mut srv, _, _) = server.join().map_err(|_| "panicked")??;
        let mut raw = client.socket().try_clone()?;
        raw.write_all(&[0, 20])?;
        raw.write_all(&[7; 20])?;
        let err = srv.read(&mut [0u8; 8]).err().ok_or("accepted")?;
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        Ok(())
    }

    #[test]
    fn static_key_persists_privately() -> TestResult {
        let dir = ertangle_test_support::temp_dir("ertangle-noise-key");
        let path = dir.join("state").join("noise_static.key");
        let first = StaticKey::load_or_create(&path)?;
        assert_eq!(StaticKey::load_or_create(&path)?.public(), first.public());
        assert_eq!(
            std::fs::metadata(&path)?.permissions().mode() & 0o777,
            0o600
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?;
        assert!(StaticKey::load_or_create(&path).is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        std::fs::write(&path, "short")?;
        assert!(StaticKey::load_or_create(&path).is_err());
        Ok(())
    }

    #[test]
    fn secrets_are_redacted_and_keys_round_trip() -> TestResult {
        let key = StaticKey::generate()?;
        assert_eq!(decode_public_key(&key.public_base64()), Some(*key.public()));
        assert_eq!(decode_public_key("!!"), None);
        assert_eq!(decode_public_key("AAAA"), None);
        assert_eq!(format!("{:?}", derive_psk("secret")?), "Psk(<redacted>)");
        assert!(!format!("{key:?}").contains("private"));
        assert!(derive_psk("a")? != derive_psk("b")?);
        Ok(())
    }
}
