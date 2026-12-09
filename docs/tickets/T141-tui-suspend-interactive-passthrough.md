# T141 — Suspend-TUI interactive passthrough for native CLI login and setup

Priority: P3 / Scope: `ertangle-tui` (`lib.rs`, `commands.rs`, `input.rs`), `ertangle-protocol` (`lib.rs`), `ertangle-daemon` (auth refresh handler) / Depends on: —

Status: ready-for-agent

## Problem

When a user needs to run a native interactive CLI workflow—such as `/login`, OAuth device-code prompts, account switching, or interactive configuration menus for Claude Code, Codex, OpenCode, Copilot, or Antigravity—the structured TUI and text-stream PTY adapter cannot render full-screen interactive terminal UIs. Users must currently detach or open a separate terminal window.

Embedding a full VT emulator inside Ratatui would add significant rendering and input-routing maintenance overhead. A lightweight suspend-and-restore escape hatch (similar to Vim `:!cmd`) solves the interactive setup need without taking on terminal-emulator complexity.

## Evidence

- `crates/ertangle-tui/src/lib.rs:197-257`: TUI lifecycle manages `enable_raw_mode()` / `EnterAlternateScreen` on entry and `LeaveAlternateScreen` / `disable_raw_mode()` on exit.
- `crates/ertangle-adapter/src/auth.rs:11`: `probe_auth(kind: &AgentKind) -> AuthStatus` already exists for refreshing agent authentication status.
- `crates/ertangle-core/src/lib.rs:1229`: `State::auth_statuses` stores cached per-agent auth state.

## Analysis / decisions

Settled design decisions:
- **Non-goal**: do not embed a VT100/terminal-emulator widget inside Ratatui.
- **Two separated commands**:
  - `:login <agent>`: allowlisted native login command per `AgentKind` (after exit, sends `Request::RefreshAuth` so auth badges update immediately).
  - `:shell` / `:interactive [cmd]`: suspends TUI and launches `$SHELL` (or the specified foreground interactive command), then restores TUI on exit.
- **Remote safety**: both commands are rejected with a clear status message when connected to a remote daemon (`--remote`).
- **Signal & error safety**: wrap suspend/restore in a RAII guard (or explicit restore path) so that even if the child process fails, exits non-zero, or receives Ctrl-C, the terminal always returns cleanly to raw mode + alternate screen and calls `terminal.clear()`.
- **Immediate auth refresh**: add a lightweight `Request::RefreshAuth` in `ertangle-protocol` + daemon handler calling `probe_auth` and broadcasting updated `auth_statuses`.

## Implementation

1. Add `Request::RefreshAuth` in `crates/ertangle-protocol/src/lib.rs` and handle it in `ertangle-daemon` by re-running `probe_auth` and emitting `Event::AuthUpdated`.
2. Add a terminal suspend/restore helper in `crates/ertangle-tui/src/lib.rs` that leaves alternate screen, disables raw mode, runs a foreground `std::process::Command` inheriting stdio, restores raw mode + alternate screen, and forces a full redraw (`terminal.clear()`).
3. Add `:login <agent>` and `:shell` / `:interactive [cmd]` in `crates/ertangle-tui/src/commands.rs`, guarded against `--remote` connections; trigger `Request::RefreshAuth` after `:login` exits.
4. Add unit tests for command parsing, remote-mode rejection, agent login command mapping, and `Request::RefreshAuth`; update `docs/TUI-GUIDE.md`, `docs/TUI-GUIDE.zh-TW.md`, and i18n catalogs (`make i18n-extract` / `locales/en.po` / `make i18n-check`).

## Acceptance criteria

- Running `:login <agent>` from a local TUI cleanly hands over the terminal to the native CLI, restores the TUI without visual artifacts on exit (including on non-zero exit or Ctrl-C), and refreshes auth status.
- Remote TUI sessions (`--remote`) refuse local passthrough with a clear status message.
- `cargo test -p ertangle-tui` and `make pre-commit` pass.
