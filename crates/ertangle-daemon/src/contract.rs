//! Daemon-side task contract evaluation.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ertangle_adapter::sandbox::{maybe_wrap_command, OuterSandboxSpec};
use ertangle_core::{now_millis, CheckSnapshot, TaskContract};

use crate::git::{git_output, is_ertangle_status_line, is_provisioned_path, resolve_diff_base};

const VERIFY_TIMEOUT: Duration = Duration::from_secs(300);
const SUMMARY_TAIL_LINES: usize = 10;

/// Result of evaluating a [`TaskContract`] against a working directory.
#[derive(Debug, Clone)]
pub(crate) struct ContractEval {
    pub(crate) violations: Vec<String>,
    pub(crate) check: Option<CheckSnapshot>,
}

/// Evaluates `contract` against `wt_dir`.
///
/// `allow_custom_cmd` must only be `true` for human-created tasks (`task.created_by.is_none()`);
/// agent-created tasks are restricted to the built-in `"check"` / `"ertangle check"` verifier.
/// Both run in `sandbox`, because even the built-in one runs build scripts and tests the agent wrote.
pub(crate) fn evaluate_task_contract(
    wt_dir: &Path,
    contract: &TaskContract,
    allow_custom_cmd: bool,
    sandbox: Option<&OuterSandboxSpec>,
) -> ContractEval {
    let mut violations = Vec::new();
    let mut check = None;

    if contract.require_clean_tree {
        check_clean_tree(wt_dir, &mut violations);
    }

    let need_diff_info = !contract.allowed_paths.is_empty()
        || !contract.forbidden_paths.is_empty()
        || contract.max_diff_lines.is_some();
    if need_diff_info {
        let (changed_files, total_diff_lines) = collect_changed_files_and_lines(wt_dir);
        violations.extend(contract.check_paths(&changed_files));
        if let Some(max) = contract.max_diff_lines {
            if total_diff_lines > max {
                violations.push(format!(
                    "diff line count ({total_diff_lines}) exceeds max_diff_lines ({max})"
                ));
            }
        }
    }

    if let Some(raw_cmd) = contract.verify_cmd.as_deref() {
        let cmd = raw_cmd.trim();
        if !cmd.is_empty() {
            let is_builtin = cmd == "check" || cmd == "ertangle check";
            if !is_builtin && !allow_custom_cmd {
                violations.push(
                    "custom verify_cmd is restricted to human-created tasks (agents must use \"check\" or \"ertangle check\")".to_string(),
                );
            } else {
                let snap = run_verify_cmd(wt_dir, cmd, is_builtin, sandbox, VERIFY_TIMEOUT);
                if !snap.passed {
                    violations.push(format!("verify_cmd `{cmd}` failed: {}", snap.summary));
                }
                check = Some(snap);
            }
        }
    }

    ContractEval { violations, check }
}

fn check_clean_tree(wt_dir: &Path, violations: &mut Vec<String>) {
    let out = match git_output(wt_dir, &["status", "--porcelain"]) {
        Ok(o) if o.status.success() => o,
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
            violations.push(format!("failed to check git status: {err}"));
            return;
        }
        Err(e) => {
            violations.push(format!("failed to check git status: {e}"));
            return;
        }
    };
    let dirty: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty() && !is_ertangle_status_line(line))
        .map(|line| line.trim().to_string())
        .collect();
    if !dirty.is_empty() {
        let preview: Vec<&str> = dirty.iter().take(5).map(String::as_str).collect();
        let suffix = if dirty.len() > 5 { ", ..." } else { "" };
        violations.push(format!(
            "working tree is not clean ({} uncommitted/untracked item(s): {}{})",
            dirty.len(),
            preview.join(", "),
            suffix
        ));
    }
}

fn collect_changed_files_and_lines(wt_dir: &Path) -> (Vec<String>, usize) {
    let mut files = BTreeSet::new();
    let mut total_lines: usize = 0;

    let base_ref = resolve_diff_base(wt_dir).unwrap_or_else(|| "HEAD".to_string());
    if let Ok(out) = git_output(wt_dir, &["diff", "--numstat", &base_ref]) {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let mut parts = line.splitn(3, '\t');
                let added = parts
                    .next()
                    .and_then(|s| s.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                let removed = parts
                    .next()
                    .and_then(|s| s.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                let Some(path) = parts.next().map(str::trim).filter(|p| !p.is_empty()) else {
                    continue;
                };
                if path == ".ertangle" || path.starts_with(".ertangle/") {
                    continue;
                }
                files.insert(path.to_string());
                total_lines = total_lines.saturating_add(added).saturating_add(removed);
            }
        }
    }

    if let Ok(out) = git_output(wt_dir, &["ls-files", "--others", "--exclude-standard"]) {
        if out.status.success() {
            for rel in String::from_utf8_lossy(&out.stdout).lines() {
                let rel = rel.trim();
                if rel.is_empty()
                    || rel == ".ertangle"
                    || rel.starts_with(".ertangle/")
                    || is_provisioned_path(wt_dir, rel)
                {
                    continue;
                }
                if files.insert(rel.to_string()) {
                    let full_path = wt_dir.join(rel);
                    if let Ok(bytes) = std::fs::read(&full_path) {
                        let count = bytes.split(|&b| b == b'\n').count();
                        total_lines = total_lines.saturating_add(count);
                    }
                }
            }
        }
    }

    (files.into_iter().collect(), total_lines)
}

fn run_verify_cmd(
    wt_dir: &Path,
    cmd: &str,
    is_builtin: bool,
    sandbox: Option<&OuterSandboxSpec>,
    timeout: Duration,
) -> CheckSnapshot {
    let ts = now_millis();
    let spawn_failed = |e: String| CheckSnapshot {
        cmd: cmd.to_string(),
        passed: false,
        summary: format!("failed to spawn: {e}"),
        ts,
    };
    let (prog, args) = if is_builtin {
        let exe = std::env::current_exe().unwrap_or_else(|_| "ertangle".into());
        (
            exe.to_string_lossy().into_owned(),
            vec!["check".to_string()],
        )
    } else {
        ("sh".to_string(), vec!["-c".to_string(), cmd.to_string()])
    };
    let (prog, args) = match maybe_wrap_command(&prog, args, sandbox) {
        Ok(wrapped) => wrapped,
        Err(e) => return spawn_failed(e.to_string()),
    };
    let mut command = Command::new(prog);
    command
        .args(args)
        .current_dir(wt_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }

    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => return spawn_failed(e.to_string()),
    };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_handle = std::thread::spawn(move || read_pipe(stdout_pipe));
    let stderr_handle = std::thread::spawn(move || read_pipe(stderr_pipe));

    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    timed_out = true;
                    // The whole group: `bwrap` and `sh` leave their child running, and it holds the
                    // pipes read below. Best-effort cleanup; exit status is irrelevant.
                    #[cfg(unix)]
                    let _ = ertangle_adapter::signal_pgid(child.id(), "-KILL");
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => break None,
        }
    };

    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();
    let passed = !timed_out && status.is_some_and(|s| s.success());
    let summary = if timed_out {
        format!("timed out after {}s", timeout.as_secs())
    } else {
        summarize_output(&stdout, &stderr, passed)
    };

    CheckSnapshot {
        cmd: cmd.to_string(),
        passed,
        summary,
        ts,
    }
}

/// Hard cap on captured bytes per stdout/stderr pipe to prevent OOM from noisy verify commands.
const VERIFY_OUTPUT_MAX_BYTES: usize = 256 * 1024;

fn read_pipe(pipe: Option<impl Read>) -> String {
    let Some(mut p) = pipe else {
        return String::new();
    };
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match p.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let Some(slice) = chunk.get(..n) else {
                    break;
                };
                if buf.len() < VERIFY_OUTPUT_MAX_BYTES {
                    let remain = VERIFY_OUTPUT_MAX_BYTES.saturating_sub(buf.len());
                    let take = remain.min(slice.len());
                    if let Some(part) = slice.get(..take) {
                        buf.extend_from_slice(part);
                    }
                }
                // Continue draining until EOF so the child process never blocks on a full pipe.
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn summarize_output(stdout: &str, stderr: &str, passed: bool) -> String {
    let mut lines: Vec<&str> = stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return if passed {
            "passed".to_string()
        } else {
            "failed with no output".to_string()
        };
    }
    if lines.len() > SUMMARY_TAIL_LINES {
        lines = lines.split_off(lines.len().saturating_sub(SUMMARY_TAIL_LINES));
    }
    lines.join(" | ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    #[test]
    #[cfg(target_os = "linux")]
    fn verify_cmd_runs_in_the_sandbox() {
        use ertangle_adapter::sandbox::OuterSandboxMode;
        let Some(dir) = crate::tests::sandbox_test_dir("verify-sandbox") else {
            return;
        };
        let spec = OuterSandboxSpec {
            mode: OuterSandboxMode::ReadOnly,
            worktree: dir.clone(),
            ..Default::default()
        };
        let verify = |cmd, sandbox| run_verify_cmd(&dir, cmd, false, sandbox, VERIFY_TIMEOUT);
        assert!(!verify("touch marker", Some(&spec)).passed);
        assert!(!dir.join("marker").exists());
        assert!(verify("true", Some(&spec)).passed);
        assert!(verify("touch marker", None).passed);
        fs::remove_dir_all(&dir).expect("remove test dir");
    }

    #[test]
    #[cfg(unix)]
    fn verify_cmd_timeout_kills_children_that_hold_the_pipes() {
        let dir = ertangle_test_support::temp_dir("verify-timeout");
        let started = Instant::now();
        let snap = run_verify_cmd(
            &dir,
            "sleep 30 & wait",
            false,
            None,
            Duration::from_millis(200),
        );
        assert!(!snap.passed);
        assert!(snap.summary.contains("timed out"), "{}", snap.summary);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("git command should run");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_repo() -> PathBuf {
        let dir = ertangle_test_support::temp_dir("ertangle-contract");
        git(&dir, &["init", "-b", "main"]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        fs::create_dir_all(dir.join("src")).expect("mkdir src");
        fs::write(dir.join("src/lib.rs"), "pub fn a() {}\n").expect("write lib.rs");
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-m", "init"]);
        git(&dir, &["checkout", "-b", "worker/test"]);
        dir
    }

    #[test]
    fn evaluate_contract_checks_paths_diff_lines_clean_tree_and_cmd() {
        let repo = init_repo();
        fs::write(
            repo.join("src/lib.rs"),
            "pub fn a() {}\npub fn b() {}\npub fn c() {}\n",
        )
        .expect("modify lib.rs");
        git(&repo, &["add", "src/lib.rs"]);
        git(&repo, &["commit", "-m", "update lib"]);
        fs::write(repo.join("secret.txt"), "1\n2\n3\n").expect("untracked file");

        let contract = TaskContract {
            allowed_paths: vec!["src/**".into()],
            forbidden_paths: vec!["**/secret*".into()],
            verify_cmd: Some("echo bad && exit 1".into()),
            max_diff_lines: Some(2),
            require_clean_tree: true,
        };

        // Agent-created task blocks custom verify_cmd without executing it.
        let agent_eval = evaluate_task_contract(&repo, &contract, false, None);
        assert!(agent_eval.check.is_none());
        assert!(agent_eval.violations.iter().any(|v| v.contains("clean")));
        assert!(agent_eval
            .violations
            .iter()
            .any(|v| v.contains("allowed_paths")));
        assert!(agent_eval
            .violations
            .iter()
            .any(|v| v.contains("forbidden_paths")));
        assert!(agent_eval
            .violations
            .iter()
            .any(|v| v.contains("max_diff_lines")));
        assert!(agent_eval
            .violations
            .iter()
            .any(|v| v.contains("restricted to human-created")));

        // Human-created task executes custom verify_cmd and records CheckSnapshot.
        let human_eval = evaluate_task_contract(&repo, &contract, true, None);
        let snap = human_eval.check.expect("check snapshot recorded");
        assert!(!snap.passed);
        assert!(snap.summary.contains("bad"));

        // Passing contract on clean branch within allowed_paths and diff limit.
        fs::remove_file(repo.join("secret.txt")).expect("remove untracked");
        let ok_contract = TaskContract {
            allowed_paths: vec!["src/**".into()],
            forbidden_paths: vec!["**/secret*".into()],
            verify_cmd: Some("echo all-good".into()),
            max_diff_lines: Some(10),
            require_clean_tree: true,
        };
        let ok_eval = evaluate_task_contract(&repo, &ok_contract, true, None);
        assert!(
            ok_eval.violations.is_empty(),
            "violations: {:?}",
            ok_eval.violations
        );
        let ok_snap = ok_eval.check.expect("check snapshot");
        assert!(ok_snap.passed);
        assert!(ok_snap.summary.contains("all-good"));
    }

    #[test]
    fn read_pipe_caps_output_and_drains_reader() {
        let oversized = vec![b'a'; VERIFY_OUTPUT_MAX_BYTES + 16_384];
        let mut cursor = std::io::Cursor::new(oversized);
        let out = read_pipe(Some(&mut cursor));
        assert_eq!(out.len(), VERIFY_OUTPUT_MAX_BYTES);
        assert_eq!(
            cursor.position() as usize,
            VERIFY_OUTPUT_MAX_BYTES + 16_384,
            "reader must be drained to EOF"
        );
    }
}
