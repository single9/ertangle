# T134 — ACP token usage accounting and `ertangle cost --by-project` observability

Status: ready-for-agent
Priority: P2 / Scope: `ertangle-adapter` (`acp.rs`), `ertangle` CLI (`src/main.rs`, `src/cmd/cost.rs`), `locales/` / Depends on: —

## Problem

Cross-project token auditing showed that Antigravity consumed **588.1M input tokens and 3.71M output tokens** in the last 10 days — **53.6% of total usage**, surpassing Claude Code's 509.5M — yet `ertangle cost` reports `$0.0000 (0 in / 0 out)` for every single Antigravity, OpenCode, and Copilot session.

Additionally, `ertangle cost` prints a flat list of sessions without grouping by project or showing context size (`context.used`), making it hard to spot which projects or high-context sessions are burning tokens.

## Evidence

- `crates/ertangle-adapter/src/acp.rs:399-407`: `usage_update` only emits `AgentEvent::Context { used, window }`; it never emits `AgentEvent::Cost`.
- `crates/ertangle-adapter/src/acp.rs:276-295`: `session/prompt` response does not inspect optional `usage` / `cost` fields.
- `src/main.rs:450-453` and `src/cmd/cost.rs:37-110`: `ertangle cost` only supports `--json`, with no `--by-project` aggregation and no `context` column.

## Analysis / decisions

1. **ACP token accounting (`crates/ertangle-adapter/src/acp.rs`)**:
   - Track cumulative `Cost` (`usd`, `input_tokens`, `output_tokens`) per ACP adapter instance (`Mutex<Cost>` plus `last_context_used: AtomicU64`).
   - Parse explicit usage fields if an ACP server provides them either in `usage_update` or in the `session/prompt` JSON-RPC result (`usage.inputTokens` / `input_tokens`, `usage.outputTokens` / `output_tokens`, `usage.cachedReadTokens`, `cost.amount` / `cost.usd`).
   - Fallback when the ACP server only reports `usage_update { used, size }` without explicit per-turn `usage` (as observed with Antigravity ACP):
     - Each time `usage_update` reports a non-zero `used` value that differs from the immediately previous `used` value (indicating a model step), add `used` to cumulative `input_tokens` (representing total prompt+cached context tokens processed, matching Claude's cumulative `input_tokens` semantics!) and emit `AgentEvent::Cost(total_cost)`.
     - Ignore duplicate `usage_update` events during initial `session/load` history replay (`self.loading == true` already filters updates before the first prompt!).
   - Keep `usd = 0.0` when the server does not report dollar pricing (do not fabricate inaccurate USD estimates for subscription-quota agents), so budget enforcement (`budget_usd`) is not falsely triggered.
2. **Project aggregation & context visibility in `ertangle cost` (`src/main.rs`, `src/cmd/cost.rs`)**:
   - Add `--by-project` flag to `ertangle cost`: groups sessions by `s.project_root()`, printing per-project session count, total USD, total input/output tokens, max observed context (`max_ctx`), and agent breakdown, sorted by total tokens/USD descending.
   - In the default per-session view, include current context usage when non-zero (e.g., `ctx 245k/1048k`, highlighting `>= 150k` in yellow / `>= 200k` in red) and include `project` and `context_used` in `--json` output.
   - Sync i18n catalogs (`make i18n-extract`, fill `locales/en.po`, `make i18n-check`) for any new user-facing CLI strings.
- Not confirmed: whether `opencode acp` includes `usage` in `session/prompt` result or only `usage_update`; supporting both explicit `usage` parsing and the `usage_update` step-accumulation fallback handles both cleanly.

## Implementation

1. **`crates/ertangle-adapter/src/acp.rs`**:
   - Add cumulative `cost: Mutex<ertangle_core::Cost>` and `last_ctx_used: Mutex<Option<u64>>` to `AcpInner`.
   - Add pure helper functions `extract_acp_usage(val: &Value) -> Option<(u64, u64, f64)>` and step-accumulation logic on `usage_update` (and `session/prompt` result when explicit `usage` is present, avoiding double-counting if explicit usage was already recorded for the turn).
   - Emit `AgentEvent::Cost` whenever cumulative tokens increase.
   - Add unit tests covering: explicit `usage` parsing, `usage_update`-only step accumulation (deduplicating repeated identical `used` values), and `usd` staying `0.0` when unreported.
2. **`src/main.rs` & `src/cmd/cost.rs`**:
   - Add `#[arg(long)] by_project: bool` to `Cmd::Cost`.
   - Implement project-grouped table and JSON output in `src/cmd/cost.rs`, plus context display in default output.
   - Add unit tests for project grouping and sorting.
   - Update `locales/ertangle.pot` and `locales/en.po` via `make i18n-extract` / `make i18n-check`.

## Acceptance criteria

1. ACP sessions emitting `usage_update` (or `session/prompt` `usage`) emit `AgentEvent::Cost` with non-zero cumulative `input_tokens` (and `output_tokens` / `usd` when reported), without falsely triggering `budget_usd` when `usd` is unreported.
2. `ertangle cost --by-project` prints a clear per-project summary of USD, input/output tokens, session count, and peak context (and works with `--json`).
3. Default `ertangle cost` displays each session's context usage when available.
4. `make pre-commit` and `cargo test --workspace` pass.
