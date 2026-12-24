# T231: Start the daemon automatically at boot

Priority: P2 / Scope: daemon, CLI, TUI / Depends on: T229

## Problem

After a reboot no daemon runs until a TUI is opened, so interrupted sessions do not resume and remote and Web clients cannot connect.

## Evidence

- `ensure_daemon` (`crates/ertangle-daemon/src/client.rs`) is the only place that starts a daemon, and only a client calls it.
- `run_remote` (`crates/ertangle-daemon/src/server.rs`) fails when a `tailscale` address cannot be resolved, which is usual right after boot.

## Analysis / decisions

- Linux: a systemd user unit that starts at boot, so `on` also enables linger. `off` leaves linger enabled.
- macOS: a LaunchAgent, which starts at login and needs no sudo.
- Interrupted sessions follow `[agent_spawn] auto_resume`.
- `on` / `off` never start or stop a daemon. Design reasons are in `docs/DESIGN.md`.
- The Web file viewer does not treat a `default_cwd` that holds the home directory as a workspace.

- Confirmed on a real machine (Ubuntu, 2026-12-24): the daemon ran 39 seconds before login. The first start failed because Tailscale had no address yet, and the retry 10 seconds later succeeded.
- Not confirmed: macOS on a real machine, and a remote connection made before login.

## Implementation

- `crates/ertangle-daemon/src/autostart.rs`: unit and plist, on / off / status with injectable commands.
- `src/cmd/autostart.rs` and `crates/ertangle-tui/src/autostart.rs`: CLI and TUI toggle. The TUI waits for a running change when it exits.
- `web.rs`: hidden files under home stay closed when a session directory holds home.
- Human broadcasts and channel messages from local clients name their project.

## Acceptance criteria

- Tests with fake commands cover the file content, on/off/status, linger failure, a foreign file and a missing `systemctl`.
- A daemon started with `ERTANGLE_AUTOSTART=1` exits 0 when one is already running.
- `systemd-analyze --user verify` accepts a generated unit.
- Real machine: after a reboot the daemon runs without logging in.
