//! T190: merge for reused workers.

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
