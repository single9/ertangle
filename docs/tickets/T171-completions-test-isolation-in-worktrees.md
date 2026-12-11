# T171: tests/completions.rs fails inside agent worktrees

Status: ready-for-agent

Priority: P2 / Scope: `tests/completions.rs` (and any shared test helper it uses), possibly config discovery in ertangle-daemon / Depends on: none

## Problem

Three different workers (T162, T164, T165) reported `tests/completions.rs` failing in their worktrees with "agent 'claude' is not configured for role 'worker'; refusing to spawn unconfigured agent" (`crates/ertangle-daemon/src/config.rs` ~L2126), while the same test passes on main. Each worker spent time deciding whether it caused the failure.

## Evidence

- `tests/completions.rs` ~L25-27 already isolates `XDG_RUNTIME_DIR`, `XDG_STATE_HOME`, `XDG_CONFIG_HOME`.
- Worktrees live under `.ertangle/wt/<session>/` inside the main repo; project config discovery (`.ertangle/config.toml` or similar, walked upward from cwd) may pick up the main repo's or the worktree's project config, or env vars inherited from the agent session (e.g. `ERTANGLE_*`) may leak into the child process.

## Decisions

- Find the actual leak (cwd-based project config discovery vs inherited env) and fix the test: run the spawned binary with a temp cwd outside any repo and `env_clear()` plus an explicit allowlist (`PATH`, `HOME` → temp, the XDG vars), or pass an explicit config path.
- If the leak is in product code (e.g. project config found by walking past a worktree boundary when it should not), fix it there and add a unit test.

## Acceptance criteria

- The test passes when run from inside a worktree under `.ertangle/wt/` and with typical `ERTANGLE_*` session env vars set (add a regression test that simulates this).
- `make pre-commit` and `cargo test --test completions` pass.
