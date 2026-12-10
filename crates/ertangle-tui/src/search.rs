//! Search in transcript and diff (`f` or `:find <text>`).
//!
//! Searches the lines actually displayed on screen: rendered/wrapped lines in `App.md_cache`
//! for transcripts, and `App.diff_lines` for diffs. Match indices can be used directly as scroll positions or cursor lines.
//! Collapsed tool calls, hidden thought lines, and evicted old content are out of scope;
//! strings split across soft-wrap boundaries are not matched.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use tr::tr;

use crate::app::{App, CenterView, Mode};
use crate::input::{backspace_input, byte_index, delete_input, insert_input};

pub(crate) struct Search {
    pub(crate) query: String,
    /// Matching display line indices (ascending).
    pub(crate) matches: Vec<usize>,
    /// Current position within `matches`.
    pub(crate) current: usize,
    /// Position when search started; incremental search always searches forward from here.
    anchor: usize,
}

impl Search {
    pub(crate) fn current_line(&self) -> Option<usize> {
        self.matches.get(self.current).copied()
    }
}

/// Smartcase substring match: case-insensitive when query is all lowercase, case-sensitive if it contains uppercase.
pub(crate) fn find_matches<'a>(lines: impl Iterator<Item = &'a str>, query: &str) -> Vec<usize> {
    if query.is_empty() {
        return Vec::new();
    }
    let sensitive = query.chars().any(char::is_uppercase);
    lines
        .enumerate()
        .filter(|(_, l)| {
            if sensitive {
                l.contains(query)
            } else {
                l.to_lowercase().contains(query)
            }
        })
        .map(|(i, _)| i)
        .collect()
}

fn line_text(line: &Line) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

/// Display lines in the current view matching `query`.
fn compute(app: &App, query: &str) -> Vec<usize> {
    match app.view {
        CenterView::Transcript => {
            let texts: Vec<String> = app
                .md_cache
                .as_ref()
                .map(|c| c.lines.iter().map(line_text).collect())
                .unwrap_or_default();
            find_matches(texts.iter().map(String::as_str), query)
        }
        CenterView::Diff => find_matches(app.diff_lines.iter().map(String::as_str), query),
        CenterView::Worktrees | CenterView::Tasks | CenterView::Grid | CenterView::Flow => {
            Vec::new()
        }
    }
}

/// Enter search mode. Pre-fills the previous query when `prefill` is `None`.
pub(crate) fn open(app: &mut App, prefill: Option<&str>) {
    let anchor = match app.view {
        CenterView::Transcript => app.transcript_offset,
        CenterView::Diff => app.diff_cursor,
        CenterView::Worktrees | CenterView::Tasks | CenterView::Grid | CenterView::Flow => {
            app.status = tr!("這個視圖不支援搜尋 (逐字稿與 Diff 才有)");
            return;
        }
    };
    app.mode = Mode::Search;
    app.input = prefill.map_or_else(|| app.last_search.clone(), str::to_string);
    app.input_cursor = app.input.chars().count();
    app.search = Some(Search {
        query: String::new(),
        matches: Vec::new(),
        current: 0,
        anchor,
    });
    query_changed(app);
}

/// Query text changed: recompute matches and jump to the first match at/after start (wrapping to the first if none).
/// Leaves scroll position unchanged if there are no matches.
pub(crate) fn query_changed(app: &mut App) {
    let query = app.input.clone();
    let matches = compute(app, &query);
    let Some(s) = app.search.as_mut() else { return };
    s.current = matches.iter().position(|&l| l >= s.anchor).unwrap_or(0);
    s.matches = matches;
    s.query = query;
    jump(app);
}

/// Displayed content changed (new output, width change, session switch, diff reload): recompute matches,
/// staying on the original line or the nearest one after it without scrolling.
pub(crate) fn refresh(app: &mut App) {
    let Some(query) = app.search.as_ref().map(|s| s.query.clone()) else {
        return;
    };
    let matches = compute(app, &query);
    let Some(s) = app.search.as_mut() else { return };
    let old = s.current_line().unwrap_or(0);
    s.current = matches
        .iter()
        .position(|&l| l >= old)
        .unwrap_or(matches.len().saturating_sub(1));
    s.matches = matches;
}

/// Jump to next/previous match, wrapping around at either end.
pub(crate) fn step(app: &mut App, forward: bool) {
    let Some(s) = app.search.as_mut() else { return };
    let n = s.matches.len();
    if n == 0 {
        return;
    }
    s.current = if forward {
        (s.current + 1) % n
    } else {
        (s.current + n - 1) % n
    };
    jump(app);
}

fn jump(app: &mut App) {
    let Some(line) = app.search.as_ref().and_then(Search::current_line) else {
        return;
    };
    match app.view {
        // Same as manual scrolling: pauses auto-follow.
        CenterView::Transcript => app.transcript_scroll = Some(line),
        CenterView::Diff => app.diff_cursor = line,
        CenterView::Worktrees | CenterView::Tasks | CenterView::Grid | CenterView::Flow => {}
    }
}

/// Exit search: stay at current position and remember query for next pre-fill.
pub(crate) fn close(app: &mut App) {
    if let Some(s) = app.search.take() {
        app.status = if s.query.is_empty() {
            tr!("已離開搜尋")
        } else if s.matches.is_empty() {
            tr!("找不到「{query}」", query = s.query)
        } else {
            tr!(
                "搜尋「{query}」停在 {current}/{total} (f 再搜尋)",
                query = s.query,
                current = s.current + 1,
                total = s.matches.len()
            )
        };
        if !s.query.is_empty() {
            app.last_search = s.query;
        }
    }
    app.mode = Mode::Normal;
    app.input.clear();
    app.input_cursor = 0;
}

pub(crate) fn handle_search_key(app: &mut App, key: KeyEvent) {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let before = app.input.clone();
    match key.code {
        KeyCode::Esc => return close(app),
        KeyCode::Char('c') if ctrl => return close(app),
        KeyCode::Enter | KeyCode::Down => return step(app, true),
        KeyCode::Up => return step(app, false),
        KeyCode::Char('u') if ctrl => {
            let b = byte_index(&app.input, app.input_cursor);
            app.input.drain(..b);
            app.input_cursor = 0;
        }
        KeyCode::Backspace => backspace_input(app),
        KeyCode::Delete => delete_input(app),
        KeyCode::Left => app.input_cursor = app.input_cursor.saturating_sub(1),
        KeyCode::Right => {
            app.input_cursor = (app.input_cursor + 1).min(app.input.chars().count());
        }
        KeyCode::Home => app.input_cursor = 0,
        KeyCode::End => app.input_cursor = app.input.chars().count(),
        KeyCode::Char(c) if !ctrl => insert_input(app, c),
        _ => {}
    }
    if app.input != before {
        query_changed(app);
    }
}

/// Status bar text in search mode (e.g. `3/17` or not-found indicator).
pub(crate) fn status_text(app: &App) -> Option<String> {
    let s = app.search.as_ref()?;
    Some(if s.query.is_empty() {
        tr!("搜尋：輸入文字 (只找畫面上顯示的內容)")
    } else if s.matches.is_empty() {
        tr!("搜尋：找不到「{query}」", query = s.query)
    } else {
        tr!(
            "搜尋 {current}/{total}",
            current = s.current + 1,
            total = s.matches.len()
        )
    })
}

/// Whether line `idx` is a match: `Some(true)` for the current match, `Some(false)` for other matches.
pub(crate) fn mark(app: &App, idx: usize) -> Option<bool> {
    let s = app.search.as_ref()?;
    let pos = s.matches.binary_search(&idx).ok()?;
    Some(pos == s.current)
}

/// Background color for matching lines; the current match uses a brighter highlight.
pub(crate) fn mark_style(current: bool, theme: &crate::theme::Theme) -> Style {
    if current {
        Style::default()
            .fg(theme.badge_fg(theme.warn))
            .bg(theme.warn)
    } else {
        Style::default().bg(theme.surface)
    }
}

/// Apply match background highlight to the entire line.
pub(crate) fn highlight(
    line: &Line<'static>,
    current: bool,
    theme: &crate::theme::Theme,
) -> Line<'static> {
    let style = mark_style(current, theme);
    let mut out = line.clone();
    for span in &mut out.spans {
        span.style = span.style.patch(style);
    }
    out
}
