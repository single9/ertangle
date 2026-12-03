# T115: Task `project_root` Scoping, `ertangle_spawn` Rollback, and `TaskDelete`

Status: ready-for-agent

Priority: P2 / Scope: `ertangle-core`, `ertangle-protocol`, `ertangle-daemon` (incl. MCP) / Depends on: T99

## Problem

The shared task board accumulates orphaned `todo` tasks and leaks tasks across projects:

1. **Orphan `todo` tasks on failed `ertangle_spawn`**: When a coordinator calls `ertangle_spawn(..., task_title=...)`, `mcp.rs` creates the task (`assignee: None`, `status: Todo`) *before* calling `Request::Spawn`. If `Request::Spawn` fails (quota exhausted, user rejection, invalid model/effort, worktree error), the error propagates immediately without deleting the pre-created task. Retries produce duplicate unassigned `todo` entries.
2. **No `project_root` on `Task`**: `Task` does not record which project it belongs to. Callers (TUI `in_scope`, MCP `ertangle_task_list`) can only infer the project from `assignee`/`created_by` sessions; once those sessions are archived or removed, tasks from other projects leak into the current project.
3. **No task deletion and oversized `ertangle_task_list` payloads**: There is no `TaskDelete` request/event to clean up accidental or failed-spawn tasks, and `ertangle_task_list` returns every historical `done` task across all projects (including full prompt `detail` text), inflating agent context by hundreds of kilobytes.

## Evidence

- `crates/ertangle-daemon/src/mcp.rs:972-1007`: `Request::TaskCreate` runs before `Request::Spawn`, with `?` early-return on spawn failure and no rollback.
- `crates/ertangle-core/src/lib.rs:563-575`: `pub struct Task` has no `project_root` field.
- `crates/ertangle-daemon/src/mcp.rs:833-838` and `1356-1381`: `ertangle_task_list` dumps all `state.tasks` across all projects and all statuses.

## Analysis / decisions

- Keep `project_root: Option<String>` with `#[serde(default)]` on both `Task` and `Request::TaskCreate` so existing event logs and snapshots deserialize without migration.
- Roll back newly created tasks in `ertangle_spawn` using `Request::TaskDelete` whenever `Request::Spawn` fails (only when the task was created by `task_title`, never when the caller passed an existing `task_id`).
- Add `include_done` (default `false`) and `all_projects` (default `false`) parameters to `ertangle_task_list` so default agent queries stay compact and project-scoped, while still allowing full inspection when requested.
- Add `ertangle_task_delete` MCP tool so coordinators/users can clean up cancelled or accidental tasks.
- Not confirmed / deferred: automatic GC of old `done` tasks in `sweep.rs` is out of scope for this ticket to avoid silently erasing audit history before retention policy is decided.

## Implementation

1. **`ertangle-core`** (`crates/ertangle-core/src/lib.rs`):
   - Add `#[serde(default)] pub project_root: Option<String>` to `Task`.
   - Add `Event::TaskDeleted { id: TaskId }` and handle it in `State::apply` by removing `id` from `self.tasks` (and removing `id` from any remaining tasks' `depends_on`? Keep simple: `self.tasks.remove(&id);`).
2. **`ertangle-protocol`** (`crates/ertangle-protocol/src/lib.rs`):
   - Add `#[serde(default)] pub project_root: Option<String>` to `Request::TaskCreate`.
   - Add `Request::TaskDelete { id: TaskId }`.
3. **`ertangle-daemon`**:
   - `handlers/task.rs` & `handlers/mod.rs`:
     - In `handle_create`, accept `project_root: Option<String>`, falling back to the `project_root()` of `assignee` or `created_by` session when `None`.
     - Add `handle_delete` that checks the task exists (returning `Frame::error` if missing), emits `Event::TaskDeleted { id }`, and replies `Frame::ok_note`.
   - `mcp.rs`:
     - In `ertangle_spawn`, track `created_new_task: bool`; if `Request::Spawn` returns `Err` or non-Ok `Frame`, invoke `Request::TaskDelete` on `bound_task_id` before returning the error.
     - In `ertangle_task_list`, support optional `include_done: bool` (default `false`) and `all_projects: bool` (default `false`), filtering by caller session's `project_root()` when `all_projects` is `false`.
     - Add `ertangle_task_delete` tool calling `Request::TaskDelete`.
4. Update any other workspace struct literals / exhaustive matches for `Task`, `Request::TaskCreate`, `Request::TaskDelete`, and `Event::TaskDeleted` so `cargo test` and `make pre-commit` pass cleanly.

## Acceptance criteria

- `Task` stores `project_root` (inferred from session if omitted) and deserializes legacy snapshots without `project_root`.
- `Request::TaskDelete` and `Event::TaskDeleted` remove a task from daemon and replayed state.
- Failed `ertangle_spawn` with `task_title` leaves zero orphaned tasks on the board; passing an existing `task_id` does not delete it on failure.
- `ertangle_task_list` defaults to current project's non-done tasks, and supports `include_done: true` and `all_projects: true`.
- Unit tests cover all new behavior and `make pre-commit` + `cargo test` pass.
