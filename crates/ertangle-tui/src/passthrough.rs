//! Suspend-TUI interactive passthrough (T141): `:login <agent>` and `:shell` / `:interactive [cmd]`.
//!
//! These commands hand the real terminal over to a foreground child process (native CLI login
//! flows, OAuth device-code prompts, interactive shells) and restore the TUI afterwards; see
//! [`crate::run_foreground`] for the suspend/restore guard.

use ertangle_core::AgentKind;
use tr::tr;

use crate::app::App;

/// A foreground command queued by `:login` / `:shell` / `:interactive`, executed by the event loop
/// once the TUI has been suspended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InteractiveCommand {
    /// Executable to launch (resolved through `PATH`).
    pub(crate) program: String,
    /// Arguments passed verbatim to `program`.
    pub(crate) args: Vec<String>,
    /// Ask the daemon to re-probe auth status after the child exits (`:login`).
    pub(crate) refresh_auth: bool,
}

/// Fallback shell when `$SHELL` is unset or empty.
const FALLBACK_SHELL: &str = "/bin/sh";

/// Allowlisted native login command for each built-in agent.
///
/// Custom agents return `None`: only known CLIs may be launched by `:login`. Copilot and
/// Antigravity expose login as an in-app `/login` command, so the CLI is started interactively.
pub(crate) fn login_command_for(
    kind: &AgentKind,
) -> Option<(&'static str, &'static [&'static str])> {
    match kind {
        AgentKind::ClaudeCode => Some(("claude", &["/login"])),
        AgentKind::Codex => Some(("codex", &["login"])),
        AgentKind::OpenCode => Some(("opencode", &["auth", "login"])),
        AgentKind::Copilot => Some(("copilot", &[])),
        AgentKind::Antigravity => Some(("agy", &[])),
        AgentKind::Custom(_) => None,
    }
}

/// Whether local terminal passthrough must be refused: the TUI is driving a remote host, or the
/// whole client is pointed at a remote daemon via `ERTANGLE_REMOTE`.
pub(crate) fn passthrough_blocked(active_host: &str, remote_env: bool) -> bool {
    active_host != "local" || remote_env
}

fn remote_env_set() -> bool {
    ertangle_core::env_var_os("ERTANGLE_REMOTE").is_some()
}

/// Builds the foreground command for `:shell` / `:interactive [cmd]`.
///
/// Without arguments the user's shell is launched; with arguments the command line is run via
/// `<shell> -c` so quoting, pipes, and environment expansion behave as in a normal terminal.
pub(crate) fn parse_interactive(rest: &str, shell: Option<&str>) -> InteractiveCommand {
    let program = shell
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(FALLBACK_SHELL)
        .to_string();
    let cmd = rest.trim();
    let args = if cmd.is_empty() {
        Vec::new()
    } else {
        vec!["-c".to_string(), cmd.to_string()]
    };
    InteractiveCommand {
        program,
        args,
        refresh_auth: false,
    }
}

/// Builds the foreground command for `:login <agent>`, or a user-facing error message.
pub(crate) fn parse_login(rest: &str) -> Result<InteractiveCommand, String> {
    let name = rest.split_whitespace().next().unwrap_or("");
    if name.is_empty() {
        return Err(login_usage());
    }
    let Some((program, args)) = AgentKind::parse(name).as_ref().and_then(login_command_for) else {
        return Err(tr!("不支援登入的 agent：{name}", name = name));
    };
    Ok(InteractiveCommand {
        program: program.to_string(),
        args: args.iter().map(|a| (*a).to_string()).collect(),
        refresh_auth: true,
    })
}

fn login_usage() -> String {
    tr!("用法：:login <claude|codex|opencode|copilot|antigravity>")
}

/// Rejects passthrough on remote connections; returns `true` when the command may proceed.
fn ensure_local(app: &mut App) -> bool {
    if passthrough_blocked(&app.active_host, remote_env_set()) {
        app.status = tr!("遠端 daemon 連線不支援本機終端機互動 (:login / :shell)");
        return false;
    }
    true
}

/// `:login <agent>`: queue the allowlisted native login flow for the event loop.
pub(crate) fn login_command(app: &mut App, rest: &str) {
    if !ensure_local(app) {
        return;
    }
    match parse_login(rest) {
        Ok(cmd) => app.pending_interactive = Some(cmd),
        Err(msg) => app.status = msg,
    }
}

/// `:shell` / `:interactive [cmd]`: queue `$SHELL` (or the given command) for the event loop.
pub(crate) fn interactive_command(app: &mut App, rest: &str) {
    if !ensure_local(app) {
        return;
    }
    let shell = std::env::var("SHELL").ok();
    app.pending_interactive = Some(parse_interactive(rest, shell.as_deref()));
}
