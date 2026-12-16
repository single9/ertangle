//! Mouse event handling and transcript block selection.

use anyhow::Result;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use tr::tr;
use unicode_width::UnicodeWidthChar;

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
                    app.selection = Some((p, p));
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
                    if open_url_at(app, l0, c0) {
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

fn open_url_at(app: &mut App, line: usize, col: usize) -> bool {
    let Some(cache) = &app.md_cache else {
        return false;
    };
    // 1. Prefer exact match against Markdown links (the label text span is directly clickable).
    if let Some(url) = cache
        .links
        .iter()
        .find(|l| l.line == line && col >= l.col_start && col < l.col_end)
        .map(|l| l.url.clone())
    {
        return activate_link(app, &url);
    }

    // 2. Fallback: scan plain text for URLs, then existing local file paths (e.g. `/path/doc.md`, `src/a.rs:42`).
    let Some(rendered) = cache.lines.get(line) else {
        return false;
    };
    let text: String = rendered.spans.iter().map(|s| s.content.as_ref()).collect();
    if let Some(url) = url_at_display_col(&text, col) {
        return activate_link(app, &url);
    }
    let base_cwd = selected_base_cwd(app);
    let Some(path_target) = file_path_at_display_col(&text, col, Some(base_cwd.as_path())) else {
        return false;
    };
    activate_link(app, &path_target)
}

fn selected_base_cwd(app: &App) -> std::path::PathBuf {
    app.selected_id()
        .and_then(|id| app.state.sessions.get(&id))
        .filter(|s| !s.cwd.is_empty())
        .map(|s| std::path::PathBuf::from(&s.cwd))
        .unwrap_or_else(|| app.active_project.clone())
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

fn activate_link(app: &mut App, url: &str) -> bool {
    if is_local_file_target(url) {
        let base_cwd = selected_base_cwd(app);
        match crate::preview::FilePreview::open(url, Some(base_cwd.as_path())) {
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

/// Find an http(s) or file URL covering `col` (display column).
fn url_at_display_col(text: &str, col: usize) -> Option<String> {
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
            if ch.is_whitespace() || matches!(ch, '"' | '\'' | '<' | '>' | '`') {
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
        if col >= from && col < to {
            return Some(chars.get(start..end).unwrap_or(&[]).iter().collect());
        }
    }
    None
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
        )
}

/// Extract a candidate path token covering `col` (display column), trimming trailing punctuation.
fn extract_path_token_at_col(text: &str, col: usize) -> Option<String> {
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
            .is_some_and(|&c| matches!(c, '.' | ',' | ';' | ':' | '!' | '?'))
    {
        end -= 1;
    }
    if start >= end {
        return None;
    }
    let token: String = chars.get(start..end).unwrap_or(&[]).iter().collect();
    (token.contains('/') || token.contains('.')).then_some(token)
}

/// Find a plain-text or inline-code local file path covering `col` (display column),
/// returning it only if it resolves to an existing regular file under `base_cwd`.
fn file_path_at_display_col(
    text: &str,
    col: usize,
    base_cwd: Option<&std::path::Path>,
) -> Option<String> {
    let token = extract_path_token_at_col(text, col)?;
    crate::preview::is_existing_local_file(&token, base_cwd).then_some(token)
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
}
