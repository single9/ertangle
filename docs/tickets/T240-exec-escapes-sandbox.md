# T240: Commands run by the daemon escape the outer sandbox

Status: ready-for-agent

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
3. An agent can name another session, including an ended one, so the sandbox of the target is not enough when the caller's is stricter. Decide how to handle it, for example by refusing `exec` on other sessions for callers inside a sandbox, and how the daemon recognises such a caller.
4. Go through the other requests a sandboxed agent can send and list those that run a command or relax the sandbox: spawning a session with another directory, agent arguments or permission, changing settings, `pre_merge_command`. Fix or document each.
5. Document in `docs/CONFIG*` that `!` commands run inside the sandbox of the session.

## Acceptance criteria

- With `workspace_write`, `ertangle exec` cannot write outside the worktree, and with `allow_network = false` it has no network.
- `ertangle exec` on a read-only reviewer session cannot write to the worktree.
- A sandboxed session cannot get around this by naming another session.
- With the sandbox off, `!` and `ertangle exec` behave as before.
- Each request from step 4 is listed here with its outcome.
