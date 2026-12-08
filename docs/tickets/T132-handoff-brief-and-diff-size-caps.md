# T132 — Cap `handoff` brief tail and diff attachment size to prevent Turn-1 context bloat

Status: ready-for-agent
Priority: P1 / Scope: `ertangle-daemon` (`handoff.rs`, `handlers/session.rs`) / Depends on: —

## Problem

Analysis of recent Antigravity handoff sessions in `~/.gemini/antigravity-cli/brain/` revealed massive Turn-1 token bloat injected by `ertangle handoff`:

- `coordinator/7204→antigravity` started Turn 1 at **110,161 tokens** (188 KB prompt, of which `## 它最後的輸出 (最近幾十行)` alone was **175,758 bytes**).
- `coordinator/eb13→antigravity` started Turn 1 at **85,357 tokens** (133 KB prompt, of which the attached `handoff.diff` was **124,977 bytes**).
- `coordinator/a6ee→antigravity` started Turn 1 at **65,645 tokens**.

Because the successor session ran 105–141 turns after handoff, this single oversized Turn-1 blob was re-read every turn, wasting **~25 million input tokens** across just 3 handoffs.

## Evidence

- `crates/ertangle-daemon/src/handoff.rs:9, 59-65, 233-239`: `TAIL_LINES = 40` caps only the *count* of transcript entries, with no per-line or total byte cap; a single long transcript entry (tool output, diff, or markdown block) can be tens of KB.
- `crates/ertangle-daemon/src/handoff.rs:135-173`: `tasks` and `created_open_tasks` inline full multi-paragraph `t.detail` for every open task (e.g., 4+ KB on `7204→antigravity`).
- `crates/ertangle-daemon/src/handoff.rs:179-197`: `unread` bus messages have no byte cap.
- `crates/ertangle-daemon/src/handlers/session.rs:1748-1763`: calls `compute_worktree_diff(wt)` (no `max_lines` or folding options) and truncates only at **200 * 1024 bytes (200 KB)**, attaching it verbatim as `handoff.diff` into Turn 1.

## Analysis / decisions

- Bound every variable-size section in `build_handoff_brief` (`handoff.rs`) with UTF-8 safe byte caps:
  - `MAX_TAIL_LINE_BYTES: usize = 300` (truncate each individual tail line safely at char boundary with `…`).
  - `MAX_TAIL_TOTAL_BYTES: usize = 6 * 1024` (take newest lines from the end until the total budget is reached, then reverse back to chronological order; prepend `… (truncated)` notice when older tail lines are dropped).
  - `MAX_TASK_DETAIL_BYTES: usize = 200` for `tasks` (assigned to this session) and omit `detail` (or cap at 120 bytes) for `created_open_tasks` (which are assigned to *other* workers; coordinator can query `ertangle_task_list` if needed).
  - `MAX_PROMPT_BYTES: usize = 2 * 1024` for `first` prompt and `MAX_FOLLOWUP_BYTES: usize = 300` per follow-up prompt.
  - `MAX_UNREAD_TOTAL_BYTES: usize = 4 * 1024` across unread messages.
  - Overall hard cap on the assembled brief (`MAX_BRIEF_BYTES: usize = 16 * 1024`, ~4k tokens).
- Bound `handoff.diff` in `handlers/session.rs:1748-1763`:
  - Use `compute_worktree_diff_with_options(wt, &DiffOptions { max_lines: 200, ..Default::default() })` so lockfiles and generated files are folded by default.
  - Lower the byte cap from `200 * 1024` to `12 * 1024` (12 KB, ~3k tokens), ensuring UTF-8 char-boundary safe truncation (`floor_char_boundary` loop — note the existing `text.truncate(200 * 1024)` could panic on a multi-byte UTF-8 boundary!).
  - When truncated, append a concise hint reminding the successor agent to run `git diff --stat` or `git diff <path>` on demand.
- Not confirmed: whether any downstream caller expects the exact untruncated `handoff.diff` text; existing unit tests in `handoff.rs` and `tests.rs` should be checked and updated if any assert >12 KB output.

## Implementation

1. **`crates/ertangle-daemon/src/handoff.rs`**:
   - Add UTF-8 safe helper `truncate_utf8(s: &str, max_bytes: usize) -> String`.
   - Apply per-line and total byte caps to `tail`, `prompts`, `tasks`, `created_open_tasks`, `unread`, and a final safety cap on the returned briefing string.
   - Add unit tests verifying that 200 KB transcript tail lines, huge task details, and multi-byte Chinese strings are truncated safely without panicking and stay under `MAX_BRIEF_BYTES`.
2. **`crates/ertangle-daemon/src/handlers/session.rs`**:
   - Replace `compute_worktree_diff(wt)` with `compute_worktree_diff_with_options(wt, &DiffOptions { max_lines: 200, ..Default::default() })`.
   - Lower truncation cap from `200 * 1024` to `12 * 1024` using UTF-8 char-boundary safe truncation (also fixing the potential UTF-8 panic!).
   - Add/update test verifying `handoff.diff` attachment is folded and bounded to `<= 12 KB + notice`.

## Acceptance criteria

1. `build_handoff_brief` never exceeds `16 KB` even with 200 KB transcript entries, huge task details, or large unread messages, and handles multi-byte UTF-8 safely.
2. `handoff.diff` uses folded diff options (`max_lines: 200`) and is UTF-8 safely capped at `12 KB`.
3. Existing handoff behavior (checkpoint, role-change notice, live children list, task IDs, unread senders) remains intact.
4. `make pre-commit` and `cargo test --workspace` pass.
