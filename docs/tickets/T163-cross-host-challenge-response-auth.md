# T163: Stop sending remote tokens in clear text (challenge-response Hello)

Status: needs-triage

Priority: P2 / Scope: ertangle-daemon (server auth, xhost_pool, client), ertangle-protocol / Depends on: T157, T162

## Problem

Cross-host and remote connections are plain TCP, and `Hello { token }` carries the shared or per-host token in clear on every connection (`crates/ertangle-daemon/src/server.rs:86`). Anyone who can sniff the network once can impersonate that host until the token is rotated. T162 removes the manual token copy, but the token it derives is still sent this way.

## Analysis / decisions

- Option A: challenge-response `Hello`. The server sends a nonce; the client answers `HMAC(token, nonce || host names)`. The token never crosses the wire. Message contents stay readable and modifiable on the path, so this fixes impersonation but not confidentiality or integrity.
- Option B: TLS (`rustls`) with pinned self-signed keys exchanged during T162 pairing. Fixes confidentiality and integrity, but adds a TLS dependency and changes the binary frame path (T156).
- Not confirmed: whether to do A first and B later, and how to keep old peers (that only send the token) working during the transition.

## Implementation

To be specified after triage.

## Acceptance criteria

To be defined after triage.
