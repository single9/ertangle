# T183: 跨主機 (xhost) 子系統收斂盤點

Status: done

Priority: P2 / Scope: 僅文件，本票不改程式碼 / Depends on: —

## 問題

跨主機功能累積了約 30 張票，同一件事常有兩到三條路徑。重構前先盤點各機制，由使用者決定要保留哪些情境，再決定刪什麼。

### 規模 (含測試的行數)

| 範圍 | 行數 |
|------|------|
| `crates/ertangle-daemon/src/xhost*.rs` (10 檔，其中 `xhost_spawn.rs` 2644、`xhost.rs` 1369) | 7549 |
| `crates/ertangle-tui/src/{xhost,remotes,remote_tree,hosts}.rs` | 2143 |
| 周邊：`xfer.rs`、`xfer_codec.rs`、`noise.rs`、`web_devices.rs`、`scratch.rs` | 3076 |

設定鍵：`[cross_host]` 20 個、`[cross_host.peers.<host>]` 10 個、`[remotes.<name>]` 9 個，另有 `[remote].require_encryption` 與 `[web].accept_master_token`。

以下各表的行數為約略值。

## 1. 機制盤點

### 1.1 認證

| 機制 | 用途與來源 | 重疊 | 規模與設定 | 拿掉會壞什麼；遷移成本 |
|------|-----------|------|-----------|----------------------|
| 共享 token (`Noise_NNpsk0`) | `remote.token`，TUI 與跨主機轉送的原始認證 (T05、T28)，T163 起加密 | per-host token、配對金鑰 | `noise.rs` 784 + `xhost_noise.rs` 264 (兩種 pattern 共用)；`[remotes].token` / `token_file` / `token_env` | 手動 `:remotes <name> <addr> <token>` 與無人值守部署失效；使用者需改走配對 |
| per-host token (`NNpsk0`，未釘選金鑰) | 每台主機獨立金鑰與撤銷 (T157)；預設僅能轉送 | 配對金鑰 (配對後 token 即 IKpsk2 的 PSK，且不得單獨用於 `NNpsk0`) | `peers.token*`、`revoked` | 只影響手寫 `[cross_host.peers]` 的人；低成本 |
| 配對靜態金鑰 (`Noise_IKpsk2`) | 配對後釘選公鑰 (T163)，主機身分即金鑰 (T179) | 取代上面兩者的主機對主機用途 | `noise_static.key`、`public_key` | 建議的保留對象 |
| 明文 fallback | 連 T163 之前的 daemon | 加密路徑 | `[remote].require_encryption` (預設 `true`)、`client.rs` `dial` | 無法連舊版 daemon；僅需升級對端 |
| Web / QR 裝置配對 | 手機與瀏覽器的一次性連結與裝置 token (T176) | 與主機配對是兩套紀錄；master token 仍可用 | `web_devices.rs` 448；`[web].accept_master_token` | 手機 / 瀏覽器只能退回 master token。屬 Web 功能，建議不納入本次收斂，僅預設關閉 master token |

### 1.2 配對

| 機制 | 用途與來源 | 重疊 | 規模與設定 | 拿掉會壞什麼；遷移成本 |
|------|-----------|------|-----------|----------------------|
| 舊配對碼轉送流程 (`PairState`、`submit_pairing`、`XHostPairRelay`) | 在**已認證**連線上輸入 6 位數碼，只寫入 `trusted` (T161) | SPAKE2 配對 | `xhost_spawn.rs` 約 400 行 (含 `auto_pair_after_not_paired`) | **仍在使用**：只持共享 token 的主機 spawn 時收到 `not_paired`，會自動走此流程。拿掉後須改為一律先做 SPAKE2 配對；舊版對端無法配對 |
| SPAKE2 配對 | 免複製 token，交換金鑰與 token (T162、T163) | 同上 | `xhost_pake.rs` 925；`allow_unauthenticated_pairing` | 建議的保留對象 |
| 單向配對 (相容分支) | 對端太舊或發起方沒有 listener 時只配一個方向 (T162) | 對稱配對 | `xhost_pake.rs` 的 `symmetric` 分支 | 舊版對端只能重新升級後配對 |
| 對稱配對 | 配一次兩邊互通 (T179)；無 listener 時改記 `via = "reverse"` (T181) | — | 同上 | 保留 |
| 僅轉送 vs 完整控制 | 配對後的權限等級 (T157、T164) | spawn 同意詢問、`allow_spawn` | `pair_full_control` (預設 `true`)、`peers.full_control` | 拿掉「僅轉送」後，現有 `full_control = false` 的主機須決定升級或撤銷 (不可默默升級) |

### 1.3 主機紀錄

| 機制 | 用途與來源 | 重疊 | 規模與設定 | 拿掉會壞什麼；遷移成本 |
|------|-----------|------|-----------|----------------------|
| `[remotes.<name>]` (連出) | 位址、token、`via`、釘選公鑰 (T29、T143) | 與 `peers` 描述同一台主機，公鑰與 token 重複 | `remotes.rs` 763、`hosts.rs` 685、`src/cmd/remotes.rs` 204 | TUI 連線清單的基礎 |
| `[cross_host.peers.<host>]` (連入) | 權限、撤銷、配對時間 (T157、T165) | 同上 | `xhost_peers.rs` 691、`src/cmd/xhost.rs` 335 | 授權的基礎 |
| 以金鑰比對別名、改名 | `alias_by_key`、`announced_name`、`rename_host`、`remote_name_for` (T179) | 兩份紀錄分開才需要同步 | `xhost_peers.rs` 約 150 行 | 合併紀錄後大部分可刪 |
| `trusted` 旗標與 `xhost_trusted_hosts.json` 遷移 | T161 的信任清單併入 `peers` (T165)；`xhost trust` 隱藏別名 | 配對紀錄本身即代表信任 | `migrate_trusted_hosts` | 從 T165 之前直接升級者會失去信任，須重新配對 |
| `xhost_peers_seen.json` | 保存「最後上線」時間 (T165) | 稽核紀錄 | 約 50 行 | 只影響顯示，無遷移 |

### 1.4 連線方向

| 機制 | 用途與來源 | 重疊 | 規模與設定 | 拿掉會壞什麼；遷移成本 |
|------|-----------|------|-----------|----------------------|
| 直接撥號與長連線池 | 每方向一條持久連線 (T152b) | 反向通道 | `xhost_pool.rs` 883、`xhost_mux.rs` 69 | 核心，保留 |
| 反向通道與 link keeper | 沒有 listener 的筆電也能收回覆 (T181) | 雙方都有 listener 時是第二條路徑；選路有三層 | `xhost_reverse.rs` 349；`[remotes].via` | 只撥出的筆電收不到 `TASK_DONE` 與 ask 回覆 |
| TUI 走反向通道 (T182，**未實作**) | 從 B 觀看無 listener 的 A | TUI 直接連線 | 0 | 不做就少一套 client 串流多工；建議依情境 S5 決定 |

### 1.5 權限與同意

| 機制 | 用途與來源 | 重疊 | 規模與設定 | 拿掉會壞什麼；遷移成本 |
|------|-----------|------|-----------|----------------------|
| `trusted` 檢查 | 未配對來源的 spawn 直接拒絕 (T161) | `full_control`、撤銷 | `is_host_trusted` | 併入「已配對」即可 |
| `full_control` | 略過 `allow_spawn`、白名單與同意詢問；可用 TUI 操控 (T164) | 下列三項 | `peers.full_control` | 見 1.2 |
| `allow_spawn` + `allow_projects` | 限制受限主機能 spawn / 定址的範圍 (T151、T154) | 同意詢問 (同意會寫回這兩項) | `reception_policy`、`persist_spawn_consent` | 沒有受限主機時兩者皆無作用；舊設定可忽略 |
| spawn 同意詢問 | 受限主機超出白名單時即問即答 (T161) | 同上 | `xhost_spawn.rs` 約 150 行 | 受限主機只能靠手寫白名單 |
| `allow_scratch` | scratch 免詢問 (T180)；完整控制主機本來就不問 | 同上 | `allow_scratch` | 受限主機每次都問 |
| `max_spawn_permission` + `sanitize_peer_spawn` | 遠端 spawn 權限上限 (永不 `bypass`)、清掉 `args` 與 `inherit_from` (T154、T180) | 無 | `max_spawn_permission` (預設 `auto`) | **安全底線，保留**。設定鍵可考慮固定為 `auto` |
| 流量限制與迴圈偵測 | 每主機每分鐘上限、hop 上限 (T152) | 無 | `rate_limit_per_min`、`max_hops` | 保留邏輯，設定鍵可改常數 |

### 1.6 專案解析與傳輸

| 機制 | 用途與來源 | 重疊 | 規模與設定 | 拿掉會壞什麼；遷移成本 |
|------|-----------|------|-----------|----------------------|
| `project_map` | 發送端手填對方路徑 (T151) | 同名比對 | `project_map`；`State::project_map` 也供 TUI 合併邏輯專案 (T158) | 兩端目錄名稱不同的專案無法對應，TUI 分組會分開 |
| 同名比對 | 沒有對應時由接收端比對名稱 (T160) | `project_map`；受限、完整控制、spawn 三條解析函式行為不同 | `resolve_receive_project`、`resolve_full_control_project`、`resolve_spawn_project` | 建議的保留對象，三者應合一 |
| 相似名稱詢問 | 沒有完全同名時請接收端挑選 (T161、T179) | 同名比對 | `ask_project_choice` | 打錯或簡寫名稱直接失敗；低成本 |
| clone 詢問 | 缺專案時用發送端 `origin` URL clone (T179) | scratch、手動 clone | `xhost_clone.rs` 216；`clone_dir` | 對方沒有專案時須手動 clone；低成本 |
| scratch | 不需專案的拋棄式工作目錄 (T180) | clone (但用途不同：不碰程式碼) | `scratch.rs` 419；`allow_scratch` 與 `scratch_max_sessions` / `_max_mb` / `_ttl_hours` | 借用遠端模型的情境消失。本機 spawn 也使用它 |
| bundle 傳輸與遠端 diff / merge | 續傳、二進位幀、遠端 branch 取回 (T153、T154、T156) | JSON fallback 供舊版 | `xfer*.rs` 1425；`max_transfer_bytes`、`staging_cap_bytes`、`staging_dir`、`staging_ttl_hours`、`xfer_retry_attempts` | 傳輸本體必要；5 個調校鍵與 JSON fallback 可移除 |
| 稽核紀錄 | `replay --xhost` (T155) | 無 | — | 保留 |

### 1.7 TUI

| 機制 | 用途與來源 | 重疊 | 規模與設定 | 拿掉會壞什麼；遷移成本 |
|------|-----------|------|-----------|----------------------|
| Scope 模式 | 專案優先，遠端 session 以 `@host` 標示 (T149、T158) | HostTree | `draw.rs`、`app.rs` | 建議的保留對象 |
| HostTree 模式 | `Host -> Project -> Session` 拓撲 (T142、T158) | Scope + 主機篩選 (`H`) | `SidebarMode::HostTree` 分支散在 `app.rs`、`draw.rs`、`mouse.rs`、`menu.rs` | 失去拓撲視圖與每主機 Ended 摺疊；無設定遷移 |
| 遠端 worker 巢狀顯示 | 列在發起它的 session 下 (T179 之後) | `remote_parent` 的 `@host` 標籤 | `remote_tree.rs` 223 | 退回平面列表 |
| `remote_parent` 路由與顯示 | worker 回報給遠端發起者；另一端永遠列出在此 spawn 的 session | — | `xhost.rs` `remote_parent_route`、`xhost_workers.rs` 139 | **回報路徑，保留** |
| `:remotes` 面板、`:xhost` 指令、設定頁 | 同一批狀態的三個入口 (T143、T161、T165) | CLI `xhost` / `remotes`、Web | `remotes.rs`、`xhost.rs` 472 | `:xhost` 可併入 `:remotes` |

## 2. 情境與所需機制

| 代號 | 情境 | 必要 | 不需要 |
|------|------|------|--------|
| S1 | 只有自己的多台機器，互相 spawn 與傳訊 | SPAKE2 配對、`IKpsk2`、同名比對、bundle 傳輸 | per-host token、僅轉送、同意詢問、白名單 |
| S2 | 手機 / 瀏覽器看狀態與核准 | Web 裝置配對 | master token 進 URL |
| S3 | 一台 TUI 看多台主機 | `[remotes]`、`:remotes`、一種側欄模式 | 兩種側欄模式 |
| S4 | 與他人共用主機，或讓不完全信任的主機接入 | 僅轉送、白名單、同意詢問、撤銷、稽核 | 預設完整控制 |
| S5 | 沒有 listener 的筆電 (只能撥出) | 反向通道、link keeper；若要從他機觀看再加 T182 | — |
| S6 | 兩端沒有共同專案，或只想借用遠端模型 | scratch；視需要加 clone 詢問 | `project_map` |
| S7 | 無人值守 / 腳本化部署 (沒人能讀配對碼) | 共享 token 或手寫 per-host token | 配對 |
| S8 | 新舊版 daemon 混用 | 明文 fallback、單向配對、JSON 傳輸、舊接收端錯誤提示 | — |

## 3. 建議目標模型 (每列一種做法)

| 面向 | 建議 |
|------|------|
| 認證 | 主機對主機只用配對金鑰 (`IKpsk2`)；共享 token 只留給 TUI / Web client |
| 配對 | 只有 SPAKE2 對稱配對 |
| 主機紀錄 | 一台主機一筆，以公鑰為身分，同時描述連出與連入 |
| 連線 | 一條持久連線雙向使用；有位址就撥號，沒有就等對方撥入 |
| 權限 | 已配對即完整控制；撤銷是唯一開關；永不 `bypass` |
| 專案 | 同名比對；對不上就詢問接收端；scratch 另計 |
| TUI | Scope 模式加主機篩選；`:remotes` 是唯一管理入口 |
| 設定 | 調校數值改為常數 |

### 需要取捨之處

**權限模型**

- A (建議)：只有完整控制。刪除 `full_control`、`pair_full_control`、`allow_spawn`、`allow_projects`、`allow_scratch`、同意詢問。前提是不需要 S4。
- B：兩級。「完整控制」與「受限 (每次詢問)」，刪除白名單與 `allow_spawn`，同意不再寫回設定。S4 可用，程式碼少刪約一半。
- C：維持現狀，只合併三條專案解析路徑。

**專案對應**

- A (建議)：同名比對加詢問，刪除 `project_map`。兩端須用相同目錄名稱，或每次在詢問中挑選。
- B：保留 `project_map` 作為唯一的覆寫手段，但改由詢問結果自動寫入。目錄名稱常不一致時選這個。

**共享 token 的主機對主機用途**

- A (建議)：移除，一律配對。
- B：保留給 S7，但固定為僅能轉送訊息，不可 spawn。

**clone 詢問**：不常用就刪 (約 220 行以上)，缺專案時回報錯誤並建議 scratch 或手動 clone。

### 分階段移除順序

| 階段 | 內容 | 相容性與遷移 |
|------|------|--------------|
| 0 (不影響行為或僅 UI) | 傳輸與限流調校鍵改常數；移除 HostTree (若同意)；`:xhost` 併入 `:remotes` | 設定結構未啟用 `deny_unknown_fields`，舊鍵載入時會被忽略；在 `CHANGELOG.md` 註明 |
| 1 (移除舊版相容) | 舊配對碼流程、`trusted` 與信任清單遷移、單向配對、明文 fallback、JSON 傳輸 fallback | 不再支援舊版 daemon；兩端須同時升級 |
| 2 (收斂行為) | 權限模型、三條專案解析合一、`project_map` | 受限主機須明確處理 (重新配對或撤銷)，不可默默提升權限 |
| 3 (資料模型) | `[remotes]` 與 `[cross_host.peers]` 合併；刪除別名同步程式碼 | 需一次性設定遷移，寫入前備份 `config.toml`；wire protocol 可不變 |

階段 0 與 1 可獨立進行；階段 3 排最後，避免替即將刪除的欄位寫遷移。

## 4. 請使用者決定

1. S1–S8 中哪些情境**必須**繼續支援？(建議：S1、S2、S3、S5、S6)
2. 是否會讓別人的機器或共用主機接入 (S4)？這決定權限模型選 A 或 B。
3. 是否有無法互動配對的部署 (S7)？
4. 所有主機能否一起升級 (放棄 S8)？
5. 同一專案在各主機的目錄名稱是否一致？是否真的在用 `project_map`？
6. 側欄的 HostTree 模式是否還在使用？
7. clone 詢問與 scratch 是否都用得到？
8. T182 (從他機觀看無 listener 的主機) 要做、延後或關閉？

## 5. 決策 (2026-12-12)

跨主機功能從未發布 (`v1.11.1` 不含 `xhost*.rs`)，因此不做舊版相容、不寫遷移程式碼，收斂完成前不發布。

| 面向 | 決策 |
|------|------|
| 情境 | 保留 S1、S2 (Web 不納入本次收斂)、S3、S5、S6；不支援 S4、S7、S8 |
| 認證 | 主機對主機只用配對金鑰 (`IKpsk2`)；共享 token 只給 TUI / Web client；移除 per-host token 的主機用途 |
| 配對 | 只留 SPAKE2 對稱配對；移除舊配對碼流程、單向配對、明文 fallback、`trusted` 與其遷移 |
| 主機紀錄 | 合併為 `[hosts.<名稱>]`：`public_key`、`token_file`、`addr` (可省略，代表只能透過反向通道)、`enabled`、`paired_at`；撤銷即刪除紀錄；不寫設定遷移，測試機重新配對 |
| 權限 | 配對即完整控制；移除 `full_control`、`pair_full_control`、`allow_spawn`、`allow_projects`、`allow_scratch` 與同意詢問；遠端 spawn 權限上限固定為 `auto` (常數)，仍清除 `args` 與 `inherit_from` |
| 接收端 | 遠端 spawn 只發 TUI 通知並寫稽核紀錄，不詢問 |
| 連線 | 維持 T181：有位址就撥號並優先使用自己的連線，否則走反向通道；不做去重 |
| 專案 | 同名比對；無同名時有相似候選就詢問接收端，沒有就回報錯誤並建議 `scratch@host`；三條解析函式合一；移除 `project_map` 與 clone 詢問；保留 scratch |
| 設定 | 傳輸與限流調校鍵改為常數；scratch 上限保留為設定 |
| 介面 | 側欄只留 Scope 模式加主機篩選 (移除 HostTree)；CLI `xhost` / `remotes` 合併為 `hosts`，TUI `:xhost` 併入 `:hosts` |
| 文件 | T185 完成後依新模型整段重寫 `docs/DESIGN.md` 跨主機章節與 `docs/CONFIG*`、`docs/CLI*` 對應段落 |
| async | 收斂完成後、T182 之前，先做網路層 async 雛型 (T188)，量測記憶體與執行檔大小並試寫多工 stream，再決定是否全面改寫網路層；daemon 核心維持同步 |

執行順序：T184 與 T187 平行 → T185 → T186 → T188 → T182。
