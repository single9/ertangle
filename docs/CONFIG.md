# Configuration, Security, Remote & Web Guide

[English](CONFIG.md) | [繁體中文](CONFIG.zh-TW.md)

Configuration reference for `config.toml`, `policy.toml`, environment variables, remote/Tailscale multi-host setups, and the mobile Web PWA.

---

## Configuration File (`config.toml`)

`ertangle` merges global settings (`~/.config/ertangle/config.toml`) with project-level overrides (`<repo>/.ertangle/config.toml`):

```toml
[tui]
layout = "two"                    # Default layout: "two" | "three" | "tabs" | "auto"
sidebar_mode = "scope"            # Multi-host sidebar: "scope" (project × host filter) | "hosts" (Host → Project → Session tree)
theme = "amber"                   # Global only: TUI theme preset or custom theme name (see "TUI Theme")
notify = ["bell", "command"]      # Notification methods: "bell" | "osc9" | "command"
notify_command = "notify-send ertangle \"$ERTANGLE_NOTIFY_TEXT\""
notify_min_turn_secs = 10         # Turns shorter than this threshold do not notify
hidden_projects = []              # Global only: project paths hidden from the TUI project picker (managed via Ctrl-D / Delete)

# [tui.theme_colors]              # Global only: per-token color overrides (applied after preset/file)
# accent = "#ea9a66"
# muted = "dark_gray"

[power]
# Global only (repo-local config cannot enable it); can also be toggled in TUI :settings
keep_awake = false                # Holds caffeinate (macOS) or systemd-inhibit (Linux) while daemon runs

[sandbox]
# Global only (repo-local config cannot weaken or override it); can also be toggled in TUI :settings
mode = "off"                      # Outer OS sandbox: "off" | "workspace_write" | "read_only" (Linux bwrap / macOS sandbox-exec)
allow_network = true              # Allow network access inside the sandbox (default true)
extra_rw_paths = []               # Additional host paths mounted read-write inside the sandbox

[web]
# Web version settings (global only; can also be toggled in TUI :settings)
enabled = true                    # Enable Web version
port = 7421                       # Custom port: default 7421 (or include in addr, e.g. "127.0.0.1:8080")
addr = "tailscale"                # Listen address: "tailscale" (auto-detect IP) | "127.0.0.1" | "0.0.0.0"
accept_master_token = true        # false: only paired devices may use the Web server

[listen]
# Remote TCP listener (global-only; also in TUI :settings, "Web & system" tab; takes effect after a daemon restart)
# `ertangle daemon --listen / --token-file / --insecure-listen-public` flags take precedence over this section
addr = "tailscale"                # "tailscale[:port]" (default port 7420) | "127.0.0.1:7420" | "0.0.0.0:7420"
# enabled = false                 # false keeps addr but disables the listener
# token_file = "~/.config/ertangle/remote.token"  # permissions must be 0600 or 0400; defaults to remote.token
# allow_public = false            # required for non-loopback, non-Tailscale addresses (older clients are plaintext; private networks only)

[remotes]
# Multi-host aggregation (global only; fields: addr, token_file, token_env, enabled, default_cwd, auto_connect)
workstation = { addr = "100.64.0.5:7420", token_file = "~/.config/ertangle/workstation.token", default_cwd = "/srv/work" }
gpu-box = { addr = "100.64.0.8:7420", token_env = "GPU_BOX_TOKEN", enabled = true, auto_connect = false }  # auto_connect (default true): false = stay disconnected until connected from :remotes

[limits]
session_usd = 5.0                 # Max USD budget per session
session_tokens = 12000000         # Token cap (input + output) for agents without USD reporting; 0 disables
tree_usd = 15.0                   # Max USD budget for parent-child tree
warn_percent = 80                 # Warning threshold percentage
max_children = 5                  # Max concurrent child sessions per parent
max_depth = 3                     # Max sub-agent spawn hierarchy depth

[handoff]
warn_percent = 90                 # Warn with :handoff suggestion at 90% quota
auto = false                      # Automatically hand off on quota exhaustion (default false)
fallback = ["codex", "claude:sonnet"]

[auto_compact]
enabled = true                    # Automatically send /compact to idle sessions over threshold
threshold_percent = 80            # Context usage percentage threshold (clamped to 10..=95)
max_tokens = 0                    # Optional absolute token cap (default 0 = disabled, percentage-only; non-zero clamped to >= 20000)

[collab]
instructions = true               # Inject ertangle collaboration rules into agent system prompt
delegation = "balanced"           # Coordinator delegation policy: "conservative" | "balanced" | "proactive"
token_hints = false               # Inject concise tool-batching & output-limiting hints
extra = "Follow guidelines in CONTRIBUTING.md closely"

[playbooks.tdd]
# Built-in playbooks: coord-review, tdd-pair, dual-review. Same-name settings override built-ins,
# and enabled = false hides a built-in playbook.
description = "TDD team (Coordinator + Test Worker + Impl Worker)"
enabled = true
[[playbooks.tdd.sessions]]
label = "coord"
kind = "claude"
role = "coordinator"
prompt = "Coordinate the team to achieve: {{goal}}"
[[playbooks.tdd.sessions]]
label = "reviewer"
kind = "opencode"
role = "reviewer"
worktree = true

[review]
mode = "off"                      # "off" | "on_review" | "on_task_done" | "on_turn_with_diff"
spawn_if_missing = true           # Spawn an ephemeral Reviewer when none is live in the project
auto_archive_ephemeral = true     # Archive daemon-spawned Reviewers after their verdict
read_only_sandbox = true          # Run auto-spawned Reviewers in a read-only OS sandbox (repo config cannot weaken)
gate_merge = true                 # Require an approve verdict before auto_merge_queue merges a worker branch
max_rounds = 2                    # Max request_changes rework cycles (clamped to 1..=5)
prefer_different_agent = true     # Prefer a different AgentKind than the diff author for cross-agent review
focus = []                        # Review focus hints, e.g. ["correctness", "security"]

[git]
# Git & worktree settings (read only from global config for security)
pre_merge_command = "cargo test"  # Pre-merge validation command; non-zero exits abort merge
auto_resolve_conflicts = true     # MCP/CLI merges: auto-resolve trivial conflicts, otherwise hand off to the worker
```

> [!TIP]
> If `<repo>/.ertangle/instructions.md` exists (up to 8 KB), its content is appended to the agent's system prompt during initialization.
>
> **Session token cap**: agents that report no USD cost (e.g. antigravity) are capped per session by token usage (input + output), with precedence `[roles.<role>] session_tokens` > `[limits] session_tokens` > built-in default. Workers default to 12,000,000 tokens (a note at `warn_percent`, cancelled once exceeded); other roles are unlimited by default. `0` disables the cap. Project config can only lower it, never raise or disable it.
>
> **Project-level override scope**: `<repo>/.ertangle/config.toml` can override `[defaults]` (including `worker_order`, `agent`, `role`, `permission`), `[agents.*]`, `[roles.*]`, `[collab]`, `[handoff]`, `[auto_compact]`, `[agent_spawn]` (`shared_cargo_target`, `shared_worktree_deps`, `symlink_paths`), `[git]` (`merge_strategy`, `auto_merge_queue`, `auto_resolve_conflicts`), `[review]`, and `[playbooks]`, and can tighten `[limits]`. Security/host settings (`agent_spawn.worktree`, `max_effort`, `allowed_models`, `confirm`, `notify_command`, `pre_merge_command`, `[tui].theme`, `[tui].theme_colors`, `[tui].hidden_projects`, `[web]`, `[listen]`, `[power]`, `[sandbox]`, `[remotes]`, `[sessions]`) remain global-only. You can also press `s` inside TUI `:settings` (`Space ,`) to switch between Global and Project scope.

### TUI Theme (`[tui]`, global only)

`[tui].theme` selects the active theme. The default is `"amber"` (a warm-amber accent on a Zinc monochrome skeleton with `bg = Reset`, inheriting the terminal background). Built-in presets: `amber`, `monochrome`, `tokyo-night`, `catppuccin-mocha`, `light` (explicit light background), and `ansi` (16-color compatible, no TrueColor required).

You can override any semantic token with `[tui.theme_colors]`. Color values accept `"#rrggbb"`, `"#rgb"`, `"reset"` / `"none"` / `"transparent"`, ANSI color names (for example `"yellow"`, `"dark_gray"`, `"light_cyan"`), or indexed colors (`"ansi(208)"` / `"208"`). `project_palette` takes a comma-separated list.

Available semantic tokens:

| Token | Purpose |
| --- | --- |
| `bg` | Base screen background (`"reset"` inherits terminal transparency; `light` sets an explicit background) |
| `surface` | Elevated surface tint, non-current search match background, and contrasting foreground on filled badges |
| `border` | Unfocused pane and modal borders |
| `border_focused` | Focused pane border |
| `rule` | Horizontal section dividers (`─`) |
| `underline` | Inactive baseline under tab bars |
| `title` | Pane titles and prominent headings |
| `text` | Primary text (session names, input box, main list rows, agent replies) |
| `body` | Help overlay descriptions, settings descriptions, and secondary body copy |
| `label` | Section headings (`▎…`), subheaders, and scrollbar thumb (`┃`) |
| `muted` | Hints, footer keybindings, thinking lines (`· …`), and inactive tabs |
| `dim` | Collapsed/ended items, disabled controls, and low-emphasis glyphs |
| `accent` | Primary accent (active tab underline, help key column, active pills, key highlights) |
| `accent_secondary` | Secondary accent (bus echo `💬`, remote hosts, and secondary badges) |
| `success` | Success, completed, and connected status indicators |
| `warn` | Warning, pending approval, high-usage alerts, and current search match highlight |
| `error` | Error, failed, disconnected, and over-limit alerts |
| `info` | Informational notices, links, and status badges |
| `diff_add` | Added diff lines (`+`) |
| `diff_del` | Deleted diff lines (`-`) |
| `diff_hunk` | Diff hunk headers (`@@ ... @@`) |
| `code` | Inline code spans and fenced code block contents |
| `user_prompt` | Your prompt lines (`❯ ...`) in transcripts; falls back to `success` when unset |
| `peer_prompt` | Peer/agent prompt lines (`❯[name] ...`) in transcripts; falls back to `warn` when unset |
| `project_palette` | Distinct project colors (sidebar badges and guide bars); comma-separated in `[tui.theme_colors]` |

For a reusable custom theme, create `~/.config/ertangle/themes/<name>.toml` (the file stem is the theme name used by `:theme` and Settings). An optional `base = "<preset>"` inherits a built-in preset; token keys can be top-level or under `[colors]` (`[colors]` wins on conflicts). Unknown tokens, invalid colors, or missing files fall back safely to defaults.

```toml
# ~/.config/ertangle/themes/my-amber.toml
base = "amber"                     # inherit a built-in preset (default: amber)

[colors]
accent = "#ffb86c"
border_focused = "#ffb86c"
project_palette = "#ffb86c, #8be9fd, #50fa7b, #f1fa8c, #bd93f9, #ff79c6"
```

### Automatic Code Review (`[review]`)

Disabled by default, so no extra tokens are spent unless you opt in.

| `mode` | Behavior |
| --- | --- |
| `off` | Moving a task to `review` only notifies an already-live Reviewer. |
| `on_review` | A task entering `review` is sent to a live Reviewer, or to a new ephemeral one if `spawn_if_missing`. |
| `on_task_done` | A task marked `done` whose worker has a non-empty diff is held in `review` until approved. |
| `on_turn_with_diff` | When a non-Reviewer session goes idle with new git changes, an advisory review is requested. |

Reviewers answer with `ertangle_review_submit`: `approve` releases the task (and the merge gate), `request_changes` sends it back to the worker until `max_rounds` is exceeded (then the task becomes `blocked` and is escalated), and `comment` is advisory only. `[roles.reviewer]` `agent` and `model` configure the preferred Reviewer agent and model; when unset, or when the configured agent is unavailable (not installed, unschedulable auth, or at or above the quota warning threshold), Reviewer selection falls back to the worker configuration (`[defaults].worker_order` and that agent's `[agents.<name>].model`). With `prefer_different_agent = true` (default), auto-review prioritizes selecting or reusing a Reviewer with a different `AgentKind` than the diff author, falling back to the author's agent only when no other healthy agent is available in the configured pool. Auto-spawned Reviewers also follow the usual `[limits]` and quota checks; if blocked, `REVIEW_SKIPPED` is reported.

**Layering**: `<repo>/.ertangle/config.toml` can override every `[review]` key, except that `read_only_sandbox` can only be tightened (a project cannot set a global `true` back to `false`). `mode`, `spawn_if_missing`, `gate_merge`, `max_rounds`, `prefer_different_agent`, and `[roles.reviewer]` `agent` / `model` are also editable in TUI `:settings` (and project-overridable).

---

## Environment Variables

| Variable | Default Value | Description |
| --- | --- | --- |
| `XDG_RUNTIME_DIR` | `/tmp/ertangle-$USER/` | Directory storing daemon Unix domain socket |
| `XDG_STATE_HOME` | `~/.local/state/` | Path for persistent events log (`$XDG_STATE_HOME/ertangle/events.jsonl`) |
| `ERTANGLE_LOG` | `warn` | Tracing filter level (e.g., `ERTANGLE_LOG=debug`) |
| `ERTANGLE_TOKEN` | — | Authentication token for remote daemon connections |
| `ERTANGLE_REMOTE` | — | Default remote daemon address (equivalent to `--remote`) |

---

## Permission Policy & Security

- Cross-agent unified flag `--permission <ask|auto|bypass>`:
  - `ask`: Tool calls require manual approval in the TUI (`a` allow once / `A` always allow / `d` deny).
  - `auto` (default): Safe operations are approved automatically.
  - `bypass`: Skips permission confirmation.
- **Policy Engine**: Configured via `~/.config/ertangle/policy.toml` and `.ertangle/policy.toml` using `deny` (blacklist) → `allow` (whitelist) → session policy order.
- **Claude Granular Approval Forwarding**: Mounts `--permission-prompt-tool mcp__ertangle__ertangle_approve --permission-prompts host` in non-`bypass` mode so Claude's tool calls flow through `policy.toml` and TUI `ask` prompts.
- **Comprehensive Secret Redaction**: All MCP tool outputs (`ertangle_inbox`, `ertangle_wait`, `ertangle_ask`, `ertangle_diff`, etc.) and event logs sanitize sensitive credentials (`sk-...`, `ghp_...`, `AKIA...`, etc.) into `<REDACTED>`.

### Outer OS Sandbox (`[sandbox]`)

`ertangle` can wrap all spawned agent processes (`claude`, `codex`, `antigravity`, `copilot`, `opencode`, etc.) inside a unified OS-level sandbox (Linux `bwrap` / macOS `sandbox-exec`), independent of each agent CLI's built-in sandbox support. Configure it in `~/.config/ertangle/config.toml` or TUI `:settings` (`Space ,`); **project-level `.ertangle/config.toml` cannot override or weaken this setting**:

- **Modes (`mode`)**:
  - `off` (default): No outer OS sandbox is applied.
  - `workspace_write` (recommended for daily development): Mounts `/` read-only and grants write access only to the session's **Git worktree**, the agent's own state/config directories (e.g., `~/.claude`, `~/.codex`, `~/.gemini`), `CARGO_TARGET_DIR`, `ertangle`'s `runtime_dir` (daemon socket), `tmpfs` `/tmp`, and any `extra_rw_paths`.
  - `read_only`: Keeps the worktree read-only as well, allowing writes only to agent state dirs and `/tmp`. Ideal for code review, security audits, or read-only research.
- **Sensitive Directory Masking & Network Control**:
  - When `workspace_write` or `read_only` is active, `~/.ssh`, `~/.aws`, `~/.gnupg`, and `~/.kube` are masked by default (empty `tmpfs` on Linux, `deny file-read*` on macOS) unless explicitly listed in `extra_rw_paths`.
  - Set `allow_network = false` to disable network access inside the sandbox (`bwrap --unshare-net` on Linux).
- **Cross-Project Collaboration**:
  - Because the daemon's `runtime_dir` socket is writable inside the sandbox, agents can still use `ertangle_send`, `ertangle_ask`, and `ertangle_peers` to collaborate with coordinators and workers in other projects as usual.
  - Each session only has write access to its own `worktree`, preventing an agent in Project A from directly modifying files in Project B; cross-project changes are coordinated through Project B's own coordinator/workers.
- **Nested Sandbox Notes on Linux**:
  - Linux does not allow nested user namespaces inside an outer `bwrap` sandbox. The `codex` adapter automatically sets Codex's inner sandbox to `danger-full-access` when the outer sandbox is active to avoid double-`bwrap` failures. For `antigravity` (`agy`), its built-in terminal sandbox cannot nest inside `bwrap`, so shell commands must bypass the inner sandbox (while remaining constrained by `ertangle`'s outer `bwrap` sandbox).

---

## Remote Connections, Multi-Host & Web PWA

### Tailscale & Auto-Reconnect

- Start with `ertangle daemon --listen tailscale` to auto-bind your Tailscale IPv4 address (`tailscale ip -4`) and generate an auth token at `~/.local/state/ertangle/remote.token` (`0600`).
- Run `ertangle daemon info` to print local/Tailscale addresses, token path, and copy-paste connection commands.
- The TUI automatically reconnects with exponential backoff after laptop sleep or network switches, backfilling missed events seamlessly.

### Multi-Host Aggregation

- Configure `[remotes.<name>]` in `~/.config/ertangle/config.toml` (global-only) or launch `ertangle --remote workstation:7420 --remote gpu-box:7420`.
  - In TUI `:remotes`, press `a` to add a remote: `Enter` keeps it for this run only, `Ctrl+S` writes it to the global `config.toml`. A pasted token is stored in `~/.config/ertangle/tokens/<name>.token` (mode 0600); the config records only the `token_file` path, never the token itself. Press `x` to remove a saved remote.
  - Supported `[remotes.<name>]` keys: `addr` (required), `token_file`, `token_env`, `enabled` (default `true`), `default_cwd` (remote working directory for new spawns; TUI never falls back to the local project path), and `auto_connect` (default `true`; `false` keeps the host disconnected until manually connected in `:remotes`).
- Cross-host addressing (T151, global config only): `project@host:target` is accepted only for hosts registered in `[remotes]`; unknown hosts and malformed addresses are rejected. `[cross_host].project_map` maps a local project (root path or basename) to its path on each host (`[cross_host.project_map.api]` / `gpu = "/srv/api"`), and `[cross_host].allow_projects` lists the project roots that may receive cross-host messages. Both default to empty (deny). A matching git root-commit hash is only a hint that two paths may be the same project; it is never applied automatically.
- Cross-host bundle transfer (T153): `XferStart { target = "project@host", branch }` sends a committed branch as a resumable `git bundle` (only commits the receiver lacks; refused when there is no common ancestor; uncommitted content is never sent). Settings under `[cross_host]` (global only): `max_transfer_bytes` (default 500 MB per transfer, checked by the sender before anything is sent), `staging_cap_bytes` (default 2 GB reserved on the receiver), `staging_dir` (default `<state dir>/xfer`), `xfer_retry_attempts` (default 5 automatic retries with exponential backoff, then `XferResume` is needed) and `staging_ttl_hours` (default 24 without progress before staged data is purged). The receiver imports the verified bundle into `refs/ertangle/xfer/<branch>`, leaving its working tree alone, and still requires the project in `allow_projects`. One status message is sent on completion and one on failure; progress shows only in the TUI status line.
- Cross-host forwarding (T152): a message to `project@host:target` (also `ertangle_ask`) is delivered by the sender daemon connecting to the remote daemon with that host's `[remotes]` token and relaying it into the inbox of the mapped project. The receiver requires the project in `[cross_host].allow_projects` (default deny). Relay connections can only forward messages: they can never spawn sessions or answer approvals. The daemon keeps one long-lived, multiplexed connection per remote host (request ids, 15 s heartbeat with 10 s timeout, automatic reconnect with 1 s → 30 s exponential backoff). Offline or disconnected hosts fail immediately (no queueing, no automatic retry; an in-flight `ertangle_ask` fails at once when the connection drops; `ertangle_ask` returns `timed_out` with a `reason`, otherwise the usual 60 s timeout applies). Loop and flood guards: `[cross_host].max_hops` (default 4; a reply to a relayed message counts one more hop) and `[cross_host].rate_limit_per_min` (default 30 per remote host, on both send and receive). `[cross_host].host_name` sets the name announced to peers (defaults to the machine host name); to reply, the receiver registers the sender under that name in `[remotes]`. Broadcast is not supported across hosts. Tasks are referenced as `task@host` text only; no state is shared. A remote sender is shown as `label@host`; a session can answer by sending to that value, which is routed from its own project, so the receiving side also needs a `[cross_host.project_map]` entry for that host. `ertangle ask` accepts the same addresses as `ertangle_ask`.
- The multi-host sidebar has two views, toggled with `S` or `:sidebar [scope|hosts]` and persisted in `[tui].sidebar_mode`: **Scope** (default) applies an orthogonal project × host filter and aggregates logical projects across hosts via `[cross_host].project_map` with a directory-basename fallback; **Host Tree** hides the filter and shows the full `Host → Project → Session` topology (including offline hosts). Prompts, diffs, and approvals route strictly to the owning host. Manage connections anytime via `:remotes` or narrow the host filter with `H` / `:host <target|all>`.
- Pairing grants full control (T164, global config only): with `[cross_host].pair_full_control` (default `true`), a host paired by 6-digit code (`:remotes <name> <host:port>` or `ertangle xhost pair <name> <host:port>`) gets the same access as `remote.token`. The sender saves it with `auto_connect = true` and connects, so it can be driven from the TUI. Its cross-host spawns skip the consent prompt (`bypass` is still refused and `max_spawn_permission` still applies). With `false`, the paired key can only relay.
  - Switches: `ertangle xhost full-control on|off`, TUI `:xhost full-control on|off`, or the settings Cross-host section; per host `ertangle xhost peer <host> full-control on|off` or the Inbound tab of `:remotes` (`[cross_host.peers.<host>].full_control`; hosts paired before T164 stay relay-only). No daemon restart is needed; withdrawing full control drops that host's open connections.
  - Paired hosts (T165): `ertangle xhost hosts`, `xhost revoke|unrevoke|forget <host>`, or the Inbound tab of `:remotes` (`v`, `f`, `x`). Revoke and forget drop live connections at once. The old `xhost_trusted_hosts.json` is migrated into `[cross_host.peers]` on daemon start. A host using the shared token is only known by the name it claims, so replace `remote.token` to shut it out for good.
  - Pairing again clears that host's `revoked`.
  - **Security note:** remote connections are encrypted with Noise (T163): `IKpsk2` between paired hosts, `NNpsk0` for token-only clients. `[remote].require_encryption` defaults to `true`, refusing plaintext in both directions. Set it to `false` (`ertangle xhost encryption allow`) only to talk to daemons older than T163: a peer that answers like one and has no pinned key is then sent the token in plaintext, and anyone on the path can fake that answer. The Unix socket and the web companion are not covered.

### Mobile Companion Web PWA

- Enable in TUI via `:settings` (`Space ,`), `:web on [addr]`, or CLI `ertangle daemon --web tailscale`.
- Display a scannable terminal **Unicode QR Code** with `Space w` or `:web qr`.
- `:web qr`, `:web copy` and `ertangle web qr` issue a one-time pairing link (`…/#pair=<secret>`, valid 5 minutes, single use) instead of embedding the remote token. The page asks for a device name and receives its own token; only its hash is stored (`web_devices.json` in the state directory). The Web server must be running.
- Paired devices have full control. List them with `ertangle web devices` (or the `:remotes` "inbound" tab) and revoke one with `ertangle web revoke <name|id>`, which closes its open connections immediately.
- The remote token still works in the Web UI for local use; set `[web].accept_master_token = false` to refuse it.
- Pure Rust zero-dependency HTTP/WebSocket server embedded in the single binary—supports approval banners, interactive questions, slash command palette, `!` shell commands, Markdown + inline image/file previews, and one-tap Diff review & merge.

---

## Development & Pre-commit Verification

```bash
make setup-hooks   # Installs .git/hooks/commit-msg (light checks on worker worktrees)
make pre-commit    # Runs cargo fmt, cargo clippy --all-targets -- -D warnings, and i18n-check
```
