# T193: Agent slash commands look native in the TUI

Status: ready-for-agent

Priority: P2 / Scope: tui / Depends on: -

## Problem

A `/command` the TUI does not own is sent to the selected session as a prompt (`forward_native`, `crates/ertangle-tui/src/commands.rs`). It works, but the TUI presents it as forwarding: the hint reads "(agent 原生指令，原樣轉發)", the status line reads "已轉發原生指令 /x 給 agent", and the transcript shows it like any typed prompt. The user wants these commands to read as the agent's own commands.

## Wanted

- Hints: a native command is labelled with the agent it belongs to (for example `claude 指令`), not as something forwarded. TUI commands keep precedence and `//name` still reaches the agent.
- Status line: no "forwarded" wording for a command the agent reported. Keep a warning only for a `/name` the agent did not report (it may be read as plain text).
- Transcript: the entry is shown as a command (its own style, `/name args`), distinct from a typed prompt, and what the agent prints for it (for Claude, the local command output) is shown as command output rather than raw tags or a tool call row. Check what each adapter emits (Claude, Codex, ACP agents) and cover what exists; do not invent commands for agents that report none.
- Web client: same wording where it shows the same strings.
- No change to what is sent to the agent.
