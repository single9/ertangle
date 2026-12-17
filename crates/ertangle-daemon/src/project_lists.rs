//! Publishes this host's project lists (`[tui].projects` and `[tui].hidden_projects`) to clients,
//! so a TUI on another host lists the same projects as the one here.

use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use ertangle_core::Event;

use crate::config::{Config, TuiCfg};
use crate::{lock, Shared};

/// How often the config file is checked for changes. The TUI writes it directly.
const CHECK_EVERY: Duration = Duration::from_secs(2);

/// What tells one version of the file from the next; `None` when there is no file.
fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// The `[tui]` settings in the config at `path`; `None` when it cannot be read, for example
/// because it is being edited.
fn read_tui(path: &Path) -> Option<TuiCfg> {
    let parsed = match std::fs::read_to_string(path) {
        Ok(src) => Config::parse(&src).map_err(|e| e.to_string()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e.to_string()),
    };
    match parsed {
        Ok(config) => Some(config.tui),
        Err(e) => {
            tracing::warn!("keeping the last project lists, {path:?} cannot be read: {e}");
            None
        }
    }
}

impl Shared {
    /// Tells clients about the project lists in the config at `path` when they changed. The last
    /// ones stay while the config cannot be read.
    pub(crate) fn publish_project_lists(&self, path: &Path) {
        let Some(tui) = read_tui(path) else {
            return;
        };
        let mut inner = lock(&self.inner);
        if inner.state.registered_projects != tui.projects
            || inner.state.hidden_projects != tui.hidden_projects
        {
            self.emit_locked(
                &mut inner,
                Event::ProjectLists {
                    registered: tui.projects,
                    hidden: tui.hidden_projects,
                },
            );
        }
    }

    /// Publishes the project lists now and again whenever the config file changes.
    pub(crate) fn watch_project_lists(self: &Arc<Self>) {
        let path = self.xhost_config_path();
        let mut seen = stamp(&path);
        self.publish_project_lists(&path);
        let weak = Arc::downgrade(self);
        std::thread::spawn(move || loop {
            std::thread::sleep(CHECK_EVERY);
            let Some(shared) = weak.upgrade() else {
                return;
            };
            let now = stamp(&path);
            if now != seen {
                seen = now;
                shared.publish_project_lists(&path);
            }
        });
    }
}
