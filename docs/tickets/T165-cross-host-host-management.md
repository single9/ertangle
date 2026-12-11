# T165: Unified host management for paired (inbound) hosts in TUI, CLI and Web

Status: ready-for-agent

Priority: P2 / Scope: ertangle-daemon (xhost_spawn trust store, config peers, xhost_pake, web), ertangle-protocol, ertangle-tui (`remotes.rs` panel, settings Cross-host section), CLI (`src/cmd/xhost.rs`) / Depends on: T161, T162, T164

## Problem

Outbound hosts (`[remotes]`) are managed in the TUI `:remotes` panel (add, edit, forget, connect, disconnect). Inbound access ("who can connect to me") is scattered:

- T161 trusted hosts live in `<state>/xhost_trusted_hosts.json` (`xhost_spawn.rs` `load_trusted_hosts` / `trust_host` / `revoke_trusted_host`).
- T157/T162 per-host tokens, `revoked` and (T164) `full_control` live in `[cross_host.peers.<host>]` in the global config.
- The settings Cross-host section can remove trusted hosts; the CLI has `xhost status` and `xhost trust --revoke`. Nothing can unrevoke a peer, delete a peer's token, or show whether a peer is connected and when it was last seen. The Web UI shows only the pairing code.

## Analysis / decisions

- **One "paired host" record per host**, stored in `[cross_host.peers.<host>]`: token file, `revoked`, `full_control`, plus `paired_at` (ms) and the source of the entry. The trusted-hosts file is migrated into it on daemon start: each trusted host without a peer entry gets a peer entry marked trusted with no token (so shared-token hosts keep working); the old file is renamed to `xhost_trusted_hosts.json.migrated`, not deleted. `is_host_trusted` reads the unified record. Migration must be idempotent and tested.
- **Runtime state is not persisted in config**: connected (a live relay connection authenticated as that host) and `last_seen_ms` are kept in daemon memory and also written to `<state>/xhost_peers_seen.json` at most once per minute per host, so "last seen" survives restarts without rewriting `config.toml`.
- **Operations** (one local request, additive protocol): `List`, `Revoke { host }`, `Unrevoke { host }`, `SetFullControl { host, enabled }` (shares T164's op if it already exists), `Forget { host }` (removes the peer entry and its token file and drops live connections from that host; the host must pair again). Revoke and forget also close that host's live connections immediately. Every operation is audited (`peer_revoke`, `peer_unrevoke`, `peer_full_control`, `peer_forget`).
- **TUI**: the `:remotes` panel gets two tabs, 「連出」 (the existing outbound list) and 「連入」 (paired hosts: name, full control / relay only, revoked, connected, last seen, paired at), with keys for revoke/unrevoke, toggle full control, forget (confirm dialog). The settings Cross-host section links to this panel instead of keeping its own trusted-hosts list.
- **CLI**: `ertangle xhost hosts` (table), `xhost revoke|unrevoke|forget <host>`, `xhost peer <host> full-control on|off` (from T164). `xhost trust [--revoke]` stays as a hidden alias mapped onto the unified record.
- **Web UI**: a read-only paired-hosts list on the Review page (or a small Hosts section) with a single 「撤銷」 button per host, so a suspicious connection can be cut off from a phone. Other operations stay in the TUI/CLI.
- **Not done here:** outbound host changes beyond adding the tab, transport encryption (T163).

## Implementation

1. Config/migration: extend `CrossHostPeerCfg` (`paired_at`, `trusted`), migration from the trusted-hosts file, writers via `Config::edit_cross_host_table`; T162 pairing writes `paired_at`.
2. Daemon: peer registry view (config + live connections from the relay server / `tx.peer_host` + seen file), operations above, closing live connections on revoke/forget, audits.
3. Protocol: `Request::XHostPeers { peers_op }` -> `Frame::XHostPeers { peers: Vec<PeerInfo> }` (additive, serde(default), roundtrip/back-compat tests).
4. TUI, CLI, Web as above.
5. i18n: `make i18n-extract`, fill `locales/en.po`; docs in `docs/CONFIG.zh-TW.md`.

## Acceptance criteria

- Migration: existing trusted hosts appear as paired hosts, keep spawn trust and shared-token access, and the migration is idempotent (tests).
- List shows revoked, full control, connected and last seen correctly (test with a live relay connection in the existing xhost test helpers).
- Revoke closes the live connection and rejects the next one; unrevoke allows it again; forget removes the entry and token file so the host must re-pair (tests). All operations audited.
- TUI 「連入」 tab and CLI `xhost hosts` show the same data; the Web UI list renders and its revoke button works (payload/handler test).
- `make pre-commit` and `cargo test` for the touched crates pass.
