//! `ertangle web`: one-time pairing links and paired Web devices (T176).

use anyhow::{bail, Result};
use ertangle_protocol::{Frame, PeerInfo, Request, XHostPeersOp};
use tr::tr;

use super::roundtrip;
use crate::WebAction;

fn outdated() -> String {
    tr!("daemon 回應無法辨識 (請重啟 daemon 以更新版本)")
}

fn devices(peers: Vec<PeerInfo>) -> Vec<PeerInfo> {
    peers.into_iter().filter(PeerInfo::is_web_device).collect()
}

pub(crate) fn cmd_web(action: WebAction) -> Result<()> {
    match action {
        WebAction::Qr => match roundtrip(&Request::WebPairLink)? {
            Frame::WebPairLink { url } => {
                if let Some(qr) = ertangle_daemon::web::qr::QrCode::encode(&url) {
                    print!("{}", qr.render_terminal());
                }
                println!("{url}");
                println!("{}", tr!("此連結限用一次，5 分鐘內有效"));
                Ok(())
            }
            _ => bail!("{}", outdated()),
        },
        WebAction::Devices => match roundtrip(&Request::XHostPeers {
            peers_op: XHostPeersOp::List,
        })? {
            Frame::XHostPeers { peers } => {
                let devices = devices(peers);
                if devices.is_empty() {
                    println!("{}", tr!("尚無已配對的 Web 裝置"));
                }
                for line in ertangle_tui::peer_table(&devices, ertangle_core::now_millis())
                    .into_iter()
                    .filter(|_| !devices.is_empty())
                {
                    println!("{line}");
                }
                Ok(())
            }
            _ => bail!("{}", outdated()),
        },
        WebAction::Revoke { target } => match roundtrip(&Request::WebRevoke { target })? {
            Frame::Ok { note } => {
                if let Some(note) = note {
                    println!("{note}");
                }
                Ok(())
            }
            _ => bail!("{}", outdated()),
        },
    }
}
