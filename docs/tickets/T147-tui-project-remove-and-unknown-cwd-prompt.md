# T147 — Remove projects from project picker and prompt on unknown startup directory

Priority: P2 / Scope: `ertangle-tui` (`menu.rs`, `app.rs`, `draw.rs`, `lib.rs`), `ertangle-daemon` (`config.rs`) / Depends on: T146

Status: ready-for-agent

## Problem

1. **No way to remove a project from the project list**: projects accumulated from `tui.projects`, `recent_projects`, or archived sessions stay in the project picker (`p` / `:project`) indefinitely unless the user manually edits `~/.config/ertangle/config.toml` or purges daemon history.
2. **Accidental non-project directories treated as projects on startup**: launching `ertangle` from `$HOME`, `/`, `/tmp`, or any directory not in the known project list immediately sets `active_project` / `home_project` to that directory without asking, polluting the project list and potentially spawning agents inside a home or system directory.

## Evidence

- `crates/ertangle-tui/src/menu.rs:2112-2140`: `start_project_picker()` aggregates projects from `all_project_roots()`, `cfg.tui.projects`, and `archived_sessions` with no removal action in `PickStage::Project`.
- `crates/ertangle-tui/src/app.rs:417-430`: `App::with_project()` unconditionally calls `resolve_active_project(initial_project.as_deref(), &cwd)` and sets `home_project` to `cwd` even when `cwd` is `$HOME`, a system directory, or not in any known project list.
- `crates/ertangle-daemon/src/config.rs:220-221`: `[tui]` stores `projects: Vec<String>` and `last_project: Option<String>` in global config.

## Analysis / decisions

1. **Removing a project from the project picker**:
   - In `PickStage::Project`, support a delete key (e.g. `d` or `Delete`, not active while typing in the filter input, or `Ctrl-D`) on any project row (excluding "All Projects").
   - If the project currently has live sessions (`live > 0`), refuse removal with a clear status message (e.g. "Stop or kill live sessions in this project before removing it") so active work is never orphaned.
   - For projects with `live == 0`: remove the path from `recent_projects` and `~/.config/ertangle/config.toml` `[tui].projects` (and clear `last_project` if it matched), and if it only reappeared due to archived/ended sessions, record it in an optional `[tui].hidden_projects` (or prune archived references) so it does not immediately bounce back into the picker.
   - If the removed project was `home_project`, switch view to `All Projects` (or the next known project).
2. **Startup prompt when launching from an unknown directory**:
   - Trigger condition: when TUI starts **without** an explicit `--project <path>` flag, after receiving the initial daemon `Snapshot`, check whether the resolved startup `cwd` is already in the known project set (`cfg.tui.projects` ∪ projects with sessions in daemon state).
   - If `cwd` is **not** in the known project set (e.g. `$HOME`, `/`, `/tmp`, or any new/unregistered folder), do **not** silently register it as a project; instead open a startup prompt modal offering:
     1. **Open current directory as a project** (`<shortened cwd>` — adds it to known projects and switches to it; show an extra warning badge if `cwd` is `$HOME` or a root/system directory like `/`, `/etc`, `/usr`, `/tmp`).
     2. **Choose another project** (opens `PickStage::Project` directly; or switches to `last_project` / `All Projects`).
   - If `--project <path>` was explicitly passed on the CLI, respect it directly without prompting.
   - On first run when there are zero known projects and `cwd` is a normal git repo (not `$HOME` / system dir), consider keeping the prompt lightweight so opening a repo directly is a single Enter.

## Implementation

1. Add project removal helper (updating in-memory `recent_projects` + persisting `[tui].projects` / `last_project` / `hidden_projects` in global config safely) and bind it in `PickStage::Project` in `crates/ertangle-tui/src/menu.rs` (with footer key hint in `draw.rs`).
2. Add startup unknown-directory detection after initial `Snapshot` in `crates/ertangle-tui/src/app.rs` / `crates/ertangle-tui/src/lib.rs`, opening a dedicated `PickStage::ConfirmStartupProject { cwd, is_system_or_home }` prompt when `initial_project` was `None` and `cwd` is not a known project.
3. Add unit tests in `crates/ertangle-tui/src/tests.rs` and `crates/ertangle-daemon/src/config.rs` covering:
   - Removing an idle/archived project vs refusing removal of a project with live sessions.
   - Startup from a known project (no prompt), explicit `--project` (no prompt), unknown `$HOME` / system dir (prompts with warning), and choosing either "open cwd" or "pick another project".
4. Update `docs/TUI-GUIDE.md`, `docs/TUI-GUIDE.zh-TW.md`, `docs/CONFIG.md`, `docs/CONFIG.zh-TW.md`, and i18n catalogs (`make i18n-extract`, `locales/en.po`, `make i18n-check`).

## Acceptance criteria

- Users can remove non-live projects directly from the project picker, and removed projects do not reappear on restart.
- Projects with live sessions cannot be accidentally removed from the picker.
- Launching `ertangle` (without `--project`) from `$HOME`, a system directory, or any unregistered folder prompts the user to either open that folder as a project or choose another project instead of silently adopting it.
- `cargo test -p ertangle-tui -p ertangle-daemon` and `make pre-commit` pass.
