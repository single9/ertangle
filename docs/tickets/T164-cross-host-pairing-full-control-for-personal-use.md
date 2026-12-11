# T164: Paired hosts get full control by default (personal-use cross-host)

Status: ready-for-agent

Priority: P2 / Scope: ertangle-daemon (auth, xhost_pake, xhost_spawn, config), ertangle-tui (`:remotes`, settings Cross-host section), CLI (`src/cmd/xhost.rs`), docs / Depends on: T161, T162

## Problem

ertangle is mostly used by one person across their own machines. After T162, a host paired with the 6-digit code still gets a relay-only token (T157): it can relay messages, spawn and fetch, but cannot be driven from the TUI (`:remotes` saves it with `auto_connect = false`), so the user still copies the shared `remote.token` by hand for remote control. On top of that, every cross-host spawn into a new project asks for consent on the receiver (T161), and a revoked host cannot re-pair. For a single user this is friction without a matching threat: whoever can read the code on B's screen is the owner.

## Evidence

- `crates/ertangle-daemon/src/lib.rs` ~L1160-1190 `authenticate_hello`: per-host peer token -> `AuthResult::PeerToken(host)` (relay-only, `server.rs` relay gate); shared token -> `AuthResult::SharedToken`.
- `crates/ertangle-daemon/src/xhost_pake.rs`: T162 pairing; persists `[cross_host.peers.<A>]` on B and `[remotes.<B>]` on A.
- `crates/ertangle-daemon/src/xhost_spawn.rs`: T161 reception policy / consent question, trusted-hosts file.
- `crates/ertangle-tui/src/remotes.rs`: `:remotes <name> <addr>` pairing path saves `auto_connect = false`.

## Analysis / decisions

- **New receiver setting `[cross_host].pair_full_control` (bool, default `true`).** When `true`, a successful pairing marks the peer `full_control = true` in `[cross_host.peers.<A>]`. When `false`, pairing behaves as in T162 (relay-only). Editable from the CLI (`ertangle xhost full-control on|off`), TUI `:xhost full-control on|off`, and the settings Cross-host section. `[cross_host]` stays global-only.
- **Per-peer flag `[cross_host.peers.<host>].full_control` (bool, default `false`).** `authenticate_hello` returns `SharedToken`-equivalent access (not relay-only) for a peer token with `full_control = true`, while still recording the peer host (`tx.set_peer_host`) so audits and `verify_relay_origin` keep working. Existing peers without the field stay relay-only. Settable per host via `ertangle xhost peer <host> full-control on|off` and the settings trusted-hosts list.
- **The pairing result tells A whether it got full control.** On A, `:remotes` / `xhost pair` then saves `[remotes.<B>]` with `auto_connect = true` and connects, so the host is usable from the TUI right away. Relay-only results keep `auto_connect = false`.
- **Full-control peers skip spawn consent.** They could already spawn anything through remote control, so the T161 consent question (allow_spawn / allowlist) is pointless for them: a relay spawn from a full-control peer into an existing git project on B proceeds without prompting. Ambiguous name resolution still asks (that is a choice, not a permission). `bypass` stays rejected on the relay path and `max_spawn_permission` still caps relay spawns.
- **Re-pairing clears revocation.** A successful pairing proves the owner approved on B, so it sets `revoked = false` for that host instead of requiring a manual unrevoke first. Revocation still blocks connections and relays until then.
- **B's pairing notice states the grant**: "配對後此主機將取得完整控制權" or "僅限跨主機轉送", so the owner knows what the code approves.
- **Unchanged:** the 6-digit code, single attempt, 60s TTL, per-IP rate limit, single pending pairing, `allow_unauthenticated_pairing`.
- **Risk accepted for personal use:** the transport is still plain TCP (T163), so a sniffed full-control token gives full control of B. Document this next to the setting and raise T163's priority; recommend `pair_full_control = false` or a trusted network (LAN/VPN, e.g. Tailscale) until T163 lands.

## Implementation

1. Config: `CrossHostCfg.pair_full_control: Option<bool>` (effective default `true`), `CrossHostPeerCfg.full_control: bool` (`serde(default)`); writers via `Config::edit_cross_host_table`; extend `XHostStatus` (protocol, additive) with `pair_full_control` and per-host `full_control`; new `XHostConfigOp` variants `SetPairFullControl { enabled }`, `SetPeerFullControl { host, enabled }`.
2. Auth: `AuthResult::PeerToken` gains `full_control: bool` (or a new variant); `server.rs` only sets `relay_only` when it is `false`.
3. Pairing: B writes `full_control` and clears `revoked` on success; `PairResult` (protocol, additive) carries `full_control`; A persists `auto_connect` accordingly and connects.
4. Spawn: in the reception policy, full-control origin -> skip consent; keep bypass/cap/ambiguous-choice.
5. CLI / TUI / settings: the switches above; trusted-hosts list shows and toggles full control.
6. Docs: `docs/CONFIG.zh-TW.md` (and `CONFIG.md` if it gains a cross_host section) — settings plus the plain-TCP warning. i18n: `make i18n-extract`, fill `locales/en.po`.

## Acceptance criteria

- With the default config, pairing yields a peer that authenticates with full access (not relay-only), and A's remote is saved with `auto_connect = true`. With `pair_full_control = false`, behavior matches T162 (tests for both).
- Existing peers without `full_control` stay relay-only (test).
- A relay spawn from a full-control peer into a non-allowlisted git project proceeds without a consent question; from a relay-only peer the T161 consent flow is unchanged; `bypass` is still rejected (tests).
- Re-pairing a revoked host clears `revoked` and the next connection succeeds (test).
- The CLI, TUI `:xhost` and settings switches change the config, and changes take effect without a daemon restart (tests).
- `make pre-commit` and `cargo test` for the touched crates pass.
