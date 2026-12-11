# T185: One host record and one `hosts` entry point

Status: ready-for-agent

Priority: P1 / Scope: `config.rs`, `xhost_peers.rs`, `xhost_pake.rs`, `xhost.rs`, `xhost_reverse.rs`, `src/cmd/{xhost,remotes}.rs`, TUI `remotes.rs` / `xhost.rs` / `hosts.rs` / settings, docs / Depends on: T184

## Context

Decisions in `docs/tickets/T183-xhost-consolidation-inventory.md` §5. No migration code: old `[remotes]` / `[cross_host.peers]` entries are dropped; test machines re-pair.

## Change

1. Replace `[remotes.<name>]` and `[cross_host.peers.<name>]` with `[hosts.<name>]`: `public_key`, `token_file`, `addr` (optional; absent means reachable only over the reverse channel), `enabled`, `paired_at`. Identity is the public key. Revoke = delete the record (and close its connections). Remove `via`, `revoked`, `full_control`, alias/rename sync code that only existed to keep two records aligned.
2. Pairing writes one record on each side.
3. CLI: `ertangle xhost` and `ertangle remotes` become `ertangle hosts` (list, pair, rename, forget, enable/disable). TUI: `:xhost` merges into `:hosts` (rename `:remotes`); the settings page links to it.
4. Rewrite the cross-host chapter of `docs/DESIGN.md` and the matching sections of `docs/CONFIG*`, `docs/CLI*`, `docs/TUI-GUIDE*` from scratch for the new model (zh-TW and English in sync, no ticket ids in user docs).

## Acceptance

- Config round-trip and validation tests for `[hosts]`; pairing writes exactly one record per side; forget closes both directions.
- `multi_host.rs` passes; CLI and TUI tests updated.
- CHANGELOG entry.
