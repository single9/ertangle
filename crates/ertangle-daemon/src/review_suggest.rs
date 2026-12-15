//! Advisory review suggestion on `TASK_DONE` when a worker's diff is large or touches
//! configured paths (T202).

use std::path::Path;

use anyhow::{Context, Result};
use ertangle_core::{Session, TaskContract};

use crate::config::Config;
use crate::git::{git_output, git_toplevel, is_generated_or_lock_file};

/// Returns an advisory `REVIEW_SUGGESTED <task_id>: ...` line if the worker's worktree diff
/// exceeds `[review.suggest] min_lines` or touches any `[review.suggest] paths` glob.
/// Logs a warning and returns `None` on git/diff errors.
pub(crate) fn suggest_review(
    repo: &Path,
    session: &Session,
    cfg: &Config,
    task_id: &str,
) -> Option<String> {
    session.branch.as_ref()?;
    let min_lines = cfg.review.suggest.min_lines();
    let paths = cfg.review.suggest.paths();
    if min_lines == 0 && paths.is_empty() {
        return None;
    }
    match evaluate_diff(repo, session, min_lines, paths) {
        Ok(Some(reasons)) => Some(format!(
            "REVIEW_SUGGESTED {task_id}: {}. Ask the user before merging.",
            reasons.join("; ")
        )),
        Ok(None) => None,
        Err(err) => {
            tracing::warn!(
                session = %session.id,
                task_id = %task_id,
                error = %err,
                "review suggestion diff check failed"
            );
            None
        }
    }
}

#[derive(Debug, Default)]
struct DiffStats {
    total_lines: usize,
    changed_files: Vec<String>,
}

impl DiffStats {
    fn merge(&mut self, other: Self) {
        self.total_lines = self.total_lines.saturating_add(other.total_lines);
        self.changed_files.extend(other.changed_files);
    }
}

fn evaluate_diff(
    repo: &Path,
    session: &Session,
    min_lines: usize,
    globs: &[String],
) -> Result<Option<Vec<String>>> {
    let cwd = Path::new(&session.cwd);
    if !cwd.is_dir() {
        anyhow::bail!("session cwd does not exist: {}", cwd.display());
    }
    if git_toplevel(cwd).is_none() {
        anyhow::bail!("session cwd is not a git repository: {}", cwd.display());
    }

    let head = git_stdout(repo, &["rev-parse", "HEAD"])?;
    let base = git_stdout(cwd, &["merge-base", head.trim(), "HEAD"])?;

    let mut stats = collect_numstat(cwd, base.trim())?;
    stats.merge(collect_untracked(cwd, min_lines > 0)?);

    let mut reasons = Vec::new();
    if min_lines > 0 && stats.total_lines >= min_lines {
        reasons.push(format!("{} lines changed", stats.total_lines));
    }
    let matched_globs = matching_globs(&stats.changed_files, globs);
    if !matched_globs.is_empty() {
        reasons.push(format!("touches {}", matched_globs.join(", ")));
    }

    Ok((!reasons.is_empty()).then_some(reasons))
}

fn collect_numstat(cwd: &Path, base: &str) -> Result<DiffStats> {
    let bytes = git_stdout_bytes(
        cwd,
        &[
            "diff",
            "--numstat",
            "-z",
            base,
            "--",
            ".",
            ":(exclude).ertangle",
        ],
    )?;
    Ok(parse_numstat_z(&bytes))
}

fn collect_untracked(cwd: &Path, count_lines: bool) -> Result<DiffStats> {
    let bytes = git_stdout_bytes(
        cwd,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            ".",
            ":(exclude).ertangle",
        ],
    )?;
    let mut stats = DiffStats::default();
    for rel in split_z(&bytes) {
        if rel == ".ertangle" || rel.starts_with(".ertangle/") {
            continue;
        }
        if count_lines && !is_generated_or_lock_file(&rel) {
            match std::fs::read(cwd.join(&rel)) {
                Ok(file_bytes) => {
                    stats.total_lines = stats
                        .total_lines
                        .saturating_add(count_text_lines(&file_bytes));
                }
                Err(err) => {
                    tracing::warn!(
                        path = %rel,
                        error = %err,
                        "failed to read untracked file for review suggestion"
                    );
                }
            }
        }
        stats.changed_files.push(rel);
    }
    Ok(stats)
}

fn matching_globs(changed_files: &[String], globs: &[String]) -> Vec<String> {
    let mut matched = Vec::new();
    for glob in globs {
        if changed_files
            .iter()
            .any(|file| TaskContract::glob_match(glob, file))
            && !matched.iter().any(|g| g == glob)
        {
            matched.push(glob.clone());
        }
    }
    matched
}

fn git_stdout(dir: &Path, args: &[&str]) -> Result<String> {
    let bytes = git_stdout_bytes(dir, args)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn git_stdout_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = git_output(dir, args).with_context(|| format!("git {} failed", args.join(" ")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!(
            "git {} exited with {}: {}",
            args.join(" "),
            out.status,
            stderr.trim()
        );
    }
    Ok(out.stdout)
}

fn split_z(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

/// Parses `git diff --numstat -z` output, handling renames (`\0old\0new\0`) and binary files (`-\t-\t`).
fn parse_numstat_z(bytes: &[u8]) -> DiffStats {
    let mut stats = DiffStats::default();
    let mut tokens = bytes.split(|&b| b == 0);
    while let Some(tok) = tokens.next() {
        if tok.is_empty() {
            continue;
        }
        let entry = String::from_utf8_lossy(tok);
        let mut parts = entry.splitn(3, '\t');
        let added = parts.next().unwrap_or("");
        let removed = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("");
        let line_delta = added
            .parse::<usize>()
            .unwrap_or(0)
            .saturating_add(removed.parse::<usize>().unwrap_or(0));

        if rest.is_empty() {
            // Rename or copy: followed by old_path\0new_path\0.
            let old_path = tokens
                .next()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .filter(|s| !s.is_empty());
            let new_path = tokens
                .next()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .filter(|s| !s.is_empty());
            let is_generated = old_path.as_deref().is_some_and(is_generated_or_lock_file)
                || new_path.as_deref().is_some_and(is_generated_or_lock_file);
            if let Some(old) = old_path {
                stats.changed_files.push(old);
            }
            if let Some(new) = new_path {
                stats.changed_files.push(new);
            }
            if !is_generated {
                stats.total_lines = stats.total_lines.saturating_add(line_delta);
            }
        } else {
            if !is_generated_or_lock_file(rest) {
                stats.total_lines = stats.total_lines.saturating_add(line_delta);
            }
            stats.changed_files.push(rest.to_string());
        }
    }
    stats
}

/// Counts lines in an untracked file; returns `0` for empty or binary (NUL-containing) files.
fn count_text_lines(bytes: &[u8]) -> usize {
    if bytes.is_empty() || bytes.contains(&0) {
        return 0;
    }
    let newlines = bytes.iter().filter(|&&b| b == b'\n').count();
    newlines.saturating_add(usize::from(!bytes.ends_with(b"\n")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    fn run_git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_repo_and_worktree(name: &str) -> (PathBuf, PathBuf, Session) {
        let root = std::env::temp_dir().join(format!(
            "ertangle-rs-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let repo = root.join("repo");
        let wt = root.join("wt");
        std::fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-q"]);
        run_git(&repo, &["config", "user.email", "test@example.com"]);
        run_git(&repo, &["config", "user.name", "Test"]);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
        std::fs::write(repo.join("Cargo.lock"), "lock\n").unwrap();
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "ertangle/ses_w",
                wt.to_str().unwrap(),
            ],
        );

        let sess: Session = serde_json::from_value(serde_json::json!({
            "id": "ses_w",
            "kind": "claude",
            "label": "worker",
            "cwd": wt.to_string_lossy(),
            "repo_root": repo.to_string_lossy(),
            "branch": "ertangle/ses_w",
            "role": "worker",
            "status": "busy",
            "model": null,
            "cost": ertangle_core::Cost::default(),
            "parent": "ses_c",
            "created_ms": 0,
            "transport": ""
        }))
        .unwrap();
        (root, wt, sess)
    }

    fn cfg_with(min_lines: Option<usize>, paths: Option<Vec<&str>>) -> Config {
        let mut cfg = Config::default();
        cfg.review.suggest.min_lines = min_lines;
        cfg.review.suggest.paths = paths.map(|p| p.into_iter().map(String::from).collect());
        cfg
    }

    #[test]
    fn suggest_review_covers_unset_lines_paths_both_neither_and_lockfiles() {
        let (root, wt, mut sess) = init_repo_and_worktree("matrix");

        // Write 10 lines in src/other.rs (committed), 500 lines in Cargo.lock (excluded from line count),
        // and 5 untracked lines in .ertangle/scratch.txt (excluded completely).
        let ten_lines = "let x = 1;\n".repeat(10);
        std::fs::write(wt.join("src/other.rs"), &ten_lines).unwrap();
        std::fs::write(wt.join("Cargo.lock"), "pkg\n".repeat(500)).unwrap();
        std::fs::create_dir_all(wt.join(".ertangle")).unwrap();
        std::fs::write(wt.join(".ertangle/scratch.txt"), "s\n".repeat(100)).unwrap();
        run_git(&wt, &["add", "src/other.rs", "Cargo.lock"]);
        run_git(&wt, &["commit", "-q", "-m", "worker changes"]);

        // 1. Unset -> None
        assert_eq!(
            suggest_review(&root.join("repo"), &sess, &cfg_with(None, None), "task_1"),
            None
        );

        // 2. Neither matched (Cargo.lock 500 lines is excluded from count, so only 10 lines counted < 20)
        assert_eq!(
            suggest_review(
                &root.join("repo"),
                &sess,
                &cfg_with(Some(20), Some(vec!["docs/**"])),
                "task_1"
            ),
            None
        );

        // 3. Lines only matched
        assert_eq!(
            suggest_review(
                &root.join("repo"),
                &sess,
                &cfg_with(Some(10), Some(vec!["docs/**"])),
                "task_1"
            ),
            Some("REVIEW_SUGGESTED task_1: 10 lines changed. Ask the user before merging.".into())
        );

        // 4. Paths only matched (including Cargo.lock matched by path!)
        assert_eq!(
            suggest_review(
                &root.join("repo"),
                &sess,
                &cfg_with(Some(500), Some(vec!["Cargo.lock"])),
                "task_1"
            ),
            Some(
                "REVIEW_SUGGESTED task_1: touches Cargo.lock. Ask the user before merging.".into()
            )
        );

        // 5. Both matched
        assert_eq!(
            suggest_review(
                &root.join("repo"),
                &sess,
                &cfg_with(Some(5), Some(vec!["src/**"])),
                "task_1"
            ),
            Some(
                "REVIEW_SUGGESTED task_1: 10 lines changed; touches src/**. Ask the user before merging."
                    .into()
            )
        );

        // 6. Session without worktree branch -> None
        sess.branch = None;
        assert_eq!(
            suggest_review(
                &root.join("repo"),
                &sess,
                &cfg_with(Some(1), Some(vec!["src/**"])),
                "task_1"
            ),
            None
        );

        // 7. Diff failure -> logs warning and returns None
        sess.branch = Some("ertangle/ses_w".into());
        sess.cwd = root.join("does-not-exist").to_string_lossy().into_owned();
        assert_eq!(
            suggest_review(
                &root.join("repo"),
                &sess,
                &cfg_with(Some(1), Some(vec!["src/**"])),
                "task_1"
            ),
            None
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn suggest_review_handles_renames_binary_and_untracked_files() {
        let (root, wt, sess) = init_repo_and_worktree("rename-bin");

        // Rename src/lib.rs -> src/renamed.rs, add a binary file, and an untracked text file.
        run_git(&wt, &["mv", "src/lib.rs", "src/renamed.rs"]);
        std::fs::write(wt.join("asset.bin"), b"\x00\x01\x02\x03\n").unwrap();
        std::fs::write(wt.join("notes.md"), "a\nb\nc\n").unwrap();

        // Binary + untracked + rename: 3 lines from notes.md, 0 from asset.bin, touches asset.bin & src/renamed.rs
        let hint = suggest_review(
            &root.join("repo"),
            &sess,
            &cfg_with(Some(3), Some(vec!["asset.bin", "src/renamed.rs"])),
            "task_2",
        );
        assert_eq!(
            hint,
            Some(
                "REVIEW_SUGGESTED task_2: 3 lines changed; touches asset.bin, src/renamed.rs. Ask the user before merging."
                    .into()
            )
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
