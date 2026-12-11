//! Advisory lock that queues `ertangle check` runs sharing one cargo target directory.
//!
//! Cargo's build-directory lock does not cover the rustdoc phase, so concurrent
//! runs can rewrite rlibs while another run's doctests are reading them.

use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::ffi::OsString;
use std::fs::{self, File, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use tr::tr;

const LOCK_FILE: &str = ".ertangle-check.lock";
const TIMEOUT_ENV: &str = "ERTANGLE_CHECK_LOCK_TIMEOUT";
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Locks the target directory of the cargo project in `dir`.
///
/// The lock is held until the returned file is dropped (or the process dies).
pub(crate) fn lock_project(dir: &Path) -> Result<File> {
    let env = std::env::var_os("CARGO_TARGET_DIR");
    let target = resolve_target_dir(dir, env, || metadata_target_dir(dir));
    let timeout = parse_timeout(std::env::var_os(TIMEOUT_ENV))?;
    acquire(&target, timeout)
}

fn resolve_target_dir(
    dir: &Path,
    env: Option<OsString>,
    metadata: impl FnOnce() -> Option<PathBuf>,
) -> PathBuf {
    // `join` keeps absolute paths and resolves relative ones as cargo does (from `dir`).
    env.filter(|value| !value.is_empty())
        .map(|value| dir.join(value))
        .or_else(metadata)
        .unwrap_or_else(|| dir.join("target"))
}

fn metadata_target_dir(dir: &Path) -> Option<PathBuf> {
    let output = Command::new("cargo")
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(dir)
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let metadata: Value = serde_json::from_slice(&output.stdout).ok()?;
    metadata
        .get("target_directory")?
        .as_str()
        .map(PathBuf::from)
}

fn parse_timeout(value: Option<OsString>) -> Result<Option<Duration>> {
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let value = value.to_string_lossy();
    let secs = value.trim().parse::<u64>().with_context(|| {
        tr!(
            "ERTANGLE_CHECK_LOCK_TIMEOUT 必須是秒數：{value}",
            value = value
        )
    })?;
    Ok(Some(Duration::from_secs(secs)))
}

fn acquire(target: &Path, timeout: Option<Duration>) -> Result<File> {
    fs::create_dir_all(target).with_context(|| format!("cannot create {}", target.display()))?;
    let path = target.join(LOCK_FILE);
    let mut file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    let start = Instant::now();
    let mut announced = false;
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("cannot lock {}", path.display()));
            }
        }
        if timeout.is_some_and(|limit| start.elapsed() >= limit) {
            bail!(tr!(
                "等待 {dir} 上的另一個 ertangle check 逾時 (pid {pid})",
                dir = target.display(),
                pid = holder_pid(&mut file)
            ));
        }
        if !announced {
            eprintln!(
                "{}",
                tr!(
                    "正在等待 {dir} 上的另一個 ertangle check (pid {pid})…",
                    dir = target.display(),
                    pid = holder_pid(&mut file)
                )
            );
            announced = true;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    record_pid(&mut file).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(file)
}

fn holder_pid(file: &mut File) -> String {
    let mut text = String::new();
    let read = file
        .seek(SeekFrom::Start(0))
        .and_then(|_| file.read_to_string(&mut text));
    match text.trim() {
        pid if read.is_ok() && !pid.is_empty() => pid.to_owned(),
        _ => "?".to_owned(),
    }
}

fn record_pid(file: &mut File) -> std::io::Result<()> {
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    write!(file, "{}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn temp_dir() -> PathBuf {
        ertangle_test_support::temp_dir("ertangle-check-lock")
    }

    #[test]
    fn resolves_target_dir_by_precedence() {
        let dir = Path::new("/project");
        let metadata = || Some(PathBuf::from("/meta"));
        let env = |value: &str| Some(OsString::from(value));
        assert_eq!(
            resolve_target_dir(dir, env("/shared"), metadata),
            Path::new("/shared")
        );
        assert_eq!(
            resolve_target_dir(dir, env("out"), metadata),
            Path::new("/project/out")
        );
        assert_eq!(
            resolve_target_dir(dir, env(""), metadata),
            Path::new("/meta")
        );
        assert_eq!(
            resolve_target_dir(dir, None, || None),
            Path::new("/project/target")
        );
    }

    #[test]
    fn same_target_dir_serializes() {
        let target = temp_dir();
        let first = acquire(&target, None).expect("first lock");
        let (sender, receiver) = mpsc::channel();
        let waiter_target = target.clone();
        let waiter = std::thread::spawn(move || {
            let second = acquire(&waiter_target, None);
            sender.send(second.is_ok()).expect("report");
        });
        assert!(receiver.recv_timeout(Duration::from_millis(500)).is_err());
        drop(first);
        assert_eq!(receiver.recv_timeout(Duration::from_secs(10)), Ok(true));
        waiter.join().expect("join waiter");
    }

    #[test]
    fn different_target_dirs_do_not_block() {
        let _first = acquire(&temp_dir(), None).expect("first lock");
        acquire(&temp_dir(), Some(Duration::ZERO)).expect("second lock");
    }

    #[test]
    fn times_out_while_held() {
        let target = temp_dir();
        let _first = acquire(&target, None).expect("first lock");
        let error = acquire(&target, Some(Duration::from_millis(300))).expect_err("timeout");
        let message = error.to_string();
        assert!(
            message.contains(&std::process::id().to_string()),
            "{message}"
        );
    }

    #[test]
    fn parses_timeout() {
        assert_eq!(parse_timeout(None).ok(), Some(None));
        assert_eq!(
            parse_timeout(Some("5".into())).ok(),
            Some(Some(Duration::from_secs(5)))
        );
        assert!(parse_timeout(Some("soon".into())).is_err());
    }
}
