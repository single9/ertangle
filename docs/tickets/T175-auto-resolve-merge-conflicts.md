# T175: Resolve worker merge conflicts automatically

Status: ready-for-agent

Priority: P2 / Scope: `crates/ertangle-daemon/src/handlers/worktree.rs` (WorktreeMerge), `crates/ertangle-daemon/src/mcp.rs` (`ertangle_merge`), `src/` CLI merge, `.gitattributes`, docs / Depends on: none

## Problem

Parallel workers keep conflicting on `CHANGELOG.md` and `docs/tickets/README.md`. `Request::WorktreeMerge { resolve: true }` already hands a conflict to the worker (it prepares the conflict markers in the worktree and sends a resolution prompt), but only the TUI `:merge --resolve` can set it: the MCP `ertangle_merge` tool has no `resolve` parameter, and its conflict error tells an agent to type the TUI command. In practice the coordinator resolves conflicts by hand in the worker worktree every time.

## Decisions

1. **Union merge for append-only files.** Add `.gitattributes` with `CHANGELOG.md merge=union`, so concurrent CHANGELOG additions never conflict. Do not union `docs/tickets/README.md` (rows get edited in place; union would duplicate them).
2. **Trivial auto-resolution in the daemon, no agent needed.** Before handing a conflict to a worker, try to resolve it mechanically in the worktree: for every conflicted file, if each conflict hunk is either (a) one side unchanged from the merge base, or (b) both sides only add lines (keep ours then theirs), resolve it; for Markdown table hunks where both sides changed the same row only by appending the same `(已完成)`-style suffix, keep the longer row. If all files resolve this way, commit the merge in the worktree and retry the original merge automatically. Anything else falls through to step 3. Keep this conservative: when unsure, do not auto-resolve.
3. **`resolve` on by default for agents.** Add `resolve: boolean` to the MCP `ertangle_merge` schema and the CLI (`ertangle merge --resolve`). New config `[git].auto_resolve_conflicts` (default `true`): when true, an MCP/CLI merge that conflicts behaves as `resolve: true`. TUI keeps its explicit flag.
4. **Waking the right agent.** When handing off:
   - Worker alive (idle or busy): send the existing resolution prompt.
   - Worker exited but resumable: resume it with the prompt.
   - Otherwise: return a conflict error listing files and the worktree path, worded for agents (no TUI-only command).
   The prompt must tell the worker to commit and then send `TASK_DONE <task_id> conflicts resolved` to the session that requested the merge (include that session id in the prompt), so the coordinator is woken to re-run the merge. The MCP reply says the conflict was handed to `<worker>` and to wait for that message.
5. Docs: ertangle-ade SKILL.md coordinator workflow, docs/CLI{,.zh-TW}.md, docs/CONFIG{,.zh-TW}.md, CHANGELOG.

## Acceptance criteria

- Tests (temp git repos): CHANGELOG concurrent appends merge cleanly; trivial both-add / one-side hunks auto-resolve and the merge completes; a real conflicting edit is handed off (prompt includes requester id) and is not auto-resolved; exited non-resumable worker yields the agent-worded error; MCP schema exposes `resolve`; config default true.
- `make pre-commit` passes (i18n for any new user-facing strings).
