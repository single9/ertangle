# T174: Queue `ertangle check` runs that share a cargo target directory

Status: ready-for-agent

Priority: P2 / Scope: `src/cmd/check.rs` (Rust check path), docs / Depends on: none

## Problem

When several worker worktrees share one `CARGO_TARGET_DIR` and run `ertangle check` (or `cargo test`) at the same time, doctests fail with `E0463 can't find crate` because one cargo run rewrites the rlibs while another run's rustdoc is reading them. During T163–T173 every worker hit this and had to explain the failure away as "env, not code". Cargo's own build-directory lock does not cover the rustdoc phase.

## Decisions

- `ertangle check` takes an exclusive advisory file lock before running the Rust steps (clippy + `cargo test`) and holds it until they finish. Other `ertangle check` runs on the same target dir wait in line (queue), they do not fail.
- Lock file: `<target_dir>/.ertangle-check.lock`. Resolve the target dir from `CARGO_TARGET_DIR`, else `cargo metadata --format-version 1 --no-deps` `target_directory`, else `<project>/target`. Different target dirs never block each other.
- Use the std `File::lock()` (stable since Rust 1.89) if the toolchain allows; otherwise a small existing crate. No `unsafe`.
- While waiting, print one line (stderr) such as `waiting for another ertangle check on <target_dir> (pid N)…`; write the holder's pid into the lock file for that message. The lock is released automatically if the holder dies (advisory flock), so no stale-lock cleanup is needed.
- Optional timeout via `ERTANGLE_CHECK_LOCK_TIMEOUT` seconds (default: wait forever). On timeout, fail with a clear message.
- Non-Rust project checks are unchanged.
- Update AGENTS.md / ertangle-ade SKILL.md where they tell workers to verify with `ertangle check`: say that concurrent checks are queued, and that workers should prefer `ertangle check` over raw `cargo test` for this reason.

## Acceptance criteria

- Unit tests: target-dir resolution precedence; two lock acquisitions on the same path serialize (second waits until first drops); different paths do not block; timeout error path.
- `make pre-commit` passes; CHANGELOG entry.
