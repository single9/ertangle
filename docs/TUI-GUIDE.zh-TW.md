# TUI 使用手冊與協作實戰

[English](TUI-GUIDE.md) | [繁體中文](TUI-GUIDE.zh-TW.md)

`ertangle` TUI 的完整鍵盤、滑鼠、命令列與多 Agent 協作實戰指南。

---

## 版面配置與視圖

- **版面模式 (Layout Modes)**：預設是**雙欄 (Two-pane)**：左側為 Session 清單，其餘空間都留給主視圖。按 `b` 顯示 `Flow` 拓撲圖與 `Bus / Tasks`，再按一次或按 `Esc` 隱藏。在寬終端機 (`>= 130` 欄) 上它們停靠在右側，較窄時則蓋在主視圖上。按 `L` 可固定並循環切換雙欄、**分頁 (Tabs)** (頂部 Session 分頁 + 中央視圖) 與**三欄 (Three-pane)**。固定為三欄時，`b` 在 `Flow + Bus` 與 `Project` 之間切換右側面板。執行 `:layout auto` 可恢復預設。
- **中央主視圖 (Center Views)**：**Overview** 是主要視圖。其他視圖需要時再開啟，按 `Tab` 即可回到 Overview：
  1. **Overview**：即時串流對話紀錄，支援 Markdown 渲染 (標題、清單、表格、程式碼區塊)。標有已知語言的程式碼區塊會進行語法上色，Markdown 渲染預覽與網頁介面亦同 (網頁介面在區塊結束後才上色)。上色在背景處理畫面上及附近的內容，因此文字可能先以純文字顯示片刻。非常大的區塊只有開頭部分會上色。`diff` 區塊與 `.diff`/`.patch` 檔案會將新增與刪除的行整行上色。
  2. **Diff** (`g` 或 `:diff`)：即時彩色 Git Diff 檢視，支援行內審查留言與捨棄變更區塊 (hunk)。
  3. **Worktrees** (`Space g w` 或 `:worktrees`)：列出所有受管理的 Git Worktree 路徑與磁碟狀態。
  4. **Tasks** (`Space v k` 或 `:tasks`)：依狀態 (`doing`、`review`、`todo`、`blocked`、`done`) 分組的協作任務看板，附相依性標記 (`⧗`)。按 `Enter` 可直接跳至負責人的 Session。
  5. **Flow** (`F` 或 `:flow`)：直角 90 度節點拓撲圖搭配封包動畫，即時呈現 Coordinator / Worker 階層與訊息流向。
- **主題與外觀**：按 `Space ,` 開啟設定面板後，進入 `介面 -> 主題` 即可切換主題 (僅限全域設定)。在主題子選單上下瀏覽時會即時預覽，按 `Enter` 會寫入全域 `config.toml`，按 `Esc` 則會還原原本的主題。也可以執行 `:theme` 顯示目前主題與可用名稱，或執行 `:theme <name>` 直接套用 (支援 Tab 自動完成)。內建預設主題：`mint` (預設)、`amber`、`monochrome`、`tokyo-night`、`catppuccin-mocha`、`light`、`ansi`。自訂主題可放在 `~/.config/ertangle/themes/<name>.toml` (詳見 [CONFIG.zh-TW.md](CONFIG.zh-TW.md#tui-主題-tui僅限全域設定))。
- **面板**：主畫面的面板沒有外框。除了 Session 清單，每個面板都有一列標題，欄與欄之間以一條淡色直線分隔。Session 清單的寬度依最長的名稱調整，但有上下限。目前聚焦的面板標題以強調色顯示。Transcript 標題平常只顯示 Session 名稱、context 用量 (達 80% 變警示色，達 92% 變錯誤色) 與模型，其他項目需要注意時才出現：用量接近或達到上限、prompt 快取命中率偏低 (`CR <pct>%`)、`cold` (閒置或休眠達 60 分鐘且 context 達到 `[auto_compact].cold_hint_min_tokens` (預設 150k)，表示 prompt 快取可能已過期，下一則訊息會以原價重新處理整段對話)、背景處理程序 (點擊標題可開啟 `:ps`)、非預設的權限，以及與 Session 名稱無關的分支。放不下的部分從尾端整段省略，且只有顯示全部專案時才會標出專案。費用、分支、effort、角色與傳輸方式列在 `:quota`。Grid 中選取的格子標題列有底色與左側直條，標題的顏色代表選取 (強調色)、等待中 (警示色) 或 Session 狀態。
- **閱讀寬度與間距**：逐字稿使用整個面板寬度。換行時不會切斷英文單字。工具呼叫與思考各摺疊成一列，太長時以 `…` 截斷 (按 `O` 與 `T` 展開)，只有失敗會另外列出。Agent 工作時，最後一列會顯示執行中的工具與經過時間，或目前的思考。終端機高度達 30 列時，標題下方以及 prompt 與回覆之間各空一列，兩輪對話之間空兩列。較矮的終端機與 Grid 維持緊湊間距。每則 prompt 的左側都有一條貫穿各列的彩色直線 `┃`，以顏色區分你的訊息、其他 agent 的訊息 (附名稱) 與命令。以滑鼠選取自動換行的段落時，會複製成原本的一行。
- **輸入列**：輸入列上下各有一條線，文字接在 `>` 提示符號後面，隨內容增高，最多 8 列。提醒先按鍵時，兩條線與提示符號會變成警示色，進入輸入模式 (prompt、message、`!`、`/`、spawn 等) 時則為強調色。輸入列為空時顯示該模式的提示，開始輸入後，上方的線只顯示收件對象。
- **按鍵提示**：目前視圖或覆蓋層的按鍵只列在最底列，空間不足時從次要的整項省略。覆蓋層開啟時，輸入列與草稿維持原樣。
- **命令列**：操作 ertangle 本身的內容都在最底列輸入，暫時取代按鍵提示，包含 `:` 命令、`f` 搜尋、`Ctrl-K` 跳轉與配對碼。命令候選從它的正上方展開。輸入列的高度與草稿在這段期間不變。
- **說明與覆蓋層**：覆蓋層 (說明、設定、選擇器、提問、`Space` 選單、QR Code、預覽) 保留外框。說明面板 (`?` / `:help` / `Space ?`) 以分類分頁整理，並支援即時 `/` 搜尋。較長的覆蓋層內容 (包含說明面板) 會顯示低調的單色捲軸。
- **版本識別**：`ert --version` 會顯示 `v<semver>+<short_hash>`，方便辨識建置版本。

---

## 標頭

最上方兩列顯示目前所在的範圍，以及從其他視圖返回的位置：

```
 0 全部   1 p01 ●1   2 p02 ●1   3 p03 ●1                                                   claude:5h 剩58%
 ‹ Overview
```

- **第一列**：左側是專案列 (見下節)。專案少於兩個時改為顯示專案名稱。連線多台主機且設定主機篩選時，後面會接 `@host` (點擊可清除篩選)。右側是 Agent 額度摘要 (額度偏低時以警示色顯示，點擊開啟 `:quota`)。費用與 Token 數量在 `:quota` 中查看。
- **第二列**：在 Overview 時留白。在 Flow、Diff、Worktrees、Tasks 與 Grid 會顯示 `‹ Overview`，點擊即可返回。右側依序是未連線的主機 (點擊開啟 `:hosts`)、上次開啟 Bus 之後的新訊息數 (點擊即可開啟 Bus，TUI 啟動前的訊息不計入)，以及與預設值不同的切換狀態。
- 終端機較窄時，放不下的額度摘要會省略，`‹ Overview` 縮短為 `‹`。

---

## 專案列

有兩個以上的專案時，標頭第一列會以等寬分頁列出 `全部` 與每個專案 (所有版面皆顯示)，不必開啟選擇器就能看出哪個專案需要你處理。高度 30 列以上的終端機會在分頁上方多留一列空白。

| 標示 | 意義 |
|---|---|
| 整格警示色、`◆N` | N 個 Session 正在等待你回答或核准 |
| `✗` | 有 Session 失敗或額度用盡，而且你還沒看過，切到該專案或選取該 Session 後就會消失 |
| `●` | 有 Session 執行中 |
| 底色凸起、粗體名稱 | 目前的專案範圍 |
| `+N` | 有 N 個專案放不下，`+N ◆` 表示其中有專案正在等待 |

每個專案前面的數字是它的快速鍵：按 `Space 1`–`Space 9` 直接切換到該專案，按 `Space 0` 切換到 `全部`。第 10 個以後的專案沒有編號。也可以點擊分頁的任何位置，或按 `,` / `.` 切換到上一個／下一個專案 (`p`、`P`、`H` 用法不變)。點擊 `+N` 會開啟選擇器。空間不足時所有分頁一起變窄 (名稱跟著縮短)，仍放不下時才優先隱藏閒置的專案。

連線多台主機時，各主機登記的專案 (`[tui].projects`) 都會列出。在某台主機上從清單移除的專案，其他主機也不會再列出，除非它還有執行中的 Session，或同名專案仍在另一台主機的清單中。變更約在 2 秒內同步。

---

## Session 名稱

沒有指定標籤的 Session，標籤是 `<role>/<4 個字元>`。在您輸入第一則有內容的提示詞後，畫面上改用標題顯示：先取提示詞的第一行，Agent 能產生標題時 (例如 Claude) 再換成它的版本。斜線指令、`!` 指令與太短的提示詞 (例如 `ok`) 不會用來命名。`/clear` 之後會依下一則提示詞重新命名。

- 標籤不會改變：指令與 `@` 提及仍使用標籤。選取 Session 後按 `:quota` 可以看到標籤，各選擇器也會在標題後附上標籤。
- 自行指定的標籤 (包含 `:rename <label>`) 一律優先於標題。
- 不需要時，在 `:settings` 關閉「自動命名 session」(`sessions.auto_title`)。

## 下一則提示詞建議

選取的 Session 正在等您、且輸入框空白時，框內可能以淡色文字顯示一則建議。在 prompt 模式按 `Tab` 或 `→` 可把它填入輸入框，再自行修改或按 `Enter` 送出。建議不會自動送出。

- 您自己建立的 Claude Session 會顯示 Claude 預測的下一則提示詞。由 Agent 建立的 worker 不會要求預測。此功能需要支援 `--prompt-suggestions` 的 `claude` CLI。
- 其他情況由 ertangle 在本機產生建議，不消耗 token：合併已完成 worker 的分支、檢查失敗的 Session，或修正失敗的指令。
- 有草稿、費用上限或快取已冷的提示時，改為顯示該提示。
- 不需要時，在 `:settings` 關閉「建議下一則提示詞」(`sessions.prompt_suggestions`)。已在執行的 Claude Session 在重新啟動前仍會預測，但不會顯示。

## 多主機側邊欄

連線兩台以上主機時，左側側邊欄以正交的 `(專案 × 主機)` 選擇器篩選，目前範圍顯示在專案列與標頭：

- **`p`**：開啟邏輯專案選擇器 (`全部專案` 加上跨主機聚合的邏輯專案)，選取後會將側邊欄縮小至該專案 (跨主機)。
- **`P`**：在目前專案與全部專案之間切換，並保留主機篩選條件。
- **`H`**：循環切換主機篩選 (全部主機 → 本機 → 各遠端 → 全部主機)。也可以用 `:host <名稱>` 直接指定，點擊 Header 的 `@host` 則會清除篩選。

邏輯專案以各 session 根目錄的目錄名稱命名，因此同名專案會跨主機自動聚合。

- 僅選取單一專案時，session 以平面清單呈現 (不重複顯示專案標頭)。
- 選取全部專案時，session 會依邏輯專案分組並涵蓋相符的主機，遠端 session 右側會標註青色 `@host`。
- 在其他主機建立的 worker (`專案@host`、`@host`、scratch) 會列在建立它的本機 session 底下，並沿用父 session 的專案範圍。該主機未連線時，改顯示一列淡色的 `標籤@host`：無法查看內容，但仍可終止。
- 反向的情況 (其他主機在這台主機建立的 session)：執行中時不受專案範圍限制，一律列出，右側標註建立者的 `@host` (該列已有 `@host` 標籤時除外)。
- 離線或沒有 session 的主機不會出現在左側清單。Header 會列出未連線的主機，`:hosts` 會列出全部主機。
- `Ended (N)` 也套用相同的 `(專案 × 主機)` 範圍。

專案列上目前的專案 (只有一個專案時為專案名稱) 與其後的 `@host` 會反映目前 Scope。

---

## 協作實戰：Coordinator + Worker 多 Agent 開發流程

針對跨多個模組的中大型功能，你可以啟動一個 **Coordinator** Session 負責拆解需求、在共享看板建立具相依性的任務，並同步在獨立 Git Worktree 中啟動多個 **Worker** Session 並行實作，你只需在同一個 TUI 內審查 Diff 並安全合併。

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

- **左側 Sessions 面板**：以樹狀線 (`├─`、`└─`) 顯示父子階層，並以動畫標示執行中的 Session。終端機高度達 30 列且清單放得下時，有子 Session 的樹與相鄰項目之間、以及「已結束」摺疊區上方會空一列。
- **中央 Tasks 視圖 (`Space v k`)**：即時顯示 T1 與 T2 處於 `doing` 狀態。當 T1 與 T2 皆完成為 `done` 時，Daemon 會自動將 T3 從 `blocked` (`⧗`) 解鎖為 `todo`，並喚醒其負責人。
- **省 Token 通訊協定**：Agent 間的訊息嚴格遵循精簡英文格式 (`TASK_DONE`、`TASK_BLOCKED`、`QUERY:`、`ANSWER:`) 且零寒暄。Worker 送出 `TASK_DONE` 後會立即結束回合。

### 步驟 3：審查 Diff、處理衝突與安全合併

1. **檢視與留言審查 Diff**：以 `j` / `k` 選取 `worker-backend` 後按 **`g`** 開啟 **Diff 視圖**。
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
| `Space` | 開啟 **Which-key 選單** (`s` Session、`g` Git、`v` 視圖、`m` 訊息、`d` 系統：`Space d Q` 關閉 Daemon 並離開、`Space d R` 重啟、`Space d U` 更新 ertangle，`?` 說明) |
| `:` | 在最底列開啟 ertangle **命令列** (支援 `Tab` 自動完成) |
| `/` | 開啟輸入框並填入 `/`，執行所選 Session 的 Agent 自己的**斜線指令** (以 `↑`／`↓` 選取)，原有草稿會保留 |
| `!` | 進入 **Shell 指令模式** (直接在所選 Session 的工作區執行 Shell 指令 `!<cmd>`) |
| `n` | 建立新 Session (選擇 Agent、模型、輸入提示詞，支援 `Ctrl-R` 角色、`Ctrl-T` Worktree、`Ctrl-F` 推理深度，在專案標頭上按 `n` 可直接在該主機以專案根目錄為 `cwd` 建立，或在主機存根上使用已知的遠端工作目錄) |
| `i` / `Enter` | 聚焦輸入框以送出提示詞 (支援 `@peer` 與 `#channel` 路由)。在已達用量上限的 Session (`⊘`) 上會開啟選單，可調高上限並繼續、交接或結束 |
| `j` / `k` 或 `↑` / `↓` | 在左側欄選取專案標頭、Session (`Sessions`) 與已結束摺疊區 (`Ended`)。移動游標不會改變 `Scope` 篩選。在 Diff 移動游標列，在 Tasks 視圖選取任務 |
| `,` / `.` | 切換到專案列的上一個／下一個專案 |
| `Space 0`–`Space 9` | 切換到專案列上該編號的專案 (`0` 為全部) |
| `p` (或點擊專案列的 `+N`) | 開啟寬版支援滑鼠的**專案選擇器 (Project Picker)** 浮層 (含全部專案與跨所有已連線主機的活躍優先、依最近使用排序專案清單，遠端專案標註 `@host`，採顯示寬度對齊與樣式標記列、活躍/總數計數、搜尋過濾、捲軸、點擊切換、滾輪捲動、按 `Ctrl-D` / `Delete` 移除無活躍 Session 的本機專案至 `[tui].hidden_projects`、點擊外部關閉，`Ctrl-B` 與 `:project open` 僅支援本機)。多主機 Scope 模式下選取邏輯專案會設定 `Scope` 的專案範圍 (跨主機)。若未帶 `--project` 從未知目錄啟動，會先彈出確認提示詢問是否開啟該目錄或改選其他專案 (若為 `$HOME` 或系統根目錄會顯示警告) |
| `l` / `→` / `h` / `←` / `Space` | 在側邊欄展開 (`l` / `→`) 或收合 (`h` / `←`) 專案群組標頭或已結束摺疊區 (`▸ Ended (N)`) (`Space` 為切換) |
| `w` | 跨專案與跨已連線主機跳轉至下一個待處理的核准請求或提問 (`◆N` 徽章，若目標位於其他專案或主機，會自動切換主機並將 `here` 範圍放寬為 `all`) |
| `[` / `]` | 跳至上一個 / 下一個 Session |
| `Ctrl-K` | **任意跳轉 (Jump-Anywhere)**：模糊搜尋並跳至任意 Session |
| `Space s m` (或 `:model`) | 開啟所選 Session 的**模型選擇器** (輸入任意子字串/子序列過濾，`Enter` 切換) |
| `Space ,` (或 `:settings`) | 開啟**設定面板** (按 `s` 切換全域 / 專案 `.ertangle/config.toml`、按 `Del` 清除專案覆寫，在分頁 8 開啟「信任此專案」可讓專案自己的設定放寬你的防護，詳見[信任的專案](CONFIG.zh-TW.md#信任的專案-defaults-trusted_projects僅限全域)，可調整預設 Agent、Worker 順序、各 agent 的 `bin` / 模型 / 候選 `models` / 推理深度 / `args` / `env` (`KEY=VALUE`) / `allowed_tools` / `disallowed_tools` / 內建 `sandbox`、自動壓縮與各角色的 `auto_compact_max_tokens`、用量上限、委派模式、防休眠、**開機自動執行** (僅限本機，見[開機自動執行](CLI.zh-TW.md#開機自動執行))、Web 版支援、`[review]` 自動程式碼審查、各角色的 agent / model / effort / 權限 / 唯讀、模型限制清單 `[roles.<role>] allowed_models` / `blocked_models` (僅限全域) 與免確認清單 `[agent_spawn] allowed_models` (僅限全域)、Git 合併與審查選項、協作說明文字、各角色的 `instructions`、worktree 相依套件與連結路徑、子 agent 層數、各角色的 token 與成本上限、子 agent 權限上限、額度換手 (`[handoff]`)、閒置 compact 的 token 門檻與角色、封存 session 的保留設定 (`[sessions]`)、外層沙箱 `extra_rw_paths` (僅限全域)、介面 (`[tui]` 版面、主題顏色、通知方式與指令、隱藏的專案)、Web 版的 `accept_master_token`、`[cross_host]` 對外名稱、配對與 scratch 上限、Playbook (每個範本一個開關，按 `e` 修改說明) 等。清單列按 Enter 開啟，輸入文字後按 Enter 新增，按 Del 刪除。換手目標用選的：先選 agent 再選模型，按 `←→` 調整順序。主題顏色也用選的：先選項目，再挑色票或輸入色碼，會即時預覽並立即套用)。滑鼠操作：點擊分頁切換，點擊列選取、再點一次啟用，滾輪上下移動，點擊數值清單的項目選定，點擊清單或面板外部關閉 |
| `Space w` (或 `:web qr`) | 顯示 **Web 版一次性配對連結與 QR Code** 彈出視窗 (5 分鐘內有效、限用一次，視窗顯示剩餘時間，按 `r` 換新的配對碼、`c` 複製，`:web copy` 只複製不開視窗)。已配對過的瀏覽器再次掃描時沿用原本的配對，不會重複配對 |
| `q` / `Q` | `q` 離開 TUI (Daemon 與 Agent 會在背景持續執行)，`Q` 停止 Daemon (等同 `:shutdown`) |

**自動程式碼審查設定** (`:settings` 的 `4: 審查` 分頁，詳見 [`[review]`](CONFIG.zh-TW.md#自動程式碼審查-review))：

| 項目 | 設定鍵 | 可選值 |
| --- | --- | --- |
| 自動審查觸發時機 | `review.mode` | `off` → `on_review` → `on_task_done` → `on_turn_with_diff` |
| 沒有 Reviewer 時自動建立 | `review.spawn_if_missing` | `on` / `off` |
| 自動合併前須通過審查 | `review.gate_merge` | `on` / `off` |
| 退回修改的輪數上限 | `review.max_rounds` | `1`–`5` |
| 建議審查行數門檻 | `review.suggest.min_lines` | `0` (停用)、預設選項或自訂整數 |
| 建議審查路徑條件 | `review.suggest.paths` | 逗號分隔的 glob、`[]` (停用) |

### 對話紀錄、搜尋與剪貼簿

| 快速鍵 | 功能說明 |
| --- | --- |
| `t` | 切換對話顯示模式：Markdown 渲染 ↔ 純文字 |
| `T` (或 `:thoughts`) | 展開 / 收合 Agent 思考過程 (預設收合成一列) |
| `O` (或 `:tools`) | 摺疊 / 展開工具呼叫 (連續成功的工具呼叫預設摺疊) |
| `f` (或 `:find <text>`) | 在對話紀錄或 Diff 中**即時搜尋** (`Enter`/`↓` 下一筆、`↑` 上一筆、`Esc` 離開) |
| 滑鼠拖曳 | 在中央面板選取文字，放開即複製到剪貼簿。逐字稿中整行選取的內容複製為 Markdown，部分選取的行照畫面文字複製 |
| 滑鼠左鍵點擊連結與檔案路徑 | 連結以瀏覽器開啟，檔案在置中的**檔案預覽浮層**開啟 (支援 `file://`、Markdown 連結與純文字／反引號路徑，含跨行折行、程式碼區塊與表格儲存格，並解析 `#L<start>-L<end>`、`:line` 與 `(lines A-B)` 行號)。預覽浮層內的連結同樣可點擊 |
| `Ctrl`+左鍵點擊 | 左鍵點擊的替代方式，按下即開啟且不會開始選取，找不到檔案時於狀態列提示。部分 macOS 終端機會改為顯示內容選單 |
| 滑鼠移到連結上 | 可點擊的連結與檔案路徑會加上底線與粗體，狀態列沒有其他訊息時同時顯示目標 |
| `Cmd`+點擊 | 由支援 OSC 8 超連結的終端機 (例如 iTerm2、Ghostty) 處理，檔案會以外部程式開啟，不會進入預覽浮層。SSH 連線或其他主機的 Session 只提供 `http(s)` 超連結 |
| 檔案預覽浮層 | Markdown 檔預設以渲染檢視開啟 (`r`/`m` 切換渲染 / 原始)。PNG、JPEG、GIF (首格)、WebP、BMP 圖片依終端機使用 Kitty、iTerm2 或半方塊字元顯示。原始碼 (含 Markdown 原始檢視) 依檔名、副檔名或 shebang 進行語法上色，網頁介面亦同。無法辨識的語言、超過 1,000 字元的行、前 1 MiB 之後的內容，以及解析滿 2 秒後剩下的部分維持純文字。`y` 複製路徑、`o` 外部開啟、`Esc`/`q` 或點擊外部關閉，文字檢視可用 `j`/`k`/`Ctrl+d`/`Ctrl+u`/`PgUp`/`PgDn`/`g`/`G` 捲動 |
| 滑鼠滾輪 | 游標位於左側欄時捲動 `Sessions`，開啟選擇器浮層時捲動清單，位於設定面板時移動游標，其餘情況捲動中央面板 |
| `Y` (或 `:copy`) | 複製目前中央面板完整內容 (自動排除標題、分隔線與側邊欄) |
| `F2` | 切換滑鼠擷取模式 (關閉後可使用終端機原生選取，或直接用 `Shift`+拖曳) |
| `PgUp` / `PgDn` | 向上 / 向下捲動對話紀錄 (會暫停自動捲動) |
| `Home` / `End` | 跳至頂端 / 跳至底端並恢復自動追蹤。往上捲動時，逐字稿左下角會顯示 `↓ 回到最新 (End)`，也可以直接點選 |
| `P` | 切換專案檢視範圍：僅目前專案 (`here`) ↔ 全部專案 (`all`)。多主機 Scope 模式會切換 `Scope` 的專案範圍並保留主機篩選條件。其他專案或主機有待處理項目時會顯示 `◆N` 徽章 |
| `H` | (多主機) 循環切換主機篩選：全部主機 → 本機 → 各遠端 → 全部主機 |

在逐字稿中拖曳複製的內容依選取範圍而定：

- 整行選取時複製 Markdown 原始碼，包含標題、強調、連結、表格列與程式碼。自動換行的多列合併為一行，依寬度截短的工具或思考列會給出完整文字。
- 只選取程式碼時不含圍欄 (fence)。選取範圍超出程式碼時會包含圍欄。
- 不會複製 ertangle 加上的記號，例如提示詞直條與 `⎿` 邊欄。原始文字檢視 (`t`) 則照畫面文字複製。

每次複製都會透過 OSC 52 送給終端機，讓終端機可以顯示自己的通知。非 SSH 時另外以 `pbcopy`、`wl-copy`、`xclip` 或 `xsel` 複製。很長的文字只有在這些工具都無法使用時才送給終端機。

#### Prompt 時間

每則 prompt 的第一列右側顯示送出時間與該回合花費的時間，例如 `14:32 · 3m12s`。你的 prompt、其他 agent 送來的 prompt 與 agent 命令都會顯示。

- 時間是你送出 prompt 的時間，排隊等待的 prompt 也一樣。不是今天的時間會帶日期 (`12/30 14:32`)。
- 花費時間從 agent 開始處理這則 prompt 算到回合結束，包含等待核准的時間。回合結束時才出現，未滿 1 秒不顯示。回合結束後仍在執行的背景指令與 worker 不計入。
- 多則 prompt 在同一回合時，只有第一則顯示花費時間。
- 窗格太窄時先省略花費時間，再省略時間。原始文字模式 (`t`) 不顯示，複製時也不會包含。
- 在設定畫面關閉「顯示 prompt 時間」(`tui.prompt_times`) 即可停用，立即生效。

### 提示詞輸入與佇列

| 快速鍵 / 語法 | 功能說明 |
| --- | --- |
| `!<cmd>` | **在 Session 工作區直接執行 Shell 指令** (不經過 Agent，例如 `!cargo test`，或在 Normal 模式按 `!`) |
| `@filename` | **模糊檔案附加**：輸入 `@` 模糊搜尋專案檔案，自動附加純文字檔 (上限 256 KB) 或圖片 (上限 5 MB) |
| `Ctrl-V` | 從系統剪貼簿貼上圖片，Normal 模式亦可使用 (Linux 需安裝 `wl-paste` 或 `xclip`，macOS 使用 `pngpaste` 或內建的 `osascript`) |
| 拖曳檔案 (Drag & Drop) | 從檔案管理員拖曳檔案至終端機即可自動插入 `@path` |
| `Shift-Enter` / `Ctrl-Enter` / `Ctrl-J` | 在輸入框內原生換行 (透過 Kitty 鍵盤增強協定，附 `Ctrl-J` 後備，最高展開至 8 列) |
| `Option` / `Cmd` 編輯快速鍵 | 支援 macOS / readline 游標移動與刪除快速鍵 (`Option+Left/Right`、`Option+Backspace` / `Ctrl-W`、`Option+Delete`、`Cmd+Left/Right/Backspace`、`Ctrl-K`) |
| 已停止 Session 送出確認 | 對已結束、失敗或休眠中的 Session 送出訊息前會彈出確認提示，同意後自動恢復或喚醒 (取消時保留草稿) |
| `Alt-Enter` | **加入提示詞佇列**：若 Session 正忙碌，先排入 Daemon 佇列，待閒置時自動送出。排隊中的提示詞會以較暗樣式加上 `[排隊中]` 顯示於對話紀錄尾端，送出後即轉為一般提示詞列 |
| Agent 忙碌時按 `Enter` | 提示詞立即送給 Agent，在 Agent 讀取前以較暗樣式加上 `[等待送達 · S 立即送出]` 顯示 (Claude 與 Codex 在步驟之間讀取，ACP Agent 在前一輪結束後逐則讀取。按 `S` 或 `:sendnow` 可中斷目前回合併立即送出等待中的提示詞。按 `x` 中斷或達到用量上限時，ACP Agent 尚未讀取的提示詞不會送出，逐字稿會註明幾則未送出，Claude 則會在按 `x` 後接著處理已收到的提示詞)，讀取後在對應位置轉為一般提示詞列 |
| `Ctrl-T` (或 `:move`、`Space m v`) | **將提示詞移到其他 Session**，詳見[下方說明](#將打錯-session-的提示詞移走) |
| `Esc` | 離開輸入框，文字留作草稿，詳見[下方說明](#繼續未送出的提示詞) |
| `↑` / `↓` | 瀏覽指令與提示詞歷史紀錄 (重啟後仍會保留) |

輸入框的標題以 `→ 專案 · Session` 開頭，標示文字會送給誰。輸入 `@session 訊息` 或 `#channel 訊息` 時，改為標示該 Session 或頻道。

#### 繼續未送出的提示詞

每個 Session 都有自己的草稿。輸入到一半選取其他 Session 時，文字會留在原本的 Session，輸入框改為顯示新 Session 的草稿。

- **離開再回來**：按 `Esc` 離開輸入框，按 `i` 從停下的地方繼續，提示詞和訊息 (`m`) 都會維持原本的種類。有草稿的 Session 會標示 `✎`，收合的「已結束」群組內有草稿時也會標示。
- **捨棄**：按 `Ctrl-U` 刪除該行游標前的文字。輸入框清空後就不會留下草稿。
- **每個 Session 一份草稿**：加入草稿的文字會接在新行。Agent 指令 (`/`)、Shell 指令 (`!`) 以及送給 `@session` 或 `#channel` 的內容不會與其他文字合併，被換下的那一份會放進輸入歷史紀錄，可按 `↑` 取回，狀態列會說明。
- **沒有選取 Session 時**：文字會保留到下次沒有選取 Session 時，或隨你建立的第一個 Session 帶過去。
- **送出失敗**：文字會恢復成草稿。
- **Session 不在了**：Session 移除後，草稿會放進輸入歷史紀錄，按 `↑` 取回。交接後，草稿會移到新的 Session。

離開 TUI 後草稿不會保留。

#### 將打錯 Session 的提示詞移走

1. 輸入時按 `Ctrl-T` 會移動草稿。輸入框是空的，或在 Normal 模式使用 `:move` 或 `Space m v` 時，移動的是你最近送給所選 Session 的提示詞。
2. 選擇目標 Session。清單包含所有專案與主機上執行中的 Session，輸入文字可以篩選。按 `Esc` 取消時會保留草稿，也不會影響原 Session。
3. 文字會放進目標 Session 的輸入框。目標已有草稿時，文字會接在草稿後的新行。確認後按 `Enter` 送出。

已經送出的提示詞，依進度有不同的處理方式：

| 提示詞的狀態 | 原 Session 的處理方式 |
| --- | --- |
| 排隊中 | 從佇列移除 |
| 正在處理 | 中斷該回合，已經改動的檔案不會復原 |
| 在 Agent 處理其他工作的途中讀取 | 不中斷，讓先前的工作繼續。要一併停止時，請在該 Session 按 `x` |
| 已送達，但 Agent 還沒讀取 | 無法收回，Agent 仍會處理，狀態列會說明 |
| 之後還有較新的提示詞 | 不處理，以免中斷較新的那一則 |
| 已經回覆完 | 不需要處理 |

Shell 指令 (`!<cmd>`) 不會移動。`@file` 仍會指向原專案的檔案。原專案在其他機器上時，目錄路徑會維持相對路徑，狀態列會請你確認。無法找回已送出提示詞的附件時，狀態列會請你重新附加。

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
| `S` | 中斷目前回合併立即送出等待中的提示詞 (`:sendnow`) |
| `K` | 強制終止所選 Agent 子處理程序 (Kill) |
| `a` / `A` / `d` | 權限核准請求：允許一次 / 這個 Session 內的相同操作都允許 / 拒絕 |
| `v` | 展開或收合核准提示，查看完整的請求內容 (僅在內容超出畫面時可用，Diff 檢視除外) |

---

## TUI 命令列 (`:command`)

按 `:` 在畫面最底列開啟命令列，支援 `Tab` 自動完成：

- `:spawn [--role <role>] <agent>[:model] <prompt>` — 建立新 Agent Session (例如 `:spawn --role coordinator claude:opus "plan architecture"`)
- `:model [name]` — 從下一回合起切換所選 Session 的模型 (不帶參數會開啟選擇器，亦可按 `Space s m`)
- `:effort [low|medium|high|xhigh|max]` — 切換或檢視推理深度
- `:rename <label>` — 重新命名所選 Session
- `:playbook [<name> <goal>]` — 啟動多 Agent 團隊劇本，不帶參數會開啟選擇器 (亦可按 `Space s b`)
- `:export [path]` — 將所選 Session (含其子 Session 樹) 匯出為 Markdown 至 `.ertangle/exports/<label>-<timestamp>.md` 並透過 OSC 52 複製
- `:exec <cmd>` (或 `:sh`) — 直接在 Session 工作區執行 Shell 指令 (繞過 Agent，亦可直接輸入 `!<cmd>`)
- `:login <agent>` — 暫停 TUI 並執行該 Agent 的原生登入流程 (`claude /login`、`codex login`、`opencode auth login`、`copilot`、`agy`)，結束後立即更新登入狀態 (`Request::RefreshAuth`)。僅限本機，連線遠端 Daemon 時會拒絕。
- `:shell [cmd]` / `:interactive [cmd]` — 暫停 TUI 並開啟 `$SHELL` (或透過 `$SHELL -c` 執行 `cmd`)，結束後回到 TUI (含非零結束碼或 Ctrl-C)。僅限本機，連線遠端 daemon 時會拒絕。
- `:handoff <agent> [note]` — 將目前 Session 交接給其他 Agent
- `:resume [prompt]` — 重新連線至已結束的 Session 並接續對話
- `:restart` — 重新啟動 Daemon 並自動恢復進行中的 Session (會中斷 Session 時請用 `:restart!`)。若已安裝新版本，Daemon 回來後目前的 TUI 也會自行重新載入。輸入框還有文字或開著對話框時，以及其他開啟中的 TUI，狀態列會持續提示你重新開啟
- `:update` (或 `Space d U`) — 安裝本機的最新版本，即使目前顯示的是其他主機。更新在背景進行，不中斷 Session，也不會重啟 Daemon。離開 TUI 或關閉終端機後更新仍會繼續，過程記錄在 state 目錄的 `update.log`，詳見[更新](CLI.zh-TW.md#更新)。本機 Daemon 比已安裝的執行檔舊時，狀態列會持續顯示「<version> 已安裝 · :restart 套用」，以 `ertangle update` 或其他 TUI 更新時也一樣。原始碼建置與設定 `ERTANGLE_REMOTE` 時不顯示
- **新版本提示** — TUI 開啟期間，有新版本發行滿 3 天後，狀態列會顯示「有新版 <version> · :update」，版本號為最新版。可在 `:settings` 的「檢查新版本」關閉，詳見 [`[update]`](CONFIG.zh-TW.md#新版本檢查-update僅限全域設定)
- `:merge [--dry-run] [--resolve] [--strategy merge|squash|rebase]` — 將 Session 分支合併回主分支
- `:discard` / `:discard!` — (Diff 視圖) 還原游標所在的變更區塊或整個檔案
- `:queue` / `:unqueue` / `:queue clear` — 檢視、移出或清空提示詞佇列
- `:move [過濾文字]` — 將提示詞移到其他 Session，並先以過濾文字篩選清單，詳見[將打錯 Session 的提示詞移走](#將打錯-session-的提示詞移走)
- `:rm` / `:clean` — 移除已結束的 Session / 清除所有已結束的 Session
- `:prune` — 封存已合併且結束的 Worker Session 並移除其 Worktree
- `:budget [session] <amount>` — 調高 Session 的用量上限：純數字為美元，`30M` / `500k` 為 token。不帶參數時，開啟已達上限的 Session 的處理選單
- `:hosts` — 已配對主機面板，分為兩個分頁 (`Tab` 切換)：「主機」(位址、即時狀態、最近錯誤與 session 數) 與「Web 裝置」。`c` 連線、`d` 中斷、`r` 立即重試、`a` 配對新主機、`v` 停用／啟用、`n` 改名、`x` 忘記 (再按 `y` 確認)、`R` 重新整理。離線的主機以 5 秒 → 15 秒 → 60 秒退避重試，連線前在側邊欄預設摺疊，手動摺疊／展開過的主機則維持你的選擇
- `:hosts pair <名稱> [host:port]` — 以 6 位數配對碼配對主機。另有 `:hosts status`、`:hosts rename <主機> <新名稱>`、`:hosts enable|disable|forget <主機>`
- `:quota` — 顯示所有 Agent 帳號的速率限制視窗與重置倒數，所有 Session 的費用與 Token 合計，以及所選 Session 的費用、分支、effort、角色與傳輸方式
- 額度用完的 session 備註會顯示預計自動接續的時間，見 [CONFIG](CONFIG.zh-TW.md) 的 `resume_after_quota`
- `:task <title>` / `:tasks` — 建立任務 / 切換至任務看板視圖
- `:task-status <todo|doing|blocked|review|done>` — 更新所選任務狀態
- `:host <target|all>` — 在多主機模式下依主機過濾 Session
- `:remote` — 顯示遠端連線資訊、Tailscale IP 與 Web 版網址
- `:notify on|off|test` — 切換桌面通知或發送測試通知
- `:skill install|uninstall [targets...]` — 安裝或移除內嵌的 `ertangle-ade` 技能 (`claude`、`agents`、`codex`、`opencode`、`all`，省略目標時會開啟自動偵測選擇器)
- `:shutdown` — 關閉 Daemon 與所有執行中的 Agent (需以 `:shutdown!` 確認)

**Agent 指令**：按 `/` 開啟輸入框並填入 `/`，只列出所選 Session 的 Agent 回報的斜線指令，提示框標題會標示所屬的 Agent (例如 `claude 指令`)。在 prompt 輸入 (`i`) 開頭輸入 `/name` 也一樣。清單不分大小寫，先列出開頭相符的名稱，再列出名稱中包含輸入文字的指令。`↑`／`↓` 或 `Ctrl-P`／`Ctrl-N` 移動，`Tab` 把選取的指令填入輸入框。輸入的名稱正好是某個指令且沒有移動選取時，`Enter` 直接送出。否則 `Enter` 只填入指令，再按一次才送出。用 `↑` 取回的歷史紀錄在修改前不會開啟清單。Agent 有提供時，名稱後面會顯示參數提示與說明 (Claude 與透過 ACP 連線的 Agent)，超出寬度的部分會截斷。`/name` 會原樣送給所選 Session，即使 ertangle 有同名命令也一樣 (`/model` 送給 Agent，`:model` 仍是 ertangle 的)。`//name` 仍可使用。對話紀錄以指令樣式顯示 (`⌘ /name args`)。Claude 指令印出的內容會顯示在 `⎿` 之後。

| 輸入 | 結果 |
| --- | --- |
| Agent 回報過的 `/name` | 送給 Agent |
| Agent 沒有回報的 `/name` | 送給 Agent，狀態列提示可能被當成一般文字 |
| 只有 ertangle 有的 `/name` | 不送出，狀態列提示改用 `:name` |
| 只有 Agent 有的 `:name` | 未知的命令，狀態列提示改用 `/name` |

沒有選取 Session，或 Agent 沒有回報任何指令時，提示框會以一行說明。

## 跨主機配對

兩台機器 (A 連到 B) 只需配對一次，不需複製 token。配對後雙向皆可使用，且連線一律以 Noise 加密。

1. 在 A 執行 `:hosts pair <名稱> <host:port>` (或 `ertangle hosts pair <名稱> <host:port>`)。
2. B 的 TUI 與 Web UI 顯示配對提示與 6 位數配對碼。
3. 在 A 的輸入框輸入配對碼 (`Enter` 送出，`Esc` 取消)。配對碼 60 秒後失效。配對失敗時需重新發起。

已配對的主機都可以傳訊息、傳送分支，以及在 B 上啟動 worker。B 不會被詢問是否同意 spawn：遠端 worker 啟動時會顯示通知，說明哪台主機在哪個專案啟動了哪個 session，稽核紀錄也會保留。發送端使用的專案名稱在 B 上符合多個相近專案時，B 會詢問要使用哪一個 (可在 TUI 或 Web UI 回答，沒有回應即拒絕 spawn)。完全沒有符合時，發送端會收到錯誤並建議改用 `scratch@host`。可隨時停用或忘記主機來切斷連線。

沒有監聽的已配對主機 (只對外撥接的筆電) 在連線期間與其他遠端主機一樣顯示：TUI 透過本機 daemon 連到它。

**設定 →「跨主機」** (`Space ,`) 顯示本機公鑰與已配對的 Web 裝置。在主機列按 `Enter` 開啟 `:hosts`。
