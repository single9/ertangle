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
    f.render_widget(ratatui::widgets::Clear, area);
    if theme.bg != Color::Reset {
        f.render_widget(
            Block::default().style(Style::default().fg(theme.text).bg(theme.bg)),
            area,
        );
    }
}

pub(crate) fn draw(f: &mut TuiFrame, app: &mut App) {
    // Paint the whole screen (both bg and base fg) for themes with an explicit background
    // (e.g. `light`); dark presets keep `bg = Reset` so terminal transparency shows through.
    if app.theme.bg != Color::Reset {
        f.render_widget(
            Block::default().style(Style::default().fg(app.theme.text).bg(app.theme.bg)),
            f.area(),
        );
    }
    app.input_inner_w = f.area().width.saturating_sub(2) as usize;
    let input_h = crate::inputbox::height_for(&app.input, f.area().width)
        .min(f.area().height.saturating_sub(10).max(3));
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),       // title, tabs, and cost
            Constraint::Min(6),          // main area
            Constraint::Length(input_h), // input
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
    app.projects_area = Rect::default();
    app.sessions_area = Rect::default();
    app.picker_area = Rect::default();
    app.picker_list_y = 0;
    app.picker_list_start = 0;
    app.picker_list_rows = 0;
    app.tab_areas.clear();
    app.help_tab_areas.clear();
    app.grid_areas.clear();
    app.tasks_area = Rect::default();
    app.task_rows.clear();

    let header_chunk = chunks.first().copied().unwrap_or(f.area());
    draw_header(f, header_chunk, app);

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
    let center = if has_pending {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(1)])
            .split(center);
        if let Some(&r0) = rows.first() {
            draw_pending_banner(f, r0, app);
        }
        rows.get(1).copied().unwrap_or(center)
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
            if app.flow_list || !crate::flow::draw_flow_graph(f, center, &model, cursor, &app.theme)
            {
                crate::flow::draw_flow(f, center, &model, cursor, &app.theme);
            }
        }
    }
    if let Some(a) = bus_area {
        if right_bus {
            draw_right_flow_and_bus(f, a, app);
        } else {
            crate::project::draw_project(f, a, app);
        }
    } else if app.bus_overlay {
        let ow = (main.width * 2 / 5).max(30).min(main.width);
        let r = Rect::new(main.x + main.width - ow, main.y, ow, main.height);
        clear_overlay(f, r, &app.theme);
        draw_right_flow_and_bus(f, r, app);
    }
    let input_chunk = chunks.get(2).copied().unwrap_or(f.area());
    let status_chunk = chunks.get(3).copied().unwrap_or(f.area());
    draw_input(f, input_chunk, app);
    draw_status(f, status_chunk, app);
    match app.mode {
        Mode::Menu => draw_menu(f, input_chunk, app),
        Mode::Command => draw_command_hints(f, input_chunk, app),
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
        Mode::Remotes => crate::remotes::draw(f, app),
        _ => {}
    }
    if app.file_preview.is_some() {
        crate::preview::draw_preview(f, app);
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
                .border_style(Style::default().fg(app.theme.border_focused))
                .title(format!(" {title} ")),
        ),
        area,
    );
}

/// `:` command-line hint overlay: anchored above-left of the input box, listing matching commands and usage.
pub(crate) fn draw_command_hints(f: &mut TuiFrame, input_area: Rect, app: &App) {
    let hints = crate::commands::hints_with_native(app);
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
    let w = (text_w + 4).min(f.area().width as usize) as u16;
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
                .border_style(Style::default().fg(app.theme.border_focused))
                .title(tr!(" 命令 (Tab 自動完成) ")),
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
fn render_overlay_scrollbar(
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

/// Settings panel: displays settings by tab, supporting Tab / 1-4 to switch tabs, Up/Down to select, Left/Right/Enter to adjust.
pub(crate) fn draw_settings(f: &mut TuiFrame, app: &App) {
    let theme = &app.theme;
    let Some(s) = app.settings.as_ref() else {
        return;
    };
    let active_tab = crate::settings::ITEMS
        .get(s.cursor)
        .map_or(0, |item| item.tab());
    let tab_items: Vec<(usize, crate::settings::Item)> = crate::settings::ITEMS
        .iter()
        .copied()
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
        lines.push({
            let is_project = matches!(s.scope, crate::settings::Scope::Project(_));
            let overridable = item.is_project_overridable();
            let overridden = is_project && overridable && item.is_project_overridden(s);
            let label = truncate_width(&item.label(s), label_w);
            let pad = label_w.saturating_sub(UnicodeWidthStr::width(label.as_str()));
            let raw_val = item.display(s);
            let value = if is_project && !overridable {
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
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };
            let val_style = if is_project && !overridable {
                base.fg(theme.muted)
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
    let (tab_row, underline_row) =
        underline_tab_rows(&labels, active_tab, tab_inner, tab_inner.y, theme, None);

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
            tr!(" ↑↓ 選 · Tab/1-4 切頁 · s 切專案設定 · Enter 開清單/切換 · ←→ 輪替 · Esc 關 ")
        }
        crate::settings::Scope::Project(_) => {
            tr!(" ↑↓ 選 · Tab/1-4 切頁 · s 切全域 · Del 清除覆寫 · Enter/←→ 修改 · Esc 關 ")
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
        let desc = crate::settings::ITEMS
            .get(s.cursor)
            .map(|item| item.description())
            .unwrap_or_default();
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
        draw_settings_sub(f, s, sub, area, theme);
    }
}

/// Settings value-picker list: overlaid on the settings panel with a filter input on the first row.
fn draw_settings_sub(
    f: &mut TuiFrame,
    s: &crate::settings::Settings,
    sub: &crate::settings::Sub,
    panel: Rect,
    theme: &crate::theme::Theme,
) {
    let Some(&item) = crate::settings::ITEMS.get(s.cursor) else {
        return;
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
            Span::styled(tr!(" 過濾："), Style::default().fg(theme.muted)),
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
            tr!(" (沒有符合的項目)"),
            Style::default().fg(theme.muted),
        )));
    }
    for (i, (value, label)) in all.iter().enumerate().skip(top).take(rows) {
        let is_current = saved_theme.map_or(*label == cur, |saved| value == saved);
        let mark = if is_current { "●" } else { " " };
        let style = if i == sub.cursor {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default().fg(theme.body)
        };
        lines.push(Line::from(Span::styled(format!(" {mark} {label}"), style)));
    }
    let loading = item == crate::settings::Item::Model && s.loading_models_pub();
    let title = tr!(
        " {item}{loading} · Enter 選定 · Esc 返回 ",
        item = item.label(s),
        loading = if loading {
            tr!("(載入中…)")
        } else {
            String::new()
        }
    );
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
            crate::menu::PickStage::ConfirmResumePrompt { .. }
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

fn format_banner_label(app: &App, host: &str, session: &str) -> String {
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
    let mine = is_selected(p_host, &p.session);
    let total_questions: usize = app
        .host_states()
        .into_iter()
        .map(|(_, s)| s.pending_questions.len())
        .sum();
    let total = permissions.len() + total_questions;
    let more = if total > 1 {
        format!(" (+{})", total - 1)
    } else {
        String::new()
    };
    let keys = if mine {
        tr!("[a]llow [A]lways [d]eny")
    } else {
        tr!("(按 w 跳到該 session 後 a/d)")
    };
    let text = tr!(
        "⏸ {label} 要求 {title}：{detail}{more} {keys}",
        label = label,
        title = p.title,
        detail = truncate(&p.detail, 40),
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
        let is_waiting = s.status == SessionStatus::WaitingApproval
            || host_state
                .pending_permissions
                .values()
                .any(|p| p.session == *id)
            || host_state
                .pending_questions
                .values()
                .any(|q| q.session == *id);
        let mut style = Style::default().fg(match s.status {
            SessionStatus::Failed => app.theme.error,
            SessionStatus::Busy => app.theme.success,
            SessionStatus::Sleeping => app.theme.info,
            SessionStatus::Idle => app.theme.label,
            _ => app.theme.muted,
        });
        if is_waiting {
            style = Style::default()
                .fg(app.theme.badge_fg(app.theme.warn))
                .bg(app.theme.warn)
                .add_modifier(Modifier::BOLD);
        }
        if i == sel {
            style = style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
        }
        let label = if multi_host {
            let hname = vis.get(i).map(|(h, _)| h.as_str()).unwrap_or("");
            format!(" {} [{hname}] {} ", s.status.glyph(), s.label)
        } else {
            format!(" {} {} ", s.status.glyph(), s.label)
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

pub(crate) fn tab(label: &str, active: bool, theme: &crate::theme::Theme) -> Span<'static> {
    if active {
        Span::styled(
            format!(" [{label}] "),
            Style::default()
                .fg(theme.badge_fg(theme.accent))
                .bg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(format!("  {label}  "), Style::default().fg(theme.muted))
    }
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

pub(crate) fn draw_header(f: &mut TuiFrame, area: Rect, app: &mut App) {
    let live = app.state.live_sessions().count();
    let cost = app.state.total_cost();
    app.header_host_areas.clear();

    let (left_badge, left_badge_bg) = if !app.has_multiple_hosts() {
        (
            format!(" {} ", project_name(&app.home_project, &[])),
            app.theme
                .project_color(crate::app::project_color_index(&app.home_project)),
        )
    } else if app.sidebar_mode == crate::app::SidebarMode::HostTree {
        (format!(" {} ", tr!("全部主機")), app.theme.accent)
    } else {
        match (app.effective_project_scope(), &app.host_filter) {
            (Some(p), None) => (
                format!(" {p} "),
                app.theme.project_color(crate::app::project_color_index(&p)),
            ),
            (Some(p), Some(h)) => (
                format!(" {p} @{h} "),
                app.theme.project_color(crate::app::project_color_index(&p)),
            ),
            (None, Some(h)) => (format!(" @{h} "), app.theme.accent),
            (None, None) => (format!(" {} ", tr!("全部專案")), app.theme.accent),
        }
    };

    let mut tab_spans = vec![
        Span::styled(
            " ertangle ",
            Style::default()
                .fg(app.theme.badge_fg(app.theme.accent))
                .bg(app.theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            left_badge,
            Style::default()
                .fg(app.theme.badge_fg(left_badge_bg))
                .bg(left_badge_bg),
        ),
        tab("Overview", app.view == CenterView::Transcript, &app.theme),
        tab("Diff (g)", app.view == CenterView::Diff, &app.theme),
        tab("Worktrees", app.view == CenterView::Worktrees, &app.theme),
        tab("Tasks", app.view == CenterView::Tasks, &app.theme),
        tab("Flow (F)", app.view == CenterView::Flow, &app.theme),
        Span::raw("   "),
        Span::styled(
            format!("{live}/{} live", app.state.sessions.len()),
            Style::default().fg(app.theme.success),
        ),
        Span::styled(
            format!("  · {} tasks", crate::tasks::open_task_count(app)),
            Style::default().fg(app.theme.label),
        ),
    ];

    if app.view == CenterView::Grid {
        tab_spans.insert(7, tab("Grid", true, &app.theme));
    }

    if app.has_multiple_hosts() {
        tab_spans.push(Span::raw("  "));
        for (hname, hdata) in &app.hosts {
            let (sym, color) = match hdata.status {
                crate::hosts::HostStatus::Connected => ("●", app.theme.success),
                crate::hosts::HostStatus::Reconnecting(_) => ("◌", app.theme.warn),
                crate::hosts::HostStatus::Disconnected => ("◌", app.theme.muted),
            };
            let is_filtered = app.host_filter.as_deref() == Some(hname.as_str());
            let name_str = if is_filtered {
                format!(" [{hname}]")
            } else {
                format!(" {hname}")
            };
            let pill_start: usize = tab_spans.iter().map(Span::width).sum();
            tab_spans.push(Span::styled(format!(" {sym}"), Style::default().fg(color)));
            tab_spans.push(Span::styled(
                name_str,
                Style::default().fg(if is_filtered {
                    app.theme.accent
                } else {
                    app.theme.title
                }),
            ));
            let pill_end: usize = tab_spans.iter().map(Span::width).sum();
            let pill_w = pill_end.saturating_sub(pill_start);
            if area.height > 0 && pill_start < area.width as usize && pill_w > 0 {
                let w = (pill_w as u16).min(area.width.saturating_sub(pill_start as u16));
                app.header_host_areas.push((
                    Rect::new(area.x + pill_start as u16, area.y, w, 1),
                    hname.clone(),
                ));
            }
        }
    }

    let tabs = Line::from(tab_spans);

    let mut stat_spans = vec![
        Span::styled("  cost ", Style::default().fg(app.theme.muted)),
        Span::styled(
            format!("${:.4}", cost.usd),
            Style::default().fg(app.theme.warn),
        ),
        Span::styled(
            format!("  ({} in / {} out)", cost.input_tokens, cost.output_tokens),
            Style::default().fg(app.theme.muted),
        ),
    ];
    let q_start = stat_spans.len();
    stat_spans.extend(quota_spans(app));
    let q_end = stat_spans.len();
    stat_spans.extend([
        Span::styled(
            if app.unread_bus() > 0 {
                tr!("  bus:{n} 未讀", n = app.unread_bus())
            } else {
                String::new()
            },
            Style::default().fg(app.theme.accent_secondary),
        ),
        // Only show non-default states; default values take no space.
        Span::styled(
            [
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
            .collect::<String>(),
            Style::default().fg(app.theme.warn),
        ),
        Span::styled(
            if app.state.log_ok { "" } else { "   log ✗" },
            Style::default()
                .fg(app.theme.error)
                .add_modifier(Modifier::BOLD),
        ),
    ]);
    let stats = Line::from(stat_spans);

    // Position of quota summary, for mouse clicks to open the `:quota` overlay.
    let before: usize = stats
        .spans
        .get(..q_start)
        .unwrap_or(&[])
        .iter()
        .map(|s| s.width())
        .sum();
    let qw: usize = stats
        .spans
        .get(q_start..q_end)
        .unwrap_or(&[])
        .iter()
        .map(|s| s.width())
        .sum();
    app.quota_area = if qw > 0 && area.height > 1 {
        Rect::new(
            area.x + before as u16,
            area.y + 1,
            (qw as u16).min(area.width.saturating_sub(before as u16)),
            1,
        )
    } else {
        Rect::default()
    };
    f.render_widget(Paragraph::new(vec![tabs, stats]), area);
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

fn format_project_counts(live: usize, total: usize) -> String {
    if live > 0 {
        format!("({live} live / {total})")
    } else {
        format!("({total})")
    }
}

fn host_status_color(app: &App, host: &str) -> Color {
    match app.hosts.get(host).map(|h| &h.status) {
        Some(crate::hosts::HostStatus::Connected) | None => app.theme.success,
        Some(crate::hosts::HostStatus::Reconnecting(_)) => app.theme.warn,
        Some(crate::hosts::HostStatus::Disconnected) => app.theme.muted,
    }
}

fn draw_projects(f: &mut TuiFrame, area: Rect, app: &mut App) {
    app.projects_area = area;
    let inner_w = area.width.saturating_sub(2) as usize;
    if app.has_multiple_hosts() {
        let scope = app.effective_project_scope();
        let mut live = 0usize;
        let mut host_set: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        for (_, hname, hdata) in app.multi_host_hosts_ordered() {
            let mut host_live = 0usize;
            for s in hdata.state.sessions.values() {
                if !s.status.is_live() {
                    continue;
                }
                if scope
                    .as_ref()
                    .is_none_or(|p| app.resolve_logical_project(hname, s.project_root()) == *p)
                {
                    host_live += 1;
                }
            }
            if host_live > 0 {
                live += host_live;
                host_set.insert(hname.as_str());
            }
        }
        let host_count = host_set.len();
        let (dot, name, counts) = match (scope.as_deref(), app.host_filter.as_deref()) {
            (Some(p), None) => {
                let c = if host_count > 1 {
                    format!(" ({live} live · {host_count} hosts)")
                } else {
                    format!(" ({live} live)")
                };
                (
                    Span::styled(
                        "■ ",
                        Style::default()
                            .fg(app.theme.project_color(crate::app::project_color_index(p))),
                    ),
                    p.to_string(),
                    c,
                )
            }
            (None, None) => {
                let c = if host_count > 1 {
                    format!(" ({live} live · {host_count} hosts)")
                } else {
                    format!(" ({live} live)")
                };
                (
                    Span::styled("● ", Style::default().fg(app.theme.accent)),
                    tr!("全部專案"),
                    c,
                )
            }
            (None, Some(h)) => (
                Span::styled("● ", Style::default().fg(host_status_color(app, h))),
                format!("@{h} · {}", tr!("全部專案")),
                format!(" ({live} live)"),
            ),
            (Some(p), Some(h)) => (
                Span::styled(
                    "■ ",
                    Style::default()
                        .fg(app.theme.project_color(crate::app::project_color_index(p))),
                ),
                format!("{p} @{h}"),
                format!(" ({live} live)"),
            ),
        };
        let spans = switcher_spans(dot, &name, &counts, None, inner_w, &app.theme);
        let mut row = Line::from(spans);
        if app.sidebar_focus == Some(SidebarFocus::ProjectSwitcher) {
            row = row.patch_style(Style::default().add_modifier(Modifier::REVERSED));
        }
        let block = Block::default()
            .borders(Borders::ALL)
            .title(" Scope ")
            .title(
                Line::styled(
                    tr!(" p 專案 · H 主機 "),
                    Style::default().fg(app.theme.muted),
                )
                .right_aligned(),
            );
        f.render_widget(Paragraph::new(row).block(block), area);
        return;
    }

    let entries = app.all_project_entries();
    let (mut all_live, mut all_total) = (0usize, 0usize);
    for &(_, _, live, total) in &entries {
        all_live += live;
        all_total += total;
    }

    let spans = if app.scope_here {
        let (live, total) = entries
            .iter()
            .find(|(k, ..)| k.host == "local" && k.root == app.home_project)
            .map_or((0, 0), |&(_, _, live, total)| (live, total));
        let other_live: usize = entries
            .iter()
            .filter(|(k, ..)| k.host == "local" && k.root != app.home_project)
            .map(|&(_, _, live, _)| live)
            .sum();
        let name = crate::app::project_name(&app.home_project, &[]);
        switcher_spans(
            Span::styled(
                "● ",
                Style::default().fg(app
                    .theme
                    .project_color(crate::app::project_color_index(&app.home_project))),
            ),
            &name,
            &format_project_counts(live, total),
            (other_live > 0).then(|| tr!(" · 他案 {n} live", n = other_live)),
            inner_w,
            &app.theme,
        )
    } else {
        switcher_spans(
            Span::styled("● ", Style::default().fg(app.theme.accent)),
            &tr!("全部專案"),
            &format_project_counts(all_live, all_total),
            None,
            inner_w,
            &app.theme,
        )
    };
    let mut row = Line::from(spans);
    if app.sidebar_focus == Some(SidebarFocus::ProjectSwitcher) {
        row = row.patch_style(Style::default().add_modifier(Modifier::REVERSED));
    }

    let title = if entries.is_empty() {
        tr!(" Project ")
    } else {
        tr!(" Project ({n}) ", n = entries.len())
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .title(title)
        .title(Line::styled(" p · [▾] ", Style::default().fg(app.theme.muted)).right_aligned());
    f.render_widget(Paragraph::new(row).block(block), area);
}

/// Build the single switcher row: dot, bold name, counts, and an optional badge,
/// truncating the name first and dropping the badge when the row is too narrow.
fn switcher_spans(
    dot: Span<'static>,
    name: &str,
    counts: &str,
    badge: Option<String>,
    inner_w: usize,
    theme: &crate::theme::Theme,
) -> Vec<Span<'static>> {
    use unicode_width::UnicodeWidthStr;
    let counts = format!(" {counts}");
    let fixed = 2 + counts.width();
    let badge = badge.filter(|b| fixed + b.width() + 4 <= inner_w);
    let badge_w = badge.as_deref().map_or(0, UnicodeWidthStr::width);
    let max_name = inner_w.saturating_sub(fixed + badge_w).max(1);
    let mut spans = vec![
        dot,
        Span::styled(
            truncate_width(name, max_name),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::styled(counts, Style::default().fg(theme.muted)),
    ];
    if let Some(b) = badge {
        spans.push(Span::styled(b, Style::default().fg(theme.warn)));
    }
    spans
}

pub(crate) fn draw_sessions(f: &mut TuiFrame, area: Rect, app: &mut App) {
    let theme = app.theme.clone();
    let multi_host = app.has_multiple_hosts();
    let hide_scope_box = multi_host && app.sidebar_mode == crate::app::SidebarMode::HostTree;
    let area = if !hide_scope_box && area.height >= 7 {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Min(4)])
            .split(area);
        if let Some(&p_area) = chunks.first() {
            draw_projects(f, p_area, app);
        }
        chunks.get(1).copied().unwrap_or(area)
    } else {
        app.projects_area = Rect::default();
        area
    };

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
        app.sidebar_mode == crate::app::SidebarMode::Scope
            && app.effective_project_scope().is_none()
    } else {
        multi_project || !app.scope_here
    };
    let show_remote_host_badge = multi_host
        && app.sidebar_mode == crate::app::SidebarMode::Scope
        && app.host_filter.is_none();
    let show_project_guide = multi_host
        && (app.sidebar_mode == crate::app::SidebarMode::HostTree
            || app.effective_project_scope().is_none());
    // Borders take 2 columns.
    let inner_w = area.width.saturating_sub(2) as usize;

    // Single row per session: status + label + a few alert markers.
    // Model, branch, context, cost, etc. are shown in the transcript footer below, not repeated in the sidebar.
    // In the host-grouped sidebar the host header replaces the per-row `[host]` tag; only
    // ended sessions (listed below the shared fold header, outside their host group) keep it.
    let live_count = app.live_visible_count();
    let session_items: Vec<ListItem> = sessions
        .iter()
        .enumerate()
        .map(|(row_idx, (host_name, s))| {
            let color = match s.status {
                SessionStatus::Failed => theme.error,
                SessionStatus::WaitingApproval => theme.warn,
                SessionStatus::Busy => theme.success,
                SessionStatus::Sleeping => theme.info,
                SessionStatus::Idle => theme.label,
                _ => theme.muted,
            };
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
                let guide_color = if app.sidebar_mode == crate::app::SidebarMode::HostTree {
                    theme.project_color(crate::app::project_color_index(s.project_root()))
                } else {
                    theme.project_color(crate::app::project_color_index(
                        &app.resolve_logical_project(host_name, s.project_root()),
                    ))
                };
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
            if show_project && depth == 0 && !(multi_host && row_idx < live_count) {
                push_span(
                    &mut spans,
                    &mut used,
                    format!(
                        "{} ",
                        truncate_width(&project_name(s.project_root(), &roots), 8)
                    ),
                    Style::default()
                        .fg(theme.badge_fg(
                            theme.project_color(crate::app::project_color_index(s.project_root())),
                        ))
                        .bg(theme.project_color(crate::app::project_color_index(s.project_root()))),
                );
            }
            let glyph = if s.status == SessionStatus::Busy {
                spinner_frame()
            } else {
                s.status.glyph()
            };
            push_span(&mut spans, &mut used, glyph, Style::default().fg(color));

            // Keep only short markers that truly need attention on the right: context nearly full, background processes.
            let mut right: Vec<(String, Color)> = Vec::new();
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
        draw_grouped_sessions(f, area, app, session_items);
        return;
    }
    let mut items = session_items;

    // Fold header for ended sessions. When expanded it sits between the live and the ended
    // sessions so the ended ones render below it; when collapsed it closes the session list.
    let ended = app.ended_count();
    let fold_row = app.ended_fold_row(sessions.len());
    if ended > 0 {
        let arrow = if app.show_ended { "▾" } else { "▸" };
        items.insert(
            fold_row.min(items.len()),
            ListItem::new(Line::from(Span::styled(
                format!("{arrow} {}", tr!("已結束 ({n})", n = ended)),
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
            SidebarFocus::ProjectSwitcher
            | SidebarFocus::HostHeader(_)
            | SidebarFocus::ProjectHeader(_)
            | SidebarFocus::LogicalProjectHeader(_)
            | SidebarFocus::EndedHost(_) => {}
        }
    } else if !sessions.is_empty() {
        let selected = app.selected.min(sessions.len() - 1);
        list_state.select(Some(app.session_list_row(selected, ended > 0)));
    }

    let list = List::new(items)
        .block(sessions_block(app, ended))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED));
    f.render_stateful_widget(list, area, &mut list_state);
    app.sessions_offset = list_state.offset();
}

/// Sidebar block with the title / fold hint shared by flat and grouped session lists.
fn sessions_block(app: &App, ended: usize) -> Block<'static> {
    let theme = app.theme.clone();
    let title = if app.has_multiple_hosts() {
        if app.sidebar_mode == crate::app::SidebarMode::HostTree {
            tr!(" Hosts ")
        } else if app.effective_project_scope().is_none() {
            tr!(" Sessions · 全部 ")
        } else {
            tr!(" Sessions ")
        }
    } else if !app.scope_here {
        tr!(" Sessions · 全部 ")
    } else {
        tr!(" Sessions ")
    };
    let mut block = Block::default().borders(Borders::ALL).title(title);
    if ended > 0 {
        block = block.title_bottom(
            Line::styled(tr!(" E 摺疊 "), Style::default().fg(theme.muted)).right_aligned(),
        );
    }
    block
}

/// Header line of one host group in HostTree mode: `─ ▾ ● local (3) ──────────`.
pub(crate) fn host_header_line(app: &App, host: &str, inner_w: usize) -> Line<'static> {
    let theme = app.theme.clone();
    let folded = app.collapsed_hosts.contains(host);
    let arrow = if folded { "▸" } else { "▾" };
    let Some(data) = app.hosts.get(host) else {
        return Line::from(format!("{arrow} {host}"));
    };
    let (sym, color) = match data.status {
        crate::hosts::HostStatus::Connected => ("●", theme.success),
        crate::hosts::HostStatus::Reconnecting(_) => ("◌", theme.warn),
        crate::hosts::HostStatus::Disconnected => ("◌", theme.muted),
    };
    let host_state = app.state_for_host(host).unwrap_or(&data.state);
    let detail = if matches!(data.status, crate::hosts::HostStatus::Connected) {
        let n = host_state
            .sessions
            .values()
            .filter(|s| s.status.is_live())
            .count();
        format!("({n})")
    } else {
        tr!("(離線)")
    };
    let pending = host_state.pending_permissions.len() + host_state.pending_questions.len();
    let mut spans = vec![
        Span::styled(format!("─ {arrow} "), Style::default().fg(theme.muted)),
        Span::styled(format!("{sym} "), Style::default().fg(color)),
        Span::styled(
            host.to_string(),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {detail}"), Style::default().fg(theme.muted)),
    ];
    if pending > 0 {
        spans.push(Span::styled(
            format!(" ⏸{pending}"),
            Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
        ));
    }
    let used: usize = spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();
    if inner_w > used + 1 {
        let fill = inner_w - used - 1;
        spans.push(Span::styled(
            format!(" {}", "─".repeat(fill)),
            Style::default().fg(theme.muted),
        ));
    }
    Line::from(spans)
}

/// Header line of one per-host project group in HostTree mode: `▾ ■ ertangle (2)`.
/// Truncates the project name, never the count.
pub(crate) fn project_header_line(
    app: &App,
    key: &crate::app::ProjectKey,
    inner_w: usize,
) -> Line<'static> {
    let theme = app.theme.clone();
    let folded = app.collapsed_projects.contains(key);
    let arrow = if folded { "▸" } else { "▾" };
    let host_state = app.state_for_host(&key.host);
    let live = host_state.map_or(0, |st| {
        st.sessions
            .values()
            .filter(|s| s.status.is_live() && s.project_root() == key.root)
            .count()
    });
    let pending = host_state.map_or(0, |st| {
        let perm = st
            .pending_permissions
            .values()
            .filter(|p| {
                st.sessions
                    .get(&p.session)
                    .is_some_and(|s| s.project_root() == key.root)
            })
            .count();
        let ques = st
            .pending_questions
            .values()
            .filter(|q| {
                st.sessions
                    .get(&q.session)
                    .is_some_and(|s| s.project_root() == key.root)
            })
            .count();
        perm + ques
    });

    let name = crate::app::project_name(&key.root, &[]);
    let count_str = format!(" ({live})");
    let badge_str = (pending > 0).then(|| format!(" ⏸{pending}"));
    // "▾ ■ " = 4 columns
    let fixed_w = 4
        + UnicodeWidthStr::width(count_str.as_str())
        + badge_str.as_deref().map_or(0, UnicodeWidthStr::width);
    let avail = inner_w.saturating_sub(fixed_w).max(1);
    let shown_name = truncate_width(&name, avail);

    let mut spans = vec![
        Span::styled(format!("{arrow} "), Style::default().fg(theme.muted)),
        Span::styled(
            "■ ",
            Style::default().fg(theme.project_color(crate::app::project_color_index(&key.root))),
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

/// Per-host sub-fold line under `Ended (N)` in the multi-host HostTree sidebar.
fn ended_host_line(app: &App, host: &str) -> Line<'static> {
    let theme = app.theme.clone();
    let folded = app.collapsed_ended_hosts.contains(host);
    let arrow = if folded { "▸" } else { "▾" };
    let count = app.state_for_host(host).map_or(0, |st| {
        st.sessions.values().filter(|s| !s.status.is_live()).count()
    });
    Line::from(Span::styled(
        format!("  {arrow} {host} ({count})"),
        Style::default().fg(theme.muted),
    ))
}

/// Multi-host sidebar: sessions grouped according to `SidebarMode` (`Scope` or `HostTree`).
fn draw_grouped_sessions(
    f: &mut TuiFrame,
    area: Rect,
    app: &mut App,
    session_items: Vec<ListItem<'static>>,
) {
    let theme = app.theme.clone();
    let inner_w = area.width.saturating_sub(2) as usize;
    let ended = app.ended_count();
    let rows = app.sidebar_rows();
    let current = app.current_sidebar_row();
    let mut slots: Vec<Option<ListItem<'static>>> = session_items.into_iter().map(Some).collect();
    let mut items: Vec<ListItem> = Vec::with_capacity(rows.len());
    for row in &rows {
        let item = match row {
            crate::app::SidebarRow::Host(i) => app
                .host_name_at(*i)
                .map(|h| ListItem::new(host_header_line(app, h, inner_w))),
            crate::app::SidebarRow::Project(key) => {
                Some(ListItem::new(project_header_line(app, key, inner_w)))
            }
            crate::app::SidebarRow::LogicalProject(name) => Some(ListItem::new(
                logical_project_header_line(app, name, inner_w),
            )),
            crate::app::SidebarRow::Session(i) => slots.get_mut(*i).and_then(Option::take),
            crate::app::SidebarRow::EndedFold => {
                let arrow = if app.show_ended { "▾" } else { "▸" };
                let ended_text = tr!("已結束 ({n})", n = ended);
                let label = if app.sidebar_mode == crate::app::SidebarMode::HostTree {
                    let prefix = format!("─ {arrow} {ended_text}");
                    let used = UnicodeWidthStr::width(prefix.as_str());
                    if inner_w > used + 1 {
                        format!("{prefix} {}", "─".repeat(inner_w - used - 1))
                    } else {
                        prefix
                    }
                } else {
                    format!("{arrow} {ended_text}")
                };
                Some(ListItem::new(Line::from(Span::styled(
                    label,
                    Style::default().fg(theme.muted),
                ))))
            }
            crate::app::SidebarRow::EndedHost(i) => app
                .host_name_at(*i)
                .map(|h| ListItem::new(ended_host_line(app, h))),
        };
        items.push(item.unwrap_or_else(|| ListItem::new(Line::default())));
    }
    let mut list_state = ListState::default();
    list_state.select(current.and_then(|cur| rows.iter().position(|r| *r == cur)));
    let list = List::new(items)
        .block(sessions_block(app, ended))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED));
    f.render_stateful_widget(list, area, &mut list_state);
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
) -> (Vec<Line<'static>>, Vec<markdown::LinkTarget>) {
    let src = crate::app::visible_transcript(lines_iter, filter, active_tools);
    if raw_md {
        let lines: Vec<Line<'static>> = src
            .iter()
            .map(|l| Line::raw(crate::sanitize_display_text(l.as_ref()).into_owned()))
            .collect();
        (markdown::wrap_lines(lines, width), Vec::new())
    } else {
        let mut out: Vec<Line<'static>> = Vec::with_capacity(src.len());
        let mut links: Vec<markdown::LinkTarget> = Vec::new();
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
                    let (b_lines, b_links) = markdown::Renderer::with_theme(theme).render_and_wrap(
                        &batch,
                        width,
                        base_line_idx + out.len(),
                    );
                    out.extend(b_lines);
                    links.extend(b_links);
                    batch.clear();
                }
                out.extend(markdown::wrap_line(line, width));
            } else {
                if let Some((open, _)) = markdown::open_fence(s) {
                    fence = Some(open);
                }
                batch.push(s);
            }
        }
        if !batch.is_empty() {
            let (b_lines, b_links) = markdown::Renderer::with_theme(theme).render_and_wrap(
                &batch,
                width,
                base_line_idx + out.len(),
            );
            out.extend(b_lines);
            links.extend(b_links);
        }
        (out, links)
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
    render_transcript_slice(
        buf.iter(),
        app.raw_md,
        &app.transcript_filter(),
        active,
        width,
        0,
        &theme,
    )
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
            c.links.truncate(c.prefix_links_count);

            // Fold any newly safe prefix lines BEFORE rendering the tail so we never render the tail twice.
            if buf.len() > c.prefix_raw_len.saturating_add(32) {
                let new_safe = find_safe_boundary_from(buf, c.prefix_raw_len);
                if new_safe > c.prefix_raw_len {
                    let (mid_lines, mid_links) = render_transcript_slice(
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

            let (tail_lines, tail_links) = render_transcript_slice(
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
            c.stamp = curr_stamp;
            incremental_done = true;
        }
    }
    if !incremental_done {
        let safe_boundary = find_safe_boundary(buf);
        let (lines, links, prefix_lines_count, prefix_links_count) = if safe_boundary > 0 {
            let (mut p_lines, mut p_links) = render_transcript_slice(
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

            let (t_lines, t_links) = render_transcript_slice(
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
            (p_lines, p_links, p_len, p_links_len)
        } else {
            let (all_lines, all_links) =
                render_transcript_slice(buf.iter(), app.raw_md, &filter, active, width, 0, &theme);
            (all_lines, all_links, 0, 0)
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

pub(crate) fn draw_transcript(f: &mut TuiFrame, area: Rect, app: &mut App) {
    let theme = app.theme.clone();
    let selected = app.selected_id();
    // Reserve one column on the right for the scrollbar.
    let inner_w = area.width.saturating_sub(3).max(8) as usize;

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

    let viewport = area.height.saturating_sub(2) as usize;
    let total = app.md_cache.as_ref().map_or(0, |c| c.lines.len());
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
    let title = match selected_session.as_ref() {
        Some(s) => {
            let branch_part = current_branch
                .as_deref()
                .map(|b| format!(" @{b}"))
                .unwrap_or_default();
            format!(
                " Transcript: {}{}{} · {} · {}% · {} ",
                if multi_project_state(app) || !app.scope_here {
                    format!("[{}] ", project_name(s.project_root(), &all_roots(app)))
                } else {
                    String::new()
                },
                s.label,
                branch_part,
                if s.transport.is_empty() {
                    "-"
                } else {
                    &s.transport
                },
                pct,
                if app.raw_md { "raw" } else { "md" },
            )
        }
        None => tr!(" (尚無 session：按 n 建立，或直接輸入 prompt) "),
    };

    // Show this session's runtime parameters (model, effort, permission, context, cost) in the footer below,
    // keeping only identifying info in the left sidebar to avoid crowding.
    let footer = match selected_session.as_ref() {
        Some(s) => {
            let mut parts: Vec<String> = Vec::new();
            let mut model = s.kind.id().to_string();
            if let Some(m) = s.model.as_deref().filter(|m| !m.is_empty()) {
                model.push(':');
                model.push_str(m);
            }
            parts.push(model);
            if let Some(e) = s.effort.as_deref().filter(|e| !e.is_empty()) {
                parts.push(format!("effort {e}"));
            }
            if s.role != ertangle_core::Role::Worker || s.parent.is_some() {
                parts.push(format!("role {}", s.role.id()));
            }
            if s.permission != PermissionPolicy::Auto {
                parts.push(format!("perm {}", s.permission.id()));
            }
            if let Some(c) = s.context {
                parts.push(format!("ctx {}", c.short()));
            }
            parts.push(
                s.format_budget()
                    .unwrap_or_else(|| format!("${:.4}", s.cost.usd)),
            );
            if let Some(branch) = current_branch.as_deref() {
                parts.push(format!("@{branch}"));
            }
            let text = format!(" {} ", parts.join(" · "));
            let mut spans = vec![Span::styled(
                truncate(&text, inner_w.max(8)),
                Style::default().fg(theme.muted),
            )];
            if !s.bg_procs.is_empty() {
                let count = s.bg_procs.len();
                let name = s.bg_procs.first().map_or("", |p| p.name.as_str());
                let bg_label = if count > 1 {
                    format!(" · bg:{count} ({name}…)")
                } else {
                    format!(" · bg:{count} ({name})")
                };
                let bg_color = if s.status == SessionStatus::Idle {
                    theme.warn
                } else {
                    theme.muted
                };
                spans.push(Span::styled(bg_label, Style::default().fg(bg_color)));
            }
            Line::from(spans)
        }
        None => Line::default(),
    };

    let selection = app.selection;
    let mut visible: Vec<Line> = Vec::new();
    if let Some(c) = &app.md_cache {
        for (idx, line) in c.lines.iter().enumerate().skip(off).take(content_viewport) {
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

    let para = Paragraph::new(visible).block(
        Block::default()
            .borders(Borders::ALL)
            .title(title)
            .title_bottom(footer),
    );
    f.render_widget(para, area);
    app.transcript_offset = off;

    if total > content_viewport {
        let mut sb_state = ScrollbarState::new(max_off).position(off);
        let sb_area = Rect {
            x: area.x + area.width.saturating_sub(1),
            y: area.y + 1,
            width: 1,
            height: area.height.saturating_sub(2),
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

pub(crate) fn diff_line_style(l: &str, theme: &crate::theme::Theme) -> Style {
    if l.starts_with("▸ ")
        || l.starts_with("+++")
        || l.starts_with("---")
        || l.starts_with("diff ")
        || l.starts_with("index ")
    {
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
                    Span::styled(format!("{g_old} "), Style::default().fg(theme.diff_del)),
                    Span::styled(format!("{g_new} "), Style::default().fg(theme.diff_add)),
                    Span::styled("│ ", Style::default().fg(theme.muted)),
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
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(title))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("▸ ");
    f.render_stateful_widget(list, area, &mut list_state);

    let viewport = area.height.saturating_sub(2) as usize;
    let total = app.diff_lines.len();
    if total > viewport {
        let max_off = total - viewport;
        let pos = app.diff_cursor.saturating_sub(viewport / 2).min(max_off);
        let mut sb_state = ScrollbarState::new(max_off).position(pos);
        let sb_area = Rect {
            x: area.x + area.width.saturating_sub(1),
            y: area.y + 1,
            width: 1,
            height: area.height.saturating_sub(2),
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
    let para = Paragraph::new(lines)
        .block(Block::default().borders(Borders::ALL).title(" Worktrees "))
        .wrap(Wrap { trim: false });
    f.render_widget(para, area);
}

pub(crate) fn draw_bus(f: &mut TuiFrame, area: Rect, app: &App) {
    let theme = app.theme.clone();
    let inner_w = area.width.saturating_sub(2) as usize;
    let inner_h = area.height.saturating_sub(2) as usize;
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
            Span::raw(truncate_width(
                &tr!("{title}：{detail}", title = p.title, detail = p.detail),
                p_budget,
            )),
        ]));
    }
    if !app.state.pending_permissions.is_empty() {
        lines.push(Line::styled(
            truncate_width(&tr!("  [a] 允許  [A] 一律允許  [d] 拒絕"), inner_w),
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
    let para = Paragraph::new(lines)
        .block(Block::default().borders(Borders::ALL).title(title))
        .wrap(Wrap { trim: false });
    f.render_widget(para, area);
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

pub(crate) fn draw_input(f: &mut TuiFrame, area: Rect, app: &mut App) {
    let theme = app.theme.clone();
    app.input_area = area;
    let nudging = app.mode == Mode::Normal && app.input_nudging();
    let keys = app.input_key_hint();
    let title = match app.mode {
        Mode::Normal if nudging => tr!(" 請先按 {keys} 才能輸入 ", keys = keys),
        Mode::Normal => tr!(" 輸入 (i 輸入 · ? 說明) "),
        Mode::Help => tr!(" 說明 "),
        Mode::Settings => tr!(" 設定 "),
        Mode::Qr => tr!(" QR Code "),
        Mode::Quota => tr!(" 額度 "),
        Mode::Ps => tr!(" 處理程序 "),
        Mode::Remotes => tr!(" 遠端主機 "),
        Mode::PairCode => crate::xhost::prompt_title(app),
        Mode::Prompt => match app
            .selected_id()
            .and_then(|id| app.state.queues.get(&id).map(Vec::len))
            .unwrap_or(0)
        {
            0 => tr!(" prompt (@ 附檔 · Enter 送出 · Alt-Enter 排隊) "),
            n => tr!(" prompt (排隊 {n} 則 · Alt-Enter 再排) ", n = n),
        },
        Mode::Spawn => spawn_title(app, usize::from(area.width.saturating_sub(2))),
        Mode::Menu => tr!(" 選單 "),
        Mode::Pick => tr!(" 選擇 (Enter 確認 · Esc 取消) "),
        Mode::Message => tr!(" message → 選取的 session "),
        Mode::Review => tr!(" review 註解 → 選取的 session "),
        Mode::Command => tr!(" 命令 (Tab 自動完成) "),
        Mode::Jump => tr!(" 跳轉 session "),
        Mode::Search => tr!(" 搜尋 (Enter／↓ 下一個 · ↑ 上一個 · Esc 離開) "),
    };
    let style = if nudging {
        Style::default().fg(theme.warn)
    } else if app.mode == Mode::Normal {
        Style::default()
    } else {
        Style::default().fg(theme.accent)
    };

    // Soft-wrap layout; when exceeding MAX_ROWS, show only the window around the cursor.
    let inner_w = area.width.saturating_sub(2) as usize;
    let rows = crate::inputbox::rows(&app.input, inner_w);
    let (cur_row, cursor_col) = crate::inputbox::cursor_pos(&app.input, &rows, app.input_cursor);
    let visible_rows = (area.height.saturating_sub(2) as usize).max(1);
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

    // In `Normal` mode when there is no typing cursor, show a one-line hint so the user doesn't think the app is unresponsive.
    if app.input.is_empty() && app.mode == Mode::Normal {
        let (hint, color) = if nudging {
            (tr!("請先按 {keys} 才能輸入文字", keys = keys), theme.warn)
        } else {
            (
                tr!("按 {keys} 開始輸入，? 看說明", keys = keys),
                theme.muted,
            )
        };
        visible = vec![Line::styled(hint, Style::default().fg(color))];
    }

    let border = if nudging {
        Style::default().fg(theme.warn)
    } else {
        Style::default()
    };
    let para = Paragraph::new(visible).style(style).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(border)
            .title(title),
    );
    f.render_widget(para, area);

    // Place the terminal cursor inside the input box so IME preedit anchors here.
    // `Normal` mode has no cursor; pair with hint text so the user knows to press i or Enter first.
    if app.mode != Mode::Normal && area.width > 2 && area.height > 2 {
        let x = area
            .x
            .saturating_add(1)
            .saturating_add(cursor_col as u16)
            .min(area.x + area.width.saturating_sub(2));
        let y = area.y + 1 + (cur_row - first) as u16;
        f.set_cursor_position((x, y));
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
    let text = Line::from(vec![
        Span::styled(
            format!(
                " {} ",
                crate::search::status_text(app)
                    .as_deref()
                    .unwrap_or(&app.status)
            ),
            Style::default()
                .fg(theme.badge_fg(theme.muted))
                .bg(theme.muted),
        ),
        Span::raw(hints),
    ]);
    f.render_widget(Paragraph::new(text), area);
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

fn multi_project_state(app: &App) -> bool {
    app.project_count() > 1
}
