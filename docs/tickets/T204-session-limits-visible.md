# T204: 達到用量上限時看得到、有人知道、能接續

Status: done

Priority: P1 / Scope: core, protocol, daemon, cli, tui, web / Depends on: T203

## 問題

不回報美元成本的 agent (例如 antigravity) 的 worker 有內建 token 上限。達到上限時 daemon 中斷回合，session 只變成閒置，任務仍是 `doing`，建立任務的 coordinator 與使用者都不知道。提示的 `ertangle budget <金額>` 對 token 上限無效，設定也只寫在文件中，TUI 看不到。

## 第一步 (已完成)

- `limits.rs`：達到上限時任務轉為 `blocked`，通知建立者 (沒有任務時以 `SESSION_STOPPED` 通知父 session)，附上用量與未提交檔案數。
- 80% 時以 `LIMIT_WARN` 請執行中的 worker 先提交；ACP 另外呼叫 `send_now`，否則要等回合結束才讀得到。
- `SessionTokenLimit`：`ertangle budget <session> --tokens 30M`、TUI `:budget 30M`、Web 面板；調高後自動接續被中斷的回合，之後的用量回報不會再次中斷。
- 用詞依上限種類顯示 (`LimitKind`)；session 以 `⊘` 與「已達 token 上限」顯示；桌面通知不再誤報「做完了」。
- Worker 內建上限由 12M 調為 30M。

## 第二步 (已完成)

- 設定面板第 3 分頁「協作 & 用量」新增「用量上限」區段 (僅限全域)，未設定時顯示目前生效的內建值，可輸入自訂值。
- `PickStage::LimitReached`：對已達上限的 session 按 `Enter` / `i` 或執行不帶參數的 `:budget` 時開啟，可調高並繼續 (2 倍)、不限制、交接、結束；整棵樹的上限改為開啟設定面板。
- 達到上限時狀態列與輸入列提示按 `Enter` 處理；`ertangle sessions` 顯示 `limit`。
- 調高 `tree_usd` 後，session 在下一則提示詞時解除停止狀態 (原本會一直卡住)。
- 以隔離的 daemon 與真實的 antigravity worker 實測：80% 提醒、達到上限停止、選單調高後自動接續。
