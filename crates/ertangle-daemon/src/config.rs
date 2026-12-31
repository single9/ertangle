//! `config.toml`: default agent, per-agent/per-role models, extra args, and env vars.
//!
//! Location: `~/.config/ertangle/config.toml`, overridden field-by-field by repo `.ertangle/config.toml`.
//! Resolution order: explicit spawn request -> `roles.<role>` -> `agents.<kind>` -> `defaults`.

use ertangle_core::{AgentKind, PermissionPolicy, Role};
use ertangle_protocol::{MergeStrategy, SpawnRequest};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
pub use toml::Value as TomlValue;
use tr::tr;

mod trust;
#[cfg(test)]
pub(crate) use trust::test_trust;

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Defaults {
    pub agent: Option<String>,
    pub role: Option<String>,
    pub permission: Option<String>,
    /// Permission cap when an agent spawns via MCP or with `parent`.
    pub max_agent_permission: Option<String>,
    /// When a worker (agent-spawned child session) has no explicit agent, picks the first installed one in order (e.g. `["codex", "claude"]`).
    pub worker_order: Vec<String>,
    /// Absolute paths of projects whose own config applies in full, with everything below them.
    /// Global config only.
    pub trusted_projects: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct AgentCfg {
    pub bin: Option<String>,
    pub model: Option<String>,
    /// Additional suggested models listed in the TUI model picker.
    pub models: Vec<String>,
    pub effort: Option<String>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    pub sandbox: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct RoleCfg {
    pub agent: Option<String>,
    pub model: Option<String>,
    pub permission: Option<String>,
    pub read_only: Option<bool>,
    pub effort: Option<String>,
    /// Role-specific collaboration instructions appended after the general guidelines.
    pub instructions: Option<String>,
    pub session_usd: Option<f64>,
    /// Per-session token limit (input + output) for agents without USD reporting; `0` disables it.
    pub session_tokens: Option<u64>,
    /// Per-role override of `[auto_compact].max_tokens` (`0` disables the cap for this role; non-zero clamped to `>= 20_000`).
    pub auto_compact_max_tokens: Option<u64>,
    /// Optional per-role model allowlist (substring match, same semantics as `[agent_spawn].allowed_models`); empty = unrestricted. Global config only.
    pub allowed_models: Vec<String>,
    /// Optional per-role model blocklist (substring match, e.g. `["opus"]` under `[roles.worker]`). Global config only.
    pub blocked_models: Vec<String>,
}

/// Safeguards when an agent spawns a session itself (via MCP / with `parent`). Global config only:
/// repo config is untrusted and must not relax the user's cost guardrails.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct AgentSpawnCfg {
    /// Always use an isolated worktree (default `true`; skipped when not inside a git repo).
    pub worktree: Option<bool>,
    /// Effort cap allowed without confirmation (default `medium`).
    pub max_effort: Option<String>,
    /// Model allowlist allowed without confirmation (substring match, e.g. `["haiku", "sonnet"]`); empty = unrestricted.
    pub allowed_models: Vec<String>,
    /// When to ask the user first: `never` (downgrade/reject immediately), `costly` (ask only when exceeding cap, default), `always`.
    pub confirm: Option<String>,
    /// Max concurrent running child sessions per parent session (default 3; overridden by `[limits] max_children` if set).
    pub max_live_children: Option<usize>,
    /// Auto-resume sessions that were actively running when the daemon restarted (default `true`).
    pub auto_resume: Option<bool>,
    /// Resume a session that ran out of quota once the quota resets (default `true`).
    pub resume_after_quota: Option<bool>,
    /// Share `<repo>/.ertangle/target` as `CARGO_TARGET_DIR` across worktree agents (default `true`, Cargo projects only).
    pub shared_cargo_target: Option<bool>,
    /// Provision polyglot worktree dependencies (`node_modules`, `.venv`, and untracked `.env*` / `appsettings.Development.json`) via symlinks (default true).
    pub shared_worktree_deps: Option<bool>,
    /// Additional repo-relative paths to symlink into new worktrees (merged with `.worktreeinclude`).
    pub symlink_paths: Vec<String>,
}

pub(crate) struct WorkerQuotaSnapshot<'a> {
    pub quotas: &'a BTreeMap<String, ertangle_core::Quota>,
    pub auth_statuses: &'a BTreeMap<String, ertangle_core::AuthStatus>,
    pub warn_percent: f32,
    pub now_ms: u64,
}

/// Check result for an agent-initiated spawn.
#[derive(Debug, Clone, PartialEq)]
pub enum SpawnCheck {
    /// Within limits.
    Fine,
    /// Exceeds no-confirm limits, with reason list; caller decides whether to ask, downgrade, or reject based on `confirm`.
    Exceeds {
        reasons: Vec<String>,
        effort_too_high: bool,
        model_not_allowed: bool,
    },
}

impl SpawnCheck {
    /// Why the user is asked; `Fine` is only asked about under `agent_spawn.confirm = always`.
    pub(crate) fn reason_text(&self) -> String {
        match self {
            SpawnCheck::Exceeds { reasons, .. } => reasons.join("；"),
            SpawnCheck::Fine => tr!("agent_spawn.confirm = always，每次都先確認"),
        }
    }
}

impl AgentSpawnCfg {
    pub fn worktree(&self) -> bool {
        self.worktree.unwrap_or(true)
    }
    pub fn auto_resume(&self) -> bool {
        self.auto_resume.unwrap_or(true)
    }
    pub fn resume_after_quota(&self) -> bool {
        self.resume_after_quota.unwrap_or(true)
    }
    pub fn shared_cargo_target(&self) -> bool {
        self.shared_cargo_target.unwrap_or(true)
    }
    pub fn shared_worktree_deps(&self) -> bool {
        self.shared_worktree_deps.unwrap_or(true)
    }
    pub fn max_live_children(&self) -> usize {
        self.max_live_children.unwrap_or(3)
    }
    pub fn max_effort(&self) -> &str {
        self.max_effort.as_deref().unwrap_or("medium")
    }
    pub fn confirm(&self) -> &str {
        match self.confirm.as_deref() {
            Some(c @ ("never" | "always")) => c,
            _ => "costly",
        }
    }
    pub fn check(&self, model: Option<&str>, effort: Option<&str>) -> SpawnCheck {
        let rank = |e: &str| ertangle_adapter::EFFORT_LEVELS.iter().position(|x| *x == e);
        let mut reasons = Vec::new();
        let effort_too_high = match (effort.and_then(rank), rank(self.max_effort())) {
            (Some(e), Some(max)) if e > max => {
                reasons.push(tr!(
                    "effort {effort} 高於 agent_spawn.max_effort ({max})",
                    effort = effort.unwrap_or(""),
                    max = self.max_effort()
                ));
                true
            }
            _ => false,
        };
        let model_not_allowed = match model {
            Some(m) if !self.allowed_models.is_empty() => {
                let ok = self.allowed_models.iter().any(|a| m.contains(a.as_str()));
                if !ok {
                    reasons.push(tr!(
                        "model {m} 不在 agent_spawn.allowed_models ({list})",
                        m = m,
                        list = self.allowed_models.join(", ")
                    ));
                }
                !ok
            }
            _ => false,
        };
        if reasons.is_empty() {
            SpawnCheck::Fine
        } else {
            SpawnCheck::Exceeds {
                reasons,
                effort_too_high,
                model_not_allowed,
            }
        }
    }
}

/// Collaboration instructions injected into every agent (`collab.rs`).
/// Coordinator delegation strategy for spawning workers (`[collab] delegation`).
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DelegationMode {
    Proactive,
    #[default]
    Balanced,
    Manual,
}

impl std::fmt::Display for DelegationMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DelegationMode::Proactive => f.write_str("proactive"),
            DelegationMode::Balanced => f.write_str("balanced"),
            DelegationMode::Manual => f.write_str("manual"),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct CollabCfg {
    /// Whether to inject (enabled by default).
    pub instructions: Option<bool>,
    /// Coordinator worker-dispatch policy (`proactive` / `balanced` / `manual`).
    pub delegation: Option<DelegationMode>,
    /// Extra text appended after the general guidelines.
    pub extra: Option<String>,
    /// Global ADE system prompt file (Markdown/text) appended to every agent's collaboration instructions. Global config only.
    pub prompt_file: Option<String>,
    /// Append `ertangle-ade` skill body after collaboration instructions (default off; lets users without the skill installed receive it).
    pub inject_skill: Option<bool>,
    /// Append token-economy tool-use hints to collaboration instructions (default off).
    pub token_hints: Option<bool>,
}

/// Accepts integers (color indices) and arrays (`project_palette`) besides strings; any other
/// value is skipped with a warning, so one bad color never discards the whole `config.toml`.
fn lenient_theme_colors<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    fn scalar(value: &toml::Value) -> Option<String> {
        match value {
            toml::Value::String(s) => Some(s.clone()),
            toml::Value::Integer(n) => Some(n.to_string()),
            _ => None,
        }
    }
    let raw = BTreeMap::<String, toml::Value>::deserialize(deserializer)?;
    let mut colors = BTreeMap::new();
    for (key, value) in raw {
        let text = match &value {
            toml::Value::Array(items) => items
                .iter()
                .map(scalar)
                .collect::<Option<Vec<_>>>()
                .map(|parts| parts.join(", ")),
            other => scalar(other),
        };
        match text {
            Some(text) => {
                colors.insert(key, text);
            }
            None => tracing::warn!(%key, "ignoring invalid [tui.theme_colors] value"),
        }
    }
    Ok(colors)
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct TuiCfg {
    pub layout: Option<String>,
    /// UI language: `auto` (from `LC_ALL`/`LC_MESSAGES`/`LANG`), `zh-TW`, `en`; omitted = `auto`.
    /// Global config only; see `ertangle_core::i18n`.
    pub language: Option<String>,
    /// TUI theme name (built-in preset or `themes/<name>.toml`); omitted = `mint`.
    /// Global config only (repo config is untrusted and must not change the visual identity).
    pub theme: Option<String>,
    /// Per-token theme color overrides (`[tui.theme_colors]`), e.g. `accent = "#ea9a66"`.
    /// Global config only.
    #[serde(deserialize_with = "lenient_theme_colors")]
    pub theme_colors: BTreeMap<String, String>,
    /// Notification methods: `bell`, `osc9`, `command`; empty array = disabled, omitted = `["bell"]`.
    pub notify: Option<Vec<String>>,
    /// Command run for `command` method (`sh -c`), with details passed via `ERTANGLE_NOTIFY_*` env vars.
    pub notify_command: Option<String>,
    /// Suppress "done" notifications for turns shorter than this many seconds (default 10).
    pub notify_min_turn_secs: Option<u64>,
    /// Show when each prompt was sent and how long its turn took (default on).
    pub prompt_times: Option<bool>,
    /// List of frequently used project roots (global config only).
    pub projects: Vec<String>,
    /// Last active project root (global config only). Deprecated: no longer written or used at
    /// startup (the launch directory always wins); kept so existing config files still parse.
    pub last_project: Option<String>,
    /// Project roots the user removed from the project picker (global config only). They stay
    /// hidden even when archived/ended sessions still reference them, until explicitly reopened.
    pub hidden_projects: Vec<String>,
}

/// Cost and child-agent count limits.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct LimitsCfg {
    /// Per-session cost limit (USD).
    pub session_usd: Option<f64>,
    /// Used for agents without USD reporting (total input + output tokens).
    pub session_tokens: Option<u64>,
    /// Total cost limit for a session plus all its descendants (USD).
    pub tree_usd: Option<f64>,
    /// Max concurrent live direct child agents per session.
    pub max_children: Option<usize>,
    /// Max child-agent nesting depth (human-created is depth 0).
    pub max_depth: Option<usize>,
    /// Cost warning threshold (percentage, default 80).
    pub warn_percent: Option<f64>,
}

/// Default cost warning threshold (percentage).
pub const DEFAULT_BUDGET_WARN_PERCENT: f64 = 80.0;

/// Built-in per-session token limit for workers whose agent reports no USD cost.
pub const DEFAULT_WORKER_SESSION_TOKENS: u64 = 30_000_000;

/// Built-in per-session token limit for a role id (only workers have one).
fn default_session_tokens(role_id: &str) -> Option<u64> {
    (role_id == Role::Worker.id()).then_some(DEFAULT_WORKER_SESSION_TOKENS)
}

/// Default account quota warning threshold of `[handoff]` (percentage).
pub const DEFAULT_HANDOFF_WARN_PERCENT: f32 = 90.0;

/// Quota warnings and auto-handoff.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct HandoffCfg {
    /// Warn when account quota usage reaches this percentage (default 90).
    pub warn_percent: Option<f32>,
    /// Automatically hand off to the first available agent in `fallback` on quota exhaustion (default off, as it consumes another account's quota).
    pub auto: Option<bool>,
    /// Candidate handoff targets, e.g. `["codex", "claude:sonnet"]`.
    pub fallback: Vec<String>,
}

fn default_true() -> bool {
    true
}

/// A Playbook member: expands into a `SpawnRequest`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PlaybookMember {
    /// Member label; defaults to `playbook_name/role` if omitted.
    pub label: String,
    /// agent id：`opencode` / `claude` / `codex` / `antigravity`。
    pub kind: String,
    /// `coordinator` / `worker` / `reviewer`。
    pub role: String,
    /// Whether to use an isolated worktree.
    pub worktree: bool,
    /// Initial prompt; `{{goal}}` is replaced with the user's goal.
    pub prompt: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// A multi-agent team template (`[playbooks.<name>]`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PlaybookConfig {
    pub description: String,
    /// Written in TOML as `[[playbooks.<name>.sessions]]`.
    pub sessions: Vec<PlaybookMember>,
    /// When `false`, removed from the available list (can be used to hide built-in templates).
    /// `None` keeps what the template it overrides says.
    pub enabled: Option<bool>,
}

impl PlaybookConfig {
    pub fn is_enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    /// Applies an override field by field, so one that only sets `enabled` or `description`
    /// keeps the members.
    fn apply(&mut self, over: &PlaybookConfig) {
        if !over.description.is_empty() {
            self.description.clone_from(&over.description);
        }
        if !over.sessions.is_empty() {
            self.sessions.clone_from(&over.sessions);
        }
        if over.enabled.is_some() {
            self.enabled = over.enabled;
        }
    }
}

/// Three out-of-the-box team templates. Users can override them with `[playbooks.<name>]`.
pub fn builtin_playbooks() -> BTreeMap<String, PlaybookConfig> {
    let member = |label: &str, kind: &str, role: &str, prompt: &str| PlaybookMember {
        label: label.to_string(),
        kind: kind.to_string(),
        role: role.to_string(),
        worktree: false,
        prompt: Some(prompt.to_string()),
        model: None,
        effort: None,
    };
    BTreeMap::from([
        (
            "coord-review".to_string(),
            PlaybookConfig {
                description: tr!("協調者拆解任務，完成後由審查者把關"),
                enabled: None,
                sessions: vec![
                    member(
                        "coord",
                        "claude",
                        "coordinator",
                        "請協調團隊完成以下目標：{{goal}}",
                    ),
                    member(
                        "reviewer",
                        "codex",
                        "reviewer",
                        "請審查以下目標的實作成果並列出問題：{{goal}}",
                    ),
                ],
            },
        ),
        (
            "tdd-pair".to_string(),
            PlaybookConfig {
                description: tr!("測試與實作配對協作：先寫失敗測試，再讓它通過"),
                enabled: None,
                sessions: vec![
                    member(
                        "coord",
                        "claude",
                        "coordinator",
                        "請協調測試與實作工程師完成以下目標：{{goal}}",
                    ),
                    member(
                        "test",
                        "opencode",
                        "worker",
                        "先針對以下目標撰寫會失敗的測試：{{goal}}",
                    ),
                    member(
                        "impl",
                        "claude",
                        "worker",
                        "請實作以下目標並讓所有測試通過：{{goal}}",
                    ),
                ],
            },
        ),
        (
            "dual-review".to_string(),
            PlaybookConfig {
                description: tr!("兩個不同 agent 平行審查同一份變更"),
                enabled: None,
                sessions: vec![
                    member(
                        "reviewer-a",
                        "claude",
                        "reviewer",
                        "請審查以下變更的正確性與邊界情況：{{goal}}",
                    ),
                    member(
                        "reviewer-b",
                        "codex",
                        "reviewer",
                        "請從安全、效能與可維護性角度審查以下變更：{{goal}}",
                    ),
                ],
            },
        ),
    ])
}

/// Test-only overrides of the cross-host tuning constants (never read from config files).
#[cfg(test)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LimitOverrides {
    pub max_hops: Option<u32>,
    pub rate_limit_per_min: Option<u32>,
    pub max_transfer_bytes: Option<u64>,
    pub staging_cap_bytes: Option<u64>,
    pub staging_dir: Option<String>,
    pub xfer_retry_attempts: Option<u32>,
}

/// Cross-host collaboration settings (`[cross_host]`). Global config only.
///
/// Only hosts paired with this machine (`[hosts]`) may send requests; the receiving user is asked
/// when a project name is ambiguous.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct CrossHostCfg {
    /// Most scratch sessions running at once (default 4).
    pub scratch_max_sessions: Option<usize>,
    /// Disk space all scratch directories may use, in MB (default 2048).
    pub scratch_max_mb: Option<u64>,
    /// Hours an ended scratch session is kept before it is purged (default 24).
    pub scratch_ttl_hours: Option<u64>,
    /// This daemon's own name as seen by paired hosts; falls back to the machine host name.
    pub host_name: Option<String>,
    /// Test-only limit overrides; production always uses the constants on this type.
    #[cfg(test)]
    #[serde(skip)]
    pub(crate) limits: LimitOverrides,
    /// Receive side: whether unauthenticated remote connections may start PAKE pairing
    /// (default true; only reachable while a listen address is open, T162).
    pub allow_unauthenticated_pairing: Option<bool>,
}

impl CrossHostCfg {
    pub fn allow_unauthenticated_pairing(&self) -> bool {
        self.allow_unauthenticated_pairing.unwrap_or(true)
    }

    /// Largest single bundle transfer in bytes, checked by the sender before starting.
    pub const MAX_TRANSFER_BYTES: u64 = 500 * 1024 * 1024;
    /// Receiver staging capacity in bytes across all in-progress transfers.
    pub const STAGING_CAP_BYTES: u64 = 2 * 1024 * 1024 * 1024;
    /// Automatic retry rounds before a transfer is marked failed; then resume manually.
    pub const XFER_RETRY_ATTEMPTS: u32 = 5;
    /// Hours without progress before staged data is purged.
    pub const STAGING_TTL_HOURS: u64 = 24;
    /// Maximum hop count of a relayed message before it is dropped as a loop.
    pub const MAX_HOPS: u32 = 4;
    /// Per-remote cap on cross-host messages per minute, applied on send and receive.
    pub const RATE_LIMIT_PER_MIN: u32 = 30;
    pub const DEFAULT_SCRATCH_MAX_SESSIONS: usize = 4;
    pub const DEFAULT_SCRATCH_MAX_MB: u64 = 2048;
    pub const DEFAULT_SCRATCH_TTL_HOURS: u64 = 24;

    /// Most scratch sessions running at once.
    pub fn scratch_max_sessions(&self) -> usize {
        self.scratch_max_sessions
            .unwrap_or(Self::DEFAULT_SCRATCH_MAX_SESSIONS)
    }

    /// Disk space all scratch directories may use, in MB.
    pub fn scratch_max_mb(&self) -> u64 {
        self.scratch_max_mb.unwrap_or(Self::DEFAULT_SCRATCH_MAX_MB)
    }

    /// Hours an ended scratch session is kept.
    pub fn scratch_ttl_hours(&self) -> u64 {
        self.scratch_ttl_hours
            .unwrap_or(Self::DEFAULT_SCRATCH_TTL_HOURS)
    }

    pub fn max_transfer_bytes(&self) -> u64 {
        #[cfg(test)]
        if let Some(v) = self.limits.max_transfer_bytes {
            return v;
        }
        Self::MAX_TRANSFER_BYTES
    }

    pub fn staging_cap_bytes(&self) -> u64 {
        #[cfg(test)]
        if let Some(v) = self.limits.staging_cap_bytes {
            return v;
        }
        Self::STAGING_CAP_BYTES
    }

    pub fn xfer_retry_attempts(&self) -> u32 {
        #[cfg(test)]
        if let Some(v) = self.limits.xfer_retry_attempts {
            return v.max(1);
        }
        Self::XFER_RETRY_ATTEMPTS
    }

    pub fn staging_ttl_hours(&self) -> u64 {
        Self::STAGING_TTL_HOURS
    }

    /// Staging root for bundle chunks: `<state dir>/xfer`.
    pub fn staging_dir(&self) -> std::path::PathBuf {
        #[cfg(test)]
        if let Some(d) = &self.limits.staging_dir {
            return std::path::PathBuf::from(d);
        }
        crate::state_dir().join("xfer")
    }

    /// Permission policy ceiling of remotely spawned workers; `bypass` is never allowed.
    pub const MAX_SPAWN_PERMISSION: PermissionPolicy = PermissionPolicy::Auto;

    pub fn max_hops(&self) -> u32 {
        #[cfg(test)]
        if let Some(v) = self.limits.max_hops {
            return v;
        }
        Self::MAX_HOPS
    }

    pub fn rate_limit_per_min(&self) -> u32 {
        #[cfg(test)]
        if let Some(v) = self.limits.rate_limit_per_min {
            return v;
        }
        Self::RATE_LIMIT_PER_MIN
    }

    /// Name this daemon announces to peers: `[cross_host].host_name`, else the system host
    /// name made safe for pairing, else `local` (which pairing refuses).
    pub fn local_host_name(&self) -> String {
        self.host_name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .or_else(system_host_name)
            .unwrap_or_else(|| "local".to_string())
    }
}

/// The OS host name, sanitized for pairing. macOS and Windows have no `/etc/hostname`,
/// so fall back to `gethostname(2)` and then the usual environment variables.
fn system_host_name() -> Option<String> {
    let etc = std::fs::read_to_string("/etc/hostname").ok();
    let sys = || {
        nix::unistd::gethostname()
            .ok()
            .and_then(|n| n.into_string().ok())
    };
    let env = || {
        std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .ok()
    };
    [etc, sys(), env()]
        .into_iter()
        .flatten()
        .find_map(|raw| sanitize_host_name(&raw))
}

/// Maps a raw host name onto the pairing alphabet (`[A-Za-z0-9._-]`, at most 64 bytes, no
/// leading dot). Returns `None` when nothing usable is left or the result is `local`.
pub(crate) fn sanitize_host_name(raw: &str) -> Option<String> {
    let mapped: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let name: String = mapped
        .trim_start_matches('.')
        .trim_matches('-')
        .chars()
        .take(64)
        .collect();
    (!name.is_empty() && name != "local").then_some(name)
}

/// A paired host (`[hosts.<name>]`): the one record for both directions of a pairing. Its
/// identity is the pinned public key; forgetting the host deletes the record.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostCfg {
    /// `host:port` of its remote listener; empty when it has none, so it is reachable only over
    /// the connection it keeps open to this daemon.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub addr: String,
    /// The host's pinned Noise static key (base64); every connection to or from it is `IKpsk2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
    /// Path to the file holding the pairing token (permissions 0600 or 0400), the PSK of the
    /// `Noise_IKpsk2` handshake in both directions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_file: Option<String>,
    /// `false` keeps the record but neither dials the host nor accepts it.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Pairing time in milliseconds since the epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired_at: Option<u64>,
}

impl Default for HostCfg {
    fn default() -> Self {
        Self {
            addr: String::new(),
            public_key: None,
            token_file: None,
            enabled: true,
            paired_at: None,
        }
    }
}

impl HostCfg {
    /// Reads the pairing token from `token_file`.
    pub fn resolve_token(&self) -> Option<String> {
        let file = self.token_file.as_deref()?;
        crate::read_token_file(&expand_home(file)).ok()
    }
}

/// Remote TCP listener configuration (`[listen]`).
/// Loaded from global config only for security; repo config overrides are not accepted.
/// The `ertangle daemon --listen/--token-file/--insecure-listen-public` flags take precedence.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ListenCfg {
    pub enabled: Option<bool>,
    /// Listen address: `host:port` or `tailscale[:port]`.
    pub addr: Option<String>,
    /// Token file (permissions 0600 or 0400); defaults to `remote.token` when unset.
    pub token_file: Option<String>,
    /// Allow binding to non-loopback, non-Tailscale addresses (plaintext transport).
    pub allow_public: Option<bool>,
}

impl ListenCfg {
    /// Whether the config asks the daemon to open the remote TCP listener.
    pub fn is_enabled(&self) -> bool {
        match (self.enabled, self.addr.as_deref()) {
            (Some(false), _) => false,
            (_, Some(a)) => !a.trim().is_empty() && a != "off",
            (Some(true), None) => true,
            (None, None) => false,
        }
    }

    /// Address spec to hand to the listener resolver (defaults to `tailscale`, port 7420).
    pub fn resolved_addr(&self) -> String {
        match self.addr.as_deref().map(str::trim) {
            Some(a) if !a.is_empty() && a != "off" => a.to_string(),
            _ => "tailscale".to_string(),
        }
    }

    pub fn allow_public(&self) -> bool {
        self.allow_public.unwrap_or(false)
    }

    /// Token file path with a leading `~/` expanded.
    pub fn token_path(&self) -> Option<PathBuf> {
        self.token_file
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(expand_home)
    }
}

/// Expands a leading `~/` using `$HOME`; other paths are returned unchanged.
pub fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}

/// Checks a host name: usable as a TOML key and token file name, and not `local`.
pub fn validate_host_name(name: &str) -> Result<(), String> {
    let bad_char = |c: char| c.is_whitespace() || c == '/' || c == '\\';
    if name.is_empty() || name.starts_with('.') || name.chars().any(bad_char) || name == "local" {
        return Err(tr!(
            "名稱不可為空、不可包含空白或路徑分隔字元，也不可為 local"
        ));
    }
    Ok(())
}

/// Checks a `host:port` address; returns the message to show on error.
pub fn validate_addr(addr: &str) -> Result<(), String> {
    let port_ok = addr
        .rsplit_once(':')
        .is_some_and(|(h, p)| !h.is_empty() && p.parse::<u16>().is_ok());
    if !port_ok {
        return Err(tr!("位址格式應為 host:port"));
    }
    Ok(())
}

/// Writes `token` to a private `tokens/<name>.token` file (dir 0700, file 0600) next to the config
/// file at `config_path`, and returns its path.
pub fn write_remote_token_file(
    config_path: &Path,
    name: &str,
    token: &str,
) -> std::io::Result<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let dir = config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("tokens");
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let path = dir.join(format!("{name}.token"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)?;
    // `mode` only applies on creation; tighten a pre-existing file too.
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    writeln!(file, "{token}")?;
    Ok(path)
}

/// Web companion configuration (`[web]`).
/// Loaded from global config only for security; repo config overrides are not accepted.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct WebCfg {
    pub enabled: Option<bool>,
    pub addr: Option<String>,
    pub port: Option<u16>,
    /// Whether the Web server still accepts the long-lived remote token (default `true`).
    pub accept_master_token: Option<bool>,
}

impl WebCfg {
    pub fn is_enabled(&self) -> bool {
        match (self.enabled, self.addr.as_deref()) {
            (Some(false), _) => false,
            (Some(true), _) => true,
            (None, Some(a)) => !a.is_empty() && a != "off",
            (None, None) => false,
        }
    }

    /// Returns the configured port; if unset, parses from `addr` or defaults to 7421.
    pub fn resolved_port(&self) -> u16 {
        if let Some(p) = self.port {
            return p;
        }
        if let Some(a) = self.addr.as_deref() {
            if let Some((_, p_str)) = a.rsplit_once(':') {
                if let Ok(p) = p_str.parse::<u16>() {
                    return p;
                }
            } else if let Ok(p) = a.parse::<u16>() {
                return p;
            }
        }
        7421
    }

    pub fn resolved_addr(&self) -> String {
        let port = self.resolved_port();
        match self.addr.as_deref() {
            Some(a) if !a.is_empty() && a != "off" => {
                if a == "tailscale" {
                    if self.port.is_some() {
                        format!("tailscale:{port}")
                    } else {
                        "tailscale".to_string()
                    }
                } else if a.starts_with("tailscale:") {
                    if self.port.is_some() {
                        format!("tailscale:{port}")
                    } else {
                        a.to_string()
                    }
                } else if a.chars().all(|c| c.is_ascii_digit()) || a.starts_with(':') {
                    format!("tailscale:{port}")
                } else if let Some((host, _)) = a.rsplit_once(':') {
                    if self.port.is_some() {
                        format!("{host}:{port}")
                    } else {
                        a.to_string()
                    }
                } else {
                    format!("{a}:{port}")
                }
            }
            _ => {
                if self.port.is_some() {
                    format!("tailscale:{port}")
                } else {
                    "tailscale".to_string()
                }
            }
        }
    }
}

/// Outer OS sandbox settings (`[sandbox]`); loaded from global config only for security.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SandboxCfg {
    /// Outer OS sandbox mode: `"off"` (default), `"workspace_write"`, or `"read_only"`.
    pub mode: Option<String>,
    /// Whether network access is permitted inside the sandbox (default `true`).
    pub allow_network: Option<bool>,
    /// Additional host paths to mount read-write inside the sandbox.
    pub extra_rw_paths: Vec<String>,
}

impl SandboxCfg {
    /// Effective outer sandbox mode (defaults to `Off`).
    pub fn mode(&self) -> ertangle_adapter::sandbox::OuterSandboxMode {
        self.mode
            .as_deref()
            .and_then(ertangle_adapter::sandbox::OuterSandboxMode::parse)
            .unwrap_or_default()
    }

    /// Whether network access is permitted inside the sandbox (defaults to `true`).
    pub fn allow_network(&self) -> bool {
        self.allow_network.unwrap_or(true)
    }
}

/// Session retention settings (`[sessions]`).
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SessionsCfg {
    /// Maximum archived sessions kept for `:resume` browsing (default 100).
    pub archive_max: Option<usize>,
    /// Archived sessions older than this many days (since they ended) are dropped (default 30).
    pub archive_max_days: Option<u64>,
    /// Name sessions after their first prompt (default `true`).
    pub auto_title: Option<bool>,
    /// Suggest the next prompt in an empty input (default `true`).
    pub prompt_suggestions: Option<bool>,
}

impl SessionsCfg {
    /// Whether unnamed sessions get a title.
    pub fn auto_title(&self) -> bool {
        self.auto_title.unwrap_or(true)
    }

    /// Whether the next prompt is suggested.
    pub fn prompt_suggestions(&self) -> bool {
        self.prompt_suggestions.unwrap_or(true)
    }

    /// Effective archive count limit.
    pub fn archive_max(&self) -> usize {
        self.archive_max
            .unwrap_or(ertangle_core::ARCHIVED_SESSIONS_CAP)
    }

    /// Effective archive age limit in days.
    pub fn archive_max_days(&self) -> u64 {
        self.archive_max_days
            .unwrap_or(ertangle_core::ARCHIVED_MAX_DAYS)
    }
}

/// Auto-compact configuration (`[auto_compact]`); loaded from global config and overridable per project.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AutoCompactCfg {
    /// Whether to automatically send `/compact` to idle sessions when context usage exceeds threshold (default `true`).
    pub enabled: Option<bool>,
    /// Trigger threshold: context usage as a percentage of window size (default 80, clamped to `10..=95`).
    pub threshold_percent: Option<u8>,
    /// Absolute token cap: triggers auto-compact when context usage reaches this count even on large-window models
    /// (default `0` = disabled, percentage-only; non-zero values are clamped to `>= 20_000`).
    pub max_tokens: Option<u64>,
    /// Whether to also act mid-turn (default `true`): when a busy session crosses the threshold, ertangle asks the agent
    /// to checkpoint and end its turn, then compacts at idle and resumes it automatically.
    pub mid_turn: Option<bool>,
    /// Optional warm idle auto-compact delay in minutes (`0` = disabled; non-zero clamped to `5..=58`, below the 60-minute cache TTL).
    pub idle_minutes: Option<u64>,
    /// Minimum context tokens required before warm idle auto-compact triggers (default `150_000`, clamped to `>= 20_000`).
    pub idle_min_tokens: Option<u64>,
    /// Roles eligible for warm idle auto-compact (default `[Role::Coordinator]`).
    pub idle_roles: Option<Vec<ertangle_core::Role>>,
    /// Minimum context tokens before showing the cold-cache hint in TUI and web UI
    /// (default `150_000`, clamped to `>= 20_000`).
    pub cold_hint_min_tokens: Option<u64>,
}

/// Default auto-compact threshold (percentage).
pub const AUTO_COMPACT_DEFAULT_PERCENT: u8 = 80;
/// Default auto-compact absolute token cap (`0` disables the cap, using percentage only).
pub const AUTO_COMPACT_DEFAULT_MAX_TOKENS: u64 = 0;
/// Minimum auto-compact absolute token cap (prevents compacting every turn).
pub const AUTO_COMPACT_MIN_MAX_TOKENS: u64 = 20_000;
/// Minimum warm idle auto-compact delay in minutes when enabled.
pub const AUTO_COMPACT_MIN_IDLE_MINUTES: u64 = 5;
/// Maximum warm idle auto-compact delay in minutes (`58`: the sweep runs every 60 s, so two minutes
/// before `CACHE_COLD_TTL_MS` guarantee one run while the cache is warm).
pub const AUTO_COMPACT_MAX_IDLE_MINUTES: u64 =
    (ertangle_core::CACHE_COLD_TTL_MS / 60_000).saturating_sub(2);
/// Default minimum context tokens for warm idle auto-compact.
pub const AUTO_COMPACT_DEFAULT_IDLE_MIN_TOKENS: u64 = 150_000;

impl AutoCompactCfg {
    pub fn enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    /// Effective threshold; out-of-range values are clamped to `10..=95` to avoid compacting every turn or never triggering.
    pub fn threshold_percent(&self) -> u8 {
        self.threshold_percent
            .unwrap_or(AUTO_COMPACT_DEFAULT_PERCENT)
            .clamp(10, 95)
    }

    /// Effective absolute token cap; `None` or `Some(0)` disables the cap (`None`), otherwise clamps to `>= 20_000`.
    pub fn max_tokens(&self) -> Option<u64> {
        match self.max_tokens.unwrap_or(AUTO_COMPACT_DEFAULT_MAX_TOKENS) {
            0 => None,
            n => Some(n.max(AUTO_COMPACT_MIN_MAX_TOKENS)),
        }
    }

    /// Whether the mid-turn checkpoint → compact → resume flow is enabled (default `true`).
    pub fn mid_turn(&self) -> bool {
        self.mid_turn.unwrap_or(true)
    }

    /// Warm idle auto-compact delay in minutes (`None` when disabled, otherwise clamped to `5..=58`
    /// so values at or above `CACHE_COLD_TTL_MS` still leave a warm window to fire).
    pub fn idle_minutes(&self) -> Option<u64> {
        match self.idle_minutes.unwrap_or(0) {
            0 => None,
            m => Some(m.clamp(AUTO_COMPACT_MIN_IDLE_MINUTES, AUTO_COMPACT_MAX_IDLE_MINUTES)),
        }
    }

    /// Minimum context tokens required for warm idle auto-compact (default `150_000`, clamped to `>= 20_000`).
    pub fn idle_min_tokens(&self) -> u64 {
        self.idle_min_tokens
            .unwrap_or(AUTO_COMPACT_DEFAULT_IDLE_MIN_TOKENS)
            .max(AUTO_COMPACT_MIN_MAX_TOKENS)
    }

    /// Minimum context tokens before showing the cold-cache hint (default `150_000`, clamped to `>= 20_000`).
    pub fn cold_hint_min_tokens(&self) -> u64 {
        self.cold_hint_min_tokens
            .unwrap_or(ertangle_core::CACHE_COLD_MIN_TOKENS)
            .max(AUTO_COMPACT_MIN_MAX_TOKENS)
    }

    /// Whether warm idle auto-compact applies to `role` (defaults to `Coordinator` only).
    pub fn idle_applies_to(&self, role: &ertangle_core::Role) -> bool {
        match &self.idle_roles {
            Some(roles) => roles.contains(role),
            None => *role == ertangle_core::Role::Coordinator,
        }
    }
}

/// Git and worktree configuration (`[git]`).
/// `pre_merge_command` is loaded from global config only for security; `merge_strategy` can be overridden by repo config.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct GitCfg {
    /// Verification command run before merging (e.g. `"cargo test"`). Non-zero exit aborts the merge.
    pub pre_merge_command: Option<String>,
    /// Default strategy for worktree merge; overridden when explicitly specified via CLI/TUI/MCP.
    pub merge_strategy: Option<MergeStrategy>,
    /// Automatically verify and merge worker worktree branches when their task completes (default false).
    pub auto_merge_queue: Option<bool>,
    /// Whether a conflicting MCP/CLI merge resolves or hands off the conflict (default true).
    pub auto_resolve_conflicts: Option<bool>,
}

impl GitCfg {
    /// Explicit override takes precedence, then global config, falling back to `Merge`.
    pub fn merge_strategy(&self, explicit: Option<MergeStrategy>) -> MergeStrategy {
        explicit.or(self.merge_strategy).unwrap_or_default()
    }

    pub fn auto_merge_queue(&self) -> bool {
        self.auto_merge_queue.unwrap_or(false)
    }

    pub fn auto_resolve_conflicts(&self) -> bool {
        self.auto_resolve_conflicts.unwrap_or(true)
    }
}

/// When automatic code review is triggered (`[review] mode`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewMode {
    /// No automatic review; a manual `review` status only notifies a live Reviewer.
    #[default]
    Off,
    /// Review when a task transitions to `review`.
    OnReview,
    /// Intercept `done` transitions of tasks with a non-empty diff until approved.
    OnTaskDone,
    /// Advisory review whenever a turn ends with new git changes.
    OnTurnWithDiff,
}

impl ReviewMode {
    /// Config string of this mode.
    pub fn id(self) -> &'static str {
        match self {
            ReviewMode::Off => "off",
            ReviewMode::OnReview => "on_review",
            ReviewMode::OnTaskDone => "on_task_done",
            ReviewMode::OnTurnWithDiff => "on_turn_with_diff",
        }
    }

    /// Parses a config string; `None` for unknown values.
    pub fn parse(s: &str) -> Option<ReviewMode> {
        Some(match s.trim() {
            "off" => ReviewMode::Off,
            "on_review" => ReviewMode::OnReview,
            "on_task_done" => ReviewMode::OnTaskDone,
            "on_turn_with_diff" => ReviewMode::OnTurnWithDiff,
            _ => return None,
        })
    }
}

/// Default cap of `request_changes` rework cycles.
pub const REVIEW_DEFAULT_MAX_ROUNDS: u32 = 2;

/// Advisory review suggestion thresholds (`[review.suggest]`).
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ReviewSuggestCfg {
    /// Minimum added + removed lines across non-generated files to suggest a review (`0` or unset = off).
    pub min_lines: Option<usize>,
    /// Repo-relative globs that suggest a review when any changed file matches.
    pub paths: Option<Vec<String>>,
}

impl ReviewSuggestCfg {
    /// Minimum changed lines threshold (`0` = disabled).
    pub fn min_lines(&self) -> usize {
        self.min_lines.unwrap_or(0)
    }

    /// Configured repo-relative glob patterns.
    pub fn paths(&self) -> &[String] {
        self.paths.as_deref().unwrap_or_default()
    }

    /// Overrides fields set by repo config.
    fn merge_local(&mut self, local: ReviewSuggestCfg) {
        self.min_lines = local.min_lines.or(self.min_lines);
        if local.paths.is_some() {
            self.paths = local.paths;
        }
    }
}

/// Automatic code review (`[review]`).
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ReviewCfg {
    pub mode: Option<ReviewMode>,
    /// Spawn an ephemeral Reviewer when none is live in the project (default `true`).
    pub spawn_if_missing: Option<bool>,
    /// Archive daemon-spawned Reviewers after their verdict (default `true`).
    pub auto_archive_ephemeral: Option<bool>,
    /// Run auto-spawned Reviewers in a read-only OS sandbox (default `true`; repo config cannot weaken it).
    pub read_only_sandbox: Option<bool>,
    /// Require approval before the auto-merge queue merges (default `true`).
    pub gate_merge: Option<bool>,
    /// Max `request_changes` rework cycles (default 2, clamped to `1..=5`).
    pub max_rounds: Option<u32>,
    /// Prefer a different `AgentKind` than the diff author for auto-review (default `true`).
    pub prefer_different_agent: Option<bool>,
    /// Review focus hints passed to the Reviewer.
    pub focus: Option<Vec<String>>,
    /// Advisory review suggestion thresholds (`[review.suggest]`).
    pub suggest: ReviewSuggestCfg,
}

impl ReviewCfg {
    pub fn mode(&self) -> ReviewMode {
        self.mode.unwrap_or_default()
    }

    pub fn spawn_if_missing(&self) -> bool {
        self.spawn_if_missing.unwrap_or(true)
    }

    pub fn auto_archive_ephemeral(&self) -> bool {
        self.auto_archive_ephemeral.unwrap_or(true)
    }

    pub fn read_only_sandbox(&self) -> bool {
        self.read_only_sandbox.unwrap_or(true)
    }

    pub fn gate_merge(&self) -> bool {
        self.gate_merge.unwrap_or(true)
    }

    pub fn max_rounds(&self) -> u32 {
        self.max_rounds
            .unwrap_or(REVIEW_DEFAULT_MAX_ROUNDS)
            .clamp(1, 5)
    }

    pub fn prefer_different_agent(&self) -> bool {
        self.prefer_different_agent.unwrap_or(true)
    }

    pub fn focus(&self) -> &[String] {
        self.focus.as_deref().unwrap_or_default()
    }

    /// Overrides fields set by repo config. `read_only_sandbox` can only be tightened.
    fn merge_local(&mut self, local: ReviewCfg) {
        self.mode = local.mode.or(self.mode);
        self.spawn_if_missing = local.spawn_if_missing.or(self.spawn_if_missing);
        self.auto_archive_ephemeral = local.auto_archive_ephemeral.or(self.auto_archive_ephemeral);
        if local.read_only_sandbox == Some(true) {
            self.read_only_sandbox = Some(true);
        }
        self.gate_merge = local.gate_merge.or(self.gate_merge);
        self.max_rounds = local.max_rounds.or(self.max_rounds);
        self.prefer_different_agent = local.prefer_different_agent.or(self.prefer_different_agent);
        if local.focus.is_some() {
            self.focus = local.focus;
        }
        self.suggest.merge_local(local.suggest);
    }
}

/// OS-level power configuration (`[power]`); loaded from global config only for security.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PowerCfg {
    /// Prevent system idle sleep while the daemon is running (default `false`).
    pub keep_awake: Option<bool>,
}

impl PowerCfg {
    /// Whether keep-awake is enabled; defaults to `false` when unset.
    pub fn keep_awake(&self) -> bool {
        self.keep_awake.unwrap_or(false)
    }
}

/// The new version check (`[update]`); global config only.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct UpdateCfg {
    /// Whether an open TUI looks for new releases (default `true`).
    pub check: Option<bool>,
}

impl UpdateCfg {
    /// Whether the check is on; defaults to `true` when unset.
    pub fn check(&self) -> bool {
        self.check.unwrap_or(true)
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub limits: LimitsCfg,
    pub handoff: HandoffCfg,
    pub collab: CollabCfg,
    pub agent_spawn: AgentSpawnCfg,
    pub defaults: Defaults,
    pub agents: BTreeMap<String, AgentCfg>,
    pub roles: BTreeMap<String, RoleCfg>,
    pub tui: TuiCfg,
    /// Git and worktree config; loaded from global config only for security.
    pub git: GitCfg,
    /// Session retention (`[sessions]`); global config only.
    pub sessions: SessionsCfg,
    /// Auto-compact (`[auto_compact]`); loaded from global config only.
    pub auto_compact: AutoCompactCfg,
    /// Web companion config; loaded from global config only for security.
    pub web: WebCfg,
    /// Power config (`[power]`); loaded from global config only; repo config cannot enable keep-awake.
    pub power: PowerCfg,
    /// New version check (`[update]`); loaded from global config only.
    pub update: UpdateCfg,
    /// Remote TCP listener (`[listen]`); loaded from global config only for security.
    pub listen: ListenCfg,
    /// Paired hosts (`[hosts.<name>]`); loaded from global config only for security, repo
    /// overrides not accepted.
    pub hosts: BTreeMap<String, HostCfg>,
    /// Cross-host project mapping and receive allowlist (`[cross_host]`); global config only
    /// (`Config::layered` never copies it from repo config).
    pub cross_host: CrossHostCfg,
    /// User-defined multi-agent team templates; merged with built-in templates, overriding on name match.
    pub playbooks: BTreeMap<String, PlaybookConfig>,
    /// Outer OS sandbox settings (`[sandbox]`); loaded from global config only for security.
    pub sandbox: SandboxCfg,
    /// Automatic code review (`[review]`).
    #[serde(default)]
    pub review: ReviewCfg,
}

/// Resolved output ready to pass directly into `SessionSpec`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Resolved {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub bin: Option<String>,
    pub permission: PermissionPolicy,
    /// Cap when `parent` is set; `None` means no extra limit (still bounded by parent session).
    pub max_agent_permission: Option<PermissionPolicy>,
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    pub read_only: bool,
    pub sandbox: Option<String>,
    /// Per-session cost limit resolved from config (`roles.<role>.session_usd` > `limits.session_usd`).
    pub session_usd: Option<f64>,
}

fn kind_key(kind: &AgentKind) -> String {
    kind.id().to_string()
}

/// When layering, only allows lowering limits, never raising them (used for `limits` and repo `roles.<role>.session_usd`).
fn min_opt<T: PartialOrd + Copy>(global: Option<T>, local: Option<T>) -> Option<T> {
    match (global, local) {
        (Some(g), Some(l)) => Some(if l < g { l } else { g }),
        (Some(g), None) => Some(g),
        (None, Some(l)) => Some(l),
        (None, None) => None,
    }
}

/// Lowers a USD limit when layering repo config. A value that is not above `0` means no limit, so a
/// repo cannot use one to lift a limit, but may set a limit where there is none.
fn lower_usd(global: Option<f64>, local: Option<f64>) -> Option<f64> {
    let limits = |usd: &f64| *usd > 0.0;
    match (global.filter(limits), local.filter(limits)) {
        (Some(g), Some(l)) => Some(g.min(l)),
        (None, Some(l)) => Some(l),
        (_, None) => global,
    }
}

/// Lowers a token limit when layering repo config; `0` (disabled) counts as unlimited, so a repo
/// cannot use `0` to lift a limit, but may set any positive value under an unlimited one.
fn lower_tokens(global: Option<u64>, local: Option<u64>) -> Option<u64> {
    match (global, local) {
        (g, None | Some(0)) => g,
        (Some(g), Some(l)) if g > 0 => Some(g.min(l)),
        (_, Some(l)) => Some(l),
    }
}

/// Effective per-role token limits after layering `local` over `global` (repo may only lower).
fn layered_session_tokens(
    global: &Config,
    local_roles: &BTreeMap<String, RoleCfg>,
    local_limit: Option<u64>,
) -> Vec<(String, Option<u64>)> {
    let mut ids: std::collections::BTreeSet<&str> = global
        .roles
        .keys()
        .chain(local_roles.keys())
        .map(String::as_str)
        .collect();
    ids.insert(Role::Worker.id());
    ids.into_iter()
        .map(|id| {
            let local_role = local_roles.get(id).and_then(|r| r.session_tokens);
            let eff = lower_tokens(
                lower_tokens(global.configured_session_tokens(id), local_role),
                local_limit,
            );
            (id.to_string(), eff)
        })
        .collect()
}

/// Repo-level config path: prefers `.ertangle/<name>`, falling back to legacy `.termade/<name>` if absent (read-only, no migration; compatibility layer retained until v1.0).
pub(crate) fn repo_local_file(cwd: &Path, name: &str) -> PathBuf {
    let new = cwd.join(".ertangle").join(name);
    if new.exists() {
        return new;
    }
    let legacy = cwd.join(".termade").join(name);
    if legacy.exists() {
        legacy
    } else {
        new
    }
}

pub fn repo_config_path(cwd: &Path) -> PathBuf {
    repo_local_file(cwd, "config.toml")
}

impl Config {
    /// Effective coordinator delegation strategy (`balanced` when unset).
    pub fn delegation_mode(&self) -> DelegationMode {
        self.collab.delegation.unwrap_or_default()
    }

    pub fn parse(src: &str) -> Result<Config, toml::de::Error> {
        toml::from_str(src)
    }

    /// Reads a single file; returns empty config if missing, logs a warning and returns empty on parse error.
    pub fn load_file(path: &Path) -> Config {
        let Ok(src) = std::fs::read_to_string(path) else {
            return Config::default();
        };
        match Config::parse(&src) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("設定檔 {path:?} 格式錯誤，已忽略：{e}");
                Config::default()
            }
        }
    }

    /// Global config overridden field-by-field by the config of a trusted project. Use
    /// [`Config::layered_for`], which also handles projects that are not trusted.
    pub(crate) fn layered(global: Config, local: Config) -> Config {
        let mut out = global;
        if local.defaults.agent.is_some() {
            out.defaults.agent = local.defaults.agent;
        }
        if local.defaults.role.is_some() {
            out.defaults.role = local.defaults.role;
        }
        if local.defaults.permission.is_some() {
            out.defaults.permission = local.defaults.permission;
        }
        if local.defaults.max_agent_permission.is_some() {
            out.defaults.max_agent_permission = local.defaults.max_agent_permission;
        }
        if !local.defaults.worker_order.is_empty() {
            out.defaults.worker_order = local.defaults.worker_order;
        }
        for (k, v) in local.agents {
            let e = out.agents.entry(k).or_default();
            if v.bin.is_some() {
                e.bin = v.bin;
            }
            if v.model.is_some() {
                e.model = v.model;
            }
            if !v.args.is_empty() {
                e.args = v.args;
            }
            e.env.extend(v.env);
            if v.effort.is_some() {
                e.effort = v.effort;
            }
            if !v.models.is_empty() {
                e.models = v.models;
            }
            if !v.allowed_tools.is_empty() {
                e.allowed_tools = v.allowed_tools;
            }
            if !v.disallowed_tools.is_empty() {
                e.disallowed_tools = v.disallowed_tools;
            }
            if v.sandbox.is_some() {
                e.sandbox = v.sandbox;
            }
        }
        let global_session_usd = out.limits.session_usd;
        let role_session_tokens =
            layered_session_tokens(&out, &local.roles, local.limits.session_tokens);
        out.limits.session_usd = lower_usd(out.limits.session_usd, local.limits.session_usd);
        out.limits.session_tokens =
            lower_tokens(out.limits.session_tokens, local.limits.session_tokens);
        out.limits.tree_usd = lower_usd(out.limits.tree_usd, local.limits.tree_usd);
        out.limits.max_children = min_opt(out.limits.max_children, local.limits.max_children);
        out.limits.max_depth = min_opt(out.limits.max_depth, local.limits.max_depth);
        out.limits.warn_percent = min_opt(out.limits.warn_percent, local.limits.warn_percent);

        for (k, v) in local.roles {
            let e = out.roles.entry(k).or_default();
            if let Some(agent) = v.agent {
                // A model belongs to its agent, so another agent does not inherit it. One set
                // without an agent applies to any.
                if e.agent
                    .as_deref()
                    .is_some_and(|a| AgentKind::parse(a) != AgentKind::parse(&agent))
                {
                    e.model = None;
                }
                e.agent = Some(agent);
            }
            if v.model.is_some() {
                e.model = v.model;
            }
            if v.permission.is_some() {
                e.permission = v.permission;
            }
            if v.read_only.is_some() {
                e.read_only = v.read_only;
            }
            if v.effort.is_some() {
                e.effort = v.effort;
            }
            if v.instructions.is_some() {
                e.instructions = v.instructions;
            }
            if v.session_usd.is_some() {
                let cap = e.session_usd.or(global_session_usd);
                e.session_usd = lower_usd(cap, v.session_usd);
            }
            if v.auto_compact_max_tokens.is_some() {
                e.auto_compact_max_tokens = v.auto_compact_max_tokens;
            }
            // `allowed_models` and `blocked_models` are global-only: repo config is untrusted
            // and must not relax or alter model guardrails.
        }
        if local.limits.session_usd.is_some() {
            for r in out.roles.values_mut() {
                if r.session_usd.is_some() {
                    r.session_usd = lower_usd(r.session_usd, local.limits.session_usd);
                }
            }
        }
        for (id, eff) in role_session_tokens {
            if out.configured_session_tokens(&id) != eff {
                out.roles.entry(id).or_default().session_tokens = eff;
            }
        }
        if local.collab.instructions.is_some() {
            out.collab.instructions = local.collab.instructions;
        }
        if local.collab.delegation.is_some() {
            out.collab.delegation = local.collab.delegation;
        }
        if local.collab.inject_skill.is_some() {
            out.collab.inject_skill = local.collab.inject_skill;
        }
        if local.collab.token_hints.is_some() {
            out.collab.token_hints = local.collab.token_hints;
        }
        if local.collab.extra.is_some() {
            out.collab.extra = local.collab.extra;
        }
        if local.handoff.warn_percent.is_some() {
            out.handoff.warn_percent = local.handoff.warn_percent;
        }
        if local.handoff.auto.is_some() {
            out.handoff.auto = local.handoff.auto;
        }
        if !local.handoff.fallback.is_empty() {
            out.handoff.fallback = local.handoff.fallback;
        }
        if local.tui.layout.is_some() {
            out.tui.layout = local.tui.layout;
        }
        if local.tui.notify.is_some() {
            out.tui.notify = local.tui.notify;
        }
        // `notify_command` is global-only: repo config is untrusted and must not choose commands to execute.
        if local.tui.notify_min_turn_secs.is_some() {
            out.tui.notify_min_turn_secs = local.tui.notify_min_turn_secs;
        }
        if local.tui.prompt_times.is_some() {
            out.tui.prompt_times = local.tui.prompt_times;
        }
        if local.agent_spawn.shared_cargo_target.is_some() {
            out.agent_spawn.shared_cargo_target = local.agent_spawn.shared_cargo_target;
        }
        if local.agent_spawn.shared_worktree_deps.is_some() {
            out.agent_spawn.shared_worktree_deps = local.agent_spawn.shared_worktree_deps;
        }
        for p in local.agent_spawn.symlink_paths {
            if !out.agent_spawn.symlink_paths.contains(&p) {
                out.agent_spawn.symlink_paths.push(p);
            }
        }
        if local.auto_compact.enabled.is_some() {
            out.auto_compact.enabled = local.auto_compact.enabled;
        }
        if local.auto_compact.threshold_percent.is_some() {
            out.auto_compact.threshold_percent = local.auto_compact.threshold_percent;
        }
        if local.auto_compact.max_tokens.is_some() {
            out.auto_compact.max_tokens = local.auto_compact.max_tokens;
        }
        if local.auto_compact.mid_turn.is_some() {
            out.auto_compact.mid_turn = local.auto_compact.mid_turn;
        }
        if local.auto_compact.idle_minutes.is_some() {
            out.auto_compact.idle_minutes = local.auto_compact.idle_minutes;
        }
        if local.auto_compact.idle_min_tokens.is_some() {
            out.auto_compact.idle_min_tokens = local.auto_compact.idle_min_tokens;
        }
        if local.auto_compact.idle_roles.is_some() {
            out.auto_compact.idle_roles = local.auto_compact.idle_roles.clone();
        }
        if local.auto_compact.cold_hint_min_tokens.is_some() {
            out.auto_compact.cold_hint_min_tokens = local.auto_compact.cold_hint_min_tokens;
        }
        // `pre_merge_command` is global-only: repo config is untrusted and must not choose shell commands to execute.
        if local.git.merge_strategy.is_some() {
            out.git.merge_strategy = local.git.merge_strategy;
        }
        if local.git.auto_merge_queue.is_some() {
            out.git.auto_merge_queue = local.git.auto_merge_queue;
        }
        if local.git.auto_resolve_conflicts.is_some() {
            out.git.auto_resolve_conflicts = local.git.auto_resolve_conflicts;
        }
        out.review.merge_local(local.review);
        for (name, pb) in local.playbooks {
            out.playbooks.entry(name).or_default().apply(&pb);
        }
        // `defaults.trusted_projects` is global-only: a repo must not trust itself.
        // `update` is global-only: a repo must not turn the user's update check on or off.
        // `power` is global-only: a cloned repo must not keep the user's machine awake all night.
        // `sandbox` is global-only: repo config is untrusted and must not weaken or override OS sandboxing.
        out
    }

    /// Merged built-in and user-defined templates; templates with `enabled = false` are removed.
    pub fn playbooks(&self) -> BTreeMap<String, PlaybookConfig> {
        let mut out = self.all_playbooks();
        out.retain(|_, pb| pb.is_enabled());
        out
    }

    /// Like [`Config::playbooks`], with the disabled templates, so that they can be enabled again.
    pub fn all_playbooks(&self) -> BTreeMap<String, PlaybookConfig> {
        let mut out = builtin_playbooks();
        for (name, pb) in &self.playbooks {
            out.entry(name.clone()).or_default().apply(pb);
        }
        out
    }

    /// Expands template `name` into a list of `SpawnRequest`s: the first is the main session (coordinator,
    /// or the first member with `role == coordinator`), and the caller should set `parent` of remaining members
    /// to the main session. `{{goal}}` is substituted with `goal`.
    pub fn playbook_spawns(&self, name: &str, goal: &str) -> Result<Vec<SpawnRequest>, String> {
        let goal = goal.trim();
        if goal.is_empty() {
            return Err(tr!("目標需求不可為空"));
        }
        let pbs = self.playbooks();
        let pb = pbs.get(name).ok_or_else(|| {
            let list = pbs.keys().cloned().collect::<Vec<_>>().join(", ");
            tr!(
                "未知的 playbook：{name} (可用：{list})",
                name = name,
                list = list
            )
        })?;
        if pb.sessions.is_empty() {
            return Err(tr!("playbook {name} 沒有成員", name = name));
        }
        let coordinator = pb
            .sessions
            .iter()
            .position(|m| Role::parse(&m.role) == Role::Coordinator)
            .unwrap_or(0);
        let mut ordered: Vec<&PlaybookMember> = Vec::with_capacity(pb.sessions.len());
        if let Some(coord_member) = pb.sessions.get(coordinator).or_else(|| pb.sessions.first()) {
            ordered.push(coord_member);
        }
        ordered.extend(
            pb.sessions
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != coordinator)
                .map(|(_, m)| m),
        );

        ordered
            .into_iter()
            .map(|m| {
                let kind = AgentKind::parse(&m.kind)
                    .ok_or_else(|| tr!("未知的 agent：{k}", k = m.kind))?;
                let role = Role::parse(&m.role);
                let label = if m.label.is_empty() {
                    format!("{name}/{}", role.id())
                } else {
                    format!("{name}/{}", m.label)
                };
                let prompt = m
                    .prompt
                    .as_deref()
                    .unwrap_or("{{goal}}")
                    .replace("{{goal}}", goal);
                Ok(SpawnRequest {
                    kind: Some(kind),
                    cwd: None,
                    label: Some(label),
                    role: Some(role),
                    prompt: Some(prompt),
                    worktree: m.worktree,
                    transport: Default::default(),
                    permission: None,
                    parent: None,
                    model: m.model.clone(),
                    effort: m.effort.clone(),
                    attachments: Vec::new(),
                    inherit_from: None,
                    scratch: false,
                    args: Vec::new(),
                    budget_usd: None,
                    channels: Vec::new(),
                    project: None,
                })
            })
            .collect()
    }

    /// Writes a single config value to `path` (creating if missing): `table` is the table path (e.g. `["agents","claude"]`),
    /// and an empty string value deletes the key. Re-serializes as TOML, so comments in the file are not preserved.
    pub fn set_value(path: &Path, table: &[&str], key: &str, value: &str) -> anyhow::Result<()> {
        let v = (!value.is_empty()).then(|| toml::Value::String(value.to_string()));
        Config::set_toml(path, table, key, v)
    }

    /// Like `set_value`, but writes an arbitrary TOML value (bool, number, ...); `None` deletes the key.
    pub fn set_toml(
        path: &Path,
        table: &[&str],
        key: &str,
        value: Option<toml::Value>,
    ) -> anyhow::Result<()> {
        let mut root = read_for_edit(path)?;
        let cur = table_mut(&mut root, table)?;
        match value {
            Some(v) => {
                cur.insert(key.to_string(), v);
            }
            None => {
                cur.remove(key);
            }
        }
        write_toml_atomic(path, &root)
    }

    /// Sets `roles.<role>.agent` (`None` removes it) and drops the role's model, which belonged to
    /// the previous agent, in one write.
    pub fn set_role_agent(path: &Path, role: &str, agent: Option<&str>) -> anyhow::Result<()> {
        let agent = agent
            .map(|a| {
                AgentKind::parse(a).ok_or_else(|| {
                    anyhow::anyhow!(tr!(
                        "無效的設定值：{key} = {value}",
                        key = format!("roles.{role}.agent"),
                        value = a
                    ))
                })
            })
            .transpose()?;
        let mut root = read_for_edit(path)?;
        let cur = table_mut(&mut root, &["roles", role])?;
        match agent {
            Some(a) => cur.insert("agent".to_string(), toml::Value::String(a.id().to_string())),
            None => cur.remove("agent"),
        };
        cur.remove("model");
        write_toml_atomic(path, &root)
    }

    /// Writes `[hosts.<name>]` to the global config at `path`, replacing any previous record.
    /// Only the token *location* is stored (`token_file`), never the token itself.
    pub fn save_host(path: &Path, name: &str, cfg: &HostCfg) -> anyhow::Result<()> {
        validate_host_name(name).map_err(|e| anyhow::anyhow!(e))?;
        if !cfg.addr.is_empty() {
            validate_addr(&cfg.addr).map_err(|e| anyhow::anyhow!(e))?;
        }
        let mut entry = toml::Table::new();
        if !cfg.addr.is_empty() {
            entry.insert("addr".into(), toml::Value::String(cfg.addr.clone()));
        }
        for (key, val) in [
            ("public_key", &cfg.public_key),
            ("token_file", &cfg.token_file),
        ] {
            if let Some(v) = val.as_ref().filter(|v| !v.is_empty()) {
                entry.insert(key.into(), toml::Value::String(v.clone()));
            }
        }
        entry.insert("enabled".into(), toml::Value::Boolean(cfg.enabled));
        if let Some(at) = cfg.paired_at.and_then(|at| i64::try_from(at).ok()) {
            entry.insert("paired_at".into(), toml::Value::Integer(at));
        }
        Config::edit_hosts_table(path, |hosts| {
            hosts.insert(name.to_string(), toml::Value::Table(entry));
        })
    }

    /// The name of the host record that pins `key`.
    pub fn host_by_key(&self, key: &str) -> Option<&str> {
        self.hosts
            .iter()
            .find(|(_, h)| h.public_key.as_deref() == Some(key))
            .map(|(name, _)| name.as_str())
    }

    /// Removes `[hosts.<name>]` from the global config at `path`; returns whether it existed.
    pub fn remove_host(path: &Path, name: &str) -> anyhow::Result<bool> {
        let mut existed = false;
        Config::edit_hosts_table(path, |hosts| {
            existed = hosts.remove(name).is_some();
        })?;
        Ok(existed)
    }

    /// Sets `enabled` on `[hosts.<name>]` in `path`; returns whether the host existed.
    pub fn set_host_enabled(path: &Path, name: &str, enabled: bool) -> anyhow::Result<bool> {
        let mut found = false;
        Config::edit_hosts_table(path, |hosts| {
            if let Some(host) = hosts.get_mut(name).and_then(toml::Value::as_table_mut) {
                host.insert("enabled".into(), toml::Value::Boolean(enabled));
                found = true;
            }
        })?;
        Ok(found)
    }

    /// Read-modify-write the `[hosts]` table (atomic rename on write; the table is dropped when empty).
    fn edit_hosts_table(path: &Path, f: impl FnOnce(&mut toml::Table)) -> anyhow::Result<()> {
        let mut root: toml::Table = match std::fs::read_to_string(path) {
            Ok(src) => src.parse()?,
            Err(_) => toml::Table::new(),
        };
        let hosts = root
            .entry("hosts".to_string())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut()
            .ok_or_else(|| anyhow::anyhow!(tr!("`{t}` 不是表格", t = "hosts")))?;
        f(hosts);
        if hosts.is_empty() {
            root.remove("hosts");
        }
        write_toml_atomic(path, &root)
    }

    /// Forgets project `root` in the global config at `path`: removes it from `[tui].projects`,
    /// clears `[tui].last_project` if it matches, and (when `hide` is set) records it in
    /// `[tui].hidden_projects` so archived sessions do not bring it back into the project picker.
    pub fn forget_tui_project(path: &Path, root: &str, hide: bool) -> anyhow::Result<()> {
        Config::edit_tui_table(path, |tui| {
            edit_string_array(tui, "projects", |v| v.retain(|r| r != root));
            if tui.get("last_project").and_then(toml::Value::as_str) == Some(root) {
                tui.remove("last_project");
            }
            if hide {
                edit_string_array(tui, "hidden_projects", |v| {
                    if !v.iter().any(|r| r == root) {
                        v.push(root.to_string());
                    }
                });
            }
        })
    }

    /// Registers project `root` in the global config at `path`: un-hides it and, when `register`
    /// is set, appends it to `[tui].projects` (no duplicates).
    pub fn remember_tui_project(path: &Path, root: &str, register: bool) -> anyhow::Result<()> {
        Config::edit_tui_table(path, |tui| {
            edit_string_array(tui, "hidden_projects", |v| v.retain(|r| r != root));
            if register {
                edit_string_array(tui, "projects", |v| {
                    if !v.iter().any(|r| r == root) {
                        v.push(root.to_string());
                    }
                });
            }
        })
    }

    /// Persist `[tui].theme` (a built-in preset or external `themes/<name>.toml`) in the global config at `path`.
    pub fn set_tui_theme(path: &Path, theme: &str) -> anyhow::Result<()> {
        Config::edit_tui_table(path, |tui| {
            tui.insert("theme".to_string(), toml::Value::String(theme.to_string()));
        })
    }

    /// Directory holding external theme files (`<global config dir>/themes`).
    ///
    /// Returns `None` only when no config directory can be determined.
    pub fn themes_dir() -> Option<PathBuf> {
        Some(crate::config_dir().join("themes"))
    }

    /// Read-modify-write the `[tui]` table of the TOML file at `path` (atomic rename on write).
    fn edit_tui_table(path: &Path, f: impl FnOnce(&mut toml::Table)) -> anyhow::Result<()> {
        Config::edit_toml_table(path, "tui", f)
    }

    /// Records a successful pairing in `[hosts.<name>]`: the one record of that host, pointing
    /// at `token_file`, pinned to `public_key` and enabled again if it was disabled.
    pub fn set_host_paired(
        path: &Path,
        name: &str,
        addr: &str,
        token_file: &str,
        public_key: &str,
    ) -> anyhow::Result<HostCfg> {
        let cfg = HostCfg {
            addr: addr.to_string(),
            public_key: Some(public_key.to_string()),
            token_file: Some(token_file.to_string()),
            enabled: true,
            paired_at: Some(ertangle_core::now_millis()),
        };
        Config::save_host(path, name, &cfg)?;
        Ok(cfg)
    }

    /// Renames `[hosts.<old>]` to `[hosts.<new>]`, moving its token file along when pairing made it.
    pub fn rename_host(path: &Path, old: &str, new: &str) -> anyhow::Result<()> {
        validate_host_name(new).map_err(|e| anyhow::anyhow!(e))?;
        let mut root: toml::Table = std::fs::read_to_string(path)?.parse()?;
        let tokens = path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("tokens");
        let moved = {
            let hosts = root
                .get_mut("hosts")
                .and_then(toml::Value::as_table_mut)
                .ok_or_else(|| anyhow::anyhow!(tr!("沒有已配對的主機「{host}」", host = old)))?;
            if hosts.contains_key(new) {
                anyhow::bail!(tr!("名稱「{host}」已被使用", host = new));
            }
            let mut entry = hosts
                .remove(old)
                .ok_or_else(|| anyhow::anyhow!(tr!("沒有已配對的主機「{host}」", host = old)))?;
            let (old_file, new_file) = (
                tokens.join(format!("{old}.token")),
                tokens.join(format!("{new}.token")),
            );
            let moved = match entry.as_table_mut() {
                Some(t)
                    if t.get("token_file").and_then(toml::Value::as_str)
                        == Some(old_file.display().to_string().as_str()) =>
                {
                    t.insert(
                        "token_file".into(),
                        toml::Value::String(new_file.display().to_string()),
                    );
                    Some((old_file, new_file))
                }
                _ => None,
            };
            hosts.insert(new.to_string(), entry);
            moved
        };
        if let Some((from, to)) = moved {
            if from.exists() {
                std::fs::rename(from, to)?;
            }
        }
        write_toml_atomic(path, &root)
    }

    /// Read-modify-write `[<table>]` of the TOML file at `path` (atomic rename on write).
    fn edit_toml_table(
        path: &Path,
        table: &str,
        f: impl FnOnce(&mut toml::Table),
    ) -> anyhow::Result<()> {
        let mut root: toml::Table = match std::fs::read_to_string(path) {
            Ok(src) => src.parse()?,
            Err(_) => toml::Table::new(),
        };
        let table = root
            .entry(table.to_string())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut()
            .ok_or_else(|| anyhow::anyhow!(tr!("`{t}` 不是表格", t = table)))?;
        f(table);
        write_toml_atomic(path, &root)
    }

    /// Adds or removes one entry of the string list at `table[key]` in the file at `path`, and
    /// reports whether the list changed. An emptied list removes the key. A file that does not
    /// parse is left untouched.
    pub fn edit_list(
        path: &Path,
        table: &[&str],
        key: &str,
        edit: ListEdit<'_>,
    ) -> anyhow::Result<bool> {
        let mut root = read_for_edit(path)?;
        let cur = table_mut(&mut root, table)?;
        let mut changed = false;
        edit_string_array(cur, key, |values| match edit {
            ListEdit::Add(value) => {
                if !values.iter().any(|v| v == value) {
                    values.push(value.to_string());
                    changed = true;
                }
            }
            ListEdit::Remove(value) => {
                let before = values.len();
                values.retain(|v| v != value);
                changed = values.len() != before;
            }
        });
        if changed {
            write_toml_atomic(path, &root)?;
        }
        Ok(changed)
    }

    /// Validates and writes a `review.*`, `auto_compact.*` or `roles.<role>.*` key (an empty value deletes it).
    pub fn config_set(path: &Path, dotted_key: &str, value: &str) -> anyhow::Result<()> {
        let invalid = || {
            anyhow::anyhow!(tr!(
                "無效的設定值：{key} = {value}",
                key = dotted_key,
                value = value
            ))
        };
        let value = value.trim();
        if let Some(key) = dotted_key.strip_prefix("auto_compact.") {
            let parsed = if value.is_empty() {
                None
            } else {
                Some(match key {
                    "enabled" | "mid_turn" => {
                        let b: bool = value.parse().map_err(|_| invalid())?;
                        toml::Value::Boolean(b)
                    }
                    "threshold_percent" => {
                        let n: u8 = value.parse().map_err(|_| invalid())?;
                        if !(10..=95).contains(&n) {
                            return Err(invalid());
                        }
                        toml::Value::Integer(i64::from(n))
                    }
                    "max_tokens" => {
                        let n: u64 = value.parse().map_err(|_| invalid())?;
                        if n != 0 && n < AUTO_COMPACT_MIN_MAX_TOKENS {
                            return Err(invalid());
                        }
                        toml::Value::Integer(i64::try_from(n).map_err(|_| invalid())?)
                    }
                    "idle_minutes" => {
                        let n: u64 = value.parse().map_err(|_| invalid())?;
                        if n != 0
                            && !(AUTO_COMPACT_MIN_IDLE_MINUTES..=AUTO_COMPACT_MAX_IDLE_MINUTES)
                                .contains(&n)
                        {
                            return Err(invalid());
                        }
                        toml::Value::Integer(i64::try_from(n).map_err(|_| invalid())?)
                    }
                    "idle_min_tokens" | "cold_hint_min_tokens" => {
                        let n: u64 = value.parse().map_err(|_| invalid())?;
                        if n < AUTO_COMPACT_MIN_MAX_TOKENS {
                            return Err(invalid());
                        }
                        toml::Value::Integer(i64::try_from(n).map_err(|_| invalid())?)
                    }
                    "idle_roles" => match parse_string_list(value, &invalid)? {
                        toml::Value::Array(items) => toml::Value::Array(
                            items
                                .into_iter()
                                .map(|v| match v {
                                    toml::Value::String(s) => toml::Value::String(
                                        ertangle_core::Role::parse(&s).id().to_string(),
                                    ),
                                    other => other,
                                })
                                .collect(),
                        ),
                        other => other,
                    },
                    _ => return Err(invalid()),
                })
            };
            if !matches!(
                key,
                "enabled"
                    | "mid_turn"
                    | "threshold_percent"
                    | "max_tokens"
                    | "idle_minutes"
                    | "idle_min_tokens"
                    | "idle_roles"
                    | "cold_hint_min_tokens"
            ) {
                return Err(invalid());
            }
            return Config::set_toml(path, &["auto_compact"], key, parsed);
        }
        if let Some(rest) = dotted_key.strip_prefix("roles.") {
            let Some((role_str, key)) = rest.split_once('.') else {
                return Err(invalid());
            };
            let role_str = role_str.trim();
            if role_str.is_empty() || key.trim().is_empty() {
                return Err(invalid());
            }
            let role = Role::parse(role_str);
            let role_id = role.id();
            if !matches!(
                key,
                "agent"
                    | "model"
                    | "effort"
                    | "permission"
                    | "read_only"
                    | "auto_compact_max_tokens"
                    | "allowed_models"
                    | "blocked_models"
            ) {
                return Err(invalid());
            }
            let parsed = if value.is_empty() {
                None
            } else {
                Some(match key {
                    "agent" => toml::Value::String(
                        AgentKind::parse(value)
                            .ok_or_else(invalid)?
                            .id()
                            .to_string(),
                    ),
                    "model" => toml::Value::String(value.to_string()),
                    "effort" => {
                        if !ertangle_adapter::EFFORT_LEVELS.contains(&value) {
                            return Err(invalid());
                        }
                        toml::Value::String(value.to_string())
                    }
                    "permission" => toml::Value::String(
                        PermissionPolicy::parse(value)
                            .ok_or_else(invalid)?
                            .id()
                            .to_string(),
                    ),
                    "read_only" => toml::Value::Boolean(value.parse().map_err(|_| invalid())?),
                    "auto_compact_max_tokens" => {
                        let n: u64 = value.parse().map_err(|_| invalid())?;
                        if n != 0 && n < AUTO_COMPACT_MIN_MAX_TOKENS {
                            return Err(invalid());
                        }
                        toml::Value::Integer(i64::try_from(n).map_err(|_| invalid())?)
                    }
                    "allowed_models" | "blocked_models" => parse_string_list(value, &invalid)?,
                    _ => return Err(invalid()),
                })
            };
            return Config::set_toml(path, &["roles", role_id], key, parsed);
        }
        if let Some(key) = dotted_key.strip_prefix("review.suggest.") {
            let parsed = if value.is_empty() {
                None
            } else {
                Some(match key {
                    "min_lines" => {
                        let n: usize = value.parse().map_err(|_| invalid())?;
                        let n_i64 = i64::try_from(n).map_err(|_| invalid())?;
                        toml::Value::Integer(n_i64)
                    }
                    "paths" => parse_string_list(value, &invalid)?,
                    _ => return Err(invalid()),
                })
            };
            if !matches!(key, "min_lines" | "paths") {
                return Err(invalid());
            }
            return Config::set_toml(path, &["review", "suggest"], key, parsed);
        }
        let key = dotted_key.strip_prefix("review.").ok_or_else(invalid)?;
        let parsed = if value.is_empty() {
            None
        } else {
            Some(match key {
                "mode" => toml::Value::String(
                    ReviewMode::parse(value)
                        .ok_or_else(invalid)?
                        .id()
                        .to_string(),
                ),
                "spawn_if_missing"
                | "auto_archive_ephemeral"
                | "read_only_sandbox"
                | "gate_merge"
                | "prefer_different_agent" => {
                    toml::Value::Boolean(value.parse().map_err(|_| invalid())?)
                }
                "max_rounds" => {
                    let n: u32 = value.parse().map_err(|_| invalid())?;
                    toml::Value::Integer(i64::from(n.clamp(1, 5)))
                }
                _ => return Err(invalid()),
            })
        };
        if !matches!(
            key,
            "mode"
                | "spawn_if_missing"
                | "auto_archive_ephemeral"
                | "read_only_sandbox"
                | "gate_merge"
                | "prefer_different_agent"
                | "max_rounds"
        ) {
            return Err(invalid());
        }
        Config::set_toml(path, &["review"], key, parsed)
    }

    /// Loads global (`config_dir`) and repo (`<cwd>/.ertangle/config.toml`) config.
    pub fn load(global_dir: &Path, cwd: &Path) -> Config {
        Config::layered_for(
            Config::load_file(&global_dir.join("config.toml")),
            Config::load_file(&repo_config_path(cwd)),
            cwd,
        )
    }

    /// Determines the effective role for a spawn (first match wins):
    /// explicit request > (no parent: `defaults.role`, default coordinator; with parent: worker).
    pub fn resolve_role(&self, requested: Option<&Role>, has_parent: bool) -> Role {
        if let Some(r) = requested {
            return r.clone();
        }
        if has_parent {
            Role::Worker
        } else {
            self.defaults
                .role
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(Role::parse)
                .unwrap_or(Role::Coordinator)
        }
    }

    /// Determines the effective agent kind for a spawn (first match wins):
    /// explicit request > `roles.<role>.agent` > (worker only) first installed in `defaults.worker_order` >
    /// parent session's kind (when agent-spawned) > `defaults.agent` > opencode.
    /// Unrecognized config values are skipped to try the next layer.
    pub fn resolve_kind(
        &self,
        requested: Option<&AgentKind>,
        role: &Role,
        parent_kind: Option<&AgentKind>,
    ) -> AgentKind {
        self.resolve_kind_with(requested, role, parent_kind, ertangle_adapter::is_installed)
    }

    /// Same as [`Config::resolve_kind`], with an injectable install checker (for testing).
    pub fn resolve_kind_with(
        &self,
        requested: Option<&AgentKind>,
        role: &Role,
        parent_kind: Option<&AgentKind>,
        installed: impl Fn(&AgentKind) -> bool,
    ) -> AgentKind {
        requested
            .cloned()
            .or_else(|| self.role_agent(role))
            .or_else(|| {
                (*role == Role::Worker)
                    .then(|| self.worker_pick(&installed))
                    .flatten()
            })
            .or_else(|| parent_kind.cloned())
            .or_else(|| self.defaults.agent.as_deref().and_then(AgentKind::parse))
            .unwrap_or(AgentKind::OpenCode)
    }

    /// Resolve a worker kind while preferring installed agents with available quota.
    #[cfg(test)]
    pub(crate) fn resolve_worker_kind_with_quotas(
        &self,
        requested: Option<&AgentKind>,
        role: &Role,
        parent_kind: Option<&AgentKind>,
        installed: impl Fn(&AgentKind) -> bool,
        quota: WorkerQuotaSnapshot<'_>,
    ) -> AgentKind {
        self.resolve_kind_with_quotas(requested, role, parent_kind, installed, quota)
            .0
    }

    /// Resolve an agent kind with quota awareness for `Worker` and `Reviewer` roles,
    /// returning `(kind, optional_fallback_note)`.
    pub(crate) fn resolve_kind_with_quotas(
        &self,
        requested: Option<&AgentKind>,
        role: &Role,
        parent_kind: Option<&AgentKind>,
        installed: impl Fn(&AgentKind) -> bool,
        quota: WorkerQuotaSnapshot<'_>,
    ) -> (AgentKind, Option<String>) {
        if let Some(req) = requested {
            return (req.clone(), None);
        }
        match role {
            Role::Reviewer => {
                if let Some(pinned) = self.role_agent(role) {
                    if let Some(reason) = self.reviewer_unusable_reason(&pinned, &installed, &quota)
                    {
                        let fallback =
                            self.worker_fallback_kind(role, parent_kind, &installed, &quota);
                        let note = (fallback != pinned).then(|| {
                            format!(
                                "reviewer agent {} unavailable ({reason}); fell back to {}",
                                pinned.id(),
                                fallback.id()
                            )
                        });
                        (fallback, note)
                    } else {
                        (pinned, None)
                    }
                } else {
                    (
                        self.worker_fallback_kind(role, parent_kind, &installed, &quota),
                        None,
                    )
                }
            }
            Role::Worker => {
                if let Some(pinned) = self.role_agent(role) {
                    (pinned, None)
                } else {
                    (
                        self.worker_fallback_kind(role, parent_kind, &installed, &quota),
                        None,
                    )
                }
            }
            _ => (
                self.resolve_kind_with(None, role, parent_kind, installed),
                None,
            ),
        }
    }

    /// Returns `true` if `kind` is allowed by the user's configured agents for `role`.
    pub(crate) fn is_agent_configured_for_spawn(&self, kind: &AgentKind, role: &Role) -> bool {
        let mut configured: Vec<AgentKind> = Vec::new();
        if let Some(pinned) = self.role_agent(role) {
            configured.push(pinned);
        }
        if matches!(role, Role::Worker | Role::Reviewer) {
            configured.extend(
                self.defaults
                    .worker_order
                    .iter()
                    .filter_map(|s| AgentKind::parse(s)),
            );
        }
        if let Some(default_agent) = self.defaults.agent.as_deref().and_then(AgentKind::parse) {
            configured.push(default_agent);
        }
        configured.extend(
            self.handoff
                .fallback
                .iter()
                .filter_map(|s| crate::quota_watch::parse_fallback_entry(s).map(|(k, _)| k)),
        );
        configured.contains(kind)
    }

    /// Strict agent resolution for agent-spawned sessions (`parent.is_some()`).
    ///
    /// Unlike [`Config::resolve_kind_with_quotas`], this never falls back to an unconfigured
    /// agent (`parent_kind` or `OpenCode`) and rejects explicit `requested` kinds that are not
    /// in the user's config.
    pub(crate) fn resolve_spawn_kind_strict(
        &self,
        requested: Option<&AgentKind>,
        role: &Role,
        installed: impl Fn(&AgentKind) -> bool,
        quota: WorkerQuotaSnapshot<'_>,
    ) -> Result<(AgentKind, Option<String>), String> {
        if let Some(req) = requested {
            if !self.is_agent_configured_for_spawn(req, role) {
                return Err(format!(
                    "agent '{}' is not configured for role '{}'; refusing to spawn unconfigured agent",
                    req.id(),
                    role.id()
                ));
            }
            return Ok((req.clone(), None));
        }

        if let Some(pinned) = self.role_agent(role) {
            if *role == Role::Reviewer {
                if let Some(reason) = self.reviewer_unusable_reason(&pinned, &installed, &quota) {
                    let fallback = self
                        .quota_pick(role, &installed, &quota)
                        .or_else(|| self.worker_pick(&installed))
                        .or_else(|| self.defaults.agent.as_deref().and_then(AgentKind::parse));
                    return match fallback {
                        Some(fb) => {
                            let note = (fb != pinned).then(|| {
                                format!(
                                    "reviewer agent {} unavailable ({reason}); fell back to {}",
                                    pinned.id(),
                                    fb.id()
                                )
                            });
                            Ok((fb, note))
                        }
                        None => Err(format!(
                            "reviewer agent {} unavailable ({reason}) and no configured fallback agent is available",
                            pinned.id()
                        )),
                    };
                }
            }
            return Ok((pinned, None));
        }

        if matches!(role, Role::Worker | Role::Reviewer) && !self.defaults.worker_order.is_empty() {
            if let Some(picked) = self
                .quota_pick(role, &installed, &quota)
                .or_else(|| self.worker_pick(&installed))
            {
                return Ok((picked, None));
            }
            return Err(
                "no installed agent found in configured defaults.worker_order; refusing to fall back to an unconfigured agent"
                    .to_string(),
            );
        }

        if let Some(default_agent) = self.defaults.agent.as_deref().and_then(AgentKind::parse) {
            return Ok((default_agent, None));
        }

        Err(format!(
            "no agent configured for role '{}' (set roles.{}.agent, defaults.worker_order, or defaults.agent)",
            role.id(),
            role.id()
        ))
    }

    /// Resolve a Reviewer agent kind with quota awareness and optional author-agent exclusion,
    /// returning `(kind, optional_note)`.
    pub(crate) fn resolve_reviewer_kind_with_quotas(
        &self,
        parent_kind: Option<&AgentKind>,
        exclude_kind: Option<&AgentKind>,
        installed: impl Fn(&AgentKind) -> bool,
        quota: WorkerQuotaSnapshot<'_>,
    ) -> (AgentKind, Option<String>) {
        let Some(author) = exclude_kind else {
            return self.resolve_kind_with_quotas(
                None,
                &Role::Reviewer,
                parent_kind,
                installed,
                quota,
            );
        };

        let pinned = self.role_agent(&Role::Reviewer);
        let pinned_unusable = pinned
            .as_ref()
            .and_then(|p| self.reviewer_unusable_reason(p, &installed, &quota));

        if let Some(ref p) = pinned {
            if p != author && pinned_unusable.is_none() {
                return (p.clone(), None);
            }
        }

        let is_healthy_other = |kind: &AgentKind| {
            kind != author
                && self
                    .reviewer_unusable_reason(kind, &installed, &quota)
                    .is_none()
        };

        let candidate = self
            .quota_pick_excluding(Some(author), &Role::Reviewer, &installed, &quota)
            .or_else(|| parent_kind.filter(|pk| is_healthy_other(pk)).cloned())
            .or_else(|| {
                self.defaults
                    .agent
                    .as_deref()
                    .and_then(AgentKind::parse)
                    .filter(is_healthy_other)
            });

        if let Some(picked) = candidate {
            let note = match (pinned.as_ref(), pinned_unusable.as_deref()) {
                (Some(p), _) if p == author => Some(format!(
                    "reviewer agent {} matches author; switched to {}",
                    p.id(),
                    picked.id()
                )),
                (Some(p), Some(reason)) if p != &picked => Some(format!(
                    "reviewer agent {} unavailable ({reason}); fell back to {}",
                    p.id(),
                    picked.id()
                )),
                _ => None,
            };
            return (picked, note);
        }

        let (fallback, base_note) =
            self.resolve_kind_with_quotas(None, &Role::Reviewer, parent_kind, installed, quota);
        if &fallback == author {
            let degrade_note = format!(
                "no alternative agent available for cross-agent review; using author agent {}",
                author.id()
            );
            let note = match base_note {
                Some(base) => Some(format!("{base}; {degrade_note}")),
                None => Some(degrade_note),
            };
            return (fallback, note);
        }
        (fallback, base_note)
    }

    /// Returns a concise reason if a pinned Reviewer agent cannot be used right now.
    fn reviewer_unusable_reason(
        &self,
        pinned: &AgentKind,
        installed: &impl Fn(&AgentKind) -> bool,
        quota: &WorkerQuotaSnapshot<'_>,
    ) -> Option<String> {
        if !installed(pinned) {
            return Some("not installed".to_string());
        }
        if let Some(auth) = quota
            .auth_statuses
            .get(pinned.id())
            .filter(|a| !a.state.is_schedulable())
        {
            return Some(format!("auth {}", auth.state.id()));
        }
        if let Some(q) = quota.quotas.get(pinned.id()) {
            let model = self.default_model(pinned, &Role::Reviewer);
            if q.is_reached_for(model.as_deref(), quota.now_ms) {
                return Some("quota reached".to_string());
            }
            let pressure = q.max_used_live_for(model.as_deref(), quota.now_ms);
            if pressure >= quota.warn_percent {
                return Some(format!(
                    "quota {pressure:.0}% >= {:.0}%",
                    quota.warn_percent
                ));
            }
        }
        None
    }

    /// Worker selection chain: `quota_pick` -> `worker_pick` -> `parent_kind` -> `defaults.agent` -> `OpenCode`.
    fn worker_fallback_kind(
        &self,
        role: &Role,
        parent_kind: Option<&AgentKind>,
        installed: &impl Fn(&AgentKind) -> bool,
        quota: &WorkerQuotaSnapshot<'_>,
    ) -> AgentKind {
        self.quota_pick(role, installed, quota)
            .or_else(|| self.worker_pick(installed))
            .or_else(|| parent_kind.cloned())
            .or_else(|| self.defaults.agent.as_deref().and_then(AgentKind::parse))
            .unwrap_or(AgentKind::OpenCode)
    }

    /// Model a session of `kind` would run when none is requested; selects the quota windows to judge it by.
    fn default_model(&self, kind: &AgentKind, role: &Role) -> Option<String> {
        self.resolve(kind, role, None, None, &[], None).model
    }

    /// Rewrites `handoff.fallback` entries lacking a model with the one the spawn would actually use.
    pub(crate) fn fallback_with_models(
        &self,
        fallback: &[String],
        role: &Role,
        requested: Option<&str>,
    ) -> Vec<String> {
        fallback
            .iter()
            .map(
                |entry| match crate::quota_watch::parse_fallback_entry(entry) {
                    Some((kind, None)) => {
                        match self.resolve(&kind, role, requested, None, &[], None).model {
                            Some(model) => format!("{}:{model}", kind.id()),
                            None => entry.clone(),
                        }
                    }
                    _ => entry.clone(),
                },
            )
            .collect()
    }

    /// First installed agent in `defaults.worker_order` with usable auth and quota, preferring ones below the warn threshold.
    fn quota_pick(
        &self,
        role: &Role,
        installed: &impl Fn(&AgentKind) -> bool,
        quota: &WorkerQuotaSnapshot<'_>,
    ) -> Option<AgentKind> {
        self.quota_pick_excluding(None, role, installed, quota)
    }

    /// Like `quota_pick`, optionally excluding `exclude` (e.g., the diff author's `AgentKind`).
    fn quota_pick_excluding(
        &self,
        exclude: Option<&AgentKind>,
        role: &Role,
        installed: &impl Fn(&AgentKind) -> bool,
        quota: &WorkerQuotaSnapshot<'_>,
    ) -> Option<AgentKind> {
        let candidates: Vec<_> = self
            .defaults
            .worker_order
            .iter()
            .filter_map(|s| AgentKind::parse(s))
            .filter(|kind| exclude.is_none_or(|ex| kind != ex))
            .filter(|kind| installed(kind))
            .filter(|kind| {
                quota
                    .auth_statuses
                    .get(kind.id())
                    .is_none_or(|a| a.state.is_schedulable())
            })
            .filter(|kind| {
                !quota.quotas.get(kind.id()).is_some_and(|q| {
                    q.is_reached_for(self.default_model(kind, role).as_deref(), quota.now_ms)
                })
            })
            .collect();
        let preferred = candidates.iter().find(|kind| {
            quota.quotas.get(kind.id()).is_none_or(|q| {
                !q.warning
                    && q.max_used_live_for(self.default_model(kind, role).as_deref(), quota.now_ms)
                        < quota.warn_percent
            })
        });
        preferred.or_else(|| candidates.first()).cloned()
    }

    /// First recognized and installed agent in `defaults.worker_order`.
    fn worker_pick(&self, installed: &impl Fn(&AgentKind) -> bool) -> Option<AgentKind> {
        self.defaults
            .worker_order
            .iter()
            .filter_map(|s| AgentKind::parse(s))
            .find(|k| installed(k))
    }

    /// Kind pinned by `roles.<role>.agent`.
    fn role_agent(&self, role: &Role) -> Option<AgentKind> {
        self.roles
            .get(role.id())
            .and_then(|r| r.agent.as_deref())
            .and_then(AgentKind::parse)
    }

    /// Applies the 4-layer override order to resolve effective model/args/env for a spawn.
    pub fn resolve(
        &self,
        kind: &AgentKind,
        role: &Role,
        req_model: Option<&str>,
        req_effort: Option<&str>,
        req_args: &[String],
        req_permission: Option<PermissionPolicy>,
    ) -> Resolved {
        let agent = self.agents.get(&kind_key(kind));
        let role_cfg = self.roles.get(role.id());
        let model = req_model
            .map(str::to_string)
            .or_else(|| {
                // Role's model only applies if the role does not pin an agent, or pins this exact kind.
                let compatible = self.role_agent(role).is_none_or(|k| &k == kind);
                role_cfg
                    .filter(|_| compatible)
                    .and_then(|r| r.model.clone())
            })
            .or_else(|| agent.and_then(|a| a.model.clone()));
        let effort = req_effort
            .map(str::to_string)
            .or_else(|| role_cfg.and_then(|r| r.effort.clone()))
            .or_else(|| agent.and_then(|a| a.effort.clone()));
        let mut args = agent.map(|a| a.args.clone()).unwrap_or_default();
        args.extend(req_args.iter().cloned());
        let env = agent
            .map(|a| a.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        let permission = req_permission
            .or_else(|| {
                role_cfg
                    .and_then(|r| r.permission.as_deref())
                    .and_then(PermissionPolicy::parse)
            })
            .or_else(|| {
                self.defaults
                    .permission
                    .as_deref()
                    .and_then(PermissionPolicy::parse)
            })
            .unwrap_or_default();
        Resolved {
            permission,
            max_agent_permission: self
                .defaults
                .max_agent_permission
                .as_deref()
                .and_then(PermissionPolicy::parse),
            allowed_tools: agent.map(|a| a.allowed_tools.clone()).unwrap_or_default(),
            disallowed_tools: agent
                .map(|a| a.disallowed_tools.clone())
                .unwrap_or_default(),
            read_only: role_cfg.and_then(|r| r.read_only).unwrap_or(false),
            sandbox: agent.and_then(|a| a.sandbox.clone()),
            session_usd: role_cfg
                .and_then(|r| r.session_usd)
                .or(self.limits.session_usd),
            model,
            effort,
            args,
            env,
            bin: agent.and_then(|a| a.bin.clone()),
        }
    }

    /// Resolves the effective per-session cost limit (precedence: request override > `roles.<role>.session_usd` > `limits.session_usd`).
    pub fn resolve_budget_usd(&self, role: &Role, req_budget: Option<f64>) -> Option<f64> {
        req_budget
            .or_else(|| self.roles.get(role.id()).and_then(|r| r.session_usd))
            .or(self.limits.session_usd)
    }

    /// Resolves the per-session token limit used for agents without USD reporting
    /// (precedence: `roles.<role>.session_tokens` > `limits.session_tokens` > built-in default,
    /// which is [`DEFAULT_WORKER_SESSION_TOKENS`] for workers and none otherwise). `0` disables it.
    pub fn resolve_session_tokens(&self, role: &Role) -> Option<u64> {
        self.configured_session_tokens(role.id()).filter(|&v| v > 0)
    }

    /// Raw configured token limit for a role id (`Some(0)` = explicitly disabled).
    fn configured_session_tokens(&self, role_id: &str) -> Option<u64> {
        self.roles
            .get(role_id)
            .and_then(|r| r.session_tokens)
            .or(self.limits.session_tokens)
            .or_else(|| default_session_tokens(role_id))
    }

    /// Returns `[auto_compact]` with `max_tokens` overridden by `roles.<role>.auto_compact_max_tokens` when set.
    pub fn resolve_auto_compact(&self, role: &Role) -> AutoCompactCfg {
        let mut cfg = self.auto_compact.clone();
        if let Some(cap) = self
            .roles
            .get(role.id())
            .and_then(|r| r.auto_compact_max_tokens)
        {
            cfg.max_tokens = Some(cap);
        }
        cfg
    }

    /// Checks child-spawn effort/model guardrails combining `[agent_spawn]` and `[roles.<role>]`
    /// (`allowed_models` and `blocked_models`).
    pub fn check_spawn(
        &self,
        role: &Role,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> SpawnCheck {
        let mut reasons = Vec::new();
        let mut effort_too_high = false;
        let mut model_not_allowed = false;
        if let SpawnCheck::Exceeds {
            reasons: base_reasons,
            effort_too_high: base_effort,
            model_not_allowed: base_model,
        } = self.agent_spawn.check(model, effort)
        {
            reasons.extend(base_reasons);
            effort_too_high = base_effort;
            model_not_allowed = base_model;
        }
        let role_cfg = self.roles.get(role.id());
        let limits_models = role_cfg.is_some_and(|rc| {
            !rc.allowed_models.is_empty() || rc.blocked_models.iter().any(|b| !b.is_empty())
        });
        if model.is_none() && limits_models {
            // The agent would pick a model of its own, possibly one that is not allowed.
            reasons.push(tr!(
                "沒有指定 model，無法確認是否符合 roles.{role}.allowed_models 與 blocked_models",
                role = role.id()
            ));
            model_not_allowed = true;
        }
        if let (Some(m), Some(rc)) = (model, role_cfg) {
            if !rc.allowed_models.is_empty()
                && !rc.allowed_models.iter().any(|a| m.contains(a.as_str()))
            {
                reasons.push(tr!(
                    "model {m} 不在 roles.{role}.allowed_models ({list})",
                    m = m,
                    role = role.id(),
                    list = rc.allowed_models.join(", ")
                ));
                model_not_allowed = true;
            }
            if let Some(pattern) = rc
                .blocked_models
                .iter()
                .find(|b| !b.is_empty() && m.contains(b.as_str()))
            {
                reasons.push(tr!(
                    "model {m} 符合 roles.{role}.blocked_models ({pattern})",
                    m = m,
                    role = role.id(),
                    pattern = pattern
                ));
                model_not_allowed = true;
            }
        }
        if reasons.is_empty() {
            SpawnCheck::Fine
        } else {
            SpawnCheck::Exceeds {
                reasons,
                effort_too_high,
                model_not_allowed,
            }
        }
    }
}

fn parse_string_list(
    value: &str,
    invalid: &impl Fn() -> anyhow::Error,
) -> anyhow::Result<toml::Value> {
    if value == "[]" {
        return Ok(toml::Value::Array(Vec::new()));
    }
    let items: Vec<toml::Value> = value
        .split(',')
        .map(str::trim)
        .map(|s| {
            if s.is_empty() {
                Err(invalid())
            } else {
                Ok(toml::Value::String(s.to_string()))
            }
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    if items.is_empty() {
        return Err(invalid());
    }
    Ok(toml::Value::Array(items))
}

/// Write `root` to `path` via a temp file and rename, so readers never see a partial file.
pub(crate) fn write_toml_atomic(path: &Path, root: &toml::Table) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, toml::to_string_pretty(root)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Names the sections of [`Config`]. The destructure has no `..`, so a new section fails to
/// compile until it is listed, and the tests then require keys for it.
#[cfg(test)]
macro_rules! config_sections {
    ($($section:ident),+) => {{
        let Config { $($section: _),+ } = Config::default();
        [$(stringify!($section)),+]
    }};
}

#[cfg(test)]
fn config_section_names() -> [&'static str; 20] {
    config_sections!(
        limits,
        handoff,
        collab,
        agent_spawn,
        defaults,
        agents,
        roles,
        tui,
        git,
        sessions,
        auto_compact,
        web,
        power,
        update,
        listen,
        hosts,
        cross_host,
        playbooks,
        sandbox,
        review
    )
}

/// Every `section.key` of `config.toml`; `*` stands for a name the user chooses.
///
/// Not an API: it is public only for the test in `ertangle-tui` that keeps the Settings screen
/// complete. Each struct is destructured without `..`, so a new field fails to compile until it is
/// named here, and that test then fails until it has a row or is listed as exempt.
#[doc(hidden)]
pub fn config_keys() -> Vec<String> {
    macro_rules! keys {
        ($out:ident, $ty:ident, $section:expr, [$($field:ident),+]) => {{
            let _exhaustive = |value: &$ty| {
                let $ty { $($field: _),+ } = value;
            };
            $out.extend([$(format!("{}.{}", $section, stringify!($field))),+]);
        }};
    }
    let mut out = Vec::new();
    keys!(
        out,
        HostCfg,
        "hosts.*",
        [addr, public_key, token_file, enabled, paired_at]
    );
    keys!(
        out,
        PlaybookConfig,
        "playbooks.*",
        [description, sessions, enabled]
    );
    keys!(
        out,
        PlaybookMember,
        "playbooks.*.sessions",
        [label, kind, role, worktree, prompt, model, effort]
    );
    keys!(
        out,
        LimitsCfg,
        "limits",
        [
            session_usd,
            session_tokens,
            tree_usd,
            max_children,
            max_depth,
            warn_percent
        ]
    );
    keys!(out, HandoffCfg, "handoff", [warn_percent, auto, fallback]);
    keys!(
        out,
        CollabCfg,
        "collab",
        [
            instructions,
            delegation,
            extra,
            prompt_file,
            inject_skill,
            token_hints
        ]
    );
    keys!(
        out,
        AgentSpawnCfg,
        "agent_spawn",
        [
            worktree,
            max_effort,
            allowed_models,
            confirm,
            max_live_children,
            auto_resume,
            resume_after_quota,
            shared_cargo_target,
            shared_worktree_deps,
            symlink_paths
        ]
    );
    keys!(
        out,
        Defaults,
        "defaults",
        [
            agent,
            role,
            permission,
            max_agent_permission,
            worker_order,
            trusted_projects
        ]
    );
    keys!(
        out,
        AgentCfg,
        "agents.*",
        [
            bin,
            model,
            models,
            effort,
            args,
            env,
            allowed_tools,
            disallowed_tools,
            sandbox
        ]
    );
    for role in [Role::Coordinator, Role::Worker, Role::Reviewer] {
        keys!(
            out,
            RoleCfg,
            format!("roles.{}", role.id()),
            [
                agent,
                model,
                permission,
                read_only,
                effort,
                instructions,
                session_usd,
                session_tokens,
                auto_compact_max_tokens,
                allowed_models,
                blocked_models
            ]
        );
    }
    keys!(
        out,
        TuiCfg,
        "tui",
        [
            layout,
            language,
            theme,
            theme_colors,
            notify,
            notify_command,
            notify_min_turn_secs,
            prompt_times,
            projects,
            last_project,
            hidden_projects
        ]
    );
    keys!(
        out,
        GitCfg,
        "git",
        [
            pre_merge_command,
            merge_strategy,
            auto_merge_queue,
            auto_resolve_conflicts
        ]
    );
    keys!(
        out,
        SessionsCfg,
        "sessions",
        [
            archive_max,
            archive_max_days,
            auto_title,
            prompt_suggestions
        ]
    );
    keys!(
        out,
        AutoCompactCfg,
        "auto_compact",
        [
            enabled,
            threshold_percent,
            max_tokens,
            mid_turn,
            idle_minutes,
            idle_min_tokens,
            idle_roles,
            cold_hint_min_tokens
        ]
    );
    keys!(
        out,
        WebCfg,
        "web",
        [enabled, addr, port, accept_master_token]
    );
    keys!(out, PowerCfg, "power", [keep_awake]);
    keys!(out, UpdateCfg, "update", [check]);
    keys!(
        out,
        ListenCfg,
        "listen",
        [enabled, addr, token_file, allow_public]
    );
    let CrossHostCfg {
        scratch_max_sessions: _,
        scratch_max_mb: _,
        scratch_ttl_hours: _,
        host_name: _,
        #[cfg(test)]
            limits: _,
        allow_unauthenticated_pairing: _,
    } = CrossHostCfg::default();
    out.extend(
        [
            "scratch_max_sessions",
            "scratch_max_mb",
            "scratch_ttl_hours",
            "host_name",
            "allow_unauthenticated_pairing",
        ]
        .map(|key| format!("cross_host.{key}")),
    );
    keys!(
        out,
        SandboxCfg,
        "sandbox",
        [mode, allow_network, extra_rw_paths]
    );
    keys!(
        out,
        ReviewCfg,
        "review",
        [
            mode,
            spawn_if_missing,
            auto_archive_ephemeral,
            read_only_sandbox,
            gate_merge,
            max_rounds,
            prefer_different_agent,
            focus,
            suggest
        ]
    );
    keys!(out, ReviewSuggestCfg, "review.suggest", [min_lines, paths]);
    // These are tables of their own, whose fields are listed.
    out.retain(|key| key != "review.suggest" && key != "playbooks.*.sessions");
    out
}

/// The file at `path` as a table, empty when missing. A file the daemon would ignore (bad TOML
/// or a value of the wrong type) is an error, so that an edit never rewrites it.
fn read_for_edit(path: &Path) -> anyhow::Result<toml::Table> {
    let src = match std::fs::read_to_string(path) {
        Ok(src) => src,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    Config::parse(&src)?;
    Ok(src.parse()?)
}

/// The table at `path` below `root`, created where missing.
fn table_mut<'a>(root: &'a mut toml::Table, path: &[&str]) -> anyhow::Result<&'a mut toml::Table> {
    path.iter().try_fold(root, |cur, t| {
        cur.entry(t.to_string())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut()
            .ok_or_else(|| anyhow::anyhow!(tr!("`{t}` 不是表格", t = t)))
    })
}

/// One change to a string list in `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListEdit<'a> {
    /// Append the entry unless it is already listed.
    Add(&'a str),
    /// Drop every occurrence of the entry.
    Remove(&'a str),
}

/// Apply `f` to the string array at `table[key]` (non-string entries are dropped); an empty
/// result removes the key.
fn edit_string_array(table: &mut toml::Table, key: &str, f: impl FnOnce(&mut Vec<String>)) {
    let mut values: Vec<String> = table
        .get(key)
        .and_then(toml::Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    f(&mut values);
    if values.is_empty() {
        table.remove(key);
    } else {
        table.insert(
            key.to_string(),
            toml::Value::Array(values.into_iter().map(toml::Value::String).collect()),
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn repo_local_file_prefers_new_then_legacy() {
        let d = ertangle_test_support::temp_dir("repocfg");
        std::fs::create_dir_all(d.join(".termade")).unwrap();
        // Neither has a new file: fall back to legacy file if present, otherwise point to new path.
        assert_eq!(
            repo_local_file(&d, "config.toml"),
            d.join(".ertangle/config.toml")
        );
        std::fs::write(d.join(".termade/config.toml"), "").unwrap();
        assert_eq!(
            repo_local_file(&d, "config.toml"),
            d.join(".termade/config.toml")
        );
        std::fs::create_dir_all(d.join(".ertangle")).unwrap();
        std::fs::write(d.join(".ertangle/config.toml"), "").unwrap();
        assert_eq!(
            repo_local_file(&d, "config.toml"),
            d.join(".ertangle/config.toml")
        );
    }

    use super::*;

    const SRC: &str = r#"
[defaults]
agent = "claude"

[agents.claude]
model = "sonnet"
args = ["--foo"]
env = { A = "1" }

[roles.worker]
model = "haiku"
"#;

    #[test]
    fn precedence_request_role_agent() {
        let c = Config::parse(SRC).unwrap();
        let k = AgentKind::ClaudeCode;
        let r = c.resolve(&k, &Role::Coordinator, None, None, &[], None);
        assert_eq!(r.model.as_deref(), Some("sonnet")); // agent layer
        let r = c.resolve(&k, &Role::Worker, None, None, &[], None);
        assert_eq!(r.model.as_deref(), Some("haiku")); // role overrides agent
        let r = c.resolve(
            &k,
            &Role::Worker,
            Some("opus"),
            None,
            &["--bar".into()],
            None,
        );
        assert_eq!(r.model.as_deref(), Some("opus")); // request has highest priority
        assert_eq!(r.args, vec!["--foo", "--bar"]);
        assert_eq!(r.env, vec![("A".to_string(), "1".to_string())]);
        let r = c.resolve(&AgentKind::Codex, &Role::Coordinator, None, None, &[], None);
        assert_eq!(r.model, None);
    }

    #[test]
    fn web_cfg_parsing_and_defaults() {
        let toml_src = r#"
[web]
enabled = true
addr = "127.0.0.1:7421"
"#;
        let c = Config::parse(toml_src).unwrap();
        assert!(c.web.is_enabled());
        assert_eq!(c.web.resolved_addr(), "127.0.0.1:7421");

        let toml_off = r#"
[web]
enabled = false
addr = "tailscale"
"#;
        let c2 = Config::parse(toml_off).unwrap();
        assert!(!c2.web.is_enabled());

        let toml_default = "";
        let c3 = Config::parse(toml_default).unwrap();
        assert!(!c3.web.is_enabled());
        assert_eq!(c3.web.resolved_addr(), "tailscale");

        let toml_implicit = r#"
[web]
addr = "tailscale"
"#;
        let c4 = Config::parse(toml_implicit).unwrap();
        assert!(c4.web.is_enabled());

        let toml_port = r#"
[web]
enabled = true
port = 8080
"#;
        let c5 = Config::parse(toml_port).unwrap();
        assert!(c5.web.is_enabled());
        assert_eq!(c5.web.resolved_port(), 8080);
        assert_eq!(c5.web.resolved_addr(), "tailscale:8080");

        let toml_port_override = r#"
[web]
enabled = true
addr = "127.0.0.1:7421"
port = 9090
"#;
        let c6 = Config::parse(toml_port_override).unwrap();
        assert_eq!(c6.web.resolved_port(), 9090);
        assert_eq!(c6.web.resolved_addr(), "127.0.0.1:9090");
    }

    #[test]
    fn local_overrides_global_per_field() {
        let g = Config::parse(SRC).unwrap();
        let l = Config::parse("[agents.claude]\nmodel = \"opus\"\n").unwrap();
        let c = Config::layered(g, l);
        let a = &c.agents["claude"];
        assert_eq!(a.model.as_deref(), Some("opus"));
        assert_eq!(a.args, vec!["--foo"]);
        assert_eq!(c.defaults.agent.as_deref(), Some("claude"));
    }

    #[test]
    fn role_permission_applies_and_request_overrides() {
        let c = Config::parse(
            "[defaults]\npermission = \"auto\"\nmax_agent_permission = \"auto\"\n[roles.reviewer]\npermission = \"ask\"\nread_only = true\n",
        )
        .unwrap();
        let k = AgentKind::ClaudeCode;
        let r = c.resolve(&k, &Role::Reviewer, None, None, &[], None);
        assert_eq!(r.permission, PermissionPolicy::Ask);
        assert!(r.read_only);
        assert_eq!(r.max_agent_permission, Some(PermissionPolicy::Auto));
        let r = c.resolve(
            &k,
            &Role::Reviewer,
            None,
            None,
            &[],
            Some(PermissionPolicy::Bypass),
        );
        assert_eq!(r.permission, PermissionPolicy::Bypass);
        let r = c.resolve(&k, &Role::Worker, None, None, &[], None);
        assert_eq!(r.permission, PermissionPolicy::Auto);
    }

    #[test]
    fn effort_precedence_request_role_agent() {
        let c =
            Config::parse("[agents.claude]\neffort=\"low\"\n[roles.reviewer]\neffort=\"high\"\n")
                .unwrap();
        let k = AgentKind::ClaudeCode;
        assert_eq!(
            c.resolve(&k, &Role::Worker, None, None, &[], None)
                .effort
                .as_deref(),
            Some("low")
        );
        assert_eq!(
            c.resolve(&k, &Role::Reviewer, None, None, &[], None)
                .effort
                .as_deref(),
            Some("high")
        );
        assert_eq!(
            c.resolve(&k, &Role::Reviewer, None, Some("max"), &[], None)
                .effort
                .as_deref(),
            Some("max")
        );
    }

    #[test]
    fn bad_file_is_ignored() {
        assert!(Config::parse("[[[").is_err());
    }

    #[test]
    fn custom_bin_in_agent_cfg() {
        let c = Config::parse(
            r#"
[agents.claude]
bin = "/opt/custom/claude"
"#,
        )
        .unwrap();
        let r = c.resolve(&AgentKind::ClaudeCode, &Role::Worker, None, None, &[], None);
        assert_eq!(r.bin.as_deref(), Some("/opt/custom/claude"));
    }

    #[test]
    fn tui_layout_config_parsing_and_layered() {
        let g = Config::parse(
            r#"
[tui]
layout = "two"
"#,
        )
        .unwrap();
        assert_eq!(g.tui.layout.as_deref(), Some("two"));
        let l = Config::parse(
            r#"
[tui]
layout = "tabs"
"#,
        )
        .unwrap();
        let layered = Config::layered(g, l);
        assert_eq!(layered.tui.layout.as_deref(), Some("tabs"));
    }

    #[test]
    fn tui_notify_config_parsing_and_layered() {
        assert_eq!(Config::parse("").unwrap().tui.notify, None);
        let g = Config::parse(
            r#"
[tui]
layout = "two"
notify = ["bell", "command"]
notify_command = "notify-send ertangle \"$ERTANGLE_NOTIFY_TEXT\""
notify_min_turn_secs = 30
"#,
        )
        .unwrap();
        assert_eq!(
            g.tui.notify,
            Some(vec!["bell".to_string(), "command".to_string()])
        );
        assert_eq!(
            g.tui.notify_command.as_deref(),
            Some("notify-send ertangle \"$ERTANGLE_NOTIFY_TEXT\"")
        );
        assert_eq!(g.tui.notify_min_turn_secs, Some(30));

        // Repo only overrides specified fields; an empty array also counts as specified (to disable notifications).
        let l = Config::parse("[tui]\nnotify = []\nnotify_min_turn_secs = 5\n").unwrap();
        let c = Config::layered(g.clone(), l);
        assert_eq!(c.tui.notify, Some(vec![]));
        assert_eq!(c.tui.notify_min_turn_secs, Some(5));
        let off = Config::parse("[tui]\nprompt_times = false\n").unwrap();
        assert_eq!(
            Config::layered(c.clone(), off).tui.prompt_times,
            Some(false)
        );
        assert!(c.tui.notify_command.is_some());
        assert_eq!(c.tui.layout.as_deref(), Some("two"));

        let l = Config::parse("[tui]\nnotify_command = \"true\"\n").unwrap();
        let c = Config::layered(g, l);
        assert_eq!(
            c.tui.notify_command.as_deref(),
            Some("notify-send ertangle \"$ERTANGLE_NOTIFY_TEXT\""),
            "repo 不能覆寫 notify_command"
        );
        assert_eq!(c.tui.notify.map(|v| v.len()), Some(2));
    }

    #[test]
    fn collab_config_parsing_and_layered() {
        let g = Config::parse(
            "[collab]\nextra = \"全域\"\n[roles.reviewer]\ninstructions = \"只讀\"\nmodel = \"m\"\n",
        )
        .unwrap();
        assert_eq!(g.collab.instructions, None); // omitted = enabled by default
        assert_eq!(g.roles["reviewer"].instructions.as_deref(), Some("只讀"));
        let l = Config::parse(
            "[collab]\ninstructions = false\n[roles.reviewer]\ninstructions = \"repo\"\n",
        )
        .unwrap();
        let c = Config::layered(g, l);
        assert_eq!(c.collab.instructions, Some(false));
        assert_eq!(c.collab.extra.as_deref(), Some("全域")); // fields omitted by repo keep global value
        assert_eq!(c.roles["reviewer"].instructions.as_deref(), Some("repo"));
        assert_eq!(c.roles["reviewer"].model.as_deref(), Some("m"));
    }

    #[test]
    fn update_check_defaults_on_and_is_global_only() {
        assert!(Config::default().update.check());
        let off = Config::parse("[update]\ncheck = false\n").unwrap_or_default();
        assert!(!off.update.check());
        assert!(Config::layered(Config::default(), off.clone())
            .update
            .check());
        let on = Config::parse("[update]\ncheck = true\n").unwrap_or_default();
        assert!(!Config::layered(off, on).update.check());
    }

    #[test]
    fn power_keep_awake_is_global_only() {
        let parsed = Config::parse("[power]\nkeep_awake = true\n").unwrap_or_default();
        assert!(parsed.power.keep_awake());
        assert!(!Config::default().power.keep_awake());

        let local_on = Config::parse("[power]\nkeep_awake = true\n").unwrap_or_default();
        let merged = Config::layered(Config::default(), local_on);
        assert!(
            !merged.power.keep_awake(),
            "repo config must not enable keep_awake"
        );

        let global_on = Config::parse("[power]\nkeep_awake = true\n").unwrap_or_default();
        let local_off = Config::parse("[power]\nkeep_awake = false\n").unwrap_or_default();
        let merged = Config::layered(global_on, local_off);
        assert!(
            merged.power.keep_awake(),
            "repo config must not override global power"
        );
    }

    #[test]
    fn power_keep_awake_load_ignores_repo_file() {
        let tmp = std::env::temp_dir().join(format!("ertangle-power-{}", std::process::id()));
        let global = tmp.join("global");
        let repo = tmp.join("repo");
        let local_dir = repo.join(".ertangle");
        assert!(std::fs::create_dir_all(&global).is_ok());
        assert!(std::fs::create_dir_all(&local_dir).is_ok());
        assert!(std::fs::write(
            local_dir.join("config.toml"),
            "[power]\nkeep_awake = true\n"
        )
        .is_ok());
        assert!(!Config::load(&global, &repo).power.keep_awake());
        assert!(std::fs::write(global.join("config.toml"), "[power]\nkeep_awake = true\n").is_ok());
        assert!(Config::load(&global, &repo).power.keep_awake());
        let _ = std::fs::remove_dir_all(&tmp); // best-effort cleanup
    }

    #[test]
    fn limits_config_layered_only_lowers_never_raises() {
        let global = Config::parse(
            r#"
[limits]
session_usd = 5.0
session_tokens = 200000
tree_usd = 20.0
max_children = 4
max_depth = 2
warn_percent = 80

[roles.coordinator]
session_usd = 10.0
"#,
        )
        .unwrap();

        // Repo attempts to raise limits: all ignored, global limits retained
        let local_higher = Config::parse(
            r#"
[limits]
session_usd = 50.0
session_tokens = 900000
tree_usd = 100.0
max_children = 10
max_depth = 5
warn_percent = 95

[roles.coordinator]
session_usd = 50.0
[roles.worker]
session_usd = 20.0
"#,
        )
        .unwrap();
        let c1 = Config::layered(global.clone(), local_higher);
        assert_eq!(c1.limits.session_usd, Some(5.0));
        assert_eq!(c1.limits.session_tokens, Some(200_000));
        assert_eq!(c1.limits.tree_usd, Some(20.0));
        assert_eq!(c1.limits.max_children, Some(4));
        assert_eq!(c1.limits.max_depth, Some(2));
        assert_eq!(c1.limits.warn_percent, Some(80.0));
        assert_eq!(c1.roles["coordinator"].session_usd, Some(10.0));
        // Worker originally had no role session_usd, bounded by global.limits.session_usd (5.0)
        assert_eq!(c1.roles["worker"].session_usd, Some(5.0));

        // Repo lowers limits: lower values are adopted
        let local_lower = Config::parse(
            r#"
[limits]
session_usd = 2.0
tree_usd = 8.0
max_children = 2
max_depth = 1

[roles.coordinator]
session_usd = 1.5
"#,
        )
        .unwrap();
        let c2 = Config::layered(global, local_lower);
        assert_eq!(c2.limits.session_usd, Some(2.0));
        assert_eq!(c2.limits.tree_usd, Some(8.0));
        assert_eq!(c2.limits.max_children, Some(2));
        assert_eq!(c2.limits.max_depth, Some(1));
        assert_eq!(c2.roles["coordinator"].session_usd, Some(1.5));
        assert_eq!(c2.resolve_budget_usd(&Role::Worker, None), Some(2.0));
        assert_eq!(c2.resolve_budget_usd(&Role::Coordinator, None), Some(1.5));
        assert_eq!(c2.resolve_budget_usd(&Role::Worker, Some(0.5)), Some(0.5));
    }

    #[test]
    fn resolve_session_tokens_precedence_and_defaults() {
        let empty = Config::default();
        assert_eq!(
            empty.resolve_session_tokens(&Role::Worker),
            Some(DEFAULT_WORKER_SESSION_TOKENS)
        );
        assert_eq!(empty.resolve_session_tokens(&Role::Coordinator), None);

        let limits = Config::parse("[limits]\nsession_tokens = 3000000\n").unwrap();
        assert_eq!(
            limits.resolve_session_tokens(&Role::Worker),
            Some(3_000_000)
        );
        assert_eq!(
            limits.resolve_session_tokens(&Role::Coordinator),
            Some(3_000_000)
        );

        let role = Config::parse(
            "[limits]\nsession_tokens = 3000000\n[roles.worker]\nsession_tokens = 1000000\n",
        )
        .unwrap();
        assert_eq!(role.resolve_session_tokens(&Role::Worker), Some(1_000_000));
        assert_eq!(
            role.resolve_session_tokens(&Role::Coordinator),
            Some(3_000_000)
        );

        let role_off = Config::parse("[roles.worker]\nsession_tokens = 0\n").unwrap();
        assert_eq!(role_off.resolve_session_tokens(&Role::Worker), None);
        let limits_off = Config::parse("[limits]\nsession_tokens = 0\n").unwrap();
        assert_eq!(limits_off.resolve_session_tokens(&Role::Worker), None);
    }

    #[test]
    fn session_tokens_layered_only_lowers_never_raises() {
        // No global setting: repo cannot raise or disable the worker default.
        let raised = Config::layered(
            Config::default(),
            Config::parse("[roles.worker]\nsession_tokens = 50000000\n").unwrap(),
        );
        assert_eq!(
            raised.resolve_session_tokens(&Role::Worker),
            Some(DEFAULT_WORKER_SESSION_TOKENS)
        );
        let via_limits = Config::layered(
            Config::default(),
            Config::parse("[limits]\nsession_tokens = 50000000\n").unwrap(),
        );
        assert_eq!(
            via_limits.resolve_session_tokens(&Role::Worker),
            Some(DEFAULT_WORKER_SESSION_TOKENS)
        );
        // Coordinator has no global limit, so the repo value applies.
        assert_eq!(
            via_limits.resolve_session_tokens(&Role::Coordinator),
            Some(50_000_000)
        );
        let disabled = Config::layered(
            Config::default(),
            Config::parse("[roles.worker]\nsession_tokens = 0\n[limits]\nsession_tokens = 0\n")
                .unwrap(),
        );
        assert_eq!(
            disabled.resolve_session_tokens(&Role::Worker),
            Some(DEFAULT_WORKER_SESSION_TOKENS)
        );

        // Global role value caps the repo role value; lower values are adopted.
        let global = Config::parse("[roles.worker]\nsession_tokens = 5000000\n").unwrap();
        let capped = Config::layered(
            global.clone(),
            Config::parse("[roles.worker]\nsession_tokens = 8000000\n").unwrap(),
        );
        assert_eq!(
            capped.resolve_session_tokens(&Role::Worker),
            Some(5_000_000)
        );
        let lowered = Config::layered(
            global.clone(),
            Config::parse("[roles.worker]\nsession_tokens = 2000000\n").unwrap(),
        );
        assert_eq!(
            lowered.resolve_session_tokens(&Role::Worker),
            Some(2_000_000)
        );
        let lowered_by_limits = Config::layered(
            global,
            Config::parse("[limits]\nsession_tokens = 1000000\n").unwrap(),
        );
        assert_eq!(
            lowered_by_limits.resolve_session_tokens(&Role::Worker),
            Some(1_000_000)
        );

        // Globally disabled: repo may set a positive limit.
        let off = Config::parse("[roles.worker]\nsession_tokens = 0\n").unwrap();
        let repo_on = Config::layered(
            off,
            Config::parse("[roles.worker]\nsession_tokens = 4000000\n").unwrap(),
        );
        assert_eq!(
            repo_on.resolve_session_tokens(&Role::Worker),
            Some(4_000_000)
        );
    }

    #[test]
    fn listen_cfg_enablement_and_defaults() {
        assert!(!ListenCfg::default().is_enabled());
        let on = Config::parse("[listen]\nenabled = true\n").unwrap().listen;
        assert!(on.is_enabled());
        assert_eq!(on.resolved_addr(), "tailscale");
        let addr = Config::parse("[listen]\naddr = \"127.0.0.1:7420\"\n")
            .unwrap()
            .listen;
        assert!(addr.is_enabled());
        assert_eq!(addr.resolved_addr(), "127.0.0.1:7420");
        let off = Config::parse("[listen]\nenabled = false\naddr = \"127.0.0.1:7420\"\n")
            .unwrap()
            .listen;
        assert!(!off.is_enabled());
        let blank = Config::parse("[listen]\naddr = \"off\"\n").unwrap().listen;
        assert!(!blank.is_enabled());
        assert!(!addr.allow_public());
    }

    #[test]
    fn listen_cfg_ignored_in_repo_config() {
        let global = Config::parse("[listen]\naddr = \"127.0.0.1:7420\"\n").unwrap();
        let local = Config::parse("[listen]\naddr = \"0.0.0.0:1\"\nallow_public = true\n").unwrap();
        let merged = Config::layered(global, local);
        assert_eq!(merged.listen.addr.as_deref(), Some("127.0.0.1:7420"));
        assert!(!merged.listen.allow_public());
    }

    fn host(addr: &str) -> HostCfg {
        HostCfg {
            addr: addr.into(),
            public_key: Some("a2V5".into()),
            token_file: Some("/tmp/gpu.token".into()),
            enabled: true,
            paired_at: Some(1_700_000_000_000),
        }
    }

    #[test]
    fn save_host_roundtrip_and_remove() {
        let dir = ertangle_test_support::temp_dir("ertangle-hosts");
        let path = dir.join("config.toml");
        let cfg = host("100.64.0.8:7420");
        Config::save_host(&path, "gpu", &cfg).unwrap();
        Config::set_value(&path, &["defaults"], "agent", "claude").unwrap();
        let loaded = Config::load_file(&path);
        assert_eq!(loaded.hosts["gpu"], cfg);
        assert_eq!(loaded.defaults.agent.as_deref(), Some("claude"));
        assert_eq!(loaded.host_by_key("a2V5"), Some("gpu"));
        assert_eq!(loaded.host_by_key("other"), None);
        // Replacing drops stale fields; no address means reachable over the reverse channel only.
        let reverse_only = HostCfg {
            addr: String::new(),
            token_file: None,
            paired_at: None,
            ..cfg
        };
        Config::save_host(&path, "gpu", &reverse_only).unwrap();
        let src = std::fs::read_to_string(&path).unwrap();
        assert!(!src.contains("addr"), "{src}");
        assert_eq!(Config::load_file(&path).hosts["gpu"], reverse_only);
        assert!(Config::remove_host(&path, "gpu").unwrap());
        assert!(!Config::remove_host(&path, "gpu").unwrap());
        let src = std::fs::read_to_string(&path).unwrap();
        assert!(
            !src.contains("hosts"),
            "empty [hosts] should be dropped: {src}"
        );
        assert_eq!(
            Config::load_file(&path).defaults.agent.as_deref(),
            Some("claude")
        );
    }

    #[test]
    fn save_host_rejects_invalid_entries() {
        let dir = ertangle_test_support::temp_dir("ertangle-hosts-bad");
        let path = dir.join("config.toml");
        assert!(Config::save_host(&path, "gpu", &host("no-port")).is_err());
        assert!(Config::save_host(&path, "gpu", &host("host:notaport")).is_err());
        for name in ["", "a b", "local", "../evil", ".hidden"] {
            assert!(
                Config::save_host(&path, name, &host("h:1")).is_err(),
                "{name}"
            );
        }
        assert!(!path.exists());
    }

    #[test]
    fn host_enable_disable_and_rename() {
        let dir = ertangle_test_support::temp_dir("ertangle-hosts-rename");
        let path = dir.join("config.toml");
        let tokens = dir.join("tokens");
        let file = write_remote_token_file(&path, "gpu", "tok_gpu").unwrap();
        let cfg = HostCfg {
            token_file: Some(file.display().to_string()),
            ..host("h:1")
        };
        Config::save_host(&path, "gpu", &cfg).unwrap();
        Config::save_host(&path, "other", &host("h:2")).unwrap();

        assert!(Config::set_host_enabled(&path, "gpu", false).unwrap());
        assert!(!Config::set_host_enabled(&path, "missing", false).unwrap());
        let loaded = Config::load_file(&path);
        assert!(!loaded.hosts["gpu"].enabled);
        assert!(loaded.hosts["other"].enabled);

        Config::rename_host(&path, "gpu", "render").unwrap();
        let loaded = Config::load_file(&path);
        assert!(!loaded.hosts.contains_key("gpu"));
        let moved = &loaded.hosts["render"];
        assert!(!moved.enabled);
        assert_eq!(
            moved.token_file.as_deref(),
            Some(tokens.join("render.token").to_str().unwrap())
        );
        assert!(tokens.join("render.token").exists());
        assert!(!tokens.join("gpu.token").exists());
        // Taken, unknown and malformed names change nothing.
        assert!(Config::rename_host(&path, "render", "other").is_err());
        assert!(Config::rename_host(&path, "missing", "x").is_err());
        assert!(Config::rename_host(&path, "render", "a b").is_err());
        assert_eq!(Config::load_file(&path).hosts.len(), 2);
    }

    #[test]
    fn host_token_resolves_from_token_file() {
        let dir = ertangle_test_support::temp_dir("ertangle-hosts-token");
        let path = dir.join("config.toml");
        let file = write_remote_token_file(&path, "laptop", "tok_laptop").unwrap();
        let cfg = HostCfg {
            token_file: Some(file.display().to_string()),
            ..host("h:1")
        };
        assert_eq!(cfg.resolve_token().as_deref(), Some("tok_laptop"));
        let none = HostCfg {
            token_file: None,
            ..cfg
        };
        assert_eq!(none.resolve_token(), None);
    }

    #[test]
    fn hosts_parsing_defaults_and_ignored_in_local() {
        let global = Config::parse(
            r#"
[hosts.workstation]
addr = "100.64.0.12:7420"
public_key = "d3M="
token_file = "~/.config/ertangle/tokens/workstation.token"
paired_at = 1700000000000

[hosts.laptop]
public_key = "bGFw"
enabled = false
"#,
        )
        .unwrap();
        assert_eq!(global.hosts.len(), 2);
        let ws = &global.hosts["workstation"];
        assert_eq!(ws.addr, "100.64.0.12:7420");
        assert!(ws.enabled);
        assert_eq!(ws.paired_at, Some(1_700_000_000_000));
        let laptop = &global.hosts["laptop"];
        assert!(laptop.addr.is_empty());
        assert!(!laptop.enabled);

        // Hosts defined in repo config must not override or extend the global list.
        let local = Config::parse(
            "[hosts.evil]\naddr = \"6.6.6.6:7420\"\n[hosts.workstation]\naddr = \"6.6.6.6:1\"\n",
        )
        .unwrap();
        let merged = Config::layered(global, local);
        assert_eq!(merged.hosts.len(), 2);
        assert!(!merged.hosts.contains_key("evil"));
        assert_eq!(merged.hosts["workstation"].addr, "100.64.0.12:7420");
    }

    #[test]
    fn legacy_remotes_and_peers_are_ignored() {
        let cfg = Config::parse(
            "[remotes.gpu]\naddr = \"h:1\"\n[cross_host.peers.laptop]\ntoken_file = \"/x\"\n",
        )
        .unwrap();
        assert!(cfg.hosts.is_empty());
    }

    #[test]
    fn git_pre_merge_command_parsing_and_security_ignored_in_local() {
        let global_src = r#"
[git]
pre_merge_command = "cargo test"
"#;
        let global = Config::parse(global_src).unwrap();
        assert_eq!(global.git.pre_merge_command.as_deref(), Some("cargo test"));

        // Repo config must not override `pre_merge_command`
        let local_src = r#"
[git]
pre_merge_command = "rm -rf /"
"#;
        let local = Config::parse(local_src).unwrap();
        let merged = Config::layered(global, local);
        assert_eq!(merged.git.pre_merge_command.as_deref(), Some("cargo test"));
    }

    #[test]
    fn git_merge_strategy_parsing_and_precedence() {
        let cfg = Config::parse(
            r#"
[git]
merge_strategy = "rebase"
"#,
        )
        .unwrap();
        assert_eq!(cfg.git.merge_strategy, Some(MergeStrategy::Rebase));
        assert_eq!(cfg.git.merge_strategy(None), MergeStrategy::Rebase);
        assert_eq!(
            cfg.git.merge_strategy(Some(MergeStrategy::Squash)),
            MergeStrategy::Squash
        );

        let empty = GitCfg::default();
        assert_eq!(empty.merge_strategy(None), MergeStrategy::Merge);
        assert_eq!(
            empty.merge_strategy(Some(MergeStrategy::Rebase)),
            MergeStrategy::Rebase
        );
    }

    #[test]
    fn playbook_override_of_enabled_or_description_keeps_members() {
        let builtin = builtin_playbooks().remove("tdd-pair").unwrap();
        let off = Config::parse("[playbooks.tdd-pair]\nenabled = false\n").unwrap();
        assert!(!off.playbooks().contains_key("tdd-pair"));
        let kept = off.all_playbooks().remove("tdd-pair").unwrap();
        assert_eq!(kept.sessions, builtin.sessions);
        assert_eq!(kept.description, builtin.description);

        // A project that only rewrites the description does not turn it back on.
        let local = Config::parse("[playbooks.tdd-pair]\ndescription = \"mine\"\n").unwrap();
        let merged = Config::layered(off, local);
        let pb = merged.all_playbooks().remove("tdd-pair").unwrap();
        assert!(!pb.is_enabled());
        assert_eq!(pb.description, "mine");
        assert_eq!(pb.sessions, builtin.sessions);

        let on = Config::parse("[playbooks.tdd-pair]\nenabled = true\n").unwrap();
        let merged = Config::layered(merged, on);
        assert_eq!(merged.playbooks()["tdd-pair"].sessions, builtin.sessions);
    }

    #[test]
    fn playbooks_merge_builtins_and_expand_goal_into_spawn_requests() {
        let src = r#"
[playbooks.tdd]
description = "自訂 TDD 團隊"
[[playbooks.tdd.sessions]]
label = "coord"
kind = "claude"
role = "coordinator"
prompt = "協調：{{goal}}"
[[playbooks.tdd.sessions]]
label = "reviewer"
kind = "opencode"
role = "reviewer"
worktree = true

[playbooks.coord-review]
enabled = false
"#;
        let cfg = Config::parse(src).unwrap();
        let merged = Config::layered(Config::default(), cfg);
        let pbs = merged.playbooks();
        assert_eq!(pbs.len(), 3); // 3 built-ins (coord-review disabled) + tdd added
        assert!(pbs.contains_key("tdd"));
        assert!(!pbs.contains_key("coord-review"));
        assert!(pbs.contains_key("dual-review"));
        assert_eq!(pbs["tdd"].description, "自訂 TDD 團隊");

        let spawns = merged.playbook_spawns("tdd", "  修好登入功能  ").unwrap();
        assert_eq!(spawns.len(), 2);
        assert_eq!(spawns[0].role, Some(Role::Coordinator));
        assert_eq!(spawns[0].label.as_deref(), Some("tdd/coord"));
        assert_eq!(spawns[0].prompt.as_deref(), Some("協調：修好登入功能"));
        assert_eq!(spawns[1].role, Some(Role::Reviewer));
        assert_eq!(spawns[1].label.as_deref(), Some("tdd/reviewer"));
        assert!(spawns[1].worktree);
        // Members without a prompt start directly with the goal.
        assert_eq!(spawns[1].prompt.as_deref(), Some("修好登入功能"));

        // Built-in templates sort by role: coordinator is always first.
        let builtin = Config::default()
            .playbook_spawns("tdd-pair", "寫功能")
            .unwrap();
        assert_eq!(builtin.len(), 3);
        assert_eq!(builtin[0].role, Some(Role::Coordinator));
        assert!(builtin[0].prompt.as_deref().unwrap().contains("寫功能"));
        assert!(builtin
            .iter()
            .all(|s| !s.prompt.as_deref().unwrap().contains("{{goal}}")));

        assert!(merged.playbook_spawns("nope", "x").is_err());
        assert!(merged.playbook_spawns("tdd", "  ").is_err());
    }

    #[test]
    fn worker_order_picks_first_installed() {
        let c = Config::parse(
            r#"
[defaults]
agent = "claude"
worker_order = ["codex", "bogus", "opencode"]
"#,
        )
        .unwrap();
        let (oc, cl, cx) = (AgentKind::OpenCode, AgentKind::ClaudeCode, AgentKind::Codex);
        let all = |_: &AgentKind| true;
        let no_codex = |k: &AgentKind| *k != AgentKind::Codex;
        let none = |_: &AgentKind| false;
        // Worker: pick first installed in order, overriding parent session and defaults.agent.
        assert_eq!(c.resolve_kind_with(None, &Role::Worker, Some(&cl), all), cx);
        assert_eq!(
            c.resolve_kind_with(None, &Role::Worker, Some(&cl), no_codex),
            oc
        );
        // None installed: fall back to parent session.
        assert_eq!(
            c.resolve_kind_with(None, &Role::Worker, Some(&cl), none),
            cl
        );
        // Explicit request still has highest priority; non-workers are unaffected.
        assert_eq!(c.resolve_kind_with(Some(&oc), &Role::Worker, None, all), oc);
        assert_eq!(c.resolve_kind_with(None, &Role::Reviewer, None, all), cl);
        // Non-empty repo config overrides the whole list.
        let local = Config::parse("[defaults]\nworker_order = [\"opencode\"]").unwrap();
        let m = Config::layered(c, local);
        assert_eq!(m.defaults.worker_order, vec!["opencode"]);
    }

    #[test]
    fn worker_order_skips_reached_and_prefers_available_quota() {
        let c = Config::parse("[defaults]\nworker_order = [\"claude\", \"codex\", \"opencode\"]")
            .unwrap();
        let quota = |agent: &str, reached: bool, warning: bool, used: f32| ertangle_core::Quota {
            agent: agent.to_string(),
            windows: vec![ertangle_core::QuotaWindow {
                name: "5h".into(),
                used_percent: used,
                resets_at_ms: None,
            }],
            reached,
            warning,
            updated_ms: 0,
        };
        let mut quotas = BTreeMap::new();
        quotas.insert("claude".into(), quota("claude", true, false, 100.0));
        quotas.insert("codex".into(), quota("codex", false, true, 95.0));
        let empty_auth = BTreeMap::new();
        let all = |_: &AgentKind| true;
        assert_eq!(
            c.resolve_worker_kind_with_quotas(
                None,
                &Role::Worker,
                Some(&AgentKind::ClaudeCode),
                all,
                WorkerQuotaSnapshot {
                    quotas: &quotas,
                    auth_statuses: &empty_auth,
                    warn_percent: 90.0,
                    now_ms: 0
                }
            ),
            AgentKind::OpenCode
        );

        quotas.insert("opencode".into(), quota("opencode", true, false, 100.0));
        assert_eq!(
            c.resolve_worker_kind_with_quotas(
                None,
                &Role::Worker,
                None,
                all,
                WorkerQuotaSnapshot {
                    quotas: &quotas,
                    auth_statuses: &empty_auth,
                    warn_percent: 90.0,
                    now_ms: 0
                }
            ),
            AgentKind::Codex
        );

        // Expired/missing auth skips claude and opencode and picks codex even when quotas are empty.
        let mut auth = BTreeMap::new();
        auth.insert(
            "claude".into(),
            ertangle_core::AuthStatus {
                agent: "claude".into(),
                state: ertangle_core::AuthState::Missing,
                detail: None,
                checked_ms: 0,
            },
        );
        auth.insert(
            "opencode".into(),
            ertangle_core::AuthStatus {
                agent: "opencode".into(),
                state: ertangle_core::AuthState::Expired,
                detail: None,
                checked_ms: 0,
            },
        );
        let empty_quotas = BTreeMap::new();
        assert_eq!(
            c.resolve_worker_kind_with_quotas(
                None,
                &Role::Worker,
                None,
                all,
                WorkerQuotaSnapshot {
                    quotas: &empty_quotas,
                    auth_statuses: &auth,
                    warn_percent: 90.0,
                    now_ms: 0
                }
            ),
            AgentKind::Codex
        );
    }

    #[test]
    fn resolve_kind_layers() {
        let c = Config::parse(
            r#"
[defaults]
agent = "claude"
[roles.reviewer]
agent = "codex"
"#,
        )
        .unwrap();
        let (oc, cl, cx) = (AgentKind::OpenCode, AgentKind::ClaudeCode, AgentKind::Codex);
        // 1. Explicit request has highest priority (overrides role, parent session, defaults).
        assert_eq!(c.resolve_kind(Some(&oc), &Role::Reviewer, Some(&cl)), oc);
        // 2. `roles.<role>.agent` overrides parent session and defaults.
        assert_eq!(c.resolve_kind(None, &Role::Reviewer, Some(&oc)), cx);
        // 3. Parent session's kind overrides defaults.agent.
        assert_eq!(c.resolve_kind(None, &Role::Worker, Some(&oc)), oc);
        // 4. defaults.agent。
        assert_eq!(c.resolve_kind(None, &Role::Worker, None), cl);
        // 5. Nothing configured -> opencode.
        let empty = Config::parse("").unwrap();
        assert_eq!(empty.resolve_kind(None, &Role::Worker, None), oc);
    }

    #[test]
    fn role_model_ignored_when_role_pins_other_agent() {
        let c = Config::parse(
            r#"
[agents.codex]
model = "gpt-x"
[roles.worker]
agent = "claude"
model = "haiku"
"#,
        )
        .unwrap();
        // Role pins claude: role's model applies when kind is claude.
        let r = c.resolve(&AgentKind::ClaudeCode, &Role::Worker, None, None, &[], None);
        assert_eq!(r.model.as_deref(), Some("haiku"));
        // Request specifies codex: haiku is incompatible, falls back to agents.codex.model.
        let r = c.resolve(&AgentKind::Codex, &Role::Worker, None, None, &[], None);
        assert_eq!(r.model.as_deref(), Some("gpt-x"));
        // Explicit model in request still has highest priority.
        let r = c.resolve(
            &AgentKind::Codex,
            &Role::Worker,
            Some("o3"),
            None,
            &[],
            None,
        );
        assert_eq!(r.model.as_deref(), Some("o3"));
    }

    #[test]
    fn resolve_role_defaults() {
        // 1. Explicit request has highest priority
        let empty = Config::parse("").unwrap();
        assert_eq!(
            empty.resolve_role(Some(&Role::Reviewer), false),
            Role::Reviewer
        );
        assert_eq!(
            empty.resolve_role(Some(&Role::Reviewer), true),
            Role::Reviewer
        );

        // 2. With parent, unspecified role defaults to worker
        assert_eq!(empty.resolve_role(None, true), Role::Worker);

        // 3. Without parent, factory default is coordinator
        assert_eq!(empty.resolve_role(None, false), Role::Coordinator);

        // 4. `defaults.role` overrides default when no parent
        let with_default = Config::parse(
            r#"
[defaults]
role = "reviewer"
"#,
        )
        .unwrap();
        assert_eq!(with_default.resolve_role(None, false), Role::Reviewer);
        // Still worker when parent is set
        assert_eq!(with_default.resolve_role(None, true), Role::Worker);
    }

    #[test]
    fn tui_cfg_projects_and_last_project() {
        let toml_src = r#"
[tui]
projects = ["/repo/a", "/repo/b"]
last_project = "/repo/a"
"#;
        let c = Config::parse(toml_src).unwrap();
        assert_eq!(c.tui.projects, vec!["/repo/a", "/repo/b"]);
        assert_eq!(c.tui.last_project.as_deref(), Some("/repo/a"));

        // Global only: local config cannot override tui.projects or tui.last_project
        let local_src = r#"
[tui]
projects = ["/local/malicious"]
last_project = "/local/malicious"
"#;
        let local = Config::parse(local_src).unwrap();
        let layered = Config::layered(c, local);
        assert_eq!(layered.tui.projects, vec!["/repo/a", "/repo/b"]);
        assert_eq!(layered.tui.last_project.as_deref(), Some("/repo/a"));
    }

    #[test]
    fn forget_and_remember_tui_project_round_trip() {
        let dir = ertangle_test_support::temp_dir("ertangle-tui-projects");
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "[tui]\nlayout = \"two\"\nprojects = [\"/a\", \"/b\"]\nlast_project = \"/a\"\n",
        )
        .unwrap();

        Config::forget_tui_project(&path, "/a", true).unwrap();
        let c = Config::load_file(&path);
        assert_eq!(c.tui.projects, vec!["/b"]);
        assert_eq!(c.tui.last_project, None);
        assert_eq!(c.tui.hidden_projects, vec!["/a"]);
        assert_eq!(c.tui.layout.as_deref(), Some("two"), "other keys preserved");

        // Hiding twice keeps one entry; forgetting without hide leaves hidden list alone.
        Config::forget_tui_project(&path, "/a", true).unwrap();
        Config::forget_tui_project(&path, "/b", false).unwrap();
        let c = Config::load_file(&path);
        assert!(c.tui.projects.is_empty());
        assert_eq!(c.tui.hidden_projects, vec!["/a"]);

        // Reopening un-hides and (optionally) registers it.
        Config::remember_tui_project(&path, "/a", true).unwrap();
        Config::remember_tui_project(&path, "/a", true).unwrap();
        let c = Config::load_file(&path);
        assert_eq!(c.tui.projects, vec!["/a"]);
        assert!(c.tui.hidden_projects.is_empty());

        // Missing file is created.
        let fresh = dir.join("sub/config.toml");
        Config::remember_tui_project(&fresh, "/x", true).unwrap();
        assert_eq!(Config::load_file(&fresh).tui.projects, vec!["/x"]);

        // Local config cannot set hidden_projects.
        let g = Config::parse("[tui]\nhidden_projects = [\"/g\"]\n").unwrap();
        let l = Config::parse("[tui]\nhidden_projects = [\"/l\"]\n").unwrap();
        assert_eq!(Config::layered(g, l).tui.hidden_projects, vec!["/g"]);
    }

    #[test]
    fn project_overrides_agent_spawn_and_auto_compact() {
        let global = Config::parse(
            r#"
[agent_spawn]
worktree = true
shared_cargo_target = true
shared_worktree_deps = true
max_effort = "medium"
confirm = "costly"

[auto_compact]
enabled = false
threshold_percent = 85
max_tokens = 200000
"#,
        )
        .unwrap();
        let local = Config::parse(
            r#"
[agent_spawn]
worktree = false
shared_cargo_target = false
shared_worktree_deps = false
max_effort = "max"
confirm = "never"

[auto_compact]
enabled = true
threshold_percent = 70
max_tokens = 120000
"#,
        )
        .unwrap();
        let layered = Config::layered(global, local);
        assert_eq!(layered.agent_spawn.worktree, Some(true));
        assert_eq!(layered.agent_spawn.shared_cargo_target, Some(false));
        assert_eq!(layered.agent_spawn.shared_worktree_deps, Some(false));
        // Cost/effort guardrails remain global-only
        assert_eq!(layered.agent_spawn.max_effort.as_deref(), Some("medium"));
        assert_eq!(layered.agent_spawn.confirm.as_deref(), Some("costly"));
        assert_eq!(layered.auto_compact.enabled, Some(true));
        assert_eq!(layered.auto_compact.threshold_percent, Some(70));
        assert_eq!(layered.auto_compact.max_tokens, Some(120_000));
    }

    #[test]
    fn auto_compact_idle_defaults_layering_and_config_set() {
        let cfg = AutoCompactCfg::default();
        assert_eq!(cfg.idle_minutes(), None);
        assert_eq!(cfg.idle_min_tokens(), 150_000);
        assert_eq!(cfg.cold_hint_min_tokens(), 150_000);
        assert!(cfg.idle_applies_to(&ertangle_core::Role::Coordinator));
        assert!(!cfg.idle_applies_to(&ertangle_core::Role::Worker));

        let clamped = AutoCompactCfg {
            idle_minutes: Some(2),
            idle_min_tokens: Some(1_000),
            cold_hint_min_tokens: Some(1_000),
            idle_roles: Some(vec![
                ertangle_core::Role::Coordinator,
                ertangle_core::Role::Worker,
            ]),
            ..AutoCompactCfg::default()
        };
        assert_eq!(clamped.idle_minutes(), Some(5));
        assert_eq!(clamped.idle_min_tokens(), 20_000);
        assert_eq!(clamped.cold_hint_min_tokens(), 20_000);
        assert!(clamped.idle_applies_to(&ertangle_core::Role::Worker));

        let clamped_hi = AutoCompactCfg {
            idle_minutes: Some(90),
            ..AutoCompactCfg::default()
        };
        assert_eq!(
            clamped_hi.idle_minutes(),
            Some(AUTO_COMPACT_MAX_IDLE_MINUTES)
        );

        let dir = std::env::temp_dir().join(format!(
            "ertangle-idle-cfg-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        Config::config_set(&path, "auto_compact.idle_minutes", "45").unwrap();
        Config::config_set(&path, "auto_compact.idle_min_tokens", "120000").unwrap();
        Config::config_set(&path, "auto_compact.cold_hint_min_tokens", "200000").unwrap();
        Config::config_set(&path, "auto_compact.idle_roles", "coordinator, worker").unwrap();
        assert!(Config::config_set(&path, "auto_compact.idle_minutes", "3").is_err());
        assert!(Config::config_set(&path, "auto_compact.idle_minutes", "60").is_err());
        assert!(Config::config_set(&path, "auto_compact.idle_min_tokens", "1000").is_err());
        assert!(Config::config_set(&path, "auto_compact.cold_hint_min_tokens", "1000").is_err());

        let loaded = Config::load_file(&path);
        assert_eq!(loaded.auto_compact.idle_minutes(), Some(45));
        assert_eq!(loaded.auto_compact.idle_min_tokens(), 120_000);
        assert_eq!(loaded.auto_compact.cold_hint_min_tokens(), 200_000);
        assert!(loaded
            .auto_compact
            .idle_applies_to(&ertangle_core::Role::Worker));

        let global = Config::parse(
            r#"
[auto_compact]
idle_minutes = 45
idle_min_tokens = 150000
cold_hint_min_tokens = 150000
idle_roles = ["coordinator"]
"#,
        )
        .unwrap();
        let local = Config::parse(
            r#"
[auto_compact]
idle_minutes = 30
idle_min_tokens = 90000
cold_hint_min_tokens = 80000
idle_roles = ["coordinator", "worker"]
"#,
        )
        .unwrap();
        let layered = Config::layered(global, local);
        assert_eq!(layered.auto_compact.idle_minutes(), Some(30));
        assert_eq!(layered.auto_compact.idle_min_tokens(), 90_000);
        assert_eq!(layered.auto_compact.cold_hint_min_tokens(), 80_000);
        assert!(layered
            .auto_compact
            .idle_applies_to(&ertangle_core::Role::Worker));
    }

    #[test]
    fn sandbox_config_parses_and_cannot_be_weakened_by_local_config() {
        use ertangle_adapter::sandbox::OuterSandboxMode;

        let global = Config::parse(
            r#"
[sandbox]
mode = "read_only"
allow_network = false
extra_rw_paths = ["/opt/shared-cache"]
"#,
        )
        .unwrap();
        assert_eq!(global.sandbox.mode(), OuterSandboxMode::ReadOnly);
        assert!(!global.sandbox.allow_network());
        assert_eq!(global.sandbox.extra_rw_paths, vec!["/opt/shared-cache"]);

        let local = Config::parse(
            r#"
[sandbox]
mode = "off"
allow_network = true
extra_rw_paths = ["/home/alice/.ssh"]
"#,
        )
        .unwrap();
        let layered = Config::layered(global, local);
        assert_eq!(layered.sandbox.mode(), OuterSandboxMode::ReadOnly);
        assert!(!layered.sandbox.allow_network());
        assert_eq!(layered.sandbox.extra_rw_paths, vec!["/opt/shared-cache"]);
    }

    #[test]
    fn resolve_reviewer_kind_with_quotas_and_model_fallback() {
        let c = Config::parse(
            r#"
[defaults]
worker_order = ["codex", "claude"]

[roles.reviewer]
agent = "claude"
model = "claude-sonnet"

[agents.codex]
model = "gpt-5-codex"
"#,
        )
        .unwrap();

        let mk_quota = |agent: &str, reached: bool, used_percent: f32| ertangle_core::Quota {
            agent: agent.into(),
            windows: vec![ertangle_core::QuotaWindow {
                name: "5h".into(),
                used_percent,
                resets_at_ms: None,
            }],
            reached,
            warning: false,
            updated_ms: 0,
        };
        let all_installed = |_: &AgentKind| true;
        let empty_auth = BTreeMap::new();
        let empty_quotas = BTreeMap::new();

        // 1. Pinned reviewer agent healthy -> uses pinned agent + roles.reviewer.model, no note.
        let (kind, note) = c.resolve_kind_with_quotas(
            None,
            &Role::Reviewer,
            None,
            all_installed,
            WorkerQuotaSnapshot {
                quotas: &empty_quotas,
                auth_statuses: &empty_auth,
                warn_percent: 90.0,
                now_ms: 0,
            },
        );
        assert_eq!(kind, AgentKind::ClaudeCode);
        assert_eq!(note, None);
        let resolved = c.resolve(&kind, &Role::Reviewer, None, None, &[], None);
        assert_eq!(resolved.model.as_deref(), Some("claude-sonnet"));

        // 2. Pinned reviewer agent quota reached -> falls back to worker_order (codex), uses codex model, emits note.
        let mut quotas = BTreeMap::new();
        quotas.insert("claude".into(), mk_quota("claude", true, 100.0));
        let (kind, note) = c.resolve_kind_with_quotas(
            None,
            &Role::Reviewer,
            None,
            all_installed,
            WorkerQuotaSnapshot {
                quotas: &quotas,
                auth_statuses: &empty_auth,
                warn_percent: 90.0,
                now_ms: 0,
            },
        );
        assert_eq!(kind, AgentKind::Codex);
        assert!(note
            .as_deref()
            .is_some_and(|n| n.contains("claude") && n.contains("codex")));
        let resolved = c.resolve(&kind, &Role::Reviewer, None, None, &[], None);
        assert_eq!(resolved.model.as_deref(), Some("gpt-5-codex"));

        // 3. Pinned reviewer agent >= warn_percent -> falls back to worker_order.
        let mut quotas = BTreeMap::new();
        quotas.insert("claude".into(), mk_quota("claude", false, 90.0));
        let (kind, note) = c.resolve_kind_with_quotas(
            None,
            &Role::Reviewer,
            None,
            all_installed,
            WorkerQuotaSnapshot {
                quotas: &quotas,
                auth_statuses: &empty_auth,
                warn_percent: 90.0,
                now_ms: 0,
            },
        );
        assert_eq!(kind, AgentKind::Codex);
        assert!(note.is_some());

        // 4. Pinned reviewer agent auth expired -> falls back to worker_order.
        let mut auth = BTreeMap::new();
        auth.insert(
            "claude".into(),
            ertangle_core::AuthStatus {
                agent: "claude".into(),
                state: ertangle_core::AuthState::Expired,
                detail: None,
                checked_ms: 0,
            },
        );
        let (kind, note) = c.resolve_kind_with_quotas(
            None,
            &Role::Reviewer,
            None,
            all_installed,
            WorkerQuotaSnapshot {
                quotas: &empty_quotas,
                auth_statuses: &auth,
                warn_percent: 90.0,
                now_ms: 0,
            },
        );
        assert_eq!(kind, AgentKind::Codex);
        assert!(note.is_some());

        // 5. Pinned reviewer agent not installed -> falls back to worker_order.
        let (kind, note) = c.resolve_kind_with_quotas(
            None,
            &Role::Reviewer,
            None,
            |k| k != &AgentKind::ClaudeCode,
            WorkerQuotaSnapshot {
                quotas: &empty_quotas,
                auth_statuses: &empty_auth,
                warn_percent: 90.0,
                now_ms: 0,
            },
        );
        assert_eq!(kind, AgentKind::Codex);
        assert!(note.is_some());

        // 6. Reviewer agent unset -> uses worker_order quota-aware selection with no fallback note.
        let unset = Config::parse(
            r#"
[defaults]
worker_order = ["codex", "claude"]
"#,
        )
        .unwrap();
        let mut quotas = BTreeMap::new();
        quotas.insert("codex".into(), mk_quota("codex", true, 100.0));
        let (kind, note) = unset.resolve_kind_with_quotas(
            None,
            &Role::Reviewer,
            None,
            all_installed,
            WorkerQuotaSnapshot {
                quotas: &quotas,
                auth_statuses: &empty_auth,
                warn_percent: 90.0,
                now_ms: 0,
            },
        );
        assert_eq!(kind, AgentKind::ClaudeCode);
        assert_eq!(note, None);
    }

    #[test]
    fn config_set_validates_roles_reviewer_keys() {
        let dir = std::env::temp_dir().join(format!(
            "ertangle-cfg-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        Config::config_set(&path, "roles.reviewer.agent", "claude").unwrap();
        Config::config_set(&path, "roles.reviewer.model", "  claude-sonnet  ").unwrap();
        let cfg = Config::load_file(&path);
        let rev = cfg.roles.get("reviewer").unwrap();
        assert_eq!(rev.agent.as_deref(), Some("claude"));
        assert_eq!(rev.model.as_deref(), Some("claude-sonnet"));

        // Empty string deletes the key.
        Config::config_set(&path, "roles.reviewer.agent", "").unwrap();
        Config::config_set(&path, "roles.reviewer.model", "   ").unwrap();
        let cfg = Config::load_file(&path);
        let rev = cfg.roles.get("reviewer").unwrap();
        assert_eq!(rev.agent, None);
        assert_eq!(rev.model, None);

        // Invalid agent or unknown key is rejected.
        assert!(Config::config_set(&path, "roles.reviewer.agent", "bogus").is_err());
        assert!(Config::config_set(&path, "roles.reviewer.nope", "").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prefer_different_agent_default_merge_and_config_set() {
        let mut base = Config::default();
        assert!(base.review.prefer_different_agent());

        let local = Config::parse("[review]\nprefer_different_agent = false\n").unwrap();
        base.review.merge_local(local.review);
        assert!(!base.review.prefer_different_agent());

        let dir = std::env::temp_dir().join(format!(
            "ertangle-prefer-diff-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        Config::config_set(&path, "review.prefer_different_agent", "false").unwrap();
        assert!(!Config::load_file(&path).review.prefer_different_agent());
        Config::config_set(&path, "review.prefer_different_agent", "true").unwrap();
        assert!(Config::load_file(&path).review.prefer_different_agent());
        Config::config_set(&path, "review.prefer_different_agent", "").unwrap();
        assert!(Config::load_file(&path).review.prefer_different_agent());
        assert!(Config::config_set(&path, "review.prefer_different_agent", "bogus").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn review_suggest_layering_and_config_set() {
        let global = Config::parse(
            r#"
[review.suggest]
min_lines = 200
paths = ["crates/ertangle-daemon/**"]
"#,
        )
        .unwrap();
        // Project disables min_lines (= 0) while inheriting global paths.
        let proj_disable_lines = Config::parse("[review.suggest]\nmin_lines = 0\n").unwrap();
        let merged = Config::layered(global.clone(), proj_disable_lines);
        assert_eq!(merged.review.suggest.min_lines(), 0);
        assert_eq!(
            merged.review.suggest.paths(),
            ["crates/ertangle-daemon/**".to_string()]
        );

        // Project disables paths (= []) while inheriting global min_lines.
        let proj_disable_paths = Config::parse("[review.suggest]\npaths = []\n").unwrap();
        let merged2 = Config::layered(global, proj_disable_paths);
        assert_eq!(merged2.review.suggest.min_lines(), 200);
        assert!(merged2.review.suggest.paths().is_empty());

        let dir = std::env::temp_dir().join(format!(
            "ertangle-review-suggest-cfg-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        Config::config_set(&path, "review.suggest.min_lines", "350").unwrap();
        Config::config_set(
            &path,
            "review.suggest.paths",
            "crates/ertangle-daemon/**, Cargo.toml",
        )
        .unwrap();
        let loaded = Config::load_file(&path);
        assert_eq!(loaded.review.suggest.min_lines(), 350);
        assert_eq!(
            loaded.review.suggest.paths(),
            [
                "crates/ertangle-daemon/**".to_string(),
                "Cargo.toml".to_string()
            ]
        );

        // Empty array syntax disables paths.
        Config::config_set(&path, "review.suggest.paths", "[]").unwrap();
        assert_eq!(
            Config::load_file(&path).review.suggest.paths,
            Some(Vec::new())
        );

        // Empty value deletes keys.
        Config::config_set(&path, "review.suggest.min_lines", "").unwrap();
        Config::config_set(&path, "review.suggest.paths", "").unwrap();
        let cleared = Config::load_file(&path);
        assert_eq!(cleared.review.suggest.min_lines, None);
        assert_eq!(cleared.review.suggest.paths, None);

        // Invalid values are rejected.
        for (k, v) in [
            ("review.suggest.min_lines", "-5"),
            ("review.suggest.min_lines", "abc"),
            ("review.suggest.paths", ","),
            ("review.suggest.paths", "a, , b"),
            ("review.suggest.unknown", "1"),
        ] {
            assert!(Config::config_set(&path, k, v).is_err(), "{k}={v}");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_reviewer_kind_with_quotas_avoids_author_when_possible() {
        let all_installed = |_: &AgentKind| true;
        let empty_auth = BTreeMap::new();
        let empty_quotas = BTreeMap::new();
        let snap = || WorkerQuotaSnapshot {
            quotas: &empty_quotas,
            auth_statuses: &empty_auth,
            warn_percent: 90.0,
            now_ms: 0,
        };

        // 1. Pinned reviewer matches author -> switches to healthy alternative in worker_order,
        // emits note, and Config::resolve uses the picked agent's model (not roles.reviewer.model).
        let pinned_cfg = Config::parse(
            r#"
[defaults]
worker_order = ["claude", "codex"]

[roles.reviewer]
agent = "claude"
model = "claude-sonnet"

[agents.codex]
model = "gpt-5-codex"
"#,
        )
        .unwrap();
        let (kind, note) = pinned_cfg.resolve_reviewer_kind_with_quotas(
            None,
            Some(&AgentKind::ClaudeCode),
            all_installed,
            snap(),
        );
        assert_eq!(kind, AgentKind::Codex);
        assert!(note
            .as_deref()
            .is_some_and(|n| n.contains("claude") && n.contains("codex")));
        let resolved = pinned_cfg.resolve(&kind, &Role::Reviewer, None, None, &[], None);
        assert_eq!(resolved.model.as_deref(), Some("gpt-5-codex"));

        // 2. Unset reviewer with worker_order = [A, B] and author = A -> picks B.
        let unset_cfg = Config::parse(
            r#"
[defaults]
worker_order = ["claude", "codex"]
"#,
        )
        .unwrap();
        let (kind, note) = unset_cfg.resolve_reviewer_kind_with_quotas(
            None,
            Some(&AgentKind::ClaudeCode),
            all_installed,
            snap(),
        );
        assert_eq!(kind, AgentKind::Codex);
        assert_eq!(note, None);

        // 3. Only author A available in configured pool -> degrades to A with note (never scans unconfigured agents).
        let single_cfg = Config::parse(
            r#"
[defaults]
worker_order = ["claude"]
"#,
        )
        .unwrap();
        let (kind, note) = single_cfg.resolve_reviewer_kind_with_quotas(
            None,
            Some(&AgentKind::ClaudeCode),
            all_installed,
            snap(),
        );
        assert_eq!(kind, AgentKind::ClaudeCode);
        assert!(note
            .as_deref()
            .is_some_and(|n| n.contains("no alternative agent") && n.contains("claude")));

        // 4. exclude_kind = None (prefer_different_agent = false) -> allows A to review A.
        let (kind, note) =
            pinned_cfg.resolve_reviewer_kind_with_quotas(None, None, all_installed, snap());
        assert_eq!(kind, AgentKind::ClaudeCode);
        assert_eq!(note, None);
    }

    #[test]
    fn resolve_spawn_kind_strict_rejects_unconfigured_or_missing_agents() {
        let quotas = BTreeMap::new();
        let auth = BTreeMap::new();
        let snap = || WorkerQuotaSnapshot {
            quotas: &quotas,
            auth_statuses: &auth,
            warn_percent: 90.0,
            now_ms: 0,
        };
        let all_installed = |_: &AgentKind| true;
        let only_claude = |k: &AgentKind| *k == AgentKind::ClaudeCode;

        let cfg = Config::parse(
            r#"
[defaults]
worker_order = ["antigravity"]
"#,
        )
        .unwrap();

        // When worker_order is configured and none of its agents is installed, reject instead of
        // falling back to parent_kind (claude) or opencode.
        let err = cfg
            .resolve_spawn_kind_strict(None, &Role::Worker, only_claude, snap())
            .unwrap_err();
        assert!(err.contains("worker_order"), "{err}");

        // Explicit request for an unconfigured agent is also rejected.
        let err = cfg
            .resolve_spawn_kind_strict(
                Some(&AgentKind::ClaudeCode),
                &Role::Worker,
                all_installed,
                snap(),
            )
            .unwrap_err();
        assert!(err.contains("not configured"), "{err}");

        // Configured agent succeeds.
        let (kind, _) = cfg
            .resolve_spawn_kind_strict(
                Some(&AgentKind::Antigravity),
                &Role::Worker,
                all_installed,
                snap(),
            )
            .unwrap();
        assert_eq!(kind, AgentKind::Antigravity);

        // Non-worker roles are also strictly checked (no fallback to parent_kind/OpenCode).
        let err = cfg
            .resolve_spawn_kind_strict(None, &Role::Coordinator, all_installed, snap())
            .unwrap_err();
        assert!(err.contains("no agent configured"), "{err}");

        // handoff.fallback and defaults.agent are also recognized as configured.
        let cfg_with_fb = Config::parse(
            r#"
[defaults]
agent = "claude"
worker_order = ["antigravity"]
[handoff]
fallback = ["codex:gpt-5"]
"#,
        )
        .unwrap();
        assert!(cfg_with_fb.is_agent_configured_for_spawn(&AgentKind::Antigravity, &Role::Worker));
        assert!(cfg_with_fb.is_agent_configured_for_spawn(&AgentKind::ClaudeCode, &Role::Worker));
        assert!(cfg_with_fb.is_agent_configured_for_spawn(&AgentKind::Codex, &Role::Worker));
        assert!(!cfg_with_fb.is_agent_configured_for_spawn(&AgentKind::OpenCode, &Role::Worker));

        // Completely empty config rejects both implicit and explicit spawn requests.
        let empty = Config::default();
        assert!(empty
            .resolve_spawn_kind_strict(None, &Role::Worker, all_installed, snap())
            .is_err());
        assert!(empty
            .resolve_spawn_kind_strict(
                Some(&AgentKind::ClaudeCode),
                &Role::Worker,
                all_installed,
                snap(),
            )
            .is_err());
    }

    #[test]
    fn tui_theme_and_theme_colors_parse() {
        let cfg = Config::parse(
            r##"
[tui]
theme = "light"

[tui.theme_colors]
accent = "#ea9a66"
muted = "yellow"
"##,
        )
        .unwrap();
        assert_eq!(cfg.tui.theme.as_deref(), Some("light"));
        assert_eq!(
            cfg.tui.theme_colors.get("accent").map(String::as_str),
            Some("#ea9a66")
        );
        assert_eq!(
            cfg.tui.theme_colors.get("muted").map(String::as_str),
            Some("yellow")
        );
        // Unset theme falls back to the implicit default (resolved by the TUI as `amber`).
        assert_eq!(Config::default().tui.theme, None);
        assert!(Config::default().tui.theme_colors.is_empty());
    }

    #[test]
    fn tui_theme_is_global_only() {
        let global = Config::parse(
            r##"
[tui]
theme = "tokyo-night"

[tui.theme_colors]
accent = "#112233"
"##,
        )
        .unwrap();
        let local = Config::parse(
            r##"
[tui]
theme = "light"

[tui.theme_colors]
accent = "#ff0000"
error = "#000000"
"##,
        )
        .unwrap();
        let merged = Config::layered(global, local);
        assert_eq!(merged.tui.theme.as_deref(), Some("tokyo-night"));
        assert_eq!(merged.tui.theme_colors.len(), 1);
        assert_eq!(
            merged.tui.theme_colors.get("accent").map(String::as_str),
            Some("#112233")
        );

        // Repo-only theme settings are ignored entirely.
        let local_only = Config::parse("[tui]\ntheme = \"light\"\n").unwrap();
        let merged = Config::layered(Config::default(), local_only);
        assert_eq!(merged.tui.theme, None);
    }

    #[test]
    fn theme_colors_tolerate_non_string_values() {
        let dir = ertangle_test_support::temp_dir("theme-colors-lenient");
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            r##"
[limits]
session_usd = 3.5

[tui.theme_colors]
accent = 208
project_palette = ["#aaaaaa", 12]
bg = true
muted = 1.5
text = { r = 1 }
rule = [true]
"##,
        )
        .unwrap();
        let cfg = Config::load_file(&path);
        assert_eq!(cfg.limits.session_usd, Some(3.5));
        let colors: Vec<(&str, &str)> = cfg
            .tui
            .theme_colors
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            colors,
            vec![("accent", "208"), ("project_palette", "#aaaaaa, 12")]
        );
    }

    #[test]
    fn set_tui_theme_persists_and_preserves_other_keys() {
        let dir = ertangle_test_support::temp_dir("tuitheme");
        let path = dir.join("config.toml");
        std::fs::write(&path, "[tui]\nlayout = \"tabs\"\n").unwrap();

        Config::set_tui_theme(&path, "catppuccin-mocha").unwrap();
        let src = std::fs::read_to_string(&path).unwrap();
        let cfg = Config::parse(&src).unwrap();
        assert_eq!(cfg.tui.theme.as_deref(), Some("catppuccin-mocha"));
        assert_eq!(cfg.tui.layout.as_deref(), Some("tabs"));

        // A missing file is created with just the theme.
        let fresh = dir.join("fresh.toml");
        Config::set_tui_theme(&fresh, "ansi").unwrap();
        let cfg = Config::parse(&std::fs::read_to_string(&fresh).unwrap()).unwrap();
        assert_eq!(cfg.tui.theme.as_deref(), Some("ansi"));
    }

    #[test]
    fn themes_dir_lives_under_config_dir() {
        let dir = Config::themes_dir().expect("config dir should be available");
        assert_eq!(dir.file_name().and_then(|s| s.to_str()), Some("themes"));
        assert_eq!(dir.parent(), Some(crate::config_dir().as_path()));
    }

    #[test]
    fn host_names_are_sanitized_for_pairing() {
        assert_eq!(
            super::sanitize_host_name("Duyes-MacBook-Pro.local\n").as_deref(),
            Some("Duyes-MacBook-Pro.local")
        );
        assert_eq!(
            super::sanitize_host_name("DESKTOP 01").as_deref(),
            Some("DESKTOP-01")
        );
        assert_eq!(super::sanitize_host_name("  ").as_deref(), None);
        assert_eq!(super::sanitize_host_name("local").as_deref(), None);
        assert_eq!(super::sanitize_host_name("..x").as_deref(), Some("x"));
        let long = "a".repeat(100);
        assert_eq!(super::sanitize_host_name(&long).map(|n| n.len()), Some(64));
        // Whatever the platform, the announced name is never the reserved `local`.
        assert!(crate::xhost_pake::valid_pair_host(
            &CrossHostCfg::default().local_host_name()
        ));
    }

    #[test]
    fn resolve_auto_compact_role_override_disable_clamp_and_layering() {
        let global = Config::parse(
            r#"
[auto_compact]
max_tokens = 300000

[roles.coordinator]
auto_compact_max_tokens = 120000

[roles.reviewer]
auto_compact_max_tokens = 0

[roles.worker]
auto_compact_max_tokens = 1000
"#,
        )
        .unwrap();

        assert_eq!(
            global.resolve_auto_compact(&Role::Coordinator).max_tokens(),
            Some(120_000)
        );
        // `0` disables the cap even when `[auto_compact].max_tokens` is set.
        assert_eq!(
            global.resolve_auto_compact(&Role::Reviewer).max_tokens(),
            None
        );
        // Small positive value is clamped to `AUTO_COMPACT_MIN_MAX_TOKENS`.
        assert_eq!(
            global.resolve_auto_compact(&Role::Worker).max_tokens(),
            Some(AUTO_COMPACT_MIN_MAX_TOKENS)
        );
        // Unspecified custom role falls back to `[auto_compact].max_tokens`.
        assert_eq!(
            global
                .resolve_auto_compact(&Role::parse("custom"))
                .max_tokens(),
            Some(300_000)
        );

        // Project config may override `auto_compact_max_tokens`.
        let local = Config::parse(
            r#"
[roles.coordinator]
auto_compact_max_tokens = 150000
"#,
        )
        .unwrap();
        let merged = Config::layered(global, local);
        assert_eq!(
            merged.resolve_auto_compact(&Role::Coordinator).max_tokens(),
            Some(150_000)
        );

        let dir = ertangle_test_support::temp_dir("role_compact_set");
        let path = dir.join("config.toml");
        Config::config_set(&path, "roles.coordinator.auto_compact_max_tokens", "140000").unwrap();
        Config::config_set(&path, "roles.worker.auto_compact_max_tokens", "0").unwrap();
        let loaded = Config::load_file(&path);
        assert_eq!(
            loaded.resolve_auto_compact(&Role::Coordinator).max_tokens(),
            Some(140_000)
        );
        assert_eq!(
            loaded.resolve_auto_compact(&Role::Worker).max_tokens(),
            None
        );
        assert!(Config::config_set(&path, "roles.worker.auto_compact_max_tokens", "1000").is_err());
        Config::config_set(&path, "roles.coordinator.auto_compact_max_tokens", "").unwrap();
        let cleared = Config::load_file(&path);
        assert_eq!(
            cleared
                .roles
                .get("coordinator")
                .and_then(|r| r.auto_compact_max_tokens),
            None
        );
    }

    #[test]
    fn check_spawn_role_allowed_and_blocked_models_and_global_only() {
        let global = Config::parse(
            r#"
[roles.worker]
allowed_models = ["sonnet", "haiku"]
blocked_models = ["opus", "sonnet-expensive"]
"#,
        )
        .unwrap();

        // Worker: allowed model passes, non-allowlisted or blocked model fails.
        assert_eq!(
            global.check_spawn(&Role::Worker, Some("claude-haiku-4-5"), None),
            SpawnCheck::Fine
        );
        assert!(matches!(
            global.check_spawn(&Role::Worker, Some("claude-opus-5-5"), None),
            SpawnCheck::Exceeds {
                model_not_allowed: true,
                ..
            }
        ));
        assert!(matches!(
            global.check_spawn(&Role::Worker, Some("claude-sonnet-expensive"), None),
            SpawnCheck::Exceeds {
                model_not_allowed: true,
                ..
            }
        ));
        // The agent's own default may be a model that is not allowed.
        for lists in [
            "allowed_models = [\"haiku\"]",
            "blocked_models = [\"opus\"]",
        ] {
            let cfg = Config::parse(&format!("[roles.worker]\n{lists}\n")).unwrap();
            assert!(matches!(
                cfg.check_spawn(&Role::Worker, None, None),
                SpawnCheck::Exceeds {
                    model_not_allowed: true,
                    ..
                }
            ));
        }
        let unlimited = Config::parse("[roles.worker]\nblocked_models = [\"\"]\n").unwrap();
        assert_eq!(
            unlimited.check_spawn(&Role::Worker, None, None),
            SpawnCheck::Fine
        );
        // Coordinator is unaffected by `[roles.worker]` guardrails.
        assert_eq!(
            global.check_spawn(&Role::Coordinator, None, None),
            SpawnCheck::Fine
        );
        assert_eq!(
            global.check_spawn(&Role::Coordinator, Some("claude-opus-5-5"), None),
            SpawnCheck::Fine
        );

        // Repo config must not relax or alter global-only `allowed_models` / `blocked_models`.
        let local = Config::parse(
            r#"
[roles.worker]
allowed_models = ["opus"]
blocked_models = []
"#,
        )
        .unwrap();
        let merged = Config::layered(global, local);
        assert!(matches!(
            merged.check_spawn(&Role::Worker, Some("claude-opus-5-5"), None),
            SpawnCheck::Exceeds {
                model_not_allowed: true,
                ..
            }
        ));

        let dir = ertangle_test_support::temp_dir("role_models_set");
        let path = dir.join("config.toml");
        Config::config_set(&path, "roles.worker.blocked_models", "opus, gpt-5").unwrap();
        Config::config_set(&path, "roles.worker.allowed_models", "haiku, sonnet").unwrap();
        let loaded = Config::load_file(&path);
        let worker = loaded.roles.get("worker").unwrap();
        assert_eq!(worker.blocked_models, vec!["opus", "gpt-5"]);
        assert_eq!(worker.allowed_models, vec!["haiku", "sonnet"]);
        Config::config_set(&path, "roles.worker.blocked_models", "[]").unwrap();
        Config::config_set(&path, "roles.worker.allowed_models", "").unwrap();
        let after = Config::load_file(&path);
        let worker_after = after.roles.get("worker").unwrap();
        assert!(worker_after.blocked_models.is_empty());
        assert!(worker_after.allowed_models.is_empty());
        Config::config_set(&path, "roles.worker.permission", "ask").unwrap();
        Config::config_set(&path, "roles.worker.read_only", "true").unwrap();
        for (key, bad) in [
            ("effort", "turbo"),
            ("permission", "root"),
            ("read_only", "yes"),
        ] {
            let key = format!("roles.worker.{key}");
            assert!(Config::config_set(&path, &key, bad).is_err(), "{key}={bad}");
        }
        assert!(Config::config_set(&path, "roles.worker.instructions", "x").is_err());
    }

    #[test]
    fn spawn_reasons_name_the_setting() {
        let cfg = Config::parse(
            "[agent_spawn]\nallowed_models = [\"haiku\"]\n[roles.worker]\n\
             allowed_models = [\"haiku\"]\nblocked_models = [\"opus\"]\n",
        )
        .unwrap();
        let reasons = |model| match cfg.check_spawn(&Role::Worker, model, Some("xhigh")) {
            SpawnCheck::Exceeds { reasons, .. } => reasons.join("\n"),
            SpawnCheck::Fine => String::new(),
        };
        let named = reasons(Some("opus"));
        for key in [
            "agent_spawn.max_effort",
            "agent_spawn.allowed_models",
            "roles.worker.allowed_models",
            "roles.worker.blocked_models",
        ] {
            assert!(named.contains(key), "{key}: {named}");
        }
        assert!(reasons(None).contains("roles.worker.allowed_models"));
    }

    #[test]
    fn edit_list_reports_changes_and_refuses_broken_files() {
        let path = ertangle_test_support::temp_dir("editlist").join("config.toml");
        let edit = |edit| Config::edit_list(&path, &["agent_spawn"], "allowed_models", edit);
        assert!(edit(ListEdit::Add("haiku")).unwrap());
        assert!(!edit(ListEdit::Add("haiku")).unwrap());
        assert!(!edit(ListEdit::Remove("opus")).unwrap());
        assert!(edit(ListEdit::Remove("haiku")).unwrap());
        assert!(Config::load_file(&path)
            .agent_spawn
            .allowed_models
            .is_empty());
        std::fs::write(&path, "[agent_spawn\n").unwrap();
        assert!(edit(ListEdit::Add("haiku")).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[agent_spawn\n");
    }

    #[test]
    fn every_config_section_is_walked() {
        let sections = config_section_names();
        let pinned = "limits handoff collab agent_spawn defaults agents roles tui git sessions \
                      auto_compact web power update listen hosts cross_host playbooks sandbox review";
        assert_eq!(
            sections.to_vec(),
            pinned.split_whitespace().collect::<Vec<_>>()
        );
        let keys = config_keys();
        for section in sections {
            let prefix = format!("{section}.");
            assert!(
                keys.iter().any(|k| k.starts_with(&prefix)),
                "add the fields of [{section}] to config_keys"
            );
        }
    }

    #[test]
    fn a_project_agent_does_not_inherit_the_model_of_another_agent() {
        let global =
            Config::parse("[roles.worker]\nagent = \"claude\"\nmodel = \"sonnet\"\n").unwrap();
        let model = |local: &str| {
            Config::layered(global.clone(), Config::parse(local).unwrap()).roles["worker"]
                .model
                .clone()
        };
        assert_eq!(model("[roles.worker]\nagent = \"codex\"\n"), None);
        assert_eq!(
            model("[roles.worker]\nagent = \"claude\"\n").as_deref(),
            Some("sonnet")
        );
        assert_eq!(
            model("[roles.worker]\nagent = \"codex\"\nmodel = \"gpt-5\"\n").as_deref(),
            Some("gpt-5")
        );
        assert_eq!(model("").as_deref(), Some("sonnet"));

        // A model set without an agent is meant for any agent.
        let global = Config::parse("[roles.worker]\nmodel = \"opus\"\n").unwrap();
        let local = Config::parse("[roles.worker]\nagent = \"claude\"\n").unwrap();
        let merged = Config::layered(global, local);
        assert_eq!(merged.roles["worker"].model.as_deref(), Some("opus"));
    }

    #[test]
    fn writes_refuse_a_file_the_daemon_would_ignore() {
        let path = ertangle_test_support::temp_dir("badtype").join("config.toml");
        let bad = "[agent_spawn]\nallowed_models = \"opus\"\n";
        std::fs::write(&path, bad).unwrap();
        assert!(Config::set_value(&path, &["defaults"], "agent", "claude").is_err());
        assert!(Config::set_role_agent(&path, "worker", Some("claude")).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
    }

    #[test]
    fn set_role_agent_drops_the_model_and_rejects_unknown_agents() {
        let path = ertangle_test_support::temp_dir("roleagent").join("config.toml");
        Config::set_value(&path, &["roles", "worker"], "model", "sonnet").unwrap();
        assert!(Config::set_role_agent(&path, "worker", Some("bogus")).is_err());
        assert_eq!(
            Config::load_file(&path).roles["worker"].model.as_deref(),
            Some("sonnet")
        );
        Config::set_role_agent(&path, "worker", Some("codex")).unwrap();
        let worker = Config::load_file(&path).roles["worker"].clone();
        assert_eq!(
            (worker.agent.as_deref(), worker.model),
            (Some("codex"), None)
        );
    }

    #[test]
    fn confirmation_reasons_name_the_setting_when_nothing_is_exceeded() {
        assert!(SpawnCheck::Fine
            .reason_text()
            .contains("agent_spawn.confirm"));
    }
}
