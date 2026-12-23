//! `ertangle update`: install the latest version on this machine.

use anyhow::Result;
use ertangle_daemon::update::{self, Method, Output};
use tr::tr;

pub(crate) fn cmd_update() -> Result<()> {
    ertangle_daemon::detach_if_requested();
    let plan = update::plan()?;
    if plan.method == Method::Source {
        println!(
            "{}",
            tr!(
                "{path} 是從原始碼建置的，未做任何變更。請在原始碼目錄執行 `git pull`，再用 `make install` (或原本的建置方式) 更新",
                path = plan.exe.display().to_string()
            )
        );
        return Ok(());
    }
    let Some(latest) = plan.upgrade() else {
        println!(
            "{}",
            tr!(
                "已是最新版本 ({version})",
                version = plan.current.to_string()
            )
        );
        if let Some(daemon) = update::outdated_daemon(&plan.current) {
            print_restart_hint(daemon);
        }
        return Ok(());
    };
    println!(
        "{}",
        tr!(
            "更新 ertangle {current} → {latest} (安裝方式：{method})",
            current = plan.current.to_string(),
            latest = latest.to_string(),
            method = plan.method.name()
        )
    );
    if plan.method.compiles() {
        println!("{}", tr!("cargo install 會從原始碼編譯，需要比較久的時間"));
    }
    let outcome = update::run(&plan, Output::Stream)?;
    println!(
        "{}",
        tr!("已安裝 ertangle {version}", version = outcome.installed)
    );
    if let Some(daemon) = outcome.daemon {
        print_restart_hint(daemon);
    }
    Ok(())
}

fn print_restart_hint(daemon: String) {
    // `ertangle restart` alone would go to the remote daemon.
    let command = if ertangle_daemon::remote_daemon_addr().is_some() {
        "env -u ERTANGLE_REMOTE ertangle restart"
    } else {
        "ertangle restart"
    };
    println!(
        "{}",
        tr!(
            "執行中的 daemon 仍是 {version}，執行 `{command}` 套用新版本",
            version = daemon,
            command = command
        )
    );
}
