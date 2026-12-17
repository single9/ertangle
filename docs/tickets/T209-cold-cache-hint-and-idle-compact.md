# T209: Cold-cache wakeup hint and optional warm idle auto-compact

Status: needs-triage

Priority: P2 / Scope: daemon, tui, web / Depends on: T208

## Problem

Analysis of recent `events.jsonl` (12/11–12/17, 29 Claude sessions) showed that while active-turn prompt caching works well (97.1% overall cache read rate; `<= 5m` turns average only 6.0K cache write), **28 turns woken after `> 60m` idle wrote 5.15M cache tokens (39.3% of all Claude cache writes) and cost $82.88 USD** (almost 30% of total Claude spend). Long-lived coordinator sessions sitting at 180K–330K context expire their 1-hour prompt cache TTL while idle and pay a full cache-write penalty ($2.50–$9.69 per wakeup) on the next prompt—even when the user is just starting a new unrelated task.

## Evidence

- `~/.local/state/ertangle/events.jsonl` (12/11–12/17):
  - `<= 5m`: 192 turns, 1.16M dCW (avg 6.0K), $54.86
  - `5m–15m`: 88 turns, 2.22M dCW (avg 25.2K), $63.78
  - `15m–60m`: 38 turns, 1.27M dCW (avg 33.3K), $40.46
  - `> 60m`: 28 turns, 5.15M dCW (avg 184.1K), $82.88
- `crates/ertangle-daemon/src/compact.rs`: auto-compact currently triggers only on `Idle` transition when context exceeds `threshold_percent` or `max_tokens`, or mid-turn checkpointing; there is no idle-duration trigger or cache-staleness tracking.
- `crates/ertangle-daemon/src/config.rs:889-936`: `AutoCompactCfg` has `enabled`, `threshold_percent`, `max_tokens`, and `mid_turn`, with no idle-compact or TTL hint settings.

## Analysis / decisions

- **Why naive post-expiry idle compact is harmful**: Running `/compact` *after* the 1h TTL expires forces `/compact` itself to pay the full cold cache-write penalty, wasting money on sessions the user may never return to.
- **Two complementary mechanisms**:
  1. **Zero-cost cold-cache wakeup hint (TUI / Web)**: Track each session's last active turn timestamp (`last_turn_ms`). When a session has been idle longer than its cache TTL (default 60m for Claude) and `context.used >= cold_hint_min_tokens` (e.g. 150K), show a `cold` badge / subtle hint in TUI & Web reminding the user that resuming will rewrite the full context and suggesting a new session or handoff for unrelated tasks.
  2. **Opt-in warm idle auto-compact (daemon)**: Trigger `/compact` *before* the cache expires (e.g. `idle_minutes = 45`–`50`) while the cache is still warm (cheap ~0.1x cache read + small summary output), only when `context.used >= idle_min_tokens` (e.g. 120K–150K), only once per idle stretch, and restricted to sessions supporting `/compact` (defaulting to `coordinator` role only so finished workers are untouched).
- **Not confirmed**:
  - Whether warm idle auto-compact should be opt-in (`idle_minutes = 0` by default) or enabled by default for coordinators.
  - Exact cache TTL for non-Claude agents (Antigravity/Gemini, Codex) once T208 exposes their cache metrics.

## Implementation

- Daemon:
  - Record `last_turn_ms` (updated on turn completion / `Cost` event) on session state and expose it in snapshots/events if needed for UI.
  - Add `[auto_compact]` config keys: `idle_minutes` (u64, default `0` / disabled or TBD), `idle_min_tokens` (u64, default `150_000`), and optional role filter (default `coordinator`).
  - Add a periodic sweep in the daemon (or timer on `Idle`) that runs `auto_compact_if_needed` once when `idle_elapsed >= idle_minutes` and `context.used >= idle_min_tokens` and the session has not already been idle-compacted since its last turn.
- TUI / Web:
  - Display a `cold` cache indicator on sessions whose `idle_elapsed > ttl` and `context.used >= cold_hint_min_tokens`, plus a non-blocking hint near the prompt input suggesting new session / handoff.

## Acceptance criteria

- Pure-function unit tests for idle-compact eligibility (below `idle_minutes`, above `idle_minutes`, below `idle_min_tokens`, already compacted this idle stretch, non-compact-capable agent, non-matching role, `over_budget`).
- Unit tests for cold-cache indicator logic and config layering / `config_set`.
- `docs/CONFIG*` and `docs/TUI-GUIDE*` updated in both English and zh-TW.
- `make pre-commit` and `ertangle check` pass.
