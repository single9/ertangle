# T154: 跨主機 spawn 與 merge

Priority: P2 / Depends on: T153

Status: ready-for-agent

設計見 [cross-host-collaboration.md](../research/cross-host-collaboration.md)。

## 範圍

- A 主機的 coordinator 可在 B 主機的白名單專案 spawn worker (`project@host`)，worker 的 cwd 為 B 上對應的專案路徑 (T151 對應表)。
- 預設關閉，需在接收端 (B) 的設定明確開啟；B 的使用者能在 TUI 看到來源並拒絕。
- 權限不得高於 B 端設定的上限，且遠端來源不能要求 `bypass`。
- worker 完成後，A 透過 T153 的傳輸取得 branch (`git bundle`)，再以既有的 `ertangle_diff` / `ertangle_merge` 檢視與合併。
- 只傳已提交內容；worker 須先提交。

## 驗收

- 預設關閉時 spawn 被拒絕；開啟後僅白名單專案可用。
- 權限上限、拒絕流程、取回 branch 與合併的整合測試。
- `make pre-commit` 通過。
