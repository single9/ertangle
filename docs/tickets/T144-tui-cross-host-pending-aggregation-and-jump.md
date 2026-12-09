# T144 — Cross-host pending approval/question aggregation and `w` jump

Priority: P2 / Scope: `ertangle-tui` (`app.rs`, `draw.rs`, `lib.rs`, `input.rs`) / Depends on: T140, T142

Status: ready-for-agent

## Problem

In multi-host mode, pending approvals and pending human questions are only inspected on `app.state` (the single currently active host). When a session on another connected host blocks waiting for approval or an answer, the top yellow banner, terminal window title (`status_prefix`), and `w` (`jump_to_pending()`) do not surface or navigate to it until the user manually switches to that host.

## Evidence

- `crates/ertangle-tui/src/draw.rs:1344`: computes `total = app.state.pending_permissions.len() + app.state.pending_questions.len()` only from `app.state`.
- `crates/ertangle-tui/src/app.rs:1150-1182`: `next_pending_session()` and `jump_to_pending()` only inspect `self.state` and `self.session_ids()`.
- `crates/ertangle-tui/src/lib.rs:176-194`: `status_prefix()` only iterates `app.state.sessions.values()`.

## Analysis / decisions

Settled design decisions:
- **Scope**: focus strictly on cross-host pending visibility, badges, and `w` navigation (no built-in `ssh -L` tunnel subprocess management).
- **Per-host badge**: display a `⏸N` counter on each host group header in the sidebar (visible even when that host group is collapsed).
- **Top banner & window title**: aggregate `pending_permissions` and `pending_questions` across all connected hosts in `app.hosts`, prefixing the top banner with `[host]` when `has_multiple_hosts()` is true.
- **`w` navigation**: `jump_to_pending()` cycles across all `(host, session_id)` pending entries; if the target host group is collapsed or filtered out, auto-expand/switch to it, sync `active_host` and `HostRouter`, and open/focus the pending prompt or question picker.

## Implementation

1. Add a cross-host pending iterator in `crates/ertangle-tui/src/app.rs` returning `(host_name, session_id)` across all entries in `self.hosts`.
2. Update `jump_to_pending()` (`w`) to cycle across `(host, session_id)`, auto-expanding the target host group if collapsed and syncing `active_host` + `HostRouter`.
3. Update `draw.rs` to show per-host `⏸N` counts on host group headers and `[host]` prefixes in the aggregated top pending banner.
4. Update `status_prefix()` in `crates/ertangle-tui/src/lib.rs` to reflect waiting approvals across all connected hosts.
5. Add unit tests in `crates/ertangle-tui/src/tests.rs` covering cross-host pending banners, collapsed host badges, and `w` cycling across two hosts; run `make i18n-check` if any UI strings change.

## Acceptance criteria

- A pending permission or question on any connected host is immediately visible in the top banner, terminal window title, and the host's sidebar header (even when collapsed).
- Pressing `w` cycles cleanly across pending sessions on different hosts, syncing `active_host` and expanding collapsed host groups as needed.
- `cargo test -p ertangle-tui` and `make pre-commit` pass.
