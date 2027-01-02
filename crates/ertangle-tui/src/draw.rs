//! All rendering functions (layout, header, sessions, transcript, diff, bus, input box).

use std::borrow::Cow;

use super::*;
use crate::prompt_time::{TimeSlot, TimeSlots};
use tr::tr;

/// Braille spinner frames for live thinking indicators.
pub(crate) const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

// Monochrome overlay palette shared by the Help and Settings panels (Linear-style).

/// Current spinner frame, advancing every 120ms so busy redraws animate it.
pub(crate) fn spinner_frame() -> &'static str {
    let idx = (ertangle_core::now_millis() / 120) as usize % SPINNER_FRAMES.len();
    SPINNER_FRAMES.get(idx).copied().unwrap_or("⠋")
}

/// Clear an overlay rectangle and re-apply the active theme's base background/foreground
/// when the theme uses an explicit background (such as `light`), so `Clear` never leaves
/// terminal-default white-on-white or dark holes on top of light themes.
pub(crate) fn clear_overlay(f: &mut TuiFrame, area: Rect, theme: &crate::theme::Theme) {
    crate::hyperlink::occlude(area);
    f.render_widget(ratatui::widgets::Clear, area);
    if theme.bg != Color::Reset {
        f.render_widget(
            Block::default().style(Style::default().fg(theme.text).bg(theme.bg)),
            area,
        );
    }
}

/// Narrowest screen on which the automatic layout docks Flow / Bus instead of overlaying them.
const DOCK_MIN_WIDTH: u16 = 130;

pub(crate) fn draw(f: &mut TuiFrame, app: &mut App) {
    crate::hyperlink::reset();
    crate::hover::validate(app);
    // Paint the whole screen (both bg and base fg) for themes with an explicit background
    // (e.g. `light`); dark presets keep `bg = Reset` so terminal transparency shows through.
    if app.theme.bg != Color::Reset {
        f.render_widget(
            Block::default().style(Style::default().fg(app.theme.text).bg(app.theme.bg)),
            f.area(),
        );
    }
    app.load_cold_hint();
    app.input_inner_w = crate::inputbox::text_width(f.area().width);
    app.command_area = Rect::default();
    let boxed = if app.mode.is_command_line() {
        ""
    } else {
        app.box_text().0
    };
    let input_h = crate::inputbox::height_for(boxed, f.area().width)
        .min(f.area().height.saturating_sub(10).max(3));
    crate::strip::mark_seen_failures(app);
    let strip = crate::strip::entries(app);
    app.airy = f.area().height >= crate::ui::AIRY_MIN_HEIGHT;
    // A tall screen has room for a blank row above the project tabs.
    let header_h = if app.airy { 3 } else { 2 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_h), // projects and quota, then notices or a blank row
            Constraint::Min(6),           // main area
            Constraint::Length(input_h),  // input
            Constraint::Length(1),        // line below the input
            Constraint::Length(1),        // status
        ])
        .split(f.area());

    // Adjust three-column ratios by terminal width: wider sidebars on wide screens, more space for center on narrow screens.
    let w = f.area().width;
    // The transcript has the room to itself until the user asks for Flow / Bus. In the automatic
    // layout a wide screen then docks them beside the transcript instead of covering it.
    let dock = app.bus_overlay
        && !app.layout_pinned
        && app.layout == LayoutMode::Two
        && w >= DOCK_MIN_WIDTH;
    let desired_layout = if dock { LayoutMode::Three } else { app.layout };
    let layout = effective_layout(desired_layout, w);
    app.rendered_layout = layout;
    let right_bus = layout == LayoutMode::Three && (dock || app.right_bus);
    app.bus_visible = right_bus || app.bus_overlay;
    if app.bus_visible {
        app.bus_seen = app.state.messages.len();
    }
    // Clear rects for hidden columns so mouse hits don't match stale positions.
    app.strip_areas.clear();
    app.sessions_area = Rect::default();
    app.picker_area = Rect::default();
    app.picker_list_y = 0;
    app.picker_list_start = 0;
    app.picker_list_rows = 0;
    app.settings_area = Rect::default();
    app.settings_tab_areas.clear();
    app.settings_row_areas.clear();
    app.settings_sub_area = Rect::default();
    app.settings_sub_row_areas.clear();
    app.tab_areas.clear();
    app.view_tab_areas.clear();
    app.panel_dividers.clear();
    app.help_tab_areas.clear();
    app.grid_areas.clear();
    app.tasks_area = Rect::default();
    app.task_rows.clear();

    let (max_l, side_r) = if w >= 140 {
        (41, 46)
    } else if w >= 110 {
        (37, 40)
    } else if w >= 84 {
        (27, 32)
    } else {
        (23, 24)
    };
    let side_l = sidebar_width(app, max_l);
    let header_chunk = chunks.first().copied().unwrap_or(f.area());
    // Where the center column starts its text, past the line dividing it from the session list.
    let center_x = if layout == LayoutMode::Tabs {
        0
    } else {
        side_l
    };
    draw_header(f, header_chunk, app, &strip, center_x);
    let main = chunks.get(1).copied().unwrap_or(f.area());
    let mut bus_area = None;
    let center = match layout {
        LayoutMode::Three => {
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Length(side_l),
                    Constraint::Min(20),
                    Constraint::Length(side_r),
                ])
                .split(main);
            if let Some(&c0) = cols.first() {
                draw_sessions(f, c0, app);
                draw_divider(f, main, c0.right().saturating_sub(1), app.theme.rule, app);
            }
            if let Some(&c2) = cols.get(2) {
                bus_area = Some(c2);
            }
            cols.get(1).copied().unwrap_or(main)
        }
        LayoutMode::Two => {
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(side_l), Constraint::Min(20)])
                .split(main);
            if let Some(&c0) = cols.first() {
                draw_sessions(f, c0, app);
                draw_divider(f, main, c0.right().saturating_sub(1), app.theme.rule, app);
            }
            cols.get(1).copied().unwrap_or(main)
        }
        LayoutMode::Tabs => {
            let rows = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(1)])
                .split(main);
            if let Some(&r0) = rows.first() {
                draw_session_tabs(f, r0, app);
            }
            rows.get(1).copied().unwrap_or(main)
        }
    };

    // Pending approvals and questions must remain visible.
    let has_pending = !banner_permissions(app).is_empty() || !banner_questions(app).is_empty();
    // Before a question: the keys answer an approval, so it has to be the one on screen.
    let approval = crate::approval::current(app);
    let pane = center;
    app.approval.area = Rect::default();
    let center = if has_pending {
        let height = match &approval {
            Some(p) => crate::approval::prepare(app, p, pane),
            None => 1,
        };
        // An expanded prompt covers the pane instead of squeezing it away.
        let expanded = approval.is_some() && app.approval.expanded;
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(height), Constraint::Min(0)])
            .split(pane);
        if let (Some(&r0), false) = (rows.first(), expanded) {
            match &approval {
                Some(p) => crate::approval::draw(f, app, p, r0),
                None => draw_pending_banner(f, r0, app),
            }
        }
        match rows.get(1) {
            Some(&rest) if !expanded => rest,
            _ => pane,
        }
    } else {
        center
    };

    match app.view {
        CenterView::Transcript => draw_transcript(f, center, app),
        CenterView::Diff => draw_diff(f, center, app),
        CenterView::Worktrees => draw_worktrees(f, center, app),
        CenterView::Tasks => crate::tasks::draw_tasks(f, center, app),
        CenterView::Grid => crate::project::draw_grid(f, center, app),
        CenterView::Flow => {
            let model = crate::flow::build_flow_model(app, ertangle_core::now_millis());
            let cursor = app.flow_cursor.min(model.nodes.len().saturating_sub(1));
            let focused = app.sidebar_focus.is_none();
            let gap = view_gap(app);
            if app.flow_list
                || !crate::flow::draw_flow_graph(
                    f, center, &model, cursor, focused, gap, &app.theme,
                )
            {
                crate::flow::draw_flow(f, center, &model, cursor, focused, gap, &app.theme);
            }
        }
    }
    if let Some(p) = approval.filter(|_| app.approval.expanded) {
        crate::approval::draw(f, app, &p, pane);
    }
    if let Some(a) = bus_area {
        let a = right_column(f, a, app);
        if right_bus {
            draw_right_flow_and_bus(f, a, app);
        } else {
            crate::project::draw_project(f, a, app);
        }
    } else if app.bus_overlay {
        let ow = (main.width * 2 / 5).max(30).min(main.width);
        let r = Rect::new(main.x + main.width - ow, main.y, ow, main.height);
        clear_overlay(f, r, &app.theme);
        let r = overlay_column(f, r, app);
        draw_right_flow_and_bus(f, r, app);
    }
    let input_chunk = chunks.get(2).copied().unwrap_or(f.area());
    let status_chunk = chunks.get(4).copied().unwrap_or(f.area());
    draw_input(f, input_chunk, app);
    if let Some(&below) = chunks.get(3) {
        draw_input_bottom(f, below, app);
    }
    if app.mode.is_command_line() {
        draw_command_line(f, status_chunk, app);
    } else {
        draw_status(f, status_chunk, app);
    }
    match app.mode {
        Mode::Menu => draw_menu(f, input_chunk, app),
        Mode::Command => draw_command_hints(f, status_chunk, app),
        // Prompt input starting with `/` is an agent slash command: list the agent's commands while the name is typed.
        Mode::Prompt if app.on_slash_side() && !app.input.trim().contains(char::is_whitespace) => {
            draw_command_hints(f, input_chunk, app)
        }
        Mode::Prompt | Mode::Spawn | Mode::Message => draw_file_suggestions(f, input_chunk, app),
        Mode::Pick
            if matches!(
                app.picker.as_ref().map(|p| &p.stage),
                Some(crate::menu::PickStage::Question { .. })
            ) =>
        {
            draw_question_picker(f, input_chunk, app)
        }
        Mode::Pick => draw_picker(f, app),
        Mode::Help => draw_help(f, app),
        Mode::Settings => draw_settings(f, app),
        Mode::Qr => draw_qr_modal(f, app),
        Mode::Quota => crate::quota::draw(f, app),
        Mode::Ps => crate::ps::draw(f, app),
        Mode::Hosts => crate::host_panel::draw(f, app),
        _ => {}
    }
    if app.file_preview.is_none() {
        // A closed preview must not keep the parser busy.
        crate::highlighting::request(crate::highlighting::Slot::Preview, Default::default());
    }
    if app.file_preview.is_some() {
        crate::preview::draw_preview(f, app);
        crate::hover::paint_preview(app, f.buffer_mut());
    }
    if app.theme.bg != Color::Reset {
        for cell in &mut f.buffer_mut().content {
            if cell.bg == Color::Reset {
                cell.bg = app.theme.bg;
            }
            if cell.fg == Color::Reset {
                cell.fg = app.theme.text;
            }
        }
    }
    crate::hyperlink::flush(f.buffer_mut());
}

/// The screen without its status line, where the key hints of an overlay are shown.
pub(crate) fn overlay_bounds(screen: Rect) -> Rect {
    Rect {
        height: screen.height.saturating_sub(1),
        ..screen
    }
}

/// Helix-style which-key overlay: anchored above-right of the input box, listing next available keys.
pub(crate) fn draw_menu(f: &mut TuiFrame, input_area: Rect, app: &App) {
    let Some((title, items)) = crate::menu::menu_items(&app.menu_path) else {
        return;
    };
    let title = ertangle_core::tr_dyn!(title);
    let labels: Vec<String> = items
        .iter()
        .map(|i| ertangle_core::tr_dyn!(i.label))
        .collect();
    let label_w = labels
        .iter()
        .map(|l| UnicodeWidthStr::width(l.as_str()))
        .max()
        .unwrap_or(10);
    let w = (label_w + 8)
        .max(UnicodeWidthStr::width(title.as_str()) + 6)
        .min(f.area().width as usize) as u16;
    let h = (items.len() as u16 + 2).min(input_area.y);
    let x = f.area().right().saturating_sub(w);
    let area = Rect::new(x, input_area.y.saturating_sub(h), w, h);
    let lines: Vec<Line> = items
        .iter()
        .zip(labels)
        .map(|(i, label)| {
            Line::from(vec![
                Span::styled(
                    format!(" {} ", i.key),
                    Style::default()
                        .fg(app.theme.warn)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(label),
            ])
        })
        .collect();
    clear_overlay(f, area, &app.theme);
    f.render_widget(
        Paragraph::new(lines).block(crate::ui::overlay_block(&app.theme, format!(" {title} "))),
        area,
    );
}

/// Candidates right above `input_area`: ertangle commands and their usage above the command line,
/// the agent's slash commands above the input box.
pub(crate) fn draw_command_hints(f: &mut TuiFrame, input_area: Rect, app: &App) {
    let hints = crate::commands::line_hints(app);
    if hints.is_empty() {
        return;
    }
    let selected = crate::commands::slash_list(app).map(|list| list.selected);
    let max_rows = usize::from(input_area.y.saturating_sub(2)).min(12);
    let (offset, shown) = suggestion_window(selected.unwrap_or(0), hints.len(), max_rows);
    let name_w = hints.iter().map(|(n, _)| n.len()).max().unwrap_or(4);
    let text_w = hints
        .iter()
        .map(|(_, d)| name_w + 2 + UnicodeWidthStr::width(d.as_str()))
        .max()
        .unwrap_or(20);
    let title = if app.on_slash_side() {
        let title = crate::commands::slash_line_title(app);
        match selected {
            Some(sel) if hints.len() > shown => {
                format!("{title}({}/{}) ", sel + 1, hints.len())
            }
            _ => title,
        }
    } else {
        tr!(" ertangle 命令 ")
    };
    // Wide enough for the title so the agent name is never cut.
    let w = (text_w + 4)
        .max(UnicodeWidthStr::width(title.as_str()) + 2)
        .min(f.area().width as usize) as u16;
    // Above the command line it lies over the input box, which must not show at its side.
    let w = if app.mode.is_command_line() {
        f.area().width
    } else {
        w
    };
    let h = shown as u16 + 2;
    let area = Rect::new(f.area().x, input_area.y.saturating_sub(h), w, h);
    let row_w = usize::from(w.saturating_sub(2));
    let lines: Vec<Line> = hints
        .iter()
        .enumerate()
        .skip(offset)
        .take(shown)
        .map(|(i, (n, d))| {
            let name = Span::styled(
                format!("{n:<name_w$}  "),
                Style::default()
                    .fg(app.theme.warn)
                    .add_modifier(Modifier::BOLD),
            );
            // Two mark columns, the name and its gap come before the description.
            let room = row_w.saturating_sub(name_w + 4);
            let desc = Span::styled(
                truncate_width(d, room),
                Style::default().fg(app.theme.label),
            );
            match selected {
                Some(sel) => crate::ui::select_row(vec![name, desc], i == sel, row_w, &app.theme),
                None => Line::from(vec![Span::raw(" "), name, desc]),
            }
        })
        .collect();
    clear_overlay(f, area, &app.theme);
    f.render_widget(
        Paragraph::new(lines).block(crate::ui::overlay_block(&app.theme, title)),
        area,
    );
}

/// The visible window `(offset, shown)` of a suggestion list with `sel` selected.
fn suggestion_window(sel: usize, total: usize, max_rows: usize) -> (usize, usize) {
    let shown = total.min(max_rows);
    let offset = sel
        .saturating_sub(shown / 2)
        .min(total.saturating_sub(shown));
    (offset, shown)
}

/// `@` file-suggestion overlay: anchored above-left of the input box, supporting directory browsing and fuzzy search scrolling.
pub(crate) fn draw_file_suggestions(f: &mut TuiFrame, input_area: Rect, app: &App) {
    let Some((_, cands)) = crate::input::at_candidates(app) else {
        return;
    };
    let total = cands.len();
    let max_rows = (input_area.y.saturating_sub(2) as usize).clamp(1, 12);
    let current_tok = crate::attach::current_at_token(&app.input, app.input_cursor)
        .map(|(_, t)| t)
        .unwrap_or_default();
    let sel = if app.at_sel.0 == current_tok {
        app.at_sel.1.min(total.saturating_sub(1))
    } else {
        0
    };
    let (offset, shown) = suggestion_window(sel, total, max_rows);
    let visible: Vec<(usize, &String)> =
        cands.iter().enumerate().skip(offset).take(shown).collect();
    let text_w = visible
        .iter()
        .map(|(_, c)| UnicodeWidthStr::width(c.as_str()))
        .max()
        .unwrap_or(10);
    let title = if total > shown {
        tr!(" 檔案瀏覽 ({pos}/{total}) ", pos = sel + 1, total = total)
    } else {
        tr!(" 檔案瀏覽 ")
    };
    let title_w = UnicodeWidthStr::width(title.as_str()) + 2;
    let w = (text_w + 6)
        .max(title_w)
        .min(f.area().width as usize)
        .max(42) as u16;
    let h = (shown as u16 + 2).min(input_area.y);
    let area = Rect::new(f.area().x, input_area.y.saturating_sub(h), w, h);
    let lines: Vec<Line> = visible
        .into_iter()
        .map(|(i, c)| {
            crate::ui::select_row(
                vec![Span::raw(c.clone())],
                i == sel,
                usize::from(w.saturating_sub(2)),
                &app.theme,
            )
        })
        .collect();
    clear_overlay(f, area, &app.theme);
    f.render_widget(
        Paragraph::new(lines).block(crate::ui::overlay_block(&app.theme, title)),
        area,
    );
}

/// Puts the first tab under the first character of the overlay title, which has a space before it.
const TAB_INDENT: u16 = 1;

/// Tab labels shown as `1 Label`, `2 Label`, ... with a `━` underline under the active tab.
/// Returns the numbered tab row and the underline indicator row. Overflowing tabs scroll
/// horizontally with `‹` / `›` while keeping `selected` visible.
pub(crate) fn underline_tab_rows(
    labels: &[String],
    selected: usize,
    inner: Rect,
    row_y: u16,
    theme: &crate::theme::Theme,
    mut register: Option<&mut Vec<(Rect, usize)>>,
) -> (Line<'static>, Line<'static>) {
    let item_widths: Vec<usize> = labels
        .iter()
        .enumerate()
        .map(|(i, label)| format!("{} {label}", i + 1).width())
        .collect();
    let total =
        item_widths.iter().sum::<usize>() + item_widths.len().saturating_sub(1).saturating_mul(2);
    let overflow = total.saturating_add(usize::from(TAB_INDENT)) > usize::from(inner.width);
    // When the tabs scroll, the column of the `‹` mark is the indent.
    let indent = if overflow { 0 } else { TAB_INDENT };
    let inner = Rect {
        x: inner.x.saturating_add(indent),
        width: inner.width.saturating_sub(indent),
        ..inner
    };
    let width = inner.width as usize;
    let avail = if overflow {
        width.saturating_sub(2)
    } else {
        width
    };
    let last = labels.len().saturating_sub(1);
    let (lo, hi) = if overflow {
        let selected = selected.min(last);
        let (mut lo, mut hi) = (selected, selected);
        let mut used = item_widths.get(selected).copied().unwrap_or(0);
        loop {
            let next = item_widths
                .get(hi + 1)
                .copied()
                .filter(|w| used + 2 + *w <= avail);
            let prev = lo
                .checked_sub(1)
                .and_then(|i| item_widths.get(i).copied())
                .filter(|w| used + 2 + *w <= avail);
            if let Some(w) = next {
                hi += 1;
                used += 2 + w;
            } else if let Some(w) = prev {
                lo -= 1;
                used += 2 + w;
            } else {
                break;
            }
        }
        (lo, hi)
    } else {
        (0, last)
    };

    let mut spans: Vec<Span<'static>> = vec![Span::raw(" ".repeat(usize::from(indent)))];
    let mut x = inner.x;
    if overflow {
        spans.push(Span::styled(
            if lo > 0 { "‹" } else { " " },
            Style::default().fg(theme.label),
        ));
        x = x.saturating_add(1);
    }
    let mut active: Option<(u16, usize)> = None;
    for (i, label) in labels
        .iter()
        .enumerate()
        .skip(lo)
        .take(hi.saturating_sub(lo).saturating_add(1))
    {
        if i > lo {
            spans.push(Span::raw("  "));
            x = x.saturating_add(2);
        }
        let number = format!("{}", i + 1);
        let w = item_widths.get(i).copied().unwrap_or(0).min(avail);
        if i == selected {
            active = Some((x, w));
            spans.push(Span::styled(
                format!("{number} {label}"),
                Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::styled(number, Style::default().fg(theme.dim)));
            spans.push(Span::raw(" "));
            spans.push(Span::styled(
                label.clone(),
                Style::default().fg(theme.label),
            ));
        }
        if let Some(reg) = register.as_mut() {
            reg.push((Rect::new(x, row_y, w as u16, 1), i));
        }
        x = x.saturating_add(u16::try_from(w).unwrap_or(u16::MAX));
    }
    if overflow {
        let used = x.saturating_sub(inner.x) as usize;
        let pad = width.saturating_sub(used).saturating_sub(1);
        spans.push(Span::raw(" ".repeat(pad)));
        spans.push(Span::styled(
            if hi + 1 < labels.len() { "›" } else { " " },
            Style::default().fg(theme.label),
        ));
    }

    let mut underline: Vec<Span<'static>> = vec![Span::styled(
        "─".repeat(usize::from(indent)),
        Style::default().fg(theme.underline),
    )];
    let before = active
        .map(|(start, _)| start.saturating_sub(inner.x) as usize)
        .unwrap_or(0);
    let active_w = active
        .map(|(_, w)| w)
        .unwrap_or(0)
        .min(width.saturating_sub(before));
    if active.is_some() && active_w > 0 {
        if before > 0 {
            underline.push(Span::styled(
                "─".repeat(before),
                Style::default().fg(theme.underline),
            ));
        }
        underline.push(Span::styled(
            "━".repeat(active_w),
            Style::default().fg(theme.accent),
        ));
        let after = width.saturating_sub(before + active_w);
        if after > 0 {
            underline.push(Span::styled(
                "─".repeat(after),
                Style::default().fg(theme.underline),
            ));
        }
    } else {
        underline.push(Span::styled(
            "─".repeat(width),
            Style::default().fg(theme.underline),
        ));
    }
    (Line::from(spans), Line::from(underline))
}

/// Render a subtle monochrome scrollbar along the right border of an overlay body area.
pub(crate) fn render_overlay_scrollbar(
    f: &mut TuiFrame,
    overlay_area: Rect,
    body_y: u16,
    body_h: u16,
    max_scroll: usize,
    pos: usize,
    theme: &crate::theme::Theme,
) {
    let column = Rect {
        x: overlay_area.x + overlay_area.width.saturating_sub(1),
        y: body_y,
        width: overlay_area.width.min(1),
        height: body_h,
    };
    render_scrollbar(f, column, max_scroll, pos, theme);
}

/// The only scrollbar of the TUI: a thin track with a heavier thumb, one column wide, in the
/// right column of `area`. Nothing is drawn when there is nothing to scroll.
pub(crate) fn render_scrollbar(
    f: &mut TuiFrame,
    area: Rect,
    max_scroll: usize,
    pos: usize,
    theme: &crate::theme::Theme,
) {
    if max_scroll == 0 || area.width == 0 || area.height == 0 {
        return;
    }
    let mut state = ScrollbarState::new(max_scroll.saturating_add(1)).position(pos.min(max_scroll));
    f.render_stateful_widget(
        Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None)
            .track_symbol(Some("│"))
            .track_style(Style::default().fg(theme.border))
            .thumb_symbol("┃")
            .thumb_style(Style::default().fg(theme.label)),
        area,
        &mut state,
    );
}

pub(crate) fn draw_help(f: &mut TuiFrame, app: &mut App) {
    let theme = &app.theme.clone();
    let full = overlay_bounds(f.area());
    let w = full.width.saturating_sub(6).clamp(40, 110);
    let h = full.height.saturating_sub(4).max(8);
    let area = Rect::new(
        full.x + full.width.saturating_sub(w) / 2,
        full.y + full.height.saturating_sub(h) / 2,
        w.min(full.width),
        h.min(full.height),
    );
    let inner = Rect::new(
        area.x.saturating_add(1),
        area.y.saturating_add(1),
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    );
    let inner_w = inner.width as usize;
    let filtered = crate::help::filtered_help_lines(app.help_tab, &app.help_search);
    let key_w = filtered
        .iter()
        .filter(|(title, _, _)| !title)
        .map(|(_, k, _)| UnicodeWidthStr::width(k.as_str()))
        .max()
        .unwrap_or(10)
        .min(18);

    let labels: Vec<String> = (0..crate::help::tab_count())
        .map(crate::help::tab_title)
        .collect();
    let (tab_row, underline_row) = underline_tab_rows(
        &labels,
        app.help_tab,
        inner,
        inner.y,
        theme,
        Some(&mut app.help_tab_areas),
    );
    let mut header_lines: Vec<Line> = vec![tab_row, underline_row];

    let count = crate::help::match_count(&filtered);
    let active = app.help_searching || !app.help_search.is_empty();
    let mut search: Vec<Span<'static>> = vec![Span::styled(
        " /",
        Style::default()
            .fg(if active { theme.text } else { theme.muted })
            .add_modifier(if app.help_searching {
                Modifier::BOLD
            } else {
                Modifier::empty()
            }),
    )];
    if !app.help_search.is_empty() {
        search.push(Span::styled(
            app.help_search.clone(),
            Style::default().fg(theme.text),
        ));
    }
    if app.help_searching {
        search.push(Span::styled("▏", Style::default().fg(theme.text)));
    }
    let left_w: usize = search.iter().map(|s| s.width()).sum();
    let count_text = tr!("  {count} 個結果", count = count);
    let count_w = UnicodeWidthStr::width(count_text.as_str());
    search.push(Span::raw(
        " ".repeat(inner_w.saturating_sub(left_w + count_w)),
    ));
    search.push(Span::styled(count_text, Style::default().fg(theme.muted)));
    header_lines.push(Line::from(search));
    header_lines.push(Line::from(Span::styled(
        "─".repeat(inner_w.max(1)),
        Style::default().fg(theme.rule),
    )));
    header_lines.push(Line::raw(""));

    let mut body_lines: Vec<Line> = Vec::new();
    let mut item_starts: Vec<usize> = Vec::with_capacity(filtered.len());
    if filtered.is_empty() {
        body_lines.push(Line::from(Span::styled(
            tr!(" 沒有符合的說明"),
            Style::default().fg(theme.muted),
        )));
    } else {
        for (is_title, k, d) in filtered {
            item_starts.push(body_lines.len());
            if is_title {
                body_lines.push(Line::from(Span::styled(
                    format!(" {k}"),
                    Style::default()
                        .fg(theme.label)
                        .add_modifier(Modifier::BOLD),
                )));
                body_lines.push(Line::raw(""));
            } else if k.is_empty() {
                body_lines.push(Line::raw(""));
            } else {
                let pad = key_w.saturating_sub(UnicodeWidthStr::width(k.as_str()));
                body_lines.push(Line::from(vec![
                    Span::styled(
                        format!("   {k}{}   ", " ".repeat(pad)),
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(d, Style::default().fg(theme.body)),
                ]));
            }
        }
    }

    let block = crate::ui::overlay_block(theme, tr!(" 說明 "));
    clear_overlay(f, area, &app.theme);
    f.render_widget(block, area);

    let header_h = (header_lines.len() as u16).min(inner.height);
    let header_area = Rect::new(inner.x, inner.y, inner.width, header_h);
    let body_area = Rect::new(
        inner.x,
        inner.y.saturating_add(header_h),
        inner.width,
        inner.height.saturating_sub(header_h),
    );
    f.render_widget(Paragraph::new(header_lines), header_area);

    let body_h = body_area.height as usize;
    let max_scroll = body_lines.len().saturating_sub(body_h);
    let max_item_scroll = item_starts
        .partition_point(|&row| row < max_scroll)
        .min(item_starts.len().saturating_sub(1));
    if app.help_scroll > max_item_scroll {
        app.help_scroll = max_item_scroll;
    }
    let clamped_scroll = item_starts
        .get(app.help_scroll)
        .copied()
        .unwrap_or(0)
        .min(max_scroll);

    f.render_widget(
        Paragraph::new(body_lines).scroll((clamped_scroll as u16, 0)),
        body_area,
    );
    render_overlay_scrollbar(
        f,
        area,
        body_area.y,
        body_area.height,
        max_scroll,
        clamped_scroll,
        theme,
    );
}

/// Strip the `1: ` numbering from a settings tab title so the shared underline tab bar
/// can render the number in its own muted style.
fn settings_tab_label(tab: usize) -> String {
    let title = crate::settings::tab_title(tab);
    match title.split_once(": ") {
        Some((number, rest))
            if !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()) =>
        {
            rest.to_string()
        }
        _ => title,
    }
}

/// Settings panel: displays settings by tab, supporting Tab / 1-9 to switch tabs, Up/Down to select, Left/Right/Enter to adjust.
pub(crate) fn draw_settings(f: &mut TuiFrame, app: &mut App) {
    let theme = &app.theme;
    let Some(s) = app.settings.as_ref() else {
        return;
    };
    let items = s.items();
    let active_tab = items.get(s.cursor).map_or(0, |item| item.tab());
    let tab_items: Vec<(usize, crate::settings::Item)> = items
        .into_iter()
        .enumerate()
        .filter(|(_, item)| item.tab() == active_tab)
        .collect();

    let full = overlay_bounds(f.area());
    let w = full.width.saturating_sub(6).clamp(40, 100);
    let box_w = w.min(full.width);
    let inner_w = box_w.saturating_sub(2) as usize;
    let raw_label_w = tab_items
        .iter()
        .map(|(_, i)| UnicodeWidthStr::width(i.label(s).as_str()))
        .max()
        .unwrap_or(20);
    // Cap label column so long translations never squeeze or push the value column off-screen.
    let label_w = raw_label_w
        .min((inner_w.saturating_mul(55) / 100).max(16))
        .max(12);
    let val_budget = inner_w.saturating_sub(label_w + 6).max(8);

    // Top breathing room below the underline tab bar.
    let mut lines: Vec<Line> = vec![Line::raw("")];
    let mut cursor_line = 0usize;
    // Which item each list line shows; section titles and blanks have none.
    let mut item_lines: Vec<(usize, usize)> = Vec::new();
    let mut first_section = true;
    for (i, item) in tab_items {
        if let Some(title) = item.section() {
            if !first_section {
                lines.push(Line::raw(""));
            }
            first_section = false;
            let sec_start = lines.len();
            let sec_text = truncate_width(&format!(" {title}"), inner_w.max(1));
            lines.push(Line::from(Span::styled(
                sec_text,
                Style::default()
                    .fg(theme.label)
                    .add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::raw(""));
            if i == s.cursor {
                cursor_line = sec_start;
            }
        } else if i == s.cursor {
            cursor_line = lines.len();
        }
        let sel = i == s.cursor;
        item_lines.push((lines.len(), i));
        lines.push({
            let is_project = matches!(s.scope, crate::settings::Scope::Project(_));
            let overridable = item.is_project_overridable();
            let overridden = is_project && overridable && item.is_project_overridden(s);
            let label = truncate_width(&item.label(s), label_w);
            let pad = label_w.saturating_sub(UnicodeWidthStr::width(label.as_str()));
            let raw_val = item.display(s);
            let value = if is_project && !overridable && !item.is_rule_list() {
                tr!("{val} (全域限定)", val = raw_val)
            } else if item.is_toggle() {
                format!("[{raw_val}]")
            } else {
                format!("{raw_val} ▾")
            };
            let badge = if overridden {
                tr!(" [專案]")
            } else {
                String::new()
            };
            let value = truncate_width(
                &value,
                val_budget.saturating_sub(UnicodeWidthStr::width(badge.as_str())),
            );
            let base = if sel {
                theme.selection()
            } else {
                Style::default()
            };
            let val_style = if is_project && !overridable {
                base.fg(theme.muted)
            } else if item.is_toggle() && item.current(s) == "on" {
                // A switch that is on stands out when scanning the list.
                base.fg(theme.accent).add_modifier(Modifier::BOLD)
            } else {
                base.fg(theme.text)
            };
            let mut spans = vec![
                Span::styled(
                    if sel { crate::ui::SELECT_BAR } else { " " },
                    base.fg(theme.accent),
                ),
                Span::styled(format!("  {label}{}  ", " ".repeat(pad)), base),
                Span::styled(value, val_style),
            ];
            if overridden {
                spans.push(Span::styled(badge, base.fg(theme.label)));
            }
            Line::from(spans)
        });
    }

    // Tab bar (2) + list lines + desc divider (1) + desc (3) + borders (2).
    let h = (lines.len() as u16 + 8).min(full.height.saturating_sub(2).max(10).min(full.height));
    let area = Rect::new(
        full.x + full.width.saturating_sub(box_w) / 2,
        full.y + full.height.saturating_sub(h) / 2,
        box_w,
        h,
    );
    let labels: Vec<String> = (0..crate::settings::TAB_COUNT)
        .map(settings_tab_label)
        .collect();
    let tab_inner = Rect::new(
        area.x.saturating_add(1),
        area.y.saturating_add(1),
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    );
    let (tab_row, underline_row) = underline_tab_rows(
        &labels,
        active_tab,
        tab_inner,
        tab_inner.y,
        theme,
        Some(&mut app.settings_tab_areas),
    );

    let title = match &s.scope {
        crate::settings::Scope::Global => tr!(" 設定 [全域 config.toml] "),
        crate::settings::Scope::Project(root) => {
            let name = root
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("project");
            tr!(" 設定 [專案：{name}/.ertangle/config.toml] ", name = name)
        }
    };
    let block = crate::ui::overlay_block(theme, title);
    let inner = block.inner(area);
    clear_overlay(f, area, &app.theme);
    f.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(3),
            Constraint::Length(4),
        ])
        .split(inner);
    let tab_area = chunks.first().copied().unwrap_or(inner);
    let list_area = chunks.get(1).copied().unwrap_or(inner);
    let desc_area = chunks.get(2).copied().unwrap_or(Rect::default());
    f.render_widget(Paragraph::new(vec![tab_row, underline_row]), tab_area);

    let list_h = list_area.height as usize;
    let max_scroll = lines.len().saturating_sub(list_h);
    let scroll_y = if list_h > 0 && max_scroll > 0 {
        cursor_line.saturating_sub(list_h / 2).min(max_scroll)
    } else {
        0
    };
    app.settings_area = area;
    app.settings_row_areas
        .extend(item_lines.into_iter().filter_map(|(line, item)| {
            let offset = line.checked_sub(scroll_y).filter(|&o| o < list_h)?;
            let y = list_area.y.saturating_add(u16::try_from(offset).ok()?);
            Some((Rect::new(list_area.x, y, list_area.width, 1), item))
        }));
    f.render_widget(
        Paragraph::new(lines).scroll((scroll_y as u16, 0)),
        list_area,
    );
    render_overlay_scrollbar(
        f,
        area,
        list_area.y,
        list_area.height,
        max_scroll,
        scroll_y,
        theme,
    );

    if desc_area.height >= 2 {
        let desc = s.item().map(|item| item.description(s)).unwrap_or_default();
        let desc_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(1)])
            .split(desc_area);
        if let Some(&div_rect) = desc_chunks.first() {
            f.render_widget(
                Paragraph::new(Span::styled(
                    "─".repeat(inner_w.max(1)),
                    Style::default().fg(theme.rule),
                )),
                div_rect,
            );
        }
        if let Some(&text_rect) = desc_chunks.get(1) {
            f.render_widget(
                Paragraph::new(format!(" {desc}"))
                    .style(Style::default().fg(theme.body))
                    .wrap(Wrap { trim: true }),
                text_rect,
            );
        }
    }
    if let Some(sub) = &s.sub {
        app.settings_sub_area =
            draw_settings_sub(f, s, sub, area, theme, &mut app.settings_sub_row_areas);
    }
}

/// Settings value-picker list: overlaid on the settings panel with a filter input on the first row.
fn draw_settings_sub(
    f: &mut TuiFrame,
    s: &crate::settings::Settings,
    sub: &crate::settings::Sub,
    panel: Rect,
    theme: &crate::theme::Theme,
    row_areas: &mut Vec<(Rect, usize)>,
) -> Rect {
    let Some(item) = s.item() else {
        return Rect::default();
    };
    let screen = overlay_bounds(f.area());
    let all = s.sub_visible();
    let w = panel.width.saturating_sub(8).clamp(30, 80);
    // Filter row (1) + divider (1) + items + borders (2).
    let h = (all.len() as u16 + 4)
        .clamp(6, panel.height.max(6))
        .min(screen.height);
    let area = Rect::new(
        panel.x + panel.width.saturating_sub(w) / 2,
        panel.y + 1,
        w.min(screen.width),
        h,
    );
    let inner_w = area.width.saturating_sub(2) as usize;
    let rows = h.saturating_sub(4) as usize;
    let max_scroll = all.len().saturating_sub(rows);
    let top = sub
        .cursor
        .saturating_sub(rows.saturating_sub(1))
        .min(max_scroll);
    let cur = item.display(s);
    // The theme picker previews rows live, so mark the saved theme rather than the preview.
    let saved_theme = (item == crate::settings::Item::Theme).then(|| s.saved_theme_name());
    let mut lines: Vec<Line> = vec![
        Line::from(vec![
            Span::styled(
                if s.picker_accepts_text() {
                    tr!(" 輸入或過濾：")
                } else if item.is_list() && !item.has_picker() {
                    tr!(" 新增或過濾：")
                } else {
                    tr!(" 過濾：")
                },
                Style::default().fg(theme.muted),
            ),
            Span::styled(sub.filter.clone(), Style::default().fg(theme.text)),
            Span::styled("▏", Style::default().fg(theme.text)),
        ]),
        Line::from(Span::styled(
            "─".repeat(inner_w.max(1)),
            Style::default().fg(theme.rule),
        )),
    ];
    if all.is_empty() {
        lines.push(Line::from(Span::styled(
            if item.is_list() && !item.has_picker() {
                if item.is_rule_list() {
                    tr!(" (沒有規則，輸入文字後按 Enter 新增)")
                } else {
                    tr!(" (清單是空的，輸入文字後按 Enter 新增)")
                }
            } else {
                tr!(" (沒有符合的項目)")
            },
            Style::default().fg(theme.muted),
        )));
    }
    for (i, (value, label)) in all.iter().enumerate().skip(top).take(rows) {
        let is_current = s
            .picker_mark(value)
            .unwrap_or_else(|| saved_theme.map_or(*label == cur, |saved| value == saved));
        let mark = if is_current { "●" } else { " " };
        let style = if i == sub.cursor {
            theme.selection().fg(theme.text)
        } else {
            Style::default().fg(theme.body)
        };
        // Below the border, the filter row and the divider.
        let y = area
            .y
            .saturating_add(u16::try_from(lines.len() + 1).unwrap_or(u16::MAX));
        if y < area.bottom().saturating_sub(1) {
            row_areas.push((Rect::new(area.x.saturating_add(1), y, inner_w as u16, 1), i));
        }
        let bar = if i == sub.cursor {
            crate::ui::SELECT_BAR
        } else {
            " "
        };
        let mut spans = vec![
            Span::styled(bar, style.fg(theme.accent)),
            Span::styled(format!("{mark} "), style),
        ];
        let swatch = s.picker_swatch(value, theme);
        if !swatch.is_empty() {
            let color = |c| Span::styled("██", Style::default().fg(c));
            spans.extend(swatch.into_iter().map(color));
            spans.push(Span::styled(" ", style));
        }
        spans.push(Span::styled(label.clone(), style));
        lines.push(Line::from(spans));
    }
    let loading = item == crate::settings::Item::Model && s.loading_models_pub();
    let title = if let Some(title) = s.picker_title() {
        title
    } else {
        tr!(
            " {item}{loading} ",
            item = item.label(s),
            loading = if loading {
                tr!("(載入中…)")
            } else {
                String::new()
            }
        )
    };
    clear_overlay(f, area, theme);
    f.render_widget(
        Paragraph::new(lines).block(crate::ui::overlay_block(theme, title)),
        area,
    );
    render_overlay_scrollbar(
        f,
        area,
        area.y.saturating_add(3),
        rows as u16,
        max_scroll,
        top,
        theme,
    );
    area
}

/// Render the Web UI QR Code popup.
pub(crate) fn draw_qr_modal(f: &mut TuiFrame, app: &App) {
    let Some(modal) = app.qr_modal.as_ref() else {
        return;
    };
    let full = overlay_bounds(f.area());
    let url_label = tr!("連線網址：");
    let (hint_text, hint_color) = if let Some(pairing) = &modal.pairing {
        match pairing.remaining() {
            Some(left) => {
                let secs = left.as_secs();
                (
                    tr!(
                        "剩 {m}:{s} 有效，限用一次",
                        m = secs / 60,
                        s = format!("{:02}", secs % 60)
                    ),
                    if modal.copied {
                        app.theme.success
                    } else {
                        app.theme.muted
                    },
                )
            }
            None => (tr!("配對連結已過期"), app.theme.warn),
        }
    } else if modal.copied {
        (tr!("已複製網址到剪貼簿"), app.theme.success)
    } else {
        (String::new(), app.theme.muted)
    };
    let qr_w = modal
        .qr_lines
        .first()
        .map_or(30, |l| UnicodeWidthStr::width(l.as_str())) as u16;
    let url_w = (UnicodeWidthStr::width(url_label.as_str())
        + UnicodeWidthStr::width(modal.url.as_str())) as u16;
    let hint_w = UnicodeWidthStr::width(hint_text.as_str()) as u16;
    let w = qr_w
        .max(url_w)
        .max(hint_w)
        .saturating_add(6)
        .clamp(36, 90)
        .min(full.width);
    let h = (modal.qr_lines.len() as u16 + 6).min(full.height);
    let area = Rect::new(
        full.x + full.width.saturating_sub(w) / 2,
        full.y + full.height.saturating_sub(h) / 2,
        w,
        h,
    );

    clear_overlay(f, area, &app.theme);
    let block = crate::ui::overlay_block(&app.theme, format!(" {} ", modal.title));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let mut lines = Vec::new();
    lines.push(Line::from(vec![
        Span::styled(url_label, Style::default().fg(app.theme.label)),
        Span::styled(
            modal.url.clone(),
            Style::default()
                .fg(app.theme.warn)
                .add_modifier(Modifier::UNDERLINED),
        ),
    ]));
    lines.push(Line::from(""));
    for line in &modal.qr_lines {
        lines.push(Line::from(Span::styled(
            line.clone(),
            Style::default().fg(Color::Black).bg(Color::White),
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        hint_text,
        Style::default().fg(hint_color),
    )));

    let para = Paragraph::new(lines).alignment(ratatui::layout::Alignment::Center);
    f.render_widget(para, inner);
}

/// Centered list picker (agent / model), with a filter input on the first row.
pub(crate) fn draw_picker(f: &mut TuiFrame, app: &mut App) {
    // Resolved before borrowing the picker mutably; used by the empty Here-scope hint.
    let scope_project = app
        .effective_project_scope()
        .unwrap_or_else(|| crate::app::project_name(&app.home_project, &[]));
    let Some(p) = app.picker.as_mut() else { return };
    p.poll_pending();
    let loading = p.loading;
    let p = &*p;
    let vis = p.visible();
    let is_resume = matches!(p.stage, crate::menu::PickStage::Resume);
    let is_project = matches!(p.stage, crate::menu::PickStage::Project);
    let is_wide = is_resume
        || is_project
        || matches!(
            p.stage,
            crate::menu::PickStage::MovePrompt(_)
                | crate::menu::PickStage::ConfirmResumePrompt { .. }
                | crate::menu::PickStage::LimitReached { .. }
                | crate::menu::PickStage::NoSessionPrompt { .. }
                | crate::menu::PickStage::ConfirmStartupProject { .. }
        );
    let screen = overlay_bounds(f.area());
    let max_w = if is_wide { 96 } else { 72 };
    let w = max_w.min(screen.width.saturating_sub(2));
    let extra_h: u16 = if is_resume { 5 } else { 4 };
    // Place model query issues (e.g. agy not logged in) below the input box and wrap them so they stay visible regardless of list length.
    let warn_lines: Vec<String> = p
        .load_error
        .as_deref()
        .filter(|_| !loading)
        .map(|err| wrap_display(&format!("⚠ {err}"), w.saturating_sub(4) as usize))
        .unwrap_or_default();
    let warn_h = warn_lines.len() as u16;
    let h = (vis.len() as u16 + extra_h + warn_h)
        .clamp(6, 18 + warn_h)
        .min(screen.height);
    let area = Rect::new(
        screen.x + (screen.width.saturating_sub(w)) / 2,
        screen.y + (screen.height.saturating_sub(h)) / 3,
        w,
        h,
    );
    let mut lines = Vec::new();
    if is_resume {
        let here_active = p.resume_scope == crate::menu::ResumeScope::Here;
        let here_style = if here_active {
            Style::default()
                .fg(app.theme.badge_fg(app.theme.accent))
                .bg(app.theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(app.theme.muted)
        };
        let all_style = if !here_active {
            Style::default()
                .fg(app.theme.badge_fg(app.theme.accent))
                .bg(app.theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(app.theme.muted)
        };
        lines.push(Line::from(vec![
            Span::styled(format!(" [ {} ] ", tr!("本專案")), here_style),
            Span::raw(" "),
            Span::styled(format!(" [ {} ] ", tr!("全部專案")), all_style),
        ]));
    }
    let cur = p.filter_cursor.min(p.filter.chars().count());
    let before: String = p.filter.chars().take(cur).collect();
    let after: String = p.filter.chars().skip(cur).collect();
    let mut input_line = vec![
        Span::styled("> ", Style::default().fg(app.theme.accent)),
        Span::raw(before),
        Span::styled("▏", Style::default().fg(app.theme.accent)),
        Span::raw(after),
    ];
    if p.filter.is_empty() {
        input_line.push(Span::styled(
            p.placeholder(),
            Style::default().fg(app.theme.muted),
        ));
    }
    lines.push(Line::from(input_line));
    for l in warn_lines {
        lines.push(Line::from(Span::styled(
            format!(" {l}"),
            Style::default().fg(app.theme.warn),
        )));
    }
    let header_lines = if is_resume { 2 } else { 1 } + warn_h;
    let room = h.saturating_sub(header_lines + 2) as usize;
    let start = p.cursor.saturating_sub(room.saturating_sub(1));
    let home = std::env::var("HOME").ok();
    for (i, (label, value)) in vis.iter().enumerate().skip(start).take(room) {
        let sel = i == p.cursor;
        let prefix = match &p.stage {
            crate::menu::PickStage::Question {
                multi_select: true,
                selected,
                ..
            } => {
                if selected.contains(value) {
                    "[x] "
                } else {
                    "[ ] "
                }
            }
            _ => "",
        };
        let row_inner = usize::from(w.saturating_sub(2));
        if let Some(row) = p.project_rows.get(value).filter(|_| is_project) {
            // Inner width minus the two mark columns.
            let row_w = row_inner.saturating_sub(2);
            let spans = project_row_spans(row, row_w, home.as_deref(), &app.theme);
            lines.push(crate::ui::select_row(spans, sel, row_inner, &app.theme));
            continue;
        }
        lines.push(crate::ui::select_row(
            vec![Span::raw(format!("{prefix}{label}"))],
            sel,
            row_inner,
            &app.theme,
        ));
    }
    if loading {
        lines.push(Line::from(Span::styled(
            tr!("  載入可用 model 中…"),
            Style::default().fg(app.theme.muted),
        )));
    }
    if vis.is_empty() && !loading {
        let empty_msg =
            if is_resume && p.resume_scope == crate::menu::ResumeScope::Here && p.filter.is_empty()
            {
                tr!(
                    "{project} 沒有已結束的 session；按 Tab 切換至全部專案",
                    project = scope_project
                )
            } else if p.filter.is_empty() {
                tr!("(沒有選項)")
            } else {
                tr!("Enter 使用自訂值：{value}", value = p.filter)
            };
        lines.push(Line::from(Span::styled(
            empty_msg,
            Style::default().fg(app.theme.muted),
        )));
    }
    clear_overlay(f, area, &app.theme);
    let total = vis.len();
    let overflow = total > room;
    let shown = total.saturating_sub(start).min(room);
    let title = if overflow {
        format!(" {} {}–{}/{total} ", p.title, start + 1, start + shown)
    } else if total > 0 {
        format!(" {} ({total}) ", p.title)
    } else {
        format!(" {} ", p.title)
    };
    let block = crate::ui::overlay_block(&app.theme, title);
    f.render_widget(Paragraph::new(lines).block(block), area);
    if overflow {
        let list_y = area.y + 1 + header_lines;
        let height = (room as u16).min(area.height.saturating_sub(1 + header_lines + 1));
        render_overlay_scrollbar(
            f,
            area,
            list_y,
            height,
            total.saturating_sub(room),
            start,
            &app.theme,
        );
    }
    // Record the overlay geometry so mouse clicks can hit-test picker rows.
    app.picker_area = area;
    app.picker_list_y = area.y + 1 + header_lines;
    app.picker_list_start = start;
    app.picker_list_rows = shown;
}

/// Display-column width of the name column in project picker rows.
const PROJECT_NAME_W: usize = 24;
/// Display-column width of the live/total count badge in project picker rows.
const PROJECT_BADGE_W: usize = 13;

/// Truncate `s` to `w` display columns (with `…`) and right-pad with spaces to exactly `w`.
pub(crate) fn pad_width(s: &str, w: usize) -> String {
    if w == 0 {
        return String::new();
    }
    let mut out = crate::app::truncate_width(s, w);
    let used = UnicodeWidthStr::width(out.as_str());
    out.push_str(&" ".repeat(w.saturating_sub(used)));
    out
}

/// Replace a leading `home` directory with `~` (e.g. `/home/u/dev/x` → `~/dev/x`).
pub(crate) fn tilde_path(path: &str, home: Option<&str>) -> String {
    let Some(home) = home
        .map(|h| h.trim_end_matches('/'))
        .filter(|h| !h.is_empty())
    else {
        return path.to_string();
    };
    match path.strip_prefix(home) {
        Some("") => "~".to_string(),
        Some(rest) if rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_string(),
    }
}

/// Shorten `s` to at most `max` display columns by replacing its middle with `…`,
/// keeping both the head and the (usually more informative) tail.
pub(crate) fn middle_truncate(s: &str, max: usize) -> String {
    use unicode_width::UnicodeWidthChar;
    if UnicodeWidthStr::width(s) <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let budget = max.saturating_sub(1);
    let head_budget = budget / 2;
    let tail_budget = budget.saturating_sub(head_budget);
    let mut head = String::new();
    let mut used = 0usize;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if used.saturating_add(cw) > head_budget {
            break;
        }
        used = used.saturating_add(cw);
        head.push(c);
    }
    let mut tail: Vec<char> = Vec::new();
    let mut used = 0usize;
    for c in s.chars().rev() {
        let cw = c.width().unwrap_or(0);
        if used.saturating_add(cw) > tail_budget {
            break;
        }
        used = used.saturating_add(cw);
        tail.push(c);
    }
    let tail: String = tail.into_iter().rev().collect();
    format!("{head}…{tail}")
}

/// Styled columns for one project picker row, fitted to `width` display columns:
/// active mark, color dot, bold name, count badge, and a dimmed `~/`-shortened path.
/// Column widths depend only on `width`, so rows with ASCII and CJK names align.
pub(crate) fn project_row_spans(
    row: &crate::menu::ProjectRow,
    width: usize,
    home: Option<&str>,
    theme: &crate::theme::Theme,
) -> Vec<Span<'static>> {
    // Fixed leading columns: "✓ " + "● ".
    const LEAD_W: usize = 4;
    let rest = width.saturating_sub(LEAD_W);
    // Narrow terminals: keep the name readable first, then the badge, then the path.
    let name_w = rest
        .saturating_sub(PROJECT_BADGE_W + 1)
        .clamp(rest.min(6), PROJECT_NAME_W);
    let badge_w = rest.saturating_sub(name_w + 1).min(PROJECT_BADGE_W);
    let path_w = rest.saturating_sub(name_w + 1 + badge_w + 1);

    let all = row.path.is_empty();
    let dot_color = if all {
        theme.accent
    } else {
        theme.project_color(crate::app::project_color_index(&row.path))
    };
    let mut name_style = Style::default().add_modifier(Modifier::BOLD);
    if all {
        name_style = name_style.fg(theme.accent);
    }
    let (badge, badge_style) = if row.live > 0 {
        (
            format!("{} live / {}", row.live, row.total),
            Style::default().fg(theme.success),
        )
    } else {
        (format!("({})", row.total), Style::default().fg(theme.muted))
    };

    let mut spans = vec![
        Span::styled(
            if row.active { "✓ " } else { "  " },
            Style::default().fg(theme.success),
        ),
        Span::styled("● ", Style::default().fg(dot_color)),
        if let Some(host) = &row.host {
            let tag = format!(" @{host}");
            let tag_w = UnicodeWidthStr::width(tag.as_str());
            let name_budget = name_w.saturating_sub(tag_w).max(1);
            let shown_name = truncate_width(&row.name, name_budget);
            let combined = format!("{shown_name}{tag}");
            Span::styled(pad_width(&combined, name_w), name_style)
        } else {
            Span::styled(pad_width(&row.name, name_w), name_style)
        },
    ];
    if badge_w > 0 {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(pad_width(&badge, badge_w), badge_style));
    }
    if path_w > 0 && !all {
        let path = middle_truncate(&tilde_path(&row.path, home), path_w);
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            pad_width(&path, path_w),
            Style::default().fg(theme.muted),
        ));
    }
    spans
}

/// Wrap text by display width (CJK counts as 2 columns); preserves existing newlines.
fn wrap_display(text: &str, width: usize) -> Vec<String> {
    use unicode_width::UnicodeWidthChar;
    let width = width.max(2);
    let mut out = Vec::new();
    for raw in text.lines() {
        let mut cur = String::new();
        let mut w = 0;
        for ch in raw.chars() {
            let cw = ch.width().unwrap_or(0);
            if w + cw > width {
                out.push(std::mem::take(&mut cur));
                w = 0;
            }
            cur.push(ch);
            w += cw;
        }
        out.push(cur);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// Question picker: multiline header (header + full question + hint), dim option descriptions below, and custom answer row.
fn draw_question_picker(f: &mut TuiFrame, input_area: Rect, app: &App) {
    use crate::app::TranscriptFilter;
    use crate::menu::PickStage;
    let Some(p) = app.picker.as_ref() else { return };
    let PickStage::Question {
        multi_select,
        selected,
        questions,
        index,
        custom_mode,
        custom_text,
        custom_cursor,
        scroll: user_scroll,
        scroll_max,
        ..
    } = &p.stage
    else {
        return;
    };
    let Some(q) = questions.get(*index) else {
        return;
    };
    let w = input_area.width;
    let inner_w = w.saturating_sub(4) as usize;
    let dim = Style::default().fg(app.theme.muted);
    let mut q_lines: Vec<Line> = Vec::new();
    if let Some(h) = q.header.as_deref().filter(|h| !h.is_empty()) {
        for l in wrap_display(h, inner_w) {
            q_lines.push(Line::from(Span::styled(
                l,
                Style::default()
                    .fg(app.theme.warn)
                    .add_modifier(Modifier::BOLD),
            )));
        }
    }
    for l in wrap_display(&q.question, inner_w) {
        q_lines.push(Line::from(l));
    }
    let mut lines: Vec<Line> = vec![Line::from("")];
    let mut cursor_line = lines.len();
    let mut custom_cursor_at: Option<(usize, (usize, usize))> = None;
    let n_opts = p.items.len();
    for (i, opt) in q.options.iter().enumerate() {
        let sel = i == p.cursor && !*custom_mode;
        if sel {
            cursor_line = lines.len();
        }
        let mark = if *multi_select {
            if selected.contains(&opt.label) {
                "[x] "
            } else {
                "[ ] "
            }
        } else {
            ""
        };
        lines.push(crate::ui::select_row(
            vec![Span::raw(format!("{}. {mark}{}", i + 1, opt.label))],
            sel,
            inner_w,
            &app.theme,
        ));
        if let Some(d) = opt.description.as_deref().filter(|d| !d.is_empty()) {
            for l in wrap_display(d, inner_w.saturating_sub(5)) {
                lines.push(Line::from(Span::styled(format!("     {l}"), dim)));
            }
        }
    }
    if q.custom {
        let sel = p.cursor == n_opts || *custom_mode;
        if sel {
            cursor_line = lines.len();
        }
        let num = if n_opts < 9 {
            format!("{}. ", n_opts + 1)
        } else {
            String::new()
        };
        lines.push(crate::ui::select_row(
            vec![Span::raw(format!("{num}{}", tr!("✎ 自訂答案…")))],
            sel,
            inner_w,
            &app.theme,
        ));
        if *custom_mode {
            // Wrap the answer into rows so a long text keeps the cursor visible.
            let rows = crate::inputbox::rows(custom_text, inner_w.saturating_sub(7).max(2));
            custom_cursor_at = Some((
                lines.len(),
                crate::inputbox::cursor_pos(custom_text, &rows, *custom_cursor),
            ));
            for (i, row) in rows.iter().enumerate() {
                let prefix = if i == 0 { "     > " } else { "       " };
                lines.push(Line::from(vec![
                    Span::styled(prefix, Style::default().fg(app.theme.accent)),
                    Span::raw(crate::inputbox::row_text(custom_text, *row)),
                ]));
            }
        }
    }
    // Anchored directly above the input box, growing upward up to half the screen height so it never covers the whole transcript.
    let avail = input_area.y.saturating_sub(f.area().y);
    let layout = question_layout(f.area().height, avail, q_lines.len(), lines.len());
    let h = layout.height;
    if h < 3 {
        return;
    }
    let area = Rect::new(input_area.x, input_area.y.saturating_sub(h), w, h);
    let block = crate::ui::overlay_block(&app.theme, format!(" {} ", p.title));
    let inner = block.inner(area);
    clear_overlay(f, area, &app.theme);
    f.render_widget(block, area);

    // Question text: scrolled only by the user (PgUp/PgDn), never by the option cursor.
    let q_text_rows = layout.question_text_rows();
    let q_total = q_lines.len();
    let q_max = q_total.saturating_sub(q_text_rows);
    scroll_max.set(u16::try_from(q_max).unwrap_or(u16::MAX));
    let q_scroll = (*user_scroll as usize).min(q_max);
    let mut y = inner.y;
    let q_rect = Rect::new(inner.x, y, inner.width, to_u16(q_text_rows));
    f.render_widget(
        Paragraph::new(q_lines).scroll((to_u16(q_scroll), 0)),
        q_rect,
    );
    y = y.saturating_add(q_rect.height);
    if layout.indicator {
        let shown = q_scroll.saturating_add(q_text_rows);
        let arrows = match (q_scroll > 0, q_scroll < q_max) {
            (true, true) => "▲▼",
            (true, false) => "▲",
            _ => "▼",
        };
        let text = tr!(
            "{arrows} PgUp/PgDn 捲動問題 ({shown}/{total})",
            arrows = arrows,
            shown = shown,
            total = q_total
        );
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                text,
                Style::default().fg(app.theme.warn),
            ))),
            Rect::new(inner.x, y, inner.width, 1),
        );
        y = y.saturating_add(1);
    }

    // Options: auto-scrolled so the highlighted row (or custom answer cursor) stays visible.
    let room = layout.body_rows;
    if let Some((start, (r, _))) = custom_cursor_at {
        cursor_line = start + r;
    }
    let scroll = (cursor_line + 1).saturating_sub(room);
    let body_rect = Rect::new(inner.x, y, inner.width, to_u16(room));
    f.render_widget(Paragraph::new(lines).scroll((to_u16(scroll), 0)), body_rect);
    // Put the terminal cursor at the edit point so the IME preedit anchors there.
    if let Some((start, (r, col))) = custom_cursor_at {
        let row_y = (start + r).saturating_sub(scroll);
        if row_y < room && area.width > 2 {
            let x = (area.x + 1 + 7 + col as u16).min(area.x + area.width.saturating_sub(2));
            f.set_cursor_position((x, body_rect.y.saturating_add(to_u16(row_y))));
        }
    }
}

fn to_u16(n: usize) -> u16 {
    u16::try_from(n).unwrap_or(u16::MAX)
}

/// Smallest popup height the question picker shrinks to when the screen allows it.
const QUESTION_MIN_H: u16 = 8;
/// Tallest popup the question picker grows to, so the transcript stays visible.
const QUESTION_MAX_H: u16 = 18;

/// Row budget of the question picker popup (all counts exclude the border).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct QuestionLayout {
    /// Total popup height including the border.
    pub height: u16,
    /// Rows for the question pane, including the scroll indicator row.
    pub question_rows: usize,
    /// Whether the question overflows and the last question row is a scroll indicator.
    pub indicator: bool,
    /// Rows for the options/custom answer pane.
    pub body_rows: usize,
}

impl QuestionLayout {
    /// Rows left for question text once the indicator row is taken.
    pub(crate) fn question_text_rows(&self) -> usize {
        self.question_rows
            .saturating_sub(usize::from(self.indicator))
    }
}

/// Lays out the question picker: cap the height at half the screen (within
/// [`QUESTION_MIN_H`, `QUESTION_MAX_H`] and the space above the input box), then split it so the
/// question keeps at least half of the rows it needs and the options keep the rest.
pub(crate) fn question_layout(
    screen_h: u16,
    avail: u16,
    question_len: usize,
    body_len: usize,
) -> QuestionLayout {
    let cap = (screen_h / 2)
        .clamp(QUESTION_MIN_H, QUESTION_MAX_H)
        .min(avail);
    let want = question_len.saturating_add(body_len).saturating_add(2);
    let height = to_u16(want).min(cap);
    let room = usize::from(height.saturating_sub(2));
    if want.saturating_sub(2) <= room {
        return QuestionLayout {
            height,
            question_rows: question_len,
            indicator: false,
            body_rows: body_len,
        };
    }
    let rest = room;
    let body_min = body_len.min(rest / 2);
    let question_rows = question_len.min(rest - body_min);
    let indicator = question_rows < question_len && question_rows >= 2;
    QuestionLayout {
        height,
        question_rows,
        indicator,
        body_rows: rest - question_rows,
    }
}

/// Pending permissions across all hosts in `app.hosts`.
pub(crate) fn banner_permissions(app: &App) -> Vec<(&str, &ertangle_core::PermissionRequest)> {
    app.host_states()
        .into_iter()
        .flat_map(|(host, state)| state.pending_permissions.values().map(move |p| (host, p)))
        .collect()
}

/// One-line approval or question banner (used when the bus is hidden): prefer the selected session.
/// Question shown in the top banner: the selected session's question is shown by the picker itself when open, so avoid duplicating it.
pub(crate) fn banner_questions(app: &App) -> Vec<(&str, &ertangle_core::UserQuestion)> {
    let open_for = match app.picker.as_ref().map(|p| &p.stage) {
        Some(crate::menu::PickStage::Question { session, .. }) => {
            Some((app.active_host(), session))
        }
        _ => None,
    };
    app.host_states()
        .into_iter()
        .flat_map(|(host, state)| {
            state
                .pending_questions
                .values()
                .filter(move |q| Some((host, &q.session)) != open_for)
                .map(move |q| (host, q))
        })
        .collect()
}

/// Approvals and questions waiting on every host.
pub(crate) fn pending_count(app: &App) -> usize {
    app.host_states()
        .into_iter()
        .map(|(_, s)| s.pending_permissions.len() + s.pending_questions.len())
        .sum()
}

pub(crate) fn format_banner_label(app: &App, host: &str, session: &str) -> String {
    let label = if session == "xhost-spawn" || session == "xhost-pair" {
        tr!("跨主機")
    } else {
        app.state_for_host(host)
            .and_then(|s| s.sessions.get(session))
            .map_or_else(|| short(session), |s| s.display_name().to_string())
    };
    if app.has_multiple_hosts() {
        format!("[{host}] {label}")
    } else {
        label
    }
}

pub(crate) fn draw_pending_banner(f: &mut TuiFrame, area: Rect, app: &App) {
    let selected = app.selected_id().map(|id| (app.selected_host(), id));
    let is_selected = |h: &str, sid: &SessionId| -> bool {
        selected.as_ref().is_some_and(|(sh, s)| sh == h && s == sid)
    };
    let permissions = banner_permissions(app);
    let perm_mine = permissions
        .iter()
        .copied()
        .find(|(h, p)| is_selected(h, &p.session));
    let questions = banner_questions(app);
    // When no selected session is waiting, show the one `w` will jump to so the title and keybinding match.
    let target = app.next_pending_target();
    let is_target = |h: &str, sid: &SessionId| -> bool {
        target.as_ref().is_some_and(|(th, t)| th == h && t == sid)
    };
    let qst_mine = questions
        .iter()
        .copied()
        .find(|(h, q)| is_selected(h, &q.session));

    if let Some((q_host, q)) = qst_mine.or_else(|| {
        if perm_mine.is_none() {
            questions
                .iter()
                .copied()
                .find(|(h, q)| is_target(h, &q.session))
                .or_else(|| questions.first().copied())
        } else {
            None
        }
    }) {
        let label = format_banner_label(app, q_host, &q.session);
        let mine = is_selected(q_host, &q.session);
        let total = questions.len() + permissions.len();
        let qst_for_session = questions
            .iter()
            .filter(|(h, item)| is_selected(h, &item.session))
            .count();
        let more = if qst_for_session > 1 {
            format!(" (+{} 問題)", qst_for_session - 1)
        } else if total > 1 {
            format!(" (+{})", total - 1)
        } else {
            String::new()
        };
        let keys = if mine {
            tr!("[Enter 回答]")
        } else {
            tr!("(按 w 跳到該 session 回答)")
        };
        let default_header = tr!("提問");
        let header_str = q.header.as_deref().unwrap_or(&default_header);
        let text = tr!(
            "◆ {label} 提問 {header}：{question}{more} {keys}",
            label = label,
            header = header_str,
            question = truncate(&q.question, 40),
            more = more,
            keys = keys
        );
        f.render_widget(
            Paragraph::new(Line::styled(
                text,
                Style::default()
                    .fg(app.theme.badge_fg(app.theme.warn))
                    .bg(app.theme.warn)
                    .add_modifier(Modifier::BOLD),
            )),
            area,
        );
        return;
    }

    let perm = perm_mine
        .or_else(|| {
            permissions
                .iter()
                .copied()
                .find(|(h, p)| is_target(h, &p.session))
        })
        .or_else(|| permissions.first().copied());
    let Some((p_host, p)) = perm else { return };
    let label = format_banner_label(app, p_host, &p.session);
    let total = pending_count(app);
    let more = if total > 1 {
        format!(" (+{})", total - 1)
    } else {
        String::new()
    };
    let keys = tr!("[w] 查看並回答");
    let head = tr!("◆ {label} 等待核准：", label = label);
    let width = |s: &str| UnicodeWidthStr::width(s);
    let room = usize::from(area.width)
        .saturating_sub(width(&head) + width(&more) + width(&keys) + 2)
        .max(12);
    let what = truncate_width(&crate::approval::summary(p), room);
    let text = format!("{head}{what}{more} {keys}");
    f.render_widget(
        Paragraph::new(Line::styled(
            text,
            Style::default()
                .fg(app.theme.badge_fg(app.theme.warn))
                .bg(app.theme.warn)
                .add_modifier(Modifier::BOLD),
        )),
        area,
    );
}

/// Top session tab bar: scrolls horizontally centered on the selected item when narrow, with `‹` `›` indicators at the ends.
pub(crate) fn draw_session_tabs(f: &mut TuiFrame, area: Rect, app: &mut App) {
    let ids = app.session_ids();
    if ids.is_empty() || area.width == 0 {
        f.render_widget(
            Paragraph::new(Span::styled(
                tr!(" (尚無 session)"),
                Style::default().fg(app.theme.muted),
            )),
            area,
        );
        return;
    }
    let sel = app.selected.min(ids.len() - 1);
    let vis = app.visible_sessions();
    let multi_host = app.has_multiple_hosts();
    // (text, style)
    let mut items: Vec<(String, Style)> = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        let host_name = vis.get(i).map(|(h, _)| h.as_str());
        let host_state = host_name
            .and_then(|h| app.state_for_host(h))
            .unwrap_or(&app.state);
        let Some(s) = app.row_session(host_name.unwrap_or(app.active_host()), id) else {
            items.push((String::new(), Style::default()));
            continue;
        };
        let is_waiting = crate::strip::is_waiting(host_state, &s);
        let mut style = Style::default().fg(crate::project::session_color(&s, &app.theme));
        if is_waiting {
            style = Style::default()
                .fg(app.theme.badge_fg(app.theme.warn))
                .bg(app.theme.warn)
                .add_modifier(Modifier::BOLD);
        }
        if i == sel {
            style = style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
        }
        let mark = if app.drafts.text_of(id).is_some() {
            format!("{DRAFT_MARK} ")
        } else {
            String::new()
        };
        let label = if multi_host {
            let hname = vis.get(i).map(|(h, _)| h.as_str()).unwrap_or("");
            format!(" {} [{hname}] {} {mark}", s.glyph(), s.display_name())
        } else {
            format!(" {} {} {mark}", s.glyph(), s.display_name())
        };
        items.push((label, style));
    }
    let widths: Vec<usize> = items.iter().map(|(t, _)| t.width()).collect();
    let total = area.width as usize;
    let (lo, hi) = if widths.iter().sum::<usize>() <= total {
        (0, ids.len().saturating_sub(1))
    } else {
        let avail = total.saturating_sub(2);
        let (mut lo, mut hi) = (sel, sel);
        let mut used = widths.get(sel).copied().unwrap_or(0);
        loop {
            let next_hi_w = widths.get(hi + 1).copied();
            let prev_lo_w = if lo > 0 {
                widths.get(lo - 1).copied()
            } else {
                None
            };
            if let Some(w) = next_hi_w.filter(|w| used + *w <= avail) {
                hi += 1;
                used += w;
            } else if let Some(w) = prev_lo_w.filter(|w| used + *w <= avail) {
                lo -= 1;
                used += w;
            } else {
                break;
            }
        }
        (lo, hi)
    };
    let overflow = lo > 0 || hi + 1 < ids.len();
    let mut spans: Vec<Span> = Vec::new();
    let mut x = area.x;
    let end = area.x + area.width;
    if overflow {
        spans.push(Span::raw(if lo > 0 { "‹" } else { " " }));
        x += 1;
    }
    let limit = if overflow { end - 1 } else { end };
    for (i, item) in items.iter().enumerate().take(hi + 1).skip(lo) {
        if x >= limit {
            break;
        }
        let mut text = item.0.clone();
        let room = (limit - x) as usize;
        if text.width() > room {
            text = truncate(&text, room);
        }
        let tw = text.width() as u16;
        app.tab_areas.push((Rect::new(x, area.y, tw, 1), i));
        spans.push(Span::styled(text, item.1));
        x += tw;
    }
    if overflow {
        let pad = limit.saturating_sub(x) as usize;
        spans.push(Span::raw(" ".repeat(pad)));
        spans.push(Span::raw(if hi + 1 < ids.len() { "›" } else { " " }));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Quota summary in the title bar: color each agent by remaining quota (<=30% yellow, <=10% or reached red).
pub(crate) fn quota_spans(app: &App) -> Vec<Span<'static>> {
    let now = ertangle_core::now_millis();
    let mut spans = Vec::new();
    for q in app.state.quotas.values() {
        // Windows past their reset time are ignored. Antigravity's 3p-* windows are excluded.
        let live: Vec<_> = q
            .windows
            .iter()
            .filter(|w| !(q.agent == "antigravity" && w.name.starts_with("3p-")))
            .filter(|w| w.resets_at_ms.is_none_or(|r| r > now))
            .collect();
        if live.is_empty() {
            continue;
        }
        let Some(w) = live
            .iter()
            .max_by(|a, b| a.used_percent.total_cmp(&b.used_percent))
        else {
            continue;
        };
        let rem = (100.0 - w.used_percent).clamp(0.0, 100.0);
        let color = if q.is_reached(now) || rem <= 10.0 {
            app.theme.error
        } else if rem <= 30.0 || q.warning {
            app.theme.warn
        } else {
            app.theme.label
        };
        let short = match q.agent.as_str() {
            "antigravity" => "agy",
            other => other,
        };
        let pct_label = tr!("剩{pct}%", pct = format!("{rem:.0}"));
        spans.push(Span::styled(
            format!("  {short}:{} {pct_label}", w.name),
            Style::default().fg(color),
        ));
    }
    spans
}

/// Columns kept free between the left of the scope row and its summary.
const HEADER_GAP: usize = 2;

/// Header: two rows, under a blank one on a tall screen. The first is the scope: the project strip (or, with fewer than two
/// projects, the project name) with the agent quotas on the right. The second is blank unless
/// there is something to say: the way back from another view on the left, and on the right hosts
/// that are not connected, unread bus messages and non-default toggles.
pub(crate) fn draw_header(
    f: &mut TuiFrame,
    area: Rect,
    app: &mut App,
    strip: &[crate::strip::Entry],
    center_x: u16,
) {
    app.header_host_areas.clear();
    app.view_tab_areas.clear();
    app.quota_area = Rect::default();
    app.hosts_area = Rect::default();
    app.bus_badge_area = Rect::default();
    app.jump_area = Rect::default();
    let top = area.height.saturating_sub(2);
    let scope_row = Rect {
        y: area.y.saturating_add(top),
        height: area.height.min(1),
        ..area
    };
    let view_row = Rect {
        y: scope_row.y.saturating_add(1),
        height: area.height.saturating_sub(1).min(1),
        ..area
    };
    draw_scope_row(f, scope_row, app, strip);
    draw_view_row(f, view_row, app, center_x);
}

/// The scope as text, for when there is no strip to show it.
fn header_scope_label(app: &App) -> String {
    if !app.has_multiple_hosts() {
        return project_name(&app.home_project, &[]);
    }
    app.effective_project_scope()
        .unwrap_or_else(|| tr!("全部專案"))
}

/// ` @host` after the scope while a host filter narrows a multi-host view.
fn header_host_label(app: &App) -> Option<String> {
    if !app.has_multiple_hosts() {
        return None;
    }
    app.host_filter
        .as_deref()
        .map(|h| format!(" @{}", short_host(h)))
}

/// The scope row's right-hand side: the agent quotas, when they fit in `room` columns. Session
/// states are in the sidebar and the cost is in the quota panel, which a click here opens.
fn header_quota(app: &App, room: usize) -> Vec<Span<'static>> {
    let mut quota: Vec<Span<'static>> = Vec::new();
    // Each agent keeps its own colour (warning or error when low).
    for q in quota_spans(app) {
        if !quota.is_empty() {
            quota.push(Span::styled(" · ", crate::ui::meta(&app.theme)));
        }
        quota.push(Span::styled(q.content.trim_start().to_string(), q.style));
    }
    if quota.is_empty() {
        return quota;
    }
    quota.push(Span::raw(" "));
    let width: usize = quota.iter().map(Span::width).sum();
    if width > room {
        return Vec::new();
    }
    quota
}

/// First header row: projects on the left, quotas on the right.
fn draw_scope_row(f: &mut TuiFrame, area: Rect, app: &mut App, strip: &[crate::strip::Entry]) {
    if area.height == 0 {
        return;
    }
    let width = usize::from(area.width);
    let host = header_host_label(app);
    let host_w = host.as_deref().map_or(0, UnicodeWidthStr::width);
    let label = strip
        .is_empty()
        .then(|| format!("  {}", header_scope_label(app)));
    let left_need = match &label {
        Some(l) => l.width(),
        // The strip shortens names on its own; it claims at most two thirds of the row before the
        // quotas give way, past that it hides chips by its own rules.
        None => crate::strip::min_width(strip).min(width.saturating_mul(2) / 3),
    }
    .saturating_add(host_w);
    let summary = header_quota(
        app,
        width.saturating_sub(left_need).saturating_sub(HEADER_GAP),
    );
    let summary_w: usize = summary.iter().map(Span::width).sum();
    let left_w = if summary_w > 0 {
        width.saturating_sub(summary_w).saturating_sub(HEADER_GAP)
    } else {
        width
    };
    let left = Rect {
        width: u16::try_from(left_w).unwrap_or(area.width),
        ..area
    };

    let mut text = Vec::new();
    let text_x = match label {
        Some(l) => {
            text.push(Span::styled(
                l,
                Style::default()
                    .fg(app.theme.title)
                    .add_modifier(Modifier::BOLD),
            ));
            left.x
        }
        None => {
            let strip_area = Rect {
                width: left
                    .width
                    .saturating_sub(u16::try_from(host_w).unwrap_or(u16::MAX)),
                ..left
            };
            let used = crate::strip::draw(f, strip_area, app, strip);
            left.x.saturating_add(used)
        }
    };
    if let (Some(name), Some(rect)) = (
        &app.host_filter,
        header_hit_rect(left, usize::from(text_x.saturating_sub(left.x)), host_w),
    ) {
        if host.is_some() {
            app.header_host_areas.push((rect, name.clone()));
        }
    }
    if let Some(h) = host {
        text.push(Span::styled(h, Style::default().fg(app.theme.accent)));
    }
    let text_area = Rect {
        x: text_x,
        width: left.right().saturating_sub(text_x),
        ..left
    };
    f.render_widget(Paragraph::new(Line::from(text)), text_area);

    let summary_w = u16::try_from(summary_w).unwrap_or(0).min(area.width);
    let summary_area = Rect {
        x: area.right().saturating_sub(summary_w),
        width: summary_w,
        ..area
    };
    f.render_widget(Paragraph::new(Line::from(summary)), summary_area);
    if let Some(rect) = header_hit_rect(summary_area, 0, usize::from(summary_w).saturating_sub(1)) {
        app.quota_area = rect;
    }
}

/// What a click on a span of the view row does.
#[derive(Clone, PartialEq)]
enum HeaderHit {
    None,
    View(CenterView),
    Hosts,
    Bus,
}

/// A host name without the suffix that every machine on a local network has.
fn short_host(name: &str) -> &str {
    name.strip_suffix(".local")
        .filter(|short| !short.is_empty())
        .unwrap_or(name)
}

/// The hosts that are not connected, or `None` when there is nothing to say about hosts.
fn hosts_notice(app: &App) -> Option<String> {
    if !app.has_multiple_hosts() {
        return None;
    }
    let away: Vec<&str> = app
        .hosts
        .iter()
        .filter(|(_, data)| data.status != crate::hosts::HostStatus::Connected)
        .map(|(name, _)| short_host(name))
        .collect();
    (!away.is_empty()).then(|| tr!("◌ {hosts} 未連線", hosts = away.join(", ")))
}

/// Everything else on the view row: hosts that are not connected, unread bus messages, toggles, log state.
fn header_extras(app: &App) -> Vec<(Span<'static>, HeaderHit)> {
    let mut out = Vec::new();
    if let Some(text) = hosts_notice(app) {
        out.push((Span::raw("  "), HeaderHit::None));
        out.push((
            Span::styled(text, crate::ui::meta(&app.theme)),
            HeaderHit::Hosts,
        ));
    }
    let unread = app.unread_bus();
    if unread > 0 {
        out.push((Span::raw("  "), HeaderHit::None));
        out.push((
            Span::styled(
                // Not "unread": agents read their own inbox, this only counts what the user has
                // not looked at since this TUI started.
                tr!("bus：{n} 則新訊息", n = unread),
                Style::default().fg(app.theme.accent_secondary),
            ),
            HeaderHit::Bus,
        ));
    }
    // Only show non-default states; default values take no space.
    let flags: String = [
        app.raw_md.then(|| "raw".to_string()),
        app.show_thoughts.then(|| tr!("思考")),
        app.show_tools.then(|| tr!("工具展開")),
        app.show_long.then(|| tr!("長訊息展開")),
        (!app.mouse_capture).then(|| tr!("滑鼠關")),
    ]
    .into_iter()
    .flatten()
    .map(|t| format!("  [{t}]"))
    .collect();
    if !flags.is_empty() {
        out.push((
            Span::styled(flags, Style::default().fg(app.theme.warn)),
            HeaderHit::None,
        ));
    }
    if !app.state.log_ok {
        out.push((
            Span::styled(
                "   log ✗",
                Style::default()
                    .fg(app.theme.error)
                    .add_modifier(Modifier::BOLD),
            ),
            HeaderHit::None,
        ));
    }
    out
}

/// A one-row hit rect `start..start + w` columns into `area`, clipped to it.
fn header_hit_rect(area: Rect, start: usize, w: usize) -> Option<Rect> {
    let start = u16::try_from(start).ok().filter(|s| *s < area.width)?;
    let w = u16::try_from(w)
        .unwrap_or(u16::MAX)
        .min(area.width.saturating_sub(start));
    (w > 0 && area.height > 0).then(|| Rect::new(area.x.saturating_add(start), area.y, w, 1))
}

/// Second header row: the way back to the Overview while another view is open, and the extras at
/// the right edge, clear of the session list and the title below.
/// The label shortens to its arrow before the extras are cut off.
fn draw_view_row(f: &mut TuiFrame, area: Rect, app: &mut App, indent: u16) {
    if area.height == 0 {
        return;
    }
    let extras = header_extras(app);
    let extras_w: usize = extras.iter().map(|(s, _)| s.width()).sum();
    let mut row: Vec<(Span<'static>, HeaderHit)> = Vec::new();
    if app.view != CenterView::Transcript {
        const BACK: &str = " ‹ Overview ";
        let fits = BACK.width().saturating_add(extras_w) <= usize::from(area.width);
        // Over the center column, clear of the session list below.
        let room = usize::from(area.width).saturating_sub(BACK.width().saturating_add(extras_w));
        let pad = usize::from(indent).min(room);
        if pad > 0 {
            row.push((Span::raw(" ".repeat(pad)), HeaderHit::None));
        }
        row.push((
            Span::styled(
                if fits { BACK } else { " ‹ " },
                Style::default().fg(app.theme.accent),
            ),
            HeaderHit::View(CenterView::Transcript),
        ));
    }
    let used: usize = row.iter().map(|(s, _)| s.width()).sum();
    // One column stays free at the edge, as after the quotas above.
    let gap = usize::from(area.width)
        .saturating_sub(used)
        .saturating_sub(extras_w)
        .saturating_sub(1);
    row.push((Span::raw(" ".repeat(gap)), HeaderHit::None));
    row.extend(extras);

    // Merge neighbouring spans with the same target into one hit rect (a host pill is two spans).
    let mut hits: Vec<(usize, usize, HeaderHit)> = Vec::new();
    let mut x = 0usize;
    for (span, hit) in &row {
        let end = x.saturating_add(span.width());
        match hits.last_mut() {
            Some(last) if last.2 == *hit && last.1 == x => last.1 = end,
            _ => hits.push((x, end, hit.clone())),
        }
        x = end;
    }
    for (start, end, hit) in hits {
        let Some(rect) = header_hit_rect(area, start, end.saturating_sub(start)) else {
            continue;
        };
        match hit {
            HeaderHit::None => {}
            HeaderHit::View(view) => app.view_tab_areas.push((rect, view)),
            HeaderHit::Hosts => app.hosts_area = rect,
            HeaderHit::Bus => app.bus_badge_area = rect,
        }
    }
    let spans: Vec<Span<'static>> = row.into_iter().map(|(s, _)| s).collect();
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Fixed number of rows per item in the Sessions list (single row: status + label).
/// Mouse click index calculation must use this value, otherwise rows map to the next item.
pub(crate) const SESSION_ITEM_ROWS: u16 = 1;

/// Push a piece of text into spans and accumulate display width.
fn push_span(
    spans: &mut Vec<Span<'static>>,
    used: &mut usize,
    text: impl Into<String>,
    style: Style,
) {
    let text = text.into();
    if text.is_empty() {
        return;
    }
    *used += UnicodeWidthStr::width(text.as_str());
    spans.push(Span::styled(text, style));
}

pub(crate) fn draw_sessions(f: &mut TuiFrame, area: Rect, app: &mut App) {
    let theme = app.theme.clone();
    let multi_host = app.has_multiple_hosts();
    app.sessions_area = area;
    let vis = app.visible_sessions();
    let sessions: Vec<(String, std::borrow::Cow<'_, ertangle_core::Session>)> = vis
        .iter()
        .filter_map(|(host, id)| app.row_session(host, id).map(|s| (host.clone(), s)))
        .collect();

    let roots: Vec<&str> = {
        let mut r: Vec<&str> = sessions.iter().map(|(_, s)| s.project_root()).collect();
        r.sort_unstable();
        r.dedup();
        r
    };
    let multi_project = roots.len() > 1;
    let show_project = if multi_host {
        app.effective_project_scope().is_none()
    } else {
        multi_project || !app.scope_here
    };
    let show_project_guide = multi_host && app.effective_project_scope().is_none();
    // Without the padding column.
    let inner_w = usize::from(sessions_list_area(area).width.saturating_sub(1));
    let rows = app.sidebar_rows();
    let tree = app.sidebar_tree(&rows);

    // Single row per session: status + label + a few alert markers.
    // Model, branch, context, cost, etc. are shown in the transcript footer below, not repeated in the sidebar.
    // In the host-grouped sidebar the host header replaces the per-row `[host]` tag; only
    // ended sessions (listed below the shared fold header, outside their host group) keep it.
    let live_count = app.live_visible_count();
    let session_items: Vec<ListItem> = sessions
        .iter()
        .enumerate()
        .map(|(row_idx, (host_name, s))| {
            let color = crate::project::session_color(s, &theme);
            let dim = Style::default().fg(theme.muted);
            let is_ended = !s.status.is_live();
            let node = tree.get(row_idx).cloned().unwrap_or_default();
            // A cross-host worker whose host is not reachable: a read-only stand-in.
            let placeholder = app.is_remote_placeholder(host_name, &s.id);
            let mut spans: Vec<Span<'static>> = Vec::new();
            let mut used = 0usize;
            push_span(&mut spans, &mut used, ROW_PAD, dim);

            if is_ended {
                push_span(&mut spans, &mut used, "  ", dim);
            } else if show_project_guide {
                let guide_color = theme.project_color(crate::app::project_color_index(
                    &app.resolve_logical_project(host_name, s.project_root()),
                ));
                push_span(&mut spans, &mut used, "│", Style::default().fg(guide_color));
            }
            // The project is named at the top of a tree: the children leave the same room, so the
            // tree line runs under the parent's state glyph.
            let project = sessions.get(node.root).and_then(|(_, root)| {
                let ungrouped = !(multi_host && node.root < live_count);
                (show_project && ungrouped).then(|| {
                    let name = project_name(root.project_root(), &roots);
                    (
                        format!("{} ", truncate_width(&name, 8)),
                        theme.project_color(crate::app::project_color_index(root.project_root())),
                    )
                })
            });
            match project {
                // Text only: a fill would read as a project waiting for the user.
                Some((text, color)) if node.depth == 0 => {
                    push_span(&mut spans, &mut used, text, Style::default().fg(color));
                }
                Some((text, _)) => {
                    let blank = " ".repeat(text.width());
                    push_span(&mut spans, &mut used, blank, dim);
                }
                None => {}
            }
            push_span(&mut spans, &mut used, node.prefix, dim);
            let glyph = if s.status == SessionStatus::Busy {
                spinner_frame()
            } else {
                s.glyph()
            };
            push_span(&mut spans, &mut used, glyph, Style::default().fg(color));

            // Keep only short markers that truly need attention on the right: context nearly full, background processes.
            let mut right: Vec<(String, Color)> = Vec::new();
            if app.drafts.text_of(&s.id).is_some() {
                right.push((DRAFT_MARK.to_string(), theme.accent));
            }
            if s.scratch {
                right.push(("scratch".to_string(), theme.muted));
            }
            if let Some(p) = s.context.and_then(|c| c.percent()).filter(|p| *p >= 80.0) {
                right.push((
                    format!("{p:.0}%"),
                    if p >= 92.0 { theme.error } else { theme.warn },
                ));
            }
            if !s.bg_procs.is_empty() {
                right.push((
                    format!("bg{}", s.bg_procs.len()),
                    if s.status == SessionStatus::Idle {
                        theme.warn
                    } else {
                        theme.muted
                    },
                ));
            }
            if let Some((tag, own_host)) = host_tag(app, host_name, s) {
                let color = if own_host { theme.accent } else { theme.muted };
                right.push((tag, color));
            }
            let right_w: usize = right
                .iter()
                .map(|(t, _)| UnicodeWidthStr::width(t.as_str()) + 1)
                .sum();

            // Label consumes the remaining width (at least 1 column, using `…` when too narrow).
            // Role, model, branch, context, cost, etc. are shown in the transcript footer.
            let budget = inner_w.saturating_sub(used + 1 + right_w).max(1);
            let label_style = if is_ended || placeholder {
                dim
            } else {
                match s.status {
                    SessionStatus::WaitingApproval => {
                        Style::default().fg(theme.warn).add_modifier(Modifier::BOLD)
                    }
                    SessionStatus::Failed => Style::default()
                        .fg(theme.error)
                        .add_modifier(Modifier::BOLD),
                    _ => Style::default(),
                }
            };
            push_span(
                &mut spans,
                &mut used,
                format!(" {}", truncate_width(s.display_name(), budget)),
                label_style,
            );
            if !right.is_empty() {
                let pad = inner_w.saturating_sub(used + right_w);
                push_span(&mut spans, &mut used, " ".repeat(pad), dim);
                for (text, c) in right {
                    push_span(
                        &mut spans,
                        &mut used,
                        format!(" {text}"),
                        Style::default().fg(c),
                    );
                }
            }

            ListItem::new(Line::from(spans))
        })
        .collect();

    draw_session_rows(f, area, app, &rows, session_items);
}

/// Accent bar in the padding column of the selected Sessions row.
fn draw_selection_bar(
    f: &mut TuiFrame,
    area: Rect,
    list_state: &ListState,
    theme: &crate::theme::Theme,
) {
    let list = sessions_list_area(area);
    let Some(y) = list_state
        .selected()
        .and_then(|row| row.checked_sub(list_state.offset()))
        .and_then(|row| u16::try_from(row).ok())
        .filter(|row| *row < list.height)
        .map(|row| list.y.saturating_add(row))
    else {
        return;
    };
    if let Some(cell) = f.buffer_mut().cell_mut((list.x, y)) {
        cell.set_symbol("▌").set_fg(theme.accent);
    }
}

/// Title style of a main panel: the focused panel's title is in the accent colour and bold.
pub(crate) fn panel_title_style(theme: &crate::theme::Theme, focused: bool) -> Style {
    if focused {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.label)
    }
}

/// A main panel has no box: a one-row title, one column of padding on the left and, with
/// `separator`, a vertical line on its right edge dividing it from the next column.
pub(crate) fn panel_block(theme: &crate::theme::Theme, separator: bool) -> Block<'static> {
    Block::default()
        .borders(if separator {
            Borders::RIGHT
        } else {
            Borders::NONE
        })
        .border_style(Style::default().fg(theme.border))
        .padding(ratatui::widgets::Padding::left(1))
}

/// Rows of the Sessions list on screen, without the gap and line dividing it from the next
/// panel. The list needs no title.
pub(crate) fn sessions_list_area(area: Rect) -> Rect {
    Rect {
        width: area.width.saturating_sub(crate::ui::PANEL_GAP),
        ..area
    }
}

/// Host named at the end of a Sessions row, and whether the session itself runs there (`true`) or
/// was started from there.
fn host_tag(app: &App, host: &str, s: &ertangle_core::Session) -> Option<(String, bool)> {
    let nested = app.is_nested_remote(host, &s.id);
    let named = app.has_multiple_hosts() && app.host_filter.is_none() && host != "local";
    if (nested || named) && !app.is_remote_placeholder(host, &s.id) {
        return Some((format!("@{host}"), true));
    }
    let from = s.remote_parent.as_ref().filter(|_| !nested)?;
    Some((format!("@{}", from.host), false))
}

/// Narrowest sidebar, and the step it grows by so that it does not move with every new session.
const SIDEBAR_MIN: usize = 20;
const SIDEBAR_STEP: usize = 4;
/// Room for a marker after the name, such as ` 85%`.
const SIDEBAR_MARKER: usize = 4;

/// Width of the sidebar: as wide as its longest name needs, at most `max`.
fn sidebar_width(app: &App, max: u16) -> u16 {
    let roots = all_roots(app);
    let multi_host = app.has_multiple_hosts();
    let all_projects = app.effective_project_scope().is_none();
    let sessions = app.visible_sessions();
    let rows = app.sidebar_rows();
    let tree = app.sidebar_tree(&rows);
    let longest = rows
        .iter()
        .filter_map(|row| {
            let crate::app::SidebarRow::Session(i) = row else {
                return None;
            };
            let (host, id) = sessions.get(*i)?;
            let s = app.row_session(host, id)?;
            let node = tree.get(*i)?;
            let ended = !s.status.is_live();
            // Before the name: tree indent, state glyph and space, then what tells the project.
            let mut lead = node
                .depth
                .saturating_mul(crate::sidebar::TREE_STEP)
                .saturating_add(ROW_PAD.len() + 2);
            if ended {
                lead = lead.saturating_add(2);
            } else if multi_host && all_projects {
                lead = lead.saturating_add(1);
            }
            if all_projects && (ended || !multi_host) {
                // Children leave the room of their tree's project name.
                let root = sessions
                    .get(node.root)
                    .and_then(|(h, i)| app.row_session(h, i));
                let root_dir = root.as_ref().map_or(s.project_root(), |r| r.project_root());
                let name = project_name(root_dir, &roots).width().min(8);
                lead = lead.saturating_add(name).saturating_add(1);
            }
            let tag = host_tag(app, host, &s).map_or(0, |(tag, _)| tag.width() + 1);
            // A title arrives while the session runs and must not push the transcript aside.
            let name = s.display_name().width();
            let name = if s.has_title() {
                name.min(crate::ui::TITLE_WIDTH)
            } else {
                name
            };
            Some(lead.saturating_add(name).saturating_add(tag))
        })
        .max()
        .unwrap_or(0);
    // The fold of ended sessions, with its count of failed ones, is never cut.
    let ended = app.ended_count();
    let fold = (ended > 0).then(|| ended_fold_line(app, ended).width() + ROW_PAD.len());
    let longest = longest.max(fold.unwrap_or(0).saturating_sub(SIDEBAR_MARKER));
    // `▾ ■ name (3)`
    let headers = rows.iter().filter_map(|row| match row {
        crate::app::SidebarRow::LogicalProject(name) => {
            Some(name.width().saturating_add(8 + ROW_PAD.len()))
        }
        _ => None,
    });
    let wanted = headers
        .fold(longest, usize::max)
        .saturating_add(1)
        .saturating_add(SIDEBAR_MARKER)
        .saturating_add(usize::from(crate::ui::PANEL_GAP))
        .max(SIDEBAR_MIN)
        .next_multiple_of(SIDEBAR_STEP);
    u16::try_from(wanted).unwrap_or(max).min(max)
}

/// The fold row of ended sessions. It names its own key, so the hint is where it applies.
fn ended_fold_line(app: &App, ended: usize) -> Line<'static> {
    let meta = crate::ui::meta(&app.theme);
    let mut spans = vec![Span::styled(
        format!(
            "{} {}",
            crate::ui::fold_arrow(app.show_ended),
            tr!("已結束 ({n})", n = ended)
        ),
        meta,
    )];
    let failed = app.ended_failed_count();
    if failed > 0 {
        spans.push(Span::styled(
            format!(" ✗{failed}"),
            Style::default().fg(app.theme.error),
        ));
    }
    spans.push(Span::styled(format!("{}  E", ended_fold_mark(app)), meta));
    Line::from(spans)
}

/// Header line of one cross-host logical project group in Scope mode: `▾ ■ ertangle (3) ◆1`.
pub(crate) fn logical_project_header_line(
    app: &App,
    logical: &str,
    inner_w: usize,
) -> Line<'static> {
    let theme = app.theme.clone();
    let folded = app.collapsed_logical_projects.contains(logical);
    let arrow = crate::ui::fold_arrow(!folded);
    let mut live = 0usize;
    let mut pending = 0usize;
    for (_, hname, hdata) in app.multi_host_hosts_ordered() {
        let st = &hdata.state;
        for s in st.sessions.values() {
            if s.status.is_live() && app.resolve_logical_project(hname, s.project_root()) == logical
            {
                live += 1;
            }
        }
        pending += st
            .pending_permissions
            .values()
            .filter(|p| {
                st.sessions.get(&p.session).is_some_and(|s| {
                    app.resolve_logical_project(hname, s.project_root()) == logical
                })
            })
            .count();
        pending += st
            .pending_questions
            .values()
            .filter(|q| {
                st.sessions.get(&q.session).is_some_and(|s| {
                    app.resolve_logical_project(hname, s.project_root()) == logical
                })
            })
            .count();
    }
    let count_str = format!(" ({live})");
    let badge_str = (pending > 0).then(|| format!(" ◆{pending}"));
    // "▾ ■ " = 4 columns
    let fixed_w = 4
        + UnicodeWidthStr::width(count_str.as_str())
        + badge_str.as_deref().map_or(0, UnicodeWidthStr::width);
    let avail = inner_w.saturating_sub(fixed_w).max(1);
    let shown_name = truncate_width(logical, avail);

    let mut spans = vec![
        Span::styled(format!("{arrow} "), Style::default().fg(theme.muted)),
        Span::styled(
            "■ ",
            Style::default().fg(theme.project_color(crate::app::project_color_index(logical))),
        ),
        Span::styled(shown_name, Style::default().add_modifier(Modifier::BOLD)),
        Span::styled(count_str, Style::default().fg(theme.muted)),
    ];
    if let Some(badge) = badge_str {
        spans.push(Span::styled(
            badge,
            Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
        ));
    }
    Line::from(spans)
}

/// Put the sessions, the headers and the blank rows in the order of `rows` and draw them.
fn draw_session_rows(
    f: &mut TuiFrame,
    area: Rect,
    app: &mut App,
    rows: &[crate::app::SidebarRow],
    session_items: Vec<ListItem<'static>>,
) {
    let theme = app.theme.clone();
    // Without the padding column.
    let inner_w = usize::from(sessions_list_area(area).width.saturating_sub(1));
    let ended = app.ended_count();
    let current = app.current_sidebar_row();
    let mut slots: Vec<Option<ListItem<'static>>> = session_items.into_iter().map(Some).collect();
    let mut items: Vec<ListItem> = Vec::with_capacity(rows.len());
    for row in rows {
        let item = match row {
            crate::app::SidebarRow::LogicalProject(name) => Some(ListItem::new(padded(
                logical_project_header_line(app, name, inner_w.saturating_sub(ROW_PAD.len())),
            ))),
            crate::app::SidebarRow::Session(i) => slots.get_mut(*i).and_then(Option::take),
            crate::app::SidebarRow::EndedFold => {
                Some(ListItem::new(padded(ended_fold_line(app, ended))))
            }
            crate::app::SidebarRow::Blank => None,
        };
        items.push(item.unwrap_or_else(|| ListItem::new(Line::default())));
    }
    let mut list_state = ListState::default();
    list_state.select(
        current
            .as_ref()
            .and_then(|cur| rows.iter().position(|r| r == cur)),
    );
    let block = panel_block(&theme, false);
    let list_area = sessions_list_area(area);
    let list = List::new(items)
        .block(block)
        .highlight_style(theme.selection());
    f.render_stateful_widget(list, list_area, &mut list_state);
    draw_selection_bar(f, area, &list_state, &theme);
    app.sessions_offset = list_state.offset();
}

/// The blank column that keeps sidebar text off the edge; the selection bar sits left of it.
const ROW_PAD: &str = " ";

fn padded(mut line: Line<'static>) -> Line<'static> {
    line.spans.insert(0, Span::raw(ROW_PAD));
    line
}

pub(crate) fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// What session `id` is doing.
fn session_now<'a>(app: &'a App, id: &SessionId) -> Now<'a> {
    app.state
        .sessions
        .get(id)
        .map_or_else(Now::default, Now::of)
}

/// Transcript fingerprint: streaming appends change the last line or line count; cap truncation changes the first line.
pub(crate) fn transcript_stamp(app: &App, id: &SessionId) -> TranscriptStamp {
    let now = session_now(app, id);
    app.state
        .transcripts
        .get(id)
        .map_or(TranscriptStamp::default(), |b| TranscriptStamp {
            live: now.live,
            background: now.tools.iter().filter(|t| t.launched).count(),
            len: b.len(),
            front_len: b.front().map_or(0, String::len),
            front_hash: b.front().map_or(0, |s| fnv1a(s.as_bytes())),
            back_len: b.back().map_or(0, String::len),
            back_hash: b.back().map_or(0, |s| fnv1a(s.as_bytes())),
        })
}

/// Find a safe prefix split point in the raw transcript (0..S is the safe prefix, S..len is the tail).
/// Choose conservatively: never split inside an unclosed Markdown fence, table, active tool call, or
/// run of command output, which is rendered as one block with its own gutter and fences. A run that
/// ends the buffer may still grow, so it stays in the tail.
pub(crate) fn find_safe_boundary(buf: &std::collections::VecDeque<String>) -> usize {
    find_safe_boundary_from(buf, 0)
}

/// Incremental variant: assumes `start` is already outside any open fence, multiline prompt, or shell block,
/// scanning only `start..buf.len()` (O(tail) instead of O(N)).
fn find_safe_boundary_from(buf: &std::collections::VecDeque<String>, start: usize) -> usize {
    let len = buf.len();
    if len <= start.saturating_add(2) {
        return start;
    }

    let span = len.saturating_sub(start);
    let mut fence: Option<crate::markdown::FenceOpen> = None;
    let mut in_prompt = false;
    let mut fence_after = Vec::with_capacity(span);
    let mut prompt_after = Vec::with_capacity(span);
    // Fences inside shell output do not pair up, so a whole shell block counts as one fence.
    let mut shell_left = 0usize;
    for (rel, l) in buf.range(start..len).enumerate() {
        let abs = start.saturating_add(rel);
        if shell_left == 0 && fence.is_none() && l == "```text" {
            shell_left = crate::app::shell_block_len(buf.range(abs..));
        }
        if shell_left > 0 {
            shell_left -= 1;
            // The block ends at its `[exit N]` line.
            in_prompt = false;
            fence_after.push(shell_left > 1);
            prompt_after.push(false);
            continue;
        }
        if in_prompt {
            if l.starts_with("  ") {
                fence_after.push(fence.is_some());
                prompt_after.push(true);
                continue;
            }
            in_prompt = false;
        }
        if fence.is_none() && ertangle_core::parse_prompt_line(l).is_some() {
            in_prompt = true;
        } else if let Some(open) = fence {
            if crate::markdown::is_closing_fence(l, open) {
                fence = None;
            }
        } else if let Some((open, _)) = crate::markdown::open_fence(l) {
            fence = Some(open);
        }
        fence_after.push(fence.is_some());
        prompt_after.push(in_prompt);
    }

    let search_end = span.saturating_sub(2);

    // Prefer blank lines outside code fences and multiline prompts: a blank line is never a tool/table/paragraph-break line and flushes tool folding.
    for rel in (1..=search_end).rev() {
        let abs = start.saturating_add(rel);
        let in_f = fence_after.get(rel - 1).copied().unwrap_or(false);
        // The row after a prompt depends on it: a reply is set apart by a blank row.
        let in_p = prompt_after.get(rel - 1).copied().unwrap_or(false);
        if !in_f
            && !in_p
            && buf.get(abs - 1).is_some_and(|l| l.trim().is_empty())
            && !buf.get(abs).is_some_and(|l| l.starts_with("  ✓"))
            && !starts_empty_block(buf, abs)
        {
            return abs;
        }
    }

    // If no blank line, find a standalone normal line outside code fences and multiline prompts.
    for rel in (1..=search_end).rev() {
        let abs = start.saturating_add(rel);
        let in_f = fence_after.get(rel - 1).copied().unwrap_or(false);
        // The row after a prompt depends on it: a reply is set apart by a blank row.
        let in_p = prompt_after.get(rel - 1).copied().unwrap_or(false);
        if in_f || in_p {
            continue;
        }
        let prev = buf.get(abs - 1).map_or("", |s| s.as_str());
        let next = buf.get(abs).map_or("", |s| s.as_str());

        if prev.starts_with("▸ ") || prev.starts_with("  ✓") || prev.starts_with("  ✗") {
            continue;
        }
        // A boundary between two thought lines would split one folded run into two summaries.
        if crate::app::strip_thought_prefix(prev).is_some()
            && crate::app::strip_thought_prefix(next).is_some()
        {
            continue;
        }
        let output = ertangle_core::COMMAND_OUTPUT_MARK;
        if prev.starts_with(output) && next.starts_with(output) {
            continue;
        }
        if next.starts_with("  ✓") || starts_empty_block(buf, abs) {
            continue;
        }
        if crate::markdown::is_table_row(prev) || crate::markdown::is_table_sep(prev) {
            continue;
        }
        if crate::markdown::is_table_row(next) || crate::markdown::is_table_sep(next) {
            continue;
        }

        return abs;
    }

    start
}

/// Whether an empty unnamed code block starts at line `at`. It draws nothing, so its fences are
/// kept with the line above, which has to be in the same slice.
fn starts_empty_block(buf: &std::collections::VecDeque<String>, at: usize) -> bool {
    let open = buf.get(at).and_then(|line| markdown::open_fence(line));
    open.is_some_and(|(open, lang)| {
        lang.is_empty()
            && buf
                .get(at.saturating_add(1))
                .is_some_and(|line| markdown::is_closing_fence(line, open))
    })
}

/// Tool calls and folded rows (`▸ ...`) and results (`  ✓ ...` / `  ✗ ...`), coloured.
fn tool_line(l: &str, theme: &crate::theme::Theme) -> Option<Line<'static>> {
    let style = if l.starts_with("▸ ") || l.starts_with("  ✓") {
        Style::default().fg(theme.muted)
    } else if l.starts_with("  ✗") {
        Style::default().fg(theme.error)
    } else {
        return None;
    };
    Some(Line::from(Span::styled(l.to_string(), style)))
}

/// A line of one style, cut with `…` at `width` columns.
fn cut_line(line: Line<'static>, width: usize) -> Line<'static> {
    let spans = line
        .spans
        .into_iter()
        .map(|s| Span::styled(truncate_width(&s.content, width), s.style));
    Line::from(spans.collect::<Vec<_>>())
}

/// Blank rows under the title of a center view.
pub(crate) fn view_gap(app: &App) -> u16 {
    u16::from(app.airy)
}

/// The panel of a center view: its title, then `gap` blank rows.
pub(crate) fn view_block(theme: &crate::theme::Theme, gap: u16) -> Block<'static> {
    panel_block(theme, false).padding(ratatui::widgets::Padding::new(1, 0, gap, 0))
}

/// Rows of a center view above its content: the title, and a blank row on a tall screen.
pub(crate) fn view_head(app: &App) -> u16 {
    1 + view_gap(app)
}

/// What is above a slice of the transcript: how many rows, and how many blank ones at the end.
#[derive(Clone, Copy, Default)]
pub(crate) struct Above {
    rows: usize,
    blanks: usize,
}

impl Above {
    pub(crate) fn of(lines: &[Line<'_>]) -> Self {
        Self {
            rows: lines.len(),
            blanks: trailing_blanks(lines),
        }
    }
}

fn is_blank(line: &Line<'_>) -> bool {
    line.spans.iter().all(|s| s.content.trim().is_empty())
}

fn trailing_blanks(lines: &[Line<'_>]) -> usize {
    lines.iter().rev().take_while(|l| is_blank(l)).count()
}

/// Rendered rows of the transcript with their links and metadata.
#[derive(Default)]
struct Rendered {
    lines: Vec<Line<'static>>,
    links: Vec<markdown::LinkTarget>,
    meta: Vec<markdown::WrapRowMeta>,
}

impl Rendered {
    /// Render the collected Markdown lines and empty `batch`.
    fn flush(
        &mut self,
        batch: &mut Vec<&str>,
        width: usize,
        above: Above,
        theme: &crate::theme::Theme,
        slots: &mut Vec<Option<TimeSlot>>,
    ) {
        if batch.is_empty() {
            return;
        }
        let mut renderer = markdown::Renderer::with_theme(theme);
        renderer.slots = std::mem::take(slots);
        let (lines, links, meta) = renderer.render_and_wrap_with_meta(
            batch,
            width,
            above.rows.saturating_add(self.lines.len()),
        );
        self.lines.extend(lines);
        self.links.extend(links);
        self.meta.extend(meta);
        batch.clear();
    }

    /// Add blank rows until at least `n` of them end the transcript. The first row needs none.
    fn space(&mut self, n: usize, above: Above) {
        if above.rows == 0 && self.lines.is_empty() {
            return;
        }
        let mut blanks = trailing_blanks(&self.lines);
        if blanks == self.lines.len() {
            blanks = blanks.saturating_add(above.blanks);
        }
        for _ in blanks..n {
            self.lines.push(Line::default());
            self.meta.push(markdown::WrapRowMeta {
                spacer: true,
                ..markdown::WrapRowMeta::default()
            });
        }
    }
}

/// Names shown instead of the labels that the transcript stores for the senders of prompts.
pub(crate) type SenderNames = std::collections::BTreeMap<String, String>;

/// The sessions whose title is shown elsewhere, so that a sender has the same name everywhere.
pub(crate) fn sender_names(app: &App) -> SenderNames {
    let state = &app.state;
    state
        .archived_sessions
        .values()
        .chain(state.sessions.values())
        .filter(|s| s.has_title())
        .map(|s| (s.label.clone(), sender_name(s)))
        .collect()
}

/// A session as the sender of a prompt, without the brackets that enclose the name.
fn sender_name(s: &ertangle_core::Session) -> String {
    if !s.has_title() {
        return s.label.clone();
    }
    let title = crate::sanitize_display_text(s.display_name())
        .replace('[', "(")
        .replace(']', ")");
    truncate_width(&title, crate::ui::TITLE_WIDTH)
}

/// `line` with the sender's label replaced by the name in `names`, if it is such a prompt.
fn with_sender_name<'a>(line: Cow<'a, str>, names: &SenderNames) -> Cow<'a, str> {
    let renamed = match ertangle_core::parse_prompt_line(&line) {
        Some((Some(label), text)) => names
            .get(label)
            .map(|name| format!("{}[{name}] {text}", ertangle_core::OTHER_PROMPT_MARK)),
        _ => None,
    };
    renamed.map_or(line, Cow::Owned)
}

/// How a slice of the transcript is laid out.
#[derive(Clone, Copy)]
pub(crate) struct SliceLayout<'a> {
    pub(crate) width: usize,
    /// Blank rows around prompts: one before the reply, two between turns, none before the output
    /// of a command. Without it only prompts in a row are set apart.
    pub(crate) airy: bool,
    pub(crate) above: Above,
    pub(crate) names: &'a SenderNames,
    pub(crate) slots: &'a TimeSlots,
    /// Index of the slice's first line in the transcript.
    pub(crate) first: usize,
}

pub(crate) fn render_transcript_slice<'a>(
    lines_iter: impl Iterator<Item = &'a String>,
    raw_md: bool,
    filter: &TranscriptFilter,
    now: Now<'_>,
    layout: SliceLayout<'_>,
    theme: &crate::theme::Theme,
) -> (
    Vec<Line<'static>>,
    Vec<markdown::LinkTarget>,
    Vec<markdown::WrapRowMeta>,
) {
    let SliceLayout {
        width,
        airy,
        above,
        names,
        slots,
        first,
    } = layout;
    let mut prompts = Vec::new();
    let src = crate::app::visible_transcript_marking(lines_iter, filter, now, &mut prompts);
    let src: Vec<Cow<'_, str>> = src
        .into_iter()
        .map(|line| with_sender_name(line, names))
        .collect();
    let mut src_slots = vec![None; src.len()];
    for (at, index) in prompts {
        if let Some(slot) = src_slots.get_mut(at) {
            *slot = slots.at(first.saturating_add(index));
        }
    }
    if raw_md {
        let lines: Vec<Line<'static>> = src
            .iter()
            .map(|l| Line::raw(crate::sanitize_display_text(l.as_ref()).into_owned()))
            .collect();
        let (wrapped, meta) = markdown::wrap_lines_with_meta(lines, width);
        (wrapped, Vec::new(), meta)
    } else {
        let mut out = Rendered::default();
        let mut batch: Vec<&str> = Vec::new();
        let mut batch_slots = Vec::new();
        let mut fence: Option<markdown::FenceOpen> = None;
        let mut in_prompt = false;
        for (l, slot) in src.iter().zip(&src_slots) {
            let s: &str = l.as_ref();
            let mut after_prompt = false;
            if in_prompt {
                if s.starts_with("  ") {
                    batch.push(s);
                    batch_slots.push(*slot);
                    continue;
                }
                in_prompt = false;
                after_prompt = true;
            }
            if let Some(open) = fence {
                if markdown::is_closing_fence(s, open) {
                    fence = None;
                }
                batch.push(s);
                batch_slots.push(*slot);
                continue;
            }
            let is_prompt = ertangle_core::parse_prompt_line(s).is_some();
            // What a command printed hangs below it, without a gap.
            let is_output = after_prompt && s.starts_with(ertangle_core::COMMAND_OUTPUT_MARK);
            let gap = match (airy, after_prompt, is_prompt) {
                // Prompts sent one after another belong to the same turn.
                (true, true, _) => 1,
                (true, false, true) => 2,
                // Without a gap their bars would join and look like one prompt.
                (false, true, true) => 1,
                _ => 0,
            };
            if gap > 0 && !is_output && !s.trim().is_empty() {
                out.flush(&mut batch, width, above, theme, &mut batch_slots);
                out.space(gap, above);
            }
            if is_prompt {
                in_prompt = true;
                batch.push(s);
                batch_slots.push(*slot);
            } else if let Some(line) = tool_line(crate::sanitize_display_text(s).as_ref(), theme) {
                out.flush(&mut batch, width, above, theme, &mut batch_slots);
                // Folded activity takes one row. Summaries are owned, the agent's lines borrowed.
                let folded = !filter.show_tools || matches!(l, Cow::Owned(_));
                let (lines, mut meta) = if folded && s.starts_with("▸ ") {
                    let row = markdown::WrapRowMeta::default();
                    (vec![cut_line(line, width)], vec![row])
                } else {
                    markdown::wrap_line_with_meta(line, width)
                };
                let source = markdown::SourceLine::new(s, markdown::SourceKind::Text);
                let source = std::sync::Arc::new(source);
                for row in &mut meta {
                    row.source = Some(std::sync::Arc::clone(&source));
                }
                out.lines.extend(lines);
                out.meta.extend(meta);
            } else {
                if let Some((open, _)) = markdown::open_fence(s) {
                    fence = Some(open);
                }
                batch.push(s);
                batch_slots.push(*slot);
            }
        }
        out.flush(&mut batch, width, above, theme, &mut batch_slots);
        (out.lines, out.links, out.meta)
    }
}

pub(crate) fn build_transcript_lines(
    app: &App,
    id: &SessionId,
    width: usize,
) -> (
    Vec<Line<'static>>,
    Vec<markdown::LinkTarget>,
    Vec<markdown::WrapRowMeta>,
) {
    let theme = app.theme.clone();
    let buf = match app.state.transcripts.get(id) {
        Some(b) => b,
        None => return (Vec::new(), Vec::new(), Vec::new()),
    };
    let slots = transcript_time_slots(app, id, buf, 0, width);
    let mut now = session_now(app, id);
    if app.view == CenterView::Grid {
        // The panes have no live row.
        now = now.without_live_row();
    }
    render_transcript_slice(
        buf.iter(),
        app.raw_md,
        &app.transcript_filter(),
        now,
        SliceLayout {
            width,
            airy: app.airy && app.view != CenterView::Grid,
            above: Above::default(),
            names: &sender_names(app),
            slots: &slots,
            first: 0,
        },
        &theme,
    )
}

/// The date the prompt times are laid out for; `None` while they are switched off.
pub(crate) fn prompt_time_day(app: &App) -> Option<jiff::civil::Date> {
    app.prompt_times
        .then(|| crate::prompt_time::today(ertangle_core::now_millis()))
        .flatten()
}

/// The room kept for the prompt times of `buf` from line `from` on.
fn transcript_time_slots(
    app: &App,
    id: &SessionId,
    buf: &std::collections::VecDeque<String>,
    from: usize,
    width: usize,
) -> TimeSlots {
    let log = app
        .prompt_times
        .then(|| app.state.prompt_logs.get(id))
        .flatten();
    let room = width.saturating_sub(markdown::BAR_WIDTH);
    TimeSlots::new(buf, from, log, room, ertangle_core::now_millis())
}

/// Draws the time of the prompt that starts on `line`, if it shows one.
pub(crate) fn paint_prompt_time(
    app: &App,
    id: Option<&str>,
    line: Line<'static>,
    meta: Option<&markdown::WrapRowMeta>,
    width: usize,
) -> Line<'static> {
    if !app.prompt_times {
        return line;
    }
    let log = id.and_then(|id| app.state.prompt_logs.get(id));
    let now = ertangle_core::now_millis();
    let style = crate::ui::meta(&app.theme);
    crate::prompt_time::paint(&line, meta, log, width, now, style).unwrap_or(line)
}

pub(crate) fn update_transcript_cache(
    app: &mut App,
    id: &SessionId,
    width: usize,
    area_width: u16,
) {
    let theme = app.theme.clone();
    let buf = match app.state.transcripts.get(id) {
        Some(b) => b,
        None => {
            app.md_cache = None;
            return;
        }
    };
    // Not `session_now`: the cache is changed while this is borrowed.
    let now = app
        .state
        .sessions
        .get(id)
        .map_or_else(Now::default, Now::of);
    let curr_stamp = transcript_stamp(app, id);
    let filter = app.transcript_filter();
    let airy = app.airy;
    let names = sender_names(app);
    let day = prompt_time_day(app);
    let cached_from = app.md_cache.as_ref().map_or(0, |c| c.prefix_raw_len);
    let layout = |first: usize, above: Above, slots| SliceLayout {
        width,
        airy,
        above,
        names: &names,
        slots,
        first,
    };

    let can_incremental = if let Some(c) = &app.md_cache {
        c.session == *id
            && c.raw == app.raw_md
            && c.width == area_width
            && c.airy == airy
            && c.filter == filter
            && c.names == names
            && c.day == day
            && buf.len() >= c.prefix_raw_len
            && (c.prefix_raw_len == 0 || {
                let front_ok = buf.front().map_or(0, String::len) == c.prefix_front_len
                    && buf.front().map_or(0, |s| fnv1a(s.as_bytes())) == c.prefix_front_hash;
                let last_prefix_line = &buf[c.prefix_raw_len - 1];
                let last_prefix_ok = last_prefix_line.len() == c.prefix_last_len
                    && fnv1a(last_prefix_line.as_bytes()) == c.prefix_last_hash;
                front_ok && last_prefix_ok
            })
    } else {
        false
    };

    let from = if can_incremental { cached_from } else { 0 };
    let slots = transcript_time_slots(app, id, buf, from, width);
    let mut incremental_done = false;
    if can_incremental {
        if let Some(c) = app.md_cache.as_mut() {
            c.lines.truncate(c.prefix_lines_count);
            c.row_meta.truncate(c.prefix_lines_count);
            c.links.truncate(c.prefix_links_count);

            // Fold any newly safe prefix lines BEFORE rendering the tail so we never render the tail twice.
            if buf.len() > c.prefix_raw_len.saturating_add(32) {
                let new_safe = find_safe_boundary_from(buf, c.prefix_raw_len);
                if new_safe > c.prefix_raw_len {
                    let (mid_lines, mid_links, mid_meta) = render_transcript_slice(
                        buf.range(c.prefix_raw_len..new_safe),
                        app.raw_md,
                        &filter,
                        Now::default(),
                        layout(c.prefix_raw_len, Above::of(&c.lines), &slots),
                        &theme,
                    );
                    c.prefix_lines_count += mid_lines.len();
                    c.prefix_links_count += mid_links.len();
                    c.lines.extend(mid_lines);
                    c.links.extend(mid_links);
                    c.row_meta.extend(mid_meta);

                    c.prefix_raw_len = new_safe;
                    if let Some(last_line) = buf.get(new_safe.saturating_sub(1)) {
                        c.prefix_last_len = last_line.len();
                        c.prefix_last_hash = fnv1a(last_line.as_bytes());
                    }
                    if let Some(front_line) = buf.front() {
                        c.prefix_front_len = front_line.len();
                        c.prefix_front_hash = fnv1a(front_line.as_bytes());
                    }
                }
            }

            let (tail_lines, tail_links, tail_meta) = render_transcript_slice(
                buf.range(c.prefix_raw_len..buf.len()),
                app.raw_md,
                &filter,
                now,
                layout(c.prefix_raw_len, Above::of(&c.lines), &slots),
                &theme,
            );
            c.lines.extend(tail_lines);
            c.links.extend(tail_links);
            c.row_meta.extend(tail_meta);
            c.stamp = curr_stamp;
            incremental_done = true;
        }
    }
    if !incremental_done {
        let safe_boundary = find_safe_boundary(buf);
        let (lines, links, row_meta, prefix_lines_count, prefix_links_count) = if safe_boundary > 0
        {
            let (mut p_lines, mut p_links, mut p_meta) = render_transcript_slice(
                buf.range(0..safe_boundary),
                app.raw_md,
                &filter,
                Now::default(),
                layout(0, Above::default(), &slots),
                &theme,
            );
            let p_len = p_lines.len();
            let p_links_len = p_links.len();

            let (t_lines, t_links, t_meta) = render_transcript_slice(
                buf.range(safe_boundary..buf.len()),
                app.raw_md,
                &filter,
                now,
                layout(safe_boundary, Above::of(&p_lines), &slots),
                &theme,
            );

            p_lines.extend(t_lines);
            p_links.extend(t_links);
            p_meta.extend(t_meta);
            (p_lines, p_links, p_meta, p_len, p_links_len)
        } else {
            let (all_lines, all_links, all_meta) = render_transcript_slice(
                buf.iter(),
                app.raw_md,
                &filter,
                now,
                layout(0, Above::default(), &slots),
                &theme,
            );
            (all_lines, all_links, all_meta, 0, 0)
        };

        let prefix_front_len = buf.front().map_or(0, String::len);
        let prefix_front_hash = buf.front().map_or(0, |s| fnv1a(s.as_bytes()));
        let prefix_last_len = if safe_boundary > 0 {
            buf[safe_boundary - 1].len()
        } else {
            0
        };
        let prefix_last_hash = if safe_boundary > 0 {
            fnv1a(buf[safe_boundary - 1].as_bytes())
        } else {
            0
        };

        app.md_cache = Some(MdCache {
            session: id.clone(),
            stamp: curr_stamp,
            raw: app.raw_md,
            width: area_width,
            airy,
            filter,
            names,
            day,
            lines,
            links,
            row_meta,
            prefix_raw_len: safe_boundary,
            prefix_lines_count,
            prefix_links_count,
            prefix_front_hash,
            prefix_front_len,
            prefix_last_hash,
            prefix_last_len,
        });
    }

    app.last_rebuild = std::time::Instant::now();
    app.rebuild_pending = false;
}

/// Build dimmed, wrapped lines for prompts not yet in the transcript of `id`: first those sent
/// while the agent was busy and not taken yet (`等待送達`), then those waiting in the daemon queue
/// (`排隊中`). Kept outside `MdCache` so changes render on the next frame and search /
/// selection indices over delivered transcript lines remain unchanged.
pub(crate) fn queued_prompt_lines(app: &App, id: &SessionId, width: usize) -> Vec<Line<'static>> {
    let pending = app
        .state
        .pending_prompts
        .get(id)
        .into_iter()
        .flatten()
        .map(|p| {
            let head = match p.from.as_deref() {
                None => String::new(),
                Some(f) => {
                    let name = app
                        .state
                        .sessions
                        .get(f)
                        .map_or_else(|| f.to_string(), sender_name);
                    format!("[{name}] ")
                }
            };
            (head, p.text.as_str())
        });
    let queued = app
        .state
        .queues
        .get(id)
        .into_iter()
        .flatten()
        .map(|item| (String::new(), item.as_str()));
    let mut prompts = dim_prompts(app, pending, &tr!("等待送達 · S 立即送出"), width);
    prompts.extend(dim_prompts(app, queued, &tr!("排隊中"), width));
    // A blank row keeps the bars of two prompts apart.
    prompts.join(&Line::default())
}

/// The rows of each prompt, dimmed and behind a bar (`head`, first line, `…` when it has more, `[tag]`), wrapped to `width`.
fn dim_prompts<'a>(
    app: &App,
    items: impl Iterator<Item = (String, &'a str)>,
    tag: &str,
    width: usize,
) -> Vec<Vec<Line<'static>>> {
    let dim = Style::default()
        .fg(app.theme.muted)
        .add_modifier(Modifier::DIM);
    let tag = format!(" [{tag}]");
    let mut out = Vec::new();
    for (head, item) in items {
        let mut lines = item.split('\n');
        let first = lines.next().unwrap_or("").trim_end_matches('\r');
        let multiline = lines.next().is_some();
        let sanitized = crate::sanitize_display_text(first);
        let preview = if multiline {
            format!("{sanitized}…")
        } else {
            sanitized.into_owned()
        };
        let line = Line::from(vec![
            Span::styled(head, dim),
            Span::styled(preview, dim),
            Span::styled(tag.clone(), dim),
        ]);
        out.push(markdown::wrap_behind_bar(line, &[], 0, width, dim).0);
    }
    out
}

/// The hyperlink settings for a session's text. Files of a session on another host get no links.
fn transcript_osc8(app: &App, session: Option<&str>) -> Option<crate::hyperlink::Osc8> {
    let mut osc8 = app.osc8.clone()?;
    if app.session_is_remote(session) {
        osc8.file_host = None;
    }
    Some(osc8)
}

/// The animated row below the transcript of a busy session: the call in flight with its time, or
/// the latest thought. It is there before the first token arrives, and it is not part of the
/// cached transcript because it changes with every frame.
fn live_row(app: &App, id: &SessionId, width: usize) -> Option<Line<'static>> {
    let session = app.state.sessions.get(id)?;
    let now = Now::of(session);
    let (label, time) = match now.live {
        Live::Nothing => return None,
        Live::Tool => {
            let tool = crate::app::tool_in_flight(now.tools)?;
            let secs = ertangle_core::now_millis().saturating_sub(tool.started_ms) / 1000;
            (crate::app::tool_label(tool), format!(" ({secs}s)"))
        }
        Live::Thinking => (thinking_label(app, id), String::new()),
    };
    let label = crate::sanitize_display_text(&label).into_owned();
    let room = width.saturating_sub(2).saturating_sub(time.width());
    Some(Line::from(vec![
        Span::styled(spinner_frame(), Style::default().fg(app.theme.success)),
        Span::styled(
            format!(" {}{time}", truncate_width(&label, room)),
            crate::ui::meta(&app.theme),
        ),
    ]))
}

/// `思考中` with the latest thought, unless the transcript shows the thoughts themselves.
fn thinking_label(app: &App, id: &SessionId) -> String {
    let thought = app
        .state
        .transcripts
        .get(id)
        .filter(|_| !app.show_thoughts)
        .and_then(|buf| {
            buf.iter()
                .rev()
                .map_while(|line| crate::app::strip_thought_prefix(line))
                .map(str::trim)
                .find(|s| !s.is_empty())
        });
    match thought {
        Some(thought) => tr!("思考中 · {thought}", thought = thought),
        None => tr!("思考中..."),
    }
}

pub(crate) fn draw_transcript(f: &mut TuiFrame, area: Rect, app: &mut App) {
    let theme = app.theme.clone();
    let selected = app.selected_id();
    // One column of padding on the left, one on the right for the scrollbar.
    let inner_w = area.width.saturating_sub(2).max(8) as usize;

    let mut need_rebuild = match (&app.md_cache, &selected) {
        (Some(c), Some(id)) => {
            c.session != *id
                || c.raw != app.raw_md
                || c.width != area.width
                || c.airy != app.airy
                || c.filter != app.transcript_filter()
                || c.names != sender_names(app)
                || c.day != prompt_time_day(app)
                || (c.stamp != transcript_stamp(app, id) && {
                    // Append-only update: throttle to avoid recomputing the entire cache on every streaming delta.
                    let due = app.last_rebuild.elapsed() >= MD_REBUILD_INTERVAL;
                    app.rebuild_pending = !due;
                    due
                })
        }
        _ => true,
    };
    if selected.is_none() && app.md_cache.is_none() {
        need_rebuild = false;
    }
    if need_rebuild {
        match &selected {
            Some(id) => {
                if app.md_cache.as_ref().map(|c| &c.session) != Some(id) {
                    app.transcript_scroll = None; // Return to follow mode when switching sessions
                    app.selection = None;
                }
                update_transcript_cache(app, id, inner_w, area.width);
            }
            None => app.md_cache = None,
        }
        // Displayed lines changed, so recompute search matches.
        crate::search::refresh(app);
    }

    let mut queued_lines = selected
        .as_ref()
        .map(|id| queued_prompt_lines(app, id, inner_w))
        .unwrap_or_default();
    let md_len = app.md_cache.as_ref().map_or(0, |c| c.lines.len());
    let ends_in_text = app
        .md_cache
        .as_ref()
        .and_then(|c| c.lines.last())
        .is_some_and(|l| !is_blank(l));
    // Prompts on their way are a turn of their own.
    if app.airy && ends_in_text && !queued_lines.is_empty() {
        queued_lines.insert(0, Line::default());
    }

    let head = view_head(app);
    let viewport = usize::from(area.height.saturating_sub(head));
    let total = md_len.saturating_add(queued_lines.len());
    app.transcript_viewport = viewport;
    app.transcript_total = total;
    app.transcript_area = area;
    app.transcript_inner_w = inner_w;

    let last_page = total.saturating_sub(viewport);
    // Do not resume auto-follow while searching so new output doesn't scroll the current match away.
    if app.search.is_none() && app.transcript_scroll.is_some_and(|o| o >= last_page) {
        app.transcript_scroll = None;
    }
    // Scrolled up: the last row tells the way back.
    let away =
        viewport >= MIN_ROWS_FOR_JUMP && app.transcript_scroll.is_some_and(|o| o < last_page);

    let live = selected
        .as_ref()
        .filter(|_| app.transcript_scroll.is_none())
        .and_then(|id| live_row(app, id, inner_w));

    // The indicator is set apart from the text above it, like a reply.
    let live_gap = app.airy
        && live.is_some()
        && match queued_lines.last() {
            Some(_) => true,
            None => ends_in_text,
        };
    let bottom_rows = usize::from(live.is_some())
        .saturating_add(usize::from(live_gap))
        .saturating_add(usize::from(away));
    let content_viewport = viewport.saturating_sub(bottom_rows);
    let max_off = total.saturating_sub(content_viewport);
    let off = match app.transcript_scroll {
        Some(o) => o.min(max_off),
        None => max_off,
    };

    let selected_session = selected
        .as_ref()
        .and_then(|id| app.state.sessions.get(id))
        .cloned();
    let current_branch = selected_session
        .as_ref()
        .and_then(|s| app.session_branch(s));
    let title = transcript_title(
        app,
        selected_session.as_ref(),
        current_branch.as_deref(),
        usize::from(area.width),
    );

    let selection = app.selection;
    let mut visible: Vec<Line> = Vec::new();
    let mut wants = crate::highlighting::Wants::default();
    if let Some(c) = &app.md_cache {
        wants = crate::highlighting::Wants::near(&c.row_meta, off, content_viewport);
        for (idx, line) in c.lines.iter().enumerate().skip(off).take(content_viewport) {
            let coloured = c
                .row_meta
                .get(idx)
                .and_then(|meta| meta.code.as_ref())
                .map(|code| crate::highlighting::paint(line.clone(), code, &theme));
            let line = coloured.as_ref().unwrap_or(line);
            let line = match selection.and_then(|sel| selection_columns(sel, idx, inner_w)) {
                Some((from, to)) => highlight_columns(line, from, to),
                None => line.clone(),
            };
            let line = match crate::search::mark(app, idx) {
                Some(current) => crate::search::highlight(&line, current, &theme),
                None => line,
            };
            let meta = c.row_meta.get(idx);
            let line = paint_prompt_time(app, selected.as_deref(), line, meta, inner_w);
            visible.push(line);
        }
    }
    crate::highlighting::request(crate::highlighting::Slot::Transcript, wants);
    let rem = content_viewport.saturating_sub(visible.len());
    if rem > 0 && !queued_lines.is_empty() {
        let q_skip = off.saturating_sub(md_len);
        visible.extend(queued_lines.into_iter().skip(q_skip).take(rem));
    }
    if visible.is_empty() {
        visible.push(Line::styled(
            if selected.is_some() {
                tr!("這裡會顯示 agent 的輸出。")
            } else {
                tr!("尚無 session。按 n 建立，或按 i 直接輸入 prompt。")
            },
            Style::default().fg(theme.muted),
        ));
    }

    if let Some(live) = live {
        if live_gap && !visible.is_empty() {
            visible.push(Line::default());
        }
        if visible.len() < viewport {
            visible.push(live);
        }
    }

    f.render_widget(panel_block(&theme, false).title(title), area);
    app.transcript_offset = off;
    // Below the title and its gap, after the padding column and before the scrollbar.
    let text_area = Rect {
        x: area.x.saturating_add(1),
        y: area.y.saturating_add(head),
        width: area.width.saturating_sub(2),
        height: area.height.saturating_sub(head),
    }
    .intersection(area);
    f.render_widget(Paragraph::new(visible), text_area);
    let body = Rect {
        height: u16::try_from(content_viewport)
            .unwrap_or(u16::MAX)
            .min(text_area.height),
        ..text_area
    };
    crate::hover::paint_transcript(app, f.buffer_mut(), body, off);
    if let (Some(osc8), Some(c)) = (transcript_osc8(app, selected.as_deref()), &app.md_cache) {
        let cwd = selected_session
            .as_ref()
            .filter(|s| !s.cwd.is_empty())
            .map(|s| std::path::Path::new(&s.cwd));
        let links = crate::hyperlink::row_links(
            &c.lines,
            &c.row_meta,
            &c.links,
            off..off.saturating_add(content_viewport),
            cwd,
            &osc8,
        );
        crate::hyperlink::record(f.buffer_mut(), body, off, &links);
    }

    if total > content_viewport {
        let sb_area = Rect {
            x: area.x + area.width.saturating_sub(1),
            y: text_area.y,
            width: 1,
            height: text_area.height,
        };
        render_scrollbar(f, sb_area, max_off, off, &theme);
    }
    app.jump_area = if away {
        draw_jump_to_latest(f, text_area, app)
    } else {
        Rect::default()
    };
}

/// Fewest rows of transcript that leave one for the way back to the latest output.
const MIN_ROWS_FOR_JUMP: usize = 3;

/// The way back to the latest output, in the last row of `area` where the live row stands while
/// following. Returns where it can be clicked.
fn draw_jump_to_latest(f: &mut TuiFrame, area: Rect, app: &App) -> Rect {
    // `End` moves the cursor of the input while typing.
    let text = if app.mode == Mode::Normal {
        tr!("↓ 回到最新 (End)")
    } else {
        tr!("↓ 回到最新")
    };
    let width = u16::try_from(text.width())
        .unwrap_or(u16::MAX)
        .min(area.width);
    let hint = Rect {
        y: area.bottom().saturating_sub(1),
        width,
        height: 1,
        ..area
    }
    .intersection(area);
    f.render_widget(
        Paragraph::new(Line::styled(text, crate::ui::meta(&app.theme))),
        hint,
    );
    hint
}

/// Title row of the Transcript: who it is (project when the scope spans several, label), context
/// usage and model. Everything else appears only while it is out of the ordinary: an unusual
/// branch, a limit, a low cache hit rate, a cold cache, background processes, a permission that
/// is not `auto`. The quota panel lists the full details.
/// Parts that do not fit in `width` columns are dropped whole from the end.
pub(crate) fn transcript_title(
    app: &App,
    session: Option<&ertangle_core::Session>,
    branch: Option<&str>,
    width: usize,
) -> Line<'static> {
    transcript_title_at(app, session, branch, width, ertangle_core::now_millis())
}

pub(crate) fn transcript_title_at(
    app: &App,
    session: Option<&ertangle_core::Session>,
    branch: Option<&str>,
    width: usize,
    now_ms: u64,
) -> Line<'static> {
    let theme = &app.theme;
    let Some(s) = session else {
        // The empty state below says what to do.
        return Line::default();
    };
    let muted = crate::ui::meta(theme);
    let warn = Style::default().fg(theme.warn);
    let mut parts: Vec<(String, Style)> = Vec::new();
    if app.effective_project_scope().is_none() {
        parts.push((
            format!("[{}]", project_name(s.project_root(), &all_roots(app))),
            muted,
        ));
    }
    parts.push((
        s.display_name().to_string(),
        panel_title_style(theme, app.sidebar_focus.is_none()),
    ));
    if let Some(c) = s.context {
        parts.push((format!("ctx {}", c.short()), context_style(&c, theme)));
    }
    parts.push((model_name(s), muted));
    if let Some(hit) = s.limit_hit.filter(|_| s.is_stopped_at_limit()) {
        parts.push((hit.describe(), Style::default().fg(theme.error)));
    } else if let Some((usage, _)) = s
        .limit_usage()
        .filter(|(_, pct)| *pct >= ertangle_daemon::config::DEFAULT_BUDGET_WARN_PERCENT)
    {
        parts.push((usage, warn));
    }
    if let Some(cache_pct) = s
        .cost
        .cache_hit_percent()
        .filter(|_| s.cost.is_cache_hit_low())
    {
        parts.push((format!("CR {cache_pct}%"), warn));
    }
    if app.is_cache_cold_hint(s, now_ms) {
        parts.push(("cold".to_string(), warn));
    }
    if !s.bg_procs.is_empty() {
        let count = s.bg_procs.len();
        let name = s.bg_procs.first().map_or("", |p| p.name.as_str());
        let more = if count > 1 { "…" } else { "" };
        let style = if s.status == SessionStatus::Idle {
            warn
        } else {
            muted
        };
        parts.push((format!("bg:{count} ({name}{more})"), style));
    }
    if s.permission != PermissionPolicy::Auto {
        parts.push((format!("perm {}", s.permission.id()), muted));
    }
    if let Some(b) = branch.filter(|b| is_unusual_branch(b, &s.label)) {
        parts.push((format!("@{b}"), muted));
    }

    // Leading space, the parts joined by " · ", one trailing space left free.
    let budget = width.saturating_sub(2);
    let mut spans = vec![Span::raw(" ")];
    let mut used = 0usize;
    for (i, (text, style)) in parts.into_iter().enumerate() {
        let sep = if i == 0 { "" } else { " · " };
        let w = sep.width().saturating_add(text.width());
        if used.saturating_add(w) > budget {
            // The label is always shown, shortened if needed.
            if i <= 1 && used < budget {
                let room = budget.saturating_sub(used).saturating_sub(sep.width());
                spans.push(Span::styled(sep, muted));
                spans.push(Span::styled(truncate_width(&text, room), style));
            }
            break;
        }
        used = used.saturating_add(w);
        if !sep.is_empty() {
            spans.push(Span::styled(sep, muted));
        }
        spans.push(Span::styled(text, style));
    }
    Line::from(spans)
}

/// Colour of the context usage: muted until the window is nearly full.
pub(crate) fn context_style(
    usage: &ertangle_core::ContextUsage,
    theme: &crate::theme::Theme,
) -> Style {
    match usage.percent() {
        Some(p) if p >= 92.0 => Style::default().fg(theme.error),
        Some(p) if p >= 80.0 => Style::default().fg(theme.warn),
        _ => crate::ui::meta(theme),
    }
}

/// Model of `s`, or its agent when it reports none. The agent is added only when the model name
/// does not already say it (`codex:gpt-5`, but `claude-sonnet-4-5`).
pub(crate) fn model_name(s: &ertangle_core::Session) -> String {
    let agent = s.kind.id();
    match s.model.as_deref().filter(|m| !m.is_empty()) {
        Some(m) if m.starts_with(agent) => m.to_string(),
        Some(m) => format!("{agent}:{m}"),
        None => agent.to_string(),
    }
}

/// Whether the branch tells more than the session name does: not the main branch, nor the
/// worktree branch named after the session.
pub(crate) fn is_unusual_branch(branch: &str, label: &str) -> bool {
    !matches!(branch, "main" | "master") && !branch.ends_with(label)
}

pub(crate) fn diff_line_style(l: &str, theme: &crate::theme::Theme) -> Style {
    if l.starts_with("+++") || l.starts_with("---") || l.starts_with("index ") {
        // Repeats what the `diff` line above already says.
        Style::default().fg(theme.muted)
    } else if l.starts_with("▸ ") || l.starts_with("diff ") {
        Style::default()
            .fg(theme.diff_hunk)
            .add_modifier(Modifier::BOLD)
    } else if l.starts_with("@@") {
        Style::default().fg(theme.info)
    } else if l.starts_with('+') {
        Style::default().fg(theme.diff_add)
    } else if l.starts_with('-') {
        Style::default().fg(theme.diff_del)
    } else {
        Style::default()
    }
}

pub(crate) fn draw_diff(f: &mut TuiFrame, area: Rect, app: &App) {
    let theme = app.theme.clone();
    let file_part = crate::diff::current_file_progress(app)
        .map(|(idx, total, path)| format!("· [{idx}/{total}] {path}  "))
        .unwrap_or_default();
    let title = match app.selected_id() {
        Some(id) => match app.state.sessions.get(&id) {
            Some(s) => tr!(
                " Diff: {label} ({branch})  {file_part}+{added} -{removed} ",
                label = s.display_name(),
                branch = s.branch.as_deref().unwrap_or("main"),
                file_part = file_part,
                added = app.diff_added,
                removed = app.diff_removed,
            ),
            None => " Diff ".into(),
        },
        None => {
            if file_part.is_empty() {
                " Diff ".into()
            } else {
                format!(" Diff {file_part}")
            }
        }
    };

    let items: Vec<ListItem> = if app.diff_lines.is_empty() {
        vec![ListItem::new(Line::styled(
            tr!("尚無 diff 資料，按 r 重新載入。"),
            Style::default().fg(theme.muted),
        ))]
    } else {
        app.diff_lines
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let (old, new) = app.diff_gutter.get(i).copied().unwrap_or((None, None));
                let g_old = old
                    .map(|n| format!("{n:>4}"))
                    .unwrap_or_else(|| "    ".into());
                let g_new = new
                    .map(|n| format!("{n:>4}"))
                    .unwrap_or_else(|| "    ".into());
                let spans = vec![
                    Span::styled(format!("{g_old} "), Style::default().fg(theme.muted)),
                    Span::styled(format!("{g_new} "), Style::default().fg(theme.muted)),
                    Span::styled("│ ", Style::default().fg(theme.border)),
                    Span::styled(
                        crate::sanitize_display_text(l).into_owned(),
                        match crate::search::mark(app, i) {
                            Some(current) => diff_line_style(l, &theme)
                                .patch(crate::search::mark_style(current, &theme)),
                            None => diff_line_style(l, &theme),
                        },
                    ),
                ];
                ListItem::new(Line::from(spans))
            })
            .collect()
    };

    let mut list_state = ListState::default();
    if !app.diff_lines.is_empty() {
        list_state.select(Some(app.diff_cursor.min(app.diff_lines.len() - 1)));
    }
    // The right padding column is the scrollbar's.
    let block = panel_block(&theme, false)
        .padding(ratatui::widgets::Padding::new(1, 1, view_gap(app), 0))
        .title(Line::styled(
            title,
            panel_title_style(&theme, app.sidebar_focus.is_none()),
        ));
    // A tint, not reverse video: reversing would turn each coloured column (old line number,
    // new line number, text) into a block of its own colour.
    let list = List::new(items)
        .block(block)
        .highlight_style(theme.selection())
        .highlight_symbol(Line::styled("▌ ", Style::default().fg(theme.accent)));
    f.render_stateful_widget(list, area, &mut list_state);

    // The title and its gap take the first rows.
    let head = view_head(app);
    let viewport = usize::from(area.height.saturating_sub(head));
    let total = app.diff_lines.len();
    if total > viewport {
        let max_off = total - viewport;
        let pos = app.diff_cursor.saturating_sub(viewport / 2).min(max_off);
        let sb_area = Rect {
            x: area.x + area.width.saturating_sub(1),
            y: area.y + head,
            width: 1,
            height: area.height.saturating_sub(head),
        };
        render_scrollbar(f, sb_area, max_off, pos, &theme);
    }
}

pub(crate) fn draw_worktrees(f: &mut TuiFrame, area: Rect, app: &App) {
    let theme = app.theme.clone();
    let mut lines: Vec<Line> = Vec::new();
    if app.worktrees.is_empty() {
        lines.push(Line::styled(
            tr!("目前沒有獨立 worktree。建立 session 時按 Ctrl-T 開啟。"),
            Style::default().fg(theme.muted),
        ));
    } else {
        for wt in &app.worktrees {
            let state_tag = if wt.live { "● live" } else { "✓ exited" };
            lines.push(Line::from(vec![
                Span::styled(
                    format!(
                        "{:<20} ",
                        app.state
                            .sessions
                            .get(&wt.session)
                            .map_or(wt.label.as_str(), |s| s.display_name())
                    ),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("@{}  ", wt.branch),
                    Style::default().fg(theme.accent),
                ),
                Span::raw(format!("{state_tag}  {}  ({})", wt.summary, wt.path)),
            ]));
        }
    }
    let block = view_block(&theme, view_gap(app)).title(Line::styled(
        " Worktrees ",
        panel_title_style(&theme, app.sidebar_focus.is_none()),
    ));
    let para = Paragraph::new(lines)
        .block(block)
        .wrap(Wrap { trim: false });
    f.render_widget(para, area);
}

pub(crate) fn draw_bus(f: &mut TuiFrame, area: Rect, app: &App) {
    let theme = app.theme.clone();
    // The title on top, one column of padding on the left.
    let inner_w = area.width.saturating_sub(1) as usize;
    let inner_h = area.height.saturating_sub(1) as usize;
    let mut lines: Vec<Line> = Vec::new();

    for q in app.state.pending_questions.values() {
        let default_header = tr!("提問");
        let header_str = q.header.as_deref().unwrap_or(&default_header);
        let q_budget = inner_w.saturating_sub(10).max(12);
        lines.push(Line::from(vec![
            Span::styled(
                tr!("◆ 提問 "),
                Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
            ),
            Span::raw(truncate_width(
                &tr!(
                    "{header}：{question}",
                    header = header_str,
                    question = q.question
                ),
                q_budget,
            )),
        ]));
    }
    if !app.state.pending_questions.is_empty() {
        lines.push(Line::styled(
            truncate_width(&tr!("  [Enter] 回答問題  [w] 跳到下一個待處理"), inner_w),
            Style::default().fg(theme.muted),
        ));
    }

    for p in app.state.pending_permissions.values() {
        let p_budget = inner_w.saturating_sub(10).max(12);
        lines.push(Line::from(vec![
            Span::styled(
                tr!("◆ 核准 "),
                Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
            ),
            Span::raw(truncate_width(&crate::approval::summary(p), p_budget)),
        ]));
    }
    if !app.state.pending_permissions.is_empty() {
        lines.push(Line::styled(
            truncate_width(
                &tr!("  [a] 允許一次  [A] 相同操作都允許  [d] 拒絕"),
                inner_w,
            ),
            Style::default().fg(theme.muted),
        ));
    }

    let task_ids = crate::tasks::active_bus_task_ids(app);
    if !task_ids.is_empty() && inner_h > lines.len() + 1 {
        let max_tasks = (inner_h / 2).max(2);
        let mut shown = 0usize;
        for id in &task_ids {
            if shown >= max_tasks {
                break;
            }
            let Some(t) = app.state.tasks.get(id) else {
                continue;
            };
            let color = match t.status {
                ertangle_core::TaskStatus::Done => theme.success,
                ertangle_core::TaskStatus::Doing | ertangle_core::TaskStatus::Review => {
                    theme.accent
                }
                ertangle_core::TaskStatus::Blocked => theme.error,
                ertangle_core::TaskStatus::Todo => theme.label,
            };
            let tag = format!("[{}] ", t.status.id());
            let title_w = inner_w
                .saturating_sub(UnicodeWidthStr::width(tag.as_str()))
                .max(8);
            lines.push(Line::from(vec![
                Span::styled(tag, Style::default().fg(color)),
                Span::raw(truncate_width(&t.title, title_w)),
            ]));
            shown += 1;
        }
        let hidden_tasks = task_ids.len().saturating_sub(shown);
        let note = if hidden_tasks > 0 {
            format!("+{hidden_tasks} ")
        } else {
            String::new()
        };
        let rule = "─".repeat(inner_w.saturating_sub(note.width()));
        lines.push(Line::from(vec![
            Span::styled(note, crate::ui::meta(&theme)),
            Span::styled(rule, Style::default().fg(theme.rule)),
        ]));
    }

    let h = inner_h.saturating_sub(lines.len());
    let total_msgs = app.state.messages.len();
    let msgs = app.visible_messages();
    let hidden_msgs = total_msgs.saturating_sub(msgs.len());
    let start = msgs.len().saturating_sub(h);
    let label_of = |sid: &str| {
        app.state
            .sessions
            .get(sid)
            .map(|s| s.display_name().to_string())
            .unwrap_or_else(|| short(sid))
    };
    for m in msgs.iter().skip(start) {
        let from = truncate_width(&label_of(&m.from), 12);
        let to = match &m.to {
            Target::Direct(s) => format!("@{}", truncate_width(&label_of(s), 12)),
            Target::Channel(c) => format!("#{c}"),
            Target::Broadcast => "*".into(),
        };
        let badge = app.bus_project_badge(m).unwrap_or_default();
        let prefix = format!("{from}→{to} ");
        let body_w = inner_w
            .saturating_sub(
                UnicodeWidthStr::width(badge.as_str()) + UnicodeWidthStr::width(prefix.as_str()),
            )
            .max(8);
        let mut spans = Vec::with_capacity(3);
        if !badge.is_empty() {
            spans.push(Span::styled(badge, Style::default().fg(theme.accent)));
        }
        spans.push(Span::styled(
            prefix,
            Style::default().fg(theme.accent_secondary),
        ));
        spans.push(Span::raw(truncate_width(
            m.body.lines().next().unwrap_or(""),
            body_w,
        )));
        lines.push(Line::from(spans));
    }
    if lines.is_empty() {
        lines.push(Line::styled(
            tr!("agent 之間的訊息與任務看板會出現在這裡。"),
            Style::default().fg(theme.muted),
        ));
    }

    let title = if app.scope_here {
        match hidden_msgs {
            0 => tr!(" Bus / Tasks · 本專案 "),
            n => tr!(" Bus / Tasks · +{n} ", n = n),
        }
    } else {
        " Bus / Tasks ".to_string()
    };
    let block =
        panel_block(&theme, false).title(Line::styled(title, panel_title_style(&theme, false)));
    let para = Paragraph::new(lines)
        .block(block)
        .wrap(Wrap { trim: false });
    f.render_widget(para, area);
}

/// Vertical line in column `x` over the height of `area`, joined by the line above the input.
fn draw_divider(f: &mut TuiFrame, area: Rect, x: u16, color: Color, app: &mut App) {
    let column = Rect {
        x,
        width: 1,
        ..area
    }
    .intersection(area);
    if column.is_empty() {
        return;
    }
    app.panel_dividers.push(x);
    let style = Style::default().fg(color);
    let line: Vec<Line> = (0..column.height)
        .map(|_| Line::styled("│", style))
        .collect();
    f.render_widget(Paragraph::new(line), column);
}

/// The docked right column inside `area`: a faint line in the gap divides it from the transcript.
fn right_column(f: &mut TuiFrame, area: Rect, app: &mut App) -> Rect {
    let gap = crate::ui::PANEL_GAP.min(area.width);
    let x = area.x.saturating_add(gap).saturating_sub(1);
    draw_divider(f, area, x, app.theme.rule, app);
    Rect {
        x: area.x.saturating_add(gap),
        width: area.width.saturating_sub(gap),
        ..area
    }
}

/// The right column when it covers the transcript: draw a vertical line where it starts and return
/// the area right of it.
fn overlay_column(f: &mut TuiFrame, area: Rect, app: &mut App) -> Rect {
    if area.width == 0 {
        return area;
    }
    draw_divider(f, area, area.x, app.theme.border, app);
    Rect {
        x: area.x.saturating_add(1),
        width: area.width.saturating_sub(1),
        ..area
    }
}

fn draw_right_flow_and_bus(f: &mut TuiFrame, area: Rect, app: &App) {
    if area.height >= 16 {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
            .split(area);
        if let Some(&top) = chunks.first() {
            crate::flow::draw_flow_pane(f, top, app);
        }
        if let Some(&bottom) = chunks.get(1) {
            // A blank row divides the two panels.
            let bus = Rect {
                y: bottom.y.saturating_add(1),
                height: bottom.height.saturating_sub(1),
                ..bottom
            };
            draw_bus(f, bus, app);
        }
    } else {
        crate::flow::draw_flow_pane(f, area, app);
    }
}

/// Title of the spawn input box, fitted to `max_width` display columns. The cwd is dropped
/// first; whatever still overflows is clipped.
pub(crate) fn spawn_title(app: &App, max_width: usize) -> String {
    use unicode_width::UnicodeWidthStr;
    let multi = app.has_multiple_hosts();
    let mut head = Vec::new();
    let mut cwd = None;
    if multi {
        let host = app
            .spawn_host
            .clone()
            .unwrap_or_else(|| app.selected_host());
        cwd = Some(
            app.spawn_cwd
                .clone()
                .or_else(|| app.spawn_cwd_for(&host))
                .map_or_else(|| tr!("遠端預設目錄"), |path| last_component(&path)),
        );
        head.push(format!("@{host}"));
    }
    let body = match &app.spawn_target {
        Some((kind, model)) => {
            let target = format!(
                "{}{}{}",
                kind.id(),
                model
                    .as_deref()
                    .map(|m| format!(":{m}"))
                    .unwrap_or_default(),
                app.spawn_effort
                    .as_deref()
                    .map(|e| format!(" effort={e}"))
                    .unwrap_or_default(),
            );
            vec![
                if multi {
                    target
                } else {
                    format!("spawn → {target}")
                },
                app.spawn_role.id().to_string(),
                format!("wt={}", if app.spawn_worktree { "on" } else { "off" }),
                tr!(
                    "權限={permission}",
                    permission = app
                        .spawn_permission
                        .map_or_else(|| tr!("預設"), |p| p.id().to_string())
                ),
            ]
        }
        None => vec![tr!("spawn：<agent[:model]> <prompt>")],
    };
    let join = |cwd: Option<&String>| {
        let parts: Vec<&str> = head
            .iter()
            .chain(cwd)
            .chain(&body)
            .map(String::as_str)
            .collect();
        format!(" {} ", parts.join(" · "))
    };
    Some(join(cwd.as_ref()))
        .filter(|title| title.width() <= max_width)
        .unwrap_or_else(|| join(None))
}

/// Last path component, or the whole string when there is none (e.g. `/`).
pub(crate) fn last_component(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned())
}

/// Marks a session with unsent text in the session list and the tabs.
const DRAFT_MARK: &str = "✎";

/// The mark behind the closed "ended" group when a session in it has a draft.
fn ended_fold_mark(app: &App) -> String {
    if crate::drafts::is_in_ended_fold(app) {
        format!(" {DRAFT_MARK}")
    } else {
        String::new()
    }
}

/// Widest draft preview in the empty input line.
const DRAFT_PREVIEW_WIDTH: usize = 40;

/// Colour of the lines around the input and of its prompt: nudges and input modes colour them,
/// plain Normal mode is quiet (`None`).
fn input_state_color(app: &App) -> Option<Color> {
    if app.mode.types_in_box() {
        Some(app.theme.accent)
    } else if app.mode == Mode::Normal && app.input_nudging() {
        Some(app.theme.warn)
    } else {
        None
    }
}

pub(crate) fn draw_input(f: &mut TuiFrame, area: Rect, app: &mut App) {
    let theme = app.theme.clone();
    app.input_area = area;
    let nudging = app.mode == Mode::Normal && app.input_nudging();
    let keys = app.input_key_hint();
    // The receiver comes first: the end of the title is cut off on a narrow screen.
    let to = if matches!(app.mode, Mode::Prompt | Mode::Message | Mode::Review) {
        crate::redirect::receiver_cue(app)
    } else {
        String::new()
    };
    // Only these modes type in the box; an overlay leaves it as it was.
    let typing = app.mode.types_in_box();
    let look = if typing { &app.mode } else { &Mode::Normal };
    let title = match look {
        Mode::Spawn => spawn_title(app, crate::inputbox::text_width(area.width)),
        Mode::Prompt if to.is_empty() => "prompt".to_string(),
        Mode::Message if to.is_empty() => "message".to_string(),
        Mode::Review if to.is_empty() => tr!("review 註解"),
        _ => to.clone(),
    };
    let state_color = input_state_color(app);
    let style = match state_color {
        Some(c) if !nudging => Style::default().fg(c),
        _ => Style::default(),
    };
    let text_area = crate::inputbox::text_area(area);

    // The text of the command line is typed on the bottom line; the box stays as it was.
    let on_command_line = app.mode.is_command_line();
    let (input, cursor) = if on_command_line {
        (String::new(), 0)
    } else {
        let (text, cursor) = app.box_text();
        (text.to_string(), cursor)
    };

    // Soft-wrap layout; when exceeding MAX_ROWS, show only the window around the cursor.
    let inner_w = usize::from(text_area.width);
    let rows = crate::inputbox::rows(&input, inner_w);
    let (cur_row, cursor_col) = crate::inputbox::cursor_pos(&input, &rows, cursor);
    let visible_rows = usize::from(text_area.height).max(1);
    let first = (cur_row + 1)
        .saturating_sub(visible_rows)
        .min(rows.len().saturating_sub(visible_rows));
    let sel = crate::inputbox::selection_range(app.input_sel);
    let mut visible: Vec<Line> = rows
        .iter()
        .skip(first)
        .take(visible_rows)
        .map(|r| crate::inputbox::row_line(&input, *r, sel))
        .collect();

    // The mode hint is the placeholder of an empty input, and sits on the separator once there
    // is text, so it stays visible while typing.
    let hint = title.trim().to_string();
    let mut separator_hint = None;
    if input.is_empty() {
        let selected = app.selected_id().and_then(|id| app.state.sessions.get(&id));
        let at_limit = selected
            .filter(|s| s.is_stopped_at_limit())
            .and_then(|s| s.limit_hit);
        let draft = app
            .selected_id()
            .and_then(|id| app.drafts.text_of(&id))
            .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "));
        let is_cold =
            selected.is_some_and(|s| app.is_cache_cold_hint(s, ertangle_core::now_millis()));
        // The cold-cache arms come first, so this needs no check of its own.
        let suggestion = app
            .selected_id()
            .and_then(|id| crate::suggest::suggest(&app.state, &id, app.prompt_suggestions));
        let (placeholder, color) = match *look {
            _ if on_command_line => (
                draft.map_or_else(String::new, |text| {
                    tr!(
                        "草稿：{text}",
                        text = truncate_width(&text, DRAFT_PREVIEW_WIDTH)
                    )
                }),
                theme.muted,
            ),
            Mode::Normal if at_limit.is_some() => (
                tr!(
                    "{what}，按 Enter 處理",
                    what = at_limit.map(|h| h.describe()).unwrap_or_default()
                ),
                theme.warn,
            ),
            Mode::Normal if nudging => (tr!("請先按 {keys} 才能輸入文字", keys = keys), theme.warn),
            Mode::Normal if draft.is_some() => (
                tr!(
                    "草稿：{text} (按 {keys} 繼續)",
                    text = truncate_width(&draft.unwrap_or_default(), DRAFT_PREVIEW_WIDTH),
                    keys = keys
                ),
                theme.text,
            ),
            Mode::Normal if is_cold => (
                tr!(
                    "閒置已久，下一則訊息會較耗額度，建議開新 Session (按 {keys} 輸入)",
                    keys = keys
                ),
                theme.muted,
            ),
            Mode::Normal if suggestion.is_some() => {
                let frame = tr!("{text} (按 {keys} 輸入)", text = "", keys = keys);
                let room = inner_w.saturating_sub(UnicodeWidthStr::width(frame.as_str()));
                let text = truncate_width(&suggestion.unwrap_or_default(), room);
                (
                    tr!("{text} (按 {keys} 輸入)", text = text, keys = keys),
                    theme.muted,
                )
            }
            Mode::Normal => (tr!("按 {keys} 開始輸入", keys = keys), theme.muted),
            Mode::Prompt if is_cold => (
                format!(
                    "{to}{}",
                    tr!("閒置已久，下一則訊息會較耗額度，建議開新 Session")
                ),
                theme.muted,
            ),
            Mode::Prompt if suggestion.is_some() => {
                separator_hint = Some(hint);
                (
                    truncate_width(&suggestion.unwrap_or_default(), inner_w),
                    theme.muted,
                )
            }
            _ => (hint, theme.muted),
        };
        visible = vec![Line::styled(placeholder, Style::default().fg(color))];
    } else if typing {
        separator_hint = Some(hint);
    }

    draw_input_separator(f, area, app, state_color, separator_hint);
    let prompt_area = Rect {
        x: area.x,
        width: area.width.min(crate::inputbox::PROMPT_W),
        ..text_area
    };
    let prompt_color = state_color.unwrap_or(theme.muted);
    // ASCII, so it comes from the same font as the text and sits on its baseline.
    f.render_widget(
        Paragraph::new(Line::styled(
            "  > ",
            Style::default()
                .fg(prompt_color)
                .add_modifier(Modifier::BOLD),
        )),
        prompt_area,
    );
    f.render_widget(Paragraph::new(visible).style(style), text_area);

    // Place the terminal cursor at the text so IME preedit anchors here.
    // `Normal` mode has no cursor; pair with hint text so the user knows to press i or Enter first.
    if typing && text_area.width > 0 && text_area.height > 0 {
        let x = text_area
            .x
            .saturating_add(cursor_col as u16)
            .min(text_area.right().saturating_sub(1));
        let y = text_area.y + (cur_row - first) as u16;
        f.set_cursor_position((x, y));
    }
}

/// The line above the input: plain border colour, or the state colour, with a quiet note of who
/// gets the text.
fn draw_input_separator(
    f: &mut TuiFrame,
    area: Rect,
    app: &App,
    state_color: Option<Color>,
    hint: Option<String>,
) {
    if area.height == 0 {
        return;
    }
    let color = state_color.unwrap_or(app.theme.border);
    let width = usize::from(area.width);
    let mut spans = Vec::new();
    let mut used = 0usize;
    if let Some(hint) = hint.filter(|_| width > 6) {
        let hint = truncate_width(&hint, width.saturating_sub(4));
        push_span(&mut spans, &mut used, "─ ", Style::default().fg(color));
        push_span(&mut spans, &mut used, hint, crate::ui::meta(&app.theme));
        push_span(&mut spans, &mut used, " ", Style::default());
    }
    let rest = "─".repeat(width.saturating_sub(used));
    push_span(&mut spans, &mut used, rest, Style::default().fg(color));
    let line = Rect { height: 1, ..area };
    f.render_widget(Paragraph::new(Line::from(spans)), line);
    // Join the lines dividing the panels above, where the hint does not cover them.
    let buf = f.buffer_mut();
    for &x in &app.panel_dividers {
        if let Some(cell) = buf.cell_mut((x, line.y)).filter(|c| c.symbol() == "─") {
            cell.set_symbol("┴");
        }
    }
}

/// The line that closes the input box, in the colour of the one above it.
fn draw_input_bottom(f: &mut TuiFrame, area: Rect, app: &App) {
    let color = input_state_color(app).unwrap_or(app.theme.border);
    let line = "─".repeat(usize::from(area.width));
    f.render_widget(
        Paragraph::new(Line::styled(line, Style::default().fg(color))),
        area,
    );
}

/// The bottom line while ertangle itself is operated: what is typed on the left, the status and
/// the keys on the right as far as they fit.
fn draw_command_line(f: &mut TuiFrame, area: Rect, app: &mut App) {
    let theme = app.theme.clone();
    let (label, keys) = match app.mode {
        Mode::Search => (tr!("搜尋："), tr!("Enter／↓ 下一個 · ↑ 上一個 · Esc 離開")),
        Mode::Jump => (tr!("跳轉 session："), tr!("Enter 前往 · Esc 取消")),
        Mode::PairCode => (
            format!("{} ", crate::xhost::prompt_title(app)),
            tr!("Enter 送出 · Esc 取消"),
        ),
        _ => (":".to_string(), tr!("Tab 自動完成 · Esc 取消")),
    };
    let status = match app.mode {
        Mode::Search => crate::search::status_text(app).unwrap_or_default(),
        _ => app.status.clone(),
    };
    let total = usize::from(area.width);
    let label = format!("  {label}");
    let label = truncate_width(&label, total.saturating_sub(8).max(2));
    let label_w = label.width();
    // The cursor may stand behind the text.
    let room = total.saturating_sub(label_w);
    let free = room.saturating_sub(app.input.width().saturating_add(1));

    let mut right: Vec<Span> = Vec::new();
    let mut right_w = 0usize;
    for (text, style) in [(status, Style::default()), (keys, crate::ui::meta(&theme))] {
        // Two columns before each part, one after the last.
        let w = text.width().saturating_add(2);
        if text.is_empty() || right_w.saturating_add(w).saturating_add(1) > free {
            continue;
        }
        right.push(Span::styled(format!("  {text}"), style));
        right_w = right_w.saturating_add(w);
    }

    // The last column stays blank next to the hints.
    let text_w = room.saturating_sub(right_w.saturating_add(usize::from(right_w > 0)));
    let shown = crate::inputbox::line_window(&app.input, text_w, app.input_cursor);
    let text_area = Rect {
        x: area
            .x
            .saturating_add(u16::try_from(label_w).unwrap_or(area.width)),
        width: u16::try_from(text_w).unwrap_or(0),
        ..area
    };
    app.command_area = text_area;
    app.command_first = shown.start;
    let accent = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    f.render_widget(Paragraph::new(Line::styled(label, accent)), area);
    let sel = crate::inputbox::selection_range(app.input_sel);
    f.render_widget(
        Paragraph::new(crate::inputbox::row_line(&app.input, shown, sel)),
        text_area,
    );
    if right_w > 0 {
        let hints = Rect {
            x: text_area.right(),
            width: area.right().saturating_sub(text_area.right()),
            ..area
        };
        f.render_widget(Paragraph::new(Line::from(right)), hints);
    }
    if text_area.width > 0 && text_area.height > 0 {
        let (_, col) = crate::inputbox::cursor_pos(&app.input, &[shown], app.input_cursor);
        let x = text_area
            .x
            .saturating_add(u16::try_from(col).unwrap_or(0))
            .min(text_area.right().saturating_sub(1));
        f.set_cursor_position((x, text_area.y));
    }
}

pub(crate) fn draw_status(f: &mut TuiFrame, area: Rect, app: &App) {
    let theme = app.theme.clone();
    let notice = crate::notice::current(app).map(|n| {
        Span::styled(
            format!("  {}  ", n.text()),
            Style::default()
                .fg(theme.badge_fg(theme.surface))
                .bg(theme.surface)
                .add_modifier(Modifier::BOLD),
        )
    });
    // First, so that a long status cannot push it off the line.
    let mut spans: Vec<Span> = notice.into_iter().collect();
    let status = app.status.clone();
    if !status.is_empty() {
        spans.push(Span::raw(format!("  {status}")));
    }
    // Two columns before each part, one after the last. A notice and the status keep their room;
    // the keys take what is left.
    let lead = 2;
    let used: usize = spans.iter().map(Span::width).sum();
    let room = usize::from(area.width).saturating_sub(used + lead + 1);
    let keys = crate::hints::fit(&crate::hints::current(app), room);
    if !keys.is_empty() {
        spans.push(Span::styled(
            format!("{}{keys}", " ".repeat(lead)),
            crate::ui::meta(&theme),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn all_roots(app: &App) -> Vec<&str> {
    let mut r: Vec<&str> = app
        .state
        .sessions
        .values()
        .map(|s| s.project_root())
        .collect();
    r.sort_unstable();
    r.dedup();
    r
}
