//! File references: `@path` syntax, path autocompletion and pasted file paths.

use crate::clipboard_image::percent_decode;
use ertangle_core::Attachment;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tr::tr;

type TtlCache<K> = Mutex<HashMap<K, (Instant, Vec<String>)>>;
static FILE_CACHE: std::sync::OnceLock<TtlCache<PathBuf>> = std::sync::OnceLock::new();
const FILE_CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_FILES: usize = 20_000;

type WalkCacheKey = (PathBuf, bool, bool);
type SearchCacheKey = (PathBuf, String, String, bool, usize);
static WALK_CACHE: std::sync::OnceLock<TtlCache<WalkCacheKey>> = std::sync::OnceLock::new();
static SEARCH_CACHE: std::sync::OnceLock<TtlCache<SearchCacheKey>> = std::sync::OnceLock::new();
const LOCAL_CACHE_TTL: Duration = Duration::from_secs(3);
const MAX_LOCAL_CACHE_ENTRIES: usize = 64;

fn ttl_cache_get<K: Eq + std::hash::Hash>(
    cell: &std::sync::OnceLock<TtlCache<K>>,
    key: &K,
    ttl: Duration,
) -> Option<Vec<String>> {
    let cache = cell.get_or_init(Default::default);
    let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .get(key)
        .filter(|(t, _)| t.elapsed() < ttl)
        .map(|(_, v)| v.clone())
}

fn ttl_cache_insert<K: Eq + std::hash::Hash>(
    cell: &std::sync::OnceLock<TtlCache<K>>,
    key: K,
    val: Vec<String>,
    ttl: Duration,
    max_entries: usize,
) {
    let cache = cell.get_or_init(Default::default);
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= max_entries {
        guard.retain(|_, (t, _)| t.elapsed() < ttl);
        if guard.len() >= max_entries {
            guard.clear();
        }
    }
    guard.insert(key, (Instant::now(), val));
}

/// File list inside the project (paths relative to `root`): prefers `git ls-files` (including untracked, excluding .gitignore);
/// falls back to directory walk when not a git repo (skipping hidden dirs, target, node_modules). Cached for 5 seconds.
pub(crate) fn project_files(root: &Path) -> Vec<String> {
    let cache = FILE_CACHE.get_or_init(Default::default);
    if let Some((t, v)) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(root) {
        if t.elapsed() < FILE_CACHE_TTL {
            return v.clone();
        }
    }
    let mut files: Vec<String> = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-co", "--exclude-standard"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if files.is_empty() {
        walk(root, root, 0, &mut files);
    }
    files.truncate(MAX_FILES);
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(root.to_path_buf(), (Instant::now(), files.clone()));
    files
}

fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
    if depth > 8 || out.len() >= MAX_FILES {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.filter_map(|e| e.ok()) {
        let name = e.file_name().to_string_lossy().to_string();
        let path = e.path();
        if path.is_dir() {
            if !name.starts_with('.') && name != "target" && name != "node_modules" {
                walk(root, &path, depth + 1, out);
            }
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_string_lossy().to_string());
        }
    }
}

/// Fuzzy match score: characters of `query` must appear in `path` in order; bonuses for filename, consecutive, and word-start hits, preferring shorter paths.
/// Returns `None` if no match.
pub(crate) fn fuzzy_score(query: &str, path: &str) -> Option<i64> {
    let q: Vec<char> = query.to_lowercase().chars().collect();
    let trimmed = path.trim_end_matches('/');
    let p: Vec<char> = path.to_lowercase().chars().collect();
    let base_start = trimmed
        .rfind('/')
        .map_or(0, |i| trimmed[..=i].chars().count());
    let base_end = trimmed.chars().count();
    let mut score = 0i64;
    let mut qi = 0usize;
    let mut last: Option<usize> = None;
    for (i, c) in p.iter().enumerate() {
        if qi < q.len() && q.get(qi).is_some_and(|qc| c == qc) {
            score += 10;
            if last == Some(i.wrapping_sub(1)) {
                score += 15; // consecutive
            }
            if i == base_start || (i > 0 && p.get(i - 1).is_some_and(|&prev| "/_-.".contains(prev)))
            {
                score += 20; // word start
            }
            if i >= base_start {
                score += 5; // in filename
            }
            last = Some(i);
            qi += 1;
        }
    }
    if qi < q.len() {
        return None;
    }
    // Large bonus for exact filename / prefix match.
    let base: String = p.get(base_start..base_end).unwrap_or(&[]).iter().collect();
    let ql: String = q.iter().collect();
    let q_base = ql.rsplit('/').next().unwrap_or(&ql);
    if base == ql || (!q_base.is_empty() && base == q_base) {
        score += 200;
    } else if base.starts_with(&ql) || (!q_base.is_empty() && base.starts_with(q_base)) {
        score += 100;
    } else if base.contains(&ql) || (!q_base.is_empty() && base.contains(q_base)) {
        score += 50;
    }
    if ql.contains('/') && trimmed.to_lowercase().contains(&ql) {
        score += 120;
    }
    Some(score - p.len() as i64 / 4)
}

/// List direct children under a directory (directories first with trailing `/`, then files, sorted by name).
fn list_dir_entries(dir: &Path, prefix: &str, show_hidden: bool) -> Vec<String> {
    list_dir_entries_filtered(dir, prefix, show_hidden, false)
}

fn list_dir_entries_filtered(
    dir: &Path,
    prefix: &str,
    show_hidden: bool,
    dirs_only: bool,
) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<(bool, String, String)> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if !show_hidden && (name.starts_with('.') || name == "target" || name == "node_modules")
            {
                return None;
            }
            let is_dir = e.path().is_dir();
            if dirs_only && !is_dir {
                return None;
            }
            let display = format!("{prefix}{name}{}", if is_dir { "/" } else { "" });
            Some((!is_dir, name.to_lowercase(), display))
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    entries.into_iter().map(|(_, _, d)| d).collect()
}

/// Extract all unique directory prefixes (with trailing `/`) from the project file list.
fn project_dirs(files: &[String]) -> Vec<String> {
    let mut dirs = std::collections::BTreeSet::new();
    for f in files {
        let mut idx = 0;
        while let Some(pos) = f[idx..].find('/') {
            let end = idx + pos + 1;
            dirs.insert(f[..end].to_string());
            idx = end;
        }
    }
    dirs.into_iter().collect()
}

const MAX_LOCAL_SCAN: usize = 1_500;
const MAX_LOCAL_DEPTH: usize = 5;
const MAX_BRANCHES: usize = 10;

/// Sort by descending score, ascending path length, then lexicographically, deduplicate, and take the top `limit`.
fn sort_and_take(mut scored: Vec<(i64, String)>, limit: usize) -> Vec<String> {
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(a.1.len().cmp(&b.1.len()))
            .then(a.1.cmp(&b.1))
    });
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (_, path) in scored {
        if seen.insert(path.clone()) {
            out.push(path);
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_dir())
}

/// Parse an anchored path query (`~`, `~/...`, `/...`, `..`, `../...`) into
/// `(anchor_fs_path, anchor_display_prefix, remaining_query)`.
fn parse_anchor(root: &Path, query: &str) -> Option<(PathBuf, String, String)> {
    if query == "~" {
        return home_dir().map(|h| (h, "~/".to_string(), String::new()));
    }
    if let Some(rest) = query.strip_prefix("~/") {
        return home_dir().map(|h| (h, "~/".to_string(), rest.to_string()));
    }
    if let Some(rest) = query.strip_prefix('/') {
        return Some((PathBuf::from("/"), "/".to_string(), rest.to_string()));
    }
    if query == ".." || query.starts_with("../") {
        let mut cur = root.to_path_buf();
        let mut disp = String::new();
        let mut rem = query;
        while rem == ".." || rem.starts_with("../") {
            cur = cur.parent().map(Path::to_path_buf).unwrap_or(cur);
            disp.push_str("../");
            rem = rem.strip_prefix("../").unwrap_or("");
        }
        return Some((cur, disp, rem.to_string()));
    }
    None
}

/// Advance `path` and `display` through any leading `seg/` components of `rest` that exist as directories.
fn advance_existing_prefix(
    mut path: PathBuf,
    mut display: String,
    mut rest: String,
) -> (PathBuf, String, String) {
    while let Some(slash) = rest.find('/') {
        let seg = rest.get(..slash).unwrap_or("");
        let after = rest.get(slash + 1..).unwrap_or("").to_string();
        if seg.is_empty() {
            rest = after;
            continue;
        }
        let next = path.join(seg);
        if next.is_dir() {
            path = next;
            display.push_str(seg);
            display.push('/');
            rest = after;
        } else {
            break;
        }
    }
    (path, display, rest)
}

/// Bounded BFS walk from `root` collecting relative paths (directories end with `/`), cached briefly for repeated keystrokes.
fn walk_bounded(
    root: &Path,
    show_hidden: bool,
    dirs_only: bool,
    max_depth: usize,
    max_entries: usize,
) -> Vec<String> {
    let key = (root.to_path_buf(), show_hidden, dirs_only);
    if let Some(cached) = ttl_cache_get(&WALK_CACHE, &key, LOCAL_CACHE_TTL) {
        return cached;
    }
    let mut out = Vec::new();
    let mut queue = std::collections::VecDeque::new();
    queue.push_back((root.to_path_buf(), String::new(), 0usize));
    while let Some((dir, prefix, depth)) = queue.pop_front() {
        if out.len() >= max_entries || depth >= max_depth {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<(bool, String, PathBuf)> = rd
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                if !show_hidden
                    && (name.starts_with('.') || name == "target" || name == "node_modules")
                {
                    return None;
                }
                let p = e.path();
                let is_dir = p.is_dir();
                Some((is_dir, name, p))
            })
            .collect();
        children.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        for (is_dir, name, p) in children {
            if out.len() >= max_entries {
                break;
            }
            let rel = format!("{prefix}{name}{}", if is_dir { "/" } else { "" });
            if is_dir {
                out.push(rel.clone());
                if depth + 1 < max_depth {
                    queue.push_back((p, rel, depth + 1));
                }
            } else if !dirs_only {
                out.push(rel);
            }
        }
    }
    ttl_cache_insert(
        &WALK_CACHE,
        key,
        out.clone(),
        LOCAL_CACHE_TTL,
        MAX_LOCAL_CACHE_ENTRIES,
    );
    out
}

/// Collect relative candidate paths inside `dir` (reusing `project_files` for git repos when searching files).
fn collect_subtree_entries(dir: &Path, show_hidden: bool, dirs_only: bool) -> Vec<String> {
    if !dirs_only && dir.join(".git").exists() {
        let files = project_files(dir);
        if !files.is_empty() {
            let dirs = project_dirs(&files);
            return files.into_iter().chain(dirs).collect();
        }
    }
    walk_bounded(dir, show_hidden, dirs_only, MAX_LOCAL_DEPTH, MAX_LOCAL_SCAN)
}

/// Search files or directories starting from an existing `anchor_path` with `anchor_display` prefix.
/// Results are cached for [`LOCAL_CACHE_TTL`] so repeated draw/keystroke queries avoid redundant disk I/O.
fn search_from_anchor(
    anchor_path: &Path,
    anchor_display: &str,
    rest: &str,
    dirs_only: bool,
    limit: usize,
) -> Vec<String> {
    let key = (
        anchor_path.to_path_buf(),
        anchor_display.to_string(),
        rest.to_string(),
        dirs_only,
        limit,
    );
    if let Some(cached) = ttl_cache_get(&SEARCH_CACHE, &key, LOCAL_CACHE_TTL) {
        return cached;
    }
    let out = search_from_anchor_uncached(anchor_path, anchor_display, rest, dirs_only, limit);
    ttl_cache_insert(
        &SEARCH_CACHE,
        key,
        out.clone(),
        LOCAL_CACHE_TTL,
        MAX_LOCAL_CACHE_ENTRIES,
    );
    out
}

fn search_from_anchor_uncached(
    anchor_path: &Path,
    anchor_display: &str,
    rest: &str,
    dirs_only: bool,
    limit: usize,
) -> Vec<String> {
    let (cur_path, cur_display, rem) = advance_existing_prefix(
        anchor_path.to_path_buf(),
        anchor_display.to_string(),
        rest.to_string(),
    );
    if rem.is_empty() {
        return list_dir_entries_filtered(&cur_path, &cur_display, false, dirs_only)
            .into_iter()
            .take(limit)
            .collect();
    }
    let show_hidden = rem.split('/').any(|s| s.starts_with('.'));
    let trailing_slash = rem.ends_with('/');
    let segs: Vec<&str> = rem.split('/').filter(|s| !s.is_empty()).collect();
    if segs.is_empty() {
        return list_dir_entries_filtered(&cur_path, &cur_display, show_hidden, dirs_only)
            .into_iter()
            .take(limit)
            .collect();
    }

    // Single-segment query under an existing directory: score direct children first,
    // and also search inside non-root/non-home project subtrees so e.g. `~/Development/ertangle/attach` finds `src/attach.rs`.
    if segs.len() == 1 && !trailing_slash {
        let seg = segs.first().copied().unwrap_or("");
        let mut scored: Vec<(i64, String)> =
            list_dir_entries_filtered(&cur_path, &cur_display, seg.starts_with('.'), dirs_only)
                .into_iter()
                .filter_map(|e| {
                    let tail = e.get(cur_display.len()..).unwrap_or(&e);
                    fuzzy_score(seg, tail).map(|s| (s + 20, e))
                })
                .collect();
        let is_broad_root =
            cur_path == Path::new("/") || home_dir().as_deref() == Some(cur_path.as_path());
        if !is_broad_root && (!dirs_only || scored.is_empty()) {
            for rel in collect_subtree_entries(&cur_path, seg.starts_with('.'), dirs_only) {
                if let Some(s) = fuzzy_score(seg, &rel) {
                    scored.push((s, format!("{cur_display}{rel}")));
                }
            }
        }
        return sort_and_take(scored, limit);
    }

    // Multi-segment (or trailing-slash) query: segment-guided directory matching first.
    let dir_seg_count = if trailing_slash {
        segs.len()
    } else {
        segs.len().saturating_sub(1)
    };
    let mut frontier = vec![(cur_path.clone(), cur_display.clone())];
    let mut matched_segs = 0usize;
    for &seg in segs.get(..dir_seg_count).unwrap_or(&[]) {
        let mut next_scored: Vec<(i64, PathBuf, String)> = Vec::new();
        for (dir, disp) in &frontier {
            let Ok(rd) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in rd.filter_map(|e| e.ok()) {
                let name = entry.file_name().to_string_lossy().to_string();
                if !seg.starts_with('.')
                    && (name.starts_with('.') || name == "target" || name == "node_modules")
                {
                    continue;
                }
                let p = entry.path();
                if !p.is_dir() {
                    continue;
                }
                if let Some(s) = fuzzy_score(seg, &name) {
                    next_scored.push((s, p, format!("{disp}{name}/")));
                }
            }
        }
        if next_scored.is_empty() {
            break;
        }
        next_scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.2.len().cmp(&b.2.len())));
        frontier = next_scored
            .into_iter()
            .take(MAX_BRANCHES)
            .map(|(_, p, d)| (p, d))
            .collect();
        matched_segs += 1;
    }

    let mut scored: Vec<(i64, String)> = Vec::new();
    if matched_segs == dir_seg_count {
        if trailing_slash {
            for (dir, disp) in &frontier {
                for entry in list_dir_entries_filtered(dir, disp, show_hidden, dirs_only) {
                    let tail = entry.get(cur_display.len()..).unwrap_or(&entry);
                    let score = fuzzy_score(&rem, tail).unwrap_or(0);
                    scored.push((score, entry));
                }
            }
        } else if let Some(&last_seg) = segs.last() {
            for (dir, disp) in &frontier {
                let mut direct_hits = 0usize;
                for entry in
                    list_dir_entries_filtered(dir, disp, last_seg.starts_with('.'), dirs_only)
                {
                    let tail = entry.get(disp.len()..).unwrap_or(&entry);
                    if let Some(s) = fuzzy_score(last_seg, tail) {
                        scored.push((s + 20, entry));
                        direct_hits += 1;
                    }
                }
                if !dirs_only || direct_hits == 0 {
                    for rel in collect_subtree_entries(dir, last_seg.starts_with('.'), dirs_only) {
                        if let Some(s) = fuzzy_score(last_seg, &rel) {
                            scored.push((s, format!("{disp}{rel}")));
                        }
                    }
                }
            }
        }
    } else {
        // An intermediate segment was skipped (e.g. `ertangle/tui/att` skipping `crates/`):
        // search inside the deepest matched frontier directories using the remaining segments.
        let rem_from_frontier = segs.get(matched_segs..).unwrap_or(&[]).join("/");
        for (dir, disp) in &frontier {
            for rel in collect_subtree_entries(dir, show_hidden, dirs_only) {
                if let Some(s) = fuzzy_score(&rem_from_frontier, &rel) {
                    scored.push((s, format!("{disp}{rel}")));
                }
            }
        }
    }

    // Fallback: bounded BFS from `cur_path` if nothing matched yet.
    if scored.is_empty() {
        for rel in walk_bounded(
            &cur_path,
            show_hidden,
            dirs_only,
            MAX_LOCAL_DEPTH,
            MAX_LOCAL_SCAN,
        ) {
            if let Some(s) = fuzzy_score(&rem, &rel) {
                scored.push((s, format!("{cur_display}{rel}")));
            }
        }
    }
    sort_and_take(scored, limit)
}

/// Directory suggestions for the folder picker: supports relative paths (`crates/tui`),
/// `~/...`, `/...`, and `../...`, returning `(display_label, resolved_or_relative_value)` pairs.
pub(crate) fn directory_suggestions(
    root: &Path,
    query: &str,
    limit: usize,
) -> Vec<(String, String)> {
    let q = query.trim();
    if let Some((anchor_path, anchor_display, rest)) = parse_anchor(root, q) {
        return search_from_anchor(&anchor_path, &anchor_display, &rest, true, limit)
            .into_iter()
            .map(|disp| {
                let resolved = if disp.starts_with('/') {
                    disp.clone()
                } else if let Some(rest) = disp.strip_prefix("~/") {
                    home_dir()
                        .map(|h| h.join(rest).to_string_lossy().to_string())
                        .unwrap_or_else(|| disp.clone())
                } else {
                    root.join(&disp).to_string_lossy().to_string()
                };
                (disp, resolved)
            })
            .collect();
    }
    let rel_q = q.strip_prefix("./").unwrap_or(q);
    search_from_anchor(root, "", rel_q, true, limit)
        .into_iter()
        .map(|rel| (rel.clone(), rel))
        .collect()
}

/// Project file browsing and fuzzy search:
/// * When `query` is empty or ends with `/` (existing dir), list directories and files under that directory (directories first).
/// * When `query` starts with `/`, `~`, or `..`, search local paths from the deepest existing ancestor.
/// * Otherwise, fuzzy-match across all project directories and files, returning the top `limit` by score.
pub(crate) fn suggestions(root: &Path, query: &str, limit: usize) -> Vec<String> {
    if query.is_empty() {
        return list_dir_entries(root, "", false)
            .into_iter()
            .take(limit)
            .collect();
    }
    if let Some((anchor_path, anchor_display, rest)) = parse_anchor(root, query) {
        return search_from_anchor(&anchor_path, &anchor_display, &rest, false, limit);
    }
    let rel_q = query.strip_prefix("./").unwrap_or(query);
    if rel_q.is_empty() {
        return list_dir_entries(root, "", false)
            .into_iter()
            .take(limit)
            .collect();
    }
    if rel_q.ends_with('/') {
        let sub = root.join(rel_q);
        if sub.is_dir() {
            return list_dir_entries(&sub, rel_q, false)
                .into_iter()
                .take(limit)
                .collect();
        }
    }
    let files = project_files(root);
    let dirs = project_dirs(&files);
    let scored = files
        .into_iter()
        .chain(dirs)
        .filter_map(|f| fuzzy_score(rel_q, &f).map(|s| (s, f)))
        .collect();
    sort_and_take(scored, limit)
}

/// `@token` currently being typed before the cursor: returns `(char_index_of_at, content_without_at)`.
/// Supports unclosed quoted paths `@"dir with spaces/...`; returns `None` for already-closed quoted tokens.
pub(crate) fn current_at_token(input: &str, cursor: usize) -> Option<(usize, String)> {
    let chars: Vec<char> = input.chars().collect();
    let cur = cursor.min(chars.len());
    // First check whether the cursor is inside an unclosed `@"..."` path.
    let before = chars.get(..cur).unwrap_or(&[]);
    if let Some(q_idx) = before.iter().rposition(|&c| c == '"') {
        if q_idx >= 1
            && before.get(q_idx - 1) == Some(&'@')
            && (q_idx == 1 || before.get(q_idx - 2).is_some_and(|c| c.is_whitespace()))
        {
            let tok: String = before.get(q_idx + 1..).unwrap_or(&[]).iter().collect();
            return Some((q_idx - 1, tok));
        }
        // If another `"` closes after `@"`, the quoted path is complete and should not trigger unclosed search.
    }
    let mut i = cur;
    while i > 0 && chars.get(i - 1).is_some_and(|c| !c.is_whitespace()) {
        i -= 1;
    }
    if i < cur && chars.get(i) == Some(&'@') {
        let tok: String = chars.get(i + 1..cur).unwrap_or(&[]).iter().collect();
        return (!tok.starts_with('"')).then_some((i, tok));
    }
    None
}

/// Search root: working directory of the currently selected session, otherwise TUI's current directory.
pub(crate) fn search_root(session_cwd: Option<&str>) -> PathBuf {
    session_cwd
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Find the file matching `@name` in the project: direct path exists, or unique file ending with `/name`.
pub(crate) fn find_in_project(root: &Path, token: &str) -> Option<PathBuf> {
    let direct = root.join(token);
    if direct.is_file() {
        return Some(direct);
    }
    let suffix = format!("/{}", token.trim_start_matches("./"));
    let hits: Vec<String> = project_files(root)
        .into_iter()
        .filter(|f| *f == token || f.ends_with(&suffix))
        .collect();
    (hits.len() == 1).then(|| root.join(hits.first().map_or("", |s| s.as_str())))
}

/// Expand `~` and resolve relative to current directory.
fn resolve(token: &str) -> PathBuf {
    if let Some(rest) = token.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(token)
}

/// Paths `token` may mean, best first: a relative one belongs to the project at `root`, and only
/// then to the directory the TUI was started in, which may be another project.
fn candidates(token: &str, root: &Path) -> impl Iterator<Item = PathBuf> {
    let is_relative = !token.starts_with('/') && !token.starts_with('~');
    let in_root = is_relative.then(|| root.join(token));
    in_root.into_iter().chain([resolve(token)])
}

/// Resolve an `@` token (without `@`) to an existing file; tries stripping trailing punctuation.
fn existing_file(token: &str, root: &Path) -> Option<(PathBuf, usize)> {
    let mut t = token;
    loop {
        if !t.is_empty() {
            if let Some(p) = candidates(t, root).find(|p| p.is_file()) {
                return Some((p, t.len()));
            }
            // Search in project: relative to session cwd, or a unique file ending with this name.
            if !t.starts_with('/') && !t.starts_with('~') {
                if let Some(found) = find_in_project(root, t) {
                    return Some((found, t.len()));
                }
            }
        }
        match t.chars().last() {
            Some(c) if ",.;:)]}!?\"'".contains(c) => t = &t[..t.len() - c.len_utf8()],
            _ => return None,
        }
    }
}

/// Find the start of the last whitespace-delimited token before the cursor (supports `@"path with spaces"`).
fn token_len(s: &str) -> (String, usize) {
    if let Some(rest) = s.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return (rest[..end].to_string(), end + 2);
        }
    }
    // Both whitespace and full-width punctuation terminate a token (common in CJK sentences after `@a.png`).
    let end = s
        .find(|c: char| c.is_whitespace() || "，。、；：！？()「」『』【】《》".contains(c))
        .unwrap_or(s.len());
    (s[..end].to_string(), end)
}

/// Resolve an `@` token (without `@`) to an existing directory, directly (absolute / `~`) or
/// relative to `root`; tries stripping trailing punctuation.
fn existing_dir(token: &str, root: &Path) -> Option<(PathBuf, usize)> {
    let mut t = token;
    loop {
        // `@.` and `@...` are punctuation, not the current or parent directory.
        if t.contains(|c| c != '.') {
            if let Some(p) = candidates(t, root).find(|p| p.is_dir()) {
                return Some((p, t.len()));
            }
        }
        match t.chars().last() {
            Some(c) if ",.;:)]}!?\"'".contains(c) => t = &t[..t.len() - c.len_utf8()],
            _ => return None,
        }
    }
}

/// Whether the prompt's first token is `@existing_file_or_dir` (to distinguish from `@peer` messages).
pub(crate) fn leads_with_file(text: &str, root: &Path) -> bool {
    let t = text.trim_start();
    let Some(rest) = t.strip_prefix('@') else {
        return false;
    };
    let (tok, _) = token_len(rest);
    existing_file(&tok, root).is_some() || existing_dir(&tok, root).is_some()
}

/// An `@` token (without `@`) as typed in a prompt.
struct RefToken {
    text: String,
    /// Bytes the token takes after `@`, including quotes.
    len: usize,
    quoted: bool,
}

impl RefToken {
    /// The existing file this token names, and how many bytes of the token name it.
    fn file(&self, root: &Path) -> Option<(PathBuf, usize)> {
        if !self.quoted {
            return existing_file(&self.text, root);
        }
        candidates(&self.text, root)
            .find(|p| p.is_file())
            .or_else(|| find_in_project(root, &self.text))
            .map(|p| (p, self.len))
    }

    /// Like [`Self::file`], for a directory.
    fn dir(&self, root: &Path) -> Option<(PathBuf, usize)> {
        let (path, used) = existing_dir(&self.text, root)?;
        Some((path, if self.quoted { self.len } else { used }))
    }
}

/// Replace every `@reference` in `text` that `find` resolves with what `replace` returns for its
/// path and the text after it. `find` also returns how many bytes after `@` the reference takes. Other text, including
/// an `@xxx` that is not found, is kept as-is.
fn replace_refs<E>(
    text: &str,
    find: impl Fn(&RefToken) -> Option<(PathBuf, usize)>,
    mut replace: impl FnMut(&Path, &str) -> Result<String, E>,
) -> Result<String, E> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut at_token_start = true;
    while let Some(c) = rest.chars().next() {
        if c == '@' && at_token_start {
            let after = &rest[1..];
            let (tok, len) = token_len(after);
            let token = RefToken {
                text: tok,
                len,
                quoted: after.starts_with('"'),
            };
            if let Some((path, consumed)) = find(&token) {
                rest = &after[consumed..];
                out.push_str(&replace(&path, rest)?);
                at_token_start = false;
                continue;
            }
        }
        at_token_start = c.is_whitespace();
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    Ok(out)
}

/// Extract `@file` references in text into attachments, replacing the token with the filename. Non-existent `@xxx` is kept as-is.
/// Returns an error message if reading an attachment fails (e.g. image too large).
pub(crate) fn extract_attachments(
    text: &str,
    root: &Path,
) -> Result<(String, Vec<Attachment>), String> {
    let mut atts: Vec<Attachment> = Vec::new();
    let out = replace_refs(
        text,
        |t| t.file(root),
        |path, _| {
            let att = Attachment::load(path)?;
            let name = att.name.clone();
            if !atts.iter().any(|a| a.path == att.path) {
                atts.push(att);
            }
            Ok::<_, String>(name)
        },
    )?;
    if let Some(first) = atts.first_mut() {
        first.raw_prompt = Some(text.to_string());
    }
    Ok((out, atts))
}

/// What [`extract_attachments`] makes of `text`, without reading the files: the text as sent and
/// the names of its attachments.
pub(crate) fn sent_form(text: &str, root: &Path) -> (String, Vec<String>) {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut names = Vec::new();
    let sent = replace_refs(
        text,
        |t| t.file(root),
        |path, _| {
            let name = path
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().to_string());
            let file = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            if !files.contains(&file) {
                files.push(file);
                names.push(name.clone());
            }
            Ok::<_, std::convert::Infallible>(name)
        },
    );
    match sent {
        Ok(sent) => (sent, names),
        Err(never) => match never {},
    }
}

/// `text` with every `@file` and `@directory` reference made absolute, so that it means the same
/// in a session of another project. Directories are sent as text rather than attached, so they
/// are only resolved when the project itself is on this machine (`is_project_here`).
pub(crate) fn absolute_refs(text: &str, root: &Path, is_project_here: bool) -> String {
    let out = replace_refs(
        text,
        |t| {
            t.file(root)
                .or_else(|| is_project_here.then(|| t.dir(root)).flatten())
        },
        |path, after| {
            let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
            Ok::<_, std::convert::Infallible>(quoted_ref(&path.to_string_lossy(), after))
        },
    );
    match out {
        Ok(out) => out,
        Err(never) => match never {},
    }
}

/// Whether `text` still has an `@some/path` relative to the project it was typed in.
pub(crate) fn has_relative_path_ref(text: &str) -> bool {
    text.split_whitespace()
        .filter_map(|t| t.strip_prefix('@'))
        .map(|t| t.trim_start_matches('"'))
        .any(|t| t.contains('/') && !t.starts_with(['/', '~']))
}

/// `@path` before the text `after`, quoted when the path would otherwise end early or run into
/// that text (see [`token_len`]).
fn quoted_ref(path: &str, after: &str) -> String {
    let with_next: String = path.chars().chain(after.chars().next()).collect();
    if token_len(&with_next).1 != path.len() {
        format!("@\"{path}\"")
    } else {
        format!("@{path}")
    }
}

/// Path autocompletion: returns matching full path strings (directories have trailing `/`).
pub(crate) fn complete_path(prefix: &str) -> Vec<String> {
    let (dir_part, name_part) = match prefix.rfind('/') {
        Some(i) => (&prefix[..=i], &prefix[i + 1..]),
        None => ("", prefix),
    };
    let dir = if dir_part.is_empty() {
        PathBuf::from(".")
    } else {
        resolve(dir_part)
    };
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if !name.starts_with(name_part)
                || (name.starts_with('.') && !name_part.starts_with('.'))
            {
                return None;
            }
            let is_dir = e.path().is_dir();
            Some(format!("{dir_part}{name}{}", if is_dir { "/" } else { "" }))
        })
        .collect();
    out.sort();
    out
}

/// Longest common prefix of all candidates.
pub(crate) fn common_prefix(items: &[String]) -> String {
    let Some(first) = items.first() else {
        return String::new();
    };
    let mut len = first.len();
    for s in items {
        len = len.min(
            first
                .bytes()
                .zip(s.bytes())
                .take_while(|(a, b)| a == b)
                .count(),
        );
    }
    while !first.is_char_boundary(len) {
        len -= 1;
    }
    first[..len].to_string()
}

/// If pasted text is an existing file path (common when dragging files into terminal: may be quoted or `file://`),
/// return the corresponding `@path` form.
pub(crate) fn pasted_file_ref(pasted: &str) -> Option<String> {
    let mut t = pasted.trim().trim_matches(['\'', '"']).to_string();
    if let Some(p) = t.strip_prefix("file://") {
        t = percent_decode(p);
    }
    t = t.replace("\\ ", " ");
    if t.is_empty() || t.contains('\n') || !resolve(&t).is_file() {
        return None;
    }
    Some(file_ref(&t))
}

/// Format a path as an `@path` attachment reference followed by a space, quoting when needed.
pub(crate) fn file_ref(path: &str) -> String {
    if path.contains(char::is_whitespace) {
        format!("@\"{path}\" ")
    } else {
        format!("@{path} ")
    }
}
