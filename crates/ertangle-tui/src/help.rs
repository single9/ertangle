//! Help panel: opened with `?`, `:help`, or `Space ?`; lists all keybindings and commands.

use crate::app::{App, Mode};
use crossterm::event::{KeyCode, KeyEvent};
use ertangle_core::{tr_dyn, tr_noop};

/// Help content: `(section_title, [(key, description)])`. Chinese text is marked with `tr_noop!` and translated in `help_lines`.
pub(crate) const HELP: &[(&str, &[(&str, &str)])] = &[
    (
        tr_noop!("常用"),
        &[
            (
                "Space",
                tr_noop!("選單 (s session、g git、v 檢視、m 訊息、d 系統、P 專案)"),
            ),
            (":", tr_noop!("ertangle 命令列 (輸入時會提示，Tab 自動完成子命令)")),
            ("/", tr_noop!("所選 session 的 agent 指令 (同名時送給 agent，Tab 自動完成)")),
            ("!", tr_noop!("在選取 session 的工作目錄執行 shell 命令 (!<命令>)")),
            ("n", tr_noop!("新增 agent：選 agent → model → 輸入 prompt")),
            (
                "i / Enter",
                tr_noop!("對選取的 session 輸入 prompt (也可 @peer、#channel 傳訊息)"),
            ),
            ("j / k", tr_noop!("選取下一個／上一個 session")),
            ("p", tr_noop!("開啟專案選擇器 (同 Space P)")),
            ("Ctrl-K", tr_noop!("依關鍵字跳轉到 session")),
            ("?", tr_noop!("這個說明面板")),
            ("Space ,", tr_noop!("開啟設定面板 (含 Web 版支援)")),
            ("Space w", tr_noop!("顯示 Web 版網址與 QR Code")),
            (
                "Space P",
                tr_noop!("開啟專案選擇器 (:project open，支援搜尋路徑與 Ctrl-B 瀏覽)，Space p 直接瀏覽資料夾"),
            ),
            ("q / Q", tr_noop!("離開 (保留 daemon)／關閉 daemon 並離開")),
        ],
    ),
    (
        tr_noop!("prompt 輸入"),
        &[
            (
                tr_noop!("@檔名"),
                tr_noop!("附加檔案或圖片，會在專案內模糊搜尋，↑↓ 選、Tab 採用"),
            ),
            ("Ctrl-V", tr_noop!("貼上剪貼簿圖片")),
            (
                tr_noop!("滑鼠拖曳"),
                tr_noop!("(輸入框內)選取文字，放開即複製到剪貼簿 (OSC 52)"),
            ),
            (tr_noop!("拖曳檔案"), tr_noop!("把檔案拖進終端機會自動轉成 @路徑")),
            ("Ctrl-O", tr_noop!("(spawn 時)切換目標主機 (多主機)")),
            ("Ctrl-T", tr_noop!("(spawn 時)切換是否使用獨立 git worktree")),
            ("Ctrl-R", tr_noop!("(spawn 時)切換角色 worker／coordinator／reviewer")),
            ("Shift-Tab", tr_noop!("(spawn 時)切換權限 ask／auto／bypass")),
            ("Ctrl-F", tr_noop!("(spawn 時)切換 effort，預設不指定")),
        ],
    ),
    (
        "Session",
        &[
            ("x", tr_noop!("中斷目前回合")),
            ("S", tr_noop!("中斷目前回合併立即送出等待中的提示詞")),
            ("K", tr_noop!("結束 session")),
            ("z", tr_noop!("休眠／喚醒")),
            ("w", tr_noop!("跳到下一個有提問或核准待處理的 session")),
            ("a / A / d", tr_noop!("核准：允許一次／這個 session 內的相同操作都允許／拒絕")),
            ("v", tr_noop!("展開或收合核准提示，查看完整內容")),
            ("Space s h", tr_noop!("交接給其他 agent (額度用完時)")),
            ("Space s r", tr_noop!("接續已結束的 session：同一個 agent 接回原對話")),
            ("Space s x", tr_noop!("移除已結束的 session，Space s X 全部清除")),
            (
                ":clean --force",
                tr_noop!("強制清除未合併或有變更的 worktree (會失去內容)"),
            ),
        ],
    ),
    (
        tr_noop!("檢視"),
        &[
            ("Tab", tr_noop!("從其他視圖回到 Overview")),
            ("F", tr_noop!("Flow 視圖 (再按一次返回)")),
            ("Space g w", tr_noop!("Worktrees 視圖 (同 :worktrees)")),
            ("Space v k", tr_noop!("Tasks 視圖 (同 :tasks)")),
            ("j k / Enter", tr_noop!("(Tasks 視圖)選任務／跳到負責人的 session")),
            ("g", tr_noop!("Diff 檢視 (再按一次返回)")),
            ("L", tr_noop!("切換版面：三欄 (Sessions／中央／Project)／兩欄／分頁")),
            ("V", tr_noop!("網格檢視：一次看 4 個 session (Enter 返回)")),
            ("b", tr_noop!("顯示／隱藏 Flow 與 Bus (寬螢幕停靠在右側)")),
            ("t / T", tr_noop!("原始文字／Markdown，顯示／隱藏思考")),
            ("O", tr_noop!("展開／摺疊工具呼叫 (預設摺疊)")),
            ("U", tr_noop!("展開／摺疊長訊息與 shell 輸出 (預設摺疊)")),
            ("↑ / ↓", tr_noop!("(輸入 prompt 或命令時)回顧歷史輸入")),
            ("P", tr_noop!("只看本專案／顯示全部專案 (session、Bus、任務)")),
            (", / .", tr_noop!("切換到上一個／下一個專案 (專案列，點擊亦可)")),
            (
                "Space 0-9",
                tr_noop!("切換到專案列上該編號的專案 (0 為全部)"),
            ),
            ("H", tr_noop!("(多主機)循環篩選主機")),
            ("E", tr_noop!("展開／摺疊側欄底部「已結束」群組")),
            (
                "Shift-Enter / Ctrl-J",
                tr_noop!("(輸入 prompt 時)換行，輸入框隨行數長高，貼上保留換行"),
            ),
            (
                "Alt-Enter",
                tr_noop!("(輸入 prompt 時)排隊，session 閒下來自動送出"),
            ),
            (
                "Ctrl-T",
                tr_noop!("(輸入 prompt 時)把草稿移到另一個 session，沒有草稿時移動最後一則 prompt"),
            ),
            (
                "Esc",
                tr_noop!("(輸入 prompt 時)離開並保留草稿 (session 旁顯示 ✎)，i 繼續，清空文字即捨棄"),
            ),
            ("PgUp / PgDn", tr_noop!("捲動 transcript，End 回到最新")),
            (
                "f",
                tr_noop!("搜尋逐字稿或 diff (邊打邊找)，Enter／↓ 下一個、↑ 上一個、Esc 離開"),
            ),
            (
                tr_noop!("f 的範圍"),
                tr_noop!("只找畫面上顯示的內容：摺疊的工具、隱藏的思考、超過 4000 行的舊內容找不到"),
            ),
            (
                tr_noop!("拖曳 / Y / F2"),
                tr_noop!("選取複製，複製內容 (Transcript 預設最新訊息，可用 :copy N 指定)，切換滑鼠擷取"),
            ),
        ],
    ),
    (
        tr_noop!("Diff 與 git"),
        &[
            ("j k { }", tr_noop!("移動游標／跳到上一個、下一個 hunk")),
            ("( ) / < >", tr_noop!("跳到上一個、下一個檔案 (diff --git)")),
            ("Enter / v", tr_noop!("(Diff 視圖)摺疊／展開目前游標所在的檔案")),
            (
                "X / :discard",
                tr_noop!("(Diff 視圖)退回游標所在的 hunk 或整個檔案，再按一次 X 或 :discard! 確認"),
            ),
            ("c", tr_noop!("對游標所在行寫審查註解，送回該 agent")),
            (
                "M",
                tr_noop!("合併選取 session 的 worktree，:merge --dry-run 先看，:merge --resolve 委派解衝突"),
            ),
            ("G", tr_noop!("清理已合併的 worktree")),
        ],
    ),
    (
        tr_noop!("命令 (: 開頭)"),
        &[
            (
                ":spawn",
                tr_noop!("啟動 agent，如 :spawn --role coord claude:opus 做某事，不帶參數開選擇器"),
            ),
            (
                ":playbook",
                tr_noop!("啟動多 Agent 團隊範本，如 :playbook tdd-pair 完成登入功能，不帶參數開選擇器 (Space s b)"),
            ),
            (
                ":export",
                tr_noop!("匯出目前 session 樹為 Markdown 至 .ertangle/exports/ 並複製到剪貼簿，可指定路徑"),
            ),
            (":handoff", tr_noop!("交接給另一個 agent，如 :handoff codex 補充說明")),
            (
                ":resume",
                tr_noop!("接續已結束的 session (選擇器中 Tab 切換範圍)，可接 prompt"),
            ),
            (
                ":project :scope",
                tr_noop!("切換專案範圍 (here|all)，:project open [路徑] 開啟或搜尋專案，:project browse 瀏覽資料夾 (Enter 開啟、Tab 進入)"),
            ),
            (
                ":sidebar",
                tr_noop!("切換多主機側欄模式 (scope|hosts)"),
            ),
            (
                ":theme",
                tr_noop!("不帶參數列出目前與可用主題，:theme <名稱> 切換並寫入全域設定 (支援 Tab 完成)"),
            ),
            (":rm :clean", tr_noop!("移除選取的 session／清除所有已結束的 session (含 worktree)")),
            (":copy [N]", tr_noop!("複製內容，Transcript 可指定第 N 則訊息 (預設最新)")),
            (":kill :cancel", tr_noop!("結束／中斷選取的 session")),
            (":sendnow", tr_noop!("中斷目前回合併立即送出等待中的提示詞")),
            (
                ":queue :unqueue",
                tr_noop!("排隊 prompt (查看／clear)／取消最後一則放回輸入框"),
            ),
            (
                ":move [過濾文字]",
                tr_noop!("把送錯的最後一則 prompt 移到另一個 session，由你按 Enter 送出 (Space m v)"),
            ),
            (
                ":update",
                tr_noop!("依安裝方式把本機的 ertangle 更新到最新版本，不會重啟 daemon (Space d U)"),
            ),
            (
                ":hosts",
                tr_noop!("開啟連線面板 (主機與 Web 裝置)：Tab／←→／1 2 換分頁，↑↓ 選，c 或 Enter 連線，d 中斷，r 重試，a 配對，v 停用或啟用 (Web 裝置為撤銷或解除)，n 改名，x 忘記 (按 y 確認)，R 重新整理"),
            ),
            (":quota", tr_noop!("各 agent 帳號額度與重置時間")),
            (
                ":budget",
                tr_noop!("設定用量上限：:budget [session] <金額，或 token 數如 30M>，不帶參數開啟已達上限 session 的選單"),
            ),
            (":layout", tr_noop!("切換版面，:raw、:thoughts、:bus、:grid 切換顯示")),
            (
                ":notify",
                tr_noop!("on|off 開關通知 (回合結束、等待核准、失敗、額度用完)，test 試發，方式在 config.toml [tui] notify"),
            ),
            (":find", tr_noop!("搜尋逐字稿或 diff，如 :find error (同 f)")),
            (":task :broadcast", tr_noop!("新增任務／廣播訊息")),
            (
                ":flow (F)",
                tr_noop!("流程儀表板：session 節點、新訊息數與訊息流向，j/k 選取，Enter 開逐字稿，Esc 返回"),
            ),
            (
                ":tasks :task-status",
                tr_noop!("任務視圖／改選取任務的狀態 (todo doing blocked review done)"),
            ),
        ],
    ),
    (
        tr_noop!("畫面上的標記"),
        &[
            ("ctx 4%", tr_noop!("該 session 的 context 用量，≥80% 黃、≥92% 紅")),
            (
                "$1.20/$5",
                tr_noop!("該 session 的成本與上限，達警告門檻黃、超過上限紅"),
            ),
            ("claude:5h 41%", tr_noop!("帳號額度最吃緊的視窗，≥70% 黃、≥90% 紅")),
            (
                "perm bypass",
                tr_noop!("權限不是 auto 時顯示。bypass 表示跳過所有權限檢查"),
            ),
            ("● ○ ✗ ✓", tr_noop!("忙碌／閒置／失敗／結束")),
            ("· :update", tr_noop!("狀態列：有新版本可安裝")),
            ("· :restart", tr_noop!("狀態列：新版本已安裝，重啟 daemon 後套用")),
            ("⊘", tr_noop!("已達用量上限而停止，Enter 可調高上限並繼續")),
            (
                "⧗ <ID>",
                tr_noop!("(Tasks 視圖) 需等待的前置任務，黃色 = 尚未完成、灰色 = 已完成"),
            ),
        ],
    ),
];

/// Flatten help content into display lines.
#[cfg(test)]
pub(crate) fn help_lines() -> Vec<(bool, String, String)> {
    let mut out = Vec::new();
    for (title, rows) in HELP {
        if !out.is_empty() {
            out.push((false, String::new(), String::new()));
        }
        out.push((true, tr_dyn!(title), String::new()));
        for (k, d) in *rows {
            out.push((false, tr_dyn!(k), tr_dyn!(d)));
        }
    }
    out
}

/// Title of the first ("All") tab.
const ALL_TAB: &str = tr_noop!("全部");

/// Tab count: the "All" tab plus one tab per [`HELP`] section.
pub(crate) fn tab_count() -> usize {
    HELP.len() + 1
}

/// Translated title of a help tab; tab `0` is the "All" tab.
pub(crate) fn tab_title(tab: usize) -> String {
    if tab == 0 {
        return tr_dyn!(ALL_TAB);
    }
    HELP.get(tab - 1)
        .map_or_else(|| tr_dyn!(ALL_TAB), |(title, _)| tr_dyn!(title))
}

/// Clamp a requested tab index to the available range.
pub(crate) fn clamp_tab(tab: usize) -> usize {
    tab.min(tab_count().saturating_sub(1))
}

fn matches_query(needle: &str, title: &str, key: &str, desc: &str) -> bool {
    title.to_lowercase().contains(needle)
        || key.to_lowercase().contains(needle)
        || desc.to_lowercase().contains(needle)
}

/// Filtered help lines for a tab and search query: `(is_title, key, description)`.
///
/// Tab `0` searches every section; other tabs search only that section. A query is
/// matched case-insensitively against the section title, key, or description. Sections
/// keep their header only when at least one row remains, and a title match keeps all of
/// that section's rows.
pub(crate) fn filtered_help_lines(tab: usize, query: &str) -> Vec<(bool, String, String)> {
    let needle = query.trim().to_lowercase();
    let tab = clamp_tab(tab);
    let mut out = Vec::new();
    for (index, (title, rows)) in HELP.iter().enumerate() {
        // Tab 0 is "All"; otherwise only the selected section is shown.
        if tab != 0 && index + 1 != tab {
            continue;
        }
        let translated_title = tr_dyn!(title);
        let title_matches = !needle.is_empty() && translated_title.to_lowercase().contains(&needle);
        let mut kept: Vec<(String, String)> = Vec::new();
        for (k, d) in *rows {
            let key = tr_dyn!(k);
            let desc = tr_dyn!(d);
            if needle.is_empty() || title_matches || matches_query(&needle, "", &key, &desc) {
                kept.push((key, desc));
            }
        }
        if kept.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push((false, String::new(), String::new()));
        }
        out.push((true, translated_title, String::new()));
        for (key, desc) in kept {
            out.push((false, key, desc));
        }
    }
    out
}

/// Number of matching rows (excluding section headers) in the filtered help lines.
pub(crate) fn match_count(lines: &[(bool, String, String)]) -> usize {
    lines
        .iter()
        .filter(|(is_title, key, _)| !is_title && !key.is_empty())
        .count()
}

pub(crate) fn open_help(app: &mut App) {
    app.mode = Mode::Help;
    app.help_scroll = 0;
    app.help_tab = 0;
    app.help_search.clear();
    app.help_searching = false;
}

/// Close the help overlay and clear its transient state.
fn close_help(app: &mut App) {
    app.mode = Mode::Normal;
    app.help_search.clear();
    app.help_searching = false;
}

pub(crate) fn handle_help_key(app: &mut App, key: KeyEvent) {
    if app.help_searching {
        handle_search_key(app, key);
        return;
    }
    match key.code {
        KeyCode::Esc => {
            if app.help_search.is_empty() {
                close_help(app);
            } else {
                app.help_search.clear();
                app.help_scroll = 0;
            }
        }
        KeyCode::Char('q') | KeyCode::Char('?') | KeyCode::Enter => close_help(app),
        KeyCode::Char('/') => {
            app.help_searching = true;
            app.help_scroll = 0;
        }
        KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
            app.help_tab = (app.help_tab + 1) % tab_count();
            app.help_scroll = 0;
        }
        KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
            app.help_tab = (app.help_tab + tab_count() - 1) % tab_count();
            app.help_scroll = 0;
        }
        KeyCode::Char(c @ '1'..='9') => {
            let tab = (c as usize).saturating_sub('1' as usize);
            app.help_tab = clamp_tab(tab);
            app.help_scroll = 0;
        }
        KeyCode::Down | KeyCode::Char('j') => app.help_scroll = app.help_scroll.saturating_add(1),
        KeyCode::Up | KeyCode::Char('k') => app.help_scroll = app.help_scroll.saturating_sub(1),
        KeyCode::PageDown | KeyCode::Char(' ') => {
            app.help_scroll = app.help_scroll.saturating_add(10)
        }
        KeyCode::PageUp => app.help_scroll = app.help_scroll.saturating_sub(10),
        KeyCode::Char('g') | KeyCode::Home => app.help_scroll = 0,
        KeyCode::Char('G') | KeyCode::End => app.help_scroll = usize::MAX,
        _ => {}
    }
    let total = filtered_help_lines(app.help_tab, &app.help_search).len();
    app.help_scroll = app.help_scroll.min(total.saturating_sub(1));
}

/// Handle keys while the help search input is focused.
fn handle_search_key(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Esc => {
            app.help_search.clear();
            app.help_searching = false;
            app.help_scroll = 0;
        }
        KeyCode::Enter => {
            // Keep the filter so the user can scroll the results with `j` / `k`.
            app.help_searching = false;
        }
        KeyCode::Backspace => {
            if app.help_search.pop().is_some() {
                app.help_scroll = 0;
            }
        }
        KeyCode::Char(c)
            if !key
                .modifiers
                .contains(crossterm::event::KeyModifiers::CONTROL)
                && !key.modifiers.contains(crossterm::event::KeyModifiers::ALT) =>
        {
            app.help_search.push(c);
            app.help_scroll = 0;
        }
        _ => {}
    }
}
