//! Settings panel: switch `config.toml` defaults via a list without memorizing `:set` syntax.
//!
//! Opened with `:settings`, `:set` (with no args), or `Space ,`. Up/Down selects an item; Left/Right/Space/Enter cycles values.
//! Each change is written immediately to global `config.toml` (applies only to newly spawned sessions).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ertangle_core::{
    human_tokens, AgentKind, PermissionPolicy, PolicyEngine, RiskAction, RiskKind, Role,
};
use ertangle_daemon::config::{
    Config, CrossHostCfg, ListEdit, PlaybookConfig, ReviewMode, DEFAULT_BUDGET_WARN_PERCENT,
    DEFAULT_HANDOFF_WARN_PERCENT,
};
use ertangle_protocol::{Request, XHostStatus};
use tr::tr;

use crate::app::{App, LayoutMode, Mode};
use crate::hosts::HostRouter;

mod picker;

/// Role whose `[roles.<role>]` keys a row edits.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RoleSlot {
    Coordinator,
    Worker,
    Reviewer,
}

impl RoleSlot {
    fn id(self) -> &'static str {
        match self {
            RoleSlot::Coordinator => "coordinator",
            RoleSlot::Worker => "worker",
            RoleSlot::Reviewer => "reviewer",
        }
    }

    fn table(self) -> &'static [&'static str] {
        match self {
            RoleSlot::Coordinator => &["roles", "coordinator"],
            RoleSlot::Worker => &["roles", "worker"],
            RoleSlot::Reviewer => &["roles", "reviewer"],
        }
    }
}

/// Single-value key of `[roles.<role>]`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RoleField {
    Agent,
    Model,
    Effort,
    Permission,
    ReadOnly,
    Instructions,
}

impl RoleField {
    fn key(self) -> &'static str {
        match self {
            RoleField::Agent => "agent",
            RoleField::Model => "model",
            RoleField::Effort => "effort",
            RoleField::Permission => "permission",
            RoleField::ReadOnly => "read_only",
            RoleField::Instructions => "instructions",
        }
    }
}

/// String list stored in `config.toml`, edited entry by entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ListKey {
    RoleAllow(RoleSlot),
    RoleBlock(RoleSlot),
    SpawnAllow,
    ReviewFocus,
    SymlinkPaths,
    HandoffFallback,
    IdleRoles,
    AgentModels,
    AgentArgs,
    AgentEnv,
    AgentAllowedTools,
    AgentDisallowedTools,
    SandboxExtraRwPaths,
    ThemeColors,
    Notify,
    HiddenProjects,
    TrustedProjects,
}

impl ListKey {
    fn table_and_key(self, agent: &str) -> (Vec<&str>, &'static str) {
        match self {
            ListKey::RoleAllow(role) => (role.table().to_vec(), "allowed_models"),
            ListKey::RoleBlock(role) => (role.table().to_vec(), "blocked_models"),
            ListKey::SpawnAllow => (vec!["agent_spawn"], "allowed_models"),
            ListKey::ReviewFocus => (vec!["review"], "focus"),
            ListKey::SymlinkPaths => (vec!["agent_spawn"], "symlink_paths"),
            ListKey::HandoffFallback => (vec!["handoff"], "fallback"),
            ListKey::IdleRoles => (vec!["auto_compact"], "idle_roles"),
            ListKey::AgentModels => (vec!["agents", agent], "models"),
            ListKey::AgentArgs => (vec!["agents", agent], "args"),
            ListKey::AgentEnv => (vec!["agents", agent], "env"),
            ListKey::AgentAllowedTools => (vec!["agents", agent], "allowed_tools"),
            ListKey::AgentDisallowedTools => (vec!["agents", agent], "disallowed_tools"),
            ListKey::SandboxExtraRwPaths => (vec!["sandbox"], "extra_rw_paths"),
            ListKey::ThemeColors => (vec!["tui"], "theme_colors"),
            ListKey::Notify => (vec!["tui"], "notify"),
            ListKey::HiddenProjects => (vec!["tui"], "hidden_projects"),
            ListKey::TrustedProjects => (vec!["defaults"], "trusted_projects"),
        }
    }

    /// Effective entries of the list in `cfg`.
    fn entries(self, cfg: &Config, agent: &str) -> Vec<String> {
        let role = |slot: RoleSlot| cfg.roles.get(slot.id());
        let agent_cfg = || cfg.agents.get(agent);
        match self {
            ListKey::RoleAllow(r) => role(r).map_or_else(Vec::new, |r| r.allowed_models.clone()),
            ListKey::RoleBlock(r) => role(r).map_or_else(Vec::new, |r| r.blocked_models.clone()),
            ListKey::SpawnAllow => cfg.agent_spawn.allowed_models.clone(),
            ListKey::ReviewFocus => cfg.review.focus().to_vec(),
            ListKey::SymlinkPaths => cfg.agent_spawn.symlink_paths.clone(),
            ListKey::HandoffFallback => cfg.handoff.fallback.clone(),
            // Unset means the coordinator only.
            ListKey::IdleRoles => cfg.auto_compact.idle_roles.as_ref().map_or_else(
                || vec![Role::Coordinator.id().to_string()],
                |roles| roles.iter().map(|r| r.id().to_string()).collect(),
            ),
            ListKey::AgentModels => agent_cfg().map_or_else(Vec::new, |a| a.models.clone()),
            ListKey::AgentArgs => agent_cfg().map_or_else(Vec::new, |a| a.args.clone()),
            ListKey::AgentEnv => agent_cfg().map_or_else(Vec::new, |a| {
                a.env.iter().map(|(k, v)| format!("{k}={v}")).collect()
            }),
            ListKey::AgentAllowedTools => {
                agent_cfg().map_or_else(Vec::new, |a| a.allowed_tools.clone())
            }
            ListKey::AgentDisallowedTools => {
                agent_cfg().map_or_else(Vec::new, |a| a.disallowed_tools.clone())
            }
            ListKey::SandboxExtraRwPaths => cfg.sandbox.extra_rw_paths.clone(),
            ListKey::ThemeColors => cfg
                .tui
                .theme_colors
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect(),
            // Without the key the TUI rings the bell.
            ListKey::Notify => cfg
                .tui
                .notify
                .clone()
                .unwrap_or_else(|| vec!["bell".to_string()]),
            ListKey::HiddenProjects => cfg.tui.hidden_projects.clone(),
            ListKey::TrustedProjects => cfg.defaults.trusted_projects.clone(),
        }
    }

    /// Whether only the global config file may hold this list.
    fn is_global_only(self) -> bool {
        matches!(
            self,
            ListKey::RoleAllow(_)
                | ListKey::RoleBlock(_)
                | ListKey::SpawnAllow
                | ListKey::SandboxExtraRwPaths
                | ListKey::ThemeColors
                | ListKey::HiddenProjects
                | ListKey::TrustedProjects
        )
    }

    /// Whether an emptied list is written as `[]`, which means something else than no key.
    fn keeps_empty(self) -> bool {
        matches!(self, ListKey::IdleRoles | ListKey::Notify)
    }

    /// Whether a project list replaces the global one, so that editing it starts from the
    /// entries in effect.
    fn replaces_inherited(self) -> bool {
        matches!(
            self,
            ListKey::HandoffFallback
                | ListKey::IdleRoles
                | ListKey::Notify
                | ListKey::AgentModels
                | ListKey::AgentArgs
                | ListKey::AgentAllowedTools
                | ListKey::AgentDisallowedTools
        )
    }

    /// Why `entry` cannot be added to this list, if it cannot.
    fn invalid_reason(self, entry: &str) -> Option<String> {
        match self {
            ListKey::ReviewFocus
            | ListKey::AgentArgs
            | ListKey::AgentAllowedTools
            | ListKey::AgentDisallowedTools => invalid_text_reason(entry),
            ListKey::SymlinkPaths => invalid_symlink_reason(entry),
            ListKey::HandoffFallback => invalid_fallback_reason(entry),
            ListKey::AgentEnv => invalid_env_reason(entry),
            ListKey::SandboxExtraRwPaths | ListKey::HiddenProjects | ListKey::TrustedProjects => {
                invalid_abs_path_reason(entry)
            }
            ListKey::ThemeColors => invalid_color_reason(entry),
            ListKey::Notify => crate::notify::Method::parse(entry).is_none().then(|| {
                tr!(
                    "無效的通知方式：{value} (可用：bell、osc9、command)",
                    value = entry
                )
            }),
            ListKey::IdleRoles => {
                let known = [Role::Coordinator, Role::Worker, Role::Reviewer];
                (!known.iter().any(|r| r.id() == entry)).then(|| {
                    tr!(
                        "無效的角色：{value} (可用 coordinator / worker / reviewer)",
                        value = entry
                    )
                })
            }
            ListKey::RoleAllow(_)
            | ListKey::RoleBlock(_)
            | ListKey::SpawnAllow
            | ListKey::AgentModels => invalid_model_reason(entry),
        }
    }
}

fn invalid_color_reason(entry: &str) -> Option<String> {
    let ok = entry
        .split_once('=')
        .is_some_and(|(k, v)| crate::theme::Theme::is_valid_override(k, v));
    (!ok).then(|| {
        tr!(
            "無效的顏色設定：{value} (格式為 NAME=VALUE，例如 accent=#ea9a66)",
            value = entry
        )
    })
}

fn parse_env_entry(entry: &str) -> Option<(&str, &str)> {
    let (key, value) = entry.split_once('=')?;
    let valid_key = !key.is_empty()
        && !key.starts_with(|c: char| c.is_ascii_digit())
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    (valid_key && !value.contains(char::is_control)).then_some((key, value))
}

fn invalid_env_reason(entry: &str) -> Option<String> {
    parse_env_entry(entry).is_none().then(|| {
        tr!(
            "無效的環境變數：{value} (格式為 KEY=VALUE，KEY 須為英數字或底線且不可數字開頭)",
            value = entry
        )
    })
}

fn invalid_abs_path_reason(entry: &str) -> Option<String> {
    let bad = invalid_text_reason(entry).is_some() || !std::path::Path::new(entry).is_absolute();
    bad.then(|| {
        tr!(
            "無效的路徑：{value} (須為絕對路徑，例如 /opt/shared-cache)",
            value = entry
        )
    })
}

fn invalid_text_reason(entry: &str) -> Option<String> {
    (entry.is_empty() || entry.contains(char::is_control))
        .then(|| tr!("無效的內容：不可空白，也不可含換行或控制字元"))
}

/// The daemon silently skips these paths, so they are refused when typed.
fn invalid_symlink_reason(entry: &str) -> Option<String> {
    use std::path::{Component, Path};

    let rel = entry.trim_start_matches("./").trim_end_matches('/');
    let bad = invalid_text_reason(rel).is_some()
        || rel == "."
        || Path::new(rel).components().any(|c| {
            !matches!(c, Component::Normal(_) | Component::CurDir) || c.as_os_str() == ".git"
        });
    bad.then(|| {
        tr!(
            "無效的路徑：{value} (須為 repo 內的相對路徑，不可含 .. 或 .git)",
            value = entry
        )
    })
}

/// Why `entry` is not a `kind` or `kind:model` handoff target.
fn invalid_fallback_reason(entry: &str) -> Option<String> {
    let (kind, model) = match entry.split_once(':') {
        Some((kind, model)) => (kind, Some(model)),
        None => (entry, None),
    };
    let ok =
        AgentKind::parse(kind).is_some() && model.is_none_or(|m| invalid_model_reason(m).is_none());
    (!ok).then(|| {
        tr!(
            "無效的換手目標：{value} (格式為 agent 或 agent:model，例如 codex、claude:sonnet)",
            value = entry
        )
    })
}

/// Why `entry` cannot be stored in a model list, if it cannot.
fn invalid_model_reason(entry: &str) -> Option<String> {
    let bad = |c: char| c.is_whitespace() || c.is_control() || matches!(c, ',' | '，');
    (entry.is_empty() || entry.contains(bad)).then(|| {
        tr!(
            "無效的 model 名稱：{value} (不可含空白或逗號，一次新增一個)",
            value = entry
        )
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Item {
    Role(RoleSlot, RoleField),
    List(ListKey),
    DefaultAgent,
    DefaultRole,
    DefaultPermission,
    WorkerOrder1,
    WorkerOrder2,
    WorkerOrder3,
    WorkerOrder4,
    TargetAgent,
    AgentBin,
    Model,
    Effort,
    AgentSandbox,
    SpawnWorktree,
    SpawnConfirm,
    SpawnMaxEffort,
    AutoResume,
    ResumeAfterQuota,
    SharedCargoTarget,
    MergeStrategy,
    SharedWorktreeDeps,
    GitPreMerge,
    GitAutoMergeQueue,
    GitAutoResolve,
    ReviewAutoArchive,
    ReviewReadOnlySandbox,
    CollabExtra,
    CollabPromptFile,
    ReviewMode,
    ReviewSpawnIfMissing,
    ReviewGateMerge,
    ReviewMaxRounds,
    ReviewPreferDifferentAgent,
    ReviewSuggestMinLines,
    ReviewSuggestPaths,
    CollabInstructions,
    CollabDelegation,
    InjectSkill,
    TokenHints,
    AutoCompact,
    AutoCompactMidTurn,
    AutoCompactIdle,
    AutoCompactColdHintMinTokens,
    AutoCompactThreshold,
    AutoCompactMaxTokens,
    CoordinatorAutoCompactMaxTokens,
    WorkerAutoCompactMaxTokens,
    LimitWorkerTokens,
    LimitSessionUsd,
    LimitTreeUsd,
    LimitWarnPercent,
    LimitMaxChildren,
    LimitMaxDepth,
    LimitSessionTokens,
    LimitRoleTokens(RoleSlot),
    LimitRoleUsd(RoleSlot),
    SpawnMaxLiveChildren,
    HandoffWarnPercent,
    HandoffAuto,
    SessionsArchiveMax,
    SessionsArchiveDays,
    AutoTitle,
    PromptSuggestions,
    ReviewerAutoCompactMaxTokens,
    AutoCompactIdleMinTokens,
    DefaultMaxAgentPermission,
    WebCompanion,
    WebPort,
    ListenAddr,
    ListenAllowPublic,
    XHostPairedHosts,
    KeepAwake,
    Autostart,
    UpdateCheck,
    SandboxMode,
    SandboxNetwork,
    /// Whether the open project is in `defaults.trusted_projects`.
    TrustProject,
    RiskForcePush,
    RiskSshKey,
    RiskDelete,
    PolicyDeny,
    PolicyAllow,
    Language,
    Theme,
    TuiLayout,
    TuiNotifyCommand,
    TuiNotifyMinTurn,
    TuiPromptTimes,
    WebAcceptMasterToken,
    XHostName,
    XHostAllowPairing,
    ScratchMaxSessions,
    ScratchMaxMb,
    ScratchTtlHours,
    /// The row of the playbook at this position; not in `ITEMS`, see `Settings::items`.
    PlaybookEnabled(usize),
    /// Has no row of its own: what `e` edits on the playbook's row.
    PlaybookDescription(usize),
}

pub(crate) const ITEMS: [Item; 135] = [
    Item::DefaultAgent,
    Item::DefaultRole,
    Item::DefaultPermission,
    Item::DefaultMaxAgentPermission,
    Item::WorkerOrder1,
    Item::WorkerOrder2,
    Item::WorkerOrder3,
    Item::WorkerOrder4,
    Item::TargetAgent,
    Item::AgentBin,
    Item::Model,
    Item::List(ListKey::AgentModels),
    Item::Effort,
    Item::List(ListKey::AgentArgs),
    Item::List(ListKey::AgentEnv),
    Item::List(ListKey::AgentAllowedTools),
    Item::List(ListKey::AgentDisallowedTools),
    Item::AgentSandbox,
    Item::Role(RoleSlot::Coordinator, RoleField::Agent),
    Item::Role(RoleSlot::Coordinator, RoleField::Model),
    Item::Role(RoleSlot::Coordinator, RoleField::Effort),
    Item::Role(RoleSlot::Coordinator, RoleField::Permission),
    Item::Role(RoleSlot::Coordinator, RoleField::ReadOnly),
    Item::List(ListKey::RoleAllow(RoleSlot::Coordinator)),
    Item::List(ListKey::RoleBlock(RoleSlot::Coordinator)),
    Item::Role(RoleSlot::Coordinator, RoleField::Instructions),
    Item::Role(RoleSlot::Worker, RoleField::Agent),
    Item::Role(RoleSlot::Worker, RoleField::Model),
    Item::Role(RoleSlot::Worker, RoleField::Effort),
    Item::Role(RoleSlot::Worker, RoleField::Permission),
    Item::Role(RoleSlot::Worker, RoleField::ReadOnly),
    Item::List(ListKey::RoleAllow(RoleSlot::Worker)),
    Item::List(ListKey::RoleBlock(RoleSlot::Worker)),
    Item::Role(RoleSlot::Worker, RoleField::Instructions),
    Item::SpawnWorktree,
    Item::SpawnConfirm,
    Item::SpawnMaxEffort,
    Item::List(ListKey::SpawnAllow),
    Item::SharedCargoTarget,
    Item::SharedWorktreeDeps,
    Item::List(ListKey::SymlinkPaths),
    Item::MergeStrategy,
    Item::GitPreMerge,
    Item::GitAutoMergeQueue,
    Item::GitAutoResolve,
    Item::ReviewMode,
    Item::ReviewSpawnIfMissing,
    Item::ReviewGateMerge,
    Item::ReviewMaxRounds,
    Item::Role(RoleSlot::Reviewer, RoleField::Agent),
    Item::Role(RoleSlot::Reviewer, RoleField::Model),
    Item::ReviewPreferDifferentAgent,
    Item::Role(RoleSlot::Reviewer, RoleField::Effort),
    Item::Role(RoleSlot::Reviewer, RoleField::Permission),
    Item::Role(RoleSlot::Reviewer, RoleField::ReadOnly),
    Item::List(ListKey::RoleAllow(RoleSlot::Reviewer)),
    Item::List(ListKey::RoleBlock(RoleSlot::Reviewer)),
    Item::Role(RoleSlot::Reviewer, RoleField::Instructions),
    Item::ReviewSuggestMinLines,
    Item::ReviewSuggestPaths,
    Item::ReviewAutoArchive,
    Item::ReviewReadOnlySandbox,
    Item::List(ListKey::ReviewFocus),
    Item::CollabInstructions,
    Item::CollabDelegation,
    Item::InjectSkill,
    Item::TokenHints,
    Item::CollabExtra,
    Item::CollabPromptFile,
    Item::AutoCompact,
    Item::AutoCompactMidTurn,
    Item::AutoCompactIdle,
    Item::AutoCompactIdleMinTokens,
    Item::List(ListKey::IdleRoles),
    Item::AutoCompactColdHintMinTokens,
    Item::AutoCompactThreshold,
    Item::AutoCompactMaxTokens,
    Item::CoordinatorAutoCompactMaxTokens,
    Item::WorkerAutoCompactMaxTokens,
    Item::ReviewerAutoCompactMaxTokens,
    Item::LimitWorkerTokens,
    Item::LimitSessionUsd,
    Item::LimitTreeUsd,
    Item::LimitWarnPercent,
    Item::LimitMaxChildren,
    Item::SpawnMaxLiveChildren,
    Item::LimitMaxDepth,
    Item::LimitSessionTokens,
    Item::LimitRoleTokens(RoleSlot::Coordinator),
    Item::LimitRoleTokens(RoleSlot::Reviewer),
    Item::LimitRoleUsd(RoleSlot::Coordinator),
    Item::LimitRoleUsd(RoleSlot::Worker),
    Item::LimitRoleUsd(RoleSlot::Reviewer),
    Item::HandoffWarnPercent,
    Item::HandoffAuto,
    Item::List(ListKey::HandoffFallback),
    Item::WebCompanion,
    Item::WebPort,
    Item::WebAcceptMasterToken,
    Item::ListenAddr,
    Item::ListenAllowPublic,
    Item::XHostPairedHosts,
    Item::XHostName,
    Item::XHostAllowPairing,
    Item::ScratchMaxSessions,
    Item::ScratchMaxMb,
    Item::ScratchTtlHours,
    Item::KeepAwake,
    Item::Autostart,
    Item::AutoResume,
    Item::ResumeAfterQuota,
    Item::UpdateCheck,
    Item::SessionsArchiveMax,
    Item::SessionsArchiveDays,
    Item::AutoTitle,
    Item::PromptSuggestions,
    Item::SandboxMode,
    Item::SandboxNetwork,
    Item::List(ListKey::SandboxExtraRwPaths),
    Item::TrustProject,
    Item::List(ListKey::TrustedProjects),
    Item::RiskForcePush,
    Item::RiskSshKey,
    Item::RiskDelete,
    Item::PolicyDeny,
    Item::PolicyAllow,
    Item::Language,
    Item::Theme,
    Item::List(ListKey::ThemeColors),
    Item::TuiLayout,
    Item::List(ListKey::Notify),
    Item::TuiNotifyCommand,
    Item::TuiNotifyMinTurn,
    Item::TuiPromptTimes,
    Item::List(ListKey::HiddenProjects),
];

const AGENTS: [&str; 5] = ["opencode", "claude", "codex", "antigravity", "copilot"];

/// Installed built-in agents (the settings panel lists only these).
fn installed_agents() -> Vec<&'static str> {
    AGENTS
        .iter()
        .copied()
        .filter(|a| AgentKind::parse(a).is_some_and(|k| ertangle_adapter::is_installed(&k)))
        .collect()
}

type LiveModels =
    std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<(String, String)>>>>;

/// Open value-picker list: type to filter, Up/Down to select, Enter to apply.
#[derive(Default)]
pub(crate) struct Sub {
    pub filter: String,
    pub cursor: usize,
    /// Second step of a two-step picker: the entry or color token whose value is being picked.
    pub step: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Scope {
    Global,
    Project(std::path::PathBuf),
}

pub(crate) struct Settings {
    pub sub: Option<Sub>,
    /// Model list queried from the agent CLI (populated by a background thread; `opencode models` etc. may take a few seconds).
    live: LiveModels,
    requested: std::collections::HashSet<String>,
    pub cursor: usize,
    /// Agent to which the "default model / effort" rows apply.
    pub agent: String,
    pub scope: Scope,
    pub project_root: std::path::PathBuf,
    pub local_cfg: Config,
    /// `local_cfg` without the keys that are ignored, as the project is not trusted.
    applied_local_cfg: Config,
    project_trusted: bool,
    pub cfg: Config,
    /// Theme in effect when the panel opened; `Esc` restores it after live previews.
    saved_theme: crate::theme::Theme,
    saved_theme_name: String,
    /// Theme currently previewed but not yet persisted (T159).
    preview_theme: Option<String>,
    /// Global `config.toml` this panel reads and writes.
    global_path: std::path::PathBuf,
    /// `[cross_host]` state from the daemon; `None` until the first `XHostStatus` frame (T161).
    pub xhost: Option<XHostStatus>,
    /// Whether the daemon starts at boot, read from disk (not a config key).
    pub autostart: bool,
    /// Approval rules from the global `policy.toml`, or why they cannot be read.
    policy: Result<PolicyEngine, String>,
    /// The project's own rules.
    local_policy: Result<PolicyEngine, String>,
}

#[cfg(test)]
pub(crate) fn config_path() -> std::path::PathBuf {
    crate::paths::config_dir().join("config.toml")
}

pub(crate) fn project_config_path(project_root: &std::path::Path) -> std::path::PathBuf {
    ertangle_daemon::config::repo_config_path(project_root)
}

pub(crate) fn open(app: &mut App) {
    let project_root = app.active_project.clone();
    let global_dir = crate::paths::config_dir();
    let local_cfg = Config::load_file(&project_config_path(&project_root));
    let cfg = Config::load(&global_dir, &project_root);
    let agent = app
        .selected_kind_id()
        .or_else(|| cfg.defaults.agent.clone())
        .unwrap_or_else(|| "claude".into());
    let policy_dir = app.global_config_path.parent().unwrap_or(&global_dir);
    let mut s = Settings {
        policy: ertangle_daemon::load_policy(policy_dir),
        local_policy: ertangle_daemon::load_local_policy(&project_root),
        sub: None,
        live: Default::default(),
        requested: Default::default(),
        cursor: 0,
        agent,
        scope: Scope::Global,
        project_root,
        local_cfg,
        applied_local_cfg: Config::default(),
        project_trusted: false,
        cfg: Config::load_file(&app.global_config_path),
        saved_theme: app.theme.clone(),
        saved_theme_name: app.theme_name.clone(),
        preview_theme: None,
        global_path: app.global_config_path.clone(),
        xhost: app.xhost.status.clone(),
        autostart: crate::autostart::enabled(),
    };
    s.reload_trust();
    let target_agent = s.agent.clone();
    s.fetch_models_for(&target_agent);
    s.fetch_role_models();
    app.settings = Some(s);
    app.mode = Mode::Settings;
    app.xhost.refresh = true;
}

/// Open the panel with the cursor on the cross-host section.
pub(crate) fn open_cross_host(app: &mut App) {
    open_at(app, Item::XHostPairedHosts);
}

/// Open the panel with the cursor on `item`.
pub(crate) fn open_at(app: &mut App, item: Item) {
    open(app);
    if let (Some(s), Some(pos)) = (app.settings.as_mut(), ITEMS.iter().position(|i| *i == item)) {
        s.cursor = pos;
    }
}

impl Settings {
    /// Every row: the fixed ones, then one per playbook.
    pub(crate) fn items(&self) -> Vec<Item> {
        let mut items = ITEMS.to_vec();
        items.extend((0..self.cfg.all_playbooks().len()).map(Item::PlaybookEnabled));
        items
    }

    /// The row the cursor is on, or what its open text field edits.
    pub(crate) fn item(&self) -> Option<Item> {
        if let Some(&item) = ITEMS.get(self.cursor) {
            return Some(item);
        }
        match self.items().get(self.cursor).copied() {
            // The row itself is a switch, so an open field on it is the description.
            Some(Item::PlaybookEnabled(n)) if self.sub.is_some() => {
                Some(Item::PlaybookDescription(n))
            }
            item => item,
        }
    }

    fn playbook(&self, n: usize) -> Option<(String, PlaybookConfig)> {
        self.cfg.all_playbooks().into_iter().nth(n)
    }

    fn playbook_name(&self, n: usize) -> String {
        self.playbook(n).map(|(name, _)| name).unwrap_or_default()
    }

    /// Configured agent of `role`, if non-empty.
    fn role_agent(&self, role: RoleSlot) -> Option<String> {
        self.cfg
            .roles
            .get(role.id())
            .and_then(|r| r.agent.as_deref())
            .filter(|a| !a.is_empty())
            .map(str::to_string)
    }

    fn fetch_role_models(&mut self) {
        for role in [RoleSlot::Coordinator, RoleSlot::Worker, RoleSlot::Reviewer] {
            if let Some(agent) = self.role_agent(role) {
                self.fetch_models_for(&agent);
            }
        }
    }

    /// Query the model list for `agent` in the background (queried at most once per agent).
    fn fetch_models_for(&mut self, agent: &str) {
        let Some(kind) = AgentKind::parse(agent) else {
            return;
        };
        if !LIVE_KINDS.contains(&agent) || !self.requested.insert(agent.to_string()) {
            return;
        }
        let (live, name) = (self.live.clone(), agent.to_string());
        std::thread::spawn(move || {
            let found = crate::menu::query_models(&kind);
            if let Ok(mut m) = live.lock() {
                m.insert(name, found);
            }
        });
    }

    pub(crate) fn loading_models_pub(&self) -> bool {
        self.loading_models_for(&self.agent)
    }

    fn loading_models_for(&self, agent: &str) -> bool {
        LIVE_KINDS.contains(&agent) && !self.live.lock().is_ok_and(|m| m.contains_key(agent))
    }
}

/// Agent whose model list is queried from its CLI.
const LIVE_KINDS: [&str; 3] = ["opencode", "antigravity", "codex"];

pub(crate) const TAB_COUNT: usize = 9;

pub(crate) fn tab_title(tab: usize) -> String {
    match tab {
        0 => tr!("1: Agent"),
        1 => tr!("2: 角色"),
        2 => tr!("3: Spawn & Git"),
        3 => tr!("4: 審查"),
        4 => tr!("5: 協作"),
        5 => tr!("6: 用量"),
        6 => tr!("7: 連線"),
        7 => tr!("8: 系統"),
        _ => tr!("9: 介面"),
    }
}

impl Item {
    /// Tab index (`0..TAB_COUNT`) that this setting belongs to.
    pub(crate) fn tab(self) -> usize {
        match self {
            Item::DefaultAgent
            | Item::DefaultRole
            | Item::DefaultPermission
            | Item::DefaultMaxAgentPermission
            | Item::WorkerOrder1
            | Item::WorkerOrder2
            | Item::WorkerOrder3
            | Item::WorkerOrder4
            | Item::TargetAgent
            | Item::AgentBin
            | Item::Model
            | Item::Effort
            | Item::AgentSandbox
            | Item::List(
                ListKey::AgentModels
                | ListKey::AgentArgs
                | ListKey::AgentEnv
                | ListKey::AgentAllowedTools
                | ListKey::AgentDisallowedTools,
            ) => 0,
            Item::Role(RoleSlot::Coordinator | RoleSlot::Worker, _)
            | Item::List(
                ListKey::RoleAllow(RoleSlot::Coordinator | RoleSlot::Worker)
                | ListKey::RoleBlock(RoleSlot::Coordinator | RoleSlot::Worker),
            ) => 1,
            Item::SpawnWorktree
            | Item::SpawnConfirm
            | Item::SpawnMaxEffort
            | Item::SharedCargoTarget
            | Item::SharedWorktreeDeps
            | Item::MergeStrategy
            | Item::GitPreMerge
            | Item::GitAutoMergeQueue
            | Item::GitAutoResolve
            | Item::PlaybookEnabled(_)
            | Item::PlaybookDescription(_)
            | Item::List(ListKey::SpawnAllow | ListKey::SymlinkPaths) => 2,
            Item::ReviewMode
            | Item::ReviewSpawnIfMissing
            | Item::ReviewGateMerge
            | Item::ReviewMaxRounds
            | Item::ReviewPreferDifferentAgent
            | Item::ReviewSuggestMinLines
            | Item::ReviewSuggestPaths
            | Item::ReviewAutoArchive
            | Item::ReviewReadOnlySandbox
            | Item::Role(RoleSlot::Reviewer, _)
            | Item::List(
                ListKey::RoleAllow(RoleSlot::Reviewer)
                | ListKey::RoleBlock(RoleSlot::Reviewer)
                | ListKey::ReviewFocus,
            ) => 3,
            Item::CollabInstructions
            | Item::CollabDelegation
            | Item::InjectSkill
            | Item::TokenHints
            | Item::CollabExtra
            | Item::CollabPromptFile
            | Item::AutoCompact
            | Item::AutoCompactMidTurn
            | Item::AutoCompactIdle
            | Item::AutoCompactIdleMinTokens
            | Item::AutoCompactColdHintMinTokens
            | Item::AutoCompactThreshold
            | Item::AutoCompactMaxTokens
            | Item::CoordinatorAutoCompactMaxTokens
            | Item::WorkerAutoCompactMaxTokens
            | Item::ReviewerAutoCompactMaxTokens
            | Item::List(ListKey::IdleRoles) => 4,
            Item::LimitWorkerTokens
            | Item::LimitSessionUsd
            | Item::LimitTreeUsd
            | Item::LimitWarnPercent
            | Item::LimitMaxChildren
            | Item::SpawnMaxLiveChildren
            | Item::LimitMaxDepth
            | Item::LimitSessionTokens
            | Item::LimitRoleTokens(_)
            | Item::LimitRoleUsd(_)
            | Item::HandoffWarnPercent
            | Item::HandoffAuto
            | Item::List(ListKey::HandoffFallback) => 5,
            Item::WebCompanion
            | Item::WebPort
            | Item::WebAcceptMasterToken
            | Item::ListenAddr
            | Item::ListenAllowPublic
            | Item::XHostPairedHosts
            | Item::XHostName
            | Item::XHostAllowPairing
            | Item::ScratchMaxSessions
            | Item::ScratchMaxMb
            | Item::ScratchTtlHours => 6,
            Item::KeepAwake
            | Item::Autostart
            | Item::AutoResume
            | Item::ResumeAfterQuota
            | Item::AutoTitle
            | Item::PromptSuggestions
            | Item::UpdateCheck
            | Item::SessionsArchiveMax
            | Item::SessionsArchiveDays
            | Item::SandboxMode
            | Item::SandboxNetwork
            | Item::RiskForcePush
            | Item::RiskSshKey
            | Item::RiskDelete
            | Item::PolicyDeny
            | Item::PolicyAllow
            | Item::TrustProject
            | Item::List(ListKey::SandboxExtraRwPaths | ListKey::TrustedProjects) => 7,
            Item::Language
            | Item::Theme
            | Item::TuiLayout
            | Item::TuiNotifyCommand
            | Item::TuiNotifyMinTurn
            | Item::TuiPromptTimes
            | Item::List(ListKey::ThemeColors | ListKey::Notify | ListKey::HiddenProjects) => 8,
        }
    }

    /// Return the section title if this item is the first row of a section (settings panel draws a header above it).
    pub(crate) fn section(self) -> Option<String> {
        Some(match self {
            Item::DefaultAgent => tr!("新 session 預設值"),
            Item::WorkerOrder1 => {
                tr!("Worker 啟動順序")
            }
            Item::TargetAgent => tr!("各 agent 的預設值"),
            Item::Role(RoleSlot::Coordinator, RoleField::Agent) => tr!("Coordinator 角色"),
            Item::Role(RoleSlot::Worker, RoleField::Agent) => tr!("Worker 角色"),
            Item::SpawnWorktree => tr!("子 session"),
            Item::MergeStrategy => tr!("Git 與 worktree"),
            Item::ReviewMode => tr!("自動程式碼審查"),
            Item::CollabInstructions => tr!("協作說明"),
            Item::AutoCompact => tr!("上下文"),
            Item::LimitWorkerTokens => tr!("用量上限"),
            Item::HandoffWarnPercent => tr!("額度換手"),
            Item::SessionsArchiveMax => tr!("封存的 session"),
            Item::WebCompanion => tr!("Web 版"),
            Item::ListenAddr => tr!("遠端連線"),
            Item::XHostPairedHosts => tr!("跨主機"),
            Item::KeepAwake => tr!("電源"),
            Item::Autostart => tr!("啟動"),
            Item::UpdateCheck => tr!("更新"),
            Item::SandboxMode => tr!("外層沙箱 (OS Sandbox)"),
            Item::RiskForcePush => tr!("核准規則 (policy.toml)"),
            Item::Language => tr!("介面"),
            Item::PlaybookEnabled(0) => tr!("Playbook 團隊範本"),
            _ => return None,
        })
    }

    /// 0-based index of the worker priority slot.
    fn worker_slot(self) -> Option<usize> {
        match self {
            Item::WorkerOrder1 => Some(0),
            Item::WorkerOrder2 => Some(1),
            Item::WorkerOrder3 => Some(2),
            Item::WorkerOrder4 => Some(3),
            _ => None,
        }
    }

    pub(crate) fn label(self, s: &Settings) -> String {
        match self {
            Item::Role(RoleSlot::Reviewer, RoleField::Model) => {
                match s.role_agent(RoleSlot::Reviewer) {
                    Some(a) => tr!("Reviewer model ({agent})", agent = a),
                    None => tr!("Reviewer model"),
                }
            }
            Item::Role(RoleSlot::Reviewer, RoleField::Agent) => tr!("Reviewer agent"),
            Item::Role(RoleSlot::Reviewer, field) => {
                tr!("Reviewer {field}", field = role_field_label(field))
            }
            Item::Role(_, field) => role_field_label(field),
            Item::List(ListKey::RoleAllow(RoleSlot::Reviewer)) => {
                tr!("Reviewer 允許的 model")
            }
            Item::List(ListKey::RoleBlock(RoleSlot::Reviewer)) => {
                tr!("Reviewer 封鎖的 model")
            }
            Item::List(ListKey::RoleAllow(_)) => tr!("允許的 model"),
            Item::List(ListKey::RoleBlock(_)) => tr!("封鎖的 model"),
            Item::List(ListKey::SpawnAllow) => tr!("免確認的 model"),
            Item::List(ListKey::ReviewFocus) => tr!("審查重點"),
            Item::List(ListKey::SymlinkPaths) => tr!("worktree 連結路徑"),
            Item::List(ListKey::HandoffFallback) => tr!("換手目標"),
            Item::List(ListKey::IdleRoles) => tr!("閒置 compact 的角色"),
            Item::List(ListKey::AgentModels) => tr!("{agent} 的候選 model", agent = s.agent),
            Item::List(ListKey::AgentArgs) => tr!("{agent} 的額外參數", agent = s.agent),
            Item::List(ListKey::AgentEnv) => tr!("{agent} 的環境變數", agent = s.agent),
            Item::List(ListKey::AgentAllowedTools) => tr!("{agent} 允許的工具", agent = s.agent),
            Item::List(ListKey::AgentDisallowedTools) => {
                tr!("{agent} 禁用的工具", agent = s.agent)
            }
            Item::List(ListKey::SandboxExtraRwPaths) => tr!("額外可寫入路徑"),
            Item::DefaultAgent => tr!("預設 agent"),
            Item::DefaultRole => tr!("預設角色"),
            Item::DefaultPermission => tr!("預設權限"),
            Item::WorkerOrder1 => tr!("第 1 順位"),
            Item::WorkerOrder2 => tr!("第 2 順位"),
            Item::WorkerOrder3 => tr!("第 3 順位"),
            Item::WorkerOrder4 => tr!("第 4 順位"),
            Item::TargetAgent => tr!("設定對象"),
            Item::AgentBin => tr!("{agent} 的執行檔", agent = s.agent),
            Item::Model => tr!("{agent} 的預設 model", agent = s.agent),
            Item::Effort => tr!("{agent} 的預設 effort", agent = s.agent),
            Item::AgentSandbox => tr!("{agent} 的內建沙箱", agent = s.agent),
            Item::SpawnWorktree => tr!("使用獨立 worktree"),
            Item::SpawnConfirm => tr!("高消耗時的確認"),
            Item::SpawnMaxEffort => tr!("免確認的 effort 上限"),
            Item::AutoResume => tr!("自動接續中斷的 session"),
            Item::ResumeAfterQuota => tr!("額度重置後自動接續"),
            Item::AutoTitle => tr!("自動命名 session"),
            Item::PromptSuggestions => tr!("建議下一則提示詞"),
            Item::SharedCargoTarget => tr!("共用 cargo target"),
            Item::MergeStrategy => tr!("worktree 合併策略"),
            Item::ReviewMode => tr!("自動審查觸發時機"),
            Item::ReviewSpawnIfMissing => tr!("沒有 Reviewer 時自動建立"),
            Item::ReviewGateMerge => tr!("自動合併前須通過審查"),
            Item::ReviewMaxRounds => tr!("退回修改的輪數上限"),
            Item::SharedWorktreeDeps => tr!("worktree 共用相依套件"),
            Item::GitPreMerge => tr!("合併前驗證指令"),
            Item::GitAutoMergeQueue => tr!("自動合併佇列"),
            Item::GitAutoResolve => tr!("自動解決合併衝突"),
            Item::ReviewAutoArchive => tr!("審查後封存 Reviewer"),
            Item::ReviewReadOnlySandbox => tr!("Reviewer 唯讀沙箱"),
            Item::CollabExtra => tr!("附加協作說明"),
            Item::CollabPromptFile => tr!("協作說明檔案"),
            Item::ReviewPreferDifferentAgent => tr!("優先避開與 worker 相同的 agent"),
            Item::ReviewSuggestMinLines => tr!("建議審查行數門檻"),
            Item::ReviewSuggestPaths => tr!("建議審查路徑條件"),
            Item::CollabInstructions => tr!("注入協作說明"),
            Item::CollabDelegation => tr!("分派 worker 策略"),
            Item::InjectSkill => tr!("附上 ertangle-ade skill"),
            Item::TokenHints => tr!("附上省 token 提示"),
            Item::AutoCompact => tr!("上下文快滿時自動 compact"),
            Item::AutoCompactMidTurn => tr!("長回合中途 compact"),
            Item::AutoCompactIdle => tr!("閒置自動 compact"),
            Item::AutoCompactColdHintMinTokens => tr!("冷快取提示 token 門檻"),
            Item::AutoCompactThreshold => tr!("自動 compact 門檻"),
            Item::AutoCompactMaxTokens => tr!("自動 compact token 上限"),
            Item::CoordinatorAutoCompactMaxTokens => tr!("Coordinator compact 上限"),
            Item::WorkerAutoCompactMaxTokens => tr!("Worker compact 上限"),
            Item::LimitWorkerTokens => tr!("每個 worker 的 token 上限"),
            Item::LimitSessionUsd => tr!("每個 session 的成本上限 (美元)"),
            Item::LimitTreeUsd => tr!("含子 agent 的成本上限 (美元)"),
            Item::LimitWarnPercent => tr!("接近上限時提醒的門檻"),
            Item::LimitMaxChildren => tr!("同時執行的子 agent 數"),
            Item::LimitMaxDepth => tr!("子 agent 層數上限"),
            Item::LimitSessionTokens => tr!("各角色的 token 上限"),
            Item::LimitRoleTokens(role) => tr!("{role} 的 token 上限", role = role.id()),
            Item::LimitRoleUsd(role) => tr!("{role} 的成本上限 (美元)", role = role.id()),
            Item::SpawnMaxLiveChildren => tr!("子 session 數上限 (預設值)"),
            Item::HandoffWarnPercent => tr!("額度警告門檻"),
            Item::HandoffAuto => tr!("額度用完自動換手"),
            Item::SessionsArchiveMax => tr!("保留的封存數量"),
            Item::SessionsArchiveDays => tr!("保留天數"),
            Item::ReviewerAutoCompactMaxTokens => tr!("Reviewer compact 上限"),
            Item::AutoCompactIdleMinTokens => tr!("閒置 compact 的 token 門檻"),
            Item::DefaultMaxAgentPermission => tr!("agent 子 session 權限上限"),
            Item::WebCompanion => tr!("監聽位址"),
            Item::WebPort => tr!("連接埠"),
            Item::ListenAddr => tr!("監聽位址"),
            Item::ListenAllowPublic => tr!("允許公開位址"),
            Item::XHostPairedHosts => tr!("已配對主機與裝置"),
            Item::KeepAwake => tr!("防止系統休眠"),
            Item::Autostart => tr!("開機自動執行"),
            Item::UpdateCheck => tr!("檢查新版本"),
            Item::SandboxMode => tr!("沙箱模式"),
            Item::SandboxNetwork => tr!("允許網路存取"),
            Item::RiskForcePush => tr!("強制 push"),
            Item::RiskSshKey => tr!("存取 SSH 金鑰"),
            Item::RiskDelete => tr!("刪除專案外的目錄"),
            Item::PolicyDeny => tr!("拒絕 (deny)"),
            Item::PolicyAllow => tr!("允許 (allow)"),
            Item::Language => tr!("介面語言"),
            Item::Theme => tr!("主題"),
            Item::List(ListKey::ThemeColors) => tr!("主題顏色覆寫"),
            Item::TuiLayout => tr!("版面配置"),
            Item::List(ListKey::Notify) => tr!("通知方式"),
            Item::TuiNotifyCommand => tr!("通知指令"),
            Item::TuiNotifyMinTurn => tr!("完成通知的最短回合秒數"),
            Item::TuiPromptTimes => tr!("顯示 prompt 時間"),
            Item::List(ListKey::HiddenProjects) => tr!("隱藏的專案"),
            Item::TrustProject => tr!("信任此專案"),
            Item::List(ListKey::TrustedProjects) => tr!("信任的專案"),
            Item::WebAcceptMasterToken => tr!("接受長期遠端 token"),
            Item::XHostName => tr!("本機對外名稱"),
            Item::XHostAllowPairing => tr!("接受配對要求"),
            Item::ScratchMaxSessions => tr!("scratch session 數上限"),
            Item::ScratchMaxMb => tr!("scratch 容量上限 (MB)"),
            Item::ScratchTtlHours => tr!("scratch 保留時數"),
            Item::PlaybookEnabled(n) => s.playbook_name(n),
            Item::PlaybookDescription(n) => tr!("{name} 的說明", name = s.playbook_name(n)),
        }
    }

    /// Currently stored value (empty string = unset).
    pub(crate) fn current(self, s: &Settings) -> String {
        let c = &s.cfg;
        let agent = c.agents.get(&s.agent);
        match self {
            Item::Role(role, field) => role_value(c, role, field),
            Item::List(list) if list.keeps_empty() && list.entries(c, &s.agent).is_empty() => {
                tr!("(無)")
            }
            Item::List(_) => self.rules_summary(s),
            Item::SharedWorktreeDeps => on_off(c.agent_spawn.shared_worktree_deps()),
            Item::GitPreMerge => c.git.pre_merge_command.clone().unwrap_or_default(),
            Item::GitAutoMergeQueue => on_off(c.git.auto_merge_queue()),
            Item::GitAutoResolve => on_off(c.git.auto_resolve_conflicts()),
            Item::ReviewAutoArchive => on_off(c.review.auto_archive_ephemeral()),
            Item::ReviewReadOnlySandbox => on_off(c.review.read_only_sandbox()),
            Item::CollabExtra => c.collab.extra.clone().unwrap_or_default(),
            Item::CollabPromptFile => c.collab.prompt_file.clone().unwrap_or_default(),
            Item::DefaultAgent => c.defaults.agent.clone().unwrap_or_default(),
            Item::DefaultRole => c.defaults.role.clone().unwrap_or_default(),
            Item::DefaultPermission => c.defaults.permission.clone().unwrap_or_default(),
            Item::WorkerOrder1 | Item::WorkerOrder2 | Item::WorkerOrder3 | Item::WorkerOrder4 => {
                let n = self.worker_slot().unwrap_or(0);
                c.defaults.worker_order.get(n).cloned().unwrap_or_default()
            }
            Item::TargetAgent => s.agent.clone(),
            Item::AgentBin => agent.and_then(|a| a.bin.clone()).unwrap_or_default(),
            Item::Model => agent.and_then(|a| a.model.clone()).unwrap_or_default(),
            Item::Effort => agent.and_then(|a| a.effort.clone()).unwrap_or_default(),
            Item::AgentSandbox => agent.and_then(|a| a.sandbox.clone()).unwrap_or_default(),
            Item::SpawnWorktree => on_off(c.agent_spawn.worktree()),
            Item::SpawnConfirm => c.agent_spawn.confirm().to_string(),
            Item::SpawnMaxEffort => c.agent_spawn.max_effort().to_string(),
            Item::AutoResume => on_off(c.agent_spawn.auto_resume()),
            Item::ResumeAfterQuota => on_off(c.agent_spawn.resume_after_quota()),
            Item::AutoTitle => on_off(c.sessions.auto_title()),
            Item::PromptSuggestions => on_off(c.sessions.prompt_suggestions()),
            Item::AutoCompact => on_off(c.auto_compact.enabled()),
            Item::AutoCompactMidTurn => on_off(c.auto_compact.mid_turn()),
            Item::AutoCompactIdle => c.auto_compact.idle_minutes().unwrap_or(0).to_string(),
            Item::AutoCompactColdHintMinTokens => c.auto_compact.cold_hint_min_tokens().to_string(),
            Item::AutoCompactThreshold => c.auto_compact.threshold_percent().to_string(),
            Item::AutoCompactMaxTokens => c
                .auto_compact
                .max_tokens
                .map(|n| n.to_string())
                .unwrap_or_default(),
            Item::CoordinatorAutoCompactMaxTokens => c
                .roles
                .get(Role::Coordinator.id())
                .and_then(|r| r.auto_compact_max_tokens)
                .map(|n| n.to_string())
                .unwrap_or_default(),
            Item::WorkerAutoCompactMaxTokens => c
                .roles
                .get(Role::Worker.id())
                .and_then(|r| r.auto_compact_max_tokens)
                .map(|n| n.to_string())
                .unwrap_or_default(),
            Item::LimitWorkerTokens => c
                .roles
                .get(Role::Worker.id())
                .and_then(|r| r.session_tokens)
                .map(|n| n.to_string())
                .unwrap_or_default(),
            Item::LimitSessionUsd => number_or_unset(c.limits.session_usd),
            Item::LimitTreeUsd => number_or_unset(c.limits.tree_usd),
            Item::LimitWarnPercent => number_or_unset(c.limits.warn_percent),
            Item::LimitMaxChildren => number_or_unset(c.limits.max_children),
            Item::LimitMaxDepth => number_or_unset(c.limits.max_depth),
            Item::LimitSessionTokens => number_or_unset(c.limits.session_tokens),
            Item::LimitRoleTokens(role) => {
                number_or_unset(c.roles.get(role.id()).and_then(|r| r.session_tokens))
            }
            Item::LimitRoleUsd(role) => {
                number_or_unset(c.roles.get(role.id()).and_then(|r| r.session_usd))
            }
            Item::SpawnMaxLiveChildren => number_or_unset(c.agent_spawn.max_live_children),
            Item::HandoffWarnPercent => number_or_unset(c.handoff.warn_percent),
            Item::HandoffAuto => on_off(c.handoff.auto.unwrap_or(false)),
            Item::TrustProject => on_off(s.project_trusted),
            Item::SessionsArchiveMax => number_or_unset(c.sessions.archive_max),
            Item::SessionsArchiveDays => number_or_unset(c.sessions.archive_max_days),
            Item::ReviewerAutoCompactMaxTokens => number_or_unset(
                c.roles
                    .get(Role::Reviewer.id())
                    .and_then(|r| r.auto_compact_max_tokens),
            ),
            Item::AutoCompactIdleMinTokens => c.auto_compact.idle_min_tokens().to_string(),
            Item::DefaultMaxAgentPermission => {
                c.defaults.max_agent_permission.clone().unwrap_or_default()
            }
            Item::SharedCargoTarget => on_off(c.agent_spawn.shared_cargo_target()),
            Item::MergeStrategy => c
                .git
                .merge_strategy
                .map(|s| s.to_string())
                .unwrap_or_default(),
            Item::ReviewMode => c.review.mode().id().to_string(),
            Item::ReviewSpawnIfMissing => on_off(c.review.spawn_if_missing()),
            Item::ReviewGateMerge => on_off(c.review.gate_merge()),
            Item::ReviewMaxRounds => c.review.max_rounds().to_string(),
            Item::ReviewPreferDifferentAgent => on_off(c.review.prefer_different_agent()),
            Item::ReviewSuggestMinLines => c
                .review
                .suggest
                .min_lines
                .map(|n| n.to_string())
                .unwrap_or_default(),
            Item::ReviewSuggestPaths => match c.review.suggest.paths.as_deref() {
                None => String::new(),
                Some([]) => "[]".to_string(),
                Some(paths) => paths.join(", "),
            },
            Item::CollabInstructions => on_off(c.collab.instructions != Some(false)),
            Item::CollabDelegation => c
                .collab
                .delegation
                .map(|d| d.to_string())
                .unwrap_or_default(),
            Item::InjectSkill => on_off(c.collab.inject_skill == Some(true)),
            Item::TokenHints => on_off(c.collab.token_hints == Some(true)),
            Item::WebCompanion => {
                if c.web.enabled == Some(false) {
                    "".into()
                } else {
                    c.web.addr.clone().unwrap_or_else(|| {
                        if c.web.enabled == Some(true) {
                            "tailscale".into()
                        } else {
                            "".into()
                        }
                    })
                }
            }
            Item::WebPort => c.web.port.map(|p| p.to_string()).unwrap_or_default(),
            Item::ListenAddr => {
                if c.listen.is_enabled() {
                    c.listen.resolved_addr()
                } else {
                    "".into()
                }
            }
            Item::ListenAllowPublic => on_off(c.listen.allow_public()),
            Item::XHostPairedHosts => self.xhost_current(s),
            Item::KeepAwake => on_off(c.power.keep_awake()),
            Item::Autostart => on_off(s.autostart),
            Item::UpdateCheck => on_off(c.update.check()),
            Item::SandboxMode => c.sandbox.mode().id().to_string(),
            Item::SandboxNetwork => on_off(c.sandbox.allow_network()),
            Item::RiskForcePush | Item::RiskSshKey | Item::RiskDelete => self.risk_current(s),
            Item::PolicyDeny | Item::PolicyAllow => self.rules_summary(s),
            Item::Language => c.tui.language.clone().unwrap_or_default(),
            Item::Theme => c
                .tui
                .theme
                .clone()
                .unwrap_or_else(|| crate::theme::DEFAULT_THEME_NAME.to_string()),
            Item::TuiLayout => c.tui.layout.clone().unwrap_or_default(),
            Item::TuiNotifyCommand => c.tui.notify_command.clone().unwrap_or_default(),
            Item::TuiNotifyMinTurn => number_or_unset(c.tui.notify_min_turn_secs),
            Item::TuiPromptTimes => on_off(c.tui.prompt_times.unwrap_or(true)),
            Item::WebAcceptMasterToken => on_off(c.web.accept_master_token.unwrap_or(true)),
            Item::XHostName => c.cross_host.host_name.clone().unwrap_or_default(),
            Item::XHostAllowPairing => on_off(c.cross_host.allow_unauthenticated_pairing()),
            Item::ScratchMaxSessions => number_or_unset(c.cross_host.scratch_max_sessions),
            Item::ScratchMaxMb => number_or_unset(c.cross_host.scratch_max_mb),
            Item::ScratchTtlHours => number_or_unset(c.cross_host.scratch_ttl_hours),
            Item::PlaybookEnabled(n) => {
                on_off(s.playbook(n).is_some_and(|(_, pb)| pb.is_enabled()))
            }
            Item::PlaybookDescription(n) => s
                .playbook(n)
                .map(|(_, pb)| pb.description)
                .unwrap_or_default(),
        }
    }

    /// Available choices: `(stored_value, display_label)`.
    fn choices(self, s: &Settings) -> Vec<(String, String)> {
        let pair = |v: &str, l: &str| (v.to_string(), l.to_string());
        let mut out = match self {
            Item::List(_) => return self.rules(s),
            Item::Role(role, field) => role_choices(s, role, field),
            Item::GitPreMerge
            | Item::CollabExtra
            | Item::CollabPromptFile
            | Item::AgentBin
            | Item::TuiNotifyCommand
            | Item::PlaybookDescription(_) => {
                vec![pair("", &tr!("未設定"))]
            }
            Item::XHostName => {
                vec![pair(
                    "",
                    &tr!("預設 ({value})", value = tr!("系統主機名稱")),
                )]
            }
            Item::XHostPairedHosts => return Vec::new(),
            Item::TuiLayout => vec![
                pair("", &tr!("預設 ({value})", value = tr!("兩欄"))),
                pair("three", &tr!("三欄")),
                pair("two", &tr!("兩欄")),
                pair("tabs", &tr!("分頁")),
            ],
            Item::TuiNotifyMinTurn => number_choices(
                crate::notify::DEFAULT_MIN_TURN_SECS.to_string(),
                &["0", "5", "10", "30", "60", "300"],
            ),
            Item::ScratchMaxSessions => number_choices(
                CrossHostCfg::DEFAULT_SCRATCH_MAX_SESSIONS.to_string(),
                &["0", "1", "2", "4", "8", "16"],
            ),
            Item::ScratchMaxMb => number_choices(
                CrossHostCfg::DEFAULT_SCRATCH_MAX_MB.to_string(),
                &["512", "1024", "2048", "4096", "8192"],
            ),
            Item::ScratchTtlHours => number_choices(
                CrossHostCfg::DEFAULT_SCRATCH_TTL_HOURS.to_string(),
                &["1", "6", "24", "72", "168"],
            ),
            Item::PolicyDeny | Item::PolicyAllow => return self.rules(s),
            Item::RiskForcePush | Item::RiskSshKey | Item::RiskDelete => {
                // Nothing can be changed until the file is readable again.
                if self.rules_error(s).is_some() {
                    return Vec::new();
                }
                vec![
                    pair(RiskAction::Ask.id(), &tr!("先詢問")),
                    pair(RiskAction::Allow.id(), &tr!("允許")),
                    pair(RiskAction::Deny.id(), &tr!("拒絕")),
                ]
            }
            Item::WorkerOrder1 | Item::WorkerOrder2 | Item::WorkerOrder3 | Item::WorkerOrder4 => {
                // List only installed agents; any stored uninstalled value is still preserved by the out-of-list logic below.
                let mut v = vec![pair("", &tr!("未設定"))];
                v.extend(installed_agents().into_iter().map(|a| pair(a, a)));
                v
            }
            Item::DefaultAgent => {
                let mut v = vec![pair("", &tr!("未設定"))];
                v.extend(installed_agents().into_iter().map(|a| pair(a, a)));
                v
            }
            Item::DefaultRole => vec![
                pair("", &tr!("未設定 (coordinator)")),
                pair("coordinator", "coordinator"),
                pair("worker", "worker"),
                pair("reviewer", "reviewer"),
            ],
            Item::DefaultPermission => vec![
                pair("", &tr!("未設定 (auto)")),
                pair("ask", "ask"),
                pair("auto", "auto"),
                pair("bypass", "bypass"),
            ],
            Item::CollabDelegation => vec![
                pair("", &tr!("未設定 (balanced)")),
                pair("proactive", "proactive"),
                pair("balanced", "balanced"),
                pair("manual", "manual"),
            ],
            Item::TargetAgent => installed_agents().into_iter().map(|a| pair(a, a)).collect(),
            Item::Model => model_choices_for(s, &s.agent),
            Item::Effort => {
                let mut v = vec![pair("", &tr!("未設定"))];
                v.extend(ertangle_adapter::EFFORT_LEVELS.iter().map(|l| pair(l, l)));
                v
            }
            Item::AgentSandbox => vec![
                pair("", &tr!("未設定 (自動)")),
                pair("read-only", "read-only"),
                pair("workspace-write", "workspace-write"),
                pair("danger-full-access", "danger-full-access"),
            ],
            Item::SpawnWorktree
            | Item::ReviewSpawnIfMissing
            | Item::ReviewGateMerge
            | Item::ReviewPreferDifferentAgent
            | Item::CollabInstructions
            | Item::InjectSkill
            | Item::TokenHints
            | Item::AutoResume
            | Item::ResumeAfterQuota
            | Item::TuiPromptTimes
            | Item::AutoTitle
            | Item::PromptSuggestions
            | Item::AutoCompact
            | Item::AutoCompactMidTurn
            | Item::SharedCargoTarget
            | Item::SharedWorktreeDeps
            | Item::GitAutoMergeQueue
            | Item::GitAutoResolve
            | Item::ReviewAutoArchive
            | Item::ReviewReadOnlySandbox
            | Item::KeepAwake
            | Item::HandoffAuto
            | Item::Autostart
            | Item::UpdateCheck
            | Item::ListenAllowPublic
            | Item::WebAcceptMasterToken
            | Item::XHostAllowPairing
            | Item::PlaybookEnabled(_)
            | Item::TrustProject
            | Item::SandboxNetwork => {
                vec![pair("on", &tr!("開")), pair("off", &tr!("關"))]
            }
            Item::SandboxMode => vec![
                pair("off", &tr!("關閉")),
                pair("workspace_write", "workspace_write"),
                pair("read_only", "read_only"),
            ],
            Item::AutoCompactIdle => {
                let mut v = vec![pair("0", &tr!("關閉"))];
                v.extend(
                    ["45", "50", "55"]
                        .iter()
                        .map(|m| pair(m, &tr!("{m} 分鐘", m = m))),
                );
                v
            }
            Item::AutoCompactColdHintMinTokens => vec![
                pair("100000", "100,000"),
                pair("150000", "150,000"),
                pair("200000", "200,000"),
                pair("300000", "300,000"),
                pair("500000", "500,000"),
            ],
            Item::AutoCompactThreshold => ["50", "60", "70", "80", "90"]
                .iter()
                .map(|p| pair(p, &format!("{p}%")))
                .collect(),
            Item::AutoCompactMaxTokens => vec![
                pair("", &tr!("預設 (停用)")),
                pair("100000", "100,000"),
                pair("120000", "120,000"),
                pair("150000", "150,000"),
                pair("200000", "200,000"),
                pair("300000", "300,000"),
                pair("400000", "400,000"),
                pair("500000", "500,000"),
                pair("0", &tr!("停用 (0)")),
            ],
            Item::CoordinatorAutoCompactMaxTokens
            | Item::WorkerAutoCompactMaxTokens
            | Item::ReviewerAutoCompactMaxTokens => role_compact_choices(s),
            Item::AutoCompactIdleMinTokens => ["50000", "100000", "150000", "200000", "300000"]
                .iter()
                .map(|n| pair(n, n))
                .collect(),
            Item::DefaultMaxAgentPermission => vec![
                pair("", &tr!("未設定 (不超過父 session)")),
                pair("ask", "ask"),
                pair("auto", "auto"),
                pair("bypass", "bypass"),
            ],
            Item::LimitSessionTokens => token_choices(tr!("僅 worker 30M")),
            Item::LimitRoleTokens(role) => {
                // What applies without a value of its own.
                let mut cfg = s.cfg.clone();
                if let Some(r) = cfg.roles.get_mut(role.id()) {
                    r.session_tokens = None;
                }
                let role = Role::parse(role.id());
                token_choices(
                    cfg.resolve_session_tokens(&role)
                        .map_or_else(|| tr!("不限制"), human_tokens),
                )
            }
            Item::LimitRoleUsd(_) => usd_choices(
                s.cfg
                    .limits
                    .session_usd
                    .map_or_else(|| tr!("不限制"), ertangle_core::format_usd_limit),
            ),
            Item::LimitMaxDepth => number_choices(tr!("不限制"), &["0", "1", "2", "3", "5"]),
            Item::SpawnMaxLiveChildren => {
                number_choices("3".to_string(), &["1", "2", "3", "5", "8", "10"])
            }
            Item::SessionsArchiveMax => number_choices(
                ertangle_core::ARCHIVED_SESSIONS_CAP.to_string(),
                &["50", "100", "200", "500"],
            ),
            Item::SessionsArchiveDays => number_choices(
                ertangle_core::ARCHIVED_MAX_DAYS.to_string(),
                &["7", "30", "90", "365"],
            ),
            Item::HandoffWarnPercent => {
                let default = format!("{DEFAULT_HANDOFF_WARN_PERCENT}%");
                let mut v = vec![pair("", &tr!("預設 ({value})", value = default))];
                v.extend(["70", "80", "90", "95"].map(|n| pair(n, &format!("{n}%"))));
                v
            }
            Item::LimitWorkerTokens => {
                // What applies without a value of its own: `[limits] session_tokens` or the built-in one.
                let mut cfg = s.cfg.clone();
                if let Some(r) = cfg.roles.get_mut(Role::Worker.id()) {
                    r.session_tokens = None;
                }
                let default = cfg
                    .resolve_session_tokens(&Role::Worker)
                    .map_or_else(|| tr!("不限制"), human_tokens);
                let mut v = vec![pair("", &tr!("預設 ({value})", value = default))];
                v.extend(
                    [10_000_000, 20_000_000, 30_000_000, 50_000_000, 100_000_000]
                        .map(|n: u64| (n.to_string(), human_tokens(n))),
                );
                v.push(pair("0", &tr!("不限制")));
                v
            }
            Item::LimitSessionUsd | Item::LimitTreeUsd => usd_choices(tr!("不限制")),
            Item::LimitWarnPercent => {
                let default = format!("{DEFAULT_BUDGET_WARN_PERCENT}%");
                let mut v = vec![pair("", &tr!("預設 ({value})", value = default))];
                v.extend(["50", "60", "70", "80", "90"].map(|n| pair(n, &format!("{n}%"))));
                v
            }
            Item::LimitMaxChildren => {
                let default = s.cfg.agent_spawn.max_live_children();
                let mut v = vec![pair("", &tr!("預設 ({value})", value = default))];
                v.extend(["1", "2", "3", "5", "8", "10"].map(|n| pair(n, n)));
                v
            }
            Item::SpawnConfirm => vec![
                pair("costly", &tr!("超出上限才問")),
                pair("always", &tr!("每次都問")),
                pair("never", &tr!("不問")),
            ],
            Item::SpawnMaxEffort => ertangle_adapter::EFFORT_LEVELS
                .iter()
                .map(|l| pair(l, l))
                .collect(),
            Item::MergeStrategy => vec![
                pair("", &tr!("未設定")),
                pair("merge", "merge"),
                pair("squash", "squash"),
                pair("rebase", "rebase"),
            ],
            Item::ReviewMode => [
                ReviewMode::Off,
                ReviewMode::OnReview,
                ReviewMode::OnTaskDone,
                ReviewMode::OnTurnWithDiff,
            ]
            .iter()
            .map(|m| pair(m.id(), m.id()))
            .collect(),
            Item::ReviewMaxRounds => ["1", "2", "3", "4", "5"]
                .iter()
                .map(|n| pair(n, n))
                .collect(),
            Item::ReviewSuggestMinLines => vec![
                pair("", &tr!("未設定 (停用)")),
                pair("100", "100"),
                pair("200", "200"),
                pair("300", "300"),
                pair("500", "500"),
                pair("1000", "1000"),
                pair("0", &tr!("停用 (0)")),
            ],
            Item::ReviewSuggestPaths => {
                let mut out = vec![pair("", &tr!("未設定")), pair("[]", &tr!("停用 ([])"))];
                let cur = self.current(s);
                if !cur.is_empty() && cur != "[]" {
                    out.push(pair(&cur, &cur));
                }
                out
            }
            Item::WebCompanion => {
                let port = s.cfg.web.resolved_port();
                vec![
                    pair("", &tr!("關閉")),
                    pair("tailscale", "Tailscale"),
                    pair(&format!("127.0.0.1:{port}"), &tr!("本機 (127.0.0.1)")),
                    pair(&format!("0.0.0.0:{port}"), &tr!("所有網路介面 (0.0.0.0)")),
                ]
            }
            Item::ListenAddr => vec![
                pair("", &tr!("關閉")),
                pair("tailscale", "Tailscale"),
                pair("127.0.0.1:7420", &tr!("本機 (127.0.0.1)")),
                pair("0.0.0.0:7420", &tr!("所有網路介面 (0.0.0.0)")),
            ],
            Item::WebPort => vec![
                pair("", &tr!("預設 (7421)")),
                pair("7421", "7421"),
                pair("8080", "8080"),
                pair("8000", "8000"),
                pair("3000", "3000"),
                pair("9090", "9090"),
            ],
            Item::Language => {
                let mut v = vec![pair("", &tr!("自動"))];
                v.extend(
                    ertangle_core::i18n::LANGUAGES
                        .iter()
                        .map(|(_, code, name)| pair(code, name)),
                );
                v
            }
            Item::Theme => crate::theme::available_themes(crate::paths::themes_dir().as_deref())
                .into_iter()
                .map(|name| pair(&name, &name))
                .collect(),
        };
        // Include values hand-written in config.toml that are not in the list so switching doesn't overwrite them irreversibly.
        let cur = self.current(s);
        if !out.iter().any(|(v, _)| *v == cur) {
            let label = if self.is_text() {
                one_line(&cur)
            } else {
                self.limit_label(&cur).unwrap_or_else(|| cur.clone())
            };
            out.push((cur, label));
        }
        out
    }

    /// Display text for the current value.
    pub(crate) fn display(self, s: &Settings) -> String {
        let cur = self.current(s);
        let val = self
            .choices(s)
            .into_iter()
            .find(|(v, _)| *v == cur)
            .map(|(_, l)| l)
            .unwrap_or(cur);
        let is_loading = match self {
            Item::Model => s.loading_models_for(&s.agent),
            Item::Role(role, RoleField::Model) => {
                s.role_agent(role).is_some_and(|a| s.loading_models_for(&a))
            }
            _ => false,
        };
        if is_loading {
            format!("{val} ({})", tr!("載入中…"))
        } else {
            val
        }
    }

    /// Short explanation shown in the description area below the settings panel.
    pub(crate) fn description(self, s: &Settings) -> String {
        if let Some(error) = self.is_policy().then(|| self.rules_error(s)).flatten() {
            return tr!("規則檔格式錯誤，其中的修改尚未生效：{error}", error = error);
        }
        match self {
            Item::Role(RoleSlot::Reviewer, RoleField::Agent) => tr!("指定自動審查與 Reviewer 使用的 agent；未設定或額度已滿時沿用 worker 設定。"),
            Item::Role(RoleSlot::Reviewer, RoleField::Model) => tr!("指定 Reviewer 使用的 model。須先指定 Reviewer agent，否則沿用 worker 的設定。"),
            Item::Role(role, field) => role_description(role, field),
            Item::List(ListKey::RoleAllow(role)) => tr!(
                "roles.{role}.allowed_models：agent 建立的 {role} 只能用名稱含這些文字的 model，空白表示不限制。不符合時依「高消耗時的確認」處理。僅限全域。",
                role = role.id()
            ),
            Item::List(ListKey::RoleBlock(role)) => tr!(
                "roles.{role}.blocked_models：agent 建立的 {role} 用到名稱含這些文字的 model 時，依「高消耗時的確認」處理。僅限全域。",
                role = role.id()
            ),
            Item::List(ListKey::SpawnAllow) => tr!(
                "agent_spawn.allowed_models：agent 建立子 session 時，名稱含這些文字的 model 免確認，空白表示不限制。僅限全域。"
            ),
            Item::List(ListKey::ReviewFocus) => tr!(
                "review.focus：請 Reviewer 特別注意的重點。專案清單非空時取代全域清單。"
            ),
            Item::List(ListKey::SymlinkPaths) => tr!(
                "agent_spawn.symlink_paths：建立 worktree 時要從 repo 連結過去的相對路徑。專案清單附加在全域清單之後。"
            ),
            Item::List(ListKey::ThemeColors) => tr!(
                "tui.theme_colors：個別調整主題的顏色。按 Enter 選項目，再從色票挑選或輸入色碼，移動時即時預覽，儲存後立即生效。按 Del 還原成主題的顏色。僅限全域。"
            ),
            Item::TuiLayout => tr!("tui.layout：TUI 啟動時的版面 (三欄 / 兩欄 / 分頁)。下次啟動 TUI 生效。"),
            Item::List(ListKey::Notify) => tr!(
                "tui.notify：背景 session 做完、失敗或等待核准時的通知方式 (bell / osc9 / command)，清空表示關閉。按 Enter 開啟清單，輸入文字可新增，按 Del 刪除。下次啟動 TUI 生效。"
            ),
            Item::TuiNotifyCommand => tr!("tui.notify_command：tui.notify 含 command 時以 shell 執行的指令，內容在環境變數 ERTANGLE_NOTIFY_TEXT。下次啟動 TUI 生效。僅限全域。"),
            Item::TuiNotifyMinTurn => tr!("tui.notify_min_turn_secs：回合短於此秒數時不發出完成通知。下次啟動 TUI 生效。"),
            Item::TuiPromptTimes => tr!("tui.prompt_times：在每則 prompt 第一列右側顯示送出時間與該回合花費的時間。立即生效。"),
            Item::List(ListKey::HiddenProjects) => tr!(
                "tui.hidden_projects：不顯示在專案選擇器的專案路徑。按 Enter 開啟清單，輸入絕對路徑可新增，按 Del 刪除即可重新顯示。僅限全域。"
            ),
            Item::TrustProject => tr!(
                "目前專案的 .ertangle/config.toml 是否完整套用。未信任時，專案設定只能收緊權限，不能放寬，也不能指定要執行的程式、參數或環境變數。只信任你自己的 repo。寫入全域的 defaults.trusted_projects。"
            ),
            Item::List(ListKey::TrustedProjects) => tr!(
                "defaults.trusted_projects：完整套用專案設定的專案路徑，包含底下的所有目錄。按 Enter 開啟清單，輸入絕對路徑可新增，按 Del 刪除。僅限全域。"
            ),
            Item::WebAcceptMasterToken => tr!("web.accept_master_token：開啟時，持有長期遠端 token 的人都能完整使用 Web 版，且無法逐台撤銷。關閉後只接受已配對的裝置。僅限全域。"),
            Item::XHostName => tr!("cross_host.host_name：本機向其他主機顯示的名稱，留空使用系統主機名稱。僅限全域。"),
            Item::XHostAllowPairing => tr!("cross_host.allow_unauthenticated_pairing：開啟時，任何能連到監聽位址的未配對電腦都能發起配對要求 (仍須輸入本機顯示的配對碼才能完成)。僅限全域。"),
            Item::ScratchMaxSessions => tr!("cross_host.scratch_max_sessions：同時執行的 scratch session 上限。僅限全域。"),
            Item::ScratchMaxMb => tr!("cross_host.scratch_max_mb：所有 scratch 目錄的容量上限 (MB)，超過時拒絕新的 session。僅限全域。"),
            Item::ScratchTtlHours => tr!("cross_host.scratch_ttl_hours：已結束的 scratch session 保留時數。僅限全域。"),
            Item::PlaybookEnabled(n) => {
                let (name, pb) = s.playbook(n).unwrap_or_default();
                let members = tr!(
                    "成員：{members}。按 e 修改說明，成員請在 config.toml 的 [playbooks.{name}] 編輯。",
                    members = member_summary(&pb),
                    name = name
                );
                if pb.description.is_empty() {
                    members
                } else {
                    format!("{} · {members}", pb.description)
                }
            }
            Item::PlaybookDescription(n) => tr!(
                "playbooks.{name}.description：範本清單顯示的說明。留空沿用內建或全域的說明。",
                name = s.playbook_name(n)
            ),
            Item::SharedWorktreeDeps => tr!("agent_spawn.shared_worktree_deps：新 worktree 連結 repo 的 node_modules、.venv 與本機設定檔，並套用 symlink_paths。"),
            Item::GitPreMerge => tr!("git.pre_merge_command：合併 worker 分支前在其 worktree 執行的指令，失敗就不合併。僅限全域。"),
            Item::GitAutoMergeQueue => tr!("git.auto_merge_queue：worker 任務完成後依序自動合併分支。"),
            Item::GitAutoResolve => tr!("git.auto_resolve_conflicts：合併時自動解決簡單衝突，解不了的交給 worker 處理。"),
            Item::ReviewAutoArchive => tr!("review.auto_archive_ephemeral：自動建立的 Reviewer 送出結果後封存。"),
            Item::ReviewReadOnlySandbox => tr!("review.read_only_sandbox：自動建立的 Reviewer 在唯讀 OS 沙箱中執行。專案只能開啟，不能關閉全域的設定。"),
            Item::CollabExtra => tr!("collab.extra：附加在每個 agent 協作說明後的文字。"),
            Item::CollabPromptFile => tr!("collab.prompt_file：內容會附加到每個 agent 協作說明的檔案，相對路徑以全域設定目錄為準。僅限全域。"),
            Item::DefaultAgent => tr!("新建立 session 時預設使用的 agent CLI (未設定時依環境偵測)。"),
            Item::DefaultRole => tr!("人工直接開啟新 session 的預設角色 (coordinator / worker / reviewer)。"),
            Item::DefaultPermission => tr!("ask：每次都問；auto：自動核准，高風險操作仍會問；bypass：完全不問。"),
            Item::WorkerOrder1 | Item::WorkerOrder2 | Item::WorkerOrder3 | Item::WorkerOrder4 => {
                tr!("Coordinator 呼叫 ertangle_spawn 未指定 agent 時，依此順序挑第一個已安裝且額度充足的 agent。")
            }
            Item::TargetAgent => tr!("切換下方各列所設定的目標 agent。"),
            Item::AgentBin => tr!(
                "agents.{agent}.bin：覆寫 {agent} 的 CLI 執行檔路徑或名稱，留空則依 PATH 尋找預設執行檔。",
                agent = s.agent
            ),
            Item::Model => tr!("新 session 未指定 model 時使用；未設定時由 agent 自己決定。按 Enter 可搜尋清單。"),
            Item::List(ListKey::AgentModels) => tr!(
                "agents.{agent}.models：附加在 TUI model 選擇器中的候選 model 名稱。按 Enter 開啟清單，輸入文字可新增，按 Del 刪除。專案清單非空時取代全域清單。",
                agent = s.agent
            ),
            Item::Effort => tr!("該 agent 的預設推理深度 (僅 claude / codex 等支援 effort 的 agent 生效)。"),
            Item::List(ListKey::AgentArgs) => tr!(
                "agents.{agent}.args：啟動 {agent} CLI 時附加的命令列參數，每項一個參數。按 Enter 開啟清單，輸入文字可新增，按 Del 刪除。專案清單非空時取代全域清單。",
                agent = s.agent
            ),
            Item::List(ListKey::AgentEnv) => tr!(
                "agents.{agent}.env：啟動 {agent} 時傳入的環境變數，格式為 KEY=VALUE。按 Enter 開啟清單，輸入 KEY=VALUE 可新增或覆寫，按 Del 刪除。專案設定會與全域合併並覆寫同名鍵。",
                agent = s.agent
            ),
            Item::List(ListKey::AgentAllowedTools) => tr!(
                "agents.{agent}.allowed_tools：允許 {agent} 使用的工具白名單 (例如 Read、Bash(git *))。按 Enter 開啟清單，輸入文字可新增，按 Del 刪除。專案清單非空時取代全域清單。",
                agent = s.agent
            ),
            Item::List(ListKey::AgentDisallowedTools) => tr!(
                "agents.{agent}.disallowed_tools：禁止 {agent} 使用的工具黑名單。按 Enter 開啟清單，輸入文字可新增，按 Del 刪除。專案清單非空時取代全域清單。",
                agent = s.agent
            ),
            Item::AgentSandbox => tr!(
                "agents.{agent}.sandbox：指定 agent 自身的沙箱模式 (目前僅 codex 使用：read-only / workspace-write / danger-full-access)，留空則依權限模式自動決定。",
                agent = s.agent
            ),
            Item::List(ListKey::SandboxExtraRwPaths) => tr!(
                "sandbox.extra_rw_paths：外層沙箱中額外掛載為可讀寫的本機絕對路徑。按 Enter 開啟清單，輸入路徑可新增，按 Del 刪除。僅限全域。"
            ),
            Item::SpawnWorktree => tr!("開啟時，agent 透過 ertangle_spawn 建立的子 session 會自動取得獨立 git worktree。"),
            Item::SpawnConfirm => tr!("agent 要用高階 model 或超過 effort 上限建立子 session 時是否問你。不問時，過高的 effort 會調降，不允許的 model 會被拒絕。"),
            Item::SpawnMaxEffort => tr!("超過此 effort 等級的 spawn 請求會依上方策略要求確認。"),
            Item::AutoResume => tr!("daemon 意外結束或電腦重新開機後，自動接續執行到一半的 session，會消耗配額。`:restart` 一律會接續，不受此設定影響。"),
            Item::ResumeAfterQuota => tr!("agent 額度用完的 session 保留任務與排隊訊息，額度重置後由 daemon 自動接續，會消耗額度。`[handoff] auto` 有可用的 fallback 時改為交接。"),
            Item::AutoTitle => tr!("sessions.auto_title：沒有指定標籤的 session，依第一則提示詞自動取名顯示。指令仍使用標籤。僅限全域。"),
            Item::PromptSuggestions => tr!("sessions.prompt_suggestions：輸入框空白時建議下一則提示詞，按 Tab 或 → 採用。開啟時，由你建立的 Claude session 會請 Claude 預測，新建立的 session 才生效。僅限全域。"),
            Item::SharedCargoTarget => tr!("多個 worktree 共用同一個 CARGO_TARGET_DIR，省空間並避免重複編譯；同時編譯時會排隊。"),
            Item::MergeStrategy => tr!("Coordinator 執行 ertangle_merge 時預設使用的 git 合併策略 (merge / squash / rebase)。"),
            Item::ReviewMode => tr!(
                "off：僅手動；on_review：任務轉為 review 時審查；on_task_done：有 diff 的任務須審查通過才算 done；on_turn_with_diff：回合結束且有新變更時給建議。"
            ),
            Item::ReviewSpawnIfMissing => tr!("專案中沒有執行中的 Reviewer 時，自動建立臨時的 Reviewer session。"),
            Item::ReviewGateMerge => tr!("啟用自動審查時，自動合併佇列只合併已核准的 worker 分支。"),
            Item::ReviewMaxRounds => tr!("審查要求修改的最多輪數 (1–5)，超過後任務標為 blocked 並往上回報。"),
            Item::ReviewPreferDifferentAgent => tr!("自動審查時優先挑選與寫碼 worker 不同的 agent 進行異質審查；無其他可用 agent 時才退回同家。"),
            Item::ReviewSuggestMinLines => tr!("當 worker 的 diff 新增與刪除行數合計達到此門檻時，於 TASK_DONE 附帶建議審查提示 (0 或未設定為停用)。"),
            Item::ReviewSuggestPaths => tr!("以逗號分隔的 repo 相對路徑 glob (例如 crates/ertangle-daemon/**)，符合時於 TASK_DONE 附帶建議審查提示。"),
            Item::CollabInstructions => tr!("啟動或連線時自動注入 [ertangle collaboration instructions] 協作規範。"),
            Item::CollabDelegation => tr!(
                "proactive：實作優先派給 worker；balanced：小改 inline、多檔或測試迴圈派給 worker；manual：除非明確要求否則不主動派工。"
            ),
            Item::InjectSkill => tr!("將內嵌的 ertangle-ade 協作技能全文直接附在協作說明後方。"),
            Item::TokenHints => tr!("在協作說明附上減少回合數與輸出長度的省 token 守則。"),
            Item::AutoCompact => tr!("當對話上下文用量達到門檻且 session 閒置時，自動觸發 compact。"),
            Item::AutoCompactMidTurn => tr!(
                "單一回合中上下文就超過門檻時，請 Claude session 先 commit 並結束回合，閒置後自動 compact 再接續任務 (ACP agent 已有原生 compact，不受影響)。"
            ),
            Item::AutoCompactIdle => tr!(
                "coordinator 閒置這麼久後，趁 prompt 快取還有效時先 compact，下一則訊息就不必以原價重讀整段對話 (預設關閉)。Claude 的快取約 1 小時後失效。"
            ),
            Item::AutoCompactColdHintMinTokens => tr!(
                "session 閒置超過快取 TTL 且上下文達此 token 數時，顯示冷快取提示 (預設 150000，最低 20000；開啟選單可直接輸入數字)。"
            ),
            Item::AutoCompactThreshold => tr!("觸發自動 compact 的上下文使用率百分比 (預設 80%)。"),
            Item::AutoCompactMaxTokens => tr!(
                "上下文用量達到此 token 數即觸發自動 compact，避免 1M 視窗模型過晚壓縮 (預設 0，僅依百分比；開啟選單可直接輸入數字)。"
            ),
            Item::CoordinatorAutoCompactMaxTokens => tr!(
                "覆寫 Coordinator 角色的自動 compact token 上限 (留空沿用全域；設為 0 停用上限；開啟選單可直接輸入數字)。"
            ),
            Item::WorkerAutoCompactMaxTokens => tr!(
                "覆寫 Worker 角色的自動 compact token 上限 (留空沿用全域；設為 0 停用上限；開啟選單可直接輸入數字)。"
            ),
            Item::LimitWorkerTokens => tr!(
                "只用於不回報成本的 agent (例如 antigravity)，計算輸入加輸出 token。達到時停止回合並通知你與 coordinator，調高後可接續；立即生效，可直接輸入 25M。"
            ),
            Item::LimitSessionUsd => tr!(
                "單一 session 的花費達到此金額時停止；新建立的 session 起生效，既有 session 用 :budget 調整。"
            ),
            Item::LimitTreeUsd => tr!("session 與所有子 agent 的花費合計達到此金額時全部停止；立即生效。"),
            Item::LimitWarnPercent => tr!(
                "用量達到上限的這個百分比時在 session 留下提醒，並請執行中的 worker 先 commit；立即生效。"
            ),
            Item::LimitMaxChildren => tr!("每個 session 最多同時執行幾個直接子 agent，超過時拒絕再建立。"),
            Item::LimitMaxDepth => tr!(
                "limits.max_depth：子 agent 最多幾層，人工建立的 session 是第 0 層，超過時拒絕建立。僅限全域，專案 config.toml 只能再調低。"
            ),
            Item::LimitSessionTokens => tr!(
                "limits.session_tokens：沒有自訂 token 上限的角色都套用此值 (只用於不回報成本的 agent)，0 停用。僅限全域，專案 config.toml 只能再調低。"
            ),
            Item::LimitRoleTokens(role) => tr!(
                "roles.{role}.session_tokens：{role} session 的輸入加輸出 token 上限 (只用於不回報成本的 agent)，0 停用。僅限全域，專案 config.toml 只能再調低。",
                role = role.id()
            ),
            Item::LimitRoleUsd(role) => tr!(
                "roles.{role}.session_usd：{role} session 的花費上限，優先於 limits.session_usd，新建立的 session 起生效。僅限全域，專案 config.toml 只能再調低。",
                role = role.id()
            ),
            Item::SpawnMaxLiveChildren => tr!(
                "agent_spawn.max_live_children：每個 session 同時執行的直接子 agent 數 (預設 3)。有設定「同時執行的子 agent 數」(limits.max_children) 時以該值為準。僅限全域。"
            ),
            Item::HandoffWarnPercent => tr!(
                "handoff.warn_percent：帳號額度用量達到此百分比時警告 (預設 90%)。"
            ),
            Item::HandoffAuto => tr!(
                "handoff.auto：額度用完時自動交接給「換手目標」中第一個可用的 agent，會消耗另一個帳號的額度 (預設關閉)。"
            ),
            Item::SessionsArchiveMax => tr!(
                "sessions.archive_max：:resume 可瀏覽的封存 session 最多保留幾個，超過的會刪除。僅限全域。"
            ),
            Item::SessionsArchiveDays => tr!(
                "sessions.archive_max_days：結束超過這麼多天的封存 session 會刪除。僅限全域。"
            ),
            Item::ReviewerAutoCompactMaxTokens => tr!(
                "覆寫 Reviewer 角色的自動 compact token 上限 (留空沿用全域；設為 0 停用上限；開啟選單可直接輸入數字)。"
            ),
            Item::AutoCompactIdleMinTokens => tr!(
                "auto_compact.idle_min_tokens：上下文達此 token 數才做閒置 compact (預設 150000，最低 20000；開啟選單可直接輸入數字)。"
            ),
            Item::DefaultMaxAgentPermission => tr!(
                "defaults.max_agent_permission：agent 建立的子 session 最高只能使用這個權限模式。"
            ),
            Item::List(ListKey::HandoffFallback) => tr!(
                "handoff.fallback：額度用完時依序嘗試的 agent。按 Enter 開啟清單，選 agent 再選模型，按 ←→ 調整順序，按 Del 刪除。"
            ),
            Item::List(ListKey::IdleRoles) => tr!(
                "auto_compact.idle_roles：哪些角色做閒置 compact (coordinator / worker / reviewer)，預設只有 coordinator，清空表示全部不做。"
            ),
            Item::WebCompanion => tr!("Web UI 的監聽位址；Tailscale 會自動使用本機的 Tailscale IP。立即套用。"),
            Item::WebPort => tr!("Web UI HTTP/WebSocket 服務監聽的連接埠 (預設 7421)。"),
            Item::ListenAddr => tr!("daemon 接受遠端連線的位址 (連接埠 7420，需 token)；關閉時只能從本機使用。「本機」可搭配 SSH 轉發，「所有網路介面」須開啟「允許公開位址」。重新啟動 daemon 後生效。"),
            Item::XHostPairedHosts => tr!("按 Enter 開啟 :hosts 面板，管理已配對的主機與 Web / 手機裝置。"),
            Item::ListenAllowPublic => tr!("允許綁定非 loopback、非 Tailscale 的位址。連線以 Noise 加密，但連接埠會暴露在該網路上，建議只用於私有網路。"),
            Item::UpdateCheck => tr!("TUI 開啟時每天最多查詢一次是否有新版本，只送出固定的用戶端名稱。原始碼建置的版本不查詢。"),
            Item::KeepAwake => tr!("有執行中 session 時防止系統進入休眠，確保長任務不中斷。"),
            Item::Autostart => tr!("開機時啟動本機 daemon (Linux 會啟用 linger，macOS 在登入時啟動)。中斷的 session 是否接續，由「自動接續中斷的 session」決定。"),
            Item::SandboxMode => tr!(
                "統一以 OS 沙箱 (Linux bwrap / macOS sandbox-exec) 包裝所有 agent，遮蔽 ~/.ssh 等敏感目錄。workspace_write 只能寫入 worktree，read_only 完全唯讀。本機狀態：{status}。",
                status = sandbox_host_status()
            ),
            Item::SandboxNetwork => tr!("控制外層沙箱內是否允許連網 (預設開啟，雲端模型 API 需要網路；關閉會停用網路存取)。"),
            Item::RiskForcePush => tr!("強制 push 會覆寫遠端分支。先詢問：auto 也會問你；允許：依權限模式處理。bypass 不詢問。"),
            Item::RiskSshKey => tr!("讀寫 SSH 金鑰檔；用 ssh 連線不受影響。先詢問：auto 也會問你；允許：依權限模式處理。bypass 不詢問。"),
            Item::RiskDelete => tr!("刪除專案與暫存目錄以外的目錄。先詢問：auto 也會問你；允許：依權限模式處理。刪除系統或家目錄、格式化磁碟永遠禁止，無法調整。"),
            Item::PolicyDeny => tr!("指令或路徑含有這些文字就拒絕。按 Enter 開啟清單：輸入文字後按 Enter 新增，按 Del 刪除。"),
            Item::PolicyAllow => tr!("符合的工具名稱或指令開頭不再詢問。按 Enter 開啟清單：輸入文字後按 Enter 新增，按 Del 刪除。"),
            Item::Language => tr!("TUI 的顯示語言；自動時依 LANG 環境變數決定。立即生效。"),
            Item::Theme => tr!(
                "切換 TUI 主題 (全域限定)；上下瀏覽即時預覽，Enter 儲存，Esc 還原。"
            ),
        }
    }

    /// Rows holding free text (empty = unset).
    fn is_text(self) -> bool {
        matches!(
            self,
            Item::GitPreMerge
                | Item::CollabExtra
                | Item::CollabPromptFile
                | Item::AgentBin
                | Item::Role(_, RoleField::Instructions)
                | Item::TuiNotifyCommand
                | Item::XHostName
                | Item::PlaybookDescription(_)
        )
    }

    pub(crate) fn is_toggle(self) -> bool {
        matches!(
            self,
            Item::SpawnWorktree
                | Item::Role(_, RoleField::ReadOnly)
                | Item::ReviewSpawnIfMissing
                | Item::ReviewGateMerge
                | Item::ReviewPreferDifferentAgent
                | Item::SharedWorktreeDeps
                | Item::GitAutoMergeQueue
                | Item::GitAutoResolve
                | Item::ReviewAutoArchive
                | Item::ReviewReadOnlySandbox
                | Item::CollabInstructions
                | Item::InjectSkill
                | Item::TokenHints
                | Item::AutoResume
                | Item::ResumeAfterQuota
                | Item::AutoTitle
                | Item::PromptSuggestions
                | Item::TuiPromptTimes
                | Item::AutoCompact
                | Item::AutoCompactMidTurn
                | Item::SharedCargoTarget
                | Item::HandoffAuto
                | Item::KeepAwake
                | Item::Autostart
                | Item::UpdateCheck
                | Item::ListenAllowPublic
                | Item::SandboxNetwork
                | Item::TrustProject
                | Item::WebAcceptMasterToken
                | Item::XHostAllowPairing
                | Item::PlaybookEnabled(_)
        )
    }

    pub(crate) fn is_project_overridable(self) -> bool {
        !matches!(
            self,
            Item::List(
                ListKey::RoleAllow(_)
                    | ListKey::RoleBlock(_)
                    | ListKey::SpawnAllow
                    | ListKey::SandboxExtraRwPaths
                    | ListKey::ThemeColors
                    | ListKey::HiddenProjects
                    | ListKey::TrustedProjects,
            ) | Item::GitPreMerge
                | Item::TuiNotifyCommand
                | Item::WebAcceptMasterToken
                | Item::XHostName
                | Item::XHostAllowPairing
                | Item::ScratchMaxSessions
                | Item::ScratchMaxMb
                | Item::ScratchTtlHours
                | Item::CollabPromptFile
                | Item::LimitMaxDepth
                | Item::LimitSessionTokens
                | Item::LimitRoleTokens(_)
                | Item::LimitRoleUsd(_)
                | Item::SpawnMaxLiveChildren
                | Item::SessionsArchiveMax
                | Item::SessionsArchiveDays
                | Item::SpawnWorktree
                | Item::SpawnConfirm
                | Item::SpawnMaxEffort
                | Item::AutoResume
                | Item::ResumeAfterQuota
                | Item::AutoTitle
                | Item::PromptSuggestions
                | Item::LimitWorkerTokens
                | Item::LimitSessionUsd
                | Item::LimitTreeUsd
                | Item::LimitWarnPercent
                | Item::LimitMaxChildren
                | Item::WebCompanion
                | Item::WebPort
                | Item::ListenAddr
                | Item::ListenAllowPublic
                | Item::KeepAwake
                | Item::Autostart
                | Item::UpdateCheck
                | Item::XHostPairedHosts
                | Item::SandboxMode
                | Item::SandboxNetwork
                | Item::RiskForcePush
                | Item::RiskSshKey
                | Item::RiskDelete
                | Item::PolicyDeny
                | Item::PolicyAllow
                | Item::Language
                | Item::Theme
        )
    }

    pub(crate) fn is_project_overridden(self, s: &Settings) -> bool {
        // What an untrusted project may not set is ignored, so the row shows the global value.
        let l = &s.applied_local_cfg;
        let agent = l.agents.get(&s.agent);
        match self {
            Item::Role(role, field) => !role_value_set(l, role, field).is_empty(),
            Item::List(ListKey::ReviewFocus) => l.review.focus.is_some(),
            Item::List(ListKey::IdleRoles) => l.auto_compact.idle_roles.is_some(),
            Item::List(ListKey::Notify) => l.tui.notify.is_some(),
            Item::TuiLayout => l.tui.layout.is_some(),
            Item::TuiNotifyMinTurn => l.tui.notify_min_turn_secs.is_some(),
            Item::TuiPromptTimes => l.tui.prompt_times.is_some(),
            Item::PlaybookEnabled(n) => l
                .playbooks
                .get(&s.playbook_name(n))
                .is_some_and(|p| p.enabled.is_some() || !p.description.is_empty()),
            Item::PlaybookDescription(n) => l
                .playbooks
                .get(&s.playbook_name(n))
                .is_some_and(|p| !p.description.is_empty()),
            Item::List(list) => !list.is_global_only() && !list.entries(l, &s.agent).is_empty(),
            Item::SharedWorktreeDeps => l.agent_spawn.shared_worktree_deps.is_some(),
            Item::GitAutoMergeQueue => l.git.auto_merge_queue.is_some(),
            Item::GitAutoResolve => l.git.auto_resolve_conflicts.is_some(),
            Item::ReviewAutoArchive => l.review.auto_archive_ephemeral.is_some(),
            Item::ReviewReadOnlySandbox => l.review.read_only_sandbox == Some(true),
            Item::CollabExtra => l.collab.extra.is_some(),
            // Global-only, or read-only.
            Item::GitPreMerge
            | Item::CollabPromptFile
            | Item::TuiNotifyCommand
            | Item::WebAcceptMasterToken
            | Item::XHostName
            | Item::XHostAllowPairing
            | Item::ScratchMaxSessions
            | Item::ScratchMaxMb
            | Item::ScratchTtlHours => false,
            Item::HandoffWarnPercent => l.handoff.warn_percent.is_some(),
            Item::HandoffAuto => l.handoff.auto.is_some(),
            Item::DefaultMaxAgentPermission => l.defaults.max_agent_permission.is_some(),
            Item::AutoCompactIdleMinTokens => l.auto_compact.idle_min_tokens.is_some(),
            Item::ReviewerAutoCompactMaxTokens => l
                .roles
                .get(Role::Reviewer.id())
                .and_then(|r| r.auto_compact_max_tokens)
                .is_some(),
            Item::DefaultAgent => l.defaults.agent.is_some(),
            Item::DefaultRole => l.defaults.role.is_some(),
            Item::DefaultPermission => l.defaults.permission.is_some(),
            Item::WorkerOrder1 | Item::WorkerOrder2 | Item::WorkerOrder3 | Item::WorkerOrder4 => {
                !l.defaults.worker_order.is_empty()
            }
            Item::TargetAgent => false,
            Item::AgentBin => agent.and_then(|a| a.bin.as_ref()).is_some(),
            Item::Model => agent.and_then(|a| a.model.as_ref()).is_some(),
            Item::Effort => agent.and_then(|a| a.effort.as_ref()).is_some(),
            Item::AgentSandbox => agent.and_then(|a| a.sandbox.as_ref()).is_some(),
            Item::SharedCargoTarget => l.agent_spawn.shared_cargo_target.is_some(),
            Item::MergeStrategy => l.git.merge_strategy.is_some(),
            Item::ReviewMode => l.review.mode.is_some(),
            Item::ReviewSpawnIfMissing => l.review.spawn_if_missing.is_some(),
            Item::ReviewGateMerge => l.review.gate_merge.is_some(),
            Item::ReviewMaxRounds => l.review.max_rounds.is_some(),
            Item::ReviewPreferDifferentAgent => l.review.prefer_different_agent.is_some(),
            Item::ReviewSuggestMinLines => l.review.suggest.min_lines.is_some(),
            Item::ReviewSuggestPaths => l.review.suggest.paths.is_some(),
            Item::CollabInstructions => l.collab.instructions.is_some(),
            Item::CollabDelegation => l.collab.delegation.is_some(),
            Item::InjectSkill => l.collab.inject_skill.is_some(),
            Item::TokenHints => l.collab.token_hints.is_some(),
            Item::AutoCompact => l.auto_compact.enabled.is_some(),
            Item::AutoCompactMidTurn => l.auto_compact.mid_turn.is_some(),
            Item::AutoCompactIdle => l.auto_compact.idle_minutes.is_some(),
            Item::AutoCompactColdHintMinTokens => l.auto_compact.cold_hint_min_tokens.is_some(),
            Item::AutoCompactThreshold => l.auto_compact.threshold_percent.is_some(),
            Item::AutoCompactMaxTokens => l.auto_compact.max_tokens.is_some(),
            Item::CoordinatorAutoCompactMaxTokens => l
                .roles
                .get(Role::Coordinator.id())
                .and_then(|r| r.auto_compact_max_tokens)
                .is_some(),
            Item::WorkerAutoCompactMaxTokens => l
                .roles
                .get(Role::Worker.id())
                .and_then(|r| r.auto_compact_max_tokens)
                .is_some(),
            Item::SpawnWorktree
            | Item::SpawnConfirm
            | Item::SpawnMaxEffort
            | Item::AutoResume
            | Item::ResumeAfterQuota
            | Item::AutoTitle
            | Item::PromptSuggestions
            | Item::LimitWorkerTokens
            | Item::LimitSessionUsd
            | Item::LimitTreeUsd
            | Item::LimitWarnPercent
            | Item::LimitMaxChildren
            | Item::LimitMaxDepth
            | Item::LimitSessionTokens
            | Item::LimitRoleTokens(_)
            | Item::LimitRoleUsd(_)
            | Item::SpawnMaxLiveChildren
            | Item::SessionsArchiveMax
            | Item::SessionsArchiveDays
            | Item::WebCompanion
            | Item::WebPort
            | Item::ListenAddr
            | Item::ListenAllowPublic
            | Item::KeepAwake
            | Item::Autostart
            | Item::UpdateCheck
            | Item::SandboxMode
            | Item::TrustProject
            | Item::SandboxNetwork
            | Item::RiskForcePush
            | Item::RiskSshKey
            | Item::RiskDelete
            | Item::PolicyDeny
            | Item::PolicyAllow
            | Item::Language
            | Item::XHostPairedHosts
            | Item::Theme => false,
        }
    }

    /// Like `table_and_key`, with the rows whose table is named after a playbook.
    fn table_and_key_in(self, s: &Settings) -> Option<(Vec<String>, &'static str)> {
        let playbook = |n, key| {
            let (name, _) = s.playbook(n)?;
            Some((vec!["playbooks".to_string(), name], key))
        };
        match self {
            Item::PlaybookEnabled(n) => playbook(n, "enabled"),
            Item::PlaybookDescription(n) => playbook(n, "description"),
            _ => self.table_and_key(&s.agent),
        }
    }

    fn table_and_key(self, agent: &str) -> Option<(Vec<String>, &'static str)> {
        if let Item::List(list) = self {
            let (tbl, key) = list.table_and_key(agent);
            return Some((tbl.into_iter().map(str::to_string).collect(), key));
        }
        let (tbl, key): (&[&str], &str) = match self {
            Item::Role(role, field) => (role.table(), field.key()),
            Item::List(_) | Item::TrustProject => return None,
            Item::SharedWorktreeDeps => (&["agent_spawn"], "shared_worktree_deps"),
            Item::GitPreMerge => (&["git"], "pre_merge_command"),
            Item::GitAutoMergeQueue => (&["git"], "auto_merge_queue"),
            Item::GitAutoResolve => (&["git"], "auto_resolve_conflicts"),
            Item::ReviewAutoArchive => (&["review"], "auto_archive_ephemeral"),
            Item::ReviewReadOnlySandbox => (&["review"], "read_only_sandbox"),
            Item::CollabExtra => (&["collab"], "extra"),
            Item::CollabPromptFile => (&["collab"], "prompt_file"),
            Item::DefaultAgent => (&["defaults"], "agent"),
            Item::DefaultRole => (&["defaults"], "role"),
            Item::DefaultPermission => (&["defaults"], "permission"),
            Item::WorkerOrder1 | Item::WorkerOrder2 | Item::WorkerOrder3 | Item::WorkerOrder4 => {
                (&["defaults"], "worker_order")
            }
            Item::AgentBin => (&["agents", agent], "bin"),
            Item::Model => (&["agents", agent], "model"),
            Item::Effort => (&["agents", agent], "effort"),
            Item::AgentSandbox => (&["agents", agent], "sandbox"),
            Item::SpawnWorktree => (&["agent_spawn"], "worktree"),
            Item::SpawnConfirm => (&["agent_spawn"], "confirm"),
            Item::SpawnMaxEffort => (&["agent_spawn"], "max_effort"),
            Item::AutoResume => (&["agent_spawn"], "auto_resume"),
            Item::ResumeAfterQuota => (&["agent_spawn"], "resume_after_quota"),
            Item::AutoTitle => (&["sessions"], "auto_title"),
            Item::PromptSuggestions => (&["sessions"], "prompt_suggestions"),
            Item::SharedCargoTarget => (&["agent_spawn"], "shared_cargo_target"),
            Item::MergeStrategy => (&["git"], "merge_strategy"),
            Item::ReviewMode => (&["review"], "mode"),
            Item::ReviewSpawnIfMissing => (&["review"], "spawn_if_missing"),
            Item::ReviewGateMerge => (&["review"], "gate_merge"),
            Item::ReviewMaxRounds => (&["review"], "max_rounds"),
            Item::ReviewPreferDifferentAgent => (&["review"], "prefer_different_agent"),
            Item::ReviewSuggestMinLines => (&["review", "suggest"], "min_lines"),
            Item::ReviewSuggestPaths => (&["review", "suggest"], "paths"),
            Item::CollabInstructions => (&["collab"], "instructions"),
            Item::CollabDelegation => (&["collab"], "delegation"),
            Item::InjectSkill => (&["collab"], "inject_skill"),
            Item::TokenHints => (&["collab"], "token_hints"),
            Item::AutoCompact => (&["auto_compact"], "enabled"),
            Item::AutoCompactMidTurn => (&["auto_compact"], "mid_turn"),
            Item::AutoCompactIdle => (&["auto_compact"], "idle_minutes"),
            Item::AutoCompactColdHintMinTokens => (&["auto_compact"], "cold_hint_min_tokens"),
            Item::AutoCompactThreshold => (&["auto_compact"], "threshold_percent"),
            Item::AutoCompactMaxTokens => (&["auto_compact"], "max_tokens"),
            Item::CoordinatorAutoCompactMaxTokens => {
                (&["roles", "coordinator"], "auto_compact_max_tokens")
            }
            Item::WorkerAutoCompactMaxTokens => (&["roles", "worker"], "auto_compact_max_tokens"),
            Item::LimitWorkerTokens => (&["roles", "worker"], "session_tokens"),
            Item::LimitSessionUsd => (&["limits"], "session_usd"),
            Item::LimitTreeUsd => (&["limits"], "tree_usd"),
            Item::LimitWarnPercent => (&["limits"], "warn_percent"),
            Item::LimitMaxChildren => (&["limits"], "max_children"),
            Item::LimitMaxDepth => (&["limits"], "max_depth"),
            Item::LimitSessionTokens => (&["limits"], "session_tokens"),
            Item::LimitRoleTokens(role) => (role.table(), "session_tokens"),
            Item::LimitRoleUsd(role) => (role.table(), "session_usd"),
            Item::SpawnMaxLiveChildren => (&["agent_spawn"], "max_live_children"),
            Item::HandoffWarnPercent => (&["handoff"], "warn_percent"),
            Item::HandoffAuto => (&["handoff"], "auto"),
            Item::SessionsArchiveMax => (&["sessions"], "archive_max"),
            Item::SessionsArchiveDays => (&["sessions"], "archive_max_days"),
            Item::ReviewerAutoCompactMaxTokens => {
                (&["roles", "reviewer"], "auto_compact_max_tokens")
            }
            Item::AutoCompactIdleMinTokens => (&["auto_compact"], "idle_min_tokens"),
            Item::DefaultMaxAgentPermission => (&["defaults"], "max_agent_permission"),
            Item::SandboxMode => (&["sandbox"], "mode"),
            Item::SandboxNetwork => (&["sandbox"], "allow_network"),
            Item::Language => (&["tui"], "language"),
            Item::Theme => (&["tui"], "theme"),
            Item::TuiLayout => (&["tui"], "layout"),
            Item::TuiNotifyCommand => (&["tui"], "notify_command"),
            Item::TuiNotifyMinTurn => (&["tui"], "notify_min_turn_secs"),
            Item::TuiPromptTimes => (&["tui"], "prompt_times"),
            Item::WebAcceptMasterToken => (&["web"], "accept_master_token"),
            Item::XHostName => (&["cross_host"], "host_name"),
            Item::XHostAllowPairing => (&["cross_host"], "allow_unauthenticated_pairing"),
            Item::ScratchMaxSessions => (&["cross_host"], "scratch_max_sessions"),
            Item::ScratchMaxMb => (&["cross_host"], "scratch_max_mb"),
            Item::ScratchTtlHours => (&["cross_host"], "scratch_ttl_hours"),
            Item::ListenAllowPublic => (&["listen"], "allow_public"),
            Item::UpdateCheck => (&["update"], "check"),
            Item::TargetAgent
            | Item::WebCompanion
            | Item::WebPort
            | Item::ListenAddr
            | Item::KeepAwake
            | Item::Autostart
            | Item::RiskForcePush
            | Item::RiskSshKey
            | Item::RiskDelete
            | Item::PolicyDeny
            | Item::PolicyAllow
            | Item::XHostPairedHosts
            | Item::PlaybookEnabled(_)
            | Item::PlaybookDescription(_) => {
                return None;
            }
        };
        Some((tbl.iter().map(|s| (*s).to_string()).collect(), key))
    }
}

impl Item {
    /// Rows whose values live in the daemon's cross-host state.
    fn is_xhost(self) -> bool {
        self == Item::XHostPairedHosts
    }

    fn xhost_current(self, s: &Settings) -> String {
        let Some(status) = s.xhost.as_ref() else {
            return tr!("載入中…");
        };
        if status.web_devices.is_empty() {
            return tr!("(無)");
        }
        tr!("{n} 台", n = status.web_devices.len())
    }
}

fn model_choices_for(s: &Settings, agent_name: &str) -> Vec<(String, String)> {
    let mut v = vec![(String::new(), tr!("agent 預設"))];
    if let Some(k) = AgentKind::parse(agent_name) {
        v.extend(
            crate::menu::model_choices(&k)
                .into_iter()
                .filter(|(_, val)| !val.is_empty())
                .map(|(label, val)| (val, label)),
        );
    }
    let live = s
        .live
        .lock()
        .ok()
        .and_then(|m| m.get(agent_name).cloned())
        .unwrap_or_default();
    for (label, val) in live {
        if !v.iter().any(|(x, _)| *x == val) {
            v.push((val, label));
        }
    }
    v
}

/// A multi-line value shown on one row.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `default` for unset, then the presets.
fn number_choices(default: String, presets: &[&str]) -> Vec<(String, String)> {
    let unset = (String::new(), tr!("預設 ({value})", value = default));
    std::iter::once(unset)
        .chain(presets.iter().map(|n| (n.to_string(), n.to_string())))
        .collect()
}

fn token_choices(default: String) -> Vec<(String, String)> {
    let mut v = number_choices(default, &[]);
    v.extend(
        [10_000_000, 20_000_000, 30_000_000, 50_000_000, 100_000_000]
            .map(|n: u64| (n.to_string(), human_tokens(n))),
    );
    v.push(("0".to_string(), tr!("不限制")));
    v
}

fn usd_choices(default: String) -> Vec<(String, String)> {
    let mut v = number_choices(default, &[]);
    v.extend(["5", "10", "20", "50", "100"].map(|n| (n.to_string(), format!("${n}"))));
    v
}

/// Config value as text, empty when unset.
fn number_or_unset<T: ToString>(n: Option<T>) -> String {
    n.map(|n| n.to_string()).unwrap_or_default()
}

fn role_compact_choices(s: &Settings) -> Vec<(String, String)> {
    let default = s
        .cfg
        .auto_compact
        .max_tokens()
        .map_or_else(|| tr!("停用"), |n| n.to_string());
    let row = |k: &str, l: &str| (k.to_string(), l.to_string());
    vec![
        row("", &tr!("預設 ({value})", value = default)),
        row("100000", "100,000"),
        row("120000", "120,000"),
        row("150000", "150,000"),
        row("200000", "200,000"),
        row("250000", "250,000"),
        row("300000", "300,000"),
        row("400000", "400,000"),
        row("500000", "500,000"),
        row("0", &tr!("停用 (0)")),
    ]
}

impl Item {
    /// Rows taking a typed number.
    fn is_limit(self) -> bool {
        matches!(
            self,
            Item::LimitWorkerTokens
                | Item::LimitSessionUsd
                | Item::LimitTreeUsd
                | Item::LimitWarnPercent
                | Item::LimitMaxChildren
                | Item::LimitMaxDepth
                | Item::LimitSessionTokens
                | Item::LimitRoleTokens(_)
                | Item::LimitRoleUsd(_)
                | Item::SpawnMaxLiveChildren
                | Item::HandoffWarnPercent
                | Item::SessionsArchiveMax
                | Item::SessionsArchiveDays
                | Item::TuiNotifyMinTurn
                | Item::ScratchMaxSessions
                | Item::ScratchMaxMb
                | Item::ScratchTtlHours
        )
    }

    /// Typed limit as stored in the config (`25M` → `25000000`); `None` when it is not valid.
    fn parse_limit(self, text: &str) -> Option<String> {
        let t = text.trim();
        match self {
            Item::LimitWorkerTokens | Item::LimitSessionTokens | Item::LimitRoleTokens(_) => {
                ertangle_core::parse_tokens(t)
                    .filter(|&n| i64::try_from(n).is_ok())
                    .map(|n| n.to_string())
            }
            Item::LimitSessionUsd | Item::LimitTreeUsd | Item::LimitRoleUsd(_) => t
                .trim_start_matches('$')
                .replace(',', "")
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite() && *n > 0.0)
                .map(|n| n.to_string()),
            Item::LimitWarnPercent | Item::HandoffWarnPercent => t
                .trim_end_matches('%')
                .parse::<u32>()
                .ok()
                .filter(|n| (1..=100).contains(n))
                .map(|n| n.to_string()),
            Item::LimitMaxDepth | Item::ScratchMaxSessions => {
                t.parse::<u32>().ok().map(|n| n.to_string())
            }
            Item::TuiNotifyMinTurn | Item::ScratchMaxMb | Item::ScratchTtlHours => t
                .parse::<u64>()
                .ok()
                .filter(|&n| i64::try_from(n).is_ok())
                .map(|n| n.to_string()),
            Item::LimitMaxChildren
            | Item::SpawnMaxLiveChildren
            | Item::SessionsArchiveMax
            | Item::SessionsArchiveDays => t
                .parse::<u32>()
                .ok()
                .filter(|&n| n > 0)
                .map(|n| n.to_string()),
            _ => None,
        }
    }

    /// A stored limit for people (`25000000` → `25M`); `None` for other items.
    fn limit_label(self, value: &str) -> Option<String> {
        match self {
            Item::LimitWorkerTokens | Item::LimitSessionTokens | Item::LimitRoleTokens(_) => {
                value.parse().ok().map(human_tokens)
            }
            Item::LimitSessionUsd | Item::LimitTreeUsd | Item::LimitRoleUsd(_) => {
                value.parse().ok().map(ertangle_core::format_usd_limit)
            }
            Item::LimitWarnPercent | Item::HandoffWarnPercent => Some(format!("{value}%")),
            _ => None,
        }
    }
}

fn on_off(b: bool) -> String {
    if b { "on" } else { "off" }.to_string()
}

/// Short host availability status for the outer OS sandbox shown in the settings description.
fn sandbox_host_status() -> String {
    #[cfg(target_os = "linux")]
    {
        if ertangle_adapter::sandbox::is_bwrap_usable() {
            tr!("bwrap 可用")
        } else {
            tr!("bwrap 不可用 (啟用時將拒絕啟動)")
        }
    }
    #[cfg(target_os = "macos")]
    {
        tr!("sandbox-exec 可用")
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        tr!("此作業系統不支援")
    }
}

/// Drop an unconfirmed theme preview and put the saved theme back.
fn revert_theme_preview(app: &mut App) -> bool {
    let Some(s) = app.settings.as_mut() else {
        return false;
    };
    if s.preview_theme.take().is_none() {
        return false;
    }
    app.theme = s.saved_theme.clone();
    app.theme_name = s.saved_theme_name.clone();
    s.cfg.tui.theme = Some(s.saved_theme_name.clone());
    true
}

/// Show `value` without persisting it.
fn show_theme_preview(app: &mut App, value: String) {
    if !app.preview_theme(&value) {
        return;
    }
    app.status = tr!("預覽主題 {value} (Enter 儲存，Esc 還原)", value = value);
    if let Some(s) = app.settings.as_mut() {
        s.cfg.tui.theme = Some(value.clone());
        s.preview_theme = Some(value);
    }
}

/// The theme is global-only: refuse to edit it from project scope.
fn theme_locked(app: &mut App) -> bool {
    let locked = app
        .settings
        .as_ref()
        .is_some_and(|s| matches!(s.scope, Scope::Project(_)));
    if locked {
        app.status = tr!("此設定僅限全域 config.toml (請按 s 切換回全域)");
    }
    locked
}

/// Cycle the current row to the next (`dir = 1`) or previous (`-1`) value and write to config.
impl Item {
    /// Rows backed by `policy.toml` instead of `config.toml`.
    fn is_policy(self) -> bool {
        self.is_rule_list() || self.risk_kind().is_some()
    }

    /// Rows holding a list of `policy.toml` rules.
    pub(crate) fn is_rule_list(self) -> bool {
        matches!(self, Item::PolicyDeny | Item::PolicyAllow)
    }

    /// Rows holding a list, edited entry by entry.
    pub(crate) fn is_list(self) -> bool {
        self.is_rule_list() || matches!(self, Item::List(_))
    }

    fn risk_kind(self) -> Option<RiskKind> {
        match self {
            Item::RiskForcePush => Some(RiskKind::ForcePush),
            Item::RiskSshKey => Some(RiskKind::SshKey),
            Item::RiskDelete => Some(RiskKind::Delete),
            _ => None,
        }
    }

    fn risk_current(self, s: &Settings) -> String {
        match (self.risk_kind(), &s.policy) {
            (Some(kind), Ok(p)) => p.risks.action(kind).id().to_string(),
            _ => tr!("無法讀取"),
        }
    }

    /// The entries of this row, with the project's policy rules marked.
    fn rules(self, s: &Settings) -> Vec<(String, String)> {
        let same = |rule: &String| (rule.clone(), rule.clone());
        if let Item::List(list) = self {
            let inherited = |entry: &String| {
                matches!(s.scope, Scope::Project(_))
                    && !list.is_global_only()
                    && !list.entries(&s.local_cfg, &s.agent).contains(entry)
            };
            return list
                .entries(&s.cfg, &s.agent)
                .iter()
                .map(|e| {
                    if inherited(e) {
                        (e.clone(), tr!("{rule} (全域)", rule = e))
                    } else {
                        same(e)
                    }
                })
                .collect();
        }
        let global = s.policy.as_ref().ok();
        if self == Item::PolicyAllow {
            return global.map_or_else(Vec::new, |p| p.allow.iter().map(same).collect());
        }
        let global = global.into_iter().flat_map(|p| p.deny.iter().map(same));
        let local = s.local_policy.as_ref().ok().into_iter().flat_map(|p| {
            p.deny
                .iter()
                .map(|rule| (rule.clone(), tr!("{rule} (專案)", rule = rule)))
        });
        global.chain(local).collect()
    }

    /// Why the rules of this row cannot be read.
    fn rules_error(self, s: &Settings) -> Option<String> {
        if !self.is_policy() {
            return None;
        }
        let local = (self == Item::PolicyDeny).then_some(&s.local_policy);
        let mut sources = [Some(&s.policy), local].into_iter().flatten();
        let error = sources.find_map(|p| p.as_ref().err())?;
        // The lines after the first quote the file.
        error.lines().next().map(str::to_string)
    }

    fn rules_summary(self, s: &Settings) -> String {
        if self.rules_error(s).is_some() {
            return tr!("無法讀取");
        }
        let rules = self.rules(s);
        match rules.as_slice() {
            [] => tr!("未設定"),
            [(_, only)] => only.clone(),
            [(_, first), ..] => tr!("{first} 等 {n} 項", first = first, n = rules.len()),
        }
    }
}

/// A change to `policy.toml`.
enum PolicyEdit<'a> {
    Risk(RiskKind, &'a str),
    Add(Item, &'a str),
    Remove(Item, &'a str),
}

/// Applies an edit to the global `policy.toml` and returns the status line.
fn edit_policy(s: &mut Settings, edit: &PolicyEdit) -> String {
    use ertangle_daemon::config::TomlValue;

    let path = s.policy_path();
    // Read again: the file may have been edited since the panel opened, and a broken one must
    // not be overwritten.
    s.reload_policy();
    let policy = match &s.policy {
        Ok(policy) => policy,
        Err(e) => {
            let first = e.lines().next().unwrap_or_default();
            return tr!("規則檔格式錯誤，請先修正：{e}", e = first);
        }
    };
    let list = |item: Item| match item {
        Item::PolicyAllow => ("allow", policy.allow.clone()),
        _ => ("deny", policy.deny.clone()),
    };
    let texts =
        |rules: Vec<String>| TomlValue::Array(rules.into_iter().map(TomlValue::String).collect());
    let (table, key, value): (&[&str], &str, TomlValue) = match *edit {
        PolicyEdit::Risk(kind, action) => {
            let key = match kind {
                RiskKind::ForcePush => "force_push",
                RiskKind::SshKey => "ssh_key",
                RiskKind::Delete => "delete_outside",
                RiskKind::Destroy | RiskKind::Unclear => return String::new(),
            };
            (&["risks"], key, TomlValue::String(action.to_string()))
        }
        PolicyEdit::Add(item, rule) => {
            let (key, mut rules) = list(item);
            if rules.iter().any(|r| r == rule) {
                return tr!("已經有這條規則：{rule}", rule = rule);
            }
            rules.push(rule.to_string());
            (&[], key, texts(rules))
        }
        PolicyEdit::Remove(item, rule) => {
            let (key, mut rules) = list(item);
            let before = rules.len();
            rules.retain(|r| r != rule);
            if rules.len() == before {
                return tr!("這是專案的規則，請編輯專案的 .ertangle/policy.toml");
            }
            (&[], key, texts(rules))
        }
    };
    let saved = Config::set_toml(&path, table, key, Some(value));
    s.reload_policy();
    match (saved, edit) {
        (Err(e), _) => tr!("寫入設定失敗：{e}", e = e),
        (Ok(()), PolicyEdit::Risk(..)) => tr!("已儲存到 {path}", path = path.display()),
        (Ok(()), PolicyEdit::Add(_, rule)) => tr!("已新增規則：{rule}", rule = rule),
        (Ok(()), PolicyEdit::Remove(_, rule)) => tr!("已刪除規則：{rule}", rule = rule),
    }
}

/// Says that the config of an untrusted project may not relax `key`.
pub(crate) fn untrusted_message(key: &str) -> String {
    tr!(
        "未信任此專案，專案設定不能放寬 {key}。請先在分頁 8 開啟「信任此專案」",
        key = key
    )
}

/// Adds or removes one entry of a `config.toml` list and returns the status line.
fn edit_config_list(s: &mut Settings, list: ListKey, edit: ListEdit<'_>) -> String {
    let project = matches!(s.scope, Scope::Project(_));
    if project && list.is_global_only() {
        return tr!("此設定僅限全域 config.toml (請按 s 切換回全域)");
    }
    let agent = s.agent.clone();
    // Without trust a project adds to the disallowed tools instead of replacing them.
    let adds_to_global = project && list == ListKey::AgentDisallowedTools && !s.project_trusted;
    match edit {
        ListEdit::Add(entry) => {
            if let Some(reason) = list.invalid_reason(entry) {
                return reason;
            }
            if let Some(refusal) = s.trust_refusal(Item::List(list), entry) {
                return refusal;
            }
        }
        ListEdit::Remove(entry) => {
            let has = |cfg: &Config| list.entries(cfg, &agent).iter().any(|e| e == entry);
            if let Some(refusal) = s.trust_refusal(Item::List(list), entry) {
                return refusal;
            }
            let inherited = if adds_to_global {
                has(&Config::load_file(&s.global_path))
            } else {
                !list.replaces_inherited() && has(&s.cfg) && !has(&s.local_cfg)
            };
            if project && inherited {
                return tr!("這是全域設定的項目，請按 s 切換到全域再刪除");
            }
        }
    }
    let path = s.target_path();
    let saved = if list == ListKey::AgentEnv {
        s.reload_configs();
        let target_cfg = if project { &s.local_cfg } else { &s.cfg };
        let existing = target_cfg.agents.get(&agent).map(|a| &a.env);
        edit_map_entry(&path, &["agents", &agent], "env", existing, edit)
    } else if list == ListKey::ThemeColors {
        s.reload_configs();
        let existing = Some(&s.cfg.tui.theme_colors);
        edit_map_entry(&path, &["tui"], "theme_colors", existing, edit)
    } else if list.replaces_inherited() {
        // Read again: the file may have been edited since the panel opened.
        s.reload_configs();
        let in_effect = list.entries(&s.cfg, &agent);
        match edit {
            ListEdit::Add(entry) if adds_to_global && in_effect.iter().any(|e| e == entry) => {
                Ok(false)
            }
            _ if adds_to_global => {
                let own = list.entries(&s.local_cfg, &agent);
                write_effective_list(&path, list, &agent, own, edit)
            }
            _ => write_effective_list(&path, list, &agent, in_effect, edit),
        }
    } else {
        let (table, key) = list.table_and_key(&agent);
        Config::edit_list(&path, &table, key, edit)
    };
    s.reload_configs();
    // A project file cannot hold an empty list for keys that inherit from global when empty.
    let inherited_fallback =
        list == ListKey::HandoffFallback && project && s.local_cfg.handoff.fallback.is_empty();
    let inherited_list = project
        && list.replaces_inherited()
        && !list.keeps_empty()
        && list != ListKey::HandoffFallback
        && list.entries(&s.local_cfg, &agent).is_empty()
        && !list.entries(&s.cfg, &agent).is_empty();
    match (saved, edit) {
        (Err(e), _) => tr!("寫入設定失敗：{e}", e = e),
        (Ok(true), ListEdit::Remove(_)) if inherited_fallback => {
            tr!("專案清單已清空，沿用全域的換手目標")
        }
        (Ok(true), ListEdit::Remove(_)) if inherited_list => {
            tr!("專案清單已清空，沿用全域設定")
        }
        (Ok(true), ListEdit::Add(value)) => tr!("已新增：{value}", value = value),
        (Ok(true), ListEdit::Remove(value)) => tr!("已刪除：{value}", value = value),
        (Ok(false), ListEdit::Add(value)) => tr!("清單裡已經有：{value}", value = value),
        (Ok(false), ListEdit::Remove(value)) => tr!("清單裡沒有：{value}", value = value),
    }
}

/// Adds, updates, or removes one `KEY=VALUE` entry in the table `parent.name`.
fn edit_map_entry(
    path: &std::path::Path,
    parent: &[&str],
    name: &str,
    existing: Option<&std::collections::BTreeMap<String, String>>,
    edit: ListEdit<'_>,
) -> anyhow::Result<bool> {
    use ertangle_daemon::config::TomlValue;

    let mut table = parent.to_vec();
    table.push(name);
    match edit {
        ListEdit::Add(entry) => {
            // Checked by `ListKey::invalid_reason`.
            let Some((key, value)) = entry.split_once('=') else {
                return Ok(false);
            };
            if existing.and_then(|m| m.get(key)).map(String::as_str) == Some(value) {
                return Ok(false);
            }
            let value = TomlValue::String(value.to_string());
            Config::set_toml(path, &table, key, Some(value))?;
            Ok(true)
        }
        ListEdit::Remove(entry) => {
            let Some((key, _)) = entry.split_once('=') else {
                return Ok(false);
            };
            let Some(map) = existing else {
                return Ok(false);
            };
            if !map.contains_key(key) {
                return Ok(false);
            }
            if map.len() == 1 {
                Config::set_toml(path, parent, name, None)?;
            } else {
                Config::set_toml(path, &table, key, None)?;
            }
            Ok(true)
        }
    }
}

/// Writes the whole list to `path`, starting from the entries in effect, so that editing an
/// inherited or built-in list keeps its other entries. Reports whether the list changed.
fn write_effective_list(
    path: &std::path::Path,
    list: ListKey,
    agent: &str,
    mut entries: Vec<String>,
    edit: ListEdit<'_>,
) -> anyhow::Result<bool> {
    use ertangle_daemon::config::TomlValue;

    let before = entries.len();
    match edit {
        ListEdit::Add(value) if !entries.iter().any(|e| e == value) => {
            entries.push(value.to_string())
        }
        ListEdit::Add(_) => {}
        ListEdit::Remove(value) => entries.retain(|e| e != value),
    }
    if entries.len() == before {
        return Ok(false);
    }
    // An empty `idle_roles` or `notify` means none; without the key each has a default.
    let value = (!entries.is_empty() || list.keeps_empty())
        .then(|| TomlValue::Array(entries.into_iter().map(TomlValue::String).collect()));
    let (table, key) = list.table_and_key(agent);
    Config::set_toml(path, &table, key, value)?;
    Ok(true)
}

/// Writes a `[roles.<role>]` value (empty = unset) and returns the status line.
fn apply_role(s: &mut Settings, role: RoleSlot, field: RoleField, value: &str) -> String {
    let path = s.target_path();
    let dotted = |field: RoleField| format!("roles.{}.{}", role.id(), field.key());
    let value = match field {
        RoleField::ReadOnly => (value == "on").to_string(),
        _ => value.to_string(),
    };
    let saved = if field != RoleField::Agent {
        Config::config_set(&path, &dotted(field), &value)
    } else if role_value(&s.cfg, role, field) != value {
        // One write, so the old agent's model cannot be left behind.
        Config::set_role_agent(
            &path,
            role.id(),
            (!value.is_empty()).then_some(value.as_str()),
        )
    } else {
        Ok(())
    };
    s.reload_configs();
    match saved {
        Ok(()) => {
            if field == RoleField::Agent && !value.is_empty() {
                s.fetch_models_for(&value);
            }
            tr!(
                "已儲存到 {path} (新建立的 session 起生效)",
                path = path.display()
            )
        }
        Err(e) => tr!("寫入設定失敗：{e}", e = e),
    }
}

fn role_value(cfg: &Config, role: RoleSlot, field: RoleField) -> String {
    match field {
        RoleField::ReadOnly => on_off(
            cfg.roles
                .get(role.id())
                .and_then(|r| r.read_only)
                .unwrap_or(false),
        ),
        _ => role_value_set(cfg, role, field),
    }
}

/// The value written in `cfg`; empty when the key is absent.
fn role_value_set(cfg: &Config, role: RoleSlot, field: RoleField) -> String {
    let Some(r) = cfg.roles.get(role.id()) else {
        return String::new();
    };
    match field {
        RoleField::Agent => r.agent.clone(),
        RoleField::Model => r.model.clone(),
        RoleField::Effort => r.effort.clone(),
        RoleField::Permission => r.permission.clone(),
        RoleField::ReadOnly => r.read_only.map(on_off),
        RoleField::Instructions => r.instructions.clone(),
    }
    .unwrap_or_default()
}

fn role_choices(s: &Settings, role: RoleSlot, field: RoleField) -> Vec<(String, String)> {
    let pair = |v: &str, l: &str| (v.to_string(), l.to_string());
    let unset = match (role, field) {
        (RoleSlot::Reviewer, RoleField::Agent | RoleField::Model) => pair("", &tr!("沿用 worker")),
        _ => pair("", &tr!("未設定")),
    };
    match field {
        RoleField::Agent => std::iter::once(unset)
            .chain(installed_agents().into_iter().map(|a| pair(a, a)))
            .collect(),
        RoleField::Model => match s.role_agent(role) {
            Some(a) => model_choices_for(s, &a),
            None => vec![unset],
        },
        RoleField::Effort => std::iter::once(unset)
            .chain(ertangle_adapter::EFFORT_LEVELS.iter().map(|l| pair(l, l)))
            .collect(),
        RoleField::Permission => vec![
            pair("", &tr!("沿用預設權限")),
            pair("ask", "ask"),
            pair("auto", "auto"),
            pair("bypass", "bypass"),
        ],
        RoleField::ReadOnly => vec![pair("on", &tr!("開")), pair("off", &tr!("關"))],
        RoleField::Instructions => vec![unset],
    }
}

fn role_field_label(field: RoleField) -> String {
    match field {
        RoleField::Agent => tr!("agent"),
        RoleField::Model => tr!("model"),
        RoleField::Effort => tr!("effort"),
        RoleField::Permission => tr!("權限"),
        RoleField::ReadOnly => tr!("唯讀"),
        RoleField::Instructions => tr!("角色說明"),
    }
}

fn role_description(role: RoleSlot, field: RoleField) -> String {
    let role = role.id();
    match field {
        RoleField::Agent => tr!(
            "roles.{role}.agent：{role} session 固定使用的 agent CLI。換成其他 agent 時不沿用原本的 model。",
            role = role
        ),
        RoleField::Model => tr!(
            "roles.{role}.model：{role} session 未指定 model 時使用。先指定 agent 可從清單挑選，也可直接輸入名稱。",
            role = role
        ),
        RoleField::Effort => tr!(
            "roles.{role}.effort：{role} session 未指定 effort 時使用，優先於 agent 的預設值。",
            role = role
        ),
        RoleField::Permission => tr!(
            "roles.{role}.permission：{role} session 的權限模式，優先於「預設權限」。",
            role = role
        ),
        RoleField::ReadOnly => tr!(
            "roles.{role}.read_only：{role} session 啟動時要求 agent CLI 使用唯讀模式。",
            role = role
        ),
        RoleField::Instructions => tr!(
            "roles.{role}.instructions：只附加在 {role} session 協作說明後的文字。",
            role = role
        ),
    }
}

fn cycle(app: &mut App, writer: Option<&mut HostRouter>, dir: isize) {
    let (item, value) = {
        let Some(s) = app.settings.as_ref() else {
            return;
        };
        let Some(item) = s.item() else {
            return;
        };
        let choices = item.choices(s);
        if choices.is_empty() || item.is_list() {
            return;
        }
        let cur = item.current(s);
        let idx = choices.iter().position(|(v, _)| *v == cur).unwrap_or(0) as isize;
        let next = (idx + dir).rem_euclid(choices.len() as isize) as usize;
        let value = choices
            .get(next)
            .map_or_else(String::new, |(v, _)| v.clone());
        (item, value)
    };
    if item == Item::Theme {
        // Live preview only; `Enter` persists and anything else restores the saved theme.
        if !theme_locked(app) {
            show_theme_preview(app, value);
        }
        return;
    }
    apply_value(app, writer, value);
}

/// Write `[listen]` enabled/addr (empty `value` disables) and return the status message.
/// The listener is bound at daemon start, so the message says a restart is needed.
fn apply_listen_addr(s: &mut Settings, path: &std::path::Path, value: &str) -> String {
    use ertangle_daemon::config::TomlValue;
    let (enabled, addr) = if value.is_empty() {
        (TomlValue::Boolean(false), None)
    } else {
        (
            TomlValue::Boolean(true),
            Some(TomlValue::String(value.to_string())),
        )
    };
    let written = Config::set_toml(path, &["listen"], "enabled", Some(enabled))
        .and_then(|()| Config::set_toml(path, &["listen"], "addr", addr));
    if let Err(e) = written {
        return tr!("寫入設定失敗：{e}", e = e);
    }
    s.cfg = Config::load_file(path);
    if value.is_empty() {
        tr!(
            "已關閉遠端監聽並儲存至 {path} (重啟 daemon 後生效)",
            path = path.display()
        )
    } else if listen_needs_allow_public(value) && !s.cfg.listen.allow_public() {
        tr!(
            "已儲存，但 {value} 屬公開位址：請同時開啟「允許公開位址」，否則 daemon 會拒絕啟動",
            value = value
        )
    } else {
        tr!(
            "已儲存至 {path} (重啟 daemon 後生效)",
            path = path.display()
        )
    }
}

/// Whether `addr` is neither loopback nor Tailscale, so the daemon refuses it without `allow_public`.
fn listen_needs_allow_public(addr: &str) -> bool {
    if addr == "tailscale" || addr.starts_with("tailscale:") {
        return false;
    }
    let host = addr.rsplit_once(':').map_or(addr, |(h, _)| h);
    match host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
        Ok(ip) => !ip.is_loopback() && !ertangle_daemon::is_tailscale_ip(ip),
        Err(_) => host != "localhost",
    }
}

/// Writes a free-text row (empty = unset) and returns the status line.
fn apply_text(s: &mut Settings, item: Item, value: &str) -> String {
    let path = s.target_path();
    // A hand-written multi-line value is kept when it is picked again unchanged.
    if value.contains(char::is_control) && value != item.current(s).trim() {
        return tr!("無效的內容：不可空白，也不可含換行或控制字元");
    }
    if item == Item::CollabPromptFile && !value.is_empty() {
        // Resolved as the daemon does: relative to the global config directory.
        let file = s.global_path.parent().map(|dir| dir.join(value));
        if let Some(Err(e)) = file.map(std::fs::read_to_string) {
            return tr!("讀不到檔案 {path}：{e}", path = value, e = e);
        }
    }
    if item == Item::XHostName && !value.is_empty() {
        if let Err(e) = ertangle_daemon::config::validate_host_name(value) {
            return e;
        }
    }
    let Some((table, key)) = item.table_and_key_in(s) else {
        return String::new();
    };
    let table: Vec<&str> = table.iter().map(String::as_str).collect();
    match Config::set_value(&path, &table, key, value) {
        Ok(()) => {
            s.reload_configs();
            if item == Item::TuiNotifyCommand {
                tr!("已儲存到 {path} (下次啟動 TUI 生效)", path = path.display())
            } else if matches!(
                item,
                Item::GitPreMerge | Item::XHostName | Item::PlaybookDescription(_)
            ) {
                tr!("已儲存到 {path}", path = path.display())
            } else {
                tr!(
                    "已儲存到 {path} (新建立的 session 起生效)",
                    path = path.display()
                )
            }
        }
        Err(e) => tr!("寫入設定失敗：{e}", e = e),
    }
}

/// Set the currently selected item to `value` and write to config.
/// Writes a usage limit (empty = back to the default) and returns the status text.
fn apply_limit(s: &mut Settings, path: &std::path::Path, item: Item, value: &str) -> String {
    use ertangle_daemon::config::TomlValue;

    let Some((table, key)) = item.table_and_key(&s.agent) else {
        return String::new();
    };
    let table: Vec<&str> = table.iter().map(String::as_str).collect();
    let toml_value = if value.trim().is_empty() {
        None
    } else {
        let parsed = item.parse_limit(value).and_then(|v| match item {
            Item::LimitSessionUsd | Item::LimitTreeUsd | Item::LimitRoleUsd(_) => {
                v.parse().ok().map(TomlValue::Float)
            }
            _ => v.parse().ok().map(TomlValue::Integer),
        });
        if parsed.is_none() {
            return tr!("無效的數字：{value}", value = value);
        }
        parsed
    };
    match Config::set_toml(path, &table, key, toml_value) {
        Ok(()) => {
            s.reload_configs();
            if item == Item::TuiNotifyMinTurn {
                tr!("已儲存到 {path} (下次啟動 TUI 生效)", path = path.display())
            } else if matches!(item, Item::LimitSessionUsd | Item::LimitRoleUsd(_)) {
                tr!(
                    "已儲存到 {path} (新建立的 session 起生效)",
                    path = path.display()
                )
            } else {
                tr!("已儲存到 {path}", path = path.display())
            }
        }
        Err(e) => tr!("寫入設定失敗：{e}", e = e),
    }
}

fn apply_value(app: &mut App, writer: Option<&mut HostRouter>, value: String) {
    let item = app.settings.as_ref().and_then(Settings::item);
    let Some(item) = item else {
        return;
    };
    if item.is_xhost() {
        return;
    }
    if let Item::List(list) = item {
        if let Some(s) = app.settings.as_mut() {
            app.status = edit_config_list(s, list, ListEdit::Add(value.trim()));
        }
        sync_hidden_projects(app, list);
        return;
    }
    if item.is_policy() {
        let edit = match item.risk_kind() {
            Some(kind) => PolicyEdit::Risk(kind, &value),
            None => PolicyEdit::Add(item, &value),
        };
        if let Some(s) = app.settings.as_mut() {
            app.status = edit_policy(s, &edit);
        }
        return;
    }
    if item == Item::Theme {
        if theme_locked(app) {
            return;
        }
        if !app.set_theme(&value) {
            revert_theme_preview(app);
        } else if let Some(s) = app.settings.as_mut() {
            s.reload_configs();
            s.saved_theme = app.theme.clone();
            s.saved_theme_name = app.theme_name.clone();
            s.preview_theme = None;
        }
        return;
    }
    let Some(s) = app.settings.as_mut() else {
        return;
    };
    if item == Item::TargetAgent {
        s.agent = value;
        let agent = s.agent.clone();
        s.fetch_models_for(&agent);
        return;
    }
    if item == Item::TrustProject {
        app.status = s.set_project_trust(value == "on");
        return;
    }
    if matches!(s.scope, Scope::Project(_)) && !item.is_project_overridable() {
        app.status = tr!("此設定僅限全域 config.toml (請按 s 切換回全域)");
        return;
    }
    if item == Item::Role(RoleSlot::Reviewer, RoleField::Model)
        && s.role_agent(RoleSlot::Reviewer).is_none()
        && !value.is_empty()
    {
        app.status = tr!("請先設定 Reviewer agent，再指定 Reviewer model");
        return;
    }
    if let Some(refusal) = s.trust_refusal(item, &value) {
        app.status = refusal;
        return;
    }
    if item.is_text() {
        app.status = apply_text(s, item, value.trim());
        return;
    }
    if item == Item::ReviewReadOnlySandbox && matches!(s.scope, Scope::Project(_)) && value == "off"
    {
        app.status = tr!("專案設定只能開啟唯讀沙箱，請按 s 切換到全域再關閉");
        return;
    }
    if item == Item::Autostart {
        // The file is on this machine, which is not where the daemon in use runs.
        app.status = if app.active_host != "local" || app.remote_addr.is_some() {
            tr!("開機自動執行只能在本機設定，請在該主機執行 `ertangle autostart on`")
        } else {
            app.autostart.start(value == "on")
        };
        return;
    }
    if let Item::Role(role, field) = item {
        app.status = apply_role(s, role, field, &value);
        return;
    }
    if item == Item::DefaultMaxAgentPermission
        && !matches!(value.as_str(), "" | "ask" | "auto" | "bypass")
    {
        app.status = tr!(
            "無效的設定值：{key} = {value}",
            key = "defaults.max_agent_permission",
            value = value
        );
        return;
    }
    if item == Item::AgentSandbox
        && !matches!(
            value.as_str(),
            "" | "read-only" | "workspace-write" | "danger-full-access"
        )
    {
        app.status = tr!(
            "無效的設定值：{key} = {value}",
            key = format!("agents.{}.sandbox", s.agent),
            value = value
        );
        return;
    }
    let path = s.target_path();
    if let Some(slot) = item.worker_slot() {
        let mut order = s.cfg.defaults.worker_order.clone();
        order.resize(order.len().max(slot + 1), String::new());
        if let Some(elem) = order.get_mut(slot) {
            *elem = value;
        }
        // Remove empty slots and duplicate agents while preserving relative order.
        let mut seen = std::collections::HashSet::new();
        order.retain(|a| !a.is_empty() && seen.insert(a.clone()));
        let toml_value = (!order.is_empty()).then(|| {
            ertangle_daemon::config::TomlValue::Array(
                order
                    .into_iter()
                    .map(ertangle_daemon::config::TomlValue::String)
                    .collect(),
            )
        });
        app.status = match Config::set_toml(&path, &["defaults"], "worker_order", toml_value) {
            Ok(()) => {
                s.reload_configs();
                tr!(
                    "已儲存到 {path} (新建立的 session 起生效)",
                    path = path.display()
                )
            }
            Err(e) => tr!("寫入設定失敗：{e}", e = e),
        };
        return;
    }
    if item == Item::WebCompanion {
        let (enabled_val, addr_val) = if value.is_empty() {
            (
                Some(ertangle_daemon::config::TomlValue::Boolean(false)),
                None,
            )
        } else {
            (
                Some(ertangle_daemon::config::TomlValue::Boolean(true)),
                Some(ertangle_daemon::config::TomlValue::String(value.clone())),
            )
        };
        // The daemon is told only what was saved, or it would change back at its next start.
        let saved = Config::set_toml(&path, &["web"], "enabled", enabled_val)
            .and_then(|()| Config::set_toml(&path, &["web"], "addr", addr_val));
        if let Err(e) = saved {
            app.status = tr!("寫入設定失敗：{e}", e = e);
            return;
        }
        s.cfg = Config::load_file(&path);
        if let Some(w) = writer {
            if value.is_empty() {
                // Send control request to daemon; ignore if disconnected.
                let _ = crate::send(
                    w,
                    &ertangle_protocol::Request::WebControl {
                        enabled: Some(false),
                        addr: None,
                    },
                );
                app.status = tr!("已關閉 Web 版並儲存至 {path}", path = path.display());
            } else {
                // Send control request to daemon; ignore if disconnected.
                let _ = crate::send(
                    w,
                    &ertangle_protocol::Request::WebControl {
                        enabled: Some(true),
                        addr: Some(value.clone()),
                    },
                );
                app.status = tr!("已啟動 Web 版並儲存至 {path}", path = path.display());
            }
        } else {
            app.status = tr!("已儲存到 {path}", path = path.display());
        }
        return;
    }
    if item == Item::ReviewSuggestMinLines || item == Item::ReviewSuggestPaths {
        let dotted_key = if item == Item::ReviewSuggestMinLines {
            "review.suggest.min_lines"
        } else {
            "review.suggest.paths"
        };
        app.status = match Config::config_set(&path, dotted_key, &value) {
            Ok(()) => {
                s.reload_configs();
                tr!("已儲存到 {path}", path = path.display())
            }
            Err(e) => tr!("寫入設定失敗：{e}", e = e),
        };
        return;
    }
    if matches!(
        item,
        Item::AutoCompactIdle
            | Item::AutoCompactColdHintMinTokens
            | Item::AutoCompactThreshold
            | Item::AutoCompactMaxTokens
            | Item::CoordinatorAutoCompactMaxTokens
            | Item::WorkerAutoCompactMaxTokens
            | Item::ReviewerAutoCompactMaxTokens
            | Item::AutoCompactIdleMinTokens
    ) {
        let dotted_key = match item {
            Item::AutoCompactIdle => "auto_compact.idle_minutes",
            Item::AutoCompactColdHintMinTokens => "auto_compact.cold_hint_min_tokens",
            Item::AutoCompactThreshold => "auto_compact.threshold_percent",
            Item::AutoCompactMaxTokens => "auto_compact.max_tokens",
            Item::CoordinatorAutoCompactMaxTokens => "roles.coordinator.auto_compact_max_tokens",
            Item::WorkerAutoCompactMaxTokens => "roles.worker.auto_compact_max_tokens",
            Item::ReviewerAutoCompactMaxTokens => "roles.reviewer.auto_compact_max_tokens",
            Item::AutoCompactIdleMinTokens => "auto_compact.idle_min_tokens",
            _ => return,
        };
        let cleaned = value.trim().replace([',', '_'], "");
        app.status = match Config::config_set(&path, dotted_key, &cleaned) {
            Ok(()) => {
                s.reload_configs();
                if item == Item::AutoCompactColdHintMinTokens {
                    app.cold_hint_min_tokens = s.cold_hint_min_tokens();
                    app.cold_hint_by_project.clear();
                }
                tr!("已儲存到 {path}", path = path.display())
            }
            Err(e) => tr!("寫入設定失敗：{e}", e = e),
        };
        return;
    }
    if item.is_limit() {
        app.status = apply_limit(s, &path, item, &value);
        return;
    }
    if let Item::PlaybookEnabled(_) = item {
        let Some((table, key)) = item.table_and_key_in(s) else {
            return;
        };
        let table: Vec<&str> = table.iter().map(String::as_str).collect();
        let enabled = ertangle_daemon::config::TomlValue::Boolean(value == "on");
        app.status = match Config::set_toml(&path, &table, key, Some(enabled)) {
            Ok(()) => {
                s.reload_configs();
                tr!("已儲存到 {path}", path = path.display())
            }
            Err(e) => tr!("寫入設定失敗：{e}", e = e),
        };
        return;
    }
    if item == Item::TuiLayout && !value.is_empty() && LayoutMode::parse(&value).is_none() {
        app.status = tr!(
            "無效的設定值：{key} = {value}",
            key = "tui.layout",
            value = value
        );
        return;
    }
    if item == Item::ListenAddr {
        app.status = apply_listen_addr(s, &path, &value);
        return;
    }
    if item == Item::WebPort {
        let port_val = if value.is_empty() {
            None
        } else {
            value
                .parse::<i64>()
                .ok()
                .map(ertangle_daemon::config::TomlValue::Integer)
        };
        if let Err(e) = Config::set_toml(&path, &["web"], "port", port_val) {
            app.status = tr!("寫入設定失敗：{e}", e = e);
            return;
        }
        s.cfg = Config::load_file(&path);
        if s.cfg.web.is_enabled() {
            if let Some(w) = writer {
                let addr = s.cfg.web.resolved_addr();
                // Send control request to daemon; ignore if disconnected.
                let _ = crate::send(
                    w,
                    &ertangle_protocol::Request::WebControl {
                        enabled: Some(true),
                        addr: Some(addr),
                    },
                );
            }
        }
        app.status = tr!("已更新 Web 版連接埠並儲存至 {path}", path = path.display());
        return;
    }
    if item == Item::KeepAwake {
        // Power settings are written only to the global config and immediately notify the daemon to acquire/release the inhibitor.
        let enabled = value == "on";
        let toml_value = Some(ertangle_daemon::config::TomlValue::Boolean(enabled));
        match Config::set_toml(&path, &["power"], "keep_awake", toml_value) {
            Ok(()) => {
                s.cfg = Config::load_file(&path);
                if let Some(w) = writer {
                    let _ = crate::send(w, &ertangle_protocol::Request::KeepAwake { enabled });
                }
                app.status = tr!("已更新防休眠並儲存至 {path}", path = path.display());
            }
            Err(e) => app.status = tr!("寫入設定失敗：{e}", e = e),
        }
        return;
    }
    let (table, key): (&[&str], &str) = match item {
        Item::DefaultAgent => (&["defaults"], "agent"),
        Item::DefaultRole => (&["defaults"], "role"),
        Item::DefaultPermission => (&["defaults"], "permission"),
        Item::SpawnWorktree => (&["agent_spawn"], "worktree"),
        Item::SpawnConfirm => (&["agent_spawn"], "confirm"),
        Item::SpawnMaxEffort => (&["agent_spawn"], "max_effort"),
        Item::ReviewMode => (&["review"], "mode"),
        Item::ReviewSpawnIfMissing => (&["review"], "spawn_if_missing"),
        Item::ReviewGateMerge => (&["review"], "gate_merge"),
        Item::ReviewMaxRounds => (&["review"], "max_rounds"),
        Item::ReviewPreferDifferentAgent => (&["review"], "prefer_different_agent"),
        Item::ReviewSuggestMinLines | Item::ReviewSuggestPaths => return,
        Item::SharedWorktreeDeps => (&["agent_spawn"], "shared_worktree_deps"),
        Item::GitAutoMergeQueue => (&["git"], "auto_merge_queue"),
        Item::GitAutoResolve => (&["git"], "auto_resolve_conflicts"),
        Item::ReviewAutoArchive => (&["review"], "auto_archive_ephemeral"),
        Item::ReviewReadOnlySandbox => (&["review"], "read_only_sandbox"),
        // Written by `apply_text`.
        Item::GitPreMerge | Item::CollabExtra | Item::CollabPromptFile | Item::AgentBin => return,
        Item::CollabInstructions => (&["collab"], "instructions"),
        Item::CollabDelegation => (&["collab"], "delegation"),
        Item::InjectSkill => (&["collab"], "inject_skill"),
        Item::TokenHints => (&["collab"], "token_hints"),
        Item::AutoResume => (&["agent_spawn"], "auto_resume"),
        Item::ResumeAfterQuota => (&["agent_spawn"], "resume_after_quota"),
        Item::AutoTitle => (&["sessions"], "auto_title"),
        Item::PromptSuggestions => (&["sessions"], "prompt_suggestions"),
        Item::AutoCompact => (&["auto_compact"], "enabled"),
        Item::AutoCompactMidTurn => (&["auto_compact"], "mid_turn"),
        Item::AutoCompactIdle
        | Item::AutoCompactColdHintMinTokens
        | Item::AutoCompactThreshold
        | Item::AutoCompactMaxTokens
        | Item::CoordinatorAutoCompactMaxTokens
        | Item::WorkerAutoCompactMaxTokens
        | Item::ReviewerAutoCompactMaxTokens
        | Item::AutoCompactIdleMinTokens => return,
        Item::LimitWorkerTokens
        | Item::LimitSessionUsd
        | Item::LimitTreeUsd
        | Item::LimitWarnPercent
        | Item::LimitMaxChildren
        | Item::LimitMaxDepth
        | Item::LimitSessionTokens
        | Item::LimitRoleTokens(_)
        | Item::LimitRoleUsd(_)
        | Item::SpawnMaxLiveChildren
        | Item::HandoffWarnPercent
        | Item::SessionsArchiveMax
        | Item::SessionsArchiveDays
        | Item::TuiNotifyMinTurn
        | Item::ScratchMaxSessions
        | Item::ScratchMaxMb
        | Item::ScratchTtlHours => return,
        Item::TuiNotifyCommand | Item::XHostName => return,
        Item::PlaybookEnabled(_) | Item::PlaybookDescription(_) => return,
        Item::TuiLayout => (&["tui"], "layout"),
        Item::TuiPromptTimes => (&["tui"], "prompt_times"),
        Item::WebAcceptMasterToken => (&["web"], "accept_master_token"),
        Item::XHostAllowPairing => (&["cross_host"], "allow_unauthenticated_pairing"),
        Item::DefaultMaxAgentPermission => (&["defaults"], "max_agent_permission"),
        Item::HandoffAuto => (&["handoff"], "auto"),
        Item::SharedCargoTarget => (&["agent_spawn"], "shared_cargo_target"),
        Item::MergeStrategy => (&["git"], "merge_strategy"),
        Item::ListenAllowPublic => (&["listen"], "allow_public"),
        Item::UpdateCheck => (&["update"], "check"),
        Item::WebCompanion
        | Item::WebPort
        | Item::ListenAddr
        | Item::KeepAwake
        | Item::Autostart => return,
        Item::XHostPairedHosts
        | Item::RiskForcePush
        | Item::RiskSshKey
        | Item::RiskDelete
        | Item::PolicyDeny
        | Item::PolicyAllow => return,
        Item::TrustProject => return,
        Item::SandboxMode => (&["sandbox"], "mode"),
        Item::SandboxNetwork => (&["sandbox"], "allow_network"),
        Item::Language => (&["tui"], "language"),
        Item::Theme => return,
        Item::Model => (&["agents", ""], "model"),
        Item::Effort => (&["agents", ""], "effort"),
        Item::AgentSandbox => (&["agents", ""], "sandbox"),
        Item::Role(..) | Item::List(_) => return,
        Item::TargetAgent => return,
        Item::WorkerOrder1 | Item::WorkerOrder2 | Item::WorkerOrder3 | Item::WorkerOrder4 => return,
    };
    let agent = s.agent.clone();
    let mut tbl: Vec<&str> = table.to_vec();
    if tbl.last() == Some(&"") {
        tbl.pop();
        tbl.push(&agent);
    }
    let toml_value = if item.is_toggle() {
        Some(ertangle_daemon::config::TomlValue::Boolean(value == "on"))
    } else if value.is_empty() {
        None
    } else if item == Item::ReviewMaxRounds {
        value
            .parse::<i64>()
            .ok()
            .map(ertangle_daemon::config::TomlValue::Integer)
    } else {
        Some(ertangle_daemon::config::TomlValue::String(value.clone()))
    };
    match Config::set_toml(&path, &tbl, key, toml_value) {
        Ok(()) => {
            s.reload_configs();
            if item == Item::UpdateCheck {
                app.upgrader.recheck_releases();
                app.status = tr!("已儲存到 {path}", path = path.display());
                return;
            }
            if item == Item::TuiPromptTimes {
                app.prompt_times = s.project_cfg().tui.prompt_times.unwrap_or(true);
                app.status = tr!("已儲存到 {path}", path = path.display());
                return;
            }
            if item == Item::PromptSuggestions {
                app.prompt_suggestions = Config::load_file(&s.global_path)
                    .sessions
                    .prompt_suggestions();
                app.status = tr!("已儲存到 {path}", path = path.display());
                return;
            }
            if item == Item::TuiLayout {
                app.status = tr!("已儲存到 {path} (下次啟動 TUI 生效)", path = path.display());
                return;
            }
            if matches!(
                item,
                Item::AutoResume
                    | Item::ResumeAfterQuota
                    | Item::AutoTitle
                    | Item::WebAcceptMasterToken
                    | Item::XHostAllowPairing
            ) {
                app.status = tr!("已儲存到 {path}", path = path.display());
                return;
            }
            if item == Item::MergeStrategy {
                app.status = tr!("已更新合併策略並儲存至 {path}", path = path.display());
                return;
            }
            if item == Item::Language {
                // Takes effect immediately: all subsequent rendered strings use the new language.
                let lang = ertangle_core::i18n::resolve(Some(&value));
                app.status = match ertangle_core::i18n::set_language(lang) {
                    Ok(()) => tr!("已儲存到 {path}", path = path.display()),
                    Err(e) => tr!("載入翻譯失敗：{e}", e = e),
                };
                return;
            }
            app.status = tr!(
                "已儲存到 {path} (新建立的 session 起生效)",
                path = path.display()
            );
        }
        Err(e) => app.status = tr!("寫入設定失敗：{e}", e = e),
    }
}

impl Settings {
    /// Persisted theme name, as opposed to one being previewed.
    pub(crate) fn saved_theme_name(&self) -> &str {
        &self.saved_theme_name
    }

    pub(crate) fn target_path(&self) -> std::path::PathBuf {
        match &self.scope {
            Scope::Global => self.global_path.clone(),
            Scope::Project(root) => project_config_path(root),
        }
    }

    fn policy_path(&self) -> std::path::PathBuf {
        self.global_path.with_file_name("policy.toml")
    }

    fn reload_policy(&mut self) {
        let dir = self.global_path.parent().map(std::path::Path::to_path_buf);
        self.policy = ertangle_daemon::load_policy(&dir.unwrap_or_default());
        self.local_policy = ertangle_daemon::load_local_policy(&self.project_root);
    }

    /// Effective cold-cache hint threshold of the project the settings were opened in.
    fn cold_hint_min_tokens(&self) -> u64 {
        self.project_cfg().auto_compact.cold_hint_min_tokens()
    }

    /// Effective config of the project.
    fn project_cfg(&self) -> Config {
        let global = Config::load_file(&self.global_path);
        Config::layered_for(global, self.local_cfg.clone(), &self.project_root)
    }

    fn reload_trust(&mut self) {
        let global = Config::load_file(&self.global_path);
        self.project_trusted = global.trusts(&self.project_root);
        self.applied_local_cfg =
            global.applied_project_cfg(self.local_cfg.clone(), &self.project_root);
    }

    /// Adds the project to `defaults.trusted_projects`, or removes it; returns the status line.
    fn set_project_trust(&mut self, on: bool) -> String {
        let Some(root) = self
            .project_root
            .canonicalize()
            .ok()
            .and_then(|p| p.to_str().map(str::to_string))
        else {
            return tr!("找不到專案目錄：{path}", path = self.project_root.display());
        };
        let trusted = Config::load_file(&self.global_path)
            .defaults
            .trusted_projects;
        let edits = if on {
            vec![ListEdit::Add(root.as_str())]
        } else {
            // The same directory may be listed under another spelling.
            let same = |p: &&String| {
                std::path::Path::new(p.as_str())
                    .canonicalize()
                    .is_ok_and(|p| p == std::path::Path::new(&root))
            };
            let listed = trusted.iter().filter(same);
            listed.map(|p| ListEdit::Remove(p.as_str())).collect()
        };
        for edit in edits {
            let saved =
                Config::edit_list(&self.global_path, &["defaults"], "trusted_projects", edit);
            if let Err(e) = saved {
                return tr!("寫入設定失敗：{e}", e = e);
            }
        }
        self.reload_configs();
        match (on, self.project_trusted) {
            (true, _) => tr!("已信任此專案，專案設定會完整套用 (新建立的 session 起生效)"),
            (false, false) => tr!("已取消信任，專案設定只能收緊權限 (新建立的 session 起生效)"),
            // A parent directory is trusted.
            (false, true) => tr!("上層目錄仍在「信任的專案」清單，請從清單刪除"),
        }
    }

    /// Why the project scope may not set `item` to `value`: it would be ignored, as the project is
    /// not trusted.
    fn trust_refusal(&self, item: Item, value: &str) -> Option<String> {
        use ertangle_daemon::config::TomlValue;

        if self.scope == Scope::Global || value.is_empty() {
            return None;
        }
        let (table, key) = item.table_and_key_in(self)?;
        let table: Vec<&str> = table.iter().map(String::as_str).collect();
        let toml_value = match item {
            Item::List(ListKey::AgentEnv) => {
                let (name, value) = parse_env_entry(value)?;
                let entry = (name.to_string(), TomlValue::String(value.to_string()));
                TomlValue::Table([entry].into_iter().collect())
            }
            Item::List(_) => TomlValue::Array(vec![TomlValue::String(value.to_string())]),
            _ if item.is_toggle() => TomlValue::Boolean(value == "on"),
            Item::LimitWarnPercent => TomlValue::Float(value.parse().ok()?),
            Item::LimitMaxChildren => TomlValue::Integer(value.parse().ok()?),
            _ => TomlValue::String(value.to_string()),
        };
        let global = Config::load_file(&self.global_path);
        Config::is_refused_in_project(&global, &self.project_root, &table, key, toml_value)
            .then(|| untrusted_message(&format!("{}.{key}", table.join("."))))
    }

    pub(crate) fn reload_configs(&mut self) {
        self.local_cfg = Config::load_file(&project_config_path(&self.project_root));
        self.reload_trust();
        self.cfg = match &self.scope {
            Scope::Global => Config::load_file(&self.global_path),
            Scope::Project(_) => self.project_cfg(),
        };
        self.fetch_role_models();
    }

    pub(crate) fn toggle_scope(&mut self) {
        self.scope = match self.scope {
            Scope::Global => Scope::Project(self.project_root.clone()),
            Scope::Project(_) => Scope::Global,
        };
        self.reload_configs();
        // The other scope may have fewer playbook rows.
        self.cursor = self.cursor.min(self.items().len().saturating_sub(1));
    }

    /// Items currently shown in the value-picker list (according to filter text).
    pub(crate) fn sub_visible(&self) -> Vec<(String, String)> {
        if let Some(Item::List(list)) = self.item().filter(|item| item.has_picker()) {
            return self.picker_visible(list);
        }
        let raw_filter = self.sub.as_ref().map(|s| s.filter.as_str()).unwrap_or("");
        let f = raw_filter.to_lowercase();
        let item = self.item();
        let choices = item.map_or_else(Vec::new, |i| i.choices(self));
        let mut visible: Vec<(String, String)> = choices
            .into_iter()
            .filter(|(v, l)| {
                f.is_empty() || v.to_lowercase().contains(&f) || l.to_lowercase().contains(&f)
            })
            .collect();
        let exact_match: Option<String> = match item {
            Some(
                Item::AutoCompactColdHintMinTokens
                | Item::AutoCompactMaxTokens
                | Item::CoordinatorAutoCompactMaxTokens
                | Item::WorkerAutoCompactMaxTokens
                | Item::ReviewSuggestMinLines
                | Item::ReviewerAutoCompactMaxTokens
                | Item::AutoCompactIdleMinTokens,
            ) => {
                let digits = raw_filter.trim().replace([',', '_'], "");
                (!digits.is_empty() && digits.parse::<u64>().is_ok()).then_some(digits)
            }
            Some(i) if i.is_limit() => i.parse_limit(raw_filter),
            Some(i) if i.is_text() => Some(raw_filter.trim().to_string()).filter(|t| !t.is_empty()),
            Some(
                Item::ReviewSuggestPaths
                | Item::PolicyDeny
                | Item::PolicyAllow
                | Item::List(_)
                | Item::Role(_, RoleField::Model),
            ) => {
                let trimmed = raw_filter.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            }
            _ => None,
        };
        if let Some(exact) = exact_match {
            if let Some(pos) = visible.iter().position(|(v, _)| v == &exact) {
                if pos > 0 {
                    let row = visible.remove(pos);
                    visible.insert(0, row);
                }
            } else {
                let shown = item
                    .and_then(|i| i.limit_label(&exact))
                    .unwrap_or_else(|| exact.clone());
                let label = if item.is_some_and(Item::is_list) {
                    tr!("新增：{value}", value = shown)
                } else {
                    tr!("自訂：{value}", value = shown)
                };
                visible.insert(0, (exact, label));
            }
        }
        visible
    }
}

/// The project picker reads its own copy of `tui.hidden_projects`.
fn sync_hidden_projects(app: &mut App, list: ListKey) {
    if list != ListKey::HiddenProjects {
        return;
    }
    if let Some(s) = app.settings.as_ref() {
        app.hidden_projects = Config::load_file(&s.global_path).tui.hidden_projects;
    }
}

/// The members of a playbook on one line, each with its agent and, if set, its model.
fn member_summary(pb: &PlaybookConfig) -> String {
    let member = |m: &ertangle_daemon::config::PlaybookMember| {
        let label = if m.label.is_empty() {
            &m.role
        } else {
            &m.label
        };
        match &m.model {
            Some(model) => format!("{label} ({} {model})", m.kind),
            None => format!("{label} ({})", m.kind),
        }
    };
    pb.sessions
        .iter()
        .map(member)
        .collect::<Vec<_>>()
        .join(" + ")
}

fn handle_sub_key(app: &mut App, writer: Option<&mut HostRouter>, key: KeyEvent) {
    let item = app.settings.as_ref().and_then(Settings::item);
    let Some(item) = item else {
        return;
    };
    if let Item::List(list) = item {
        if item.has_picker() {
            return picker::handle_key(app, list, key);
        }
    }
    // Theme preview follows the highlighted row so users see the palette before committing.
    let mut preview: Option<String> = None;
    {
        let Some(s) = app.settings.as_mut() else {
            return;
        };
        let n = s.sub_visible().len();
        let Some(sub) = s.sub.as_mut() else { return };
        match key.code {
            KeyCode::Esc => {
                s.sub = None;
                if item == Item::Theme && revert_theme_preview(app) {
                    app.status = tr!("已還原原本的主題");
                }
                return;
            }
            KeyCode::Down => sub.cursor = (sub.cursor + 1).min(n.saturating_sub(1)),
            KeyCode::Up => sub.cursor = sub.cursor.saturating_sub(1),
            KeyCode::PageDown => sub.cursor = (sub.cursor + 10).min(n.saturating_sub(1)),
            KeyCode::PageUp => sub.cursor = sub.cursor.saturating_sub(10),
            KeyCode::Backspace => {
                sub.filter.pop();
                sub.cursor = 0;
            }
            KeyCode::Char(c) => {
                sub.filter.push(c);
                sub.cursor = 0;
            }
            KeyCode::Enter | KeyCode::Delete if item.is_list() => {
                let (cursor, adding) = (sub.cursor, !sub.filter.trim().is_empty());
                let Some((rule, _)) = s.sub_visible().get(cursor).cloned() else {
                    return;
                };
                app.status = match (item, key.code == KeyCode::Delete) {
                    (Item::List(list), true) => edit_config_list(s, list, ListEdit::Remove(&rule)),
                    (Item::List(list), false) if adding => {
                        edit_config_list(s, list, ListEdit::Add(rule.trim()))
                    }
                    (Item::List(_), false) => tr!("輸入文字可新增，按 Del 刪除選取的項目"),
                    (_, true) => edit_policy(s, &PolicyEdit::Remove(item, &rule)),
                    (_, false) if adding => edit_policy(s, &PolicyEdit::Add(item, &rule)),
                    (_, false) => tr!("輸入文字可新增規則，按 Del 刪除選取的規則"),
                };
                if let Item::List(list) = item {
                    sync_hidden_projects(app, list);
                }
                let Some(s) = app.settings.as_mut() else {
                    return;
                };
                // Stays open to edit several; the rest of the list is shown again.
                let rules = item.rules(s);
                let cursor = if adding {
                    // On the added rule, so that Del undoes it and not another one.
                    rules.iter().position(|(r, _)| *r == rule).unwrap_or(0)
                } else {
                    cursor.min(rules.len().saturating_sub(1))
                };
                s.sub = Some(Sub {
                    cursor,
                    ..Sub::default()
                });
                return;
            }
            KeyCode::Enter => {
                let cursor = sub.cursor;
                let pick = s.sub_visible().get(cursor).map(|(v, _)| v.clone());
                s.sub = None;
                if let (Item::PlaybookDescription(_), Some(v)) = (item, &pick) {
                    // With the field closed, the row stands for the switch again.
                    app.status = apply_text(s, item, v);
                } else if let Some(v) = pick {
                    apply_value(app, writer, v);
                } else {
                    revert_theme_preview(app);
                }
                return;
            }
            _ => {}
        }
        // Keep the cursor on the saved theme while it still matches the filter.
        if item == Item::Theme && matches!(key.code, KeyCode::Backspace | KeyCode::Char(_)) {
            let saved = s
                .sub_visible()
                .iter()
                .position(|(v, _)| *v == s.saved_theme_name);
            if let (Some(pos), Some(sub)) = (saved, s.sub.as_mut()) {
                sub.cursor = pos;
            }
        }
        if item == Item::Theme {
            preview = s
                .sub_visible()
                .get(s.sub.as_ref().map_or(0, |sub| sub.cursor))
                .map(|(v, _)| v.clone());
        }
    }
    if let Some(value) = preview {
        show_theme_preview(app, value);
    }
}

/// Open the value-picker list with the cursor on the current value.
fn open_sub(app: &mut App) {
    let Some(s) = app.settings.as_mut() else {
        return;
    };
    let Some(item) = s.item() else {
        return;
    };
    let cur = item.current(s);
    let cursor = item
        .choices(s)
        .iter()
        .position(|(v, _)| *v == cur)
        .unwrap_or(0);
    s.sub = Some(Sub {
        cursor,
        ..Sub::default()
    });
}

fn move_in_tab(s: &mut Settings, dir: isize) {
    let items = s.items();
    let Some(tab) = items.get(s.cursor).map(|item| item.tab()) else {
        return;
    };
    let indices = tab_indices(&items, tab);
    if indices.is_empty() {
        return;
    }
    let pos = indices.iter().position(|&i| i == s.cursor).unwrap_or(0);
    let next = if dir > 0 {
        (pos + 1) % indices.len()
    } else {
        (pos + indices.len() - 1) % indices.len()
    };
    if let Some(&idx) = indices.get(next) {
        s.cursor = idx;
    }
}

fn tab_indices(items: &[Item], tab: usize) -> Vec<usize> {
    items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| (item.tab() == tab).then_some(i))
        .collect()
}

/// Moves to the first row of the tab `step` picks from the current one.
fn switch_tab(s: &mut Settings, step: impl FnOnce(usize) -> usize) {
    let items = s.items();
    let current = items.get(s.cursor).map_or(0, |item| item.tab());
    let tab = step(current) % TAB_COUNT;
    if let Some(first) = tab_indices(&items, tab).first().copied() {
        s.cursor = first;
    }
}

pub(crate) fn handle_key(app: &mut App, writer: Option<&mut HostRouter>, key: KeyEvent) {
    if app.settings.as_ref().is_some_and(|s| s.sub.is_some()) {
        return handle_sub_key(app, writer, key);
    }
    // Only cycling and confirming keep a preview; every other key abandons it.
    if !matches!(
        key.code,
        KeyCode::Enter | KeyCode::Char(' ' | 'h' | 'l') | KeyCode::Left | KeyCode::Right
    ) {
        revert_theme_preview(app);
    }
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => {
            app.mode = Mode::Normal;
            app.settings = None;
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if let Some(s) = app.settings.as_mut() {
                move_in_tab(s, 1);
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if let Some(s) = app.settings.as_mut() {
                move_in_tab(s, -1);
            }
        }
        // Toggle switches directly; open a picker list for other items (lists are too long for Left/Right cycling).
        KeyCode::Char(' ') | KeyCode::Enter => {
            let item = app.settings.as_ref().and_then(Settings::item);
            let toggle = item.is_some_and(|item| item.is_toggle());
            if item == Some(Item::XHostPairedHosts) {
                app.settings = None;
                crate::host_panel::open(app);
            } else if toggle {
                cycle(app, writer, 1)
            } else if item == Some(Item::Theme) {
                if theme_locked(app) {
                    return;
                }
                // Right/Left cycles preview a theme; `Enter` commits the preview.
                let preview = app.settings.as_ref().and_then(|s| s.preview_theme.clone());
                if let Some(value) = preview {
                    apply_value(app, writer, value);
                } else {
                    open_sub(app);
                }
            } else {
                open_sub(app)
            }
        }
        KeyCode::Tab => {
            if let Some(s) = app.settings.as_mut() {
                switch_tab(s, |tab| tab + 1);
            }
        }
        KeyCode::BackTab => {
            if let Some(s) = app.settings.as_mut() {
                switch_tab(s, |tab| tab + TAB_COUNT - 1);
            }
        }
        KeyCode::Char(c @ '1'..='9') => {
            if let Some(s) = app.settings.as_mut() {
                let tab = (c as usize).saturating_sub('1' as usize);
                switch_tab(s, |_| tab);
            }
        }
        KeyCode::Char('e') => {
            let item = app.settings.as_ref().and_then(Settings::item);
            if matches!(item, Some(Item::PlaybookEnabled(_))) {
                open_sub(app);
            }
        }
        KeyCode::Right | KeyCode::Char('l') => cycle(app, writer, 1),
        KeyCode::Left | KeyCode::Char('h') => cycle(app, writer, -1),
        KeyCode::Char('s') | KeyCode::Char('S') => {
            if let Some(s) = app.settings.as_mut() {
                s.toggle_scope();
                app.status = match &s.scope {
                    Scope::Global => tr!("已切換至全域設定 (config.toml)"),
                    Scope::Project(_) => tr!("已切換至專案設定 (.ertangle/config.toml)"),
                };
            }
        }
        KeyCode::Backspace | KeyCode::Delete => clear_project_override(app),
        _ => {}
    }
}

/// Mouse handling while the panel is open: events never reach the widgets below, and every
/// action goes through [`handle_key`] so that a click behaves like its key.
pub(crate) fn handle_mouse(app: &mut App, writer: &mut HostRouter, mouse: MouseEvent) {
    let pos = ratatui::layout::Position::new(mouse.column, mouse.row);
    let code = match mouse.kind {
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            if app.settings_area.contains(pos) || app.settings_sub_area.contains(pos) =>
        {
            if mouse.kind == MouseEventKind::ScrollUp {
                KeyCode::Up
            } else {
                KeyCode::Down
            }
        }
        MouseEventKind::Down(MouseButton::Left) => match click_key(app, pos) {
            Some(code) => code,
            None => return,
        },
        _ => return,
    };
    handle_key(app, Some(writer), KeyEvent::new(code, KeyModifiers::NONE));
}

/// Move the cursor to what was clicked and return the key that completes the click, if any.
fn click_key(app: &mut App, pos: ratatui::layout::Position) -> Option<KeyCode> {
    let hit = |areas: &[(ratatui::layout::Rect, usize)]| {
        areas.iter().find(|(r, _)| r.contains(pos)).map(|&(_, i)| i)
    };
    if app.settings.as_ref()?.sub.is_some() {
        // Not drawn yet (two clicks in one batch of events): there is nothing to aim at.
        if app.settings_sub_area.is_empty() {
            return None;
        }
        if !app.settings_sub_area.contains(pos) {
            return Some(KeyCode::Esc);
        }
        let entry = hit(&app.settings_sub_row_areas)?;
        app.settings.as_mut()?.sub.as_mut()?.cursor = entry;
        return Some(KeyCode::Enter);
    }
    if !app.settings_area.is_empty() && !app.settings_area.contains(pos) {
        return Some(KeyCode::Esc);
    }
    if let Some(tab) = hit(&app.settings_tab_areas) {
        let digit = u32::try_from(tab + 1).ok()?;
        return char::from_digit(digit, 10).map(KeyCode::Char);
    }
    let row = hit(&app.settings_row_areas)?;
    if app.settings.as_ref()?.cursor == row {
        return Some(KeyCode::Enter);
    }
    // Leaving a row abandons its theme preview, as moving with the arrows does.
    revert_theme_preview(app);
    app.settings.as_mut()?.cursor = row;
    None
}

fn clear_project_override(app: &mut App) {
    let Some(s) = app.settings.as_mut() else {
        return;
    };
    if !matches!(s.scope, Scope::Project(_)) {
        return;
    }
    let Some(item) = s.item() else {
        return;
    };
    if !item.is_project_overridable() {
        app.status = tr!("此設定僅限全域 config.toml (請按 s 切換回全域)");
        return;
    }
    let Some((tbl, key)) = item.table_and_key_in(s) else {
        return;
    };
    let tbl_refs: Vec<&str> = tbl.iter().map(String::as_str).collect();
    let path = s.target_path();
    let cleared = match item {
        Item::Role(role, RoleField::Agent) => Config::set_role_agent(&path, role.id(), None),
        // One row stands for both keys.
        Item::PlaybookEnabled(_) => Config::set_toml(&path, &tbl_refs, key, None)
            .and_then(|()| Config::set_toml(&path, &tbl_refs, "description", None)),
        _ => Config::set_toml(&path, &tbl_refs, key, None),
    };
    app.status = match cleared {
        Ok(()) => {
            s.reload_configs();
            if item == Item::AutoCompactColdHintMinTokens {
                app.cold_hint_min_tokens = s.cold_hint_min_tokens();
                app.cold_hint_by_project.clear();
            }
            if item == Item::TuiPromptTimes {
                app.prompt_times = s.project_cfg().tui.prompt_times.unwrap_or(true);
            }
            tr!("已清除專案覆寫，改為繼承全域設定")
        }
        Err(e) => tr!("清除專案覆寫失敗：{e}", e = e),
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use ertangle_protocol::MergeStrategy;

    fn settings_with(merge_strategy: Option<MergeStrategy>) -> Settings {
        let mut cfg = Config::default();
        cfg.git.merge_strategy = merge_strategy;
        Settings {
            sub: None,
            live: Default::default(),
            requested: Default::default(),
            cursor: 0,
            agent: "claude".into(),
            scope: Scope::Global,
            project_root: std::path::PathBuf::from("/tmp"),
            applied_local_cfg: Config::default(),
            project_trusted: false,
            local_cfg: Config::default(),
            cfg,
            saved_theme: crate::theme::Theme::default(),
            saved_theme_name: crate::theme::DEFAULT_THEME_NAME.to_string(),
            preview_theme: None,
            global_path: config_path(),
            xhost: None,
            autostart: false,
            policy: Ok(PolicyEngine::default()),
            local_policy: Ok(PolicyEngine::empty()),
        }
    }

    #[test]
    fn merge_strategy_setting_offers_all_strategies() {
        let s = settings_with(Some(MergeStrategy::Squash));
        assert!(ITEMS.contains(&Item::MergeStrategy));
        assert_eq!(Item::MergeStrategy.current(&s), "squash");
        let values: Vec<_> = Item::MergeStrategy
            .choices(&s)
            .into_iter()
            .map(|(v, _)| v)
            .collect();
        assert_eq!(values, ["", "merge", "squash", "rebase"]);
    }

    #[test]
    fn merge_strategy_setting_defaults_to_unset() {
        let s = settings_with(None);
        assert_eq!(Item::MergeStrategy.current(&s), "");
        assert!(Item::MergeStrategy
            .choices(&s)
            .first()
            .is_some_and(|(v, _)| v.is_empty()));
    }

    #[test]
    fn listen_settings_are_global_only_and_backed_by_listen_config() {
        let mut s = settings_with(None);
        for item in [Item::ListenAddr, Item::ListenAllowPublic] {
            assert!(ITEMS.contains(&item));
            assert!(!item.is_project_overridable());
        }
        assert!(Item::ListenAllowPublic.is_toggle());
        assert_eq!(Item::ListenAddr.current(&s), "");
        assert_eq!(Item::ListenAllowPublic.current(&s), "off");
        s.cfg = Config::parse("[listen]\naddr = \"127.0.0.1:7420\"\nallow_public = true\n")
            .unwrap_or_default();
        assert_eq!(Item::ListenAddr.current(&s), "127.0.0.1:7420");
        assert_eq!(Item::ListenAllowPublic.current(&s), "on");
    }

    #[test]
    fn apply_listen_addr_writes_config_and_warns_on_public_addresses() {
        let dir = ertangle_test_support::temp_dir("settings-listen");
        let path = dir.join("config.toml");
        let mut s = settings_with(None);
        let msg = apply_listen_addr(&mut s, &path, "127.0.0.1:7420");
        assert!(msg.contains("daemon"), "{msg}");
        let c = Config::load_file(&path);
        assert!(c.listen.is_enabled());
        assert_eq!(c.listen.resolved_addr(), "127.0.0.1:7420");
        // A public address without allow_public gets an explicit warning.
        let msg = apply_listen_addr(&mut s, &path, "0.0.0.0:7420");
        assert!(
            msg.contains("允許公開位址") || msg.contains("public"),
            "{msg}"
        );
        // Disabling keeps the address but turns the listener off.
        apply_listen_addr(&mut s, &path, "");
        assert!(!Config::load_file(&path).listen.is_enabled());
    }

    #[test]
    fn listen_public_address_detection() {
        assert!(!listen_needs_allow_public("127.0.0.1:7420"));
        assert!(!listen_needs_allow_public("localhost:7420"));
        assert!(!listen_needs_allow_public("tailscale"));
        assert!(!listen_needs_allow_public("100.111.26.104:7420"));
        assert!(listen_needs_allow_public("0.0.0.0:7420"));
        assert!(listen_needs_allow_public("192.168.1.5:7420"));
        assert!(listen_needs_allow_public("example.com:7420"));
    }

    #[test]
    fn keep_awake_setting_is_a_toggle_backed_by_power_config() {
        let mut s = settings_with(None);
        assert!(ITEMS.contains(&Item::KeepAwake));
        assert!(Item::KeepAwake.is_toggle());
        assert_eq!(Item::KeepAwake.current(&s), "off");
        let values: Vec<_> = Item::KeepAwake
            .choices(&s)
            .into_iter()
            .map(|(v, _)| v)
            .collect();
        assert_eq!(values, ["on", "off"]);

        s.cfg = Config::parse("[power]\nkeep_awake = true\n").unwrap_or_default();
        assert_eq!(Item::KeepAwake.current(&s), "on");
    }

    #[test]
    fn autostart_setting_is_refused_away_from_this_machine() {
        assert!(Item::Autostart.is_toggle());
        assert!(!Item::Autostart.is_project_overridable());
        let mut s = settings_with(None);
        s.cursor = ITEMS
            .iter()
            .position(|i| *i == Item::Autostart)
            .unwrap_or_default();
        let mut app = App::new();
        app.settings = Some(s);
        app.remote_addr = Some("box:7000".into());
        apply_value(&mut app, None, "on".into());
        assert!(
            app.status.contains("ertangle autostart on"),
            "{}",
            app.status
        );
        assert_eq!(app.autostart.poll(), None);

        app.status.clear();
        app.remote_addr = None;
        app.active_host = "box".into();
        apply_value(&mut app, None, "on".into());
        assert!(
            app.status.contains("ertangle autostart on"),
            "{}",
            app.status
        );
        assert_eq!(app.autostart.poll(), None);
    }

    #[test]
    fn auto_resume_follows_autostart() {
        let at = ITEMS.iter().position(|i| *i == Item::Autostart).unwrap();
        assert_eq!(ITEMS.get(at + 1), Some(&Item::AutoResume));
        assert_eq!(ITEMS.get(at + 2), Some(&Item::ResumeAfterQuota));
        assert_eq!(Item::ResumeAfterQuota.tab(), Item::Autostart.tab());
        assert!(!Item::ResumeAfterQuota.is_project_overridable());
        assert_eq!(Item::AutoResume.tab(), Item::Autostart.tab());
        assert!(!Item::AutoResume.is_project_overridable());
    }

    #[test]
    fn update_check_setting_is_a_global_toggle_on_by_default() {
        let mut s = settings_with(None);
        assert!(ITEMS.contains(&Item::UpdateCheck));
        assert!(Item::UpdateCheck.is_toggle());
        assert!(!Item::UpdateCheck.is_project_overridable());
        assert_eq!(Item::UpdateCheck.current(&s), "on");
        s.cfg = Config::parse("[update]\ncheck = false\n").unwrap_or_default();
        assert_eq!(Item::UpdateCheck.current(&s), "off");
    }

    #[test]
    fn review_settings_show_defaults_and_offer_choices() {
        let s = settings_with(None);
        let values =
            |item: Item| -> Vec<String> { item.choices(&s).into_iter().map(|(v, _)| v).collect() };
        assert_eq!(Item::ReviewMode.current(&s), "off");
        assert_eq!(
            values(Item::ReviewMode),
            ["off", "on_review", "on_task_done", "on_turn_with_diff"]
        );
        assert_eq!(Item::ReviewMaxRounds.current(&s), "2");
        assert_eq!(values(Item::ReviewMaxRounds), ["1", "2", "3", "4", "5"]);
        for item in [Item::ReviewSpawnIfMissing, Item::ReviewGateMerge] {
            assert!(item.is_toggle());
            assert_eq!(item.current(&s), "on");
        }
    }

    #[test]
    fn review_settings_reflect_config_and_project_overrides() {
        let mut s = settings_with(None);
        let toml = "[review]\nmode = \"on_task_done\"\nspawn_if_missing = false\ngate_merge = false\nmax_rounds = 9\n";
        s.cfg = Config::parse(toml).unwrap_or_default();
        assert_eq!(Item::ReviewMode.current(&s), "on_task_done");
        assert_eq!(Item::ReviewSpawnIfMissing.current(&s), "off");
        assert_eq!(Item::ReviewGateMerge.current(&s), "off");
        assert_eq!(Item::ReviewMaxRounds.current(&s), "5");
        for item in [
            Item::ReviewMode,
            Item::ReviewSpawnIfMissing,
            Item::ReviewGateMerge,
            Item::ReviewMaxRounds,
        ] {
            assert!(ITEMS.contains(&item));
            assert_eq!(item.tab(), 3);
            assert!(item.is_project_overridable());
            assert!(!item.is_project_overridden(&s));
        }
        s.local_cfg = Config::parse(toml).unwrap_or_default();
        s.reload_trust();
        assert!(Item::ReviewMaxRounds.is_project_overridden(&s));
        assert!(Item::ReviewMode.is_project_overridden(&s));
        // An untrusted project cannot lift the approval, so the global value applies.
        assert!(!Item::ReviewGateMerge.is_project_overridden(&s));
    }

    #[test]
    fn project_scope_tracks_overridable_and_overridden_items() {
        let mut s = settings_with(None);
        assert!(Item::WorkerOrder1.is_project_overridable());
        assert!(Item::SharedCargoTarget.is_project_overridable());
        assert!(Item::AutoCompact.is_project_overridable());
        assert!(!Item::SpawnWorktree.is_project_overridable());
        assert!(!Item::KeepAwake.is_project_overridable());
        assert!(!Item::SandboxMode.is_project_overridable());
        assert!(!Item::SandboxNetwork.is_project_overridable());
        assert!(!Item::WebCompanion.is_project_overridable());
        assert!(!Item::SpawnConfirm.is_project_overridable());

        assert!(!Item::WorkerOrder1.is_project_overridden(&s));
        s.local_cfg = Config::parse("[defaults]\nworker_order = [\"codex\"]\n").unwrap_or_default();
        s.reload_trust();
        assert!(Item::WorkerOrder1.is_project_overridden(&s));
    }

    #[test]
    fn sandbox_settings_are_global_only_and_reflect_sandbox_config() {
        let mut s = settings_with(None);
        assert!(ITEMS.contains(&Item::SandboxMode));
        assert!(ITEMS.contains(&Item::SandboxNetwork));
        assert!(!Item::SandboxMode.is_toggle());
        assert!(Item::SandboxNetwork.is_toggle());
        assert_eq!(Item::SandboxMode.current(&s), "off");
        assert_eq!(Item::SandboxNetwork.current(&s), "on");
        let mode_values: Vec<_> = Item::SandboxMode
            .choices(&s)
            .into_iter()
            .map(|(v, _)| v)
            .collect();
        assert_eq!(mode_values, ["off", "workspace_write", "read_only"]);

        s.cfg = Config::parse("[sandbox]\nmode = \"read_only\"\nallow_network = false\n")
            .unwrap_or_default();
        assert_eq!(Item::SandboxMode.current(&s), "read_only");
        assert_eq!(Item::SandboxNetwork.current(&s), "off");
    }

    #[test]
    fn reviewer_agent_and_model_metadata_choices_and_overrides() {
        let mut s = settings_with(None);
        let max_rounds_idx = ITEMS.iter().position(|i| *i == Item::ReviewMaxRounds);
        let agent_idx = ITEMS
            .iter()
            .position(|i| *i == Item::Role(RoleSlot::Reviewer, RoleField::Agent));
        let model_idx = ITEMS
            .iter()
            .position(|i| *i == Item::Role(RoleSlot::Reviewer, RoleField::Model));
        assert!(max_rounds_idx.is_some());
        assert_eq!(agent_idx, max_rounds_idx.map(|i| i + 1));
        assert_eq!(model_idx, max_rounds_idx.map(|i| i + 2));

        for item in [
            Item::Role(RoleSlot::Reviewer, RoleField::Agent),
            Item::Role(RoleSlot::Reviewer, RoleField::Model),
        ] {
            assert_eq!(item.tab(), 3);
            assert!(!item.is_toggle());
            assert!(item.is_project_overridable());
            assert!(!item.is_project_overridden(&s));
            assert_eq!(item.current(&s), "");
        }
        assert_eq!(s.role_agent(RoleSlot::Reviewer), None);
        assert_eq!(
            Item::Role(RoleSlot::Reviewer, RoleField::Model).label(&s),
            "Reviewer model"
        );
        let unset_model_choices = Item::Role(RoleSlot::Reviewer, RoleField::Model).choices(&s);
        assert_eq!(unset_model_choices.len(), 1);
        assert_eq!(
            unset_model_choices.first().map(|(v, _)| v.as_str()),
            Some("")
        );

        let toml = "[roles.reviewer]\nagent = \"claude\"\nmodel = \"sonnet\"\n";
        s.cfg = Config::parse(toml).unwrap_or_default();
        assert_eq!(s.role_agent(RoleSlot::Reviewer).as_deref(), Some("claude"));
        assert_eq!(
            Item::Role(RoleSlot::Reviewer, RoleField::Agent).current(&s),
            "claude"
        );
        assert_eq!(
            Item::Role(RoleSlot::Reviewer, RoleField::Model).current(&s),
            "sonnet"
        );
        assert_eq!(
            Item::Role(RoleSlot::Reviewer, RoleField::Model).label(&s),
            "Reviewer model (claude)"
        );
        let claude_choices = Item::Role(RoleSlot::Reviewer, RoleField::Model).choices(&s);
        assert!(claude_choices.len() > 1);
        assert!(claude_choices.iter().any(|(v, _)| v == "sonnet"));

        s.local_cfg = Config::parse(toml).unwrap_or_default();
        s.reload_trust();
        assert!(Item::Role(RoleSlot::Reviewer, RoleField::Agent).is_project_overridden(&s));
        assert!(Item::Role(RoleSlot::Reviewer, RoleField::Model).is_project_overridden(&s));
    }

    #[test]
    fn reviewer_agent_and_model_apply_value_writes_and_clears_config() {
        let dir = ertangle_test_support::temp_dir("ertangle-reviewer-settings");
        let mut app = App::new();
        let mut s = settings_with(None);
        s.scope = Scope::Project(dir.clone());
        s.project_root = dir.clone();
        app.settings = Some(s);

        let item_idx = |target: Item| ITEMS.iter().position(|i| *i == target).unwrap_or(0);

        // Selecting a ReviewerModel before ReviewerAgent is set does not write config.
        if let Some(s) = app.settings.as_mut() {
            s.cursor = item_idx(Item::Role(RoleSlot::Reviewer, RoleField::Model));
        }
        apply_value(&mut app, None, "sonnet".into());
        assert!(app.status.contains("Reviewer agent"));
        let proj_path = project_config_path(&dir);
        assert!(!proj_path.exists());

        // Setting ReviewerAgent writes [roles.reviewer] agent.
        if let Some(s) = app.settings.as_mut() {
            s.cursor = item_idx(Item::Role(RoleSlot::Reviewer, RoleField::Agent));
        }
        apply_value(&mut app, None, "claude".into());
        let loaded = Config::load_file(&proj_path);
        assert_eq!(
            loaded
                .roles
                .get("reviewer")
                .and_then(|r| r.agent.as_deref()),
            Some("claude")
        );

        // Setting ReviewerModel when ReviewerAgent is set writes [roles.reviewer] model.
        if let Some(s) = app.settings.as_mut() {
            s.cursor = item_idx(Item::Role(RoleSlot::Reviewer, RoleField::Model));
        }
        apply_value(&mut app, None, "sonnet".into());
        let loaded = Config::load_file(&proj_path);
        assert_eq!(
            loaded
                .roles
                .get("reviewer")
                .and_then(|r| r.model.as_deref()),
            Some("sonnet")
        );

        // Changing ReviewerAgent clears stale [roles.reviewer] model.
        if let Some(s) = app.settings.as_mut() {
            s.cursor = item_idx(Item::Role(RoleSlot::Reviewer, RoleField::Agent));
        }
        apply_value(&mut app, None, "codex".into());
        let loaded = Config::load_file(&proj_path);
        assert_eq!(
            loaded
                .roles
                .get("reviewer")
                .and_then(|r| r.agent.as_deref()),
            Some("codex")
        );
        assert_eq!(
            loaded
                .roles
                .get("reviewer")
                .and_then(|r| r.model.as_deref()),
            None
        );

        // Clearing ReviewerAgent removes [roles.reviewer] agent.
        apply_value(&mut app, None, String::new());
        let loaded = Config::load_file(&proj_path);
        assert_eq!(
            loaded
                .roles
                .get("reviewer")
                .and_then(|r| r.agent.as_deref()),
            None
        );

        // Also verify Global scope target_path writes/clears [roles.reviewer] agent
        // without mutating process-wide environment variables.
        let global_path = dir.join("global").join("config.toml");
        if let Some(s) = app.settings.as_mut() {
            s.scope = Scope::Global;
            s.global_path = global_path.clone();
            s.reload_configs();
            s.cursor = item_idx(Item::Role(RoleSlot::Reviewer, RoleField::Agent));
        }
        apply_value(&mut app, None, "claude".into());
        let loaded_global = Config::load_file(&global_path);
        assert_eq!(
            loaded_global
                .roles
                .get("reviewer")
                .and_then(|r| r.agent.as_deref()),
            Some("claude")
        );
        apply_value(&mut app, None, String::new());
        let loaded_global = Config::load_file(&global_path);
        assert_eq!(
            loaded_global
                .roles
                .get("reviewer")
                .and_then(|r| r.agent.as_deref()),
            None
        );
    }

    #[test]
    fn review_prefer_different_agent_toggle_and_override() {
        let mut s = settings_with(None);
        let model_idx = ITEMS
            .iter()
            .position(|i| *i == Item::Role(RoleSlot::Reviewer, RoleField::Model));
        let pref_idx = ITEMS
            .iter()
            .position(|i| *i == Item::ReviewPreferDifferentAgent);
        assert_eq!(pref_idx, model_idx.map(|i| i + 1));

        assert_eq!(Item::ReviewPreferDifferentAgent.tab(), 3);
        assert!(Item::ReviewPreferDifferentAgent.is_toggle());
        assert!(Item::ReviewPreferDifferentAgent.is_project_overridable());
        assert!(!Item::ReviewPreferDifferentAgent.is_project_overridden(&s));
        assert_eq!(Item::ReviewPreferDifferentAgent.current(&s), "on");

        let dir = ertangle_test_support::temp_dir("ertangle-prefer-diff-settings");
        let mut app = App::new();
        s.scope = Scope::Project(dir.clone());
        s.project_root = dir.clone();
        s.cursor = pref_idx.unwrap_or(0);
        app.settings = Some(s);

        apply_value(&mut app, None, "off".into());
        let proj_path = project_config_path(&dir);
        let loaded = Config::load_file(&proj_path);
        assert!(!loaded.review.prefer_different_agent());
        assert_eq!(loaded.review.prefer_different_agent, Some(false));

        if let Some(s) = app.settings.as_mut() {
            s.local_cfg = loaded.clone();
            s.cfg = loaded;
            assert!(Item::ReviewPreferDifferentAgent.is_project_overridden(s));
            assert_eq!(Item::ReviewPreferDifferentAgent.current(s), "off");
        }
    }

    #[test]
    fn auto_compact_max_tokens_supports_higher_presets_and_custom_numeric_input() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let dir = ertangle_test_support::temp_dir("ertangle-max-tokens-custom");
        let mut s = settings_with(None);
        s.scope = Scope::Project(dir.clone());
        s.project_root = dir.clone();
        s.cursor = ITEMS
            .iter()
            .position(|i| *i == Item::AutoCompactMaxTokens)
            .unwrap_or(0);

        let choices = Item::AutoCompactMaxTokens.choices(&s);
        assert!(choices.iter().any(|(v, _)| v == "400000"));
        assert!(choices.iter().any(|(v, _)| v == "500000"));

        let mut app = App::new();
        app.settings = Some(s);

        // Open picker and type a custom number ("250,000") + Enter.
        open_sub(&mut app);
        for ch in "250,000".chars() {
            handle_sub_key(
                &mut app,
                None,
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            );
        }
        let visible = app
            .settings
            .as_ref()
            .map(Settings::sub_visible)
            .unwrap_or_default();
        assert_eq!(visible.first().map(|(v, _)| v.as_str()), Some("250000"));

        handle_sub_key(
            &mut app,
            None,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        let proj_path = project_config_path(&dir);
        let loaded = Config::load_file(&proj_path);
        assert_eq!(loaded.auto_compact.max_tokens, Some(250_000));
        assert_eq!(loaded.auto_compact.max_tokens(), Some(250_000));

        // Negative values are rejected without overwriting config.
        apply_value(&mut app, None, "-100".into());
        let loaded_after = Config::load_file(&proj_path);
        assert_eq!(loaded_after.auto_compact.max_tokens, Some(250_000));
    }

    /// Explanations belong in the description, not in labels and options.
    #[test]
    fn labels_and_options_stay_short() {
        use unicode_width::UnicodeWidthStr;
        let s = settings_with(None);
        for item in ITEMS {
            let label = item.label(&s);
            assert!(label.width() <= 32, "{label}");
            // Model and theme names are not ours to shorten.
            if matches!(
                item,
                Item::Model | Item::Role(RoleSlot::Reviewer, RoleField::Model) | Item::Theme
            ) {
                continue;
            }
            for (_, option) in item.choices(&s) {
                assert!(option.width() <= 28, "{label}: {option}");
                assert!(!option.contains(['：', '，', '；']), "{label}: {option}");
            }
        }
    }

    #[test]
    fn rules_are_listed_with_their_origin_and_errors() {
        let mut s = settings_with(None);
        assert_eq!(Item::PolicyDeny.display(&s), "未設定");
        assert_eq!(Item::RiskSshKey.display(&s), "先詢問");
        assert_eq!(Item::PolicyAllow.display(&s), "Read 等 6 項");

        s.policy = PolicyEngine::parse_toml("deny = [\"npm publish\"]");
        s.local_policy = PolicyEngine::parse_toml("deny = [\"curl\"]");
        assert_eq!(Item::PolicyDeny.display(&s), "npm publish 等 2 項");
        let listed: Vec<String> = Item::PolicyDeny
            .rules(&s)
            .into_iter()
            .map(|r| r.1)
            .collect();
        assert_eq!(listed, ["npm publish", "curl (專案)"]);

        s.policy = Err("line 3\n | quoted".into());
        assert_eq!(Item::PolicyAllow.display(&s), "無法讀取");
        assert_eq!(Item::RiskSshKey.display(&s), "無法讀取");
        assert!(Item::RiskSshKey.choices(&s).is_empty());
        let why = Item::PolicyAllow.description(&s);
        assert!(why.ends_with("line 3"), "{why}");
        for item in [Item::RiskDelete, Item::PolicyDeny, Item::PolicyAllow] {
            assert!(!item.is_project_overridable());
            assert_eq!(item.tab(), 7);
        }
    }

    #[test]
    fn rules_are_edited_in_the_global_policy_file() {
        let dir = ertangle_test_support::temp_dir("ertangle-policy-edit");
        let mut s = settings_with(None);
        s.global_path = dir.join("config.toml");
        s.project_root = dir.join("project");
        let path = dir.join("policy.toml");
        s.reload_policy();

        edit_policy(&mut s, &PolicyEdit::Risk(RiskKind::ForcePush, "deny"));
        assert_eq!(Item::RiskForcePush.display(&s), "拒絕");
        assert_eq!(Item::RiskSshKey.display(&s), "先詢問");

        // The default allow list is kept when a rule is added to it.
        edit_policy(&mut s, &PolicyEdit::Add(Item::PolicyAllow, "cargo test"));
        edit_policy(&mut s, &PolicyEdit::Add(Item::PolicyDeny, "curl"));
        edit_policy(&mut s, &PolicyEdit::Add(Item::PolicyDeny, "curl"));
        let saved = ertangle_daemon::load_policy(&dir).unwrap();
        assert!(saved.allow.contains(&"git status".to_string()));
        assert!(saved.allow.contains(&"cargo test".to_string()));
        assert_eq!(saved.deny, ["curl"]);
        assert_eq!(saved.risks.force_push, Some(RiskAction::Deny));

        edit_policy(&mut s, &PolicyEdit::Remove(Item::PolicyDeny, "curl"));
        assert_eq!(Item::PolicyDeny.display(&s), "未設定");
        let status = edit_policy(&mut s, &PolicyEdit::Remove(Item::PolicyDeny, "other"));
        assert!(status.contains("專案"), "{status}");

        // A broken file is left alone.
        std::fs::write(&path, "deny = [").unwrap();
        edit_policy(&mut s, &PolicyEdit::Add(Item::PolicyDeny, "curl"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "deny = [");
    }

    fn xhost_settings() -> Settings {
        let mut s = settings_with(None);
        s.xhost = Some(XHostStatus {
            web_devices: vec!["iPhone".into()],
            ..Default::default()
        });
        s
    }

    /// A tab that outgrows this should be split instead of scrolled.
    #[test]
    fn tabs_stay_short_contiguous_and_start_with_a_section() {
        for tab in 0..TAB_COUNT {
            let rows = tab_indices(&ITEMS, tab);
            assert!((1..=20).contains(&rows.len()), "{tab}: {}", rows.len());
            assert!(rows.windows(2).all(|w| w[1] == w[0] + 1), "{tab}");
            assert!(ITEMS[rows[0]].section().is_some(), "{tab}");
        }
    }

    #[test]
    fn number_keys_reach_every_tab() {
        let dir = ertangle_test_support::temp_dir("ertangle-settings-tabs");
        let (mut app, _) = app_with_settings(&dir, Item::DefaultAgent);
        for (tab, c) in ('1'..='9').enumerate() {
            press(&mut app, KeyCode::Char(c));
            let s = app.settings.as_ref().unwrap();
            assert_eq!(s.item().unwrap().tab(), tab);
        }
    }

    #[test]
    fn cross_host_header_reflects_daemon_status() {
        let s = xhost_settings();
        assert_eq!(Item::XHostPairedHosts.current(&s), "1 台");
        assert!(Item::XHostPairedHosts.choices(&s).is_empty());
        assert_eq!(Item::XHostPairedHosts.tab(), 6);
        assert!(!Item::XHostPairedHosts.is_project_overridable());
    }

    #[test]
    fn cross_host_header_is_inert_before_status_arrives() {
        let s = settings_with(None);
        assert!(Item::XHostPairedHosts.choices(&s).is_empty());
    }

    #[test]
    fn review_suggest_settings_edit_and_project_override() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let dir = ertangle_test_support::temp_dir("ertangle-review-suggest-tui");
        let mut s = settings_with(None);
        s.scope = Scope::Project(dir.clone());
        s.project_root = dir.clone();

        let type_and_enter = |app: &mut App, text: &str| {
            open_sub(app);
            for ch in text.chars() {
                handle_sub_key(
                    app,
                    None,
                    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                );
            }
            handle_sub_key(app, None, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        };

        // 1. ReviewSuggestMinLines: "50" must not pick "500", "0" must not pick "100", "100" picks "100".
        let min_idx = ITEMS
            .iter()
            .position(|i| *i == Item::ReviewSuggestMinLines)
            .unwrap();
        s.cursor = min_idx;
        let mut app = App::new();
        app.settings = Some(s);
        let proj_path = project_config_path(&dir);

        for (input, expected) in [("50", 50), ("0", 0), ("100", 100)] {
            type_and_enter(&mut app, input);
            let loaded = Config::load_file(&proj_path);
            assert_eq!(
                loaded.review.suggest.min_lines,
                Some(expected),
                "input={input}"
            );
            assert!(
                Item::ReviewSuggestMinLines.is_project_overridden(app.settings.as_ref().unwrap())
            );
        }

        // 2. ReviewSuggestPaths: set a two-glob list, then shorten it to "crates/a/**".
        let paths_idx = ITEMS
            .iter()
            .position(|i| *i == Item::ReviewSuggestPaths)
            .unwrap();
        app.settings.as_mut().unwrap().cursor = paths_idx;

        type_and_enter(&mut app, "crates/a/**, docs/**");
        let loaded_two = Config::load_file(&proj_path);
        assert_eq!(
            loaded_two.review.suggest.paths,
            Some(vec!["crates/a/**".to_string(), "docs/**".to_string()])
        );
        assert!(Item::ReviewSuggestPaths.is_project_overridden(app.settings.as_ref().unwrap()));

        type_and_enter(&mut app, "crates/a/**");
        let loaded_one = Config::load_file(&proj_path);
        assert_eq!(
            loaded_one.review.suggest.paths,
            Some(vec!["crates/a/**".to_string()])
        );
    }

    #[test]
    fn cold_hint_setting_applies_at_once_and_when_cleared() {
        let dir = ertangle_test_support::temp_dir("ertangle-cold-hint-tui");
        let mut s = settings_with(None);
        s.scope = Scope::Project(dir.clone());
        s.project_root = dir.clone();
        s.global_path = dir.join("global.toml");
        s.cursor = ITEMS
            .iter()
            .position(|i| *i == Item::AutoCompactColdHintMinTokens)
            .unwrap();
        let mut app = App::new();
        app.settings = Some(s);
        app.cold_hint_by_project.insert("/stale".into(), 1);

        apply_value(&mut app, None, "80,000".into());
        assert_eq!(app.cold_hint_min_tokens, 80_000);
        assert!(app.cold_hint_by_project.is_empty());

        clear_project_override(&mut app);
        assert_eq!(app.cold_hint_min_tokens, 150_000);
    }

    #[test]
    fn limit_settings_show_the_effective_defaults() {
        let s = settings_with(None);
        for (item, shown) in [
            (Item::LimitWorkerTokens, "預設 (30M)"),
            (Item::LimitSessionUsd, "預設 (不限制)"),
            (Item::LimitTreeUsd, "預設 (不限制)"),
            (Item::LimitWarnPercent, "預設 (80%)"),
            (Item::LimitMaxChildren, "預設 (3)"),
        ] {
            assert_eq!(item.display(&s), shown, "{item:?}");
            assert_eq!(item.tab(), 5);
            assert!(!item.is_project_overridable());
        }
        // `[limits] session_tokens` applies to workers as well.
        let mut s = settings_with(None);
        s.cfg.limits.session_tokens = Some(5_000_000);
        assert_eq!(Item::LimitWorkerTokens.display(&s), "預設 (5M)");
    }

    #[test]
    fn limit_settings_write_typed_values_and_reject_bad_ones() {
        let dir = ertangle_test_support::temp_dir("ertangle-limit-settings");
        let path = dir.join("config.toml");
        let mut s = settings_with(None);
        s.global_path = path.clone();
        s.project_root = dir;
        for (item, typed, shown) in [
            (Item::LimitWorkerTokens, "25M", "25M"),
            (Item::LimitSessionUsd, "$7.5", "$7.50"),
            (Item::LimitTreeUsd, "40", "$40"),
            (Item::LimitWarnPercent, "75%", "75%"),
            (Item::LimitMaxChildren, "4", "4"),
        ] {
            apply_limit(&mut s, &path, item, typed);
            assert_eq!(item.display(&s), shown, "{item:?}");
        }
        let cfg = Config::load_file(&path);
        assert_eq!(cfg.resolve_session_tokens(&Role::Worker), Some(25_000_000));
        assert_eq!(cfg.limits.session_usd, Some(7.5));
        assert_eq!(cfg.limits.tree_usd, Some(40.0));
        assert_eq!(cfg.limits.warn_percent, Some(75.0));
        assert_eq!(cfg.limits.max_children, Some(4));

        for (item, typed) in [
            (Item::LimitWorkerTokens, "many"),
            (Item::LimitSessionUsd, "-1"),
            (Item::LimitTreeUsd, "0"),
            (Item::LimitWarnPercent, "120"),
            (Item::LimitMaxChildren, "0"),
        ] {
            let status = apply_limit(&mut s, &path, item, typed);
            assert!(status.contains("無效的數字"), "{item:?}: {status}");
        }
        assert_eq!(Config::load_file(&path).limits, cfg.limits);

        // `0` turns the token limit off, empty goes back to the default.
        apply_limit(&mut s, &path, Item::LimitWorkerTokens, "0");
        assert_eq!(Item::LimitWorkerTokens.display(&s), "不限制");
        apply_limit(&mut s, &path, Item::LimitWorkerTokens, "");
        assert_eq!(Item::LimitWorkerTokens.display(&s), "預設 (30M)");
    }

    #[test]
    fn typed_limit_is_offered_as_a_custom_value() {
        let mut s = settings_with(None);
        s.cursor = ITEMS
            .iter()
            .position(|i| *i == Item::LimitWorkerTokens)
            .unwrap_or(0);
        s.sub = Some(Sub {
            filter: "25m".into(),
            ..Sub::default()
        });
        assert_eq!(
            s.sub_visible().first(),
            Some(&("25000000".to_string(), "自訂：25M".to_string()))
        );
    }

    /// Written by the program itself, so there is nothing for a user to edit.
    const EXEMPT: &[&str] = &[
        "hosts.*",
        "listen.token_file",
        "tui.last_project",
        "tui.projects",
        // Nested member tables: edited in config.toml and shown read-only.
        "playbooks.*.sessions.*",
    ];

    /// The `config.toml` keys a Settings row writes.
    fn keys_written_by(item: Item) -> Vec<String> {
        let own = |keys: &[&str]| keys.iter().map(|k| k.to_string()).collect();
        match item {
            // These rows write more than one key, or bypass `table_and_key`.
            Item::WebCompanion => own(&["web.enabled", "web.addr"]),
            Item::WebPort => own(&["web.port"]),
            Item::ListenAddr => own(&["listen.enabled", "listen.addr"]),
            Item::KeepAwake => own(&["power.keep_awake"]),
            // Named after each playbook, `playbook_rows_write_their_table` checks where.
            Item::PlaybookEnabled(_) => own(&["playbooks.*.enabled", "playbooks.*.description"]),
            _ => item
                .table_and_key("*")
                .map(|(table, key)| format!("{}.{key}", table.join(".")))
                .into_iter()
                .collect(),
        }
    }

    /// Fails when a `*Cfg` field has no Settings row: `config_keys` stops compiling until the field
    /// is named there, and this test then fails until a row writes it or it is listed above.
    #[test]
    fn every_config_key_has_a_settings_row_or_is_listed() {
        let keys = ertangle_daemon::config::config_keys();
        let written: std::collections::HashSet<String> = settings_with(None)
            .items()
            .into_iter()
            .flat_map(keys_written_by)
            .collect();
        let listed = EXEMPT;
        // A trailing `*` covers a whole table.
        let covers = |entry: &str, key: &str| match entry.strip_suffix('*') {
            Some(prefix) => key.starts_with(prefix),
            None => entry == key,
        };
        let missing: Vec<&String> = keys
            .iter()
            .filter(|k| !written.contains(*k) && !listed.iter().any(|e| covers(e, k)))
            .collect();
        assert!(missing.is_empty(), "no Settings row for {missing:?}");
        let stale: Vec<&&str> = listed
            .iter()
            .filter(|e| written.iter().any(|k| covers(e, k)) || !keys.iter().any(|k| covers(e, k)))
            .collect();
        assert!(stale.is_empty(), "remove from the lists: {stale:?}");
        let unknown: Vec<&String> = written.iter().filter(|k| !keys.contains(k)).collect();
        assert!(unknown.is_empty(), "rows write unknown keys {unknown:?}");
    }

    /// Trusts the project of `app_with_settings`, so that its config applies in full.
    pub(super) fn trust_repo(app: &mut App, dir: &std::path::Path) {
        std::fs::create_dir_all(dir.join("repo")).unwrap();
        let status = app.settings.as_mut().unwrap().set_project_trust(true);
        assert!(app.settings.as_ref().unwrap().project_trusted, "{status}");
    }

    pub(super) fn app_with_settings(
        dir: &std::path::Path,
        item: Item,
    ) -> (App, std::path::PathBuf) {
        let path = dir.join("config.toml");
        let mut app = App::new();
        let mut s = settings_with(None);
        s.global_path = path.clone();
        s.project_root = dir.join("repo");
        s.cfg = Config::load_file(&path);
        s.cursor = ITEMS.iter().position(|i| *i == item).unwrap();
        app.settings = Some(s);
        app.mode = Mode::Settings;
        (app, path)
    }

    fn playbook_row(s: &Settings, name: &str) -> usize {
        let n = s
            .cfg
            .all_playbooks()
            .keys()
            .position(|k| k == name)
            .unwrap();
        s.items()
            .iter()
            .position(|i| *i == Item::PlaybookEnabled(n))
            .unwrap()
    }

    #[test]
    fn playbook_rows_write_their_table() {
        let dir = ertangle_test_support::temp_dir("settings-playbooks");
        let (mut app, path) = app_with_settings(&dir, Item::Language);
        let s = app.settings.as_mut().unwrap();
        s.cursor = playbook_row(s, "tdd-pair");
        let members = s.cfg.all_playbooks()["tdd-pair"].sessions.clone();

        press(&mut app, KeyCode::Char(' '));
        let cfg = Config::load_file(&path);
        assert!(!cfg.playbooks().contains_key("tdd-pair"));
        assert_eq!(cfg.all_playbooks()["tdd-pair"].sessions, members);
        // Still listed, so it can be turned on again.
        press(&mut app, KeyCode::Char(' '));
        assert_eq!(
            Config::load_file(&path).playbooks()["tdd-pair"].sessions,
            members
        );

        press(&mut app, KeyCode::Char('e'));
        type_text(&mut app, "mine");
        press(&mut app, KeyCode::Enter);
        let pb = Config::load_file(&path).playbooks()["tdd-pair"].clone();
        assert_eq!((pb.description.as_str(), &pb.sessions), ("mine", &members));
        assert!(pb.is_enabled());
    }

    #[test]
    fn a_playbook_is_one_row_that_names_its_members() {
        let dir = ertangle_test_support::temp_dir("settings-playbook-members");
        let (mut app, path) = app_with_settings(&dir, Item::Language);
        let s = app.settings.as_mut().unwrap();
        let playbooks = s.cfg.all_playbooks().len();
        assert_eq!(s.items().len(), ITEMS.len() + playbooks);
        s.cursor = playbook_row(s, "tdd-pair");
        let text = s.item().unwrap().description(s);
        assert!(
            text.contains("coord (claude) + test (opencode) + impl (claude)"),
            "{text}"
        );
        // Leaving the description field changes nothing.
        press(&mut app, KeyCode::Char('e'));
        assert!(app.settings.as_ref().unwrap().sub.is_some());
        press(&mut app, KeyCode::Esc);
        assert!(app.settings.as_ref().unwrap().sub.is_none());
        assert!(!path.exists());
    }

    #[test]
    fn clearing_a_playbook_override_clears_both_keys() {
        let dir = ertangle_test_support::temp_dir("settings-playbook-clear");
        let (mut app, _) = app_with_settings(&dir, Item::Language);
        let s = app.settings.as_mut().unwrap();
        s.toggle_scope();
        s.cursor = playbook_row(s, "tdd-pair");
        let path = s.target_path();
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char('e'));
        type_text(&mut app, "mine");
        press(&mut app, KeyCode::Enter);
        let own = Config::load_file(&path).playbooks["tdd-pair"].clone();
        assert_eq!(
            (own.enabled, own.description.as_str()),
            (Some(false), "mine")
        );

        press(&mut app, KeyCode::Delete);
        let s = app.settings.as_ref().unwrap();
        assert!(!s.item().unwrap().is_project_overridden(s));
        assert!(Config::load_file(&path).playbooks()["tdd-pair"].is_enabled());
    }

    #[test]
    fn the_prompt_time_switch_takes_effect_at_once() {
        let dir = ertangle_test_support::temp_dir("settings-prompt-times");
        let (mut app, path) = app_with_settings(&dir, Item::TuiPromptTimes);
        assert!(app.prompt_times);
        apply_value(&mut app, None, "off".to_string());
        assert_eq!(Config::load_file(&path).tui.prompt_times, Some(false));
        assert!(!app.prompt_times);
    }

    #[test]
    fn clearing_the_project_prompt_time_override_applies_at_once() {
        let dir = ertangle_test_support::temp_dir("settings-prompt-times-clear");
        let mut s = settings_with(None);
        s.scope = Scope::Project(dir.clone());
        s.project_root = dir.clone();
        s.global_path = dir.join("global.toml");
        s.cursor = ITEMS
            .iter()
            .position(|i| *i == Item::TuiPromptTimes)
            .unwrap();
        let mut app = App::new();
        app.settings = Some(s);

        apply_value(&mut app, None, "off".into());
        assert!(!app.prompt_times);
        clear_project_override(&mut app);
        assert!(app.prompt_times);
    }

    #[test]
    fn the_prompt_suggestion_switch_reads_and_writes_its_key() {
        let dir = ertangle_test_support::temp_dir("settings-prompt-suggestions");
        let (mut app, path) = app_with_settings(&dir, Item::PromptSuggestions);
        app.prompt_suggestions = true;
        press(&mut app, KeyCode::Char(' '));
        let cfg = Config::load_file(&path);
        assert_eq!(cfg.sessions.prompt_suggestions, Some(false));
        assert!(!app.prompt_suggestions);
        press(&mut app, KeyCode::Char(' '));
        let cfg = Config::load_file(&path);
        assert_eq!(cfg.sessions.prompt_suggestions, Some(true));
        assert!(app.prompt_suggestions);
    }

    #[test]
    fn interface_and_host_rows_write_their_keys() {
        let dir = ertangle_test_support::temp_dir("settings-interface");
        let (mut app, path) = app_with_settings(&dir, Item::Language);
        for (item, value) in [
            (Item::TuiLayout, "tabs"),
            (Item::TuiNotifyCommand, "notify-send x"),
            (Item::TuiNotifyMinTurn, "30"),
            (Item::XHostName, "gpu"),
            (Item::ScratchMaxSessions, "0"),
            (Item::ScratchMaxMb, "512"),
            (Item::ScratchTtlHours, "6"),
            (Item::WebAcceptMasterToken, "off"),
            (Item::XHostAllowPairing, "off"),
        ] {
            app.settings.as_mut().unwrap().cursor = ITEMS.iter().position(|i| *i == item).unwrap();
            apply_value(&mut app, None, value.to_string());
        }
        let cfg = Config::load_file(&path);
        assert_eq!(cfg.tui.layout.as_deref(), Some("tabs"));
        assert_eq!(cfg.tui.notify_command.as_deref(), Some("notify-send x"));
        assert_eq!(cfg.tui.notify_min_turn_secs, Some(30));
        assert_eq!(cfg.cross_host.host_name.as_deref(), Some("gpu"));
        assert_eq!(cfg.cross_host.scratch_max_sessions, Some(0));
        assert_eq!(cfg.cross_host.scratch_max_mb, Some(512));
        assert_eq!(cfg.cross_host.scratch_ttl_hours, Some(6));
        assert_eq!(cfg.web.accept_master_token, Some(false));
        assert_eq!(cfg.cross_host.allow_unauthenticated_pairing, Some(false));

        for (item, value) in [
            (Item::TuiLayout, "four"),
            (Item::TuiNotifyMinTurn, "-1"),
            (Item::XHostName, "a b"),
            (Item::ScratchMaxMb, "lots"),
        ] {
            app.settings.as_mut().unwrap().cursor = ITEMS.iter().position(|i| *i == item).unwrap();
            apply_value(&mut app, None, value.to_string());
        }
        assert_eq!(Config::load_file(&path), cfg);
    }

    #[test]
    fn color_and_notify_lists_add_reject_and_remove() {
        let dir = ertangle_test_support::temp_dir("settings-colors");
        let (mut app, path) = app_with_settings(&dir, Item::Language);
        let s = app.settings.as_mut().unwrap();
        for bad in [
            "accent",
            "nope=red",
            "accent=nocolor",
            "project_palette=red,x",
        ] {
            edit_config_list(s, ListKey::ThemeColors, ListEdit::Add(bad));
        }
        edit_config_list(s, ListKey::Notify, ListEdit::Add("email"));
        edit_config_list(s, ListKey::HiddenProjects, ListEdit::Add("relative"));
        assert!(!path.exists());

        edit_config_list(s, ListKey::ThemeColors, ListEdit::Add("accent=#ea9a66"));
        edit_config_list(
            s,
            ListKey::ThemeColors,
            ListEdit::Add("project_palette=red, blue"),
        );
        assert_eq!(Config::load_file(&path).tui.theme_colors.len(), 2);
        edit_config_list(s, ListKey::ThemeColors, ListEdit::Remove("accent=#ea9a66"));
        edit_config_list(
            s,
            ListKey::ThemeColors,
            ListEdit::Remove("project_palette=red, blue"),
        );
        assert!(Config::load_file(&path).tui.theme_colors.is_empty());

        // Adding keeps the default bell, and removing everything turns notifications off.
        edit_config_list(s, ListKey::Notify, ListEdit::Add("osc9"));
        let notify = |path: &std::path::Path| Config::load_file(path).tui.notify;
        assert_eq!(notify(&path).unwrap(), ["bell", "osc9"]);
        edit_config_list(s, ListKey::Notify, ListEdit::Remove("bell"));
        edit_config_list(s, ListKey::Notify, ListEdit::Remove("osc9"));
        assert_eq!(notify(&path), Some(Vec::new()));
        assert_eq!(Item::List(ListKey::Notify).current(s), "(無)");
    }

    #[test]
    fn removing_a_hidden_project_shows_it_again() {
        let dir = ertangle_test_support::temp_dir("settings-hidden");
        let item = Item::List(ListKey::HiddenProjects);
        let (mut app, path) = app_with_settings(&dir, item);
        press(&mut app, KeyCode::Enter);
        type_text(&mut app, "/work/a");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.hidden_projects, ["/work/a"]);
        press(&mut app, KeyCode::Delete);
        assert!(app.hidden_projects.is_empty());
        assert!(Config::load_file(&path).tui.hidden_projects.is_empty());
    }

    #[test]
    fn global_only_interface_and_host_rows_are_locked_in_project_scope() {
        let dir = ertangle_test_support::temp_dir("settings-host-scope");
        let (mut app, path) = app_with_settings(&dir, Item::Language);
        press(&mut app, KeyCode::Char('s'));
        for item in [
            Item::TuiNotifyCommand,
            Item::WebAcceptMasterToken,
            Item::XHostName,
            Item::XHostAllowPairing,
            Item::ScratchMaxSessions,
            Item::ScratchMaxMb,
            Item::ScratchTtlHours,
            Item::List(ListKey::ThemeColors),
            Item::List(ListKey::HiddenProjects),
        ] {
            assert!(!item.is_project_overridable(), "{item:?}");
            app.settings.as_mut().unwrap().cursor = ITEMS.iter().position(|i| *i == item).unwrap();
            apply_value(&mut app, None, "off".to_string());
            assert!(app.status.contains("config.toml"), "{item:?}");
        }
        assert!(!path.exists());
        assert!(!project_config_path(&dir.join("repo")).exists());
        assert!(Item::TuiLayout.is_project_overridable());
        assert!(Item::List(ListKey::Notify).is_project_overridable());
    }

    pub(super) fn press(app: &mut App, code: KeyCode) {
        handle_key(app, None, KeyEvent::from(code));
    }

    pub(super) fn type_text(app: &mut App, text: &str) {
        text.chars().for_each(|c| press(app, KeyCode::Char(c)));
    }

    #[test]
    fn model_lists_add_and_remove_entries() {
        let dir = ertangle_test_support::temp_dir("settings-lists");
        for list in [
            ListKey::RoleBlock(RoleSlot::Worker),
            ListKey::RoleAllow(RoleSlot::Reviewer),
            ListKey::SpawnAllow,
        ] {
            let (mut app, path) = app_with_settings(&dir, Item::List(list));
            press(&mut app, KeyCode::Enter);
            type_text(&mut app, "opus");
            press(&mut app, KeyCode::Enter);
            type_text(&mut app, "fable");
            press(&mut app, KeyCode::Enter);
            let entries = |path: &std::path::Path| list.entries(&Config::load_file(path), "");
            assert_eq!(entries(&path), ["opus", "fable"], "{list:?}");
            // The cursor sits on the entry just added.
            press(&mut app, KeyCode::Delete);
            assert_eq!(entries(&path), ["opus"], "{list:?}");
            press(&mut app, KeyCode::Delete);
            assert!(entries(&path).is_empty(), "{list:?}");
        }
    }

    #[test]
    fn model_lists_reject_invalid_entries() {
        let dir = ertangle_test_support::temp_dir("settings-bad-entry");
        let (mut app, path) = app_with_settings(&dir, Item::List(ListKey::SpawnAllow));
        press(&mut app, KeyCode::Enter);
        type_text(&mut app, "haiku,sonnet");
        press(&mut app, KeyCode::Enter);
        assert!(app.status.contains("haiku,sonnet"), "{}", app.status);
        assert!(!path.exists());
    }

    #[test]
    fn list_edits_leave_a_broken_file_alone() {
        let dir = ertangle_test_support::temp_dir("settings-broken");
        let broken = "[agent_spawn]\nallowed_models = \"opus\"\n";
        std::fs::write(dir.join("config.toml"), broken).unwrap();
        let (mut app, path) = app_with_settings(&dir, Item::List(ListKey::SpawnAllow));
        press(&mut app, KeyCode::Enter);
        type_text(&mut app, "haiku");
        press(&mut app, KeyCode::Enter);
        assert_eq!(std::fs::read_to_string(path).unwrap(), broken);
    }

    #[test]
    fn global_only_lists_cannot_be_changed_in_project_scope() {
        let dir = ertangle_test_support::temp_dir("settings-scope");
        let (mut app, path) =
            app_with_settings(&dir, Item::List(ListKey::RoleBlock(RoleSlot::Worker)));
        press(&mut app, KeyCode::Char('s'));
        press(&mut app, KeyCode::Enter);
        type_text(&mut app, "opus");
        press(&mut app, KeyCode::Enter);
        assert!(app.status.contains("config.toml"), "{}", app.status);
        assert!(!path.exists());
        assert!(!project_config_path(&dir.join("repo")).exists());
    }

    #[test]
    fn role_values_are_written_to_the_scope_shown() {
        let dir = ertangle_test_support::temp_dir("settings-roles");
        let item = |field| Item::Role(RoleSlot::Worker, field);
        let (mut app, path) = app_with_settings(&dir, item(RoleField::Agent));
        apply_value(&mut app, None, "claude".into());
        app.settings.as_mut().unwrap().cursor = ITEMS
            .iter()
            .position(|i| *i == item(RoleField::Model))
            .unwrap();
        apply_value(&mut app, None, "claude-sonnet".into());
        app.settings.as_mut().unwrap().cursor = ITEMS
            .iter()
            .position(|i| *i == item(RoleField::ReadOnly))
            .unwrap();
        press(&mut app, KeyCode::Enter);
        let worker = |path: &std::path::Path| Config::load_file(path).roles["worker"].clone();
        assert_eq!(worker(&path).model.as_deref(), Some("claude-sonnet"));
        assert_eq!(worker(&path).read_only, Some(true));

        // Changing the agent drops the model that belonged to it.
        app.settings.as_mut().unwrap().cursor = ITEMS
            .iter()
            .position(|i| *i == item(RoleField::Agent))
            .unwrap();
        apply_value(&mut app, None, "codex".into());
        assert_eq!(worker(&path).model, None);

        press(&mut app, KeyCode::Char('s'));
        app.settings.as_mut().unwrap().cursor = ITEMS
            .iter()
            .position(|i| *i == item(RoleField::Effort))
            .unwrap();
        apply_value(&mut app, None, "high".into());
        let local = project_config_path(&dir.join("repo"));
        assert_eq!(worker(&local).effort.as_deref(), Some("high"));
        assert_eq!(worker(&path).effort, None);
        press(&mut app, KeyCode::Delete);
        assert!(Config::load_file(&local)
            .roles
            .get("worker")
            .is_none_or(|r| r.effort.is_none()));
    }

    #[test]
    fn role_values_are_validated() {
        let dir = ertangle_test_support::temp_dir("settings-role-bad");
        let item = Item::Role(RoleSlot::Coordinator, RoleField::Effort);
        let (mut app, path) = app_with_settings(&dir, item);
        apply_value(&mut app, None, "turbo".into());
        assert!(app.status.contains("turbo"), "{}", app.status);
        assert!(!path.exists());
    }

    #[test]
    fn model_entries_reject_whitespace_and_commas() {
        for bad in ["", "a b", "a\tb", "a,b", "a，b", "a\u{3000}b"] {
            assert!(invalid_model_reason(bad).is_some(), "{bad:?}");
        }
        assert_eq!(invalid_model_reason("provider/model-4.5"), None);
    }

    #[test]
    fn a_project_agent_override_shows_no_inherited_model() {
        let dir = ertangle_test_support::temp_dir("settings-inherit");
        let agent = Item::Role(RoleSlot::Worker, RoleField::Agent);
        let model = Item::Role(RoleSlot::Worker, RoleField::Model);
        std::fs::write(
            dir.join("config.toml"),
            "[roles.worker]\nagent = \"claude\"\nmodel = \"claude-sonnet\"\n",
        )
        .unwrap();
        let (mut app, path) = app_with_settings(&dir, agent);
        press(&mut app, KeyCode::Char('s'));
        apply_value(&mut app, None, "codex".into());
        let s = app.settings.as_ref().unwrap();
        assert_eq!(model.current(s), "");

        // Clearing the agent override also clears the model chosen for it.
        app.settings.as_mut().unwrap().cursor = ITEMS.iter().position(|i| *i == model).unwrap();
        apply_value(&mut app, None, "gpt-5".into());
        app.settings.as_mut().unwrap().cursor = ITEMS.iter().position(|i| *i == agent).unwrap();
        press(&mut app, KeyCode::Delete);
        let s = app.settings.as_ref().unwrap();
        assert_eq!(model.current(s), "claude-sonnet");
        let local = Config::load_file(&project_config_path(&dir.join("repo")));
        assert!(local.roles.get("worker").is_none_or(|r| r.model.is_none()));
        assert_eq!(
            Config::load_file(&path).roles["worker"].model.as_deref(),
            Some("claude-sonnet")
        );
    }

    #[test]
    fn a_failed_agent_change_keeps_the_model_and_says_so() {
        let dir = ertangle_test_support::temp_dir("settings-agent-fail");
        let item = Item::Role(RoleSlot::Worker, RoleField::Agent);
        let (mut app, path) = app_with_settings(&dir, item);
        let before = "[roles.worker]\nmodel = \"claude-sonnet\"\nread_only = \"no\"\n";
        std::fs::write(&path, before).unwrap();
        apply_value(&mut app, None, "codex".into());
        assert!(app.status.contains("read_only"), "{}", app.status);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    fn enter_text(app: &mut App, text: &str) {
        press(app, KeyCode::Enter);
        type_text(app, text);
        press(app, KeyCode::Enter);
    }

    #[test]
    fn text_rows_write_the_shown_scope() {
        let dir = ertangle_test_support::temp_dir("settings-text");
        std::fs::write(dir.join("ade.md"), "rules").unwrap();
        for (item, text) in [
            (Item::GitPreMerge, "make test"),
            (Item::CollabExtra, "see CONTRIBUTING.md"),
            (Item::CollabPromptFile, "ade.md"),
            (
                Item::Role(RoleSlot::Worker, RoleField::Instructions),
                "test first",
            ),
        ] {
            let (mut app, path) = app_with_settings(&dir, item);
            enter_text(&mut app, text);
            let s = app.settings.as_ref().unwrap();
            assert_eq!(item.current(s), text, "{item:?}");
            assert!(path.exists(), "{}", app.status);
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn project_scope_writes_project_values_and_refuses_global_only_ones() {
        let dir = ertangle_test_support::temp_dir("settings-batch3-scope");
        for item in [Item::GitPreMerge, Item::CollabPromptFile] {
            let (mut app, path) = app_with_settings(&dir, item);
            press(&mut app, KeyCode::Char('s'));
            enter_text(&mut app, "x");
            let local = project_config_path(&dir.join("repo"));
            assert!(!path.exists() && !local.exists(), "{item:?}");
            assert!(!item.is_project_overridable(), "{item:?}");
        }
        let (mut app, path) = app_with_settings(&dir, Item::GitAutoMergeQueue);
        trust_repo(&mut app, &dir);
        press(&mut app, KeyCode::Char('s'));
        press(&mut app, KeyCode::Enter);
        let local = Config::load_file(&project_config_path(&dir.join("repo")));
        assert_eq!(local.git.auto_merge_queue, Some(true));
        assert_eq!(Config::load_file(&path).git.auto_merge_queue, None);
    }

    #[test]
    fn a_missing_prompt_file_is_rejected() {
        let dir = ertangle_test_support::temp_dir("settings-prompt-file");
        let (mut app, path) = app_with_settings(&dir, Item::CollabPromptFile);
        enter_text(&mut app, "nope.md");
        assert!(app.status.contains("nope.md"), "{}", app.status);
        assert!(!path.exists());
    }

    #[test]
    fn project_cannot_turn_off_the_reviewer_sandbox() {
        let dir = ertangle_test_support::temp_dir("settings-review-sandbox");
        let (mut app, _) = app_with_settings(&dir, Item::ReviewReadOnlySandbox);
        press(&mut app, KeyCode::Char('s'));
        press(&mut app, KeyCode::Enter);
        assert!(!project_config_path(&dir.join("repo")).exists());
        assert!(!app.status.is_empty());
    }

    #[test]
    fn symlink_paths_must_stay_inside_the_repo() {
        for bad in ["", "/etc", "../x", "a/../b", ".git", ".git/config", "./"] {
            assert!(invalid_symlink_reason(bad).is_some(), "{bad:?}");
        }
        for good in ["vendor", "./data/cache/", "a b"] {
            assert!(invalid_symlink_reason(good).is_none(), "{good:?}");
        }
    }

    #[test]
    fn project_lists_keep_inherited_entries() {
        let dir = ertangle_test_support::temp_dir("settings-project-list");
        std::fs::write(
            dir.join("config.toml"),
            "[agent_spawn]\nsymlink_paths = [\"vendor\"]\n",
        )
        .unwrap();
        let (mut app, _) = app_with_settings(&dir, Item::List(ListKey::SymlinkPaths));
        press(&mut app, KeyCode::Char('s'));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Delete);
        let local_path = project_config_path(&dir.join("repo"));
        assert!(!local_path.exists(), "{}", app.status);
        type_text(&mut app, "data");
        press(&mut app, KeyCode::Enter);
        let local = Config::load_file(&local_path);
        assert_eq!(local.agent_spawn.symlink_paths, ["data"]);
    }

    fn select(app: &mut App, item: Item) {
        app.settings.as_mut().unwrap().cursor = ITEMS.iter().position(|i| *i == item).unwrap();
    }

    #[test]
    fn new_limit_and_session_numbers_are_written_to_the_global_file() {
        let dir = ertangle_test_support::temp_dir("settings-numbers");
        let (mut app, path) = app_with_settings(&dir, Item::LimitMaxDepth);
        for (item, typed) in [
            (Item::LimitMaxDepth, "0"),
            (Item::LimitSessionTokens, "2M"),
            (Item::LimitRoleTokens(RoleSlot::Reviewer), "5M"),
            (Item::LimitRoleUsd(RoleSlot::Coordinator), "$2.5"),
            (Item::SpawnMaxLiveChildren, "6"),
            (Item::SessionsArchiveMax, "20"),
            (Item::SessionsArchiveDays, "7"),
            (Item::HandoffWarnPercent, "75%"),
        ] {
            select(&mut app, item);
            apply_value(&mut app, None, typed.into());
        }
        let cfg = Config::load_file(&path);
        assert_eq!(cfg.limits.max_depth, Some(0));
        assert_eq!(cfg.limits.session_tokens, Some(2_000_000));
        assert_eq!(cfg.roles["reviewer"].session_tokens, Some(5_000_000));
        assert_eq!(cfg.roles["coordinator"].session_usd, Some(2.5));
        assert_eq!(cfg.agent_spawn.max_live_children, Some(6));
        assert_eq!(cfg.sessions.archive_max, Some(20));
        assert_eq!(cfg.sessions.archive_max_days, Some(7));
        assert_eq!(cfg.handoff.warn_percent, Some(75.0));
    }

    #[test]
    fn new_rows_reject_bad_values() {
        let dir = ertangle_test_support::temp_dir("settings-numbers-bad");
        let (mut app, path) = app_with_settings(&dir, Item::LimitMaxDepth);
        for (item, typed) in [
            (Item::LimitMaxDepth, "-1"),
            (Item::LimitSessionTokens, "lots"),
            (Item::LimitRoleTokens(RoleSlot::Coordinator), "1.5"),
            (Item::LimitRoleUsd(RoleSlot::Worker), "0"),
            (Item::SpawnMaxLiveChildren, "0"),
            (Item::SessionsArchiveMax, "x"),
            (Item::SessionsArchiveDays, "0"),
            (Item::HandoffWarnPercent, "101"),
            (Item::DefaultMaxAgentPermission, "root"),
            (Item::ReviewerAutoCompactMaxTokens, "5"),
            (Item::AutoCompactIdleMinTokens, "5"),
            (Item::List(ListKey::HandoffFallback), "nobody"),
            (Item::List(ListKey::HandoffFallback), "codex:"),
            (Item::List(ListKey::IdleRoles), "boss"),
        ] {
            select(&mut app, item);
            app.status.clear();
            apply_value(&mut app, None, typed.into());
            assert!(!app.status.is_empty(), "{item:?}");
            assert!(!path.exists(), "{item:?}: {}", app.status);
        }
    }

    #[test]
    fn overridable_rows_write_the_project_file() {
        let dir = ertangle_test_support::temp_dir("settings-b2-project");
        let (mut app, path) = app_with_settings(&dir, Item::HandoffAuto);
        trust_repo(&mut app, &dir);
        press(&mut app, KeyCode::Char('s'));
        press(&mut app, KeyCode::Enter);
        for (item, typed) in [
            (Item::HandoffWarnPercent, "80"),
            (Item::DefaultMaxAgentPermission, "ask"),
            (Item::ReviewerAutoCompactMaxTokens, "100000"),
            (Item::AutoCompactIdleMinTokens, "50000"),
        ] {
            select(&mut app, item);
            apply_value(&mut app, None, typed.into());
        }
        let local = Config::load_file(&project_config_path(&dir.join("repo")));
        assert_eq!(local.handoff.auto, Some(true));
        assert_eq!(local.handoff.warn_percent, Some(80.0));
        assert_eq!(local.defaults.max_agent_permission.as_deref(), Some("ask"));
        assert_eq!(
            local.roles["reviewer"].auto_compact_max_tokens,
            Some(100_000)
        );
        assert_eq!(local.auto_compact.idle_min_tokens, Some(50_000));
        assert_eq!(Config::load_file(&path).handoff, Default::default());
    }

    #[test]
    fn an_untrusted_project_can_tighten_but_not_relax() {
        let dir = ertangle_test_support::temp_dir("settings-untrusted");
        std::fs::create_dir_all(dir.join("repo")).unwrap();
        let (mut app, path) = app_with_settings(&dir, Item::HandoffAuto);
        app.settings.as_mut().unwrap().agent = "claude".into();
        press(&mut app, KeyCode::Char('s'));
        let local_path = project_config_path(&dir.join("repo"));
        for (item, value) in [
            (Item::HandoffAuto, "on"),
            (Item::GitAutoMergeQueue, "on"),
            (Item::ReviewGateMerge, "off"),
            (Item::DefaultRole, "worker"),
            (Item::DefaultPermission, "bypass"),
            (
                Item::Role(RoleSlot::Worker, RoleField::Permission),
                "bypass",
            ),
            (Item::AgentBin, "/x"),
            (Item::AgentSandbox, "danger-full-access"),
            (Item::List(ListKey::AgentArgs), "--x"),
            (Item::List(ListKey::AgentEnv), "A=1"),
            (Item::List(ListKey::AgentAllowedTools), "Bash"),
            (Item::List(ListKey::HandoffFallback), "codex"),
        ] {
            select(&mut app, item);
            app.status.clear();
            apply_value(&mut app, None, value.into());
            assert!(
                app.status.contains("信任此專案"),
                "{item:?}: {}",
                app.status
            );
            assert!(!local_path.exists(), "{item:?}");
        }
        select(&mut app, Item::DefaultPermission);
        apply_value(&mut app, None, "ask".into());
        select(&mut app, Item::List(ListKey::AgentDisallowedTools));
        apply_value(&mut app, None, "Bash".into());
        let local = Config::load_file(&local_path);
        assert_eq!(local.defaults.permission.as_deref(), Some("ask"));
        assert_eq!(local.agents["claude"].disallowed_tools, ["Bash"]);
        assert!(!path.exists());
    }

    #[test]
    fn an_untrusted_project_adds_disallowed_tools_to_the_global_ones() {
        let dir = ertangle_test_support::temp_dir("settings-untrusted-tools");
        std::fs::create_dir_all(dir.join("repo")).unwrap();
        let (mut app, path) = app_with_settings(&dir, Item::HandoffAuto);
        std::fs::write(&path, "[agents.claude]\ndisallowed_tools = [\"A\"]\n").unwrap();
        let s = app.settings.as_mut().unwrap();
        s.agent = "claude".into();
        s.toggle_scope();
        s.reload_configs();
        let list = ListKey::AgentDisallowedTools;
        let own = |s: &Settings| s.local_cfg.agents["claude"].disallowed_tools.clone();
        edit_config_list(s, list, ListEdit::Add("A"));
        assert!(s.local_cfg.agents.is_empty());
        edit_config_list(s, list, ListEdit::Add("B"));
        assert_eq!(own(s), ["B"]);
        assert_eq!(s.cfg.agents["claude"].disallowed_tools, ["A", "B"]);
        let status = edit_config_list(s, list, ListEdit::Remove("A"));
        assert!(status.contains("全域設定的項目"), "{status}");
        assert_eq!(own(s), ["B"]);
        edit_config_list(s, list, ListEdit::Remove("B"));
        assert_eq!(s.cfg.agents["claude"].disallowed_tools, ["A"]);
    }

    #[test]
    fn the_trust_switch_edits_the_global_list_in_either_scope() {
        let dir = ertangle_test_support::temp_dir("settings-trust");
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let (mut app, path) = app_with_settings(&dir, Item::TrustProject);
        let trusted = || Config::load_file(&path).defaults.trusted_projects;
        let shown = |app: &App| Item::TrustProject.current(app.settings.as_ref().unwrap());
        assert_eq!(shown(&app), "off");
        press(&mut app, KeyCode::Enter);
        assert_eq!(trusted(), [repo.to_str().unwrap()]);
        assert_eq!(shown(&app), "on");
        press(&mut app, KeyCode::Char('s'));
        press(&mut app, KeyCode::Enter);
        assert!(trusted().is_empty());
        assert_eq!(shown(&app), "off");
        assert!(!project_config_path(&repo).exists());

        // A trusted parent directory keeps the project trusted, and the status says so.
        let s = app.settings.as_mut().unwrap();
        s.scope = Scope::Global;
        edit_config_list(
            s,
            ListKey::TrustedProjects,
            ListEdit::Add(dir.to_str().unwrap()),
        );
        assert_eq!(shown(&app), "on");
        press(&mut app, KeyCode::Enter);
        assert_eq!(shown(&app), "on");
        assert!(app.status.contains("上層目錄"), "{}", app.status);
    }

    #[test]
    fn global_only_rows_are_refused_in_project_scope() {
        let dir = ertangle_test_support::temp_dir("settings-b2-global");
        let (mut app, path) = app_with_settings(&dir, Item::LimitMaxDepth);
        press(&mut app, KeyCode::Char('s'));
        for item in [
            Item::LimitMaxDepth,
            Item::LimitSessionTokens,
            Item::LimitRoleTokens(RoleSlot::Coordinator),
            Item::LimitRoleUsd(RoleSlot::Worker),
            Item::SpawnMaxLiveChildren,
            Item::SessionsArchiveMax,
            Item::SessionsArchiveDays,
        ] {
            select(&mut app, item);
            apply_value(&mut app, None, "2".into());
            assert!(
                app.status.contains("config.toml"),
                "{item:?}: {}",
                app.status
            );
        }
        assert!(!path.exists());
        assert!(!project_config_path(&dir.join("repo")).exists());
    }

    #[test]
    fn project_fallback_edits_keep_the_inherited_entries() {
        let dir = ertangle_test_support::temp_dir("settings-b2-fallback");
        let item = Item::List(ListKey::HandoffFallback);
        std::fs::write(
            dir.join("config.toml"),
            "[handoff]\nfallback = [\"codex\"]\n",
        )
        .unwrap();
        let (mut app, path) = app_with_settings(&dir, item);
        trust_repo(&mut app, &dir);
        press(&mut app, KeyCode::Char('s'));
        apply_value(&mut app, None, "claude:sonnet".into());
        let local = project_config_path(&dir.join("repo"));
        let fallback = |p: &std::path::Path| Config::load_file(p).handoff.fallback;
        assert_eq!(fallback(&local), ["codex", "claude:sonnet"]);
        assert_eq!(fallback(&path), ["codex"]);

        let s = app.settings.as_mut().unwrap();
        for entry in ["claude:sonnet", "codex"] {
            app.status = edit_config_list(s, ListKey::HandoffFallback, ListEdit::Remove(entry));
        }
        assert!(app.status.contains("全域"), "{}", app.status);
        assert!(fallback(&local).is_empty());
        assert_eq!(item.current(s), "codex (全域)");
    }

    #[test]
    fn idle_roles_start_from_the_default_and_can_be_emptied() {
        let dir = ertangle_test_support::temp_dir("settings-b2-roles");
        let item = Item::List(ListKey::IdleRoles);
        let (mut app, path) = app_with_settings(&dir, item);
        apply_value(&mut app, None, "worker".into());
        let s = app.settings.as_mut().unwrap();
        assert_eq!(
            ListKey::IdleRoles.entries(&s.cfg, &s.agent),
            ["coordinator", "worker"]
        );
        for entry in ["coordinator", "worker"] {
            edit_config_list(s, ListKey::IdleRoles, ListEdit::Remove(entry));
        }
        assert_eq!(
            Config::load_file(&path).auto_compact.idle_roles,
            Some(Vec::new())
        );
        assert_eq!(item.current(s), "(無)");
    }

    #[test]
    fn agent_and_sandbox_rows_write_the_right_keys() {
        let dir = ertangle_test_support::temp_dir("settings-b4-write");
        let (mut app, path) = app_with_settings(&dir, Item::AgentBin);
        app.settings.as_mut().unwrap().agent = "codex".into();

        enter_text(&mut app, "/usr/local/bin/codex");
        for (item, value) in [
            (Item::List(ListKey::AgentModels), "gpt-5"),
            (Item::List(ListKey::AgentArgs), "--full-auto"),
            (Item::List(ListKey::AgentEnv), "RUST_LOG=debug"),
            (Item::List(ListKey::AgentEnv), "API_URL=https://a=b"),
            (Item::List(ListKey::AgentAllowedTools), "Read"),
            (Item::List(ListKey::AgentDisallowedTools), "WebFetch"),
            (Item::AgentSandbox, "workspace-write"),
            (
                Item::List(ListKey::SandboxExtraRwPaths),
                "/opt/shared-cache",
            ),
        ] {
            select(&mut app, item);
            apply_value(&mut app, None, value.into());
        }

        let cfg = Config::load_file(&path);
        let codex = &cfg.agents["codex"];
        assert_eq!(codex.bin.as_deref(), Some("/usr/local/bin/codex"));
        assert_eq!(codex.models, ["gpt-5"]);
        assert_eq!(codex.args, ["--full-auto"]);
        assert_eq!(codex.env.get("RUST_LOG").map(String::as_str), Some("debug"));
        assert_eq!(
            codex.env.get("API_URL").map(String::as_str),
            Some("https://a=b")
        );
        assert_eq!(codex.allowed_tools, ["Read"]);
        assert_eq!(codex.disallowed_tools, ["WebFetch"]);
        assert_eq!(codex.sandbox.as_deref(), Some("workspace-write"));
        assert_eq!(cfg.sandbox.extra_rw_paths, ["/opt/shared-cache"]);

        // Updating an existing env key overwrites its value; deleting the last key removes `env`.
        let s = app.settings.as_mut().unwrap();
        edit_config_list(s, ListKey::AgentEnv, ListEdit::Add("RUST_LOG=info"));
        assert_eq!(
            Config::load_file(&path).agents["codex"]
                .env
                .get("RUST_LOG")
                .map(String::as_str),
            Some("info")
        );
        for entry in ["RUST_LOG=info", "API_URL=https://a=b"] {
            edit_config_list(s, ListKey::AgentEnv, ListEdit::Remove(entry));
        }
        assert!(Config::load_file(&path).agents["codex"].env.is_empty());
    }

    #[test]
    fn agent_and_sandbox_rows_reject_invalid_entries() {
        let dir = ertangle_test_support::temp_dir("settings-b4-invalid");
        let (mut app, path) = app_with_settings(&dir, Item::AgentSandbox);
        for (item, typed) in [
            (Item::AgentSandbox, "full-auto"),
            (Item::List(ListKey::AgentModels), "gpt 5"),
            (Item::List(ListKey::AgentModels), "a,b"),
            (Item::List(ListKey::AgentArgs), ""),
            (Item::List(ListKey::AgentArgs), "a\nb"),
            (Item::List(ListKey::AgentEnv), "NO_EQUALS"),
            (Item::List(ListKey::AgentEnv), "=value"),
            (Item::List(ListKey::AgentEnv), "1BAD=value"),
            (Item::List(ListKey::AgentEnv), "BAD-KEY=value"),
            (Item::List(ListKey::AgentEnv), "KEY=bad\nval"),
            (Item::List(ListKey::AgentAllowedTools), ""),
            (Item::List(ListKey::AgentDisallowedTools), ""),
            (Item::List(ListKey::SandboxExtraRwPaths), ""),
            (Item::List(ListKey::SandboxExtraRwPaths), "relative/path"),
        ] {
            select(&mut app, item);
            app.status.clear();
            apply_value(&mut app, None, typed.into());
            assert!(!app.status.is_empty(), "{item:?} {typed:?}");
            assert!(!path.exists(), "{item:?} {typed:?}: {}", app.status);
        }
    }

    #[test]
    fn agent_and_sandbox_scope_rules_match_daemon_layering() {
        let dir = ertangle_test_support::temp_dir("settings-b4-scope");
        std::fs::write(
            dir.join("config.toml"),
            "[agents.claude]\nargs = [\"--verbose\"]\n[agents.claude.env]\nFOO = \"global\"\n",
        )
        .unwrap();
        let (mut app, path) = app_with_settings(&dir, Item::List(ListKey::SandboxExtraRwPaths));
        app.settings.as_mut().unwrap().agent = "claude".into();
        trust_repo(&mut app, &dir);
        press(&mut app, KeyCode::Char('s'));

        // `sandbox.extra_rw_paths` is global-only.
        assert!(!Item::List(ListKey::SandboxExtraRwPaths).is_project_overridable());
        apply_value(&mut app, None, "/opt/shared".into());
        assert!(app.status.contains("config.toml"), "{}", app.status);
        let local_path = project_config_path(&dir.join("repo"));
        assert!(!local_path.exists());

        // `agents.*` keys are project-overridable.
        select(&mut app, Item::AgentBin);
        enter_text(&mut app, "/opt/bin/claude");
        select(&mut app, Item::AgentSandbox);
        apply_value(&mut app, None, "read-only".into());
        // Inherited `args` are kept when adding in project scope.
        select(&mut app, Item::List(ListKey::AgentArgs));
        apply_value(&mut app, None, "--debug".into());
        // `env` merges key-by-key; global-only key cannot be removed in project scope.
        let s = app.settings.as_mut().unwrap();
        app.status = edit_config_list(s, ListKey::AgentEnv, ListEdit::Remove("FOO=global"));
        assert!(app.status.contains("全域"), "{}", app.status);
        edit_config_list(s, ListKey::AgentEnv, ListEdit::Add("BAR=local"));

        let local = Config::load_file(&local_path);
        let claude = &local.agents["claude"];
        assert_eq!(claude.bin.as_deref(), Some("/opt/bin/claude"));
        assert_eq!(claude.sandbox.as_deref(), Some("read-only"));
        assert_eq!(claude.args, ["--verbose", "--debug"]);
        assert_eq!(claude.env.get("BAR").map(String::as_str), Some("local"));
        assert!(!claude.env.contains_key("FOO"));
        assert_eq!(
            Config::load_file(&path).agents["claude"].args,
            ["--verbose"]
        );
    }
}
