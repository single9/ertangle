//! Git/worktree helpers: creation, status, diff, auto-commit, merge, PR, and gc.

use super::*;
use ertangle_protocol::MergeStrategy;
use tr::tr;

/// Records relative paths of symlinks auto-mounted into the worktree (stored in `<wt_dir>/.ertangle/provisioned_links`)
/// so `git status`, `compute_worktree_diff`, `auto_commit_worktree`, and `remove_worktree` can ignore and safely clean them up.
const PROVISIONED_LINKS_FILE: &str = ".ertangle/provisioned_links";

/// Creates a worktree in `repo`, returning `(path, branch)`.
pub(crate) fn make_worktree(repo: &Path, id: &str) -> Result<(PathBuf, String)> {
    let branch = format!("ertangle/{id}");
    let dir = repo.join(".ertangle").join("wt").join(id);
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["worktree", "add", "-b", &branch])
        .arg(&dir)
        .output()
        .with_context(|| tr!("執行 git worktree 失敗"))?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let cfg = crate::config::Config::load(&crate::paths::config_dir(), repo);
    if cfg.agent_spawn.shared_worktree_deps() {
        provision_worktree_deps_with_paths(repo, &dir, &cfg.agent_spawn.symlink_paths);
    }
    Ok((dir, branch))
}

/// Recreates a removed worktree at `dir` for `branch`. A branch that no longer exists (the
/// sweep deletes merged ones) is created again from the main workspace HEAD.
pub(crate) fn restore_worktree(repo: &Path, dir: &Path, branch: &str) -> Result<()> {
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    // Forget registrations whose directory is gone; `worktree add` rejects them otherwise.
    git_output(repo, &["worktree", "prune"])?;
    let path = dir.to_string_lossy();
    let out = if branch_exists(repo, branch) {
        git_output(repo, &["worktree", "add", &path, branch])?
    } else {
        git_output(repo, &["worktree", "add", "-b", branch, &path])?
    };
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let cfg = crate::config::Config::load(&crate::paths::config_dir(), repo);
    if cfg.agent_spawn.shared_worktree_deps() {
        provision_worktree_deps_with_paths(repo, dir, &cfg.agent_spawn.symlink_paths);
    }
    Ok(())
}

/// Fast-forwards the session's worktree to the main workspace HEAD, only when it is clean, on
/// its own branch and has no commit the main workspace lacks. Returns whether it moved.
pub(crate) fn fast_forward_worktree(main_repo: &Path, session: &Session) -> Result<bool> {
    let wt_dir = Path::new(&session.cwd);
    let Some(branch) = session.branch.as_deref() else {
        return Ok(false);
    };
    if !wt_dir.is_dir() {
        return Ok(false);
    }
    let read = |dir: &Path, args: &[&str]| -> Result<String> {
        let out = git_output(dir, args)?;
        if !out.status.success() {
            bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    if read(wt_dir, &["rev-parse", "--abbrev-ref", "HEAD"])? != branch || has_uncommitted(wt_dir)? {
        return Ok(false);
    }
    let target = read(main_repo, &["rev-parse", "HEAD"])?;
    if read(wt_dir, &["rev-parse", "HEAD"])? == target
        || !git_output(wt_dir, &["merge-base", "--is-ancestor", "HEAD", &target])?
            .status
            .success()
    {
        return Ok(false);
    }
    read(wt_dir, &["merge", "--ff-only", &target])?;
    Ok(true)
}

/// Checks whether `rel` is tracked by git in `repo`.
fn is_git_tracked(repo: &Path, rel: &str) -> bool {
    git_output(repo, &["ls-files", "--error-unmatch", "--", rel]).is_ok_and(|o| o.status.success())
}

/// Reads relative paths from `<repo>/.worktreeinclude` (ignoring blank lines and `#` comments).
fn read_worktreeinclude(repo: &Path) -> Vec<String> {
    let Ok(raw) = fs::read_to_string(repo.join(".worktreeinclude")) else {
        return Vec::new();
    };
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect()
}

/// Validates and symlinks custom repo-relative paths into `wt_dir` (T105).
fn provision_custom_symlinks(
    repo: &Path,
    wt_dir: &Path,
    paths: &[String],
    provisioned: &mut Vec<String>,
) {
    for raw in paths {
        let rel = raw.trim().trim_start_matches("./").trim_end_matches('/');
        if rel.is_empty() || rel == ".git" || rel.starts_with(".git/") {
            continue;
        }
        let rel_path = Path::new(rel);
        if rel_path.is_absolute()
            || rel_path.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            })
        {
            continue;
        }
        let src = repo.join(rel_path);
        let dst = wt_dir.join(rel_path);
        if !src.exists() || fs::symlink_metadata(&dst).is_ok() || is_git_tracked(repo, rel) {
            continue;
        }
        if let Some(parent) = dst.parent() {
            if fs::create_dir_all(parent).is_err() {
                continue;
            }
        }
        if std::os::unix::fs::symlink(&src, &dst).is_ok() && !provisioned.iter().any(|p| p == rel) {
            provisioned.push(rel.to_string());
        }
    }
}

/// Symlinks polyglot untracked dependencies (`node_modules`, `.venv`), untracked local config
/// files (`.env*`, `appsettings.Development.json`), and custom `extra_paths` / `.worktreeinclude`
/// from `repo` into `wt_dir` (T100, T105).
pub(crate) fn provision_worktree_deps_with_paths(
    repo: &Path,
    wt_dir: &Path,
    extra_paths: &[String],
) {
    let mut provisioned: Vec<String> = Vec::new();

    // 1) Shared dependency directories (`node_modules`, `.venv`).
    for dir_name in ["node_modules", ".venv"] {
        let src = repo.join(dir_name);
        let dst = wt_dir.join(dir_name);
        if src.is_dir()
            && fs::symlink_metadata(&dst).is_err()
            && !is_git_tracked(repo, dir_name)
            && std::os::unix::fs::symlink(&src, &dst).is_ok()
        {
            provisioned.push(dir_name.to_string());
        }
    }

    // 2) Top-level untracked `.env*` and `appsettings.Development.json`.
    if let Ok(entries) = fs::read_dir(repo) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let is_env_file = (name_str == ".env" || name_str.starts_with(".env."))
                && !name_str.ends_with(".example")
                && !name_str.ends_with(".sample")
                && !name_str.ends_with(".template");
            let is_appsettings =
                name_str == "appsettings.Development.json" || name_str == "appsettings.Local.json";
            if !is_env_file && !is_appsettings {
                continue;
            }
            let src = entry.path();
            let dst = wt_dir.join(name_str);
            if src.is_file()
                && fs::symlink_metadata(&dst).is_err()
                && !is_git_tracked(repo, name_str)
                && std::os::unix::fs::symlink(&src, &dst).is_ok()
            {
                provisioned.push(name_str.to_string());
            }
        }
    }

    // 3) Immediate child or `src/<Project>/appsettings.Development.json` for .NET Core solutions.
    let mut sub_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = fs::read_dir(repo) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                let n = e.file_name();
                let ns = n.to_string_lossy();
                if !ns.starts_with('.') && ns != "node_modules" && ns != "target" {
                    sub_dirs.push(p.clone());
                    if ns == "src" {
                        if let Ok(src_entries) = fs::read_dir(&p) {
                            for se in src_entries.flatten() {
                                if se.path().is_dir() {
                                    sub_dirs.push(se.path());
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    for sub in sub_dirs {
        for cfg_name in ["appsettings.Development.json", ".env.local", ".env"] {
            let src = sub.join(cfg_name);
            if !src.is_file() {
                continue;
            }
            let Ok(rel) = src.strip_prefix(repo) else {
                continue;
            };
            let rel_str = rel.to_string_lossy().to_string();
            let dst = wt_dir.join(rel);
            if dst.parent().is_some_and(|p| p.is_dir())
                && fs::symlink_metadata(&dst).is_err()
                && !is_git_tracked(repo, &rel_str)
                && std::os::unix::fs::symlink(&src, &dst).is_ok()
            {
                provisioned.push(rel_str);
            }
        }
    }

    // 4) Godot Engine `.godot/` import and global script class cache (T103).
    // We create an isolated `.godot/` directory in `wt_dir`, symlink `.godot/imported` to share
    // heavy asset imports, and copy lightweight cache files (`global_script_class_cache.cfg`,
    // `uid_cache.bin`, `extension_list.cfg`) so the worker has valid class_name/UID mappings
    // without contending with a running Godot Editor in the main repo.
    let godot_src = repo.join(".godot");
    let godot_dst = wt_dir.join(".godot");
    if repo.join("project.godot").is_file()
        && godot_src.is_dir()
        && fs::symlink_metadata(&godot_dst).is_err()
        && !is_git_tracked(repo, ".godot")
        && fs::create_dir_all(&godot_dst).is_ok()
    {
        let imported_src = godot_src.join("imported");
        let imported_dst = godot_dst.join("imported");
        if imported_src.is_dir() && fs::symlink_metadata(&imported_dst).is_err() {
            // Ignore symlink creation failure so worktree creation is not blocked
            let _ = std::os::unix::fs::symlink(&imported_src, &imported_dst);
        }
        for cache_file in [
            "global_script_class_cache.cfg",
            "uid_cache.bin",
            "extension_list.cfg",
        ] {
            let f_src = godot_src.join(cache_file);
            let f_dst = godot_dst.join(cache_file);
            if f_src.is_file() {
                // Ignore failure when copying cached config file
                let _ = fs::copy(&f_src, &f_dst);
            }
        }
        provisioned.push(".godot".to_string());
    }

    let mut custom_paths = read_worktreeinclude(repo);
    for p in extra_paths {
        if !custom_paths.contains(p) {
            custom_paths.push(p.clone());
        }
    }
    provision_custom_symlinks(repo, wt_dir, &custom_paths, &mut provisioned);

    if !provisioned.is_empty() {
        let meta_path = wt_dir.join(PROVISIONED_LINKS_FILE);
        if let Some(parent) = meta_path.parent() {
            // Parent directory creation failure is handled by the subsequent write
            let _ = fs::create_dir_all(parent);
        }
        // Writing the manifest does not affect worktree usability if it fails
        let _ = fs::write(meta_path, provisioned.join("\n"));
    }
}

/// Reads the list of symlinked paths provisioned by `provision_worktree_deps`.
pub(crate) fn read_provisioned_links(wt_dir: &Path) -> Vec<String> {
    let meta_path = wt_dir.join(PROVISIONED_LINKS_FILE);
    fs::read_to_string(meta_path)
        .map(|s| {
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Removes symlinked dependencies/configs provisioned into `wt_dir` without touching their targets in `repo`.
pub(crate) fn cleanup_provisioned_links(wt_dir: &Path) {
    for rel in read_provisioned_links(wt_dir) {
        let p = wt_dir.join(&rel);
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            // Ignore symlink removal failure
            let _ = fs::remove_file(&p);
        } else if rel == ".godot" && meta.is_dir() {
            // Unlink any symlinks inside `.godot` (such as `.godot/imported`) before removing `.godot`.
            if let Ok(entries) = fs::read_dir(&p) {
                for entry in entries.flatten() {
                    let child = entry.path();
                    if fs::symlink_metadata(&child)
                        .map(|m| m.file_type().is_symlink())
                        .unwrap_or(false)
                    {
                        // Ignore nested symlink removal failure
                        let _ = fs::remove_file(&child);
                    }
                }
            }
            // Ignore directory removal failure
            let _ = fs::remove_dir_all(&p);
        }
    }
    // Ignore manifest file removal failure
    let _ = fs::remove_file(wt_dir.join(PROVISIONED_LINKS_FILE));
}

pub(crate) fn is_provisioned_path(wt_dir: &Path, rel_path: &str) -> bool {
    let trimmed = rel_path.trim().trim_end_matches('/');
    read_provisioned_links(wt_dir)
        .iter()
        .any(|p| p == trimmed || trimmed.starts_with(&format!("{p}/")))
}

/// Queries the changed file count and short summary for a working directory (reuses `pending_uncommitted_paths` filtering).
pub(crate) fn git_status_summary(cwd: &Path) -> (usize, String) {
    let Ok(paths) = pending_uncommitted_paths(cwd) else {
        return (0, String::new());
    };
    let count = paths.len();
    let files: Vec<&str> = paths.iter().take(3).map(String::as_str).collect();
    let summary = if count == 0 {
        "clean".to_string()
    } else {
        format!("{count} changed ({})", files.join(", "))
    };
    (count, summary)
}

/// Options for filtering, folding, and truncating worktree diffs (T98).
#[derive(Debug, Clone, Default)]
pub struct DiffOptions {
    pub stat_only: bool,
    pub paths: Vec<String>,
    pub max_lines: Option<usize>,
    pub fold_generated: bool,
}

/// Returns true if `path` is a known giant lockfile, snapshot, or machine-generated designer file (T98).
pub fn is_generated_or_lock_file(path: &str) -> bool {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    matches!(
        file_name,
        "Cargo.lock"
            | "package-lock.json"
            | "yarn.lock"
            | "pnpm-lock.yaml"
            | "bun.lock"
            | "bun.lockb"
            | "packages.lock.json"
            | "project.assets.json"
            | "uv.lock"
            | "poetry.lock"
            | "Pipfile.lock"
            | "go.sum"
            | "composer.lock"
            | "Gemfile.lock"
    ) || file_name.ends_with(".Designer.cs")
        || file_name.ends_with(".designer.cs")
        || file_name.ends_with("ModelSnapshot.cs")
        || file_name.ends_with(".g.cs")
        || file_name.ends_with(".generated.cs")
        || file_name.ends_with(".snap")
        || file_name.ends_with(".min.js")
        || file_name.ends_with(".min.css")
        || file_name.ends_with(".bundle.js")
        || file_name.ends_with(".import")
        || file_name.ends_with(".uid")
        || file_name.ends_with(".translation")
}

/// Folds multi-hundred-character `Packed*Array(...)` data lines inside Godot `.tscn` / `.tres` diff blocks (T103).
fn fold_godot_scene_block(path: &str, block: &str) -> String {
    if !path.ends_with(".tscn") && !path.ends_with(".tres") {
        return block.to_string();
    }
    let mut out = String::with_capacity(block.len());
    for line in block.lines() {
        let is_diff_change = (line.starts_with('+') && !line.starts_with("+++"))
            || (line.starts_with('-') && !line.starts_with("---"));
        if is_diff_change && line.len() > 300 && line.contains("Packed") && line.contains("Array(")
        {
            if let Some(arr_idx) = line.find("Array(") {
                let prefix_end = (arr_idx + "Array(".len()).min(120);
                let prefix = &line[..prefix_end];
                out.push_str(&format!(
                    "{prefix}...) (Godot PackedArray folded, {} chars; pass paths=[\"{path}\"] to expand)\n",
                    line.len()
                ));
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn path_matches_filter(rel: &str, filters: &[String]) -> bool {
    if filters.is_empty() {
        return true;
    }
    filters.iter().any(|f| {
        let f = f.trim().trim_start_matches("./");
        if f.is_empty() {
            return true;
        }
        let f_dir = f.trim_end_matches('/');
        rel == f || rel == f_dir || rel.starts_with(&format!("{f_dir}/"))
    })
}

/// Parses a complete unified diff into per-file blocks `(file_path, raw_block, added_lines, removed_lines)`.
fn split_diff_blocks(raw: &str) -> Vec<(String, String, usize, usize)> {
    let mut blocks: Vec<(String, String, usize, usize)> = Vec::new();
    let mut cur_path = String::new();
    let mut cur_buf = String::new();
    let mut added = 0usize;
    let mut removed = 0usize;

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if !cur_buf.is_empty() {
                blocks.push((cur_path.clone(), cur_buf.clone(), added, removed));
                cur_buf.clear();
                added = 0;
                removed = 0;
            }
            cur_path = rest
                .split_whitespace()
                .last()
                .and_then(|b| b.strip_prefix("b/").or(Some(b)))
                .unwrap_or(rest)
                .to_string();
        } else if line.starts_with('+') && !line.starts_with("+++") {
            added += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            removed += 1;
        }
        cur_buf.push_str(line);
        cur_buf.push('\n');
    }
    if !cur_buf.is_empty() {
        blocks.push((cur_path, cur_buf, added, removed));
    }
    blocks
}

/// Returns unified diff for a working directory (includes tracked changes and previews of new untracked files).
pub fn compute_worktree_diff(cwd: &Path) -> Result<String> {
    compute_worktree_diff_with_options(cwd, &DiffOptions::default())
}

/// When the working directory has no uncommitted changes, resolves the merge-base against `main` or `master`.
pub(crate) fn resolve_diff_base(cwd: &Path) -> Option<String> {
    let base_branch = if branch_exists(cwd, "main") {
        "main"
    } else if branch_exists(cwd, "master") {
        "master"
    } else {
        return None;
    };

    let mb_out = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["merge-base", base_branch, "HEAD"])
        .output()
        .ok()?;
    if !mb_out.status.success() {
        return None;
    }
    let mb = String::from_utf8_lossy(&mb_out.stdout).trim().to_string();
    if mb.is_empty() {
        return None;
    }

    let head_out = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !head_out.status.success() {
        return None;
    }
    let head = String::from_utf8_lossy(&head_out.stdout).trim().to_string();
    if head.is_empty() || mb == head {
        return None;
    }

    Some(mb)
}

/// Computes the worktree diff with optional `stat_only`, `paths` filtering, generated-file folding, and `max_lines` truncation (T98).
pub fn compute_worktree_diff_with_options(cwd: &Path, opts: &DiffOptions) -> Result<String> {
    if !cwd.is_dir() {
        bail!("{}", tr!("工作目錄不存在：{cwd}", cwd = format!("{cwd:?}")));
    }
    let mut raw = String::new();

    // 1) Diff of tracked files against HEAD.
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(cwd).args(["diff", "HEAD"]);
    let clean_paths: Vec<&str> = opts
        .paths
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if !clean_paths.is_empty() {
        cmd.arg("--");
        for p in &clean_paths {
            cmd.arg(p);
        }
    }
    let diff = cmd.output().with_context(|| tr!("執行 git diff 失敗"))?;
    let diff_str = String::from_utf8_lossy(&diff.stdout);
    if !diff_str.trim().is_empty() {
        raw.push_str(&diff_str);
        if !raw.ends_with('\n') {
            raw.push('\n');
        }
    }

    // 2) New untracked files (excluding `.ertangle/` and provisioned links): also generate unified-diff style output.
    let untracked = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["ls-files", "--others", "--exclude-standard"])
        .output()
        .with_context(|| tr!("執行 git ls-files 失敗"))?;
    for rel in String::from_utf8_lossy(&untracked.stdout).lines() {
        let rel = rel.trim();
        if rel.is_empty()
            || rel == ".ertangle"
            || rel.starts_with(".ertangle/")
            || is_provisioned_path(cwd, rel)
            || !path_matches_filter(rel, &opts.paths)
        {
            continue;
        }
        let full = cwd.join(rel);
        if fs::symlink_metadata(&full)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            continue;
        }
        if let Ok(content) = fs::read_to_string(&full) {
            raw.push_str(&format!("diff --git a/{rel} b/{rel}\n"));
            raw.push_str("new file mode 100644\n");
            raw.push_str("--- /dev/null\n");
            raw.push_str(&format!("+++ b/{rel}\n"));
            let lines: Vec<&str> = content.lines().collect();
            raw.push_str(&format!("@@ -0,0 +1,{} @@\n", lines.len()));
            for (idx, l) in lines.iter().take(200).enumerate() {
                raw.push_str(&format!("+{l}\n"));
                if idx == 199 && lines.len() > 200 {
                    raw.push_str("+... (truncated)\n");
                }
            }
        }
    }

    // 3) When the working directory has no uncommitted changes vs HEAD and no untracked files,
    // fetch the committed branch diff if the current branch has commits ahead of the base branch (main/master).
    if raw.trim().is_empty() {
        if let Some(mb) = resolve_diff_base(cwd) {
            let mut cmd = Command::new("git");
            cmd.arg("-C")
                .arg(cwd)
                .args(["diff", &format!("{mb}..HEAD")]);
            if !clean_paths.is_empty() {
                cmd.arg("--");
                for p in &clean_paths {
                    cmd.arg(p);
                }
            }
            if let Ok(diff) = cmd.output() {
                let diff_str = String::from_utf8_lossy(&diff.stdout);
                if !diff_str.trim().is_empty() {
                    raw.push_str(&diff_str);
                    if !raw.ends_with('\n') {
                        raw.push('\n');
                    }
                }
            }
        }
    }

    Ok(apply_diff_options(&raw, opts))
}

/// Formats raw unified diff text according to `opts` (empty notice, stat-only, folding, max_lines).
pub(crate) fn apply_diff_options(raw: &str, opts: &DiffOptions) -> String {
    if raw.trim().is_empty() {
        return format!("{}\n", tr!("(目前工作區沒有尚未合併的變更)"));
    }

    let blocks = split_diff_blocks(raw);
    let mut out = String::new();

    if opts.stat_only {
        let mut total_add = 0usize;
        let mut total_rem = 0usize;
        for (path, _, add, rem) in &blocks {
            total_add += *add;
            total_rem += *rem;
            let tag = if is_generated_or_lock_file(path) {
                " (generated/lock)"
            } else {
                ""
            };
            out.push_str(&format!("{path} | +{add} -{rem}{tag}\n"));
        }
        out.push_str(&format!(
            "{} file(s) changed, +{} -{}\n",
            blocks.len(),
            total_add,
            total_rem
        ));
    } else {
        for (path, block, add, rem) in &blocks {
            if opts.fold_generated && is_generated_or_lock_file(path) {
                out.push_str(&format!("diff --git a/{path} b/{path}\n"));
                out.push_str(&format!(
                    "--- {path} | +{add} -{rem} (generated/lock file folded; pass paths=[\"{path}\"] to expand)\n"
                ));
            } else if opts.fold_generated {
                out.push_str(&fold_godot_scene_block(path, block));
            } else {
                out.push_str(block);
            }
        }
    }

    if let Some(max) = opts.max_lines.filter(|m| *m > 0) {
        let all_lines: Vec<&str> = out.lines().collect();
        if all_lines.len() > max {
            let omitted = all_lines.len() - max;
            let mut truncated = all_lines.get(..max).unwrap_or(&all_lines).join("\n");
            truncated.push_str(&format!(
                "\n... ({omitted} more lines truncated; use stat_only=true or paths=[...] to narrow scope)\n"
            ));
            return truncated;
        }
    }

    out
}

/// Whether a `git status --porcelain` line refers to a path under `.ertangle/`.
pub(crate) fn is_ertangle_status_line(line: &str) -> bool {
    let path = line.get(3..).unwrap_or("").trim();
    path == ".ertangle" || path.starts_with(".ertangle/")
}

pub(crate) fn git_output(dir: &Path, args: &[&str]) -> Result<std::process::Output> {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .with_context(|| tr!("執行 git {args} 失敗", args = args.join(" ")))
}

/// Returns the root directory of the git repo containing `dir`.
pub(crate) fn git_toplevel(dir: &Path) -> Option<PathBuf> {
    let out = git_output(dir, &["rev-parse", "--show-toplevel"]).ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then(|| PathBuf::from(s))
}

/// Main repo for a session; falls back to `default_cwd` for legacy events that did not record it.
pub(crate) fn session_repo(default_cwd: &Path, s: &Session) -> PathBuf {
    s.repo_root
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(|| default_cwd.to_path_buf())
}

/// Strips `uid="..."` and `unique_id=...` attributes from a line to check whether only Godot UIDs changed.
fn strip_godot_uid_tokens(line: &str) -> String {
    let mut out = Vec::new();
    for tok in line.split_whitespace() {
        // Handle trailing `]` first, e.g. `uid="uid://xyz"]` or `unique_id=123]`
        if let Some(prefix) = tok.strip_suffix(']') {
            if prefix.starts_with("uid=") || prefix.starts_with("unique_id=") {
                if let Some(last) = out.last_mut() {
                    *last = format!("{last}]");
                }
                continue;
            }
        }
        if tok.starts_with("uid=") || tok.starts_with("unique_id=") {
            continue;
        }
        out.push(tok.to_owned());
    }
    out.join(" ")
}

/// Godot auto-import noise changes (only tracked and modified `*.import`/`*.uid`, or `.tscn`/`.tres` with only `uid=`/`unique_id=` changes).
/// Untracked (`??`) or added (`A`) `*.import`/`*.uid` files must be kept so new files are not missed.
fn is_godot_import_noise(dir: &Path, status: &str, path: &str) -> bool {
    if !dir.join("project.godot").is_file() {
        return false;
    }
    if path.ends_with(".import") || path.ends_with(".uid") {
        return status != "??" && !status.contains('A');
    }
    if (path.ends_with(".tscn") || path.ends_with(".tres")) && status != "??" {
        if let Ok(out) = git_output(dir, &["diff", "-U0", "--", path]) {
            if out.status.success() {
                let diff = String::from_utf8_lossy(&out.stdout);
                let mut removed = Vec::new();
                let mut added = Vec::new();
                for l in diff.lines() {
                    if let Some(rest) = l.strip_prefix('-') {
                        if !l.starts_with("---") {
                            removed.push(strip_godot_uid_tokens(rest));
                        }
                    } else if let Some(rest) = l.strip_prefix('+') {
                        if !l.starts_with("+++") {
                            added.push(strip_godot_uid_tokens(rest));
                        }
                    }
                }
                return !added.is_empty() && removed == added;
            }
        }
    }
    false
}

/// One entry of `git status --porcelain -z`.
struct StatusEntry {
    /// Two-letter status code (`XY`: index, worktree).
    code: String,
    path: String,
    /// Original path of a rename or copy.
    from: Option<String>,
}

impl StatusEntry {
    fn is_staged(&self) -> bool {
        !self.code.starts_with([' ', '?', '!'])
    }
}

/// Genuinely uncommitted entries of the workspace (uses `-z` with `core.quotePath=false`, ignoring
/// `.ertangle/`, provisioned links, and Godot import/UID noise). `extra_args` go to `git status`.
fn uncommitted_entries(dir: &Path, extra_args: &[&str]) -> Result<Vec<StatusEntry>> {
    let mut args = vec!["-c", "core.quotePath=false", "status", "--porcelain", "-z"];
    args.extend(extra_args);
    let out = git_output(dir, &args)?;
    if !out.status.success() {
        bail!(
            "{}",
            tr!(
                "git status 失敗：{detail}",
                detail = String::from_utf8_lossy(&out.stderr).trim()
            )
        );
    }
    let mut found = Vec::new();
    let mut entries = out.stdout.split(|&b| b == 0);
    while let Some(raw) = entries.next() {
        if raw.is_empty() {
            continue;
        }
        let entry = String::from_utf8_lossy(raw);
        let status = entry.get(..2).unwrap_or("");
        let path = entry.get(3..).unwrap_or(&entry);
        // In `-z` mode, rename/copy (R/C) appends the original path as the next NUL-delimited entry; consume it.
        let from = if status.contains('R') || status.contains('C') {
            entries
                .next()
                .map(|raw| String::from_utf8_lossy(raw).into_owned())
        } else {
            None
        };
        if path == ".ertangle"
            || path.starts_with(".ertangle/")
            || is_provisioned_path(dir, path)
            || is_godot_import_noise(dir, status, path)
        {
            continue;
        }
        found.push(StatusEntry {
            code: status.to_owned(),
            path: path.to_owned(),
            from,
        });
    }
    Ok(found)
}

/// Paths of [`uncommitted_entries`].
fn pending_uncommitted_paths(dir: &Path) -> Result<Vec<String>> {
    Ok(uncommitted_entries(dir, &[])?
        .into_iter()
        .map(|e| e.path)
        .collect())
}

/// Whether the directory has uncommitted changes (ignoring `.ertangle/`, provisioned links, and Godot import noise).
pub(crate) fn has_uncommitted(dir: &Path) -> Result<bool> {
    Ok(!pending_uncommitted_paths(dir)?.is_empty())
}

/// Merge conflict information.
#[derive(Debug, Clone)]
pub(crate) struct MergeConflict {
    pub branch: String,
    pub target: String,
    pub files: Vec<String>,
}

impl std::fmt::Display for MergeConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}",
            tr!(
                "合併 {branch} 到 {target} 發生衝突，已還原。衝突檔案：{files}",
                branch = self.branch,
                target = self.target,
                files = self.files.join(", ")
            )
        )
    }
}

impl std::error::Error for MergeConflict {}

/// Collects conflicted file paths from the given working directory.
fn collect_conflicts(dir: &Path) -> Vec<String> {
    let mut files = Vec::new();
    if let Ok(out) = git_output(dir, &["diff", "--name-only", "--diff-filter=U"]) {
        files.extend(
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        );
    }
    if files.is_empty() {
        if let Ok(st) = git_output(
            dir,
            &["-c", "core.quotePath=false", "status", "--porcelain", "-z"],
        ) {
            let mut entries = st.stdout.split(|&b| b == 0);
            while let Some(raw) = entries.next() {
                if raw.len() >= 4 {
                    if let Some(code) = raw.get(0..2) {
                        if code.contains(&b'R') || code.contains(&b'C') {
                            let _ = entries.next();
                        }
                        if matches!(code, b"UU" | b"AA" | b"UD" | b"DU" | b"DD" | b"AU" | b"UA") {
                            if let Some(path) = raw.get(3..) {
                                files.push(String::from_utf8_lossy(path).into_owned());
                            }
                        }
                    }
                }
            }
        }
    }
    files
}

/// Runs `git merge <target_branch> --no-commit` in the session's worktree to produce conflict markers and returns the conflicted file list.
pub(crate) fn prepare_conflict_in_worktree(
    wt_dir: &Path,
    target_branch: &str,
) -> Result<Vec<String>> {
    // Generating conflict markers is expected to exit non-zero; ignore output status
    let _ = git_output(wt_dir, &["merge", "--no-commit", target_branch])?;
    Ok(collect_conflicts(wt_dir))
}

fn run_pre_merge_command(wt_dir: &Path, cmd: &str) -> Result<()> {
    let child = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(wt_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .with_context(|| tr!("啟動合併前驗證指令失敗：{cmd}", cmd = cmd))?;

    let child_id = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let out = child.wait_with_output();
        // Timeout handler may have already dropped receiver; ignore send result
        let _ = tx.send(out);
    });

    match rx.recv_timeout(std::time::Duration::from_secs(300)) {
        Ok(Ok(output)) => {
            if !output.status.success() {
                let combined = format!(
                    "{}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                let lines: Vec<&str> = combined.lines().collect();
                let start_idx = lines.len().saturating_sub(20);
                let tail = lines.get(start_idx..).unwrap_or(&lines).join("\n");
                bail!(
                    "{}",
                    tr!(
                        "合併前驗證指令失敗 ({cmd})：\n{tail}",
                        cmd = cmd,
                        tail = tail
                    )
                );
            }
            Ok(())
        }
        Ok(Err(e)) => bail!("{}", tr!("執行合併前驗證指令失敗：{e}", e = e)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            // Force-kill timed-out command process; ignore kill result
            let _ = std::process::Command::new("kill")
                .args(["-9", &child_id.to_string()])
                .output();
            bail!("{}", tr!("合併前驗證指令逾時 (300 秒)"));
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            bail!("{}", tr!("執行合併前驗證指令異常結束"));
        }
    }
}

/// If the worktree has uncommitted changes, auto-commits them onto the worktree branch first.
pub(crate) fn auto_commit_worktree(wt_dir: &Path, label: &str) -> Result<()> {
    let unmerged_out = git_output(wt_dir, &["diff", "--name-only", "--diff-filter=U"])?;
    let has_unmerged_diff = String::from_utf8_lossy(&unmerged_out.stdout)
        .lines()
        .any(|l| !l.trim().is_empty());
    let mut has_unmerged_status = false;
    if let Ok(st) = git_output(wt_dir, &["status", "--porcelain"]) {
        for line in String::from_utf8_lossy(&st.stdout).lines() {
            let bytes = line.as_bytes();
            if bytes.len() >= 4 {
                if let Some(code) = bytes.get(0..2) {
                    if matches!(code, b"UU" | b"AA" | b"UD" | b"DU" | b"DD" | b"AU" | b"UA") {
                        has_unmerged_status = true;
                        break;
                    }
                }
            }
        }
    }
    if has_unmerged_diff || has_unmerged_status {
        bail!("{}", tr!("工作區仍有未解決的合併衝突標記"));
    }

    let pending_paths = pending_uncommitted_paths(wt_dir)?;
    if pending_paths.is_empty() {
        return Ok(());
    }
    let mut add_args: Vec<String> = vec!["add".to_string(), "-A".to_string(), "--".to_string()];
    add_args.extend(pending_paths);
    let add_refs: Vec<&str> = add_args.iter().map(|s| s.as_str()).collect();
    let add = git_output(wt_dir, &add_refs)?;
    if !add.status.success() {
        bail!(
            "{}",
            tr!(
                "git add 失敗：{detail}",
                detail = String::from_utf8_lossy(&add.stderr).trim()
            )
        );
    }
    let commit = git_output(
        wt_dir,
        &["commit", "-m", &format!("ertangle: changes from {label}")],
    )?;
    if !commit.status.success() {
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&commit.stdout),
            String::from_utf8_lossy(&commit.stderr)
        );
        if !text.contains("nothing to commit") && !text.contains("nothing added to commit") {
            bail!(
                "{}",
                tr!("commit worktree 失敗：{detail}", detail = text.trim())
            );
        }
    }
    Ok(())
}

/// Git options for merges into the main workspace: local changes stay in place instead of being stashed.
pub(crate) const NO_AUTOSTASH: &[&str] = &["-c", "merge.autoStash=false"];

/// Files whose presence in the git directory means an unfinished operation.
const IN_PROGRESS_MARKERS: [&str; 5] = [
    "MERGE_HEAD",
    "rebase-merge",
    "rebase-apply",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
];

/// Fails when `main_repo` is not a git repo or is in the middle of a merge, rebase, cherry-pick or revert.
pub(crate) fn ensure_no_operation_in_progress(main_repo: &Path) -> Result<()> {
    let git_dir_out = git_output(main_repo, &["rev-parse", "--git-dir"])?;
    if !git_dir_out.status.success() {
        bail!(
            "{}",
            tr!("{repo} 不是 git repo", repo = format!("{main_repo:?}"))
        );
    }
    // `join` keeps an absolute git dir as it is.
    let git_dir = main_repo.join(String::from_utf8_lossy(&git_dir_out.stdout).trim());
    for marker in IN_PROGRESS_MARKERS {
        if git_dir.join(marker).exists() {
            bail!(
                "{}",
                tr!(
                    "主工作區正在合併、rebase 中 ({marker})，請先處理完畢",
                    marker = marker
                )
            );
        }
    }
    Ok(())
}

/// How a merge writes to the main workspace, which decides whether staged changes are safe.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndexUse {
    /// Fast-forward: staged changes of other files stay staged.
    Keeps,
    /// Creates a commit from the index: staged changes would end up in it.
    Commits,
}

/// Whether two repo-relative paths are the same or one contains the other.
fn paths_overlap(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim_end_matches('/'), b.trim_end_matches('/'));
    let inside = |outer: &str, inner: &str| {
        inner
            .strip_prefix(outer)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    inside(a, b) || inside(b, a)
}

/// Paths that `git diff <args> HEAD...<branch>` reports as changed.
fn changed_since_fork(main_repo: &Path, branch: &str, filter: &str) -> Result<Vec<String>> {
    let range = format!("HEAD...{branch}");
    let out = git_output(
        main_repo,
        &["diff", "--name-only", "-z", "--no-renames", filter, &range],
    )?;
    if !out.status.success() {
        bail!(
            "{}",
            tr!(
                "無法取得 {branch} 變更的檔案：{detail}",
                branch = branch,
                detail = String::from_utf8_lossy(&out.stderr).trim()
            )
        );
    }
    Ok(out
        .stdout
        .split(|&b| b == 0)
        .filter(|raw| !raw.is_empty())
        .map(|raw| String::from_utf8_lossy(raw).into_owned())
        .collect())
}

/// The untracked or ignored file at `path`, or at the place of one of its directories, in `repo`.
fn untracked_occupant(repo: &Path, path: &str) -> Option<String> {
    Path::new(path)
        .ancestors()
        .filter(|p| !p.as_os_str().is_empty())
        .find(|p| fs::symlink_metadata(repo.join(p)).is_ok_and(|m| !m.is_dir()))
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|p| !is_git_tracked(repo, p))
}

/// Refuses a merge that could touch local changes of the main workspace; unrelated ones are fine.
///
/// `pending` are paths the worker changed but has not committed yet.
pub(crate) fn ensure_local_changes_untouched(
    main_repo: &Path,
    branch: &str,
    pending: &[String],
    index: IndexUse,
) -> Result<()> {
    let mut changed = changed_since_fork(main_repo, branch, "--diff-filter=ACDMRTUXB")?;
    changed.extend_from_slice(pending);
    let mut added = changed_since_fork(main_repo, branch, "--diff-filter=A")?;
    added.extend_from_slice(pending);

    let local = uncommitted_entries(main_repo, &["--untracked-files=all"])?;
    let mut overlap: std::collections::BTreeSet<String> = local
        .iter()
        .flat_map(|e| std::iter::once(&e.path).chain(e.from.as_ref()))
        .filter(|path| changed.iter().any(|c| paths_overlap(c, path)))
        .cloned()
        .collect();
    // Git overwrites ignored files silently, and `git status` does not list them.
    overlap.extend(
        added
            .iter()
            .filter_map(|path| untracked_occupant(main_repo, path)),
    );
    if !overlap.is_empty() {
        let files: Vec<String> = overlap.into_iter().collect();
        bail!(
            "{}",
            tr!(
                "主工作區未 commit 的變更與此分支修改了相同的檔案，請先 commit 或 stash 後再合併：{files}",
                files = files.join(", ")
            )
        );
    }
    let staged: Vec<&str> = local
        .iter()
        .filter(|e| e.is_staged())
        .map(|e| e.path.as_str())
        .collect();
    if index == IndexUse::Commits && !staged.is_empty() {
        bail!(
            "{}",
            tr!(
                "主工作區有已暫存 (staged) 的變更，這次合併會把它們一起 commit，請先 commit 或取消暫存：{files}",
                files = staged.join(", ")
            )
        );
    }
    Ok(())
}

/// Undoes a failed squash, keeping unrelated local changes (unlike `--hard`).
pub(crate) fn undo_squash(main_repo: &Path) {
    // A failed reset leaves the conflict visible in `git status`; the merge error is reported either way.
    if let Err(e) = git_output(main_repo, &["reset", "--merge", "HEAD"]) {
        tracing::warn!(error = %e, "failed to undo a squash merge");
    }
}

/// Merges the session's worktree branch back into the main workspace (defaults to regular merge).
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "供未來或外部模組呼叫之預設工作區合併介面")
)]
pub(crate) fn merge_worktree(main_repo: &Path, session: &Session, dry_run: bool) -> Result<String> {
    merge_worktree_with(main_repo, session, dry_run, None)
}

/// Merge implementation with a custom pre-check command (e.g. overridden in tests to avoid shared config races) (defaults to regular merge).
pub(crate) fn merge_worktree_with(
    main_repo: &Path,
    session: &Session,
    dry_run: bool,
    pre_merge_cmd_override: Option<&str>,
) -> Result<String> {
    merge_worktree_strategy_with(
        main_repo,
        session,
        MergeStrategy::Merge,
        dry_run,
        pre_merge_cmd_override,
    )
}

/// Entry point with an explicit merge strategy.
pub(crate) fn merge_worktree_strategy(
    main_repo: &Path,
    session: &Session,
    strategy: MergeStrategy,
    dry_run: bool,
) -> Result<String> {
    merge_worktree_strategy_with(main_repo, session, strategy, dry_run, None)
}

/// Merge implementation with a custom pre-check command and an explicit merge strategy.
pub(crate) fn merge_worktree_strategy_with(
    main_repo: &Path,
    session: &Session,
    strategy: MergeStrategy,
    dry_run: bool,
    pre_merge_cmd_override: Option<&str>,
) -> Result<String> {
    let branch = session
        .branch
        .as_deref()
        .with_context(|| tr!("此 session 沒有獨立的 worktree 分支"))?;
    // Precondition checks: do not touch the repo if any check fails.
    ensure_no_operation_in_progress(main_repo)?;
    let wt_dir = Path::new(&session.cwd);
    let can_fast_forward = || {
        git_output(main_repo, &["merge-base", "--is-ancestor", "HEAD", branch])
            .is_ok_and(|o| o.status.success())
    };
    let check_local_changes = |pending: &[String]| {
        let index = match strategy {
            MergeStrategy::Rebase => IndexUse::Keeps,
            MergeStrategy::Merge if can_fast_forward() => IndexUse::Keeps,
            MergeStrategy::Merge | MergeStrategy::Squash => IndexUse::Commits,
        };
        ensure_local_changes_untouched(main_repo, branch, pending, index)
    };
    let pending_files = if wt_dir.is_dir() {
        pending_uncommitted_paths(wt_dir).unwrap_or_default()
    } else {
        Vec::new()
    };
    check_local_changes(&pending_files)?;
    let target = git_output(main_repo, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let target = String::from_utf8_lossy(&target.stdout).trim().to_string();

    if dry_run {
        // Dry run: do not modify repo; report files that would be committed and fast-forwardability.
        let ff_desc = if can_fast_forward() {
            tr!("可快轉 (fast-forward)")
        } else {
            tr!("需三方合併 (three-way merge)")
        };
        let pending_desc = if pending_files.is_empty() {
            tr!("無未提交變更")
        } else {
            tr!(
                "待提交檔案 ({count})：{files}",
                count = pending_files.len(),
                files = pending_files.join(", ")
            )
        };
        return Ok(tr!(
            "[dry-run] [{strategy}] 合併 {branch} ({label})至 {target}：{ff_desc}，{pending_desc}",
            strategy = strategy,
            branch = branch,
            label = session.label,
            target = target,
            ff_desc = ff_desc,
            pending_desc = pending_desc
        ));
    }

    if wt_dir.is_dir() {
        auto_commit_worktree(wt_dir, &session.label)?;
        let pre_merge_cmd = pre_merge_cmd_override.map(str::to_string).or_else(|| {
            crate::config::Config::load_file(&crate::paths::config_dir().join("config.toml"))
                .git
                .pre_merge_command
        });
        if let Some(cmd) = pre_merge_cmd
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
        {
            run_pre_merge_command(wt_dir, cmd)?;
        }
        // Minutes may have passed, and the worker's last changes are committed only now.
        check_local_changes(&[])?;
    }

    match strategy {
        MergeStrategy::Merge => {
            let out = git_output(
                main_repo,
                &[NO_AUTOSTASH, &["merge", "--no-edit", branch]].concat(),
            )?;
            if !out.status.success() {
                let conflicts = collect_conflicts(main_repo);
                // Attempt to abort failed merge to restore state; ignore abort result
                let _ = git_output(main_repo, &["merge", "--abort"]);
                let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
                if conflicts.is_empty() {
                    bail!(
                        "{}",
                        tr!(
                            "合併 {branch} 到 {target} 失敗，已還原：{detail}",
                            branch = branch,
                            target = target,
                            detail = detail
                        )
                    );
                }
                return Err(anyhow::Error::new(MergeConflict {
                    branch: branch.to_string(),
                    target,
                    files: conflicts,
                }));
            }
            Ok(tr!(
                "已將 {branch} ({label})合併進 {target}",
                branch = branch,
                label = session.label,
                target = target
            ))
        }
        MergeStrategy::Squash => {
            let out = git_output(
                main_repo,
                &[NO_AUTOSTASH, &["merge", "--squash", "--no-edit", branch]].concat(),
            )?;
            if !out.status.success() {
                let conflicts = collect_conflicts(main_repo);
                undo_squash(main_repo);
                let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
                if conflicts.is_empty() {
                    bail!(
                        "{}",
                        tr!(
                            "合併 {branch} 到 {target} 失敗，已還原：{detail}",
                            branch = branch,
                            target = target,
                            detail = detail
                        )
                    );
                }
                return Err(anyhow::Error::new(MergeConflict {
                    branch: branch.to_string(),
                    target,
                    files: conflicts,
                }));
            }
            let diff_cached = git_output(main_repo, &["diff", "--cached", "--quiet"])?;
            if diff_cached.status.success() {
                return Ok(tr!(
                    "{branch} ({label}) 已是最新狀態，無需合併",
                    branch = branch,
                    label = session.label
                ));
            }
            let commit_msg = format!("chore(worktree): squash merge {branch}");
            let commit_out = git_output(main_repo, &["commit", "-m", &commit_msg])?;
            if !commit_out.status.success() {
                let detail = String::from_utf8_lossy(&commit_out.stderr)
                    .trim()
                    .to_string();
                // Do not leave the worker's changes staged among the user's own.
                undo_squash(main_repo);
                bail!("{}", tr!("squash commit 失敗：{detail}", detail = detail));
            }
            Ok(tr!(
                "已將 {branch} ({label})合併進 {target}",
                branch = branch,
                label = session.label,
                target = target
            ))
        }
        MergeStrategy::Rebase => {
            if !wt_dir.is_dir() {
                bail!("{}", tr!("worktree 目錄不存在：{cwd}", cwd = session.cwd));
            }
            let rebase_out = git_output(wt_dir, &["rebase", &target])?;
            if !rebase_out.status.success() {
                let conflicts = collect_conflicts(wt_dir);
                // Attempt to abort failed rebase to restore state; ignore abort result
                let _ = git_output(wt_dir, &["rebase", "--abort"]);
                let detail = String::from_utf8_lossy(&rebase_out.stderr)
                    .trim()
                    .to_string();
                if conflicts.is_empty() {
                    bail!(
                        "{}",
                        tr!(
                            "rebase {branch} 至 {target} 失敗，已還原：{detail}",
                            branch = branch,
                            target = target,
                            detail = detail
                        )
                    );
                }
                return Err(anyhow::Error::new(MergeConflict {
                    branch: branch.to_string(),
                    target,
                    files: conflicts,
                }));
            }
            let ff_out = git_output(
                main_repo,
                &[NO_AUTOSTASH, &["merge", "--ff-only", branch]].concat(),
            )?;
            if !ff_out.status.success() {
                let detail = String::from_utf8_lossy(&ff_out.stderr).trim().to_string();
                bail!(
                    "{}",
                    tr!(
                        "快轉合併 {branch} 到 {target} 失敗：{detail}",
                        branch = branch,
                        target = target,
                        detail = detail
                    )
                );
            }
            Ok(tr!(
                "已將 {branch} ({label})合併進 {target}",
                branch = branch,
                label = session.label,
                target = target
            ))
        }
    }
}

/// Creates a Pull Request via `gh pr create`.
pub(crate) fn create_worktree_pr(session: &Session, title: &str, body: &str) -> Result<String> {
    let branch = session
        .branch
        .as_deref()
        .with_context(|| tr!("此 session 沒有獨立分支，無法建立 PR"))?;
    let wt_dir = Path::new(&session.cwd);
    if wt_dir.is_dir() {
        auto_commit_worktree(wt_dir, &session.label)?;
    }
    let out = Command::new("gh")
        .current_dir(wt_dir)
        .args([
            "pr", "create", "--title", title, "--body", body, "--head", branch,
        ])
        .output()
        .with_context(|| tr!("找不到或無法執行 `gh` CLI"))?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Whether local branch `branch` exists.
pub(crate) fn branch_exists(main_repo: &Path, branch: &str) -> bool {
    git_output(
        main_repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .is_ok_and(|o| o.status.success())
}

/// Both the session's worktree directory and branch are gone (nothing to clean up).
pub(crate) fn worktree_gone(main_repo: &Path, session: &Session) -> bool {
    !Path::new(&session.cwd).exists()
        && session
            .branch
            .as_ref()
            .is_none_or(|b| !branch_exists(main_repo, b))
}

/// The commit `branch` points to, or `None` when it does not exist.
pub(crate) fn branch_tip(main_repo: &Path, branch: &str) -> Option<String> {
    let name = format!("refs/heads/{branch}");
    let out = git_output(main_repo, &["rev-parse", "--verify", "--quiet", &name]).ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Whether the session's branch moved past `merged_tip` or its worktree has uncommitted changes.
/// `false` when git cannot tell or the branch is gone.
pub(crate) fn has_work_since(main_repo: &Path, session: &Session, merged_tip: &str) -> bool {
    let tip = session
        .branch
        .as_deref()
        .and_then(|b| branch_tip(main_repo, b));
    let wt_dir = Path::new(&session.cwd);
    tip.is_some_and(|tip| tip != merged_tip)
        || (wt_dir.is_dir() && has_uncommitted(wt_dir).unwrap_or(false))
}

/// Returns `true` if `branch` is an ancestor of `HEAD` or all its commits have equivalent patches in `HEAD`.
fn is_branch_merged(main_repo: &Path, branch: &str) -> Result<bool> {
    let ancestor = git_output(main_repo, &["merge-base", "--is-ancestor", branch, "HEAD"])?;
    if ancestor.status.success() {
        return Ok(true);
    }
    let cherry = git_output(main_repo, &["cherry", "HEAD", branch])?;
    if cherry.status.success() {
        let stdout = String::from_utf8_lossy(&cherry.stdout);
        return Ok(!stdout.lines().any(|l| l.starts_with('+')));
    }
    Ok(false)
}

/// Default gc protection: returns a reason if unmerged or uncommitted changes exist.
pub(crate) fn gc_block_reason(main_repo: &Path, session: &Session) -> Option<String> {
    let wt_dir = Path::new(&session.cwd);
    if wt_dir.is_dir() {
        match has_uncommitted(wt_dir) {
            Ok(true) => return Some(tr!("有未 commit 變更")),
            Ok(false) => {}
            Err(e) => return Some(tr!("無法檢查狀態：{e}", e = e)),
        }
    }
    if let Some(branch) = &session.branch {
        // Branch no longer exists (e.g. another session sharing the worktree already deleted it):
        // if directory is also gone, nothing to protect; if directory remains, block conservatively.
        if !branch_exists(main_repo, branch) {
            return wt_dir.exists().then(|| tr!("分支不存在，worktree 仍在"));
        }
        match is_branch_merged(main_repo, branch) {
            Ok(true) => {}
            Ok(false) => return Some(tr!("尚未合併")),
            Err(e) => return Some(tr!("無法檢查合併狀態：{e}", e = e)),
        }
    }
    None
}

/// Removes a session's worktree and corresponding branch; with `force`, discards unmerged/uncommitted changes as well.
pub(crate) fn remove_worktree(main_repo: &Path, session: &Session, force: bool) -> Result<()> {
    let wt_dir = Path::new(&session.cwd);
    if wt_dir.exists() {
        cleanup_provisioned_links(wt_dir);
        let wt = wt_dir.to_string_lossy();
        let mut args = vec!["worktree", "remove"];
        if force {
            args.push("--force");
        }
        args.push(&wt);
        let out = git_output(main_repo, &args)?;
        if !out.status.success() {
            bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
    }
    if let Some(branch) = session
        .branch
        .as_ref()
        .filter(|b| branch_exists(main_repo, b))
    {
        // `git branch -d` rejects cherry-picked branches; use `-D` when patch-equivalence confirms it is merged.
        let force_delete = force || is_branch_merged(main_repo, branch).unwrap_or(false);
        let out = git_output(
            main_repo,
            &["branch", if force_delete { "-D" } else { "-d" }, branch],
        )?;
        if !out.status.success() {
            bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
    }
    Ok(())
}

/// Discards a single hunk (`patch` is `Some`) or the entire file's changes (`patch` is `None`) for a file in `wt_dir`.
pub(crate) fn discard_worktree_change(
    wt_dir: &Path,
    file: &str,
    patch: Option<&str>,
) -> Result<String> {
    if !wt_dir.is_dir() {
        bail!(
            "{}",
            tr!("工作目錄不存在：{cwd}", cwd = format!("{wt_dir:?}"))
        );
    }
    let file = file.trim();
    let rel_path = Path::new(file);
    let is_safe = !file.is_empty()
        && !rel_path.is_absolute()
        && file != ".ertangle"
        && !file.starts_with(".ertangle/")
        && rel_path
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    if !is_safe {
        bail!("{}", tr!("不安全的檔案路徑：{file}", file = file));
    }

    if let Some(patch_str) = patch {
        let mut child = Command::new("git")
            .arg("-C")
            .arg(wt_dir)
            .args(["apply", "-R", "--unidiff-zero", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| tr!("執行 git apply 失敗"))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(patch_str.as_bytes())?;
            if !patch_str.ends_with('\n') {
                stdin.write_all(b"\n")?;
            }
        }
        let out = child
            .wait_with_output()
            .with_context(|| tr!("等待 git apply 失敗"))?;
        if !out.status.success() {
            bail!(
                "{}",
                tr!(
                    "退回 hunk 失敗：{detail}",
                    detail = String::from_utf8_lossy(&out.stderr).trim()
                )
            );
        }
        return Ok(tr!("已退回 {file} 的選取區塊", file = file));
    }

    let untracked = git_output(
        wt_dir,
        &["ls-files", "--others", "--exclude-standard", "--", file],
    )?;
    let is_untracked = String::from_utf8_lossy(&untracked.stdout)
        .lines()
        .any(|l| l.trim() == file);
    if is_untracked {
        let full = wt_dir.join(rel_path);
        if full.exists() {
            fs::remove_file(&full)
                .with_context(|| tr!("刪除未追蹤檔案失敗：{file}", file = file))?;
        }
    } else {
        let out = git_output(wt_dir, &["checkout", "HEAD", "--", file])?;
        if !out.status.success() {
            bail!(
                "{}",
                tr!(
                    "還原檔案失敗：{detail}",
                    detail = String::from_utf8_lossy(&out.stderr).trim()
                )
            );
        }
    }
    Ok(tr!("已還原檔案 {file}", file = file))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(dir)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?} failed");
    }

    #[test]
    fn has_uncommitted_ignores_godot_import_and_uid_only_diffs() {
        let repo = ertangle_test_support::temp_dir("godot_uncommitted");
        fs::write(repo.join("project.godot"), "config_version=5\n").expect("write project.godot");
        fs::write(
            repo.join("地圖.tscn"),
            "[gd_scene load_steps=1 format=3]\n[node name=\"Root\" type=\"Node2D\"]\n",
        )
        .expect("write non-ascii scene");
        fs::write(repo.join("icon.png.import"), "[remap]\n").expect("write import");
        fs::write(repo.join("script.gd.uid"), "uid://abc\n").expect("write uid");
        git(&repo, &["init"]);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);

        // Modified *.import and *.uid (tracked) should be ignored
        fs::write(repo.join("icon.png.import"), "[remap]\nv=2\n").expect("modify import");
        fs::write(repo.join("script.gd.uid"), "uid://def\n").expect("modify uid");
        assert!(!has_uncommitted(&repo).expect("has_uncommitted modified import/uid"));

        // Non-ASCII uid-only diff in 地圖.tscn should be ignored (requires core.quotePath=false -z)
        fs::write(
            repo.join("地圖.tscn"),
            "[gd_scene load_steps=1 format=3 uid=\"uid://xyz\"]\n[node name=\"Root\" type=\"Node2D\" unique_id=12345]\n",
        )
        .expect("write uid-only non-ascii scene");
        assert!(!has_uncommitted(&repo).expect("has_uncommitted non-ascii uid-only"));

        // Untracked (??) *.uid and staged (A) *.import must NOT be ignored
        fs::write(repo.join("new.gd.uid"), "uid://new\n").expect("write new uid");
        assert!(has_uncommitted(&repo).expect("untracked .uid must be pending"));
        assert_eq!(
            pending_uncommitted_paths(&repo).expect("pending"),
            vec!["new.gd.uid".to_string()]
        );

        fs::write(repo.join("new.png.import"), "[remap]\n").expect("write new import");
        git(&repo, &["add", "new.png.import"]);
        let pending = pending_uncommitted_paths(&repo).expect("pending staged");
        assert!(pending.contains(&"new.png.import".to_string()));
        assert!(pending.contains(&"new.gd.uid".to_string()));
        assert!(!pending.contains(&"icon.png.import".to_string()));
        assert!(!pending.contains(&"地圖.tscn".to_string()));

        // Real content change in 地圖.tscn must still count as uncommitted
        fs::write(
            repo.join("地圖.tscn"),
            "[gd_scene load_steps=1 format=3 uid=\"uid://xyz\"]\n[node name=\"Other\" type=\"Node2D\" unique_id=12345]\n",
        )
        .expect("write real change");
        let pending2 = pending_uncommitted_paths(&repo).expect("pending real");
        assert!(pending2.contains(&"地圖.tscn".to_string()));
    }

    #[test]
    fn merge_dry_run_excludes_godot_import_and_uid_only_noise() {
        let main_repo = ertangle_test_support::temp_dir("godot_dry_run_main");
        fs::write(main_repo.join("project.godot"), "config_version=5\n")
            .expect("write project.godot");
        fs::write(
            main_repo.join("地圖.tscn"),
            "[gd_scene load_steps=1 format=3]\n[node name=\"Root\" type=\"Node2D\"]\n",
        )
        .expect("write scene");
        fs::write(main_repo.join("icon.png.import"), "[remap]\n").expect("write import");
        git(&main_repo, &["init"]);
        git(&main_repo, &["add", "."]);
        git(&main_repo, &["commit", "-m", "init"]);

        let wt = ertangle_test_support::temp_dir("godot_dry_run_wt");
        let wt_str = wt.to_string_lossy().into_owned();
        git(
            &main_repo,
            &["worktree", "add", "-b", "ertangle/ses_test", &wt_str],
        );

        fs::write(wt.join("icon.png.import"), "[remap]\nv=2\n").expect("modify import");
        fs::write(
            wt.join("地圖.tscn"),
            "[gd_scene load_steps=1 format=3 uid=\"uid://xyz\"]\n[node name=\"Root\" type=\"Node2D\" unique_id=123]\n",
        )
        .expect("uid-only");
        fs::write(wt.join("new.gd.uid"), "uid://new\n").expect("new uid");

        let session = Session {
            title: None,
            remote_parent: None,
            last_turn_ms: None,
            quota_wait: None,
            quota_streak: None,
            prompt_suggestion: None,
            merged_tip: None,
            scratch: false,
            id: "ses_test".into(),
            label: "worker/test".into(),
            kind: ertangle_core::AgentKind::OpenCode,
            role: ertangle_core::Role::Worker,
            cwd: wt_str,
            branch: Some("ertangle/ses_test".into()),
            repo_root: None,
            parent: None,
            model: None,
            effort: None,
            permission: Default::default(),
            budget_usd: None,
            status: ertangle_core::SessionStatus::Idle,
            created_ms: 0,
            ended_ms: None,
            handed_off_to: None,
            transport: "mock".to_string(),
            native_id: None,
            status_note: None,
            cost: Default::default(),
            context: None,
            over_budget: false,
            limit_hit: None,
            token_limit: None,
            token_limit_manual: false,
            slash_commands: Vec::new(),
            command_info: Vec::new(),
            active_tools: Vec::new(),
            bg_procs: Vec::new(),
            tool_calls: 0,
            channels: Default::default(),
        };

        let report = merge_worktree_strategy(&main_repo, &session, MergeStrategy::Merge, true)
            .expect("dry run");
        assert!(report.contains("new.gd.uid"), "report={report}");
        assert!(!report.contains("icon.png.import"), "report={report}");
        assert!(!report.contains("地圖.tscn"), "report={report}");
    }

    #[test]
    fn gc_and_remove_worktree_accept_cherry_picked_branch_and_block_unmerged() {
        let main_repo = ertangle_test_support::temp_dir("cherry_gc_main");
        fs::write(main_repo.join("README.md"), "init\n").expect("write readme");
        git(&main_repo, &["init"]);
        git(&main_repo, &["add", "."]);
        git(&main_repo, &["commit", "-m", "init"]);

        let make_session = |id: &str, wt: &Path, branch: &str| Session {
            title: None,
            remote_parent: None,
            last_turn_ms: None,
            quota_wait: None,
            quota_streak: None,
            prompt_suggestion: None,
            merged_tip: None,
            scratch: false,
            id: id.into(),
            label: format!("worker/{id}"),
            kind: ertangle_core::AgentKind::OpenCode,
            role: ertangle_core::Role::Worker,
            cwd: wt.to_string_lossy().into_owned(),
            branch: Some(branch.into()),
            repo_root: None,
            parent: None,
            model: None,
            effort: None,
            permission: Default::default(),
            budget_usd: None,
            status: ertangle_core::SessionStatus::Exited,
            created_ms: 0,
            ended_ms: None,
            handed_off_to: None,
            transport: "mock".to_string(),
            native_id: None,
            status_note: None,
            cost: Default::default(),
            context: None,
            over_budget: false,
            limit_hit: None,
            token_limit: None,
            token_limit_manual: false,
            slash_commands: Vec::new(),
            command_info: Vec::new(),
            active_tools: Vec::new(),
            bg_procs: Vec::new(),
            tool_calls: 0,
            channels: Default::default(),
        };

        // 1. Cherry-picked branch: gc_block_reason is None and remove_worktree(..., false) succeeds.
        let wt_cherry = ertangle_test_support::temp_dir("cherry_gc_wt1");
        let wt_cherry_str = wt_cherry.to_string_lossy().into_owned();
        git(
            &main_repo,
            &[
                "worktree",
                "add",
                "-b",
                "ertangle/ses_cherry",
                &wt_cherry_str,
            ],
        );
        fs::write(wt_cherry.join("cherry.txt"), "cherry work\n").expect("write cherry");
        git(&wt_cherry, &["add", "."]);
        git(&wt_cherry, &["commit", "-m", "cherry work"]);
        let sha_out = git_output(&wt_cherry, &["rev-parse", "HEAD"]).expect("rev-parse");
        let sha = String::from_utf8_lossy(&sha_out.stdout).trim().to_string();
        git(&main_repo, &["cherry-pick", &sha]);

        let s_cherry = make_session("ses_cherry", &wt_cherry, "ertangle/ses_cherry");
        assert_eq!(gc_block_reason(&main_repo, &s_cherry), None);
        remove_worktree(&main_repo, &s_cherry, false).expect("remove cherry-picked worktree");
        assert!(!wt_cherry.exists());
        assert!(!branch_exists(&main_repo, "ertangle/ses_cherry"));

        // 2. Truly unmerged branch: gc_block_reason still blocks.
        let wt_unmerged = ertangle_test_support::temp_dir("cherry_gc_wt2");
        let wt_unmerged_str = wt_unmerged.to_string_lossy().into_owned();
        git(
            &main_repo,
            &[
                "worktree",
                "add",
                "-b",
                "ertangle/ses_unmerged",
                &wt_unmerged_str,
            ],
        );
        fs::write(wt_unmerged.join("unmerged.txt"), "unmerged\n").expect("write unmerged");
        git(&wt_unmerged, &["add", "."]);
        git(&wt_unmerged, &["commit", "-m", "unmerged work"]);

        let s_unmerged = make_session("ses_unmerged", &wt_unmerged, "ertangle/ses_unmerged");
        assert!(
            gc_block_reason(&main_repo, &s_unmerged).is_some(),
            "unmerged branch must still be blocked"
        );
    }
}
