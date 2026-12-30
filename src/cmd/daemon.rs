//! Daemon management subcommands (daemon, shutdown).

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;

use anyhow::Result;
use ertangle_daemon::RemoteOptions;
use ertangle_protocol::{Frame, Request};
use tr::tr;

use super::roundtrip;

pub(crate) fn cmd_daemon(
    listen: Option<String>,
    web: Option<String>,
    web_port: Option<u16>,
    token: Option<String>,
    token_file: Option<PathBuf>,
    insecure_listen_public: bool,
    keep_awake: Option<bool>,
) -> Result<()> {
    ertangle_daemon::detach_if_requested();
    ertangle_daemon::run_remote(RemoteOptions {
        listen,
        web,
        web_port,
        token,
        token_file,
        insecure_listen_public,
        keep_awake,
    })
}

pub(crate) fn cmd_shutdown() -> Result<()> {
    roundtrip(&Request::Shutdown)?;
    println!("{}", tr!("已要求 daemon 關閉"));
    Ok(())
}

fn interrupted_session_count() -> Result<usize> {
    let Frame::Snapshot { state } = roundtrip(&Request::StateSummary)? else {
        anyhow::bail!("{}", tr!("未取得快照"));
    };
    Ok(state.interrupted_by_restart().count())
}

/// Whether to go on with a restart that interrupts `count` sessions (`None` when the daemon
/// could not say): asks on a terminal and refuses without one.
fn confirm_restart(
    count: Option<usize>,
    interactive: bool,
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> Result<bool> {
    let question = match count {
        Some(0) => return Ok(true),
        Some(n) if !interactive => anyhow::bail!(
            "{}",
            tr!(
                "重啟會中斷 {n} 個 session。非互動模式請加上 `--yes` 確認",
                n = n
            )
        ),
        None if !interactive => anyhow::bail!(
            "{}",
            tr!("無法確認有哪些 session 會被中斷。非互動模式請加上 `--yes` 確認")
        ),
        Some(n) => tr!("重啟會中斷 {n} 個 session，確定要重啟嗎？[y/N]", n = n),
        None => tr!("無法確認有哪些 session 會被中斷，確定要重啟嗎？[y/N]"),
    };
    write!(out, "{question} ")?;
    out.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn confirmed() -> Result<bool> {
    // Without a daemon, report that rather than asking about it.
    super::connect()?;
    // A daemon too old to answer must still be restartable.
    let count = interrupted_session_count().ok();
    let stdin = std::io::stdin();
    let interactive = stdin.is_terminal();
    confirm_restart(
        count,
        interactive,
        &mut stdin.lock(),
        &mut std::io::stderr(),
    )
}

/// Request the daemon to restart and wait for the new daemon to become ready (up to ~15 seconds).
pub(crate) fn cmd_restart(yes: bool) -> Result<()> {
    use std::time::{Duration, Instant};
    if !yes && !confirmed()? {
        println!("{}", tr!("已取消重啟"));
        return Ok(());
    }
    roundtrip(&Request::Restart)?;
    // Wait for the old daemon to release the socket before waiting for the new one, so we don't mistake the old daemon for the new one.
    let down_deadline = Instant::now() + Duration::from_secs(5);
    while ertangle_daemon::is_running() && Instant::now() < down_deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let up_deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < up_deadline {
        if ertangle_daemon::is_running() {
            println!("{}", tr!("daemon 已重啟"));
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    anyhow::bail!(
        "{}",
        tr!("等不到新的 daemon 就緒 (逾時 10 秒)；請用 `ertangle daemon` 手動啟動")
    )
}

/// Remote endpoints as the daemon would resolve them from the global config.
struct RemoteEndpoints {
    /// Resolved `host:port` of the remote TCP listener (`None` when disabled or unresolvable).
    listen: Option<String>,
    /// Why the listener address could not be resolved, if it was enabled.
    listen_error: Option<String>,
    /// Resolved `host:port` of the web companion (`None` when disabled or unresolvable).
    web: Option<String>,
    token_path: PathBuf,
    token: Option<String>,
}

/// Mirrors the daemon's own resolution: `[listen]`/`[web]` address specs and the token precedence
/// (`[listen].token_file` > `ERTANGLE_TOKEN` > default `remote.token`).
fn resolve_remote_endpoints(cfg: &ertangle_daemon::config::Config) -> RemoteEndpoints {
    let (listen, listen_error) = if cfg.listen.is_enabled() {
        match ertangle_daemon::resolve_listen_addr(&cfg.listen.resolved_addr()) {
            Ok((addr, _)) => (Some(addr), None),
            Err(e) => (None, Some(e.to_string())),
        }
    } else {
        (None, None)
    };
    let web = if cfg.web.is_enabled() {
        ertangle_daemon::resolve_web_addr(&cfg.web.resolved_addr())
            .ok()
            .map(|(addr, _)| addr)
    } else {
        None
    };
    let configured_token = cfg.listen.token_path();
    let token_path = configured_token
        .clone()
        .unwrap_or_else(ertangle_daemon::default_token_path);
    let env_token = ertangle_core::env_var("ERTANGLE_TOKEN")
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    let token = match (&configured_token, env_token) {
        (None, Some(t)) => Some(t),
        _ if token_path.exists() => ertangle_daemon::read_token_file(&token_path).ok(),
        _ => None,
    };
    RemoteEndpoints {
        listen,
        listen_error,
        web,
        token_path,
        token,
    }
}

/// This machine's hostname as a valid remote name (falls back to `remote`), for copy-paste examples.
fn suggested_host_name() -> String {
    let raw = std::fs::read_to_string("/etc/hostname")
        .ok()
        .or_else(|| ertangle_core::env_var("HOSTNAME"))
        .unwrap_or_default();
    let name = raw.trim();
    if ertangle_daemon::config::validate_host_name(name).is_ok() {
        name.to_string()
    } else {
        "remote".to_string()
    }
}

/// Ask the running daemon which endpoints it actually bound; `None` for an older daemon that
/// does not know the request, or when it is not running.
fn query_daemon_endpoints() -> Option<ertangle_protocol::RemoteInfo> {
    match super::roundtrip(&Request::RemoteInfo).ok()? {
        ertangle_protocol::Frame::RemoteInfo { info } => Some(info),
        _ => None,
    }
}

/// Overlay what the daemon reports on config-derived endpoints (the daemon is authoritative).
fn apply_daemon_endpoints(ep: &mut RemoteEndpoints, info: ertangle_protocol::RemoteInfo) {
    ep.listen = info.listen;
    ep.listen_error = None;
    ep.web = info.web;
    if let Some(file) = info.token_file {
        let path = PathBuf::from(file);
        ep.token = ertangle_daemon::read_token_file(&path).ok();
        ep.token_path = path;
    }
}

pub(crate) fn cmd_remote_info(json: bool) -> Result<()> {
    let sock = ertangle_daemon::client_socket_path();
    let running = ertangle_daemon::is_running();
    let cfg = ertangle_daemon::config::Config::load_file(
        &ertangle_daemon::config_dir().join("config.toml"),
    );
    let mut ep = resolve_remote_endpoints(&cfg);
    let from_daemon = running
        && query_daemon_endpoints().is_some_and(|info| {
            apply_daemon_endpoints(&mut ep, info);
            true
        });
    let token_exists = ep.token_path.exists();
    let tailscale_ip = ertangle_daemon::detect_tailscale_ip()
        .ok()
        .map(|ip| ip.to_string());
    let token_hint = ep.token.as_deref().unwrap_or("<token>");
    let web_url = ep.web.as_ref().map(|addr| format!("http://{addr}/"));

    if json {
        let val = serde_json::json!({
            "socket": sock.to_string_lossy(),
            "running": running,
            "token_path": ep.token_path.to_string_lossy(),
            "token_exists": token_exists,
            "token": ep.token,
            "tailscale_ip": tailscale_ip,
            "listen_addr": ep.listen,
            "source": if from_daemon { "daemon" } else { "config" },
            "web_url": web_url,
        });
        println!("{}", serde_json::to_string_pretty(&val)?);
        return Ok(());
    }

    println!("{}", tr!("ertangle 遠端連線資訊："));
    if running {
        println!(
            "  {}",
            tr!(
                "Daemon 狀態：執行中 (socket: {sock})",
                sock = sock.to_string_lossy()
            )
        );
    } else {
        println!("  {}", tr!("Daemon 狀態：未執行"));
    }

    if token_exists || ep.token.is_some() {
        println!(
            "  {}",
            tr!(
                "遠端 Token 路徑：{path} (已就緒)",
                path = ep.token_path.to_string_lossy()
            )
        );
    } else {
        println!(
            "  {}",
            tr!(
                "遠端 Token 路徑：{path} (尚未建立，啟動 --listen 時將自動產生)",
                path = ep.token_path.to_string_lossy()
            )
        );
    }

    if let Some(ip) = &tailscale_ip {
        println!("  {}", tr!("Tailscale IP：{ip} (已連線)", ip = ip));
    } else {
        println!(
            "  {}",
            tr!("Tailscale IP：未偵測到 (請確認 Tailscale 已啟動並登入)")
        );
    }

    println!();
    println!("{}", tr!("連線範例："));
    match (&ep.listen, &ep.listen_error) {
        (Some(addr), _) => {
            println!(
                "  {}",
                tr!(
                    "遠端連線：ertangle --remote {addr} --token {token}",
                    addr = addr,
                    token = token_hint
                )
            );
            // Copy-paste line for the machine that should pair with this daemon.
            let name = suggested_host_name();
            println!(
                "  {}",
                tr!(
                    "配對：在另一台主機執行 ertangle hosts pair {name} {addr}",
                    name = name,
                    addr = addr
                )
            );
        }
        (None, Some(err)) => println!("  {}", tr!("無法解析監聽位址：{err}", err = err)),
        (None, None) => println!(
            "  {}",
            tr!("設定檔未啟用遠端監聽 ([listen])；請以 --listen 啟動 daemon 或在設定檔啟用")
        ),
    }

    if let Some(url) = &web_url {
        println!();
        println!("  {}", tr!("Web 版網址：{url}", url = url));
        println!("  {}", tr!("手機配對請執行：ertangle web qr"));
    } else {
        println!();
        println!("  {}", tr!("設定檔未啟用 Web 版 ([web])"));
    }
    println!();
    println!(
        "  {}",
        if from_daemon {
            tr!("以上位址為 daemon 實際綁定的位址")
        } else {
            tr!("以上資訊依設定檔推算 (daemon 未執行或版本較舊)；以 --listen / --web 旗標啟動時，實際位址可能不同")
        }
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(toml: &str) -> ertangle_daemon::config::Config {
        ertangle_daemon::config::Config::parse(toml).unwrap()
    }

    fn confirm(count: Option<usize>, interactive: bool, answer: &str) -> (Result<bool>, String) {
        let mut out = Vec::new();
        let result = confirm_restart(count, interactive, &mut answer.as_bytes(), &mut out);
        (result, String::from_utf8(out).unwrap())
    }

    #[test]
    fn restart_that_interrupts_nothing_asks_nothing() {
        let (ok, out) = confirm(Some(0), false, "");
        assert!(ok.unwrap() && out.is_empty());
    }

    #[test]
    fn restart_asks_on_a_terminal() {
        for (answer, expected) in [("y\n", true), ("YES\n", true), ("\n", false), ("", false)] {
            for count in [Some(2), None] {
                let (ok, out) = confirm(count, true, answer);
                assert_eq!(ok.unwrap(), expected, "{answer:?}");
                assert_eq!(out.contains('2'), count.is_some(), "{out}");
            }
        }
    }

    #[test]
    fn restart_is_refused_without_a_terminal() {
        for count in [Some(2), None] {
            let (result, out) = confirm(count, false, "y\n");
            assert!(result.unwrap_err().to_string().contains("--yes"));
            assert!(out.is_empty());
        }
    }

    #[test]
    fn listen_disabled_yields_no_endpoints() {
        let ep = resolve_remote_endpoints(&cfg(""));
        assert!(ep.listen.is_none() && ep.listen_error.is_none() && ep.web.is_none());
    }

    #[test]
    fn explicit_listen_and_web_addresses_are_used_verbatim() {
        let ep = resolve_remote_endpoints(&cfg(
            "[listen]\naddr = \"127.0.0.1:9000\"\n[web]\naddr = \"127.0.0.1:9100\"\n",
        ));
        assert_eq!(ep.listen.as_deref(), Some("127.0.0.1:9000"));
        assert_eq!(ep.web.as_deref(), Some("127.0.0.1:9100"));
    }

    #[test]
    fn unresolvable_listen_address_reports_error() {
        let ep = resolve_remote_endpoints(&cfg("[listen]\naddr = \"tailscale:notaport\"\n"));
        assert!(ep.listen.is_none());
        assert!(ep.listen_error.is_some());
    }

    #[test]
    fn configured_token_file_wins_over_default_path() {
        let dir = ertangle_test_support::temp_dir("ertangle-remote-info");
        let tok = dir.join("custom.token");
        std::fs::write(&tok, "abc123\n").unwrap();
        std::fs::set_permissions(&tok, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .unwrap();
        let ep = resolve_remote_endpoints(&cfg(&format!(
            "[listen]\naddr = \"127.0.0.1:9000\"\ntoken_file = \"{}\"\n",
            tok.display()
        )));
        assert_eq!(ep.token_path, tok);
        assert_eq!(ep.token.as_deref(), Some("abc123"));
    }
}
