# T213: `ertangle stats` reports wrong totals for a time range and after log rotation

Status: ready-for-agent

Priority: P2 / Scope: cli, adapter / Depends on: T211

## Problem

1. `--since 24h` selects the sessions active in that range but adds up their lifetime cost, so a session running for a week counts in full.
2. After the event log is rotated, sessions that are only in `archived_sessions` of the snapshot are missing.
3. T211 asked for cache writes caused by an expired idle cache; they are not shown.
4. When an ACP turn is settled without the agent's figures and these arrive later, its input counts twice.

## Evidence

- `src/cmd/stats.rs`: `build_stats_report` filters by the last timestamp, then calls `add_cost` with the whole `Cost`; `apply_record` reads the snapshot's `sessions` only. `src/cmd/session.rs` chains `archived_sessions` for the same purpose.
- `crates/ertangle-adapter/src/acp.rs`: `flush_deferred_fallback` does not keep what it settled, so `record_explicit_usage` cannot take it back.

## Analysis / decisions

- `Cost` events are cumulative, so the spend in a range is the last value minus the value at the start of the range.
- Not confirmed: whether the log always holds a value from before the range after a rotation. If it does not, say in the output that the total is partial.

## Implementation

- Keep the cost at the start of the range per session and subtract it.
- Include `archived_sessions` from the snapshot, without counting a session twice.
- Show cache writes in turns that start after an idle gap longer than the cache TTL.

## Acceptance criteria

- Tests with fixture logs: a session spanning the start of the range, a rotated log with archived sessions, an idle gap.
