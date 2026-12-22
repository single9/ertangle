//! Mouse event handling and transcript block selection.

use anyhow::Result;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use tr::tr;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{scroll_transcript_lines, App, CenterView, Mode};
use crate::clipboard::write_clipboard;
use crate::hosts::HostRouter;
use crate::request_selected_diff;

/// Mouse handling while a `Mode::Pick` overlay is open: events never reach the widgets below.
/// Wheel moves the picker cursor, clicking a row confirms it, clicking outside dismisses.
fn handle_picker_mouse(app: &mut App, writer: &mut HostRouter, mouse: MouseEvent) -> Result<()> {
    match mouse.kind {
        MouseEventKind::ScrollUp => {
            if let Some(p) = app.picker.as_mut() {
                p.cursor = p.cursor.saturating_sub(1);
            }
        }
        MouseEventKind::ScrollDown => {
            if let Some(p) = app.picker.as_mut() {
                let max = p.visible().len().saturating_sub(1);
                p.cursor = (p.cursor + 1).min(max);
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            let pos = ratatui::layout::Position::new(mouse.column, mouse.row);
            if !app.picker_area.contains(pos) {
                app.picker = None;
                app.mode = Mode::Normal;
                return Ok(());
            }
            let rel = mouse.row.checked_sub(app.picker_list_y).map(usize::from);
            let Some(rel) = rel.filter(|&r| r < app.picker_list_rows) else {
                return Ok(());
            };
            let idx = app.picker_list_start.saturating_add(rel);
            let Some(p) = app.picker.as_mut() else {
                return Ok(());
            };
            if idx >= p.visible().len() {
                return Ok(());
            }
            p.cursor = idx;
            crate::menu::confirm_picker_selection(app, writer)?;
        }
        _ => {}
    }
    Ok(())
}

/// Mouse handling for the Help overlay: clicking a category tab switches pages and scrolls
/// wheel events through the filtered content.
fn handle_help_mouse(app: &mut App, mouse: MouseEvent, pos: ratatui::layout::Position) {
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            if let Some(&(_, tab)) = app.help_tab_areas.iter().find(|(r, _)| r.contains(pos)) {
                app.help_tab = tab;
                app.help_scroll = 0;
                app.help_searching = false;
            }
        }
        MouseEventKind::ScrollUp => {
            app.help_scroll = app.help_scroll.saturating_sub(3);
        }
        MouseEventKind::ScrollDown => {
            let total = crate::help::filtered_help_lines(app.help_tab, &app.help_search).len();
            app.help_scroll = (app.help_scroll + 3).min(total.saturating_sub(1));
        }
        _ => {}
    }
}

pub(crate) fn handle_mouse(
    app: &mut App,
    writer: &mut HostRouter,
    mouse: MouseEvent,
) -> Result<()> {
    if app.file_preview.is_some() && crate::preview::handle_preview_mouse(app, mouse) {
        return Ok(());
    }
    if app.mode == Mode::Pick {
        return handle_picker_mouse(app, writer, mouse);
    }
    if app.mode == Mode::Hosts {
        crate::host_panel::handle_mouse(app, mouse);
        return Ok(());
    }
    let pos = ratatui::layout::Position::new(mouse.column, mouse.row);
    if app.mode == Mode::Help {
        handle_help_mouse(app, mouse, pos);
        return Ok(());
    }
    let over_sessions = app.sessions_area.width > 0 && app.sessions_area.contains(pos);
    match mouse.kind {
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if over_sessions => {
            let delta = if mouse.kind == MouseEventKind::ScrollUp {
                -1
            } else {
                1
            };
            app.move_selection(delta);
            app.sync_active_host_from_selection();
            writer.set_active(&app.active_host);
            app.selection = None;
            if app.view == CenterView::Diff && app.sidebar_focus.is_none() {
                request_selected_diff(app, writer)?;
            }
        }
        MouseEventKind::ScrollUp if app.approval.area.contains(pos) => app.approval.scroll_by(-3),
        MouseEventKind::ScrollDown if app.approval.area.contains(pos) => app.approval.scroll_by(3),
        MouseEventKind::ScrollUp => {
            if app.view == CenterView::Diff {
                app.diff_cursor = app.diff_cursor.saturating_sub(3);
            } else if app.view == CenterView::Tasks {
                crate::tasks::move_task_cursor(app, -1);
            } else {
                scroll_transcript_lines(app, -3);
            }
        }
        MouseEventKind::ScrollDown => {
            if app.view == CenterView::Diff {
                let max = app.diff_lines.len().saturating_sub(1);
                app.diff_cursor = (app.diff_cursor + 3).min(max);
            } else if app.view == CenterView::Tasks {
                crate::tasks::move_task_cursor(app, 1);
            } else {
                scroll_transcript_lines(app, 3);
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            let area = app.sessions_area;
            if app.quota_area.contains(pos) {
                crate::quota::open(app);
                return Ok(());
            }
            // Input box: clicking in `Normal` mode enters input mode; other input modes allow drag-to-select/copy.
            if app.input_area.contains(pos) {
                if app.mode == Mode::Normal {
                    app.start_prompt();
                    app.status = tr!("輸入模式：Enter 送出 · Esc 取消 · 可拖曳選取複製");
                    return Ok(());
                }
                if is_input_mode(app.mode) {
                    if let Some(idx) = input_char_index(app, mouse.column, mouse.row, false) {
                        app.input_cursor = idx;
                        app.input_sel = Some((idx, idx));
                        app.selection = None;
                    }
                    return Ok(());
                }
            }
            if app.view == CenterView::Grid {
                if let Some((_, id)) = app
                    .grid_areas
                    .iter()
                    .find(|(r, _)| r.contains(pos))
                    .cloned()
                {
                    if crate::project::select_session_by_id(app, &id) {
                        writer.set_active(&app.active_host);
                    }
                    return Ok(());
                }
            }
            if let Some((_, hname)) = app.header_host_areas.iter().find(|(r, _)| r.contains(pos)) {
                let target = hname.clone();
                app.host_filter = if app.host_filter.as_deref() == Some(target.as_str()) {
                    None
                } else {
                    Some(target)
                };
                app.sidebar_focus = None;
                app.selected = 0;
                app.clamp_selection();
                writer.set_active(&app.active_host);
                app.status = match &app.host_filter {
                    Some(h) => tr!("主機篩選：{h}", h = h),
                    None => tr!("主機篩選：全部主機"),
                };
                return Ok(());
            }
            if let Some(&(_, view)) = app.view_tab_areas.iter().find(|(r, _)| r.contains(pos)) {
                return click_view_tab(app, writer, view);
            }
            if let Some(&(_, idx)) = app.tab_areas.iter().find(|(r, _)| r.contains(pos)) {
                if idx < app.session_ids().len() {
                    app.selected = idx;
                    app.sync_active_host_from_selection();
                    writer.set_active(&app.active_host);
                    app.selection = None;
                    if app.view == CenterView::Diff {
                        request_selected_diff(app, writer)?;
                    }
                }
                return Ok(());
            }
            if let Some((_, target)) = app.strip_areas.iter().find(|(r, _)| r.contains(pos)) {
                let target = target.clone();
                crate::strip::switch(app, &target);
                writer.set_active(&app.active_host);
                return Ok(());
            }
            // The list rows: below the title, left of the separator.
            let list = crate::draw::sessions_list_area(area);
            if list.width > 0 && list.height > 0 && list.contains(pos) {
                // One session per row; `ListState.offset` is an item count (equal to row count here).
                let rel_row = mouse.row.saturating_sub(list.y);
                let idx = app.sessions_offset + (rel_row / crate::SESSION_ITEM_ROWS) as usize;
                if app.has_multiple_hosts() {
                    return click_grouped_row(app, writer, idx);
                }
                let visible = app.session_ids().len();
                let has_fold = app.ended_count() > 0;
                let fold_row = app.ended_fold_row(visible);
                if has_fold && idx == fold_row {
                    crate::app::toggle_ended(app, None);
                    return Ok(());
                }
                // Rows below an expanded fold header map back to the session index minus one.
                let idx = if has_fold && app.show_ended && idx > fold_row {
                    idx - 1
                } else {
                    idx
                };
                if idx < visible {
                    app.selected = idx;
                    app.sidebar_focus = None;
                    app.sync_active_host_from_selection();
                    writer.set_active(&app.active_host);
                    app.selection = None;
                    if app.view == CenterView::Diff {
                        request_selected_diff(app, writer)?;
                    }
                }
                return Ok(());
            }
            if crate::tasks::click_task(app, mouse.column, mouse.row) {
                return Ok(());
            }
            // The Transcript title lists the background processes: a click opens `:ps`.
            if app.view == CenterView::Transcript
                && mouse.row == app.transcript_area.y
                && mouse.column >= app.transcript_area.x
                && mouse.column < app.transcript_area.right()
            {
                let has_bg = app
                    .selected_id()
                    .and_then(|id| app.state.sessions.get(&id))
                    .is_some_and(|s| !s.bg_procs.is_empty());
                if has_bg {
                    crate::ps::open(app);
                    return Ok(());
                }
            }
            // Transcript drag selection: covers only the center pane, never the left/right sidebars.
            if app.view == CenterView::Transcript {
                if let Some(p) = transcript_pos(app, mouse.column, mouse.row, false) {
                    if is_ctrl_click(&mouse) {
                        app.selection = None;
                        open_url_at(app, p.0, p.1, true);
                        return Ok(());
                    }
                    app.selection = Some((p, p));
                }
            }
        }
        MouseEventKind::Down(MouseButton::Right) if is_ctrl_click(&mouse) => {
            if app.view == CenterView::Transcript {
                if let Some(p) = transcript_pos(app, mouse.column, mouse.row, false) {
                    app.selection = None;
                    open_url_at(app, p.0, p.1, true);
                    return Ok(());
                }
            }
        }
        MouseEventKind::Drag(MouseButton::Left) if app.input_sel.is_some() => {
            if let Some(idx) = input_char_index(app, mouse.column, mouse.row, true) {
                if let Some((anchor, _)) = app.input_sel {
                    app.input_sel = Some((anchor, idx));
                    let n = crate::inputbox::selected_text(&app.input, app.input_sel)
                        .chars()
                        .count();
                    if n > 0 {
                        app.status = tr!("已選取 {n} 個字元 (放開滑鼠複製)", n = n);
                    }
                }
            }
        }
        MouseEventKind::Up(MouseButton::Left) if app.input_sel.is_some() => {
            let had_selection = app.input_sel.is_some_and(|(a, h)| a != h);
            let sel = app.input_sel.take();
            let text = crate::inputbox::selected_text(&app.input, sel);
            if !had_selection || text.is_empty() {
                return Ok(());
            }
            match write_clipboard(&text) {
                Ok(backend) => {
                    app.status = tr!(
                        "已複製輸入框選取內容 ({n} 個字元 · {backend})",
                        n = text.chars().count(),
                        backend = backend
                    );
                }
                Err(e) => app.status = tr!("複製失敗：{e}", e = e),
            }
        }
        MouseEventKind::Drag(MouseButton::Left) if app.view == CenterView::Transcript => {
            if let (Some(sel), Some(p)) = (
                app.selection,
                transcript_pos(app, mouse.column, mouse.row, true),
            ) {
                app.selection = Some((sel.0, p));
                let ((l0, _), (l1, _)) = normalize_selection((sel.0, p));
                app.status = tr!(
                    "選取第 {from}–{to} 行 (放開滑鼠複製)",
                    from = l0 + 1,
                    to = l1 + 1
                );
            }
        }
        MouseEventKind::Up(MouseButton::Left) if app.view == CenterView::Transcript => {
            if let Some(sel) = app.selection {
                let ((l0, c0), (l1, c1)) = normalize_selection(sel);
                if (l0, c0) == (l1, c1) {
                    app.selection = None;
                    if open_url_at(app, l0, c0, false) {
                        return Ok(());
                    }
                } else {
                    let text = selection_text(app);
                    if text.is_empty() {
                        app.status = tr!("選取範圍沒有文字");
                    } else {
                        match write_clipboard(&text) {
                            Ok(backend) => {
                                let n = text.lines().count().max(1);
                                app.status =
                                    tr!("已複製選取 {n} 行 ({backend})", n = n, backend = backend);
                            }
                            Err(e) => app.status = tr!("複製失敗：{e}", e = e),
                        }
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// Modes that edit text in the input box (clicking moves the cursor, dragging selects for copy).
/// Click on row `idx` of the grouped sidebar: a project header gets the cursor (a second
/// click folds/unfolds it), a session is selected, the ended fold header toggles.
/// Switch to the view of a clicked header tab, through the same command its key runs. Clicking
/// the current view does nothing (so Flow does not toggle back).
fn click_view_tab(app: &mut App, writer: &mut HostRouter, view: CenterView) -> Result<()> {
    if view == app.view {
        return Ok(());
    }
    let command = match view {
        CenterView::Transcript => "overview",
        CenterView::Diff => "diff",
        CenterView::Worktrees => "worktrees",
        CenterView::Tasks => "tasks",
        CenterView::Flow => "flow",
        // Grid is only listed while it is the current view.
        CenterView::Grid => return Ok(()),
    };
    crate::commands::execute_command(app, writer, command)
}

fn click_grouped_row(app: &mut App, writer: &mut HostRouter, idx: usize) -> Result<()> {
    let Some(row) = app.sidebar_rows().get(idx).cloned() else {
        return Ok(());
    };
    match row {
        crate::app::SidebarRow::EndedFold => {
            crate::app::toggle_ended(app, None);
            return Ok(());
        }
        crate::app::SidebarRow::LogicalProject(ref name) => {
            if app.sidebar_focus.as_ref()
                == Some(&crate::app::SidebarFocus::LogicalProjectHeader(
                    name.clone(),
                ))
            {
                app.toggle_logical_project_collapsed(name);
            }
            app.focus_sidebar_row(&row);
        }
        crate::app::SidebarRow::Session(_) => app.focus_sidebar_row(&row),
    }
    app.sync_active_host_from_selection();
    writer.set_active(&app.active_host);
    app.selection = None;
    if app.view == CenterView::Diff && app.sidebar_focus.is_none() {
        request_selected_diff(app, writer)?;
    }
    Ok(())
}

pub(crate) fn is_input_mode(mode: Mode) -> bool {
    matches!(
        mode,
        Mode::Prompt
            | Mode::Spawn
            | Mode::Message
            | Mode::Review
            | Mode::Command
            | Mode::Jump
            | Mode::Search
            | Mode::PairCode
    )
}

/// Map mouse coordinates in the input box to a char index; `clamp` allows dragging outside the area.
pub(crate) fn input_char_index(app: &App, column: u16, row: u16, clamp: bool) -> Option<usize> {
    let text = crate::inputbox::text_area(app.input_area);
    if text.width == 0 || text.height == 0 {
        return None;
    }
    let (x0, y0, w, h) = (text.x, text.y, text.width, text.height);
    let inside = column >= x0 && column < x0 + w && row >= y0 && row < y0 + h;
    if !inside && !clamp {
        return None;
    }
    let col = column.saturating_sub(x0).min(w - 1) as usize;
    let rel = row.saturating_sub(y0).min(h - 1) as usize;
    let rows = crate::inputbox::rows(&app.input, w as usize);
    let (cur_row, _) = crate::inputbox::cursor_pos(&app.input, &rows, app.input_cursor);
    // Same visible viewport start as `draw_input`.
    let first = (cur_row + 1)
        .saturating_sub(h as usize)
        .min(rows.len().saturating_sub(h as usize));
    let target = (first + rel).min(rows.len().saturating_sub(1));
    Some(crate::inputbox::index_at(&app.input, &rows, target, col))
}

/// Map mouse coordinates in the transcript to `(abs_rendered_row, display_col)`; `clamp` allows dragging outside the area.
pub(crate) fn transcript_pos(
    app: &App,
    column: u16,
    row: u16,
    clamp: bool,
) -> Option<(usize, usize)> {
    let area = app.transcript_area;
    if area.width < 4 || area.height < 4 || app.transcript_total == 0 {
        return None;
    }
    // Below the title row, after the padding column.
    let x0 = area.x + 1;
    let y0 = area.y + 1;
    let w = app.transcript_inner_w.max(1) as u16;
    let h = area.height.saturating_sub(1);
    let inside = column >= x0 && column < x0 + w && row >= y0 && row < y0 + h;
    if !inside && !clamp {
        return None;
    }
    let col = column.saturating_sub(x0) as usize;
    let rel_row = row.saturating_sub(y0) as usize;
    let col = col.min(w.saturating_sub(1) as usize);
    let rel_row = rel_row.min(h.saturating_sub(1) as usize);
    let line = app.transcript_offset.saturating_add(rel_row);
    Some((line.min(app.transcript_total - 1), col))
}

/// Normalize selection so start precedes end (row-major).
pub(crate) fn normalize_selection(
    sel: ((usize, usize), (usize, usize)),
) -> ((usize, usize), (usize, usize)) {
    let (a, b) = sel;
    if a <= b {
        (a, b)
    } else {
        (b, a)
    }
}

/// Highlight display-column range `[from, to)` within the selection on a given row.
pub(crate) fn selection_columns(
    sel: ((usize, usize), (usize, usize)),
    line: usize,
    inner_w: usize,
) -> Option<(usize, usize)> {
    let ((l0, c0), (l1, c1)) = normalize_selection(sel);
    if line < l0 || line > l1 {
        return None;
    }
    let from = if line == l0 { c0 } else { 0 };
    let to = if line == l1 {
        (c1 + 1).min(inner_w)
    } else {
        inner_w
    };
    (to > from).then_some((from, to))
}

/// Highlight the selected range on a line by display columns (preserving original styles).
pub(crate) fn highlight_columns(line: &Line<'static>, from: usize, to: usize) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut col = 0usize;
    for span in &line.spans {
        let mut buf = String::new();
        let mut state: Option<bool> = None;
        for ch in span.content.chars() {
            let w = ch.width().unwrap_or(0);
            let selected = if w == 0 {
                state.unwrap_or(false)
            } else {
                col < to && col + w > from
            };
            if let Some(prev) = state {
                if prev != selected {
                    let style = select_style(span.style, prev);
                    spans.push(Span::styled(std::mem::take(&mut buf), style));
                    state = Some(selected);
                }
            } else {
                state = Some(selected);
            }
            buf.push(ch);
            col += w;
        }
        if let Some(selected) = state {
            spans.push(Span::styled(buf, select_style(span.style, selected)));
        }
    }
    Line::from(spans)
}

fn select_style(base: Style, selected: bool) -> Style {
    if selected {
        base.add_modifier(Modifier::REVERSED)
    } else {
        base
    }
}

/// Slice a string by display columns (wide CJK chars count as 2 columns).
pub(crate) fn slice_display(s: &str, from: usize, to: usize) -> String {
    let mut out = String::new();
    let mut col = 0usize;
    for ch in s.chars() {
        if col >= to {
            break;
        }
        let w = ch.width().unwrap_or(0);
        if col + w > from {
            out.push(ch);
        }
        col += w;
    }
    out
}

/// Plain text of the current mouse selection (center transcript only, excluding sidebars and borders).
pub(crate) fn selection_text(app: &App) -> String {
    let Some(sel) = app.selection else {
        return String::new();
    };
    let Some(cache) = &app.md_cache else {
        return String::new();
    };
    if cache.lines.is_empty() {
        return String::new();
    }
    let ((l0, c0), (l1, c1)) = normalize_selection(sel);
    let last = l1.min(cache.lines.len() - 1);
    let mut out: Vec<String> = Vec::new();
    for (i, line) in cache.lines.iter().enumerate().take(last + 1).skip(l0) {
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        let from = if i == l0 { c0 } else { 0 };
        let to = if i == l1 { c1 + 1 } else { usize::MAX };
        out.push(slice_display(&text, from, to).trim_end().to_string());
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

/// Context for resolving local file paths on link clicks.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PathResolutionContext<'a> {
    pub(crate) preview_dir: Option<&'a std::path::Path>,
    pub(crate) base_cwd: Option<&'a std::path::Path>,
    pub(crate) repo_root: Option<&'a std::path::Path>,
    pub(crate) active_project: Option<&'a std::path::Path>,
    pub(crate) allow_git_ls_files: bool,
}

/// True when a mouse event is a Ctrl+click (Control or Super + left Down, or Control + right Down for macOS).
pub(crate) fn is_ctrl_click(mouse: &MouseEvent) -> bool {
    let has_mod = mouse.modifiers.intersects(
        crossterm::event::KeyModifiers::CONTROL | crossterm::event::KeyModifiers::SUPER,
    );
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => has_mod,
        MouseEventKind::Down(MouseButton::Right) => mouse
            .modifiers
            .contains(crossterm::event::KeyModifiers::CONTROL),
        _ => false,
    }
}

pub(crate) fn session_paths(app: &App) -> (std::path::PathBuf, Option<std::path::PathBuf>) {
    let session = app.selected_id().and_then(|id| app.state.sessions.get(&id));
    let base_cwd = session
        .filter(|s| !s.cwd.is_empty())
        .map(|s| std::path::PathBuf::from(&s.cwd))
        .unwrap_or_else(|| app.active_project.clone());
    let repo_root = session
        .and_then(|s| s.repo_root.as_deref())
        .filter(|r| !r.is_empty())
        .map(std::path::PathBuf::from);
    (base_cwd, repo_root)
}

fn open_url_at(app: &mut App, line: usize, col: usize, report_unresolved: bool) -> bool {
    let inline_code_bg = (!app.raw_md).then_some(app.theme.surface);
    let Some(located) = app.md_cache.as_ref().and_then(|cache| {
        locate(
            &cache.lines,
            &cache.row_meta,
            &cache.links,
            line,
            col,
            inline_code_bg,
        )
    }) else {
        return false;
    };
    open_located(app, located.kind, None, report_unresolved)
}

/// The clickable thing under a column of rendered lines, within its logical line.
pub(crate) struct Located {
    logical: Logical,
    pub(crate) kind: LocatedKind,
}

/// Ranges are display columns of the logical line.
pub(crate) enum LocatedKind {
    /// A Markdown link.
    Link(String, (usize, usize)),
    /// A bare URL.
    Url(String, (usize, usize)),
    /// Possible file paths, best first. Which one (if any) exists is up to the caller.
    Paths(Vec<String>),
}

impl Located {
    /// Number the rows of a single line located on its own.
    pub(crate) fn move_to(&mut self, row: usize) {
        for part in &mut self.logical.parts {
            part.row = row;
        }
    }

    /// The range of the path candidate `target` around the pointed column.
    pub(crate) fn range_of(&self, target: &str) -> Option<(usize, usize)> {
        let text = &self.logical.text;
        // `(lines A-B)` is turned into a fragment that the text itself does not have.
        let bare = target.split('#').next().unwrap_or(target);
        [target, bare].iter().find_map(|needle| {
            text.match_indices(needle).find_map(|(at, _)| {
                let from = text.get(..at)?.width();
                let to = from + needle.width();
                (from..to).contains(&self.logical.col).then_some((from, to))
            })
        })
    }

    /// `(row, start column, end column)` on screen for a range of the logical line.
    pub(crate) fn spans(&self, (from, to): (usize, usize)) -> Vec<(usize, usize, usize)> {
        self.logical
            .parts
            .iter()
            .filter_map(|p| {
                let a = from.max(p.offset);
                let b = to.min(p.offset + p.width);
                (a < b).then(|| (p.row, p.col + (a - p.offset), p.col + (b - p.offset)))
            })
            .collect()
    }
}

/// Hit test shared by clicking and hovering.
pub(crate) fn locate(
    lines: &[Line<'static>],
    row_meta: &[crate::markdown::WrapRowMeta],
    links: &[crate::markdown::LinkTarget],
    line: usize,
    col: usize,
    inline_code_bg: Option<ratatui::style::Color>,
) -> Option<Located> {
    let link = links
        .iter()
        .find(|l| l.line == line && col >= l.col_start && col < l.col_end);
    let logical = joined_logical_line_at(lines, row_meta, line, col, inline_code_bg);
    if let Some(link) = link {
        let logical = logical.unwrap_or_else(|| Logical::single(lines, line, col));
        // The other rows of the same link continue it in the logical line.
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for p in &logical.parts {
            for l in links
                .iter()
                .filter(|l| l.line == p.row && l.url == link.url)
            {
                let from = l.col_start.max(p.col);
                let to = l.col_end.min(p.col + p.width);
                if from < to {
                    ranges.push((p.offset + from - p.col, p.offset + to - p.col));
                }
            }
        }
        ranges.sort_unstable();
        let mut range = (logical.col, logical.col.saturating_add(1));
        for &(a, b) in ranges.iter().chain(ranges.iter().rev()) {
            if a <= range.1 && b >= range.0 {
                range = (range.0.min(a), range.1.max(b));
            }
        }
        let kind = LocatedKind::Link(link.url.clone(), range);
        return Some(Located { logical, kind });
    }
    let logical = logical?;
    let kind = match url_spans(&logical.text)
        .into_iter()
        .find(|(from, to, _)| (*from..*to).contains(&logical.col))
    {
        Some((from, to, url)) => LocatedKind::Url(url, (from, to)),
        None => {
            let mut candidates = extract_path_candidates_at_col(&logical.text, logical.col);
            if let Some(code) = &logical.inline_code {
                if !candidates.contains(code) {
                    candidates.insert(0, code.clone());
                }
            }
            if candidates.is_empty() {
                return None;
            }
            LocatedKind::Paths(candidates)
        }
    };
    Some(Located { logical, kind })
}

/// Open what [`locate`] found. Returns true when the click was handled.
pub(crate) fn open_located(
    app: &mut App,
    kind: LocatedKind,
    preview_dir: Option<&std::path::Path>,
    report_unresolved: bool,
) -> bool {
    let candidates = match kind {
        LocatedKind::Link(url, _) | LocatedKind::Url(url, _) => {
            return activate_link_with_preview_dir(app, &url, preview_dir);
        }
        LocatedKind::Paths(candidates) => candidates,
    };

    let (base_cwd, repo_root) = session_paths(app);
    let active_project =
        (!app.active_project.as_os_str().is_empty()).then(|| app.active_project.clone());
    let ctx = PathResolutionContext {
        preview_dir,
        base_cwd: Some(base_cwd.as_path()),
        repo_root: repo_root.as_deref(),
        active_project: active_project.as_deref(),
        allow_git_ls_files: true,
    };

    let mut ambiguous_target: Option<String> = None;
    for cand in &candidates {
        let Some((decoded, _)) = crate::preview::parse_file_target(cand) else {
            continue;
        };
        match crate::preview::resolve_path_lookup(&decoded, &ctx) {
            crate::preview::PathLookup::Found(_) => {
                return activate_link_with_ctx(app, cand, &ctx);
            }
            crate::preview::PathLookup::Ambiguous(_) => {
                if ambiguous_target.is_none() {
                    ambiguous_target = Some(cand.clone());
                }
            }
            crate::preview::PathLookup::NotFound => {}
        }
    }

    if report_unresolved {
        if let Some(amb) = ambiguous_target {
            app.status = tr!("找到多個符合的檔案：{path}", path = amb);
            return true;
        }
        if let Some(path_cand) = candidates.into_iter().find(|c| is_path_like_candidate(c)) {
            app.status = tr!("找不到檔案：{path}", path = path_cand);
            return true;
        }
    }
    false
}

fn line_plain_text(line: &Line<'static>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

pub(crate) fn slice_display_range(s: &str, from: usize, to: usize) -> String {
    let mut out = String::new();
    let mut col = 0usize;
    for ch in s.chars() {
        let w = ch.width().unwrap_or(0);
        if col >= to {
            break;
        }
        if col >= from {
            out.push(ch);
        }
        col += w;
    }
    out
}

/// A logical line rebuilt from the rows it is shown on.
struct Logical {
    text: String,
    /// Display column of the pointed cell within `text`.
    col: usize,
    parts: Vec<Part>,
    /// The contiguous inline-code span around the pointed cell.
    inline_code: Option<String>,
}

/// The piece of a logical line shown on one row.
struct Part {
    row: usize,
    /// Screen column of the piece and its offset in the logical line, both in display columns.
    col: usize,
    offset: usize,
    width: usize,
}

impl Logical {
    fn single(lines: &[Line<'static>], row: usize, col: usize) -> Self {
        let text = lines.get(row).map_or_else(String::new, line_plain_text);
        let part = Part {
            row,
            col: 0,
            offset: 0,
            width: text.width(),
        };
        Self {
            text,
            col,
            parts: vec![part],
            inline_code: None,
        }
    }
}

/// Reconstruct the logical line containing `(line, col)` across soft-wrap continuations,
/// stripping code-block prefixes (`  ▌ `) and padding, or reading a wrapped table cell.
fn joined_logical_line_at(
    lines: &[Line<'static>],
    row_meta: &[crate::markdown::WrapRowMeta],
    line: usize,
    col: usize,
    inline_code_bg: Option<ratatui::style::Color>,
) -> Option<Logical> {
    let default_meta = crate::markdown::WrapRowMeta::default();
    let meta = row_meta.get(line).unwrap_or(&default_meta);

    if !meta.cells.is_empty() {
        let cell = meta
            .cells
            .iter()
            .find(|c| col >= c.col && col < c.col.saturating_add(c.width))?;
        let same = |row: usize| {
            row_meta
                .get(row)?
                .cells
                .iter()
                .find(|c| std::sync::Arc::ptr_eq(&c.text, &cell.text))
        };
        let part = |row: usize| {
            same(row).map(|c| Part {
                row,
                col: c.col,
                offset: c.offset,
                width: c.width,
            })
        };
        let mut parts: Vec<Part> = (0..line).rev().map_while(part).collect();
        parts.reverse();
        parts.extend((line..row_meta.len()).map_while(part));
        return Some(Logical {
            text: cell.text.to_string(),
            col: cell.offset.saturating_add(col - cell.col),
            parts,
            inline_code: inline_code_bg.and_then(|bg| {
                extract_contiguous_inline_code(lines, line, line + 1, line, col, bg)
            }),
        });
    }

    let mut start_row = line;
    while start_row > 0 && row_meta.get(start_row).is_some_and(|m| m.soft_wrap) {
        start_row -= 1;
    }
    let mut end_row = line + 1;
    while end_row < lines.len() && row_meta.get(end_row).is_some_and(|m| m.soft_wrap) {
        end_row += 1;
    }

    let mut joined = String::new();
    let mut joined_w = 0usize;
    let mut joined_col = None;
    let mut parts = Vec::new();

    for r in start_row..end_row {
        let rm = row_meta.get(r).unwrap_or(&default_meta);
        let row_str = line_plain_text(lines.get(r)?);
        let row_w = row_str.width();
        let c_start = rm.content_col_start.min(row_w);
        let c_end = rm.content_col_end.unwrap_or(row_w).min(row_w);
        if r == line {
            if col < c_start || col >= c_end {
                return None;
            }
            joined_col = Some(joined_w + (col - c_start));
        }
        let slice = slice_display_range(&row_str, c_start, c_end);
        parts.push(Part {
            row: r,
            col: c_start,
            offset: joined_w,
            width: slice.width(),
        });
        joined_w += slice.width();
        joined.push_str(&slice);
    }

    let inline_code = inline_code_bg.and_then(|bg| {
        if meta.content_col_start > 0 {
            return None;
        }
        extract_contiguous_inline_code(lines, start_row, end_row, line, col, bg)
    });
    Some(Logical {
        text: joined,
        col: joined_col?,
        parts,
        inline_code,
    })
}

fn extract_contiguous_inline_code(
    lines: &[Line<'static>],
    start_row: usize,
    end_row: usize,
    target_row: usize,
    target_col: usize,
    bg: ratatui::style::Color,
) -> Option<String> {
    // Flatten spans across the logical line, tracking whether each span has inline-code `bg`.
    let mut flat: Vec<(bool, &str)> = Vec::new();
    let mut hit_idx: Option<usize> = None;
    for r in start_row..end_row {
        let Some(l) = lines.get(r) else { continue };
        let mut c = 0usize;
        for span in &l.spans {
            let sw = span.content.width();
            let is_code = span.style.bg == Some(bg);
            if r == target_row && target_col >= c && target_col < c + sw && is_code {
                hit_idx = Some(flat.len());
            }
            flat.push((is_code, span.content.as_ref()));
            c += sw;
        }
    }
    let idx = hit_idx?;
    let mut s = idx;
    while s > 0 && flat.get(s - 1).is_some_and(|(is_c, _)| *is_c) {
        s -= 1;
    }
    let mut e = idx + 1;
    while e < flat.len() && flat.get(e).is_some_and(|(is_c, _)| *is_c) {
        e += 1;
    }
    let text: String = flat
        .get(s..e)
        .unwrap_or(&[])
        .iter()
        .map(|(_, t)| *t)
        .collect();
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub(crate) fn activate_link_with_preview_dir(
    app: &mut App,
    url: &str,
    preview_dir: Option<&std::path::Path>,
) -> bool {
    let (base_cwd, repo_root) = session_paths(app);
    let active_project =
        (!app.active_project.as_os_str().is_empty()).then(|| app.active_project.clone());
    let ctx = PathResolutionContext {
        preview_dir,
        base_cwd: Some(base_cwd.as_path()),
        repo_root: repo_root.as_deref(),
        active_project: active_project.as_deref(),
        allow_git_ls_files: true,
    };
    activate_link_with_ctx(app, url, &ctx)
}

fn activate_link_with_ctx(app: &mut App, url: &str, ctx: &PathResolutionContext<'_>) -> bool {
    if is_local_file_target(url) {
        match crate::preview::FilePreview::open_with_context(url, ctx) {
            Ok(preview) => {
                app.file_preview = Some(preview);
                app.status = tr!("已開啟檔案預覽 (Esc/q 關閉)");
            }
            Err(e) => {
                app.status = e;
            }
        }
        return true;
    }
    open_link_or_copy(app, url)
}

fn is_local_file_target(url: &str) -> bool {
    url.starts_with("file://")
        || (!url.is_empty() && !url.starts_with('#') && !crate::preview::has_uri_scheme(url))
}

/// True when launching a local GUI browser (`xdg-open` / `open`) cannot reach the user's screen
/// (SSH session, or Linux without X11/Wayland display).
fn should_copy_instead_of_open(remote: bool, has_gui_display: bool) -> bool {
    remote || !has_gui_display
}

fn has_gui_display() -> bool {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        true
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
    }
}

pub(crate) fn open_link_or_copy(app: &mut App, url: &str) -> bool {
    if should_copy_instead_of_open(crate::clipboard::is_remote(), has_gui_display()) {
        match write_clipboard(url) {
            Ok(backend) => {
                app.status = tr!(
                    "SSH/無桌面環境無法直接開啟，已複製連結 ({backend})：{url}",
                    backend = backend,
                    url = url
                );
            }
            Err(e) => {
                app.status = tr!("無法開啟連結：{e}", e = e);
            }
        }
        return true;
    }

    match open_external(url) {
        Ok(()) => {
            app.status = tr!("已開啟連結：{url}", url = url);
            true
        }
        Err(e) => {
            if let Ok(backend) = write_clipboard(url) {
                app.status = tr!(
                    "無法直接開啟連結 ({e})，已複製 ({backend})：{url}",
                    e = e,
                    backend = backend,
                    url = url
                );
            } else {
                app.status = tr!("無法開啟連結：{e}", e = e);
            }
            true
        }
    }
}

/// Every `http(s)://` and `file://` URL in `text` as `(start column, end column, URL)`.
pub(crate) fn url_spans(text: &str) -> Vec<(usize, usize, String)> {
    let mut spans = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut starts = Vec::new();
    let mut i = 0usize;
    while i + 7 < chars.len() {
        let s: String = chars.get(i..).unwrap_or(&[]).iter().take(8).collect();
        if s.starts_with("https://") || s.starts_with("http://") || s.starts_with("file://") {
            starts.push(i);
        }
        i += 1;
    }
    for start in starts {
        let mut end = start;
        while end < chars.len() {
            let Some(&ch) = chars.get(end) else { break };
            if ch.is_whitespace()
                || matches!(ch, '"' | '\'' | '<' | '>' | '`')
                || matches!(
                    ch,
                    '，' | '。' | '、' | '；' | '：' | '！' | '？' | '「' | '」' | '（' | '）'
                )
            {
                break;
            }
            end += 1;
        }
        while end > start {
            let Some(&ch) = chars.get(end - 1) else { break };
            if matches!(
                ch,
                '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}' | '\'' | '"'
            ) {
                // Keep closing parenthesis when parentheses are balanced (common in Wikipedia links).
                if matches!(ch, ')' | ']' | '}') {
                    let open = match ch {
                        ')' => '(',
                        ']' => '[',
                        '}' => '{',
                        _ => ' ',
                    };
                    let closes = chars
                        .get(start..end)
                        .unwrap_or(&[])
                        .iter()
                        .filter(|&&c| c == ch)
                        .count();
                    let opens = chars
                        .get(start..end)
                        .unwrap_or(&[])
                        .iter()
                        .filter(|&&c| c == open)
                        .count();
                    if closes <= opens {
                        break;
                    }
                }
                end -= 1;
            } else {
                break;
            }
        }
        if start >= end {
            continue;
        }
        let mut dcol = 0usize;
        let mut from = 0usize;
        let mut to = 0usize;
        for (idx, &ch) in chars.iter().enumerate() {
            if idx == start {
                from = dcol;
            }
            dcol += ch.width().unwrap_or(0);
            if idx + 1 == end {
                to = dcol;
                break;
            }
        }
        if to == 0 {
            // URL extends to end of line
            let mut dc = 0usize;
            for (idx, &ch) in chars.iter().enumerate() {
                if idx == start {
                    from = dc;
                }
                dc += ch.width().unwrap_or(0);
            }
            to = dc;
        }
        let url = chars.get(start..end).unwrap_or(&[]).iter().collect();
        spans.push((from, to, url));
    }
    spans
}

/// Find an http(s) or file URL covering `col` (display column).
#[cfg(test)]
fn url_at_display_col(text: &str, col: usize) -> Option<String> {
    url_spans(text)
        .into_iter()
        .find(|(from, to, _)| col >= *from && col < *to)
        .map(|(_, _, url)| url)
}

fn is_path_delimiter(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '"' | '\''
                | '`'
                | '<'
                | '>'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '「'
                | '」'
                | '『'
                | '』'
                | '（'
                | '）'
                | '，'
                | '。'
                | '、'
                | '；'
                | '：'
                | '！'
                | '？'
                | '“'
                | '”'
                | '‘'
                | '’'
                | '《'
                | '》'
                | '【'
                | '】'
                | '│'
        )
}

/// Extract a candidate path token covering `col` (display column), trimming trailing punctuation.
#[cfg(test)]
fn extract_path_token_at_col(text: &str, col: usize) -> Option<String> {
    extract_path_token_with_end(text, col).map(|(tok, _)| tok)
}

fn extract_path_token_with_end(text: &str, col: usize) -> Option<(String, usize)> {
    let chars: Vec<char> = text.chars().collect();
    let mut dcol = 0usize;
    let hit = chars.iter().enumerate().find_map(|(idx, &ch)| {
        let w = ch.width().unwrap_or(0);
        let matches = col >= dcol && col < dcol + w.max(1);
        dcol += w;
        matches.then_some(idx)
    })?;
    if chars.get(hit).is_some_and(|&c| is_path_delimiter(c)) {
        return None;
    }
    let mut start = hit;
    while start > 0 && !chars.get(start - 1).is_some_and(|&c| is_path_delimiter(c)) {
        start -= 1;
    }
    let mut end = hit + 1;
    while end < chars.len() && !chars.get(end).is_some_and(|&c| is_path_delimiter(c)) {
        end += 1;
    }
    while end > start
        && chars
            .get(end - 1)
            .is_some_and(|&c| matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '\\'))
    {
        end -= 1;
    }
    if start >= end {
        return None;
    }
    let token: String = chars.get(start..end).unwrap_or(&[]).iter().collect();
    (token.contains('/') || token.contains('.')).then_some((token, end))
}

/// Parse trailing ` (lines 1-20)` or ` (line 42)` after a path token into `#L1-L20` / `#L42`.
fn parse_trailing_paren_lines(after: &str) -> Option<String> {
    let rest = after.trim_start();
    let inner = rest.strip_prefix('(')?.split(')').next()?.trim();
    let num_part = inner
        .strip_prefix("lines ")
        .or_else(|| inner.strip_prefix("line "))
        .or_else(|| inner.strip_prefix("Lines "))
        .or_else(|| inner.strip_prefix("Line "))?
        .trim();
    if let Some((a, b)) = num_part.split_once('-') {
        let s: usize = a.trim().trim_start_matches('L').parse().ok()?;
        let e: usize = b.trim().trim_start_matches('L').parse().ok()?;
        if s > 0 && e > 0 {
            return Some(format!("#L{}-L{}", s.min(e), s.max(e)));
        }
    } else {
        let n: usize = num_part.trim_start_matches('L').parse().ok()?;
        if n > 0 {
            return Some(format!("#L{n}"));
        }
    }
    None
}

/// Extract backtick-delimited span at `col` if any (supports paths with spaces in raw text).
fn extract_backtick_span_at_col(text: &str, col: usize) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut dcol = 0usize;
    let hit = chars.iter().enumerate().find_map(|(idx, &ch)| {
        let w = ch.width().unwrap_or(0);
        let matches = col >= dcol && col < dcol + w.max(1);
        dcol += w;
        matches.then_some(idx)
    })?;
    if chars.get(hit) == Some(&'`') {
        return None;
    }
    let open = chars.get(..hit)?.iter().rposition(|&c| c == '`')?;
    let close_rel = chars.get(hit + 1..)?.iter().position(|&c| c == '`')?;
    let close = hit + 1 + close_rel;
    let inner: String = chars.get(open + 1..close).unwrap_or(&[]).iter().collect();
    let trimmed = inner.trim();
    (!trimmed.is_empty() && (trimmed.contains('/') || trimmed.contains('.')))
        .then(|| trimmed.to_string())
}

/// Extract candidate path tokens at `col` in priority order (including `(lines A-B)` and backticks).
pub(crate) fn extract_path_candidates_at_col(text: &str, col: usize) -> Vec<String> {
    let mut out = Vec::new();
    if let Some((tok, end_char_idx)) = extract_path_token_with_end(text, col) {
        let after: String = text.chars().skip(end_char_idx).collect();
        if let Some(frag) = parse_trailing_paren_lines(&after) {
            out.push(format!("{tok}{frag}"));
        }
        out.push(tok);
    }
    if let Some(bt) = extract_backtick_span_at_col(text, col) {
        if !out.contains(&bt) {
            out.push(bt);
        }
    }
    out
}

fn is_path_like_candidate(cand: &str) -> bool {
    let base = cand.split('#').next().unwrap_or(cand);
    let base = match crate::preview::parse_file_target(base) {
        Some((p, _)) => p,
        None => base.to_string(),
    };
    if base.contains('/') && base != "/" {
        return true;
    }
    std::path::Path::new(&base)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            !ext.is_empty() && ext.len() <= 10 && ext.chars().all(|c| c.is_ascii_alphanumeric())
        })
}

/// Find a plain-text or inline-code local file path covering `col` (display column),
/// returning it only if it resolves to an existing regular file under `base_cwd`.
#[cfg(test)]
fn file_path_at_display_col(
    text: &str,
    col: usize,
    base_cwd: Option<&std::path::Path>,
) -> Option<String> {
    extract_path_candidates_at_col(text, col)
        .into_iter()
        .find(|cand| crate::preview::is_existing_local_file(cand, base_cwd))
}

fn open_external(url: &str) -> std::io::Result<()> {
    let clean_target = if let Some(stripped) = url.strip_prefix("file://") {
        let path = stripped.split('#').next().unwrap_or(stripped);
        path.to_string()
    } else {
        url.to_string()
    };

    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", ""]);
        c
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut cmd = std::process::Command::new("xdg-open");

    cmd.arg(&clean_target);
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::null());
    cmd.stderr(std::process::Stdio::null());
    cmd.spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_or_headless_prefers_clipboard_copy_over_gui_open() {
        assert!(should_copy_instead_of_open(true, true));
        assert!(should_copy_instead_of_open(true, false));
        assert!(should_copy_instead_of_open(false, false));
        assert!(!should_copy_instead_of_open(false, true));
    }

    #[test]
    fn local_file_target_detects_plain_and_file_urls_without_web_schemes() {
        assert!(is_local_file_target("file:///tmp/doc.md"));
        assert!(is_local_file_target("/tmp/doc.md"));
        assert!(is_local_file_target("docs/CONFIG.md#L10-L20"));
        assert!(is_local_file_target("src/main.rs:42"));
        assert!(is_local_file_target("README.md:42"));
        assert!(is_local_file_target("Cargo.toml:10-20"));
        assert!(!is_local_file_target("https://example.com/doc.md"));
        assert!(!is_local_file_target("http://localhost:7421"));
        assert!(!is_local_file_target("mailto:test@example.com"));
        assert!(!is_local_file_target("#heading"));
        assert!(!is_local_file_target(""));
    }

    #[test]
    fn file_path_at_display_col_matches_existing_plain_and_backticked_paths() {
        let dir = ertangle_test_support::temp_dir("ertangle-mouse-path");
        let sub = dir.join("docs");
        std::fs::create_dir_all(&sub).expect("create docs dir");
        let doc = sub.join("doc.md");
        std::fs::write(&doc, "line 1\nline 2\nline 3\n").expect("write doc.md");

        // Absolute path wrapped in backticks with `:2` line suffix.
        let abs_line = format!("請看 `{}:2` 內容", doc.display());
        let abs_col = 6; // inside the absolute path
        assert_eq!(
            file_path_at_display_col(&abs_line, abs_col, Some(dir.as_path())).as_deref(),
            Some(format!("{}:2", doc.display()).as_str())
        );

        // Relative path resolved against session base_cwd.
        let rel_line = "check docs/doc.md#L2-L3 now";
        assert_eq!(
            file_path_at_display_col(rel_line, 8, Some(dir.as_path())).as_deref(),
            Some("docs/doc.md#L2-L3")
        );

        // Slashless root-level `file:line` path is not misidentified as a URI scheme.
        let root_doc = dir.join("README.md");
        std::fs::write(&root_doc, "a\nb\nc\n").expect("write README.md");
        let root_line = "see README.md:2 here";
        assert_eq!(
            file_path_at_display_col(root_line, 6, Some(dir.as_path())).as_deref(),
            Some("README.md:2")
        );

        // Nonexistent slash-separated text like `on/off` is not treated as a file link.
        let noise = "toggle on/off or missing/file.md here";
        assert_eq!(
            file_path_at_display_col(noise, 8, Some(dir.as_path())),
            None
        );
        assert_eq!(
            file_path_at_display_col(noise, 20, Some(dir.as_path())),
            None
        );
    }

    #[test]
    fn wrapped_plain_urls_paths_code_blocks_and_table_cells_resolve_on_any_row() {
        let dir = ertangle_test_support::temp_dir("ertangle-wrap-links");
        let sub = dir.join("crates/pkg/src");
        std::fs::create_dir_all(&sub).unwrap();
        let target = sub.join("very_long_module_name.rs");
        std::fs::write(&target, "pub fn ok() {}\n").unwrap();

        let mut app = crate::app::App::new();
        app.active_project = dir.clone();

        // 1. Wrapped plain URL across rows
        let url_src = ["See https://example.com/very/long/url/path/here"];
        let (lines, links, meta) = crate::markdown::Renderer::with_theme(&app.theme)
            .render_and_wrap_with_meta(&url_src, 24, 0);
        assert!(lines.len() >= 2);
        app.md_cache = Some(crate::app::MdCache {
            session: "ses_test".into(),
            stamp: Default::default(),
            raw: false,
            width: 24,
            filter: Default::default(),
            lines,
            links,
            row_meta: meta,
            prefix_raw_len: 0,
            prefix_lines_count: 0,
            prefix_links_count: 0,
            prefix_front_hash: 0,
            prefix_front_len: 0,
            prefix_last_hash: 0,
            prefix_last_len: 0,
        });
        // Click on row 1 (continuation of URL)
        assert!(open_url_at(&mut app, 1, 2, false));
        assert!(app
            .status
            .contains("https://example.com/very/long/url/path/here"));

        // 2. Wrapped code-block path with `  ▌ ` prefix and padding
        let code_src = ["```", "crates/pkg/src/very_long_module_name.rs", "```"];
        let (c_lines, c_links, c_meta) = crate::markdown::Renderer::with_theme(&app.theme)
            .render_and_wrap_with_meta(&code_src, 26, 0);
        assert!(c_lines.len() >= 2);
        app.md_cache.as_mut().unwrap().lines = c_lines;
        app.md_cache.as_mut().unwrap().links = c_links;
        app.md_cache.as_mut().unwrap().row_meta = c_meta;
        app.file_preview = None;
        // Clicking gutter `  ▌ ` (col 1) does not open; clicking content on row 1 (col 6) opens!
        assert!(!open_url_at(&mut app, 1, 1, false));
        assert!(open_url_at(&mut app, 1, 6, false));
        assert_eq!(app.file_preview.as_ref().unwrap().path, target);

        // 3. Wrapped table cell
        let tbl_src = [
            "| File | Note |",
            "| --- | --- |",
            "| crates/pkg/src/very_long_module_name.rs | ok |",
        ];
        let (t_lines, t_links, t_meta) = crate::markdown::Renderer::with_theme(&app.theme)
            .render_and_wrap_with_meta(&tbl_src, 32, 0);
        assert!(t_lines.len() >= 4);
        app.md_cache.as_mut().unwrap().lines = t_lines;
        app.md_cache.as_mut().unwrap().links = t_links;
        app.md_cache.as_mut().unwrap().row_meta = t_meta;
        app.file_preview = None;
        // Row 3 is the 2nd wrapped row of the first body row (after header, sep, body row 0).
        assert!(open_url_at(&mut app, 3, 3, false));
        assert_eq!(app.file_preview.as_ref().unwrap().path, target);
    }

    #[test]
    fn token_extraction_handles_claude_tools_json_cjk_and_spaces_in_inline_code() {
        let line1 = "▸ Read src/a.rs";
        assert_eq!(
            extract_path_token_at_col(line1, 10).as_deref(),
            Some("src/a.rs")
        );

        let line2 = "▸ File crates/x/src/a.rs: {\"k\":1}";
        assert_eq!(
            extract_path_token_at_col(line2, 12).as_deref(),
            Some("crates/x/src/a.rs")
        );

        let line3 = "Update(src/a.rs) and \"src/b.rs:42-60\" and 「src/c.rs」";
        assert_eq!(
            extract_path_token_at_col(line3, 8).as_deref(),
            Some("src/a.rs")
        );
        assert_eq!(
            extract_path_token_at_col(line3, 25).as_deref(),
            Some("src/b.rs:42-60")
        );
        assert_eq!(
            extract_path_token_at_col(line3, 47).as_deref(),
            Some("src/c.rs")
        );

        let line4 = "see src/a.rs (lines 1-20) for details";
        let cands = extract_path_candidates_at_col(line4, 6);
        assert_eq!(cands.first().map(String::as_str), Some("src/a.rs#L1-L20"));

        let line5 = "open `my dir/my file.rs` now";
        let cands5 = extract_path_candidates_at_col(line5, 10);
        assert!(cands5.contains(&"my dir/my file.rs".to_string()));
    }

    #[test]
    fn ctrl_click_opens_on_down_without_selection_and_reports_unresolved() {
        let dir = ertangle_test_support::temp_dir("ertangle-ctrl-click");
        let file = dir.join("src/main.rs");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "fn main() {}\n").unwrap();

        let mut app = crate::app::App::new();
        app.active_project = dir;
        app.view = crate::app::CenterView::Transcript;
        app.transcript_area = ratatui::layout::Rect::new(0, 0, 80, 20);
        app.transcript_total = 1;
        app.transcript_inner_w = 78;
        let lines = vec![Line::raw("open src/main.rs or missing/nope.rs")];
        let meta = vec![crate::markdown::WrapRowMeta::default()];
        app.md_cache = Some(crate::app::MdCache {
            session: "ses_test".into(),
            stamp: Default::default(),
            raw: false,
            width: 80,
            filter: Default::default(),
            lines,
            links: Vec::new(),
            row_meta: meta,
            prefix_raw_len: 0,
            prefix_lines_count: 0,
            prefix_links_count: 0,
            prefix_front_hash: 0,
            prefix_front_len: 0,
            prefix_last_hash: 0,
            prefix_last_len: 0,
        });

        let mut writer = crate::HostRouter::new();
        // Ctrl + Left Down on `src/main.rs` (col 6, row 1 because row 0 is border)
        let ctrl_left = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 7,
            row: 1,
            modifiers: crossterm::event::KeyModifiers::CONTROL,
        };
        handle_mouse(&mut app, &mut writer, ctrl_left).unwrap();
        assert!(app.selection.is_none());
        assert_eq!(app.file_preview.as_ref().unwrap().path, file);

        // Close preview and test Super + Left Down on `missing/nope.rs` (col 24, row 1)
        app.file_preview = None;
        let super_left = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 25,
            row: 1,
            modifiers: crossterm::event::KeyModifiers::SUPER,
        };
        handle_mouse(&mut app, &mut writer, super_left).unwrap();
        assert!(app.selection.is_none());
        assert!(app.file_preview.is_none());
        assert!(app.status.contains("missing/nope.rs"));

        // Ctrl + Right Down (macOS) also triggers
        app.file_preview = None;
        let ctrl_right = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: 7,
            row: 1,
            modifiers: crossterm::event::KeyModifiers::CONTROL,
        };
        handle_mouse(&mut app, &mut writer, ctrl_right).unwrap();
        assert_eq!(app.file_preview.as_ref().unwrap().path, file);
    }

    #[test]
    fn logical_line_joins_table_cells_and_command_output_exactly() {
        let table = [
            "| A | B |",
            "| - | - |",
            "| see src/alpha.rs and then more words to wrap | x |",
            "| src/beta.rs | y |",
        ];
        let (lines, _, meta) =
            crate::markdown::Renderer::new().render_and_wrap_with_meta(&table, 24, 0);
        let joined: Vec<String> = (0..lines.len())
            .filter_map(|row| joined_logical_line_at(&lines, &meta, row, 2, None))
            .map(|l| l.text)
            .filter(|text| !text.starts_with('├'))
            .collect();
        // Every row of the wrapped cell reads back the source text, spaces included, and rows of
        // different table rows are never glued together.
        assert!(joined.len() >= 3, "{joined:?}");
        assert!(joined.iter().all(|t| t == "A"
            || t == "see src/alpha.rs and then more words to wrap"
            || t == "src/beta.rs"));

        let output = [format!(
            "{}see the file at src/very/long/module_name.rs",
            ertangle_core::COMMAND_OUTPUT_MARK
        )];
        let (lines, _, meta) =
            crate::markdown::Renderer::new().render_and_wrap_with_meta(&output, 20, 0);
        assert!(lines.len() >= 2);
        let text = joined_logical_line_at(&lines, &meta, 1, 0, None)
            .unwrap()
            .text;
        assert_eq!(text, "see the file at src/very/long/module_name.rs");
    }

    #[test]
    fn url_and_path_tokens_stop_at_full_width_punctuation() {
        assert_eq!(
            url_at_display_col("見 https://example.com/a。然後", 5).as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(
            extract_path_token_at_col("《src/a.rs》！", 4).as_deref(),
            Some("src/a.rs")
        );
    }
}
