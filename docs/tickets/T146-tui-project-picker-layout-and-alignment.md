# T146 — Redesign project picker layout, CJK column alignment, and visual hierarchy

Priority: P2 / Scope: `ertangle-tui` (`menu.rs`, `draw.rs`) / Depends on: —

Status: ready-for-agent

## Problem

The TUI project picker (`p` / `:project` / `:project open`) is hard to read and visually misaligned:

1. **Broken CJK alignment**: `start_project_picker()` formats rows with Rust `{:<16}` / `{:<14}`, which pads by Unicode scalar count rather than terminal display width (`unicode-width`). Wide CJK names (such as `全部專案` or Chinese repo names) shift subsequent columns out of alignment.
2. **Ragged overflow on long project names**: names longer than 16 chars (e.g. `2d-pixel-art-anitmation`, `tiya-and-eagle-assets`) overflow without truncation, pushing the count and path columns unevenly to the right.
3. **Cramped modal width**: `draw_picker()` treats `PickStage::Project` as narrow (`max_w = 72`) even though each row includes name, counts, and a full absolute filesystem path.
4. **No visual hierarchy or path shortening**: the active marker (`✓`), project name, live/total count badge, and full raw path (`/mnt/.../Development/...`) are concatenated into a single flat unstyled `String` with no `~/` contraction, middle truncation, or dimmed path styling.
5. **No visual separation** between "All Projects", projects with active (`live > 0`) sessions, and inactive/archived projects (`0 live`).

## Evidence

- `crates/ertangle-tui/src/menu.rs:2155-2174`: builds plain `format!("{} {:<16} {:<14} {r}", ...)` strings without `unicode-width` padding, truncation, or styled spans.
- `crates/ertangle-tui/src/draw.rs:757-765`: `is_wide` excludes `PickStage::Project`, capping modal width at `72` columns.

## Analysis / decisions

- Widen `PickStage::Project` in `draw_picker()` (e.g. include in `is_wide`, up to `96` columns clamped to terminal width).
- Render `PickStage::Project` rows with structured styled `Span`s (rather than a single pre-formatted flat string) calculated dynamically from the modal's inner width using `unicode_width::UnicodeWidthStr` + `truncate_width`:
  - **Marker + color dot**: `✓` (or space) + project color dot (`project_color(root)`).
  - **Project name**: bold, truncated and padded to a fixed display-column width using `unicode-width` (works identically for ASCII and CJK).
  - **Counts badge**: right-aligned or fixed-width compact badge (e.g. `2 live / 5` highlighted in green/cyan when `live > 0`, dimmed `(3)` or `(0)` when inactive).
  - **Path**: `~/`-shortened and middle-truncated to fit remaining width, styled in `Color::DarkGray` so it supports scanning without competing with the project name.
- Preserve fuzzy/substring filtering on both project name and full path (`Picker::visible()`).
- Keep "All Projects" pinned at the top (visually distinguished), followed by active (`live > 0`) projects first, then inactive projects.

## Implementation

1. Include `PickStage::Project` in `is_wide` in `crates/ertangle-tui/src/draw.rs`.
2. Add dedicated structured row rendering for `PickStage::Project` in `crates/ertangle-tui/src/draw.rs` (computing exact display-column widths with `unicode_width`, `~/` path contraction + middle truncation, styled spans for active mark, dot, bold name, live badge, and dimmed path).
3. Ensure `start_project_picker()` in `crates/ertangle-tui/src/menu.rs` preserves clean metadata (or structured row data) so filtering matches both project name and full path without corrupting rendered columns.
4. Add unit tests in `crates/ertangle-tui/src/tests.rs` verifying CJK + long ASCII project name alignment, narrow terminal truncation (no overflow/panic), and filter matching on name and path.

## Acceptance criteria

- Columns in the project picker align strictly across mixed ASCII and CJK project names at both wide and narrow terminal widths.
- Long project names and deep filesystem paths truncate gracefully (`~/` + middle-ellipsis) with clear visual hierarchy (bold name, highlighted live count, dimmed path).
- Filtering by either project name or path continues to work accurately.
- `cargo test -p ertangle-tui` and `make pre-commit` pass.
