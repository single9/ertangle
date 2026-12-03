//! File/image references: `@path` syntax, path autocompletion, pasted file paths, clipboard images.

use ertangle_core::Attachment;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tr::tr;

type FileCache = Mutex<HashMap<PathBuf, (Instant, Vec<String>)>>;
static FILE_CACHE: std::sync::OnceLock<FileCache> = std::sync::OnceLock::new();
const FILE_CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_FILES: usize = 20_000;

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
    if base == ql {
        score += 200;
    } else if base.starts_with(&ql) {
        score += 100;
    } else if base.contains(&ql) {
        score += 50;
    }
    Some(score - p.len() as i64 / 4)
}

/// List direct children under a directory (directories first with trailing `/`, then files, sorted by name).
fn list_dir_entries(dir: &Path, prefix: &str, show_hidden: bool) -> Vec<String> {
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

/// Sort by descending score, ascending path length, then lexicographically, and take the top `limit`.
fn sort_and_take(mut scored: Vec<(i64, String)>, limit: usize) -> Vec<String> {
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(a.1.len().cmp(&b.1.len()))
            .then(a.1.cmp(&b.1))
    });
    scored.into_iter().take(limit).map(|(_, f)| f).collect()
}

/// Browse local absolute paths (`/`) or home paths (`~` / `~/`), fuzzy-filtering by the trailing name.
fn local_path_suggestions(query: &str, limit: usize) -> Vec<String> {
    if query == "~" {
        return list_dir_entries(&resolve("~/"), "~/", false)
            .into_iter()
            .take(limit)
            .collect();
    }
    let (dir_part, name_part) = match query.rfind('/') {
        Some(i) => (&query[..=i], &query[i + 1..]),
        None => ("", query),
    };
    let entries = list_dir_entries(&resolve(dir_part), dir_part, name_part.starts_with('.'));
    if name_part.is_empty() {
        return entries.into_iter().take(limit).collect();
    }
    let scored = entries
        .into_iter()
        .filter_map(|e| {
            let tail = e.get(dir_part.len()..).unwrap_or(&e);
            fuzzy_score(name_part, tail).map(|s| (s, e))
        })
        .collect();
    sort_and_take(scored, limit)
}

/// Project file browsing and fuzzy search:
/// * When `query` is empty or ends with `/`, list directories and files under that directory (directories first).
/// * When `query` starts with `/` or `~`, browse local paths and fuzzy-filter by trailing name.
/// * Otherwise, fuzzy-match across all project directories and files, returning the top `limit` by score.
pub(crate) fn suggestions(root: &Path, query: &str, limit: usize) -> Vec<String> {
    if query.is_empty() {
        return list_dir_entries(root, "", false)
            .into_iter()
            .take(limit)
            .collect();
    }
    if query == "~" || query.starts_with('/') || query.starts_with("~/") {
        return local_path_suggestions(query, limit);
    }
    if query.ends_with('/') {
        let sub = root.join(query);
        if sub.is_dir() {
            return list_dir_entries(&sub, query, false)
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
        .filter_map(|f| fuzzy_score(query, &f).map(|s| (s, f)))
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

/// Resolve an `@` token (without `@`) to an existing file; tries stripping trailing punctuation.
fn existing_file(token: &str, root: &Path) -> Option<(PathBuf, usize)> {
    let mut t = token;
    loop {
        if !t.is_empty() {
            let p = resolve(t);
            if p.is_file() {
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

/// Returns `true` if `token` (after trimming trailing punctuation) resolves to an existing
/// directory either directly (absolute / `~`) or relative to `root`.
fn existing_dir(token: &str, root: &Path) -> bool {
    let mut t = token;
    loop {
        if !t.is_empty() {
            let p = resolve(t);
            if p.is_dir() {
                return true;
            }
            if !t.starts_with('/') && !t.starts_with('~') && root.join(t).is_dir() {
                return true;
            }
        }
        match t.chars().last() {
            Some(c) if ",.;:)]}!?\"'".contains(c) => t = &t[..t.len() - c.len_utf8()],
            _ => return false,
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
    existing_file(&tok, root).is_some() || existing_dir(&tok, root)
}

/// Extract `@file` references in text into attachments, replacing the token with the filename. Non-existent `@xxx` is kept as-is.
/// Returns an error message if reading an attachment fails (e.g. image too large).
pub(crate) fn extract_attachments(
    text: &str,
    root: &Path,
) -> Result<(String, Vec<Attachment>), String> {
    let mut out = String::with_capacity(text.len());
    let mut atts: Vec<Attachment> = Vec::new();
    let mut rest = text;
    let mut at_token_start = true;
    while let Some(c) = rest.chars().next() {
        if c == '@' && at_token_start {
            let (tok, used) = token_len(&rest[1..]);
            let quoted = rest[1..].starts_with('"');
            let found = if quoted {
                let p = resolve(&tok);
                let p = if p.is_file() {
                    Some(p)
                } else {
                    find_in_project(root, &tok)
                };
                p.map(|p| (p, used))
            } else {
                existing_file(&tok, root)
            };
            if let Some((path, consumed)) = found {
                let att = Attachment::load(&path)?;
                out.push_str(&att.name);
                if !atts.iter().any(|a| a.path == att.path) {
                    atts.push(att);
                }
                rest = &rest[1 + consumed..];
                at_token_start = false;
                continue;
            }
        }
        at_token_start = c.is_whitespace();
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    if let Some(first) = atts.first_mut() {
        first.raw_prompt = Some(text.to_string());
    }
    Ok((out, atts))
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

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b.get(i) == Some(&b'%') && i + 2 < b.len() {
            if let Some(sub) = s.get(i + 1..i + 3) {
                if let Ok(v) = u8::from_str_radix(sub, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
        }
        if let Some(&byte) = b.get(i) {
            out.push(byte);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Detect a supported image format from its magic bytes and return the matching file extension.
pub(crate) fn image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()) {
        Some("webp")
    } else {
        None
    }
}

/// Return the first `file://` entry of a `text/uri-list` payload that points to an existing local image.
pub(crate) fn uri_list_image(list: &str) -> Option<PathBuf> {
    list.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("file://"))
        // Only an empty or `localhost` authority refers to this machine.
        .map(|l| l.strip_prefix("localhost").unwrap_or(l))
        .filter(|l| l.starts_with('/'))
        .map(|l| PathBuf::from(percent_decode(l)))
        .find(|p| is_image_file(p))
}

fn is_image_file(path: &Path) -> bool {
    use std::io::Read;
    // `is_file` first: opening a FIFO would block the UI.
    if !path.is_file() {
        return false;
    }
    let mut head = Vec::with_capacity(12);
    std::fs::File::open(path)
        .and_then(|f| f.take(12).read_to_end(&mut head))
        .is_ok()
        && image_ext(&head).is_some()
}

/// Directory for temporary clipboard images: `XDG_RUNTIME_DIR` when usable, else the system temp dir.
fn clip_base_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir)
}

fn clip_path(base_dir: &Path, ext: &str) -> PathBuf {
    base_dir.join(format!("ertangle-{}.{ext}", ertangle_core::new_id("clip")))
}

/// Create a new file readable only by the current user; fails if the path already exists.
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Save image bytes under `base_dir`, choosing the extension from the content.
/// Returns `Ok(None)` when the bytes are not a supported image.
pub(crate) fn save_image(base_dir: &Path, bytes: &[u8]) -> Result<Option<PathBuf>, String> {
    use std::io::Write;
    let Some(ext) = image_ext(bytes) else {
        return Ok(None);
    };
    let path = clip_path(base_dir, ext);
    create_private(&path)
        .and_then(|mut f| f.write_all(bytes))
        .map_err(|e| tr!("寫入暫存圖片失敗：{e}", e = e))?;
    Ok(Some(path))
}

/// Linux clipboard lookup. `fetch` runs a clipboard tool and returns its stdout on success.
pub(crate) fn linux_clipboard_image(
    base_dir: &Path,
    fetch: impl Fn(&str, &[&str]) -> Option<Vec<u8>>,
) -> Result<Option<PathBuf>, String> {
    const TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "text/uri-list"];
    for mime in TYPES {
        let attempts: [(&str, &[&str]); 2] = [
            ("wl-paste", &["--type", mime]),
            ("xclip", &["-selection", "clipboard", "-t", mime, "-o"]),
        ];
        for (bin, args) in attempts {
            let Some(out) = fetch(bin, args) else {
                continue;
            };
            let found = if mime == "text/uri-list" {
                uri_list_image(&String::from_utf8_lossy(&out))
            } else {
                save_image(base_dir, &out)?
            };
            if found.is_some() {
                return Ok(found);
            }
        }
    }
    Ok(None)
}

fn command_stdout(bin: &str, args: &[&str]) -> Option<Vec<u8>> {
    let out = std::process::Command::new(bin)
        .args(args)
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

/// Run a helper that writes the clipboard image into a pre-created private file.
/// The file is removed unless it ends up holding a supported image.
fn capture_to_file(
    base_dir: &Path,
    ext: &str,
    run: impl FnOnce(&Path) -> bool,
) -> Result<Option<PathBuf>, String> {
    let path = clip_path(base_dir, ext);
    create_private(&path).map_err(|e| tr!("寫入暫存圖片失敗：{e}", e = e))?;
    let ok = run(&path) && is_image_file(&path);
    // Helpers that replace the file atomically would drop the original mode.
    #[cfg(unix)]
    let ok = ok && {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).is_ok()
    };
    if ok {
        return Ok(Some(path));
    }
    // Best-effort cleanup: a leftover empty temp file is harmless.
    let _ = std::fs::remove_file(&path);
    Ok(None)
}

/// macOS clipboard lookup: `pngpaste` when installed, otherwise the built-in `osascript`.
fn macos_clipboard_image(base_dir: &Path) -> Result<Option<PathBuf>, String> {
    let found = capture_to_file(base_dir, "png", |p| {
        run_quiet(std::process::Command::new("pngpaste").arg(p))
    })?;
    if found.is_some() {
        return Ok(found);
    }
    for (class, ext) in [("«class PNGf»", "png"), ("JPEG picture", "jpg")] {
        let read = format!("set d to the clipboard as {class}");
        let script = [
            "on run argv",
            read.as_str(),
            "set f to open for access (POSIX file (item 1 of argv)) with write permission",
            "set eof f to 0",
            "write d to f",
            "close access f",
            "end run",
        ];
        let found = capture_to_file(base_dir, ext, |p| {
            let mut cmd = std::process::Command::new("osascript");
            for line in script {
                cmd.args(["-e", line]);
            }
            // The path is passed as an argument so it is never interpreted as script source.
            run_quiet(cmd.arg(p))
        })?;
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

fn run_quiet(cmd: &mut std::process::Command) -> bool {
    cmd.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Grab an image from the system clipboard and return a local path to it
/// (a private temp file, or the original file when the clipboard holds a `file://` URI).
pub(crate) fn clipboard_image() -> Result<PathBuf, String> {
    let base_dir = clip_base_dir();
    if cfg!(target_os = "macos") {
        macos_clipboard_image(&base_dir)?.ok_or_else(|| tr!("剪貼簿裡沒有圖片 (支援 PNG 與 JPEG)"))
    } else {
        linux_clipboard_image(&base_dir, command_stdout)?
            .ok_or_else(|| tr!("剪貼簿裡沒有圖片 (需要 wl-paste 或 xclip)"))
    }
}

/// Format a path as an `@path` attachment reference followed by a space, quoting when needed.
pub(crate) fn file_ref(path: &str) -> String {
    if path.contains(char::is_whitespace) {
        format!("@\"{path}\" ")
    } else {
        format!("@{path} ")
    }
}
