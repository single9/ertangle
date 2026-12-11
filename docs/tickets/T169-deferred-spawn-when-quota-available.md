# T169: Deferred spawn: start a task's worker automatically when quota is available

Status: ready-for-agent

Priority: P2 / Scope: ertangle-daemon (task board, quota_watch, spawn), MCP tools, ertangle-tui (task panel) / Depends on: T166

## Problem

To wait for a Claude quota reset before starting T163, the coordinator had to use a session-only Claude Code cron that disappears with the session. ertangle already watches quotas, so it can do this durably.

## Decisions

- A task can carry a pending spawn spec: `spawn: { kind?, model?, label?, prompt, effort?, when: { agent, max_used_percent } }` (set via `ertangle_task_create` / `task_update`, or `ertangle_spawn` with `defer_until_quota: true` when the gate would reject).
- The daemon re-evaluates pending spawns whenever quotas refresh (and on daemon start; specs are persisted with the task board). When the condition holds and the normal spawn gate passes (model-aware per T166), it spawns, binds the task, and notifies the task creator `TASK_SPAWNED <id> <session>`.
- Pending spawns show in `task_list` and the TUI task panel with the condition and the window's reset time; they can be cancelled by clearing `spawn`.
- `ertangle_spawn` rejections due to quota suggest `defer_until_quota` in the error text.

## Acceptance criteria

- Tests: deferred spawn persists across daemon restart; fires once when quota drops below the threshold; does not fire while above; cancel works; creator notified.
- `make pre-commit`, `cargo test -p ertangle-daemon` pass; i18n updated.
