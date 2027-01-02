//! Unified outer OS sandbox wrapper (`bwrap` on Linux, `sandbox-exec` on macOS).

use anyhow::Result;
use ertangle_core::AgentKind;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Sensitive subdirectories under `$HOME` masked by default in the outer sandbox.
const SENSITIVE_HOME_DIRS: &[&str] = &[".ssh", ".aws", ".gnupg", ".kube"];

/// Outer OS-level filesystem/network sandbox mode for spawned agent processes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OuterSandboxMode {
    /// No outer OS sandbox wrapper is applied.
    #[default]
    Off,
    /// Worktree and agent state directories are writable; the rest of the host FS is read-only.
    WorkspaceWrite,
    /// Host FS (including the worktree) is read-only; only agent state/runtime dirs are writable.
    ReadOnly,
}

impl OuterSandboxMode {
    /// Parses a sandbox mode string (`"off"`, `"workspace_write"`, `"read_only"`).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "disabled" => Some(Self::Off),
            "workspace_write" | "workspace-write" => Some(Self::WorkspaceWrite),
            "read_only" | "read-only" => Some(Self::ReadOnly),
            _ => None,
        }
    }

    /// Returns the canonical lowercase snake_case identifier.
    pub fn id(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::WorkspaceWrite => "workspace_write",
            Self::ReadOnly => "read_only",
        }
    }
}

/// Configuration for wrapping an agent command inside an outer OS sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OuterSandboxSpec {
    pub mode: OuterSandboxMode,
    pub worktree: PathBuf,
    #[serde(default)]
    pub extra_rw_paths: Vec<PathBuf>,
    #[serde(default = "default_true")]
    pub allow_network: bool,
}

fn default_true() -> bool {
    true
}

impl OuterSandboxSpec {
    /// Sandbox for a command that a session sandboxed by `self` runs in `cwd` of another session,
    /// whose own sandbox is `target`. Only what both may write stays writable.
    pub fn narrow(&self, target: Option<Self>, cwd: &Path) -> Self {
        let caller_may_write = |p: &Path| {
            (self.mode == OuterSandboxMode::WorkspaceWrite && p.starts_with(&self.worktree))
                || self.extra_rw_paths.iter().any(|rw| p.starts_with(rw))
        };
        let target_mode = target
            .as_ref()
            .map_or(OuterSandboxMode::WorkspaceWrite, |t| t.mode);
        let mode = if target_mode != OuterSandboxMode::ReadOnly && caller_may_write(cwd) {
            OuterSandboxMode::WorkspaceWrite
        } else {
            OuterSandboxMode::ReadOnly
        };
        let (mut extra_rw_paths, target_network) = match target {
            Some(t) => (t.extra_rw_paths, t.allow_network),
            None => (self.extra_rw_paths.clone(), true),
        };
        extra_rw_paths.retain(|p| caller_may_write(p));
        Self {
            mode,
            worktree: cwd.to_path_buf(),
            extra_rw_paths,
            allow_network: self.allow_network && target_network,
        }
    }
}

impl Default for OuterSandboxSpec {
    fn default() -> Self {
        Self {
            mode: OuterSandboxMode::Off,
            worktree: PathBuf::new(),
            extra_rw_paths: Vec::new(),
            allow_network: true,
        }
    }
}

/// Checks whether `bwrap` can create user namespaces and sandboxes normally on Linux.
///
/// Always probes `bwrap` directly rather than short-circuiting on
/// `kernel.apparmor_restrict_unprivileged_userns = 1`, because Ubuntu 24.04+ ships
/// an AppArmor profile that explicitly authorizes `/usr/bin/bwrap` even when
/// unprivileged userns is restricted globally.
#[cfg(target_os = "linux")]
pub fn is_bwrap_usable() -> bool {
    static CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CACHE.get_or_init(|| {
        std::process::Command::new("bwrap")
            .args([
                "--ro-bind",
                "/",
                "/",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--tmpfs",
                "/tmp",
                "--",
                "true",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
}

#[cfg(not(target_os = "linux"))]
pub fn is_bwrap_usable() -> bool {
    true
}

/// Returns the default read-write paths needed by `kind` (its config/state dir and `runtime_dir`).
pub fn default_agent_rw_paths(
    kind: &AgentKind,
    home: &Path,
    runtime_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    match kind {
        AgentKind::ClaudeCode => {
            paths.push(home.join(".claude"));
            paths.push(home.join(".claude.json"));
        }
        AgentKind::Codex => {
            paths.push(home.join(".codex"));
        }
        AgentKind::Antigravity => {
            paths.push(home.join(".gemini"));
        }
        AgentKind::Copilot => {
            paths.push(home.join(".config").join("github-copilot"));
            paths.push(home.join(".copilot"));
        }
        AgentKind::OpenCode => {
            paths.push(home.join(".local").join("share").join("opencode"));
            paths.push(home.join(".config").join("opencode"));
        }
        AgentKind::Custom(_) => {}
    }
    if let Some(rt) = runtime_dir {
        paths.push(rt.to_path_buf());
    }
    paths
}

/// Pure builder for Linux `bwrap` arguments using `path_exists` to check filesystem presence.
pub fn build_bwrap_args_with(
    prog: &str,
    args: &[String],
    spec: &OuterSandboxSpec,
    home: Option<&Path>,
    path_exists: &dyn Fn(&Path) -> bool,
) -> Vec<String> {
    let mut out = vec![
        "--ro-bind".to_string(),
        "/".to_string(),
        "/".to_string(),
        "--dev".to_string(),
        "/dev".to_string(),
        "--proc".to_string(),
        "/proc".to_string(),
        "--tmpfs".to_string(),
        "/tmp".to_string(),
        // Do NOT pass `--die-with-parent`: on Linux `PR_SET_PDEATHSIG` tracks the spawning
        // thread rather than the process, so short-lived RPC threads (e.g. `ertangle_spawn`)
        // would SIGKILL `bwrap` as soon as the request thread exits. Daemon teardown kills sessions.
    ];

    let explicit_rw: BTreeSet<&Path> = spec.extra_rw_paths.iter().map(PathBuf::as_path).collect();

    if let Some(home_dir) = home {
        for sub in SENSITIVE_HOME_DIRS {
            let sensitive = home_dir.join(sub);
            if path_exists(&sensitive) && !explicit_rw.contains(sensitive.as_path()) {
                let s = sensitive.to_string_lossy().into_owned();
                out.push("--tmpfs".to_string());
                out.push(s);
            }
        }
    }

    let mut bound: BTreeSet<PathBuf> = BTreeSet::new();
    if spec.mode == OuterSandboxMode::WorkspaceWrite
        && !spec.worktree.as_os_str().is_empty()
        && path_exists(&spec.worktree)
    {
        let s = spec.worktree.to_string_lossy().into_owned();
        out.push("--bind".to_string());
        out.push(s.clone());
        out.push(s);
        bound.insert(spec.worktree.clone());
    }

    for path in &spec.extra_rw_paths {
        if !path.as_os_str().is_empty() && path_exists(path) && bound.insert(path.clone()) {
            let s = path.to_string_lossy().into_owned();
            out.push("--bind".to_string());
            out.push(s.clone());
            out.push(s);
        }
    }

    if !spec.allow_network {
        out.push("--unshare-net".to_string());
    }

    if !spec.worktree.as_os_str().is_empty() {
        out.push("--chdir".to_string());
        out.push(spec.worktree.to_string_lossy().into_owned());
    }

    out.push("--".to_string());
    out.push(prog.to_string());
    out.extend(args.iter().cloned());
    out
}

/// Builds Linux `bwrap` arguments checking real filesystem paths.
pub fn build_bwrap_args(
    prog: &str,
    args: &[String],
    spec: &OuterSandboxSpec,
    home: Option<&Path>,
) -> Vec<String> {
    build_bwrap_args_with(prog, args, spec, home, &|p| p.exists())
}

fn escape_seatbelt(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Builds a deterministic macOS Seatbelt (SBPL) profile string.
pub fn build_seatbelt_profile(spec: &OuterSandboxSpec, home: Option<&Path>) -> String {
    let mut lines = vec![
        "(version 1)".to_string(),
        "(deny default)".to_string(),
        "(allow process*)".to_string(),
        "(allow signal)".to_string(),
        "(allow sysctl-read)".to_string(),
        "(allow mach-lookup)".to_string(),
        "(allow file-read*)".to_string(),
    ];

    let explicit_rw: BTreeSet<&Path> = spec.extra_rw_paths.iter().map(PathBuf::as_path).collect();

    if let Some(home_dir) = home {
        for sub in SENSITIVE_HOME_DIRS {
            let sensitive = home_dir.join(sub);
            if !explicit_rw.contains(sensitive.as_path()) {
                lines.push(format!(
                    "(deny file-read* (subpath \"{}\"))",
                    escape_seatbelt(&sensitive.to_string_lossy())
                ));
            }
        }
    }

    let mut rw_paths: BTreeSet<PathBuf> = BTreeSet::new();
    if spec.mode == OuterSandboxMode::WorkspaceWrite && !spec.worktree.as_os_str().is_empty() {
        rw_paths.insert(spec.worktree.clone());
    }
    for p in &spec.extra_rw_paths {
        if !p.as_os_str().is_empty() {
            rw_paths.insert(p.clone());
        }
    }
    for sys_tmp in ["/tmp", "/private/tmp", "/var/folders"] {
        rw_paths.insert(PathBuf::from(sys_tmp));
    }

    for p in rw_paths {
        lines.push(format!(
            "(allow file-write* (subpath \"{}\"))",
            escape_seatbelt(&p.to_string_lossy())
        ));
    }
    lines.push("(allow file-write* (literal \"/dev/null\"))".to_string());

    if spec.allow_network {
        lines.push("(allow network*)".to_string());
    }

    lines.join("\n")
}

/// Wraps `(prog, args)` in the outer OS sandbox when `spec.mode != OuterSandboxMode::Off`.
///
/// Fails closed if sandboxing is requested but unavailable on the host.
pub fn wrap_command(
    prog: &str,
    args: &[String],
    spec: &OuterSandboxSpec,
) -> Result<(String, Vec<String>)> {
    if spec.mode == OuterSandboxMode::Off {
        return Ok((prog.to_string(), args.to_vec()));
    }

    #[cfg(target_os = "linux")]
    {
        if !is_bwrap_usable() {
            anyhow::bail!(
                "outer sandbox ({}) requested, but bwrap is unavailable or blocked by userns restrictions (settings: [sandbox] mode, [review] read_only_sandbox)",
                spec.mode.id()
            );
        }
        let bwrap_prog = crate::which("bwrap")
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "bwrap".to_string());
        let home = std::env::var_os("HOME").map(PathBuf::from);
        Ok((
            bwrap_prog,
            build_bwrap_args(prog, args, spec, home.as_deref()),
        ))
    }

    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let profile = build_seatbelt_profile(spec, home.as_deref());
        let mut wrapped = vec!["-p".to_string(), profile, prog.to_string()];
        wrapped.extend(args.iter().cloned());
        Ok(("/usr/bin/sandbox-exec".to_string(), wrapped))
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (prog, args);
        anyhow::bail!(
            "outer sandbox ({}) is not supported on this OS",
            spec.mode.id()
        )
    }
}

/// Convenience helper that wraps `(prog, args)` only when `outer` is `Some` and not `Off`.
pub fn maybe_wrap_command(
    prog: &str,
    args: Vec<String>,
    outer: Option<&OuterSandboxSpec>,
) -> Result<(String, Vec<String>)> {
    match outer {
        Some(spec) if spec.mode != OuterSandboxMode::Off => wrap_command(prog, &args, spec),
        _ => Ok((prog.to_string(), args)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_parse_and_id() {
        assert_eq!(OuterSandboxMode::parse("off"), Some(OuterSandboxMode::Off));
        assert_eq!(
            OuterSandboxMode::parse("workspace_write"),
            Some(OuterSandboxMode::WorkspaceWrite)
        );
        assert_eq!(
            OuterSandboxMode::parse("workspace-write"),
            Some(OuterSandboxMode::WorkspaceWrite)
        );
        assert_eq!(
            OuterSandboxMode::parse("read_only"),
            Some(OuterSandboxMode::ReadOnly)
        );
        assert_eq!(OuterSandboxMode::parse("invalid"), None);
        assert_eq!(OuterSandboxMode::Off.id(), "off");
        assert_eq!(OuterSandboxMode::WorkspaceWrite.id(), "workspace_write");
        assert_eq!(OuterSandboxMode::ReadOnly.id(), "read_only");
    }

    #[test]
    fn narrow_keeps_only_what_both_sessions_may_write() {
        let spec = |mode, wt: &str, rw: &[&str], allow_network| OuterSandboxSpec {
            mode,
            worktree: wt.into(),
            extra_rw_paths: rw.iter().map(PathBuf::from).collect(),
            allow_network,
        };
        use OuterSandboxMode::{ReadOnly, WorkspaceWrite};
        let worker_dir = "/repo/.ertangle/wt/a";
        let worker = spec(WorkspaceWrite, worker_dir, &["/h/.codex", "/run/e"], true);

        // A coordinator in the main repo may write there, so its workers' worktrees stay writable.
        let coordinator = spec(WorkspaceWrite, "/repo", &["/h/.claude", "/run/e"], false);
        assert_eq!(
            coordinator.narrow(Some(worker.clone()), Path::new(worker_dir)),
            spec(WorkspaceWrite, worker_dir, &["/run/e"], false)
        );
        // A sibling worktree and a read-only caller do not.
        let sibling = spec(WorkspaceWrite, "/repo/.ertangle/wt/b", &["/run/e"], true);
        let reviewer = spec(ReadOnly, worker_dir, &["/run/e"], true);
        for caller in [&sibling, &reviewer] {
            assert_eq!(
                caller.narrow(Some(worker.clone()), Path::new(worker_dir)),
                spec(ReadOnly, worker_dir, &["/run/e"], true)
            );
        }
        // A read-only target stays read-only, an unsandboxed one adds no limits of its own.
        assert_eq!(
            coordinator
                .narrow(Some(reviewer.clone()), Path::new(worker_dir))
                .mode,
            ReadOnly
        );
        assert_eq!(
            reviewer.narrow(None, Path::new("/repo")),
            spec(ReadOnly, "/repo", &["/run/e"], true)
        );
    }

    #[test]
    fn wrap_command_off_is_noop() {
        let spec = OuterSandboxSpec {
            mode: OuterSandboxMode::Off,
            worktree: PathBuf::from("/tmp/wt"),
            extra_rw_paths: vec![],
            allow_network: true,
        };
        let (p, a) = wrap_command("claude", &["--help".into()], &spec).unwrap();
        assert_eq!(p, "claude");
        assert_eq!(a, vec!["--help"]);
    }

    #[test]
    fn bwrap_args_workspace_write_masks_sensitive_and_dedups_binds() {
        let home = PathBuf::from("/home/alice");
        let wt = PathBuf::from("/repo/wt1");
        let extra = PathBuf::from("/home/alice/.claude");
        let spec = OuterSandboxSpec {
            mode: OuterSandboxMode::WorkspaceWrite,
            worktree: wt.clone(),
            extra_rw_paths: vec![wt.clone(), extra.clone(), extra.clone()],
            allow_network: false,
        };
        let args =
            build_bwrap_args_with("claude", &["--print".into()], &spec, Some(&home), &|_| true);

        assert!(args.windows(2).any(|w| w == ["--ro-bind", "/"]));
        assert!(!args.contains(&"--die-with-parent".to_string()));
        assert!(args.contains(&"--unshare-net".to_string()));
        assert!(args
            .windows(2)
            .any(|w| w == ["--tmpfs", "/home/alice/.ssh"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--tmpfs", "/home/alice/.aws"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--tmpfs", "/home/alice/.gnupg"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--tmpfs", "/home/alice/.kube"]));

        // Worktree bound once despite appearing in extra_rw_paths
        let wt_bind_count = args
            .windows(3)
            .filter(|w| *w == ["--bind", "/repo/wt1", "/repo/wt1"])
            .count();
        assert_eq!(wt_bind_count, 1);

        // Extra path bound once despite duplicate in extra_rw_paths
        let extra_bind_count = args
            .windows(3)
            .filter(|w| *w == ["--bind", "/home/alice/.claude", "/home/alice/.claude"])
            .count();
        assert_eq!(extra_bind_count, 1);

        // Ends with -- claude --print
        let tail = &args[args.len() - 3..];
        assert_eq!(tail, ["--", "claude", "--print"]);
    }

    #[test]
    fn bwrap_args_read_only_does_not_bind_worktree_and_respects_explicit_sensitive_path() {
        let home = PathBuf::from("/home/alice");
        let ssh = home.join(".ssh");
        let spec = OuterSandboxSpec {
            mode: OuterSandboxMode::ReadOnly,
            worktree: PathBuf::from("/repo/wt1"),
            extra_rw_paths: vec![ssh],
            allow_network: true,
        };
        let args = build_bwrap_args_with("codex", &[], &spec, Some(&home), &|_| true);

        assert!(!args.contains(&"--unshare-net".to_string()));
        assert!(!args
            .windows(3)
            .any(|w| w == ["--bind", "/repo/wt1", "/repo/wt1"]));
        assert!(!args
            .windows(2)
            .any(|w| w == ["--tmpfs", "/home/alice/.ssh"]));
        assert!(args
            .windows(3)
            .any(|w| w == ["--bind", "/home/alice/.ssh", "/home/alice/.ssh"]));
    }

    #[test]
    fn seatbelt_profile_handles_modes_network_and_sensitive_dirs() {
        let home = PathBuf::from("/Users/alice");
        let spec_rw = OuterSandboxSpec {
            mode: OuterSandboxMode::WorkspaceWrite,
            worktree: PathBuf::from("/Users/alice/repo"),
            extra_rw_paths: vec![PathBuf::from("/Users/alice/.claude")],
            allow_network: true,
        };
        let prof_rw = build_seatbelt_profile(&spec_rw, Some(&home));
        assert!(prof_rw.contains("(deny file-read* (subpath \"/Users/alice/.ssh\"))"));
        assert!(prof_rw.contains("(allow file-write* (subpath \"/Users/alice/repo\"))"));
        assert!(prof_rw.contains("(allow file-write* (subpath \"/Users/alice/.claude\"))"));
        assert!(prof_rw.contains("(allow network*)"));

        let spec_ro = OuterSandboxSpec {
            mode: OuterSandboxMode::ReadOnly,
            worktree: PathBuf::from("/Users/alice/repo"),
            extra_rw_paths: vec![PathBuf::from("/Users/alice/.ssh")],
            allow_network: false,
        };
        let prof_ro = build_seatbelt_profile(&spec_ro, Some(&home));
        assert!(!prof_ro.contains("(deny file-read* (subpath \"/Users/alice/.ssh\"))"));
        assert!(prof_ro.contains("(deny file-read* (subpath \"/Users/alice/.aws\"))"));
        assert!(!prof_ro.contains("(allow file-write* (subpath \"/Users/alice/repo\"))"));
        assert!(!prof_ro.contains("(allow network*)"));
    }
}
