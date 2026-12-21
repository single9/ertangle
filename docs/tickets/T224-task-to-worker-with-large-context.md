# T224: Warn when assigning a task to a worker with a large context

Priority: P2 / Scope: daemon, skill / Depends on: -

## Problem

Coordinators are told to reuse an idle worker for new tasks. A worker that already holds a large conversation re-reads all of it on every model call of the new task, multiplying input token usage and cost compared to spawning a fresh worker.

## Evidence

- `crates/ertangle-daemon/src/skills/ertangle-ade/SKILL.md`: told coordinators to reuse an idle worker with `ertangle_task_create` instead of spawning a new session.
- `crates/ertangle-daemon/src/collab.rs`: injected coordinator instructions ended with "Reuse an idle worker via ertangle_task_create instead of spawning a new one."
- `crates/ertangle-daemon/src/handlers/task.rs`: `handle_create` and `handle_update` assigned tasks to an idle worker without checking `Session.context`.

## Analysis / decisions

- Update both guidance texts so that reusing an idle worker is for follow-up work on the same topic (fixing review findings, continuing the same ticket), and unrelated tasks go to a new worker. Keep them short, fixed English.
- When a task is created for or assigned to an existing session (via `ertangle_task_create` or `ertangle_task_update` from an agent) whose `context.used` is at or above `LARGE_CONTEXT_ASSIGN_THRESHOLD` (100,000 tokens), append a short English note to the reply (`assignee context is <tokens> tokens: every call of this task re-reads it. For unrelated work a new worker is cheaper.`). The task is still assigned.
- Omit the note when context is unknown, below the threshold, self-assigned, human-initiated, or on `ertangle_spawn` (a new session).
- Forward `note` in `ertangle_task_update` MCP responses so callers see the assignment note.

## Acceptance criteria

- Tests: note present at/above the threshold, absent below it and when context is unknown, task assigned in both cases.
