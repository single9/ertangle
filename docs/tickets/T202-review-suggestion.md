# T202: Worker 回報完成時依 diff 大小或路徑附帶建議審查提示

Status: done

Priority: P2 / Scope: daemon, tui / Depends on: -

## 問題

當自動審查未觸發時 (例如 `[review] mode = "off"`，或 `mode = "on_review"` 下 worker 直接將任務標為 `done`)，worker 完成大量修改或觸及關鍵路徑後直接回報 `TASK_DONE`，coordinator 往往直接合併而未先詢問使用者是否需要審查。

## 決定

在 `[review.suggest]` 新增獨立於 `[review] mode` 的門檻設定 (`min_lines` 與 `paths`)，僅在透過 `ertangle_task_update` 回報 `done` 且符合條件時，於 `TASK_DONE` 訊息末行附帶 `REVIEW_SUGGESTED` 提示，由 coordinator 詢問使用者後再決定是否審查與合併。

## 做法

- **設定 (`config.rs`)**：在 `ReviewCfg` 下新增 `ReviewSuggestCfg` (`min_lines`、`paths`)，支援全域與專案設定逐欄覆寫 (`0` 或 `[]` 可停用全域值)，並支援 `config_set` 設定與空值刪除。
- **Diff 評估 (`review_suggest.rs`)**：對有 worktree 分支的 session，比對工作樹 (含未提交與未追蹤檔案，排除 `.ertangle`) 與主儲存庫 `HEAD` 的 merge-base。`min_lines` 排除鎖定檔與自動產生檔，`paths` 以 `glob_match` 比對所有變更檔案 (含重新命名與二進位檔)；任一條件符合即產生提示，git/diff 失敗時只記錄警告而不影響回報。
- **MCP 回報 (`mcp.rs`)**：`ertangle_task_update` 標為 `done` 且任務尚未取得 `Approve` 時，將 `REVIEW_SUGGESTED <task_id>: ...` 附在 `TASK_DONE` 回報後一併送出；`report_dedupe.rs` 仍可正常辨識去重。
- **Coordinator 引導 (`collab.rs`、`skills/ertangle-ade/SKILL.md`)**：收到 `REVIEW_SUGGESTED` 時先詢問使用者是否審查該分支，未獲回覆前不合併。
- **TUI 設定 (`settings.rs`)**：在 `:settings` 的審查群組加入 `review.suggest.min_lines` 與 `review.suggest.paths` (支援專案覆寫與自訂輸入)。

## 驗收

- `config.rs`、`review_suggest.rs`、`mcp.rs`、`report_dedupe.rs`、`settings.rs` 單元測試涵蓋各條件組合、鎖定檔、重新命名、二進位檔、已核准任務、git 失敗降級、設定分層與 TUI 編輯。
- 更新 `docs/CONFIG*`、`docs/TUI-GUIDE*`、`docs/tickets/*` 與 i18n。
- `make pre-commit` 與 `ertangle check` 通過。
