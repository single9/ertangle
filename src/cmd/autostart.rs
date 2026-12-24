//! `ertangle autostart`: start the daemon of this machine at boot. Never contacts a daemon.

use anyhow::Result;
use ertangle_daemon::autostart::{Autostart, Enabled, Status, Trigger};
use tr::tr;

use crate::AutostartCmd;

pub(crate) fn cmd_autostart(cmd: AutostartCmd) -> Result<()> {
    let autostart = Autostart::system()?;
    let lines = match cmd {
        AutostartCmd::On => on_lines(&autostart.on()?),
        AutostartCmd::Off => {
            let off = autostart.off()?;
            let mut lines = vec![if off.was_on {
                tr!("已停用自動執行，執行中的 daemon 與 session 不受影響")
            } else {
                tr!("自動執行原本就未啟用")
            }];
            if off.linger {
                lines.push(tr!(
                    "linger 仍維持啟用 (其他使用者服務可能需要)，不需要時可執行 `loginctl disable-linger`"
                ));
            }
            lines
        }
        AutostartCmd::Status => status_lines(&autostart.status()),
    };
    for line in lines {
        println!("{line}");
    }
    Ok(())
}

fn on_lines(on: &Enabled) -> Vec<String> {
    let mut lines = vec![match on.trigger {
        Trigger::Boot => tr!("已啟用：開機時啟動 daemon (已啟用 linger，不需要先登入)"),
        Trigger::Login => tr!("已啟用：登入時啟動 daemon"),
    }];
    lines.push(tr!(
        "啟動項目檔：{path}",
        path = on.path.display().to_string()
    ));
    if let Some(error) = &on.linger_error {
        lines.push(tr!(
            "警告：無法啟用 linger ({reason})。要在開機時啟動，請手動執行：{command}",
            reason = error.reason.clone(),
            command = error.command.clone()
        ));
    }
    lines.push(tr!(
        "啟動後，中斷的 session 會自動接續並消耗配額。在 config.toml 設定 `[agent_spawn] auto_resume = false` 可停用"
    ));
    lines
}

fn status_lines(status: &Status) -> Vec<String> {
    let mut lines = vec![match (status.enabled, status.trigger) {
        (false, _) => tr!("自動執行：關"),
        (true, Trigger::Boot) => tr!("自動執行：開 (開機時)"),
        (true, Trigger::Login) => tr!("自動執行：開 (登入時)"),
    }];
    lines.push(tr!(
        "啟動項目檔：{path}",
        path = status.path.display().to_string()
    ));
    if let Some(exe) = &status.missing_exe {
        lines.push(tr!(
            "警告：啟動項目檔記錄的執行檔 {path} 已不存在，請重新執行 `ertangle autostart on`",
            path = exe.display().to_string()
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ertangle_daemon::autostart::LingerError;

    use super::*;

    #[test]
    fn on_reports_the_trigger_and_a_linger_failure() {
        let mut on = Enabled {
            path: PathBuf::from("/u/x.service"),
            trigger: Trigger::Boot,
            linger_error: None,
        };
        let text = on_lines(&on).join("\n");
        assert!(text.contains("/u/x.service") && text.contains("auto_resume = false"));
        assert!(!text.contains("boom"));
        on.trigger = Trigger::Login;
        on.linger_error = Some(LingerError {
            reason: "boom".into(),
            command: "sudo loginctl enable-linger me".into(),
        });
        let failed = on_lines(&on).join("\n");
        assert!(failed.contains("boom") && failed.contains("sudo loginctl enable-linger me"));
    }

    #[test]
    fn status_warns_about_a_vanished_executable() {
        let mut status = Status {
            enabled: false,
            trigger: Trigger::Boot,
            path: PathBuf::from("/u/x.service"),
            missing_exe: None,
        };
        let off = status_lines(&status);
        assert_eq!(off.len(), 2);
        status.enabled = true;
        status.missing_exe = Some(PathBuf::from("/gone/ertangle"));
        let on = status_lines(&status);
        assert_ne!(on.first(), off.first());
        assert!(on.join("\n").contains("/gone/ertangle"));
    }
}
