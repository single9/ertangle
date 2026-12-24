//! Subcommand implementations (CLI definitions remain in main.rs).

pub(crate) mod autostart;
pub(crate) mod bus;
pub(crate) mod check;
mod check_lock;
pub(crate) mod clean;
pub(crate) mod completions;
pub(crate) mod cost;
pub(crate) mod daemon;
pub(crate) mod dev;
pub(crate) mod export;
pub(crate) mod helptext;
pub(crate) mod hosts;
pub(crate) mod outline;
pub(crate) mod session;
pub(crate) mod skill;
pub(crate) mod stats;
pub(crate) mod task;
pub(crate) mod update;
pub(crate) mod web;
pub(crate) mod worktree;

use anyhow::{bail, Context, Result};
use ertangle_daemon::Client;
use ertangle_protocol::{Frame, Request};
use tr::tr;

pub(crate) fn join(parts: Vec<String>) -> String {
    parts.join(" ")
}

pub(crate) fn resolve_self_session(explicit: Option<String>) -> Result<String> {
    explicit
        .or_else(|| ertangle_core::env_var("ERTANGLE_SESSION"))
        .with_context(|| tr!("請指定 --session <id> 或設定環境變數 ERTANGLE_SESSION"))
}

pub(crate) fn connect() -> Result<Client> {
    Client::connect()
        .with_context(|| tr!("無法連線 daemon (先執行 `ertangle daemon` 或用 `ertangle` 啟動)"))
}

/// Send a request and wait for the first non-Ready reply.
pub(crate) fn roundtrip(req: &Request) -> Result<Frame> {
    let mut c = connect()?;
    c.send(req)?;
    loop {
        match c.recv()? {
            Frame::Ready { .. } => continue,
            Frame::Error { message } => bail!(daemon_error(message)),
            other => return Ok(other),
        }
    }
}

/// Replaces an old daemon's parse error with what the user has to do.
pub(crate) fn daemon_error(message: String) -> String {
    let Some(version) = ertangle_daemon::query_older_daemon(&message) else {
        return message;
    };
    older_daemon_message(&version, ertangle_daemon::remote_daemon_addr().as_deref())
}

fn older_daemon_message(version: &str, remote: Option<&str>) -> String {
    match remote {
        Some(host) => tr!(
            "{host} 的 daemon 仍是 {version}，請在該主機重啟 daemon 後使用此功能",
            host = host,
            version = version
        ),
        None => tr!(
            "daemon 仍是 {version}，請執行 `ertangle restart` 重啟後使用此功能",
            version = version
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::older_daemon_message;

    #[test]
    fn a_remote_daemon_is_named_and_not_restarted_from_here() {
        let text = older_daemon_message("1.0.0", Some("box:7000"));
        assert!(
            text.contains("box:7000") && text.contains("1.0.0"),
            "{text}"
        );
        assert!(!text.contains("ertangle restart"), "{text}");
        assert!(older_daemon_message("1.0.0", None).contains("ertangle restart"));
    }
}
