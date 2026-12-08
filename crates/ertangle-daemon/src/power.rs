//! OS-level keep-awake: prevents the system from sleeping while the daemon is running.
//!
//! Disabled by default; enable via global config `[power] keep_awake = true` or `ertangle daemon --keep-awake`.
//! Uses no FFI; instead spawns a platform-native inhibitor subprocess and holds it until [`WakeLock`] is dropped:
//!
//! - macOS: `caffeinate -d -i -m -s -w <pid>` (exits automatically if the daemon exits unexpectedly).
//! - Linux: `systemd-inhibit ... tail --pid=<pid> -f /dev/null`; using `tail --pid` rather than
//!   `sleep infinity` ensures the inhibited command exits if the daemon receives SIGKILL, leaving no orphans.
//!   Tries `idle:sleep` first and falls back to `idle` when polkit denies sleep locks (e.g. SSH sessions).
//! - Other platforms: unsupported; logs a warning and continues unlocked.

use std::io::Read;
use std::process::{Child, ChildStderr, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// Current OS type (injectable for testing platform branches).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Linux,
    Other,
}

impl Platform {
    /// Compile-target platform.
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Platform::MacOs
        } else if cfg!(target_os = "linux") {
            Platform::Linux
        } else {
            Platform::Other
        }
    }
}

/// Inhibitor command to spawn (program name and arguments).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InhibitCommand {
    pub program: &'static str,
    pub args: Vec<String>,
}

/// Linux `systemd-inhibit` candidates, strongest first.
///
/// polkit only grants `sleep` block locks to *active local* sessions without a password; a daemon
/// started over SSH or from a background service gets "Access denied". Falling back to `idle` keeps
/// at least the logind idle action blocked in that case.
const LINUX_INHIBIT_WHATS: [&str; 2] = ["idle:sleep", "idle"];

fn systemd_inhibit(what: &str, pid: u32) -> InhibitCommand {
    InhibitCommand {
        program: "systemd-inhibit",
        args: vec![
            "--no-ask-password".to_string(),
            format!("--what={what}"),
            "--who=ertangle".to_string(),
            "--why=ertangle daemon active".to_string(),
            "--mode=block".to_string(),
            "tail".to_string(),
            format!("--pid={pid}"),
            "-f".to_string(),
            "/dev/null".to_string(),
        ],
    }
}

/// Inhibitor commands for the platform, in order of preference; empty on unsupported platforms.
pub fn inhibit_commands(platform: Platform, pid: u32) -> Vec<InhibitCommand> {
    match platform {
        Platform::MacOs => vec![InhibitCommand {
            program: "caffeinate",
            args: ["-d", "-i", "-m", "-s", "-w"]
                .iter()
                .map(|s| s.to_string())
                .chain(std::iter::once(pid.to_string()))
                .collect(),
        }],
        Platform::Linux => LINUX_INHIBIT_WHATS
            .iter()
            .map(|what| systemd_inhibit(what, pid))
            .collect(),
        Platform::Other => Vec::new(),
    }
}

/// An active inhibitor that must be torn down on release.
pub trait Inhibitor: Send {
    /// Releases the inhibitor; must be idempotent and never panic.
    fn release(&mut self);
}

/// Abstraction for spawning an inhibitor (production uses [`SystemLauncher`]; tests can inject a mock).
pub trait Launcher {
    fn launch(&self, cmd: &InhibitCommand) -> std::io::Result<Box<dyn Inhibitor>>;
}

/// Inhibitor backed by a child process.
struct ChildInhibitor(Option<Child>);

impl Inhibitor for ChildInhibitor {
    fn release(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        // Child process may have already exited; kill failure is harmless, and wait reaps it to avoid zombies.
        if let Err(e) = child.kill() {
            tracing::debug!("結束 keep-awake 子處理程序失敗：{e}");
        }
        if let Err(e) = child.wait() {
            tracing::debug!("回收 keep-awake 子處理程序失敗：{e}");
        }
    }
}

/// Launcher that actually spawns system commands.
pub struct SystemLauncher;

/// How long a freshly spawned inhibitor must survive to count as acquired.
///
/// `systemd-inhibit` exits within milliseconds when polkit denies the lock; without this check the
/// daemon would keep a zombie child and wrongly report the lock as active.
const STARTUP_GRACE: Duration = Duration::from_millis(300);
const STARTUP_POLL: Duration = Duration::from_millis(25);

impl Launcher for SystemLauncher {
    fn launch(&self, cmd: &InhibitCommand) -> std::io::Result<Box<dyn Inhibitor>> {
        let mut child = Command::new(cmd.program)
            .args(&cmd.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let deadline = Instant::now() + STARTUP_GRACE;
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait()? {
                return Err(early_exit_error(status, child.stderr.take()));
            }
            std::thread::sleep(STARTUP_POLL);
        }
        // Drop the stderr pipe so a long-lived child never blocks on a full buffer.
        drop(child.stderr.take());
        Ok(Box::new(ChildInhibitor(Some(child))))
    }
}

/// Builds an error describing why the inhibitor exited during startup (includes its stderr).
fn early_exit_error(status: ExitStatus, stderr: Option<ChildStderr>) -> std::io::Error {
    let mut msg = String::new();
    if let Some(mut err) = stderr {
        if let Err(e) = err.read_to_string(&mut msg) {
            tracing::debug!("讀取 keep-awake 子處理程序 stderr 失敗：{e}");
        }
    }
    std::io::Error::other(format!("exited early ({status}): {}", msg.trim()))
}

/// RAII keep-awake lock: prevents system idle sleep while held; releases on drop (or [`WakeLock::release`]).
pub struct WakeLock {
    inner: Option<Box<dyn Inhibitor>>,
}

impl std::fmt::Debug for WakeLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WakeLock")
            .field("active", &self.is_active())
            .finish()
    }
}

impl WakeLock {
    /// Unlocked no-op lock.
    pub fn disabled() -> Self {
        WakeLock { inner: None }
    }

    /// Acquires the lock for the current platform and daemon PID; logs a warning and returns an unlocked lock on failure.
    pub fn acquire(enabled: bool) -> Self {
        Self::acquire_with(
            enabled,
            Platform::current(),
            std::process::id(),
            &SystemLauncher,
        )
    }

    /// Variant with injectable platform and launcher (for testing).
    pub fn acquire_with(
        enabled: bool,
        platform: Platform,
        pid: u32,
        launcher: &dyn Launcher,
    ) -> Self {
        if !enabled {
            return Self::disabled();
        }
        let cmds = inhibit_commands(platform, pid);
        if cmds.is_empty() {
            tracing::warn!("keep_awake 已啟用，但此平台不支援防休眠，將以未鎖定狀態繼續");
            return Self::disabled();
        }
        for cmd in &cmds {
            match launcher.launch(cmd) {
                Ok(inhibitor) => {
                    tracing::info!("已啟用防休眠 ({} {})", cmd.program, cmd.args.join(" "));
                    return WakeLock {
                        inner: Some(inhibitor),
                    };
                }
                Err(e) => tracing::warn!("無法啟動 {} {} ({e})", cmd.program, cmd.args.join(" ")),
            }
        }
        tracing::warn!("keep_awake 已啟用，但所有防休眠方式皆失敗，將以未鎖定狀態繼續");
        Self::disabled()
    }

    /// Whether an inhibitor is actually held.
    pub fn is_active(&self) -> bool {
        self.inner.is_some()
    }

    /// Releases the lock early (e.g. before `process::exit`, where `Drop` does not run). Idempotent.
    pub fn release(&mut self) {
        if let Some(mut inhibitor) = self.inner.take() {
            inhibitor.release();
        }
    }
}

impl Drop for WakeLock {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct FakeLauncher {
        fail: bool,
        /// Number of initial launches that fail before succeeding.
        fail_first: usize,
        launched: Mutex<Vec<InhibitCommand>>,
        released: Arc<AtomicUsize>,
    }

    struct FakeInhibitor(Arc<AtomicUsize>);

    impl Inhibitor for FakeInhibitor {
        fn release(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Launcher for FakeLauncher {
        fn launch(&self, cmd: &InhibitCommand) -> std::io::Result<Box<dyn Inhibitor>> {
            let mut launched = self.launched.lock().unwrap_or_else(|e| e.into_inner());
            launched.push(cmd.clone());
            if self.fail || launched.len() <= self.fail_first {
                return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing"));
            }
            Ok(Box::new(FakeInhibitor(self.released.clone())))
        }
    }

    impl FakeLauncher {
        fn launched(&self) -> Vec<InhibitCommand> {
            self.launched
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }
    }

    #[test]
    fn macos_uses_caffeinate_bound_to_pid() {
        let cmds = inhibit_commands(Platform::MacOs, 42);
        assert_eq!(
            cmds,
            vec![InhibitCommand {
                program: "caffeinate",
                args: ["-d", "-i", "-m", "-s", "-w", "42"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
            }]
        );
    }

    #[test]
    fn linux_tries_sleep_then_idle_only() {
        let cmds = inhibit_commands(Platform::Linux, 7);
        let whats: Vec<_> = cmds
            .iter()
            .filter_map(|c| c.args.iter().find(|a| a.starts_with("--what=")).cloned())
            .collect();
        assert_eq!(whats, vec!["--what=idle:sleep", "--what=idle"]);
        for cmd in &cmds {
            assert_eq!(cmd.program, "systemd-inhibit");
            assert!(cmd.args.contains(&"--no-ask-password".to_string()));
            assert!(cmd.args.contains(&"--mode=block".to_string()));
            assert!(cmd.args.contains(&"--pid=7".to_string()));
        }
    }

    #[test]
    fn other_platform_is_unsupported() {
        assert!(inhibit_commands(Platform::Other, 1).is_empty());
        let launcher = FakeLauncher::default();
        let lock = WakeLock::acquire_with(true, Platform::Other, 1, &launcher);
        assert!(!lock.is_active());
        assert!(launcher.launched().is_empty());
    }

    #[test]
    fn linux_falls_back_to_idle_when_sleep_denied() {
        let launcher = FakeLauncher {
            fail_first: 1,
            ..Default::default()
        };
        let lock = WakeLock::acquire_with(true, Platform::Linux, 1, &launcher);
        assert!(lock.is_active());
        let launched = launcher.launched();
        assert_eq!(launched.len(), 2);
        assert!(launched
            .get(1)
            .is_some_and(|c| c.args.contains(&"--what=idle".to_string())));
    }

    #[test]
    fn system_launcher_rejects_inhibitor_that_exits_immediately() {
        let cmd = InhibitCommand {
            program: "sh",
            args: vec!["-c".to_string(), "echo denied >&2; exit 1".to_string()],
        };
        let err = SystemLauncher.launch(&cmd).err().map(|e| e.to_string());
        assert!(err.is_some_and(|e| e.contains("denied")));
    }

    #[test]
    fn system_launcher_keeps_long_running_inhibitor() {
        let cmd = InhibitCommand {
            program: "sleep",
            args: vec!["5".to_string()],
        };
        let mut inhibitor = SystemLauncher.launch(&cmd).ok();
        assert!(inhibitor.is_some());
        if let Some(i) = inhibitor.as_mut() {
            i.release();
        }
    }

    #[test]
    fn disabled_never_launches() {
        let launcher = FakeLauncher::default();
        let lock = WakeLock::acquire_with(false, Platform::Linux, 1, &launcher);
        assert!(!lock.is_active());
        assert!(launcher.launched().is_empty());
    }

    #[test]
    fn launch_failure_continues_unlocked() {
        let launcher = FakeLauncher {
            fail: true,
            ..Default::default()
        };
        let lock = WakeLock::acquire_with(true, Platform::Linux, 1, &launcher);
        assert!(!lock.is_active());
        assert_eq!(launcher.launched().len(), 2);
    }

    #[test]
    fn drop_releases_exactly_once() {
        let launcher = FakeLauncher::default();
        let lock = WakeLock::acquire_with(true, Platform::MacOs, 1, &launcher);
        assert!(lock.is_active());
        drop(lock);
        assert_eq!(launcher.released.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn explicit_release_is_idempotent() {
        let launcher = FakeLauncher::default();
        let mut lock = WakeLock::acquire_with(true, Platform::Linux, 1, &launcher);
        lock.release();
        lock.release();
        assert!(!lock.is_active());
        drop(lock);
        assert_eq!(launcher.released.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn child_inhibitor_kills_real_process() {
        let Ok(child) = Command::new("sleep").arg("30").spawn() else {
            return; // Skip in environments without `sleep`
        };
        let mut inh = ChildInhibitor(Some(child));
        inh.release();
        inh.release();
        assert!(inh.0.is_none());
    }
}
