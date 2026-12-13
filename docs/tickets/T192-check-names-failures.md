# T192: `ertangle check` always names the failing tests

Status: ready-for-agent

Priority: P1 / Scope: cli check / Depends on: -

## Problem

When a test fails, `ertangle check` can end with `error: test failed, to rerun pass -p <crate> --lib` and unrelated output, without the name or message of the failing test (seen on 2026-12-13: an intermittent `ertangle-daemon` failure could not be identified from the output).

## Wanted

- On failure the summary lists every failing test (`crate::path::test_name`) and, per test, the first lines of its panic / error message (bounded, e.g. 6 lines each, 20 tests), ahead of anything else. Compile errors keep their current handling.
- The bound keeps the low-token property; say how many were omitted when truncated.
- Tests in `src/cmd/check.rs` with captured cargo output: one failure, several failures across crates, a failure whose message is an `Error: ...` line rather than a panic, and the truncation case.
