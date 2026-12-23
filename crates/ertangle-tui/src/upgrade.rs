//! `:update` and the watch for a newly installed binary. Everything that can block runs on a
//! background thread and reports through a channel.

use std::path::Path;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use ertangle_daemon::update::{self, Method, Version};
use tr::tr;

use crate::reload::BinaryStamp;

/// How often the binary on disk is looked at.
const WATCH_INTERVAL: Duration = Duration::from_secs(5);
/// Delay of the first new version check, to leave startup alone.
const RELEASE_DELAY: Duration = Duration::from_secs(3);
/// How often the cached releases are looked at again. The network is asked once a day at most.
const RELEASE_INTERVAL: Duration = Duration::from_secs(60 * 60);

pub(crate) enum Msg {
    /// Progress of the running update.
    Progress(String),
    /// The update ended with this status line.
    Done(String),
    /// Version of the binary on disk, `None` when it needs no notice.
    Installed(Option<Version>),
    /// A newer release worth naming.
    Latest(Option<Version>),
}

pub(crate) struct Upgrader {
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    /// Performs one update; tests replace it, so they never reach the network.
    pub(crate) job: fn(&Sender<Msg>),
    running: bool,
    /// Version installed on this machine, newer or not than the daemon.
    pub(crate) installed: Option<Version>,
    seen: Option<BinaryStamp>,
    checked: Option<Instant>,
    /// Newer release to announce, as of the last look.
    pub(crate) latest: Option<Version>,
    release_due: Option<Instant>,
    /// Looks for a new release; tests replace it.
    pub(crate) release_job: fn(&Path, &Version) -> Option<Version>,
}

impl Default for Upgrader {
    fn default() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self {
            tx,
            rx,
            #[cfg(not(test))]
            job: update_job,
            #[cfg(test)]
            job: |_| {},
            running: false,
            installed: None,
            seen: None,
            checked: None,
            latest: None,
            release_due: None,
            #[cfg(not(test))]
            release_job: find_release,
            #[cfg(test)]
            release_job: |_, _| None,
        }
    }
}

impl Upgrader {
    /// Starts an update and returns the status line. Only one runs at a time.
    pub(crate) fn start(&mut self) -> String {
        if self.running {
            return tr!("更新正在進行中");
        }
        self.running = true;
        let (tx, job) = (self.tx.clone(), self.job);
        std::thread::spawn(move || job(&tx));
        tr!("正在檢查更新…")
    }

    /// Looks at the binary at `stamp`'s path, at most once per [`WATCH_INTERVAL`], and reads its
    /// version in the background when the file changed.
    pub(crate) fn watch(&mut self, stamp: &BinaryStamp) {
        if self.checked.is_some_and(|at| at.elapsed() < WATCH_INTERVAL) {
            return;
        }
        self.checked = Some(Instant::now());
        let Some(now) = BinaryStamp::of(stamp.path.clone()) else {
            return;
        };
        if self.seen.as_ref() == Some(&now) {
            return;
        }
        let path = now.path.clone();
        self.seen = Some(now);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            // A send error only means the TUI is exiting.
            let _ = tx.send(Msg::Installed(update::installed_version(&path)));
        });
    }

    /// Looks for a new release in the background when one is due.
    pub(crate) fn check_releases(&mut self, stamp: &BinaryStamp) {
        let now = Instant::now();
        if *self.release_due.get_or_insert(now + RELEASE_DELAY) > now {
            return;
        }
        self.release_due = Some(now + RELEASE_INTERVAL);
        let running = Version::parse(env!("CARGO_PKG_VERSION"));
        let Some(current) = self.installed.clone().or(running) else {
            return;
        };
        let (tx, job, path) = (self.tx.clone(), self.release_job, stamp.path.clone());
        std::thread::spawn(move || {
            // A send error only means the TUI is exiting.
            let _ = tx.send(Msg::Latest(job(&path, &current)));
        });
    }

    /// Looks again right away, after the setting changed.
    pub(crate) fn recheck_releases(&mut self) {
        self.latest = None;
        self.release_due = Some(Instant::now());
    }

    /// Applies what the background threads reported. Returns the new status line, and whether
    /// anything changed.
    pub(crate) fn poll(&mut self) -> (Option<String>, bool) {
        let mut status = None;
        let mut changed = false;
        while let Ok(msg) = self.rx.try_recv() {
            changed = true;
            match msg {
                Msg::Progress(line) => status = Some(line),
                Msg::Done(line) => {
                    status = Some(line);
                    self.running = false;
                    // Look at the binary right away.
                    self.checked = None;
                }
                Msg::Installed(version) => self.installed = version,
                Msg::Latest(version) => self.latest = version,
            }
        }
        (status, changed)
    }
}

#[cfg_attr(test, expect(dead_code, reason = "tests never reach the network"))]
fn find_release(exe: &Path, current: &Version) -> Option<Version> {
    let path = crate::paths::config_dir().join("config.toml");
    let config = ertangle_daemon::config::Config::load_file(&path);
    config
        .update
        .check()
        .then(|| update::new_version(exe, current))
        .flatten()
}

#[cfg_attr(test, expect(dead_code, reason = "tests never run a real update"))]
fn update_job(tx: &Sender<Msg>) {
    let line = update_line(tx).unwrap_or_else(|e| tr!("更新失敗：{e}", e = e));
    // A send error only means the TUI is exiting.
    let _ = tx.send(Msg::Done(line));
}

fn update_line(tx: &Sender<Msg>) -> anyhow::Result<String> {
    // Started by another TUI, on the command line, or before this TUI was reloaded.
    if update::in_progress() {
        return Ok(tr!("更新正在進行中"));
    }
    let plan = update::plan()?;
    if plan.method == Method::Source {
        return Ok(tr!(
            "原始碼建置的版本不會自動更新，請在原始碼目錄執行 `git pull` 後重新建置"
        ));
    }
    let Some(latest) = plan.upgrade() else {
        return Ok(tr!(
            "已是最新版本 ({version})",
            version = plan.current.to_string()
        ));
    };
    let latest = latest.to_string();
    let progress = if plan.method.compiles() {
        tr!(
            "正在安裝 ertangle {version}，cargo install 需要編譯，會花較久時間…",
            version = latest
        )
    } else {
        tr!("正在安裝 ertangle {version}…", version = latest)
    };
    // A send error only means the TUI is exiting.
    let _ = tx.send(Msg::Progress(progress));
    let installed = update::run_detached(&plan)?;
    Ok(tr!("已安裝 ertangle {version}", version = installed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(upgrader: &mut Upgrader) -> Option<String> {
        for _ in 0..500 {
            if let (status, true) = upgrader.poll() {
                return status;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    #[test]
    fn checks_releases_after_a_delay_and_again_on_request() {
        let mut upgrader = Upgrader {
            release_job: |_, _| Version::parse("99.0.0"),
            ..Default::default()
        };
        let stamp = BinaryStamp::current().unwrap();
        upgrader.check_releases(&stamp);
        assert_eq!(upgrader.poll(), (None, false));
        upgrader.recheck_releases();
        upgrader.check_releases(&stamp);
        wait(&mut upgrader);
        assert_eq!(upgrader.latest, Version::parse("99.0.0"));
    }

    #[test]
    fn runs_one_update_at_a_time() {
        let mut upgrader = Upgrader {
            job: |tx| {
                let _ = tx.send(Msg::Done("done".into()));
            },
            ..Default::default()
        };
        assert_eq!(upgrader.start(), tr!("正在檢查更新…"));
        assert_eq!(upgrader.start(), tr!("更新正在進行中"));
        assert_eq!(wait(&mut upgrader).as_deref(), Some("done"));
        assert_eq!(upgrader.start(), tr!("正在檢查更新…"));
    }
}
