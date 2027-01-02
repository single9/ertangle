# TUI User Guide & Walkthrough

[English](TUI-GUIDE.md) | [繁體中文](TUI-GUIDE.zh-TW.md)

Complete keyboard, mouse, command-line, and multi-agent workflow guide for the `ertangle` TUI.

---

## Layouts and Views

- **Layout Modes**: The default is **Two-pane**: the session list on the left and all other space for the main view. Press `b` to show the `Flow` graph and `Bus / Tasks`, and `b` again or `Esc` to hide them. On wide terminals (`>= 130` cols) they dock on the right, on narrower ones they cover the main view. Press `L` to pin and cycle through Two-pane, **Tabs** (top session tabs + center) and **Three-pane**. While Three-pane is pinned, `b` toggles the right pane between `Flow + Bus` and `Project`. Run `:layout auto` to restore the default.
- **Center Views**: **Overview** is the main view. The others open on demand, and `Tab` returns from them to Overview:
  1. **Overview**: Real-time streaming transcript with Markdown rendering (headers, lists, tables, code blocks). Code blocks tagged with a known language are syntax highlighted, also in rendered Markdown previews and the web UI (the web UI colours a block once it is closed). Highlighting runs in the background for what is on or near the screen, so text may appear plain for a moment. Only the start of a very large block is coloured. `diff` blocks and `.diff`/`.patch` files colour whole added and removed lines.
  2. **Diff** (`g` or `:diff`): Real-time colored Git Diff view with inline review comments and hunk discard.
  3. **Worktrees** (`Space g w` or `:worktrees`): List of all managed Git Worktree paths and disk states.
  4. **Tasks** (`Space v k` or `:tasks`): Collaborative task board grouped by status (`doing`, `review`, `todo`, `blocked`, `done`) with dependency markers (`⧗`). Press `Enter` to jump to the assignee's session.
  5. **Flow** (`F` or `:flow`): Orthogonal 90-degree node graph with packet animation showing real-time Coordinator/Worker topology and message flow.
- **Theme & Appearance**: Press `Space ,` to open Settings, then go to `Interface -> Theme` to switch themes (global-only). Browsing the Theme submenu previews live; `Enter` saves to global `config.toml`, and `Esc` restores the previous theme. You can also run `:theme` to show the current theme and available names, or `:theme <name>` to apply one directly (with Tab completion). Built-in presets: `mint` (default), `amber`, `monochrome`, `tokyo-night`, `catppuccin-mocha`, `light`, `ansi`; custom themes can be loaded from `~/.config/ertangle/themes/<name>.toml` (see [CONFIG.md](CONFIG.md#tui-theme-tui-global-only)).
- **Panels**: The main panels have no boxes. Each except the session list has a one-row title, and one faint vertical line divides the columns. The session list is as wide as its longest name needs, within limits. The focused panel's title is in the accent colour. The Transcript title normally shows only the session name, context usage (warning colour from 80%, error colour from 92%) and model. Other parts appear when they need attention: usage near or at its limit, a low prompt cache hit rate (`CR <pct>%`), `cold` (idle or sleeping >= 60 minutes with at least `[auto_compact].cold_hint_min_tokens` of context (150k by default), meaning the prompt cache has probably expired and the next message reprocesses the whole conversation at full price), background processes (click the title to open `:ps`), a non-default permission, and a branch unrelated to the session name. Parts that do not fit are dropped whole from the end, and the project is named only when all projects are shown. Cost, branch, effort, role and transport are in `:quota`. In Grid, the selected cell's title row is tinted with a bar on its left, and a cell's title colour shows selection (accent), waiting (warning) or the session status.
- **Reading Width & Spacing**: The transcript uses the full width of its panel. Wrapping keeps words whole. Tool calls and thoughts are folded into one row each, cut with `…` when they are too long (`O` and `T` expand them), and only failures have a row of their own. While the agent works, the last row shows the running tool with its time, or the current thought. On terminals with at least 30 rows, one blank row follows the title and separates a prompt from its reply, and two separate turns. Shorter terminals and Grid keep the compact spacing. A coloured bar `┃` runs along every row of a prompt: yours, another agent's (with its name) or a command. A wrapped paragraph selected with the mouse is copied as the one line it was.
- **Input**: A line above and a line below enclose the input; the text follows a `>` prompt and grows with the text up to 8 rows. A nudge colours the lines and the prompt with the warning colour, an input mode (prompt, message, `!`, `/`, spawn…) with the accent colour. The mode's hint is shown in an empty input. Once you type, the upper line shows only who receives the text.
- **Key hints**: The keys of the current view or overlay are listed on the bottom line only. When space is short, the least important ones are left out as a whole. While an overlay is open, the input box and its draft stay as they were.
- **Command line**: What operates ertangle itself is typed on the bottom line instead of the key hints: `:` commands, `f` search, `Ctrl-K` jump and pairing codes. Command candidates open right above it. The input box keeps its height and its draft meanwhile.
- **Help & Overlays**: Overlays (help, settings, pickers, questions, the `Space` menu, QR code, previews) keep their boxes. The Help overlay (`?` / `:help` / `Space ?`) is organized by category tabs and supports live `/` search; long overlay content (including the Help overlay) uses a subtle monochrome scrollbar.
- **Version Identification**: `ert --version` displays `v<semver>+<short_hash>` for easy build identification.

---

## Header

The top two rows show where you are and the way back from another view:

```
 0 全部   1 p01 ●1   2 p02 ●1   3 p03 ●1                                                   claude:5h 58% left
 ‹ Overview
```

- **First row**: the project strip on the left (see below); with fewer than two projects, the project name instead. When several hosts are connected and a host filter is set, `@host` follows (click to clear it). On the right: the agent quota summary (in the warning colour when low; click to open `:quota`). Cost and token counts are in `:quota`.
- **Second row**: blank in Overview. Flow, Diff, Worktrees, Tasks and Grid show `‹ Overview`; click it to return. On the right: hosts that are not connected (click to open `:hosts`), new Bus messages since you last opened Bus (click to open it; messages from before the TUI started do not count) and toggles that differ from their default.
- On narrow terminals the quota summary is left out when it does not fit, and `‹ Overview` shortens to `‹`.

---

## Project Strip

With two or more projects, the first row of the Header lists `全部` (all projects) and every project as tabs of equal width, in every layout, so you can see which one needs you without opening the picker. Terminals with at least 30 rows leave a blank row above the tabs.

| Mark | Meaning |
|---|---|
| Tab filled with the warning colour, `◆N` | N sessions are waiting for your answer or approval |
| `✗` | A session failed or ran out of quota and you have not looked at it yet; it goes away once you switch to that project or select that session |
| `●` | Sessions are running |
| Raised background, bold name | Current project scope |
| `+N` | N projects do not fit; `+N ◆` means one of them is waiting |

The digit before each project is its key: press `Space 1`–`Space 9` to switch straight to that project and `Space 0` for `全部`; projects after the ninth have no number. You can also click anywhere on a tab, or press `,` / `.` for the previous / next one (`p`, `P` and `H` work as usual). Click `+N` to open the picker. When space is tight, all tabs narrow together (shortening names), and only then are projects hidden, idle ones before those that need attention.

With several hosts connected, the projects registered on each host (`[tui].projects`) are all listed, and a project removed from the list on its host is not listed on the others either, unless it still has live sessions or another host lists a project of the same name. Changes sync in about 2 seconds.

---

## Session Names

A session you did not label is called `<role>/<4 characters>`. After you type its first meaningful prompt, the screen shows a title instead: the first line of the prompt at once, then the agent's own title when it can make one (Claude does). Slash commands, `!` commands and very short prompts (such as `ok`) do not name a session. After `/clear`, the next prompt names it again.

- The label does not change: commands and `@` mentions still use it. Select the session and run `:quota` to see it, and the pickers show it after the title.
- A label you chose (including with `:rename <label>`) always wins over the title.
- To turn this off, disable "Name sessions automatically" (`sessions.auto_title`) in `:settings`.

## Next-Prompt Suggestion

When the selected session is waiting for you and its input is empty, the box may show a suggestion in muted text. In prompt mode, press `Tab` or `→` to copy it into the input, then edit it or press `Enter` to send. Nothing is sent by itself.

- Claude sessions you start yourself show the next prompt Claude predicts. Workers spawned by an agent are not asked for one. This needs a `claude` CLI that supports `--prompt-suggestions`.
- Otherwise ertangle suggests one locally, without using tokens: merge a finished worker's branch, look into a failed session, or fix a failed command.
- A draft, a cost limit or a cold cache notice takes the place of the suggestion.
- To turn this off, disable "Suggest the next prompt" (`sessions.prompt_suggestions`) in `:settings`. Claude sessions that are already running keep predicting until they restart, but nothing is shown.

## Multi-Host Sidebar

When two or more hosts are connected, the left sidebar is filtered with an orthogonal `(Project × Host)` selector, shown by the project strip and the Header:

- **`p`** opens the logical project picker (`全部專案` plus aggregated logical projects); selecting one narrows the sidebar to that project across hosts.
- **`P`** toggles between the current project and all projects, preserving the host filter.
- **`H`** cycles the host filter (`all → local → remote… → all`). `:host <name>` picks one directly, and a click on `@host` in the Header clears the filter.

Logical projects are named after the session root's directory, so identically named projects aggregate across hosts.

- With a single project selected, sessions render as a flat list (no duplicate project header).
- With all projects selected, sessions are grouped by logical project across the matching hosts, and remote sessions carry a right-aligned cyan `@host` tag.
- A worker spawned on another host (`project@host`, `@host`, scratch) is listed under the local session that spawned it and follows that parent's project scope. While its host is not connected, a dimmed `label@host` row stands in: its contents cannot be viewed, but it can still be killed.
- The other direction (a session another host spawned on this one): while live it is listed whatever the project scope is, tagged with the spawner's `@host` unless the row already carries an `@host` tag.
- Offline or empty hosts are omitted from the left list. The Header names the hosts that are not connected, and `:hosts` lists all of them.
- `Ended (N)` honours the same `(project × host)` scope.

The current chip of the project strip (or the project name, with a single project) and the `@host` after it mirror the active scope.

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

- **Left Sessions Pane**: Displays the parent-child hierarchy with tree lines (`├─`, `└─`) and animates running sessions. On terminals with at least 30 rows, while the list fits, a blank row sets a tree with children apart from its neighbours and precedes the ended fold.
- **Center Tasks View (`Space v k`)**: Shows T1 and T2 in `doing`. As soon as both T1 and T2 reach `done`, the daemon automatically unlocks T3 from `blocked` (`⧗`) to `todo` and wakes its assignee.
- **Token-Efficient Protocol**: Inter-agent messages follow a strict English protocol (`TASK_DONE`, `TASK_BLOCKED`, `QUERY:`, `ANSWER:`) with zero pleasantries—once a worker sends `TASK_DONE`, it terminates its turn immediately.

### Step 3: Review Diffs, Resolve Conflicts & Merge Safely

1. **Inspect & Comment on Diffs**: Select `worker-backend` with `j` / `k` and press **`g`** to open the **Diff View**.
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
| `Space` | Open **Which-key menu** (`s` session, `g` git, `v` view, `m` message, `d` system: `Space d Q` shuts the daemon down and leaves, `Space d R` restarts it, `Space d U` updates ertangle, `?` help) |
| `:` | Open the **command line** at the bottom for ertangle commands (supports `Tab` completion) |
| `/` | Open the input box with `/` typed, for the selected session's own **agent commands** (pick one with `↑`/`↓`). A draft is kept |
| `!` | Enter **Shell Command mode** (run shell commands directly in the selected session's workspace `!<cmd>`) |
| `n` | Create new session (select Agent, Model, input Prompt; supports `Ctrl-R` for Role, `Ctrl-T` for Worktree, `Ctrl-F` for Effort; pressing `n` on a project header spawns on that host with `cwd` set to the project root, or on a host stub using a known remote cwd) |
| `i` / `Enter` | Focus input box to send prompt (supports `@peer` and `#channel` routing). On a session stopped at a usage limit (`⊘`), opens a menu to raise the limit and continue, hand off, or end it |
| `j` / `k` or `↑` / `↓` | Select project headers, sessions (`Sessions`), and the ended fold (`Ended`) in the left sidebar; moving the cursor never changes the `Scope` filter; move line cursor in Diff; select task in Tasks view |
| `,` / `.` | Switch to the previous / next project of the project strip |
| `Space 0`–`Space 9` | Switch to the project with that number on the project strip (`0` is all projects) |
| `p` (or click the strip's `+N`) | Open the wide mouse-enabled **Project Picker** overlay (All Projects + active-first, recency-sorted projects across all connected hosts with `@host` tags on remote entries, display-width-aligned styled rows, live/total counts, search filter, scrollbar, click to switch, wheel to scroll, `Ctrl-D` / `Delete` to remove inactive local projects into `[tui].hidden_projects`, click outside to close; `Ctrl-B` / `:project open` stay local-only). In multi-host Scope mode, selecting a logical project sets the `Scope` project across hosts. Launching without `--project` in an unknown directory prompts to confirm opening it or choosing another (with a warning for `$HOME` / system roots) |
| `l` / `→` / `h` / `←` / `Space` | Expand (`l` / `→`) or collapse (`h` / `←`) project headers or the ended fold (`▸ Ended (N)`) in the sidebar (`Space` toggles) |
| `w` | Jump to the next pending approval or question (`◆N` badge) across all projects and connected hosts (auto-switches host and widens `here` scope to `all` if needed) |
| `[` / `]` | Jump to previous / next session |
| `Ctrl-K` | **Jump-Anywhere**: Fuzzy search and jump to any session |
| `Space s m` (or `:model`) | Open the **Model Picker** for the selected session (type any substring/subsequence to filter, `Enter` to switch) |
| `Space ,` (or `:settings`) | Open **Settings panel** (press `s` to toggle Global / Project `.ertangle/config.toml` scope, `Del` to clear project override; turn on **Trust this project** in tab 8 to let the project's own config relax your guardrails, see [Trusted projects](CONFIG.md#trusted-projects-defaults-trusted_projects-global-only); configure default Agent, Worker order, per-agent `bin` / Model / `models` / Effort / `args` / `env` (`KEY=VALUE`) / `allowed_tools` / `disallowed_tools` / `sandbox`, Auto-compact and per-role `auto_compact_max_tokens`, Usage limits, Delegation, Keep-Awake, **Start at boot** (this machine only, see [Start at boot](CLI.md#start-at-boot)), Web support, `[review]` auto code review, per-role agent / model / effort / permission / read-only, the model guardrail lists `[roles.<role>] allowed_models` / `blocked_models` (global only) and the no-confirmation list `[agent_spawn] allowed_models` (global only), Git merge and review options, collaboration text, per-role `instructions`, worktree dependencies and linked paths, sub-agent depth, token and cost limits per role, the sub-agent permission cap, quota handoff (`[handoff]`), idle compact token threshold and roles, archived session retention (`[sessions]`), outer sandbox `extra_rw_paths` (global only), the interface (`[tui]` layout, theme colors, notification methods and command, hidden projects), the Web `accept_master_token`, the `[cross_host]` name, pairing and scratch limits, and playbooks (one switch each, press `e` to edit the description), etc. Open a list row with Enter, type and press Enter to add, press Del to remove. Handoff targets are picked: agent, then model, `←→` to reorder. Theme colors are picked too: item, then a swatch or a typed color, previewed live and applied at once). Mouse: click a tab to switch, click a row to select it and click it again to activate it, use the wheel to move up and down, click an entry of a value list to pick it, and click outside the list or the panel to close it |
| `Space w` (or `:web qr`) | Display a **one-time Web pairing link & QR Code** popup (valid 5 minutes, single use; the popup shows the time left, `r` issues a fresh code, `c` copies; `:web copy` copies without the popup). A browser that was paired before keeps its pairing when it scans again |
| `q` / `Q` | `q` exit TUI (daemon and agents keep running); `Q` stop daemon (same as `:shutdown`) |

**Auto code review settings** (`:settings`, tab `4: Review`; see [`[review]`](CONFIG.md#automatic-code-review-review)):

| Item | Key | Values |
| --- | --- | --- |
| Auto-review trigger | `review.mode` | `off` → `on_review` → `on_task_done` → `on_turn_with_diff` |
| Spawn a Reviewer if none is live | `review.spawn_if_missing` | `on` / `off` |
| Require approval before auto-merge | `review.gate_merge` | `on` / `off` |
| Max rework rounds | `review.max_rounds` | `1`–`5` |
| Review suggestion line threshold | `review.suggest.min_lines` | `0` (off), presets, or custom integer |
| Review suggestion path globs | `review.suggest.paths` | comma-separated globs, `[]` (off) |

### Transcript, Search & Clipboard

| Key | Action |
| --- | --- |
| `t` | Toggle transcript mode: Markdown rendering ↔ Raw text |
| `T` (or `:thoughts`) | Toggle agent thought lines (folded into one row by default) |
| `O` (or `:tools`) | Fold / unfold tool calls (consecutive successful calls are folded by default) |
| `f` (or `:find <text>`) | **Incremental search** in transcript or diff (`Enter`/`↓` next, `↑` previous, `Esc` exit) |
| Mouse Drag | Select text in center pane; release to copy. Transcript lines selected in full are copied as Markdown, a part of a line as shown |
| Left Click Link / File Path | Links open in the browser and files open in the centered **File Preview** overlay (`file://` links, Markdown links and plain/backticked paths, including wrapped lines, code blocks and table cells, with `#L<start>-L<end>`, `:line` and `(lines A-B)` suffixes). Links inside the overlay are clickable too |
| `Ctrl`+Left Click | Alternative to a plain click: opens on button press without starting a selection, and reports files it cannot find in the status line. Some macOS terminals show a context menu instead |
| Mouse Hover | Clickable links and file paths are underlined in bold, and the target shows in the status line when it holds no other message |
| `Cmd`+Click | Handled by terminals that support OSC 8 hyperlinks (e.g. iTerm2, Ghostty). Files open in an external program, not in the preview. SSH sessions and sessions on other hosts only get `http(s)` hyperlinks |
| File Preview overlay | Markdown files open rendered (`r`/`m` toggles rendered/raw). PNG, JPEG, GIF (first frame), WebP and BMP images are drawn with Kitty, iTerm2 or half-blocks depending on the terminal. Source code (including raw Markdown) is syntax highlighted by file name, extension or shebang, here and in the web UI; unknown languages, lines over 1,000 characters, anything past the first 1 MiB and whatever is left after 2 seconds of parsing stay plain. `y` copy path, `o` open externally, `Esc`/`q` or click outside to close, `j`/`k`/`Ctrl+d`/`Ctrl+u`/`PgUp`/`PgDn`/`g`/`G` scroll text views |
| Mouse Wheel | Scroll `Sessions` when over the left sidebar, scroll picker lists when a picker overlay is open, move the cursor when over the Settings panel, or scroll the center pane |
| `Y` (or `:copy`) | Copy current center pane content (excluding the title, separators and sidebars) |
| `F2` | Toggle mouse capture mode (disable to use native terminal selection, or use `Shift`+Drag) |
| `PgUp` / `PgDn` | Scroll transcript up / down (pauses auto-scroll) |
| `Home` / `End` | Jump to top / jump to bottom and follow the latest output again. While you are scrolled up, `↓ Jump to latest (End)` stands at the bottom left of the transcript and can be clicked |
| `P` | Toggle project scope: Current project only (`here`) ↔ All projects (`all`). In multi-host Scope mode this toggles the `Scope` project while preserving the host filter; `◆N` badges surface pending items in other projects/hosts |
| `H` | (Multi-host) Cycle the host filter: all hosts → local → each remote → all hosts. |

A drag copy in the transcript follows the selection:

- A line selected in full is copied as its Markdown source, including headings, emphasis, links, table rows and code. Wrapped rows come out as one line, and a tool or thought row cut to the width gives its full text.
- Code selected on its own comes without fences. A selection that reaches beyond the code includes them.
- Marks that ertangle adds, such as the prompt bar and the `⎿` gutter, are not copied. In the raw view (`t`) the text is copied as shown.

Every copy goes to the terminal through OSC 52, so the terminal can show its own notice. Outside SSH, `pbcopy`, `wl-copy`, `xclip` or `xsel` copies it as well. Very long text is sent to the terminal only when none of these tools works.

#### Prompt times

The first row of each prompt shows, at its right edge, when it was sent and how long its turn took: `14:32 · 3m12s`. This covers your prompts, prompts from other agents and agent commands.

- The time is when you sent the prompt, also for a prompt that had to wait. A time from another day has its date (`12/30 14:32`).
- The duration runs from when the agent starts on the prompt to the end of the turn, including waits for approval. It appears when the turn ends and is left out under one second. Background commands and workers that go on afterwards do not count.
- When several prompts share a turn, only the first has a duration.
- A narrow pane drops the duration first, then the time. The raw view (`t`) has no times, and copying never includes them.
- Turn it off with **Show prompt times** in Settings (`tui.prompt_times`). The change applies at once.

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
| `Alt-Enter` | **Queue prompt**: If session is busy, queues in daemon to send automatically when idle; queued prompts appear dimmed and marked `[queued]` at the end of the transcript until delivered |
| `Enter` while the agent is busy | Sends the prompt to the agent at once; it shows dimmed and marked `[pending · S send now]` until the agent takes it (Claude and Codex between steps, ACP agents one at a time after the previous turn; press `S` or `:sendnow` to interrupt the current turn and deliver pending prompts immediately; after `x` or a usage limit, prompts an ACP agent has not taken yet are not sent, and the transcript says how many; Claude goes on to answer the prompts it already received after `x`), then becomes a normal prompt line where the agent read it |
| `Ctrl-T` (also `:move` or `Space m v`) | **Move a prompt to another session**, see [below](#move-a-prompt-typed-in-the-wrong-session) |
| `Esc` | Leave the input box and keep the text as a draft, see [below](#continue-an-unsent-prompt) |
| `↑` / `↓` | Cycle command and prompt input history (persisted across restarts) |

The title of the input box starts with `→ project · session`, the one that receives the text. For `@session message` and `#channel message` it names that session or channel instead.

#### Continue an unsent prompt

Each session has its own draft. When you select another session while typing, the text stays with the session it was typed for, and the input box shows the draft of the new one.

- **Leave and come back**: `Esc` leaves the input box, `i` continues where you stopped, as a prompt or as a message (`m`). `✎` marks the sessions with a draft, and the closed "ended" group when one of them is in it.
- **Discard**: `Ctrl-U` deletes the text before the cursor on the current line. An empty input box leaves no draft.
- **One draft per session**: text that is added to a draft goes on a new line. Agent commands (`/`), shell lines (`!`) and lines for `@session` or `#channel` are never joined with other text. The one that has to go is in the input history, press `↑` to get it, and the status line says so.
- **No session selected**: the text waits until no session is selected again, or goes along with the first session you create.
- **Sending failed**: the text becomes the draft again.
- **The session is gone**: the draft of a removed session goes to the input history, press `↑` to get it. After a handoff the draft moves to the new session.

Drafts are lost when you quit the TUI.

#### Move a prompt typed in the wrong session

1. Press `Ctrl-T` while typing to move the draft. With an empty input box, or with `:move` or `Space m v` in Normal mode, the newest prompt you sent to the selected session is moved instead.
2. Pick the target session. The list covers every running session in all projects and hosts, and typing filters it. `Esc` cancels, keeps the draft and leaves the original session alone.
3. The text is now in the input box of the target. When the target has a draft, the text is added on a new line after it. Check it and press `Enter` to send it.

What happens to a prompt that was already sent depends on how far it got:

| The prompt is | In the original session |
| --- | --- |
| Queued | Removed from the queue |
| Being worked on | The turn is interrupted. Files it already changed are not restored |
| Read while the agent was working on something else | Left alone, so that the earlier work goes on. Press `x` in that session to stop both |
| Sent, but not read by the agent yet | Cannot be taken back: the agent still answers it, and the status line says so |
| Followed by a newer prompt | Left alone, so that the newer one is not interrupted |
| Already answered | Nothing to do |

Shell commands (`!<cmd>`) are not moved. `@file` references keep pointing to the files of the original project. When that project is on another machine, a directory reference stays relative and the status line asks you to check it. When the attachments of a sent prompt cannot be recovered, the status line asks you to attach them again.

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
| `S` | Interrupt current turn and deliver pending prompts immediately (`:sendnow`) |
| `K` | Force kill selected agent child process (Kill) |
| `a` / `A` / `d` | Permission request: Allow once / Allow the same operation for the rest of this session / Deny |
| `v` | Expand or collapse the approval prompt to read the whole request (when it does not fit; not in the Diff view) |

---

## TUI Command-Line (`:command`)

Press `:` to open the command line at the bottom of the screen, with `Tab` completion:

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
- `:restart` — Re-execute daemon and automatically resume in-flight sessions (`:restart!` when sessions would be interrupted). If a new version was installed, this TUI also reloads itself once the daemon is back. With text in the input box or a dialog open, and in other open TUIs, the status bar asks you to reopen the TUI instead
- `:update` (or `Space d U`) — Install the latest version on this machine, even while another host is shown. It runs in the background, keeps sessions running and never restarts the daemon. It goes on after you leave the TUI or close the terminal, with its output in `update.log` in the state directory; see [Updating](CLI.md#updating). While the local daemon is older than the installed binary, the status bar shows "<version> installed · :restart to apply", also after an update made with `ertangle update` or from another TUI. Source builds and `ERTANGLE_REMOTE` show no such notice
- **New version notice** — While a TUI is open, the status bar shows "New version <version> · :update" once a newer release has been out for 3 days, naming the latest one. Turn it off with `:settings` → Check for new versions, or see [`[update]`](CONFIG.md#new-version-check-update-global-only)
- `:merge [--dry-run] [--resolve] [--strategy merge|squash|rebase]` — Merge session branch back to main
- `:discard` / `:discard!` — (Diff view) Revert the hunk or entire file at cursor
- `:queue` / `:unqueue` / `:queue clear` — View, pop, or clear prompt queue
- `:move [filter]` — Move a prompt to another session, with `filter` already typed in the session list, see [Move a prompt typed in the wrong session](#move-a-prompt-typed-in-the-wrong-session)
- `:rm` / `:clean` — Remove an exited session / purge all finished sessions
- `:prune` — Archive merged and ended worker sessions and remove their worktrees
- `:budget [session] <amount>` — Raise a session's usage limit: a plain number is USD, `30M` / `500k` are tokens. Without arguments, opens the limit menu of a session stopped at its limit
- `:hosts` — Paired-host panel with two tabs (`Tab` switches): **Hosts** (address, live status, last error and session count) and **Web devices**. `c` connect, `d` disconnect, `r` retry now, `a` pair a new host, `v` disable/enable, `n` rename, `x` forget (then `y`), `R` refresh. Offline hosts retry with 5s → 15s → 60s backoff and stay folded in the sidebar until they connect, unless you fold/unfold them by hand
- `:hosts pair <name> [host:port]` — Pair a host with a 6-digit code. Also: `:hosts status`, `:hosts rename <host> <new name>`, `:hosts enable|disable|forget <host>`
- `:quota` — Display rate limit windows and reset countdowns for all agent accounts, the cost and token totals of all sessions, and the cost, branch, effort, role and transport of the selected session
- The note of a session that ran out of quota shows when it resumes by itself, see `resume_after_quota` in [CONFIG](CONFIG.md)
- `:task <title>` / `:tasks` — Create task / switch to Tasks board view
- `:task-status <todo|doing|blocked|review|done>` — Update status of selected task
- `:host <target|all>` — Filter sessions by host in multi-host mode
- `:remote` — Display remote connection details, Tailscale IP, and Web version URL
- `:notify on|off|test` — Toggle desktop notifications or send a test alert
- `:skill install|uninstall [targets...]` — Install or uninstall the built-in `ertangle-ade` skill across agent directories (`claude`, `agents`, `codex`, `opencode`, `all`; omits target to open auto-detect picker)
- `:shutdown` — Shut down daemon and all running agents (requires `:shutdown!` to confirm)

**Agent commands**: `/` opens the input box with `/` typed and lists only the slash commands the selected session's agent reported. The hint box is titled with the agent (for example `claude command`). Typing `/name` at the start of the prompt input (`i`) works the same way. The list ignores case and shows names that start with what you typed first, then names that contain it. `↑`/`↓` or `Ctrl-P`/`Ctrl-N` move, and `Tab` puts the selected command in the box. `Enter` sends when the typed name is exactly a command and you did not move the selection. Otherwise it only fills in the command, and the next `Enter` sends it. A history entry recalled with `↑` opens no list until you edit it. When the agent provides them, the argument hint and description follow the name (Claude and agents connected over ACP), cut to the width of the box. `/name` goes to the selected session unchanged, also when ertangle has a command of the same name (`/model` reaches the agent, `:model` stays ertangle's); `//name` still works. The transcript shows it as a command (`⌘ /name args`) and, for Claude, shows what the command prints behind a `⎿` gutter.

| You type | Result |
| --- | --- |
| `/name` the agent reported | Sent to the agent |
| `/name` the agent did not report | Sent to the agent; the status line warns it may be read as plain text |
| `/name` that only ertangle has | Nothing is sent; the status line says to use `:name` |
| `:name` that only the agent has | Unknown command; the status line says to use `/name` |

With no selected session, or an agent that reported no commands, the hint box says so in one line.

## Cross-Host Pairing

Pair two machines (A connects to B) once; no token copying is needed. Both directions work afterwards, and traffic is always Noise-encrypted.

1. On A, run `:hosts pair <name> <host:port>` (or `ertangle hosts pair <name> <host:port>`).
2. B shows a pairing notice with a 6-digit code in its TUI and Web UI.
3. Type the code into the prompt on A (`Enter` submits, `Esc` cancels). The code expires after 60s; if it fails, start pairing again.

Every paired host may message, send branches and start workers on B. B is never asked to approve a spawn: when a remote worker starts, a notification shows which host started which session in which project, and the audit log keeps the entry. If the project name the sender used matches several similar projects on B, B asks which one to use (in the TUI or on the Web UI; no answer means the spawn is refused). If none matches, the sender gets an error suggesting `scratch@host`. Disable or forget a host at any time to cut it off.

A paired host that has no listener (a laptop that only dials out) appears like any other remote host while it is connected: the TUI reaches it through the local daemon.

**Settings → Cross-host** (`Space ,`) shows the public key and paired Web devices; `Enter` on the hosts row opens `:hosts`.
