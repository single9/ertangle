//! All rendering functions (layout, header, sessions, transcript, diff, bus, input box).

use super::*;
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
    let input_h = crate::inputbox::height_for(&app.input, f.area().width)
        .min(f.area().height.saturating_sub(10).max(3));
    crate::strip::mark_seen_failures(app);
    let strip = crate::strip::entries(app);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),       // projects and summary, then view tabs
            Constraint::Min(6),          // main area
            Constraint::Length(input_h), // input
            Constraint::Length(1),       // line between the input and the status
            Constraint::Length(1),       // status
        ])
        .split(f.area());

    // Adjust three-column ratios by terminal width: wider sidebars on wide screens, more space for center on narrow screens.
    let w = f.area().width;
    let desired_layout = if !app.layout_pinned && app.layout == LayoutMode::Two && w >= 130 {
        LayoutMode::Three
    } else {
        app.layout
    };
    let layout = effective_layout(desired_layout, w);
    app.rendered_layout = layout;
    let right_bus = layout == LayoutMode::Three && app.right_bus;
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

    let header_chunk = chunks.first().copied().unwrap_or(f.area());
    draw_header(f, header_chunk, app, &strip);

    let (side_l, side_r) = if w >= 140 {
        (36, 46)
    } else if w >= 110 {
        (32, 40)
    } else if w >= 84 {
        (26, 32)
    } else {
        (22, 24)
    };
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
            if app.flow_list
                || !crate::flow::draw_flow_graph(f, center, &model, cursor, focused, &app.theme)
            {
                crate::flow::draw_flow(f, center, &model, cursor, focused, &app.theme);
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
        let r = right_column(f, r, app);
        draw_right_flow_and_bus(f, r, app);
    }
    let input_chunk = chunks.get(2).copied().unwrap_or(f.area());
    // A line under the input, so the prompt and the status do not read as one block. It takes
    // the colour of the separator above the input, so the two frame the input together.
    if let Some(&rule) = chunks.get(3) {
        let color = input_state_color(app).unwrap_or(app.theme.border);
        let line = "─".repeat(rule.width as usize);
        f.render_widget(Paragraph::new(line).style(Style::default().fg(color)), rule);
    }
    let status_chunk = chunks.get(4).copied().unwrap_or(f.area());
    draw_input(f, input_chunk, app);
    draw_status(f, status_chunk, app);
    match app.mode {
        Mode::Menu => draw_menu(f, input_chunk, app),
        Mode::Command => draw_command_hints(f, input_chunk, app),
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

/// Helix-style which-key overlay: anchored above-right of the input box, listing next available keys.
pub(crate) fn draw_menu(f: &mut TuiFrame, input_area: Rect, app: &App) {
    let Some((title, items)) = crate::menu::menu_items(&app.menu_path) else {
        return;
    };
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
        .max(title.len() + 6)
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
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(app.theme.border_focused))
                .title(format!(" {title} ")),
        ),
        area,
    );
}

/// Command-line hint overlay: anchored above-left of the input box, listing the active side's matching commands
/// (ertangle commands and usage on `:`, the agent's slash commands on `/`).
pub(crate) fn draw_command_hints(f: &mut TuiFrame, input_area: Rect, app: &App) {
    let hints = crate::commands::line_hints(app);
    if hints.is_empty() {
        return;
    }
    let shown = hints
        .len()
        .min(input_area.y.saturating_sub(2) as usize)
        .min(12);
    let name_w = hints.iter().map(|(n, _)| n.len()).max().unwrap_or(4);
    let text_w = hints
        .iter()
        .map(|(_, d)| name_w + 2 + UnicodeWidthStr::width(d.as_str()))
        .max()
        .unwrap_or(20);
    let title = if app.on_slash_side() {
        crate::commands::slash_line_title(app)
    } else {
        tr!(" ertangle 命令 (Tab 自動完成) ")
    };
    // Wide enough for the title so the agent name is never cut.
    let w = (text_w + 4)
        .max(UnicodeWidthStr::width(title.as_str()) + 2)
        .min(f.area().width as usize) as u16;
    let h = shown as u16 + 2;
    let area = Rect::new(f.area().x, input_area.y.saturating_sub(h), w, h);
    let lines: Vec<Line> = hints
        .iter()
        .take(shown)
        .map(|(n, d)| {
            Line::from(vec![
                Span::styled(
                    format!(" {n:<name_w$}  "),
                    Style::default()
                        .fg(app.theme.warn)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(d.clone(), Style::default().fg(app.theme.label)),
            ])
        })
        .collect();
    clear_overlay(f, area, &app.theme);
    f.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(app.theme.border_focused))
                .title(title),
        ),
        area,
    );
}

/// Compute the visible window `(sel, offset, shown)` for the `@` file-suggestion overlay.
fn suggestion_window(app: &App, total: usize, max_rows: usize) -> (usize, usize, usize) {
    let current_tok = crate::attach::current_at_token(&app.input, app.input_cursor)
        .map(|(_, t)| t)
        .unwrap_or_default();
    let sel = if app.at_sel.0 == current_tok {
        app.at_sel.1.min(total.saturating_sub(1))
    } else {
        0
    };
    let shown = total.min(max_rows);
    let offset = sel
        .saturating_sub(shown / 2)
        .min(total.saturating_sub(shown));
    (sel, offset, shown)
}

/// `@` file-suggestion overlay: anchored above-left of the input box, supporting directory browsing and fuzzy search scrolling.
pub(crate) fn draw_file_suggestions(f: &mut TuiFrame, input_area: Rect, app: &App) {
    let Some((_, cands)) = crate::input::at_candidates(app) else {
        return;
    };
    let total = cands.len();
    let max_rows = (input_area.y.saturating_sub(2) as usize).clamp(1, 12);
    let (sel, offset, shown) = suggestion_window(app, total, max_rows);
    let visible: Vec<(usize, &String)> =
        cands.iter().enumerate().skip(offset).take(shown).collect();
    let text_w = visible
        .iter()
        .map(|(_, c)| UnicodeWidthStr::width(c.as_str()))
        .max()
        .unwrap_or(10);
    let title = if total > shown {
        tr!(
            " 檔案瀏覽 ({pos}/{total} · Enter/Tab 進入/採用) ",
            pos = sel + 1,
            total = total
        )
    } else {
        tr!(" 檔案瀏覽 (Enter/Tab 進入/採用) ")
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
            let style = if i == sel {
                Style::default()
                    .fg(app.theme.badge_fg(app.theme.accent))
                    .bg(app.theme.accent)
            } else if c.ends_with('/') {
                Style::default().fg(app.theme.accent)
            } else {
                Style::default()
            };
            Line::from(Span::styled(
                format!("{} {c}", if i == sel { "▸" } else { " " }),
                style,
            ))
        })
        .collect();
    clear_overlay(f, area, &app.theme);
    f.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(app.theme.border_focused))
                .title(title),
        ),
        area,
    );
}

/// Tab labels shown as `1 Label`, `2 Label`, ... with a `━` underline under the active tab.
/// Returns the numbered tab row and the underline indicator row. Overflowing tabs scroll
/// horizontally with `‹` / `›` while keeping `selected` visible.
fn underline_tab_rows(
    labels: &[String],
    selected: usize,
    inner: Rect,
    row_y: u16,
    theme: &crate::theme::Theme,
    mut register: Option<&mut Vec<(Rect, usize)>>,
) -> (Line<'static>, Line<'static>) {
    let width = inner.width as usize;
    let item_widths: Vec<usize> = labels
        .iter()
        .enumerate()
        .map(|(i, label)| format!("{} {label}", i + 1).width())
        .collect();
    let total =
        item_widths.iter().sum::<usize>() + item_widths.len().saturating_sub(1).saturating_mul(2);
    let overflow = total > width;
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

    let mut spans: Vec<Span<'static>> = Vec::new();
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

    let mut underline: Vec<Span<'static>> = Vec::new();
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

/// Help panel: category tabs, live search, and scrollable filtered content.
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
    if max_scroll == 0 || body_h == 0 || overlay_area.width == 0 {
        return;
    }
    let sb_area = Rect {
        x: overlay_area.x + overlay_area.width.saturating_sub(1),
        y: body_y,
        width: 1,
        height: body_h,
    };
    let mut sb_state =
        ScrollbarState::new(max_scroll.saturating_add(1)).position(pos.min(max_scroll));
    f.render_stateful_widget(
        Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None)
            .track_symbol(Some("│"))
            .track_style(Style::default().fg(theme.border))
            .thumb_symbol("┃")
            .thumb_style(Style::default().fg(theme.label)),
        sb_area,
        &mut sb_state,
    );
}

pub(crate) fn draw_help(f: &mut TuiFrame, app: &mut App) {
    let theme = &app.theme.clone();
    let full = f.area();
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
                    format!(" ▎{k}"),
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

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border))
        .title(Line::styled(
            tr!(" 說明 "),
            Style::default()
                .fg(theme.title)
                .add_modifier(Modifier::BOLD),
        ))
        .title_bottom(
            Line::styled(
                tr!(" Tab/1-9 分類 · / 搜尋 · j/k 捲動 · Esc 關閉 "),
                Style::default().fg(theme.muted),
            )
            .centered(),
        );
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

    let full = f.area();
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
            let sec_text = truncate_width(&format!(" ▎{title}"), inner_w.max(1));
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
                Span::styled(format!("   {label}{}  ", " ".repeat(pad)), base),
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
    let hint = match s.scope {
        crate::settings::Scope::Global => {
            tr!(" ↑↓ 選 · Tab/1-9 切頁 · s 切專案設定 · Enter 開清單/切換 · ←→ 輪替 · Esc 關 ")
        }
        crate::settings::Scope::Project(_) => {
            tr!(" ↑↓ 選 · Tab/1-9 切頁 · s 切全域 · Del 清除覆寫 · Enter/←→ 修改 · Esc 關 ")
        }
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border))
        .title(Line::styled(
            title,
            Style::default()
                .fg(theme.title)
                .add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Line::styled(hint, Style::default().fg(theme.muted)).centered());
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
    let all = s.sub_visible();
    let w = panel.width.saturating_sub(8).clamp(30, 80);
    // Filter row (1) + divider (1) + items + borders (2).
    let h = (all.len() as u16 + 4)
        .clamp(6, panel.height.max(6))
        .min(f.area().height);
    let area = Rect::new(
        panel.x + panel.width.saturating_sub(w) / 2,
        panel.y + 1,
        w.min(f.area().width),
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
        let mut spans = vec![Span::styled(format!(" {mark} "), style)];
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
    } else if item.is_list() {
        tr!(
            " {item} · Enter 新增 · Del 刪除 · Esc 返回 ",
            item = item.label(s)
        )
    } else {
        tr!(
            " {item}{loading} · Enter 選定 · Esc 返回 ",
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
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(theme.border))
                .title(Line::styled(
                    title,
                    Style::default()
                        .fg(theme.title)
                        .add_modifier(Modifier::BOLD),
                )),
        ),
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
    let full = f.area();
    let url_label = tr!("連線網址：");
    let (hint_text, hint_color) = if let Some(pairing) = &modal.pairing {
        let close = tr!("r 更新 · c 複製 · Esc / q 關閉");
        match pairing.remaining() {
            Some(left) => {
                let secs = left.as_secs();
                (
                    tr!(
                        "剩 {m}:{s} 有效，限用一次 · {close}",
                        m = secs / 60,
                        s = format!("{:02}", secs % 60),
                        close = close
                    ),
                    if modal.copied {
                        app.theme.success
                    } else {
                        app.theme.muted
                    },
                )
            }
            None => (
                tr!("配對連結已過期，按 r 產生新的 · {close}", close = close),
                app.theme.warn,
            ),
        }
    } else if modal.copied {
        (
            tr!("已複製網址到剪貼簿 · 按 c 再次複製 · Esc / Enter / q 關閉"),
            app.theme.success,
        )
    } else {
        (
            tr!("按 c 複製網址 · Esc / Enter / Space / q 關閉"),
            app.theme.muted,
        )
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
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(app.theme.border_focused))
        .title(Span::styled(
            format!(" {} ", modal.title),
            Style::default()
                .fg(app.theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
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
    let max_w = if is_wide { 96 } else { 72 };
    let w = max_w.min(f.area().width.saturating_sub(2));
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
        .min(f.area().height);
    let area = Rect::new(
        f.area().x + (f.area().width.saturating_sub(w)) / 2,
        f.area().y + (f.area().height.saturating_sub(h)) / 3,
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
            Span::styled(tr!(" (Tab 切換)"), Style::default().fg(app.theme.muted)),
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
                let check = if selected.contains(value) {
                    "[x] "
                } else {
                    "[ ] "
                };
                format!("{} {check}", if sel { "▸" } else { " " })
            }
            _ => format!("{} ", if sel { "▸" } else { " " }),
        };
        if let Some(row) = p.project_rows.get(value).filter(|_| is_project) {
            // Inner width minus borders and the selection prefix.
            let row_w = (w as usize).saturating_sub(2 + prefix.width());
            let mut spans = vec![Span::raw(prefix)];
            spans.extend(project_row_spans(row, row_w, home.as_deref(), &app.theme));
            if sel {
                spans = spans
                    .into_iter()
                    .map(|s| {
                        let style = s
                            .style
                            .fg(app.theme.badge_fg(app.theme.accent))
                            .bg(app.theme.accent);
                        Span::styled(s.content, style)
                    })
                    .collect();
            }
            lines.push(Line::from(spans));
            continue;
        }
        lines.push(Line::from(Span::styled(
            format!("{prefix}{label}"),
            if sel {
                Style::default()
                    .fg(app.theme.badge_fg(app.theme.accent))
                    .bg(app.theme.accent)
            } else {
                Style::default()
            },
        )));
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
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(app.theme.border_focused))
        .title(title);
    if let Some(hint) = p.hint() {
        block = block.title_bottom(
            Line::styled(format!(" {hint} "), Style::default().fg(app.theme.muted)).right_aligned(),
        );
    }
    f.render_widget(Paragraph::new(lines).block(block), area);
    if overflow {
        let list_y = area.y + 1 + header_lines;
        let mut sb_state = ScrollbarState::new(total.saturating_sub(room)).position(start);
        let sb_area = Rect {
            x: area.x + area.width.saturating_sub(1),
            y: list_y,
            width: 1,
            height: (room as u16).min(area.height.saturating_sub(1 + header_lines + 1)),
        };
        f.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None),
            sb_area,
            &mut sb_state,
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
        let text = format!(
            "{} {}. {mark}{}",
            if sel { "▸" } else { " " },
            i + 1,
            opt.label
        );
        let style = if sel {
            Style::default()
                .fg(app.theme.badge_fg(app.theme.accent))
                .bg(app.theme.accent)
        } else {
            Style::default()
        };
        lines.push(Line::from(Span::styled(text, style)));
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
        let style = if sel && !*custom_mode {
            Style::default()
                .fg(app.theme.badge_fg(app.theme.accent))
                .bg(app.theme.accent)
        } else {
            Style::default()
        };
        let num = if n_opts < 9 {
            format!("{}. ", n_opts + 1)
        } else {
            String::new()
        };
        lines.push(Line::from(Span::styled(
            format!(
                "{} {num}{}",
                if sel { "▸" } else { " " },
                tr!("✎ 自訂答案…")
            ),
            style,
        )));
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
    let hint = if *custom_mode {
        tr!("輸入自訂答案 · Enter 送出 · Esc 返回選項")
    } else if *multi_select {
        tr!("↑↓ 移動 · 1-9 或 Space 勾選 · Enter 送出 · Esc 稍後回答")
    } else {
        tr!("↑↓ 移動 · 1-9 直接選擇 · Enter 選擇 · Esc 稍後回答")
    };
    let hint = if questions.len() > 1 && !*custom_mode {
        format!("{hint} · {}", tr!("Ctrl+S 跳過此題"))
    } else if questions.len() > 1 && q.options.is_empty() {
        format!("{hint} · {}", tr!("留空 Enter 跳過此題"))
    } else {
        hint
    };
    let hint_lines: Vec<Line> = wrap_display(&hint, inner_w)
        .into_iter()
        .map(|l| Line::from(Span::styled(l, dim)))
        .collect();
    // Anchored directly above the input box, growing upward up to half the screen height so it never covers the whole transcript.
    let avail = input_area.y.saturating_sub(f.area().y);
    let layout = question_layout(
        f.area().height,
        avail,
        q_lines.len(),
        lines.len(),
        hint_lines.len(),
    );
    let h = layout.height;
    if h < 3 {
        return;
    }
    let area = Rect::new(input_area.x, input_area.y.saturating_sub(h), w, h);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(app.theme.border_focused))
        .title(format!(" {} ", p.title));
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
    y = y.saturating_add(body_rect.height);
    f.render_widget(
        Paragraph::new(hint_lines),
        Rect::new(inner.x, y, inner.width, to_u16(layout.hint_rows)),
    );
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
    /// Rows for the key hints.
    pub hint_rows: usize,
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
    hint_len: usize,
) -> QuestionLayout {
    let cap = (screen_h / 2)
        .clamp(QUESTION_MIN_H, QUESTION_MAX_H)
        .min(avail);
    let want = question_len
        .saturating_add(body_len)
        .saturating_add(hint_len)
        .saturating_add(2);
    let height = to_u16(want).min(cap);
    let room = usize::from(height.saturating_sub(2));
    if want.saturating_sub(2) <= room {
        return QuestionLayout {
            height,
            question_rows: question_len,
            indicator: false,
            body_rows: body_len,
            hint_rows: hint_len,
        };
    }
    let hint_rows = hint_len.min(2).min(room.saturating_sub(2));
    let rest = room - hint_rows;
    let body_min = body_len.min(rest / 2);
    let question_rows = question_len.min(rest - body_min);
    let indicator = question_rows < question_len && question_rows >= 2;
    QuestionLayout {
        height,
        question_rows,
        indicator,
        body_rows: rest - question_rows,
        hint_rows,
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
            .map_or_else(|| short(session), |s| s.label.clone())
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
            "⏸ {label} 提問 {header}：{question}{more} {keys}",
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
                    .fg(app.theme.badge_fg(app.theme.accent))
                    .bg(app.theme.accent)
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
    let head = tr!("⏸ {label} 等待核准：", label = label);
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
                tr!(" (尚無 session，按 n 建立或輸入 prompt)"),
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
            format!(" {} [{hname}] {} {mark}", s.glyph(), s.label)
        } else {
            format!(" {} {} {mark}", s.glyph(), s.label)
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

/// Header, two rows. The first is the scope: the project strip (or, with fewer than two
/// projects, the project name) with the session / task / cost summary on the right. The second
/// holds the view tabs, then the host pills, quota, unread bus messages and non-default toggles.
pub(crate) fn draw_header(
    f: &mut TuiFrame,
    area: Rect,
    app: &mut App,
    strip: &[crate::strip::Entry],
) {
    app.header_host_areas.clear();
    app.view_tab_areas.clear();
    app.quota_area = Rect::default();
    let scope_row = Rect {
        height: area.height.min(1),
        ..area
    };
    let view_row = Rect {
        y: area.y.saturating_add(1),
        height: area.height.saturating_sub(1).min(1),
        ..area
    };
    draw_scope_row(f, scope_row, app, strip);
    draw_view_row(f, view_row, app);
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
    app.host_filter.as_deref().map(|h| format!(" @{h}"))
}

/// The scope row's right-hand summary: agent quotas, session count, open tasks and cost, joined
/// by ` · `. It drops the quotas, then the cost, then the open tasks, then the session count until
/// it fits in `room` columns. Also returns the width of the leading quota text (0 when dropped),
/// which is the click target for the quota panel.
fn header_summary(app: &App, room: usize) -> (Vec<Span<'static>>, usize) {
    const SEP: &str = " · ";
    let sep = || Span::styled(SEP, Style::default().fg(app.theme.muted));
    // Sessions and cost follow the project scope like the task count next to them and the lists
    // below, so the summary describes what is on screen.
    let (mut live, mut total, mut cost) = (0usize, 0usize, ertangle_core::Cost::default());
    for s in app.state.sessions.values() {
        if !app.root_in_scope(s.project_root()) {
            continue;
        }
        total = total.saturating_add(1);
        live = live.saturating_add(usize::from(s.status.is_live()));
        cost.accumulate(s.cost);
    }
    let base: [Vec<Span<'static>>; 3] = [
        vec![Span::styled(
            format!("{live}/{total} live"),
            Style::default().fg(app.theme.success),
        )],
        vec![Span::styled(
            format!("{} tasks", crate::tasks::open_task_count(app)),
            Style::default().fg(app.theme.label),
        )],
        vec![Span::styled(
            format!("${:.2}", cost.usd),
            Style::default().fg(app.theme.warn),
        )],
    ];
    // Each agent keeps its own colour (warning or error when low); agents are separated like parts.
    let mut quota: Vec<Span<'static>> = Vec::new();
    for q in quota_spans(app) {
        if !quota.is_empty() {
            quota.push(sep());
        }
        quota.push(Span::styled(q.content.trim_start().to_string(), q.style));
    }
    let mut candidates: Vec<Vec<&Vec<Span<'static>>>> = Vec::new();
    if !quota.is_empty() {
        candidates.push(std::iter::once(&quota).chain(base.iter()).collect());
    }
    for n in (1..=base.len()).rev() {
        candidates.push(base.iter().take(n).collect());
    }
    for kept in candidates {
        let width = kept
            .iter()
            .flat_map(|p| p.iter())
            .map(Span::width)
            .sum::<usize>()
            .saturating_add(SEP.width().saturating_mul(kept.len().saturating_sub(1)))
            .saturating_add(1); // trailing space
        if width > room {
            continue;
        }
        let quota_w = if kept.len() > base.len() {
            quota.iter().map(Span::width).sum()
        } else {
            0
        };
        let mut spans = Vec::new();
        for (i, part) in kept.into_iter().enumerate() {
            if i > 0 {
                spans.push(sep());
            }
            spans.extend(part.iter().cloned());
        }
        spans.push(Span::raw(" "));
        return (spans, quota_w);
    }
    (Vec::new(), 0)
}

/// First header row: projects on the left, summary on the right.
fn draw_scope_row(f: &mut TuiFrame, area: Rect, app: &mut App, strip: &[crate::strip::Entry]) {
    if area.height == 0 {
        return;
    }
    let width = usize::from(area.width);
    let host = header_host_label(app);
    let host_w = host.as_deref().map_or(0, UnicodeWidthStr::width);
    let label = strip
        .is_empty()
        .then(|| format!(" {}", header_scope_label(app)));
    let left_need = match &label {
        Some(l) => l.width(),
        // The strip shortens names on its own; it claims at most two thirds of the row before the
        // summary gives way, past that it hides chips by its own rules.
        None => crate::strip::min_width(strip).min(width.saturating_mul(2) / 3),
    }
    .saturating_add(host_w);
    let (summary, quota_w) = header_summary(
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
    if let Some(rect) = header_hit_rect(summary_area, 0, quota_w) {
        app.quota_area = rect;
    }
}

/// Views listed in the header, in tab order. The views opened on demand are listed only while
/// they are shown.
fn header_views(current: CenterView) -> Vec<(CenterView, &'static str)> {
    let mut views = vec![
        (CenterView::Transcript, "Overview"),
        (CenterView::Flow, "Flow"),
    ];
    let on_demand = match current {
        CenterView::Transcript | CenterView::Flow => None,
        CenterView::Diff => Some("Diff"),
        CenterView::Worktrees => Some("Worktrees"),
        CenterView::Tasks => Some("Tasks"),
        CenterView::Grid => Some("Grid"),
    };
    views.extend(on_demand.map(|label| (current, label)));
    views
}

/// One view tab as drawn: padded like a strip chip, or only its first letter when `short`.
fn view_tab_text(label: &str, short: bool) -> String {
    let label: String = if short {
        label.chars().take(1).collect()
    } else {
        label.to_string()
    };
    format!(" {label} ")
}

/// What a click on a span of the view row does.
#[derive(Clone, PartialEq)]
enum HeaderHit {
    None,
    View(CenterView),
    Host(String),
}

/// Everything right of the view tabs: host pills, unread bus messages, toggles, log state.
fn header_extras(app: &App) -> Vec<(Span<'static>, HeaderHit)> {
    let mut out = Vec::new();
    if app.has_multiple_hosts() {
        out.push((Span::raw(" "), HeaderHit::None));
        for (hname, hdata) in &app.hosts {
            let (sym, color) = match hdata.status {
                crate::hosts::HostStatus::Connected => ("●", app.theme.success),
                crate::hosts::HostStatus::Reconnecting(_) => ("◌", app.theme.warn),
                crate::hosts::HostStatus::Disconnected => ("◌", app.theme.muted),
            };
            let is_filtered = app.host_filter.as_deref() == Some(hname.as_str());
            let (name, name_color) = if is_filtered {
                (format!(" [{hname}]"), app.theme.accent)
            } else {
                (format!(" {hname}"), app.theme.title)
            };
            let hit = HeaderHit::Host(hname.clone());
            out.push((
                Span::styled(format!(" {sym}"), Style::default().fg(color)),
                hit.clone(),
            ));
            out.push((Span::styled(name, Style::default().fg(name_color)), hit));
        }
    }
    let unread = app.unread_bus();
    if unread > 0 {
        out.push((
            Span::styled(
                tr!("  bus:{n} 未讀", n = unread),
                Style::default().fg(app.theme.accent_secondary),
            ),
            HeaderHit::None,
        ));
    }
    // Only show non-default states; default values take no space.
    let flags: String = [
        app.raw_md.then(|| "raw".to_string()),
        app.show_thoughts.then(|| tr!("思考")),
        app.show_tools.then(|| tr!("工具展開")),
        app.show_long.then(|| tr!("長訊息展開")),
        (!app.mouse_capture).then(|| tr!("滑鼠關")),
        (app.view == CenterView::Transcript && app.transcript_scroll.is_some())
            .then(|| tr!("⏸暫停跟隨")),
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

/// Second header row: the view tabs (current view underlined in the accent colour, so it does
/// not compete with the filled project chip above), then the extras. The tabs shorten to their first letters before the extras are cut off.
fn draw_view_row(f: &mut TuiFrame, area: Rect, app: &mut App) {
    if area.height == 0 {
        return;
    }
    let views = header_views(app.view);
    let extras = header_extras(app);
    let extras_w: usize = extras.iter().map(|(s, _)| s.width()).sum();
    let tabs_w = |short: bool| -> usize {
        views
            .iter()
            .map(|(_, l)| view_tab_text(l, short).width().saturating_add(1))
            .sum()
    };
    let short = tabs_w(false).saturating_add(extras_w) > usize::from(area.width);

    let mut row: Vec<(Span<'static>, HeaderHit)> = Vec::new();
    for (view, label) in views {
        let style = if view == app.view {
            Style::default()
                .fg(app.theme.accent)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            Style::default().fg(app.theme.muted)
        };
        row.push((
            Span::styled(view_tab_text(label, short), style),
            HeaderHit::View(view),
        ));
        row.push((Span::raw(" "), HeaderHit::None));
    }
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
            HeaderHit::Host(name) => app.header_host_areas.push((rect, name)),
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
    let show_remote_host_badge = multi_host && app.host_filter.is_none();
    let show_project_guide = multi_host && app.effective_project_scope().is_none();
    // The padding column and the separator take 2 columns.
    let inner_w = area.width.saturating_sub(2) as usize;

    // Single row per session: status + label + a few alert markers.
    // Model, branch, context, cost, etc. are shown in the transcript footer below, not repeated in the sidebar.
    // In the host-grouped sidebar the host header replaces the per-row `[host]` tag; only
    // ended sessions (listed below the shared fold header, outside their host group) keep it.
    let live_count = app.live_visible_count();
    let mut chips: Vec<Option<ProjectChip>> = Vec::with_capacity(sessions.len());
    let session_items: Vec<ListItem> = sessions
        .iter()
        .enumerate()
        .map(|(row_idx, (host_name, s))| {
            let color = crate::project::session_color(s, &theme);
            let dim = Style::default().fg(theme.muted);
            let is_ended = !s.status.is_live();
            let depth = app.session_tree_depth(host_name, &s.id);
            // A cross-host worker whose host is not reachable: a read-only stand-in.
            let placeholder = app.is_remote_placeholder(host_name, &s.id);
            let mut spans: Vec<Span<'static>> = Vec::new();
            let mut used = 0usize;

            if is_ended {
                push_span(&mut spans, &mut used, "  ", dim);
            } else if show_project_guide {
                let guide_color = theme.project_color(crate::app::project_color_index(
                    &app.resolve_logical_project(host_name, s.project_root()),
                ));
                push_span(&mut spans, &mut used, "│", Style::default().fg(guide_color));
            }
            if depth > 0 {
                let indent = if !is_ended && show_project_guide {
                    depth.min(3)
                } else {
                    depth.min(3) * 2
                };
                push_span(&mut spans, &mut used, " ".repeat(indent), dim);
                push_span(&mut spans, &mut used, "↳", dim);
            }
            let mut chip = None;
            if show_project && depth == 0 && !(multi_host && row_idx < live_count) {
                let fill = theme.project_color(crate::app::project_color_index(s.project_root()));
                let start = used;
                push_span(
                    &mut spans,
                    &mut used,
                    format!(
                        "{} ",
                        truncate_width(&project_name(s.project_root(), &roots), 8)
                    ),
                    Style::default().fg(theme.badge_fg(fill)).bg(fill),
                );
                chip = Some(ProjectChip {
                    columns: start..used,
                    fill,
                });
            }
            chips.push(chip);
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
            let nested_remote = app.is_nested_remote(host_name, &s.id);
            if !placeholder && (nested_remote || show_remote_host_badge && host_name != "local") {
                right.push((format!("@{host_name}"), theme.accent));
            } else if let Some(from) = s.remote_parent.as_ref().filter(|_| !nested_remote) {
                right.push((format!("@{}", from.host), theme.muted));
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
                format!(" {}", truncate_width(&s.label, budget)),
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

    if multi_host {
        draw_grouped_sessions(f, area, app, session_items, &chips);
        return;
    }
    let mut items = session_items;

    // Fold header for ended sessions. When expanded it sits between the live and the ended
    // sessions so the ended ones render below it; when collapsed it closes the session list.
    let ended = app.ended_count();
    let fold_row = app.ended_fold_row(sessions.len());
    let fold_mark = ended_fold_mark(app);
    if ended > 0 {
        let arrow = if app.show_ended { "▾" } else { "▸" };
        items.insert(
            fold_row.min(items.len()),
            ListItem::new(Line::from(Span::styled(
                format!("{arrow} {}{fold_mark}", tr!("已結束 ({n})", n = ended)),
                Style::default().fg(theme.muted),
            ))),
        );
    }

    let mut list_state = ListState::default();
    if let Some(focus) = &app.sidebar_focus {
        match focus {
            SidebarFocus::EndedFold => {
                if ended > 0 {
                    list_state.select(Some(fold_row));
                }
            }
            SidebarFocus::LogicalProjectHeader(_) => {}
        }
    } else if !sessions.is_empty() {
        let selected = app.selected.min(sessions.len() - 1);
        list_state.select(Some(app.session_list_row(selected, ended > 0)));
    }

    let block = sessions_block(app, ended);
    let inner = block.inner(area);
    let list = List::new(items)
        .block(block)
        .highlight_style(theme.selection());
    f.render_stateful_widget(list, area, &mut list_state);
    if app.sidebar_focus.is_none() {
        let chip = chips.get(app.selected).and_then(Option::as_ref);
        restore_selected_chip(f, inner, &list_state, chip, &theme);
    }
    draw_selection_bar(f, area, &list_state, &theme);
    app.sessions_offset = list_state.offset();
}

/// The filled project name of a Sessions row, as columns from the start of the row.
struct ProjectChip {
    columns: std::ops::Range<usize>,
    fill: Color,
}

/// The selection style covers the whole row, so put the colours of the selected row's chip back:
/// its text colour is chosen for its fill and can be invisible on the selection tint.
fn restore_selected_chip(
    f: &mut TuiFrame,
    inner: Rect,
    list_state: &ListState,
    chip: Option<&ProjectChip>,
    theme: &crate::theme::Theme,
) {
    let Some(chip) = chip else {
        return;
    };
    let Some(row) = list_state
        .selected()
        .and_then(|row| row.checked_sub(list_state.offset()))
        .and_then(|row| u16::try_from(row).ok())
        .filter(|row| *row < inner.height)
    else {
        return;
    };
    let y = inner.y.saturating_add(row);
    for column in chip.columns.clone() {
        let Some(x) = u16::try_from(column).ok().filter(|x| *x < inner.width) else {
            break;
        };
        if let Some(cell) = f.buffer_mut().cell_mut((inner.x.saturating_add(x), y)) {
            cell.set_fg(theme.badge_fg(chip.fill)).set_bg(chip.fill);
            cell.modifier.remove(Modifier::REVERSED);
        }
    }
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

/// Rows of the Sessions list on screen: below the title, left of the separator.
pub(crate) fn sessions_list_area(area: Rect) -> Rect {
    Rect {
        y: area.y.saturating_add(1),
        width: area.width.saturating_sub(1),
        height: area.height.saturating_sub(1),
        ..area
    }
}

/// Sidebar block with the title / fold hint shared by flat and grouped session lists. The
/// title is focused while the cursor is on a sidebar header or fold row.
fn sessions_block(app: &mut App, ended: usize) -> Block<'static> {
    let theme = app.theme.clone();
    app.panel_dividers
        .push(app.sessions_area.right().saturating_sub(1));
    let title = if app.has_multiple_hosts() {
        if app.effective_project_scope().is_none() {
            tr!(" Sessions · 全部 ")
        } else {
            tr!(" Sessions ")
        }
    } else if !app.scope_here {
        tr!(" Sessions · 全部 ")
    } else {
        tr!(" Sessions ")
    };
    let focused = app.sidebar_focus.is_some();
    let mut block =
        panel_block(&theme, true).title(Line::styled(title, panel_title_style(&theme, focused)));
    if ended > 0 {
        block = block
            .title(Line::styled(tr!(" E 摺疊 "), Style::default().fg(theme.muted)).right_aligned());
    }
    block
}

/// Header line of one cross-host logical project group in Scope mode: `▾ ■ ertangle (3) ⏸1`.
pub(crate) fn logical_project_header_line(
    app: &App,
    logical: &str,
    inner_w: usize,
) -> Line<'static> {
    let theme = app.theme.clone();
    let folded = app.collapsed_logical_projects.contains(logical);
    let arrow = if folded { "▸" } else { "▾" };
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
    let badge_str = (pending > 0).then(|| format!(" ⏸{pending}"));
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

/// Multi-host sidebar: sessions grouped by logical project, with the Ended fold at the bottom.
fn draw_grouped_sessions(
    f: &mut TuiFrame,
    area: Rect,
    app: &mut App,
    session_items: Vec<ListItem<'static>>,
    chips: &[Option<ProjectChip>],
) {
    let theme = app.theme.clone();
    // The padding column and the separator take 2 columns.
    let inner_w = area.width.saturating_sub(2) as usize;
    let ended = app.ended_count();
    let rows = app.sidebar_rows();
    let current = app.current_sidebar_row();
    let mut slots: Vec<Option<ListItem<'static>>> = session_items.into_iter().map(Some).collect();
    let mut items: Vec<ListItem> = Vec::with_capacity(rows.len());
    for row in &rows {
        let item = match row {
            crate::app::SidebarRow::LogicalProject(name) => Some(ListItem::new(
                logical_project_header_line(app, name, inner_w),
            )),
            crate::app::SidebarRow::Session(i) => slots.get_mut(*i).and_then(Option::take),
            crate::app::SidebarRow::EndedFold => {
                let arrow = if app.show_ended { "▾" } else { "▸" };
                let ended_text = tr!("已結束 ({n})", n = ended);
                Some(ListItem::new(Line::from(Span::styled(
                    format!("{arrow} {ended_text}{}", ended_fold_mark(app)),
                    Style::default().fg(theme.muted),
                ))))
            }
        };
        items.push(item.unwrap_or_else(|| ListItem::new(Line::default())));
    }
    let mut list_state = ListState::default();
    list_state.select(
        current
            .as_ref()
            .and_then(|cur| rows.iter().position(|r| r == cur)),
    );
    let block = sessions_block(app, ended);
    let inner = block.inner(area);
    let list = List::new(items)
        .block(block)
        .highlight_style(theme.selection());
    f.render_stateful_widget(list, area, &mut list_state);
    if let Some(crate::app::SidebarRow::Session(i)) = current {
        let chip = chips.get(i).and_then(Option::as_ref);
        restore_selected_chip(f, inner, &list_state, chip, &theme);
    }
    draw_selection_bar(f, area, &list_state, &theme);
    app.sessions_offset = list_state.offset();
}

pub(crate) fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Transcript fingerprint: streaming appends change the last line or line count; cap truncation changes the first line.
pub(crate) fn transcript_stamp(app: &App, id: &SessionId) -> TranscriptStamp {
    app.state
        .transcripts
        .get(id)
        .map_or(TranscriptStamp::default(), |b| TranscriptStamp {
            len: b.len(),
            front_len: b.front().map_or(0, String::len),
            front_hash: b.front().map_or(0, |s| fnv1a(s.as_bytes())),
            back_len: b.back().map_or(0, String::len),
            back_hash: b.back().map_or(0, |s| fnv1a(s.as_bytes())),
        })
}

/// Find a safe prefix split point in the raw transcript (0..S is the safe prefix, S..len is the tail).
/// Choose conservatively: never split inside an unclosed Markdown fence, table, or active tool call.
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
        let in_p = prompt_after.get(rel - 1).copied().unwrap_or(false)
            && buf.get(abs).is_some_and(|l| l.starts_with("  "));
        if !in_f
            && !in_p
            && buf.get(abs - 1).is_some_and(|l| l.trim().is_empty())
            && !buf.get(abs).is_some_and(|l| l.starts_with("  ✓"))
        {
            return abs;
        }
    }

    // If no blank line, find a standalone normal line outside code fences and multiline prompts.
    for rel in (1..=search_end).rev() {
        let abs = start.saturating_add(rel);
        let in_f = fence_after.get(rel - 1).copied().unwrap_or(false);
        let in_p = prompt_after.get(rel - 1).copied().unwrap_or(false)
            && buf.get(abs).is_some_and(|l| l.starts_with("  "));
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
        if next.starts_with("  ✓") {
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

/// Build styled, wrapped lines from the transcript according to current mode (Markdown / raw) and width.
/// Tool calls (`▸ ...`) and results (`  ✓ ...` / `  ✗ ...`) are shown verbatim and colored.
fn tool_line(l: &str, theme: &crate::theme::Theme) -> Option<Line<'static>> {
    let style = if l.starts_with("▸ [subagent]") {
        Style::default().fg(theme.accent_secondary)
    } else if l.starts_with("▸ ") {
        Style::default().fg(theme.accent)
    } else if l.starts_with("  ✓") {
        Style::default().fg(theme.muted)
    } else if l.starts_with("  ✗") {
        Style::default().fg(theme.error)
    } else {
        return None;
    };
    Some(Line::from(Span::styled(l.to_string(), style)))
}

pub(crate) fn render_transcript_slice<'a>(
    lines_iter: impl Iterator<Item = &'a String>,
    raw_md: bool,
    filter: &TranscriptFilter,
    active_tools: &[ertangle_core::ActiveTool],
    width: usize,
    base_line_idx: usize,
    theme: &crate::theme::Theme,
) -> (
    Vec<Line<'static>>,
    Vec<markdown::LinkTarget>,
    Vec<markdown::WrapRowMeta>,
) {
    let src = crate::app::visible_transcript(lines_iter, filter, active_tools);
    if raw_md {
        let lines: Vec<Line<'static>> = src
            .iter()
            .map(|l| Line::raw(crate::sanitize_display_text(l.as_ref()).into_owned()))
            .collect();
        let (wrapped, meta) = markdown::wrap_lines_with_meta(lines, width);
        (wrapped, Vec::new(), meta)
    } else {
        let mut out: Vec<Line<'static>> = Vec::with_capacity(src.len());
        let mut links: Vec<markdown::LinkTarget> = Vec::new();
        let mut row_meta: Vec<markdown::WrapRowMeta> = Vec::with_capacity(src.len());
        let mut batch: Vec<&str> = Vec::new();
        let mut fence: Option<markdown::FenceOpen> = None;
        let mut in_prompt = false;
        for l in &src {
            let s: &str = l.as_ref();
            if in_prompt {
                if s.starts_with("  ") {
                    batch.push(s);
                    continue;
                }
                in_prompt = false;
            }
            if let Some(open) = fence {
                if markdown::is_closing_fence(s, open) {
                    fence = None;
                }
                batch.push(s);
                continue;
            }
            if ertangle_core::parse_prompt_line(s).is_some() {
                in_prompt = true;
                batch.push(s);
            } else if let Some(line) = tool_line(crate::sanitize_display_text(s).as_ref(), theme) {
                if !batch.is_empty() {
                    let (b_lines, b_links, b_meta) = markdown::Renderer::with_theme(theme)
                        .render_and_wrap_with_meta(&batch, width, base_line_idx + out.len());
                    out.extend(b_lines);
                    links.extend(b_links);
                    row_meta.extend(b_meta);
                    batch.clear();
                }
                let (wl, wm) = markdown::wrap_line_with_meta(line, width);
                out.extend(wl);
                row_meta.extend(wm);
            } else {
                if let Some((open, _)) = markdown::open_fence(s) {
                    fence = Some(open);
                }
                batch.push(s);
            }
        }
        if !batch.is_empty() {
            let (b_lines, b_links, b_meta) = markdown::Renderer::with_theme(theme)
                .render_and_wrap_with_meta(&batch, width, base_line_idx + out.len());
            out.extend(b_lines);
            links.extend(b_links);
            row_meta.extend(b_meta);
        }
        (out, links, row_meta)
    }
}

pub(crate) fn build_transcript_lines(
    app: &App,
    id: &SessionId,
    width: usize,
) -> (Vec<Line<'static>>, Vec<markdown::LinkTarget>) {
    let theme = app.theme.clone();
    let buf = match app.state.transcripts.get(id) {
        Some(b) => b,
        None => return (Vec::new(), Vec::new()),
    };
    let active = app
        .state
        .sessions
        .get(id)
        .map(|s| s.active_tools.as_slice())
        .unwrap_or(&[]);
    let (lines, links, _) = render_transcript_slice(
        buf.iter(),
        app.raw_md,
        &app.transcript_filter(),
        active,
        width,
        0,
        &theme,
    );
    (lines, links)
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
    let active = app
        .state
        .sessions
        .get(id)
        .map(|s| s.active_tools.as_slice())
        .unwrap_or(&[]);
    let curr_stamp = transcript_stamp(app, id);
    let filter = app.transcript_filter();

    let can_incremental = if let Some(c) = &app.md_cache {
        c.session == *id
            && c.raw == app.raw_md
            && c.width == area_width
            && c.filter == filter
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
                        &[],
                        width,
                        c.prefix_lines_count,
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
                active,
                width,
                c.prefix_lines_count,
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
                &[],
                width,
                0,
                &theme,
            );
            let p_len = p_lines.len();
            let p_links_len = p_links.len();

            let (t_lines, t_links, t_meta) = render_transcript_slice(
                buf.range(safe_boundary..buf.len()),
                app.raw_md,
                &filter,
                active,
                width,
                p_len,
                &theme,
            );

            p_lines.extend(t_lines);
            p_links.extend(t_links);
            p_meta.extend(t_meta);
            (p_lines, p_links, p_meta, p_len, p_links_len)
        } else {
            let (all_lines, all_links, all_meta) =
                render_transcript_slice(buf.iter(), app.raw_md, &filter, active, width, 0, &theme);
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
            filter,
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
                None => ertangle_core::USER_PROMPT_MARK.to_string(),
                Some(f) => {
                    let name = app.state.sessions.get(f).map_or(f, |s| s.label.as_str());
                    format!("{}[{name}] ", ertangle_core::OTHER_PROMPT_MARK)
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
        .map(|item| (ertangle_core::USER_PROMPT_MARK.to_string(), item.as_str()));
    let mut out = dim_prompt_rows(app, pending, &tr!("等待送達 · S 立即送出"), width);
    out.extend(dim_prompt_rows(app, queued, &tr!("排隊中"), width));
    out
}

/// One dimmed row per prompt (`head`, first line, `…` when it has more, `[tag]`), wrapped to `width`.
fn dim_prompt_rows<'a>(
    app: &App,
    items: impl Iterator<Item = (String, &'a str)>,
    tag: &str,
    width: usize,
) -> Vec<Line<'static>> {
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
        out.extend(markdown::wrap_line(line, width));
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
                || c.filter != app.transcript_filter()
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

    let queued_lines = selected
        .as_ref()
        .map(|id| queued_prompt_lines(app, id, inner_w))
        .unwrap_or_default();
    let md_len = app.md_cache.as_ref().map_or(0, |c| c.lines.len());

    // The title takes the first row.
    let viewport = area.height.saturating_sub(1) as usize;
    let total = md_len.saturating_add(queued_lines.len());
    app.transcript_viewport = viewport;
    app.transcript_total = total;
    app.transcript_area = area;
    app.transcript_inner_w = inner_w;

    // Always show an animated indicator while the selected session is busy with no tool
    // in flight, even before the first token arrives. Rendering here keeps the markdown
    // cache deterministic for unit tests.
    let live_text = selected
        .as_ref()
        .and_then(|id| {
            app.state
                .sessions
                .get(id)
                .filter(|s| {
                    s.status == SessionStatus::Busy && s.active_tools.iter().all(|t| t.launched)
                })
                .map(|_| id)
        })
        .filter(|_| app.transcript_scroll.is_none())
        .map(|id| {
            let preview = app
                .state
                .transcripts
                .get(id)
                .and_then(|buf| buf.back())
                .and_then(|line| crate::app::strip_thought_prefix(line))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(60).collect::<String>());
            match preview {
                Some(p) => format!("{} {} · {}", spinner_frame(), tr!("思考中"), p),
                None => format!("{} {}", spinner_frame(), tr!("思考中...")),
            }
        });

    let content_viewport = if live_text.is_some() {
        viewport.saturating_sub(1)
    } else {
        viewport
    };
    let max_off = total.saturating_sub(content_viewport);
    let off = match app.transcript_scroll {
        Some(o) => {
            let o = o.min(max_off);
            // Do not resume auto-follow while searching so new output doesn't scroll the current match away.
            if o >= max_off && app.search.is_none() {
                app.transcript_scroll = None;
            }
            o
        }
        None => max_off,
    };

    let pct = (off * 100)
        .checked_div(max_off)
        .map(|p| p.min(100))
        .unwrap_or(100);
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
        pct,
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
            tr!("這裡會顯示 agent 的輸出。按 i 輸入 prompt、n 建立 session、g 切換 Diff 視圖。"),
            Style::default().fg(theme.muted),
        ));
    }

    if let Some(text) = live_text {
        if visible.len() < viewport {
            let live = Line::styled(
                text,
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::ITALIC),
            );
            visible.push(live);
        }
    }

    let para = Paragraph::new(visible).block(panel_block(&theme, false).title(title));
    f.render_widget(para, area);
    app.transcript_offset = off;
    // Below the title row, after the padding column and before the scrollbar.
    let body = Rect::new(
        area.x.saturating_add(1),
        area.y.saturating_add(1),
        area.width.saturating_sub(2),
        u16::try_from(content_viewport).unwrap_or(u16::MAX),
    )
    .intersection(area);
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
        let mut sb_state = ScrollbarState::new(max_off).position(off);
        let sb_area = Rect {
            x: area.x + area.width.saturating_sub(1),
            y: area.y + 1,
            width: 1,
            height: area.height.saturating_sub(1),
        };
        f.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None),
            sb_area,
            &mut sb_state,
        );
    }
}

/// Title row of the Transcript, most important first: who it is (project when the scope spans
/// several, label, branch), then context usage, agent and model, cost, background processes,
/// effort, role, permission, scroll position, and the transport last.
/// Parts that do not fit in `width` columns are dropped whole from the end.
pub(crate) fn transcript_title(
    app: &App,
    session: Option<&ertangle_core::Session>,
    branch: Option<&str>,
    pct: usize,
    width: usize,
) -> Line<'static> {
    transcript_title_at(
        app,
        session,
        branch,
        pct,
        width,
        ertangle_core::now_millis(),
    )
}

pub(crate) fn transcript_title_at(
    app: &App,
    session: Option<&ertangle_core::Session>,
    branch: Option<&str>,
    pct: usize,
    width: usize,
    now_ms: u64,
) -> Line<'static> {
    let theme = &app.theme;
    let Some(s) = session else {
        return Line::styled(
            tr!(" (尚無 session：按 n 建立，或直接輸入 prompt) "),
            Style::default().fg(theme.muted),
        );
    };
    let muted = Style::default().fg(theme.muted);
    let mut parts: Vec<(String, Style)> = Vec::new();
    if app.effective_project_scope().is_none() {
        parts.push((
            format!("[{}]", project_name(s.project_root(), &all_roots(app))),
            muted,
        ));
    }
    parts.push((
        s.label.clone(),
        panel_title_style(theme, app.sidebar_focus.is_none()),
    ));
    if let Some(b) = branch {
        parts.push((format!("@{b}"), muted));
    }
    if let Some(c) = s.context {
        parts.push((format!("ctx {}", c.short()), muted));
    }
    let mut model = s.kind.id().to_string();
    if let Some(m) = s.model.as_deref().filter(|m| !m.is_empty()) {
        model.push(':');
        model.push_str(m);
    }
    parts.push((model, muted));
    if let Some(hit) = s.limit_hit.filter(|_| s.is_stopped_at_limit()) {
        parts.push((hit.describe(), Style::default().fg(theme.error)));
    } else {
        match s.limit_usage() {
            Some((usage, pct)) => {
                let color = if pct >= ertangle_daemon::config::DEFAULT_BUDGET_WARN_PERCENT {
                    theme.warn
                } else {
                    theme.muted
                };
                parts.push((usage, Style::default().fg(color)));
            }
            None => parts.push((format!("${:.4}", s.cost.usd), muted)),
        }
    }
    if let Some(cache_pct) = s.cost.cache_hit_percent() {
        let color = if s.cost.is_cache_hit_low() {
            theme.warn
        } else {
            theme.muted
        };
        parts.push((format!("CR {cache_pct}%"), Style::default().fg(color)));
    }
    if app.is_cache_cold_hint(s, now_ms) {
        parts.push(("cold".to_string(), Style::default().fg(theme.warn)));
    }
    if !s.bg_procs.is_empty() {
        let count = s.bg_procs.len();
        let name = s.bg_procs.first().map_or("", |p| p.name.as_str());
        let more = if count > 1 { "…" } else { "" };
        let color = if s.status == SessionStatus::Idle {
            theme.warn
        } else {
            theme.muted
        };
        parts.push((
            format!("bg:{count} ({name}{more})"),
            Style::default().fg(color),
        ));
    }
    if let Some(e) = s.effort.as_deref().filter(|e| !e.is_empty()) {
        parts.push((format!("effort {e}"), muted));
    }
    if s.role != ertangle_core::Role::Worker || s.parent.is_some() {
        parts.push((format!("role {}", s.role.id()), muted));
    }
    if s.permission != PermissionPolicy::Auto {
        parts.push((format!("perm {}", s.permission.id()), muted));
    }
    parts.push((format!("{pct}%"), muted));
    let transport = if s.transport.is_empty() {
        "-"
    } else {
        &s.transport
    };
    parts.push((transport.to_string(), muted));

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
                " Diff: {label} ({branch})  {file_part}+{added} -{removed}  ·  j/k 選行 · {{/}} hunk · (/) 檔案 · Enter 摺疊 · X 退回 · c 註解 · M 合併 ",
                label = s.label,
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
            tr!("(尚無 diff 資料，按 r 重新載入)"),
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
        .padding(ratatui::widgets::Padding::horizontal(1))
        .title(Line::styled(
            title,
            panel_title_style(&theme, app.sidebar_focus.is_none()),
        ));
    // A tint, not reverse video: reversing would turn each coloured column (old line number,
    // new line number, text) into a block of its own colour.
    let list = List::new(items)
        .block(block)
        .highlight_style(
            Style::default()
                .bg(theme.surface)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");
    f.render_stateful_widget(list, area, &mut list_state);

    // The title takes the first row.
    let viewport = area.height.saturating_sub(1) as usize;
    let total = app.diff_lines.len();
    if total > viewport {
        let max_off = total - viewport;
        let pos = app.diff_cursor.saturating_sub(viewport / 2).min(max_off);
        let mut sb_state = ScrollbarState::new(max_off).position(pos);
        let sb_area = Rect {
            x: area.x + area.width.saturating_sub(1),
            y: area.y + 1,
            width: 1,
            height: area.height.saturating_sub(1),
        };
        f.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None),
            sb_area,
            &mut sb_state,
        );
    }
}

pub(crate) fn draw_worktrees(f: &mut TuiFrame, area: Rect, app: &App) {
    let theme = app.theme.clone();
    let mut lines: Vec<Line> = Vec::new();
    if app.worktrees.is_empty() {
        lines.push(Line::styled(
            tr!("(目前沒有獨立 worktree；建立 session 時開啟 --worktree 或按 Ctrl-T)"),
            Style::default().fg(theme.muted),
        ));
    } else {
        for wt in &app.worktrees {
            let state_tag = if wt.live { "● live" } else { "✓ exited" };
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{:<20} ", wt.label),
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
    let block = panel_block(&theme, false).title(Line::styled(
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
    // A line on top carrying the title, one column of padding on the left.
    let inner_w = area.width.saturating_sub(1) as usize;
    let inner_h = area.height.saturating_sub(1) as usize;
    let mut lines: Vec<Line> = Vec::new();

    for q in app.state.pending_questions.values() {
        let default_header = tr!("提問");
        let header_str = q.header.as_deref().unwrap_or(&default_header);
        let q_budget = inner_w.saturating_sub(10).max(12);
        lines.push(Line::from(vec![
            Span::styled(
                tr!("⏸ 提問 "),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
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
                tr!("⏸ 核准 "),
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
        let div = if hidden_tasks > 0 {
            let note = format!("─ +{hidden_tasks} ");
            let note_w = UnicodeWidthStr::width(note.as_str());
            format!("{note}{}", "─".repeat(inner_w.saturating_sub(note_w)))
        } else {
            "─".repeat(inner_w.max(1))
        };
        lines.push(Line::styled(div, Style::default().fg(theme.muted)));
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
            .map(|s| s.label.clone())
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
    // Below the Flow pane: the line dividing the two panels carries the title.
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(theme.border))
        .padding(ratatui::widgets::Padding::left(1))
        .title(Line::styled(title, panel_title_style(&theme, false)));
    let para = Paragraph::new(lines)
        .block(block)
        .wrap(Wrap { trim: false });
    f.render_widget(para, area);
}

/// Draw the vertical line on the left edge of a right-hand column and return the area right of
/// it.
fn right_column(f: &mut TuiFrame, area: Rect, app: &mut App) -> Rect {
    if area.width == 0 {
        return area;
    }
    app.panel_dividers.push(area.x);
    let style = Style::default().fg(app.theme.border);
    let line: Vec<Line> = (0..area.height).map(|_| Line::styled("│", style)).collect();
    f.render_widget(Paragraph::new(line), Rect { width: 1, ..area });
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
            draw_bus(f, bottom, app);
            // Join the dividing line to the column's vertical line.
            let x = bottom.x.saturating_sub(1);
            if let Some(cell) = f
                .buffer_mut()
                .cell_mut((x, bottom.y))
                .filter(|c| c.symbol() == "│")
            {
                cell.set_symbol("├");
            }
        }
    } else {
        crate::flow::draw_flow_pane(f, area, app);
    }
}

/// Title of the spawn input box, fitted to `max_width` display columns. Key hints are dropped
/// first, then the cwd; whatever still overflows is clipped by the border widget.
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
    let mut hints = Vec::new();
    if multi {
        hints.push(tr!("Ctrl-O 主機"));
    }
    hints.push(tr!(
        "Ctrl-T worktree · Ctrl-R role · Shift-Tab 權限 · Ctrl-F effort"
    ));

    let join = |cwd: Option<&String>, hints: &[String]| {
        let parts: Vec<&str> = head
            .iter()
            .chain(cwd)
            .chain(&body)
            .chain(hints)
            .map(String::as_str)
            .collect();
        format!(" {} ", parts.join(" · "))
    };
    let fits = |title: &String| title.width() <= max_width;
    Some(join(cwd.as_ref(), &hints))
        .filter(fits)
        .or_else(|| Some(join(cwd.as_ref(), &[])).filter(fits))
        .unwrap_or_else(|| join(None, &[]))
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
    if app.mode != Mode::Normal {
        Some(app.theme.accent)
    } else if app.input_nudging() {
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
    let title = match app.mode {
        Mode::Normal if nudging => tr!(" 請先按 {keys} 才能輸入 ", keys = keys),
        Mode::Normal => tr!(" 輸入 (i 輸入 · ? 說明) "),
        Mode::Help => tr!(" 說明 "),
        Mode::Settings => tr!(" 設定 "),
        Mode::Qr => tr!(" QR Code "),
        Mode::Quota => tr!(" 額度 "),
        Mode::Ps => tr!(" 處理程序 "),
        Mode::Hosts => tr!(" 主機 "),
        Mode::PairCode => crate::xhost::prompt_title(app),
        Mode::Prompt => match app
            .selected_id()
            .and_then(|id| app.state.queues.get(&id).map(Vec::len))
            .unwrap_or(0)
        {
            0 => format!(
                " {to}{}",
                tr!("prompt (@ 附檔 · Enter 送出 · Alt-Enter 排隊 · Ctrl-T 換 session) ")
            ),
            n => format!(
                " {to}{}",
                tr!(
                    "prompt (排隊 {n} 則 · Alt-Enter 再排 · Ctrl-T 換 session) ",
                    n = n
                )
            ),
        },
        Mode::Spawn => spawn_title(app, crate::inputbox::text_width(area.width)),
        Mode::Menu => tr!(" 選單 "),
        Mode::Pick => tr!(" 選擇 (Enter 確認 · Esc 取消) "),
        Mode::Message => format!(" {to}message "),
        Mode::Review => format!(" {to}{}", tr!("review 註解 ")),
        Mode::Command if app.command_slash => crate::commands::slash_line_title(app),
        Mode::Command => tr!(" ertangle 命令 (Tab 自動完成) "),
        Mode::Jump => tr!(" 跳轉 session "),
        Mode::Search => tr!(" 搜尋 (Enter／↓ 下一個 · ↑ 上一個 · Esc 離開) "),
    };
    let state_color = input_state_color(app);
    let style = match state_color {
        Some(c) if !nudging => Style::default().fg(c),
        _ => Style::default(),
    };
    let text_area = crate::inputbox::text_area(area);

    // Soft-wrap layout; when exceeding MAX_ROWS, show only the window around the cursor.
    let inner_w = usize::from(text_area.width);
    let rows = crate::inputbox::rows(&app.input, inner_w);
    let (cur_row, cursor_col) = crate::inputbox::cursor_pos(&app.input, &rows, app.input_cursor);
    let visible_rows = usize::from(text_area.height).max(1);
    let first = (cur_row + 1)
        .saturating_sub(visible_rows)
        .min(rows.len().saturating_sub(visible_rows));
    let sel = crate::inputbox::selection_range(app.input_sel);
    let mut visible: Vec<Line> = rows
        .iter()
        .skip(first)
        .take(visible_rows)
        .map(|r| crate::inputbox::row_line(&app.input, *r, sel))
        .collect();

    // The mode hint is the placeholder of an empty input, and sits on the separator once there
    // is text, so it stays visible while typing.
    let hint = title.trim().to_string();
    let mut separator_hint = None;
    if app.input.is_empty() {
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
        let (placeholder, color) = match app.mode {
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
            Mode::Normal => (
                tr!("按 {keys} 開始輸入，? 看說明", keys = keys),
                theme.muted,
            ),
            _ if is_cold && app.mode == Mode::Prompt => (
                format!(
                    "{to}{}",
                    tr!("閒置已久，下一則訊息會較耗額度，建議開新 Session")
                ),
                theme.muted,
            ),
            _ => (hint, theme.muted),
        };
        visible = vec![Line::styled(placeholder, Style::default().fg(color))];
    } else if app.mode != Mode::Normal {
        separator_hint = Some(hint);
    }

    draw_input_separator(f, area, app, state_color, separator_hint);
    let prompt_area = Rect {
        x: area.x,
        width: area.width.min(crate::inputbox::PROMPT_W),
        ..text_area
    };
    let prompt_color = state_color.unwrap_or(theme.muted);
    f.render_widget(
        Paragraph::new(Line::styled(
            match app.mode {
                Mode::Command if app.command_slash => " / ",
                Mode::Command => " : ",
                _ => " › ",
            },
            Style::default()
                .fg(prompt_color)
                .add_modifier(Modifier::BOLD),
        )),
        prompt_area,
    );
    f.render_widget(Paragraph::new(visible).style(style), text_area);

    // Place the terminal cursor at the text so IME preedit anchors here.
    // `Normal` mode has no cursor; pair with hint text so the user knows to press i or Enter first.
    if app.mode != Mode::Normal && text_area.width > 0 && text_area.height > 0 {
        let x = text_area
            .x
            .saturating_add(cursor_col as u16)
            .min(text_area.right().saturating_sub(1));
        let y = text_area.y + (cur_row - first) as u16;
        f.set_cursor_position((x, y));
    }
}

/// The line above the input: plain border colour, or the state colour with the mode hint.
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
        push_span(
            &mut spans,
            &mut used,
            hint,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        );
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

pub(crate) fn draw_status(f: &mut TuiFrame, area: Rect, app: &App) {
    let theme = app.theme.clone();
    let hints = match app.view {
        CenterView::Transcript => tr!("  i 輸入  ? 說明  Space 選單  : 命令  q 離開"),
        CenterView::Diff => tr!("  ? 說明  e 編輯  c 註解  M 合併  q 離開"),
        CenterView::Worktrees => tr!("  ? 說明  M 合併  G 清理  q 離開"),
        CenterView::Tasks => {
            tr!("  j/k 選任務  Enter 跳到負責人  x 刪除  :task-status <狀態>  ? 說明")
        }
        CenterView::Flow => {
            tr!("  j/k 選 session  Enter 開逐字稿  l 圖／清單  Esc/F 返回  E 顯示已結束")
        }
        CenterView::Grid => tr!("  1-4/點擊 選格 (每頁 4 個)  Enter/V 回單一逐字稿  ? 說明"),
    };
    let notice = crate::notice::current(app).map(|n| {
        Span::styled(
            format!(" {} ", n.text()),
            Style::default()
                .fg(theme.badge_fg(theme.surface))
                .bg(theme.surface)
                .add_modifier(Modifier::BOLD),
        )
    });
    let mut spans = vec![
        Span::styled(
            format!(
                " {} ",
                crate::search::status_text(app)
                    .as_deref()
                    .unwrap_or(&app.status)
            ),
            Style::default()
                .fg(theme.badge_fg(theme.surface))
                .bg(theme.surface),
        ),
        Span::styled(hints, Style::default().fg(theme.label)),
    ];
    // First, so that a long status cannot push it off the line.
    if let Some(notice) = notice {
        spans.insert(0, notice);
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
