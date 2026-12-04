# Future Behaviors & Improvement Ideas

This document tracks candidate behaviors and workflow improvements for `ertangle` that have been discussed and evaluated, but are **not yet scheduled for implementation**. When an item is ready to be designed and built, promote it to a numbered ticket in [`docs/tickets/`](tickets/README.md).

> For the automatic code review specification that was already promoted to a ticket, see [T121 — Configurable Automatic Code Review & Verdict Loop](tickets/T121-auto-code-review.md).

---

## 1. Automated Merge-Queue Recovery Loop (`auto_resolve_on_conflict` / `auto_fix_on_check_fail`)

- **Problem**: `auto_merge_queue` (T107) currently aborts and emits `MERGE_FAILED` when `pre_merge_command` fails or a git merge conflict occurs, requiring manual intervention or explicit `:merge --resolve` (T34).
- **Proposed behavior**:
  - Add optional `[git]` settings: `auto_resolve_on_conflict = false`, `auto_fix_on_check_fail = false`, and `max_merge_retries = 2`.
  - On merge conflict, automatically invoke the T34 worktree-isolated conflict resolution flow (`prepare_conflict_in_worktree`) and wake/resume the worker session.
  - On `pre_merge_command` / `ertangle check` failure, feed the bounded failure tail back to the worker as a fix prompt, then re-enqueue the branch once the worker finishes.
  - Escalate to the parent coordinator / user after `max_merge_retries` is exhausted.
- **Dependencies**: T34, T107.

## 2. Project Default Task Contracts (`[contracts.default]`)

- **Problem**: Deterministic task contracts (`allowed_paths`, `forbidden_paths`, `max_diff_lines`, `require_clean_tree`, `verify_cmd`) must currently be supplied manually on every `ertangle_task_create` call.
- **Proposed behavior**:
  - Support `[contracts.default]` (and optional `[contracts.roles.worker]`) in `.ertangle/config.toml` so every newly created task automatically inherits baseline guardrails (e.g. `require_clean_tree = true`, `verify_cmd = "ertangle check"`, `forbidden_paths = [".env*"]`).
  - Keep security boundaries intact: repo-local config may only specify safe built-in verifiers (`"check"` / `"ertangle check"`), never arbitrary shell commands.
  - Explicit per-task contract fields merge/tighten on top of defaults.
- **Dependencies**: Task deterministic contracts (`ertangle-core/src/contract.rs`).

## 3. Stall & Tool-Loop Watchdog

- **Problem**: Background agents can burn quota by repeating the same failing tool call in a loop or hanging silently on a stalled subprocess without tripping budget limits.
- **Proposed behavior**:
  - Add `[limits]` options: `stall_timeout_secs` (default disabled) and `max_consecutive_tool_errors` (e.g. `5`).
  - Monitor tool-call failure streaks and silent-turn durations in the daemon.
  - On trigger, pause the session, notify the coordinator / user, and optionally trigger a structured checkpoint handoff to a fallback agent/model.
- **Dependencies**: T17, T32, structured checkpoint handoff.

## 4. Lifecycle Event Hooks & External Notifications (`[hooks]`)

- **Problem**: Currently only `pre_merge_command` (`[git]`) and turn-end `notify_command` (`[tui]`) exist as external command hooks.
- **Proposed behavior**:
  - Add a global-only `[hooks]` section supporting event-driven commands: `on_task_done`, `on_merge_done`, `on_question_pending` (with optional delay threshold, e.g. notify after 30s unanswered), and `on_budget_warn`.
  - Pass structured metadata via `ERTANGLE_HOOK_*` environment variables (redacted through `redact_secrets`) so users can easily integrate Slack, Discord, Telegram, or custom smoke tests alongside the Mobile Web PWA.
- **Security**: Strictly global `~/.config/ertangle/config.toml` only (repo-local config cannot register or modify hooks).
- **Dependencies**: T15, T30, T33.

## 5. Cross-Model Auto-Escalation (`auto_escalate`)

- **Problem**: Cost-effective default worker models occasionally get stuck on complex bugs or emit `TASK_BLOCKED`, requiring manual intervention to hand off to a stronger model.
- **Proposed behavior**:
  - Add optional `[handoff]` / `[roles.worker]` escalation settings: `escalate_after_failures` and `escalation_model` / `escalation_agent`.
  - When a worker hits the failure threshold or reports `TASK_BLOCKED` on a mechanical/implementation task, optionally prompt or automatically trigger a checkpoint handoff to the configured higher-tier model (subject to `[limits]` and confirmation policies).
- **Dependencies**: T24, T50, structured checkpoint handoff.

## 6. Project Profiles & Startup Automation

- **Problem**: Switching to or opening a project often requires repeating the same setup steps (spawning a `coord + reviewer` playbook, starting `ertangle dev`, etc.).
- **Proposed behavior**:
  - Allow per-project startup profiles in `.ertangle/config.toml` (e.g. `default_playbook = "coord-review"`, `auto_start_dev = false`) with an explicit user confirmation or one-key trigger in the TUI project switcher.
- **Dependencies**: T36, T102, T112.
