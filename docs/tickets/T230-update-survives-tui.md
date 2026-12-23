# T230: Leaving the TUI interrupts a running `:update`

Priority: P2 / Scope: TUI, CLI / Depends on: T227, T229

## Problem

`:update` runs the installer as a child of the TUI and reads its output through pipes. Quitting or reloading the TUI, or closing the terminal, can end the update without a message. The old binary survives, but the user believes the update went on. With `cargo install` this window is a minute or more.

## Analysis / decisions

- Run `ertangle update` in a session of its own (`setsid`, as in T229) and write its output to `update.log` in the state directory. Blocking `q` was rejected: it is a nuisance during a compile, and closing the terminal would still end the update.
- One update at a time on a machine, held by a file lock that the kernel releases when the process ends.
- On leaving the TUI during an update, print that it goes on and where its log is.

## Acceptance criteria

- Tests: a second update is refused while one runs; a failure is reported with its reason.
- Real terminal: after `q`, `:restart!` and closing the terminal during `:update`, the new version is installed.
