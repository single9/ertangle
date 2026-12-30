//! The lasting notice segment of the status bar.

use crate::app::App;
use ertangle_daemon::update::Version;
use tr::tr;

/// Something the user should know until it no longer applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Notice {
    /// The daemon of the active host cannot open a configured listener yet.
    Listener(String),
    /// A new version is installed and the local daemon still runs an older one.
    Installed {
        version: String,
        /// `:restart` would go to another host.
        use_cli: bool,
    },
    /// A new binary is installed and this TUI still runs the old one.
    ReopenTui,
    /// A release that has not been installed yet.
    NewVersion(String),
}

impl Notice {
    pub(crate) fn text(&self) -> String {
        match self {
            Notice::Listener(text) => text.clone(),
            Notice::Installed {
                version,
                use_cli: false,
            } => tr!("{version} 已安裝 · :restart 套用", version = version),
            Notice::Installed { version, .. } => tr!(
                "{version} 已安裝 · 執行 `ertangle restart` 套用",
                version = version
            ),
            Notice::ReopenTui => tr!("執行檔已更新，請重新開啟 TUI 以套用新版"),
            Notice::NewVersion(version) => tr!("有新版 {version} · :update", version = version),
        }
    }
}

/// The installed version, while the local daemon is older than it.
fn installed(app: &App) -> Option<Notice> {
    let installed = app.upgrader.installed.as_ref()?;
    if app.remote_addr.is_some() {
        return None;
    }
    let daemon = app.hosts.get("local")?.daemon_version.as_deref()?;
    (Version::parse(daemon)? < *installed).then(|| Notice::Installed {
        version: installed.to_string(),
        use_cli: app.active_host != "local",
    })
}

/// The newer release, unless it has been installed since the check.
fn new_version(app: &App) -> Option<Notice> {
    let latest = app.upgrader.latest.as_ref()?;
    let installed = app.upgrader.installed.as_ref();
    installed
        .is_none_or(|v| latest > v)
        .then(|| Notice::NewVersion(latest.to_string()))
}

/// The one notice to show: the first that applies.
pub(crate) fn current(app: &App) -> Option<Notice> {
    app.state
        .listener_warnings
        .values()
        .next()
        .map(|w| Notice::Listener(w.clone()))
        .or_else(|| installed(app))
        .or_else(|| app.reopen_needed.then_some(Notice::ReopenTui))
        .or_else(|| new_version(app))
}
