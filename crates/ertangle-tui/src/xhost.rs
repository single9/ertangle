//! `:hosts` subcommands, the pairing-code prompt and the cross-host status.
//!
//! Every change goes through the local daemon (`XHostConfig` / `XHostPair` / `XHostPeers`);
//! the TUI never edits `[hosts]` itself.

use ertangle_protocol::{Request, XHostPeersOp, XHostStatus};
use tr::tr;

use crate::app::{App, Mode};
use crate::hosts::HostRouter;

/// Client-side cross-host state.
#[derive(Debug, Default)]
pub(crate) struct XHostUi {
    /// Last cross-host status reported by the local daemon.
    pub status: Option<XHostStatus>,
    /// Set when something needs a fresh `Status` request (the main loop owns the writer).
    pub refresh: bool,
    /// Daemon requests queued by panels that have no writer.
    pub(crate) requests: Vec<Request>,
    /// Host we asked to pair with, waiting for its `pair_id`.
    pub(crate) pairing: Option<String>,
    /// `(name, host:port)` of a PAKE pairing  still to be sent to the local daemon.
    pub begin: Option<(String, String)>,
    /// Pairing waiting for the input box to become free.
    ready: Option<PairPrompt>,
    /// Pairing whose code is being typed (`Mode::PairCode`).
    active: Option<PairPrompt>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PairPrompt {
    pub host: String,
    pub pair_id: String,
}

/// Parsed `:hosts` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HostsCmd {
    Panel,
    Status,
    Pair { host: String, addr: Option<String> },
    Rename { host: String, new_name: String },
    Enable { host: String },
    Disable { host: String },
    Forget { host: String },
}

pub(crate) fn usage() -> String {
    tr!("用法：:hosts [status | pair <主機> [host:port] | rename <主機> <新名稱> | enable|disable|forget <主機>]")
}

/// Parse the arguments of `:hosts`.
pub(crate) fn parse(rest: &str) -> Result<HostsCmd, String> {
    let mut words = rest.split_whitespace();
    let Some(sub) = words.next() else {
        return Ok(HostsCmd::Panel);
    };
    let args: Vec<String> = words.map(str::to_string).collect();
    let one = |args: &[String]| match args {
        [host] => Some(host.clone()),
        _ => None,
    };
    let parsed = match (sub, args.as_slice()) {
        ("status", []) => Some(HostsCmd::Status),
        ("pair", [host]) => Some(HostsCmd::Pair {
            host: host.clone(),
            addr: None,
        }),
        ("pair", [host, addr]) => Some(HostsCmd::Pair {
            host: host.clone(),
            addr: Some(addr.clone()),
        }),
        ("rename", [host, new_name]) => Some(HostsCmd::Rename {
            host: host.clone(),
            new_name: new_name.clone(),
        }),
        ("enable", args) => one(args).map(|host| HostsCmd::Enable { host }),
        ("disable", args) => one(args).map(|host| HostsCmd::Disable { host }),
        ("forget", args) => one(args).map(|host| HostsCmd::Forget { host }),
        _ => None,
    };
    parsed.ok_or_else(usage)
}

fn config(writer: &mut HostRouter) -> anyhow::Result<()> {
    writer.send(&Request::XHostConfig)
}

pub(crate) fn run_command(
    app: &mut App,
    writer: &mut HostRouter,
    rest: &str,
) -> anyhow::Result<()> {
    let cmd = match parse(rest) {
        Ok(cmd) => cmd,
        Err(msg) => {
            app.status = msg;
            return Ok(());
        }
    };
    match cmd {
        HostsCmd::Panel => crate::host_panel::run_command(app),
        HostsCmd::Status => {
            crate::settings::open_cross_host(app);
            app.xhost.refresh = true;
        }
        HostsCmd::Pair {
            host,
            addr: Some(addr),
        } => {
            if let Err(msg) = ertangle_daemon::config::validate_host_name(&host)
                .and_then(|()| ertangle_daemon::config::validate_addr(&addr))
            {
                app.status = msg;
                return Ok(());
            }
            start_address_pairing(app, &host, &addr);
        }
        HostsCmd::Pair { host, addr: None } => {
            writer.send(&Request::XHostPair {
                host: host.clone(),
                pair_id: None,
                code: None,
                addr: None,
            })?;
            app.status = tr!("正在向主機「{host}」發起配對…", host = host);
            app.xhost.pairing = Some(host);
        }
        HostsCmd::Rename { host, new_name } => {
            app.status = tr!(
                "已要求將主機「{host}」改名為「{name}」，重新開啟 TUI 後清單生效",
                host = host,
                name = new_name
            );
            peers_op(writer, XHostPeersOp::Rename { host, new_name })?;
        }
        HostsCmd::Enable { host } => {
            app.status = tr!(
                "已要求啟用主機「{host}」，重新開啟 TUI 後清單生效",
                host = host
            );
            peers_op(writer, XHostPeersOp::Enable { host })?;
        }
        HostsCmd::Disable { host } => {
            app.status = tr!(
                "已要求停用主機「{host}」，重新開啟 TUI 後清單生效",
                host = host
            );
            peers_op(writer, XHostPeersOp::Disable { host })?;
        }
        HostsCmd::Forget { host } => {
            app.status = tr!(
                "已要求忘記主機「{host}」，重新開啟 TUI 後清單生效",
                host = host
            );
            peers_op(writer, XHostPeersOp::Forget { host })?;
        }
    }
    Ok(())
}

fn peers_op(writer: &mut HostRouter, peers_op: XHostPeersOp) -> anyhow::Result<()> {
    writer.send(&Request::XHostPeers { peers_op })
}

/// Handle `Frame::XHostStatus`.
pub(crate) fn on_status(app: &mut App, status: XHostStatus) {
    if let Some(s) = app.settings.as_mut() {
        s.xhost = Some(status.clone());
    }
    app.xhost.status = Some(status);
}

/// Handle `Frame::XHostPair`: either the `pair_id` of a new pairing or a submit result.
pub(crate) fn on_pair(app: &mut App, ok: bool, pair_id: Option<String>, message: Option<String>) {
    let pairing = app.xhost.pairing.take();
    match (ok, pairing, pair_id) {
        (true, Some(host), Some(pair_id)) => app.xhost.ready = Some(PairPrompt { host, pair_id }),
        (ok, host, _) => {
            if let Some(host) = host.filter(|_| ok) {
                crate::host_panel::connect_paired_host(app, &host);
            }
            app.xhost.refresh = true;
        }
    }
    if let Some(message) = message {
        app.status = message;
    } else if !ok {
        app.status = tr!("配對失敗");
    }
}

/// Open the code-entry box once the user is not busy typing or answering something else.
pub(crate) fn auto_open_pair_prompt(app: &mut App) {
    if app.mode != Mode::Normal || app.picker.is_some() {
        return;
    }
    if let Some(prompt) = app.xhost.ready.take() {
        app.xhost.active = Some(prompt);
        app.mode = Mode::PairCode;
        app.input.clear();
        app.input_cursor = 0;
        app.input_sel = None;
    }
}

impl XHostUi {
    /// Whether a pairing is anywhere between being asked for and its code being sent.
    pub(crate) fn pairing_in_progress(&self) -> bool {
        self.pairing.is_some()
            || self.begin.is_some()
            || self.ready.is_some()
            || self.active.is_some()
    }
}

/// Title of the code-entry input box.
pub(crate) fn prompt_title(app: &App) -> String {
    let host = app.xhost.active.as_ref().map_or("", |p| p.host.as_str());
    tr!(
        " 輸入主機「{host}」上顯示的 6 位數配對碼 (Enter 送出 · Esc 取消) ",
        host = host
    )
}

/// Submit the typed code; keeps the box open when it is not 6 digits.
pub(crate) fn submit_code(
    app: &mut App,
    writer: &mut HostRouter,
    text: &str,
) -> anyhow::Result<()> {
    let code = text.trim();
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        app.mode = Mode::PairCode;
        app.input = code.to_string();
        app.input_cursor = app.input.chars().count();
        app.status = tr!("配對碼是 6 位數字");
        return Ok(());
    }
    let Some(prompt) = app.xhost.active.take() else {
        return Ok(());
    };
    // Remembered so a successful result can connect the host.
    app.xhost.pairing = Some(prompt.host.clone());
    writer.send(&Request::XHostPair {
        host: prompt.host,
        pair_id: Some(prompt.pair_id),
        code: Some(code.to_string()),
        addr: None,
    })?;
    app.status = tr!("已送出配對碼");
    Ok(())
}

/// Queue PAKE pairing with the daemon at `addr`, saved as `name` .
pub(crate) fn start_address_pairing(app: &mut App, name: &str, addr: &str) {
    app.status = tr!("正在向主機「{host}」發起配對…", host = name);
    app.xhost.pairing = Some(name.to_string());
    app.xhost.begin = Some((name.to_string(), addr.to_string()));
}

/// Send the pending pairing and `Status` requests, if any. Failures are shown on the status line.
pub(crate) fn flush_refresh(app: &mut App, writer: &mut HostRouter) {
    if let Some((host, addr)) = app.xhost.begin.take() {
        let req = Request::XHostPair {
            host,
            pair_id: None,
            code: None,
            addr: Some(addr),
        };
        if let Err(e) = writer.send(&req) {
            app.xhost.pairing = None;
            app.status = tr!("發起配對失敗：{e}", e = e);
        }
    }
    for req in std::mem::take(&mut app.xhost.requests) {
        if let Err(e) = writer.send(&req) {
            app.status = tr!("讀取跨主機設定失敗：{e}", e = e);
        }
    }
    if std::mem::take(&mut app.xhost.refresh) {
        if let Err(e) = config(writer) {
            app.status = tr!("讀取跨主機設定失敗：{e}", e = e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_subcommand() {
        let gpu = || "gpu".to_string();
        let cases = [
            ("", HostsCmd::Panel),
            ("status", HostsCmd::Status),
            (
                "pair gpu",
                HostsCmd::Pair {
                    host: gpu(),
                    addr: None,
                },
            ),
            (
                "pair gpu 10.0.0.9:7420",
                HostsCmd::Pair {
                    host: gpu(),
                    addr: Some("10.0.0.9:7420".into()),
                },
            ),
            (
                "rename gpu render",
                HostsCmd::Rename {
                    host: gpu(),
                    new_name: "render".into(),
                },
            ),
            ("enable gpu", HostsCmd::Enable { host: gpu() }),
            ("disable gpu", HostsCmd::Disable { host: gpu() }),
            ("forget gpu", HostsCmd::Forget { host: gpu() }),
        ];
        for (input, want) in cases {
            assert_eq!(parse(input), Ok(want), "{input}");
        }
    }

    #[test]
    fn rejects_bad_commands() {
        for input in [
            "pair",
            "pair a b c",
            "forget",
            "disable a b",
            "trust",
            "allow",
            "nope",
        ] {
            assert!(parse(input).is_err(), "{input}");
        }
    }

    #[test]
    fn pair_frames_open_and_submit_the_code_prompt() {
        let mut app = App::new();
        app.xhost.pairing = Some("gpu".into());
        on_pair(&mut app, true, Some("p1".into()), Some("read it".into()));
        assert_eq!(app.status, "read it");
        auto_open_pair_prompt(&mut app);
        assert_eq!(app.mode, Mode::PairCode);
        assert!(prompt_title(&app).contains("gpu"));

        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut writer = HostRouter::single(ertangle_daemon::ConnStream::Unix(a));
        app.mode = Mode::Normal;
        submit_code(&mut app, &mut writer, "12ab").unwrap();
        assert_eq!(app.mode, Mode::PairCode, "invalid code keeps the box open");
        app.mode = Mode::Normal;
        submit_code(&mut app, &mut writer, " 012345 ").unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(b), &mut line).unwrap();
        assert!(line.contains("\"pair_id\":\"p1\"") && line.contains("\"code\":\"012345\""));
    }
}
