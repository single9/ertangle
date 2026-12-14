# T200: Web UI: `:` for ertangle commands, `/` for the agent's own

Status: ready-for-agent

Priority: P3 / Scope: web / Depends on: T199

## Problem

The TUI separates the two command lines (T199): `:` runs ertangle commands, `/` runs the selected agent's slash commands. The Web UI still has one `/` palette that mixes its built-in commands with the agent's; only names the agent reported hide the built-in.

## Wanted

- Typing `:` at the start of the Web input opens a palette of the Web UI's built-in (ertangle) commands only and runs them.
- Typing `/` at the start opens a palette of the selected session's agent commands only, titled with the agent's name, and sends them to the agent, also when a built-in has the same name. `//name` keeps forwarding.
- `/name` that is only a built-in: nothing is sent; a hint says to use `:name`. `:name` that is only an agent command: a hint says to use `/name`.
- No session selected, or the agent reported no commands: the `/` palette shows one line saying so.
- On a phone the palette must stay usable: if the Web UI has a button or menu that opens the command palette today, it offers both sides.
- Wording matches the TUI's (`ertangle commands`, `<agent> commands`); strings go through the Web UI's existing translation mechanism.

## Out of scope

- Adding built-in commands the Web UI does not have.

## Acceptance

- Tests in the style the Web UI already uses (`web.rs` tests) for: each prefix lists only its side, shared name routing from each prefix, the two "use the other prefix" hints, the empty-list line, `//name`.
- `docs/CONFIG*` / `docs/TUI-GUIDE*` or wherever the Web UI's commands are described, both languages; `CHANGELOG.md`.
- `make pre-commit` and `ertangle check` pass.
