# TUI 使用手冊與協作實戰

[English](TUI-GUIDE.md) | [繁體中文](TUI-GUIDE.zh-TW.md)

`ertangle` TUI 的完整鍵盤、滑鼠、命令列與多 Agent 協作實戰指南。

---

## 版面配置與視圖

- **版面模式 (Layout Modes)**：在寬終端機 (`>= 130` 欄) 上，`ertangle` 會自動展開為**三欄 (Three-pane)** 版面 (左側為精簡的 `Project (N)` 切換器與 `Sessions`，中央為主視圖，右側上下分割為 `Flow` 拓撲圖與 `Bus / Tasks`)。按 `L` 可固定並循環切換**雙欄 (Two-pane)**、**分頁 (Tabs)** (頂部 Session 分頁 + 中央視圖) 與**三欄 (Three-pane)**；執行 `:layout auto` 可恢復自適應配置，按 `b` 可在 `Flow + Bus` 與 `Project` 之間切換右側面板。
- **中央主視圖 (Center Views)**：按 `Tab` (或按 `F` 直接切到 Flow) 循環切換以下視圖：
  1. **Overview**：即時串流對話紀錄，支援 Markdown 渲染 (標題、清單、表格、程式碼區塊)。
  2. **Diff**：即時彩色 Git Diff 檢視，支援行內審查留言與捨棄變更區塊 (hunk)。
  3. **Worktrees**：列出所有受管理的 Git Worktree 路徑與磁碟狀態。
  4. **Tasks**：依狀態 (`doing`、`review`、`todo`、`blocked`、`done`) 分組的協作任務看板，附相依性標記 (`⧗`)。按 `Enter` 可直接跳至負責人的 Session。
  5. **Flow**：直角 90 度節點拓撲圖搭配封包動畫，即時呈現 Coordinator / Worker 階層與訊息流向。
- **主題與外觀**：按 `Space ,` 開啟設定面板後，進入 `介面 -> 主題` 即可切換主題 (僅限全域設定)。在主題子選單上下瀏覽時會即時預覽；按 `Enter` 會寫入全域 `config.toml`，按 `Esc` 則會還原原本的主題。也可以執行 `:theme` 顯示目前主題與可用名稱，或執行 `:theme <name>` 直接套用 (支援 Tab 自動完成)。內建預設主題：`amber` (預設)、`monochrome`、`tokyo-night`、`catppuccin-mocha`、`light`、`ansi`；自訂主題可放在 `~/.config/ertangle/themes/<name>.toml` (詳見 [CONFIG.zh-TW.md](CONFIG.zh-TW.md#tui-主題-tui僅限全域設定))。
- **說明與覆蓋層**：說明面板 (`?` / `:help` / `Space ?`) 以分類分頁整理，並支援即時 `/` 搜尋；較長的覆蓋層內容 (包含說明面板) 會顯示低調的單色捲軸。
- **版本識別**：`ert --version` 與 TUI 狀態列皆會顯示 `v<semver>+<short_hash>`，方便辨識建置版本。

---

## 多主機側邊欄：Scope 與 Host Tree

連線兩台以上主機時，左側側邊欄提供兩種互補檢視，可按 `S` 或執行 `:sidebar [scope|hosts]` 切換，選擇會儲存在 `[tui].sidebar_mode` (詳見 [CONFIG.zh-TW.md](CONFIG.zh-TW.md#設定檔-configtoml))。

### Scope 模式 (預設)

Scope 模式以頂部 `Scope` 方塊的正交 `(專案 × 主機)` 選擇器篩選側邊欄：

- **`p`**：開啟邏輯專案選擇器 (`全部專案` 加上跨主機聚合的邏輯專案)；選取後會將側邊欄縮小至該專案 (跨主機)。
- **`P`**：在目前專案與全部專案之間切換，並保留主機篩選條件。
- **`H`**：循環切換主機篩選 (全部主機 → 本機 → 各遠端 → 全部主機)。也可直接點擊頂部 Header 的主機標籤來切換 `host_filter`。

邏輯專案會依各 session 根目錄解析，先查詢 `[cross_host.project_map]`，找不到再改用目錄名稱，因此同名專案會跨主機自動聚合。

- 僅選取單一專案時，session 以平面清單呈現 (不重複顯示專案標頭)。
- 選取全部專案時，session 會依邏輯專案分組並涵蓋相符的主機，遠端 session 右側會標註青色 `@host`。
- 在其他主機建立的 worker (`專案@host`、`@host`、scratch) 會列在建立它的本機 session 底下，並沿用父 session 的專案範圍。該主機未連線時，改顯示一列淡色的 `標籤@host`：無法查看內容，但仍可終止。
- 反向的情況 (其他主機在這台主機建立的 session)：執行中時不受專案範圍限制，一律列出，右側標註建立者的 `@host` (該列已有 `@host` 標籤時除外)。
- 離線或沒有 session 的主機不會出現在左側清單，仍可在 Header、`:remotes` 與 Host Tree 模式中看到。
- `Ended (N)` 也套用相同的 `(專案 × 主機)` 範圍。

### Host Tree 模式

按 `S` 或執行 `:sidebar hosts` 可切換為完整的 `Host → Project → Session` 拓撲，並忽略 `(專案 × 主機)` 篩選。此模式會隱藏 `Scope` 方塊，同時列出離線主機與各主機的 `Ended (N)` 子摺疊。執行 `:sidebar scope` (或再按一次 `S`) 可回到 Scope 模式，並還原先前的篩選條件。

無論哪種模式，Header 左側的專案徽章都會反映目前 Scope；Host Tree 模式下顯示 `全部主機`。

---

## 協作實戰：Coordinator + Worker 多 Agent 開發流程

針對跨多個模組的中大型功能，你可以啟動一個 **Coordinator** Session 負責拆解需求、在共享看板建立具相依性的任務，並同步在獨立 Git Worktree 中啟動多個 **Worker** Session 並行實作；你只需在同一個 TUI 內審查 Diff 並安全合併。

### 步驟 1：啟動 Coordinator (任選一種方式)

**方式 A：互動式 TUI 建立 (推薦)**
1. 在 TUI 按 **`n`** 並選擇 Agent (例如 `claude` 或 `opencode`)。
2. 在輸入提示詞步驟按 **`Ctrl-R`** 將角色切換為 **`coordinator`** (保持 `Ctrl-T` 的 Worktree 為關閉狀態，讓 Coordinator 留在主工作目錄)。
3. 輸入目標提示詞：
   ```text
   Act as Coordinator to deliver the "JWT Login Authentication" feature:
   1. Use ertangle_task_create to create three tasks:
      - T1: Implement /api/login endpoint and JWT middleware in backend
      - T2: Build login form and error handling in frontend
      - T3: Write end-to-end integration tests (set depends_on to wait for T1 and T2)
   2. Use ertangle_spawn to launch two worktree-isolated workers (worker-backend and worker-frontend) in parallel for T1 and T2.
   3. Call ertangle_wait to await their TASK_DONE reports, then assign or wake a worker to complete T3.
   ```

**方式 B：單行 TUI 指令**
```text
:spawn --role coordinator claude:sonnet "Decompose the JWT login feature, create tasks on the board, and spawn two worktree workers for backend and frontend in parallel."
```

**方式 C：啟動內建劇本 (Playbook)**
```text
:playbook coord-review Implement JWT login authentication across backend and frontend
```
(或按 `Space s b` 從 `coord-review`、`tdd-pair`、`dual-review` 或自訂劇本中選取。)

### 步驟 2：觀察自主多 Agent 執行

送出後，各 Agent 會透過 MCP 匯流排自動協作：

```text
[Coordinator: coord] (main checkout, planning & orchestration)
   ├── 1. Calls ertangle_task_create (T1, T2 = todo; T3 = blocked via depends_on)
   ├── 2. Calls ertangle_spawn to launch isolated workers
   │
   ├─► ↳ [worker-backend]  (branch @ertangle/ses_a1 · .ertangle/wt/ses_a1)
   │      ├── Calls ertangle_task_update(T1, status="doing")
   │      ├── Edits src/auth.rs and runs unit tests
   │      └── Calls ertangle_task_update(T1, status="done", report="Implemented /api/login")
   │
   └─► ↳ [worker-frontend] (branch @ertangle/ses_b2 · .ertangle/wt/ses_b2)
          ├── Calls ertangle_ask(peer="worker-backend", "QUERY: Exact JSON schema for 401?")
          ├── Edits web/login.ts and form validation
          └── Calls ertangle_task_update(T2, status="done", report="Added login form")
```

- **左側 Sessions 面板**：顯示父子階層 (`↳ worker-backend [worker]`)、Worktree 分支名稱與正在執行的工具指標。
- **中央 Tasks 視圖 (`Tab`)**：即時顯示 T1 與 T2 處於 `doing` 狀態。當 T1 與 T2 皆完成為 `done` 時，Daemon 會自動將 T3 從 `blocked` (`⧗`) 解鎖為 `todo`，並喚醒其負責人。
- **省 Token 通訊協定**：Agent 間的訊息嚴格遵循精簡英文格式 (`TASK_DONE`、`TASK_BLOCKED`、`QUERY:`、`ANSWER:`) 且零寒暄；Worker 送出 `TASK_DONE` 後會立即結束回合。

### 步驟 3：審查 Diff、處理衝突與安全合併

1. **檢視與留言審查 Diff**：以 `j` / `k` 選取 `worker-backend` 後按 **`Tab`** 開啟 **Diff 視圖**。
   - 用 `(` / `)` 在檔案間跳轉，按 `Enter` 摺疊已審查的檔案。
   - 在任意程式碼行按 **`c`** 留下行內審查留言，系統會自動導回給該 Worker 修正。
   - 在不需要的除錯區塊 (hunk) 上按 **`X`** (`:discard`) 可直接還原，無需消耗額外 Agent 回合。
2. **合併與委派衝突處理**：
   - 在 `worker-backend` 上按 **`M`** (`:merge`) 自動提交並合併進 `main`。
   - 若發生衝突，執行 **`:merge --resolve`** (或按 `Space g r`)：`main` 會維持乾淨，衝突標記會落在 Worker 的獨立 Worktree 中，並自動提示 Worker 解決衝突與重跑測試。
3. **清理與匯出報告**：
   - 按 **`G`** (`:gc`) 清理已完成並合併的 Worktree。
   - 在 Coordinator Session 執行 **`:export`**，將完整 Markdown 報告匯出至 `.ertangle/exports/`，並透過 OSC 52 複製到剪貼簿。

---

## 快速鍵總覽

### 導覽、選單與核心操作

| 快速鍵 | 功能說明 |
| --- | --- |
| `Space` | 開啟 **Which-key 選單** (`s` Session、`g` Git、`v` 視圖、`m` 訊息、`?` 說明) |
| `:` 或 `/` | 開啟**命令列** (支援 `Tab` 自動完成) |
| `!` | 進入 **Shell 指令模式** (直接在所選 Session 的工作區執行 Shell 指令 `!<cmd>`) |
| `n` | 建立新 Session (選擇 Agent、模型、輸入提示詞；支援 `Ctrl-R` 角色、`Ctrl-T` Worktree、`Ctrl-F` 推理深度；在專案標頭上按 `n` 可直接在該主機以專案根目錄為 `cwd` 建立，或在主機存根上使用 `[remotes.<name>].default_cwd` 或已知遠端工作目錄；Host Tree 模式下在 `Host` 或 `Project` 標頭上按 `n` 會以該主機或根目錄為目標) |
| `i` / `Enter` | 聚焦輸入框以送出提示詞 (支援 `@peer` 與 `#channel` 路由) |
| `j` / `k` 或 `↑` / `↓` | 在左側欄選取專案切換器 (`Project`)、專案標頭與主機存根 (Host Tree 模式)、Session (`Sessions`) 與已結束摺疊區 (`Ended`) 及各主機子摺疊；移動游標不會改變 `Scope` 篩選；在 Diff 移動游標列；在 Tasks 視圖選取任務 |
| `p` (或點擊 `Project (N)`) | 開啟寬版支援滑鼠的**專案選擇器 (Project Picker)** 浮層 (含全部專案與跨所有已連線主機的活躍優先、依最近使用排序專案清單，遠端專案標註 `@host`，採顯示寬度對齊與樣式標記列、活躍/總數計數、搜尋過濾、捲軸、點擊切換、滾輪捲動、按 `Ctrl-D` / `Delete` 移除無活躍 Session 的本機專案至 `[tui].hidden_projects`、點擊外部關閉；`Ctrl-B` 與 `:project open` 僅支援本機)。多主機 Scope 模式下選取邏輯專案會設定 `Scope` 的專案範圍 (跨主機)。若未帶 `--project` 從未知目錄啟動，會先彈出確認提示詢問是否開啟該目錄或改選其他專案 (若為 `$HOME` 或系統根目錄會顯示警告) |
| `l` / `→` / `h` / `←` / `Space` | 在側邊欄展開 (`l` / `→`) 或收合 (`h` / `←`) 專案群組標頭、主機存根 (Host Tree 模式；離線遠端預設自動收合，除非手動切換過)、已結束摺疊區 (`▸ Ended (N)`) 或各主機已結束子摺疊 (`Space` 為切換) |
| `w` | 跨專案與跨已連線主機跳轉至下一個待處理的核准請求或提問 (`⏸N` 徽章；若目標位於其他專案或主機，會自動切換主機並將 `here` 範圍放寬為 `all`) |
| `[` / `]` | 跳至上一個 / 下一個 Session |
| `Ctrl-K` | **任意跳轉 (Jump-Anywhere)**：模糊搜尋並跳至任意 Session |
| `Space s m` (或 `:model`) | 開啟所選 Session 的**模型選擇器** (輸入任意子字串/子序列過濾，`Enter` 切換) |
| `Space ,` (或 `:settings`) | 開啟**設定面板** (按 `s` 切換全域 / 專案 `.ertangle/config.toml`、按 `Del` 清除專案覆寫；調整預設 Agent、Worker 順序、模型、推理深度、自動壓縮、委派模式、防休眠、Web 版支援、`[review]` 自動程式碼審查等) |
| `Space w` (或 `:web qr`) | 顯示 **Web 版一次性配對連結與 QR Code** 彈出視窗 (5 分鐘內有效、限用一次；視窗顯示剩餘時間，按 `r` 換新的配對碼、`c` 複製；`:web copy` 只複製不開視窗) |
| `q` / `Q` | `q` 離開 TUI (Daemon 與 Agent 會在背景持續執行)；`Q` 停止 Daemon (等同 `:shutdown`) |

**自動程式碼審查設定** (`:settings` 的 `2: Spawn & Git` 分頁；詳見 [`[review]`](CONFIG.zh-TW.md#自動程式碼審查-review))：

| 項目 | 設定鍵 | 可選值 |
| --- | --- | --- |
| 自動審查觸發時機 | `review.mode` | `off` → `on_review` → `on_task_done` → `on_turn_with_diff` |
| 沒有 Reviewer 時自動建立 | `review.spawn_if_missing` | `on` / `off` |
| 自動合併前須通過審查 | `review.gate_merge` | `on` / `off` |
| 退回修改的輪數上限 | `review.max_rounds` | `1`–`5` |

### 對話紀錄、搜尋與剪貼簿

| 快速鍵 | 功能說明 |
| --- | --- |
| `t` | 切換對話顯示模式：Markdown 渲染 ↔ 純文字 (若處於 git 儲存庫，Transcript 標題列也會顯示目前的 `@branch`) |
| `T` (或 `:thoughts`) | 展開 / 收合 Agent 思考過程 (`⋯`，預設收合並附動態進度動畫) |
| `O` (或 `:tools`) | 摺疊 / 展開工具呼叫 (連續成功的工具呼叫預設摺疊) |
| `f` (或 `:find <text>`) | 在對話紀錄或 Diff 中**即時搜尋** (`Enter`/`↓` 下一筆、`↑` 上一筆、`Esc` 離開) |
| 滑鼠拖曳 | 在中央面板選取文字；放開即透過 **OSC 52** 複製到剪貼簿 |
| 點擊檔案連結 / 路徑 | 開啟置中的**檔案預覽浮層**，支援 `file://`、無 scheme 的 Markdown 連結與純文字／反引號路徑 (支援 `#L<start>-L<end>` 與 `:line` 行號；Markdown 檔預設以渲染檢視開啟，按 `r`/`m` 切換 Rendered / Raw；`j`/`k`/`Ctrl+d`/`Ctrl+u`/`PgUp`/`PgDn`/`g`/`G` 捲動、`y` 複製路徑、`o` 外部開啟、`Esc`/`q` 或點擊外部關閉) |
| 滑鼠滾輪 | 游標位於左側欄時捲動 `Sessions`，開啟選擇器浮層時捲動清單，其餘情況捲動中央面板 |
| `Y` (或 `/copy`) | 複製目前中央面板完整內容 (自動排除邊框與側邊欄) |
| `F2` | 切換滑鼠擷取模式 (關閉後可使用終端機原生選取，或直接用 `Shift`+拖曳) |
| `PgUp` / `PgDn` | 向上 / 向下捲動對話紀錄 (會暫停自動捲動) |
| `Home` / `End` | 跳至頂端 / 跳至底端並恢復自動追蹤 (`▼ follow`) |
| `P` | 切換專案檢視範圍：僅目前專案 (`here`) ↔ 全部專案 (`all`)。多主機 Scope 模式會切換 `Scope` 的專案範圍並保留主機篩選條件；其他專案或主機有待處理項目時會顯示 `⏸N` 徽章 |
| `H` | (多主機) 循環切換主機篩選：全部主機 → 本機 → 各遠端 → 全部主機；必要時會從 Host Tree 切回 Scope 並套用 |
| `S` | (多主機) 在 **Scope** 與 **Host Tree** 模式間切換側邊欄 (儲存於 `[tui].sidebar_mode`；亦可執行 `:sidebar [scope|hosts]`) |

### 提示詞輸入與佇列

| 快速鍵 / 語法 | 功能說明 |
| --- | --- |
| `!<cmd>` | **在 Session 工作區直接執行 Shell 指令** (不經過 Agent，例如 `!cargo test`；或在 Normal 模式按 `!`) |
| `@filename` | **模糊檔案附加**：輸入 `@` 模糊搜尋專案檔案；自動附加純文字檔 (上限 256 KB) 或圖片 (上限 5 MB) |
| `Ctrl-V` | 從系統剪貼簿貼上圖片，Normal 模式亦可使用 (Linux 需安裝 `wl-paste` 或 `xclip`；macOS 使用 `pngpaste` 或內建的 `osascript`) |
| 拖曳檔案 (Drag & Drop) | 從檔案管理員拖曳檔案至終端機即可自動插入 `@path` |
| `Shift-Enter` / `Ctrl-Enter` / `Ctrl-J` | 在輸入框內原生換行 (透過 Kitty 鍵盤增強協定，附 `Ctrl-J` 後備；最高展開至 8 列) |
| `Option` / `Cmd` 編輯快速鍵 | 支援 macOS / readline 游標移動與刪除快速鍵 (`Option+Left/Right`、`Option+Backspace` / `Ctrl-W`、`Option+Delete`、`Cmd+Left/Right/Backspace`、`Ctrl-K`) |
| 已停止 Session 送出確認 | 對已結束、失敗或休眠中的 Session 送出訊息前會彈出確認提示，同意後自動恢復或喚醒 (取消時保留草稿) |
| `Alt-Enter` | **加入提示詞佇列**：若 Session 正忙碌，先排入 Daemon 佇列，待閒置時自動送出 |
| `↑` / `↓` | 瀏覽指令與提示詞歷史紀錄 (重啟後仍會保留) |

### 建立 Session 模式快速鍵 (Spawn Mode)

| 快速鍵 | 功能說明 |
| --- | --- |
| `Ctrl-R` | 循環切換角色：`worker` ↔ `coordinator` ↔ `reviewer` (依角色客製注入協作指令) |
| `Ctrl-T` | 切換是否建立獨立 Git Worktree 分支 |
| `Shift-Tab` | 循環切換權限政策：預設 (設定檔) ↔ `ask` ↔ `auto` ↔ `bypass` |
| `Ctrl-F` | 循環切換推理深度 (Effort)：預設 ↔ `low` ↔ `medium` ↔ `high` ↔ `max` |

### 程式碼審查、Git 與 Session 生命週期

| 快速鍵 | 功能說明 |
| --- | --- |
| `{` / `}` | (Diff 視圖) 跳至上一個 / 下一個變更區塊 (`@@`) |
| `(` / `)` (或 `<` / `>`) | (Diff 視圖) 跳至上一個 / 下一個檔案 (`diff --git`) |
| `Enter` / `v` | (Diff 視圖) 摺疊 / 展開游標所在檔案 |
| `e` | (Diff 視圖) 以 `$EDITOR` 開啟游標所在檔案並跳至該列 |
| `X` (或 `:discard`) | (Diff 視圖) 還原游標所在的變更區塊或整個檔案 (再按一次 `X` 或執行 `:discard!` 確認) |
| `c` | (Diff 視圖) 在游標所在程式碼行撰寫審查留言並傳回給 Agent |
| `M` | 將所選 Session 的 Worktree 分支安全合併進主分支 (`:merge --dry-run` 預覽，`:merge --resolve` 委派解決衝突) |
| `G` | 清理 (GC) 已完成且已合併的 Worktree |
| `z` | 切換 Session 暫停 (`SIGSTOP`) 與恢復 (`SIGCONT`) |
| `x` | 中斷目前的 Agent 回合 (Cancel) |
| `K` | 強制終止所選 Agent 子處理程序 (Kill) |
| `a` / `A` / `d` | 權限核准請求：允許一次 / 本回合一律允許 / 拒絕 |

---

## TUI 命令列 (`:command`)

按 `:` 開啟命令列，支援 `Tab` 自動完成：

- `:spawn [--role <role>] <agent>[:model] <prompt>` — 建立新 Agent Session (例如 `:spawn --role coordinator claude:opus "plan architecture"`)
- `:model [name]` — 從下一回合起切換所選 Session 的模型 (不帶參數會開啟選擇器；亦可按 `Space s m`)
- `:effort [low|medium|high|xhigh|max]` — 切換或檢視推理深度
- `:rename <label>` — 重新命名所選 Session
- `:playbook [<name> <goal>]` — 啟動多 Agent 團隊劇本；不帶參數會開啟選擇器 (亦可按 `Space s b`)
- `:export [path]` — 將所選 Session (含其子 Session 樹) 匯出為 Markdown 至 `.ertangle/exports/<label>-<timestamp>.md` 並透過 OSC 52 複製
- `:exec <cmd>` (或 `:sh`) — 直接在 Session 工作區執行 Shell 指令 (繞過 Agent；亦可直接輸入 `!<cmd>`)
- `:login <agent>` — 暫停 TUI 並執行該 Agent 的原生登入流程 (`claude /login`、`codex login`、`opencode auth login`、`copilot`、`agy`)，結束後立即更新登入狀態 (`Request::RefreshAuth`)。僅限本機，連線遠端 Daemon 時會拒絕。
- `:shell [cmd]` / `:interactive [cmd]` — 暫停 TUI 並開啟 `$SHELL` (或透過 `$SHELL -c` 執行 `cmd`)，結束後回到 TUI (含非零結束碼或 Ctrl-C)。僅限本機，連線遠端 daemon 時會拒絕。
- `:handoff <agent> [note]` — 將目前 Session 交接給其他 Agent
- `:resume [prompt]` — 重新連線至已結束的 Session 並接續對話
- `:restart` — 重新啟動 Daemon 並自動恢復進行中的 Session
- `:merge [--dry-run] [--resolve] [--strategy merge|squash|rebase]` — 將 Session 分支合併回主分支
- `:discard` / `:discard!` — (Diff 視圖) 還原游標所在的變更區塊或整個檔案
- `:queue` / `:unqueue` / `:queue clear` — 檢視、移出或清空提示詞佇列
- `:rm` / `:clean` — 移除已結束的 Session / 清除所有已結束的 Session
- `:prune` — 封存已合併且結束的 Worker Session 並移除其 Worktree
- `:budget <amount>` — 檢視或提高 Session 的美元預算上限
- `:remotes` — 遠端主機面板，分為兩個分頁 (`Tab` 切換)。「連出」：每台主機的位址、即時狀態、最近錯誤與 session 數；`c` 連線、`d` 中斷、`r` 立即重試、`a` 新增、`e` 編輯、`x` 移除。離線的遠端以 5 秒 → 15 秒 → 60 秒退避重試，連線前在側邊欄預設摺疊，手動摺疊／展開過的主機則維持你的選擇。「連入」(已與本機配對的主機)：`v` 撤銷／解除撤銷、`f` 切換完整控制權、`x` 忘記、`r` 重新整理
- `:remotes <name> <host:port> [token] [--save]` — 新增主機；省略 token 時以 6 位數配對碼配對
- `:xhost [status]` — 開啟設定面板的「跨主機」區段。另有 `:xhost pair <主機>`、`allow [路徑] [--spawn]`、`deny [路徑]`、`spawn on|off`、`perm ask|auto`、`full-control on|off`、`trust [--revoke <主機>]`
- `:quota` — 顯示所有 Agent 帳號的速率限制視窗與重置倒數
- `:task <title>` / `:tasks` — 建立任務 / 切換至任務看板視圖
- `:task-status <todo|doing|blocked|review|done>` — 更新所選任務狀態
- `:host <target|all>` — 在多主機模式下依主機過濾 Session
- `:sidebar [scope|hosts]` — 在多主機模式下切換側邊欄為 Scope (正交的專案 × 主機篩選) 或 Host Tree (`Host → Project → Session` 拓撲)；不帶參數會直接切換，選擇儲存於 `[tui].sidebar_mode`
- `:remote` — 顯示遠端連線資訊、Tailscale IP 與 Web 版網址
- `:notify on|off|test` — 切換桌面通知或發送測試通知
- `:skill install|uninstall [targets...]` — 安裝或移除內嵌的 `ertangle-ade` 技能 (`claude`、`agents`、`codex`、`opencode`、`all`；省略目標時會開啟自動偵測選擇器)
- `:shutdown` — 關閉 Daemon 與所有執行中的 Agent (需以 `:shutdown!` 確認)

## 跨主機配對與同意

兩台機器 (A 連到 B) 只需配對一次，不需複製 token。

1. 在 A 執行 `:remotes <名稱> <host:port>` (或 `ertangle xhost pair <名稱> <host:port>`)。
2. B 的 TUI 與 Web UI 顯示配對提示與 6 位數配對碼，並註明這組配對碼授予「完整控制權」或「僅限跨主機轉送」。
3. 在 A 的輸入框輸入配對碼 (`Enter` 送出，`Esc` 取消)。配對碼 60 秒後失效；配對失敗時需重新發起。

取得完整控制權時 (預設)，A 會儲存該主機並直接連線，之後可從 A 的 TUI 操作 B 的 session。連線以 Noise 加密；限制請見[設定文件](CONFIG.zh-TW.md)。

**B 端的同意提問**：僅限轉送的已配對主機，若要在未列入允許清單的專案建立 session (或遠端 spawn 為關閉)，B 會詢問：允許本次、總是允許此專案或拒絕。擁有完整控制權的主機不會詢問。專案名稱在 B 上符合多個專案時，B 會詢問要使用哪一個。提問可在 TUI 或 Web UI 回答；沒有回應即拒絕。

**設定 →「跨主機」** (`Space ,` 或 `:xhost`) 可調整：允許遠端 spawn、遠端 spawn 權限上限、配對後授予完整控制權、要求加密連線、目前專案是否開放、允許清單中的專案，以及已配對主機 (按 `Enter` 開啟「連入」分頁)。
