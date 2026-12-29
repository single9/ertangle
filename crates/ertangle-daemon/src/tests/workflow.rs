//! T190 (merge for reused workers) and T191 (one wake per task completion).

use super::*;
use ertangle_protocol::MergeStrategy;

fn merge(repo: &Path, shared: &Arc<Shared>, id: &str) {
    let s = lock(&shared.inner).state.sessions[id].clone();
    crate::git::merge_worktree_strategy(repo, &s, MergeStrategy::Rebase, false).expect("merge");
}

fn head(dir: &Path) -> String {
    git(dir, &["rev-parse", "HEAD"])
}

fn advance_main(repo: &Path, file: &str) {
    fs::write(repo.join(file), "main\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", file]);
}

#[test]
fn a_swept_worker_given_a_new_task_can_be_merged_again() {
    isolate_global_config();
    setup_fake_claude();
    let (shared, repo) = sweep_shared("t190a");
    let s = start_worker(&shared, &repo, "ses_re", SessionStatus::Exited);
    commit_in(Path::new(&s.cwd));
    merge(&repo, &shared, "ses_re");
    add_task(&shared, "task_1", "ses_re", TaskStatus::Done);
    assert_eq!(shared.sweep_workers().archived, 1);
    assert!(!Path::new(&s.cwd).exists());
    advance_main(&repo, "later.txt");

    let (_, id) = create_task(&shared, "again", Some("ses_re"), &[]);
    assert!(id.is_some());
    let resumed = lock(&shared.inner).state.sessions["ses_re"].clone();
    assert_eq!(resumed.branch, s.branch);
    assert_eq!(resumed.cwd, s.cwd);
    assert_eq!(head(Path::new(&s.cwd)), head(&repo));

    fs::write(Path::new(&s.cwd).join("second.txt"), "2\n").unwrap();
    merge(&repo, &shared, "ses_re");
    assert!(repo.join("second.txt").is_file());
    kill_all_sessions(&shared);
}

#[test]
fn restore_reuses_a_surviving_branch_and_reports_failure() {
    let repo = temp_repo("t190r");
    let s = wt_session(&repo, "ses_k");
    let dir = PathBuf::from(&s.cwd);
    let branch = s.branch.unwrap();
    commit_in(&dir);
    let tip = head(&dir);
    fs::remove_dir_all(&dir).unwrap();
    crate::git::restore_worktree(&repo, &dir, &branch).unwrap();
    assert_eq!(head(&dir), tip);
    // The branch is now checked out, so a second directory cannot take it.
    let other = repo.join(".ertangle/wt/other");
    assert!(crate::git::restore_worktree(&repo, &other, &branch).is_err());
}

/// An idle worker on `tag`'s repo, with the main workspace one commit ahead of it.
fn stale_worker(tag: &str) -> (Arc<Shared>, PathBuf, PathBuf) {
    isolate_global_config();
    let (shared, repo) = sweep_shared(tag);
    let s = wt_session(&repo, "ses_ff");
    add_session(
        &shared,
        "ses_ff",
        "worker/ff",
        SessionStatus::Idle,
        MockCtl::default().as_ctl(),
        Path::new(&s.cwd),
    );
    {
        let mut inner = lock(&shared.inner);
        let session = inner.state.sessions.get_mut("ses_ff").unwrap();
        session.branch = s.branch.clone();
        session.repo_root = s.repo_root.clone();
    }
    advance_main(&repo, "ahead.txt");
    (shared, repo, PathBuf::from(s.cwd))
}

#[test]
fn assigning_to_an_idle_worker_fast_forwards_its_clean_worktree() {
    let (shared, repo, wt) = stale_worker("t190b");
    create_task(&shared, "next", Some("ses_ff"), &[]);
    assert_eq!(head(&wt), head(&repo));
}

#[test]
fn fast_forward_is_refused_for_unmerged_commits_and_dirty_trees() {
    let (shared, _repo, wt) = stale_worker("t190c");
    commit_in(&wt);
    let tip = head(&wt);
    create_task(&shared, "next", Some("ses_ff"), &[]);
    assert_eq!(head(&wt), tip, "unmerged commit");

    let (shared, _repo, wt) = stale_worker("t190d");
    fs::write(wt.join("a.txt"), "dirty\n").unwrap();
    let base = head(&wt);
    create_task(&shared, "next", Some("ses_ff"), &[]);
    assert_eq!(head(&wt), base, "dirty tree");
}

/// An idle boss and a board task, for report delivery.
fn boss_with_task() -> (Arc<Shared>, MockCtl) {
    let shared = test_shared();
    let boss = MockCtl::default();
    add_session(
        &shared,
        "ses_boss",
        "boss",
        SessionStatus::Idle,
        boss.as_ctl(),
        &temp_cwd(),
    );
    add_task(&shared, "task_1", "ses_w", TaskStatus::Done);
    (shared, boss)
}

fn send(shared: &Arc<Shared>, to: &str, body: &str) -> String {
    shared
        .deliver_message(
            Some("ses_w".into()),
            Target::Direct(to.into()),
            MsgKind::Chat,
            body.into(),
            None,
        )
        .unwrap()
}

fn inbox_len(shared: &Arc<Shared>, sid: &str) -> usize {
    lock(&shared.inner).state.inbox_for(sid, None).len()
}

#[test]
fn only_the_first_report_of_a_task_wakes() {
    let (shared, boss) = boss_with_task();
    send(&shared, "ses_boss", "TASK_DONE task_1 abc");
    send(&shared, "ses_boss", "TASK_DONE task_1 finished, see abc");
    assert_eq!(boss.inputs().len(), 1);
    assert_eq!(inbox_len(&shared, "ses_boss"), 2, "the copy stays readable");

    // A different verb is a different report.
    set_task_status(&shared, "task_1", TaskStatus::Blocked);
    send(&shared, "ses_boss", "TASK_BLOCKED task_1 why");
    assert_eq!(boss.inputs().len(), 2);
}

#[test]
fn a_reopened_or_amended_task_wakes_again() {
    let (shared, boss) = boss_with_task();
    send(&shared, "ses_boss", "TASK_DONE task_1 abc");
    set_task_status(&shared, "task_1", TaskStatus::Doing);
    set_task_status(&shared, "task_1", TaskStatus::Done);
    send(&shared, "ses_boss", "TASK_DONE task_1 abc");
    assert_eq!(boss.inputs().len(), 2);

    let mut task = lock(&shared.inner).state.tasks["task_1"].clone();
    task.amendments.push(ertangle_core::Amendment {
        id: "A1".into(),
        text: "more".into(),
        author: None,
        acked_ms: None,
        created_ms: 0,
    });
    shared.emit(Event::TaskChanged { task });
    send(&shared, "ses_boss", "TASK_DONE task_1 amended");
    assert_eq!(boss.inputs().len(), 3);
}

#[test]
fn a_report_answering_a_follow_up_by_chat_wakes_again() {
    let (shared, boss) = boss_with_task();
    send(&shared, "ses_boss", "TASK_DONE task_1 abc");
    let ask = shared
        .deliver_message(
            Some("ses_boss".into()),
            Target::Direct("ses_w".into()),
            MsgKind::Chat,
            "please also fix the typo".into(),
            None,
        )
        .unwrap();
    shared
        .deliver_message(
            Some("ses_w".into()),
            Target::Direct("ses_boss".into()),
            MsgKind::Chat,
            "TASK_DONE task_1 def".into(),
            Some(ask),
        )
        .unwrap();
    assert_eq!(boss.inputs().len(), 2, "the follow-up report wakes");

    // A copy of the follow-up report, with nothing asked in between, stays quiet.
    send(&shared, "ses_boss", "TASK_DONE task_1 def");
    assert_eq!(boss.inputs().len(), 2);
}

#[test]
fn a_report_sent_before_the_status_change_is_not_repeated() {
    let (shared, boss) = boss_with_task();
    set_task_status(&shared, "task_1", TaskStatus::Doing);
    send(&shared, "ses_boss", "TASK_DONE task_1 manual");
    set_task_status(&shared, "task_1", TaskStatus::Done);
    send(&shared, "ses_boss", "TASK_DONE task_1 report");
    assert_eq!(boss.inputs().len(), 1);
}

#[test]
fn a_forwarded_copy_already_received_is_not_delivered_again() {
    let (shared, _boss) = boss_with_task();
    add_session(
        &shared,
        "ses_old",
        "old",
        SessionStatus::Exited,
        MockCtl::default().as_ctl(),
        &temp_cwd(),
    );
    lock(&shared.inner)
        .state
        .sessions
        .get_mut("ses_old")
        .unwrap()
        .handed_off_to = Some("ses_boss".into());

    let first = send(&shared, "ses_boss", "TASK_DONE task_1 abc");
    let again = send(&shared, "ses_old", "TASK_DONE task_1 abc");
    assert_eq!(first, again);
    assert_eq!(inbox_len(&shared, "ses_boss"), 1);
    // A different text to the old session still arrives, without waking.
    send(&shared, "ses_old", "TASK_DONE task_1 other");
    assert_eq!(inbox_len(&shared, "ses_boss"), 2);
}

#[test]
fn unread_reminder_skips_messages_already_read() {
    let (shared, boss) = boss_with_task();
    let set_status = |status| {
        lock(&shared.inner)
            .state
            .sessions
            .get_mut("ses_boss")
            .unwrap()
            .status = status;
    };
    set_status(SessionStatus::Busy);
    send(&shared, "ses_boss", "hello");
    // Reading the whole inbox does not move the cursor.
    let (tx, _rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::BusInbox {
            session: "ses_boss".into(),
            unread_only: false,
            channel: None,
        },
    );
    set_status(SessionStatus::Idle);
    shared.nudge_unread_if_idle(&"ses_boss".to_string());
    assert!(boss.inputs().is_empty(), "{:?}", boss.inputs());
}

#[test]
fn a_scan_clears_background_processes_left_on_an_ended_session() {
    let shared = test_shared();
    let ctl = MockCtl::default();
    add_session(
        &shared,
        "ses_old",
        "old",
        SessionStatus::Failed,
        ctl.as_ctl(),
        &temp_cwd(),
    );
    if let Some(s) = lock(&shared.inner).state.sessions.get_mut("ses_old") {
        s.bg_procs = vec![ertangle_core::BgProc {
            pid: 1,
            name: "gone".into(),
            cmdline: "gone".into(),
            elapsed_secs: 0,
        }];
    }
    shared.scan_all_bg_procs();
    assert!(lock(&shared.inner).state.sessions["ses_old"]
        .bg_procs
        .is_empty());
}
