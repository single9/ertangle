//! Publishes this host's project lists (`[tui].projects` and `[tui].hidden_projects`) to clients,
//! so a TUI on another host lists the same projects as the one here.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use ertangle_core::Event;

use crate::config::Config;
use crate::{lock, Shared};

/// How often the config file is checked for changes. The TUI writes it directly.
const CHECK_EVERY: Duration = Duration::from_secs(2);

/// What tells one version of the file from the next; `None` when there is no file.
fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

impl Shared {
    /// Tells clients about the project lists in the config at `path` when they changed.
    pub(crate) fn publish_project_lists(&self, path: &Path) {
        let tui = Config::load_file(path).tui;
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
