//! Table of paired hosts and Web devices, shared by the `:hosts` panel and `ertangle hosts`.

use ertangle_protocol::PeerInfo;
use tr::tr;
use unicode_width::UnicodeWidthStr;

use crate::tasks::fmt_age;

/// Column headings matching [`peer_row`].
pub fn peer_header() -> [String; 7] {
    [
        tr!("名稱"),
        tr!("類型"),
        tr!("位址"),
        tr!("停用"),
        tr!("連線中"),
        tr!("最後出現"),
        tr!("配對時間"),
    ]
}

/// The cells shown for one paired host, shared by the TUI and `ertangle hosts`.
pub fn peer_row(peer: &PeerInfo, now_ms: u64) -> [String; 7] {
    let access = if peer.is_web_device() {
        tr!("Web 裝置")
    } else {
        tr!("主機")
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
            || peer.host.clone(),
            |name| format!("{name} ({})", peer.host),
        ),
        access,
        peer.addr.clone().unwrap_or_else(|| "-".to_string()),
        yes_no(peer.disabled),
        yes_no(peer.connected),
        ago(peer.last_seen_ms),
        ago(peer.paired_at),
    ]
}

/// Header and rows padded into aligned columns.
pub fn peer_table(peers: &[PeerInfo], now_ms: u64) -> Vec<String> {
    let mut rows = vec![peer_header()];
    rows.extend(peers.iter().map(|p| peer_row(p, now_ms)));
    let mut widths = [0usize; 7];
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_show_kind_state_connection_and_ages() {
        let peer = PeerInfo {
            host: "laptop".into(),
            connected: true,
            last_seen_ms: Some(1_000),
            addr: Some("10.0.0.2:7420".into()),
            ..Default::default()
        };
        let [host, access, addr, disabled, connected, seen, paired] = peer_row(&peer, 61_000);
        assert_eq!(host, "laptop");
        assert_eq!(access, tr!("主機"));
        assert_eq!(addr, "10.0.0.2:7420");
        assert_eq!(disabled, tr!("否"));
        assert_eq!(connected, tr!("是"));
        assert!(seen.contains("1m"), "{seen}");
        assert_eq!(paired, "-");
        let reverse_only = PeerInfo {
            host: "nas".into(),
            disabled: true,
            ..Default::default()
        };
        let row = peer_row(&reverse_only, 0);
        assert_eq!(
            (row[2].as_str(), row[3].as_str()),
            ("-", tr!("是").as_str())
        );
        assert_eq!(peer_table(&[peer, reverse_only], 0).len(), 3);
    }
}
