//! One daemon per state directory, and a socket clients can always find again. Every daemon here
//! is a real process with its own directories and ports.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ertangle_test_support::temp_dir;

/// A greeting with the daemon's token, which it asks for once it has one.
fn greeting(root: &Path, client: &str) -> String {
    let token = std::fs::read_to_string(root.join("state/ertangle/remote.token"))
        .ok()
        .map(|t| t.trim().to_string());
    let hello = serde_json::json!({"op": "hello", "client": client, "token": token});
    format!("{hello}\n")
}

fn ertangle(root: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ertangle"));
    cmd.args(args)
        .env_clear()
        .envs(std::env::var_os("PATH").map(|path| ("PATH", path)))
        .current_dir(root)
        .env("HOME", root)
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    cmd
}

fn socket(root: &Path) -> PathBuf {
    root.join("run/ertangle/daemon.sock")
}

/// Children that are killed even when an assertion fails.
struct Daemons(Vec<Child>);

impl Drop for Daemons {
    fn drop(&mut self) {
        for child in &mut self.0 {
            // The test is over either way.
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn start(root: &Path) -> Daemons {
    let daemons = Daemons(vec![ertangle(root, &["daemon"]).spawn().unwrap()]);
    ready_pid(root, &socket(root));
    daemons
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Greets over `stream` and returns the daemon's pid.
fn hello(root: &Path, stream: &mut BufReader<UnixStream>) -> Option<u32> {
    stream
        .get_mut()
        .write_all(greeting(root, "version").as_bytes())
        .ok()?;
    // A greeting is also answered with a snapshot, so skip to the next `ready`.
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let frame: serde_json::Value = serde_json::from_str(&line).ok()?;
        if let Some(pid) = frame["pid"].as_u64() {
            return u32::try_from(pid).ok();
        }
    }
}

fn connect(sock: &Path) -> Option<BufReader<UnixStream>> {
    let stream = UnixStream::connect(sock).ok()?;
    // A regression must fail the test, not hang it.
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    Some(BufReader::new(stream))
}

fn pid_at(root: &Path, sock: &Path) -> Option<u32> {
    hello(root, &mut connect(sock)?)
}

fn ready_pid(root: &Path, sock: &Path) -> u32 {
    let mut pid = None;
    wait_until("the daemon answers", || {
        pid = pid_at(root, sock);
        pid.is_some()
    });
    pid.unwrap()
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn serves_http(port: u16) -> bool {
    let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let sent = stream.write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    let mut head = [0u8; 15];
    sent.is_ok() && stream.read_exact(&mut head).is_ok() && &head == b"HTTP/1.1 200 OK"
}

fn root(tag: &str) -> PathBuf {
    temp_dir(tag)
}

#[test]
fn concurrent_starts_leave_one_daemon() {
    let root = root("dl-race");
    let mut daemons = Daemons(
        (0..6)
            .map(|_| ertangle(&root, &["daemon"]).spawn().unwrap())
            .collect(),
    );
    let winner = ready_pid(&root, &socket(&root));
    wait_until("the others exit", || {
        daemons
            .0
            .iter_mut()
            .filter_map(|c| c.try_wait().unwrap())
            .count()
            == 5
    });
    for child in &mut daemons.0 {
        if child.id() == winner {
            continue;
        }
        assert!(!child.wait().unwrap().success());
        let mut error = String::new();
        let mut pipe = child.stderr.take().unwrap();
        pipe.read_to_string(&mut error).unwrap();
        assert!(error.contains(&winner.to_string()), "{error}");
    }
    assert_eq!(pid_at(&root, &socket(&root)), Some(winner));
}

#[test]
fn a_deleted_or_replaced_socket_is_bound_again() {
    let root = root("dl-heal");
    let _daemons = start(&root);
    let sock = socket(&root);
    let mut old = connect(&sock).unwrap();
    let pid = hello(&root, &mut old).unwrap();

    std::fs::remove_file(&sock).unwrap();
    wait_until("it is bound again", || pid_at(&root, &sock) == Some(pid));

    std::fs::remove_file(&sock).unwrap();
    std::fs::write(&sock, "not a socket").unwrap();
    wait_until("it replaces the file", || pid_at(&root, &sock) == Some(pid));

    // The runtime directory can be purged as a whole.
    std::fs::remove_dir_all(root.join("run")).unwrap();
    wait_until("the directory is back", || {
        pid_at(&root, &sock) == Some(pid)
    });

    assert_eq!(
        hello(&root, &mut old),
        Some(pid),
        "the old connection survives"
    );
}

#[test]
fn a_taken_web_port_from_the_config_does_not_stop_the_daemon() {
    let root = root("dl-webbusy");
    let blocker = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = blocker.local_addr().unwrap().port();
    let config = root.join("config/ertangle");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("config.toml"),
        format!("[web]\naddr = \"127.0.0.1:{port}\"\n"),
    )
    .unwrap();
    let _daemons = start(&root);

    let mut stream = connect(&socket(&root)).unwrap();
    stream
        .get_mut()
        .write_all(greeting(&root, "tui").as_bytes())
        .unwrap();
    let snapshot = stream
        .lines()
        .map(Result::unwrap)
        .find(|l| l.contains("listener_warnings"))
        .expect("the TUI is told");
    assert!(snapshot.contains("lsof"), "{snapshot}");

    drop(blocker);
    wait_until("the Web server starts", || serves_http(port));
}

#[test]
fn a_taken_port_from_the_command_line_fails_and_leaves_no_socket() {
    let root = root("dl-webcli");
    let blocker = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = blocker.local_addr().unwrap().to_string();
    for flag in ["--web", "--listen"] {
        let output = ertangle(&root, &["daemon", flag, &addr]).output().unwrap();
        assert!(!output.status.success(), "{flag}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("lsof"), "{flag}: {error}");
        assert!(!socket(&root).exists(), "{flag}");
    }
}

#[test]
fn a_client_with_another_tmpdir_finds_the_daemon() {
    let root = root("dl-tmpdir");
    let with_tmp = |name: &str, args: &[&str]| {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let mut cmd = ertangle(&root, args);
        cmd.env_remove("XDG_RUNTIME_DIR")
            .env("TMPDIR", dir)
            .env("USER", "u");
        cmd
    };
    let mut daemons = Daemons(vec![with_tmp("a", &["daemon"]).spawn().unwrap()]);
    ready_pid(&root, &root.join("a/ertangle-u/daemon.sock"));

    assert!(with_tmp("b", &["shutdown"]).status().unwrap().success());
    assert!(daemons.0[0].wait().unwrap().success());
    assert!(!root.join("b/ertangle-u/daemon.sock").exists());
    assert!(!root.join("a/ertangle-u/daemon.sock").exists());
}

#[test]
fn a_killed_daemon_does_not_block_the_next() {
    let root = root("dl-kill");
    let mut first = start(&root);
    first.0[0].kill().unwrap();
    first.0[0].wait().unwrap();
    assert!(socket(&root).exists(), "stale socket left behind");

    let second = start(&root);
    assert_eq!(pid_at(&root, &socket(&root)), Some(second.0[0].id()));
}

#[test]
fn restart_keeps_the_daemon_while_a_client_reconnects() {
    let root = root("dl-restart");
    let port = free_port();
    let addr = format!("127.0.0.1:{port}");
    let daemons = Daemons(vec![ertangle(&root, &["daemon", "--web", &addr])
        .spawn()
        .unwrap()]);
    let sock = socket(&root);
    let pid = ready_pid(&root, &sock);

    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            // Without a terminal the TUI fails to draw, but it ensures the daemon first.
            while !stop.load(Ordering::Relaxed) {
                ertangle(&root, &["tui"]).output().unwrap();
            }
        });
        for _ in 0..3 {
            let restarted = ertangle(&root, &["restart", "--yes"]).status().unwrap();
            wait_until("the same process serves again", || {
                pid_at(&root, &sock) == Some(pid) && serves_http(port)
            });
            assert!(restarted.success());
        }
        stop.store(true, Ordering::Relaxed);
    });
    assert_eq!(daemons.0[0].id(), pid);
    assert!(!root.join("state/ertangle/daemon.restarting").exists());
}

#[test]
fn a_silent_lock_holder_is_reported_and_not_replaced() {
    use nix::fcntl::{Flock, FlockArg};
    let root = root("dl-stuck");
    let dir = root.join("state/ertangle");
    std::fs::create_dir_all(&dir).unwrap();
    let file = std::fs::File::create(dir.join("daemon.lock")).unwrap();
    let mut lock = Flock::lock(file, FlockArg::LockExclusiveNonblock).unwrap();
    lock.write_all(b"424242\n/nowhere/daemon.sock\n").unwrap();

    let output = ertangle(&root, &["tui"]).output().unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("kill 424242"), "{error}");
    assert!(!socket(&root).exists(), "no second daemon was started");
}

#[test]
fn a_client_pointed_elsewhere_is_told_where_the_daemon_is() {
    let root = root("dl-elsewhere");
    let daemons = start(&root);
    let pid = daemons.0[0].id().to_string();
    let other = root.join("other.sock");

    for command in ["tui", "daemon"] {
        let started = Instant::now();
        let output = ertangle(&root, &[command])
            .env("ERTANGLE_SOCKET", &other)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{command} waited"
        );
        let error = String::from_utf8_lossy(&output.stderr);
        for part in [pid.as_str(), "daemon.sock", "other.sock"] {
            assert!(error.contains(part), "{command}: {error}");
        }
        assert!(!error.contains("kill"), "{command}: {error}");
    }
}

#[test]
fn a_listen_retry_ends_when_the_config_no_longer_asks_for_it() {
    let root = root("dl-listen-off");
    let blocker = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = blocker.local_addr().unwrap().port();
    let config = root.join("config/ertangle");
    std::fs::create_dir_all(&config).unwrap();
    let write = |text: String| std::fs::write(config.join("config.toml"), text).unwrap();
    write(format!("[listen]\naddr = \"127.0.0.1:{port}\"\n"));
    let _daemons = start(&root);

    write("[listen]\nenabled = false\n".into());
    drop(blocker);
    // Longer than the first two retry delays.
    std::thread::sleep(Duration::from_secs(5));
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
}

/// A Claude stand-in that records its environment and arguments, and never finishes a turn.
const BUSY_AGENT: &str = r#"#!/bin/sh
env > "$HOME/agent.env"
echo "$@" >> "$HOME/agent.args"
while IFS= read -r line; do
  case "$line" in
    *'"subtype":"initialize"'*)
      printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"ertangle-init","response":{"commands":[]}}}'
      ;;
    *)
      printf '%s\n' '{"type":"system","subtype":"init","session_id":"busy-native-1","model":"fake-model","tools":[]}'
      ;;
  esac
done
"#;

/// A daemon whose Claude is [`BUSY_AGENT`].
fn busy_agent_daemon(root: &Path) -> Command {
    let script = root.join("agent.sh");
    if !script.exists() {
        std::fs::write(&script, BUSY_AGENT).unwrap();
        std::fs::set_permissions(&script, PermissionsExt::from_mode(0o755)).unwrap();
    }
    let mut cmd = ertangle(root, &["daemon"]);
    cmd.env("ERTANGLE_CLAUDE_BIN", script).stderr(Stdio::null());
    cmd
}

fn read(path: PathBuf) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// Spawns a session and waits until its turn is running and resumable.
fn spawn_busy_session(root: &Path) {
    let spawned = ertangle(root, &["spawn", "--kind", "claude", "--prompt", "work"])
        .output()
        .unwrap();
    assert!(
        spawned.status.success(),
        "{}",
        String::from_utf8_lossy(&spawned.stderr)
    );
    wait_until("the turn is running", || {
        read(root.join("state/ertangle/events.jsonl")).contains("busy-native-1")
    });
}

#[test]
fn agents_do_not_inherit_the_restart_variable() {
    let root = root("dl-env");
    let _daemons = Daemons(vec![busy_agent_daemon(&root)
        .env("ERTANGLE_RESTARTED", "1")
        .spawn()
        .unwrap()]);
    ready_pid(&root, &socket(&root));
    spawn_busy_session(&root);
    wait_until("the agent reports", || {
        read(root.join("agent.args")).contains("--")
    });
    let env = read(root.join("agent.env"));
    assert!(env.contains("HOME="), "{env}");
    assert!(!env.contains("ERTANGLE_RESTARTED"), "{env}");
}

#[test]
fn taking_over_a_restart_resumes_the_running_session() {
    for marked in [true, false] {
        let root = root("dl-takeover");
        let config = root.join("config/ertangle");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("config.toml"),
            "[agent_spawn]\nauto_resume = false\n",
        )
        .unwrap();
        let mut first = Daemons(vec![busy_agent_daemon(&root).spawn().unwrap()]);
        ready_pid(&root, &socket(&root));
        spawn_busy_session(&root);
        first.0[0].kill().unwrap();
        first.0[0].wait().unwrap();
        std::fs::remove_file(root.join("agent.args")).unwrap();
        if marked {
            std::fs::write(root.join("state/ertangle/daemon.restarting"), "").unwrap();
        }

        let _second = Daemons(vec![busy_agent_daemon(&root).spawn().unwrap()]);
        ready_pid(&root, &socket(&root));
        let resumed = || read(root.join("agent.args")).contains("--resume busy-native-1");
        if marked {
            wait_until("the session is resumed", resumed);
        } else {
            std::thread::sleep(Duration::from_secs(2));
            assert!(!resumed(), "auto_resume is off");
        }
    }
}
