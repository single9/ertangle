# T221: The spawn reply names what the worktree shares with the main workspace

Priority: P3 / Scope: daemon / Depends on: -

## Problem

A spawner is not told that `.env*` files are linked into the new worktree and that `CARGO_TARGET_DIR` is shared. A coordinator told a worker that there was no `.env`, so its database tests were never run.

## Evidence

- `crates/ertangle-daemon/src/git.rs`, `provision_worktree_deps_with_paths`: links files and records them in `.ertangle/provisioned_links`.
- `crates/ertangle-daemon/src/handlers/session.rs`, `launch_session`: sets `CARGO_TARGET_DIR`. The spawn note mentions neither.

## Analysis / decisions

- Add `linked=<paths>` and `CARGO_TARGET_DIR=<path>` to the note, in the style of `kind=` and `model=`. Names only, never contents. Long lists are cut with a count.
- Show the value the agent really gets: `[agents.*] env` overrides the shared directory.
- Not added to the collaboration instructions, which every session pays for.

## Acceptance criteria

- Tests: the note lists linked files and the cargo directory, and is unchanged when there is nothing to report.
