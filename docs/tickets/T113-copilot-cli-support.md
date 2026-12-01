# T113: Native GitHub Copilot CLI support via ACP

Status: ready-for-agent

Priority: P2 | Scope: `crates/ertangle-core`, `crates/ertangle-adapter`, `crates/ertangle-daemon`, `crates/ertangle-tui`, `src/`, `locales/`, `docs/` | Depends on: T11, T14, T26, T109

## Problem

`ertangle` currently supports four native agents (`OpenCode`, `ClaudeCode`, `Codex`, `Antigravity`) plus a generic `Custom(String)` PTY fallback. GitHub Copilot CLI (`copilot`) is not recognized as a built-in `AgentKind`, so users cannot:

- Spawn, resume, or hand off Copilot sessions using structured transport (streaming, tool calls, permission forwarding, elicitation questions, MCP collaboration injection).
- Select Copilot from the TUI spawn/handoff pickers, CLI `--kind` completions, Web UI spawn/handoff dialogs, or `[roles.*]` / `[defaults].worker_order` config.

GitHub Copilot CLI (`copilot --acp`, verified locally on `1.0.118`) natively speaks the Agent Client Protocol (ACP) over stdio—the same protocol `ertangle-adapter` already implements for `OpenCode` and `Antigravity`.

## Evidence

- `crates/ertangle-core/src/lib.rs:103-170`: `AgentKind` enum defines only `OpenCode`, `ClaudeCode`, `Codex`, `Antigravity`, and `Custom(String)`; `acp_command()` returns `Some(...)` only for `OpenCode` and `Antigravity`.
- `crates/ertangle-adapter/src/lib.rs:399-435`: `has_structured()`, adapter dispatch, and launch wiring match `AgentKind::OpenCode | AgentKind::Antigravity` for ACP.
- `crates/ertangle-adapter/src/acp.rs:1183-1275`: ACP handshake sends `initialize` (with `clientCapabilities.elicitation.form: {}`, no `clientInfo`), `session/new` / `session/load` (with stdio `mcpServers`), and `session/set_config_option` for model/effort.
- `crates/ertangle-adapter/src/models.rs:234-270`: `query_raw_models_detailed()` supports `opencode models`, `agy models`, and `codex debug models`; no branch for Copilot.
- `crates/ertangle-daemon/src/web/index.html:1912-1915,2041-2044,2377-2412`: Web UI spawn/handoff agent selectors and fallback model lists hardcode `opencode`, `claude`, `antigravity`, `codex`.
- `crates/ertangle-tui/src/commands.rs:1784,1793`, `crates/ertangle-tui/src/menu.rs:748-865,2258`: TUI command completions and model/agent pickers list only the existing four built-in agents.
- `src/cmd/completions.rs:52-56`: Shell completions for `--kind` / `handoff --to` omit `copilot`.
- Local CLI verification (`copilot --version` -> `GitHub Copilot CLI 1.0.118`, `copilot help acp`, and live JSON-RPC `initialize` probe on `copilot --acp`):
  - Launch command: `copilot --acp` (speaks ACP JSON-RPC over stdio).
  - `initialize` response advertises `protocolVersion: 1`, `agentCapabilities.loadSession: true`, `agentCapabilities.promptCapabilities.image: true`, `agentCapabilities.mcpCapabilities: { http: true, sse: true }`, `agentCapabilities.sessionCapabilities: { close: {}, list: {} }`, and `authMethods` (`copilot login`).
  - `copilot help acp` documents:
    - `clientInfo.name` classifies the session as human-driven vs. automated; explicit override is available via `clientCapabilities._meta["github.com/copilot"].interactive`.
    - `clientCapabilities.elicitation.form: {}` enables `ask_user` via `elicitation/create` (`mode: "form"`), matching `acp.rs`'s existing elicitation handler.
    - `session/set_config_option` controls model, reasoning effort, and `contextTier`.
    - CLI flags include `--model <model>`, `--reasoning-effort <level>`, `--resume`, `--session-id`, `--additional-mcp-config <json>`, `--allow-all` / `--allow-all-tools` / `--yolo`.

## Analysis / decisions

- **Protocol choice**: Route `AgentKind::Copilot` through the existing ACP adapter (`crates/ertangle-adapter/src/acp.rs`) with `acp_command() -> Some(("copilot", vec!["--acp"]))` and PTY fallback `("copilot", vec![])`.
- **`initialize` `clientInfo`**: Add `clientInfo: { "name": "ertangle", "version": env!("CARGO_PKG_VERSION") }` to `acp.rs` `initialize` params (safe for OpenCode and Antigravity as standard ACP metadata) so Copilot classifies interactive TUI sessions appropriately. For automated worker sessions, consider whether `_meta["github.com/copilot"].interactive` should be configurable or left interactive so permission/elicitation flows remain active.
- **Model selection**: Copilot CLI (`1.0.118`) has no standalone `copilot models` subcommand. Use ACP `session/new` `configOptions` for live runtime model/effort switching (already supported in `acp.rs`) and provide a sensible fallback/manual entry (`OTHER_MODEL_HINT` + `auto`) in TUI/Web spawn pickers.
- **Quota tracking**: `copilot help billing` exposes AI credits / premium requests only through interactive `/usage` and statusline UI; there is no documented non-interactive JSON quota command. Defer Copilot quota polling to a follow-up ticket unless a machine-readable endpoint is confirmed.
- **Unconfirmed items to verify during implementation**:
  1. Whether `copilot --acp` accepts stdio `mcpServers` passed in `session/new` / `session/load` (standard ACP) or requires `--additional-mcp-config` on the CLI invocation.
  2. Exact shape of `configOptions` returned by `copilot --acp` `session/new` (model `configId`, reasoning effort `configId`, and `contextTier`) when authenticated via `copilot login`.
  3. Whether `copilot --acp` `session/prompt` stays pending when background shells are started (`mode: "async"`) and whether opting into `github.com/copilot/sessionEvent` (`assistant.turn_start`, `assistant.idle`, `session.idle`) is needed for accurate `Idle` / `Working` status transitions.
  4. Whether `copilot --acp` forwards `session/request_permission` cleanly under `PermissionPolicy::Ask` / `Auto` / `Bypass` without passing `--allow-all-tools`.

## Implementation

1. **Core (`crates/ertangle-core`)**:
   - Add `AgentKind::Copilot` with serde aliases (`#[serde(alias = "copilot", alias = "gh-copilot", alias = "github-copilot", alias = "Copilot")]`).
   - Update `AgentKind::as_str`, `parse`, `all_builtin` / list helpers, `default_command` (`("copilot", vec![])`), and `acp_command` (`Some(("copilot", vec!["--acp"]))`).
   - Add unit tests for parsing, serialization/deserialization aliases, and command mapping.
2. **Adapter (`crates/ertangle-adapter`)**:
   - Include `AgentKind::Copilot` alongside `OpenCode | Antigravity` in `crates/ertangle-adapter/src/lib.rs` (`has_structured`, spawn/dispatch).
   - Add `clientInfo` to `acp.rs` `initialize` payload.
   - Verify MCP injection (`session/new` `mcpServers` vs `--additional-mcp-config`), `session/load` resume, `session/request_permission`, `elicitation/create`, and `session/set_config_option` against live `copilot --acp`; handle any Copilot-specific ACP dialect quirks cleanly in `acp.rs`.
   - Ensure `models.rs` handles `AgentKind::Copilot` gracefully (no error banner when no CLI `models` subcommand exists).
3. **Daemon, MCP & Web UI (`crates/ertangle-daemon`)**:
   - Update MCP `ertangle_spawn` schema/description (`mcp.rs`) to list `copilot` in `kind`.
   - Add `copilot` buttons and fallback model hints to `crates/ertangle-daemon/src/web/index.html` (spawn & handoff dialogs).
   - Verify `quota_watch.rs` and `handlers/mod.rs` handle `AgentKind::Copilot` cleanly without panics or spurious warnings.
4. **TUI & CLI (`crates/ertangle-tui`, `src/`)**:
   - Add `copilot` to TUI command completions (`commands.rs`), agent/model pickers (`menu.rs`), and CLI shell completions (`src/cmd/completions.rs`).
   - Update i18n catalogs (`make i18n-extract`, fill `locales/en.po`, verify `make i18n-check`).
5. **Docs & Verification**:
   - Update `README.md`, `README.zh-TW.md`, `docs/CLI.md` (and `docs/CLI.zh-TW.md` once T114 lands), and record live test results in `docs/VERIFICATION.md`.

## Acceptance criteria

- `AgentKind::parse("copilot")` (and aliases) round-trips through serde and wire protocol; `ertangle spawn --kind copilot` launches `copilot --acp` in structured ACP mode (falling back to PTY `copilot` when `--transport pty` is requested).
- `ertangle` MCP tools are injected and callable from a Copilot session, and `session/load` resumes an existing Copilot session by `NativeId`.
- Permission forwarding (`Ask` / `Auto` / `Bypass`), `elicitation/create` user questions, and runtime model/effort switching via `session/set_config_option` work or have documented limitations in `docs/VERIFICATION.md`.
- Copilot appears in TUI spawn/handoff pickers, CLI shell completions, and Web UI spawn/handoff modals.
- `make pre-commit` and `cargo test --workspace` pass with zero warnings.
