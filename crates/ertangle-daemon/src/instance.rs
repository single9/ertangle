//! One daemon per state directory, and ownership of its socket.
//!
//! The lock, not the socket, says whether a daemon is running: a socket file can be deleted,
//! replaced or looked for in another directory while its daemon goes on holding the Web port.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use tr::tr;

const LOCK_FILE: &str = "daemon.lock";
const RESTART_FILE: &str = "daemon.restarting";
/// How long a restart is waited for before it counts as failed.
const RESTART_WINDOW: Duration = Duration::from_secs(30);

/// The lock of the running daemon, held until the process ends or `exec`s. The descriptor is
/// close-on-exec (the standard library's default), so agents never keep it.
pub(crate) struct InstanceLock(Flock<File>);

/// What the process holding the lock wrote into it.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Holder {
    pub(crate) pid: Option<i32>,
    pub(crate) socket: Option<PathBuf>,
}

impl Holder {
    /// The pid for messages.
    pub(crate) fn pid_text(&self) -> String {
        self.pid.map_or_else(|| "?".into(), |p| p.to_string())
    }
}

/// Takes the lock of `dir`, retrying for `patience`; `None` when another process holds it.
/// Retrying also covers [`holder`], which locks for an instant to look.
pub(crate) fn try_lock(dir: &Path, patience: Duration) -> Result<Option<InstanceLock>> {
    let path = dir.join(LOCK_FILE);
    let failed = || tr!("鎖定 {path} 失敗", path = format!("{path:?}"));
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .with_context(failed)?;
    let deadline = Instant::now() + patience;
    loop {
        match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(lock) => return Ok(Some(InstanceLock(lock))),
            Err((unlocked, Errno::EWOULDBLOCK)) => file = unlocked,
            Err((_, e)) => return Err(anyhow!(e)).with_context(failed),
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

impl InstanceLock {
    /// Writes this process's pid and socket path for clients that cannot find the socket.
    pub(crate) fn record(&self, socket: &Path) -> io::Result<()> {
        let mut text = format!("{}\n", std::process::id()).into_bytes();
        text.extend_from_slice(std::path::absolute(socket)?.as_os_str().as_bytes());
        text.push(b'\n');
        self.0.set_len(0)?;
        self.0.write_all_at(&text, 0)
    }
}

/// The daemon holding the lock of `dir`, or `None` when the lock is free.
pub(crate) fn holder(dir: &Path) -> Option<Holder> {
    let file = File::open(dir.join(LOCK_FILE)).ok()?;
    let Err((mut file, Errno::EWOULDBLOCK)) = Flock::lock(file, FlockArg::LockSharedNonblock)
    else {
        return None;
    };
    let mut bytes = Vec::new();
    // Unreadable content still means the lock is held.
    let _ = file.read_to_end(&mut bytes);
    Some(parse_holder(&bytes))
}

fn parse_holder(bytes: &[u8]) -> Holder {
    // A line without its newline is still being written.
    let mut lines = bytes
        .split_inclusive(|b| *b == b'\n')
        .map(|l| l.strip_suffix(b"\n"));
    let pid = lines
        .next()
        .flatten()
        .and_then(|l| std::str::from_utf8(l).ok()?.parse().ok());
    let socket = lines
        .next()
        .flatten()
        .filter(|l| !l.is_empty())
        .map(|l| PathBuf::from(OsString::from_vec(l.to_vec())));
    Holder { pid, socket }
}

/// Says that the daemon is about to `exec` itself and will have released the lock for a moment.
/// Clients then wait instead of starting one, and whoever does take over resumes the sessions.
pub(crate) fn mark_restarting(dir: &Path) {
    if let Err(e) = fs::write(dir.join(RESTART_FILE), b"") {
        tracing::warn!("無法寫入重啟標記：{e}");
    }
}

/// Whether a restart is under way.
pub(crate) fn restart_pending(dir: &Path) -> bool {
    let modified = fs::metadata(dir.join(RESTART_FILE)).and_then(|m| m.modified());
    modified.is_ok_and(|t| t.elapsed().map_or(true, |age| age < RESTART_WINDOW))
}

/// Ends a restart: returns whether one was under way. Only the lock holder calls this.
pub(crate) fn take_restart(dir: &Path) -> bool {
    let pending = restart_pending(dir);
    // Usually there is no marker to remove.
    let _ = fs::remove_file(dir.join(RESTART_FILE));
    pending
}

fn file_id(path: &Path) -> Option<(u64, u64)> {
    fs::symlink_metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

/// The socket file this daemon bound. Dropping it removes the file, unless something else has
/// taken its place.
pub(crate) struct OwnSocket {
    path: PathBuf,
    id: Option<(u64, u64)>,
}

impl OwnSocket {
    /// Binds `path`, which must not exist.
    pub(crate) fn bind(path: &Path) -> Result<(UnixListener, OwnSocket)> {
        let listener = UnixListener::bind(path)
            .with_context(|| tr!("綁定 {sock} 失敗", sock = format!("{path:?}")))?;
        let own = OwnSocket {
            path: path.to_path_buf(),
            id: file_id(path),
        };
        Ok((listener, own))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the path still leads to the socket bound here.
    pub(crate) fn is_intact(&self) -> bool {
        self.id.is_some() && file_id(&self.path) == self.id
    }
}

impl Drop for OwnSocket {
    fn drop(&mut self) {
        if self.is_intact() {
            // Nothing to do about a failure: the next daemon removes a stale socket.
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        ertangle_test_support::temp_dir(tag)
    }

    fn lock(dir: &Path) -> Option<InstanceLock> {
        try_lock(dir, Duration::ZERO).unwrap()
    }

    #[test]
    fn a_second_lock_is_refused_until_the_first_is_dropped() {
        let dir = tmp("ertangle-lock");
        assert_eq!(holder(&dir), None, "no file yet");
        let first = lock(&dir).unwrap();
        first.record(Path::new("/run/x/daemon.sock")).unwrap();
        assert!(lock(&dir).is_none());
        let expected = Holder {
            pid: i32::try_from(std::process::id()).ok(),
            socket: Some("/run/x/daemon.sock".into()),
        };
        assert_eq!(holder(&dir), Some(expected));
        drop(first);
        assert_eq!(holder(&dir), None);
        assert!(lock(&dir).is_some());
    }

    #[test]
    fn a_child_process_does_not_keep_the_lock() {
        let dir = tmp("ertangle-lock-child");
        let first = lock(&dir).unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        drop(first);
        let again = lock(&dir);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(again.is_some(), "the lock descriptor leaked into the child");
    }

    #[test]
    fn a_lock_that_cannot_be_opened_is_an_error() {
        let dir = tmp("ertangle-lock-none");
        assert!(try_lock(&dir.join("missing"), Duration::ZERO).is_err());
    }

    #[test]
    fn partly_written_or_garbled_content_is_unknown() {
        assert_eq!(parse_holder(b""), Holder::default());
        assert_eq!(parse_holder(b"12"), Holder::default());
        assert_eq!(parse_holder(b"x\n"), Holder::default());
        let pid_only = parse_holder(b"12\n/run/half");
        assert_eq!((pid_only.pid, pid_only.socket), (Some(12), None));
    }

    #[test]
    fn a_restart_marker_is_taken_once() {
        let dir = tmp("ertangle-marker");
        assert!(!take_restart(&dir));
        mark_restarting(&dir);
        assert!(restart_pending(&dir));
        assert!(take_restart(&dir));
        assert!(!restart_pending(&dir));
    }

    #[test]
    fn an_old_restart_marker_is_ignored() {
        let dir = tmp("ertangle-marker-old");
        mark_restarting(&dir);
        let old = std::time::SystemTime::now() - RESTART_WINDOW * 2;
        let file = File::options()
            .write(true)
            .open(dir.join(RESTART_FILE))
            .unwrap();
        file.set_modified(old).unwrap();
        assert!(!restart_pending(&dir));
    }

    #[test]
    fn dropping_removes_only_the_own_socket() {
        let dir = tmp("ertangle-own");
        let path = dir.join("d.sock");
        let (_listener, own) = OwnSocket::bind(&path).unwrap();
        assert!(own.is_intact());
        drop(own);
        assert!(!path.exists());

        let (_listener, own) = OwnSocket::bind(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(!own.is_intact());
        fs::write(&path, "someone else's").unwrap();
        assert!(!own.is_intact());
        drop(own);
        assert!(path.exists());
    }

    #[test]
    fn binding_an_existing_path_fails() {
        let dir = tmp("ertangle-own-exists");
        let path = dir.join("d.sock");
        fs::write(&path, "").unwrap();
        assert!(OwnSocket::bind(&path).is_err());
    }
}
