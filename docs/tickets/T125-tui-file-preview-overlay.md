# T125: TUI modal file preview overlay for clicked `file://` links

Priority: P2 / Scope: `ertangle-tui`, `docs` / Depends on: none
Status: ready-for-agent

## Problem

Agents frequently reference files with clickable links such as `[markdown.rs](file:///path/to/markdown.rs#L120-L160)`.

- Over SSH or headless Linux, `xdg-open` cannot open files on the user's local machine (currently falls back to copying the URL via OSC 52).
- Even on local desktops, `xdg-open` / `open` ignores `#L<start>-L<end>` line fragments and cannot jump to the referenced lines.
- Web UI already provides an in-app preview sheet (`openFileActionSheet`), whereas TUI has no built-in way to inspect a referenced file without leaving the TUI.

Adding a permanent fourth pane would crowd narrow terminals and SSH windows. A centered read-only modal overlay solves both SSH and local workflows with zero layout cost when closed.

## Requirements

### 1. Trigger & Link Dispatch (`crates/ertangle-tui/src/mouse.rs`)
- Clicking a `file://` link (either a Markdown link target or a plain `file://` URL in the transcript) opens the TUI file preview overlay instead of launching `xdg-open`.
- Clicking an `http://` or `https://` URL keeps existing behavior: open in local browser when GUI is available, or copy via OSC 52 over SSH/headless.
- If the target path does not exist, is a directory, or cannot be read, show a clear status message without opening a broken overlay.

### 2. URL & Line-Range Parsing
- Strip `file://` and percent-decode path segments (e.g. `%20` → space).
- Parse optional GitHub/Markdown line fragments:
  - `#L42` → single line `42..=42`
  - `#L42-L60` or `#L42-60` → inclusive range `42..=60`
- Invalid or out-of-bounds line numbers degrade gracefully (clamp or ignore without panicking).

### 3. Safe Bounded Reading & Binary Handling
- Cap reads at `PREVIEW_MAX_BYTES` (e.g. 512 KiB) and `PREVIEW_MAX_LINES` (e.g. 5,000 lines); display a footer/header truncation badge when truncated.
- Check the first 8 KiB for NUL bytes (or invalid UTF-8 lossy ratio) to detect binary files (images, executables, archives). For binary files, still open the overlay with a concise metadata view (path, file size, "binary file cannot be previewed") so the user can press `y` to copy the path or `o` to open externally on local GUI.

### 4. Overlay Layout & Interaction (`crates/ertangle-tui/src/draw.rs`, `app.rs`, `input.rs`, `mouse.rs`)
- Centered modal overlay (~85% width × 80% height, clamped to terminal bounds) cleared with `ratatui::widgets::Clear`.
- **Header**: filename, full path (or repo-relative path), optional `#L<start>-L<end>` badge, and scroll percentage.
- **Body**: line-numbered view (right-aligned dim gutter + content), with lines in the target `#L` range highlighted and auto-scrolled into view (~3 lines of top context).
- **Footer**: keybinding hints (`j/k` scroll, `PgUp/PgDn` page, `g/G` top/bottom, `y` copy path, `o` open externally, `Esc/q` close).
- **Mouse**: wheel scrolls the overlay; clicking outside the modal dismisses it.
- **Keyboard**: while open, the overlay captures navigation keys (`j`/`k`/`Up`/`Down`, `Ctrl+d`/`Ctrl+u`, `PgUp`/`PgDn`, `g`/`G`, `y`, `o`, `Esc`/`q`).
  - `y`: copies the file path (with `#L...` if present, or clean path) via `write_clipboard`.
  - `o`: opens externally via `open_external` on local GUI, or copies via OSC 52 over SSH/headless.

### 5. i18n & Documentation
- Wrap all new user-facing UI strings in `tr!(...)`, run `make i18n-extract`, fill English translations in `locales/en.po`, and verify `make i18n-check`.
- Document the file preview overlay and its keybindings in `docs/TUI-GUIDE.md` and `docs/TUI-GUIDE.zh-TW.md`.

## Acceptance Criteria

1. Clicking a `file://...#L10-L20` link in TUI opens the centered preview overlay scrolled to line 10 with lines 10–20 highlighted.
2. Works identically over SSH (no `xdg-open` failure, `y` copies via OSC 52).
3. Large files (>512 KiB) and binary files are handled safely without freezing or panicking.
4. Unit tests cover:
   - `file://` URL decoding and `#L42` / `#L42-L60` / `#L42-60` fragment parsing (including invalid fragments).
   - Binary detection and bounded truncation.
   - Auto-scroll target calculation, keyboard/mouse scrolling, `y` copy, and `Esc`/`q`/outside-click dismissal.
5. `make pre-commit` and `cargo test -p ertangle-tui` pass.
