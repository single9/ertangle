# T226: Confirm a restart that interrupts sessions, and handle a new client on an old daemon

Priority: P2 / Scope: CLI, TUI, protocol / Depends on: -

## Problem

`ertangle update` (T227) installs a new binary and leaves the restart to the user. Three things are missing for that:

1. `ertangle restart` interrupts every running session without asking.
2. `:restart` only replaces the daemon. The TUI process keeps running the old binary until it is reopened.
3. Between install and restart, new CLI, TUI and agent MCP processes talk to the old daemon. A request it does not know fails with a parse error that does not mention the version.

## Evidence

- `src/cmd/daemon.rs`: `cmd_restart` sends `Request::Restart` straight away.
- `crates/ertangle-tui/src/commands.rs`: `"restart" | "restart!"` already asks for `:restart!` when sessions are live.
- `crates/ertangle-daemon/src/lib.rs`: `restart` calls `teardown`, which kills all agent processes, then `exec`s the binary at `current_exe_path()`.
- `crates/ertangle-daemon/src/server.rs`: an unknown request is answered with `無法解析請求：{e}`.
- `crates/ertangle-protocol/src/lib.rs`: the `ready` frame carries the daemon `version`; `crates/ertangle-tui/src/app.rs` shows it in the status.

## Analysis / decisions

- The user always decides when to restart. No "restart when idle" option.
- No compatibility layer for new features on an old daemon: say that a restart is needed.
- Basic operations must keep working on the old daemon, including the MCP tools of agents that are running or started in between.
- Not confirmed: whether unsent input is kept anywhere across a TUI restart. No code that saves it was found, so assume it is lost.

## Implementation

1. `ertangle restart`: when sessions would be interrupted (a turn, background process or open request; idle sessions that can be resumed do not count), say how many and ask for confirmation on a terminal. Without a terminal, refuse unless `--yes` is given. With no live sessions, restart as today.
2. After `:restart`, once the daemon is back, the TUI that issued it re-executes itself if the binary on disk changed. Restore the terminal first. If the input box has text, do not reload; show a status hint to reopen the TUI. Other open TUIs only show the hint.
3. When the client is newer than the daemon and the daemon does not know a request, show "the daemon is still <version>, restart to use this" instead of the parse error, in the CLI, TUI and MCP server (fixed English for agents).

## Acceptance criteria

- Tests: restart with live sessions asks on a terminal, is refused without one, and passes with `--yes`; no question without live sessions.
- Tests: the TUI reloads only when it issued the restart, the binary changed and the input box is empty.
- Tests: an unknown request to an older daemon gives the restart hint; with equal versions the original error is kept.
- A test covers basic CLI, TUI and MCP requests against the previous release's daemon.
- `docs/CLI*` and `docs/TUI-GUIDE*` updated; the changed behaviour of `ertangle restart` in scripts is in `CHANGELOG.md`.
