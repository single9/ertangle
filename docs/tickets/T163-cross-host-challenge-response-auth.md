# T163: Encrypt remote connections with Noise (IKpsk2 for paired hosts, NNpsk0 for shared token)

Status: done

Priority: P1 / Scope: ertangle-daemon (server accept path, client/xhost_pool connect path, xhost_pake, config, paths), ertangle-protocol (pairing messages), ertangle-tui / CLI (remote connect path only), docs / Depends on: T157, T162, T164, T165

## Problem

Remote and cross-host connections are plain TCP. `Hello { token }` carries the shared or per-host token in clear on every connection (`crates/ertangle-daemon/src/server.rs` pre-auth branch), and all traffic after it is readable and modifiable on the path. Since T164 a paired host gets full control by default, so one sniffed token gives full control of the receiver.

## Evidence

- `crates/ertangle-daemon/src/server.rs`: TCP accept, pre-auth `Hello` / `PairInit` / `PairConfirm`, relay gate, line size limit, T156 binary chunk frames.
- `crates/ertangle-daemon/src/lib.rs` `authenticate_hello` -> `AuthResult::{SharedToken, PeerToken { host, full_control }, Rejected}`.
- Connect side: `crates/ertangle-daemon/src/xhost_pool.rs` (relay connections), `crates/ertangle-daemon/src/client.rs` and the TUI remote host connect path (`crates/ertangle-tui/src/remotes.rs` / host router).
- T162 pairing: `crates/ertangle-daemon/src/xhost_pake.rs` (SPAKE2, HKDF `derive_keys`, HMAC `confirm_tag`), per-host token files.
- T165 peer records: `[cross_host.peers.<host>]` (`trusted`, `paired_at`, `source`, `full_control`, `revoked`).
- Reference design (same author, different project): `/mnt/62280D6C280D4091/Development/erbridge/crates/erbridge-core/src/noise.rs` — `Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s` with `snow` 0.10, `Psk` newtype (redacted `Debug`, constant-time `Eq`), `derive_psk`, length-prefixed frames, `accept_any` trial decryption, no "token rejected" oracle. It is tokio-async; ertangle's daemon is thread + blocking I/O. Borrow the design, do not depend on erbridge.

## Analysis / decisions

- **Library: `snow`** (pure-Rust default resolver; no `ring-accelerated` for now). Verify the current version, maintenance and audit status before coding and record the finding here. Stop and report if there is an open advisory.
- **Host static key.** Each daemon generates an X25519 static keypair on first use, stored at `<state>/noise_static.key` (0600; reuse the token-file permission helpers). The public key is shown by `ertangle xhost status`.
- **Paired hosts: `Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s`** (WireGuard model). The initiator knows the responder's pinned static key; the responder learns the initiator's static key from message 1, looks up the peer by public key, then sets that peer's PSK (derived from its T162 per-host token) before writing message 2. Both the private key and the token are required. Unknown or revoked public key → close without a reply. First verify that `snow` 0.10 allows setting the psk2 PSK after `read_message` of message 1 on the responder; if not, fall back to `Noise_IK` and record why.
- **Shared-token clients: `Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s`**, PSK = HKDF(token). The responder tries the shared token and every non-revoked per-host token (erbridge `accept_any`), which also identifies the peer exactly as `authenticate_hello` does today. A wrong token closes the connection with no reply (no oracle); keep `AUTH_FAIL_DELAY` before closing.
- **Pinned peers must use IKpsk2 (review change).** Once a peer's static key is pinned, its per-host token is no longer accepted over NNpsk0, so a stolen token alone cannot connect (or reach the key exchange). A peer that lost its key must pair again.
- **After the handshake** the existing protocol runs unchanged inside the encrypted stream: `Hello` is still sent (its token field is ignored/empty on Noise connections; identity comes from the handshake), relay gate, line limit and T156 binary frames are unaffected. Implement a sync `NoiseStream` (`Read` + `Write`) with length-prefixed records (max 65535 bytes ciphertext, 65519 plaintext), splitting large writes.
- **Wire detection.** A Noise connection starts with a fixed 8-byte magic (`ERTNOISE`) followed by one byte selecting the pattern (`1` = IKpsk2, `2` = NNpsk0). Legacy plaintext connections start with `{`. Anything else is closed.
- **Key pinning at pairing (T162 extension).** `PairChallenge` carries B's static public key and `PairConfirm` carries A's; both keys are included in the HMAC confirmation transcript so they cannot be swapped. On success B stores `[cross_host.peers.<A>].public_key` and A stores `[remotes.<B>].public_key` (base64). Additive protocol fields with `serde(default)`.
- **Upgrading peers paired before T163.** When a peer token connects over NNpsk0 and either side has no pinned key for the other, the two daemons exchange static public keys inside the encrypted, token-authenticated stream (new additive request/frame) and pin them; the next connection uses IKpsk2. No re-pairing needed.
- **Connect-side choice.** Use IKpsk2 when the remote's public key and a per-host token are known; otherwise NNpsk0 with the configured token; plaintext only when `[remote].require_encryption = false` and the remote does not speak Noise (legacy fallback, logged and audited as `plaintext_fallback`). The default of `require_encryption` is `true` since 2026-12-11 (user decision), so the fallback is opt-in.
- **`[remote].require_encryption`** (server and client): default `false` in this ticket so mixed versions keep working; when `true`, plaintext connections are refused on both sides. Changing the default to `true` is a later decision. (Changed to default `true` on 2026-12-11, user decision.) Expose it in `ertangle xhost status`, the CLI (`xhost encryption require|allow`) and the settings Cross-host section.
- **Unix socket** (local clients) stays unencrypted.
- **Audits:** `noise_ok` (pattern, host), `noise_failed` (reason, no token detail), `plaintext_fallback`, `key_pinned`.

- **Finding (2026-12-11): `snow` 0.10.3** is the latest release; the upstream repository is active (last push 2026-12-09, not archived). RustSec lists two advisories, both patched below this version: RUSTSEC-2024-0011 (`>= 0.9.5`) and RUSTSEC-2026-0626 (`>= 0.10.2`). No open advisory.
- **Finding: late psk2 binding works.** The responder can call `HandshakeState::set_psk(2, ..)` after reading IKpsk2 message 1 and `get_remote_static()` (test `noise::tests::snow_allows_late_psk2_binding`), so IKpsk2 is used; no Noise_IK fallback.

### Implementation notes

- The preamble is `ERTNOISE`, the pattern byte and a newline. A daemon without Noise then answers with a plaintext JSON error, which is the only trigger for the plaintext fallback; a silent close (bad token) never falls back, so a token is not resent in plaintext. The initiator regenerates message 1 until it holds no newline byte so the legacy reply is not lost to a connection reset. A host with a pinned key never falls back.
- With IKpsk2 a wrong token cannot be detected before message 2 is sent (inherent in the pattern). The initiator rejects it and the responder audits `noise_failed` / `unconfirmed`; nothing is authenticated before the first transport record decrypts. Unknown, revoked or swapped keys and NNpsk0 token mismatches get no reply.
- With `require_encryption = true`, `PairInit` / `PairConfirm` are still accepted in plaintext: pairing is a PAKE and neither side has a key yet.
- A pinned peer key is never replaced by the NNpsk0 key exchange; re-pairing is required after a host changes its key.
- A pinned peer's token is also refused on a plaintext `Hello` (when `require_encryption = false`), so the key requirement cannot be bypassed by downgrading.

## Implementation

1. `noise` module in ertangle-daemon: static key load/generate, `Psk` newtype + `derive_psk`, sync `NoiseStream`, `connect_ik`, `connect_nn`, `accept` (magic + pattern dispatch, IK lookup by public key, NN trial decryption).
2. Server accept path: detect magic vs `{`, wrap the stream, feed identity into the existing auth state instead of `Hello.token`; enforce `require_encryption`.
3. Connect paths (xhost_pool relays, daemon client, TUI remote hosts): choose pattern as above.
4. Pairing: carry and pin static keys (protocol additive, transcript includes keys); upgrade exchange for pre-T163 peers.
5. Config/CLI/TUI: `public_key` fields, `require_encryption`, status output, settings item.
6. Docs: `docs/CONFIG.zh-TW.md` (security section: what is and is not protected; local socket unencrypted). i18n: `make i18n-extract`, fill `locales/en.po`.

## Acceptance criteria

- IKpsk2 between two paired daemons: relay messages, spawn, fetch and a T156 binary bundle transfer work end-to-end through the encrypted stream (existing xhost test helpers over TCP).
- A wrong token, an unknown or revoked public key, or a swapped key fails the handshake with no reply and is audited; the peer is not authenticated.
- NNpsk0 with the shared token and with a per-host token authenticates as `SharedToken` / `PeerToken` respectively (full_control respected).
- Pairing pins both public keys; tampering with a key in transit fails confirmation. A pre-T163 peer upgrades to IKpsk2 after one NNpsk0 connection.
- Plaintext legacy clients work when `require_encryption = false` and are refused when `true` (both sides tested).
- A captured byte stream of an encrypted connection does not contain the token or any JSON request text (test).
- `make pre-commit` and `cargo test` for the touched crates pass.
