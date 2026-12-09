# T137 — Coalesce idle wakeups and avoid prompt-cache expiry rewrites on large-context sessions

Priority: P2 / Scope: `ertangle-adapter` (`claude.rs`), `ertangle-core` (`Cost`), `ertangle-daemon` (`bus.rs`, `compact.rs`, `config.rs`), `ertangle` CLI (`cost`) / Depends on: T135

Status: needs-triage (step 1 implemented; pending measurement data before steps 2–3 are built)

## Problem

`ertangle cost --json` (2026-12-08) shows the USD cost per 1M input tokens varies roughly 4× between Claude sessions on the same model:

| session | input | output | ctx | USD | USD / 1M in |
| --- | --- | --- | --- | --- | --- |
| `社群自動發文` `coordinator/7204` | 15.4M | 57k | 275k | 17.73 | ~1.15 |
| `tiya-and-eagle-assets` `coordinator/6690` | 2.5M | 3k | 269k | 8.14 | ~3.2 |
| `2d-pixel-art-anitmation` `coordinator/eb13→antigravity→claude` | 2.4M | 10k | 220k | 6.63 | ~2.8 |
| `tiya-and-eagle-assets` `worker/map101` | 1.07M | 3k | 271k | 4.75 | ~4.4 |

Hypothesis: the expensive sessions are large-context coordinators that sit idle past the prompt-cache TTL and are then woken (by `TASK_DONE`, unread nudges, or handoff Turn 1). Each wake re-writes the whole 200k–270k prefix to the cache at cache-write price instead of cache-read price. Several worker reports arriving minutes apart each trigger a separate wake, so the rewrite repeats.

## Evidence

- `crates/ertangle-adapter/src/claude.rs:208-213` reads `cache_creation_input_tokens` / `cache_read_input_tokens`, but `ertangle_core::Cost` only keeps aggregated `input_tokens`, so the hypothesis cannot be confirmed from stored data.
- `crates/ertangle-daemon/src/bus.rs` `deliver_message_noted` → `send_idle_nudges`: an Idle recipient is woken immediately for every message; coalescing only happens for Busy recipients (`pending_nudge`, flushed by `nudge_unread_if_idle` on the next idle).
- `crates/ertangle-daemon/src/compact.rs`: compaction only considers context size, not how long the session has been idle.

## Plan

1. **Measure first** *(done)*: add `cache_write_tokens` / `cache_read_tokens` to `Cost` (serde default 0 for old state), fill them in the Claude adapter, and show a cache-write share column in `ertangle cost` / `--by-project`. Re-run the table above; continue only if cache writes dominate the expensive sessions.
2. **Coalesce wakeups for Idle recipients**: when a wake-worthy message (`TASK_DONE`, `TASK_BLOCKED`, chat) targets an Idle session whose context is over a size threshold (e.g. 100k), delay the nudge by a short window (config `[collab] wake_coalesce_ms`, default ~20 s, `0` = off) and deliver all messages that arrived during the window in one nudge. Questions and permission requests and messages from the user are never delayed.
3. **Compact before an expensive cold wake**: if the session has been Idle longer than the cache TTL and its context exceeds `[auto_compact]` thresholds, run `/compact` first and deliver the nudge after it (reuse the T135 `resume_after_compact` path). Skip agents without the `compact` slash command.

## Acceptance

- Step 1: `ertangle cost` shows the split; unit tests cover adapter parsing and old-state deserialization.
- Step 2: tests that two `TASK_DONE` within the window produce exactly one prompt to the coordinator, and that questions bypass the delay.
- Step 3: tests that a cold, large session gets `/compact` then the nudge, and that a warm session is woken directly.
