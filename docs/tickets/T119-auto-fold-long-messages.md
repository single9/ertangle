# T119: Auto-fold long messages and shell output (TUI and Web UI)

Priority: P2 / Scope: `ertangle-tui`, `ertangle-daemon` web UI / Depends on: T118

## Problem

Long user prompts, `[Attached shell output]` prefixes and `!` / `!!` shell output push the conversation off screen.

## Evidence

- `crates/ertangle-tui/src/app.rs` `visible_transcript` folds only thoughts and tool runs.
- `crates/ertangle-daemon/src/web/index.html` `renderChatTranscriptNow` renders user and peer messages in full.
- `crates/ertangle-daemon/src/handlers/session.rs` `format_shell_transcript` emits a `text` fence followed by `[exit N]`.

## Analysis / decisions

- `L` is already bound to layout cycling, so the TUI toggle is `U` (also `:long` / `:expand`).
- TUI folds blocks over 12 lines. The Web UI folds over 12 lines or 800 characters, per message.
- Shell output is recognised by shape, not by the preceding `!` command, because other output can interleave.
- Not confirmed: manual verification in a real terminal and browser.

## Implementation

- TUI: `App::show_long` (default off), `fold_long_blocks` pre-pass in `visible_transcript`, cache keys and header badge.
- Web: `renderUserContent` / `renderAgentContent` wrap long content in `<details class="turn-collapse">`.

## Acceptance criteria

- Long prompts and shell output show a one-line summary with line count and preview; `U` expands and folds them.
- Short messages and existing thought / tool folding are unchanged.
- Each long message in the Web UI expands and collapses on its own.
