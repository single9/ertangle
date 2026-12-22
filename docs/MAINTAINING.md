# Maintaining Guide: When You Change A, Also Update B

These places are kept in sync **by hand**: no compiler or test catches a miss. When you touch something in the left column, check the right column too.

## TUI Keys, Commands and Menus

| You changed | Also update |
| --- | --- |
| Added or changed a Normal mode key (`handle_normal_key` in `crates/ertangle-tui/src/input.rs`) | `HELP` in the help panel (`help.rs`); the key table in both READMEs. The status line hints (`draw_status` in `draw.rs`) only hold the most common keys, so not every key belongs there |
| Added or renamed a `:` command (`execute_command` in `commands.rs`) | The `COMMANDS` table in `commands.rs` (it drives Tab completion and the hint overlay; a missing command is never suggested); the commands section of `help.rs` |
| Added a Space menu item (`menu_items` in `menu.rs`) | `help.rs` (when there is a matching key or command); check that no `key` is used twice on the same menu level |
| Added a Ctrl shortcut to the spawn input mode | The prompt input section of `help.rs`; the input box title for Spawn mode in `draw.rs` |
| Added an on-screen marker (colour, `ctx`, quota, `!bypass` and so on) | The on-screen markers section of `help.rs` |

The help panel is a hard-coded list in `help.rs`. **No test compares it with the actual keys.**

## Protocol and Data Structures

| You changed | Also update |
| --- | --- |
| Added a field to `SpawnRequest` | Every struct literal that builds one (currently `src/cmd/session.rs`, `crates/ertangle-tui/src/commands.rs`, `crates/ertangle-daemon/src/mcp.rs`, the handoff in `handlers/session.rs`, and tests); always `#[serde(default)]`, so that older clients and logs still parse; the schema and description of the MCP tool `ertangle_spawn` |
| Added a field to `Session` | Every `Session { … }` literal (tests in core, daemon and tui, and the `handoff.rs` tests); `#[serde(default)]`, or an old `events.jsonl` cannot be replayed |
| Added a `Request` or `Frame` variant | The `match` in `handlers/mod.rs` (it has no wildcard arm, so a miss does not compile); the CLI subcommand (`src/main.rs` and `src/cmd/`); `COMMANDS` and the help panel when needed |
| Added an `Event` variant | `State::apply` (`crates/ertangle-core/src/lib.rs`) must handle it, or replay does not restore that state; the matching `AgentEvent` in `ingest`; `#[serde(default)]` on fields that go into the snapshot |
| Added an `AgentEvent` variant | Whether each of the four adapters should send it; the `match` in `ingest` (`crates/ertangle-daemon/src/lib.rs`) |
| Added a field to `SessionSpec` | Every literal: `handlers/session.rs`, the `claude.rs` and `codex.rs` tests, `tests/claude_fake.rs` |

## Website

The site lives in its own repository, [ertangle-web](https://github.com/single9/ertangle-web). It generates its docs pages from `README*.md` and `docs/{CLI,CONFIG,TUI-GUIDE}*.md` here.

| You changed | Also update in ertangle-web |
| --- | --- |
| Features, supported agents, install commands or keys described in the READMEs | The landing page copy in both languages (`src/i18n/landing.ts`) and the commands in `src/components/Install.astro` |
| The "Quick Start" or "Supported Agents" headings of either README, or the title / language links / introduction layout at the top of a user doc | `scripts/sync-docs.mjs`, which looks for them and fails the build when they are missing |

## Configuration

| You changed | Also update |
| --- | --- |
| Added a field to `config.toml` (`crates/ertangle-daemon/src/config.rs`) | `Config::layered` (the repo overrides the global config field by field; a missing field means the repo setting is ignored); the precedence in `resolve` (request > role > agent); the matching README section; tests for parsing and overriding |
| Added an option that agents support (model, effort, sandbox, tool limits and so on) | Where each adapter applies it, and the check at the start of `spawn()` in `crates/ertangle-adapter/src/lib.rs` that reports unsupported options as an error; never ignore one silently |

## Agents

| You changed | Also update |
| --- | --- |
| Added or changed where an agent's model or effort list comes from | The TUI picker (`model_choices` and `query_models` in `menu.rs`); the end of an Antigravity id is split into model and effort (`split_effort_suffix`) |
| Added a source of quota or context data | Send `AgentEvent::Quota` or `AgentEvent::Context` from that adapter; describe it in the `README`; for agents without a source, state in the docs that it is not shown |
| How an adapter reports agent errors (`AgentEvent::Output` plus `Note`; `stderr.rs` collects the end of stderr) | A new adapter must use `Stdio::piped()` for stderr and call `report_exit` in the thread that waits for the exit. Never use `Stdio::null()`, and never leave the pipe unread (a full pipe hangs the agent). Send the error text only once |
| The keywords that detect an exhausted quota (`ertangle_core::looks_like_limit`) | Add tests, and make sure ordinary errors do not match (for example a file name containing `limit`) |

## Documentation

| You changed | Also update |
| --- | --- |
| Behaviour that users can see | `README.md` (only current behaviour and limits, nothing that is not done yet) |
| Architecture, event flow, design trade-offs | `docs/DESIGN.md`; known gaps go into its appendix of unimplemented items |
| What was verified by hand on real agents | `docs/VERIFICATION.md` (record the agents and versions actually run; never list something as verified that was not run) |
| Finished a ticket in `docs/tickets/` | Tickets do not update themselves; mark it in the list in `docs/tickets/README.md` as well |

## Release Checklist

Go through every item before tagging, and release only when all of them pass. The README is published to crates.io with the crate, and can only be corrected there with the next version.

1. **Code review**: Review everything between the previous tag and the commit to be released (`git diff <previous tag>...HEAD`), both against what the tickets ask for and against the project's standards. Report the findings to the user, who decides what to fix before the release; then review the fixes as well. Do not release while a problem that wrongly approves operations, loses data or disables user settings is open.
2. **README**: The key features, the key table and the table of supported agents in `README.md` and `README.zh-TW.md` must match how this version behaves. Go through every entry of this version in `CHANGELOG.md`: new features are mentioned, removed features and commands are gone.
3. **User docs**: `docs/CLI*`, `docs/TUI-GUIDE*` and `docs/CONFIG*` must not mention removed commands, config keys or keys. Search for the names removed in this version with `rg` to confirm. Headings and tables must match between the Chinese and English versions.
4. **Numbers in the docs**: Hard-coded numbers, such as the MCP tool count, must match the code.
5. **Screenshots and demo video**: Capture them again when the layout has changed noticeably; if there is no time, say in the release notes that the pictures are old.
   - **Screenshots**: `make screenshots` regenerates the five README screenshots (`docs/images/tui-*.png`). The demo data is in `crates/ertangle-tui/src/screenshots.rs`, and `scripts/screenshots.sh` turns it into PNG files with headless Chrome (needs Chrome or Chromium, and the Hack Nerd Font Mono font). Look at each one: nothing cut off, no missing-glyph boxes.
   - **Demo video**: `make demo-video` writes the video at the top of the README to `target/demo/ertangle-demo.mp4` (the script is in `crates/ertangle-tui/src/demo_video.rs`; it also needs ffmpeg). Extract a few frames with ffmpeg and look at them before uploading. The upload is manual: drop the file into the comment box of any GitHub issue to get a `user-attachments` URL (the comment does not have to be sent), then replace the video URL at the top of `README.md` and `README.zh-TW.md`.
6. **Version number**: Bump the minor or patch version by default. Ask the user before bumping the major version, even when `git cliff --bumped-version` computes one.
7. **CI**: CI on `main` must be green for the commit to be released.
8. **crates.io**: Run `publish-crates.yml` only after the GitHub release workflow has passed. Publishing cannot be undone, only yanked.

## Tests and Builds

- Before committing, run `cargo fmt`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (CI runs the same three).
- Unit tests must not depend on whether an agent is installed on the machine. To make a start fail, point `ERTANGLE_CLAUDE_BIN` at a path that does not exist.
- When a test needs a fake agent, use `crates/ertangle-adapter/tests/fake_claude.sh` (it must stay executable in git).
- Call `flush_log()` before a test loads the event log again; the log is written asynchronously.
- When the project is on a disk that does not support `chmod`, `sed -i` prints a permission warning but still changes the file; check the result with `git diff`.
