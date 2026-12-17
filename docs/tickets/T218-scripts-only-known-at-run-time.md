# T218: Risk checks miss scripts that are only known at run time

Status: ready-for-agent

Priority: P2 / Scope: core (policy) / Depends on: T207

## Problem

In `auto` mode, commands whose text only exists at run time can be approved without a question:

1. `eval "$(curl …)"`
2. `bash -c "$(curl …)"`
3. A script held in a variable, then run (`x='rm -rf /etc'; $x`, `sh -c "$x"`).

4. `source <(curl …)`. Completion scripts are loaded the same way (`source <(kubectl completion bash)`).

`curl … | sh` and `bash <(curl …)` already ask.

## Evidence

- `crates/ertangle-core/src/risk.rs`: `script_from_input` judges piped scripts; `eval` and `sh -c` have no such check for substituted text.

## Analysis / decisions

- Older than v1.14.0, so left out of that release.
- Common setup lines such as `eval "$(ssh-agent -s)"` use the same form. Asking for every one of them would be noisy.

## Implementation

- Judge the text when it can be worked out (a literal variable, `echo` / `printf` in the substitution).
- Otherwise report `Unclear`, except for a short list of known setup commands.

## Acceptance criteria

- Tests for the forms above and for the setup commands that must not ask.
