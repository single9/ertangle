# T233: Resume a session by itself when its agent quota resets

Status: ready-for-agent

Priority: P2 / Scope: core, daemon, TUI, docs / Depends on: -

## Problem

When an agent runs out of quota (for example the Claude 5-hour window), its session stops as `failed` and stays there. Nothing wakes it when the quota resets, so an unattended coordinator and its workers stand still until the user resumes each one by hand.

## Evidence

- `Event::SessionLimited` (`crates/ertangle-core/src/lib.rs`, `apply`): sets `Failed`, writes the note, and moves every pending prompt to the transcript, so those prompts are never delivered.
- `react_to_quota` (`crates/ertangle-daemon/src/quota_watch.rs`): the only reaction is `maybe_auto_handoff`, which returns unless `[handoff] auto = true`.
- `auto_resume_eligible` (`crates/ertangle-daemon/src/lib.rs`): after a daemon restart a session whose agent quota is full is skipped and never retried.
- What already exists and is reused:
  - Reset times: `QuotaWindow::resets_at_ms`, filled by all four quota sources (`claude.rs` `resetsAt`, `codex.rs` `resetsAt`, `acp.rs` `resetDate` and `reset_time`). `Quota::is_reached_for` already treats a window whose reset time has passed as free, so stale quota data does not block.
  - A periodic pass every 30 seconds: `spawn_deferred_runner` (`handlers/deferred.rs`), with `PendingSpawn::resets_at_ms` as the model for "latest reset among the windows that hold it back".
  - Resuming with a prompt: `resume_session(shared, sid, prompt, from)` and `auto_resume_orphan` with its loop guard (`auto_resumed_note`).

## Analysis / decisions

Decided after going through the open questions:

- The daemon keeps the time and wakes the session. No TUI or agent has to be running.
- A waiting session is marked in state, not by its note text: `Session.quota_wait: Option<QuotaWait { since_ms, attempts }>`, set by `SessionLimited`, kept in the event log so a restart does not forget it.
- The reset time is not stored. Each pass reads it from the current quota data, because the quota update can arrive after the limit event and the window that is full can change (5-hour, then 7-day).
- A session is due when all hold: the setting is on, its agent's quota is not reached for its model, at least 60 seconds have passed since the limit, and it has a native conversation id.
- Give-up rule (replaces the earlier 30-minute / 3-attempt rule):
  - A reset time was seen while the quota was used up, it has passed and the quota does not read as reached: resume. A limit hit again before a turn finishes is a failed attempt. 3 in a row drop the wait.
  - Otherwise: resume with backoff, first after 5 minutes when quota data exists but does not read as reached, 30 minutes without data, doubling up to 4 hours. These retries do not count toward the 3. The wait is dropped 24 hours after the first limit of the streak (kept across resumes until a turn finishes).
- Order: at most one session per agent per pass, parents before children, so a coordinator is live before its workers report and the sessions do not use up the new window together.
- Pending prompts stay queued while a session waits and are delivered after the resume. They go to the transcript only when the wait ends without a resume.
- The resume sends a fixed English prompt (agent-facing, not `tr!()`), in the style of `AUTO_RESUME_PROMPT`: the quota ran out and has reset, recover with `git status` / `git diff`, continue, report as instructed.
- With `[handoff] auto = true` and a usable fallback the handoff happens as today and the source does not wait. Without a usable fallback the session waits.
- The wait ends without a resume when the user kills, removes, resumes or hands off the session, or when the session is over an ertangle budget or token limit. There is no separate cancel command: `kill` on a waiting session cancels the wait and keeps the session.
- A waiting session is not archived or swept, and its `doing` tasks are not blocked. When the wait is dropped they are blocked as for any ended session.
- After a daemon restart, a session that was running and is skipped only because its quota is full gets a wait instead of the "resume by hand" note.
- Setting: `[agent_spawn] resume_after_quota`, default on, next to `auto_resume` and with the same project override rule. It needs a Settings item (AGENTS.md, "Settings Must Appear in the TUI").
- Long waits (amendment A1): the session still waits and resumes at the reset of whichever window is full. When the expected resume is more than 6 hours away (a constant, not a setting), the TUI note shows date and time, the TUI raises the quota notice once per wait, the `doing` tasks are set to blocked and the parent gets one `TASK_BLOCKED <task_id> quota until <time>`. The tasks return to doing when the session resumes (or the wait ends otherwise). Re-evaluated on every pass, so a wait that turns long later is reported then. Shorter waits send nothing.
- The TUI shows the expected time in place of the session note ("quota used up, resumes at 05:00"), computed from session and quota data, or "retrying at ..." when no reset time is known.

Found by reading the code during implementation:

- Pending prompts are not delivered by any existing queue after `resume_session`: `pending_prompts` only mirrors what was written to the old agent process (and ACP drops its own queue on a limit). The daemon takes them at resume time and puts them at the front of its prompt queue. Attachment contents are not kept, only the summary in the text.
- `block_tasks_for_ended_session` did run on a limit (`ingest` → `block_tasks_for_limited_session`, and again on the trailing `Failed` status). It now skips waiting sessions.
- `SessionLimited` carries `wait: bool` (false in older logs), so upgrading does not wake sessions limited long ago.
- The loop guard outlives the wait, so it is `Session.quota_streak` (first limit, failed resumes, retries), cleared by a finished turn or a resume by hand. The last seen reset time is `QuotaWait.reset_ms`.
- ACP sent `Idle` before `Limited`, and Codex sent `Idle` before its initial prompt. Both read as a finished turn and were removed.
- The agent process is stopped when the wait begins.
- The setting is global only, as `auto_resume` is (the project config does not override either).
- Prompts queued or sent while a session waits are kept in the logged `pending_prompts`, so they survive a daemon restart. A prompt with attachments, and whatever is queued behind it, stays in the in-memory queue: attachment contents (up to 5 MB each) are too large for the event log.
- Every path that launches a resumed agent or ends a wait takes `resume_lock` (inside `resume_session`), so the daemon's pass cannot race kill, rm, handoff or another caller.
- The daemon sends only epoch milliseconds. The TUI and Web format local time. The agent message is `TASK_BLOCKED <task_id> quota until <RFC 3339 UTC> (in <duration>)`, and the session note does not carry a time.

Not confirmed:

- How long after the reset time each agent really accepts requests. The 60-second floor and the loop guard cover an early wake. Adjust after a real test.
- Cross-host sessions spawned from another host: by the code the wait runs on the host that owns the session. Not tested with two machines.

## Implementation

- `crates/ertangle-core/src/lib.rs`: `QuotaWait`, `Session.quota_wait`, its handling in `apply` (`SessionLimited`, start, turn end, removal), a helper that returns when a session is expected to resume.
- `crates/ertangle-daemon/src/quota_watch.rs` (or a new `quota_resume.rs`): the due check, ordering, the resume call and the loop guard. Called from the 30-second pass in `handlers/deferred.rs`.
- `crates/ertangle-daemon/src/lib.rs`: restart path gives a wait to sessions skipped for quota.
- `crates/ertangle-daemon/src/config.rs`: `resume_after_quota`.
- `crates/ertangle-tui/src/settings.rs`, session note rendering, i18n.
- `docs/CONFIG*`, `docs/TUI-GUIDE*`, `docs/DESIGN.md`, `CHANGELOG.md` as the release flow requires.

## Acceptance criteria

- A session that hit its quota is resumed by the daemon after the window's reset time, with its conversation, and its queued prompts are delivered. Covered by tests with injected quota data and time.
- Tests cover: setting off, quota still full at the reset time (other window), no reset time known (backoff), three failed attempts, parents before children with one per agent per pass, kill / rm / manual resume / handoff ending the wait, over-budget sessions, daemon restart keeping the wait.
- The session note shows when it will resume.
- `make pre-commit` and `ertangle check` pass.
- Real-machine result (one real quota reset) is recorded in `docs/VERIFICATION.md`, or listed there as not yet verified.
