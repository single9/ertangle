//! `:xhost` commands, the pairing-code prompt, and `[cross_host]` state (T161).
//!
//! Every change goes through the local daemon (`XHostConfig` / `XHostTrust` / `XHostPair`);
//! the TUI never edits `[cross_host]` itself.

use ertangle_core::PermissionPolicy;
use ertangle_protocol::{Request, XHostConfigOp, XHostPeersOp, XHostStatus};
use tr::tr;

use crate::app::{App, Mode};
use crate::hosts::HostRouter;

/// Client-side cross-host state.
#[derive(Debug, Default)]
pub(crate) struct XHostUi {
    /// Last `[cross_host]` state reported by the local daemon.
    pub status: Option<XHostStatus>,
    /// Set when something needs a fresh `Status` request (the main loop owns the writer).
    pub refresh: bool,
    /// Daemon requests queued by panels that have no writer (T165).
    pub(crate) requests: Vec<Request>,
    /// Whether the next `XHostStatus` frame should be summarized on the status line.
    announce: bool,
    /// Host we asked to pair with, waiting for its `pair_id`.
    pub(crate) pairing: Option<String>,
    /// `(name, host:port)` of a PAKE pairing (T162) still to be sent to the local daemon.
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

/// Parsed `:xhost` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum XHostCmd {
    Status,
    Pair { host: String },
    Allow { path: Option<String>, spawn: bool },
    Deny { path: Option<String> },
    Spawn { enabled: bool },
    Perm { permission: PermissionPolicy },
    Trust { revoke: Option<String> },
    FullControl { enabled: bool },
    Rename { host: String, new_name: String },
}

pub(crate) fn usage() -> String {
    tr!("用法：:xhost status | pair <主機> | allow [路徑] [--spawn] | deny [路徑] | spawn on|off | perm ask|auto | trust [--revoke <主機>] | full-control on|off | rename <主機> <新名稱>")
}

/// Parse the arguments of `:xhost`. Paths may contain spaces.
pub(crate) fn parse(rest: &str) -> Result<XHostCmd, String> {
    let mut words = rest.split_whitespace();
    let Some(sub) = words.next() else {
        return Ok(XHostCmd::Status);
    };
    let args: Vec<&str> = words.collect();
    let path = |skip: &str| {
        let joined = args
            .iter()
            .copied()
            .filter(|a| *a != skip)
            .collect::<Vec<_>>()
            .join(" ");
        (!joined.is_empty()).then_some(joined)
    };
    match (sub, args.as_slice()) {
        ("status", []) => Ok(XHostCmd::Status),
        ("pair", [host]) => Ok(XHostCmd::Pair {
            host: (*host).to_string(),
        }),
        ("allow", _) => Ok(XHostCmd::Allow {
            path: path("--spawn"),
            spawn: args.contains(&"--spawn"),
        }),
        ("deny", _) => Ok(XHostCmd::Deny { path: path("") }),
        ("spawn", ["on"]) => Ok(XHostCmd::Spawn { enabled: true }),
        ("spawn", ["off"]) => Ok(XHostCmd::Spawn { enabled: false }),
        ("perm", ["ask"]) => Ok(XHostCmd::Perm {
            permission: PermissionPolicy::Ask,
        }),
        ("perm", ["auto"]) => Ok(XHostCmd::Perm {
            permission: PermissionPolicy::Auto,
        }),
        ("full-control", ["on"]) => Ok(XHostCmd::FullControl { enabled: true }),
        ("full-control", ["off"]) => Ok(XHostCmd::FullControl { enabled: false }),
        ("rename", [host, new_name]) => Ok(XHostCmd::Rename {
            host: (*host).to_string(),
            new_name: (*new_name).to_string(),
        }),
        ("trust", []) => Ok(XHostCmd::Trust { revoke: None }),
        ("trust", ["--revoke", host]) => Ok(XHostCmd::Trust {
            revoke: Some((*host).to_string()),
        }),
        _ => Err(usage()),
    }
}

/// Root of the project the user is looking at, on this machine.
pub(crate) fn current_project(app: &App) -> std::path::PathBuf {
    if app.active_host == crate::hosts::LOCAL_HOST {
        app.active_project.clone()
    } else {
        std::path::PathBuf::from(&app.home_project)
    }
}

/// Absolute form of a user-typed project path (relative paths are resolved against `base`).
fn resolve_path(base: &std::path::Path, path: Option<String>) -> String {
    let Some(path) = path else {
        return base.display().to_string();
    };
    let expanded = match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(tail), Some(home)) => std::path::PathBuf::from(home).join(tail),
        _ => std::path::PathBuf::from(&path),
    };
    let joined = base.join(expanded);
    std::fs::canonicalize(&joined)
        .unwrap_or(joined)
        .display()
        .to_string()
}

fn config(writer: &mut HostRouter, config_op: XHostConfigOp) -> anyhow::Result<()> {
    writer.send(&Request::XHostConfig { config_op })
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
        XHostCmd::Status => {
            crate::settings::open_cross_host(app);
            app.xhost.refresh = true;
        }
        XHostCmd::Pair { host } => {
            writer.send(&Request::XHostPair {
                host: host.clone(),
                pair_id: None,
                code: None,
                addr: None,
            })?;
            app.status = tr!("正在向主機「{host}」發起配對…", host = host);
            app.xhost.pairing = Some(host);
        }
        XHostCmd::Allow { path, spawn } => {
            let path = resolve_path(&current_project(app), path);
            app.xhost.announce = true;
            config(writer, XHostConfigOp::AllowProject { path })?;
            if spawn {
                config(writer, XHostConfigOp::SetAllowSpawn { enabled: true })?;
            }
        }
        XHostCmd::Deny { path } => {
            let path = resolve_path(&current_project(app), path);
            app.xhost.announce = true;
            config(writer, XHostConfigOp::DenyProject { path })?;
        }
        XHostCmd::Spawn { enabled } => {
            app.xhost.announce = true;
            config(writer, XHostConfigOp::SetAllowSpawn { enabled })?;
        }
        XHostCmd::Perm { permission } => {
            app.xhost.announce = true;
            config(writer, XHostConfigOp::SetMaxSpawnPermission { permission })?;
        }
        XHostCmd::FullControl { enabled } => {
            app.xhost.announce = true;
            config(writer, XHostConfigOp::SetPairFullControl { enabled })?;
        }
        XHostCmd::Rename { host, new_name } => {
            app.status = tr!(
                "已要求將主機「{host}」改名為「{name}」，重新開啟 TUI 後清單生效",
                host = host,
                name = new_name
            );
            writer.send(&Request::XHostPeers {
                peers_op: XHostPeersOp::Rename { host, new_name },
            })?;
        }
        XHostCmd::Trust { revoke: None } => {
            app.xhost.announce = true;
            config(writer, XHostConfigOp::Status)?;
        }
        XHostCmd::Trust { revoke } => {
            writer.send(&Request::XHostTrust { revoke })?;
            app.xhost.refresh = true;
        }
    }
    Ok(())
}

fn on_off(on: bool) -> String {
    if on {
        tr!("開")
    } else {
        tr!("關")
    }
}

/// One-line summary of the cross-host settings.
fn summary(status: &XHostStatus) -> String {
    let list = |v: &[String]| {
        if v.is_empty() {
            tr!("(無)")
        } else {
            v.join(", ")
        }
    };
    let full: Vec<String> = status
        .peers
        .iter()
        .filter(|p| p.full_control)
        .map(|p| p.host.clone())
        .collect();
    tr!(
        "跨主機：遠端 spawn {spawn} · 權限上限 {perm} · 允許專案 {projects} · 信任主機 {hosts} · 配對完整控制權 {pair} · 完整控制主機 {full}",
        pair = on_off(status.pair_full_control),
        full = list(&full),
        spawn = on_off(status.allow_spawn),
        perm = status.max_spawn_permission.id(),
        projects = list(&status.allow_projects),
        hosts = list(&status.trusted_hosts)
    )
}

/// Handle `Frame::XHostStatus`.
pub(crate) fn on_status(app: &mut App, status: XHostStatus) {
    if std::mem::take(&mut app.xhost.announce) {
        app.status = summary(&status);
    }
    if let Some(s) = app.settings.as_mut() {
        s.xhost = Some(status.clone());
    }
    app.xhost.status = Some(status);
}

/// Handle `Frame::XHostPair`: either the `pair_id` of a new pairing or a submit result.
pub(crate) fn on_pair(
    app: &mut App,
    ok: bool,
    pair_id: Option<String>,
    message: Option<String>,
    full_control: bool,
) {
    let pairing = app.xhost.pairing.take();
    match (ok, pairing, pair_id) {
        (true, Some(host), Some(pair_id)) => app.xhost.ready = Some(PairPrompt { host, pair_id }),
        (ok, host, _) => {
            if let Some(host) = host.filter(|_| ok && full_control) {
                crate::remotes::connect_paired_host(app, &host);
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
    // Remembered so a full-control result can connect the host.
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

/// Queue PAKE pairing with the daemon at `addr`, saved as `name` (T162).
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
        if let Err(e) = config(writer, XHostConfigOp::Status) {
            app.status = tr!("讀取跨主機設定失敗：{e}", e = e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_subcommand() {
        let host = || "gpu".to_string();
        let cases = [
            ("", XHostCmd::Status),
            ("status", XHostCmd::Status),
            ("pair gpu", XHostCmd::Pair { host: host() }),
            (
                "allow",
                XHostCmd::Allow {
                    path: None,
                    spawn: false,
                },
            ),
            (
                "allow --spawn /srv/my app",
                XHostCmd::Allow {
                    path: Some("/srv/my app".into()),
                    spawn: true,
                },
            ),
            ("deny", XHostCmd::Deny { path: None }),
            (
                "deny /srv/api",
                XHostCmd::Deny {
                    path: Some("/srv/api".into()),
                },
            ),
            ("spawn on", XHostCmd::Spawn { enabled: true }),
            ("spawn off", XHostCmd::Spawn { enabled: false }),
            (
                "perm ask",
                XHostCmd::Perm {
                    permission: PermissionPolicy::Ask,
                },
            ),
            ("trust", XHostCmd::Trust { revoke: None }),
            ("full-control on", XHostCmd::FullControl { enabled: true }),
            ("full-control off", XHostCmd::FullControl { enabled: false }),
            (
                "trust --revoke gpu",
                XHostCmd::Trust {
                    revoke: Some(host()),
                },
            ),
        ];
        for (input, want) in cases {
            assert_eq!(parse(input), Ok(want), "{input}");
        }
    }

    #[test]
    fn rejects_bad_commands() {
        for input in [
            "pair",
            "pair a b",
            "spawn",
            "spawn maybe",
            "perm bypass",
            "trust --revoke",
            "nope",
        ] {
            assert!(parse(input).is_err(), "{input}");
        }
    }

    #[test]
    fn resolves_default_and_relative_paths() {
        let base = std::path::Path::new("/nonexistent/proj");
        assert_eq!(resolve_path(base, None), "/nonexistent/proj");
        assert_eq!(
            resolve_path(base, Some("sub".into())),
            "/nonexistent/proj/sub"
        );
        assert_eq!(resolve_path(base, Some("/abs/x".into())), "/abs/x");
    }

    #[test]
    fn pair_frames_open_and_submit_the_code_prompt() {
        let mut app = App::new();
        app.xhost.pairing = Some("gpu".into());
        on_pair(
            &mut app,
            true,
            Some("p1".into()),
            Some("read it".into()),
            false,
        );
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
