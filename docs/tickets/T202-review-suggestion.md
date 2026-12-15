# T202: Suggest a code review in `TASK_DONE` for large or sensitive diffs

Status: done

Priority: P2 / Scope: daemon, tui / Depends on: -

## Problem

When automatic review does not trigger (for example `[review] mode = "off"`, or `mode = "on_review"` when a worker transitions a task directly to `done`), workers report `TASK_DONE` after large changes or edits to sensitive paths and coordinators often merge without asking the user whether to review first.

## Evidence

- `crates/ertangle-daemon/src/config.rs:1009-1095`: `ReviewCfg` and `ReviewSuggestCfg` (`min_lines`, `paths`, `merge_local`), plus `config_set` validation at `crates/ertangle-daemon/src/config.rs:1770-1810`.
- `crates/ertangle-daemon/src/review_suggest.rs`: `suggest_review` evaluating worktree diff against merge-base with main `HEAD`, excluding `.ertangle` and lock/generated files from line counts.
- `crates/ertangle-daemon/src/mcp.rs:1683-1755`: `ertangle_task_update` appends `REVIEW_SUGGESTED` via `append_review_suggestion` for both local and remote parent reports.
- `crates/ertangle-daemon/src/collab.rs:145` and `crates/ertangle-daemon/src/skills/ertangle-ade/SKILL.md:38`: coordinator rule for `REVIEW_SUGGESTED`.
- `crates/ertangle-tui/src/settings.rs`: `ReviewSuggestMinLines` and `ReviewSuggestPaths` in `:settings`, with exact-match ordering in `sub_visible`.

## Analysis / decisions

- `[review.suggest]` is independent of `[review].mode` and uses OR semantics (`min_lines > 0` reached OR any changed file matches `paths`).
- Project config overrides global per field (`min_lines = 0` or `paths = []` disables the corresponding global threshold).
- Only sessions with a worktree branch are evaluated; git/diff failures log a warning and send the plain `TASK_DONE` report without failing the task update.
- **Not confirmed / cross-host limitation**: A cross-host worker reporting via `remote_parent_of_unknown_task` cannot see the origin board's `review_verdict`, so a re-report after approval still carries the `REVIEW_SUGGESTED` hint.

## Implementation

- Added `ReviewSuggestCfg` (`min_lines`, `paths`) to `ReviewCfg` and `config_set` support in `crates/ertangle-daemon/src/config.rs`.
- Added `crates/ertangle-daemon/src/review_suggest.rs` to compute non-generated diff line counts and glob matches across committed, uncommitted, and untracked changes (handling renames and binary files).
- Wired `append_review_suggestion` into both local and remote parent report paths in `crates/ertangle-daemon/src/mcp.rs` for `status = "done"` when not already `Approve`.
- Added coordinator guidance in `crates/ertangle-daemon/src/collab.rs` and `crates/ertangle-daemon/src/skills/ertangle-ade/SKILL.md`.
- Added `ReviewSuggestMinLines` and `ReviewSuggestPaths` to `:settings` in `crates/ertangle-tui/src/settings.rs` and fixed `sub_visible` exact-match ordering.

## Acceptance criteria

- Unit tests cover config layering/`config_set`, `review_suggest` matrix (unset, lines, paths, both, neither, lockfiles, renames, binary, untracked, no-branch, diff failure), `mcp.rs` handler (`local`, `remote`, `diff failure`, `held_for_review`, `Approve`, `Blocked`), `report_dedupe`, and TUI settings editing (`50`, `0`, `100`, shortening `paths`).
- `docs/CONFIG*` and `docs/TUI-GUIDE*` updated and kept in sync; `make pre-commit` and `ertangle check` pass.
