# T153: 跨主機可續傳的 git bundle 傳輸

Priority: P2 / Depends on: T152

Status: ready-for-agent

設計見 [cross-host-collaboration.md](../research/cross-host-collaboration.md)。

## 範圍

- 1 MiB 分塊、序號與雜湊、傳輸 ID、整體內容雜湊驗證。
- 單一傳輸上限 500 MB、接收端暫存 2 GB (可設定)；開始前檢查，續傳不重算。
- 暫存 24 小時無進展清除；發送端指數退避自動重試，之後轉手動接續。
- 以 `git bundle` 為主，自動打包缺少的 commit；找不到共同祖先就拒絕；只傳已提交內容。
- 完成與失敗各發一則狀態訊息，進度顯示於 TUI。
- 跨主機 spawn/merge 預設關閉，另票處理。

## 驗收

- 中斷後續傳、雜湊不符、超過上限、無共同祖先的測試。
- `make pre-commit` 通過。
