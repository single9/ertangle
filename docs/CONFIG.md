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
# allow_public = false            # required for non-loopback, non-Tailscale addresses (private networks only)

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

Configure `[remotes.<name>]` in the global `config.toml`, or run `ertangle --remote workstation:7420 --remote gpu-box:7420`.

- In TUI `:remotes`, press `a` to add a remote: `Enter` keeps it for this run only, `Ctrl+S` writes it to the global `config.toml`. Press `x` to remove a saved remote.
- A pasted token is stored in `~/.config/ertangle/tokens/<name>.token` (mode 0600); the config records only the `token_file` path.
- Press `S` or run `:sidebar [scope|hosts]` to switch the multi-host sidebar: **Scope** (default) applies a project × host filter and groups the same logical project across hosts (via `project_map`, falling back to the directory name); **Host Tree** shows the full `Host → Project → Session` tree (including offline hosts). Filter hosts with `H` or `:host <target|all>`.

| `[remotes.<name>]` key | Default | Meaning |
| --- | --- | --- |
| `addr` | (required unless `via = "reverse"`) | Remote address `host:port` |
| `via` | — | `"reverse"`: the host has no listener; it is reached over the connection it keeps open to this machine (written by pairing) |
| `token_file` / `token_env` | — | File path or environment variable holding the token |
| `enabled` | `true` | Whether this remote is enabled |
| `auto_connect` | `true` | `false` keeps it disconnected until you connect it in `:remotes` |
| `default_cwd` | — | Working directory for new sessions on that host; the TUI never uses your local project path |

### Pairing Hosts

Pairing gives two machines their own keys, so you do not copy `remote.token`.

1. On the machine you connect to (B), listen for remote connections: `ertangle daemon --listen tailscale`. This machine (A) needs a listener only if B should open connections to it.
2. On this machine (A), run `ertangle xhost pair <name> <host:port>`, or `:remotes <name> <host:port>` in the TUI.
3. Type the 6-digit code shown on B (valid for 60 seconds; a wrong entry voids it, so start again).

One pairing works in both directions: each machine saves the other, so either side can send and answer messages, spawn and end workers, and fetch branches. A TUI already open on B shows the new host right away.

**A machine without a listener** (a laptop that only dials out): A keeps a connection open to every paired host, and B sends its requests back over that connection, so reports and messages from workers on B still arrive. B saves A with `via = "reverse"` and no address.

- It works only while A is online; otherwise sends from B fail immediately (nothing is queued).
- B's TUI cannot open A as a remote host.
- The access rules are the same as for a direct connection, and revoking or forgetting on either side closes the connection.
- If either machine runs a version without this, only A can reach B and the pairing result says so.

Full control is on by default and applies both ways (turn it off on either machine before pairing to withhold it from the other): you can drive the other host from the TUI, and cross-host spawns no longer ask for consent (`bypass` is still refused and `max_spawn_permission` still applies). With it off, the paired key can only relay messages, transfer branches and request spawns.

- All new pairings: `ertangle xhost full-control on|off`, `:xhost full-control on|off`, or the Cross-host section in Settings.
- One host: `ertangle xhost peer <host> full-control on|off`, or `f` in the Inbound tab of `:remotes`.

No daemon restart is needed; withdrawing full control drops that host's connections at once.

| Key (`[cross_host]`, global only) | Default | Meaning |
| --- | --- | --- |
| `pair_full_control` | `true` | Whether newly paired hosts get full control |
| `allow_unauthenticated_pairing` | `true` | Whether pairing requests are accepted (only reachable while remote listening is on) |
| `peers.<host>.full_control` | set from `pair_full_control` at pairing | Full control for one host |

> [!WARNING]
> Full control equals `remote.token`. Pair only with machines you trust, and keep transport encryption on.

Hosts paired with an older version stay relay-only. Pairing a host again clears its revoked state.

### Phone / Web Pairing

1. Enable the Web version: `:web on [addr]`, Settings (`Space ,`), or `ertangle daemon --web tailscale`.
2. Press `Space w`, run `:web qr` or `ertangle web qr` to show a QR code (`:web copy` copies the link). The link is valid for 5 minutes and works once; press `r` in the QR window for a new one.
3. Open the link on your phone and enter a device name.

- List devices: `ertangle web devices`, or the Inbound tab of `:remotes`.
- Revoke a device: `ertangle web revoke <name|id>`; its open connections close at once.

| Key (`[web]`, global only) | Default | Meaning |
| --- | --- | --- |
| `enabled` | on when `addr` is set | Whether the Web version runs |
| `addr` | — | Listen address: `tailscale`, `127.0.0.1`, `0.0.0.0`, etc. |
| `port` | `7421` | Port |
| `accept_master_token` | `true` | `false` accepts paired devices only and refuses the remote token |

Paired devices have full control and the Web version speaks unencrypted HTTP, so use it only on a private network such as Tailscale. It is built into the binary and supports permission approvals, interactive questions, the slash command palette, `!` shell commands, file and image previews, and Diff review and merge.

### Transport Encryption

Remote TCP connections are encrypted with the [Noise Protocol](https://noiseprotocol.org/) by default; you normally do nothing.

- Show this host's public key: `ertangle xhost status`.
- Only to talk to an older daemon without encryption, run `ertangle xhost encryption allow`; switch back with `ertangle xhost encryption require`. The Cross-host section in Settings has the same toggle.

| Key (`[remote]`, global only) | Default | Meaning |
| --- | --- | --- |
| `require_encryption` | `true` | Refuse plaintext connections, inbound and outbound |

**Host names**: a paired host is identified by its key, so renaming a machine does not break the pairing. The name you see is a local alias chosen at pairing time (the name you typed, or the one the other host announced, with `-2` and so on added if another host already has it). The host list shows the announced name when it differs; rename the alias with `ertangle xhost rename <old> <new>`, `:xhost rename`, or `n` in the Inbound tab of `:remotes`.

**Pinned key**: pairing makes each side remember the other's public key, and afterwards only a host holding that key is accepted. Hosts paired with an older version pin their key on the first encrypted connection. A pinned key is never overwritten automatically; if the other host's key changes (for example its state directory was wiped), connections fail and you must pair again. A host with a pinned key also cannot connect with its token alone.

Caveats:

- With `require_encryption = false`, a peer with no pinned key that answers in plaintext is sent the token in plaintext, and anyone on the path can fake that answer. Set it back to `true` once every host is upgraded.
- The Web version and the local Unix socket are not encrypted.
- Encryption does not hide that a connection exists, its timing or traffic volume.

### Remote Spawn & Permissions

The receiving side denies cross-host access by default. On the receiver (B) run:

```bash
ertangle xhost allow [path] --spawn   # Allow a project (default: current git root) and turn on remote spawn
ertangle xhost perm ask               # Optional: limit remote workers' permission (ask or auto)
```

The TUI equivalents are `:xhost allow`, `:xhost spawn on|off` and `:xhost perm`. The sender (A) starts a worker with `ertangle_spawn` or `ertangle spawn --project project@host`. `@host` (no project) targets the project on that host with the same name as your current project; a `project_map` entry for your project takes precedence.

You can end a worker you spawned on another host with `ertangle kill <id>`; a host can only kill the workers it spawned itself. A killed worker can still be reviewed with `ertangle_diff` / `ertangle_merge`; `ertangle rm <id>` stops tracking it.

When a relay-only paired host spawns into a project that is not allowed (or while remote spawn is off), B asks: allow once, always allow this project, or deny; no answer means refused. Full-control hosts are not asked.

When B cannot tell which project the sender means, it asks B's user (full-control hosts included):

- **Inexact name**: if only similarly named projects are found, B lists the candidates plus "reject" and never picks one on its own.
- **Missing project**: if the sender asked for its own current project and that project has a git `origin` remote, B asks whether to clone it into `<clone_dir>/<project name>`. On approval B runs `git clone`, adds the directory to `allow_projects` and starts the worker; `allow_spawn` is not turned on. Credentials and query parameters in the URL are never sent, so B needs its own git access (no password prompt appears). An existing target directory is reported as an error and never overwritten.

| Key (`[cross_host]`, global only) | Default | Meaning |
| --- | --- | --- |
| `allow_projects` | `[]` | Project roots that may receive cross-host messages, transfers and spawns |
| `allow_spawn` | `false` | Whether remote hosts may start workers |
| `max_spawn_permission` | `"auto"` | Highest permission for remote workers (`bypass` is always refused) |
| `project_map` | `{}` | Where a local project (root path or name) lives on each host |
| `clone_dir` | `~/ertangle-projects` | Parent directory for missing projects you agree to clone |

```toml
[cross_host]
allow_projects = ["/srv/api"]

[cross_host.project_map.api]
gpu = "/srv/api"
```

### Messaging remote workers

A worker started on another host (scratch included) remembers the session that started it: `ertangle_whoami` shows `parent` as `label@host`, and the worker reports with `ertangle_send` to that address (or `parent`), or with `report` on `ertangle_task_update`. This is not a local parent: no budget or permission is inherited.

The other direction works the same way: the spawner sends to the worker's session id, label or `label@host` with `ertangle_send`, with no project to name.

For a report to arrive, the worker's host needs a `[remotes]` entry for the spawner: an address it can dial, or `via = "reverse"` while the spawner is online. When the hosts are paired with per-host keys, messages between a spawner and its worker are delivered directly regardless of `allow_projects`; with only a shared token they pass the usual project name resolution and `allow_projects` check.

### Scratch Sessions (No Project Needed)

To borrow an agent on another machine (for example opencode with ollama) for work that needs no code checkout, start a scratch session. It runs in a throwaway directory, `<state dir>/scratch/<session id>/`, with no worktree, branch or merge.

```bash
ertangle spawn --scratch --project @gpu --prompt "Summarize the attachment" -a notes.md   # or --project scratch@gpu
ertangle kill <id>                                                                        # end it and clean up
```

`ertangle spawn --scratch` without a host runs locally; agents pass `scratch: true` to `ertangle_spawn`. Attachments are copied into its `attachments/` folder. Send results back with messages or file transfer; `ertangle_diff` / `ertangle_merge` do not apply.

`rm` or `kill` deletes the directory and the transcript (remote sessions too); a session that ends on its own is purged after `scratch_ttl_hours`. Child sessions and handoff successors share the directory, which goes when the last of them ends. The conversation is never written to the event log, so it does not survive a daemon restart; bus messages, tasks and audit records are kept as usual, and the agent tool's own conversation history is not erased.

When `allow_scratch` is off, the receiving user is asked (allow once, always allow scratch, or reject); full-control hosts are not asked. The permission ceiling is the same as for other remote spawns. Extra agent CLI arguments from a host without full control are ignored.

> [!NOTE]
> A scratch directory is not a sandbox: the agent can still reach other files as your user. Enable [`[sandbox]`](#outer-os-sandbox-sandbox) if you need isolation.

| Key (`[cross_host]`, global only) | Default | Meaning |
| --- | --- | --- |
| `allow_scratch` | `false` | Whether paired hosts may start scratch sessions without asking |
| `scratch_max_sessions` | `4` | Most scratch sessions running at once |
| `scratch_max_mb` | `2048` | Disk space for all scratch directories; beyond it new sessions are refused and running ones warned |
| `scratch_ttl_hours` | `24` | Hours an ended scratch session is kept |

### Messages, File Transfer & Merge

Cross-host addresses look like `project@host:target`, and the host must be registered in `[remotes]`. `ertangle ask` / `ertangle_ask` and `send` use the same addresses.

- **Replying**: a remote sender appears as `label@host`; send to that value to reply. After pairing nothing else needs to be set up.
- **Which project**: without a `project_map` entry, the project of the same name on the other host is used. Full-control hosts can reach any project that host knows; other hosts only those in `allow_projects`.
- **Merging**: after a remote worker commits, use `ertangle_diff` / `ertangle_merge` to fetch its branch, review and merge it.
- **Transfer limits**: only committed branches are sent, and a branch with no common ancestor is refused. Interrupted transfers can be resumed; the receiver's working tree is not touched.
- Messages to an offline host fail at once, with no queueing or retry. There is no broadcast, and task boards are not shared across hosts (refer to tasks as `task@host`).

| Key (`[cross_host]`, global only) | Default | Meaning |
| --- | --- | --- |
| `host_name` | machine host name | Name this host presents to others |
| `max_hops` | `4` | Maximum relays of a message (loop guard) |
| `rate_limit_per_min` | `30` | Messages per minute per remote host (send and receive) |
| `max_transfer_bytes` | 500 MB | Largest single transfer |
| `staging_cap_bytes` | 2 GB | Receiver's staging space limit |
| `staging_dir` | `<state dir>/xfer` | Staging directory |
| `xfer_retry_attempts` | `5` | Automatic retries before a manual resume is needed |
| `staging_ttl_hours` | `24` | How long a stalled transfer is kept |

### Managing & Revoking

| Action | CLI | TUI `:remotes` Inbound tab |
| --- | --- | --- |
| List | `ertangle xhost hosts` | `Tab` switches tabs, `r` refreshes |
| Revoke / restore | `ertangle xhost revoke\|unrevoke <host>` | `v` |
| Full control | `ertangle xhost peer <host> full-control on\|off` | `f` |
| Forget (must pair again) | `ertangle xhost forget <host>` | `x`, then `y` to confirm |

Revoking and forgetting cut both directions on the machine where you run them: revoking also disables the saved `[remotes]` entry (restoring enables it again), and forgetting deletes it. Do the same on the other machine to remove its records. Revoking and forgetting drop the host's connections at once. Forgetting deletes only the token file created by pairing; a `token_file` you set yourself is kept. The Web Review page can only revoke. Query cross-host activity with `ertangle replay --xhost`.

A host using the shared `remote.token` has no key of its own and is known only by the name it claims, so a token holder can use another name. To shut it out for good, replace `remote.token`.

---

## Development & Pre-commit Verification

```bash
make setup-hooks   # Installs .git/hooks/commit-msg (light checks on worker worktrees)
make pre-commit    # Runs cargo fmt, cargo clippy --all-targets -- -D warnings, and i18n-check
```
