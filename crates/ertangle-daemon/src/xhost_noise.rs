//! Daemon side of Noise remote connections (T163): static key, inbound handshake, identity,
//! key pinning and the matching audit records.

use std::io;
use std::sync::Arc;

use ertangle_protocol::Frame;

use crate::config::{Config, CrossHostCfg, RemoteHostCfg};
use crate::noise::{self, decode_public_key, derive_psk, HandshakeError, Pattern, StaticKey};
use crate::server::AUTH_FAIL_DELAY;
use crate::xhost::{audit_entry, clip_reason};
use crate::xhost_pool::LinkAuth;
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
    pattern: Pattern,
}

type Lookup = Result<(noise::Psk, Identity), &'static str>;

/// The paired host pinned to `key`, with the PSK its IKpsk2 handshake must use.
fn peer_by_key(cfg: &CrossHostCfg, key: &[u8; 32]) -> Lookup {
    let (host, peer) = cfg
        .peers
        .iter()
        .find(|(_, p)| p.public_key.as_deref().and_then(decode_public_key).as_ref() == Some(key))
        .ok_or("unknown_key")?;
    if peer.revoked {
        return Err("revoked");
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

    /// Classifies an inbound TCP connection: Noise is handshaken and wrapped, `{` is passed
    /// through as legacy plaintext, and anything else is closed (`None`).
    pub(crate) fn accept_transport(
        &self,
        stream: ConnStream,
    ) -> io::Result<Option<(ConnStream, Option<Session>)>> {
        let ConnStream::Tcp(tcp) = stream else {
            return Ok(Some((stream, None)));
        };
        let mut first = [0u8; 1];
        if tcp.peek(&mut first)? == 0 {
            return Ok(None);
        }
        if first == *b"{" {
            return Ok(Some((ConnStream::Tcp(tcp), None)));
        }
        if Some(first[0]) != noise::MAGIC.first().copied() {
            self.audit_noise_failure("unknown_protocol");
            return Ok(None);
        }
        let key = self.noise_key()?;
        let cfg = self.xhost_config().cross_host;
        let accepted = noise::accept(
            tcp,
            &key,
            |remote| peer_by_key(&cfg, remote),
            || nn_candidates(self.auth_token()),
        );
        match accepted {
            Ok((stream, pattern, identity)) => Ok(Some((
                ConnStream::Noise(stream),
                Some(Session { identity, pattern }),
            ))),
            Err(e) => {
                self.audit_noise_failure(match e {
                    HandshakeError::Failed(reason) => reason,
                    HandshakeError::Io(_) | HandshakeError::Legacy => "io",
                });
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
            Identity::Peer(host) => match self.xhost_config().cross_host.peers.get(host) {
                Some(p) if p.revoked => AuthResult::Rejected {
                    revoked_host: Some(host.clone()),
                },
                Some(p) if p.resolve_token().is_some() => AuthResult::Peer { host: host.clone() },
                _ => rejected,
            },
        }
    }

    fn audit_transport_op(&self, op: &str, result: &str, host: &str, detail: &str) {
        self.audit(audit_entry(op, result, &clip_reason(host), "", detail));
    }

    pub(crate) fn audit_noise_failure(&self, reason: &str) {
        let mut entry = audit_entry("noise_failed", "rejected", "", "", "");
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
    pub(crate) fn link_auth(self: &Arc<Self>, remote: &RemoteHostCfg) -> LinkAuth {
        LinkAuth {
            token: remote.resolve_token(),
            remote_key: std::sync::Mutex::new(
                remote.public_key.as_deref().and_then(decode_public_key),
            ),
            local_key: self
                .noise_key()
                .inspect_err(|e| tracing::warn!("無法讀取 Noise 金鑰：{e}"))
                .ok(),
            on_request: remote
                .public_key
                .as_deref()
                .and_then(decode_public_key)
                .map(|key| self.reverse_handler(key)),
        }
    }
}
