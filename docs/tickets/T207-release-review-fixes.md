# T207: 修正 v1.14.0 發行前審查找到的問題

Status: done

Priority: P1 / Scope: core, daemon, adapter, tui, web / Depends on: T203, T204, T205, T206

在分支 `release/v1.14.0` 上修正。每個誤判案例都要有測試。全部完成後重新產生 CHANGELOG (`make release-bump VERSION=1.14.0`)，並再審查一次修正的部分。

## 高

- [x] **C1** `$(…)` 內 heredoc 或註解的撇號會藏住後面的指令；body 裡的文字也不該被當成指令。`risk.rs` 的 `skip_parenthesized` 完成。
- [x] **C2** Codex 改檔沒有原因時，`A` 會涵蓋之後所有改檔。做法：
  - Codex adapter 記下 `item/started` 的 `fileChange` (`item.id`、`changes`)，核准請求以 `itemId` 找到檔案；舊版 `applyPatchApproval` 讀 `fileChanges`。
  - `detail` 改成 JSON `{"paths": […], "reason", "diff"}`；`policy.rs` 的 `Request::Path` 改成支援多個路徑 (風險、grant key、`view_request`)，Web 的 `viewRequest` 同步。
  - 不知道檔案時設 `once_only`，`Permissions` 類請求也一樣；`remember_approval` 遇到 `once_only` 不記住。`request_approval` 對 `once_only` 也要算 `risks`。
- [x] **C3** 沒有採用請求自己的執行目錄。`policy.rs` 的 `Request` 讀出 JSON 的 `cwd` / `Cwd` / `workdir` / `working_directory`，以 `RiskContext.run_in` 套用，並放進 grant key；Codex 的指令請求改以 JSON 送出。

## 中

- [x] **C4** 無害的刪除被永久禁止：`~/scratch-*`、`find ~ -name '*.pyc' -delete`、`/dev/shm/x`，以及專案在 `/app` 時。程式完成。`find . -delete` (沒有篩選條件) 改為詢問。
- [x] **C5** 子 shell、`$(…)` 與 `sh -c` 裡的 `cd` 影響到外層。改用 `Scope::Open` / `Close`，完成。
- [x] **C6** 強制 push 的 `A` 沒有區分 repo。專案以外的目錄會在目標加上 ` @ <目錄>`，`--git-dir` 視為不明確。完成。
- [x] **C7** TUI 同時有提問與核准時，按鍵會回答沒顯示的核准。做法：優先顯示核准區塊 (拿掉 `selected_question_banner`)；`respond_permission` 只回答 `app.approval.req`，尚未顯示過的不回答。
- [x] **C8** `policy.toml` 有錯或讀不到時，重啟後改用預設規則。做法：`read_rules` 只把 `NotFound` 當成沒有檔案；成功讀取時在 state 目錄存一份上次有效的規則，啟動時使用；沒有上次的規則時，一律改為詢問。專案的規則檔有錯時也改為詢問。
- [x] **A1** Codex 改檔的提示沒有列出檔案 (與 C2 一起做)。
- [x] **A2** 父 session 在另一台主機時，收不到 `SESSION_STOPPED` 與 `APPROVAL_WAITING`。`limits.rs` 的 `report_stopped_at_limit` 與 `permission.rs` 的 `report_waiting_approval` 只看 `s.parent`；改成也支援 `remote_parent` (`xhost.rs` 的 `reply_route(Some(sid), &Target::Direct("parent"))` 取得路由，再用 `send_cross`)。

## 低

- [x] **A3** 隱藏字元補上 U+061C、U+00AD、U+115F、U+1160、U+180E、U+2028、U+2029、U+3164、U+FFA0、U+E0000–E007F (`approval.rs` 與 Web)。
- [x] **A4** Web 的上限欄位輸入 `0` 沒有反應。
- [x] **C9** `rm -rf /tmp/build-*` 不該詢問。程式完成。

## 規範

- [x] `handlers/session.rs` 兩處 `budget_warned.lock()` 改用 `lock_set`。
- [x] `help.rs`：`:budget` 說明 (token、session 參數、不帶參數開選單) 與 `⊘` 標記。
- [x] `menu.rs` 的 `{label}：{}` 改用 `tr!()`。
- [x] README 中英文補上建議審查；`docs/VERIFICATION.md` 補上 T203、T204、T206 的實測。
- [x] 核准逾時改成可注入並補測試；Web `viewRequest` / `approvalHtml` 補測試；`slow_receiver_does_not_restart_the_transfer` 不要真的等到逾時。
- [x] `docs/CONFIG*` 與 `docs/DESIGN.md` 隨行為更新；票一覽加上 T207。

## 再次審查找到的問題

- [x] `${…}` 內的 `#` 與引號、`$'…'` 的跳脫引號不再藏住後面的指令。
- [x] 以條件刪除家目錄中的檔案時每次都詢問；`! -name x` 這類反向條件與 `rm -rf !(x)` 視為刪除全部。
- [x] `xargs -I{}` 的 `{}` 是不明的目標；有任何目標不明確時，`A` 完全不記住。
- [x] `once_only` 的請求不採用先前的 `A`；Codex 的網路存取與終端機輸入類請求也設為 `once_only`。MCP 工具以完整的請求記住。
- [x] `allow` 規則以 session 的目錄判斷，不隨請求的目錄改變。
- [x] `policy.toml` 不認得的設定名稱視為錯誤。
- [x] 寫入磁碟裝置也涵蓋變數、重新導向與 `tee`；對映像檔執行 `mkfs`、只列出資訊的 `wipefs` 不再禁止。
- [x] `popd`、`then` / `do` 後的變數設定、`find -L`，以及 `/usr/src` 下的專案。
- [x] `for` 迴圈讀取 SSH 金鑰時照樣詢問；`${…}` 內的 `$'\''` 不會誤判為沒有結束。
- [x] 雙引號、`${…}` 或括號沒有結束，或巢狀過深時，視為無法判斷 (`RiskKind::Unclear`) 並詢問，避免解析錯誤時直接放行；解析量有上限，不會卡住或用盡堆疊。
- [x] 讀取磁碟裝置 (`< /dev/sdb`) 不再禁止；`find` 的 `-prune`、`-o` 與反向群組依實際會刪除的範圍判斷。

## 驗收

- 新增的行為都有單元測試；Web 的 `viewRequest` 以 node 執行，與 core 的 `view_request` 逐項比對。
- `make pre-commit` 與 `ertangle check` 通過。
- 以隔離的 daemon 與真實的 Codex 實測，結果記錄在 `docs/VERIFICATION.md`。
