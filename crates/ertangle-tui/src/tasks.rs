//! Tasks view (T18): status-grouped task list, selected task details, and cursor/jump/status update.

use crate::hosts::HostRouter;
use anyhow::Result;
use ertangle_core::{Task, TaskId, TaskStatus};
use ertangle_protocol::Request;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use ratatui::Frame as TuiFrame;
use tr::tr;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{short, App, CenterView};

/// Columns of a task row besides its title and assignee: mark, id, gap, age and room for one
/// dependency.
const TASK_FIXED_W: usize = 23;
/// The assignee column is as wide as its longest name, up to this.
const TASK_ASSIGNEE_MAX_W: usize = 14;

/// Display order of groups: in-progress first, completed last.
const GROUPS: [TaskStatus; 5] = [
    TaskStatus::Doing,
    TaskStatus::Review,
    TaskStatus::Todo,
    TaskStatus::Blocked,
    TaskStatus::Done,
];

pub(crate) fn status_color(s: TaskStatus, theme: &crate::theme::Theme) -> Color {
    match s {
        TaskStatus::Done => theme.success,
        TaskStatus::Doing | TaskStatus::Review => theme.info,
        TaskStatus::Blocked => theme.error,
        TaskStatus::Todo => theme.label,
    }
}

/// Whether a task belongs to the current project scope.
/// Prefers explicit `project_root`; for legacy tasks without `project_root`,
/// infers from live `assignee` / `created_by` sessions and only falls back to
/// visible when both are `None` (so tasks from archived sessions of other projects do not leak).
/// Shared by the Tasks view, the `Bus / Tasks` pane, the header count and Flow.
pub(crate) fn in_scope(app: &App, t: &Task) -> bool {
    if !app.scope_here {
        return true;
    }
    if let Some(pr) = t.project_root.as_deref() {
        return app.root_in_scope(pr);
    }
    let mut found_session = false;
    for id in [&t.assignee, &t.created_by].into_iter().flatten() {
        if let Some(s) = app.state.sessions.get(id) {
            found_session = true;
            if app.root_in_scope(s.project_root()) {
                return true;
            }
        }
    }
    if found_session {
        return false;
    }
    t.assignee.is_none() && t.created_by.is_none()
}

fn sorted_task_ids(app: &App, mut pred: impl FnMut(&Task) -> bool) -> Vec<TaskId> {
    let mut v: Vec<&Task> = app
        .state
        .tasks
        .values()
        .filter(|t| in_scope(app, t) && pred(t))
        .collect();
    v.sort_by_key(|t| {
        let group = GROUPS.iter().position(|g| *g == t.status).unwrap_or(0);
        (group, std::cmp::Reverse(t.updated_ms))
    });
    v.into_iter().map(|t| t.id.clone()).collect()
}

/// Task ids in the Tasks view in screen order: grouped by status, most recently updated first within each group.
pub(crate) fn visible_task_ids(app: &App) -> Vec<TaskId> {
    sorted_task_ids(app, |_| true)
}

/// Task ids for the compact `Bus / Tasks` pane: only active or attention-needed tasks.
pub(crate) fn active_bus_task_ids(app: &App) -> Vec<TaskId> {
    sorted_task_ids(app, |t| {
        matches!(
            t.status,
            TaskStatus::Doing | TaskStatus::Review | TaskStatus::Blocked
        )
    })
}

/// Task count in the title bar: only counts unfinished in-scope tasks.
pub(crate) fn open_task_count(app: &App) -> usize {
    app.state
        .tasks
        .values()
        .filter(|t| in_scope(app, t) && t.status != TaskStatus::Done)
        .count()
}

pub(crate) fn selected_task(app: &App) -> Option<TaskId> {
    let ids = visible_task_ids(app);
    ids.get(app.task_cursor.min(ids.len().saturating_sub(1)))
        .cloned()
}

/// Move task cursor (shared by keyboard and mouse wheel).
pub(crate) fn move_task_cursor(app: &mut App, delta: i32) {
    let n = visible_task_ids(app).len();
    if n == 0 {
        app.task_cursor = 0;
        return;
    }
    let cur = app.task_cursor.min(n - 1);
    app.task_cursor = if delta < 0 {
        cur.saturating_sub(delta.unsigned_abs() as usize)
    } else {
        (cur + delta as usize).min(n - 1)
    };
}

/// `Enter`: select the task assignee's session and switch back to transcript.
pub(crate) fn jump_to_assignee(app: &mut App) {
    let Some(task) = selected_task(app).and_then(|id| app.state.tasks.get(&id)) else {
        app.status = tr!("沒有選取的任務");
        return;
    };
    let Some(assignee) = task.assignee.clone() else {
        app.status = tr!("這個任務還沒有負責人");
        return;
    };
    if !app.state.sessions.contains_key(&assignee) {
        app.status = tr!("負責人的 session ({id})已不存在", id = short(&assignee));
        return;
    }
    // If the assignee is in another project, switch to showing all projects first so it can be selected.
    if !app.session_ids().contains(&assignee) {
        app.scope_here = false;
    }
    if let Some(idx) = app.session_ids().iter().position(|s| *s == assignee) {
        app.selected = idx;
        app.view = CenterView::Transcript;
        app.selection = None;
        app.md_cache = None;
        app.transcript_scroll = None;
        app.status = tr!(
            "已跳到負責人 {label}",
            label = session_label(app, &assignee)
        );
    }
}

/// `:task-status <status>`: update the selected task in the Tasks view.
pub(crate) fn set_selected_status(app: &mut App, writer: &mut HostRouter, arg: &str) -> Result<()> {
    if app.view != CenterView::Tasks {
        app.status = tr!("task-status 作用在任務視圖選取的任務：先用 :tasks 或 Tab 切過去");
        return Ok(());
    }
    let Some(status) = TaskStatus::parse(arg) else {
        app.status = tr!("用法：task-status <todo|doing|blocked|review|done>");
        return Ok(());
    };
    let Some(id) = selected_task(app) else {
        app.status = tr!("沒有選取的任務");
        return Ok(());
    };
    crate::send(
        writer,
        &Request::TaskUpdate {
            id: id.clone(),
            status: Some(status),
            assignee: None,
            detail: None,
            amend: None,
            ack_amendments: Vec::new(),
            actor: None,
        },
    )?;
    app.status = tr!(
        "任務 {id} → {status}",
        id = short(&id),
        status = status.id()
    );
    Ok(())
}

/// `x` / `:task-delete`: delete the selected task in the Tasks view.
pub(crate) fn delete_selected_task(app: &mut App, writer: &mut HostRouter) -> Result<()> {
    if app.view != CenterView::Tasks {
        app.status = tr!("task-delete 作用在任務視圖選取的任務：先用 :tasks 或 Tab 切過去");
        return Ok(());
    }
    let Some(id) = selected_task(app) else {
        app.status = tr!("沒有選取的任務");
        return Ok(());
    };
    crate::send(writer, &Request::TaskDelete { id: id.clone() })?;
    app.status = tr!("已刪除任務 {id}", id = short(&id));
    Ok(())
}

fn session_label(app: &App, id: &str) -> String {
    app.state
        .sessions
        .get(id)
        .map_or_else(|| short(id), |s| s.label.clone())
}

/// Compact relative-time formatting.
pub(crate) fn fmt_age(now_ms: u64, then_ms: u64) -> String {
    let secs = now_ms.saturating_sub(then_ms) / 1000;
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

/// Truncate by display width and pad with spaces to exactly `w` columns (wide CJK chars count as 2 columns).
fn fit(s: &str, w: usize) -> String {
    let s = s.replace('\n', " ");
    let mut out = String::new();
    let mut used = 0;
    if UnicodeWidthStr::width(s.as_str()) <= w {
        used = UnicodeWidthStr::width(s.as_str());
        out = s;
    } else {
        for ch in s.chars() {
            let cw = ch.width().unwrap_or(0);
            if used + cw + 1 > w {
                break;
            }
            out.push(ch);
            used += cw;
        }
        out.push('…');
        used += 1;
    }
    out.push_str(&" ".repeat(w.saturating_sub(used)));
    out
}

/// Condition of a deferred spawn, with the time left until the blocking window resets.
fn spawn_wait(app: &App, spawn: &ertangle_core::PendingSpawn, now_ms: u64) -> String {
    let mut text = format!(
        "{} ≤{:.0}%",
        spawn.when.agent.id(),
        spawn.when.max_used_percent
    );
    if let Some(reset) = spawn.resets_at_ms(&app.state.quotas, now_ms) {
        text.push_str(&tr!(
            " ({left} 後重置)",
            left = ertangle_core::format_remaining(reset.saturating_sub(now_ms))
        ));
    }
    text
}

/// Dependency list: unfinished dependencies are highlighted, finished ones dimmed.
fn dep_spans(app: &App, t: &Task) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (i, id) in t.depends_on.iter().enumerate() {
        let done = app
            .state
            .tasks
            .get(id)
            .is_none_or(|d| d.status == TaskStatus::Done);
        let style = if done {
            Style::default().fg(app.theme.muted)
        } else {
            Style::default()
                .fg(app.theme.warn)
                .add_modifier(Modifier::BOLD)
        };
        spans.push(Span::styled(
            format!("{}{}", if i == 0 { " ⧗" } else { "," }, short(id)),
            style,
        ));
    }
    spans
}

pub(crate) fn draw_tasks(f: &mut TuiFrame, area: Rect, app: &mut App) {
    let ids = visible_task_ids(app);
    app.task_cursor = app.task_cursor.min(ids.len().saturating_sub(1));
    let total = app.state.tasks.len();
    let title = if ids.len() == total {
        format!(" Tasks ({total}) ")
    } else {
        tr!(
            " Tasks ({n}/{total} · 本專案，P 顯示全部) ",
            n = ids.len(),
            total = total
        )
    };
    if ids.is_empty() {
        app.tasks_area = Rect::default();
        app.task_rows.clear();
        let para = Paragraph::new(Line::styled(
            tr!("還沒有任務。用 :task <標題> 建立，或讓 agent 呼叫 ertangle_task_create。"),
            Style::default().fg(app.theme.muted),
        ))
        .block(tasks_block(app, title))
        .wrap(Wrap { trim: false });
        f.render_widget(para, area);
        return;
    }

    // Reserve bottom area for full details of the selected task; give the whole area to the list when too short.
    let detail_h = if area.height >= 16 {
        (area.height / 3).clamp(6, 12)
    } else {
        0
    };
    let parts = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(detail_h)])
        .split(area);
    let list_area = parts.first().copied().unwrap_or(area);

    let inner_w = list_area.width.saturating_sub(2) as usize;
    let assignee_w = ids
        .iter()
        .filter_map(|id| app.state.tasks.get(id)?.assignee.as_deref())
        .map(|a| session_label(app, a).width())
        .max()
        .unwrap_or(1)
        .clamp(1, TASK_ASSIGNEE_MAX_W);
    let title_w = inner_w
        .saturating_sub(TASK_FIXED_W)
        .saturating_sub(assignee_w)
        .clamp(12, 60);
    let now = ertangle_core::now_millis();
    // Task index corresponding to each row (None for group headers), used for scrolling and mouse clicks.
    let mut rows: Vec<Option<usize>> = Vec::new();
    let mut lines: Vec<Line> = Vec::new();
    let mut last_group = None;
    for (i, id) in ids.iter().enumerate() {
        let Some(t) = app.state.tasks.get(id) else {
            continue;
        };
        if last_group != Some(t.status) {
            last_group = Some(t.status);
            let n = ids
                .iter()
                .filter(|x| app.state.tasks.get(*x).map(|task| task.status) == Some(t.status))
                .count();
            lines.push(Line::styled(
                format!("● {} ({n})", t.status.id()),
                Style::default()
                    .fg(status_color(t.status, &app.theme))
                    .add_modifier(Modifier::BOLD),
            ));
            rows.push(None);
        }
        let selected = i == app.task_cursor;
        let base = if selected {
            app.theme.selection()
        } else {
            Style::default()
        };
        let mut spans = vec![
            Span::styled(
                if selected { "▌ " } else { "  " },
                base.fg(app.theme.accent),
            ),
            Span::styled(format!("{:<6} ", short(&t.id)), base.fg(app.theme.muted)),
            Span::styled(fit(&t.title, title_w), base),
            Span::styled(
                format!(
                    " {}",
                    fit(
                        &t.assignee
                            .as_deref()
                            .map_or_else(|| "-".to_string(), |a| session_label(app, a)),
                        assignee_w
                    )
                ),
                base.fg(app.theme.accent_secondary),
            ),
            Span::styled(
                format!("{:>4}", fmt_age(now, t.updated_ms)),
                base.fg(app.theme.muted),
            ),
        ];
        spans.extend(dep_spans(app, t));
        if let Some(spawn) = &t.spawn {
            spans.push(Span::styled(
                format!(" ⏲ {}", spawn_wait(app, spawn, now)),
                Style::default().fg(app.theme.warn),
            ));
        }
        if !t.open_amendments().is_empty() {
            spans.push(Span::styled(
                tr!(" ✎ 已修訂"),
                Style::default().fg(app.theme.warn),
            ));
        }
        let mut line = Line::from(spans);
        if selected {
            // Tint the whole row, not only its text.
            let pad = inner_w.saturating_add(1).saturating_sub(line.width());
            line.push_span(Span::raw(" ".repeat(pad)));
            line = line.patch_style(app.theme.selection());
        }
        lines.push(line);
        rows.push(Some(i));
    }

    // Scroll so the cursor is visible; when on the first row of a group, also keep the group header visible.
    // The title takes the first row.
    let viewport = list_area.height.saturating_sub(1) as usize;
    let cursor_row = rows
        .iter()
        .position(|r| *r == Some(app.task_cursor))
        .unwrap_or(0);
    let mut offset = app.task_offset.min(rows.len().saturating_sub(viewport));
    if cursor_row < offset + 1 {
        offset = cursor_row.saturating_sub(1);
    } else if viewport > 0 && cursor_row >= offset + viewport {
        offset = cursor_row + 1 - viewport;
    }
    app.task_offset = offset;
    app.tasks_area = list_area;
    app.task_rows = rows.into_iter().skip(offset).take(viewport).collect();

    let para = Paragraph::new(lines.into_iter().skip(offset).collect::<Vec<_>>())
        .block(tasks_block(app, title));
    f.render_widget(para, list_area);

    if detail_h > 0 {
        if let (Some(&detail_area), Some(task_id)) = (parts.get(1), ids.get(app.task_cursor)) {
            draw_task_detail(f, detail_area, app, task_id);
        }
    }
}

/// The task list panel: no box, its title focused like the other center views.
fn tasks_block(app: &App, title: String) -> Block<'static> {
    crate::draw::panel_block(&app.theme, false).title(Line::styled(
        title,
        crate::draw::panel_title_style(&app.theme, app.sidebar_focus.is_none()),
    ))
}

fn draw_task_detail(f: &mut TuiFrame, area: Rect, app: &App, id: &str) {
    let Some(t) = app.state.tasks.get(id) else {
        return;
    };
    let who = |s: &Option<String>| {
        s.as_deref()
            .map_or_else(|| "-".to_string(), |a| session_label(app, a))
    };
    let mut lines = vec![
        Line::from(vec![
            Span::styled(
                format!("[{}] ", t.status.id()),
                Style::default().fg(status_color(t.status, &app.theme)),
            ),
            Span::styled(
                t.title.clone(),
                Style::default().add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::styled(
            tr!(
                "{id} · 負責人 {assignee} · 建立者 {creator}",
                id = t.id,
                assignee = who(&t.assignee),
                creator = who(&t.created_by)
            ),
            Style::default().fg(app.theme.muted),
        ),
    ];
    if let Some(spawn) = &t.spawn {
        lines.push(Line::styled(
            tr!(
                "⏲ 延後啟動：{wait}",
                wait = spawn_wait(app, spawn, ertangle_core::now_millis())
            ),
            Style::default().fg(app.theme.warn),
        ));
    }
    for a in &t.amendments {
        let (mark, color) = if a.is_open() {
            ("✎", app.theme.warn)
        } else {
            ("✓", app.theme.muted)
        };
        lines.push(Line::styled(
            format!("  {mark} {} {}", a.id, a.text),
            Style::default().fg(color),
        ));
    }
    for dep in &t.depends_on {
        let (text, style) = match app.state.tasks.get(dep) {
            Some(d) if d.status == TaskStatus::Done => (
                format!("  ✓ {} {}", short(dep), d.title),
                Style::default().fg(app.theme.muted),
            ),
            Some(d) => (
                format!(
                    "  ⧗ {} {} [{}] {}",
                    short(dep),
                    d.title,
                    d.status.id(),
                    who(&d.assignee)
                ),
                Style::default().fg(app.theme.warn),
            ),
            None => (
                tr!("  ? {id} (已不存在)", id = short(dep)),
                Style::default().fg(app.theme.muted),
            ),
        };
        lines.push(Line::styled(text, style));
    }
    if t.detail.trim().is_empty() {
        lines.push(Line::styled(
            tr!("(沒有說明)"),
            Style::default().fg(app.theme.muted),
        ));
    } else {
        lines.extend(t.detail.lines().map(|l| Line::raw(l.to_string())));
    }
    let para = Paragraph::new(lines)
        // Under the list: the dividing line carries the title.
        .block(
            Block::default()
                .borders(Borders::TOP)
                .border_style(Style::default().fg(app.theme.border))
                .padding(ratatui::widgets::Padding::left(1))
                .title(Line::styled(
                    tr!(" 任務說明 (Enter 跳到負責人 · :task-status <狀態>) "),
                    crate::draw::panel_title_style(&app.theme, false),
                )),
        )
        .wrap(Wrap { trim: false });
    f.render_widget(para, area);
}

/// Select the task when clicking on the task list; returns whether the list area was hit.
pub(crate) fn click_task(app: &mut App, column: u16, row: u16) -> bool {
    let area = app.tasks_area;
    if area.width == 0 || !area.contains(ratatui::layout::Position::new(column, row)) {
        return false;
    }
    let rel = row.saturating_sub(area.y + 1) as usize;
    if row > area.y {
        if let Some(Some(idx)) = app.task_rows.get(rel) {
            app.task_cursor = *idx;
        }
    }
    true
}

/// Plain text for `Y` / `:copy`.
pub(crate) fn tasks_text(app: &App) -> String {
    visible_task_ids(app)
        .iter()
        .filter_map(|id| {
            let t = app.state.tasks.get(id)?;
            Some(format!(
                "[{}] {} {} @{}",
                t.status.id(),
                t.id,
                t.title,
                t.assignee
                    .as_deref()
                    .map_or_else(|| "-".to_string(), |a| session_label(app, a))
            ))
        })
        .collect::<Vec<_>>()
        .join("\n")
}
