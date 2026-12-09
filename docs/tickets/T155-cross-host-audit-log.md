# T155: 跨主機稽核紀錄

Priority: P2 / Depends on: T152, T153

Status: ready-for-agent

設計見 [cross-host-collaboration.md](../research/cross-host-collaboration.md)。

## 範圍

- 每則跨主機訊息、傳輸 (開始、續傳、完成、失敗)、被拒絕的請求 (白名單、速率、迴圈) 都寫進既有事件日誌，欄位含來源主機、專案、目標、結果與原因。
- 內容本身 (訊息本文、bundle) 不入日誌，只記大小與雜湊；秘密一律遮罩。
- `ertangle` CLI 可依主機或專案查詢最近的跨主機事件 (沿用既有 replay/事件查詢介面)。

## 驗收

- 投遞、拒絕、傳輸成功與失敗各有事件，且不含本文。
- `make pre-commit` 通過。
