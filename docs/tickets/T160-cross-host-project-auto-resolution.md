# T160: Resolve cross-host project paths on the receiver when no mapping exists

Status: ready-for-agent

Priority: P2 / Scope: ertangle-daemon (xhost, xhost_spawn), ertangle-protocol, ertangle-tui (error display only) / Depends on: T151, T154

## Problem

Spawning or messaging `project@host` fails unless the sender's `[cross_host.project_map]` has an entry for that project and host:

```
專案 '/Users/duye/dev/ertangle' 未設定主機 'duye-ubuntu' 的對應路徑 ([cross_host.project_map])
```

The user must know the remote path and hand-edit TOML before an agent can open a session on another host. The TUI spawn picker does not have this problem: a direct remote connection falls back to `remote_spawn_cwd` (`[remotes.<host>].default_cwd`, the selected session's cwd, the newest session's project root, else the remote daemon default). The same intent ("open a session for this project on host X") therefore works from the TUI and fails from MCP/CLI.

## Evidence

- `crates/ertangle-daemon/src/xhost.rs:136` `CrossHostCfg::remote_path`: "Missing mapping is an error; nothing is guessed."
- `crates/ertangle-daemon/src/xhost.rs:151` `Config::resolve_cross_project` and its callers on the sender side (message send ~`xhost.rs:456`, spawn path in `xhost_spawn.rs`).
- Receiver gates: `allow_projects` (default deny, `xhost.rs:119-131`) and `allow_spawn` (`config.rs:490`), checked in `xhost_spawn.rs:374-505` (`spawn_recv` audit entries).
- TUI fallback for direct remote spawns: `crates/ertangle-tui/src/app.rs` `remote_spawn_cwd` / `spawn_cwd_for`.

## Analysis / decisions

- Guessing must stay inside what the receiver already trusts. The receiver's `allow_projects` list is the natural candidate set: a project that is not allowlisted would be rejected anyway, so matching against it widens nothing.
- Resolution therefore moves to the receiver when the sender has no mapping: the sender forwards the project *name* (basename of the local root, or the logical name used in the address) and the receiver matches it against the basenames of its `allow_projects`.
  - Exactly one match: use it.
  - Zero or several matches: reject with an actionable message listing the receiver's allowlisted projects (names and paths), so the user can pick one or add a mapping.
- An explicit `[cross_host.project_map]` entry always wins and is sent as a path, as today.
- Host-only addressing (`@host`, no project) resolves to the receiver's single allowlisted project; with several, reject and list them.
- Not done here: automatically writing learned mappings back into the sender's `config.toml` (TOML round-trips lose comments; resolution per request is cheap). Not done: relaxing `allow_spawn` / `allow_projects`; the receiver-side human confirmation from T154 is unchanged.
- Not confirmed: whether any older receiver version rejects the new "unresolved project name" field. Protocol compatibility must be handled explicitly (see Implementation).

## Implementation

1. Protocol: let the cross-host spawn and message payloads carry either a resolved remote root (today) or an unresolved project name. Use an additive, `serde(default)` field so old peers keep working; when the receiver is too old to resolve, the sender reports the original `NoMapping` error plus a hint to upgrade the remote.
2. Sender (`xhost.rs`, `xhost_spawn.rs`): on `NoMapping`, send the project name instead of failing. Keep `UnknownHost` and disabled-remote errors as they are.
3. Receiver: add `CrossHostCfg::resolve_by_name(name) -> Result<String, XHostError>` (unique basename match against `allow_projects`, normalized like `norm`/`basename`), with a new error variant carrying the candidate list. Run it before `check_receive`; audit the resolution outcome (`reason` values such as `resolved_by_name`, `ambiguous_name`, `no_allowlisted_match`).
4. Host-only form: accept `@host` (empty project) in `project@host` parsing for spawn, resolved by the receiver as above.
5. Error text: make `NoMapping`, `NotAllowlisted`, and the new errors say what to configure and where (sender `project_map` vs receiver `allow_projects` / `allow_spawn`). Update `locales/` via `make i18n-extract`.
6. MCP tool description for `ertangle_spawn.project` and `ertangle_send`: document the fallback.

## Acceptance criteria

- With no sender mapping and the receiver allowlisting exactly one project named `ertangle`, `ertangle_spawn(project="ertangle@host")` spawns in that project (integration test using the existing `setup_xhost_spawn_env` helpers in `crates/ertangle-daemon/src/tests.rs`).
- Same for a cross-host message send.
- Zero and multiple basename matches are rejected with the candidate list in the error and audited.
- An explicit `project_map` entry still takes precedence over name resolution.
- `@host` with one allowlisted project spawns there; with several it is rejected with the list.
- `allow_spawn = false` and non-allowlisted projects are still rejected (existing tests keep passing).
- Old-receiver compatibility path is covered by a unit test.
- `make pre-commit` and `cargo test -p ertangle-daemon -p ertangle-protocol` pass.
