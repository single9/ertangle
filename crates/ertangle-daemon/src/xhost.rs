//! Cross-host addressing (`project@host:target`), project mapping and receive allowlist (T151).
//!
//! Pure resolution helpers only: nothing here is wired into bus routing yet, so single-daemon
//! behavior is unchanged. Defaults deny everything; the root-commit hash is a hint, never applied.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use crate::config::{Config, CrossHostCfg, RemoteHostCfg};
use tr::tr;

/// A parsed `project@host:target` address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrossAddr {
    pub project: String,
    pub host: String,
    pub target: String,
}

/// Why a cross-host address or project could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XHostError {
    Malformed(String),
    UnknownHost(String),
    NoMapping { project: String, host: String },
    NotAllowlisted(String),
}

impl std::fmt::Display for XHostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed(a) => write!(
                f,
                "{}",
                tr!(
                    "跨主機位址格式錯誤: '{a}' (應為 project@host:target)",
                    a = a
                )
            ),
            Self::UnknownHost(h) => write!(
                f,
                "{}",
                tr!("未登記的主機: '{h}' (請先於 :remotes 登記)", h = h)
            ),
            Self::NoMapping { project, host } => write!(
                f,
                "{}",
                tr!(
                    "專案 '{p}' 未設定主機 '{h}' 的對應路徑 ([cross_host.project_map])",
                    p = project,
                    h = host
                )
            ),
            Self::NotAllowlisted(p) => write!(
                f,
                "{}",
                tr!(
                    "專案 '{p}' 未開放接收跨主機訊息 ([cross_host].allow_projects)",
                    p = p
                )
            ),
        }
    }
}

impl std::error::Error for XHostError {}

/// Parses `project@host:target`. Returns `Ok(None)` when the head (before the first `:`) has no
/// `@`, i.e. the address is an ordinary local one and must be routed as before. Hosts must be
/// registered in `remotes`.
pub fn parse_cross_addr(
    input: &str,
    remotes: &BTreeMap<String, RemoteHostCfg>,
) -> Result<Option<CrossAddr>, XHostError> {
    let Some((head, target)) = input.split_once(':') else {
        return Ok(None);
    };
    let Some((project, host)) = head.rsplit_once('@') else {
        return Ok(None);
    };
    let (project, host, target) = (project.trim(), host.trim(), target.trim());
    if project.is_empty() || host.is_empty() || target.is_empty() {
        return Err(XHostError::Malformed(input.to_string()));
    }
    if !remotes.contains_key(host) {
        return Err(XHostError::UnknownHost(host.to_string()));
    }
    Ok(Some(CrossAddr {
        project: project.to_string(),
        host: host.to_string(),
        target: target.to_string(),
    }))
}

fn norm(p: &str) -> &str {
    let t = p.trim_end_matches('/');
    if t.is_empty() {
        p
    } else {
        t
    }
}

fn basename(p: &str) -> &str {
    norm(p).rsplit('/').next().unwrap_or(p)
}

impl CrossHostCfg {
    /// Receive side: whether `project_root` is listed in `allow_projects` (default deny).
    pub fn is_allowed(&self, project_root: &str) -> bool {
        let want = norm(project_root);
        self.allow_projects.iter().any(|p| norm(p) == want)
    }

    /// Receive side check returning a typed error.
    pub fn check_receive(&self, project_root: &str) -> Result<(), XHostError> {
        if self.is_allowed(project_root) {
            Ok(())
        } else {
            Err(XHostError::NotAllowlisted(project_root.to_string()))
        }
    }

    /// Send side: the project path on `host` for a local project (matched by root path or
    /// basename). Missing mapping is an error; nothing is guessed.
    pub fn remote_path(&self, local_project: &str, host: &str) -> Result<&str, XHostError> {
        let key_match = |k: &str| norm(k) == norm(local_project) || k == basename(local_project);
        self.project_map
            .iter()
            .filter(|(k, _)| key_match(k))
            .find_map(|(_, hosts)| hosts.get(host))
            .map(String::as_str)
            .ok_or_else(|| XHostError::NoMapping {
                project: local_project.to_string(),
                host: host.to_string(),
            })
    }
}

impl Config {
    /// Maps a parsed address to the project path on the destination host using `[cross_host]`.
    pub fn resolve_cross_project(&self, addr: &CrossAddr) -> Result<String, XHostError> {
        if !self.remotes.contains_key(&addr.host) {
            return Err(XHostError::UnknownHost(addr.host.clone()));
        }
        self.cross_host
            .remote_path(&addr.project, &addr.host)
            .map(str::to_string)
    }
}

/// Hash of the repository's first root commit, used only as a "possibly the same project" hint.
pub fn root_commit_hash(repo: &Path) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-list", "--max-parents=0", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .min()
        .map(str::to_string)
}

/// Hint only: both sides report the same root commit. Callers must never auto-apply a mapping
/// from this; the user maps projects explicitly.
pub fn root_commit_hint(local: Option<&str>, remote: Option<&str>) -> bool {
    matches!((local, remote), (Some(a), Some(b)) if !a.is_empty() && a == b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remotes() -> BTreeMap<String, RemoteHostCfg> {
        let cfg = Config::parse("[remotes.gpu]\naddr = \"gpu:7420\"\n").unwrap();
        cfg.remotes
    }

    #[test]
    fn parses_registered_host() {
        let a = parse_cross_addr("api@gpu:coordinator", &remotes())
            .unwrap()
            .unwrap();
        assert_eq!(
            a,
            CrossAddr {
                project: "api".into(),
                host: "gpu".into(),
                target: "coordinator".into()
            }
        );
        let b = parse_cross_addr("/w/api@gpu:#topic", &remotes())
            .unwrap()
            .unwrap();
        assert_eq!(
            (b.project.as_str(), b.target.as_str()),
            ("/w/api", "#topic")
        );
    }

    #[test]
    fn local_addresses_pass_through() {
        for s in [
            "api:coordinator",
            "coordinator",
            "*:*",
            "alice@x",
            "api:a@b",
        ] {
            assert_eq!(parse_cross_addr(s, &remotes()), Ok(None), "{s}");
        }
    }

    #[test]
    fn unknown_host_and_malformed_rejected() {
        assert_eq!(
            parse_cross_addr("api@nope:w", &remotes()),
            Err(XHostError::UnknownHost("nope".into()))
        );
        for s in ["@gpu:w", "api@:w", "api@gpu:", "api@gpu: "] {
            assert!(
                matches!(
                    parse_cross_addr(s, &remotes()),
                    Err(XHostError::Malformed(_))
                ),
                "{s}"
            );
        }
    }

    #[test]
    fn allowlist_defaults_to_deny() {
        let c = Config::parse("").unwrap();
        assert!(!c.cross_host.is_allowed("/w/api"));
        assert_eq!(
            c.cross_host.check_receive("/w/api"),
            Err(XHostError::NotAllowlisted("/w/api".into()))
        );
        let c = Config::parse("[cross_host]\nallow_projects = [\"/w/api/\"]\n").unwrap();
        assert!(c.cross_host.is_allowed("/w/api"));
        assert!(!c.cross_host.is_allowed("/w/web"));
    }

    #[test]
    fn project_map_resolution_and_errors() {
        let c = Config::parse(
            "[remotes.gpu]\naddr = \"g:1\"\n[cross_host.project_map.api]\ngpu = \"/srv/api\"\n[cross_host.project_map.\"/w/web\"]\ngpu = \"/srv/web\"\n",
        )
        .unwrap();
        let addr = |p: &str, h: &str| CrossAddr {
            project: p.into(),
            host: h.into(),
            target: "t".into(),
        };
        assert_eq!(
            c.resolve_cross_project(&addr("/w/api", "gpu")).as_deref(),
            Ok("/srv/api")
        );
        assert_eq!(
            c.resolve_cross_project(&addr("/w/web/", "gpu")).as_deref(),
            Ok("/srv/web")
        );
        assert!(matches!(
            c.resolve_cross_project(&addr("/w/other", "gpu")),
            Err(XHostError::NoMapping { .. })
        ));
        assert_eq!(
            c.resolve_cross_project(&addr("api", "nope")),
            Err(XHostError::UnknownHost("nope".into()))
        );
    }

    #[test]
    fn cross_host_is_global_only() {
        let g = Config::parse("").unwrap();
        let l = Config::parse("[cross_host]\nallow_projects = [\"/x\"]\n").unwrap();
        assert!(Config::layered(g, l).cross_host.allow_projects.is_empty());
    }

    #[test]
    fn root_commit_hint_only_on_equal_hashes() {
        assert!(root_commit_hint(Some("abc"), Some("abc")));
        assert!(!root_commit_hint(Some("abc"), Some("abd")));
        assert!(!root_commit_hint(None, Some("abc")));
        assert!(!root_commit_hint(Some(""), Some("")));
    }

    #[test]
    fn root_commit_hash_none_outside_repo() {
        let d = ertangle_test_support::temp_dir("ertangle-xhost-norepo");
        assert_eq!(root_commit_hash(&d.join("missing")), None);
    }
}
