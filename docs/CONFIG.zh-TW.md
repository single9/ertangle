# 設定檔、安全政策、遠端連線與 Web 版指南

[English](CONFIG.md) | [繁體中文](CONFIG.zh-TW.md)

`config.toml`、`policy.toml`、環境變數、遠端 / Tailscale 多主機架構，以及行動版 Web PWA 的完整設定參考。

---

## 設定檔 (`config.toml`)

`ertangle` 會將全域設定 (`~/.config/ertangle/config.toml`) 與專案層級覆寫設定 (`<repo>/.ertangle/config.toml`) 合併套用：

```toml
[tui]
layout = "two"                    # 預設版面配置："two" | "three" | "tabs" | "auto"
sidebar_mode = "scope"            # 多主機側邊欄："scope" (專案 × 主機篩選) | "hosts" (Host → Project → Session 拓撲)
theme = "amber"                   # 僅限全域設定：TUI 主題預設或自訂主題名稱 (見下方「TUI 主題」)
notify = ["bell", "command"]      # 通知方式："bell" | "osc9" | "command"
notify_command = "notify-send ertangle \"$ERTANGLE_NOTIFY_TEXT\""
notify_min_turn_secs = 10         # 短於此秒數門檻的回合不發送通知
hidden_projects = []              # 僅限全域設定：從 TUI 專案選擇器隱藏的專案路徑 (透過 Ctrl-D / Delete 管理)

# [tui.theme_colors]              # 僅限全域設定：逐項覆寫語意色票 (會套用在預設 / 檔案之後)
# accent = "#ea9a66"
# muted = "dark_gray"

[power]
# 僅限全域設定 (專案層級設定檔無法啟用)；亦可在 TUI :settings 中切換
keep_awake = false                # Daemon 執行期間保持系統喚醒 (macOS 使用 caffeinate，Linux 使用 systemd-inhibit)

[sandbox]
# 僅限全域設定 (專案層級設定檔無法覆寫或弱化)；亦可在 TUI :settings 中切換
mode = "off"                      # 外層 OS 沙箱："off" | "workspace_write" | "read_only" (Linux bwrap / macOS sandbox-exec)
allow_network = true              # 沙箱內是否允許網路存取 (預設 true)
extra_rw_paths = []               # 額外掛載為可讀寫的本機目錄路徑

[web]
# Web 版設定 (僅限全域設定；亦可在 TUI :settings 中切換)
enabled = true                    # 啟用 Web 版
port = 7421                       # 自訂連接埠：預設 7421 (或直接寫在 addr 中，例如 "127.0.0.1:8080")
addr = "tailscale"                # 監聽位址："tailscale" (自動偵測 IP) | "127.0.0.1" | "0.0.0.0"
accept_master_token = true        # false：Web 版只接受已配對的裝置

[listen]
# 遠端 TCP 監聽 (僅限全域設定；亦可在 TUI :settings 的「Web & 系統」分頁設定，重啟 daemon 後生效)
# `ertangle daemon --listen / --token-file / --insecure-listen-public` 旗標優先於此區段
addr = "tailscale"                # "tailscale[:port]" (預設連接埠 7420) | "127.0.0.1:7420" | "0.0.0.0:7420"
# enabled = false                 # 設為 false 可保留 addr 但停用監聽
# token_file = "~/.config/ertangle/remote.token"  # 權限需為 0600 或 0400；未設定則使用預設 remote.token
# allow_public = false            # 綁定非 loopback、非 Tailscale 位址時必須為 true (僅限專用私有網路)

[remotes]
# 多主機聚合 (僅限全域設定；欄位：addr、token_file、token_env、enabled、default_cwd、auto_connect)
workstation = { addr = "100.64.0.5:7420", token_file = "~/.config/ertangle/workstation.token", default_cwd = "/srv/work" }
gpu-box = { addr = "100.64.0.8:7420", token_env = "GPU_BOX_TOKEN", enabled = true, auto_connect = false }  # auto_connect (預設 true)：false 表示保持未連線，直到在 :remotes 手動連線

[limits]
session_usd = 5.0                 # 單一 Session 的最大 USD 預算
session_tokens = 12000000         # 不回報 USD 的 Agent 的 token 上限 (輸入 + 輸出)；0 表示停用
tree_usd = 15.0                   # 父子 Session 樹狀結構的最大 USD 預算
warn_percent = 80                 # 警告門檻百分比
max_children = 5                  # 每個父 Session 的最大並行子 Session 數量
max_depth = 3                     # 子 Agent 衍生的最大階層深度

[handoff]
warn_percent = 90                 # 額度達 90% 時提示 :handoff 建議
auto = false                      # 額度耗盡時是否自動交接 (預設 false)
fallback = ["codex", "claude:sonnet"]

[auto_compact]
enabled = true                    # Session 閒置且上下文用量達門檻時自動送出 /compact
threshold_percent = 80            # 觸發門檻百分比 (限制在 10..=95)
max_tokens = 0                    # 選用的絕對 token 上限 (預設 0 = 停用，僅依百分比；非零值最低限制為 20000)

[collab]
instructions = true               # 將 ertangle 協作規範注入 Agent 系統提示詞
delegation = "balanced"           # Coordinator 委派策略："conservative" | "balanced" | "proactive"
token_hints = false               # 注入精簡的工具批次呼叫與輸出限制提示
extra = "Follow guidelines in CONTRIBUTING.md closely"

[playbooks.tdd]
# 內建劇本：coord-review、tdd-pair、dual-review。同名設定會覆寫內建劇本，
# 設定 enabled = false 則可隱藏該內建劇本。
description = "TDD 團隊 (Coordinator + 測試 Worker + 實作 Worker)"
enabled = true
[[playbooks.tdd.sessions]]
label = "coord"
kind = "claude"
role = "coordinator"
prompt = "Coordinate the team to achieve: {{goal}}"
[[playbooks.tdd.sessions]]
label = "reviewer"
kind = "opencode"
role = "reviewer"
worktree = true

[review]
mode = "off"                      # "off" | "on_review" | "on_task_done" | "on_turn_with_diff"
spawn_if_missing = true           # 專案中沒有執行中的 Reviewer 時，自動建立臨時的 Reviewer
auto_archive_ephemeral = true     # Daemon 建立的 Reviewer 在提交審查結果後自動封存
read_only_sandbox = true          # 自動建立的 Reviewer 在唯讀 OS 沙箱中執行 (專案設定無法弱化)
gate_merge = true                 # auto_merge_queue 合併 worker 分支前須取得 approve 結果
max_rounds = 2                    # request_changes 退回修改的輪數上限 (限制在 1..=5)
prefer_different_agent = true     # 自動審查時優先選擇與寫碼 worker 不同的 Agent 進行異質審查
focus = []                        # 審查重點提示，例如 ["correctness", "security"]

[git]
# Git 與 Worktree 設定 (基於安全性僅讀取全域設定檔)
pre_merge_command = "cargo test"  # 合併前驗證指令；非零結束碼會中止合併
auto_resolve_conflicts = true     # MCP/CLI 合併：自動解決簡單衝突，否則交由 worker 處理
```

> [!TIP]
> 若 `<repo>/.ertangle/instructions.md` 存在 (上限 8 KB)，其內容會在初始化時附加至 Agent 的系統提示詞中。
>
> **Session token 上限**：回報不出 USD 成本的 Agent (例如 antigravity) 改以 token 用量 (輸入 + 輸出) 計算單一 Session 上限，優先順序為 `[roles.<role>] session_tokens` > `[limits] session_tokens` > 內建預設值。Worker 的內建預設值為 12,000,000 tokens (達 `warn_percent` 時先提示，超過即中止)，其他角色預設不限制；設為 `0` 表示停用。專案設定只能調低此上限，不能調高或停用。
>
> **專案層級覆寫範圍**：`<repo>/.ertangle/config.toml` 可覆寫 `[defaults]` (含 `worker_order`、`agent`、`role`、`permission`)、`[agents.*]`、`[roles.*]`、`[collab]`、`[handoff]`、`[auto_compact]`、`[agent_spawn]` (`shared_cargo_target`、`shared_worktree_deps`、`symlink_paths`)、`[git]` (`merge_strategy`、`auto_merge_queue`)、`[review]` 與 `[playbooks]`，並可調降 `[limits]` 上限。安全與本機設定 (`agent_spawn.worktree`、`max_effort`、`allowed_models`、`confirm`、`notify_command`、`pre_merge_command`、`[tui].theme`、`[tui].theme_colors`、`[tui].hidden_projects`、`[web]`、`[listen]`、`[power]`、`[sandbox]`、`[remotes]`、`[sessions]`) 維持僅限全域。在 TUI 的 `:settings` (`Space ,`) 內按 `s` 即可直接切換全域與專案設定。

### TUI 主題 (`[tui]`，僅限全域設定)

`[tui].theme` 用來選擇目前主題，預設值為 `"amber"` (Zinc 單色骨架搭配暖橘強調色，且 `bg = Reset`，會繼承終端機背景)。內建預設主題包含：`amber`、`monochrome`、`tokyo-night`、`catppuccin-mocha`、`light` (明確淺色背景) 與 `ansi` (16 色相容，不需 TrueColor)。

你可以用 `[tui.theme_colors]` 覆寫任一語意色票。顏色值支援 `"#rrggbb"`、`"#rgb"`、`"reset"` / `"none"` / `"transparent"`、ANSI 色名 (例如 `"yellow"`、`"dark_gray"`、`"light_cyan"`)，或索引色 (`"ansi(208)"` / `"208"`)。`project_palette` 則接受以逗號分隔的顏色清單。

可用語意色票一覽：

| 色票名稱 | 用途說明 |
| --- | --- |
| `bg` | 整體背景色 (`"reset"` 會繼承終端機透明度；`light` 等淺色主題會填滿明確底色) |
| `surface` | 浮層背景、搜尋非目前符合項底色，以及強調徽章的反差前景色 |
| `border` | 一般視窗與彈窗的外框顏色 |
| `border_focused` | 目前焦點視窗的外框顏色 |
| `rule` | 區塊之間的水平分隔線 (`─`) |
| `underline` | 分頁列底下的非作用中底線 |
| `title` | 面板標題與重點區段標題 |
| `text` | 主要文字 (Sessions 名稱、輸入區、清單主要項目、Agent 一般回覆) |
| `body` | 說明面板內文、設定說明與次要段落文字 |
| `label` | 區塊小標 (`▎…`)、次標題、捲軸滑塊 (`┃`) |
| `muted` | 輔助提示、底部快速鍵列、思考過程 (`· …`)、非作用中分頁 |
| `dim` | 折疊項目、停用狀態與低權重輔助符號 |
| `accent` | 主強調色 (active tab 底線、說明左欄快速鍵、作用中頁籤與重要強調標籤) |
| `accent_secondary` | 次強調色 (匯流排訊息 `💬`、遠端主機與輔助標籤) |
| `success` | 成功 / 完成 / 連線中狀態指示 |
| `warn` | 警告 / 等待核准 / 高用量警示、搜尋目前符合項底色 |
| `error` | 錯誤 / 失敗 / 斷線 / 超限警示 |
| `info` | 一般資訊提示、連結與狀態徽章 |
| `diff_add` | Diff 新增行 (`+`) |
| `diff_del` | Diff 刪除行 (`-`) |
| `diff_hunk` | Diff 區塊標頭 (`@@ ... @@`) |
| `code` | 行內程式碼與程式碼區塊內容 |
| `user_prompt` | 逐字稿中你輸入的訊息 (`❯ ...`)；未指定時自動沿用 `success` |
| `peer_prompt` | 逐字稿中其他 agent 傳來的訊息 (`❯[name] ...`)；未指定時自動沿用 `warn` |
| `project_palette` | 多專案區分色組 (側邊欄專案標籤與色條)；在 `[tui.theme_colors]` 中以逗號分隔 |

若要建立可重複使用的自訂主題，請建立 `~/.config/ertangle/themes/<name>.toml` (檔名主幹即為 `:theme` 與設定面板使用的主題名稱)。可選的 `base = "<preset>"` 會繼承指定的內建預設主題；色票欄位可放在頂層或 `[colors]` 區段中 (`[colors]` 衝突時優先)。未知欄位、無效顏色或找不到檔案時，都會安全退回預設值。

```toml
# ~/.config/ertangle/themes/my-amber.toml
base = "amber"                     # 繼承內建預設主題 (預設：amber)

[colors]
accent = "#ffb86c"
border_focused = "#ffb86c"
project_palette = "#ffb86c, #8be9fd, #50fa7b, #f1fa8c, #bd93f9, #ff79c6"
```

### 自動程式碼審查 (`[review]`)

預設停用，未啟用時不會額外消耗 token。

| `mode` | 行為 |
| --- | --- |
| `off` | 任務轉為 `review` 時，只通知已在執行中的 Reviewer。 |
| `on_review` | 任務進入 `review` 時交給執行中的 Reviewer；若沒有且啟用 `spawn_if_missing`，則建立臨時的 Reviewer。 |
| `on_task_done` | 任務標為 `done` 且 worker 有非空的 diff 時，會停在 `review` 直到核准。 |
| `on_turn_with_diff` | 非 Reviewer 的 session 閒置且有新的 git 變更時，請求建議性質的審查。 |

Reviewer 透過 `ertangle_review_submit` 回覆：`approve` 放行任務 (及合併關卡)；`request_changes` 將任務退回給 worker，超過 `max_rounds` 後任務標為 `blocked` 並往上回報；`comment` 僅供參考。`[roles.reviewer]` 的 `agent` 與 `model` 用來指定偏好的 Reviewer Agent 與模型；若未設定，或指定的 Agent 無法使用 (未安裝、驗證狀態無法排程，或額度已達或超過警告門檻)，會自動回退至 worker 設定 (`[defaults].worker_order` 與該 Agent 的 `[agents.<name>].model`)。啟用 `prefer_different_agent = true` (預設值) 時，自動審查會優先挑選或沿用與產出 diff 的 worker 不同的 Agent 進行異質審查，僅在已設定的候選池中沒有其他可用 Agent 時才退回同家 Agent。自動建立的 Reviewer 亦受一般的 `[limits]` 與額度檢查限制；若受阻會回報 `REVIEW_SKIPPED`。

**設定分層**：`<repo>/.ertangle/config.toml` 可覆寫所有 `[review]` 項目，但 `read_only_sandbox` 只能收緊 (專案設定無法將全域的 `true` 改回 `false`)。`mode`、`spawn_if_missing`、`gate_merge`、`max_rounds`、`prefer_different_agent` 與 `[roles.reviewer]` 的 `agent` / `model` 也可在 TUI 的 `:settings` 中修改 (並支援專案層級覆寫)。

---

## 環境變數

| 變數名稱 | 預設值 | 說明 |
| --- | --- | --- |
| `XDG_RUNTIME_DIR` | `/tmp/ertangle-$USER/` | 存放 Daemon Unix Domain Socket 的目錄 |
| `XDG_STATE_HOME` | `~/.local/state/` | 持久化事件紀錄檔路徑 (`$XDG_STATE_HOME/ertangle/events.jsonl`) |
| `ERTANGLE_LOG` | `warn` | 追蹤日誌過濾層級 (例如：`ERTANGLE_LOG=debug`) |
| `ERTANGLE_TOKEN` | — | 遠端 Daemon 連線驗證用 Token |
| `ERTANGLE_REMOTE` | — | 預設遠端 Daemon 位址 (等同於 `--remote`) |

---

## 權限政策與安全性

- 跨 Agent 統一旗標 `--permission <ask|auto|bypass>`：
  - `ask`：工具呼叫須在 TUI 中手動核准 (`a` 允許一次 / `A` 永遠允許 / `d` 拒絕)。
  - `auto` (預設)：安全的操作會自動核准。
  - `bypass`：跳過權限確認。
- **政策引擎**：透過 `~/.config/ertangle/policy.toml` 與 `.ertangle/policy.toml` 設定，依序套用 `deny` (黑名單) → `allow` (白名單) → Session 政策。
- **Claude 逐項權限核准轉發**：在非 `bypass` 模式下掛載 `--permission-prompt-tool mcp__ertangle__ertangle_approve --permission-prompts host`，讓 Claude 的工具呼叫經由 `policy.toml` 與 TUI `ask` 提示進行審核。
- **全面機密遮罩**：所有 MCP 工具輸出 (`ertangle_inbox`、`ertangle_wait`、`ertangle_ask`、`ertangle_diff` 等) 與事件日誌皆會將敏感憑證 (`sk-...`、`ghp_...`、`AKIA...` 等) 遮罩為 `<REDACTED>`。

### 外層 OS 沙箱 (`[sandbox]`)

`ertangle` 支援透過作業系統層級的沙箱 (Linux `bwrap` / macOS `sandbox-exec`) 統一包裝所有啟動的 Agent 處理程序 (`claude`、`codex`、`antigravity`、`copilot`、`opencode` 等)，不仰賴各 Agent 自身是否實作沙箱。可在 `~/.config/ertangle/config.toml` 或 TUI `:settings` (`Space ,`) 切換，**專案層級的 `.ertangle/config.toml` 無法覆寫或弱化此設定**：

- **三種模式 (`mode`)**：
  - `off` (預設)：不套用外層 OS 沙箱。
  - `workspace_write` (日常開發推薦)：整個檔案系統 `/` 以唯讀掛載，僅允許寫入該 Session 所屬的 **Git worktree**、Agent 自身的狀態目錄 (如 `~/.claude`、`~/.codex`、`~/.gemini` 等)、`CARGO_TARGET_DIR`、`ertangle` 的 `runtime_dir` (Daemon Socket)、`tmpfs` `/tmp`，以及 `extra_rw_paths` 指定的路徑。
  - `read_only`：連 worktree 也設為唯讀，僅允許寫入 Agent 狀態目錄與 `/tmp`，適合純程式碼審查、安全稽核或唯讀研究任務。
- **敏感目錄遮蔽與網路控制**：
  - 啟用 `workspace_write` 或 `read_only` 時，系統會預設將 `$HOME` 下的 `.ssh`、`.aws`、`.gnupg`、`.kube` 以空的 `tmpfs` (Linux) 或 `deny file-read*` (macOS) 遮蔽，避免誤讀私鑰或雲端憑證；若確實需要存取 (例如在沙箱內以 SSH 推送程式碼)，可將該路徑加入 `extra_rw_paths`。
  - 設定 `allow_network = false` 可切斷沙箱內的網路存取 (Linux 使用 `bwrap --unshare-net`)。
- **跨專案協作與多 Agent 運作**：
  - 因為 Daemon 的 `runtime_dir` Socket 在白名單內，沙箱內的 Agent 仍可透過 `ertangle_send`、`ertangle_ask`、`ertangle_peers` 與其他專案的 Coordinator / Worker 正常溝通。
  - 每個專案的 Session 只對自己所屬的 `worktree` 有寫入權限，因此 A 專案的 Agent 無法直接改寫 B 專案的檔案，跨專案修改應透過 B 專案自己的 Coordinator / Worker 協調執行。
- **Linux 巢狀沙箱注意事項**：
  - 在外層 `bwrap` 沙箱內無法再建立巢狀 user namespace。`codex` adapter 會在偵測到外層沙箱啟用時自動將內部設為 `danger-full-access` 以避免雙重 `bwrap` 衝突；使用 `antigravity` (`agy`) 時，其內建終端機沙箱無法在 `bwrap` 內巢狀啟動，需以不套用內層沙箱的方式執行指令 (仍受外層 `ertangle` 沙箱保護)。

---

## 遠端連線、多主機聚合與 Web PWA

### Tailscale 與自動重連

- 使用 `ertangle daemon --listen tailscale` 啟動，會自動綁定 Tailscale IPv4 位址 (`tailscale ip -4`) 並於 `~/.local/state/ertangle/remote.token` (`0600`) 產生驗證 Token。
- 執行 `ertangle daemon info` 可印出本機 / Tailscale 位址、Token 路徑，以及可直接複製貼上的連線指令。
- 筆電休眠或網路切換後，TUI 會以指數退避 (Exponential Backoff) 自動重新連線，並無縫補齊遺漏的事件。

### 多主機聚合

在全域 `config.toml` 設定 `[remotes.<name>]`，或直接執行 `ertangle --remote workstation:7420 --remote gpu-box:7420`。

- 在 TUI 的 `:remotes` 按 `a` 新增遠端：`Enter` 只在本次執行有效，`Ctrl+S` 寫入全域 `config.toml`；按 `x` 移除已儲存的遠端。
- 貼上的 token 會存成 `~/.config/ertangle/tokens/<name>.token` (權限 0600)，設定檔只記錄 `token_file` 路徑。
- 多主機側邊欄按 `S` 或執行 `:sidebar [scope|hosts]` 切換：**Scope** (預設) 套用專案 × 主機篩選，跨主機聚合同一個邏輯專案 (依 `project_map`，找不到時改用目錄名稱)；**Host Tree** 顯示完整的 `Host → Project → Session` (含離線主機)。以 `H` 或 `:host <target|all>` 篩選主機。

| `[remotes.<name>]` 欄位 | 預設值 | 說明 |
| --- | --- | --- |
| `addr` | (必填，`via = "reverse"` 除外) | 遠端位址 `host:port` |
| `via` | — | `"reverse"`：該主機沒有監聽，只能透過它主動與本機維持的連線到達 (由配對寫入) |
| `token_file` / `token_env` | — | token 的檔案路徑或環境變數名稱 |
| `enabled` | `true` | 是否啟用此遠端 |
| `auto_connect` | `true` | `false` 表示保持未連線，直到在 `:remotes` 手動連線 |
| `default_cwd` | — | 在該主機建立新 session 的工作目錄；TUI 不會改用本機專案路徑 |

### 配對主機

配對讓兩台機器取得彼此專屬的金鑰，不需複製 `remote.token`。

1. 在要連過去的機器 (B) 開啟遠端監聽：`ertangle daemon --listen tailscale`。本機 (A) 只有在需要讓 B 主動連過來時才要監聽。
2. 在本機 (A) 執行 `ertangle xhost pair <名稱> <host:port>`，或在 TUI 執行 `:remotes <名稱> <host:port>`。
3. 輸入 B 畫面顯示的 6 位數配對碼 (60 秒內有效，輸入錯誤即作廢，需重新開始)。

配對一次即雙向可用：兩台機器都會儲存對方，任一端都能傳送與回覆訊息、啟動與終止 worker、取回分支。B 上已開啟的 TUI 會立即顯示新主機。

**沒有監聽的機器** (只對外撥接的筆電)：A 會與每台已配對主機維持一條連線，B 的請求沿這條連線送回，因此 B 上 worker 的回報與訊息仍能送達。B 儲存 A 時寫入 `via = "reverse"`，沒有位址。

- 只在 A 上線時有效；否則 B 傳送會立即失敗 (不排隊)。
- B 的 TUI 無法把 A 當成遠端主機開啟。
- 存取規則與直接連線相同，任一端撤銷或忘記都會關閉連線。
- 若任一端的版本不支援此功能，就只有 A 能連到 B，配對結果會註明。

完整控制權預設開啟且雙向適用 (若不想讓對方取得，請在配對前於該機器上關閉)：可直接從 TUI 遙控對方，跨主機 spawn 也不再詢問同意 (`bypass` 仍一律拒絕，`max_spawn_permission` 仍生效)。關閉時，配對金鑰只能用來轉送訊息、傳輸分支與提出 spawn 要求。

- 全部新配對：`ertangle xhost full-control on|off`、`:xhost full-control on|off`，或設定面板的「跨主機」區段。
- 單一主機：`ertangle xhost peer <主機> full-control on|off`，或 `:remotes` 的「連入」分頁按 `f`。

變更不需重啟 daemon；收回完整控制權會立即中斷該主機的連線。

| 設定 (`[cross_host]`，僅限全域) | 預設值 | 說明 |
| --- | --- | --- |
| `pair_full_control` | `true` | 新配對的主機是否取得完整控制權 |
| `allow_unauthenticated_pairing` | `true` | 是否接受配對要求 (僅在遠端監聽開啟時可觸及) |
| `peers.<主機>.full_control` | 配對時依 `pair_full_control` 設定 | 單一主機的完整控制權 |

> [!WARNING]
> 完整控制權等同 `remote.token`。請只與你信任的機器配對，並保持傳輸加密開啟。

以較舊版本配對的主機維持僅限轉送。重新配對會解除該主機的撤銷狀態。

### 手機 / Web 配對

1. 啟用 Web 版：`:web on [addr]`、設定面板 (`Space ,`)，或 `ertangle daemon --web tailscale`。
2. 按 `Space w`、執行 `:web qr` 或 `ertangle web qr` 顯示 QR Code (`:web copy` 則複製連結)。連結 5 分鐘內有效、限用一次；在 QR 視窗按 `r` 重新產生。
3. 手機開啟連結並輸入裝置名稱。

- 列出裝置：`ertangle web devices`，或 `:remotes` 的「連入」分頁。
- 撤銷裝置：`ertangle web revoke <名稱|id>`，該裝置開啟中的連線會立即中斷。

| 設定 (`[web]`，僅限全域) | 預設值 | 說明 |
| --- | --- | --- |
| `enabled` | 設定了 `addr` 即啟用 | 是否啟用 Web 版 |
| `addr` | — | 監聽位址：`tailscale`、`127.0.0.1`、`0.0.0.0` 等 |
| `port` | `7421` | 連接埠 |
| `accept_master_token` | `true` | `false` 表示只接受已配對的裝置，拒絕遠端 token |

已配對的裝置擁有完整控制權，且 Web 版使用未加密的 HTTP，建議只在 Tailscale 等私有網路上使用。Web 版內建於執行檔，支援權限核准、互動式提問、斜線指令面板、`!` shell 指令、檔案與圖片預覽，以及 Diff 審查與合併。

### 傳輸加密

遠端 TCP 連線預設以 [Noise Protocol](https://noiseprotocol.org/) 加密，一般不需要任何操作。

- 查看本機公鑰：`ertangle xhost status`。
- 只有需要與不支援加密的舊版 daemon 互連時，才執行 `ertangle xhost encryption allow`；之後以 `ertangle xhost encryption require` 改回。也可在設定面板的「跨主機」區段切換。

| 設定 (`[remote]`，僅限全域) | 預設值 | 說明 |
| --- | --- | --- |
| `require_encryption` | `true` | 入站與出站都拒絕明文連線 |

**主機名稱**：已配對主機以金鑰識別，機器改名不會讓配對失效。畫面上的名稱是配對時決定的本機別名 (你輸入的名稱，或對方宣告的名稱；若已被其他主機使用則加上 `-2` 等後綴)。對方宣告的名稱不同時，主機清單會一併顯示；可用 `ertangle xhost rename <舊名> <新名>`、`:xhost rename`，或在 `:remotes` 的「連入」分頁按 `n` 改名。

**釘選公鑰 (pinned key)**：配對時雙方會記住對方的公鑰，之後只接受持有相同金鑰的主機。以較舊版本配對的主機，會在第一次加密連線時釘選。已釘選的公鑰不會自動覆寫；若對方更換金鑰 (例如 state 目錄被清除)，連線會失敗，請重新配對。公鑰已釘選的主機也無法只憑 token 連入。

注意事項：

- `require_encryption = false` 時，尚未釘選公鑰的對端若以明文回應，token 會以明文送出，且路徑上的攻擊者可以偽造這種回應。所有主機升級後請改回 `true`。
- Web 版與本機 Unix socket 不加密。
- 加密不會隱藏連線的存在、時間與流量大小。

### 遠端 spawn 與權限

接收端預設拒絕跨主機存取。在接收端 (B) 執行：

```bash
ertangle xhost allow [path] --spawn   # 允許存取專案 (預設為目前的 git 根目錄) 並開啟遠端 spawn
ertangle xhost perm ask               # 選用：限制遠端 worker 的權限 (ask 或 auto)
```

TUI 對應指令為 `:xhost allow`、`:xhost spawn on|off` 與 `:xhost perm`。發送端 (A) 以 `ertangle_spawn` 或 `ertangle spawn --project project@host` 啟動 worker。`@host` (不指定專案) 代表該主機上與你目前專案同名的專案；若 `project_map` 有你目前專案的對應，則以對應為準。

在其他主機啟動的 worker 可以用 `ertangle kill <id>` 終止；各主機只能終止自己啟動的 worker。終止後仍可用 `ertangle_diff` / `ertangle_merge` 檢視與合併；`ertangle rm <id>` 會停止追蹤。

僅限轉送的已配對主機若要 spawn 到未開放的專案 (或遠端 spawn 未開啟)，B 會詢問：允許本次、總是允許此專案，或拒絕；無人回應即拒絕。完整控制權主機不會詢問。

B 無法確定發送端指的是哪個專案時，會詢問 B 的使用者 (完整控制權主機也一樣)：

- **名稱不完全相符**：只找到名稱相近的專案時，列出候選與「拒絕」，不會自動套用。
- **找不到專案**：若發送端要求的是自己目前的專案，且該專案有 git `origin` 遠端，B 會詢問是否 clone 到 `<clone_dir>/<專案名稱>`。同意後執行 `git clone`、將該目錄加入 `allow_projects`，再啟動 worker；這不會開啟 `allow_spawn`。網址中的帳號密碼與查詢參數不會傳送，B 需有自己的 git 存取權限 (不會跳出密碼提示)。目標目錄已存在時回報錯誤，不會覆寫。

| 設定 (`[cross_host]`，僅限全域) | 預設值 | 說明 |
| --- | --- | --- |
| `allow_projects` | `[]` | 可接收跨主機訊息、傳輸與 spawn 的專案根目錄 |
| `allow_spawn` | `false` | 是否允許遠端主機啟動 worker |
| `max_spawn_permission` | `"auto"` | 遠端 worker 的權限上限 (`bypass` 一律拒絕) |
| `project_map` | `{}` | 本機專案 (根目錄路徑或名稱) 在各主機上的路徑 |
| `clone_dir` | `~/ertangle-projects` | 同意 clone 缺少的專案時，放置的上層目錄 |

```toml
[cross_host]
allow_projects = ["/srv/api"]

[cross_host.project_map.api]
gpu = "/srv/api"
```

### 與遠端 worker 互傳訊息

在其他主機啟動的 worker (含 scratch) 會記得啟動它的 session：`ertangle_whoami` 的 `parent` 顯示為 `標籤@主機`，worker 可用 `ertangle_send` 傳給該位址 (或 `parent`)，或在 `ertangle_task_update` 帶上 `report`。這不是本機的父子關係，worker 不會繼承預算或權限。

反方向也一樣：發起端以 `ertangle_send` 傳給 worker 的 session id、標籤或 `標籤@主機` 即可，不需指定專案。

回報要能送達，worker 所在主機必須有發起端的 `[remotes]` 項目：可撥接的位址，或發起端上線期間的 `via = "reverse"`。雙方以各自的金鑰配對時，啟動者與 worker 之間的訊息直接送達，不受 `allow_projects` 限制；只用共享 token 時，仍須通過一般的專案名稱解析與 `allow_projects` 檢查。

### Scratch session (不需要專案)

只是想借用另一台機器的 agent (例如 opencode 搭配 ollama) 處理不需要程式碼的工作時，用 scratch session。它在 `<state dir>/scratch/<session id>/` 的拋棄式目錄執行，沒有 worktree、分支或合併。

```bash
ertangle spawn --scratch --project @gpu --prompt "摘要附件" -a notes.md   # 或 --project scratch@gpu
ertangle kill <id>                                                        # 結束並清除
```

不指定主機的 `ertangle spawn --scratch` 在本機執行；agent 則使用 `ertangle_spawn` 的 `scratch: true`。附件會複製到該目錄的 `attachments/`，成果請用訊息或檔案傳輸帶回；`ertangle_diff` / `ertangle_merge` 不適用。

`rm` 或 `kill` 會刪除目錄與對話紀錄 (遠端 session 亦同)；自行結束的 session 在 `scratch_ttl_hours` 後清除。在其中啟動的子 session 與接手的 session 共用目錄，最後一個結束後才刪除。對話內容不寫入事件紀錄檔，因此 daemon 重啟後不保留；匯流排訊息、任務與稽核紀錄照常保存，agent 工具自己的對話紀錄也不在清除範圍。

接收端的 `allow_scratch` 關閉時會詢問使用者 (允許本次、總是允許 scratch，或拒絕)；完整控制權主機不詢問。權限上限與其他遠端 spawn 相同。未取得完整控制權的主機，其附加的 agent 命令列參數會被忽略。

> [!NOTE]
> Scratch 目錄不是沙箱：agent 仍能以你的使用者身分存取其他檔案。需要隔離時請啟用 [`[sandbox]`](#外層-os-沙箱-sandbox)。

| 設定 (`[cross_host]`，僅限全域) | 預設值 | 說明 |
| --- | --- | --- |
| `allow_scratch` | `false` | 已配對主機啟動 scratch session 時是否免詢問 |
| `scratch_max_sessions` | `4` | 同時執行的 scratch session 上限 |
| `scratch_max_mb` | `2048` | 所有 scratch 目錄的容量上限；超過時拒絕新的 session 並提醒執行中的 session |
| `scratch_ttl_hours` | `24` | 已結束的 scratch session 保留時數 |

### 訊息、檔案傳輸與合併

跨主機位址寫成 `project@host:target`，主機必須先登記在 `[remotes]`。`ertangle ask` / `ertangle_ask` 與 `send` 使用相同的位址。

- **回覆**：遠端寄件者顯示為 `label@host`，直接傳給該值即可回覆。配對後不需其他設定。
- **對應的專案**：未設定 `project_map` 時，使用對方主機上的同名專案。取得完整控制權的主機可連到該主機已知的任何專案；其他主機僅限 `allow_projects` 內的專案。
- **合併**：遠端 worker 提交後，用 `ertangle_diff` / `ertangle_merge` 取回其分支並檢視、合併。
- **傳輸限制**：只傳送已提交的分支；與接收端沒有共同祖先會被拒絕。中斷的傳輸可續傳，接收端不會改動工作目錄。
- 主機離線時訊息立即失敗，不排隊也不重試。不支援廣播，任務板也不跨主機同步 (僅能以 `task@host` 引用)。

| 設定 (`[cross_host]`，僅限全域) | 預設值 | 說明 |
| --- | --- | --- |
| `host_name` | 機器主機名稱 | 本機對外的名稱 |
| `max_hops` | `4` | 訊息最多轉送次數 (防止迴圈) |
| `rate_limit_per_min` | `30` | 每個遠端主機每分鐘訊息上限 (收發皆限) |
| `max_transfer_bytes` | 500 MB | 單次傳輸大小上限 |
| `staging_cap_bytes` | 2 GB | 接收端暫存空間上限 |
| `staging_dir` | `<state dir>/xfer` | 暫存目錄 |
| `xfer_retry_attempts` | `5` | 自動重試次數，超過後需手動續傳 |
| `staging_ttl_hours` | `24` | 傳輸停滯多久後清除暫存 |

### 管理與撤銷

| 操作 | CLI | TUI `:remotes`「連入」分頁 |
| --- | --- | --- |
| 清單 | `ertangle xhost hosts` | `Tab` 切換分頁，`r` 重新整理 |
| 撤銷 / 解除 | `ertangle xhost revoke\|unrevoke <主機>` | `v` |
| 完整控制權 | `ertangle xhost peer <主機> full-control on\|off` | `f` |
| 忘記 (須重新配對) | `ertangle xhost forget <主機>` | `x`，再按 `y` 確認 |

撤銷與忘記會在執行指令的機器上同時切斷雙向：撤銷也會停用已儲存的 `[remotes]` 項目 (解除撤銷時重新啟用)，忘記則會刪除它。若要清除對方的紀錄，請在對方機器上執行相同操作。撤銷與忘記會立即中斷該主機的連線。忘記只刪除配對時產生的 token 檔，手動指定的 `token_file` 會保留。Web 版的「審核」頁只提供撤銷。跨主機活動可用 `ertangle replay --xhost` 查詢。

使用共用 `remote.token` 的主機沒有專屬金鑰，只能以它宣稱的名稱辨識；持有 token 的人可以改用其他名稱。要徹底阻擋，請更換 `remote.token`。

---

## 開發與 Commit 前驗證

```bash
make setup-hooks   # 安裝 .git/hooks/commit-msg (worker worktree 僅做輕量檢查)
make pre-commit    # 執行 cargo fmt、cargo clippy --all-targets -- -D warnings 與 i18n-check
```
