//! `ertangle-adapter` — Normalization layer for diverse agents.
//!
//! Protocols for each agent (ACP, stream-json, app-server, PTY) are translated here into
//! a uniform set of [`AgentEvent`]s, so layers above the daemon do not need to know which agent is underneath.
//!
//! Structured adapters (native, zero extra dependencies):
//! * [`acp`]: Agent Client Protocol — OpenCode (`opencode acp`), Antigravity (`agy acp`).
//! * [`claude`]: Claude Code's `--input-format/--output-format stream-json`.
//! * [`codex`]: Codex's `codex app-server` (stdio JSON-RPC).
//!
//! Universal fallback:
//! * [`pty`]: PTY passthrough, **works for any CLI agent**.

pub mod acp;
pub mod ansi;
pub mod auth;
pub mod claude;
pub mod codex;
pub mod models;
pub mod pty;
pub mod question;
pub mod sandbox;
pub mod stderr;
pub mod stream;

use anyhow::{bail, Context, Result};
use ertangle_core::{
    AgentKind, Cost, Decision, PermissionPolicy, PermissionRequest, SessionId, SessionStatus,
};
use ertangle_protocol::Transport;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use tr::tr;

/// Events sent upward after normalization by the adapter.
#[derive(Debug, Clone)]
pub enum AgentEvent {
    Status(SessionStatus),
    /// Text output from the agent (may contain newlines).
    Output(String),
    /// Continues the last unterminated output line (the first segment of the text is
    /// appended to it), so a mid-line stream pause does not split Markdown constructs.
    OutputAppend(String),
    ToolCall {
        name: String,
        input: String,
        /// `None` = in progress.
        ok: Option<bool>,
        output: Option<String>,
    },
    Permission(PermissionRequest),
    Question(ertangle_core::UserQuestion),
    Cost(Cost),
    Model(String),
    /// Native slash command names of the agent (without `/`).
    Commands(Vec<ertangle_core::CommandInfo>),
    /// Native session ID of the agent (for resumption). Sent only when resumption is possible with this ID.
    NativeId(String),
    /// A title for the conversation, from the agent.
    Title(String),
    /// Quota exhausted / rate limited.
    Limited(String),
    /// Sets a status note for the session (e.g. failure reason).
    Note(String),
    /// Session context usage.
    Context {
        used: u64,
        window: Option<u64>,
    },
    /// Account quota status update.
    Quota(ertangle_core::Quota),
    /// The agent took a user message it was sent (its own echo of the text). Lets a prompt sent
    /// while the agent was busy stop showing as pending exactly when the agent reads it.
    PromptTaken {
        text: String,
        /// The agent finished its earlier turn before taking this one, and stayed busy.
        new_turn: bool,
    },
    /// Process exited.
    Exited(Option<i32>),
    /// The agent's prediction of the next user prompt.
    PromptSuggestion(String),
}

/// All information required to launch a session.
#[derive(Debug, Clone)]
pub struct SessionSpec {
    pub id: SessionId,
    pub kind: AgentKind,
    pub cwd: PathBuf,
    pub transport: Transport,
    /// Custom executable path or name (overrides default PATH lookup).
    pub bin: Option<String>,
    /// Extra command-line arguments.
    pub args: Vec<String>,
    /// Model to use (currently only supported by Claude structured mode).
    pub model: Option<String>,
    /// Reasoning effort (Claude `--effort`, Codex `model_reasoning_effort`, ACP configOption).
    pub effort: Option<String>,
    /// Claude-specific: extra allowed / disallowed tools.
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    /// Read-only mode (achieved via plan mode in Claude).
    pub read_only: bool,
    /// Codex-specific sandbox mode.
    pub sandbox: Option<String>,
    /// Unified outer OS sandbox wrapper (`bwrap` on Linux, `sandbox-exec` on macOS).
    pub outer_sandbox: Option<sandbox::OuterSandboxSpec>,
    /// Extra environment variables.
    pub env: Vec<(String, String)>,
    /// Unified permission policy.
    pub permission: PermissionPolicy,
    /// If the `ertangle` executable path is provided, the adapter injects `ertangle mcp` into the agent at startup.
    pub mcp_exe: Option<PathBuf>,
    /// Collaboration instructions appended to the system prompt (Claude `--append-system-prompt`, Codex `developerInstructions`)
    /// or prepended to a prompt in ACP (first one and after a compaction). OpenCode and PTY get them through MCP instead.
    pub system_append: Option<String>,
    /// First prompt sent immediately after startup.
    pub initial_prompt: Option<String>,
    /// Attachments for the initial prompt.
    pub initial_attachments: Vec<ertangle_core::Attachment>,
    /// Resume an existing conversation: agent's native conversation ID. `None` starts a new conversation.
    pub resume: Option<String>,
    /// Ask the agent to predict the next user prompt (Claude only).
    pub prompt_suggestions: bool,
    /// USD already recorded for the conversation being resumed. ACP agents report the cost of the
    /// whole session, which may include it.
    pub prior_usd: f64,
    /// `Cost::reported_usd` of a resumed session; 0 for a new one or one recorded without it.
    pub prior_reported_usd: f64,
    pub cols: u16,
    pub rows: u16,
}

impl SessionSpec {
    /// Arguments for the `ertangle mcp` child process bound to this session.
    ///
    /// When the adapter delivers `system_append` itself, the MCP server is told not to send the
    /// same collaboration instructions again.
    pub(crate) fn mcp_args(&self) -> Vec<String> {
        let mut args = vec!["mcp".to_string(), "--session".to_string(), self.id.clone()];
        if let Some((_, sock)) = self.env.iter().find(|(k, _)| k == "ERTANGLE_SOCKET") {
            args.push("--socket".to_string());
            args.push(sock.clone());
        }
        let adapter_delivers = !self.instructions_via_mcp()
            && self
                .system_append
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
        if adapter_delivers {
            args.push("--no-instructions".to_string());
        }
        args
    }

    /// Whether the agent gets its collaboration instructions from the MCP server only.
    ///
    /// OpenCode puts MCP `instructions` in its system prompt, where they survive compaction. Text
    /// in front of the first prompt would be summarized away with the rest of the conversation.
    pub(crate) fn instructions_via_mcp(&self) -> bool {
        self.kind == AgentKind::OpenCode && self.mcp_exe.is_some()
    }
}

/// Control handle for a running session.
pub trait AgentControl: Send + Sync {
    /// Sends user input / prompt text.
    fn send_input(&self, text: &str) -> Result<()>;
    /// Sends a prompt with files/images attached. By default inlines attachments into text; adapters supporting image blocks override this.
    fn send_input_with(&self, text: &str, attachments: &[ertangle_core::Attachment]) -> Result<()> {
        self.send_input(&ertangle_core::compose_text(text, attachments, true))
    }
    /// Asks the agent for a short title of `description`, answered with [`AgentEvent::Title`].
    /// Agents that cannot do this without a model turn of their own ignore it.
    fn request_title(&self, description: &str) -> Result<()> {
        let _ = description;
        Ok(())
    }
    /// Interrupts the current turn (without killing the process).
    fn cancel(&self) -> Result<()>;
    /// Interrupts the current turn and delivers any unread pending prompts now.
    fn send_now(&self) -> Result<()> {
        bail!(
            "{}",
            tr!(
                "{transport} 不支援立即送出等待中的提示詞",
                transport = self.transport()
            )
        )
    }
    /// Terminates and kills the process.
    fn kill(&self) -> Result<()>;
    /// Pauses child processes (SIGSTOP, used for idle sleep).
    fn sleep(&self) -> Result<()> {
        Ok(())
    }
    /// Wakes child processes (SIGCONT).
    fn wake(&self) -> Result<()> {
        Ok(())
    }
    /// Resolves a permission request.
    fn resolve_permission(&self, req: &str, decision: Decision) -> Result<()>;
    /// Resolves an interactive user question.
    fn resolve_question(&self, id: &str, answers: &[String]) -> Result<()> {
        let _ = (id, answers);
        bail!(
            "{}",
            tr!("{transport} 不支援回答問題", transport = self.transport())
        )
    }
    /// Actual transport used by this session (for display).
    fn transport(&self) -> &'static str;
    /// Gets the agent main process PID.
    fn pid(&self) -> Option<u32> {
        None
    }
    /// Switches model and/or effort at runtime (takes effect from the next turn).
    /// On success returns the model actually in effect (if reported by the agent); unsupported adapters return a clear error.
    fn set_config(&self, model: Option<&str>, effort: Option<&str>) -> Result<Option<String>> {
        let _ = (model, effort);
        bail!(
            "{}",
            tr!(
                "{transport} 不支援執行期切換 model／effort",
                transport = self.transport()
            )
        )
    }
}

/// Checks if an effort value is valid.
pub fn check_effort(e: &str) -> Result<()> {
    if !EFFORT_LEVELS.contains(&e) {
        bail!(
            "{}",
            tr!(
                "未知的 effort `{e}`；可用：{list}",
                e = e,
                list = EFFORT_LEVELS.join(", ")
            )
        );
    }
    Ok(())
}

/// Builds arguments for `kill -s <NAME> -- <target>`.
///
/// Always use the `-s NAME --` form: procps-ng 4.0.4's `kill -KILL -<pgid>` misparses
/// `-<pgid>` as `-1` (all processes for the user), equivalent to `kill -9 -1`, which logs out the entire desktop.
fn kill_args(sig: &str, target: String) -> [String; 4] {
    let name = sig.trim_start_matches('-').trim_start_matches("SIG");
    ["-s".into(), name.into(), "--".into(), target]
}

fn run_kill(args: [String; 4]) -> Result<()> {
    let status = std::process::Command::new("kill")
        .args(&args)
        .stderr(std::process::Stdio::null())
        .status()
        .with_context(|| tr!("執行 kill 失敗"))?;
    if !status.success() {
        bail!("{}", tr!("kill {args} 失敗", args = args.join(" ")));
    }
    Ok(())
}

/// Sends a Unix signal (e.g. `-STOP` / `-CONT`) to a specific PID.
pub fn signal_pid(pid: u32, sig: &str) -> Result<()> {
    // Never send to 0 / 1 as they refer to "own group" or init.
    if pid <= 1 {
        bail!("{}", tr!("拒絕對 PID {pid} 送訊號", pid = pid));
    }
    run_kill(kill_args(sig, pid.to_string()))
}

/// Sends a Unix signal (e.g. `-STOP` / `-CONT` / `-KILL`) to a specific process group (PGID).
pub fn signal_pgid(pgid: u32, sig: &str) -> Result<()> {
    // Never send to `-0` (own group) or `-1` (all processes).
    if pgid <= 1 {
        bail!("{}", tr!("拒絕對 PID {pid} 送訊號", pid = pgid));
    }
    run_kill(kill_args(sig, format!("-{pgid}")))
}

#[cfg(test)]
mod signal_tests {
    use super::*;

    #[test]
    fn kill_args_never_put_negative_target_before_double_dash() {
        assert_eq!(
            kill_args("-KILL", "-4242".into()),
            ["-s", "KILL", "--", "-4242"]
        );
        assert_eq!(kill_args("-STOP", "42".into()), ["-s", "STOP", "--", "42"]);
        assert_eq!(
            kill_args("SIGCONT", "42".into()),
            ["-s", "CONT", "--", "42"]
        );
    }

    #[test]
    fn refuses_pid_zero_and_one() {
        assert!(signal_pgid(0, "-KILL").is_err());
        assert!(signal_pgid(1, "-KILL").is_err());
        assert!(signal_pid(0, "-KILL").is_err());
        assert!(signal_pid(1, "-KILL").is_err());
    }

    #[test]
    fn pgid_signal_hits_only_the_group() {
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        signal_pgid(child.id(), "-KILL").unwrap();
        let st = child.wait().unwrap();
        assert!(!st.success());
    }
}

/// SSH-related environment variables; agy treats any of them as an SSH session.
const SSH_ENV_VARS: &[&str] = &["SSH_CLIENT", "SSH_CONNECTION", "SSH_TTY"];

/// Environment variables to remove before launching the agent.
///
/// When agy detects an SSH session, it falls back to file-based token storage and cannot read
/// desktop keyring credentials, repeatedly reporting "not logged in". A daemon started from an SSH
/// terminal inherits these variables, so remove them when a keyring is available (D-Bus session present)
/// so agy can read the keyring normally.
pub fn env_removals(kind: &AgentKind) -> &'static [&'static str] {
    let has_dbus = std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|v| !v.is_empty());
    env_removals_for(kind, has_dbus)
}

fn env_removals_for(kind: &AgentKind, has_dbus: bool) -> &'static [&'static str] {
    match kind {
        AgentKind::Antigravity if has_dbus => SSH_ENV_VARS,
        _ => &[],
    }
}

/// Probes whether an executable exists and returns its absolute path.
pub fn which(prog: &str) -> Option<PathBuf> {
    if prog.contains('/') {
        let p = PathBuf::from(prog);
        return p.is_file().then_some(p);
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(prog);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// Finds the agent executable: checks environment variable override first (for testing and custom installs), then searches PATH.
pub fn agent_bin(prog: &str, env_var: &str) -> Option<PathBuf> {
    match ertangle_core::env_var(env_var) {
        Some(p) if !p.is_empty() => which(&p),
        _ => which(prog),
    }
}

/// Valid reasoning effort levels.
pub const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Starts a session and returns a control handle; events stream through `tx`.
///
/// Determines whether to use native structured protocols or PTY passthrough based on `spec.transport`.
/// `Auto` chooses the best native protocol for the agent; falls back to PTY if native startup fails.
pub fn spawn(spec: SessionSpec, tx: Sender<AgentEvent>) -> Result<Box<dyn AgentControl>> {
    // Explicitly reject unsupported granular permission options instead of silently ignoring them.
    let is_claude = matches!(spec.kind, AgentKind::ClaudeCode);
    if let Some(e) = &spec.effort {
        if !EFFORT_LEVELS.contains(&e.as_str()) {
            bail!(
                "{}",
                tr!(
                    "未知的 effort `{e}`；可用：{list}",
                    e = e,
                    list = EFFORT_LEVELS.join(", ")
                )
            );
        }
    }
    let is_codex = matches!(spec.kind, AgentKind::Codex);
    if !is_claude && (!spec.allowed_tools.is_empty() || !spec.disallowed_tools.is_empty()) {
        bail!(
            "{}",
            tr!(
                "{kind} 尚不支援 allowed_tools／disallowed_tools；請改用 claude",
                kind = spec.kind
            )
        );
    }
    if spec.read_only && !is_claude && !is_codex {
        bail!(
            "{}",
            tr!(
                "{kind} 尚不支援 read_only；請改用 claude 或 codex",
                kind = spec.kind
            )
        );
    }
    if spec.sandbox.is_some() && !is_codex {
        bail!("{}", tr!("sandbox 只適用於 codex"));
    }
    // Resumption is only supported via native protocols; do not silently start a new conversation.
    if spec.resume.is_some() {
        if spec.transport == Transport::Pty {
            bail!("{}", tr!("PTY 模式無法接續對話"));
        }
        if matches!(spec.kind, AgentKind::Custom(_)) {
            bail!(
                "{}",
                tr!("{kind} 沒有原生結構化協定，無法接續對話", kind = spec.kind)
            );
        }
    }
    let want_structured = match spec.transport {
        _ if spec.resume.is_some() => true,
        Transport::Pty => false,
        Transport::Structured => true,
        Transport::Auto => supports_structured(&spec.kind),
    };

    let can_fallback_to_pty =
        spec.transport == Transport::Auto && spec.model.is_none() && spec.resume.is_none();

    if want_structured {
        if can_fallback_to_pty {
            // Isolate structured startup on a private channel when PTY fallback is possible:
            // if structured startup fails, dropping `srx` prevents any late events (especially a
            // stale `AgentEvent::Exited` from its reaper thread) from killing the fallback PTY session.
            let (stx, srx) = std::sync::mpsc::channel();
            match structured_start(spec.clone(), stx) {
                Ok(ctl) => {
                    std::thread::spawn(move || {
                        for ev in srx {
                            if tx.send(ev).is_err() {
                                break;
                            }
                        }
                    });
                    return Ok(ctl);
                }
                Err(e) => {
                    tracing::warn!("{} 原生協定啟動失敗，退回 PTY：{e}", spec.kind);
                }
            }
        } else {
            return structured_start(spec, tx);
        }
    }

    if let Some(m) = &spec.model {
        if spec.transport != Transport::Pty {
            bail!(
                "{}",
                tr!(
                    "{kind} 尚不支援以結構化模式指定 model ({m})；請改用 --transport pty 並以參數傳入",
                    kind = spec.kind,
                    m = m
                )
            );
        }
    }
    let (prog, _) = spec.kind.pty_command();
    let target = spec.bin.as_deref().unwrap_or(prog);
    if which(target).is_none() {
        bail!("{}", tr!("找不到 `{prog}`，請先安裝", prog = target));
    }
    pty::start(spec, tx)
}

/// Whether this agent has a native structured protocol available.
pub fn supports_structured(kind: &AgentKind) -> bool {
    match kind {
        AgentKind::OpenCode | AgentKind::Antigravity | AgentKind::Copilot => {
            kind.acp_command().is_some()
        }
        AgentKind::ClaudeCode => agent_bin("claude", "ERTANGLE_CLAUDE_BIN").is_some(),
        AgentKind::Codex => which("codex").is_some(),
        AgentKind::Custom(_) => false,
    }
}

/// Checks whether the corresponding structured agent binary is installed in local `$PATH`.
pub fn is_installed(kind: &AgentKind) -> bool {
    match kind {
        AgentKind::ClaudeCode => agent_bin("claude", "ERTANGLE_CLAUDE_BIN").is_some(),
        _ => is_installed_with(kind, |prog| which(prog).is_some()),
    }
}

fn is_installed_with<F: Fn(&str) -> bool>(kind: &AgentKind, has_bin: F) -> bool {
    match kind {
        AgentKind::OpenCode | AgentKind::Antigravity | AgentKind::Copilot => {
            kind.acp_command().is_some_and(|(prog, _)| has_bin(prog))
        }
        AgentKind::ClaudeCode => has_bin("claude"),
        AgentKind::Codex => has_bin("codex"),
        AgentKind::Custom(_) => false,
    }
}

/// Starts the corresponding native structured adapter based on agent kind.
fn structured_start(spec: SessionSpec, tx: Sender<AgentEvent>) -> Result<Box<dyn AgentControl>> {
    match spec.kind {
        AgentKind::OpenCode | AgentKind::Antigravity | AgentKind::Copilot => {
            let (prog, _) = spec
                .kind
                .acp_command()
                .with_context(|| tr!("此 agent 不支援 ACP"))?;
            let target = spec.bin.as_deref().unwrap_or(prog);
            if which(target).is_none() {
                bail!(
                    "{}",
                    tr!(
                        "找不到 `{target}`，請先安裝或改用 --transport pty",
                        target = target
                    )
                );
            }
            acp::start(spec, tx)
        }
        AgentKind::ClaudeCode => {
            let target = spec.bin.as_deref().unwrap_or("claude");
            if spec.bin.is_none() && ertangle_core::env_var_os("ERTANGLE_CLAUDE_BIN").is_some() {
                // Handled by claude::start via ERTANGLE_CLAUDE_BIN
            } else if which(target).is_none() {
                bail!(
                    "{}",
                    tr!(
                        "找不到 `{target}`，請先安裝或改用 --transport pty",
                        target = target
                    )
                );
            }
            claude::start(spec, tx)
        }
        AgentKind::Codex => {
            let target = spec.bin.as_deref().unwrap_or("codex");
            if which(target).is_none() {
                bail!(
                    "{}",
                    tr!(
                        "找不到 `{target}`，請先安裝或改用 --transport pty",
                        target = target
                    )
                );
            }
            codex::start(spec, tx)
        }
        AgentKind::Custom(_) => bail!(
            "{}",
            tr!("自訂 agent 沒有原生結構化協定，請用 --transport pty")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn auto_fallback_to_pty_does_not_receive_stale_exit_from_failed_acp() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let dir =
            std::env::temp_dir().join(format!("ertangle-adapter-fallback-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let stub = dir.join("fake-opencode");
        std::fs::write(&stub, "#!/bin/sh\nexec cat >/dev/null\n").expect("write stub");
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755))
            .expect("chmod stub");

        let (tx, rx) = mpsc::channel();
        let spec = SessionSpec {
            id: "ses_fallback_test".into(),
            kind: AgentKind::OpenCode,
            cwd: dir.clone(),
            transport: Transport::Auto,
            bin: Some(stub.to_string_lossy().to_string()),
            args: vec![],
            model: None,
            effort: None,
            env: vec![],
            permission: PermissionPolicy::Auto,
            allowed_tools: vec![],
            disallowed_tools: vec![],
            read_only: false,
            sandbox: None,
            outer_sandbox: None,
            mcp_exe: None,
            system_append: None,
            initial_prompt: None,
            initial_attachments: vec![],
            resume: None,
            prompt_suggestions: false,
            prior_usd: 0.0,
            prior_reported_usd: 0.0,
            cols: 80,
            rows: 24,
        };

        let ctl = spawn(spec, tx).expect("fallback to PTY must succeed");
        assert_eq!(ctl.transport(), "pty");

        // Wait longer than the 100ms reaper poll interval: no stale Exited from the aborted ACP
        // attempt may arrive on the live PTY session's channel.
        let deadline = Instant::now() + Duration::from_millis(250);
        while let Some(rem) = deadline.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(rem) {
                Ok(AgentEvent::Exited(code)) => {
                    panic!("received stale Exited({code:?}) while fallback PTY session is live");
                }
                Ok(_) => continue,
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("event channel disconnected while fallback PTY session is live");
                }
            }
        }

        ctl.kill().expect("kill fallback PTY session");
        let kill_deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_exit = false;
        while let Some(rem) = kill_deadline.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(rem) {
                Ok(AgentEvent::Exited(_)) => {
                    saw_exit = true;
                    break;
                }
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        assert!(
            saw_exit,
            "expected Exited after killing fallback PTY session"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn which_finds_sh_and_misses_nonsense() {
        assert!(which("sh").is_some());
        assert!(which("definitely-not-a-real-binary-xyz").is_none());
    }

    #[test]
    fn is_installed_checks_each_agent_binary() {
        let only_agy_and_claude = |bin: &str| matches!(bin, "agy" | "claude");
        assert!(is_installed_with(
            &AgentKind::Antigravity,
            only_agy_and_claude
        ));
        assert!(is_installed_with(
            &AgentKind::ClaudeCode,
            only_agy_and_claude
        ));
        assert!(!is_installed_with(
            &AgentKind::OpenCode,
            only_agy_and_claude
        ));
        assert!(!is_installed_with(&AgentKind::Codex, only_agy_and_claude));
        assert!(!is_installed_with(&AgentKind::Copilot, only_agy_and_claude));
        assert!(is_installed_with(&AgentKind::Copilot, |bin| bin == "copilot"));
        assert!(!is_installed_with(&AgentKind::Custom("foo".into()), |_| {
            true
        }));
    }
}

#[cfg(test)]
mod env_removal_tests {
    use super::*;

    #[test]
    fn agy_drops_ssh_vars_only_when_keyring_reachable() {
        assert_eq!(
            env_removals_for(&AgentKind::Antigravity, true),
            SSH_ENV_VARS
        );
        assert!(env_removals_for(&AgentKind::Antigravity, false).is_empty());
        assert!(env_removals_for(&AgentKind::OpenCode, true).is_empty());
        assert!(env_removals_for(&AgentKind::Codex, true).is_empty());
    }
}
