# Configuration, Security, Remote & Web Guide

[English](CONFIG.md) | [繁體中文](CONFIG.zh-TW.md)

Configuration reference for `config.toml`, `policy.toml`, environment variables, remote/Tailscale multi-host setups, and the mobile Web PWA.

---

## Configuration File (`config.toml`)

`ertangle` merges global settings (`~/.config/ertangle/config.toml`) with project-level overrides (`<repo>/.ertangle/config.toml`):

```toml
[tui]
layout = "two"                    # Default layout: "two" | "three" | "tabs"
language = "auto"                 # Global only: UI language: "auto" (from the locale) | "zh-TW" | "en"
theme = "mint"                    # Global only: TUI theme preset or custom theme name (see "TUI Theme")
notify = ["bell", "command"]      # Notification methods: "bell" | "osc9" | "command"
notify_command = "notify-send ertangle \"$ERTANGLE_NOTIFY_TEXT\""
notify_min_turn_secs = 10         # Turns shorter than this threshold do not notify
prompt_times = true               # Show when each prompt was sent and how long its turn took
hidden_projects = []              # Global only: project paths hidden from the TUI project picker (managed via Ctrl-D / Delete)

# [tui.theme_colors]              # Global only: per-token color overrides (applied after preset/file)
# accent = "#ea9a66"
# muted = "dark_gray"

[power]
# Global only (repo-local config cannot enable it); can also be toggled in TUI :settings
keep_awake = false                # Holds caffeinate (macOS) or systemd-inhibit (Linux) while daemon runs

[update]
# Global only; see "New Version Check" below
check = true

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
# Remote TCP listener (global-only; also in TUI :settings, tab 7: Remote; takes effect after a daemon restart)
# `ertangle daemon --listen / --token-file / --insecure-listen-public` flags take precedence over this section
addr = "tailscale"                # "tailscale[:port]" (default port 7420) | "127.0.0.1:7420" | "0.0.0.0:7420"
# enabled = false                 # false keeps addr but disables the listener
# token_file = "~/.config/ertangle/remote.token"  # permissions must be 0600 or 0400; defaults to remote.token
# allow_public = false            # required for non-loopback, non-Tailscale addresses (private networks only)

[hosts.workstation]
# Paired hosts (global only; written by `ertangle hosts pair`, normally not edited by hand)
public_key = "..."                # The host's pinned public key; this is its identity
token_file = "~/.config/ertangle/tokens/workstation.token"
addr = "100.64.0.5:7420"          # Optional; absent means reachable only over the connection it keeps open to this machine
enabled = true                    # false keeps the record but cuts its connections and refuses it
paired_at = 1767225600

[limits]
session_usd = 5.0                 # Max USD budget per session
session_tokens = 30000000         # Cache-weighted effective token cap (uncached + cache_write + cache_read/10 + output) for agents without USD reporting; 0 disables
tree_usd = 15.0                   # Max USD budget for parent-child tree
warn_percent = 80                 # Warning threshold percentage
max_children = 5                  # Max concurrent child sessions per parent
max_depth = 3                     # Max sub-agent spawn hierarchy depth

[defaults]
# trusted_projects = ["/home/me/my-repo"]  # Global only: projects whose own config applies in full (see "Trusted projects")

[handoff]
warn_percent = 90                 # Warn with :handoff suggestion at 90% quota
auto = false                      # Automatically hand off on quota exhaustion (default false)
fallback = ["codex", "claude:sonnet"]

[auto_compact]
enabled = true                    # Automatically send /compact to idle sessions over threshold
threshold_percent = 80            # Context usage percentage threshold (clamped to 10..=95)
max_tokens = 0                    # Optional absolute token cap (default 0 = disabled, percentage-only; non-zero clamped to >= 20000)
mid_turn = true                   # Checkpoint busy sessions over threshold, compact at idle, then resume
idle_minutes = 0                  # Optional warm idle auto-compact delay in minutes (0 = disabled; non-zero clamped to 5..=58, skipped once the 60-minute cache TTL passes, also editable in TUI :settings)
idle_min_tokens = 150000          # Minimum context tokens for warm idle auto-compact (clamped to >= 20000)
idle_roles = ["coordinator"]      # Roles eligible for warm idle auto-compact (default: coordinator only)
cold_hint_min_tokens = 150000     # Minimum context tokens before showing the cold-cache hint in TUI/web UI (clamped to >= 20000, also editable in TUI :settings)

[roles.coordinator]
auto_compact_max_tokens = 120000  # Per-role override for [auto_compact].max_tokens (0 disables cap for this role)

[roles.worker]
auto_compact_max_tokens = 250000  # Per-role override for [auto_compact].max_tokens (also editable in TUI :settings)
# allowed_models = ["haiku", "sonnet"]  # Global only: substring allowlist for child spawns (empty = unrestricted; a spawn without a model counts as not allowed)
# blocked_models = ["opus"]             # Global only: substring blocklist for child spawns (a spawn without a model counts as blocked)

[collab]
instructions = true               # Inject ertangle collaboration rules into agent system prompt
delegation = "balanced"           # Coordinator delegation policy: "conservative" | "balanced" | "proactive"
inject_skill = false              # Append the `ertangle-ade` skill text to the collaboration rules
token_hints = false               # Inject concise tool-batching & output-limiting hints
extra = "Follow guidelines in CONTRIBUTING.md closely"

[sessions]                        # Global only: how long archived sessions stay available for :resume
archive_max = 100                 # Archived sessions kept
archive_max_days = 30             # Archived sessions that ended longer ago than this many days are deleted
auto_title = true                 # Name sessions after their first prompt
prompt_suggestions = true         # Suggest the next prompt in an empty input

[playbooks.tdd]
# Built-in playbooks: coord-review, tdd-pair, dual-review. Same-name settings override built-ins,
# enabled = false hides a playbook, and a same-name entry without `sessions` keeps the members.
# :settings toggles `enabled` and edits `description`; members (`sessions`) are edited here.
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

[review.suggest]
min_lines = 0                     # Added + removed lines threshold to suggest review (0 = off)
paths = []                        # Repo-relative globs that trigger a review suggestion, e.g. ["crates/ertangle-daemon/**"]

[git]
# Git & worktree settings (read only from global config for security)
pre_merge_command = "cargo test"  # Pre-merge validation command; non-zero exits abort merge
auto_resolve_conflicts = true     # MCP/CLI merges: auto-resolve trivial conflicts, otherwise hand off to the worker
```

> **Roles and model rules in the TUI**: `:settings` edits each role's `agent`, `model`, `effort`, `permission`, `read_only`, `allowed_models` and `blocked_models`, and `[agent_spawn] allowed_models`. The three model lists are global only. A project file that gives a role another `agent` does not inherit the global `model` of that role, unless the global settings give the role no `agent`. When a child spawn needs confirmation, the prompt names the setting that caused it (e.g. `roles.worker.blocked_models`).

> **Git, review and collaboration in the TUI**: `:settings` also edits `[git] pre_merge_command` (global only), `auto_merge_queue`, `auto_resolve_conflicts`, `[review] auto_archive_ephemeral`, `read_only_sandbox` (a project can only turn it on), `focus`, `[collab] extra`, `prompt_file` (global only), each role's `instructions`, and `[agent_spawn] shared_worktree_deps`, `symlink_paths`. Text typed there is a single line; edit the file for multi-line text. In project scope, list entries inherited from the global file are marked and can only be removed in global scope. A project `focus` list replaces the global one, and project `symlink_paths` are added to it.

> **Limits and handoff in the TUI**: `:settings` also edits `limits.max_depth`, `limits.session_tokens`, `roles.<role>.session_tokens` and `session_usd`, `agent_spawn.max_live_children` and `[sessions]` (all global only there; a project file can still lower the limits by hand), plus `defaults.max_agent_permission`, `[handoff]`, `auto_compact.idle_min_tokens`, `auto_compact.idle_roles` and `roles.reviewer.auto_compact_max_tokens`, which follow the Global / Project scope. Editing a list in project scope starts from the entries in effect. An empty `idle_roles` turns idle compact off for every role. A project cannot hold an empty `handoff.fallback`: removing every entry there goes back to the global list. Unlike the other lists, inherited entries of these two can be removed in project scope.

> **Per-agent and sandbox settings in the TUI**: `:settings` edits `[agents.<kind>]` (`bin`, `model`, `models`, `effort`, `args`, `env`, `allowed_tools`, `disallowed_tools`, `sandbox`) under tab 1 for the selected target agent, and `[sandbox] extra_rw_paths` (global only, absolute host paths) under tab 8. `env` is edited as `KEY=VALUE` entries and merges key-by-key across Global and Project scope; project `models`, `args`, `allowed_tools` and `disallowed_tools` lists replace the global list when non-empty and inherit it when emptied.

> [!TIP]
> If `<repo>/.ertangle/instructions.md` exists (up to 8 KB), its content is appended to the agent's system prompt during initialization.
>
> **Session token cap**: agents that report no USD cost (e.g. antigravity) are capped per session by cache-weighted effective tokens (`uncached + cache_write + cache_read / 10 + output`), with precedence `[roles.<role>] session_tokens` > `[limits] session_tokens` > built-in default. Workers default to 30,000,000 tokens; other roles are unlimited by default. `0` disables the cap. Project config can only lower it, never raise or disable it.
>
> **When a limit is reached**: at `warn_percent` a running worker is told to commit its work first. At the limit ertangle stops the turn, shows the session as `⊘`, marks its tasks `blocked`, and tells the coordinator that created them the usage and the number of uncommitted files. Press `Enter` on the session in the TUI, or run `ertangle budget`, to raise the limit; the interrupted turn then resumes. The limits can also be changed in the TUI under `Space ,` → tab 6 → **Usage limits**.
>
> **Project-level override scope**: `<repo>/.ertangle/config.toml` can override `[defaults]` (including `worker_order`, `agent`, `role`, `permission`), `[agents.*]`, `[roles.*]` (including `auto_compact_max_tokens`), `[collab]`, `[handoff]`, `[auto_compact]`, `[agent_spawn]` (`shared_cargo_target`, `shared_worktree_deps`, `symlink_paths`), `[git]` (`merge_strategy`, `auto_merge_queue`, `auto_resolve_conflicts`), `[review]`, and `[playbooks]`, and can tighten `[limits]`. Keys that guard permissions, or choose what is executed, apply in full only in [trusted projects](#trusted-projects-defaults-trusted_projects-global-only). Security/host settings (`defaults.trusted_projects`, `agent_spawn.worktree`, `max_effort`, `allowed_models`, `roles.<role>.allowed_models`, `roles.<role>.blocked_models`, `confirm`, `agent_spawn.auto_resume`, `agent_spawn.resume_after_quota`, `notify_command`, `pre_merge_command`, `[tui].theme`, `[tui].theme_colors`, `[tui].hidden_projects`, `[web]`, `[listen]`, `[power]`, `[update]`, `[sandbox]`, `[remotes]`, `[sessions]`) remain global-only. You can also press `s` inside TUI `:settings` (`Space ,`) to switch between Global and Project scope.

### Trusted projects (`[defaults] trusted_projects`, global only)

A project's `.ertangle/config.toml` comes with the repo, so it applies in full only to projects you trust. To trust the project you have open, turn on **Trust this project** in `:settings`, tab 8. **Trusted projects** below it lists every trusted path. A path also covers everything below it, including worktrees. Trust only your own repos: a trusted project can choose which program is started as the agent.

In a project that is not trusted, these keys can only tighten the global value:

| Key | What the project may still do |
| --- | --- |
| `defaults.permission`, `roles.<role>.permission` | Set a stricter mode than the global one |
| `defaults.max_agent_permission` | Lower the cap |
| `roles.<role>.read_only` | Turn it on |
| `agents.<kind>.disallowed_tools` | Add tools to the global list |
| `agents.<kind>.sandbox` | Set a stricter mode. Without a global value, only `read-only` |
| `handoff.auto`, `git.auto_merge_queue`, `git.auto_resolve_conflicts` | Turn it off |
| `review.gate_merge` | Turn it on |
| `review.mode` | Turn reviews on or set `on_task_done`. It cannot turn them off or replace `on_task_done` |
| `limits.max_children`, `limits.warn_percent` | Lower it. Without a global value, the limit is `agent_spawn.max_live_children` and 80% |
| `defaults.role`, `agents.<kind>.bin`, `args`, `env`, `allowed_tools`, `handoff.fallback` | Nothing, the global value applies |

Values that would relax the global ones are ignored, and a new session you start shows a note that names them. `:settings` refuses to write them in project scope.

### Resuming interrupted sessions (`[agent_spawn] auto_resume`, global only)

```toml
[agent_spawn]
auto_resume = true   # default
```

When the daemon starts after a reboot or a crash, it resumes the sessions that were in the middle of a turn, which uses quota. A session is resumed only if its agent conversation can be continued, the agent's quota is not used up and it made progress since the last automatic resume. With `false` they stay stopped, and `ertangle resume <session>` continues one. `ertangle restart` always resumes them. It can also be changed in the TUI under `Space ,` → tab 8 → **Resume interrupted sessions**.

### Resuming after a quota reset (`[agent_spawn] resume_after_quota`, global only)

```toml
[agent_spawn]
resume_after_quota = true   # default
```

When an agent runs out of quota, its session stops but keeps its tasks and queued messages, and the session note shows when it is expected to resume. After the reset the daemon resumes the conversation and sends the queued messages. No TUI needs to be open. It can also be changed in the TUI under `Space ,` → tab 8 → **Resume after quota reset**.

- When the resume is more than 6 hours away (a used-up weekly window, say), the note shows date and time, the TUI notifies you once, the tasks in progress are set to `blocked` and the parent session is told, so the work can be reassigned. They return to `doing` when the session resumes. You can also move it to another agent with `:handoff`.
- When the reset time was known at the limit, it resumes after the reset. A resume that runs out of quota again before finishing a turn counts as a failure, and it stops trying after three in a row.
- Without a known reset time it retries: after 5 minutes when the quota data does not read as used up, after 30 minutes when there is no quota data, doubling up to 4 hours. These retries do not count toward the three, and they stop 24 hours after the first retry.
- Once it has stopped trying, continue with `ertangle resume <session>`.
- One session per agent is resumed at a time, parents before children.
- `kill` on a waiting session only cancels the resume and keeps the session. Removing, resuming by hand, handing off, or exceeding a budget or token limit also ends the wait.
- With `[handoff] auto = true` and a usable fallback, the session is handed off instead of waiting.
- It needs a conversation that can be continued, so PTY sessions are not resumed.

### TUI Theme (`[tui]`, global only)

`[tui].theme` selects the active theme. The default is `"mint"` (the website's mint accent on a fixed dark grey background, `#121214`). Built-in presets: `mint`, `amber` (a warm-amber accent on a Zinc monochrome skeleton with `bg = Reset`, inheriting the terminal background), `monochrome`, `tokyo-night`, `catppuccin-mocha`, `light` (explicit light background), and `ansi` (16-color compatible, no TrueColor required).

You can override any semantic token with `[tui.theme_colors]`. Color values accept `"#rrggbb"`, `"#rgb"`, `"reset"` / `"none"` / `"transparent"`, ANSI color names (for example `"yellow"`, `"dark_gray"`, `"light_cyan"`), or indexed colors (`"ansi(208)"` / `"208"`). `project_palette` takes a comma-separated list.

Available semantic tokens:

| Token | Purpose |
| --- | --- |
| `bg` | Base screen background (`"reset"` inherits terminal transparency; `light` sets an explicit background) |
| `surface` | Elevated surface tint, selected row background (reverse video when it is black or `reset`), status badge, non-current search match background, and contrasting foreground on filled badges |
| `border` | Unfocused pane and modal borders |
| `border_focused` | Border of the selected session in Flow |
| `rule` | Faint dividers between columns (`│`) and sections (`─`) |
| `underline` | Inactive baseline under tab bars |
| `title` | Pane titles and prominent headings |
| `text` | Primary text (session names, input box, main list rows, agent replies) |
| `body` | Help overlay descriptions, settings descriptions, and secondary body copy |
| `label` | Section headings, subheaders, and scrollbar thumb (`┃`) |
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
| `user_prompt` | Bar of your prompts (`┃`) in transcripts; falls back to `success` when unset |
| `peer_prompt` | Bar and name of prompts from other agents (`┃ [name]`) in transcripts; falls back to `warn` when unset |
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

### New Version Check (`[update]`, global only)

While a TUI is open, ertangle looks for a newer release and shows "New version <version> · :update" in the status bar once a newer version has been out for 3 days. It names the latest version.

What is requested, from where, and how often:

| Installed with | Request |
| --- | --- |
| Install script, manual download, `cargo install --git` | `GET https://api.github.com/repos/single9/ertangle/releases?per_page=30` |
| `cargo install`, `cargo binstall` | `GET https://crates.io/api/v1/crates/ertangle` |
| Source build | None |

- At most one request per 24 hours, shared by all TUIs on the machine. A failed request counts too and is only logged to `tui.log` in the state directory.
- It is made with `curl` (or `wget`) and sends only the generic client name `ertangle-update`: nothing about you, your machine's projects or your configuration. As with any request, the server sees your IP address.
- The release list is cached in `update-check.json` in the state directory.

Turn it off in TUI `:settings` → Check for new versions, or:

```toml
[update]
check = false                      # default true, repo-local config cannot change it
```

`:update` and `ertangle update` still work, and contact GitHub or crates.io only when you run them.

### Automatic Code Review (`[review]`)

Disabled by default, so no extra tokens are spent unless you opt in.

| `mode` | Behavior |
| --- | --- |
| `off` | Moving a task to `review` only notifies an already-live Reviewer. |
| `on_review` | A task entering `review` is sent to a live Reviewer, or to a new ephemeral one if `spawn_if_missing`. |
| `on_task_done` | A task marked `done` whose worker has a non-empty diff is held in `review` until approved. |
| `on_turn_with_diff` | When a non-Reviewer session goes idle with new git changes, an advisory review is requested. |

Reviewers answer with `ertangle_review_submit`: `approve` releases the task (and the merge gate), `request_changes` sends it back to the worker until `max_rounds` is exceeded (then the task becomes `blocked` and is escalated), and `comment` is advisory only. `[roles.reviewer]` `agent` and `model` configure the preferred Reviewer agent and model; when unset, or when the configured agent is unavailable (not installed, unschedulable auth, or at or above the quota warning threshold), Reviewer selection falls back to the worker configuration (`[defaults].worker_order` and that agent's `[agents.<name>].model`). With `prefer_different_agent = true` (default), auto-review prioritizes selecting or reusing a Reviewer with a different `AgentKind` than the diff author, falling back to the author's agent only when no other healthy agent is available in the configured pool. Auto-spawned Reviewers also follow the usual `[limits]` and quota checks; if blocked, `REVIEW_SKIPPED` is reported.

**Layering**: `<repo>/.ertangle/config.toml` can override every `[review]` key, except that `read_only_sandbox` can only be tightened (a project cannot set a global `true` back to `false`), and only a project you trust can turn `gate_merge` off or relax `mode`, see [Trusted projects](#trusted-projects-defaults-trusted_projects-global-only). `mode`, `spawn_if_missing`, `gate_merge`, `max_rounds`, `prefer_different_agent`, `suggest.min_lines`, `suggest.paths`, and `[roles.reviewer]` `agent` / `model` / `effort` / `permission` / `read_only` are also editable in TUI `:settings` (and project-overridable).

**Advisory review suggestions (`[review.suggest]`)**: Independent of `[review].mode`. When added + removed lines reach `min_lines` (when `> 0`, excluding generated/lock files) or any changed file matches a `paths` glob (OR semantics), reports sent through `ertangle_task_update` with `status = "done"` (unless already approved) append a `REVIEW_SUGGESTED` hint so the coordinator asks the user before merging. Setting `min_lines = 0` or `paths = []` in project config disables the corresponding global value. Note: if `[git] auto_merge_queue = true` is enabled, the branch may merge automatically before the user answers.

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
  - `ask`: Tool calls require manual approval in the TUI (`a` allow once / `A` allow the same operation for the rest of this session / `d` deny).
  - `auto` (default): Operations are approved automatically, except the risky ones below.
  - `bypass`: Skips permission confirmation.
- **Risky operations**: Built in, and judged by the commands an agent runs and the files it touches, not by text that merely mentions them.

  | Level | Operations | What happens |
  | --- | --- | --- |
  | Forbidden | Deleting the root, home or a system directory; formatting a disk | Denied; cannot be allowed |
  | Ask first | Force pushes; accessing SSH keys; deleting directories outside the project and the temp directories | Asks you in `auto` too (adjustable) |

  Commands are judged in the directory they run in. Deleting selected entries of the home directory (such as `~/scratch-*`) asks instead of being forbidden, and so does deleting the project directory itself. Only plainly written commands are recognised; one that is too complex to be judged follows the session's permission mode.

  After `A`, the same operation on the same target (for example a force push to the same branch of the same repository) is not asked again in this session; another target still is.

  The three "ask first" operations can be switched on the "8: System" tab of `:settings`, or in `~/.config/ertangle/policy.toml`:

  ```toml
  [risks]
  force_push = "ask"      # Force pushes: "ask" (default) | "allow" | "deny"
  ssh_key = "ask"         # Accessing SSH keys
  delete_outside = "ask"  # Deleting directories outside the project and the temp directories
  ```

  With `allow`, the operation is no longer treated as risky and follows the session's permission mode; with `deny`, it is refused. To allow only one target, write that command as an `allow` rule, for example `allow = ["git push --force origin my-branch"]`.

  These checks only catch obvious mistakes. ertangle leaves everything else to the agent's own protections and to you; use the [sandbox](#outer-os-sandbox-sandbox) for stronger isolation. With `bypass`, Claude Code and Codex do not send requests to ertangle, so these checks do not apply.
- **Policy Engine**: Configured via `~/.config/ertangle/policy.toml`, applied in the order `deny` (blacklist) → risky operations → `allow` (whitelist) → session policy. Setting `allow` replaces the default list (`Read`, `Grep`, `Glob`, `git status`, `git diff`, `git log`). A project's `.ertangle/policy.toml` can only tighten: it may add `deny` rules and set stricter `[risks]`, and its `allow` is ignored. An `allow` rule matches a whole tool name or the start of a command. When a line chains commands (`&&`, `;`, `|`), each one must match a rule. Lines with redirections, variables or command substitution are never approved by a command rule. Changes to `policy.toml` apply to the next request, without a restart; if the global file cannot be read or has a syntax error, the last valid rules stay in effect, also after a restart. Without any valid rules, or when the project's file is broken, every request you have not already approved with `A` asks you until the file is repaired, in `bypass` too, and the prompt says so. Unknown setting names count as an error. `deny` and `allow` can be edited on the "8: System" tab of `:settings`: press Enter to open the list, type and press Enter to add, press Del to delete. Saving from the settings panel does not keep comments in `policy.toml`.
- **Approval prompt**: When you select a session that waits for approval, the top of the screen shows the whole command or file content, why it needs approval, the directory it runs in, and what `A` covers. File changes by Codex list every file, and `A` covers only those; when the files are unknown, it asks every time. If it does not fit, press `v` to expand it and scroll with the arrow keys, or use the mouse wheel. Requests of other sessions show as a summary; press `w` to view them.
- **Denied and waiting requests**: When a rule denies a request, the session shows which one; Claude Code is also told the reason, so that it does not retry. If a request has waited 2 minutes for your answer, the parent session gets an `APPROVAL_WAITING` message, also when it runs on another host. A Claude Code request is denied automatically after 5 minutes; other agents keep waiting.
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
- **Commands Run by ertangle**:
  - Commands you type with `!` / `!!`, `ertangle exec`, and a task's `verify_cmd` run in the sandbox of that session. Under `workspace_write`, `!` cannot write outside the worktree or read `~/.ssh` either; use your own terminal for that.
  - When a sandboxed agent runs `ertangle exec` on another session, its own limits apply too: only paths that both sessions may write stay writable.
  - If the sandbox is unavailable on this machine, the command fails and says why.
- **Limits**:
  - The sandbox stops mistakes and ordinary commands. It does not hold an agent that deliberately tries to get out: the daemon runs outside the sandbox and accepts requests from every session, including requests to start new sessions.
- **Cross-Project Collaboration**:
  - Because the daemon's `runtime_dir` socket is writable inside the sandbox, agents can still use `ertangle_send`, `ertangle_ask`, and `ertangle_peers` to collaborate with coordinators and workers in other projects as usual.
  - Each session only has write access to its own `worktree`, so an agent in Project A does not directly modify files in Project B; cross-project changes are coordinated through Project B's own coordinator/workers.
- **Nested Sandbox Notes on Linux**:
  - Linux does not allow nested user namespaces inside an outer `bwrap` sandbox. The `codex` adapter automatically sets Codex's inner sandbox to `danger-full-access` when the outer sandbox is active to avoid double-`bwrap` failures. For `antigravity` (`agy`), its built-in terminal sandbox cannot nest inside `bwrap`, so shell commands must bypass the inner sandbox (while remaining constrained by `ertangle`'s outer `bwrap` sandbox).

---

## Remote Connections, Multi-Host & Web PWA

### Tailscale & Auto-Reconnect

- Start with `ertangle daemon --listen tailscale` to auto-bind your Tailscale IPv4 address (`tailscale ip -4`) and generate an auth token at `~/.local/state/ertangle/remote.token` (`0600`).
- Run `ertangle daemon info` to print local/Tailscale addresses, token path, and copy-paste connection commands.
- The TUI automatically reconnects with exponential backoff after laptop sleep or network switches, backfilling missed events seamlessly.

### Multi-Host Aggregation

Pair each machine once (see "Pairing Hosts"); every paired host with an address is then connected automatically. You can also open a one-off connection with `ertangle --remote workstation:7420`.

- In TUI `:hosts`, press `a` to pair a new host, `c` / `d` / `r` to connect, disconnect or retry.
- The multi-host sidebar applies a project × host filter and groups the same logical project across hosts (by directory name). Filter hosts with `H` or `:host <target|all>`.

Each paired host is one `[hosts.<name>]` record in the global `config.toml`. Pairing writes it; you rarely edit it by hand.

| `[hosts.<name>]` key | Default | Meaning |
| --- | --- | --- |
| `public_key` | — | The host's pinned public key; it is the host's identity |
| `token_file` | — | File holding the pairing token, `~/.config/ertangle/tokens/<name>.token` (mode 0600) |
| `addr` | — | `host:port` to dial. Absent: the host has no listener and is reached over the connection it keeps open to this machine (the TUI goes through the local daemon) |
| `enabled` | `true` | `false` keeps the record but closes its connections and refuses it |
| `paired_at` | — | When pairing completed (Unix seconds) |

Entries in an older `[remotes]` or `[cross_host.peers]` section are ignored; pair those hosts again.

### Pairing Hosts

Pairing gives two machines their own keys, so you do not copy `remote.token`.

1. On the machine you connect to (B), listen for remote connections: `ertangle daemon --listen tailscale`. This machine (A) needs a listener only if B should open connections to it.
2. On this machine (A), run `ertangle hosts pair <name> <host:port>`, or `:hosts pair <name> <host:port>` in the TUI.
3. Type the 6-digit code shown on B (valid for 60 seconds; a wrong entry voids it, so start again).

One pairing works in both directions: each machine saves exactly one record for the other, so either side can send and answer messages, spawn and end workers, and fetch branches. A TUI already open on B shows the new host right away.

**A machine without a listener** (a laptop that only dials out): A keeps a connection open to every paired host, and B sends its requests back over that connection, so reports and messages from workers on B still arrive. B saves A as a record with no `addr`.

- It works only while A is online; otherwise sends from B fail immediately (nothing is queued).
- B's TUI shows A as a remote host and can view and control its sessions. The TUI talks to B's own daemon, which forwards the traffic over A's connection; B's Web client does not show A.
- The access rules are the same as for a direct connection, and disabling or forgetting on either side closes the connection.

Every paired host may send messages, transfer branches and start workers here, and you can drive its sessions from the TUI. `bypass` is always refused, and remote workers never run above `auto` permission. Pair only with machines you trust, and disable or forget a host at any time (see below).

| Key (`[cross_host]`, global only) | Default | Meaning |
| --- | --- | --- |
| `allow_unauthenticated_pairing` | `true` | Whether pairing requests from unpaired computers are accepted (only reachable while remote listening is on, and the pairing code shown here is still required) |

> [!WARNING]
> A paired host has the same reach as `remote.token`. Pair only with machines you trust.

Pairing a host again replaces its record.

### Phone / Web Pairing

1. Enable the Web version: `:web on [addr]`, Settings (`Space ,`), or `ertangle daemon --web tailscale`.
2. Press `Space w`, run `:web qr` or `ertangle web qr` to show a QR code (`:web copy` copies the link). The link is valid for 5 minutes and works once; press `r` in the QR window for a new one.
3. Open the link on your phone and enter a device name.

- List devices: `ertangle web devices`, or the Web devices tab of `:hosts`.
- Revoke a device: `ertangle web revoke <name|id>`; its open connections close at once.

| Key (`[web]`, global only) | Default | Meaning |
| --- | --- | --- |
| `enabled` | on when `addr` is set | Whether the Web version runs |
| `addr` | — | Listen address: `tailscale`, `127.0.0.1`, `0.0.0.0`, etc. |
| `port` | `7421` | Port |
| `accept_master_token` | `true` | `true` gives anyone holding the long-lived remote token full use of the Web version, with no per-device revocation. `false` accepts paired devices only |

Paired devices have full control and the Web version speaks unencrypted HTTP, so use it only on a private network such as Tailscale. It is built into the binary and supports permission approvals, interactive questions, command palettes, `!` shell commands, file and image previews, and Diff review and merge.

Which files the Web version can open:

| Location | Files |
| --- | --- |
| Session workspaces and repositories, `~/.gemini/antigravity-cli/brain` | Any file |
| `~/.ertangle`, `~/.claude`, `~/.codex`, the system temporary directory | Images only |
| Anywhere else under your home directory, outside hidden files and directories | Images only |

A symlink counts as the file it points to, and files over 30 MB are not served.

Commands in the Web version work like the TUI's command lines. Type them at the start of the input, or tap the `: 命令` and `/ 指令` buttons above it (handy on a phone):

| You type | Result |
| --- | --- |
| `:name` | Lists and runs the Web version's own commands (`:merge`, `:diff`, `:model`, `:exec <cmd>`, …) |
| `/name` | Lists and sends the selected session's agent commands, also when a `:` command has the same name; `//name` works too |
| `/name` that only `:` has | Nothing is sent; a hint says to use `:name` |
| `:name` that only the agent has | Nothing is run; a hint says to use `/name` |

With no selected session, or an agent that reported no commands, the `/` palette says so in one line.

### Transport Encryption

Remote TCP connections are encrypted with the [Noise Protocol](https://noiseprotocol.org/) by default; you normally do nothing.

- Show this host's public key: `ertangle hosts status`.

Hosts always talk over Noise; a plaintext connection is refused, and the shared `remote.token` is only a login for your own TUI / Web clients, never a host identity.

**Host names**: a paired host is identified by its key, so renaming a machine does not break the pairing. The name you see is a local alias chosen at pairing time (the name you typed, or the one the other host announced, with `-2` and so on added if another host already has it). Rename it with `ertangle hosts rename <old> <new>`, `:hosts rename`, or `n` in `:hosts`.

**Pinned key**: pairing makes each side remember the other's public key, and afterwards only a host holding that key is accepted. A pinned key is never overwritten automatically; if the other host's key changes (for example its state directory was wiped), connections fail and you must pair again. A host can only connect with its pinned key; the token alone is not enough.

Caveats:

- The Web version and the local Unix socket are not encrypted.
- Encryption does not hide that a connection exists, its timing or traffic volume.

### Remote Spawn & Permissions

Only hosts paired with this machine can reach it. The sender (A) starts a worker on B with `ertangle_spawn` or `ertangle spawn --project project@host`. `@host` (no project) targets the project on that host with the same name as your current project.

B is never asked to approve a spawn. When a remote worker starts, B's TUI shows "<host> started <label> in <project>" and the audit log keeps the entry. Workers run at most at `auto` permission (`bypass` is always refused), and agent CLI arguments and `inherit_from` sent by the other host are ignored.

You can end a worker you spawned on another host with `ertangle kill <id>`; a host can only kill the workers it spawned itself. A killed worker can still be reviewed with `ertangle_diff` / `ertangle_merge`; `ertangle rm <id>` stops tracking it.

How B finds the project, by the name the sender gave:

- **Exact name**: B uses that project.
- **Similar names only**: B asks its user to pick one of the candidates (or reject); it never chooses on its own, and no answer means refused.
- **No match**: the sender gets an error suggesting `scratch@host`, which needs no project.

### Messaging remote workers

A worker started on another host (scratch included) remembers the session that started it: `ertangle_whoami` shows `parent` as `label@host`, and the worker reports with `ertangle_send` to that address (or `parent`), or with `report` on `ertangle_task_update`. This is not a local parent: no budget or permission is inherited.

The other direction works the same way: the spawner sends to the worker's session id, label or `label@host` with `ertangle_send`, with no project to name.

For a report to arrive, the worker's host needs a record for the spawner (they are paired): one with an address it can dial, or, with no address, the spawner must be online. Messages between a spawner and its worker are delivered directly, without project name resolution.

### Scratch Sessions (No Project Needed)

To borrow an agent on another machine (for example opencode with ollama) for work that needs no code checkout, start a scratch session. It runs in a throwaway directory, `<state dir>/scratch/<session id>/`, with no worktree, branch or merge.

```bash
ertangle spawn --scratch --project @gpu --prompt "Summarize the attachment" -a notes.md   # or --project scratch@gpu
ertangle kill <id>                                                                        # end it and clean up
```

`ertangle spawn --scratch` without a host runs locally; agents pass `scratch: true` to `ertangle_spawn`. Attachments are copied into its `attachments/` folder. Send results back with messages or file transfer; `ertangle_diff` / `ertangle_merge` do not apply.

`rm` or `kill` deletes the directory and the transcript (remote sessions too); a session that ends on its own is purged after `scratch_ttl_hours`. Child sessions and handoff successors share the directory, which goes when the last of them ends. The conversation is never written to the event log, so it does not survive a daemon restart; bus messages, tasks and audit records are kept as usual, and the agent tool's own conversation history is not erased.

Scratch sessions start without a prompt, with the same permission ceiling as other remote spawns.

> [!NOTE]
> A scratch directory is not a sandbox: the agent can still reach other files as your user. Enable [`[sandbox]`](#outer-os-sandbox-sandbox) if you need isolation.

| Key (`[cross_host]`, global only) | Default | Meaning |
| --- | --- | --- |
| `scratch_max_sessions` | `4` | Most scratch sessions running at once |
| `scratch_max_mb` | `2048` | Disk space for all scratch directories; beyond it new sessions are refused and running ones warned |
| `scratch_ttl_hours` | `24` | Hours an ended scratch session is kept |

### Messages, File Transfer & Merge

Cross-host addresses look like `project@host:target`, and the host must be paired (a `[hosts]` record). `ertangle ask` / `ertangle_ask` and `send` use the same addresses.

- **Replying**: a remote sender appears as `label@host`; send to that value to reply. After pairing nothing else needs to be set up.
- **Which project**: the project of the same name on the other host is used (see "Remote Spawn & Permissions" for similar or missing names).
- **Merging**: after a remote worker commits, use `ertangle_diff` / `ertangle_merge` to fetch its branch, review and merge it.
- **Transfer limits**: only committed branches are sent, and a branch with no common ancestor is refused. Interrupted transfers can be resumed; the receiver's working tree is not touched.
- Messages to an offline host fail at once, with no queueing or retry. There is no broadcast, and task boards are not shared across hosts (refer to tasks as `task@host`).

| Key (`[cross_host]`, global only) | Default | Meaning |
| --- | --- | --- |
| `host_name` | machine host name | Name this host presents to others |

### Managing Hosts

| Action | CLI | TUI `:hosts` |
| --- | --- | --- |
| List | `ertangle hosts` | `r` / `R` refreshes, `Tab` switches tabs |
| Disable / enable | `ertangle hosts disable\|enable <host>` | `v` |
| Rename | `ertangle hosts rename <old> <new>` | `n` |
| Forget (must pair again) | `ertangle hosts forget <host>` | `x`, then `y` to confirm |

Disabling and forgetting cut both directions on the machine where you run them and drop the host's connections at once. Disabling keeps the record (enabling restores it); forgetting deletes it and the token file pairing created, and the host must pair again. Do the same on the other machine to remove its record. The Web Review page can only disable. Query cross-host activity with `ertangle replay --xhost`.

Replacing `remote.token` logs out every TUI / Web client that signed in with it; it does not affect paired hosts.

---

## Troubleshooting

One daemon runs per state directory (`~/.local/state/ertangle`).

- **The status bar says an address is already in use**: when a `[web]` or `[listen]` address cannot be opened, the daemon keeps working and retries in the background. If an old daemon still holds the port, find it with `lsof -nP -iTCP:7421 -sTCP:LISTEN` and stop it after checking. An address given with `--web` / `--listen` makes the start fail instead.
- **The daemon is running but does not answer**: the error names its pid. After checking it, stop it with `kill <pid>` and retry.

## Development & Pre-commit Verification

```bash
make setup-hooks   # Installs .git/hooks/commit-msg (light checks on worker worktrees)
make pre-commit    # Runs cargo fmt, cargo clippy --all-targets -- -D warnings, and i18n-check
```
