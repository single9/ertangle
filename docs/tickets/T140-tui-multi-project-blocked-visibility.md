# T140 — Strengthen multi-project and question-only blocked visibility in TUI

Priority: P2 / Scope: `ertangle-tui` (`draw.rs`, `app.rs`) / Depends on: —

Status: ready-for-agent

## Problem

The TUI already provides `w` (`jump_to_pending()`) to cycle through sessions waiting on permissions or questions, along with a yellow permission banner at the top. However, in multi-project workflows (when the user is viewing Project A while a session in Project B is waiting) or when a session is blocked only on a pending human question (with no pending permission request), the blocked state can be easy to miss or disorienting to locate.

## Evidence

- `crates/ertangle-tui/src/draw.rs:1295-1327`: question-only pending banner already renders in Cyan with `(按 w 跳到該 session 回答)`.
- `crates/ertangle-tui/src/app.rs:1170-1182`: `jump_to_pending()` looks up `target` inside `self.session_ids()`, which is filtered by `self.scope_here`. When `scope_here == true` and the pending session belongs to another project, the top banner still tells the user to press `w`, but `jump_to_pending()` silently returns `false` and does nothing.
- `crates/ertangle-tui/src/draw.rs:1376-1420`: `draw_session_tabs` highlights waiting sessions in the current tab list, which does not show sessions belonging to other filtered-out projects.

## Analysis / decisions

Settled design decisions:
- When `scope_here == true` and `jump_to_pending()` (`w`) targets a pending session in another project, automatically switch `scope_here = false` (showing all projects) so the jump always succeeds, and display a brief status note indicating the cross-project jump.
- Keep existing Cyan (question) and Yellow (permission) top banners; ensure both remain visible and actionable regardless of `scope_here`.

## Implementation

1. Update `jump_to_pending()` in `crates/ertangle-tui/src/app.rs` so that if `target` is not in the current `scope_here`-filtered `session_ids()`, it sets `self.scope_here = false`, recalculates indices, jumps to `target`, and sets a concise status message.
2. Add TUI unit tests in `crates/ertangle-tui/src/tests.rs` covering `scope_here = true` + pending permission/question in another project, verifying `w` unlocks `scope_here` and focuses the target session (and reopens its question picker if applicable).
3. If any user-facing strings change, run `make i18n-extract`, update `locales/en.po`, and verify `make i18n-check`.

## Acceptance criteria

- Pending permissions and pending questions are both surfaced prominently in the TUI regardless of whether they belong to the currently active project.
- Pressing `w` consistently navigates to the next blocked session and opens/focuses its actionable prompt.
- `cargo test -p ertangle-tui` and `make pre-commit` pass.
