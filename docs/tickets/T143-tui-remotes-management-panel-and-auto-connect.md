# T143 — `:remotes` connection management panel and `auto_connect` lifecycle

Priority: P2 / Scope: `ertangle-tui` (`hosts.rs`, `app.rs`, `draw.rs`, `commands.rs`, `input.rs`, `lib.rs`), `ertangle-daemon` (`config.rs`) / Depends on: T142

Status: ready-for-agent

## Problem

Remote host connections are currently static and opaque:

1. Every `enabled = true` entry in `[remotes.<name>]` spawns an infinite reconnect loop at TUI startup (max 5s backoff) with no way to pause, disconnect, retry, or inspect failure reasons from inside the TUI.
2. `HostStatus::Reconnecting(String)` stores an error string, but the UI only displays a yellow dot `◌`, leaving users unable to tell whether a host failed due to connection refused, timeout, or invalid token.
3. Connecting an ad-hoc remote or temporarily disabling an offline host requires editing `~/.config/ertangle/config.toml` and restarting the TUI.

## Evidence

- `crates/ertangle-tui/src/lib.rs:133-153`: unconditionally spawns `spawn_host_thread` for every enabled remote at startup with no per-host cancellation handle.
- `crates/ertangle-tui/src/hosts.rs:205-250`: reconnect loop caps backoff at 5s and never exposes the connection error string in `HostEvent`.
- `crates/ertangle-tui/src/draw.rs:1586-1610`: top bar only renders `●`/`◌` symbols next to host names.
- `crates/ertangle-daemon/src/config.rs:385-393`: `RemoteHostCfg` only has `enabled`, lacking `auto_connect`.

## Analysis / decisions

Settled design decisions:
- **In-memory runtime mutations**: connect, disconnect, retry, and ad-hoc add actions in `:remotes` apply only for the current TUI process and never mutate `~/.config/ertangle/config.toml` (preserving user comments and formatting).
- **`auto_connect` config field**: add `#[serde(default = "default_true")] pub auto_connect: bool` to `RemoteHostCfg` for backward compatibility. Hosts with `auto_connect = false` appear in `:remotes` and the sidebar as disconnected until manually connected.
- **Backoff & auto-collapse**: use exponential reconnect backoff (`5s → 15s → 60s` cap) for `auto_connect = true` hosts, propagate the last connection error to `HostData`, and default offline hosts to collapsed in the sidebar.
- **Per-host thread control**: replace the single global `running` flag with per-host stop/retry control handles so individual remotes can be disconnected, reconnected, or added dynamically at runtime.

## Implementation

1. Add `auto_connect: bool` (default `true`) to `RemoteHostCfg` in `crates/ertangle-daemon/src/config.rs`.
2. Refactor `crates/ertangle-tui/src/hosts.rs` to support per-host lifecycle control (connect / disconnect / immediate retry), exponential backoff (5s → 15s → 60s), and surfacing connection error messages via `HostEvent`.
3. Add a `:remotes` modal/panel in `ertangle-tui` listing all known hosts (name, addr, status, last error, session count) with keybindings to connect, disconnect, retry immediately, or add a temporary remote (`name`, `addr`, optional token).
4. Auto-collapse offline hosts in the sidebar by default (while preserving explicit user expand/collapse choices).
5. Add unit tests for config parsing (`auto_connect`), backoff progression, and `:remotes` panel state/actions; update `docs/CONFIG.md`, `docs/CONFIG.zh-TW.md`, `docs/TUI-GUIDE.md`, `docs/TUI-GUIDE.zh-TW.md`, and i18n catalogs.

## Acceptance criteria

- `:remotes` displays each remote's address, live status, last error reason, and session count, and allows connecting, disconnecting, retrying, and adding ad-hoc remotes without restarting the TUI or modifying `config.toml`.
- `auto_connect = false` hosts do not connect until explicitly triggered.
- Offline `auto_connect = true` hosts back off up to 60s and stay collapsed by default in the sidebar.
- `cargo test -p ertangle-tui -p ertangle-daemon` and `make pre-commit` pass.
