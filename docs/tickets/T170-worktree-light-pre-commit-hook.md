# T170: Light pre-commit checks on worker worktree branches

Status: ready-for-agent

Priority: P2 / Scope: scripts (`pre-commit.sh`, `setup-hooks.sh`), docs (AGENTS.md checklist, ertangle-ade skill text if it mentions WIP commits) / Depends on: none

## Problem

Workers are told to commit early (WIP commits) so progress survives interruption, but the repo pre-commit hook runs the full `cargo fmt --check` + `clippy -D warnings` + i18n check on every commit. The T165 worker reported the hook rejected its intermediate commits, so it committed everything once at the end and the interruption safety was lost.

## Decisions

- `scripts/pre-commit.sh` detects a worker worktree branch (`ertangle/ses_*`, or a `.git` file pointing into `.ertangle/wt/`) and then runs only `cargo fmt` checks on staged Rust files (fast). Full checks still run on other branches.
- Commits whose subject starts with `wip` / `WIP` on worker branches skip even the fmt check.
- The full checks move to merge time: the coordinator's merge verification (`ertangle check` / task contract `verify_cmd`) and CI remain the gate. Document this in AGENTS.md's pre-commit checklist (workers must still run `make pre-commit` before reporting done).
- An env override `ERTANGLE_FULL_HOOK=1` forces full checks on worker branches.

## Acceptance criteria

- Shell tests (or a small Rust/integration test invoking the script in a temp repo) for: main branch full checks; worker branch light checks; wip skip; override.
- AGENTS.md updated (English); `make pre-commit` passes.
