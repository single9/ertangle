//! Daemon side of Noise remote connections (T163): static key, inbound handshake, identity,
//! key pinning and the matching audit records.

use std::io;
use std::net::TcpStream;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use std::collections::BTreeMap;

use crate::async_net::{Incoming, LinkHandle, NetRuntime, Timing};
use crate::config::HostCfg;
use crate::noise::{self, decode_public_key, derive_psk, HandshakeError, Pattern, StaticKey};
use crate::server::AUTH_FAIL_DELAY;
use crate::xhost::{audit_entry, clip_reason};
use crate::xhost_link::LinkAuth;
use crate::{lock, AuthResult, ClientTx, ConnStream, Shared};

/// Who the handshake showed the other side to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Identity {
    /// Holds the shared token.
    Shared,
    /// Holds the pairing token and the pinned key of this paired host (IKpsk2).
    Peer(String),
}

/// An inbound Noise connection.
pub(crate) struct Session {
    pub(crate) identity: Identity,
    pub(crate) pattern: Pattern,
}

/// What an accepted TCP or Unix connection turned out to be.
pub(crate) enum Accepted {
    /// One line-protocol connection.
    Conn(ConnStream, Option<Session>),
    /// A paired host's link; each of its streams is served like a connection.
    Link(InboundLink),
}

/// A link a paired host opened to us. Dropping `link` closes it.
pub(crate) struct InboundLink {
    pub(crate) link: LinkHandle,
    pub(crate) incoming: Incoming,
    pub(crate) identity: Identity,
}

/// Whether the unread bytes of `tcp` start with a link preamble. Stops at the first byte that
/// differs, so anything else is left to the blocking handshake.
fn is_link_preamble(tcp: &TcpStream) -> io::Result<bool> {
    let want = Pattern::IkLink.preamble();
    let marker = want.get(..=noise::MAGIC.len()).unwrap_or_default();
    let mut buf = vec![0u8; marker.len()];
    let deadline = Instant::now() + noise::HANDSHAKE_TIMEOUT;
    tcp.set_read_timeout(Some(noise::HANDSHAKE_TIMEOUT))?;
    let found = loop {
        let n = tcp.peek(&mut buf)?;
        let seen = buf.get(..n).unwrap_or_default();
        if n == 0 || !marker.starts_with(seen) {
            break false;
        }
        if n == marker.len() {
            break true;
        }
        if Instant::now() >= deadline {
            break false;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    tcp.set_read_timeout(None)?;
    Ok(found)
}

/// How long repeats of one failure of a known host are left out of the audit log.
const FAILURE_AUDIT_INTERVAL: Duration = Duration::from_secs(3600);

type Lookup = Result<(noise::Psk, Identity), &'static str>;

/// The paired host pinned to `key`, with the PSK its IKpsk2 handshake must use. `known` is set
/// to the host's name even when it is refused.
fn peer_by_key(
    hosts: &BTreeMap<String, HostCfg>,
    key: &[u8; 32],
    known: &OnceLock<String>,
) -> Lookup {
    let (host, peer) = hosts
        .iter()
        .find(|(_, p)| p.public_key.as_deref().and_then(decode_public_key).as_ref() == Some(key))
        .ok_or("unknown_key")?;
    known.get_or_init(|| host.clone());
    if !peer.enabled {
        return Err("disabled");
    }
    let token = peer.resolve_token().ok_or("no_token")?;
    let psk = derive_psk(&token).map_err(|_| "kdf")?;
    Ok((psk, Identity::Peer(host.clone())))
}

/// The token that may open an NNpsk0 connection: the shared one, for TUI and Web clients. A
/// paired host never uses it; it proves its pinned key over IKpsk2.
fn nn_candidates(shared_token: Option<String>) -> Vec<(noise::Psk, Identity)> {
    shared_token
        .and_then(|t| Some((derive_psk(&t).ok()?, Identity::Shared)))
        .into_iter()
        .collect()
}

impl Shared {
    /// This daemon's static key, loaded (or created) on first use.
    pub(crate) fn noise_key(&self) -> io::Result<Arc<StaticKey>> {
        let mut rt = lock(&self.xhost);
        if let Some(key) = &rt.noise_key {
            return Ok(Arc::clone(key));
        }
        // Unit tests must not touch the real state directory.
        let key = if cfg!(test) {
            StaticKey::generate()?
        } else {
            StaticKey::load_or_create(&crate::noise_key_path())?
        };
        let key = Arc::new(key);
        rt.noise_key = Some(Arc::clone(&key));
        Ok(key)
    }

    /// The runtime of the host links, started on first use.
    pub(crate) fn net_runtime(&self) -> io::Result<Arc<NetRuntime>> {
        let mut rt = lock(&self.xhost);
        if let Some(net) = &rt.net {
            return Ok(Arc::clone(net));
        }
        // One worker is as fast as two for a transfer (T189 phase 0).
        let net = Arc::new(NetRuntime::start(1)?);
        rt.net = Some(Arc::clone(&net));
        Ok(net)
    }

    /// Classifies an inbound TCP connection: Noise is handshaken and wrapped, `{` is passed
    /// through as legacy plaintext, and anything else is closed (`None`).
    pub(crate) fn accept_transport(&self, stream: ConnStream) -> io::Result<Option<Accepted>> {
        let ConnStream::Tcp(tcp) = stream else {
            return Ok(Some(Accepted::Conn(stream, None)));
        };
        let mut first = [0u8; 1];
        if tcp.peek(&mut first)? == 0 {
            return Ok(None);
        }
        if first == *b"{" {
            return Ok(Some(Accepted::Conn(ConnStream::Tcp(tcp), None)));
        }
        if Some(first[0]) != noise::MAGIC.first().copied() {
            self.audit_noise_failure("unknown_protocol", None);
            return Ok(None);
        }
        let key = self.noise_key()?;
        let hosts = self.xhost_config().hosts;
        let known = OnceLock::new();
        let lookup = |remote: &[u8; 32]| peer_by_key(&hosts, remote, &known);
        let accepted = if is_link_preamble(&tcp)? {
            self.net_runtime()?
                .accept(tcp, &key, lookup, Timing::default())
                .map(|(link, incoming, identity)| {
                    Accepted::Link(InboundLink {
                        link,
                        incoming,
                        identity,
                    })
                })
        } else {
            noise::accept(tcp, &key, lookup, || nn_candidates(self.auth_token())).map(
                |(stream, pattern, identity)| {
                    Accepted::Conn(
                        ConnStream::Noise(stream),
                        Some(Session { identity, pattern }),
                    )
                },
            )
        };
        match accepted {
            Ok(accepted) => Ok(Some(accepted)),
            Err(e) => {
                let reason = match e {
                    HandshakeError::Failed(reason) => reason,
                    HandshakeError::Io(_) | HandshakeError::Legacy => "io",
                };
                self.audit_noise_failure(reason, known.get().map(String::as_str));
                // Same delay as a rejected token; nothing is sent.
                std::thread::sleep(AUTH_FAIL_DELAY);
                Ok(None)
            }
        }
    }

    /// The access `identity` currently has; revocation and grants are read fresh.
    pub(crate) fn authenticate_noise(&self, identity: &Identity) -> AuthResult {
        let rejected = AuthResult::Rejected { revoked_host: None };
        match identity {
            Identity::Shared if self.auth_token().is_some() => AuthResult::SharedToken,
            Identity::Shared => rejected,
            Identity::Peer(host) => match self.xhost_config().hosts.get(host) {
                Some(p) if !p.enabled => AuthResult::Rejected {
                    revoked_host: Some(host.clone()),
                },
                Some(p) if p.resolve_token().is_some() => AuthResult::Peer { host: host.clone() },
                _ => rejected,
            },
        }
    }

    pub(crate) fn audit_transport_op(&self, op: &str, result: &str, host: &str, detail: &str) {
        self.audit(audit_entry(op, result, &clip_reason(host), "", detail));
    }

    /// Audits a refused connection. A known `host` keeps retrying by itself, so the same
    /// failure is recorded once per [`FAILURE_AUDIT_INTERVAL`].
    pub(crate) fn audit_noise_failure(&self, reason: &'static str, host: Option<&str>) {
        if let Some(host) = host {
            let now = Instant::now();
            let mut rt = lock(&self.xhost);
            let last = rt.noise_failures.get(&(host.to_string(), reason));
            if last.is_some_and(|at| now.duration_since(*at) < FAILURE_AUDIT_INTERVAL) {
                return;
            }
            rt.noise_failures.insert((host.to_string(), reason), now);
        }
        let host = clip_reason(host.unwrap_or_default());
        let mut entry = audit_entry("noise_failed", "rejected", &host, "", "");
        entry.reason = Some(reason.to_string());
        self.audit(entry);
    }

    /// Records how an authenticated remote connection is protected.
    pub(crate) fn audit_transport(&self, reply: &ClientTx, session: Option<&Session>) {
        let host = reply.peer_host().unwrap_or_default();
        if let Some(s) = session {
            self.audit_transport_op("noise_ok", "ok", &host, s.pattern.name());
        }
    }

    /// Credentials for the pooled outbound link to `host`.
    pub(crate) fn link_auth(self: &Arc<Self>, remote: &HostCfg) -> LinkAuth {
        LinkAuth {
            token: remote.resolve_token(),
            remote_key: remote.public_key.as_deref().and_then(decode_public_key),
            net: self
                .net_runtime()
                .inspect_err(|e| tracing::warn!("無法啟動網路執行緒：{e}"))
                .ok(),
            local_key: self
                .noise_key()
                .inspect_err(|e| tracing::warn!("無法讀取 Noise 金鑰：{e}"))
                .ok(),
            on_stream: remote
                .public_key
                .as_deref()
                .and_then(decode_public_key)
                .map(|key| self.reverse_handler(key)),
        }
    }
}
