# T138 — Recover OpenCode ACP `ertangle` MCP connection after idle location eviction

Priority: P1 / Scope: `ertangle-adapter` (`acp.rs`) / Depends on: —

Status: ready-for-agent

## Problem

An OpenCode (`opencode acp`, v2.3.2) session loses access to all `ertangle_*` MCP tools after sitting idle long enough for OpenCode's background server to evict its per-directory services.

When the session is created, `acp.rs` passes `mcpServers: [{ name: "ertangle", ... }]` in `session/new`, and OpenCode connects `ertangle` normally. After ~1 hour of inactivity, OpenCode logs `location services evicted` and tears down the dynamically registered `ertangle mcp` child process. When the next prompt arrives, OpenCode logs `location services booted`, reconnects statically configured MCP servers from `~/.config/opencode/`, and never re-registers the dynamic ACP `mcpServers` entry. The session remains alive but can no longer call any `ertangle_*` tools.

## Evidence

- `crates/ertangle-adapter/src/acp.rs:1424-1494`: `mcp_servers` is only passed inside `session/new` and `session/load`.
- Observed in `~/.local/share/opencode/log/opencode.log` for live session `ses_0135acc285b9` (`run=715e571e`):
  - `16:46:14.480Z`: `mcp connected server=ertangle tools=19` (on initial `session/new`).
  - `01:21:14.297Z`: `location services evicted directory=/mnt/62280D6C280D4091/Development/ertangle`.
  - `01:59:23.636Z`: `location services booted` followed by `mcp connected server=sast tools=16`, with no `ertangle` reconnection and no running `ertangle mcp --session ses_0135acc285b9` child process.

## Analysis / decisions

- **To confirm before implementing**: verify whether OpenCode v2.3.2 merges `OPENCODE_CONFIG_CONTENT` (or a per-process config env var) with the user's `~/.config/opencode/` config rather than replacing it, so user-defined MCP servers (e.g. `sast`) are preserved.
- If per-process static config merging is supported, injecting the `ertangle` MCP server definition via env var ensures OpenCode automatically reconnects `ertangle` on every `location services booted`.
- Fallback if env-var config is not merged or not supported by `opencode acp`: track last-activity time in `acp.rs` (for `AgentKind::OpenCode` with `can_load == true`) and issue a lightweight `session/load` with `mcpServers` before sending a prompt after long idle periods.
- Must not write to or mutate `~/.config/opencode/` on disk.

## Implementation

1. Probe `opencode acp` config-merge behavior with `OPENCODE_CONFIG_CONTENT` (confirming existing user MCP servers remain intact).
2. Implement the verified injection or idle-reattach strategy in `crates/ertangle-adapter/src/acp.rs` scoped to `AgentKind::OpenCode`.
3. Add unit tests in `crates/ertangle-adapter/src/acp.rs` and `crates/ertangle-adapter/tests/acp_fake.rs` covering env/config construction and avoiding duplicate `ertangle` MCP launches.

## Acceptance criteria

- OpenCode sessions retain or automatically restore `ertangle` MCP connectivity after OpenCode evicts and reboots location services.
- Existing user MCP servers in `~/.config/opencode/` are unaffected and no global config files are modified.
- `cargo test -p ertangle-adapter` and `make pre-commit` pass.
