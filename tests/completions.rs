//! `ertangle completions` 與 `ertangle __complete sessions` 的整合測試。

use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct DaemonGuard(Child);

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        // Best-effort cleanup so a panic/assertion failure never leaks an orphan test daemon.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_ertangle")
}

/// 以乾淨環境執行受測二進位檔：不繼承 agent session 的 `ERTANGLE_*`
/// (例如 `ERTANGLE_SESSION` 會讓 spawn 帶有 parent 而進入嚴格 agent 檢查)，
/// cwd 也移到暫存目錄，避免讀到外層 repo 的專案設定。
fn cmd_with_env(root: &Path, sock: &Path) -> Command {
    let mut cmd = Command::new(bin());
    cmd.env_clear()
        .envs(std::env::var_os("PATH").map(|path| ("PATH", path)))
        .current_dir(root)
        .env("HOME", root.join("home"))
        .env("ERTANGLE_SOCKET", sock)
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env(
            "ERTANGLE_CLAUDE_BIN",
            format!(
                "{}/crates/ertangle-adapter/tests/fake_claude.sh",
                env!("CARGO_MANIFEST_DIR")
            ),
        );
    cmd
}

/// 在帶有典型 agent session 環境變數的行程中重跑 e2e 測試，確認不會外洩到受測行程。
#[test]
fn e2e_ignores_inherited_agent_session_env() {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "cli_completions_and_complete_sessions_e2e"])
        .env("ERTANGLE_SESSION", "ses_leaked")
        .env("ERTANGLE_SOCKET", "/nonexistent/ertangle.sock")
        .env("ERTANGLE_BIN", "/nonexistent/ertangle")
        .env("ERTANGLE_REMOTE", "nonexistent.invalid:1")
        .env("ERTANGLE_TOKEN", "leaked")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{stdout}"
    );
}

#[test]
fn cli_completions_and_complete_sessions_e2e() {
    // macOS 的 temp_dir 經過符號連結 (/var → /private/var)，先正規化讓路徑比較一致。
    let root = ertangle_test_support::temp_dir("ertangle-compl");
    let proj_a = root.join("proj-a");
    let proj_b = root.join("proj-b");
    std::fs::create_dir_all(&proj_a).unwrap();
    std::fs::create_dir_all(&proj_b).unwrap();

    // 1. `ertangle completions <zsh|bash|fish>` 輸出非空腳本並含主要子命令與旗標值。
    for shell in ["zsh", "bash", "fish"] {
        let out = cmd_with_env(&root, &root.join("unused.sock"))
            .args(["completions", shell])
            .output()
            .unwrap();
        assert!(out.status.success(), "{shell} completions 應成功");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(!stdout.trim().is_empty(), "{shell} 輸出不應為空");
        assert!(stdout.contains("spawn") && stdout.contains("merge"));
        if shell == "zsh" {
            assert!(stdout.contains("(opencode claude codex antigravity copilot)"));
        }
    }

    // 2. socket 不存在時，`__complete sessions` 結束碼為 0、無輸出、不啟動 daemon 或產生 socket。
    let missing_sock = root.join("missing.sock");
    let out = cmd_with_env(&root, &missing_sock)
        .args(["__complete", "sessions"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(out.stdout.is_empty(), "不應有 stdout：{:?}", out.stdout);
    assert!(out.stderr.is_empty(), "不應有 stderr：{:?}", out.stderr);
    assert!(!missing_sock.exists(), "不應建立 socket");
    assert!(
        !root.join("state/ertangle/daemon.log").exists(),
        "不應啟動背景 daemon"
    );

    // 3. socket 存在但無回應時，逾時後靜默結束且結束碼為 0。
    let slow_sock = root.join("slow.sock");
    let _listener = UnixListener::bind(&slow_sock).unwrap();
    let t0 = Instant::now();
    let out = cmd_with_env(&root, &slow_sock)
        .env("ERTANGLE_COMPLETE_TIMEOUT_MS", "80")
        .args(["__complete", "sessions"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(out.stdout.is_empty());
    assert!(t0.elapsed() < Duration::from_secs(2), "應在逾時後快速返回");

    // 4. daemon 有 session 時，輸出目前專案的 session label (不列其他專案)。
    let live_sock = root.join("d.sock");
    let mut daemon = DaemonGuard(
        cmd_with_env(&root, &live_sock)
            .arg("daemon")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    while !live_sock.exists() {
        assert!(Instant::now() < deadline, "daemon 未在時限內建立 socket");
        std::thread::sleep(Duration::from_millis(30));
    }

    let spawn_a = cmd_with_env(&root, &live_sock)
        .args([
            "spawn",
            "--kind",
            "claude-code",
            "--label",
            "worker/alpha",
            "--cwd",
            &proj_a.to_string_lossy(),
            "--transport",
            "structured",
        ])
        .output()
        .unwrap();
    assert!(
        spawn_a.status.success(),
        "spawn a 失敗：{}",
        String::from_utf8_lossy(&spawn_a.stderr)
    );

    let spawn_b = cmd_with_env(&root, &live_sock)
        .args([
            "spawn",
            "--kind",
            "claude",
            "--label",
            "worker/other",
            "--cwd",
            &proj_b.to_string_lossy(),
            "--transport",
            "structured",
        ])
        .output()
        .unwrap();
    assert!(spawn_b.status.success());

    let out_a = cmd_with_env(&root, &live_sock)
        .current_dir(&proj_a)
        .args(["__complete", "sessions"])
        .output()
        .unwrap();
    assert!(out_a.status.success());
    let lines_a: Vec<&str> = std::str::from_utf8(&out_a.stdout)
        .unwrap()
        .lines()
        .collect();
    assert_eq!(lines_a, ["worker/alpha"]);

    // Best-effort graceful shutdown; DaemonGuard::drop kills/reaps if anything failed earlier.
    let _ = cmd_with_env(&root, &live_sock).arg("shutdown").output();
    let _ = daemon.0.wait();
}
