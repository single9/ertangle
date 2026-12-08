# T133 — Role-scoped MCP `tools/list`, compact tool responses (`whoami`/`task_list`/`peers`), and `collab` prompt deduplication

Status: ready-for-agent
Priority: P1 / Scope: `ertangle-daemon` (`mcp.rs`, `collab.rs`), `.ertangle/instructions.md` / Depends on: —

## Problem

Token profiling of Claude Code and Antigravity sessions revealed three avoidable per-turn and per-call overheads inside `ertangle`'s MCP server and collaboration prompt injection:

1. **Bloated MCP tool responses**:
   - `ertangle_whoami` serializes the full `Session` struct via `serde_json::to_value(s)`, dumping 60+ `slash_commands`, `active_tools`, `bg_procs`, etc. — **6.2 KB average, up to 7.4 KB** every time a coordinator checks quota before spawning!
   - `ertangle_task_list` serializes every task's full multi-paragraph `detail` — up to **27.9 KB** in a single call.
   - `ertangle_peers` repeats `quota_used_percent`, `quota_reached`, `auth_state`, and empty `channels` on every peer entry and has no default limit when `include_ended = true` — up to **28.9–34.8 KB**.
2. **Unfiltered MCP `tools/list` (21 tools sent to every session on every turn)**:
   - `mcp.rs:83` returns all 21 `ertangle_*` tool definitions regardless of session role or agent kind.
   - Workers receive coordinator-only tools (`ertangle_spawn`, `ertangle_merge`, `ertangle_diff`, `ertangle_task_delete`) and reviewer-only tools (`ertangle_review_submit`).
   - Non-Claude agents (Antigravity, OpenCode, Codex, Copilot) receive Claude's internal `--permission-prompt-tool` (`ertangle_approve`).
3. **Duplicated collaboration prompt injection**:
   - When `[collab] inject_skill = true`, `collab.rs` appends the full `ertangle-ade` `SKILL.md` body *on top of* `collab_instructions_with` + `TOKEN_HINTS`, duplicating the message protocol, zero-pleasantries policy, quota rules, and coordinator/worker workflows (~2k–2.5k tokens per session).
   - In the `ertangle` repo itself, `.ertangle/instructions.md` (1.6 KB) duplicates the Taiwanese terminology rules already present in `AGENTS.md`.

## Evidence

- `crates/ertangle-daemon/src/mcp.rs:83, 173-700`: `tools/list` calls static `tool_definitions()` with all 21 tools.
- `crates/ertangle-daemon/src/mcp.rs:839-874`: `whoami_payload` calls `serde_json::to_value(s)?` directly.
- `crates/ertangle-daemon/src/mcp.rs:876-968`: `handle_ertangle_peers` duplicates per-agent quota/auth fields on every peer and has no `limit` for ended sessions.
- `crates/ertangle-daemon/src/mcp.rs:1900-1950`: `task_list_json` calls `serde_json::to_value(t)` with full `detail`.
- `crates/ertangle-daemon/src/collab.rs:25-126, 200-219`: concatenates `collab_instructions_with` + `TOKEN_HINTS` + `skill_body()`.
- `.ertangle/instructions.md`: 1,608 bytes duplicating `AGENTS.md` Taiwanese writing rules.

## Analysis / decisions

1. **Role- and agent-scoped `tools/list` (`mcp.rs`)**:
   - Resolve the calling `session` via `Request::StateSummary` (caching or falling back to full list if daemon unreachable / `"human"`).
   - Filter rules:
     - `ertangle_approve`: **only** include when `kind == AgentKind::ClaudeCode` (or session unresolved). Never expose to Antigravity / OpenCode / Codex / Copilot.
     - `ertangle_review_submit`: **only** include when `role == Role::Reviewer` (or session unresolved).
     - When `role == Role::Worker`: exclude `ertangle_spawn`, `ertangle_merge`, `ertangle_diff`, `ertangle_task_delete`, `ertangle_review_submit`.
     - When `role == Role::Reviewer`: include only read/communication/review tools (`ertangle_whoami`, `ertangle_peers`, `ertangle_diff`, `ertangle_review_submit`, `ertangle_task_list`, `ertangle_inbox`, `ertangle_send`, `ertangle_status`, `ertangle_shell_history`, plus `ertangle_approve` if Claude).
   - Note: `call_tool_with` keeps supporting all tools (so explicit calls or tests never break unexpectedly); only `tools/list` schema exposure is narrowed to save per-turn prompt tokens!
2. **Compact `ertangle_whoami` (`mcp.rs:839-874`)**:
   - Build a focused JSON object instead of dumping the full `Session` struct:
     - Keep: `id`, `label`, `kind`, `role`, `model`, `effort`, `cwd`, `branch`, `parent`, `status`, `status_note`, `context`, `cost`, `budget_usd`, `over_budget`, `channels`, `quotas`, `auth` (compact: omit `checked_ms` and redundant `detail` when `state == "ready"`).
     - Drop: `slash_commands`, `active_tools`, `bg_procs`, `native_id`, `transport`, `created_ms`, `ended_ms`, `tool_calls`, `repo_root`, `handed_off_to`.
   - Shrinks payload from ~7.4 KB to <600 B (**-92%**).
3. **Compact `ertangle_task_list` (`mcp.rs:329-345, 1900-1950`)**:
   - Add optional boolean arg `include_detail` (default `false`).
   - When `include_detail == false`, omit `detail` (or include a single-line preview capped at 120 UTF-8 bytes as `detail_preview` when non-empty) and omit empty `depends_on`/`waiting_on` arrays.
   - Shrinks payload from up to 28 KB down to ~1–2 KB.
4. **Compact `ertangle_peers` (`mcp.rs:185-205, 876-968`)**:
   - Omit null/empty optional fields (`branch`, `parent`, `status_note`, `unavailable_reason`, empty `channels`) from each peer object.
   - Move `quotas` / `auth` summary to top-level `agent_quotas` (once per agent kind instead of repeated on every peer), keeping `unavailable_reason` only when non-null.
   - Add optional `limit` parameter (default `20` when `include_ended == true`, unlimited for live peers), returning newest-first ended sessions plus `"truncated": true` when capped.
   - Preserve backwards compatibility for fields checked by existing tests (`id`, `label`, `kind`, `role`, `status`, `cwd`, `self`, `peers`, `active_projects`, `quota_reached` / `unavailable_reason` — verify existing tests in `mcp.rs` and `tests.rs` before dropping any asserted field!).
5. **Deduplicate `collab.rs` when `inject_skill = true` + trim `.ertangle/instructions.md`**:
   - When `cfg.collab.inject_skill == Some(true)`, skip the duplicated sections in `collab_instructions_with` (or append only the non-overlapping tool-reference delta instead of repeating message protocol / zero-pleasantries / coordinator & worker workflows verbatim).
   - Trim `.ertangle/instructions.md` in this repo to a 2-line pointer to `AGENTS.md` and `.agents/skills/taiwanese-tech-writing/SKILL.md` (since `AGENTS.md` is already auto-loaded by agents).

## Implementation

1. **`crates/ertangle-daemon/src/mcp.rs`**:
   - Add `tool_definitions_for(role: Option<Role>, kind: Option<AgentKind>) -> Vec<Value>` and call it from `tools/list` after resolving session metadata.
   - Refactor `whoami_payload` to emit the compact schema (no `slash_commands`, `active_tools`, `bg_procs`).
   - Update `task_list_json` and `ertangle_task_list` schema to support `include_detail` (default `false`) with 120-byte `detail_preview`.
   - Compact `handle_ertangle_peers` (omit null/empty noise, add `limit` for `include_ended`, avoid duplicating quota objects across 50 ended sessions while keeping test-asserted fields valid).
   - Add unit tests for role/kind filtering, compact `whoami`, `task_list` `include_detail=false|true`, and `peers` `limit`.
2. **`crates/ertangle-daemon/src/collab.rs`**:
   - When `inject_skill == Some(true)`, emit a compact session identity + worktree + delegation header instead of duplicating the full `general_rules` / workflow paragraphs already in `skill_body()`, keeping unit tests green and adding a size-reduction regression test.
3. **`.ertangle/instructions.md`**:
   - Replace the duplicated 1.6 KB Taiwanese rules copy with a concise 2-line reminder referencing `AGENTS.md` and `.agents/skills/taiwanese-tech-writing/SKILL.md`.

## Acceptance criteria

1. `tools/list` omits `ertangle_approve` for non-Claude sessions, omits `ertangle_review_submit` for non-reviewers, and omits coordinator-only tools (`ertangle_spawn`, `ertangle_merge`, `ertangle_diff`, `ertangle_task_delete`) for workers.
2. `ertangle_whoami` omits `slash_commands`, `active_tools`, and `bg_procs` and stays under 1 KB for typical sessions.
3. `ertangle_task_list` omits full `detail` by default (returning `detail_preview` <= 120B) and returns full `detail` when `include_detail: true`.
4. `ertangle_peers` caps ended sessions when `include_ended: true` (default `limit: 20`) and omits redundant null/empty fields.
5. `collab::for_session` with `inject_skill = true` does not duplicate `general_rules` / message protocol verbatim.
6. `make pre-commit` and `cargo test --workspace` pass.
