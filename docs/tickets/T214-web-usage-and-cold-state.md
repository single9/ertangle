# T214: Web UI shows raw tokens against the limit and a stale `cold` badge

Status: ready-for-agent

Priority: P2 / Scope: web / Depends on: T209, T211

## Problem

1. The daemon enforces `session_tokens` with cache-weighted tokens, but the web UI compares `input + output` with the limit, so a session with a high cache hit rate looks far over its limit while it is not.
2. `last_turn_ms` is only set by the first snapshot. The `cold` badge and hint stay wrong until the page is reloaded.

## Evidence

- `crates/ertangle-daemon/src/web/index.html`: the helper returning `input_tokens + output_tokens`, its callers for the usage text, and `isSessionCacheCold`.
- `crates/ertangle-core/src/lib.rs`: `Cost::effective_tokens` (including `pending_tokens`) is the value the daemon uses.

## Implementation

- Add the same calculation as `Cost::effective_tokens` to the page and use it wherever a limit is shown.
- Update `last_turn_ms` when a turn ends, as `State::apply` does.

## Acceptance criteria

- The usage shown in the web UI equals the TUI's for a session with cached and pending tokens.
- The badge disappears after a new turn and appears after the TTL without a reload.
