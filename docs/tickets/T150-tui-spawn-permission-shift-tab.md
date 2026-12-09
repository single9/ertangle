# T150: Rebind TUI spawn permission cycling from Ctrl-E to Shift-Tab

Status: done

## Problem

In `Mode::Spawn`, permission policy cycling (`None -> Ask -> Auto -> Bypass`) was bound to `Ctrl-E`, which conflicted with Emacs `Ctrl-E` (end-of-line) and caused accidental `permission=ask` spawns.

## Solution

- Rebound `KeyCode::BackTab` (`Shift-Tab`) in `Mode::Spawn` to `cycle_spawn_permission(app)`.
- Freed `Ctrl-E` in `Mode::Spawn` to behave as end-of-line.
- Updated spawn prompt hints (`draw.rs`, `menu.rs`), `locales/en.po`, `docs/TUI-GUIDE.md`, `docs/TUI-GUIDE.zh-TW.md`, and `CHANGELOG.md`.
- Added unit test `spawn_backtab_cycles_permission_and_ctrl_e_moves_cursor_to_eol` in `crates/ertangle-tui/src/tests.rs`.
