# T152: 跨主機訊息轉送與 ask (含速率限制與迴圈偵測)

Priority: P2 / Depends on: T151

Status: ready-for-agent

設計見 [cross-host-collaboration.md](../research/cross-host-collaboration.md)。

## 範圍

- 發送方 daemon 以既有 `--remote` + token 通道，把訊息投遞到遠端 daemon 的收件匣。
- 遠端來源訊息不得觸發 `ertangle_spawn` 或核准權限。
- 跨主機 `ertangle_ask` 沿用 60 秒預設逾時；斷線立即回傳 `timed_out` 並註明原因。
- 離線立即失敗，不排隊。跨主機速率限制與迴圈偵測。
- 任務以 `task@host` 引用，不共用資料。

## 驗收

- 兩個 daemon 的整合測試：投遞、離線失敗、白名單拒絕、迴圈偵測。
- `make pre-commit` 通過。
