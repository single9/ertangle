# T114 — GitHub Copilot CLI quota integration via headless JSON-RPC (`account.getQuota`)

Status: done

Priority: P2　Scope: `ertangle-adapter`, `ertangle-tui`　Depends on: T113

## Problem

`ertangle` supports GitHub Copilot CLI via `copilot --acp` (T113), but `ertangle_whoami` and the TUI `:quota` / header quota bar do not report Copilot quota data. Unlike `codex` and `claude` (which emit rate-limit events) or `antigravity` (which supports `agy --output-format json -p /quota`), `copilot --acp` neither supports `account.getQuota` (returns `-32601 Method not found`) nor returns account quota from `/usage` in ACP `session/prompt` (only session-level `AI Credits` usage).

## Evidence

- `crates/ertangle-adapter/src/acp.rs:1135-1139` — `quota_prog` is only enabled for `AgentKind::Antigravity`, leaving `AgentKind::Copilot` without active quota polling.
- `crates/ertangle-adapter/src/acp.rs:739-741` — `copilot` only emits `AgentEvent::Quota` with `reached = true` when a rate-limit error occurs.
- `copilot --headless --no-auto-update --stdio` (Copilot CLI 1.0.118) — supports LSP-style `Content-Length` JSON-RPC `account.getQuota` using Copilot's own credentials (no `gh api` required, no LLM tokens consumed), returning `result.quotaSnapshots` (`chat`, `completions`, `premium_interactions`, etc.).

## Analysis / decisions

- Decided: do **not** use `gh api`. Query `copilot --headless --no-auto-update --stdio` directly via `account.getQuota` with `QUOTA_QUERY_TIMEOUT`, reading one `Content-Length`-framed JSON-RPC response and terminating the child process cleanly.
- Decided: filter out inactive quota buckets (`hasQuota == false` or `!isUnlimitedEntitlement && entitlementRequests <= 0`), such as `premium_interactions` when `hasQuota: false` and `remainingPercentage: 0`, to avoid false-positive `100%` usage.
- Decided: only keep `resets_at_ms` when `resetDate` parses to a timestamp strictly greater than `now_ms` (`account.getQuota` currently sets `resetDate` to the snapshot timestamp).
- Decided: map `copilot` window names (`premium_interactions`, `chat`, `completions`) to readable labels in `ertangle-tui/src/quota.rs`.
