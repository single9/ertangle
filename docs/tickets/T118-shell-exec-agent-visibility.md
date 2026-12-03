# T118 — Shell exec agent visibility: bounded history ring buffer + MCP `ertangle_shell_history` and `!! <cmd>` prompt attachment

Priority: P2　Scope: `ertangle-protocol`, `ertangle-daemon`, `ertangle-tui`, Web UI　Depends on: T74, T91

## Problem

User-invoked `! <cmd>` shell executions (T74) run in a session's working directory and write output to the transcript, but the agent itself has no visibility into them:

1. **No on-demand inspection**: Agents cannot check whether the user ran a build/test command via `! <cmd>`, whether it is still running, or what its exit code and tail output were. Automatically injecting every `!` command into the prompt would bloat context and risk leaking output the user only wanted to glance at.
2. **No explicit opt-in push**: When the user runs a shell command specifically to hand its output to the active agent (e.g., reproducing a test failure or checking environment state), there is no shorthand to attach that redacted output to their next prompt.

## Evidence

- `crates/ertangle-daemon/src/handlers/session.rs` (`handle_exec`, `run_shell_in_timeout`): runs `sh -c <command>` in a background thread with 60s timeout and 64 KB / 200-line output cap, emits `Event::UserPrompt` and `Event::Output`, then discards the execution record.
- `crates/ertangle-daemon/src/mcp.rs`: exposes read-only inspection tools (`ertangle_diff`, `ertangle_task_list`, etc.) with `redact_secrets` applied, but has no tool for shell execution history.
- `crates/ertangle-tui/src/commands.rs` (`submit_prompt_or_route`, `execute_command`) and `crates/ertangle-daemon/src/web/index.html` (`sendPrompt`): route `!<cmd>` and `:!<cmd>` to `Request::Exec`, with no `!!<cmd>` variant.

## Analysis / decisions

- **Option A (on-demand pull)**: Maintain a bounded in-memory ring buffer (`SHELL_HISTORY_CAP = 64`) in `ertangle-daemon` (`crates/ertangle-daemon/src/shell_history.rs`).
  - Records are inserted with `status: Running` before the shell thread starts and updated on completion (`Exited`, `TimedOut`, `Failed`).
  - While `Running`, stdout/stderr chunks are appended to a bounded live tail buffer (64 KB) so agents can inspect running commands on demand.
  - Both the command string and captured output are passed through `ertangle_core::redact_secrets` before storage/return (and `mcp.rs` redacts all tool responses as defense-in-depth).
  - Eviction prefers the oldest finished entry so long-running commands are not dropped prematurely.
  - Exposed via `Request::ShellHistory` / `Frame::ShellHistory` and read-only MCP tool `ertangle_shell_history` (`readOnlyHint: true`, supports `session`, `id`, `limit`, `tail_lines`).
- **Option B (explicit push via `!! <cmd>`)**:
  - Extend `Request::Exec` with `#[serde(default)] attach_to_prompt: bool` for backwards compatibility.
  - TUI (`submit_prompt_or_route`, `execute_command`) and Web UI (`sendPrompt`) recognize `!! <cmd>` before `!<cmd>` and set `attach_to_prompt: true`.
  - When a `!!` command finishes, `ertangle-daemon` stores a bounded, redacted summary (up to 40 tail lines / 4 KB, max 5 pending items per session) in `pending_attachments`.
  - `handle_prompt` drains pending attachments for the target session and prepends a `[Attached shell output]` block to the user's next prompt (leaving internal bus nudges / auto-compact `send_prompt` calls untouched).
  - Edge cases:
    - Empty `!!` command or no active session is rejected identically to `!`.
    - If the user submits a prompt while a `!!` command is still running, already-finished `!!` outputs attach immediately and the still-running command will attach to the subsequent prompt once it finishes (avoiding blocking `handle_prompt`).
    - History and pending attachments are in-memory only and intentionally do not persist across daemon restarts.

## Implementation

1. **`ertangle-protocol`**:
   - Add `#[serde(default)] attach_to_prompt: bool` to `Request::Exec`.
   - Add `Request::ShellHistory`, `ShellExecStatus`, `ShellExecEntry`, and `Frame::ShellHistory`.
2. **`ertangle-daemon`**:
   - Add `crates/ertangle-daemon/src/shell_history.rs` with bounded ring buffer, live tail capture, secret redaction, and per-session pending `!!` attachment queue.
   - Wire `shell_history` into `Shared`, `handle_exec`, `handle_prompt`, and `handle_shell_history`.
   - Expose read-only MCP tool `ertangle_shell_history` in `crates/ertangle-daemon/src/mcp.rs`.
   - Support `!! <cmd>` in Web UI (`crates/ertangle-daemon/src/web/index.html`) with regression test in `web.rs`.
3. **`ertangle-tui` & CLI**:
   - Route `!! <cmd>` and `:!! <cmd>` to `Request::Exec { attach_to_prompt: true }`.
   - Update CLI `cmd_exec` for the new `attach_to_prompt: false` field.
4. **Tests**:
   - Protocol serde roundtrip tests.
   - Unit tests for ring buffer eviction, secret redaction, live tail, and attachment formatting.
   - Daemon handler tests for `!` history queries, running status, and `!!` prompt attachment & drain.
   - MCP tool list/schema test and TUI/Web routing tests.

## Acceptance criteria

- `! <cmd>` executions are recorded in a bounded in-memory ring buffer with running/exited/timed_out/failed status, exit code, and redacted tail output.
- Agents can query running and finished `!` commands on demand via `ertangle_shell_history` without automatic prompt bloat.
- `!! <cmd>` in TUI (prompt and `:!!`) and Web UI executes the command and attaches its redacted, bounded output summary to the next user prompt for that session.
- Secrets in both command strings and outputs are redacted via `ertangle_core::redact_secrets`.
- `make pre-commit` and `cargo test -p ertangle-protocol -p ertangle-daemon -p ertangle-tui` pass.
