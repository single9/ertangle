# T177: Clean up code review findings in pairing, web and automerge code

Status: done

Priority: P3 / Scope: `crates/ertangle-daemon/src/{web.rs, web_devices.rs, xhost_pake.rs, xhost_spawn.rs, server.rs, automerge.rs, handlers/worktree.rs}` / Depends on: T175, T176

## Problem

The 2026-12-11 code review of T161–T176 left judgement-call findings that are not bugs today but make the code harder to maintain or leave error paths untested.

## Decisions

1. **One hex helper.** Replace the ad-hoc `.map(|b| format!("{b:02x}")).collect()` in `web_devices.rs` and `xhost_pake.rs` (`derive_keys`) with the existing helper in `xfer_codec.rs` (`hex` / `sha256_hex`), moved to a shared crate-level module if needed.
2. **One random-bytes helper.** `/dev/urandom` is read in `web_devices.rs`, `xhost_spawn.rs` and `server.rs`; make one `pub(crate) fn random_bytes<const N: usize>() -> Result<[u8; N]>` (or reuse an existing crate such as `getrandom` if it is already a dependency) and use it everywhere.
3. **Reject malformed `Content-Length`.** In `web.rs`, `val.trim().parse().unwrap_or(0)` treats garbage as an empty body; answer `400 Bad Request` instead.
4. **`web.rs` duplication.** Compute `require_auth` once; send the 401 through `write_response` instead of a hand-written response.
5. **Typed errors.** `derive_keys`, `finish_with_code` (xhost_pake.rs) and `run_auto_merge` (handlers/worktree.rs) return `Result<_, String>`; switch to `anyhow::Result` (or a small enum where callers match on the error) without changing user-facing messages.
6. **Named fields over tuples.** `WebDevices.pending: Vec<(String, u64)>` and `conns: HashMap<u64, (String, ClientTx)>` become small named structs.
7. **Names.** In `automerge.rs` rename the single-letter `a, b, c` (merge-file paths) and `o, b, t` (row loop) to `ours/base/theirs`.
8. **Message language.** `src/cmd/check_lock.rs` mixes English `format!` contexts with `tr!` zh-TW messages; make the user-visible ones `tr!`.
9. **Rustdoc** on `pub(crate)` items in `xhost_pake.rs` (`derive_keys`, `confirm_tag`, `PendingPake`, `handle_pair_init`, `handle_pair_confirm`) and `web.rs::write_response`.
10. **Missing error-path tests.**
    - `automerge::try_auto_resolve` refuses: dirty worktree, existing `MERGE_HEAD`, file mode mismatch, non-UTF-8 or no trailing newline; `resolve_markers` returns `None` on an unterminated hunk.
    - `/api/pair`: 413 for an oversized body, 400 for malformed JSON and for malformed `Content-Length`.
    - `web_devices` pairing rolls back when saving to disk fails.
11. Brittle `web.rs` tests that assert literal CSS (e.g. `"font-size: 44px;"`) should assert behaviour or structure instead, where practical.

No behaviour change except item 3. Do not print or log tokens or pairing secrets.

## Acceptance criteria

- All items done or explicitly noted as skipped with a reason in this ticket.
- New tests for item 10; `make pre-commit` and `ertangle check` pass; CHANGELOG entry for item 3.

## Resolution

All items done.

- Item 3 / 10: `/api/pair` used to answer `401` to malformed JSON; item 10 requires `400`, so that response changed too (the Web UI treats every non-2xx alike).
- Item 9: `PendingPake`, `handle_pair_init`, `handle_pair_confirm` and `write_response` are covered by Rustdoc (the handlers already had it).
