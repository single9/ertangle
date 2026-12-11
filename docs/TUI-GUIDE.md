# TUI User Guide & Walkthrough

[English](TUI-GUIDE.md) | [繁體中文](TUI-GUIDE.zh-TW.md)

Complete keyboard, mouse, command-line, and multi-agent workflow guide for the `ertangle` TUI.

---

## Layouts and Views

- **Layout Modes**: On wide terminals (`>= 130` cols), `ertangle` automatically expands to a **Three-pane** layout (compact `Project (N)` switcher + `Sessions` on the left, main view in the center, and right split with `Flow` graph on top and `Bus / Tasks` below). Press `L` to pin and cycle through **Two-pane**, **Tabs** (top session tabs + center), and **Three-pane**; run `:layout auto` to restore adaptive sizing, and press `b` to toggle the right pane between `Flow + Bus` and `Project`.
- **Center Views**: Press `Tab` (or `F` for Flow) to cycle across the main views:
  1. **Overview**: Real-time streaming transcript with Markdown rendering (headers, lists, tables, code blocks).
  2. **Diff**: Real-time colored Git Diff view with inline review comments and hunk discard.
  3. **Worktrees**: List of all managed Git Worktree paths and disk states.
  4. **Tasks**: Collaborative task board grouped by status (`doing`, `review`, `todo`, `blocked`, `done`) with dependency markers (`⧗`). Press `Enter` to jump to the assignee's session.
  5. **Flow**: Orthogonal 90-degree node graph with packet animation showing real-time Coordinator/Worker topology and message flow.
- **Theme & Appearance**: Press `Space ,` to open Settings, then go to `Interface -> Theme` to switch themes (global-only). Browsing the Theme submenu previews live; `Enter` saves to global `config.toml`, and `Esc` restores the previous theme. You can also run `:theme` to show the current theme and available names, or `:theme <name>` to apply one directly (with Tab completion). Built-in presets: `amber` (default), `monochrome`, `tokyo-night`, `catppuccin-mocha`, `light`, `ansi`; custom themes can be loaded from `~/.config/ertangle/themes/<name>.toml` (see [CONFIG.md](CONFIG.md#tui-theme-tui-global-only)).
- **Help & Overlays**: The Help overlay (`?` / `:help` / `Space ?`) is organized by category tabs and supports live `/` search; long overlay content (including the Help overlay) uses a subtle monochrome scrollbar.
- **Version Identification**: Both `ert --version` and the TUI status bar display `v<semver>+<short_hash>` for easy build identification.

---

## Multi-Host Sidebar: Scope and Host Tree

When two or more hosts are connected, the left sidebar offers two complementary views, toggled with `S` or `:sidebar [scope|hosts]`. The choice is persisted in `[tui].sidebar_mode` (see [CONFIG.md](CONFIG.md#configuration-file-configtoml)).

### Scope mode (default)

Scope mode filters the sidebar with an orthogonal `(Project × Host)` selector shown in the top `Scope` box:

- **`p`** opens the logical project picker (`全部專案` plus aggregated logical projects); selecting one narrows the sidebar to that project across hosts.
- **`P`** toggles between the current project and all projects, preserving the host filter.
- **`H`** cycles the host filter (`all → local → remote… → all`). You can also click the host pills in the top Header to toggle `host_filter` directly.

Logical projects are resolved per session root by consulting `[cross_host.project_map]` first and falling back to the directory basename, so identically named projects aggregate across hosts.

- With a single project selected, sessions render as a flat list (no duplicate project header).
- With all projects selected, sessions are grouped by logical project across the matching hosts, and remote sessions carry a right-aligned cyan `@host` tag.
- A worker spawned on another host (`project@host`, `@host`, scratch) is listed under the local session that spawned it and follows that parent's project scope. While its host is not connected, a dimmed `label@host` row stands in: its contents cannot be viewed, but it can still be killed.
- The other direction (a session another host spawned on this one): while live it is listed whatever the project scope is, tagged with the spawner's `@host` unless the row already carries an `@host` tag.
- Offline or empty hosts are omitted from the left list; they remain visible in the Header, `:remotes`, and Host Tree mode.
- `Ended (N)` honours the same `(project × host)` scope.

### Host Tree mode

Press `S` or run `:sidebar hosts` to switch to a full `Host → Project → Session` topology that ignores the `(project × host)` filter. It hides the `Scope` box and also lists offline hosts plus per-host `Ended (N)` sub-folds. Run `:sidebar scope` (or press `S` again) to return to Scope mode with the previous filters restored.

In either mode the Header's left project badge mirrors the active scope; in Host Tree mode it reads `全部主機`.

---

## Walkthrough: Coordinator + Worker Multi-Agent Collaboration

For medium-to-large features spanning multiple modules, you can spawn a **Coordinator** session that decomposes requirements, schedules tasks with dependencies on the shared board, and spawns multiple isolated **Worker** sessions in dedicated Git Worktrees—while you review and merge everything from a single TUI.

### Step 1: Launch the Coordinator (Choose Any Method)

**Method A: Interactive TUI Spawn (Recommended)**
1. Press **`n`** in the TUI and select an agent (e.g., `claude` or `opencode`).
2. In the prompt input step, press **`Ctrl-R`** to switch the role to **`coordinator`** (leave Worktree off via `Ctrl-T` so the coordinator stays on the main checkout).
3. Enter the goal prompt:
   ```text
   Act as Coordinator to deliver the "JWT Login Authentication" feature:
   1. Use ertangle_task_create to create three tasks:
      - T1: Implement /api/login endpoint and JWT middleware in backend
      - T2: Build login form and error handling in frontend
      - T3: Write end-to-end integration tests (set depends_on to wait for T1 and T2)
   2. Use ertangle_spawn to launch two worktree-isolated workers (worker-backend and worker-frontend) in parallel for T1 and T2.
   3. Call ertangle_wait to await their TASK_DONE reports, then assign or wake a worker to complete T3.
   ```

**Method B: One-Line TUI Command**
```text
:spawn --role coordinator claude:sonnet "Decompose the JWT login feature, create tasks on the board, and spawn two worktree workers for backend and frontend in parallel."
```

**Method C: Launch a Built-in Playbook**
```text
:playbook coord-review Implement JWT login authentication across backend and frontend
```
(Or press `Space s b` to pick from `coord-review`, `tdd-pair`, `dual-review`, or your custom playbooks.)

### Step 2: Watch Autonomous Multi-Agent Execution

Once submitted, the agents coordinate over the MCP bus automatically:

```text
[Coordinator: coord] (main checkout, planning & orchestration)
   ├── 1. Calls ertangle_task_create (T1, T2 = todo; T3 = blocked via depends_on)
   ├── 2. Calls ertangle_spawn to launch isolated workers
   │
   ├─► ↳ [worker-backend]  (branch @ertangle/ses_a1 · .ertangle/wt/ses_a1)
   │      ├── Calls ertangle_task_update(T1, status="doing")
   │      ├── Edits src/auth.rs and runs unit tests
   │      └── Calls ertangle_task_update(T1, status="done", report="Implemented /api/login")
   │
   └─► ↳ [worker-frontend] (branch @ertangle/ses_b2 · .ertangle/wt/ses_b2)
          ├── Calls ertangle_ask(peer="worker-backend", "QUERY: Exact JSON schema for 401?")
          ├── Edits web/login.ts and form validation
          └── Calls ertangle_task_update(T2, status="done", report="Added login form")
```

- **Left Sessions Pane**: Displays parent-child hierarchy (`↳ worker-backend [worker]`), worktree branch names, and active tool indicators.
- **Center Tasks View (`Tab`)**: Shows T1 and T2 in `doing`. As soon as both T1 and T2 reach `done`, the daemon automatically unlocks T3 from `blocked` (`⧗`) to `todo` and wakes its assignee.
- **Token-Efficient Protocol**: Inter-agent messages follow a strict English protocol (`TASK_DONE`, `TASK_BLOCKED`, `QUERY:`, `ANSWER:`) with zero pleasantries—once a worker sends `TASK_DONE`, it terminates its turn immediately.

### Step 3: Review Diffs, Resolve Conflicts & Merge Safely

1. **Inspect & Comment on Diffs**: Select `worker-backend` with `j` / `k` and press **`Tab`** to open the **Diff View**.
   - Jump between files with `(` / `)` and fold reviewed files with `Enter`.
   - Press **`c`** on any line to leave an inline review comment—routed back to the worker to fix.
   - Press **`X`** (`:discard`) on any unwanted debug hunk to revert it directly without spending another agent turn.
2. **Merge & Delegate Conflicts**:
   - Press **`M`** (`:merge`) on `worker-backend` to auto-commit and merge into `main`.
   - On conflict, run **`:merge --resolve`** (or press `Space g r`): `main` stays clean while conflict markers are placed inside the worker's isolated worktree, prompting the worker to resolve and re-verify tests.
3. **Clean Up & Export Report**:
   - Press **`G`** (`:gc`) to clean up completed and merged worktrees.
   - Run **`:export`** on the coordinator session to export a full Markdown report to `.ertangle/exports/` and copy it to your clipboard via OSC 52.

---

## Keybindings Cheat Sheet

### Navigation, Menu & Core Actions

| Key | Action |
| --- | --- |
| `Space` | Open **Which-key menu** (`s` session, `g` git, `v` view, `m` message, `?` help) |
| `:` or `/` | Open **Command-line** (supports `Tab` completion) |
| `!` | Enter **Shell Command mode** (run shell commands directly in the selected session's workspace `!<cmd>`) |
| `n` | Create new session (select Agent, Model, input Prompt; supports `Ctrl-R` for Role, `Ctrl-T` for Worktree, `Ctrl-F` for Effort; pressing `n` on a project header spawns on that host with `cwd` set to the project root, or on a host stub using `[remotes.<name>].default_cwd` / known remote cwd; in Host Tree mode `n` on a `Host` or `Project` header targets that host or root) |
| `i` / `Enter` | Focus input box to send prompt (supports `@peer` and `#channel` routing) |
| `j` / `k` or `↑` / `↓` | Select the project switcher (`Project`), project headers / host stubs (Host Tree mode), sessions (`Sessions`), and ended fold (`Ended`) with per-host sub-folds in the left sidebar; moving the cursor never changes the `Scope` filter; move line cursor in Diff; select task in Tasks view |
| `p` (or click `Project (N)`) | Open the wide mouse-enabled **Project Picker** overlay (All Projects + active-first, recency-sorted projects across all connected hosts with `@host` tags on remote entries, display-width-aligned styled rows, live/total counts, search filter, scrollbar, click to switch, wheel to scroll, `Ctrl-D` / `Delete` to remove inactive local projects into `[tui].hidden_projects`, click outside to close; `Ctrl-B` / `:project open` stay local-only). In multi-host Scope mode, selecting a logical project sets the `Scope` project across hosts. Launching without `--project` in an unknown directory prompts to confirm opening it or choosing another (with a warning for `$HOME` / system roots) |
| `l` / `→` / `h` / `←` / `Space` | Expand (`l` / `→`) or collapse (`h` / `←`) project headers, host stubs (Host Tree mode; offline remotes auto-collapse unless toggled manually), the ended fold (`▸ Ended (N)`), or per-host ended sub-folds in the sidebar (`Space` toggles) |
| `w` | Jump to the next pending approval or question (`⏸N` badge) across all projects and connected hosts (auto-switches host and widens `here` scope to `all` if needed) |
| `[` / `]` | Jump to previous / next session |
| `Ctrl-K` | **Jump-Anywhere**: Fuzzy search and jump to any session |
| `Space s m` (or `:model`) | Open the **Model Picker** for the selected session (type any substring/subsequence to filter, `Enter` to switch) |
| `Space ,` (or `:settings`) | Open **Settings panel** (press `s` to toggle Global / Project `.ertangle/config.toml` scope, `Del` to clear project override; configure default Agent, Worker order, Model, Effort, Auto-compact, Delegation, Keep-Awake, Web support, `[review]` auto code review, etc.) |
| `Space w` (or `:web qr`) | Display a **one-time Web pairing link & QR Code** popup (valid 5 minutes, single use; the popup shows the time left, `r` issues a fresh code, `c` copies; `:web copy` copies without the popup) |
| `q` / `Q` | `q` exit TUI (daemon and agents keep running); `Q` stop daemon (same as `:shutdown`) |

**Auto code review settings** (`:settings`, tab `2: Spawn & Git`; see [`[review]`](CONFIG.md#automatic-code-review-review)):

| Item | Key | Values |
| --- | --- | --- |
| Auto-review trigger | `review.mode` | `off` → `on_review` → `on_task_done` → `on_turn_with_diff` |
| Spawn a Reviewer if none is live | `review.spawn_if_missing` | `on` / `off` |
| Require approval before auto-merge | `review.gate_merge` | `on` / `off` |
| Max rework rounds | `review.max_rounds` | `1`–`5` |

### Transcript, Search & Clipboard

| Key | Action |
| --- | --- |
| `t` | Toggle transcript mode: Markdown rendering ↔ Raw text (the Transcript title bar also displays the session's current `@branch` when in a git repo) |
| `T` (or `:thoughts`) | Toggle agent thought lines (`⋯`, folded by default with animated live spinner) |
| `O` (or `:tools`) | Fold / unfold tool calls (consecutive successful calls are folded by default) |
| `f` (or `:find <text>`) | **Incremental search** in transcript or diff (`Enter`/`↓` next, `↑` previous, `Esc` exit) |
| Mouse Drag | Select text in center pane; release to copy via **OSC 52** |
| Click File Link / Path | Open the centered **File Preview** overlay for `file://` links, schemeless Markdown links, and plain/backticked paths (supports `#L<start>-L<end>` and `:line` suffixes; Markdown files default to Rendered view and toggle Rendered/Raw with `r`/`m`; `j`/`k`/`Ctrl+d`/`Ctrl+u`/`PgUp`/`PgDn`/`g`/`G` scroll, `y` copy path, `o` open externally, `Esc`/`q` or click outside to close) |
| Mouse Wheel | Scroll `Sessions` when over the left sidebar, scroll picker lists when a picker overlay is open, or scroll the center pane |
| `Y` (or `/copy`) | Copy current center pane content (excluding borders and sidebars) |
| `F2` | Toggle mouse capture mode (disable to use native terminal selection, or use `Shift`+Drag) |
| `PgUp` / `PgDn` | Scroll transcript up / down (pauses auto-scroll) |
| `Home` / `End` | Jump to top / jump to bottom and resume auto-following (`▼ follow`) |
| `P` | Toggle project scope: Current project only (`here`) ↔ All projects (`all`). In multi-host Scope mode this toggles the `Scope` project while preserving the host filter; `⏸N` badges surface pending items in other projects/hosts |
| `H` | (Multi-host) Cycle the host filter: all hosts → local → each remote → all hosts. Switch from Host Tree to Scope and apply when needed |
| `S` | (Multi-host) Toggle the sidebar between **Scope** and **Host Tree** modes (persisted in `[tui].sidebar_mode`; also `:sidebar [scope|hosts]`) |

### Prompt Input & Queuing

| Key / Syntax | Description |
| --- | --- |
| `!<cmd>` | **Execute Shell Command in Session Workspace** (runs directly without agent intervention, e.g. `!cargo test`; or press `!` in Normal mode) |
| `@filename` | **Fuzzy file attachment**: Type `@` to fuzzy search repo files; auto-attaches text (up to 256 KB) or images (up to 5 MB) |
| `Ctrl-V` | Paste image from system clipboard, also in Normal mode (Linux: `wl-paste` or `xclip`; macOS: `pngpaste` or built-in `osascript`) |
| Drag & Drop | Drag files from file manager into terminal to auto-insert `@path` |
| `Shift-Enter` / `Ctrl-Enter` / `Ctrl-J` | Native newline in prompt input (via Kitty keyboard enhancement with `Ctrl-J` fallback; expands up to 8 lines) |
| `Option` / `Cmd` editing shortcuts | Supports macOS / readline cursor & delete shortcuts (`Option+Left/Right`, `Option+Backspace` / `Ctrl-W`, `Option+Delete`, `Cmd+Left/Right/Backspace`, `Ctrl-K`) |
| Stopped-session send prompt | Confirms before sending a prompt to an exited, failed, or sleeping session, automatically resuming/waking it (preserving draft on cancel) |
| `Alt-Enter` | **Queue prompt**: If session is busy, queues in daemon to send automatically when idle |
| `↑` / `↓` | Cycle command and prompt input history (persisted across restarts) |

### Spawn Mode Shortcuts (Creating Sessions)

| Key | Description |
| --- | --- |
| `Ctrl-R` | Cycle role: `worker` ↔ `coordinator` ↔ `reviewer` (customizes injected prompt per role) |
| `Ctrl-T` | Toggle dedicated Git Worktree branch |
| `Shift-Tab` | Cycle permission policy: default (config) ↔ `ask` ↔ `auto` ↔ `bypass` |
| `Ctrl-F` | Cycle reasoning effort: default ↔ `low` ↔ `medium` ↔ `high` ↔ `max` |

### Review, Git & Session Lifecycle

| Key | Action |
| --- | --- |
| `{` / `}` | (Diff view) Jump to previous / next hunk (`@@`) |
| `(` / `)` (or `<` / `>`) | (Diff view) Jump to previous / next file (`diff --git`) |
| `Enter` / `v` | (Diff view) Fold / unfold the file at cursor |
| `e` | (Diff view) Open file at cursor line in `$EDITOR` |
| `X` (or `:discard`) | (Diff view) Revert the hunk or entire file at cursor (press `X` again or `:discard!` to confirm) |
| `c` | (Diff view) Leave review comment on cursor line and route back to agent |
| `M` | Safely merge selected session's worktree branch into main (`:merge --dry-run` to preview, `:merge --resolve` to delegate conflicts) |
| `G` | Clean up (GC) completed and merged worktrees |
| `z` | Toggle session pause (`SIGSTOP`) and wake (`SIGCONT`) |
| `x` | Interrupt current agent turn (Cancel) |
| `K` | Force kill selected agent child process (Kill) |
| `a` / `A` / `d` | Permission request: Allow once / Always allow for this turn / Deny |

---

## TUI Command-Line (`:command`)

Press `:` to open the command line with `Tab` completion:

- `:spawn [--role <role>] <agent>[:model] <prompt>` — Spawn a new agent session (e.g., `:spawn --role coordinator claude:opus "plan architecture"`)
- `:model [name]` — Switch the selected session's model from the next turn (no args opens the picker; also `Space s m`)
- `:effort [low|medium|high|xhigh|max]` — Switch or inspect reasoning effort
- `:rename <label>` — Rename the selected session
- `:playbook [<name> <goal>]` — Launch a multi-agent team playbook; no args opens the picker (also `Space s b`)
- `:export [path]` — Export the selected session (and its sub-session tree) as Markdown to `.ertangle/exports/<label>-<timestamp>.md` and copy it via OSC 52
- `:exec <cmd>` (or `:sh`) — Execute a shell command in the session workspace directly (bypass agent; or type `!<cmd>`)
- `:login <agent>` — Suspend the TUI and run the agent's native login flow (`claude /login`, `codex login`, `opencode auth login`, `copilot`, `agy`); auth badges refresh on exit (`Request::RefreshAuth`). Local only (rejected for remote daemons).
- `:shell [cmd]` / `:interactive [cmd]` — Suspend the TUI and open `$SHELL` (or run `cmd` via `$SHELL -c`); the TUI is restored on exit, including non-zero exit or Ctrl-C. Local only (rejected for remote daemons).
- `:handoff <agent> [note]` — Hand over current session to another agent
- `:resume [prompt]` — Reconnect to an exited session and continue dialogue
- `:restart` — Re-execute daemon and automatically resume in-flight sessions
- `:merge [--dry-run] [--resolve] [--strategy merge|squash|rebase]` — Merge session branch back to main
- `:discard` / `:discard!` — (Diff view) Revert the hunk or entire file at cursor
- `:queue` / `:unqueue` / `:queue clear` — View, pop, or clear prompt queue
- `:rm` / `:clean` — Remove an exited session / purge all finished sessions
- `:prune` — Archive merged and ended worker sessions and remove their worktrees
- `:budget <amount>` — View or increase session USD budget cap
- `:remotes` — Remote host panel with two tabs (`Tab` switches). **Outbound**: address, live status, last error and session count per host; `c` connect, `d` disconnect, `r` retry now, `a` add, `e` edit, `x` remove. Offline remotes retry with 5s → 15s → 60s backoff and stay folded in the sidebar until they connect, unless you fold/unfold them by hand. **Inbound** (hosts paired to this machine): `v` revoke/unrevoke, `f` toggle full control, `x` forget, `r` refresh
- `:remotes <name> <host:port> [token] [--save]` — Add a host; without a token it starts 6-digit code pairing
- `:xhost [status]` — Open the Cross-host section of the settings panel. Also: `:xhost pair <host>`, `allow [path] [--spawn]`, `deny [path]`, `spawn on|off`, `perm ask|auto`, `full-control on|off`, `trust [--revoke <host>]`
- `:quota` — Display rate limit windows and reset countdowns for all agent accounts
- `:task <title>` / `:tasks` — Create task / switch to Tasks board view
- `:task-status <todo|doing|blocked|review|done>` — Update status of selected task
- `:host <target|all>` — Filter sessions by host in multi-host mode
- `:sidebar [scope|hosts]` — Switch the multi-host sidebar between Scope (orthogonal project × host filter) and Host Tree (Host → Project → Session) modes; no argument toggles and the choice is persisted in `[tui].sidebar_mode`
- `:remote` — Display remote connection details, Tailscale IP, and Web version URL
- `:notify on|off|test` — Toggle desktop notifications or send a test alert
- `:skill install|uninstall [targets...]` — Install or uninstall the built-in `ertangle-ade` skill across agent directories (`claude`, `agents`, `codex`, `opencode`, `all`; omits target to open auto-detect picker)
- `:shutdown` — Shut down daemon and all running agents (requires `:shutdown!` to confirm)

## Cross-Host Pairing and Consent

Pair two machines (A connects to B) once; no token copying is needed.

1. On A, run `:remotes <name> <host:port>` (or `ertangle xhost pair <name> <host:port>`).
2. B shows a pairing notice with a 6-digit code in its TUI and Web UI. The notice says whether the code grants **full control** or **relay only**.
3. Type the code into the prompt on A (`Enter` submits, `Esc` cancels). The code expires after 60s; if it fails, start pairing again.

With full control (the default), A saves the host and connects right away, so B's sessions can be driven from A's TUI. Traffic is Noise-encrypted; see [CONFIG](CONFIG.md) for the limits.

**Consent questions on B.** A spawn from a relay-only paired host into a project that is not allowlisted (or while remote spawn is off) asks: allow once, always allow this project, or deny. Full-control hosts skip this question. If a project name matches more than one project on B, B asks which one to use. Questions can be answered in the TUI or on the Web UI; no answer means the spawn is refused.

**Settings → Cross-host** (`Space ,` or `:xhost`) edits: allow remote spawn, maximum spawn permission, full control on pairing, require encryption, current project allowed, allowlisted projects, and paired hosts (`Enter` opens the Inbound tab).
