# T152b: 跨主機長連線與多工

Priority: P2 / Depends on: T152

Status: ready-for-agent

設計見 [cross-host-collaboration.md](../research/cross-host-collaboration.md)。T152 目前每則訊息各開一次連線，無法偵測 `ask` 等待期間的斷線，也不適合 T153 的大量區塊往返。

## 範圍

- 每個已登記遠端主機維持一條由 daemon 管理並復用的長連線 (連線池，每主機一條)。
- 多工：訊息、`ask` 回覆與日後的傳輸區塊走同一條連線，以請求 ID 區分。
- 心跳偵測斷線並自動重連 (指數退避)；斷線時進行中的 `ask` 立即回 `timed_out` 並註明原因，不等 60 秒逾時。
- 維持既有決定：離線立即失敗、不排隊；`xhost-relay` 連線仍只允許 `BusRelay` (不得 spawn 或核准權限)。
- 速率限制與迴圈偵測沿用 T152，不因復用連線而繞過。

## 驗收

- 同一主機連續多則訊息只建立一次連線與驗證。
- 斷線時進行中的 `ask` 立即失敗；重連後可繼續傳訊。
- 心跳逾時、重連退避、請求 ID 錯配的測試。
- `make pre-commit` 通過。
