# T218: Risk checks miss scripts that are only known at run time

Status: wontfix

Priority: P2 / Scope: core (policy) / Depends on: T207

## Decision (2026-12-17)

Not done. ertangle connects agents of different vendors; it only stops obvious mistakes and leaves the rest to the agents' own protections and to the user. Replaying 13,425 recorded commands, following pipes, here-documents and changed arguments flagged the same 19 as the simple rules, at 1,000 more lines and several new bugs. Those additions were removed before v1.14.0, and commands too complex to judge no longer ask in `auto` mode.

## Problem

In `auto` mode, commands whose text only exists at run time can be approved without a question:

1. `eval "$(curl …)"`
2. `bash -c "$(curl …)"`
3. A script held in a variable, then run (`x='rm -rf /etc'; $x`, `sh -c "$x"`).

4. `source <(curl …)`. Completion scripts are loaded the same way (`source <(kubectl completion bash)`).

`curl … | sh` and `bash <(curl …)` are approved too.

## Evidence

- `crates/ertangle-core/src/risk.rs` only judges text that is written in the command itself.

## Analysis / decisions

- Older than v1.14.0, so left out of that release.
- Common setup lines such as `eval "$(ssh-agent -s)"` use the same form. Asking for every one of them would be noisy.

## Implementation

- Judge the text when it can be worked out (a literal variable, `echo` / `printf` in the substitution).
- Otherwise report `Unclear`, except for a short list of known setup commands.

## Acceptance criteria

- Tests for the forms above and for the setup commands that must not ask.
