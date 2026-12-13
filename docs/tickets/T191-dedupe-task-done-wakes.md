# T191: One wake per task completion

Status: ready-for-agent

Priority: P1 / Scope: daemon bus, MCP / Depends on: -

## Problem

A finished task reaches the coordinator several times, and every copy wakes it for a full turn:

- the worker reports through `ertangle_task_update(status="done", report=...)` and then also sends `TASK_DONE <id> ...` itself;
- after a handoff the message addressed to the old coordinator is forwarded as a third copy;
- the unread reminder then fires for a message that was already delivered inside the turn.

On 2026-12-13 this cost the coordinator at least three empty turns.

## Wanted

- For one task and one recipient, only the first `TASK_DONE <task_id>` / `TASK_BLOCKED <task_id>` wakes; later copies (same task id, task still in that state) land in the inbox without waking, or are dropped when the body is identical. Decide which and document it in `docs/DESIGN.md`.
- A forwarded copy of a message the new session already received is not delivered again.
- The unread reminder does not count messages that were injected into the recipient's conversation.
- Worker guidance (the fixed English agent-facing text): report with `ertangle_task_update(..., report=)` only; do not also send `TASK_DONE`.
- Tests for each rule, including that a genuinely new report (task reopened and finished again) still wakes.
