# T196: Intermittent failures in three groups of daemon unit tests

Status: done

Priority: P1 / Scope: daemon tests (and the code under test if it is at fault) / Depends on: -

## Problem

In 40 full runs of the `ertangle-daemon` unit tests (two at a time) on 2026-12-13, five runs failed in tests unrelated to the change under test:

- `mcp_peers_exposes_quota_and_unavailability` together with `paths_are_under_expected_dirs`: 3 runs. Both read `ERTANGLE_SOCKET` / the XDG paths and hold `SOCKET_ENV_LOCK` (`crates/ertangle-daemon/src/tests.rs` ~L148-155 and ~L388-398), but other tests change process environment without it (`tests.rs` ~L74, ~L96-97, ~L219, ~L2832-2859, ~L5018, ~L10914), and anything that resolves the socket or state path while one of them runs sees the wrong value.
- `ended_scratch_sessions_expire_and_orphan_directories_are_purged`: 1 run.
- `resuming_a_scratch_session_respects_the_limit`: 1 run.

## Wanted

- Find the cause of each group; do not only widen timeouts.
- Environment: every test that sets or removes a process environment variable goes through one guard (one lock, restore on drop), and tests that only read a path derived from the environment either take the same guard or get the path injected. Prefer injecting paths over mutating the environment where the code allows it.
- Scratch tests: check for shared directories, the shared scratch limit / counters, and time-based expiry racing the assertions.
- Evidence: 40 consecutive full `cargo test -p ertangle-daemon --lib` runs, two at a time, with no failure in these tests.
- Write the rule down in `docs/agents/rust-conventions.md` (tests must not use sleeps to decide ordering; environment changes only through the guard).

## Resolution

- `mcp_peers_*` / `paths_are_under_expected_dirs`: the MCP client read the developer's real `remote.token` and sent `Hello` first, while the one-line fake server answered and closed, so the request sometimes hit a closed socket. The panic left `ERTANGLE_SOCKET` pointing at the test socket, which failed the second test. Both now take injected values.
- Scratch tests: a killed agent's adapter could still deliver a queued `Idle` / `Busy` status, reviving the stopped session (a daemon bug, fixed in `ingest`).
