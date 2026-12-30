use super::*;
use ertangle_core::{Quota, QuotaStreak, QuotaWait, QuotaWindow, ResumeKind};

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
        sent_ms: None,
        shell: false,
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
    assert_eq!(
        s.quota_streak.map(|k| (k.failures, k.retries)),
        Some((0, 0))
    );
    let note = s.status_note.unwrap_or_default();
    assert!(note.contains("resume_after_quota"), "{note}");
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
fn it_gives_up_after_three_resumes_that_hit_the_limit_again() {
    let shared = test_shared();
    let dir = temp_cwd();
    busy_session(&shared, "w1", None, &dir);
    t167_task(&shared, "t1", "w1", TaskStatus::Doing);
    for _ in 0..MAX_QUOTA_RESUMES {
        shared.emit(Event::QuotaWaitStarted {
            session: "w1".into(),
        });
        shared.emit(Event::QuotaWaitResumed {
            session: "w1".into(),
            by: ResumeKind::AfterReset,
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
fn a_finished_turn_ends_the_streak() {
    let shared = test_shared();
    let dir = temp_cwd();
    busy_session(&shared, "w1", None, &dir);
    shared.emit(Event::QuotaWaitStarted {
        session: "w1".into(),
    });
    shared.emit(Event::QuotaWaitResumed {
        session: "w1".into(),
        by: ResumeKind::Retry,
    });
    assert_eq!(
        session(&shared, "w1").quota_streak.map(|k| k.retries),
        Some(1)
    );
    shared.emit(Event::SessionStatus {
        session: "w1".into(),
        status: SessionStatus::Busy,
    });

    shared.emit(Event::SessionStatus {
        session: "w1".into(),
        status: SessionStatus::Idle,
    });

    assert_eq!(session(&shared, "w1").quota_streak, None);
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
    assert_eq!((s.quota_wait, s.quota_streak), (None, None));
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
    let inner = lock(&shared.inner);
    assert_eq!(inner.state.pending_prompts["w1"][0].text, "later");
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

fn write_config(dir: &Path, text: &str) {
    fs::create_dir_all(dir.join(".ertangle")).unwrap();
    fs::write(dir.join(".ertangle").join("config.toml"), text).unwrap();
}

fn request(shared: &Arc<Shared>, request: Request) -> Frame {
    let (tx, rx) = client_channel(None);
    shared.handle(&tx, request);
    let reply = rx.try_iter().next();
    reply.expect("a reply")
}

fn resume(shared: &Arc<Shared>, id: &str) -> Frame {
    request(
        shared,
        Request::Resume {
            session: id.into(),
            prompt: None,
        },
    )
}

fn note(shared: &Arc<Shared>, id: &str) -> String {
    session(shared, id).status_note.unwrap_or_default()
}

#[test]
fn turning_the_setting_off_ends_the_wait() {
    let shared = test_shared();
    let reset = waiting_session(&shared, "w1", None);
    let config = temp_cwd();
    fs::write(
        config.join("config.toml"),
        "[agent_spawn]\nresume_after_quota = false\n",
    )
    .unwrap();

    shared.run_quota_resumes_with(&config, reset - 1);

    assert_eq!(waiting(&shared, "w1"), None);
    let text = note(&shared, "w1");
    assert!(text.contains("resume_after_quota"), "{text}");
}

#[test]
fn the_daemon_resumes_nothing_without_a_wait_to_take() {
    setup_fake_claude();
    let shared = test_shared();
    let reset = waiting_session(&shared, "w1", None);
    assert!(matches!(
        request(
            &shared,
            Request::Kill {
                session: "w1".into()
            }
        ),
        Frame::Ok { .. }
    ));

    let resumed = {
        let _guard = lock(&shared.resume_lock);
        crate::handlers::session::resume_session_locked(
            &shared,
            "w1",
            None,
            None,
            ResumeKind::AfterReset,
        )
    };

    assert!(resumed.is_err());
    assert!(shared.control("w1").is_none());
    shared.run_quota_resumes(reset + 1);
    assert!(shared.control("w1").is_none());
}

#[test]
fn concurrent_resumes_start_one_agent() {
    setup_fake_claude();
    let shared = test_shared();
    let reset = waiting_session(&shared, "w1", None);
    let starts = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let resumed = crate::handlers::session::resume_session(&shared, "w1", None, None);
                if resumed.is_ok() {
                    starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            });
        }
        scope.spawn(|| shared.run_quota_resumes(reset + 1));
    });

    // The pass may win, leaving every caller refused.
    assert!(starts.load(std::sync::atomic::Ordering::SeqCst) <= 1);
    assert_eq!(waiting(&shared, "w1"), None);
    kill_all_sessions(&shared);
}

#[test]
fn a_failed_launch_keeps_the_wait_by_hand_and_ends_it_by_the_daemon() {
    let shared = test_shared();
    let dir = temp_cwd();
    write_config(&dir, "[agents.codex]\nbin = \"/nonexistent/codex\"\n");
    // Otherwise the program is ignored and the installed agent starts instead.
    crate::config::test_trust::add(&dir);
    busy_session(&shared, "w1", None, &dir);
    lock(&shared.inner)
        .state
        .sessions
        .get_mut("w1")
        .unwrap()
        .kind = AgentKind::Codex;
    let reset = now_millis() + 60 * MIN;
    shared.emit(Event::QuotaUpdated {
        quota: quota("codex", &[("5h", 100.0, Some(reset))]),
    });
    hit_limit(&shared, "w1");
    pend(&shared, "w1", "keep me");

    let reply = resume(&shared, "w1");
    assert!(matches!(reply, Frame::Error { .. }), "{reply:?}");
    assert!(waiting(&shared, "w1").is_some());
    assert_eq!(lock(&shared.inner).state.pending_prompts["w1"].len(), 1);

    shared.run_quota_resumes(reset + 1);

    assert_eq!(waiting(&shared, "w1"), None);
    let text = note(&shared, "w1");
    assert!(text.contains("resume_after_quota"), "{text}");
    assert!(transcript(&shared, "w1").contains("keep me"));
}

#[test]
fn three_resumes_after_a_reset_that_hit_the_limit_again_give_up() {
    let shared = test_shared();
    let dir = temp_cwd();
    // An agent that takes the prompt and never finishes its turn.
    let bin = dir.join("silent.sh");
    fs::write(&bin, "#!/bin/sh\nexec cat >/dev/null\n").unwrap();
    std::process::Command::new("chmod")
        .arg("+x")
        .arg(&bin)
        .status()
        .unwrap();
    write_config(
        &dir,
        &format!("[agents.claude]\nbin = \"{}\"\n", bin.display()),
    );
    // Otherwise the program is ignored and the installed agent starts instead.
    crate::config::test_trust::add(&dir);
    busy_session(&shared, "w1", None, &dir);
    let reset = now_millis() + 60 * MIN;
    set_quota(&shared, &[("5h", 100.0, Some(reset))]);

    for failures in 0..MAX_QUOTA_RESUMES {
        hit_limit(&shared, "w1");
        assert_eq!(
            session(&shared, "w1").quota_streak.map(|k| k.failures),
            Some(failures)
        );
        shared.run_quota_resumes(reset + 1);
        assert_eq!(waiting(&shared, "w1"), None);
        assert!(shared.control("w1").is_some());
    }
    hit_limit(&shared, "w1");

    assert_eq!(waiting(&shared, "w1"), None);
    let text = note(&shared, "w1");
    assert!(text.contains(":resume"), "{text}");
    kill_all_sessions(&shared);
}

#[test]
fn the_exit_of_the_replaced_process_leaves_the_resumed_one_alone() {
    let shared = test_shared();
    let dir = temp_cwd();
    busy_session(&shared, "w1", None, &dir);
    t167_task(&shared, "t1", "w1", TaskStatus::Doing);
    let sid = "w1".to_string();
    let run = lock(&shared.inner).sessions["w1"].run.clone();

    // Read before the resume registered its process, applied after.
    for ev in [
        AgentEvent::Exited(None),
        AgentEvent::Status(SessionStatus::Failed),
        AgentEvent::Limited("usage limit".into()),
    ] {
        shared.ingest_from(&sid, Some("old-run"), ev);
        assert!(shared.control("w1").is_some());
        assert_eq!(session(&shared, "w1").status, SessionStatus::Busy);
        assert_eq!(waiting(&shared, "w1"), None);
        assert_eq!(task_status(&shared, "t1"), TaskStatus::Doing);
    }

    shared.ingest_from(&sid, Some(&run), AgentEvent::Exited(Some(0)));
    assert!(shared.control("w1").is_none());
    assert_eq!(session(&shared, "w1").status, SessionStatus::Exited);
}

#[test]
fn retries_without_a_known_reset_stop_after_a_day() {
    let shared = test_shared();
    let dir = temp_cwd();
    busy_session(&shared, "w1", None, &dir);
    hit_limit(&shared, "w1");
    let since = waiting(&shared, "w1").expect("waiting").since_ms;
    let set_streak = |first_limit, first_retry| {
        let mut inner = lock(&shared.inner);
        let s = inner.state.sessions.get_mut("w1").unwrap();
        s.quota_streak = Some(QuotaStreak {
            since_ms: first_limit,
            failures: 1,
            retries: 1,
            retrying_since_ms: first_retry,
        });
    };

    // The time spent waiting for a known reset does not count.
    set_streak(since - 72 * HOUR, None);
    shared.run_quota_resumes(since + 1);
    assert!(waiting(&shared, "w1").is_some());

    set_streak(since - 72 * HOUR, Some(since - 24 * HOUR));
    shared.run_quota_resumes(since + 1);
    assert_eq!(waiting(&shared, "w1"), None);
    let text = note(&shared, "w1");
    assert!(text.contains("resume_after_quota"), "{text}");
}

#[test]
fn a_retry_that_came_due_while_the_host_slept_is_still_made() {
    setup_fake_claude();
    let shared = test_shared();
    let dir = temp_cwd();
    busy_session(&shared, "w1", None, &dir);
    hit_limit(&shared, "w1");
    let since = waiting(&shared, "w1").expect("waiting").since_ms;

    shared.run_quota_resumes(since + 48 * HOUR);

    assert_eq!(waiting(&shared, "w1"), None);
    assert!(shared.control("w1").is_some());
    kill_all_sessions(&shared);
}

#[test]
fn a_limit_reported_after_a_kill_does_not_start_a_wait() {
    // The kill has dropped the control handle, before and after it marked the session exited.
    for is_marked in [false, true] {
        let shared = test_shared();
        let dir = temp_cwd();
        busy_session(&shared, "w1", None, &dir);
        lock(&shared.inner).sessions.remove("w1");
        if is_marked {
            shared.emit(Event::SessionExited {
                session: "w1".into(),
                code: None,
            });
        }

        hit_limit(&shared, "w1");

        assert_eq!(waiting(&shared, "w1"), None);
        assert!(!note(&shared, "w1").contains("resume_after_quota"));
    }
}

/// An agent that reports its limit while it is being killed.
struct LimitedWhileKilled(Arc<Shared>);

impl AgentControl for LimitedWhileKilled {
    fn send_input(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn cancel(&self) -> Result<()> {
        Ok(())
    }
    fn send_now(&self) -> Result<()> {
        Ok(())
    }
    fn kill(&self) -> Result<()> {
        hit_limit(&self.0, "w1");
        Ok(())
    }
    fn wake(&self) -> Result<()> {
        Ok(())
    }
    fn resolve_permission(&self, _: &str, _: Decision) -> Result<()> {
        Ok(())
    }
    fn transport(&self) -> &'static str {
        "mock"
    }
    fn pid(&self) -> Option<u32> {
        None
    }
}

#[test]
fn a_limit_reported_during_a_kill_does_not_start_a_wait() {
    let shared = test_shared();
    let dir = temp_cwd();
    busy_session(&shared, "w1", None, &dir);
    lock(&shared.inner).sessions.get_mut("w1").unwrap().ctl =
        Arc::new(LimitedWhileKilled(shared.clone()));

    let reply = request(
        &shared,
        Request::Kill {
            session: "w1".into(),
        },
    );

    assert!(matches!(reply, Frame::Ok { .. }), "{reply:?}");
    assert_eq!(waiting(&shared, "w1"), None);
    assert_eq!(session(&shared, "w1").status, SessionStatus::Exited);
}

/// A waiting worker with a clean worktree of its own. Returns the worktree.
fn waiting_worker(shared: &Arc<Shared>) -> std::path::PathBuf {
    let repo = temp_cwd();
    init_repo(&repo);
    let wt = repo.join("wt");
    let path = wt.to_str().unwrap();
    git_in(&repo, &["worktree", "add", "-q", "-b", "ertangle/w1", path]);
    busy_session(shared, "w1", None, &wt);
    {
        let mut inner = lock(&shared.inner);
        let s = inner.state.sessions.get_mut("w1").unwrap();
        s.branch = Some("ertangle/w1".into());
        s.repo_root = Some(repo.display().to_string());
    }
    hit_limit(shared, "w1");
    assert!(waiting(shared, "w1").is_some());
    wt
}

#[test]
fn a_manual_cleanup_keeps_a_waiting_session_and_its_worktree() {
    let shared = test_shared();
    let wt = waiting_worker(&shared);
    fs::write(wt.join("unsaved.txt"), "work").unwrap();
    // An ended session in the same worktree must not take it away either.
    add_session(
        &shared,
        "w0",
        "w0",
        SessionStatus::Exited,
        MockCtl::default().as_ctl(),
        &wt,
    );
    {
        let mut inner = lock(&shared.inner);
        let from = inner.state.sessions["w1"].clone();
        let s = inner.state.sessions.get_mut("w0").unwrap();
        s.branch = from.branch;
        s.repo_root = from.repo_root;
    }

    for target in [None, Some("w1".to_string()), Some("w0".to_string())] {
        let reply = request(
            &shared,
            Request::WorktreeGc {
                session: target,
                force: true,
            },
        );
        assert!(matches!(reply, Frame::Ok { .. }), "{reply:?}");
        assert!(wt.join("unsaved.txt").exists());
    }
    fs::remove_file(wt.join("unsaved.txt")).unwrap();
    let reply = request(&shared, Request::Prune { project: None });

    assert!(matches!(reply, Frame::Ok { .. }), "{reply:?}");
    assert!(wt.exists());
    assert!(waiting(&shared, "w1").is_some());
}

#[test]
fn a_prune_keeps_a_waiting_session_without_a_branch() {
    let shared = test_shared();
    waiting_session(&shared, "w1", None);

    let report = shared.prune_sessions(None);

    assert_eq!((report.archived, report.skipped.len()), (0, 1));
    assert!(waiting(&shared, "w1").is_some());
}

#[test]
fn a_removal_ends_the_wait_before_it_touches_the_worktree() {
    let shared = test_shared();
    let wt = waiting_worker(&shared);
    // Refused: the wait goes on.
    fs::write(wt.join("unsaved.txt"), "work").unwrap();
    let remove = |force| {
        request(
            &shared,
            Request::SessionRemove {
                session: "w1".into(),
                force,
            },
        )
    };
    assert!(matches!(remove(false), Frame::Error { .. }));
    assert!(waiting(&shared, "w1").is_some());

    assert!(matches!(remove(true), Frame::Ok { .. }));
    assert!(!wt.exists());
    assert!(!lock(&shared.inner).state.sessions.contains_key("w1"));
}

#[test]
fn held_prompts_keep_the_time_they_were_sent() {
    let shared = test_shared();
    waiting_session(&shared, "w1", None);
    for (text, sent) in [("one", 1_000), ("two", 2_000)] {
        shared.emit(Event::UserPrompt {
            session: "w1".into(),
            text: text.into(),
            from: None,
            pending: true,
            sent_ms: Some(sent),
            shell: false,
        });
    }
    let times = |list: &[ertangle_core::PendingPrompt]| -> Vec<Option<u64>> {
        list.iter().map(|p| p.sent_ms).collect()
    };

    let taken = shared.take_quota_wait("w1", ResumeKind::Manual);
    shared.restore_quota_wait("w1", taken);
    let taken = shared.take_quota_wait("w1", ResumeKind::Manual);
    assert_eq!(times(taken.as_deref().unwrap()), [Some(1_000), Some(2_000)]);

    shared.deliver_resumed(crate::handlers::session::Resumed {
        sid: "w1".into(),
        label: "w1".into(),
        undelivered: taken,
    });
    let inner = lock(&shared.inner);
    let queued: Vec<Option<u64>> = inner.queues["w1"].iter().map(|p| p.sent_ms).collect();
    assert_eq!(queued, [Some(1_000), Some(2_000)]);
}

#[test]
fn a_full_queue_refuses_more_prompts() {
    let shared = test_shared();
    waiting_session(&shared, "w1", None);
    for i in 0..crate::MAX_QUEUE_LEN {
        pend(&shared, "w1", &format!("prompt {i}"));
    }

    let reply = shared.queue_for_waiting("w1", "one too many", &[]);

    assert!(matches!(reply, Some(Frame::Error { .. })), "{reply:?}");
}

#[test]
fn queued_prompts_survive_a_restart_with_their_sender() {
    isolate_global_config();
    let log = ertangle_test_support::temp_dir("ertangle-quota-queue").join("events.jsonl");
    let first = Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    let mut s = restart_session("w1", SessionStatus::Busy);
    s.kind = AgentKind::ClaudeCode;
    s.native_id = Some("native".into());
    first.emit(Event::SessionStarted { session: s });
    lock(&first.inner).sessions.insert(
        "w1".into(),
        SessionEntry {
            ctl: MockCtl::default().as_ctl(),
            run: "run".into(),
        },
    );
    lock(&first.inner)
        .queues
        .entry("w1".into())
        .or_default()
        .push_back(crate::QueuedPrompt {
            sent_ms: None,
            text: "queued before".into(),
            from: Some("boss".into()),
            attachments: vec![],
            raw_text: "queued before".into(),
        });
    set_quota(&first, &[("5h", 100.0, Some(now_millis() + 60 * MIN))]);
    hit_limit(&first, "w1");
    assert!(first
        .queue_for_waiting("w1", "sent while waiting", &[])
        .is_some());
    first.flush_log();
    drop(first);

    let shared =
        Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();

    let inner = lock(&shared.inner);
    let held: Vec<(&str, Option<&str>)> = inner.state.pending_prompts["w1"]
        .iter()
        .map(|p| (p.text.as_str(), p.from.as_deref()))
        .collect();
    assert_eq!(
        held,
        [
            ("queued before", Some("boss")),
            ("sent while waiting", None)
        ]
    );
}

#[test]
fn a_handoff_takes_over_blocked_tasks_and_files_the_queue() {
    setup_fake_claude();
    let shared = test_shared();
    worker_with_task(&shared);
    set_quota(&shared, &[("7d", 100.0, Some(now_millis() + 72 * HOUR))]);
    hit_limit(&shared, "w1");
    assert_eq!(task_status(&shared, "t1"), TaskStatus::Blocked);
    let attachment = ertangle_core::Attachment {
        name: "a.txt".into(),
        mime: "text/plain".into(),
        path: None,
        data: None,
        text: Some("x".into()),
        raw_prompt: None,
        size: 1,
    };
    assert!(shared
        .queue_for_waiting("w1", "with a file", &[attachment])
        .is_some());

    let reply = request(
        &shared,
        Request::Handoff {
            session: "w1".into(),
            kind: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            note: None,
            role: None,
            parent: None,
            force: false,
        },
    );

    assert!(matches!(reply, Frame::Ok { .. }), "{reply:?}");
    assert_eq!(waiting(&shared, "w1"), None);
    assert_eq!(task_status(&shared, "t1"), TaskStatus::Doing);
    assert!(transcript(&shared, "w1").contains("with a file"));
    assert!(!lock(&shared.inner).state.queues.contains_key("w1"));
    kill_all_sessions(&shared);
}

#[test]
fn a_usable_auto_handoff_means_no_wait() {
    let shared = test_shared();
    let dir = temp_cwd();
    write_config(&dir, "[handoff]\nauto = true\nfallback = [\"codex\"]\n");
    busy_session(&shared, "w1", None, &dir);
    // The project may not turn it on by itself.
    assert!(shared.should_wait_for_quota("w1"));
    crate::config::test_trust::add(&dir);
    assert!(!shared.should_wait_for_quota("w1"));

    // The only fallback is used up too.
    shared.emit(Event::QuotaUpdated {
        quota: quota("codex", &[("5h", 100.0, Some(now_millis() + 60 * MIN))]),
    });

    assert!(shared.should_wait_for_quota("w1"));
}

#[test]
fn the_sweeps_keep_a_waiting_session() {
    let shared = test_shared();
    waiting_session(&shared, "w1", None);
    let scratch_cwd = {
        let mut inner = lock(&shared.inner);
        let s = inner.state.sessions.get_mut("w1").unwrap();
        s.ended_ms = Some(0);
        s.parent = Some("boss".into());
        s.branch = Some("ertangle/w1".into());
        let worker = s.clone();
        assert_eq!(
            crate::sweep::worker_check(&worker, &inner.state.tasks),
            crate::sweep::WorkerCheck::Wait
        );
        let s = inner.state.sessions.get_mut("w1").unwrap();
        s.branch = None;
        s.cwd.clone()
    };

    shared.prune_ended_sessions(now_millis(), &Default::default());
    assert!(waiting(&shared, "w1").is_some(), "{scratch_cwd}");

    lock(&shared.inner)
        .state
        .sessions
        .get_mut("w1")
        .unwrap()
        .scratch = true;
    shared.sweep_scratch();
    assert!(waiting(&shared, "w1").is_some());
}
