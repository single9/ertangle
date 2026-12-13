# T195: Intermittent bundle hash mismatch in the IK end-to-end transfer test

Status: needs-info

Priority: P1 / Scope: daemon transfers over host links / Depends on: T189

## Problem

`tests::noise_e2e::ik_carries_messages_spawn_fetch_and_binary_bundles` (`crates/ertangle-daemon/src/tests/noise_e2e.rs`) failed once with a bundle hash mismatch during a full `ertangle check` run on 2026-12-13, while T193 was being developed (the branch already contained T189 and T182). It passed alone, in the next full run, and in 25 consecutive isolated runs.

A hash mismatch means the receiver assembled bytes that differ from what was sent. Since T189, transfers ride on multiplexed streams of the host link (`async_net`, `xhost_link.rs`), so this is either a data-correctness bug in the new transport (reordered, lost or duplicated bytes under some interleaving) or interference between tests (shared staging directory, shared paths, ports).

## Wanted

- Find the cause. Reproduce it: run the full `ertangle-daemon` unit tests repeatedly (the failure appeared only with the other tests running), and stress the transfer path on its own (several concurrent transfers on one link, small windows, a slow reader, a link drop and resume mid-transfer).
- If it is the transport or the transfer code: fix it and add a deterministic regression test. Candidates to check: chunk order when a request stream is reused (`Requests::take` / `put_back`), a stream handed back while the peer still has bytes queued, resume after a link drop re-sending a chunk, blob framing across a record boundary, the receive budget.
- If it is test interference: isolate the test (its own directories and names) and say exactly what was shared.
- If it cannot be reproduced: say what was tried and how often, and add assertions or logging that will identify the failing chunk and stream next time (expected and actual hash, sequence number, stream id, byte offset).

## Investigation (2026-12-13)

Not reproduced; the cause is unknown.

- The one failure was in `resume_roundtrip_in` (`tests.rs:10141`): the receiver's `assemble` refused the whole content (`整體內容雜湊或大小不符`) after one link drop and resume. Every chunk had passed its own hash check.
- 40 runs of the full `ertangle-daemon` lib tests (2 in parallel): no mismatch.
- Added `concurrent_xfers_survive_repeated_link_drops_intact`: four transfers on one link with repeated drops.

Read through the transfer path:

- Ruled out by reading: corrupted or reordered bytes on the wire (each chunk carries its `seq` and `sha256`, checked twice by the receiver), concurrent receivers writing one part (`xfer_lock`), and shared staging directories (each test has its own).
- Remaining suspect, unconfirmed: the sender's bundle file read differently at chunk time than when its whole hash was taken. Nothing was found that writes to it in between.
- Not excluded: a fault outside the transfer code (hardware, filesystem).

Missing: a second occurrence. The error then shows expected and actual hash and size plus the sender's current bundle hash (a differing one means the file changed). The daemon log (`tracing::warn!`) lists `seq@offset+len:hash` of the first 32 chunks on both ends.

Unrelated flakes seen in the same runs (5 of 40 runs): `mcp_peers_exposes_quota_and_unavailability` with `paths_are_under_expected_dirs` (3 runs), `ended_scratch_sessions_expire_and_orphan_directories_are_purged` (1), `resuming_a_scratch_session_respects_the_limit` (1).
