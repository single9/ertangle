//! `:remotes` panel: inspect remote host connections and connect / disconnect / retry them,
//! or add a temporary remote for this TUI process. Never writes `config.toml`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use tr::tr;

use crate::app::{App, Mode};
use crate::hosts::{HostControl, HostStatus};

/// Host lifecycle action queued by the UI; the event loop owns the connection threads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HostRequest {
    Control {
        host: String,
        ctl: HostControl,
    },
    Add {
        name: String,
        addr: String,
        token: Option<String>,
    },
}

/// Field focused in the add-remote form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum FormField {
    #[default]
    Name,
    Addr,
    Token,
}

impl FormField {
    fn next(self) -> Self {
        match self {
            FormField::Name => FormField::Addr,
            FormField::Addr => FormField::Token,
            FormField::Token => FormField::Name,
        }
    }

    fn prev(self) -> Self {
        match self {
            FormField::Name => FormField::Token,
            FormField::Addr => FormField::Name,
            FormField::Token => FormField::Addr,
        }
    }
}

/// In-progress "add temporary remote" form.
#[derive(Debug, Clone, Default)]
pub(crate) struct AddRemoteForm {
    pub(crate) name: String,
    pub(crate) addr: String,
    pub(crate) token: String,
    pub(crate) field: FormField,
}

impl AddRemoteForm {
    fn focused_mut(&mut self) -> &mut String {
        match self.field {
            FormField::Name => &mut self.name,
            FormField::Addr => &mut self.addr,
            FormField::Token => &mut self.token,
        }
    }
}

/// `:remotes` panel state.
#[derive(Debug, Clone, Default)]
pub(crate) struct RemotesPanel {
    pub(crate) cursor: usize,
    pub(crate) form: Option<AddRemoteForm>,
}

/// Open the `:remotes` panel.
pub(crate) fn open(app: &mut App) {
    app.mode = Mode::Remotes;
    app.remotes_panel = Some(RemotesPanel::default());
}

fn close(app: &mut App) {
    app.mode = Mode::Normal;
    app.remotes_panel = None;
}

/// Host name under the panel cursor.
fn selected_host(app: &App) -> Option<String> {
    let cursor = app.remotes_panel.as_ref()?.cursor;
    app.hosts.keys().nth(cursor).cloned()
}

/// Queue a lifecycle command for the host under the cursor.
fn control_selected(app: &mut App, ctl: HostControl) {
    let Some(host) = selected_host(app) else {
        return;
    };
    if host == "local" && ctl == HostControl::Disconnect {
        app.status = tr!("無法中斷本機 daemon 的連線");
        return;
    }
    app.status = match ctl {
        HostControl::Connect => tr!("正在連線 {host}…", host = host),
        HostControl::Disconnect => tr!("已中斷 {host} 的連線", host = host),
        HostControl::Retry => tr!("立即重試連線 {host}…", host = host),
    };
    app.host_requests.push(HostRequest::Control { host, ctl });
}

/// Check a new remote's name and address; returns the error message to show.
pub(crate) fn validate_new_remote(app: &App, name: &str, addr: &str) -> Result<(), String> {
    if name.is_empty() || name.chars().any(char::is_whitespace) {
        return Err(tr!("名稱不可為空且不可包含空白"));
    }
    if app.hosts.contains_key(name) {
        return Err(tr!("主機 {host} 已存在", host = name));
    }
    let port_ok = addr
        .rsplit_once(':')
        .is_some_and(|(h, p)| !h.is_empty() && p.parse::<u16>().is_ok());
    if !port_ok {
        return Err(tr!("位址格式應為 host:port"));
    }
    Ok(())
}

fn submit_form(app: &mut App) {
    let Some(form) = app.remotes_panel.as_ref().and_then(|p| p.form.clone()) else {
        return;
    };
    let name = form.name.trim().to_string();
    let addr = form.addr.trim().to_string();
    if let Err(msg) = validate_new_remote(app, &name, &addr) {
        app.status = msg;
        return;
    }
    let token = Some(form.token.trim().to_string()).filter(|t| !t.is_empty());
    app.add_remote_host(&name, &addr);
    app.host_requests.push(HostRequest::Add {
        name: name.clone(),
        addr,
        token,
    });
    if let Some(panel) = app.remotes_panel.as_mut() {
        panel.form = None;
        panel.cursor = app.hosts.keys().position(|k| *k == name).unwrap_or(0);
    }
    app.status = tr!("已新增暫時遠端主機 {host} (不會寫入設定檔)", host = name);
}

fn handle_form_key(app: &mut App, key: KeyEvent) {
    let Some(form) = app.remotes_panel.as_mut().and_then(|p| p.form.as_mut()) else {
        return;
    };
    match key.code {
        KeyCode::Esc => {
            if let Some(panel) = app.remotes_panel.as_mut() {
                panel.form = None;
            }
        }
        KeyCode::Tab | KeyCode::Down => form.field = form.field.next(),
        KeyCode::BackTab | KeyCode::Up => form.field = form.field.prev(),
        KeyCode::Backspace => {
            form.focused_mut().pop();
        }
        KeyCode::Enter => submit_form(app),
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            form.focused_mut().push(c);
        }
        _ => {}
    }
}

/// Handle a key while the `:remotes` panel is open.
pub(crate) fn handle_key(app: &mut App, key: KeyEvent) {
    let Some(panel) = app.remotes_panel.as_mut() else {
        app.mode = Mode::Normal;
        return;
    };
    if panel.form.is_some() {
        handle_form_key(app, key);
        return;
    }
    let count = app.hosts.len();
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => close(app),
        KeyCode::Up | KeyCode::Char('k') => panel.cursor = panel.cursor.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => {
            panel.cursor = panel.cursor.saturating_add(1).min(count.saturating_sub(1));
        }
        KeyCode::Char('a') => panel.form = Some(AddRemoteForm::default()),
        KeyCode::Char('c') | KeyCode::Enter => control_selected(app, HostControl::Connect),
        KeyCode::Char('d') => control_selected(app, HostControl::Disconnect),
        KeyCode::Char('r') => control_selected(app, HostControl::Retry),
        _ => {}
    }
}

/// Short status label and color for a host row.
fn status_label(host: &crate::app::HostData) -> (String, Color) {
    match &host.status {
        HostStatus::Connected => (tr!("已連線"), Color::Green),
        HostStatus::Disconnected => (tr!("未連線"), Color::DarkGray),
        HostStatus::Reconnecting(_) => match host.next_retry {
            Some(at) => {
                let secs = at
                    .saturating_duration_since(std::time::Instant::now())
                    .as_secs()
                    .saturating_add(1);
                (tr!("{secs} 秒後重試", secs = secs), Color::Yellow)
            }
            None => (tr!("連線中"), Color::Yellow),
        },
    }
}

fn pad(s: &str, width: usize) -> String {
    let w = unicode_width::UnicodeWidthStr::width(s);
    format!("{s}{}", " ".repeat(width.saturating_sub(w)))
}

fn host_lines(app: &App, cursor: usize, inner_w: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    lines.push(Line::styled(
        format!(
            "  {}{}{}{}",
            pad(&tr!("名稱"), 16),
            pad(&tr!("位址"), 24),
            pad(&tr!("狀態"), 16),
            tr!("Session 數")
        ),
        Style::default().fg(Color::Gray),
    ));
    for (idx, (name, host)) in app.hosts.iter().enumerate() {
        let sel = idx == cursor;
        let base = if sel {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default()
        };
        let (label, color) = status_label(host);
        let addr = host.addr.clone().unwrap_or_else(|| tr!("(本機)"));
        lines.push(Line::from(vec![
            Span::styled(if sel { "▶ " } else { "  " }, base),
            Span::styled(pad(name, 16), base.fg(Color::White)),
            Span::styled(pad(&addr, 24), base),
            Span::styled(pad(&label, 16), base.fg(color)),
            Span::styled(host.state.sessions.len().to_string(), base),
        ]));
        if let Some(err) = &host.last_error {
            let text =
                crate::ps::truncate_str(&tr!("錯誤：{err}", err = err), inner_w.saturating_sub(4));
            lines.push(Line::styled(
                format!("    {text}"),
                Style::default().fg(Color::Red),
            ));
        }
    }
    lines
}

fn form_lines(form: &AddRemoteForm) -> Vec<Line<'static>> {
    let row = |label: String, value: &str, field: FormField| {
        let focused = form.field == field;
        let style = if focused {
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let cursor = if focused { "▏" } else { "" };
        Line::from(vec![
            Span::styled(format!("  {}", pad(&label, 14)), style),
            Span::raw(format!("{value}{cursor}")),
        ])
    };
    let masked = "•".repeat(form.token.chars().count());
    vec![
        Line::raw(""),
        Line::styled(
            tr!(" ─── 新增暫時遠端主機 (僅限本次執行) ───"),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        row(tr!("名稱"), &form.name, FormField::Name),
        row(tr!("位址"), &form.addr, FormField::Addr),
        row(tr!("Token (選填)"), &masked, FormField::Token),
    ]
}

/// Render the centered `:remotes` panel.
pub(crate) fn draw(f: &mut ratatui::Frame, app: &App) {
    let Some(panel) = &app.remotes_panel else {
        return;
    };
    let full = f.area();
    let w = full.width.saturating_sub(6).clamp(50, 100).min(full.width);
    let inner_w = usize::from(w.saturating_sub(2));
    let mut lines = host_lines(app, panel.cursor, inner_w);
    let hint = match &panel.form {
        Some(form) => {
            lines.extend(form_lines(form));
            tr!(" Tab/↑↓ 切換欄位 · Enter 新增 · Esc 取消")
        }
        None => tr!(" ↑↓/j/k 移動 · c 連線 · d 中斷 · r 立即重試 · a 新增 · Esc/q 關閉"),
    };
    lines.push(Line::raw(""));
    lines.push(Line::styled(hint, Style::default().fg(Color::Gray)));

    let rows = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2);
    let h = rows.min(full.height.saturating_sub(2));
    let area = Rect::new(
        full.x + full.width.saturating_sub(w) / 2,
        full.y + full.height.saturating_sub(h) / 2,
        w,
        h,
    );
    f.render_widget(ratatui::widgets::Clear, area);
    f.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Cyan))
                .title(tr!(" 遠端主機 ")),
        ),
        area,
    );
}
