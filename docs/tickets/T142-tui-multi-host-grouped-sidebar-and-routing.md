# T142 — Host-grouped collapsible sidebar, `scope_here` fix, and safe remote routing

Priority: P1 / Scope: `ertangle-tui` (`app.rs`, `draw.rs`, `hosts.rs`, `input.rs`, `mouse.rs`, `commands.rs`), `ertangle-daemon` (`config.rs`) / Depends on: —

Status: ready-for-agent

## Problem

When multiple remotes are configured (`[remotes.<name>]`), the current TUI presentation and request routing create several usability and correctness issues:

1. **Flat sidebar with repeated `[host]` prefixes**: every row renders `[project]` + `[host_name]` + status + label, starving session labels of horizontal space.
2. **`scope_here` hides remote sessions**: `visible_sessions_with()` applies the local `home_project` absolute path filter to every remote host, hiding remote sessions whose filesystem paths differ from local.
3. **Silent routing fallback**: `HostRouter::send()` silently falls back to `self.active_host` when the target host's writer is missing (e.g. disconnected), risking sending session actions to the wrong host.
4. **Ambiguous spawn target & wrong `cwd`**: `active_host` drifts silently as the sidebar cursor moves, and spawning on a remote host can accidentally pass the local `home_project` path as `cwd`.

## Evidence

- `crates/ertangle-tui/src/draw.rs:1865-1885`: sidebar renders flat rows with both `project_name` and `[host_name]` on every line.
- `crates/ertangle-tui/src/app.rs:594-620`: `visible_sessions_with()` passes `self.scope_here` and `&self.home_project` into `tree_order_sessions()` for every host in `self.hosts`.
- `crates/ertangle-tui/src/hosts.rs:153-162`: `HostRouter::send()` falls back to `self.writers.get_mut(&self.active_host)` when `self.writers.get_mut(&host)` is `None`.
- `crates/ertangle-daemon/src/config.rs:385-393`: `RemoteHostCfg` has no `default_cwd` field.

## Analysis / decisions

Settled design decisions:
- **Host-grouped collapsible tree** (enabled only when `has_multiple_hosts()` is true; single-host UI stays unchanged):
  - Group sidebar items under selectable host headers (`▾ ● local (3)`, `▾ ● gpu-box (2)`, `▸ ◌ macbook (offline)`).
  - Remove per-row `[host_name]` prefixes inside grouped rows.
  - Sidebar cursor (`j`/`k` and mouse click) can land on host headers: `Enter`/`Space` toggles fold/unfold; pressing `n` on a host header starts a new session directly on that host (works even when the host has 0 sessions); hovering an offline host shows its last error in the status bar.
- **`scope_here` semantics**: apply `scope_here` only to `"local"`. Remote hosts show all active sessions by default.
- **Safe remote spawn `cwd`**: add optional `default_cwd: Option<String>` to `RemoteHostCfg`. When spawning on a remote host, use `default_cwd` if configured, otherwise pre-fill from the selected remote session's `cwd` or offer known remote project paths for editing—never pass local `home_project` to a remote host. Clearly display the target host in the spawn UI / prompt bar.
- **No silent fallback in `HostRouter::send`**: if a request targets a specific host whose writer is disconnected/absent, return an explicit error instead of forwarding to `active_host`.

## Implementation

1. Add `default_cwd: Option<String>` to `RemoteHostCfg` in `crates/ertangle-daemon/src/config.rs` (global config only, ignored in repo config).
2. Introduce a sidebar item model (`SidebarRow::HostHeader(String)` | `SidebarRow::Session { host, id }`) and `collapsed_hosts: BTreeSet<String>` in `crates/ertangle-tui/src/app.rs`.
3. Update `visible_sessions_with()` so `scope_here` is passed as `false` for non-local hosts.
4. Update `draw.rs`, `input.rs`, and `mouse.rs` to render host headers without per-row `[host]` prefixes, support cursor landing/folding/spawning on host headers, and show the active target host clearly in the prompt/spawn UI.
5. Update `HostRouter::send()` in `crates/ertangle-tui/src/hosts.rs` to fail explicitly when the target host is not connected.
6. Update `docs/CONFIG.md`, `docs/CONFIG.zh-TW.md`, and i18n catalogs (`make i18n-extract`, `locales/en.po`, `make i18n-check`) for any new strings.

## Acceptance criteria

- Multi-host sidebar groups sessions under collapsible, selectable host headers with no repeated `[host]` per-row prefix.
- Single-host mode remains visually identical to before.
- `scope_here = true` no longer hides remote host sessions.
- Spawning on a remote host never sends the local `home_project` path as `cwd`, and `default_cwd` / remote path selection works as specified.
- `HostRouter::send()` returns an error instead of falling back to `active_host` when a target host is disconnected.
- `cargo test -p ertangle-tui -p ertangle-daemon` and `make pre-commit` pass.
