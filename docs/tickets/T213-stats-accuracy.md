# T213: `ertangle stats` reports wrong totals for a time range and after log rotation

Status: done

Priority: P2 / Scope: cli, adapter / Depends on: T211

## Problem

1. `--since 24h` selects the sessions active in that range but adds up their lifetime cost, so a session running for a week counts in full.
2. After the event log is rotated, sessions that are only in `archived_sessions` of the snapshot are missing.
3. T211 asked for cache writes caused by an expired idle cache; they are not shown.
4. When an ACP turn is settled without the agent's figures and these arrive later, its input counts twice.

## Evidence

- `src/cmd/stats.rs`: `build_stats_report` filters by the last timestamp, then calls `add_cost` with the whole `Cost`; `apply_record` reads the snapshot's `sessions` only. `src/cmd/session.rs` chains `archived_sessions` for the same purpose.
- `crates/ertangle-adapter/src/acp.rs`: `flush_deferred_fallback` does not keep what it settled, so `record_explicit_usage` cannot take it back.
- Measured symptom: `stats --since 7d --by session` showed 82.6M input for a session that used 41.8M in those 7 days (lifetime instead of range).
- Existing logs can contain counter resets (pre-T223 ACP process restarts dropping e.g. 8.4M -> 166k, and `session_cleared` resets) and occasional malformed lines (e.g. 7 in 285k) that must be skipped without aborting.

## Analysis / decisions

- `Cost` events are cumulative per segment, so when computing spend in a range, walk `cost` events in order and add up positive deltas; when `input_tokens + output_tokens` or `usd` decreases (settling an ACP turn moves tokens between input and output, which is not a reset) or `session_cleared` occurs, treat the new value as the start of a new segment (add its full value; when only the tokens drop, `usd` goes on and adds its difference) rather than taking last minus first.
- Log rotation writes a `Snapshot` on the first line of each `events.jsonl*` with every session's cumulative cost (including `archived_sessions`), which serves as a pre-range baseline when its timestamp is before the cutoff. Read rotated logs in chronological order; if a session that existed before the range still lacks a pre-range baseline, flag the report as partial and print a note.

## Implementation

- Track per-session `prev_cost`, `range_cost`, `has_pre_range_baseline`, `partial`, and `idle_cache_write_tokens` across rotated logs and `events.jsonl`.
- Include `archived_sessions` from `Snapshot` without double-counting sessions.
- Show cache writes in turns that start after an idle gap longer than `CACHE_COLD_TTL_MS` (`IdleCW` column and `idle_cache_write_tokens` in JSON).
- Record settled fallback tokens in `flush_deferred_fallback` so `record_explicit_usage` subtracts them when explicit usage arrives late.

## Acceptance criteria

- Tests with fixture logs: a session spanning the start of the range (reproducing 41.8M vs 82.6M), counter resets (pre-T223 drop and `session_cleared`), a rotated log with `archived_sessions` and partial-total detection, an idle gap (`>= CACHE_COLD_TTL_MS`), and malformed lines skipped without aborting.
- Adapter test: `flush_deferred_fallback` followed by late `record_explicit_usage` does not double-count input tokens.
