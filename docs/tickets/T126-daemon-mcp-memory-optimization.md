# T126: Reduce `ertangle daemon` and `ertangle mcp` memory footprint (streaming replay, transcript-free MCP snapshots, on-demand log rotation state)

Priority: P2 / Scope: `ertangle-core`, `ertangle-protocol`, `ertangle-daemon` / Depends on: none
Status: ready-for-agent

## Problem

Live memory profiling (`/proc/<pid>/smaps_rollup` on Linux with a 28 MB `events.jsonl` and 4 active sessions) shows `ertangle` itself consuming **335.3 MiB RSS** (~326 MiB `Private_Dirty` heap):

- `ertangle daemon`: **244.0 MiB RSS** (240.5 MiB `Private_Dirty`)
- 4 × `ertangle mcp` bridge processes: **18.5–30.8 MiB RSS each** (**91.2 MiB total**, ~21 MiB `Private_Dirty` each)

Root causes identified in the codebase:

1. **MCP bridges fetch full `State` including all `transcripts` on every tool call** (`crates/ertangle-daemon/src/mcp.rs:150, 814, 828, 989, 1076, 1139`):
   - `initialize` (`session_instructions`), `ertangle_whoami`, `ertangle_peers`, `ertangle_task_list`, `ertangle_task_update` (parent report lookup), and `ertangle_review_submit` (`Approve` self-approval guard) all send `Request::Snapshot`.
   - `daemon` clones `inner.state` (including every session's `transcripts`, up to 4,000 lines × dozens of sessions) and serializes tens of MB of JSON over the Unix socket, even though `mcp.rs` never reads `state.transcripts`.
   - Each `ertangle mcp` process allocates and deserializes the full transcript payload, locking in a 20–30 MiB glibc heap high-water mark permanently per session.
2. **Startup replay buffers the entire `events.jsonl` twice and retains `BACKLOG_CAP = 20_000`** (`crates/ertangle-daemon/src/lib.rs:73, 165-194, 373-387`):
   - `replay_log` collects every record from disk into `Vec<Record>`, and `restore_with` filters it into a second `backlog_all: Vec<Record>` before skipping to the tail.
   - `inner.backlog` permanently retains 20,000 full `Record`s (with cloned output/tool strings), even though reconnecting clients behind by >2,000–4,000 records are faster and smaller to catch up via a single `Frame::Snapshot` (and `CLIENT_QUEUE_CAP` is already `4096`).
3. **`LogWriter` permanently holds a second full clone of `State`** (`crates/ertangle-daemon/src/lib.rs:375-380`, `crates/ertangle-daemon/src/logwriter.rs:172-203`):
   - `spawn_log_writer` receives `state.clone()` solely to write a compaction `Event::Snapshot` when `events.jsonl` exceeds the rotation threshold (rarely triggered).
   - Keeping a live duplicate `State` (with all transcripts) in `LogWriter` doubles the daemon's core state memory continuously and forces `LogWriter::handle` to apply every event a second time.

## Design & Requirements

### 1. Transcript-free State Snapshot for MCP (`ertangle-core`, `ertangle-protocol`, `ertangle-daemon`)
- In `crates/ertangle-core/src/lib.rs`: implement `State::clone_without_transcripts(&self) -> State` using exhaustive struct destructuring (`let State { seq, sessions, ..., transcripts: _, ... } = self;`) so any future field added to `State` triggers a compile-time error if omitted, and `self.transcripts` is never cloned.
- Add a lightweight request variant in `crates/ertangle-protocol/src/lib.rs`:
  - `Request::StateSummary` (wire tag `"state_summary"`), returning `Frame::Snapshot { state }` where `state.transcripts` is empty (preserving all other fields: `sessions`, `archived_sessions`, `tasks`, `messages`, `artifacts`, `reviews`, `pending_permissions`, `pending_questions`, `log_ok`, `quotas`, `auth_statuses`, `queues`, `inbox_cursors`, `checkpoints`, `seq`).
  - Keep `Request::Snapshot` unchanged for full wire backwards compatibility with TUI, Web UI, CLI, and remote hosts.
- In `crates/ertangle-daemon/src/lib.rs` & `handlers/mod.rs`:
  - Add `Shared::state_summary(&self) -> State` mirroring `Shared::snapshot(&self)` — acquires `lock(&self.inner)`, calls `inner.state.clone_without_transcripts()`, and overlays `st.log_ok = self.log_ok.load(Ordering::SeqCst)`.
  - Handle `Request::StateSummary` via `shared.state_summary()`.
- In `crates/ertangle-daemon/src/mcp.rs`:
  - Replace all 6 `Request::Snapshot` roundtrips (lines 150, 814, 828, 989, 1076, 1139 — verified none read `state.transcripts`) with `Request::StateSummary`.
  - Update unit test mocks in `mcp.rs` (e.g. `ertangle_review_submit_validates_and_blocks_self_approval` at line 2299) to expect `Request::StateSummary`.

### 2. Streaming Log Replay & Tighter `BACKLOG_CAP` (`ertangle-daemon/src/lib.rs`)
- Lower `BACKLOG_CAP` from `20_000` to `4_000` (aligned with `CLIENT_QUEUE_CAP = 4096`; larger gaps fall back cleanly to `Frame::Snapshot`).
- Add a streaming replay helper `replay_log_bounded(path: &Path, backlog_cap: usize) -> Result<(State, VecDeque<Record>, u64)>` used by `Shared::restore_with`:
  - If `!path.is_file()`, return `Ok((State::new(), VecDeque::new(), 0))` (matching `replay_files`).
  - Read `events.jsonl` line-by-line via `BufReader`, call `state.apply(&rec)`, update `last_seq = last_seq.max(rec.seq)` (before filtering `Event::Snapshot`, so a snapshot-only file still restores `last_seq`), and push non-`Snapshot` records into a `VecDeque::new()` (grown organically, not pre-allocated to `backlog_cap`) capped at `backlog_cap` (`pop_front()` when exceeding cap).
  - Preserve corrupt-line counting and `tracing::warn!` behavior from `replay_files`.
  - Eliminates both full-file `Vec<Record>` allocations (`records` and `backlog_all`) during daemon startup.
- Keep `pub fn replay_log` / `replay_log_all` intact for `ertangle replay` CLI and existing tests.

### 3. Remove Duplicate `State` from `LogWriter` (`ertangle-daemon/src/logwriter.rs`, `lib.rs`)
- Remove the `state: State` field from `LogWriter` (so `LogWriter` no longer holds a permanent clone of `State` or re-applies every record).
- **Exact-`seq` push-on-rotation protocol** (do **not** pull `Shared::snapshot()` asynchronously from the `LogWriter` thread — pulling from `Shared` while earlier records are still queued in `mpsc` writes a future `Event::Snapshot` ahead of queued records, causing non-idempotent double-apply on `replay_log`, and can leave a rotated file without a snapshot header if `Weak::upgrade()` returns `None` during shutdown):
  - `spawn_log_writer` returns `(Sender<LogMsg>, Arc<AtomicBool> /* log_ok */, Arc<AtomicBool> /* rotation_due */)` (no `State` argument, no `Weak<Shared>` cyclic init).
  - In `LogWriter::write_line`, when `self.size >= self.cfg.max_bytes`, set `self.rotation_due.store(true, Ordering::Release)`.
  - Add `LogMsg::Rotate(Box<State>)`.
  - In `Shared::emit_locked` (while holding `inner` lock, right after sending `LogMsg::Rec`), if `self.log_rotation_due.swap(false, Ordering::AcqRel)` is `true`, send `LogMsg::Rotate(Box::new(inner.state.clone()))` over `log_tx`. Because `mpsc` is FIFO and `emit_locked` holds `inner`, every `Rec` with `seq <= snap.seq` precedes `LogMsg::Rotate(snap)` and every `Rec` with `seq > snap.seq` follows it.
  - In `Shared::flush_log`: after the first `LogMsg::Flush` completes, if `self.log_rotation_due.swap(false, Ordering::AcqRel)` is `true`, lock `inner`, send `LogMsg::Rotate(Box::new(inner.state.clone()))`, and send a second `LogMsg::Flush` (ensuring tight-loop bursts followed by `flush_log()` rotate deterministically).
  - In `LogWriter::rotate(&mut self, state: State)`: guard `if self.file.is_none() || self.size < self.cfg.max_bytes { return; }` (ignoring any spurious double-trigger), rotate `events.jsonl` -> `events.jsonl.1`..`keep`, open the new `events.jsonl`, and write `Record { seq: state.seq, ts: now_millis(), event: Event::Snapshot { state: Box::new(state) } }` on line 1.

### 4. Optional Follow-up (Out of Scope for Initial PR unless trivial)
- Switching transcript-independent CLI commands (`src/cmd/session.rs`, `task.rs`, `cost.rs`, `completions.rs`) from `Request::Snapshot` to `Request::StateSummary` to avoid transient daemon-side transcript serialization.
- Trimming transcripts of long-ended sessions kept in `state.sessions` (e.g. ended coordinators older than 24h) can be evaluated separately after measuring the post-T126 RSS baseline.

## Acceptance Criteria

1. `State::clone_without_transcripts()` uses exhaustive destructuring and produces an identical `State` except `transcripts` is empty, without cloning `self.transcripts`.
2. `Request::StateSummary` round-trips cleanly over JSON wire protocol, overlays `log_ok` via `Shared::state_summary()`, and is used by `ertangle mcp` across all 6 transcript-independent call sites (`session_instructions`, `ertangle_whoami`, `ertangle_peers`, `ertangle_task_list`, `ertangle_task_update`, `ertangle_review_submit`).
3. `Shared::restore_with` streams `events.jsonl` into a bounded `VecDeque` (`BACKLOG_CAP = 4_000`) with zero full-history `Vec<Record>` allocation.
4. `LogWriter` holds no persistent `State` copy; log rotation writes an exact-`seq` `Event::Snapshot` header and survives `replay_log` / `replay_log_all` round-trips with no duplicate-applied events and contiguous `seq`.
5. Unit & integration tests cover:
   - `State::clone_without_transcripts` preserves all non-transcript fields and leaves `transcripts` empty.
   - `Request::StateSummary` handler returns empty `transcripts`, accurate `log_ok`, and populated sessions/tasks/messages.
   - `replay_log_bounded` preserves exact final `State`, `seq`, and capped `backlog` (excluding `Event::Snapshot` records), including missing-file, snapshot-only, and corrupt-line cases.
   - `LogWriter` rotation under concurrent `Shared::emit` and burst + `flush_log()` writes a valid exact-`seq` compaction snapshot with no deadlock and exact `replay_log` / `live` state equality.
6. `make pre-commit` and `cargo test --workspace` pass.
7. Target memory impact (manual benchmark via `/proc/<pid>/smaps_rollup` on a ~28 MB `events.jsonl` with 4 sessions on Linux):
   - `ertangle mcp` `Private_Dirty` drops from ~18–21 MiB to < 6 MiB per process.
   - `ertangle daemon` `Private_Dirty` drops by > 50% (target < 100 MiB).
