# T123: T119 / T120 review fixes (fold detection, clipboard, TUI cleanup)

Priority: P2 / Scope: `ertangle-tui`, `ertangle-daemon` (Web) / Depends on: T119, T120
Status: ready-for-agent

## Problem

A code review of T119 / T120 (`git diff 08b3b0e...2df7a26`) found detection gaps and structural smells.

## Evidence

1. `crates/ertangle-tui/src/app.rs` `shell_block_len` (near line 1680) and the Web regex (`crates/ertangle-daemon/src/web/index.html` ~3227) end a shell block at the first bare fence line, so output that contains a fence (e.g. `cat README.md`) never folds.
2. `crates/ertangle-tui/src/attach.rs`: the macOS path skips `text/uri-list`, so Finder-copied image files do not paste.
3. `crates/ertangle-tui/src/clipboard.rs` ~118: `write_clipboard` checks `cfg!(target_os = "macos")` itself instead of using the tested `choose_native`, so tests do not cover the running code.
4. `attach.rs` (+239 lines) mixes magic-byte detection, uri-list parsing, temp files, and per-OS probes (Divergent Change).
5. `app.rs` `toggle_long` duplicates `toggle_thoughts` / `toggle_tools`; the `!!` handling is duplicated in `commands.rs` `submit_prompt_or_route` and `execute_command`.
6. `crates/ertangle-tui/src/draw.rs` 2120-2410: `show_long` is threaded through ~10 call sites and needs `#[expect(clippy::too_many_arguments)]`.
7. `app.rs` `prompt_block_len` (`1 + …`) and `shell_block_len` (`i + 2`) use unchecked adds (rust-conventions §1).

## Acceptance criteria

- Shell blocks with inner fence lines fold in TUI and Web; tests for both shapes.
- macOS clipboard image paste tries the uri-list equivalent (Finder file URL via `osascript`) before `pngpaste`; covered by unit tests on the pure parsing part.
- `write_clipboard` uses `choose_native`.
- Image clipboard code lives in a new `clipboard_image.rs` module; `attach.rs` keeps only attachment logic.
- One shared toggle helper; one shared `!!` routing helper.
- `show_thoughts` / `show_tools` / `show_long` bundled into a `TranscriptFilter` passed by reference; the `too_many_arguments` expectation is removed.
- Saturating adds in block-length helpers.
