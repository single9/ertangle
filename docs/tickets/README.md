# 改善計畫票

來源：2026-11-13 對 `main`(`9575aa7`)的一次程式碼檢視。每張票各自記錄問題、證據、分析邏輯、實作方式與驗收條件。

## 票一覽

| 票 | 標題 | 優先度 | 相依 |
| --- | --- | --- | --- |
| [T01](T01-daemon-restart-state.md) | daemon 重啟後還原狀態並維持 seq 連續 (已完成) | P0 | — |
| [T02](T02-merge-safety.md) | merge 前置檢查、衝突還原與 auto-commit 範圍 (已完成) | P0 | — |
| [T03](T03-gc-unmerged-work.md) | gc 不得刪除未合併的成果 (已完成) | P0 | — |
| [T04](T04-policy-engine-effective.md) | 讓權限規則引擎在所有政策下都生效 (已完成) | P1 | — |
| [T05](T05-remote-mode-security.md) | 遠端模式與本機 socket 的安全強化 (已完成) | P1 | — |
| [T06](T06-ci-and-integration-tests.md) | CI 與 adapter 整合測試 (已完成) | P1 | — |
| [T07](T07-daemon-concurrency.md) | daemon 併發：鎖內寫檔、無上限佇列、鎖中毒 (已完成) | P2 | T06 |
| [T08](T08-event-log-rotation.md) | event log 輪替與寫入錯誤回報 (已完成) | P2 | T01 |
| [T09](T09-split-large-modules.md) | 拆分 daemon 與 TUI 的大檔 (已完成) | P2 | T06 |
| [T10](T10-docs-and-makefile.md) | 文件與實作同步、Makefile 可攜性 (已完成) | P3 | — |
| [T11](T11-agent-config-and-model.md) | 設定檔與每個 agent 的 model／參數設定 (已完成) | P1 | — |
| [T12](T12-permission-settings.md) | 權限的設定、顯示與子 agent 上限 (已完成) | P1 | T11 |
| [T13](T13-tui-layout-modes.md) | TUI 版面模式：三欄／兩欄／上方 session 分頁 (已完成) | P2 | — (持久化需 T11) |
| [T14](T14-session-resume.md) | Session 接續：處理程序死掉或 daemon 重啟後接回原對話 (已完成；Codex 只驗到協定層，見 `docs/VERIFICATION.md`) | P1 | — |
| [T15](T15-notifications.md) | 回合結束、等待核准、額度用完時通知使用者 (已完成) | P1 | — |
| [T16](T16-transcript-search.md) | 在逐字稿與 diff 裡搜尋 (已完成) | P2 | — |
| [T17](T17-budget-limits.md) | 成本與子 agent 數量上限 (已完成；只用 mock 驗證，未用真實 agent 跑超限) | P1 | — (成本累計與 T14 有交互) |
| [T18](T18-task-board.md) | 任務板：相依性解鎖與獨立視圖 (已完成) | P2 | — |
| [T19](T19-daemon-prompt-queue.md) | 把 prompt 排隊移到 daemon (已完成；超限時保留佇列、調高上限後恢復) | P2 | — (與 T17 有交互) |
| [T20](T20-collab-instructions.md) | 把協作說明注入每個 agent (已完成) | P2 | — |
| [T21](T21-shell-completions.md) | Shell 自動完成 (已完成) | P3 | — (session 自動完成會用到 T14 的 `resume`) |
| [T22](T22-shared-worktree-remove.md) | 共用 worktree 的 session 在分支刪掉後無法移除 (已完成) | P2 | — |
| [T23](T23-surface-agent-errors.md) | agent 回合失敗時把錯誤原因顯示出來 (已完成；TUI 目視未做，見 `docs/VERIFICATION.md`) | P1 | — |
| [T24](T24-handoff-message-forwarding.md) | 交接後，發給舊 session 的訊息轉給接手的 session (已完成) | P2 | — |
| [T25](T25-unread-nudge-on-idle.md) | 收件者忙完後提醒未讀訊息；超限判斷看實際收件者 (已完成) | P2 | T24 |
| [T26](T26-runtime-model-effort.md) | 執行期切換 model／effort，並可從 TUI 寫入預設值 (已完成) | P1 | T11 |
| [T27](T27-i18n-english.md) | 多國語系：以 gettext `.po` 提供英文介面 (已完成) | P2 | — |
| [T28](T28-remote-tailscale-and-reconnect.md) | 遠端連線韌性與 Tailscale 整合：自動偵測 Tailscale 位址、Token 持久化與 TUI 自動斷線重連 (已完成) | P1 | T05 |
| [T29](T29-multi-host-tui.md) | TUI 多主機聚合視圖 (`[remotes]` 設定與跨機 Session 操控) (已完成) | P2 | T28 |
| [T30](T30-mobile-companion-web.md) | Web 版支援 (`--web` 零相依 HTTP/WebSocket 與內嵌 Mobile PWA + 終端機 QR Code) (已完成) | P2 | T28 |
| [T31](T31-role-selection-and-collab-scope.md) | TUI 支援指定 Role 與協作指引英文化分流 (已完成) | P2 | T20, T27 |
| [T32](T32-subagent-and-bg-process-visibility.md) | Subagent 與背景執行程式／長耗時指令的 TUI 即時可觀測性與處理程序群組控管 (已完成) | P1 | — |
| [T33](T33-claude-permission-forwarding-and-mcp-redaction.md) | Claude Code 逐項權限核准轉發與 MCP 回傳全面秘密遮罩 (已完成) | P1 | T04 |
| [T34](T34-conflict-resolution-and-review-loop.md) | 智慧合併衝突解決迴圈、合併前驗證與自動審查守門員 (已完成) | P2 | T02, T18 |
| [T35](T35-diff-file-tree-and-hunk-actions.md) | Diff 視圖檔案清單導覽、單檔摺疊與局部 Hunk 退回 (已完成) | P2 | — |
| [T36](T36-playbooks-and-session-export.md) | 多 Agent 團隊範本 (Playbooks) 與 Session 協作報告匯出 (`:export`) (已完成) | P3 | T11, T31 |
| [T37](T37-token-efficient-agent-communication.md) | 跨 Agent 極簡英文通訊協定與禁止客套往返迴圈 (已完成) | P2 | T20, T31 |
| [T38](T38-quota-aware-spawn-and-ade-skill.md) | 額度感知的 spawn、即時額度警告與可安裝的 termade-ade skill (已完成) | P2 | T20, T37 |
| [T39](T39-kill-pgid-misparse-logout.md) | `kill -SIG -<pgid>` 被誤解析成 `kill -1`，結束 session 時整個桌面被登出 (已完成) | P0 | T32 |
| [T40](T40-web-project-scope-and-overview.md) | Web 版專案範疇切換、QR Code 帶入專案與「總覽」分頁 (已完成) | P2 | T30, T32 |
| [T41](T41-tui-project-panel-and-grid.md) | TUI 右欄改為「Project」面板與中央四格群組檢視 (已完成) | P2 | T13, T32 |
| [T42](T42-tui-skill-toggle-and-command.md) | TUI 設定選單的 `inject_skill` 開關與 `:skill` 指令 (已完成) | P3 | T38 |
| [T43](T43-web-model-catalog.md) | Web 版模型清單過時，與 TUI 不一致 (已完成) | P2 | T30 |
| [T44](T44-web-list-models.md) | 網頁版透過 daemon 取得與 TUI 同源的 model 清單 (`list_models`) (已完成) | P2 | T43 |
| [T45](T45-tui-quota-popup.md) | `:quota` 改為額度浮層，列出已安裝 agent 並以 progress bar 呈現 (已完成) | P3 | — |
| [T46](T46-auto-resume-shared-target-quota-notice.md) | daemon 重啟自動接續、worktree 共用 cargo target、額度提早提醒 (已完成) | P2 | T01, T14, T38 |
| [T47](T47-agent-token-savings.md) | 降低 Agent 的 token 用量：長對話提醒、省 token 提示、注入內容瘦身 (已完成) | P2 | T38, T42 |
| [T49](T49-spawn-agent-kind-resolution.md) | Resolve the agent kind of a spawn from config and the parent instead of hard-coding opencode (已完成) | P2 | — |
| [T50](T50-handoff-identity-change.md) | Change a session's identity (role and parent) through a handoff (已完成) | P2 | T49 |
| [T51](T51-antigravity-quota.md) | Show the quota of Gemini (Antigravity) sessions (已完成) | P2 | — |
| [T52](T52-sast-security-hardening.md) | SAST 靜態安全分析修復 (WebSocket 長度上限、常數時間比對、Web 檔案存取隔離、DOM XSS 與暫存檔安全) (已完成) | P1 | — |
| [T53](T53-agent-scoped-quota-warn.md) | 額度警告 (`QUOTA_WARN` / `QUOTA_NOTICE`) 依 Agent 種類精準分發與明確化訊息語意 (已完成) | P2 | T38, T46 |
| [T54](T54-codex-model-list-pipe-deadlock.md) | 修復 Codex 模型清單因 stdout pipe 阻塞而空白 (已完成) | P1 | — |
| [T55](T55-rust-clean-code-conventions.md) | 建立 Rust 程式寫作慣例並減少 production unwrap 與 unsafe (已完成) | P2 | — |
| [T56](T56-selectable-merge-strategy.md) | 讓使用者選擇 worktree 合併策略 (merge / squash / rebase) (已完成) | P2 | — |
| [T57](T57-rename-to-ertangle.md) | 專案改名：termade → ertangle (ER=EPR) (已完成) | P1 | — |
| [T58](T58-resume-picker-scope-and-parent.md) | Scope tabs and parent context in the session resume picker (已完成) | P2 | — |
| [T59](T59-open-project-from-any-directory.md) | Open a project from any directory instead of starting ertangle inside it (已完成) | P2 | — |
| [T60](T60-english-first-convention.md) | Adopt English-first tickets and code comments (已完成) | P3 | — |
| [T61](T61-gemma-comment-translation.md) | Translate legacy code comments to English with gemma4:std (已完成) | P3 | T60 |
| [T62](T62-question-tool-support-for-all-agents.md) | Render interactive question tool calls for every agent (已完成) | P1 | — |
| [T63](T63-complete-question-tool-coverage.md) | Complete question tool coverage (web, Claude native, multi-question) (已完成) | P1 | T62 |
| [T64](T64-web-question-banner-visibility.md) | Show the web question banner outside tab views (已完成) | P1 | T63 |
| [T65](T65-web-question-card-usability.md) | Make the web pending-question card usable (已完成) | P1 | T64 |
| [T66](T66-tui-question-picker-usability.md) | Make the TUI question picker usable (已完成) | P1 | T63 |
| [T67](T67-tui-question-auto-open.md) | Auto-open the TUI question picker, docked above the input (已完成) | P1 | T66 |
| [T68](T68-web-image-attachments.md) | Send images with prompts from the web UI (已完成) | P2 | T65 |
| [T69](T69-daemon-restart.md) | Daemon restart that keeps sessions resumable (已完成) | P2 | — |
| [T70](T70-inbox-cursor-and-dead-assignee.md) | Persist inbox cursors; warn on dead task assignee (已完成) | P2 | — |
| [T71](T71-web-review-question-stale.md) | Web: question card stays in Review after answering (已完成) | P1 | — |
| [T72](T72-tui-picker-remote-resolve-and-editing.md) | TUI picker: close on remote answer, editable custom answer (已完成) | P1 | — |
| [T73](T73-session-cleanup.md) | Session cleanup: auto-archive merged workers, retention, prune (已完成) | P2 | — |
| [T79](T79-antigravity-quota-pools.md) | Antigravity multi-model quota false positive (已完成) | P1 | T51, T53 |
| [T74](T74-shell-exec-and-web-commands.md) | Shell command execution in session cwd + web command palette (已完成) | P2 | — |
| [T75](T75-thinking-display-without-emoji.md) | Emoji-free animated thinking display with folded preview (已完成) | P2 | — |
| [T76](T76-tui-session-flow-dashboard.md) | TUI session flow dashboard: live session status and message flow (已完成) | P3 | — |
| [T77](T77-flow-animated-node-graph.md) | Animated node graph for the Flow view (已完成) | P3 | T76 |
| [T78](T78-command-autocomplete-and-project-folder-picker.md) | Subcommand autocomplete, local folder picker for projects, Space P shortcut (已完成) | P2 | T59 |
| [T80](T80-dead-peer-message-delivery.md) | Prevent silent delivery to quota-exhausted peers (已完成) | P1 | T24 |
| [T81](T81-quota-reached-reset-stale.md) | Stale `Quota::reached` after rate-limit window resets (已完成) | P1 | — |
| [T82](T82-tui-right-pane-flow-graph.md) | Replace right-pane Bus display with live Agent/Session Flow graph (已完成) | P2 | T77 |
| [T83](T83-web-image-and-artifact-preview.md) | Web UI: Markdown image syntax and agent artifact file preview (已完成) | P1 | — |
| [T84](T84-tui-header-flow-tab-and-quota-filter.md) | TUI header: add `Flow (F)` tab and filter `3p-*` quota windows (已完成) | P2 | T79 |
| [T85](T85-tui-unified-sessions-and-adaptive-flow.md) | TUI: unified `Projects & Sessions` sidebar and adaptive 3-column Flow (已完成) | P2 | T82, T84 |
| [T86](T86-tui-layout-cycling-and-auto-sync.md) | TUI: sync layout cycling (`L` / `b` / `:layout`) with adaptive 3-column Flow (已完成) | P1 | T85 |
| [T87](T87-tui-sidebar-keyboard-navigation.md) | TUI: keyboard navigation and expand/switch for collapsed `Projects & Sessions` (已完成) | P1 | T85 |
| [T88](T88-tui-confirm-resume-on-stopped-prompt.md) | TUI: confirm before resuming and sending prompt to ended/stopped session (已完成) | P1 | — |
| [T89](T89-tui-split-flow-bus-and-orthogonal-links.md) | TUI: vertical split for Flow + Bus in right pane and orthogonal Flow graph links (已完成) | P2 | T82 |
| [T90](T90-sast-web-cors-ws-origin-and-artifact-scope.md) | SAST: restrict CORS, enforce WebSocket Origin check, and tighten artifact file scope (已完成) | P1 | T83 |
| [T91](T91-sast-exec-pgid-timeout-and-secrets-redaction.md) | SAST: kill process group on `handle_exec` timeout and expand `redact_secrets` (已完成) | P1 | T74 |
| [T92](T92-perf-web-markdown-cache-and-tui-flow-allocs.md) | Perf & safety: Web Markdown turn cache (`$` fix) and stack-allocated Flow elbows (已完成) | P2 | T89 |
| [T93](T93-version-display-with-commit-hash.md) | Include git commit hash in `ertangle` / `ert` version display (已完成) | P3 | — |
| [T94](T94-tui-macos-shortcuts-and-shift-enter-newline.md) | TUI input box: macOS Option/Cmd shortcuts and native `Shift+Enter` newline (已完成) | P1 | — |
| [T95](T95-web-styled-confirm-dialog.md) | Web UI: replace native `window.confirm` with a styled in-app confirm dialog (已完成) | P2 | — |
| [T96](T96-tui-no-session-prompt-offer-create-or-resume.md) | TUI: offer create-new / resume picker when a prompt is submitted with no session (已完成) | P2 | T88 |
| [T97](T97-antigravity-model-choices-completion.md) | TUI & Adapter: Antigravity model choices, command candidate completion, and live cache (已完成) | P2 | T26 |
| [T98](T98-scoped-diff-and-generated-file-folding.md) | Scoped `ertangle_diff` (`stat_only`, `paths`, `max_lines`) and auto-folding for giant lock/designer files (已完成) | P2 | T47 |
| [T99](T99-atomic-task-report-and-spawn-task-binding.md) | Atomic task completion reporting in `ertangle_task_update` and task-bound `ertangle_spawn` (已完成) | P2 | T18, T37, T47 |
| [T100](T100-polyglot-worktree-env-provisioning.md) | Polyglot worktree environment provisioning (Node/Vite `node_modules`, Python `.venv`, and .NET Core env) (已完成) | P2 | T46 |
| [T101](T101-polyglot-ertangle-check-verifier.md) | `ertangle check`: polyglot low-token build, lint, and test verifier (Rust, Node/Vite, .NET Core, Python) (已完成) | P2 | T47, T100 |
| [T102](T102-polyglot-outline-and-nonblocking-dev-server.md) | `ertangle outline` (polyglot code skeleton) and `ertangle dev` (non-blocking dev server manager) (已完成) | P2 | T32, T47, T100 |
| [T103](T103-godot-engine-polyglot-support.md) | Godot Engine polyglot support across worktree provisioning, scoped diff, `ertangle check`, and `ertangle outline` (已完成) | P2 | T98, T100, T101, T102 |
| [T104](T104-grid-view-interaction-and-cache.md) | Grid View interaction (`1`–`4` / mouse click), monitoring titles, and transcript cache (已完成) | P2 | T41 |
| [T105](T105-custom-worktree-symlinks.md) | Custom worktree `symlink_paths` and `.worktreeinclude` (已完成) | P2 | T100 |
| [T106](T106-tui-diff-open-in-editor.md) | Open Diff file at cursor line in `$EDITOR` (`e` key) (已完成) | P3 | T35 |
| [T107](T107-automated-merge-queue.md) | Automated Merge Queue with verification gate (`auto_merge_queue`) (已完成) | P2 | T56, T99, T101 |
| [T108](T108-coordinator-retention-resume-summary-and-rename.md) | Retain ended coordinators, show summary/recency in resume picker, and add `:rename` (已完成) | P2 | T58, T73 |
| [T109](T109-web-spawn-and-wire-enum-aliases.md) | Fix Web UI session spawn failure, optional initial prompt, role selector, and wire enum aliases (已完成) | P1 | T30 |
| [T110](T110-tui-sidebar-projects-sessions-redesign.md) | TUI: split left sidebar into `Projects` and `Sessions` panels and polish row density (已完成) | P2 | T85, T87 |
| [T111](T111-collab-delegation-setting-and-settings-scroll.md) | Configurable coordinator delegation (`[collab] delegation`) and tabbed Settings panel (已完成) | P2 | T11, T47 |
| [T112](T112-tui-compact-project-switcher-and-picker-mouse.md) | TUI compact project switcher and mouse-enabled project picker (已完成) | P2 | T110 |
| [T113](T113-copilot-cli-support.md) | Native GitHub Copilot CLI support via ACP (已完成) | P2 | T11, T14, T26, T109 |
| [T114](T114-copilot-quota-integration.md) | GitHub Copilot CLI quota integration via headless JSON-RPC (`account.getQuota`) (已完成) | P2 | T113 |
| [T114](T114-docs-zh-tw-cli-and-config.md) | Add Traditional Chinese translations for `docs/CLI.md`, `docs/CONFIG.md`, and `docs/TUI-GUIDE.md` (已完成) | P3 | — |
| [T115](T115-task-project-scope-spawn-rollback-and-delete.md) | Task `project_root` scoping, `ertangle_spawn` rollback, and `TaskDelete` (已完成) | P2 | T99 |
| [T116](T116-tui-task-scope-focused-bus-panel-and-task-cmd.md) | TUI task project scoping, focused `Bus / Tasks` panel, and `:task` command guard (已完成) | P2 | T115 |
| [T117](T117-task-lifecycle-on-session-end-handoff-and-cherry-gc.md) | Task lifecycle on session end/handoff, dead-session flags in `task_list`, and `git cherry` worktree GC (已完成) | P2 | T115 |
| [T118](T118-shell-exec-agent-visibility.md) | Shell exec agent visibility: bounded history ring buffer + MCP `ertangle_shell_history` and `!! <cmd>` prompt attachment (已完成) | P2 | T74, T91 |
| [T119](T119-auto-fold-long-messages.md) | 自動摺疊過長的訊息與 shell 輸出 (TUI 與 Web UI) (已完成) | P2 | T118 |
| [T120](T120-clipboard-image-cross-platform.md) | 跨平台 TUI 剪貼簿圖片貼上與 macOS `pbcopy` 支援 (已完成) | P2 | T52 |
| [T121](T121-native-subagent-visibility.md) | 在 `Space s p` 顯示 agent 原生 subagent (名稱正規化與非同步啟動狀態) (已完成) | P2 | — |
| [T122](T122-shell-history-review-fixes.md) | T118 審查修正：`!!` 附件遺失、淘汰執行中紀錄、先 redact 再截斷 (已完成) | P1 | T118 |
| [T123](T123-fold-clipboard-review-fixes.md) | T119 / T120 審查修正：摺疊判斷、macOS 剪貼簿、TUI 重構 (已完成) | P2 | T119, T120 |
| [T124](T124-auto-code-review.md) | Configurable automatic code review & verdict loop (已完成) | P2 | T34, T107 |
| [T125](T125-tui-file-preview-overlay.md) | TUI modal file preview overlay for clicked `file://` links (已完成) | P2 | — |
| [T126](T126-daemon-mcp-memory-optimization.md) | Reduce `ertangle daemon` and `ertangle mcp` memory footprint (streaming replay, transcript-free MCP snapshots, on-demand log rotation state) (已完成) | P2 | — |
| [T127](T127-daemon-allocator-and-transcript-trimming.md) | Daemon memory optimization (Linux glibc malloc arena tuning, stale ended transcript trimming, `StateSummary` CLI) (已完成) | P2 | T126 |
| [T128](T128-project-scoped-bus-and-topic-filter.md) | Hardware-bus-style project isolation, topic subscription filter, and cross-project addressing (已完成) | P1 | T126 |
| [T129](T129-coordinator-wait-loop-and-cache-ttl-guard.md) | Prevent coordinator `ertangle_wait` timeout loops from expiring 5-minute prompt cache (已完成) | P1 | — |
| [T130](T130-skill-install-agent-detection.md) | skill 安裝自動偵測 agent 並支援選擇目標 (已完成) | P2 | — |
| [T131](T131-auto-compact-max-tokens-cap.md) | Add absolute `max_tokens` cap to `auto_compact` for 1M-context models (已完成) | P1 | — |
| [T132](T132-handoff-brief-and-diff-size-caps.md) | Cap `handoff` brief tail and diff attachment size to prevent Turn-1 context bloat (已完成) | P1 | — |
| [T133](T133-mcp-role-filtering-compact-payloads-and-collab-dedup.md) | Role-scoped MCP `tools/list`, compact tool responses (`whoami`/`task_list`/`peers`), and `collab` prompt deduplication (已完成) | P1 | — |
| [T134](T134-acp-token-accounting-and-project-cost-report.md) | ACP token usage accounting and `ertangle cost --by-project` observability (已完成) | P2 | — |
| T135 | Mid-turn context checkpoint → compact → auto-resume for Claude sessions (已完成) | P1 | T131 |
| T136 | Role-aware default `session_tokens` limits for agents without USD reporting (已完成) | P1 | T134 |
| [T137](T137-coalesce-wakeups-and-cache-expiry-cost.md) | Coalesce idle wakeups and avoid prompt-cache expiry rewrites on large-context sessions (規劃中) | P2 | T135 |
| [T138](T138-opencode-acp-mcp-eviction-recovery.md) | Recover OpenCode ACP `ertangle` MCP connection after idle location eviction (已完成) | P1 | — |
| [T139](T139-collab-cli-fallback-for-pty-and-non-mcp.md) | Add CLI collaboration fallback guidance for PTY and non-MCP sessions (已完成) | P2 | — |
| [T140](T140-tui-multi-project-blocked-visibility.md) | Strengthen multi-project and question-only blocked visibility in TUI (已完成) | P2 | — |
| [T141](T141-tui-suspend-interactive-passthrough.md) | Suspend-TUI interactive passthrough for native CLI login and setup (已完成) | P3 | — |
| [T142](T142-tui-multi-host-grouped-sidebar-and-routing.md) | Host-grouped collapsible sidebar, `scope_here` fix, and safe remote routing (已完成) | P1 | — |
| [T143](T143-tui-remotes-management-panel-and-auto-connect.md) | `:remotes` connection management panel and `auto_connect` lifecycle (已完成) | P2 | T142 |
| [T144](T144-tui-cross-host-pending-aggregation-and-jump.md) | Cross-host pending approval/question aggregation and `w` jump (已完成) | P2 | T140, T142 |
| [T145](T145-docs-sync-for-t138-to-t144.md) | Synchronize bilingual documentation and changelog for T138–T144 (已完成) | P3 | T138–T144 |
| [T146](T146-tui-project-picker-layout-and-alignment.md) | Redesign project picker layout, CJK column alignment, and visual hierarchy (已完成) | P2 | — |
| [T147](T147-tui-project-remove-and-unknown-cwd-prompt.md) | Remove projects from project picker and prompt on unknown startup directory (已完成) | P2 | T146 |
| [T148](T148-tui-settings-remote-listen.md) | Configure remote connections (listener and `[remotes]`) from TUI Settings (已完成) | P2 | — |
| [T149](T149-tui-project-first-multi-host-sidebar.md) | Project-first multi-host sidebar, per-host ended folds, host-aware project picker (已完成) | P2 | T142, T143, T144, T147 |
| [T150](T150-tui-spawn-permission-shift-tab.md) | Rebind TUI spawn permission cycling from Ctrl-E to Shift-Tab (已完成) | P2 | — |

## Language convention

From T58 onward, new tickets and inline code comments are written in English. Older Chinese tickets stay as historical records. See `docs/agents/issue-tracker.md`.

T01–T10 是修正既有行為；T11–T13 是缺少的功能，於 2026-11-13 追加。

T14–T21 也是缺少的功能，於 2026-11-13 對 `main`(`f3fc576`)再檢視一次後追加。這一批只讀了程式碼與各 agent 的 `--help`，沒有實機重現；每張票的「分析邏輯」都列出了沒有確認的部分，動手前先查證。

優先度：P0 會造成資料遺失或狀態錯亂；P1 是安全或防止回歸；P2 是穩定度與可維護性；P3 是整理。

## 建議順序

1. T02、T03：改動小、彼此獨立，先擋住會弄丟成果的路徑。
2. T01：資料正確性的核心，改動最大。
3. T06：之後的重構 (T07、T09)需要它當安全網。
4. T11：設定檔與 model。它引入的 `config.toml` 是 T12 與 T04 的基礎。
5. T12、T04、T05：權限與安全。
6. T07、T08、T09、T10。

T14–T21 已於 2026-11-13 全部合併；T22、T23 是合併過程中實際遇到的問題，同日追加。各票未做的手動／實機驗證見 `docs/VERIFICATION.md`。

### T14–T21 的建議順序

1. T15：改動只在 TUI，最小，日常使用最有感。
2. T14：影響最大。先做「記下原生 id」(第 1 步)，那一步獨立、沒有風險，之後的 session 才有 id 可以接續。
3. T17：放著讓 agent 自己跑之前要有的保護。排在 T14 之後，成本累計的處理才不用改兩次。
4. T18 的 A (相依性解鎖)與 T20：兩者一起決定 agent 之間能不能不靠人就接力下去。
5. T19、T16、T18 的 B (任務視圖)、T21。

## 這次檢視怎麼做的

**讀了什麼**
- 全部：`README.md`、`docs/DESIGN.md`、`Cargo.toml`、`Makefile`。
- `crates/termade-daemon/src/lib.rs`：路徑、`replay_log`、`Shared::emit`／`ingest`、`Hello`／`Prompt`／`WorktreeMerge`／`WorktreeGc` 處理、所有 git 輔助函式、`handle_conn`、`run_with_options`。
- `crates/termade-core/src/lib.rs`：`PolicyEngine`、`redact_secrets`。
- `crates/termade-adapter/src/acp.rs`：`on_permission`。其餘 adapter 只用 grep 看核准相關的行。
- 其餘檔案只看了函式／型別大綱與行數。

**跑了什麼**
- `cargo test`：58 個通過 (adapter 12、core 5、daemon 7、protocol 3、tui 31、binary 0)。
- `cargo clippy --all-targets -- -D warnings`：無警告。
- `cargo fmt --check`：通過。
- 沒有實際啟動 daemon 或任何 agent；所有問題都是從程式碼推論，沒有實機重現。

**判斷方式**
- 先比對設計文件的承諾 (事件可重播、重連無縫、規則引擎擋危險指令、遠端可用)與程式碼實際走的路徑，找落差。
- 再看會動到使用者資料的地方 (git 操作、event log)在失敗時留下什麼狀態。
- 最後看量化指標：檔案行數、測試分布、`unwrap` 數量。

**沒有檢視的範圍**
- `termade-tui` 的互動邏輯與 `markdown.rs` 的渲染正確性。
- `claude.rs`、`codex.rs`、`pty.rs` 的協定處理細節。
- `mcp.rs` 的工具實作。
- 效能目標 (冷啟動、RSS、事件延遲)沒有量測。

## 更正紀錄

檢視當下的口頭結論說「Claude 和 Codex 都不轉發核准」。寫票時再看程式碼，Codex 其實有轉發路徑 (`codex.rs:132` 送出 `AgentEvent::Permission`，`codex.rs:307` 實作 `resolve_permission`)，只是 README 註明尚未實機驗證。不轉發的只有 Claude (`claude.rs:267-269`)。T04 以更正後的版本為準。
| [T151](T151-cross-host-project-mapping-and-addressing.md) | 跨主機專案對應表、project@host:target 定址與接收白名單 (已完成) | P2 | T149 |
| [T152](T152-cross-host-message-forwarding.md) | 跨主機訊息轉送與 ask (含速率限制與迴圈偵測) (已完成) | P2 | T151 |
| [T153](T153-cross-host-resumable-bundle-transfer.md) | 跨主機可續傳的 git bundle 傳輸 (已完成) | P2 | T152b |
| [T154](T154-cross-host-spawn-and-merge.md) | 跨主機 spawn 與 merge (已完成) | P2 | T153, T155 |
| [T152b](T152b-cross-host-persistent-connections.md) | 跨主機長連線與多工 (已完成) | P2 | T152 |
| [T155](T155-cross-host-audit-log.md) | 跨主機稽核紀錄 (已完成) | P2 | T152, T153 |
| [T156](T156-cross-host-binary-chunk-frames.md) | 跨主機傳輸改用二進位區塊幀 (已完成) | P2 | T153 |
| [T157](T157-cross-host-per-host-keys.md) | 跨主機每台主機獨立金鑰與撤銷 (已完成) | P2 | T152b |
| [T158](T158-tui-unified-scope-and-host-tree-sidebar.md) | 多連線左側版面重構：統一 Scope 模式 (A+C) 與 Host Tree 模式 (B) (已完成) | P2 | T149, T151 |
| [T159](T159-tui-theme-system.md) | TUI Theme 系統與使用者自訂配色 (已完成) | P2 | — |
| [T160](T160-cross-host-project-auto-resolution.md) | Resolve cross-host project paths on the receiver when no mapping exists (已完成) | P2 | T151, T154 |
| [T161](T161-cross-host-pairing-and-spawn-consent.md) | Cross-host pairing code, spawn consent on demand, and xhost controls in CLI/TUI/Web (已完成) | P2 | T154, T157, T160 |
| [T162](T162-cross-host-pake-pairing-replaces-token-copy.md) | Replace manual remote token copy with PAKE-based pairing (已完成) | P3 | T157, T161 |
| [T163](T163-cross-host-challenge-response-auth.md) | Encrypt remote connections with Noise (IKpsk2 for paired hosts, NNpsk0 for shared token) (已完成) | P1 | T157, T162, T164, T165 |
| [T164](T164-cross-host-pairing-full-control-for-personal-use.md) | Paired hosts get full control by default (personal-use cross-host) (已完成) | P2 | T161, T162 |
| [T165](T165-cross-host-host-management.md) | Unified host management for paired (inbound) hosts in TUI, CLI and Web (已完成) | P2 | T161, T162, T164 |
| [T166](T166-antigravity-third-party-model-quota.md) | Antigravity quota checks should use the 3p windows for third-party models (已完成) | P2 | - |
| [T167](T167-unreachable-assignee-and-exit-reasons.md) | Warn on assigning tasks to unreachable sessions; explain why a worker ended (已完成) | P1 | - |
| [T168](T168-task-amendments.md) | Task amendments that a worker must acknowledge before finishing (已完成) | P2 | - |
| [T169](T169-deferred-spawn-when-quota-available.md) | Deferred spawn: start a task's worker automatically when quota is available (已完成) | P2 | T166 |
| [T170](T170-worktree-light-pre-commit-hook.md) | Light pre-commit checks on worker worktree branches (已完成) | P2 | - |
| [T171](T171-completions-test-isolation-in-worktrees.md) | tests/completions.rs fails inside agent worktrees (已完成) | P2 | - |
| [T172](T172-tui-test-leaks-real-web-token-via-osc52.md) | A TUI test writes the real Web URL and token to the terminal clipboard (OSC 52) (已完成) | P1 | - |
| [T173](T173-intermittent-workspace-test-failure.md) | Find and fix an intermittent failure in the workspace test suite (已完成) | P2 | - |
| [T174](T174-serialize-checks-sharing-target-dir.md) | Queue `ertangle check` runs that share a cargo target directory (已完成) | P2 | - |
| [T175](T175-auto-resolve-merge-conflicts.md) | Resolve worker merge conflicts automatically (已完成) | P2 | - |
| [T176](T176-web-qr-device-pairing.md) | Pair Web / phone devices with one-time QR codes instead of the master token (已完成) | P2 | T161, T165 |
| [T177](T177-review-cleanup-pairing-and-automerge.md) | Clean up code review findings in pairing, web and automerge code (已完成) | P3 | T175, T176 |
| [T178](T178-readable-user-docs-without-ticket-ids.md) | Make the user docs readable and drop ticket ids from them (已完成) | P2 | - |
| [T179](T179-symmetric-pairing.md) | One pairing enables both directions (已完成) | P2 | T161, T162, T163 |
| [T180](T180-scratch-projects.md) | Scratch projects for cross-host spawn (已完成) | P2 | T154, T179 |
| [T181](T181-xhost-reverse-channel.md) | Reverse channel over the outbound cross-host connection (已完成) | P1 | T152b, T163, T179 |
| [T182](T182-tui-view-over-reverse-channel.md) | View a listener-less host from the TUI over the reverse channel (已完成) | P2 | T181, T189 |
| [T183](T183-xhost-consolidation-inventory.md) | 跨主機 (xhost) 子系統收斂盤點 (已完成) | P2 | - |
| [T184](T184-xhost-remove-legacy-and-restricted-paths.md) | Remove legacy and restricted cross-host paths (已完成) | P1 | T183 |
| [T185](T185-xhost-unified-host-record.md) | One host record and one `hosts` entry point (已完成) | P1 | T184 |
| [T186](T186-xhost-tuning-keys-to-constants.md) | Cross-host tuning keys become constants (已完成) | P3 | T185 |
| [T187](T187-tui-remove-hosttree-mode.md) | Remove the HostTree sidebar mode (已完成) | P2 | T183 |
| [T188](T188-async-network-layer-spike.md) | Async network layer spike (已完成: v2 at parity; followed by T189) | P2 | T186 |
| [T189](T189-async-host-links.md) | Host links on the async transport (已完成) | P1 | T188 |
| [T190](T190-merge-reused-worker.md) | `ertangle_merge` fails for a worker that was merged before (已完成) | P1 | - |
| [T191](T191-dedupe-task-done-wakes.md) | One wake per task completion (已完成) | P1 | - |
| [T192](T192-check-names-failures.md) | `ertangle check` always names the failing tests (已完成) | P1 | - |
| [T193](T193-tui-native-slash-presentation.md) | Agent slash commands look native in the TUI (已完成) | P2 | - |
| [T194](T194-tui-project-strip.md) | Project strip: see every project's state without opening the picker (已完成) | P2 | T193 |
| [T195](T195-xfer-hash-mismatch-flake.md) | Intermittent bundle hash mismatch in the IK end-to-end transfer test (needs-info: not reproduced, diagnostics added) | P1 | T189 |
| [T196](T196-flaky-daemon-tests.md) | Intermittent failures in three groups of daemon unit tests (已完成) | P1 | - |
| [T197](T197-tui-merged-header.md) | Merge the header and the project strip into two rows (已完成) | P2 | T194 |
| [T198](T198-tui-borderless-panels.md) | Replace panel boxes with separators and a borderless input (已完成) | P3 | T197 |
| [T199](T199-tui-split-slash-and-colon.md) | `:` for ertangle commands, `/` for the agent's own (已完成) | P2 | T193 |
| [T200](T200-web-colon-commands.md) | Web UI: `:` for ertangle commands, `/` for the agent's own (已完成) | P3 | T199 |
| [T201](T201-pending-prompts-while-busy.md) | Dim prompts sent while the agent is busy until it takes them (已完成) | P2 | - |
| [T202](T202-review-suggestion.md) | Suggest a code review on `TASK_DONE` when diff size or paths match `[review.suggest]` (已完成) | P2 | - |
| [T203](T203-send-pending-now.md) | 中斷目前回合併立即送出等待中的提示詞 (已完成) | P2 | T201 |
| [T204](T204-session-limits-visible.md) | 達到用量上限時看得到、有人知道、能接續 (已完成) | P1 | T203 |
| [T205](T205-policy-rules.md) | 權限規則：修補白名單、減少黑名單誤擋、拒絕時說明原因 (已完成) | P1 | T04 |
| [T206](T206-approval-settings-and-prompt.md) | 核准規則可在設定面板調整，核准提示顯示完整內容 (已完成) | P1 | T205 |
| [T207](T207-release-review-fixes.md) | 修正 v1.14.0 發行前審查找到的問題 (已完成) | P1 | T203–T206 |
| [T208](T208-adapter-cache-token-reporting.md) | Report cache read/write tokens in ACP and Codex adapters and display cache hit rate (已完成) | P2 | - |
| [T209](T209-cold-cache-hint-and-idle-compact.md) | Cold-cache wakeup hint and optional warm idle auto-compact (已完成) | P2 | T208 |
| [T210](T210-role-based-compact-and-worker-model-guard.md) | Per-role `auto_compact` thresholds and worker model guardrails (已完成) | P2 | - |
| [T211](T211-weighted-token-budget-and-usage-stats.md) | Cache-aware token budget (`session_tokens`) and `ertangle stats` usage summary (已完成) | P3 | T208 |
| [T212](T212-idle-compact-upper-bound.md) | Idle auto-compact must not run after the prompt cache has expired (已完成) | P2 | T209 |
| [T213](T213-stats-accuracy.md) | `ertangle stats` reports wrong totals for a time range and after log rotation (已完成) | P2 | T211 |
| [T214](T214-web-usage-and-cold-state.md) | Web UI shows raw tokens against the limit and a stale `cold` badge | P2 | T209, T211 |
| [T215](T215-model-guard-gaps.md) | Remaining gaps in the model limits for spawned agents | P2 | T210 |
| [T216](T216-reload-own-hidden-projects.md) | A TUI reads its own host's hidden projects only at startup | P3 | - |
| [T217](T217-split-long-functions.md) | Split long functions and remove duplication found in the v1.14.0 review | P3 | - |
| [T218](T218-scripts-only-known-at-run-time.md) | Risk checks miss scripts that are only known at run time | P2 | T207 |
| [T219](T219-merge-with-unrelated-local-changes.md) | Merge a worker while the main workspace has unrelated local changes (已完成) | P2 | - |
| [T220](T220-say-what-kill-does-to-the-worktree.md) | `ertangle_kill` says what happens to the worktree (已完成) | P3 | - |
| [T221](T221-spawn-reply-names-shared-worktree-files.md) | The spawn reply names what the worktree shares with the main workspace (已完成) | P3 | - |
| [T222](T222-size-of-the-shared-cargo-target.md) | Show and clean the shared cargo target (已完成) | P3 | - |
| [T223](T223-usage-accounting-gaps.md) | Usage accounting gaps: Claude `modelUsage` and non-Claude `cost_base` (已完成) | P2 | T208 |
| [T224](T224-task-to-worker-with-large-context.md) | Warn when assigning a task to a worker with a large context (已完成) | P2 | - |
| [T225](T225-release-review-usage-fixes.md) | ACP cost is added up although the agent reports a session total (已完成) | P2 | T212, T213, T223 |
| [T226](T226-restart-confirmation-and-mixed-versions.md) | Confirm a restart that interrupts sessions, and handle a new client on an old daemon (已完成) | P2 | - |
| [T227](T227-ertangle-update.md) | `ertangle update` installs the latest version for every installation method (已完成) | P2 | T226 |
| [T228](T228-new-version-notice.md) | Show a notice in the TUI when a new version is available (已完成) | P3 | T227 |
| [T229](T229-daemon-outlives-terminal.md) | Closing the terminal while a TUI is open stops the daemon (已完成) | P1 | - |
| [T230](T230-update-survives-tui.md) | Leaving the TUI interrupts a running `:update` (已完成) | P2 | T227, T229 |
| [T231](T231-start-daemon-at-boot.md) | Start the daemon automatically at boot (已完成) | P2 | T229 |
| [T232](T232-settings-cover-every-config-key.md) | Show every config key in the TUI Settings screen (已完成) | P2 | - |
| [T233](T233-resume-after-quota-reset.md) | Resume a session by itself when its agent quota resets (已完成) | P2 | - |
| [T234](T234-repo-config-relaxes-guardrails.md) | A repo's config can relax the user's guardrails (已完成) | P1 | - |
| [T235](T235-move-prompt-to-another-session.md) | Move a prompt typed in the wrong session to another one (已完成) | P2 | - |
| [T236](T236-bus-send-delivery-state.md) | Tell the sender of a bus message what happened to it (已完成) | P2 | - |
| [T237](T237-prompt-draft-per-session.md) | Keep the prompt draft with its session (已完成) | P1 | T235 |
| [T238](T238-follow-up-report-suppressed.md) | A report answering a follow-up request is suppressed as a duplicate (已完成) | P1 | T191 |
| [T239](T239-external-events-wake-coordinator.md) | Let external events wake the coordinator | P2 | - |
| [T240](T240-exec-escapes-sandbox.md) | Commands run by the daemon escape the outer sandbox (已完成) | P1 | - |
