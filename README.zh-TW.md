<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/logo-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/images/logo-light.svg">
  <img src="docs/images/logo.svg" alt="ertangle logo" width="96">
</picture>

# ertangle

[![Crates.io](https://img.shields.io/crates/v/ertangle.svg)](https://crates.io/crates/ertangle)
[![Crates.io Downloads](https://img.shields.io/crates/d/ertangle.svg)](https://crates.io/crates/ertangle)
[![GitHub Release](https://img.shields.io/github/v/release/single9/ertangle.svg)](https://github.com/single9/ertangle/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

[English](README.md) | [繁體中文](README.zh-TW.md)

[官方網站](https://ertangle.single9.net/zh-tw/) | [線上文件](https://ertangle.single9.net/zh-tw/docs/getting-started/)

**在終端機裡同時指揮多家 Coding Agent 平行開發——每個 Agent 擁有獨立的 Git Worktree、透過 MCP 自主協作，並從單一鍵盤驅動的 TUI 完成即時審查與安全合併。**

在同一個專案裡混編 **Claude Code**、**Antigravity (Gemini)**、**OpenCode** 與 **Codex**，互不衝突、不綁定單一廠商，也不用開笨重的 Electron IDE (輕量原生 Rust 常駐 Daemon)。

https://github.com/user-attachments/assets/ead0f695-d0aa-42f3-a4aa-cbc8509b4913

![ertangle TUI 總覽：多 Agent Session 階層、即時串流與 Flow 拓撲圖](docs/images/tui-overview.png)

---

## 核心特色

- **跨廠商多 Agent 協同開發**：同時混合 Claude Code、Antigravity、OpenCode 與 Codex。每個結構化 session 都會自動注入 **22 個 MCP 協作工具**，讓 Coordinator 拆解相依任務、平行啟動 Worker、互傳訊息並自動等待回報。
- **Worktree 隔離 + TUI 行內審查與安全合併**：每個 Worker 在獨立的 `git worktree` (`ertangle/<session>`) 開發不打架。直接在 TUI 看彩色 Diff、按 `c` 逐行留審查意見打回修正、按 `X` 退回單一區塊，確認無誤後按 `M` 安全合併 (遇衝突可用 `:merge --resolve` 委派 Worker 解衝突)。主工作區未 commit 的變更會原樣保留，只有改到相同的檔案，或會把你已暫存的變更一起 commit 時才會拒絕合併。`ertangle clean` 可以清掉各 worktree 共用的 Cargo target，釋放磁碟空間。啟用 `[review]` 後，Worker 完成任務時會自動交給 Reviewer 審查 (優先挑另一家 Agent)，通過才放行合併。也可以用 `[review.suggest]` 設定變更行數或路徑，符合時 Coordinator 會在合併前先問你要不要審查。
- **看得懂的核准提示**：預設的 `auto` 模式會自動核准一般操作，難以復原的操作則會先問你：強制 push、存取 SSH 金鑰，以及刪除專案外的目錄。提示會顯示完整的指令或檔案修改內容，以及需要核准的原因。每一項都可以在 `:settings` 設為先詢問、允許或拒絕。
- **額度感知與跨 Agent 無縫交接**：即時監控各家帳號的 `5h / 7d` 額度。當某家快達上限時，可透過 `:handoff` 把同一個 worktree、分支與自動整理的交接摘要無縫交給另一家 Agent 接棒，發給舊 session 的訊息也會自動轉寄。Session 達到用量上限時會停下並通知 Coordinator，調高上限 (`:budget`) 即可繼續。帳號額度用完時，Session 會保留任務與訊息，額度重置後自動接續。TUI 會顯示各 Session 的 prompt 快取命中率，並在快取過期時提醒。`ertangle stats` 可依 Agent、角色、模型或 Session 彙整 Token 與費用。每個角色也能各自設定 context 上限與允許的模型。
- **常駐 Daemon、多主機聚合與手機 Web PWA**：輕量原生 Rust + Ratatui 打造。按 `q` 離開 TUI 後 Agent 繼續在背景執行。標頭第一列的專案列會顯示每個專案有幾個 Session 在等你、失敗或執行中，按 `Space 1`–`Space 9` 或 `,` / `.` 切換專案，按 `w` 跨專案／跨主機跳轉至待處理請求。按 `Space w` 顯示終端機 QR Code，出門用手機就能看進度、核准權限、回答 Agent 問題與一鍵合併。
- **直接從對話開啟檔案**：點一下訊息裡的連結或檔案路徑就能開啟。程式碼會依語法上色，訊息中的程式碼區塊也一樣，圖片可以直接在終端機裡看。Web 版同樣能開啟檔案與圖片。
- **跨主機協作**：用 6 位數配對碼連接兩台機器一次即雙向可用，不需複製 token。配對後可在同一個 TUI 檢視並操作另一台主機的 Session (`:hosts` 管理已配對主機)，也能把 Worker 派到另一台主機執行。連線一律以 Noise 加密，並可隨時停用或忘記主機。詳見 [CLI](docs/CLI.zh-TW.md)、[TUI 指南](docs/TUI-GUIDE.zh-TW.md#跨主機配對) 與[設定文件](docs/CONFIG.zh-TW.md)。不需要程式碼的工作可用 `ertangle spawn --scratch --project @host` 在拋棄式目錄執行 agent。

```text
開發者 (TUI / CLI / 手機 PWA)
  └─► Coordinator (主工作區 · 規劃任務並管理共享 MCP 任務板)
        ├─► Worker A (claude · worktree @ertangle/ses_a1) ──┐
        └─► Worker B (gemini · worktree @ertangle/ses_b2) ──┴─► 行內 Diff 審查 (c) ─► 安全合併 (M)
```

---

## 快速開始

### 1. 安裝

```bash
# 一行安裝腳本 (支援 Linux x86_64/arm64、macOS arm64/x86_64，含 SHA-256 驗證，會建立 ertangle 與 ert 別名)
curl -fsSL https://raw.githubusercontent.com/single9/ertangle/main/install.sh | sh

# 或透過 crates.io 安裝
cargo install ertangle
```

<details>
<summary>其他安裝方式 (cargo-binstall、手動下載、從 git、原始碼建置、Shell 自動完成)</summary>

**透過 `cargo-binstall` 下載預編譯執行檔**
```bash
cargo binstall ertangle
```

**從 [Releases](https://github.com/single9/ertangle/releases/latest) 手動下載**
```bash
curl -fsSL https://github.com/single9/ertangle/releases/latest/download/ertangle-linux-x86_64.tar.gz | tar -xz
install -m 755 ertangle-linux-x86_64 ~/.local/bin/ertangle
```

**直接從 git 安裝**
```bash
cargo install --git https://github.com/single9/ertangle
# 指定版本 tag：
cargo install --git https://github.com/single9/ertangle --tag v1.7.0
```

**從原始碼建置**
```bash
git clone https://github.com/single9/ertangle && cd ertangle
make install                  # 安裝至 ~/.local/bin/ertangle 並建立 ert 符號連結
make install-completions      # 安裝 bash / zsh / fish 自動完成腳本
```

</details>

**更新**
```bash
ertangle update               # 依原本的安裝方式安裝最新版本
ertangle restart              # 讓執行中的 daemon 換成新版本
```

`ertangle update` 不會重啟 daemon，執行中的 session 不受影響。從原始碼建置的版本不會被變更。詳見 [CLI 參考](docs/CLI.zh-TW.md#更新)。

想讓 daemon 在開機時啟動 (macOS 為登入時)，執行 `ertangle autostart on`，見[開機自動執行](docs/CLI.zh-TW.md#開機自動執行)。

TUI 開啟期間每天最多檢查一次新版本，並在狀態列提示。可在 `:settings` 或以 `[update] check = false` 關閉，詳見[設定](docs/CONFIG.zh-TW.md#新版本檢查-update僅限全域設定)。

### 2. 在任何 Git 專案啟動

```bash
ertangle   # 或短別名：ert
```

常駐 Daemon 會自動在背景啟動。進入 TUI 後：
- 按 **`n`** 建立新 Agent (或執行 **`:playbook coord-review <目標>`** 直接啟動多 Agent 團隊)。
- 按 **`F`** 開啟 **Flow**，按 **`g`** 開啟 **Diff**，按 **`Tab`** 回到 **Overview**。
- 按 **`Space`** 開啟 Helix 風格快捷選單，按 **`:`** 開啟 ertangle 命令列，或按 **`/`** 執行所選 Agent 自己的斜線指令 (兩者都支援 `Tab` 自動完成)。

| 快速鍵 | 功能 |
| --- | --- |
| `n` | 建立新 session (選擇 Agent、Model、角色、Worktree、推理強度) |
| `i` / `Enter` | 送出 prompt (支援 `@檔名` 附加檔案、`!<指令>` 執行 shell、`Alt-Enter` 排隊) |
| `S` | 中斷目前回合並立即送出等待中的 prompt |
| `a` / `A` / `d` | 核准請求：允許這一次 / 這個 session 內不再詢問 / 拒絕 (內容過長時按 `v` 展開) |
| `F` / `g` / `Tab` | 開啟 Flow / 開啟 Diff / 回到 Overview |
| `Space g w` / `Space v k` | 開啟 Worktrees / Tasks 視圖 |
| `c` / `M` / `G` | (Diff 視圖) 行內審查評論 / 安全合併回主分支 / 清理已合併 worktree |
| `Space s m` | 開啟 Model 選擇器 (執行中切換模型) |
| `,` / `.` / `Space 1`–`9` | 切換到專案列的上一個／下一個專案 / 直接切換到該編號的專案 |
| `w` / `:hosts` | 跨專案／跨主機跳轉至下一個待核准或提問 / 管理已配對主機 |
| `Space w` / `Space ,` | 顯示手機 Web 一次性配對 QR Code / 開啟設定面板 |
| `q` | 離開 TUI (Daemon 與 Agent 繼續在背景執行) |

---

## 支援的 Agent

`ertangle` 直接對接各家 Agent 的**原生結構化協定** (不靠脆弱的畫面擷取)，找不到原生介面時自動退回 PTY 直通：

| Agent | 原生協定 | 支援重點 |
| --- | --- | --- |
| **Claude Code** | `stream-json` | 逐字串流、工具呼叫、成本與 5h/7d 額度追蹤、MCP 注入、逐項權限核准轉發 |
| **Antigravity** | `acp` | 完整雙向 ACP、MCP 注入、多模型池額度追蹤 |
| **OpenCode** | `acp` | 完整雙向 ACP、工具呼叫、權限轉發、MCP 注入 |
| **GitHub Copilot** | `acp` | 完整雙向 ACP、提問表單、對話接續、MCP 注入 (需先執行 `copilot login`) |
| **Codex** | `app-server` | 結構化協定與對話接續 (需先執行 `codex login`) |
| **任意 CLI Agent** | `pty` | 自動退回 PTY 直通後備模式 |

詳細啟動指令與協定說明請參閱 [`docs/CLI.zh-TW.md`](docs/CLI.zh-TW.md)，實機相容紀錄請見 [`docs/VERIFICATION.md`](docs/VERIFICATION.md)。

---

## 更多畫面截圖

<details>
<summary>Grid、任務看板、行內 Diff 審查與額度監控</summary>

### Grid：同時看四個 session (`:grid`)
![ertangle Grid 檢視](docs/images/tui-grid.png)

### 任務看板與相依性 (`Tasks` 分頁)
![ertangle 任務看板](docs/images/tui-tasks.png)

### Git Diff 審查與行內註解 (`Diff` 分頁)
![ertangle Diff 審查與行內註解](docs/images/tui-diff-review.png)

### Agent 額度監控 (`:quota`)
![ertangle 額度監控面板](docs/images/tui-quota.png)

</details>

---

## 完整文件

- [**TUI 使用手冊與協作實戰**](docs/TUI-GUIDE.zh-TW.md) — 版面模式、Coordinator + Worker 實戰教學、完整快速鍵一覽與 `:command` 清單。
- [**CLI、MCP 工具與多語言省 Token 工具**](docs/CLI.zh-TW.md) — 完整 CLI 指令、22 個 MCP 協作工具、`ertangle check` / `outline` / `dev` 與支援協定細節。
- [**設定檔、安全政策、遠端多主機與 Web PWA**](docs/CONFIG.zh-TW.md) — `config.toml`、`policy.toml`、環境變數、Tailscale 多主機聚合與手機 Web PWA。
- [**架構設計**](docs/DESIGN.md) · [**驗證紀錄**](docs/VERIFICATION.md) · [**維護清單**](docs/MAINTAINING.md)

---

## 授權條款、致謝與命名由來

- **授權條款**：[MIT License](LICENSE)。
- **致謝**：受 [Orca](https://github.com/stablyai/orca) (MIT) 啟發，從頭獨立實作。
- **命名由來**：`ertangle` (唸作 er-tangle) 結合 **ER** (愛因斯坦—羅森橋) 與 **entangle** (量子糾纏，呼應 ER=EPR 猜想)——每個 Agent 活在獨立宇宙 (Git Worktree) 裡，透過糾纏 (MCP 訊息匯流排) 彼此連結。本專案是 [erbridge](https://github.com/single9/erbridge) 的姊妹專案。
