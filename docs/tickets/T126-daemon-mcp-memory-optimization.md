# T126: Reduce `ertangle daemon` and `ertangle mcp` memory footprint (streaming replay, transcript-free MCP snapshots, on-demand log rotation state)

Priority: P2 / Scope: `ertangle-protocol`, `ertangle-daemon` / Depends on: none
Status: ready-for-agent

## Problem

Live memory profiling (`/proc/<pid>/smaps_rollup` on Linux with a 28 MB `events.jsonl` and 4 active sessions) shows `ertangle` itself consuming **335.3 MiB RSS** (~326 MiB `Private_Dirty` heap):

- `ertangle daemon`: **244.0 MiB RSS** (240.5 MiB `Private_Dirty`)
- 4 × `ertangle mcp` bridge processes: **18.5–30.8 MiB RSS each** (**91.2 MiB total**, ~21 MiB `Private_Dirty` each)

Root causes identified in the codebase:

1. **MCP bridges fetch full `State` including all `transcripts` on every tool call** (`crates/ertangle-daemon/src/mcp.rs:150, 814, 828, 989, 1076, 1139`):
   - Every `ertangle_whoami`, `ertangle_peers`, `ertangle_task_list`, `ertangle_inbox`, `ertangle_spawn`, etc. sends `Request::Snapshot`.
   - `daemon` clones `inner.state` (including every session's `transcripts`, up to 4,000 lines × dozens of sessions) and serializes tens of MB of JSON over the Unix socket, even though `mcp.rs` never reads `state.transcripts`.
   - Each `ertangle mcp` process allocates and deserializes the full transcript payload, locking in a 20–30 MiB glibc heap high-water mark permanently per session.
2. **Startup replay buffers the entire `events.jsonl` twice and retains `BACKLOG_CAP = 20_000`** (`crates/ertangle-daemon/src/lib.rs:73, 165-194, 373-387`):
   - `replay_log` collects every record from disk into `Vec<Record>`, and `restore_with` filters it into a second `backlog_all: Vec<Record>` before skipping to the tail.
   - `inner.backlog` permanently retains 20,000 full `Record`s (with cloned output/tool strings), even though reconnecting clients behind by >2,000–4,000 records are faster and smaller to catch up via a single `Frame::Snapshot`.
3. **`LogWriter` permanently holds a second full clone of `State`** (`crates/ertangle-daemon/src/lib.rs:375-380`, `crates/ertangle-daemon/src/logwriter.rs:172-203`):
   - `spawn_log_writer` receives `state.clone()` solely to write a compaction `Event::Snapshot` when `events.jsonl` exceeds the rotation threshold (rarely triggered).
   - Keeping a live duplicate `State` (with all transcripts) in `LogWriter` doubles the daemon's core state memory continuously and forces `LogWriter::handle` to apply every event a second time.

## Design & Requirements

### 1. Transcript-free State Snapshot for MCP (`ertangle-protocol`, `ertangle-daemon`)
- Add a lightweight request variant in `crates/ertangle-protocol/src/lib.rs`:
  - `Request::StateSummary` (wire tag `"state_summary"`), returning `Frame::Snapshot { state }` where `state.transcripts` is empty (preserving all other fields: `sessions`, `archived_sessions`, `tasks`, `messages`, `pending_permissions`, `pending_questions`, `quotas`, `auth_statuses`, `checkpoints`, `queues`, `seq`, etc.).
  - Keep `Request::Snapshot` unchanged for full wire backwards compatibility with TUI, Web UI, CLI, and remote hosts.
- In `crates/ertangle-daemon/src/handlers/mod.rs`: handle `Request::StateSummary` by cloning `inner.state` **without** cloning `inner.state.transcripts` (implement a helper `State::clone_without_transcripts(&self) -> State` in `ertangle-core` so `daemon` never even allocates temporary transcript clones!).
- In `crates/ertangle-daemon/src/mcp.rs`: replace all `Request::Snapshot` roundtrips (lines 150, 814, 828, 989, 1076, 1139 — verify no MCP tool reads `state.transcripts`; if any tool ever does, keep `Request::Snapshot` only for that tool) with `Request::StateSummary`.

### 2. Streaming Log Replay & Tighter `BACKLOG_CAP` (`ertangle-daemon/src/lib.rs`)
- Lower `BACKLOG_CAP` from `20_000` to `4_000` (sufficient for transient disconnects; larger gaps fall back cleanly to `Frame::Snapshot`).
- Add a streaming replay helper `replay_log_bounded(path: &Path, backlog_cap: usize) -> Result<(State, VecDeque<Record>, u64)>` used by `Shared::restore_with`:
  - Reads `events.jsonl` line-by-line via `BufReader`, calls `state.apply(&rec)`, tracks `last_seq = rec.seq`, and pushes non-`Snapshot` records into a `VecDeque` capped at `backlog_cap` (`pop_front()` when exceeding cap).
  - Eliminates both full-file `Vec<Record>` allocations (`records` and `backlog_all`) during daemon startup.
- Keep `pub fn replay_log` / `replay_log_all` intact for `ertangle replay` CLI and existing tests.

### 3. Remove Duplicate `State` from `LogWriter` (`ertangle-daemon/src/logwriter.rs`, `lib.rs`)
- Remove the `state: State` field from `LogWriter` (so `LogWriter` no longer holds a permanent clone of `State` or re-applies every record).
- Pass a snapshot provider callback `snapshot_fn: Box<dyn Fn() -> State + Send>` (backed by `Weak<Shared>` or `Arc<Mutex<Inner>>` clone-on-rotate) — OR have `Shared::emit` pass an optional `State` only when rotation is due — so `State` is only read at the moment `events.jsonl` actually rotates!
  - **Deadlock rule**: never call `snapshot_fn` while `Shared::inner` is locked on the caller thread, and never block `Shared::emit` waiting for `LogWriter`. Because `LogWriter` runs on its own background thread and `Shared::emit` sends asynchronously via `mpsc::Sender` after releasing `inner`, calling `weak_shared.upgrade().map(|s| s.snapshot())` from the `LogWriter` thread on rotation is deadlock-free (verify with a concurrency test!).
  - For `LogWriter::flush` / `drop`, ensure rotation with `Weak::upgrade() == None` (during shutdown) simply skips snapshot compaction without panicking.

### 4. Optional Follow-up (Out of Scope for Initial PR unless trivial)
- Trimming transcripts of long-ended sessions kept in `state.sessions` (e.g. ended coordinators older than 24h) can be evaluated separately after measuring the post-T126 RSS baseline.

## Acceptance Criteria

1. `State::clone_without_transcripts()` produces an identical `State` except `transcripts` is empty, without cloning `self.transcripts`.
2. `Request::StateSummary` round-trips cleanly over JSON wire protocol and is used by `ertangle mcp` for all transcript-independent tools (`ertangle_whoami`, `ertangle_peers`, `ertangle_task_list`, `ertangle_inbox`, `ertangle_spawn`, etc.).
3. `Shared::restore_with` streams `events.jsonl` into a bounded `VecDeque` (`BACKLOG_CAP = 4_000`) with zero full-history `Vec<Record>` allocation.
4. `LogWriter` holds no persistent `State` copy; log rotation still writes a valid `Event::Snapshot` header and survives `replay_log` / `replay_log_all` round-trips.
5. Unit & integration tests cover:
   - `State::clone_without_transcripts` preserves all non-transcript fields and leaves `transcripts` empty.
   - `Request::StateSummary` handler returns empty `transcripts` and populated sessions/tasks/messages.
   - `replay_log_bounded` preserves exact final `State`, `seq`, and capped `backlog` (excluding `Event::Snapshot` records).
   - `LogWriter` rotation under concurrent `Shared::emit` writes a valid compaction snapshot with no deadlock.
6. `make pre-commit` and `cargo test --workspace` pass.
7. Target memory impact (verified via `/proc/<pid>/smaps_rollup` on a ~28 MB `events.jsonl` with 4 sessions):
   - `ertangle mcp` `Private_Dirty` drops from ~18–21 MiB to < 6 MiB per process.
   - `ertangle daemon` `Private_Dirty` drops by > 50% (target < 100 MiB).
