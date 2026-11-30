# T112: TUI compact project switcher and mouse-enabled project picker

Status: ready-for-agent

Priority: P2 | Scope: `crates/ertangle-tui` | Depends on: T110

## Problem

The `Projects` panel introduced in T110 renders a multi-row list capped at 5 visible rows (`proj_h` clamped to `3..=7`) directly above `Sessions` in the left sidebar. In practice this creates three UX issues:

1. **Unknown list length and hidden overflow**: The `Projects` box displays only the static title `Projects` with no total count, no visible-range indicator, and no scrollbar. When a user has more than 5 projects, the remaining projects are silently clipped with no visual cue.
2. **Broken / incomplete mouse interaction**:
   - `handle_mouse` routes `ScrollUp` / `ScrollDown` unconditionally to the center view (`Transcript` / `Diff` / `Tasks`), ignoring cursor position. Users cannot scroll the sidebar or `Projects` list with the mouse wheel.
   - `Mode::Pick` overlays (including `Space P` / `:project`) have no mouse handling at all: clicks pass through to underlying sidebar/transcript regions, and wheel scrolling scrolls the background view.
   - Clicking row 0 ("All Projects") calls `toggle_scope`, which toggles *away* from All Projects if it is already active.
3. **Vertical space contention**: A 7-row `Projects` box permanently consumes a large slice of the left sidebar on typical 25–40 row terminals while still being too short to show a full project list.

## Evidence

- `crates/ertangle-tui/src/draw.rs:1630-1771`: `draw_projects` renders a `List` inside a `Block` titled `" Projects "` with no count or `Scrollbar`; `draw_sessions` caps height to `(proj_rows as u16 + 2).clamp(3, 7).min(area.height / 2)`.
- `crates/ertangle-tui/src/mouse.rs:21-39`: `MouseEventKind::ScrollUp` and `MouseEventKind::ScrollDown` never check `projects_area`, `sessions_area`, or active `Mode::Pick`.
- `crates/ertangle-tui/src/mouse.rs:40-105`: `MouseEventKind::Down(MouseButton::Left)` does not intercept clicks when `app.mode == Mode::Pick`, allowing clicks to hit background widgets; clicking row 0 calls `toggle_scope(app, None)`.
- `crates/ertangle-tui/src/menu.rs:1762-1829`: `start_project_picker` opens `PickStage::Project` without an "All Projects" entry, without live/total session counts, and without recency ordering.
- `crates/ertangle-tui/src/draw.rs:699-840`: `draw_picker` does not record its rendered `Rect` / visible row offset for mouse hit-testing and does not render a `Scrollbar` or visible range indicator.

## Analysis / decisions

- **Chosen design (Option A — compact switcher + mouse-enabled picker overlay)**:
  - Replace the capped multi-row `Projects` sidebar list with a compact **3-row** (1 content row + borders) switcher widget at the top of the left sidebar.
  - Show total project count in the switcher title (`Project (N)`) with a `[▾]` affordance, and show the active project (or "All Projects"), its live/total counts, and a compact badge when *other* projects have live sessions (e.g. `· +M live`).
  - Clicking anywhere on the switcher (or pressing `p` / `Space P` / `Enter` when focused) opens the centered `PickStage::Project` overlay.
  - Upgrade `PickStage::Project` to include an "All Projects" row at the top, sort projects by recency (`recent_projects`, then latest session timestamp, then name — matching `all_project_roots()`), display live/total counts and an active `✓` marker, and show visible range + `Scrollbar` when overflowing.
  - Add full mouse support to `Mode::Pick` overlays: left-click on a list row selects and confirms it; wheel up/down moves the picker cursor without scrolling the background; left-click outside the overlay dismisses it cleanly without bleed-through.
  - Route mouse wheel over `sessions_area` to scroll/move session selection instead of scrolling the center transcript.
- **Keyboard navigation preservation**:
  - Replace `SidebarFocus::OtherProject(usize)` with `SidebarFocus::ProjectSwitcher`.
  - Moving up past session 0 focuses `ProjectSwitcher`; pressing `Enter` opens the project picker; moving down returns to session 0 (or `EndedFold`).
  - Pressing `p` directly opens the project picker (`start_project_picker`).
  - Pressing `P` continues to toggle All Projects scope as before.
- **Not confirmed / out of scope**:
  - Dragging/resizing sidebar splits is out of scope.
  - Other overlays (help, settings, quota) mouse support is untouched beyond `Mode::Pick`.

## Implementation

1. **State & focus simplification (`crates/ertangle-tui/src/app.rs`)**:
   - Change `SidebarFocus::OtherProject(usize)` to `SidebarFocus::ProjectSwitcher`.
   - Remove `projects_offset` (no longer needed for a 1-row switcher); add `picker_area: Rect`, `picker_list_y: u16`, `picker_list_start: usize`, and `picker_list_rows: usize` (cleared each frame in `draw`) for picker mouse hit-testing.
   - Update `clamp_selection`, `move_selection`, `toggle_projects_focus` (opens `start_project_picker`), and `activate_sidebar_focus` (opens `start_project_picker` on `ProjectSwitcher`).
2. **Compact sidebar switcher (`crates/ertangle-tui/src/draw.rs`)**:
   - Update `draw_sessions` to reserve a fixed 3-row area for `draw_projects` whenever `area.height >= 7`.
   - Update `draw_projects` to render the single-row switcher with:
     - Title: `Project ({n})` (or `Projects ({n})`) and right-aligned `[▾]`.
     - Content: active project dot + name + counts (+ other-projects live badge when `scope_here && other_live > 0`), or `全部專案` + counts when `!scope_here`.
     - Highlight with `Modifier::REVERSED` when `app.sidebar_focus == Some(SidebarFocus::ProjectSwitcher)`.
3. **Enhanced `PickStage::Project` & picker chrome (`crates/ertangle-tui/src/menu.rs`, `crates/ertangle-tui/src/draw.rs`)**:
   - Add an `ALL_PROJECTS_VALUE` sentinel (`"__all_projects__"`) as row 0 of `start_project_picker` showing live/total counts and `✓` when `!app.scope_here`.
   - Order project rows by `recent_projects` → latest session time → name, merging `all_project_roots()`, `cfg.tui.projects`, and archived roots, with live/total counts and active `✓`.
   - Handle `ALL_PROJECTS_VALUE` in `PickStage::Project` confirmation by switching to All Projects (`scope_here = false`, resetting selection/caches, updating status).
   - Extract a shared helper `confirm_picker_selection(app, writer)` callable from both Enter key handling and mouse click handling.
   - In `draw_picker`: display `{start+1}–{end}/{total}` count in the border when `vis.len() > room` (or total count in title), render a vertical `Scrollbar` when `vis.len() > room`, and save `picker_area`, `picker_list_y`, `picker_list_start`, `picker_list_rows` on `App`.
4. **Mouse handling (`crates/ertangle-tui/src/mouse.rs`)**:
   - At the top of `handle_mouse`, intercept `app.mode == Mode::Pick`:
     - `ScrollUp` / `ScrollDown`: move `picker.cursor` by -1/+1 (clamped to `0..vis.len()`).
     - `Down(Left)` inside `picker_area`: if on a visible list row (`row >= picker_list_y && row < picker_list_y + picker_list_rows`), set `picker.cursor = picker_list_start + rel` and call `confirm_picker_selection(app, writer)`.
     - `Down(Left)` outside `picker_area`: dismiss picker (`app.picker = None; app.mode = Mode::Normal`).
     - Consume all other clicks/drags while `Mode::Pick` is active so nothing bleeds through.
   - For `projects_area`: left-click anywhere inside `app.projects_area` opens `start_project_picker(app)`.
   - For `ScrollUp` / `ScrollDown` in normal views: when cursor is inside `app.sessions_area`, scroll session selection (`move_selection(-1)` / `move_selection(1)`) and sync active host.
5. **i18n & tests (`locales/`, `crates/ertangle-tui/src/tests.rs`)**:
   - Update i18n catalogs (`make i18n-extract` + `locales/en.po` + `make i18n-check`).
   - Update existing T87/T110 sidebar tests for `ProjectSwitcher` and add unit tests covering compact switcher rendering, click-to-open picker, All Projects selection, picker mouse click/scroll/outside-dismiss, picker scrollbar/range display, and sidebar wheel scrolling.

## Acceptance criteria

- Left sidebar shows a compact 3-row project switcher displaying total project count, active project (or All Projects), live/total counts, and other-project live badge when applicable.
- Left-clicking anywhere on the switcher opens the `PickStage::Project` overlay.
- `PickStage::Project` lists "All Projects" + projects sorted by recency with counts, shows total/range and a scrollbar when overflowing, and supports typing to filter.
- In `Mode::Pick`, mouse wheel scrolls the picker list, left-clicking a row selects and confirms it, and left-clicking outside closes the overlay without triggering background widgets.
- Mouse wheel over `Sessions` scrolls sessions rather than the center transcript.
- `cargo test -p ertangle-tui` and `make pre-commit` pass with zero warnings.
