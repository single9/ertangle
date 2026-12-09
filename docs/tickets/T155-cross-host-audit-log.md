# T155: 跨主機稽核紀錄

Priority: P2 / Depends on: T152, T153

Status: done

設計見 [cross-host-collaboration.md](../research/cross-host-collaboration.md)。

## 範圍

- 每則跨主機訊息的送出與接收、每次傳輸 (開始、接續、完成、失敗)、每個被拒絕的請求 (白名單、速率限制、迴圈、轉送連線限制) 都寫入既有 event log (`Event::XHostAudit`)。
- 欄位：操作 (`op`)、來源主機、專案、目標、結果、原因，另有大小、SHA-256 與訊息或傳輸 ID。
- 絕不記錄訊息內文或 bundle 內容，只記大小與雜湊；寫入時沿用既有的秘密遮罩。
- 查詢：`ertangle replay --xhost [--host <name>] [--project <name>]`，沿用既有重播介面，不新增儲存。

## 驗收

- 送達、各種拒絕、傳輸成功與失敗各只發出一筆事件的測試；內文不出現在紀錄中。
- `make pre-commit` 通過。
