# 跨主機 agent 協作設計

日期：2026-12-09 / 狀態：設計定案，尚未實作 / 票：T151–T154

> **Status / follow-ups (2026-12-11)**：本文為 T151–T154 的原始設計，已實作。後續變更見 [T161](../tickets/T161-cross-host-pairing-and-spawn-consent.md) (配對碼與 spawn 同意)、[T162](../tickets/T162-cross-host-pake-pairing-replaces-token-copy.md) (PAKE 配對)、[T163](../tickets/T163-cross-host-challenge-response-auth.md) (Noise 加密)、[T164](../tickets/T164-cross-host-pairing-full-control-for-personal-use.md) (配對即完整控制) 與 [T165](../tickets/T165-cross-host-host-management.md) (主機管理)；與本文不一致時以票與 `docs/DESIGN.md` 為準。

## 背景

目前每個 daemon 各自一份 state 與訊息匯流排。`--remote` 是 TUI/CLI 連到另一個 daemon 的客戶端關係，T149 只是把多個 daemon 的 state 並排顯示。不同主機上的 agent 無法互相傳訊息。

外部做法 (Orca、MCP Agent Mail) 的資料來自專案自述，未經查證：Orca 以 SSH 把主機當連線入口；MCP Agent Mail 採用單一中央伺服器。兩者都沒有 daemon 對 daemon 的聯邦，也沒有跨主機 agent 訊息，沒有現成做法可抄。

## 已定案的決定

| 項目 | 決定 |
| --- | --- |
| 範圍 | 設計涵蓋訊息、`ask`、任務引用、跨主機 spawn/merge；實作先做訊息，再做傳輸 |
| 連線 | 發送方 daemon 當客戶端，沿用 `--remote` + token，不新增反向連線 |
| 信任 | 預設拒絕；僅白名單專案可接收；遠端訊息不能核准權限；跨主機 spawn/merge 預設關閉，需在接收端明確開啟，接收端使用者可看到來源並拒絕 |
| 專案身分 | 使用者顯式指定「專案在 B 主機對應的路徑」；root commit 雜湊只用來提示，不自動套用 (不依賴 git remote) |
| 定址 | `project@host:target`，僅限 `:remotes` 已登記的主機 |
| 離線 | 訊息立即回報失敗，不排隊；大內容傳輸可續傳 |
| 程式碼傳輸 | 由 daemon 通道直接傳 `git bundle` (無共同基底時退回 `format-patch`)；自動打包缺少的 commit，找不到共同祖先就拒絕；只傳已提交內容 |
| 續傳 | 1 MiB 區塊，每塊有序號與雜湊；以傳輸 ID 識別；整體再用內容雜湊驗證；接收端暫存 24 小時無進展即清除；發送端自動重試 (指數退避、固定次數)，之後可手動接續 |
| 上限 | 單一傳輸完整內容 500 MB；接收端暫存總容量 2 GB；皆可設定；開始前即檢查，續傳不重算 |
| 通知 | 完成與失敗各發一則狀態訊息；進度只顯示在 TUI |
| 任務板 | 各 daemon 各自一份；跨主機用 `task@host` 引用，不共用資料 |
| 跨主機 `ask` | 沿用現有逾時 (預設 60 秒)；斷線立即回傳 `timed_out` 並註明原因，不自動重試 |

## 風險

- 信任邊界：目前 token 代表「可管理整個 daemon」，daemon 對 daemon 必須另有白名單，避免一台被入侵的主機指揮其他主機的 agent。
- 無限迴圈與成本：跨主機互傳訊息會放大此風險，速率限制需隨第一階段一起上線。
- 本設計尚無原型，傳輸格式與續傳細節需在 T153 實作時驗證。

## 階段

1. T151：專案對應表、`project@host:target` 定址與白名單設定 (不改路由行為)
2. T152：訊息轉送與跨主機 `ask`，含速率限制與迴圈偵測
3. T152b：長連線與多工 (每主機一條連線、請求 ID、心跳與重連)
4. T153：可續傳的 bundle 傳輸
5. T155：稽核紀錄；T156：二進位區塊幀；T157：每台主機獨立金鑰
6. T154：跨主機 spawn 與 merge (相依 T155，首次來源需人工確認)
