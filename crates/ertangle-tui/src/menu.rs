//! Helix-style Space menu (which-key) and spawn picker (agent -> model -> prompt).

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ertangle_core::{AgentKind, Attachment, LimitKind, Role, SessionId, SessionStatus};
use std::path::{Path, PathBuf};
use tr::tr;

use crate::app::{App, Mode};
use crate::commands::execute_command;
use crate::hosts::HostRouter;

/// Action of a menu item.
#[derive(Clone, Copy)]
pub(crate) enum Act {
    /// Enter a submenu.
    Menu,
    /// Execute a command (equivalent to typing in `:`).
    Cmd(&'static str),
    /// Open the spawn picker.
    Spawn,
    /// Open the handoff picker (choose incoming agent and model).
    Handoff,
    /// Switch to input mode with pre-filled text.
    Prefill(Mode, &'static str),
    /// A row that only documents keys handled elsewhere (the project digits).
    Hint,
}

#[derive(Clone, Copy)]
pub(crate) struct Item {
    pub key: char,
    pub label: &'static str,
    pub act: Act,
}

const fn it(key: char, label: &'static str, act: Act) -> Item {
    Item { key, label, act }
}

/// Return the menu title and items for the current path; returns `None` if the path does not exist.
pub(crate) fn menu_items(path: &[char]) -> Option<(&'static str, Vec<Item>)> {
    Some(match path {
        [] => (
            "SPC",
            vec![
                it('s', ertangle_core::tr_noop!("session 管理 ▸"), Act::Menu),
                it('g', ertangle_core::tr_noop!("git 與 worktree ▸"), Act::Menu),
                it('v', ertangle_core::tr_noop!("檢視 ▸"), Act::Menu),
                it('m', ertangle_core::tr_noop!("訊息 ▸"), Act::Menu),
                it('d', ertangle_core::tr_noop!("系統 ▸"), Act::Menu),
                it(
                    '#',
                    ertangle_core::tr_noop!("按 0-9 切換到專案列上該編號的專案"),
                    Act::Hint,
                ),
                it(
                    ',',
                    ertangle_core::tr_noop!("設定 (預設 model／effort／權限…)"),
                    Act::Cmd("settings"),
                ),
                it(
                    'w',
                    ertangle_core::tr_noop!("Web 版 (網址與 QR Code)"),
                    Act::Cmd("web qr"),
                ),
                it(
                    'y',
                    ertangle_core::tr_noop!("複製內容 (Transcript 預設最新訊息)"),
                    Act::Cmd("copy"),
                ),
                it(
                    '?',
                    ertangle_core::tr_noop!("說明 (所有按鍵與命令)"),
                    Act::Cmd("help"),
                ),
                it(
                    'q',
                    ertangle_core::tr_noop!("離開 (保留 daemon)"),
                    Act::Cmd("quit"),
                ),
                it(
                    'x',
                    ertangle_core::tr_noop!("結束本專案所有 session"),
                    Act::Cmd("stop"),
                ),
                it(
                    'P',
                    ertangle_core::tr_noop!("切換專案 (已知專案清單)"),
                    Act::Cmd("project open"),
                ),
                it(
                    'p',
                    ertangle_core::tr_noop!("瀏覽資料夾，開啟新專案"),
                    Act::Cmd("project browse"),
                ),
            ],
        ),
        ['s'] => (
            ertangle_core::tr_noop!("SPC s · session 管理"),
            vec![
                it(
                    'n',
                    ertangle_core::tr_noop!("新增 agent… (選 agent 與 model)"),
                    Act::Spawn,
                ),
                it(
                    'b',
                    ertangle_core::tr_noop!("啟動多 Agent 團隊範本 (playbook)"),
                    Act::Cmd("playbook"),
                ),
                it(
                    'h',
                    ertangle_core::tr_noop!("交接給其他 agent (額度用完時)"),
                    Act::Handoff,
                ),
                it(
                    'r',
                    ertangle_core::tr_noop!("接續已結束的 session (接回原對話)"),
                    Act::Cmd("resume"),
                ),
                it(
                    'm',
                    ertangle_core::tr_noop!("切換 model (執行中)"),
                    Act::Cmd("model"),
                ),
                it(
                    'e',
                    ertangle_core::tr_noop!("切換 effort (執行中)"),
                    Act::Prefill(Mode::Command, "effort "),
                ),
                it(
                    'c',
                    ertangle_core::tr_noop!("中斷目前回合"),
                    Act::Cmd("cancel"),
                ),
                it(
                    'p',
                    ertangle_core::tr_noop!("處理程序與 Subagent"),
                    Act::Cmd("ps"),
                ),
                it(
                    'q',
                    ertangle_core::tr_noop!("各 agent 額度 (用量與重置時間)"),
                    Act::Cmd("quota"),
                ),
                it(
                    'k',
                    ertangle_core::tr_noop!("結束 session"),
                    Act::Cmd("kill"),
                ),
                it('z', ertangle_core::tr_noop!("休眠"), Act::Cmd("sleep")),
                it('w', ertangle_core::tr_noop!("喚醒"), Act::Cmd("wake")),
                it(
                    'x',
                    ertangle_core::tr_noop!("移除已結束的 session"),
                    Act::Cmd("rm"),
                ),
                it(
                    'X',
                    ertangle_core::tr_noop!("清除所有已結束的 session"),
                    Act::Cmd("clean"),
                ),
            ],
        ),
        ['g'] => (
            ertangle_core::tr_noop!("SPC g · git 與 worktree"),
            vec![
                it('d', "diff", Act::Cmd("diff")),
                it('w', "worktrees", Act::Cmd("worktrees")),
                it(
                    'm',
                    ertangle_core::tr_noop!("merge 回主工作區"),
                    Act::Cmd("merge"),
                ),
                it(
                    'n',
                    ertangle_core::tr_noop!("merge 乾跑 (dry-run)"),
                    Act::Cmd("merge --dry-run"),
                ),
                it(
                    'r',
                    ertangle_core::tr_noop!("合併並委派解衝突"),
                    Act::Cmd("merge --resolve"),
                ),
                it(
                    'c',
                    ertangle_core::tr_noop!("gc 已合併的 worktree"),
                    Act::Cmd("gc"),
                ),
                it(
                    'p',
                    ertangle_core::tr_noop!("封存已結束且已合併的 session"),
                    Act::Cmd("prune"),
                ),
            ],
        ),
        ['v'] => (
            ertangle_core::tr_noop!("SPC v · 檢視"),
            vec![
                it('o', "overview", Act::Cmd("overview")),
                it('k', ertangle_core::tr_noop!("任務視圖"), Act::Cmd("tasks")),
                it('l', ertangle_core::tr_noop!("切換版面"), Act::Cmd("layout")),
                it(
                    'g',
                    ertangle_core::tr_noop!("網格檢視 (一次看 4 個 session)"),
                    Act::Cmd("grid"),
                ),
                it(
                    'r',
                    ertangle_core::tr_noop!("原始文字／Markdown"),
                    Act::Cmd("raw"),
                ),
                it(
                    't',
                    ertangle_core::tr_noop!("顯示／隱藏思考"),
                    Act::Cmd("thoughts"),
                ),
                it(
                    'x',
                    ertangle_core::tr_noop!("展開／摺疊工具呼叫"),
                    Act::Cmd("tools"),
                ),
                it(
                    'p',
                    ertangle_core::tr_noop!("只看本專案／全部專案"),
                    Act::Cmd("scope"),
                ),
                it(
                    'b',
                    ertangle_core::tr_noop!("顯示／隱藏 Bus"),
                    Act::Cmd("bus"),
                ),
            ],
        ),
        ['m'] => (
            ertangle_core::tr_noop!("SPC m · 訊息"),
            vec![
                it(
                    'm',
                    ertangle_core::tr_noop!("訊息給選取的 session"),
                    Act::Prefill(Mode::Message, ""),
                ),
                it(
                    'v',
                    ertangle_core::tr_noop!("把最後一則 prompt 移到另一個 session"),
                    Act::Cmd("move"),
                ),
                it(
                    'b',
                    ertangle_core::tr_noop!("廣播給所有人"),
                    Act::Prefill(Mode::Command, "broadcast "),
                ),
                it(
                    't',
                    ertangle_core::tr_noop!("新增任務"),
                    Act::Prefill(Mode::Command, "task "),
                ),
                it(
                    'f',
                    ertangle_core::tr_noop!("附加檔案／圖片… (@路徑，Tab 自動完成)"),
                    Act::Prefill(Mode::Prompt, "@"),
                ),
                it(
                    'e',
                    ertangle_core::tr_noop!("Shell 命令 (在 session 工作目錄執行)"),
                    Act::Prefill(Mode::Prompt, "!"),
                ),
            ],
        ),
        ['d'] => (
            ertangle_core::tr_noop!("SPC d · 系統"),
            vec![
                it(
                    'Q',
                    ertangle_core::tr_noop!("關閉共用 daemon 並離開"),
                    Act::Cmd("shutdown"),
                ),
                it(
                    'R',
                    ertangle_core::tr_noop!("重啟共用 daemon (自動重連)"),
                    Act::Cmd("restart"),
                ),
                it(
                    'U',
                    ertangle_core::tr_noop!("更新本機的 ertangle 到最新版本"),
                    Act::Cmd("update"),
                ),
            ],
        ),
        _ => return None,
    })
}

fn close(app: &mut App) {
    app.mode = Mode::Normal;
    app.menu_path.clear();
}

pub(crate) fn open_menu(app: &mut App) {
    app.mode = Mode::Menu;
    app.menu_path.clear();
}

pub(crate) fn handle_menu_key(app: &mut App, writer: &mut HostRouter, key: KeyEvent) -> Result<()> {
    match key.code {
        KeyCode::Esc => close(app),
        KeyCode::Backspace => {
            if app.menu_path.pop().is_none() {
                close(app);
            }
        }
        KeyCode::Char(c @ '0'..='9') if app.menu_path.is_empty() => {
            close(app);
            if crate::strip::jump(app, c) {
                writer.set_active(&app.active_host);
            } else {
                app.status = tr!("專案列沒有編號 {c} 的專案", c = c);
            }
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            let Some((_, items)) = menu_items(&app.menu_path) else {
                close(app);
                return Ok(());
            };
            let Some(item) = items.iter().find(|i| i.key == c).copied() else {
                app.status = tr!("選單沒有 `{c}`", c = c);
                return Ok(());
            };
            match item.act {
                Act::Menu => app.menu_path.push(c),
                Act::Hint => {}
                Act::Cmd(cmd) => {
                    close(app);
                    execute_command(app, writer, cmd)?;
                }
                Act::Spawn => {
                    close(app);
                    start_spawn_picker(app);
                }
                Act::Handoff => {
                    close(app);
                    start_handoff_picker(app);
                }
                Act::Prefill(mode, text) => {
                    close(app);
                    prefill(app, mode, text);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// spawn picker
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ResumeScope {
    #[default]
    Here,
    All,
}

#[derive(Clone)]
pub(crate) enum PickStage {
    Agent,
    Model(AgentKind),
    /// Choose the host of a new session (multi-host only, before the agent stage).
    Host,
    /// Switch the model of a running session (`Space s m` / `:model`).
    SwitchModel {
        session: SessionId,
        kind: AgentKind,
    },
    HandoffRole {
        kind: AgentKind,
        model: Option<String>,
    },
    /// Answer an interactive question.
    Question {
        id: String,
        session: ertangle_core::SessionId,
        multi_select: bool,
        selected: std::collections::HashSet<String>,
        /// All questions in the same group that must be answered together, sorted by id.
        questions: Vec<ertangle_core::UserQuestion>,
        /// Index of the currently displayed question in `questions`.
        index: usize,
        /// Answered questions `(session, id, answers)`; sent together once the last question is answered.
        collected: Vec<(ertangle_core::SessionId, String, Vec<String>)>,
        /// Whether typing a custom answer (text does not filter options).
        custom_mode: bool,
        custom_text: String,
        /// Cursor inside `custom_text`, as a char index.
        custom_cursor: usize,
        /// How long after a question is shown before answer keys are accepted.
        arm_delay: std::time::Duration,
        /// Earliest moment answer keys (Enter, digits, skip) count for the current question;
        /// stray IME commit keys that arrive before this are dropped.
        armed_at: std::time::Instant,
        /// Rows the user scrolled the question text with PgUp/PgDn.
        scroll: u16,
        /// Largest useful `scroll`, written by the renderer so key handling can clamp it.
        scroll_max: std::cell::Cell<u16>,
    },
    /// Choose a multi-agent team playbook.
    Playbook,
    /// Choose an ended session to resume.
    Resume,
    /// Choose the session that gets a prompt typed in the wrong one.
    MovePrompt(crate::redirect::MovedPrompt),
    /// Pick the project to switch to.
    Project,
    /// Pick the target(s) for `:skill install|uninstall` when none was given.
    SkillTarget {
        base: PathBuf,
        global: bool,
        action: crate::commands::SkillAction,
    },
    /// Browse the local filesystem to pick a project folder.
    Directory {
        current: PathBuf,
    },
    /// Confirm resuming and sending prompt to an ended or sleeping session (T88).
    #[expect(dead_code, reason = "對話框狀態變體之部分欄位保留供後續流程讀取")]
    ConfirmResumePrompt {
        session: SessionId,
        label: String,
        status: SessionStatus,
        resumable: bool,
        text: String,
        attachments: Vec<Attachment>,
    },
    /// The session was stopped at a usage limit: raise it and go on, hand off, or end it.
    LimitReached {
        session: SessionId,
    },
    /// Offer to create a new session or resume a previous one when no session is selected (T96).
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "對話框狀態變體之部分欄位保留供後續流程讀取")
    )]
    NoSessionPrompt {
        text: String,
        attachments: Vec<Attachment>,
        can_resume: bool,
    },
    /// Launched without `--project` from a directory that is not a known project (T147):
    /// open it as a project, or choose another one.
    ConfirmStartupProject {
        /// Resolved startup project root.
        root: String,
        /// `root` is `$HOME` or a root/system directory.
        warn: bool,
        /// Number of other known projects (0 means "choose another" falls back to All Projects).
        others: usize,
    },
}

/// Sentinel value for the "Browse local folder..." item in the project picker. Uses a control char to avoid colliding with real paths.
/// Sentinel value for the "Use current folder" item in the folder picker.
pub(crate) const SELECT_VALUE: &str = "\u{0}select";
/// Sentinel value for the "Parent folder" item in the folder picker.
pub(crate) const PARENT_VALUE: &str = "..";
/// Sentinel value for the "Home folder" shortcut in the folder browser.
pub(crate) const HOME_VALUE: &str = "\u{0}home";

/// List subdirectories under `current`, plus parent and "Use current folder" rows.
pub(crate) fn directory_items(current: &Path) -> Vec<(String, String)> {
    // Place "Use this folder" at the top so users don't have to scroll to the bottom; follow with home and parent dirs.
    let mut items = vec![(tr!("* 使用此資料夾"), SELECT_VALUE.to_string())];
    // Omit `~/` when already in the home directory.
    if home_dir().is_some_and(|home| !same_dir(&home, current)) {
        items.push((tr!("  ~/"), HOME_VALUE.to_string()));
    }
    items.push((tr!("  ../"), PARENT_VALUE.to_string()));
    if let Ok(rd) = std::fs::read_dir(current) {
        let mut dirs: Vec<String> = rd
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        dirs.sort();
        for dir in dirs {
            items.push((format!("  {dir}/"), dir));
        }
    }
    items
}

/// Whether two paths refer to the same directory (symlinks and `..` normalized first).
fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Expand leading `~` or `~/` to the user's home directory.
pub(crate) fn expand_tilde_path(raw: &str) -> PathBuf {
    if raw == "~" {
        home_dir().unwrap_or_else(|| PathBuf::from(raw))
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home_dir()
            .map(|home| home.join(rest))
            .unwrap_or_else(|| PathBuf::from(raw))
    } else {
        PathBuf::from(raw)
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_dir())
}

/// `:project browse` / `Space p`: browse local folders starting from the current project and open one as a new project.
pub(crate) fn start_folder_browser(app: &mut App) {
    start_directory_picker(app, PathBuf::from(&app.active_project));
}

fn is_directory_shortcut(value: &str) -> bool {
    matches!(value, SELECT_VALUE | PARENT_VALUE | HOME_VALUE)
}

/// Refresh `Picker::items` for `PickStage::Directory` based on the current filter.
/// Keeps direct children + shortcuts for simple matching filters, and switches to recursive/anchored
/// path search when the query contains `/`, `~`, `..`, or has no direct child match.
fn refresh_directory_items(p: &mut Picker) {
    let PickStage::Directory { current } = &p.stage else {
        return;
    };
    let f = p.filter.trim();
    if f.is_empty() {
        p.items = directory_items(current);
        return;
    }
    let is_path_query = f.contains('/') || f.starts_with('~') || f == ".." || f.starts_with('.');
    if !is_path_query {
        let base = directory_items(current);
        if base
            .iter()
            .any(|(_, v)| !is_directory_shortcut(v) && fuzzy_score(f, v).is_some())
        {
            p.items = base;
            return;
        }
    }
    p.items = crate::attach::directory_suggestions(current, f, 50)
        .into_iter()
        .map(|(disp, resolved)| (format!("  {disp}"), resolved))
        .collect();
}

fn resolve_dir_target(current: &Path, raw: &str) -> PathBuf {
    let cand = expand_tilde_path(raw);
    if cand.is_absolute() {
        cand
    } else {
        current.join(cand)
    }
}

fn parent_dir(current: &Path) -> PathBuf {
    current
        .parent()
        .filter(|parent| *parent != current)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| current.to_path_buf())
}

/// Refresh `Picker::items` for `PickStage::Project` based on the current filter.
/// Known projects are scored first for non-path queries; when typing a path (`/`, `~`, `..`)
/// an exact typed directory is prioritized first and local directory suggestions are appended.
fn refresh_project_items(p: &mut Picker) {
    if !matches!(p.stage, PickStage::Project) {
        return;
    }
    let f = p.filter.trim();
    if f.is_empty() {
        p.items = p.base_items.clone();
        return;
    }
    let is_path_query = f.starts_with('~') || f == ".." || f.contains('/');

    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let resolved_typed = resolve_dir_target(&p.search_root, f);
    if is_path_query && resolved_typed.is_dir() {
        let key = resolved_typed
            .to_string_lossy()
            .trim_end_matches('/')
            .to_string();
        if seen.insert(key) {
            out.push((
                format!("+ {}/", f.trim_end_matches('/')),
                resolved_typed.to_string_lossy().to_string(),
            ));
        }
    }

    let mut scored: Vec<(i32, &(String, String))> = p
        .base_items
        .iter()
        .filter_map(|item| {
            let (label, value) = item;
            if is_path_query && value == ALL_PROJECTS_VALUE {
                return None;
            }
            fuzzy_score(f, label)
                .max(fuzzy_score(f, value))
                .map(|s| (s, item))
        })
        .collect();
    scored.sort_by_key(|(s, _)| std::cmp::Reverse(*s));

    for (_, (label, value)) in scored {
        if seen.insert(value.trim_end_matches('/').to_string()) {
            out.push((label.clone(), value.clone()));
        }
    }

    if is_path_query || out.is_empty() {
        for (disp, resolved) in crate::attach::directory_suggestions(&p.search_root, f, 30) {
            let key = resolved.trim_end_matches('/').to_string();
            if seen.insert(key) {
                out.push((format!("+ {disp}"), resolved));
            }
        }
    }
    p.items = out;
}

fn refresh_filtered_items(p: &mut Picker) {
    refresh_directory_items(p);
    refresh_project_items(p);
}

/// Enter (or refresh) the folder picker.
fn start_directory_picker(app: &mut App, current: PathBuf) {
    let items = directory_items(&current);
    let title = tr!("資料夾 {path}", path = current.display());
    app.picker = Some(Picker {
        stage: PickStage::Directory { current },
        resume_scope: ResumeScope::default(),
        title,
        items,
        base_items: Vec::new(),
        search_root: PathBuf::new(),
        filter: String::new(),
        filter_cursor: 0,
        cursor: 0,
        pending: None,
        loading: false,
        group_effort: false,
        variants: Default::default(),
        project_rows: Default::default(),
        load_error: None,
    });
    app.mode = Mode::Pick;
}

pub(crate) struct Picker {
    pub stage: PickStage,
    pub resume_scope: ResumeScope,
    pub title: String,
    /// `(display_label, value)`; empty string value means "default".
    pub items: Vec<(String, String)>,
    /// Unfiltered items for stages that dynamically merge external suggestions (e.g. `PickStage::Project`).
    pub base_items: Vec<(String, String)>,
    /// Base directory for path-based suggestions in `PickStage::Project`.
    pub search_root: PathBuf,
    pub filter: String,
    /// Cursor position in the filter input (char index).
    pub filter_cursor: usize,
    pub cursor: usize,
    /// Results of background query for available agent models (merged into `items` once received).
    pub pending: Option<std::sync::mpsc::Receiver<ertangle_adapter::models::ModelQuery>>,
    pub loading: bool,
    /// Problem encountered while querying models in the background (e.g. agy not logged in), shown below the list.
    pub load_error: Option<String>,
    /// Antigravity model ids encode effort at the end (`-low`, `-medium`, ...): the list shows only base names,
    /// and this maps each base to its available effort variants.
    pub group_effort: bool,
    pub variants: std::collections::HashMap<String, Vec<String>>,
    /// Structured row data for `PickStage::Project`, keyed by item value, so the
    /// renderer can lay out styled columns by display width instead of a flat label.
    pub project_rows: std::collections::HashMap<String, ProjectRow>,
}

/// Column data for one `PickStage::Project` row (rendered by `draw::project_row_spans`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectRow {
    /// Display name (`project_name()` or the localized "All Projects" label).
    pub name: String,
    /// Full project root path; empty for the "All Projects" row.
    pub path: String,
    /// Remote host name (`None` for local / single-host projects).
    pub host: Option<String>,
    pub live: usize,
    pub total: usize,
    /// Whether this row is the currently active scope.
    pub active: bool,
}

/// Split ids like `base-medium` into `(base, effort)`; returns `None` if there is no effort suffix.
pub(crate) fn split_effort_suffix(id: &str) -> Option<(&str, &str)> {
    let (base, suffix) = id.rsplit_once('-')?;
    ertangle_adapter::EFFORT_LEVELS
        .contains(&suffix)
        .then_some((base, suffix))
}

impl Picker {
    /// Hint shown when the input box is empty.
    pub(crate) fn placeholder(&self) -> String {
        match self.stage {
            PickStage::ConfirmStartupProject { warn: true, .. } => {
                tr!("⚠ 這是家目錄或系統目錄，agent 會在此執行並可存取其中所有檔案")
            }
            PickStage::Directory { .. } => tr!("輸入過濾資料夾，~ 回家目錄"),
            PickStage::Project => tr!("輸入過濾專案，或直接輸入路徑"),
            PickStage::SwitchModel { .. } => tr!("輸入過濾 model，或直接輸入名稱"),
            PickStage::ConfirmResumePrompt { .. }
            | PickStage::LimitReached { .. }
            | PickStage::NoSessionPrompt { .. }
            | PickStage::ConfirmStartupProject { .. } => tr!("選擇以確認或取消"),
            _ => tr!("輸入以過濾"),
        }
    }

    /// Keys of the picker for the status line, most important first.
    pub(crate) fn hints(&self) -> Vec<String> {
        let esc = || tr!("Esc 取消");
        match &self.stage {
            PickStage::Directory { .. } => {
                let back = if self.filter.is_empty() {
                    esc()
                } else {
                    tr!("Esc 清除過濾")
                };
                vec![tr!("Enter 開啟"), back, tr!("Tab 進入")]
            }
            PickStage::Project => vec![
                tr!("Enter 開啟"),
                esc(),
                tr!("Ctrl-B 瀏覽資料夾"),
                tr!("Ctrl-D/Del 移除"),
            ],
            PickStage::ConfirmStartupProject { .. } => {
                vec![tr!("Enter 選擇"), tr!("Esc 全部專案")]
            }
            PickStage::SwitchModel { .. } => vec![tr!("Enter 切換"), esc()],
            PickStage::MovePrompt(_) => vec![tr!("Enter 移過去"), esc()],
            PickStage::SkillTarget { action, .. } => {
                vec![tr!("Enter {action}", action = action), esc()]
            }
            PickStage::ConfirmResumePrompt { .. }
            | PickStage::LimitReached { .. }
            | PickStage::NoSessionPrompt { .. } => vec![tr!("Enter 選擇"), esc()],
            PickStage::Resume => vec![tr!("Enter 確認"), esc(), tr!("Tab 切換專案範圍")],
            PickStage::Question {
                multi_select,
                questions,
                index,
                custom_mode,
                ..
            } => {
                let free_text = questions.get(*index).is_some_and(|q| q.options.is_empty());
                let mut hints = if *custom_mode {
                    // Without options there is nothing to return to: Esc leaves the question.
                    let back = if free_text {
                        tr!("Esc 稍後回答")
                    } else {
                        tr!("Esc 返回選項")
                    };
                    vec![tr!("Enter 送出"), back]
                } else if *multi_select {
                    vec![
                        tr!("Enter 送出"),
                        tr!("1-9/Space 勾選"),
                        tr!("Esc 稍後回答"),
                        tr!("↑↓ 移動"),
                    ]
                } else {
                    vec![
                        tr!("Enter 選擇"),
                        tr!("1-9 直接選擇"),
                        tr!("Esc 稍後回答"),
                        tr!("↑↓ 移動"),
                    ]
                };
                if questions.len() > 1 && !*custom_mode {
                    hints.push(tr!("Ctrl+S 跳過此題"));
                } else if questions.len() > 1 && free_text {
                    hints.push(tr!("留空 Enter 跳過此題"));
                }
                hints
            }
            PickStage::Model(_) => vec![tr!("Enter 確認"), esc(), tr!("打字過濾")],
            _ => vec![tr!("Enter 確認"), esc()],
        }
    }

    /// Merge background query results into the list (called before each draw).
    pub(crate) fn poll_pending(&mut self) {
        let Some(rx) = &self.pending else { return };
        match rx.try_recv() {
            Ok(query) => {
                self.load_error = query.problem;
                let found = query.models;
                // Group by base name first before deciding whether to merge: only two or more effort variants
                // count as "different efforts of the same model" (ACP model options omit effort suffixes).
                let mut groups: Vec<(String, Vec<(String, String)>)> = Vec::new();
                for (label, value) in found {
                    let key = match split_effort_suffix(&value) {
                        Some((base, _)) if self.group_effort => base.to_string(),
                        _ => value.clone(),
                    };
                    match groups.iter_mut().find(|(k, _)| *k == key) {
                        Some((_, v)) => v.push((label, value)),
                        None => groups.push((key, vec![(label, value)])),
                    }
                }
                for (base, members) in groups {
                    let merge = self.group_effort
                        && members.len() >= 2
                        && members
                            .iter()
                            .all(|(_, v)| split_effort_suffix(v).is_some());
                    if merge {
                        for (_, v) in &members {
                            if let Some((_, eff)) = split_effort_suffix(v) {
                                self.variants
                                    .entry(base.clone())
                                    .or_default()
                                    .push(eff.to_string());
                            }
                        }
                        // Strip trailing effort tag such as `(Medium)` from the display name.
                        let name = members
                            .first()
                            .and_then(|(s, _)| s.split_once("  ("))
                            .map(|(_, n)| n.trim_end_matches(')'))
                            .and_then(|n| n.rsplit_once(" ("))
                            .map(|(n, _)| n.to_string());
                        let label = match name {
                            Some(n) => format!("{base}  ({n})"),
                            None => base.clone(),
                        };
                        if let Some(existing) = self.items.iter_mut().find(|(_, v)| *v == base) {
                            if existing.0 == existing.1 {
                                existing.0 = label;
                            }
                        } else {
                            self.items.push((label, base));
                        }
                    } else {
                        for (label, value) in members {
                            if let Some(existing) = self.items.iter_mut().find(|(_, v)| *v == value)
                            {
                                if existing.0 == existing.1 {
                                    existing.0 = label;
                                }
                            } else {
                                self.items.push((label, value));
                            }
                        }
                    }
                }
                if let PickStage::Model(k) | PickStage::SwitchModel { kind: k, .. } = &self.stage {
                    let cached: Vec<(String, String)> = self
                        .items
                        .iter()
                        .filter(|(_, v)| !v.is_empty())
                        .cloned()
                        .collect();
                    update_live_models_cache(k.clone(), cached);
                }
                self.loading = false;
                self.pending = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(_) => {
                self.loading = false;
                self.pending = None;
            }
        }
    }

    /// Items matching the filter. An empty filter keeps the original order; otherwise items
    /// are fuzzy-matched (see [`fuzzy_score`]) and sorted stably by descending score.
    pub(crate) fn visible(&self) -> Vec<&(String, String)> {
        let f = self.filter.trim();
        if f.is_empty() {
            return self.items.iter().collect();
        }
        // Folder browser: when `items` was populated by path search (no shortcut rows), it is already filtered and ranked.
        // Otherwise filter only against subdirectory names and hide shortcut rows while a filter query is active.
        let directory = matches!(self.stage, PickStage::Directory { .. });
        if directory && !self.items.iter().any(|(_, v)| is_directory_shortcut(v)) {
            return self.items.iter().collect();
        }
        if matches!(self.stage, PickStage::Project) {
            return self.items.iter().collect();
        }
        let mut scored: Vec<(i32, &(String, String))> = self
            .items
            .iter()
            .filter_map(|item| {
                let (label, value) = item;
                let score = if directory {
                    if is_directory_shortcut(value) {
                        return None;
                    }
                    fuzzy_score(f, value)
                } else {
                    fuzzy_score(f, label).max(fuzzy_score(f, value))
                };
                score.map(|s| (s, item))
            })
            .collect();
        scored.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
        scored.into_iter().map(|(_, item)| item).collect()
    }
}

/// Score tiers keep exact > prefix > substring > scattered subsequence matches.
const SCORE_EXACT: i32 = 1_000_000;
const SCORE_PREFIX: i32 = 800_000;
const SCORE_SUBSTRING: i32 = 600_000;
const SCORE_SUBSEQUENCE_MAX: i32 = 500_000;

fn is_word_boundary(c: char) -> bool {
    matches!(c, '-' | '_' | '/' | '.' | ':' | ' ' | '(')
}

fn small_i32(n: usize) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX).min(10_000)
}

/// Case-insensitive fuzzy match of `query` against `text`.
///
/// Returns `None` unless every char of `query` appears in `text` in order. Higher scores mean
/// tighter matches: exact > prefix > contiguous substring > subsequence, where subsequence
/// matches earn bonuses for word-boundary and consecutive hits and lose points for gaps and
/// text length. An empty query matches everything with `Some(0)`.
pub(crate) fn fuzzy_score(query: &str, text: &str) -> Option<i32> {
    let q = query.to_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let t = text.to_lowercase();
    let len_penalty = small_i32(t.chars().count());
    if t == q {
        return Some(SCORE_EXACT);
    }
    if t.starts_with(&q) {
        return Some(SCORE_PREFIX - len_penalty);
    }
    if let Some(pos) = t.find(&q) {
        let before = t.get(..pos).unwrap_or_default();
        let boundary = before.chars().last().is_none_or(is_word_boundary);
        let bonus = if boundary { 1_000 } else { 0 };
        let pos_penalty = small_i32(before.chars().count()).saturating_mul(10);
        return Some(SCORE_SUBSTRING + bonus - pos_penalty - len_penalty);
    }
    let mut wanted = q.chars().peekable();
    let mut score: i32 = 0;
    let mut prev: Option<char> = None;
    let mut last_match: Option<usize> = None;
    for (i, c) in t.chars().enumerate() {
        let Some(&want) = wanted.peek() else { break };
        if c == want {
            score = score.saturating_add(10);
            if prev.is_none_or(is_word_boundary) {
                score = score.saturating_add(30);
            }
            match last_match {
                Some(l) if l.saturating_add(1) == i => score = score.saturating_add(20),
                Some(l) => score = score.saturating_sub(small_i32(i.saturating_sub(l))),
                None => score = score.saturating_sub(small_i32(i)),
            }
            last_match = Some(i);
            wanted.next();
        }
        prev = Some(c);
    }
    if wanted.peek().is_some() {
        return None;
    }
    Some(score.min(SCORE_SUBSEQUENCE_MAX).saturating_sub(len_penalty))
}

type LiveModelsCache = std::sync::RwLock<std::collections::HashMap<String, Vec<(String, String)>>>;

static LIVE_CACHE: std::sync::LazyLock<LiveModelsCache> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new(std::collections::HashMap::new()));

pub(crate) fn update_live_models_cache(kind: AgentKind, models: Vec<(String, String)>) {
    if let Ok(mut cache) = LIVE_CACHE.write() {
        cache.insert(kind.id().to_string(), models);
    }
}

/// Available models for an agent: default + built-in list + cached list + `models` / `model` from config.toml.
pub(crate) fn model_choices(kind: &AgentKind) -> Vec<(String, String)> {
    let mut out = vec![(tr!("預設 (依 config.toml)"), String::new())];
    match kind {
        AgentKind::ClaudeCode => {
            out.extend(
                ertangle_adapter::models::CLAUDE_MODELS
                    .iter()
                    .map(|(id, name)| {
                        let name = ertangle_core::tr_dyn!(name);
                        (format!("{id}  ({name})"), id.to_string())
                    }),
            );
        }
        AgentKind::Antigravity => {
            out.extend(
                ertangle_adapter::models::ANTIGRAVITY_MODELS
                    .iter()
                    .map(|(id, name)| {
                        let name = ertangle_core::tr_dyn!(name);
                        (format!("{id}  ({name})"), id.to_string())
                    }),
            );
        }
        AgentKind::Copilot => {
            out.extend(
                ertangle_adapter::models::COPILOT_MODELS
                    .iter()
                    .map(|(id, name)| {
                        let name = ertangle_core::tr_dyn!(name);
                        (format!("{id}  ({name})"), id.to_string())
                    }),
            );
        }
        _ => {}
    }
    let key = kind.id().to_string();
    let need_fetch = if matches!(kind, AgentKind::ClaudeCode | AgentKind::Copilot) {
        false
    } else {
        LIVE_CACHE
            .read()
            .map(|c| !c.contains_key(&key))
            .unwrap_or(false)
    };
    if let Ok(cache) = LIVE_CACHE.read() {
        if let Some(cached) = cache.get(&key) {
            for (label, val) in cached {
                if !out.iter().any(|(_, v)| v == val) {
                    out.push((label.clone(), val.clone()));
                }
            }
        }
    }
    if need_fetch {
        if let Ok(mut cache) = LIVE_CACHE.write() {
            cache.entry(key).or_default();
        }
        let k = kind.clone();
        std::thread::spawn(move || {
            let found = ertangle_adapter::models::query_models(&k);
            if !found.is_empty() {
                update_live_models_cache(k, found);
            }
        });
    }
    let mut values: Vec<String> = Vec::new();
    let cwd = std::env::current_dir().unwrap_or_default();
    let cfg = ertangle_daemon::config::Config::load(&crate::paths::config_dir(), &cwd);
    if let Some(a) = cfg.agents.get(kind.id()) {
        for m in a.model.iter().chain(a.models.iter()) {
            if !values.contains(m) && !out.iter().any(|(_, v)| v == m) {
                values.push(m.clone());
            }
        }
    }
    out.extend(values.into_iter().map(|v| (v.clone(), v)));
    out
}

pub(crate) use ertangle_adapter::models::query_models;

/// Handoff: pick incoming agent and model, then send immediately (brief is generated by daemon).
pub(crate) fn start_handoff_picker(app: &mut App) {
    let Some(src) = app.selected_id() else {
        app.status = tr!("沒有選取的 session");
        return;
    };
    // A handoff stays on the source session's host, so there is no host stage.
    open_spawn_picker(app);
    app.handoff_from = Some(src);
    if let Some(p) = app.picker.as_mut() {
        p.title = tr!("交接給哪個 agent");
    }
}

/// `Space s m` / `:model`: switch the selected session's model via a fuzzy-searchable list.
pub(crate) fn start_model_picker(app: &mut App) {
    let Some((session, sess)) = app
        .selected_id()
        .and_then(|id| app.state.sessions.get(&id).map(|s| (id, s)))
    else {
        app.status = tr!("沒有選取的 session");
        return;
    };
    let kind = sess.kind.clone();
    let current = sess.model.clone();
    let items: Vec<(String, String)> = model_choices(&kind)
        .into_iter()
        .filter(|(_, v)| !v.is_empty())
        .collect();
    let cursor = current
        .as_deref()
        .and_then(|m| items.iter().position(|(_, v)| v == m))
        .unwrap_or(0);
    let title = tr!(
        "{agent} 切換 model (目前：{current})",
        agent = kind.id(),
        current = current.unwrap_or_else(|| tr!("(未回報)"))
    );
    let mut picker = Picker {
        stage: PickStage::SwitchModel {
            session,
            kind: kind.clone(),
        },
        resume_scope: ResumeScope::default(),
        title,
        items,
        base_items: Vec::new(),
        search_root: PathBuf::new(),
        filter: String::new(),
        filter_cursor: 0,
        cursor,
        pending: None,
        loading: false,
        group_effort: matches!(kind, AgentKind::Antigravity),
        variants: Default::default(),
        project_rows: Default::default(),
        load_error: None,
    };
    if matches!(
        kind,
        AgentKind::OpenCode | AgentKind::Antigravity | AgentKind::Codex
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // Receiver is gone if the picker was closed; ignore send failure.
            let _ = tx.send(ertangle_adapter::models::query_raw_models_detailed(&kind));
        });
        picker.pending = Some(rx);
        picker.loading = true;
    }
    app.picker = Some(picker);
    app.mode = Mode::Pick;
}

/// Open the question picker; if the question belongs to a group, also include other questions from the same session and group,
/// sorted by id and answered one by one.
pub(crate) fn start_question_picker(app: &mut App, q: &ertangle_core::UserQuestion) {
    let mut questions: Vec<ertangle_core::UserQuestion> = match &q.group {
        Some(g) => app
            .state
            .pending_questions
            .values()
            .filter(|o| o.session == q.session && o.group.as_ref() == Some(g))
            .cloned()
            .collect(),
        None => Vec::new(),
    };
    if !questions.iter().any(|o| o.id == q.id) {
        questions.push(q.clone());
    }
    questions.sort_by(|a, b| a.id.cmp(&b.id));
    let index = questions.iter().position(|o| o.id == q.id).unwrap_or(0);
    let mut picker = Picker {
        stage: PickStage::Question {
            id: String::new(),
            session: q.session.clone(),
            multi_select: false,
            selected: Default::default(),
            questions,
            index,
            collected: Vec::new(),
            custom_mode: false,
            custom_text: String::new(),
            custom_cursor: 0,
            arm_delay: app.question_arm_delay,
            armed_at: std::time::Instant::now(),
            scroll: 0,
            scroll_max: std::cell::Cell::new(0),
        },
        resume_scope: ResumeScope::default(),
        title: String::new(),
        items: Vec::new(),
        base_items: Vec::new(),
        search_root: PathBuf::new(),
        filter: String::new(),
        filter_cursor: 0,
        cursor: 0,
        pending: None,
        loading: false,
        group_effort: false,
        variants: Default::default(),
        project_rows: Default::default(),
        load_error: None,
    };
    load_question(&mut picker, index);
    app.mode = Mode::Pick;
    app.picker = Some(picker);
}

/// Mark all questions in the current picker as dismissed so it won't auto-reopen (manual Enter still opens it).
fn dismiss_open_questions(app: &mut App) {
    if let Some(Picker {
        stage: PickStage::Question { questions, .. },
        ..
    }) = app.picker.as_ref()
    {
        app.dismissed_questions
            .extend(questions.iter().map(|q| q.id.clone()));
    }
}

/// Load `questions[index]` into the picker (resets cursor, checks, and custom input).
fn load_question(p: &mut Picker, index: usize) {
    let PickStage::Question {
        id,
        session,
        multi_select,
        selected,
        questions,
        index: cur,
        custom_mode,
        custom_text,
        custom_cursor,
        arm_delay,
        armed_at,
        scroll,
        ..
    } = &mut p.stage
    else {
        return;
    };
    let Some(q) = questions.get(index) else {
        return;
    };
    // Re-arm on every question so an IME burst cannot answer the next one too.
    let now = std::time::Instant::now();
    *armed_at = now.checked_add(*arm_delay).unwrap_or(now);
    *scroll = 0;
    *cur = index;
    *id = q.id.clone();
    *session = q.session.clone();
    *multi_select = q.multi_select;
    selected.clear();
    custom_text.clear();
    *custom_cursor = 0;
    *custom_mode = q.options.is_empty() && q.custom;
    p.items = q
        .options
        .iter()
        .map(|o| (o.label.clone(), o.label.clone()))
        .collect();
    p.title = if questions.len() > 1 {
        tr!("問題 ({n}/{total})", n = index + 1, total = questions.len())
    } else {
        tr!("問題")
    };
    p.filter.clear();
    p.filter_cursor = 0;
    p.cursor = 0;
}

/// Number of cursor rows for the current question (options + "Custom answer" row).
fn question_rows(p: &Picker) -> usize {
    let PickStage::Question {
        questions, index, ..
    } = &p.stage
    else {
        return 0;
    };
    let custom = questions.get(*index).is_some_and(|q| q.custom);
    p.items.len() + usize::from(custom)
}

/// Record the answer for the current question; advance if more remain, otherwise submit the whole group.
fn finish_question(app: &mut App, writer: &mut HostRouter, answers: Vec<String>) -> Result<()> {
    let Some(p) = app.picker.as_mut() else {
        return Ok(());
    };
    let next = {
        let PickStage::Question {
            id,
            session,
            collected,
            questions,
            index,
            ..
        } = &mut p.stage
        else {
            return Ok(());
        };
        collected.push((session.clone(), id.clone(), answers));
        (*index + 1 < questions.len()).then_some(*index + 1)
    };
    if let Some(next) = next {
        load_question(p, next);
        return Ok(());
    }
    let collected = match std::mem::replace(&mut p.stage, PickStage::Agent) {
        PickStage::Question { collected, .. } => collected,
        _ => Vec::new(),
    };
    // Do not auto-reopen before the daemon clears the question.
    app.dismissed_questions
        .extend(collected.iter().map(|(_, id, _)| id.clone()));
    app.picker = None;
    app.mode = Mode::Normal;
    for (session, id, answers) in collected {
        crate::send(
            writer,
            &ertangle_protocol::Request::AnswerQuestion {
                session,
                id,
                answers,
            },
        )?;
    }
    app.status = tr!("已送出問題回覆");
    Ok(())
}

/// Key handling for the question picker: no type-to-filter; custom answer uses a separate input mode.
fn handle_question_key(app: &mut App, writer: &mut HostRouter, key: KeyEvent) -> Result<()> {
    let Some(p) = app.picker.as_mut() else {
        return Ok(());
    };
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let rows = question_rows(p);
    let n_opts = p.items.len();
    let (multi, custom_mode, armed) = match &mut p.stage {
        PickStage::Question {
            multi_select,
            custom_mode,
            armed_at,
            scroll,
            scroll_max,
            ..
        } => {
            match key.code {
                KeyCode::PageUp => {
                    *scroll = scroll.saturating_sub(QUESTION_SCROLL_STEP);
                    return Ok(());
                }
                KeyCode::PageDown => {
                    *scroll = scroll
                        .saturating_add(QUESTION_SCROLL_STEP)
                        .min(scroll_max.get());
                    return Ok(());
                }
                _ => {}
            }
            let armed = key.kind != KeyEventKind::Repeat && std::time::Instant::now() >= *armed_at;
            (*multi_select, *custom_mode, armed)
        }
        _ => return Ok(()),
    };
    // IME commits and auto-repeat can leak Enter/digits right after the picker opens;
    // those must never answer (or skip) a question the user has not read yet.
    if !armed && is_question_answer_key(&key, multi, custom_mode) {
        return Ok(());
    }

    if custom_mode {
        return handle_custom_input(app, writer, key);
    }
    let toggle = |p: &mut Picker, i: usize| {
        let Some((_, val)) = p.items.get(i).cloned() else {
            return;
        };
        if let PickStage::Question { selected, .. } = &mut p.stage {
            if !selected.remove(&val) {
                selected.insert(val);
            }
        }
    };
    let enter_custom = |p: &mut Picker| {
        if let PickStage::Question {
            custom_mode,
            custom_text,
            custom_cursor,
            ..
        } = &mut p.stage
        {
            *custom_mode = true;
            *custom_cursor = custom_text.chars().count();
        }
    };
    match key.code {
        KeyCode::Esc => {
            // Do not answer: question stays pending.
            dismiss_open_questions(app);
            app.picker = None;
            app.mode = Mode::Normal;
        }
        KeyCode::Down | KeyCode::Tab => {
            if rows > 0 {
                p.cursor = (p.cursor + 1) % rows;
            }
        }
        KeyCode::Up | KeyCode::BackTab => {
            if rows > 0 {
                p.cursor = (p.cursor + rows - 1) % rows;
            }
        }
        KeyCode::Char('n') if ctrl => {
            if rows > 0 {
                p.cursor = (p.cursor + 1) % rows;
            }
        }
        KeyCode::Char('p') if ctrl => {
            if rows > 0 {
                p.cursor = (p.cursor + rows - 1) % rows;
            }
        }
        KeyCode::Char(' ') if multi && !ctrl => {
            if p.cursor < n_opts {
                let c = p.cursor;
                toggle(p, c);
            } else if p.cursor < rows {
                enter_custom(p);
            }
        }
        KeyCode::Char('s') if ctrl => return skip_question(app, writer),
        KeyCode::Char(c @ '1'..='9') if !ctrl => {
            let i = (c as usize) - ('1' as usize);
            if i >= rows {
                return Ok(());
            }
            p.cursor = i;
            if i >= n_opts {
                enter_custom(p);
            } else if multi {
                toggle(p, i);
            } else if let Some((_, v)) = p.items.get(i).cloned() {
                return finish_question(app, writer, vec![v]);
            }
        }
        KeyCode::Enter => {
            if p.cursor >= n_opts && p.cursor < rows {
                enter_custom(p);
                return Ok(());
            }
            let highlighted = p.items.get(p.cursor).map(|(_, v)| v.clone());
            let answers = if multi {
                let mut ans = ordered_selection(p);
                if ans.is_empty() {
                    ans.extend(highlighted);
                }
                ans
            } else {
                highlighted.into_iter().collect()
            };
            return finish_question(app, writer, answers);
        }
        _ => {}
    }
    Ok(())
}

/// Rows PgUp/PgDn scroll the question text by.
const QUESTION_SCROLL_STEP: u16 = 3;

/// Keys that answer, skip, or change the answer of a question; these are held back while
/// the picker is still arming and ignored when they are auto-repeats.
fn is_question_answer_key(key: &KeyEvent, multi: bool, custom_mode: bool) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Enter => true,
        _ if custom_mode => false,
        KeyCode::Char('s') => ctrl,
        KeyCode::Char('1'..='9') => !ctrl,
        KeyCode::Char(' ') => multi && !ctrl,
        _ => false,
    }
}

/// Skip the current question in a group (submits empty answers); at least one question in the group must be answered, so cannot skip all.
fn skip_question(app: &mut App, writer: &mut HostRouter) -> Result<()> {
    let Some(p) = app.picker.as_ref() else {
        return Ok(());
    };
    let PickStage::Question {
        questions,
        index,
        collected,
        ..
    } = &p.stage
    else {
        return Ok(());
    };
    if questions.len() < 2 {
        return Ok(());
    }
    let last = *index + 1 == questions.len();
    if last && collected.iter().all(|(_, _, a)| a.is_empty()) {
        app.status = tr!("至少要回答群組中的一題");
        return Ok(());
    }
    finish_question(app, writer, Vec::new())
}

/// Checked options in the order given by the question.
fn ordered_selection(p: &Picker) -> Vec<String> {
    let PickStage::Question { selected, .. } = &p.stage else {
        return Vec::new();
    };
    p.items
        .iter()
        .filter(|(_, v)| selected.contains(v))
        .map(|(_, v)| v.clone())
        .collect()
}

/// Previous word boundary (char index) before `cur`: skip spaces, then the word.
fn word_start(chars: &[char], cur: usize) -> usize {
    let mut i = cur.min(chars.len());
    while i > 0 && chars.get(i - 1).is_some_and(|c| c.is_whitespace()) {
        i -= 1;
    }
    while i > 0 && chars.get(i - 1).is_some_and(|c| !c.is_whitespace()) {
        i -= 1;
    }
    i
}

/// Next word boundary (char index) after `cur`: skip the word, then spaces.
fn word_end(chars: &[char], cur: usize) -> usize {
    let mut i = cur.min(chars.len());
    while i < chars.len() && chars.get(i).is_some_and(|c| !c.is_whitespace()) {
        i += 1;
    }
    while i < chars.len() && chars.get(i).is_some_and(|c| c.is_whitespace()) {
        i += 1;
    }
    i
}

/// Remove chars in `[from, to)` (char indices).
fn remove_chars(text: &mut String, from: usize, to: usize) {
    let b0 = crate::input::byte_index(text, from);
    let b1 = crate::input::byte_index(text, to);
    text.replace_range(b0..b1, "");
}

/// Insert `s` at char cursor `cur` and advance the cursor.
pub(crate) fn insert_at(text: &mut String, cur: &mut usize, s: &str) {
    let b = crate::input::byte_index(text, *cur);
    text.insert_str(b, s);
    *cur += s.chars().count();
}

/// Single-line editor shared by the custom-answer row. Returns true when the
/// key was an editing/movement key (and was consumed).
pub(crate) fn edit_line(text: &mut String, cur: &mut usize, key: &KeyEvent) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    *cur = (*cur).min(n);
    match key.code {
        KeyCode::Left if ctrl || alt => *cur = word_start(&chars, *cur),
        KeyCode::Right if ctrl || alt => *cur = word_end(&chars, *cur),
        KeyCode::Left => *cur = cur.saturating_sub(1),
        KeyCode::Right => *cur = (*cur + 1).min(n),
        KeyCode::Home => *cur = 0,
        KeyCode::End => *cur = n,
        KeyCode::Char('a') if ctrl => *cur = 0,
        KeyCode::Char('e') if ctrl => *cur = n,
        KeyCode::Backspace if alt => {
            let s = word_start(&chars, *cur);
            remove_chars(text, s, *cur);
            *cur = s;
        }
        KeyCode::Backspace => {
            if *cur > 0 {
                remove_chars(text, *cur - 1, *cur);
                *cur -= 1;
            }
        }
        KeyCode::Delete => {
            if *cur < n {
                remove_chars(text, *cur, *cur + 1);
            }
        }
        KeyCode::Char('w') if ctrl => {
            let s = word_start(&chars, *cur);
            remove_chars(text, s, *cur);
            *cur = s;
        }
        KeyCode::Char('u') if ctrl => {
            remove_chars(text, 0, *cur);
            *cur = 0;
        }
        KeyCode::Char('k') if ctrl => remove_chars(text, *cur, n),
        KeyCode::Char(c) if !ctrl && !alt => {
            let mut buf = [0u8; 4];
            insert_at(text, cur, c.encode_utf8(&mut buf));
        }
        _ => return false,
    }
    true
}

/// Filter input box editing; resets cursor to the first item when text changes. Returns whether the key was consumed.
fn edit_line_filter(p: &mut Picker, key: &KeyEvent) -> bool {
    let before = p.filter.clone();
    if !edit_line(&mut p.filter, &mut p.filter_cursor, key) {
        return false;
    }
    if p.filter != before {
        p.cursor = 0;
        refresh_filtered_items(p);
    }
    true
}

/// Paste into the custom-answer row when it is active. Returns false if not.
pub(crate) fn paste_custom(app: &mut App, text: &str) -> bool {
    let Some(Picker {
        stage:
            PickStage::Question {
                custom_mode: true,
                custom_text,
                custom_cursor,
                ..
            },
        ..
    }) = app.picker.as_mut()
    else {
        // General picker: paste into filter input (option mode of question picker does not accept paste).
        let Some(p) = app.picker.as_mut() else {
            return false;
        };
        if matches!(p.stage, PickStage::Question { .. }) {
            return false;
        }
        let flat = text.replace("\r\n", " ").replace(['\r', '\n'], " ");
        insert_at(&mut p.filter, &mut p.filter_cursor, &flat);
        p.cursor = 0;
        refresh_filtered_items(p);
        return true;
    };
    let flat = text.replace("\r\n", " ").replace(['\r', '\n'], " ");
    insert_at(custom_text, custom_cursor, &flat);
    true
}

/// Reconcile the open question picker with `app.state.pending_questions`:
/// drop questions resolved elsewhere (web, another client), advance to the
/// next remaining one, and close the picker when none remain. Returns true if
/// the picker changed.
pub(crate) fn reconcile_question_picker(app: &mut App) -> bool {
    let Some(p) = app.picker.as_mut() else {
        return false;
    };
    let PickStage::Question {
        id,
        questions,
        index,
        collected,
        ..
    } = &mut p.stage
    else {
        return false;
    };
    let pending = &app.state.pending_questions;
    if questions.iter().all(|q| pending.contains_key(&q.id)) {
        return false;
    }
    let old_index = *index;
    let current_alive = pending.contains_key(id.as_str());
    let kept_before = questions
        .iter()
        .take(old_index)
        .filter(|q| pending.contains_key(&q.id))
        .count();
    questions.retain(|q| pending.contains_key(&q.id));
    collected.retain(|(_, cid, _)| pending.contains_key(cid));
    if questions.is_empty() {
        app.picker = None;
        app.mode = Mode::Normal;
        app.status = tr!("問題已在其他地方回答");
        return true;
    }
    if current_alive {
        // Same question stays open; only its position/total changed.
        let cur = id.clone();
        let pos = questions.iter().position(|q| q.id == cur).unwrap_or(0);
        *index = pos;
        let total = questions.len();
        p.title = if total > 1 {
            tr!("問題 ({n}/{total})", n = pos + 1, total = total)
        } else {
            tr!("問題")
        };
    } else {
        let next = kept_before.min(questions.len() - 1);
        load_question(p, next);
        app.status = tr!("問題已在其他地方回答");
    }
    true
}

/// Custom answer input mode: all characters (including spaces) are part of the answer.
fn handle_custom_input(app: &mut App, writer: &mut HostRouter, key: KeyEvent) -> Result<()> {
    let Some(p) = app.picker.as_mut() else {
        return Ok(());
    };
    let has_options = !p.items.is_empty();
    let in_group = matches!(&p.stage, PickStage::Question { questions, .. } if questions.len() > 1);
    let multi = matches!(
        p.stage,
        PickStage::Question {
            multi_select: true,
            ..
        }
    );
    let PickStage::Question {
        custom_mode,
        custom_text,
        custom_cursor,
        ..
    } = &mut p.stage
    else {
        return Ok(());
    };
    if edit_line(custom_text, custom_cursor, &key) {
        return Ok(());
    }
    match key.code {
        KeyCode::Esc => {
            if has_options {
                *custom_mode = false;
                custom_text.clear();
                *custom_cursor = 0;
            } else {
                // No options to return to: exit directly, leaving the question pending.
                dismiss_open_questions(app);
                app.picker = None;
                app.mode = Mode::Normal;
            }
        }
        KeyCode::Enter => {
            let text = custom_text.trim().to_string();
            if text.is_empty() {
                if has_options {
                    *custom_mode = false;
                    return Ok(());
                }
                // Optional free-text-only field: pressing Enter on empty skips it in a group.
                if in_group {
                    return skip_question(app, writer);
                }
                return Ok(());
            }
            let mut answers = if multi {
                ordered_selection(p)
            } else {
                Vec::new()
            };
            answers.push(text);
            return finish_question(app, writer, answers);
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn start_spawn_picker(app: &mut App) {
    open_spawn_picker(app);
    if app.has_multiple_hosts() {
        show_host_stage(app);
    }
}

/// Pin the spawn target and open the picker at the agent stage.
fn open_spawn_picker(app: &mut App) {
    app.handoff_from = None;
    // Pin the target host (and project cwd when on a project header) now so later
    // cursor/frame updates cannot redirect the spawn.
    let (target_host, target_cwd) = app.resolve_spawn_target();
    app.spawn_host = Some(target_host);
    app.spawn_cwd = target_cwd;
    app.picker = Some(Picker {
        stage: PickStage::Agent,
        resume_scope: ResumeScope::default(),
        title: String::new(),
        items: Vec::new(),
        base_items: Vec::new(),
        search_root: PathBuf::new(),
        filter: String::new(),
        filter_cursor: 0,
        cursor: 0,
        pending: None,
        loading: false,
        group_effort: false,
        variants: Default::default(),
        project_rows: Default::default(),
        load_error: None,
    });
    show_agent_stage(app);
    app.mode = Mode::Pick;
}

/// Turn the open picker into the agent stage, naming the pinned host when there are several.
fn show_agent_stage(app: &mut App) {
    // User-configured worker order comes first; remaining keep built-in order.
    let order =
        ertangle_daemon::config::Config::load(&crate::paths::config_dir(), &app.active_project)
            .defaults
            .worker_order;
    let rank = |id: &str| order.iter().position(|o| o == id).unwrap_or(usize::MAX);
    let mut kinds = AgentKind::builtins().to_vec();
    kinds.sort_by_key(|k| rank(k.id()));
    let items = kinds
        .iter()
        .map(|k| (k.id().to_string(), k.id().to_string()))
        .collect();
    let title = match &app.spawn_host {
        Some(host) if app.has_multiple_hosts() => tr!("選擇 agent (@{host})", host = host),
        _ => tr!("選擇 agent"),
    };
    if let Some(p) = app.picker.as_mut() {
        p.title = title;
        p.items = items;
        p.filter.clear();
        p.filter_cursor = 0;
        p.cursor = 0;
        p.stage = PickStage::Agent;
    }
}

/// `Space s b` / `:playbook`: list built-in and custom team playbooks; after selecting, prompt for goal.
pub(crate) fn start_playbook_picker(app: &mut App) {
    let cwd = std::env::current_dir().unwrap_or_default();
    let cfg = ertangle_daemon::config::Config::load(&crate::paths::config_dir(), &cwd);
    let items: Vec<(String, String)> = cfg
        .playbooks()
        .into_iter()
        .map(|(name, pb)| (format!("{name}  ({})", pb.description), name))
        .collect();
    if items.is_empty() {
        app.status = tr!("沒有可用的 playbook");
        return;
    }
    app.picker = Some(Picker {
        stage: PickStage::Playbook,
        resume_scope: ResumeScope::default(),
        title: tr!("選擇團隊範本 (選完輸入目標需求)"),
        items,
        base_items: Vec::new(),
        search_root: PathBuf::new(),
        filter: String::new(),
        filter_cursor: 0,
        cursor: 0,
        pending: None,
        loading: false,
        group_effort: false,
        variants: Default::default(),
        project_rows: Default::default(),
        load_error: None,
    });
    app.mode = Mode::Pick;
}

/// `:skill install|uninstall` with no target: pick from detected targets plus `all`.
pub(crate) fn start_skill_target_picker(
    app: &mut App,
    base: PathBuf,
    global: bool,
    action: crate::commands::SkillAction,
) {
    let items = crate::commands::skill_picker_items(&base, global);
    app.picker = Some(Picker {
        stage: PickStage::SkillTarget {
            base,
            global,
            action,
        },
        resume_scope: ResumeScope::default(),
        title: tr!("選擇 skill 目標"),
        items,
        base_items: Vec::new(),
        search_root: PathBuf::new(),
        filter: String::new(),
        filter_cursor: 0,
        cursor: 0,
        pending: None,
        loading: false,
        group_effort: false,
        variants: Default::default(),
        project_rows: Default::default(),
        load_error: None,
    });
    app.mode = Mode::Pick;
}

pub(crate) fn format_compact_age(now_ms: u64, created_ms: u64) -> String {
    let secs = now_ms.saturating_sub(created_ms) / 1000;
    if secs >= 86_400 {
        format!("{}d", secs / 86_400)
    } else if secs >= 3600 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}m", secs / 60)
    }
}

/// Max chars of the summary snippet shown in a resume picker row.
const RESUME_SUMMARY_MAX: usize = 48;

/// Picks a one-line summary for a resume picker row: the status note (unless it is a generic
/// `:resume` restart note), otherwise the session's latest user prompt from the transcript.
pub(crate) fn resume_summary(app: &App, s: &ertangle_core::Session) -> Option<String> {
    let from_note = crate::quota_note::session_note(app, s)
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty() && !n.contains(":resume"));
    let raw = from_note.or_else(|| {
        let lines = app.state.transcripts.get(&s.id).or_else(|| {
            app.hosts
                .values()
                .find_map(|h| h.state.transcripts.get(&s.id))
        })?;
        lines.iter().rev().find_map(|line| {
            ertangle_core::parse_prompt_line(line)
                .map(|(_, t)| t.trim())
                .filter(|t| !t.is_empty())
                .map(str::to_string)
        })
    })?;
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > RESUME_SUMMARY_MAX {
        let cut: String = collapsed.chars().take(RESUME_SUMMARY_MAX).collect();
        Some(format!("{cut}…"))
    } else {
        Some(collapsed)
    }
}

struct ResumeCandidate<'a> {
    host: &'a str,
    session: &'a ertangle_core::Session,
    is_archived: bool,
}

fn push_resume_candidates<'a>(
    out: &mut Vec<ResumeCandidate<'a>>,
    host: &'a str,
    sessions: impl Iterator<Item = &'a ertangle_core::Session>,
    is_archived: bool,
) {
    for session in sessions {
        if !out.iter().any(|c| c.session.id == session.id) {
            out.push(ResumeCandidate {
                host,
                session,
                is_archived,
            });
        }
    }
}

/// Rebuild resume picker items: filter by scope, add parent annotation and project prefix.
pub(crate) fn rebuild_resume_items(app: &App, scope: ResumeScope) -> Vec<(String, String)> {
    let mut ended: Vec<ResumeCandidate<'_>> = Vec::new();
    // Collect ended and archived historical sessions across local and multi-host.
    for (host_name, h) in &app.hosts {
        if app.host_filter.as_ref().is_some_and(|f| f != host_name) {
            continue;
        }
        push_resume_candidates(
            &mut ended,
            host_name.as_str(),
            h.state.sessions.values().filter(|s| !s.status.is_live()),
            false,
        );
        push_resume_candidates(
            &mut ended,
            host_name.as_str(),
            h.state
                .archived_sessions
                .values()
                .filter(|s| s.native_id.is_some()),
            true,
        );
    }
    if app
        .host_filter
        .as_ref()
        .is_none_or(|f| f == &app.active_host)
    {
        push_resume_candidates(
            &mut ended,
            app.active_host.as_str(),
            app.state.sessions.values().filter(|s| !s.status.is_live()),
            false,
        );
        push_resume_candidates(
            &mut ended,
            app.active_host.as_str(),
            app.state
                .archived_sessions
                .values()
                .filter(|s| s.native_id.is_some()),
            true,
        );
    }

    // Build an id -> label map covering live, ended, and archived sessions on all hosts.
    let mut parent_map: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for h in app.hosts.values() {
        for s in h
            .state
            .sessions
            .values()
            .chain(h.state.archived_sessions.values())
        {
            parent_map.insert(s.id.clone(), s.display_name().to_string());
        }
    }
    for s in app
        .state
        .sessions
        .values()
        .chain(app.state.archived_sessions.values())
    {
        parent_map.insert(s.id.clone(), s.display_name().to_string());
    }

    // Single-host labels keep path-based disambiguation of identical directory names.
    let mut all_roots: Vec<&str> = Vec::new();
    for candidate in &ended {
        let root = candidate.session.project_root();
        if !all_roots.contains(&root) {
            all_roots.push(root);
        }
    }

    let is_multi_host = app.has_multiple_hosts();
    if scope == ResumeScope::Here {
        ended.retain(|c| app.is_in_scope(c.host, c.session.project_root()));
    }

    ended.sort_by_key(|c| std::cmp::Reverse(c.session.ended_or_created_ms()));
    let now_ms = ertangle_core::now_millis();
    ended
        .into_iter()
        .map(|candidate| {
            let s = candidate.session;
            let host_name = candidate.host;
            let kind_model = match &s.model {
                Some(m) if !m.is_empty() => format!("{}:{}", s.kind.id(), m),
                _ => s.kind.id().to_string(),
            };
            let age = format_compact_age(now_ms, s.ended_or_created_ms());
            let summary_suffix = resume_summary(app, s)
                .map(|snippet| format!("  — {snippet}"))
                .unwrap_or_default();
            let resumable_glyph = if s.native_id.is_some() { "↻" } else { "–" };
            let parent_suffix = match &s.parent {
                Some(pid) => {
                    let plabel = parent_map
                        .get(pid)
                        .cloned()
                        .unwrap_or_else(|| crate::app::short(pid));
                    format!("  ↳ {plabel}")
                }
                None => String::new(),
            };
            let proj_prefix = if scope == ResumeScope::All {
                if is_multi_host {
                    let pname = app.resolve_logical_project(host_name, s.project_root());
                    format!("[{pname}@{host_name}] ")
                } else {
                    let pname = crate::app::project_name(s.project_root(), &all_roots);
                    format!("[{pname}] ")
                }
            } else if is_multi_host && host_name != crate::hosts::LOCAL_HOST {
                // Here scope already implies the project; only flag remote sessions.
                format!("[@{host_name}] ")
            } else {
                String::new()
            };
            let tag_part = if candidate.is_archived {
                let tag = tr!("封存");
                format!(" [{tag}]")
            } else {
                String::new()
            };
            let label = format!(
                "{proj_prefix}{} {}{tag_part}  {}  {}  {}{parent_suffix}{summary_suffix}",
                s.glyph(),
                s.name_with_label(),
                kind_model,
                age,
                resumable_glyph
            );
            (label, s.id.clone())
        })
        .collect()
}

pub(crate) fn start_resume_picker(app: &mut App) {
    let all_items = rebuild_resume_items(app, ResumeScope::All);
    if all_items.is_empty() {
        app.status = tr!("沒有可接續的 session (已結束且具備對話 id)");
        return;
    }

    let is_here_scope = if app.has_multiple_hosts() {
        app.effective_project_scope().is_some()
    } else {
        app.scope_here
    };
    let resume_scope = if is_here_scope {
        ResumeScope::Here
    } else {
        ResumeScope::All
    };
    let items = if resume_scope == ResumeScope::All {
        all_items
    } else {
        rebuild_resume_items(app, ResumeScope::Here)
    };

    let cursor = app
        .selected_id()
        .and_then(|sel| items.iter().position(|(_, id)| id == &sel))
        .unwrap_or(0);

    app.picker = Some(Picker {
        stage: PickStage::Resume,
        resume_scope,
        title: tr!("接續 session"),
        items,
        base_items: Vec::new(),
        search_root: PathBuf::new(),
        filter: String::new(),
        filter_cursor: 0,
        cursor,
        pending: None,
        loading: false,
        group_effort: false,
        variants: Default::default(),
        project_rows: Default::default(),
        load_error: None,
    });
    app.mode = Mode::Pick;
}

/// Open confirmation picker to resume a stopped/sleeping session and send a prompt (T88).
pub(crate) fn start_confirm_resume_prompt(
    app: &mut App,
    session: SessionId,
    label: String,
    status: SessionStatus,
    resumable: bool,
    text: String,
    attachments: Vec<Attachment>,
) {
    let items = if status == SessionStatus::Sleeping || resumable {
        vec![
            (tr!("是，接續並送出"), "confirm".to_string()),
            (tr!("否，保留草稿並取消"), "cancel".to_string()),
        ]
    } else {
        vec![(
            tr!("保留草稿並取消 (此 session 無可接續的對話 id)"),
            "cancel".to_string(),
        )]
    };

    let status_str = match status {
        SessionStatus::Sleeping => tr!("休眠中"),
        SessionStatus::Exited => tr!("已結束"),
        SessionStatus::Failed => tr!("失敗"),
        _ => format!("{status:?}"),
    };
    let title = tr!(
        "Session \"{label}\" 已停止 ({status})，是否接續並送出 prompt？",
        label = label,
        status = status_str
    );

    app.picker = Some(Picker {
        stage: PickStage::ConfirmResumePrompt {
            session,
            label,
            status,
            resumable,
            text,
            attachments,
        },
        resume_scope: ResumeScope::Here,
        title,
        items,
        base_items: Vec::new(),
        search_root: PathBuf::new(),
        filter: String::new(),
        filter_cursor: 0,
        cursor: 0,
        pending: None,
        loading: false,
        group_effort: false,
        variants: Default::default(),
        project_rows: Default::default(),
        load_error: None,
    });
    app.mode = Mode::Pick;
}

/// Doubles `limit` until it leaves clear room above `spent`, so the session does not stop again soon.
fn raised_limit(spent: f64, limit: f64) -> f64 {
    let mut raised = limit.max(1.0) * 2.0;
    while raised.is_finite() && raised < spent * 1.5 {
        raised *= 2.0;
    }
    raised
}

/// Opens the limit menu when the selected session is stopped at a usage limit.
pub(crate) fn start_limit_picker(app: &mut App) -> bool {
    let Some((session, label, hit)) = app
        .selected_id()
        .and_then(|id| app.state.sessions.get(&id))
        .filter(|s| s.is_stopped_at_limit())
        .and_then(|s| {
            s.limit_hit
                .map(|hit| (s.id.clone(), s.display_name().to_string(), hit))
        })
    else {
        return false;
    };
    let raised = raised_limit(hit.spent, hit.limit);
    let mut items = match hit.kind {
        LimitKind::Tokens => vec![
            (
                tr!(
                    "調高到 {limit} 並繼續",
                    limit = ertangle_core::human_tokens(raised as u64)
                ),
                format!("tokens:{}", raised as u64),
            ),
            (tr!("這個 session 不再限制並繼續"), "tokens:0".to_string()),
        ],
        LimitKind::Usd => vec![(
            tr!(
                "調高到 {limit} 並繼續",
                limit = ertangle_core::format_usd_limit(raised)
            ),
            format!("usd:{raised}"),
        )],
        LimitKind::TreeUsd => vec![(tr!("開啟設定面板調高總成本上限"), "settings".to_string())],
    };
    items.extend([
        (tr!("輸入提示詞 (已在設定調高上限時)"), "prompt".to_string()),
        (tr!("交接給其他 agent"), "handoff".to_string()),
        (tr!("結束這個 session"), "kill".to_string()),
    ]);
    app.picker = Some(Picker {
        stage: PickStage::LimitReached { session },
        resume_scope: ResumeScope::Here,
        title: tr!("{label}：{value}", label = label, value = hit.describe()),
        items,
        base_items: Vec::new(),
        search_root: PathBuf::new(),
        filter: String::new(),
        filter_cursor: 0,
        cursor: 0,
        pending: None,
        loading: false,
        group_effort: false,
        variants: Default::default(),
        project_rows: Default::default(),
        load_error: None,
    });
    app.mode = Mode::Pick;
    true
}

/// Carries out the choice made in the limit menu.
fn apply_limit_choice(
    app: &mut App,
    writer: &mut HostRouter,
    session: SessionId,
    choice: &str,
) -> Result<()> {
    use ertangle_protocol::Request;

    app.picker = None;
    app.mode = Mode::Normal;
    if let Some(tokens) = choice.strip_prefix("tokens:").and_then(|n| n.parse().ok()) {
        crate::send(writer, &Request::SessionTokenLimit { session, tokens })?;
        app.status = tr!("已要求調高上限並繼續");
        return Ok(());
    }
    if let Some(budget_usd) = choice.strip_prefix("usd:").and_then(|n| n.parse().ok()) {
        crate::send(
            writer,
            &Request::SessionBudget {
                session,
                budget_usd,
            },
        )?;
        app.status = tr!("已要求調高上限並繼續");
        return Ok(());
    }
    match choice {
        "settings" => crate::settings::open_at(app, crate::settings::Item::LimitTreeUsd),
        "prompt" => app.start_prompt(),
        "handoff" => start_handoff_picker(app),
        "kill" => {
            crate::send(writer, &Request::Kill { session })?;
            app.status = tr!("已送出結束");
        }
        _ => {}
    }
    Ok(())
}

/// Open the input box in `mode` with `text` typed.
pub(crate) fn prefill(app: &mut App, mode: Mode, text: &str) {
    match (mode, text) {
        (Mode::Prompt, "!") => crate::drafts::open_line(app, '!'),
        (Mode::Command, _) => app.open_command_line(text.to_string()),
        (Mode::Prompt | Mode::Message, _) => {
            crate::drafts::open_at_end(app, mode);
            app.input.push_str(text);
            app.input_cursor = app.input.chars().count();
        }
        _ => {
            app.mode = mode;
            app.input = text.to_string();
            app.input_cursor = text.chars().count();
        }
    }
}

/// Close the picker without choosing; a draft it was opened with goes back to the input box.
pub(crate) fn dismiss_picker(app: &mut App) {
    let stage = app.picker.take().map(|p| p.stage);
    if let Some(
        PickStage::ConfirmResumePrompt {
            text, attachments, ..
        }
        | PickStage::NoSessionPrompt {
            text, attachments, ..
        },
    ) = stage
    {
        restore_prompt_draft(app, as_typed(text, &attachments));
    } else if let Some((text, attachments)) = app.pending_prompt_draft.take() {
        restore_prompt_draft(app, as_typed(text, &attachments));
    } else {
        app.mode = Mode::Normal;
    }
}

/// The prompt before its `@path` references were turned into `attachments`.
fn as_typed(text: String, attachments: &[Attachment]) -> String {
    let typed = attachments.iter().find_map(|a| a.raw_prompt.clone());
    typed.unwrap_or(text)
}

/// Restore a cancelled prompt draft back into the input box.
fn restore_prompt_draft(app: &mut App, text: String) {
    app.input = text;
    app.input_cursor = app.input.chars().count();
    app.mode = Mode::Prompt;
    app.status = tr!("已保留草稿並取消");
}

/// Resume an ended session and deliver the pending prompt (and any attachments).
fn send_resume_with_prompt(
    app: &mut App,
    writer: &mut HostRouter,
    session: SessionId,
    text: String,
    attachments: Vec<Attachment>,
) -> Result<()> {
    app.select_or_pend(&session);
    if attachments.is_empty() {
        crate::send(
            writer,
            &ertangle_protocol::Request::Resume {
                session,
                prompt: Some(text),
            },
        )?;
        app.status = tr!("已接續並送出 prompt");
    } else {
        let n = attachments.len();
        crate::send(
            writer,
            &ertangle_protocol::Request::Resume {
                session: session.clone(),
                prompt: None,
            },
        )?;
        crate::send(
            writer,
            &ertangle_protocol::Request::Prompt {
                session,
                text,
                attachments,
                queue: false,
            },
        )?;
        app.status = tr!("已接續並送出 prompt (含 {n} 個附件)", n = n);
    }
    Ok(())
}

/// Offer to create a new session or resume an ended one when submitting a prompt with no session (T96).
pub(crate) fn start_no_session_prompt(app: &mut App, text: String, attachments: Vec<Attachment>) {
    let can_resume = !rebuild_resume_items(app, ResumeScope::All).is_empty();
    let mut items = vec![(tr!("建立新 session 並送出"), "create".to_string())];
    if can_resume {
        items.push((tr!("接續先前的 session 並送出"), "resume".to_string()));
    }
    items.push((tr!("保留草稿並取消"), "cancel".to_string()));

    app.picker = Some(Picker {
        stage: PickStage::NoSessionPrompt {
            text,
            attachments,
            can_resume,
        },
        resume_scope: ResumeScope::Here,
        title: tr!("目前沒有作用中的 session，要如何處理這則 prompt？"),
        items,
        base_items: Vec::new(),
        search_root: PathBuf::new(),
        filter: String::new(),
        filter_cursor: 0,
        cursor: 0,
        pending: None,
        loading: false,
        group_effort: false,
        variants: Default::default(),
        project_rows: Default::default(),
        load_error: None,
    });
    app.mode = Mode::Pick;
}

/// Sentinel picker value for the "All Projects" row of `PickStage::Project`.
pub(crate) const ALL_PROJECTS_VALUE: &str = "__all_projects__";
/// Prefix for aggregated logical project values in multi-host `PickStage::Project`.
pub(crate) const LOGICAL_PROJECT_PREFIX: &str = "__logical__:";

/// `:project` / `:project open` / `p`: list "All Projects" plus every known project root
/// (single-host) or aggregated logical project (multi-host), then switch to the chosen one.
pub(crate) fn start_project_picker(app: &mut App) {
    let global_dir = crate::paths::config_dir();
    let cfg = ertangle_daemon::config::Config::load(&global_dir, &app.active_project);

    let multi_host = app.has_multiple_hosts();
    if multi_host {
        start_multi_host_project_picker(app, &cfg);
        return;
    }

    // Single-host mode: preserve exact existing behavior.
    let mut rows: Vec<(crate::app::ProjectKey, usize, usize)> = app
        .all_project_entries()
        .into_iter()
        .map(|(key, _, live, total)| (key, live, total))
        .filter(|(key, _, _)| !key.root.trim().is_empty())
        .collect();
    let mut extra: Vec<(String, &str)> = cfg
        .tui
        .projects
        .iter()
        .map(|r| ("local".to_string(), r.as_str()))
        .collect();
    extra.extend(
        app.state
            .archived_sessions
            .values()
            .map(|s| (app.active_host.clone(), s.project_root())),
    );
    for (host_name, r) in extra {
        let trimmed = r.trim();
        if !trimmed.is_empty()
            && !app.is_project_hidden_on(&host_name, trimmed)
            && !rows
                .iter()
                .any(|(k, _, _)| k.host == host_name && k.root == trimmed)
        {
            rows.push((
                crate::app::ProjectKey {
                    host: host_name,
                    root: trimmed.to_string(),
                },
                0,
                0,
            ));
        }
    }

    rows.sort_by_key(|&(_, live, _)| live == 0);
    let (all_live, all_total) = rows
        .iter()
        .fold((0usize, 0usize), |(l, t), &(_, live, total)| {
            (l.saturating_add(live), t.saturating_add(total))
        });

    let all_roots_refs: Vec<&str> = rows.iter().map(|(k, _, _)| k.root.as_str()).collect();
    let mut project_rows = std::collections::HashMap::with_capacity(rows.len().saturating_add(1));
    project_rows.insert(
        ALL_PROJECTS_VALUE.to_string(),
        ProjectRow {
            name: tr!("全部專案"),
            path: String::new(),
            host: None,
            live: all_live,
            total: all_total,
            active: !app.scope_here,
        },
    );
    for (key, live, total) in &rows {
        let val = key.root.clone();
        let active = app.scope_here && key.root == app.home_project;
        project_rows.insert(
            val,
            ProjectRow {
                name: crate::app::project_name(&key.root, &all_roots_refs),
                path: key.root.clone(),
                host: None,
                live: *live,
                total: *total,
                active,
            },
        );
    }
    let items: Vec<(String, String)> = std::iter::once(ALL_PROJECTS_VALUE.to_string())
        .chain(rows.iter().map(|(k, _, _)| k.root.clone()))
        .filter_map(|value| {
            let row = project_rows.get(&value)?;
            Some((project_row_label(row), value))
        })
        .collect();
    let cursor = if app.scope_here {
        items
            .iter()
            .position(|(_, path)| path == &app.home_project)
            .unwrap_or(0)
    } else {
        0
    };

    let base_items = items.clone();
    app.picker = Some(Picker {
        stage: PickStage::Project,
        resume_scope: ResumeScope::default(),
        title: tr!("選擇專案"),
        items,
        base_items,
        search_root: app.active_project.clone(),
        filter: String::new(),
        filter_cursor: 0,
        cursor,
        pending: None,
        loading: false,
        group_effort: false,
        variants: Default::default(),
        project_rows,
        load_error: None,
    });
    app.mode = Mode::Pick;
}

fn start_multi_host_project_picker(app: &mut App, cfg: &ertangle_daemon::config::Config) {
    let mut entries = app.all_logical_project_entries();
    let mut ensure_extra = |host: &str, root: &str| {
        let trimmed = root.trim();
        if trimmed.is_empty() || app.is_project_hidden_on(host, trimmed) {
            return;
        }
        let logical = app.resolve_logical_project(host, trimmed);
        if let Some(existing) = entries.iter_mut().find(|e| e.name == logical) {
            if !existing.hosts.iter().any(|h| h == host) {
                existing.hosts.push(host.to_string());
                existing.hosts.sort_by_key(|h| (h != "local", h.clone()));
            }
            if existing.local_root.is_none() && host == "local" {
                existing.local_root = Some(trimmed.to_string());
            }
        } else {
            entries.push(crate::app::LogicalProjectEntry {
                name: logical,
                hosts: vec![host.to_string()],
                live: 0,
                total: 0,
                latest_ms: 0,
                local_root: (host == "local").then(|| trimmed.to_string()),
            });
        }
    };
    for r in &cfg.tui.projects {
        ensure_extra("local", r);
    }
    for (host_name, h) in &app.hosts {
        for s in &h.state.archived_sessions {
            ensure_extra(host_name, s.1.project_root());
        }
    }

    let (all_live, all_total) = entries.iter().fold((0usize, 0usize), |(l, t), e| {
        (l.saturating_add(e.live), t.saturating_add(e.total))
    });
    let current_scope = app.effective_project_scope();
    let mut project_rows =
        std::collections::HashMap::with_capacity(entries.len().saturating_add(1));
    project_rows.insert(
        ALL_PROJECTS_VALUE.to_string(),
        ProjectRow {
            name: tr!("全部專案"),
            path: String::new(),
            host: None,
            live: all_live,
            total: all_total,
            active: current_scope.is_none(),
        },
    );
    let mut values = Vec::with_capacity(entries.len() + 1);
    values.push(ALL_PROJECTS_VALUE.to_string());
    for entry in &entries {
        let val = format!("{LOGICAL_PROJECT_PREFIX}{}", entry.name);
        let host_label = match entry.hosts.as_slice() {
            [] => None,
            [single] if single == "local" => None,
            many => Some(many.join(",")),
        };
        let display_path = entry
            .local_root
            .clone()
            .or_else(|| {
                entry
                    .hosts
                    .first()
                    .and_then(|h| app.cwd_for_logical_on_host(&entry.name, h))
            })
            .unwrap_or_default();
        let active = current_scope.as_deref() == Some(entry.name.as_str());
        project_rows.insert(
            val.clone(),
            ProjectRow {
                name: entry.name.clone(),
                path: display_path,
                host: host_label,
                live: entry.live,
                total: entry.total,
                active,
            },
        );
        values.push(val);
    }

    let items: Vec<(String, String)> = values
        .into_iter()
        .filter_map(|value| {
            let row = project_rows.get(&value)?;
            Some((project_row_label(row), value))
        })
        .collect();
    let cursor = if let Some(ref scope) = current_scope {
        let target_val = format!("{LOGICAL_PROJECT_PREFIX}{scope}");
        items
            .iter()
            .position(|(_, v)| v == &target_val)
            .unwrap_or(0)
    } else {
        0
    };

    let base_items = items.clone();
    app.picker = Some(Picker {
        stage: PickStage::Project,
        resume_scope: ResumeScope::default(),
        title: tr!("選擇專案"),
        items,
        base_items,
        search_root: app.active_project.clone(),
        filter: String::new(),
        filter_cursor: 0,
        cursor,
        pending: None,
        loading: false,
        group_effort: false,
        variants: Default::default(),
        project_rows,
        load_error: None,
    });
    app.mode = Mode::Pick;
}

/// Open the startup prompt for an unknown launch directory `root` (T147).
pub(crate) fn start_startup_project_prompt(app: &mut App, root: String, others: usize) {
    let home = home_dir();
    let warn = crate::app::is_home_or_system_dir(&root, home.as_deref());
    let short = crate::draw::tilde_path(&root, home.as_deref().and_then(Path::to_str));
    let open_label = if warn {
        tr!(
            "開啟目前資料夾作為專案：{path} ⚠ 家目錄或系統目錄",
            path = short
        )
    } else {
        tr!("開啟目前資料夾作為專案：{path}", path = short)
    };
    let pick_label = if others > 0 {
        tr!("選擇其他專案 ({n} 個)", n = others)
    } else {
        tr!("改用全部專案檢視")
    };
    let items = vec![
        (open_label, "open".to_string()),
        (pick_label, "pick".to_string()),
    ];
    // Opening a home/system directory should be a deliberate choice, so default to the safer row.
    let cursor = usize::from(warn);
    app.picker = Some(Picker {
        stage: PickStage::ConfirmStartupProject { root, warn, others },
        resume_scope: ResumeScope::default(),
        title: tr!("目前資料夾不是已知專案"),
        items,
        base_items: Vec::new(),
        search_root: PathBuf::new(),
        filter: String::new(),
        filter_cursor: 0,
        cursor,
        pending: None,
        loading: false,
        group_effort: false,
        variants: Default::default(),
        project_rows: Default::default(),
        load_error: None,
    });
    app.mode = Mode::Pick;
}

/// "Choose another project" / Esc from the startup prompt: keep the unknown directory out of
/// the project list for this run (not persisted), view All Projects, and open the project
/// picker when other projects exist.
fn decline_startup_project(app: &mut App, root: &str, others: usize, open_picker: bool) {
    app.recent_projects.retain(|r| r != root);
    if !app.hidden_projects.iter().any(|h| h == root) {
        app.hidden_projects.push(root.to_string());
    }
    app.picker = None;
    app.mode = Mode::Normal;
    switch_to_all_projects(app);
    if open_picker && others > 0 {
        start_project_picker(app);
    }
}

/// `Ctrl-D` / `Delete` in the project picker: remove the highlighted project (T147).
fn remove_project_at_cursor(app: &mut App) {
    let Some(p) = app.picker.as_ref() else { return };
    let Some(root) = p
        .visible()
        .get(p.cursor)
        .map(|(_, v)| v.clone())
        .filter(|v| {
            v != ALL_PROJECTS_VALUE && p.project_rows.get(v).is_some_and(|r| r.host.is_none())
        })
        .and_then(|v| {
            if v.starts_with(LOGICAL_PROJECT_PREFIX) {
                p.project_rows
                    .get(&v)
                    .map(|r| r.path.clone())
                    .filter(|s| !s.is_empty())
            } else {
                Some(v)
            }
        })
    else {
        app.status = tr!("此列無法移除");
        return;
    };
    let (filter, filter_cursor, cursor) = (p.filter.clone(), p.filter_cursor, p.cursor);
    match app.remove_project(&root) {
        Ok(msg) => {
            start_project_picker(app);
            if let Some(p) = app.picker.as_mut() {
                p.filter = filter;
                p.filter_cursor = filter_cursor;
                refresh_filtered_items(p);
                let n = p.visible().len();
                p.cursor = cursor.min(n.saturating_sub(1));
            }
            app.status = msg;
        }
        Err(msg) => app.status = msg,
    }
}

/// Plain-text label for a project row: active mark, name, counts, and full path.
/// Used for filtering and as an unstyled fallback; rendering uses `ProjectRow` directly.
fn project_row_label(row: &ProjectRow) -> String {
    let mark = if row.active { "✓" } else { " " };
    let counts = if row.live > 0 {
        format!("({} live / {})", row.live, row.total)
    } else {
        format!("({})", row.total)
    };
    let host_tag = row
        .host
        .as_deref()
        .map(|h| format!(" @{h}"))
        .unwrap_or_default();
    if row.path.is_empty() {
        format!("{mark} {} {counts}", row.name)
    } else {
        format!("{mark} {}{host_tag} {counts} {}", row.name, row.path)
    }
}

/// Switch the view to "All Projects" scope and reset per-project view state.
pub(crate) fn switch_to_all_projects(app: &mut App) {
    app.scope_here = false;
    app.project_scope = None;
    app.sidebar_focus = None;
    app.selected = 0;
    app.selection = None;
    app.md_cache = None;
    app.rebuild_pending = true;
    app.clamp_selection();
    app.status = tr!("已切換至全部專案");
}

/// Confirm the picker row under `picker.cursor` exactly like the keyboard would
/// (used by mouse clicks): multi-select questions toggle the row, everything else confirms.
pub(crate) fn confirm_picker_selection(app: &mut App, writer: &mut HostRouter) -> Result<()> {
    let multi = matches!(
        app.picker.as_ref().map(|p| &p.stage),
        Some(PickStage::Question {
            multi_select: true,
            ..
        })
    );
    let code = if multi {
        KeyCode::Char(' ')
    } else {
        KeyCode::Enter
    };
    handle_pick_key(app, writer, KeyEvent::new(code, KeyModifiers::NONE))
}

/// Turn the open picker into the host stage, preselecting the already pinned spawn host.
fn show_host_stage(app: &mut App) {
    let items: Vec<(String, String)> = app
        .connected_hosts()
        .into_iter()
        .map(|host| {
            let cwd = app
                .pending_cwd_on_host(host)
                .or_else(|| app.spawn_cwd_for(host))
                .map_or_else(
                    || tr!("遠端預設目錄"),
                    |path| crate::draw::last_component(&path),
                );
            (format!("{host} · {cwd}"), host.clone())
        })
        .collect();
    let cursor = items
        .iter()
        .position(|(_, host)| app.spawn_host.as_ref() == Some(host))
        .unwrap_or(0);
    if let Some(p) = app.picker.as_mut() {
        p.title = tr!("要建在哪台主機");
        p.items = items;
        p.filter.clear();
        p.filter_cursor = 0;
        p.cursor = cursor;
        p.stage = PickStage::Host;
    }
}

pub(crate) fn finish_picker(
    app: &mut App,
    writer: &mut HostRouter,
    kind: AgentKind,
    model: Option<String>,
    effort: Option<String>,
) -> Result<()> {
    app.picker = None;
    app.mode = Mode::Normal;
    if let Some(src) = app.handoff_from.take() {
        crate::send(
            writer,
            &ertangle_protocol::Request::Handoff {
                session: src,
                kind: kind.clone(),
                model: model.clone(),
                effort,
                note: None,
                role: None,
                parent: None,
                force: false,
            },
        )?;
        app.status = tr!(
            "已要求交接給 {target} (舊 session 會停止，新 agent 沿用同一個工作目錄)",
            target = format!(
                "{}{}",
                kind.id(),
                model.map(|m| format!(":{m}")).unwrap_or_default()
            )
        );
        app.spawn_variants.clear();
        return Ok(());
    }
    // The box names the target and the status line lists the keys.
    app.status.clear();
    app.spawn_target = Some((kind, model));
    app.spawn_effort = effort;
    app.mode = Mode::Spawn;
    if let Some((text, attachments)) = app.pending_prompt_draft.take() {
        app.input = text;
        app.input_cursor = app.input.chars().count();
        app.pending_spawn_attachments = attachments;
    } else {
        app.input.clear();
        app.input_cursor = 0;
        app.pending_spawn_attachments.clear();
    }
    app.spawn_worktree = false;
    let cwd = std::env::current_dir().unwrap_or_default();
    let cfg = ertangle_daemon::config::Config::load(&crate::paths::config_dir(), &cwd);
    app.spawn_role = cfg
        .defaults
        .role
        .as_deref()
        .map(Role::parse)
        .unwrap_or(Role::Coordinator);
    app.spawn_permission = None;
    app.spawn_bypass_armed = false;
    Ok(())
}

pub(crate) fn handle_pick_key(app: &mut App, writer: &mut HostRouter, key: KeyEvent) -> Result<()> {
    if matches!(
        app.picker.as_ref().map(|p| &p.stage),
        Some(PickStage::ConfirmResumePrompt { .. } | PickStage::NoSessionPrompt { .. })
    ) && key.code == KeyCode::Esc
    {
        dismiss_picker(app);
        return Ok(());
    }
    if key.code == KeyCode::Esc {
        if let Some(PickStage::ConfirmStartupProject { root, others, .. }) =
            app.picker.as_ref().map(|p| p.stage.clone())
        {
            decline_startup_project(app, &root, others, false);
            return Ok(());
        }
    }
    let Some(p) = app.picker.as_mut() else {
        app.mode = Mode::Normal;
        return Ok(());
    };
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if ctrl && (key.code == KeyCode::Char('c') || key.code == KeyCode::Char('q')) {
        app.should_quit = true;
        return Ok(());
    }
    if matches!(p.stage, PickStage::Question { .. }) {
        return handle_question_key(app, writer, key);
    }
    // Folder picker: Esc clears filter first if non-empty; once empty, Esc closes and Backspace goes to parent.
    if matches!(p.stage, PickStage::Directory { .. })
        && !p.filter.is_empty()
        && key.code == KeyCode::Esc
    {
        p.filter.clear();
        p.filter_cursor = 0;
        p.cursor = 0;
        refresh_directory_items(p);
        return Ok(());
    }
    if matches!(p.stage, PickStage::Directory { .. })
        && (key.code == KeyCode::Esc || (key.code == KeyCode::Backspace && p.filter.is_empty()))
    {
        let (current, parent) = match &p.stage {
            PickStage::Directory { current } => (
                current.clone(),
                current
                    .parent()
                    .filter(|parent| *parent != current.as_path())
                    .map(Path::to_path_buf),
            ),
            _ => (PathBuf::from("/"), None),
        };
        let code = key.code;
        app.picker = None;
        if code == KeyCode::Esc {
            app.mode = Mode::Normal;
        } else {
            start_directory_picker(app, parent.unwrap_or(current));
        }
        return Ok(());
    }
    let n = p.visible().len();
    match key.code {
        KeyCode::Esc => dismiss_picker(app),
        KeyCode::Tab | KeyCode::BackTab => {
            if matches!(p.stage, PickStage::Resume) {
                let new_scope = match p.resume_scope {
                    ResumeScope::Here => ResumeScope::All,
                    ResumeScope::All => ResumeScope::Here,
                };
                let old_cursor = p.cursor;
                let items = rebuild_resume_items(app, new_scope);
                if let Some(p) = app.picker.as_mut() {
                    p.resume_scope = new_scope;
                    p.items = items;
                    let n = p.visible().len();
                    p.cursor = if n > 0 { old_cursor.min(n - 1) } else { 0 };
                }
                return Ok(());
            }
            if key.code == KeyCode::Tab {
                if let PickStage::Directory { current } = &p.stage {
                    let current = current.clone();
                    let value = p
                        .visible()
                        .get(p.cursor)
                        .map(|(_, v)| v.clone())
                        .unwrap_or_default();
                    if value == HOME_VALUE {
                        if let Some(home) = home_dir() {
                            start_directory_picker(app, home);
                        } else {
                            app.status = tr!("找不到家目錄");
                        }
                    } else if value == PARENT_VALUE {
                        start_directory_picker(app, parent_dir(&current));
                    } else if !value.is_empty() && value != SELECT_VALUE {
                        let target = resolve_dir_target(&current, &value);
                        if target.is_dir() {
                            start_directory_picker(app, target);
                        }
                    }
                    return Ok(());
                }
            }
            if n > 0 {
                if key.code == KeyCode::Tab {
                    p.cursor = (p.cursor + 1) % n;
                } else {
                    p.cursor = (p.cursor + n - 1) % n;
                }
            }
        }
        KeyCode::Down => {
            if n > 0 {
                p.cursor = (p.cursor + 1) % n;
            }
        }
        KeyCode::Up => {
            if n > 0 {
                p.cursor = (p.cursor + n - 1) % n;
            }
        }
        KeyCode::Char('b') if ctrl => {
            if matches!(p.stage, PickStage::Project) {
                if app.active_host != "local" {
                    app.status = tr!("瀏覽資料夾僅支援本機主機");
                    return Ok(());
                }
                let target = p
                    .visible()
                    .get(p.cursor)
                    .map(|(_, v)| v.as_str())
                    .filter(|v| *v != ALL_PROJECTS_VALUE)
                    .map(expand_tilde_path)
                    .filter(|path| path.is_dir())
                    .unwrap_or_else(|| app.active_project.clone());
                start_directory_picker(app, target);
                return Ok(());
            }
        }
        // Ctrl-D always removes; Delete only when it would not edit the filter (cursor at end),
        // so plain letters (including `d`) keep filtering.
        KeyCode::Char('d') if ctrl && matches!(p.stage, PickStage::Project) => {
            remove_project_at_cursor(app);
            return Ok(());
        }
        KeyCode::Delete
            if matches!(p.stage, PickStage::Project)
                && p.filter_cursor >= p.filter.chars().count() =>
        {
            remove_project_at_cursor(app);
            return Ok(());
        }
        KeyCode::Char('t') if ctrl => {
            if matches!(p.stage, PickStage::Resume) {
                let new_scope = match p.resume_scope {
                    ResumeScope::Here => ResumeScope::All,
                    ResumeScope::All => ResumeScope::Here,
                };
                let old_cursor = p.cursor;
                let items = rebuild_resume_items(app, new_scope);
                if let Some(p) = app.picker.as_mut() {
                    p.resume_scope = new_scope;
                    p.items = items;
                    let n = p.visible().len();
                    p.cursor = if n > 0 { old_cursor.min(n - 1) } else { 0 };
                }
                return Ok(());
            }
        }
        KeyCode::Char('n') if ctrl => {
            if n > 0 {
                p.cursor = (p.cursor + 1) % n;
            }
        }
        KeyCode::Char('p') if ctrl => {
            if n > 0 {
                p.cursor = (p.cursor + n - 1) % n;
            }
        }
        // Filter input is a normal text input: cursor movement, deletion, and Ctrl-A/E/U/W/K all work.
        _ if edit_line_filter(p, &key) => {}
        KeyCode::Enter => {
            let chosen = p.visible().get(p.cursor).map(|(_, v)| v.clone());
            let custom = p.filter.trim().to_string();
            match p.stage.clone() {
                PickStage::Agent => {
                    // Also accept aliases when no item matches (e.g. agy, oc).
                    let chosen =
                        chosen.or_else(|| AgentKind::parse(&custom).map(|k| k.id().to_string()));
                    let Some(kind) = chosen.and_then(|v| AgentKind::parse(&v)) else {
                        app.status = tr!("沒有符合的 agent");
                        return Ok(());
                    };
                    p.title = tr!("{agent} 的 model", agent = kind.id());
                    p.items = model_choices(&kind);
                    p.filter.clear();
                    p.filter_cursor = 0;
                    p.cursor = 0;
                    p.load_error = None;
                    // Query available models from CLI (non-blocking).
                    let (tx, rx) = std::sync::mpsc::channel();
                    let k = kind.clone();
                    if matches!(
                        k,
                        AgentKind::OpenCode | AgentKind::Antigravity | AgentKind::Codex
                    ) {
                        std::thread::spawn(move || {
                            // Ignore if the main UI closed or dismissed the menu.
                            let _ =
                                tx.send(ertangle_adapter::models::query_raw_models_detailed(&k));
                        });
                        p.pending = Some(rx);
                        p.loading = true;
                        p.group_effort = matches!(kind, AgentKind::Antigravity);
                    }
                    p.stage = PickStage::Model(kind);
                }
                PickStage::Model(kind) => {
                    // Use matched item if any; if list is empty but input is non-empty, treat it as a custom model.
                    let model = match chosen {
                        Some(v) if !v.is_empty() => Some(v),
                        Some(_) => None,
                        None if !custom.is_empty() => Some(custom),
                        None => None,
                    };
                    if let Some(src_id) = app.handoff_from.clone() {
                        let cur_role = app
                            .state
                            .sessions
                            .get(&src_id)
                            .map(|s| s.role.clone())
                            .unwrap_or(Role::Worker);
                        let is_coord = cur_role == Role::Coordinator;
                        let running_children_count = app
                            .state
                            .sessions
                            .values()
                            .filter(|s| s.parent.as_deref() == Some(&src_id) && s.status.is_live())
                            .count();
                        let role_choices = [Role::Coordinator, Role::Worker, Role::Reviewer];
                        let mut items = Vec::new();
                        let mut default_idx = 0;
                        for (i, r) in role_choices.iter().enumerate() {
                            if *r == cur_role {
                                default_idx = i;
                            }
                            let label = if is_coord
                                && *r != Role::Coordinator
                                && running_children_count > 0
                            {
                                tr!(
                                    "{role} (警告：仍有 {count} 個執行中子 session)",
                                    role = r.id(),
                                    count = running_children_count
                                )
                            } else {
                                r.id().to_string()
                            };
                            items.push((label, r.id().to_string()));
                        }
                        p.title = tr!("交接後的角色");
                        p.items = items;
                        p.filter.clear();
                        p.filter_cursor = 0;
                        p.cursor = default_idx;
                        p.pending = None;
                        p.loading = false;
                        p.load_error = None;
                        p.group_effort = false;
                        p.stage = PickStage::HandoffRole { kind, model };
                        return Ok(());
                    }
                    app.spawn_variants = model
                        .as_deref()
                        .and_then(|m| p.variants.get(m).cloned())
                        .unwrap_or_default();
                    finish_picker(app, writer, kind, model, None)?;
                }
                PickStage::Host => {
                    let Some(host) = chosen else {
                        app.status = tr!("沒有符合的主機");
                        return Ok(());
                    };
                    app.spawn_cwd = app.pending_cwd_on_host(&host);
                    app.spawn_host = Some(host);
                    app.spawn_bypass_armed = false;
                    show_agent_stage(app);
                }
                PickStage::HandoffRole { kind, model } => {
                    let chosen_role_str = chosen.unwrap_or_else(|| {
                        if custom.is_empty() {
                            "worker".into()
                        } else {
                            custom
                        }
                    });
                    let new_role = Role::parse(&chosen_role_str);
                    app.picker = None;
                    app.mode = Mode::Normal;
                    if let Some(src) = app.handoff_from.take() {
                        let is_coord = app
                            .state
                            .sessions
                            .get(&src)
                            .is_some_and(|s| s.role == Role::Coordinator);
                        let has_running_children = app
                            .state
                            .sessions
                            .values()
                            .any(|s| s.parent.as_deref() == Some(&src) && s.status.is_live());
                        let force =
                            is_coord && new_role != Role::Coordinator && has_running_children;
                        crate::send(
                            writer,
                            &ertangle_protocol::Request::Handoff {
                                session: src,
                                kind: kind.clone(),
                                model: model.clone(),
                                effort: None,
                                note: None,
                                role: Some(new_role.clone()),
                                parent: None,
                                force,
                            },
                        )?;
                        app.status = tr!(
                            "已要求交接給 {target} (角色：{role})",
                            target = format!(
                                "{}{}",
                                kind.id(),
                                model.map(|m| format!(":{m}")).unwrap_or_default()
                            ),
                            role = new_role.id()
                        );
                        app.spawn_variants.clear();
                    }
                }
                PickStage::SwitchModel { session, .. } => {
                    let value = match chosen.filter(|v| !v.is_empty()) {
                        Some(v) => v,
                        None if !custom.is_empty() => custom,
                        None => {
                            app.status = tr!("沒有符合的 model");
                            return Ok(());
                        }
                    };
                    app.picker = None;
                    app.mode = Mode::Normal;
                    crate::send(
                        writer,
                        &ertangle_protocol::Request::SessionConfig {
                            session,
                            model: Some(value.clone()),
                            effort: None,
                        },
                    )?;
                    app.status = tr!(
                        "切換 {verb} → {value} (下一回合起生效)",
                        verb = "model",
                        value = value
                    );
                }
                PickStage::Playbook => {
                    let Some(name) = chosen.filter(|n| !n.is_empty()) else {
                        app.status = tr!("沒有符合的 playbook");
                        return Ok(());
                    };
                    app.picker = None;
                    app.open_command_line(format!("playbook {name} "));
                    app.status = tr!("輸入目標需求後按 Enter 啟動 playbook {name}", name = name);
                }
                PickStage::Resume => {
                    let Some(id) = chosen else {
                        return Ok(());
                    };
                    let found = app
                        .state
                        .sessions
                        .get(&id)
                        .or_else(|| app.state.archived_sessions.get(&id))
                        .or_else(|| {
                            app.hosts.values().find_map(|h| {
                                h.state
                                    .sessions
                                    .get(&id)
                                    .or_else(|| h.state.archived_sessions.get(&id))
                            })
                        })
                        .cloned();
                    if let Some(s) = found {
                        let label = s.display_name().to_string();
                        if !s.status.is_live() && s.native_id.is_some() {
                            if let Some((text, attachments)) = app.pending_prompt_draft.take() {
                                send_resume_with_prompt(app, writer, id, text, attachments)?;
                            } else {
                                app.select_or_pend(&id);
                                crate::send(
                                    writer,
                                    &ertangle_protocol::Request::Resume {
                                        session: id,
                                        prompt: None,
                                    },
                                )?;
                                app.status = tr!("已要求接續 {label}", label = label);
                            }
                            app.picker = None;
                            app.mode = Mode::Normal;
                        } else if !s.status.is_live() {
                            app.status = tr!(
                                "{label} 沒有可接續的對話 id (PTY、舊版 log，或 agent 沒回報就結束)",
                                label = label
                            );
                        }
                    }
                }
                PickStage::MovePrompt(moved) => {
                    // Nothing matches the filter: keep the list open.
                    if let Some(target) = chosen {
                        crate::redirect::finish(app, writer, moved, &target);
                    }
                }
                // Question picker is handled by `handle_question_key`.
                PickStage::Question { .. } => {}
                PickStage::SkillTarget {
                    base,
                    global,
                    action,
                } => {
                    let target = chosen.or_else(|| {
                        if custom.is_empty() {
                            None
                        } else {
                            Some(custom.clone())
                        }
                    });
                    app.picker = None;
                    app.mode = Mode::Normal;
                    if let Some(target) = target {
                        let detected = ertangle_daemon::skill::detect_targets(&base, global);
                        let result =
                            ertangle_daemon::skill::expand_targets(&[target], false, &detected)
                                .map_err(anyhow::Error::from)
                                .and_then(|targets| {
                                    crate::commands::skill_actions(&base, action, &targets, global)
                                });
                        match result {
                            Ok(status) => app.status = status,
                            Err(err) => {
                                app.status =
                                    tr!("skill {action} 失敗：{err}", action = action, err = err)
                            }
                        }
                    }
                }
                PickStage::ConfirmResumePrompt {
                    session,
                    status,
                    resumable: _,
                    text,
                    attachments,
                    ..
                } => {
                    let action = chosen.as_deref().unwrap_or("cancel");
                    app.picker = None;
                    if action == "confirm" {
                        app.mode = Mode::Normal;
                        if status == SessionStatus::Sleeping {
                            crate::send(
                                writer,
                                &ertangle_protocol::Request::Wake {
                                    session: session.clone(),
                                },
                            )?;
                            let n = attachments.len();
                            crate::send(
                                writer,
                                &ertangle_protocol::Request::Prompt {
                                    session,
                                    text,
                                    attachments,
                                    queue: false,
                                },
                            )?;
                            app.status = if n > 0 {
                                tr!("已喚醒並送出 prompt (含 {n} 個附件)", n = n)
                            } else {
                                tr!("已喚醒並送出 prompt")
                            };
                        } else {
                            send_resume_with_prompt(app, writer, session, text, attachments)?;
                        }
                    } else {
                        restore_prompt_draft(app, as_typed(text, &attachments));
                    }
                }
                PickStage::LimitReached { session } => {
                    // Nothing matches the filter: keep the menu open.
                    if let Some(choice) = chosen {
                        apply_limit_choice(app, writer, session, &choice)?;
                    }
                }
                PickStage::NoSessionPrompt {
                    text, attachments, ..
                } => {
                    let action = chosen.as_deref().unwrap_or("cancel");
                    app.picker = None;
                    match action {
                        "create" => {
                            app.pending_prompt_draft = Some((text, attachments));
                            start_spawn_picker(app);
                        }
                        "resume" => {
                            app.pending_prompt_draft = Some((text, attachments));
                            start_resume_picker(app);
                        }
                        _ => restore_prompt_draft(app, as_typed(text, &attachments)),
                    }
                }
                PickStage::ConfirmStartupProject { root, others, .. } => match chosen.as_deref() {
                    Some("open") => {
                        app.picker = None;
                        app.mode = Mode::Normal;
                        app.adopt_startup_project(&root);
                    }
                    Some("pick") => decline_startup_project(app, &root, others, true),
                    _ => {}
                },
                PickStage::Project => {
                    let from_list = chosen.is_some();
                    if let Some(logical) = chosen
                        .as_deref()
                        .and_then(|v| v.strip_prefix(LOGICAL_PROJECT_PREFIX))
                        .map(str::to_string)
                    {
                        app.picker = None;
                        app.mode = Mode::Normal;
                        app.switch_to_logical_project(&logical);
                    } else {
                        let chosen_path = if let Some(v) = chosen {
                            Some(v)
                        } else if !custom.is_empty() {
                            Some(expand_tilde_path(&custom).to_string_lossy().to_string())
                        } else {
                            None
                        };
                        match chosen_path {
                            Some(target) if target == ALL_PROJECTS_VALUE => {
                                app.picker = None;
                                app.mode = Mode::Normal;
                                switch_to_all_projects(app);
                            }
                            Some(_target) if !from_list && app.active_host != "local" => {
                                app.status = tr!("開啟資料夾路徑僅支援本機主機");
                            }
                            Some(target) => {
                                let target_path = expand_tilde_path(&target);
                                match app.set_active_project(&target_path) {
                                    Ok(()) => {
                                        app.picker = None;
                                        app.mode = Mode::Normal;
                                        app.sidebar_focus = None;
                                        app.clamp_selection();
                                    }
                                    // Listed roots may live on another host and not exist locally.
                                    Err(_) if from_list => {
                                        app.picker = None;
                                        app.mode = Mode::Normal;
                                        let name = crate::app::project_name(&target, &[]);
                                        app.switch_to_project_root(&target, &name);
                                    }
                                    Err(err) => app.status = err,
                                }
                            }
                            None => {
                                app.picker = None;
                                app.mode = Mode::Normal;
                            }
                        }
                    }
                }
                PickStage::Directory { current } => {
                    let value = chosen.unwrap_or_default();
                    if custom == "~" || value == HOME_VALUE {
                        match home_dir() {
                            Some(home) => start_directory_picker(app, home),
                            None => app.status = tr!("找不到家目錄"),
                        }
                    } else if custom == ".." || value == PARENT_VALUE {
                        start_directory_picker(app, parent_dir(&current));
                    } else {
                        let target =
                            if value == SELECT_VALUE || (value.is_empty() && custom.is_empty()) {
                                Some(current)
                            } else if !value.is_empty() {
                                Some(resolve_dir_target(&current, &value))
                            } else {
                                let cand = resolve_dir_target(&current, &custom);
                                if cand.is_dir() {
                                    Some(cand)
                                } else {
                                    app.status = tr!("找不到資料夾：{path}", path = custom);
                                    None
                                }
                            };
                        if let Some(target) = target {
                            app.picker = None;
                            app.mode = Mode::Normal;
                            if let Err(err) = app.set_active_project(&target) {
                                app.status = err;
                            } else {
                                app.sidebar_focus = None;
                                app.clamp_selection();
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}
