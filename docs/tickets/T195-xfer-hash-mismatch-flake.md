# T195: Intermittent bundle hash mismatch in the IK end-to-end transfer test

Status: ready-for-agent

Priority: P1 / Scope: daemon transfers over host links / Depends on: T189

## Problem

`tests::noise_e2e::ik_carries_messages_spawn_fetch_and_binary_bundles` (`crates/ertangle-daemon/src/tests/noise_e2e.rs`) failed once with a bundle hash mismatch during a full `ertangle check` run on 2026-12-13, while T193 was being developed (the branch already contained T189 and T182). It passed alone, in the next full run, and in 25 consecutive isolated runs.

A hash mismatch means the receiver assembled bytes that differ from what was sent. Since T189, transfers ride on multiplexed streams of the host link (`async_net`, `xhost_link.rs`), so this is either a data-correctness bug in the new transport (reordered, lost or duplicated bytes under some interleaving) or interference between tests (shared staging directory, shared paths, ports).

## Wanted

- Find the cause. Reproduce it: run the full `ertangle-daemon` unit tests repeatedly (the failure appeared only with the other tests running), and stress the transfer path on its own (several concurrent transfers on one link, small windows, a slow reader, a link drop and resume mid-transfer).
- If it is the transport or the transfer code: fix it and add a deterministic regression test. Candidates to check: chunk order when a request stream is reused (`Requests::take` / `put_back`), a stream handed back while the peer still has bytes queued, resume after a link drop re-sending a chunk, blob framing across a record boundary, the receive budget.
- If it is test interference: isolate the test (its own directories and names) and say exactly what was shared.
- If it cannot be reproduced: say what was tried and how often, and add assertions or logging that will identify the failing chunk and stream next time (expected and actual hash, sequence number, stream id, byte offset).
