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

Async per link: about 20 KB RSS and no thread. Blocking: about 30 KB RSS (thread stacks are mostly untouched) and 1 thread. The blocking probe models one thread per link; the real daemon uses about 4. With the paired-host counts this project targets (single digits, tens at most) the RSS difference is below 0.5 MB and below the noise of the daemon itself (a 0.3 MB spread between identical runs).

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
| scope | initiator link, request/ack mux, reverse requests; no streams, no flow control | initiator and responder, stream mux with credit flow control |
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
- Risks: auditing and token revocation must be re-read on the network thread without blocking it (today they run on the connection thread); IKpsk2 only proves the PSK after the first record (the driver already fails on that record, keep a test); a stalled core consumer must not stall the shared network thread (credit protects streams, not the unbounded command queue); tokio and its dependencies enter the supply chain (+43 lines in `Cargo.lock`); debugging tooling for a single shared thread is thinner than one thread per link.

## Results v2 (re-architected prototype)

The v1 throughput gap was largely a prototype artifact: both ends shared one `current_thread` runtime, every write was a round trip to the runtime, and every frame was copied three times. v2 changes, all in `async_net/`:

- Runtime: `multi_thread`, `NET_WORKERS = 2` (`NetRuntime::start_with(n)` to change it), so reader, writer and driver run in parallel.
- No per-write round trip: `StreamHandle::write` waits for credit on the caller thread (`Condvar` in a per-stream `CreditCell`, the only wait that can last, bounded by `Timing::request`), frames the chunk in one allocation and `blocking_send`s it into the connection's bounded writer queue. `write_owned(Vec)` reuses the caller's allocation.
- One writer task per connection drains control frames first, then up to 16 data frames, seals them into one reusable buffer and does one `write_all`. Sealing stays in the writer: nonces must follow queue order, and sealing on caller threads would need a per-link mutex across nonce and enqueue (it would also serialize control frames behind it); the writer was not the bottleneck (see raw below), so the simpler sound option was kept.
- Reader: reusable record buffer (starts at 4 KiB, grows to 64 KiB), records borrowed rather than copied out of the reassembly buffer, one decrypt buffer, one copy into the delivered `Vec`.
- Credit returns without a driver hop: the receive budget is an atomic shared by driver and application (`RecvBudget`), the application restores it and queues the `Credit` frame straight to the writer's control queue. Acks are batched at window/4.
- `Close` is queued behind the stream's data (it was racing ahead of it through the driver); `StreamHandle::drop` inside the runtime falls back to a driver command because it must not block.
- Window is configuration (`Timing::window`, equal on both ends); default 4 MiB (see sweep).

Tests: 17 (wire 8, loopback 9, adding a four-concurrent-stream byte-integrity test with `write_owned`, a raw-link test, and the existing interop, reconnect, heartbeat, timeout, wrong-key and shutdown tests). `cargo clippy --all-targets [--features async-net] -- -D warnings` clean, `make pre-commit` clean.

### Fair benchmark

`examples/net_probe.rs xfer-recv|xfer-send`: sender and receiver are separate processes over loopback (receiver first), 512 MiB, 64 KiB application writes, release build, median of 7 interleaved rounds (configs rotated each round to spread machine drift), CPU from `/proc/self/stat` (10 ms resolution) summed over both ends. (a) `sync` is the blocking `NoiseStream` raw; (b) `raw` is the async transport only (same handshake, reader and writer tasks, no mux, no flow control, no driver); (c) `mux1` is one multiplexed stream; (d) `mux4` is four concurrent streams, 128 MiB each, one thread per stream.

| transport | window | median MiB/s (min–max) | vs blocking | CPU ms/GiB (both ends) | peak RSS recv/send | threads per process |
| --- | --- | --- | --- | --- | --- | --- |
| (a) blocking `NoiseStream` | n/a | 1368 (1342–1514) | 100% | 1440 | 3.8 / 3.8 MB | 1 |
| (b) async raw | n/a | 1595 (1435–1639) | 117% | 1260 | 4.4 / 9.7 MB | 3 |
| (c) mux, 1 stream | 256 KiB | 340 (244–385) | 25% | 4800 | 5.1 / 5.6 MB | 3 |
| (c) mux, 1 stream | 1 MiB | 692 (530–932) | 51% | 2700 | 6.2 / 5.6 MB | 3 |
| (c) mux, 1 stream | 4 MiB | 1287 (1147–1425) | 94% | 1660 | 8.0 / 7.0 MB | 3 |
| (d) mux, 4 streams | 256 KiB | 490 (416–727) | 36% | 3440 | 6.6 / 6.2 MB | 3 |
| (d) mux, 4 streams | 1 MiB | 1194 (1088–1370) | 87% | 1840 | 8.6 / 7.6 MB | 3 |
| (d) mux, 4 streams | 4 MiB | 1362 (1236–1455) | 100% | 1580 | 8.9 / 8.2 MB | 3 |

(The two ends have the same threads; "3" is the main thread plus the two workers, "1" is the blocking design's single thread per process, which in a daemon is one thread per link.)

Reading it:

- The transport itself is not the problem: the async raw link is 17% faster than the blocking one (reader and writer run on separate workers while the blocking test also uses two threads, one per end).
- Flow control is. Throughput is bounded by window / round-trip, and the round trip on loopback is dominated by thread wake-ups (application thread, writer, peer reader, driver, sender thread: ~0.5 ms), not by the network. With a 4 MiB window one stream reaches 94% of blocking and four streams 100%; at 1 MiB one stream gets half; at 256 KiB a quarter, and CPU per GiB triples because the workers spin and park (about 10k context switches). A window below the bandwidth-delay product of the real link would behave the same way, so the window must be sized per link (a terminal-view stream needs a few KiB, so a per-stream window in the `Open` frame is the right shape for T182).
- Higher window cost: up to the window of data may sit unread in the receiver's queue (bounded; nothing is allocated up front).
- Higher CPU: at the target setting mux costs 1660 ms/GiB against 1440 (+15%) for one stream, 1580 (+10%) for four; the extra is the second copy per direction, the driver hop and the wake-ups.
- Variance of the single stream is wide (1147–1425), the blocking and raw runs are tight (±5%): the multi-hop pipeline is sensitive to scheduling. Four streams smooth it out.

Target check ("within ~10% of blocking"): met at a 4 MiB window for one stream (94%) and four streams (100%); not met at 1 MiB (single stream) or below.

### Idle footprint and per-link cost (v2)

| | default build | `async-net` build (runtime started, 2 workers, idle) | delta |
| --- | --- | --- | --- |
| release binary | 15,509,176 B | 16,037,240 B | +528,064 B (+3.4%) |
| idle daemon, no link | 11.58 MB / 8 threads | 12.39 MB / 10 | +0.8 MB / +2 |
| daemon with the `a`→`b` link up | 12.70 MB / 13 | 13.35 MB / 15 | +0.65 MB / +2 |

Per-link scaling, same method as v1 (`serve-async` / `dial-async`, N links held in one process per side, both ends listed):

| links | async v2 RSS / threads | blocking RSS / threads (v1 run) | async v1 |
| --- | --- | --- | --- |
| runtime only | 3.4 MB / 3 | n/a | 2.9 MB / 2 |
| 1 | 4.05, 4.11 MB / 3 | 3.21, 3.27 MB / 3, 2 | 3.35, 3.38 MB / 2 |
| 10 | 4.16, 4.34 MB / 3 | 3.92, 3.90 MB / 12, 11 | 3.49, 3.57 MB / 2 |
| 100 | 5.64, 5.67 MB / 3 | 6.36, 6.65 MB / 102, 101 | 5.37, 5.44 MB / 2 |

v2 costs ~16 KB per link and no thread (blocking: ~30 KB and one thread; the daemon uses about four threads per link), but its fixed cost is higher (second worker, larger buffers: +0.8 MB over the default idle daemon). Break-even is at about 30 links; at 100 links v2 holds ~0.7–1.0 MB less than one-thread-per-link and 98 fewer threads. (An earlier v2 build that preallocated 64 KiB read, 64 KiB decrypt and 256 KiB write buffers per link measured 115 KB per link; they are now grown on demand.)

### Code size and complexity (v2)

| | blocking (`xhost_pool.rs` + `xhost_mux.rs` + `xhost_reverse.rs`) | async v2 prototype |
| --- | --- | --- |
| non-test lines | ~980 (initiator link, request/ack mux, reverse requests; no streams) | ~1,690: `mod.rs` 514, `conn.rs` 635, `wire.rs` 432 pure, `bench.rs` 122 measurement-only (~1,570 without it) |
| scope | no stream layer, no flow control | initiator and responder, stream mux with credit flow control, `write_owned`, batching writer |
| threads per link | ~4 | 0 (3 tasks per connection) |
| shared-state primitives | 5 `Mutex`, 3 `Condvar`, 33 `lock()` | 1 `Mutex` + 1 `Condvar` (credit), 3 atomics (`up`, `connects`, receive budget), no lock across `.await` |
| channels | 2 | 9 (3 tokio mpsc per connection, the command queue, `std::sync::mpsc` for stream delivery, link accept and stream accept) |

v2 is bigger than v1 (about +260 lines) because the fast path needs more machinery (batching writer, shared credit, budget, ordered close). The concurrency story is no simpler than a well-structured blocking design for the same feature set, only different: the locks are gone from the link, but a `Condvar`, an atomic budget and four ordering rules (open before data, close behind data, control before data, credit before the data it enables) took their place, and each was a bug or a stall during the spike.

### Revised recommendation

Performance no longer argues against async: with a 4 MiB window the mux stream is within ~6% of the blocking transport (single stream) or at parity (four streams), at about +10–15% CPU. The memory, thread and binary numbers argue for it only weakly at the sizes ertangle runs: the runtime costs +0.8 MB RSS, +2 threads and +528 KB of binary on every daemon, and pays back its per-link saving (16 KB and ~4 threads per link) only beyond ~30 links. The design is not simpler. So:

- **No-go on replacing the working blocking transport for performance or footprint reasons.** There is nothing to gain at 1-10 hosts and the rewrite would touch `HostConn`, the relay serve loop, the reverse channel, auditing and revocation.
- **Go is defensible only on design grounds**, i.e. if T182 and later features (several concurrent streams per link, many timers) will be written against a stream API: `async_net` v2 is now a viable base for that (parity throughput, tested reconnect, heartbeat, flow control and ordering). If so, do it for new code first and keep the old link alive: build T182's stream layer on `async_net` behind the feature, dial paired hosts with it only for the view stream, and migrate the request/ack link later or never.
- Either way keep `wire.rs` (runtime-agnostic, tested) and promote it out of the feature gate when T182 starts; the blocking route for T182 is `wire.rs` over the reader thread plus the writer mutex with a per-stream `Condvar` for credit, and costs less code than the async route.

If the go route is taken, the implementation ticket is the v1 outline with these changes: phase 0 is "per-stream window in the `Open` frame and a `Timing` sized per use" (a fixed 4 MiB window is wrong for a terminal view and too small for a bulk transfer over a real network); a benchmark gate (`net_probe xfer-*`, median of 7, within 10% of `sync` at the chosen window); and the added risks: throughput depends on window and wake-up latency (so it needs measuring on the real link, not loopback), `blocking_send` and `Condvar` waits must never run on a runtime thread, and the `RecvBudget`/ordering rules above need the tests that were written for them to stay green.
