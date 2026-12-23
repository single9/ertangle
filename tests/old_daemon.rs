//! CLI and MCP against a daemon that answers as v1.16.0 does.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ertangle_protocol::Frame;

/// Replies like a released daemon: `ready` only to a `hello`, and serde's parse error for
/// any op it does not list in `known`.
fn answer(stream: UnixStream, version: &str, known: &[&str]) -> std::io::Result<()> {
    let mut out = stream.try_clone()?;
    let snapshot = serde_json::to_string(&Frame::Snapshot {
        state: Box::default(),
    })?;
    for line in BufReader::new(stream).lines() {
        let request: serde_json::Value = serde_json::from_str(&line?)?;
        let op = request["op"].as_str().unwrap_or_default();
        if op == "hello" {
            // A daemon that hangs up instead of saying which version it is.
            if version.is_empty() && request["client"] == "version" {
                return Ok(());
            }
            if request["client"] != "auth" {
                writeln!(
                    out,
                    r#"{{"ev":"ready","pid":1,"version":"{version}","epoch":"e1","cold_hint_min_tokens":150000}}"#
                )?;
                writeln!(out, "{snapshot}")?;
            }
        } else if !known.contains(&op) {
            let error = format!("無法解析請求：unknown variant `{op}`, expected `hello`");
            writeln!(out, "{}", serde_json::to_string(&Frame::error(error))?)?;
        } else if op == "state_summary" {
            writeln!(out, "{snapshot}")?;
        } else {
            writeln!(out, r#"{{"ev":"ok","note":null}}"#)?;
        }
    }
    Ok(())
}

fn old_daemon(version: &'static str, known: &'static [&'static str]) -> (PathBuf, PathBuf) {
    let root = ertangle_test_support::temp_dir("ertangle-old-daemon").to_path_buf();
    let sock = root.join("d.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            // A client that hangs up mid-reply is normal.
            std::thread::spawn(move || answer(stream, version, known));
        }
    });
    (root, sock)
}

fn run(root: &Path, sock: &Path, args: &[&str], stdin: &str) -> (bool, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ertangle"))
        .args(args)
        .env_clear()
        .envs(std::env::var_os("PATH").map(|path| ("PATH", path)))
        .current_dir(root)
        .env("HOME", root)
        .env("ERTANGLE_SOCKET", sock)
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let text = [out.stdout, out.stderr].concat();
    (
        out.status.success(),
        String::from_utf8_lossy(&text).into_owned(),
    )
}

fn mcp_call(root: &Path, sock: &Path, tool: &str, args: &str) -> String {
    let line = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{tool}","arguments":{args}}}}}"#
    );
    run(
        root,
        sock,
        &["mcp", "--session", "ses_a", "--no-instructions"],
        &format!("{line}\n"),
    )
    .1
}

#[test]
fn basic_cli_and_mcp_requests_work() {
    let (root, sock) = old_daemon("1.16.0+abc1234", &["state_summary", "session_note"]);
    let (ok, text) = run(&root, &sock, &["sessions", "--json"], "");
    assert!(ok, "{text}");
    for (tool, args) in [
        ("ertangle_peers", "{}"),
        ("ertangle_status", r#"{"text":"hi"}"#),
    ] {
        let reply = mcp_call(&root, &sock, tool, args);
        assert!(reply.contains(r#""isError":false"#), "{tool}: {reply}");
    }
}

#[test]
fn an_unknown_request_to_an_older_daemon_asks_for_a_restart() {
    let (root, sock) = old_daemon("0.9.0+abc1234", &[]);
    let (ok, text) = run(&root, &sock, &["sessions"], "");
    assert!(!ok);
    assert!(
        text.contains("0.9.0") && text.contains("ertangle restart"),
        "{text}"
    );
    assert!(!text.contains("unknown variant"), "{text}");

    let reply = mcp_call(&root, &sock, "ertangle_peers", "{}");
    assert!(reply.contains("daemon is still 0.9.0"), "{reply}");
}

#[test]
fn an_unknown_request_to_an_equal_daemon_keeps_the_error() {
    let (root, sock) = old_daemon(env!("CARGO_PKG_VERSION"), &[]);
    let (ok, text) = run(&root, &sock, &["sessions"], "");
    assert!(!ok);
    assert!(text.contains("unknown variant"), "{text}");
}

#[test]
fn an_unanswered_version_query_keeps_the_error() {
    let (root, sock) = old_daemon("", &[]);
    let (ok, text) = run(&root, &sock, &["sessions"], "");
    assert!(!ok);
    assert!(text.contains("unknown variant"), "{text}");
}

#[test]
fn restart_without_a_count_or_terminal_needs_yes() {
    let (root, sock) = old_daemon("0.9.0", &[]);
    let (ok, text) = run(&root, &sock, &["restart"], "");
    assert!(!ok);
    assert!(text.contains("--yes"), "{text}");
}
