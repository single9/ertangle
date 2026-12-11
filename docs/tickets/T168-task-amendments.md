# T168: Task amendments that a worker must acknowledge before finishing

Status: ready-for-agent

Priority: P2 / Scope: ertangle-daemon (task board, MCP tools), ertangle-protocol, ertangle-tui (task panel display) / Depends on: none

## Problem

During T161-A the coordinator sent a mid-task spec change as a chat message. The worker reported `TASK_DONE` without implementing it, costing a full extra round. Chat messages are easy to miss; the task itself did not record the change.

## Decisions

- `ertangle_task_update` gains `amend: "<text>"`: appends a numbered amendment (`A1`, `A2`, … with timestamp and author) to the task and wakes the assignee with a `handoff` message `TASK_AMENDED <id> A<n>: <text>`.
- An amendment stays open until the assignee acknowledges it with `ertangle_task_update(id, ack_amendments: ["A1"])` (or `["all"]`).
- Moving a task to `review` / `done` with open amendments is rejected with an error listing them, so the worker sees exactly what it missed. The task creator can still force-close.
- `ertangle_task_list` / task detail show amendments and their state; the TUI task panel shows an "amended" marker.

## Acceptance criteria

- Tests: amend appends and wakes; done/review rejected while open; ack then done succeeds; creator force-close; back-compat for tasks without amendments.
- `make pre-commit`, `cargo test -p ertangle-daemon -p ertangle-protocol` pass; i18n updated.
