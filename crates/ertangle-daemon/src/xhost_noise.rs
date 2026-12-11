//! Daemon side of Noise remote connections (T163): static key, inbound handshake, identity,
//! key pinning and the matching audit records.

use std::io;
use std::sync::Arc;

use ertangle_protocol::Frame;

use crate::config::{Config, CrossHostCfg, RemoteHostCfg};
use crate::noise::{self, decode_public_key, derive_psk, HandshakeError, Pattern, StaticKey};
use crate::server::AUTH_FAIL_DELAY;
use crate::xhost::{audit_entry, clip_reason};
use crate::xhost_pool::{LinkAuth, LinkEvent, OnLinkEvent};
use crate::{lock, AuthResult, ClientTx, ConnStream, Shared};

/// Who the handshake showed the other side to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Identity {
    /// Holds the shared token.
    Shared,
    /// Holds the per-host token (and, on IKpsk2, the pinned key) of this paired host.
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

/// Every token that may open an NNpsk0 connection; per-host ones first, as for `Hello`.
///
/// A peer whose static key is pinned must use IKpsk2: accepting its token alone over NNpsk0
/// would let a stolen token bypass the key, defeating the second factor.
fn nn_candidates(cfg: &CrossHostCfg, shared_token: Option<String>) -> Vec<(noise::Psk, Identity)> {
    cfg.peers
        .iter()
        .filter(|(_, p)| !p.revoked && p.public_key.is_none())
        .filter_map(|(host, p)| Some((p.resolve_token()?, Identity::Peer(host.clone()))))
        .chain(shared_token.map(|t| (t, Identity::Shared)))
        .filter_map(|(token, id)| Some((derive_psk(&token).ok()?, id)))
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
            || nn_candidates(&cfg, self.auth_token()),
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
                Some(p) if p.resolve_token().is_some() => AuthResult::PeerToken {
                    host: host.clone(),
                    full_control: p.full_control,
                },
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
    pub(crate) fn audit_transport(
        &self,
        reply: &ClientTx,
        session: Option<&Session>,
        plaintext: bool,
    ) {
        let host = reply.peer_host().unwrap_or_default();
        match session {
            Some(s) => self.audit_transport_op("noise_ok", "ok", &host, s.pattern.name()),
            None if plaintext => {
                self.audit_transport_op("plaintext_fallback", "ok", &host, "inbound");
            }
            None => {}
        }
    }

    /// Pins the key a paired host offered on its authenticated connection and answers with ours.
    /// A different key already pinned is never replaced: a stolen token must not repin.
    pub(crate) fn handle_key_exchange(
        &self,
        reply: &ClientTx,
        session: Option<&Session>,
        offered: &str,
    ) {
        let answer = match session.map(|s| &s.identity) {
            Some(Identity::Peer(host)) => self.pin_peer_key(host, offered),
            _ => None,
        };
        let _ = reply.send(Frame::XHostKeyExchange { public_key: answer });
    }

    fn pin_peer_key(&self, host: &str, offered: &str) -> Option<String> {
        let offered_key = decode_public_key(offered)?;
        let own = self.noise_key().ok()?.public_base64();
        let pinned = self
            .xhost_config()
            .cross_host
            .peers
            .get(host)
            .and_then(|p| p.public_key.clone());
        if let Some(pinned) = pinned {
            if decode_public_key(&pinned) == Some(offered_key) {
                return Some(own);
            }
            self.audit_noise_failure("key_mismatch");
            return None;
        }
        if let Err(e) =
            Config::set_cross_host_peer_public_key(&self.xhost_config_path(), host, offered)
        {
            tracing::warn!("無法釘選主機金鑰：{e}");
            return None;
        }
        if let Some(cfg) = lock(&self.xhost).cfg_override.as_mut() {
            if let Some(peer) = cfg.cross_host.peers.get_mut(host) {
                peer.public_key = Some(offered.to_string());
            }
        }
        self.audit_transport_op("key_pinned", "ok", host, "inbound");
        Some(own)
    }

    /// Credentials for the pooled outbound link to `host`.
    pub(crate) fn link_auth(self: &Arc<Self>, host: &str, remote: &RemoteHostCfg) -> LinkAuth {
        let weak = Arc::downgrade(self);
        let name = host.to_string();
        let on_event: OnLinkEvent = Arc::new(move |event| {
            let Some(shared) = weak.upgrade() else { return };
            match event {
                LinkEvent::PlaintextFallback => {
                    shared.audit_transport_op("plaintext_fallback", "ok", &name, "outbound");
                }
                LinkEvent::KeyLearned(key) => shared.pin_remote_key(&name, &key),
            }
        });
        LinkAuth {
            token: remote.resolve_token(),
            remote_key: std::sync::Mutex::new(
                remote.public_key.as_deref().and_then(decode_public_key),
            ),
            local_key: self
                .noise_key()
                .inspect_err(|e| tracing::warn!("無法讀取 Noise 金鑰：{e}"))
                .ok(),
            require_encryption: self.xhost_config().remote.require_encryption,
            on_event: Some(on_event),
            on_request: remote
                .public_key
                .as_deref()
                .and_then(decode_public_key)
                .map(|key| self.reverse_handler(key)),
        }
    }

    fn pin_remote_key(&self, host: &str, key: &str) {
        match Config::set_remote_public_key(&self.xhost_config_path(), host, key) {
            Ok(found) => {
                if let Some(cfg) = lock(&self.xhost).cfg_override.as_mut() {
                    if let Some(remote) = cfg.remotes.get_mut(host) {
                        remote.public_key = Some(key.to_string());
                    }
                }
                if found {
                    self.audit_transport_op("key_pinned", "ok", host, "outbound");
                }
            }
            Err(e) => tracing::warn!("無法釘選主機金鑰：{e}"),
        }
    }
}
