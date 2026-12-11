//! TUI state model, layout modes, and screen cache.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use tr::tr;

use ertangle_core::{
    now_millis, AgentKind, BusMessage, PermissionPolicy, Role, SessionId, State, Target,
    WorktreeInfo,
};
use ertangle_protocol::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::diff::{build_gutter, diff_stat, parse_files, rebuild_visible_diff, DiffFile};

/// Return the thought text of a transcript line for both the new `⋯ ` prefix and the
/// legacy `💭 ` prefix used by older logs.
pub(crate) fn strip_thought_prefix(line: &str) -> Option<&str> {
    line.strip_prefix("⋯ ").or_else(|| line.strip_prefix("💭 "))
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub(crate) enum Mode {
    Normal,
    Prompt,
    Spawn,
    Message,
    /// M3: leave a review comment on the selected diff line and send it back to the agent.
    Review,
    /// M4: command palette (`/` or `Ctrl-P`).
    Command,
    /// M4: quick-jump to any session (`Ctrl-K`).
    Jump,
    /// Space menu (which-key).
    Menu,
    /// Help panel.
    Help,
    /// List picker (agent / model for spawn).
    Pick,
    /// Search in transcript or diff (`f` or `:find`).
    Search,
    /// Settings panel (`:settings`).
    Settings,
    /// Web UI QR Code popup.
    Qr,
    /// `:quota` overlay.
    Quota,
    /// Background processes and subagent monitor overlay (`:ps` or `Space s p`).
    Ps,
    /// Remote host connection manager (`:remotes`).
    Remotes,
    /// Typing the pairing code shown on a remote host (`:xhost pair`).
    PairCode,
}

/// Maximum time to wait for a newly spawned session before clearing `pending_spawn`.
pub(crate) const PENDING_SPAWN_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug)]
pub(crate) struct PendingSpawn {
    pub(crate) host: String,
    /// Expected agent kind for fallback `SessionStarted` matching when `SessionStarted` arrives
    /// before `Frame::Ok`; `None` when a playbook member has no explicit kind.
    pub(crate) kind: Option<AgentKind>,
    pub(crate) since: std::time::Instant,
}

impl PendingSpawn {
    pub(crate) fn new(host: impl Into<String>, kind: Option<AgentKind>) -> Self {
        Self {
            host: host.into(),
            kind,
            since: std::time::Instant::now(),
        }
    }

    pub(crate) fn is_expired(&self) -> bool {
        self.since.elapsed() >= PENDING_SPAWN_TIMEOUT
    }
}

#[derive(Clone, Debug)]
pub(crate) struct QrModal {
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) qr_lines: Vec<String>,
    pub(crate) copied: bool,
    /// Set for one-time pairing links: when it was issued (for the countdown) and the
    /// project scope to reuse when `r` issues a fresh link.
    pub(crate) pairing: Option<QrPairing>,
}

#[derive(Clone, Debug)]
pub(crate) struct QrPairing {
    pub(crate) issued_at: std::time::Instant,
    pub(crate) project: Option<String>,
}

impl QrPairing {
    /// Remaining validity, or `None` once the link has expired.
    pub(crate) fn remaining(&self) -> Option<std::time::Duration> {
        std::time::Duration::from_millis(ertangle_daemon::WEB_PAIR_TTL_MS)
            .checked_sub(self.issued_at.elapsed())
            .filter(|d| !d.is_zero())
    }
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub(crate) enum CenterView {
    Transcript,
    Diff,
    Worktrees,
    /// T18: status-grouped task list.
    Tasks,
    /// Show mini transcripts for up to 4 sessions at once.
    Grid,
    /// T76: session flow dashboard (node board and message edges).
    Flow,
}

/// Multi-host left sidebar mode.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum SidebarMode {
    /// Unified Scope (A+C): top Scope box + flat or logical-project-grouped sessions.
    #[default]
    Scope,
    /// HostTree (B): full topology `Host -> Project -> Session` without Scope box or filters.
    HostTree,
}

impl SidebarMode {
    pub(crate) fn toggle(self) -> Self {
        match self {
            Self::Scope => Self::HostTree,
            Self::HostTree => Self::Scope,
        }
    }

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Scope => "scope",
            Self::HostTree => "hosts",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "scope" => Some(Self::Scope),
            "hosts" | "host" | "host-tree" | "host_tree" => Some(Self::HostTree),
            _ => None,
        }
    }
}

/// Whether `event` can add, remove, rename, or change the live/ended status of a session
/// in the sidebar list. Streaming `Output` / `ToolCall` / `Cost` events return `false` so
/// they never trigger `visible_sessions()` rebuilds or selection/host resyncs.
fn event_changes_session_list(event: &ertangle_core::Event) -> bool {
    matches!(
        event,
        ertangle_core::Event::Snapshot { .. }
            | ertangle_core::Event::SessionStarted { .. }
            | ertangle_core::Event::SessionStatus { .. }
            | ertangle_core::Event::SessionLimited { .. }
            | ertangle_core::Event::SessionRemoved { .. }
            | ertangle_core::Event::SessionLabel { .. }
            | ertangle_core::Event::SessionExited { .. }
            | ertangle_core::Event::SessionHandedOff { .. }
            | ertangle_core::Event::ArchivePruned { .. }
            | ertangle_core::Event::RemoteWorkers { .. }
    )
}

/// Unique identifier for a project on a specific host.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub(crate) struct ProjectKey {
    pub(crate) host: String,
    pub(crate) root: String,
}

/// Aggregated logical project summary across all hosts (for `p` picker in multi-host mode).
#[derive(Clone, Debug)]
pub(crate) struct LogicalProjectEntry {
    pub(crate) name: String,
    pub(crate) hosts: Vec<String>,
    pub(crate) live: usize,
    pub(crate) total: usize,
    pub(crate) latest_ms: u64,
    pub(crate) local_root: Option<String>,
}

/// Resolve `(host, root)` to a logical project name using `project_map` first,
/// falling back to the directory basename (`project_name(root, &[])`).
pub(crate) fn resolve_logical_project(
    host: &str,
    root: &str,
    project_map: &BTreeMap<String, BTreeMap<String, String>>,
) -> String {
    if root.is_empty() {
        return String::new();
    }
    if host == "local" {
        if let Some((logical, _)) = project_map
            .iter()
            .find(|(_, hosts)| hosts.get("local").is_some_and(|r| r == root))
        {
            return logical.clone();
        }
        let base = project_name(root, &[]);
        if project_map.contains_key(&base) {
            return base;
        }
        return base;
    }
    if let Some((logical, _)) = project_map
        .iter()
        .find(|(_, hosts)| hosts.get(host).is_some_and(|r| r == root))
    {
        return logical.clone();
    }
    project_name(root, &[])
}

/// Keyboard focus target for sidebar collapsible rows.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum SidebarFocus {
    /// "▸ Ended (N)" fold row.
    EndedFold,
    /// Per-host ended sub-fold in multi-host HostTree mode; index into `App::hosts` key order.
    EndedHost(usize),
    /// Compact project/scope switcher at the top of the sidebar (Enter opens project picker).
    ProjectSwitcher,
    /// Host stub row in the multi-host HostTree sidebar; index into `App::hosts` key order.
    HostHeader(usize),
    /// Project group header in the multi-host HostTree sidebar.
    ProjectHeader(ProjectKey),
    /// Logical project group header in the multi-host Scope sidebar.
    LogicalProjectHeader(String),
}

/// One row of the grouped sidebar (multi-host mode only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SidebarRow {
    /// Collapsible host header (HostTree mode); index into `App::hosts` key order.
    Host(usize),
    /// Collapsible per-host project header (HostTree mode).
    Project(ProjectKey),
    /// Collapsible cross-host logical project header (Scope mode with `project_scope == None`).
    LogicalProject(String),
    /// Session at this index of `App::visible_sessions()`.
    Session(usize),
    /// The "Ended (N)" fold header.
    EndedFold,
    /// Per-host sub-fold under "Ended (N)" (HostTree mode); index into `App::hosts` key order.
    EndedHost(usize),
}

/// Main area layout mode.
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub(crate) enum LayoutMode {
    /// Three columns: Sessions / Center / Project (Bus can temporarily swap into the right column via `:bus`).
    Three,
    /// Two columns: Sessions / Center (Bus hidden).
    Two,
    /// Top session tab bar; center occupies the full width.
    Tabs,
}

impl LayoutMode {
    pub(crate) fn next(self) -> Self {
        match self {
            LayoutMode::Three => LayoutMode::Two,
            LayoutMode::Two => LayoutMode::Tabs,
            LayoutMode::Tabs => LayoutMode::Three,
        }
    }

    pub(crate) fn id(self) -> &'static str {
        match self {
            LayoutMode::Three => "three",
            LayoutMode::Two => "two",
            LayoutMode::Tabs => "tabs",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "three" | "3" => Some(LayoutMode::Three),
            "two" | "2" => Some(LayoutMode::Two),
            "tabs" | "tab" => Some(LayoutMode::Tabs),
            _ => None,
        }
    }
}

/// Auto-downgrade for narrow terminals: switch to a more compact layout when width cannot fit the chosen one.
/// `Tabs` is an explicit user choice and is never altered.
pub(crate) fn effective_layout(mode: LayoutMode, width: u16) -> LayoutMode {
    match mode {
        LayoutMode::Three if width >= 84 => LayoutMode::Three,
        LayoutMode::Three | LayoutMode::Two if width >= 64 => LayoutMode::Two,
        LayoutMode::Three | LayoutMode::Two => LayoutMode::Tabs,
        LayoutMode::Tabs => LayoutMode::Tabs,
    }
}

/// Minimum transcript rebuild interval during streaming; other changes (session/width/mode) rebuild immediately.
pub(crate) const MD_REBUILD_INTERVAL: Duration = Duration::from_millis(120);

/// Display duration for the "Press i or Enter first" hint.
pub(crate) const INPUT_NUDGE_DURATION: Duration = Duration::from_millis(1800);

/// Transcript fingerprint: streaming appends change the last line or line count; cap truncation changes the first line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) struct TranscriptStamp {
    pub(crate) len: usize,
    pub(crate) front_len: usize,
    pub(crate) front_hash: u64,
    pub(crate) back_len: usize,
    pub(crate) back_hash: u64,
}

/// Transcript render cache: holds a rendered stable prefix and a dynamically recomputed tail.
pub(crate) struct MdCache {
    pub(crate) session: SessionId,
    pub(crate) stamp: TranscriptStamp,
    pub(crate) raw: bool,
    pub(crate) width: u16,
    pub(crate) filter: TranscriptFilter,
    pub(crate) lines: Vec<Line<'static>>,
    pub(crate) links: Vec<crate::markdown::LinkTarget>,
    /// Number of raw transcript lines covered by the stable prefix.
    pub(crate) prefix_raw_len: usize,
    /// Number of rendered lines produced by the stable prefix.
    pub(crate) prefix_lines_count: usize,
    /// Number of links produced by the stable prefix.
    pub(crate) prefix_links_count: usize,
    /// Length and hash of the first and last lines of the stable prefix (to detect cap truncation or mid-buffer edits).
    pub(crate) prefix_front_hash: u64,
    pub(crate) prefix_front_len: usize,
    pub(crate) prefix_last_hash: u64,
    pub(crate) prefix_last_len: usize,
}

/// State and data snapshot for a single host.
#[derive(Debug, Clone)]
pub(crate) struct HostData {
    #[expect(dead_code, reason = "保留供偵錯與未來主機狀態顯示使用之欄位")]
    pub(crate) name: String,
    /// Token supplied through `:remotes` for a temporary host (kept so an edit can reuse it).
    pub(crate) token: Option<String>,
    pub(crate) state: State,
    pub(crate) status: crate::hosts::HostStatus,
    pub(crate) daemon_epoch: Option<String>,
    pub(crate) diff_session: Option<SessionId>,
    pub(crate) diff_raw_lines: Vec<String>,
    pub(crate) diff_files: Vec<DiffFile>,
    pub(crate) diff_collapsed: BTreeSet<String>,
    pub(crate) diff_lines: Vec<String>,
    pub(crate) diff_cursor: usize,
    pub(crate) diff_gutter: Vec<(Option<u64>, Option<u64>)>,
    pub(crate) diff_added: usize,
    pub(crate) diff_removed: usize,
    pub(crate) worktrees: Vec<WorktreeInfo>,
    /// `host:port` for remote hosts (`None` for the local daemon).
    pub(crate) addr: Option<String>,
    /// Reason of the most recent failed connection attempt.
    pub(crate) last_error: Option<String>,
    /// When the connection thread will try again after a failure.
    pub(crate) next_retry: Option<std::time::Instant>,
}

impl HostData {
    pub(crate) fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            token: None,
            state: State::default(),
            status: crate::hosts::HostStatus::Disconnected,
            daemon_epoch: None,
            diff_session: None,
            diff_raw_lines: Vec::new(),
            diff_files: Vec::new(),
            diff_collapsed: BTreeSet::new(),
            diff_lines: Vec::new(),
            diff_cursor: 0,
            diff_gutter: Vec::new(),
            diff_added: 0,
            diff_removed: 0,
            worktrees: Vec::new(),
            addr: None,
            last_error: None,
            next_retry: None,
        }
    }

    /// A remote host entry at `addr`, connecting (`auto_connect`) or idle.
    pub(crate) fn remote(name: &str, addr: &str, connecting: bool) -> Self {
        let mut h = Self::new(name);
        h.addr = Some(addr.to_string());
        if connecting {
            h.status = crate::hosts::HostStatus::Reconnecting(tr!("連線中"));
        }
        h
    }
}

/// Cached rendered lines for a single Grid view pane.
#[derive(Clone)]
pub(crate) struct GridCellCache {
    pub(crate) stamp: TranscriptStamp,
    pub(crate) width: usize,
    pub(crate) raw: bool,
    pub(crate) filter: TranscriptFilter,
    pub(crate) active_tools_len: usize,
    pub(crate) lines: Vec<ratatui::text::Line<'static>>,
}

/// Default question picker arm delay: long enough to swallow an IME commit burst,
/// short enough that a deliberate answer is not noticeably delayed.
pub(crate) const QUESTION_ARM_DELAY: std::time::Duration = std::time::Duration::from_millis(300);

/// A live session that another host spawned here. It is always listed: its project (often a
/// scratch directory) is rarely the one being viewed, yet it runs on this machine.
pub(crate) fn spawned_from_another_host(s: &ertangle_core::Session) -> bool {
    s.status.is_live() && s.remote_parent.is_some()
}

pub(crate) struct App {
    /// Active semantic color theme (T159).
    pub(crate) theme: crate::theme::Theme,
    /// Name of the active theme (used by `:theme` and settings).
    pub(crate) theme_name: String,
    /// `[tui.theme_colors]` overrides applied on top of every selected theme.
    pub(crate) theme_overrides: BTreeMap<String, String>,
    pub(crate) state: State,
    /// Multi-host state snapshots (keyed by host name).
    pub(crate) hosts: BTreeMap<String, HostData>,
    /// Currently active/focused host name (default "local").
    pub(crate) active_host: String,
    /// Host filter: `None` shows all hosts, `Some(h)` shows only that host.
    pub(crate) host_filter: Option<String>,
    pub(crate) selected: usize,
    pub(crate) view: CenterView,
    pub(crate) mode: Mode,
    pub(crate) input: String,
    /// Input cursor position (in Unicode chars, 0 = start).
    pub(crate) input_cursor: usize,
    pub(crate) status: String,
    pub(crate) spawn_worktree: bool,
    /// Role for spawned session (worker / coordinator / reviewer); defaults to worker.
    pub(crate) spawn_role: Role,
    /// Permission policy for spawned session; `None` falls back to config.toml.
    pub(crate) spawn_permission: Option<PermissionPolicy>,
    pub(crate) spawn_bypass_armed: bool,
    /// `(agent, model)` chosen from picker; input in Spawn mode is just the prompt.
    pub(crate) spawn_target: Option<(AgentKind, Option<String>)>,
    /// Host the pending spawn (`n` / `:spawn`) targets, captured when the spawn flow starts.
    pub(crate) spawn_host: Option<String>,
    /// Working directory captured when `n` is pressed on a project header.
    pub(crate) spawn_cwd: Option<String>,
    /// `[remotes.<name>].default_cwd` per remote host (global config only).
    pub(crate) remote_default_cwds: BTreeMap<String, String>,
    pub(crate) spawn_effort: Option<String>,
    /// Prompt draft preserved while picking create-new or resume from `NoSessionPrompt` (T96).
    pub(crate) pending_prompt_draft: Option<(String, Vec<ertangle_core::Attachment>)>,
    /// Pre-extracted attachments carried into `Mode::Spawn` from `NoSessionPrompt` (T96).
    pub(crate) pending_spawn_attachments: Vec<ertangle_core::Attachment>,
    pub(crate) help_scroll: usize,
    /// Active help category tab: `0` is "All", `n` maps to `HELP[n - 1]`.
    pub(crate) help_tab: usize,
    /// Live filter query for the help overlay.
    pub(crate) help_search: String,
    /// Whether the help search input is focused.
    pub(crate) help_searching: bool,
    pub(crate) file_preview: Option<crate::preview::FilePreview>,
    pub(crate) settings: Option<crate::settings::Settings>,
    /// Source session when picker is used for handoff.
    pub(crate) handoff_from: Option<SessionId>,
    /// `@` file suggestions: previous query and selected index.
    pub(crate) at_sel: (String, usize),
    /// Effort variants for the chosen model (Antigravity: effort is a model id suffix).
    pub(crate) spawn_variants: Vec<String>,
    /// Current path in the Space menu.
    pub(crate) menu_path: Vec<char>,
    pub(crate) picker: Option<crate::menu::Picker>,
    /// Question ids dismissed (Esc) or answered by the user; will not auto-reopen picker.
    pub(crate) dismissed_questions: std::collections::HashSet<String>,
    /// Cross-host settings and pairing state (`:xhost`, T161).
    pub(crate) xhost: crate::xhost::XHostUi,
    /// Delay after a question picker shows a question before answer keys are accepted.
    pub(crate) question_arm_delay: std::time::Duration,
    /// M3: currently displayed worktree diff content and cursor line.
    pub(crate) diff_session: Option<SessionId>,
    pub(crate) diff_raw_lines: Vec<String>,
    pub(crate) diff_files: Vec<DiffFile>,
    pub(crate) diff_collapsed: BTreeSet<String>,
    pub(crate) diff_discard_armed: Option<(SessionId, String, Option<String>)>,
    pub(crate) diff_lines: Vec<String>,
    pub(crate) diff_cursor: usize,
    /// `(old_line, new_line)` gutter for each diff line.
    pub(crate) diff_gutter: Vec<(Option<u64>, Option<u64>)>,
    pub(crate) diff_added: usize,
    pub(crate) diff_removed: usize,
    /// M3: snapshot of managed worktrees.
    pub(crate) worktrees: Vec<WorktreeInfo>,
    /// Transcript scroll position (rendered line index); `None` = follow latest output.
    pub(crate) transcript_scroll: Option<usize>,
    /// Visible lines and total lines from the last draw (for paging and scrollbar).
    pub(crate) transcript_viewport: usize,
    pub(crate) transcript_total: usize,
    /// Whether to show transcript as raw text (without Markdown rendering).
    pub(crate) raw_md: bool,
    /// Whether to show agent thought lines (`💭`). Hidden by default to avoid long thoughts slowing rendering.
    pub(crate) show_thoughts: bool,
    /// Expand every tool call; by default consecutive tool lines are collapsed into one.
    pub(crate) show_tools: bool,
    /// Expand long prompts and shell output; by default they fold into a one-line summary.
    pub(crate) show_long: bool,
    /// Connection to daemon was lost (e.g. another TUI ran shutdown).
    pub(crate) disconnected: bool,
    /// Daemon startup generation id (epoch), checked on reconnect.
    pub(crate) daemon_epoch: Option<String>,
    /// Active project directory; single source for home_project, scope_here, and new session cwd.
    pub(crate) active_project: std::path::PathBuf,
    /// Project root of the active project (git toplevel, otherwise cwd).
    pub(crate) home_project: String,
    /// List only sessions belonging to `home_project` (single-host) or `project_scope.is_some()`.
    pub(crate) scope_here: bool,
    /// Logical project scope across hosts (`None` = all projects).
    pub(crate) project_scope: Option<String>,
    /// Multi-host sidebar display mode (`Scope` or `HostTree`).
    pub(crate) sidebar_mode: SidebarMode,
    /// Whether the bottom "ended" group of the session sidebar is expanded (collapsed by default).
    pub(crate) show_ended: bool,
    /// Inner width of the input box (updated by draw), used for vertical cursor row calculation.
    pub(crate) input_inner_w: usize,
    pub(crate) prompt_history: crate::history::History,
    pub(crate) command_history: crate::history::History,
    pub(crate) md_cache: Option<MdCache>,
    /// Last transcript rebuild timestamp; used for throttling during streaming (see `MD_REBUILD_INTERVAL`).
    pub(crate) last_rebuild: std::time::Instant,
    /// Rebuild deferred due to throttling; needs redraw on the next loop iteration.
    pub(crate) rebuild_pending: bool,
    /// Input box rect from the last draw (for mouse clicks and drag selection/copy).
    pub(crate) input_area: Rect,
    /// Mouse selection range in the input box (`(anchor, current)` in char indices, inclusive-exclusive).
    pub(crate) input_sel: Option<(usize, usize)>,
    /// Timestamp recorded when typing in `Normal` mode; used to hint entering input mode.
    pub(crate) input_nudge: Option<std::time::Instant>,
    /// Projects list rect from the last draw (for mouse clicks).
    pub(crate) projects_area: Rect,
    /// Picker (`Mode::Pick`) popup rect from the last draw (for mouse hit testing).
    pub(crate) picker_area: Rect,
    /// Screen y-coordinate of the first visible row in the picker list.
    pub(crate) picker_list_y: u16,
    /// Index in `visible_items` corresponding to the first visible row in the picker list.
    pub(crate) picker_list_start: usize,
    /// Number of currently visible rows in the picker list.
    pub(crate) picker_list_rows: usize,
    /// Recently opened project root directories (newest first, for sorting the `Projects` panel).
    pub(crate) recent_projects: Vec<String>,
    /// Project roots removed from the project picker (`[tui].hidden_projects` plus in-session removals);
    /// hidden from project lists unless they have live sessions.
    pub(crate) hidden_projects: Vec<String>,
    /// Global config file that project removal / registration is persisted to.
    pub(crate) global_config_path: std::path::PathBuf,
    /// Startup project root awaiting the "unknown directory" check after the first local
    /// snapshot; `None` when `--project` was passed or the check already ran.
    pub(crate) startup_project_check: Option<String>,
    /// Sessions list rect from the last draw (for mouse clicks).
    pub(crate) sessions_area: Rect,
    /// Current scroll start index of the Sessions list (added to mouse click offset).
    pub(crate) sessions_offset: usize,
    /// Transcript rect, scroll offset, and inner width from the last draw (for mouse selection).
    pub(crate) transcript_area: Rect,
    pub(crate) transcript_offset: usize,
    pub(crate) transcript_inner_w: usize,
    /// Mouse drag selection range: `((start_row, start_col), (cur_row, cur_col))`,
    /// where row is the rendered absolute line index and col is the display column.
    pub(crate) selection: Option<((usize, usize), (usize, usize))>,
    /// Whether mouse capture is enabled (on by default for in-app drag selection; `F2` disables for native terminal selection).
    pub(crate) mouse_capture: bool,
    /// User-selected layout mode (runtime only; persisted once T11 config.toml is done).
    pub(crate) layout: LayoutMode,
    /// Layout actually applied on the last draw (may differ from `layout` due to adaptive narrowing).
    pub(crate) rendered_layout: LayoutMode,
    /// Whether layout is explicitly pinned (via config or user toggle, T85).
    pub(crate) layout_pinned: bool,
    /// Keyboard focus for sidebar collapsible rows (`None` means normal session selection).
    pub(crate) sidebar_focus: Option<SidebarFocus>,
    /// Hosts whose sidebar group is folded (multi-host mode only).
    pub(crate) collapsed_hosts: BTreeSet<String>,
    /// Projects whose sidebar group is folded (multi-host HostTree mode only).
    pub(crate) collapsed_projects: BTreeSet<ProjectKey>,
    /// Logical projects whose sidebar group is folded (multi-host Scope mode only).
    pub(crate) collapsed_logical_projects: BTreeSet<String>,
    /// Clickable host pill rects in the top header (`(rect, host_name)`).
    pub(crate) header_host_areas: Vec<(Rect, String)>,
    /// Hosts whose ended sub-fold is folded (multi-host mode only).
    pub(crate) collapsed_ended_hosts: BTreeSet<String>,
    /// Hosts the user folded/unfolded by hand; offline auto-collapse leaves them alone.
    pub(crate) host_fold_explicit: BTreeSet<String>,
    /// `:remotes` panel state (present only during `Mode::Remotes`).
    pub(crate) remotes_panel: Option<crate::remotes::RemotesPanel>,
    /// Host lifecycle actions queued by the UI for the event loop to execute.
    pub(crate) host_requests: Vec<crate::remotes::HostRequest>,
    /// Whether to temporarily show Bus as an overlay when the Bus column is hidden.
    pub(crate) bus_overlay: bool,
    /// Show Bus in the right column of the 3-column layout (otherwise show Project).
    pub(crate) right_bus: bool,
    /// Whether Bus was visible on the last draw, and how many messages were seen (for unread count).
    pub(crate) bus_visible: bool,
    pub(crate) bus_seen: usize,
    /// Mark existing history as read on initial snapshot to avoid showing many unreads on startup.
    pub(crate) bus_baselined: bool,
    /// Rect and session index for each tab in Tabs mode (for mouse clicks).
    pub(crate) tab_areas: Vec<(Rect, usize)>,
    /// Rect and category tab index for the Help overlay (for mouse clicks).
    pub(crate) help_tab_areas: Vec<(Rect, usize)>,
    /// Grid view cell rectangles and corresponding session IDs for mouse selection.
    pub(crate) grid_areas: Vec<(Rect, SessionId)>,
    /// Per-pane transcript render cache for Grid view.
    pub(crate) grid_cache: std::collections::HashMap<SessionId, GridCellCache>,
    /// Pending external editor launch from Diff view: `(file_path, optional_line)` (T106).
    pub(crate) pending_editor: Option<(std::path::PathBuf, Option<usize>)>,
    /// Pending foreground command (`:login` / `:shell` / `:interactive`) run with the TUI suspended (T141).
    pub(crate) pending_interactive: Option<crate::passthrough::InteractiveCommand>,
    /// Notification config and state (T15).
    pub(crate) notify: crate::notify::Notifier,
    /// Tasks view: cursor (index in `tasks::visible_task_ids`) and list scroll offset.
    pub(crate) task_cursor: usize,
    /// T76 Flow view: node board cursor (index in `FlowModel::nodes`).
    pub(crate) flow_cursor: usize,
    /// T76: view to return to when leaving Flow.
    pub(crate) flow_return: CenterView,
    /// T77: force the T76 text list instead of the animated graph.
    pub(crate) flow_list: bool,
    pub(crate) task_offset: usize,
    /// Task list rect from the last draw, and task index per visible row (for mouse clicks).
    pub(crate) tasks_area: Rect,
    pub(crate) task_rows: Vec<Option<usize>>,
    /// Active search (present only during `Mode::Search`) and previous query (for pre-fill).
    pub(crate) search: Option<crate::search::Search>,
    pub(crate) last_search: String,
    pub(crate) qr_modal: Option<QrModal>,
    /// `:web qr|copy` waiting for the daemon's pairing link.
    pub(crate) web_pair: Option<crate::commands::PendingWebPair>,
    pub(crate) ps_modal: Option<crate::ps::PsModal>,
    /// Agents to list in the `:quota` overlay (detected on open).
    pub(crate) quota_agents: Vec<String>,
    /// Current tab index in `:quota` overlay (`0` = all, `1..` = individual agent).
    pub(crate) quota_tab: usize,
    /// Rect of the title bar quota summary (click to open `:quota`).
    pub(crate) quota_area: Rect,
    /// Session id to auto-focus once resume completes.
    pub(crate) pending_select: Option<SessionId>,
    /// Pending spawn to auto-focus when `SessionStarted` arrives.
    pub(crate) pending_spawn: Option<PendingSpawn>,
    /// Cached git branches for non-worktree sessions, refreshed off the UI thread.
    pub(crate) branch_cache: BranchCache,
    pub(crate) should_quit: bool,
}

impl App {
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "供單元測試或無專案啟動使用之建構函式")
    )]
    pub(crate) fn new() -> Self {
        Self::with_project(None)
    }

    pub(crate) fn with_project(initial_project: Option<std::path::PathBuf>) -> Self {
        let global_dir = crate::paths::config_dir();
        let cwd = std::env::current_dir().unwrap_or_default();
        let cfg = ertangle_daemon::config::Config::load(&global_dir, &cwd);
        let layout_pinned = cfg.tui.layout.is_some();
        let layout = cfg
            .tui
            .layout
            .as_deref()
            .and_then(LayoutMode::parse)
            .unwrap_or(LayoutMode::Two);
        let sidebar_mode = cfg
            .tui
            .sidebar_mode
            .as_deref()
            .and_then(SidebarMode::parse)
            .unwrap_or(SidebarMode::Scope);
        let active_project = resolve_active_project(initial_project.as_deref(), &cwd);
        let home_proj = active_project.to_string_lossy().to_string();
        let themes_dir = crate::paths::themes_dir();
        let theme = crate::theme::Theme::resolve(
            cfg.tui.theme.as_deref(),
            &cfg.tui.theme_colors,
            themes_dir.as_deref(),
        );
        let theme_name = cfg
            .tui
            .theme
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(crate::theme::DEFAULT_THEME_NAME)
            .to_string();
        let theme_overrides = cfg.tui.theme_colors.clone();
        let initial_scope = (!home_proj.is_empty())
            .then(|| resolve_logical_project("local", &home_proj, &BTreeMap::new()));

        let mut hosts = BTreeMap::new();
        hosts.insert("local".into(), HostData::new("local"));
        for (name, r) in &cfg.remotes {
            if r.enabled && !r.addr.is_empty() {
                hosts.insert(
                    name.clone(),
                    HostData::remote(name, &r.addr, r.auto_connect),
                );
            }
        }
        // Remote hosts start offline, so their sidebar groups start folded (T143).
        let collapsed_hosts: BTreeSet<String> =
            hosts.keys().filter(|n| *n != "local").cloned().collect();
        App {
            theme,
            theme_name,
            theme_overrides,
            state: State::new(),
            hosts,
            active_host: "local".into(),
            host_filter: None,
            selected: 0,
            view: CenterView::Transcript,
            mode: Mode::Normal,
            input: String::new(),
            input_cursor: 0,
            status: tr!("已連線 daemon"),
            spawn_worktree: false,
            spawn_role: cfg
                .defaults
                .role
                .as_deref()
                .map(Role::parse)
                .unwrap_or(Role::Coordinator),
            spawn_permission: None,
            spawn_bypass_armed: false,
            spawn_target: None,
            spawn_host: None,
            spawn_cwd: None,
            remote_default_cwds: cfg
                .remotes
                .iter()
                .filter_map(|(name, r)| Some((name.clone(), r.default_cwd.clone()?)))
                .collect(),
            spawn_effort: None,
            pending_prompt_draft: None,
            pending_spawn_attachments: Vec::new(),
            help_scroll: 0,
            help_tab: 0,
            help_search: String::new(),
            help_searching: false,
            file_preview: None,
            settings: None,
            handoff_from: None,
            at_sel: (String::new(), 0),
            spawn_variants: Vec::new(),
            menu_path: Vec::new(),
            picker: None,
            dismissed_questions: Default::default(),
            xhost: Default::default(),
            question_arm_delay: QUESTION_ARM_DELAY,
            diff_session: None,
            diff_raw_lines: Vec::new(),
            diff_files: Vec::new(),
            diff_collapsed: BTreeSet::new(),
            diff_discard_armed: None,
            diff_lines: Vec::new(),
            diff_cursor: 0,
            diff_gutter: Vec::new(),
            diff_added: 0,
            diff_removed: 0,
            worktrees: Vec::new(),
            transcript_scroll: None,
            transcript_viewport: 0,
            transcript_total: 0,
            raw_md: false,
            show_thoughts: false,
            show_tools: false,
            show_long: false,
            disconnected: false,
            daemon_epoch: None,
            active_project,
            home_project: home_proj.clone(),
            scope_here: true,
            project_scope: initial_scope,
            sidebar_mode,
            show_ended: false,
            input_inner_w: 80,
            prompt_history: crate::history::History::default(),
            command_history: crate::history::History::default(),
            md_cache: None,
            last_rebuild: std::time::Instant::now(),
            rebuild_pending: false,
            input_area: Rect::default(),
            input_sel: None,
            input_nudge: None,
            projects_area: Rect::default(),
            picker_area: Rect::default(),
            picker_list_y: 0,
            picker_list_start: 0,
            picker_list_rows: 0,
            recent_projects: if home_proj.is_empty() {
                Vec::new()
            } else {
                vec![home_proj.clone()]
            },
            hidden_projects: cfg.tui.hidden_projects.clone(),
            global_config_path: global_dir.join("config.toml"),
            startup_project_check: initial_project
                .is_none()
                .then(|| home_proj.clone())
                .filter(|p| !p.is_empty()),
            sessions_area: Rect::default(),
            sessions_offset: 0,
            transcript_area: Rect::default(),
            transcript_offset: 0,
            transcript_inner_w: 0,
            selection: None,
            mouse_capture: true,
            layout,
            rendered_layout: layout,
            layout_pinned,
            sidebar_focus: None,
            collapsed_hosts,
            collapsed_projects: BTreeSet::new(),
            collapsed_logical_projects: BTreeSet::new(),
            header_host_areas: Vec::new(),
            collapsed_ended_hosts: BTreeSet::new(),
            host_fold_explicit: BTreeSet::new(),
            remotes_panel: None,
            host_requests: Vec::new(),
            bus_overlay: false,
            right_bus: true,
            bus_visible: true,
            bus_seen: 0,
            bus_baselined: false,
            tab_areas: Vec::new(),
            help_tab_areas: Vec::new(),
            grid_areas: Vec::new(),
            grid_cache: std::collections::HashMap::new(),
            pending_editor: None,
            pending_interactive: None,
            notify: crate::notify::Notifier::from_cfg(&cfg.tui),
            task_cursor: 0,
            flow_cursor: 0,
            flow_return: CenterView::Transcript,
            flow_list: false,
            task_offset: 0,
            tasks_area: Rect::default(),
            task_rows: Vec::new(),
            search: None,
            last_search: String::new(),
            qr_modal: None,
            web_pair: None,
            ps_modal: None,
            quota_agents: Vec::new(),
            quota_tab: 0,
            quota_area: Rect::default(),
            pending_select: None,
            pending_spawn: None,
            branch_cache: BranchCache::default(),
            should_quit: false,
        }
    }

    /// Resolve `name` (built-in preset or `themes/<name>.toml`) and apply it visually without
    /// writing config. A broken or missing theme keeps the current one and returns `false`.
    pub(crate) fn preview_theme(&mut self, name: &str) -> bool {
        let themes_dir = crate::paths::themes_dir();
        if !crate::theme::Theme::is_loadable(name, themes_dir.as_deref()) {
            self.status = tr!("無法載入主題 {name} (檔案不存在或格式錯誤)", name = name);
            return false;
        }
        self.theme =
            crate::theme::Theme::resolve(Some(name), &self.theme_overrides, themes_dir.as_deref());
        self.theme_name = name.to_string();
        true
    }

    /// Apply `name` and persist it to the global `config.toml`, creating the file if needed.
    /// Returns `false`, writing nothing, when the theme cannot be loaded.
    pub(crate) fn set_theme(&mut self, name: &str) -> bool {
        if !self.preview_theme(name) {
            return false;
        }
        let path = self.global_config_path.clone();
        match ertangle_daemon::config::Config::set_tui_theme(&path, name) {
            Ok(()) => {
                self.status = tr!(
                    "已套用主題 {name} 並儲存至 {path}",
                    name = name,
                    path = path.display()
                )
            }
            Err(e) => self.status = tr!("套用主題失敗：{e}", e = e),
        }
        true
    }

    /// Resolve the current git branch for a session (worktree branch or cached `git rev-parse`).
    pub(crate) fn session_branch(&mut self, s: &ertangle_core::Session) -> Option<String> {
        if let Some(b) = s.branch.as_deref().filter(|b| !b.is_empty()) {
            return Some(b.to_string());
        }
        if self.active_host != "local" || s.cwd.is_empty() {
            return None;
        }
        self.branch_cache.get(&s.cwd, read_git_branch)
    }

    /// Unfold any collapsed host, project, or logical-project group containing `(host, root)`
    /// so sessions under it can appear in `visible_sessions()`.
    fn unfold_group_for(&mut self, host: &str, root: &str) {
        self.collapsed_hosts.remove(host);
        self.collapsed_projects.remove(&ProjectKey {
            host: host.to_string(),
            root: root.to_string(),
        });
        let logical = self.resolve_logical_project(host, root);
        self.collapsed_logical_projects.remove(&logical);
    }

    /// Try to select `session` in `visible_sessions()`, unfolding its owning group first if known.
    /// When `adjust_scope` is true (pending-select resolution), widens `scope_here` / `host_filter`
    /// if the newly started session lives outside the current filter.
    fn try_select_session(&mut self, session: &str, adjust_scope: bool) -> bool {
        if let Some((host, root)) = self.host_states().into_iter().find_map(|(name, st)| {
            st.sessions
                .get(session)
                .map(|s| (name.to_string(), s.project_root().to_string()))
        }) {
            // A nested cross-host worker is listed in its parent's group, not its own.
            let row = (host.clone(), session.to_string());
            let (host, root) = self.tree_root_project(&row).unwrap_or((host, root));
            let listed = self.is_listed_outside_scope(&row.0, session);
            if adjust_scope && self.scope_here && !listed && !self.is_in_scope(&host, &root) {
                self.scope_here = false;
                self.project_scope = None;
            }
            if adjust_scope && self.host_filter.as_ref().is_some_and(|f| f != &host) {
                self.host_filter = None;
            }
            self.unfold_group_for(&host, &root);
        }
        let vis = self.visible_sessions();
        if let Some(idx) = vis.iter().position(|(_, id)| id == session) {
            self.selected = idx;
            self.sidebar_focus = None;
            self.pending_select = None;
            self.sync_active_host_from_selection();
            true
        } else {
            false
        }
    }

    /// Select `session` immediately if in the visible list; otherwise record in `pending_select` to auto-focus when `SessionStarted` arrives.
    pub(crate) fn select_or_pend(&mut self, session: &str) {
        if !self.try_select_session(session, false) {
            self.pending_select = Some(session.to_string());
        }
    }

    /// Working directory for a new session on remote `host`; never the local project path.
    /// Order: `[remotes.<host>].default_cwd`, the selected session's cwd when it lives on
    /// `host`, then the project root of the newest session there. `None` lets the remote
    /// daemon use its own default directory.
    pub(crate) fn remote_spawn_cwd(&self, host: &str) -> Option<String> {
        if let Some(cwd) = self.remote_default_cwds.get(host) {
            return Some(cwd.clone());
        }
        let sessions = &self.hosts.get(host)?.state.sessions;
        let selected = self
            .visible_sessions()
            .get(self.selected)
            .filter(|(h, _)| h == host)
            .and_then(|(_, id)| sessions.get(id))
            .map(|s| s.cwd.clone());
        selected.or_else(|| {
            sessions
                .values()
                .max_by_key(|s| s.created_ms)
                .map(|s| s.project_root().to_string())
        })
    }

    /// Working directory sent with a spawn on `host`: the active project locally, the
    /// remote-safe choice from `remote_spawn_cwd` elsewhere.
    pub(crate) fn spawn_cwd_for(&self, host: &str) -> Option<String> {
        if host == crate::hosts::LOCAL_HOST {
            Some(self.active_project.to_string_lossy().to_string())
        } else {
            self.remote_spawn_cwd(host)
        }
    }

    /// Whether `(host, root)` belongs to the active project scope.
    /// In multi-host mode, compares logical project names (falling back to `home_project`);
    /// in single-host mode, compares `root == self.home_project`.
    pub(crate) fn is_in_scope(&self, host: &str, root: &str) -> bool {
        if self.has_multiple_hosts() {
            let target = self
                .effective_project_scope()
                .or_else(|| self.project_scope.clone())
                .or_else(|| self.home_logical_project());
            match target {
                Some(target_proj) => self.resolve_logical_project(host, root) == target_proj,
                None => root == self.home_project,
            }
        } else {
            root == self.home_project
        }
    }

    /// Whether the session on `host` is listed whatever the project scope is.
    fn is_listed_outside_scope(&self, host: &str, id: &str) -> bool {
        self.state_for_host(host)
            .and_then(|st| st.sessions.get(id))
            .is_some_and(spawned_from_another_host)
    }

    pub(crate) fn has_multiple_hosts(&self) -> bool {
        self.hosts.len() > 1
    }

    pub(crate) fn active_host(&self) -> &str {
        &self.active_host
    }

    /// Authoritative `project_map` (prefers `"local"` host state when non-empty so switching
    /// `active_host` to a remote host does not lose the configured cross-host project map).
    pub(crate) fn project_map(&self) -> &BTreeMap<String, BTreeMap<String, String>> {
        self.hosts
            .get("local")
            .map(|h| &h.state.project_map)
            .filter(|m| !m.is_empty())
            .unwrap_or(&self.state.project_map)
    }

    /// Resolve `(host, root)` to a logical project name using `project_map` + basename fallback.
    pub(crate) fn resolve_logical_project(&self, host: &str, root: &str) -> String {
        resolve_logical_project(host, root, self.project_map())
    }

    /// Logical project name for `self.home_project` on `LOCAL_HOST`.
    pub(crate) fn home_logical_project(&self) -> Option<String> {
        (!self.home_project.is_empty())
            .then(|| self.resolve_logical_project(crate::hosts::LOCAL_HOST, &self.home_project))
    }

    /// Active logical project scope, honoring direct `scope_here` mutations in tests.
    pub(crate) fn effective_project_scope(&self) -> Option<String> {
        if !self.scope_here {
            None
        } else {
            self.project_scope
                .clone()
                .or_else(|| self.home_logical_project())
        }
    }

    /// Authoritative `State` for `host` (`self.state` when `host == self.active_host`,
    /// so single-host tests that mutate `app.state` directly stay consistent).
    pub(crate) fn state_for_host(&self, host: &str) -> Option<&State> {
        if host == self.active_host {
            Some(&self.state)
        } else {
            self.hosts.get(host).map(|h| &h.state)
        }
    }

    /// Iterate `(host_name, &State)` across all hosts in `self.hosts` key order.
    /// Falls back to `(self.active_host, &self.state)` when `self.hosts` is empty (e.g. unit tests).
    pub(crate) fn host_states(&self) -> Vec<(&str, &State)> {
        if self.hosts.is_empty() {
            return vec![(self.active_host.as_str(), &self.state)];
        }
        self.hosts
            .keys()
            .filter_map(|name| self.state_for_host(name).map(|s| (name.as_str(), s)))
            .collect()
    }

    /// Sessions shown in the sidebar (ended ones only when the ended group is expanded).
    pub(crate) fn visible_sessions(&self) -> Vec<(String, SessionId)> {
        self.visible_sessions_with(self.show_ended)
    }

    /// Like `visible_sessions`, with explicit control over whether ended sessions are included.
    pub(crate) fn visible_sessions_with(&self, show_ended: bool) -> Vec<(String, SessionId)> {
        if !self.has_multiple_hosts() {
            let tag = |id| (self.active_host.clone(), id);
            let (live, ended) =
                Self::tree_order_split(&self.state, self.scope_here, &self.home_project);
            let mut out: Vec<(String, SessionId)> = live.into_iter().map(tag).collect();
            self.nest_remote_workers(&mut [&mut out]);
            if show_ended {
                out.extend(ended.into_iter().map(tag));
            }
            return out;
        }
        if self.sidebar_mode == SidebarMode::HostTree {
            let mut live_out = Vec::new();
            for (key, live_rows) in self.multi_host_project_groups() {
                if self.collapsed_projects.contains(&key) {
                    continue;
                }
                live_out.extend(live_rows);
            }
            if show_ended {
                for (_, host_name, host) in self.multi_host_hosts_ordered_all() {
                    if self.collapsed_hosts.contains(host_name)
                        || self.collapsed_ended_hosts.contains(host_name)
                    {
                        continue;
                    }
                    let (_, ended) = Self::tree_order_split(&host.state, false, &self.home_project);
                    live_out.extend(ended.into_iter().map(|id| (host_name.clone(), id)));
                }
            }
            return live_out;
        }
        // Scope mode (A+C)
        let scope = self.effective_project_scope();
        let mut live_out = Vec::new();
        if let Some(ref target_proj) = scope {
            for (_, host_name, host) in self.multi_host_hosts_ordered() {
                let matching: Vec<&ertangle_core::Session> = host
                    .state
                    .sessions_sorted()
                    .into_iter()
                    .filter(|s| {
                        s.status.is_live()
                            && (spawned_from_another_host(s)
                                || self.resolve_logical_project(host_name, s.project_root())
                                    == *target_proj)
                    })
                    .collect();
                if matching.is_empty() {
                    continue;
                }
                let ids = Self::tree_order(&matching);
                live_out.extend(ids.into_iter().map(|id| (host_name.clone(), id)));
            }
            self.nest_remote_workers(&mut [&mut live_out]);
        } else {
            for (logical, items) in self.scope_logical_project_groups() {
                if self.collapsed_logical_projects.contains(&logical) {
                    continue;
                }
                live_out.extend(items);
            }
        }
        if show_ended {
            for (_, host_name, host) in self.multi_host_hosts_ordered() {
                let matching: Vec<&ertangle_core::Session> = host
                    .state
                    .sessions_sorted()
                    .into_iter()
                    .filter(|s| {
                        !s.status.is_live()
                            && scope.as_ref().is_none_or(|target_proj| {
                                self.resolve_logical_project(host_name, s.project_root())
                                    == *target_proj
                            })
                    })
                    .collect();
                if matching.is_empty() {
                    continue;
                }
                let ids = Self::tree_order(&matching);
                live_out.extend(ids.into_iter().map(|id| (host_name.clone(), id)));
            }
        }
        live_out
    }

    /// All hosts ordered with `"local"` first, then remote hosts in `BTreeMap` key order
    /// (used by `HostTree` mode, which ignores `host_filter` and `project_scope`).
    pub(crate) fn multi_host_hosts_ordered_all(&self) -> Vec<(usize, &String, &HostData)> {
        let mut out: Vec<(usize, &String, &HostData)> = self
            .hosts
            .iter()
            .enumerate()
            .map(|(idx, (name, data))| (idx, name, data))
            .collect();
        out.sort_by_key(|(idx, name, _)| (*name != "local", *idx));
        out
    }

    /// Hosts shown in `Scope` mode (respecting `host_filter`), `"local"` first,
    /// then remote hosts in `BTreeMap` key order, paired with their index in `App::hosts`.
    pub(crate) fn multi_host_hosts_ordered(&self) -> Vec<(usize, &String, &HostData)> {
        let mut out: Vec<(usize, &String, &HostData)> = self
            .hosts
            .iter()
            .enumerate()
            .filter(|(_, (name, _))| self.host_filter.as_ref().is_none_or(|f| f == *name))
            .map(|(idx, (name, data))| (idx, name, data))
            .collect();
        out.sort_by_key(|(idx, name, _)| (*name != "local", *idx));
        out
    }

    /// Live sessions grouped by logical project across matching hosts (Scope mode with `project_scope == None`).
    /// Ordered with `home_logical_project` first, then latest `created_ms` descending, then name ascending.
    pub(crate) fn scope_logical_project_groups(&self) -> Vec<(String, Vec<(String, SessionId)>)> {
        type HostSessionBuckets<'a> = (Vec<(String, Vec<&'a ertangle_core::Session>)>, u64);
        let home_logical = self.home_logical_project();
        let mut by_logical: BTreeMap<String, HostSessionBuckets<'_>> = BTreeMap::new();
        for (_, host_name, host) in self.multi_host_hosts_ordered() {
            let mut host_by_logical: BTreeMap<String, (Vec<&ertangle_core::Session>, u64)> =
                BTreeMap::new();
            for s in host.state.sessions_sorted() {
                if !s.status.is_live() {
                    continue;
                }
                let logical = self.resolve_logical_project(host_name, s.project_root());
                let entry = host_by_logical.entry(logical).or_default();
                entry.0.push(s);
                entry.1 = entry.1.max(s.created_ms);
            }
            for (logical, (sessions, latest)) in host_by_logical {
                let entry = by_logical.entry(logical).or_default();
                entry.0.push((host_name.clone(), sessions));
                entry.1 = entry.1.max(latest);
            }
        }
        let mut groups = Vec::with_capacity(by_logical.len());
        for (logical, (per_host, latest)) in by_logical {
            let mut ordered_ids = Vec::new();
            for (hname, sessions) in per_host {
                for id in Self::tree_order(&sessions) {
                    ordered_ids.push((hname.clone(), id));
                }
            }
            groups.push((logical, ordered_ids, latest));
        }
        groups.sort_by(|a, b| {
            let a_home = home_logical.as_deref() == Some(a.0.as_str());
            let b_home = home_logical.as_deref() == Some(b.0.as_str());
            b_home
                .cmp(&a_home)
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| a.0.cmp(&b.0))
        });
        let mut groups: Vec<(String, Vec<(String, SessionId)>)> = groups
            .into_iter()
            .map(|(logical, ids, _)| (logical, ids))
            .collect();
        self.nest_remote_workers(&mut groups.iter_mut().map(|g| &mut g.1).collect::<Vec<_>>());
        groups.retain(|(_, rows)| !rows.is_empty());
        groups
    }

    /// Live sessions grouped by `ProjectKey` for `HostTree` mode (ignores `host_filter` and `project_scope`).
    /// Local projects come first (`home_project` first, then alphabetical); remote projects
    /// are ordered by host key, then recency (latest `created_ms` descending).
    fn multi_host_project_groups(&self) -> Vec<(ProjectKey, Vec<(String, SessionId)>)> {
        use std::collections::BTreeMap;

        let mut groups = Vec::new();
        for (_, host_name, host) in self.multi_host_hosts_ordered_all() {
            if self.collapsed_hosts.contains(host_name) {
                continue;
            }
            let mut by_root: BTreeMap<&str, (Vec<&ertangle_core::Session>, u64)> = BTreeMap::new();
            for s in host.state.sessions_sorted() {
                if !s.status.is_live() {
                    continue;
                }
                let root = s.project_root();
                let entry = by_root.entry(root).or_default();
                entry.0.push(s);
                entry.1 = entry.1.max(s.created_ms);
            }
            let mut entries: Vec<(&str, Vec<&ertangle_core::Session>, u64)> = by_root
                .into_iter()
                .map(|(root, (sessions, latest))| (root, sessions, latest))
                .collect();
            if host_name == "local" {
                entries.sort_by(|a, b| {
                    (a.0 != self.home_project)
                        .cmp(&(b.0 != self.home_project))
                        .then_with(|| a.0.cmp(b.0))
                });
            } else {
                entries.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(b.0)));
            }
            for (root, sessions, _) in entries {
                groups.push((
                    ProjectKey {
                        host: host_name.clone(),
                        root: root.to_string(),
                    },
                    Self::tree_order(&sessions)
                        .into_iter()
                        .map(|id| (host_name.clone(), id))
                        .collect::<Vec<_>>(),
                ));
            }
        }
        self.nest_remote_workers(&mut groups.iter_mut().map(|g| &mut g.1).collect::<Vec<_>>());
        groups.retain(|(_, rows)| !rows.is_empty());
        groups
    }

    /// Name of the host at `idx` in `App::hosts` key order.
    pub(crate) fn host_name_at(&self, idx: usize) -> Option<&String> {
        self.hosts.keys().nth(idx)
    }

    /// Rows of the grouped sidebar in multi-host mode (`Scope` or `HostTree`).
    pub(crate) fn sidebar_rows(&self) -> Vec<SidebarRow> {
        let mut rows = Vec::new();
        let mut vis_idx = 0usize;

        if self.sidebar_mode == SidebarMode::HostTree {
            let groups = self.multi_host_project_groups();
            for (hidx, host_name, _) in self.multi_host_hosts_ordered_all() {
                rows.push(SidebarRow::Host(hidx));
                if self.collapsed_hosts.contains(host_name) {
                    continue;
                }
                let host_groups: Vec<&(ProjectKey, Vec<(String, SessionId)>)> = groups
                    .iter()
                    .filter(|(k, _)| k.host == *host_name)
                    .collect();
                for (key, live_ids) in host_groups {
                    rows.push(SidebarRow::Project(key.clone()));
                    if !self.collapsed_projects.contains(key) {
                        for _ in 0..live_ids.len() {
                            rows.push(SidebarRow::Session(vis_idx));
                            vis_idx += 1;
                        }
                    }
                }
            }

            if self.ended_count() > 0 {
                rows.push(SidebarRow::EndedFold);
                if self.show_ended {
                    for (hidx, host_name, host) in self.multi_host_hosts_ordered_all() {
                        if self.collapsed_hosts.contains(host_name) {
                            continue;
                        }
                        let (_, ended) =
                            Self::tree_order_split(&host.state, false, &self.home_project);
                        if ended.is_empty() {
                            continue;
                        }
                        rows.push(SidebarRow::EndedHost(hidx));
                        if !self.collapsed_ended_hosts.contains(host_name) {
                            for _ in 0..ended.len() {
                                rows.push(SidebarRow::Session(vis_idx));
                                vis_idx += 1;
                            }
                        }
                    }
                }
            }
            return rows;
        }

        // Scope mode
        let scope = self.effective_project_scope();
        if scope.is_some() {
            let live_len = self.visible_sessions_with(false).len();
            for _ in 0..live_len {
                rows.push(SidebarRow::Session(vis_idx));
                vis_idx += 1;
            }
        } else {
            for (logical, items) in self.scope_logical_project_groups() {
                rows.push(SidebarRow::LogicalProject(logical.clone()));
                if !self.collapsed_logical_projects.contains(&logical) {
                    for _ in 0..items.len() {
                        rows.push(SidebarRow::Session(vis_idx));
                        vis_idx += 1;
                    }
                }
            }
        }

        let ended = self.ended_count();
        if ended > 0 {
            rows.push(SidebarRow::EndedFold);
            if self.show_ended {
                let total = self.visible_sessions_with(true).len();
                let ended_len = total.saturating_sub(vis_idx);
                for _ in 0..ended_len {
                    rows.push(SidebarRow::Session(vis_idx));
                    vis_idx += 1;
                }
            }
        }
        rows
    }

    /// Sidebar row the cursor is on in grouped mode.
    pub(crate) fn current_sidebar_row(&self) -> Option<SidebarRow> {
        match &self.sidebar_focus {
            Some(SidebarFocus::HostHeader(i)) => Some(SidebarRow::Host(*i)),
            Some(SidebarFocus::ProjectHeader(key)) => Some(SidebarRow::Project(key.clone())),
            Some(SidebarFocus::LogicalProjectHeader(name)) => {
                Some(SidebarRow::LogicalProject(name.clone()))
            }
            Some(SidebarFocus::EndedFold) => Some(SidebarRow::EndedFold),
            Some(SidebarFocus::EndedHost(i)) => Some(SidebarRow::EndedHost(*i)),
            Some(SidebarFocus::ProjectSwitcher) => None,
            None if self.visible_sessions().is_empty() => None,
            None => Some(SidebarRow::Session(self.selected)),
        }
    }

    /// Put the sidebar cursor on `row` (grouped mode); returns whether it changed focus.
    pub(crate) fn focus_sidebar_row(&mut self, row: &SidebarRow) {
        match row {
            SidebarRow::Host(i) => {
                self.sidebar_focus = Some(SidebarFocus::HostHeader(*i));
                self.report_host_header_status(*i);
            }
            SidebarRow::Project(key) => {
                self.sidebar_focus = Some(SidebarFocus::ProjectHeader(key.clone()));
                self.report_project_header_status(key);
            }
            SidebarRow::LogicalProject(name) => {
                self.sidebar_focus = Some(SidebarFocus::LogicalProjectHeader(name.clone()));
                self.report_logical_project_header_status(name);
            }
            SidebarRow::Session(i) => {
                self.sidebar_focus = None;
                self.selected = *i;
            }
            SidebarRow::EndedFold => self.sidebar_focus = Some(SidebarFocus::EndedFold),
            SidebarRow::EndedHost(i) => self.sidebar_focus = Some(SidebarFocus::EndedHost(*i)),
        }
    }

    /// Show logical project actions in the status bar when its header gets the cursor.
    fn report_logical_project_header_status(&mut self, name: &str) {
        self.status = tr!("專案 {name}：Enter 摺疊/展開 · n 在此專案啟動", name = name);
    }

    /// Show project actions in the status bar when its header gets the cursor.
    fn report_project_header_status(&mut self, key: &ProjectKey) {
        let name = project_name(&key.root, &[]);
        if key.host == "local" {
            self.status = tr!("專案 {name}：Enter 摺疊/展開 · n 在此專案啟動", name = name);
        } else {
            self.status = tr!(
                "專案 {name} @{host}：Enter 摺疊/展開 · n 在此專案啟動",
                name = name,
                host = key.host
            );
        }
    }

    /// Show the host's connection state in the status bar when its header gets the cursor,
    /// including the last error for an offline host.
    fn report_host_header_status(&mut self, idx: usize) {
        let Some((name, host)) = self.hosts.iter().nth(idx) else {
            return;
        };
        self.status = match &host.status {
            crate::hosts::HostStatus::Connected => {
                tr!("主機 {host}：Enter 摺疊/展開 · n 在此主機啟動", host = name)
            }
            crate::hosts::HostStatus::Reconnecting(err) => {
                tr!("主機 {host} 離線：{err}", host = name, err = err)
            }
            crate::hosts::HostStatus::Disconnected => {
                tr!("主機 {host} 未連線", host = name)
            }
        };
    }

    /// Fold or unfold the sidebar group of the host at `idx`.
    pub(crate) fn toggle_host_collapsed(&mut self, idx: usize) {
        let Some(name) = self.host_name_at(idx).cloned() else {
            return;
        };
        let keep = self.selected_id();
        self.host_fold_explicit.insert(name.clone());
        if !self.collapsed_hosts.remove(&name) {
            self.collapsed_hosts.insert(name);
        }
        if let Some(pos) = keep.and_then(|id| self.session_ids().iter().position(|s| *s == id)) {
            self.selected = pos;
        }
        self.clamp_selection();
    }

    /// Fold or unfold a project group in the multi-host HostTree sidebar.
    pub(crate) fn toggle_project_collapsed(&mut self, key: &ProjectKey) {
        let keep = self.selected_id();
        if !self.collapsed_projects.remove(key) {
            self.collapsed_projects.insert(key.clone());
        }
        if let Some(pos) = keep.and_then(|id| self.session_ids().iter().position(|s| *s == id)) {
            self.selected = pos;
        }
        self.clamp_selection();
    }

    /// Fold or unfold a logical project group in the multi-host Scope sidebar.
    pub(crate) fn toggle_logical_project_collapsed(&mut self, name: &str) {
        let keep = self.selected_id();
        if !self.collapsed_logical_projects.remove(name) {
            self.collapsed_logical_projects.insert(name.to_string());
        }
        if let Some(pos) = keep.and_then(|id| self.session_ids().iter().position(|s| *s == id)) {
            self.selected = pos;
        }
        self.clamp_selection();
    }

    /// Toggle multi-host sidebar mode (`Scope` <-> `HostTree`) and persist to config.
    pub(crate) fn toggle_sidebar_mode(&mut self) {
        self.set_sidebar_mode(self.sidebar_mode.toggle());
    }

    /// Set multi-host sidebar mode (`Scope` or `HostTree`) and persist to config.
    pub(crate) fn set_sidebar_mode(&mut self, mode: SidebarMode) {
        if !self.has_multiple_hosts() {
            self.status = tr!("單一主機模式不支援切換側欄顯示模式");
            return;
        }
        self.sidebar_mode = mode;
        self.sidebar_focus = None;
        self.selected = 0;
        self.clamp_selection();
        let _ = ertangle_daemon::config::Config::set_tui_sidebar_mode(
            &self.global_config_path,
            mode.id(),
        );
        self.status = match mode {
            SidebarMode::Scope => tr!("側欄模式：Scope (依專案／主機範圍顯示)"),
            SidebarMode::HostTree => tr!("側欄模式：HostTree (依主機拓樸展開)"),
        };
    }

    /// Fold or unfold a per-host sub-fold under Ended in the multi-host sidebar.
    pub(crate) fn toggle_ended_host_collapsed(&mut self, idx: usize) {
        let Some(name) = self.host_name_at(idx).cloned() else {
            return;
        };
        let keep = self.selected_id();
        if !self.collapsed_ended_hosts.remove(&name) {
            self.collapsed_ended_hosts.insert(name);
        }
        if let Some(pos) = keep.and_then(|id| self.session_ids().iter().position(|s| *s == id)) {
            self.selected = pos;
        }
        self.clamp_selection();
    }

    /// Number of visible live sessions (those listed above the ended fold header).
    pub(crate) fn live_visible_count(&self) -> usize {
        self.visible_sessions_with(false).len()
    }

    /// Sidebar list row of the ended fold header: after the live sessions when expanded
    /// (ended sessions follow it), otherwise after all `visible` sessions.
    pub(crate) fn ended_fold_row(&self, visible: usize) -> usize {
        if self.show_ended {
            self.live_visible_count().min(visible)
        } else {
            visible
        }
    }

    /// Sidebar list row of the visible session at `idx`, skipping over the fold header
    /// that is inserted between live and ended sessions.
    pub(crate) fn session_list_row(&self, idx: usize, has_fold: bool) -> usize {
        if has_fold && self.show_ended && idx >= self.live_visible_count() {
            idx + 1
        } else {
            idx
        }
    }

    /// Number of ended (non-live) sessions in scope, across all hosts when connected to several.
    pub(crate) fn ended_count(&self) -> usize {
        if !self.has_multiple_hosts() {
            return self
                .state
                .sessions
                .values()
                .filter(|s| !s.status.is_live())
                .filter(|s| !self.scope_here || s.project_root() == self.home_project)
                .count();
        }
        if self.sidebar_mode == SidebarMode::HostTree {
            return self
                .multi_host_hosts_ordered_all()
                .into_iter()
                .filter(|(_, name, _)| !self.collapsed_hosts.contains(*name))
                .map(|(_, _, h)| {
                    h.state
                        .sessions
                        .values()
                        .filter(|s| !s.status.is_live())
                        .count()
                })
                .sum();
        }
        let scope = self.effective_project_scope();
        self.multi_host_hosts_ordered()
            .into_iter()
            .map(|(_, name, h)| {
                h.state
                    .sessions
                    .values()
                    .filter(|s| {
                        !s.status.is_live()
                            && scope.as_ref().is_none_or(|target_proj| {
                                self.resolve_logical_project(name, s.project_root()) == *target_proj
                            })
                    })
                    .count()
            })
            .sum()
    }

    /// Summary of other projects on the active host with exact roots:
    /// `(project_root, project_name, live_count, total_count)`.
    /// Returns empty when `!self.scope_here`.
    #[cfg(test)]
    pub(crate) fn other_project_roots(&self) -> Vec<(String, String, usize, usize)> {
        if !self.scope_here {
            return Vec::new();
        }
        let mut map: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
        for s in self.state.sessions.values() {
            let root = s.project_root();
            if root == self.home_project {
                continue;
            }
            let entry = map.entry(root).or_default();
            if s.status.is_live() {
                entry.0 += 1;
            }
            entry.1 += 1;
        }
        map.into_iter()
            .map(|(root, (live, total))| (root.to_string(), project_name(root, &[]), live, total))
            .collect()
    }

    /// Aggregated logical projects across all hosts (for multi-host `p` picker and Scope box).
    pub(crate) fn all_logical_project_entries(&self) -> Vec<LogicalProjectEntry> {
        let mut map: BTreeMap<String, LogicalProjectEntry> = BTreeMap::new();
        let insert_entry = |map: &mut BTreeMap<String, LogicalProjectEntry>,
                            logical: &str,
                            host: &str,
                            local_root: Option<&str>| {
            let entry = map
                .entry(logical.to_string())
                .or_insert_with(|| LogicalProjectEntry {
                    name: logical.to_string(),
                    hosts: Vec::new(),
                    live: 0,
                    total: 0,
                    latest_ms: 0,
                    local_root: None,
                });
            if !entry.hosts.iter().any(|h| h == host) {
                entry.hosts.push(host.to_string());
            }
            if entry.local_root.is_none() {
                if let Some(r) = local_root {
                    entry.local_root = Some(r.to_string());
                }
            }
        };

        if !self.home_project.is_empty() {
            let logical = self.resolve_logical_project("local", &self.home_project);
            insert_entry(&mut map, &logical, "local", Some(&self.home_project));
        }

        for (host, state) in self.host_states() {
            for s in state.sessions.values() {
                let root = s.project_root();
                if root.trim().is_empty() {
                    continue;
                }
                if host == "local" && !s.status.is_live() && self.is_project_hidden(root) {
                    continue;
                }
                let logical = self.resolve_logical_project(host, root);
                insert_entry(&mut map, &logical, host, (host == "local").then_some(root));
                if let Some(entry) = map.get_mut(&logical) {
                    if s.status.is_live() {
                        entry.live += 1;
                    }
                    entry.total += 1;
                    entry.latest_ms = entry.latest_ms.max(s.created_ms);
                }
            }
        }

        let mut out: Vec<LogicalProjectEntry> = map.into_values().collect();
        for entry in &mut out {
            entry.hosts.sort_by_key(|h| (h != "local", h.clone()));
        }
        out.sort_by(|a, b| {
            let rank_a = a
                .local_root
                .as_ref()
                .and_then(|lr| self.recent_projects.iter().position(|r| r == lr));
            let rank_b = b
                .local_root
                .as_ref()
                .and_then(|lr| self.recent_projects.iter().position(|r| r == lr));
            (b.live > 0)
                .cmp(&(a.live > 0))
                .then_with(|| match (rank_a, rank_b) {
                    (Some(ia), Some(ib)) => ia.cmp(&ib),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                })
                .then_with(|| b.latest_ms.cmp(&a.latest_ms))
                .then_with(|| a.name.cmp(&b.name))
        });
        out
    }

    /// Resolve `(target_host, target_cwd)` when starting a spawn (`n`) in multi-host mode.
    pub(crate) fn resolve_spawn_target(&self) -> (String, Option<String>) {
        if !self.has_multiple_hosts() {
            return (self.active_host.clone(), None);
        }
        if self.sidebar_mode == SidebarMode::HostTree {
            return match &self.sidebar_focus {
                Some(SidebarFocus::HostHeader(i)) => (
                    self.host_name_at(*i)
                        .cloned()
                        .unwrap_or_else(|| self.active_host.clone()),
                    None,
                ),
                Some(SidebarFocus::ProjectHeader(key)) => {
                    (key.host.clone(), Some(key.root.clone()))
                }
                _ => (self.selected_host(), None),
            };
        }

        // Scope mode: the cursor's session host is deliberately ignored, so `n` prefers local.
        let scope = self.effective_project_scope();
        let target_host = self
            .host_filter
            .clone()
            .unwrap_or_else(|| self.default_host_for_scope(scope.as_deref()));

        let target_cwd = scope
            .as_deref()
            .and_then(|logical| self.cwd_for_logical_on_host(logical, &target_host));
        (target_host, target_cwd)
    }

    /// Connected hosts in spawn order: `"local"` first, then by name.
    pub(crate) fn connected_hosts(&self) -> Vec<&String> {
        self.multi_host_hosts_ordered_all()
            .into_iter()
            .filter(|(_, _, data)| data.status == crate::hosts::HostStatus::Connected)
            .map(|(_, name, _)| name)
            .collect()
    }

    /// Cwd for the pending spawn if it targets `host`: the pinned one when `host` is already
    /// the target (e.g. a project header), otherwise the project mapping on that host.
    pub(crate) fn pending_cwd_on_host(&self, host: &str) -> Option<String> {
        if self.spawn_host.as_deref() == Some(host) {
            return self.spawn_cwd.clone();
        }
        self.effective_project_scope()
            .and_then(|logical| self.cwd_for_logical_on_host(&logical, host))
    }

    /// Move the pending spawn to the next connected host (`"local"` first, then by name) and
    /// remap its cwd. Returns the new host, or `None` in single-host mode.
    pub(crate) fn cycle_spawn_host(&mut self) -> Option<String> {
        if !self.has_multiple_hosts() {
            return None;
        }
        let connected = self.connected_hosts();
        let current = self
            .spawn_host
            .clone()
            .unwrap_or_else(|| self.selected_host());
        let next = connected
            .iter()
            .position(|name| **name == current)
            .and_then(|i| connected.get(i + 1))
            .or_else(|| connected.first())
            .map(|name| (*name).clone())?;
        self.spawn_cwd = self.pending_cwd_on_host(&next);
        self.spawn_host = Some(next.clone());
        Some(next)
    }

    fn default_host_for_scope(&self, scope: Option<&str>) -> String {
        let Some(logical) = scope else {
            return "local".to_string();
        };
        if self.cwd_for_logical_on_host(logical, "local").is_some() {
            return "local".to_string();
        }
        if let Some(hosts) = self.project_map().get(logical) {
            if let Some(h) = hosts.keys().find(|k| self.hosts.contains_key(*k)) {
                return h.clone();
            }
        }
        for (hname, state) in self.host_states() {
            if state
                .sessions
                .values()
                .any(|s| self.resolve_logical_project(hname, s.project_root()) == logical)
            {
                return hname.to_string();
            }
        }
        self.active_host.clone()
    }

    pub(crate) fn cwd_for_logical_on_host(&self, logical: &str, host: &str) -> Option<String> {
        if let Some(root) = self.project_map().get(logical).and_then(|m| m.get(host)) {
            return Some(root.clone());
        }
        if host == "local"
            && !self.home_project.is_empty()
            && self.resolve_logical_project("local", &self.home_project) == logical
        {
            return Some(self.home_project.clone());
        }
        self.state_for_host(host).and_then(|st| {
            st.sessions
                .values()
                .filter(|s| self.resolve_logical_project(host, s.project_root()) == logical)
                .max_by_key(|s| s.created_ms)
                .map(|s| s.project_root().to_string())
        })
    }

    /// Summary of all projects across all hosts ordered by most recently opened
    /// (falling back to latest session creation time, then project name):
    /// `(ProjectKey, project_name, live_count, total_count)`.
    /// When `!has_multiple_hosts()`, only inspects `self.state` on `self.active_host`.
    pub(crate) fn all_project_entries(&self) -> Vec<(ProjectKey, String, usize, usize)> {
        let mut map: BTreeMap<ProjectKey, (usize, usize, u64)> = BTreeMap::new();
        if !self.has_multiple_hosts() {
            if !self.home_project.is_empty() && self.active_host == "local" {
                map.entry(ProjectKey {
                    host: self.active_host.clone(),
                    root: self.home_project.clone(),
                })
                .or_default();
            }
            for s in self.state.sessions.values() {
                let entry = map
                    .entry(ProjectKey {
                        host: self.active_host.clone(),
                        root: s.project_root().to_string(),
                    })
                    .or_default();
                if s.status.is_live() {
                    entry.0 += 1;
                }
                entry.1 += 1;
                entry.2 = entry.2.max(s.created_ms);
            }
        } else {
            for (host, state) in self.host_states() {
                if host == "local" && !self.home_project.is_empty() {
                    map.entry(ProjectKey {
                        host: "local".to_string(),
                        root: self.home_project.clone(),
                    })
                    .or_default();
                }
                for s in state.sessions.values() {
                    let entry = map
                        .entry(ProjectKey {
                            host: host.to_string(),
                            root: s.project_root().to_string(),
                        })
                        .or_default();
                    if s.status.is_live() {
                        entry.0 += 1;
                    }
                    entry.1 += 1;
                    entry.2 = entry.2.max(s.created_ms);
                }
            }
        }
        let mut out: Vec<(ProjectKey, String, usize, usize, u64)> = map
            .into_iter()
            .filter(|(key, (live, _, _))| {
                *live > 0 || key.host != "local" || !self.is_project_hidden(&key.root)
            })
            .map(|(key, (live, total, latest_ms))| {
                let name = project_name(&key.root, &[]);
                (key, name, live, total, latest_ms)
            })
            .collect();
        out.sort_by(|a, b| {
            let rank_a = (a.0.host == "local")
                .then(|| self.recent_projects.iter().position(|r| r == &a.0.root))
                .flatten();
            let rank_b = (b.0.host == "local")
                .then(|| self.recent_projects.iter().position(|r| r == &b.0.root))
                .flatten();
            match (rank_a, rank_b) {
                (Some(ia), Some(ib)) => ia.cmp(&ib),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => {
                    b.4.cmp(&a.4)
                        .then_with(|| a.1.cmp(&b.1))
                        .then_with(|| a.0.cmp(&b.0))
                }
            }
        });
        out.into_iter()
            .map(|(key, name, live, total, _)| (key, name, live, total))
            .collect()
    }

    /// Summary of all projects on the active host ordered by most recently opened:
    /// `(project_root, project_name, live_count, total_count)`.
    #[cfg(test)]
    pub(crate) fn all_project_roots(&self) -> Vec<(String, String, usize, usize)> {
        self.all_project_entries()
            .into_iter()
            .filter(|(k, ..)| !self.has_multiple_hosts() || k.host == self.active_host)
            .map(|(k, name, live, total)| (k.root, name, live, total))
            .collect()
    }

    /// Summary of other projects on the active host: `(project_name, live_count, total_count)`.
    /// Returns empty when `!self.scope_here`.
    #[cfg(test)]
    pub(crate) fn other_project_summaries(&self) -> Vec<(String, usize, usize)> {
        self.other_project_roots()
            .into_iter()
            .map(|(_, name, live, total)| (name, live, total))
            .collect()
    }

    /// Tree-sort by project/creation order: child sessions follow their parent directly to display hierarchy.
    /// Ended sessions form a separate tree at the bottom, and are left out unless `show_ended`.
    fn tree_order_sessions(
        state: &State,
        scope_here: bool,
        home_project: &str,
        show_ended: bool,
    ) -> Vec<SessionId> {
        let (mut out, ended) = Self::tree_order_split(state, scope_here, home_project);
        if show_ended {
            out.extend(ended);
        }
        out
    }

    /// Tree-ordered `(live, ended)` session ids of `state`.
    fn tree_order_split(
        state: &State,
        scope_here: bool,
        home_project: &str,
    ) -> (Vec<SessionId>, Vec<SessionId>) {
        let mut v: Vec<&ertangle_core::Session> = state
            .sessions_sorted()
            .into_iter()
            .filter(|s| {
                !scope_here || s.project_root() == home_project || spawned_from_another_host(s)
            })
            .collect();
        // Home project first, also for scoped lists that admit other hosts' workers.
        v.sort_by_key(|s| (s.project_root() != home_project, s.project_root()));
        let (live, ended): (Vec<_>, Vec<_>) = v.into_iter().partition(|s| s.status.is_live());
        (Self::tree_order(&live), Self::tree_order(&ended))
    }

    /// Depth-first order of `v`: children follow their parent when the parent is also in `v`.
    fn tree_order(v: &[&ertangle_core::Session]) -> Vec<SessionId> {
        use std::collections::{HashMap, HashSet};

        let present: HashSet<&str> = v.iter().map(|s| s.id.as_str()).collect();
        let mut children: HashMap<String, Vec<SessionId>> = HashMap::new();
        let mut roots: Vec<SessionId> = Vec::new();
        for s in v {
            if let Some(parent) = s.parent.as_deref() {
                if present.contains(parent) {
                    children
                        .entry(parent.to_string())
                        .or_default()
                        .push(s.id.clone());
                    continue;
                }
            }
            roots.push(s.id.clone());
        }

        let mut out = Vec::with_capacity(v.len());
        fn dfs(
            id: &SessionId,
            children: &HashMap<String, Vec<SessionId>>,
            out: &mut Vec<SessionId>,
        ) {
            out.push(id.clone());
            if let Some(ch) = children.get(id) {
                for c in ch {
                    dfs(c, children, out);
                }
            }
        }
        for r in &roots {
            dfs(r, &children, &mut out);
        }
        out
    }

    /// Get a session's depth in the visible tree (parent chain, following cross-host spawns).
    pub(crate) fn session_tree_depth(&self, host: &str, id: &str) -> usize {
        self.tree_depth(&(host.to_string(), id.to_string()))
    }

    pub(crate) fn session_ids(&self) -> Vec<SessionId> {
        self.visible_sessions()
            .into_iter()
            .map(|(_, id)| id)
            .collect()
    }

    pub(crate) fn selected_host(&self) -> String {
        match &self.sidebar_focus {
            Some(SidebarFocus::HostHeader(i)) | Some(SidebarFocus::EndedHost(i)) => {
                if let Some(name) = self.host_name_at(*i) {
                    return name.clone();
                }
            }
            Some(SidebarFocus::ProjectHeader(key)) => return key.host.clone(),
            _ => {}
        }
        let vis = self.visible_sessions();
        vis.get(self.selected)
            .map(|(h, _)| h.clone())
            .unwrap_or_else(|| self.active_host.clone())
    }

    #[expect(dead_code, reason = "供多主機查詢 session 所屬主機使用之輔助方法")]
    pub(crate) fn session_host(&self, session_id: &str) -> Option<String> {
        for (name, host) in &self.hosts {
            if host.state.sessions.contains_key(session_id) {
                return Some(name.clone());
            }
        }
        if self.state.sessions.contains_key(session_id) {
            return Some(self.active_host.clone());
        }
        None
    }

    pub(crate) fn sync_active_host_from_selection(&mut self) {
        let new_host = self.selected_host();
        if new_host != self.active_host {
            self.switch_active_host(&new_host);
        }
    }

    pub(crate) fn switch_active_host(&mut self, new_host: &str) {
        if let Some(entry) = self.hosts.get(new_host) {
            self.active_host = new_host.to_string();
            self.state = entry.state.clone();
            self.daemon_epoch = entry.daemon_epoch.clone();
            self.diff_session = entry.diff_session.clone();
            self.diff_raw_lines = entry.diff_raw_lines.clone();
            self.diff_files = entry.diff_files.clone();
            self.diff_collapsed = entry.diff_collapsed.clone();
            self.diff_discard_armed = None;
            self.diff_lines = entry.diff_lines.clone();
            self.diff_gutter = entry.diff_gutter.clone();
            self.diff_added = entry.diff_added;
            self.diff_removed = entry.diff_removed;
            self.diff_cursor = entry.diff_cursor;
            self.worktrees = entry.worktrees.clone();
            self.transcript_scroll = None;
            self.rebuild_pending = true;
            // Switching hosts swaps to a different bus history; mark that host's current messages as read
            // so only newly arriving messages count as unread (regardless of whether the Bus column is visible).
            self.bus_seen = self.state.messages.len();
            crate::search::refresh(self);
        }
    }

    pub(crate) fn cycle_host_filter(&mut self) {
        if !self.has_multiple_hosts() {
            return;
        }
        if self.sidebar_mode == SidebarMode::HostTree {
            self.sidebar_mode = SidebarMode::Scope;
            let _ = ertangle_daemon::config::Config::set_tui_sidebar_mode(
                &self.global_config_path,
                self.sidebar_mode.id(),
            );
        }
        let mut names: Vec<String> = self.hosts.keys().cloned().collect();
        names.sort_by_key(|n| (n != "local", n.clone()));
        self.host_filter = match &self.host_filter {
            None => names.first().cloned(),
            Some(curr) => {
                let idx = names.iter().position(|n| n == curr);
                match idx {
                    Some(i) => names.get(i + 1).cloned(),
                    None => None,
                }
            }
        };
        self.sidebar_focus = None;
        self.selected = 0;
        self.status = match &self.host_filter {
            Some(h) => tr!("主機篩選：{h}", h = h),
            None => tr!("主機篩選：全部主機"),
        };
        self.clamp_selection();
        self.sync_active_host_from_selection();
    }

    pub(crate) fn set_host_status(&mut self, host: &str, status: crate::hosts::HostStatus) {
        if let Some(entry) = self.hosts.get_mut(host) {
            if status == crate::hosts::HostStatus::Connected {
                entry.next_retry = None;
            }
            entry.status = status;
        }
        self.auto_fold_host(host);
    }

    /// Record a failed connection attempt: the host shows the reason and retry time.
    pub(crate) fn set_host_error(&mut self, host: &str, error: &str, retry_in: Duration) {
        if let Some(entry) = self.hosts.get_mut(host) {
            entry.last_error = Some(error.to_string());
            entry.next_retry = std::time::Instant::now().checked_add(retry_in);
            entry.status = crate::hosts::HostStatus::Reconnecting(error.to_string());
        }
        self.auto_fold_host(host);
    }

    /// Register a temporary (in-memory) remote added from `:remotes`.
    pub(crate) fn add_remote_host(&mut self, name: &str, addr: &str, token: Option<String>) {
        let mut host = HostData::remote(name, addr, true);
        host.token = token;
        self.hosts.insert(name.to_string(), host);
        self.collapsed_hosts.insert(name.to_string());
        self.clamp_selection();
    }

    /// Drop a remote host from the UI; falls back to `local` when it was the active host.
    pub(crate) fn remove_remote_host(&mut self, name: &str) {
        if name == "local" || self.hosts.remove(name).is_none() {
            return;
        }
        self.collapsed_hosts.remove(name);
        self.collapsed_projects.retain(|k| k.host != name);
        self.collapsed_ended_hosts.remove(name);
        self.host_fold_explicit.remove(name);
        if self.host_filter.as_deref() == Some(name) {
            self.host_filter = None;
        }
        if self.active_host == name {
            self.switch_active_host("local");
        }
        self.clamp_selection();
        let count = self.hosts.len();
        if let Some(panel) = self.remotes_panel.as_mut() {
            panel.cursor = panel.cursor.min(count.saturating_sub(1));
        }
    }

    /// Fold offline remote hosts and unfold them once connected, unless the user folded or
    /// unfolded that host by hand. The local host is never auto-folded.
    pub(crate) fn auto_fold_host(&mut self, host: &str) {
        if host == "local" || self.host_fold_explicit.contains(host) {
            return;
        }
        let Some(entry) = self.hosts.get(host) else {
            return;
        };
        let offline = entry.status != crate::hosts::HostStatus::Connected;
        if offline == self.collapsed_hosts.contains(host) {
            return;
        }
        let keep = self.selected_id();
        if offline {
            self.collapsed_hosts.insert(host.to_string());
        } else {
            self.collapsed_hosts.remove(host);
        }
        if let Some(pos) = keep.and_then(|id| self.session_ids().iter().position(|s| *s == id)) {
            self.selected = pos;
        }
        self.clamp_selection();
    }

    pub(crate) fn apply_host_frame(&mut self, host: &str, frame: Frame) {
        let is_active = self.active_host == host;
        match self.hosts.get(host).map(|e| &e.status) {
            Some(crate::hosts::HostStatus::Connected) => {}
            Some(_) => self.set_host_status(host, crate::hosts::HostStatus::Connected),
            None => {
                let mut h = HostData::new(host);
                h.status = crate::hosts::HostStatus::Connected;
                self.hosts.insert(host.to_string(), h);
            }
        }

        match frame {
            Frame::Ready {
                pid,
                version,
                epoch,
            } => {
                if let Some(entry) = self.hosts.get_mut(host) {
                    entry.daemon_epoch = Some(epoch.clone());
                }
                if is_active {
                    self.status = format!("{host} pid={pid} v{version}");
                    self.daemon_epoch = Some(epoch);
                }
            }
            Frame::Snapshot { state } => {
                self.notify.observe_snapshot(&state);
                let prev_id = if self.sidebar_focus.is_none() {
                    self.selected_id()
                } else {
                    None
                };
                let prev_host = self.active_host.clone();
                if let Some(entry) = self.hosts.get_mut(host) {
                    entry.state = *state.clone();
                }
                if is_active {
                    self.state = *state;
                    if self.bus_baselined {
                        self.bus_seen = self.bus_seen.min(self.state.messages.len());
                    } else {
                        // TUI just started: historical messages in the snapshot do not count as unread.
                        self.bus_seen = self.state.messages.len();
                        self.bus_baselined = true;
                    }
                }
                self.restore_selection(prev_id.as_deref(), &prev_host);
            }
            Frame::Record { record } => {
                let selected = self.selected_id();
                let now = now_millis();
                // Our own daemon saved a host that paired with it: show it without a restart.
                let paired = match &record.event {
                    ertangle_core::Event::XHostAudit { audit }
                        if host == "local" && audit.op == "pair_saved" =>
                    {
                        Some(audit.host.clone())
                    }
                    _ => None,
                };
                if let Some(name) = paired {
                    crate::remotes::connect_paired_host(self, &name);
                }
                if let Some(entry) = self.hosts.get_mut(host) {
                    self.notify.observe(
                        &entry.state,
                        &record,
                        selected.as_deref(),
                        self.scope_here,
                        &self.home_project,
                        now,
                    );
                    entry.state.apply(&record);
                }
                if is_active {
                    if let ertangle_core::Event::XHostAudit { audit } = &record.event {
                        if audit.op == "web_pair" {
                            self.status = tr!("Web 裝置「{name}」已完成配對", name = audit.host);
                        }
                    }
                    let before = self.state.messages.len();
                    self.state.apply(&record);
                    // When bus messages hit the cap, older entries are dropped from the front; shift `bus_seen` forward
                    // so unread counts don't undercount (or drop to 0).
                    if matches!(record.event, ertangle_core::Event::BusMessage { .. }) {
                        let dropped = (before + 1).saturating_sub(self.state.messages.len());
                        self.bus_seen = self.bus_seen.saturating_sub(dropped);
                    }
                }
                if !event_changes_session_list(&record.event) {
                    return;
                }
                let prev_id = if self.sidebar_focus.is_none() {
                    selected
                } else {
                    None
                };
                let prev_host = self.active_host.clone();
                if !self.resolve_pending_spawn(host, &record.event) {
                    self.restore_selection(prev_id.as_deref(), &prev_host);
                }
            }
            Frame::Messages { .. }
            | Frame::RelayAck { .. }
            | Frame::RelayRequest { .. } => {}
            // Only the unauthenticated connection a daemon opens for pairing sees these (T162).
            Frame::PairChallenge { .. }
            | Frame::PairResult { .. }
            // Consumed while connecting (T163).
            | Frame::XHostKeyExchange { .. } => {}
            Frame::XHostPair {
                ok,
                pair_id,
                message,
                full_control,
            } => crate::xhost::on_pair(self, ok, pair_id, message, full_control),
            Frame::XHostStatus { status } => crate::xhost::on_status(self, status),
            Frame::XHostPeers { peers } => crate::peers::on_peers(self, peers),
            Frame::PermissionDecision { .. } | Frame::Models { .. } => {}
            Frame::XferProgress { text } => self.status = text,
            Frame::Diff { session, diff, .. } => {
                let raw_lines: Vec<String> = diff.lines().map(|l| l.to_string()).collect();
                let files = parse_files(&raw_lines);
                let (added, removed) = diff_stat(&raw_lines);
                let same_session = self.diff_session.as_deref() == Some(session.as_str());
                if let Some(entry) = self.hosts.get_mut(host) {
                    if entry.diff_session.as_deref() != Some(session.as_str()) {
                        entry.diff_collapsed.clear();
                        entry.diff_cursor = 0;
                    } else {
                        entry
                            .diff_collapsed
                            .retain(|p| files.iter().any(|f| &f.path == p));
                    }
                    entry.diff_session = Some(session.clone());
                    entry.diff_raw_lines = raw_lines.clone();
                    entry.diff_files = files.clone();
                    entry.diff_lines = raw_lines.clone();
                    entry.diff_gutter = build_gutter(&raw_lines);
                    entry.diff_added = added;
                    entry.diff_removed = removed;
                }
                if is_active {
                    if !same_session {
                        self.diff_collapsed.clear();
                        self.diff_cursor = 0;
                    } else {
                        self.diff_collapsed
                            .retain(|p| files.iter().any(|f| &f.path == p));
                    }
                    self.diff_discard_armed = None;
                    self.diff_session = Some(session);
                    self.diff_raw_lines = raw_lines;
                    self.diff_files = files;
                    rebuild_visible_diff(self);
                    crate::search::refresh(self);
                }
            }
            Frame::Worktrees { worktrees } => {
                if let Some(entry) = self.hosts.get_mut(host) {
                    entry.worktrees = worktrees.clone();
                }
                if is_active {
                    self.worktrees = worktrees;
                }
            }
            Frame::QuestionAnswer { .. } => {}
            // Only requested by the `remote-info` CLI; the TUI never asks for it.
            Frame::RemoteInfo { .. } => {}
            Frame::WebPairLink { url } => crate::commands::on_web_pair_link(self, url),
            Frame::Ok { note } => {
                if self
                    .pending_spawn
                    .as_ref()
                    .is_some_and(PendingSpawn::is_expired)
                {
                    self.pending_spawn = None;
                } else if self.pending_spawn.as_ref().is_some_and(|p| p.host == host) {
                    if let Some(id) = note
                        .as_deref()
                        .and_then(|n| ertangle_core::extract_prefixed_id(n, "ses_"))
                        .map(str::to_string)
                    {
                        self.select_or_pend(&id);
                        self.pending_spawn = None;
                    }
                }
                if let Some(n) = note {
                    self.status = if self.has_multiple_hosts() {
                        format!("[{host}] {n}")
                    } else {
                        n
                    };
                }
            }
            Frame::Error { message } => {
                if self
                    .pending_spawn
                    .as_ref()
                    .is_some_and(|p| p.host == host || p.is_expired())
                {
                    self.pending_spawn = None;
                }
                self.status = if self.has_multiple_hosts() {
                    tr!("[{host}] 錯誤：{message}", host = host, message = message)
                } else {
                    tr!("錯誤：{message}", message = message)
                };
            }
            Frame::ShellHistory { .. } => {}
        }
    }

    /// Resolves `pending_spawn` (fallback if `SessionStarted` arrives before `Frame::Ok`; the
    /// daemon emits `SessionStarted` on the broadcast channel before `reply.send(Frame::ok_note)`,
    /// so `Record` and `Ok` can arrive in either order) and `pending_select`.
    fn resolve_pending_spawn(&mut self, host: &str, event: &ertangle_core::Event) -> bool {
        if let ertangle_core::Event::SessionStarted { session } = event {
            if let Some(pending) = &self.pending_spawn {
                if pending.is_expired() {
                    self.pending_spawn = None;
                } else if host == pending.host
                    && session.parent.is_none()
                    && pending.kind.as_ref().is_none_or(|k| &session.kind == k)
                {
                    self.pending_select = Some(session.id.clone());
                    self.pending_spawn = None;
                }
            }
        }
        let started_or_resumed = match event {
            ertangle_core::Event::SessionStarted { session } => Some(session.id.as_str()),
            ertangle_core::Event::SessionStatus { session, status } if status.is_live() => self
                .state_for_host(host)
                .and_then(|st| st.sessions.get(session))
                .map(|_| session.as_str()),
            _ => None,
        };
        if let Some(sid) = started_or_resumed {
            if self.pending_select.as_deref() == Some(sid) {
                self.try_select_session(sid, true);
                self.pending_select = None;
                return true;
            }
        }
        false
    }

    /// Restore selection after a `Snapshot` or session-list-mutating `Record` frame.
    /// Keeps `prev_id` if still visible, prefers a neighbor on `prev_host` if it disappeared,
    /// and never silently switches hosts while `sidebar_focus` is set.
    fn restore_selection(&mut self, prev_id: Option<&str>, prev_host: &str) {
        if self.pending_select.is_some() || self.sidebar_focus.is_some() {
            self.clamp_selection_only();
            return;
        }
        let vis = self.visible_sessions();
        if let Some(id) = prev_id {
            if let Some(idx) = vis.iter().position(|(_, vid)| vid == id) {
                self.selected = idx;
                self.clamp_selection_only();
                return;
            }
            self.clamp_selection_only();
            if vis.get(self.selected).is_some_and(|(h, _)| h != prev_host) {
                if let Some(same_host_idx) = vis
                    .iter()
                    .enumerate()
                    .filter(|(_, (h, _))| h == prev_host)
                    .min_by_key(|(i, _)| i.abs_diff(self.selected))
                    .map(|(i, _)| i)
                {
                    self.selected = same_host_idx;
                }
            }
        } else {
            self.clamp_selection_only();
        }
        let next_id = self.selected_id();
        if next_id.as_deref() != prev_id && self.selected_host() != self.active_host {
            self.sync_active_host_from_selection();
        }
    }

    /// Number of distinct projects (including ended sessions).
    pub(crate) fn project_count(&self) -> usize {
        let mut roots: Vec<&str> = self
            .state
            .sessions
            .values()
            .map(|s| s.project_root())
            .collect();
        roots.sort_unstable();
        roots.dedup();
        roots.len()
    }

    /// Working directory of the selected session (root for file search and `@` completion).
    pub(crate) fn selected_cwd(&self) -> Option<String> {
        let id = self.selected_id()?;
        self.state.sessions.get(&id).map(|s| s.cwd.clone())
    }

    /// Snapshot of the transcript display toggles.
    pub(crate) fn transcript_filter(&self) -> TranscriptFilter {
        TranscriptFilter {
            show_thoughts: self.show_thoughts,
            show_tools: self.show_tools,
            show_long: self.show_long,
        }
    }

    pub(crate) fn search_root(&self) -> std::path::PathBuf {
        crate::attach::search_root(self.selected_cwd().as_deref())
    }

    /// Agent kind id of the selected session (key under `[agents.<id>]` in config).
    pub(crate) fn selected_kind_id(&self) -> Option<String> {
        let id = self.selected_id()?;
        self.state
            .sessions
            .get(&id)
            .map(|s| s.kind.id().to_string())
    }

    pub(crate) fn selected_id(&self) -> Option<SessionId> {
        self.session_ids().get(self.selected).cloned()
    }

    /// All `(host_name, session_id)` pairs with a pending permission or question across all hosts,
    /// ordered deterministically by host order and session tree order.
    pub(crate) fn all_pending_sessions(&self) -> Vec<(String, SessionId)> {
        let mut out = Vec::new();
        for (host, state) in self.host_states() {
            let mut waiting: std::collections::HashSet<&SessionId> = state
                .pending_permissions
                .values()
                .map(|p| &p.session)
                .chain(state.pending_questions.values().map(|q| &q.session))
                .collect();
            if waiting.is_empty() {
                continue;
            }
            for id in Self::tree_order_sessions(state, false, &self.home_project, true) {
                if waiting.remove(&id) {
                    out.push((host.to_string(), id));
                }
            }
            if !waiting.is_empty() {
                let mut rest: Vec<SessionId> = waiting.into_iter().cloned().collect();
                rest.sort();
                for id in rest {
                    out.push((host.to_string(), id));
                }
            }
        }
        out
    }

    /// Next `(host_name, session_id)` that `jump_to_pending()` will focus.
    pub(crate) fn next_pending_target(&self) -> Option<(String, SessionId)> {
        let all = self.all_pending_sessions();
        if all.is_empty() {
            return None;
        }
        if self.sidebar_focus.is_none() {
            if let Some(cur_id) = self.selected_id() {
                let cur = (self.selected_host(), cur_id);
                if let Some(pos) = all.iter().position(|e| *e == cur) {
                    return all.get((pos + 1) % all.len()).cloned();
                }
            }
        }
        let waiting: std::collections::HashSet<(&str, &str)> =
            all.iter().map(|(h, s)| (h.as_str(), s.as_str())).collect();
        let vis = self.visible_sessions();
        let n = vis.len();
        if n > 0 {
            if let Some(found) = (1..=n)
                .filter_map(|step| vis.get((self.selected + step) % n))
                .find(|(h, id)| waiting.contains(&(h.as_str(), id.as_str())))
            {
                return Some(found.clone());
            }
        }
        all.into_iter().next()
    }

    /// Jump to the next session with a pending question or approval across all hosts; questions open the picker directly. Returns whether a jump occurred.
    pub(crate) fn jump_to_pending(&mut self) -> bool {
        let Some((target_host, target_session)) = self.next_pending_target() else {
            self.status = tr!("目前沒有待處理的提問或核准");
            return false;
        };
        self.collapsed_hosts.remove(&target_host);
        let mut cross_project = false;
        let listed = self.is_listed_outside_scope(&target_host, &target_session);
        if let Some(root) = self
            .state_for_host(&target_host)
            .and_then(|s| s.sessions.get(&target_session))
            .map(|s| s.project_root().to_string())
        {
            self.collapsed_projects.remove(&ProjectKey {
                host: target_host.clone(),
                root: root.clone(),
            });
            let logical = self.resolve_logical_project(&target_host, &root);
            self.collapsed_logical_projects.remove(&logical);
            if self.has_multiple_hosts() {
                if self.sidebar_mode == SidebarMode::Scope
                    && !listed
                    && self
                        .effective_project_scope()
                        .as_ref()
                        .is_some_and(|p| *p != logical)
                {
                    self.project_scope = None;
                    self.scope_here = false;
                    cross_project = true;
                }
            } else if target_host == "local"
                && self.scope_here
                && !listed
                && root != self.home_project
            {
                // Pending items in other projects are hidden by the project scope; widen it so `w` still works.
                self.scope_here = false;
                self.project_scope = None;
                cross_project = true;
            }
        }
        if self.host_filter.as_ref().is_some_and(|f| f != &target_host) {
            self.host_filter = None;
        }
        let Some(idx) = self
            .visible_sessions()
            .iter()
            .position(|(h, s)| *h == target_host && *s == target_session)
        else {
            if let Some(q) = self.state_for_host(&target_host).and_then(|s| {
                s.pending_questions
                    .values()
                    .find(|q| q.session == target_session)
                    .cloned()
            }) {
                if target_host != self.active_host {
                    self.switch_active_host(&target_host);
                }
                self.dismissed_questions.clear();
                crate::menu::start_question_picker(self, &q);
                return true;
            }
            return false;
        };
        self.selected = idx;
        self.sidebar_focus = None;
        if target_host != self.active_host {
            self.switch_active_host(&target_host);
        }
        self.view = CenterView::Transcript;
        self.selection = None;
        self.md_cache = None;
        self.transcript_scroll = None;
        // User explicitly jumped here; questions previously dismissed with Esc should reappear.
        self.dismissed_questions.clear();
        let label = self
            .state
            .sessions
            .get(&target_session)
            .map_or_else(|| short(&target_session), |s| s.label.clone());
        self.status = if cross_project {
            tr!(
                "已跳到其他專案的 {label} (已切換為顯示全部專案)",
                label = label
            )
        } else if self.has_multiple_hosts() {
            tr!("已跳到 [{host}] {label}", host = target_host, label = label)
        } else {
            tr!("已跳到 {label}", label = label)
        };
        self.auto_open_question();
        true
    }

    /// Return the unanswered approval request id for the currently selected session.
    pub(crate) fn selected_permission(&self) -> Option<String> {
        let id = self.selected_id()?;
        self.state
            .pending_permissions
            .values()
            .find(|p| p.session == id)
            .map(|p| p.req.clone())
    }

    /// Return the unanswered question for the selected session.
    pub(crate) fn selected_question(&self) -> Option<ertangle_core::UserQuestion> {
        let id = self.selected_id()?;
        self.state
            .pending_questions
            .values()
            .filter(|q| q.session == id)
            .min_by(|a, b| a.id.cmp(&b.id))
            .cloned()
    }

    /// In Normal mode, auto-open the picker if the selected session (or a daemon-level question) has a non-dismissed question.
    pub(crate) fn auto_open_question(&mut self) {
        let pending = &self.state.pending_questions;
        self.dismissed_questions
            .retain(|id| pending.contains_key(id));
        if self.mode != Mode::Normal || self.picker.is_some() {
            return;
        }
        let daemon_q = pending
            .values()
            .filter(|q| {
                !self.state.sessions.contains_key(&q.session)
                    && !self.dismissed_questions.contains(&q.id)
            })
            .min_by(|a, b| a.id.cmp(&b.id))
            .cloned();
        if let Some(q) = daemon_q {
            crate::menu::start_question_picker(self, &q);
            return;
        }
        let Some(id) = self.selected_id() else { return };
        let next = pending
            .values()
            .filter(|q| q.session == id && !self.dismissed_questions.contains(&q.id))
            .min_by(|a, b| a.id.cmp(&b.id))
            .cloned();
        if let Some(q) = next {
            crate::menu::start_question_picker(self, &q);
        }
    }

    pub(crate) fn unread_bus(&self) -> usize {
        if self.bus_visible {
            return 0;
        }
        if !self.scope_here {
            return self.state.messages.len().saturating_sub(self.bus_seen);
        }
        // `bus_seen` is the length of the unfiltered list; when scoped to this project, trailing messages must still be filtered.
        self.state
            .messages
            .iter()
            .enumerate()
            .filter(|(i, m)| *i >= self.bus_seen && self.message_in_scope(m))
            .count()
    }

    /// Whether a bus message belongs to the currently viewed project. Shows all when `scope_here` is off.
    ///
    /// Rules:
    /// * Sender belongs to this project -> show.
    /// * Direct message: recipient belongs to this project -> show; keep if session cannot be resolved (removed).
    /// * Broadcast/channel has no recipient list, only sender; keep if sender is no longer in the list.
    fn message_in_scope(&self, m: &BusMessage) -> bool {
        if !self.scope_here {
            return true;
        }
        let here = |sid: &str| {
            self.state
                .sessions
                .get(sid)
                .is_some_and(|s| s.project_root() == self.home_project)
        };
        if here(&m.from) {
            return true;
        }
        match &m.to {
            Target::Direct(t) => {
                let sid = self
                    .state
                    .resolve_session_id(t)
                    .unwrap_or_else(|| t.clone());
                match self.state.sessions.get(&sid) {
                    Some(s) => s.project_root() == self.home_project,
                    // Session not found (removed): cannot determine, keep it.
                    None => true,
                }
            }
            Target::Broadcast | Target::Channel(_) => !self.state.sessions.contains_key(&m.from),
        }
    }

    /// Messages to display in the Bus panel (filtered by `scope_here`).
    pub(crate) fn visible_messages(&self) -> Vec<&BusMessage> {
        self.state
            .messages
            .iter()
            .filter(|m| self.message_in_scope(m))
            .collect()
    }

    /// Return `[<project_name>] ` badge when `m.project_root` differs from the active session's project or for broadcast/channel messages.
    pub(crate) fn bus_project_badge(&self, m: &BusMessage) -> Option<String> {
        let pr = m.project_root.as_deref()?;
        let active_proj = self
            .selected_id()
            .and_then(|id| self.state.sessions.get(&id))
            .map(|s| s.project_root())
            .unwrap_or(self.home_project.as_str());
        if pr != active_proj || matches!(m.to, Target::Broadcast | Target::Channel(_)) {
            Some(format!("[{}] ", State::project_name_of(pr)))
        } else {
            None
        }
    }

    /// Toggle Bus display: swaps the right column between Project and Bus in 3-column layout; toggles overlay in other layouts.
    pub(crate) fn toggle_bus(&mut self) {
        let on = if self.rendered_layout == LayoutMode::Three {
            self.right_bus = !self.right_bus;
            self.right_bus
        } else {
            !self.bus_overlay
        };
        self.bus_overlay = on;
        self.status = if on {
            tr!("Flow：顯示 (b 或 Esc 關閉)")
        } else {
            tr!("Flow：隱藏")
        };
    }

    pub(crate) fn cycle_layout(&mut self) {
        self.set_layout(self.rendered_layout.next());
    }

    pub(crate) fn set_layout(&mut self, mode: LayoutMode) {
        self.layout_pinned = true;
        self.layout = mode;
        self.rendered_layout = mode;
        self.selection = None;
        self.status = tr!("版面：{layout}", layout = mode.id());
    }

    pub(crate) fn set_layout_auto(&mut self) {
        self.layout_pinned = false;
        self.layout = LayoutMode::Two;
        self.rendered_layout = LayoutMode::Two;
        self.selection = None;
        self.status = tr!("版面：自動");
    }

    pub(crate) fn clamp_selection(&mut self) {
        self.clamp_selection_only();
        self.sync_active_host_from_selection();
    }

    fn clamp_selection_only(&mut self) {
        let n = self.session_ids().len();
        if n == 0 {
            self.selected = 0;
        } else if self.selected >= n {
            self.selected = n - 1;
        }
        if let Some(focus) = self.sidebar_focus.clone() {
            match focus {
                SidebarFocus::EndedFold => {
                    if self.ended_count() == 0 {
                        self.sidebar_focus = None;
                    }
                }
                SidebarFocus::EndedHost(i) => {
                    if !self.has_multiple_hosts()
                        || !self.show_ended
                        || !self
                            .sidebar_rows()
                            .iter()
                            .any(|r| matches!(r, SidebarRow::EndedHost(h) if *h == i))
                    {
                        self.sidebar_focus = None;
                    }
                }
                SidebarFocus::ProjectSwitcher => {}
                SidebarFocus::HostHeader(i) => {
                    if !self.has_multiple_hosts()
                        || !self
                            .sidebar_rows()
                            .iter()
                            .any(|r| matches!(r, SidebarRow::Host(h) if *h == i))
                    {
                        self.sidebar_focus = None;
                    }
                }
                SidebarFocus::ProjectHeader(key) => {
                    if !self.has_multiple_hosts()
                        || !self
                            .sidebar_rows()
                            .iter()
                            .any(|r| matches!(r, SidebarRow::Project(k) if k == &key))
                    {
                        self.sidebar_focus = None;
                    }
                }
                SidebarFocus::LogicalProjectHeader(name) => {
                    if !self.has_multiple_hosts()
                        || !self
                            .sidebar_rows()
                            .iter()
                            .any(|r| matches!(r, SidebarRow::LogicalProject(n) if n == &name))
                    {
                        self.sidebar_focus = None;
                    }
                }
            }
        }
    }

    /// Move sidebar selection from top to bottom: `ProjectSwitcher`, `Sessions` list, and `EndedFold`.
    pub(crate) fn move_selection(&mut self, delta: isize) {
        if delta == 0 {
            return;
        }
        if self.has_multiple_hosts() {
            self.move_selection_grouped(delta);
            return;
        }
        let steps = delta.abs();
        for _ in 0..steps {
            let n = self.visible_sessions().len();
            let ended = self.ended_count();

            if delta > 0 {
                match self.sidebar_focus {
                    Some(SidebarFocus::ProjectSwitcher) => {
                        if n > 0 {
                            self.sidebar_focus = None;
                            self.selected = 0;
                        } else if ended > 0 {
                            self.sidebar_focus = Some(SidebarFocus::EndedFold);
                        }
                    }
                    None => {
                        let live = self.live_visible_count();
                        let at_live_end = self.show_ended && ended > 0 && self.selected + 1 == live;
                        if at_live_end {
                            self.sidebar_focus = Some(SidebarFocus::EndedFold);
                        } else if n > 0 && self.selected + 1 < n {
                            self.selected += 1;
                        } else if ended > 0 && !self.show_ended {
                            self.sidebar_focus = Some(SidebarFocus::EndedFold);
                        }
                    }
                    Some(SidebarFocus::HostHeader(_))
                    | Some(SidebarFocus::ProjectHeader(_))
                    | Some(SidebarFocus::LogicalProjectHeader(_))
                    | Some(SidebarFocus::EndedHost(_)) => self.sidebar_focus = None,
                    Some(SidebarFocus::EndedFold) => {
                        let live = self.live_visible_count();
                        if self.show_ended && n > live {
                            // Expanded: the ended sessions sit right below the fold header.
                            self.sidebar_focus = None;
                            self.selected = live;
                        }
                    }
                }
            } else {
                match self.sidebar_focus {
                    Some(SidebarFocus::ProjectSwitcher) => {}
                    None => {
                        let live = self.live_visible_count();
                        if self.show_ended && ended > 0 && self.selected == live && live > 0 {
                            self.sidebar_focus = Some(SidebarFocus::EndedFold);
                        } else if self.selected > 0 {
                            self.selected = self.selected.saturating_sub(1);
                        } else {
                            self.sidebar_focus = Some(SidebarFocus::ProjectSwitcher);
                        }
                    }
                    Some(SidebarFocus::HostHeader(_))
                    | Some(SidebarFocus::ProjectHeader(_))
                    | Some(SidebarFocus::LogicalProjectHeader(_))
                    | Some(SidebarFocus::EndedHost(_)) => self.sidebar_focus = None,
                    Some(SidebarFocus::EndedFold) => {
                        let live = self.live_visible_count();
                        let last = if self.show_ended { live } else { n };
                        if last > 0 {
                            self.sidebar_focus = None;
                            self.selected = last - 1;
                        } else {
                            self.sidebar_focus = Some(SidebarFocus::ProjectSwitcher);
                        }
                    }
                }
            }
        }
    }

    /// `move_selection` for the host-grouped sidebar: walks `sidebar_rows()`, landing on
    /// host headers too; moving up from the first row focuses the project switcher.
    fn move_selection_grouped(&mut self, delta: isize) {
        for _ in 0..delta.unsigned_abs() {
            let rows = self.sidebar_rows();
            let Some(first) = rows.first().cloned() else {
                return;
            };
            let pos = self
                .current_sidebar_row()
                .and_then(|cur| rows.iter().position(|r| *r == cur));
            let target = match (pos, delta > 0) {
                (None, true) => Some(first),
                (None, false) => None,
                (Some(p), true) => rows.get(p + 1).cloned(),
                (Some(0), false) => {
                    if self.sidebar_mode == SidebarMode::Scope {
                        self.sidebar_focus = Some(SidebarFocus::ProjectSwitcher);
                    }
                    None
                }
                (Some(p), false) => rows.get(p - 1).cloned(),
            };
            if let Some(row) = target {
                self.focus_sidebar_row(&row);
            }
        }
    }

    /// Open the project picker overlay (`p`); the compact switcher has no list to focus.
    pub(crate) fn toggle_projects_focus(&mut self) {
        self.sidebar_focus = None;
        crate::menu::start_project_picker(self);
    }

    /// Activate the currently focused sidebar item:
    /// - `EndedFold`: toggle `show_ended`; if expanded, move focus to the first ended session.
    /// - `ProjectSwitcher`: open the project picker.
    pub(crate) fn activate_sidebar_focus(&mut self) {
        let Some(focus) = self.sidebar_focus.clone() else {
            return;
        };
        match focus {
            SidebarFocus::EndedFold => {
                let was_expanded = self.show_ended;
                self.show_ended = !self.show_ended;
                if !was_expanded {
                    let live_count = self.visible_sessions_with(false).len();
                    let total_count = self.visible_sessions_with(true).len();
                    self.sidebar_focus = None;
                    if total_count > live_count {
                        self.selected = live_count;
                    }
                    self.status = tr!("已展開已結束的 session，E 摺疊");
                } else {
                    self.sidebar_focus = Some(SidebarFocus::EndedFold);
                    self.clamp_selection();
                    self.status = tr!(
                        "已摺疊已結束的 session ({n})，E 展開",
                        n = self.ended_count()
                    );
                }
            }
            SidebarFocus::EndedHost(i) => self.toggle_ended_host_collapsed(i),
            SidebarFocus::ProjectSwitcher => {
                self.sidebar_focus = None;
                crate::menu::start_project_picker(self);
            }
            SidebarFocus::HostHeader(i) => self.toggle_host_collapsed(i),
            SidebarFocus::ProjectHeader(key) => self.toggle_project_collapsed(&key),
            SidebarFocus::LogicalProjectHeader(name) => {
                self.toggle_logical_project_collapsed(&name);
            }
        }
    }

    /// Record `root` as the most recently opened project.
    pub(crate) fn record_recent_project(&mut self, root: &str) {
        if root.is_empty() {
            return;
        }
        self.recent_projects.retain(|r| r != root);
        self.recent_projects.insert(0, root.to_string());
    }

    /// Switch `home_project` / `active_project` to `root` and scope the view to it.
    pub(crate) fn switch_to_project_root(&mut self, root: &str, name: &str) {
        self.unhide_project(root);
        if self.active_host != "local" && self.hosts.contains_key("local") {
            self.switch_active_host("local");
        }
        self.active_project = std::path::PathBuf::from(root);
        self.home_project = root.to_string();
        self.record_recent_project(root);
        self.scope_here = true;
        let logical = self.resolve_logical_project("local", root);
        self.project_scope = Some(logical);
        self.sidebar_focus = None;
        self.selected = 0;
        self.selection = None;
        self.md_cache = None;
        self.rebuild_pending = true;
        self.clamp_selection();
        self.status = tr!("已切換專案：{project}", project = name);
    }

    /// Scope the multi-host view to logical project `logical`, preserving `host_filter`
    /// unless `host_filter` does not contain `logical` (in which case `host_filter` is cleared).
    pub(crate) fn switch_to_logical_project(&mut self, logical: &str) {
        if self.sidebar_mode == SidebarMode::HostTree {
            self.sidebar_mode = SidebarMode::Scope;
            let _ = ertangle_daemon::config::Config::set_tui_sidebar_mode(
                &self.global_config_path,
                self.sidebar_mode.id(),
            );
        }
        self.project_scope = Some(logical.to_string());
        self.scope_here = true;
        self.collapsed_logical_projects.remove(logical);
        if let Some(ref hf) = self.host_filter {
            let exists_on_host = self.state_for_host(hf).is_some_and(|st| {
                st.sessions
                    .values()
                    .any(|s| self.resolve_logical_project(hf, s.project_root()) == logical)
            }) || (*hf == "local"
                && !self.home_project.is_empty()
                && self.resolve_logical_project("local", &self.home_project) == logical)
                || self
                    .project_map()
                    .get(logical)
                    .is_some_and(|m| m.contains_key(hf));
            if !exists_on_host {
                self.host_filter = None;
            }
        }
        self.sidebar_focus = None;
        self.selected = 0;
        self.selection = None;
        self.md_cache = None;
        self.rebuild_pending = true;
        self.clamp_selection();
        self.status = tr!("已切換專案：{project}", project = logical);
    }

    /// Whether `root` was removed from the project list and should stay out of it.
    /// The active scoped project is never hidden so the current view stays visible.
    pub(crate) fn is_project_hidden(&self, root: &str) -> bool {
        !(self.scope_here && root == self.home_project)
            && self.hidden_projects.iter().any(|h| h == root)
    }

    /// Number of live local sessions whose project root is `root`.
    pub(crate) fn project_live_count(&self, root: &str) -> usize {
        self.state
            .sessions
            .values()
            .filter(|s| s.status.is_live() && s.project_root() == root)
            .count()
    }

    /// Whether any local session (active or archived) still references `root`, which would make
    /// it reappear in the project picker unless it is recorded as hidden.
    fn project_has_sessions(&self, root: &str) -> bool {
        self.state
            .sessions
            .values()
            .chain(self.state.archived_sessions.values())
            .any(|s| s.project_root() == root)
    }

    /// Remove `root` from the project list (picker `Ctrl-D` / `Delete`).
    ///
    /// Refuses when the project still has live sessions so active work is never orphaned.
    /// Otherwise drops it from recent projects, persists the removal to the global config, and
    /// switches to "All Projects" if it was the active scope. Returns the status message.
    pub(crate) fn remove_project(&mut self, root: &str) -> Result<String, String> {
        let name = project_name(root, &[]);
        let live = self.project_live_count(root);
        if live > 0 {
            return Err(tr!(
                "專案 {project} 仍有 {n} 個執行中的 session，請先停止或結束後再移除",
                project = name,
                n = live
            ));
        }
        self.recent_projects.retain(|r| r != root);
        if !self.hidden_projects.iter().any(|h| h == root) {
            self.hidden_projects.push(root.to_string());
        }
        let hide = self.project_has_sessions(root);
        let persisted = ertangle_daemon::config::Config::forget_tui_project(
            &self.global_config_path,
            root,
            hide,
        );
        if self.scope_here && self.home_project == root {
            self.scope_here = false;
            self.sidebar_focus = None;
            self.selected = 0;
            self.selection = None;
            self.md_cache = None;
            self.rebuild_pending = true;
            self.clamp_selection();
        }
        match persisted {
            Ok(()) => Ok(tr!("已從專案清單移除：{project}", project = name)),
            Err(e) => Ok(tr!(
                "已從專案清單移除：{project} (寫入設定檔失敗：{err})",
                project = name,
                err = e
            )),
        }
    }

    /// Un-hide `root` after the user explicitly opens it again (in memory and in the global config).
    pub(crate) fn unhide_project(&mut self, root: &str) {
        let before = self.hidden_projects.len();
        self.hidden_projects.retain(|h| h != root);
        if self.hidden_projects.len() != before {
            // Best effort: a failed write only means the project may stay hidden next launch.
            let _ = ertangle_daemon::config::Config::remember_tui_project(
                &self.global_config_path,
                root,
                false,
            );
        }
    }

    /// Register the startup directory `root` as a known project and scope the view to it.
    pub(crate) fn adopt_startup_project(&mut self, root: &str) {
        self.hidden_projects.retain(|h| h != root);
        let name = project_name(root, &[]);
        self.switch_to_project_root(root, &name);
        if let Err(e) = ertangle_daemon::config::Config::remember_tui_project(
            &self.global_config_path,
            root,
            true,
        ) {
            self.status = tr!(
                "已切換專案：{project} (寫入設定檔失敗：{err})",
                project = name,
                err = e
            );
        }
    }

    /// Known project roots: `[tui].projects` plus roots of local sessions (active or archived),
    /// excluding hidden ones.
    pub(crate) fn known_project_roots(&self, cfg_projects: &[String]) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let roots = cfg_projects.iter().map(String::as_str).chain(
            self.state
                .sessions
                .values()
                .chain(self.state.archived_sessions.values())
                .map(|s| s.project_root()),
        );
        for r in roots {
            let r = r.trim();
            if !r.is_empty()
                && !self.hidden_projects.iter().any(|h| h == r)
                && !out.iter().any(|o| o == r)
            {
                out.push(r.to_string());
            }
        }
        out
    }

    /// Run once after the first local snapshot: when launched without `--project` from a
    /// directory that is not a known project, ask before adopting it (T147).
    pub(crate) fn check_startup_project(&mut self, cfg_projects: &[String]) {
        let Some(root) = self.startup_project_check.take() else {
            return;
        };
        let known = self.known_project_roots(cfg_projects);
        if known.iter().any(|k| k == &root) || self.picker.is_some() {
            return;
        }
        let others = known.iter().filter(|k| *k != &root).count();
        crate::menu::start_startup_project_prompt(self, root, others);
    }

    /// Collapse the currently focused sidebar item: if on `EndedFold` and expanded, collapse it.
    pub(crate) fn collapse_sidebar_focus(&mut self) {
        match self.sidebar_focus.clone() {
            Some(SidebarFocus::HostHeader(i)) => {
                let folded = self
                    .host_name_at(i)
                    .is_some_and(|h| self.collapsed_hosts.contains(h));
                if !folded {
                    self.toggle_host_collapsed(i);
                }
            }
            Some(SidebarFocus::ProjectHeader(key)) => {
                if !self.collapsed_projects.contains(&key) {
                    self.toggle_project_collapsed(&key);
                }
            }
            Some(SidebarFocus::LogicalProjectHeader(name)) => {
                if !self.collapsed_logical_projects.contains(&name) {
                    self.toggle_logical_project_collapsed(&name);
                }
            }
            Some(SidebarFocus::EndedHost(i)) => {
                let folded = self
                    .host_name_at(i)
                    .is_some_and(|h| self.collapsed_ended_hosts.contains(h));
                if !folded {
                    self.toggle_ended_host_collapsed(i);
                }
            }
            Some(SidebarFocus::EndedFold) if self.show_ended => {
                self.show_ended = false;
                self.clamp_selection();
                self.status = tr!(
                    "已摺疊已結束的 session ({n})，E 展開",
                    n = self.ended_count()
                );
            }
            _ => {}
        }
    }

    /// Printable char received in `Normal` mode: don't type it, but clearly hint to enter input mode first.
    /// Users often forget to press `i` or Enter and think the app is frozen when nothing happens.
    pub(crate) fn nudge_input(&mut self) {
        self.input_nudge = Some(std::time::Instant::now());
        self.status = tr!(
            "目前是命令模式：按 {keys} 才能輸入文字",
            keys = self.input_key_hint()
        );
    }

    /// Whether the "Press i or Enter first" hint is currently shown (appears briefly after pressing an unbound char).
    pub(crate) fn input_nudging(&self) -> bool {
        self.input_nudge
            .is_some_and(|t| t.elapsed() < INPUT_NUDGE_DURATION)
    }

    /// Whether pressing Enter in this view enters input mode (`Diff` / `Tasks` / `Grid` use Enter for other actions).
    pub(crate) fn enter_opens_input(&self) -> bool {
        !matches!(
            self.view,
            CenterView::Diff | CenterView::Tasks | CenterView::Grid | CenterView::Flow
        )
    }

    /// Key hint in the nudge text: views where Enter doesn't enter input mode only mention `i`.
    pub(crate) fn input_key_hint(&self) -> String {
        if self.enter_opens_input() {
            tr!("i 或 Enter")
        } else {
            tr!("i")
        }
    }

    /// Enter `Prompt` input mode (clears input box and puts cursor at start).
    pub(crate) fn start_prompt(&mut self) {
        self.mode = Mode::Prompt;
        self.input.clear();
        self.input_cursor = 0;
        self.input_sel = None;
    }

    /// Get a location description for the current diff cursor line (`file :: line_content`).
    pub(crate) fn current_diff_location(&self) -> String {
        if self.diff_lines.is_empty() {
            return "diff".into();
        }
        let idx = self
            .diff_cursor
            .min(self.diff_lines.len().saturating_sub(1));
        let current_file = if let Some((_, _, path)) = crate::diff::current_file_progress(self) {
            path
        } else {
            let mut file = "unknown";
            if let Some(slice) = self.diff_lines.get(..=idx) {
                for l in slice {
                    if let Some(rest) = l.strip_prefix("+++ b/") {
                        file = rest.trim();
                    } else if let Some(rest) = l.strip_prefix("diff --git ") {
                        file = rest.trim();
                    }
                }
            }
            file.to_string()
        };
        let line_text = self.diff_lines.get(idx).map_or("", |l| l.as_str()).trim();
        format!("{current_file} (L{}: {})", idx + 1, truncate(line_text, 48))
    }

    /// Switch the active project, refresh related state, and persist it to the global config.
    pub(crate) fn set_active_project(&mut self, path: &std::path::Path) -> Result<(), String> {
        if !path.exists() || !path.is_dir() {
            return Err(tr!("路徑不存在或不是目錄：{path}", path = path.display()));
        }
        let canonical = path
            .canonicalize()
            .map_err(|e| format!("{}: {}", tr!("無法解析路徑"), e))?;
        let root_str = home_project(&canonical);
        let root_path = std::path::PathBuf::from(&root_str);

        self.unhide_project(&root_str);
        self.active_project = root_path;
        self.home_project = root_str.clone();
        self.record_recent_project(&root_str);
        self.scope_here = true;
        self.project_scope = Some(self.resolve_logical_project("local", &root_str));
        self.selection = None;
        self.selected = 0;
        self.md_cache = None;
        self.rebuild_pending = true;

        self.status = tr!(
            "已切換專案：{project}",
            project = project_name(&self.home_project, &[])
        );
        Ok(())
    }
}

pub(crate) fn main_pane_text(app: &App) -> String {
    match app.view {
        CenterView::Transcript => {
            let active = app
                .selected_id()
                .and_then(|id| app.state.sessions.get(&id))
                .map(|s| s.active_tools.as_slice())
                .unwrap_or(&[]);
            app.selected_id()
                .and_then(|id| app.state.transcripts.get(&id))
                .map(|buf| {
                    visible_transcript(buf.iter(), &app.transcript_filter(), active).join("\n")
                })
                .unwrap_or_default()
        }
        CenterView::Diff => app.diff_lines.join("\n"),
        CenterView::Worktrees => app
            .worktrees
            .iter()
            .map(|w| {
                format!(
                    "{} @{} {} {} ({})",
                    w.label,
                    w.branch,
                    if w.live { "live" } else { "exited" },
                    w.summary,
                    w.path
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
        CenterView::Tasks => crate::tasks::tasks_text(app),
        CenterView::Grid | CenterView::Flow => String::new(),
    }
}

struct ToolRun<'a> {
    calls: usize,
    ok: usize,
    last: Cow<'a, str>,
    prev_completed: Option<Cow<'a, str>>,
}

/// Prompt and shell output blocks longer than this many lines are folded.
pub(crate) const LONG_BLOCK_LINES: usize = 12;

/// First 60 characters of `text`, with an ellipsis when truncated.
fn fold_preview(text: &str) -> String {
    let mut chars = text.trim().chars();
    let preview: String = chars.by_ref().take(60).collect();
    if chars.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    }
}

enum Block<'a> {
    Line(&'a String),
    Folded(String),
}

/// Number of lines in the prompt starting at `lines[0]` (0 if it is not a prompt line).
fn prompt_block_len(lines: &[&String]) -> usize {
    match lines.split_first() {
        Some((first, rest)) if ertangle_core::parse_prompt_line(first).is_some() => rest
            .iter()
            .take_while(|l| l.starts_with("  "))
            .count()
            .saturating_add(1),
        _ => 0,
    }
}

/// Number of lines in the shell output (fenced text followed by `[exit N]`) starting at
/// `lines[0]`, or 0. The output may contain fences of its own, so only a bare fence directly
/// before `[exit ` closes the block. Scanning stops at the next prompt so unrelated fences are
/// not joined.
pub(crate) fn shell_block_len<'a>(lines: impl IntoIterator<Item = &'a String>) -> usize {
    let mut lines = lines.into_iter();
    if lines.next().map(String::as_str) != Some("```text") {
        return 0;
    }
    let mut after_fence = false;
    for (i, line) in lines.enumerate() {
        if after_fence && line.starts_with("[exit ") {
            // `i` counts from the second line of the block.
            return i.saturating_add(2);
        }
        if ertangle_core::parse_prompt_line(line).is_some() {
            break;
        }
        after_fence = line == "```";
    }
    0
}

/// Replace over-long prompt and shell output blocks with summary lines.
fn fold_long_blocks<'a>(lines: &[&'a String]) -> Vec<Block<'a>> {
    let mut out = Vec::with_capacity(lines.len());
    let mut rest = lines;
    while let Some((&first, tail)) = rest.split_first() {
        let prompt = prompt_block_len(rest);
        let shell = shell_block_len(rest.iter().copied());
        let len = prompt.max(shell);
        if len <= LONG_BLOCK_LINES {
            out.push(Block::Line(first));
            rest = tail;
            continue;
        }
        let (block, after) = rest.split_at(len.min(rest.len()));
        if prompt > 0 {
            // Keep the speaker mark so the summary is still styled and parsed as a prompt.
            let text = ertangle_core::parse_prompt_line(first).map_or("", |(_, t)| t);
            let mark = first.strip_suffix(text).unwrap_or("");
            let summary = tr!(
                "⋯ 長訊息 ({n} 行 · 按 U 展開) · {preview}",
                n = len,
                preview = fold_preview(text)
            );
            out.push(Block::Folded(format!("{mark}{summary}")));
        } else {
            let preview = block.get(1).map_or("", |l| l.as_str());
            out.push(Block::Folded(tr!(
                "⋯ Shell 輸出 ({n} 行 · 按 U 展開) · {preview}",
                n = len,
                preview = fold_preview(preview)
            )));
            if let Some(&exit) = block.last() {
                out.push(Block::Line(exit));
            }
        }
        rest = after;
    }
    out
}

/// Display toggles deciding which parts of a transcript are shown in full.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TranscriptFilter {
    pub(crate) show_thoughts: bool,
    pub(crate) show_tools: bool,
    pub(crate) show_long: bool,
}

/// Filter the transcript by display settings. Consecutive thought lines fold into a single
/// summary when hidden; consecutive tool calls/results fold when tools are collapsed
/// (failed `✗` lines stay visible). Long prompts and shell output fold into a summary unless
/// `show_long` is set. An unfinished tool call is always shown on its own at
/// the bottom instead of being folded into the summary.
pub(crate) fn visible_transcript<'a>(
    lines: impl Iterator<Item = &'a String>,
    filter: &TranscriptFilter,
    active_tools: &[ertangle_core::ActiveTool],
) -> Vec<Cow<'a, str>> {
    let mut out: Vec<Cow<'a, str>> = Vec::with_capacity(lines.size_hint().0);
    let mut run: Option<ToolRun<'a>> = None;
    let mut thought_run: Option<(usize, &'a str)> = None;
    fn flush<'a>(out: &mut Vec<Cow<'a, str>>, run: &mut Option<ToolRun<'a>>) {
        if let Some(r) = run.take() {
            if r.calls == 1 {
                out.push(r.last);
            } else {
                let last_str = r.last.trim_start_matches("▸ ");
                out.push(Cow::Owned(tr!(
                    "▸ 工具 ×{calls} (✓{ok})· 最後：{last}",
                    calls = r.calls,
                    ok = r.ok,
                    last = last_str
                )));
            }
        }
    }
    fn flush_thoughts<'a>(out: &mut Vec<Cow<'a, str>>, run: &mut Option<(usize, &'a str)>) {
        if let Some((count, last)) = run.take() {
            let preview = fold_preview(last);
            if preview.is_empty() {
                out.push(Cow::Owned(tr!("⋯ 思考 ({n} 行)", n = count)));
            } else {
                out.push(Cow::Owned(tr!(
                    "⋯ 思考 ({n} 行) · {last}",
                    n = count,
                    last = preview
                )));
            }
        }
    }
    let blocks = if filter.show_long {
        lines.map(Block::Line).collect()
    } else {
        fold_long_blocks(&lines.collect::<Vec<_>>())
    };
    for block in blocks {
        let l = match block {
            Block::Line(l) => l,
            Block::Folded(summary) => {
                flush_thoughts(&mut out, &mut thought_run);
                flush(&mut out, &mut run);
                out.push(Cow::Owned(summary));
                continue;
            }
        };
        if let Some(rest) = strip_thought_prefix(l) {
            if filter.show_thoughts {
                flush_thoughts(&mut out, &mut thought_run);
                out.push(Cow::Borrowed(l.as_str()));
            } else {
                let count = thought_run.map_or(1, |(n, _)| n + 1);
                let last = if rest.trim().is_empty() {
                    thought_run.map_or("", |(_, last)| last)
                } else {
                    rest
                };
                thought_run = Some((count, last));
            }
            continue;
        }
        flush_thoughts(&mut out, &mut thought_run);
        if filter.show_tools {
            out.push(Cow::Borrowed(l.as_str()));
        } else if l.starts_with("▸ ") {
            let (calls, ok, prev) = match run.take() {
                Some(r) => (r.calls + 1, r.ok, Some(r.last)),
                None => (1, 0, None),
            };
            run = Some(ToolRun {
                calls,
                ok,
                last: Cow::Borrowed(l.as_str()),
                prev_completed: prev,
            });
        } else if l.starts_with("  ✓") {
            if let Some(r) = run.as_mut() {
                r.ok += 1;
            }
        } else {
            flush(&mut out, &mut run);
            out.push(Cow::Borrowed(l.as_str()));
        }
    }

    flush_thoughts(&mut out, &mut thought_run);

    // Calls still in flight take the status line; launched subagents only fill it when idle.
    let in_flight = active_tools.iter().rev().find(|t| !t.launched);
    if let Some(tool) = in_flight.or_else(|| active_tools.last()) {
        // A launched call already has its result line, so the run must not drop it.
        if tool.launched {
            flush(&mut out, &mut run);
        }
        let elapsed_secs = (ertangle_core::now_millis().saturating_sub(tool.started_ms)) / 1000;
        let tag = if tool.launched {
            "subagent·launched"
        } else if tool.is_subagent {
            "subagent"
        } else {
            &tr!("執行中")
        };
        let sum_part = if tool.summary.is_empty() {
            String::new()
        } else {
            format!(": {}", tool.summary)
        };
        let active_line = format!("▸ [{tag}] {}{sum_part} ({elapsed_secs}s)", tool.name);

        if tool.launched {
            out.push(Cow::Owned(active_line));
        } else if filter.show_tools {
            if let Some(last) = out.last_mut() {
                if last.starts_with("▸ ") {
                    *last = Cow::Owned(active_line);
                } else {
                    out.push(Cow::Owned(active_line));
                }
            } else {
                out.push(Cow::Owned(active_line));
            }
        } else if let Some(r) = run.take() {
            let completed_calls = r.calls.saturating_sub(1);
            if completed_calls == 1 {
                if let Some(p) = r.prev_completed {
                    out.push(p);
                }
            } else if completed_calls > 1 {
                let last_str = r
                    .prev_completed
                    .as_deref()
                    .unwrap_or("")
                    .trim_start_matches("▸ ");
                out.push(Cow::Owned(tr!(
                    "▸ 工具 ×{calls} (✓{ok})· 最後：{last}",
                    calls = completed_calls,
                    ok = r.ok,
                    last = last_str
                )));
            }
            out.push(Cow::Owned(active_line));
        } else {
            out.push(Cow::Owned(active_line));
        }
    } else {
        flush(&mut out, &mut run);
    }
    out
}

/// Flip one display toggle, drop state derived from the old rendering and report the new value.
fn toggle_view(app: &mut App, flag: fn(&mut App) -> &mut bool, on: String, off: String) {
    let value = flag(app);
    *value = !*value;
    let enabled = *value;
    app.md_cache = None;
    app.selection = None;
    app.status = if enabled { on } else { off };
}

/// Toggle whether to expand every tool call.
pub(crate) fn toggle_tools(app: &mut App) {
    toggle_view(
        app,
        |a| &mut a.show_tools,
        tr!("工具：展開 (每筆呼叫都顯示，按 O 摺疊)"),
        tr!("工具：摺疊 (連續呼叫合成一行，按 O 展開)"),
    );
}

/// Toggle whether individual thought lines are expanded or folded into a summary.
pub(crate) fn toggle_thoughts(app: &mut App) {
    toggle_view(
        app,
        |a| &mut a.show_thoughts,
        tr!("思考顯示：開 (展開完整思考內容)"),
        tr!("思考顯示：關 (摺疊為單行摘要，按 T 展開)"),
    );
}

/// Toggle whether long prompts and shell output are expanded.
pub(crate) fn toggle_long(app: &mut App) {
    toggle_view(
        app,
        |a| &mut a.show_long,
        tr!("長訊息：展開 (按 U 摺疊)"),
        tr!("長訊息：摺疊 (按 U 展開)"),
    );
}

/// Page-scroll the transcript: `dir < 0` up, `dir > 0` down; resumes follow-latest at the bottom.
pub(crate) fn scroll_transcript(app: &mut App, dir: i32) {
    let page = app.transcript_viewport.max(1);
    let max_off = app.transcript_total.saturating_sub(app.transcript_viewport);
    let cur = match app.transcript_scroll {
        Some(o) => o.min(max_off),
        None => max_off,
    };
    let next = if dir < 0 {
        cur.saturating_sub(page)
    } else {
        (cur + page).min(max_off)
    };
    if next >= max_off {
        app.transcript_scroll = None;
        app.status = tr!("逐字稿：跟隨最新");
    } else {
        app.transcript_scroll = Some(next);
        app.status = tr!("逐字稿：第 {next} 行 (End 回到最新)", next = next);
    }
}

/// Scroll by lines (used by mouse wheel); resumes follow-latest at the bottom.
pub(crate) fn scroll_transcript_lines(app: &mut App, delta: i32) {
    let max_off = app.transcript_total.saturating_sub(app.transcript_viewport);
    let cur = app.transcript_scroll.unwrap_or(max_off).min(max_off);
    let next = if delta < 0 {
        cur.saturating_sub(delta.unsigned_abs() as usize)
    } else {
        (cur + delta as usize).min(max_off)
    };
    if next >= max_off {
        app.transcript_scroll = None;
    } else {
        app.transcript_scroll = Some(next);
    }
}

pub(crate) fn truncate(s: &str, max: usize) -> String {
    let s = s.replace('\n', " ");
    if s.chars().count() <= max {
        s
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Truncate by display width (wide CJK chars count as 2 columns), ending with `…` on overflow.
pub(crate) fn truncate_width(s: &str, max: usize) -> String {
    let s = s.replace('\n', " ");
    if UnicodeWidthStr::width(s.as_str()) <= max {
        return s;
    }
    let mut out = String::new();
    let mut w = 0usize;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if w + cw + 1 > max {
            break;
        }
        w += cw;
        out.push(c);
    }
    out.push('…');
    out
}

pub(crate) fn short(id: &str) -> String {
    id.rsplit('_')
        .next()
        .unwrap_or(id)
        .chars()
        .take(6)
        .collect()
}

/// Project root: top-level of the git repo containing cwd, or cwd itself if not in a repo.
pub(crate) fn home_project(cwd: &std::path::Path) -> String {
    let top = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());
    top.unwrap_or_else(|| cwd.to_string_lossy().to_string())
}

/// Project display name: last path segment; include parent segment to disambiguate when two projects share a name.
pub(crate) fn project_name(root: &str, all_roots: &[&str]) -> String {
    let base = |p: &str| {
        std::path::Path::new(p)
            .file_name()
            .map_or_else(|| p.to_string(), |n| n.to_string_lossy().to_string())
    };
    let name = base(root);
    let clash = all_roots.iter().any(|r| *r != root && base(r) == name);
    if clash {
        let parent = std::path::Path::new(root)
            .parent()
            .map(|p| base(&p.to_string_lossy()))
            .unwrap_or_default();
        format!("{parent}/{name}")
    } else {
        name
    }
}

/// Stable palette index for a project root; pair with [`crate::theme::Theme::project_color`].
pub(crate) fn project_color_index(root: &str) -> usize {
    let h = root
        .bytes()
        .fold(5381u32, |h, b| h.wrapping_mul(33).wrapping_add(b as u32));
    h as usize
}

/// Toggles the Flow view, remembering the view to return to (T76).
pub(crate) fn toggle_flow(app: &mut App) {
    app.selection = None;
    if app.view == CenterView::Flow {
        app.view = app.flow_return;
    } else {
        app.flow_return = app.view;
        app.view = CenterView::Flow;
    }
}

/// Expands or collapses the "ended" group of the session sidebar (`None` toggles).
pub(crate) fn toggle_ended(app: &mut App, show: Option<bool>) {
    // Keep the selection on the same session when rows appear/disappear.
    let keep = app.selected_id();
    app.show_ended = show.unwrap_or(!app.show_ended);
    if app.sidebar_focus == Some(SidebarFocus::EndedFold) && app.ended_count() == 0 {
        app.sidebar_focus = None;
    }
    app.selected = keep
        .and_then(|id| app.session_ids().iter().position(|s| *s == id))
        .unwrap_or(0);
    app.clamp_selection();
    app.status = if app.show_ended {
        tr!("已展開已結束的 session，E 摺疊")
    } else {
        tr!(
            "已摺疊已結束的 session ({n})，E 展開",
            n = app.ended_count()
        )
    };
}

pub(crate) fn toggle_scope(app: &mut App, here: Option<bool>) {
    if app.has_multiple_hosts() {
        if app.sidebar_mode == SidebarMode::HostTree {
            app.sidebar_mode = SidebarMode::Scope;
            let _ = ertangle_daemon::config::Config::set_tui_sidebar_mode(
                &app.global_config_path,
                app.sidebar_mode.id(),
            );
        }
        let target_here = here.unwrap_or(app.effective_project_scope().is_none());
        if target_here {
            let logical = app.home_logical_project();
            app.project_scope = logical.clone();
            app.scope_here = logical.is_some();
        } else {
            app.project_scope = None;
            app.scope_here = false;
        }
        app.sidebar_focus = None;
        app.selected = 0;
        app.md_cache = None;
        app.selection = None;
        app.clamp_selection();
        app.status = match &app.project_scope {
            Some(proj) => tr!(
                "只顯示本專案的 session、Bus 訊息與任務 ({project})，P 顯示全部",
                project = proj
            ),
            None => tr!("顯示全部專案的 session、Bus 訊息與任務，P 只看本專案"),
        };
        return;
    }
    app.scope_here = here.unwrap_or(!app.scope_here);
    app.project_scope = if app.scope_here {
        app.home_logical_project()
    } else {
        None
    };
    app.sidebar_focus = None;
    app.selected = 0;
    app.md_cache = None;
    app.selection = None;
    app.status = if app.scope_here {
        tr!(
            "只顯示本專案的 session、Bus 訊息與任務 ({project})，P 顯示全部",
            project = project_name(&app.home_project, &[])
        )
    } else {
        tr!("顯示全部專案的 session、Bus 訊息與任務，P 只看本專案")
    };
}

/// Whether `root` is the user's home directory or a filesystem root / system directory that
/// should never silently become a project (`/`, `/etc`, `/usr`, `/tmp`, `/var`, `/opt`, ...).
pub(crate) fn is_home_or_system_dir(root: &str, home: Option<&std::path::Path>) -> bool {
    const SYSTEM: &[&str] = &[
        "/",
        "/etc",
        "/usr",
        "/tmp",
        "/var",
        "/opt",
        "/bin",
        "/sbin",
        "/lib",
        "/boot",
        "/dev",
        "/proc",
        "/sys",
        "/root",
        "/home",
        "/mnt",
        "/media",
        "/srv",
        "/private/tmp",
        "/Users",
        "/System",
        "/Library",
        "/Applications",
    ];
    let trimmed = if root.len() > 1 {
        root.trim_end_matches('/')
    } else {
        root
    };
    if SYSTEM.contains(&trimmed) {
        return true;
    }
    home.is_some_and(|h| std::path::Path::new(trimmed) == h)
}

/// Resolve the startup project: CLI flag > the directory ertangle was launched from.
///
/// A previously switched-to project is deliberately not restored: reopening in a folder must
/// show that folder, otherwise users get dropped into an unrelated project.
pub(crate) fn resolve_active_project(
    flag: Option<&std::path::Path>,
    cwd: &std::path::Path,
) -> std::path::PathBuf {
    if let Some(p) = flag {
        if p.is_dir() {
            if let Ok(canon) = p.canonicalize() {
                return std::path::PathBuf::from(home_project(&canon));
            }
            return std::path::PathBuf::from(home_project(p));
        }
    }
    if let Ok(canon) = cwd.canonicalize() {
        return std::path::PathBuf::from(home_project(&canon));
    }
    std::path::PathBuf::from(home_project(cwd))
}

/// How long a looked-up branch is shown before it is refreshed.
const BRANCH_TTL: std::time::Duration = std::time::Duration::from_secs(3);

/// `cwd -> git branch` cache whose lookups run on background threads.
///
/// `git rev-parse` was previously run synchronously from `draw`. On slow filesystems (e.g. NTFS
/// through FUSE under heavy build IO) it can stall for seconds, freezing input and redraws. Lookups
/// now run in the background; until the first result arrives the branch is shown as unknown, and
/// afterwards the stale value is kept while a refresh is in flight.
pub(crate) struct BranchCache {
    entries: std::collections::HashMap<String, (std::time::Instant, Option<String>)>,
    inflight: std::collections::HashSet<String>,
    tx: std::sync::mpsc::Sender<(String, Option<String>)>,
    rx: std::sync::mpsc::Receiver<(String, Option<String>)>,
}

impl Default for BranchCache {
    fn default() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self {
            entries: std::collections::HashMap::new(),
            inflight: std::collections::HashSet::new(),
            tx,
            rx,
        }
    }
}

impl BranchCache {
    /// Returns the cached branch for `cwd` without blocking, starting a background `lookup` when
    /// the entry is missing or older than [`BRANCH_TTL`].
    pub(crate) fn get(
        &mut self,
        cwd: &str,
        lookup: fn(&std::path::Path) -> Option<String>,
    ) -> Option<String> {
        while let Ok((dir, branch)) = self.rx.try_recv() {
            self.inflight.remove(&dir);
            self.entries
                .insert(dir, (std::time::Instant::now(), branch));
        }
        let cached = self.entries.get(cwd);
        let fresh = cached.is_some_and(|(at, _)| at.elapsed() < BRANCH_TTL);
        if !fresh && self.inflight.insert(cwd.to_string()) {
            let tx = self.tx.clone();
            let dir = cwd.to_string();
            std::thread::spawn(move || {
                let branch = lookup(std::path::Path::new(&dir));
                // The receiver lives as long as the App; a send error only means the TUI is exiting.
                let _ = tx.send((dir, branch));
            });
        }
        cached.and_then(|(_, b)| b.clone())
    }
}

fn read_git_branch(cwd: &std::path::Path) -> Option<String> {
    if !cwd.exists() {
        return None;
    }
    let out = std::process::Command::new("git")
        .args([
            "-C",
            &cwd.to_string_lossy(),
            "rev-parse",
            "--abbrev-ref",
            "HEAD",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

/// Snapshot of view/layout/overlay state used to detect TUI switches that warrant a full screen clear.
///
/// Session selection is deliberately excluded: j/k moves are frequent and the normal cell diff repaints them.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RenderSnapshot {
    view: CenterView,
    layout: LayoutMode,
    rendered_layout: LayoutMode,
    is_layout_pinned: bool,
    term_size: (u16, u16),
    mode: Mode,
    home_project: String,
    active_host: String,
    preview_path: Option<std::path::PathBuf>,
    has_bus_overlay: bool,
    has_right_bus: bool,
    is_flow_list: bool,
    host_filter: Option<String>,
    project_scope: Option<String>,
    sidebar_mode: SidebarMode,
    is_scope_here: bool,
    show_ended: bool,
    has_pending_banner: bool,
}

impl App {
    pub(crate) fn render_snapshot(&self, term_size: (u16, u16)) -> RenderSnapshot {
        RenderSnapshot {
            view: self.view,
            layout: self.layout,
            rendered_layout: self.rendered_layout,
            is_layout_pinned: self.layout_pinned,
            term_size,
            mode: self.mode,
            home_project: self.home_project.clone(),
            active_host: self.active_host.clone(),
            preview_path: self.file_preview.as_ref().map(|p| p.path.clone()),
            has_bus_overlay: self.bus_overlay,
            has_right_bus: self.right_bus,
            is_flow_list: self.flow_list,
            host_filter: self.host_filter.clone(),
            project_scope: self.project_scope.clone(),
            sidebar_mode: self.sidebar_mode,
            is_scope_here: self.scope_here,
            show_ended: self.show_ended,
            has_pending_banner: !crate::draw::banner_permissions(self).is_empty()
                || !crate::draw::banner_questions(self).is_empty(),
        }
    }
}
