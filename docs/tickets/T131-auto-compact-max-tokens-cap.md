# T131 — Add absolute `max_tokens` cap to `auto_compact` for 1M-context models

Priority: P1 / Scope: `ertangle-daemon` (`config.rs`, `compact.rs`), `ertangle-tui` (`settings.rs`), `locales/` / Depends on: —

## Problem

Cross-project token usage analysis (2026-11-28 to 2026-12-08, 1,097.6M combined input tokens across Claude Code and Antigravity) showed that `auto_compact` almost never triggers on modern 1M-window models:

- Both Claude 5.5 (`claude-opus-5-5` / `claude-sonnet-5-5`) and Antigravity Gemini 4 (`gemini-4-neon` / `gemini-4-hydrogen`) report a context window of `1,048,576` tokens.
- With `[auto_compact] threshold_percent = 60` (or default `80`), `auto_compact` does not fire until **629,145** (or **838,860**) tokens.
- Across 7,899 turns in the last 10 days, **3,514 turns (44.5%) ran above 120k context** and **1,639 turns (20.7%) ran above 200k context** (peaking at 413k–610k), while fewer than 10 auto-compactions occurred across 156 sessions.
- Because cached-input cost scales quadratically with conversation length and long-context pricing/degradation begins around 200k tokens, leaving sessions uncompacted at 200k–600k is the single largest avoidable token burn (also amplifying >5m prompt-cache TTL expiry rewrites and accumulated image reads).

## Evidence

- `crates/ertangle-daemon/src/compact.rs:9-30` (`should_compact`): only checks `ctx.used.saturating_mul(100) >= window.saturating_mul(u64::from(cfg.threshold_percent()))`.
- `crates/ertangle-daemon/src/config.rs:540-564` (`AutoCompactCfg`): only has `enabled: Option<bool>` and `threshold_percent: Option<u8>` (no absolute token cap).
- `crates/ertangle-daemon/src/config.rs:957-962`: merges `auto_compact` fields from local config.
- `crates/ertangle-tui/src/settings.rs:356-357, 688-689, 730-731, 904-917, 978-981`: exposes `AutoCompact` and `AutoCompactThreshold` in the TUI settings panel.

## Analysis / decisions

- Add an optional absolute ceiling `max_tokens: Option<u64>` to `[auto_compact]` with a sensible default constant `AUTO_COMPACT_DEFAULT_MAX_TOKENS: u64 = 150_000`.
- Effective trigger threshold when `window` is known:
  - Compute `pct_threshold = window.saturating_mul(u64::from(cfg.threshold_percent())) / 100`.
  - If `cfg.max_tokens()` is `Some(cap)` (i.e., configured value `> 0`, or omitted -> default `150_000`), effective threshold is `pct_threshold.min(cap)` (clamped to a minimum floor like `20_000` so misconfigured tiny values do not compact every turn).
  - Setting `max_tokens = 0` explicitly disables the absolute cap and restores pure percentage-only behavior.
- If `ctx.window` is `None` (some adapters may omit window size) and `max_tokens` is `Some(cap)`, `ctx.used >= cap` should still trigger compaction!
- Keep `auto_compact` config mergeable in `Config::merge` (`config.rs:957+`).
- Expose `AutoCompactMaxTokens` in `ertangle-tui/src/settings.rs` right after `AutoCompactThreshold` (displaying `0` / `off` or the integer token count, editable as an integer, and updating `locales/ertangle.pot` & `locales/en.po` if new `tr!()` strings are introduced).
- Not confirmed: whether Antigravity ACP always lists `"compact"` in `slash_commands` — our live snapshot confirmed `slash_commands` includes `"compact"` for Antigravity, OpenCode, and Claude Code, so `should_compact` applies cleanly to all three.

## Implementation

1. **`crates/ertangle-daemon/src/config.rs`**:
   - Add `pub const AUTO_COMPACT_DEFAULT_MAX_TOKENS: u64 = 150_000;` and `pub const AUTO_COMPACT_MIN_MAX_TOKENS: u64 = 20_000;`.
   - Add `pub max_tokens: Option<u64>` to `AutoCompactCfg`.
   - Add `pub fn max_tokens(&self) -> Option<u64>`: returns `None` when `self.max_tokens == Some(0)`; otherwise returns `Some(self.max_tokens.unwrap_or(AUTO_COMPACT_DEFAULT_MAX_TOKENS).max(AUTO_COMPACT_MIN_MAX_TOKENS))`.
   - Merge `local.auto_compact.max_tokens` in `Config::merge`.
2. **`crates/ertangle-daemon/src/compact.rs`**:
   - Update `should_compact` so it triggers when:
     - `pct_due`: `ctx.window.filter(|w| *w > 0)` exists and `ctx.used.saturating_mul(100) >= window.saturating_mul(u64::from(cfg.threshold_percent()))`, OR
     - `cap_due`: `cfg.max_tokens()` is `Some(cap)` and `ctx.used >= cap`.
   - Add unit tests covering: 1M window triggering at `150_000` (default cap) even though `threshold_percent` is 80%; 200k window triggering at 60% (`120_000`, smaller than cap); `max_tokens = Some(0)` disabling cap; `window = None` still triggering on `max_tokens`; small `max_tokens` clamped to `AUTO_COMPACT_MIN_MAX_TOKENS`.
3. **`crates/ertangle-tui/src/settings.rs` & `locales/`**:
   - Add `Item::AutoCompactMaxTokens` right below `Item::AutoCompactThreshold`, wired to `["auto_compact"]` key `"max_tokens"` (accepting `0` to disable, or integer tokens; empty input resets to default).
   - Sync i18n catalogs (`make i18n-extract`, fill `locales/en.po`, `make i18n-check`) and add TUI settings unit tests.

## Acceptance criteria

1. A session with `window = 1_048_576`, `threshold_percent = 60`, and default `max_tokens` triggers `should_compact` at `used = 150_000` (not `629_145`).
2. A session with `window = 200_000`, `threshold_percent = 60`, and default `max_tokens = 150_000` still triggers at `used = 120_000`.
3. Setting `[auto_compact] max_tokens = 0` disables the absolute cap and reverts to percentage-only behavior.
4. TUI settings panel displays and edits `auto_compact.max_tokens` cleanly.
5. `make pre-commit` and `cargo test --workspace` pass.

## Follow-up Adjustments

- `a421a0a`: Changed `AUTO_COMPACT_DEFAULT_MAX_TOKENS` from `150_000` to `0` (disabled / percentage-only by default) so long-running sessions are not compacted early unless opted in.
- `d767555`: Added `400,000` / `500,000` presets and freeform numeric input in TUI `:settings` (`Item::AutoCompactMaxTokens`).
