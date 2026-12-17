# T212: Idle auto-compact must not run after the prompt cache has expired

Status: ready-for-agent

Priority: P2 / Scope: daemon, core / Depends on: T209

## Problem

1. Idle auto-compact only has a lower bound (`idle_minutes`). When the daemon starts, or the machine wakes up, hours after the last turn, the session is still "due" and `/compact` rewrites the whole context at the cache-write price, which is the cost the feature is meant to avoid.
2. The cold-cache hint uses fixed values for the TTL and the minimum context size, although T209 asked for `cold_hint_min_tokens`.
3. `idle_compact_sweep` has no test for a failed send or for running only once per idle period.

## Evidence

- `crates/ertangle-daemon/src/compact.rs`: `should_idle_compact` calls `is_cache_cold` with `idle_minutes` as the only limit; `idle_compact_sweep` has an error branch that clears `idle_compacted`.
- `crates/ertangle-core/src/lib.rs`: `is_cache_cold_default` uses `CACHE_COLD_TTL_MS` and `CACHE_COLD_MIN_TOKENS`.

## Analysis / decisions

- A failed send clears `idle_compacted`, so it is retried every 60 s without a limit. Decide whether to back off.
- Not confirmed: the cache TTL of agents other than Claude Code.

## Implementation

- Skip idle compact when the idle time is at least the cache TTL.
- Add `[auto_compact].cold_hint_min_tokens` and use it in the TUI and the web UI.

## Acceptance criteria

- Tests: not due once the TTL has passed; a failed send clears the flags; only one `/compact` per idle period; a new turn makes the session eligible again.
- `docs/CONFIG*` describe the new key in both languages.
