# T180: Scratch projects for cross-host spawn

Status: done

Priority: P2 / Scope: `scratch.rs`, `xhost_spawn.rs`, `handlers/session.rs`, sweep, protocol, config, MCP, CLI, TUI / Depends on: T154, T179

## Problem

Running an agent on another host (for example opencode with ollama) requires a project checkout there, and leaves a worktree and a session behind.

## Decisions

1. `scratch: true` on spawn (`ertangle spawn --scratch`, `ertangle_spawn`, `scratch@host`), local or cross-host. It travels inside `XHostSpawnRelay.spawn`.
2. The session runs in `<state dir>/scratch/<session id>/` without a worktree; attachments are copied there. Same permission ceiling as other remote spawns.
3. `[cross_host].allow_scratch` (default off) skips the consent question; full-control peers are never asked. Limits: `scratch_max_sessions` (4), `scratch_max_mb` (2048), `scratch_ttl_hours` (24).
4. `rm`, `kill`, the TTL sweep and the startup orphan purge delete the directory and transcript. Only real directories directly under the scratch root are ever deleted.
5. `diff` / `merge` report that a scratch session has no branch. The TUI tags these sessions `scratch`.
6. Scratch conversation content is never written to `events.jsonl`; bus messages, tasks, audit records and the agent CLI's own history are kept. A scratch directory is not a sandbox.
7. Attachments go to `attachments/`; peers without full control cannot pass agent CLI args; limits cover resume; `rm` on the sender erases a remote scratch session.
