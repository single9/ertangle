# T201: Agent 忙碌時送出的 prompt 在送達前以淡色顯示

Status: done

Priority: P2 / Scope: core, daemon, adapter, tui, web / Depends on: -

## 問題

Agent 忙碌時按 Enter 送出的 prompt 會立即顯示為一般提示詞列，但 agent 實際讀取它的時間較晚 (Claude 在工具呼叫之間)，畫面看不出訊息還沒送達。其他 CLI 工具會先以淡色顯示，送達後才轉為一般樣式。1e28f6ca 只處理了 ertangle 自己的佇列 (Alt-Enter)。

## 決定

Enter 的行為不變 (文字立即交給 agent)，只改顯示方式；送達時間能取得真實訊號就用真實訊號，否則用近似值。

## 調查 (各 adapter 在一輪進行中收到輸入時的行為)

- Claude (`stream-json`)：一輪進行中寫入 stdin 的訊息會在下一個工具結果之後併入同一輪。加上 `--replay-user-messages` 後，Claude 讀取訊息時會回放一則 `isReplay: true` 的 user 訊息，是真實的送達訊號 (Claude Code 2.1.346 實測)。
- Codex (`app-server`)：一輪進行中的 `turn/start` 會併入同一輪 (steer)，並幾乎立即記錄成 `userMessage` thread item (帶 `clientId`)，也是真實訊號 (codex-cli 0.170.0 實測)。
- ACP：每次送出都是一個並行的 `session/prompt`。OpenCode 會直接拒絕第二個 (`Session already has an active ACP prompt`)，訊息就此遺失。ACP 規格每個 session 同一時間只允許一個 prompt，沒有回顯。
- PTY：不產生 `UserPrompt`，維持原狀。

## 做法

- `Event::UserPrompt` 加上 `pending` (預設 `false`，為 `false` 時不寫出)：非 PTY 且送出時 session 不是 Idle。
- 新增 `Event::PromptDelivered { session, text }`：adapter 回報 agent 讀取了訊息 (`AgentEvent::PromptTaken`)，且內容符合某個 pending prompt 時才寫入 log。
- Core `State` 新增 `pending_prompts`：pending prompt 不進逐字稿；收到相符的 `PromptDelivered` 時連同更早的依序移入；狀態離開 `Busy` / `WaitingApproval`、結束、額度用完或被移除時全部移入；`SessionCleared` 時丟棄。快照帶有此清單，重播 log 與快照結果相同。
- ACP adapter 改為同一時間只送一個 `session/prompt`，其餘排隊到這一輪結束，修正訊息遺失。
- TUI 以與佇列相同的淡色列顯示，標記 `[等待送達]`，排在 `[排隊中]` 之前；Grid 亦同。
- Web UI 以淡色顯示並標記「等待送達」，送達後轉為一般提示詞。
- 交接摘要包含尚未送達的 prompt。

## 驗收

- Core、daemon `send_prompt` (忙碌與閒置)、adapter、TUI 畫面與 Web 的單元測試。
- `docs/TUI-GUIDE*`、`docs/DESIGN.md`、`CHANGELOG.md`、i18n。
- `make pre-commit` 與 `ertangle check` 通過。

## Review follow-up

v1.12.0..HEAD 審查後的修正：

- ACP：排隊的 prompt 之間不再回報 `Idle` (daemon 原本會在下一則開始時跑一輪結束的工作)；每則送出 `session/prompt` 時回報 `PromptTaken`，pending 列不再依賴 `Idle`。中斷或用量上限會丟棄等待中的 prompt，`Idle` (或 `Limited`) 之後留一則「N 則未送出」的說明；它們的 pending 列在 `Idle` 時移入逐字稿，說明緊接在後。
- Claude：`/compact` 的 `<local-command-stdout>` 在 `--replay-user-messages` 下也帶 `isReplay: true` (Claude Code 2.1.346 實測；`/cost`、`/context` 的輸出是 assistant 訊息，不受影響)，改為先判斷指令輸出再判斷回放。
- `PendingPrompt::matches`：全文 (去頭尾空白) 相同，或回顯中有一整行等於第一行；不再接受較長一行中的子字串。Web 端相同。
- `send_prompt`：送出失敗時先以 `PromptDelivered` 移入逐字稿，再加一則未送出的說明。只有 `Busy` / `WaitingApproval` 時才標為 pending；`Starting`、`Failed`、剛喚醒的 session 沒有進行中的一輪可等，直接顯示。
- TUI 已看過的失敗清單超過上限時，優先保留仍存在的 session id。
