# T212: Idle auto-compact must not run after the prompt cache has expired

Status: done

Priority: P2 / Scope: daemon, core / Depends on: T209

## Problem

1. Idle auto-compact only has a lower bound (`idle_minutes`). When the daemon starts, or the machine wakes up, hours after the last turn, the session is still "due" and `/compact` rewrites the whole context at the cache-write price, which is the cost the feature is meant to avoid.
2. The cold-cache hint uses fixed values for the TTL and the minimum context size, although T209 asked for `cold_hint_min_tokens`.
3. `idle_compact_sweep` has no test for a failed send or for running only once per idle period.

## Evidence

- `crates/ertangle-daemon/src/compact.rs`: `should_idle_compact` calls `is_cache_cold` with `idle_minutes` as the only limit; `idle_compact_sweep` has an error branch that clears `idle_compacted`.
- `crates/ertangle-core/src/lib.rs`: `is_cache_cold_default` uses `CACHE_COLD_TTL_MS` and `CACHE_COLD_MIN_TOKENS`.

## Analysis / decisions

- **Failed send backoff**: After a failed `/compact` send, `auto_compacting` and `idle_compacted` are cleared and the session backs off for 10 minutes, or half of the time left until the cache expires when that is shorter (or until a new turn starts), rather than retrying every 60 s. No new config key.
- **Per-agent cache TTL**: Cache TTL of agents other than Claude Code is unconfirmed; use the same `CACHE_COLD_TTL_MS` (60 min) constant for all agents without adding per-agent TTL configuration.
- **`idle_minutes` vs. TTL**: Turns more than 1 hour after the previous one rewrite ~150k-175k tokens of cache on average vs. ~14k within 5 minutes, so idle compact is only worthwhile while warm (`< CACHE_COLD_TTL_MS`). `idle_minutes` is clamped to `5..=58` (`AUTO_COMPACT_MAX_IDLE_MINUTES`) so values at or above the 60-minute TTL still have a warm window to fire, and the 60 s sweep runs at least once in it.
- **`[auto_compact].cold_hint_min_tokens`**: Added (default `150_000`, clamped to `>= 20_000`, per-project overridable, editable in TUI `:settings`) and wired to both TUI and web UI cold-cache hints.

## Implementation

- Skip idle compact when the idle time is at least `CACHE_COLD_TTL_MS`, clamp `idle_minutes` below the TTL, and back off at most 10 minutes on failed sends until a new turn starts.
- Add `[auto_compact].cold_hint_min_tokens` and use it in the TUI and the web UI.

## Acceptance criteria

- Tests: not due once the TTL has passed; a failed send clears the flags; only one `/compact` per idle period; a new turn makes the session eligible again.
- `docs/CONFIG*` describe the new key in both languages.
