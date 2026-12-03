# 設定檔、安全政策、遠端連線與 Web 版指南

[English](CONFIG.md) | [繁體中文](CONFIG.zh-TW.md)

`config.toml`、`policy.toml`、環境變數、遠端 / Tailscale 多主機架構，以及行動版 Web PWA 的完整設定參考。

---

## 設定檔 (`config.toml`)

`ertangle` 會將全域設定 (`~/.config/ertangle/config.toml`) 與專案層級覆寫設定 (`<repo>/.ertangle/config.toml`) 合併套用：

```toml
[tui]
layout = "two"                    # 預設版面配置："two" | "three" | "tabs" | "auto"
notify = ["bell", "command"]      # 通知方式："bell" | "osc9" | "command"
notify_command = "notify-send ertangle \"$ERTANGLE_NOTIFY_TEXT\""
notify_min_turn_secs = 10         # 短於此秒數門檻的回合不發送通知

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

[remotes]
# 多主機聚合
workstation = { addr = "100.64.0.5:7420", token_file = "~/.config/ertangle/workstation.token" }
gpu-box = { addr = "100.64.0.8:7420" }

[limits]
session_usd = 5.0                 # 單一 Session 的最大 USD 預算
tree_usd = 15.0                   # 父子 Session 樹狀結構的最大 USD 預算
warn_percent = 80                 # 警告門檻百分比
max_children = 5                  # 每個父 Session 的最大並行子 Session 數量
max_depth = 3                     # 子 Agent 衍生的最大階層深度

[handoff]
warn_percent = 90                 # 額度達 90% 時提示 :handoff 建議
auto = false                      # 額度耗盡時是否自動交接 (預設 false)
fallback = ["codex", "claude:sonnet"]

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

[git]
# Git 與 Worktree 設定 (基於安全性僅讀取全域設定檔)
pre_merge_command = "cargo test"  # 合併前驗證指令；非零結束碼會中止合併
```

> [!TIP]
> 若 `<repo>/.ertangle/instructions.md` 存在 (上限 8 KB)，其內容會在初始化時附加至 Agent 的系統提示詞中。
>
> **專案層級覆寫範圍**：`<repo>/.ertangle/config.toml` 可覆寫 `[defaults]` (含 `worker_order`、`agent`、`role`、`permission`)、`[agents.*]`、`[roles.*]`、`[collab]`、`[handoff]`、`[auto_compact]`、`[agent_spawn]` (`shared_cargo_target`、`shared_worktree_deps`、`symlink_paths`)、`[git]` (`merge_strategy`、`auto_merge_queue`) 與 `[playbooks]`，並可調降 `[limits]` 上限。安全與本機設定 (`agent_spawn.worktree`、`max_effort`、`allowed_models`、`confirm`、`notify_command`、`pre_merge_command`、`[web]`、`[power]`、`[sandbox]`、`[remotes]`、`[sessions]`) 維持僅限全域。在 TUI 的 `:settings` (`Space ,`) 內按 `s` 即可直接切換全域與專案設定。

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

---

## 遠端連線、多主機聚合與 Web PWA

### Tailscale 與自動重連

- 使用 `ertangle daemon --listen tailscale` 啟動，會自動綁定 Tailscale IPv4 位址 (`tailscale ip -4`) 並於 `~/.local/state/ertangle/remote.token` (`0600`) 產生驗證 Token。
- 執行 `ertangle daemon info` 可印出本機 / Tailscale 位址、Token 路徑，以及可直接複製貼上的連線指令。
- 筆電休眠或網路切換後，TUI 會以指數退避 (Exponential Backoff) 自動重新連線，並無縫補齊遺漏的事件。

### 多主機聚合

- 在 `config.toml` 設定 `[remotes]`，或直接執行 `ertangle --remote workstation:7420 --remote gpu-box:7420`。
- 各 Session 會標記主機徽章 (`[workstation]`、`[gpu-box]`)；提示詞、Diff 與核准請求皆會透明地路由至所屬主機。可隨時透過 `:host <target|all>` 篩選檢視。

### 行動端伴隨 Web PWA

- 可在 TUI 透過 `:settings` (`Space ,`)、`:web on [addr]`，或 CLI 指令 `ertangle daemon --web tailscale` 啟用。
- 使用 `Space w` 或 `:web qr` 可在終端機顯示可供掃描的 **Unicode QR Code**。
- 內建於單一執行檔中的純 Rust 零相依性 HTTP/WebSocket 伺服器——支援權限核准橫幅、互動式提問、斜線指令面板、`!` Shell 指令、Markdown 與行內圖片/檔案預覽，以及一鍵 Diff 審查與合併。

---

## 開發與 Commit 前驗證

```bash
make setup-hooks   # 安裝 .git/hooks/pre-commit
make pre-commit    # 執行 cargo fmt、cargo clippy --all-targets -- -D warnings 與 i18n-check
```
