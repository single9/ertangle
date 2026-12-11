//! 「連入」 tab of the `:remotes` panel (T165): paired hosts and the operations on them.

use crossterm::event::{KeyCode, KeyEvent};
use ertangle_protocol::{PeerInfo, Request, XHostConfigOp, XHostPeersOp};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use tr::tr;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, Mode};
use crate::tasks::fmt_age;

/// State of the 「連入」 tab.
#[derive(Debug, Clone, Default)]
pub(crate) struct Inbound {
    /// `None` until the daemon answers.
    pub(crate) peers: Option<Vec<PeerInfo>>,
    pub(crate) cursor: usize,
    /// Host awaiting the user's confirmation to be forgotten.
    pub(crate) confirm_forget: Option<String>,
}

impl Inbound {
    fn selected(&self) -> Option<&PeerInfo> {
        self.peers.as_ref()?.get(self.cursor)
    }

    pub(crate) fn move_cursor(&mut self, down: bool) {
        let count = self.peers.as_ref().map_or(0, Vec::len);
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

pub(crate) fn refresh(app: &mut App) {
    request(app, XHostPeersOp::List);
}

/// Handle `Frame::XHostPeers`.
pub(crate) fn on_peers(app: &mut App, peers: Vec<PeerInfo>) {
    let Some(inbound) = app.remotes_panel.as_mut().and_then(|p| p.inbound.as_mut()) else {
        return;
    };
    inbound.cursor = inbound.cursor.min(peers.len().saturating_sub(1));
    inbound.peers = Some(peers);
}

/// Handle a key on the 「連入」 tab; `Esc` and tab switching are handled by the panel.
pub(crate) fn handle_key(app: &mut App, key: KeyEvent) {
    let Some(inbound) = app.remotes_panel.as_mut().and_then(|p| p.inbound.as_mut()) else {
        return;
    };
    if let Some(host) = inbound.confirm_forget.take() {
        if matches!(key.code, KeyCode::Char('y' | 'Y')) {
            request(app, XHostPeersOp::Forget { host });
        }
        return;
    }
    let selected = inbound.selected().cloned();
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => inbound.move_cursor(false),
        KeyCode::Down | KeyCode::Char('j') => inbound.move_cursor(true),
        KeyCode::Char('r') => refresh(app),
        KeyCode::Char('v') => {
            if let Some(peer) = selected {
                let host = peer.host;
                request(
                    app,
                    if peer.revoked {
                        XHostPeersOp::Unrevoke { host }
                    } else {
                        XHostPeersOp::Revoke { host }
                    },
                );
            }
        }
        KeyCode::Char('f') => {
            if let Some(peer) = selected {
                toggle_full_control(app, peer);
            }
        }
        KeyCode::Char('x') => inbound.confirm_forget = selected.map(|p| p.host),
        KeyCode::Char('n') => {
            if let Some(peer) = selected.filter(|p| !p.is_web_device()) {
                prefill_rename(app, &peer.host);
            }
        }
        _ => {}
    }
}

/// Closes the panel with the rename command typed up to the new name.
fn prefill_rename(app: &mut App, host: &str) {
    app.remotes_panel = None;
    app.mode = Mode::Command;
    app.input = format!("xhost rename {host} ");
    app.input_cursor = app.input.chars().count();
}

fn toggle_full_control(app: &mut App, peer: PeerInfo) {
    if peer.is_web_device() {
        app.status = tr!("Web 裝置固定擁有完整控制權，要收回請撤銷");
        return;
    }
    if !peer.has_token {
        app.status = tr!(
            "主機「{host}」使用共用 token，沒有可調整的控制權",
            host = peer.host
        );
        return;
    }
    app.xhost.requests.push(Request::XHostConfig {
        config_op: XHostConfigOp::SetPeerFullControl {
            host: peer.host,
            enabled: !peer.full_control,
        },
    });
    refresh(app);
}

/// Column headings matching [`peer_row`].
pub fn peer_header() -> [String; 6] {
    [
        tr!("名稱"),
        tr!("權限"),
        tr!("撤銷"),
        tr!("連線中"),
        tr!("最後出現"),
        tr!("配對時間"),
    ]
}

/// The cells shown for one paired host, shared by the TUI and `ertangle xhost hosts`.
pub fn peer_row(peer: &PeerInfo, now_ms: u64) -> [String; 6] {
    let access = if peer.is_web_device() {
        tr!("Web 裝置")
    } else if !peer.has_token {
        tr!("共用 token")
    } else if peer.full_control {
        tr!("完整控制權")
    } else {
        tr!("僅限轉送")
    };
    let yes_no = |v: bool| if v { tr!("是") } else { tr!("否") };
    let ago = |at: Option<u64>| {
        at.map_or_else(
            || "-".to_string(),
            |at| tr!("{age} 前", age = fmt_age(now_ms, at)),
        )
    };
    [
        peer.name.as_ref().map_or_else(
            || match peer.announced_name.as_deref() {
                Some(announced) if announced != peer.host => {
                    tr!("{host} (自稱 {name})", host = peer.host, name = announced)
                }
                _ => peer.host.clone(),
            },
            |name| format!("{name} ({})", peer.host),
        ),
        access,
        yes_no(peer.revoked),
        yes_no(peer.connected),
        ago(peer.last_seen_ms),
        ago(peer.paired_at),
    ]
}

/// Header and rows padded into aligned columns.
pub fn peer_table(peers: &[PeerInfo], now_ms: u64) -> Vec<String> {
    let mut rows = vec![peer_header()];
    rows.extend(peers.iter().map(|p| peer_row(p, now_ms)));
    let mut widths = [0usize; 6];
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.width());
        }
    }
    rows.iter()
        .map(|row| {
            row.iter()
                .zip(widths)
                .map(|(cell, width)| {
                    let pad = width.saturating_sub(cell.width()).saturating_add(2);
                    format!("{cell}{}", " ".repeat(pad))
                })
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect()
}

/// Panel lines of the tab and the line offset of each host row.
pub(crate) fn lines(app: &App, inbound: &Inbound) -> (Vec<Line<'static>>, Vec<usize>) {
    let note =
        |text: String| Line::styled(format!("  {text}"), Style::default().fg(app.theme.label));
    let Some(peers) = inbound.peers.as_deref() else {
        return (vec![note(tr!("載入中…"))], Vec::new());
    };
    if peers.is_empty() {
        return (vec![note(tr!("尚無已配對的主機"))], Vec::new());
    }
    let mut table = peer_table(peers, ertangle_core::now_millis()).into_iter();
    let mut lines = vec![note(table.next().unwrap_or_default())];
    let mut offsets = Vec::new();
    for (idx, row) in table.enumerate() {
        let selected = idx == inbound.cursor;
        let style = if selected {
            Style::default()
                .fg(app.theme.badge_fg(app.theme.surface))
                .bg(app.theme.surface)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        offsets.push(lines.len());
        lines.push(Line::from(vec![Span::styled(
            format!("{}{row}", if selected { "▶ " } else { "  " }),
            style,
        )]));
    }
    if let Some(host) = &inbound.confirm_forget {
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            format!(
                "  {}",
                tr!(
                    "忘記主機「{host}」？它的金鑰會被刪除，必須重新配對。按 y 確認，其他鍵取消",
                    host = host
                )
            ),
            Style::default()
                .fg(app.theme.warn)
                .add_modifier(Modifier::BOLD),
        ));
    }
    (lines, offsets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_show_access_revocation_connection_and_ages() {
        let peer = PeerInfo {
            host: "laptop".into(),
            full_control: true,
            has_token: true,
            connected: true,
            last_seen_ms: Some(1_000),
            ..Default::default()
        };
        let [host, access, revoked, connected, seen, paired] = peer_row(&peer, 61_000);
        assert_eq!(host, "laptop");
        assert_eq!(access, tr!("完整控制權"));
        assert_eq!(revoked, tr!("否"));
        assert_eq!(connected, tr!("是"));
        assert!(seen.contains("1m"), "{seen}");
        assert_eq!(paired, "-");
        let shared = PeerInfo {
            host: "nas".into(),
            revoked: true,
            ..Default::default()
        };
        assert_eq!(peer_row(&shared, 0)[1], tr!("共用 token"));
        assert_eq!(peer_table(&[peer, shared], 0).len(), 3);
    }
}
