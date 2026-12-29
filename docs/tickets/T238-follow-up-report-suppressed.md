# T238: A report answering a follow-up request is suppressed as a duplicate

Status: done

Priority: P1 / Scope: daemon (bus, report dedupe), MCP tool hints / Depends on: T191

## Problem

After a worker reports `TASK_DONE task_x`, the coordinator reviews the branch and asks the same worker for a small follow-up with a plain `ertangle_send`. The worker does the work and sends `TASK_DONE task_x <new commit>` again, with `reply_to` set to the coordinator's request. The T191 dedupe treats it as a copy of the first report and does not wake the coordinator. The coordinator keeps waiting, and the user has to ask whether the report arrived.

Observed in budget-planner on 2026-12-29 (coordinator `ses_201f08c3d0c1`, worker `ses_80fac43f70c2`, task `task_7daef204acea`):

1. `msg_559872bdf1c9` `TASK_DONE task_7daef204acea 231bb1f`: woke the coordinator.
2. Coordinator sent `msg_dde259cba0c7` (follow-up request, plain chat, no `amend`).
3. `msg_4c8f702f9b53` `TASK_DONE task_7daef204acea 4313494`, `reply_to: msg_dde259cba0c7`: no wake. It also carried a disk-full warning (ENOSPC on the shared volume) that the coordinator did not see.
4. `msg_7eb7c2c7b1b5` `TASK_DONE task_7daef204acea 4313494 ...`: no wake.

Both messages were only found when the coordinator read `ertangle_inbox`, about 30 minutes after the first one.

## Evidence

- `crates/ertangle-daemon/src/report_dedupe.rs:45`: `is_duplicate` keys on `(sender, done, task)` only, ignoring the commit, the body and `reply_to`. It stays a duplicate while the task remains `done`.
- `crates/ertangle-daemon/src/report_dedupe.rs:70`: the key is forgotten only when the task is reopened or amended.
- `crates/ertangle-daemon/src/bus.rs:388`: a duplicate report is delivered quietly (`quiet = true`), with no wake.
- `crates/ertangle-daemon/src/handlers/worktree.rs:462`: the merge-conflict hand-off already calls `forget` because it "asks for a second `TASK_DONE`". A follow-up request by chat is the same situation, but nothing calls `forget` for it.

## Analysis / decisions

- The documented path is `ertangle_task_update(id, amend=...)`, which forgets the key. The coordinator used `ertangle_send` instead. Nothing warned it that this would turn the worker's next report quiet, and an agent will often choose chat for a short follow-up.
- T191's goal (repeated copies of one report should not wake the recipient repeatedly) still holds. A report that answers a new request from the recipient is not a copy.
- Not confirmed: whether the worker had set the task to `done` itself or ertangle did so on the first `TASK_DONE`. The result is the same either way.

## Implementation

Options, not mutually exclusive:

1. In `bus.rs`, when the recipient sends a direct message to a session, `forget` the report keys that session reported to it, the same as the merge-conflict hand-off. This is the smallest change.
2. Do not treat a report as a duplicate when its `reply_to` is a message the recipient sent after the first report.
3. Include the second word after the task id (the commit or summary) in the key, so a report with a different commit wakes again.
4. Make the `ertangle_send` reply `note` say so when the target has a `done` task reported to the sender, e.g. "its next TASK_DONE for task_x will not wake you; use ertangle_task_update amend".

## Acceptance criteria

- Reproduce the scenario above in a daemon test: report, then a follow-up by chat, then a second report. The second report wakes the coordinator.
- A plain resend of the same report without any request in between still does not wake (T191 behaviour unchanged).
- The amend path and the merge-conflict path keep their current behaviour.

## Triage

A bug, not intended behaviour. T191 targeted copies of one report (a `report=` on `ertangle_task_update` plus a manual `TASK_DONE`). It never considered the recipient asking for more work by chat in between.

Fixed with option 1: any waking direct message from the recipient to a reporter (not itself a report) forgets that reporter's report keys to it (`report_dedupe::on_message_to_reporter`, called from `bus.rs`). The next report answers that message and wakes. Options 2 and 3 were not taken. `reply_to` is optional, and workers often omit it. A commit in the key would let the `report=` copy and a manual `TASK_DONE` with different summaries both wake, which T191 exists to prevent. Option 4 is unnecessary once the report wakes.

Any message counts, `ANSWER` and `ACK` included. A courtesy reply could therefore let a later copy wake once. The protocol already forbids courtesy replies, so this is accepted.

