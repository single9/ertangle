# T140 — Strengthen multi-project and question-only blocked visibility in TUI

Priority: P2 / Scope: `ertangle-tui` (`draw.rs`, `app.rs`) / Depends on: —

Status: ready-for-agent

## Problem

The TUI already provides `w` (`jump_to_pending()`) to cycle through sessions waiting on permissions or questions, along with a yellow permission banner at the top. However, in multi-project workflows (when the user is viewing Project A while a session in Project B is waiting) or when a session is blocked only on a pending human question (with no pending permission request), the blocked state can be easy to miss or disorienting to locate.

## Evidence

- `crates/ertangle-tui/src/app.rs:1150-1225`: `jump_to_pending()` collects sessions from `pending_permissions` and `pending_questions`, and reopens dismissed question pickers.
- `crates/ertangle-tui/src/draw.rs:1340-1373`: yellow top banner formats `pending_permissions` with `(+N)` count and `(按 w 跳到該 session 後 a/d)`, but needs audit for question-only pending states and cross-project visibility.
- `crates/ertangle-tui/src/draw.rs:1376-1420`: `draw_session_tabs` highlights waiting sessions in the current tab list, which does not show sessions belonging to other collapsed/inactive projects.

## Analysis / decisions

- **To confirm**: inspect `draw_permission_banner` (or equivalent caller in `draw.rs`) to see what renders when `pending_permissions` is empty and `pending_questions` is non-empty, and verify how `jump_to_pending()` behaves when the target session belongs to another project or remote host.
- Keep the visual indicator minimal and consistent with existing TUI styling (e.g. a compact pending count badge with `w` hint in the status/top bar, and project-switcher badge if another project has waiting sessions).

## Implementation

1. Audit `draw.rs` and `app.rs` for three cases:
   - Pending question with zero pending permissions.
   - Pending permission or question in a non-active project.
   - Multi-host pending sessions (`app.hosts`).
2. Ensure the top/status indicator surfaces total blocked sessions (permissions + questions) with a clear `w` jump hint in all three cases, and that `w` reliably switches focus (including project context if filtered) to the waiting session.
3. Add TUI unit tests in `crates/ertangle-tui/src/tests.rs` covering question-only banners and cross-project `w` cycling.
4. If any user-facing strings change, run `make i18n-extract`, update `locales/en.po`, and verify `make i18n-check`.

## Acceptance criteria

- Pending permissions and pending questions are both surfaced prominently in the TUI regardless of whether they belong to the currently active project.
- Pressing `w` consistently navigates to the next blocked session and opens/focuses its actionable prompt.
- `cargo test -p ertangle-tui` and `make pre-commit` pass.
