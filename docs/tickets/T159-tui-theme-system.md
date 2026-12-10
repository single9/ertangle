# T159: TUI Theme 系統與使用者自訂配色

Status: ready-for-agent
Priority: P2

## 背景與目標

目前 `ertangle-tui` 有約 300 處硬編碼的 `Color::*` 散落在 13 個檔案中，視覺風格不統一，且使用者無法切換深淺主題或自訂強調色。

本票建立一套語意化的 TUI Theme 系統，將所有 TUI 元件的配色收斂到單一 `Theme` 結構，並以 **暖橘 + Zinc 單色骨架 (`amber`)** 作為新的預設主題。

## 設計規格

### 1. 內建主題 (6 組)
- `amber` (預設)：Zinc 單色深灰骨架 + 暖橘 (`#ea9a66`) 主強調色；`bg = Reset` (繼承終端機透明背景)。
- `monochrome`：純 Zinc 灰階單色；`bg = Reset`。
- `tokyo-night`：Tokyo Night 配色；`bg = Reset`。
- `catppuccin-mocha`：Catppuccin Mocha 配色；`bg = Reset`。
- `light`：淺色終端機主題，帶明確淺色背景 (`bg = #fafafa`)。
- `ansi`：標準 16 色相容主題 (無 TrueColor 終端機也能清晰使用)；`bg = Reset`。

### 2. 語意化 `Theme` Token
- **背景與骨架**：`bg`, `surface`, `border`, `border_focused`, `rule`, `underline`
- **文字層級**：`title`, `text`, `body`, `label`, `muted`, `dim`
- **強調色**：`accent` (焦點外框、active tab 底線、說明左欄按鍵、重要標籤), `accent_secondary` (次強調)
- **語意狀態**：`success`, `warn`, `error`, `info`
- **Diff 與程式碼**：`diff_add`, `diff_del`, `diff_hunk`, `code`
- **專案調色盤**：`project_palette` (陣列，供側邊欄與多專案標籤區分)

### 3. 設定檔與自訂配色 (全域限定)
- `~/.config/ertangle/config.toml`：
  - `[tui] theme = "amber"`
  - `[tui.theme_colors]`：可覆寫任意語意 token (支援 `"#rrggbb"`、`"reset"` 與標準 ANSI 色名如 `"yellow"`, `"dark_gray"`, `"light_cyan"` 等)。
- 外部主題檔：`~/.config/ertangle/themes/<name>.toml`
  - 可選填 `base = "<preset>"` 繼承某個內建主題，再覆寫任意 token 欄位 (放在頂層或 `[colors]` 皆可)。
  - 顏色解析錯誤或找不到主題檔時安全退回預設值，不 panic。

### 4. 切換介面與即時預覽
- **設定面板 (`Space ,` → 介面 → 主題)**：全域限定 (與 `language` 一致)，列出內建 6 組 + `~/.config/ertangle/themes/*.toml`，上下瀏覽子選單時即時預覽，`Enter` 寫入 `config.toml`，`Esc` 還原原本主題。
- **指令**：`:theme [name]` (不帶參數顯示目前主題與可用清單；帶名稱直接套用並寫入全域 `config.toml`；支援 Tab 自動完成)。

## 分階段實作

### Phase 1: Config + Theme Core
- `crates/ertangle-daemon/src/config.rs`：`TuiCfg` 新增 `theme: Option<String>` 與 `theme_colors: BTreeMap<String, String>`、`Config::set_tui_theme`、`Config::themes_dir()`。
- `crates/ertangle-tui/src/theme.rs`：定義 `Theme`、6 組內建 preset、顏色字串解析器、外部 `.toml` 載入器、`theme_colors` 覆寫、可用主題清單列舉與完整單元測試。

### Phase 2: 全 TUI 遷移 + 設定面板 / `:theme` 指令 + 文件
- 在 `App` 加入 `pub(crate) theme: Theme`，啟動時依全域設定載入。
- 將 `ertangle-tui` 13 個檔案的硬編碼 `Color::*` 全面改用 `app.theme` / `&Theme`。
- 在 `settings.rs` 介面分頁新增 `Item::Theme` (支援子選單即時預覽與 Esc 還原)。
- 新增 `:theme` 指令與 Tab 自動完成。
- 更新 `locales/`、`docs/CONFIG*.md`、`docs/TUI-GUIDE*.md`、`CHANGELOG.md`。

## 驗收條件
- `cargo test -p ertangle-daemon` 與 `cargo test -p ertangle-tui` 全數通過。
- `make pre-commit` (`cargo fmt`、`cargo clippy --all-targets -- -D warnings`、`make i18n-check`) 通過。
- 內建 6 組主題、inline `[tui.theme_colors]` 覆寫、外部 `~/.config/ertangle/themes/<name>.toml`、設定面板即時預覽與 `:theme` 指令皆有單元測試覆蓋。
