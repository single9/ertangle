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
| **GitHub Copilot** | ACP | `copilot --acp` | `acp` | ✅ 完整雙向結構化模式 (串流輸出、提問表單、`session/load` 對話接續、MCP 注入，需先執行 `copilot login`) |
| **Claude Code** | stream-json | `claude -p --input-format stream-json --output-format stream-json --verbose` | `stream-json` | ✅ Token 串流、工具呼叫、成本統計、5h/7d 額度追蹤、MCP 注入、逐項權限轉發 |
| **Codex** | app-server | `codex app-server` | `app-server` | ⚠️ 已驗證交握與執行緒建立，發送對話回合需先在本機執行 `codex login` |
| **通用後備模式** | PTY | 互動式 Agent CLI | `pty` | ✅ 當原生協定缺失或未安裝時，自動退回 PTY 直通模式 |

> [!NOTE]
> - **Codex 授權說明**：`codex app-server` 協定已完整實作，但執行對話回合需要有效的 OpenAI 登入狀態 (`codex login`)。
> - **PTY 模式限制**：在 PTY 模式下，全螢幕 TUI 輸出會盡力剝除 ANSI 跳脫序列。強烈建議優先使用原生結構化協定。
> - 詳細驗證紀錄與實測 Agent 版本請參閱 [`VERIFICATION.md`](VERIFICATION.md)。

---

## MCP 協作工具 (共 22 項工具，依角色過濾)

每個結構化 Agent Session 都會自動注入一個 stdio MCP 伺服器，提供最多 **22 項協作工具** (依 Session 角色與 Agent 類型自動過濾，讓 Worker 與非 Claude Agent 只看到所需工具以節省 Token)：

| 分類 | 工具名稱 | 說明 |
| --- | --- | --- |
| **自身與同儕** | `ertangle_whoami`、`ertangle_peers` | 查詢自身 Session ID、分支、Worktree 路徑、額度，以及同儕 Session 資訊 (預設限目前專案，支援 `all_projects`、`project` 與 `limit`) |
| **訊息傳遞與頻道** | `ertangle_send`、`ertangle_inbox`、`ertangle_wait`、`ertangle_ask`、`ertangle_subscribe`、`ertangle_unsubscribe` | 發送專案內或跨專案 (`project:target`) 的點對點／頻道／廣播訊息、訂閱 `#topic` 頻道、非同步讀取收件匣、阻塞等待訊息、同步問答 |
| **任務看板** | `ertangle_task_list`、`ertangle_task_create`、`ertangle_task_update`、`ertangle_task_delete` | 列出 (預設回傳精簡 `detail_preview`，傳入 `include_detail: true` 取完整內容)、建立、指派、刪除任務，設定 `depends_on` 前置相依性。在 `ertangle_task_update` (`done`/`blocked`) 傳入 `report` 可原子化回報 `TASK_DONE` / `TASK_BLOCKED` 給父 Session |
| **衍生與輸出** | `ertangle_spawn`、`ertangle_artifact_share`、`ertangle_status`、`ertangle_shell_history` | 衍生子 Agent (支援 `task_title` / `task_id` 與 `channels`)、分享產出物 (檔案、分支、Diff)、廣播狀態摘要、查詢近期使用者 `!` / `!!` Shell 執行紀錄 |
| **互動、審查與核准** | `ertangle_question`、`ertangle_review_submit`、`ertangle_approve` | 發起互動式單選/多選提問、提交結構化程式碼審查結果 (`approve` / `request_changes` / `comment`，限 Reviewer 角色)、轉發工具權限核准請求 (限 Claude Code) |
| **Session 控制** | `ertangle_kill` | 終止自己啟動的 session (含其後代)，也包含其他主機上的 worker。worktree 沒有需要保留的內容時會一併移除，否則回覆會說明保留原因 |
| **Git 操作** | `ertangle_diff`、`ertangle_merge` | 查詢分支相對於 main 的 Diff (支援 `stat_only`、`paths`、`max_lines`，並自動摺疊大型 Lock 檔與產生檔)、請求合併 Worktree。主工作區未 commit 的變更會保留，若與分支修改了相同的檔案則拒絕合併並列出檔名 |

- **專案隔離匯流排與頻道訂閱**：`*`、`#topic` 與標籤預設僅作用於目前專案。跨專案傳訊請使用 `project:target` (例如 `other-repo:coordinator`、`other-repo:#topic`、`other-repo:*`)。`#topic` 僅投遞給透過建立時 `channels` 或 `ertangle_subscribe` 訂閱的 Session。
- **閒置時合併提醒 (Unread Nudge on Idle)**：傳送給忙碌中 Agent 的訊息會先暫存緩衝，不會中斷進行中的回合，待其閒置時，未讀訊息會整併為單一提醒。啟動中、等待核准或仍有排隊提示詞的 Session 也是如此。
- **送達狀態**：點對點訊息的回覆會說明收件者已被喚醒、忙碌中、正在等使用者回應、正在恢復，或訊息僅存入收件匣。收件者在其他主機時，只會說明訊息已轉送。
- **任務相依性**：帶有 `depends_on` 建立的任務會維持 `blocked` 狀態，直到所有前置任務皆為 `done`，隨後自動轉為 `todo` 並喚醒受指派者。
- **信箱後備機制**：所有訊息皆會同步複寫儲存至 `<repo>/.ertangle/mailbox/<session>.jsonl`。
- **CLI 協作後備模式 (PTY / 非 MCP Session)**：所有啟動的 Session (含 PTY 後備模式) 皆會自動繼承 `ERTANGLE_SESSION` 與 `ERTANGLE_SOCKET` 環境變數。當 `ertangle_*` MCP 工具無法使用或失敗時，Agent 可直接於 Shell 執行 `ertangle sessions`、`ertangle send`、`ertangle task-update` 與 `ertangle status`，無須額外指定參數。

---

## 更新

執行 `ertangle update` 安裝本機的最新版本，想讓 daemon 換成新版本時再執行 `ertangle restart`。更新不會詢問確認、不會中斷執行中的 session，也不會呼叫 `sudo`。

在 TUI 中可用 `:update` 做同樣的事。執行中的 daemon 比已安裝版本舊時，即使沒有新版可安裝，`ertangle update` 也會提示。

它更新的是你執行的那個執行檔，並沿用該執行檔的安裝方式：

| 安裝方式 | `ertangle update` 的動作 |
| --- | --- |
| 安裝腳本或手動下載 | 對執行檔所在目錄執行安裝腳本，含 SHA-256 驗證 |
| `cargo binstall` | 執行 `cargo binstall` |
| `cargo install` | 執行 `cargo install`，需要編譯，花較久時間 |
| `cargo install --git` | 以最新的發行版 tag 執行 `cargo install --git` |
| 原始碼建置 | 不做任何變更。請自行 `git pull` 後重新建置 |

注意事項：

- 無法指定版本，也無法降版。要安裝特定版本，請以 `VERSION=<tag>` 執行安裝腳本。
- 需要 `curl` 或 `wget`。安裝腳本方式另需 `sha256sum` 或 `shasum`。
- 任何步驟失敗時，舊執行檔維持原狀，並以一行訊息說明原因。

## 開機自動執行

```bash
ertangle autostart on       # 開機時啟動本機的 daemon
ertangle autostart status   # 是否啟用、啟動時機與使用的啟動項目檔
ertangle autostart off      # 停用
```

這些指令一律作用於本機 (即使設定了 `ERTANGLE_REMOTE`)，且不會啟動、停止或重啟任何 daemon。TUI 的 `:settings` 也有同一個設定，但僅限本機 daemon：設定了 `ERTANGLE_REMOTE` 或目前選取其他主機時，請使用指令。

| 系統 | `on` 建立的內容 | daemon 啟動時機 |
| --- | --- | --- |
| Linux | systemd user unit `~/.config/systemd/user/ertangle.service`，並啟用 linger | 開機時，不需要登入 |
| macOS | LaunchAgent `~/Library/LaunchAgents/com.github.single9.ertangle.plist` | 登入時 |

- daemon 啟動後，中斷的 session 會自動接續並消耗配額。在 TUI 的 `:settings` 關閉「自動接續中斷的 session」，或設定 `[agent_spawn] auto_resume = false` 可停用，見[設定](CONFIG.zh-TW.md)。
- 無法啟用 linger 時 `on` 仍會成功，daemon 改在登入時啟動，並顯示需要手動執行的指令。
- `off` 會保留 linger，因為其他服務可能需要它。執行中的 daemon 與 session 不受影響。
- 啟動項目檔會記錄你的 `PATH`。`PATH` 變更 (例如用 nvm 安裝其他 Node 版本) 或移動 ertangle 執行檔後，請重新執行 `ertangle autostart on`。
- 只在 shell 中設定的 API 金鑰、proxy 與 `SSH_AUTH_SOCK`，daemon 無法取得。Linux 上請寫在 `~/.config/environment.d/`。
- 手動執行 `ertangle daemon` 時帶的參數不會套用，請在 `config.toml` 設定 `[listen]` 與 `[web]`。
- Linux 上停止 daemon 時，它啟動的所有處理程序也會一併結束，包括 `ertangle dev` 的開發伺服器。
- 不支援沒有 systemd user manager 的 Linux 環境，例如多數容器。

## CLI 指令參考

`ertangle` (簡短別名：`ert`) 提供與 TUI 功能一致的完整命令列介面：

`ertangle restart` 在會中斷 Session 時顯示數量並要求確認。計入的是回合進行中或正在等你審查、回答的 Session，之後無法接續的 Session，以及有背景處理程序的 Session。可隨時接續的閒置或休眠 Session 不計。Daemon 無法提供數量時仍會詢問。沒有終端機時，必須加上 `--yes` 才會執行。

安裝新版本後，Daemon 在重新啟動前仍是舊版。遇到它不認得的請求時，會顯示它的版本並請你重新啟動 (遠端主機請在該主機上重新啟動)。

```bash
# Session 管理
ertangle sessions [--json]                         # 列出所有 Session (別名：ertangle peers)
ertangle whoami [--session <id>] [--json]          # 顯示目前 Session 中繼資料
ertangle spawn --kind <agent> [--label <label>] [--worktree] [--prompt <prompt>]
ertangle spawn --scratch [--project @<host>] ...    # 在拋棄式目錄執行，不使用任何專案
ertangle resume <session-or-label> ["prompt"]      # 接續已結束的 Session
ertangle update                                    # 安裝最新版本 (見「更新」)
ertangle autostart on|off|status                   # 開機時啟動 daemon (見「開機自動執行」)
ertangle restart                                   # 重新啟動 Daemon，執行中的 Session 自動接續，閒置的休眠至收到訊息
ertangle restart --yes                             # 同上但不詢問 (會中斷 Session 時，腳本需要加上)
ertangle exec <session> <command...>               # 在 Session 工作區執行 Shell 指令 (別名：ertangle sh)
ertangle handoff <session-or-label> --to <agent> [--note "交接備註"]
ertangle sleep <session> ; ertangle wake <session>  # 暫停 / 喚醒 Agent 處理程序
ertangle cancel <session> ; ertangle kill <session> # 中斷目前回合 / 終止處理程序
ertangle rm <session> [--force]                    # 移除已結束的 Session 紀錄
ertangle prune [--project <path>]                  # 封存已合併且結束的 Worker 並清理 Worktree
ertangle clean [--project <path>] [--yes]          # 清理共用的 cargo target 目錄 (.ertangle/target)

# 多 Agent 劇本 (Playbook) 與協作報告
ertangle playbook <name> "<goal>"                  # 透過內建或自訂劇本啟動整個團隊
ertangle export <session> [--tree] [--diff] [-o <path>] # 匯出 Markdown 報告 (省略 -o 時輸出至 stdout)

# 提示詞與佇列
ertangle prompt [--queue | --now] <session-or-label> "prompt text"
ertangle queue <session-or-label> [--clear]        # 檢視或清空提示詞佇列

# Worktree 與程式碼審查
ertangle worktrees                                 # 列出所有受管理的 Git Worktree
ertangle diff <session-or-label> [--stat] [--max-lines <n>] [paths...] # 檢視 Session 的 Git Diff
ertangle review <session-or-label> --location <file>:<line> "審查意見"
ertangle merge <session-or-label> [--dry-run] [--resolve] # 將 Session 分支合併回主分支 (衝突處理見 [git].auto_resolve_conflicts)
ertangle pr <session-or-label> --title "PR 標題"   # 透過 gh 建立 GitHub Pull Request
ertangle gc [--session <id>]                       # 安全清理已合併的 Worktree

# 多語言 Agent 省 Token 工具 (Rust / Node / Vite / .NET Core / Python / Godot)
ertangle check [--cwd <dir>] [--stack <auto|rust|node|dotnet|python|godot>] [--quick] [--max-lines <n>] [--json]
ertangle outline [paths...] [--max-depth <n>] [--json]
ertangle dev start [--cwd <dir>] [--port <port>] [--timeout-secs <n>] [--json] [-- <cmd...>]
ertangle dev status [--cwd <dir>] [--json]
ertangle dev stop [--cwd <dir>] [--json]

# 跨 Agent 訊息、頻道與任務
ertangle send --to <target> "訊息內容"             # 傳送訊息給目標 Agent (支援 project:target、--channel、--broadcast)
ertangle subscribe <channels...>                   # 訂閱 #topic 匯流排頻道
ertangle unsubscribe <channels...>                 # 取消訂閱 #topic 匯流排頻道
ertangle inbox [--session <id>]                    # 讀取 Session 收件匣
ertangle tasks                                     # 列出任務與相依性狀態
ertangle task "任務標題" [--assignee <label>] [--depends-on <id>]
ertangle task-update <id> --status <status>        # 更新任務狀態 (todo/doing/blocked/review/done)
ertangle status "單行進度摘要"                     # 廣播單行進度更新 (自動讀取 ERTANGLE_SESSION/ERTANGLE_SOCKET)

# Agent 技能管理
ertangle skill install [targets...]                # 安裝內嵌的 ertangle-ade 技能 (省略目標時自動偵測，或指定 claude/agents/codex/opencode/all)
ertangle skill uninstall [targets...]              # 從目標 Agent 目錄移除 ertangle-ade 技能
ertangle skill show                                # 印出內嵌的 SKILL.md 內容

# 成本、額度與事件重播
ertangle quota [--json]                            # 查詢帳號額度與重置時間
ertangle cost [--by-project] [--json]              # 統計 Token、上下文用量與 USD 花費明細 (可依專案彙整)
ertangle stats [--since 24h] [--by agent|role|model|session] [--limit <n>] [--log <path>] [--json]  # 從 events.jsonl 彙整 Token、快取命中率與 USD 使用量摘要，IdleCW 欄為閒置 60 分鐘以上才開始的回合所寫入的快取
ertangle budget <session-or-label> <amount>        # 設定或調高成本上限 (美元)，並接續已停止的 Session
ertangle budget <session-or-label> --tokens 30M    # 調整不回報美元成本的 Agent 的 token 上限 (0 表示不限制)
ertangle replay [--since <seq>] [--json]           # 稽核與重播 events.jsonl
ertangle replay --xhost [--host <h>] [--project <p>]  # 跨主機稽核紀錄 (訊息、傳輸、被拒絕的請求，只含大小與雜湊)

# 遠端 Daemon、多主機聚合與 Web 版支援
ertangle daemon --listen tailscale                 # 啟動 Daemon 並綁定至 Tailscale WireGuard IP
ertangle daemon --listen 127.0.0.1:7420            # 啟動 Daemon 並監聽 TCP (自動產生 Token)
ertangle daemon --web tailscale                    # 啟動 Web 版並在終端機印出 QR Code (預設連接埠 7421)
ertangle daemon --web tailscale --web-port 8080    # 以自訂連接埠 (8080) 啟動 Web 版
ertangle daemon info                               # 印出目前的 Tailscale IP、Token 與連線範例
ertangle --remote tailscale                        # 連線至本機 Tailscale Daemon
ertangle --remote workstation:7420 --remote gpu:7420 # 將多台遠端主機聚合至單一 TUI
ertangle completions <bash|zsh|fish>               # 產生 Shell 自動完成腳本

# 跨主機配對與主機管理 (設定僅限全域，見 docs/CONFIG.zh-TW.md)
ertangle hosts [list] [--json]                     # 已配對主機：啟用、連線狀態、最後上線
ertangle hosts status                              # 本機公鑰與已連線的 Web 裝置
ertangle hosts pair <name> <host:port>             # 輸入對端顯示的 6 位數配對碼完成配對，不需複製 token
ertangle hosts pair <name>                         # 與已知名稱的主機配對
ertangle hosts disable <host>                      # 保留紀錄，但中斷連線並拒絕該主機
ertangle hosts enable <host>                       # 取消停用
ertangle hosts forget <host>                       # 刪除主機與其金鑰 (之後需重新配對)
ertangle hosts rename <old> <new>                  # 變更主機的本機別名 (配對維持有效)

ertangle web qr                                    # 手機用的一次性配對連結與 QR Code (5 分鐘)
ertangle web devices                               # 已配對的 Web 裝置
ertangle web revoke <名稱|id>                      # 撤銷裝置並中斷其連線
```

---

## Token 經濟學與多語言 Agent 效率工具

- **低 Token 驗證器 (`ertangle check`)**：自動偵測 Rust、Node/Vite、.NET Core、Python 與 Godot (`project.godot`)，剝除 ANSI 色碼、摺疊堆疊雜訊、去除重複診斷訊息，並限制輸出行數 (`--quick`、`--max-lines`、`--json`)。共用同一個 cargo target 目錄的 Rust 檢查會排隊執行，可用 `ERTANGLE_CHECK_LOCK_TIMEOUT` (秒，預設無限等待) 限制等待時間。
- **程式碼骨架擷取 (`ertangle outline`)**：為 `.rs`、`.ts`/`.tsx`/`.js`/`.jsx`/`.vue`、`.cs`、`.py`、`.gd`、`.tscn` 與 `.gdshader` 檔案擷取帶有精確 `L<start>-L<end>` 行號範圍的符號大綱，無須傾印整份檔案。
- **非阻塞開發伺服器 (`ertangle dev`)**：自動挑選空閒的本機連接埠，在獨立的處理程序群組中執行開發伺服器並擷取日誌 (`.ertangle/dev-<port>.log`)，就緒後立即回傳 URL 與 PID。
- **範圍限定 Diff 與產生檔摺疊**：除非在 `paths` 中明確指定，否則會自動摺疊大型 Lock 檔與產生檔 (`Cargo.lock`、`package-lock.json`、`*.Designer.cs`、`*ModelSnapshot.cs`、Godot `*.import`/`*.uid` 以及過長的 `Packed*Array(...)` 行)。
- **共享 Worktree 相依性**：在 Worktree 間共享 `<repo>/.ertangle/target` (`CARGO_TARGET_DIR`)，並將未追蹤的 `node_modules`、`.venv`、`.env*` 與 Godot `.godot/imported` 符號連結至 Worktree，而不污染 `git status`。
