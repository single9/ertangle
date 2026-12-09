# T145 — Synchronize bilingual documentation and changelog for T138–T144

Priority: P3 / Scope: `README.md`, `README.zh-TW.md`, `docs/TUI-GUIDE.md`, `docs/TUI-GUIDE.zh-TW.md`, `docs/CONFIG.md`, `docs/CONFIG.zh-TW.md`, `docs/CLI.md`, `docs/CLI.zh-TW.md`, `docs/DESIGN.md`, `docs/VERIFICATION.md`, `CHANGELOG.md` / Depends on: T138, T139, T140, T141, T142, T143, T144

Status: ready-for-agent

## Problem

T138–T144 introduce user-facing changes across configuration (`[remotes.<name>]`), TUI navigation and commands (`:remotes`, `:login`, `:shell` / `:interactive`, host-grouped sidebar, cross-project and cross-host `w` jump), protocol/adapter behavior (OpenCode `OPENCODE_CONFIG_CONTENT` MCP injection, `Request::RefreshAuth`, strict `HostRouter` error handling), and CLI collaboration fallback guidance.

Without a dedicated documentation-sync ticket after implementation lands, bilingual user guides (`*.md` and `*.zh-TW.md`), architecture docs (`docs/DESIGN.md`), manual verification checklists (`docs/VERIFICATION.md`), and `CHANGELOG.md` will drift out of sync with the actual behavior.

## Evidence

- Bilingual user docs maintained in parallel: `README.md` / `README.zh-TW.md`, `docs/TUI-GUIDE.md` / `docs/TUI-GUIDE.zh-TW.md`, `docs/CONFIG.md` / `docs/CONFIG.zh-TW.md`, `docs/CLI.md` / `docs/CLI.zh-TW.md`.
- Architecture & verification docs: `docs/DESIGN.md`, `docs/VERIFICATION.md`, `CHANGELOG.md`.
- Traditional Chinese docs must strictly follow `AGENTS.md` and `.agents/skills/taiwanese-tech-writing/SKILL.md` (half-width parentheses with leading space, Taiwanese software terminology, proper spacing).

## Analysis / decisions

- Keep this as a final consolidation ticket depending on T138–T144 so all bilingual guides, design docs, verification steps, and changelog entries reflect the exact shipped flags, keybindings, and config keys.
- Individual feature tickets may still update their immediate config/i18n strings; T145 ensures complete cross-document consistency and zh-TW/en parity.

## Implementation

1. Update `docs/CONFIG.md` and `docs/CONFIG.zh-TW.md`: document `[remotes.<name>].default_cwd` and `[remotes.<name>].auto_connect` (defaults, semantics, and example).
2. Update `docs/TUI-GUIDE.md` and `docs/TUI-GUIDE.zh-TW.md`: document the host-grouped collapsible sidebar (selectable headers, folding, spawning on empty hosts, `scope_here` local-only behavior), `:remotes` panel, cross-project/cross-host `w` jump, and `:login <agent>` / `:shell` / `:interactive [cmd]` (including `--remote` guard).
3. Update `docs/CLI.md` and `docs/CLI.zh-TW.md`: document the CLI collaboration fallback workflow (`ERTANGLE_SESSION` / `ERTANGLE_SOCKET` inherited by PTY and non-MCP sessions).
4. Update `docs/DESIGN.md`: document OpenCode `OPENCODE_CONFIG_CONTENT` MCP injection, strict `HostRouter` routing (no silent fallback), `Request::RefreshAuth`, and suspend-TUI passthrough lifecycle.
5. Update `README.md`, `README.zh-TW.md`, `docs/VERIFICATION.md` (manual verification items for T138–T144), and `CHANGELOG.md`.
6. Review all `.zh-TW.md` updates against `AGENTS.md` Taiwanese Traditional Chinese guidelines (zero full-width parentheses, Taiwanese terms, spacing).

## Acceptance criteria

- Every new config key, TUI command, keybinding, and behavior shipped in T138–T144 is accurately documented in both English and Traditional Chinese (`zh-TW`).
- Zero full-width parentheses or mainland terminology in updated `.zh-TW.md` files.
- `make pre-commit` passes cleanly.
