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
