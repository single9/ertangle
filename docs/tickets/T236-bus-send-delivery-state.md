# T236: Tell the sender of a bus message what happened to it

Status: ready-for-agent

Priority: P2 / Scope: daemon, docs / Depends on: -

## Problem

`ertangle_send` answers only "Message msg_x sent". The sender cannot tell whether the recipient was woken, is busy, or only has the message in its inbox, so it either polls `ertangle_peers` or reports less than it could.

## Evidence

- `crates/ertangle-daemon/src/bus.rs` `collect_delivery_targets` knows the outcome per recipient and drops it.
- `crates/ertangle-daemon/src/mcp.rs` `"ertangle_send"`: `id` looks for a `task_` token, so it falls back to the whole note. Observed: `"id": "Message msg_bc158ff8fd3b sent"`. It should be `msg_bc158ff8fd3b`, which `reply_to` needs.
- `collect_delivery_targets` skips a recipient that is neither Busy, Idle nor Sleeping, or that is Idle with queued prompts, without adding it to `pending_nudge`. `nudge_unread_if_idle` only looks at `pending_nudge`, so from reading the code a message sent to a session that is `WaitingApproval` or `Starting` is never announced. To be reproduced with a test first.

## Analysis / decisions

1. Add one short note for direct messages only: taken by a waiter, woken, being resumed, busy (reads it after this turn), or inbox only. Broadcasts would need a list and cost tokens.
2. No "read" or "started" receipts: they would wake the sender for a full turn.
3. Record `pending_nudge` for live recipients that cannot be nudged now, if the test confirms the gap.
4. Parse the `msg_` id even when a note follows without a space (`msg_1(…)`).

## Implementation

`bus.rs` (`DeliveryTargets`, `deliver_message_inner`), `mcp.rs`, i18n, `CHANGELOG.md`. Notes stay `tr!()`, as they are replies to requests.

## Acceptance criteria

- Tests cover each note, the message id, and a message sent to a `WaitingApproval` session being announced once it is idle.
- `make pre-commit` and `ertangle check` pass.
