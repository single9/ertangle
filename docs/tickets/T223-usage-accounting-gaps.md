# T223: Usage accounting gaps (Claude `modelUsage` and non-Claude `cost_base`)

Priority: P2 / Scope: adapter, daemon / Depends on: T208

## Problem

1. **Claude subagent and compaction tokens are missing from token counts**: In `claude.rs`, `total_cost_usd` is cumulative for the process (including in-process subagents and `/compact` model calls), whereas `result.usage` only covers the main loop of the turn that just ended. Token counts therefore under-report relative to USD.
2. **Non-Claude sessions lose cumulative cost across process restarts**: Resuming an ACP-based session (e.g. Antigravity, Copilot, OpenCode) starts a fresh `Cost::default()` in the adapter, and `resume_session` only preserves `cost_base` for `AgentKind::ClaudeCode`. `ertangle stats` and budget checks then see only the last process's usage.

## Evidence

- `crates/ertangle-adapter/src/claude.rs`, `on_result` and `result_cost`: USD comes from `total_cost_usd`, while tokens are summed from `result.usage` onto `prev`.
- Verified with `claude` CLI (`2.1.353`) using `claude -p --output-format stream-json --verbose --model haiku --no-session-persistence`:
  - Two-turn `--input-format stream-json` run: `usage` is per-turn (`input_tokens: 2, output_tokens: 5` on both turns), while `modelUsage.<model>` is process-cumulative (`inputTokens: 2 -> 4`, `outputTokens: 5 -> 10`, `cacheCreationInputTokens: 30752 -> 32722`, `cacheReadInputTokens: 0 -> 30751`, `costUSD: 0.0061531 -> 0.00685731` matching `total_cost_usd`).
  - Subagent run (`--allowedTools Agent`): `usage` only reported main-loop tokens (`output_tokens: 337` then `55`), while `modelUsage["claude-haiku-5-5"]` included the subagent's tokens (`inputTokens: 8, outputTokens: 779, cacheReadInputTokens: 64015, cacheCreationInputTokens: 58094, costUSD: 0.01084865` matching `total_cost_usd`).
  - Confirmed field names: `inputTokens`, `outputTokens`, `cacheReadInputTokens`, `cacheCreationInputTokens`, `costUSD`, `contextWindow`.
- `crates/ertangle-adapter/src/acp.rs`: `cost: Mutex::new(Cost::default())` on every new ACP connection; `apply_cost_delta` accumulates only within that process.
- `crates/ertangle-adapter/src/codex.rs`: `thread/tokenUsage/updated` reads `tokenUsage.total`, which is already thread-cumulative across `thread/resume`.
- `crates/ertangle-daemon/src/handlers/session.rs`, `resume_session`: `cost_base` was `s.cost` only for `AgentKind::ClaudeCode`.

## Analysis / decisions

- **Claude `modelUsage`**: When `msg["modelUsage"]` is a non-empty JSON object, sum `inputTokens`, `outputTokens`, `cacheReadInputTokens`, and `cacheCreationInputTokens` across all models (with `input_tokens` = uncached + cache read + cache write), and clamp each field with `prev.<field>.max(...)` so token totals never decrease within a process. Fall back to accumulating `msg["usage"]` onto `prev` when `modelUsage` is absent or empty.
- **Per-agent `cost_base` on relaunch**:
  - ACP `cost.amount` is the exception: it is the total of the whole session, see T225.
  - Per-process cumulative adapters (`ClaudeCode`, `Antigravity`, `Copilot`, `OpenCode`, `Custom(_)`) start at 0 on every new process and must receive `cost_base = Cost { pending_tokens: 0, ..s.cost }` when relaunching the same ertangle session (e.g. `resume_session`).
  - `Codex` reports thread-cumulative `tokenUsage.total` across `thread/resume`, so it must receive `Cost::default()` on resume to avoid double counting.
  - `clear_session` emits `Event::SessionCleared` (resetting `s.cost` to `Cost::default()`) and starts a fresh native conversation (`resume: None`), so its `cost_base` remains `Cost::default()`.

## Acceptance criteria

- Unit tests: `modelUsage`-based totals (multi-model, fallback when absent, monotonic), resumed ACP session keeps its previous cost, Codex is not double counted.
