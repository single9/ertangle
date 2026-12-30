# Changelog

All notable changes to this project will be documented in this file.
## [Unreleased]

### 🚀 Features

- *(tui)* Show when each prompt was sent and how long its turn took, at the right edge of its first row. `tui.prompt_times` turns it off
- Name a session without a label after its first prompt, so sessions are easy to tell apart: the first line at once, then the title the agent gives it (Claude, Codex and ACP agents). The label stays the address for commands and mentions, and `sessions.auto_title` turns it off
- Show what each agent `/` command does, with its argument hint, for Claude and ACP agents
- *(tui)* Show the projects as tabs of equal width, with the current one raised and the state marks at a fixed place. Tall screens get a blank row above them
- *(tui)* Draw tree lines from each session to its workers in the sidebar, with a little more room around the trees and before the text
- *(tui)* Name the sender of a prompt in the transcript as the sidebar does, by its title when it has no label of its own
- *(tui)* Pick an agent `/` command with the keyboard. The list scrolls, matches anywhere in the name and ignores case, and `Enter` on a half-typed name completes it instead of sending it
- *(tui)* Move a prompt typed in the wrong session to another one with `Ctrl-T`, `:move` or `Space m v`. A prompt that was already sent is taken back when possible: removed from the queue, or its turn interrupted (T235)
- *(tui)* Show the project and session that will receive the text at the start of the input box title (T235)
- *(tui)* Keep an unsent prompt or message with its session. Selecting another session shows that session's own draft, `Esc` leaves the input box without losing the text, and `✎` marks the sessions with a draft (T237)
- *(bus)* Tell the sender of a direct message whether the recipient was woken, is busy, waits for its user or is being resumed (T236)
- *(tui)* Copy transcript lines selected in full with the mouse as their Markdown source, and send every copy to the terminal through OSC 52 as well, so that it shows its own notice

### 🚜 Refactor

- *(tui)* Simplify the main screen. The transcript keeps the full width until `b` docks Flow and Bus beside it on a wide terminal (it covers the view on a narrow one). The header shows only the projects and quotas, and `‹ Overview` in the other views. The transcript title shows the name, context and model, and other parts only when they need attention; cost, branch, effort, role and transport moved to `:quota`. Lists share one selection style, overlays share one frame, and tables, headings, tool lines and the status line are quieter
- *(tui)* `Tab` no longer cycles through the views; it returns to Overview from any of them. Open Flow with `F`, Diff with `g`, Worktrees with `Space g w` and Tasks with `Space v k`. The header shows the way back while one is open
- *(tui)* Give the main screen more room to breathe. Prose wraps at words, blank rows set prompts, replies and turns apart on terminals with at least 30 rows, the lines between panels are fainter with space on both sides, the session list is as wide as its names need. A wrapped paragraph selected with the mouse is copied as one line
- *(tui)* Type `:` commands, `f` searches, `Ctrl-K` jumps and pairing codes on the bottom line, with the candidates right above it. The input box is only for talking to an agent now and keeps its height and draft meanwhile. `/` opens it with `/` typed instead of a separate command line, and an existing draft is kept
- *(tui)* Show the keys of the view or overlay on the bottom line only, dropping whole hints when the screen is narrow, and leave the input box as it was while an overlay is open. The line above the prompt names only who receives it. Help, settings, quota and hosts share one tab style with number keys, scrollbars are thin everywhere, Flow, Diff, Tasks and Worktrees have a blank row under their title, and the ended fold counts failed sessions. The `:hosts` overlay is titled Connections and shows only the keys that act on the selected row
- *(tui)* Move shutdown, restart and update into the `Space d` system menu (`Space d Q`, `Space d R`, `Space d U`; `Space Q`, `Space R` and `Space U` are gone) and name the menu groups in the interface language. The task details no longer repeat the status of the group, `⧗` has room around it, and empty views say what to do once
- *(tui)* Mark prompts with a coloured bar along all their rows instead of a `❯` or `»` that sat lower than the text, and start the input box with a plain `>` between two lines. Copied prompts no longer contain the mark
- *(tui)* Show the way back to the latest output at the bottom left of a scrolled-up transcript, where it can be clicked, instead of a flag in the header and messages in the status line
- *(tui)* Fold tool calls and thoughts into one row each with plainer words, cut to the width of the screen, and show the running tool in the same animated last row as the current thought. Neither is repeated in the text above
- *(tui)* Name only the hosts that are not connected in the header, at the right edge, instead of every host above the session list. A click opens `:hosts`, and a click on `@host` clears the host filter

### 🐛 Bug Fixes

- *(daemon)* Stop endless restarts after an old daemon keeps the Web port while its socket no longer reaches it. Only one daemon now runs per state directory, clients find its socket even with another `TMPDIR`, and a deleted or replaced socket is bound again
- *(daemon)* Keep the daemon running when a `[web]` or `[listen]` address cannot be opened. It retries in the background and the TUI says why. An address given with `--web` or `--listen` still fails. Turning `[listen]` off stops its retry, and a failed `:web on` keeps retrying the new address
- *(daemon)* Do not pass `ERTANGLE_RESTARTED` on to agents, where `ertangle daemon` then exited without a word
- *(tui)* Mark sessions that wait for you with `◆`. Many terminal fonts lack the old `⏸`, which was drawn as a wide emoji over the text next to it
- *(tui)* Line up the input box, the status line and the command line with the project tabs and the sidebar, and show project names in the sidebar as coloured text instead of a fill that looked like a waiting project
- *(tui)* Colour the context usage in the transcript title yellow from 80% and red from 92%, as the help says
- *(xhost)* Retry a host that refuses the connection, for example because it disabled this one, every 10 minutes at most instead of every 30 seconds, and say so in the error. The refusing host now records which host it was, once per hour
- *(bus)* Remind a session of messages that arrived while it was starting, waiting for its user, over its budget, out of quota or had queued prompts, or just before a failed turn or a quota wait. They were never announced before (T236)
- *(daemon)* Keep control of a session that was resumed or cleared just as its previous process ended. It showed as busy but could no longer be stopped or prompted
- *(bus)* Wake a paused session that has queued prompts when a message arrives (T236)
- *(mcp)* Fix `ertangle_ask` timing out although the peer answered with `reply_to`, as it waited for the wrong question id (T236)
- *(mcp)* Return the message id in `id` of `ertangle_send` instead of the whole reply text (T236)
- *(tui)* Attach a relative `@file` from the selected session's project instead of a same-named file in the directory where the TUI was started (T235)
- *(tui)* Keep the draft when a list opened from the input box is closed with a click outside it (T235)
- *(tui)* Keep the status line after taking a prompt out of the queue (T235)
- *(tui)* Stop sending a prompt to a neighbouring or newly started session when the selection changes while typing (T237)
- *(tui)* Send a review comment to the session and line it was opened on, even when the selection has changed since (T237)
- *(tui)* Keep running and keep the text when something cannot be sent, for example to a disconnected host. The TUI quit before (T237)
- *(tui)* Restore the prompt with its `@file` references when sending it to a stopped session is cancelled (T237)

## [1.18.0] - 2026-12-28

Upgrading: the default theme is now `mint`. To keep the old look, choose `amber` in `:settings` or set `theme = "amber"` under `[tui]`. Sessions that run out of quota now resume by themselves after the reset, which uses quota. Turn it off with `[agent_spawn] resume_after_quota = false`. The demo video in the README still shows the old theme. A project's `.ertangle/config.toml` can no longer relax permissions or choose the program, arguments or environment of an agent. If your own repo relies on that, open it and turn on "Trust this project" in `:settings`, tab 8.

### 🚀 Features

- *(daemon)* Resume a session by itself when its agent's quota resets, keeping its tasks and queued messages. When the wait is longer than 6 hours, set its tasks to `blocked` and tell the parent session, so the work can be reassigned (T233)
- *(tui)* Show and edit every setting in `:settings`, except the members of a playbook: roles and model rules, git, review, collaboration, limits, handoff, sessions, per-agent settings, sandbox paths, hosts and playbooks (T232)
- *(tui)* Split Settings into nine shorter tabs, switched with `1`-`9`
- *(tui)* Pick handoff targets and theme colors from lists, with a live preview of the colors, instead of typing them
- *(tui)* Turn each playbook on or off with one switch
- *(tui)* Use the mouse in Settings, and show switches that are on in the accent color
- *(tui)* Add the `mint` theme with a dark grey background and make it the default
- *(tui)* Name the setting that caused a spawn confirmation (T232)

### 🔒 Security

- *(config)* Stop the config of a cloned repo from choosing what is run as the agent, raising permissions, turning on automatic handoff, lifting budget limits or skipping the approval before a merge, unless you trust the project (T234)

### 🐛 Bug Fixes

- *(daemon)* Keep a scratch worker in its parent's project instead of listing it as a project of its own
- *(daemon)* Keep the members of a playbook when a same-name entry only sets `enabled` or `description`
- *(config)* Stop applying the global model of a role when a project gives that role another agent
- *(tui)* Report when the Web address or port could not be saved, instead of saying it was

## [1.17.0] - 2026-12-24

Upgrading: v1.16 has no `ertangle update` yet, so install this version the way you installed the last one, then restart the daemon. `ertangle restart` now asks before it interrupts sessions and refuses to do so without a terminal. Scripts that restart a busy daemon need `ertangle restart --yes`.

### 🚀 Features

- *(cli)* Add `ertangle update`, which installs the latest version the same way the current one was installed (T227)
- *(tui)* Add `:update`, which keeps running when the TUI is closed, and show a notice while the daemon is older than the installed version (T227, T230)
- *(tui)* Show a notice when a newer version has been out for 3 days, checked at most once a day. Turn it off in `:settings` or with `[update] check = false` (T228)
- *(cli)* Add `ertangle autostart on|off|status` and a setting in the TUI to start the daemon at boot on Linux and at login on macOS (T231)
- *(cli)* Ask for confirmation when a restart would interrupt sessions, and say how many (T226)
- *(tui)* Reload the TUI after `:restart` when a new version was installed (T226)
- *(tui)* Move the auto-resume setting next to start at boot, now named "Resume interrupted sessions"

### 🐛 Bug Fixes

- *(daemon)* Keep the daemon and its agents running when the terminal of the TUI is closed (T229)
- *(daemon)* Name the version of an older daemon and suggest a restart when it does not know a request (T226)
- *(web)* Keep hidden files under your home directory closed when a session directory or the default directory holds it
- *(bus)* Deliver broadcasts and channel messages from people to the project they are sent from, wherever the daemon was started
- *(tui)* Write log lines to `tui.log` instead of drawing them over the screen
- *(install)* Keep the old binary when the new one cannot run, and give up on stalled downloads

## [1.16.0] - 2026-12-23

Upgrading: an ACP session that already has a recorded cost takes the first cost its agent reports after the upgrade as the starting point, so that one report is not charged. The demo video in the README still shows the previous look.

### 🚀 Features

- *(tui)* Open links and file paths in transcripts with a click or `Ctrl`+click, including wrapped lines, code blocks, table cells and paths written against Chinese text
- *(tui)* Underline links under the mouse and show their target in the status line
- *(tui)* Emit OSC 8 hyperlinks, so terminals such as iTerm2 and Ghostty open links with `Cmd`+click
- *(preview)* Show PNG, JPEG, GIF, WebP and BMP images in the TUI file preview
- *(preview)* Syntax highlight source files and code blocks in the TUI and the web version
- *(web)* Open images under your home directory, except in hidden files and directories, and sandbox served files
- *(tui)* Refine the look of selected rows, tabs, tasks, diffs and the grid
- *(daemon)* Warn when a task is assigned to a worker whose context is already large (T224)
- *(compact)* Add `[auto_compact].cold_hint_min_tokens` for the cold cache hint
- *(stats)* Show the cache writes of turns that started after an idle hour (`IdleCW`)

### 🐛 Bug Fixes

- *(web)* Open file paths in messages, and scroll code previews sideways as a whole instead of line by line
- *(web)* Keep URLs intact when they contain a file path in brackets
- *(compact)* Skip idle auto-compact once the prompt cache has expired
- *(usage)* Count the tokens of all models Claude used, and keep the cost of resumed ACP sessions (T223)
- *(usage)* Stop adding up the running cost totals that ACP agents report (T225)
- *(usage)* Take back estimated cache tokens when the agent reports its own figures late
- *(stats)* Correct `--since` ranges, read archived sessions and rotated logs, and do not count a session again after an estimate is corrected
- *(daemon)* Keep the idle time of a session when a message could not be sent
- *(daemon)* Keep the next event readable after a power loss or a full disk cut off the event log
- *(claude)* List agent commands before the first prompt

### 📚 Documentation

- Add a grid screenshot and refresh the TUI screenshots

## [1.15.0] - 2026-12-18

### 🚀 Features

- *(worktree)* Merge a worker while the main workspace has unrelated local changes, and name the files when they overlap (T219)
- *(worktree)* Remove the worktree at once when an agent kills a worker that left nothing unmerged, or say why it is kept (T220)
- *(worktree)* Name the linked files and the shared cargo target in the spawn reply (T221)
- *(cli)* Add `ertangle clean` to remove the shared cargo target (T222)
- *(tui)* Set idle auto-compact in settings
- *(tui)* Hint at an expired prompt cache for sleeping sessions too

### 🐛 Bug Fixes

- *(collab)* Send collaboration instructions once, and keep them after a compaction
- *(worktree)* Keep local changes when a squash merge fails
- *(ui)* Reword the cold cache hint in plain language

### 📚 Documentation

- Link the website, https://ertangle.single9.net/, from the READMEs
- Tidy the zh-TW wording of the user docs

## [1.14.0] - 2026-12-17

### 🚀 Features

- *(review)* Suggest code review on TASK_DONE via [review.suggest]
- Interrupt the turn and send pending prompts now (T203)
- Show, report and resume sessions stopped at a usage limit (T204)
- *(policy)* Grade risky operations and remember approvals (T205)
- *(policy)* Explain denials and report waiting approvals (T205)
- *(policy)* Edit approval rules in settings and show requests in full (T206)
- *(cache)* Report ACP and Codex cache tokens and show the cache hit rate (T208)
- *(compact)* Hint at a cold prompt cache and optionally compact idle sessions while it is warm (T209)
- *(stats)* Weight cached tokens in the session token limit and add `ertangle stats` (T211)
- *(config)* Set the auto-compact cap and allowed or blocked models per role (T210)

### 🐛 Bug Fixes

- *(mcp)* Include review suggestion for remote parent reports and add handler tests
- *(review)* Address A2 review findings in settings, review_suggest, mcp tests, and docs
- *(xfer)* Give transfer requests 60 s instead of the 5 s request timeout
- *(web)* Escape the usage text on session cards
- *(policy)* Check every command of a line against allow rules (T205)
- *(tui)* Keep settings labels and options short
- *(tui)* Show approval rules instead of a count and reword 0.0.0.0
- *(policy)* Judge risky commands reliably and keep rules on errors (T207)
- *(cache)* Keep the cache hit rate accurate in stats and during ACP turns
- *(tui)* List the same projects on every connected host
- *(policy)* Recognise risky commands behind wrappers, `find -exec`, brace expansion and here-strings
- *(policy)* Follow the session's permission mode for commands too complex to judge, instead of asking in `auto` mode
- *(policy)* Bound the memory and time that judging a command may take
- *(policy)* Ask again for remembered approvals while the rules file cannot be read
- *(limits)* Apply the session token limit during a turn, not only at its end
- *(limits)* Count tokens of a cancelled turn at the cache rate seen so far
- *(config)* Apply the model limits of a role when a spawn gives no model
- *(daemon)* Keep the last project lists when the config file is broken
- *(daemon)* Leave out events that older clients cannot read instead of disconnecting them

### 📚 Documentation

- *(readme)* Add project logo
- *(readme)* Switch logo with the GitHub color theme
- *(readme)* Describe approval prompts, usage limits and sending now
- Require a code review before every release
- Translate the maintaining guide into English

## [1.13.0] - 2026-12-14

### 🚀 Features

- *(tui)* Merge the header and the project strip into two rows
- *(tui)* Replace the input box with a separator and a prompt
- *(tui)* Draw Sessions and Transcript without boxes
- *(tui)* Draw the right column, Flow and Grid without boxes
- *(tui)* Draw Diff, Worktrees and Tasks without boxes
- *(tui)* Generate the README demo video from a scripted timeline
- *(tui)* Tint the status line so it stands apart from the input
- *(tui)* Split the : and / command lines (T199)
- *(tui)* Draw a line between the input and the status line
- *(tui)* Colour the line under the input while typing and stop drawing code fences
- *(tui)* Report a failure on the project strip only until it is looked at
- *(tui)* Remember looked-at failures across TUI restarts
- *(tui)* Move the quota summary into the header's first row
- *(tui)* Order the Transcript title by importance
- *(tui)* Scope the header session count and cost to the project in view
- *(web)* Split the command palette into : and / like the TUI (T200)
- *(tui)* Show queued prompts dimmed at end of transcript
- *(tui)* Dim prompts sent while the agent is busy until it takes them (T201)

### 🐛 Bug Fixes

- *(tui)* Write the looked-at failures only on change and merge with other TUIs
- *(tui)* Keep Flow tasks and multi-host task and bus lists inside the scope
- *(tui)* Tint the selected Diff line instead of reversing its colours
- *(tui)* Name the file line, not the diff row, in review comments
- *(adapter)* Send one ACP prompt at a time so busy sends are not lost
- *(adapter)* Settle queued ACP prompts honestly and keep /compact output
- *(adapter)* Isolate structured startup channel before PTY fallback
- *(adapter)* Honor spec.bin in PTY fallback availability check

### 📚 Documentation

- *(readme)* Describe the project strip, host control and auto review
- Add a release checklist covering README, user docs and version bumps
- *(tickets)* Plan the merged header and borderless panels (T197, T198)
- *(tui)* Describe borderless panels and the input prompt (T198)
- *(readme)* Regenerate the TUI screenshots with a repeatable generator
- *(tickets)* Add T199 for splitting the slash and colon command lines
- *(readme)* Point to the new demo video
- *(readme)* Regenerate the TUI screenshots with the quota in the header summary
- *(readme)* Regenerate the TUI screenshots
- *(tickets)* Add T200 for the Web UI command prefixes
- Match the guides to the split command lines and the queued tag
- *(tui)* Update demo video timeline for pending prompts and refresh screenshots
- *(tui)* Restore demo video opening beats while keeping pending-prompt beat
- *(readme)* Point to the demo video with the pending-prompt beat
- *(cli)* Update MCP tool count from 21 to 22
- *(readme)* Replace hard-coded memory figure with lightweight wording

### 🧪 Testing

- *(daemon)* Wait for the pairing audit entry before asserting on it

## [1.12.0] - 2026-12-13

### 🚀 Features

- *(compact,tui)* Add auto_compact max_tokens cap for 1M-context models (T131)
- *(acp,cli)* Accumulate ACP token usage and add cost --by-project (T134)
- *(tui)* Add 400k/500k presets and freeform numeric input for auto_compact.max_tokens
- *(tui)* Resolve plain local file paths and schemeless links in file preview
- *(tui)* Add Rendered/Raw toggle for Markdown files in file preview
- *(tui)* Streamline project and directory picker search and direct open
- *(daemon)* Add per-role session_tokens with 12M default for workers
- *(daemon)* Checkpoint, compact and resume sessions whose context fills mid-turn
- *(daemon)* Add ertangle CLI fallback rule for PTY and non-MCP sessions
- *(tui)* Group multi-host sidebar by host and route remote spawns safely
- *(tui)* Add :login and :shell/:interactive suspend passthrough with RefreshAuth
- *(tui)* Merge T141 suspend-TUI interactive passthrough and RefreshAuth
- *(tui)* Remove projects from picker and prompt on unknown startup directory
- *(tui)* Add :remotes panel with per-host connection control and auto_connect
- *(tui)* Merge T143 :remotes management panel and auto_connect lifecycle
- *(tui)* Aggregate cross-host pending items and w jump (T144)
- *(remote)* Configure remote listener and saved remotes from config and TUI
- *(tui)* Mouse support and non-black background for :remotes panel
- *(tui)* Edit (e) and remove temporary hosts in :remotes panel
- *(tui)* Add direct connect arguments to :remotes command
- *(cli)* Add remotes list/add/remove subcommands and :remotes --save completion
- *(cli)* Show copy-paste remote add commands in remote-info
- *(daemon)* Report actually bound remote endpoints via RemoteInfo request
- *(tui)* Add project-first multi-host sidebar data model (T149)
- *(tui)* Render project-first multi-host sidebar, per-host ended folds, and remote project picker (T149)
- *(daemon)* Add cross-host project map, allowlist and project@host:target parsing (T151)
- *(daemon)* Forward cross-host messages and ask with allowlist, relay-only connections, hop loop detection and rate limiting (T152)
- *(daemon)* Pool one long-lived multiplexed relay connection per remote host with heartbeat and backoff reconnect (T152b)
- *(daemon)* Add resumable cross-host git bundle transfer with chunk hashing, size caps, staging purge and retry (T153)
- *(daemon)* Add cross-host audit log events with replay --xhost query (T155)
- *(daemon)* Add binary chunk frames for cross-host transfers with capability negotiation and JSON fallback (T156)
- *(cost)* Track prompt-cache write/read tokens (T137 step 1)
- *(daemon)* Add per-host cross-host keys and revocation (T157)
- *(xhost)* Implement cross-host spawn, human confirmation, trust revocation, and branch fetch/merge (T154)
- *(core,daemon)* Sync cross-host project_map in State snapshots (T158)
- *(tui)* Implement unified Scope and HostTree multi-host sidebar (T158)
- *(tui)* Add category tabs and live search to help overlay
- *(config,tui)* Add TUI theme core, 6 presets, and custom TOML loader (T159)
- *(tui)* Migrate all views to Theme, add live preview picker and :theme command (T159)
- *(tui)* Add dedicated user_prompt and peer_prompt theme tokens
- *(tui)* Add host picker stage after model in spawn picker
- *(tui)* Pick host before agent and model in spawn picker
- *(tui)* Flag remote sessions in resume picker Here scope
- *(xhost)* Resolve cross-host project paths on receiver by name
- *(xhost)* Add pairing protocol, daemon pairing state, and spawn consent
- *(xhost)* Ask receiver to choose between ambiguous project names
- *(web)* Show cross-host pairing code notice and spawn consent
- *(tui)* Add :xhost commands, pairing prompt, and cross-host settings (T161)
- *(cli)* Add ertangle xhost subcommands (T161)
- *(daemon)* Add PAKE cross-host pairing (T162)
- *(xhost)* Wire PAKE pairing into CLI and TUI with tests, docs and i18n (T162)
- *(xhost)* Grant paired hosts full control by default (T164)
- *(web)* List and revoke paired hosts; docs and i18n for T165
- *(xhost)* Encrypt remote connections with Noise (T163)
- *(daemon)* Judge antigravity third-party models by their 3p quota windows
- *(scripts)* Light commit checks on worker worktree branches (T170)
- *(daemon)* Warn on unreachable assignees and explain why a worker ended (T167)
- *(daemon)* Defer a task's spawn until quota is available (T169)
- *(daemon)* [**breaking**] Require encrypted remote connections by default
- *(daemon)* Add task amendments that workers must acknowledge before review/done (T168)
- *(web)* Pair devices with one-time links instead of the master token (T176)
- *(daemon)* Resolve worker merge conflicts automatically (T175)
- *(cli)* Queue ertangle check runs sharing a cargo target directory (T174)
- *(tui)* Refresh the Web pairing QR code with r and show its remaining validity
- *(mcp)* Add ertangle_kill for sessions the caller spawned
- *(xhost)* Make one pairing work in both directions
- *(xhost)* Identify paired hosts by their key instead of their name
- *(xhost)* Ask about similar project names and offer to clone missing ones
- *(xhost)* Scratch sessions that need no project checkout
- *(tui)* Nest cross-host workers under the session that spawned them
- *(xhost)* Let workers on other hosts report back to their spawner
- *(xhost)* Let a spawner message its workers on other hosts
- *(xhost)* Send relay requests back over the dialer's connection
- *(daemon)* Async-net spike for the cross-host network layer (T188)
- *(daemon)* Async-net v2 with multi-thread runtime, batching writer and caller-side credit
- *(daemon)* Prepare the async transport for host links (T189 phase 0)
- *(daemon)* Run host-to-host links over the async transport (T189 phases 1+2)
- *(daemon)* Send requests back over streams of the host link (T189 phase 3)
- *(xhost,tui)* View a listener-less paired host through the local daemon
- *(tui,web)* Present agent slash commands and their output natively
- *(tui)* Show every project's state in a project strip
- *(tui)* Draw the project strip as filled pills
- *(tui)* Number the project strip chips and jump with Space plus the digit

### 🐛 Bug Fixes

- *(handoff)* Cap briefing sections and fold/bound handoff.diff (T132)
- *(acp)* Reconcile context fallback tokens when prompt returns explicit usage (T134)
- *(daemon)* Drop timed-out bus waiter receiver under lock to prevent message loss race
- Address code-review findings in ACP usage accounting, MCP preview, and TUI file links
- *(tui)* Prioritize exact path matches in project picker and update help docs
- *(tui)* Clear screen on view switches and sanitize display text
- *(tui)* Force full repaint without cursor-position query on view switches
- *(tui)* Skip full-screen clear on session selection changes
- *(daemon)* Limit mid-turn checkpoint to Claude stream-json sessions
- *(tui)* Look up session git branch off the UI thread
- *(adapter)* Accumulate Claude token totals across turns and include cache writes
- *(tui)* Widen project scope when w jumps to pending session in another project
- *(adapter)* Inject ertangle MCP into OpenCode via OPENCODE_CONFIG_CONTENT
- *(tui)* Align project picker columns by display width with styled rows
- *(adapter)* Detect antigravity-cli GCP project auth before legacy oauth_creds.json
- *(daemon)* Reject unconfigured agents on child session spawn
- *(daemon)* Configure default agent in e2e test
- *(tui)* Support paste and real cursor in :remotes add form
- *(cli)* Derive remote-info endpoints and token from config instead of hardcoded ports
- *(tui)* Show remote host totals in project switcher instead of local home project
- *(tui)* Rebind spawn permission cycling from Ctrl-E to Shift-Tab (T150)
- *(daemon)* Verify relay origin on cross-host spawn and fetch (T154)
- *(acp,collab)* Warn on dangling native ask_question and steer Antigravity to ertangle_question
- *(tui)* Apply explicit base foreground and overlay clear colors for light theme
- *(config,tui)* Address T159 code review findings (contrast, lenient config, border_focused, settings preview)
- *(xhost)* Route label@host replies and cross-host CLI ask
- *(web)* Answer and count session-less questions such as cross-host spawn
- *(daemon)* Cap request line length on socket and HTTP reads
- *(tui)* Default spawn to local, add Ctrl-O host switch, fit spawn title
- *(tui)* Focus new sessions across hosts and scope resume picker by logical project
- *(tui)* Focus spawned sessions and sync active host across record frames
- *(tui)* Focus exact spawned session id and preserve selection/host on frames
- *(tui)* Treat session exit, handoff, and archive prune as list-changing events
- *(xhost)* Refuse NNpsk0 by token alone for peers with a pinned key
- *(adapter)* Split agy model-effort ids into model and effort options
- *(tui)* Route test clipboard to fake sink and use fake web token (T172)
- *(tui)* Translate cross-host settings values and list paired web devices
- *(tui,web)* Keep the full project path out of web pairing links
- *(xhost)* Refuse a pinned peer's token on plaintext Hello too
- *(web)* Declare pendingProjectParam before the URL parsing assigns it
- *(xhost)* Announce the real host name on macOS and Windows instead of the reserved local
- *(xhost)* Target the sender's project for `@host` spawns and allow killing remote workers
- *(xhost)* Keep remote workers after kill and persist ownership across restarts
- *(xhost)* Close scratch session escapes found in review
- *(daemon)* Let idle sessions sleep over a restart and wake on messages
- *(daemon,mcp)* Put only English text into agent conversations
- *(tui)* Always list sessions another host spawned here
- *(quota)* Show Claude's Fable weekly window and keep it across turns
- *(auth)* Treat Claude credentials with a refresh token as ready
- *(quota)* Rename Claude's raw Fable window when quota events are applied
- *(check)* Always name the failing tests
- *(daemon)* Keep a reused worker's branch so it can be merged again
- *(daemon)* Wake the recipient once per task completion
- *(xhost)* Report the differing hashes of a refused transfer (T195)

### 🚜 Refactor

- *(core,daemon)* Share extract_prefixed_id helper in ertangle-core
- Use 「」 and full-width colons in zh-TW messages, log detached auto-merge errors, identify web devices by source
- Clean up pairing, web and automerge review findings (T177)
- *(tui)* Drop the HostTree sidebar mode
- *(config)* Remove unused tui sidebar_mode
- *(xhost)* Unify host records into [hosts] and merge xhost/remotes into hosts
- *(xhost)* Make transfer and rate-limit tuning constants

### 📚 Documentation

- *(tickets)* Mark completed early tickets T55-T79 as done
- *(tickets)* Close T47 as done (step 2 superseded by auto_compact)
- *(tickets)* Add T131-T134 token optimization and observability specs
- *(tickets)* Mark T131-T134 as done
- Document [auto_compact] settings, cost --by-project, and T131 follow-ups
- Backfill T122-T133 MCP tools, project-scoped bus, and skill commands
- *(tickets)* Plan T137 wakeup coalescing and cache-expiry cost; index T135-T136
- *(tickets)* Mark T135 and T136 done
- *(tickets)* Add T138-T141 for OpenCode MCP recovery, CLI fallback, blocked visibility, and TUI passthrough
- *(tickets)* Add T142-T144 for multi-remote sidebar, management panel, and cross-host pending jump
- *(tickets)* Finalize T138-T141 design decisions after grilling
- *(tickets)* Add T145 for bilingual documentation and changelog sync
- *(tickets)* Add T146 for project picker layout and CJK column alignment
- *(tickets)* Add T147 for project list removal and unknown startup directory prompt
- *(tickets)* Mark T140 done
- *(tickets)* Mark T138 done
- *(tickets)* Mark T146 done
- *(tickets)* Mark T147 done
- *(tickets)* Mark T144 done
- Synchronize bilingual docs and changelog for T138-T147
- *(tickets)* Mark T145 done
- *(tickets)* Add T148 remote listener and remotes settings
- *(tickets)* Add T149 project-first multi-host sidebar spec
- *(research)* Add cross-host collaboration design and tickets T151-T153
- *(tickets)* Add T154 cross-host spawn and merge
- *(tickets)* Add T152b cross-host persistent connections
- *(tickets)* Add T155-T157 and require confirmation for first cross-host spawn in T154
- *(tickets)* Mark T138-T149 status as done to match index
- *(tickets)* Mark T158 done
- Document T158 multi-host Scope/HostTree sidebar and config
- *(tickets)* Add T159 TUI theme system specification
- Document T159 TUI theme system, presets, and custom theme config
- *(tickets)* Mark T159 done
- *(config)* List TUI theme semantic tokens in a reference table
- *(tickets)* Add T160 cross-host project auto-resolution
- *(tickets)* Add T161 cross-host pairing and spawn consent, T162 PAKE pairing
- *(tickets)* Mark T161 cross-host pairing and spawn consent as done
- *(tickets)* Specify T162 PAKE pairing and add T163 clear-text token auth
- *(tickets)* Add T164 full-control pairing and raise T163 priority
- *(tickets)* Add T165 unified cross-host host management
- *(tickets)* Mark T164 as done
- *(tickets)* Specify T163 Noise-encrypted remote connections
- *(tickets)* Add T166 model-aware antigravity 3p quota
- *(tickets)* Add T167-T171 workflow improvements
- *(tickets)* Mark T171 as done
- *(tickets)* T167 finished workers free their max_children slot
- *(tickets)* Mark T166 as done
- *(tickets)* Mark T169 as done
- Document cross-host pairing, encryption, host management and T166-T171 changes
- *(xhost)* Fix outdated encryption defaults in help and CONFIG.zh-TW
- *(tickets)* Add T172 test token leak and T173 flaky test
- *(tickets)* Add T174-T176 for check queueing, merge auto-resolve and web device pairing
- *(tickets)* Add T177 review cleanup
- *(tickets)* Add T178 readable user docs
- Make cross-host docs task-first and drop ticket ids (T178)
- *(tickets)* Add T181 xhost reverse channel and T182 TUI view over it
- *(xhost)* Describe the reverse channel and close T181
- *(tickets)* Mark T181 done
- *(tickets)* Add T183 cross-host consolidation inventory
- *(tickets)* Record T183 decisions and plan T184-T188
- *(tickets)* Mark T184 and T187 done
- *(xhost)* Rewrite cross-host docs for the [hosts] model
- *(tickets)* Mark T185 done
- *(tickets)* Mark T186 done
- *(tickets)* Correct T188 result figures
- *(tickets)* Correct T188 v2 break-even
- Describe the multiplexed host links (T189 phase 4)
- *(tickets)* Add T189 host links on the async transport
- *(tickets)* Mark T189 done
- *(tickets)* Add T190-T194 (workflow fixes, native slash presentation, project strip)
- *(tickets)* Mark T192 done
- *(tickets)* Mark T190 and T191 done
- *(tickets)* Add T195 intermittent transfer hash mismatch
- *(tickets)* T195 needs info
- *(tickets)* Mark T196 done

### ⚡ Performance

- *(mcp,collab)* Filter MCP tools by role, compact payloads, and dedup collab prompt (T133)

### 🎨 Styling

- *(tui)* Use host section rules and project-colored guide bar in grouped sidebar
- *(tui)* Adopt monochrome underline tabs for help and settings panels
- *(tui)* Clean up help overlay spacing, remove key bg block, clarify task dep glyph
- *(tui)* Add monochrome scrollbars and settings panel spacing

### 🧪 Testing

- *(tui)* Update Antigravity model assertion to gemini-4-hydrogen and mark T142 done
- *(completions)* Guard spawned test daemon with Drop cleanup
- *(tui)* Isolate config, state, themes, and token paths in tests
- *(tui)* Remove env mutation and add spawn focus and host sync tests
- *(completions)* Isolate spawned binary from agent session environment (T171)
- *(daemon)* Tolerate retried Begin in xfer audit test (T173)
- *(daemon)* Stub missing agents on PATH and serialize ERTANGLE_SOCKET users so tests pass without installed agents (CI)
- *(daemon)* Wait for asynchronous noise_failed audits instead of asserting immediately
- *(daemon)* Stop the kill_bg_proc stand-ins from expiring under load
- *(daemon)* Widen timing margins in load-sensitive host link tests
- *(daemon)* Stop request order deciding the silent request in host link test
- *(tui)* Pin the home project in the project strip key test
- *(daemon)* Name the leaked secret instead of printing it; add T196
- *(daemon)* Fix flaky tests and keep stopped sessions ended (T196)
- *(daemon)* Never launch a real agent from tests that need a fake one
- *(daemon)* Keep the fake agent running so its session does not end by itself
- *(daemon)* Wait for the transfer audit entry before asserting on it

### ⚙️ Miscellaneous Tasks

- *(auto-compact)* Default max_tokens to 0 (percentage-only)
- *(adapter)* Update Antigravity fallback model list and mark T139 done
- *(i18n)* Add cross-host CLI and TUI translations (T161)
- *(deny)* Ignore RUSTSEC-2026-0620 for curve25519-dalek 4.x via spake2 (nightly-only)

### Wip

- *(xhost)* Remove legacy pairing, restricted peers, plaintext and JSON xfer paths (does not build yet)
- *(xhost)* Daemon lib builds
- *(tui)* Drop cross-host restricted-peer settings
- *(cli)* Drop restricted-peer xhost subcommands
- Drop project_map, update mcp text
- Fix unit tests
- Tests harness paired, drop obsolete tests
- Tests
- Tests named env
- Tests pake peers
- Tests.rs compiles
- Noise e2e tests
- *(xhost)* Pool tests use Noise IK
- *(xhost)* Daemon lib tests green
- *(xhost)* Tui tests, clippy
- I18n
- Docs, changelog

## [1.11.1] - 2026-12-08

### 🐛 Bug Fixes

- *(web)* Guard state map accesses against prototype pollution

## [1.11.0] - 2026-12-08

### 🚀 Features

- *(core,protocol)* Add project-scoped bus headers, topic filter, and protocol extensions (T128)
- *(daemon,mcp)* Enforce project-scoped bus routing, topic subscriptions, and scoped peers (T128)
- *(cli,tui)* Support project-scoped bus addressing and channel subscriptions (T128)
- *(daemon)* Guard coordinator ertangle_wait timeout loops and cache TTL (T129)
- *(skill)* Detect agents and support multi-target install
- *(tui)* Support multi-target skill install and picker
- *(tui)* Add reviewer agent and model controls to settings panel
- *(daemon)* Add quota-aware reviewer agent fallback to worker settings
- *(review)* Add prefer_different_agent option for cross-agent auto-review

### 🐛 Bug Fixes

- *(daemon)* Address T128 review findings (inbox cursor, human scope, nudge badge, BusSendParams)
- *(cli)* Remove global --project collision with skill and prune subcommands
- *(daemon)* Detect denied keep-awake inhibitor and fall back to idle lock on Linux
- *(review)* Wake coordinator on approval, defer held TASK_DONE, and clean up ended reviewers

### 🚜 Refactor

- *(skill,tui)* Deduplicate target expansion, type SkillAction, and fix T130 typo
- *(core,daemon)* Address bus, mcp, and session resolution review findings

### 📚 Documentation

- *(tickets)* Add T126 daemon and mcp memory optimization spec
- *(tickets)* Refine T126 log rotation and state summary spec
- *(tickets)* Add T128 project-scoped bus and topic filter spec
- *(tickets)* Add T129 coordinator wait-loop and cache TTL guard spec
- *(tickets)* Add T130 skill agent detection spec

### ⚡ Performance

- *(core,protocol,daemon)* Reduce daemon and mcp memory footprint (T126)
- *(daemon,core,cli)* Tune Linux glibc malloc arenas, trim stale transcripts, and use state_summary in cli (T127)

### ⚙️ Miscellaneous Tasks

- *(security)* Add cargo-deny advisories/yanked gate and CodeQL JS SAST
- *(i18n,tickets)* Sync T128 CLI translations and mark T128 done
- *(i18n,docs)* Sync reviewer settings translations and config docs

### I18n,tickets

- Sync T130 catalogs and mark ticket done

## [1.10.0] - 2026-12-07

### 🚀 Features

- *(tui)* Add modal file preview overlay for file:// links (T125)

### 🐛 Bug Fixes

- *(tui,web)* Harden markdown renderers for fences, underscores, links, and blockquotes
- *(adapter,core)* Unblock ACP waiters on EOF and clear active_tools on exit
- *(web,tui)* Handle output_append with seq resync and optimize render paths
- *(tui)* Copy clicked links via OSC 52 over SSH or headless sessions
- *(daemon,adapter,tui,web)* Address post-v1.9.0 code review findings
- *(daemon)* Pass --no-ask-password to systemd-inhibit to avoid pkttyagent prompts

### 📚 Documentation

- *(tickets)* Add T125 TUI modal file preview overlay spec

### 🧪 Testing

- *(dev)* Serialize ephemeral port tests to avoid macOS TOCTOU race

## [1.9.0] - 2026-12-06

### 🚀 Features

- *(auth,sandbox)* Add local auth probing, auth-aware scheduling, and outer OS sandbox wrapper
- *(core,daemon,protocol)* Add task deterministic contracts and structured checkpoint handoff
- *(tui,docs)* Add outer OS sandbox settings to TUI :settings panel
- *(daemon,tui,web)* Add shell exec history MCP tool and !! prompt attachment (T118)
- *(tui,web)* Auto-fold long messages and shell output (T119)
- *(tui)* Cross-platform clipboard image paste and macOS pbcopy (T120)
- *(core,tui,web)* Show launched native subagents in :ps (T121)
- *(core,protocol)* Add ReviewVerdict, Task review fields, and Request::ReviewSubmit
- *(daemon)* Implement T124 configurable auto code review and verdict loop
- *(tui,docs)* Add T124 review settings, docs, and i18n

### 🐛 Bug Fixes

- *(adapter)* Probe bwrap directly on AppArmor hosts and detect Copilot gh/cli auth
- *(daemon)* Probe auth statuses immediately on sweeper startup
- *(daemon,adapter)* Fix macOS unused import and move startup auth probe to server
- *(sandbox)* Drop bwrap --die-with-parent to prevent thread-exit kills
- *(web,daemon)* Add clipboard copy fallback for HTTP/Tailscale and fix e2e auth env
- *(daemon,protocol)* Keep !! attachments and redact before truncating (T122)
- *(tui,web)* Fold shell output containing fences, paste Finder images (T123)
- *(adapter)* Avoid duplicate ACP questions from tool_call and companion fields
- *(daemon,docs)* Exempt non-worktree tasks from review gate and cap contract pipe reads

### 📚 Documentation

- *(config)* Document outer OS sandbox modes and cross-project behavior
- *(tickets)* Add T121-T123 for subagent visibility and review fixes
- *(tickets)* Add T124 auto code review spec and future roadmap
- *(tickets)* Mark T124 as done

### 🧪 Testing

- *(daemon)* Set dummy ANTHROPIC_API_KEY in e2e test for auth probe
- *(daemon)* Retry TcpStream::connect in web_companion test on startup

### Merge

- *(contract-handoff)* Integrate task contracts and structured checkpoint handoff

## [1.8.0] - 2026-12-03

### 🚀 Features

- *(install)* Add one-line install.sh script and document it in README
- *(adapter)* Add native GitHub Copilot CLI support via ACP (T113)
- *(models)* Add built-in Copilot model catalog for TUI and Web UI
- *(adapter,tui)* Integrate copilot account.getQuota
- *(tui,daemon)* Add project config scope in settings and display session git branch
- *(task)* Scope tasks to project_root, add TaskDelete, and roll back failed ertangle_spawn
- *(tui)* Scope tasks by project, focus Bus/Tasks panel, and add task-delete
- *(daemon)* Handle task lifecycle on session end/handoff and cherry-pick GC (T117)

### 🐛 Bug Fixes

- *(adapter)* Pass --reasoning-effort none for copilot auto model
- *(web)* Prevent markdown table column squishing on narrow screens
- *(web)* Improve spacing and grid layout of quota cards
- *(web)* Improve spacing and responsive layout in overview view
- *(web)* Improve spacing and responsive layout in review, tasks, and sessions views
- *(web)* Redesign new-session project selector as card list and prevent segment overlap
- *(web)* Allow serving temp_dir images and local markdown file links
- *(session)* Allow killing and removing stale live sessions without a control handle
- *(tui)* Restart local daemon when reconnect keeps failing
- *(tui)* Auto-copy Web UI URL on :web and support c/y copy in QR modal
- *(core)* Restore session status from WaitingApproval when prompts resolve
- *(daemon)* Cover remaining session end/handoff failure paths for T117
- *(daemon)* Handle cross-role handoff task blocking, guard leaks, and add tests

### 🚜 Refactor

- *(ui)* Rename live-session label from 存活 to 運作中

### 📚 Documentation

- *(readme)* Add crates.io badges and cargo install instructions
- *(readme)* Streamline landing READMEs and split detailed guides into docs/
- *(tickets)* Add T113 (Copilot CLI support) and T114 (zh-TW CLI/CONFIG docs)
- *(i18n)* Add Traditional Chinese translations for CLI and CONFIG docs
- *(i18n)* Add Traditional Chinese translation for TUI-GUIDE
- Sync Copilot CLI entry in zh-TW docs and mark T113/T114 done
- *(i18n)* Refine Taiwanese wording in TUI-GUIDE.zh-TW.md
- *(i18n)* Expand Taiwanese tech writing skill and refine zh-TW docs
- *(i18n)* Audit and polish Taiwanese Traditional Chinese terminology across docs
- *(comments)* Translate remaining Chinese comments in ertangle-daemon to English
- *(comments)* Translate remaining Chinese comments in core/protocol/adapter/cli to English
- *(comments)* Translate remaining Chinese comments in ertangle-tui to English
- *(tickets)* Record T114 copilot quota integration
- *(config,tui)* Document project config scope and transcript git branch display
- *(tickets)* Add T115 and T116 for task scoping, spawn rollback, and focused bus panel
- *(tickets)* Mark T115 and T116 as completed
- *(tickets)* Add T117 for task lifecycle on session end/handoff and cherry-pick GC
- *(tickets)* Mark T117 as completed

### ⚙️ Miscellaneous Tasks

- *(i18n)* Sync extracted translator comments after English comment pass

## [1.7.0] - 2026-12-01

### 🚀 Features

- *(daemon,tui)* Keep coordinators in sidebar, show resume summaries, add session rename (T108)
- *(settings)* Expose keep-awake toggle in TUI settings
- *(tui)* Split Projects & Sessions sidebar and polish navigation (T110)
- *(tui)* Keep stable order and active check in Projects panel
- *(tui,daemon)* Add [collab] delegation policy and tabbed settings panel (T111)
- *(tui)* Compact project switcher and mouse-enabled project picker (T112)
- *(tui)* Add fuzzy model switcher picker for Space s m and :model

### 🐛 Bug Fixes

- *(adapter)* Wait for all elicitation answers and parse items oneOf options
- *(web,core)* Fix web session spawn, allow empty initial prompt, add role selector and enum aliases (T109)
- *(web,core)* Normalize open_code alias in web UI and AgentKind parse
- *(tui)* Treat leading `@directory` paths as prompts, not bus messages
- *(tui)* Keep active project visible and sort Projects by recently opened
- *(tui)* Group Antigravity effort variants in SwitchModel picker

### 📚 Documentation

- *(tickets)* Add T108 for coordinator retention, resume summary, and session rename
- *(tickets)* Mark T108 as completed
- *(tickets)* Add T112 compact project switcher and mouse-enabled picker
- *(readme)* Document T112 compact project switcher and picker mouse support

### 🧪 Testing

- *(daemon)* Cover keep-awake request dispatch

### ⚙️ Miscellaneous Tasks

- *(worktree)* Squash merge ertangle/ses_ce64008c1eff
- *(worktree)* Squash merge ertangle/ses_75ddb97b9fb3
- *(tui)* Simplify model picker placeholder and command hint copy

## [1.6.0] - 2026-11-27

### 🚀 Features

- *(tui)* Add Grid View click/slot selection, monitoring titles, and transcript cache (T104)
- *(daemon,tui)* Add custom worktree symlinks (T105), Diff editor launch (T106), and auto merge queue (T107)

### 🐛 Bug Fixes

- *(tui)* Enable xterm modifyOtherKeys inside tmux for Shift-Enter
- *(tui)* Preserve prompt style across multiline user prompts in markdown renderer

### 🧪 Testing

- *(dev)* Retry port bind in free_port_is_usable to avoid TOCTOU flake

## [1.5.1] - 2026-11-26

### 🐛 Bug Fixes

- *(godot)* Filter shutdown noise, add gdunit4/gdscript check, ignore import/uid diffs
- *(godot)* Exclude import/uid noise from merge and wrap gdUnit4 with xvfb-run
- *(godot)* Resolve absolute bin path, filter progress noise, concise pass output
- *(godot)* Judge gdUnit4 by exit/stats only and condense failure output
- *(godot)* Put gdUnit4 failures first with full Report blocks
- *(git)* Use status -z with quotePath=false and keep untracked/added import/uid files
- *(git,check)* Use -z/quotePath=false in changed_gd_files and filter noise in git_status_summary
- *(tui)* Exclude thought and tool lines when copying transcript
- *(acp)* Keep busy status across concurrent prompts and warn on stalled turns
- *(tui)* Restore spawn worktree toggle on Ctrl-T
- *(adapter)* Drop SSH env vars when launching agy with a keyring
- *(tui)* Support up/down cursor movement across all multiline modes
- *(tui,daemon)* Prevent empty bus targets and add directory browsing to @ attachment picker
- *(tui)* Support spaced directory names and address code review findings

### 🚜 Refactor

- *(lint)* Audit Drop and migrate allow attributes to expect with reasons
- Audit let _ result discards and arithmetic overflow safety
- *(daemon)* Eliminate clippy indexing_slicing warnings
- *(core,adapter,cli)* Eliminate clippy indexing_slicing warnings
- *(tui)* Eliminate clippy indexing_slicing warnings in ertangle-tui

### 📚 Documentation

- *(mcp)* Clarify ertangle_merge strategy defaults to config

### ⚙️ Miscellaneous Tasks

- *(ci)* Make publish-crates idempotent and support tag input
- *(lint)* Enforce safe-rust workspace lints and update conventions
- *(lint)* Enable indexing_slicing workspace lint

## [1.5.0] - 2026-11-25

### 🚀 Features

- *(daemon)* Implement scoped diff folding, atomic task report, and polyglot worktree deps (T98, T99, T100)
- *(cli)* Implement polyglot ertangle check verifier (T101)
- *(cli)* Implement polyglot ertangle outline and ertangle dev (T102)
- *(cli)* Wire ertangle check, outline, dev and complete T98-T102
- *(daemon)* Provision Godot .godot cache in worktrees and fold PackedArray diffs (T103)
- *(cli)* Add Godot support to ertangle check and ertangle outline (T103)
- *(godot)* Complete T103 Godot Engine support across worktree, diff, check, and outline

### 🐛 Bug Fixes

- *(daemon)* Inject task_id into spawn prompt and show committed worktree diffs

### 📚 Documentation

- *(tickets)* Add T98-T102 for polyglot agent efficiency tools
- Update README, DESIGN.md, and ertangle-ade skill for T98-T102
- *(readme)* Document workspace test command and temp dir cleanup
- *(readme)* Summarize token-saving and polyglot efficiency features
- *(tickets)* Add T103 for Godot Engine polyglot support
- Document Godot Engine support (T103) across README, DESIGN.md, and skill
- *(verification)* Record e2e verification of task_id injection and committed diff
- *(readme)* Make English README primary and move zh-TW to README.zh-TW.md
- *(readme)* Remove legacy termade migration section
- *(readme)* Remove internal ticket IDs from READMEs

### 🧪 Testing

- *(daemon)* Disable gpgsign in test git helper and update VERIFICATION.md
- Add TempDir guards and fix macOS path normalization

## [1.4.0] - 2026-11-24

### 🚀 Features

- *(tui)* Offer create-new or resume picker on no-session prompt (T96)
- *(tui)* Add Antigravity model choices, candidate completion, and live cache (T97)

### 🐛 Bug Fixes

- *(adapter)* Continue partial lines after stream pause instead of splitting them
- *(tui)* Render ended sessions below the expanded fold header in the sidebar
- *(tui)* Parse links and code nested inside bold, italic and strikethrough
- *(web)* Restore inline code inside markdown link labels

### 📚 Documentation

- *(readme)* Add TUI demo video and feature screenshots

### ⚙️ Miscellaneous Tasks

- Create codeql.yml
- *(security)* Fix CodeQL workflow permissions and test cleartext-logging alerts

## [1.3.0] - 2026-11-23

### 🚀 Features

- *(web)* Support markdown image syntax and artifact file preview
- *(tui)* Add header Flow tab, filter 3p quotas, and adaptive 3-column Flow (T84, T85)
- *(tui)* Confirm before resuming or waking on stopped session prompt (T88)
- *(tui)* Sync layout cycling with adaptive flow and add sidebar keyboard navigation
- *(tui)* Split flow and bus in right pane and add orthogonal links (T89)
- *(core)* Include git commit hash in version display (T93)
- *(tui)* Support macOS Option/Cmd editing shortcuts and native Shift+Enter newline (T94)
- *(models)* Surface model query failures such as expired agy login
- *(web)* Confirm resume before prompting a stopped session
- *(web)* Replace native window.confirm with styled in-app confirm dialog

### 🐛 Bug Fixes

- *(web,tui)* Fix markdown image attr escaping, sessions divider width, and wide-screen 3-col flow
- *(web)* Support h1-h6 headings, preserve ol numbering, indented bullets, and relayout caret on image attach
- *(web)* Prevent tool-call summary crushing and split whitespace-delimited tool names
- *(web)* Fix thinking summary crushing and mobile Sessions tab header/filter wrapping
- *(tui)* Simplify Bus/Tasks title and fill panel width with responsive truncation
- *(daemon,core)* Kill process group on exec timeout and expand secret redaction (T91)
- *(daemon)* Restrict CORS, enforce WebSocket Origin check, and tighten artifact file scope
- *(tui)* Preserve selected session ID when resumed session moves from ended to live
- *(daemon)* Respect project config merge_strategy in handle_merge
- *(tui,adapter)* Preserve raw antigravity variants for effort picker
- *(adapter,daemon)* Discard post-load ACP replay and set Busy on prompt resume
- *(tui)* Stop querying supports_keyboard_enhancement to prevent DA leak
- *(adapter)* Idle-flush ACP stream buffer after 250ms to avoid cross-turn bleed
- *(tui)* Drop terminal device-attributes replies leaking into input
- *(adapter)* Wait for ACP load replay to go quiet before prompting
- *(tui)* Wrap model query problem under the picker input
- *(web)* Defer confirm dialog key listener so the opening Enter does not confirm
- *(tui)* Add auto subcommand completion and help for layout

### 📚 Documentation

- *(tickets)* Add T83 (web image preview), T84 (header flow tab & quota filter), T85 (unified sidebar & adaptive flow)
- *(tickets)* Add T86 (layout sync), T87 (sidebar keyboard nav), T88 (confirm resume on stopped prompt)
- *(tickets)* Add T89 (split Flow+Bus right pane and orthogonal Flow links)
- *(tickets)* Add T90, T91 (SAST hardening) and T92 (web markdown cache & flow allocs)
- *(tickets)* Add T93 (version commit hash) and T94 (macOS shortcuts & Shift+Enter newline)
- *(readme)* Document T81-T94 TUI, Web UI, and version features
- *(tickets)* Add T95 styled web confirm dialog

### ⚡ Performance

- *(web,tui)* Cache markdown turns, fix regex $ expansion, and stack-allocate flow elbows

### ⚙️ Miscellaneous Tasks

- *(collab)* Instruct agents not to echo pleasantry policy when reading ACK/ANSWER/TASK_DONE

## [1.2.0] - 2026-11-21

### 🚀 Features

- *(daemon)* Add /clear to reset agent context without changing session identity
- *(daemon)* Auto-compact idle sessions when context usage exceeds a configurable threshold
- *(tui)* Replace right-pane Bus display with live Flow graph (T82)

### 🐛 Bug Fixes

- *(adapter)* Keep claude session alive after user interrupt
- *(quota)* Ignore inactive Antigravity third-party windows
- *(bus)* Avoid waking quota-exhausted peers
- *(quota)* Clear stale reached status once rate-limit windows reset

### 📚 Documentation

- *(tickets)* Add T81 (stale quota reached) and T82 (right-pane flow graph)

### Merge

- T79 antigravity quota pool fix
- T80 quota-exhausted peer delivery fix

## [1.1.0] - 2026-11-21

### 🚀 Features

- *(tui)* Open folder browser as its own project action
- *(tui)* List 'use current folder' first in the folder browser
- *(tui)* Filter and ~ home shortcut in the folder browser
- *(tui)* Simplify and align folder browser rows
- *(tui)* Drop markers from parent and home rows in folder browser
- *(tui)* List home before parent in folder browser
- *(tui)* Make the picker filter a real text input with placeholder
- *(tui)* Hide ~/ row in home and show folder browser hint bottom-right

### 🐛 Bug Fixes

- *(daemon)* Strip (deleted) suffix from exe path given to agent MCP servers
- *(tui)* Always open the launch directory instead of the last switched project

## [1.0.1] - 2026-11-20

### 🚀 Features

- *(tui)* Add flow dashboard model contract and stubs (T76)
- *(tui)* Implement pure flow model derivation (T76a)
- *(tui)* Add Flow view renderer, key bindings and :flow command (T76b)
- *(tui)* Wire flow model into Flow view, add i18n and integration test (T76)
- *(tui)* Animated node graph for the Flow view (T77)
- *(codex)* Offer Allow/Deny options for form-less MCP elicitation
- *(tui)* W key jumps to the next session with a pending question or approval
- *(tui)* Complete command subcommands and add project folder picker

### 🐛 Bug Fixes

- *(tui)* Prevent thinking indicator from overwriting last line and update README
- *(tui)* Omit zero counts in flow summary so it fits narrow panes (T76)
- *(bus)* Do not mark earlier unread messages read on filtered wait
- *(codex)* Auto-approve ertangle MCP tools via mcp_servers config key
- *(spawn)* Honor worker order and quota

### 📚 Documentation

- Streamline README title and move name origin to appendix
- Clarify terminal-native philosophy vs desktop GUI in README
- *(ticket)* Record T64 live web verification
- *(ticket)* Add T76 TUI session flow dashboard plan
- *(ticket)* Refine T76 flow dashboard design with verified code facts

### 🧪 Testing

- *(tui)* Assert live thinking indicator renders strictly below prompt

## [1.0.0] - 2026-11-20

### 🚀 Features

- *(protocol)* Add selectable worktree merge strategy
- *(worktree)* Surface merge strategy selection in CLI, TUI, and MCP
- *(daemon)* Implement squash and rebase worktree merge strategies
- *(worktree)* Add configurable merge strategy default
- *(tui)* Add resume scope tabs and active project support
- *(adapter)* Support interactive question tools for all agents
- *(web)* Answer interactive questions from the browser
- *(adapter)* Complete question paths for all agents
- *(tui)* Allow skipping grouped questions while requiring one answer
- *(tui)* Skip optional free-form grouped question with empty Enter
- *(tui)* Auto-open question picker docked above the input
- *(web)* Send images with prompts
- *(daemon)* Add restart that re-execs and auto-resumes sessions (T69)
- *(tui)* Close question picker on remote answer and edit custom answer (T72)
- *(daemon)* Auto-archive merged workers, periodic sweep, archive retention and prune op (T73a)
- *(tui)* Fold ended sessions into a collapsed sidebar group and add :prune (T73b)
- *(web)* Fold ended sessions, add prune button and archived list (T73c)
- *(exec)* Run shell commands in a session cwd from daemon, CLI and TUI (T74a)
- *(web)* Add slash command palette and shell execution (T74b)
- *(thinking)* Emoji-free animated thinking display with folded previews (T75)

### 🐛 Bug Fixes

- *(adapter)* Drain CLI stdout to restore Codex model list (T54)
- *(daemon)* Remove panic-prone unwraps and unsafe libc geteuid
- *(test)* Restore executable bit on fake agent scripts lost in rename
- *(adapter)* Correct question protocol response shapes
- *(adapter)* Align elicitation answer shape with ACP spec
- *(question)* Auto-approve question tool permissions
- *(claude)* Send structured AskUserQuestion results
- *(claude)* Answer native questions through permission tool
- *(question)* Clear grouped questions together
- *(acp)* Parse elicitation oneOf options
- *(question)* Clear questions when sessions end
- *(acp)* Keep selection when sibling question is skipped
- *(acp)* Submit elicitation const values instead of labels
- *(web)* Show question banner outside tab views
- *(web)* Make pending question card usable in chat and across re-renders
- *(daemon)* Stop auto-clearing grouped sibling questions on answer
- *(tui)* Rework question picker with custom answer row, groups and multi-line layout
- *(daemon)* Persist inbox cursors and warn on dead task assignee (T70)
- *(web)* Declare pendingKeys so review slot clears after question resolved (T71)
- *(daemon)* Clear auto-resumed note after the resumed turn finishes

### 🚜 Refactor

- *(core,tui)* Reduce panic-prone unwrap and expect in production code
- *(adapter)* Eliminate panic-prone unwrap and expect in production code
- [**breaking**] Rename termade to ertangle

### 📚 Documentation

- *(agents)* Add mandatory Rust clean code conventions
- *(tickets)* Mark T55 done and record merge commits
- *(tickets)* Add T56 for selectable merge strategies
- Document selectable merge strategies and sync i18n
- *(merge)* Simplify strategy help text
- *(tickets)* Add T57 rename termade to ertangle
- Rename termade to ertangle and add migration guide
- *(tickets)* Mark T57 done
- *(tickets)* Add T58-T62 and English-first convention
- Use English comments in T58/T59 changes
- Translate adapter and core comments to English
- *(tickets)* Mark T62 ready for agent
- *(t62)* Probe notes for interactive question tool support
- *(tickets)* Link T62 probe findings
- *(tickets)* Track remaining question tool work
- *(ticket)* Mark web question UI as implemented
- *(ticket)* Record T63 live probes
- *(ticket)* Add ACP fallback probe findings
- *(ticket)* Finalize T63 verification results
- *(ticket)* Record Antigravity live question probe
- *(ticket)* Add T64 for web question banner visibility
- *(ticket)* Write T65 and T66 in English

### 🎨 Styling

- *(web)* Restyle question card as a minimal divided list
- *(web)* Replace option dots with 1-9 keycaps and check marks

### 🧪 Testing

- *(protocol)* Cover Request::Restart serde

### ⚙️ Miscellaneous Tasks

- Rename release assets and gitignore entry to ertangle
- Publish workspace crates to crates.io on release
- Make crates.io publishing a manual workflow

## [0.8.0] - 2026-11-19

### 🚀 Features

- *(adapter,tui)* Report Antigravity quota via agy -p /quota (T51)
- *(tui,web)* Show remaining quota percentages and improve readability
- *(tui,web)* Add quota agent tabs, clearer labels, and pre-select resume target
- *(settings)* Configurable worker agent order with sectioned settings panel

### 🐛 Bug Fixes

- *(tui)* Sort agents with reported quota ahead of unreported ones
- *(tui)* Check PATH for opencode and agy in quota popup
- *(security)* Harden WebSocket frame limit, token comparison, file serving, XSS, and temp files (T52)
- *(daemon)* Scope QUOTA_WARN notifications and instructions to the affected agent (T53)
- *(codex)* Support mcp elicitation approval and enable network in bwrap sandbox
- *(codex)* Pass daemon socket to mcp and fall back from broken bwrap sandbox
- *(codex)* Use TOML dotted path for mcp_servers.termade.env.TERMADE_SOCKET

### 📚 Documentation

- *(tickets)* Add T52 for SAST security hardening
- *(tickets)* Add T53 for agent-scoped QUOTA_WARN and mark T52 done
- *(tickets)* Mark T53 as done

### 🧪 Testing

- *(adapter)* Verify is_installed checks binary presence per agent

### ⚙️ Miscellaneous Tasks

- Retry apt-get when installing gettext in i18n job

## [0.7.1] - 2026-11-19

### 🚀 Features

- *(web)* Compact, readable tool call list

### 🐛 Bug Fixes

- *(procs)* List and kill only processes started by agent tools
- *(web)* Show every tool call in the expanded tool list

## [0.7.0] - 2026-11-19

### 🚀 Features

- *(core)* Count tool calls per session and show them in the TUI
- *(collab)* Add [collab] token_hints setting and TUI toggle (T47)
- *(tui)* Compact session sidebar, copyable input, normal-mode hint
- *(tui)* Add resume picker for previously opened sessions (T47)
- *(tui)* Add native clipboard backend chain with tmux passthrough (T48)
- *(session)* Support archiving and resuming removed historical sessions
- *(spawn)* Resolve agent kind from request, role, parent, and defaults
- *(adapter,tui)* Report ACP rate-limit errors as quota reached and clarify empty quota rows (T51)
- *(handoff)* Allow role and parent identity change via handoff

### 🐛 Bug Fixes

- *(adapter)* Stop reporting in-progress ACP tool updates as failures
- *(core)* Drop content-free JSON from tool summaries
- *(tui)* Expand picker width to 72 columns for resume labels (T47)
- *(tui)* Prefer native clipboard tools in local tmux sessions
- *(tui)* Make Tab completion match the command hint popup
- *(adapter)* Clear ACP rate-limit quota after a successful turn (T51)
- *(web)* Read flattened event records so live updates apply
- *(handoff)* Only treat role changes as promotion and permission reset (T50)
- *(render)* Render markdown tables on web and wrap long TUI table cells
- *(transcript)* Label prompts sent by agents and termade apart from the user
- *(web)* Stop the chat transcript flickering while agents stream

### 📚 Documentation

- *(tickets)* Add T47 agent token savings plan
- Add domain glossary, ADR 0001 and tickets T49/T50
- *(tickets)* Mark T49 ready-for-agent
- *(tickets)* Add T51 for Antigravity quota reporting
- *(tickets)* Note account constraint on T51

### ⚡ Performance

- *(tui)* Optimize transcript rendering for long sessions with incremental cache

### ⚙️ Miscellaneous Tasks

- *(release)* Dispatch release workflow when tag is pushed with GITHUB_TOKEN
- *(release)* Read RELEASE_TOKEN via env in step condition
- *(i18n)* Use 自動完成 for completion terminology

### I18n

- *(settings)* Shorten English settings labels

## [0.6.0] - 2026-11-18

### 🚀 Features

- *(tui,daemon)* Support role selection in tui and modernize collab prompt with role scope
- *(observability)* Add TUI subagent & background process visibility with process group control
- *(security)* Forward Claude approvals and redact secrets across MCP tools
- *(git)* Add pre-merge validation, conflict resolution loop, and auto-review gatekeeper (T34)
- *(collab)* Add inter-agent English protocol and zero pleasantries policy (T37)
- *(tui,daemon,protocol)* Add diff file navigation, single-file folding, and hunk/file discard (T35)
- *(core,daemon,tui,cli)* Add multi-agent playbooks and Markdown session export (T36)
- *(tui)* Show project name in terminal window title
- *(tui)* Show session status glyph in terminal window title
- *(tui)* Show :web status in popup instead of status bar
- *(web)* Project-scoped mobile companion with overview tab and fuller event mirroring
- *(tui)* Add Project right panel and Grid center view
- *(daemon)* Quota-aware spawn, QUOTA_WARN bus alerts and installable termade-ade skill
- *(tui)* Add inject_skill settings toggle and :skill command (T42)
- *(web)* Fetch model lists from daemon via list_models (T44)
- *(tui)* Show :quota as a popup with per-window progress bars (T45)
- *(collab)* Warn worktree agents that git stash is shared across worktrees
- *(daemon)* Auto-resume on restart, shared cargo target for worktrees, early quota notice (T46)

### 🐛 Bug Fixes

- *(web)* Fix QR code format bits, interleaving, and terminal rendering; support query token and auth prompt
- *(web)* Fix QR encoder so codes are scannable
- *(adapter)* Avoid procps kill misparsing -<pgid> as -1
- *(web)* Replace stale model catalog with TUI's Claude list (T43)
- *(adapter)* Treat Claude allowed_warning rate limit as not reached
- *(web)* Extend QR encoder to v9 for project-scoped URLs
- *(web)* Distinguish user prompts from agent replies in transcript

### 📚 Documentation

- Update README, in-app help and tickets for role selection and pre-commit checks
- *(tickets)* Add T32-T36 implementation specs
- *(tickets)* Add T37 ticket for token-efficient inter-agent communication
- *(readme)* Add Coordinator and Worker collaboration walkthrough
- *(tickets)* Add T39-T43 and index T37
- *(tickets)* Close T32 and link the T39 regression
- *(tickets)* Mark implemented T33-T36 as done

### 🎨 Styling

- *(tui,daemon)* Format codebase and sync i18n catalogs

### ⚙️ Miscellaneous Tasks

- *(ci)* Add pre-commit verification checklist and setup-hooks script
- *(makefile)* Add pre-commit target for one-command verification
- *(release)* Add prepare-release workflow and fix BSD sed in release-bump
- *(release)* Fix empty bumped version in prepare-release and use English messages

## [0.5.0] - 2026-11-17

### 🚀 Features

- *(tui)* Show session model and effort below transcript
- *(tui)* Scope bus messages and tasks to the current project

### 🐛 Bug Fixes

- *(tui)* Copy transcript message by index and improve clean/bus behavior
- *(tui)* Show sub-agent sessions and reduce sidebar crowding
- *(tui)* Make clean remove all ended sessions and honor force
- *(daemon)* Allow removing ended sessions sharing cwd with live ones
- *(tui)* Map session clicks by two-line row height
- *(tui)* Do not count restored bus history as unread
- *(daemon,i18n)* Restore blocking web sockets on macOS and sync translations
- *(daemon)* Use mock agent binary in integration tests

### ⚙️ Miscellaneous Tasks

- *(tui)* Simplify session meta warning color
- Set job timeouts to prevent runner hangs

## [0.4.0] - 2026-11-16

### 🚀 Features

- *(tui,daemon)* Allow configuring and launching web companion from TUI
- *(ui,daemon)* Allow user to customize web version port
- *(release)* Integrate git-cliff for changelog generation and automated releases

### 🚜 Refactor

- *(ui,daemon)* Rename mobile companion to web version support

## [0.3.0] - 2026-11-16

### 🚀 Features

- *(daemon,tui)* Implement T28 Tailscale remote integration, token persistence, and auto-reconnect
- *(tui)* Implement multi-host aggregated view and remote routing (T29)
- *(daemon)* Implement mobile companion web interface and terminal QR code (T30)
- *(web)* Redesign mobile companion for native thumb-first mobile experience
- *(web)* Replace excessive emojis with SVG icons and expand model picker and session controls
- *(web)* Replace native dropdowns with segmented pickers and selectable model lists
- *(web)* Restructure transcript into conversational turns grouping text, thoughts, and tools
- *(web)* Add project badges, top session switcher sheet, and disable double-tap zoom
- *(tui,web)* Support direct link clicks in TUI and interactive file pills with markdown rendering in web
- *(web)* Support mobile preview of text and image files with line anchor jumping

### 🐛 Bug Fixes

- *(tui)* Show Ctrl-F effort hint when spawning session
- *(tui)* Show and open markdown links in transcript
- *(web)* Fix WebSocket field mapping and complete transcript action controls
- *(web)* Restructure header into two-tier layout to prevent crowded session info
- *(web)* Redesign session cards and grid to prevent layout crowding on mobile
- *(web)* Polish circular close button with SVG icon and add bottom cancel option for sheets
- *(ci)* Resolve clippy type complexity warnings, format code, and complete i18n translations

### 📚 Documentation

- *(tickets)* Add T28-T30 for Tailscale remote reconnect, multi-host TUI, and mobile web companion
- *(agents)* Enforce English Conventional Commits in guidelines

### ⚙️ Miscellaneous Tasks

- Release v0.3.0

## [0.2.0] - 2026-11-14

### 🚀 Features

- Runtime model/effort switching, settings panel, agent-spawn guardrails, native slash commands
- *(i18n)* Add gettext .po infrastructure and translate settings panel
- *(i18n)* Translate TUI strings via tr!
- *(i18n)* Translate daemon, adapter and core user messages
- *(i18n)* Translate CLI messages; parse ask message id by msg_ prefix
- *(i18n)* Translate CLI --help via generated tr_noop list; disable msgmerge fuzzy matching

### 📚 Documentation

- *(tickets)* Add T27 plan for English UI via gettext .po
- *(i18n)* English translations, translation guide, T27 status

### 🎨 Styling

- Use half-width parentheses in zh-TW text per taiwanese-tech-writing

### ⚙️ Miscellaneous Tasks

- Release v0.2.0

## [0.1.1] - 2026-11-13

### 🐛 Bug Fixes

- *(tui)* List all Claude model versions in model picker

### 📚 Documentation

- *(readme)* Add prebuilt binary and cargo install --git instructions

### ⚙️ Miscellaneous Tasks

- Release v0.1.1

## [0.1.0] - 2026-11-13

### 🚀 Features

- M0 skeleton + M1 native agent adapters
- M2 collaboration core (ade mcp server, bus inbox/wait/ask, guardrails)
- M3 workspace/review, M4 polish/policy/sleep/replay, M5 remote TCP
- *(tui)* Markdown rendering, transcript scrolling, diff gutter, responsive layout
- *(tui)* Echo prompts, add copy, mouse scroll and cursor editing
- *(daemon)* Make mcp surface english
- *(tui)* Drag-select copy, hide thoughts by default, cut redundant redraws
- Config.toml and per-agent model selection (T11)
- *(daemon)* Harden remote mode and socket dir (T05)
- Session permission in state, parent cap, role/agent permission config (T12)
- *(policy)* Daemon is the single approval decision point (T04)
- *(tui)* Add three/two/tabs layout modes (T13)
- *(tui)* Ctrl-E permission picker with bypass confirmation, show !bypass (T12)
- Event log rotation with snapshot and write-failure reporting (T08)
- *(worktree)* Support dry_run on merge (T02)
- *(adapter)* Wire bin field from config.toml to adapter spawn (T11)
- *(tui)* Persist layout mode preference in config.toml (T13)
- *(tui)* Show log failure indicator in header and propagate health (T08)
- *(policy)* Forward Claude approvals through ade_approve MCP tool (T04)
- *(adapter)* Select model for ACP agents via session/set_config_option (T11)
- *(adapter)* Pass model and sandbox to codex thread/start (T11, T12)
- Remove sessions (ade rm / SessionRemove) and clean up failed spawns
- *(tui)* Space which-key menu, ':' command line, agent/model picker
- *(tui)* Command hints popup and live model lists for opencode/agy
- *(tui)* List Codex models via 'codex debug models'; make failed-spawn test independent of installed agents
- Reasoning effort for spawn (CLI, config, MCP, TUI picker)
- File and image attachments in prompts
- *(tui)* Fuzzy project file search for @ attachments
- Detect quota/rate limits and hand a session off to another agent
- Show agent account quota (Claude rate_limit_event, Codex account/rateLimits)
- Quota warning notes and opt-in automatic handoff
- Show per-session context usage
- *(tui)* Help panel and slimmer chrome
- *(tui)* Fold consecutive tool calls in transcript (O to expand)
- *(tui)* Input history (up/down, persisted) and per-session prompt queue
- *(tui)* Multi-line prompt input (Ctrl-J/Shift-Enter, soft wrap, growing box)
- *(tui)* Show which project each session belongs to; P/:scope to filter
- *(tui)* Project chip at row start and grouping when showing all projects
- *(tui)* Confirm shutdown, :stop for this project, survive daemon disconnect
- *(tui)* Notify on turn end, pending approval, failure and quota limit (T15)
- *(daemon)* Unblock tasks when their dependencies finish (T18)
- *(tui)* Task view grouped by status with assignee jump and :task-status (T18)
- *(tui)* Search in transcript and diff views (T16)
- *(cli)* Add shell completions and dynamic session completion (T21)
- Resume ended sessions in their original agent conversation (T14)
- Inject collaboration instructions into spawned agents (T20)
- *(budget)* Enforce session/tree cost and child agent limits (T17)
- *(daemon)* Move prompt queue from TUI to daemon (T19)
- *(adapter)* Surface agent errors in transcript and status note (T23)
- *(tui)* Default to two-column layout (Bus hidden); add T24 ticket
- *(bus)* Forward messages for handed-off sessions to their successor (T24)
- *(bus)* Nudge unread messages when recipient returns to idle; judge over_budget on successor (T25)

### 🐛 Bug Fixes

- *(daemon)* Wake idle workers for broadcasts and task assignments
- *(tui)* Render markdown tables with display width
- *(daemon)* Safe merge and gc for session worktrees (T02, T03)
- *(daemon)* Restore state from event log on restart (T01)
- *(daemon)* Validate socket dir and capture errors in ensure_daemon
- *(cli)* Restore 'ade spawn --kind/--prompt', parse kind:model, show permission in sessions
- *(adapter)* Stop status/cost flicker from claude adapter
- Readable transcript tool lines and prune stale sessions on restart
- *(tui)* Render tool lines raw, unwrap MCP text results, clearer live count, prune ended sessions after 1h
- *(daemon)* Tighten own socket dir to 0700 instead of refusing to start
- *(tui)* Pick model and effort separately; effort optional (Ctrl-F)
- Spawn in the caller's project (not the daemon cwd); default to this project's sessions
- *(config)* Ignore repo-level notify_command (T15)
- *(daemon)* Keep shared worktree until the last session is removed; tolerate missing branch (T22)
- *(bus)* No duplicate nudge after handoff; nudge after raising budget (T25)

### 🚜 Refactor

- *(daemon)* Extract git, paths, client modules and move tests (T09, part 1)
- *(daemon)* Extract logwriter and server modules (T09, part 2)
- *(tui)* Extract draw and tests modules (T09, part 3)
- *(daemon)* Extract bus module (T09, part 4)
- *(daemon)* Extract handlers module (T09, part 5)
- *(tui)* Extract app, diff, clipboard, mouse, input, commands modules (T09, part 6)
- *(cli)* Extract subcommands to src/cmd/ (T09, part 7)

### 📚 Documentation

- Add improvement tickets from code review
- Sync DESIGN/README with implementation and make Makefile portable (T10)
- Research agent model selection and approval forwarding
- Add MAINTAINING.md listing what must be updated together
- Unify termade description
- Document O (tools fold)
- Help and README for multi-line input
- Scope default
- *(tickets)* Add T14–T21
- *(tickets)* Mark T14–T21 done
- *(tickets)* Add T22 (shared worktree remove) and T23 (surface agent errors)
- Record T22/T23 manual verification
- Record T24 manual verification
- *(tickets)* Mark T01–T13 done; add T25 (unread nudge on idle)
- Record T25 manual verification
- Rewrite README, add English version, and enforce Taiwanese tech writing rules
- Configure agent skills (issue tracker, triage labels, domain docs)
- Add MIT LICENSE, repository metadata, and Orca acknowledgement

### ⚡ Performance

- *(tui)* Throttle transcript markdown rebuild while streaming
- Move log IO out of lock, bound client queues, tolerate poisoned locks (T07)

### 🎨 Styling

- Apply rustfmt across workspace

### 🧪 Testing

- *(tui)* Cover tables/links/strike; add Q to shut down daemon
- Add CI workflow, fake-claude adapter and daemon e2e tests (T06)
- Mark fake_claude.sh executable in git
- *(tui)* Fix wire-format assertion in hidden bus test
- Flush log before restore in prune/restart tests
- *(completions)* Canonicalize temp dir for macOS symlinked /var

### ⚙️ Miscellaneous Tasks

- Rename ade to termade (crates, binary, env vars, paths, docs)
- Ignore .fuse_hidden files
- Add release workflow (build binaries and publish GitHub Release on v* tag)
- *(release)* Add macOS universal2 binary
- Fix release version check; make fake_codex.sh executable

### Build

- Add Makefile and ignore dist/
- Make project directly installable via cargo install

### Merge

- T05 remote mode security
- T10 docs and Makefile
- T13 TUI layout modes
- T07 and T08

### Termade

- Changes from t15-notify
- Changes from t21-compl

### Tui

- Trim hint text in titles and status bar

<!-- generated by git-cliff -->
