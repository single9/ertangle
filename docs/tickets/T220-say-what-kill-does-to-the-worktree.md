# T220: `ertangle_kill` says what happens to the worktree

Priority: P3 / Scope: daemon / Depends on: -

## Problem

`ertangle_kill` answers with `note: null` while the worktree and branch stay until the next sweep (up to 10 minutes). This looks like a leak, so agents remove them by hand.

## Evidence

- `crates/ertangle-daemon/src/handlers/session.rs`, `handle_kill`: replies `Frame::ok()`.
- `crates/ertangle-daemon/src/sweep.rs`: `SWEEP_INTERVAL` is 600 s, and `worker_check` waits while the worker has a task that is not done. A kill marks open tasks `blocked`, so such a worker is never swept.

## Analysis / decisions

- When an agent kills its own worker and the sweep would remove it (no open task, clean, merged), remove it right away and say so.
- Otherwise keep it and give the reason: open tasks, uncommitted changes, unmerged commits, or another session using the worktree.
- A kill by the user (TUI, CLI) is unchanged: the session stays in the list so it can be resumed.
- A worker on another host is unchanged.

## Acceptance criteria

- Tests: a clean merged worker is removed at once, unmerged commits, uncommitted changes and open tasks keep the worktree and the note names the reason.
