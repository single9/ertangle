# T208: Report cache read/write tokens in ACP and Codex adapters and display cache hit rate

Status: ready-for-agent

Priority: P2 / Scope: adapter, tui, web / Depends on: -

## Problem

`Cost.cache_read_tokens` and `Cost.cache_write_tokens` are only populated by the Claude adapter. In recent production logs (`~/.local/state/ertangle/events.jsonl`), all ACP sessions (`antigravity`, `copilot`, `open_code`, totaling 55M+ input tokens) and `codex` sessions report `0` for both cache fields, making it impossible to verify whether prompt caching is working for non-Claude agents. In addition, neither TUI nor Web displays cache hit rates, so cache regressions go unnoticed unless `events.jsonl` is inspected manually.

## Evidence

- `crates/ertangle-core/src/lib.rs:273-278`: `Cost` already defines `cache_write_tokens` and `cache_read_tokens`, and `Cost::saturating_add_assign` aggregates both.
- `crates/ertangle-adapter/src/claude.rs:610-620`: Claude is the only adapter populating `cache_read_tokens` and `cache_write_tokens`.
- `crates/ertangle-adapter/src/acp.rs:1317-1359`: `extract_acp_usage` parses `cachedReadTokens` / `cached_read_tokens` and folds them into `total_input`, then drops the cached count; `cachedWriteTokens` / `cache_creation_input_tokens` are not parsed at all; `record_explicit_usage` and `apply_cost_delta` (`crates/ertangle-adapter/src/acp.rs:580-615`) only update `input_tokens`, `output_tokens`, and `usd`.
- `crates/ertangle-adapter/src/codex.rs:468-481`: `thread/tokenUsage/updated` only reads `inputTokens` and `outputTokens` from `tokenUsage.total` and fills the rest with `..Cost::default()`, dropping `cachedInputTokens`.
- `rg "cache_read_tokens|cache_write_tokens" crates/` confirms no TUI or Web code reads either field.

## Analysis / decisions

- Keep `Cost.input_tokens` semantics consistent with `claude.rs` (total input including cached reads and writes) so existing token totals and charts remain comparable across agents.
- **Not confirmed**: Whether Antigravity (`agy`) or Copilot ACP currently emit `cachedReadTokens` / `cachedWriteTokens` in `session/prompt` results or `usage_update` payloads, and what exact field names each ACP provider uses (support both camelCase and snake_case variants: `cachedReadTokens` / `cached_read_tokens` / `cache_read_input_tokens`, and `cachedWriteTokens` / `cached_write_tokens` / `cache_creation_input_tokens`).
- **Not confirmed**: Whether Codex `thread/tokenUsage/updated` reports `cachedInputTokens` as a subset of `inputTokens` or additive to it; verify against live Codex output or protocol schema before adding/not adding to `input_tokens`.

## Implementation

- Update `crates/ertangle-adapter/src/acp.rs`:
  - Return a small struct (e.g. `AcpUsage`) from `extract_acp_usage` containing `input_tokens`, `output_tokens`, `cache_read_tokens`, `cache_write_tokens`, and `usd`.
  - Accumulate `cache_read_tokens` and `cache_write_tokens` in `apply_cost_delta` / `record_explicit_usage`.
- Update `crates/ertangle-adapter/src/codex.rs`:
  - Parse `cachedInputTokens` (and snake_case fallback) from `tokenUsage.total` into `Cost.cache_read_tokens`, preserving accurate `input_tokens` semantics.
- Surface cache hit rate (`cache_read_tokens / input_tokens`, e.g. `CR 97%`) in TUI session detail / usage display and Web session card when either cache field is non-zero; highlight abnormally low hit rates (e.g. `< 70%` once `input_tokens` exceeds a warm-up threshold) so broken caches are visible immediately.

## Acceptance criteria

- Unit tests in `crates/ertangle-adapter/src/acp.rs` cover `cachedReadTokens` / `cached_read_tokens`, `cachedWriteTokens` / `cache_creation_input_tokens`, and reconciliation with `usage_update` fallback.
- Unit tests in `crates/ertangle-adapter/src/codex.rs` cover `thread/tokenUsage/updated` with `cachedInputTokens`.
- TUI and Web display cache hit rate when cache metrics are present (and omit it cleanly when zero).
- `make pre-commit` and `ertangle check` pass.
