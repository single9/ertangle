//! `:remotes` panel: inspect remote host connections and connect / disconnect / retry them,
//! or add a remote. A remote is temporary (this TUI process only) unless saved with Ctrl+S,
//! which writes `[remotes.<name>]` to the global `config.toml`. A pasted token is never put in
//! `config.toml`; it goes to a private (0600) token file that the entry points at.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ertangle_protocol::{Request, XHostPeersOp};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use std::path::{Path, PathBuf};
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
    /// Stop and forget a host (processed before a following `Add`, so an edit can reuse the name).
    Remove {
        name: String,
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

    fn index(self) -> usize {
        match self {
            FormField::Name => 0,
            FormField::Addr => 1,
            FormField::Token => 2,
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
    /// Original host name when editing an existing entry (`None` when adding).
    pub(crate) editing: Option<String>,
}

impl AddRemoteForm {
    fn focused_ref(&self) -> &String {
        match self.field {
            FormField::Name => &self.name,
            FormField::Addr => &self.addr,
            FormField::Token => &self.token,
        }
    }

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
    /// Panel rectangle from the last draw (for mouse hit-testing).
    pub(crate) area: ratatui::layout::Rect,
    /// Absolute screen row of each host entry from the last draw.
    pub(crate) host_rows: Vec<u16>,
    pub(crate) cursor: usize,
    pub(crate) form: Option<AddRemoteForm>,
    /// `Some` while the 「連入」 tab is shown (T165).
    pub(crate) inbound: Option<crate::peers::Inbound>,
}

/// Open the `:remotes` panel.
pub(crate) fn open(app: &mut App) {
    app.mode = Mode::Remotes;
    app.remotes_panel = Some(RemotesPanel::default());
}

/// Open the panel on the 「連入」 tab.
pub(crate) fn open_inbound(app: &mut App) {
    open(app);
    switch_tab(app);
}

/// Switch between the 「連出」 and 「連入」 tabs.
fn switch_tab(app: &mut App) {
    let Some(panel) = app.remotes_panel.as_mut() else {
        return;
    };
    if panel.inbound.take().is_none() {
        panel.inbound = Some(crate::peers::Inbound::default());
        crate::peers::refresh(app);
    }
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
pub(crate) fn validate_new_remote(
    app: &App,
    name: &str,
    addr: &str,
    editing: Option<&str>,
) -> Result<(), String> {
    ertangle_daemon::config::validate_remote_entry(name, addr)?;
    if editing != Some(name) && app.hosts.contains_key(name) {
        return Err(tr!("主機 {host} 已存在", host = name));
    }
    Ok(())
}

/// Persist a remote to the global config at `config_path`; returns the token file written, if any.
#[cfg(test)]
pub(crate) fn persist_remote(
    config_path: &Path,
    name: &str,
    addr: &str,
    token: Option<&str>,
) -> Result<Option<PathBuf>, String> {
    persist_remote_from(config_path, name, addr, token, None)
}

/// [`persist_remote`] that starts from `base` (an existing entry being edited): the token location,
/// `default_cwd` and `auto_connect` are kept unless a new `token` is given.
pub(crate) fn persist_remote_from(
    config_path: &Path,
    name: &str,
    addr: &str,
    token: Option<&str>,
    base: Option<ertangle_daemon::config::RemoteHostCfg>,
) -> Result<Option<PathBuf>, String> {
    ertangle_daemon::config::validate_remote_entry(name, addr)?;
    let token_path = token
        .map(|t| ertangle_daemon::config::write_remote_token_file(config_path, name, t))
        .transpose()
        .map_err(|e| tr!("寫入 token 檔失敗：{e}", e = e))?;
    let mut cfg = base.unwrap_or(ertangle_daemon::config::RemoteHostCfg {
        addr: String::new(),
        via: None,
        token: None,
        token_file: None,
        token_env: None,
        enabled: true,
        auto_connect: true,
        default_cwd: None,
        public_key: None,
    });
    cfg.addr = addr.to_string();
    cfg.via = None;
    if let Some(p) = &token_path {
        cfg.token_file = Some(p.display().to_string());
        cfg.token_env = None;
    }
    ertangle_daemon::config::Config::save_remote(config_path, name, &cfg)
        .map_err(|e| tr!("寫入設定失敗：{e}", e = e))?;
    Ok(token_path)
}

/// Show and connect a host the daemon just saved after a full-control pairing (T164),
/// replacing any earlier row of the same name so the new token takes effect.
pub(crate) fn connect_paired_host(app: &mut App, name: &str) {
    let saved = ertangle_daemon::config::Config::load_file(&app.global_config_path)
        .remotes
        .get(name)
        .cloned();
    let viewable = |c: &ertangle_daemon::config::RemoteHostCfg| {
        c.enabled && c.auto_connect && !c.addr.is_empty()
    };
    let Some(cfg) = saved.filter(viewable) else {
        return;
    };
    let token = cfg.resolve_token();
    if app.hosts.contains_key(name) {
        app.host_requests.push(HostRequest::Remove {
            name: name.to_string(),
        });
        app.hosts.remove(name);
    }
    app.add_remote_host(name, &cfg.addr, token.clone());
    app.host_requests.push(HostRequest::Add {
        name: name.to_string(),
        addr: cfg.addr,
        token,
    });
}

/// Whether `name` is saved under `[remotes]` in the global config at `config_path`.
fn is_saved(config_path: &Path, name: &str) -> bool {
    ertangle_daemon::config::Config::load_file(config_path)
        .remotes
        .contains_key(name)
}

/// Remove the host under the cursor from the list; a saved entry is also deleted from the config.
fn forget_selected(app: &mut App) {
    let Some(host) = selected_host(app) else {
        return;
    };
    if host == "local" {
        app.status = tr!("無法移除本機 daemon");
        return;
    }
    let path = app.global_config_path.clone();
    let saved = is_saved(&path, &host);
    // Looked up before the entry goes: unpairing also drops what the host may do here.
    let paired = ertangle_daemon::config::Config::load_file(&path).paired_peer_of_remote(&host);
    if saved {
        if let Err(e) = ertangle_daemon::config::Config::remove_remote(&path, &host) {
            app.status = tr!("寫入設定失敗：{e}", e = e);
            return;
        }
    }
    app.host_requests
        .push(HostRequest::Remove { name: host.clone() });
    if let Some(peer) = paired {
        app.xhost.requests.push(Request::XHostPeers {
            peers_op: XHostPeersOp::Forget { host: peer },
        });
    }
    app.status = if saved {
        tr!("已從設定檔與清單移除 {host} (token 檔保留)", host = host)
    } else {
        tr!("已移除暫時遠端主機 {host}", host = host)
    };
}

/// Open the form prefilled with the host under the cursor (token left blank = keep the current one).
fn edit_selected(app: &mut App) {
    let Some(host) = selected_host(app) else {
        return;
    };
    let Some(addr) = app.hosts.get(&host).and_then(|h| h.addr.clone()) else {
        app.status = tr!("無法編輯本機 daemon");
        return;
    };
    if let Some(panel) = app.remotes_panel.as_mut() {
        panel.form = Some(AddRemoteForm {
            name: host.clone(),
            addr,
            editing: Some(host),
            ..AddRemoteForm::default()
        });
    }
}

/// `:remotes` command: no arguments opens the panel; `<name> <host:port> <token> [--save]` connects
/// directly, and `<name> <host:port>` without a token starts PAKE pairing (T162), which saves the
/// host once the code is confirmed.
///
/// Without `--save` a host added with a token is temporary (this run only). On a validation error the add form stays
/// open, prefilled, so the user can correct it.
pub(crate) fn run_command(app: &mut App, rest: &str) {
    let mut save = false;
    let args: Vec<&str> = rest
        .split_whitespace()
        .filter(|a| {
            let is_flag = matches!(*a, "--save" | "-s");
            save |= is_flag;
            !is_flag
        })
        .collect();
    let (name, addr, token) = match args.as_slice() {
        [] if !save => return open(app),
        // Without a token the host is paired by code; invalid input falls through to the form.
        [name, addr] if ertangle_daemon::config::validate_remote_entry(name, addr).is_ok() => {
            return crate::xhost::start_address_pairing(app, name, addr);
        }
        [name, addr] => (*name, *addr, ""),
        [name, addr, token] => (*name, *addr, *token),
        _ => {
            app.status = tr!(
                "用法：:remotes [<名稱> <host:port> [token]] [--save] (省略 token 時以配對碼配對)"
            );
            return;
        }
    };
    open(app);
    if let Some(panel) = app.remotes_panel.as_mut() {
        panel.form = Some(AddRemoteForm {
            name: name.to_string(),
            addr: addr.to_string(),
            token: token.to_string(),
            ..AddRemoteForm::default()
        });
    }
    submit_form(app, save);
    if app.remotes_panel.as_ref().is_some_and(|p| p.form.is_none()) {
        close(app);
    }
}

fn submit_form(app: &mut App, save: bool) {
    let Some(form) = app.remotes_panel.as_ref().and_then(|p| p.form.clone()) else {
        return;
    };
    let name = form.name.trim().to_string();
    let addr = form.addr.trim().to_string();
    let editing = form.editing.clone();
    if let Err(msg) = validate_new_remote(app, &name, &addr, editing.as_deref()) {
        app.status = msg;
        return;
    }
    let path = app.global_config_path.clone();
    let typed = Some(form.token.trim().to_string()).filter(|t| !t.is_empty());
    // Existing entry being edited: keep its token (typed value wins) and saved settings.
    let old_cfg = editing.as_deref().and_then(|old| {
        ertangle_daemon::config::Config::load_file(&path)
            .remotes
            .get(old)
            .cloned()
    });
    let token = typed.clone().or_else(|| {
        let old = editing.as_deref()?;
        app.hosts
            .get(old)
            .and_then(|h| h.token.clone())
            .or_else(|| old_cfg.as_ref().and_then(|c| c.resolve_token()))
    });
    if save {
        if let Err(msg) = persist_remote_from(&path, &name, &addr, typed.as_deref(), old_cfg) {
            app.status = msg;
            return;
        }
        if let Some(old) = editing.as_deref().filter(|old| *old != name) {
            // Renamed: drop the old saved entry (a no-op error if it was never saved).
            let _ = ertangle_daemon::config::Config::remove_remote(&path, old);
        }
    }
    if let Some(old) = &editing {
        app.host_requests
            .push(HostRequest::Remove { name: old.clone() });
        // Remove the old row now so `add_remote_host` below does not collide with the same name.
        app.hosts.remove(old);
    }
    app.add_remote_host(&name, &addr, token.clone());
    app.host_requests.push(HostRequest::Add {
        name: name.clone(),
        addr,
        token,
    });
    if let Some(panel) = app.remotes_panel.as_mut() {
        panel.form = None;
        panel.cursor = app.hosts.keys().position(|k| *k == name).unwrap_or(0);
    }
    app.status = match (editing.is_some(), save) {
        (true, true) => tr!("已更新遠端主機 {host} 並儲存到設定檔", host = name),
        (true, false) => tr!("已更新遠端主機 {host} (僅本次執行)", host = name),
        (false, true) => tr!("已新增遠端主機 {host} 並儲存到設定檔", host = name),
        (false, false) => tr!("已新增暫時遠端主機 {host} (不會寫入設定檔)", host = name),
    };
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
        KeyCode::Enter => submit_form(app, false),
        KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            submit_form(app, true);
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            form.focused_mut().push(c);
        }
        _ => {}
    }
}

/// Mouse handling while the `:remotes` panel is open: events never reach the widgets below.
/// Wheel moves the cursor, a click selects a host row, clicking outside closes the panel
/// (unless the add form is open, which only swallows events).
pub(crate) fn handle_mouse(app: &mut App, mouse: crossterm::event::MouseEvent) {
    use crossterm::event::{MouseButton, MouseEventKind};
    let count = app.hosts.len();
    let Some(panel) = app.remotes_panel.as_mut() else {
        app.mode = Mode::Normal;
        return;
    };
    if panel.form.is_some() {
        return;
    }
    if let Some(inbound) = panel.inbound.as_mut() {
        match mouse.kind {
            MouseEventKind::ScrollUp => inbound.move_cursor(false),
            MouseEventKind::ScrollDown => inbound.move_cursor(true),
            MouseEventKind::Down(MouseButton::Left) => {
                let pos = ratatui::layout::Position::new(mouse.column, mouse.row);
                if !panel.area.contains(pos) {
                    close(app);
                } else if let Some(idx) = panel.host_rows.iter().position(|y| *y == mouse.row) {
                    inbound.cursor = idx;
                }
            }
            _ => {}
        }
        return;
    }
    match mouse.kind {
        MouseEventKind::ScrollUp => panel.cursor = panel.cursor.saturating_sub(1),
        MouseEventKind::ScrollDown => {
            panel.cursor = panel.cursor.saturating_add(1).min(count.saturating_sub(1));
        }
        MouseEventKind::Down(MouseButton::Left) => {
            let pos = ratatui::layout::Position::new(mouse.column, mouse.row);
            if !panel.area.contains(pos) {
                close(app);
                return;
            }
            if let Some(idx) = panel.host_rows.iter().position(|y| *y == mouse.row) {
                panel.cursor = idx;
            }
        }
        _ => {}
    }
}

/// Insert pasted text into the focused add-remote form field; returns `false` when no form is open.
///
/// Newlines are dropped (all fields are single-line) and surrounding whitespace is trimmed so a
/// copied address or token does not carry a trailing line break.
pub(crate) fn paste(app: &mut App, text: &str) -> bool {
    let Some(form) = app.remotes_panel.as_mut().and_then(|p| p.form.as_mut()) else {
        return false;
    };
    let cleaned: String = text.trim().chars().filter(|c| !c.is_control()).collect();
    form.focused_mut().push_str(&cleaned);
    true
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
    // A pending confirmation consumes every key, including `Esc` and `Tab`.
    let confirming = panel
        .inbound
        .as_ref()
        .is_some_and(|i| i.confirm_forget.is_some());
    if !confirming {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return close(app),
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                return switch_tab(app)
            }
            _ => {}
        }
    }
    if panel.inbound.is_some() {
        return crate::peers::handle_key(app, key);
    }
    let count = app.hosts.len();
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => panel.cursor = panel.cursor.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => {
            panel.cursor = panel.cursor.saturating_add(1).min(count.saturating_sub(1));
        }
        KeyCode::Char('a') => panel.form = Some(AddRemoteForm::default()),
        KeyCode::Char('c') | KeyCode::Enter => control_selected(app, HostControl::Connect),
        KeyCode::Char('d') => control_selected(app, HostControl::Disconnect),
        KeyCode::Char('r') => control_selected(app, HostControl::Retry),
        KeyCode::Char('e') => edit_selected(app),
        KeyCode::Char('x') => forget_selected(app),
        _ => {}
    }
}

/// Short status label and color for a host row.
fn status_label(host: &crate::app::HostData, theme: &crate::theme::Theme) -> (String, Color) {
    match &host.status {
        HostStatus::Connected => (tr!("已連線"), theme.success),
        HostStatus::Disconnected => (tr!("未連線"), theme.muted),
        HostStatus::Reconnecting(_) => match host.next_retry {
            Some(at) => {
                let secs = at
                    .saturating_duration_since(std::time::Instant::now())
                    .as_secs()
                    .saturating_add(1);
                (tr!("{secs} 秒後重試", secs = secs), theme.warn)
            }
            None => (tr!("連線中"), theme.warn),
        },
    }
}

fn pad(s: &str, width: usize) -> String {
    let w = unicode_width::UnicodeWidthStr::width(s);
    format!("{s}{}", " ".repeat(width.saturating_sub(w)))
}

fn host_lines(app: &App, cursor: usize, inner_w: usize) -> (Vec<Line<'static>>, Vec<usize>) {
    let mut lines = Vec::new();
    let mut offsets = Vec::new();
    lines.push(Line::styled(
        format!(
            "  {}{}{}{}",
            pad(&tr!("名稱"), 16),
            pad(&tr!("位址"), 24),
            pad(&tr!("狀態"), 16),
            tr!("Session 數")
        ),
        Style::default().fg(app.theme.label),
    ));
    for (idx, (name, host)) in app.hosts.iter().enumerate() {
        let sel = idx == cursor;
        let base = if sel {
            Style::default()
                .fg(app.theme.badge_fg(app.theme.surface))
                .bg(app.theme.surface)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        offsets.push(lines.len());
        let (label, color) = status_label(host, &app.theme);
        let addr = host.addr.clone().unwrap_or_else(|| tr!("(本機)"));
        lines.push(Line::from(vec![
            Span::styled(if sel { "▶ " } else { "  " }, base),
            Span::styled(pad(name, 16), base.fg(app.theme.title)),
            Span::styled(pad(&addr, 24), base),
            Span::styled(pad(&label, 16), base.fg(color)),
            Span::styled(host.state.sessions.len().to_string(), base),
        ]));
        if let Some(err) = &host.last_error {
            let text =
                crate::ps::truncate_str(&tr!("錯誤：{err}", err = err), inner_w.saturating_sub(4));
            lines.push(Line::styled(
                format!("    {text}"),
                Style::default().fg(app.theme.error),
            ));
        }
    }
    (lines, offsets)
}

fn form_lines(form: &AddRemoteForm, theme: &crate::theme::Theme) -> Vec<Line<'static>> {
    let row = |label: String, value: &str, field: FormField| {
        let focused = form.field == field;
        let style = if focused {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        Line::from(vec![
            Span::styled(format!("  {}", pad(&label, 14)), style),
            Span::raw(value.to_string()),
        ])
    };
    let masked = "•".repeat(form.token.chars().count());
    vec![
        Line::raw(""),
        Line::styled(
            if form.editing.is_some() {
                tr!(" ─── 編輯遠端主機 (Token 留空沿用原值；Enter 僅限本次執行；Ctrl+S 寫入設定檔) ───")
            } else {
                tr!(" ─── 新增遠端主機 (Enter 僅限本次執行；Ctrl+S 寫入設定檔) ───")
            },
            Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
        ),
        row(tr!("名稱"), &form.name, FormField::Name),
        row(tr!("位址"), &form.addr, FormField::Addr),
        row(tr!("Token (選填)"), &masked, FormField::Token),
    ]
}

fn tab_bar(app: &App, inbound: bool) -> Line<'static> {
    let tab = |label: String, active: bool| {
        let style = if active {
            Style::default()
                .fg(app.theme.accent)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            Style::default().fg(app.theme.label)
        };
        Span::styled(label, style)
    };
    Line::from(vec![
        Span::raw("  "),
        tab(tr!("連出"), !inbound),
        Span::raw("   "),
        tab(tr!("連入"), inbound),
    ])
}

/// Render the centered `:remotes` panel.
pub(crate) fn draw(f: &mut ratatui::Frame, app: &mut App) {
    let Some(panel) = &app.remotes_panel else {
        return;
    };
    let full = f.area();
    let w = full.width.saturating_sub(6).clamp(50, 100).min(full.width);
    let inner_w = usize::from(w.saturating_sub(2));
    let (body, offsets) = match &panel.inbound {
        Some(inbound) => crate::peers::lines(app, inbound),
        None => host_lines(app, panel.cursor, inner_w),
    };
    // The tab bar sits above the body.
    let mut lines = vec![tab_bar(app, panel.inbound.is_some())];
    lines.extend(body);
    let host_offsets: Vec<usize> = offsets.iter().map(|o| o.saturating_add(1)).collect();
    let form_start = lines.len();
    let hint = match &panel.form {
        Some(form) => {
            lines.extend(form_lines(form, &app.theme));
            tr!(" Tab/↑↓ 切換欄位 · Enter 暫時新增 · Ctrl+S 新增並儲存 · Esc 取消")
        }
        None if panel.inbound.is_some() => {
            tr!(" ↑↓/j/k 移動 · v 撤銷/解除 · f 完整控制權 · n 改名 · x 忘記 · r 重新整理 · Tab 連出 · Esc/q 關閉")
        }
        None => {
            tr!(" ↑↓/j/k 移動 · c 連線 · d 中斷 · r 重試 · a 新增 · e 編輯 · x 移除 · Tab 連入 · Esc/q 關閉")
        }
    };
    lines.push(Line::raw(""));
    lines.push(Line::styled(hint, Style::default().fg(app.theme.label)));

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
    let form_cursor = panel.form.as_ref().map(|form| {
        // Form rows follow the host list, a blank line and the form title.
        let row = form_start
            .saturating_add(2)
            .saturating_add(form.field.index());
        let value_w = if form.field == FormField::Token {
            form.token.chars().count()
        } else {
            unicode_width::UnicodeWidthStr::width(form.focused_ref().as_str())
        };
        // Border (1) + indent (2) + label column (14) precede the value.
        let col = value_w.saturating_add(17);
        (col, row)
    });
    crate::draw::clear_overlay(f, area, &app.theme);
    f.render_widget(
        Paragraph::new(lines)
            .style(
                Style::default()
                    .fg(app.theme.badge_fg(app.theme.surface))
                    .bg(app.theme.surface),
            )
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(app.theme.border_focused))
                    .title(tr!(" 遠端主機 ")),
            ),
        area,
    );
    if let Some(panel) = app.remotes_panel.as_mut() {
        panel.area = area;
        panel.host_rows = host_offsets
            .iter()
            .map(|off| {
                area.y
                    .saturating_add(1)
                    .saturating_add(u16::try_from(*off).unwrap_or(u16::MAX))
            })
            .collect();
    }
    if let Some((col, row)) = form_cursor {
        let x = area
            .x
            .saturating_add(u16::try_from(col).unwrap_or(u16::MAX))
            .min(area.x + area.width.saturating_sub(2));
        let y = area
            .y
            .saturating_add(1)
            .saturating_add(u16::try_from(row).unwrap_or(u16::MAX))
            .min(area.y + area.height.saturating_sub(2));
        f.set_cursor_position((x, y));
    }
}
