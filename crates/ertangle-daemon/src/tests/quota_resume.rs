use super::*;
use ertangle_core::{Quota, QuotaWait, QuotaWindow, QUOTA_RESUME_FLOOR_MS};

use crate::quota_resume::{MAX_QUOTA_RESUMES, QUOTA_RESUME_PROMPT};

const MIN: u64 = 60_000;

/// Waits for the fake agent's output, which arrives on its own thread.
fn wait_until(cond: impl Fn() -> bool) {
    for _ in 0..500 {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("condition not met");
}

fn quota(agent: &str, windows: &[(&str, f32, Option<u64>)]) -> Quota {
    Quota {
        agent: agent.into(),
        windows: windows
            .iter()
            .map(|(name, used, resets)| QuotaWindow {
                name: (*name).into(),
                used_percent: *used,
                resets_at_ms: *resets,
            })
            .collect(),
        reached: false,
        warning: false,
        updated_ms: 0,
    }
}

fn set_quota(shared: &Arc<Shared>, windows: &[(&str, f32, Option<u64>)]) {
    shared.emit(Event::QuotaUpdated {
        quota: quota("claude", windows),
    });
}

/// A resumable Claude session in the middle of a turn.
fn busy_session(shared: &Arc<Shared>, id: &str, parent: Option<&str>, cwd: &Path) -> MockCtl {
    let ctl = MockCtl::default();
    add_session(shared, id, id, SessionStatus::Busy, ctl.as_ctl(), cwd);
    let mut inner = lock(&shared.inner);
    let s = inner.state.sessions.get_mut(id).unwrap();
    s.kind = AgentKind::ClaudeCode;
    s.native_id = Some(format!("native-{id}"));
    s.parent = parent.map(str::to_string);
    ctl
}

fn hit_limit(shared: &Arc<Shared>, id: &str) {
    shared.ingest(&id.to_string(), AgentEvent::Limited("usage limit".into()));
}

fn session(shared: &Arc<Shared>, id: &str) -> Session {
    lock(&shared.inner).state.sessions[id].clone()
}

fn waiting(shared: &Arc<Shared>, id: &str) -> Option<QuotaWait> {
    session(shared, id).quota_wait
}

fn transcript(shared: &Arc<Shared>, id: &str) -> String {
    let inner = lock(&shared.inner);
    let lines = inner.state.transcripts.get(id);
    lines.map_or_else(String::new, |l| {
        l.iter().cloned().collect::<Vec<_>>().join("\n")
    })
}

fn pend(shared: &Arc<Shared>, id: &str, text: &str) {
    shared.emit(Event::UserPrompt {
        session: id.into(),
        text: text.into(),
        from: None,
        pending: true,
    });
}

/// A waiting session with its quota full until the returned time.
fn waiting_session(shared: &Arc<Shared>, id: &str, parent: Option<&str>) -> u64 {
    let cwd = temp_cwd();
    busy_session(shared, id, parent, &cwd);
    let reset = now_millis() + 60 * MIN;
    set_quota(shared, &[("5h", 100.0, Some(reset))]);
    hit_limit(shared, id);
    assert!(waiting(shared, id).is_some());
    reset
}

#[test]
fn a_limited_session_waits_without_a_process_and_shows_when_it_resumes() {
    let shared = test_shared();
    let dir = temp_cwd();
    busy_session(&shared, "w1", None, &dir);
    t167_task(&shared, "t1", "w1", TaskStatus::Doing);
    pend(&shared, "w1", "also fix the docs");
    set_quota(&shared, &[("5h", 100.0, Some(now_millis() + 60 * MIN))]);

    hit_limit(&shared, "w1");
    // Late reports of the stopped process.
    shared.ingest(&"w1".into(), AgentEvent::Status(SessionStatus::Failed));
    shared.ingest(&"w1".into(), AgentEvent::Exited(Some(1)));

    let s = session(&shared, "w1");
    assert_eq!(s.status, SessionStatus::Failed);
    assert_eq!(s.quota_wait.map(|w| w.attempts), Some(0));
    let note = s.status_note.unwrap_or_default();
    assert!(note.contains("自動接續"), "{note}");
    assert!(shared.control("w1").is_none());
    let inner = lock(&shared.inner);
    assert_eq!(inner.state.tasks["t1"].status, TaskStatus::Doing);
    assert_eq!(inner.state.pending_prompts["w1"].len(), 1);
}

#[test]
fn it_resumes_after_the_reset_and_sends_the_pending_prompts() {
    setup_fake_claude();
    let shared = test_shared();
    let dir = temp_cwd();
    busy_session(&shared, "w1", None, &dir);
    pend(&shared, "w1", "also fix the docs");
    let reset = now_millis() + 60 * MIN;
    set_quota(&shared, &[("5h", 100.0, Some(reset))]);
    hit_limit(&shared, "w1");

    shared.run_quota_resumes(reset - 1);
    assert!(waiting(&shared, "w1").is_some());

    shared.run_quota_resumes(reset + 1);

    assert_eq!(waiting(&shared, "w1"), None);
    wait_until(|| {
        let text = transcript(&shared, "w1");
        text.contains("resumed native-w1") && text.contains("also fix the docs")
    });
    assert!(transcript(&shared, "w1").contains("agent quota ran out"));
    assert!(QUOTA_RESUME_PROMPT.contains("agent quota ran out"));
    kill_all_sessions(&shared);
}

#[test]
fn another_full_window_keeps_it_waiting() {
    let shared = test_shared();
    let dir = temp_cwd();
    busy_session(&shared, "w1", None, &dir);
    let now = now_millis();
    set_quota(
        &shared,
        &[
            ("5h", 100.0, Some(now + 10 * MIN)),
            ("7d", 100.0, Some(now + 600 * MIN)),
        ],
    );
    hit_limit(&shared, "w1");

    shared.run_quota_resumes(now + 11 * MIN);

    assert!(waiting(&shared, "w1").is_some());
}

#[test]
fn without_a_reset_time_the_retry_backs_off() {
    let s = |attempts| {
        let mut s = restart_session("w1", SessionStatus::Failed);
        s.quota_wait = Some(QuotaWait {
            since_ms: 1000,
            attempts,
            long_until_ms: None,
            blocked_tasks: Vec::new(),
        });
        s
    };
    for (attempts, minutes) in [(0, 30), (1, 60), (2, 120), (3, 240), (9, 240)] {
        let eta = s(attempts).quota_resume_eta(None, 1000).unwrap();
        assert_eq!(eta.at_ms, 1000 + minutes * MIN, "attempts {attempts}");
        assert!(!eta.is_reset_known);
    }
    // `reached` without windows never clears by itself, so it backs off too.
    let mut stuck = quota("claude", &[]);
    stuck.reached = true;
    let eta = s(0).quota_resume_eta(Some(&stuck), 1000).unwrap();
    assert_eq!(eta.at_ms, 1000 + 30 * MIN);
    // Free quota data with reset times: only the floor.
    let free = quota("claude", &[("5h", 3.0, Some(10_000_000))]);
    let eta = s(0).quota_resume_eta(Some(&free), 1000).unwrap();
    assert_eq!(eta.at_ms, 1000 + QUOTA_RESUME_FLOOR_MS);
}

#[test]
fn it_gives_up_after_three_resumes_that_hit_the_limit_again() {
    let shared = test_shared();
    let dir = temp_cwd();
    busy_session(&shared, "w1", None, &dir);
    t167_task(&shared, "t1", "w1", TaskStatus::Doing);
    for _ in 0..MAX_QUOTA_RESUMES {
        shared.emit(Event::QuotaWaitResumed {
            session: "w1".into(),
            auto: true,
        });
    }

    hit_limit(&shared, "w1");

    assert_eq!(waiting(&shared, "w1"), None);
    let note = session(&shared, "w1").status_note.unwrap_or_default();
    assert!(note.contains(":resume"), "{note}");
    assert_eq!(
        lock(&shared.inner).state.tasks["t1"].status,
        TaskStatus::Todo
    );
}

#[test]
fn a_finished_turn_resets_the_attempts() {
    let shared = test_shared();
    let dir = temp_cwd();
    busy_session(&shared, "w1", None, &dir);
    shared.emit(Event::QuotaWaitResumed {
        session: "w1".into(),
        auto: true,
    });
    assert_eq!(session(&shared, "w1").quota_resumes, 1);

    shared.emit(Event::SessionStatus {
        session: "w1".into(),
        status: SessionStatus::Idle,
    });

    assert_eq!(session(&shared, "w1").quota_resumes, 0);
}

#[test]
fn parents_resume_first_and_one_per_agent_per_pass() {
    setup_fake_claude();
    let shared = test_shared();
    // The child is limited first: the order comes from the tree, not the clock.
    let parent_dir = temp_cwd();
    busy_session(&shared, "boss", None, &parent_dir);
    let reset = waiting_session(&shared, "child", Some("boss"));
    hit_limit(&shared, "boss");

    shared.run_quota_resumes(reset + 1);
    assert_eq!(waiting(&shared, "boss"), None);
    assert!(waiting(&shared, "child").is_some());

    shared.run_quota_resumes(reset + 1);
    assert_eq!(waiting(&shared, "child"), None);
    kill_all_sessions(&shared);
}

#[test]
fn kill_and_rm_end_the_wait_and_block_the_tasks() {
    for is_remove in [false, true] {
        let shared = test_shared();
        waiting_session(&shared, "w1", None);
        t167_task(&shared, "t1", "w1", TaskStatus::Doing);
        pend(&shared, "w1", "queued words");
        let (tx, rx) = client_channel(None);
        let request = if is_remove {
            Request::SessionRemove {
                session: "w1".into(),
                force: false,
            }
        } else {
            Request::Kill {
                session: "w1".into(),
            }
        };

        shared.handle(&tx, request);

        let reply = rx.try_iter().next();
        assert!(matches!(reply, Some(Frame::Ok { .. })), "{reply:?}");
        let inner = lock(&shared.inner);
        assert_eq!(inner.state.tasks["t1"].status, TaskStatus::Blocked);
        assert!(inner.state.pending_prompts.is_empty());
        let kept = inner.state.sessions.get("w1");
        assert_eq!(kept.is_none(), is_remove);
        assert!(kept.is_none_or(|s| s.quota_wait.is_none()));
    }
}

#[test]
fn a_manual_resume_ends_the_wait_and_resets_the_attempts() {
    setup_fake_claude();
    let shared = test_shared();
    waiting_session(&shared, "w1", None);
    let (tx, rx) = client_channel(None);

    shared.handle(
        &tx,
        Request::Resume {
            session: "w1".into(),
            prompt: None,
        },
    );

    let reply = rx.try_iter().next();
    assert!(matches!(reply, Some(Frame::Ok { .. })), "{reply:?}");
    let s = session(&shared, "w1");
    assert_eq!((s.quota_wait, s.quota_resumes), (None, 0));
    kill_all_sessions(&shared);
}

#[test]
fn a_handoff_ends_the_wait() {
    let shared = test_shared();
    waiting_session(&shared, "w1", None);
    pend(&shared, "w1", "queued words");

    shared.emit(Event::SessionHandedOff {
        from: "w1".into(),
        to: "w2".into(),
    });

    assert_eq!(waiting(&shared, "w1"), None);
    assert!(transcript(&shared, "w1").contains("queued words"));
}

#[test]
fn an_over_budget_session_does_not_wait() {
    let shared = test_shared();
    let dir = temp_cwd();
    busy_session(&shared, "w1", None, &dir);
    lock(&shared.inner)
        .state
        .sessions
        .get_mut("w1")
        .unwrap()
        .over_budget = true;
    hit_limit(&shared, "w1");
    assert_eq!(waiting(&shared, "w1"), None);
}

#[test]
fn going_over_budget_while_waiting_ends_the_wait() {
    let shared = test_shared();
    let reset = waiting_session(&shared, "w1", None);
    lock(&shared.inner)
        .state
        .sessions
        .get_mut("w1")
        .unwrap()
        .over_budget = true;

    shared.run_quota_resumes(reset + 1);

    assert_eq!(waiting(&shared, "w1"), None);
}

#[test]
fn a_prompt_to_a_waiting_session_is_queued() {
    let shared = test_shared();
    waiting_session(&shared, "w1", None);
    let (tx, rx) = client_channel(None);

    shared.handle(
        &tx,
        Request::Prompt {
            session: "w1".into(),
            text: "later".into(),
            attachments: vec![],
            queue: true,
        },
    );

    let reply = rx.try_iter().next();
    assert!(matches!(reply, Some(Frame::Ok { .. })), "{reply:?}");
    assert_eq!(lock(&shared.inner).state.queues["w1"], ["later"]);
}

#[test]
fn a_daemon_restart_keeps_the_wait_and_gives_one_to_a_full_quota() {
    isolate_global_config();
    let log = ertangle_test_support::temp_dir("ertangle-quota-wait").join("events.jsonl");
    let first = Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    for id in ["kept", "full"] {
        let mut s = restart_session(id, SessionStatus::Busy);
        s.kind = AgentKind::ClaudeCode;
        s.native_id = Some(format!("native-{id}"));
        first.emit(Event::SessionStarted { session: s });
    }
    set_quota(&first, &[("5h", 100.0, Some(now_millis() + 60 * MIN))]);
    first.emit(Event::SessionLimited {
        session: "kept".into(),
        detail: "usage limit".into(),
        wait: true,
    });
    pend(&first, "full", "still to send");
    let kept = waiting(&first, "kept");
    first.flush_log();
    drop(first);

    let shared =
        Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();

    assert_eq!(waiting(&shared, "kept"), kept);
    assert!(waiting(&shared, "full").is_some());
    assert_eq!(session(&shared, "full").status, SessionStatus::Failed);
    assert_eq!(lock(&shared.inner).state.pending_prompts["full"].len(), 1);
}

#[test]
fn old_logs_read_as_not_waiting() {
    let mut old = serde_json::to_value(Event::SessionLimited {
        session: "s1".into(),
        detail: "limit".into(),
        wait: true,
    })
    .unwrap();
    old.as_object_mut().unwrap().remove("wait");

    let event: Event = serde_json::from_value(old).expect("舊事件可讀");

    assert!(matches!(event, Event::SessionLimited { wait: false, .. }));
}

const HOUR: u64 = 60 * MIN;

fn task_status(shared: &Arc<Shared>, id: &str) -> TaskStatus {
    lock(&shared.inner).state.tasks[id].status
}

fn long_notices(shared: &Arc<Shared>) -> usize {
    boss_inbox(shared)
        .iter()
        .filter(|b| b.starts_with("TASK_BLOCKED t1 quota until "))
        .count()
}

/// `boss` with a worker `w1` doing `t1`.
fn worker_with_task(shared: &Arc<Shared>) {
    let dir = temp_cwd();
    t167_session(shared, "boss", &dir, None);
    busy_session(shared, "w1", Some("boss"), &dir);
    t167_task(shared, "t1", "w1", TaskStatus::Doing);
}

#[test]
fn a_long_wait_blocks_the_task_tells_the_parent_once_and_resume_restores_it() {
    setup_fake_claude();
    let shared = test_shared();
    worker_with_task(&shared);
    let reset = now_millis() + 72 * HOUR;
    set_quota(&shared, &[("7d", 100.0, Some(reset))]);

    hit_limit(&shared, "w1");
    shared.run_quota_resumes(now_millis());

    assert_eq!(task_status(&shared, "t1"), TaskStatus::Blocked);
    assert_eq!(long_notices(&shared), 1);
    let wait = waiting(&shared, "w1").expect("waiting");
    assert_eq!(wait.long_until_ms, Some(reset));
    let note = session(&shared, "w1").status_note.unwrap_or_default();
    assert!(note.contains('/'), "a long wait shows the date: {note}");

    shared.run_quota_resumes(reset + 1);

    assert_eq!(waiting(&shared, "w1"), None);
    assert_eq!(task_status(&shared, "t1"), TaskStatus::Doing);
    kill_all_sessions(&shared);
}

#[test]
fn a_wait_becomes_long_when_another_window_turns_out_full() {
    let shared = test_shared();
    worker_with_task(&shared);
    let now = now_millis();
    set_quota(&shared, &[("5h", 100.0, Some(now + HOUR))]);
    hit_limit(&shared, "w1");
    shared.run_quota_resumes(now);
    assert_eq!(task_status(&shared, "t1"), TaskStatus::Doing);
    assert_eq!(long_notices(&shared), 0);

    set_quota(&shared, &[("7d", 100.0, Some(now + 72 * HOUR))]);
    shared.run_quota_resumes(now + 2 * HOUR);
    shared.run_quota_resumes(now + 3 * HOUR);

    assert_eq!(task_status(&shared, "t1"), TaskStatus::Blocked);
    assert_eq!(long_notices(&shared), 1);
}
