//! `ertangle-core` — Domain model.
//!
//! Contains environment-agnostic types only: agent kinds, sessions, events, message bus, tasks.
//! The daemon, adapter, and TUI all share this set of types, making it the contract for the entire system.
//!
//! Design principles:
//! * **Event is the single source of truth**: all state is the result of folding events into [`State`].
//! * Events are serializable, persistable, and replayable, enabling TUIs to rebuild views seamlessly after disconnects.

pub mod auth;
pub mod contract;
pub mod highlight;
pub mod i18n;
pub mod policy;
pub mod risk;

pub use auth::{AuthState, AuthStatus};
pub use contract::{CheckSnapshot, SessionCheckpoint, TaskContract};

/// Package version with short git commit hash when available.
pub const VERSION_WITH_HASH: &str = env!("ERTANGLE_VERSION_WITH_HASH");

pub use policy::{
    grant_keys, is_mcp_tool, view_request, Denial, PolicyEngine, RequestKind, RequestView,
    RiskAction, RiskRules, Verdict,
};
pub use risk::{Risk, RiskContext, RiskKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};
use tr::tr;

/// Default idle TTL (1 hour in ms) before prompt cache is considered cold.
pub const CACHE_COLD_TTL_MS: u64 = 3_600_000;
/// Default minimum context tokens before showing a cold-cache hint.
pub const CACHE_COLD_MIN_TOKENS: u64 = 150_000;

/// Environment variable prefix for the legacy name (termade); compatibility layer retained until v1.0.
const LEGACY_ENV_PREFIX: &str = "TERMADE_";
const ENV_PREFIX: &str = "ERTANGLE_";

/// Maps `ERTANGLE_X` to legacy `TERMADE_X`; names not starting with `ERTANGLE_` have no legacy counterpart.
fn legacy_env_name(name: &str) -> Option<String> {
    name.strip_prefix(ENV_PREFIX)
        .map(|rest| format!("{LEGACY_ENV_PREFIX}{rest}"))
}

/// Reads environment variable with injected lookup function: reads new name first, falls back to legacy name if unset.
fn env_lookup<T>(name: &str, get: impl Fn(&str) -> Option<T>) -> Option<T> {
    get(name).or_else(|| legacy_env_name(name).and_then(|old| get(&old)))
}

/// Reads environment variable (`ERTANGLE_X`, falling back to legacy `TERMADE_X` if unset); non-unicode values treated as unset.
pub fn env_var(name: &str) -> Option<String> {
    env_lookup(name, |k| std::env::var(k).ok())
}

/// Same as [`env_var`], but returns raw `OsString`.
pub fn env_var_os(name: &str) -> Option<std::ffi::OsString> {
    env_lookup(name, |k| std::env::var_os(k))
}

#[cfg(test)]
mod env_compat_tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(map: &HashMap<&str, &str>, name: &str) -> Option<String> {
        env_lookup(name, |k| map.get(k).map(|v| v.to_string()))
    }

    #[test]
    fn prefers_new_name() {
        let m = HashMap::from([("ERTANGLE_X", "new"), ("TERMADE_X", "old")]);
        assert_eq!(lookup(&m, "ERTANGLE_X").as_deref(), Some("new"));
    }

    #[test]
    fn falls_back_to_legacy_name() {
        let m = HashMap::from([("TERMADE_X", "old")]);
        assert_eq!(lookup(&m, "ERTANGLE_X").as_deref(), Some("old"));
    }

    #[test]
    fn unset_returns_none_and_other_prefixes_have_no_legacy() {
        let m = HashMap::from([("TERMADE_X", "old")]);
        assert_eq!(lookup(&m, "ERTANGLE_Y"), None);
        assert_eq!(lookup(&m, "OTHER_X"), None);
        assert_eq!(legacy_env_name("HOME"), None);
    }
}

/// Current time (Unix epoch milliseconds).
pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Generates a prefixed random ID, e.g. `ses_3f2a…`.
pub fn new_id(prefix: &str) -> String {
    let u = uuid::Uuid::new_v4().simple().to_string();
    format!("{prefix}_{}", &u[..12])
}

pub type SessionId = String;
pub type MsgId = String;
pub type TaskId = String;

/// Monotonic sequence number for each event, used for incremental sync (`since`).
pub type Seq = u64;

// ---------------------------------------------------------------------------
// Agent
// ---------------------------------------------------------------------------

/// Supported agent kinds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    #[serde(alias = "open_code", alias = "opencode", alias = "OpenCode")]
    OpenCode,
    #[serde(alias = "claude", alias = "claude-code", alias = "ClaudeCode")]
    ClaudeCode,
    #[serde(alias = "Codex")]
    Codex,
    #[serde(alias = "agy", alias = "gemini", alias = "Antigravity")]
    Antigravity,
    #[serde(
        alias = "copilot",
        alias = "gh-copilot",
        alias = "github-copilot",
        alias = "Copilot"
    )]
    Copilot,
    /// Custom user agent: specifies executable directly.
    Custom(String),
}

impl AgentKind {
    /// Stable identifier (for CLI / configuration).
    pub fn id(&self) -> &str {
        match self {
            AgentKind::OpenCode => "opencode",
            AgentKind::ClaudeCode => "claude",
            AgentKind::Codex => "codex",
            AgentKind::Antigravity => "antigravity",
            AgentKind::Copilot => "copilot",
            AgentKind::Custom(name) => name,
        }
    }

    pub fn parse(s: &str) -> Option<AgentKind> {
        Some(match s.to_ascii_lowercase().as_str() {
            "opencode" | "open_code" | "oc" => AgentKind::OpenCode,
            "claude" | "claude-code" | "claudecode" => AgentKind::ClaudeCode,
            "codex" => AgentKind::Codex,
            "antigravity" | "agy" | "gemini" => AgentKind::Antigravity,
            "copilot" | "gh-copilot" | "github-copilot" => AgentKind::Copilot,
            _ => return None,
        })
    }

    /// Five built-in selectable agents (excluding Custom).
    pub fn builtins() -> [AgentKind; 5] {
        [
            AgentKind::OpenCode,
            AgentKind::ClaudeCode,
            AgentKind::Codex,
            AgentKind::Antigravity,
            AgentKind::Copilot,
        ]
    }

    /// Launch command for interactive mode (PTY passthrough).
    pub fn pty_command(&self) -> (&str, Vec<&'static str>) {
        match self {
            AgentKind::OpenCode => ("opencode", vec![]),
            AgentKind::ClaudeCode => ("claude", vec![]),
            AgentKind::Codex => ("codex", vec![]),
            AgentKind::Antigravity => ("agy", vec![]),
            AgentKind::Copilot => ("copilot", vec![]),
            AgentKind::Custom(cmd) => (cmd.as_str(), vec![]),
        }
    }

    /// Launch command for native structured protocol (if supported).
    ///
    /// OpenCode, Antigravity, and Copilot provide native ACP directly (`opencode acp` / `agy acp` / `copilot --acp`),
    /// without extra npm packages; Claude and Codex use their respective structured interfaces (see adapter crate).
    pub fn acp_command(&self) -> Option<(&str, Vec<&'static str>)> {
        match self {
            AgentKind::OpenCode => Some(("opencode", vec!["acp"])),
            AgentKind::Antigravity => Some(("agy", vec!["acp"])),
            AgentKind::Copilot => Some(("copilot", vec!["--acp"])),
            _ => None,
        }
    }
}

impl std::fmt::Display for AgentKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.id())
    }
}

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

/// Role of an agent in this system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Breaks down tasks, spawns workers, and integrates results.
    Coordinator,
    /// Directly modifies files.
    #[default]
    Worker,
    /// Read-only, responsible for review.
    Reviewer,
    Custom(String),
}

impl Role {
    pub fn id(&self) -> &str {
        match self {
            Role::Coordinator => "coordinator",
            Role::Worker => "worker",
            Role::Reviewer => "reviewer",
            Role::Custom(n) => n,
        }
    }
    pub fn parse(s: &str) -> Role {
        match s.to_ascii_lowercase().as_str() {
            "coordinator" | "coord" => Role::Coordinator,
            "reviewer" | "review" => Role::Reviewer,
            "worker" => Role::Worker,
            other => Role::Custom(other.to_string()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Starting,
    Idle,
    Busy,
    WaitingApproval,
    /// Idle sleep (process paused with SIGSTOP, automatically resumed with SIGCONT on new messages or wakeup).
    Sleeping,
    Exited,
    Failed,
}

impl SessionStatus {
    /// Single-character indicator for TUI display.
    pub fn glyph(self) -> &'static str {
        match self {
            SessionStatus::Starting => "◌",
            SessionStatus::Idle => "○",
            SessionStatus::Busy => "●",
            SessionStatus::WaitingApproval => "◆",
            SessionStatus::Sleeping => "☾",
            SessionStatus::Exited => "✓",
            SessionStatus::Failed => "✗",
        }
    }
    pub fn is_live(self) -> bool {
        !matches!(self, SessionStatus::Exited | SessionStatus::Failed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct Cost {
    pub usd: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    /// Estimated input of the running turn that the agent has not broken down yet. It counts
    /// against token limits only; the agent's own figures replace it when the turn ends.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pending_tokens: u64,
    /// Estimated input tokens taken back so far because the agent's own figures replaced them.
    /// Tells a lowered total apart from a counter that restarted.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub corrected_tokens: u64,
    /// Last session total in USD that the agent itself reported; a resumed process is compared
    /// with it. A snapshot of one session, so it is never summed. 0 when unknown.
    #[serde(default, skip_serializing_if = "is_zero_usd")]
    pub reported_usd: f64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

fn is_zero_usd(usd: &f64) -> bool {
    *usd <= 0.0
}

impl Cost {
    /// Accumulates `other` into `self` using saturating arithmetic for token counts.
    /// `reported_usd` is left as it is.
    pub fn accumulate(&mut self, other: Cost) {
        self.usd += other.usd;
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(other.cache_write_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(other.cache_read_tokens);
        self.pending_tokens = self.pending_tokens.saturating_add(other.pending_tokens);
        self.corrected_tokens = self.corrected_tokens.saturating_add(other.corrected_tokens);
    }

    /// Returns `true` when either cache read or cache write tokens have been recorded.
    pub fn has_cache_metrics(&self) -> bool {
        self.cache_read_tokens > 0 || self.cache_write_tokens > 0
    }

    /// Returns the prompt cache hit rate percentage (`0..=100`), or `None` when no input
    /// tokens or cache metrics have been recorded.
    pub fn cache_hit_percent(&self) -> Option<u8> {
        if self.input_tokens == 0 || !self.has_cache_metrics() {
            return None;
        }
        let pct = self.cache_read_tokens.saturating_mul(100) / self.input_tokens;
        Some(u8::try_from(pct.min(100)).unwrap_or(100))
    }

    /// Returns `true` when input volume has warmed up (`>= 50,000` tokens) and cache hit rate is below `70%`.
    pub fn is_cache_hit_low(&self) -> bool {
        self.input_tokens >= 50_000 && self.cache_hit_percent().is_some_and(|p| p < 70)
    }

    /// Turns `pending_tokens` into input, for a turn that ended without the agent's own figures.
    /// They are split like the input so far, so neither the hit rate nor the weighted total jumps.
    ///
    /// Returns what was added to the input and cache counters, so it can be taken back later.
    pub fn settle_pending(&mut self) -> Cost {
        let pending = std::mem::take(&mut self.pending_tokens);
        if pending == 0 {
            return Cost::default();
        }
        let input = u128::from(self.input_tokens);
        let share = |part: u64| {
            let part = u128::from(pending) * u128::from(part.min(self.input_tokens));
            u64::try_from(part.checked_div(input).unwrap_or(0)).unwrap_or(u64::MAX)
        };
        let (read, write) = (
            share(self.cache_read_tokens),
            share(self.cache_write_tokens),
        );
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(read);
        self.cache_write_tokens = self.cache_write_tokens.saturating_add(write);
        self.input_tokens = self.input_tokens.saturating_add(pending);
        Cost {
            input_tokens: pending,
            cache_read_tokens: read,
            cache_write_tokens: write,
            ..Cost::default()
        }
    }

    /// Computes cache-weighted effective tokens for `session_tokens` budget checks:
    /// `uncached_input + cache_write_tokens + (cache_read_tokens / 10) + output_tokens`,
    /// where `uncached_input = input_tokens.saturating_sub(cache_read_tokens.saturating_add(cache_write_tokens))`.
    ///
    /// When `cache_read_tokens == 0 && cache_write_tokens == 0`, this equals
    /// `input_tokens.saturating_add(output_tokens)`.
    ///
    /// `pending_tokens` are taken to be cached as well as the input so far.
    pub fn effective_tokens(&self) -> u64 {
        let cached = self
            .cache_read_tokens
            .saturating_add(self.cache_write_tokens);
        let uncached_input = self.input_tokens.saturating_sub(cached);
        let input = uncached_input
            .saturating_add(self.cache_write_tokens)
            .saturating_add(self.cache_read_tokens / 10);
        let pending = if self.input_tokens == 0 {
            self.pending_tokens
        } else {
            let weighted = u128::from(self.pending_tokens)
                * u128::from(input.min(self.input_tokens))
                / u128::from(self.input_tokens);
            u64::try_from(weighted).unwrap_or(u64::MAX)
        };
        input
            .saturating_add(pending)
            .saturating_add(self.output_tokens)
    }
}

/// Current context usage of a session (tokens used by conversation and the model context window).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUsage {
    pub used: u64,
    /// Model context window size; `None` when the agent has not yet reported.
    pub window: Option<u64>,
}

impl ContextUsage {
    pub fn percent(&self) -> Option<f32> {
        self.window
            .filter(|w| *w > 0)
            .map(|w| self.used as f32 * 100.0 / w as f32)
    }

    /// `36k/1M 4%`; displays only `36k` when window size is unknown.
    pub fn short(&self) -> String {
        match (self.window, self.percent()) {
            (Some(w), Some(p)) => {
                format!("{}/{} {:.0}%", human_tokens(self.used), human_tokens(w), p)
            }
            _ => human_tokens(self.used),
        }
    }
}

/// Short representation of token count: `950`, `36k`, `1.5M`.
pub fn human_tokens(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{}k", (n as f64 / 1000.0).round() as u64),
        _ => {
            let m = n as f64 / 1_000_000.0;
            if (m - m.round()).abs() < 0.05 {
                format!("{}M", m.round() as u64)
            } else {
                format!("{m:.1}M")
            }
        }
    }
}

/// Formats USD budget into short string: omits decimals for whole amounts (`$5`), otherwise retains two decimals (`$2.50`).
pub fn format_usd_limit(limit: f64) -> String {
    if (limit - limit.round()).abs() < 1e-6 {
        format!("${:.0}", limit)
    } else {
        format!("${:.2}", limit)
    }
}

/// Which limit a session ran into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitKind {
    /// Per-session cost limit (USD).
    #[default]
    Usd,
    /// Per-session token limit, for agents that report no USD cost.
    Tokens,
    /// Cost limit of the session together with all its relatives (USD).
    TreeUsd,
}

/// A limit that was reached, with the usage at that moment.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LimitHit {
    pub kind: LimitKind,
    pub spent: f64,
    pub limit: f64,
    /// A turn was cut off, so raising the limit resumes it.
    #[serde(default)]
    pub interrupted: bool,
}

impl LimitHit {
    /// Usage against the limit, e.g. `12.1M/12M` or `$5.05/$5`.
    pub fn usage(&self) -> String {
        match self.kind {
            LimitKind::Tokens => format!(
                "{}/{}",
                human_tokens(self.spent as u64),
                human_tokens(self.limit as u64)
            ),
            LimitKind::Usd | LimitKind::TreeUsd => {
                format!("${:.2}/{}", self.spent, format_usd_limit(self.limit))
            }
        }
    }

    /// Short description for people, e.g. `已達 token 上限 12.1M/12M`.
    pub fn describe(&self) -> String {
        let usage = self.usage();
        match self.kind {
            LimitKind::Tokens => tr!("已達 token 上限 {usage}", usage = usage),
            LimitKind::Usd => tr!("已達成本上限 {usage}", usage = usage),
            LimitKind::TreeUsd => tr!("已達整棵樹成本上限 {usage}", usage = usage),
        }
    }
}

/// Parses a token amount such as `30M`, `500k` or `12000000`.
pub fn parse_tokens(text: &str) -> Option<u64> {
    let t = text.trim().replace([',', '_'], "");
    let (num, unit) = match t.chars().last()? {
        'm' | 'M' => (t.get(..t.len().saturating_sub(1))?, 1_000_000.0),
        'k' | 'K' => (t.get(..t.len().saturating_sub(1))?, 1_000.0),
        _ => return t.parse().ok(),
    };
    let n: f64 = num.trim().parse().ok()?;
    (n.is_finite() && n >= 0.0).then_some((n * unit).round() as u64)
}

/// Longest command description and argument hint kept, in characters.
const COMMAND_DESCRIPTION_MAX: usize = 200;
const COMMAND_HINT_MAX: usize = 60;

/// What an agent says about one of its slash commands. The text is the agent's: it is not
/// translated, and it is not passed on to other agents.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandInfo {
    /// Name without `/`, as in `Session::slash_commands`.
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Arguments the command takes, e.g. `<file>`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hint: String,
}

impl CommandInfo {
    /// Makes agent text safe to show on one line of bounded length.
    pub fn new(name: &str, description: &str, hint: &str) -> Self {
        Self {
            name: name.to_string(),
            description: one_line(description, COMMAND_DESCRIPTION_MAX),
            hint: one_line(hint, COMMAND_HINT_MAX),
        }
    }

    /// Whether there is anything besides the name.
    pub fn is_described(&self) -> bool {
        !self.description.is_empty() || !self.hint.is_empty()
    }
}

fn one_line(text: &str, max: usize) -> String {
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect();
    words.join(" ").chars().take(max).collect()
}

/// A running instance of an agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: SessionId,
    pub kind: AgentKind,
    /// Human-readable label, e.g. `worker/eu-zip`.
    pub label: String,
    /// Summary of what the session is about, shown to people while the label is the generated
    /// one. Never an address: see [`Session::display_name`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Working directory (may be a worktree path).
    pub cwd: String,
    /// Records branch name if within a worktree.
    pub branch: Option<String>,
    pub role: Role,
    pub status: SessionStatus,
    pub model: Option<String>,
    pub cost: Cost,
    /// Creator (human or session ID).
    pub parent: Option<SessionId>,
    pub created_ms: u64,
    /// Transport used by adapter (for display).
    pub transport: String,
    /// Short progress note reported by the agent via `ertangle_status`.
    #[serde(default)]
    pub status_note: Option<String>,
    /// Root directory of the main repo when creating a worktree (for merge/gc/pr).
    #[serde(default)]
    pub repo_root: Option<String>,
    /// Permission policy for this session (`auto` if absent in older logs).
    #[serde(default)]
    pub permission: PermissionPolicy,
    /// Context usage (reported by agent; absent in older logs).
    #[serde(default)]
    pub context: Option<ContextUsage>,
    /// Native conversation ID of the agent (Claude session id, Codex thread id, ACP sessionId) for resumption.
    /// `None` indicates this session cannot be resumed (older logs, PTY, or agent did not declare load capability).
    #[serde(default)]
    pub native_id: Option<String>,
    /// Cost limit for this session (USD; resolved actual limit).
    #[serde(default)]
    pub budget_usd: Option<f64>,
    /// Whether the cost limit has been reached (interrupts turn and rejects new prompts until manually raised).
    #[serde(default)]
    pub over_budget: bool,
    /// The limit that stopped the session, kept until it is raised (absent in older logs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_hit: Option<LimitHit>,
    /// Token limit in effect for an agent that reports no USD cost; `Some(0)` means none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_limit: Option<u64>,
    /// `token_limit` was set by hand for this session, so the configuration no longer applies.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub token_limit_manual: bool,
    /// Successor session (set by `Event::SessionHandedOff` after handoff; absent in older logs).
    #[serde(default)]
    pub handed_off_to: Option<SessionId>,
    /// Current reasoning effort (resolved at startup or updated at runtime; absent in older logs).
    #[serde(default)]
    pub effort: Option<String>,
    /// Native slash commands reported by agent (without `/`; Claude `slash_commands`, ACP `available_commands_update`).
    #[serde(default)]
    pub slash_commands: Vec<String>,
    /// Descriptions of `slash_commands`, for the ones the agent described.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command_info: Vec<CommandInfo>,
    /// Currently executing tools or subagents.
    #[serde(default)]
    pub active_tools: Vec<ActiveTool>,
    /// List of remaining background child processes.
    #[serde(default)]
    pub bg_procs: Vec<BgProc>,
    /// Cumulative tool call count (counts start events only; approximate turn count, absent in older logs).
    #[serde(default)]
    pub tool_calls: u32,
    /// When the session last stopped being live (ms since epoch). Drives the retention
    /// clocks for ended sessions and archived entries; absent in older logs.
    #[serde(default)]
    pub ended_ms: Option<u64>,
    /// Subscribed bus channels (normalized names without `#`); empty by default.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub channels: BTreeSet<String>,
    /// Runs in a throwaway directory instead of a project; removed together with its transcript.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scratch: bool,
    /// The session on another host that spawned this one. Not a local `parent`: no budget or
    /// permission is inherited, it only says where reports go.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_parent: Option<RemoteParent>,
    /// Timestamp (ms since epoch) of the most recent completed turn or cost update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_ms: Option<u64>,
    /// Set while the session waits for its agent quota to reset, to be resumed by the daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_wait: Option<QuotaWait>,
    /// Kept from the first limit until a turn finishes, across the resumes in between.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_streak: Option<QuotaStreak>,
    /// Next prompt predicted by the agent, until a prompt, clear or exit makes it stale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_suggestion: Option<String>,
    /// Commit the branch pointed to when it was merged, until it has new work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_tip: Option<String>,
}

/// The label a session gets when nobody names it.
pub fn default_label(role: &Role, id: &str) -> String {
    format!("{}/{}", role.id(), id.get(4..8).unwrap_or(id))
}

/// Whether `label` is a generated one carried over by a handoff, e.g. `worker/1a2b→codex`.
fn is_handed_over_label(label: &str) -> bool {
    let Some((source, _)) = label.split_once('→') else {
        return false;
    };
    source.split_once('/').is_some_and(|(role, suffix)| {
        !role.is_empty() && suffix.len() == 4 && suffix.chars().all(|c| c.is_ascii_hexdigit())
    })
}

impl Session {
    /// Whether nobody chose the label, so a title may stand in for it.
    pub fn has_generated_label(&self) -> bool {
        self.label == default_label(&self.role, &self.id) || is_handed_over_label(&self.label)
    }

    /// The display name, followed by the label when they differ so it can still be typed.
    pub fn name_with_label(&self) -> std::borrow::Cow<'_, str> {
        let name = self.display_name();
        if name == self.label {
            name.into()
        } else {
            format!("{name} ({})", self.label).into()
        }
    }

    fn shown_title(&self) -> Option<&str> {
        self.title.as_deref().filter(|_| self.has_generated_label())
    }

    /// Whether [`Self::display_name`] is a title instead of the label.
    pub fn has_title(&self) -> bool {
        self.shown_title().is_some()
    }

    /// The name to show to people. Commands, mentions and the agent bus use `label`.
    pub fn display_name(&self) -> &str {
        self.shown_title().unwrap_or(&self.label)
    }
}

/// A session waiting for its quota to reset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaWait {
    pub since_ms: u64,
    /// When the quota was last seen to reopen while it was used up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_ms: Option<u64>,
    /// Set once the wait has been reported as a long one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_until_ms: Option<u64>,
    /// The `doing` tasks blocked for a long wait, to go back to `doing` afterwards.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_tasks: Vec<TaskId>,
}

/// Limits hit one after another without finishing a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaStreak {
    /// The first limit.
    pub since_ms: u64,
    /// Resumes made after a known reset.
    pub failures: u32,
    /// Resumes made on a guess, with backoff.
    pub retries: u32,
    /// The first of those since the last known reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retrying_since_ms: Option<u64>,
}

/// Who resumed a session, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeKind {
    /// By hand or for new work.
    Manual,
    /// The daemon, after a known reset.
    AfterReset,
    /// The daemon, trying again without a known reset.
    Retry,
}

/// When a waiting session is expected to be resumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResumeEta {
    pub at_ms: u64,
    /// `false` when no reset time is known and `at_ms` is a retry with backoff.
    pub is_reset_known: bool,
}

/// Shortest wait after hitting a limit, so quota data has time to arrive.
pub const QUOTA_RESUME_FLOOR_MS: u64 = 60_000;
/// First retry when the quota data does not read as used up; doubles per retry.
const QUOTA_RETRY_FREE_MS: u64 = 5 * 60_000;
/// First retry when there is no quota data to go by.
const QUOTA_RETRY_BLIND_MS: u64 = 30 * 60_000;
const QUOTA_RETRY_MAX_MS: u64 = 4 * 60 * 60_000;

impl Session {
    /// When this session should be resumed, judged by the current `quota` of its agent.
    /// `None` when it is not waiting. It is due once `at_ms <= now_ms`.
    pub fn quota_resume_eta(&self, quota: Option<&Quota>, now_ms: u64) -> Option<ResumeEta> {
        let wait = self.quota_wait.as_ref()?;
        let floor = wait.since_ms.saturating_add(QUOTA_RESUME_FLOOR_MS);
        let model = self.model.as_deref();
        let is_reached = quota.is_some_and(|q| q.is_reached_for(model, now_ms));
        let reset = if is_reached {
            quota.and_then(|q| q.reopens_at_ms(model, now_ms))
        } else {
            wait.reset_ms
        };
        Some(match reset {
            Some(at) => ResumeEta {
                at_ms: at.max(floor),
                is_reset_known: true,
            },
            None => {
                let has_data = quota.is_some_and(|q| !q.windows.is_empty());
                let base = if has_data && !is_reached {
                    QUOTA_RETRY_FREE_MS
                } else {
                    QUOTA_RETRY_BLIND_MS
                };
                let retries = self.quota_streak.map_or(0, |s| s.retries);
                let factor = 1u64.checked_shl(retries).unwrap_or(u64::MAX);
                let delay = base.saturating_mul(factor).min(QUOTA_RETRY_MAX_MS);
                ResumeEta {
                    at_ms: wait.since_ms.saturating_add(delay),
                    is_reset_known: false,
                }
            }
        })
    }
}

impl Session {
    /// Whether a daemon restart leaves this session asleep, to be resumed on demand with
    /// nothing lost. Any other live session is ended (and possibly resumed straight away).
    pub fn sleeps_through_restart(&self) -> bool {
        matches!(self.status, SessionStatus::Idle | SessionStatus::Sleeping)
            && self.native_id.is_some()
    }
}

/// A spawner on a paired host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteParent {
    /// This daemon's alias for the spawner's host.
    pub host: String,
    pub session: SessionId,
    pub label: String,
    /// The spawner's project root, as its own daemon knows it.
    pub project: String,
}

impl RemoteParent {
    /// The `label@host` form agents use to reach it.
    pub fn address(&self) -> String {
        format!("{}@{}", self.label, self.host)
    }
}

impl Session {
    /// Time the session ended, falling back to creation time for older logs.
    pub fn ended_or_created_ms(&self) -> u64 {
        self.ended_ms.unwrap_or(self.created_ms)
    }

    /// Returns `true` when the session is idle with at least `min_tokens` of context and
    /// `last_turn_ms` is at least `ttl_ms` old.
    pub fn is_cache_cold(&self, now_ms: u64, ttl_ms: u64, min_tokens: u64) -> bool {
        self.status == SessionStatus::Idle && self.cache_expired(now_ms, ttl_ms, min_tokens)
    }

    /// Whether the context holds at least `min_tokens` and the last turn is at least `ttl_ms` old.
    fn cache_expired(&self, now_ms: u64, ttl_ms: u64, min_tokens: u64) -> bool {
        self.context.is_some_and(|c| c.used >= min_tokens)
            && self
                .last_turn_ms
                .is_some_and(|t| now_ms.saturating_sub(t) >= ttl_ms)
    }

    /// Cold-cache hint check using [`CACHE_COLD_TTL_MS`] and a caller-supplied `min_tokens`
    /// threshold for Claude Code or sessions that report cache metrics. Unlike [`Self::is_cache_cold`]
    /// it also covers sleeping sessions, as a daemon restart leaves idle ones: waking them re-reads
    /// the whole context too.
    pub fn is_cache_cold_hint(&self, now_ms: u64, min_tokens: u64) -> bool {
        matches!(self.status, SessionStatus::Idle | SessionStatus::Sleeping)
            && (self.kind == AgentKind::ClaudeCode || self.cost.has_cache_metrics())
            && self.cache_expired(now_ms, CACHE_COLD_TTL_MS, min_tokens)
    }

    /// Default cold-cache check using [`CACHE_COLD_TTL_MS`] and [`CACHE_COLD_MIN_TOKENS`].
    pub fn is_cache_cold_default(&self, now_ms: u64) -> bool {
        self.is_cache_cold_hint(now_ms, CACHE_COLD_MIN_TOKENS)
    }

    /// Which project this session belongs to: main repo for worktrees, otherwise working directory.
    pub fn project_root(&self) -> &str {
        self.repo_root.as_deref().unwrap_or(&self.cwd)
    }

    /// Returns string formatted as `$1.20/$5` when cost limit is configured.
    pub fn format_budget(&self) -> Option<String> {
        self.budget_usd
            .map(|limit| format!("${:.2}/{}", self.cost.usd, format_usd_limit(limit)))
    }

    /// Raw input plus output tokens.
    pub fn total_tokens(&self) -> u64 {
        self.cost
            .input_tokens
            .saturating_add(self.cost.output_tokens)
    }

    /// Cache-weighted effective tokens, the figure `session_tokens` budget limits apply to.
    pub fn effective_tokens(&self) -> u64 {
        self.cost.effective_tokens()
    }

    /// Tokens used and the token limit, when one applies (the agent reports no USD cost).
    pub fn token_usage(&self) -> Option<(u64, u64)> {
        let limit = self.token_limit.filter(|&l| l > 0)?;
        (self.cost.usd == 0.0).then(|| (self.effective_tokens(), limit))
    }

    /// Usage against the limit that applies to this session, with the percentage used.
    pub fn limit_usage(&self) -> Option<(String, f64)> {
        if let Some((used, limit)) = self.token_usage() {
            let pct = used as f64 * 100.0 / limit as f64;
            let text = format!(
                "{}/{} tok ({pct:.0}%)",
                human_tokens(used),
                human_tokens(limit)
            );
            return Some((text, pct));
        }
        let limit = self.budget_usd.filter(|&l| l > 0.0)?;
        Some((self.format_budget()?, self.cost.usd * 100.0 / limit))
    }

    /// Stopped by a limit and waiting for someone to raise it.
    pub fn is_stopped_at_limit(&self) -> bool {
        self.over_budget && self.status.is_live() && self.status != SessionStatus::Busy
    }

    /// Status indicator; a session stopped at its limit must not look idle.
    pub fn glyph(&self) -> &'static str {
        if self.is_stopped_at_limit() {
            "⊘"
        } else {
            self.status.glyph()
        }
    }
}

/// Currently executing tool or subagent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveTool {
    pub name: String,
    pub summary: String,
    pub started_ms: u64,
    pub is_subagent: bool,
    /// An asynchronous subagent whose launch call returned successfully. It stays listed
    /// until the turn ends because its completion is never reported to ertangle.
    #[serde(default)]
    pub launched: bool,
}

/// Title verbs some ACP agents prepend to the tool name (e.g. `Run invoke_subagent`).
const TOOL_TITLE_VERBS: [&str; 5] = ["run ", "running ", "call ", "calling ", "execute "];

/// Remaining background child process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BgProc {
    pub pid: u32,
    pub name: String,
    pub cmdline: String,
    #[serde(default)]
    pub elapsed_secs: u64,
}

/// Checks if a tool name represents a native subagent tool.
pub fn is_subagent_tool(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    let bare = TOOL_TITLE_VERBS
        .iter()
        .find_map(|verb| lower.strip_prefix(verb))
        .map_or(lower.as_str(), str::trim_start);
    matches!(
        bare,
        "task" | "agent" | "dispatch_agent" | "invoke_subagent" | "spawn_agent" | "subagent"
    )
}

/// Applies a tool result to the running list. Results are matched by name, preferring
/// calls still in flight so that an ordinary result never removes a launched subagent row.
/// A successful subagent call is marked launched instead of being removed.
fn finish_active_tool(tools: &mut Vec<ActiveTool>, name: &str, ok: bool) {
    let named = |t: &ActiveTool| !name.is_empty() && t.name == name;
    let pos = match tools.iter().position(|t| !t.launched && named(t)) {
        Some(pos) => Some(pos),
        None => match tools.iter().position(named) {
            // A repeated success for an already launched subagent changes nothing.
            Some(_) if ok => None,
            Some(pos) => Some(pos),
            None => tools.iter().position(|t| !t.launched),
        },
    };
    let Some(pos) = pos else {
        return;
    };
    match tools.get_mut(pos) {
        Some(tool) if ok && tool.is_subagent => tool.launched = true,
        _ => {
            tools.remove(pos);
        }
    }
}

// ---------------------------------------------------------------------------
// Bus / Task / Artifact
// ---------------------------------------------------------------------------

/// Recipient of a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Direct(SessionId),
    Channel(String),
    Broadcast,
}

/// Normalizes a bus channel name by trimming whitespace and stripping leading `#`.
/// Returns `None` if the resulting name is empty.
pub fn normalize_channel(raw: &str) -> Option<String> {
    let stripped = raw.trim().trim_start_matches('#').trim();
    if stripped.is_empty() {
        None
    } else {
        Some(stripped.to_string())
    }
}

impl Target {
    /// Parses recipient target from string:
    /// * `*` or `broadcast` -> [`Target::Broadcast`]
    /// * `#name` or `channel:name` -> [`Target::Channel`]
    /// * `@id` or other string -> [`Target::Direct`]
    pub fn parse(s: &str) -> Target {
        let s = s.trim();
        if s == "*" || s.eq_ignore_ascii_case("broadcast") {
            Target::Broadcast
        } else if let Some(ch) = s.strip_prefix('#').or_else(|| s.strip_prefix("channel:")) {
            Target::Channel(ch.to_string())
        } else if let Some(d) = s.strip_prefix('@') {
            Target::Direct(d.to_string())
        } else {
            Target::Direct(s.to_string())
        }
    }

    /// Parses an optionally project-scoped target string (`project:target`, `*:*`, or unscoped).
    pub fn parse_scoped(raw: &str) -> (Option<String>, Target) {
        let raw = raw.trim();
        if raw == "*:*" {
            return (Some("*".to_string()), Target::Broadcast);
        }
        if raw.starts_with("channel:") {
            return (None, Target::parse(raw));
        }
        if let Some((proj, rest)) = raw.split_once(':') {
            let proj = proj.trim();
            let rest = rest.trim();
            if !proj.is_empty()
                && !proj.starts_with('#')
                && !proj.starts_with('@')
                && !rest.is_empty()
            {
                return (Some(proj.to_string()), Target::parse(rest));
            }
        }
        (None, Target::parse(raw))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MsgKind {
    #[default]
    Chat,
    /// Hands off task.
    Handoff,
    Question,
    Answer,
    Status,
    /// Shares artifacts (file / branch / diff).
    Artifact,
}

impl MsgKind {
    pub fn id(self) -> &'static str {
        match self {
            MsgKind::Chat => "chat",
            MsgKind::Handoff => "handoff",
            MsgKind::Question => "question",
            MsgKind::Answer => "answer",
            MsgKind::Status => "status",
            MsgKind::Artifact => "artifact",
        }
    }

    pub fn parse(s: &str) -> Option<MsgKind> {
        Some(match s.to_ascii_lowercase().as_str() {
            "chat" | "message" => MsgKind::Chat,
            "handoff" => MsgKind::Handoff,
            "question" | "ask" => MsgKind::Question,
            "answer" | "reply" => MsgKind::Answer,
            "status" => MsgKind::Status,
            "artifact" => MsgKind::Artifact,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusMessage {
    pub id: MsgId,
    pub from: SessionId,
    pub to: Target,
    #[serde(default)]
    pub kind: MsgKind,
    pub body: String,
    pub reply_to: Option<MsgId>,
    pub ts: u64,
    /// Canonical target project root for bus routing and isolation (absent in older logs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
}

impl BusMessage {
    /// Whether this message should enter a specific session's inbox.
    ///
    /// * Broadcast/channel messages sent by self are not delivered to own inbox.
    /// * `Direct` matches both `session_id` and human-readable `label`.
    pub fn matches_recipient(&self, session_id: &str, label: Option<&str>) -> bool {
        match &self.to {
            Target::Broadcast | Target::Channel(_) => self.from != session_id,
            Target::Direct(target) => target == session_id || label.is_some_and(|l| l == target),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[serde(alias = "Todo")]
    Todo,
    #[serde(alias = "Doing")]
    Doing,
    #[serde(alias = "Blocked")]
    Blocked,
    #[serde(alias = "Review")]
    Review,
    #[serde(alias = "Done")]
    Done,
}

impl TaskStatus {
    pub fn id(self) -> &'static str {
        match self {
            TaskStatus::Todo => "todo",
            TaskStatus::Doing => "doing",
            TaskStatus::Blocked => "blocked",
            TaskStatus::Review => "review",
            TaskStatus::Done => "done",
        }
    }

    pub fn parse(s: &str) -> Option<TaskStatus> {
        Some(match s.to_ascii_lowercase().as_str() {
            "todo" | "open" => TaskStatus::Todo,
            "doing" | "in_progress" | "in-progress" | "working" => TaskStatus::Doing,
            "blocked" => TaskStatus::Blocked,
            "review" => TaskStatus::Review,
            "done" | "completed" | "closed" => TaskStatus::Done,
            _ => return None,
        })
    }
}

/// Structured outcome of a code review submitted for a task or session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Approve,
    RequestChanges,
    Comment,
}

impl ReviewVerdict {
    /// Stable wire identifier, matching the serde representation.
    pub fn id(&self) -> &'static str {
        match self {
            ReviewVerdict::Approve => "approve",
            ReviewVerdict::RequestChanges => "request_changes",
            ReviewVerdict::Comment => "comment",
        }
    }

    /// Parses a wire identifier; returns `None` for unknown values.
    pub fn parse(s: &str) -> Option<ReviewVerdict> {
        Some(match s {
            "approve" => ReviewVerdict::Approve,
            "request_changes" => ReviewVerdict::RequestChanges,
            "comment" => ReviewVerdict::Comment,
            _ => return None,
        })
    }
}

/// Quota condition that releases a deferred spawn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpawnCondition {
    /// Agent whose quota is watched.
    pub agent: AgentKind,
    /// The spawn is released once the agent's busiest live window is at or below this.
    pub max_used_percent: f32,
}

/// A spawn stored on a task, run by the daemon once [`SpawnCondition`] holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingSpawn {
    /// `None` = `when.agent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<AgentKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    #[serde(default)]
    pub worktree: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<PermissionPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<String>,
    /// Session that asked for the spawn: parent of the new session and subject of the spawn gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<SessionId>,
    /// The requester's permission when the spawn was stored; it may be gone by the time it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_cap: Option<PermissionPolicy>,
    pub when: SpawnCondition,
}

impl PendingSpawn {
    /// Model that picks the quota windows: only meaningful when it runs on the watched agent.
    fn quota_model(&self) -> Option<&str> {
        self.model
            .as_deref()
            .filter(|_| self.kind.as_ref().is_none_or(|k| *k == self.when.agent))
    }

    /// Whether the quota condition holds. An agent that never reported a quota is not held back,
    /// matching the spawn gate.
    pub fn is_ready(&self, quotas: &BTreeMap<String, Quota>, now_ms: u64) -> bool {
        let model = self.quota_model();
        quotas.get(self.when.agent.id()).is_none_or(|q| {
            !q.is_reached_for(model, now_ms)
                && q.max_used_live_for(model, now_ms) <= self.when.max_used_percent
        })
    }

    /// Latest reset among the windows that currently hold the spawn back.
    pub fn resets_at_ms(&self, quotas: &BTreeMap<String, Quota>, now_ms: u64) -> Option<u64> {
        quotas
            .get(self.when.agent.id())?
            .live_windows_for(self.quota_model(), now_ms)
            .filter(|w| w.used_percent > self.when.max_used_percent || w.used_percent >= 100.0)
            .filter_map(|w| w.resets_at_ms)
            .max()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub id: TaskId,
    pub title: String,
    #[serde(default)]
    pub detail: String,
    pub status: TaskStatus,
    pub assignee: Option<SessionId>,
    #[serde(default)]
    pub created_by: Option<SessionId>,
    #[serde(default)]
    pub depends_on: Vec<TaskId>,
    #[serde(default)]
    pub project_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<TaskContract>,
    /// Number of `RequestChanges` rework cycles so far.
    #[serde(default)]
    pub review_round: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_verdict: Option<ReviewVerdict>,
    /// Set when a `done` transition was intercepted and awaits approval.
    #[serde(default)]
    pub pending_done_after_review: bool,
    /// Spawn waiting for quota; cleared once it ran, failed for good or was cancelled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawn: Option<Box<PendingSpawn>>,
    /// Mid-task spec changes the assignee must acknowledge before `review` / `done`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub amendments: Vec<Amendment>,
    pub updated_ms: u64,
}

/// A numbered mid-task change (`A1`, `A2`, ...) recorded on the task itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Amendment {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub author: Option<SessionId>,
    pub created_ms: u64,
    /// Set once the assignee (or the creator, on force-close) acknowledged it.
    #[serde(default)]
    pub acked_ms: Option<u64>,
}

impl Amendment {
    /// Whether the amendment still awaits acknowledgement.
    pub fn is_open(&self) -> bool {
        self.acked_ms.is_none()
    }
}

impl Task {
    /// Amendments not yet acknowledged.
    pub fn open_amendments(&self) -> Vec<&Amendment> {
        self.amendments.iter().filter(|a| a.is_open()).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    #[default]
    File,
    Branch,
    Diff,
}

impl ArtifactKind {
    pub fn id(self) -> &'static str {
        match self {
            ArtifactKind::File => "file",
            ArtifactKind::Branch => "branch",
            ArtifactKind::Diff => "diff",
        }
    }

    pub fn parse(s: &str) -> Option<ArtifactKind> {
        Some(match s.to_ascii_lowercase().as_str() {
            "file" | "path" => ArtifactKind::File,
            "branch" => ArtifactKind::Branch,
            "diff" | "patch" => ArtifactKind::Diff,
            _ => return None,
        })
    }
}

/// Artifact shared by agent (file, branch, or diff).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artifact {
    pub id: String,
    pub session: SessionId,
    pub kind: ArtifactKind,
    pub path: String,
    #[serde(default)]
    pub note: String,
    pub ts: u64,
}

/// Inline review comment on a diff line (M3 review loop).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewComment {
    pub id: String,
    pub session: SessionId,
    /// File and line number or summary of diff line content.
    pub location: String,
    pub comment: String,
    pub ts: u64,
}

/// Worktree summary information (M3 workspace management).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeInfo {
    pub session: SessionId,
    pub label: String,
    pub path: String,
    pub branch: String,
    pub live: bool,
    pub changed_files: usize,
    pub summary: String,
}

// ---------------------------------------------------------------------------
// Permissions
// ---------------------------------------------------------------------------

/// Unified permission policy: determines whether agent tool execution requires human approval.
///
/// Each adapter translates this policy into its protocol-supported form:
/// * ACP (OpenCode / Antigravity): `Ask` = forwards `session/request_permission`;
///   `Auto` / `Bypass` = auto-approved directly by adapter.
/// * Claude: maps to `--permission-mode` flags.
/// * Codex: maps to `approvalPolicy` in `thread/start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionPolicy {
    /// Prompts for each item (ACP forwards requests to client; unsupported protocols remain conservative).
    Ask,
    /// Auto-approves safe operations (default): does not interrupt workflows while maintaining protocol boundaries.
    #[default]
    Auto,
    /// Bypasses all permission checks; agent can perform any operation (dangerous).
    Bypass,
}

impl PermissionPolicy {
    /// Permissiveness: `ask` < `auto` < `bypass`.
    pub fn rank(&self) -> u8 {
        match self {
            PermissionPolicy::Ask => 0,
            PermissionPolicy::Auto => 1,
            PermissionPolicy::Bypass => 2,
        }
    }

    /// Takes the more restrictive of the two.
    pub fn min_policy(self, other: PermissionPolicy) -> PermissionPolicy {
        if other.rank() < self.rank() {
            other
        } else {
            self
        }
    }

    pub fn id(&self) -> &'static str {
        match self {
            PermissionPolicy::Ask => "ask",
            PermissionPolicy::Auto => "auto",
            PermissionPolicy::Bypass => "bypass",
        }
    }

    pub fn parse(s: &str) -> Option<PermissionPolicy> {
        Some(match s.to_ascii_lowercase().as_str() {
            "ask" | "manual" => PermissionPolicy::Ask,
            "auto" | "accept-edits" | "acceptedits" => PermissionPolicy::Auto,
            "bypass" | "yolo" | "dangerous" => PermissionPolicy::Bypass,
            _ => return None,
        })
    }

    /// Whether the adapter auto-approves requests directly (without forwarding to human).
    pub fn auto_approves(&self) -> bool {
        matches!(self, PermissionPolicy::Auto | PermissionPolicy::Bypass)
    }

    /// CLI flags for Claude Code.
    pub fn claude_flags(&self) -> Vec<&'static str> {
        match self {
            PermissionPolicy::Ask => vec!["--permission-mode", "manual"],
            PermissionPolicy::Auto => vec!["--permission-mode", "acceptEdits"],
            PermissionPolicy::Bypass => vec!["--dangerously-skip-permissions"],
        }
    }

    /// CLI flags for Codex app-server.
    ///
    /// `codex app-server` does not accept permission settings via CLI flags; it uses
    /// `approvalPolicy` (see [`PermissionPolicy::codex_approval_policy`]), so this is always empty.
    pub fn codex_flags(&self) -> Vec<&'static str> {
        vec![]
    }

    /// `approvalPolicy` value for Codex `thread/start`.
    pub fn codex_approval_policy(&self) -> &'static str {
        match self {
            PermissionPolicy::Ask => "untrusted",
            PermissionPolicy::Auto => "on-request",
            PermissionPolicy::Bypass => "never",
        }
    }
}

impl std::fmt::Display for PermissionPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.id())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    #[serde(alias = "Allow")]
    Allow,
    /// Always allows similar requests within this session.
    #[serde(alias = "always", alias = "Always", alias = "AllowAlways")]
    AllowAlways,
    #[serde(alias = "Deny")]
    Deny,
}

/// Single option for interactive user question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Value submitted to the agent when this option is selected. Defaults to `label`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

impl QuestionOption {
    pub fn new(label: impl Into<String>, description: Option<&str>) -> Self {
        Self {
            label: label.into(),
            description: description.map(str::to_string),
            value: None,
        }
    }

    pub fn plain(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            description: None,
            value: None,
        }
    }

    /// Builds an option whose submitted value differs from its display label.
    pub fn with_value(
        label: impl Into<String>,
        description: Option<&str>,
        value: impl Into<String>,
    ) -> Self {
        Self {
            label: label.into(),
            description: description.map(str::to_string),
            value: Some(value.into()),
        }
    }
}

/// Normalized interactive question from agent to user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserQuestion {
    /// Internal request ID (e.g. `qst_...`), returned when answered.
    pub id: String,
    pub session: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    pub question: String,
    #[serde(default)]
    pub options: Vec<QuestionOption>,
    #[serde(default)]
    pub multi_select: bool,
    #[serde(default)]
    pub custom: bool,
    /// Groups questions that must be answered or dismissed together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

/// Answer payload for an interactive user question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionAnswer {
    pub id: String,
    pub session: SessionId,
    pub answers: Vec<String>,
}

/// Normalized permission request sent by agent (regardless of source protocol).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionRequest {
    /// Internal request ID for adapter, returned upon reply.
    pub req: String,
    pub session: SessionId,
    /// Short title, e.g. `Bash`, `Edit`.
    pub title: String,
    /// Details (command, path, diff summary).
    pub detail: String,
    /// The risky operations it is asked for; empty when the session asks about everything.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub risks: Vec<Risk>,
    /// Why a person has to answer when it is neither a risky operation nor the session's
    /// permission mode (shown to people).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Asked every time: approving it "always" is not remembered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub once_only: bool,
}

// ---------------------------------------------------------------------------
// Event
// ---------------------------------------------------------------------------

/// System events. Append-only, serializable, replayable.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[expect(
    clippy::large_enum_variant,
    reason = "事件列舉變體大小差異大，部分變體攜帶完整快照狀態"
)]
pub enum Event {
    /// Complete state written to first line of new log file after rotation; replay begins from here. seq inherits value from rotation time.
    Snapshot {
        state: Box<State>,
    },
    SessionStarted {
        session: Session,
    },
    SessionStatus {
        session: SessionId,
        status: SessionStatus,
    },
    /// Agent reports session context usage.
    SessionContext {
        session: SessionId,
        used: u64,
        window: Option<u64>,
    },
    /// Agent reports account quota (usage percentage and reset time).
    QuotaUpdated {
        quota: Quota,
    },
    /// Agent local authentication status updated.
    AuthUpdated {
        auth: AuthStatus,
    },
    /// A session starts waiting for its quota (daemon restart, or a resume that failed).
    QuotaWaitStarted {
        session: SessionId,
    },
    /// The wait turned out to be a long one: notify once.
    QuotaWaitLong {
        session: SessionId,
        until_ms: u64,
        tasks: Vec<TaskId>,
    },
    /// A waiting session is being resumed, by the daemon or by hand (`by`). Its undelivered
    /// prompts are sent again, so they leave the pending list.
    QuotaWaitResumed {
        session: SessionId,
        by: ResumeKind,
    },
    /// The wait ends without a resume.
    QuotaWaitDropped {
        session: SessionId,
    },
    /// Agent reports quota exhausted / rate limited (can hand off to other agents).
    SessionLimited {
        session: SessionId,
        detail: String,
        /// The daemon will resume it when the quota resets. `false` in older logs.
        #[serde(default)]
        wait: bool,
    },
    /// Session removed from list (startup failure or user cleared terminated session).
    SessionRemoved {
        session: SessionId,
    },
    /// Archived sessions dropped by retention (count or age limit).
    ArchivePruned {
        sessions: Vec<SessionId>,
    },
    /// Actual model reported by agent (or specified in settings).
    SessionModel {
        session: SessionId,
        model: String,
    },
    /// Native slash commands reported by agent.
    SessionCommands {
        session: SessionId,
        commands: Vec<String>,
        /// Descriptions, when the agent sends them; absent in older logs.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        details: Vec<CommandInfo>,
    },
    /// Reasoning effort switched at runtime (or configured at startup).
    SessionEffort {
        session: SessionId,
        effort: String,
    },
    /// Native conversation ID reported by agent (for resumption).
    SessionNativeId {
        session: SessionId,
        native_id: String,
    },
    /// Context reset (`Request::Clear`): the agent restarts with a fresh native conversation
    /// under the same ertangle session id. Drops native id, cost, context, transcript and live tool state.
    SessionCleared {
        session: SessionId,
    },
    SessionLabel {
        session: SessionId,
        label: String,
    },
    SessionTitle {
        session: SessionId,
        title: String,
    },
    /// The next prompt the agent predicts the user will send; `None` withdraws it.
    PromptSuggestion {
        session: SessionId,
        text: Option<String>,
    },
    /// The session's branch was merged into the main workspace at commit `tip`; `None` once it
    /// has new work.
    SessionMerged {
        session: SessionId,
        tip: Option<String>,
    },
    /// Short status note updated by agent via `ertangle_status`.
    SessionNote {
        session: SessionId,
        note: String,
    },
    /// Subscribed bus channels updated for a session.
    SessionChannels {
        session: SessionId,
        channels: BTreeSet<String>,
    },
    /// Handoff complete: `to` takes over work from `from` (bus messages are routed to successor).
    SessionHandedOff {
        from: SessionId,
        to: SessionId,
    },
    /// Prompt sent to agent (displayed in transcript for conversational context).
    UserPrompt {
        session: SessionId,
        text: String,
        /// Sender: `None` = user; otherwise sender agent session ID, or [`PROMPT_FROM_ERTANGLE`]
        /// (daemon-generated reminders, notifications, and handoff briefs).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        /// Sent while the agent was busy: held in [`State::pending_prompts`] (not the transcript)
        /// until the agent takes it ([`Event::PromptDelivered`]) or its turn ends.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        pending: bool,
        /// When it was sent, for a prompt that waited in the daemon; otherwise the record's time.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sent_ms: Option<u64>,
        /// The user's own shell command (`!`), which the agent does not run.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        shell: bool,
    },
    /// The agent took a pending prompt (its own echo of the message; `text` is what it echoed).
    /// Moves the pending prompts up to the first one matching `text` into the transcript.
    PromptDelivered {
        session: SessionId,
        text: String,
        /// The agent finished its earlier turn before taking this one, and stayed busy.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        new_turn: bool,
    },
    /// The daemon lost track of a running turn (it restarted): when it ended is unknown.
    TurnLost {
        session: SessionId,
    },
    /// Text output from agent (streaming chunk or complete line).
    Output {
        session: SessionId,
        text: String,
    },
    /// Continuation of an unterminated [`Event::Output`] line: the first segment of `text`
    /// is appended to the last transcript line instead of starting a new one.
    OutputAppend {
        session: SessionId,
        text: String,
    },
    /// A session's inbox read cursor advanced to `msg` (persisted so restarts do not redeliver).
    InboxRead {
        session: SessionId,
        msg: String,
    },
    /// Session background child process list updated.
    SessionBgProcs {
        session: SessionId,
        procs: Vec<BgProc>,
    },
    ToolCall {
        session: SessionId,
        name: String,
        #[serde(default)]
        input: String,
        /// `None` = in progress; `Some(true/false)` = completed with success/failure.
        ok: Option<bool>,
        #[serde(default)]
        output: Option<String>,
    },
    PermissionRequested {
        request: PermissionRequest,
    },
    PermissionResolved {
        session: SessionId,
        req: String,
        decision: Decision,
        /// Why a rule refused it, for people; absent when a person answered.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    QuestionRequested {
        question: UserQuestion,
    },
    QuestionResolved {
        session: SessionId,
        id: String,
        #[serde(default)]
        answers: Vec<String>,
    },
    BusMessage {
        message: BusMessage,
    },
    TaskChanged {
        task: Task,
    },
    TaskDeleted {
        id: TaskId,
    },
    ArtifactShared {
        artifact: Artifact,
    },
    ReviewCommented {
        review: ReviewComment,
    },
    SessionExited {
        session: SessionId,
        code: Option<i32>,
    },
    Cost {
        session: SessionId,
        cost: Cost,
    },
    /// Session reached a cost or token limit (interrupted current turn and set `over_budget` to `true`).
    SessionOverBudget {
        session: SessionId,
        spent: f64,
        limit: f64,
        #[serde(default)]
        limit_kind: LimitKind,
        /// A turn was running and has been cut off.
        #[serde(default)]
        interrupted: bool,
    },
    /// Token limit in effect for a session (`0` = none). `manual` ones were set by hand and
    /// also clear `over_budget`; the others only report the configured value.
    SessionTokenLimit {
        session: SessionId,
        tokens: u64,
        #[serde(default)]
        manual: bool,
    },
    /// Manually adjusted session cost limit (also clears `over_budget`).
    SessionBudget {
        session: SessionId,
        budget_usd: Option<f64>,
    },
    /// Event log write health status (`ok == false` indicates write failure, TUI displays `log ✗`).
    LogHealth {
        ok: bool,
    },
    /// Session queued prompts changed (`items` contains raw input text list, excluding attachment content).
    QueueChanged {
        session: SessionId,
        items: Vec<String>,
    },
    /// Session structured checkpoint updated.
    CheckpointUpdated {
        session: SessionId,
        checkpoint: SessionCheckpoint,
    },
    /// Cross-host audit trail entry (T155). Never carries message bodies or bundle content.
    XHostAudit {
        audit: XHostAudit,
    },
    /// The complete list of workers this daemon spawned on other hosts (replaces the old list).
    RemoteWorkers {
        workers: Vec<RemoteWorkerInfo>,
    },
    /// The project roots this host registers and hides (replaces the old lists), so clients on
    /// other hosts list the same projects as its own TUI.
    ProjectLists {
        registered: Vec<String>,
        hidden: Vec<String>,
    },
}

impl Event {
    /// Whether v1.13.0 cannot read this event: it takes it for a broken connection, reconnects and
    /// is sent the event again.
    pub fn is_unknown_to_v1_13(&self) -> bool {
        matches!(
            self,
            Event::SessionTokenLimit { .. } | Event::ProjectLists { .. }
        )
    }
}

/// A worker this daemon spawned on another host, as shown to clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteWorkerInfo {
    pub session_id: SessionId,
    /// Host alias in the daemon's own configuration.
    pub host: String,
    pub label: String,
    /// Local session that asked for the worker (`None` when a human did).
    #[serde(default)]
    pub parent: Option<SessionId>,
    #[serde(default)]
    pub scratch: bool,
}

/// One cross-host audit entry: who talked to whom, with what outcome. Only sizes and hashes of
/// payloads are recorded, never the payloads themselves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct XHostAudit {
    /// Operation: `msg_send`, `msg_recv`, `xfer_start`, `xfer_resume`, `xfer_complete`,
    /// `xfer_fail`, `xfer_recv_start`, `xfer_recv_complete`, `xfer_recv_fail`, `relay_gate`,
    /// `web_pair`, `web_revoke` (their `host` is the Web device name or id), `pair_saved` (this
    /// daemon wrote `[remotes].<host>` for a host that paired with it).
    pub op: String,
    /// Remote (source or destination) host name; empty when unknown.
    pub host: String,
    /// Project the operation concerns.
    pub project: String,
    /// Target address (session, `#channel`, branch, ...).
    pub target: String,
    /// `ok` or `rejected` or `failed`.
    pub outcome: String,
    /// Rejection code (`allowlist`, `rate_limit`, `hop_loop`, `relay_only`, ...) or failure detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Payload size in bytes (message body or bundle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Hex SHA-256 of the payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Message or transfer id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// Event + sequence number + timestamp; unit of external communication (socket / log).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record {
    pub seq: Seq,
    pub ts: u64,
    #[serde(flatten)]
    pub event: Event,
}

// ---------------------------------------------------------------------------
// State: fold result of events
// ---------------------------------------------------------------------------

/// Maximum transcript lines retained per session (prevents memory growth on long conversations).
pub const TRANSCRIPT_CAP: usize = 4000;
/// Value of `UserPrompt.from`: daemon-generated prompt (unread reminder, conflict notification, handoff brief, auto-resume).
pub const PROMPT_FROM_ERTANGLE: &str = "ertangle";
/// Prefix for the first line of user prompts in transcript.
pub const USER_PROMPT_MARK: &str = "❯ ";
/// Prefix for the first line of non-user prompts (other agents or ertangle) in transcript, followed by `[source] `.
pub const OTHER_PROMPT_MARK: &str = "» ";

/// Prefix for the first line of a user prompt that is one of the agent's own slash commands.
pub const COMMAND_PROMPT_MARK: &str = "⌘ ";
/// Prefix for every transcript line an agent printed as the output of one of its slash commands.
pub const COMMAND_OUTPUT_MARK: &str = "⎿ ";

/// Whether `text` starts with `/name` where `name` is one of the agent's reported `commands`.
pub fn is_reported_command(text: &str, commands: &[String]) -> bool {
    let Some(rest) = text.strip_prefix('/') else {
        return false;
    };
    let name = rest.split(char::is_whitespace).next().unwrap_or("");
    commands.iter().any(|c| c == name)
}

/// If a transcript line is the first line of a prompt, returns (source name, `None` = user; prompt text).
pub fn parse_prompt_line(line: &str) -> Option<(Option<&str>, &str)> {
    if let Some(rest) = line
        .strip_prefix(USER_PROMPT_MARK)
        .or_else(|| line.strip_prefix(COMMAND_PROMPT_MARK))
    {
        return Some((None, rest));
    }
    let rest = line.strip_prefix(OTHER_PROMPT_MARK)?.strip_prefix('[')?;
    let (name, text) = rest.split_once("] ")?;
    Some((Some(name), text))
}
/// Default maximum retained archived sessions with `native_id` (for browsing in resumption selector).
pub const ARCHIVED_SESSIONS_CAP: usize = 100;
/// Default maximum age of archived sessions, counted from when they ended.
pub const ARCHIVED_MAX_DAYS: u64 = 30;
/// Maximum transcript lines retained for archived historical sessions.
pub const ARCHIVED_TRANSCRIPT_CAP: usize = 200;
/// Maximum retained bus messages.
pub const MESSAGE_CAP: usize = 1000;
/// Maximum retained artifacts.
pub const ARTIFACT_CAP: usize = 500;

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    pub seq: Seq,
    pub sessions: BTreeMap<SessionId, Session>,
    /// Historical sessions removed from active list with `native_id` (for resuming original conversation).
    #[serde(default)]
    pub archived_sessions: BTreeMap<SessionId, Session>,
    pub tasks: BTreeMap<TaskId, Task>,
    pub messages: Vec<BusMessage>,
    #[serde(default)]
    pub artifacts: Vec<Artifact>,
    #[serde(default)]
    pub reviews: Vec<ReviewComment>,
    /// Pending approval requests.
    pub pending_permissions: BTreeMap<String, PermissionRequest>,
    /// Pending interactive user questions.
    #[serde(default)]
    pub pending_questions: BTreeMap<String, UserQuestion>,
    /// Session ID -> output text lines.
    pub transcripts: HashMap<SessionId, VecDeque<String>>,
    /// Event log write health status (defaults to normal).
    #[serde(default = "default_true")]
    pub log_ok: bool,
    /// Configured listeners the daemon cannot open yet (`web` / `listen` -> message for people).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub listener_warnings: BTreeMap<String, String>,
    /// Latest quota reported by each agent (agent ID -> quota).
    #[serde(default)]
    pub quotas: BTreeMap<String, Quota>,
    /// Latest local authentication status probed per agent (agent ID -> status).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub auth_statuses: BTreeMap<String, AuthStatus>,
    /// Queued raw prompt text list per session (session ID -> items).
    #[serde(default)]
    pub queues: BTreeMap<SessionId, Vec<String>>,
    /// Last bus message id already delivered to each session (session ID -> message ID).
    #[serde(default)]
    pub inbox_cursors: BTreeMap<SessionId, String>,
    /// Structured handoff checkpoints per session.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub checkpoints: BTreeMap<SessionId, SessionCheckpoint>,
    /// Workers this daemon spawned on other hosts, sorted by session ID.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remote_workers: Vec<RemoteWorkerInfo>,
    /// Project roots registered on this host (`[tui].projects`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub registered_projects: Vec<String>,
    /// Project roots removed from this host's project list (`[tui].hidden_projects`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_projects: Vec<String>,
    /// Prompts sent while the agent was busy and not yet taken by it, oldest first.
    /// They reach the transcript once taken (see [`Event::PromptDelivered`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pending_prompts: BTreeMap<SessionId, Vec<PendingPrompt>>,
    /// When the prompts in each transcript were sent and how long their turns took.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub prompt_logs: BTreeMap<SessionId, PromptLog>,
}

/// The times of the prompts in one transcript, kept beside its lines.
///
/// Lines are numbered from the first one the transcript ever held, so a number stays with its
/// line when older lines are dropped from the front.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptLog {
    /// Lines dropped from the front of the transcript: the number of its first line.
    #[serde(default)]
    pub dropped: u64,
    /// Oldest first, only for lines still in the transcript.
    #[serde(default)]
    pub entries: VecDeque<PromptTime>,
    /// The prompt whose turn is running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<OpenTurn>,
    /// The line of a prompt that the agent had not taken when its turn ended. It starts the
    /// next turn if the agent goes back to work without being sent anything else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<u64>,
}

impl PromptLog {
    /// The prompt on line number `line`.
    pub fn get(&self, line: u64) -> Option<&PromptTime> {
        let at = self.entries.binary_search_by_key(&line, |e| e.line).ok()?;
        self.entries.get(at)
    }

    /// Notes the prompt on line `line`, the first one since the last turn ended opening a turn.
    fn record(&mut self, line: u64, arrival: Arrival) {
        self.next = None;
        // A turn left open by a prompt the agent never ran.
        if !arrival.in_turn {
            self.open = None;
        }
        let starts_turn = arrival.started_ms.is_some() && self.open.is_none();
        if let Some(started_ms) = arrival.started_ms.filter(|_| starts_turn) {
            self.open = Some(OpenTurn { line, started_ms });
        }
        self.entries.push_back(PromptTime {
            line,
            sent_ms: arrival.sent_ms,
            starts_turn,
            took_ms: None,
        });
    }

    /// Forgets the running turn: its end is unknown, so its prompt gets no duration.
    fn abandon_turn(&mut self) {
        self.open = None;
        self.next = None;
    }

    /// Ends the running turn at `now_ms`.
    fn end_turn(&mut self, now_ms: u64) {
        let Some(open) = self.open.take() else {
            return;
        };
        if let Ok(at) = self.entries.binary_search_by_key(&open.line, |e| e.line) {
            if let Some(entry) = self.entries.get_mut(at) {
                entry.took_ms = Some(now_ms.saturating_sub(open.started_ms));
            }
        }
    }
}

/// How a prompt reached the transcript.
struct Arrival {
    sent_ms: u64,
    /// When the agent started on it; `None` when it is not starting on it.
    started_ms: Option<u64>,
    /// Whether the session is in a turn, or starting one.
    in_turn: bool,
}

/// When a prompt was sent, and how long the turn it started took.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptTime {
    /// Number of the prompt's first line (see [`PromptLog`]).
    pub line: u64,
    pub sent_ms: u64,
    /// Whether this prompt started a turn: only such a prompt gets a duration.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub starts_turn: bool,
    /// From when the agent started on the prompt to the end of the turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub took_ms: Option<u64>,
}

/// A turn that has not ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenTurn {
    /// Number of the line of the prompt that started it.
    pub line: u64,
    pub started_ms: u64,
}

/// A prompt the agent has not taken yet ([`Event::UserPrompt`] with `pending`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPrompt {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// When it was sent; unknown in state written by an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_ms: Option<u64>,
}

impl PendingPrompt {
    /// Whether the agent's echo `delivered` is this prompt: the same text, or an echo with the
    /// prompt's first line as one of its own lines (agents may wrap the text with attachments
    /// or instructions). A substring of a longer line does not count, so a short prompt such
    /// as "ok" is not taken by any echo that happens to contain it.
    pub fn matches(&self, delivered: &str) -> bool {
        let text = self.text.trim();
        if text.is_empty() {
            return false;
        }
        if delivered.trim() == text {
            return true;
        }
        let key = text.lines().next().map(str::trim).unwrap_or("");
        delivered.lines().any(|l| l.trim() == key)
    }
}

impl Default for State {
    fn default() -> Self {
        State {
            seq: 0,
            sessions: BTreeMap::new(),
            archived_sessions: BTreeMap::new(),
            tasks: BTreeMap::new(),
            messages: Vec::new(),
            artifacts: Vec::new(),
            reviews: Vec::new(),
            pending_permissions: BTreeMap::new(),
            pending_questions: BTreeMap::new(),
            transcripts: HashMap::new(),
            log_ok: true,
            listener_warnings: BTreeMap::new(),
            quotas: BTreeMap::new(),
            auth_statuses: BTreeMap::new(),
            queues: BTreeMap::new(),
            inbox_cursors: BTreeMap::new(),
            checkpoints: BTreeMap::new(),
            remote_workers: Vec::new(),
            registered_projects: Vec::new(),
            hidden_projects: Vec::new(),
            pending_prompts: BTreeMap::new(),
            prompt_logs: BTreeMap::new(),
        }
    }
}

/// Error returned by [`State::resolve_session_in_project`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveSessionError {
    /// The target query was empty after trimming.
    Empty,
    /// No session matched the query in the target project.
    NotFound(String),
    /// Multiple live sessions matched a role shorthand in the target project.
    Ambiguous { query: String, matches: Vec<String> },
}

impl std::fmt::Display for ResolveSessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "Session target cannot be empty"),
            Self::NotFound(query) => write!(f, "Session '{query}' not found"),
            Self::Ambiguous { query, matches } => {
                write!(f, "Ambiguous role '{query}': {}", matches.join(", "))
            }
        }
    }
}

impl std::error::Error for ResolveSessionError {}

impl State {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clones every field except `transcripts`, which is left empty.
    ///
    /// Used for lightweight summaries (e.g. MCP bridges) that never read transcripts.
    /// Exhaustive destructuring makes adding a new `State` field a compile error here,
    /// so the summary can never silently drop data.
    pub fn clone_without_transcripts(&self) -> State {
        let State {
            seq,
            sessions,
            archived_sessions,
            tasks,
            messages,
            artifacts,
            reviews,
            pending_permissions,
            pending_questions,
            transcripts: _,
            log_ok,
            listener_warnings,
            quotas,
            auth_statuses,
            queues,
            inbox_cursors,
            checkpoints,
            remote_workers,
            registered_projects,
            hidden_projects,
            pending_prompts,
            prompt_logs: _,
        } = self;
        State {
            seq: *seq,
            sessions: sessions.clone(),
            archived_sessions: archived_sessions.clone(),
            tasks: tasks.clone(),
            messages: messages.clone(),
            artifacts: artifacts.clone(),
            reviews: reviews.clone(),
            pending_permissions: pending_permissions.clone(),
            pending_questions: pending_questions.clone(),
            transcripts: HashMap::new(),
            log_ok: *log_ok,
            listener_warnings: listener_warnings.clone(),
            quotas: quotas.clone(),
            auth_statuses: auth_statuses.clone(),
            queues: queues.clone(),
            inbox_cursors: inbox_cursors.clone(),
            checkpoints: checkpoints.clone(),
            remote_workers: remote_workers.clone(),
            registered_projects: registered_projects.clone(),
            hidden_projects: hidden_projects.clone(),
            pending_prompts: pending_prompts.clone(),
            prompt_logs: BTreeMap::new(),
        }
    }

    /// Drops pending questions owned by a session that exited or was removed.
    fn remove_session_questions(&mut self, session: &str) {
        let ids: Vec<String> = self
            .pending_questions
            .values()
            .filter(|q| q.session == session)
            .map(|q| q.id.clone())
            .collect();
        for id in ids {
            self.pending_questions.remove(&id);
        }
    }

    /// Drops what an ended session still asked: nobody is left to take the answer.
    fn remove_session_requests(&mut self, session: &str) {
        self.remove_session_questions(session);
        self.pending_permissions.retain(|_, p| p.session != session);
    }

    /// Restores a session from `WaitingApproval` back to `Busy` once it has no
    /// remaining pending permission requests or interactive questions.
    fn resume_if_no_pending_prompts(&mut self, session: &str) {
        let has_pending = self
            .pending_permissions
            .values()
            .any(|p| p.session == session)
            || self
                .pending_questions
                .values()
                .any(|q| q.session == session);
        if has_pending {
            return;
        }
        if let Some(s) = self.sessions.get_mut(session) {
            if s.status == SessionStatus::WaitingApproval {
                s.status = SessionStatus::Busy;
            }
        }
    }

    /// Transcript lines of a prompt to `session`: first line `❯ ` (user), `⌘ ` (reported agent
    /// command) or `» [source] ` (agent or ertangle), later lines indented by two spaces.
    fn prompt_lines(&self, session: &str, text: &str, from: Option<&str>) -> Vec<String> {
        let is_command = self
            .sessions
            .get(session)
            .is_some_and(|s| is_reported_command(text, &s.slash_commands));
        let head = match from {
            None if is_command => COMMAND_PROMPT_MARK.to_string(),
            None => USER_PROMPT_MARK.to_string(),
            Some(f) => {
                let name = self
                    .sessions
                    .get(f)
                    .map(|s| s.label.clone())
                    .unwrap_or_else(|| f.to_string());
                format!("{OTHER_PROMPT_MARK}[{name}] ")
            }
        };
        let text = text.trim_end_matches('\n');
        if text.is_empty() {
            return Vec::new();
        }
        text.split('\n')
            .enumerate()
            .map(|(i, line)| {
                if i == 0 {
                    format!("{head}{line}")
                } else {
                    format!("  {line}")
                }
            })
            .collect()
    }

    /// The pending prompts of `session` as transcript lines, oldest first (see [`Self::pending_prompts`]).
    pub fn pending_prompt_lines(&self, session: &str) -> Vec<String> {
        self.pending_prompts
            .get(session)
            .into_iter()
            .flatten()
            .flat_map(|p| self.prompt_lines(session, &p.text, p.from.as_deref()))
            .collect()
    }

    /// Appends a prompt to the transcript (see [`Self::prompt_lines`]). `sent_ms` is when it was
    /// sent, `started_ms` when the agent started on it, if it is starting on it now.
    fn push_user_prompt(
        &mut self,
        session: &str,
        text: &str,
        from: Option<&str>,
        sent_ms: Option<u64>,
        started_ms: Option<u64>,
    ) {
        if let Some(s) = self.sessions.get_mut(session) {
            s.active_tools.retain(|t| !t.launched);
        }
        let lines = self.prompt_lines(session, text, from);
        if lines.is_empty() {
            return;
        }
        if let Some(sent_ms) = sent_ms {
            self.record_prompt_time(session, sent_ms, started_ms);
        }
        let buf = self.transcripts.entry(session.to_string()).or_default();
        buf.extend(lines);
        self.trim_transcript(session, TRANSCRIPT_CAP);
    }

    /// Records the times of the prompt about to be appended to a transcript.
    fn record_prompt_time(&mut self, session: &str, sent_ms: u64, started_ms: Option<u64>) {
        let status = self.sessions.get(session).map(|s| s.status);
        let in_turn = matches!(
            status,
            Some(SessionStatus::Busy | SessionStatus::WaitingApproval | SessionStatus::Starting)
        );
        // An exited session runs nothing until it is resumed. A failed one still takes prompts:
        // a failed turn leaves the agent process running.
        let is_over = status == Some(SessionStatus::Exited);
        let line = self.next_line(session);
        let arrival = Arrival {
            sent_ms,
            started_ms: started_ms.filter(|_| !is_over),
            in_turn,
        };
        self.prompt_logs
            .entry(session.to_string())
            .or_default()
            .record(line, arrival);
    }

    /// Forgets the running turn of `session` (see [`PromptLog::abandon_turn`]).
    fn abandon_turn(&mut self, session: &str) {
        if let Some(log) = self.prompt_logs.get_mut(session) {
            log.abandon_turn();
        }
    }

    /// Drops lines from the front of a transcript down to `cap`, with the times of their prompts.
    /// Returns whether anything was dropped.
    fn trim_transcript(&mut self, session: &str, cap: usize) -> bool {
        let Some(buf) = self.transcripts.get_mut(session) else {
            return false;
        };
        let excess = buf.len().saturating_sub(cap);
        if excess == 0 {
            return false;
        }
        buf.drain(..excess);
        if let Some(log) = self.prompt_logs.get_mut(session) {
            log.dropped = log.dropped.saturating_add(excess as u64);
            while log.entries.front().is_some_and(|e| e.line < log.dropped) {
                log.entries.pop_front();
            }
        }
        true
    }

    /// Removes a session's transcript with everything kept beside it.
    pub fn remove_transcript(&mut self, session: &str) {
        self.transcripts.remove(session);
        self.prompt_logs.remove(session);
    }

    /// The line number the next line of a transcript gets.
    fn next_line(&self, session: &str) -> u64 {
        let dropped = self.prompt_logs.get(session).map_or(0, |log| log.dropped);
        let len = self.transcripts.get(session).map_or(0, VecDeque::len);
        dropped.saturating_add(len as u64)
    }

    /// The turn ended with prompts the agent had not taken, the first of them on line `from` or
    /// later: an agent that now turns to them says nothing more than that it is busy again.
    fn await_untaken_prompt(&mut self, session: &str, from: u64) {
        let Some(log) = self.prompt_logs.get_mut(session) else {
            return;
        };
        let at = log.entries.partition_point(|e| e.line < from);
        if let Some(entry) = log.entries.get_mut(at) {
            entry.starts_turn = true;
            log.next = Some(entry.line);
        }
    }

    /// Starts the turn of the prompt that waited for the agent to get back to work.
    fn start_awaited_turn(&mut self, session: &str, now_ms: u64) {
        if let Some(log) = self.prompt_logs.get_mut(session) {
            if let Some(line) = log.next.take().filter(|_| log.open.is_none()) {
                log.open = Some(OpenTurn {
                    line,
                    started_ms: now_ms,
                });
            }
        }
    }

    /// Ends the running turn of `session`, giving its prompt a duration.
    fn end_turn(&mut self, session: &str, now_ms: u64) {
        if let Some(log) = self.prompt_logs.get_mut(session) {
            log.end_turn(now_ms);
        }
    }

    /// Ends the turn if `session` is in one: it is about to stop being busy.
    fn end_running_turn(&mut self, session: &str, now_ms: u64) {
        let is_running = self.sessions.get(session).is_some_and(|s| {
            matches!(
                s.status,
                SessionStatus::Busy | SessionStatus::WaitingApproval
            )
        });
        if is_running {
            self.end_turn(session, now_ms);
        }
    }

    /// Moves the oldest `n` pending prompts of `session` into the transcript, in order.
    /// `taken_ms` is when the agent took them; `None` when its turn ended without saying so.
    fn flush_pending_prompts(&mut self, session: &str, n: usize, taken_ms: Option<u64>) {
        let Some(list) = self.pending_prompts.get_mut(session) else {
            return;
        };
        let taken: Vec<PendingPrompt> = list.drain(..n.min(list.len())).collect();
        if list.is_empty() {
            self.pending_prompts.remove(session);
        }
        for p in taken {
            self.push_user_prompt(session, &p.text, p.from.as_deref(), p.sent_ms, taken_ms);
        }
    }

    /// The agent's turn is over (or it stopped): whatever it was sent has been taken or never will be,
    /// so every pending prompt goes to the transcript rather than being lost.
    fn flush_all_pending_prompts(&mut self, session: &str) {
        self.flush_pending_prompts(session, usize::MAX, None);
    }

    fn is_waiting_for_quota(&self, session: &str) -> bool {
        self.sessions
            .get(session)
            .is_some_and(|s| s.quota_wait.is_some())
    }

    fn start_quota_wait(&mut self, session: &str, now_ms: u64) {
        if let Some(s) = self.sessions.get_mut(session) {
            s.quota_streak.get_or_insert(QuotaStreak {
                since_ms: now_ms,
                failures: 0,
                retries: 0,
                retrying_since_ms: None,
            });
            s.quota_wait = Some(QuotaWait {
                since_ms: now_ms,
                reset_ms: None,
                long_until_ms: None,
                blocked_tasks: Vec::new(),
            });
        }
        self.note_quota_reset(session, now_ms);
    }

    /// Remembers when a used-up quota reopens, for the data to have moved on by then.
    fn note_quota_reset(&mut self, session: &str, now_ms: u64) {
        let Some(s) = self.sessions.get_mut(session) else {
            return;
        };
        let (Some(wait), Some(quota)) = (s.quota_wait.as_mut(), self.quotas.get(s.kind.id()))
        else {
            return;
        };
        let model = s.model.as_deref();
        if !quota.is_reached_for(model, now_ms) {
            return;
        }
        if let Some(at) = quota.reopens_at_ms(model, now_ms) {
            wait.reset_ms = Some(at);
        }
    }

    fn push_transcript_line(&mut self, session: &str, line: String) {
        let buf = self.transcripts.entry(session.to_string()).or_default();
        buf.push_back(line);
        self.trim_transcript(session, TRANSCRIPT_CAP);
    }

    /// Moves terminated session from active list; archives to `archived_sessions` if possessing `native_id` for future resumption.
    pub fn archive_session(&mut self, session: &str) {
        self.remove_session_questions(session);
        if let Some(mut s) = self.sessions.remove(session) {
            if s.native_id.is_some() && !s.scratch {
                s.status = SessionStatus::Exited;
                s.quota_wait = None;
                s.active_tools.clear();
                s.bg_procs.clear();
                let need_summary = s
                    .status_note
                    .as_deref()
                    .is_none_or(|n| n.is_empty() || n.contains(":resume"));
                if need_summary {
                    if let Some(last_prompt) = self.transcripts.get(session).and_then(|buf| {
                        buf.iter()
                            .rev()
                            .find_map(|line| parse_prompt_line(line).map(|(_, t)| t))
                    }) {
                        let snippet: String = last_prompt.trim().chars().take(80).collect();
                        if !snippet.is_empty() {
                            s.status_note = Some(snippet);
                        }
                    }
                }
                self.trim_transcript(session, ARCHIVED_TRANSCRIPT_CAP);
                if let Some(buf) = self.transcripts.get_mut(session) {
                    buf.shrink_to_fit();
                }
                self.archived_sessions.insert(session.to_string(), s);
            } else {
                self.remove_transcript(session);
            }
        } else {
            self.remove_transcript(session);
        }
        self.queues.remove(session);
        self.pending_permissions.retain(|_, p| p.session != session);
        self.pending_questions.retain(|_, q| q.session != session);
    }

    /// Trims transcripts of ended sessions older than `ttl_ms` down to
    /// `ARCHIVED_TRANSCRIPT_CAP` and shrinks their buffers. Returns the number
    /// of sessions trimmed.
    pub fn trim_stale_ended_transcripts(&mut self, now_ms: u64, ttl_ms: u64) -> usize {
        let stale: Vec<SessionId> = self
            .sessions
            .values()
            .filter(|s| {
                !s.status.is_live() && now_ms.saturating_sub(s.ended_or_created_ms()) >= ttl_ms
            })
            .map(|s| s.id.clone())
            .collect();
        let mut trimmed = 0;
        for id in stale {
            if self.trim_transcript(&id, ARCHIVED_TRANSCRIPT_CAP) {
                if let Some(buf) = self.transcripts.get_mut(&id) {
                    buf.shrink_to_fit();
                }
                trimmed += 1;
            }
        }
        trimmed
    }

    /// Archived session ids that exceed the retention limits: older than `max_days`
    /// (counted from when they ended) or beyond the newest `max_count` entries.
    pub fn archived_to_prune(
        &self,
        now_ms: u64,
        max_count: usize,
        max_days: u64,
    ) -> Vec<SessionId> {
        let max_age_ms = max_days.saturating_mul(86_400_000);
        let mut by_age: Vec<(&SessionId, u64)> = self
            .archived_sessions
            .iter()
            .map(|(id, s)| (id, s.ended_or_created_ms()))
            .collect();
        // Newest first; ties broken by id for determinism.
        by_age.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        by_age
            .into_iter()
            .enumerate()
            .filter(|(i, (_, ended))| *i >= max_count || now_ms.saturating_sub(*ended) > max_age_ms)
            .map(|(_, (id, _))| id.clone())
            .collect()
    }

    /// Applies an event to state. `rec.seq` updates `self.seq`.
    pub fn apply(&mut self, rec: &Record) {
        self.seq = self.seq.max(rec.seq);
        match &rec.event {
            Event::Snapshot { state } => {
                *self = (**state).clone();
                self.seq = rec.seq;
            }
            Event::SessionStarted { session } => {
                self.archived_sessions.remove(&session.id);
                let mut session = session.clone();
                if session.status.is_live() {
                    session.ended_ms = None;
                }
                self.sessions.insert(session.id.clone(), session);
            }
            Event::SessionStatus { session, status } => {
                // A turn the agent started by itself also makes the last prediction stale.
                if *status == SessionStatus::Busy {
                    if let Some(s) = self.sessions.get_mut(session) {
                        s.prompt_suggestion = None;
                    }
                }
                if !matches!(status, SessionStatus::Busy | SessionStatus::WaitingApproval) {
                    self.end_running_turn(session, rec.ts);
                }
                if !matches!(status, SessionStatus::Busy | SessionStatus::WaitingApproval)
                    && !self.is_waiting_for_quota(session)
                {
                    let from = self.next_line(session);
                    self.flush_all_pending_prompts(session);
                    if *status == SessionStatus::Idle {
                        self.await_untaken_prompt(session, from);
                    }
                }
                let was_idle = self
                    .sessions
                    .get(session)
                    .is_some_and(|s| s.status == SessionStatus::Idle);
                if was_idle && *status == SessionStatus::Busy {
                    self.start_awaited_turn(session, rec.ts);
                }
                if !status.is_live() {
                    self.remove_session_requests(session);
                }
                if matches!(
                    status,
                    SessionStatus::Failed | SessionStatus::Exited | SessionStatus::Sleeping
                ) {
                    self.abandon_turn(session);
                }
                if let Some(s) = self.sessions.get_mut(session) {
                    if s.status == SessionStatus::Busy && *status == SessionStatus::Idle {
                        s.last_turn_ms = Some(rec.ts);
                        s.quota_streak = None;
                    }
                    if status.is_live() {
                        s.quota_wait = None;
                    }
                    s.status = *status;
                    s.ended_ms = if status.is_live() {
                        None
                    } else {
                        s.ended_ms.or(Some(rec.ts))
                    };
                    if *status != SessionStatus::Busy && *status != SessionStatus::WaitingApproval {
                        s.active_tools.clear();
                    }
                    if !status.is_live() {
                        // Ended sessions are no longer scanned, so the list would stay stale.
                        s.bg_procs.clear();
                    }
                }
            }
            Event::InboxRead { session, msg } => {
                self.inbox_cursors.insert(session.clone(), msg.clone());
            }
            Event::SessionBgProcs { session, procs } => {
                if let Some(s) = self.sessions.get_mut(session) {
                    s.bg_procs = procs.clone();
                }
            }
            Event::SessionContext {
                session,
                used,
                window,
            } => {
                if let Some(s) = self.sessions.get_mut(session) {
                    // Window size is updated only when reported by agent; reuses previous size otherwise.
                    let window = window.or(s.context.and_then(|c| c.window));
                    // used == 0 indicates window size update only; reuses previous usage.
                    let used = if *used == 0 {
                        s.context.map_or(0, |c| c.used)
                    } else {
                        *used
                    };
                    s.context = Some(ContextUsage { used, window });
                }
            }
            Event::QuotaUpdated { quota } => {
                let mut quota = quota.clone();
                quota.normalize_window_names();
                if let Some(prev) = self.quotas.get(&quota.agent) {
                    quota.keep_unreported_windows(prev, rec.ts);
                }
                let agent = quota.agent.clone();
                self.quotas.insert(agent.clone(), quota);
                let waiting: Vec<SessionId> = self
                    .sessions
                    .values()
                    .filter(|s| s.quota_wait.is_some() && s.kind.id() == agent)
                    .map(|s| s.id.clone())
                    .collect();
                for session in waiting {
                    self.note_quota_reset(&session, rec.ts);
                }
            }
            Event::AuthUpdated { auth } => {
                self.auth_statuses.insert(auth.agent.clone(), auth.clone());
            }
            Event::QuotaWaitStarted { session } => self.start_quota_wait(session, rec.ts),
            Event::QuotaWaitLong {
                session,
                until_ms,
                tasks,
            } => {
                if let Some(wait) = self
                    .sessions
                    .get_mut(session)
                    .and_then(|s| s.quota_wait.as_mut())
                {
                    wait.long_until_ms = Some(*until_ms);
                    wait.blocked_tasks = tasks.clone();
                }
            }
            Event::QuotaWaitResumed { session, by } => {
                self.pending_prompts.remove(session);
                if let Some(s) = self.sessions.get_mut(session) {
                    s.quota_wait = None;
                    match (by, s.quota_streak.as_mut()) {
                        (ResumeKind::Manual, _) => s.quota_streak = None,
                        (ResumeKind::AfterReset, Some(streak)) => {
                            streak.failures = streak.failures.saturating_add(1);
                            streak.retrying_since_ms = None;
                        }
                        (ResumeKind::Retry, Some(streak)) => {
                            streak.retries = streak.retries.saturating_add(1);
                            streak.retrying_since_ms.get_or_insert(rec.ts);
                        }
                        (_, None) => {}
                    }
                }
            }
            Event::QuotaWaitDropped { session } => {
                self.flush_all_pending_prompts(session);
                if let Some(s) = self.sessions.get_mut(session) {
                    s.quota_wait = None;
                    s.quota_streak = None;
                }
            }
            Event::SessionLimited {
                session,
                detail,
                wait,
            } => {
                self.end_running_turn(session, rec.ts);
                self.abandon_turn(session);
                if *wait {
                    self.start_quota_wait(session, rec.ts);
                } else {
                    self.flush_all_pending_prompts(session);
                }
                if let Some(s) = self.sessions.get_mut(session) {
                    s.status = SessionStatus::Failed;
                    s.active_tools.clear();
                    s.ended_ms = s.ended_ms.or(Some(rec.ts));
                    let d: String = detail.chars().take(80).collect();
                    s.status_note = Some(tr!("額度用完：{d} (可用 handoff 交接)", d = d));
                }
            }
            Event::SessionRemoved { session } => {
                self.end_running_turn(session, rec.ts);
                self.flush_all_pending_prompts(session);
                self.archive_session(session);
            }
            Event::ArchivePruned { sessions } => {
                for id in sessions {
                    self.archived_sessions.remove(id);
                    self.remove_transcript(id);
                }
            }
            Event::SessionModel { session, model } => {
                if let Some(s) = self.sessions.get_mut(session) {
                    s.model = Some(model.clone());
                }
            }
            Event::SessionCommands {
                session,
                commands,
                details,
            } => {
                if let Some(s) = self.sessions.get_mut(session) {
                    s.slash_commands = commands.clone();
                    // A later report of names only keeps what was already described.
                    if details.is_empty() {
                        s.command_info.retain(|i| commands.contains(&i.name));
                    } else {
                        s.command_info = details.clone();
                    }
                }
                // The command list can arrive after a prompt was echoed, so re-mark what is already there.
                if let Some(buf) = self.transcripts.get_mut(session) {
                    for line in buf.iter_mut() {
                        if let Some(text) = line.strip_prefix(USER_PROMPT_MARK) {
                            if is_reported_command(text, commands) {
                                *line = format!("{COMMAND_PROMPT_MARK}{text}");
                            }
                        }
                    }
                }
            }
            Event::SessionEffort { session, effort } => {
                if let Some(s) = self.sessions.get_mut(session) {
                    s.effort = Some(effort.clone());
                }
            }
            Event::SessionNativeId { session, native_id } => {
                if let Some(s) = self.sessions.get_mut(session) {
                    s.native_id = Some(native_id.clone());
                }
            }
            Event::SessionCleared { session } => {
                // A new conversation: prompts the old one never took go away with its transcript.
                self.pending_prompts.remove(session);
                self.remove_session_questions(session);
                self.pending_permissions
                    .retain(|_, p| p.session != *session);
                self.remove_transcript(session);
                if let Some(s) = self.sessions.get_mut(session) {
                    s.native_id = None;
                    s.title = None;
                    s.prompt_suggestion = None;
                    s.cost = Cost::default();
                    s.context = None;
                    s.status_note = None;
                    s.slash_commands.clear();
                    s.command_info.clear();
                    s.active_tools.clear();
                    s.bg_procs.clear();
                    s.tool_calls = 0;
                    s.over_budget = false;
                    s.limit_hit = None;
                    s.quota_wait = None;
                    s.quota_streak = None;
                }
            }
            Event::SessionLabel { session, label } => {
                if let Some(s) = self.sessions.get_mut(session) {
                    s.label = label.clone();
                } else if let Some(s) = self.archived_sessions.get_mut(session) {
                    s.label = label.clone();
                }
            }
            Event::SessionTitle { session, title } => {
                if let Some(s) = self.sessions.get_mut(session) {
                    s.title = Some(title.clone());
                } else if let Some(s) = self.archived_sessions.get_mut(session) {
                    s.title = Some(title.clone());
                }
            }
            Event::PromptSuggestion { session, text } => {
                if let Some(s) = self.sessions.get_mut(session) {
                    s.prompt_suggestion = text.clone();
                }
            }
            Event::SessionMerged { session, tip } => {
                if let Some(s) = self.sessions.get_mut(session) {
                    s.merged_tip = tip.clone();
                }
            }
            Event::SessionNote { session, note } => {
                if let Some(s) = self.sessions.get_mut(session) {
                    s.status_note = if note.is_empty() {
                        None
                    } else {
                        Some(note.clone())
                    };
                }
            }
            Event::SessionChannels { session, channels } => {
                if let Some(s) = self.sessions.get_mut(session) {
                    s.channels = channels.clone();
                }
            }
            Event::SessionHandedOff { from, to } => {
                if self.is_waiting_for_quota(from) {
                    self.flush_all_pending_prompts(from);
                }
                if let Some(s) = self.sessions.get_mut(from) {
                    s.quota_wait = None;
                    s.handed_off_to = Some(to.clone());
                }
            }
            Event::UserPrompt {
                session,
                text,
                from,
                pending,
                sent_ms,
                shell,
            } => {
                let sent_ms = sent_ms.unwrap_or(rec.ts);
                if let Some(s) = self.sessions.get_mut(session) {
                    s.prompt_suggestion = None;
                }
                if *pending {
                    self.pending_prompts
                        .entry(session.clone())
                        .or_default()
                        .push(PendingPrompt {
                            text: text.clone(),
                            from: from.clone(),
                            sent_ms: Some(sent_ms),
                        });
                } else {
                    self.push_user_prompt(
                        session,
                        text,
                        from.as_deref(),
                        Some(sent_ms),
                        (!shell).then_some(rec.ts),
                    );
                }
            }
            Event::PromptDelivered {
                session,
                text,
                new_turn,
            } => {
                let upto = self
                    .pending_prompts
                    .get(session)
                    .and_then(|list| list.iter().position(|p| p.matches(text)));
                if let Some(n) = upto {
                    if *new_turn {
                        self.end_turn(session, rec.ts);
                    }
                    self.flush_pending_prompts(session, n.saturating_add(1), Some(rec.ts));
                }
            }
            Event::Output { session, text } => {
                let buf = self.transcripts.entry(session.clone()).or_default();
                // Trailing newline should not produce an empty line; intermediate empty lines are preserved.
                let mut parts: Vec<&str> = text.split('\n').collect();
                if parts.last() == Some(&"") {
                    parts.pop();
                }
                for line in parts {
                    buf.push_back(line.to_string());
                }
                self.trim_transcript(session, TRANSCRIPT_CAP);
            }
            Event::OutputAppend { session, text } => {
                let buf = self.transcripts.entry(session.clone()).or_default();
                let mut parts = text.split('\n');
                if let Some(first) = parts.next() {
                    match buf.back_mut() {
                        Some(last) => last.push_str(first),
                        None => buf.push_back(first.to_string()),
                    }
                }
                let rest: Vec<&str> = parts.collect();
                // Same rule as `Output`: a trailing newline does not make an empty line.
                let rest = match rest.split_last() {
                    Some((&"", init)) => init,
                    _ => &rest[..],
                };
                for line in rest {
                    buf.push_back((*line).to_string());
                }
                self.trim_transcript(session, TRANSCRIPT_CAP);
            }
            Event::ToolCall {
                session,
                name,
                input,
                ok,
                output,
            } => {
                if let Some(s) = self.sessions.get_mut(session) {
                    if ok.is_none() && !name.is_empty() {
                        s.tool_calls = s.tool_calls.saturating_add(1);
                        let is_sub = is_subagent_tool(name);
                        let sum = tool_summary(input).unwrap_or_default();
                        s.active_tools.push(ActiveTool {
                            name: name.clone(),
                            summary: sum,
                            started_ms: now_millis(),
                            is_subagent: is_sub,
                            launched: false,
                        });
                    } else if let Some(ok) = ok {
                        finish_active_tool(&mut s.active_tools, name, *ok);
                    }
                }
                if ok.is_none() && !name.is_empty() {
                    let line = match tool_summary(input) {
                        Some(sum) => format!("▸ {name}: {sum}"),
                        None => format!("▸ {name}"),
                    };
                    self.push_transcript_line(session, line);
                } else if let Some(ok) = ok {
                    // Tool results: show one-line summary on success, show failure reason on error.
                    let out = output.as_deref().unwrap_or("");
                    let first = out.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                    let extra = out
                        .lines()
                        .filter(|l| !l.trim().is_empty())
                        .count()
                        .saturating_sub(1);
                    let mut text: String = first.trim().chars().take(100).collect();
                    if first.trim().chars().count() > 100 || extra > 0 {
                        text.push_str(&if extra > 0 {
                            tr!(" …(+{extra} 行)", extra = extra)
                        } else {
                            "…".into()
                        });
                    }
                    let line = match (ok, text.is_empty()) {
                        (true, true) => "  ✓".to_string(),
                        (true, false) => format!("  ✓ {text}"),
                        (false, true) => format!("  ✗ {}", tr!("失敗")),
                        (false, false) => format!("  ✗ {text}"),
                    };
                    self.push_transcript_line(session, line);
                }
            }
            Event::PermissionRequested { request } => {
                self.pending_permissions
                    .insert(request.req.clone(), request.clone());
                if let Some(s) = self.sessions.get_mut(&request.session) {
                    s.status = SessionStatus::WaitingApproval;
                }
            }
            Event::PermissionResolved {
                session,
                req,
                reason,
                ..
            } => {
                self.pending_permissions.remove(req);
                if let Some(reason) = reason {
                    self.push_transcript_line(session, format!("⛔ {reason}"));
                }
                self.resume_if_no_pending_prompts(session);
            }
            Event::QuestionRequested { question } => {
                self.pending_questions
                    .insert(question.id.clone(), question.clone());
                if let Some(s) = self.sessions.get_mut(&question.session) {
                    s.status = SessionStatus::WaitingApproval;
                }
            }
            Event::QuestionResolved { session, id, .. } => {
                self.pending_questions.remove(id);
                self.resume_if_no_pending_prompts(session);
            }
            Event::BusMessage { message } => {
                self.messages.push(message.clone());
                while self.messages.len() > MESSAGE_CAP {
                    self.messages.remove(0);
                }
            }
            Event::TaskChanged { task } => {
                self.tasks.insert(task.id.clone(), task.clone());
            }
            Event::TaskDeleted { id } => {
                self.tasks.remove(id);
            }
            Event::ArtifactShared { artifact } => {
                self.artifacts.push(artifact.clone());
                while self.artifacts.len() > ARTIFACT_CAP {
                    self.artifacts.remove(0);
                }
            }
            Event::ReviewCommented { review } => {
                let line = format!("💬 review [{}]: {}", review.location, review.comment);
                self.push_transcript_line(&review.session, line);
                self.reviews.push(review.clone());
                while self.reviews.len() > ARTIFACT_CAP {
                    self.reviews.remove(0);
                }
            }
            Event::TurnLost { session } => self.abandon_turn(session),
            Event::SessionExited { session, .. } => {
                self.end_running_turn(session, rec.ts);
                self.abandon_turn(session);
                if !self.is_waiting_for_quota(session) {
                    self.flush_all_pending_prompts(session);
                }
                self.remove_session_requests(session);
                if let Some(s) = self.sessions.get_mut(session) {
                    if s.status.is_live() {
                        s.status = SessionStatus::Exited;
                    }
                    s.active_tools.clear();
                    s.prompt_suggestion = None;
                    s.ended_ms = s.ended_ms.or(Some(rec.ts));
                }
            }
            Event::Cost { session, cost } => {
                if let Some(s) = self.sessions.get_mut(session) {
                    s.cost = *cost;
                    s.last_turn_ms = Some(rec.ts);
                }
            }
            Event::SessionOverBudget {
                session,
                spent,
                limit,
                limit_kind,
                interrupted,
            } => {
                if let Some(s) = self.sessions.get_mut(session) {
                    s.over_budget = true;
                    s.limit_hit = Some(LimitHit {
                        kind: *limit_kind,
                        spent: *spent,
                        limit: *limit,
                        interrupted: *interrupted,
                    });
                }
            }
            Event::SessionTokenLimit {
                session,
                tokens,
                manual,
            } => {
                if let Some(s) = self.sessions.get_mut(session) {
                    s.token_limit = Some(*tokens);
                    s.token_limit_manual = *manual;
                    // A configured limit raised past the usage lets the session go on as well.
                    let lifted = *tokens == 0 || s.effective_tokens() < *tokens;
                    let stopped_by_tokens =
                        s.limit_hit.is_some_and(|h| h.kind == LimitKind::Tokens);
                    if *manual || (lifted && stopped_by_tokens) {
                        s.over_budget = false;
                        s.limit_hit = None;
                    }
                }
            }
            Event::SessionBudget {
                session,
                budget_usd,
            } => {
                if let Some(s) = self.sessions.get_mut(session) {
                    s.budget_usd = *budget_usd;
                    s.over_budget = false;
                    s.limit_hit = None;
                }
            }
            Event::LogHealth { ok } => {
                self.log_ok = *ok;
            }
            Event::QueueChanged { session, items } => {
                if items.is_empty() {
                    self.queues.remove(session);
                } else {
                    self.queues.insert(session.clone(), items.clone());
                }
            }
            Event::CheckpointUpdated {
                session,
                checkpoint,
            } => {
                if checkpoint.is_empty() {
                    self.checkpoints.remove(session);
                } else {
                    self.checkpoints.insert(session.clone(), checkpoint.clone());
                }
            }
            // Audit entries only live in the log; they do not change state.
            Event::XHostAudit { .. } => {}
            Event::RemoteWorkers { workers } => self.remote_workers = workers.clone(),
            Event::ProjectLists { registered, hidden } => {
                self.registered_projects = registered.clone();
                self.hidden_projects = hidden.clone();
            }
        }
    }

    /// Calculates depth of `sid` (human-created sessions are level 0, child agents increment sequentially).
    pub fn session_depth(&self, sid: &str) -> usize {
        let mut depth = 0;
        let mut cur = sid;
        let mut seen = std::collections::HashSet::new();
        while seen.insert(cur) {
            let Some(parent) = self
                .sessions
                .get(cur)
                .and_then(|s| s.parent.as_deref())
                .filter(|p| self.sessions.contains_key(*p))
            else {
                break;
            };
            depth += 1;
            cur = parent;
        }
        depth
    }

    /// Traverses upward along `parent` to find the root session ID of the tree.
    pub fn tree_root(&self, sid: &str) -> SessionId {
        let mut cur = sid;
        let mut seen = std::collections::HashSet::new();
        while seen.insert(cur) {
            let Some(parent) = self
                .sessions
                .get(cur)
                .and_then(|s| s.parent.as_deref())
                .filter(|p| self.sessions.contains_key(*p))
            else {
                break;
            };
            cur = parent;
        }
        cur.to_string()
    }

    /// Returns all session IDs in the same tree as `sid` (root and all descendants).
    pub fn tree_sessions(&self, sid: &str) -> Vec<SessionId> {
        let root = self.tree_root(sid);
        self.sessions
            .keys()
            .filter(|id| self.tree_root(id) == root)
            .cloned()
            .collect()
    }

    /// Calculates total USD cost for the same tree as `sid` (root and all descendants).
    pub fn tree_cost_usd(&self, sid: &str) -> f64 {
        let root = self.tree_root(sid);
        self.sessions
            .values()
            .filter(|s| self.tree_root(&s.id) == root)
            .map(|s| s.cost.usd)
            .sum()
    }

    /// Counts live direct child sessions currently running under `parent_id`.
    pub fn live_children_count(&self, parent_id: &str) -> usize {
        self.sessions
            .values()
            .filter(|s| {
                s.parent.as_deref() == Some(parent_id)
                    && s.status.is_live()
                    && !self.is_finished_worker(s)
            })
            .count()
    }

    /// An idle child whose work is done: all its tasks are `done`, or it has none and sent `TASK_DONE`.
    /// It stays alive for reuse but no longer occupies one of its parent's `max_children` slots.
    fn is_finished_worker(&self, s: &Session) -> bool {
        if !matches!(s.status, SessionStatus::Idle | SessionStatus::Sleeping) {
            return false;
        }
        let mut assigned = self
            .tasks
            .values()
            .filter(|t| t.assignee.as_deref() == Some(s.id.as_str()))
            .peekable();
        if assigned.peek().is_some() {
            return assigned.all(|t| t.status == TaskStatus::Done);
        }
        self.messages
            .iter()
            .any(|m| m.from == s.id && m.body.starts_with("TASK_DONE "))
    }

    /// Helper for TUI to retrieve sessions sorted by creation time.
    pub fn sessions_sorted(&self) -> Vec<&Session> {
        let mut v: Vec<&Session> = self.sessions.values().collect();
        v.sort_by_key(|s| s.created_ms);
        v
    }

    /// Live sessions a daemon restart takes something from: a turn in progress or waiting for
    /// an answer, a conversation that cannot be resumed, or background processes.
    pub fn interrupted_by_restart(&self) -> impl Iterator<Item = &Session> {
        self.live_sessions().filter(|s| {
            !s.sleeps_through_restart()
                || !s.bg_procs.is_empty()
                || self.pending_permissions.values().any(|p| p.session == s.id)
                || self.pending_questions.values().any(|q| q.session == s.id)
        })
    }

    pub fn live_sessions(&self) -> impl Iterator<Item = &Session> {
        self.sessions.values().filter(|s| s.status.is_live())
    }

    /// Calculates cumulative cost and token usage across all sessions.
    pub fn total_cost(&self) -> Cost {
        let mut total = Cost::default();
        for s in self.sessions.values() {
            total.accumulate(s.cost);
        }
        total
    }

    /// Incomplete prerequisite tasks (present in `depends_on` with status other than `done`).
    /// Missing IDs do not count: they will never complete, and counting them would deadlock the task.
    pub fn unfinished_deps(&self, task: &Task) -> Vec<&Task> {
        task.depends_on
            .iter()
            .filter_map(|id| self.tasks.get(id))
            .filter(|t| t.status != TaskStatus::Done)
            .collect()
    }

    /// Resolves session ID by `id` or `label` (prefers exact ID match, then live session with matching label).
    pub fn resolve_session_id(&self, id_or_label: &str) -> Option<SessionId> {
        let needle = id_or_label.trim().trim_start_matches('@');
        if self.sessions.contains_key(needle) {
            return Some(needle.to_string());
        }
        self.sessions
            .values()
            .filter(|s| s.label == needle && s.status.is_live())
            .max_by_key(|s| s.created_ms)
            .or_else(|| {
                self.sessions
                    .values()
                    .filter(|s| s.label == needle)
                    .max_by_key(|s| s.created_ms)
            })
            .map(|s| s.id.clone())
    }

    /// Finds target session for `:resume` by `id`, `label`, or `native_id`; returns `(Session, is_archived)`.
    pub fn resolve_resumable_session(&self, id_or_label: &str) -> Option<(Session, bool)> {
        let needle = id_or_label.trim().trim_start_matches('@');
        if needle.is_empty() {
            return None;
        }
        if let Some(s) = self.sessions.get(needle) {
            return Some((s.clone(), false));
        }
        if let Some(s) = self.archived_sessions.get(needle) {
            return Some((s.clone(), true));
        }
        if let Some(s) = self
            .sessions
            .values()
            .filter(|s| s.label == needle && !s.status.is_live())
            .max_by_key(|s| s.created_ms)
        {
            return Some((s.clone(), false));
        }
        if let Some(s) = self
            .archived_sessions
            .values()
            .filter(|s| s.label == needle)
            .max_by_key(|s| s.created_ms)
        {
            return Some((s.clone(), true));
        }
        if let Some(s) = self
            .sessions
            .values()
            .filter(|s| s.label == needle)
            .max_by_key(|s| s.created_ms)
        {
            return Some((s.clone(), false));
        }
        if let Some(s) = self
            .sessions
            .values()
            .filter(|s| s.native_id.as_deref() == Some(needle))
            .max_by_key(|s| s.created_ms)
        {
            return Some((s.clone(), false));
        }
        if let Some(s) = self
            .archived_sessions
            .values()
            .filter(|s| s.native_id.as_deref() == Some(needle))
            .max_by_key(|s| s.created_ms)
        {
            return Some((s.clone(), true));
        }
        None
    }

    /// Follows `handed_off_to` chain to final successor; stops at current node on cycles or exceeding 16 levels.
    pub fn successor_of(&self, id: &str) -> SessionId {
        let mut cur = id.to_string();
        let mut seen = vec![cur.clone()];
        for _ in 0..16 {
            let Some(next) = self
                .sessions
                .get(&cur)
                .and_then(|s| s.handed_off_to.clone())
            else {
                break;
            };
            if seen.contains(&next) {
                break;
            }
            seen.push(next.clone());
            cur = next;
        }
        cur
    }

    /// Returns the basename (final path segment) of a project root path.
    pub fn project_name_of(root: &str) -> &str {
        let trimmed = root.trim_end_matches('/');
        if trimmed.is_empty() {
            return root;
        }
        trimmed.rsplit('/').next().unwrap_or(trimmed)
    }

    /// Resolves a project query (exact path, unique basename, or unique trailing path suffix)
    /// against known project roots from live, ended, and archived sessions.
    pub fn resolve_project_root(&self, query: &str) -> Result<String, String> {
        let q = query.trim().trim_end_matches('/');
        if q.is_empty() {
            return Err("Project query cannot be empty".to_string());
        }
        let roots: BTreeSet<String> = self
            .sessions
            .values()
            .chain(self.archived_sessions.values())
            .map(|s| s.project_root().to_string())
            .collect();

        if let Some(exact) = roots.iter().find(|r| r.trim_end_matches('/') == q) {
            return Ok(exact.clone());
        }

        let suffix = format!("/{q}");
        let matches: Vec<String> = roots
            .into_iter()
            .filter(|r| {
                let trimmed = r.trim_end_matches('/');
                Self::project_name_of(trimmed) == q || trimmed.ends_with(&suffix)
            })
            .collect();

        match matches.as_slice() {
            [only] => Ok(only.clone()),
            [] => Err(format!("Project not found: '{q}'")),
            many => Err(format!(
                "Ambiguous project '{q}': matches {}",
                many.join(", ")
            )),
        }
    }

    /// Resolves a session within a target project by exact ID (global), same-project label,
    /// or unique live role shorthand (`coordinator` / `reviewer`).
    pub fn resolve_session_in_project(
        &self,
        project_root: &str,
        needle: &str,
    ) -> Result<SessionId, ResolveSessionError> {
        let needle = needle.trim().trim_start_matches('@');
        if needle.is_empty() {
            return Err(ResolveSessionError::Empty);
        }
        if self.sessions.contains_key(needle) {
            return Ok(needle.to_string());
        }
        if let Some(id) = self.resolve_label_in_project(project_root, needle) {
            return Ok(id);
        }
        if let Some(id) = self.resolve_role_in_project(project_root, needle)? {
            return Ok(id);
        }
        Err(ResolveSessionError::NotFound(needle.to_string()))
    }

    fn resolve_label_in_project(&self, project_root: &str, label: &str) -> Option<SessionId> {
        let same_project = |s: &&Session| s.project_root() == project_root && s.label == label;
        self.sessions
            .values()
            .filter(|s| same_project(s) && s.status.is_live())
            .max_by_key(|s| s.created_ms)
            .or_else(|| {
                self.sessions
                    .values()
                    .filter(same_project)
                    .max_by_key(|s| s.created_ms)
            })
            .map(|s| s.id.clone())
    }

    fn resolve_role_in_project(
        &self,
        project_root: &str,
        needle: &str,
    ) -> Result<Option<SessionId>, ResolveSessionError> {
        let role = if needle.eq_ignore_ascii_case("coordinator") {
            Role::Coordinator
        } else if needle.eq_ignore_ascii_case("reviewer") {
            Role::Reviewer
        } else {
            return Ok(None);
        };
        let role_matches: Vec<&Session> = self
            .sessions
            .values()
            .filter(|s| s.project_root() == project_root && s.status.is_live() && s.role == role)
            .collect();
        match role_matches.as_slice() {
            [] => Ok(None),
            [only] => Ok(Some(only.id.clone())),
            many => Err(ResolveSessionError::Ambiguous {
                query: needle.to_string(),
                matches: many
                    .iter()
                    .map(|s| format!("{} ({})", s.label, s.id))
                    .collect(),
            }),
        }
    }

    /// Infers the project root of a message sender from live or archived sessions.
    pub fn infer_sender_project(&self, from: &str) -> Option<&str> {
        self.sessions
            .get(from)
            .or_else(|| self.archived_sessions.get(from))
            .map(Session::project_root)
    }

    /// Hardware-style acceptance filter determining whether `msg` should be delivered to `session`.
    pub fn message_matches_session(&self, msg: &BusMessage, session: &Session) -> bool {
        let msg_proj = msg
            .project_root
            .as_deref()
            .or_else(|| self.infer_sender_project(&msg.from));
        match &msg.to {
            Target::Direct(target) => {
                target == &session.id
                    || (!target.starts_with("ses_")
                        && session.label == *target
                        && msg_proj.is_none_or(|p| p == session.project_root()))
            }
            Target::Broadcast => {
                msg.from != session.id
                    && (msg_proj == Some(session.project_root())
                        || (msg.project_root.is_none() && msg.from == "human"))
            }
            Target::Channel(topic) => {
                msg.from != session.id
                    && msg_proj == Some(session.project_root())
                    && session.channels.contains(topic)
            }
        }
    }

    /// Retrieves messages received by a session after `after_msg_id`.
    pub fn inbox_for(&self, session_id: &str, after_msg_id: Option<&str>) -> Vec<BusMessage> {
        self.inbox_for_filtered(session_id, after_msg_id, None)
    }

    /// Retrieves messages received by a session after `after_msg_id`, optionally filtered by channel.
    pub fn inbox_for_filtered(
        &self,
        session_id: &str,
        after_msg_id: Option<&str>,
        channel: Option<&str>,
    ) -> Vec<BusMessage> {
        let resolved = self
            .resolve_session_id(session_id)
            .unwrap_or_else(|| session_id.to_string());
        let session = self.sessions.get(&resolved);
        let normalized_channel = channel.and_then(normalize_channel);
        let start = after_msg_id
            .and_then(|id| self.messages.iter().position(|m| m.id == id))
            .map(|idx| idx + 1)
            .unwrap_or(0);
        self.messages
            .get(start..)
            .unwrap_or(&[])
            .iter()
            .filter(|m| {
                let matches = match session {
                    Some(sess) => self.message_matches_session(m, sess),
                    None => m.matches_recipient(&resolved, None),
                };
                if !matches {
                    return false;
                }
                match &normalized_channel {
                    Some(ch) => matches!(&m.to, Target::Channel(c) if c == ch),
                    None => true,
                }
            })
            .cloned()
            .collect()
    }

    /// Exports a session (and optionally entire child session tree) into a Markdown report suitable for PR / Issue description.
    ///
    /// Includes metadata, child session hierarchy, associated tasks, transcript, and optional git diff;
    /// entire output is masked with [`redact_secrets`] to prevent leaking keys to external services.
    pub fn export_markdown(
        &self,
        root_id: &str,
        include_tree: bool,
        diff: Option<&str>,
    ) -> Result<String, String> {
        let root = self
            .resolve_session_id(root_id)
            .ok_or_else(|| tr!("找不到 session：{id}", id = root_id))?;
        let root_session = self
            .sessions
            .get(&root)
            .ok_or_else(|| tr!("找不到 session：{id}", id = root))?;

        let mut members: Vec<&Session> = if include_tree {
            let mut v: Vec<&Session> = self
                .tree_sessions(&root)
                .iter()
                .filter_map(|id| self.sessions.get(id))
                .collect();
            v.sort_by_key(|s| (self.session_depth(&s.id), s.created_ms, s.id.clone()));
            v
        } else {
            vec![root_session]
        };
        // Root session always comes first, even if child sessions were created earlier.
        if let Some(pos) = members.iter().position(|s| s.id == root) {
            let root_ref = members.remove(pos);
            members.insert(0, root_ref);
        }

        let member_ids: Vec<&str> = members.iter().map(|s| s.id.as_str()).collect();
        let total_usd: f64 = members.iter().map(|s| s.cost.usd).sum();
        let total_in: u64 = members
            .iter()
            .fold(0u64, |acc, s| acc.saturating_add(s.cost.input_tokens));
        let total_out: u64 = members
            .iter()
            .fold(0u64, |acc, s| acc.saturating_add(s.cost.output_tokens));

        let mut out = String::new();
        out.push_str(&tr!("# 協作報告：{label}\n\n", label = root_session.label));

        out.push_str(&format!("## {}\n\n", tr!("元資料")));
        out.push_str(&format!("| {} | {} |\n", tr!("項目"), tr!("值")));
        out.push_str("| --- | --- |\n");
        let row = |k: String, v: String| format!("| {k} | {v} |\n");
        out.push_str(&row(tr!("標籤"), root_session.label.clone()));
        out.push_str(&row(
            tr!("Agent / Model"),
            format!(
                "{}{}{}",
                root_session.kind.id(),
                root_session
                    .model
                    .as_deref()
                    .map(|m| format!(" / {m}"))
                    .unwrap_or_default(),
                root_session
                    .effort
                    .as_deref()
                    .map(|e| format!(" (effort: {e})"))
                    .unwrap_or_default()
            ),
        ));
        out.push_str(&row(tr!("角色"), root_session.role.id().to_string()));
        out.push_str(&row(
            tr!("分支"),
            root_session.branch.clone().unwrap_or_else(|| "-".into()),
        ));
        out.push_str(&row(
            tr!("狀態"),
            format!(
                "{} {}",
                root_session.glyph(),
                session_status_text(root_session)
            ),
        ));
        out.push_str(&row(
            tr!("總花費"),
            format!(
                "${total_usd:.4} ({} in / {} out tokens)",
                total_in, total_out
            ),
        ));
        out.push('\n');

        if include_tree && members.len() > 1 {
            out.push_str(&format!("## {}\n\n", tr!("子 Session 階層")));
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} |\n",
                tr!("標籤"),
                tr!("角色"),
                tr!("Agent / Model"),
                tr!("狀態"),
                tr!("花費")
            ));
            out.push_str("| --- | --- | --- | --- | --- |\n");
            for s in &members {
                let indent = "  ".repeat(self.session_depth(&s.id));
                out.push_str(&format!(
                    "| {indent}{} | {} | {}{} | {} {} | ${:.4} |\n",
                    s.label,
                    s.role.id(),
                    s.kind.id(),
                    s.model
                        .as_deref()
                        .map(|m| format!(" / {m}"))
                        .unwrap_or_default(),
                    s.glyph(),
                    session_status_text(s),
                    s.cost.usd,
                ));
            }
            out.push('\n');
        }

        let related: Vec<&Task> = self
            .tasks
            .values()
            .filter(|t| {
                t.assignee
                    .as_deref()
                    .is_some_and(|id| member_ids.contains(&id))
                    || t.created_by
                        .as_deref()
                        .is_some_and(|id| member_ids.contains(&id))
            })
            .collect();
        if !related.is_empty() {
            out.push_str(&format!("## {}\n\n", tr!("關聯任務")));
            out.push_str(&format!(
                "| {} | {} | {} | {} |\n",
                tr!("編號"),
                tr!("標題"),
                tr!("狀態"),
                tr!("負責人")
            ));
            out.push_str("| --- | --- | --- | --- |\n");
            for t in related {
                let assignee = t.assignee.as_deref().and_then(|id| self.sessions.get(id));
                out.push_str(&format!(
                    "| {} | {} | {} | {} |\n",
                    t.id,
                    t.title,
                    t.status.id(),
                    assignee.map(|s| s.label.as_str()).unwrap_or("-")
                ));
            }
            out.push('\n');
        }

        out.push_str(&format!("## {}\n\n", tr!("對話與執行紀錄")));
        for s in &members {
            out.push_str(&format!("### {} ({})\n\n", s.label, s.role.id()));
            let lines = self.transcripts.get(&s.id);
            match lines {
                Some(lines) if !lines.is_empty() => {
                    out.push_str("```text\n");
                    // Successful tool results are noise in transcripts; failures (`✗`) and user prompts (`❯`) are retained.
                    for line in lines.iter().filter(|l| !l.starts_with("  ✓")) {
                        out.push_str(line);
                        out.push('\n');
                    }
                    out.push_str("```\n\n");
                }
                _ => {
                    out.push_str(&format!("_{}_\n\n", tr!("(尚無逐字稿)")));
                }
            }
        }

        if let Some(diff) = diff.filter(|d| !d.trim().is_empty()) {
            out.push_str(&format!(
                "## Git Diff\n\n```diff\n{}\n```\n",
                diff.trim_end()
            ));
        }

        Ok(redact_secrets(&out))
    }
}

/// Like [`status_text`], but a session stopped at its limit says so instead of "idle".
fn session_status_text(s: &Session) -> String {
    match s.limit_hit.filter(|_| s.is_stopped_at_limit()) {
        Some(hit) => hit.describe(),
        None => status_text(s.status),
    }
}

/// Human-readable text for `SessionStatus` (for reports).
fn status_text(status: SessionStatus) -> String {
    match status {
        SessionStatus::Starting => tr!("啟動中"),
        SessionStatus::Idle => tr!("閒置"),
        SessionStatus::Busy => tr!("執行中"),
        SessionStatus::WaitingApproval => tr!("等待核准"),
        SessionStatus::Sleeping => tr!("休眠"),
        SessionStatus::Exited => tr!("已結束"),
        SessionStatus::Failed => tr!("失敗"),
    }
}

// ---------------------------------------------------------------------------
// Policy Engine & Secret Protection (M4)
// ---------------------------------------------------------------------------

/// Summarizes tool input (JSON string) into a human-readable one-line summary: prefers command/file_path/pattern fields.
pub fn tool_summary(input: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(input).ok()?;
    let one_line = |s: &str| -> String {
        let t: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if t.chars().count() > 100 {
            format!("{}…", t.chars().take(100).collect::<String>())
        } else {
            t
        }
    };
    match &v {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(one_line(s)),
        serde_json::Value::Object(m) => {
            for k in [
                "command",
                "cmd",
                "file_path",
                "path",
                "pattern",
                "url",
                "query",
                "description",
                "prompt",
            ] {
                if let Some(x) = m.get(k).and_then(|x| x.as_str()) {
                    if !x.trim().is_empty() {
                        return Some(one_line(x));
                    }
                }
            }
            // Shell tool in ACP only provides `cwd` during `tool_call`; dumping the full JSON is noise.
            if m.keys()
                .all(|k| matches!(k.as_str(), "cwd" | "workdir" | "timeout"))
            {
                None
            } else {
                Some(one_line(&v.to_string()))
            }
        }
        _ => None,
    }
}

/// Extracts a prefix-matched token (`ses_...`, `task_...`, `msg_...`) from a daemon reply note,
/// stripping any trailing parenthesized annotations like `ses_abc(quota ...)`.
pub fn extract_prefixed_id<'a>(note: &'a str, prefix: &str) -> Option<&'a str> {
    note.split_whitespace().find_map(|tok| {
        let idx = tok.find(prefix)?;
        let rest = tok.get(idx..)?;
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        let candidate = rest.get(..end)?;
        (candidate.len() > prefix.len()).then_some(candidate)
    })
}

#[cfg(test)]
mod tool_summary_tests {
    use super::tool_summary;

    #[test]
    fn picks_the_descriptive_field() {
        assert_eq!(
            tool_summary(r#"{"command":"cargo fmt","cwd":"/tmp"}"#).as_deref(),
            Some("cargo fmt")
        );
        assert!(
            tool_summary(r#"{"cwd":"/mnt"}"#).is_none(),
            "只有 cwd 的物件沒有資訊量，不該印 JSON"
        );
        assert!(tool_summary(r#"{"workdir":"/mnt","timeout":10}"#).is_none());
        let other = tool_summary(r#"{"mcp":"x","args":["a"]}"#);
        assert!(
            other.as_deref().is_some_and(|s| s.contains("\"mcp\"")),
            "未知欄位仍要能看到原文：{other:?}"
        );
        assert!(tool_summary("not json").is_none());
    }
}

/// A specific quota window (e.g. Claude 5 hours / 7 days).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaWindow {
    /// Display name: `5h`, `7d`, `30d`…
    pub name: String,
    pub used_percent: f32,
    /// Reset timestamp (epoch milliseconds).
    pub resets_at_ms: Option<u64>,
}

/// Current quota status for an agent account (reported by agent itself, not estimated by ertangle).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Quota {
    /// Agent kind ID, e.g. `claude`, `codex`.
    pub agent: String,
    pub windows: Vec<QuotaWindow>,
    /// Quota limit reached / rate limited.
    pub reached: bool,
    /// Agent reported approaching limit warning (e.g. Claude `allowed_warning`), still usable.
    #[serde(default)]
    pub warning: bool,
    pub updated_ms: u64,
}

/// Converts remaining milliseconds into `2h13m` / `45m` / `3d4h`.
pub fn format_remaining(ms: u64) -> String {
    let mins = ms / 60_000;
    match mins {
        0 => "<1m".into(),
        1..=59 => format!("{mins}m"),
        60..=1439 => format!("{}h{:02}m", mins / 60, mins % 60),
        _ => format!("{}d{}h", mins / 1440, (mins % 1440) / 60),
    }
}

/// Whether `model` is a third-party model (`claude-*` / `gpt-*`), which Antigravity meters in
/// its separate `3p-*` quota windows.
pub fn is_third_party_model(model: Option<&str>) -> bool {
    model.is_some_and(|m| {
        let m = m.to_ascii_lowercase();
        m.starts_with("claude-") || m.starts_with("gpt-")
    })
}

/// Name of Claude's weekly window for Fable models, which only turns on such a model report.
pub const FABLE_WEEKLY_WINDOW: &str = "fable-7d";

fn is_fable_model(model: Option<&str>) -> bool {
    model.is_some_and(|m| m.to_ascii_lowercase().contains("fable"))
}

/// The name Claude reports [`FABLE_WEEKLY_WINDOW`] under.
pub const FABLE_WEEKLY_WINDOW_RAW: &str = "seven_day_overage_included";

impl Quota {
    /// Renames windows recorded under an agent's raw name. Event logs written before the
    /// rename, and sessions still running an older adapter, carry the raw one.
    pub fn normalize_window_names(&mut self) {
        if !self
            .windows
            .iter()
            .any(|w| w.name == FABLE_WEEKLY_WINDOW_RAW)
        {
            return;
        }
        let already_named = self.windows.iter().any(|w| w.name == FABLE_WEEKLY_WINDOW);
        self.windows
            .retain(|w| !(already_named && w.name == FABLE_WEEKLY_WINDOW_RAW));
        for w in &mut self.windows {
            if w.name == FABLE_WEEKLY_WINDOW_RAW {
                w.name = FABLE_WEEKLY_WINDOW.to_string();
            }
        }
        self.windows.sort_by(|a, b| a.name.cmp(&b.name));
    }

    /// Carries over the windows of `prev` that this update does not mention and that have not
    /// reset at `now_ms`. An agent may report only the windows its last turn touched (Claude
    /// reports the Fable window on Fable turns only), which must not erase the others.
    pub fn keep_unreported_windows(&mut self, prev: &Quota, now_ms: u64) {
        let kept: Vec<QuotaWindow> = prev
            .windows
            .iter()
            .filter(|w| w.resets_at_ms.is_some_and(|r| r > now_ms))
            .filter(|w| !self.windows.iter().any(|n| n.name == w.name))
            .cloned()
            .collect();
        if kept.is_empty() {
            return;
        }
        self.windows.extend(kept);
        self.windows.sort_by(|a, b| a.name.cmp(&b.name));
    }

    /// Whether this quota meters third-party models separately (Antigravity reporting `3p-*` windows).
    pub fn splits_by_model_family(&self) -> bool {
        self.agent == "antigravity" && self.windows.iter().any(|w| w.name.starts_with("3p-"))
    }

    /// Whether `model` is governed by the `3p-*` windows. Without such windows, every model
    /// is governed by the primary ones.
    pub fn uses_third_party_windows(&self, model: Option<&str>) -> bool {
        self.splits_by_model_family() && is_third_party_model(model)
    }

    fn is_inactive_window(&self, window: &QuotaWindow, model: Option<&str>) -> bool {
        if window.name == FABLE_WEEKLY_WINDOW {
            return !is_fable_model(model);
        }
        self.agent == "antigravity"
            && window.name.starts_with("3p-") != self.uses_third_party_windows(model)
    }

    /// Windows that govern `model` and have not reset yet at `now_ms`.
    pub fn live_windows_for<'a>(
        &'a self,
        model: Option<&'a str>,
        now_ms: u64,
    ) -> impl Iterator<Item = &'a QuotaWindow> {
        self.windows
            .iter()
            .filter(move |w| !self.is_inactive_window(w, model))
            .filter(move |w| w.resets_at_ms.is_none_or(|r| r > now_ms))
    }

    /// One-line summary: `claude 5h 39% (reset 1h20m) 7d 22%`. Windows past reset time show `reset`.
    pub fn summary(&self, now_ms: u64) -> String {
        let parts: Vec<String> = self
            .windows
            .iter()
            .map(|w| match w.resets_at_ms {
                Some(r) if r <= now_ms => tr!("{name} 已重置", name = w.name),
                Some(r) => tr!(
                    "{name} {pct}% (重置 {remaining})",
                    name = w.name,
                    pct = format!("{:.0}", w.used_percent),
                    remaining = format_remaining(r.saturating_sub(now_ms))
                ),
                None => format!("{} {:.0}%", w.name, w.used_percent),
            })
            .collect();
        let reached = if self.is_reached(now_ms) {
            format!(" {}", tr!("✗額度已滿"))
        } else {
            String::new()
        };
        format!("{}{} {}", self.agent, reached, parts.join(" · "))
    }

    /// When a reached quota opens again: the latest reset among the full windows, or, when only
    /// `reached` says so, the earliest reset. `None` when that cannot be told.
    fn reopens_at_ms(&self, model: Option<&str>, now_ms: u64) -> Option<u64> {
        let full: Vec<Option<u64>> = self
            .live_windows_for(model, now_ms)
            .filter(|w| w.used_percent >= 100.0)
            .map(|w| w.resets_at_ms)
            .collect();
        if full.is_empty() {
            return self
                .live_windows_for(model, now_ms)
                .filter_map(|w| w.resets_at_ms)
                .min();
        }
        full.into_iter()
            .try_fold(0, |latest, reset| reset.map(|r| r.max(latest)))
    }

    /// Whether this agent's quota is currently reached/exhausted at `now_ms`.
    ///
    /// If there are no windows (e.g. error-only rate limit without window timestamps),
    /// falls back to `self.reached`. Otherwise, returns `true` if any active live window
    /// has `used_percent >= 100.0`, OR if `self.reached` is `true` and no active window
    /// has reset yet.
    pub fn is_reached(&self, now_ms: u64) -> bool {
        self.is_reached_for(None, now_ms)
    }

    /// Like [`Quota::is_reached`], judged by the windows that govern `model`.
    pub fn is_reached_for(&self, model: Option<&str>, now_ms: u64) -> bool {
        if self.windows.is_empty() {
            return self.reached;
        }
        let any_live_exhausted = self
            .live_windows_for(model, now_ms)
            .any(|w| w.used_percent >= 100.0);
        if any_live_exhausted {
            return true;
        }
        // `reached` is derived from the primary windows, so it says nothing about third-party models.
        if self.reached && !self.uses_third_party_windows(model) {
            let any_reset = self.windows.iter().any(|w| {
                !self.is_inactive_window(w, model) && w.resets_at_ms.is_some_and(|r| r <= now_ms)
            });
            if !any_reset {
                return true;
            }
        }
        false
    }

    /// Tightest window usage (percentage).
    pub fn max_used(&self) -> f32 {
        self.windows
            .iter()
            .filter(|w| !self.is_inactive_window(w, None))
            .map(|w| w.used_percent)
            .fold(0.0, f32::max)
    }

    /// Tightest usage among windows that have not reset yet (percentage).
    pub fn max_used_live(&self, now_ms: u64) -> f32 {
        self.max_used_live_for(None, now_ms)
    }

    /// Like [`Quota::max_used_live`], judged by the windows that govern `model`.
    pub fn max_used_live_for(&self, model: Option<&str>, now_ms: u64) -> f32 {
        self.live_windows_for(model, now_ms)
            .map(|w| w.used_percent)
            .fold(0.0, f32::max)
    }
}

/// Converts window duration (minutes) to display name.
pub fn window_name(mins: u64) -> String {
    match mins {
        300 => "5h".into(),
        10080 => "7d".into(),
        43200 => "30d".into(),
        m if m % 1440 == 0 => format!("{}d", m / 1440),
        m if m % 60 == 0 => format!("{}h", m / 60),
        m => format!("{m}m"),
    }
}

/// Whether error text resembles quota exhaustion / rate limiting (conservative keyword matching across diverse agent messages).
pub fn looks_like_limit(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    (t.contains("limit")
        && (t.contains("hit your")
            || t.contains("usage")
            || t.contains("rate")
            || t.contains("resets")))
        || t.contains("rate_limit")
        || t.contains("rate limit")
        || t.contains("insufficient_quota")
        || t.contains("quota exceeded")
        || t.contains("exceeded your current quota")
        || t.contains("429")
}

/// Attachments sent with a prompt (files or images). Content is read and inlined by the sender (TUI/CLI),
/// so the remote daemon does not need access to the same filesystem.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    /// Display filename.
    pub name: String,
    /// MIME type, e.g. `image/png`, `text/plain`.
    pub mime: String,
    /// Original path (for reference / PTY use only).
    #[serde(default)]
    pub path: Option<String>,
    /// Base64 content of image.
    #[serde(default)]
    pub data: Option<String>,
    /// Content of text file.
    #[serde(default)]
    pub text: Option<String>,
    pub size: u64,
    /// Raw user input text (including `@filename`, for queue preview and `:unqueue` restoration).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_prompt: Option<String>,
}

/// Image attachment size limit (5 MB) and text file embedding limit (256 KB).
pub const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;
pub const MAX_TEXT_BYTES: u64 = 256 * 1024;

/// Guesses image MIME type from file extension; returns `None` if not an image.
pub fn image_mime(path: &std::path::Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// Standard base64 encoding (with padding).
pub fn base64_encode(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let Some(&first) = chunk.first() else {
            continue;
        };
        let n = (u32::from(first) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        if let Some(&ch) = T.get((n >> 18) as usize & 63) {
            out.push(ch as char);
        }
        if let Some(&ch) = T.get((n >> 12) as usize & 63) {
            out.push(ch as char);
        }
        out.push(if chunk.len() > 1 {
            T.get((n >> 6) as usize & 63)
                .copied()
                .map(char::from)
                .unwrap_or('=')
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T.get(n as usize & 63)
                .copied()
                .map(char::from)
                .unwrap_or('=')
        } else {
            '='
        });
    }
    out
}

impl Attachment {
    /// Reads file into an attachment: inlines base64 for images (up to 5 MB); inlines content for UTF-8 text files
    /// (up to 256 KB; carries path only if exceeded); other binary files carry path only.
    pub fn load(path: &std::path::Path) -> Result<Attachment, String> {
        let meta = std::fs::metadata(path)
            .map_err(|e| tr!("無法讀取 {path}：{e}", path = path.display(), e = e))?;
        if !meta.is_file() {
            return Err(tr!("{path} 不是檔案", path = path.display()));
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let mut att = Attachment {
            name,
            mime: "application/octet-stream".into(),
            path: Some(abs.to_string_lossy().to_string()),
            size: meta.len(),
            ..Default::default()
        };
        if let Some(mime) = image_mime(path) {
            if meta.len() > MAX_IMAGE_BYTES {
                return Err(tr!(
                    "圖片 {name} 太大 ({size} KB，上限 {max} KB)",
                    name = att.name,
                    size = meta.len() / 1024,
                    max = MAX_IMAGE_BYTES / 1024
                ));
            }
            let bytes = std::fs::read(path)
                .map_err(|e| tr!("讀取 {name} 失敗：{e}", name = att.name, e = e))?;
            att.mime = mime.into();
            att.data = Some(base64_encode(&bytes));
            return Ok(att);
        }
        if meta.len() <= MAX_TEXT_BYTES {
            let bytes = std::fs::read(path)
                .map_err(|e| tr!("讀取 {name} 失敗：{e}", name = att.name, e = e))?;
            if !bytes.contains(&0) {
                if let Ok(text) = String::from_utf8(bytes) {
                    att.mime = "text/plain".into();
                    att.text = Some(text);
                }
            }
        }
        Ok(att)
    }

    pub fn is_image(&self) -> bool {
        self.mime.starts_with("image/")
    }

    /// One-line summary for transcript: `📎 name (image/png, 12 KB)`.
    pub fn summary(&self) -> String {
        format!(
            "📎 {} ({}, {} KB)",
            self.name,
            self.mime,
            self.size.div_ceil(1024)
        )
    }
}

/// Merges attachments into prompt text: inlines text files in fenced blocks; converts images to a descriptive line
/// when `images_as_text` is true (for agents without image block support).
pub fn compose_text(text: &str, atts: &[Attachment], images_as_text: bool) -> String {
    let mut out = text.to_string();
    for a in atts {
        if a.is_image() {
            if images_as_text {
                out.push_str(&format!(
                    "\n\n[圖片附件：{}{}]",
                    a.name,
                    a.path
                        .as_deref()
                        .map(|p| format!("，路徑 {p}"))
                        .unwrap_or_default()
                ));
            }
        } else if let Some(t) = &a.text {
            out.push_str(&format!(
                "\n\n[檔案：{}]\n```\n{}\n```",
                a.name,
                t.trim_end()
            ));
        } else {
            out.push_str(&format!(
                "\n\n[檔案附件：{}{} (內容未內嵌)]",
                a.name,
                a.path
                    .as_deref()
                    .map(|p| format!("，路徑 {p}"))
                    .unwrap_or_default()
            ));
        }
    }
    out
}

/// Masks common secrets and token patterns in text (protects secrets before writing to event log).
pub fn redact_secrets(input: &str) -> String {
    const PREFIXES: &[&str] = &[
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "ghp_",
        "gho_",
        "ghu_",
        "AKIA",
        "AIza",
        "sk-",
    ];
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let Some(rest) = input.get(i..) else {
            break;
        };
        if let Some(pref) = PREFIXES.iter().find(|&&p| rest.starts_with(p)) {
            let after = &rest[pref.len()..];
            let token_len = after
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
                .count();
            if token_len >= 12 {
                out.push_str(pref);
                out.push_str("<REDACTED>");
                i += pref.len() + token_len;
                continue;
            }
        }
        let Some(ch) = rest.chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn session_is_cache_cold_checks_status_tokens_and_ttl() {
        let mut s = sample_session("s1");
        s.status = SessionStatus::Idle;
        s.context = Some(ContextUsage {
            used: 150_000,
            window: Some(1_000_000),
        });
        s.last_turn_ms = Some(1_000_000);

        // Below TTL (60m = 3_600_000ms).
        assert!(!s.is_cache_cold(1_000_000 + 3_599_999, 3_600_000, 150_000));
        // At TTL.
        assert!(s.is_cache_cold(1_000_000 + 3_600_000, 3_600_000, 150_000));
        // Below min_tokens.
        assert!(!s.is_cache_cold(1_000_000 + 3_600_000, 3_600_000, 150_001));
        // Not idle.
        s.status = SessionStatus::Busy;
        assert!(!s.is_cache_cold(1_000_000 + 3_600_000, 3_600_000, 150_000));
        // Missing last_turn_ms.
        s.status = SessionStatus::Idle;
        s.last_turn_ms = None;
        assert!(!s.is_cache_cold(1_000_000 + 3_600_000, 3_600_000, 150_000));
    }

    #[test]
    fn cold_cache_hint_covers_sleeping_sessions_but_idle_compaction_does_not() {
        let mut s = sample_session("s1");
        s.kind = AgentKind::ClaudeCode;
        s.context = Some(ContextUsage {
            used: CACHE_COLD_MIN_TOKENS,
            window: Some(1_000_000),
        });
        s.last_turn_ms = Some(1_000_000);
        let later = 1_000_000 + CACHE_COLD_TTL_MS;
        for (status, hint) in [
            (SessionStatus::Idle, true),
            (SessionStatus::Sleeping, true),
            (SessionStatus::Busy, false),
            (SessionStatus::Exited, false),
        ] {
            s.status = status;
            assert_eq!(s.is_cache_cold_default(later), hint, "{status:?}");
        }
        s.status = SessionStatus::Sleeping;
        assert!(!s.is_cache_cold_default(later - 1));
        assert!(!s.is_cache_cold(later, CACHE_COLD_TTL_MS, CACHE_COLD_MIN_TOKENS));
    }

    #[test]
    fn is_cache_cold_hint_respects_custom_min_tokens() {
        let mut s = sample_session("s2");
        s.kind = AgentKind::ClaudeCode;
        s.status = SessionStatus::Idle;
        s.context = Some(ContextUsage {
            used: 80_000,
            window: Some(1_000_000),
        });
        s.last_turn_ms = Some(1_000_000);
        let later = 1_000_000 + CACHE_COLD_TTL_MS;
        assert!(!s.is_cache_cold_default(later));
        assert!(s.is_cache_cold_hint(later, 80_000));
        assert!(!s.is_cache_cold_hint(later, 80_001));
    }

    #[test]
    fn cost_cache_hit_percent_handles_zero_and_normal_cases() {
        assert_eq!(Cost::default().cache_hit_percent(), None);
        assert_eq!(
            Cost {
                input_tokens: 1000,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                ..Cost::default()
            }
            .cache_hit_percent(),
            None
        );
        assert_eq!(
            Cost {
                input_tokens: 0,
                cache_read_tokens: 500,
                ..Cost::default()
            }
            .cache_hit_percent(),
            None
        );
        assert_eq!(
            Cost {
                input_tokens: 1000,
                cache_write_tokens: 1000,
                ..Cost::default()
            }
            .cache_hit_percent(),
            Some(0)
        );
        assert_eq!(
            Cost {
                input_tokens: 1000,
                cache_read_tokens: 970,
                cache_write_tokens: 30,
                ..Cost::default()
            }
            .cache_hit_percent(),
            Some(97)
        );
        assert_eq!(
            Cost {
                input_tokens: 100,
                cache_read_tokens: 150,
                ..Cost::default()
            }
            .cache_hit_percent(),
            Some(100)
        );
    }

    #[test]
    fn cost_has_cache_metrics_and_is_cache_hit_low() {
        assert!(!Cost::default().has_cache_metrics());
        assert!(Cost {
            cache_write_tokens: 1,
            ..Cost::default()
        }
        .has_cache_metrics());

        // Below 50k warm-up threshold: never flagged low even at 10% hit rate.
        assert!(!Cost {
            input_tokens: 49_999,
            cache_read_tokens: 4_999,
            ..Cost::default()
        }
        .is_cache_hit_low());

        // At/above 50k with < 70% hit rate: flagged low.
        assert!(Cost {
            input_tokens: 50_000,
            cache_read_tokens: 34_500,
            ..Cost::default()
        }
        .is_cache_hit_low());

        // At/above 50k with >= 70% hit rate: not flagged low.
        assert!(!Cost {
            input_tokens: 50_000,
            cache_read_tokens: 35_000,
            ..Cost::default()
        }
        .is_cache_hit_low());
    }

    #[test]
    fn corrected_tokens_are_summed_and_omitted_when_zero() {
        let old: Cost = serde_json::from_str(r#"{"usd":0.0,"input_tokens":1,"output_tokens":2}"#)
            .expect("old format");
        assert_eq!(old.corrected_tokens, 0);
        assert!(!serde_json::to_string(&old)
            .expect("serialize")
            .contains("corrected_tokens"));
        let mut total = Cost {
            corrected_tokens: 3,
            ..old
        };
        total.accumulate(Cost {
            corrected_tokens: 4,
            ..Cost::default()
        });
        assert_eq!(total.corrected_tokens, 7);
        assert!(!serde_json::to_string(&total)
            .expect("serialize")
            .contains("reported_usd"));
        total.reported_usd = 1.0;
        total.accumulate(Cost {
            reported_usd: 2.0,
            ..Cost::default()
        });
        assert!((total.reported_usd - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn settled_pending_tokens_do_not_raise_the_weighted_total() {
        let mut cost = Cost {
            input_tokens: 1_000_000,
            cache_read_tokens: 950_000,
            pending_tokens: 2_000_000,
            ..Cost::default()
        };
        let before = cost.effective_tokens();
        cost.settle_pending();
        assert_eq!(cost.effective_tokens(), before);
        assert_eq!(cost.cache_hit_percent(), Some(95));
        assert_eq!((cost.input_tokens, cost.pending_tokens), (3_000_000, 0));

        let mut first = Cost {
            pending_tokens: 5_000,
            ..Cost::default()
        };
        first.settle_pending();
        assert_eq!((first.input_tokens, first.cache_read_tokens), (5_000, 0));
    }

    #[test]
    fn pending_tokens_count_at_the_cache_rate_so_far() {
        let mut cost = Cost {
            input_tokens: 1_000,
            cache_read_tokens: 1_000,
            pending_tokens: 5_000,
            ..Cost::default()
        };
        assert_eq!(cost.effective_tokens(), 100 + 500);
        assert_eq!(cost.cache_hit_percent(), Some(100));
        cost.cache_read_tokens = 0;
        assert_eq!(cost.effective_tokens(), 6_000);
        cost.input_tokens = 0;
        assert_eq!(cost.effective_tokens(), 5_000);
        // Figures of earlier versions have no such field.
        let old: Cost =
            serde_json::from_str(r#"{"usd":0.0,"input_tokens":1,"output_tokens":2}"#).unwrap();
        assert_eq!(old.pending_tokens, 0);
    }

    #[test]
    fn cost_effective_tokens_weights_cache_reads_and_avoids_overflow() {
        // Zero cache: equals input + output.
        assert_eq!(
            Cost {
                input_tokens: 100_000,
                output_tokens: 25_000,
                ..Cost::default()
            }
            .effective_tokens(),
            125_000
        );

        // 95% cache hit: 20M input with 19M cache_read, 1M output -> 1M uncached + 1.9M + 1M = 3.9M.
        assert_eq!(
            Cost {
                input_tokens: 20_000_000,
                output_tokens: 1_000_000,
                cache_read_tokens: 19_000_000,
                cache_write_tokens: 0,
                ..Cost::default()
            }
            .effective_tokens(),
            3_900_000
        );

        // Cache write + read: 100k input (70k read, 20k write, 10k uncached), 5k output
        // -> 10k + 20k + 7k + 5k = 42k.
        assert_eq!(
            Cost {
                input_tokens: 100_000,
                output_tokens: 5_000,
                cache_read_tokens: 70_000,
                cache_write_tokens: 20_000,
                ..Cost::default()
            }
            .effective_tokens(),
            42_000
        );

        // Overflow safety with u64::MAX.
        assert_eq!(
            Cost {
                input_tokens: u64::MAX,
                output_tokens: u64::MAX,
                cache_read_tokens: u64::MAX,
                cache_write_tokens: u64::MAX,
                ..Cost::default()
            }
            .effective_tokens(),
            u64::MAX
        );
    }

    #[test]
    fn review_verdict_serde_and_parse_agree() {
        for verdict in [
            ReviewVerdict::Approve,
            ReviewVerdict::RequestChanges,
            ReviewVerdict::Comment,
        ] {
            let json = serde_json::to_string(&verdict).unwrap();
            assert_eq!(json, format!("\"{}\"", verdict.id()));
            assert_eq!(
                serde_json::from_str::<ReviewVerdict>(&json).unwrap(),
                verdict
            );
            assert_eq!(ReviewVerdict::parse(verdict.id()), Some(verdict));
        }
        assert_eq!(ReviewVerdict::parse("reject"), None);
        assert!(serde_json::from_str::<ReviewVerdict>("\"reject\"").is_err());
    }

    #[test]
    fn task_without_review_fields_deserializes_with_defaults() {
        let task: Task = serde_json::from_str(
            r#"{"id":"task_1","title":"t","status":"todo","assignee":null,"updated_ms":1}"#,
        )
        .unwrap();
        assert_eq!(task.review_round, 0);
        assert_eq!(task.review_verdict, None);
        assert!(!task.pending_done_after_review);
        let json = serde_json::to_string(&task).unwrap();
        assert!(!json.contains("review_verdict"));
    }

    fn rec(seq: u64, event: Event) -> Record {
        Record { seq, ts: 0, event }
    }

    fn prompt(text: &str, pending: bool) -> Event {
        Event::UserPrompt {
            session: "s1".into(),
            text: text.into(),
            from: None,
            pending,
            sent_ms: None,
            shell: false,
        }
    }

    fn output(text: &str) -> Event {
        Event::Output {
            session: "s1".into(),
            text: text.into(),
        }
    }

    fn status(status: SessionStatus) -> Event {
        Event::SessionStatus {
            session: "s1".into(),
            status,
        }
    }

    fn delivered(text: &str) -> Event {
        Event::PromptDelivered {
            session: "s1".into(),
            text: text.into(),
            new_turn: false,
        }
    }

    /// A busy session `s1` with one idle-sent prompt in its transcript.
    fn busy_session() -> State {
        let mut st = State::new();
        for (i, ev) in [
            Event::SessionStarted {
                session: crate::tests::sample_session("s1"),
            },
            prompt("first", false),
            status(SessionStatus::Busy),
        ]
        .into_iter()
        .enumerate()
        {
            st.apply(&rec(i as u64 + 1, ev));
        }
        st
    }

    fn transcript(st: &State) -> Vec<String> {
        st.transcripts["s1"].iter().cloned().collect()
    }

    fn pending_texts(st: &State) -> Vec<String> {
        st.pending_prompts
            .get("s1")
            .into_iter()
            .flatten()
            .map(|p| p.text.clone())
            .collect()
    }

    #[test]
    fn idle_prompt_goes_straight_to_the_transcript() {
        let st = busy_session();
        assert_eq!(transcript(&st), ["❯ first"]);
        assert!(st.pending_prompts.is_empty());
    }

    #[test]
    fn busy_prompt_waits_until_the_agent_echoes_it() {
        let mut st = busy_session();
        st.apply(&rec(10, prompt("second", true)));
        st.apply(&rec(11, prompt("third\nmore", true)));
        assert_eq!(transcript(&st), ["❯ first"], "pending prompts stay out");
        assert_eq!(
            st.pending_prompt_lines("s1"),
            ["❯ second", "❯ third", "  more"]
        );
        st.apply(&rec(12, output("tool output")));
        // An echo that matches no pending prompt changes nothing.
        st.apply(&rec(13, delivered("first")));
        assert_eq!(pending_texts(&st), ["second", "third\nmore"]);
        // The agent took `second`: it lands after the output it read it behind.
        st.apply(&rec(14, delivered("second")));
        assert_eq!(transcript(&st), ["❯ first", "tool output", "❯ second"]);
        assert_eq!(pending_texts(&st), ["third\nmore"]);
        // Echoes may wrap the text (attachments, instructions): the first line is enough.
        st.apply(&rec(15, delivered("[context]\nthird\nmore\n<file>")));
        assert_eq!(
            transcript(&st),
            ["❯ first", "tool output", "❯ second", "❯ third", "  more"]
        );
        assert!(st.pending_prompts.is_empty());
    }

    #[test]
    fn a_pending_prompt_matches_its_own_echo_only() {
        let p = |t: &str| PendingPrompt {
            text: t.into(),
            from: None,
            sent_ms: None,
        };
        assert!(p("ok").matches("ok"));
        assert!(p("  ok\n").matches("ok "));
        // Part of a longer line is someone else's prompt.
        assert!(!p("ok").matches("looks ok to me"));
        assert!(!p("ok").matches("[ctx]\nis it ok?"));
        // Wrapped echoes keep the first line as a line of its own.
        assert!(p("fix it\nplease").matches("[context]\nfix it\nplease\n<file>"));
        assert!(p("fix it").matches("prefix\n\nfix it\n\n[檔案：a.txt]"));
        assert!(!p("").matches(""));
    }

    #[test]
    fn a_later_echo_flushes_the_earlier_pending_prompts_in_order() {
        let mut st = busy_session();
        st.apply(&rec(10, prompt("a", true)));
        st.apply(&rec(11, prompt("b", true)));
        st.apply(&rec(12, delivered("b")));
        assert_eq!(transcript(&st), ["❯ first", "❯ a", "❯ b"]);
    }

    #[test]
    fn turn_end_or_stop_flushes_pending_prompts() {
        for end in [
            status(SessionStatus::Idle),
            status(SessionStatus::Failed),
            status(SessionStatus::Sleeping),
            Event::SessionExited {
                session: "s1".into(),
                code: Some(1),
            },
            Event::SessionLimited {
                session: "s1".into(),
                detail: "limit".into(),
                wait: false,
            },
        ] {
            let mut st = busy_session();
            st.apply(&rec(10, prompt("second", true)));
            // Waiting for an approval is still the same turn.
            st.apply(&rec(11, status(SessionStatus::WaitingApproval)));
            assert_eq!(pending_texts(&st), ["second"]);
            st.apply(&rec(12, end.clone()));
            assert_eq!(transcript(&st), ["❯ first", "❯ second"], "{end:?}");
            assert!(st.pending_prompts.is_empty(), "{end:?}");
        }
    }

    #[test]
    fn removed_session_keeps_its_pending_prompt_and_clear_drops_it() {
        let mut st = busy_session();
        st.sessions.get_mut("s1").unwrap().native_id = Some("n1".into());
        st.apply(&rec(10, prompt("second", true)));
        st.apply(&rec(
            11,
            Event::SessionRemoved {
                session: "s1".into(),
            },
        ));
        assert_eq!(transcript(&st), ["❯ first", "❯ second"]);
        assert!(st.pending_prompts.is_empty());

        let mut st = busy_session();
        st.apply(&rec(10, prompt("second", true)));
        st.apply(&rec(
            11,
            Event::SessionCleared {
                session: "s1".into(),
            },
        ));
        assert!(st.pending_prompts.is_empty());
        assert!(!st.transcripts.contains_key("s1"));
    }

    #[test]
    fn a_title_stands_in_only_for_a_generated_label() {
        let mut s = busy_session().sessions.remove("s1").unwrap();
        s.id = "ses_1a2bcdef".into();
        s.role = Role::Worker;
        s.label = default_label(&s.role, &s.id);
        assert_eq!(s.label, "worker/1a2b");
        assert_eq!(s.display_name(), "worker/1a2b");
        assert_eq!(s.name_with_label(), "worker/1a2b");

        s.title = Some("修正登入".into());
        assert_eq!(s.display_name(), "修正登入");
        assert_eq!(s.name_with_label(), "修正登入 (worker/1a2b)");

        s.label = "worker/9f9f→codex".into();
        assert_eq!(s.display_name(), "修正登入", "handed over");

        for explicit in ["reviewer/task_1", "backend", "worker/9f9f", "api→codex"] {
            s.label = explicit.into();
            assert_eq!(s.display_name(), explicit);
        }
    }

    #[test]
    fn a_title_is_set_by_its_event_cleared_with_the_conversation_and_absent_in_old_logs() {
        let mut st = busy_session();
        let old = serde_json::to_string(&st.sessions["s1"]).unwrap();
        assert!(!old.contains("title"), "{old}");
        assert_eq!(serde_json::from_str::<Session>(&old).unwrap().title, None);

        st.apply(&rec(
            1,
            Event::SessionTitle {
                session: "s1".into(),
                title: "修正登入".into(),
            },
        ));
        assert_eq!(st.sessions["s1"].title.as_deref(), Some("修正登入"));
        let label = st.sessions["s1"].label.clone();
        assert_eq!(st.resolve_session_id(&label).as_deref(), Some("s1"));
        assert_eq!(st.resolve_session_id("修正登入"), None, "not an address");

        st.apply(&rec(
            2,
            Event::SessionCleared {
                session: "s1".into(),
            },
        ));
        assert_eq!(st.sessions["s1"].title, None);
    }

    #[test]
    fn pending_prompts_survive_a_snapshot_and_old_logs_read_as_sent() {
        let mut st = busy_session();
        st.apply(&rec(10, prompt("second", true)));
        let snap: State = serde_json::from_str(&serde_json::to_string(&st).unwrap()).unwrap();
        assert_eq!(pending_texts(&snap), ["second"]);
        let mut resumed = snap;
        resumed.apply(&rec(11, delivered("second")));
        assert_eq!(transcript(&resumed), ["❯ first", "❯ second"]);

        // Replaying the same events from scratch gives the same state.
        let mut replay = busy_session();
        replay.apply(&rec(10, prompt("second", true)));
        replay.apply(&rec(11, delivered("second")));
        assert_eq!(transcript(&replay), transcript(&resumed));

        // Lines written before the field existed are not pending; `false` is not written.
        let old: Event =
            serde_json::from_str(r#"{"kind":"user_prompt","session":"s1","text":"hi"}"#).unwrap();
        assert!(matches!(old, Event::UserPrompt { pending: false, .. }));
        let json = serde_json::to_string(&prompt("hi", false)).unwrap();
        assert!(!json.contains("pending"), "{json}");
        let json = serde_json::to_string(&prompt("hi", true)).unwrap();
        assert!(json.contains(r#""pending":true"#), "{json}");
        // A state written before the field existed has no pending prompts.
        let mut v = serde_json::to_value(State::new()).unwrap();
        v.as_object_mut().unwrap().remove("pending_prompts");
        let old_state: State = serde_json::from_value(v).unwrap();
        assert!(old_state.pending_prompts.is_empty());
    }

    pub(crate) fn sample_session(id: &str) -> Session {
        Session {
            title: None,
            remote_parent: None,
            last_turn_ms: None,
            quota_wait: None,
            quota_streak: None,
            prompt_suggestion: None,
            merged_tip: None,
            id: id.to_string(),
            kind: AgentKind::OpenCode,
            label: "worker".into(),
            cwd: "/tmp".into(),
            branch: None,
            role: Role::Worker,
            status: SessionStatus::Starting,
            model: None,
            cost: Cost::default(),
            parent: None,
            created_ms: 1,
            transport: "acp".into(),
            status_note: None,
            repo_root: None,
            context: None,
            native_id: None,
            permission: Default::default(),
            budget_usd: None,
            over_budget: false,
            limit_hit: None,
            token_limit: None,
            token_limit_manual: false,
            handed_off_to: None,
            scratch: false,
            effort: None,
            slash_commands: Vec::new(),
            command_info: Vec::new(),
            active_tools: Vec::new(),
            bg_procs: Vec::new(),
            tool_calls: 0,
            ended_ms: None,
            channels: BTreeSet::new(),
        }
    }

    #[test]
    fn clone_without_transcripts_keeps_everything_but_transcripts() {
        let mut st = State::new();
        st.seq = 42;
        st.log_ok = false;
        st.sessions.insert("s1".into(), sample_session("s1"));
        st.archived_sessions
            .insert("s0".into(), sample_session("s0"));
        let task: Task = serde_json::from_str(
            r#"{"id":"task_1","title":"t","status":"todo","assignee":null,"updated_ms":1}"#,
        )
        .unwrap();
        st.tasks.insert("task_1".into(), task);
        st.queues.insert("s1".into(), vec!["queued".into()]);
        st.inbox_cursors.insert("s1".into(), "msg_1".into());
        st.transcripts.insert(
            "s1".into(),
            VecDeque::from(vec!["line 1".to_string(), "line 2".to_string()]),
        );

        let summary = st.clone_without_transcripts();
        assert!(summary.transcripts.is_empty());
        assert_eq!(st.transcripts.len(), 1, "source must be untouched");

        let mut expected = st.clone();
        expected.transcripts.clear();
        assert_eq!(
            serde_json::to_value(&summary).unwrap(),
            serde_json::to_value(&expected).unwrap()
        );
        assert_eq!(summary.seq, 42);
        assert!(!summary.log_ok);
    }

    #[test]
    fn output_append_continues_last_line() {
        let mut st = State::new();
        let mut seq = 0;
        let mut feed = |ev: Event| {
            seq += 1;
            st.apply(&rec(seq, ev));
        };
        let out = |text: &str| Event::Output {
            session: "s1".into(),
            text: text.into(),
        };
        let app = |text: &str| Event::OutputAppend {
            session: "s1".into(),
            text: text.into(),
        };
        feed(out("| a | b"));
        feed(app(" |\n| c"));
        feed(app(" | d |\n"));
        feed(out("next\n"));
        // Bare newline closes a dangling line without producing an empty one.
        feed(out("tail"));
        feed(app("\n"));
        let lines: Vec<_> = st.transcripts["s1"].iter().cloned().collect();
        assert_eq!(lines, ["| a | b |", "| c | d |", "next", "tail"]);
    }

    #[test]
    fn output_append_on_empty_transcript_starts_a_line() {
        let mut st = State::new();
        st.apply(&rec(
            1,
            Event::OutputAppend {
                session: "s1".into(),
                text: "x\n".into(),
            },
        ));
        let lines: Vec<_> = st.transcripts["s1"].iter().cloned().collect();
        assert_eq!(lines, ["x"]);
    }

    #[test]
    fn fold_tracks_status_and_transcript() {
        let mut st = State::new();
        st.apply(&rec(
            1,
            Event::SessionStarted {
                session: crate::tests::sample_session("s1"),
            },
        ));
        st.apply(&rec(
            2,
            Event::Output {
                session: "s1".into(),
                text: "hello\nworld".into(),
            },
        ));
        st.apply(&rec(
            3,
            Event::SessionStatus {
                session: "s1".into(),
                status: SessionStatus::Busy,
            },
        ));

        assert_eq!(st.seq, 3);
        assert_eq!(st.sessions["s1"].status, SessionStatus::Busy);
        let lines: Vec<_> = st.transcripts["s1"].iter().cloned().collect();
        assert_eq!(lines, vec!["hello".to_string(), "world".to_string()]);
    }

    #[test]
    fn permission_lifecycle() {
        let mut st = State::new();
        st.apply(&rec(
            1,
            Event::SessionStarted {
                session: crate::tests::sample_session("s1"),
            },
        ));
        st.apply(&rec(
            2,
            Event::PermissionRequested {
                request: PermissionRequest {
                    req: "r1".into(),
                    session: "s1".into(),
                    title: "Bash".into(),
                    detail: "rm -rf /".into(),
                    risks: Vec::new(),
                    note: None,
                    once_only: false,
                },
            },
        ));
        assert_eq!(st.sessions["s1"].status, SessionStatus::WaitingApproval);
        assert_eq!(st.pending_permissions.len(), 1);

        st.apply(&rec(
            3,
            Event::PermissionResolved {
                session: "s1".into(),
                req: "r1".into(),
                decision: Decision::Allow,
                reason: None,
            },
        ));
        assert!(st.pending_permissions.is_empty());
        assert_eq!(st.sessions["s1"].status, SessionStatus::Busy);
    }

    #[test]
    fn an_ended_session_takes_its_requests_along() {
        let exited = Event::SessionExited {
            session: "s1".into(),
            code: Some(0),
        };
        // A daemon restart marks the session as failed without an exit.
        let failed = Event::SessionStatus {
            session: "s1".into(),
            status: SessionStatus::Failed,
        };
        for end in [exited, failed] {
            let mut st = State::new();
            for id in ["s1", "s2"] {
                st.apply(&rec(
                    1,
                    Event::SessionStarted {
                        session: crate::tests::sample_session(id),
                    },
                ));
                let request = PermissionRequest {
                    req: format!("r-{id}"),
                    session: id.into(),
                    title: "Bash".into(),
                    detail: "make".into(),
                    risks: Vec::new(),
                    note: None,
                    once_only: false,
                };
                st.apply(&rec(2, Event::PermissionRequested { request }));
            }
            st.apply(&rec(3, end));
            let left: Vec<_> = st.pending_permissions.keys().collect();
            assert_eq!(left, ["r-s2"]);
        }
    }

    #[test]
    fn question_requested_and_resolved() {
        let mut st = State::new();
        st.apply(&rec(
            1,
            Event::SessionStarted {
                session: crate::tests::sample_session("s1"),
            },
        ));
        st.apply(&rec(
            2,
            Event::QuestionRequested {
                question: UserQuestion {
                    id: "q1".into(),
                    session: "s1".into(),
                    header: Some("Database".into()),
                    question: "Which database?".into(),
                    options: vec![
                        QuestionOption::new("PostgreSQL", Some("Recommended")),
                        QuestionOption::new("SQLite", None),
                    ],
                    multi_select: false,
                    custom: true,
                    group: None,
                },
            },
        ));
        assert_eq!(st.sessions["s1"].status, SessionStatus::WaitingApproval);
        assert_eq!(st.pending_questions.len(), 1);
        assert_eq!(st.pending_questions["q1"].options[0].label, "PostgreSQL");

        st.apply(&rec(
            3,
            Event::QuestionResolved {
                session: "s1".into(),
                id: "q1".into(),
                answers: vec!["PostgreSQL".into()],
            },
        ));
        assert!(st.pending_questions.is_empty());
        assert_eq!(st.sessions["s1"].status, SessionStatus::Busy);
    }

    #[test]
    fn waiting_approval_persists_until_all_session_prompts_resolve() {
        let mut st = State::new();
        st.apply(&rec(
            1,
            Event::SessionStarted {
                session: crate::tests::sample_session("s1"),
            },
        ));
        st.apply(&rec(
            2,
            Event::QuestionRequested {
                question: UserQuestion {
                    id: "q1".into(),
                    session: "s1".into(),
                    header: None,
                    question: "Q1?".into(),
                    options: vec![],
                    multi_select: false,
                    custom: true,
                    group: Some("g1".into()),
                },
            },
        ));
        st.apply(&rec(
            3,
            Event::QuestionRequested {
                question: UserQuestion {
                    id: "q2".into(),
                    session: "s1".into(),
                    header: None,
                    question: "Q2?".into(),
                    options: vec![],
                    multi_select: false,
                    custom: true,
                    group: Some("g1".into()),
                },
            },
        ));
        assert_eq!(st.sessions["s1"].status, SessionStatus::WaitingApproval);

        st.apply(&rec(
            4,
            Event::QuestionResolved {
                session: "s1".into(),
                id: "q1".into(),
                answers: vec!["A1".into()],
            },
        ));
        assert_eq!(st.sessions["s1"].status, SessionStatus::WaitingApproval);

        st.apply(&rec(
            5,
            Event::QuestionResolved {
                session: "s1".into(),
                id: "q2".into(),
                answers: vec!["A2".into()],
            },
        ));
        assert_eq!(st.sessions["s1"].status, SessionStatus::Busy);

        // Resolving a late prompt when the session is already Idle/Exited must not clobber status.
        st.apply(&rec(
            6,
            Event::SessionStatus {
                session: "s1".into(),
                status: SessionStatus::Idle,
            },
        ));
        st.apply(&rec(
            7,
            Event::QuestionResolved {
                session: "s1".into(),
                id: "q_late".into(),
                answers: vec![],
            },
        ));
        assert_eq!(st.sessions["s1"].status, SessionStatus::Idle);
    }

    #[test]
    fn session_exit_clears_pending_questions() {
        let mut st = State::new();
        st.apply(&rec(
            1,
            Event::SessionStarted {
                session: crate::tests::sample_session("s1"),
            },
        ));
        st.apply(&rec(
            2,
            Event::QuestionRequested {
                question: UserQuestion {
                    id: "q1".into(),
                    session: "s1".into(),
                    header: None,
                    question: "Pick one".into(),
                    options: Vec::new(),
                    multi_select: false,
                    custom: true,
                    group: None,
                },
            },
        ));
        assert_eq!(st.pending_questions.len(), 1);

        st.apply(&rec(
            3,
            Event::SessionExited {
                session: "s1".into(),
                code: Some(0),
            },
        ));
        assert!(st.pending_questions.is_empty());
    }

    #[test]
    fn session_cleared_resets_context_but_keeps_identity() {
        let mut st = State::new();
        let mut s = sample_session("s1");
        s.native_id = Some("nat".into());
        s.cost = Cost {
            usd: 1.5,
            input_tokens: 10,
            output_tokens: 20,
            ..Cost::default()
        };
        s.context = Some(ContextUsage {
            used: 5,
            window: None,
        });
        s.status_note = Some("note".into());
        s.tool_calls = 7;
        let label = s.label.clone();
        st.apply(&rec(1, Event::SessionStarted { session: s }));
        st.transcripts
            .entry("s1".into())
            .or_default()
            .push_back("❯ hi".into());
        st.apply(&rec(
            2,
            Event::SessionCleared {
                session: "s1".into(),
            },
        ));
        let s = &st.sessions["s1"];
        assert_eq!(s.native_id, None);
        assert_eq!(s.cost, Cost::default());
        assert_eq!(s.context, None);
        assert_eq!(s.status_note, None);
        assert_eq!(s.tool_calls, 0);
        assert_eq!(s.label, label, "label 應保留");
        assert!(!st.transcripts.contains_key("s1"));
        // After clearing, a new native id reported by the agent will be applied.
        st.apply(&rec(
            3,
            Event::SessionNativeId {
                session: "s1".into(),
                native_id: "fresh".into(),
            },
        ));
        assert_eq!(st.sessions["s1"].native_id.as_deref(), Some("fresh"));
    }

    #[test]
    fn agent_kind_roundtrip() {
        for k in AgentKind::builtins() {
            assert_eq!(AgentKind::parse(k.id()).as_ref(), Some(&k));
        }
        assert_eq!(
            AgentKind::parse("open_code").as_ref(),
            Some(&AgentKind::OpenCode)
        );
        assert_eq!(
            AgentKind::parse("gh-copilot").as_ref(),
            Some(&AgentKind::Copilot)
        );
        assert_eq!(
            AgentKind::parse("github-copilot").as_ref(),
            Some(&AgentKind::Copilot)
        );
        assert_eq!(AgentKind::OpenCode.acp_command().unwrap().0, "opencode");
        assert_eq!(
            AgentKind::Copilot.acp_command(),
            Some(("copilot", vec!["--acp"]))
        );
        assert_eq!(AgentKind::Copilot.pty_command(), ("copilot", vec![]));
        assert!(AgentKind::Codex.acp_command().is_none());

        for alias in [
            "\"copilot\"",
            "\"gh-copilot\"",
            "\"github-copilot\"",
            "\"Copilot\"",
        ] {
            let parsed: AgentKind = serde_json::from_str(alias).expect("copilot alias serde");
            assert_eq!(parsed, AgentKind::Copilot);
        }
        assert_eq!(
            serde_json::to_string(&AgentKind::Copilot).expect("serialize copilot"),
            "\"copilot\""
        );
    }

    #[test]
    fn resolve_session_by_label_and_filter_inbox() {
        let mut st = State::new();
        let mut s1 = sample_session("ses_1");
        s1.label = "worker/impl".into();
        let mut s2 = sample_session("ses_2");
        s2.label = "worker/test".into();
        st.apply(&rec(1, Event::SessionStarted { session: s1 }));
        st.apply(&rec(2, Event::SessionStarted { session: s2 }));

        assert_eq!(
            st.resolve_session_id("worker/impl"),
            Some("ses_1".to_string())
        );
        assert_eq!(
            st.resolve_session_id("@worker/test"),
            Some("ses_2".to_string())
        );

        st.apply(&rec(
            3,
            Event::BusMessage {
                message: BusMessage {
                    id: "m1".into(),
                    from: "ses_2".into(),
                    to: Target::Direct("worker/impl".into()),
                    kind: MsgKind::Question,
                    body: "API shape?".into(),
                    reply_to: None,
                    ts: 10,
                    project_root: None,
                },
            },
        ));
        st.apply(&rec(
            4,
            Event::BusMessage {
                message: BusMessage {
                    id: "m2".into(),
                    from: "ses_1".into(),
                    to: Target::Broadcast,
                    kind: MsgKind::Chat,
                    body: "ready".into(),
                    reply_to: None,
                    ts: 11,
                    project_root: None,
                },
            },
        ));

        let inbox1 = st.inbox_for("ses_1", None);
        assert_eq!(inbox1.len(), 1);
        assert_eq!(inbox1[0].id, "m1");

        let inbox1_after = st.inbox_for("ses_1", Some("m1"));
        assert!(inbox1_after.is_empty());

        let inbox2 = st.inbox_for("ses_2", None);
        assert_eq!(inbox2.len(), 1);
        assert_eq!(inbox2[0].id, "m2");
    }

    #[test]
    fn secrets_are_redacted() {
        let raw = "key is sk-1234567890abcdefghij and ghp_abcdefghijklmnopqrst1234";
        let scrubbed = redact_secrets(raw);
        assert!(scrubbed.contains("sk-<REDACTED>"));
        assert!(scrubbed.contains("ghp_<REDACTED>"));
        assert!(!scrubbed.contains("1234567890abcdefghij"));
    }

    #[test]
    fn redact_secrets_tricky_input() {
        assert_eq!(redact_secrets(""), "");
        assert_eq!(redact_secrets("sk-short"), "sk-short");
        assert_eq!(
            redact_secrets("金鑰 sk-1234567890abcdefghij 結束"),
            "金鑰 sk-<REDACTED> 結束"
        );
        assert_eq!(
            redact_secrets("🦀 ghp_1234567890abcdefghij 🦀"),
            "🦀 ghp_<REDACTED> 🦀"
        );
        assert_eq!(redact_secrets("sk-"), "sk-");
        assert_eq!(redact_secrets("ghp_12345678901"), "ghp_12345678901");
        assert_eq!(redact_secrets("ghp_123456789012"), "ghp_<REDACTED>");
        assert_eq!(redact_secrets("xoxb-123456789012"), "xoxb-<REDACTED>");
        assert_eq!(
            redact_secrets("github_pat_123456789012"),
            "github_pat_<REDACTED>"
        );
        assert_eq!(redact_secrets("gho_123456789012"), "gho_<REDACTED>");
        assert_eq!(redact_secrets("ghu_123456789012"), "ghu_<REDACTED>");
        assert_eq!(redact_secrets("glpat-123456789012"), "glpat-<REDACTED>");
        assert_eq!(redact_secrets("xoxp-123456789012"), "xoxp-<REDACTED>");
        assert_eq!(redact_secrets("AIza123456789012"), "AIza<REDACTED>");
        assert_eq!(redact_secrets("AIzashort"), "AIzashort");
    }

    #[test]
    fn session_model_event_updates_state() {
        let mut st = State::new();
        st.apply(&Record {
            seq: 1,
            ts: 0,
            event: Event::SessionStarted {
                session: crate::tests::sample_session("s1"),
            },
        });
        st.apply(&Record {
            seq: 2,
            ts: 0,
            event: Event::SessionModel {
                session: "s1".into(),
                model: "opus".into(),
            },
        });
        assert_eq!(st.sessions["s1"].model.as_deref(), Some("opus"));
    }

    #[test]
    fn native_id_event_updates_state_and_old_json_parses_without_it() {
        let mut st = State::new();
        st.apply(&rec(
            1,
            Event::SessionStarted {
                session: sample_session("s1"),
            },
        ));
        assert_eq!(st.sessions["s1"].native_id, None);
        st.apply(&rec(
            2,
            Event::SessionNativeId {
                session: "s1".into(),
                native_id: "abc".into(),
            },
        ));
        assert_eq!(st.sessions["s1"].native_id.as_deref(), Some("abc"));
        // After resumption the agent changed its ID: latest takes precedence.
        st.apply(&rec(
            3,
            Event::SessionNativeId {
                session: "s1".into(),
                native_id: "def".into(),
            },
        ));
        assert_eq!(st.sessions["s1"].native_id.as_deref(), Some("def"));

        // Sessions in older logs do not have the native_id field.
        let mut v = serde_json::to_value(sample_session("old")).unwrap();
        v.as_object_mut().unwrap().remove("native_id");
        let s: Session = serde_json::from_value(v).unwrap();
        assert_eq!(s.native_id, None);
    }

    #[test]
    fn log_health_event_updates_state_and_defaults_to_true() {
        let mut st = State::new();
        assert!(st.log_ok);
        st.apply(&rec(1, Event::LogHealth { ok: false }));
        assert!(!st.log_ok);
        st.apply(&rec(2, Event::LogHealth { ok: true }));
        assert!(st.log_ok);
    }

    #[test]
    fn old_session_json_without_permission_parses() {
        let mut v = serde_json::to_value(sample_session("s1")).unwrap();
        v.as_object_mut().unwrap().remove("permission");
        let s: Session = serde_json::from_value(v).unwrap();
        assert_eq!(s.permission, PermissionPolicy::Auto);
    }

    #[test]
    fn tool_calls_render_readable_summary_and_results() {
        let mut st = State::new();
        st.apply(&rec(
            1,
            Event::SessionStarted {
                session: crate::tests::sample_session("s1"),
            },
        ));
        st.apply(&rec(
            2,
            Event::ToolCall {
                session: "s1".into(),
                name: "Bash".into(),
                input: r#"{"command":"git status\n  -s","description":"x"}"#.into(),
                ok: None,
                output: None,
            },
        ));
        st.apply(&rec(
            3,
            Event::ToolCall {
                session: "s1".into(),
                name: String::new(),
                input: String::new(),
                ok: Some(false),
                output: Some("fatal: not a repo\nmore".into()),
            },
        ));
        let t: Vec<_> = st.transcripts["s1"].iter().cloned().collect();
        assert_eq!(t[0], "▸ Bash: git status -s");
        assert_eq!(t[1], "  ✗ fatal: not a repo …(+1 行)");
    }

    #[test]
    fn prompts_from_others_are_marked_with_source() {
        let mut st = State::new();
        st.apply(&rec(
            1,
            Event::UserPrompt {
                session: "w".into(),
                text: "do it".into(),
                from: Some("ghost".into()),
                pending: false,
                sent_ms: None,
                shell: false,
            },
        ));
        st.apply(&rec(
            2,
            Event::UserPrompt {
                session: "w".into(),
                text: "提醒\n第二行".into(),
                from: Some(PROMPT_FROM_ERTANGLE.into()),
                pending: false,
                sent_ms: None,
                shell: false,
            },
        ));
        st.apply(&rec(
            3,
            Event::UserPrompt {
                session: "w".into(),
                text: "mine".into(),
                from: None,
                pending: false,
                sent_ms: None,
                shell: false,
            },
        ));
        let t: Vec<&str> = st.transcripts["w"].iter().map(String::as_str).collect();
        assert_eq!(
            t,
            ["» [ghost] do it", "» [ertangle] 提醒", "  第二行", "❯ mine"]
        );
        assert_eq!(parse_prompt_line(t[0]), Some((Some("ghost"), "do it")));
        assert_eq!(parse_prompt_line(t[3]), Some((None, "mine")));
        assert_eq!(parse_prompt_line("» quote"), None);
        assert_eq!(parse_prompt_line("plain"), None);
        assert_eq!(parse_prompt_line("⌘ /context"), Some((None, "/context")));
        // Older events do not have `from`: treat as user.
        let old: Event =
            serde_json::from_str(r#"{"kind":"user_prompt","session":"w","text":"x"}"#).unwrap();
        assert!(matches!(old, Event::UserPrompt { from: None, .. }));
    }

    #[test]
    fn record_wire_format_is_flat() {
        // Web version (applyRecord in `web/index.html`) relies on top-level event fields; nesting would break all real-time updates.
        let r = Record {
            seq: 7,
            ts: 1,
            event: Event::Output {
                session: "s1".into(),
                text: "hi".into(),
            },
        };
        let v: serde_json::Value = serde_json::to_value(&r).unwrap();
        assert_eq!(v["seq"], 7);
        assert_eq!(v["kind"], "output");
        assert_eq!(v["session"], "s1");
        assert!(v.get("event").is_none());
    }

    #[test]
    fn tool_calls_count_only_start_events() {
        let mut st = State::new();
        st.apply(&rec(
            1,
            Event::SessionStarted {
                session: sample_session("s1"),
            },
        ));
        let call = |ok: Option<bool>, name: &str| Event::ToolCall {
            session: "s1".into(),
            name: name.into(),
            input: String::new(),
            ok,
            output: None,
        };
        st.apply(&rec(2, call(None, "Bash")));
        st.apply(&rec(3, call(Some(true), "Bash")));
        st.apply(&rec(4, call(None, "Read")));
        // Start events without a name do not count.
        st.apply(&rec(5, call(None, "")));
        assert_eq!(st.sessions["s1"].tool_calls, 2);
    }

    #[test]
    fn subagent_tool_names_accept_title_verbs() {
        assert!(is_subagent_tool("Run invoke_subagent"));
        assert!(is_subagent_tool("  RUN Task "));
        assert!(is_subagent_tool("Calling spawn_agent"));
        assert!(!is_subagent_tool("Run read_file"));
        assert!(!is_subagent_tool("Run "));
        assert!(!is_subagent_tool("Run invoke_subagent now"));
    }

    fn tool_call(seq: u64, name: &str, ok: Option<bool>) -> Record {
        rec(
            seq,
            Event::ToolCall {
                session: "s1".into(),
                name: name.into(),
                input: String::new(),
                ok,
                output: None,
            },
        )
    }

    fn launched_subagent_state() -> State {
        let mut st = State::new();
        st.apply(&rec(
            1,
            Event::SessionStarted {
                session: sample_session("s1"),
            },
        ));
        st.apply(&tool_call(2, "Run invoke_subagent", None));
        st.apply(&tool_call(3, "Run invoke_subagent", Some(true)));
        st
    }

    fn running(st: &State) -> Vec<(&str, bool)> {
        st.sessions["s1"]
            .active_tools
            .iter()
            .map(|t| (t.name.as_str(), t.launched))
            .collect()
    }

    #[test]
    fn launched_subagent_survives_later_tool_results() {
        let mut st = launched_subagent_state();
        assert_eq!(running(&st), [("Run invoke_subagent", true)]);
        st.apply(&tool_call(4, "Run invoke_subagent", Some(true)));
        st.apply(&tool_call(5, "Bash", None));
        st.apply(&tool_call(6, "renamed result", Some(true)));
        st.apply(&tool_call(7, "", Some(false)));
        assert_eq!(running(&st), [("Run invoke_subagent", true)]);
    }

    #[test]
    fn second_launch_result_marks_the_pending_call() {
        let mut st = launched_subagent_state();
        st.apply(&tool_call(4, "Run invoke_subagent", None));
        st.apply(&tool_call(5, "Run invoke_subagent", Some(true)));
        assert_eq!(
            running(&st),
            [("Run invoke_subagent", true), ("Run invoke_subagent", true)]
        );
    }

    #[test]
    fn failed_subagent_call_removes_row() {
        let mut st = launched_subagent_state();
        st.apply(&tool_call(4, "Task", None));
        st.apply(&tool_call(5, "Task", Some(false)));
        assert_eq!(running(&st), [("Run invoke_subagent", true)]);
        st.apply(&tool_call(6, "Run invoke_subagent", Some(false)));
        assert!(running(&st).is_empty());
    }

    #[test]
    fn launched_subagent_cleared_on_turn_end_and_new_prompt() {
        for event in [
            Event::SessionStatus {
                session: "s1".into(),
                status: SessionStatus::Idle,
            },
            Event::SessionLimited {
                session: "s1".into(),
                detail: "quota".into(),
                wait: false,
            },
            Event::UserPrompt {
                session: "s1".into(),
                text: "next".into(),
                from: None,
                pending: false,
                sent_ms: None,
                shell: false,
            },
        ] {
            let mut st = launched_subagent_state();
            st.apply(&rec(4, event));
            assert!(running(&st).is_empty());
        }
    }

    #[test]
    fn active_tool_without_launched_field_deserializes() {
        let tool: ActiveTool = serde_json::from_str(
            r#"{"name":"Task","summary":"","started_ms":1,"is_subagent":true}"#,
        )
        .expect("舊格式應可讀取");
        assert!(!tool.launched);
    }

    #[test]
    fn active_tools_and_bg_procs_lifecycle() {
        assert!(is_subagent_tool("Task"));
        assert!(is_subagent_tool("Agent"));
        assert!(is_subagent_tool("invoke_subagent"));
        assert!(is_subagent_tool("spawn_agent"));
        assert!(!is_subagent_tool("Bash"));

        let mut st = State::new();
        st.apply(&rec(
            1,
            Event::SessionStarted {
                session: sample_session("s1"),
            },
        ));

        // Tool starts executing
        st.apply(&rec(
            2,
            Event::ToolCall {
                session: "s1".into(),
                name: "Bash".into(),
                input: r#"{"command":"cargo test"}"#.into(),
                ok: None,
                output: None,
            },
        ));
        assert_eq!(st.sessions["s1"].active_tools.len(), 1);
        assert_eq!(st.sessions["s1"].active_tools[0].name, "Bash");
        assert!(!st.sessions["s1"].active_tools[0].is_subagent);

        // Native subagent starts executing
        st.apply(&rec(
            3,
            Event::ToolCall {
                session: "s1".into(),
                name: "Task".into(),
                input: r#"{"prompt":"review"}"#.into(),
                ok: None,
                output: None,
            },
        ));
        assert_eq!(st.sessions["s1"].active_tools.len(), 2);
        assert!(st.sessions["s1"].active_tools[1].is_subagent);

        // First tool completes
        st.apply(&rec(
            4,
            Event::ToolCall {
                session: "s1".into(),
                name: "Bash".into(),
                input: String::new(),
                ok: Some(true),
                output: Some("ok".into()),
            },
        ));
        assert_eq!(st.sessions["s1"].active_tools.len(), 1);
        assert_eq!(st.sessions["s1"].active_tools[0].name, "Task");

        // Turn ends and transitions to Idle, clearing remaining active_tools
        st.apply(&rec(
            5,
            Event::SessionStatus {
                session: "s1".into(),
                status: SessionStatus::Idle,
            },
        ));
        assert!(st.sessions["s1"].active_tools.is_empty());

        // SessionExited while a tool is still running must also clear active_tools.
        st.apply(&rec(
            10,
            Event::ToolCall {
                session: "s1".into(),
                name: "deploy.sh".into(),
                input: String::new(),
                ok: None,
                output: None,
            },
        ));
        assert_eq!(st.sessions["s1"].active_tools.len(), 1);
        st.apply(&rec(
            11,
            Event::SessionExited {
                session: "s1".into(),
                code: Some(2),
            },
        ));
        assert!(st.sessions["s1"].active_tools.is_empty());
        assert_eq!(st.sessions["s1"].status, SessionStatus::Exited);

        // Background process event updates
        st.apply(&rec(
            6,
            Event::SessionBgProcs {
                session: "s1".into(),
                procs: vec![BgProc {
                    pid: 1234,
                    name: "node".into(),
                    cmdline: "node server.js".into(),
                    elapsed_secs: 15,
                }],
            },
        ));
        assert_eq!(st.sessions["s1"].bg_procs.len(), 1);
        assert_eq!(st.sessions["s1"].bg_procs[0].pid, 1234);

        // Ending (Failed) stops the scan, so the old list must not stay behind.
        st.apply(&rec(
            7,
            Event::SessionStatus {
                session: "s1".into(),
                status: SessionStatus::Failed,
            },
        ));
        assert!(st.sessions["s1"].bg_procs.is_empty());
    }

    #[test]
    fn export_markdown_includes_tree_tasks_cost_diff_and_redacts_secrets() {
        let mut st = State::new();
        let mut root = sample_session("root");
        root.label = "coord/main".into();
        root.role = Role::Coordinator;
        root.branch = Some("ertangle/main".into());
        root.status = SessionStatus::Exited;
        root.cost = Cost {
            usd: 1.25,
            input_tokens: 1000,
            output_tokens: 200,
            ..Cost::default()
        };
        st.apply(&rec(1, Event::SessionStarted { session: root }));

        for (id, label, usd) in [("c1", "worker/impl", 0.5), ("c2", "reviewer/code", 0.25)] {
            let mut child = sample_session(id);
            child.label = label.into();
            child.parent = Some("root".into());
            child.role = if id == "c2" {
                Role::Reviewer
            } else {
                Role::Worker
            };
            child.status = SessionStatus::Exited;
            child.cost = Cost {
                usd,
                input_tokens: 100,
                output_tokens: 20,
                ..Cost::default()
            };
            st.apply(&rec(2, Event::SessionStarted { session: child }));
        }
        st.apply(&rec(
            3,
            Event::TaskChanged {
                task: Task {
                    id: "task_1".into(),
                    title: "完成匯出功能".into(),
                    detail: String::new(),
                    status: TaskStatus::Done,
                    assignee: Some("c1".into()),
                    created_by: Some("root".into()),
                    depends_on: vec![],
                    project_root: None,
                    contract: None,
                    review_round: 0,
                    review_verdict: None,
                    pending_done_after_review: false,
                    amendments: Vec::new(),
                    spawn: None,
                    updated_ms: 0,
                },
            },
        ));
        st.apply(&rec(
            4,
            Event::UserPrompt {
                session: "root".into(),
                text: "API key: sk-1234567890abcdefghijklmnop".into(),
                from: None,
                pending: false,
                sent_ms: None,
                shell: false,
            },
        ));
        st.apply(&rec(
            5,
            Event::Output {
                session: "c1".into(),
                text: "done".into(),
            },
        ));

        let md = st
            .export_markdown("coord/main", true, Some("diff --git a/x b/x\n+new"))
            .unwrap();
        assert!(md.starts_with("# 協作報告：coord/main"));
        assert!(md.contains("子 Session 階層"), "{md}");
        assert!(
            md.contains("worker/impl") && md.contains("reviewer/code"),
            "{md}"
        );
        assert!(md.contains("$2.0000"), "{md}"); // 1.25 + 0.5 + 0.25
        assert!(md.contains("1200 in / 240 out"), "{md}");
        assert!(md.contains("task_1") && md.contains("完成匯出功能"), "{md}");
        assert!(md.contains("```diff") && md.contains("+new"), "{md}");
        assert!(md.contains("sk-<REDACTED>"), "{md}");
        assert!(!md.contains("sk-1234567890abcdefghijklmnop"), "{md}");

        // Without subtree, contains only root session tasks and costs.
        let md_flat = st.export_markdown("root", false, None).unwrap();
        assert!(!md_flat.contains("子 Session 階層"), "{md_flat}");
        assert!(!md_flat.contains("### worker/impl"), "{md_flat}");
        assert!(md_flat.contains("$1.2500"), "{md_flat}");

        assert!(st.export_markdown("nope", true, None).is_err());
    }
}

#[cfg(test)]
mod attachment_tests {
    use super::*;

    #[test]
    fn limit_detection_matches_real_messages_but_not_normal_errors() {
        assert!(looks_like_limit(
            "You've hit your 5-hour limit · resets 4:30am (Asia/Taipei)"
        ));
        assert!(looks_like_limit("Error: 429 Too Many Requests"));
        assert!(looks_like_limit("exceeded your current quota"));
        assert!(!looks_like_limit("File not found: limits.rs"));
        assert!(!looks_like_limit("compile error"));
    }

    #[test]
    fn quota_summary_and_reset_handling() {
        let q = Quota {
            agent: "claude".into(),
            windows: vec![
                QuotaWindow {
                    name: "5h".into(),
                    used_percent: 39.0,
                    resets_at_ms: Some(10_000_000 + 80 * 60_000),
                },
                QuotaWindow {
                    name: "7d".into(),
                    used_percent: 22.0,
                    resets_at_ms: Some(1),
                },
            ],
            reached: false,
            warning: false,
            updated_ms: 0,
        };
        let s = q.summary(10_000_000);
        assert!(s.contains("5h 39% (重置 1h20m)"), "{s}");
        assert!(s.contains("7d 已重置"));
        assert_eq!(window_name(300), "5h");
        assert_eq!(window_name(43200), "30d");
        assert_eq!(format_remaining(30_000), "<1m");
        assert_eq!(format_remaining(90 * 60_000), "1h30m");
        assert_eq!(format_remaining(50 * 3_600_000), "2d2h");
    }

    #[test]
    fn fable_window_survives_other_turns_and_governs_fable_models_only() {
        let w = |name: &str, used_percent, resets| QuotaWindow {
            name: name.into(),
            used_percent,
            resets_at_ms: Some(resets),
        };
        let quota = |windows| Quota {
            agent: "claude".into(),
            windows,
            reached: false,
            warning: false,
            updated_ms: 0,
        };
        let fable_turn = quota(vec![
            w("5h", 10.0, 500),
            w("7d", 20.0, 900),
            w(FABLE_WEEKLY_WINDOW, 100.0, 900),
        ]);
        let mut other_turn = quota(vec![w("5h", 12.0, 500), w("7d", 21.0, 900)]);
        other_turn.keep_unreported_windows(&fable_turn, 100);
        let names: Vec<&str> = other_turn.windows.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["5h", "7d", FABLE_WEEKLY_WINDOW]);
        assert_eq!(other_turn.windows[0].used_percent, 12.0);

        assert!(other_turn.is_reached_for(Some("claude-fable-5-2"), 100));
        assert!(!other_turn.is_reached_for(Some("claude-sonnet-5-5"), 100));
        assert!(!other_turn.is_reached_for(None, 100));
        assert_eq!(other_turn.max_used(), 21.0);
        assert_eq!(other_turn.max_used_live_for(Some("fable"), 100), 100.0);

        // A window logged under Claude's raw name is shown under the readable one.
        let mut old_log = quota(vec![
            w(FABLE_WEEKLY_WINDOW_RAW, 4.0, 900),
            w("5h", 1.0, 500),
        ]);
        old_log.normalize_window_names();
        let names: Vec<&str> = old_log.windows.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["5h", FABLE_WEEKLY_WINDOW]);

        // Once the window has reset, a turn that does not report it lets it go.
        let mut later = quota(vec![w("5h", 1.0, 2000)]);
        later.keep_unreported_windows(&other_turn, 900);
        assert_eq!(later.windows.len(), 1);
    }

    #[test]
    fn quota_maxima_exclude_inactive_and_reset_windows() {
        let q = Quota {
            agent: "antigravity".into(),
            windows: vec![
                QuotaWindow {
                    name: "3p-7d".into(),
                    used_percent: 90.33,
                    resets_at_ms: Some(300),
                },
                QuotaWindow {
                    name: "7d".into(),
                    used_percent: 61.0,
                    resets_at_ms: Some(300),
                },
                QuotaWindow {
                    name: "5h".into(),
                    used_percent: 99.0,
                    resets_at_ms: Some(100),
                },
            ],
            reached: false,
            warning: false,
            updated_ms: 0,
        };

        assert_eq!(q.max_used(), 99.0);
        assert_eq!(q.max_used_live(200), 61.0);
        assert_eq!(q.max_used_live(300), 0.0);
        assert!(q.summary(0).contains("3p-7d 90%"));
    }

    #[test]
    fn quota_is_reached_clears_after_exhausted_window_resets() {
        let mut q = Quota {
            agent: "claude".into(),
            windows: vec![
                QuotaWindow {
                    name: "5h".into(),
                    used_percent: 100.0,
                    resets_at_ms: Some(100),
                },
                QuotaWindow {
                    name: "7d".into(),
                    used_percent: 51.0,
                    resets_at_ms: Some(500),
                },
            ],
            reached: true,
            warning: false,
            updated_ms: 0,
        };

        // Before 5h reset: still reached, summary contains the quota-reached marker.
        assert!(q.is_reached(50));
        let sum_before = q.summary(50);
        assert!(sum_before.contains("✗額度已滿"), "{sum_before}");

        // After 5h reset: is_reached is false, summary no longer contains the quota-reached marker.
        assert!(!q.is_reached(150));
        let sum_after = q.summary(150);
        assert!(!sum_after.contains("✗額度已滿"), "{sum_after}");
        assert!(sum_after.contains("5h 已重置"), "{sum_after}");

        // If another active live window is >= 100%: still reached.
        q.windows[1].used_percent = 100.0;
        assert!(q.is_reached(150));
        assert!(q.summary(150).contains("✗額度已滿"));

        // If windows is empty: falls back to self.reached.
        let empty_reached = Quota {
            agent: "claude".into(),
            windows: vec![],
            reached: true,
            warning: false,
            updated_ms: 0,
        };
        assert!(empty_reached.is_reached(150));

        let empty_not_reached = Quota {
            agent: "claude".into(),
            windows: vec![],
            reached: false,
            warning: false,
            updated_ms: 0,
        };
        assert!(!empty_not_reached.is_reached(150));
    }

    #[test]
    fn antigravity_window_set_follows_model_family() {
        let w = |name: &str, used_percent| QuotaWindow {
            name: name.into(),
            used_percent,
            resets_at_ms: Some(300),
        };
        let mut q = Quota {
            agent: "antigravity".into(),
            windows: vec![w("7d", 100.0), w("3p-7d", 10.0)],
            reached: true,
            warning: false,
            updated_ms: 0,
        };
        let claude = Some("claude-sonnet-5-5-high");

        assert!(q.is_reached_for(None, 0));
        assert!(q.is_reached_for(Some("gemini-3-pro"), 0));
        assert!(!q.is_reached_for(claude, 0));
        assert!(!q.is_reached_for(Some("gpt-oss-120b"), 0));
        assert_eq!(q.max_used_live_for(claude, 0), 10.0);

        q.windows = vec![w("7d", 10.0), w("3p-7d", 100.0)];
        q.reached = false;
        assert!(q.is_reached_for(claude, 0));
        assert!(!q.is_reached_for(None, 0));
        assert!(!q.is_reached_for(claude, 300));

        // No `3p-*` windows reported: every model is judged by the primary ones.
        q.windows = vec![w("7d", 100.0)];
        assert!(q.is_reached_for(claude, 0));
    }

    #[test]
    fn third_party_windows_remain_active_for_other_agents() {
        let q = Quota {
            agent: "claude".into(),
            windows: vec![QuotaWindow {
                name: "3p-7d".into(),
                used_percent: 90.0,
                resets_at_ms: None,
            }],
            reached: false,
            warning: false,
            updated_ms: 0,
        };
        assert_eq!(q.max_used(), 90.0);
        assert_eq!(q.max_used_live(0), 90.0);
    }

    #[test]
    fn context_usage_formats_and_keeps_last_used_when_only_window_arrives() {
        assert_eq!(human_tokens(950), "950");
        assert_eq!(human_tokens(36_267), "36k");
        assert_eq!(human_tokens(1_000_000), "1M");
        assert_eq!(human_tokens(1_500_000), "1.5M");
        let c = ContextUsage {
            used: 36_000,
            window: Some(1_000_000),
        };
        assert_eq!(c.short(), "36k/1M 4%");
        assert_eq!(
            ContextUsage {
                used: 5_000,
                window: None
            }
            .short(),
            "5k"
        );
        let mut st = State::new();
        st.apply(&Record {
            seq: 1,
            ts: 0,
            event: Event::SessionStarted {
                session: crate::tests::sample_session("s1"),
            },
        });
        st.apply(&Record {
            seq: 2,
            ts: 0,
            event: Event::SessionContext {
                session: "s1".into(),
                used: 36_000,
                window: None,
            },
        });
        st.apply(&Record {
            seq: 3,
            ts: 0,
            event: Event::SessionContext {
                session: "s1".into(),
                used: 0,
                window: Some(200_000),
            },
        });
        let c = st.sessions["s1"].context.unwrap();
        assert_eq!((c.used, c.window), (36_000, Some(200_000)));
        // Reuses window when only usage updates later
        st.apply(&Record {
            seq: 4,
            ts: 0,
            event: Event::SessionContext {
                session: "s1".into(),
                used: 50_000,
                window: None,
            },
        });
        assert_eq!(st.sessions["s1"].context.unwrap().window, Some(200_000));
    }

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn compose_text_embeds_files_and_notes_images() {
        let f = Attachment {
            name: "a.rs".into(),
            mime: "text/plain".into(),
            text: Some("fn main() {}\n".into()),
            ..Default::default()
        };
        let img = Attachment {
            name: "p.png".into(),
            mime: "image/png".into(),
            path: Some("/tmp/p.png".into()),
            data: Some("AAAA".into()),
            ..Default::default()
        };
        let t = compose_text("看", &[f.clone(), img.clone()], true);
        assert!(t.contains("```\nfn main() {}\n```") && t.contains("圖片附件：p.png"));
        let t2 = compose_text("看", &[f, img], false);
        assert!(!t2.contains("圖片附件"));
    }

    #[test]
    fn old_session_json_without_budget_fields_parses() {
        let mut val = serde_json::to_value(crate::tests::sample_session("s1")).unwrap();
        let obj = val.as_object_mut().unwrap();
        obj.remove("budget_usd");
        obj.remove("over_budget");
        let parsed: Session = serde_json::from_value(val).unwrap();
        assert_eq!(parsed.budget_usd, None);
        assert!(!parsed.over_budget);
    }

    #[test]
    fn old_session_json_without_handed_off_to_parses() {
        let mut val = serde_json::to_value(crate::tests::sample_session("s1")).unwrap();
        val.as_object_mut().unwrap().remove("handed_off_to");
        let parsed: Session = serde_json::from_value(val).unwrap();
        assert_eq!(parsed.handed_off_to, None);
    }

    fn handoff(st: &mut State, seq: u64, from: &str, to: &str) {
        st.apply(&Record {
            seq,
            ts: 0,
            event: Event::SessionHandedOff {
                from: from.into(),
                to: to.into(),
            },
        });
    }

    #[test]
    fn successor_follows_chain_and_survives_cycles() {
        let mut st = State::new();
        for (i, id) in ["a", "b", "c"].into_iter().enumerate() {
            st.apply(&Record {
                seq: i as u64,
                ts: 0,
                event: Event::SessionStarted {
                    session: crate::tests::sample_session(id),
                },
            });
        }
        assert_eq!(st.successor_of("a"), "a");
        handoff(&mut st, 10, "a", "b");
        assert_eq!(st.successor_of("a"), "b");
        handoff(&mut st, 11, "b", "c");
        assert_eq!(st.successor_of("a"), "c");
        assert_eq!(st.successor_of("unknown"), "unknown");
        // Cycle: c -> a, terminates on the last new node in the cycle without infinite looping.
        handoff(&mut st, 12, "c", "a");
        assert_eq!(st.successor_of("a"), "c");
        // Handoff to itself.
        handoff(&mut st, 13, "a", "a");
        assert_eq!(st.successor_of("a"), "a");
    }

    #[test]
    fn parse_tokens_accepts_units_and_rejects_the_rest() {
        assert_eq!(parse_tokens("30M"), Some(30_000_000));
        assert_eq!(parse_tokens(" 1.5m "), Some(1_500_000));
        assert_eq!(parse_tokens("500k"), Some(500_000));
        assert_eq!(parse_tokens("12,000_000"), Some(12_000_000));
        assert_eq!(parse_tokens("0"), Some(0));
        for bad in ["", "M", "-5M", "abc", "1.5", "-1"] {
            assert_eq!(parse_tokens(bad), None, "{bad}");
        }
    }

    #[test]
    fn older_over_budget_events_read_as_a_cost_limit() {
        let ev: Event = serde_json::from_str(
            r#"{"kind":"session_over_budget","session":"s1","spent":5.0,"limit":4.0}"#,
        )
        .unwrap();
        assert!(matches!(
            ev,
            Event::SessionOverBudget {
                limit_kind: LimitKind::Usd,
                interrupted: false,
                ..
            }
        ));
    }

    #[test]
    fn session_budget_formatting_and_state_events() {
        let mut s = crate::tests::sample_session("s1");
        s.cost.usd = 1.2;
        assert_eq!(s.format_budget(), None);
        s.budget_usd = Some(5.0);
        assert_eq!(s.format_budget().as_deref(), Some("$1.20/$5"));
        s.budget_usd = Some(2.5);
        assert_eq!(s.format_budget().as_deref(), Some("$1.20/$2.50"));

        let mut st = State::new();
        st.apply(&Record {
            seq: 1,
            ts: 0,
            event: Event::SessionStarted { session: s },
        });
        st.apply(&Record {
            seq: 2,
            ts: 0,
            event: Event::SessionOverBudget {
                session: "s1".into(),
                spent: 2.5,
                limit: 2.5,
                limit_kind: LimitKind::Usd,
                interrupted: false,
            },
        });
        assert!(st.sessions["s1"].over_budget);

        st.apply(&Record {
            seq: 3,
            ts: 0,
            event: Event::SessionBudget {
                session: "s1".into(),
                budget_usd: Some(10.0),
            },
        });
        assert!(!st.sessions["s1"].over_budget);
        assert_eq!(st.sessions["s1"].budget_usd, Some(10.0));
    }

    #[test]
    fn removed_resumable_session_is_archived_and_resolvable() {
        let mut st = State::new();
        let mut s = crate::tests::sample_session("ses_arch");
        s.label = "worker/arch".into();
        s.native_id = Some("nat-arch-1".into());
        st.apply(&Record {
            seq: 1,
            ts: 100,
            event: Event::SessionStarted { session: s },
        });
        st.apply(&Record {
            seq: 2,
            ts: 101,
            event: Event::UserPrompt {
                session: "ses_arch".into(),
                text: "請幫我檢查這份報表".into(),
                from: None,
                pending: false,
                sent_ms: None,
                shell: false,
            },
        });
        st.apply(&Record {
            seq: 3,
            ts: 102,
            event: Event::SessionRemoved {
                session: "ses_arch".into(),
            },
        });
        assert!(!st.sessions.contains_key("ses_arch"));
        let arch = st
            .archived_sessions
            .get("ses_arch")
            .expect("具備 native_id 的已移除 session 應被封存");
        assert_eq!(arch.status, SessionStatus::Exited);
        assert_eq!(arch.status_note.as_deref(), Some("請幫我檢查這份報表"));
        assert!(
            st.transcripts.contains_key("ses_arch"),
            "封存的 session 應保留逐字稿"
        );

        for query in ["ses_arch", "worker/arch", "nat-arch-1"] {
            let (found, is_arch) = st
                .resolve_resumable_session(query)
                .unwrap_or_else(|| panic!("應能以 {query} 解析封存的 session"));
            assert!(is_arch);
            assert_eq!(found.id, "ses_arch");
        }

        // Upon relaunch (resumption), it should be removed from archived_sessions and return to sessions.
        st.apply(&Record {
            seq: 4,
            ts: 103,
            event: Event::SessionStarted {
                session: arch.clone(),
            },
        });
        assert!(!st.archived_sessions.contains_key("ses_arch"));
        assert!(st.sessions.contains_key("ses_arch"));
    }

    #[test]
    fn task_without_amendments_deserializes_and_omits_the_field() {
        let old = r#"{"id":"task_1","title":"t","status":"todo","assignee":null,"updated_ms":1}"#;
        let task: Task = serde_json::from_str(old).unwrap();
        assert!(task.amendments.is_empty() && task.open_amendments().is_empty());
        let json = serde_json::to_string(&task).unwrap();
        assert!(!json.contains("amendments"), "{json}");
    }

    #[test]
    fn open_amendments_excludes_acknowledged() {
        let mut task: Task = serde_json::from_str(
            r#"{"id":"t","title":"t","status":"todo","assignee":null,"updated_ms":1}"#,
        )
        .unwrap();
        for (id, acked) in [("A1", Some(5)), ("A2", None)] {
            task.amendments.push(Amendment {
                id: id.into(),
                text: "x".into(),
                author: None,
                created_ms: 1,
                acked_ms: acked,
            });
        }
        let open: Vec<&str> = task
            .open_amendments()
            .iter()
            .map(|a| a.id.as_str())
            .collect();
        assert_eq!(open, ["A2"]);
    }

    #[test]
    fn cost_deserializes_old_state_without_cache_fields() {
        let old_json = r#"{"usd":1.25,"input_tokens":1000,"output_tokens":200}"#;
        let cost: Cost = serde_json::from_str(old_json).unwrap();
        assert!((cost.usd - 1.25).abs() < 1e-9);
        assert_eq!(cost.input_tokens, 1000);
        assert_eq!(cost.output_tokens, 200);
        assert_eq!(cost.cache_write_tokens, 0);
        assert_eq!(cost.cache_read_tokens, 0);
    }

    #[test]
    fn total_cost_sums_cache_write_and_read_tokens() {
        let mut st = State::new();
        let mut s1 = crate::tests::sample_session("s1");
        s1.cost = Cost {
            usd: 1.5,
            input_tokens: 1000,
            output_tokens: 100,
            cache_write_tokens: 300,
            cache_read_tokens: 600,
            pending_tokens: 0,
            ..Default::default()
        };
        let mut s2 = crate::tests::sample_session("s2");
        s2.cost = Cost {
            usd: 0.5,
            input_tokens: 500,
            output_tokens: 50,
            cache_write_tokens: 100,
            cache_read_tokens: 250,
            pending_tokens: 0,
            ..Default::default()
        };
        st.apply(&Record {
            seq: 1,
            ts: 0,
            event: Event::SessionStarted { session: s1 },
        });
        st.apply(&Record {
            seq: 2,
            ts: 0,
            event: Event::SessionStarted { session: s2 },
        });

        let total = st.total_cost();
        assert!((total.usd - 2.0).abs() < 1e-9);
        assert_eq!(total.input_tokens, 1500);
        assert_eq!(total.output_tokens, 150);
        assert_eq!(total.cache_write_tokens, 400);
        assert_eq!(total.cache_read_tokens, 850);
    }
}

#[cfg(test)]
mod inbox_cursor_tests {
    use super::*;

    #[test]
    fn inbox_read_event_sets_cursor_and_roundtrips() {
        let mut st = State::new();
        st.apply(&Record {
            seq: 1,
            ts: 0,
            event: Event::InboxRead {
                session: "s1".into(),
                msg: "m9".into(),
            },
        });
        assert_eq!(st.inbox_cursors.get("s1").map(String::as_str), Some("m9"));
        let back: State = serde_json::from_str(&serde_json::to_string(&st).unwrap()).unwrap();
        assert_eq!(back.inbox_cursors, st.inbox_cursors);
    }
}

#[cfg(test)]
mod archive_retention_tests {
    use super::*;

    const DAY: u64 = 86_400_000;

    fn archived(id: &str, ended_ms: Option<u64>, created_ms: u64) -> Session {
        let mut s = crate::tests::sample_session(id);
        s.created_ms = created_ms;
        s.ended_ms = ended_ms;
        s
    }

    fn rec(seq: u64, ts: u64, event: Event) -> Record {
        Record { seq, ts, event }
    }

    #[test]
    fn ended_ms_is_set_once_on_exit_and_cleared_when_live_again() {
        let mut st = State::new();
        st.apply(&rec(
            1,
            10,
            Event::SessionStarted {
                session: crate::tests::sample_session("a"),
            },
        ));
        st.apply(&rec(
            2,
            100,
            Event::SessionExited {
                session: "a".into(),
                code: Some(0),
            },
        ));
        assert_eq!(st.sessions["a"].ended_ms, Some(100));
        st.apply(&rec(
            3,
            200,
            Event::SessionStatus {
                session: "a".into(),
                status: SessionStatus::Failed,
            },
        ));
        assert_eq!(st.sessions["a"].ended_ms, Some(100), "first end time wins");
        st.apply(&rec(
            4,
            300,
            Event::SessionStatus {
                session: "a".into(),
                status: SessionStatus::Idle,
            },
        ));
        assert_eq!(st.sessions["a"].ended_ms, None);
    }

    #[test]
    fn retention_drops_entries_older_than_max_days_by_ended_time() {
        let mut st = State::new();
        let now = 100 * DAY;
        // Created long ago but ended recently: kept. Ended 31 days ago: dropped.
        st.archived_sessions
            .insert("fresh".into(), archived("fresh", Some(now - DAY), 0));
        st.archived_sessions
            .insert("old".into(), archived("old", Some(now - 31 * DAY), 0));
        // Old logs without ended time fall back to creation time.
        st.archived_sessions
            .insert("legacy".into(), archived("legacy", None, now - 40 * DAY));
        let mut dropped = st.archived_to_prune(now, 100, 30);
        dropped.sort();
        assert_eq!(dropped, vec!["legacy".to_string(), "old".to_string()]);
    }

    #[test]
    fn retention_keeps_newest_entries_within_count_limit() {
        let mut st = State::new();
        let now = 10 * DAY;
        for (i, id) in ["a", "b", "c"].into_iter().enumerate() {
            st.archived_sessions
                .insert(id.into(), archived(id, Some(now - 3 + i as u64), 0));
        }
        assert_eq!(st.archived_to_prune(now, 2, 30), vec!["a".to_string()]);
        assert!(st.archived_to_prune(now, 3, 30).is_empty());
    }

    #[test]
    fn archive_pruned_event_removes_entries_and_transcripts() {
        let mut st = State::new();
        st.archived_sessions
            .insert("x".into(), archived("x", Some(1), 0));
        st.transcripts
            .insert("x".into(), VecDeque::from(["l".to_string()]));
        st.apply(&rec(
            1,
            2,
            Event::ArchivePruned {
                sessions: vec!["x".into()],
            },
        ));
        assert!(st.archived_sessions.is_empty());
        assert!(!st.transcripts.contains_key("x"));
    }

    #[test]
    fn version_with_hash_starts_with_pkg_version() {
        assert!(VERSION_WITH_HASH.starts_with(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn task_deserializes_legacy_without_project_root_and_task_deleted_removes_it() {
        let legacy_json = r#"{
            "id": "task_legacy",
            "title": "legacy task",
            "status": "todo",
            "assignee": null,
            "updated_ms": 42
        }"#;
        let task: Task = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(task.id, "task_legacy");
        assert_eq!(task.project_root, None);
        assert_eq!(task.contract, None);

        let mut st = State::new();
        st.apply(&rec(1, 10, Event::TaskChanged { task }));
        assert!(st.tasks.contains_key("task_legacy"));

        st.apply(&rec(
            2,
            20,
            Event::TaskDeleted {
                id: "task_legacy".into(),
            },
        ));
        assert!(!st.tasks.contains_key("task_legacy"));
    }

    #[test]
    fn state_deserializes_without_auth_statuses_and_applies_auth_updated() {
        let mut legacy_state = State::new();
        legacy_state.seq = 5;
        let mut val = serde_json::to_value(&legacy_state).unwrap();
        val.as_object_mut().unwrap().remove("auth_statuses");
        let mut st: State = serde_json::from_value(val).unwrap();
        assert!(st.auth_statuses.is_empty());

        let auth = AuthStatus {
            agent: "codex".into(),
            state: AuthState::Expired,
            detail: Some("token expired".into()),
            checked_ms: 12345,
        };
        st.apply(&rec(6, 12345, Event::AuthUpdated { auth: auth.clone() }));
        assert_eq!(st.seq, 6);
        assert_eq!(st.auth_statuses.get("codex"), Some(&auth));
    }

    #[test]
    fn state_deserializes_legacy_without_checkpoints_and_replays_checkpoint_updated() {
        let mut legacy_val = serde_json::to_value(State::new()).unwrap();
        legacy_val.as_object_mut().unwrap().remove("checkpoints");
        let mut st: State = serde_json::from_value(legacy_val).unwrap();
        assert!(st.checkpoints.is_empty());

        let cp = SessionCheckpoint {
            verified_facts: vec!["cargo test passes".into()],
            ruled_out: vec!["not a network issue".into()],
            next_step: Some("implement handler".into()),
            last_check: Some(CheckSnapshot {
                cmd: "check".into(),
                passed: true,
                summary: "ok".into(),
                ts: 100,
            }),
            updated_ms: 100,
        };
        st.apply(&rec(
            1,
            100,
            Event::CheckpointUpdated {
                session: "s1".into(),
                checkpoint: cp.clone(),
            },
        ));
        assert_eq!(st.checkpoints.get("s1"), Some(&cp));

        st.apply(&rec(
            2,
            200,
            Event::CheckpointUpdated {
                session: "s1".into(),
                checkpoint: SessionCheckpoint::default(),
            },
        ));
        assert!(!st.checkpoints.contains_key("s1"));
    }

    #[test]
    fn trim_stale_ended_transcripts_trims_only_stale_ended_sessions() {
        let mut st = State::new();
        let now = 100_000_000u64;
        let ttl = 86_400_000u64;

        let mut stale_ended = crate::tests::sample_session("s_stale");
        stale_ended.role = Role::Coordinator;
        stale_ended.status = SessionStatus::Exited;
        stale_ended.created_ms = now - ttl - 1_000;
        stale_ended.ended_ms = Some(now - ttl);
        st.sessions.insert("s_stale".into(), stale_ended);

        let mut recent_ended = crate::tests::sample_session("s_recent");
        recent_ended.role = Role::Coordinator;
        recent_ended.status = SessionStatus::Exited;
        recent_ended.created_ms = now - 10_000;
        recent_ended.ended_ms = Some(now - 5_000);
        st.sessions.insert("s_recent".into(), recent_ended);

        let mut live = crate::tests::sample_session("s_live");
        live.role = Role::Coordinator;
        live.status = SessionStatus::Idle;
        live.created_ms = now - ttl - 10_000;
        st.sessions.insert("s_live".into(), live);

        let lines: VecDeque<String> = (0..(ARCHIVED_TRANSCRIPT_CAP + 50))
            .map(|i| format!("line-{i}"))
            .collect();
        st.transcripts.insert("s_stale".into(), lines.clone());
        st.transcripts.insert("s_recent".into(), lines.clone());
        st.transcripts.insert("s_live".into(), lines);

        let trimmed = st.trim_stale_ended_transcripts(now, ttl);
        assert_eq!(trimmed, 1);
        assert_eq!(
            st.transcripts.get("s_stale").map(|b| b.len()),
            Some(ARCHIVED_TRANSCRIPT_CAP)
        );
        assert_eq!(
            st.transcripts
                .get("s_stale")
                .and_then(|b| b.front())
                .map(String::as_str),
            Some("line-50")
        );
        assert_eq!(
            st.transcripts.get("s_recent").map(|b| b.len()),
            Some(ARCHIVED_TRANSCRIPT_CAP + 50)
        );
        assert_eq!(
            st.transcripts.get("s_live").map(|b| b.len()),
            Some(ARCHIVED_TRANSCRIPT_CAP + 50)
        );
    }
}

#[cfg(test)]
mod scoped_bus_tests {
    use super::*;

    fn mk_sess(
        id: &str,
        label: &str,
        role: Role,
        proj: &str,
        status: SessionStatus,
        created_ms: u64,
    ) -> Session {
        let mut s = crate::tests::sample_session(id);
        s.label = label.to_string();
        s.role = role;
        s.cwd = proj.to_string();
        s.repo_root = Some(proj.to_string());
        s.status = status;
        s.created_ms = created_ms;
        s
    }

    fn mk_msg(id: &str, from: &str, to: Target, project_root: Option<&str>) -> BusMessage {
        BusMessage {
            id: id.to_string(),
            from: from.to_string(),
            to,
            kind: MsgKind::Chat,
            body: "hello".to_string(),
            reply_to: None,
            ts: 1,
            project_root: project_root.map(str::to_string),
        }
    }

    #[test]
    fn normalize_channel_trims_and_strips_hash() {
        assert_eq!(normalize_channel("build"), Some("build".into()));
        assert_eq!(normalize_channel(" #build "), Some("build".into()));
        assert_eq!(normalize_channel("##ops "), Some("ops".into()));
        assert_eq!(normalize_channel("   "), None);
        assert_eq!(normalize_channel(" # "), None);
    }

    #[test]
    fn target_parse_scoped_handles_all_forms() {
        assert_eq!(
            Target::parse_scoped("*:*"),
            (Some("*".into()), Target::Broadcast)
        );
        assert_eq!(
            Target::parse_scoped("channel:build"),
            (None, Target::Channel("build".into()))
        );
        assert_eq!(
            Target::parse_scoped("proj-a:*"),
            (Some("proj-a".into()), Target::Broadcast)
        );
        assert_eq!(
            Target::parse_scoped("proj-a:#ci"),
            (Some("proj-a".into()), Target::Channel("ci".into()))
        );
        assert_eq!(
            Target::parse_scoped("proj-a:coordinator"),
            (Some("proj-a".into()), Target::Direct("coordinator".into()))
        );
        assert_eq!(
            Target::parse_scoped("proj-a:@worker/impl"),
            (Some("proj-a".into()), Target::Direct("worker/impl".into()))
        );
        assert_eq!(Target::parse_scoped("*"), (None, Target::Broadcast));
        assert_eq!(
            Target::parse_scoped("#ci"),
            (None, Target::Channel("ci".into()))
        );
        assert_eq!(
            Target::parse_scoped("@worker/impl"),
            (None, Target::Direct("worker/impl".into()))
        );
        assert_eq!(
            Target::parse_scoped("ses_123"),
            (None, Target::Direct("ses_123".into()))
        );
        // Empty project or empty target falls back to unscoped Target::parse.
        assert_eq!(
            Target::parse_scoped(":foo"),
            (None, Target::Direct(":foo".into()))
        );
        assert_eq!(
            Target::parse_scoped("proj:"),
            (None, Target::Direct("proj:".into()))
        );
    }

    #[test]
    fn project_name_of_extracts_basename() {
        assert_eq!(
            State::project_name_of("/home/user/dev/ertangle"),
            "ertangle"
        );
        assert_eq!(
            State::project_name_of("/home/user/dev/ertangle/"),
            "ertangle"
        );
        assert_eq!(State::project_name_of("ertangle"), "ertangle");
        assert_eq!(State::project_name_of("/"), "/");
    }

    #[test]
    fn resolve_project_root_exact_suffix_ambiguous_and_missing() {
        let mut st = State::new();
        st.sessions.insert(
            "s1".into(),
            mk_sess(
                "s1",
                "c1",
                Role::Coordinator,
                "/work/alpha/api",
                SessionStatus::Idle,
                1,
            ),
        );
        st.sessions.insert(
            "s2".into(),
            mk_sess(
                "s2",
                "c2",
                Role::Coordinator,
                "/work/beta/api",
                SessionStatus::Idle,
                2,
            ),
        );
        st.archived_sessions.insert(
            "s3".into(),
            mk_sess(
                "s3",
                "c3",
                Role::Coordinator,
                "/work/gamma/web",
                SessionStatus::Exited,
                3,
            ),
        );

        assert_eq!(
            st.resolve_project_root("/work/alpha/api"),
            Ok("/work/alpha/api".into())
        );
        assert_eq!(st.resolve_project_root("web"), Ok("/work/gamma/web".into()));
        assert_eq!(
            st.resolve_project_root("alpha/api"),
            Ok("/work/alpha/api".into())
        );
        let amb = st.resolve_project_root("api").unwrap_err();
        assert!(
            amb.contains("/work/alpha/api") && amb.contains("/work/beta/api"),
            "{amb}"
        );

        let miss = st.resolve_project_root("nonexistent").unwrap_err();
        assert!(miss.contains("nonexistent"), "{miss}");
    }

    #[test]
    fn resolve_session_in_project_id_label_and_role_shorthand() {
        let mut st = State::new();
        st.sessions.insert(
            "ses_a_coord".into(),
            mk_sess(
                "ses_a_coord",
                "coord/a",
                Role::Coordinator,
                "/proj/a",
                SessionStatus::Idle,
                10,
            ),
        );
        st.sessions.insert(
            "ses_a_w_old".into(),
            mk_sess(
                "ses_a_w_old",
                "worker/impl",
                Role::Worker,
                "/proj/a",
                SessionStatus::Exited,
                5,
            ),
        );
        st.sessions.insert(
            "ses_a_w_live".into(),
            mk_sess(
                "ses_a_w_live",
                "worker/impl",
                Role::Worker,
                "/proj/a",
                SessionStatus::Idle,
                20,
            ),
        );
        st.sessions.insert(
            "ses_b_w".into(),
            mk_sess(
                "ses_b_w",
                "worker/impl",
                Role::Worker,
                "/proj/b",
                SessionStatus::Idle,
                99,
            ),
        );
        st.sessions.insert(
            "ses_b_c1".into(),
            mk_sess(
                "ses_b_c1",
                "coord/b1",
                Role::Coordinator,
                "/proj/b",
                SessionStatus::Idle,
                10,
            ),
        );
        st.sessions.insert(
            "ses_b_c2".into(),
            mk_sess(
                "ses_b_c2",
                "coord/b2",
                Role::Coordinator,
                "/proj/b",
                SessionStatus::Busy,
                11,
            ),
        );

        // Exact ID works globally across projects.
        assert_eq!(
            st.resolve_session_in_project("/proj/a", "ses_b_w"),
            Ok("ses_b_w".into())
        );
        // Same-project label wins over newer session in another project.
        assert_eq!(
            st.resolve_session_in_project("/proj/a", "@worker/impl"),
            Ok("ses_a_w_live".into())
        );
        // Role shorthand unique in /proj/a.
        assert_eq!(
            st.resolve_session_in_project("/proj/a", "coordinator"),
            Ok("ses_a_coord".into())
        );
        // Role shorthand ambiguous in /proj/b.
        let amb = st
            .resolve_session_in_project("/proj/b", "coordinator")
            .unwrap_err();
        assert!(
            matches!(
                amb,
                ResolveSessionError::Ambiguous {
                    ref query,
                    ref matches,
                } if query == "coordinator"
                    && matches.iter().any(|m| m.contains("ses_b_c1"))
                    && matches.iter().any(|m| m.contains("ses_b_c2"))
            ),
            "{amb}"
        );
        let amb_msg = amb.to_string();
        assert!(
            amb_msg.contains("ses_b_c1") && amb_msg.contains("ses_b_c2"),
            "{amb_msg}"
        );
        // Missing in /proj/a.
        assert_eq!(
            st.resolve_session_in_project("/proj/a", "reviewer"),
            Err(ResolveSessionError::NotFound("reviewer".into()))
        );
        // Empty after trimming/@ stripping.
        assert_eq!(
            st.resolve_session_in_project("/proj/a", "  @ "),
            Err(ResolveSessionError::Empty)
        );
    }

    #[test]
    fn message_matches_session_enforces_project_isolation_and_channels() {
        let mut st = State::new();
        let mut a1 = mk_sess(
            "ses_a1",
            "worker/impl",
            Role::Worker,
            "/proj/a",
            SessionStatus::Idle,
            1,
        );
        a1.channels.insert("ci".into());
        let a2 = mk_sess(
            "ses_a2",
            "coord",
            Role::Coordinator,
            "/proj/a",
            SessionStatus::Idle,
            2,
        );
        let mut b1 = mk_sess(
            "ses_b1",
            "worker/impl",
            Role::Worker,
            "/proj/b",
            SessionStatus::Idle,
            3,
        );
        b1.channels.insert("ci".into());

        st.sessions.insert(a1.id.clone(), a1.clone());
        st.sessions.insert(a2.id.clone(), a2.clone());
        st.sessions.insert(b1.id.clone(), b1.clone());

        // Broadcast in /proj/a reaches a2, not a1 (sender) and not b1 (other project).
        let bcast = mk_msg("m1", "ses_a1", Target::Broadcast, Some("/proj/a"));
        assert!(!st.message_matches_session(&bcast, &a1));
        assert!(st.message_matches_session(&bcast, &a2));
        assert!(!st.message_matches_session(&bcast, &b1));

        // Legacy broadcast without project_root infers from sender ses_a1.
        let legacy_bcast = mk_msg("m2", "ses_a1", Target::Broadcast, None);
        assert!(st.message_matches_session(&legacy_bcast, &a2));
        assert!(!st.message_matches_session(&legacy_bcast, &b1));

        // Human global broadcast (project_root: None, from: "human") reaches all projects.
        let human_global = mk_msg("m3", "human", Target::Broadcast, None);
        assert!(st.message_matches_session(&human_global, &a1));
        assert!(st.message_matches_session(&human_global, &b1));

        // Channel #ci from ses_a2 reaches subscribed a1, not unsubscribed a2, not b1 (other project).
        let chan_msg = mk_msg(
            "m4",
            "ses_a2",
            Target::Channel("ci".into()),
            Some("/proj/a"),
        );
        assert!(st.message_matches_session(&chan_msg, &a1));
        assert!(!st.message_matches_session(&chan_msg, &a2));
        assert!(!st.message_matches_session(&chan_msg, &b1));

        // Direct by label only matches same project.
        let direct_lbl = mk_msg(
            "m5",
            "ses_a2",
            Target::Direct("worker/impl".into()),
            Some("/proj/a"),
        );
        assert!(st.message_matches_session(&direct_lbl, &a1));
        assert!(!st.message_matches_session(&direct_lbl, &b1));

        // Direct by exact session ID works across projects.
        let direct_id = mk_msg(
            "m6",
            "ses_a2",
            Target::Direct("ses_b1".into()),
            Some("/proj/b"),
        );
        assert!(st.message_matches_session(&direct_id, &b1));
        assert!(!st.message_matches_session(&direct_id, &a1));
    }

    #[test]
    fn session_channels_event_and_inbox_for_filtered() {
        let mut st = State::new();
        let a1 = mk_sess(
            "ses_a1",
            "w1",
            Role::Worker,
            "/proj/a",
            SessionStatus::Idle,
            1,
        );
        let a2 = mk_sess(
            "ses_a2",
            "w2",
            Role::Worker,
            "/proj/a",
            SessionStatus::Idle,
            2,
        );
        st.sessions.insert(a1.id.clone(), a1);
        st.sessions.insert(a2.id.clone(), a2);

        let chans: BTreeSet<String> = ["ci".to_string(), "alerts".to_string()]
            .into_iter()
            .collect();
        st.apply(&Record {
            seq: 1,
            ts: 10,
            event: Event::SessionChannels {
                session: "ses_a1".into(),
                channels: chans.clone(),
            },
        });
        assert_eq!(st.sessions.get("ses_a1").map(|s| &s.channels), Some(&chans));

        st.apply(&Record {
            seq: 2,
            ts: 11,
            event: Event::BusMessage {
                message: mk_msg(
                    "m1",
                    "ses_a2",
                    Target::Channel("ci".into()),
                    Some("/proj/a"),
                ),
            },
        });
        st.apply(&Record {
            seq: 3,
            ts: 12,
            event: Event::BusMessage {
                message: mk_msg(
                    "m2",
                    "ses_a2",
                    Target::Channel("alerts".into()),
                    Some("/proj/a"),
                ),
            },
        });
        st.apply(&Record {
            seq: 4,
            ts: 13,
            event: Event::BusMessage {
                message: mk_msg("m3", "ses_a2", Target::Broadcast, Some("/proj/a")),
            },
        });

        assert_eq!(st.inbox_for("ses_a1", None).len(), 3);
        let ci_only = st.inbox_for_filtered("ses_a1", None, Some("#ci"));
        assert_eq!(ci_only.len(), 1);
        assert_eq!(ci_only.first().map(|m| m.id.as_str()), Some("m1"));
    }
}

#[cfg(test)]
mod restart_tests {
    use super::*;

    fn session(id: &str, status: SessionStatus, native_id: Option<&str>) -> Session {
        serde_json::from_value(serde_json::json!({
            "id": id, "kind": "claude", "label": "", "cwd": "/p", "branch": null,
            "role": "worker", "status": status, "model": null,
            "cost": {"usd": 0.0, "input_tokens": 0, "output_tokens": 0},
            "parent": null, "created_ms": 0, "transport": "t", "native_id": native_id,
        }))
        .unwrap()
    }

    #[test]
    fn counts_only_what_a_restart_takes_away() {
        use SessionStatus::*;
        let mut state = State::default();
        let mut busy_in_background = session("bg", Idle, Some("n"));
        busy_in_background.bg_procs = vec![BgProc {
            pid: 1,
            name: "x".into(),
            cmdline: "x".into(),
            elapsed_secs: 0,
        }];
        for s in [
            session("idle", Idle, Some("n")),
            session("sleeping", Sleeping, Some("n")),
            session("ended", Exited, None),
            session("starting", Starting, Some("n")),
            session("busy", Busy, Some("n")),
            session("approval", WaitingApproval, Some("n")),
            session("unresumable", Idle, None),
            busy_in_background,
        ] {
            state.sessions.insert(s.id.clone(), s);
        }
        let mut ids: Vec<&str> = state
            .interrupted_by_restart()
            .map(|s| s.id.as_str())
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, ["approval", "bg", "busy", "starting", "unresumable"]);
    }
}

#[cfg(test)]
mod quota_wait_tests {
    use super::*;

    const MIN: u64 = 60_000;

    fn quota(windows: &[(f32, Option<u64>)], reached: bool) -> Quota {
        Quota {
            agent: "claude_code".into(),
            windows: windows
                .iter()
                .enumerate()
                .map(|(i, (used, resets))| QuotaWindow {
                    name: format!("w{i}"),
                    used_percent: *used,
                    resets_at_ms: *resets,
                })
                .collect(),
            reached,
            warning: false,
            updated_ms: 0,
        }
    }

    fn session(reset_ms: Option<u64>, retries: u32) -> Session {
        let mut s: Session = serde_json::from_value(serde_json::json!({
            "id": "s1", "kind": "claude_code", "label": "w", "cwd": "/tmp", "branch": null,
            "role": "worker", "status": "failed", "model": null, "cost": Cost::default(),
            "parent": null, "created_ms": 1, "transport": "acp",
        }))
        .expect("session");
        s.quota_wait = Some(QuotaWait {
            since_ms: 1000,
            reset_ms,
            long_until_ms: None,
            blocked_tasks: Vec::new(),
        });
        s.quota_streak = Some(QuotaStreak {
            since_ms: 1000,
            failures: 0,
            retries,
            retrying_since_ms: None,
        });
        s
    }

    fn eta(s: &Session, q: Option<&Quota>, now: u64) -> (u64, bool) {
        let eta = s.quota_resume_eta(q, now).expect("waiting");
        (eta.at_ms, eta.is_reset_known)
    }

    #[test]
    fn a_used_up_window_gives_the_reset_and_a_seen_reset_outlives_it() {
        let full = quota(&[(100.0, Some(10 * MIN)), (100.0, Some(20 * MIN))], false);
        assert_eq!(eta(&session(None, 0), Some(&full), 0), (20 * MIN, true));
        let free = quota(&[(2.0, Some(90 * MIN))], false);
        let seen = session(Some(10 * MIN), 0);
        assert_eq!(eta(&seen, Some(&free), 11 * MIN), (10 * MIN, true));
        let early = session(Some(10), 0);
        assert_eq!(eta(&early, None, 0), (1000 + QUOTA_RESUME_FLOOR_MS, true));
    }

    #[test]
    fn without_a_reset_time_the_retry_backs_off() {
        for (retries, minutes) in [(0, 30), (1, 60), (3, 240), (70, 240)] {
            let got = eta(&session(None, retries), None, 1000);
            assert_eq!(got, (1000 + minutes * MIN, false), "retries {retries}");
        }
        // Data that does not read as used up: sooner.
        let free = quota(&[(2.0, Some(90 * MIN))], false);
        for (retries, minutes) in [(0, 5), (1, 10), (9, 240)] {
            let got = eta(&session(None, retries), Some(&free), 1000);
            assert_eq!(got, (1000 + minutes * MIN, false), "retries {retries}");
        }
        // `reached` with no window to time it by.
        let stuck = quota(&[], true);
        assert_eq!(
            eta(&session(None, 0), Some(&stuck), 1000),
            (1000 + 30 * MIN, false)
        );
    }

    #[test]
    fn reopens_at_the_latest_full_reset_or_the_earliest_when_only_reached() {
        let full = quota(&[(100.0, Some(50)), (100.0, Some(90))], false);
        assert_eq!(full.reopens_at_ms(None, 0), Some(90));
        let unknown = quota(&[(100.0, Some(50)), (100.0, None)], false);
        assert_eq!(unknown.reopens_at_ms(None, 0), None);
        let flagged = quota(&[(99.0, Some(50)), (10.0, Some(90))], true);
        assert_eq!(flagged.reopens_at_ms(None, 0), Some(50));
    }

    #[test]
    fn the_wait_events_keep_the_streak_and_the_seen_reset() {
        let mut st = State::default();
        let mut seq = 0;
        let mut apply = |st: &mut State, ts: u64, event: Event| {
            seq += 1;
            st.apply(&Record { seq, ts, event });
        };
        let mut s = session(None, 0);
        s.quota_wait = None;
        s.quota_streak = None;
        apply(&mut st, 1, Event::SessionStarted { session: s });
        let limited = || Event::SessionLimited {
            session: "s1".into(),
            detail: "limit".into(),
            wait: true,
        };
        apply(&mut st, 100, limited());
        assert_eq!(
            st.sessions["s1"].quota_wait.as_ref().unwrap().reset_ms,
            None
        );
        // The quota update can arrive after the limit.
        let mut late = quota(&[(100.0, Some(5000))], false);
        late.agent = st.sessions["s1"].kind.id().into();
        apply(&mut st, 200, Event::QuotaUpdated { quota: late });
        let wait = st.sessions["s1"].quota_wait.clone().unwrap();
        assert_eq!(wait.reset_ms, Some(5000));
        for (by, ts, expected) in [
            (ResumeKind::Retry, 250, Some((0, 1, Some(250)))),
            (ResumeKind::Retry, 260, Some((0, 2, Some(250)))),
            // A known reset starts the count of retries over.
            (ResumeKind::AfterReset, 270, Some((1, 2, None))),
            (ResumeKind::Retry, 280, Some((1, 3, Some(280)))),
            (ResumeKind::Manual, 290, None),
        ] {
            apply(
                &mut st,
                ts,
                Event::QuotaWaitResumed {
                    session: "s1".into(),
                    by,
                },
            );
            assert_eq!(st.sessions["s1"].quota_wait, None);
            let streak = st.sessions["s1"].quota_streak;
            assert_eq!(
                streak.map(|k| (k.failures, k.retries, k.retrying_since_ms)),
                expected
            );
            apply(&mut st, 400, limited());
        }
        apply(
            &mut st,
            500,
            Event::QuotaWaitDropped {
                session: "s1".into(),
            },
        );
        let s = &st.sessions["s1"];
        assert_eq!((s.quota_wait.clone(), s.quota_streak), (None, None));
    }

    #[test]
    fn command_text_is_one_bounded_line_without_control_characters() {
        let info = CommandInfo::new("x", " first\nsecond\t\u{1b}[31m ", &"h".repeat(100));
        assert_eq!(info.description, "first second [31m");
        assert_eq!(info.hint.len(), COMMAND_HINT_MAX);
        let long = CommandInfo::new("x", &"說".repeat(500), "");
        assert_eq!(long.description.chars().count(), COMMAND_DESCRIPTION_MAX);
        assert!(!CommandInfo::new("x", " \n ", "").is_described());
    }

    #[test]
    fn command_descriptions_survive_a_names_only_report_and_old_logs_read() {
        let mut st = State::default();
        st.sessions.insert("s1".into(), tests::sample_session("s1"));
        let report = |st: &mut State, event: Event| {
            st.apply(&Record {
                seq: 1,
                ts: 1,
                event,
            })
        };
        let described = vec![CommandInfo::new("compact", "Summarize", "")];
        report(
            &mut st,
            Event::SessionCommands {
                session: "s1".into(),
                commands: vec!["compact".into(), "gone".into()],
                details: described.clone(),
            },
        );
        report(
            &mut st,
            Event::SessionCommands {
                session: "s1".into(),
                commands: vec!["compact".into()],
                details: Vec::new(),
            },
        );
        assert_eq!(st.sessions["s1"].command_info, described);
        report(
            &mut st,
            Event::SessionCommands {
                session: "s1".into(),
                commands: vec!["clear".into()],
                details: Vec::new(),
            },
        );
        assert!(st.sessions["s1"].command_info.is_empty());

        // A record written before descriptions existed.
        let old = serde_json::to_string(&Event::SessionCommands {
            session: "s1".into(),
            commands: vec!["compact".into()],
            details: Vec::new(),
        })
        .unwrap();
        assert!(!old.contains("details"), "{old}");
        assert!(serde_json::from_str::<Event>(&old).is_ok());
    }
}

#[cfg(test)]
mod prompt_time_tests {
    use super::*;

    const S: &str = "s1";

    fn apply(st: &mut State, ts: u64, event: Event) {
        let seq = st.seq + 1;
        st.apply(&Record { seq, ts, event });
    }

    fn state_with_suggestion() -> State {
        let session: Session = serde_json::from_value(serde_json::json!({
            "id": "s1", "kind": "claude_code", "label": "worker/x", "cwd": "/tmp",
            "branch": "b", "role": "worker", "status": "idle", "model": null,
            "cost": Cost::default(), "parent": null, "created_ms": 1, "transport": "acp",
        }))
        .expect("session literal");
        let mut st = State::default();
        st.sessions.insert("s1".into(), session);
        apply(
            &mut st,
            1,
            Event::PromptSuggestion {
                session: "s1".into(),
                text: Some("run it".into()),
            },
        );
        st
    }

    #[test]
    fn a_prompt_suggestion_lasts_until_it_is_stale() {
        let stale_after = [
            Event::UserPrompt {
                session: "s1".into(),
                text: "go".into(),
                from: None,
                pending: false,
                sent_ms: None,
                shell: false,
            },
            Event::SessionStatus {
                session: "s1".into(),
                status: SessionStatus::Busy,
            },
            Event::SessionCleared {
                session: "s1".into(),
            },
            Event::SessionExited {
                session: "s1".into(),
                code: Some(0),
            },
        ];
        for event in stale_after {
            let mut st = state_with_suggestion();
            assert_eq!(
                st.sessions["s1"].prompt_suggestion.as_deref(),
                Some("run it")
            );
            apply(&mut st, 2, event);
            assert_eq!(st.sessions["s1"].prompt_suggestion, None);
        }
    }

    #[test]
    fn a_merge_is_remembered_across_prompts_until_withdrawn() {
        let mut st = state_with_suggestion();
        apply(
            &mut st,
            2,
            Event::SessionMerged {
                session: "s1".into(),
                tip: Some("abc".into()),
            },
        );
        apply(
            &mut st,
            3,
            Event::UserPrompt {
                session: "s1".into(),
                text: "more".into(),
                from: None,
                pending: true,
                sent_ms: None,
                shell: false,
            },
        );
        assert_eq!(st.sessions["s1"].merged_tip.as_deref(), Some("abc"));
        apply(
            &mut st,
            4,
            Event::SessionMerged {
                session: "s1".into(),
                tip: None,
            },
        );
        assert_eq!(st.sessions["s1"].merged_tip, None);
    }

    fn started() -> State {
        let mut st = State::new();
        let session = crate::tests::sample_session(S);
        apply(&mut st, 0, Event::SessionStarted { session });
        status(&mut st, 0, SessionStatus::Idle);
        st
    }

    fn prompt(st: &mut State, ts: u64, text: &str, pending: bool) {
        let event = Event::UserPrompt {
            session: S.into(),
            text: text.into(),
            from: None,
            pending,
            sent_ms: None,
            shell: false,
        };
        apply(st, ts, event);
    }

    fn status(st: &mut State, ts: u64, status: SessionStatus) {
        let session = S.into();
        apply(st, ts, Event::SessionStatus { session, status });
    }

    fn delivered(st: &mut State, ts: u64, text: &str, new_turn: bool) {
        let event = Event::PromptDelivered {
            session: S.into(),
            text: text.into(),
            new_turn,
        };
        apply(st, ts, event);
    }

    /// `(line of the transcript, sent, took)` of every prompt with a time.
    fn times(st: &State) -> Vec<(String, u64, Option<u64>)> {
        let Some(log) = st.prompt_logs.get(S) else {
            return Vec::new();
        };
        log.entries
            .iter()
            .map(|e| {
                let at = usize::try_from(e.line - log.dropped).unwrap();
                (st.transcripts[S][at].clone(), e.sent_ms, e.took_ms)
            })
            .collect()
    }

    fn time(text: &str, sent: u64, took: Option<u64>) -> (String, u64, Option<u64>) {
        (text.to_string(), sent, took)
    }

    #[test]
    fn a_turn_is_timed_from_the_prompt_to_its_end_including_approval_waits() {
        let mut st = started();
        prompt(&mut st, 1_000, "a", false);
        status(&mut st, 1_000, SessionStatus::Busy);
        assert_eq!(times(&st), [time("❯ a", 1_000, None)]);
        status(&mut st, 5_000, SessionStatus::WaitingApproval);
        status(&mut st, 9_000, SessionStatus::Busy);
        status(&mut st, 11_000, SessionStatus::Idle);
        assert_eq!(times(&st), [time("❯ a", 1_000, Some(10_000))]);
        status(&mut st, 50_000, SessionStatus::Idle);
        assert_eq!(times(&st), [time("❯ a", 1_000, Some(10_000))]);
    }

    #[test]
    fn a_prompt_taken_within_a_turn_has_only_its_time() {
        let mut st = started();
        prompt(&mut st, 1_000, "a", false);
        status(&mut st, 1_000, SessionStatus::Busy);
        prompt(&mut st, 2_000, "b", true);
        delivered(&mut st, 4_000, "b", false);
        status(&mut st, 8_000, SessionStatus::Idle);
        assert_eq!(
            times(&st),
            [time("❯ a", 1_000, Some(7_000)), time("❯ b", 2_000, None)]
        );
    }

    #[test]
    fn a_queued_prompt_that_starts_a_turn_is_timed_from_delivery() {
        let mut st = started();
        prompt(&mut st, 1_000, "a", false);
        status(&mut st, 1_000, SessionStatus::Busy);
        prompt(&mut st, 2_000, "b", true);
        delivered(&mut st, 6_000, "b", true);
        status(&mut st, 10_000, SessionStatus::Idle);
        assert_eq!(
            times(&st),
            [
                time("❯ a", 1_000, Some(5_000)),
                time("❯ b", 2_000, Some(4_000))
            ]
        );
    }

    #[test]
    fn a_prompt_still_pending_at_the_end_of_the_turn_gets_no_duration() {
        let mut st = started();
        prompt(&mut st, 1_000, "a", false);
        status(&mut st, 1_000, SessionStatus::Busy);
        prompt(&mut st, 2_000, "b", true);
        status(&mut st, 3_000, SessionStatus::Idle);
        prompt(&mut st, 4_000, "c", false);
        status(&mut st, 4_000, SessionStatus::Busy);
        status(&mut st, 9_000, SessionStatus::Idle);
        assert_eq!(
            times(&st),
            [
                time("❯ a", 1_000, Some(2_000)),
                time("❯ b", 2_000, None),
                time("❯ c", 4_000, Some(5_000)),
            ]
        );
    }

    #[test]
    fn a_prompt_the_agent_turns_to_after_the_turn_is_timed_from_then() {
        let mut st = started();
        prompt(&mut st, 1_000, "a", false);
        status(&mut st, 1_000, SessionStatus::Busy);
        prompt(&mut st, 2_000, "b", true);
        status(&mut st, 3_000, SessionStatus::Idle);
        status(&mut st, 4_000, SessionStatus::Busy);
        status(&mut st, 9_000, SessionStatus::Idle);
        assert_eq!(
            times(&st),
            [
                time("❯ a", 1_000, Some(2_000)),
                time("❯ b", 2_000, Some(5_000))
            ]
        );
    }

    #[test]
    fn an_exit_or_a_failure_ends_the_turn() {
        for end in [
            Event::SessionExited {
                session: S.into(),
                code: Some(1),
            },
            Event::SessionStatus {
                session: S.into(),
                status: SessionStatus::Failed,
            },
            Event::SessionLimited {
                session: S.into(),
                detail: "limit".into(),
                wait: false,
            },
            Event::SessionRemoved { session: S.into() },
        ] {
            let mut st = started();
            st.sessions.get_mut(S).unwrap().native_id = Some("n".into());
            prompt(&mut st, 1_000, "a", false);
            status(&mut st, 1_000, SessionStatus::Busy);
            apply(&mut st, 3_000, end);
            assert_eq!(times(&st), [time("❯ a", 1_000, Some(2_000))]);
        }
    }

    #[test]
    fn a_clock_behind_never_underflows() {
        let mut st = started();
        prompt(&mut st, 5_000, "a", false);
        status(&mut st, 5_000, SessionStatus::Busy);
        status(&mut st, 1_000, SessionStatus::Idle);
        assert_eq!(times(&st), [time("❯ a", 5_000, Some(0))]);
    }

    #[test]
    fn a_shell_command_or_a_prompt_never_run_does_not_take_the_next_turn() {
        let mut st = started();
        let shell = Event::UserPrompt {
            session: S.into(),
            text: "! ls".into(),
            from: None,
            pending: false,
            sent_ms: None,
            shell: true,
        };
        apply(&mut st, 1_000, shell);
        prompt(&mut st, 2_000, "lost", false);
        prompt(&mut st, 3_000, "a", false);
        status(&mut st, 3_000, SessionStatus::Busy);
        status(&mut st, 5_000, SessionStatus::Idle);
        assert_eq!(
            times(&st),
            [
                time("❯ ! ls", 1_000, None),
                time("❯ lost", 2_000, None),
                time("❯ a", 3_000, Some(2_000)),
            ]
        );
    }

    /// A prompt that waited in the daemon since `sent_ms`.
    fn from_queue(st: &mut State, ts: u64, text: &str, sent_ms: u64, pending: bool) {
        let event = Event::UserPrompt {
            session: S.into(),
            text: text.into(),
            from: None,
            pending,
            sent_ms: Some(sent_ms),
            shell: false,
        };
        apply(st, ts, event);
    }

    #[test]
    fn a_prompt_from_the_queue_keeps_the_time_it_was_queued() {
        let mut st = started();
        apply(&mut st, 1_000, Event::SessionCleared { session: S.into() });
        from_queue(&mut st, 7_000, "a", 1_000, false);
        status(&mut st, 7_000, SessionStatus::Busy);
        from_queue(&mut st, 8_000, "b", 2_000, true);
        // The same text sent directly keeps its own time.
        prompt(&mut st, 8_500, "b", false);
        delivered(&mut st, 9_000, "b", false);
        assert_eq!(
            times(&st),
            [
                time("❯ a", 1_000, None),
                time("❯ b", 8_500, None),
                time("❯ b", 2_000, None)
            ]
        );
    }

    #[test]
    fn a_shell_command_is_told_by_its_flag_not_its_text() {
        let mut st = started();
        prompt(&mut st, 1_000, "!important", false);
        status(&mut st, 1_000, SessionStatus::Busy);
        status(&mut st, 3_000, SessionStatus::Idle);
        assert_eq!(times(&st), [time("❯ !important", 1_000, Some(2_000))]);
    }

    #[test]
    fn a_turn_the_daemon_lost_has_no_duration() {
        let mut st = started();
        prompt(&mut st, 1_000, "a", false);
        status(&mut st, 1_000, SessionStatus::Busy);
        apply(&mut st, 9_000_000, Event::TurnLost { session: S.into() });
        status(&mut st, 9_000_000, SessionStatus::Failed);
        assert_eq!(times(&st), [time("❯ a", 1_000, None)]);
    }

    #[test]
    fn a_prompt_after_a_failed_turn_is_timed() {
        let mut st = started();
        prompt(&mut st, 1_000, "a", false);
        status(&mut st, 1_000, SessionStatus::Busy);
        status(&mut st, 2_000, SessionStatus::Failed);
        prompt(&mut st, 10_000, "retry", false);
        status(&mut st, 10_000, SessionStatus::Busy);
        status(&mut st, 190_000, SessionStatus::Idle);
        assert_eq!(
            times(&st).last(),
            Some(&time("❯ retry", 10_000, Some(180_000)))
        );
    }

    #[test]
    fn a_failure_before_the_turn_runs_leaves_nothing_for_the_resume() {
        for end in [SessionStatus::Failed, SessionStatus::Exited] {
            let mut st = started();
            status(&mut st, 0, SessionStatus::Starting);
            prompt(&mut st, 1_000, "x", false);
            status(&mut st, 2_000, end);
            status(&mut st, 50_000, SessionStatus::Starting);
            prompt(&mut st, 60_000, "y", false);
            status(&mut st, 60_000, SessionStatus::Busy);
            status(&mut st, 63_000, SessionStatus::Idle);
            assert_eq!(
                times(&st),
                [time("❯ x", 1_000, None), time("❯ y", 60_000, Some(3_000))]
            );
        }
    }

    #[test]
    fn times_follow_their_lines_through_caps_and_trims() {
        let mut st = started();
        prompt(&mut st, 1_000, "old", false);
        prompt(&mut st, 2_000, "new\nmore", false);
        let output = |n: usize| Event::Output {
            session: S.into(),
            text: "x\n".repeat(n),
        };
        apply(&mut st, 3_000, output(TRANSCRIPT_CAP - 2));
        assert_eq!(times(&st), [time("❯ new", 2_000, None)]);
        let append = Event::OutputAppend {
            session: S.into(),
            text: "y\nz".into(),
        };
        apply(&mut st, 3_000, append);
        assert!(times(&st).is_empty());

        prompt(&mut st, 4_000, "kept", false);
        st.sessions.get_mut(S).unwrap().status = SessionStatus::Exited;
        assert_eq!(st.trim_stale_ended_transcripts(u64::MAX, 0), 1);
        assert_eq!(times(&st), [time("❯ kept", 4_000, None)]);
        st.sessions.get_mut(S).unwrap().native_id = Some("n".into());
        st.archive_session(S);
        assert_eq!(times(&st), [time("❯ kept", 4_000, None)]);
        st.remove_transcript(S);
        assert!(st.prompt_logs.is_empty());
    }

    #[test]
    fn clearing_a_session_drops_its_times() {
        let mut st = started();
        prompt(&mut st, 1_000, "a", false);
        apply(&mut st, 2_000, Event::SessionCleared { session: S.into() });
        assert!(st.prompt_logs.is_empty());
    }

    #[test]
    fn times_survive_a_snapshot_and_old_snapshots_have_none() {
        let mut st = started();
        prompt(&mut st, 1_000, "a", false);
        status(&mut st, 1_000, SessionStatus::Busy);
        prompt(&mut st, 1_500, "b", true);
        let json = serde_json::to_value(&st).unwrap();
        let mut restored: State = serde_json::from_value(json.clone()).unwrap();
        status(&mut restored, 4_000, SessionStatus::Idle);
        assert_eq!(
            times(&restored),
            [time("❯ a", 1_000, Some(3_000)), time("❯ b", 1_500, None)]
        );

        let mut old = json;
        old.as_object_mut().unwrap().remove("prompt_logs");
        old["pending_prompts"][S][0]
            .as_object_mut()
            .unwrap()
            .remove("sent_ms");
        let mut old: State = serde_json::from_value(old).unwrap();
        status(&mut old, 4_000, SessionStatus::Idle);
        assert_eq!(transcript_len(&old), 2);
        assert!(times(&old).is_empty());
    }

    fn transcript_len(st: &State) -> usize {
        st.transcripts[S].len()
    }
}
