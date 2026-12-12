# T188: Async network layer spike

Status: done

Priority: P2 / Scope: cross-host transport only / Depends on: T186

## Goal

Before T182, prototype the cross-host network layer (TCP, Noise, multiplexing, heartbeat, reconnect, reverse channel) on a tokio `current_thread` runtime inside the daemon, with the synchronous core reached only through channels. The daemon core stays synchronous.

## Measure and decide

- RSS of an idle daemon and of one with two connected hosts, before and after; release binary size delta.
- Write one multiplexed stream with flow control (the T182 building block) on the prototype and compare it to the current reader-thread design.
- Guard rails: `clippy::await_holding_lock`, one writer task per connection, timeouts on every cross-boundary wait.

Outcome: a go/no-go note here, and if go, an implementation ticket replacing the blocking transport.

## Results

Prototype: `crates/ertangle-daemon/src/async_net/` behind the cargo feature `async-net` (off by default; the root crate forwards it). `wire.rs` is pure (frames, record reassembly, credit windows, stream table, backoff, 360 lines, no I/O). `conn.rs` is the tokio side (`Noise_IKpsk2` initiator and responder, reader/driver/writer tasks per connection, heartbeat, dial manager with reconnect and backoff). `mod.rs` is the sync-facing API (`NetRuntime`, `LinkHandle`, `StreamHandle`: every blocking wait takes a timeout). The async initiator is byte-compatible with the blocking `noise::accept` (interop test). One multiplexed stream layer: open / data / close, per-stream 64 KiB credit window returned in half-window batches. 14 tests (7 pure, 7 over loopback: >1 window both ways, write timeout on a non-reading peer, reconnect, offline fail-fast, wrong key, silent peer via heartbeat, runtime shutdown). `cargo clippy --all-targets [--features async-net] -- -D warnings` clean; default build unchanged.

Method: release builds, two real daemons on loopback with isolated `XDG_*` dirs and a hand-written `[hosts]` pairing (one cross-host `send` opens the pooled link), `ps -o rss,nlwp` after settling. Three runs of the baseline; the `async-net` binary was a throwaway build that starts the `NetRuntime` thread and links the prototype but leaves the core on the blocking transport (the core is not wired to it). Per-link scaling uses `examples/net_probe.rs`, which holds N links in one process on each side, blocking-thread-per-link versus the prototype.

### Binary and idle daemon (two daemons, one `a`→`b` link)

| | default build | `async-net` build (runtime parked) | delta |
| --- | --- | --- | --- |
| release binary | 15,509,176 B | 15,928,072 B | +418,896 B (+2.7%) |
| idle daemon, no link: RSS / threads | 11.58 MB (11.35–11.67) / 8 | 12.02 MB / 9 | +0.44 MB / +1 |
| daemon with the link up: RSS / threads | 12.70 MB (12.38–12.97) / 13 | 13.09 MB / 14 | +0.39 MB / +1 |

Today one host link costs about +1.1 MB RSS and +5 threads per daemon (`xhost-<host>` reader/manager, shared `xhost-links`, two `xhost-rev-<host>` reverse-channel threads). The prototype is not yet wired in, so it does not reduce these numbers; the table above is the price of carrying the runtime. The per-link rows below are the saving it could buy.

### Per-link scaling (`net_probe`, both ends measured)

| links | async RSS / threads (serve, dial) | blocking RSS / threads (serve, dial) |
| --- | --- | --- |
| 0 (bare process) | 2.7 MB / 1 | same |
| runtime only | 2.9 MB / 2 | n/a |
| 1 | 3.35 / 2, 3.38 / 2 MB | 3.21 / 3, 3.27 / 2 MB |
| 10 | 3.49 / 2, 3.57 / 2 MB | 3.92 / 12, 3.90 / 11 MB |
| 100 | 5.37 / 2, 5.44 / 2 MB | 6.01 / 102, 6.65 / 101 MB |

Async per link: about 20 KB RSS and no thread. Blocking: about 33 KB RSS (thread stacks are mostly untouched) and 1 thread. The blocking probe models one thread per link; the real daemon uses about 4. With the paired-host counts this project targets (single digits, tens at most) the RSS difference is below 0.5 MB and below the noise of the daemon itself (a 0.3 MB spread between identical runs).

### Throughput (512 MiB over loopback, 16 KiB chunks, release)

| | MiB/s |
| --- | --- |
| blocking `NoiseStream` | 1391–1534 |
| async stream with credit flow control | 560 (both runs) |

Caveat: the in-process bulk test puts both ends on the one runtime thread, so the async figure is handicapped about 2x relative to a real pair of daemons (each with its own runtime thread); it is still slower than the blocking path. Per frame it pays two channel hops, three allocations/copies, and a credit round trip. This was not tuned; the T182 use (a terminal view, KB/s) does not need more.

### Code size and complexity

| | blocking (`xhost_pool.rs` + `xhost_mux.rs` + `xhost_reverse.rs`) | async prototype |
| --- | --- | --- |
| non-test lines | ~980 (606 + 49 + ~330) | ~1,310 (381 + 573 + 360 pure) |
| scope | initiator link, request/ack mux, reverse requests; no streams, no flow control | initiator and responder, request-less stream mux with credit flow control |
| threads per link | ~4 | 0 (3 tasks per connection on one thread) |
| `Mutex`/`Condvar` | 5 `Mutex`, 3 `Condvar`, 33 `lock()` calls | none (atomics only; no lock can be held across `.await`) |
| channels | 2 (`sync_channel` per request) | 10 (tokio mpsc, `std::sync::mpsc` for the core side) |
| timeouts | socket read/write timeouts, `Condvar::wait_timeout`, `recv_timeout`; tick = read timeout | `tokio::time::timeout` on connect/handshake/write, `interval` for the heartbeat, `recv_timeout` on the core side |
| cancellation | closed flag polled between reads; socket shutdown unblocks the reader | `JoinHandle::abort`; dropping the command channel ends the manager |

The async code is not smaller for the same scope, and the work moved rather than vanished: the stream layer needs `cancelled` flags and a "timed-out write breaks the stream" rule because a caller can give up while its bytes are still queued on the network thread. What did get easier: no shared mutable state, so no lock ordering to reason about; one place (`drive`) holds all protocol state; backpressure is expressed once (credit) instead of through blocking writes. What got harder: every core-to-network call is a message plus a bounded wait, errors surface as `LinkDown`/`Timeout` after a channel hop, and the reconnect manager must keep answering commands while backing off (`reject_for`).

### Recommendation: no-go on replacing the blocking transport

The user-facing case for async (memory, threads, scale) does not show up at the sizes ertangle runs at. Measured: the runtime costs +0.4 MB RSS, +1 thread and +419 KB of binary before it carries a single link, and it takes about 10 links before the per-link saving repays the runtime; at 100 links the saving is 0.6–1.2 MB. Throughput is lower, and the code is not smaller. Replacing the working, tested blocking transport (T163, T184, T185) would be a rewrite for no measurable gain, and it would put an async boundary and a second error vocabulary into every cross-host call site.

What to keep from the spike:

- `async_net/wire.rs` is runtime-agnostic and tested. For T182 (view a listener-less host over the reverse channel) implement the stream layer on the current reader-thread design: reuse `Frame`, `StreamTable`, `SendWindow`/`RecvWindow` and `RecordReader` from `wire.rs`, with the blocking writer mutex as the single writer and a per-stream `Condvar` (or `sync_channel`) for credit waits. That gives the open/data/close/credit semantics without a runtime. Promote `wire.rs` out of the feature gate when T182 starts.
- Keep the `async-net` feature and the prototype as a reference for the day the picture changes; it is off by default and adds nothing to the default build. Remove it if that day does not come.

Revisit (go) only if one of these becomes true: hundreds of simultaneous links (a relay or hub host), a per-link cost that the blocking design cannot hold below ~4 threads once T182 lands, or a second feature that wants cheap timers across many sockets. If it does, the implementation ticket would be:

- Scope: replace `HostConn` (outbound link), the inbound relay serve loop and the reverse-channel threads with `LinkHandle`/`StreamHandle`; keep `Shared`, sessions, PTY and locks synchronous.
- Phases: (1) wire `NetRuntime` into `Shared` behind the feature, listener side first (accept paired hosts, same `peer_by_key` and audit as `accept_transport`); (2) dial side with the pooled `request_ack` API on top of streams and the existing `Mux` ids; (3) reverse channel as a stream; (4) delete the thread-based path and the feature flag; (5) throughput pass (batch frames, reuse buffers, `Bytes`).
- Risks: auditing and token revocation must be re-read on the network thread without blocking it (today they run on the connection thread); IKpsk2 only proves the PSK after the first record (the driver already fails on that record, keep a test); a stalled core consumer must not stall the shared network thread (credit protects streams, not the unbounded command queue); tokio and its dependencies enter the supply chain (+43 `Cargo.lock` entries); debugging tooling for a single shared thread is thinner than one thread per link.
