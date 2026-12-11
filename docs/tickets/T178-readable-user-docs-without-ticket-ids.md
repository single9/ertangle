# T178: Make the user docs readable and drop ticket ids from them

Status: ready-for-agent

Priority: P2 / Scope: `README{,.zh-TW}.md`, `docs/CLI{,.zh-TW}.md`, `docs/TUI-GUIDE{,.zh-TW}.md`, `docs/CONFIG{,.zh-TW}.md`, `docs/DESIGN.md`, `AGENTS.md` / Depends on: none

## Problem

User-facing docs have accumulated ticket ids ("配對 (T162)", "### 傳輸加密 (T163)") and implementation history ("T163 之前配對的主機…"). The cross-host section of `docs/CONFIG{,.zh-TW}.md` is a wall of long bullets mixing protocol internals (`XferStart`, `NNpsk0`, IKpsk2, audit op names) with what a user actually needs to do. The zh-TW file (311 lines) and the English file (265 lines) have drifted apart.

## Decisions

1. **No ticket ids in user docs.** Remove every `Txxx` reference from README, CLI, TUI-GUIDE and CONFIG (both languages). Ticket ids stay in CHANGELOG, `docs/tickets/`, `docs/DESIGN.md`, `docs/VERIFICATION.md`, `docs/ROADMAP.md` and code comments.
2. **No implementation history in user docs.** Drop "before T163…"/"older daemons…" style notes unless the user must act on them; if so, phrase as current behaviour ("Hosts paired with an older version pin their key on first encrypted connection").
3. **Rewrite the CONFIG cross-host section task-first**, in this order, each subsection starting with how to do it (command / TUI key), then a small table of the config keys (key, default, meaning), then caveats:
   - 配對主機 (pairing code, full control on/off)
   - 手機 / Web 配對 (`:web qr`, `r` refresh, `ertangle web devices|revoke`, `[web].accept_master_token`)
   - 傳輸加密 (`[remote].require_encryption`, what "pinned key" means for the user, re-pair when a host's key changes)
   - 遠端 spawn 與權限 (`allow_spawn`, `max_spawn_permission`, allow_projects, project_map)
   - 訊息、檔案傳輸與合併 (addressing `project@host`, transfer limits)
   - 管理與撤銷 (`:remotes` 連入分頁, `ertangle xhost peer …`)
   Protocol internals (Noise patterns, preamble, NNpsk0/IKpsk2 choice, audit op names, frame names like `XferStart`) move to `docs/DESIGN.md` if not already there.
4. **Keep zh-TW and English in sync**: same headings, same order, same tables. zh-TW follows AGENTS.md writing rules.
5. Skim the rest of CONFIG/README/CLI/TUI-GUIDE for the same problems (long run-on bullets, internals) and tighten where cheap; do not restructure sections unrelated to cross-host beyond removing ticket ids.
6. Add a rule to `AGENTS.md` (Traditional Chinese / docs section or a new "User docs" bullet): user-facing docs must not cite ticket ids or implementation history; those belong in CHANGELOG, tickets and DESIGN.md.
7. Do not change behaviour or code. Every command, key and default you document must match the code (check `src/main.rs`, `crates/ertangle-daemon/src/config.rs`).

## Acceptance criteria

- `grep -nE '\bT[0-9]{2,3}\b' README*.md docs/CLI*.md docs/TUI-GUIDE*.md docs/CONFIG*.md` prints nothing.
- CONFIG zh-TW and English have matching section structure.
- AGENTS.md rule added; `make pre-commit` passes.
