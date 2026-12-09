# T139 — Add CLI collaboration fallback guidance for PTY and non-MCP sessions

Priority: P2 / Scope: `ertangle-daemon` (`collab.rs`), `ertangle-adapter` (`pty.rs`) / Depends on: —

Status: ready-for-agent

## Problem

`ertangle` already exposes full collaboration subcommands via its CLI (`ertangle whoami`, `sessions`, `send`, `inbox`, `wait`, `ask`, `tasks`, `task-update`, `status`, `diff`, `merge`) and injects `ERTANGLE_SESSION` and `ERTANGLE_SOCKET` into spawned session environments. However, the injected collaboration instructions in `collab.rs` only document `ertangle_*` MCP tool names.

When a session runs under `pty.rs` (`Custom(...)` agents), uses an agent without MCP support, or encounters an MCP disconnect, the agent has no prompt guidance telling it to fall back to the `ertangle` CLI subcommands.

## Evidence

- `src/main.rs:91-425`: full set of CLI coordination subcommands (`Whoami`, `Sessions`, `Send`, `Inbox`, `Wait`, `Ask`, `Tasks`, `TaskUpdate`, `Status`, `Diff`, `Merge`).
- `crates/ertangle-daemon/src/handlers/session.rs:619-622`: injects `ERTANGLE_SESSION` and `ERTANGLE_SOCKET` into `SessionSpec::env`.
- `crates/ertangle-daemon/src/collab.rs:28-40`: `general_rules` only references `ertangle_status`, `ertangle_task_update`, `ertangle_ask`, and `ertangle_peers` MCP tools.
- `crates/ertangle-adapter/src/pty.rs:89-120`: spawns PTY child process; needs explicit test coverage confirming `spec.env` (`ERTANGLE_SESSION`, `ERTANGLE_SOCKET`) is forwarded to the child shell.

## Analysis / decisions

Settled design decisions:
- Inject a single concise CLI fallback line (~25 tokens) into `collab.rs` for **all** sessions (not just PTY), so any agent can self-recover if MCP tools are absent or disconnect mid-session.
- Do not duplicate the full CLI reference; list only the core fallback commands (`ertangle sessions`, `ertangle send`, `ertangle task-update`, `ertangle status`) and note that `ERTANGLE_SESSION` / `ERTANGLE_SOCKET` are already set.
- Confirmed `crates/ertangle-adapter/src/pty.rs:121-122` already forwards all `spec.env` entries via `cmd.env(k, v)`; add an explicit test to prevent regression.

## Implementation

1. Add a concise CLI fallback line in `crates/ertangle-daemon/src/collab.rs` (when `ertangle_*` MCP tools are unavailable, use the `ertangle` CLI subcommands directly, which read `ERTANGLE_SESSION` and `ERTANGLE_SOCKET` automatically).
2. Verify `crates/ertangle-adapter/src/pty.rs` forwards `spec.env` to the PTY child and add a unit/integration test asserting `ERTANGLE_SESSION` and `ERTANGLE_SOCKET` are visible in the child environment.
3. Add unit tests in `crates/ertangle-daemon/src/collab.rs` verifying the fallback guidance is present and concise.

## Acceptance criteria

- A session without MCP tools (including PTY fallback sessions) receives clear, concise instructions to collaborate via `ertangle` CLI subcommands.
- PTY child processes reliably inherit `ERTANGLE_SESSION` and `ERTANGLE_SOCKET`.
- `cargo test -p ertangle-daemon -p ertangle-adapter` and `make pre-commit` pass.
