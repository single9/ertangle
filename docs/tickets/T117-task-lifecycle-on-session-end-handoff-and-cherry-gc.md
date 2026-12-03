# T117: Task Lifecycle on Session End/Handoff, Stale Flags in `task_list`, and Patch-Equivalent Worktree GC

Status: ready-for-agent

Priority: P2 / Scope: `ertangle-daemon` (`lib.rs`, `handoff.rs`, `handlers/session.rs`, `mcp.rs`, `git.rs`) / Depends on: T115

## Problem

Reported by `coordinator/dff9` (`tiya-and-eagle-assets`):

1. **Tasks stay `doing` forever when assignee dies**: When a worker session ends (`Failed` or `Exited`, e.g. 5-hour quota limit or daemon restart), its `doing` tasks remain `doing` with a dead assignee indefinitely.
2. **Coordinator handoff drops open tasks**: `build_handoff_brief` only lists tasks where `assignee == old_session`, omitting open tasks where `created_by == old_session`. Same-role handoff also does not transfer `created_by` / `assignee` of open tasks to the successor session, so successor coordinators finish work inline without knowing about or closing the original board tasks.
3. **`ertangle_task_list` does not flag dead assignees/creators**: Callers cannot tell at a glance whether a `todo`/`doing` task's `assignee` or `created_by` session has ended (`failed`/`exited`/archived).
4. **Cherry-picked branches misreported as unmerged in worktree GC**: `gc_block_reason` checks `git merge-base --is-ancestor <branch> HEAD` only. Branches whose commits were cherry-picked (identical patch-id on `HEAD`) are flagged as `"尚未合併"` and linger forever.

## Evidence

- `crates/ertangle-daemon/src/lib.rs:785`: Session transition to `Exited | Failed` does not update open `doing` tasks or notify the task creator / handoff successor.
- `crates/ertangle-daemon/src/handoff.rs:66-70`: `build_handoff_brief` filters only `t.assignee.as_deref() == Some(s.id.as_str())`.
- `crates/ertangle-daemon/src/handlers/session.rs:1396-1424`: Only worker→coordinator promotion updates tasks; same-role handoff does not transfer `created_by`/`assignee` on open tasks.
- `crates/ertangle-daemon/src/mcp.rs:1437-1485`: `task_list_json` does not include assignee/creator liveness metadata.
- `crates/ertangle-daemon/src/git.rs:1278-1282` and `1308-1311`: `gc_block_reason` only runs `merge-base --is-ancestor`, and `remove_worktree` uses `branch -d` (which fails on cherry-picked branches unless `-D` is used after patch-equivalence verification).

## Analysis / decisions

- **On session end (`Failed` / `Exited`)**: Flip open `Doing` tasks assigned to the ended session to `Blocked` (keeping `assignee` for traceability or clearing? Keep `assignee` so the user/coordinator sees who failed, and flip status `Doing -> Blocked`), and notify `created_by` (following `handed_off_to` chain to the live successor) with `TASK_BLOCKED <task_id> assignee <label> ended (<status>)`.
- **On same-role handoff**: Transfer open (`!= Done`) tasks where `assignee == old_id` (to `new_id`) and `created_by == old_id` (to `new_id`), and include both assigned and created open tasks in `build_handoff_brief`.
- **In `ertangle_task_list`**: Enrich each task JSON with `assignee_dead: bool` (true when `assignee` is `Some` and session is missing or `!status.is_live()`) and `creator_dead: bool` (same for `created_by`).
- **In `git.rs`**: Add a helper `is_branch_merged(main_repo, branch)`: returns `true` if `git merge-base --is-ancestor <branch> HEAD` succeeds, OR if `git cherry HEAD <branch>` succeeds and has no output lines starting with `+`. When `gc_block_reason` returns `None` (clean and merged via ancestry or `git cherry`), `remove_worktree` may delete the branch with `-D` (since `git branch -d` refuses patch-equivalent cherry-picked branches).
- Not confirmed / out of scope: auto-discarding dirty worktrees with stale staged changes (must still require explicit force/manual prune to avoid data loss).

## Implementation

1. **`crates/ertangle-daemon/src/lib.rs`** (session exit/failure path):
   - When a session transitions to `Failed` or `Exited`, flip its `TaskStatus::Doing` tasks to `TaskStatus::Blocked`, emit `Event::TaskChanged`, and notify `created_by` (resolving `handed_off_to` chain via existing routing) with `TASK_BLOCKED <task_id> assignee <label> ended (<status>)`.
2. **`crates/ertangle-daemon/src/handoff.rs` & `crates/ertangle-daemon/src/handlers/session.rs`**:
   - Include open tasks where `created_by == Some(s.id)` in `build_handoff_brief` (clearly grouped or labeled).
   - On same-role handoff, transfer `assignee` and `created_by` on unfinished (`!= Done`) tasks from `old_id` to `new_id` and emit `Event::TaskChanged`.
3. **`crates/ertangle-daemon/src/mcp.rs`**:
   - In `task_list_json`, add `assignee_dead` and `creator_dead` booleans (and keep `ertangle_task_list` tests updated).
4. **`crates/ertangle-daemon/src/git.rs`**:
   - Add `is_branch_merged(main_repo, branch)` using `merge-base --is-ancestor` with fallback to `git cherry HEAD <branch>` (no `+` lines => merged).
   - Use `is_branch_merged` in `gc_block_reason`, and in `remove_worktree` allow `-D` when `force` or `is_branch_merged` is true.
5. Add unit tests in `crates/ertangle-daemon/src/tests.rs` and `crates/ertangle-daemon/src/git.rs` (or `mcp.rs`) for all four behaviors.

## Acceptance criteria

- Ending a session with a `doing` task flips it to `blocked` and notifies the creator (or its handoff successor).
- Handoff transfers open assigned/created tasks to the successor and includes them in the handoff brief.
- `ertangle_task_list` includes `assignee_dead` and `creator_dead` flags.
- `gc_block_reason` treats a cherry-picked branch (`git cherry HEAD <branch>` has no `+` commits) as merged, and `remove_worktree(..., false)` removes it cleanly.
- `make pre-commit` and `cargo test --workspace` pass.
