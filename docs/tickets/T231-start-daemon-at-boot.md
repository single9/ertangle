# T231: Start the daemon automatically at boot

Priority: P2 / Scope: daemon, CLI, TUI / Depends on: T229

## Problem

After a reboot no daemon runs until a TUI is opened, so interrupted sessions do not resume and remote and Web clients cannot connect.

## Analysis / decisions

- Linux: a systemd user unit that starts at boot, so `on` also enables linger. `off` leaves linger enabled.
- macOS: a LaunchAgent, which starts at login and needs no sudo.
- Interrupted sessions follow `[agent_spawn] auto_resume`.
- `on` / `off` never start or stop a daemon. Design reasons are in `docs/DESIGN.md`.
- The Web file viewer does not treat a `default_cwd` that holds the home directory as a workspace.

## Acceptance criteria

- Tests with fake commands cover the file content, on/off/status, linger failure, a foreign file and a missing `systemctl`.
- A daemon started with `ERTANGLE_AUTOSTART=1` exits 0 when one is already running.
- `systemd-analyze --user verify` accepts a generated unit.
- Real machine: after a reboot the daemon runs without logging in.
