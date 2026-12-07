# T130 — skill 安裝自動偵測 agent 並支援選擇目標

優先度：P2　範圍：`ertangle-daemon`、`cli`、`ertangle-tui`　相依：—

Status: ready-for-agent

## 問題

`ertangle skill install --global` 只會安裝到 `~/.claude/skills/ertangle-ade/SKILL.md`。`--global` 僅控制根目錄是否為家目錄，目標仍固定為 `claude`；使用者無法選擇其他 agent，也無法一次安裝給全部已安裝的 agent，而且缺少 OpenCode 的安裝目標。

## 證據

- `crates/ertangle-daemon/src/skill.rs:18-44`：`target_dir` 只認得 `claude`、`agents`、`codex`，`skill_path` 一律以傳入的 `base` 為根目錄。
- `src/main.rs:550-572`：`SkillCmd::Install` 的 `target` 是單一字串，預設 `claude`。
- `src/cmd/skill.rs:10-24`：`base_dir(global)` 正確切換家目錄或專案根目錄，但沒有目標選擇邏輯。
- `crates/ertangle-tui/src/commands.rs:2093-2195`：`:skill` 指令同樣只接受單一目標。

## 分析邏輯

「全域」與「目標」是兩個獨立維度：`--global` 決定安裝根目錄，`--target` 決定 agent 的 skills 目錄。原本的設計把兩者混在一起，造成 `--global` 看起來沒有全域效果。先把這兩個維度拆開，再依本機既有的 agent 設定目錄自動偵測可用目標，最後讓使用者選單一目標、多目標或全部。

## 實作方式

- `ertangle-daemon::skill`：新增 `opencode` 目標 (全域 `~/.config/opencode/skills`，專案 `.opencode/skills`)、`SKILL_TARGETS`、`detect_targets`、`skill_path_in`、`install_scoped`、`uninstall_scoped`。
- CLI：`--target` 可重複或以逗號分隔，新增 `--all`；未提供時，互動終端機顯示偵測到的目標與「全部」供選擇，非互動環境沿用單一目標或 `claude` 的舊行為。
- TUI：`:skill install [targets] [global|project]` 支援多目標與 `all`，未提供目標時開啟 picker 讓使用者選取。

## 驗收條件

- `ertangle skill install --global --all` 安裝到所有偵測到的目標，未偵測到時至少安裝到 `claude`。
- `ertangle skill install --global --target claude,opencode` 只安裝到指定目標。
- 互動終端機直接執行 `ertangle skill install` 會列出偵測到的 agent 並可選「全部」。
- TUI `:skill install` 未提供目標時顯示 picker，選取後安裝並顯示結果。
- 新增路径、偵測、選擇邏輯的單元測試；`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`make pre-commit` 通過。
