# T210: Per-role auto-compact thresholds and worker model guardrails

Status: needs-triage

Priority: P2 / Scope: daemon, tui / Depends on: -

## Problem

1. `[auto_compact]` currently applies a single `max_tokens` cap across all roles (`300_000` in `.ertangle/config.toml`, `400_000` in global config). Long-lived coordinators therefore hover at 170K–330K context for hours (inflating both per-turn cache reads and post-idle cache rewrites), whereas short-lived workers benefit from a higher cap during a single focused task.
2. There is no guardrail preventing a coordinator from spawning a worker on an expensive coordinator-tier model. In recent logs (`events.jsonl`), a single worker session (`ses_2d33fd06`) ran on `claude-opus-5-5` for 888 tool calls (82.64M input tokens) and cost **$30.75 USD**.

## Evidence

- `~/.local/state/ertangle/events.jsonl`: `ses_2d33fd06` (`role = worker`, `model = claude-opus-5-5`, 888 tool calls, 82.64M input, $30.75); `ses_33d227b4` (`role = coordinator`, avg context 180.6K, max 330K, $57.08).
- `crates/ertangle-daemon/src/config.rs:889-936`: `AutoCompactCfg` has no per-role override.
- `crates/ertangle-daemon/src/config.rs` (`RoleCfg` / `[roles.<role>]`): already supports per-role `agent`, `model`, `effort`, and `session_tokens`, making it the natural place for per-role `auto_compact_max_tokens` and worker model guardrails.

## Analysis / decisions

- **Per-role compact cap**: Allow `[roles.<role>]` to specify `auto_compact_max_tokens` (falling back to `[auto_compact].max_tokens` when unset). Recommended defaults / user guidance: lower cap for `coordinator` (e.g. 120K–150K), higher cap for `worker` (e.g. 200K–250K).
- **Worker model guardrail**: Support an optional `[roles.worker]` `allowed_models` (or `blocked_models`) list enforced in `ertangle_spawn`. When a coordinator requests a disallowed model for a worker, either reject with a clear error listing allowed models or downgrade to the configured default worker model with an explicit `note` in the spawn reply.
- **Not confirmed**: Whether disallowed worker models should hard-reject the spawn or auto-downgrade with a warning note (prefer configurable or hard-reject when explicitly configured, so silent surprises are avoided).

## Implementation

- Extend `RoleCfg` in `crates/ertangle-daemon/src/config.rs` with `auto_compact_max_tokens: Option<u64>` and `allowed_models: Option<Vec<String>>` (or `blocked_models`), with project-over-global layering and `config_set` validation.
- Update `crates/ertangle-daemon/src/compact.rs` to resolve effective `max_tokens` using the session's role before falling back to `[auto_compact].max_tokens`.
- Enforce worker model guardrails in `crates/ertangle-daemon/src/mcp.rs` (`ertangle_spawn`) and expose the new settings in TUI `:settings`.

## Acceptance criteria

- Unit tests cover config layering, role-specific `auto_compact_max_tokens` resolution in `compact.rs`, and `ertangle_spawn` rejection/downgrade on disallowed worker models.
- `docs/CONFIG*` and `docs/TUI-GUIDE*` updated in both English and zh-TW.
- `make pre-commit` and `ertangle check` pass.
