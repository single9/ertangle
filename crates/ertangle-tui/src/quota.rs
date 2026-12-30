//! `:quota` overlay: lists locally available agents and usage progress bars for each quota window.

use crossterm::event::{KeyCode, KeyEvent};
use ertangle_core::{format_remaining, AgentKind, Quota};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Padding, Paragraph};
use tr::tr;

use crate::app::{App, Mode};
use crate::TuiFrame;

/// Number of cells in the progress bar.
const BAR_CELLS: usize = 20;

/// Agents detected when opening the overlay (detection checks PATH, done once on open).
pub(crate) fn open(app: &mut App) {
    let mut agents: Vec<String> = AgentKind::builtins()
        .iter()
        .filter(|k| ertangle_adapter::is_installed(k))
        .map(|k| k.id().to_string())
        .collect();
    // Also include agents that reported quota even if not local (e.g. remote daemon).
    for id in app.state.quotas.keys() {
        if !agents.contains(id) {
            agents.push(id.clone());
        }
    }
    // Agents with reported quota come first; those without data (e.g. opencode) come after.
    agents.sort_by_key(|id| !app.state.quotas.contains_key(id));
    app.quota_agents = agents;
    app.quota_tab = 0;
    app.mode = Mode::Quota;
}

pub(crate) fn handle_key(app: &mut App, key: KeyEvent) {
    let tabs = app.quota_agents.len().saturating_add(1);
    match key.code {
        KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
            app.quota_tab = (app.quota_tab + 1) % tabs;
        }
        KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
            app.quota_tab = (app.quota_tab + tabs - 1) % tabs;
        }
        // The numbers shown on the tabs.
        KeyCode::Char(c @ '1'..='9') => {
            let tab = c as usize - '1' as usize;
            if tab < tabs {
                app.quota_tab = tab;
            }
        }
        KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') | KeyCode::Char(' ') => {
            app.mode = Mode::Normal;
        }
        _ => {}
    }
}

/// Color for remaining quota: <=10% red, <=30% yellow, otherwise green.
fn level_color_remaining(rem: f32, theme: &crate::theme::Theme) -> Color {
    if rem <= 10.0 {
        theme.error
    } else if rem <= 30.0 {
        theme.warn
    } else {
        theme.success
    }
}

/// Progress bar in `██████░░░░` format (rounded to nearest cell, clamped to bounds).
pub(crate) fn bar(pct: f32, cells: usize) -> (String, String) {
    let filled = ((pct.clamp(0.0, 100.0) / 100.0) * cells as f32).round() as usize;
    ("█".repeat(filled), "░".repeat(cells - filled))
}

/// Map internal window ids to human-readable display names (e.g. Antigravity's `3p-*` as `Claude / GPT`).
fn window_label(agent: &str, name: &str) -> String {
    if agent == "antigravity" {
        return match name {
            "5h" => "Gemini (5h)".into(),
            "7d" => "Gemini (7d)".into(),
            "argon-5h" => "Gemini 4 Argon (5h)".into(),
            "argon-7d" => "Gemini 4 Argon (7d)".into(),
            "3p-5h" => "Claude / GPT (5h)".into(),
            "3p-7d" => "Claude / GPT (7d)".into(),
            other => other.into(),
        };
    }
    if agent == "copilot" {
        return match name {
            "premium_interactions" => "Premium".into(),
            "chat" => "Chat".into(),
            "completions" => "Completions".into(),
            other => other.into(),
        };
    }
    name.into()
}

/// Section for one agent (header line + one line per window).
pub(crate) fn agent_lines(
    agent: &str,
    quota: Option<&Quota>,
    now_ms: u64,
    theme: &crate::theme::Theme,
) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let Some(q) = quota else {
        out.push(Line::from(vec![
            Span::styled(
                agent.to_string(),
                Style::default()
                    .fg(theme.label)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  {}", tr!("此 agent 尚未回報額度資料")),
                Style::default().fg(theme.muted),
            ),
        ]));
        return out;
    };
    let mut head = vec![Span::styled(
        agent.to_string(),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    )];
    if q.is_reached(now_ms) {
        head.push(Span::styled(
            format!("  {}", tr!("✗ 額度已滿")),
            Style::default()
                .fg(theme.error)
                .add_modifier(Modifier::BOLD),
        ));
    } else if q.warning {
        head.push(Span::styled(
            format!("  {}", tr!("⚠ 接近上限")),
            Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
        ));
    }
    head.push(Span::styled(
        format!(
            "  ·  {}",
            tr!(
                "{ago} 前更新",
                ago = format_remaining(now_ms.saturating_sub(q.updated_ms))
            )
        ),
        Style::default().fg(theme.muted),
    ));
    out.push(Line::from(head));
    let labels: Vec<String> = q
        .windows
        .iter()
        .map(|w| window_label(agent, &w.name))
        .collect();
    let name_w = labels
        .iter()
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(4)
        .max(4);
    for (w, label) in q.windows.iter().zip(labels.iter()) {
        let reset = match w.resets_at_ms {
            Some(r) if r <= now_ms => Some(tr!("已重置")),
            Some(r) => Some(tr!(
                "{t} 後重置",
                t = format_remaining(r.saturating_sub(now_ms))
            )),
            None => None,
        };
        // Windows past their reset time are treated as 100% remaining.
        let rem = match w.resets_at_ms {
            Some(r) if r <= now_ms => 100.0,
            _ => (100.0 - w.used_percent).clamp(0.0, 100.0),
        };
        let (fill, empty) = bar(rem, BAR_CELLS);
        let color = level_color_remaining(rem, theme);
        let pct_label = tr!("剩 {pct}%", pct = format!("{rem:>3.0}"));
        let mut spans = vec![
            Span::styled(
                format!("  {label:<width$}  ", width = name_w),
                Style::default().fg(theme.title),
            ),
            Span::styled(fill, Style::default().fg(color)),
            Span::styled(empty, Style::default().fg(theme.muted)),
            Span::styled(
                format!("  {pct_label}"),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ),
        ];
        if let Some(r) = reset {
            spans.push(Span::styled(
                format!("  ·  {r}"),
                Style::default().fg(theme.label),
            ));
        }
        out.push(Line::from(spans));
    }
    out
}

/// Widest the panel gets.
const WIDTH: u16 = 78;
/// Columns of the panel taken by its border and horizontal padding.
const BORDER_AND_PADDING: u16 = 6;

pub(crate) fn draw(f: &mut TuiFrame, app: &App) {
    let now = ertangle_core::now_millis();
    let mut lines: Vec<Line<'static>> = Vec::new();
    if app.quota_agents.is_empty() {
        lines.push(Line::from(Span::styled(
            tr!("找不到已安裝的 agent"),
            Style::default().fg(app.theme.muted),
        )));
    } else {
        let active = app.quota_tab.min(app.quota_agents.len());
        let labels: Vec<String> = std::iter::once(tr!("全部"))
            .chain(app.quota_agents.iter().cloned())
            .collect();
        let width = WIDTH.min(f.area().width).saturating_sub(BORDER_AND_PADDING);
        let (tabs, underline) = crate::draw::underline_tab_rows(
            &labels,
            active,
            Rect::new(0, 0, width, 2),
            0,
            &app.theme,
            None,
        );
        lines.push(tabs);
        lines.push(underline);
        lines.push(Line::from(""));

        let visible: Vec<&String> = if active == 0 {
            app.quota_agents.iter().collect()
        } else {
            app.quota_agents.get(active - 1).into_iter().collect()
        };
        for (i, agent) in visible.iter().enumerate() {
            if i > 0 {
                lines.push(Line::from(""));
            }
            lines.extend(agent_lines(
                agent,
                app.state.quotas.get(*agent),
                now,
                &app.theme,
            ));
        }
    }
    // Costs and session details are not on the main screen; they live here.
    lines.push(Line::from(""));
    lines.push(total_cost_line(app));
    lines.extend(session_line(app));

    // The tab rows bring their own indent; give the other rows the same one.
    let tab_rows = if app.quota_agents.is_empty() { 0 } else { 2 };
    for line in lines.iter_mut().skip(tab_rows) {
        line.spans.insert(0, Span::raw(" "));
    }
    let full = crate::draw::overlay_bounds(f.area());
    let w = WIDTH.min(full.width);
    let h = (lines.len() as u16 + 4).min(full.height);
    let area = Rect::new(
        full.x + full.width.saturating_sub(w) / 2,
        full.y + full.height.saturating_sub(h) / 2,
        w,
        h,
    );
    crate::draw::clear_overlay(f, area, &app.theme);
    let block = crate::ui::overlay_block(&app.theme, format!(" {} ", tr!("Agent 額度 (剩餘)")))
        .padding(Padding::new(0, 2, 1, 1));
    f.render_widget(Paragraph::new(lines).block(block), area);
}

/// Aggregates cost across sessions that report prompt cache metrics so non-reporting
/// sessions do not dilute the aggregate cache hit rate.
fn cache_reporting_cost(app: &App) -> ertangle_core::Cost {
    let mut agg = ertangle_core::Cost::default();
    for s in app.state.sessions.values() {
        if s.cost.has_cache_metrics() {
            agg.accumulate(s.cost);
        }
    }
    agg
}

/// Details of the selected session that its title leaves out: cost, branch, effort, role and
/// transport.
pub(crate) fn session_line(app: &App) -> Option<Line<'static>> {
    let s = app.state.sessions.get(&app.selected_id()?)?;
    let cost = format!("${:.4}", s.cost.usd);
    let usage = s.limit_usage().map_or(cost, |(usage, _)| usage);
    let mut parts = vec![s.label.clone(), usage];
    parts.extend(s.branch.as_deref().map(|b| format!("@{b}")));
    let effort = s.effort.as_deref().filter(|e| !e.is_empty());
    parts.extend(effort.map(|e| format!("effort {e}")));
    parts.push(format!("role {}", s.role.id()));
    if !s.transport.is_empty() {
        parts.push(s.transport.clone());
    }
    Some(Line::styled(parts.join(" · "), crate::ui::meta(&app.theme)))
}

/// Builds the quota popup's total cost and cache hit rate summary line.
pub(crate) fn total_cost_line(app: &App) -> Line<'static> {
    let cost = app.state.total_cost();
    let mut spans = vec![Span::styled(
        tr!(
            "全部 session 合計：${usd} · {input} in / {output} out",
            usd = format!("{:.4}", cost.usd),
            input = cost.input_tokens,
            output = cost.output_tokens
        ),
        Style::default().fg(app.theme.label),
    )];
    let cache_cost = cache_reporting_cost(app);
    if let Some(pct) = cache_cost.cache_hit_percent() {
        let color = if cache_cost.is_cache_hit_low() {
            app.theme.warn
        } else {
            app.theme.label
        };
        spans.push(Span::styled(
            format!(" · CR {pct}%"),
            Style::default().fg(color),
        ));
    }
    Line::from(spans)
}
