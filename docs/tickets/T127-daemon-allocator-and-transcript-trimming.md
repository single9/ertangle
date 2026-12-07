# T127: Daemon memory optimization (Linux glibc malloc arena tuning, stale ended transcript trimming, `StateSummary` CLI)

Priority: P2 / Scope: `ertangle`, `ertangle-core`, `ertangle-daemon` / Depends on: T126
Status: done

## Problem

Follow-up live profiling of `/proc/<pid>/smaps` after 7.7h of daemon runtime (post-T126) revealed three remaining memory bottlenecks:

1. **glibc per-thread malloc arenas (~90 MiB `Private_Dirty`)**:
   - Main `[heap]` is only ~15 MiB, while ~90 MiB of `Private_Dirty` is retained across ~16–20 glibc per-thread malloc arenas (6–9 MiB each) created by short-lived connection threads.
2. **Stale ended sessions in `state.sessions` retain full transcripts (~2.3 MiB raw / ~2.8 MiB JSON)**:
   - 50 ended sessions >= 24h old (e.g. ended coordinators kept in `state.sessions` to preserve the session tree) still hold 22,822 transcript lines because `archive_session` only trims transcripts when a session is moved to `archived_sessions`.
3. **Transcript-independent CLI commands still request `Request::Snapshot` (6.3 MiB JSON vs 1.6 MiB `Request::StateSummary`)**:
   - Commands in `src/cmd/` (`session.rs`, `task.rs`, `cost.rs`, `completions.rs`, and `cmd_playbook` in `export.rs`) do not read `state.transcripts` yet force the daemon to serialize and transmit all transcripts.

## Design & Requirements

1. **Linux glibc malloc arena & mmap tuning (`crates/ertangle-daemon/src/lib.rs`, `client.rs`)**:
   - Apply `MALLOC_ARENA_MAX=2`, `MALLOC_MMAP_THRESHOLD_=131072` (128 KiB), and `MALLOC_TRIM_THRESHOLD_=131072` (when not already set by the user) via `apply_daemon_malloc_env()` on Linux non-musl when spawning (`ensure_daemon`) or restarting (`Shared::restart`) the daemon.
   - Note: `mimalloc` was benchmarked first and rejected — its 32 MiB segment pre-allocation regressed `ertangle mcp` from 3.5–5.3 MiB up to 16–22 MiB and spiked `daemon` to 389 MiB under 15 concurrent connections. glibc tuning adds zero dependencies, keeps `unsafe_code = "forbid"`, and returns large transient JSON/snapshot buffers immediately via `munmap`.
2. **Trim transcripts of stale ended sessions (`>= 24h`) + `shrink_to_fit()` (`ertangle-core`, `ertangle-daemon`)**:
   - Call `buf.shrink_to_fit()` in `State::archive_session` after capping to `ARCHIVED_TRANSCRIPT_CAP`.
   - Add `State::trim_stale_ended_transcripts(&mut self, now_ms: u64, ttl_ms: u64) -> usize` to pop excess front lines down to `ARCHIVED_TRANSCRIPT_CAP` and call `buf.shrink_to_fit()` for ended sessions with `now_ms.saturating_sub(s.ended_or_created_ms()) >= ttl_ms`.
   - Call `inner.state.trim_stale_ended_transcripts(now_ms, STALE_TRANSCRIPT_TTL_MS)` (`24h`) at the end of `Shared::prune_ended_sessions` in `crates/ertangle-daemon/src/sweep.rs`.
3. **Switch transcript-independent CLI commands to `Request::StateSummary` (`src/cmd/`)**:
   - Replace `Request::Snapshot` with `Request::StateSummary` in `src/cmd/session.rs` (`cmd_whoami`, `cmd_sessions`, `cmd_queue`, `cmd_resume`, `cmd_ps`), `src/cmd/task.rs` (`cmd_tasks`), `src/cmd/cost.rs` (`cmd_quota`, `cmd_cost`), `src/cmd/completions.rs` (`fetch_session_names`), and `src/cmd/export.rs` (`cmd_playbook` only; `cmd_export` keeps `Request::Snapshot`).

## Acceptance Criteria

1. `ensure_daemon` and `Shared::restart` apply Linux glibc malloc arena/mmap/trim tuning (unless overridden by user env) with zero extra dependencies and `unsafe_code = "forbid"` intact.
2. `State::trim_stale_ended_transcripts` trims only ended sessions `>= ttl_ms` down to `ARCHIVED_TRANSCRIPT_CAP` and preserves live and recently ended sessions.
3. `Shared::prune_ended_sessions` trims stale ended coordinator transcripts (`>= 24h`) while keeping coordinators in `state.sessions`.
4. All transcript-independent CLI commands in `src/cmd/` use `Request::StateSummary`; `cmd_export` retains `Request::Snapshot`.
5. `make pre-commit` and `cargo test --workspace` pass.
