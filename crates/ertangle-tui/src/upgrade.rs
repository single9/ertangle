//! `:update` and the watch for a newly installed binary. Everything that can block runs on a
//! background thread and reports through a channel.

use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use ertangle_daemon::update::{self, Method, Output, Version};
use tr::tr;

use crate::reload::BinaryStamp;

/// How often the binary on disk is looked at.
const WATCH_INTERVAL: Duration = Duration::from_secs(5);

pub(crate) enum Msg {
    /// Progress of the running update.
    Progress(String),
    /// The update ended with this status line.
    Done(String),
    /// Version of the binary on disk, `None` when it needs no notice.
    Installed(Option<Version>),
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
            }
        }
        (status, changed)
    }
}

#[cfg_attr(test, expect(dead_code, reason = "tests never run a real update"))]
fn update_job(tx: &Sender<Msg>) {
    let line = update_line(tx).unwrap_or_else(|e| tr!("更新失敗：{e}", e = e));
    // A send error only means the TUI is exiting.
    let _ = tx.send(Msg::Done(line));
}

fn update_line(tx: &Sender<Msg>) -> anyhow::Result<String> {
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
    let outcome = update::run(&plan, Output::Capture)?;
    Ok(tr!(
        "已安裝 ertangle {version}",
        version = outcome.installed
    ))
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
    fn runs_one_update_at_a_time() {
        let mut upgrader = Upgrader {
            job: |tx| {
                std::thread::sleep(Duration::from_millis(50));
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
