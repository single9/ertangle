# T149 — Project-first multi-host sidebar, per-host ended folds, and host-aware project picker

Priority: P2 / Scope: `ertangle-tui` (`app.rs`, `draw.rs`, `input.rs`, `mouse.rs`, `menu.rs`, `commands.rs`, `tests.rs`) / Depends on: T142, T143, T144, T147

Status: ready-for-agent

## Problem

With several hosts connected (T142), the Sessions sidebar groups by host, which hides the project structure users rely on in single-host mode, and several related surfaces are wrong when the active host is remote:

1. **Host-first grouping buries projects**: a remote host shows one flat run of sessions; the project a session belongs to is not visible.
2. **Ended sessions are global**: a single "Ended (N)" fold at the bottom mixes every host's ended sessions.
3. **Project switcher/picker ignore remote projects**: the top Project panel and the picker (`p`) are computed from the active host's state but compared against the *local* `home_project` path (partly fixed in 5b41b44 for the top row only). The picker lists no remote projects and cannot switch to one.
4. Spawning from a project has no remote cwd: remote project roots are real remote paths and should be the spawn cwd.

## Evidence

- `crates/ertangle-tui/src/app.rs`: `sidebar_rows()` (host headers + sessions), `visible_sessions_with()`, `host_scope_here()`, `tree_order_split()`, `all_project_roots()` (uses `self.state` and local `home_project`), `SidebarRow` / `SidebarFocus::HostHeader`.
- `crates/ertangle-tui/src/draw.rs`: `draw_projects()`, sessions list drawing, `switcher_spans()`.
- `crates/ertangle-tui/src/menu.rs`: project picker stage (uses `all_project_roots`).
- `home_project` has ~40 uses in `app.rs` and ~43 in `tests.rs`; `scope_here` ~38 and ~63. Keep their *local* semantics unchanged to limit the blast radius.
- Research (not confirmed beyond doc summaries): VS Code Remote Explorer and JetBrains Toolbox use host → project trees as connection launchers; herdr's sidebar is project-first with agent status. See conversation notes; no multi-host live-session dashboard precedent was found.

## Analysis / decisions

Settled:
- **Single-host mode is unchanged** (flat list, no new headers, no `@host`).
- **Multi-host mode is project-first**: rows are grouped by `(host, project_root)`. Local projects first (home project first, then existing order), then remote projects ordered by host key then recency. A project header shows `● <project> (<live>)`; remote projects append `@<host>` (local ones never do). Headers are collapsible and selectable (reuse the fold/select machinery of host headers; keep a `collapsed_projects: BTreeSet<(String, String)>`).
- Hosts with **no visible sessions** (offline, empty, or fully collapsed by the `H` filter) keep a one-line host stub (`◌ gpu-box (offline)` / `● gpu-box (0)`) so connection state, `n` spawn-on-empty-host and the `:remotes` flow keep working. Header dot color reflects host connection status; `⏸N` badges aggregate per project.
- Long names truncate the **project name first**; the `@host` tag and counts are kept. Order of drop when narrow: name, then host tag, never the count.
- **Ended sessions**: one top-level `▸ Ended (N)` fold (N = total). When expanded it lists per-host sub-folds (`local (n)`, `duye-ubuntu (m)`), each containing that host's ended sessions in tree order.
- `scope_here` applies to the local host only (unchanged T142 rule). Remote projects are always shown.
- **Project switcher/picker**: lists projects of all connected hosts, remote entries tagged `@host`, same recency sort (key becomes `(host, root)`). Selecting a remote project switches the active host and scopes the view to that project; selecting `All projects` clears scope. The top Project panel shows `<project> @<host>` for a remote selection and the host's totals otherwise. The picker cannot browse/open new folders on a remote host (`browse`/`open <path>` stay local-only; show a status message).
- **Spawn cwd**: `n` on a project header spawns in that host with `cwd = project_root` (for remote this is the remote path).
- Remove nothing from T143/T144: `:remotes`, `w` jump and banner prefixes keep working; per-host `⏸N` on host headers moves to project headers/host stubs.

Not confirmed / out of scope:
- Cross-host agent-to-agent calls (separate future ticket).
- Remote filesystem browsing.
- Exact colors; verify manually in a terminal (`docs/VERIFICATION.md`).

## Implementation

Phase 1 — data model (commit separately, tests green):
1. Add `ProjectKey { host: String, root: String }` and make `all_project_roots()` return entries across all hosts (host-tagged), keeping the local-only behavior when `!has_multiple_hosts()`.
2. Replace `SidebarRow::Host(usize)` grouping with `SidebarRow::Project(ProjectKey)` headers plus `SidebarRow::Host(usize)` stubs for hosts without visible sessions; add `SidebarFocus::ProjectHeader(ProjectKey)`; add `collapsed_projects`.
3. Ended handling: `SidebarRow::EndedFold` + per-host `SidebarRow::EndedHost(usize)` sub-folds; keep `show_ended` semantics.
4. Update cursor navigation (`j/k`, `Enter`/`Space` fold, `n`), `focus_sidebar_row`, and selection-sync (`sync_active_host_from_selection`) for project headers.

Phase 2 — drawing and interaction:
5. `draw.rs`: render project headers (`switcher_spans`-style truncation), host stubs, ended sub-folds; mouse hit-testing in `mouse.rs`.
6. Project panel + picker (`menu.rs`): host-tagged entries, switch-host-on-select, local-only browse/open guard.
7. `commands.rs`: `:project`/`:scope` behavior with remote selections.
8. i18n: `make i18n-extract`, fill `locales/en.po`, `make i18n-check`. Update `docs/TUI-GUIDE.md` + `.zh-TW.md` (sidebar sections), `CHANGELOG.md`.
9. Tests: update T142–T144 tests that assume host headers; add tests for project grouping across two hosts, collapsed project, host stub for offline host, per-host ended folds, picker listing/selecting a remote project, spawn cwd from a remote project header, narrow-width truncation order.

## Acceptance criteria

- Single-host sidebar renders exactly as before.
- Multi-host sidebar groups by project, remote projects tagged `@host`, local ones untagged; offline/empty hosts are one-line stubs; no repeated `[host]` per session row.
- Ended sessions are per-host sub-folds under one top-level fold.
- Picker lists all hosts' projects and can switch to a remote project; top Project panel never shows the local home project for a remote selection.
- `n` on a remote project header spawns on that host with the remote project root as cwd.
- `cargo test`, `cargo clippy --all-targets -- -D warnings` and `make pre-commit` pass.
