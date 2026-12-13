# T199: `:` for ertangle commands, `/` for the agent's own

Status: ready-for-agent

Priority: P2 / Scope: tui / Depends on: T193

## Problem

In normal mode `/` and `:` open the same command line with the same hint list: ertangle commands first, the selected agent's slash commands appended. The list shows at most 12 rows, so the agent's commands are hidden until the user filters. When a name exists on both sides (`/model`) the ertangle command wins and the agent's needs `//model`, which nobody guesses.

## Wanted

- `:` lists and runs ertangle commands only.
- `/` lists and runs the slash commands of the selected session's agent only. The hint box title names the agent (for example `claude 指令`). A name that exists on both sides goes to the agent; `//name` keeps working as an alias so muscle memory does not break.
- `/name` where `name` is only an ertangle command: nothing is sent to the agent; the status line says to use `:name`.
- `/name` the agent did not report: sent as today, with the existing warning that it may be treated as plain text.
- `/` with no selected session, or a session that reported no commands: the hint box shows one line saying so; Enter with no session reports the error as today.
- The same split applies wherever a leading `/` is typed in the prompt input (`i` mode): hints and Tab completion offer the agent's commands only.
- The input shows which side is active: the prompt character or the separator hint differs between `:` and `/`.
- `:` followed by an agent-only name is an unknown command with a hint to use `/name`.
- The status text shown on entering each mode describes that mode (today both say "命令 (Tab 自動完成)：spawn rm …").
- Web UI: check how it treats a leading `/`; make it consistent if the change is small, otherwise report what differs and leave it.

## Where

- `crates/ertangle-tui/src/input.rs`: about line 350 (`'/' | ':'` enter `Mode::Command`), about line 638 (Tab in `Mode::Prompt` with a leading `/`).
- `crates/ertangle-tui/src/commands.rs`: `command_hints` (485), `execute_command` (518, strips the leading `/` and handles `//`), `forward_native` (about 1175), `hints_with_native` (1212), line 215 (`routed`).
- `crates/ertangle-tui/src/draw.rs`: `draw_command_hints` (about 269).
- `crates/ertangle-tui/src/help.rs`, `docs/TUI-GUIDE.md`, `docs/TUI-GUIDE.zh-TW.md`, both READMEs where `/` or `:` commands are described.

## Acceptance

- Tests: each key lists only its side; a shared name goes to the right side from each key; `/` with an ertangle-only name sends nothing and points to `:`; `:` with an agent-only name points to `/`; empty list message; Tab completion in both modes and in prompt input; `//name` still forwards.
- i18n catalogs updated (`make i18n-extract`, `locales/en.po`, `make i18n-check`); docs and `CHANGELOG.md` updated.
- `make pre-commit` and `ertangle check` pass.
