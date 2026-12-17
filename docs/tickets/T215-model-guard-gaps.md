# T215: Remaining gaps in the model limits for spawned agents

Status: ready-for-agent

Priority: P2 / Scope: daemon, tui / Depends on: T210

## Problem

1. `[agent_spawn].allowed_models` is not applied when a spawn gives no model. The role lists (`allowed_models` / `blocked_models`) already ask in that case.
2. The role lists cannot be seen or changed in the TUI `:settings`, which T210 asked for.

## Evidence

- `crates/ertangle-daemon/src/config.rs`: `check_spawn`, the branch for a missing model.
- `crates/ertangle-tui/src/settings.rs`: only `auto_compact_max_tokens` is listed per role.

## Analysis / decisions

- The first gap is older than T210. Closing it makes spawns without a model ask for users who set the list, so mention it in the changelog.

## Implementation

- Treat a missing model as not allowed when `[agent_spawn].allowed_models` is set.
- Add both lists to `:settings`, global scope only.

## Acceptance criteria

- Tests for `confirm` set to `costly` and `never` without a model.
- `docs/CONFIG*` and `docs/TUI-GUIDE*` updated in both languages.
