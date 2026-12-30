//! `:hosts` panel: the paired hosts (connect, disconnect, pair, rename, enable / disable,
//! forget) and the paired Web devices. Every change to the host records goes through the local
//! daemon; the TUI only dials the hosts and shows them.

use crossterm::event::{KeyCode, KeyEvent};
use ertangle_protocol::{PeerInfo, Request, XHostPeersOp};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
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
    /// Stop and forget a host's connection thread and row.
    Remove {
        name: String,
    },
}

/// Field focused in the pairing form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum FormField {
    #[default]
    Name,
    Addr,
}

impl FormField {
    fn toggle(self) -> Self {
        match self {
            FormField::Name => FormField::Addr,
            FormField::Addr => FormField::Name,
        }
    }

    fn index(self) -> usize {
        match self {
            FormField::Name => 0,
            FormField::Addr => 1,
        }
    }
}

/// In-progress "pair with a host" form.
#[derive(Debug, Clone, Default)]
pub(crate) struct PairForm {
    pub(crate) name: String,
    pub(crate) addr: String,
    pub(crate) field: FormField,
}

impl PairForm {
    fn focused_ref(&self) -> &String {
        match self.field {
            FormField::Name => &self.name,
            FormField::Addr => &self.addr,
        }
    }

    fn focused_mut(&mut self) -> &mut String {
        match self.field {
            FormField::Name => &mut self.name,
            FormField::Addr => &mut self.addr,
        }
    }
}

/// `:hosts` panel state.
#[derive(Debug, Clone, Default)]
pub(crate) struct HostsPanel {
    /// Panel rectangle from the last draw (for mouse hit-testing).
    pub(crate) area: ratatui::layout::Rect,
    /// Absolute screen row of each entry from the last draw.
    pub(crate) host_rows: Vec<u16>,
    pub(crate) cursor: usize,
    pub(crate) form: Option<PairForm>,
    /// `true` while the Web devices tab is shown.
    pub(crate) devices: bool,
    /// Paired hosts and devices as last reported by the daemon; `None` until it answers.
    pub(crate) peers: Option<Vec<PeerInfo>>,
    /// Host awaiting the user's confirmation to be forgotten.
    pub(crate) confirm_forget: Option<String>,
}

impl HostsPanel {
    /// The entries of the shown tab.
    pub(crate) fn visible(&self) -> Vec<&PeerInfo> {
        self.peers
            .iter()
            .flatten()
            .filter(|p| p.is_web_device() == self.devices)
            .collect()
    }

    /// Keys for the status line. Keys that would do nothing on the selected row are left out.
    pub(crate) fn hints(&self, app: &App) -> Vec<String> {
        if self.confirm_forget.is_some() {
            return vec![tr!("y 確認"), tr!("其他鍵取消")];
        }
        if self.form.is_some() {
            return vec![
                tr!("Enter 開始配對"),
                tr!("Esc 取消"),
                tr!("Tab/↑↓ 切換欄位"),
            ];
        }
        let selected = self.selected();
        let mut hints = vec![tr!("Esc 關閉")];
        if let Some(peer) = selected.as_ref().filter(|_| !self.devices) {
            match app.hosts.get(&peer.host).map(|h| &h.status) {
                Some(HostStatus::Connected) => hints.push(tr!("d 中斷")),
                Some(HostStatus::Reconnecting(_)) => {
                    hints.extend([tr!("r 重試"), tr!("d 中斷")]);
                }
                Some(HostStatus::Disconnected) => hints.push(tr!("c 連線")),
                None => {}
            }
        }
        if !self.devices {
            hints.push(tr!("a 配對"));
        }
        hints.push(if self.devices {
            tr!("Tab 主機")
        } else {
            tr!("Tab Web")
        });
        if let Some(peer) = selected {
            hints.push(match (self.devices, peer.disabled) {
                (true, false) => tr!("v 撤銷"),
                (true, true) => tr!("v 解除"),
                (false, false) => tr!("v 停用"),
                (false, true) => tr!("v 啟用"),
            });
            if !self.devices {
                hints.push(tr!("n 改名"));
            }
            hints.push(tr!("x 忘記"));
        }
        if self.devices {
            hints.push(tr!("R 重新整理"));
        }
        // Last, as the arrows go without saying.
        if self.visible().len() > 1 {
            hints.push(tr!("↑↓ 選"));
        }
        hints
    }

    fn selected(&self) -> Option<PeerInfo> {
        self.visible().get(self.cursor).map(|p| (*p).clone())
    }

    fn move_cursor(&mut self, down: bool) {
        let count = self.visible().len();
        self.cursor = if down {
            self.cursor.saturating_add(1).min(count.saturating_sub(1))
        } else {
            self.cursor.saturating_sub(1)
        };
    }
}

fn request(app: &mut App, peers_op: XHostPeersOp) {
    app.xhost.requests.push(Request::XHostPeers { peers_op });
}

/// Asks the daemon for the paired hosts.
pub(crate) fn refresh(app: &mut App) {
    request(app, XHostPeersOp::List);
}

/// Handle `Frame::XHostPeers`.
pub(crate) fn on_peers(app: &mut App, peers: Vec<PeerInfo>) {
    let Some(panel) = app.hosts_panel.as_mut() else {
        return;
    };
    panel.peers = Some(peers);
    panel.cursor = panel.cursor.min(panel.visible().len().saturating_sub(1));
}

/// Open the `:hosts` panel.
pub(crate) fn open(app: &mut App) {
    app.mode = Mode::Hosts;
    app.hosts_panel = Some(HostsPanel::default());
    refresh(app);
}

/// Switch between the hosts and Web devices tabs.
fn switch_tab(app: &mut App) {
    if let Some(panel) = app.hosts_panel.as_mut() {
        panel.devices = !panel.devices;
        panel.cursor = 0;
    }
}

fn close(app: &mut App) {
    app.mode = Mode::Normal;
    app.hosts_panel = None;
}

/// Queue a lifecycle command for the host under the cursor.
fn control_selected(app: &mut App, ctl: HostControl) {
    let Some(host) = app.hosts_panel.as_ref().and_then(HostsPanel::selected) else {
        return;
    };
    let host = host.host;
    if !app.hosts.contains_key(&host) {
        app.status = tr!("主機 {host} 沒有可連線的位址，或已停用", host = host);
        return;
    }
    app.status = match ctl {
        HostControl::Connect => tr!("正在連線 {host}…", host = host),
        HostControl::Disconnect => tr!("已中斷 {host} 的連線", host = host),
        HostControl::Retry => tr!("立即重試連線 {host}…", host = host),
    };
    app.host_requests.push(HostRequest::Control { host, ctl });
}

/// Shows and connects a host the daemon just paired, replacing any earlier row of the same
/// name so the new token takes effect.
pub(crate) fn connect_paired_host(app: &mut App, name: &str) {
    let saved = ertangle_daemon::config::Config::load_file(&app.global_config_path)
        .hosts
        .get(name)
        .cloned();
    let Some(cfg) = saved.filter(crate::hosts::is_viewable) else {
        return;
    };
    let token = cfg.resolve_token();
    if app.hosts.contains_key(name) {
        app.host_requests.push(HostRequest::Remove {
            name: name.to_string(),
        });
        app.hosts.remove(name);
    }
    app.add_remote_host(name, &cfg.addr);
    app.host_requests.push(HostRequest::Add {
        name: name.to_string(),
        addr: cfg.addr,
        token,
    });
}

/// Enables or disables the selected entry; a disabled host also loses its TUI connection.
fn toggle_selected(app: &mut App) {
    let Some(peer) = app.hosts_panel.as_ref().and_then(HostsPanel::selected) else {
        return;
    };
    let host = peer.host;
    if peer.disabled {
        request(app, XHostPeersOp::Enable { host: host.clone() });
        if let Some(cfg) = ertangle_daemon::config::Config::load_file(&app.global_config_path)
            .hosts
            .get(&host)
            .cloned()
            .filter(|c| !c.addr.is_empty() || c.public_key.is_some())
        {
            let token = cfg.resolve_token();
            if !app.hosts.contains_key(&host) {
                app.add_remote_host(&host, &cfg.addr);
                app.host_requests.push(HostRequest::Add {
                    name: host.clone(),
                    addr: cfg.addr,
                    token,
                });
            }
        }
        app.status = tr!("已啟用 {host}", host = host);
    } else {
        request(app, XHostPeersOp::Disable { host: host.clone() });
        if app.hosts.contains_key(&host) {
            app.host_requests
                .push(HostRequest::Remove { name: host.clone() });
        }
        app.status = tr!("已停用 {host}", host = host);
    }
}

/// Forgets the confirmed host: the daemon deletes its record and key and closes both directions.
fn forget(app: &mut App, host: String) {
    let is_device = app.hosts_panel.as_ref().is_some_and(|p| p.devices);
    if !is_device && app.hosts.contains_key(&host) {
        app.host_requests
            .push(HostRequest::Remove { name: host.clone() });
    }
    app.status = tr!("已忘記 {host} (需重新配對)", host = host);
    request(app, XHostPeersOp::Forget { host });
}

/// Closes the panel with the rename command typed up to the new name.
fn prefill_rename(app: &mut App, host: &str) {
    app.hosts_panel = None;
    app.open_command_line(format!("hosts rename {host} "));
}

/// Starts pairing from the form; the code prompt follows once the host answers.
fn submit_form(app: &mut App) {
    let Some(form) = app.hosts_panel.as_ref().and_then(|p| p.form.clone()) else {
        return;
    };
    let (name, addr) = (form.name.trim(), form.addr.trim());
    let checked = ertangle_daemon::config::validate_host_name(name)
        .and_then(|()| ertangle_daemon::config::validate_addr(addr));
    if let Err(msg) = checked {
        app.status = msg;
        return;
    }
    if app.hosts.contains_key(name) {
        app.status = tr!("主機 {host} 已存在", host = name);
        return;
    }
    crate::xhost::start_address_pairing(app, name, addr);
    close(app);
}

/// `:hosts` with no arguments opens the panel.
pub(crate) fn run_command(app: &mut App) {
    open(app);
}

fn handle_form_key(app: &mut App, key: KeyEvent) {
    let Some(form) = app.hosts_panel.as_mut().and_then(|p| p.form.as_mut()) else {
        return;
    };
    match key.code {
        KeyCode::Esc => {
            if let Some(panel) = app.hosts_panel.as_mut() {
                panel.form = None;
            }
        }
        KeyCode::Tab | KeyCode::BackTab | KeyCode::Down | KeyCode::Up => {
            form.field = form.field.toggle();
        }
        KeyCode::Backspace => {
            form.focused_mut().pop();
        }
        KeyCode::Enter => submit_form(app),
        KeyCode::Char(c)
            if !key
                .modifiers
                .contains(crossterm::event::KeyModifiers::CONTROL) =>
        {
            form.focused_mut().push(c);
        }
        _ => {}
    }
}

/// Mouse handling while the `:hosts` panel is open: events never reach the widgets below.
/// Wheel moves the cursor, a click selects a row, clicking outside closes the panel
/// (unless the pairing form is open, which only swallows events).
pub(crate) fn handle_mouse(app: &mut App, mouse: crossterm::event::MouseEvent) {
    use crossterm::event::{MouseButton, MouseEventKind};
    let Some(panel) = app.hosts_panel.as_mut() else {
        app.mode = Mode::Normal;
        return;
    };
    if panel.form.is_some() {
        return;
    }
    match mouse.kind {
        MouseEventKind::ScrollUp => panel.move_cursor(false),
        MouseEventKind::ScrollDown => panel.move_cursor(true),
        MouseEventKind::Down(MouseButton::Left) => {
            let pos = ratatui::layout::Position::new(mouse.column, mouse.row);
            if !panel.area.contains(pos) {
                close(app);
            } else if let Some(idx) = panel.host_rows.iter().position(|y| *y == mouse.row) {
                panel.cursor = idx;
            }
        }
        _ => {}
    }
}

/// Insert pasted text into the focused pairing form field; returns `false` when no form is open.
///
/// Newlines are dropped (all fields are single-line) and surrounding whitespace is trimmed so a
/// copied address does not carry a trailing line break.
pub(crate) fn paste(app: &mut App, text: &str) -> bool {
    let Some(form) = app.hosts_panel.as_mut().and_then(|p| p.form.as_mut()) else {
        return false;
    };
    let cleaned: String = text.trim().chars().filter(|c| !c.is_control()).collect();
    form.focused_mut().push_str(&cleaned);
    true
}

/// Handle a key while the `:hosts` panel is open.
pub(crate) fn handle_key(app: &mut App, key: KeyEvent) {
    let Some(panel) = app.hosts_panel.as_mut() else {
        app.mode = Mode::Normal;
        return;
    };
    if panel.form.is_some() {
        handle_form_key(app, key);
        return;
    }
    // A pending confirmation consumes every key, including `Esc` and `Tab`.
    if let Some(host) = panel.confirm_forget.take() {
        if matches!(key.code, KeyCode::Char('y' | 'Y')) {
            forget(app, host);
        }
        return;
    }
    let devices = panel.devices;
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => close(app),
        KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => switch_tab(app),
        // The numbers shown on the tabs.
        KeyCode::Char('1') if devices => switch_tab(app),
        KeyCode::Char('2') if !devices => switch_tab(app),
        KeyCode::Up | KeyCode::Char('k') => panel.move_cursor(false),
        KeyCode::Down | KeyCode::Char('j') => panel.move_cursor(true),
        KeyCode::Char('v') => toggle_selected(app),
        KeyCode::Char('x') => {
            panel.confirm_forget = panel.selected().map(|p| p.host);
        }
        KeyCode::Char('R') => refresh(app),
        KeyCode::Char('c') | KeyCode::Enter if !devices => {
            control_selected(app, HostControl::Connect);
        }
        KeyCode::Char('d') if !devices => control_selected(app, HostControl::Disconnect),
        KeyCode::Char('r') if !devices => control_selected(app, HostControl::Retry),
        KeyCode::Char('a') if !devices => panel.form = Some(PairForm::default()),
        KeyCode::Char('n') if !devices => {
            if let Some(peer) = panel.selected() {
                prefill_rename(app, &peer.host);
            }
        }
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

/// Selection style of the row at `idx`.
fn row_style(app: &App, selected: bool) -> Style {
    if selected {
        app.theme.selection()
    } else {
        Style::default()
    }
}

/// State text and color of a paired host: disabled, else the TUI's own connection, else
/// whether the host is connected to this daemon.
fn peer_state(app: &App, peer: &PeerInfo) -> (String, Color) {
    if peer.disabled {
        return (tr!("已停用"), app.theme.muted);
    }
    match app.hosts.get(&peer.host) {
        Some(host) => status_label(host, &app.theme),
        None if peer.connected => (tr!("已連入"), app.theme.success),
        None => (tr!("未連線"), app.theme.muted),
    }
}

/// Lines of the hosts tab and the line offset of each row.
fn host_lines(app: &App, panel: &HostsPanel, inner_w: usize) -> (Vec<Line<'static>>, Vec<usize>) {
    let note =
        |text: String| Line::styled(format!("  {text}"), Style::default().fg(app.theme.label));
    let mut lines = Vec::new();
    let mut offsets = Vec::new();
    let Some(_) = panel.peers else {
        return (vec![note(tr!("載入中…"))], offsets);
    };
    let peers = panel.visible();
    if peers.is_empty() {
        return (
            vec![note(tr!("尚無已配對的主機。按 a 開始配對。"))],
            offsets,
        );
    }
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
    for (idx, peer) in peers.iter().enumerate() {
        let sel = idx == panel.cursor;
        let base = row_style(app, sel);
        offsets.push(lines.len());
        let (label, color) = peer_state(app, peer);
        let addr = peer.addr.clone().unwrap_or_else(|| tr!("(僅反向連線)"));
        let sessions = app
            .hosts
            .get(&peer.host)
            .map_or_else(String::new, |h| h.state.sessions.len().to_string());
        lines.push(Line::from(vec![
            Span::styled(if sel { "▌ " } else { "  " }, base),
            Span::styled(pad(&peer.host, 16), base.fg(app.theme.title)),
            Span::styled(pad(&addr, 24), base),
            Span::styled(pad(&label, 16), base.fg(color)),
            Span::styled(sessions, base),
        ]));
        if let Some(err) = app
            .hosts
            .get(&peer.host)
            .and_then(|h| h.last_error.as_ref())
        {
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

/// Lines of the Web devices tab and the line offset of each row.
fn device_lines(app: &App, panel: &HostsPanel) -> (Vec<Line<'static>>, Vec<usize>) {
    let note =
        |text: String| Line::styled(format!("  {text}"), Style::default().fg(app.theme.label));
    let Some(_) = panel.peers else {
        return (vec![note(tr!("載入中…"))], Vec::new());
    };
    let devices: Vec<PeerInfo> = panel.visible().into_iter().cloned().collect();
    if devices.is_empty() {
        return (vec![note(tr!("尚無已配對的 Web 裝置"))], Vec::new());
    }
    let mut table =
        crate::host_table::peer_table(&devices, ertangle_core::now_millis()).into_iter();
    let mut lines = vec![note(table.next().unwrap_or_default())];
    let mut offsets = Vec::new();
    for (idx, row) in table.enumerate() {
        let selected = idx == panel.cursor;
        offsets.push(lines.len());
        lines.push(Line::from(vec![Span::styled(
            format!("{}{row}", if selected { "▌ " } else { "  " }),
            row_style(app, selected),
        )]));
    }
    (lines, offsets)
}

fn form_lines(form: &PairForm, theme: &crate::theme::Theme) -> Vec<Line<'static>> {
    let row = |label: String, value: &str, field: FormField| {
        let style = if form.field == field {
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
    vec![
        Line::raw(""),
        Line::styled(
            tr!(" ─── 與主機配對 (對端需已啟用遠端監聽；之後在對端畫面讀取 6 位數配對碼) ───"),
            Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
        ),
        row(tr!("名稱"), &form.name, FormField::Name),
        row(tr!("位址 host:port"), &form.addr, FormField::Addr),
    ]
}

/// The two tab rows, in the style every overlay with tabs uses.
fn tab_rows(app: &App, devices: bool, width: u16) -> [Line<'static>; 2] {
    let (tabs, underline) = crate::draw::underline_tab_rows(
        &[tr!("主機"), tr!("Web 裝置")],
        usize::from(devices),
        Rect::new(0, 0, width, 2),
        0,
        &app.theme,
        None,
    );
    [tabs, underline]
}

/// Render the centered `:hosts` panel.
pub(crate) fn draw(f: &mut ratatui::Frame, app: &mut App) {
    let Some(panel) = &app.hosts_panel else {
        return;
    };
    let full = crate::draw::overlay_bounds(f.area());
    let w = full.width.saturating_sub(6).clamp(50, 100).min(full.width);
    let inner_w = usize::from(w.saturating_sub(2));
    let (body, offsets) = if panel.devices {
        device_lines(app, panel)
    } else {
        host_lines(app, panel, inner_w)
    };
    // The tabs sit above the body.
    let mut lines = tab_rows(app, panel.devices, w.saturating_sub(2)).to_vec();
    lines.extend(body);
    let host_offsets: Vec<usize> = offsets.iter().map(|o| o.saturating_add(2)).collect();
    let form_start = lines.len();
    if let Some(form) = &panel.form {
        lines.extend(form_lines(form, &app.theme));
    }
    if let Some(host) = &panel.confirm_forget {
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            format!(
                "  {}",
                tr!(
                    "忘記「{host}」？它的金鑰會被刪除，必須重新配對。按 y 確認，其他鍵取消",
                    host = host
                )
            ),
            Style::default()
                .fg(app.theme.warn)
                .add_modifier(Modifier::BOLD),
        ));
    }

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
        // Form rows follow the list, a blank line and the form title.
        let row = form_start
            .saturating_add(2)
            .saturating_add(form.field.index());
        // Border (1) + indent (2) + label column (14) precede the value.
        let value_w = unicode_width::UnicodeWidthStr::width(form.focused_ref().as_str());
        (value_w.saturating_add(17), row)
    });
    crate::draw::clear_overlay(f, area, &app.theme);
    f.render_widget(
        Paragraph::new(lines).block(crate::ui::overlay_block(
            &app.theme,
            format!(" {} ", tr!("連線")),
        )),
        area,
    );
    if let Some(panel) = app.hosts_panel.as_mut() {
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
