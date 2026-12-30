//! Key hints of the view or overlay in use, shown only on the status line. Each list is ordered
//! by importance, so a narrow screen drops whole hints from the end.

use tr::tr;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, CenterView, Mode};

/// Between two hints.
const SEPARATOR: &str = " · ";

/// Joins as many leading hints as fit in `width` columns. A hint is never cut.
pub(crate) fn fit(hints: &[String], width: usize) -> String {
    let mut out = String::new();
    for hint in hints {
        let sep = if out.is_empty() { "" } else { SEPARATOR };
        if out.width() + sep.width() + hint.width() > width {
            break;
        }
        out.push_str(sep);
        out.push_str(hint);
    }
    out
}

/// Hints for what the keys act on now.
pub(crate) fn current(app: &App) -> Vec<String> {
    if let Some(preview) = &app.file_preview {
        return preview_hints(preview);
    }
    match app.mode {
        Mode::Normal => view_hints(app),
        Mode::Prompt => prompt_hints(app),
        Mode::Spawn => spawn_hints(app),
        Mode::Message => with_files(app, vec![tr!("Enter 送出"), tr!("Esc 離開")]),
        Mode::Review => vec![tr!("Enter 送回 agent"), tr!("Esc 取消")],
        Mode::Menu => vec![tr!("Esc 關閉"), tr!("Backspace 返回")],
        Mode::Pick => picker_hints(app),
        Mode::Help => help_hints(app),
        Mode::Settings => settings_hints(app),
        Mode::Qr => qr_hints(app),
        Mode::Quota => vec![tr!("Esc/q 關閉"), tr!("Tab/←→ 切換 agent")],
        Mode::Ps => vec![
            tr!("Esc/q 關閉"),
            tr!("↑↓ 移動"),
            tr!("x 終止 (連按強制)"),
            tr!("X 清理全部"),
        ],
        Mode::Hosts => host_hints(app),
        // The command line states its keys next to the text.
        Mode::Command | Mode::Jump | Mode::Search | Mode::PairCode => Vec::new(),
    }
}

fn view_hints(app: &App) -> Vec<String> {
    match app.view {
        CenterView::Transcript => vec![
            tr!("Space 選單"),
            tr!("? 說明"),
            tr!(": 命令"),
            tr!("q 離開"),
        ],
        CenterView::Diff => vec![
            tr!("(/) 檔案"),
            tr!("{/} hunk"),
            tr!("? 說明"),
            tr!("c 註解"),
            tr!("M 合併"),
            tr!("X 退回"),
        ],
        CenterView::Worktrees => vec![tr!("? 說明"), tr!("M 合併"), tr!("G 清理"), tr!("q 離開")],
        CenterView::Tasks => {
            let mut hints = vec![
                tr!("j/k 選任務"),
                tr!("Enter 跳到負責人"),
                tr!("? 說明"),
                tr!("x 刪除"),
                tr!(":task-status <狀態>"),
            ];
            if app.scope_here {
                hints.push(tr!("P 顯示全部"));
            }
            hints
        }
        CenterView::Flow => vec![
            tr!("j/k 選 session"),
            tr!("Enter 開逐字稿"),
            tr!("Esc/F 返回"),
            tr!("l 圖／清單"),
            tr!("E 顯示已結束"),
        ],
        CenterView::Grid => vec![
            tr!("Enter/V 回單一逐字稿"),
            tr!("1-4/點擊 選格 (每頁 4 個)"),
            tr!("? 說明"),
        ],
    }
}

/// While the `@` file list is open, its keys come first.
fn with_files(app: &App, mut hints: Vec<String>) -> Vec<String> {
    if crate::input::at_candidates(app).is_some() {
        hints.insert(0, tr!("Enter/Tab 進入/採用"));
    }
    hints
}

fn prompt_hints(app: &App) -> Vec<String> {
    let queued = app
        .selected_id()
        .and_then(|id| app.state.queues.get(&id).map(Vec::len))
        .unwrap_or(0);
    let queue = match queued {
        0 => tr!("Alt-Enter 排隊"),
        n => tr!("Alt-Enter 再排 (已排 {n} 則)", n = n),
    };
    with_files(
        app,
        vec![
            tr!("Enter 送出"),
            tr!("Esc 離開"),
            queue,
            tr!("@ 附檔"),
            tr!("Ctrl-T 換 session"),
        ],
    )
}

fn spawn_hints(app: &App) -> Vec<String> {
    let mut hints = vec![tr!("Enter 送出"), tr!("Esc 取消")];
    if app.has_multiple_hosts() {
        hints.push(tr!("Ctrl-O 主機"));
    }
    hints.extend([
        tr!("Ctrl-T worktree"),
        tr!("Ctrl-R role"),
        tr!("Shift-Tab 權限"),
        tr!("Ctrl-F effort"),
    ]);
    with_files(app, hints)
}

fn preview_hints(preview: &crate::preview::FilePreview) -> Vec<String> {
    let mut hints = vec![tr!("Esc/q 關閉")];
    if !preview.is_image {
        hints.push(tr!("j/k 捲動"));
    }
    if preview.is_markdown && !preview.is_binary && !preview.is_image {
        hints.push(tr!("r 切換渲染/原始"));
    }
    hints.extend([tr!("y 複製路徑"), tr!("o 外部開啟")]);
    if !preview.is_image {
        hints.extend([tr!("PgUp/PgDn 翻頁"), tr!("g/G 頂/底")]);
    }
    hints
}

fn picker_hints(app: &App) -> Vec<String> {
    let Some(p) = app.picker.as_ref() else {
        return Vec::new();
    };
    p.hints()
}

fn help_hints(app: &App) -> Vec<String> {
    if app.help_searching {
        return vec![tr!("Enter 套用搜尋"), tr!("Esc 清除搜尋")];
    }
    vec![
        tr!("Esc 關閉"),
        tr!("Tab/1-9 分類"),
        tr!("/ 搜尋"),
        tr!("j/k 捲動"),
    ]
}

fn settings_hints(app: &App) -> Vec<String> {
    let Some(s) = app.settings.as_ref() else {
        return Vec::new();
    };
    if s.sub.is_some() {
        return s.sub_hints();
    }
    match s.scope {
        crate::settings::Scope::Global => vec![
            tr!("Esc 關閉"),
            tr!("↑↓ 選"),
            tr!("Enter 開清單/切換"),
            tr!("Tab/1-9 切頁"),
            tr!("←→ 輪替"),
            tr!("s 切專案設定"),
        ],
        crate::settings::Scope::Project(_) => vec![
            tr!("Esc 關閉"),
            tr!("↑↓ 選"),
            tr!("Enter/←→ 修改"),
            tr!("Tab/1-9 切頁"),
            tr!("Del 清除覆寫"),
            tr!("s 切全域"),
        ],
    }
}

fn qr_hints(app: &App) -> Vec<String> {
    let mut hints = vec![tr!("Esc/q 關閉"), tr!("c 複製網址")];
    if app.qr_modal.as_ref().is_some_and(|m| m.pairing.is_some()) {
        hints.push(tr!("r 更新"));
    }
    hints
}

fn host_hints(app: &App) -> Vec<String> {
    let Some(panel) = app.hosts_panel.as_ref() else {
        return Vec::new();
    };
    if panel.form.is_some() {
        return vec![
            tr!("Enter 開始配對"),
            tr!("Esc 取消"),
            tr!("Tab/↑↓ 切換欄位"),
        ];
    }
    if panel.devices {
        return vec![
            tr!("Esc/q 關閉"),
            tr!("↑↓ 移動"),
            tr!("Tab 主機"),
            tr!("v 撤銷/解除"),
            tr!("x 忘記"),
            tr!("R 重新整理"),
        ];
    }
    vec![
        tr!("Esc/q 關閉"),
        tr!("↑↓ 移動"),
        tr!("c 連線"),
        tr!("a 配對"),
        tr!("Tab Web 裝置"),
        tr!("d 中斷"),
        tr!("r 重試"),
        tr!("v 停用/啟用"),
        tr!("n 改名"),
        tr!("x 忘記"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hints() -> Vec<String> {
        ["Esc 關閉", "↑↓ 移動", "x 忘記"].map(String::from).to_vec()
    }

    #[test]
    fn fit_drops_whole_hints_from_the_end() {
        assert_eq!(fit(&hints(), 80), "Esc 關閉 · ↑↓ 移動 · x 忘記");
        assert_eq!(fit(&hints(), 20), "Esc 關閉 · ↑↓ 移動");
        assert_eq!(fit(&hints(), 17), "Esc 關閉");
        // Not even the first one fits: nothing rather than a cut word.
        assert_eq!(fit(&hints(), 5), "");
    }
}
