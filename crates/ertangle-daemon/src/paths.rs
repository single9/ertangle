//! Directory and file paths used by the daemon.

use super::*;

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

pub(crate) fn user_tag() -> String {
    std::env::var("USER").unwrap_or_else(|_| "user".into())
}

/// Runtime directory (for sockets).
pub fn runtime_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) => PathBuf::from(d).join("ertangle"),
        None => std::env::temp_dir().join(format!("ertangle-{}", user_tag())),
    }
}

/// Legacy directory name (`termade`); compatibility layer retained until v1.0.
const LEGACY_DIR_NAME: &str = "termade";

/// Migrates the legacy directory to the new path if the new one does not exist and the legacy one does (logs one line);
/// falls back to the legacy path if the move fails so existing data remains readable.
fn migrate_legacy_dir(new: PathBuf, legacy: PathBuf) -> PathBuf {
    if new.exists() || !legacy.is_dir() {
        return new;
    }
    match std::fs::rename(&legacy, &new) {
        Ok(()) => {
            tracing::info!("已把舊目錄 {legacy:?} 搬移到 {new:?}");
            new
        }
        Err(e) => {
            tracing::warn!("搬移舊目錄 {legacy:?} 失敗，繼續使用舊路徑：{e}");
            legacy
        }
    }
}

/// Pure computation of state directory paths (no filesystem access): returns `(new_dir, legacy_dir)`.
fn state_dirs(xdg: Option<PathBuf>, home: Option<PathBuf>) -> (PathBuf, PathBuf) {
    let base = match (xdg, home) {
        (Some(d), _) => d,
        (None, Some(h)) => h.join(".local/state"),
        (None, None) => {
            let t = std::env::temp_dir();
            return (t.join("ertangle-state"), t.join("termade-state"));
        }
    };
    (base.join("ertangle"), base.join(LEGACY_DIR_NAME))
}

/// Pure computation of config directory paths: returns `(new_dir, legacy_dir)`.
fn config_dirs(xdg: Option<PathBuf>, home: Option<PathBuf>) -> (PathBuf, PathBuf) {
    let base = match (xdg, home) {
        (Some(d), _) => d,
        (None, Some(h)) => h.join(".config"),
        (None, None) => {
            let t = std::env::temp_dir();
            return (t.join("ertangle-config"), t.join("termade-config"));
        }
    };
    (base.join("ertangle"), base.join(LEGACY_DIR_NAME))
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from)
}

/// State directory (for event logs); automatically migrates the legacy `termade` directory if needed.
pub fn state_dir() -> PathBuf {
    let (new, legacy) = state_dirs(env_path("XDG_STATE_HOME"), env_path("HOME"));
    migrate_legacy_dir(new, legacy)
}

/// Config directory (for `policy.toml`); automatically migrates the legacy `termade` directory if needed.
pub fn config_dir() -> PathBuf {
    let (new, legacy) = config_dirs(env_path("XDG_CONFIG_HOME"), env_path("HOME"));
    migrate_legacy_dir(new, legacy)
}

/// This daemon's Noise static private key (T163).
pub fn noise_key_path() -> PathBuf {
    state_dir().join("noise_static.key")
}

pub fn socket_path() -> PathBuf {
    socket_path_from(ertangle_core::env_var_os("ERTANGLE_SOCKET"), runtime_dir())
}

/// `ERTANGLE_SOCKET` when set, else `daemon.sock` in the runtime directory.
pub(crate) fn socket_path_from(
    override_path: Option<std::ffi::OsString>,
    runtime_dir: PathBuf,
) -> PathBuf {
    match override_path {
        Some(path) => PathBuf::from(path),
        None => runtime_dir.join("daemon.sock"),
    }
}

pub fn log_path() -> PathBuf {
    state_dir().join("events.jsonl")
}

/// Default remote token path (`~/.local/state/ertangle/remote.token`).
pub fn default_token_path() -> PathBuf {
    state_dir().join("remote.token")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        ertangle_test_support::temp_dir(tag)
    }

    #[test]
    fn dirs_use_xdg_then_home() {
        let (n, l) = state_dirs(Some("/x".into()), Some("/h".into()));
        assert_eq!((n, l), ("/x/ertangle".into(), "/x/termade".into()));
        let (n, l) = config_dirs(None, Some("/h".into()));
        assert_eq!(
            (n, l),
            ("/h/.config/ertangle".into(), "/h/.config/termade".into())
        );
    }

    #[test]
    fn migrates_legacy_dir_once() {
        let base = tmp("mig");
        let (new, legacy) = (base.join("ertangle"), base.join("termade"));
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("events.jsonl"), "x").unwrap();
        assert_eq!(migrate_legacy_dir(new.clone(), legacy.clone()), new);
        assert!(new.join("events.jsonl").is_file());
        assert!(!legacy.exists());
        // Second call is a no-op.
        assert_eq!(migrate_legacy_dir(new.clone(), legacy), new);
    }

    #[test]
    fn keeps_new_dir_when_both_exist() {
        let base = tmp("both");
        let (new, legacy) = (base.join("ertangle"), base.join("termade"));
        std::fs::create_dir_all(&new).unwrap();
        std::fs::create_dir_all(&legacy).unwrap();
        assert_eq!(migrate_legacy_dir(new.clone(), legacy.clone()), new);
        assert!(legacy.exists());
    }

    #[test]
    fn falls_back_to_legacy_when_rename_fails() {
        let base = tmp("fail");
        let legacy = base.join("termade");
        std::fs::create_dir_all(&legacy).unwrap();
        // Parent directory of the new path does not exist, so rename is guaranteed to fail.
        let new = base.join("missing-parent").join("ertangle");
        assert_eq!(migrate_legacy_dir(new, legacy.clone()), legacy);
    }

    #[test]
    fn no_legacy_returns_new() {
        let base = tmp("none");
        let new = base.join("ertangle");
        assert_eq!(migrate_legacy_dir(new.clone(), base.join("termade")), new);
    }
}
