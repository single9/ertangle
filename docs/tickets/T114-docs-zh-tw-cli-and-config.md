# T114: Add Traditional Chinese translations for `docs/CLI.md` and `docs/CONFIG.md`

Status: ready-for-agent

Priority: P3 | Scope: `docs/`, `README.zh-TW.md` | Depends on: none

## Problem

`README.zh-TW.md` has a "完整文件" (Full Documentation) section that links readers to five documentation files. While `docs/DESIGN.md`, `docs/VERIFICATION.md`, and `docs/MAINTAINING.md` are already written in Traditional Chinese, `docs/CLI.md` and `docs/CONFIG.md` exist only in English. Traditional Chinese readers clicking those links from `README.zh-TW.md` land on English-only reference pages.

## Evidence

- `README.zh-TW.md:113`: links to `docs/CLI.md` for launch commands and protocol details.
- `README.zh-TW.md:135-140`: `## 完整文件` links to `docs/CLI.md` and `docs/CONFIG.md` (both English-only), alongside `docs/DESIGN.md`, `docs/VERIFICATION.md`, and `docs/MAINTAINING.md` (all Traditional Chinese).
- `docs/CLI.md` (118 lines): English-only reference for supported agents, native protocols, CLI commands, 16 MCP tools, and polyglot efficiency tools.
- `docs/CONFIG.md` (127 lines): English-only reference for `config.toml`, `policy.toml`, environment variables, remote/Tailscale multi-host setup, and mobile Web PWA.
- `.agents/skills/taiwanese-tech-writing/SKILL.md`: defines mandatory Traditional Chinese (Taiwan, `zh-TW`) terminology, half-width parentheses, and Pangu spacing rules.

## Analysis / decisions

- Follow the same naming and language-switcher pattern already established by `README.md` / `README.zh-TW.md`:
  - Create `docs/CLI.zh-TW.md` as the Traditional Chinese counterpart of `docs/CLI.md`.
  - Create `docs/CONFIG.zh-TW.md` as the Traditional Chinese counterpart of `docs/CONFIG.md`.
- Add bidirectional language-switcher links (`[English](CLI.md) | [繁體中文](CLI.zh-TW.md)` and `[English](CONFIG.md) | [繁體中文](CONFIG.zh-TW.md)`) at the top of both the English and Traditional Chinese files.
- Keep `docs/DESIGN.md`, `docs/VERIFICATION.md`, and `docs/MAINTAINING.md` as-is (they are already in Traditional Chinese).
- Strictly follow `.agents/skills/taiwanese-tech-writing/SKILL.md`:
  - Half-width parentheses `(` and `)` only (zero full-width `（` / `）`), with a space before `(` when adjacent to Chinese characters.
  - Standard Taiwanese software engineering terminology (e.g., 伺服器、終端機、記憶體、快取、處理程序、執行緒、非同步、程式碼、專案、建立、執行、預設、透過、支援、相依性、介面、資料、字串、佇列、快速鍵、剪貼簿、游標、視窗、選取、登入、儲存、審查、訊息、連結、執行檔).
  - Pangu spacing between Chinese characters and Latin letters, numbers, or inline code.
- **Unconfirmed**: Whether the user also wants English translations of `docs/DESIGN.md` / `docs/MAINTAINING.md` in the future; out of scope for this ticket (focus strictly on missing Traditional Chinese docs).

## Implementation

1. Translate `docs/CLI.md` into `docs/CLI.zh-TW.md`, preserving all command tables, MCP tool tables, flags, code blocks, and links, while applying Taiwanese tech writing conventions.
2. Translate `docs/CONFIG.md` into `docs/CONFIG.zh-TW.md`, preserving all TOML examples, environment variable tables, and security/remote/Web PWA sections, while applying Taiwanese tech writing conventions.
3. Add `[English](...) | [繁體中文](...)` header links to `docs/CLI.md`, `docs/CLI.zh-TW.md`, `docs/CONFIG.md`, and `docs/CONFIG.zh-TW.md`.
4. Update `README.zh-TW.md` (`:113`, `:138`, `:139`) to point to `docs/CLI.zh-TW.md` and `docs/CONFIG.zh-TW.md`.
5. Run a quick automated check for forbidden full-width parentheses (`（`/`）`) and mainland terms across the new `.zh-TW.md` files.

## Acceptance criteria

- `docs/CLI.zh-TW.md` and `docs/CONFIG.zh-TW.md` exist and stay structurally and factually aligned with `docs/CLI.md` and `docs/CONFIG.md`.
- `README.zh-TW.md` links to `docs/CLI.zh-TW.md` and `docs/CONFIG.zh-TW.md` under `## 完整文件` and inline references.
- Both English and Traditional Chinese versions of `CLI` and `CONFIG` cross-link to each other at the top of each document.
- Zero full-width parentheses (`（`/`）`) and full compliance with `.agents/skills/taiwanese-tech-writing/SKILL.md`.
