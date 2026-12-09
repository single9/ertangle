# T151: 跨主機專案對應表、project@host:target 定址與接收白名單

Priority: P2 / Depends on: T149

Status: ready-for-agent

設計見 [cross-host-collaboration.md](../research/cross-host-collaboration.md)。

## 範圍

- 設定檔新增專案對應表 (本地專案 → 各主機路徑) 與接收端專案白名單 (預設拒絕)。
- 解析 `project@host:target`，僅接受已登記主機；未知主機回報錯誤。
- 以 root commit 雜湊提示「可能是同一專案」，不自動套用。
- 不改現有單一 daemon 的路由行為。

## 驗收

- 對應表與白名單的解析、錯誤路徑皆有單元測試。
- 未登記主機、未開放專案一律拒絕。
- `make pre-commit` 通過。
