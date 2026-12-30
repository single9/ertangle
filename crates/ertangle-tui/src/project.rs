//! Right-column "Project" panel and center "Grid" multi-session view.

use super::*;
use ertangle_core::{Role, Session, SessionStatus, TaskStatus};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use tr::tr;

/// Maximum number of sessions shown per Grid page.
pub(crate) const GRID_PAGE: usize = 4;

/// Session ids within the current project scope (per `scope_here`), in the same order as the left list.
fn scoped_ids(app: &App) -> Vec<SessionId> {
    app.visible_sessions()
        .into_iter()
        .filter(|(h, _)| *h == app.active_host)
        .map(|(_, id)| id)
        .filter(|id| app.state.sessions.contains_key(id))
        .collect()
}

fn fmt_elapsed(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m{:02}s", secs / 60, secs % 60)
    }
}

fn dim(theme: &crate::theme::Theme) -> Style {
    Style::default().fg(theme.muted)
}

fn section(title: String, theme: &crate::theme::Theme) -> Line<'static> {
    Line::styled(
        title,
        Style::default()
            .fg(theme.title)
            .add_modifier(Modifier::BOLD),
    )
}

/// Colour of a session's status; one stopped at its limit needs attention.
pub(crate) fn session_color(s: &ertangle_core::Session, theme: &crate::theme::Theme) -> Color {
    if s.is_stopped_at_limit() {
        return theme.warn;
    }
    match s.status {
        SessionStatus::Failed => theme.error,
        SessionStatus::Busy => theme.success,
        SessionStatus::Sleeping => theme.info,
        SessionStatus::Idle => theme.label,
        SessionStatus::WaitingApproval => theme.warn,
        _ => theme.muted,
    }
}

/// Build Project panel content. `now_ms` is passed in by the caller for testability.
pub(crate) fn project_panel_lines(app: &App, now_ms: u64) -> Vec<Line<'static>> {
    let ids = scoped_ids(app);
    let in_scope: HashSet<&str> = ids.iter().map(|s| s.as_str()).collect();
    let mut lines: Vec<Line<'static>> = Vec::new();

    // Active tasks (doing / blocked / review) held by each session.
    let mut held: HashMap<&str, Vec<&ertangle_core::Task>> = HashMap::new();
    for t in app.state.tasks.values() {
        if !matches!(
            t.status,
            TaskStatus::Doing | TaskStatus::Blocked | TaskStatus::Review
        ) {
            continue;
        }
        if let Some(a) = t.assignee.as_deref().filter(|a| in_scope.contains(a)) {
            held.entry(a).or_default().push(t);
        }
    }
    for v in held.values_mut() {
        v.sort_by_key(|t| std::cmp::Reverse(t.updated_ms));
    }

    // Collaboration: sessions with parent/child relationships or active tasks, arranged as a tree by parent.
    // Includes workers on other hosts, listed under the parent that spawned them.
    let tree = app.collab_rows();
    let sessions: HashMap<&str, &Cow<'_, Session>> =
        tree.iter().map(|(s, _)| (s.id.as_str(), s)).collect();
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut has_parent: HashSet<&str> = HashSet::new();
    for (s, parent) in &tree {
        if let Some(p) = parent.as_deref().filter(|p| sessions.contains_key(p)) {
            children.entry(p).or_default().push(s.id.as_str());
            has_parent.insert(s.id.as_str());
        }
    }
    let participates =
        |id: &str| has_parent.contains(id) || children.contains_key(id) || held.contains_key(id);
    let mut collab: Vec<Line<'static>> = Vec::new();
    // `lead` is drawn before the row itself, `below` before the rows under it.
    fn walk(
        app: &App,
        sessions: &HashMap<&str, &Cow<'_, Session>>,
        id: &str,
        (lead, below): (&str, &str),
        children: &HashMap<&str, Vec<&str>>,
        held: &HashMap<&str, Vec<&ertangle_core::Task>>,
        out: &mut Vec<Line<'static>>,
    ) {
        let Some(s) = sessions.get(id) else {
            return;
        };
        let is_child = !lead.is_empty();
        let mut spans = vec![
            Span::styled(lead.to_string(), dim(&app.theme)),
            Span::styled(
                format!("{} ", s.glyph()),
                Style::default().fg(session_color(s, &app.theme)),
            ),
            Span::raw(truncate(s.display_name(), 22)),
        ];
        if s.role != Role::Worker || is_child {
            spans.push(Span::styled(
                format!(" [{}]", s.role.id()),
                Style::default().fg(app.theme.accent_secondary),
            ));
        }
        if let Some(note) = crate::quota_note::session_note(app, s) {
            spans.push(Span::styled(
                format!(" · {}", truncate(&note, 24)),
                dim(&app.theme),
            ));
        }
        out.push(Line::from(spans));
        let kids = children.get(id).map_or(&[][..], Vec::as_slice);
        let stroke = if kids.is_empty() { "  " } else { "│ " };
        for t in held.get(id).into_iter().flatten() {
            out.push(Line::from(vec![
                Span::styled(format!("{below}{stroke}"), dim(&app.theme)),
                Span::styled(
                    format!("● {}: ", t.status.id()),
                    Style::default().fg(crate::tasks::status_color(t.status, &app.theme)),
                ),
                Span::raw(truncate(&t.title, 28)),
            ]));
        }
        for (i, c) in kids.iter().enumerate() {
            let (branch, line) = if i.saturating_add(1) < kids.len() {
                ("├─", "│ ")
            } else {
                ("└─", "  ")
            };
            let (lead, below) = (format!("{below}{branch}"), format!("{below}{line}"));
            walk(app, sessions, c, (&lead, &below), children, held, out);
        }
    }
    for (s, _) in &tree {
        let id = s.id.as_str();
        if !has_parent.contains(id) && participates(id) {
            walk(app, &sessions, id, ("", ""), &children, &held, &mut collab);
        }
    }
    if !collab.is_empty() {
        lines.push(section(tr!("協作"), &app.theme));
        lines.extend(collab);
    }

    // Running: active tools / subagents and background child processes.
    let mut running: Vec<Line<'static>> = Vec::new();
    for id in &ids {
        let Some(s) = app.state.sessions.get(id) else {
            continue;
        };
        for t in &s.active_tools {
            let tag = if t.is_subagent { "sub" } else { "run" };
            let secs = now_ms.saturating_sub(t.started_ms) / 1000;
            let mut spans = vec![
                Span::styled(
                    format!("{tag}:{} ", truncate(&t.name, 14)),
                    Style::default().fg(if t.is_subagent {
                        app.theme.accent_secondary
                    } else {
                        app.theme.accent
                    }),
                ),
                Span::raw(truncate(s.display_name(), 12)),
            ];
            if !t.summary.is_empty() {
                spans.push(Span::styled(
                    format!(" {}", truncate(&t.summary, 24)),
                    dim(&app.theme),
                ));
            }
            spans.push(Span::styled(
                format!(" {}", fmt_elapsed(secs)),
                dim(&app.theme),
            ));
            running.push(Line::from(spans));
        }
        let idle = s.status == SessionStatus::Idle;
        for p in &s.bg_procs {
            running.push(Line::from(vec![
                Span::styled(
                    format!("bg:{} ", p.pid),
                    Style::default().fg(if idle {
                        app.theme.warn
                    } else {
                        app.theme.label
                    }),
                ),
                Span::raw(truncate(&p.name, 14)),
                Span::styled(
                    format!(" {}", truncate(s.display_name(), 12)),
                    dim(&app.theme),
                ),
            ]));
        }
    }
    if !running.is_empty() {
        if !lines.is_empty() {
            lines.push(Line::raw(""));
        }
        lines.push(section(tr!("執行中"), &app.theme));
        lines.extend(running);
    }

    // Latest one or two Bus messages.
    let msgs = app.visible_messages();
    if !msgs.is_empty() {
        if !lines.is_empty() {
            lines.push(Line::raw(""));
        }
        lines.push(section(tr!("最新訊息"), &app.theme));
        let name = |sid: &str| {
            app.state
                .sessions
                .get(sid)
                .map(|s| truncate(s.display_name(), 12))
                .unwrap_or_else(|| short(sid))
        };
        for m in msgs.iter().skip(msgs.len().saturating_sub(2)) {
            let to = match &m.to {
                Target::Direct(s) => format!("@{}", name(s)),
                Target::Channel(c) => format!("#{c}"),
                Target::Broadcast => "*".into(),
            };
            let mut spans = Vec::with_capacity(3);
            if let Some(badge) = app.bus_project_badge(m) {
                spans.push(Span::styled(badge, Style::default().fg(app.theme.accent)));
            }
            spans.push(Span::styled(
                format!("{}→{} ", name(&m.from), to),
                Style::default().fg(app.theme.accent_secondary),
            ));
            spans.push(Span::raw(truncate(&m.body, 40)));
            lines.push(Line::from(spans));
        }
    }
    if lines.is_empty() {
        lines.push(Line::styled(
            tr!("目前沒有協作或執行中的項目。"),
            dim(&app.theme),
        ));
    }
    lines
}

pub(crate) fn draw_project(f: &mut TuiFrame, area: Rect, app: &App) {
    let lines = project_panel_lines(app, ertangle_core::now_millis());
    let title = if app.scope_here {
        format!(" Project · {} ", project_name(&app.home_project, &[]))
    } else {
        tr!(" Project · 全部專案 ")
    };
    let block = crate::draw::panel_block(&app.theme, false).title(Line::styled(
        title,
        crate::draw::panel_title_style(&app.theme, false),
    ));
    let para = Paragraph::new(lines)
        .block(block)
        .wrap(Wrap { trim: false });
    f.render_widget(para, area);
}

/// Page containing the selected item: returns `(start_index, page_count, total_pages)`.
pub(crate) fn grid_page(selected: usize, total: usize) -> (usize, usize, usize) {
    if total == 0 {
        return (0, 0, 1);
    }
    let selected = selected.min(total - 1);
    let start = selected / GRID_PAGE * GRID_PAGE;
    (
        start,
        (total - start).min(GRID_PAGE),
        total.div_ceil(GRID_PAGE),
    )
}

/// Split area into grid cells by pane count and width: 1 -> full; 2 -> side-by-side if wide, stacked if narrow; 3 -> 2 top + 1 bottom; 4 -> 2x2.
pub(crate) fn grid_rects(area: Rect, n: usize) -> Vec<Rect> {
    let split = |a: Rect, dir: Direction, k: u32| -> Vec<Rect> {
        Layout::default()
            .direction(dir)
            .constraints(vec![Constraint::Ratio(1, k); k as usize])
            .split(a)
            .to_vec()
    };
    match n {
        0 => Vec::new(),
        1 => vec![area],
        2 => {
            let dir = if area.width >= 100 {
                Direction::Horizontal
            } else {
                Direction::Vertical
            };
            split(area, dir, 2)
        }
        _ => {
            let rows = split(area, Direction::Vertical, 2);
            let first_row = rows.first().copied().unwrap_or(area);
            let mut out = split(first_row, Direction::Horizontal, 2);
            if n == 3 {
                if let Some(&second_row) = rows.get(1) {
                    out.push(second_row);
                }
            } else if let Some(&second_row) = rows.get(1) {
                out.extend(split(second_row, Direction::Horizontal, 2));
            }
            out
        }
    }
}

/// Returns cached transcript lines for a Grid pane, rebuilding only when the
/// session transcript, active tool count, or render settings change.
fn grid_cell_lines(app: &mut App, id: &SessionId, inner_w: usize) -> Vec<Line<'static>> {
    let stamp = crate::draw::transcript_stamp(app, id);
    let active_tools_len = app
        .state
        .sessions
        .get(id)
        .map_or(0, |s| s.active_tools.len());
    let day = crate::draw::prompt_time_day(app);
    let is_cached = app.grid_cache.get(id).is_some_and(|c| {
        c.stamp == stamp
            && c.width == inner_w
            && c.raw == app.raw_md
            && c.filter == app.transcript_filter()
            && c.active_tools_len == active_tools_len
            && c.day == day
    });
    if !is_cached {
        let (lines, _, row_meta) = build_transcript_lines(app, id, inner_w);
        app.grid_cache.insert(
            id.clone(),
            crate::app::GridCellCache {
                stamp,
                width: inner_w,
                raw: app.raw_md,
                filter: app.transcript_filter(),
                active_tools_len,
                day,
                lines,
                row_meta,
            },
        );
    }
    app.grid_cache.get(id).map_or_else(Vec::new, |c| {
        let meta = |i| c.row_meta.get(i);
        c.lines
            .iter()
            .enumerate()
            .map(|(i, line)| {
                crate::draw::paint_prompt_time(app, Some(id), line.clone(), meta(i), inner_w)
            })
            .collect()
    })
}

fn has_pending_question(app: &App, id: &SessionId) -> bool {
    app.state
        .pending_questions
        .values()
        .any(|q| &q.session == id)
}

/// Texts of a Grid pane's title row, most important first.
struct GridTitle {
    /// Slot number, status glyph, label and waiting mark.
    name: String,
    /// What the session is doing: running tool, current task or status note.
    activity: String,
    /// Context usage and page number, right-aligned so a long activity cannot push them out.
    right: String,
}

/// Collects the compact monitoring title of a Grid pane.
fn grid_cell_title(
    app: &App,
    s: &Session,
    slot: usize,
    page_info: Option<(usize, usize)>,
) -> GridTitle {
    let mut name = format!("[{}] {} {}", slot + 1, s.glyph(), s.display_name());
    if has_pending_question(app, &s.id) {
        name.push_str(" [?]");
    } else if s.status == SessionStatus::WaitingApproval {
        name.push_str(" [!]");
    }
    let doing = || {
        app.state
            .tasks
            .values()
            .find(|t| t.assignee.as_deref() == Some(s.id.as_str()) && t.status == TaskStatus::Doing)
    };
    let activity = if let Some(t) = s.active_tools.last() {
        let kind = if t.is_subagent { "sub" } else { "run" };
        format!(" · {kind}:{}", t.name)
    } else if let Some(task) = doing() {
        format!(" · {}", task.title)
    } else if let Some(note) = crate::quota_note::session_note(app, s) {
        format!(" · {note}")
    } else {
        String::new()
    };
    let percent = s.context.as_ref().and_then(|ctx| {
        let window = ctx.window.filter(|&w| w > 0)?;
        let pct = (ctx.used.saturating_mul(100) / window).min(100);
        Some(format!("{pct}%"))
    });
    let page = page_info.map(|(cur, total)| format!("{cur}/{total}"));
    let right: Vec<String> = percent.into_iter().chain(page).collect();
    GridTitle {
        name,
        activity: activity.replace('\n', " "),
        right: right.join(" · "),
    }
}

/// Title row of a Grid pane, exactly `width` columns: a tinted bar with an accent mark when
/// selected, otherwise the title followed by a rule that divides it from the pane above.
fn grid_title_line(
    title: &GridTitle,
    name_style: Style,
    selected: bool,
    width: usize,
    theme: &crate::theme::Theme,
) -> Line<'static> {
    let right_w = match title.right.width() {
        0 => 0,
        w => w.saturating_add(2),
    };
    // Mark (1) before the name, one column between the title and the fill.
    let room = width.saturating_sub(right_w).saturating_sub(2);
    let name = truncate_width(&title.name, room);
    let activity_room = room.saturating_sub(name.width());
    // Too little room to say anything useful: leave the activity out.
    let activity = if activity_room >= 8 {
        truncate_width(&title.activity, activity_room)
    } else {
        String::new()
    };
    let fill = room
        .saturating_sub(name.width())
        .saturating_sub(activity.width());
    let (mark, rule) = if selected { ("▌", " ") } else { (" ", "─") };
    let muted = Style::default().fg(theme.muted);
    let mut spans = vec![
        Span::styled(mark, Style::default().fg(theme.accent)),
        Span::styled(name, name_style),
        Span::styled(activity, muted),
        Span::raw(" "),
        Span::styled(rule.repeat(fill), Style::default().fg(theme.border)),
    ];
    if right_w > 0 {
        spans.push(Span::styled(format!(" {} ", title.right), muted));
    }
    let line = Line::from(spans);
    if selected {
        line.patch_style(theme.selection())
    } else {
        line
    }
}

/// Selects the `slot`-th (0-based) visible pane on the current Grid page.
pub(crate) fn select_grid_slot(app: &mut App, slot: usize) -> bool {
    let ids = scoped_ids(app);
    let sel_id = app.selected_id();
    let sel = ids
        .iter()
        .position(|i| Some(i) == sel_id.as_ref())
        .unwrap_or(0);
    let (start, n, _) = grid_page(sel, ids.len());
    if slot >= n {
        return false;
    }
    let Some(target_id) = ids.get(start + slot).cloned() else {
        return false;
    };
    select_session_by_id(app, &target_id)
}

/// Selects a session in `app.session_ids()` by ID.
pub(crate) fn select_session_by_id(app: &mut App, id: &SessionId) -> bool {
    let Some(idx) = app.session_ids().iter().position(|s| s == id) else {
        return false;
    };
    app.selected = idx;
    app.sidebar_focus = None;
    app.selection = None;
    app.sync_active_host_from_selection();
    true
}

pub(crate) fn draw_grid(f: &mut TuiFrame, area: Rect, app: &mut App) {
    let ids = scoped_ids(app);
    app.transcript_area = Rect::default();
    app.grid_areas.clear();
    if ids.is_empty() {
        app.grid_cache.clear();
        f.render_widget(
            Paragraph::new(tr!("尚無 session。按 n 建立，或按 i 直接輸入 prompt。")).block(
                crate::draw::panel_block(&app.theme, false).title(Line::styled(
                    " Grid ",
                    crate::draw::panel_title_style(&app.theme, true),
                )),
            ),
            area,
        );
        return;
    }
    let sel_id = app.selected_id();
    let sel = ids
        .iter()
        .position(|i| Some(i) == sel_id.as_ref())
        .unwrap_or(0);
    let (start, n, pages) = grid_page(sel, ids.len());
    let visible_ids: Vec<SessionId> = ids.get(start..start + n).unwrap_or(&[]).to_vec();
    app.grid_cache.retain(|k, _| visible_ids.contains(k));
    let rects = grid_rects(area, n);
    for (k, rect) in rects.iter().enumerate() {
        let Some(id) = visible_ids.get(k).cloned() else {
            continue;
        };
        let Some(s) = app.state.sessions.get(&id).cloned() else {
            continue;
        };
        // Cells left of another get the dividing line on their right edge.
        let separator = rect.right() < area.right();
        let block = crate::draw::panel_block(&app.theme, separator);
        let inner = block.inner(*rect);
        // The title takes the first row.
        let body = Rect {
            y: inner.y.saturating_add(1),
            height: inner.height.saturating_sub(1),
            ..inner
        };
        let hit = Rect {
            width: rect.width.saturating_sub(u16::from(separator)),
            ..*rect
        };
        app.grid_areas.push((hit, id.clone()));
        let selected = start + k == sel;
        let inner_w = usize::from(body.width).max(8);
        let mut all = grid_cell_lines(app, &id, inner_w);
        all.extend(crate::draw::queued_prompt_lines(app, &id, inner_w));
        if all.is_empty() {
            all.push(Line::styled(
                tr!("(尚無輸出)"),
                Style::default().fg(app.theme.muted),
            ));
        }
        let h = usize::from(body.height);
        let tail_slice = all.get(all.len().saturating_sub(h)..).unwrap_or(&[]);
        let tail: Vec<Line<'static>> = tail_slice.to_vec();
        let page_info = (k == 0 && pages > 1).then_some((start / GRID_PAGE + 1, pages));
        let title = grid_cell_title(app, &s, k, page_info);
        let has_question = has_pending_question(app, &id);
        // The title carries what the box colour used to: selection, waiting, status.
        let title_style = if selected {
            crate::draw::panel_title_style(&app.theme, true)
        } else if has_question || s.status == SessionStatus::WaitingApproval {
            Style::default()
                .fg(app.theme.warn)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(session_color(&s, &app.theme))
        };
        f.render_widget(block, *rect);
        let title_area = Rect {
            height: hit.height.min(1),
            ..hit
        };
        let width = usize::from(title_area.width);
        let line = grid_title_line(&title, title_style, selected, width, &app.theme);
        f.render_widget(Paragraph::new(line), title_area);
        f.render_widget(Paragraph::new(tail), body);
    }
}

/// Toggle between Grid and single-session transcript view.
pub(crate) fn toggle_grid(app: &mut App) {
    app.selection = None;
    app.view = if app.view == CenterView::Grid {
        CenterView::Transcript
    } else {
        CenterView::Grid
    };
}
