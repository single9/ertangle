//! README demo video (test-only): a scripted timeline of demo states, rendered like the
//! screenshots. `scripts/demo-video.sh` (`make demo-video`) runs the ignored test below, turns
//! the HTML sheets into frames with headless Chrome and stitches them with ffmpeg.
//!
//! Only distinct frames are rendered; each carries how long it stays on screen, and frames are
//! stacked several to a page so one browser screenshot covers many of them.

use std::collections::VecDeque;
use std::fmt::Write as _;

use ertangle_core::{
    now_millis, AgentKind, BusMessage, Event, MsgKind, Record, Role, SessionStatus, Target,
    TaskStatus,
};
use ratatui::buffer::Buffer;

use crate::app::{App, CenterView, Mode};
use crate::screenshots::{
    base_app, cost, page_html, render, select, session, set_diff, task, MIN, OTHER_ROOT, PAGE_H,
    PAGE_W, ROOT, TITLE,
};

/// Frames per browser screenshot (the page stays under Chrome's texture limit).
const FRAMES_PER_SHEET: usize = 14;
/// Typing speed: characters per frame and how long each frame stays.
const TYPE_CHARS: usize = 3;
const TYPE_MS: u32 = 70;

/// Distinct frames and how long each one stays on screen.
#[derive(Default)]
struct Reel {
    frames: Vec<(Buffer, u32)>,
}

impl Reel {
    /// Render the app and hold the frame for `ms`; an unchanged frame extends the previous one.
    fn shot(&mut self, app: &mut App, ms: u32) {
        // The transcript cache throttles streamed updates in real time; frames come faster.
        app.md_cache = None;
        let buf = render(app);
        match self.frames.last_mut() {
            Some((last, held)) if *last == buf => *held += ms,
            _ => self.frames.push((buf, ms)),
        }
    }

    /// Type `text` into the input a few characters at a time.
    fn type_text(&mut self, app: &mut App, text: &str) {
        let chars: Vec<char> = text.chars().collect();
        for chunk in chars.chunks(TYPE_CHARS) {
            app.input.extend(chunk);
            app.input_cursor = app.input.chars().count();
            self.shot(app, TYPE_MS);
        }
    }

    fn total_ms(&self) -> u32 {
        self.frames.iter().map(|(_, ms)| ms).sum()
    }
}

fn message(app: &mut App, from: &str, to: &str, kind: MsgKind, body: &str) {
    let id = format!("msg_{}", app.state.messages.len() + 1);
    app.state.messages.push(BusMessage {
        id,
        from: from.into(),
        to: Target::Direct(to.into()),
        kind,
        body: body.into(),
        reply_to: None,
        ts: now_millis(),
        project_root: Some(ROOT.into()),
    });
    app.bus_seen = app.state.messages.len();
}

fn transcript<'a>(app: &'a mut App, id: &str) -> &'a mut VecDeque<String> {
    app.state.transcripts.entry(id.into()).or_default()
}

/// Append `text` to the last transcript line a few words at a time, as a streamed reply.
fn stream(reel: &mut Reel, app: &mut App, id: &str, text: &str) {
    transcript(app, id).push_back(String::new());
    let words: Vec<&str> = text.split(' ').collect();
    for (i, chunk) in words.chunks(3).enumerate() {
        if let Some(last) = transcript(app, id).back_mut() {
            if i > 0 {
                last.push(' ');
            }
            last.push_str(&chunk.join(" "));
        }
        reel.shot(app, 110);
    }
}

fn set_status(app: &mut App, id: &str, status: SessionStatus) {
    if let Some(s) = app.state.sessions.get_mut(id) {
        s.status = status;
    }
}

fn set_task(app: &mut App, id: &str, status: TaskStatus) {
    if let Some(t) = app.state.tasks.get_mut(id) {
        t.status = status;
        t.updated_ms = now_millis();
    }
}

fn apply(app: &mut App, event: Event) {
    let seq = app.state.seq.saturating_add(1);
    app.state.apply(&Record {
        seq,
        ts: now_millis(),
        event,
    });
}

const PROMPT: &str = "Add JWT login to acme-api: split the API and UI work between two workers";
const FOLLOWUP: &str = "Also add a token expiry check";
const COMMENT: &str = "Read the JWT secret from config instead of a hard-coded fallback";

/// The whole story, beat by beat.
fn reel() -> Reel {
    let _en = ertangle_core::i18n::agent_scope();
    let mut r = Reel::default();
    let mut app = base_app();
    // The story is told by Flow and the bus, so the right column is docked.
    app.bus_overlay = true;

    let mut docs = session("ses_docs", "docs", OTHER_ROOT, AgentKind::Codex, "gpt-5");
    docs.cost = cost(0.0153, 940, 210);
    app.state.sessions.insert(docs.id.clone(), docs);
    transcript(&mut app, "ses_docs").extend([
        "» Update the README for the new login page".to_string(),
        "Drafting the login section of README.md.".to_string(),
    ]);

    // 1. An empty project.
    r.shot(&mut app, 1500);

    // 2. Spawn the coordinator and type its prompt.
    app.mode = Mode::Spawn;
    app.spawn_target = Some((AgentKind::ClaudeCode, Some("claude-sonnet-4-5".into())));
    app.spawn_role = Role::Coordinator;
    r.shot(&mut app, 700);
    r.type_text(&mut app, PROMPT);
    r.shot(&mut app, 900);
    app.mode = Mode::Normal;
    app.input.clear();
    app.input_cursor = 0;
    let mut coord = session(
        "ses_coord",
        "coord",
        ROOT,
        AgentKind::ClaudeCode,
        "claude-sonnet-4-5",
    );
    coord.role = Role::Coordinator;
    coord.status = SessionStatus::Busy;
    coord.cost = cost(0.0124, 820, 140);
    app.state.sessions.insert(coord.id.clone(), coord);
    select(&mut app, "ses_coord");
    transcript(&mut app, "ses_coord").push_back(format!("❯ {PROMPT}"));
    r.shot(&mut app, 900);
    stream(
        &mut r,
        &mut app,
        "ses_coord",
        "Plan: worker-api builds /api/login and the JWT middleware, worker-ui builds the login form.",
    );
    r.shot(&mut app, 1200);

    // 3. Two workers appear under it, in Sessions and in Flow.
    for (id, label, task_id, title, created) in [
        (
            "ses_api",
            "worker-api",
            "task_e76b4c",
            "Implement /api/login & JWT middleware",
            2,
        ),
        (
            "ses_ui",
            "worker-ui",
            "task_21f41b",
            "Build login form & 401 error toast",
            3,
        ),
    ] {
        let mut w = session(id, label, ROOT, AgentKind::ClaudeCode, "claude-sonnet-4-5");
        w.parent = Some("ses_coord".into());
        w.branch = Some(format!("ertangle/{label}"));
        w.status = SessionStatus::Busy;
        w.created_ms = created;
        app.state.sessions.insert(w.id.clone(), w);
        let t = task(task_id, title, TaskStatus::Doing, id, &[], 0);
        app.state.tasks.insert(t.id.clone(), t);
        message(
            &mut app,
            "ses_coord",
            id,
            MsgKind::Handoff,
            &format!("[ertangle task assigned id={task_id}] {title}"),
        );
        select(&mut app, "ses_coord");
        r.shot(&mut app, 1500);
    }
    r.shot(&mut app, 1300);

    // 4. worker-api's transcript streams in; while it is busy editing, the user sends a
    //    follow-up prompt that shows dimmed with `[pending]` until the agent takes it.
    select(&mut app, "ses_api");
    transcript(&mut app, "ses_api").push_back(
        "» [coord] Implement /api/login and JWT bearer verification middleware in src/auth.rs."
            .into(),
    );
    r.shot(&mut app, 700);
    stream(
        &mut r,
        &mut app,
        "ses_api",
        "I'll implement `/api/login` and the JWT verification middleware in `src/auth.rs`.",
    );
    transcript(&mut app, "ses_api").push_back("▸ Read: src/auth.rs".into());
    r.shot(&mut app, 450);
    transcript(&mut app, "ses_api").push_back("  ✓ 42 lines".into());
    r.shot(&mut app, 300);
    transcript(&mut app, "ses_api").push_back("▸ Edit: src/auth.rs".into());
    r.shot(&mut app, 450);

    // User types and sends a follow-up while worker-api is busy.
    app.mode = Mode::Prompt;
    r.shot(&mut app, 300);
    r.type_text(&mut app, FOLLOWUP);
    r.shot(&mut app, 350);
    app.mode = Mode::Normal;
    app.input.clear();
    app.input_cursor = 0;
    apply(
        &mut app,
        Event::UserPrompt {
            session: "ses_api".into(),
            text: FOLLOWUP.into(),
            from: None,
            pending: true,
            sent_ms: None,
            shell: false,
        },
    );
    r.shot(&mut app, 1200);

    // Tool result lands above the dimmed pending prompt, then the agent takes it.
    transcript(&mut app, "ses_api").push_back("  ✓ +38 -2".into());
    r.shot(&mut app, 700);
    apply(
        &mut app,
        Event::PromptDelivered {
            session: "ses_api".into(),
            text: FOLLOWUP.into(),
            new_turn: false,
        },
    );
    r.shot(&mut app, 900);

    transcript(&mut app, "ses_api").push_back("▸ Bash: cargo test --lib auth".into());
    r.shot(&mut app, 450);
    transcript(&mut app, "ses_api").push_back("  ✓ 8 passed".into());
    r.shot(&mut app, 300);
    transcript(&mut app, "ses_api").push_back(String::new());
    transcript(&mut app, "ses_api").push_back("## Summary".into());
    stream(
        &mut r,
        &mut app,
        "ses_api",
        "- Added `issue_token` and `verify_bearer` with expiry check; all 8 unit tests pass",
    );
    if let Some(s) = app.state.sessions.get_mut("ses_api") {
        s.cost = cost(0.0845, 2810, 760);
    }
    r.shot(&mut app, 1300);

    // 5. TASK_DONE lands on the bus and the tasks move.
    for (id, from, body) in [
        (
            "task_e76b4c",
            "ses_api",
            "TASK_DONE task_e76b4c Implemented /api/login and JWT middleware, 8 tests pass",
        ),
        (
            "task_21f41b",
            "ses_ui",
            "TASK_DONE task_21f41b Added login form and 401 error toast",
        ),
    ] {
        message(&mut app, from, "ses_coord", MsgKind::Chat, body);
        set_task(&mut app, id, TaskStatus::Done);
        set_status(&mut app, from, SessionStatus::Idle);
        r.shot(&mut app, 1800);
    }
    for t in [
        task(
            "task_f18026",
            "Write E2E auth integration tests",
            TaskStatus::Doing,
            "ses_api",
            &["task_e76b4c", "task_21f41b"],
            0,
        ),
        task(
            "task_c170c3",
            "Security audit & rate limiting",
            TaskStatus::Blocked,
            "ses_coord",
            &["task_f18026"],
            0,
        ),
    ] {
        app.state.tasks.insert(t.id.clone(), t);
    }
    if let Some(s) = app.state.sessions.get_mut("ses_ui") {
        s.cost = cost(0.0208, 1120, 390);
    }
    r.shot(&mut app, 1500);

    // 6. Another project needs attention: switch to it with Space 2 and back with Space 1.
    set_status(&mut app, "ses_docs", SessionStatus::WaitingApproval);
    transcript(&mut app, "ses_docs").push_back("▸ [permission] Bash: npm run build".into());
    r.shot(&mut app, 2200);
    crate::menu::open_menu(&mut app);
    r.shot(&mut app, 1100);
    app.mode = Mode::Normal;
    crate::strip::jump(&mut app, '2');
    r.shot(&mut app, 2600);
    crate::menu::open_menu(&mut app);
    r.shot(&mut app, 700);
    app.mode = Mode::Normal;
    crate::strip::jump(&mut app, '1');
    select(&mut app, "ses_api");
    r.shot(&mut app, 1400);

    // 7. Diff view with a review comment being typed.
    app.view = CenterView::Diff;
    set_diff(&mut app);
    r.shot(&mut app, 1600);
    crate::input::start_review_comment(&mut app);
    r.shot(&mut app, 600);
    r.type_text(&mut app, COMMENT);
    r.shot(&mut app, 1600);
    app.mode = Mode::Normal;
    app.input.clear();
    app.input_cursor = 0;
    app.status = "Review comment sent to worker-api".into();

    // 8. Tasks view.
    app.view = CenterView::Tasks;
    if let Some(i) = crate::tasks::visible_task_ids(&app)
        .iter()
        .position(|id| id == "task_f18026")
    {
        app.task_cursor = i;
    }
    r.shot(&mut app, 2300);

    // 9. `:quota`.
    app.state.quotas = crate::screenshots::demo_app().state.quotas;
    app.quota_agents = vec!["claude".into(), "codex".into()];
    app.mode = Mode::Command;
    r.shot(&mut app, 400);
    r.type_text(&mut app, "quota");
    r.shot(&mut app, 400);
    app.input.clear();
    app.input_cursor = 0;
    app.mode = Mode::Quota;
    r.shot(&mut app, 2600);

    // 10. Back to the overview.
    app.mode = Mode::Normal;
    app.view = CenterView::Transcript;
    r.shot(&mut app, 1800);
    r
}

#[test]
#[ignore = "writes the README demo video frames; run through scripts/demo-video.sh"]
fn export() {
    let dir = std::env::var("ERTANGLE_DEMO_DIR").expect("ERTANGLE_DEMO_DIR");
    let dir = std::path::Path::new(&dir);
    std::fs::create_dir_all(dir).unwrap();
    let reel = reel();
    let mut list = String::new();
    for (k, sheet) in reel.frames.chunks(FRAMES_PER_SHEET).enumerate() {
        let bufs: Vec<&Buffer> = sheet.iter().map(|(b, _)| b).collect();
        std::fs::write(
            dir.join(format!("sheet_{k:03}.html")),
            page_html(&bufs, TITLE),
        )
        .unwrap();
        for (i, (_, ms)) in sheet.iter().enumerate() {
            let _ = writeln!(list, "{k:03} {i} {ms}");
        }
    }
    std::fs::write(dir.join("frames"), list).unwrap();
    std::fs::write(
        dir.join("size"),
        format!("{PAGE_W} {PAGE_H} {FRAMES_PER_SHEET}\n"),
    )
    .unwrap();
}

#[test]
fn demo_reel_tells_the_story_in_order() {
    let reel = reel();
    let total = reel.total_ms();
    assert!((40_000..=55_000).contains(&total), "{total} ms");
    let text = |b: &Buffer| b.content.iter().map(|c| c.symbol()).collect::<String>();
    let first = |needle: &str| {
        reel.frames
            .iter()
            .position(|(b, _)| text(b).contains(needle))
            .unwrap_or_else(|| panic!("no frame shows {needle}"))
    };
    let pending_frame = first("[pending · S send now]");
    let delivered_frame = reel
        .frames
        .iter()
        .enumerate()
        .skip(pending_frame + 1)
        .find(|(_, (b, _))| {
            let t = text(b);
            t.contains(FOLLOWUP) && !t.contains("[pending · S send now]")
        })
        .map(|(i, _)| i)
        .expect("pending prompt should become a normal delivered prompt");
    let beats = [
        first("coord"),
        first("worker-ui"),
        pending_frame,
        delivered_frame,
        first("issue_token"),
        first("TASK_DONE task_21f41b"),
        first("Drafting the login section"),
        first("hard-coded fallback"),
        first("Agent Quotas"),
    ];
    assert!(beats.windows(2).all(|w| w[0] < w[1]), "{beats:?}");
    for (b, _) in &reel.frames {
        let t = text(b);
        assert!(!t.contains("/home/demo") && !t.contains('專'), "{t}");
    }
}
