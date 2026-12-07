# T128: Hardware-bus-style project isolation, topic subscription filter, and cross-project addressing

Priority: P1 / Scope: `ertangle-core`, `ertangle-protocol`, `ertangle-daemon`, `ertangle-tui`, `ertangle` / Depends on: T126
Status: ready-for-agent

## Problem

1. **Cross-project message leaks & unwanted LLM wakeups**:
   - `BusMessage::matches_recipient` (`crates/ertangle-core/src/lib.rs:557-562`) treats `Target::Broadcast` (`*`) and `Target::Channel(_)` (`#topic`) identically as `self.from != session_id` with **no project isolation** and **no topic subscription filtering**.
   - Any `*`, `#channel`, or `ArtifactShare` message in Project A enters Project B's inbox, mailbox, and (for active kinds) **wakes & nudges idle/sleeping agents in completely unrelated projects**, burning full LLM turns.
2. **Cross-project label collisions**:
   - `State::resolve_session_id` resolves labels like `worker/impl` globally across all projects by newest `created_ms`, causing Project A to accidentally route messages to Project B's `worker/impl`.
3. **`ertangle_peers` token waste**:
   - Unlike `ertangle_task_list` (already scoped to `caller_project`), `ertangle_peers` dumps all sessions across all projects including ended sessions (~38 KB JSON).
4. **Unnecessary full `State` clone on every bus send**:
   - `crates/ertangle-daemon/src/bus.rs:330` calls `inner.state.clone()` (cloning all transcripts) on every single bus message.

## Design & Requirements

### 1. Core Data Model & Hardware-Style Acceptance Filter (`ertangle-core`)
- **`BusMessage.project_root`**: add `#[serde(default, skip_serializing_if = "Option::is_none")] pub project_root: Option<String>` representing the canonical target project domain.
  - Legacy messages (`project_root == None` from older logs) infer project domain from `msg.from` via `sessions` / `archived_sessions` (except explicit human global broadcasts where `from == "human"`).
- **`Session.channels`**: add `#[serde(default, skip_serializing_if = "BTreeSet::is_empty")] pub channels: BTreeSet<String>`. Default is empty (**pure opt-in**, zero unexpected wakeups).
- **`Event::SessionChannels`**: `SessionChannels { session: SessionId, channels: BTreeSet<String> }` handled in `State::apply`.
- **`Target::parse_scoped(raw: &str) -> (Option<String>, Target)`**:
  - `*:*` → `(Some("*"), Target::Broadcast)` (explicit global broadcast; **human-only**).
  - `channel:<name>` (legacy alias) → `(None, Target::Channel(name))`.
  - `<project>:<rest>` (when not `channel:` and `<project>` is non-empty and doesn't start with `@`/`#`):
    - `<project>:*` → `(Some(project), Target::Broadcast)`
    - `<project>:#<topic>` → `(Some(project), Target::Channel(topic))`
    - `<project>:<label_or_role>` → `(Some(project), Target::Direct(label_or_role))`
  - Unscoped: `*`, `#<topic>`, `@<target>`, `<target>` → `(None, Target::parse(raw))`.
- **Project & Session Resolution**:
  - `State::project_name_of(root: &str) -> &str`: returns the final path segment (basename) of a project root.
  - `State::resolve_project_root(&self, query: &str) -> Result<String, String>`: matches exact path, unique basename, or unique trailing path suffix (e.g. `parent/name`); returns an ambiguity error listing candidate paths if >1 projects share the name, or a not-found error if 0 match.
  - `State::resolve_session_in_project(&self, project_root: &str, needle: &str) -> Result<SessionId, String>`:
    - Exact `SessionId` match (global if `ses_...` exists in `sessions`).
    - Exact label match within `project_root` (live first, then most recent).
    - Role shorthand (`coordinator` / `reviewer` within `project_root`): if exactly 1 live session has that role in `project_root`, return its ID; if >1 live sessions match, return an ambiguity error listing their labels and IDs.
- **Unified Core Acceptance Filter (`State::message_matches_session(&self, msg: &BusMessage, session: &Session) -> bool`)**:
  - Used consistently by `inbox_for`, `inbox_for_filtered`, `Waiter::matches`, and `deliver_message_noted` (waiters, mailbox, active wakeups, `pending_nudge`).
  - `Target::Direct(target)`: matches strictly `target == session.id` (with legacy fallback: if `!target.starts_with("ses_")`, matches `session.label == target` only within the same project domain).
  - `Target::Broadcast`: `msg.from != session.id` AND (`msg_proj == Some(session.project_root())` OR (`msg.project_root.is_none() && msg.from == "human"`)).
  - `Target::Channel(topic)`: `msg.from != session.id` AND `msg_proj == Some(session.project_root())` AND `session.channels.contains(topic)`.
  - `State::inbox_for_filtered(&self, session_id: &str, after_msg_id: Option<&str>, channel: Option<&str>) -> Vec<BusMessage>`: filters by `message_matches_session` and optional channel name.

### 2. Protocol Extensions (`ertangle-protocol`)
- `SpawnRequest`: add `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub channels: Vec<String>`.
- `Request::BusSend`: add `#[serde(default, skip_serializing_if = "Option::is_none")] pub project: Option<String>`.
- `Request::BusInbox`: add `#[serde(default, skip_serializing_if = "Option::is_none")] pub channel: Option<String>`.
- `Request::BusWait`: add `#[serde(default, skip_serializing_if = "Option::is_none")] pub channel: Option<String>`.
- Add `Request::BusSubscribe { session: SessionId, #[serde(default)] add: Vec<String>, #[serde(default)] remove: Vec<String> }`.

### 3. Daemon Bus Routing, Subscription & Performance (`ertangle-daemon`)
- In `deliver_message_noted`:
  - Enforce global `*:*` (`project == Some("*")`) is **human-only** (`from_sid == "human"`); reject agent attempts with a clear error pointing to `project:*`.
  - Resolve target `project_root` from explicit `project` (via `resolve_project_root`) or sender's `project_root()` (or target session's `project_root()` for `Direct` by `ses_...`).
  - Resolve `Target::Direct` using `resolve_session_in_project` (same-project priority; supports `project:coordinator` role shorthand with ambiguity protection; preserves cross-project direct by exact `ses_...` ID).
  - For `Target::Channel(topic)`: if 0 live sessions in the target project subscribe to `topic`, still emit the `BusMessage` and append a warning to `route_notes` (e.g. `目前專案 <name> 無任何活躍 session 訂閱 #<topic>，不會喚醒收件者`).
  - Stamp `message.project_root` on `BusMessage` (including in `ArtifactShare` at `handlers/session.rs`).
  - Remove `let state_clone = inner.state.clone();` at `bus.rs:330` (read directly from `inner.state` or use a lightweight snapshot without transcripts).
  - In nudge text when `sender_project != recipient_project`, annotate the sender's project name (e.g. `[budget-planner]`).
- Handle `Request::BusSubscribe`: normalize channel names (strip leading `#`, trim, ignore empties), update `session.channels`, emit `Event::SessionChannels`, reply `Frame::ok_note(...)`.
- In `handle_spawn`: initialize `session.channels` from `SpawnRequest.channels` (normalized).
- In `Waiter`: add `channel: Option<String>` and evaluate `state.message_matches_session(msg, sess)`.
- In `mcp.rs`:
  - `ertangle_send`: parse `to` with `Target::parse_scoped`, also accept optional `project` arg; pass `project` to `Request::BusSend`.
  - `ertangle_spawn`: accept optional `channels: Vec<String>`.
  - Add `ertangle_subscribe` and `ertangle_unsubscribe` MCP tools.
  - `ertangle_inbox` and `ertangle_wait`: accept optional `channel: String` filter.
  - `ertangle_peers`: default `all_projects: false`, `include_ended: false`, optional `project: String`; return `peers` + compact `active_projects: [{ project, project_root, live_count }]`.
- Update `collab.rs` collaboration instructions to document project-scoped bus, `project:target` syntax, and `#channel` opt-in subscriptions.

### 4. CLI & TUI (`src/cmd/`, `crates/ertangle-tui/`)
- CLI `ertangle send`: parse `--to` with `Target::parse_scoped` and pass `project` to `Request::BusSend`.
- CLI `ertangle inbox` / `ertangle wait`: support optional `--channel <name>`.
- CLI: add `ertangle subscribe <channels...>` and `ertangle unsubscribe <channels...>` subcommands.
- TUI `:send` (`crates/ertangle-tui/src/commands.rs`): use `Target::parse_scoped` and pass `project` to `Request::BusSend`; display project badge on cross-project bus messages where rendered.
- Web UI: remains backwards-compatible (ignores optional new fields gracefully).

## Acceptance Criteria

1. Broadcast (`*`), `#channel`, and `ArtifactShare` in Project A never appear in Project B's `inbox_for`, never unblock Project B's `Waiter`, and never wake/nudge Project B's sessions.
2. `#channel` only delivers to sessions in the target project that subscribed to that channel; sending to a `#channel` with 0 live subscribers records the message and returns a warning note.
3. Cross-project addressing works via `project:*`, `project:#topic`, `project:<label>`, `project:coordinator` (with ambiguity error on >1 live coordinators), and exact `ses_...` IDs; `*:*` is rejected for non-human senders.
4. `ertangle_peers` defaults to same-project live sessions plus `active_projects` summary, with optional `project` / `all_projects` / `include_ended` overrides.
5. `deliver_message_noted` no longer clones `inner.state` with transcripts.
6. `make pre-commit` (including `make i18n-check` if any `tr!()` strings were added) and `cargo test --workspace` pass.
