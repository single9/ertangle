//! Hermetic path resolution for `ertangle-tui`.
//!
//! In normal builds, delegates to `ertangle_daemon::{config_dir, state_dir, default_token_path}`.
//! Under `#[cfg(test)]`, isolates config, state, themes, and token paths into a per-process
//! temporary directory so unit tests never read or mutate the user's real `~/.config/ertangle`
//! or `~/.local/state/ertangle`.

use std::path::PathBuf;

/// Per-process temporary root for `#[cfg(test)]` path isolation.
///
/// This directory is shared across parallel tests in the same test binary: tests may read
/// default config/state paths under it safely, but any test that *writes* config or state
/// MUST use an isolated per-test directory (e.g. `ertangle_test_support::temp_dir(...)`
/// assigned to `app.global_config_path`) so parallel tests never race on the same file.
#[cfg(test)]
pub(crate) fn test_root() -> PathBuf {
    std::env::temp_dir().join(format!("ertangle-tui-test-{}", std::process::id()))
}

/// Global configuration directory (`<config>/ertangle`).
#[cfg(not(test))]
pub(crate) fn config_dir() -> PathBuf {
    ertangle_daemon::config_dir()
}

/// Global configuration directory (`<temp>/ertangle-tui-test-<pid>/config`).
#[cfg(test)]
pub(crate) fn config_dir() -> PathBuf {
    test_root().join("config")
}

/// Persistent state directory (`<state>/ertangle`).
#[cfg(not(test))]
pub(crate) fn state_dir() -> PathBuf {
    ertangle_daemon::state_dir()
}

/// Persistent state directory (`<temp>/ertangle-tui-test-<pid>/state`).
#[cfg(test)]
pub(crate) fn state_dir() -> PathBuf {
    test_root().join("state")
}

/// Directory holding external theme files (`<config_dir>/themes`).
pub(crate) fn themes_dir() -> Option<PathBuf> {
    Some(config_dir().join("themes"))
}

/// Default daemon authentication token file path.
#[cfg(not(test))]
pub(crate) fn default_token_path() -> PathBuf {
    ertangle_daemon::default_token_path()
}

/// Default daemon authentication token file path under the test temp root.
#[cfg(test)]
pub(crate) fn default_token_path() -> PathBuf {
    state_dir().join("daemon.token")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::App;

    #[test]
    fn paths_use_test_temp_root_not_home() {
        let root = test_root();
        assert!(config_dir().starts_with(&root));
        assert!(state_dir().starts_with(&root));
        assert!(default_token_path().starts_with(&root));
        let themes = themes_dir().expect("themes_dir should be Some under test");
        assert!(themes.starts_with(&root));
        if let Some(home) = std::env::var_os("HOME") {
            let home_path = PathBuf::from(home);
            if !root.starts_with(&home_path) {
                assert!(!config_dir().starts_with(&home_path));
                assert!(!state_dir().starts_with(&home_path));
            }
        }
    }

    #[test]
    fn app_new_is_hermetic_and_single_host() {
        let app = App::new();
        assert!(
            app.global_config_path.starts_with(test_root()),
            "global_config_path should be under test_root(), got {}",
            app.global_config_path.display()
        );
        assert!(!app.has_multiple_hosts());
        assert_eq!(app.hosts.len(), 1);
        assert!(app.hosts.contains_key("local"));
    }
}
