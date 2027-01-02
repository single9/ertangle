# ertangle — 設計文件

> 目標：用 **Rust + Ratatui** 做一個終端機原生的 ertangle。
> 核心價值是「**多個 agent 互相溝通、協作、平行工作**」，而不是複製 GUI IDE 的圖形功能。

> **已定案的前提 (v1)**
> - 平台：**Linux + macOS** (Unix domain socket + PTY)；Windows 之後再補。
> - daemon：**單一常駐 daemon 管所有 repo** (一個使用者一個 daemon，服務多個專案與多個 TUI)。
> - 相依性：**盡量零 Node**。四家 agent 都走原生介面，ACP 的 npm adapter 只當選配。
>   - OpenCode：原生 `opencode acp`
>   - Claude Code：原生 `claude -p --input-format stream-json --output-format stream-json`
>   - Codex：原生 `codex app-server`
>   - Antigravity：原生 `agy acp` (與 OpenCode 同 ACP 方言)
> - M0 先做骨架，且 daemon / adapter 以 **std thread + blocking IO** 實作 (暫不引入 async runtime)。

> **閱讀須知 (現況 vs. 原始設計)**
> 本文件前半段原寫於動工前。第 4.3、4.4、5 (機制 C)、9、11、12 節已依實作改寫為「現況」；
> 仍保留的原始構想會明確標示「未實作」，彙整於文末「附錄 A：原始設計與未實作項目」。
> 各里程碑的實機驗證紀錄移至 [`VERIFICATION.md`](VERIFICATION.md)。

---

## 0. 一句話定義

`ertangle` 是一個**常駐 daemon + 可拋棄式 TUI 前端**的系統：

- daemon 負責「跑 agent、管 worktree、轉譯各家 agent 協定、當訊息交換中心」。
- TUI 只負責「顯示狀態、收鍵盤輸入、把指令送回 daemon」，因此啟動快、記憶體小、可隨時關掉重開。

它同時對**人** (TUI) 與 **agent** (MCP / CLI / socket) 開介面，所以 agent 可以自己建立 worker、互相傳訊息、回報任務狀態。

---

## 1. 目標與非目標

### 目標
1. 在同一或多個 repo 上，同時跑多個 agent session，互不干擾 (git worktree 隔離)。
2. 讓 agent 之間能**交換訊息、共用任務清單、交接工作**，並可由 agent 自行產生子 agent。
3. 支援 **OpenCode / Claude Code / Codex / Antigravity**，且新 agent 只要寫一個 adapter 就能加入。
4. 啟動 < 200ms、閒置記憶體 < 20MB (不含 agent 子處理程序)，可在 SSH / tmux 中運作。
5. 人可隨時「介入、旁觀、接管」任何 session；所有事件可回溯。

### 非目標 (明確不做)
- 內建瀏覽器 / mobile app / 桌面 GUI / 圖片 PDF 預覽。
- 自己實作 LLM agent loop (我們只做 orchestrator，不重造模型推理)。
- 遠端 SaaS 控制平面 (但架構要留 SSH / remote 的縫)。

---

## 2. 為什麼是這個架構

### 2.1 前端與狀態分離 (daemon + client)
GUI ADE 常見問題是「關掉視窗 = 殺掉 agent」。我們把狀態放在 daemon：

- agent 處理程序的生命週期與 TUI 解耦 → 可以關 TUI、之後再 attach。
- 多個 client (TUI、`ertangle` CLI、未來的 web) 可同時看同一份狀態。
- 事件流是 append-only log → 天然可重播、可審計、可 diff。

### 2.2 為什麼選 ACP 當主要整合面
[Agent Client Protocol](https://agentclientprotocol.com) (Zed 發起，JetBrains 共同推動) 正好就是「**編輯器/客戶端 ↔ coding agent**」的標準，用 JSON-RPC over stdio，具備我們要的一切：

- `initialize` / `session/new` / `session/prompt` / `session/cancel`
- 串流事件 (assistant 訊息、tool call 開始/結束)
- **server→client 的 permission request** (核准)
- 可傳入 **MCP servers** (`session/new` 時帶入) → 我們能把 message bus 注入 agent
- 官方 **Rust crates**：`agent-client-protocol` (runtime) 與 `agent-client-protocol-schema` (型別)

各家現況：

| Agent | ACP 途徑 | 原生程式化途徑 (fallback) |
| --- | --- | --- |
| **OpenCode** | 原生 `opencode acp` | `opencode serve` (HTTP + SSE + OpenAPI)、`opencode run --format json` |
| **Claude Code** | 官方 adapter `claude-agent-acp` (包 Claude Agent SDK) | `claude -p --input-format stream-json --output-format stream-json --verbose` (雙向持久 session) |
| **Codex** | 社群 ACP adapter | `codex app-server` (JSON-RPC，thread/turn/item、approval、auth)、`codex exec --json` |
| **Antigravity** | 原生 `agy acp` (已實測，與 OpenCode 同方言) | `agy -p "prompt"` (headless print)、`--mode`、可管線化 JSON metadata、Antigravity SDK |

> 策略 (零 Node 版)：**原生協定優先**，ACP 為選配。
> OpenCode 與 Antigravity 的原生 ACP (`opencode acp` / `agy acp`) 不需額外 npm 套件，且是最結構化的兩條，
> 因此走 ACP；Claude 走原生 stream-json，Codex 走 `codex app-server`。
> 若連原生協定都沒有，最後手段是 PTY 直通 (raw terminal passthrough)——這條路對「任何」CLI agent 都有效。

---

## 3. 系統架構

```
                          ┌───────────────────────────────────────────────┐
                          │              ertangle (TUI client)                 │
                          │   ratatui · 只渲染 + 收鍵盤 · 可隨時重啟       │
                          └───────────────┬───────────────────────────────┘
                                          │ control socket (Unix, NDJSON / JSON-RPC)
                          ┌───────────────▼───────────────────────────────┐
                          │                aded (daemon)                  │
                          │  ┌───────────┐ ┌──────────┐ ┌──────────────┐  │
                          │  │ Event log │ │ Message  │ │ Task board   │  │
                          │  │ append-   │ │ bus      │ │ (共享任務)    │  │
                          │  │ only      │ │(channels)│ │              │  │
                          │  └───────────┘ └──────────┘ └──────────────┘  │
                          │  ┌──────────────────────────────────────────┐ │
                          │  │ Session supervisor                       │ │
                          │  │ worktree mgr · permission policy · cost  │ │
                          │  └──────────────────────────────────────────┘ │
                          │  ┌──────────────┐   ┌──────────────────────┐  │
                          │  │ MCP server   │   │ Adapter registry     │  │
                          │  │ (bus tools)  │   │ acp | claude | ...   │  │
                          │  └──────┬───────┘   └──────────┬───────────┘  │
                          └─────────┼──────────────────────┼──────────────┘
                                    │ MCP (stdio)          │ spawn + 協定
              ┌─────────────────────┼──────────────────────┼──────────────────────┐
              │                     │                      │                      │
        ┌─────▼─────┐        ┌──────▼──────┐        ┌──────▼──────┐        ┌──────▼──────┐
        │ opencode  │        │ claude code │        │   codex     │        │ antigravity │
        │ acp       │        │ acp / stream│        │ app-server  │        │ agy / acp   │
        └───────────┘        └─────────────┘        └─────────────┘        └─────────────┘
              ▲  每個 agent 都可透過 ertangle MCP tools 或 `ertangle` CLI 呼叫 daemon
```

**單一執行檔、多種模式** (啟動快、部署簡單)：

```
ertangle                 # 等同 ertangle tui：確保 daemon 在跑 → attach
ertangle daemon          # 前景執行 daemon (--detach 可背景化)
ertangle tui             # 純前端
ertangle mcp             # 以 stdio 跑 MCP server (供 agent 子處理程序當 MCP server 用)
ertangle check           # 低 Token 建置、測試與診斷萃取 (支援 Rust、Node、.NET、Python、Godot)
ertangle outline <path>  # 提取符號骨架與行號範圍 (支援 .rs、.ts、.cs、.py、.gd、.tscn、.gdshader)
ertangle dev ...         # 非阻塞背景開發伺服器管理 (自動分配連接埠與就緒探測)
ertangle send/recv/tasks # CLI，給 shell / agent 用
ertangle spawn ...       # 建立 session (可指定 agent、worktree、prompt)
```

daemon 的 socket 放 `$XDG_RUNTIME_DIR/ertangle/daemon.sock` (或 `~/.local/state/ertangle/`)，
`ertangle tui` 找不到就自動 spawn 一個 daemon (類似 `opencode` 的行為)。
自動啟動的 daemon 會以 `setsid` 脫離終端機 (`detach_if_requested`)，因此關閉終端機不會結束 daemon。
手動執行的 `ertangle daemon` 留在前景。

**每個狀態目錄一個 daemon** (`instance.rs`、`listeners.rs`)：以鎖而非 socket 判斷 daemon 是否存在，因為 socket 可能被刪除、取代，或因 `TMPDIR` 不同而找不到，但 daemon 仍占著 Web 連接埠。

- `run_remote` 第一步是對 `<state_dir>/daemon.lock` 取得非阻塞獨占 `flock`，持有到處理程序結束。fd 為 close-on-exec，agent 子處理程序不會繼承。持有者寫入 pid 與 socket 絕對路徑。沒有鎖的舊版 daemon 仍以「socket 有回應」判斷。
- 預設 socket 連不上 (未設 `ERTANGLE_SOCKET`) 時，client 改用鎖檔記錄的路徑。`ensure_daemon` 在鎖被持有時只等待不 spawn，逾時回報 pid，不自動終止任何處理程序。持有者在另一個 socket 上有回應 (`ERTANGLE_SOCKET` 指向別處) 時立即回報該路徑。
- daemon 每 2 秒比對 socket 路徑的 dev+inode，遺失或被取代就重新綁定，既有連線不受影響。路徑上另有回應中的 daemon (不同狀態目錄) 時不搶回。結束時只移除自己的 socket。
- `restart` 在釋放鎖 (`exec`) 前寫入 `daemon.restarting` (30 秒有效)。client 看到標記會等待。若仍有人在空檔取得鎖，它會讀到標記並視為重啟後的 daemon，session 照常自動接續。`ERTANGLE_RESTARTED` 讀一次就移除，agent 不會繼承。
- 設定檔的 `[web]` / `[listen]` 開不起來時以退避方式重試，訊息放在 `State::listener_warnings` 供 TUI 顯示，手動 `:web off` 停止重試，`:web on` 失敗時改為重試新位址。`[listen]` 每次重試前重讀設定，已關閉或改了位址就放棄。這些訊息不寫入事件日誌。命令列指定的位址開不起來仍是致命錯誤。

### 3.1 更新

- **安裝與重啟分開**：`ertangle update` 只換掉執行檔，不會重啟 daemon，何時中斷 session 由使用者決定 (`ertangle restart`)。因此新 client 可能連到舊 daemon，舊 daemon 不認得的請求會回報其版本並提示重啟。
- **安裝方式判斷** (`update.rs`)：發行流程建置時帶有 `ERTANGLE_RELEASE_BUILD` 標記，再加上執行檔上一層目錄的 cargo 安裝紀錄 (`.crates2.json`，沒有時讀 `.crates.toml`)，即可分辨安裝腳本、`cargo binstall`、`cargo install` 與原始碼建置。只看路徑無法分辨，因為安裝腳本與 `make install` 都裝到 `~/.local/bin`。
- **失敗時保留舊檔**：安裝腳本先在同一目錄寫入暫存檔，驗證 SHA-256 並確認能執行後才改名覆蓋。
- **`:update` 使用獨立的處理程序** (`run_detached`)：TUI 執行 `ertangle update` 並讓它以 `setsid` 脫離終端機，因此離開、重新載入 TUI 或關閉終端機都不會中斷更新。`update.lock` 確保本機同時只有一個更新。
- **新版本檢查** (`update/releases.rs`)：由 TUI 觸發，結果存在 state 目錄的 `update-check.json`。查詢前先寫入時間，所以多個 TUI 每天合計只查一次。

---

## 4. 核心抽象

以 `ertangle-core` 定義，所有 adapter 與前端共用。

### 4.1 `AgentKind`
```rust
enum AgentKind { OpenCode, ClaudeCode, Codex, Antigravity, Custom(String) }
```

### 4.2 `Session`
一個 agent 的執行個體。
```rust
struct Session {
    id: SessionId,            // "ses_..."
    kind: AgentKind,
    label: String,            // 人類可讀，例如 "worker/checkout"
    cwd: PathBuf,             // 可能是 worktree 路徑
    worktree: Option<WorktreeRef>,
    role: Role,               // Coordinator | Worker | Reviewer | Custom
    status: SessionStatus,    // Starting | Idle | Busy | WaitingApproval | Exited | Failed
    model: Option<String>,
    cost: Option<Cost>,       // 由 claude/opencode 回報
    parent: Option<SessionId>,// 誰 spawn 的 (agent 或人)
}
```

### 4.3 `Event` (append-only log 的元素)
定義於 `crates/ertangle-core/src/lib.rs`，序列化為 `{"kind": "snake_case", ...}`，外層 `Record { seq, ts, event }`：
```rust
enum Event {
    SessionStarted { session },
    SessionStatus { session, status },
    SessionLabel { session, label },
    SessionNote { session, note },
    UserPrompt { session, text, from, pending, sent_ms, shell }, // pending: 送出時 agent 忙碌，先進 State.pending_prompts
    PromptDelivered { session, text, new_turn }, // agent 讀取了 pending prompt (Claude 回放、Codex userMessage、ACP 開始送出)
    Output { session, text },                  // 串流輸出
    ToolCall { session, name, input, ok, output },
    PermissionRequested { request },
    PermissionResolved { session, req, decision },
    BusMessage { message },                    // agent 之間的訊息
    TaskChanged { task },
    ArtifactShared { artifact },               // 產出的檔案/分支/diff
    ReviewCommented { review },
    SessionExited { session, code },
    Cost { session, cost },
}
```
所有狀態都是 fold(Event) 的結果 (`State`) → TUI 重連時能重建畫面。

`pending` 的 `UserPrompt` 不寫入逐字稿，而是放進 `State.pending_prompts`；收到內容相符的 `PromptDelivered` (回顯與 prompt 相同，或回顯的某一整行等於 prompt 的第一行；只是較長一行的一部分不算) 時，連同更早的 pending prompt 依序移入逐字稿；Session 狀態離開 `Busy` / `WaitingApproval`、結束、額度用完或被移除時全部移入，`SessionCleared` 則直接丟棄。只有能結束某個 pending prompt 的回顯才會寫成 `PromptDelivered`。各 adapter 的訊號：Claude 加 `--replay-user-messages`，以 `isReplay` 的 user 訊息回顯；Codex 以 `userMessage` thread item 回顯 (turn 進行中的 `turn/start` 會併入同一輪)；ACP 同一時間只送一個 `session/prompt`，其餘在 adapter 內排隊，前一輪結束時才送出，送出時回報 `PromptTaken`，佇列清空後才回報 `Idle` (排隊的 prompt 之間不會短暫轉為 `Idle`)；使用者中斷 (`Cancel`) 或遇到用量上限時，等待中的 prompt 不再送出，逐字稿上留一則「N 則未送出」的說明；若改用 `SendNow` (`S` / `:sendnow` / `--now`)，則會中斷目前回合並在不發出 `Idle` 與不丟棄等待清單的情況下依序送出等待中的 prompt (Claude 會自行處理 stdin 中已緩衝的訊息，只需抑制中間 `Idle`；Codex 則在 `turn/completed` 後重送未回顯的輸入；ACP 則不標記 `PromptLine::cancelled`)。只有 session 處於 `Busy` / `WaitingApproval` 時送出的 prompt 才標為 pending；送出失敗時立即移入逐字稿，後面接一則未送出的說明。PTY 不產生 `UserPrompt` 且不支援 `SendNow`。

Prompt 時間放在逐字稿旁的 `State.prompt_logs`，不改逐字稿字串：每筆記錄 prompt 第一行的絕對行號 (前端裁掉的行數加索引，上限裁切與封存時一起前移)、送出時間 (`Record.ts`，經 daemon 佇列者由 `UserPrompt.sent_ms` 帶入進佇列的時間)、是否開啟了一個回合與回合花費時間。回合從 agent 開始處理 prompt 起算，到 Session 離開 `Busy` / `WaitingApproval` 為止。adapter 在前一輪結束但仍忙碌時接手排隊的 prompt，會讓 `PromptDelivered.new_turn` 為 `true`。回合結束時仍未讀取的 prompt，若 Session 在收到其他 prompt 前又從 `Idle` 回到 `Busy`，即由它開啟新回合。daemon 重啟時仍在執行的回合結束時間不明，以 `TurnLost` 事件記錄，不顯示花費時間。使用者的 `!` shell 指令 (`UserPrompt.shell`) 不開啟回合。舊版 snapshot 沒有這些欄位，對應的 prompt 不顯示時間。

### 4.4 Adapter 與 `AgentControl` (現況：同步、std thread)
`crates/ertangle-adapter/src/lib.rs` 以**同步 trait** 實作，沒有 async runtime：

```rust
trait AgentControl: Send + Sync {
    fn send_input(&self, text: &str) -> Result<()>;
    fn cancel(&self) -> Result<()>;
    fn send_now(&self) -> Result<()>;
    fn kill(&self) -> Result<()>;
    fn sleep(&self) -> Result<()>;   // SIGSTOP，預設空實作
    fn wake(&self) -> Result<()>;    // SIGCONT，預設空實作
    fn resolve_permission(&self, req: &str, decision: Decision) -> Result<()>;
    fn transport(&self) -> &'static str;
}
```
啟動時由 adapter 以 `SessionSpec` (kind、cwd、權限政策、`mcp_exe`、初始 prompt…) 建立子處理程序與讀取執行緒，
把各家協定 (ACP、stream-json、app-server、PTY) **正規化成同一組 `AgentEvent`**，經 channel 送給 daemon。
daemon 之上完全不需要知道底下是哪一家。實作位於 `acp.rs`、`claude.rs`、`codex.rs`、`pty.rs`。

### 4.5 訊息與任務
```rust
struct BusMessage {
    id: MsgId,
    from: SessionId,
    to: Target,             // Direct(SessionId) | Channel(String) | Broadcast
    kind: MsgKind,          // Chat | Handoff | Question | Answer | Status | Artifact
    body: String,
    reply_to: Option<MsgId>,
    ts: Timestamp,
}

struct Task {
    id: TaskId,
    title: String,
    detail: String,
    status: TaskStatus,     // Todo | Doing | Blocked | Review | Done
    assignee: Option<SessionId>,
    depends_on: Vec<TaskId>,
    artifacts: Vec<ArtifactRef>,
}
```

---

## 5. Agent 之間如何溝通與協作 (本專案的核心)

提供**三種互補機制**，由強到弱，確保任何 agent 都能參與。

### 機制 A (主要)：把 bus 做成 MCP server，注入每個 agent
daemon 開一個 MCP server (`ertangle mcp`)。spawn agent 時，透過該 agent 自己的 MCP 設定把它接上去：

- Claude Code：`--mcp-config <ertangle.json>`
- Codex：`~/.codex/config.toml` 的 `[mcp_servers.ertangle]` (或在 session 建立時帶入)
- OpenCode：透過環境變數 `OPENCODE_CONFIG_CONTENT` 注入 `mcp.servers.ertangle` (與既有的 `OPENCODE_CONFIG_CONTENT` 深度合併)，並在 ACP `session/new` 傳送空的 `mcpServers` 陣列，避免 OpenCode 驅逐閒置位置服務後遺失動態註冊的 MCP server 或重複啟動子程序 (T138)
- Antigravity：`~/.gemini/antigravity-cli/settings.json` 的 MCP 設定

對 agent 曝露的工具 (語意為「協作原語」)：

| MCP tool | 用途 |
| --- | --- |
| `ertangle_whoami()` | 回傳自己的 session id、role、worktree、branch |
| `ertangle_peers()` | 列出其他 session (id、role、status、正在做什麼) |
| `ertangle_send(to, body, kind?)` | 傳訊息給某個 session / channel / broadcast |
| `ertangle_inbox()` | 讀取尚未處理的訊息 |
| `ertangle_wait(timeout_ms)` | 阻塞等待下一則訊息 (協作交握用) |
| `ertangle_ask(peer, question, timeout_ms)` | 送出問題並等回覆 (request/response) |
| `ertangle_task_list()` / `ertangle_task_create()` / `ertangle_task_update()` | 共用任務看板。`depends_on` 未完成的任務建立為 `blocked` 且不通知負責人，前置任務全部 `done` 後由 daemon 改回 `todo` 並送指派訊息；`task_list` 的 `waiting_on` 列出還沒完成的前置任務；`task_update` 支援 `report` 參數於 `done`/`blocked` 時一鍵向父 session 發送 `TASK_DONE` / `TASK_BLOCKED` |
| `ertangle_spawn(kind?, prompt, worktree?, role?, task_id?, task_title?)` | **agent 產生子 agent** (協調者 → 工作者)，並可同步建立或綁定看板任務 |
| `ertangle_artifact_share(path\|branch\|diff)` | 分享產出 (檔案、分支、diff) 給他人或看板 |
| `ertangle_status(text)` | 更新自己在 TUI 上的狀態字串 (輕量進度回報) |
| `ertangle_diff(session?, stat_only?, paths?, max_lines?)` / `ertangle_merge(...)` | 查詢工作區 diff (支援統計模式、路徑過濾、大型 lockfile / `.Designer.cs` / `*ModelSnapshot.cs` / Godot `*.import` / `*.uid` / `*.translation` 與 `.tscn` / `.tres` 龐大 `Packed*Array(...)` 自動摺疊) 與合併分支 (主工作區未 commit 的變更與分支不重疊時可合併，重疊時拒絕並列出檔名) |
| `ertangle_kill(session)` | 終止呼叫者自己啟動的 session (含後代)；其他主機上的 worker 透過 `XHostKillRelay` 轉送，由 daemon 檢查所有權。本機 worktree 若已可清除就立刻移除，否則在 `note` 說明保留原因 |

> 這是「agent 驅動 orchestration」的關鍵：**協調者 agent 可以直接 `ertangle_spawn` 出 worker**，
> 而 worker 的核准、狀態、訊息全部回到 TUI，人類可隨時介入。

### 機制 B：`ertangle` CLI (給 shell / 不支援 MCP 的 agent)
同一批能力也有 CLI 形式，agent 只要會跑 shell 就能用：

```bash
ertangle whoami
ertangle send --to worker/checkout "請先跑測試再交棒"
ertangle inbox --json
ertangle task create "修正 EU 郵遞區號驗證"
ertangle spawn --kind codex --worktree --role worker "實作 X，完成後 ertangle send --to coordinator done"
ertangle check --quick
ertangle outline src/cmd/check.rs
ertangle dev start
```

CLI 內部直接打 daemon 的 control socket，零額外成本。

### 機制 C (最低共同標準)：檔案信箱
對於不支援 MCP 又不方便跑 CLI 的 agent，daemon 會把收到的訊息同步寫到：

```
<cwd>/.ertangle/mailbox/<session>.jsonl   # 收到的訊息 (daemon 單向寫入，append_mailbox)
```

**未實作**：原設計的 `outbox/<session>.jsonl` (agent 寫入、daemon 以 `notify` 監看後轉發到 bus)、
`tasks.json` 快照與 `AGENTS.md` 片段注入。目前 agent 若要回覆，仍須透過 MCP 或 `ertangle` CLI。

### 協作模式 (由 config 定義 role)
- **Hub-and-spoke**：Coordinator 收需求 → 拆任務 → `ertangle_spawn` 多個 worker (各自 worktree) → worker 回報 → Coordinator 整合。
- **Peer-to-peer**：實作者 ↔ 審查者直接對話 (`ertangle_ask` / `ertangle_send`)，人類只旁觀。
- **Channels**：`#build`、`#review`、`#alerts` 廣播。
- **Handoff** (僅有 `kind=handoff` 訊息類型，會喚醒對方；**未實作**連同 worktree 轉交 session)：一個 agent 把 session 連同 worktree 交給另一個 (換模型/換工具續做)。

### 接續 (resume)

`Session.native_id` 記下 agent 原生的對話 id (adapter 送 `AgentEvent::NativeId` → `Event::SessionNativeId`)。
`Request::Resume` 讓已結束的 session 以 `SessionSpec.resume` 重新啟動 adapter：Claude 加 `--resume`、Codex 改呼叫 `thread/resume`、ACP 改呼叫 `session/load` (回應前的 `session/update` 是歷史重播，一律丟掉)。

- 沿用同一個 ertangle session id，不送 `SessionStarted`；label、worktree、task、收件匣游標都綁在這個 id 上。
- spawn 與 resume 共用 `handlers/session.rs` 的 `launch_session`。每次啟動有一個 run id (`SessionEntry.run`)，ingest 執行緒發現自己不是目前的 run 就停手，舊處理程序遲到的 `Exited` 才不會把剛接回來的 session 標成結束。
- 沒有 `native_id` 等於不能接續：PTY 不送；ACP 只有 agent 宣告 `loadSession` 時才送。
- Claude 的成本是處理程序內累計，接續時以舊的 `Session.cost` 為基底相加 (在 `launch_session` 的 ingest 執行緒裡加，`Event::Cost` 仍是「目前累計值」)。
- daemon 重啟時，執行回合中的 session 自動接續 (`[agent_spawn] auto_resume`)；閒置且可接續者轉為 `Sleeping` (沒有處理程序)，收到匯流排訊息、prompt 或 `wake` 時才接續 (`Shared::wake_dormant`，以 `resume_lock` 保證只啟動一次)，任務不封鎖；其餘轉為 `Failed` 並留 `SessionNote`。
- 額度重置後接續 (`quota_resume.rs`，`[agent_spawn] resume_after_quota`)：
  - `SessionLimited { wait: true }` 設定 `Session.quota_wait` (舊 log 沒有 `wait`，視為 `false`)。進入等待時停掉 agent 處理程序，之後舊處理程序的狀態、備註與 `Exited` 一律忽略。等待中不封鎖任務、不封存、不清除 `pending_prompts`。
  - 重置時間每次由目前的額度資料計算 (`Session::quota_resume_eta`)。`SessionLimited` 與 `QuotaUpdated` 的 `apply` 在額度用完時記下 `QuotaWait.reset_ms`，重置後資料更新了仍知道已經過了重置時間。`spawn_deferred_runner` 的 30 秒週期呼叫 `run_quota_resumes(now_ms)`，每種 agent 每次最多接續一個，依樹深度、等待起點排序。
  - 預計時間超過 6 小時 (`LONG_WAIT_MS`) 時發一次 `QuotaWaitLong`：記在 `QuotaWait`，並列出暫時改為 `blocked` 的任務。接續、交接或放棄等待前先把仍是 `blocked` 且未改派的任務改回 `doing`。TUI 以該事件發通知。
  - 接續前發出 `QuotaWaitResumed` (移除 `pending_prompts`)，啟動後把它們放回 daemon 佇列的最前面。agent 端佇列隨舊處理程序消失，所以必須重送。
  - 互斥：啟動接續的 agent 與結束等待的每條路徑都持有 `resume_lock` (`resume_session` 內部取得)，daemon 自己的接續在鎖內找不到等待就不啟動。
  - 等待中收到的 prompt 與進入等待時的佇列寫進 `pending_prompts`，重啟後仍在。帶附件的 prompt 與排在它後面的留在記憶體佇列，因為附件內容 (單檔最大 5 MB) 不適合寫進事件 log，重啟後會遺失。
  - `Session.quota_streak` 是迴圈防護：已知重置時間的接續算 `failures`，猜測的重試算 `retries` (決定退避)，回合完成 (`Busy` → `Idle`) 或手動接續清除。`failures` 到 3 就不再等待，沒有重置時間的重試在第一次重試 (`retrying_since_ms`，已知重置時間的接續會清除) 24 小時後放棄。
  - daemon 不格式化本地時間，只傳 epoch 毫秒。TUI 與 Web 用自己的時區顯示，給 agent 的訊息用 RFC 3339 UTC。
  - 不接續而結束等待 (kill、rm、超過上限、設定關閉) 時發 `QuotaWaitDropped`，再照一般結束的 session 封鎖任務。
  - daemon 重啟時，只因額度已滿而不能自動接續的 session，若符合同一個判斷 (`should_wait_for_quota`，含 `[handoff] auto`)，發 `QuotaWaitStarted`。
  - 跨主機：由擁有 session 的主機等待與接續。

### 防呆 (避免 agent 無限互傳)
- 每對 session 的訊息速率限制 + 迴圈偵測 (相同 body 連續出現 N 次即斷路)。
- 每個 task 的訊息預算 (token/回合上限)：**未實作**。
- `ertangle_wait` 有 timeout，預設不會永久阻塞。

### 任務回報去重

每次喚醒都是一整個回合，所以同一個任務完成只喚醒一次。回報指以 `TASK_DONE <task_id>` / `TASK_BLOCKED <task_id>` 開頭的直接訊息，以「寄件者 + 狀態 + 任務」為鍵：

- 第一則照常喚醒。之後的副本在任務仍處於該狀態時只進 inbox 與 mailbox：不喚醒、不交給 `ertangle_wait`、不列入未讀提醒。不丟棄，因為內文可能不同。
- 任務離開該狀態 (重開) 或新增 amendment 後，下一則回報重新喚醒。委派合併衝突時也會重置，讓 `TASK_DONE <task_id> conflicts resolved` 能喚醒要求合併者。
- 交接後改投給接手者的訊息，若 10 分鐘內接手者 (或其前任) 已收過同一寄件者的相同內文，直接丟棄。
- 未讀提醒略過已注入對話的訊息 (喚醒提示、`ertangle_wait`、`ertangle_inbox`)。
- 去重記錄只存在記憶體，daemon 重啟後最多多喚醒一次。

---

### 跨主機協作

跨主機功能讓多台自己的機器 (不含他人的機器) 彼此傳訊、spawn worker 與傳送分支。模型刻意簡單：**一台主機一筆紀錄，一條連線雙向使用，配對即完整控制，撤銷就是刪除紀錄。**

#### 主機紀錄與身分

- 每台已配對主機在 `config.toml` 只有一筆 `[hosts.<名稱>]`：`public_key` (釘選的 Noise 靜態公鑰)、`token_file` (配對 token，0600 檔案，不寫入設定檔)、`addr` (選填；省略代表對方沒有監聽，只能走反向通道)、`enabled`、`paired_at`。同一份紀錄同時決定「我能否撥給它」與「我是否接受它撥進來」。
- **身分是公鑰**，表格鍵只是本機別名。別名於配對時由對方宣告的名稱淨化而來 (`[A-Za-z0-9._-]`)，與其他公鑰或保留字 `local` 衝突時加數字後綴；同一把公鑰再次配對沿用原別名。`ertangle hosts rename` 在同一次寫入移動紀錄與 token 檔，並更新 `xhost_workers.json`。對方改自己的名稱不影響配對。
- 指紋是公鑰 SHA-256 的前 16 個十六進位字元。最後上線時間不寫入設定檔，另存 `xhost_peers_seen.json`。
- **停用** (`enabled = false`) 保留紀錄，但雙向都不通：拒絕對方撥入、不再撥給它，並立即中斷既有連線。**忘記** (forget) 刪除紀錄與配對 token 檔並中斷連線，對方的紀錄不受影響，需重新配對。沒有「撤銷」旗標、`via`、`full_control` 或同步兩份紀錄的別名程式碼。
- 舊的 `[remotes]` 與 `[cross_host.peers]` 設定不會遷移，載入時被忽略；測試機重新配對即可。

#### 配對 (`xhost_pake.rs`)

- 接收端 B 顯示 6 位數配對碼，由使用者在發起端 A 輸入，證明看得到 B 螢幕的人核准了配對 (A 上的 agent 無法自行核准)。
- 6 位數碼本身不足以當共享金鑰，因此用 SPAKE2 (`spake2` crate，上游未經獨立安全稽核) 使每次猜測都必須是線上嘗試，再以 HMAC 確認，並以 HKDF 衍生配對 token。配對碼 60 秒失效、失敗一次即作廢，同時只允許一個待處理配對並限制每個來源 IP 的頻率；`[cross_host].allow_unauthenticated_pairing = false` 可停用接受配對。
- 配對一律是對稱的：雙方交換並釘選靜態公鑰，確認 MAC 涵蓋雙方公鑰與 A 可被連回的位址 (`listen_addr`，萬用位址改用連往 B 的來源 IP；沒有監聽時為空)。成功後**每一端各寫入恰好一筆 `[hosts.<名稱>]`**，兩端持有同一個 token 檔內容；任何一步失敗都不留下半套紀錄。重新配對已知主機會覆寫同一筆並重新啟用。
- 配對握手 (`PairInit` / `PairConfirm`) 是唯一允許未認證的明文往來，由 SPAKE2 保護；沒有舊版配對碼轉送、單向配對或明文退路。

#### 認證與傳輸

- 加密連線以 `ERTNOISE` 前導加模式位元組開頭，內層沿用原協定；明文 `Hello` 一律拒絕。模式位元組 `1` 為客戶端的 `IKpsk2`、`2` 為 `NNpsk0`、`3` 為主機連結 (`IKpsk2` 加串流多工)。整段前導是 Noise prologue，連結與客戶端連線無法互相冒用。
- **主機對主機只用 `Noise_IKpsk2`** (稽核事件記為 `IKpsk2-link`)：以紀錄中釘選的公鑰識別對方，配對 token 當 PSK。沒有紀錄、紀錄停用、公鑰不符或 token 不符都在握手階段失敗 (daemon 不回覆即中斷；`IKpsk2` 的 token 錯誤例外：須先回覆交握訊息，由發起端中斷)，並寫入稽核事件 `noise_failed` (記錄原因，如 `unknown_key`、`disabled`，公鑰對得上配對紀錄時也記主機名稱；同一台已知主機的相同原因每小時最多記一筆)。
- **共用 token (`remote.token`) 只給本機 TUI / Web 客戶端**，使用 `Noise_NNpsk0`；它不是主機身分，不能送出轉送請求。TUI 連到已配對主機觀看時，改用該主機紀錄的釘選公鑰與 token (`IKpsk2`)。
- 靜態金鑰首次使用時產生於 `<state dir>/noise_static.key` (0600)。稽核事件另有 `noise_ok`、`key_pinned`。
- **限制**：Web companion 走明文 HTTP (QR 為一次性配對連結)，不受 Noise 保護；本機 Unix socket 不加密；Noise 不隱藏連線的存在、時間與流量大小。

#### 主機連結 (`async_net/`、`xhost_link.rs`、`xhost_reverse.rs`)

- 主機之間是一條 `IKpsk2` 連線，兩端都可以在上面開串流。上層把串流當阻塞式 socket 使用 (`ConnStream::Mux`)：撥入的串流各由一條執行緒跑一般的連線處理 (認證、撤銷、稽核都在該處)，撥出的請求沿用原本的行協定。
- 每台有 `addr` 的已啟用主機，daemon 保持一條連結。每個進行中的請求獨占一條串流，接收端以 `RelayAck` 回覆，用完的串流保留重用 (最多 4 條)，因此慢請求 (如等待 spawn) 不擋其他請求。斷線以 1 秒起、上限 30 秒的指數退避重連；對端拒絕交握時 (如本機已被停用) 上限改為 10 分鐘。退避期間的傳送立即失敗，但距上次嘗試已滿 30 秒時會先立刻重連一次。進行中的請求與 `ask` 立即以 `timed_out` 失敗。
- 沒有監聽的機器 (例如筆電) 只撥出：B 在 A 撥入的連結上收到第一條串流後，把該連結登記為通往 A 的路由，需要時自己開串流送請求；bundle 的二進位區塊也走同一路徑。A 對這些串流的每個請求，都以連線釘選的公鑰找出 `[hosts]` 紀錄並重新檢查 `enabled`，未宣告用途的串流只接受轉送類請求，其他一律丟棄並記 `relay_gate` (`reverse_relay_only`)。
- 選路順序：已建立的自有連結 → 對方撥入的連結 → 撥接 `addr`；沒有位址又沒有連結即立即失敗。雙方都有監聽時各自維持一條連結，不做去重。
- 連結維持：daemon 每 5 秒比對設定，對每筆已啟用且有 `addr` 與公鑰的紀錄保持連結。停用、改名、忘記主機時，撥出與撥入的連結都立即關閉。

##### 串流用途與 client 代理 (`xhost_proxy.rs`)

連結上的串流分兩種，由開啟端寫的第一行決定：

| 用途 | 第一行 | 服務端行為 | 窗口 |
| --- | --- | --- | --- |
| 請求串流 (預設) | `Hello` (撥號端) 或直接是轉送請求 (接聽端) | 只做主機間轉送 | 64 KiB (帶 bundle 時 4 MiB) |
| client 串流 | `ClientStream` | 一條完整的 client 連線，與直接撥入的配對 TUI 相同 | 4 MiB |

- 兩個方向的串流都支援 client 用途。身分取自連結本身 (撥入端是 `IKpsk2` 認出的主機，撥出端是釘選公鑰對應的 `[hosts]` 紀錄)，之後仍要送 `Hello` 並照一般連線認證、撤銷；稽核記 `client_stream` (`direct` 為對方撥入的連結，`reverse` 為本機撥出的連結)。`ClientStream` 出現在其他連線或不是第一行時回錯誤。
- 檢視端：TUI 連本機 Unix socket，第一個請求 (認證用 `Hello` 除外) 送 `ProxyHost { host }`。daemon 依一般選路開 client 串流，回 `Ok` 後兩邊逐位元組轉送。只接受 Unix socket 連線：遠端 `IK`/`NN` client、Web 與連結串流一律拒絕，因此不會多跳。主機不存在、停用或離線時立即回「無法連線」錯誤，連線保持可用。
- 關閉：任一端關閉即關閉另一端。連結中斷時，若下行資料停在行尾，先送一行 `Error` 再關閉。撤銷、停用主機會關閉已綁定的 client 串流與連結。
- 流量控制：停住的 TUI 只用完自己串流的 credit，不影響同一連結的其他串流；兩端寫入停滯超過 60 秒即關閉該串流。

##### 串流框架 (`async_net/wire.rs`)

每個 Noise record 是一個 frame：1 位元組型別加大端序欄位。

| frame | 內容 | 說明 |
| --- | --- | --- |
| `Open` | `id`、`window` | 開串流；`window` 為雙向的接收窗口。撥號端用奇數 `id`，接聽端用偶數 |
| `Data` | `id`、位元組 | 消耗傳送端的 credit；單一 frame 最多 60 KiB |
| `Credit` | `id`、`n` | 接收端取走資料後歸還 `n` 位元組 |
| `Close` | `id` | 雙向關閉，對方回一個 `Close` |
| `Ping` / `Pong` | 序號 | 心跳 |

- 窗口：請求串流 64 KiB，傳輸 4 MiB；接收消耗達窗口四分之一即歸還。超出 credit、開錯奇偶或超過 256 條串流視為違反協定，中斷連結。
- 心跳：兩端每 15 秒各送一次 `Ping`，超過間隔加 10 秒沒收到任何 frame 即中斷。即使正在收資料也照送，單向大量傳輸時，傳送端靠接收端的 `Ping` 得知連結仍在。
- **順序規則**：
  1. `Open` 先於該串流的資料 (走控制佇列，且在串流把手建立前就送出)。
  2. `Close` 排在該串流資料之後 (走資料佇列)。
  3. 控制 frame 超車資料 (寫入端先清空控制佇列)，停滯的串流不會擋住連結。
  4. 先還原接收額度，再送出讓對方使用它的 `Credit`。
- 執行緒模型：tokio runtime (1 個 worker) 在第一次需要連結時才啟動。等待 credit 或佇列空位都發生在呼叫端執行緒，每個等待都有逾時或由心跳中斷；runtime 執行緒上呼叫阻塞 API 由 debug assertion 抓出。

#### 訊息轉送

位址 `project@host:target` 由發送方 daemon 以 `BusRelay` 請求投遞進對應專案的收件匣。

- 只有已配對且啟用的主機能送出轉送請求；未配對一律以 `not_paired` 拒絕，並提示執行 `ertangle hosts pair`。轉送來源一律取自連線認證到的主機 (`relay_origin`)，frame 內的 `origin_host` 只是顯示名稱。
- 離線立即失敗，不排隊、不自動重試；跨主機 `ertangle_ask` 沿用 60 秒逾時，投遞失敗回傳 `timed_out` 並附 `reason`。
- 迴圈與流量：訊息帶跳數 (回覆已轉送訊息時加一)，超過 `CrossHostCfg::MAX_HOPS` 即丟棄並回報；每個遠端主機每分鐘 `RATE_LIMIT_PER_MIN` 則，收發兩端各自限制 (皆為常數，不可由設定調整)。
- 任務以 `task@host` 引用，各 daemon 的任務板互不共用。

#### 專案解析

發送端只送專案名稱 (`project_root` 為空)，接收端以自己 session 的專案根目錄依名稱解析 (`xhost.rs`，`resolve_peer_project`)：名稱完全相符才使用；只有子字串相近時詢問接收端使用者 (稽核原因 `asked_similar`)；都沒有就回報 `NoProjectMatch` 並建議改用 `scratch@host`。沒有 `project_map`，也不會 clone 缺少的專案。

#### spawn、取回與合併 (`xhost_spawn.rs`)

- `ertangle_spawn` (`project = "project@host"`) 送出 `XHostSpawnRelay`。已配對即完整控制，不詢問同意；遠端 worker 的權限以常數上限 `CrossHostCfg::MAX_SPAWN_PERMISSION` (`auto`) 封頂，**永不 `bypass`**，對方帶來的 `args` 與 `inherit_from` 由 `sanitize_peer_spawn` 一律清除。spawn 成功時以 `Frame::XferProgress` 通知接收端 TUI「<主機> 已在「<專案>」啟動 <標籤>」，並寫入稽核。
- worker 在獨立 worktree 分支提交後，發送端執行 `ertangle_diff` / `ertangle_merge` 時透過 `XHostFetchRelay` 以分塊 bundle 拉取遠端分支 (僅含已提交內容) 至 `refs/ertangle/xfer/<host>/<branch>` 再檢視或合併；`XHostKillRelay` 沿 `handed_off_to` 結束遠端 worker。

#### bundle 傳輸 (`xfer.rs`、`xfer_codec.rs`)

- 發送方以 `XferStart { target: "project@host", branch }` 啟動，先用 `Bases` 取得接收端已有的 commit，只打包缺少的部分 (`git bundle create <branch> --not <共同基底>`)；沒有共同祖先就拒絕並說明原因，只傳已提交的分支。
- 內容切成 1 MiB 區塊，每塊帶序號與 SHA-256，另有整體 SHA-256；接收端暫存於 `<state dir>/xfer`，有總量上限與 24 小時無進展清除。斷線重連後發送方重新 `Begin`，接收端回報缺少的區塊，只補送缺少的部分。`Finish` 時驗證整體雜湊與 `git bundle verify`，成功後匯入 `refs/ertangle/xfer/<branch>` (不動工作目錄)。失敗時以指數退避自動重試，之後標為失敗，可用 `XferResume` 手動接續。上限與重試次數為 `CrossHostCfg::DEFAULT_*` 常數。
- 二進位區塊訊框：一行 JSON 標頭 (`XferRelay`，含 `req_id`、`blob_len` 與 `payload`) 加上剛好 `blob_len` 位元組的原始資料，不做 base64；沒有 JSON 退路。接收端在配置或讀取前先檢查 `blob_len` 不得超過上限 (區塊大小 1 MiB 加 4 KiB)，讀取有整體 30 秒期限且使用有界緩衝；超過上限、未協商、截斷、逾時或雜湊不符一律回報錯誤並關閉連線。

#### scratch session (`scratch.rs`)

`SpawnRequest.scratch` (`scratch@host` 為語法糖) 讓 session 在 `<state dir>/scratch/<session id>/` (權限 0700) 執行，不建 worktree，也不做專案解析 (稽核原因 `scratch`)。

- scratch session 移除時不封存、丟棄對話紀錄，其內容事件 (prompt、輸出、工具呼叫、權限與提問、佇列、checkpoint) 不寫入 `events.jsonl`，rotation 快照亦剔除。`diff`／`merge` 一律回報沒有分支。
- 刪除只接受正規化後直接位於 scratch 根目錄下的實體目錄 (不跟隨符號連結)。清除時機：`rm`、`kill` (含 `XHostKillRelay`)、sweeper 的 TTL 與孤立目錄清除、daemon 啟動時。目錄在 `SessionStarted` 之後才建立，清除不會誤刪進行中的 spawn。
- 上限 (`scratch_max_sessions`、`scratch_max_mb`、`scratch_ttl_hours`，仍是設定) 在同一把鎖內計數並保留名額；子 session 與 handoff 接手者同樣標記為 scratch，目錄在最後一個執行中的 session 結束後才刪除。附件寫入 `attachments/` 子目錄，避免對端以檔名放入 agent 設定檔。

#### 稽核

跨主機訊息送出與接收、傳輸 (`xfer_start` / `xfer_resume` / `xfer_complete` / `xfer_fail`，接收端 `xfer_recv_*`)、spawn (`spawn_send` / `spawn_recv`)、取回與合併 (`xhost_fetch` / `xhost_merge`)、主機管理 (`host_disable` / `host_enable` / `host_rename` / `host_forget`)、配對 (`pair_ok` / `pair_failed` / `pair_saved`) 與每個被拒絕的請求 (`not_paired` / `rate_limit` / `hop_loop` 等) 都以 `Event::XHostAudit` 寫入既有 event log，欄位為操作、來源主機、專案、目標、結果、原因，另有大小、SHA-256 與 ID。絕不記錄訊息內文或 bundle 內容；寫入時沿用 `redact_secrets`。以 `ertangle replay --xhost [--host <名稱>] [--project <名稱>]` 查詢。

#### 管理入口

CLI `ertangle hosts` (列出、`pair`、`rename`、`forget`、`enable` / `disable`、`status`) 與 TUI `:hosts` 面板、設定頁「已配對主機與裝置」是同一批狀態的入口，一律透過本機 daemon (`Request::XHostPeers` / `XHostPair` / `XHostConfig`)，TUI 與 CLI 不直接改 `[hosts]`。TUI 另以 `[hosts]` 中已啟用且有位址的主機建立觀看連線。

## 6. Control API (daemon ↔ client)

- 傳輸：Unix domain socket，`newline-delimited JSON` (先求簡單；未來可換 JSON-RPC 2.0)。
- 語意：client 訂閱事件流 + 送命令。

```
→ {"op":"hello","client":"tui","since":12345}     # since = 從哪個 seq 之後補事件
← {"ev":"event","seq":12346,"body":{...}}          # 事件串流 (server push)
→ {"op":"spawn","kind":"claude","prompt":"...","worktree":true,"role":"worker","transport":"auto","permission":"auto"}
→ {"op":"prompt","session":"ses_1","text":"..."}
→ {"op":"permission","session":"ses_1","req":"r7","decision":"allow"}
→ {"op":"bus.send","to":{"channel":"review"},"body":"..."}
→ {"op":"task.update","id":"t3","status":"done"}
```

TUI 斷線重連時帶 `since`，daemon 從 event log 補齊 → 畫面無縫重建。
事件以 `seq` 單調遞增，log 落地為 `.ertangle/log/events.jsonl` (可選 rotate / 上限)。
另提供 `Request::RefreshAuth` 讓本機 `:login <agent>` 結束後即時重新探測帳號驗證狀態 (T141)。

---

## 7. TUI 設計 (Ratatui)

### 7.1 版面
```
 0 全部   1 acme ●   2 portal ●                              claude:5h 剩58%

⠹ coord            │ worker-api · ctx 36k/1M 4% · claude-sonnet-4-5
▌  ⠹ worker-api    │ » [coord] 實作 /api/login
   ○ worker-ui     │ ▸ 3 個工具 · …
                   │ 完成，8 個測試通過。
───────────────────┴────────────────────────────────────────────────
 › 按 i 或 Enter 開始輸入

 Space 選單  : 命令  ? 說明  q 離開
```

間距、顏色、圖示與元件規格見 [TUI-DESIGN-SYSTEM.md](TUI-DESIGN-SYSTEM.md)。

- 三欄之間以一條淡色直線分隔。
- **左**：session 樹，以縮排表示父子關係，狀態以顏色與符號表示 (●忙 ○閒 ◆待核准 ✗失敗)。
- **中**：選定 session 的對話/工具呼叫/diff (結構化渲染；無法結構化時 fallback 成 PTY 原始輸出)。
  - 逐字稿會即時渲染 **Markdown**：標題、粗體／斜體／刪除線、行內程式碼、連結、無序／有序／工作清單、引言、分隔線、圍籬程式碼區塊 (含語言標籤與底色)、GFM 表格 (含對齊)。
  - ertangle 的語意前綴分色：`❯`、`»`、`⌘` (使用者、其他 agent 的 prompt 與命令，畫成左側的彩色直線 `┃`、內文粗體)、`💭` (思考，暗色斜體)、`▸` (工具呼叫，次要文字色)、`💬` (審查註解，洋紅)。
  - 支援翻頁捲動與「跟隨最新」(follow-tail)，右側顯示捲軸；滾輪可捲動，滑鼠拖曳可直接選取逐字稿 (只含中央區塊) 並複製 (整行選取的內容為 Markdown 原始碼，部分選取的行照畫面文字，每個畫面列以 `WrapRowMeta.source` 指向其逐字稿行)；`F2` 可關閉滑鼠擷取改用終端機原生選取；`t` 可在渲染後與原始文字間切換。
  - `💭` 思考行預設隱藏 (`T` 或 `/thoughts` 切換)，避免長篇思考拖慢渲染。
  - `Y` 或 `/copy` 複製中央主要區塊 (不含側欄與邊框)，在 SSH / tmux 下也不需終端機原生選取。
  - 每次複製都先送 OSC 52 (tmux 下用 passthrough)，讓終端機顯示自己的通知；非 SSH 時再以 `pbcopy` / `wl-copy` / `xclip` / `xsel` 複製。超過 74,994 位元組的序列只在沒有原生工具可用時送出。
  - Diff 視圖每行附舊／新檔行號邊欄，標題顯示 `+N -M` 統計，`{` / `}` 可跳 hunk。
- **右**：Flow 與 bus 活動流，預設隱藏，按 `b` 顯示 (寬度 `>= 130` 時停靠，否則覆蓋主視圖)。
- **Tasks 視圖** (中央，`Space v k` 或 `:tasks`)：任務依狀態分組，顯示負責人與前置任務，下方是選取任務的說明；`Enter` 跳到負責人，`:task-status` 改狀態。`Task` 沒有專案欄位，只看本專案時用負責人或建立者的 session 判斷，兩者都沒有就顯示。
- **底**：輸入框只放對 agent 說的話，`@session` 指定對象、`#channel` 廣播、`/` 是 agent 自己的指令。操作 ertangle 的輸入 (`:` 命令、`f` 搜尋、`Ctrl-K` 跳轉、配對碼) 在最底列，不動到輸入框的草稿。
- **標頭**：兩列。上排為專案列與 agent 額度，下排平常留白，在其他視圖顯示 `‹ Overview`，之後是主機標籤、Bus 新訊息數與非預設的切換狀態。
- **Diff 視圖**：每個 worktree 的 `git diff`，可對行下註解並送回該 agent (借用 Antigravity/Orca 的 review 迴圈概念)。

### 7.2 關鍵按鍵
(與 `README.md`「TUI 按鍵」同步；以 README 為準。)

| 鍵 | 動作 |
| --- | --- |
| `j` / `k`、↑ / ↓ | 選擇 session (在 Diff 視圖則為移動 diff 行游標) |
| 滑鼠拖曳 | 在逐字稿上選取 (只含中央區塊，不含側欄與邊框)，放開即複製 (整行為 Markdown，部分為畫面文字) |
| 滑鼠滾輪 | 捲動逐字稿 (Diff 視圖則移動 diff 游標) |
| `F2` | 切換滑鼠擷取 (預設開啟；關閉後可用終端機原生拖曳選取，`Shift`+拖曳在開啟時也可原生選取) |
| `[` / `]` | 在任何視圖切換上一個 / 下一個 session |
| `Tab` / `F` / `g` | 從其他視圖回到 Overview / 開關 Flow / 開關 Diff。Worktrees 與 Tasks 由 `Space` 選單或命令開啟 |
| `t` | 切換逐字稿顯示：Markdown 渲染 ↔ 原始文字 |
| `T` (或 `/thoughts`) | 顯示 / 隱藏 agent 的思考行 (`💭`；預設隱藏以減少渲染量) |
| `Y` 或 `/copy` | 複製中央主要區塊 (逐字稿 / diff / worktrees)，不含側欄與邊框 |
| `PgUp` / `PgDn` (或 `Ctrl-U` / `Ctrl-D`) | 逐字稿 / diff 翻頁捲動 (捲動後暫停跟隨，逐字稿右下角顯示 `End 回到最新 ↓`) |
| `Home` / `End` | 跳到最前 / 回到跟隨最新輸出 |
| `{` / `}` | (Diff 視圖) 跳到上一個 / 下一個 hunk (`@@`) |
| `i` / `Enter` | 對選取 session 送 prompt (支援 `@peer 訊息`、`#channel 訊息`、`/命令`) |
| `←` / `→`、`Home` / `End`、`Delete` | 在輸入框移動游標 / 跳到頭尾 / 刪除字元 (支援中文等寬字元與 bracketed paste) |
| `n` | 建立 session：`<agent> <prompt>` (`Ctrl-T` 切換是否開 worktree) |
| `m` | 送訊息到匯流排 (agent 之間溝通) |
| `c` | (Diff 視圖) 對目前選取的 diff 行下審查註解並送回 agent 修改 |
| `M` / `G` | 合併選取 session 的 worktree 分支回主工作區 / 清理已結束 worktree |
| `z` | 切換選取 session 的休眠 (`SIGSTOP`) / 喚醒 (`SIGCONT`) |
| `:` 或 `Ctrl-P` | 在最底列開啟命令列 (`spawn` / `merge` / `diff` / `gc` / `sleep` / `wake` / `task` / `copy` / `shutdown`) |
| `Ctrl-K` | Jump-Anywhere：關鍵字快速跳轉至任何 session |
| `a` / `A` / `d` | 允許一次 / 這個 session 內的相同操作都允許 / 拒絕待核准請求 |
| `x` / `K` | 中斷當前回合 / 結束 session |
| `r` | 向 daemon 重新要求快照與重整目前視圖 |
| `q` | 離開 TUI (daemon 與 agent 續跑) |
| `Q` | 關閉 daemon：結束所有 agent、移除 socket (等同 `/shutdown`) |

### 7.3 效能策略
- TUI 只持有「渲染所需」的鏡像狀態；逐字稿以 ring buffer (`TRANSCRIPT_CAP`) 上限，避免長對話吃記憶體。
- 事件批次渲染 (~30–60fps 上限)，串流 delta 合併後再重繪。
- 逐字稿 Markdown 渲染結果以 `(session, seq, 寬度, 模式)` 為鍵快取，只有來源或寬度變動時才重算；大量輸出時只取可見視窗。

### 7.4 多主機路由與暫停 TUI 直通生命週期
- **嚴格 `HostRouter` 路由 (T142/T143)**：`HostRouter` 依 `session_to_host` 與目標主機名稱直接路由請求；若目標主機未連線或找不到對應 writer，直接回報錯誤，絕不靜默回退至 `active_host`。遠端主機管理由 `HostManager` 為每台主機配置獨立控制通道與退避重連 (`5s → 15s → 60s`)。
- **暫停 TUI 直通生命週期 (T141)**：`:login <agent>` 與 `:shell` / `:interactive` 透過 RAII guard 暫停 TUI (離開 alternate screen、停用 raw mode、在父行程忽略 `SIGINT`/`SIGQUIT`)，執行原生互動式子行程，結束時 (包含非零結束碼或 `Ctrl-C`) 一律恢復 raw mode、alternate screen 並觸發完整重繪。

---

## 8. 工作區與 Git worktree

- 每個「要寫檔的」session 預設配一個 worktree：`git worktree add .ertangle/wt/<session> -b ertangle/<label>`。
- 跨語言相依性與未追蹤設定檔自動掛載 (`[agent_spawn] shared_worktree_deps = true`，預設開啟)：建立 worktree 時自動為主工作區未進版控的 `node_modules`、`.venv`、`.env*` (排除 `.example`/`.sample`/`.template`) 與 `appsettings.Development.json` 建立符號連結 (記錄於 `.ertangle/provisioned_links`)，針對 Godot 專案建立獨立 `.godot/` 目錄並以符號連結共用 `.godot/imported` 資產快取，同步複製 `global_script_class_cache.cfg`、`uid_cache.bin` 與 `extension_list.cfg`；自動將 `node_modules/.bin` 與 `.venv/bin` 加入 `PATH`、注入 `DOTNET_NOLOGO=1` 與 `DOTNET_CLI_TELEMETRY_OPTOUT=1`；移除 worktree 時自動安全清理連結，不影響主工作區。
- 唯讀 session (reviewer) 可共用主 checkout (唯讀)。
- daemon 提供：列出 worktree、取 diff、合併回主分支、開 PR (呼叫 `gh` 或 `git`)。
- 衝突處理：以「一個 worktree 一個 branch」為原則，避免同時改同一檔；需要整合時由 coordinator/人類決定。
- 清理：session 結束後 worktree 預設保留 (供檢視)，可 `/gc` 清除。
- 接續時補回 worktree：已移除 worktree (例如合併後自動封存) 的 session 被接續時，在原路徑重建 worktree；分支已刪除就從主工作區 `HEAD` 重新建立，使該 worker 之後仍可合併。
- 指派任務給閒置 worker 時，若其 worktree 乾淨、位於自己的分支且沒有主工作區缺少的 commit，先快轉 (`--ff-only`) 到主工作區 `HEAD`；squash 合併後分支不是 `HEAD` 的祖先，維持原狀。

---

---

## 9. 權限、核准與安全

- **統一核准通道**：ACP 的 permission request、Codex 的 approval、Antigravity 的 confirm
  全部轉成 `PermissionRequested` 事件 → TUI 跳出 `[a]llow / [d]eny / [A]lways` 提示。
- **統一權限政策 (M1 已實作)**：`PermissionPolicy` (`Ask` / `Auto` / `Bypass`) 由 client 指定，
  adapter 翻譯成各家原生機制：

  | 政策 | ACP (OpenCode / Antigravity) | Claude Code | Codex |
  | --- | --- | --- | --- |
  | `Ask` | 轉發 `session/request_permission` | `--permission-mode manual` | `approvalPolicy: untrusted` |
  | `Auto` (預設) | adapter 代核准 (`allow_once`) | `--permission-mode acceptEdits` | `approvalPolicy: on-request` |
  | `Bypass` | adapter 代核准 (`allow_always`) | `--dangerously-skip-permissions` | `approvalPolicy: never` |
- **Policy engine** (`~/.config/ertangle/policy.toml`；專案的 `.ertangle/policy.toml` 只能加嚴；生效範圍與缺口見 T04、T205、T206)：
  - `core::risk` 以類似 shell 的方式解析指令並找出高風險操作；`PolicyEngine::review` 得出 `Deny` / `Confirm` / `Allow` / `Pass`，
    再由 daemon 的 `permission::decide` 搭配 session 政策決定。
  - 禁止 (`Deny`)：刪除根目錄、家目錄或系統目錄、格式化磁碟，以及自訂的 `deny`
  - 先詢問 (`Confirm`，`Auto` 也問)：強制 push、存取 SSH 金鑰、刪除專案與暫存目錄以外的目錄。
    `[risks]` 可將各項改為 `allow` (回到 session 政策) 或 `deny`，設定面板直接寫入全域 `policy.toml`
  - `PermissionRequest.risks` 帶出需要核准的操作與目標，`once_only` 表示 `AllowAlways` 不會被記住；
    TUI 以 `core::view_request` 還原完整請求 (`tui::approval`)，Web 版有對應的 JS 實作 (測試以 node 執行並與 core 比對)
  - 請求自己指明的執行目錄 (`cwd` / `Cwd` / `workdir` / `working_directory`) 優先於 session 的目錄 (`RiskContext::run_in`)，但不會被當成專案目錄；子 shell、`$(…)` 與 `sh -c` 內的 `cd` 只在其中有效
  - Codex 的改檔核准只帶 `itemId`，adapter 以 `item/started` 記下的 `changes` 補上檔案 (`paths`)；檔案不明、要求整個目錄 (`grantRoot`) 或 `Permissions` 類請求設為 `once_only`
  - 規則檔無法讀取時沿用 `Inner::policy`，並在 state 目錄的 `policy-last.toml` 保留一份供重新啟動使用；沒有可用的規則，或專案的規則檔有錯時，該 session 的 `allow` 清空並以 `Ask` 處理，原因放在 `PermissionRequest.note`
  - 允許 (`Allow`)：`Read`、`Grep`、`Glob`、`git status`、`git diff`、`git log`
  - `AllowAlways` 由 daemon 依「操作 + 目標」記住 (`Inner::grants`，只在記憶體中，session 結束時清除)；
    adapter 只會收到 `Allow`，避免 agent 自行記住較寬的範圍而不再詢問。
- **預設最小權限**：Claude 用 `--permission-mode` + `--allowedTools`；Codex 用 sandbox + approval policy；
  對「不受信任的 repo」走 `--bare` (不載入 hooks/plugins/CLAUDE.md)。
- **秘密保護**：`redact_secrets` 套用在寫入事件 log 以及所有 MCP 工具回傳 (在 `tools/call` 統一出口進行敏感金鑰樣式過濾)。
- **審計**：所有事件落地成 jsonl，可事後重建「誰在何時批准了什麼」。

### 開機自動執行

`ertangle autostart` 只管理磁碟上的啟動項目檔 (systemd user unit 或 LaunchAgent)，不啟動也不停止 daemon，因此 `enable` / `disable` 不帶 `--now`，macOS 也不呼叫 `launchctl`。否則會啟動第二個 daemon，或結束正在執行的那一個。

- **重試**：`[listen]` 或 `[web]` 設為 `tailscale` 時，剛開機 Tailscale 常常還沒就緒，啟動會失敗。unit 以 `Restart=on-failure`、`RestartSec=10`、`StartLimitBurst=30` 重試約 5 分鐘。
- **第二個 daemon**：啟動項目檔帶 `ERTANGLE_AUTOSTART=1`。已有 daemon 時 (例如先開了 TUI) 直接以 0 結束，不觸發重試。啟動時即移除此變數，agent 不會繼承。
- **`OOMPolicy=continue`**：預設值下，agent 的任一子處理程序 (例如 rustc) 被 OOM killer 結束就會停掉 daemon 與所有 agent。
- **`KillMode=mixed`**：停止時只先通知 daemon，避免 agent 比 daemon 先結束而被記為已結束，開機後無法自動接續。
- **環境變數**：只寫入過濾後的 `PATH` (agent 常安裝在 nvm 目錄) 與少數路徑、語系、malloc 變數。其他變數可能含機密，一律不複製。
- **工作目錄**：daemon 的 `default_cwd` 是家目錄。Web 版不會因此開放整個家目錄：`default_cwd` 包含家目錄時不列入可開啟檔案的範圍。Session 目錄包含家目錄時仍可開啟一般檔案，但家目錄下的隱藏檔與隱藏目錄除外。
- **廣播**：人類送出的廣播與 channel 訊息由本機 client 帶上目前專案，否則會落到沒有任何 session 的家目錄。

---

## 10. 資源與效能目標

| 項目 | 目標 |
| --- | --- |
| `ertangle` TUI 冷啟動 | < 150 ms |
| TUI 常駐 RSS | < 20 MB |
| daemon 閒置 RSS (不含 agent) | < 25 MB |
| 事件延遲 (agent→TUI) | < 50 ms |
| 支援同時 session 數 | 16+ (受 agent 本身資源限制) |
| 前端崩潰 | 不影響任何 agent；重啟後自動復原畫面 |

要點：**我們自己的程式碼保持輕量**；真正耗記憶體的是 agent 子處理程序 (Node/Python)，
daemon 可選擇性讓閒置 session 進入休眠 (保留狀態、暫停子處理程序)。

---

## 11. 技術選型 (現況)

實際相依性 (`Cargo.toml` workspace)：

| 用途 | crate / 做法 | 備註 |
| --- | --- | --- |
| TUI | `ratatui` + `crossterm`、`unicode-width` | Markdown 渲染器自寫 (`markdown.rs`) |
| 並行模型 | `std::thread` + `std::sync::mpsc`，blocking IO | daemon 核心與客戶端路徑為同步；`tokio` 只用於主機連結 (`async_net`)，不傳染到核心與 adapter |
| ACP client | 手寫 JSON-RPC (`acp.rs`) | 不用 `agent-client-protocol`：只需子集，且避免跟著 schema 升版 |
| MCP server | 手寫 stdio JSON-RPC (`mcp.rs`) | 不用 `rmcp`：只需 `initialize`／`tools/list`／`tools/call` |
| 序列化 | `serde` / `serde_json` | |
| 本地 socket | `std::os::unix::net::UnixListener` | 遠端為 `std::net::TcpListener` + token |
| PTY fallback | `portable-pty` | |
| git | 以子處理程序呼叫 `git` (worktree 用 CLI 較穩) | 不用 `git2` |
| CLI | `clap` (derive) | |
| 日誌 | `tracing` + `tracing-subscriber` | |
| id | `uuid` | 時間戳直接用 `SystemTime`，不用 `jiff`／`chrono` |
| 路徑 | 自行解析 `XDG_*` 環境變數 | 不用 `etcetera`／`directories` |
| 錯誤 | `anyhow`／`thiserror` | |

未採用且無對應程式碼：`notify` (見 5 的機制 C)、`rmcp`、`git2`、`jiff`、`etcetera`。

---

## 12. Repo 結構 (Cargo workspace)

```
ertangle/
├─ Cargo.toml                # workspace
├─ crates/
│  ├─ ertangle-core/              # 領域型別、Event、fold/state、bus、task
│  ├─ ertangle-protocol/          # control API 與 bus 的 wire 型別
│  ├─ ertangle-adapter/           # AgentControl trait + 各 agent 實作
│  │   ├─ acp.rs             #   ACP client (opencode / agy)
│  │   ├─ claude.rs          #   Claude stream-json
│  │   ├─ codex.rs           #   Codex app-server
│  │   ├─ stream.rs          #   共用 token→行 串流緩衝 (StreamBuf)
│  │   ├─ pty.rs             #   PTY 直通萬用後備
│  │   └─ ansi.rs            #   ANSI 控制碼剝除
│  ├─ ertangle-daemon/            # supervisor、socket server、worktree (lib.rs)、MCP server (mcp.rs)
│  └─ ertangle-tui/               # ratatui 前端
│      ├─ lib.rs             #   版面、事件迴圈、視圖切換
│      └─ markdown.rs        #   零相依性 Markdown → Ratatui 行渲染器
├─ src/                      # `ertangle` binary (tui/daemon/mcp/send/spawn/...)
│  └─ main.rs                #   根目錄 package 入口，支援 `cargo install --path .`
└─ docs/
   ├─ DESIGN.md              # 本文件
   ├─ VERIFICATION.md        # 各里程碑的實機驗證紀錄
   └─ tickets/               # 改善計畫票
```

單一 binary `ertangle`，子命令分派到各 crate；`ertangle mcp` 也可獨立當 MCP server 執行檔。

---

## 13. 里程碑

**M0 — 骨架可跑 (已完成，見 `crates/`)**
Cargo workspace + `ertangle-core` 型別 + `ertangle-protocol` 控制 API + daemon (Unix socket、event log、訊息匯流排)
+ `ertangle-tui` (attach、即時事件、輸入) + `ertangle` CLI；
adapter 實作 **PTY 直通** (對任何 agent 都有效) 與 **OpenCode ACP** (原生結構化)。

M0 已驗證：見 [`VERIFICATION.md`](VERIFICATION.md)。

**M1 — 四家 agent 都能跑 (原生，零 Node) (已完成，見 `crates/`)**
Claude (`claude -p` stream-json 雙向)、Codex (`codex app-server`)、Antigravity (`agy acp`)。
統一核准通道與權限政策 (`PermissionPolicy`)。共用的串流行緩衝抽到 `ertangle-adapter::stream`。

M1 已驗證：見 [`VERIFICATION.md`](VERIFICATION.md)。

M1 未完成項 (受環境限制，程式路徑已就緒)：
- **Codex 回合**：本機無 OpenAI 授權，`turn/start` 回 401；授權後應可直接運作。
- **ACP 逐項核准實測**：受測的 OpenCode / Antigravity 在預設設定下會自行核准工具，未發出
  `session/request_permission`；轉發程式路徑已完成但少有機會實測。
- **Claude 逐項核准**：`-p` 模式不會穩定發出可轉發的核准請求，留待 M2 以 MCP 權限工具處理。

**M2 — 協作核心 (已完成，見 `crates/ertangle-daemon/src/mcp.rs`)**
Message bus + task board + **`ertangle mcp` server** + `ertangle` CLI；agent 可 `send/inbox/wait/ask/task/spawn/artifact/status`。
端到端 demo：coordinator 用 `ertangle_spawn` 產生兩個 worker，各自 worktree，完成後回報並整合。

M2 已驗證：見 [`VERIFICATION.md`](VERIFICATION.md)。

**M3 — 工作區與 review (已完成，見 `crates/ertangle-daemon` 與 `crates/ertangle-tui`)**
worktree 管理 (`ertangle worktrees` / `ertangle gc`)、彩色 diff 視圖 (含未追蹤新檔預覽，`ertangle diff` / TUI `g` 鍵)、行內註解送回 agent (`ertangle review` / TUI `c` 鍵)、自動 commit 並 merge 回主工作區 (`ertangle merge` / TUI `M` 鍵) / 開 PR (`ertangle pr`)。

**M4 — 打磨 (已完成，見 `crates/ertangle-core`、`crates/ertangle-daemon`、`crates/ertangle-tui`)**
命令面板 (`/` 或 `Ctrl-P`)、Jump-Anywhere (`Ctrl-K`)、成本/用量追蹤 (`ertangle cost` 與 TUI 標題列)、閒置休眠與自動喚醒 (`SIGSTOP`/`SIGCONT`，`ertangle sleep`/`ertangle wake`/TUI `z` 鍵)、事件重播與遞增同步 (`ertangle replay`、`Hello.since`)、Policy 規則引擎 (`policy.toml`) 與秘密自動遮罩 (`redact_secrets`)。

**TUI 檢視區與 Markdown 渲染 (已完成，見 `crates/ertangle-tui/src/markdown.rs`)**
零相依性 Markdown 渲染器 (標題／粗體／斜體／刪除線／行內程式碼／連結／清單／引言／分隔線／圍籬程式碼／GFM 表格)、
語意前綴分色 (`💭`／`▸`／`💬`)、逐字稿翻頁捲動 + 跟隨最新 + 捲軸 + `t` 原始／渲染切換、
Diff 視圖舊新行號邊欄與 `+N -M` 統計與 `{`/`}` hunk 跳轉、響應式三欄寬度與兩行標題列。

**M5 — 遠端 (已完成，見 `crates/ertangle-daemon` 與 `src/main.rs`)**
daemon 支援 `--listen <host:port> --token <secret>` (TCP + token 驗證)，client 支援 `--remote <host:port> --token <secret>` (或 `ERTANGLE_REMOTE` / `ERTANGLE_TOKEN` 環境變數) 與 SSH attach，讓遠端機器上的 agent 也能被本地 TUI 或 CLI 管理。

M3–M5 已驗證：見 [`VERIFICATION.md`](VERIFICATION.md)。

---

## 14. 風險與開放問題

| 風險 | 說明 / 對策 |
| --- | --- |
| ACP adapter 品質不一 | 以 `probe()` 偵測能力；ACP 不穩就退回原生 headless；adapter 可個別關閉 |
| Antigravity 的程式化介面較新 | 先以 `agy -p` headless 起步，ACP 支援成熟後切換 |
| 各 agent 對 MCP 設定方式不同 | adapter 負責「注入 MCP 設定」；同時保留 CLI 與檔案信箱作為退路 |
| agent 互傳訊息造成無限迴圈 / 成本爆炸 | 速率限制、迴圈偵測、每任務預算、`ertangle_wait` timeout |
| 多 agent 同時改同檔 | 一 worktree 一 branch；整合交給 coordinator/人 |
| 授權與合規 | 各 agent 用自己的訂閱/金鑰 (BYO)；我們不代理也不儲存憑證 |
| TUI 對超長輸出的效能 | 虛擬捲動 + ring buffer + delta 合併 |
| Windows | 先以 Unix socket / PTY 為主；Windows 用 named pipe 與 ConPTY 後補 |

### 已定案的開放問題
1. **主要平台**：先 Linux/macOS (Unix socket、PTY)，Windows 之後再補。
2. **daemon 形態**：單一常駐 daemon 管所有 repo。
3. **ACP adapter 是否可接受 Node 相依性**：盡量零 Node，四家都走原生介面。
4. **MCP 還是 CLI 優先**：M2 先做 MCP (`ertangle mcp`)，CLI 與檔案信箱作為退路。
5. **是否要 agent 自主 `ertangle_spawn`**：M2 開啟，但加上速率限制與迴圈偵測 (見風險表)。
6. **預設權限政策**：`Auto` (不中斷流程)；需要逐項核准時用 `Ask`，全開用 `Bypass`。
   M2 再以 MCP 權限工具補上 Claude / Codex 的逐項轉發 (**Claude 仍未實作**，Codex 有轉發路徑但未實機驗證)。

---

## 15. 範例流程 (端到端)

> 使用者在 TUI 對 coordinator 說：「修正 EU 結帳的郵遞區號驗證，加測試，開 PR。」

1. TUI `spawn` coordinator (Claude Code，role=coordinator，共用主 checkout)。
2. Coordinator 透過 MCP `ertangle_task_create` 建 2 個任務，`ertangle_spawn` 出：
   - worker/impl (Codex，`--worktree`，branch `ertangle/eu-zip`)
   - worker/test (OpenCode，`--worktree`，branch `ertangle/eu-zip-tests`)
3. 兩個 worker 各自改檔、跑測試；TUI 左側即時顯示狀態，右側顯示 bus 訊息。
4. worker/test 用 `ertangle_ask(peer="worker/impl", ...)` 問介面細節；impl 用 `ertangle_send` 回覆。
5. worker/impl 觸發 `Bash` 寫入 → daemon 送 `PermissionRequested` → TUI 跳提示 → 使用者按 `a` 允許。
6. 兩個 worker `ertangle_task_update(status=done)` 並 `ertangle_send(to=coordinator, kind=handoff)`。
7. Coordinator 用 `ertangle_wait` 收到、跑整合測試、`ertangle_artifact_share(diff)`。
8. 使用者在 TUI 的 Diff 視圖審查、留一行註解 → 送回 coordinator → coordinator 修掉 → `ertangle merge` / 開 PR。

整個過程：人只按了幾個鍵；agent 之間的溝通、分工、交接全走 bus；所有事件可回溯。

---

## 附錄 A：原始設計與未實作項目

| 項目 | 原設計 | 現況 |
| --- | --- | --- |
| async runtime | `tokio`、`async_trait Adapter` | 未採用；同步 `AgentControl` + std thread (4.4、11) |
| `outbox/` 監看 | daemon 以 `notify` 監看 agent 寫入並轉發 | 未實作；只有 `mailbox/` 單向寫入 |
| MCP 回傳過濾 | 所有 MCP 工具回傳做敏感樣式過濾 | 已在所有 MCP 工具回傳與事件 log 全面套用 `redact_secrets` (見 T33) |
| 每任務訊息預算 | token／回合上限 | 已實作 session 美元／token 上限、父子樹總額上限與子 agent 數量／深度上限 (`[limits]`、`:budget`、`ertangle budget`)；達到上限時任務轉為 `blocked` 並通知建立者 (`limits.rs`，見 T204)；訊息匯流排另有速率限制與重複迴圈斷路 |
| Handoff | 連同 worktree 交給另一個 agent | 只有 `handoff` 訊息類型 |
| `tasks.json`、`AGENTS.md` 注入 | 檔案信箱的一部分 | `tasks.json` 未實作；協作說明改由 adapter 系統提示／首則 prompt 注入，OpenCode、PTY 與手動執行的 `ertangle mcp` 則由 MCP `initialize.instructions` 提供，兩者不重複 (見 `collab.rs`)，不寫入 worktree 的 `AGENTS.md`，避免自動 commit 把它一起提交進使用者分支或覆蓋 repo 自己的 `AGENTS.md` |
| Claude 逐項核准 | 轉成 `PermissionRequested` | 已實作，透過 `--permission-prompt-tool mcp__ertangle__ertangle_approve --permission-prompts host` 轉發至 MCP 工具並由 daemon 決策 (見 T33) |
| Codex 回合、ACP 逐項核准 | 實機驗證 | 程式路徑就緒，未實機驗證 |
| `docs/PROTOCOL.md` | control API + MCP 工具規格 | 未撰寫；以 `ertangle-protocol` 的 `Request`／`Frame` 與 `mcp.rs` 為準 |
