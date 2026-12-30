<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/logo-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/images/logo-light.svg">
  <img src="docs/images/logo.svg" alt="ertangle logo" width="96">
</picture>

# ertangle

[![Crates.io](https://img.shields.io/crates/v/ertangle.svg)](https://crates.io/crates/ertangle)
[![Crates.io Downloads](https://img.shields.io/crates/d/ertangle.svg)](https://crates.io/crates/ertangle)
[![GitHub Release](https://img.shields.io/github/v/release/single9/ertangle.svg)](https://github.com/single9/ertangle/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

[English](README.md) | [繁體中文](README.zh-TW.md)

[Website](https://ertangle.single9.net/) | [Docs](https://ertangle.single9.net/docs/getting-started/)

**Orchestrate multiple coding agents concurrently in your terminal—each in its own Git worktree, collaborating over MCP, reviewed and merged from one keyboard-driven TUI.**

Run **Claude Code**, **Antigravity (Gemini)**, **OpenCode**, and **Codex** side by side on the same repository without file conflicts, vendor lock-in, or heavy Electron IDEs (lightweight native Rust daemon).

https://github.com/user-attachments/assets/ead0f695-d0aa-42f3-a4aa-cbc8509b4913

![ertangle TUI Overview: Multi-Agent Session Tree, Live Streaming, and Flow Topology](docs/images/tui-overview.png)

---

## What Makes ertangle Different?

- **Multi-Vendor Multi-Agent Collaboration**: Mix Claude Code, Antigravity, OpenCode, and Codex in one team. Every structured session receives a built-in **22-tool MCP server** so a Coordinator can create dependency-aware tasks, spawn isolated Workers, exchange messages, and wait for results autonomously.
- **Zero-Conflict Worktrees + Inline Review & Safe Merge**: Every worker runs in its own `git worktree` (`ertangle/<session>`). Inspect colored diffs live in the TUI, press `c` on any line to send review feedback back to the agent, discard unwanted hunks with `X`, and merge safely with `M` (or delegate conflict resolution to the worker via `:merge --resolve`). Uncommitted changes in your main workspace stay in place, and the merge is refused only when it touches the same files or would commit your staged changes. `ertangle clean` frees the disk space of the Cargo target shared by the worktrees. With `[review]` enabled, a finished task is reviewed automatically (by a different agent when one is available) before it may merge. With `[review.suggest]`, large changes or chosen paths make the coordinator ask you about a review before merging.
- **Approvals You Can Judge**: In the default `auto` mode agents work without asking for routine operations, and ertangle asks you before those that are hard to undo: force pushes, SSH key access, and deleting directories outside the project. The prompt shows the whole command or file change and why it needs approval. Each of these can be set to ask, allow or deny in `:settings`.
- **Quota Awareness & Cross-Agent Handoff**: Track real-time `5h / 7d` quotas across accounts. When one provider nears its limit, hand off the exact same worktree, branch, and synthesized briefing to another agent (`:handoff`)—messages to the old session automatically forward to the successor. A session that reaches its usage limit stops, tells its Coordinator, and can be resumed with a higher limit (`:budget`). A session that runs out of provider quota keeps its tasks and messages, and resumes by itself after the reset. The TUI shows each session's prompt-cache hit rate and warns when the cache has gone cold, `ertangle stats` sums up tokens and cost per agent, role, model or session, and each role can have its own context cap and allowed models.
- **Detachable Daemon, Multi-Host Aggregation & Mobile Web PWA**: Lightweight native Rust + Ratatui build. Detach with `q` and agents keep running; a project strip in the first row of the header shows how many sessions of each project are waiting for you, failed or running, `Space 1`–`Space 9` or `,` / `.` switch projects, and `w` jumps to the next pending prompt across projects and hosts; press `Space w` to pop up a terminal QR code and approve permissions, answer agent questions, or merge diffs from your phone.
- **Open Files From the Transcript**: Click a link or file path in a message to open it. Source code, including code blocks in messages, is syntax highlighted, and images are shown in the terminal. The web version opens files and images too.
- **Cross-Host Collaboration**: Pair two machines once with a 6-digit code, instead of copying tokens, and both directions work. Once paired, one TUI shows and controls the sessions of the other machine (`:hosts` manages paired hosts), and workers can be spawned on it. Connections are encrypted with Noise, and you can disable or forget hosts at any time. For work that needs no code, `ertangle spawn --scratch --project @host` runs an agent in a throwaway directory. See the [CLI](docs/CLI.md), [TUI guide](docs/TUI-GUIDE.md#cross-host-pairing) and [configuration](docs/CONFIG.md) docs.

```text
You (TUI / CLI / Mobile PWA)
  └─► Coordinator (main checkout · plans & tracks shared MCP task board)
        ├─► Worker A (claude  · worktree @ertangle/ses_a1) ──┐
        └─► Worker B (gemini  · worktree @ertangle/ses_b2) ──┴─► Inline Diff Review (c) ─► Safe Merge (M)
```

---

## Quick Start

### 1. Install

```bash
# Quick install script (Linux x86_64/arm64, macOS arm64/x86_64; SHA-256 verified, installs ertangle + ert alias)
curl -fsSL https://raw.githubusercontent.com/single9/ertangle/main/install.sh | sh

# Or install from crates.io
cargo install ertangle
```

<details>
<summary>Other installation methods (cargo-binstall, manual binary, git, build from source, shell completions)</summary>

**Prebuilt binary via `cargo-binstall`**
```bash
cargo binstall ertangle
```

**Manual download from [Releases](https://github.com/single9/ertangle/releases/latest)**
```bash
curl -fsSL https://github.com/single9/ertangle/releases/latest/download/ertangle-linux-x86_64.tar.gz | tar -xz
install -m 755 ertangle-linux-x86_64 ~/.local/bin/ertangle
```

**Install directly from git**
```bash
cargo install --git https://github.com/single9/ertangle
# Pin a release tag:
cargo install --git https://github.com/single9/ertangle --tag v1.7.0
```

**Build from source**
```bash
git clone https://github.com/single9/ertangle && cd ertangle
make install                  # installs to ~/.local/bin/ertangle + ert symlink
make install-completions      # installs bash / zsh / fish completions
```

</details>

**Update**
```bash
ertangle update               # installs the latest version the same way you installed it
ertangle restart              # applies it to the running daemon
```

`ertangle update` never restarts the daemon, so running sessions are not interrupted. A build from source is left unchanged. See the [CLI reference](docs/CLI.md#updating) for details.

To have the daemon start when the machine boots (at login on macOS), run `ertangle autostart on`, see [Start at boot](docs/CLI.md#start-at-boot).

While a TUI is open, ertangle checks for a new version at most once a day and shows a notice in the status bar. Turn it off in `:settings` or with `[update] check = false`, see [configuration](docs/CONFIG.md#new-version-check-update-global-only).

### 2. Run in Any Git Repo

```bash
ertangle   # or short alias: ert
```

The resident daemon starts automatically in the background. Inside the TUI:
- Press **`n`** to spawn an agent (or run **`:playbook coord-review <goal>`** to launch a multi-agent team).
- Press **`F`** to open **Flow** or **`g`** to open **Diff**, and **`Tab`** to return to **Overview**.
- Press **`Space`** for the Helix-style which-key menu, **`:`** for ertangle commands, or **`/`** for the selected agent's own slash commands (`Tab` completion on both).

| Key | Action |
| --- | --- |
| `n` | Spawn a new session (pick Agent, Model, Role, Worktree, Effort) |
| `i` / `Enter` | Send a prompt (supports `@file` fuzzy attach, `!<cmd>` shell exec, `Alt-Enter` queue) |
| `S` | Interrupt the current turn and deliver pending prompts now |
| `a` / `A` / `d` | Approval request: allow once / don't ask again in this session / deny (`v` expands a long request) |
| `F` / `g` / `Tab` | Open Flow / open Diff / return to Overview |
| `Space g w` / `Space v k` | Open the Worktrees / Tasks view |
| `c` / `M` / `G` | (Diff) Inline review comment / Safe merge to main / GC merged worktrees |
| `Space s m` | Fuzzy model switcher for the active session |
| `,` / `.` / `Space 1`–`9` | Previous / next project of the project strip / Switch straight to the project with that number |
| `w` / `:hosts` | Jump to next pending approval/question across projects & hosts / Manage paired hosts |
| `Space w` / `Space ,` | One-time mobile pairing QR code / Settings panel |
| `q` | Detach TUI (daemon and agents keep running) |

---

## Supported Agents

`ertangle` talks directly to each agent's **native structured protocol** (no screen-scraping wrappers), with automatic PTY fallback:

| Agent | Protocol | Highlights |
| --- | --- | --- |
| **Claude Code** | `stream-json` | Streaming, tool calls, cost & 5h/7d quota tracking, MCP injection, granular approval forwarding |
| **Antigravity** | `acp` | Full bidirectional ACP, MCP injection, multi-model pool quota tracking |
| **OpenCode** | `acp` | Full bidirectional ACP, tool calls, permission forwarding, MCP injection |
| **GitHub Copilot** | `acp` | Full bidirectional ACP (`copilot --acp`), MCP injection, elicitation forms, session resume |
| **Codex** | `app-server` | Structured protocol & thread resume (requires `codex login`) |
| **Any CLI Agent** | `pty` | Automatic PTY pass-through fallback |

See [`docs/CLI.md`](docs/CLI.md) for launch commands and [`docs/VERIFICATION.md`](docs/VERIFICATION.md) for real-world compatibility notes.

---

## More Screenshots

<details>
<summary>Grid, Task Board, Inline Diff Review & Quota Monitor</summary>

### Grid: Four Sessions at Once (`:grid`)
![ertangle Grid View](docs/images/tui-grid.png)

### Shared Task Board with Dependencies (`Tasks` tab)
![ertangle Task Board](docs/images/tui-tasks.png)

### Git Diff & Inline Review Comments (`Diff` tab)
![ertangle Diff & Inline Review](docs/images/tui-diff-review.png)

### Agent Quota Monitor (`:quota`)
![ertangle Quota Monitor](docs/images/tui-quota.png)

</details>

---

## Documentation

- [**TUI User Guide & Walkthrough**](docs/TUI-GUIDE.md) — Layouts, Coordinator + Worker walkthrough, full keybindings cheat sheet, and `:command` reference.
- [**CLI, MCP Tools & Polyglot Efficiency**](docs/CLI.md) — Full CLI commands, 22 MCP collaboration tools, `ertangle check` / `outline` / `dev`, and supported agent protocols.
- [**Configuration, Security, Remote & Web**](docs/CONFIG.md) — `config.toml`, `policy.toml`, environment variables, Tailscale multi-host aggregation, and Mobile Web PWA.
- [**Architecture Design**](docs/DESIGN.md) · [**Verification Logs**](docs/VERIFICATION.md) · [**Maintaining Guide**](docs/MAINTAINING.md)

---

## License, Acknowledgements & Name Origin

- **License**: [MIT License](LICENSE).
- **Acknowledgements**: Inspired by [Orca](https://github.com/stablyai/orca) (MIT); independently implemented from scratch.
- **Name Origin**: `ertangle` ("er-tangle") combines **ER** (Einstein–Rosen bridge) and **entangle** (ER=EPR)—each agent lives in its own universe (a Git worktree) and connects through entanglement (the MCP message bus). Sibling project of [erbridge](https://github.com/single9/erbridge).
