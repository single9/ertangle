//! Cloning a project the receiver of a cross-host spawn does not have yet. The URL comes from
//! another host, so only plain transports are accepted and a human approves every clone.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tr::tr;

/// How long `git clone` may take before it is killed.
const CLONE_TIMEOUT: Duration = Duration::from_secs(240);
const MAX_URL_LEN: usize = 2000;
const DEFAULT_CLONE_DIR: &str = "ertangle-projects";

/// The `origin` URL of the repository at `root`, without any embedded credential.
pub(crate) fn origin_url(root: &str) -> Option<String> {
    let out = crate::git::git_output(Path::new(root), &["remote", "get-url", "origin"]).ok()?;
    if !out.status.success() {
        return None;
    }
    let url = strip_credentials(String::from_utf8_lossy(&out.stdout).trim());
    valid_clone_url(&url).then_some(url)
}

/// Drops the userinfo (and query) of a URL. SSH keeps the user name, which is not a secret and
/// is needed to log in; the scp form (`git@host:path`) cannot carry a password.
pub(crate) fn strip_credentials(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, String::new()),
    };
    let (user, host) = match authority.rsplit_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, authority),
    };
    let path = path.split(['?', '#']).next().unwrap_or_default();
    match user.and_then(|u| u.split(':').next()) {
        Some(user) if scheme == "ssh" => format!("{scheme}://{user}@{host}{path}"),
        _ => format!("{scheme}://{host}{path}"),
    }
}

/// Whether `url` is safe to hand to `git clone`: no option injection and no remote helpers
/// (`ext::` runs arbitrary commands).
pub(crate) fn valid_clone_url(url: &str) -> bool {
    if url.is_empty()
        || url.len() > MAX_URL_LEN
        || url.starts_with('-')
        || url.contains("::")
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    match url.split_once("://") {
        Some((scheme, rest)) => {
            matches!(scheme, "https" | "http" | "ssh" | "git" | "file") && !rest.starts_with('-')
        }
        // A local path, or scp-like `[user@]host:path`.
        None => {
            url.starts_with('/')
                || url.split_once(':').is_some_and(|(host, path)| {
                    !host.is_empty() && !host.contains('/') && !path.is_empty()
                })
        }
    }
}

/// Where `name` would be cloned: `<clone_dir>/<name>`. `None` for a name that is not a plain
/// directory name, or when there is no usable base directory.
pub(crate) fn clone_target(clone_dir: Option<&str>, name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.starts_with(['.', '-']) || name.contains(['/', '\\']) {
        return None;
    }
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let base = match clone_dir.map(str::trim).filter(|d| !d.is_empty()) {
        Some(dir) => match dir.strip_prefix("~/") {
            Some(tail) => home()?.join(tail),
            None => PathBuf::from(dir),
        },
        None => home()?.join(DEFAULT_CLONE_DIR),
    };
    base.is_absolute().then(|| base.join(name))
}

/// Clones `url` into `target`, which must not exist yet.
pub(crate) fn git_clone(url: &str, target: &Path) -> Result<(), String> {
    if target.exists() {
        return Err(tr!("目標目錄已存在：{dir}", dir = target.display()));
    }
    let fail = |e: String| tr!("git clone 失敗：{e}", e = e);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| fail(e.to_string()))?;
    }
    let mut cmd = Command::new("git");
    cmd.args([
        "-c",
        "protocol.ext.allow=never",
        "-c",
        "protocol.fd.allow=never",
    ])
    .args(["clone", "--quiet", "--"])
    .arg(url)
    .arg(target)
    .env("GIT_TERMINAL_PROMPT", "0")
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::piped());
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    let mut child = cmd.spawn().map_err(|e| fail(e.to_string()))?;
    // Drained on the side so a chatty clone cannot fill the pipe and stall.
    let stderr = child.stderr.take();
    let errors = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut pipe) = stderr {
            // Diagnostics only: a read error just shortens the message.
            let _ = pipe.read_to_string(&mut text);
        }
        text
    });
    let deadline = Instant::now() + CLONE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(None) => break Err(tr!("逾時")),
            Err(e) => break Err(e.to_string()),
        }
    };
    match status {
        Ok(status) if status.success() => Ok(()),
        other => {
            // Kill is a no-op for an exited child; wait reaps it.
            let _ = child.kill();
            let _ = child.wait();
            let reason = match other {
                Ok(_) => errors.join().unwrap_or_default().trim().to_string(),
                Err(e) => e,
            };
            if target.exists() {
                if let Err(e) = std::fs::remove_dir_all(target) {
                    tracing::warn!("無法清除未完成的 clone {target:?}：{e}");
                }
            }
            Err(fail(crate::xhost::clip_reason(&reason)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_never_leave_the_host() {
        for (url, want) in [
            (
                "https://me:secret@example.com/a/b.git?token=x",
                "https://example.com/a/b.git",
            ),
            ("https://ghp_abc@example.com/a", "https://example.com/a"),
            (
                "ssh://git:pw@example.com:22/a",
                "ssh://git@example.com:22/a",
            ),
            ("git@example.com:a/b.git", "git@example.com:a/b.git"),
            ("/srv/repo.git", "/srv/repo.git"),
        ] {
            assert_eq!(strip_credentials(url), want);
        }
    }

    #[test]
    fn only_plain_clone_urls_are_accepted() {
        for ok in [
            "https://example.com/a.git",
            "ssh://git@example.com/a",
            "git@example.com:a/b.git",
            "/srv/repo.git",
        ] {
            assert!(valid_clone_url(ok), "{ok}");
        }
        for bad in [
            "",
            "-uevil",
            "ext::sh -c id",
            "ext::id",
            "ftp://example.com/a",
            "ssh://-oProxyCommand=id/a",
            "relative/path",
            "https://example.com/a b",
        ] {
            assert!(!valid_clone_url(bad), "{bad:?}");
        }
    }

    #[test]
    fn clone_target_is_always_a_direct_child() {
        let dir = Some("/srv/clones");
        assert_eq!(
            clone_target(dir, "api"),
            Some(PathBuf::from("/srv/clones/api"))
        );
        for bad in ["", "..", ".git", "a/b", "-x"] {
            assert_eq!(clone_target(dir, bad), None, "{bad:?}");
        }
        assert_eq!(clone_target(Some("relative"), "api"), None);
    }
}
