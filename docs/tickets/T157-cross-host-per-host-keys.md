# T157: 跨主機每台主機獨立金鑰與撤銷

Priority: P2 / Depends on: T152b

Status: ready-for-agent

設計見 [cross-host-collaboration.md](../research/cross-host-collaboration.md)。

## 範圍

- 每個 `[remotes]` 條目可有獨立 token (或金鑰)；接收端可個別撤銷某台主機而不影響其他主機。
- 接收端以 token 對應到來源主機，並與 `origin_host` 比對，不符即拒絕 (防冒名)。
- 向後相容：未設定時沿用共享 token。

## 驗收

- 撤銷後該主機被拒絕、其他主機不受影響；冒名 `origin_host` 被拒絕的測試。
- `make pre-commit` 通過。
