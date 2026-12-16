# T203: 中斷目前回合併立即送出等待中的提示詞

Status: done

Priority: P2 / Scope: protocol, adapter, daemon, tui, cli, web / Depends on: T201

## 問題

在 T201 之後，Agent 忙碌時按 `Enter` 送出的提示詞會以 `[等待送達]` 顯示於 `State::pending_prompts`，直到 Agent 讀取為止。當目前回合卡在耗時工具呼叫或方向已偏離時，使用者希望能直接中斷目前回合並立即送出這些等待中的提示詞，而不必按 `x` 放棄等待中的提示詞再重新輸入。

## 實測調查 (真實 CLI 行為)

### Claude Code (`2.1.347`)

以與 adapter 相同的參數 (`-p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --model haiku --dangerously-skip-permissions`) 實測：

1. 第一輪執行 `Bash` (`sleep 30`) 期間寫入第二則 `user` 訊息到 stdin，接著送出 `control_request` (`subtype: "interrupt"`)。
2. Claude 回傳 `control_response` (`success`, `still_queued: []`)，中斷第一輪並產生 `result` (`subtype: "error_during_execution"`, `is_error: true`)。
3. 約 0.8 秒後，Claude 自動讀取緩衝於 stdin 的第二則 `user` 訊息，回放 `isReplay: true` 並執行新回合，最後回傳 `result` (`subtype: "success"`)。
4. 兩則以上的未讀訊息會合併成一則回放 (以換行相接)，只產生一個回合；本機指令 (`/context`、`/cost`、`/compact`) 不會回放，只有自己的 `result`。因此不能以「回放次數」計算未讀則數，否則 `Idle` 會永遠被抑制。
5. **結論**：Claude 在中斷後會自行處理 stdin 中尚未讀取的訊息，因此 `send_now` 只需送出 `interrupt` 而不重送 (重送會重複)；同時需於中斷的 `result` 抑制 `Idle` 直到未讀訊息全數回放並完成，並在 `UserLine::Taken` 時維持 `Busy`。
6. **附帶發現 (`x` / Cancel)**：目前 `docs/TUI-GUIDE*` 記載中斷後尚未讀取的提示詞不會送出，但實測顯示 Claude Code `2.1.347` 仍會在中斷後自動讀取 stdin 裡已寫入的訊息；依規格本次不變更 `x` 的行為，僅更正文件。

### Codex (`codex-cli 0.177.4`)

以 `codex app-server` 實測：

1. 第一輪執行 `sleep 15` 期間送出第二則 `turn/start`，緊接著在 `userMessage` 回顯前送出 `turn/interrupt`。
2. `turn/start` 與 `turn/interrupt` 皆成功回傳，`turn/completed` 結束第一輪後，第二則提示詞並未被執行。
3. **結論**：`codex.rs` 需追蹤尚未收到 `userMessage` 回顯的輸入，在 `send_now` 觸發 `turn/interrupt` 並收到 `turn/completed` 後，抑制 `Idle` 並透過 `turn/start` 依序重送未讀的輸入。

## 做法

- **Protocol (`ertangle-protocol`)**：新增 `Request::SendNow { session }` (於 `Cancel` 旁)，並於 `ertangle-tui/src/hosts.rs` 與 `ertangle-daemon/src/handlers/mod.rs` 同步路由。
- **Adapter (`ertangle-adapter`)**：`AgentControl` 新增 `send_now(&self) -> Result<()>` (預設回傳不支援錯誤，PTY 不會中斷)。
  - **ACP (`acp.rs`)**：抽取 `send_cancel_rpc()`，於 `send_now` 送出 `session/cancel` 但不標記 `PromptLine::cancelled`，讓 `finish()` 依序傳回 `AfterTurn::Next` 且中間不發出 `Idle` 與 `Dropped`。若之後再按 `x` (`cancel`)，則 `cancelled` 仍會生效並丟棄等待中的提示詞。
  - **Claude (`claude.rs`)**：新增 `TurnQueueState` 依內容追蹤未讀提示詞 (處理合併回放與不回放的指令)；沒有未讀提示詞或前一次中斷尚未結束時不再中斷。`send_now` 送出 `interrupt` 而不重送，並抑制中間 `Idle`，於 `UserLine::Taken` 維持 `Busy`；`x` (`cancel`) 可覆寫。
  - **Codex (`codex.rs`)**：新增 `PendingInputs` 追蹤未收到 `userMessage` 回顯的輸入與附件，於 `turn/completed` 時在背景執行緒依序以 `turn/start` 重送並維持 `Busy`；`x` (`cancel`) 會清空並覆寫。
- **Daemon (`handlers/session.rs`)**：新增 `handle_send_now`：PTY 回傳錯誤不中斷；無 `pending_prompts` 時僅回傳提示 (`ok_note`) 不中斷；有 `pending_prompts` 時呼叫 `ctl.send_now()`。
- **TUI (`ertangle-tui`)**：Normal 模式新增 `S` (`input.rs`，註：`settings.rs` 已有獨立視圖的 `S`/`s` 處理，Normal 模式未衝突)、`:sendnow` (`commands.rs`)、說明 (`help.rs`)，並將 `queued_prompt_lines` (`draw.rs`) 的等待標記更新為 `等待送達 · S 立即送出` (`排隊中` 不變)。
- **CLI (`src/main.rs`, `src/cmd/session.rs`)**：`ertangle prompt --now <session> "text"` (與 `--queue` 互斥)，送出後接續送出 `Request::SendNow`。
- **Web (`crates/ertangle-daemon/src/web/index.html`)**：在等待送達列旁新增「立即送出」按鈕與 `:sendnow` 指令。

## 驗收

- `ertangle-adapter` (ACP / Claude / Codex)、`ertangle-daemon` (pending / none / PTY / unknown)、`ertangle-tui` (`S` / `:sendnow` / pending tag)、CLI (`--now` 與 `--queue` 互斥) 與 Web (`index.html` 按鈕與 `:sendnow`) 單元測試通過。
- `make i18n-extract`、`locales/en.po`、`docs/TUI-GUIDE*`、`docs/CLI*`、`docs/DESIGN.md` 更新完成。
- `make pre-commit` 與 `ertangle check` 通過。

## 端對端實測

以隔離的 daemon 與真實 CLI，在 `sleep 45` 執行中送出兩則提示詞並以 `prompt --now` 立即送出：Claude (haiku，另夾一則 `/context`)、Codex、Antigravity、OpenCode 都立即中斷，每則只送一次，全部回答完才轉為 `Idle`。Codex 已回顯的第一則留在對話中，但中斷後只針對重送的第二則回覆。
