# T190: `ertangle_merge` fails for a worker that was merged before

Status: ready-for-agent

Priority: P1 / Scope: daemon merge / Depends on: -

## Problem

After a worker's branch was merged once and the idle worker was given a new task (`ertangle_task_create` with `assignee`), the next `ertangle_merge` fails with `session has no dedicated worktree branch` (`crates/ertangle-daemon/src/handlers/worktree.rs:170`), although the worktree `.ertangle/wt/<session>` and the branch `ertangle/<session>` still exist. Seen three times on 2026-12-13 with `ses_128e41deb445` and `ses_1f40c0e21cd5`; the coordinator fell back to manual rebase / cherry-pick.

## Wanted

- A reused worker can be merged any number of times. Find why the session loses its branch record after the first merge (or why the lookup rejects it) and fix the cause.
- When a task is assigned to an idle worker whose branch is behind the main workspace and has nothing unmerged, fast-forward its worktree to the main workspace first, so reused workers do not start from a stale base. Never do this when the worker has unmerged commits or a dirty tree.
- Regression tests: merge, new commit on the same worker, merge again; the fast-forward and its two refusal cases.
