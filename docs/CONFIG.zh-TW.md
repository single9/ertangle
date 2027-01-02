# 設定檔、安全政策、遠端連線與 Web 版指南

[English](CONFIG.md) | [繁體中文](CONFIG.zh-TW.md)

`config.toml`、`policy.toml`、環境變數、遠端 / Tailscale 多主機架構，以及行動版 Web PWA 的完整設定參考。

---

## 設定檔 (`config.toml`)

`ertangle` 會將全域設定 (`~/.config/ertangle/config.toml`) 與專案層級覆寫設定 (`<repo>/.ertangle/config.toml`) 合併套用：

```toml
[tui]
layout = "two"                    # 預設版面配置："two" | "three" | "tabs"
language = "auto"                 # 僅限全域設定：介面語言，"auto" (依系統語系) | "zh-TW" | "en"
theme = "mint"                    # 僅限全域設定：TUI 主題預設或自訂主題名稱 (見下方「TUI 主題」)
notify = ["bell", "command"]      # 通知方式："bell" | "osc9" | "command"
notify_command = "notify-send ertangle \"$ERTANGLE_NOTIFY_TEXT\""
notify_min_turn_secs = 10         # 短於此秒數門檻的回合不發送通知
prompt_times = true               # 顯示每則 prompt 的送出時間與回合花費時間
hidden_projects = []              # 僅限全域設定：從 TUI 專案選擇器隱藏的專案路徑 (透過 Ctrl-D / Delete 管理)

# [tui.theme_colors]              # 僅限全域設定：逐項覆寫語意色票 (會套用在預設 / 檔案之後)
# accent = "#ea9a66"
# muted = "dark_gray"

[power]
# 僅限全域設定 (專案層級設定檔無法啟用)，亦可在 TUI :settings 中切換
keep_awake = false                # Daemon 執行期間保持系統喚醒 (macOS 使用 caffeinate，Linux 使用 systemd-inhibit)

[update]
# 僅限全域設定，見下方「新版本檢查」
check = true

[sandbox]
# 僅限全域設定 (專案層級設定檔無法覆寫或弱化)，亦可在 TUI :settings 中切換
mode = "off"                      # 外層 OS 沙箱："off" | "workspace_write" | "read_only" (Linux bwrap / macOS sandbox-exec)
allow_network = true              # 沙箱內是否允許網路存取 (預設 true)
extra_rw_paths = []               # 額外掛載為可讀寫的本機目錄路徑

[web]
# Web 版設定 (僅限全域設定，亦可在 TUI :settings 中切換)
enabled = true                    # 啟用 Web 版
port = 7421                       # 自訂連接埠：預設 7421 (或直接寫在 addr 中，例如 "127.0.0.1:8080")
addr = "tailscale"                # 監聽位址："tailscale" (自動偵測 IP) | "127.0.0.1" | "0.0.0.0"
accept_master_token = true        # false：Web 版只接受已配對的裝置

[listen]
# 遠端 TCP 監聽 (僅限全域設定，亦可在 TUI :settings 的「7: 連線」分頁設定，重啟 daemon 後生效)
# `ertangle daemon --listen / --token-file / --insecure-listen-public` 旗標優先於此區段
addr = "tailscale"                # "tailscale[:port]" (預設連接埠 7420) | "127.0.0.1:7420" | "0.0.0.0:7420"
# enabled = false                 # 設為 false 可保留 addr 但停用監聽
# token_file = "~/.config/ertangle/remote.token"  # 權限需為 0600 或 0400，未設定則使用預設 remote.token
# allow_public = false            # 綁定非 loopback、非 Tailscale 位址時必須為 true (僅限專用私有網路)

[hosts.workstation]
# 已配對的主機 (僅限全域設定，由 `ertangle hosts pair` 寫入，通常不需手動編輯)
public_key = "..."                # 對方已釘選的公鑰，也就是這台主機的身分
token_file = "~/.config/ertangle/tokens/workstation.token"
addr = "100.64.0.5:7420"          # 選填，省略表示只能透過它主動與本機維持的連線到達
enabled = true                    # false 會保留紀錄，但切斷連線並拒絕它
paired_at = 1767225600

[limits]
session_usd = 5.0                 # 單一 Session 的最大 USD 預算
session_tokens = 30000000         # 不回報 USD 的 Agent 的快取加權有效 token 上限 (uncached + cache_write + cache_read/10 + output)，0 表示停用
tree_usd = 15.0                   # 父子 Session 樹狀結構的最大 USD 預算
warn_percent = 80                 # 警告門檻百分比
max_children = 5                  # 每個父 Session 的最大並行子 Session 數量
max_depth = 3                     # 子 Agent 衍生的最大階層深度

[defaults]
# trusted_projects = ["/home/me/my-repo"]  # 僅限全域：完整套用專案設定的專案 (見「信任的專案」)

[handoff]
warn_percent = 90                 # 額度達 90% 時提示 :handoff 建議
auto = false                      # 額度耗盡時是否自動交接 (預設 false)
fallback = ["codex", "claude:sonnet"]

[auto_compact]
enabled = true                    # Session 閒置且上下文用量達門檻時自動送出 /compact
threshold_percent = 80            # 觸發門檻百分比 (限制在 10..=95)
max_tokens = 0                    # 選用的絕對 token 上限 (預設 0 = 停用，僅依百分比，非零值最低限制為 20000)
mid_turn = true                   # 執行中 Session 超過門檻時先要求檢查點，閒置後自動壓縮並恢復
idle_minutes = 0                  # 選用的暖快取閒置自動壓縮延遲分鐘數 (0 = 停用，非零值限制在 5..=58，超過 60 分鐘快取 TTL 後即略過，也可在 TUI :settings 調整)
idle_min_tokens = 150000          # 觸發閒置自動壓縮的最低 context token 數 (最低限制為 20000)
idle_roles = ["coordinator"]      # 適用閒置自動壓縮的角色清單 (預設僅限 coordinator)
cold_hint_min_tokens = 150000     # 在 TUI 與 Web UI 顯示冷快取提示的最低 context token 數 (最低限制為 20000，也可在 TUI :settings 調整)

[roles.coordinator]
auto_compact_max_tokens = 120000  # 依角色覆寫 [auto_compact].max_tokens (0 表示停用此角色的上限)

[roles.worker]
auto_compact_max_tokens = 250000  # 依角色覆寫 [auto_compact].max_tokens (亦可在 TUI :settings 調整)
# allowed_models = ["haiku", "sonnet"]  # 僅限全域設定：子 agent 建立的模型允許子字串清單 (空白 = 不限制，未指定模型視為不允許)
# blocked_models = ["opus"]             # 僅限全域設定：子 agent 建立的模型封鎖子字串清單 (未指定模型視為封鎖)

[collab]
instructions = true               # 將 ertangle 協作規範注入 Agent 系統提示詞
delegation = "balanced"           # Coordinator 委派策略："conservative" | "balanced" | "proactive"
inject_skill = false              # 在協作規範後附上 `ertangle-ade` skill 內文
token_hints = false               # 注入精簡的工具批次呼叫與輸出限制提示
extra = "Follow guidelines in CONTRIBUTING.md closely"

[sessions]                        # 僅限全域設定：封存的 session 可用 :resume 找回的保留範圍
archive_max = 100                 # 最多保留幾個封存的 session
archive_max_days = 30             # 結束超過這個天數的封存 session 會刪除
auto_title = true                 # 依第一則提示詞自動命名 session
prompt_suggestions = true         # 輸入框空白時建議下一則提示詞

[playbooks.tdd]
# 內建劇本：coord-review、tdd-pair、dual-review。同名設定會覆寫內建劇本，
# 設定 enabled = false 則可隱藏劇本，未寫 `sessions` 的同名設定沿用原本的成員。
# :settings 可切換 `enabled` 與修改 `description`，成員 (`sessions`) 在此編輯。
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

[review.suggest]
min_lines = 0                     # 觸發建議審查的新增與刪除總行數門檻 (0 表示停用)
paths = []                        # 觸發建議審查的 repo 相對路徑 glob，例如 ["crates/ertangle-daemon/**"]

[git]
# Git 與 Worktree 設定 (基於安全性僅讀取全域設定檔)
pre_merge_command = "cargo test"  # 合併前驗證指令，非零結束碼會中止合併
auto_resolve_conflicts = true     # MCP/CLI 合併：自動解決簡單衝突，否則交由 worker 處理
```

> **在 TUI 設定角色與模型限制**：`:settings` 可修改各角色的 `agent`、`model`、`effort`、`permission`、`read_only`、`allowed_models`、`blocked_models`，以及 `[agent_spawn] allowed_models`。三個模型清單僅限全域設定。專案設定檔為角色指定另一個 `agent` 時，不會沿用全域設定中該角色的 `model`，但全域設定沒有為該角色指定 `agent` 時仍會沿用。建立子 session 需要確認時，提示會指出是哪一個設定造成的 (例如 `roles.worker.blocked_models`)。

> **TUI 中的 Git、審查與協作設定**：`:settings` 也可編輯 `[git] pre_merge_command` (僅限全域)、`auto_merge_queue`、`auto_resolve_conflicts`，`[review] auto_archive_ephemeral`、`read_only_sandbox` (專案只能開啟)、`focus`，`[collab] extra`、`prompt_file` (僅限全域)，各角色的 `instructions`，以及 `[agent_spawn] shared_worktree_deps`、`symlink_paths`。在此輸入的文字只有一行，多行文字請直接編輯設定檔。專案範圍中，繼承自全域的清單項目會加上標記，只能在全域範圍刪除。專案的 `focus` 清單會取代全域清單，專案的 `symlink_paths` 則附加在全域清單之後。

> **在 TUI 設定上限與換手**：`:settings` 也可修改 `limits.max_depth`、`limits.session_tokens`、`roles.<role>.session_tokens` 與 `session_usd`、`agent_spawn.max_live_children` 以及 `[sessions]` (在面板中皆僅限全域設定，專案設定檔仍可手動調低各項上限)，另有依全域 / 專案範圍寫入的 `defaults.max_agent_permission`、`[handoff]`、`auto_compact.idle_min_tokens`、`auto_compact.idle_roles` 與 `roles.reviewer.auto_compact_max_tokens`。在專案範圍編輯清單時，會以目前生效的項目為起點。`idle_roles` 為空清單時，所有角色都不做閒置 compact。專案設定無法儲存空的 `handoff.fallback`：在專案範圍刪光項目後，會回到全域清單。與其他清單不同，這兩個清單中繼承來的項目可以直接在專案範圍刪除。

> **在 TUI 設定各 agent 與沙箱**：`:settings` 第 1 分頁可依選定的目標 agent 編輯 `[agents.<kind>]` (`bin`、`model`、`models`、`effort`、`args`、`env`、`allowed_tools`、`disallowed_tools`、`sandbox`)，第 8 分頁可編輯 `[sandbox] extra_rw_paths` (僅限全域，須為本機絕對路徑)。`env` 以 `KEY=VALUE` 格式編輯，專案設定會與全域逐鍵合併並覆寫同名鍵。專案的 `models`、`args`、`allowed_tools` 與 `disallowed_tools` 清單非空時會取代全域清單，清空後回到沿用全域設定。

> [!TIP]
> 若 `<repo>/.ertangle/instructions.md` 存在 (上限 8 KB)，其內容會在初始化時附加至 Agent 的系統提示詞中。
>
> **Session token 上限**：回報不出 USD 成本的 Agent (例如 antigravity) 改以快取加權有效 token (`uncached + cache_write + cache_read / 10 + output`) 計算單一 Session 上限，優先順序為 `[roles.<role>] session_tokens` > `[limits] session_tokens` > 內建預設值。Worker 的內建預設值為 30,000,000 tokens，其他角色預設不限制。設為 `0` 表示停用。專案設定只能調低此上限，不能調高或停用。
>
> **達到上限時**：用量達 `warn_percent` 時，會先請執行中的 Worker commit 目前的工作。達到上限後 ertangle 會停止該回合，Session 以 `⊘` 顯示，其任務轉為 `blocked`，並把用量與未提交的檔案數通知建立任務的 Coordinator。在 TUI 選取該 Session 按 `Enter`，或執行 `ertangle budget` 調高上限後，被中斷的回合會自動接續。這些上限也可以在 TUI 的 `Space ,` → 第 6 分頁 →「用量上限」調整。
>
> **專案層級覆寫範圍**：`<repo>/.ertangle/config.toml` 可覆寫 `[defaults]` (含 `worker_order`、`agent`、`role`、`permission`)、`[agents.*]`、`[roles.*]` (含 `auto_compact_max_tokens`)、`[collab]`、`[handoff]`、`[auto_compact]`、`[agent_spawn]` (`shared_cargo_target`、`shared_worktree_deps`、`symlink_paths`)、`[git]` (`merge_strategy`、`auto_merge_queue`、`auto_resolve_conflicts`)、`[review]` 與 `[playbooks]`，並可調降 `[limits]` 上限。與權限有關或會決定執行什麼程式的項目，只有[信任的專案](#信任的專案-defaults-trusted_projects僅限全域)才完整套用。安全與本機設定 (`defaults.trusted_projects`、`agent_spawn.worktree`、`max_effort`、`allowed_models`、`roles.<role>.allowed_models`、`roles.<role>.blocked_models`、`confirm`、`agent_spawn.auto_resume`、`agent_spawn.resume_after_quota`、`notify_command`、`pre_merge_command`、`[tui].theme`、`[tui].theme_colors`、`[tui].hidden_projects`、`[web]`、`[listen]`、`[power]`、`[update]`、`[sandbox]`、`[remotes]`、`[sessions]`) 維持僅限全域。在 TUI 的 `:settings` (`Space ,`) 內按 `s` 即可直接切換全域與專案設定。

### 信任的專案 (`[defaults] trusted_projects`，僅限全域)

專案的 `.ertangle/config.toml` 是跟著 repo 來的，所以只有你信任的專案才會完整套用。要信任目前開啟的專案，請在 `:settings` 分頁 8 開啟**信任此專案**。下方的**信任的專案**列出所有信任的路徑，每個路徑都包含底下的所有目錄與 worktree。請只信任自己的 repo，因為受信任的專案可以指定要啟動哪個程式當作 agent。

在未信任的專案中，下列項目只能比全域設定更嚴格：

| 設定鍵 | 專案仍可做的事 |
| --- | --- |
| `defaults.permission`、`roles.<role>.permission` | 設為比全域更嚴格的模式 |
| `defaults.max_agent_permission` | 調低上限 |
| `roles.<role>.read_only` | 開啟 |
| `agents.<kind>.disallowed_tools` | 在全域清單之外再新增工具 |
| `agents.<kind>.sandbox` | 設為更嚴格的模式，全域未設定時只能設為 `read-only` |
| `handoff.auto`、`git.auto_merge_queue`、`git.auto_resolve_conflicts` | 關閉 |
| `review.gate_merge` | 開啟 |
| `review.mode` | 啟用審查或設為 `on_task_done`，不能關閉審查，也不能取代 `on_task_done` |
| `limits.max_children`、`limits.warn_percent` | 調低。全域未設定時，分別以 `agent_spawn.max_live_children` 與 80% 為上限 |
| `defaults.role`、`agents.<kind>.bin`、`args`、`env`、`allowed_tools`、`handoff.fallback` | 無，一律採用全域設定 |

會放寬全域設定的值會被忽略，你啟動新 session 時會顯示被忽略的項目。在 `:settings` 的專案範圍也無法寫入這些值。

### 接續中斷的 session (`[agent_spawn] auto_resume`，僅限全域設定)

```toml
[agent_spawn]
auto_resume = true   # 預設
```

daemon 在重新開機或當掉之後啟動時，會自動接續原本正在執行回合的 session，並消耗配額。只有 agent 對話可以接續、該 agent 配額未用盡，且自上次自動接續後有進展的 session 才會接續。設為 `false` 時它們維持停止，可用 `ertangle resume <session>` 個別接續。`ertangle restart` 一律會接續。也可以在 TUI 的 `Space ,` → 第 8 分頁 →「自動接續中斷的 session」調整。

### 額度重置後自動接續 (`[agent_spawn] resume_after_quota`，僅限全域設定)

```toml
[agent_spawn]
resume_after_quota = true   # 預設
```

agent 額度用完時，session 會停止但保留任務與排隊訊息，session 備註顯示預計接續的時間。額度重置後 daemon 自動接續原對話並送出排隊訊息，不需要開著 TUI。也可以在 TUI 的 `Space ,` → 第 8 分頁 →「額度重置後自動接續」調整。

- 預計接續時間超過 6 小時 (例如週額度用完) 時，備註顯示日期與時間，TUI 通知一次，執行中的任務暫時設為 `blocked` 並通知父 session，讓工作可以改派。接續後任務回到 `doing`。你也可以用 `:handoff` 交接給其他 agent。
- 撞到額度上限時已知重置時間：重置後接續。接續後沒完成任何回合就又用完額度，算一次失敗，連續三次後停止嘗試。
- 不知道重置時間時改為定期重試：額度資料顯示未用完時 5 分鐘後、完全沒有額度資料時 30 分鐘後，之後間隔加倍，最長 4 小時。這類重試不計入三次，從第一次重試起超過 24 小時就停止。
- 停止嘗試後，請用 `ertangle resume <session>` 接續。
- 同一種 agent 一次只接續一個，父 session 優先於子 session。
- `kill` 等待中的 session 只取消接續，session 會保留。移除、手動接續、交接，或超過預算與 token 上限也會結束等待。
- `[handoff] auto = true` 且有可用的 fallback 時改為交接，不等待。
- 需要有可接續的對話，PTY session 不適用。

### TUI 主題 (`[tui]`，僅限全域設定)

`[tui].theme` 用來選擇目前主題，預設值為 `"mint"` (固定的深灰背景 `#121214` 搭配官網的薄荷綠強調色)。內建預設主題包含：`mint`、`amber` (Zinc 單色骨架搭配暖橘強調色，且 `bg = Reset`，會繼承終端機背景)、`monochrome`、`tokyo-night`、`catppuccin-mocha`、`light` (明確淺色背景) 與 `ansi` (16 色相容，不需 TrueColor)。

你可以用 `[tui.theme_colors]` 覆寫任一語意色票。顏色值支援 `"#rrggbb"`、`"#rgb"`、`"reset"` / `"none"` / `"transparent"`、ANSI 色名 (例如 `"yellow"`、`"dark_gray"`、`"light_cyan"`)，或索引色 (`"ansi(208)"` / `"208"`)。`project_palette` 則接受以逗號分隔的顏色清單。

可用語意色票一覽：

| 色票名稱 | 用途說明 |
| --- | --- |
| `bg` | 整體背景色 (`"reset"` 會繼承終端機透明度，`light` 等淺色主題會填滿明確底色) |
| `surface` | 浮層背景、選取列底色 (設為黑色或 `reset` 時改用反相)、狀態徽章底色、搜尋非目前符合項底色，以及強調徽章的反差前景色 |
| `border` | 一般視窗與彈出視窗的外框顏色 |
| `border_focused` | Flow 中所選 Session 的外框顏色 |
| `rule` | 欄與欄之間及區塊之間的淡色分隔線 (`│`、`─`) |
| `underline` | 分頁列底下的非作用中底線 |
| `title` | 面板標題與重點區段標題 |
| `text` | 主要文字 (Sessions 名稱、輸入區、清單主要項目、Agent 一般回覆) |
| `body` | 說明面板內文、設定說明與次要段落文字 |
| `label` | 區塊小標、次標題、捲軸滑塊 (`┃`) |
| `muted` | 輔助提示、底部快速鍵列、思考過程 (`· …`)、非作用中分頁 |
| `dim` | 摺疊項目、停用狀態與低權重輔助符號 |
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
| `user_prompt` | 逐字稿中你輸入的訊息左側直線 (`┃`)，未指定時自動沿用 `success` |
| `peer_prompt` | 逐字稿中其他 agent 傳來的訊息左側直線與名稱 (`┃ [name]`)，未指定時自動沿用 `warn` |
| `project_palette` | 多專案區分色組 (側邊欄專案標籤與色條)，在 `[tui.theme_colors]` 中以逗號分隔 |

若要建立可重複使用的自訂主題，請建立 `~/.config/ertangle/themes/<name>.toml` (檔名主幹即為 `:theme` 與設定面板使用的主題名稱)。可選的 `base = "<preset>"` 會繼承指定的內建預設主題。色票欄位可放在頂層或 `[colors]` 區段中 (`[colors]` 衝突時優先)。未知欄位、無效顏色或找不到檔案時，都會安全退回預設值。

```toml
# ~/.config/ertangle/themes/my-amber.toml
base = "amber"                     # 繼承內建預設主題 (預設：amber)

[colors]
accent = "#ffb86c"
border_focused = "#ffb86c"
project_palette = "#ffb86c, #8be9fd, #50fa7b, #f1fa8c, #bd93f9, #ff79c6"
```

### 新版本檢查 (`[update]`，僅限全域設定)

TUI 開啟期間，ertangle 會查詢是否有新的發行版。有新版本發行滿 3 天後，狀態列顯示「有新版 <version> · :update」，版本號為最新版。

查詢的內容、來源與頻率：

| 安裝方式 | 請求 |
| --- | --- |
| 安裝腳本、手動下載、`cargo install --git` | `GET https://api.github.com/repos/single9/ertangle/releases?per_page=30` |
| `cargo install`、`cargo binstall` | `GET https://crates.io/api/v1/crates/ertangle` |
| 原始碼建置 | 不發出請求 |

- 本機所有 TUI 合計每 24 小時最多一次。查詢失敗也算一次，只寫入 state 目錄的 `tui.log`。
- 透過 `curl` (或 `wget`) 發出，只送出固定的用戶端名稱 `ertangle-update`，不包含任何關於你、專案或設定的資訊。與任何網路請求相同，伺服器看得到你的 IP 位址。
- 版本清單快取在 state 目錄的 `update-check.json`。

在 TUI `:settings` 的「檢查新版本」關閉，或：

```toml
[update]
check = false                      # 預設 true，專案層級設定無法變更
```

關閉後 `:update` 與 `ertangle update` 仍可使用，只在執行時連線到 GitHub 或 crates.io。

### 自動程式碼審查 (`[review]`)

預設停用，未啟用時不會額外消耗 token。

| `mode` | 行為 |
| --- | --- |
| `off` | 任務轉為 `review` 時，只通知已在執行中的 Reviewer。 |
| `on_review` | 任務進入 `review` 時交給執行中的 Reviewer。若沒有且啟用 `spawn_if_missing`，則建立臨時的 Reviewer。 |
| `on_task_done` | 任務標為 `done` 且 worker 有非空的 diff 時，會停在 `review` 直到核准。 |
| `on_turn_with_diff` | 非 Reviewer 的 session 閒置且有新的 git 變更時，請求建議性質的審查。 |

Reviewer 透過 `ertangle_review_submit` 回覆：`approve` 放行任務 (及合併關卡)。`request_changes` 將任務退回給 worker，超過 `max_rounds` 後任務標為 `blocked` 並往上回報。`comment` 僅供參考。`[roles.reviewer]` 的 `agent` 與 `model` 用來指定偏好的 Reviewer Agent 與模型。若未設定，或指定的 Agent 無法使用 (未安裝、驗證狀態無法排程，或額度已達或超過警告門檻)，會自動回退至 worker 設定 (`[defaults].worker_order` 與該 Agent 的 `[agents.<name>].model`)。啟用 `prefer_different_agent = true` (預設值) 時，自動審查會優先挑選或沿用與產出 diff 的 worker 不同的 Agent 進行異質審查，僅在已設定的候選池中沒有其他可用 Agent 時才退回同家 Agent。自動建立的 Reviewer 亦受一般的 `[limits]` 與額度檢查限制，若受阻會回報 `REVIEW_SKIPPED`。

**設定分層**：`<repo>/.ertangle/config.toml` 可覆寫所有 `[review]` 項目，但 `read_only_sandbox` 只能收緊 (專案設定無法將全域的 `true` 改回 `false`)，關閉 `gate_merge` 或放寬 `mode` 則只有[信任的專案](#信任的專案-defaults-trusted_projects僅限全域)可以。`mode`、`spawn_if_missing`、`gate_merge`、`max_rounds`、`prefer_different_agent`、`suggest.min_lines`、`suggest.paths` 與 `[roles.reviewer]` 的 `agent` / `model` / `effort` / `permission` / `read_only` 也可在 TUI 的 `:settings` 中修改 (並支援專案層級覆寫)。

**建議審查提示 (`[review.suggest]`)**：獨立於 `[review].mode` 運作。當變更行數達 `min_lines` (排除鎖定檔與自動產生檔) 或任一變更檔案符合 `paths` glob (滿足任一條件即可) 時，透過 `ertangle_task_update` 送出 `status = "done"` 回報時 (除非該任務已取得核准) 會附帶 `REVIEW_SUGGESTED` 提示，提醒 coordinator 在合併前先詢問使用者。專案設定可將 `min_lines` 設為 `0` 或 `paths` 設為 `[]` 來停用全域值。注意：若啟用 `[git] auto_merge_queue = true`，分支可能會在使用者回覆前就自動合併。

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
  - `ask`：工具呼叫須在 TUI 中手動核准 (`a` 允許一次 / `A` 這個 Session 內的相同操作都允許 / `d` 拒絕)。
  - `auto` (預設)：自動核准操作，但下列高風險操作除外。
  - `bypass`：跳過權限確認。
- **高風險操作**：內建規則，依 Agent 要執行的指令與要存取的檔案判斷，只是提到這些文字不會觸發。

  | 等級 | 操作 | 處理方式 |
  | --- | --- | --- |
  | 禁止 | 刪除根目錄、家目錄或系統目錄，以及格式化磁碟 | 直接拒絕，無法放行 |
  | 先詢問 | 強制 push、存取 SSH 金鑰，以及刪除專案與暫存目錄以外的目錄 | `auto` 也會詢問你 (可調整) |

  指令依實際的執行目錄判斷。只刪除家目錄中的部分項目 (例如 `~/scratch-*`) 時會詢問，不會直接禁止，刪除整個專案目錄時也會詢問。這裡只認得寫法單純的指令，複雜到無法判斷的指令，依 Session 的權限模式處理。

  按 `A` 之後，這個 Session 內對同一目標的同一種操作 (例如強制 push 到同一個 repo 的同一個分支) 不再詢問，換了目標仍會詢問。

  「先詢問」的三項操作可以在 `:settings` 的「8: 系統」分頁切換，或寫在 `~/.config/ertangle/policy.toml`：

  ```toml
  [risks]
  force_push = "ask"      # 強制 push："ask" (預設) | "allow" | "deny"
  ssh_key = "ask"         # 存取 SSH 金鑰
  delete_outside = "ask"  # 刪除專案與暫存目錄以外的目錄
  ```

  `allow` 表示不再視為高風險操作，依 Session 的權限模式處理，`deny` 表示直接拒絕。若只要放行特定目標，請將該指令寫成 `allow` 規則，例如 `allow = ["git push --force origin my-branch"]`。

  這些檢查只用來攔下明顯的失誤，其餘交由 Agent 自身的保護機制與你判斷。需要更強的隔離時，請使用[沙箱](#外層-os-沙箱-sandbox)。使用 `bypass` 時，Claude Code 與 Codex 不會向 ertangle 送出核准請求，因此不受這些檢查保護。
- **政策引擎**：透過 `~/.config/ertangle/policy.toml` 設定，依序套用 `deny` (黑名單) → 高風險操作 → `allow` (白名單) → Session 政策。設定 `allow` 會取代預設清單 (`Read`、`Grep`、`Glob`、`git status`、`git diff`、`git log`)。專案的 `.ertangle/policy.toml` 只能加嚴：可以增加 `deny` 規則、把 `[risks]` 調得更嚴格，其中的 `allow` 會被忽略。`allow` 規則比對完整的工具名稱或指令開頭。以 `&&`、`;`、`|` 串接多個指令時，每一個都必須符合規則。含有重新導向、變數或指令替換的指令，不會因指令規則而自動核准。修改 `policy.toml` 後，下一個請求就會套用，不必重新啟動。全域檔案無法讀取或有語法錯誤時，沿用上一次有效的規則，重新啟動後也一樣。沒有任何有效的規則，或專案的檔案有錯時，修正前每個請求都會詢問你 (包含 `bypass`，按 `A` 核准過的除外)，核准提示會說明原因。不認得的設定名稱也算錯誤。`deny` 與 `allow` 可在 `:settings` 的「8: 系統」分頁直接編輯：按 Enter 開啟清單，輸入文字後按 Enter 新增，按 Del 刪除。從設定面板儲存時，不會保留 `policy.toml` 中的註解。
- **核准提示**：選取等待核准的 Session 時，畫面上方會顯示完整的指令或檔案內容、需要核准的原因、執行目錄，以及 `A` 涵蓋的範圍。Codex 修改檔案時會列出每個檔案，`A` 只涵蓋這些檔案，不知道是哪些檔案時，每次都會詢問。內容過長時，按 `v` 展開後以方向鍵捲動，或直接使用滾輪。其他 Session 的請求會顯示摘要，按 `w` 查看。
- **拒絕與等待中的請求**：規則拒絕請求時，Session 會顯示是哪一條規則，Claude Code 也會收到原因，避免重試。請求等待 2 分鐘仍未回覆時，父 Session (在另一台主機上也一樣) 會收到 `APPROVAL_WAITING` 訊息。Claude Code 的請求會在 5 分鐘後自動拒絕，其他 Agent 則會繼續等待。
- **Claude 逐項權限核准轉發**：在非 `bypass` 模式下掛載 `--permission-prompt-tool mcp__ertangle__ertangle_approve --permission-prompts host`，讓 Claude 的工具呼叫經由 `policy.toml` 與 TUI `ask` 提示進行審核。
- **全面機密遮罩**：所有 MCP 工具輸出 (`ertangle_inbox`、`ertangle_wait`、`ertangle_ask`、`ertangle_diff` 等) 與事件日誌皆會將敏感憑證 (`sk-...`、`ghp_...`、`AKIA...` 等) 遮罩為 `<REDACTED>`。

### 外層 OS 沙箱 (`[sandbox]`)

`ertangle` 支援透過作業系統層級的沙箱 (Linux `bwrap` / macOS `sandbox-exec`) 統一包裝所有啟動的 Agent 處理程序 (`claude`、`codex`、`antigravity`、`copilot`、`opencode` 等)，不仰賴各 Agent 自身是否實作沙箱。可在 `~/.config/ertangle/config.toml` 或 TUI `:settings` (`Space ,`) 切換，**專案層級的 `.ertangle/config.toml` 無法覆寫或弱化此設定**：

- **三種模式 (`mode`)**：
  - `off` (預設)：不套用外層 OS 沙箱。
  - `workspace_write` (日常開發推薦)：整個檔案系統 `/` 以唯讀掛載，僅允許寫入該 Session 所屬的 **Git worktree**、Agent 自身的狀態目錄 (如 `~/.claude`、`~/.codex`、`~/.gemini` 等)、`CARGO_TARGET_DIR`、`ertangle` 的 `runtime_dir` (Daemon Socket)、`tmpfs` `/tmp`，以及 `extra_rw_paths` 指定的路徑。
  - `read_only`：連 worktree 也設為唯讀，僅允許寫入 Agent 狀態目錄與 `/tmp`，適合純程式碼審查、安全稽核或唯讀研究任務。
- **敏感目錄遮蔽與網路控制**：
  - 啟用 `workspace_write` 或 `read_only` 時，系統會預設將 `$HOME` 下的 `.ssh`、`.aws`、`.gnupg`、`.kube` 以空的 `tmpfs` (Linux) 或 `deny file-read*` (macOS) 遮蔽，避免誤讀私鑰或雲端憑證。若確實需要存取 (例如在沙箱內以 SSH 推送程式碼)，可將該路徑加入 `extra_rw_paths`。
  - 設定 `allow_network = false` 可切斷沙箱內的網路存取 (Linux 使用 `bwrap --unshare-net`)。
- **由 ertangle 執行的指令**：
  - 以 `!` / `!!` 輸入的指令、`ertangle exec` 與任務的 `verify_cmd`，都在該 Session 的沙箱內執行。使用 `workspace_write` 時，`!` 同樣無法寫入 worktree 以外的位置，也無法讀取 `~/.ssh`，需要時請改用自己的終端機。
  - 沙箱內的 Agent 對其他 Session 執行 `ertangle exec` 時，也會套用它自己的限制：只有兩個 Session 都能寫入的路徑才可寫入。
  - 這台電腦無法使用沙箱時，指令會失敗並說明原因。
- **限制**：
  - 沙箱能攔下失誤與一般指令，但擋不住刻意想離開沙箱的 Agent：Daemon 在沙箱外執行，並接受所有 Session 的請求，包含啟動新 Session 的請求。
- **跨專案協作與多 Agent 運作**：
  - 因為 Daemon 的 `runtime_dir` Socket 在白名單內，沙箱內的 Agent 仍可透過 `ertangle_send`、`ertangle_ask`、`ertangle_peers` 與其他專案的 Coordinator / Worker 正常溝通。
  - 每個專案的 Session 只對自己所屬的 `worktree` 有寫入權限，因此 A 專案的 Agent 不會直接改寫 B 專案的檔案，跨專案修改應透過 B 專案自己的 Coordinator / Worker 協調執行。
- **Linux 巢狀沙箱注意事項**：
  - 在外層 `bwrap` 沙箱內無法再建立巢狀 user namespace。`codex` adapter 會在偵測到外層沙箱啟用時自動將內部設為 `danger-full-access` 以避免雙重 `bwrap` 衝突。使用 `antigravity` (`agy`) 時，其內建終端機沙箱無法在 `bwrap` 內巢狀啟動，需以不套用內層沙箱的方式執行指令 (仍受外層 `ertangle` 沙箱保護)。

---

## 遠端連線、多主機聚合與 Web PWA

### Tailscale 與自動重連

- 使用 `ertangle daemon --listen tailscale` 啟動，會自動綁定 Tailscale IPv4 位址 (`tailscale ip -4`) 並於 `~/.local/state/ertangle/remote.token` (`0600`) 產生驗證 Token。
- 執行 `ertangle daemon info` 可印出本機 / Tailscale 位址、Token 路徑，以及可直接複製貼上的連線指令。
- 筆電休眠或網路切換後，TUI 會以指數退避 (Exponential Backoff) 自動重新連線，並無縫補上遺漏的事件。

### 多主機聚合

每台機器只需配對一次 (見「配對主機」)，之後有位址的已配對主機會自動連線。也可以用 `ertangle --remote workstation:7420` 開啟一次性連線。

- 在 TUI 的 `:hosts` 按 `a` 配對新主機，按 `c` / `d` / `r` 連線、中斷或重試。
- 多主機側邊欄套用專案 × 主機篩選，跨主機聚合同一個邏輯專案 (依目錄名稱)。以 `H` 或 `:host <target|all>` 篩選主機。

每台已配對主機在全域 `config.toml` 中是一筆 `[hosts.<name>]` 紀錄，由配對寫入，很少需要手動編輯。

| `[hosts.<name>]` 欄位 | 預設值 | 說明 |
| --- | --- | --- |
| `public_key` | — | 對方已釘選的公鑰，也就是這台主機的身分 |
| `token_file` | — | 存放配對 token 的檔案，`~/.config/ertangle/tokens/<name>.token` (權限 0600) |
| `addr` | — | 要撥接的 `host:port`。省略表示該主機沒有監聽，只能透過它主動與本機維持的連線到達 (TUI 經由本機 daemon) |
| `enabled` | `true` | `false` 會保留紀錄，但關閉連線並拒絕該主機 |
| `paired_at` | — | 配對完成時間 (Unix 秒數) |

舊版 `[remotes]` 或 `[cross_host.peers]` 區段的項目會被忽略，請重新配對這些主機。

### 配對主機

配對讓兩台機器取得彼此專屬的金鑰，不需複製 `remote.token`。

1. 在要連過去的機器 (B) 開啟遠端監聽：`ertangle daemon --listen tailscale`。本機 (A) 只有在需要讓 B 主動連過來時才要監聽。
2. 在本機 (A) 執行 `ertangle hosts pair <名稱> <host:port>`，或在 TUI 執行 `:hosts pair <名稱> <host:port>`。
3. 輸入 B 畫面顯示的 6 位數配對碼 (60 秒內有效，輸入錯誤即作廢，需重新開始)。

配對一次即雙向可用：兩台機器各自只儲存一筆對方的紀錄，任一端都能傳送與回覆訊息、啟動與終止 worker、取回分支。B 上已開啟的 TUI 會立即顯示新主機。

**沒有監聽的機器** (只對外撥接的筆電)：A 會與每台已配對主機維持一條連線，B 的請求沿這條連線送回，因此 B 上 worker 的回報與訊息仍能送達。B 儲存 A 的紀錄時沒有 `addr`。

- 只在 A 上線時有效，否則 B 傳送會立即失敗 (不排隊)。
- B 的 TUI 會把 A 列為遠端主機，可以檢視與控制 A 上的 session。TUI 連到 B 自己的 daemon，再由 daemon 沿 A 的連線轉送。B 的 Web 用戶端不會顯示 A。
- 存取規則與直接連線相同，任一端停用或忘記都會關閉連線。

每台已配對的主機都可以在本機傳訊息、傳輸分支與啟動 worker，你也可以從 TUI 操作對方的 session。`bypass` 一律拒絕，遠端 worker 的權限最高為 `auto`。請只與你信任的機器配對，並可隨時撤銷主機 (見下文)。

| 設定 (`[cross_host]`，僅限全域) | 預設值 | 說明 |
| --- | --- | --- |
| `allow_unauthenticated_pairing` | `true` | 是否接受未配對電腦的配對要求 (僅在遠端監聽開啟時可觸及，仍須輸入本機顯示的配對碼) |

> [!WARNING]
> 已配對主機的存取範圍等同 `remote.token`。請只與你信任的機器配對。

重新配對會解除該主機的撤銷狀態。

### 手機 / Web 配對

1. 啟用 Web 版：`:web on [addr]`、設定面板 (`Space ,`)，或 `ertangle daemon --web tailscale`。
2. 按 `Space w`、執行 `:web qr` 或 `ertangle web qr` 顯示 QR Code (`:web copy` 則複製連結)。連結 5 分鐘內有效、限用一次。在 QR 視窗按 `r` 重新產生。
3. 手機開啟連結並輸入裝置名稱。

- 列出裝置：`ertangle web devices`，或 `:hosts` 的「Web 裝置」分頁。
- 撤銷裝置：`ertangle web revoke <名稱|id>`，該裝置開啟中的連線會立即中斷。

| 設定 (`[web]`，僅限全域) | 預設值 | 說明 |
| --- | --- | --- |
| `enabled` | 設定了 `addr` 即啟用 | 是否啟用 Web 版 |
| `addr` | — | 監聽位址：`tailscale`、`127.0.0.1`、`0.0.0.0` 等 |
| `port` | `7421` | 連接埠 |
| `accept_master_token` | `true` | `true` 表示持有長期遠端 token 的人都能完整使用 Web 版，且無法逐台撤銷。`false` 只接受已配對的裝置 |

已配對的裝置擁有完整控制權，且 Web 版使用未加密的 HTTP，建議只在 Tailscale 等私有網路上使用。Web 版內建於執行檔，支援權限核准、互動式提問、命令面板、`!` shell 指令、檔案與圖片預覽，以及 Diff 審查與合併。

Web 版可開啟的檔案：

| 位置 | 檔案 |
| --- | --- |
| Session 的工作區與儲存庫、`~/.gemini/antigravity-cli/brain` | 所有檔案 |
| `~/.ertangle`、`~/.claude`、`~/.codex`、系統暫存目錄 | 僅限圖片 |
| 家目錄下的其他位置 (隱藏檔案與隱藏目錄除外) | 僅限圖片 |

符號連結以其指向的檔案判斷，超過 30 MB 的檔案不提供。

Web 版的命令與 TUI 的命令列相同：在輸入框開頭輸入，或點輸入框上方的 `: 命令` 與 `/ 指令` 按鈕 (適合手機使用)：

| 輸入 | 結果 |
| --- | --- |
| `:name` | 列出並執行 Web 版自己的命令 (`:merge`、`:diff`、`:model`、`:exec <cmd>` 等) |
| `/name` | 列出並送出所選 Session 的 Agent 指令，即使有同名的 `:` 命令也一樣，`//name` 仍可使用 |
| 只有 `:` 有的 `/name` | 不送出，提示改用 `:name` |
| 只有 Agent 有的 `:name` | 不執行，提示改用 `/name` |

沒有選取 Session，或 Agent 沒有回報任何指令時，`/` 面板會以一行說明。

### 傳輸加密

遠端 TCP 連線預設以 [Noise Protocol](https://noiseprotocol.org/) 加密，一般不需要任何操作。

- 查看本機公鑰：`ertangle hosts status`。

主機之間一律使用 Noise，明文連線會被拒絕。共用的 `remote.token` 只是你自己的 TUI / Web 用戶端的登入憑證，不會成為主機身分。

**主機名稱**：已配對主機以金鑰識別，機器改名不會讓配對失效。畫面上的名稱是配對時決定的本機別名 (你輸入的名稱，或對方宣告的名稱，若已被其他主機使用則加上 `-2` 等後綴)。可用 `ertangle hosts rename <舊名> <新名>`、`:hosts rename`，或在 `:hosts` 按 `n` 改名。

**釘選公鑰 (pinned key)**：配對時雙方會記住對方的公鑰，之後只接受持有相同金鑰的主機。已釘選的公鑰不會自動覆寫。若對方更換金鑰 (例如 state 目錄被清除)，連線會失敗，請重新配對。主機只能憑已釘選的金鑰連入，光有 token 不夠。

注意事項：

- Web 版與本機 Unix socket 不加密。
- 加密不會隱藏連線的存在、時間與流量大小。

### 遠端 spawn 與權限

只有與本機配對的主機能連入。發送端 (A) 以 `ertangle_spawn` 或 `ertangle spawn --project project@host` 在 B 啟動 worker。`@host` (不指定專案) 代表該主機上與你目前專案同名的專案。

B 不會被詢問是否同意 spawn。遠端 worker 啟動時，B 的 TUI 會顯示「<主機> 已在「<專案>」啟動 <標籤>」，稽核紀錄也會保留。worker 的權限最高為 `auto` (`bypass` 一律拒絕)，對方帶來的 agent 命令列參數與 `inherit_from` 會被忽略。

在其他主機啟動的 worker 可以用 `ertangle kill <id>` 終止，各主機只能終止自己啟動的 worker。終止後仍可用 `ertangle_diff` / `ertangle_merge` 檢視與合併，`ertangle rm <id>` 會停止追蹤。

B 依發送端給的名稱尋找專案：

- **名稱完全相符**：使用該專案。
- **只有相近的名稱**：B 會詢問使用者要用哪一個 (或拒絕)，不會自行挑選，沒有回應即拒絕。
- **完全沒有符合**：發送端收到錯誤，並建議改用不需要專案的 `scratch@host`。

### 與遠端 worker 互傳訊息

在其他主機啟動的 worker (含 scratch) 會記得啟動它的 session：`ertangle_whoami` 的 `parent` 顯示為 `標籤@主機`，worker 可用 `ertangle_send` 傳給該位址 (或 `parent`)，或在 `ertangle_task_update` 帶上 `report`。這不是本機的父子關係，worker 不會繼承預算或權限。

反方向也一樣：發起端以 `ertangle_send` 傳給 worker 的 session id、標籤或 `標籤@主機` 即可，不需指定專案。

回報要能送達，worker 所在主機必須有發起端的紀錄 (雙方已配對)：有位址可撥接，或沒有位址時發起端必須在線上。啟動者與 worker 之間的訊息直接送達，不需解析專案名稱。

### Scratch session (不需要專案)

只是想借用另一台機器的 agent (例如 opencode 搭配 ollama) 處理不需要程式碼的工作時，用 scratch session。它在 `<state dir>/scratch/<session id>/` 的拋棄式目錄執行，沒有 worktree、分支或合併。

```bash
ertangle spawn --scratch --project @gpu --prompt "摘要附件" -a notes.md   # 或 --project scratch@gpu
ertangle kill <id>                                                        # 結束並清除
```

不指定主機的 `ertangle spawn --scratch` 在本機執行，agent 則使用 `ertangle_spawn` 的 `scratch: true`。附件會複製到該目錄的 `attachments/`，成果請用訊息或檔案傳輸帶回。`ertangle_diff` / `ertangle_merge` 不適用。

`rm` 或 `kill` 會刪除目錄與對話紀錄 (遠端 session 亦同)。自行結束的 session 在 `scratch_ttl_hours` 後清除。在其中啟動的子 session 與接手的 session 共用目錄，最後一個結束後才刪除。對話內容不寫入事件紀錄檔，因此 daemon 重啟後不保留。匯流排訊息、任務與稽核紀錄照常保留，agent 工具自己的對話紀錄也不在清除範圍。

Scratch session 啟動時不會詢問，權限上限與其他遠端 spawn 相同。

> [!NOTE]
> Scratch 目錄不是沙箱：agent 仍能以你的使用者身分存取其他檔案。需要隔離時請啟用 [`[sandbox]`](#外層-os-沙箱-sandbox)。

| 設定 (`[cross_host]`，僅限全域) | 預設值 | 說明 |
| --- | --- | --- |
| `scratch_max_sessions` | `4` | 同時執行的 scratch session 上限 |
| `scratch_max_mb` | `2048` | 所有 scratch 目錄的容量上限，超過時拒絕新的 session 並提醒執行中的 session |
| `scratch_ttl_hours` | `24` | 已結束的 scratch session 保留時數 |

### 訊息、檔案傳輸與合併

跨主機位址寫成 `project@host:target`，主機必須已完成配對 (有 `[hosts]` 紀錄)。`ertangle ask` / `ertangle_ask` 與 `send` 使用相同的位址。

- **回覆**：遠端寄件者顯示為 `label@host`，直接傳給該值即可回覆。配對後不需其他設定。
- **對應的專案**：使用對方主機上的同名專案 (名稱相近或找不到時的處理見「遠端 spawn 與權限」)。
- **合併**：遠端 worker 提交後，用 `ertangle_diff` / `ertangle_merge` 取回其分支並檢視、合併。
- **傳輸限制**：只傳送已提交的分支，與接收端沒有共同祖先會被拒絕。中斷的傳輸可續傳，接收端不會改動工作目錄。
- 主機離線時訊息立即失敗，不排隊也不重試。不支援廣播，任務板也不跨主機同步 (僅能以 `task@host` 引用)。

| 設定 (`[cross_host]`，僅限全域) | 預設值 | 說明 |
| --- | --- | --- |
| `host_name` | 機器主機名稱 | 本機對外的名稱 |

### 管理主機

| 操作 | CLI | TUI `:hosts` |
| --- | --- | --- |
| 清單 | `ertangle hosts` | `r` / `R` 重新整理，`Tab` 切換分頁 |
| 停用 / 啟用 | `ertangle hosts disable\|enable <主機>` | `v` |
| 改名 | `ertangle hosts rename <舊名> <新名>` | `n` |
| 忘記 (須重新配對) | `ertangle hosts forget <主機>` | `x`，再按 `y` 確認 |

停用與忘記會在執行指令的機器上同時切斷雙向，並立即中斷該主機的連線。停用會保留紀錄 (啟用後恢復)，忘記則刪除紀錄與配對時產生的 token 檔，之後須重新配對。若要清除對方的紀錄，請在對方機器上執行相同操作。Web 版的「審核」頁只提供停用。跨主機活動可用 `ertangle replay --xhost` 查詢。

更換 `remote.token` 會讓所有以它登入的 TUI / Web 用戶端登出，不影響已配對的主機。

---

## 疑難排解

每個狀態目錄 (`~/.local/state/ertangle`) 只會有一個 daemon。

- **狀態列顯示位址已被使用**：`[web]` 或 `[listen]` 的位址開不起來時，daemon 照常運作並在背景重試。若舊版 daemon 仍占用連接埠，用 `lsof -nP -iTCP:7421 -sTCP:LISTEN` 找出它，確認後再結束它。`--web` / `--listen` 指定的位址開不起來則直接啟動失敗。
- **daemon 仍在執行但沒有回應**：錯誤訊息會附上 pid，確認後用 `kill <pid>` 結束它再重試。

## 開發與 Commit 前驗證

```bash
make setup-hooks   # 安裝 .git/hooks/commit-msg (worker worktree 僅做輕量檢查)
make pre-commit    # 執行 cargo fmt、cargo clippy --all-targets -- -D warnings 與 i18n-check
```
