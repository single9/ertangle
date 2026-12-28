# T237: Keep the prompt draft with its session

Status: done

Priority: P1 / Scope: tui, docs / Depends on: T235

## Problem

The input box is global. When the selection changes while the user types, the text stays in the box and `Enter` sends it to the session that is selected now. This is how a prompt ends up in the wrong session without a typing mistake. With the keyboard the user has to press `Esc` before switching, which throws the text away.

## Evidence

- `App.input` is one field. `input.rs` (`KeyCode::Enter`) sends it to `app.selected_id()` at that moment, for `Mode::Prompt`, `Mode::Message` and `Mode::Review`.
- The selection changes in input mode through `mouse.rs` (sidebar click and wheel, tabs, grid, project strip, host header) and without the user: `App::restore_selection` picks a neighbour when the selected session disappears, and `pending_select` focuses a spawned session.
- `input.rs` `KeyCode::Esc` clears the input. `App::start_prompt` clears it again.

## Analysis / decisions

1. **What is kept?** One draft per session id: text and cursor, for prompts and for messages (`m`). Without a session the draft has no owner and is kept as such.
2. **What does the box show after a switch?** The draft of the new session, or nothing. The input mode stays: keys must not turn into commands such as `x` or `K` in the middle of a word.
3. **Selection changed without the user?** Same rule, plus a status line that says where the text went. The draft of a removed session goes to the prompt history, so that `↑` finds it. After a handoff it moves to the successor.
4. **`Esc`?** Leaves the input box and keeps the draft; `i` continues it. `Ctrl-U` or deleting the text discards it. The status line says so.
5. **How is a draft noticed?** A mark on the session in the sidebar.
6. **`!` line?** Never replaces a draft: it is not stored when a draft exists.
7. **Review comment (`c`)?** Belongs to a diff line, so remember the location when it is opened instead of reading it at `Enter`.
8. **Where in the code?** One place: `App.input_owner` compared with `selected_id()` after every event and frame, and in `start_prompt`. There are more than 20 places that change the selection; do not patch each.
9. **Restart?** Drafts live in memory. `nothing_to_lose` must include them, so that an automatic reload does not drop them.
10. **Moving to a session that has a draft (T235)?** Append the moved text on a new line; never overwrite.

## Is T235 still needed?

- **Moving a draft: yes, more than before.** Switching no longer carries the text along, so `Ctrl-T` is the only way to do it on purpose.
- **Receiver in the title: yes.** It is cheap and also covers typing in the wrong session from the start.
- **Relative `@file` fix, kept draft on click, T236: yes.** They are independent bugs.
- **Moving a prompt that was already sent: not necessary.** This ticket removes the main cause. It is the most complex part (undo rules, `joined_turns`, history matching). It works and is tested, so keep it unless the user wants it removed.

## Acceptance criteria

- Tests: click and wheel switch, switch back, `Esc` then `i`, a removed session, a spawned session taking the focus, `Enter` after a switch, `!` with a draft, move into a session with a draft, `nothing_to_lose`.
- TUI-GUIDE (en, zh-TW), help and `CHANGELOG.md` updated. `make pre-commit` and `ertangle check` pass.

## Review outcome

An independent review found 12 issues, all handled:

- Text typed without a session was handed to whatever session was selected next. It now goes along only when that session is the only one there is.
- Joining applied only `!` as an exception. It now covers `/`, `@peer` and `#channel` too, a moved or unqueued prompt takes the place of the old draft, and the status line says that the history has it.
- Recalling the history and leaving the box lost what was typed before and kept the old prompt as a draft.
- The kind of input (prompt or message) leaked from one session to the next, and `i` turned a message into a prompt.
- Sessions of a host that is not connected or was added again were taken for removed ones. Only a removal reported by the daemon counts.
- A failed send quit the TUI, which would lose all drafts. It is reported now, and the text is a draft again.
- A pasted file was glued to the draft, cancelling the resume question lost attachments, and hints were wrong. The closed "ended" group shows the mark.
