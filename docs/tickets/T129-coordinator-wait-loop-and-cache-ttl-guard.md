# T129: Prevent coordinator `ertangle_wait` timeout loops from expiring 5-minute prompt cache

Priority: P1 / Scope: `ertangle-daemon` (`collab.rs`, `skill.rs`, `bus.rs`, `mcp.rs`, `lib.rs`) / Depends on: none
Status: ready-for-agent

## Problem

Post-mortem analysis of `~/.local/state/ertangle/events.jsonl*` for the `tiya-and-eagle-assets` project showed a single Claude Code coordinator (`ses_abc753a18f43`, `coordinator/abc7`) burning **$91.10 USD / 81,977,397 input tokens** (~70–80% of total project spend):

- `mcp__ertangle__ertangle_wait` was called **140 times**; **137 of 140 (97.9%)** returned `timed_out: true` with empty messages.
- Every call passed `timeout_ms: 300000` (matching `MAX_WAIT_MS = 300_000`), yielding a median inter-call interval of **303.3 seconds** — **3.3 seconds past Anthropic Claude's 5-minute (300s) prompt cache TTL**.
- With a median context of **361,383 tokens** (peak **610,385 tokens**), every single empty timeout forced a full-price cache-miss / cache-write turn just to call `ertangle_wait(300000)` again (~50–65M input tokens wasted doing nothing).
- Root cause in instructions: `crates/ertangle-daemon/src/collab.rs:107` and the embedded ADE skill currently instruct coordinators *"use ertangle_wait to await replies, do not poll"*, even though `ertangle daemon` (`bus.rs`) already **automatically wakes an `Idle` coordinator** when a worker sends `TASK_DONE` / `TASK_BLOCKED` (costing **0 tokens** while waiting).

## Design & Requirements

### 1. Update Coordinator Instructions & Embedded Skill (`collab.rs`, `skill.rs`)
- In `crates/ertangle-daemon/src/collab.rs` (around line 107) and `crates/ertangle-daemon/src/skill.rs`:
  - Replace *"use ertangle_wait to await replies, do not poll"* with clear **event-driven idle waiting** guidance:
    - After spawning workers or assigning tasks, **end your turn immediately** (go `Idle`); `ertangle daemon` automatically wakes you when workers report `TASK_DONE`, `TASK_BLOCKED`, or `QUERY` (**0 token cost while waiting**).
    - Reserve `ertangle_wait` / `ertangle_ask` strictly for brief synchronous handshakes (< 2 minutes). Never call `ertangle_wait` in a loop waiting for long-running workers.

### 2. Consecutive Timeout Guard & Cache-Safe Wait Cap (`lib.rs`, `bus.rs`, `mcp.rs`)
- **Cache-safe `MAX_WAIT_MS`** (`crates/ertangle-daemon/src/lib.rs:75`):
  - Lower `MAX_WAIT_MS` from `300_000` (5 min — exact Anthropic cache TTL boundary) to `240_000` (4 min, or `180_000` / 3 min) so any legitimate short synchronous wait returns **before** the 5-minute prompt cache expires (leaving room for LLM round-trip without a cache miss). Update MCP `ertangle_wait` schema description accordingly.
- **Consecutive timeout detection** (`crates/ertangle-daemon/src/lib.rs`, `bus.rs`, `mcp.rs`):
  - Track `consecutive_wait_timeouts: HashMap<SessionId, u32>` in `Inner` (increment when `handle_bus_wait` times out; reset to `0` when `handle_bus_wait` receives a message, or when the session receives a user prompt / exits / is removed).
  - When `ertangle_wait` times out:
    - Always include a concise `hint` in the MCP JSON response reminding the agent that ending its turn (`Idle`) lets the daemon auto-wake it at 0 token cost.
    - When `consecutive_wait_timeouts >= 2`, escalate to a clear `warning` (or reject further blocking waits with an actionable error/hint once `>= 3` consecutive timeouts occur while no new messages arrived) so an agent cannot get stuck in an infinite wait-timeout burn loop.

### 3. Tests
- Unit/integration tests in `crates/ertangle-daemon/src/tests.rs` and `mcp.rs`:
  - `handle_bus_wait` clamps `timeout_ms` to the new `MAX_WAIT_MS` (< 300s).
  - Consecutive `BusWait` timeouts increment the counter, emit the idle-wait hint/warning, and reset to `0` once a real message arrives.
  - `collab_instructions` for `Role::Coordinator` instructs ending the turn to await daemon auto-wakeup rather than looping on `ertangle_wait`.

## Acceptance Criteria

1. `collab.rs` and `skill.rs` instruct coordinators to end their turn (`Idle`) after spawning workers and rely on daemon auto-wakeup instead of looping on `ertangle_wait`.
2. `MAX_WAIT_MS` is strictly below 300,000 ms (4 minutes / 240,000 ms) to avoid crossing Claude's 5-minute prompt cache TTL.
3. Repeated consecutive `ertangle_wait` timeouts emit an explicit idle-wakeup warning / circuit breaker and reset cleanly on message receipt.
4. `make pre-commit` and `cargo test --workspace` pass.
