# T121: Show agent-native subagents in `Space s p` / `:ps`

Priority: P2 / Scope: `ertangle-core`, `ertangle-tui`, `ertangle-daemon` (Web) / Depends on: none
Status: ready-for-agent

## Problem

When an agent launches its own native subagent (Antigravity `invoke_subagent`, Claude `Task`), the `Space s p` overlay never shows a `[subagent]` row.

## Evidence

`~/.local/state/ertangle/events.jsonl` for an Antigravity (ACP) session:

```
{"kind":"tool_call","name":"Run invoke_subagent","input":"{\"Prompt\":...}"}         ts …415893
{"kind":"tool_call","name":"Run invoke_subagent","input":"","ok":true,"output":null}  ts …416891
```

- `crates/ertangle-adapter/src/acp.rs:670-673` uses the ACP `title` as the tool name; Antigravity sends `"Run <tool>"`.
- `crates/ertangle-core/src/lib.rs:425-431` `is_subagent_tool` matches the bare name only, so `"run invoke_subagent"` is never a subagent.
- Antigravity `invoke_subagent` is asynchronous: it returns `ok: true` about 1 s after launch, and `lib.rs:1480-1488` removes the entry from `active_tools`. The subagent then runs for minutes with no ACP events; its completion is delivered inside the agent, not to ertangle. `output` is `null`, so the subagent id is not available.

## Decisions

- A: normalise tool names before matching (strip a leading `Run ` and similar title verbs, case-insensitive).
- B: a subagent tool that completes successfully stays listed as "launched" (not removed) until the session's turn ends (`PromptDone` / status leaves `Busy`) or the next prompt starts. Non-subagent tools keep today's behaviour.
- C (not in this ticket's implementation, evaluation only): watch `~/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript.jsonl` to track real subagent lifetime. This depends on a private Antigravity file layout. Record findings in this ticket.

## Acceptance criteria

- `is_subagent_tool("Run invoke_subagent")` and `is_subagent_tool("Task")` are true; `"Run read_file"` is false.
- After launch + `ok: true`, the subagent row is still shown in `:ps` and the TUI status line with a launched marker; it disappears when the turn ends.
- Web overview uses the same rule (`index.html` `is_subagent` regex and removal).
- Unit tests in `ertangle-core` cover the lifecycle, including the failure (`ok: false`) path, which removes the row.
