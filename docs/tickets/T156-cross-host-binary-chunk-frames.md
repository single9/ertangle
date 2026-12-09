# T156: 跨主機傳輸改用二進位區塊幀

Priority: P2 / Depends on: T153

Status: ready-for-agent

設計見 [cross-host-collaboration.md](../research/cross-host-collaboration.md)。

## 範圍

- 在 `xfer_codec.rs` 新增二進位實作，區塊以原始位元組傳送，不經 base64。保持既有換行 JSON 控制訊息不變：先送一行 JSON 標頭 (含長度與雜湊)，再送該長度的原始位元組。
- 以 `Hello` 的能力欄位協商；對端不支援時退回 JSON + base64，兩種模式可互通。
- 長度必須設上限並驗證，超過或不足一律關閉連線 (防止惡意長度)；讀取全程不得 panic。
- 續傳邏輯、上限、雜湊驗證不變。

## 驗收

- 二進位與 base64 兩種模式的傳輸、續傳、互通 (一端不支援) 測試。
- 長度過大、截斷、雜湊不符的錯誤路徑測試。
- 流量比 base64 少約 25% 的量測 (可在測試或文件中說明)。
- `make pre-commit` 通過。
