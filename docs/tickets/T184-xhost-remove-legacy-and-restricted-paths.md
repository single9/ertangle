# T184: Remove legacy and restricted cross-host paths

Status: ready-for-agent

Priority: P1 / Scope: `crates/ertangle-daemon/src/xhost*.rs`, `noise.rs`, `client.rs`, `xfer*.rs`, `config.rs`, protocol, CLI, TUI, tests / Depends on: T183

## Context

Decisions are in `docs/tickets/T183-xhost-consolidation-inventory.md` §5. The cross-host feature was never released (`v1.11.1` has no `xhost*.rs`): **no backward compatibility, no config or state migration code.** Delete, don't deprecate.

## Remove

1. Legacy pair-code relay flow: `PairState`, `begin_pairing`, `submit_pairing`, `pair_notice_question`, `emit_pair_question`, `auto_pair_after_not_paired`, `handle_xhost_pair*` relay variants and the related protocol requests/frames. A host that is not paired gets a clear error telling the user to pair (SPAKE2).
2. One-way pairing branch (`symmetric == false` paths) in `xhost_pake.rs`; pairing is always symmetric.
3. Plaintext fallback for host links (`[remote].require_encryption` path in `client.rs` `dial`) and the JSON (non-binary) transfer fallback in `xfer*.rs`.
4. `trusted` flag, `is_host_trusted`, `xhost trust` alias, `migrate_trusted_hosts` and `xhost_trusted_hosts.json` handling.
5. Host-to-host use of the shared token and of hand-written per-host tokens (`NNpsk0` for peers). Shared token stays for TUI / Web clients only.
6. Restricted-peer machinery: `full_control`, `pair_full_control`, `allow_spawn`, `allow_projects`, `allow_scratch`, `reception_policy`, spawn/scratch consent questions and `persist_*_consent`. A paired host has full control.
7. `project_map` (config, `State::project_map` use in TUI logical-project grouping falls back to name-based grouping) and the clone question (`xhost_clone.rs`, `clone_dir`).

## Change

- `max_spawn_permission` becomes a constant `auto` ceiling; keep `sanitize_peer_spawn` (clear `args` and `inherit_from` for every peer).
- Merge `resolve_receive_project`, `resolve_full_control_project`, `resolve_spawn_project` into one: exact name match → if similar candidates exist ask the receiving user (`ask_project_choice`) → else error suggesting `scratch@host`.
- On an accepted remote spawn, emit a TUI notification ("<host> started <label> in <project>") and keep the audit entry. No consent prompt.

## Out of scope

`[remotes]` + `[cross_host.peers]` merge and the `hosts` CLI/TUI entry (T185), tuning keys → constants (T186), HostTree removal (T187).

## Acceptance

- Removed code, config keys, protocol variants, i18n strings and their tests are gone (no dead code, `cargo clippy --all-targets -D warnings` clean).
- Tests for: unpaired host gets the pair-first error; merged project resolution (exact / ask / error); remote spawn notification; permission ceiling and `args` stripping still enforced.
- `crates/ertangle-daemon/tests/multi_host.rs` passes with paired hosts only.
- CHANGELOG entry. Minimal doc edits so docs don't describe removed features (full rewrite is T185).
