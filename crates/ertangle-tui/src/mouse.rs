//! Mouse event handling and transcript block selection.

use std::sync::Arc;

use anyhow::Result;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use tr::tr;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{scroll_transcript_lines, App, CenterView, Mode};
use crate::clipboard::write_clipboard;
use crate::hosts::HostRouter;
use crate::logical::Logical;
use crate::markdown::{SourceKind, SourceLine};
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
                crate::menu::dismiss_picker(app);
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
    if app.mode == Mode::Settings {
        crate::settings::handle_mouse(app, writer, mouse);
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
            if app.hosts_area.contains(pos) {
                crate::host_panel::open(app);
                return Ok(());
            }
            if app.bus_badge_area.contains(pos) {
                app.toggle_bus();
                return Ok(());
            }
            if app.jump_area.contains(pos) {
                app.transcript_scroll = None;
                app.selection = None;
                return Ok(());
            }
            // Command line: a click places its cursor. The input box is idle meanwhile, and the
            // hints of the command line lie over it.
            if app.mode.is_command_line()
                && (app.command_area.contains(pos) || app.input_area.contains(pos))
            {
                if let Some(idx) = input_char_index(app, mouse.column, mouse.row, false) {
                    app.input_cursor = idx;
                    app.input_sel = Some((idx, idx));
                    app.selection = None;
                }
                return Ok(());
            }
            // Input box: clicking in `Normal` mode enters input mode; other input modes allow drag-to-select/copy.
            if app.input_area.contains(pos) {
                if app.mode == Mode::Normal {
                    app.start_prompt();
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
                return click_sidebar_row(app, writer, idx);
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
/// Click on a header tab. Only Overview leads anywhere: the other tab is the current view.
fn click_view_tab(app: &mut App, writer: &mut HostRouter, view: CenterView) -> Result<()> {
    if view == CenterView::Transcript && app.view != view {
        crate::commands::execute_command(app, writer, "overview")?;
    }
    Ok(())
}

fn click_sidebar_row(app: &mut App, writer: &mut HostRouter, idx: usize) -> Result<()> {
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
        crate::app::SidebarRow::Blank => return Ok(()),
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
    let on_command_line = app.mode.is_command_line();
    let text = if on_command_line {
        app.command_area
    } else {
        crate::inputbox::text_area(app.input_area)
    };
    if text.width == 0 || text.height == 0 {
        return None;
    }
    let (x0, y0, w, h) = (text.x, text.y, text.width, text.height);
    let inside = column >= x0 && column < x0 + w && row >= y0 && row < y0 + h;
    if !inside && !clamp {
        return None;
    }
    let col = column.saturating_sub(x0).min(w - 1) as usize;
    if on_command_line {
        let shown = crate::inputbox::Row {
            start: app.command_first,
            end: app.input.chars().count(),
            hard: false,
        };
        return Some(crate::inputbox::index_at(&app.input, &[shown], 0, col));
    }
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
    // Below the title and its gap, after the padding column.
    let x0 = area.x + 1;
    let head = crate::draw::view_head(app);
    let y0 = area.y.saturating_add(head);
    let w = app.transcript_inner_w.max(1) as u16;
    // Without the row of the way back to the latest output.
    let h = area
        .height
        .saturating_sub(head)
        .saturating_sub(app.jump_area.height);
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
        for (_, g, w) in crate::columns::graphemes(&span.content) {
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
            buf.push_str(g);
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
    for (_, g, w) in crate::columns::graphemes(s) {
        if col >= to {
            break;
        }
        // A wide character straddling the start still counts as selected.
        if col + w > from {
            out.push_str(g);
        }
        col += w;
    }
    out
}

/// Selected rows that were drawn from one transcript line.
struct SelectedLine<'a> {
    source: Option<&'a Arc<SourceLine>>,
    /// The selected part as shown.
    shown: Vec<String>,
    /// Whether the whole line is selected, not only a part of it.
    full: bool,
}

/// Text of the current mouse selection (center transcript only, excluding sidebars and borders).
/// A line selected in full is copied as its Markdown source, a part of a line as shown.
pub(crate) fn selection_text(app: &App) -> String {
    let (Some(sel), Some(cache)) = (app.selection, &app.md_cache) else {
        return String::new();
    };
    join_selected(&selected_lines(cache, normalize_selection(sel)))
}

/// Group the selected rows by the line they were drawn from. Rows of one wrapped line are joined
/// again, and rows that only add spacing are left out. A table row that wraps into several rows
/// keeps one line for each of them in its shown text.
fn selected_lines(
    cache: &crate::app::MdCache,
    sel: ((usize, usize), (usize, usize)),
) -> Vec<SelectedLine<'_>> {
    let ((l0, _), (l1, _)) = sel;
    let mut out: Vec<SelectedLine<'_>> = Vec::new();
    for i in l0..cache.lines.len().min(l1.saturating_add(1)) {
        let meta = cache.row_meta.get(i);
        if meta.is_some_and(|m| m.spacer) {
            continue;
        }
        let Some((shown, full)) = selected_part(cache, i, sel) else {
            continue;
        };
        let source = meta.and_then(|m| m.source.as_ref());
        let continued = meta.is_some_and(|m| m.soft_wrap);
        match out.last_mut() {
            Some(last) if continued || same_line(last.source, source) => {
                last.full &= full;
                match last.shown.last_mut().filter(|_| continued) {
                    Some(row) => row.push_str(&shown),
                    None => last.shown.push(shown),
                }
            }
            _ => out.push(SelectedLine {
                source,
                shown: vec![shown],
                full,
            }),
        }
    }
    out
}

fn same_line(a: Option<&Arc<SourceLine>>, b: Option<&Arc<SourceLine>>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if Arc::ptr_eq(a, b))
}

/// The selected text of row `i`, and whether the selection leaves nothing of its line out there.
fn selected_part(
    cache: &crate::app::MdCache,
    i: usize,
    ((l0, c0), (l1, c1)): ((usize, usize), (usize, usize)),
) -> Option<(String, bool)> {
    let line = cache.lines.get(i)?;
    let meta = cache.row_meta.get(i);
    let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    // Without the bar or gutter before the text and the padding after it.
    let start = meta.map_or(0, |m| m.content_col_start);
    let end = meta.and_then(|m| m.content_col_end).unwrap_or(usize::MAX);
    let from = if i == l0 { c0.max(start) } else { start };
    let to = if i == l1 {
        c1.saturating_add(1).min(end)
    } else {
        end
    };
    let (from, to) = whole_graphemes(&text, from, to);

    let source = meta.and_then(|m| m.source.as_ref());
    let shares = |row: Option<usize>| {
        let other = row.and_then(|row| cache.row_meta.get(row));
        same_line(source, other.and_then(|m| m.source.as_ref()))
    };
    let blank = |from, to| slice_display(&text, from, to).trim().is_empty();
    let full = blank(start, from)
        && blank(to, end)
        && !(i == l0 && shares(i.checked_sub(1)))
        && !(i == l1 && shares(i.checked_add(1)));
    Some((slice_display(&text, from, to), full))
}

/// Widen `from..to` so that it does not cut a wide character in half.
fn whole_graphemes(text: &str, from: usize, to: usize) -> (usize, usize) {
    let (mut first, mut last) = (from, to);
    let mut col = 0usize;
    for (_, _, width) in crate::columns::graphemes(text) {
        let next = col.saturating_add(width);
        if col < from && from < next {
            first = col;
        }
        if col < to && to < next {
            last = next;
        }
        col = next;
    }
    (first, last)
}

fn join_selected(lines: &[SelectedLine<'_>]) -> String {
    let count = lines.len();
    // Code selected on its own is copied without the fences around it.
    let only_code = lines.iter().enumerate().all(|(i, line)| {
        let last = i.saturating_add(1) == count;
        line.source.is_some_and(|s| {
            s.kind == SourceKind::Code
                && (i == 0 || s.opens.is_none())
                && (last || (s.closes.is_none() && s.empty_after.is_empty()))
        })
    });
    let mut out: Vec<String> = Vec::new();
    // A closing fence is only copied after the one that opens its block.
    let mut open = false;
    for (i, line) in lines.iter().enumerate() {
        let followed = i.saturating_add(1) < count;
        let fenced = line.source.filter(|_| !only_code);
        let opens = fenced.and_then(|s| s.opens.as_ref());
        if let Some(fence) = opens.filter(|_| line.full || i > 0) {
            out.push(fence.clone());
            open = true;
        }
        match line.source.filter(|_| line.full) {
            Some(source) => {
                out.push(source.text.clone());
                open |= source.kind == SourceKind::Fence;
            }
            None => out.extend(line.shown.iter().map(|row| row.trim_end().to_string())),
        }
        let closes = fenced.and_then(|s| s.closes.as_ref());
        if let Some(fence) = closes.filter(|_| line.full || followed) {
            if std::mem::take(&mut open) {
                out.push(fence.clone());
            }
        }
        if let Some(source) = fenced.filter(|_| followed) {
            out.extend(source.empty_after.iter().cloned());
        }
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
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
    /// Shared by the lookups of one click; without it each lookup lists the files itself.
    pub(crate) tracked: Option<&'a crate::preview::TrackedFiles>,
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

/// The directories paths of the selected session are resolved against.
pub(crate) struct SessionDirs {
    cwd: std::path::PathBuf,
    repo_root: Option<std::path::PathBuf>,
    /// The active project, only without a session or when the session belongs to it.
    project: Option<std::path::PathBuf>,
}

impl SessionDirs {
    pub(crate) fn of(app: &App) -> Self {
        let session = app.selected_id().and_then(|id| app.state.sessions.get(&id));
        let active = Some(app.active_project.clone()).filter(|p| !p.as_os_str().is_empty());
        let cwd = session
            .filter(|s| !s.cwd.is_empty())
            .map(|s| std::path::PathBuf::from(&s.cwd));
        let repo_root = session
            .and_then(|s| s.repo_root.as_deref())
            .filter(|r| !r.is_empty())
            .map(std::path::PathBuf::from);
        let project = active.clone().filter(|p| match (&repo_root, &cwd) {
            (Some(root), _) => root == p,
            (None, Some(cwd)) => cwd.starts_with(p),
            (None, None) => true,
        });
        Self {
            cwd: cwd.or(active).unwrap_or_default(),
            repo_root,
            project,
        }
    }

    pub(crate) fn context<'a>(
        &'a self,
        preview_dir: Option<&'a std::path::Path>,
        allow_git_ls_files: bool,
    ) -> PathResolutionContext<'a> {
        PathResolutionContext {
            preview_dir,
            base_cwd: Some(self.cwd.as_path()),
            repo_root: self.repo_root.as_deref(),
            active_project: self.project.as_deref(),
            allow_git_ls_files,
            tracked: None,
        }
    }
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
    /// Offset of the pointed cell in the logical line.
    col: usize,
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

/// Columns of an extremely long line searched on each side of the pointed one.
pub(crate) const HIT_MARGIN: usize = 16 * 1024;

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
            let width = crate::columns::width(needle);
            let (mut seen_bytes, mut col) = (0usize, 0usize);
            text.match_indices(needle).find_map(|(at, _)| {
                col += crate::columns::width(text.get(seen_bytes..at)?);
                seen_bytes = at;
                (col..col + width)
                    .contains(&self.col)
                    .then_some((col, col + width))
            })
        })
    }

    /// `(row, start column, end column)` on screen for a range of the logical line.
    pub(crate) fn spans(&self, (from, to): (usize, usize)) -> Vec<(usize, usize, usize)> {
        self.logical.spans(from..to).collect()
    }
}

/// The logical line at a screen position and the offset of that position in it.
fn logical_at(
    lines: &[Line<'static>],
    row_meta: &[crate::markdown::WrapRowMeta],
    line: usize,
    col: usize,
) -> Option<(Logical, usize)> {
    lines.get(line)?;
    let cells = row_meta.get(line).map(|m| &m.cells);
    let logical = match cells.filter(|c| !c.is_empty()) {
        Some(cells) => {
            let cell = cells
                .iter()
                .find(|c| col >= c.col && col < c.col.saturating_add(c.width))?;
            crate::logical::join_cell(row_meta, line, cell, HIT_MARGIN)
        }
        None => crate::logical::join(lines, row_meta, line..line + 1, HIT_MARGIN),
    };
    let at = logical.offset_of(line, col)?;
    Some((logical, at))
}

/// The range of the whole Markdown link `url` around offset `at`, across its rows.
fn link_range(
    links: &[crate::markdown::LinkTarget],
    logical: &Logical,
    url: &str,
    at: usize,
) -> (usize, usize) {
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for p in &logical.parts {
        for l in links.iter().filter(|l| l.line == p.row && l.url == url) {
            let from = l.col_start.max(p.col);
            let to = l.col_end.min(p.col + p.width);
            if from < to {
                ranges.push((p.offset + from - p.col, p.offset + to - p.col));
            }
        }
    }
    ranges.sort_unstable();
    let mut range = (at, at.saturating_add(1));
    for &(a, b) in ranges.iter().chain(ranges.iter().rev()) {
        if a <= range.1 && b >= range.0 {
            range = (range.0.min(a), range.1.max(b));
        }
    }
    range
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
    let (logical, at) = logical_at(lines, row_meta, line, col)?;
    let link = links
        .iter()
        .find(|l| l.line == line && col >= l.col_start && col < l.col_end);
    let kind = if let Some(link) = link {
        let range = link_range(links, &logical, &link.url, at);
        LocatedKind::Link(link.url.clone(), range)
    } else if let Some((from, to, url)) = url_spans(&logical.text)
        .into_iter()
        .find(|(from, to, _)| (*from..*to).contains(&at))
    {
        LocatedKind::Url(url, (from, to))
    } else {
        let mut candidates = extract_path_candidates_at_col(&logical.text, at);
        // Code blocks have a content end. Their text is not inline code.
        let block = row_meta
            .get(line)
            .is_some_and(|m| m.content_col_end.is_some());
        let code = inline_code_bg
            .filter(|_| !block)
            .and_then(|bg| logical.inline_code(lines, at, bg));
        if let Some(code) = code.filter(|c| !candidates.contains(c)) {
            candidates.insert(0, code);
        }
        if candidates.is_empty() {
            return None;
        }
        LocatedKind::Paths(candidates)
    };
    Some(Located {
        logical,
        col: at,
        kind,
    })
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

    let tracked = crate::preview::TrackedFiles::default();
    open_path_candidates(app, candidates, preview_dir, report_unresolved, &tracked)
}

/// Open the first candidate that names a file.
fn open_path_candidates(
    app: &mut App,
    candidates: Vec<String>,
    preview_dir: Option<&std::path::Path>,
    report_unresolved: bool,
    tracked: &crate::preview::TrackedFiles,
) -> bool {
    let dirs = SessionDirs::of(app);
    let ctx = PathResolutionContext {
        tracked: Some(tracked),
        ..dirs.context(preview_dir, true)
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

pub(crate) fn activate_link_with_preview_dir(
    app: &mut App,
    url: &str,
    preview_dir: Option<&std::path::Path>,
) -> bool {
    // A fragment names a place in the shown document, never something to hand to an opener.
    if let Some(anchor) = url.strip_prefix('#') {
        jump_to_anchor(app, anchor);
        return true;
    }
    let dirs = SessionDirs::of(app);
    activate_link_with_ctx(app, url, &dirs.context(preview_dir, true))
}

fn jump_to_anchor(app: &mut App, anchor: &str) {
    let theme = app.theme.clone();
    let preview = app.file_preview.as_mut();
    app.status = match preview.map(|p| p.scroll_to_anchor(anchor, &theme)) {
        Some(Some(true)) => return,
        Some(Some(false)) => tr!("找不到標題：{anchor}", anchor = anchor),
        _ => tr!("此處無法跳至錨點：{anchor}", anchor = anchor),
    };
}

fn activate_link_with_ctx(app: &mut App, url: &str, ctx: &PathResolutionContext<'_>) -> bool {
    if is_local_file_target(url) {
        match crate::preview::FilePreview::open_with_context(url, ctx) {
            Ok(mut preview) => {
                preview.owner_remote = app.session_is_remote(app.selected_id().as_deref());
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

/// Every `http(s)://` and `file://` URL in `text` as `(start column, end column, URL)`, in one
/// pass over the text.
pub(crate) fn url_spans(text: &str) -> Vec<(usize, usize, String)> {
    let mut spans = Vec::new();
    // The text up to byte `seen` is `col` columns wide.
    let (mut seen, mut col) = (0usize, 0usize);
    for (sep, _) in text.match_indices("://") {
        let Some(head) = text.get(..sep) else {
            continue;
        };
        let Some(scheme) = ["https", "http", "file"]
            .into_iter()
            .find(|s| head.ends_with(s))
        else {
            continue;
        };
        let start = sep - scheme.len();
        if start < seen {
            // Inside the previous URL.
            continue;
        }
        let rest = text.get(start..).unwrap_or("");
        let end = rest
            .find(crate::columns::is_text_delimiter)
            .unwrap_or(rest.len());
        let url = trim_url_end(rest.get(..end).unwrap_or(""));
        col += crate::columns::width(text.get(seen..start).unwrap_or(""));
        let width = crate::columns::width(url);
        spans.push((col, col + width, url.to_string()));
        col += width;
        seen = start + url.len();
    }
    spans
}

/// Drop trailing punctuation, keeping brackets that are balanced (common in Wikipedia links).
fn trim_url_end(mut url: &str) -> &str {
    let count = |c: char| url.matches(c).count();
    let mut extra = [('(', ')'), ('[', ']'), ('{', '}')]
        .map(|(open, close)| (close, count(close).saturating_sub(count(open))));
    while let Some(last) = url.chars().next_back() {
        match extra.iter_mut().find(|(close, _)| *close == last) {
            Some((_, 0)) => break,
            Some((_, n)) => *n -= 1,
            None if ".,;:!?".contains(last) => {}
            None => break,
        }
        url = url.get(..url.len() - last.len_utf8()).unwrap_or("");
    }
    url
}

#[cfg(test)]
fn url_at_display_col(text: &str, col: usize) -> Option<String> {
    url_spans(text)
        .into_iter()
        .find(|(from, to, _)| col >= *from && col < *to)
        .map(|(_, _, url)| url)
}

fn is_path_delimiter(c: char) -> bool {
    crate::columns::is_text_delimiter(c) || "()[]{}".contains(c)
}

/// Extract a candidate path token covering `col` (display column), trimming trailing punctuation.
#[cfg(test)]
fn extract_path_token_at_col(text: &str, col: usize) -> Option<String> {
    extract_path_token_with_end(text, col).map(|(tok, _)| tok)
}

/// The token and the byte offset where it ends.
fn extract_path_token_with_end(text: &str, col: usize) -> Option<(String, usize)> {
    let hit = crate::columns::byte_at(text, col)?;
    let (head, tail) = (text.get(..hit)?, text.get(hit..)?);
    if tail.starts_with(is_path_delimiter) {
        return None;
    }
    let start = head
        .char_indices()
        .rev()
        .find(|(_, c)| is_path_delimiter(*c))
        .map_or(0, |(at, c)| at + c.len_utf8());
    let end = hit + tail.find(is_path_delimiter).unwrap_or(tail.len());
    let token = text
        .get(start..end)?
        .trim_end_matches(['.', ',', ';', ':', '!', '?', '\\']);
    (token.contains('/') || token.contains('.')).then(|| (token.to_string(), start + token.len()))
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
    let hit = crate::columns::byte_at(text, col)?;
    let tail = text.get(hit..)?;
    if tail.starts_with('`') {
        return None;
    }
    let open = text.get(..hit)?.rfind('`')?;
    let close = hit + tail.find('`')?;
    let inner = text.get(open + 1..close)?.trim();
    (!inner.is_empty() && (inner.contains('/') || inner.contains('.'))).then(|| inner.to_string())
}

/// Paths tried inside one token.
const MAX_UNGLUED: usize = 6;

/// The paths around byte `hit` left when prose written against `token` without a space is cut
/// off, longest first: `存到/tmp/a.png了` gives `/tmp/a.png`. Cuts are only made where the text
/// changes between ASCII and other scripts, and callers keep what exists.
fn unglued_paths(token: &str, hit: usize) -> Vec<&str> {
    let changes = |into_ascii: bool| {
        token
            .char_indices()
            .zip(token.chars().skip(1))
            .filter(move |((_, a), b)| a.is_ascii() != into_ascii && b.is_ascii() == into_ascii)
            .map(|((at, a), _)| at + a.len_utf8())
    };
    let starts: Vec<usize> = std::iter::once(0)
        .chain(changes(true))
        .take_while(|start| *start <= hit)
        .collect();
    let mut ends: Vec<usize> = changes(false).filter(|end| *end > hit).collect();
    ends.push(token.len());
    starts
        .iter()
        .flat_map(|start| ends.iter().rev().map(move |end| (*start, *end)))
        // A long token of alternating scripts has too many pairs to look at all.
        .take(256)
        .filter_map(|(start, end)| token.get(start..end))
        .filter(|path| path.len() < token.len() && is_path_like_candidate(path))
        .take(MAX_UNGLUED)
        .collect()
}

/// Extract candidate path tokens at `col` in priority order (including `(lines A-B)` and backticks).
pub(crate) fn extract_path_candidates_at_col(text: &str, col: usize) -> Vec<String> {
    let mut out = Vec::new();
    if let Some((tok, end_char_idx)) = extract_path_token_with_end(text, col) {
        let after = text.get(end_char_idx..).unwrap_or("");
        let frag = parse_trailing_paren_lines(after);
        if let Some(frag) = &frag {
            out.push(format!("{tok}{frag}"));
        }
        let unglued = crate::columns::byte_at(text, col)
            .and_then(|hit| hit.checked_sub(end_char_idx.checked_sub(tok.len())?))
            .map_or_else(Vec::new, |hit| unglued_paths(&tok, hit));
        out.push(tok.clone());
        for path in unglued {
            if let Some(frag) = frag.as_ref().filter(|_| tok.ends_with(path)) {
                out.push(format!("{path}{frag}"));
            }
            out.push(path.to_string());
        }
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

#[cfg(test)]
thread_local! {
    static TEST_OPENED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Drain the URLs "opened" on this thread.
#[cfg(test)]
pub(crate) fn take_test_opened() -> Vec<String> {
    TEST_OPENED.with(|c| std::mem::take(&mut *c.borrow_mut()))
}

/// Tests never start a browser: record the URL instead.
#[cfg(test)]
fn open_external(url: &str) -> std::io::Result<()> {
    TEST_OPENED.with(|c| c.borrow_mut().push(url.to_string()));
    Ok(())
}

#[cfg(not(test))]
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
    fn a_click_lists_each_directory_once() {
        thread_local!(static LISTED: std::cell::RefCell<Vec<std::path::PathBuf>> = Default::default());
        fn lister(dir: &std::path::Path) -> Option<Vec<u8>> {
            LISTED.with(|l| l.borrow_mut().push(dir.to_path_buf()));
            Some(b"docs/note.md\0".to_vec())
        }
        let mut app = crate::tests::sample_app(&[]);
        let text = "目前支援PNG/JPEG與GIF/WebP格式";
        let col = crate::columns::width(text.split("GIF").next().unwrap_or_default());
        let candidates = extract_path_candidates_at_col(text, col);
        assert!(candidates.len() > 2, "{candidates:?}");
        let tracked = crate::preview::TrackedFiles::new(lister);
        assert!(open_path_candidates(
            &mut app, candidates, None, true, &tracked
        ));
        let mut listed = LISTED.with(|l| l.take());
        assert!(!listed.is_empty());
        let runs = listed.len();
        listed.sort();
        listed.dedup();
        assert_eq!(listed.len(), runs);
    }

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
            airy: false,
            session: "ses_test".into(),
            stamp: Default::default(),
            raw: false,
            width: 24,
            filter: Default::default(),
            names: Default::default(),
            day: None,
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
        let mut reached = take_test_opened();
        reached.extend(crate::clipboard::take_test_clipboard());
        assert_eq!(reached, ["https://example.com/very/long/url/path/here"]);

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
            airy: false,
            session: "ses_test".into(),
            stamp: Default::default(),
            raw: false,
            width: 80,
            filter: Default::default(),
            names: Default::default(),
            day: None,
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
            .filter_map(|row| logical_at(&lines, &meta, row, 2))
            .map(|(l, _)| l.text.to_string())
            .filter(|text| !text.starts_with('─'))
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
        let text = logical_at(&lines, &meta, 1, 0).unwrap().0.text.to_string();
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

    #[test]
    fn paths_written_against_prose_are_found_when_they_exist() {
        let dir = ertangle_test_support::temp_dir("glued_paths");
        std::fs::create_dir_all(dir.join("圖片")).unwrap();
        for name in ["shot.png", "圖片/貓咪.png"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let shot = dir.join("shot.png").display().to_string();
        let cat = dir.join("圖片/貓咪.png").display().to_string();
        for (text, needle, path) in [
            (format!("截圖存到{shot}"), "shot", shot.as_str()),
            (format!("截圖存到{shot}了"), "shot", &shot),
            (format!("請見{cat}已更新"), "貓", &cat),
            ("圖在./shot.png裡".to_string(), "shot", "./shot.png"),
            ("請看shot.png".to_string(), "shot", "shot.png"),
            ("圖片/貓咪.png".to_string(), "貓", "圖片/貓咪.png"),
            ("請看shot.png:12這行".to_string(), "shot", "shot.png:12"),
        ] {
            let at = text.find(needle).unwrap();
            let col = crate::columns::width(&text[..at]);
            let found = file_path_at_display_col(&text, col, Some(&dir));
            assert_eq!(found.as_deref(), Some(path), "{text}");
        }
        // The prose itself is not a link.
        let text = format!("截圖存到{shot}了");
        assert_eq!(file_path_at_display_col(&text, 0, Some(&dir)), None);
        assert_eq!(
            extract_path_candidates_at_col("見src/a.rs (lines 1-2)", 4),
            [
                "見src/a.rs#L1-L2",
                "見src/a.rs",
                "src/a.rs#L1-L2",
                "src/a.rs"
            ]
        );
    }

    #[test]
    fn ascii_tokens_have_no_other_reading_and_mixed_ones_only_a_few() {
        assert!(unglued_paths("src/a.rs:12", 3).is_empty());
        let long = "中a/".repeat(200);
        assert!(unglued_paths(&long, long.len() / 2).len() <= MAX_UNGLUED);
    }

    fn located_at(src: &[&str], width: usize, needle: &str) -> Option<Located> {
        let theme = crate::theme::Theme::default();
        let (lines, links, meta) =
            crate::markdown::Renderer::with_theme(&theme).render_and_wrap_with_meta(src, width, 0);
        let (row, col) = lines.iter().enumerate().find_map(|(row, line)| {
            let text = crate::logical::plain_text(line);
            let at = text.find(needle)?;
            Some((row, crate::columns::width(text.get(..at)?)))
        })?;
        locate(&lines, &meta, &links, row, col, Some(theme.surface))
    }

    #[test]
    fn columns_count_graphemes_as_the_screen_does() {
        for prefix in ["\u{26a0}\u{fe0f}", "\u{1f468}\u{200d}\u{1f4bb}"] {
            let text = format!("{prefix} src/a.rs https://e.com/x");
            // Two columns for the emoji and one space.
            assert_eq!(url_spans(&text).first().map(|s| (s.0, s.1)), Some((12, 27)));
            assert_eq!(
                extract_path_token_at_col(&text, 3).as_deref(),
                Some("src/a.rs")
            );
            assert_eq!(slice_display(&text, 3, 11), "src/a.rs");
            let wrapped = crate::markdown::wrap_line(Line::raw(format!("{prefix}ab")), 4);
            assert_eq!(wrapped.len(), 1, "{prefix}");
        }
    }

    #[test]
    fn inline_code_with_spaces_is_found_in_command_output_and_wrapped_cells() {
        let output = format!(
            "{}open `my dir/a file.rs` now",
            ertangle_core::COMMAND_OUTPUT_MARK
        );
        let cell = [
            "| File | N |",
            "| - | - |",
            "| `my long directory name/a file.rs` | x |",
        ];
        for (src, needle, path) in [
            (vec![output.as_str()], "dir/a", "my dir/a file.rs"),
            (cell.to_vec(), "long", "my long directory name/a file.rs"),
        ] {
            let located = located_at(&src, 24, needle).expect(needle);
            let LocatedKind::Paths(candidates) = &located.kind else {
                panic!("not a path");
            };
            assert_eq!(candidates.first().map(String::as_str), Some(path));
        }
    }

    #[test]
    fn urls_end_at_every_full_width_delimiter() {
        for mark in ["』", "《", "》", "【", "】", "“", "”", "‘", "’"] {
            let spans = url_spans(&format!("https://e.com/a{mark}x"));
            assert_eq!(
                spans.first().map(|s| s.2.as_str()),
                Some("https://e.com/a"),
                "{mark}"
            );
        }
    }

    #[test]
    fn paren_line_ranges_and_angle_targets_reject_bad_input() {
        for after in [
            " (line 0)",
            " (lines 0-3)",
            " (lines a-b)",
            " (line x)",
            " (lines )",
        ] {
            assert_eq!(parse_trailing_paren_lines(after), None, "{after}");
        }
        for target in ["<>", "<   >", "<#L1>"] {
            assert_eq!(crate::preview::parse_file_target(target), None, "{target}");
        }
        let theme = crate::theme::Theme::default();
        for src in ["[a](<b c) d", "[a](<b<c>)", "[a](<b> x)"] {
            let (_, links) = crate::markdown::inline_with_links(src, Style::default(), &theme);
            assert!(
                links.iter().all(|l| !l.2.starts_with('<')),
                "{src}: {links:?}"
            );
        }
    }

    #[test]
    fn shortened_paths_never_reach_into_an_unrelated_project() {
        let other = ertangle_test_support::temp_dir("ertangle-other-project");
        std::fs::write(other.join("secret.rs"), "x").unwrap();
        let mine = ertangle_test_support::temp_dir("ertangle-my-project");
        let mut app = crate::tests::sample_app(&["x"]);
        app.active_project = other.clone();
        let id = app.selected_id().unwrap();
        let session = app.state.sessions.get_mut(&id).unwrap();
        session.cwd = mine.display().to_string();
        session.repo_root = Some(mine.display().to_string());
        assert_eq!(
            SessionDirs::of(&app).context(None, true).active_project,
            None
        );
        app.active_project = mine.clone();
        assert_eq!(
            SessionDirs::of(&app).context(None, true).active_project,
            Some(mine.as_path())
        );
    }

    #[test]
    fn ctrl_click_on_an_ambiguous_path_says_so() {
        let dir = ertangle_test_support::temp_dir("ertangle-ambiguous");
        for sub in ["a", "b"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
            std::fs::write(dir.join(sub).join("same.rs"), "x").unwrap();
        }
        for args in [&["init"][..], &["add", "."][..]] {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}");
        }
        let mut app = crate::app::App::new();
        app.active_project = dir;
        let kind = LocatedKind::Paths(vec!["same.rs".into()]);
        assert!(open_located(&mut app, kind, None, true));
        assert!(app.status.contains("same.rs"), "{}", app.status);
        assert!(app.file_preview.is_none());
    }
}
