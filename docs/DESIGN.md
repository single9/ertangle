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
    UserPrompt { session, text },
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

### 4.4 Adapter 與 `AgentControl` (現況：同步、std thread)
`crates/ertangle-adapter/src/lib.rs` 以**同步 trait** 實作，沒有 async runtime：

```rust
trait AgentControl: Send + Sync {
    fn send_input(&self, text: &str) -> Result<()>;
    fn cancel(&self) -> Result<()>;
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
| `ertangle_diff(session?, stat_only?, paths?, max_lines?)` / `ertangle_merge(...)` | 查詢工作區 diff (支援統計模式、路徑過濾、大型 lockfile / `.Designer.cs` / `*ModelSnapshot.cs` / Godot `*.import` / `*.uid` / `*.translation` 與 `.tscn` / `.tres` 龐大 `Packed*Array(...)` 自動摺疊) 與合併分支 |
| `ertangle_kill(session)` | 終止呼叫者自己啟動的 session (含後代)；其他主機上的 worker 透過 `XHostKillRelay` 轉送，由 daemon 檢查所有權 |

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

### 防呆 (避免 agent 無限互傳)
- 每對 session 的訊息速率限制 + 迴圈偵測 (相同 body 連續出現 N 次即斷路)。
- 每個 task 的訊息預算 (token/回合上限)：**未實作**。
- `ertangle_wait` 有 timeout，預設不會永久阻塞。

---

### 跨主機訊息轉送 (T152)

位址 `project@host:target` 由發送方 daemon 當客戶端，沿用 `--remote` + token 連到遠端 daemon，以專用的 `BusRelay` 請求投遞進對應專案的收件匣；反方向可沿同一條連線傳回 (見下方「反向通道」)。安全邊界：

- 接收端以 `[cross_host].allow_projects` 檢查，預設拒絕。
- 僅限轉送的連線 (`Hello.client = "xhost-relay"`；完整控制主機見 T164) 只接受 `BusRelay`，其他請求 (spawn、核准等) 一律拒絕，遠端來源無法建立 session 或核准權限。
- 離線立即失敗，不排隊、不自動重試；跨主機 `ertangle_ask` 沿用 60 秒逾時，投遞失敗回傳 `timed_out` 並附 `reason`。
- 長連線與多工 (T152b)：每個已登記遠端主機由 daemon 管理一條復用的長連線 (`xhost_pool.rs`)，請求以 `req_id` 區分，接收端以 `RelayAck` 回覆 (訊息、`ask` 回覆與日後的傳輸區塊共用同一條連線)。每 15 秒閒置送 `RelayPing` 心跳，10 秒無回應即判定斷線並以 1 秒起、上限 30 秒的指數退避自動重連；退避期間的傳送立即失敗。斷線時進行中的請求與 `ask` 立即失敗 (`timed_out` 並註明原因)，不等 60 秒逾時；回覆中收到未知 `req_id` 會被忽略並記錄。位址或 token 變更時重建連線，daemon 結束時連線與管理執行緒一併關閉。速率限制與迴圈偵測仍在傳送前檢查，不因復用連線而繞過。
- 迴圈與流量：訊息帶跳數 (回覆已轉送訊息時加一)，超過 `max_hops` 即丟棄並回報；每個遠端主機每分鐘 `rate_limit_per_min` 則，收發兩端各自限制。
- 任務以 `task@host` 引用，各 daemon 的任務板互不共用。
- 稽核紀錄 (T155)：跨主機訊息送出與接收、傳輸 (`xfer_start`/`xfer_resume`/`xfer_complete`/`xfer_fail`，接收端 `xfer_recv_*`) 與每個被拒絕的請求 (`allowlist`/`rate_limit`/`hop_loop`/`relay_only` 等) 都以 `Event::XHostAudit` 寫入既有 event log，欄位為操作、來源主機、專案、目標、結果、原因，另有大小、SHA-256 與 ID。絕不記錄訊息內文或 bundle 內容；寫入時沿用 `redact_secrets`。以 `ertangle replay --xhost [--host <name>] [--project <name>]` 查詢。
- 可續傳的 bundle 傳輸 (T153，`xfer.rs`、`xfer_codec.rs`)：發送方以 `XferStart { target: "project@host", branch }` 啟動，先用 `Bases` 取得接收端已有的 commit，只打包缺少的部分 (`git bundle create <branch> --not <共同基底>`)；沒有共同祖先就拒絕並說明原因，只傳已提交的分支，不含未提交內容。檔案超過 `max_transfer_bytes` (預設 500 MB) 在傳送前即拒絕。內容切成 1 MiB 區塊，每塊帶序號與 SHA-256，另有整體 SHA-256；接收端把區塊暫存在 `staging_dir` (預設 `<state dir>/xfer`)，總預留量以 `staging_cap_bytes` (預設 2 GB) 限制，24 小時無進展即清除。斷線重連後發送方重新 `Begin`，接收端回報缺少的區塊，只補送缺少的部分，續傳不重複計入上限。`Finish` 時接收端驗證整體雜湊與 `git bundle verify`，成功後匯入 `refs/ertangle/xfer/<branch>` (不動工作目錄；合併由 T154 處理)。發送方失敗時以指數退避自動重試 `xfer_retry_attempts` 次 (預設 5)，之後標為失敗，可用 `XferResume` 手動接續。完成與失敗各發一則狀態訊息，進度只以 `XferProgress` 顯示在 TUI 狀態列。傳輸一律走轉送連線的 `XferRelay` (受 `allow_projects` 檢查；轉送連線仍不能 spawn 或核准)。所有區塊與回覆經 `ChunkCodec` 介面編解碼，續傳邏輯不碰線路格式。二進位區塊訊框 (T156)：`Hello` 帶 `caps: ["xfer-bin"]`，對端的 `RelayAck` 回報 `caps`，雙方都具備才使用；區塊以一行 JSON 標頭 (`XferRelay`，含 `req_id`、`blob_len` 與 `payload` 內的傳輸 ID、`seq`、SHA-256) 加上剛好 `blob_len` 位元組的原始資料傳送，不再做 base64，每 1 MiB 區塊約省 25% (base64 為 1,398,101 位元組，二進位為 1,048,576 位元組加約 150 位元組標頭，由 `binary_saves_a_quarter_of_the_bytes` 測試量測)。對端缺少 `xfer-bin` 時自動退回 JSON + base64，混合版本可互通。接收端在配置或讀取前先檢查 `blob_len` 不得超過上限 (區塊大小 1 MiB 加 4 KiB)，讀取有整體 30 秒期限且使用有界緩衝；超過上限、未協商、截斷、逾時或雜湊不符一律回報錯誤並關閉連線 (標頭之後的位元組流已無法重新同步)。
- **反向通道 (T181，`xhost_reverse.rs`、`xhost_mux.rs`)**：讓沒有監聽的發起端 A 也能收到 B 的請求。
  - 協商：A 僅在以 `Noise_IKpsk2` (釘選 B 的公鑰) 連線時，於 `Hello.caps` 帶 `reverse`。B 僅在該連線以 A 的公鑰認證 (`Identity::Peer`) 時登記為通往 A 的路由；共用 token 或自稱的主機名稱不會建立路由。
  - 訊框：B 以 `Frame::RelayRequest { request }` 送出帶 `req_id` 的轉送請求，A 以 `Request::RelayReply` 回覆。包一層是因為兩個方向原本各自只解析 `Frame` 或 `Request`。請求與回覆的配對集中在不做 I/O 的 `Mux`，兩端共用。
  - 授權：A 每個請求都以連線釘選的公鑰找出 `[cross_host.peers]` 紀錄，重新檢查撤銷與 `full_control`；只接受轉送類請求，其他一律丟棄並記 `relay_gate` (`reverse_relay_only`)。反向不收二進位區塊，傳輸退回 JSON + base64。
  - 路由順序：已建立的自有連線 → 對方的反向路由 → 撥接 `[remotes].addr`；沒有位址又沒有路由即立即失敗。
  - 維持連線：daemon 每 5 秒比對設定，對每個啟用中、已配對、有位址與公鑰的 `[remotes]` 項目保持連線，並關閉已停用或移除項目的連線 (撤銷、忘記時立即執行)。B 端 60 秒沒收到任何資料 (A 閒置 15 秒即送心跳) 就丟棄路由，進行中的請求與 `ask` 一併失敗。
  - 配對：B 在 `PairChallenge.reverse_channel` 宣告支援；無監聽的 A 在 `PairConfirm` 帶 `reverse_channel`，確認 MAC 以空位址涵蓋它與 `allow_full_control`。B 寫入 `via = "reverse"`、無 `addr` 的 `[remotes]` 項目，並發出稽核事件 `pair_saved` 讓 TUI 立即載入。
- 跨主機 spawn 與合併 (T154，`xhost_spawn.rs`)：`ertangle_spawn` (`project = "project@host"`) 透過長連線送出 `XHostSpawnRelay`。接收端依序檢查 `[cross_host].allow_spawn` (預設 `false`)、`allow_projects`、禁止 `bypass` 權限，並以 `max_spawn_permission` (預設 `auto`) 封頂。未列入允許清單時以 `UserQuestion` (`session = "xhost-spawn"`) 在接收端要求人工確認 (見下方 T161／T164)。worker 在獨立 worktree 分支提交後，發送端執行 `ertangle_diff` / `ertangle_merge` 時透過 `XHostFetchRelay` 以 T153 分塊 bundle 拉取遠端分支 (僅含已提交內容) 至 `refs/ertangle/xfer/<host>/<branch>` 再檢視或合併，並以 `spawn_send`、`spawn_recv`、`spawn_trust`、`xhost_fetch`、`xhost_merge` 記入 T155 稽核紀錄。
- 專案解析的確認 (T179，`xhost_spawn.rs`、`xhost_clone.rs`)：只有子字串相符時一律詢問接收端使用者 (稽核原因 `asked_similar`)。`XHostSpawnRelay.git_remote` (選填) 僅在要求的名稱等於發送端目前專案時帶入 `origin` 網址，並移除 userinfo (ssh 保留使用者名稱)、查詢參數與片段。完全找不到時，接收端驗證網址 (僅 `https`／`http`／`ssh`／`git`／`file`、絕對路徑與 scp 形式；拒絕 `-` 開頭、`::` 與空白或控制字元)，詢問後以停用 `ext`／`fd` 協定、無互動提示、240 秒逾時的 `git clone` 建立專案並加入 `allow_projects` (稽核原因 `cloned`／`clone_failed`)。因需等待使用者與 clone，spawn 請求逾時為 900 秒。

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
┌ Sessions ────────┬─ Transcript: worker/checkout ─────────┬─ Bus / Activity ──┐
│ ▾ repo acme      │ ▍prompt: 修正 EU 郵遞區號驗證         │ 12:01 coord→w1   │
│   ● main         │ ▸ Read validators.ts                  │ 12:02 w1: done    │
│   ▾ fix/eu-zip   │ ▸ Edit validators.ts (+18 -3)         │ 12:03 w1→coord    │
│     ● worker/…   │ ✓ 27 tests pass                        │ ...               │
│     ○ reviewer/… │                                       │                   │
│   ▾ feat/cart    │                                       │                   │
│     ⏸ worker/…   │                                       │                   │
├──────────────────┴───────────────────────────────────────┴───────────────────┤
│ [Overview][Diff][Tasks][Logs]                                                 │
│ > @worker/checkout 請把 reviewer 的意見套用                                   │
└───────────────────────────────────────────────────────────────────────────────┘
```

- **左**：repo → worktree → session 樹；狀態以顏色/符號表示 (●忙 ○閒 ⏸待核准 ✗失敗)。
- **中**：選定 session 的對話/工具呼叫/diff (結構化渲染；無法結構化時 fallback 成 PTY 原始輸出)。
  - 逐字稿會即時渲染 **Markdown**：標題、粗體／斜體／刪除線、行內程式碼、連結、無序／有序／工作清單、引言、分隔線、圍籬程式碼區塊 (含語言標籤與底色)、GFM 表格 (含對齊)。
  - ertangle 的語意前綴分色：`❯` (使用者 prompt，綠色)、`💭` (思考，暗色斜體)、`▸` (工具呼叫，琥珀色)、`💬` (審查註解，洋紅)。
  - 支援翻頁捲動與「跟隨最新」(follow-tail)，右側顯示捲軸；滾輪可捲動，滑鼠拖曳可直接選取逐字稿 (只含中央區塊) 並以 OSC 52 複製；`F2` 可關閉滑鼠擷取改用終端機原生選取；`t` 可在渲染後與原始文字間切換。
  - `💭` 思考行預設隱藏 (`T` 或 `/thoughts` 切換)，避免長篇思考拖慢渲染。
  - `Y` 或 `/copy` 以 OSC 52 複製中央主要區塊 (不含側欄與邊框)，在 SSH / tmux 下也不需終端機原生選取。
  - Diff 視圖每行附舊／新檔行號邊欄，標題顯示 `+N -M` 統計，`{` / `}` 可跳 hunk。
- **右**：bus 活動流 + 任務看板 (可切 tab)。
- **Tasks 視圖** (中央，`Tab` 或 `:tasks`)：任務依狀態分組，顯示負責人與前置任務，下方是選取任務的說明；`Enter` 跳到負責人，`:task-status` 改狀態。`Task` 沒有專案欄位，只看本專案時用負責人或建立者的 session 判斷，兩者都沒有就顯示。
- **底**：輸入框。`@session` 指定對象、`#channel` 廣播、`/` 開命令面板 (`/spawn`、`/merge`、`/task`)。
- **標題列**：兩行——上排為視圖頁籤與 session/task 數，下排為成本、token 用量與 `md`／`think`／`mouse`／`follow` 狀態指示。
- **Diff 視圖**：每個 worktree 的 `git diff`，可對行下註解並送回該 agent (借用 Antigravity/Orca 的 review 迴圈概念)。

### 7.2 關鍵按鍵
(與 `README.md`「TUI 按鍵」同步；以 README 為準。)

| 鍵 | 動作 |
| --- | --- |
| `j` / `k`、↑ / ↓ | 選擇 session (在 Diff 視圖則為移動 diff 行游標) |
| 滑鼠拖曳 | 在逐字稿上選取 (只含中央區塊，不含側欄與邊框)，放開即以 OSC 52 複製 |
| 滑鼠滾輪 | 捲動逐字稿 (Diff 視圖則移動 diff 游標) |
| `F2` | 切換滑鼠擷取 (預設開啟；關閉後可用終端機原生拖曳選取，`Shift`+拖曳在開啟時也可原生選取) |
| `[` / `]` | 在任何視圖切換上一個 / 下一個 session |
| `Tab` / `g` | 切換中央視圖 (Overview → Diff → Worktrees → Tasks) |
| `t` | 切換逐字稿顯示：Markdown 渲染 ↔ 原始文字 |
| `T` (或 `/thoughts`) | 顯示 / 隱藏 agent 的思考行 (`💭`；預設隱藏以減少渲染量) |
| `Y` 或 `/copy` | 用 OSC 52 複製中央主要區塊 (逐字稿 / diff / worktrees)，不含側欄與邊框 |
| `PgUp` / `PgDn` (或 `Ctrl-U` / `Ctrl-D`) | 逐字稿 / diff 翻頁捲動 (捲動後暫停跟隨，狀態列會顯示 `⏸ paused`) |
| `Home` / `End` | 跳到最前 / 回到跟隨最新輸出 (`▼ follow`) |
| `{` / `}` | (Diff 視圖) 跳到上一個 / 下一個 hunk (`@@`) |
| `i` / `Enter` | 對選取 session 送 prompt (支援 `@peer 訊息`、`#channel 訊息`、`/命令`) |
| `←` / `→`、`Home` / `End`、`Delete` | 在輸入框移動游標 / 跳到頭尾 / 刪除字元 (支援中文等寬字元與 bracketed paste) |
| `n` | 建立 session：`<agent> <prompt>` (`Ctrl-T` 切換是否開 worktree) |
| `m` | 送訊息到匯流排 (agent 之間溝通) |
| `c` | (Diff 視圖) 對目前選取的 diff 行下審查註解並送回 agent 修改 |
| `M` / `G` | 合併選取 session 的 worktree 分支回主工作區 / 清理已結束 worktree |
| `z` | 切換選取 session 的休眠 (`SIGSTOP`) / 喚醒 (`SIGCONT`) |
| `/` 或 `Ctrl-P` | 開啟命令面板 (`spawn` / `merge` / `diff` / `gc` / `sleep` / `wake` / `task` / `copy` / `shutdown`) |
| `Ctrl-K` | Jump-Anywhere：關鍵字快速跳轉至任何 session |
| `a` / `A` / `d` | 允許 / 一律允許 / 拒絕待核准請求 |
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

---

### 跨主機配對、傳輸加密與主機管理 (T161–T165)

- **配對確認與 spawn 同意 (T161)**：接收端 B 顯示 6 位數配對碼，由使用者在發起端 A 輸入，證明看得到 B 螢幕的人核准了配對 (A 上的 agent 無法自行核准)。配對一次後持續信任直到撤銷。spawn 到未開放的專案時不直接失敗，改在 B 詢問：允許本次／總是允許此專案 (寫入 `allow_projects` 並開啟 `allow_spawn`)／拒絕；無人回應即拒絕。`bypass` 一律禁止，`max_spawn_permission` 封頂。
- **PAKE 配對 (T162，`xhost_pake.rs`)**：6 位數配對碼本身不足以當共享金鑰，因此用 SPAKE2 (`spake2` crate，上游未經獨立安全稽核) 使每次猜測都必須是線上嘗試，再以 HMAC 確認金鑰、HKDF 衍生每對主機專屬 token (0600 token 檔，不寫入設定檔)。配對碼 60 秒失效、失敗一次即作廢，同時只允許一個待處理配對並限制每個來源 IP 的頻率；`allow_unauthenticated_pairing = false` 可停用。
- **身分即公鑰 (T179)**：`[cross_host.peers]` 與 `[remotes]` 的表格鍵只是本機別名。已認證連線的轉送一律以認證到的別名為來源，frame 的 `origin_host` 只記為 `announced_name`；未認證 (共用 token) 連線維持原檢查。別名於配對時由宣告名稱淨化而來，與其他公鑰或保留字 `local` 衝突時加後綴；同一公鑰沿用原項目。改名同步更新設定、token 檔、`project_map` 與 `xhost_workers.json`。指紋為公鑰 SHA-256 前 16 個十六進位字元。
- **雙向配對 (T179)**：KDF 另衍生 `token-b` 供 B 連回 A。B 在 `PairChallenge` 標示 `symmetric` 後，A 才在 `PairConfirm` 帶入可連回的 `listen_addr` (萬用位址改用連往 B 的來源 IP) 與 `allow_full_control`，兩者納入 A 的確認 MAC；B 的 MAC 另涵蓋回報的完整控制權。A 沒有監聽時改走反向通道 (T181)，同樣雙向儲存。成功後雙方各寫入 `[remotes]` 與 `[cross_host.peers]`；A 給 B 的完整控制權為「B 給 A」且「A 的 `pair_full_control`」。完整控制權主機的訊息可依名稱解析到本機已知專案，不受 `allow_projects` 限制。撤銷停用、忘記刪除本機通往該主機的 `[remotes]` 項目 (以名稱或釘選公鑰比對)。
- **Noise 傳輸 (T163)**：加密連線以 `ERTNOISE` 前導加模式位元組開頭，內層沿用原協定。雙方公鑰於配對時釘選，使用 `Noise_IKpsk2` (需要靜態私鑰與每主機 token)；只有 token 的用戶端使用 `Noise_NNpsk0`。已釘選公鑰的主機不接受以其 token 走 NNpsk0。`[remote].require_encryption` 預設 `true`，拒絕明文連線；配對流程本身仍為明文，由 SPAKE2 保護。靜態金鑰首次使用時產生於 `<state dir>/noise_static.key` (0600)。尚未釘選公鑰的舊配對，於第一次加密連線後自動釘選。token 或金鑰錯誤時 daemon 不回覆即中斷 (`IKpsk2` 的 token 錯誤例外：須先回覆交握訊息，由發起端中斷)。`require_encryption = false` 且未釘選公鑰時，對端以明文回應會退回明文連線。稽核事件：`noise_ok`、`noise_failed` (只記原因)、`plaintext_fallback`、`key_pinned`。
- **完整控制 (T164)**：`[cross_host].pair_full_control` (預設 `true`) 讓配對成功的主機取得與共享 token 相同的存取權 (仍記錄來源主機供稽核)，並略過 spawn 同意。可逐一主機收回。
- **Scratch session (T180，`scratch.rs`)**：`SpawnRequest.scratch` (隨 `XHostSpawnRelay.spawn` 轉送；`scratch@host` 為語法糖) 讓 session 在 `<state dir>/scratch/<session id>/` (權限 0700) 執行，不建 worktree。`Session.scratch` 標記的 session 移除時不封存、丟棄對話紀錄。刪除只接受正規化後直接位於 scratch 根目錄下的實體目錄 (不跟隨符號連結)。清除時機：`rm`、`kill` (含 `XHostKillRelay`)、sweeper 的 TTL 與孤立目錄清除、daemon 啟動時。目錄在 `SessionStarted` 之後才建立，使清除不會誤刪進行中的 spawn。接收端跳過專案解析，依 `allow_scratch` 與 `full_control` 決定是否詢問 (稽核原因 `scratch`)。`diff`／`merge` 一律回報沒有分支。附件寫入 `attachments/` 子目錄，避免對端以檔名放入 agent 設定檔；非完整控制主機的 `args` 與所有對端的 `inherit_from` 一律清除。scratch session 的內容事件 (prompt、輸出、工具呼叫、權限與提問、佇列、checkpoint) 不寫入 `events.jsonl`，rotation 快照亦剔除。上限在同一把鎖內計數並保留名額 (spawn 與 resume)；工作目錄位於 scratch 根目錄下的子 session 與 handoff 接手者同樣標記為 scratch，目錄在最後一個執行中的 session 結束後才刪除；`XHostKillRelay` 沿 `handed_off_to` 找到接手者，對已清除的 session 回覆成功。
- **統一主機紀錄 (T165)**：已配對主機以 `[cross_host.peers.<host>]` 為唯一紀錄 (token 檔、`trusted`、`full_control`、`revoked`、`paired_at`)；舊的 `xhost_trusted_hosts.json` 於 daemon 啟動時遷移並改名為 `.migrated`。連線狀態與最後上線時間不寫入設定檔，另存 `xhost_peers_seen.json`。撤銷與忘記會立即中斷該主機的連線。
- **安全限制**：Web companion 走明文 HTTP (QR 為一次性配對連結)，不受 Noise 保護；本機 Unix socket 不加密；Noise 不隱藏連線的存在、時間與流量大小。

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
- **Policy engine** (`.ertangle/policy.toml` 或 `~/.config/ertangle/policy.toml`；生效範圍與缺口見 T04)：
  - 允許：`Read`、`Grep`、`Glob`、`git status`
  - 詢問：檔案寫入、`Bash`、網路
  - 拒絕：`rm -rf`、`git push --force`、讀取 `~/.ssh`、外洩風險樣式
- **預設最小權限**：Claude 用 `--permission-mode` + `--allowedTools`；Codex 用 sandbox + approval policy；
  對「不受信任的 repo」走 `--bare` (不載入 hooks/plugins/CLAUDE.md)。
- **秘密保護**：`redact_secrets` 套用在寫入事件 log 以及所有 MCP 工具回傳 (在 `tools/call` 統一出口進行敏感金鑰樣式過濾)。
- **審計**：所有事件落地成 jsonl，可事後重建「誰在何時批准了什麼」。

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
| 並行模型 | `std::thread` + `std::sync::mpsc`，blocking IO | 不使用 `tokio`：連線數少、避免 async 傳染 adapter |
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

未採用且無對應程式碼：`notify` (見 5 的機制 C)、`tokio`、`rmcp`、`git2`、`jiff`、`etcetera`。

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
| 每任務訊息預算 | token／回合上限 | 已實作 session 美元／token 上限、父子樹總額上限與子 agent 數量／深度上限 (`[limits]`、`:budget`、`ertangle budget`)；訊息匯流排另有速率限制與重複迴圈斷路 |
| Handoff | 連同 worktree 交給另一個 agent | 只有 `handoff` 訊息類型 |
| `tasks.json`、`AGENTS.md` 注入 | 檔案信箱的一部分 | `tasks.json` 未實作；協作說明改由 MCP `initialize.instructions` 與 adapter 系統提示／首則 prompt 注入 (見 `collab.rs`)，不寫入 worktree 的 `AGENTS.md`，避免自動 commit 把它一起提交進使用者分支或覆蓋 repo 自己的 `AGENTS.md` |
| Claude 逐項核准 | 轉成 `PermissionRequested` | 已實作，透過 `--permission-prompt-tool mcp__ertangle__ertangle_approve --permission-prompts host` 轉發至 MCP 工具並由 daemon 決策 (見 T33) |
| Codex 回合、ACP 逐項核准 | 實機驗證 | 程式路徑就緒，未實機驗證 |
| `docs/PROTOCOL.md` | control API + MCP 工具規格 | 未撰寫；以 `ertangle-protocol` 的 `Request`／`Frame` 與 `mcp.rs` 為準 |
