# T240: Commands run by the daemon escape the outer sandbox

Status: done

Priority: P1 / Scope: daemon, docs / Depends on: -

## Problem

With `[sandbox]` on, an agent can only write to its worktree and its own state directories. The daemon socket stays reachable so that agents can collaborate, and the daemon itself is not sandboxed. `ertangle exec` asks the daemon to run a shell command, so an agent can use it to write anywhere the user can, read the masked `~/.ssh`, and use the network with `allow_network = false`.

Auto-spawned reviewers are affected with the default settings: `[review] read_only_sandbox` is `true` unless the user turns it off, even when `[sandbox] mode` is `off`.

## Evidence

- Reproduced on Linux with 1.18.0 in a separate daemon with `mode = "workspace_write"`. From a hand-built `bwrap` with the same kind of mounts, `touch <file outside the worktree>` failed with "Read-only file system", and `ertangle exec <session> 'touch <file outside the worktree>'` created the file. Not reproduced with a real reviewer session.
- `crates/ertangle-daemon/src/handlers/session.rs`: `handle_exec` calls `run_shell_in_timeout_with_live`, which starts `sh -c` without `wrap_command`. The sandbox of the session is built separately, when the agent starts (`outer_sandbox`, same file).
- `docs/CONFIG.md` recommends the sandbox for real isolation.

## Proposal

1. Build the `OuterSandboxSpec` of a session in one function, and use it both to start the agent and in `handle_exec`. The daemon cannot tell a `!` typed by the user from a request by the agent, since both arrive on the same socket, so both run in the sandbox of that session.
2. If the sandbox is wanted but unavailable, fail with the reason, as starting an agent does.
3. `Request::Exec` gets an optional `caller`, which the CLI fills from `ERTANGLE_SESSION`. Only what both sandboxes may write stays writable, so a coordinator in the main repo can still run commands that write in its workers' worktrees, and a sibling worker cannot. This covers ordinary use, not a forged request.
4. Run a task's `verify_cmd` in the sandbox of the session as well: agents may only choose the built-in `check`, but that runs build scripts and tests the agent wrote, and `run_verify_cmd` in `crates/ertangle-daemon/src/contract.rs` starts it unsandboxed (callers: `handlers/task.rs`, `handlers/worktree.rs`).
   Not solved here, because the daemon cannot tell a sandboxed client apart: a raw request on the socket, `Spawn` from a read-only reviewer when `[sandbox] mode` is `off`, `Permission` answers, `ProxyHost`, reading `remote.token` in the state directory to use the TCP listener, and `[git] pre_merge_command`. The set of read-only reviewers is also only kept in memory, so after a daemon restart a resumed reviewer is no longer read-only when `mode` is `off`. A separate restricted socket for sandboxed sessions, with an allow list, would close these and needs a ticket of its own. Read in the code, not reproduced.
5. Document in `docs/CONFIG*` that `!` commands run inside the sandbox of the session.

## Acceptance criteria

- With `workspace_write`, `ertangle exec` cannot write outside the worktree, and with `allow_network = false` it has no network.
- `ertangle exec` on a read-only reviewer session cannot write to the worktree.
- `ertangle exec` run by a sandboxed session on another session keeps the stricter sandbox.
- `verify_cmd` runs in the sandbox of the session.
- With the sandbox off, `!` and `ertangle exec` behave as before.
- `docs/CONFIG*` no longer promises more isolation than this gives.
