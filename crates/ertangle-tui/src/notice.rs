//! The lasting notice segment of the status bar.

use crate::app::App;
use tr::tr;

/// Something the user should know until it no longer applies. Listed most important first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Notice {
    /// A new binary is installed and this TUI still runs the old one.
    ReopenTui,
}

impl Notice {
    pub(crate) fn text(self) -> String {
        match self {
            Notice::ReopenTui => tr!("執行檔已更新，請重新開啟 TUI 以套用新版"),
        }
    }
}

/// The one notice to show: the first that applies.
pub(crate) fn current(app: &App) -> Option<Notice> {
    app.reopen_needed.then_some(Notice::ReopenTui)
}
