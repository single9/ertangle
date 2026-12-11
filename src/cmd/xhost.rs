//! `ertangle xhost` (T161): cross-host pairing and `[cross_host]` settings, all through the daemon.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use ertangle_core::PermissionPolicy;
use ertangle_protocol::{Frame, PeerInfo, Request, XHostConfigOp, XHostPeersOp, XHostStatus};
use tr::tr;

use super::{connect, roundtrip, session::cmd_xhost_trust};
use crate::{EncryptionArg, OnOff, PeerAction, PermArg, XhostAction};

pub(crate) fn cmd_xhost(action: XhostAction) -> Result<()> {
    match action {
        XhostAction::Status => print_config(XHostConfigOp::Status),
        XhostAction::Pair { host, addr } => cmd_pair(host, addr),
        XhostAction::Encryption { mode } => print_config(XHostConfigOp::SetRequireEncryption {
            enabled: matches!(mode, EncryptionArg::Require),
        }),
        XhostAction::Allow { path, spawn } => {
            let path = project_path(path)?;
            let ops = allow_ops(path, spawn);
            for op in ops {
                config(op)?;
            }
            print_config(XHostConfigOp::Status)
        }
        XhostAction::Deny { path } => print_config(XHostConfigOp::DenyProject {
            path: project_path(path)?,
        }),
        XhostAction::Spawn { state } => print_config(XHostConfigOp::SetAllowSpawn {
            enabled: matches!(state, OnOff::On),
        }),
        XhostAction::Perm { permission } => print_config(XHostConfigOp::SetMaxSpawnPermission {
            permission: match permission {
                PermArg::Ask => PermissionPolicy::Ask,
                PermArg::Auto => PermissionPolicy::Auto,
            },
        }),
        XhostAction::Trust { revoke } => cmd_xhost_trust(revoke),
        XhostAction::Hosts => print_peers(XHostPeersOp::List),
        XhostAction::Revoke { host } => print_peers(XHostPeersOp::Revoke { host }),
        XhostAction::Unrevoke { host } => print_peers(XHostPeersOp::Unrevoke { host }),
        XhostAction::Forget { host } => print_peers(XHostPeersOp::Forget { host }),
        XhostAction::Rename { host, new_name } => {
            print_peers(XHostPeersOp::Rename { host, new_name })
        }
        XhostAction::FullControl { state } => print_config(XHostConfigOp::SetPairFullControl {
            enabled: matches!(state, OnOff::On),
        }),
        XhostAction::Peer { host, action } => {
            let PeerAction::FullControl { state } = action;
            print_config(XHostConfigOp::SetPeerFullControl {
                host,
                enabled: matches!(state, OnOff::On),
            })
        }
    }
}

fn allow_ops(path: String, spawn: bool) -> Vec<XHostConfigOp> {
    let mut ops = vec![XHostConfigOp::AllowProject { path }];
    if spawn {
        ops.push(XHostConfigOp::SetAllowSpawn { enabled: true });
    }
    ops
}

fn config(config_op: XHostConfigOp) -> Result<XHostStatus> {
    match roundtrip(&Request::XHostConfig { config_op })? {
        Frame::XHostStatus { status } => Ok(status),
        _ => bail!(
            "{}",
            tr!("daemon 未回傳跨主機設定 (請重啟 daemon 以更新版本)")
        ),
    }
}

fn print_config(op: XHostConfigOp) -> Result<()> {
    let status = config(op)?;
    print!("{}", format_status(&status));
    Ok(())
}

fn print_peers(peers_op: XHostPeersOp) -> Result<()> {
    match roundtrip(&Request::XHostPeers { peers_op })? {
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
    let list = |items: &[String]| {
        if items.is_empty() {
            format!("  {}\n", tr!("(無)"))
        } else {
            items.iter().map(|i| format!("  {i}\n")).collect()
        }
    };
    let peers: Vec<String> = status
        .peers
        .iter()
        .map(|p| {
            let access = if p.full_control {
                tr!("完整控制權")
            } else {
                tr!("僅限轉送")
            };
            format!("{} ({access})", p.host)
        })
        .collect();
    let encryption = tr!(
        "要求加密連線：{v}",
        v = if status.require_encryption {
            "on"
        } else {
            "off"
        }
    );
    let public_key = tr!(
        "本機公鑰：{v}",
        v = status.public_key.clone().unwrap_or_else(|| tr!("(無)"))
    );
    format!(
        "{encryption}\n{public_key}\n{}\n{}\n{}\n{}\n{}{}\n{}{}\n{}",
        tr!(
            "配對授予完整控制權：{v}",
            v = if status.pair_full_control {
                "on"
            } else {
                "off"
            }
        ),
        tr!(
            "允許遠端 spawn：{v}",
            v = if status.allow_spawn { "on" } else { "off" }
        ),
        tr!(
            "遠端 spawn 權限上限：{v}",
            v = status.max_spawn_permission.id()
        ),
        tr!("允許的專案："),
        list(&status.allow_projects),
        tr!("信任主機："),
        list(&status.trusted_hosts),
        tr!("已配對金鑰："),
        list(&peers),
    )
}

/// Absolute project path: `path` resolved against the cwd, or the git toplevel of the cwd.
fn project_path(path: Option<String>) -> Result<String> {
    let cwd = std::env::current_dir().context(tr!("無法取得目前目錄"))?;
    let resolved = match path {
        Some(p) => absolute(&cwd, &p),
        None => git_toplevel(&cwd).unwrap_or(cwd),
    };
    Ok(resolved.display().to_string())
}

fn absolute(cwd: &Path, path: &str) -> PathBuf {
    let joined = cwd.join(path);
    // A project being denied may no longer exist on disk.
    std::fs::canonicalize(&joined).unwrap_or(joined)
}

fn git_toplevel(cwd: &Path) -> Option<PathBuf> {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(cwd)
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let top = String::from_utf8(out.stdout).ok()?;
    let top = top.trim_end_matches(['\n', '\r']);
    (!top.is_empty()).then(|| PathBuf::from(top))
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
            Frame::Error { message } => bail!("{message}"),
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
    use ertangle_protocol::XHostPeerStatus;

    #[test]
    fn code_must_be_six_digits() {
        assert_eq!(read_code(" 012345 \n".as_bytes()).unwrap(), "012345");
        for bad in ["", "12345\n", "1234567\n", "12a456\n"] {
            assert!(read_code(bad.as_bytes()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn allow_with_spawn_also_enables_spawning() {
        assert_eq!(allow_ops("/p".into(), false).len(), 1);
        assert_eq!(
            allow_ops("/p".into(), true).last(),
            Some(&XHostConfigOp::SetAllowSpawn { enabled: true })
        );
    }

    #[test]
    fn relative_paths_become_absolute() {
        let cwd = Path::new("/nonexistent/x");
        assert_eq!(absolute(cwd, "y"), PathBuf::from("/nonexistent/x/y"));
        assert_eq!(absolute(cwd, "/abs"), PathBuf::from("/abs"));
    }

    #[test]
    fn status_lists_every_setting() {
        let out = format_status(&XHostStatus {
            allow_spawn: true,
            allow_projects: vec!["/srv/api".into()],
            trusted_hosts: vec!["gpu".into()],
            ..Default::default()
        });
        assert!(out.contains("on") && out.contains("/srv/api") && out.contains("gpu"));
    }

    #[test]
    fn status_shows_the_access_of_each_peer() {
        let peer = |host: &str, full_control| XHostPeerStatus {
            host: host.into(),
            full_control,
        };
        let out = format_status(&XHostStatus {
            pair_full_control: true,
            peers: vec![peer("desk", true), peer("lap", false)],
            ..Default::default()
        });
        assert!(
            out.contains(&format!("desk ({})", tr!("完整控制權"))),
            "{out}"
        );
        assert!(out.contains(&format!("lap ({})", tr!("僅限轉送"))), "{out}");
    }

    #[test]
    fn peers_are_listed_as_a_table() {
        assert!(format_peers(&[], 0).contains(&tr!("尚無已配對的主機")));
        let out = format_peers(
            &[PeerInfo {
                host: "laptop".into(),
                has_token: true,
                ..Default::default()
            }],
            0,
        );
        assert_eq!(out.lines().count(), 2, "{out}");
        assert!(
            out.contains("laptop") && out.contains(&tr!("僅限轉送")),
            "{out}"
        );
    }
}
