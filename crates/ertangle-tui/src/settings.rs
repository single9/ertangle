//! Settings panel: switch `config.toml` defaults via a list without memorizing `:set` syntax.
//!
//! Opened with `:settings`, `:set` (with no args), or `Space ,`. Up/Down selects an item; Left/Right/Space/Enter cycles values.
//! Each change is written immediately to global `config.toml` (applies only to newly spawned sessions).

use crossterm::event::{KeyCode, KeyEvent};
use ertangle_core::AgentKind;
use ertangle_core::PermissionPolicy;
use ertangle_daemon::config::{Config, ReviewMode};
use ertangle_protocol::{Request, XHostConfigOp, XHostPeerStatus, XHostStatus};
use tr::tr;

use crate::app::{App, Mode};
use crate::hosts::HostRouter;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Item {
    DefaultAgent,
    DefaultRole,
    DefaultPermission,
    WorkerOrder1,
    WorkerOrder2,
    WorkerOrder3,
    WorkerOrder4,
    TargetAgent,
    Model,
    Effort,
    SpawnWorktree,
    SpawnConfirm,
    SpawnMaxEffort,
    AutoResume,
    SharedCargoTarget,
    MergeStrategy,
    ReviewMode,
    ReviewSpawnIfMissing,
    ReviewGateMerge,
    ReviewMaxRounds,
    ReviewerAgent,
    ReviewerModel,
    ReviewPreferDifferentAgent,
    CollabInstructions,
    CollabDelegation,
    InjectSkill,
    TokenHints,
    AutoCompact,
    AutoCompactMidTurn,
    AutoCompactThreshold,
    AutoCompactMaxTokens,
    WebCompanion,
    WebPort,
    ListenAddr,
    ListenAllowPublic,
    XHostAllowSpawn,
    XHostMaxPermission,
    XHostPairFullControl,
    XHostCurrentProject,
    XHostAllowedProjects,
    XHostTrustedHosts,
    KeepAwake,
    SandboxMode,
    SandboxNetwork,
    Language,
    Theme,
}

pub(crate) const ITEMS: [Item; 46] = [
    Item::DefaultAgent,
    Item::DefaultRole,
    Item::DefaultPermission,
    Item::WorkerOrder1,
    Item::WorkerOrder2,
    Item::WorkerOrder3,
    Item::WorkerOrder4,
    Item::TargetAgent,
    Item::Model,
    Item::Effort,
    Item::SpawnWorktree,
    Item::SpawnConfirm,
    Item::SpawnMaxEffort,
    Item::AutoResume,
    Item::SharedCargoTarget,
    Item::MergeStrategy,
    Item::ReviewMode,
    Item::ReviewSpawnIfMissing,
    Item::ReviewGateMerge,
    Item::ReviewMaxRounds,
    Item::ReviewerAgent,
    Item::ReviewerModel,
    Item::ReviewPreferDifferentAgent,
    Item::CollabInstructions,
    Item::CollabDelegation,
    Item::InjectSkill,
    Item::TokenHints,
    Item::AutoCompact,
    Item::AutoCompactMidTurn,
    Item::AutoCompactThreshold,
    Item::AutoCompactMaxTokens,
    Item::WebCompanion,
    Item::WebPort,
    Item::ListenAddr,
    Item::ListenAllowPublic,
    Item::XHostAllowSpawn,
    Item::XHostMaxPermission,
    Item::XHostPairFullControl,
    Item::XHostCurrentProject,
    Item::XHostAllowedProjects,
    Item::XHostTrustedHosts,
    Item::KeepAwake,
    Item::SandboxMode,
    Item::SandboxNetwork,
    Item::Language,
    Item::Theme,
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
    /// Project the "current project allowed" row refers to.
    xhost_project: String,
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
    let mut s = Settings {
        sub: None,
        live: Default::default(),
        requested: Default::default(),
        cursor: 0,
        agent,
        scope: Scope::Global,
        project_root,
        local_cfg,
        cfg: Config::load_file(&app.global_config_path),
        saved_theme: app.theme.clone(),
        saved_theme_name: app.theme_name.clone(),
        preview_theme: None,
        global_path: app.global_config_path.clone(),
        xhost: app.xhost.status.clone(),
        xhost_project: crate::xhost::current_project(app).display().to_string(),
    };
    let target_agent = s.agent.clone();
    s.fetch_models_for(&target_agent);
    if let Some(ra) = s.reviewer_agent() {
        s.fetch_models_for(&ra);
    }
    app.settings = Some(s);
    app.mode = Mode::Settings;
    app.xhost.refresh = true;
}

/// Open the panel with the cursor on the cross-host section.
pub(crate) fn open_cross_host(app: &mut App) {
    open(app);
    if let (Some(s), Some(pos)) = (
        app.settings.as_mut(),
        ITEMS.iter().position(|i| *i == Item::XHostAllowSpawn),
    ) {
        s.cursor = pos;
    }
}

impl Settings {
    /// Configured agent for the `reviewer` role, if non-empty.
    pub(crate) fn reviewer_agent(&self) -> Option<String> {
        self.cfg
            .roles
            .get("reviewer")
            .and_then(|r| r.agent.as_deref())
            .filter(|a| !a.is_empty())
            .map(str::to_string)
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

pub(crate) const TAB_COUNT: usize = 4;

pub(crate) fn tab_title(tab: usize) -> String {
    match tab {
        0 => tr!("1: Agent"),
        1 => tr!("2: Spawn & Git"),
        2 => tr!("3: 協作 & 壓縮"),
        _ => tr!("4: Web & 系統"),
    }
}

impl Item {
    /// Tab index (`0..TAB_COUNT`) that this setting belongs to.
    pub(crate) fn tab(self) -> usize {
        match self {
            Item::DefaultAgent
            | Item::DefaultRole
            | Item::DefaultPermission
            | Item::WorkerOrder1
            | Item::WorkerOrder2
            | Item::WorkerOrder3
            | Item::WorkerOrder4
            | Item::TargetAgent
            | Item::Model
            | Item::Effort => 0,
            Item::SpawnWorktree
            | Item::SpawnConfirm
            | Item::SpawnMaxEffort
            | Item::AutoResume
            | Item::SharedCargoTarget
            | Item::MergeStrategy
            | Item::ReviewMode
            | Item::ReviewSpawnIfMissing
            | Item::ReviewGateMerge
            | Item::ReviewMaxRounds
            | Item::ReviewerAgent
            | Item::ReviewerModel
            | Item::ReviewPreferDifferentAgent => 1,
            Item::CollabInstructions
            | Item::CollabDelegation
            | Item::InjectSkill
            | Item::TokenHints
            | Item::AutoCompact
            | Item::AutoCompactMidTurn
            | Item::AutoCompactThreshold
            | Item::AutoCompactMaxTokens => 2,
            Item::WebCompanion
            | Item::WebPort
            | Item::ListenAddr
            | Item::ListenAllowPublic
            | Item::KeepAwake
            | Item::SandboxMode
            | Item::SandboxNetwork
            | Item::Language
            | Item::XHostAllowSpawn
            | Item::XHostMaxPermission
            | Item::XHostPairFullControl
            | Item::XHostCurrentProject
            | Item::XHostAllowedProjects
            | Item::XHostTrustedHosts
            | Item::Theme => 3,
        }
    }

    /// Return the section title if this item is the first row of a section (settings panel draws a header above it).
    pub(crate) fn section(self) -> Option<String> {
        Some(match self {
            Item::DefaultAgent => tr!("新 session 預設值"),
            Item::WorkerOrder1 => {
                tr!("Worker 啟動順序 (agent 建立子 session 時依序挑第一個已安裝的)")
            }
            Item::TargetAgent => tr!("各 agent 的預設值"),
            Item::SpawnWorktree => tr!("agent 自行建立 session 的防呆"),
            Item::MergeStrategy => tr!("Git 與 worktree"),
            Item::ReviewMode => tr!("自動程式碼審查"),
            Item::CollabInstructions => tr!("協作說明"),
            Item::AutoCompact => tr!("上下文"),
            Item::WebCompanion => tr!("Web 版"),
            Item::ListenAddr => tr!("遠端連線"),
            Item::XHostAllowSpawn => tr!("跨主機"),
            Item::KeepAwake => tr!("電源"),
            Item::SandboxMode => tr!("外層沙箱 (OS Sandbox)"),
            Item::Language => tr!("介面"),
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
            Item::DefaultAgent => tr!("預設 agent"),
            Item::DefaultRole => tr!("預設角色"),
            Item::DefaultPermission => tr!("預設權限"),
            Item::WorkerOrder1 => tr!("第 1 順位"),
            Item::WorkerOrder2 => tr!("第 2 順位"),
            Item::WorkerOrder3 => tr!("第 3 順位"),
            Item::WorkerOrder4 => tr!("第 4 順位"),
            Item::TargetAgent => tr!("下面兩項設定的對象 agent"),
            Item::Model => tr!("{agent} 的預設 model", agent = s.agent),
            Item::Effort => tr!("{agent} 的預設 effort", agent = s.agent),
            Item::SpawnWorktree => tr!("agent 自己建立的 session 用獨立 worktree"),
            Item::SpawnConfirm => tr!("agent 建立高消耗 session 時"),
            Item::SpawnMaxEffort => tr!("agent 建立 session 免確認的 effort 上限"),
            Item::AutoResume => tr!("daemon 重啟時自動接續執行中的 session"),
            Item::SharedCargoTarget => tr!("worktree 共用 cargo target (編譯排隊、不重複)"),
            Item::MergeStrategy => tr!("worktree 合併策略"),
            Item::ReviewMode => tr!("自動審查觸發時機"),
            Item::ReviewSpawnIfMissing => tr!("沒有 Reviewer 時自動建立"),
            Item::ReviewGateMerge => tr!("自動合併前須通過審查"),
            Item::ReviewMaxRounds => tr!("退回修改的輪數上限"),
            Item::ReviewerAgent => tr!("Reviewer agent"),
            Item::ReviewerModel => match s.reviewer_agent() {
                Some(a) => tr!("Reviewer model ({agent})", agent = a),
                None => tr!("Reviewer model"),
            },
            Item::ReviewPreferDifferentAgent => tr!("優先避開與 worker 相同的 agent"),
            Item::CollabInstructions => tr!("把協作說明注入每個 agent"),
            Item::CollabDelegation => tr!("Coordinator 主動分派 worker 策略"),
            Item::InjectSkill => tr!("把 ertangle-ade skill 注入協作說明"),
            Item::TokenHints => tr!("把省 token 提示注入協作說明"),
            Item::AutoCompact => tr!("上下文快滿時自動 compact"),
            Item::AutoCompactMidTurn => tr!("長回合中途 checkpoint 後 compact"),
            Item::AutoCompactThreshold => tr!("自動 compact 的觸發門檻 (上下文用量 %)"),
            Item::AutoCompactMaxTokens => tr!("自動 compact 的絕對 token 上限"),
            Item::WebCompanion => tr!("Web 版支援 (Web UI)"),
            Item::WebPort => tr!("Web 版連接埠 (Web Port)"),
            Item::ListenAddr => tr!("遠端監聽位址 (Remote Listen)"),
            Item::ListenAllowPublic => tr!("允許公開位址 (明文傳輸)"),
            Item::XHostAllowSpawn => tr!("允許遠端 spawn"),
            Item::XHostMaxPermission => tr!("遠端 spawn 權限上限"),
            Item::XHostPairFullControl => tr!("配對後授予完整控制權"),
            Item::XHostCurrentProject => tr!("目前專案開放給遠端"),
            Item::XHostAllowedProjects => tr!("允許清單中的專案"),
            Item::XHostTrustedHosts => tr!("信任主機"),
            Item::KeepAwake => tr!("daemon 執行期間防止系統休眠"),
            Item::SandboxMode => tr!("外層沙箱模式 (OS Sandbox)"),
            Item::SandboxNetwork => tr!("沙箱內允許網路存取"),
            Item::Language => tr!("介面語言"),
            Item::Theme => tr!("主題 (Theme)"),
        }
    }

    /// Currently stored value (empty string = unset).
    fn current(self, s: &Settings) -> String {
        let c = &s.cfg;
        let agent = c.agents.get(&s.agent);
        match self {
            Item::DefaultAgent => c.defaults.agent.clone().unwrap_or_default(),
            Item::DefaultRole => c.defaults.role.clone().unwrap_or_default(),
            Item::DefaultPermission => c.defaults.permission.clone().unwrap_or_default(),
            Item::WorkerOrder1 | Item::WorkerOrder2 | Item::WorkerOrder3 | Item::WorkerOrder4 => {
                let n = self.worker_slot().unwrap_or(0);
                c.defaults.worker_order.get(n).cloned().unwrap_or_default()
            }
            Item::TargetAgent => s.agent.clone(),
            Item::Model => agent.and_then(|a| a.model.clone()).unwrap_or_default(),
            Item::Effort => agent.and_then(|a| a.effort.clone()).unwrap_or_default(),
            Item::SpawnWorktree => on_off(c.agent_spawn.worktree()),
            Item::SpawnConfirm => c.agent_spawn.confirm().to_string(),
            Item::SpawnMaxEffort => c.agent_spawn.max_effort().to_string(),
            Item::AutoResume => on_off(c.agent_spawn.auto_resume()),
            Item::AutoCompact => on_off(c.auto_compact.enabled()),
            Item::AutoCompactMidTurn => on_off(c.auto_compact.mid_turn()),
            Item::AutoCompactThreshold => c.auto_compact.threshold_percent().to_string(),
            Item::AutoCompactMaxTokens => c
                .auto_compact
                .max_tokens
                .map(|n| n.to_string())
                .unwrap_or_default(),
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
            Item::ReviewerAgent => c
                .roles
                .get("reviewer")
                .and_then(|r| r.agent.clone())
                .unwrap_or_default(),
            Item::ReviewerModel => c
                .roles
                .get("reviewer")
                .and_then(|r| r.model.clone())
                .unwrap_or_default(),
            Item::ReviewPreferDifferentAgent => on_off(c.review.prefer_different_agent()),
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
            Item::XHostAllowSpawn
            | Item::XHostMaxPermission
            | Item::XHostPairFullControl
            | Item::XHostCurrentProject
            | Item::XHostAllowedProjects
            | Item::XHostTrustedHosts => self.xhost_current(s),
            Item::KeepAwake => on_off(c.power.keep_awake()),
            Item::SandboxMode => c.sandbox.mode().id().to_string(),
            Item::SandboxNetwork => on_off(c.sandbox.allow_network()),
            Item::Language => c.tui.language.clone().unwrap_or_default(),
            Item::Theme => c
                .tui
                .theme
                .clone()
                .unwrap_or_else(|| crate::theme::DEFAULT_THEME_NAME.to_string()),
        }
    }

    /// Available choices: `(stored_value, display_label)`.
    fn choices(self, s: &Settings) -> Vec<(String, String)> {
        let pair = |v: &str, l: &str| (v.to_string(), l.to_string());
        let mut out = match self {
            Item::XHostAllowSpawn
            | Item::XHostMaxPermission
            | Item::XHostPairFullControl
            | Item::XHostCurrentProject
            | Item::XHostAllowedProjects
            | Item::XHostTrustedHosts => return self.xhost_choices(s),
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
                pair("ask", &tr!("ask：每個動作都問")),
                pair("auto", &tr!("auto：自動核准一般動作")),
                pair("bypass", &tr!("bypass：完全不問")),
            ],
            Item::CollabDelegation => vec![
                pair("", &tr!("未設定 (balanced)")),
                pair("proactive", "proactive"),
                pair("balanced", "balanced"),
                pair("manual", "manual"),
            ],
            Item::TargetAgent => installed_agents().into_iter().map(|a| pair(a, a)).collect(),
            Item::Model => model_choices_for(s, &s.agent),
            Item::ReviewerAgent => {
                let mut v = vec![pair("", &tr!("未設定 (沿用 worker 設定)"))];
                v.extend(installed_agents().into_iter().map(|a| pair(a, a)));
                v
            }
            Item::ReviewerModel => match s.reviewer_agent() {
                Some(a) => model_choices_for(s, &a),
                None => vec![pair("", &tr!("沿用 worker 設定 (請先指定 Reviewer agent)"))],
            },
            Item::Effort => {
                let mut v = vec![pair("", &tr!("未設定"))];
                v.extend(ertangle_adapter::EFFORT_LEVELS.iter().map(|l| pair(l, l)));
                v
            }
            Item::SpawnWorktree
            | Item::ReviewSpawnIfMissing
            | Item::ReviewGateMerge
            | Item::ReviewPreferDifferentAgent
            | Item::CollabInstructions
            | Item::InjectSkill
            | Item::TokenHints
            | Item::AutoResume
            | Item::AutoCompact
            | Item::AutoCompactMidTurn
            | Item::SharedCargoTarget
            | Item::KeepAwake
            | Item::ListenAllowPublic
            | Item::SandboxNetwork => {
                vec![pair("on", &tr!("開")), pair("off", &tr!("關"))]
            }
            Item::SandboxMode => vec![
                pair("off", &tr!("關閉 (off)")),
                pair(
                    "workspace_write",
                    &tr!("僅允許寫入 worktree (workspace_write)"),
                ),
                pair("read_only", &tr!("唯讀 (read_only)")),
            ],
            Item::AutoCompactThreshold => ["50", "60", "70", "80", "90"]
                .iter()
                .map(|p| pair(p, &format!("{p}%")))
                .collect(),
            Item::AutoCompactMaxTokens => vec![
                pair("", &tr!("預設 (0，僅依百分比)")),
                pair("100000", "100,000"),
                pair("120000", "120,000"),
                pair("150000", "150,000"),
                pair("200000", "200,000"),
                pair("300000", "300,000"),
                pair("400000", "400,000"),
                pair("500000", "500,000"),
                pair("0", &tr!("停用 (0，僅依百分比)")),
            ],
            Item::SpawnConfirm => vec![
                pair("costly", &tr!("超出範圍才問使用者")),
                pair("always", &tr!("每次都問使用者")),
                pair("never", &tr!("不問 (effort 調降、model 拒絕)")),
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
            Item::WebCompanion => {
                let port = s.cfg.web.resolved_port();
                vec![
                    pair("", &tr!("關閉")),
                    pair("tailscale", &tr!("Tailscale (自動 IP:{port})", port = port)),
                    pair(
                        &format!("127.0.0.1:{port}"),
                        &tr!("本機 (127.0.0.1:{port})", port = port),
                    ),
                    pair(
                        &format!("0.0.0.0:{port}"),
                        &tr!("全網 (0.0.0.0:{port})", port = port),
                    ),
                ]
            }
            Item::ListenAddr => vec![
                pair("", &tr!("關閉 (僅本機 socket)")),
                pair("tailscale", &tr!("Tailscale (自動 IP:7420)")),
                pair(
                    "127.0.0.1:7420",
                    &tr!("本機 (127.0.0.1:7420，搭配 SSH 轉發)"),
                ),
                pair(
                    "0.0.0.0:7420",
                    &tr!("全網 (0.0.0.0:7420，需開啟「允許公開位址」)"),
                ),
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
                let mut v = vec![pair("", &tr!("自動 (依 LANG 環境變數)"))];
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
            out.push((cur.clone(), cur));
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
            Item::ReviewerModel => s.reviewer_agent().is_some_and(|a| s.loading_models_for(&a)),
            _ => false,
        };
        if is_loading {
            format!("{val} ({})", tr!("載入中…"))
        } else {
            val
        }
    }

    /// Short explanation shown in the description area below the settings panel.
    pub(crate) fn description(self) -> String {
        match self {
            Item::DefaultAgent => tr!("新建立 session 時預設使用的 agent CLI (未設定時依環境偵測)。"),
            Item::DefaultRole => tr!("人工直接開啟新 session 的預設角色 (coordinator / worker / reviewer)。"),
            Item::DefaultPermission => tr!("工具執行權限：ask 每次詢問、auto 自動核准一般操作、bypass 全免問。"),
            Item::WorkerOrder1 | Item::WorkerOrder2 | Item::WorkerOrder3 | Item::WorkerOrder4 => {
                tr!("Coordinator 呼叫 ertangle_spawn 未指定 agent 時，依此順序挑第一個已安裝且額度充足的 agent。")
            }
            Item::TargetAgent => tr!("切換下方兩列「預設 model / effort」所設定的目標 agent。"),
            Item::Model => tr!("該 agent 未指定模型時的預設 model；Enter 可搜尋即時清單。"),
            Item::Effort => tr!("該 agent 的預設推理深度 (僅 claude / codex 等支援 effort 的 agent 生效)。"),
            Item::SpawnWorktree => tr!("開啟時，agent 透過 ertangle_spawn 建立的子 session 會自動取得獨立 git worktree。"),
            Item::SpawnConfirm => tr!("當子 session 使用高階模型或超過 effort 上限時的確認策略。"),
            Item::SpawnMaxEffort => tr!("超過此 effort 等級的 spawn 請求會依上方策略要求確認。"),
            Item::AutoResume => tr!("daemon 重啟或斷線重連後，自動接續先前執行中的 session。"),
            Item::SharedCargoTarget => tr!("多個 worktree 共用同一個 CARGO_TARGET_DIR，省空間並避免重複編譯。"),
            Item::MergeStrategy => tr!("Coordinator 執行 ertangle_merge 時預設使用的 git 合併策略 (merge / squash / rebase)。"),
            Item::ReviewMode => tr!(
                "off：僅手動；on_review：任務轉為 review 時審查；on_task_done：有 diff 的任務須審查通過才算 done；on_turn_with_diff：回合結束且有新變更時給建議。"
            ),
            Item::ReviewSpawnIfMissing => tr!("專案中沒有執行中的 Reviewer 時，自動建立臨時的 Reviewer session。"),
            Item::ReviewGateMerge => tr!("啟用自動審查時，自動合併佇列只合併已核准的 worker 分支。"),
            Item::ReviewMaxRounds => tr!("審查要求修改的最多輪數 (1–5)，超過後任務標為 blocked 並往上回報。"),
            Item::ReviewerAgent => tr!("指定自動審查與 Reviewer 使用的 agent；未設定或額度已滿時沿用 worker 設定。"),
            Item::ReviewerModel => tr!("指定 Reviewer 使用的 model (須先指定 Reviewer agent)；未設定時沿用該 agent 的預設 model。"),
            Item::ReviewPreferDifferentAgent => tr!("自動審查時優先挑選與寫碼 worker 不同的 agent 進行異質審查；無其他可用 agent 時才退回同家。"),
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
            Item::AutoCompactThreshold => tr!("觸發自動 compact 的上下文使用率百分比 (預設 85%)。"),
            Item::AutoCompactMaxTokens => tr!(
                "上下文用量達到此 token 數即觸發自動 compact，避免 1M 視窗模型過晚壓縮 (預設 0，僅依百分比；開啟選單可直接輸入數字)。"
            ),
            Item::WebCompanion => tr!("啟用或切換 Web UI 監聽位址 (localhost / tailscale / 0.0.0.0)，可立即套用。"),
            Item::WebPort => tr!("Web UI HTTP/WebSocket 服務監聽的連接埠 (預設 7421)。"),
            Item::ListenAddr => tr!("daemon 開放遠端 TCP 連線的位址 (預設連接埠 7420，需 token)。重新啟動 daemon 後生效。"),
            Item::XHostAllowSpawn => tr!("允許已配對主機在允許清單中的專案直接建立 session；關閉時每次詢問。"),
            Item::XHostMaxPermission => tr!("遠端建立的 session 最高可用的權限；bypass 一律禁止。"),
            Item::XHostCurrentProject => tr!("將目前專案加入或移出跨主機允許清單。"),
            Item::XHostAllowedProjects => tr!("按 Enter 選取要從允許清單移除的專案。"),
            Item::XHostTrustedHosts => tr!("按 Enter 撤銷主機信任 (之後需重新配對)，或開關其完整控制權。"),
            Item::XHostPairFullControl => tr!("配對成功的主機可從 TUI 完整遙控本機；傳輸為明文，請僅在 LAN 或 VPN 上使用。"),
            Item::ListenAllowPublic => tr!("允許綁定非 loopback、非 Tailscale 的位址。傳輸為明文，僅限專用私有網路。"),
            Item::KeepAwake => tr!("有執行中 session 時防止系統進入休眠，確保長任務不中斷。"),
            Item::SandboxMode => tr!(
                "統一以 OS 沙箱 (Linux bwrap / macOS sandbox-exec) 包裝所有 agent，遮蔽 ~/.ssh 等敏感目錄；僅限全域設定，本機狀態：{status}。",
                status = sandbox_host_status()
            ),
            Item::SandboxNetwork => tr!("控制外層沙箱內是否允許連網 (預設開啟，雲端模型 API 需要網路；關閉會停用網路存取)。"),
            Item::Language => tr!("切換 TUI 顯示語言 (繁體中文 / English / 自動偵測)，變更立即生效。"),
            Item::Theme => tr!(
                "切換 TUI 主題 (全域限定)；上下瀏覽即時預覽，Enter 儲存，Esc 還原。"
            ),
        }
    }

    pub(crate) fn is_toggle(self) -> bool {
        matches!(
            self,
            Item::SpawnWorktree
                | Item::ReviewSpawnIfMissing
                | Item::ReviewGateMerge
                | Item::ReviewPreferDifferentAgent
                | Item::CollabInstructions
                | Item::InjectSkill
                | Item::TokenHints
                | Item::AutoResume
                | Item::AutoCompact
                | Item::AutoCompactMidTurn
                | Item::SharedCargoTarget
                | Item::KeepAwake
                | Item::ListenAllowPublic
                | Item::XHostAllowSpawn
                | Item::XHostPairFullControl
                | Item::XHostCurrentProject
                | Item::SandboxNetwork
        )
    }

    pub(crate) fn is_project_overridable(self) -> bool {
        !matches!(
            self,
            Item::SpawnWorktree
                | Item::SpawnConfirm
                | Item::SpawnMaxEffort
                | Item::AutoResume
                | Item::WebCompanion
                | Item::WebPort
                | Item::ListenAddr
                | Item::ListenAllowPublic
                | Item::KeepAwake
                | Item::XHostAllowSpawn
                | Item::XHostMaxPermission
                | Item::XHostPairFullControl
                | Item::XHostCurrentProject
                | Item::XHostAllowedProjects
                | Item::XHostTrustedHosts
                | Item::SandboxMode
                | Item::SandboxNetwork
                | Item::Language
                | Item::Theme
        )
    }

    pub(crate) fn is_project_overridden(self, s: &Settings) -> bool {
        let l = &s.local_cfg;
        let agent = l.agents.get(&s.agent);
        match self {
            Item::DefaultAgent => l.defaults.agent.is_some(),
            Item::DefaultRole => l.defaults.role.is_some(),
            Item::DefaultPermission => l.defaults.permission.is_some(),
            Item::WorkerOrder1 | Item::WorkerOrder2 | Item::WorkerOrder3 | Item::WorkerOrder4 => {
                !l.defaults.worker_order.is_empty()
            }
            Item::TargetAgent => false,
            Item::Model => agent.and_then(|a| a.model.as_ref()).is_some(),
            Item::Effort => agent.and_then(|a| a.effort.as_ref()).is_some(),
            Item::SharedCargoTarget => l.agent_spawn.shared_cargo_target.is_some(),
            Item::MergeStrategy => l.git.merge_strategy.is_some(),
            Item::ReviewMode => l.review.mode.is_some(),
            Item::ReviewSpawnIfMissing => l.review.spawn_if_missing.is_some(),
            Item::ReviewGateMerge => l.review.gate_merge.is_some(),
            Item::ReviewMaxRounds => l.review.max_rounds.is_some(),
            Item::ReviewerAgent => l
                .roles
                .get("reviewer")
                .and_then(|r| r.agent.as_ref())
                .is_some(),
            Item::ReviewerModel => l
                .roles
                .get("reviewer")
                .and_then(|r| r.model.as_ref())
                .is_some(),
            Item::ReviewPreferDifferentAgent => l.review.prefer_different_agent.is_some(),
            Item::CollabInstructions => l.collab.instructions.is_some(),
            Item::CollabDelegation => l.collab.delegation.is_some(),
            Item::InjectSkill => l.collab.inject_skill.is_some(),
            Item::TokenHints => l.collab.token_hints.is_some(),
            Item::AutoCompact => l.auto_compact.enabled.is_some(),
            Item::AutoCompactMidTurn => l.auto_compact.mid_turn.is_some(),
            Item::AutoCompactThreshold => l.auto_compact.threshold_percent.is_some(),
            Item::AutoCompactMaxTokens => l.auto_compact.max_tokens.is_some(),
            Item::SpawnWorktree
            | Item::SpawnConfirm
            | Item::SpawnMaxEffort
            | Item::AutoResume
            | Item::WebCompanion
            | Item::WebPort
            | Item::ListenAddr
            | Item::ListenAllowPublic
            | Item::KeepAwake
            | Item::SandboxMode
            | Item::SandboxNetwork
            | Item::Language
            | Item::XHostAllowSpawn
            | Item::XHostMaxPermission
            | Item::XHostPairFullControl
            | Item::XHostCurrentProject
            | Item::XHostAllowedProjects
            | Item::XHostTrustedHosts
            | Item::Theme => false,
        }
    }

    fn table_and_key(self, agent: &str) -> Option<(Vec<String>, &'static str)> {
        let (tbl, key): (&[&str], &str) = match self {
            Item::DefaultAgent => (&["defaults"], "agent"),
            Item::DefaultRole => (&["defaults"], "role"),
            Item::DefaultPermission => (&["defaults"], "permission"),
            Item::WorkerOrder1 | Item::WorkerOrder2 | Item::WorkerOrder3 | Item::WorkerOrder4 => {
                (&["defaults"], "worker_order")
            }
            Item::Model => (&["agents", agent], "model"),
            Item::Effort => (&["agents", agent], "effort"),
            Item::SpawnWorktree => (&["agent_spawn"], "worktree"),
            Item::SpawnConfirm => (&["agent_spawn"], "confirm"),
            Item::SpawnMaxEffort => (&["agent_spawn"], "max_effort"),
            Item::AutoResume => (&["agent_spawn"], "auto_resume"),
            Item::SharedCargoTarget => (&["agent_spawn"], "shared_cargo_target"),
            Item::MergeStrategy => (&["git"], "merge_strategy"),
            Item::ReviewMode => (&["review"], "mode"),
            Item::ReviewSpawnIfMissing => (&["review"], "spawn_if_missing"),
            Item::ReviewGateMerge => (&["review"], "gate_merge"),
            Item::ReviewMaxRounds => (&["review"], "max_rounds"),
            Item::ReviewerAgent => (&["roles", "reviewer"], "agent"),
            Item::ReviewerModel => (&["roles", "reviewer"], "model"),
            Item::ReviewPreferDifferentAgent => (&["review"], "prefer_different_agent"),
            Item::CollabInstructions => (&["collab"], "instructions"),
            Item::CollabDelegation => (&["collab"], "delegation"),
            Item::InjectSkill => (&["collab"], "inject_skill"),
            Item::TokenHints => (&["collab"], "token_hints"),
            Item::AutoCompact => (&["auto_compact"], "enabled"),
            Item::AutoCompactMidTurn => (&["auto_compact"], "mid_turn"),
            Item::AutoCompactThreshold => (&["auto_compact"], "threshold_percent"),
            Item::AutoCompactMaxTokens => (&["auto_compact"], "max_tokens"),
            Item::SandboxMode => (&["sandbox"], "mode"),
            Item::SandboxNetwork => (&["sandbox"], "allow_network"),
            Item::Language => (&["tui"], "language"),
            Item::Theme => (&["tui"], "theme"),
            Item::ListenAllowPublic => (&["listen"], "allow_public"),
            Item::TargetAgent
            | Item::WebCompanion
            | Item::WebPort
            | Item::ListenAddr
            | Item::KeepAwake
            | Item::XHostAllowSpawn
            | Item::XHostMaxPermission
            | Item::XHostPairFullControl
            | Item::XHostCurrentProject
            | Item::XHostAllowedProjects
            | Item::XHostTrustedHosts => {
                return None;
            }
        };
        Some((tbl.iter().map(|s| (*s).to_string()).collect(), key))
    }
}

impl Item {
    /// Rows whose values live in the daemon's `[cross_host]` state (T161).
    fn is_xhost(self) -> bool {
        matches!(
            self,
            Item::XHostAllowSpawn
                | Item::XHostMaxPermission
                | Item::XHostPairFullControl
                | Item::XHostCurrentProject
                | Item::XHostAllowedProjects
                | Item::XHostTrustedHosts
        )
    }

    /// Rows whose picker removes the chosen entry; never changed by Left/Right.
    fn is_removal_list(self) -> bool {
        matches!(self, Item::XHostAllowedProjects | Item::XHostTrustedHosts)
    }

    fn xhost_current(self, s: &Settings) -> String {
        let Some(status) = s.xhost.as_ref() else {
            return tr!("載入中…");
        };
        let summary = |v: &[String]| {
            if v.is_empty() {
                tr!("(無)")
            } else {
                format!("{}: {}", v.len(), v.join(", "))
            }
        };
        match self {
            Item::XHostAllowSpawn => on_off(status.allow_spawn),
            Item::XHostMaxPermission => status.max_spawn_permission.id().to_string(),
            Item::XHostPairFullControl => on_off(status.pair_full_control),
            Item::XHostCurrentProject => on_off(project_is_allowed(status, &s.xhost_project)),
            Item::XHostAllowedProjects => summary(&status.allow_projects),
            Item::XHostTrustedHosts => {
                let hosts: Vec<String> = status
                    .trusted_hosts
                    .iter()
                    .map(|h| {
                        if status.peers.iter().any(|p| p.full_control && p.host == *h) {
                            tr!("{host} (完整控制)", host = h)
                        } else {
                            h.clone()
                        }
                    })
                    .collect();
                summary(&hosts)
            }
            _ => String::new(),
        }
    }

    fn xhost_choices(self, s: &Settings) -> Vec<(String, String)> {
        let same = |v: &str| (v.to_string(), v.to_string());
        let removals = |v: &[String]| {
            v.iter()
                .map(|e| (e.clone(), tr!("移除 {entry}", entry = e)))
                .collect()
        };
        let Some(status) = s.xhost.as_ref() else {
            return Vec::new();
        };
        match self {
            Item::XHostAllowSpawn | Item::XHostPairFullControl | Item::XHostCurrentProject => {
                vec![same("on"), same("off")]
            }
            Item::XHostMaxPermission => vec![same("ask"), same("auto")],
            Item::XHostAllowedProjects => removals(&status.allow_projects),
            Item::XHostTrustedHosts => {
                let mut v: Vec<(String, String)> = removals(&status.trusted_hosts);
                v.extend(status.peers.iter().map(|p| {
                    let host = &p.host;
                    if p.full_control {
                        (
                            full_control_value(false, host),
                            tr!("收回 {host} 的完整控制權", host = host),
                        )
                    } else {
                        (
                            full_control_value(true, host),
                            tr!("授予 {host} 完整控制權", host = host),
                        )
                    }
                }));
                v
            }
            _ => Vec::new(),
        }
    }
}

/// Marks a trusted-hosts choice that toggles full control; a tab never occurs in a host name.
const FULL_CONTROL_PREFIX: &str = "full\t";

fn full_control_value(enabled: bool, host: &str) -> String {
    let state = if enabled { "on" } else { "off" };
    format!("{FULL_CONTROL_PREFIX}{state}\t{host}")
}

fn project_is_allowed(status: &XHostStatus, project: &str) -> bool {
    let norm = |p: &str| p.trim_end_matches('/').to_string();
    let want = norm(project);
    status.allow_projects.iter().any(|p| norm(p) == want)
}

/// Requests that apply `value` to a cross-host row.
fn xhost_requests(item: Item, s: &Settings, value: &str) -> Vec<Request> {
    let config = |config_op| Request::XHostConfig { config_op };
    let project = || s.xhost_project.clone();
    match item {
        Item::XHostAllowSpawn => vec![config(XHostConfigOp::SetAllowSpawn {
            enabled: value == "on",
        })],
        Item::XHostMaxPermission => {
            let permission = if value == "ask" {
                PermissionPolicy::Ask
            } else {
                PermissionPolicy::Auto
            };
            vec![config(XHostConfigOp::SetMaxSpawnPermission { permission })]
        }
        Item::XHostCurrentProject if value == "on" => {
            vec![config(XHostConfigOp::AllowProject { path: project() })]
        }
        Item::XHostCurrentProject => {
            vec![config(XHostConfigOp::DenyProject { path: project() })]
        }
        Item::XHostAllowedProjects => vec![config(XHostConfigOp::DenyProject {
            path: value.to_string(),
        })],
        Item::XHostPairFullControl => vec![config(XHostConfigOp::SetPairFullControl {
            enabled: value == "on",
        })],
        Item::XHostTrustedHosts if value.starts_with(FULL_CONTROL_PREFIX) => {
            let mut parts = value.split('\t').skip(1);
            let enabled = parts.next() == Some("on");
            parts.next().map_or_else(Vec::new, |host| {
                vec![config(XHostConfigOp::SetPeerFullControl {
                    host: host.to_string(),
                    enabled,
                })]
            })
        }
        Item::XHostTrustedHosts => vec![
            Request::XHostTrust {
                revoke: Some(value.to_string()),
            },
            config(XHostConfigOp::Status),
        ],
        _ => Vec::new(),
    }
}

fn model_choices_for(s: &Settings, agent_name: &str) -> Vec<(String, String)> {
    let mut v = vec![(String::new(), tr!("未設定 (agent 自己的預設)"))];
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
fn cycle(app: &mut App, writer: Option<&mut HostRouter>, dir: isize) {
    let (item, value) = {
        let Some(s) = app.settings.as_ref() else {
            return;
        };
        let Some(&item) = ITEMS.get(s.cursor) else {
            return;
        };
        let choices = item.choices(s);
        if choices.is_empty() || item.is_removal_list() {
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

/// Set the currently selected item to `value` and write to config.
fn apply_value(app: &mut App, writer: Option<&mut HostRouter>, value: String) {
    let item = app
        .settings
        .as_ref()
        .and_then(|s| ITEMS.get(s.cursor).copied());
    let Some(item) = item else {
        return;
    };
    if item.is_xhost() {
        let requests = app
            .settings
            .as_ref()
            .map(|s| xhost_requests(item, s, &value))
            .unwrap_or_default();
        let Some(writer) = writer else {
            app.status = tr!("尚未連線 daemon");
            return;
        };
        for req in requests {
            if let Err(e) = writer.send(&req) {
                app.status = tr!("寫入設定失敗：{e}", e = e);
                return;
            }
        }
        app.status = tr!("已送出跨主機設定變更");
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
    if matches!(s.scope, Scope::Project(_)) && !item.is_project_overridable() {
        app.status = tr!("此設定僅限全域 config.toml (請按 s 切換回全域)");
        return;
    }
    if item == Item::ReviewerModel && s.reviewer_agent().is_none() && !value.is_empty() {
        app.status = tr!("請先設定 Reviewer agent，再指定 Reviewer model");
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
        // Write config file and notify daemon; keep current state on failure.
        let _ = Config::set_toml(&path, &["web"], "enabled", enabled_val);
        let _ = Config::set_toml(&path, &["web"], "addr", addr_val);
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
    if item == Item::AutoCompactThreshold || item == Item::AutoCompactMaxTokens {
        let key = if item == Item::AutoCompactThreshold {
            "threshold_percent"
        } else {
            "max_tokens"
        };
        let cleaned = value.trim().replace([',', '_'], "");
        let val = if cleaned.is_empty() {
            None
        } else {
            let Ok(n) = cleaned.parse::<i64>() else {
                app.status = tr!("無效的數字：{value}", value = value);
                return;
            };
            if n < 0 {
                app.status = tr!("無效的數字：{value}", value = value);
                return;
            }
            Some(ertangle_daemon::config::TomlValue::Integer(n))
        };
        app.status = match Config::set_toml(&path, &["auto_compact"], key, val) {
            Ok(()) => {
                s.reload_configs();
                tr!("已儲存到 {path}", path = path.display())
            }
            Err(e) => tr!("寫入設定失敗：{e}", e = e),
        };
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
        // Write config file; keep current state on failure.
        let _ = Config::set_toml(&path, &["web"], "port", port_val);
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
        Item::ReviewerAgent => (&["roles", "reviewer"], "agent"),
        Item::ReviewerModel => (&["roles", "reviewer"], "model"),
        Item::ReviewPreferDifferentAgent => (&["review"], "prefer_different_agent"),
        Item::CollabInstructions => (&["collab"], "instructions"),
        Item::CollabDelegation => (&["collab"], "delegation"),
        Item::InjectSkill => (&["collab"], "inject_skill"),
        Item::TokenHints => (&["collab"], "token_hints"),
        Item::AutoResume => (&["agent_spawn"], "auto_resume"),
        Item::AutoCompact => (&["auto_compact"], "enabled"),
        Item::AutoCompactMidTurn => (&["auto_compact"], "mid_turn"),
        Item::AutoCompactThreshold | Item::AutoCompactMaxTokens => return,
        Item::SharedCargoTarget => (&["agent_spawn"], "shared_cargo_target"),
        Item::MergeStrategy => (&["git"], "merge_strategy"),
        Item::ListenAllowPublic => (&["listen"], "allow_public"),
        Item::WebCompanion | Item::WebPort | Item::ListenAddr | Item::KeepAwake => return,
        Item::XHostAllowSpawn
        | Item::XHostMaxPermission
        | Item::XHostPairFullControl
        | Item::XHostCurrentProject
        | Item::XHostAllowedProjects
        | Item::XHostTrustedHosts => return,
        Item::SandboxMode => (&["sandbox"], "mode"),
        Item::SandboxNetwork => (&["sandbox"], "allow_network"),
        Item::Language => (&["tui"], "language"),
        Item::Theme => return,
        Item::Model => (&["agents", ""], "model"),
        Item::Effort => (&["agents", ""], "effort"),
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
    let prev_reviewer_agent = (item == Item::ReviewerAgent).then(|| item.current(s));
    match Config::set_toml(&path, &tbl, key, toml_value) {
        Ok(()) => {
            if item == Item::ReviewerAgent {
                if prev_reviewer_agent.as_deref() != Some(value.as_str()) {
                    // Best-effort cleanup of stale reviewer model when agent changes.
                    let _ = Config::set_toml(&path, &["roles", "reviewer"], "model", None);
                }
                s.reload_configs();
                if !value.is_empty() {
                    s.fetch_models_for(&value);
                }
                app.status = tr!(
                    "已儲存到 {path} (新建立的 session 起生效)",
                    path = path.display()
                );
                return;
            }
            s.reload_configs();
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

    pub(crate) fn reload_configs(&mut self) {
        self.local_cfg = Config::load_file(&project_config_path(&self.project_root));
        self.cfg = match &self.scope {
            Scope::Global => Config::load_file(&self.global_path),
            Scope::Project(root) => Config::load(&crate::paths::config_dir(), root),
        };
        if let Some(ra) = self.reviewer_agent() {
            self.fetch_models_for(&ra);
        }
    }

    pub(crate) fn toggle_scope(&mut self) {
        self.scope = match self.scope {
            Scope::Global => Scope::Project(self.project_root.clone()),
            Scope::Project(_) => Scope::Global,
        };
        self.reload_configs();
    }

    /// Items currently shown in the value-picker list (according to filter text).
    pub(crate) fn sub_visible(&self) -> Vec<(String, String)> {
        let raw_filter = self.sub.as_ref().map(|s| s.filter.as_str()).unwrap_or("");
        let f = raw_filter.to_lowercase();
        let item = ITEMS.get(self.cursor).copied();
        let choices = item.map_or_else(Vec::new, |i| i.choices(self));
        let mut visible: Vec<(String, String)> = choices
            .into_iter()
            .filter(|(v, l)| {
                f.is_empty() || v.to_lowercase().contains(&f) || l.to_lowercase().contains(&f)
            })
            .collect();
        if item == Some(Item::AutoCompactMaxTokens) {
            let digits = raw_filter.trim().replace([',', '_'], "");
            if !digits.is_empty()
                && digits.parse::<u64>().is_ok()
                && !visible.iter().any(|(v, _)| v == &digits)
            {
                let label = tr!("自訂：{value}", value = digits);
                visible.push((digits, label));
            }
        }
        visible
    }
}

fn handle_sub_key(app: &mut App, writer: Option<&mut HostRouter>, key: KeyEvent) {
    let item = app
        .settings
        .as_ref()
        .and_then(|s| ITEMS.get(s.cursor).copied());
    let Some(item) = item else {
        return;
    };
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
            KeyCode::Enter => {
                let cursor = sub.cursor;
                let pick = s.sub_visible().get(cursor).map(|(v, _)| v.clone());
                s.sub = None;
                if let Some(v) = pick {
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
    let Some(&item) = ITEMS.get(s.cursor) else {
        return;
    };
    let cur = item.current(s);
    let cursor = item
        .choices(s)
        .iter()
        .position(|(v, _)| *v == cur)
        .unwrap_or(0);
    s.sub = Some(Sub {
        filter: String::new(),
        cursor,
    });
}

fn active_tab(cursor: usize) -> usize {
    ITEMS.get(cursor).map_or(0, |item| item.tab())
}

fn tab_indices(tab: usize) -> Vec<usize> {
    ITEMS
        .iter()
        .enumerate()
        .filter_map(|(i, item)| (item.tab() == tab).then_some(i))
        .collect()
}

fn move_in_tab(cursor: &mut usize, dir: isize) {
    let tab = active_tab(*cursor);
    let indices = tab_indices(tab);
    if indices.is_empty() {
        return;
    }
    let pos = indices.iter().position(|&i| i == *cursor).unwrap_or(0);
    let next = if dir > 0 {
        (pos + 1) % indices.len()
    } else {
        (pos + indices.len() - 1) % indices.len()
    };
    if let Some(&idx) = indices.get(next) {
        *cursor = idx;
    }
}

fn switch_tab(cursor: &mut usize, target_tab: usize) {
    let tab = target_tab % TAB_COUNT;
    if let Some(first) = tab_indices(tab).first().copied() {
        *cursor = first;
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
                move_in_tab(&mut s.cursor, 1);
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if let Some(s) = app.settings.as_mut() {
                move_in_tab(&mut s.cursor, -1);
            }
        }
        // Toggle switches directly; open a picker list for other items (lists are too long for Left/Right cycling).
        KeyCode::Char(' ') | KeyCode::Enter => {
            let item = app
                .settings
                .as_ref()
                .and_then(|s| ITEMS.get(s.cursor).copied());
            let toggle = item.is_some_and(|item| item.is_toggle());
            if toggle {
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
                let next = (active_tab(s.cursor) + 1) % TAB_COUNT;
                switch_tab(&mut s.cursor, next);
            }
        }
        KeyCode::BackTab => {
            if let Some(s) = app.settings.as_mut() {
                let prev = (active_tab(s.cursor) + TAB_COUNT - 1) % TAB_COUNT;
                switch_tab(&mut s.cursor, prev);
            }
        }
        KeyCode::Char(c @ '1'..='4') => {
            if let Some(s) = app.settings.as_mut() {
                let tab = (c as usize).saturating_sub('1' as usize);
                switch_tab(&mut s.cursor, tab);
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

fn clear_project_override(app: &mut App) {
    let Some(s) = app.settings.as_mut() else {
        return;
    };
    if !matches!(s.scope, Scope::Project(_)) {
        return;
    }
    let Some(&item) = ITEMS.get(s.cursor) else {
        return;
    };
    if !item.is_project_overridable() {
        app.status = tr!("此設定僅限全域 config.toml (請按 s 切換回全域)");
        return;
    }
    let Some((tbl, key)) = item.table_and_key(&s.agent) else {
        return;
    };
    let tbl_refs: Vec<&str> = tbl.iter().map(String::as_str).collect();
    let path = s.target_path();
    app.status = match Config::set_toml(&path, &tbl_refs, key, None) {
        Ok(()) => {
            s.reload_configs();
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
            local_cfg: Config::default(),
            cfg,
            saved_theme: crate::theme::Theme::default(),
            saved_theme_name: crate::theme::DEFAULT_THEME_NAME.to_string(),
            preview_theme: None,
            global_path: config_path(),
            xhost: None,
            xhost_project: "/tmp".into(),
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
            assert_eq!(item.tab(), 1);
            assert!(item.is_project_overridable());
            assert!(!item.is_project_overridden(&s));
        }
        s.local_cfg = Config::parse(toml).unwrap_or_default();
        assert!(Item::ReviewMaxRounds.is_project_overridden(&s));
        assert!(Item::ReviewMode.is_project_overridden(&s));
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
        let agent_idx = ITEMS.iter().position(|i| *i == Item::ReviewerAgent);
        let model_idx = ITEMS.iter().position(|i| *i == Item::ReviewerModel);
        assert!(max_rounds_idx.is_some());
        assert_eq!(agent_idx, max_rounds_idx.map(|i| i + 1));
        assert_eq!(model_idx, max_rounds_idx.map(|i| i + 2));

        for item in [Item::ReviewerAgent, Item::ReviewerModel] {
            assert_eq!(item.tab(), 1);
            assert!(!item.is_toggle());
            assert!(item.is_project_overridable());
            assert!(!item.is_project_overridden(&s));
            assert_eq!(item.current(&s), "");
        }
        assert_eq!(s.reviewer_agent(), None);
        assert_eq!(Item::ReviewerModel.label(&s), "Reviewer model");
        let unset_model_choices = Item::ReviewerModel.choices(&s);
        assert_eq!(unset_model_choices.len(), 1);
        assert_eq!(
            unset_model_choices.first().map(|(v, _)| v.as_str()),
            Some("")
        );

        let toml = "[roles.reviewer]\nagent = \"claude\"\nmodel = \"sonnet\"\n";
        s.cfg = Config::parse(toml).unwrap_or_default();
        assert_eq!(s.reviewer_agent().as_deref(), Some("claude"));
        assert_eq!(Item::ReviewerAgent.current(&s), "claude");
        assert_eq!(Item::ReviewerModel.current(&s), "sonnet");
        assert_eq!(Item::ReviewerModel.label(&s), "Reviewer model (claude)");
        let claude_choices = Item::ReviewerModel.choices(&s);
        assert!(claude_choices.len() > 1);
        assert!(claude_choices.iter().any(|(v, _)| v == "sonnet"));

        s.local_cfg = Config::parse(toml).unwrap_or_default();
        assert!(Item::ReviewerAgent.is_project_overridden(&s));
        assert!(Item::ReviewerModel.is_project_overridden(&s));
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
            s.cursor = item_idx(Item::ReviewerModel);
        }
        apply_value(&mut app, None, "sonnet".into());
        assert!(app.status.contains("Reviewer agent"));
        let proj_path = project_config_path(&dir);
        assert!(!proj_path.exists());

        // Setting ReviewerAgent writes [roles.reviewer] agent.
        if let Some(s) = app.settings.as_mut() {
            s.cursor = item_idx(Item::ReviewerAgent);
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
            s.cursor = item_idx(Item::ReviewerModel);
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
            s.cursor = item_idx(Item::ReviewerAgent);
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
            s.cursor = item_idx(Item::ReviewerAgent);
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
        let model_idx = ITEMS.iter().position(|i| *i == Item::ReviewerModel);
        let pref_idx = ITEMS
            .iter()
            .position(|i| *i == Item::ReviewPreferDifferentAgent);
        assert_eq!(pref_idx, model_idx.map(|i| i + 1));

        assert_eq!(Item::ReviewPreferDifferentAgent.tab(), 1);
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

    fn xhost_settings() -> Settings {
        let mut s = settings_with(None);
        s.xhost_project = "/srv/api/".into();
        s.xhost = Some(XHostStatus {
            allow_spawn: true,
            max_spawn_permission: PermissionPolicy::Ask,
            allow_projects: vec!["/srv/api".into()],
            trusted_hosts: vec!["gpu".into(), "nas".into()],
            ..Default::default()
        });
        s
    }

    #[test]
    fn cross_host_rows_reflect_daemon_status() {
        let s = xhost_settings();
        assert_eq!(Item::XHostAllowSpawn.current(&s), "on");
        assert_eq!(Item::XHostMaxPermission.current(&s), "ask");
        assert_eq!(Item::XHostCurrentProject.current(&s), "on");
        assert_eq!(Item::XHostAllowedProjects.current(&s), "1: /srv/api");
        assert_eq!(Item::XHostTrustedHosts.current(&s), "2: gpu, nas");
        let values: Vec<_> = Item::XHostTrustedHosts
            .choices(&s)
            .into_iter()
            .map(|(v, _)| v)
            .collect();
        assert_eq!(
            values,
            ["gpu", "nas"],
            "the summary is not a removable entry"
        );
        assert_eq!(Item::XHostMaxPermission.choices(&s).len(), 2);
        assert!(!Item::XHostAllowSpawn.is_project_overridable());
        assert_eq!(Item::XHostAllowSpawn.tab(), 3);
    }

    #[test]
    fn cross_host_full_control_switches() {
        let mut s = xhost_settings();
        if let Some(status) = s.xhost.as_mut() {
            status.pair_full_control = true;
            status.peers = vec![
                XHostPeerStatus {
                    host: "gpu".into(),
                    full_control: true,
                },
                XHostPeerStatus {
                    host: "nas".into(),
                    full_control: false,
                },
            ];
        }
        assert_eq!(Item::XHostPairFullControl.current(&s), "on");
        assert!(Item::XHostTrustedHosts.current(&s).contains("gpu ("));
        let toggles: Vec<_> = Item::XHostTrustedHosts
            .choices(&s)
            .into_iter()
            .map(|(v, _)| v)
            .filter(|v| v.starts_with(FULL_CONTROL_PREFIX))
            .collect();
        assert_eq!(
            toggles,
            [
                full_control_value(false, "gpu"),
                full_control_value(true, "nas")
            ]
        );
        assert!(matches!(
            xhost_requests(Item::XHostTrustedHosts, &s, &toggles[1]).as_slice(),
            [Request::XHostConfig {
                config_op: XHostConfigOp::SetPeerFullControl { host, enabled: true }
            }] if host == "nas"
        ));
        assert!(matches!(
            xhost_requests(Item::XHostPairFullControl, &s, "off").as_slice(),
            [Request::XHostConfig {
                config_op: XHostConfigOp::SetPairFullControl { enabled: false }
            }]
        ));
    }

    #[test]
    fn cross_host_rows_are_inert_before_status_arrives() {
        let s = settings_with(None);
        assert!(Item::XHostAllowSpawn.choices(&s).is_empty());
        assert!(Item::XHostTrustedHosts.choices(&s).is_empty());
    }

    #[test]
    fn cross_host_changes_become_daemon_requests() {
        let s = xhost_settings();
        let ops = |item, value| {
            xhost_requests(item, &s, value)
                .iter()
                .map(|r| serde_json::to_string(r).unwrap_or_default())
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert!(ops(Item::XHostAllowSpawn, "off").contains("set_allow_spawn"));
        assert!(ops(Item::XHostCurrentProject, "off").contains("deny_project"));
        assert!(ops(Item::XHostCurrentProject, "on").contains("allow_project"));
        assert!(ops(Item::XHostAllowedProjects, "/srv/api").contains("deny_project"));
        let revoke = ops(Item::XHostTrustedHosts, "gpu");
        assert!(revoke.contains("\"revoke\":\"gpu\"") && revoke.contains("status"));
    }
}
