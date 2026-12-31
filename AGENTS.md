# Agent Guidelines for ertangle

## Git Commit Convention

All git commit messages **MUST** be written in **English** following standard Conventional Commits format (e.g. `feat(scope): description`, `fix(scope): description`, `refactor(scope): description`, `chore: description`, etc.). Do **NOT** write git commit messages in Chinese.

## Merging into `main`

Keep the history of `main` linear, with every commit kept for `git cliff`:

1. Rebase the branch onto `main`, run `ertangle check`, then `git merge --ff-only <branch>`. No merge commits, and no squash of a branch with several changes (it hides `feat` / `fix` commits from the version bump and the changelog).
2. Fold `wip` commits into the commit they belong to while rebasing.
3. Never rewrite commits that are already on `origin/main`. If a rebase is not practical (e.g. the branch is pushed and shared), ask the user before merging another way.

## Rust Code Standards (mandatory)

All Rust code in this repo **MUST** follow [docs/agents/rust-conventions.md](docs/agents/rust-conventions.md). Summary:

1. **No panicking unwrap/expect/indexing in production code**: enforced via `[workspace.lints]` in `Cargo.toml` and `clippy.toml` (`unsafe_code = "forbid"`, `unwrap_used`/`expect_used`/`panic`/`todo`/`unimplemented`/`unreachable`/`indexing_slicing`). Handle `Option` / `Result` with `?`, `match`, `if let`, `let-else`, `ok_or_else`, or safe defaults; don't silently discard `Result` with `let _ =` without a comment; use `.get()` instead of indexing/slicing and `checked_*`/`saturating_*` for overflow-prone integer math; never panic in `Drop`. Exceptions require `#[expect(clippy::<lint>, reason = "...")]` (never `#[allow]`). For poisoned `Mutex`, prefer `lock().unwrap_or_else(|e| e.into_inner())`.
2. **No `unsafe` (`unsafe_code = "forbid"`)**: prefer safe crates (e.g. `nix`) or refactor first. If FFI makes it unavoidable, document the case in `docs/agents/rust-conventions.md` first, keep the block minimal with a `// SAFETY:` comment explaining every invariant, and document the reason in the commit message.
3. **Clean Code**: small focused functions, meaningful names, early returns over deep nesting, minimal `clone()`, comments that explain why, Rustdoc on public APIs.
   - Before writing new code, reuse in this order: existing code in this repo, `std`, an installed crate. Never add a dependency for a few lines.
   - No abstraction, option or config nobody asked for. Name what you skipped in one line.
   - Bug fix: grep every caller first, then fix the root cause once in the shared code.
   - Mark a deliberate shortcut with `// shortcut: <limit>, <when to upgrade>`.
4. **Agent-facing text**: text injected into agent conversations (bus nudges, task / review / handoff briefs, merge-conflict prompts) is fixed English and not passed through `tr!()`; strings shared with humans (replies to requests) stay `tr!()` and are answered in English for agents.
5. **Tests**: every behavior change needs unit tests, including error paths; run `make pre-commit` and `cargo test -p <crate>` before committing.

## Inter-Agent Communication Protocol

All inter-agent messages sent via `ertangle send` / `ertangle_send` or `ertangle ask` / `ertangle_ask` **MUST** use a concise, structured **English** protocol to minimize token consumption and prevent unproductive turn wakeups:

1. **Structured Message Formats**:
   - Task completion: `TASK_DONE <task_id> <commit_or_short_summary>`
   - Task blocked: `TASK_BLOCKED <task_id> <reason>`
   - Question / query: `QUERY: <concise_question>`
   - Direct answer: `ANSWER: <direct_answer>`
   - Optional acknowledgment (omit unless required): `ACK`

2. **Zero Pleasantries Policy & Terminal State**:
   - Strictly forbid pleasantries, courtesy ping-pong, and polite sign-offs (e.g. `"Thank you"`, `"You're welcome"`, `"Goodbye"`, `"辛苦了"`, `"合作愉快"`, `"祝一切順利"`).
   - Every message sent to another session wakes that agent for a full turn and re-injects its entire conversation context. Never reply merely to say thanks or goodbye.
   - **Terminal State**: Once a worker sends `TASK_DONE`, it **MUST** terminate its turn immediately. Once a coordinator receives `TASK_DONE`, `ACK`, or `ANSWER`, it should proceed directly without sending a courtesy reply, and without echoing or explaining this policy to the user (simply report what was read or done).

## Pre-commit Verification Checklist (Commit 前檢查清單)

Before committing changes or pushing to git, all agents and contributors **MUST** verify the following checks locally to ensure CI will not fail:

1. **Code formatting**: Run `cargo fmt` to automatically format all code (`cargo fmt --check` must pass).
2. **Clippy linter**: Run `cargo clippy --all-targets -- -D warnings` and fix all warnings.
3. **i18n catalog synchronization**:
   - If any user-facing strings or `tr!("...")` are added, modified, or removed:
     - Run `make i18n-extract` to update `locales/ertangle.pot` and `locales/en.po`.
     - Fill in the English translations in `locales/en.po` (no empty `msgstr` or fuzzy tags).
     - Verify with `make i18n-check`.
4. **Dependency advisories**: Run `cargo deny check advisories sources` (the same command as the CI `security` job, policy in `deny.toml`). `make pre-commit` and the commit hook run it through `scripts/deny-check.sh`, which skips with a warning when `cargo-deny` is not installed (`cargo install cargo-deny`).
5. **Automated commit hook**:
   - Run `make setup-hooks` to install a `commit-msg` hook (shared by all worktrees) from `scripts/pre-commit.sh`. Re-run it after the script changes.
   - On `main` and other regular branches it enforces formatting, clippy, i18n and dependency advisory checks on every `git commit`.
   - On worker worktree branches (`ertangle/ses_*` or under `.ertangle/wt/`) it only checks the formatting of staged Rust files, and skips even that when the subject starts with `wip` / `WIP`. Set `ERTANGLE_FULL_HOOK=1` to force the full checks.
   - Because the worker hook is light, the full gate is at merge time (the coordinator's `ertangle check` / task `verify_cmd`, and CI). Workers **MUST** still run `make pre-commit` before reporting a task done.
   - Verify tests with `ertangle check` rather than raw `cargo test`: concurrent checks sharing one cargo target dir are queued, which avoids spurious doctest `E0463 can't find crate` failures.
6. **One-command verification**:
   - Run `make pre-commit` to automatically format code, check clippy warnings, verify i18n catalogs and check dependency advisories in a single step.

## After Every Push (Push 後檢查 CI)

A push is not done until CI is green. After every `git push`, agents **MUST**:

1. Wait for the `ci` run of the pushed commit and read its result: `gh run list -w ci -L 1`, then `gh run watch <run id> --exit-status`.
2. Report the result per job. Local checks do not cover every job: the macOS check runs only in CI, and `security` (cargo-deny) is skipped locally when `cargo-deny` is not installed.
3. On failure, read the log (`gh run view <run id> --log-failed`), fix the cause and verify it locally with the same command CI runs (e.g. `cargo deny check advisories sources`). Do not silence a check to make it pass.
4. Pushing the fix still needs the user's approval, like any push.

## Traditional Chinese Documentation & Copywriting Rules (台灣繁體中文規範)

Whenever generating, modifying, or reviewing documentation, comments, or user-facing text in **Traditional Chinese (zh-TW)**, you **MUST** strictly adhere to the following rules (detailed in `.agents/skills/taiwanese-tech-writing/SKILL.md`):

1. **No Full-Width Parentheses**:
   - Always use half-width parentheses `(` and `)`.
   - **Never** use full-width parentheses `（` and `）`.
   - Maintain a space before the opening parenthesis when adjacent to Chinese characters, e.g. `終端機原生 (Terminal-native)`.

2. **Strict Taiwanese Terminology (台灣慣用軟體工程用語)**:
   - Use standard Taiwanese terms; avoid mainland Chinese technical terms:
     - 伺服器 (not 服務器 / 服務端)
     - 程式碼 (not 代碼 / 源碼)
     - 專案 (not 項目)
     - 終端機 (not 終端)
     - 記憶體 (not 內存)
     - 快取 (not 緩存)
     - 處理程序 / 行程 (not 進程)
     - 執行緒 (not 線程)
     - 非同步 (not 異步)
     - 建立 (not 創建)
     - 執行 (not 運行)
     - 預設 (not 默認)
     - 透過 (not 通過)
     - 支援 (not 支持)
     - 相依性 (not 依賴)
     - 介面 (not 接口)
     - 函式庫 / 模組 (not 庫 / 模塊)
     - 資料 / 資料庫 (not 數據 / 數據庫)
     - 陣列 (not 數組)
     - 字串 (not 字符串)
     - 佇列 (not 隊列)
     - 快速鍵 / 快捷鍵 (not 熱鍵 / 快捷方式)
     - 剪貼簿 (not 剪切板 / 剪貼板)
     - 游標 (not 光標)
     - 視窗 / 螢幕 (not 窗口 / 屏幕)
     - 拖曳 (not 拖拽)
     - 選取 (not 反白 / 選中)
     - 登入 (not 登錄)
     - 儲存 (not 保存)
     - 審查 / 審核 / 核准 (not 審批)
     - 訊息 / 資訊 (not 信息)
     - 連結 (not 連接)
     - 自動完成 (not 自動補全 / 自動補齊)
     - 二進位檔 / 執行檔 (not 二進制文件)

3. **Typography (中英混排與標點)**:
   - Add a half-width space between Chinese characters and English letters, numbers, or inline code blocks (盤古之白).
   - Use full-width commas `，` and periods `。` for Chinese sentences.
   - Use Chinese quotation marks 「」 and 『』 instead of ASCII quotes `""` for Chinese text.

## Settings Must Appear in the TUI (設定必須出現在 TUI)

Every config key a user may set (`crates/ertangle-daemon/src/config.rs`) **MUST** be viewable and editable in the TUI Settings screen (`crates/ertangle-tui/src/settings.rs`). No hidden settings.

1. A change that adds, renames or removes a config key **MUST** update the Settings screen in the same change, with its help text and i18n entries, and the `docs/CONFIG*` tables.
2. A key that is a list or a table (e.g. `blocked_models`, `symlink_paths`) still needs an editor. Reuse the list editor that the permission rules use.
3. Only values the program writes for itself are exempt (e.g. `tui.last_project`, `hosts.*.paired_at`, public keys, token paths).
4. When a prompt or an error is caused by a setting, its text names the setting, so the user can find it in Settings.

## User Docs (使用者文件)

User-facing docs (`README*`, `docs/CLI*`, `docs/TUI-GUIDE*`, `docs/CONFIG*`) **MUST NOT** cite ticket ids (`Txxx`) or implementation history ("since T163", "older daemons…"); those belong in `CHANGELOG.md`, `docs/tickets/` and `docs/DESIGN.md`. Describe current behaviour, task-first (how to do it, then settings, then caveats), and keep the zh-TW and English versions' headings and tables in sync. Protocol internals belong in `docs/DESIGN.md`.

## Release Checklist (發行前檢查)

Before tagging a release, agents **MUST** walk through the checklist in [docs/MAINTAINING.md](docs/MAINTAINING.md#release-checklist):

1. Code review everything since the previous tag (`git diff <previous tag>...HEAD`) against the tickets and the coding standards, with a code-review skill if available. Report the findings and let the user decide what to fix first; do not tag while a finding that wrongly approves operations, loses data or disables user settings is open.
2. Check `README.md` and `README.zh-TW.md` against every entry of this version in `CHANGELOG.md`: new features are described, removed features and commands are gone.
3. Check the user docs (`docs/CLI*`, `docs/TUI-GUIDE*`, `docs/CONFIG*`) for removed commands, config keys and keys, and for hard-coded numbers such as the MCP tool count.
4. Never bump the major version without asking the user, even when `git cliff --bumped-version` computes one.
5. Publish to crates.io only after CI and the release workflow pass.

## Agent skills

### Issue tracker

Tickets are local markdown files, one per ticket, at `docs/tickets/TNN-<slug>.md` with an index table in `docs/tickets/README.md`. See `docs/agents/issue-tracker.md`.

### Triage labels

Default vocabulary (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`), recorded as a `Status:` line in each ticket. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `CONTEXT.md` and `docs/adr/` at the repo root (created lazily). See `docs/agents/domain.md`.
