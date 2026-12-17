//! The approval prompt: what an agent asks to do, why it needs an answer, and what each answer
//! does. Nothing of the request is cut; what does not fit can be scrolled.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ertangle_core::{is_mcp_tool, view_request, PermissionPolicy, PermissionRequest, RequestKind};
use ertangle_daemon::risk_for_people;
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph},
};
use tr::tr;

use crate::app::{truncate_width, App, CenterView, Mode};
use crate::draw::{clear_overlay, format_banner_label, render_overlay_scrollbar};
use crate::markdown::wrap_lines;
use crate::theme::Theme;

/// Rows the prompt may take before it has to be expanded, when half the pane is less than this.
const MIN_ROWS: u16 = 9;
const PAGE: isize = 10;

/// What the approval prompt shows, kept between frames.
#[derive(Debug, Default)]
pub(crate) struct ApprovalView {
    /// The request on screen. The keys answer this one even when another arrives meanwhile.
    pub(crate) req: String,
    /// Takes the whole centre pane and gets the scroll keys.
    pub(crate) expanded: bool,
    pub(crate) scroll: usize,
    max_scroll: usize,
    pub(crate) area: Rect,
    /// The wrapped request and the width it was wrapped for.
    body: Vec<Line<'static>>,
    body_width: usize,
}

impl ApprovalView {
    pub(crate) fn scroll_by(&mut self, delta: isize) {
        self.scroll = self
            .scroll
            .min(self.max_scroll)
            .saturating_add_signed(delta)
            .min(self.max_scroll);
    }

    /// Whether part of the request is out of sight.
    fn overflows(&self) -> bool {
        self.max_scroll > 0
    }
}

/// Spells out characters that would otherwise hide or reorder part of the text.
fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\t' => out.push_str("    "),
            '\u{ad}'
            | '\u{61c}'
            | '\u{115f}'
            | '\u{1160}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{e0000}'..='\u{e007f}' => out.extend(c.escape_unicode()),
            c if c.is_control() => out.extend(c.escape_default()),
            c => out.push(c),
        }
    }
    out
}

/// The tool behind a request; some agents use the whole command as the title.
fn tool(p: &PermissionRequest) -> &str {
    p.title.split_whitespace().next().unwrap_or("")
}

/// The request on one line, for places that only have one.
pub(crate) fn summary(p: &PermissionRequest) -> String {
    let view = view_request(&p.title, &p.detail);
    let text = match view.kind {
        RequestKind::Command => view.subject,
        RequestKind::File => format!("{} {}", tool(p), view.subject.replace('\n', ", ")),
        RequestKind::Other if p.detail.trim().is_empty() => p.title.clone(),
        RequestKind::Other => tr!("{title}：{detail}", title = p.title, detail = p.detail),
    };
    visible(&text.replace('\n', " "))
}

fn heading(p: &PermissionRequest, kind: RequestKind) -> String {
    match kind {
        RequestKind::Command => tr!("執行指令"),
        RequestKind::File => tr!("{tool} 檔案", tool = visible(tool(p))),
        RequestKind::Other => visible(&truncate_width(&p.title, 40)),
    }
}

/// The whole request.
fn body_lines(p: &PermissionRequest, theme: &Theme) -> Vec<Line<'static>> {
    let view = view_request(&p.title, &p.detail);
    let strong = Style::default().fg(theme.text).add_modifier(Modifier::BOLD);
    let muted = Style::default().fg(theme.muted);
    let mut lines = Vec::new();
    let mut push = |text: &str, style: Style| {
        for l in text.lines() {
            lines.push(Line::styled(visible(l), style));
        }
    };
    if view.kind == RequestKind::Other {
        push(&p.title, strong);
        push(&view.subject, Style::default().fg(theme.text));
    } else {
        push(&view.subject, strong);
    }
    for (name, value) in &view.fields {
        let (label, style) = match name.as_str() {
            "description" => (tr!("agent 的說明"), Style::default().fg(theme.body)),
            "old_string" => (tr!("原本的內容"), Style::default().fg(theme.error)),
            "new_string" => (tr!("新的內容"), Style::default().fg(theme.success)),
            "content" => (tr!("寫入的內容"), Style::default().fg(theme.success)),
            other => (visible(other), Style::default().fg(theme.body)),
        };
        if value.contains('\n') {
            push(&tr!("{label}：", label = label), muted);
            push(value, style);
        } else {
            push(
                &tr!("{label}：{value}", label = label, value = value),
                style,
            );
        }
    }
    lines
}

/// Why it is asked and where it runs.
fn reason_lines(app: &App, p: &PermissionRequest, theme: &Theme) -> Vec<Line<'static>> {
    let session = app.state.sessions.get(&p.session);
    let warn = Style::default().fg(theme.warn);
    let mut lines: Vec<Line> = p
        .risks
        .iter()
        .map(|r| {
            let what = risk_for_people(r.kind);
            let text = if r.target.is_empty() {
                tr!("需要核准的原因：{what}", what = what)
            } else {
                tr!(
                    "需要核准的原因：{what} ({target})",
                    what = what,
                    target = visible(&r.target)
                )
            };
            Line::styled(text, warn)
        })
        .collect();
    if let Some(note) = &p.note {
        let text = tr!("需要核准的原因：{what}", what = visible(note));
        lines.push(Line::styled(text, warn));
    }
    let asks_always = session.is_some_and(|s| s.permission == PermissionPolicy::Ask);
    if lines.is_empty() && !p.once_only && asks_always {
        lines.push(Line::styled(
            tr!("需要核准的原因：這個 session 的權限模式是 ask"),
            warn,
        ));
    }
    if let Some(s) = session.filter(|_| !p.once_only) {
        lines.push(Line::styled(
            tr!("目錄：{dir}", dir = visible(&s.cwd)),
            Style::default().fg(theme.muted),
        ));
    }
    lines
}

/// What the `A` key covers for this request.
fn always_covers(app: &App, p: &PermissionRequest) -> String {
    if p.once_only {
        return tr!("[A] 與 [a] 相同，這種請求每次都會詢問");
    }
    if p.risks.iter().any(|r| !r.exact) {
        return tr!("[A] 與 [a] 相同，目標不明確，下次仍會詢問");
    }
    let session = app.state.sessions.get(&p.session);
    let asks_always = session.is_some_and(|s| s.permission == PermissionPolicy::Ask);
    if !asks_always && !p.risks.is_empty() {
        let covered: Vec<String> = p
            .risks
            .iter()
            .map(|r| format!("{} ({})", risk_for_people(r.kind), visible(&r.target)))
            .collect();
        return tr!(
            "[A] 這個 session 內不再詢問：{what}",
            what = covered.join(" · ")
        );
    }
    let view = view_request(&p.title, &p.detail);
    match view.kind {
        RequestKind::File if is_mcp_tool(&p.title) => {
            tr!("[A] 這個 session 內不再詢問完全相同的請求")
        }
        RequestKind::Command => tr!("[A] 這個 session 內不再詢問完全相同的指令"),
        RequestKind::File if view.subject.contains('\n') => tr!(
            "[A] 這個 session 內不再詢問用 {tool} 處理這些檔案",
            tool = visible(tool(p))
        ),
        RequestKind::File => tr!(
            "[A] 這個 session 內不再詢問用 {tool} 處理這個檔案",
            tool = visible(tool(p))
        ),
        RequestKind::Other => tr!("[A] 這個 session 內不再詢問完全相同的請求"),
    }
}

fn key_lines(app: &App, p: &PermissionRequest, hidden: usize, theme: &Theme) -> Vec<Line<'static>> {
    let mut keys = tr!("[a] 允許這一次  [d] 拒絕");
    if app.approval.expanded {
        keys.push_str("  ");
        keys.push_str(&tr!("[↑↓] 捲動  [v] 收合"));
    } else if hidden > 0 && app.view != CenterView::Diff {
        keys.push_str("  ");
        keys.push_str(&tr!("[v] 看完整內容 (還有 {n} 行)", n = hidden));
    } else if hidden > 0 {
        // `v` selects lines in the diff view.
        keys.push_str("  ");
        keys.push_str(&tr!("滾輪捲動 (還有 {n} 行)", n = hidden));
    }
    if app.mode != Mode::Normal {
        keys = tr!("先按 Esc 離開輸入，再按：{keys}", keys = keys);
    }
    let style = Style::default().fg(theme.text);
    vec![
        Line::styled(keys, style.add_modifier(Modifier::BOLD)),
        Line::styled(always_covers(app, p), style),
    ]
}

/// The request to show in full: the one of the selected session.
pub(crate) fn current(app: &App) -> Option<PermissionRequest> {
    let req = app.selected_permission()?;
    app.state.pending_permissions.get(&req).cloned()
}

/// Points the prompt at the request on screen and returns the rows it wants.
pub(crate) fn prepare(app: &mut App, p: &PermissionRequest, center: Rect) -> u16 {
    if app.approval.req != p.req {
        app.approval = ApprovalView {
            req: p.req.clone(),
            ..ApprovalView::default()
        };
    }
    let width = usize::from(center.width.saturating_sub(4)).max(1);
    if app.approval.body_width != width {
        app.approval.body = wrap_lines(body_lines(p, &app.theme), width);
        app.approval.body_width = width;
    }
    if app.approval.expanded {
        return center.height;
    }
    let theme = &app.theme;
    let fixed = wrap_lines(reason_lines(app, p, theme), width).len()
        + wrap_lines(key_lines(app, p, 0, theme), width).len();
    // Borders and a blank row above and below the request.
    let wanted = app.approval.body.len().saturating_add(fixed + 4);
    u16::try_from(wanted)
        .unwrap_or(u16::MAX)
        .min((center.height / 2).max(MIN_ROWS))
        .min(center.height)
}

pub(crate) fn draw(f: &mut crate::TuiFrame, app: &mut App, p: &PermissionRequest, area: Rect) {
    app.approval.area = area;
    let theme = app.theme.clone();
    let width = usize::from(area.width.saturating_sub(4)).max(1);
    let inner_rows = usize::from(area.height.saturating_sub(2));
    let reasons = wrap_lines(reason_lines(app, p, &theme), width);
    let total = app.approval.body.len();
    // The scroll hint may wrap the keys onto another row, so measure them with it.
    let mut keys = wrap_lines(key_lines(app, p, 0, &theme), width);
    let room = |keys: usize| {
        let free = inner_rows.saturating_sub(reasons.len() + keys);
        // Blank rows go first when there is no space.
        if free >= 4 {
            (free - 2, true)
        } else {
            (free, false)
        }
    };
    let (mut rows, mut spaced) = room(keys.len());
    if total > rows || app.approval.expanded {
        keys = wrap_lines(key_lines(app, p, total.saturating_sub(rows), &theme), width);
        (rows, spaced) = room(keys.len());
    }
    app.approval.max_scroll = total.saturating_sub(rows);
    let top = app.approval.scroll.min(app.approval.max_scroll);

    let body_offset = reasons.len() + usize::from(spaced && !reasons.is_empty());
    let mut lines = reasons;
    if spaced && !lines.is_empty() {
        lines.push(Line::raw(""));
    }
    lines.extend(app.approval.body.iter().skip(top).take(rows).cloned());
    // Keep the keys at the bottom.
    while lines.len() + keys.len() < inner_rows {
        lines.push(Line::raw(""));
    }
    lines.extend(keys);

    let more = crate::draw::pending_count(app).saturating_sub(1);
    let mut title = tr!(
        " ⏸ {label} 等待核准：{what} ",
        label = format_banner_label(app, &app.selected_host(), &p.session),
        what = heading(p, view_request(&p.title, &p.detail).kind)
    );
    if more > 0 {
        title.push_str(&tr!("(另有 {n} 項待處理) ", n = more));
    }
    let badge = Style::default()
        .fg(theme.badge_fg(theme.warn))
        .bg(theme.warn)
        .add_modifier(Modifier::BOLD);
    clear_overlay(f, area, &theme);
    f.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(theme.warn))
                .padding(ratatui::widgets::Padding::horizontal(1))
                .title(Line::from(Span::styled(
                    truncate_width(&title, usize::from(area.width.saturating_sub(2))),
                    badge,
                ))),
        ),
        area,
    );
    let body_y = area
        .y
        .saturating_add(1)
        .saturating_add(u16::try_from(body_offset).unwrap_or(u16::MAX));
    render_overlay_scrollbar(
        f,
        area,
        body_y,
        u16::try_from(rows).unwrap_or(u16::MAX),
        app.approval.max_scroll,
        top,
        &theme,
    );
}

/// Keys of the prompt in normal mode; returns whether the key was used.
pub(crate) fn handle_key(app: &mut App, key: KeyEvent) -> bool {
    let modified = KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER;
    if key.modifiers.intersects(modified) || current(app).is_none() {
        return false;
    }
    let view = &mut app.approval;
    if !view.expanded {
        let opens =
            key.code == KeyCode::Char('v') && app.view != CenterView::Diff && view.overflows();
        view.expanded = opens;
        return opens;
    }
    match key.code {
        KeyCode::Char('v') | KeyCode::Esc => {
            view.expanded = false;
            view.scroll = 0;
        }
        KeyCode::Char('j') | KeyCode::Down => view.scroll_by(1),
        KeyCode::Char('k') | KeyCode::Up => view.scroll_by(-1),
        KeyCode::PageDown => view.scroll_by(PAGE),
        KeyCode::PageUp => view.scroll_by(-PAGE),
        KeyCode::Home => view.scroll = 0,
        KeyCode::End => view.scroll = view.max_scroll,
        _ => return false,
    }
    true
}
