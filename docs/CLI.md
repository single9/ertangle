# CLI, MCP Tools & Supported Agents Reference

[English](CLI.md) | [繁體中文](CLI.zh-TW.md)

Complete command-line interface, injected MCP collaboration tools, polyglot agent efficiency tools, and native agent protocol details for `ertangle`.

---

## Supported Agents & Native Protocols

Each agent communicates via its official, native structured interface without external wrappers:

| Agent | Native Protocol | Default Launch Command | Transport | Status & Capabilities |
| --- | --- | --- | --- | --- |
| **OpenCode** | ACP | `opencode acp` | `acp` | ✅ Full bidirectional structured mode (streaming, tool calls, permission forwarding, MCP injection) |
| **Antigravity** | ACP | `agy acp` | `acp` | ✅ Full bidirectional structured mode (ACP dialect compatible, MCP injection, quota tracking) |
| **GitHub Copilot** | ACP | `copilot --acp` | `acp` | ✅ Full bidirectional structured mode (streaming, elicitation forms, `session/load` resume, MCP injection; requires `copilot login`) |
| **Claude Code** | stream-json | `claude -p --input-format stream-json --output-format stream-json --verbose` | `stream-json` | ✅ Token streaming, tool calls, cost statistics, 5h/7d quota tracking, MCP injection, granular permission forwarding |
| **Codex** | app-server | `codex app-server` | `app-server` | ⚠️ Handshake & thread verified; sending turns requires `codex login` on the local machine |
| **Universal Fallback** | PTY | Interactive agent CLI | `pty` | ✅ Automatically falls back to PTY pass-through when native protocols are missing or uninstalled |

> [!NOTE]
> - **Codex Authorization**: `codex app-server` protocol is fully implemented, but running turns requires a valid OpenAI login (`codex login`).
> - **PTY Limitation**: In PTY mode, full-screen TUI outputs are stripped of ANSI escape sequences on a best-effort basis. Native structured protocols are strongly recommended.
> - Detailed verification logs and tested agent versions are available in [`VERIFICATION.md`](VERIFICATION.md).

---

## MCP Collaboration Tools (22 Tools, Role-Filtered)

Every structured agent session is automatically injected with a stdio MCP server exposing up to **22 collaboration tools** (filtered by session role and agent kind so workers and non-Claude agents only receive the tools they need):

| Category | Tool Name | Description |
| --- | --- | --- |
| **Self & Peers** | `ertangle_whoami`, `ertangle_peers` | Inspect own session ID, branch, worktree path, quotas, and peer sessions (scoped to current project by default; supports `all_projects`, `project`, and `limit`) |
| **Messaging & Channels** | `ertangle_send`, `ertangle_inbox`, `ertangle_wait`, `ertangle_ask`, `ertangle_subscribe`, `ertangle_unsubscribe` | Send project-scoped or cross-project (`project:target`) direct/channel/broadcast messages, opt into `#topic` channels, non-blocking inbox reads, blocking wait, synchronous Q&A |
| **Task Board** | `ertangle_task_list`, `ertangle_task_create`, `ertangle_task_update`, `ertangle_task_delete` | List (compact `detail_preview` by default; `include_detail: true` for full text), create, assign, delete tasks, specify `depends_on` prerequisites; pass `report` to `ertangle_task_update` (`done`/`blocked`) to atomically send `TASK_DONE` / `TASK_BLOCKED` to the parent session |
| **Spawning & Output** | `ertangle_spawn`, `ertangle_artifact_share`, `ertangle_status`, `ertangle_shell_history` | Spawn sub-agents (supports `task_title` / `task_id` and `channels`), share artifacts (files, branches, diffs), broadcast status summaries, query recent user `!` / `!!` shell history |
| **Interaction, Review & Approval** | `ertangle_question`, `ertangle_review_submit`, `ertangle_approve` | Ask interactive single/multi-select questions, submit structured code review verdicts (`approve` / `request_changes` / `comment`, Reviewer role), forward tool permission approvals (Claude Code only) |
| **Session Control** | `ertangle_kill` | Terminate a session you spawned (or one of its descendants), including a worker on another host. Its worktree is removed if nothing in it is needed, otherwise the reply says why it is kept |
| **Git Operations** | `ertangle_diff`, `ertangle_merge` | Query branch diff vs. main (supports `stat_only`, `paths`, `max_lines`, and auto-folds giant lock/generated files), request worktree merge. Uncommitted changes in the main workspace stay as they are, and a merge that touches the same files is refused with their names |

- **Project-Scoped Bus & Topic Subscriptions**: `*`, `#topic`, and labels are scoped to the current project by default; use `project:target` (e.g., `other-repo:coordinator`, `other-repo:#topic`, `other-repo:*`) for cross-project delivery. `#topic` delivers only to sessions subscribed via `channels` on spawn or `ertangle_subscribe`.
- **Unread Nudge on Idle**: Messages sent to busy agents are buffered without interrupting active turns; once idle, unread messages are consolidated into a single reminder. The same goes for sessions that are starting, waiting for an approval or have queued prompts.
- **Delivery State**: The reply to a direct message says whether the recipient was woken, is busy, waits for its user, is being resumed, or only has it in the inbox. For a recipient on another host it only says that the message was forwarded.
- **Task Dependencies**: Tasks created with `depends_on` stay `blocked` until all prerequisites are `done`, then automatically transition to `todo` and wake their assignee.
- **Mailbox Fallback**: All messages are mirrored to `<repo>/.ertangle/mailbox/<session>.jsonl`.
- **CLI Collaboration Fallback (PTY / Non-MCP Sessions)**: Every spawned session (including PTY fallback sessions) inherits `ERTANGLE_SESSION` and `ERTANGLE_SOCKET`. When `ertangle_*` MCP tools are unavailable or fail, agents can run `ertangle sessions`, `ertangle send`, `ertangle task-update`, and `ertangle status` directly from the shell without extra flags.

---

## Updating

Run `ertangle update` to install the latest version on this machine, then `ertangle restart` when you want the daemon to use it. The update does not ask for confirmation, does not interrupt running sessions, and never calls `sudo`.

In the TUI, `:update` does the same. When the running daemon is older than the installed version, `ertangle update` says so even if there is nothing to install.

It updates the binary you ran, using the way that binary was installed:

| Installed with | What `ertangle update` does |
| --- | --- |
| Install script or manual download | Runs the install script into the binary's directory, with SHA-256 verification |
| `cargo binstall` | Runs `cargo binstall` |
| `cargo install` | Runs `cargo install`, which compiles and takes longer |
| `cargo install --git` | Runs `cargo install --git` with the latest release tag |
| Source build | Changes nothing. Run `git pull` and build again |

Caveats:

- There is no version argument and no downgrade. To install a particular version, run the install script with `VERSION=<tag>`.
- It needs `curl` or `wget`. The install script method also needs `sha256sum` or `shasum`.
- If anything fails, the old binary stays in place and one line states the reason.

## Start at boot

```bash
ertangle autostart on       # start the daemon of this machine at boot
ertangle autostart status   # on or off, when it starts, and the file used
ertangle autostart off      # turn it off
```

These commands always concern this machine, even with `ERTANGLE_REMOTE` set, and never start, stop or restart a daemon. The TUI has the same setting under `:settings`, for the local daemon only: with `ERTANGLE_REMOTE` set or another host selected, use the command line.

| System | What `on` creates | When the daemon starts |
| --- | --- | --- |
| Linux | A systemd user unit, `~/.config/systemd/user/ertangle.service`, and enables linger | At boot, without logging in |
| macOS | A LaunchAgent, `~/Library/LaunchAgents/com.github.single9.ertangle.plist` | At login |

- Sessions that were interrupted resume after the daemon starts and use quota. Turn off **Resume interrupted sessions** in the TUI under `:settings`, or set `[agent_spawn] auto_resume = false`, to prevent it, see [configuration](CONFIG.md).
- If linger cannot be enabled, `on` still succeeds, the daemon starts at login, and the command to run by hand is printed.
- `off` leaves linger enabled, because other services may use it. A running daemon and its sessions are not affected.
- The file records your `PATH`. Run `ertangle autostart on` again after it changes, for example after installing another Node version with nvm, or after moving the ertangle binary.
- API keys, proxy settings and `SSH_AUTH_SOCK` that are only set in your shell are not available to the daemon. On Linux put them in `~/.config/environment.d/`.
- Flags you give `ertangle daemon` by hand are not used. Set `[listen]` and `[web]` in `config.toml`.
- On Linux, stopping the daemon also ends everything it started, including dev servers from `ertangle dev`.
- Linux without a systemd user manager, such as most containers, is not supported.

## CLI Reference

`ertangle` (short alias: `ert`) provides a comprehensive CLI mirroring TUI capabilities:

`ertangle restart` asks for confirmation when it would interrupt sessions, and says how many: those with a turn in progress or waiting for your approval or answer, those that cannot be resumed afterwards, and those with background processes. Idle and sleeping sessions that resume on demand are not counted. If the daemon cannot say, it asks anyway. Without a terminal it refuses unless `--yes` is given.

After installing a new version, the daemon keeps running the old one until you restart it. A request it does not know is answered with its version and a note to restart it (for a paired or remote host, restart the daemon on that host).

```bash
# Session Management
ertangle sessions [--json]                         # List all sessions (alias: ertangle peers)
ertangle whoami [--session <id>] [--json]          # Show current session metadata
ertangle spawn --kind <agent> [--label <label>] [--worktree] [--prompt <prompt>]
ertangle spawn --scratch [--project @<host>] ...    # Run in a throwaway directory, without any project
ertangle resume <session-or-label> ["prompt"]      # Resume an exited session
ertangle update                                    # Install the latest version (see Updating)
ertangle autostart on|off|status                   # Start the daemon at boot (see Start at boot)
ertangle restart                                   # Restart daemon; in-flight sessions resume, idle ones sleep until messaged
ertangle restart --yes                             # Same, without asking (needed in scripts when it would interrupt sessions)
ertangle exec <session> <command...>               # Run shell command in session workspace (alias: ertangle sh)
ertangle handoff <session-or-label> --to <agent> [--note "Handoff notes"]
ertangle sleep <session> ; ertangle wake <session>  # Suspend / wake agent processes
ertangle cancel <session> ; ertangle kill <session> # Interrupt turn / kill process
ertangle rm <session> [--force]                    # Remove exited session record
ertangle prune [--project <path>]                  # Archive merged & ended workers and clean worktrees
ertangle clean [--project <path>] [--yes]          # Remove the shared cargo target (.ertangle/target)

# Multi-Agent Playbooks & Collaboration Reports
ertangle playbook <name> "<goal>"                  # Launch a whole team from a built-in or custom playbook
ertangle export <session> [--tree] [--diff] [-o <path>] # Export a Markdown report (-o omitted prints to stdout)

# Prompts & Queue
ertangle prompt [--queue | --now] <session-or-label> "prompt text"
ertangle queue <session-or-label> [--clear]        # View or clear prompt queue

# Worktree & Code Review
ertangle worktrees                                 # List all managed git worktrees
ertangle diff <session-or-label> [--stat] [--max-lines <n>] [paths...] # View git diff for a session
ertangle review <session-or-label> --location <file>:<line> "Review comment"
ertangle merge <session-or-label> [--dry-run] [--resolve] # Merge session branch back to main (resolve conflicts, see [git].auto_resolve_conflicts)
ertangle pr <session-or-label> --title "PR title"  # Create GitHub Pull Request via gh
ertangle gc [--session <id>]                       # Clean up merged worktrees safely

# Polyglot Agent Efficiency Tools (Rust / Node / Vite / .NET Core / Python / Godot)
ertangle check [--cwd <dir>] [--stack <auto|rust|node|dotnet|python|godot>] [--quick] [--max-lines <n>] [--json]
ertangle outline [paths...] [--max-depth <n>] [--json]
ertangle dev start [--cwd <dir>] [--port <port>] [--timeout-secs <n>] [--json] [-- <cmd...>]
ertangle dev status [--cwd <dir>] [--json]
ertangle dev stop [--cwd <dir>] [--json]

# Cross-Agent Messaging, Channels & Tasks
ertangle send --to <target> "message content"      # Send message (supports project:target, --channel, --broadcast)
ertangle subscribe <channels...>                   # Subscribe session to #topic bus channels
ertangle unsubscribe <channels...>                 # Unsubscribe session from #topic bus channels
ertangle inbox [--session <id>]                    # Read session inbox
ertangle tasks                                     # List tasks and dependency states
ertangle task "Task title" [--assignee <label>] [--depends-on <id>]
ertangle task-update <id> --status <status>        # Update task status (todo/doing/blocked/review/done)
ertangle status "one-line status"                  # Broadcast one-line progress update (reads ERTANGLE_SESSION/ERTANGLE_SOCKET)

# Agent Skills
ertangle skill install [targets...]                # Install built-in ertangle-ade skill (auto-detects or claude/agents/codex/opencode/all)
ertangle skill uninstall [targets...]              # Uninstall ertangle-ade skill from target agent directories
ertangle skill show                                # Print embedded SKILL.md

# Cost, Quota & Event Replay
ertangle quota [--json]                            # Query account quotas and reset times
ertangle cost [--by-project] [--json]              # Breakdown token, context, and USD spend (per session or per project)
ertangle stats [--since 24h] [--by agent|role|model|session] [--limit <n>] [--log <path>] [--json]  # Summarize token, cache hit rate, and USD usage from events.jsonl. IdleCW: cache writes of turns that started after 60+ idle minutes
ertangle budget <session-or-label> <amount>        # Set or raise the cost limit (USD) and resume a stopped session
ertangle budget <session-or-label> --tokens 30M    # Same for the token limit of agents without USD reporting (0 = unlimited)
ertangle replay [--since <seq>] [--json]           # Audit and replay events.jsonl
ertangle replay --xhost [--host <h>] [--project <p>]  # Cross-host audit trail (messages, transfers, rejections; sizes and hashes only)

# Remote Daemon, Multi-Host & Web Version Support
ertangle daemon --listen tailscale                 # Start daemon bound to Tailscale WireGuard IP
ertangle daemon --listen 127.0.0.1:7420            # Start daemon listening on TCP (auto-generates token)
ertangle daemon --web tailscale                    # Start Web version and print terminal QR code (default port 7421)
ertangle daemon --web tailscale --web-port 8080    # Start Web version with custom port (8080)
ertangle daemon info                               # Print current Tailscale IP, token, and connection examples
ertangle --remote tailscale                        # Connect to local Tailscale daemon
ertangle --remote workstation:7420 --remote gpu:7420 # Aggregate multiple remote hosts into a single TUI
ertangle completions <bash|zsh|fish>               # Generate shell completion script

# Cross-Host Pairing & Hosts (settings are global-only, see docs/CONFIG.md)
ertangle hosts [list] [--json]                     # Paired hosts: enabled, connected, last seen
ertangle hosts status                              # This host's public key and connected Web devices
ertangle hosts pair <name> <host:port>             # Pair by typing the 6-digit code shown on the peer; no token copying
ertangle hosts pair <name>                         # Pair a host already known by name
ertangle hosts disable <host>                      # Keep the record but drop its connections and refuse it
ertangle hosts enable <host>                       # Undo disable
ertangle hosts forget <host>                       # Delete the host and its key (it must pair again)
ertangle hosts rename <old> <new>                  # Change a host's local alias (pairing stays)

ertangle web qr                                    # One-time pairing link and QR code for a phone (5 minutes)
ertangle web devices                               # Paired Web devices
ertangle web revoke <name|id>                      # Revoke a device and close its connections
```

---

## Token Economy & Polyglot Agent Efficiency

- **Low-Token Verifier (`ertangle check`)**: Auto-detects Rust, Node/Vite, .NET Core, Python, and Godot (`project.godot`), strips ANSI codes, collapses stack noise, deduplicates diagnostics, and caps output lines (`--quick`, `--max-lines`, `--json`). Rust checks sharing a cargo target directory are queued; set `ERTANGLE_CHECK_LOCK_TIMEOUT` (seconds, default: wait forever) to limit the wait.
- **Code Skeleton Extraction (`ertangle outline`)**: Extracts symbol outlines with exact `L<start>-L<end>` ranges for `.rs`, `.ts`/`.tsx`/`.js`/`.jsx`/`.vue`, `.cs`, `.py`, `.gd`, `.tscn`, and `.gdshader` files without dumping whole files.
- **Non-Blocking Dev Server (`ertangle dev`)**: Picks a free local port, runs the dev server in its own process group with log capture (`.ertangle/dev-<port>.log`), and returns the URL/PID immediately once ready.
- **Scoped Diff & Generated File Folding**: Automatically folds giant lock/generated files (`Cargo.lock`, `package-lock.json`, `*.Designer.cs`, `*ModelSnapshot.cs`, Godot `*.import`/`*.uid`, and long `Packed*Array(...)` lines) unless explicitly listed in `paths`.
- **Shared Worktree Dependencies**: Shares `<repo>/.ertangle/target` (`CARGO_TARGET_DIR`) and symlinks untracked `node_modules`, `.venv`, `.env*`, and Godot `.godot/imported` into worktrees without polluting `git status`.
