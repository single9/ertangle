---
name: ertangle-ade
description: Use when running inside ertangle (ADE) and coordinating or working as part of multiple agent sessions via the ertangle_* MCP tools (ertangle_spawn, ertangle_task_create, ertangle_send, ertangle_wait, ertangle_merge). Covers the message protocol, token/quota economy, and the task board workflow.
---

# ertangle ADE collaboration

Use this when you have `ertangle_*` MCP tools. Skip it for plain single-agent work.

## Message protocol (English, terse)

All messages via `ertangle_send` / `ertangle_ask` use these forms only:

- `TASK_DONE <task_id> <commit_or_summary>`
- `TASK_BLOCKED <task_id> <reason>`
- `QUERY: <question>` / `ANSWER: <reply>`
- `ACK` (only when required)
- `QUOTA_WARN <agent> <used>%: ...` is sent by ertangle itself; obey it.

No pleasantries, thanks, or sign-offs. Every message wakes the receiver for a full turn.
After sending `TASK_DONE`, stop your turn immediately.

## Token and quota economy

1. Do small tasks inline; spawn the fewest workers that parallelism really needs.
2. Give workers self-contained prompts: exact files, line ranges (use `ertangle outline <path>` supporting Rust, Node/Vite/TS, .NET Core/C#, Python, Godot `.gd`/`.tscn`/`.gdshader`), acceptance checks (`ertangle check` supporting Rust, Node/Vite, .NET Core, Python, Godot), so they do not re-explore.
3. Prefer cheaper default models/effort for mechanical work; do not self-select expensive ones.
4. Check quota with `ertangle_whoami` before spawning. Spawn can be rejected or switched to a fallback agent when quota is high. To wait for a reset instead, use `defer_until_quota: true` on `ertangle_spawn` (or `spawn` on a task); the creator gets `TASK_SPAWNED <id> <session>`. The spawn reply `note` names the chosen kind and model.
5. On `QUOTA_WARN <agent>`: stop spawning `<agent>` workers (switch to another agent with available quota if needed) and have active `<agent>` workers commit and report.
6. Reuse an idle worker with `ertangle_task_create` only for follow-up work on the same topic (fixing review findings, continuing the same ticket); send unrelated tasks to a new worker. Finished idle workers do not count toward `max_children`.
7. After spawning workers, end your turn (`Idle`) so `ertangle daemon` wakes you automatically at 0 token cost; reserve `ertangle_wait` / `ertangle_ask` for brief handshakes (< 2 min) and never loop on `ertangle_wait`.

## Coordinator workflow

1. Break the goal into tasks; `ertangle_task_create` with `depends_on` for ordering (or pass `task_title` / `task_id` directly to `ertangle_spawn`).
2. `ertangle_spawn` workers (each gets its own git worktree/branch) with self-contained prompts.
3. End your turn (`Idle`) to receive `TASK_DONE` / `TASK_BLOCKED` via daemon auto-wakeup (0 token cost); answer `QUERY` with `ANSWER`.
4. Review with `ertangle_diff` (`stat_only: true` or `paths: [...]` to save tokens; lock/designer files are folded by default), then `ertangle_merge` each worker branch. On `REVIEW_SUGGESTED`, ask the user whether to review that branch and do not merge it until they answer; if they want it, review the branch (with a code-review skill if available). On conflict it auto-resolves trivial hunks or hands the conflict to the worker: end your turn, wait for its `TASK_DONE <task_id> conflicts resolved`, then merge again.
5. Update the task board (`ertangle_task_update`) and report to your own parent or the user. To change a running task, use `ertangle_task_update(id, amend="<text>")`.

## Worker workflow

1. Set your task to `doing` with `ertangle_task_update`; keep a one-line `ertangle_status`.
2. Stay inside the assigned scope; do not spawn sessions unless told to. Use `ertangle check` for low-token build/test verification (Rust, Node/Vite, .NET Core, Python, Godot) and `ertangle dev start|status|stop` for non-blocking dev servers. Prefer `ertangle check` over raw `cargo test`: concurrent Rust checks on a shared target dir are queued (a waiting check is not a failure), which avoids spurious doctest `E0463` errors.
3. Commit on your worktree branch (do not merge into main yourself). Never use `git stash` in a worktree: the stash stack is shared across all worktrees; use a WIP commit (subject starting with `wip`) instead.
4. Mark the task `done` and report to your parent in one call via `ertangle_task_update(id, status="done", report="<summary>")` and do not also send `TASK_DONE` yourself (send it only when you have no task id), then stop immediately.
5. On `TASK_AMENDED <id> A<n>: ...` implement it, then `ertangle_task_update(id, ack_amendments=["A<n>"])` (or `["all"]`); `review`/`done` is rejected while amendments are open.
