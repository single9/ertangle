# T162: Replace manual remote token copy with PAKE-based pairing

Status: done

Priority: P3 / Scope: ertangle-daemon (server auth, xhost, xhost_spawn, config), ertangle-protocol, ertangle-tui (`:remotes`, `:xhost`), CLI (`src/cmd/xhost.rs`), Web UI (code display only) / Depends on: T157, T161

## Problem

Adding a remote host requires copying the receiver's `remote.token` (`<state>/remote.token`) to the sender (`:remotes <name> <host:port> [token]`). T161 adds a pairing code, but only as a human confirmation over a connection already authenticated with that token.

## Evidence

- `crates/ertangle-daemon/src/paths.rs` `default_token_path` (`remote.token`); `config.rs` `write_remote_token_file`.
- `crates/ertangle-daemon/src/server.rs:86-124`: an unauthenticated connection may only send `Hello { token }`; `authenticate_hello` returns `SharedToken`, `PeerToken(host)` (T157, relay-only) or `Rejected` (with `AUTH_FAIL_DELAY`).
- T157 per-host keys: `[cross_host.peers.<host>]` (`token` / `token_file` / `token_env`, `revoked`), and `[remotes.<name>]` token fields on the sender (`config.rs` ~L435, ~L561).
- T161 pairing: `xhost_spawn.rs` pair state (6-digit CSPRNG code, 60s TTL, audits `pair_*`, session-less `xhost-pair` notice), trusted-hosts file, `Request::XHostPair` / `XHostPairRelay`.
- TUI `:remotes` (`crates/ertangle-tui/src/commands.rs`, `remotes.rs`); CLI `src/cmd/xhost.rs`.
- The transport is plain TCP: the token is sent in clear in every `Hello`. Out of scope here (see T163).

## Analysis / decisions

- **A 6-digit code is not a shared secret by itself.** Used directly, a captured exchange could be brute-forced offline. A PAKE makes every guess an online attempt.
- **Crate: `spake2`** (RustCrypto/PAKEs, symmetric/asymmetric roles A/B over Ed25519). Rejected: `opaque-ke` (audited, but an aPAKE for client registration/login; too heavy for peer pairing); CPace crates (fewer maintainers). Verify the current version, maintenance and audit status before adding it, and record the result in this ticket. Add `hkdf` and `hmac` (`sha2`, `rand` already in the tree).
- **Flow (A initiates, B shows the code, the user types it on A — same UX as T161).**
  1. A runs `:remotes <name> <host:port>` without a token, or `ertangle xhost pair <host:port>` for an unknown address. A connects and sends an **unauthenticated** `PairInit` (the only request besides `Hello` allowed before authentication).
  2. B generates a 6-digit code and shows it like T161 (session-less `xhost-pair` notice; TUI and Web UI).
  3. The user enters the code on A. Both sides run SPAKE2 with the code as the password (identities = both host names), then exchange HMAC key-confirmation tags (SPAKE2 itself does not confirm keys).
  4. On success, both derive a per-pair token with HKDF (`info` binds both host names). B writes `[cross_host.peers.<A>] token_file` (0600) and records A as paired (T161 trust). A writes `[remotes.<B>] addr + token_file`. Tokens never go into the config text.
  5. Later connections use the existing T157 `Hello` path unchanged.
- **Limits.** One failed attempt invalidates the code (stricter than T161's 3, since each run is a full PAKE). 60s TTL. B allows one pending unauthenticated pairing at a time, rate-limits per source IP, applies `AUTH_FAIL_DELAY` on failure, and audits `pair_init`, `pair_ok`, `pair_failed`, `pair_expired`, `pair_rate_limited`. `[cross_host].allow_unauthenticated_pairing` (default `true` when a listen address is configured) disables the `PairInit` path entirely.
- **Atomicity.** Nothing is written on either side unless key confirmation succeeds on both. If A fails to persist after B persisted, A reports it and the user can revoke on B; test this path.
- **Coexistence.** Existing token-only peers and the shared `remote.token` keep working; no forced migration. Re-pairing an existing host replaces its per-host token. Deprecating the shared token is a later decision.
- **Not done here:** encrypting the transport or removing the clear-text token from `Hello` (T163).

- **`spake2` check (2026-12-11):** use `0.4.0` (latest stable; `0.5.0-pre.0` is a prerelease on release-candidate dependencies). Maintained (RustCrypto/PAKEs, `spake2` commits through 2026-11); no RustSec advisory found (no `crates/spake2` entry in `advisory-db`; `cargo audit` not installed). Upstream states it has **never had an independent security audit**.
- **Wire format as built:** the code is unknown to A when it sends `PairInit`, so A's SPAKE2 message travels in `PairConfirm`: `PairInit { origin_host }` -> `PairChallenge { pair_id, host_name, spake_msg, expires_in_secs }` -> `PairConfirm { pair_id, spake_msg, confirm_tag }` -> `PairResult`. The local request is `XHostPair { addr }` and reuses the T161 code entry.
- **Per-pair tokens are relay-only (T157).** A paired `[remotes.<name>]` entry serves cross-host messaging, spawn and transfer; whether it can also drive the host from the TUI is decided by `[cross_host].pair_full_control` (T164, default on), and `auto_connect` follows that grant.
- **Other choices:** a revoked peer cannot re-pair until the user lifts the revocation; B persists before A has verified B's tag (two messages cannot make both writes atomic).

## Implementation

1. Protocol (additive, `serde(default)`): `Request::PairInit { origin_host, spake_msg }`, `Request::PairConfirm { pair_id, confirm_tag }` and matching frames (`PairChallenge { pair_id, spake_msg, expires_in_secs }`, `PairResult { ok, confirm_tag?, message? }`). Roundtrip and backward-compat tests.
2. Daemon B: allow `PairInit`/`PairConfirm` before authentication on the pre-auth branch of `server.rs` only; everything else stays rejected. Pair state reuses T161's (code, TTL, audits); add per-IP rate limiting and the single-pending rule. Persist the per-host token file and peer entry via `Config::edit_cross_host_table`.
3. Daemon A: `Request::XHostPair` gains an address-based mode for hosts not yet in `[remotes]` (or a new local request); it drives the PAKE over a fresh connection, asks for the code via the T161 session-less custom question (or returns a frame for CLI stdin), and persists `[remotes.<name>]` on success.
4. CLI: `ertangle xhost pair <name> <host:port>`; TUI: `:remotes <name> <host:port>` without a token starts pairing; Web UI: no new UI beyond T161's code notice.
5. i18n: `make i18n-extract`, fill `locales/en.po`.

## Acceptance criteria

- With the correct code both sides derive the same token, persist it, and the next connection authenticates through T157 as that host; B lists A as paired.
- A wrong code fails, invalidates the code, and writes nothing on either side. Expiry, the single-pending rule and per-IP rate limiting are tested and audited.
- A tampered SPAKE message or confirmation tag fails without persisting.
- Unauthenticated connections can still send nothing except `Hello`, `PairInit`, `PairConfirm`; `PairInit` is rejected when `allow_unauthenticated_pairing = false`.
- Existing shared-token and T157 token peers keep working (tests).
- `make pre-commit` and `cargo test` for the touched crates pass.
