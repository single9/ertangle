# T166: Antigravity quota checks should use the 3p windows for third-party models

Status: ready-for-agent

Priority: P2 / Scope: ertangle-core (`Quota` window selection), ertangle-daemon (`quota_watch.rs` spawn gate, fallback selection, QUOTA_WARN), ertangle-tui (quota display only if needed) / Depends on: none

## Problem

Antigravity (`agy`) reports two sets of quota windows: its own Gemini windows (`5h`, `7d`) and third-party windows (`3p-5h`, `3p-7d`) that cover Claude / GPT models (e.g. `claude-sonnet-5-5-high`, `claude-opus-5-5-medium`). ertangle always ignores the `3p-*` windows and gates spawns on the Gemini windows. So a spawn of `kind=antigravity, model=claude-sonnet-5-5-high` was rejected with "quota antigravity 99% (7d window) is at/over the warn threshold" while `3p-5h` was 0% and `3p-7d` had just reset (observed 2026-12-11). The reverse also happens: a Gemini spawn would ignore an exhausted 3p window correctly, but a Claude-model spawn would ignore an exhausted 3p window wrongly.

## Evidence

- `crates/ertangle-core/src/lib.rs` ~L2740 `Quota::is_inactive_window`: `agent == "antigravity" && window.name.starts_with("3p-")` is always treated as inactive; `max_used` / `max_used_live` build on it.
- `crates/ertangle-daemon/src/quota_watch.rs` ~L130-160: the spawn gate computes `used` / `window` / `reset` with `is_inactive_window`, then rejects or falls back without considering the requested model.
- `crates/ertangle-adapter/src/acp.rs` ~L2580: window ordering for `3p-5h` / `3p-7d`.
- `crates/ertangle-tui/src/quota.rs` ~L78: 3p windows are labelled "Claude / GPT".

## Analysis / decisions

- **Model-aware window set.** Add a helper (e.g. `Quota::windows_for_model(model: Option<&str>)` or a `ModelFamily` classifier) so that for `agent == "antigravity"`: a model id starting with `claude-` or `gpt-` (third-party) uses only the `3p-*` windows; any other model, or no model, uses only the non-3p windows (current behavior). Other agents are unchanged.
- **Spawn gate.** `quota_watch.rs` passes the requested model (from the spawn request, or the configured `[roles.<role>]` / default model when omitted) into the window selection for `used`, the reported window name, `reset`, and `is_reached`. The rejection message names the window actually used (e.g. `3p-7d`).
- **Fallback.** `pick_fallback` evaluates each candidate `kind:model` the same way, so `antigravity:claude-*` can be a fallback when the 3p windows are free.
- **QUOTA_WARN.** Warnings for running antigravity workers use the window set of that worker's model, so a Claude-model worker is not told to stop because Gemini is exhausted (and vice versa).
- **Unknown model families** fall back to the non-3p windows (current behavior), logged at debug level.

## Acceptance criteria

- `kind=antigravity` with a `claude-*` model is allowed when `3p-*` are below the threshold even if Gemini `7d` is at 99%, and rejected (naming the 3p window and its reset) when `3p-*` are over it (unit tests in quota_watch).
- A Gemini model or no model keeps the current behavior (tests).
- Fallback selection and QUOTA_WARN respect the model's window set (tests).
- `make pre-commit` and `cargo test -p ertangle-core -p ertangle-daemon` pass.
