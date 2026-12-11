# T162: Replace manual remote token copy with PAKE-based pairing

Status: needs-triage

Priority: P3 / Scope: ertangle-daemon (remote auth, xhost keys), ertangle-tui (`:remotes`), Web UI / Depends on: T157, T161

## Problem

Adding a remote host requires copying the receiver's `remote.token` (`<state>/remote.token`) to the sender (`:remotes <name> <host:port> [token]`). T161 adds a pairing code, but only as a human confirmation over a connection already authenticated with that token.

## Evidence

- `crates/ertangle-daemon/src/paths.rs` `default_token_path` (`remote.token`).
- T157 per-host keys (`[cross_host.peers.<host>]`).
- TUI `:remotes` command (`crates/ertangle-tui/src/commands.rs`, `remotes.rs`).

## Analysis / decisions

- A 6-digit code cannot be used directly as a shared secret over the network: a captured exchange could be brute-forced offline. Use a PAKE (e.g. SPAKE2 or CPace from a maintained crate) so that each guess needs an online attempt. Combine it with T161's attempt limit and expiry.
- On success, derive or exchange the T157 per-host keys, so no token is ever copied by hand.
- Not confirmed: crate choice and audit status, and how this interacts with existing token-only peers (migration and coexistence).

## Implementation

To be specified after triage: crate selection, protocol messages, migration path for existing tokens, TUI/Web entry points.

## Acceptance criteria

To be defined after triage.
