//! `ertangle hosts`: pairing and management of paired hosts, all through the daemon.

use std::io::{BufRead, Write};

use anyhow::{bail, Result};
use ertangle_protocol::{Frame, PeerInfo, Request, XHostPeersOp, XHostStatus};
use tr::tr;

use super::{connect, roundtrip};
use crate::HostsAction;

pub(crate) fn cmd_hosts(action: Option<HostsAction>, json: bool) -> Result<()> {
    let print = |op| print_peers(op, json);
    match action.unwrap_or(HostsAction::List) {
        HostsAction::List => print(XHostPeersOp::List),
        HostsAction::Status => print_config(),
        HostsAction::Pair { host, addr } => cmd_pair(host, addr),
        HostsAction::Disable { host } => print(XHostPeersOp::Disable { host }),
        HostsAction::Enable { host } => print(XHostPeersOp::Enable { host }),
        HostsAction::Forget { host } => print(XHostPeersOp::Forget { host }),
        HostsAction::Rename { host, new_name } => print(XHostPeersOp::Rename { host, new_name }),
    }
}

fn print_config() -> Result<()> {
    match roundtrip(&Request::XHostConfig)? {
        Frame::XHostStatus { status } => {
            print!("{}", format_status(&status));
            Ok(())
        }
        _ => bail!(
            "{}",
            tr!("daemon 未回傳跨主機設定 (請重啟 daemon 以更新版本)")
        ),
    }
}

fn print_peers(peers_op: XHostPeersOp, json: bool) -> Result<()> {
    match roundtrip(&Request::XHostPeers { peers_op })? {
        Frame::XHostPeers { peers } if json => {
            println!("{}", serde_json::to_string_pretty(&peers)?);
            Ok(())
        }
        Frame::XHostPeers { peers } => {
            print!("{}", format_peers(&peers, ertangle_core::now_millis()));
            Ok(())
        }
        _ => bail!(
            "{}",
            tr!("daemon 未回傳跨主機設定 (請重啟 daemon 以更新版本)")
        ),
    }
}

fn format_peers(peers: &[PeerInfo], now_ms: u64) -> String {
    if peers.is_empty() {
        return format!("{}\n", tr!("尚無已配對的主機"));
    }
    ertangle_tui::peer_table(peers, now_ms)
        .into_iter()
        .map(|line| line + "\n")
        .collect()
}

fn format_status(status: &XHostStatus) -> String {
    let public_key = tr!(
        "本機公鑰：{v}",
        v = status.public_key.clone().unwrap_or_else(|| tr!("(無)"))
    );
    let devices = if status.web_devices.is_empty() {
        format!("  {}\n", tr!("(無)"))
    } else {
        status
            .web_devices
            .iter()
            .map(|d| format!("  {d}\n"))
            .collect()
    };
    format!("{public_key}\n{}\n{devices}", tr!("Web 裝置："))
}

fn pair_request(
    host: &str,
    pair_id: Option<String>,
    code: Option<String>,
    addr: Option<String>,
) -> Result<Frame> {
    let mut client = connect()?;
    client.send(&Request::XHostPair {
        host: host.to_string(),
        pair_id,
        code,
        addr,
    })?;
    loop {
        match client.recv()? {
            Frame::Error { message } => bail!(super::daemon_error(message)),
            frame @ Frame::XHostPair { .. } => return Ok(frame),
            _ => continue,
        }
    }
}

fn cmd_pair(host: String, addr: Option<String>) -> Result<()> {
    let Frame::XHostPair {
        ok,
        pair_id: Some(pair_id),
        message,
        ..
    } = pair_request(&host, None, None, addr)?
    else {
        bail!("{}", tr!("配對失敗"));
    };
    if let Some(message) = message {
        println!("{message}");
    }
    if !ok {
        bail!("{}", tr!("配對失敗"));
    }
    print!("{}", tr!("配對碼 (6 位數)："));
    std::io::stdout().flush()?;
    let code = read_code(std::io::stdin().lock())?;
    let Frame::XHostPair { ok, message, .. } =
        pair_request(&host, Some(pair_id), Some(code), None)?
    else {
        bail!("{}", tr!("配對失敗"));
    };
    let message = message.unwrap_or_else(|| tr!("配對失敗"));
    if !ok {
        bail!("{message}");
    }
    println!("{message}");
    Ok(())
}

fn read_code(mut input: impl BufRead) -> Result<String> {
    let mut line = String::new();
    input.read_line(&mut line)?;
    let code = line.trim();
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        bail!("{}", tr!("配對碼是 6 位數字"));
    }
    Ok(code.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_must_be_six_digits() {
        assert_eq!(read_code(" 012345 \n".as_bytes()).unwrap(), "012345");
        for bad in ["", "12345\n", "1234567\n", "12a456\n"] {
            assert!(read_code(bad.as_bytes()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn status_shows_key_and_devices() {
        let out = format_status(&XHostStatus {
            public_key: Some("KEY".into()),
            web_devices: vec!["phone".into()],
        });
        assert!(out.contains("KEY") && out.contains("phone"), "{out}");
    }

    #[test]
    fn peers_are_listed_as_a_table() {
        assert!(format_peers(&[], 0).contains(&tr!("尚無已配對的主機")));
        let out = format_peers(
            &[PeerInfo {
                host: "laptop".into(),
                ..Default::default()
            }],
            0,
        );
        assert_eq!(out.lines().count(), 2, "{out}");
        assert!(out.contains("laptop"), "{out}");
    }
}
