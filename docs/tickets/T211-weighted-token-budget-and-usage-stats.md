# T211: Cache-aware token budget (`session_tokens`) and `ertangle stats` usage summary

Status: needs-triage

Priority: P3 / Scope: daemon, cli, tui / Depends on: T208

## Problem

1. The per-session token budget (`[limits] session_tokens` / `[roles.<role>] session_tokens`, e.g. 12M) currently counts `input_tokens + output_tokens` with equal weight regardless of whether input tokens were served from prompt cache. Healthy long-running workers with high cache hit rates can be halted prematurely (e.g. `ses_525019ed` hit `session_over_budget` at 12.11M during a single turn).
2. Inspecting token consumption, cache hit rates, idle-gap cache write spikes, and per-agent/role spend currently requires writing ad-hoc scripts against `~/.local/state/ertangle/events.jsonl`.

## Evidence

- `~/.local/state/ertangle/events.jsonl`: `ses_525019ed` (`antigravity`, `gemini-4-hydrogen` worker) triggered `session_over_budget` at `spent = 12110431.0`, `limit = 12000000.0` while still inside its first prompt turn via `usage_update` context fallback accumulation (`crates/ertangle-adapter/src/acp.rs:649-665`).
- `crates/ertangle-core/src/lib.rs:273-278`: `Cost` tracks `input_tokens`, `output_tokens`, `cache_write_tokens`, and `cache_read_tokens`, but budget checks do not weight cached reads differently.

## Analysis / decisions

- **Cache-aware effective tokens**: Once T208 populates `cache_read_tokens` and `cache_write_tokens` across adapters, compute an effective token count for budget checks (e.g. `uncached_input + cache_write_tokens + cache_read_tokens / 10 + output_tokens`, or make weighting configurable) so cache-friendly sessions are not penalized identically to uncached loops.
- **Usage summary (`ertangle stats`)**: Read `~/.local/state/ertangle/events.jsonl` (and optionally rotated logs) to print a concise table grouped by agent / role / model showing sessions, input, cache read, cache write, cache hit %, output, and USD, plus top sessions and idle-expiry cache writes.
- **Not confirmed**: Exact weight factor for `cache_read_tokens` (0.1x matches Anthropic's read discount; Gemini/OpenAI discounts vary between 0.1x and 0.5x) and whether ACP `usage_update` fallback should still count at 1.0x until explicit usage arrives.

## Implementation

- Add a helper on `Cost` (e.g. `effective_tokens()`) in `crates/ertangle-core/src/lib.rs` and wire it into the daemon's `session_tokens` budget check (keeping raw `input_tokens` / `output_tokens` unchanged for display and backward compatibility).
- Add `ertangle stats [--since <duration>] [--by agent|role|session]` CLI subcommand reading the event log and printing the summary table (with `--json` support).

## Acceptance criteria

- Unit tests cover `Cost::effective_tokens()` (zero cache, high cache hit, overflow safety) and daemon `over_budget` triggering with cache-heavy vs uncached usage.
- Unit tests cover `ertangle stats` aggregation over fixture event logs.
- `docs/CLI*` and `docs/CONFIG*` updated in both English and zh-TW.
- `make pre-commit` and `ertangle check` pass.
