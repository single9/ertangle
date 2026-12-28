# T235: Move a prompt typed in the wrong session to another one

Status: done

Priority: P2 / Scope: TUI, docs / Depends on: -

## Problem

With several projects open it is easy to type a prompt in the wrong session. The input box does not name the session it sends to, `Esc` throws an unsent draft away, and a prompt that was already sent can only be copied by hand while the wrong agent works on it. This happened on 2026-12-29: a request for `switch-controller` was sent to a session of `ertangle`, whose agent had to find the right session and paraphrase the request over the bus.

## Evidence

- `crates/ertangle-tui/src/draw.rs` `draw_input`: the `Mode::Prompt`, `Mode::Message` and `Mode::Review` titles do not name the session.
- `crates/ertangle-tui/src/input.rs` `handle_input_mode`: `Esc` clears `app.input`; `App::start_prompt` clears it too.
- `crates/ertangle-tui/src/commands.rs` `unqueue`: the only way to take a prompt back, for queued prompts of the same session.
- `crates/ertangle-tui/src/app.rs` `jump_to_pending` / `try_select_session(_, true)`: selecting a session of another project or host already works.
- `crates/ertangle-tui/src/attach.rs` `extract_attachments`: `@name` resolves against the selected session's directory, and the transcript keeps the file name plus a `📎` line, not the typed `@path`.

## Analysis / decisions

Self-grilled; the user delegated the answers.

1. **What moves?** The draft when the input box has text, else the latest user prompt of the selected session: last queued, then last pending, then last `❯` prompt in the transcript.
2. **Send at once or prefill?** Prefill the input box of the target and let the user press `Enter`. That reuses the resume confirmation, attachments, usage limits and host routing, and the user sees the target before anything is sent.
3. **When is the source stopped?** Only after a target is picked; `Esc` changes nothing and restores the draft. State is checked again at that moment:
   - queued: `QueuePop`, only if the last entry is still this text
   - running turn started by this prompt (Busy or WaitingApproval, no later prompt): `Cancel`
   - pending: cannot be taken back (Claude answers it even after a cancel), so the status line says the source will still handle it
   - turn already over: nothing to stop
   Requests go out before the host is switched.
4. **`@file` references** are rewritten to absolute paths of the source project, or they would point at another file or at none. For a sent prompt the typed text is recovered from the prompt history by comparing what it expands to; without a match the text moves without its attachments and the status line says so.
5. **Keys:** `Ctrl-T` in prompt mode, `:move [filter]`, `Space m v`. `Ctrl-T` is used in Spawn mode only, so it is free in prompt mode.
6. **Picker:** all live sessions of all projects and hosts except the source, labelled with the project, fuzzy filter, prefilled by the `:move` argument.
7. **Input cue:** the prompt, message and review titles start with `project · label`, so it survives truncation. No guessing whether a prompt "looks like" another project: false alarms would cost more than they save.

Not confirmed: whether an agent keeps acting on a cancelled prompt it already has in context. The Web version is out of scope.

## Implementation

- New `crates/ertangle-tui/src/redirect.rs`: find the prompt, open the picker (`PickStage::MovePrompt`), take the prompt back, select the target, prefill.
- `attach.rs`: share the `@` scan between `extract_attachments` and a new function that makes references absolute.
- `commands.rs` (`COMMANDS`, `execute_command`), `input.rs`, `menu.rs`, `help.rs`, `draw.rs`, i18n, `docs/TUI-GUIDE*`, `CHANGELOG.md`.

## Acceptance criteria

- Tests cover each source state in decision 3, `Esc`, a target in another project and on another host, a stale queue entry, relative `@file`, a prompt with attachments, no prompt to move and no other session.
- The input title names project and session, also when it is truncated.
- `make pre-commit` and `ertangle check` pass.

## Review outcome

An independent review led to these additions:

- A prompt the agent read during a turn that something else started is not cancelled (`App.joined_turns`). The TUI only knows this for events it saw itself, so after a restart of the TUI in the middle of such a turn the turn is still cancelled.
- `⌘` agent commands count as prompts, `!` shell lines do not.
- Indented agent lines right after a prompt are told apart with the prompt history.
- Closing the list with a click outside it keeps the draft.
- Directory references of a project on another machine stay relative, with a notice.

Accepted limits:

- An agent line that starts with `❯ ` is taken for a prompt. The preview in the list title shows it before anything is stopped.
- If the daemon sends a queued prompt in the moment before `QueuePop` arrives, the status line still says that it was removed from the queue.
- The Web version has no such command yet.
