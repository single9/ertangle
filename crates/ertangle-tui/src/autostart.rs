//! The "start at boot" setting: runs `systemctl` and `loginctl` off the UI thread.

use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use ertangle_daemon::autostart::{Autostart, Trigger};
use tr::tr;

/// Whether the daemon of this machine starts at boot. Reads files only.
pub(crate) fn enabled() -> bool {
    // Tests must not read the real machine.
    !cfg!(test) && Autostart::system().is_ok_and(|a| a.status().enabled)
}

pub(crate) struct Toggle {
    rx: Option<Receiver<String>>,
    /// Turns it on or off and returns the status line.
    job: fn(bool) -> String,
}

impl Default for Toggle {
    fn default() -> Self {
        Self {
            rx: None,
            job: apply,
        }
    }
}

impl Toggle {
    /// Returns the status line to show meanwhile.
    pub(crate) fn start(&mut self, on: bool) -> String {
        if self.rx.is_some() {
            return tr!("正在設定開機自動執行…");
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let job = self.job;
        std::thread::spawn(move || {
            // A send error only means the TUI is exiting.
            let _ = tx.send(job(on));
        });
        self.rx = Some(rx);
        tr!("正在設定開機自動執行…")
    }

    /// Waits for a running change, so that leaving the TUI does not cut it in half. Returns what
    /// there is to say about it.
    pub(crate) fn finish(&mut self, limit: Duration) -> Option<String> {
        let rx = self.rx.take()?;
        Some(rx.recv_timeout(limit).unwrap_or_else(|_| {
            tr!("開機自動執行的設定未完成，請執行 `ertangle autostart status` 確認")
        }))
    }

    /// The result, once the job has finished.
    pub(crate) fn poll(&mut self) -> Option<String> {
        let line = match self.rx.as_ref()?.try_recv() {
            Ok(line) => line,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                tr!("設定開機自動執行失敗：{e}", e = tr!("背景工作意外中止"))
            }
        };
        self.rx = None;
        Some(line)
    }
}

fn apply(on: bool) -> String {
    let result = Autostart::system().and_then(|autostart| {
        if !on {
            let off = autostart.off()?;
            return Ok(if off.linger {
                tr!("已停用開機自動執行，執行中的 daemon 不受影響，linger 仍維持啟用")
            } else {
                tr!("已停用開機自動執行，執行中的 daemon 不受影響")
            });
        }
        let on = autostart.on()?;
        Ok(match (on.linger_error, on.trigger) {
            (Some(error), _) => tr!(
                "已啟用，但只會在登入時啟動。要在開機時啟動請執行：{command}",
                command = error.command
            ),
            (None, Trigger::Boot) => {
                tr!("已啟用開機自動執行 (含 linger)，中斷的 session 會自動接續並消耗配額")
            }
            (None, Trigger::Login) => {
                tr!("已啟用登入時自動執行，中斷的 session 會自動接續並消耗配額")
            }
        })
    });
    result.unwrap_or_else(|e| tr!("設定開機自動執行失敗：{e}", e = e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(toggle: &mut Toggle) -> Option<String> {
        for _ in 0..500 {
            if let Some(line) = toggle.poll() {
                return Some(line);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    #[test]
    fn leaving_waits_for_the_running_change() {
        static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let mut toggle = Toggle {
            rx: None,
            job: |_| {
                std::thread::sleep(Duration::from_millis(50));
                DONE.store(true, std::sync::atomic::Ordering::SeqCst);
                String::new()
            },
        };
        toggle.start(true);
        assert_eq!(toggle.finish(Duration::from_secs(5)), Some(String::new()));
        assert_eq!(toggle.finish(Duration::ZERO), None);
        assert!(DONE.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn runs_one_change_at_a_time_off_the_ui_thread() {
        let mut toggle = Toggle {
            rx: None,
            job: |on| format!("done {on}"),
        };
        assert_eq!(toggle.poll(), None);
        toggle.start(true);
        toggle.start(false);
        assert_eq!(wait(&mut toggle).as_deref(), Some("done true"));
        assert_eq!(toggle.poll(), None);
    }
}
