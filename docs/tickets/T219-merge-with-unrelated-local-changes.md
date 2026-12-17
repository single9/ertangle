# T219: Merge a worker while the main workspace has unrelated local changes

Priority: P2 / Scope: daemon (git, cross-host merge) / Depends on: -

## Problem

`ertangle merge` refuses as soon as the main workspace has any uncommitted change. A coordinator that edits a document while a worker runs has to commit or stash first, or merge with plain `git` and bypass ertangle.

## Evidence

- `crates/ertangle-daemon/src/git.rs`, `merge_worktree_strategy_with`: `has_uncommitted(main_repo)` fails the merge.
- `crates/ertangle-daemon/src/xhost_spawn.rs`, `merge_fetched_ref`: same check for a branch fetched from another host.
- `git.rs`, squash strategy: a conflict is undone with `git reset --hard HEAD`, which would delete local changes once they are allowed.
- `merge_fetched_ref` undoes a failed squash with `git merge --abort`, which does nothing because a squash has no `MERGE_HEAD`.

## Analysis / decisions

- Compare the changed paths of the branch (`git diff --name-only HEAD...<branch>`, plus what is still uncommitted in the worktree) with the dirty and untracked paths of the main workspace. Refuse only on overlap and name the paths. A file and a directory of the same name overlap.
- Git overwrites ignored files without asking, so a file the branch adds that already exists untracked or ignored also counts as overlap.
- Staged changes would be committed together with a squash, and git refuses them for a real merge. Refuse them by name unless the merge is a fast-forward (always the case for the local rebase strategy).
- Undo failed merges with `git reset --merge` or `--abort`, never with `--hard`. Disable `merge.autoStash` for these merges.
- A merge, rebase, cherry-pick or revert in progress is refused for local and fetched branches. The dirty check used to hide the missing cases.
- Merged outside ertangle: no ticket needed. `is_branch_merged` accepts a branch that is an ancestor of `HEAD` or whose commits all have an equivalent patch there, and the sweep, `prune` and `rm` all use it. Task status does not depend on the merge. Not covered: several commits squashed into one outside ertangle, which git cannot recognise.

## Acceptance criteria

- Tests: unrelated dirty file with fast-forward, three-way merge, squash and rebase, the file is kept and not committed.
- Tests: an overlapping dirty file, an untracked file and an ignored file the branch adds are refused with the path in the message, and stay unchanged.
- Test: a squash conflict keeps unrelated local changes.
- Test: staged changes are refused for squash and kept by a fast-forward.
- Test: the same rules for a fetched branch.
