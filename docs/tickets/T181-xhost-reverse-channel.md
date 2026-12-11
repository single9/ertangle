# T181: Reverse channel over the outbound cross-host connection

Status: ready-for-agent

Priority: P1 / Scope: `xhost_pool.rs`, `xhost.rs`, `xhost_pake.rs`, `xhost_spawn.rs`, inbound relay handling, protocol, config, TUI (`xhost.rs`, `remotes.rs`) / Depends on: T152b, T163, T179

## Problem

Every direction opens its own TCP connection to the other host's listener (`HostConn::spawn` dials `[remotes].<host>.addr`). When A has no reachable remote listener (a laptop that should only dial out):

- Workers that A spawned on B cannot report back (`TASK_DONE`, `ertangle_send` to the spawner, ask replies): B has nowhere to dial.
- Pairing writes no `[remotes].A` on B at all; only A sees the "peer cannot connect back" notice.
- B's TUI never learns about a pairing that B's daemon just stored, even when a reverse entry is written; it reads `[remotes]` only at startup.

## Decisions

1. **Bidirectional relay connection.** The persistent connection A opens to B (already authenticated with `Noise_IKpsk2`, peer key pinned) carries requests both ways. Either side may send a `Request` with a `req_id`; the other answers with `Frame::RelayAck` on the same connection. A's pool reader dispatches incoming requests to the same handlers as its listener does.
2. **Authorization is unchanged.** A request arriving on A over the reverse direction is authorized exactly as if B had dialed A: A's `[cross_host.peers.<B>]` record (identified by B's pinned static key, not by the announced name) decides relay-only vs full control. No new trust is created by the channel; revoking or forgetting the peer on either side closes the connection and with it the reverse route.
3. **Routing on B.** B registers each authenticated inbound peer connection as a route to that peer. To reach host X, B uses, in order: its own connected outbound connection to X; the reverse route from X; dialing `[remotes].<X>.addr` when one is configured.
4. **Keep the channel up.** A keeps connections open (with the existing heartbeat and backoff) to every enabled paired peer whose `[remotes]` entry it has, not only after the first request, so B can reach A at any time while A is online. When A is offline B fails immediately, as today.
5. **Pairing without a listener.** When A has no reachable listener, B still writes `[remotes].<A>` with no address and `via = "reverse"` (exact config shape is the implementer's call; it must round-trip and validate). `auto_connect` follows the same full-control rule as today. Drop the "cannot connect back" notice for this case.
6. **TUI picks up new pairings.** After a successful pairing B's daemon emits an event; B's TUI reacts like A's does (`connect_paired_host`). A `via = "reverse"` host that cannot yet be viewed (see T182) is listed as paired but not offered as a TUI remote.

## Out of scope

- Viewing A's sessions from B's TUI over the reverse channel: T182.
- Moving the daemon to async I/O (deferred; revisit only if connection counts grow by orders of magnitude).

## Acceptance

- Integration test (`crates/ertangle-daemon/tests/multi_host.rs`): A with no remote listener spawns a worker on B; the worker's `TASK_DONE` and an `ertangle_send` to the spawner reach A.
- Revoking B on A (and A on B) drops the connection; a later reverse request fails.
- A relay-only peer cannot use the reverse direction for full-control requests.
- Pairing with a listener-less A writes a reverse `[remotes]` entry on B; config round-trip test.
- B's TUI adds the paired host without a restart.
- `docs/DESIGN.md` describes the channel; user docs (`docs/CONFIG*`, `docs/CLI*` if affected) updated in both languages without ticket ids; CHANGELOG entry.
