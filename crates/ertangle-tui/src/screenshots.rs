//! README screenshot generator (test-only).
//!
//! Builds a demo `App` (no daemon, no real paths or accounts), renders five views with
//! `TestBackend` and writes each frame as HTML inside a window frame. `scripts/screenshots.sh`
//! runs the ignored test below and turns the HTML into PNG with headless Chrome:
//!
//! ```sh
//! ERTANGLE_SCREENSHOT_DIR=/tmp/shots cargo test -p ertangle-tui --lib -- --ignored screenshots::export
//! ```

use std::collections::VecDeque;
use std::fmt::Write as _;

use ertangle_core::{
    now_millis, AgentKind, BusMessage, Cost, MsgKind, Quota, QuotaWindow, Role, Session,
    SessionStatus, Target, Task, TaskStatus,
};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, CenterView, LayoutMode, Mode};

/// Terminal size of the README shots: roomy enough for three columns and a 2x2 grid.
const SHOT_COLS: u16 = 168;
const SHOT_ROWS: u16 = 42;
/// Terminal size of the demo video, and the size of one cell in pixels.
pub(crate) const COLS: u16 = 140;
pub(crate) const ROWS: u16 = 38;
const CELL_W: u32 = 11;
const CELL_H: u32 = 22;
/// Page size of one video frame.
pub(crate) const PAGE_W: u32 = page_size(COLS, ROWS).0;
pub(crate) const PAGE_H: u32 = page_size(COLS, ROWS).1;

/// Page size in pixels around a terminal (window frame and margins).
const fn page_size(cols: u16, rows: u16) -> (u32, u32) {
    (cols as u32 * CELL_W + 68, rows as u32 * CELL_H + 96)
}

pub(crate) const ROOT: &str = "/home/demo/acme-api";
pub(crate) const OTHER_ROOT: &str = "/home/demo/web-portal";
pub(crate) const MIN: u64 = 60_000;

/// Terminal colours for `Reset` and the 16 named colours (a dark palette).
const TERM_BG: &str = "#16161e";
const TERM_FG: &str = "#c8cbd6";
const ANSI: [&str; 16] = [
    "#15161e", "#f7768e", "#9ece6a", "#e0af68", "#7aa2f7", "#bb9af7", "#7dcfff", "#a9b1d6",
    "#414868", "#ff899d", "#9fe044", "#faba4a", "#8db0ff", "#c7a9ff", "#a4daff", "#c0caf5",
];

pub(crate) fn session(id: &str, label: &str, cwd: &str, kind: AgentKind, model: &str) -> Session {
    Session {
        title: None,
        remote_parent: None,
        last_turn_ms: None,
        quota_wait: None,
        quota_streak: None,
        prompt_suggestion: None,
        branch_merged: false,
        id: id.into(),
        kind,
        label: label.into(),
        cwd: cwd.into(),
        branch: None,
        role: Role::Worker,
        status: SessionStatus::Idle,
        model: Some(model.into()),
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
        channels: Default::default(),
    }
}

pub(crate) fn cost(usd: f64, input: u64, output: u64) -> Cost {
    Cost {
        usd,
        input_tokens: input,
        output_tokens: output,
        ..Cost::default()
    }
}

pub(crate) fn task(
    id: &str,
    title: &str,
    status: TaskStatus,
    who: &str,
    deps: &[&str],
    ago: u64,
) -> Task {
    Task {
        id: id.into(),
        title: title.into(),
        detail: String::new(),
        status,
        assignee: Some(who.into()),
        created_by: Some("ses_coord".into()),
        depends_on: deps.iter().map(|d| d.to_string()).collect(),
        project_root: Some(ROOT.into()),
        contract: None,
        review_round: 0,
        review_verdict: None,
        pending_done_after_review: false,
        amendments: Vec::new(),
        spawn: None,
        updated_ms: now_millis().saturating_sub(ago),
    }
}

const TRANSCRIPT: &[&str] = &[
    "» [coord] Implement /api/login and the JWT verification middleware in src/auth.rs.",
    "I'll implement `/api/login` and the JWT verification middleware in `src/auth.rs`.",
    "",
    "▸ Read: src/auth.rs",
    "  ✓ 42 lines",
    "▸ Edit: src/auth.rs",
    "  ✓ +38 -2",
    "▸ Bash: cargo test --lib auth",
    "  ✓ 8 passed",
    "",
    "## Summary",
    "- Added `issue_token` and `verify_bearer` in `src/auth.rs`",
    "- `/api/login` returns a signed token; bad credentials get `401`",
    "- All 8 unit tests pass (`cargo test --lib auth`)",
    "",
    "» [coord] Now write the E2E auth integration tests (task_f18026).",
    "I'll cover the whole flow: login, a call with the token, then the failure cases.",
    "",
    "▸ Read: tests/common/mod.rs",
    "  ✓ 31 lines",
    "▸ Write: tests/auth_e2e.rs",
    "  ✓ +96",
    "▸ Bash: cargo test --test auth_e2e",
    "  ✓ 5 passed",
    "",
    "| Case | Expected | Result |",
    "| --- | --- | --- |",
    "| Valid login | `200` + token | pass |",
    "| Bad password | `401` | pass |",
    "| Expired token | `401` | pass |",
    "",
    "Next I'll add a test for a token signed with an old secret.",
];

/// Transcripts of the other Grid cells.
const COORD_TRANSCRIPT: &[&str] = &[
    "» Add login to the API and the web form. Split the work between two agents.",
    "I'll split this into an API task and a UI task, then add tests on top.",
    "",
    "▸ ertangle_task_create: Implement /api/login & JWT middleware",
    "  ✓ task_e76b4c",
    "▸ ertangle_task_create: Build login form & 401 error toast",
    "  ✓ task_21f41b",
    "",
    "Both tasks are done and merged:",
    "- `worker-api`: `/api/login` and JWT middleware, 8 tests pass",
    "- `worker-ui`: login form and `401` error toast",
    "",
    "`worker-api` is now writing the E2E tests. The security audit waits for them.",
];
const UI_TRANSCRIPT: &[&str] = &[
    "» [coord] Build the login form and show a toast on 401.",
    "I'll add the form first, then the error toast.",
    "",
    "▸ Write: web/src/LoginForm.tsx",
    "  ✓ +74",
    "▸ Edit: web/src/api.ts",
    "  ✓ +12 -3",
    "▸ Bash: npm test",
    "  ✓ 14 passed",
    "",
    "## Summary",
    "- `LoginForm` posts to `/api/login` and keeps the token in memory",
    "- A `401` shows \"Wrong email or password\"",
];
const REVIEW_TRANSCRIPT: &[&str] = &[
    "» [coord] Review the auth changes on ertangle/worker-api.",
    "I'll read the diff first, then check how the secret is loaded.",
    "",
    "▸ Bash: git diff main...ertangle/worker-api",
    "  ✓ +38 -2",
    "▸ Read: src/config.rs",
    "  ✓ 57 lines",
    "",
    "## Findings",
    "- `issue_token` falls back to a hard-coded `dev-secret`",
    "- Expiry is checked, and the algorithm is fixed to `HS256`",
];

const DIFF: &[&str] = &[
    "diff --git a/src/auth.rs b/src/auth.rs",
    "index b02b203..c388e63 100644",
    "--- a/src/auth.rs",
    "+++ b/src/auth.rs",
    "@@ -1,2 +1,24 @@",
    "-// TODO: implement JWT authentication",
    "-pub fn placeholder() {}",
    "+use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation};",
    "+use serde::{Deserialize, Serialize};",
    "+",
    "+#[derive(Debug, Serialize, Deserialize)]",
    "+pub struct Claims {",
    "+    pub sub: String,",
    "+    pub exp: usize,",
    "+}",
    "+",
    "+pub fn issue_token(user_id: &str) -> Result<String, AuthError> {",
    "+    let secret = std::env::var(\"JWT_SECRET\").unwrap_or_else(|_| \"dev-secret\".into());",
    "+    let claims = Claims { sub: user_id.to_owned(), exp: expiry() };",
    "+    encode(&Header::default(), &claims, &EncodingKey::from_secret(secret.as_bytes()))",
    "+        .map_err(|_| AuthError::TokenIssue)",
    "+}",
    "+",
    "+pub fn verify_bearer(header: &str) -> Result<Claims, AuthError> {",
    "+    let token = header.strip_prefix(\"Bearer \").ok_or(AuthError::Missing)?;",
    "+    let secret = std::env::var(\"JWT_SECRET\").unwrap_or_else(|_| \"dev-secret\".into());",
    "+    decode::<Claims>(token, &DecodingKey::from_secret(secret.as_bytes()), &Validation::default())",
    "+        .map(|data| data.claims)",
    "+        .map_err(|_| AuthError::InvalidToken)",
    "+}",
];

/// The demo: project `acme-api` with a coordinator and two workers, plus `web-portal` so the
/// project strip shows.
pub(crate) fn demo_app() -> App {
    let now = now_millis();
    let mut app = base_app();
    fill_demo(&mut app, now);
    app
}

/// An app with no sessions, scoped to `acme-api`, in the default layout.
pub(crate) fn base_app() -> App {
    let mut app = App::new();
    app.hidden_projects.clear();
    app.global_config_path = std::env::temp_dir()
        .join(format!("ertangle-shots-{}", std::process::id()))
        .join("config.toml");
    app.startup_project_check = None;
    app.home_project = ROOT.into();
    app.scope_here = true;
    app.status.clear();
    app.bus_baselined = true;
    app
}

fn fill_demo(app: &mut App, now: u64) {
    let mut coord = session(
        "ses_coord",
        "coord",
        ROOT,
        AgentKind::ClaudeCode,
        "claude-sonnet-4-5",
    );
    coord.role = Role::Coordinator;
    coord.status = SessionStatus::Busy;
    coord.cost = cost(0.0412, 2140, 380);
    let mut api = session(
        "ses_api",
        "worker-api",
        ROOT,
        AgentKind::ClaudeCode,
        "claude-sonnet-4-5",
    );
    api.parent = Some("ses_coord".into());
    api.status = SessionStatus::Busy;
    api.branch = Some("ertangle/worker-api".into());
    api.cost = cost(0.0845, 2810, 760);
    api.created_ms = 2;
    let mut ui = session(
        "ses_ui",
        "worker-ui",
        ROOT,
        AgentKind::ClaudeCode,
        "claude-sonnet-4-5",
    );
    ui.parent = Some("ses_coord".into());
    ui.branch = Some("ertangle/worker-ui".into());
    ui.cost = cost(0.0208, 1120, 390);
    ui.created_ms = 3;
    let mut docs = session("ses_docs", "docs", OTHER_ROOT, AgentKind::Codex, "gpt-5");
    docs.status = SessionStatus::Busy;
    docs.cost = cost(0.0153, 940, 210);
    for s in [coord, api, ui, docs] {
        app.state.sessions.insert(s.id.clone(), s);
    }
    let lines: VecDeque<String> = TRANSCRIPT.iter().map(|l| l.to_string()).collect();
    app.state.transcripts.insert("ses_api".into(), lines);

    for t in [
        task(
            "task_e76b4c",
            "Implement /api/login & JWT middleware",
            TaskStatus::Done,
            "ses_api",
            &[],
            6 * MIN,
        ),
        task(
            "task_21f41b",
            "Build login form & 401 error toast",
            TaskStatus::Done,
            "ses_ui",
            &[],
            5 * MIN,
        ),
        task(
            "task_f18026",
            "Write E2E auth integration tests",
            TaskStatus::Doing,
            "ses_api",
            &["task_e76b4c", "task_21f41b"],
            2 * MIN,
        ),
        task(
            "task_c170c3",
            "Security audit & rate limiting",
            TaskStatus::Blocked,
            "ses_coord",
            &["task_f18026"],
            MIN,
        ),
    ] {
        app.state.tasks.insert(t.id.clone(), t);
    }

    for (id, from, body, ago) in [
        (
            "msg_1",
            "ses_api",
            "TASK_DONE task_e76b4c Implemented /api/login and JWT middleware, 8 tests pass",
            4 * MIN,
        ),
        (
            "msg_2",
            "ses_ui",
            "TASK_DONE task_21f41b Added login form and 401 error toast",
            3 * MIN,
        ),
    ] {
        app.state.messages.push(BusMessage {
            id: id.into(),
            from: from.into(),
            to: Target::Direct("ses_coord".into()),
            kind: MsgKind::Chat,
            body: body.into(),
            reply_to: None,
            ts: now.saturating_sub(ago),
            project_root: Some(ROOT.into()),
        });
    }

    app.state.quotas.insert(
        "claude".into(),
        Quota {
            agent: "claude".into(),
            windows: vec![
                QuotaWindow {
                    name: "5h".into(),
                    used_percent: 42.0,
                    resets_at_ms: Some(now + 163 * MIN),
                },
                QuotaWindow {
                    name: "7d".into(),
                    used_percent: 28.0,
                    resets_at_ms: Some(now + (3 * 24 * 60 + 14 * 60) * MIN),
                },
            ],
            reached: false,
            warning: false,
            updated_ms: now,
        },
    );
    app.quota_agents = vec!["claude".into(), "codex".into()];

    set_diff(app);

    select(app, "ses_api");
    app.bus_seen = app.state.messages.len();
}

/// Fills the 2x2 grid: a reviewer as the fourth session, and output in every cell.
fn fill_grid(app: &mut App) {
    let mut review = session("ses_review", "reviewer", ROOT, AgentKind::Codex, "gpt-5");
    review.parent = Some("ses_coord".into());
    review.status = SessionStatus::Busy;
    review.created_ms = 4;
    app.state.sessions.insert(review.id.clone(), review);
    for (id, lines) in [
        ("ses_coord", COORD_TRANSCRIPT),
        ("ses_ui", UI_TRANSCRIPT),
        ("ses_review", REVIEW_TRANSCRIPT),
    ] {
        let lines = lines.iter().map(|l| l.to_string()).collect();
        app.state.transcripts.insert(id.into(), lines);
    }
    select(app, "ses_api");
}

/// The `src/auth.rs` diff of worker-api, cursor on a line worth a comment.
pub(crate) fn set_diff(app: &mut App) {
    app.diff_raw_lines = DIFF.iter().map(|l| l.to_string()).collect();
    crate::diff::rebuild_visible_diff(app);
    app.diff_cursor = 19;
}

pub(crate) fn select(app: &mut App, id: &str) {
    if let Some(i) = app.session_ids().iter().position(|s| s == id) {
        app.selected = i;
    }
}

fn hex(c: ratatui::style::Color, fallback: &str) -> String {
    use ratatui::style::Color;
    let named = |i: usize| ANSI.get(i).copied().unwrap_or(fallback).to_string();
    match c {
        Color::Reset => fallback.to_string(),
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::Indexed(i) if i < 16 => named(usize::from(i)),
        Color::Indexed(i) if i >= 232 => {
            let v = 8 + 10 * u32::from(i - 232);
            format!("#{v:02x}{v:02x}{v:02x}")
        }
        Color::Indexed(i) => {
            let i = u32::from(i - 16);
            let step = |n: u32| if n == 0 { 0 } else { 55 + 40 * n };
            format!(
                "#{:02x}{:02x}{:02x}",
                step(i / 36),
                step((i / 6) % 6),
                step(i % 6)
            )
        }
        Color::Black => named(0),
        Color::Red => named(1),
        Color::Green => named(2),
        Color::Yellow => named(3),
        Color::Blue => named(4),
        Color::Magenta => named(5),
        Color::Cyan => named(6),
        Color::Gray => named(7),
        Color::DarkGray => named(8),
        Color::LightRed => named(9),
        Color::LightGreen => named(10),
        Color::LightYellow => named(11),
        Color::LightBlue => named(12),
        Color::LightMagenta => named(13),
        Color::LightCyan => named(14),
        Color::White => named(15),
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The buffer as HTML: one fixed-size box per cell (two for wide characters), so glyphs from
/// fallback fonts cannot shift the columns.
pub(crate) fn to_html(buf: &Buffer, title: &str) -> String {
    page_html(&[buf], title)
}

/// Rows of one frame as HTML cells.
fn rows_html(buf: &Buffer) -> String {
    use ratatui::style::Modifier;
    let mut rows = String::new();
    for y in 0..buf.area.height {
        rows.push_str("<div class=r>");
        let mut x = 0;
        while x < buf.area.width {
            let cell = &buf[(x, y)];
            let sym = cell.symbol();
            let wide = sym.width() > 1;
            let (mut fg, mut bg) = (hex(cell.fg, TERM_FG), hex(cell.bg, TERM_BG));
            if cell.modifier.contains(Modifier::REVERSED) {
                std::mem::swap(&mut fg, &mut bg);
            }
            let mut style = format!("color:{fg}");
            if bg != TERM_BG {
                let _ = write!(style, ";background:{bg}");
            }
            if cell.modifier.contains(Modifier::BOLD) {
                style.push_str(";font-weight:700");
            }
            if cell.modifier.contains(Modifier::ITALIC) {
                style.push_str(";font-style:italic");
            }
            if cell.modifier.contains(Modifier::DIM) {
                style.push_str(";opacity:.6");
            }
            if cell.modifier.contains(Modifier::UNDERLINED) {
                style.push_str(";text-decoration:underline");
            }
            let class = if wide { "c w" } else { "c" };
            let text = if sym.is_empty() { " " } else { sym };
            let _ = write!(
                rows,
                "<span class=\"{class}\" style=\"{style}\">{}</span>",
                escape(text)
            );
            x += if wide { 2 } else { 1 };
        }
        rows.push_str("</div>\n");
    }
    rows
}

/// Frames of the same size stacked top to bottom, each in its own window frame, so one
/// browser screenshot captures several frames (the video script crops them apart).
pub(crate) fn page_html(frames: &[&Buffer], title: &str) -> String {
    let (page_w, page_h) = frames.first().map_or((PAGE_W, PAGE_H), |buf| {
        page_size(buf.area.width, buf.area.height)
    });
    let mut wins = String::new();
    for (k, buf) in frames.iter().enumerate() {
        let top = 16 + page_h * k as u32;
        let _ = write!(
            wins,
            "<div class=win style=\"top:{top}px\"><div class=bar><span class=dot style=\"background:#ff5f57\"></span><span class=dot style=\"background:#febc2e\"></span><span class=dot style=\"background:#28c840\"></span><div class=title>{}</div></div><div class=term>\n{}</div></div>\n",
            escape(title),
            rows_html(buf)
        );
    }
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><style>
html,body{{margin:0;background:#0d0e14;width:{pw}px;height:{ph}px;overflow:hidden}}
.win{{position:absolute;left:16px;width:{ww}px;height:{wh}px;background:{bg};border-radius:12px;box-shadow:0 0 0 1px #2a2c3a}}
.bar{{height:36px;display:flex;align-items:center;border-bottom:1px solid #2a2c3a;position:relative}}
.dot{{width:12px;height:12px;border-radius:6px;margin-left:8px}}
.dot:first-child{{margin-left:14px}}
.title{{position:absolute;left:0;right:0;text-align:center;color:#a9b1d6;font:600 14px "Hack Nerd Font Mono",monospace;pointer-events:none}}
.term{{position:absolute;left:18px;top:50px;font-family:"Hack Nerd Font Mono","DejaVu Sans Mono","Noto Sans Mono CJK TC","Noto Sans Math","Symbola",monospace;font-size:18px}}
.r{{height:{ch}px;line-height:{ch}px;white-space:pre;display:flex}}
.c{{display:inline-block;width:{cw}px;height:{ch}px;text-align:center;overflow:visible}}
.w{{width:{cw2}px}}
</style></head><body>
{wins}</body></html>
"#,
        pw = page_w,
        ph = page_h * frames.len() as u32,
        ww = page_w - 32,
        wh = page_h - 32,
        bg = TERM_BG,
        ch = CELL_H,
        cw = CELL_W,
        cw2 = CELL_W * 2,
    )
}

pub(crate) fn render(app: &mut App) -> Buffer {
    render_size(app, COLS, ROWS)
}

fn render_size(app: &mut App, cols: u16, rows: u16) -> Buffer {
    let mut term = ratatui::Terminal::new(TestBackend::new(cols, rows)).unwrap();
    // Draw twice: the first frame fills caches and mouse areas some views read back.
    term.draw(|f| crate::draw(f, app)).unwrap();
    term.draw(|f| crate::draw(f, app)).unwrap();
    term.backend().buffer().clone()
}

pub(crate) const TITLE: &str = "ertangle — acme-api";

/// The five README shots, as `(file stem, rendered frame)`.
pub(crate) fn shots() -> Vec<(&'static str, Buffer)> {
    let _en = ertangle_core::i18n::agent_scope();
    let mut out = Vec::new();

    let mut app = demo_app();
    out.push(("tui-overview", render_size(&mut app, SHOT_COLS, SHOT_ROWS)));

    let mut app = demo_app();
    fill_grid(&mut app);
    crate::project::toggle_grid(&mut app);
    out.push(("tui-grid", render_size(&mut app, SHOT_COLS, SHOT_ROWS)));

    let mut app = demo_app();
    app.view = CenterView::Diff;
    crate::input::start_review_comment(&mut app);
    app.input = "Read the JWT secret from config instead of a hard-coded fallback".into();
    app.input_cursor = app.input.chars().count();
    out.push((
        "tui-diff-review",
        render_size(&mut app, SHOT_COLS, SHOT_ROWS),
    ));

    let mut app = demo_app();
    app.view = CenterView::Tasks;
    if let Some(i) = crate::tasks::visible_task_ids(&app)
        .iter()
        .position(|id| id == "task_f18026")
    {
        app.task_cursor = i;
    }
    out.push(("tui-tasks", render_size(&mut app, SHOT_COLS, SHOT_ROWS)));

    let mut app = demo_app();
    app.mode = Mode::Quota;
    out.push(("tui-quota", render_size(&mut app, SHOT_COLS, SHOT_ROWS)));
    out
}

#[test]
#[ignore = "writes README screenshots; run through scripts/screenshots.sh"]
fn export() {
    let dir = std::env::var("ERTANGLE_SCREENSHOT_DIR").expect("ERTANGLE_SCREENSHOT_DIR");
    std::fs::create_dir_all(&dir).unwrap();
    let (page_w, page_h) = page_size(SHOT_COLS, SHOT_ROWS);
    for (name, buf) in shots() {
        let html = to_html(&buf, TITLE);
        std::fs::write(
            std::path::Path::new(&dir).join(format!("{name}.html")),
            html,
        )
        .unwrap();
    }
    std::fs::write(
        std::path::Path::new(&dir).join("size"),
        format!("{page_w},{page_h}\n"),
    )
    .unwrap();
}

#[test]
fn shots_render_the_demo_in_english_without_real_paths() {
    let shots = shots();
    assert_eq!(shots.len(), 5);
    for (name, buf) in &shots {
        let text: String = buf.content.iter().map(|c| c.symbol()).collect();
        assert!(text.contains("acme-api"), "{name}");
        assert!(!text.contains("/home/demo"), "{name}: no paths on screen");
        assert!(
            !text.contains('專') && !text.contains('輸'),
            "{name}: English UI: {text}"
        );
        let html = to_html(buf, TITLE);
        assert!(html.contains("<title>") || html.contains("ertangle — acme-api"));
    }
}
