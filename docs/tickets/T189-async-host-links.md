# T189: Host links on the async transport

Status: ready-for-agent

Priority: P1 / Scope: host-to-host links only (daemon) / Depends on: T188

## Decision

Host-to-host links move to `async_net` (tokio, the T188 v2 prototype). The daemon core and the client side (Unix socket, remote TUI / Web over `NNpsk0`) stay synchronous: one thread per client connection, no pool, no reconnect, nothing to consolidate there. Tokio is the chosen runtime; no alternative runtime is evaluated.

The reason is design, not footprint: T182 needs multiplexed streams with flow control, the blocking link has none, and the prototype has them with tests. Like for like (no mux) the async transport measured 117% of the blocking one; the runtime costs about +0.8 MB RSS, +2 threads and +528 KB of binary per daemon.

## Target shape

The mux sits under `ConnStream`. A host link is one `IKpsk2` connection carrying streams that either end may open. Everything above it keeps reading and writing a blocking stream:

- `ConnStream::Mux` wraps a `StreamHandle` (`Read` / `Write`, read timeout, shutdown).
- An inbound stream is served by `handle_conn` on its own thread, with the link's `Session` identity. Authorization, revocation and auditing stay in `handle_conn` on that thread, so the network threads never block on them.
- An outbound request opens (or reuses) a stream and speaks the existing line protocol, blobs included.
- The reverse channel is "the listener side opens a stream on the link the other host dialed". The `RelayRequest` / `RelayReply` wrappers go away, and transfers work over reverse links.

## Phases (one commit each, tests with each)

0. Transport prep: per-stream receive window in the `Open` frame (control and view streams 64 KiB, transfers 4 MiB); drop the tokio `macros` feature if unused; measure 1 worker thread against 2 with `net_probe xfer-*` and keep 1 if within 5%; `ConnStream::Mux`.
1. Inbound: `accept_transport` peeks the 10-byte preamble. `IKpsk2` goes to the `NetRuntime` responder (`peer_by_key`, same audit reasons and `AUTH_FAIL_DELAY` as today); `NNpsk0` keeps the blocking path. Each accepted stream runs `handle_conn`.
2. Outbound: `HostLink` on `LinkHandle`, keeping the call-site API (`request`, `request_ack`, `request_ack_timeout`, `request_ack_blob`, `is_up`, `connects`), fail-fast while offline, backoff, heartbeat, `on_down`, `sync_links` / `retire_links`.
3. Reverse: streams opened by the listener side replace `ReverseRoute`, `serve_requests` and the `xhost-rev-*` threads; the dialer serves them with today's reverse authorization (relay requests only until T182 widens it). Enable transfers over reverse links.
4. Removal: delete `xhost_pool.rs`, `xhost_mux.rs`, the wrappers and the `async-net` feature flag (tokio becomes a normal dependency). Update `docs/DESIGN.md` (stream framing, ordering rules) and `CHANGELOG.md`; user docs only where behaviour changes.

## Merge gates

- `make pre-commit` and `ertangle check` pass; `multi_host.rs` passes at every phase.
- A dedicated test per ordering rule: open before data, close behind data, control before data, credit before the data it enables.
- `blocking_send` and `Condvar` waits never run on a runtime thread (test or debug assertion).
- `net_probe xfer-*`, median of 7: mux at a 4 MiB window is at least 90% of blocking `NoiseStream`.
- Every cross-boundary wait has a timeout; a stalled stream consumer cannot stall the link (heartbeat keeps flowing).
- `IKpsk2` proves the PSK only with the first record: keep the test that a wrong PSK fails there.

## Out of scope

- The daemon core, the Unix socket, the TUI / Web client path, `[web]`.
- T182 itself (full client streams for listener-less hosts); it builds on phase 3.
- Wire compatibility with the blocking link (unreleased, own machines only).
