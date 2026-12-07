//! OS-level keep-awake: prevents the system from sleeping while the daemon is running.
//!
//! Disabled by default; enable via global config `[power] keep_awake = true` or `ertangle daemon --keep-awake`.
//! Uses no FFI; instead spawns a platform-native inhibitor subprocess and holds it until [`WakeLock`] is dropped:
//!
//! - macOS: `caffeinate -d -i -m -s -w <pid>` (exits automatically if the daemon exits unexpectedly).
//! - Linux: `systemd-inhibit ... tail --pid=<pid> -f /dev/null`; using `tail --pid` rather than
//!   `sleep infinity` ensures the inhibited command exits if the daemon receives SIGKILL, leaving no orphans.
//! - Other platforms: unsupported; logs a warning and continues unlocked.

use std::process::{Child, Command, Stdio};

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

/// Selects the inhibitor command for the platform; returns `None` on unsupported platforms.
pub fn inhibit_command(platform: Platform, pid: u32) -> Option<InhibitCommand> {
    match platform {
        Platform::MacOs => Some(InhibitCommand {
            program: "caffeinate",
            args: ["-d", "-i", "-m", "-s", "-w"]
                .iter()
                .map(|s| s.to_string())
                .chain(std::iter::once(pid.to_string()))
                .collect(),
        }),
        Platform::Linux => Some(InhibitCommand {
            program: "systemd-inhibit",
            args: vec![
                "--no-ask-password".to_string(),
                "--what=idle:sleep".to_string(),
                "--who=ertangle".to_string(),
                "--why=ertangle daemon active".to_string(),
                "--mode=block".to_string(),
                "tail".to_string(),
                format!("--pid={pid}"),
                "-f".to_string(),
                "/dev/null".to_string(),
            ],
        }),
        Platform::Other => None,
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

impl Launcher for SystemLauncher {
    fn launch(&self, cmd: &InhibitCommand) -> std::io::Result<Box<dyn Inhibitor>> {
        let child = Command::new(cmd.program)
            .args(&cmd.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Box::new(ChildInhibitor(Some(child))))
    }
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
        let Some(cmd) = inhibit_command(platform, pid) else {
            tracing::warn!("keep_awake 已啟用，但此平台不支援防休眠，將以未鎖定狀態繼續");
            return Self::disabled();
        };
        match launcher.launch(&cmd) {
            Ok(inhibitor) => {
                tracing::info!("已啟用防休眠 ({})", cmd.program);
                WakeLock {
                    inner: Some(inhibitor),
                }
            }
            Err(e) => {
                tracing::warn!(
                    "keep_awake 已啟用，但無法啟動 {} ({e})，將以未鎖定狀態繼續",
                    cmd.program
                );
                Self::disabled()
            }
        }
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
            self.launched
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(cmd.clone());
            if self.fail {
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
        let cmd = inhibit_command(Platform::MacOs, 42);
        assert_eq!(
            cmd,
            Some(InhibitCommand {
                program: "caffeinate",
                args: ["-d", "-i", "-m", "-s", "-w", "42"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
            })
        );
    }

    #[test]
    fn linux_uses_systemd_inhibit_bound_to_pid() {
        let cmd = inhibit_command(Platform::Linux, 7);
        assert_eq!(cmd.as_ref().map(|c| c.program), Some("systemd-inhibit"));
        let args = cmd.map(|c| c.args).unwrap_or_default();
        assert!(args.contains(&"--no-ask-password".to_string()));
        assert!(args.contains(&"--what=idle:sleep".to_string()));
        assert!(args.contains(&"--mode=block".to_string()));
        assert!(args.contains(&"--pid=7".to_string()));
    }

    #[test]
    fn other_platform_is_unsupported() {
        assert_eq!(inhibit_command(Platform::Other, 1), None);
        let launcher = FakeLauncher::default();
        let lock = WakeLock::acquire_with(true, Platform::Other, 1, &launcher);
        assert!(!lock.is_active());
        assert!(launcher.launched().is_empty());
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
        assert_eq!(launcher.launched().len(), 1);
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
