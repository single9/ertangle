# T116: TUI Task Project Scoping, Focused `Bus / Tasks` Panel, and `:task` Command Guard

Status: ready-for-agent

Priority: P2 / Scope: `ertangle-tui`, `locales/` / Depends on: T115

## Problem

1. **Cross-project task leakage in TUI**: `in_scope()` in `crates/ertangle-tui/src/tasks.rs` infers a task's project from `assignee`/`created_by` sessions and returns `true` when `roots.peek().is_none()`. Once a session from another project is archived or removed, its tasks leak into the current project's views. Meanwhile, `open_task_count()` ignores `in_scope()` completely.
2. **Noisy bottom-right `Bus / Tasks` pane**: `draw_bus()` renders `visible_task_ids(app)` (all statuses, including `done` and stale `todo`), duplicating the dedicated `Tasks` view and crowding out live inter-agent Bus messages.
3. **`:task list` creates a task titled `"list"`**: In `crates/ertangle-tui/src/commands.rs`, `"task" if !rest.is_empty()` treats every argument as a new task title, so typing `:task list` creates a blank `todo` task named `"list"`.
4. **No way to delete tasks in TUI**: Accidental or obsolete tasks cannot be deleted from the Tasks view.

## Evidence

- `crates/ertangle-tui/src/tasks.rs:35-48`: `in_scope()` falls back to `roots.peek().is_none()`.
- `crates/ertangle-tui/src/tasks.rs:66-72`: `open_task_count()` does not call `in_scope()`.
- `crates/ertangle-tui/src/draw.rs:2812-2848`: `draw_bus()` displays `visible_task_ids(app)` up to `inner_h / 2`.
- `crates/ertangle-tui/src/commands.rs:923-934`: `:task <rest>` unconditionally sends `Request::TaskCreate`.

## Analysis / decisions

- Bottom-right `Bus / Tasks` panel follows the focused-active design (Option A): keep `pending_questions` and `pending_permissions` pinned at the top, show only active/attention-needed tasks (`Doing`, `Review`, `Blocked`) in the Tasks section, and omit the Tasks section (and its divider) completely when there are no active tasks so Bus messages get the full space. Full task history remains in the dedicated `Tasks` view.
- For legacy tasks with `project_root == None`, `in_scope()` should only treat them as unscoped/visible when both `assignee.is_none()` and `created_by.is_none()` (human-created without session); if a task references a session ID that no longer exists in `app.state.sessions`, treat it as out-of-scope when `app.scope_here` is enabled.

## Implementation

1. **`crates/ertangle-tui/src/tasks.rs`**:
   - Update `in_scope(app, t)` to check `t.project_root` first; for legacy tasks without `project_root`, avoid leaking tasks whose `created_by`/`assignee` session was archived.
   - Update `open_task_count(app)` to filter with `in_scope(app, t)`.
   - Add `active_bus_task_ids(app)` returning `in_scope` tasks with status `Doing | Review | Blocked`, ordered by status group then `updated_ms` descending.
   - Add `delete_selected_task(app, writer)` sending `Request::TaskDelete` (bound to `x` in Tasks view and/or `:task-delete`, updating the Tasks view footer hint and i18n catalogs).
2. **`crates/ertangle-tui/src/draw.rs`**:
   - Update `draw_bus()` to use `crate::tasks::active_bus_task_ids(app)` instead of `visible_task_ids(app)`.
3. **`crates/ertangle-tui/src/commands.rs`**:
   - Handle `"task"` when `rest.is_empty()` or `rest.eq_ignore_ascii_case("list")` by switching to `CenterView::Tasks` (same as `:tasks`) instead of creating a task.
   - Pass `project_root: Some(app.home_project.clone())` in `Request::TaskCreate` when creating a task via `:task <title>`.
   - Support `:task-delete` calling `crate::tasks::delete_selected_task`.
4. **i18n & Tests**:
   - Run `make i18n-extract`, fill `locales/en.po` if any new strings were added, and verify with `make i18n-check`.
   - Add unit tests in `crates/ertangle-tui/src/tests.rs` for `in_scope`, `open_task_count`, `active_bus_task_ids` / `draw_bus`, and `:task list` / `:task-delete`.

## Acceptance criteria

- Tasks from other projects (both new with `project_root` and legacy with archived sessions) do not appear in the current project's Tasks view, `Bus / Tasks` pane, or header `open_task_count` when `scope_here` is true.
- Bottom-right `Bus / Tasks` pane shows only `Doing`, `Review`, and `Blocked` tasks; `Todo` and `Done` tasks are excluded, and the tasks section + divider are omitted when none are active.
- `:task` and `:task list` switch to the Tasks view without creating a task; `:task <title>` sets `project_root`.
- Selected tasks can be deleted from the Tasks view.
- `make pre-commit` and `cargo test -p ertangle-tui` pass.
