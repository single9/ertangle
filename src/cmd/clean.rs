//! `ertangle clean`: remove `<main repo root>/.ertangle/target` after confirmation.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, ErrorKind, IsTerminal, Write};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use ertangle_core::{Session, SessionStatus};
use ertangle_protocol::{Frame, Request};
use tr::tr;

pub(crate) fn cmd_clean(project: Option<PathBuf>, yes: bool) -> Result<()> {
    let remote = ertangle_core::env_var_os("ERTANGLE_REMOTE").is_some_and(|v| !v.is_empty());
    let main_root = resolve_project_root(project.as_deref())?;
    let interactive = std::io::stdin().is_terminal();
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    clean_with(
        &main_root,
        yes,
        interactive,
        remote,
        &mut input,
        &mut out,
        fetch_sessions,
    )
}

fn resolve_project_root(project: Option<&Path>) -> Result<PathBuf> {
    let dir = match project {
        Some(p) => {
            if !p.exists() {
                bail!("{}", tr!("專案路徑不存在：{path}", path = p.display()));
            }
            p.to_path_buf()
        }
        None => std::env::current_dir()?,
    };
    Ok(resolve_main_repo_root(&dir))
}

fn fetch_sessions() -> Result<Vec<Session>> {
    let frame = super::roundtrip(&Request::StateSummary)?;
    let Frame::Snapshot { state } = frame else {
        bail!("{}", tr!("未取得快照"));
    };
    Ok(state.sessions.into_values().collect())
}

/// Resolves `dir` (which may be a subdirectory or a linked worktree) to the main workspace root.
pub(crate) fn resolve_main_repo_root(dir: &Path) -> PathBuf {
    let abs_dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    if let Some(root) = git_main_repo_root(&abs_dir) {
        return root;
    }
    abs_dir
}

fn git_main_repo_root(dir: &Path) -> Option<PathBuf> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--git-common-dir"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if raw.is_empty() {
        return None;
    }
    let common = dir.join(raw);
    let common = common.canonicalize().unwrap_or(common);
    if common.file_name() == Some(OsStr::new(".git")) {
        return common.parent().map(Path::to_path_buf);
    }
    None
}

fn check_target_dir(main_root: &Path) -> Result<Option<PathBuf>> {
    let ertangle_dir = main_root.join(".ertangle");
    match fs::symlink_metadata(&ertangle_dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            bail!(
                "{}",
                tr!(
                    "拒絕清理：.ertangle 是符號連結 ({path})",
                    path = ertangle_dir.display()
                )
            );
        }
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(e).with_context(|| tr!("無法讀取 {path}", path = ertangle_dir.display()));
        }
    }

    let target = ertangle_dir.join("target");
    match fs::symlink_metadata(&target) {
        Ok(meta) if meta.file_type().is_symlink() => {
            bail!(
                "{}",
                tr!("拒絕清理：{path} 是符號連結", path = target.display())
            );
        }
        Ok(meta) if !meta.is_dir() => {
            bail!(
                "{}",
                tr!("拒絕清理：{path} 不是目錄", path = target.display())
            );
        }
        Ok(_) => Ok(Some(target)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| tr!("無法讀取 {path}", path = target.display())),
    }
}

fn paths_match(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn is_live_worktree_session(s: &Session, main_root: &Path) -> bool {
    if !s.status.is_live() || s.status == SessionStatus::Sleeping {
        return false;
    }
    if s.branch.as_deref().is_none_or(str::is_empty) {
        return false;
    }
    let Some(repo_root) = s.repo_root.as_deref() else {
        return false;
    };
    if !paths_match(Path::new(repo_root), main_root) {
        return false;
    }
    !paths_match(Path::new(&s.cwd), main_root)
}

fn session_display_name(s: &Session) -> String {
    if s.label.is_empty() || s.label == s.id {
        s.id.clone()
    } else {
        format!("{} ({})", s.label, s.id)
    }
}

fn ensure_no_live_worktree_sessions(
    main_root: &Path,
    fetch: &mut impl FnMut() -> Result<Vec<Session>>,
) -> Result<()> {
    let sessions = fetch().with_context(|| tr!("無法取得 session 清單，拒絕清理"))?;
    let blockers: Vec<String> = sessions
        .iter()
        .filter(|s| is_live_worktree_session(s, main_root))
        .map(session_display_name)
        .collect();
    if !blockers.is_empty() {
        bail!(
            "{}",
            tr!(
                "尚有 worktree session 執行中，無法清理：{sessions}",
                sessions = blockers.join(", ")
            )
        );
    }
    Ok(())
}

pub(crate) fn dir_size_no_follow(dir: &Path) -> Result<u64> {
    let mut seen_inodes = HashSet::new();
    dir_size_no_follow_inner(dir, &mut seen_inodes)
}

fn dir_size_no_follow_inner(dir: &Path, seen_inodes: &mut HashSet<(u64, u64)>) -> Result<u64> {
    let mut total: u64 = 0;
    let entries =
        fs::read_dir(dir).with_context(|| tr!("無法讀取目錄 {path}", path = dir.display()))?;
    for entry in entries {
        let entry = entry.with_context(|| tr!("無法讀取目錄項目 {path}", path = dir.display()))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .with_context(|| tr!("無法讀取 {path}", path = path.display()))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            total = total.saturating_add(dir_size_no_follow_inner(&path, seen_inodes)?);
        } else if meta.is_file() {
            #[cfg(unix)]
            if meta.nlink() > 1 && !seen_inodes.insert((meta.dev(), meta.ino())) {
                continue;
            }
            total = total.saturating_add(meta.len());
        }
    }
    Ok(total)
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;
    if bytes < KIB {
        format!("{bytes} B")
    } else if bytes < MIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else if bytes < GIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    }
}

pub(crate) fn clean_with<R: BufRead, W: Write>(
    main_root: &Path,
    yes: bool,
    interactive: bool,
    remote: bool,
    input: &mut R,
    out: &mut W,
    mut fetch: impl FnMut() -> Result<Vec<Session>>,
) -> Result<()> {
    if remote {
        bail!(
            "{}",
            tr!("clean 僅支援本機環境，無法搭配 --remote 或 ERTANGLE_REMOTE 使用")
        );
    }

    let Some(target) = check_target_dir(main_root)? else {
        writeln!(out, "{}", tr!("沒有可清理的共用 cargo target"))?;
        return Ok(());
    };

    ensure_no_live_worktree_sessions(main_root, &mut fetch)?;

    let size = dir_size_no_follow(&target)?;
    let formatted = format_bytes(size);
    writeln!(
        out,
        "{}",
        tr!(
            "共用 cargo target：{path} ({size})",
            path = target.display(),
            size = formatted
        )
    )?;

    if !yes {
        if !interactive {
            bail!("{}", tr!("非互動模式請加上 --yes 以確認刪除"));
        }
        write!(out, "{} ", tr!("確定要刪除嗎？[y/N]"))?;
        out.flush()?;
        let mut line = String::new();
        input.read_line(&mut line)?;
        let answer = line.trim().to_ascii_lowercase();
        if !matches!(answer.as_str(), "y" | "yes") {
            writeln!(out, "{}", tr!("已取消"))?;
            return Ok(());
        }
    }

    ensure_no_live_worktree_sessions(main_root, &mut fetch)?;

    let Some(target) = check_target_dir(main_root)? else {
        writeln!(out, "{}", tr!("沒有可清理的共用 cargo target"))?;
        return Ok(());
    };
    fs::remove_dir_all(&target).with_context(|| tr!("無法刪除 {path}", path = target.display()))?;
    writeln!(
        out,
        "{}",
        tr!(
            "已刪除 {path}，釋放 {size}",
            path = target.display(),
            size = formatted
        )
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ertangle_core::{AgentKind, Cost, Role};
    use std::io::Cursor;
    use std::os::unix::fs::symlink;

    fn make_session(
        id: &str,
        label: &str,
        cwd: &Path,
        repo_root: Option<&Path>,
        branch: Option<&str>,
        status: SessionStatus,
    ) -> Session {
        Session {
            title: None,
            id: id.into(),
            kind: AgentKind::OpenCode,
            label: label.into(),
            cwd: cwd.to_string_lossy().to_string(),
            branch: branch.map(String::from),
            role: Role::Worker,
            status,
            model: None,
            cost: Cost::default(),
            parent: None,
            remote_parent: None,
            created_ms: 1000,
            last_turn_ms: None,
            quota_wait: None,
            quota_streak: None,
            prompt_suggestion: None,
            branch_merged: false,
            transport: "acp".into(),
            status_note: None,
            repo_root: repo_root.map(|p| p.to_string_lossy().to_string()),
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

    fn setup_target(root: &Path) -> PathBuf {
        let target = root.join(".ertangle").join("target");
        fs::create_dir_all(target.join("debug")).unwrap();
        fs::write(target.join("debug/app.bin"), vec![0u8; 2048]).unwrap();
        fs::create_dir_all(root.join(".ertangle/wt")).unwrap();
        fs::write(root.join(".ertangle/sibling.txt"), b"keep").unwrap();
        target
    }

    #[test]
    fn answering_no_empty_and_non_terminal_without_yes_delete_nothing() {
        let root = ertangle_test_support::temp_dir("clean-no");
        let target = setup_target(&root);

        for answer in ["n\n", "\n"] {
            let mut out = Vec::new();
            clean_with(
                &root,
                false,
                true,
                false,
                &mut Cursor::new(answer.as_bytes()),
                &mut out,
                || Ok(vec![]),
            )
            .unwrap();
            assert!(target.exists(), "target must survive for {answer:?}");
        }

        let mut out = Vec::new();
        let err = clean_with(
            &root,
            false,
            false,
            false,
            &mut Cursor::new(Vec::new()),
            &mut out,
            || Ok(vec![]),
        )
        .unwrap_err();
        assert!(err.to_string().contains("--yes"), "unexpected error: {err}");
        assert!(target.exists());
    }

    #[test]
    fn yes_and_dash_yes_delete_only_target_and_keep_siblings() {
        let root = ertangle_test_support::temp_dir("clean-yes-prompt");
        let target = setup_target(&root);
        let mut out = Vec::new();
        clean_with(
            &root,
            false,
            true,
            false,
            &mut Cursor::new(b"y\n".to_vec()),
            &mut out,
            || Ok(vec![]),
        )
        .unwrap();
        assert!(!target.exists());
        assert!(root.join(".ertangle/wt").is_dir());
        assert_eq!(
            fs::read(root.join(".ertangle/sibling.txt")).unwrap(),
            b"keep"
        );

        let root2 = ertangle_test_support::temp_dir("clean-yes-flag");
        let target2 = setup_target(&root2);
        let mut out2 = Vec::new();
        clean_with(
            &root2,
            true,
            false,
            false,
            &mut Cursor::new(Vec::new()),
            &mut out2,
            || Ok(vec![]),
        )
        .unwrap();
        assert!(!target2.exists());
        assert!(root2.join(".ertangle/wt").is_dir());
        assert_eq!(
            fs::read(root2.join(".ertangle/sibling.txt")).unwrap(),
            b"keep"
        );
    }

    #[test]
    fn refused_while_live_worktree_session_exists_even_with_yes() {
        let root = ertangle_test_support::temp_dir("clean-live-wt");
        let target = setup_target(&root);
        let wt = root.join(".ertangle/wt/ses_live");
        fs::create_dir_all(&wt).unwrap();

        let live = make_session(
            "ses_live",
            "worker/foo",
            &wt,
            Some(&root),
            Some("ertangle/ses_live"),
            SessionStatus::Busy,
        );
        let err = clean_with(
            &root,
            true,
            false,
            false,
            &mut Cursor::new(Vec::new()),
            &mut Vec::new(),
            || Ok(vec![live.clone()]),
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("worker/foo") || msg.contains("ses_live"),
            "{msg}"
        );
        assert!(target.exists());

        // Fetch failure also refuses.
        let err = clean_with(
            &root,
            true,
            false,
            false,
            &mut Cursor::new(Vec::new()),
            &mut Vec::new(),
            || bail!("daemon down"),
        )
        .unwrap_err();
        assert!(target.exists(), "err: {err}");

        // Re-check after confirmation refuses if a live session appeared while waiting.
        let mut calls = 0;
        let err = clean_with(
            &root,
            false,
            true,
            false,
            &mut Cursor::new(b"yes\n".to_vec()),
            &mut Vec::new(),
            || {
                calls += 1;
                if calls == 1 {
                    Ok(vec![])
                } else {
                    Ok(vec![live.clone()])
                }
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("ses_live"));
        assert!(target.exists());

        // Re-check also runs with --yes (measuring a huge target takes a while).
        let mut calls = 0;
        let err = clean_with(
            &root,
            true,
            false,
            false,
            &mut Cursor::new(Vec::new()),
            &mut Vec::new(),
            || {
                calls += 1;
                if calls == 1 {
                    Ok(vec![])
                } else {
                    Ok(vec![live.clone()])
                }
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("ses_live"));
        assert!(target.exists());
    }

    #[test]
    fn not_refused_for_ended_sleeping_other_project_or_main_workspace() {
        let root = ertangle_test_support::temp_dir("clean-nonblocking");
        let target = setup_target(&root);
        let wt = root.join(".ertangle/wt/ses_1");
        let other = ertangle_test_support::temp_dir("clean-other-proj");

        let sessions = vec![
            make_session(
                "ses_exited",
                "exited",
                &wt,
                Some(&root),
                Some("ertangle/ses_exited"),
                SessionStatus::Exited,
            ),
            make_session(
                "ses_failed",
                "failed",
                &wt,
                Some(&root),
                Some("ertangle/ses_failed"),
                SessionStatus::Failed,
            ),
            make_session(
                "ses_sleep",
                "sleep",
                &wt,
                Some(&root),
                Some("ertangle/ses_sleep"),
                SessionStatus::Sleeping,
            ),
            make_session(
                "ses_other",
                "other",
                &other.join(".ertangle/wt/ses_other"),
                Some(&other),
                Some("ertangle/ses_other"),
                SessionStatus::Busy,
            ),
            make_session(
                "ses_main",
                "main",
                &root,
                Some(&root),
                Some("main"),
                SessionStatus::Busy,
            ),
        ];

        clean_with(
            &root,
            true,
            false,
            false,
            &mut Cursor::new(Vec::new()),
            &mut Vec::new(),
            || Ok(sessions.clone()),
        )
        .unwrap();
        assert!(!target.exists());
    }

    #[test]
    fn missing_directory_is_ok() {
        let root = ertangle_test_support::temp_dir("clean-missing");
        let mut out = Vec::new();
        clean_with(
            &root,
            false,
            false,
            false,
            &mut Cursor::new(Vec::new()),
            &mut out,
            || bail!("must not be called when target is missing"),
        )
        .unwrap();
        assert!(!String::from_utf8_lossy(&out).is_empty());
    }

    #[test]
    fn symlinked_target_and_ertangle_are_refused_and_content_survives() {
        let root = ertangle_test_support::temp_dir("clean-symlink-target");
        let outside = ertangle_test_support::temp_dir("clean-outside-1");
        fs::write(outside.join("keep.txt"), b"important").unwrap();
        fs::create_dir_all(root.join(".ertangle")).unwrap();
        symlink(&outside, root.join(".ertangle/target")).unwrap();

        let err = clean_with(
            &root,
            true,
            false,
            false,
            &mut Cursor::new(Vec::new()),
            &mut Vec::new(),
            || Ok(vec![]),
        )
        .unwrap_err();
        assert!(err.to_string().contains("符號連結"));
        assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"important");

        let root2 = ertangle_test_support::temp_dir("clean-symlink-ertangle");
        let outside2 = ertangle_test_support::temp_dir("clean-outside-2");
        fs::create_dir_all(outside2.join("target")).unwrap();
        fs::write(outside2.join("target/keep.txt"), b"important").unwrap();
        symlink(&outside2, root2.join(".ertangle")).unwrap();

        let err2 = clean_with(
            &root2,
            true,
            false,
            false,
            &mut Cursor::new(Vec::new()),
            &mut Vec::new(),
            || Ok(vec![]),
        )
        .unwrap_err();
        assert!(err2.to_string().contains("符號連結"));
        assert_eq!(
            fs::read(outside2.join("target/keep.txt")).unwrap(),
            b"important"
        );
    }

    #[test]
    fn symlink_inside_target_is_not_followed() {
        let root = ertangle_test_support::temp_dir("clean-symlink-inside");
        let target = setup_target(&root);
        let outside = ertangle_test_support::temp_dir("clean-outside-inside");
        fs::write(outside.join("secret.txt"), vec![1u8; 4096]).unwrap();
        symlink(&outside, target.join("linked_dir")).unwrap();

        let measured = dir_size_no_follow(&target).unwrap();
        assert_eq!(measured, 2048);

        clean_with(
            &root,
            true,
            false,
            false,
            &mut Cursor::new(Vec::new()),
            &mut Vec::new(),
            || Ok(vec![]),
        )
        .unwrap();
        assert!(!target.exists());
        assert_eq!(
            fs::read(outside.join("secret.txt")).unwrap(),
            vec![1u8; 4096]
        );
    }

    #[test]
    fn refused_when_remote_is_set_even_with_yes() {
        let root = ertangle_test_support::temp_dir("clean-remote");
        let target = setup_target(&root);
        let err = clean_with(
            &root,
            true,
            false,
            true,
            &mut Cursor::new(Vec::new()),
            &mut Vec::new(),
            || bail!("must not fetch remote sessions"),
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("--remote") || msg.contains("ERTANGLE_REMOTE"),
            "{msg}"
        );
        assert!(target.exists());
    }

    #[test]
    fn hard_linked_files_are_counted_once() {
        let root = ertangle_test_support::temp_dir("clean-hardlink");
        let target = root.join(".ertangle/target");
        fs::create_dir_all(target.join("a")).unwrap();
        fs::create_dir_all(target.join("b")).unwrap();
        let orig = target.join("a/artifact.rlib");
        fs::write(&orig, vec![42u8; 3000]).unwrap();
        fs::hard_link(&orig, target.join("b/artifact.rlib")).unwrap();

        assert_eq!(dir_size_no_follow(&target).unwrap(), 3000);
    }

    #[test]
    fn nonexistent_project_path_returns_error() {
        let base = ertangle_test_support::temp_dir("clean-nonexistent");
        let missing = base.join("does-not-exist");
        let err = resolve_project_root(Some(&missing)).unwrap_err();
        assert!(
            err.to_string().contains("does-not-exist"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn resolution_from_subdirectory_and_linked_worktree() {
        let repo = ertangle_test_support::temp_dir("clean-git-resolve");
        let git = |dir: &Path, args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&repo, &["init"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test"]);
        fs::create_dir_all(repo.join("sub/nested")).unwrap();
        fs::write(repo.join("sub/nested/file.txt"), b"hi").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);

        let wt = repo.join(".ertangle/wt/ses_1");
        fs::create_dir_all(wt.parent().unwrap()).unwrap();
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "ertangle/ses_1",
                wt.to_str().unwrap(),
            ],
        );

        let canonical_repo = repo.canonicalize().unwrap();
        assert_eq!(resolve_main_repo_root(&repo), canonical_repo);
        assert_eq!(
            resolve_main_repo_root(&repo.join("sub/nested")),
            canonical_repo
        );
        assert_eq!(resolve_main_repo_root(&wt), canonical_repo);
        assert_eq!(
            resolve_main_repo_root(&wt.join("sub/nested")),
            canonical_repo
        );
    }
}
