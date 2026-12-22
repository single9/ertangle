# T225: ACP cost is added up although the agent reports a session total

Priority: P2 / Scope: adapter, cli, daemon, tui / Depends on: T212, T213, T223

## Problem

1. ACP agents report `cost.amount` as the running total of the session, but the adapter adds every report to the previous ones: $0.01, $0.02 and $0.03 are recorded as $0.06. Budgets then stop sessions too early.
2. Resuming an archived session emits `session_started` again, and `ertangle stats` starts the session over: `--since 24h` counts its old cost, and usage before a `/clear` disappears.
3. `IdleCW` counts all cache writes of a turn that ran for more than an hour, although the turn started warm.
4. `cold_hint_min_tokens` of a project is ignored for its sessions when the TUI or the web UI was opened elsewhere.

## Evidence

- https://agentclientprotocol.com/rfds/session-usage: `amount` is the "Total cumulative cost for the session", and `currency` need not be USD.
- `crates/ertangle-adapter/src/acp.rs`: `apply_cost_delta` did `cost.usd += delta.usd` with the reported amount.
- `src/cmd/stats.rs`: `apply_record` replaced the entry on `SessionStarted`. Fixture: $50 eight days ago, resumed, then $1; `--since 24h` reported $51.

## Analysis / decisions

- `CostMeter` turns totals into increments. A total below the previous one is a restarted counter and counts in full.
- Not confirmed: whether each agent restores the total after `session/load`. The first report after a resume is therefore compared with the USD ertangle already recorded (`SessionSpec::prior_usd`), unless the agent replays its total while loading. An agent that restarts from 0 and spends more than the earlier total before its first report is under-counted by that earlier total.
- Amounts recorded before this fix stay as they are in the event log.
- Amounts in another currency or unit are ignored.
- The web UI gets the thresholds of all projects when it connects, so a project whose first session starts later uses the default until the page reconnects.

## Acceptance criteria

- Tests: increasing totals, restarted counter, resume with and without a restored total, replay while loading, other units.
- Tests: resumed archived session with `--since` and across `session_cleared`, a turn longer than the cache TTL, sleep and resume between turns, a turn cut off by an exit or failure, a session cleared before the oldest log, rotated files.
- Test: a failed idle compact does not reset the idle clock, so the retry happens before the cache expires.
- Tests: threshold per project in the TUI and in the web client's `ready` frame.
