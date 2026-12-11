# T167: Warn on assigning tasks to unreachable sessions; explain why a worker ended

Status: ready-for-agent

Priority: P1 / Scope: ertangle-daemon (task board handlers, bus wake, spawn reply, session-end task notice, quota_watch) / Depends on: none

## Problem

Observed 2026-12-11 while coordinating T161:

1. A task was assigned (`ertangle_task_update` / `task_create` with `assignee`) to a worker that was already over its cost budget. The call returned `ok`, the worker was never woken (`bus.rs` refuses auto-wake for `over_budget`), and the task sat in `todo` until the user asked for progress. The coordinator only learned about it when a later `ertangle_send` returned "收件者已超過成本上限 over_budget，拒絕自動喚醒".
2. A freshly spawned worker ended with `TASK_BLOCKED <task> assignee <label> ended (limited)` (`lib.rs` ~L1079, `Event::SessionLimited`) before writing any code. The message did not say which agent/model was chosen, which limit was hit, or when it resets, and the spawn reply had not said which agent was picked either.

## Evidence

- `crates/ertangle-daemon/src/bus.rs` ~L248: over_budget wake refusal note (only on send).
- `crates/ertangle-daemon/src/lib.rs` ~L918, ~L1079: session-end reason mapping and the `TASK_BLOCKED ... ended ({reason})` body.
- `crates/ertangle-daemon/src/quota_watch.rs`: spawn gate / fallback selection.

## Decisions

- **Assignment check.** When `task_create` / `task_update` sets an assignee that is over budget, ended, or otherwise cannot be woken, the call still records the assignment but returns a warning in its reply (`note`) naming the reason and suggesting reassignment or spawning a new worker. Same for tasks unblocked by `depends_on` whose assignee cannot be woken: notify the task creator with `TASK_BLOCKED <id> assignee <label> unreachable (<reason>)`.
- **Spawn reply** always includes the chosen agent kind and model (`note`: `kind=claude model=... (quota ...)`), including when chosen by `worker_order` or fallback.
- **Ended-limited message** includes agent kind, model, the limit hit (budget / quota window name / rate-limit text from the adapter when available) and reset time when known, e.g. `TASK_BLOCKED <id> assignee <label> ended (limited: codex 30d 97%, resets 1d19h)`.
- **Early limit = bad pick.** If a worker hits a quota limit before its first commit / within its first turn, set the task back to `todo` with no assignee instead of leaving it bound to a dead session, so the coordinator can reassign without cleanup.

- **Finished workers free their child slot.** A worker that sent `TASK_DONE` (or whose task moved to `done` via `task_update` with `report`) and then went idle no longer counts toward the parent's `max_children`. Observed 2026-12-11: after T171's worker reported done, spawning the next worker failed with "已達直接子 agent 數量上限 max_children" until the coordinator ran `ertangle kill` on it. Do not kill the session automatically (the coordinator may still reuse it via `task_create`); only exclude it from the count, and count it again if it is reassigned and becomes busy.

## Acceptance criteria

- Tests for each of the five decisions (over-budget assignee warning, unblock-to-unreachable notice, spawn note contents, limited-exit message contents and early-limit unassignment, finished workers excluded from `max_children`).
- `make pre-commit` and `cargo test -p ertangle-daemon` pass.
