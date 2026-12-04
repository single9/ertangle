# T121 — Configurable Automatic Code Review & Verdict Loop

Priority: P2　Scope: `ertangle-core`, `ertangle-protocol`, `ertangle-daemon`, `ertangle-tui`, `docs`　Depends on: T34, T107

Status: needs-triage

## Problem

`ertangle` already supports `Role::Reviewer`, task `Review` status notifications (T34), deterministic task contracts, and an automated merge queue (T107), but automatic code review after work completes still has four structural gaps:

1. **Silent no-op when no `Reviewer` session is pre-spawned**: `notify_reviewer_on_review` only looks up an already-live `Role::Reviewer` session in the same project. If none is running, transitioning a task to `review` silently does nothing.
2. **Workers default to `done` and bypass `review`**: The standard worker collaboration workflow calls `ertangle_task_update(status="done", report=...)`, so tasks go straight to `Done` (and into `auto_merge_queue` when enabled) without ever passing through a review stage.
3. **No structured verdict or bounded rework loop**: Reviewers can only send free-form bus messages. There is no structured `approve` / `request_changes` verdict that gates `auto_merge_queue`, automatically transitions an approved task to `Done`, or routes requested changes back to the original worker with a retry cap.
4. **No single-session review trigger**: Users working with a single agent session (without the task board) have no option to automatically run a read-only code review when a turn finishes with non-empty git changes.

## Evidence

- `crates/ertangle-daemon/src/handlers/task.rs:140-192` — `notify_reviewer_on_review` searches `inner.state.sessions` for a live `Role::Reviewer` in the same `project_root` and does nothing when `reviewer` is `None`.
- `crates/ertangle-daemon/src/handlers/task.rs:320-398` — `handle_update` evaluates `TaskContract` on `Done` / `Review`, emits `TaskChanged`, calls `spawn_auto_merge_if_enabled` immediately on `now_done && !was_done` (line 392), and only notifies a reviewer on `now_review && !was_review` (line 396).
- `crates/ertangle-daemon/src/handlers/worktree.rs:125-210` — `spawn_auto_merge_if_enabled` and `run_auto_merge` check `cfg.git.auto_merge_queue()` and task contracts, but have no review-approval gate.
- `crates/ertangle-daemon/src/lib.rs:791-844` — `became_idle` handles turn completion (`scan_bg_procs_for_session`, `auto_compact_if_needed`, `flush_queue_if_idle`, `nudge_unread_if_idle`), which is the natural hook point for `on_turn_with_diff`.
- `crates/ertangle-daemon/src/config.rs:566-620` — `Config` has `GitCfg` (`pre_merge_command`, `merge_strategy`, `auto_merge_queue`) and `SandboxCfg`, but no `[review]` section.
- `crates/ertangle-core/src/lib.rs:530-585` — `Task` currently stores `status`, `assignee`, `created_by`, `depends_on`, `project_root`, `contract`, and `updated_ms`, with no review round or verdict tracking.
- `crates/ertangle-tui/src/settings.rs:14-75` — `Item` / `ITEMS` expose `config.toml` toggles in TUI `:settings` (`Space ,`), where review settings should also be configurable.

## Analysis / decisions

### 1. Configuration schema (`[review]`)

Add a new `[review]` section (`ReviewCfg`) to `config.toml`, default-disabled so existing workflows do not incur unexpected token usage:

```toml
[review]
mode = "off"                  # "off" | "on_review" | "on_task_done" | "on_turn_with_diff"
spawn_if_missing = true       # Auto-spawn an ephemeral Reviewer if no live Reviewer exists in the project
auto_archive_ephemeral = true # Stop/archive daemon-spawned ephemeral Reviewer after verdict submission
read_only_sandbox = true      # Force read_only outer OS sandbox on auto-spawned Reviewers (global floor)
gate_merge = true             # Require Approved verdict before auto_merge_queue merges a worker branch
max_rounds = 2                # Max request_changes -> worker fix -> re-review cycles (clamped to 1..=5)
focus = []                    # Optional review focus hints, e.g. ["correctness", "security", "conventions"]
```

**Global vs. project layering rules**:
- `.ertangle/config.toml` may override `mode`, `spawn_if_missing`, `auto_archive_ephemeral`, `gate_merge`, `max_rounds`, and `focus`.
- `read_only_sandbox` follows the same security rule as `[sandbox]`: project-level config cannot weaken it from `true` to `false`.
- Auto-spawned reviewers inherit `[roles.reviewer]` (`agent`, `model`, `effort`) and fall back to `[defaults].worker_order` / quota-aware selection (preferring a different or cheaper model when configured in `[roles.reviewer]`).

### 2. Trigger modes

| Mode | Trigger point | Behavior |
| --- | --- | --- |
| `off` (default) | Manual `status = "review"` only | Preserves existing T34 behavior: notifies an already-live `Reviewer` if one exists; never auto-spawns. |
| `on_review` | Task transitions to `TaskStatus::Review` | Reuses an idle/live project `Reviewer` or auto-spawns an ephemeral `Reviewer` (when `spawn_if_missing = true`). |
| `on_task_done` | Worker marks task `TaskStatus::Done` | If the task is not yet `ReviewVerdict::Approve` and the worker's worktree has a non-empty diff, intercepts the transition: sets `status = Review`, `pending_done_after_review = true`, and dispatches the reviewer. Empty-diff or non-worktree tasks proceed directly to `Done`. |
| `on_turn_with_diff` | Non-reviewer session becomes `Idle` (`lib.rs:834`) | Computes a lightweight diff hash of the session's cwd/worktree. If non-empty and different from `last_reviewed_diff_hash`, dispatches an advisory (`Comment`) review without requiring a task on the board. |

### 3. Structured verdict protocol & state machine

Add `ReviewVerdict` (`Approve`, `RequestChanges`, `Comment`) in `ertangle-core`, plus backward-compatible (`#[serde(default)]`) fields on `Task`:
- `review_round: u32`
- `review_verdict: Option<ReviewVerdict>`
- `pending_done_after_review: bool`

Add a structured MCP tool `ertangle_review_submit` (and daemon `Request::ReviewSubmit`):
- Parameters: `verdict: "approve" | "request_changes" | "comment"`, `summary: String`, optional `task_id: String`, optional `session: String`.
- **On `Approve`**:
  1. Set `task.review_verdict = Some(ReviewVerdict::Approve)`.
  2. If `task.pending_done_after_review` is `true`, clear the flag, transition `task.status = TaskStatus::Done`, run `unblock_dependents`, and invoke `spawn_auto_merge_if_enabled` (which now passes the merge gate).
  3. Send concise bus message `REVIEW_APPROVED <task_id|session> <summary>` to the parent coordinator (or user status).
  4. If the reviewer was daemon-spawned ephemeral and `auto_archive_ephemeral = true`, stop/archive it once its turn completes.
- **On `RequestChanges`**:
  1. Increment `task.review_round` and set `task.review_verdict = Some(ReviewVerdict::RequestChanges)`.
  2. If `task.review_round <= cfg.review.max_rounds()`:
     - Transition `task.status = TaskStatus::Doing`.
     - Deliver `REVIEW_CHANGES <task_id> (round <n>/<max>) <summary>` to the original worker (auto-resuming if exited and resumable; otherwise escalating to parent).
  3. If `task.review_round > cfg.review.max_rounds()`:
     - Transition `task.status = TaskStatus::Blocked`.
     - Notify parent coordinator / user with `REVIEW_ESCALATED <task_id> max rounds reached: <summary>`.
- **On `Comment`**:
  - Deliver advisory review summary to the target session / user without altering task status or blocking merge.

### 4. Merge queue gate (`gate_merge`)

In `run_auto_merge` (`crates/ertangle-daemon/src/handlers/worktree.rs`):
- When `cfg.review.mode() != ReviewMode::Off && cfg.review.gate_merge()`:
  - Check tasks assigned to `sid` that have non-empty worktree diffs.
  - If any task lacks `review_verdict == Some(ReviewVerdict::Approve)`, abort/defer auto-merge and report `MERGE_DEFERRED <label> awaiting code review` instead of merging unreviewed code.

### 5. Safety, quota, and anti-recursion guards

- **No reviewer recursion**: Never trigger auto-review for sessions with `role == Role::Reviewer`.
- **In-flight deduplication**: Track active review keys `(task_id | session_id, diff_hash)` in daemon runtime state so rapid status updates or repeated idle transitions never spawn duplicate reviewers.
- **Budget & quota respect**: Before auto-spawning an ephemeral reviewer, run the existing `[limits]` (`tree_usd`, `max_children`, `max_depth`) and quota checks (`QUOTA_WARN` / `reached`). If blocked, emit a clear warning (`REVIEW_SKIPPED <id> <reason>`) and escalate to the parent/user instead of failing silently.
- **Token-efficient reviewer prompt**: Instruct auto-spawned reviewers to call `ertangle_diff(session=..., stat_only=true)` first, then inspect relevant `paths`, and conclude with a single `ertangle_review_submit(...)` call (terminating immediately afterward per the Zero Pleasantries policy).
- **No worktree overhead**: Ephemeral reviewers do not need a dedicated git worktree (`worktree = false`) because they inspect the worker's worktree read-only via `ertangle_diff` and (when `read_only_sandbox = true`) run inside `SandboxMode::ReadOnly`.

### 6. Unconfirmed / open design points

- **Per-task override**: Whether `TaskContract` should also gain an optional `require_review: Option<bool>` field so coordinators can force or skip review on individual tasks regardless of `[review].mode`.
- **TUI & Web visibility**: Exact visual badges for review state (e.g. `R1/2`, `✓`, `✗`) in the TUI Tasks panel and Web PWA task view.
- **Non-git directories**: Confirm `on_turn_with_diff` cleanly no-ops when a session's `cwd` is not inside a git repository.

## Implementation

1. **`ertangle-core`**:
   - Add `ReviewVerdict` enum (`Approve`, `RequestChanges`, `Comment`) and optional review tracking fields (`review_round`, `review_verdict`, `pending_done_after_review`) to `Task` with `#[serde(default)]`.
2. **`ertangle-protocol`**:
   - Add `Request::ReviewSubmit { task_id: Option<String>, session: Option<String>, verdict: ReviewVerdict, summary: String }`.
3. **`ertangle-daemon`**:
   - `config.rs`: Add `ReviewMode` and `ReviewCfg` (`[review]`), global/local layering with `read_only_sandbox` floor, and `config_set` support.
   - `handlers/review.rs` (new focused module): Implement reviewer lookup / ephemeral auto-spawn (with quota/budget checks, `read_only` sandbox override, and in-flight dedup), `handle_review_submit`, verdict state transitions, and diff-hash tracking for `on_turn_with_diff`.
   - `handlers/task.rs`: Wire `on_review` and `on_task_done` interception in `handle_update`; replace the inline `notify_reviewer_on_review` helper with the new review dispatcher.
   - `handlers/worktree.rs`: Enforce `gate_merge` in `run_auto_merge`.
   - `lib.rs`: Hook `on_turn_with_diff` into `became_idle` (after `auto_compact_if_needed`, only when no queued prompt is flushed).
   - `mcp.rs`: Register `ertangle_review_submit` MCP tool and expose concise instructions to `Role::Reviewer` sessions in `collab.rs`.
4. **`ertangle-tui` & `docs` / `locales`**:
   - `settings.rs`: Add `[review]` items (`ReviewMode`, `ReviewSpawnIfMissing`, `ReviewGateMerge`, `ReviewMaxRounds`) to `:settings` (supporting Global/Project scope toggle).
   - Update `docs/CONFIG.md`, `docs/CONFIG.zh-TW.md`, `docs/TUI-GUIDE.md`, `docs/TUI-GUIDE.zh-TW.md`, and `locales/en.po`.

## Acceptance criteria

- Unit tests for `[review]` config parsing, defaults (`mode = "off"`), `max_rounds` clamping, and repo-local layering (verifying `read_only_sandbox` cannot be weakened by `.ertangle/config.toml`).
- Unit/daemon tests for `on_review` auto-spawning an ephemeral reviewer when none is running, and reusing an existing live reviewer when present.
- Unit/daemon tests for `on_task_done` intercepting a non-empty-diff worker task into `Review` (`pending_done_after_review = true`), then transitioning to `Done` and triggering `auto_merge_queue` upon `ReviewVerdict::Approve`.
- Unit/daemon tests for `ReviewVerdict::RequestChanges` routing feedback back to the worker up to `max_rounds`, and escalating to `Blocked` once `max_rounds` is exceeded.
- Unit/daemon tests for `on_turn_with_diff` debouncing via diff hash and ignoring `Role::Reviewer` sessions.
- Unit/daemon tests for `gate_merge` deferring unapproved branches and budget/quota exhaustion degrading gracefully to `REVIEW_SKIPPED`.
- `make pre-commit` and `cargo test` pass with zero warnings.
