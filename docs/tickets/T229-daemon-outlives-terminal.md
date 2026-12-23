# T229: Closing the terminal while a TUI is open stops the daemon

Priority: P1 / Scope: daemon / Depends on: none

## Problem

When the TUI started the daemon, closing the terminal window without leaving the TUI first also ends the daemon and every running agent. The docs say agents keep running in the background.

## Evidence

- Reproduced with v1.16.0 and with `c3cffb11` in tmux, both from a script and from an interactive shell: `tmux kill-server` with the TUI open ends the daemon. After leaving with `q` first, it survives.
- `ensure_daemon` (`crates/ertangle-daemon/src/client.rs`) spawns `ertangle daemon` without a new session, so the daemon shares the TUI's process group and gets its SIGHUP.

## Analysis / decisions

- The auto-started daemon calls `setsid`. A new process group alone is not enough: the daemon would keep the terminal, and a git or ssh prompt that reads `/dev/tty` would stop it with SIGTTIN.
- `setsid` runs in the daemon at startup, because running it between fork and exec needs `unsafe`.
- `ensure_daemon` asks for it with an environment variable, not a flag: a restart passes the arguments on, and an older binary would reject an unknown flag.
- `ertangle daemon` started by hand stays in the foreground and still ends with its terminal.

## Acceptance criteria

- Test: a daemon started by the TUI leads its own session. One started with `ertangle daemon` does not.
- Real terminal: closing it with the TUI open leaves the daemon and its session running, also after `:restart`.
