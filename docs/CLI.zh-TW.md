# CLI、MCP 工具與支援的 Agent 參考手冊

[English](CLI.md) | [繁體中文](CLI.zh-TW.md)

`ertangle` 的完整命令列介面、自動注入的 MCP 協作工具、多語言 Agent 省 Token 工具，以及各家 Agent 原生協定細節。

---

## 支援的 Agent 與原生協定

每個 Agent 皆透過官方原生結構化介面進行通訊，無須外部包裝層：

| Agent | 原生協定 | 預設啟動指令 | 傳輸方式 | 狀態與支援能力 |
| --- | --- | --- | --- | --- |
| **OpenCode** | ACP | `opencode acp` | `acp` | ✅ 完整雙向結構化模式 (串流輸出、工具呼叫、權限轉發、MCP 注入) |
| **Antigravity** | ACP | `agy acp` | `acp` | ✅ 完整雙向結構化模式 (相容 ACP 方言、MCP 注入、額度追蹤) |
| **GitHub Copilot** | ACP | `copilot --acp` | `acp` | ✅ 完整雙向結構化模式 (串流輸出、提問表單、`session/load` 對話接續、MCP 注入；需先執行 `copilot login`) |
| **Claude Code** | stream-json | `claude -p --input-format stream-json --output-format stream-json --verbose` | `stream-json` | ✅ Token 串流、工具呼叫、成本統計、5h/7d 額度追蹤、MCP 注入、逐項權限轉發 |
| **Codex** | app-server | `codex app-server` | `app-server` | ⚠️ 已驗證交握與執行緒建立；發送對話回合需先在本機執行 `codex login` |
| **通用後備模式** | PTY | 互動式 Agent CLI | `pty` | ✅ 當原生協定缺失或未安裝時，自動退回 PTY 直通模式 |

> [!NOTE]
> - **Codex 授權說明**：`codex app-server` 協定已完整實作，但執行對話回合需要有效的 OpenAI 登入狀態 (`codex login`)。
> - **PTY 模式限制**：在 PTY 模式下，全螢幕 TUI 輸出會盡力剝除 ANSI 跳脫序列。強烈建議優先使用原生結構化協定。
> - 詳細驗證紀錄與實測 Agent 版本請參閱 [`VERIFICATION.md`](VERIFICATION.md)。

---

## MCP 協作工具 (共 16 項工具)

每個結構化 Agent Session 都會自動注入一個 stdio MCP 伺服器，提供 **16 項協作工具**：

| 分類 | 工具名稱 | 說明 |
| --- | --- | --- |
| **自身與同儕** | `ertangle_whoami`、`ertangle_peers` | 查詢自身 Session ID、分支、Worktree 路徑、額度，以及同儕 Agent 資訊 |
| **訊息傳遞** | `ertangle_send`、`ertangle_inbox`、`ertangle_wait`、`ertangle_ask` | 發送點對點或廣播訊息、非同步讀取收件匣、阻塞等待訊息、同步問答 |
| **任務看板** | `ertangle_task_list`、`ertangle_task_create`、`ertangle_task_update` | 建立任務、指派負責人、設定 `depends_on` 前置相依性；在 `ertangle_task_update` (`done`/`blocked`) 傳入 `report` 可原子化回報 `TASK_DONE` / `TASK_BLOCKED` 給父 Session |
| **衍生與輸出** | `ertangle_spawn`、`ertangle_artifact_share`、`ertangle_status` | 衍生子 Agent (支援 `task_title` / `task_id` 原子化建立或綁定看板任務)、分享產出物 (檔案、分支、Diff)、廣播狀態摘要 |
| **互動與核准** | `ertangle_question`、`ertangle_approve` | 發起互動式單選/多選提問、轉發工具權限核准請求 |
| **Git 操作** | `ertangle_diff`、`ertangle_merge` | 查詢分支相對於 main 的 Diff (支援 `stat_only`、`paths`、`max_lines`，並自動摺疊大型 Lock 檔與產生檔)、請求合併 Worktree |

- **閒置時合併提醒 (Unread Nudge on Idle)**：傳送給忙碌中 Agent 的訊息會先暫存緩衝，不會中斷進行中的回合；待其閒置時，未讀訊息會整併為單一提醒。
- **任務相依性**：帶有 `depends_on` 建立的任務會維持 `blocked` 狀態，直到所有前置任務皆為 `done`，隨後自動轉為 `todo` 並喚醒受指派者。
- **信箱後備機制**：所有訊息皆會同步複寫儲存至 `<repo>/.ertangle/mailbox/<session>.jsonl`。

---

## CLI 指令參考

`ertangle` (簡短別名：`ert`) 提供與 TUI 功能一致的完整命令列介面：

```bash
# Session 管理
ertangle sessions [--json]                         # 列出所有 Session (別名：ertangle peers)
ertangle whoami [--session <id>] [--json]          # 顯示目前 Session 中繼資料
ertangle spawn --kind <agent> [--label <label>] [--worktree] [--prompt <prompt>]
ertangle resume <session-or-label> ["prompt"]      # 接續已結束的 Session
ertangle restart                                   # 重新啟動 Daemon 並自動接續執行中的 Session
ertangle exec <session> <command...>               # 在 Session 工作區執行 Shell 指令 (別名：ertangle sh)
ertangle handoff <session-or-label> --to <agent> [--note "交接備註"]
ertangle sleep <session> ; ertangle wake <session>  # 暫停 / 喚醒 Agent 處理程序
ertangle cancel <session> ; ertangle kill <session> # 中斷目前回合 / 終止處理程序
ertangle rm <session> [--force]                    # 移除已結束的 Session 紀錄
ertangle prune [--project <path>]                  # 封存已合併且結束的 Worker 並清理 Worktree

# 多 Agent 劇本 (Playbook) 與協作報告
ertangle playbook <name> "<goal>"                  # 透過內建或自訂劇本啟動整個團隊
ertangle export <session> [--tree] [--diff] [-o <path>] # 匯出 Markdown 報告 (省略 -o 時輸出至 stdout)

# 提示詞與佇列
ertangle prompt [--queue] <session-or-label> "prompt text"
ertangle queue <session-or-label> [--clear]        # 檢視或清空提示詞佇列

# Worktree 與程式碼審查
ertangle worktrees                                 # 列出所有受管理的 Git Worktree
ertangle diff <session-or-label> [--stat] [--max-lines <n>] [paths...] # 檢視 Session 的 Git Diff
ertangle review <session-or-label> --location <file>:<line> "審查意見"
ertangle merge <session-or-label> [--dry-run] [--resolve] # 將 Session 分支合併回主分支
ertangle pr <session-or-label> --title "PR 標題"   # 透過 gh 建立 GitHub Pull Request
ertangle gc [--session <id>]                       # 安全清理已合併的 Worktree

# 多語言 Agent 省 Token 工具 (Rust / Node / Vite / .NET Core / Python / Godot)
ertangle check [--cwd <dir>] [--stack <auto|rust|node|dotnet|python|godot>] [--quick] [--max-lines <n>] [--json]
ertangle outline [paths...] [--max-depth <n>] [--json]
ertangle dev start [--cwd <dir>] [--port <port>] [--timeout-secs <n>] [--json] [-- <cmd...>]
ertangle dev status [--cwd <dir>] [--json]
ertangle dev stop [--cwd <dir>] [--json]

# 跨 Agent 訊息與任務
ertangle send <session-or-label> "訊息內容"        # 傳送訊息給目標 Agent
ertangle inbox [--session <id>]                    # 讀取 Session 收件匣
ertangle tasks                                     # 列出任務與相依性狀態
ertangle task "任務標題" [--assignee <label>] [--depends-on <id>]
ertangle task-update <id> --status <status>        # 更新任務狀態 (todo/doing/blocked/review/done)

# 成本、額度與事件重播
ertangle quota [--json]                            # 查詢帳號額度與重置時間
ertangle cost [--by-project] [--json]              # 統計 Token、上下文用量與 USD 花費明細 (可依專案彙整)
ertangle budget <session-or-label> <amount>        # 設定或調高預算上限
ertangle replay [--since <seq>] [--json]           # 稽核與重播 events.jsonl

# 遠端 Daemon、多主機聚合與 Web 版支援
ertangle daemon --listen tailscale                 # 啟動 Daemon 並綁定至 Tailscale WireGuard IP
ertangle daemon --listen 127.0.0.1:7420            # 啟動 Daemon 並監聽 TCP (自動產生 Token)
ertangle daemon --web tailscale                    # 啟動 Web 版並在終端機印出 QR Code (預設連接埠 7421)
ertangle daemon --web tailscale --web-port 8080    # 以自訂連接埠 (8080) 啟動 Web 版
ertangle daemon info                               # 印出目前的 Tailscale IP、Token 與連線範例
ertangle --remote tailscale                        # 連線至本機 Tailscale Daemon
ertangle --remote workstation:7420 --remote gpu:7420 # 將多台遠端主機聚合至單一 TUI
ertangle completions <bash|zsh|fish>               # 產生 Shell 自動完成腳本
```

---

## Token 經濟學與多語言 Agent 效率工具

- **低 Token 驗證器 (`ertangle check`)**：自動偵測 Rust、Node/Vite、.NET Core、Python 與 Godot (`project.godot`)，剝除 ANSI 色碼、摺疊堆疊雜訊、去除重複診斷訊息，並限制輸出行數 (`--quick`、`--max-lines`、`--json`)。
- **程式碼骨架擷取 (`ertangle outline`)**：為 `.rs`、`.ts`/`.tsx`/`.js`/`.jsx`/`.vue`、`.cs`、`.py`、`.gd`、`.tscn` 與 `.gdshader` 檔案擷取帶有精確 `L<start>-L<end>` 行號範圍的符號大綱，無須傾印整份檔案。
- **非阻塞開發伺服器 (`ertangle dev`)**：自動挑選空閒的本機連接埠，在獨立的處理程序群組中執行開發伺服器並擷取日誌 (`.ertangle/dev-<port>.log`)，就緒後立即回傳 URL 與 PID。
- **範圍限定 Diff 與產生檔摺疊**：除非在 `paths` 中明確指定，否則會自動摺疊大型 Lock 檔與產生檔 (`Cargo.lock`、`package-lock.json`、`*.Designer.cs`、`*ModelSnapshot.cs`、Godot `*.import`/`*.uid` 以及過長的 `Packed*Array(...)` 行)。
- **共享 Worktree 相依性**：在 Worktree 間共享 `<repo>/.ertangle/target` (`CARGO_TARGET_DIR`)，並將未追蹤的 `node_modules`、`.venv`、`.env*` 與 Godot `.godot/imported` 符號連結至 Worktree，而不污染 `git status`。
