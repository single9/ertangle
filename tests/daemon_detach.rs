//! A daemon started by the TUI must not end with the terminal the TUI runs in.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn ertangle(root: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ertangle"));
    cmd.args(args)
        .env_clear()
        .envs(std::env::var_os("PATH").map(|path| ("PATH", path)))
        .current_dir(root)
        .env("HOME", root)
        .env("ERTANGLE_SOCKET", root.join("d.sock"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

/// Shuts the daemon down even when an assertion fails.
struct Daemon<'a>(&'a Path, Option<Child>);

impl Drop for Daemon<'_> {
    fn drop(&mut self) {
        // The test result matters more than a failed cleanup.
        let _ = ertangle(self.0, &["shutdown"]).status();
        if let Some(child) = &mut self.1 {
            let _ = child.wait();
        }
    }
}

/// Pid and process group of the daemon on this test's socket.
fn pid_and_group(root: &Path) -> (u32, u32) {
    use std::io::{BufRead, BufReader, Write};
    let sock = root.join("d.sock");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut stream = loop {
        match std::os::unix::net::UnixStream::connect(&sock) {
            Ok(stream) => break stream,
            Err(e) => assert!(Instant::now() < deadline, "no daemon: {e}"),
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    stream
        .write_all(b"{\"op\":\"hello\",\"client\":\"version\"}\n")
        .unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap();
    let pid = u32::try_from(ready["pid"].as_u64().expect(&line)).unwrap();
    let ps = Command::new("ps")
        .args(["-o", "pgid=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let group = String::from_utf8(ps.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    (pid, group)
}

#[test]
fn a_daemon_started_by_the_tui_leaves_its_terminal() {
    let root = ertangle_test_support::temp_dir("ertangle-detach").to_path_buf();
    // Without a terminal the TUI fails to draw, but it starts the daemon first.
    let _daemon = Daemon(&root, None);
    ertangle(&root, &["tui"]).status().unwrap();
    let (pid, group) = pid_and_group(&root);
    assert_eq!(group, pid);
}

#[test]
fn a_daemon_started_by_hand_stays_in_the_foreground() {
    let root = ertangle_test_support::temp_dir("ertangle-foreground").to_path_buf();
    let child = ertangle(&root, &["daemon"]).spawn().unwrap();
    let _daemon = Daemon(&root, Some(child));
    let (pid, group) = pid_and_group(&root);
    assert_ne!(group, pid);
}
