//! TUI 狀態模型、版面模式與畫面快取。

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
    /// M3：對選取的 diff 行下審查註解並送回該 agent。
    Review,
    /// M4：命令面板 (`/` 或 `Ctrl-P`)。
    Command,
    /// M4：快速跳轉任何 session (`Ctrl-K`)。
    Jump,
    /// Space 選單 (which-key)。
    Menu,
    /// 說明面板。
    Help,
    /// 清單選擇器 (spawn 的 agent／model)。
    Pick,
    /// 在逐字稿或 diff 裡搜尋 (`f` 或 `:find`)。
    Search,
    /// 設定面板 (`:settings`)。
    Settings,
    /// Web 版 QR Code 彈窗。
    Qr,
    /// `:quota` 額度浮層。
    Quota,
    /// 背景處理程序與 Subagent 監控浮層 (`:ps` 或 `Space s p`)。
    Ps,
}

#[derive(Clone, Debug)]
pub(crate) struct QrModal {
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) qr_lines: Vec<String>,
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub(crate) enum CenterView {
    Transcript,
    Diff,
    Worktrees,
    /// T18：依狀態分組的任務清單。
    Tasks,
    /// 一次顯示最多 4 個 session 的迷你逐字稿。
    Grid,
    /// T76：session 流程儀表板 (節點板與訊息邊)。
    Flow,
}

/// 側欄折疊列的鍵盤焦點目標。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SidebarFocus {
    /// 「▸ 已結束 (N)」折疊列。
    EndedFold,
    /// 「▸ <project> (...)」其他專案折疊列，數值為清單索引。
    OtherProject(usize),
}

/// 主區版面模式。
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub(crate) enum LayoutMode {
    /// Sessions／中央／Project 三欄 (Bus 可用 `:bus` 暫時換進右欄)。
    Three,
    /// Sessions／中央兩欄，隱藏 Bus。
    Two,
    /// 上方 session 分頁列，中央佔滿整個寬度。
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

/// 窄終端機自動降級：寬度不足以容納所選版面時改用較省空間的版面。
/// `Tabs` 是使用者的明確選擇，不會被改動。
pub(crate) fn effective_layout(mode: LayoutMode, width: u16) -> LayoutMode {
    match mode {
        LayoutMode::Three if width >= 84 => LayoutMode::Three,
        LayoutMode::Three | LayoutMode::Two if width >= 64 => LayoutMode::Two,
        LayoutMode::Three | LayoutMode::Two => LayoutMode::Tabs,
        LayoutMode::Tabs => LayoutMode::Tabs,
    }
}

/// 串流期間逐字稿最短重算間隔；其餘變動 (換 session／寬度／模式)立即重算。
pub(crate) const MD_REBUILD_INTERVAL: Duration = Duration::from_millis(120);

/// 「請先按 i 或 Enter」提示的顯示時間。
pub(crate) const INPUT_NUDGE_DURATION: Duration = Duration::from_millis(1800);

/// 逐字稿指紋：串流增量會改變末行或行數，滿額截斷會改變首行。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) struct TranscriptStamp {
    pub(crate) len: usize,
    pub(crate) front_len: usize,
    pub(crate) front_hash: u64,
    pub(crate) back_len: usize,
    pub(crate) back_hash: u64,
}

/// 逐字稿渲染快取：包含已渲染之穩定前綴與可動態重算之尾端。
pub(crate) struct MdCache {
    pub(crate) session: SessionId,
    pub(crate) stamp: TranscriptStamp,
    pub(crate) raw: bool,
    pub(crate) width: u16,
    pub(crate) show_tools: bool,
    pub(crate) show_thoughts: bool,
    pub(crate) lines: Vec<Line<'static>>,
    pub(crate) links: Vec<crate::markdown::LinkTarget>,
    /// 穩定前綴所涵蓋的原始逐字稿行數。
    pub(crate) prefix_raw_len: usize,
    /// 穩定前綴產生的渲染行數。
    pub(crate) prefix_lines_count: usize,
    /// 穩定前綴產生的連結數。
    pub(crate) prefix_links_count: usize,
    /// 穩定前綴首行與末行的長度與 hash (用以偵測滿額截斷或中間修改)。
    pub(crate) prefix_front_hash: u64,
    pub(crate) prefix_front_len: usize,
    pub(crate) prefix_last_hash: u64,
    pub(crate) prefix_last_len: usize,
}

/// 單一主機的狀態與資料快照。
#[derive(Debug, Clone)]
pub(crate) struct HostData {
    #[expect(dead_code, reason = "保留供偵錯與未來主機狀態顯示使用之欄位")]
    pub(crate) name: String,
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
}

impl HostData {
    pub(crate) fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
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
        }
    }
}

/// Cached rendered lines for a single Grid view pane.
#[derive(Clone)]
pub(crate) struct GridCellCache {
    pub(crate) stamp: TranscriptStamp,
    pub(crate) width: usize,
    pub(crate) raw: bool,
    pub(crate) show_tools: bool,
    pub(crate) show_thoughts: bool,
    pub(crate) active_tools_len: usize,
    pub(crate) lines: Vec<ratatui::text::Line<'static>>,
}

/// Default question picker arm delay: long enough to swallow an IME commit burst,
/// short enough that a deliberate answer is not noticeably delayed.
pub(crate) const QUESTION_ARM_DELAY: std::time::Duration = std::time::Duration::from_millis(300);

pub(crate) struct App {
    pub(crate) state: State,
    /// 多主機狀態快照清單 (以 host name 為鍵)。
    pub(crate) hosts: BTreeMap<String, HostData>,
    /// 目前活躍／聚焦的主機名稱 (預設 "local")。
    pub(crate) active_host: String,
    /// 主機篩選器：`None` 代表顯示全部主機，`Some(h)` 代表僅顯示該主機。
    pub(crate) host_filter: Option<String>,
    pub(crate) selected: usize,
    pub(crate) view: CenterView,
    pub(crate) mode: Mode,
    pub(crate) input: String,
    /// 輸入游標位置 (以 Unicode 字元計，0 = 最前面)。
    pub(crate) input_cursor: usize,
    pub(crate) status: String,
    pub(crate) spawn_worktree: bool,
    /// 建立 session 的角色 (worker / coordinator / reviewer)；預設為 worker。
    pub(crate) spawn_role: Role,
    /// 建立 session 的權限；`None` 依 config.toml。
    pub(crate) spawn_permission: Option<PermissionPolicy>,
    pub(crate) spawn_bypass_armed: bool,
    /// 選擇器選好的 (agent, model)；Spawn 模式的輸入就只是 prompt。
    pub(crate) spawn_target: Option<(AgentKind, Option<String>)>,
    pub(crate) spawn_effort: Option<String>,
    /// Prompt draft preserved while picking create-new or resume from `NoSessionPrompt` (T96).
    pub(crate) pending_prompt_draft: Option<(String, Vec<ertangle_core::Attachment>)>,
    /// Pre-extracted attachments carried into `Mode::Spawn` from `NoSessionPrompt` (T96).
    pub(crate) pending_spawn_attachments: Vec<ertangle_core::Attachment>,
    pub(crate) help_scroll: usize,
    pub(crate) settings: Option<crate::settings::Settings>,
    /// 選擇器用於交接時，來源 session。
    pub(crate) handoff_from: Option<SessionId>,
    /// `@` 檔案建議：上次的查詢與選取索引。
    pub(crate) at_sel: (String, usize),
    /// 選到的 model 有哪些 effort 變體 (Antigravity：effort 是 model id 的尾巴)。
    pub(crate) spawn_variants: Vec<String>,
    /// Space 選單目前走到的路徑。
    pub(crate) menu_path: Vec<char>,
    pub(crate) picker: Option<crate::menu::Picker>,
    /// 使用者已略過 (Esc) 或已送出答案的問題 id；不會再自動開啟選擇器。
    pub(crate) dismissed_questions: std::collections::HashSet<String>,
    /// Delay after a question picker shows a question before answer keys are accepted.
    pub(crate) question_arm_delay: std::time::Duration,
    /// M3：目前顯示的 worktree diff 內容與游標行。
    pub(crate) diff_session: Option<SessionId>,
    pub(crate) diff_raw_lines: Vec<String>,
    pub(crate) diff_files: Vec<DiffFile>,
    pub(crate) diff_collapsed: BTreeSet<String>,
    pub(crate) diff_discard_armed: Option<(SessionId, String, Option<String>)>,
    pub(crate) diff_lines: Vec<String>,
    pub(crate) diff_cursor: usize,
    /// 每行對應的 (舊檔行號, 新檔行號)邊欄。
    pub(crate) diff_gutter: Vec<(Option<u64>, Option<u64>)>,
    pub(crate) diff_added: usize,
    pub(crate) diff_removed: usize,
    /// M3：受管 worktrees 快照。
    pub(crate) worktrees: Vec<WorktreeInfo>,
    /// 逐字稿捲動位置 (渲染後行索引)；`None` = 跟隨最新輸出。
    pub(crate) transcript_scroll: Option<usize>,
    /// 最近一次繪製時可見的行數與總行數 (供翻頁與捲軸使用)。
    pub(crate) transcript_viewport: usize,
    pub(crate) transcript_total: usize,
    /// 逐字稿是否以原始文字 (不做 Markdown 渲染)顯示。
    pub(crate) raw_md: bool,
    /// 是否顯示 agent 的思考行 (`💭`)。預設隱藏，避免長篇思考拖慢渲染。
    pub(crate) show_thoughts: bool,
    /// 展開每一筆工具呼叫；預設把連續的工具行摺成一行。
    pub(crate) show_tools: bool,
    /// 與 daemon 的連線已中斷 (例如別的 TUI 下了 shutdown)。
    pub(crate) disconnected: bool,
    /// daemon 啟動世代 id (epoch)，斷線重連時比對用。
    pub(crate) daemon_epoch: Option<String>,
    /// Active project directory; single source for home_project, scope_here, and new session cwd.
    pub(crate) active_project: std::path::PathBuf,
    /// Project root of the active project (git toplevel, otherwise cwd).
    pub(crate) home_project: String,
    /// 只列出屬於 `home_project` 的 session。
    pub(crate) scope_here: bool,
    /// Whether the bottom "ended" group of the session sidebar is expanded (collapsed by default).
    pub(crate) show_ended: bool,
    /// 輸入框內寬 (由繪製更新)，供上下移動游標換算顯示列。
    pub(crate) input_inner_w: usize,
    pub(crate) prompt_history: crate::history::History,
    pub(crate) command_history: crate::history::History,
    pub(crate) md_cache: Option<MdCache>,
    /// 上次重算逐字稿的時間；串流期間用來節流 (見 `MD_REBUILD_INTERVAL`)。
    pub(crate) last_rebuild: std::time::Instant,
    /// 因節流而延後的重算，下一輪迴圈需補畫。
    pub(crate) rebuild_pending: bool,
    /// 最近一次繪製時輸入框的區域 (供滑鼠點選與選取複製)。
    pub(crate) input_area: Rect,
    /// 輸入框內的滑鼠選取範圍 (以字元索引計的 `(錨點, 目前位置)`，含頭尾之間的字元)。
    pub(crate) input_sel: Option<(usize, usize)>,
    /// `Normal` 模式誤打字時記下的時間；用來提示要先進輸入模式。
    pub(crate) input_nudge: Option<std::time::Instant>,
    /// 最近一次繪製時 Projects 清單的區域 (供滑鼠點選)。
    pub(crate) projects_area: Rect,
    /// Projects 清單目前捲動的起始索引 (滑鼠點選需加此偏移)。
    pub(crate) projects_offset: usize,
    /// 最近開啟過的專案根目錄清單 (由新到舊，供 `Projects` 面板排序)。
    pub(crate) recent_projects: Vec<String>,
    /// 最近一次繪製時 Sessions 清單的區域 (供滑鼠點選)。
    pub(crate) sessions_area: Rect,
    /// Sessions 清單目前捲動的起始索引 (滑鼠點選需加此偏移)。
    pub(crate) sessions_offset: usize,
    /// 最近一次繪製時逐字稿的區域、捲動偏移與可用寬度 (供滑鼠選取)。
    pub(crate) transcript_area: Rect,
    pub(crate) transcript_offset: usize,
    pub(crate) transcript_inner_w: usize,
    /// 滑鼠拖曳選取範圍：((起始行, 起始欄), (目前行, 目前欄))，
    /// 行是渲染後的絕對行索引，欄是顯示欄位。
    pub(crate) selection: Option<((usize, usize), (usize, usize))>,
    /// 是否擷取滑鼠 (預設開啟，支援應用內拖曳選取；`F2` 關閉以使用終端機原生選取)。
    pub(crate) mouse_capture: bool,
    /// 使用者選擇的版面模式 (僅執行期；T11 的 config.toml 完成後再持久化)。
    pub(crate) layout: LayoutMode,
    /// 最近一次繪製時實際套用的版面 (可能因自適應或終端機寬度而不同於 `layout`)。
    pub(crate) rendered_layout: LayoutMode,
    /// 版面是否被明確固定 (配置或使用者切換，T85)。
    pub(crate) layout_pinned: bool,
    /// 側欄折疊列的鍵盤焦點 (`None` 表示一般 session 選取)。
    pub(crate) sidebar_focus: Option<SidebarFocus>,
    /// Bus 欄被隱藏時，是否以浮層暫時顯示。
    pub(crate) bus_overlay: bool,
    /// 三欄版面的右欄顯示 Bus (否則顯示 Project)。
    pub(crate) right_bus: bool,
    /// 最近一次繪製時 Bus 是否可見，以及當時已看過的訊息數 (供未讀計數)。
    pub(crate) bus_visible: bool,
    pub(crate) bus_seen: usize,
    /// 首次收到快照時把既有歷史視為已讀，避免啟動就顯示大量未讀。
    pub(crate) bus_baselined: bool,
    /// 分頁模式下每個分頁的區域與對應 session 索引 (供滑鼠點選)。
    pub(crate) tab_areas: Vec<(Rect, usize)>,
    /// Grid view cell rectangles and corresponding session IDs for mouse selection.
    pub(crate) grid_areas: Vec<(Rect, SessionId)>,
    /// Per-pane transcript render cache for Grid view.
    pub(crate) grid_cache: std::collections::HashMap<SessionId, GridCellCache>,
    /// Pending external editor launch from Diff view: `(file_path, optional_line)` (T106).
    pub(crate) pending_editor: Option<(std::path::PathBuf, Option<usize>)>,
    /// 通知設定與狀態 (T15)。
    pub(crate) notify: crate::notify::Notifier,
    /// 任務視圖：游標 (`tasks::visible_task_ids` 的索引)與清單捲動起點。
    pub(crate) task_cursor: usize,
    /// T76 Flow 視圖：節點板游標 (`FlowModel::nodes` 的索引)。
    pub(crate) flow_cursor: usize,
    /// T76：離開 Flow 時要回到的視圖。
    pub(crate) flow_return: CenterView,
    /// T77: force the T76 text list instead of the animated graph.
    pub(crate) flow_list: bool,
    pub(crate) task_offset: usize,
    /// 最近一次繪製時任務清單的區域，以及每個可見列對應的任務索引 (供滑鼠)。
    pub(crate) tasks_area: Rect,
    pub(crate) task_rows: Vec<Option<usize>>,
    /// 進行中的搜尋 (只在 `Mode::Search` 期間存在)與上一次的查詢 (供預填)。
    pub(crate) search: Option<crate::search::Search>,
    pub(crate) last_search: String,
    pub(crate) qr_modal: Option<QrModal>,
    pub(crate) ps_modal: Option<crate::ps::PsModal>,
    /// `:quota` 浮層要列出的 agent (開啟時偵測)。
    pub(crate) quota_agents: Vec<String>,
    /// `:quota` 浮層目前的頁籤索引 (`0` = 全部，`1..` = 個別 agent)。
    pub(crate) quota_tab: usize,
    /// 標題列額度摘要的位置 (點擊開啟 `:quota`)。
    pub(crate) quota_area: Rect,
    /// 等待接續還原後自動聚焦的 session id。
    pub(crate) pending_select: Option<SessionId>,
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
        let global_dir = ertangle_daemon::config_dir();
        let cwd = std::env::current_dir().unwrap_or_default();
        let cfg = ertangle_daemon::config::Config::load(&global_dir, &cwd);
        let layout_pinned = cfg.tui.layout.is_some();
        let layout = cfg
            .tui
            .layout
            .as_deref()
            .and_then(LayoutMode::parse)
            .unwrap_or(LayoutMode::Two);
        let active_project = resolve_active_project(initial_project.as_deref(), &cwd);
        let home_proj = active_project.to_string_lossy().to_string();

        let mut hosts = BTreeMap::new();
        hosts.insert("local".into(), HostData::new("local"));
        for (name, r) in &cfg.remotes {
            if r.enabled {
                hosts.insert(name.clone(), HostData::new(name));
            }
        }
        App {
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
            spawn_effort: None,
            pending_prompt_draft: None,
            pending_spawn_attachments: Vec::new(),
            help_scroll: 0,
            settings: None,
            handoff_from: None,
            at_sel: (String::new(), 0),
            spawn_variants: Vec::new(),
            menu_path: Vec::new(),
            picker: None,
            dismissed_questions: Default::default(),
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
            disconnected: false,
            daemon_epoch: None,
            active_project,
            home_project: home_proj.clone(),
            scope_here: true,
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
            projects_offset: 0,
            recent_projects: if home_proj.is_empty() {
                Vec::new()
            } else {
                vec![home_proj.clone()]
            },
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
            bus_overlay: false,
            right_bus: true,
            bus_visible: true,
            bus_seen: 0,
            bus_baselined: false,
            tab_areas: Vec::new(),
            grid_areas: Vec::new(),
            grid_cache: std::collections::HashMap::new(),
            pending_editor: None,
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
            ps_modal: None,
            quota_agents: Vec::new(),
            quota_tab: 0,
            quota_area: Rect::default(),
            pending_select: None,
            should_quit: false,
        }
    }

    /// 若 `session` 目前在可見清單中則立即選取；否則記在 `pending_select`，待 `SessionStarted` 事件送達時自動聚焦。
    pub(crate) fn select_or_pend(&mut self, session: &str) {
        let vis = self.visible_sessions();
        if let Some(idx) = vis.iter().position(|(_, id)| id == session) {
            self.selected = idx;
            self.sidebar_focus = None;
            self.pending_select = None;
            self.sync_active_host_from_selection();
        } else {
            self.pending_select = Some(session.to_string());
        }
    }

    pub(crate) fn has_multiple_hosts(&self) -> bool {
        self.hosts.len() > 1
    }

    pub(crate) fn active_host(&self) -> &str {
        &self.active_host
    }

    /// Sessions shown in the sidebar (ended ones only when the ended group is expanded).
    pub(crate) fn visible_sessions(&self) -> Vec<(String, SessionId)> {
        self.visible_sessions_with(self.show_ended)
    }

    /// Like `visible_sessions`, with explicit control over whether ended sessions are included.
    pub(crate) fn visible_sessions_with(&self, show_ended: bool) -> Vec<(String, SessionId)> {
        if !self.has_multiple_hosts() {
            return self
                .session_ids_single(show_ended)
                .into_iter()
                .map(|id| (self.active_host.clone(), id))
                .collect();
        }
        let mut out = Vec::new();
        for (host_name, host) in &self.hosts {
            if let Some(f) = &self.host_filter {
                if f != host_name {
                    continue;
                }
            }
            let ids = Self::tree_order_sessions(
                &host.state,
                self.scope_here,
                &self.home_project,
                show_ended,
            );
            for id in ids {
                out.push((host_name.clone(), id));
            }
        }
        out
    }

    fn session_ids_single(&self, show_ended: bool) -> Vec<SessionId> {
        Self::tree_order_sessions(&self.state, self.scope_here, &self.home_project, show_ended)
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
        let count = |state: &State| {
            state
                .sessions
                .values()
                .filter(|s| !s.status.is_live())
                .filter(|s| !self.scope_here || s.project_root() == self.home_project)
                .count()
        };
        if !self.has_multiple_hosts() {
            return count(&self.state);
        }
        self.hosts
            .iter()
            .filter(|(name, _)| self.host_filter.as_ref().is_none_or(|f| f == *name))
            .map(|(_, h)| count(&h.state))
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

    /// Summary of all projects on the active host ordered by most recently opened
    /// (falling back to latest session creation time, then project name):
    /// `(project_root, project_name, live_count, total_count)`.
    /// Always includes `home_project` (when non-empty) so the active project stays visible in place.
    pub(crate) fn all_project_roots(&self) -> Vec<(String, String, usize, usize)> {
        let mut map: BTreeMap<&str, (usize, usize, u64)> = BTreeMap::new();
        if !self.home_project.is_empty() {
            map.entry(self.home_project.as_str()).or_default();
        }
        for s in self.state.sessions.values() {
            let entry = map.entry(s.project_root()).or_default();
            if s.status.is_live() {
                entry.0 += 1;
            }
            entry.1 += 1;
            entry.2 = entry.2.max(s.created_ms);
        }
        let mut out: Vec<(String, String, usize, usize, u64)> = map
            .into_iter()
            .map(|(root, (live, total, latest_ms))| {
                (
                    root.to_string(),
                    project_name(root, &[]),
                    live,
                    total,
                    latest_ms,
                )
            })
            .collect();
        out.sort_by(|a, b| {
            let rank_a = self.recent_projects.iter().position(|r| r == &a.0);
            let rank_b = self.recent_projects.iter().position(|r| r == &b.0);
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
            .map(|(root, name, live, total, _)| (root, name, live, total))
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

    /// 依專案/建立順序做樹狀排序：子 session 緊跟在父 session 後，方便顯示階層。
    /// Ended sessions form a separate tree at the bottom, and are left out unless `show_ended`.
    fn tree_order_sessions(
        state: &State,
        scope_here: bool,
        home_project: &str,
        show_ended: bool,
    ) -> Vec<SessionId> {
        let mut v: Vec<&ertangle_core::Session> = state
            .sessions_sorted()
            .into_iter()
            .filter(|s| !scope_here || s.project_root() == home_project)
            .collect();
        if !scope_here {
            v.sort_by_key(|s| (s.project_root() != home_project, s.project_root()));
        }
        let (live, ended): (Vec<_>, Vec<_>) = v.into_iter().partition(|s| s.status.is_live());
        let mut out = Self::tree_order(&live);
        if show_ended {
            out.extend(Self::tree_order(&ended));
        }
        out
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

    /// 取得 session 在可見樹中的深度 (以同 state 內可見的父鏈計算)。
    pub(crate) fn session_tree_depth(&self, host: &str, id: &str) -> usize {
        let state = self
            .hosts
            .get(host)
            .map(|h| &h.state)
            .unwrap_or(&self.state);
        let mut depth = 0usize;
        let mut cur = id;
        while let Some(parent) = state.sessions.get(cur).and_then(|s| s.parent.as_deref()) {
            if state.sessions.contains_key(parent) {
                depth += 1;
                cur = parent;
            } else {
                break;
            }
            if depth > 20 {
                break;
            }
        }
        depth
    }

    pub(crate) fn session_ids(&self) -> Vec<SessionId> {
        self.visible_sessions()
            .into_iter()
            .map(|(_, id)| id)
            .collect()
    }

    pub(crate) fn selected_host(&self) -> String {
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
            // 切換主機等於換了一份 bus 歷史；把該主機目前的訊息視為已讀，
            // 之後新進的才算未讀 (不論 Bus 欄當下是否可見)。
            self.bus_seen = self.state.messages.len();
            crate::search::refresh(self);
        }
    }

    pub(crate) fn cycle_host_filter(&mut self) {
        if !self.has_multiple_hosts() {
            return;
        }
        let names: Vec<String> = self.hosts.keys().cloned().collect();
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
        self.status = match &self.host_filter {
            Some(h) => tr!("主機篩選：{h}", h = h),
            None => tr!("主機篩選：全部主機"),
        };
        self.clamp_selection();
        self.sync_active_host_from_selection();
    }

    pub(crate) fn set_host_status(&mut self, host: &str, status: crate::hosts::HostStatus) {
        if let Some(entry) = self.hosts.get_mut(host) {
            entry.status = status;
        }
    }

    pub(crate) fn apply_host_frame(&mut self, host: &str, frame: Frame) {
        let is_active = self.active_host == host;
        if let Some(entry) = self.hosts.get_mut(host) {
            entry.status = crate::hosts::HostStatus::Connected;
        } else {
            let mut h = HostData::new(host);
            h.status = crate::hosts::HostStatus::Connected;
            self.hosts.insert(host.to_string(), h);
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
                if let Some(entry) = self.hosts.get_mut(host) {
                    entry.state = *state.clone();
                }
                if is_active {
                    self.state = *state;
                    if self.bus_baselined {
                        self.bus_seen = self.bus_seen.min(self.state.messages.len());
                    } else {
                        // TUI 剛啟動：快照裡的歷史訊息不算未讀。
                        self.bus_seen = self.state.messages.len();
                        self.bus_baselined = true;
                    }
                    self.clamp_selection();
                }
            }
            Frame::Record { record } => {
                let selected = self.selected_id();
                let now = now_millis();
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
                    let prev_id = if self.sidebar_focus.is_none() {
                        self.selected_id()
                    } else {
                        None
                    };
                    let before = self.state.messages.len();
                    self.state.apply(&record);
                    // bus 訊息滿額時會從前端丟棄；已看過的索引要跟著前移，
                    // 否則未讀數會少算 (甚至變成 0)。
                    if matches!(record.event, ertangle_core::Event::BusMessage { .. }) {
                        let dropped = (before + 1).saturating_sub(self.state.messages.len());
                        self.bus_seen = self.bus_seen.saturating_sub(dropped);
                    }
                    let started_or_resumed = match &record.event {
                        ertangle_core::Event::SessionStarted { session } => {
                            Some((session.id.as_str(), session.project_root()))
                        }
                        ertangle_core::Event::SessionStatus { session, status }
                            if status.is_live() =>
                        {
                            self.state
                                .sessions
                                .get(session)
                                .map(|s| (session.as_str(), s.project_root()))
                        }
                        _ => None,
                    };
                    if let Some((sid, root)) = started_or_resumed {
                        if self.pending_select.as_deref() == Some(sid) {
                            if self.scope_here && root != self.home_project {
                                self.scope_here = false;
                            }
                            let vis = self.visible_sessions();
                            if let Some(idx) = vis.iter().position(|(_, id)| id == sid) {
                                self.selected = idx;
                            }
                            self.pending_select = None;
                        }
                    }
                    if self.pending_select.is_none() {
                        if let Some(id) = prev_id {
                            let vis = self.visible_sessions();
                            if let Some(idx) = vis.iter().position(|(_, vid)| vid == &id) {
                                self.selected = idx;
                            }
                        }
                    }
                    self.clamp_selection();
                }
            }
            Frame::Messages { .. } => {}
            Frame::PermissionDecision { .. } | Frame::Models { .. } => {}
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
            Frame::Ok { note } => {
                if let Some(n) = note {
                    self.status = if self.has_multiple_hosts() {
                        format!("[{host}] {n}")
                    } else {
                        n
                    };
                }
            }
            Frame::Error { message } => {
                self.status = if self.has_multiple_hosts() {
                    tr!("[{host}] 錯誤：{message}", host = host, message = message)
                } else {
                    tr!("錯誤：{message}", message = message)
                };
            }
        }
    }

    /// 目前有幾個不同的專案 (含已結束的 session)。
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

    /// 選取中 session 的工作目錄 (檔案搜尋與 `@` 自動完成的根)。
    pub(crate) fn selected_cwd(&self) -> Option<String> {
        let id = self.selected_id()?;
        self.state.sessions.get(&id).map(|s| s.cwd.clone())
    }

    pub(crate) fn search_root(&self) -> std::path::PathBuf {
        crate::attach::search_root(self.selected_cwd().as_deref())
    }

    /// 選取 session 的 agent 種類 id (設定檔 `[agents.<id>]` 的鍵)。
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

    /// 下一個有待處理提問或核准的 session (依分頁順序，從目前選取處往後循環；
    /// 只有目前這個 session 有待處理時回傳它自己，都沒有則 `None`)。
    pub(crate) fn next_pending_session(&self) -> Option<SessionId> {
        let waiting: std::collections::HashSet<&SessionId> = self
            .state
            .pending_permissions
            .values()
            .map(|p| &p.session)
            .chain(self.state.pending_questions.values().map(|q| &q.session))
            .collect();
        let ids = self.session_ids();
        let n = ids.len();
        if n == 0 {
            return None;
        }
        (1..=n)
            .filter_map(|step| ids.get((self.selected + step) % n))
            .find(|id| waiting.contains(*id))
            .cloned()
    }

    /// 跳到下一個有待處理提問或核准的 session；提問會直接開啟選擇器。回傳是否有跳轉。
    pub(crate) fn jump_to_pending(&mut self) -> bool {
        let Some(target) = self.next_pending_session() else {
            self.status = tr!("目前沒有待處理的提問或核准");
            return false;
        };
        let Some(idx) = self.session_ids().iter().position(|s| *s == target) else {
            return false;
        };
        self.selected = idx;
        self.view = CenterView::Transcript;
        self.selection = None;
        self.md_cache = None;
        self.transcript_scroll = None;
        // 使用者主動跳過來，之前按 Esc 略過的問題要重新出現。
        self.dismissed_questions.clear();
        let label = self
            .state
            .sessions
            .get(&target)
            .map_or_else(|| short(&target), |s| s.label.clone());
        self.status = tr!("已跳到 {label}", label = label);
        self.auto_open_question();
        true
    }

    /// 回傳目前選取 session 尚未回覆的核准請求 id。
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

    /// 一般模式下，選取的 session 有尚未略過的問題就自動開啟選擇器。
    pub(crate) fn auto_open_question(&mut self) {
        let pending = &self.state.pending_questions;
        self.dismissed_questions
            .retain(|id| pending.contains_key(id));
        if self.mode != Mode::Normal || self.picker.is_some() {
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
        // `bus_seen` 是未過濾清單的長度；只看本專案時，後面的訊息仍要再過濾一次。
        self.state
            .messages
            .iter()
            .enumerate()
            .filter(|(i, m)| *i >= self.bus_seen && self.message_in_scope(m))
            .count()
    }

    /// Bus 訊息是否屬於目前檢視的專案。`scope_here` 關閉時全部顯示。
    ///
    /// 判斷順序：
    /// * 發送者屬於本專案 → 顯示。
    /// * 直接訊息：收件者屬於本專案 → 顯示；對不到 session (已移除)時無法判斷，保留。
    /// * 廣播／頻道沒有收件者清單，只能看發送者；發送者已不在清單時保留。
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
                    // 對不到 session (已移除)：無法判斷，保留。
                    None => true,
                }
            }
            Target::Broadcast | Target::Channel(_) => !self.state.sessions.contains_key(&m.from),
        }
    }

    /// Bus 面板要顯示的訊息 (依 `scope_here` 過濾)。
    pub(crate) fn visible_messages(&self) -> Vec<&BusMessage> {
        self.state
            .messages
            .iter()
            .filter(|m| self.message_in_scope(m))
            .collect()
    }

    /// 切換 Bus 顯示：三欄版面把右欄在 Project／Bus 間切換，其他版面切換浮層。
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
        let n = self.session_ids().len();
        if n == 0 {
            self.selected = 0;
        } else if self.selected >= n {
            self.selected = n - 1;
        }
        if let Some(focus) = self.sidebar_focus {
            match focus {
                SidebarFocus::EndedFold => {
                    if self.ended_count() == 0 {
                        self.sidebar_focus = None;
                    }
                }
                SidebarFocus::OtherProject(idx) => {
                    // Row 0 is "All Projects", rows 1..=N are `all_project_roots()`.
                    let max_idx = self.all_project_roots().len();
                    if max_idx == 0 {
                        self.sidebar_focus = None;
                    } else if idx > max_idx {
                        self.sidebar_focus = Some(SidebarFocus::OtherProject(max_idx));
                    }
                }
            }
        }
        self.sync_active_host_from_selection();
    }

    /// 移動側欄選取：由上而下依序為 `Projects` (`OtherProject`)、`Sessions` 清單、與已結束折疊列 (`EndedFold`)。
    pub(crate) fn move_selection(&mut self, delta: isize) {
        if delta == 0 {
            return;
        }
        let steps = delta.abs();
        for _ in 0..steps {
            let n = self.visible_sessions().len();
            let ended = self.ended_count();
            // Projects panel has row 0 ("All Projects") + `all_project_roots()` rows.
            let proj_count = self.all_project_roots().len();
            let max_proj_idx = proj_count;

            if delta > 0 {
                match self.sidebar_focus {
                    Some(SidebarFocus::OtherProject(idx)) => {
                        if idx < max_proj_idx {
                            self.sidebar_focus = Some(SidebarFocus::OtherProject(idx + 1));
                        } else if n > 0 {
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
                    Some(SidebarFocus::OtherProject(idx)) => {
                        if idx > 0 {
                            self.sidebar_focus = Some(SidebarFocus::OtherProject(idx - 1));
                        }
                    }
                    None => {
                        let live = self.live_visible_count();
                        if self.show_ended && ended > 0 && self.selected == live && live > 0 {
                            self.sidebar_focus = Some(SidebarFocus::EndedFold);
                        } else if self.selected > 0 {
                            self.selected = self.selected.saturating_sub(1);
                        } else if proj_count > 0 {
                            self.sidebar_focus = Some(SidebarFocus::OtherProject(max_proj_idx));
                        }
                    }
                    Some(SidebarFocus::EndedFold) => {
                        let live = self.live_visible_count();
                        let last = if self.show_ended { live } else { n };
                        if last > 0 {
                            self.sidebar_focus = None;
                            self.selected = last - 1;
                        } else if proj_count > 0 {
                            self.sidebar_focus = Some(SidebarFocus::OtherProject(max_proj_idx));
                        }
                    }
                }
            }
        }
    }

    /// Toggle keyboard focus between `Projects` and `Sessions` in the left sidebar.
    pub(crate) fn toggle_projects_focus(&mut self) {
        if matches!(self.sidebar_focus, Some(SidebarFocus::OtherProject(_))) {
            self.sidebar_focus = None;
            return;
        }
        let projects = self.all_project_roots();
        if projects.len() > 1 {
            let focus_idx = if !self.scope_here {
                0
            } else {
                projects
                    .iter()
                    .position(|(root, _, _, _)| root == &self.home_project)
                    .map_or(1, |i| i + 1)
            };
            self.sidebar_focus = Some(SidebarFocus::OtherProject(focus_idx));
            self.status = tr!("已聚焦 Projects：j/k 選擇 · Enter 切換 · p 返回");
        } else {
            crate::menu::start_project_picker(self);
        }
    }

    /// 啟用目前側欄焦點項目：
    /// - `EndedFold`: 切換 `show_ended`；若展開則將焦點移至第一筆已結束的 session。
    /// - `OtherProject(idx)`: 切換至該專案為 `home_project`。
    pub(crate) fn activate_sidebar_focus(&mut self) {
        let Some(focus) = self.sidebar_focus else {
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
            SidebarFocus::OtherProject(idx) => {
                if idx == 0 {
                    self.scope_here = false;
                    self.sidebar_focus = None;
                    self.selected = 0;
                    self.selection = None;
                    self.md_cache = None;
                    self.rebuild_pending = true;
                    self.clamp_selection();
                    self.status = tr!("已切換至全部專案");
                } else {
                    let projects = self.all_project_roots();
                    if let Some((root, name, _, _)) = projects.get(idx - 1).cloned() {
                        self.switch_to_project_root(&root, &name);
                    }
                }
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
        self.active_project = std::path::PathBuf::from(root);
        self.home_project = root.to_string();
        self.record_recent_project(root);
        self.scope_here = true;
        self.sidebar_focus = None;
        self.selected = 0;
        self.selection = None;
        self.md_cache = None;
        self.rebuild_pending = true;
        self.clamp_selection();
        self.status = tr!("已切換專案：{project}", project = name);
    }

    /// 摺疊側欄目前焦點項目：若在 `EndedFold` 且目前展開，則摺疊之。
    pub(crate) fn collapse_sidebar_focus(&mut self) {
        if self.sidebar_focus == Some(SidebarFocus::EndedFold) && self.show_ended {
            self.show_ended = false;
            self.clamp_selection();
            self.status = tr!(
                "已摺疊已結束的 session ({n})，E 展開",
                n = self.ended_count()
            );
        }
    }

    /// `Normal` 模式收到可列印字元：不打字，但明確提示要先切進輸入模式。
    /// 使用者常忘了要先按 `i` 或 Enter，看到畫面沒反應會以為程式卡住。
    pub(crate) fn nudge_input(&mut self) {
        self.input_nudge = Some(std::time::Instant::now());
        self.status = tr!(
            "目前是命令模式：按 {keys} 才能輸入文字",
            keys = self.input_key_hint()
        );
    }

    /// 是否正在顯示「請先按 i 或 Enter」的提示 (按下未綁定的字元後短暫出現)。
    pub(crate) fn input_nudging(&self) -> bool {
        self.input_nudge
            .is_some_and(|t| t.elapsed() < INPUT_NUDGE_DURATION)
    }

    /// 這個視圖按 Enter 是否會進入輸入模式 (`Diff`／`Tasks`／`Grid` 的 Enter 另有用途)。
    pub(crate) fn enter_opens_input(&self) -> bool {
        !matches!(
            self.view,
            CenterView::Diff | CenterView::Tasks | CenterView::Grid | CenterView::Flow
        )
    }

    /// 提示文字裡的按鍵說明：Enter 不能進輸入模式的視圖只寫 `i`。
    pub(crate) fn input_key_hint(&self) -> String {
        if self.enter_opens_input() {
            tr!("i 或 Enter")
        } else {
            tr!("i")
        }
    }

    /// 進入 `Prompt` 輸入模式 (清空輸入框並把游標放到開頭)。
    pub(crate) fn start_prompt(&mut self) {
        self.mode = Mode::Prompt;
        self.input.clear();
        self.input_cursor = 0;
        self.input_sel = None;
    }

    /// 取得目前 diff 游標所在行的位置描述 (`檔案 :: 行內容`)。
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

        self.active_project = root_path;
        self.home_project = root_str.clone();
        self.record_recent_project(&root_str);
        self.scope_here = true;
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
                    visible_transcript(buf.iter(), app.show_thoughts, app.show_tools, active)
                        .join("\n")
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

/// Filter the transcript by display settings. Consecutive thought lines fold into a single
/// summary when hidden; consecutive tool calls/results fold when tools are collapsed
/// (failed `✗` lines stay visible). An unfinished tool call is always shown on its own at
/// the bottom instead of being folded into the summary.
pub(crate) fn visible_transcript<'a>(
    lines: impl Iterator<Item = &'a String>,
    show_thoughts: bool,
    show_tools: bool,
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
            let trimmed = last.trim();
            let mut chars = trimmed.chars();
            let preview: String = chars.by_ref().take(60).collect();
            let preview = if chars.next().is_some() {
                format!("{preview}…")
            } else {
                preview
            };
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
    for l in lines {
        if let Some(rest) = strip_thought_prefix(l) {
            if show_thoughts {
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
        if show_tools {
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

    if let Some(tool) = active_tools.last() {
        let elapsed_secs = (ertangle_core::now_millis().saturating_sub(tool.started_ms)) / 1000;
        let tag = if tool.is_subagent {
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

        if show_tools {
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

/// 切換是否展開每一筆工具呼叫。
pub(crate) fn toggle_tools(app: &mut App) {
    app.show_tools = !app.show_tools;
    app.md_cache = None;
    app.selection = None;
    app.status = if app.show_tools {
        tr!("工具：展開 (每筆呼叫都顯示，按 O 摺疊)")
    } else {
        tr!("工具：摺疊 (連續呼叫合成一行，按 O 展開)")
    };
}

/// Toggle whether individual thought lines are expanded or folded into a summary.
pub(crate) fn toggle_thoughts(app: &mut App) {
    app.show_thoughts = !app.show_thoughts;
    app.md_cache = None;
    app.selection = None;
    app.status = if app.show_thoughts {
        tr!("思考顯示：開 (展開完整思考內容)")
    } else {
        tr!("思考顯示：關 (摺疊為單行摘要，按 T 展開)")
    };
}

/// 逐字稿翻頁捲動：`dir < 0` 往上、`dir > 0` 往下；到底時恢復跟隨最新。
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

/// 以「行」為單位捲動 (滑鼠滾輪用)，到底時恢復跟隨最新。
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

/// 依顯示寬度截斷 (中文等寬字元佔 2 欄)，超出時以 `…` 結尾。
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

/// 專案根目錄：cwd 所在 git repo 的頂層，不在 repo 內就用 cwd 本身。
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

/// 專案顯示名稱：路徑最後一段；兩個專案同名時帶上上一層以區分。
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

/// 專案標籤顏色：同一專案永遠同色。
pub(crate) fn project_color(root: &str) -> ratatui::style::Color {
    use ratatui::style::Color;
    const PALETTE: [Color; 6] = [
        Color::LightBlue,
        Color::LightMagenta,
        Color::LightGreen,
        Color::LightYellow,
        Color::LightCyan,
        Color::LightRed,
    ];
    let h = root
        .bytes()
        .fold(5381u32, |h, b| h.wrapping_mul(33).wrapping_add(b as u32));
    PALETTE
        .get(h as usize % PALETTE.len())
        .copied()
        .unwrap_or(Color::LightBlue)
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
    app.scope_here = here.unwrap_or(!app.scope_here);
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
