# T122: T118 review fixes (shell history attachments, eviction, redaction)

Priority: P1 / Scope: `ertangle-daemon`, `ertangle-protocol` / Depends on: T118
Status: ready-for-agent

## Problem

A code review of T118 (`git diff 08b3b0e...2df7a26`) found behaviour that breaks the `!!` attachment contract and the redaction requirement.

## Evidence

1. `crates/ertangle-daemon/src/handlers/session.rs:1096-1100` drains `take_pending_prompt_prefix` before the queue-full check (`Err("排隊已滿")`, ~1119) and before `send_prompt` (~1151). If either fails, the `!!` output is lost.
2. `crates/ertangle-daemon/src/shell_history.rs:123` evicts with `pop_front()` even when every entry is `Running`; the later `finish()` (155-164) then cannot find the record, so its attachment is silently dropped.
3. `shell_history.rs:47-61` truncates the live tail on a byte boundary before redaction (73), and final output is truncated by `truncate_shell_output` before `finish` redacts it. A secret split by the cut is not matched.
4. `crates/ertangle-daemon/src/mcp.rs` `ertangle_shell_history`: `as_u64().map(|n| n as usize)` for `limit` / `tail_lines` is a lossy cast (rust-conventions §1).
5. `handle_shell_history` uses `let _ = reply.send(...)` without a comment (rust-conventions §1).
6. Data clump: `(session, id, limit, tail_lines)` travels through `Request::ShellHistory`, `handlers/mod.rs`, `handle_shell_history`, `ShellHistory::query`, and `mcp.rs`.
7. Untested error paths (rust-conventions §4): `handle_exec` spawn failure, `drain_pipe` read error, MCP argument parsing (`session: "*"`, empty, default self).

## Acceptance criteria

- Pending attachments are only consumed once the prompt is accepted; on queue-full or `send_prompt` failure they remain for the next prompt. Test both paths.
- Eviction never drops a `Running` record while a finished one exists; if all are running, a `!!` attachment is still delivered when it finishes (or an explicit warning is queued). Test.
- Redaction runs before truncation for both live tail and final output. Test with a secret straddling the limit.
- `usize::try_from` for MCP numeric args; the `let _` has a why-comment.
- A `ShellHistoryQuery` struct replaces the four loose params (protocol wire format stays backward compatible via serde).
- New tests for the listed error paths.
