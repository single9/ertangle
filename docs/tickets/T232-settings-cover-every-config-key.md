# T232: Show every config key in the TUI Settings screen

Status: done

Priority: P2 / Scope: TUI, docs / Depends on: -

## Problem

Many config keys can only be set by editing `config.toml`. A user who meets their effect in the TUI cannot find the cause in Settings. The case that raised this: `[roles.worker] blocked_models = ["opus"]` made every worker spawn ask for confirmation, and Settings showed nothing about it.

`AGENTS.md` ("Settings Must Appear in the TUI") now requires every user-settable key to be editable in Settings. This ticket closes the existing gap.

## Evidence

- Config fields: the `*Cfg` structs in `crates/ertangle-daemon/src/config.rs`.
- Settings items: `enum Item` and the `(section, key)` tables in `crates/ertangle-tui/src/settings.rs`.
- Keys with no Settings item, from comparing the two (2026-12-25):

| Section | Keys |
|---|---|
| `[roles.*]` | `allowed_models`, `blocked_models`, `permission`, `read_only`, `effort`, `instructions`, `session_usd`, and `agent` / `model` for worker and coordinator |
| `[agent_spawn]` | `allowed_models`, `shared_worktree_deps`, `symlink_paths` |
| `[agents.*]` | `bin`, `models`, `args`, `env`, `allowed_tools`, `disallowed_tools`, `sandbox` |
| `[defaults]` | `max_agent_permission` |
| `[limits]` | `max_depth` |
| `[handoff]` | `warn_percent`, `auto`, `fallback` |
| `[git]` | `pre_merge_command`, `auto_merge_queue`, `auto_resolve_conflicts` |
| `[review]` | `auto_archive_ephemeral`, `read_only_sandbox`, `focus` |
| `[auto_compact]` | `idle_roles` |
| `[sessions]` | `archive_max`, `archive_max_days` |
| `[cross_host]` | `scratch_max_sessions`, `scratch_max_mb`, `scratch_ttl_hours`, `host_name`, `allow_unauthenticated_pairing` |
| `[collab]` | `extra`, `prompt_file` |
| `[tui]` | `layout`, `theme_colors`, `notify`, `notify_command`, `notify_min_turn_secs`, `hidden_projects` |
| `[sandbox]` | `extra_rw_paths` |
| `[web]` / `[listen]` | `accept_master_token` |
| `[playbooks]` | the whole section |

All batches are done. The coverage test is `every_config_key_has_a_settings_row_or_is_listed`, and only `EXEMPT` in it lists keys without a row.

## Analysis / decisions

- Exempt: values the program writes for itself (`tui.last_project`, `tui.projects`, `hosts.*` keys and pairing times, token paths).
- List and table keys reuse the list editor of the permission rules (`Item::PolicyAllow`).
- Keys that are global-only for safety (`tui.notify_command`, `git.pre_merge_command`, role model lists) stay global-only. Settings says so when the project scope is selected.
- A confirmation or an error caused by a setting names the key, e.g. the spawn confirmation says `roles.worker.blocked_models`.
- Not confirmed: the table was built from the key tables in `settings.rs`, not checked item by item on screen. Web, listen and permission rules are written through other paths, so each batch starts by checking its own rows.
- Decided: `[playbooks]` rows toggle `enabled` and edit `description`. Members (`playbooks.<name>.sessions`) are shown read-only and edited in `config.toml`. An override without `sessions` keeps the members.

## Implementation

Split into batches, one worker each, in this order:

1. Role and spawn model rules: `roles.*.allowed_models` / `blocked_models`, `agent_spawn.allowed_models`, worker and coordinator `agent` / `model` / `effort` / `permission` / `read_only`. Name the key in the spawn confirmation text.
2. Limits and handoff: `limits.max_depth`, `limits.session_tokens`, `agent_spawn.max_live_children`, `auto_compact.idle_min_tokens`, `roles.*.session_tokens`, `roles.reviewer.auto_compact_max_tokens`, `roles.*.session_usd`, `defaults.max_agent_permission`, `[handoff]`, `[sessions]`, `auto_compact.idle_roles`.
3. Git, review and collaboration: the `[git]`, `[review]`, `[collab]` rows, `roles.*.instructions`, `agent_spawn.shared_worktree_deps` / `symlink_paths`.
4. Agents and sandbox: the `[agents.*]` rows, `sandbox.extra_rw_paths` (done).
5. Hosts and interface: the `[cross_host]`, `[tui]`, `[web]` / `[listen]` rows, then `[playbooks]` (done).

Each batch adds help text, i18n entries, and updates `docs/CONFIG*` and `docs/TUI-GUIDE*`.

## Acceptance criteria

- Every key in the table can be read and changed in Settings, and the change is written to the right file (global or project).
- A test fails when a field of a `*Cfg` struct has neither a Settings item nor an entry in an explicit exempt list.
- The spawn confirmation names the setting that caused it.
- `make pre-commit` and `ertangle check` pass.
