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
# allow_public = false            # 綁定非 loopback、非 Tailscale 位址時必須為 true (舊版用戶端為明文傳輸，僅限專用私有網路)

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

### 傳輸加密 (T163)

遠端 TCP 連線使用 [Noise Protocol](https://noiseprotocol.org/) 加密 (`snow`，X25519、ChaCha20-Poly1305、BLAKE2s)。本機 Unix socket 不加密。

| 連線 | 模式 | 需要持有 |
| --- | --- | --- |
| 已配對主機 | `Noise_IKpsk2` | 本機靜態私鑰與每主機 token |
| 只有 token (含 `remote.token`、`ERTANGLE_REMOTE`) | `Noise_NNpsk0` | token |

- 靜態金鑰在第一次使用時產生於 `<state dir>/noise_static.key` (權限 0600)；公鑰以 `ertangle xhost status` 查看。
- 配對 (T162) 時雙方交換公鑰並納入確認碼驗證，儲存於 `[remotes.<主機>].public_key` 與 `[cross_host.peers.<主機>].public_key`。T163 之前配對的主機會在第一次加密連線後自動釘選公鑰，不需重新配對。已釘選的公鑰不會被覆寫；主機更換金鑰 (例如 state 目錄被清除) 後需重新配對。
- `[remote].require_encryption` (僅限全域設定，預設 `true`)：入站與出站都拒絕明文連線。只有需要與早於 T163 的 daemon 互連時才設為 `false`，此時 token 會以明文傳給對方。切換方式：`ertangle xhost encryption require|allow` 或設定面板的「跨主機」區段。

```toml
[remote]
require_encryption = false  # 僅供與舊版 daemon 互連
```

**有保護的部分：** 加密連線中的 token、請求與回應內容、bundle 二進位資料，無法被路徑上的人讀取或竄改。token 或金鑰錯誤時，daemon 不會回覆即中斷 (`Noise_IKpsk2` 的 token 錯誤例外：協定上須先回覆交握訊息，隨後由發起端中斷)。

**沒有保護的部分：**

- `require_encryption = false` 時，若對端像舊版一樣以明文回應，且本機沒有釘選其公鑰，會退回明文連線並送出 token。路徑上的攻擊者可以偽造這個回應，因此所有主機升級後請移除此設定 (回到預設的 `true`)。
- 配對流程本身以明文進行 (由 SPAKE2 保護配對碼與金鑰)，`require_encryption = true` 時仍然可用。
- 公鑰已釘選的主機只能用 `Noise_IKpsk2` 連線，僅持有其每主機 token 無法以 `Noise_NNpsk0` 連入；遺失金鑰時需重新配對。
- Web 版 (`[web]`) 不在此範圍，仍是 HTTP。
- 不隱藏連線的存在、時間與流量大小。

稽核紀錄：`noise_ok`、`noise_failed` (只記原因，不含 token)、`plaintext_fallback`、`key_pinned`。

### 多主機聚合

- 在 `~/.config/ertangle/config.toml` 設定 `[remotes.<name>]` (僅限全域設定)，或直接執行 `ertangle --remote workstation:7420 --remote gpu-box:7420`。
  - 在 TUI 的 `:remotes` 按 `a` 新增遠端：`Enter` 只在本次執行有效，`Ctrl+S` 則寫入全域 `config.toml`。貼上的 token 會存成 `~/.config/ertangle/tokens/<name>.token` (權限 0600)，設定檔只記錄 `token_file` 路徑，絕不寫入 token 本身。按 `x` 可移除已儲存的遠端。
  - 支援的 `[remotes.<name>]` 欄位：`addr` (必填)、`token_file`、`token_env`、`enabled` (預設 `true`)、`default_cwd` (遠端建立新 Session 時的工作目錄；TUI 絕不會回退使用本機專案路徑)，以及 `auto_connect` (預設 `true`；設為 `false` 時會保持未連線，直到在 `:remotes` 手動連線)。
- 跨主機定址 (T151，僅限全域設定)：`project@host:target` 只接受已在 `[remotes]` 登記的主機，未知主機與格式錯誤的位址一律拒絕。`[cross_host].project_map` 將本機專案 (根目錄路徑或名稱) 對應到各主機上的路徑 (`[cross_host.project_map.api]` 下設 `gpu = "/srv/api"`)；`[cross_host].allow_projects` 列出可接收跨主機訊息的專案根目錄。兩者預設皆為空 (拒絕)。git root commit 雜湊相同只作為「可能是同一專案」的提示，不會自動套用。
- 跨主機 bundle 傳輸 (T153)：`XferStart { target = "project@host", branch }` 以可續傳的 `git bundle` 傳送已提交的分支 (只含接收端缺少的 commit；沒有共同祖先即拒絕；絕不傳送未提交內容)。`[cross_host]` 設定 (僅限全域)：`max_transfer_bytes` (單一傳輸上限，預設 500 MB，發送方在傳送前檢查)、`staging_cap_bytes` (接收端暫存預留總量，預設 2 GB)、`staging_dir` (預設 `<state dir>/xfer`)、`xfer_retry_attempts` (自動以指數退避重試次數，預設 5，之後需 `XferResume` 手動接續)、`staging_ttl_hours` (無進展多久後清除暫存，預設 24)。接收端驗證後把 bundle 匯入 `refs/ertangle/xfer/<branch>`，不動工作目錄，且仍須將專案列入 `allow_projects`。完成與失敗各發一則狀態訊息；進度只顯示在 TUI 狀態列。
- 跨主機訊息轉送 (T152)：傳給 `project@host:target` 的訊息 (含 `ertangle_ask`) 由發送方 daemon 以該主機 `[remotes]` 的 token 連線至遠端 daemon，轉入對應專案的收件匣。接收端須將該專案列入 `[cross_host].allow_projects` (預設拒絕)。轉送連線只能轉送訊息，無法建立 session 或核准權限。主機離線或斷線時立即失敗 (不排隊、不自動重試；`ertangle_ask` 回傳 `timed_out` 並附 `reason`，其餘沿用預設 60 秒逾時)。迴圈與流量防護：`[cross_host].max_hops` (預設 4；回覆已轉送的訊息會多算一跳) 與 `[cross_host].rate_limit_per_min` (預設每個遠端主機 30 則，收發兩端皆限)。`[cross_host].host_name` 設定對外自稱的名稱 (預設為機器主機名稱)；要回覆時，接收端須以該名稱在 `[remotes]` 登記發送方。跨主機不支援廣播。任務僅以 `task@host` 文字引用，不共用資料。遠端寄件者會顯示為 `label@host`，session 直接傳給這個值即可回覆；daemon 依回覆者所在專案查表，因此接收端也需要為該主機設定 `[cross_host.project_map]`。`ertangle ask` 接受與 `ertangle_ask` 相同的位址。
- 跨主機 spawn 與合併 (T154)：`ertangle_spawn` (MCP 與 CLI `--project project@host`) 可在遠端主機的白名單專案啟動 worker。接收端預設關閉 (`[cross_host].allow_spawn = false`)，須明確開啟；權限上限由 `[cross_host].max_spawn_permission` 控制 (預設 `auto`，遠端要求 `bypass` 一律拒絕)。首次來自某主機的 spawn 會在接收端 TUI 彈出人工確認 (可選允許本次、總是允許該主機或拒絕)；永久信任記錄於 `[cross_host.peers.<主機>].trusted`，管理方式見下方「已配對主機管理」。worker 提交後，本機 `ertangle_diff` / `ertangle_merge` 會透過 T153 bundle 傳輸取回遠端分支 (僅傳已提交內容) 並檢視／合併，所有 spawn、拒絕與合併均記入 T155 稽核紀錄。
- 配對碼配對 (T162)：`:remotes <名稱> <host:port>` (不帶 token) 或 `ertangle xhost pair <名稱> <host:port>`，在本機輸入對端顯示的 6 位數配對碼即可建立每主機專屬金鑰 (SPAKE2)，不需複製 `remote.token`。金鑰的存取範圍由接收端的 `pair_full_control` 決定 (見下一項)。接收端可用 `[cross_host].allow_unauthenticated_pairing = false` 停用 (預設啟用，僅在有開啟遠端監聽時可觸及)。
- 配對即完整控制 (T164，僅限全域設定)：`[cross_host].pair_full_control` (預設 `true`) 讓配對成功的主機取得與 `remote.token` 相同的存取權。發起端會以 `auto_connect = true` 儲存該主機並直接連線，之後可從 TUI 遙控。這類主機的跨主機 spawn 不再詢問同意 (`bypass` 仍一律拒絕，`max_spawn_permission` 仍然生效)。設為 `false` 則配對金鑰僅供跨主機轉送。
  - 切換方式：`ertangle xhost full-control on|off`、TUI `:xhost full-control on|off` 或設定面板的「跨主機」區段；單一主機用 `ertangle xhost peer <主機> full-control on|off` 或 `:remotes` 的「連入」分頁 (對應 `[cross_host.peers.<主機>].full_control`，T164 之前配對的主機維持僅限轉送)。變更不需重啟 daemon；收回完整控制權會立即中斷該主機已建立的連線。
  - 重新配對會清除該主機的 `revoked`。
  - **安全注意：** 若允許明文連線 (`[remote].require_encryption = false`，預設為 `true`) 且對端是舊版，token 會以明文傳送；完整控制金鑰一旦被竊聽，對方即可完全控制本機。詳見「傳輸加密」。
- 多主機側邊欄提供兩種檢視，可按 `S` 或執行 `:sidebar [scope|hosts]` 切換並儲存於 `[tui].sidebar_mode`：**Scope** (預設) 套用正交的專案 × 主機篩選，並透過 `[cross_host].project_map` (找不到時改用目錄名稱) 跨主機聚合邏輯專案；**Host Tree** 則隱藏篩選，顯示完整的 `Host → Project → Session` 拓撲 (含離線主機)。提示詞、Diff 與核准請求皆會嚴格路由至所屬主機。可隨時透過 `:remotes` 管理連線，或以 `H` / `:host <target|all>` 縮小主機篩選。

### 已配對主機管理 (T165)

每台連入主機在全域設定中只有一筆 `[cross_host.peers.<主機>]` 紀錄：金鑰 (`token_file` 等)、`revoked`、`full_control`、`trusted` (spawn 免配對)、`paired_at` 與 `source`。舊版的 `<state dir>/xhost_trusted_hosts.json` 會在 daemon 啟動時移轉到這些紀錄，原檔更名為 `xhost_trusted_hosts.json.migrated`。「最後出現」時間另存於 `<state dir>/xhost_peers_seen.json`，不會改寫 `config.toml`。

| 操作 | CLI | TUI `:remotes`「連入」分頁 |
|---|---|---|
| 清單 | `ertangle xhost hosts` | `Tab` 切換分頁，`r` 重新整理 |
| 撤銷／解除 | `ertangle xhost revoke\|unrevoke <主機>` | `v` |
| 完整控制權 | `ertangle xhost peer <主機> full-control on\|off` | `f` |
| 忘記 (須重新配對) | `ertangle xhost forget <主機>` | `x`，再按 `y` 確認 |

撤銷與忘記會立即中斷該主機的連線，所有操作都會寫入稽核紀錄。忘記只會刪除配對時產生的 `tokens/peer-<主機>.token`，手動指定的 `token_file` 會保留。Web 版的「審核」頁列出已配對主機，僅提供撤銷。

使用共用 `remote.token` 的主機沒有專屬金鑰，只能以它宣稱的名稱辨識：撤銷會拒絕該名稱的轉送，但持有共用 token 者可改用其他名稱。要徹底阻擋，請更換 `remote.token`。

### 行動端伴隨 Web PWA

- 可在 TUI 透過 `:settings` (`Space ,`)、`:web on [addr]`，或 CLI 指令 `ertangle daemon --web tailscale` 啟用。
- 使用 `Space w` 或 `:web qr` 可在終端機顯示可供掃描的 **Unicode QR Code**。
- `:web qr`、`:web copy` 與 `ertangle web qr` 會產生一次性配對連結 (`…/#pair=<secret>`，5 分鐘內有效、限用一次)，不再內嵌遠端 token。頁面詢問裝置名稱後取得專屬 token，伺服端只儲存其雜湊值 (狀態目錄下的 `web_devices.json`)。Web 版必須正在執行。
- 已配對的裝置擁有完整控制權。以 `ertangle web devices` (或 `:remotes` 的「連入」分頁) 列出，用 `ertangle web revoke <名稱|id>` 撤銷，該裝置開啟中的連線會立即中斷。
- Web 介面仍接受遠端 token 供本機使用；設定 `[web].accept_master_token = false` 可拒絕。
- 內建於單一執行檔中的純 Rust 零相依性 HTTP/WebSocket 伺服器——支援權限核准橫幅、互動式提問、斜線指令面板、`!` Shell 指令、Markdown 與行內圖片/檔案預覽，以及一鍵 Diff 審查與合併。

---

## 開發與 Commit 前驗證

```bash
make setup-hooks   # 安裝 .git/hooks/commit-msg (worker worktree 僅做輕量檢查)
make pre-commit    # 執行 cargo fmt、cargo clippy --all-targets -- -D warnings 與 i18n-check
```
