# T222: Show and clean the shared cargo target

Status: ready-for-human

Priority: P3 / Scope: cli, docs / Depends on: -

## Problem

`<repo>/.ertangle/target` grows without limit and nothing reports it. It was 27 GB in one project and 114 GB in this repository on 2026-12-17.

## Evidence

- `crates/ertangle-daemon/src/handlers/session.rs`, `shared_cargo_target_dir`: the directory is created by cargo and never cleaned by ertangle.

## Analysis / decisions

| Option | For | Against |
| --- | --- | --- |
| Size in `whoami` / status | Always visible | Measuring walks hundreds of thousands of files, and agents pay for the text on every call |
| Warning above a configured size | Reaches people who do not look | Needs a background scan and one more setting |
| `ertangle clean` | Costs nothing until used, shows the size before deleting | People must know it exists |

Recommended: `ertangle clean`. It prints the size of the shared target of the current project and deletes it only after confirmation (`--yes` for scripts). It refuses while a worktree session of the project is running, because a build may be using the directory. Nothing is deleted automatically.

Until then `cargo clean --target-dir .ertangle/target` in the main workspace does the same.

## Acceptance criteria

- Without confirmation nothing is deleted.
- Refused while a worktree session of the project is live.
- Documented in `docs/CLI*` next to `prune`.
