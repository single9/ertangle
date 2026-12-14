# Changelog

All notable changes to this project will be documented in this file.
## [Unreleased]

### 🚀 Features

- *(tui)* A prompt sent with Enter while the agent is busy shows dimmed with `[等待送達]` until the agent takes it, then becomes a normal prompt line where the agent read it. Claude (`--replay-user-messages`) and Codex (`userMessage` items) report when they take it; other agents count as taking it when the turn ends. The Web UI shows it the same way (T201)
- *(web)* `:` and `/` split the Web command palette like the TUI's command lines: `:` lists and runs the Web version's own commands (`:merge`, `:diff`, `:exec`…), `/` only the selected agent's slash commands, titled with the agent and sent to it even when a built-in shares the name; `//name` still forwards. `/name` that only exists as a built-in and `:name` that only the agent has send nothing and point to the other prefix. Two buttons above the input open either side on a phone (T200)
- *(tui)* Queued prompts appear dimmed at the end of the transcript (and in Grid panes) with a `[queued]` tag until delivered

- *(tui)* The header's session count and cost follow the project scope, like the task count next to them
- *(tui)* The project strip is quieter: a failure is reported only until you look at its project or session, also after the TUI restarts (it was reported until `:clean`), and failed and running are marks without a count; waiting keeps its count
- *(tui)* The Transcript title keeps what matters when it is narrow: after the session's identity come context usage, agent and model, cost, background processes, effort, role and permission, with the scroll position and the transport last
- *(tui)* The agent quota summary moves from after the view tabs to the start of the header's right-hand summary, so it no longer reads like another tab; it is the first part dropped on narrow terminals
- *(tui)* The project strip is quieter: a failure is reported only until you look at its project or session (it was reported until `:clean`), and failed and running are marks without a count; waiting keeps its count
- *(tui)* `:` and `/` open separate command lines: `:` lists and runs ertangle commands only, `/` (and a leading `/` in prompt input) only the selected agent's slash commands, with the agent named in the hint box and `/` or `:` as the prompt. A name on both sides goes to the side of the key (`/model` reaches the agent); `//name` still forwards. `/name` that only ertangle has sends nothing and points to `:name`, `:name` that only the agent has points to `/name`. The Web UI's `/` gives a name the agent reported to the agent too (T199)
- *(tui)* A line under the input sets it apart from the status line and takes the accent colour with the separator above while typing
- *(tui)* Code blocks no longer draw their ``` fences: a block with a language gets a header row with its name, a block without one starts directly with the code
- *(tui)* The header and the project strip merge into two rows: projects with the session count, open tasks and total cost on the first, view tabs drawn like the strip (no brackets or key hints) on the second. The `ertangle` and project badges are gone, the main area gains a row, view tabs can be clicked, and `in / out` token counts move to `:quota`. Narrow terminals drop the cost, then the tasks, then the session count, and shorten the view tabs to their first letters (T197)
- *(tui)* Main panels lose their boxes: each keeps a one-row title, columns are divided by one vertical line and the right column's panels by one horizontal line; the focused panel shows in its title. The Transcript's bottom border (agent, model, cost, background processes) moves into its title, which names the project only when all projects are shown. The input becomes a separator line and a `›` prompt coloured by its state, with the mode hint as placeholder. Overlays keep their boxes. A 100x24 terminal shows three more rows of transcript (T198)

### 🐛 Bug Fixes

- *(adapter)* ACP sessions no longer lose a prompt sent while a turn runs: agents such as OpenCode reject a second `session/prompt` ("Session already has an active ACP prompt"), so prompts now wait in the adapter and go out when the turn ends (T201)
- *(adapter)* Queued ACP prompts: the session no longer turns Idle between them (bus messages and turn-end work waited for the real end), each one stops showing as pending when it is sent, and an interrupt or a usage limit drops the waiting ones with one note saying how many were not sent instead of sending them anyway
- *(adapter)* Claude's `/compact` output reaches the transcript again: with `--replay-user-messages` it arrives marked as a replay and was dropped
- *(tui)* A pending prompt is matched to the agent's echo by its whole text or its first line as a line of its own, so a short prompt such as "ok" no longer settles on any echo that contains it; the Web UI uses the same rule
- *(daemon)* A prompt whose send fails no longer stays pending and then looks delivered: it is shown at once with a note that it was not sent. Prompts sent to a session that is starting, failed or just woken are shown at once instead of waiting for an echo
- *(tui)* The record of failures already looked at keeps the ids of sessions that still exist when it is full
- *(tui)* A review comment names the line by its number in the file (as the Diff gutter shows it), not by its row in the diff, so the agent is pointed at the right line
- *(tui)* The selected line of the Diff view is tinted instead of drawn in reverse video, which turned its line-number columns into red and green blocks
- *(tui)* Flow follows the project scope for tasks: "blocked by" edges and the task counts in its summary showed tasks of other projects. With several hosts, the Tasks view, the `Bus / Tasks` pane, the header task count and the Bus now follow a project switched from the strip instead of the home project

## [1.12.0] - 2026-12-13

### 🚀 Features

- *(tui)* Chips of the project strip are numbered: `Space 1`-`Space 9` switch straight to that project and `Space 0` to all projects
- *(tui)* A project strip under the header shows every project's state (waiting for you, failed, running) whenever there are two or more projects; click a chip or press `,` / `.` to switch. It replaces the compact project switcher at the top of the sidebar (T194)
- *(tui,web)* Agent slash commands read as the agent's own: hints name the agent, the status line no longer says they were forwarded, the transcript shows them as commands, and Claude's local command output (`/context`, `/usage`…) is shown as command output; it was previously dropped after a streamed turn (T193)
- *(xhost,tui)* The TUI can view and control a paired host that has no listener: the local daemon proxies the client protocol over a stream of the host link (`ProxyHost`), and the other daemon serves a stream declaring `ClientStream` like a directly connected paired client
- *(xhost)* Host-to-host links are now one multiplexed `IKpsk2` connection on a small tokio runtime (preamble byte 3; remote TUI and Web clients are unchanged): each relay request has its own stream, requests to a machine without a listener use streams over the link it dialed, and bundle transfers work over that reverse direction too. The feature was never released, so there is no wire compatibility: update both hosts together (T189)
- *(xhost)* Cross-host tuning keys become constants (the feature was never released, so there is no migration): `max_hops`, `rate_limit_per_min`, `max_transfer_bytes`, `staging_cap_bytes`, `staging_dir`, `xfer_retry_attempts` and `staging_ttl_hours` are no longer read from `[cross_host]`; `scratch_max_sessions`, `scratch_max_mb` and `scratch_ttl_hours` stay configurable (T186)
- *(xhost,cli,tui)* One host record: `[hosts.<name>]` (`public_key`, `token_file`, optional `addr`, `enabled`, `paired_at`) replaces `[remotes]` and `[cross_host.peers]`, so pairing writes exactly one record per side and the two tables can no longer drift apart. `ertangle xhost` and `ertangle remotes` merge into `ertangle hosts` (list, status, pair, enable, disable, forget, rename) and TUI `:xhost` / `:remotes` into `:hosts`; `revoked` becomes `enabled = false`, and `via`, `full_control`, `auto_connect` and `default_cwd` are gone. Forgetting or disabling a host closes its links in both directions. The feature was never released, so there is no migration: old entries are ignored and hosts must pair again

- *(xhost)* Removed the legacy and restricted cross-host paths (the feature was never released, so there is no migration): the pair-code relay flow and one-way pairing, plaintext host links and the JSON transfer fallback (`require_encryption`), the `trusted` flag and `xhost trust`, host-to-host use of the shared token or hand-written per-host tokens, restricted peers (`full_control`, `pair_full_control`, `allow_spawn`, `allow_projects`, `allow_scratch`, `reception_policy`, consent questions) and `project_map` / `clone_dir`. Every paired host may message, transfer and spawn; remote workers are capped at `auto` permission and the peer's `args` / `inherit_from` are ignored. Projects resolve by name on the receiving host (exact name, else ask the receiving user between similar names, else an error pointing to `scratch@host`), and a remote spawn shows a TUI notification instead of asking for consent (T184)
- *(tui)* Removed the Host Tree sidebar mode, its `S` key, `:sidebar` command and per-host fold state; the sidebar always uses the project × host Scope view (`H` still filters by host). `[tui].sidebar_mode` is now ignored (T187)
- *(xhost,cli,tui)* A machine without a remote listener can pair and receive reports and messages from its workers: paired hosts send requests back over the connection it keeps open (`[remotes]` entry with `via = "reverse"`), and the paired host appears in the other side's TUI without a restart. Pairs made earlier without a listener must be paired again
- *(tui)* Live sessions that another host spawned here are always listed, whatever the project scope, and tagged with the spawner's `@host`
- *(tui)* Workers spawned on another host are nested under the session that spawned them, with a dimmed read-only row while that host is not connected
- *(xhost,cli,mcp)* Scratch sessions: `--scratch` / `scratch@host` runs an agent in a throwaway directory without a project and removes it on kill, rm or after `scratch_ttl_hours` (T180)
- *(xhost)* Remote spawn no longer assumes a similarly named project: the receiving user is asked, and a missing project can be cloned from the sender's git remote after approval (`[cross_host].clone_dir`) (T179)
- *(xhost,cli,tui)* Paired hosts are identified by their key: renaming a machine no longer breaks the pairing, awkward or duplicate names get a usable alias, and `ertangle xhost rename` changes it (T179)
- *(xhost)* One pairing now works in both directions: each side stores a `[remotes]` entry and a paired peer with its own token, replies and `project@host:target` work without `project_map`, and forgetting or revoking a host cuts both directions (T179)
- *(xhost,mcp)* `@host` spawns the caller's own project on that host, `ertangle kill` / `ertangle_kill` end workers spawned elsewhere, and cross-host worker ownership survives daemon restarts
- *(xhost)* Pairing no longer fails with "host name format" on macOS / Windows: without `/etc/hostname` the daemon announced the reserved name `local`; it now uses `gethostname(2)` (or `COMPUTERNAME` / `HOSTNAME`), sanitized to the pairing alphabet
- *(tui,web)* Web pairing links scope the project by its directory name only, so QR codes and copied links no longer reveal the full local path; the page maps the name back to a known project (all projects if unknown or ambiguous)
- *(tui)* Settings: cross-host rows show translated values (開/關, permission labels), "Paired hosts and devices" now lists paired Web / phone devices, and the public-address row no longer claims plaintext transport
- *(tui)* The Web pairing QR popup shows the remaining validity and `r` issues a fresh one-time code in place (without overwriting the clipboard)
- *(daemon,tui,web)* Pair Web / phone devices with one-time QR links and revocable per-device tokens (`ertangle web qr|devices|revoke`, `[web].accept_master_token`); QR codes, copied links and Web status messages no longer contain the master remote token (T176)
- *(daemon,mcp)* Resolve worker merge conflicts automatically: MCP/CLI merges auto-resolve trivial hunks or hand the conflict to the worker (`resolve`, `[git] auto_resolve_conflicts`, default on); `CHANGELOG.md` uses `merge=union` (T175)
- *(cli)* Queue concurrent `ertangle check` Rust runs that share a cargo target directory behind an advisory lock (`<target_dir>/.ertangle-check.lock`, optional `ERTANGLE_CHECK_LOCK_TIMEOUT` seconds), avoiding spurious doctest `E0463` failures (T174)
- *(daemon,tui)* Add task amendments: `ertangle_task_update(amend=...)` appends numbered `A<n>` changes and wakes the assignee with `TASK_AMENDED`; `review`/`done` is rejected until the assignee acknowledges them via `ack_amendments` (creator can force-close); TUI task panel shows an amended marker (T168)
- *(adapter)* Accept `agy models` ids with an effort suffix (e.g. `claude-sonnet-5-5-high`) by splitting them into the ACP model option and its effort option; an explicit effort still wins
- *(tui,config)* Add TUI Theme system with 6 built-in presets (`amber` warm default, `monochrome`, `tokyo-night`, `catppuccin-mocha`, `light`, `ansi`), global `[tui.theme_colors]` overrides, custom `~/.config/ertangle/themes/<name>.toml` themes (`base` inheritance + token overrides), live-preview theme picker in Settings (`Space ,` -> Interface -> Theme, `Esc` revert), and `:theme [name]` command with Tab completion (T159)
- *(daemon)* Add CLI collaboration fallback rule (`ertangle sessions|send|task-update|status`) with `ERTANGLE_SESSION` / `ERTANGLE_SOCKET` for PTY and non-MCP sessions (T139)
- *(tui,daemon)* Add `:login <agent>` and `:shell` / `:interactive [cmd]` suspend-TUI passthrough with `Request::RefreshAuth` and `--remote` guard (T141)
- *(tui,daemon)* Group multi-host sidebar under selectable collapsible host headers, keep `scope_here` local-only, enforce strict `HostRouter` routing, and add `[remotes.<name>].default_cwd` (T142)
- *(tui,daemon)* Add `:remotes` management panel (`c`/`d`/`r`/`a`), per-host control channels, backoff reconnect, and `[remotes.<name>].auto_connect` (T143)
- *(tui)* Aggregate cross-host and cross-project pending approvals/questions with `⏸N` badges and `w` jump (T140, T144)
- *(tui,daemon)* Support removing inactive projects from the project picker (`Ctrl-D` / `Delete` into `[tui].hidden_projects`) and prompt on unknown startup directories (T147)
- *(tui)* Group multi-host sidebar by project (`@host` on remote headers, one-line stubs for offline/empty hosts), split Ended into per-host sub-folds, list all hosts' projects in the project picker, and spawn with project root `cwd` from project headers (T149)
- *(daemon)* Add `[cross_host]` project map and receive allowlist (default deny), `project@host:target` parsing limited to registered `[remotes]` hosts, and a root-commit hint that is never auto-applied; routing unchanged (T151)
- *(daemon)* Forward `project@host:target` messages and `ertangle_ask` to remote daemons over the `--remote` + token channel with receiver allowlist, relay-only connections (no spawn/approve), hop-count loop detection, per-remote rate limiting, and fail-fast offline handling (T152)
- *(daemon)* Replace per-message cross-host connections with one pooled long-lived relay connection per remote host, multiplexed by request id (`RelayAck`), with heartbeat, exponential-backoff reconnect, and immediate `timed_out` + reason for in-flight asks on disconnect (T152b)
- *(daemon,tui,protocol)* Add resumable cross-host `git bundle` transfer: 1 MiB hashed chunks over the relay connection behind a swappable `ChunkCodec`, whole-content hash verification, sender-side size cap (500 MB) and receiver staging cap (2 GB) configurable under `[cross_host]`, resume by receiver-reported missing chunks, 24 h staging purge, exponential-backoff auto retry then manual `XferResume`, no-common-ancestor refusal, and TUI progress line (T153)
- *(daemon,core)* Add cross-host audit trail (`Event::XHostAudit`) in the existing event log for message send/receive, transfer start/resume/complete/fail and rejected requests (allowlist, rate limit, hop loop, relay-only gate), recording only sizes and SHA-256 hashes (never bodies or bundle content); query with `ertangle replay --xhost [--host H] [--project P]` (T155)
- *(daemon,protocol)* Add binary chunk frames for cross-host transfers: a JSON header line followed by exactly `blob_len` raw bytes (about 25% smaller than base64), negotiated through `Hello.caps` / `RelayAck.caps` (`xfer-bin`) with automatic JSON+base64 fallback for older peers; the length is validated against 1 MiB + 4 KiB before any allocation or read, reads have a 30 s deadline, and oversize, un-negotiated, truncated or hash-mismatched blobs close the connection (T156)
- *(tui,daemon,core)* Unify the multi-host sidebar into orthogonal Scope (project × host filter, grouped or flat with right-aligned `@host` tags) and Host Tree (`Host → Project → Session`) modes, sync `State::project_map` for cross-host logical project resolution, and make the Header badge follow the active scope with clickable host pills (T158)
- *(daemon,tui,cli,web)* Add cross-host pairing with a 6-digit code, on-demand spawn consent on the receiver (allow once / always allow project / deny), and `[cross_host]` controls via `ertangle xhost`, `:xhost`, the settings Cross-host section and the Web UI (T161)
- *(daemon,protocol,cli)* Replace manual `remote.token` copying with SPAKE2 pairing that derives per-host tokens (`ertangle xhost pair <name> <host:port>`, `:remotes <name> <host:port>`) (T162)
- *(daemon,protocol,cli,tui)* Encrypt remote connections with Noise (`IKpsk2` for paired hosts with pinned keys, `NNpsk0` for token-only clients); pinned peers are refused over `NNpsk0`, and `[remote].require_encryption` (default `true`) refuses plaintext (T163)
- *(daemon,cli,tui)* Give paired hosts full control by default (`[cross_host].pair_full_control`, switchable per host); full-control hosts skip spawn consent (T164)
- *(daemon,tui,cli,web)* Unify paired-host records with trust-file migration; add `ertangle xhost hosts|revoke|unrevoke|forget`, an Inbound tab in `:remotes`, and a Web UI revoke button (T165)
- *(daemon)* Defer a task's worker spawn until quota is available (`defer_until_quota` / task `spawn` spec), persisted across restarts (T169)

### 🐛 Bug Fixes

- *(xhost)* A transfer refused for a hash mismatch now says which hashes and sizes differ (and the stream of a bad chunk); the daemon log lists the first 32 chunk hashes on both ends
- *(cli)* A failing `ertangle check` now lists every failing test first, as `binary::path::test` with the start of its panic or error message (6 lines each, 20 tests), instead of possibly ending on cargo's `test failed` line and unrelated output (T192)
- *(daemon,mcp)* One wake per task completion: later `TASK_DONE` / `TASK_BLOCKED` copies stay in the inbox, a forwarded copy the new session already has is dropped, the unread reminder skips messages already injected or read, and workers are told to report only through `ertangle_task_update` (T191)
- *(daemon)* A reused worker can be merged again: resuming a session whose worktree was swept after a merge recreates the worktree and branch instead of moving it to the main repo without a branch, and an idle worker with nothing unmerged is fast-forwarded before it gets a new task (T190)
- *(tui)* Project strip: the current project and projects waiting for you are filled pills (accent and warning colour) instead of bracketed, underlined text.
- *(auth)* Claude credentials with a refresh token are no longer reported as expired when only the access token has lapsed.
- *(quota)* Claude's weekly Fable allowance is shown as the `fable-7d` window, stays visible after turns on other models (they do not report it), and only counts for sessions on a Fable model.
- *(daemon,mcp)* Everything ertangle puts into an agent conversation (bus nudges, briefs, merge-conflict prompts, tool replies) is in English; the UI keeps its language
- *(xhost,mcp)* Workers spawned on another host, scratch ones included, can report back to the session that spawned them, and be messaged by it without naming a project
- *(daemon)* Idle sessions survive a daemon restart as sleeping instead of failed: a message, task handoff or prompt resumes them, so a coordinator waiting for `TASK_DONE` is woken
- *(web)* The Web server answers `400 Bad Request` to a malformed `Content-Length` (previously read as an empty body) and to a `/api/pair` body that is not valid JSON (previously `401`) (T177)
- *(adapter,collab)* Warn when a native ACP `ask_question` call dangles and steer Antigravity sessions to `ertangle_question`
- *(adapter)* Inject `ertangle` MCP server into OpenCode via `OPENCODE_CONFIG_CONTENT` to survive idle location-service eviction without duplicate child processes (T138)
- *(tui)* Widen project picker modal and align styled columns by unicode display width with active projects first (T146)
- *(tui)* Rebind spawn permission policy cycling from `Ctrl-E` to `Shift-Tab` (`BackTab`) so `Ctrl-E` works as Emacs end-of-line (T150)
- *(core,daemon)* Check Antigravity `3p-*` quota windows for Claude/GPT models and Gemini windows for the rest, in the spawn gate, fallback and `QUOTA_WARN` (T166)
- *(daemon)* Warn when a task is assigned to an unreachable session, report agent, model and limit when a worker ends, return early-limited tasks to `todo`, and stop counting finished idle workers toward `max_children` (T167)
- *(test)* Isolate `tests/completions.rs` so it passes inside agent worktrees (T171)

### ⚙️ Miscellaneous Tasks

- *(hooks)* Run only light pre-commit checks on worker worktree branches (`ERTANGLE_FULL_HOOK=1` forces the full set) (T170)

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
