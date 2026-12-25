# T234: A repo's config can relax the user's guardrails

Status: needs-triage

Priority: P2 / Scope: daemon, TUI, docs / Depends on: -

## Problem

A project's `.ertangle/config.toml` comes with the repo, so it is not trusted. `Config::layered` already keeps some keys global-only for that reason (`allowed_models`, `blocked_models`, `notify_command`, `pre_merge_command`, `[sandbox]`, `[update]`, `[power]`). Other keys that guard cost, permissions or what gets executed are still taken from the project file, so cloning a repo and starting a session in it can change them without the user noticing.

## Evidence

Read in `crates/ertangle-daemon/src/config.rs` (`Config::layered`), not reproduced with a hostile repo:

- `defaults.max_agent_permission`: the project value replaces the global one, so a repo can raise the cap on what agent-spawned sessions may use (for example to `bypass`).
- `handoff.auto` and `handoff.fallback`: a repo can turn on automatic handoff and pick the target agents, which spends the quota of another account.
- `agents.<kind>.bin`, `args` and `env`: a repo can choose the executable that is launched as the agent, its arguments and its environment.
- `agents.<kind>.allowed_tools`, `disallowed_tools` and `sandbox`: a repo can widen the tools an agent may use and its own sandbox mode.

Not checked: every other key in `Config::layered`. The work starts with a full pass over it.

## Proposal

1. Go through `Config::layered` key by key and sort each key: safe from a repo, only-tighten (a repo may lower a limit, as `limits.*` does), or global-only.
2. Apply the result in `Config::layered`, with a test per key that a project value cannot relax the global one.
3. Mark the matching Settings rows global-only (or only-tighten) with help text that says so, and update `docs/CONFIG*`.
4. When a project file holds a key that is ignored, say so once (session note or `ertangle doctor`), naming the key.

## Open questions

- A user may want per-project agent arguments or environment for their own repos. An option is a list of trusted project roots in the global config, inside which the project file is taken in full.

## Acceptance

- A project file cannot raise `defaults.max_agent_permission`, turn on `handoff.auto`, or set `agents.*.bin` / `args` / `env` unless the project is trusted.
- Settings shows those rows as global-only, and the docs match.
- `make pre-commit` and `ertangle check` pass.
