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

Settled design decisions:
- Confirmed `/home/duye/.opencode/bin/opencode` (v2.3.2) supports `OPENCODE_CONFIG_CONTENT`.
- Inject the `ertangle` MCP server definition via `OPENCODE_CONFIG_CONTENT` for `AgentKind::OpenCode` (deep-merging into any pre-existing `OPENCODE_CONFIG_CONTENT` JSON so user-supplied env overrides and `~/.config/opencode/` MCP servers like `sast` are preserved).
- Pass an empty `mcpServers: []` array in ACP `session/new` / `session/load` for `AgentKind::OpenCode` (keeping `mcpServers` for `Antigravity` and `Copilot`) to avoid spawning duplicate `ertangle mcp` child processes.
- Must not write to or mutate `~/.config/opencode/` on disk.

## Implementation

1. Build and merge `OPENCODE_CONFIG_CONTENT` with `mcp.ertangle` in `crates/ertangle-adapter/src/acp.rs` for `AgentKind::OpenCode`, and pass `mcpServers: []` in `session/new` / `session/load` for OpenCode.
2. Add unit tests in `crates/ertangle-adapter/src/acp.rs` and `crates/ertangle-adapter/tests/acp_fake.rs` covering `OPENCODE_CONFIG_CONTENT` generation, JSON merging with pre-existing env values, and empty ACP `mcpServers` for OpenCode.

## Acceptance criteria

- OpenCode sessions retain or automatically restore `ertangle` MCP connectivity after OpenCode evicts and reboots location services.
- Existing user MCP servers in `~/.config/opencode/` are unaffected and no global config files are modified.
- `cargo test -p ertangle-adapter` and `make pre-commit` pass.
