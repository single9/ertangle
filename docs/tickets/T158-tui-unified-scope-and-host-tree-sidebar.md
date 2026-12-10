# T158 — Unified Scope (A+C) and Host-Tree (B) Multi-Host TUI Sidebar

Priority: P2 / Scope: `ertangle-core`, `ertangle-daemon`, `ertangle-tui` / Depends on: T149, T151

Status: ready-for-agent

## Problem

In multi-host mode, the TUI left sidebar currently combines three conflicting filter states (`scope_here` applying to `local` only, `selected_remote_project`, and `host_filter`) with mixed grouping semantics:

1. The top `Project (N)` box shows a local project while the `Sessions` list below leaks all projects from remote hosts.
2. Moving the cursor onto a remote session hijacks the top `Project (N)` box to display a host name (`● gpu`).
3. Project headers repeat below the top `Project` box even when scoped to a single project, and offline/empty hosts inject `Host` headers alongside `Project` headers while `Ended` switches back to per-host sub-folds.
4. The top header's left project badge stays hardcoded to `home_project` and disagrees with the sidebar scope.

## Design

### 1. Cross-host logical project resolution
- Add `#[serde(default, skip_serializing_if = "BTreeMap::is_empty")] pub project_map: BTreeMap<String, BTreeMap<String, String>>` to `ertangle_core::State`.
- Daemon populates `state.project_map` from `cfg.cross_host.project_map` on snapshot/reload.
- TUI resolves `(host, project_root)` to a logical project name:
  1. Check `project_map` first (for `local`, match exact root or basename against outer key; for remote `host`, find outer key whose inner map has `host -> root`).
  2. Fallback to directory basename (`project_name(root, &[])`) so identically named projects auto-aggregate across hosts.

### 2. Orthogonal `(Project × Host)` scope and dual sidebar modes
Replace local-only `scope_here` + `selected_remote_project` conflicts with:
- `project_scope: Option<String>` (`None` = all projects, `Some(logical)` = single logical project across hosts; `scope_here` kept in sync for single-host compatibility where needed).
- `host_filter: Option<String>` (`None` = all hosts, `Some(host)` = single host).
- `sidebar_mode: SidebarMode` (`Scope` default, `HostTree` alternate; persisted in TUI preferences, multi-host only).
- Moving cursor (`j/k`) never mutates the top `Scope` box.

### 3. Visual & Layout Specification
- **Symbols**: `●`/`◌` (green/yellow/gray) = host connection status (Header & HostTree level 0); `■` (project color) = logical project (Scope box & project headers); right-aligned cyan `@host` = remote host badge on session rows (Scope mode with `host_filter == None` only).
- **Scope Mode (A+C, default)**:
  - Top 3-row `Scope` box (`p 專案 · H 主機`) displays exact `(project_scope, host_filter)` state.
  - When `project_scope.is_some()`: flat live session list (no duplicate project header).
  - When `project_scope.is_none()`: grouped by logical project across matching hosts.
  - Offline / 0-live hosts are omitted from the left list (shown in Header, `:remotes`, and HostTree).
  - `Ended (N)` applies the same `(project_scope × host_filter)` and renders flat (with right-aligned `@host` on remote ended sessions when viewing multiple hosts).
- **HostTree Mode (B, multi-host alternate)**:
  - Hides the top 3-row `Scope` box.
  - Ignores `(project_scope, host_filter)` to provide a full-topology bird's-eye view: `Host` → `Project` (indented, no `@host` suffix) → `Session`, including offline hosts and per-host `Ended (N)` sub-folds.
  - Switching back to `Scope` restores the previous `(project_scope, host_filter)`.
- **Header sync**:
  - Left badge reflects active Scope (or `全部主機` in HostTree mode).
  - Right host pills record click rects (`header_host_areas`) so clicking toggles `host_filter`.

### 4. Interactions
- `p`: Logical project picker (`全部專案` + aggregated logical projects). Selecting updates `project_scope` only; if the chosen logical project does not exist on the currently filtered `host_filter`, clear/adjust `host_filter` to avoid an empty list. Local `browse`/`open <path>` remains supported.
- `P`: Toggle `project_scope` between `Some(home_logical)` and `None`, preserving `host_filter`.
- `H`: Cycle `host_filter` (`None → local → remote1 → ... → None`). If in `HostTree`, switch to `Scope` and apply.
- `S` / `:sidebar [scope|hosts]`: Toggle `Scope` ↔ `HostTree` in multi-host mode (persisted).
- `n`: In `HostTree` on a `Host`/`Project` header, spawn on that host/root. In `Scope` mode, target host priority is `host_filter` → selected session's host → `local` (if logical project exists locally) → remote host hosting the logical project; resolve `cwd` via `project_map` or existing session root.

## Implementation Phases

1. **Phase 1 (`ertangle-core`, `ertangle-daemon`)**: Sync `State::project_map` from `CrossHostCfg::project_map` + unit tests.
2. **Phase 2 (`ertangle-tui` state/interactions)**: Logical project resolution, `SidebarMode`, orthogonal `(project_scope × host_filter)`, `sidebar_rows` dual mode, `p`/`P`/`H`/`S`/`n` updates.
3. **Phase 3 (`ertangle-tui` rendering, mouse, i18n, tests)**: Scope box, flat/grouped sessions with right-aligned `@host`, HostTree 3-level rendering, Header sync & click hit-testing, i18n (`locales/`), tests, `make pre-commit`.

## Acceptance Criteria

- Single-host mode behaves and renders identically to before.
- Multi-host `Scope` mode aggregates projects across hosts via `project_map` / basename fallback, never leaks unrelated remote projects when scoped, never hijacks the top box on cursor movement, and renders flat when scoped to one project.
- Multi-host `HostTree` mode (`S` / `:sidebar hosts`) hides the Scope box and renders `Host → Project → Session` including offline hosts, restoring Scope filters on toggle back.
- Header left badge matches active Scope; clicking Header host pills toggles `host_filter`.
- `cargo test`, `cargo clippy --all-targets -- -D warnings`, `make i18n-check`, and `make pre-commit` pass.
