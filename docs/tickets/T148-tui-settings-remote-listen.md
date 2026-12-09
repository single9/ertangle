# T148 — Configure remote connections (listener and `[remotes]`) from TUI Settings

Status: done

Priority: P2　Scope: `ertangle-daemon` (config), `ertangle-tui` (settings), `src/cmd/daemon.rs`, docs　Depends on: —

## Problem

A user can add outgoing remote connections (`[remotes.<name>]`, `:remotes`), but cannot configure the *server* side from the TUI or the config file. The daemon's remote TCP listener (e.g. `100.x.x.x:7420`) is enabled only by the `ertangle daemon --listen <addr>` CLI flag (plus `--token-file` and, for non-loopback addresses, `--insecure-listen-public`). The `[web]` companion, by contrast, has `enabled` / `addr` / `port` in config and Settings entries.

Observed failure: the daemon was running with only the web companion (`:7421`); `ertangle --remote 100.111.26.104:7420 --token ...` failed with "無法連線至 ERTANGLE_REMOTE 指定的遠端 daemon" because nothing was listening on 7420, and nothing in the TUI hinted at why or how to fix it.

Client side has the mirror gap: the `:remotes` panel can only add a *temporary* remote for the current TUI process ("不會寫入設定檔"). Persisting a host requires hand-editing `[remotes.<name>]` in `~/.config/ertangle/config.toml`, and Settings has no entry for it.

## Evidence

- `src/cmd/daemon.rs:13-27` — `listen`, `insecure_listen_public` are CLI-only args.
- `crates/ertangle-daemon/src/config.rs:435-443` — `WebCfg` exists; there is no equivalent listener config struct.
- `crates/ertangle-tui/src/settings.rs:47-48,87-88,259-260,336-337` — Settings "Web & 系統" tab has only `WebCompanion` and `WebPort`.
- `crates/ertangle-tui/src/remotes.rs:2,153,287` — `:remotes` add form is explicitly temporary and "Never writes `config.toml`".
- `docs/CONFIG.zh-TW.md:172` — documents `[remotes]` (client side) only.

## Analysis / decisions

- Not confirmed: whether the listener can be started/stopped at runtime without restarting the daemon (the `[web]` companion may already support this; check how `WebCompanion` toggling is applied).
- Confirmed: `:remotes` temporary remotes are never persisted (`remotes.rs:2`). Persisting is in scope for this ticket.
- Proposed: add a global-only `[listen]` section (`enabled`, `addr`, `token_file`, `allow_public`) mirroring `[web]`; the CLI flags override it. Global-only for the same security reason as `[web]` and `[remotes]`.
- Proposed: add Settings items (enable, address, token file path, allow non-loopback) under "Web & 系統", with a visible warning when the address is non-loopback (plaintext transport; acceptable only on Tailscale/private networks).
- Proposed: in `:remotes`, add a "save to config" action for the add form and for existing temporary entries; and a Settings section to list/add/edit/remove `[remotes.<name>]` (`addr`, `token_file` / `token_env`, `enabled`, `auto_connect`, `default_cwd`). Writes go to the global config only. Never store the token itself in `config.toml`; accept a token file path or env var name, and let the form offer to write a pasted token to a 0600 file.
- Open: after a settings change, show a clear "restart daemon required" or apply live.

## Implementation

1. `ertangle-daemon/src/config.rs`: add `ListenCfg`, load from global config only, merge with CLI flags (CLI wins).
2. `src/cmd/daemon.rs`: read `ListenCfg` when `--listen` is absent; keep the existing token auto-generation and `--insecure-listen-public` safety check.
3. `ertangle-tui/src/settings.rs`: add the items and validation (parseable `host:port`, token file permission 0600/0400 hint).
4. When a remote client fails to connect, include a hint that the target daemon may not be started with `--listen`.
5. `ertangle-tui/src/remotes.rs` and `settings.rs`: persist remotes to the global `[remotes.<name>]` (add, edit, enable/disable, remove), validating `addr` as `host:port` and rejecting duplicate names; keep the temporary-only option.
6. Run `make i18n-extract`, fill `locales/en.po`; update `docs/CONFIG.md` and `docs/CONFIG.zh-TW.md`.

## Acceptance criteria

- With `[listen] enabled = true, addr = "127.0.0.1:7420"` and no CLI flags, the daemon accepts token-authenticated remote connections.
- A non-loopback `addr` is refused unless `allow_public` (or the CLI flag) is set.
- Settings shows and persists the new items to the global config only.
- Adding a remote in `:remotes` with "save" writes `[remotes.<name>]` to the global config, survives a TUI restart, and never writes a raw token into `config.toml`.
- Settings can edit and remove saved remotes; project-level config cannot define `[remotes]`.
- Unit tests cover config parsing, CLI/config precedence, and the non-loopback refusal; `make pre-commit` passes.

## Comments

Implemented. Differences from the proposal above:

- Server side: `[listen]` (`enabled`, `addr`, `token_file`, `allow_public`) is global-only; CLI flags win. Settings has `ListenAddr` and `ListenAllowPublic` (no token-file item: the default `remote.token` is used unless set in `config.toml`). The listener is bound at daemon start, so changes need a daemon restart; the status line says so.
- Client side: persistence lives in the `:remotes` panel rather than a Settings section. `Ctrl+S` in the add form saves to `[remotes.<name>]`, `x` removes a saved remote. A pasted token goes to `tokens/<name>.token` (0600); `config.toml` only records the path. Editing an existing entry (enable/disable, `auto_connect`, `default_cwd`) is still done by hand-editing `config.toml`.
- A removed remote disappears from the sidebar only after restarting the TUI (it is disconnected immediately).
- `ensure_daemon` failure for `ERTANGLE_REMOTE` now hints at `--listen` / `[listen]`.
