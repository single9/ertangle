# T217: Split long functions and remove duplication found in the v1.14.0 review

Status: ready-for-agent

Priority: P3 / Scope: core, adapter, daemon, tui / Depends on: -

## Problem

Several functions changed in v1.14.0 are longer than `docs/agents/rust-conventions.md` recommends, and some logic exists twice.

## Evidence

- Long functions: the classifier in `crates/ertangle-core/src/risk.rs` and the notification handling in `crates/ertangle-adapter/src/codex.rs`.
- Duplicated logic: the eligibility checks in `crates/ertangle-daemon/src/compact.rs`, the per-role lookups in `crates/ertangle-daemon/src/config.rs`, and the per-role rows in `crates/ertangle-tui/src/settings.rs`.

## Implementation

- Refactor without changing behaviour, one file per commit.

## Acceptance criteria

- Existing tests pass unchanged.
