# T172: A TUI test writes the real Web URL and token to the terminal clipboard (OSC 52)

Status: ready-for-agent

Priority: P1 / Scope: ertangle-tui tests (clipboard / `:web copy` / web URL helpers), possibly config loading used by tests / Depends on: none

## Problem

While running `cargo test --workspace` on 2026-12-11, the `ertangle-tui` test binary emitted an OSC 52 escape sequence (`ESC ] 52 ; c ; <base64>`) whose payload decoded to the user's real Web companion URL including `?token=<real remote.token>`. Two defects:

1. A test performs a real clipboard write (OSC 52 to stdout/tty) instead of a captured/fake clipboard.
2. That test reads the developer's real global config / state (web listen address and `remote.token`) instead of an isolated temp config.

The token ends up in terminal scrollback, CI logs and agent transcripts.

## Evidence

- The sequence appeared in the `ertangle-tui` test output next to `tests::multi_host_aggregated_sessions_and_filter_cycling` (`crates/ertangle-tui/src/tests.rs` ~L3288); test output is interleaved, so the emitting test is not confirmed.
- OSC 52 encoding is tested in isolation at `crates/ertangle-tui/src/tests.rs` ~L371 (`osc52_plain_and_tmux_wrapped_bytes`), so the encoder itself is fine; the leak is a test that reaches the real clipboard path (`crates/ertangle-tui/src/clipboard.rs`) with a URL built from real config (`:web copy` / web URL helpers in `crates/ertangle-tui/src/commands.rs`).

## Decisions

- Find the emitting test(s): run `cargo test -p ertangle-tui -- --test-threads=1 --nocapture 2>&1 | grep -an $'\x1b]52'` (or bisect by test name).
- Clipboard: under `cfg(test)` the clipboard backend must never write to the real tty/stdout; route through an injectable sink (thread-local or `App` field) that tests can inspect. Add a guard test that fails if any OSC 52 bytes reach stdout during the TUI test suite (e.g. a test-only global counter asserted in a final test, or a check in the sink).
- Config isolation: TUI tests must not read the real global config, state dir or `remote.token`. Use temp `XDG_*`/config paths via existing test helpers or an explicit config path; never mutate process env in tests (use injected paths). Add a regression test that the web URL used in tests contains a fake token.

## Acceptance criteria

- `cargo test -p ertangle-tui -- --nocapture` produces no OSC 52 sequence and no real token (verified by the guard test).
- The previously emitting test still covers its behavior through the fake clipboard sink.
- `make pre-commit` and `cargo test -p ertangle-tui` pass.
