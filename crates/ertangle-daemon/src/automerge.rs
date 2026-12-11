//! Mechanical resolution of trivial merge conflicts in a worker worktree (T175).
//!
//! Deliberately conservative: any conflict that is not provably trivial leaves the
//! whole merge to an agent.

use std::path::Path;

use anyhow::{bail, Result};

use crate::git::git_output;

/// Long conflict markers so that file content cannot be mistaken for them.
const MARKER_LEN: usize = 32;

/// Merges `target` into the worktree branch and commits it if every conflict is trivial.
///
/// Returns the resolved files, or `None` after restoring the worktree.
pub(crate) fn try_auto_resolve(wt_dir: &Path, target: &str) -> Result<Option<Vec<String>>> {
    // Refuse to touch a worktree that is already merging or has local changes.
    let status = git_output(wt_dir, &["status", "--porcelain", "--untracked-files=no"])?;
    if !status.status.success() || !status.stdout.is_empty() {
        return Ok(None);
    }
    if git_output(wt_dir, &["rev-parse", "-q", "--verify", "MERGE_HEAD"])?
        .status
        .success()
    {
        return Ok(None);
    }
    // A conflicting merge exits non-zero; the index tells what happened.
    git_output(wt_dir, &["merge", "--no-commit", "--no-ff", target])?;
    let resolved = resolve_and_commit(wt_dir);
    if !matches!(resolved, Ok(Some(_))) {
        git_output(wt_dir, &["merge", "--abort"])?;
    }
    resolved
}

fn resolve_and_commit(wt_dir: &Path) -> Result<Option<Vec<String>>> {
    if !git_output(wt_dir, &["rev-parse", "-q", "--verify", "MERGE_HEAD"])?
        .status
        .success()
    {
        return Ok(None);
    }
    let out = git_output(
        wt_dir,
        &[
            "diff",
            "--name-only",
            "-z",
            "--diff-filter=U",
            "--no-renames",
        ],
    )?;
    let Ok(names) = String::from_utf8(out.stdout) else {
        return Ok(None);
    };
    let files: Vec<String> = names
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let mut contents = Vec::with_capacity(files.len());
    for file in &files {
        let Some(content) = resolve_file(wt_dir, file)? else {
            return Ok(None);
        };
        contents.push(content);
    }
    for (file, content) in files.iter().zip(contents) {
        std::fs::write(wt_dir.join(file), content)?;
        if !git_output(wt_dir, &["add", "--", file])?.status.success() {
            bail!("git add {file}");
        }
    }
    let commit = git_output(wt_dir, &["commit", "--no-edit"])?;
    Ok(commit.status.success().then_some(files))
}

/// Resolves one both-modified regular text file from its three index stages.
fn resolve_file(wt_dir: &Path, file: &str) -> Result<Option<String>> {
    let out = git_output(wt_dir, &["ls-files", "-u", "-z", "--", file])?;
    let listing = String::from_utf8_lossy(&out.stdout);
    // Each entry is `<mode> <oid> <stage>\t<path>`, ordered by stage.
    let entries: Vec<(&str, &str, &str)> = listing
        .split('\0')
        .filter_map(|entry| {
            let mut parts = entry.split_once('\t')?.0.split(' ');
            Some((parts.next()?, parts.next()?, parts.next()?))
        })
        .collect();
    let [(base_mode, base, "1"), (our_mode, ours, "2"), (their_mode, theirs, "3")] =
        entries.as_slice()
    else {
        return Ok(None);
    };
    if base_mode != our_mode || base_mode != their_mode || !base_mode.starts_with("100") {
        return Ok(None);
    }
    let marker = format!("--marker-size={MARKER_LEN}");
    let mut blobs = Vec::with_capacity(3);
    for oid in [ours, base, theirs] {
        let blob = git_output(wt_dir, &["cat-file", "blob", oid])?;
        match String::from_utf8(blob.stdout) {
            Ok(text) if text.is_empty() || text.ends_with('\n') => blobs.push(text),
            _ => return Ok(None),
        }
    }
    // `git merge-file` needs files; keep them out of the worktree.
    let git_dir = git_output(wt_dir, &["rev-parse", "--absolute-git-dir"])?;
    let git_dir = Path::new(String::from_utf8_lossy(&git_dir.stdout).trim()).to_path_buf();
    let paths = ["OURS", "BASE", "THEIRS"].map(|n| git_dir.join(format!("ERTANGLE_{n}")));
    for (path, text) in paths.iter().zip(&blobs) {
        std::fs::write(path, text)?;
    }
    let [a, b, c] = paths.each_ref().map(|p| p.to_string_lossy().into_owned());
    let merged = git_output(
        wt_dir,
        &["merge-file", "-p", "--diff3", &marker, &a, &b, &c],
    );
    for path in &paths {
        // Leftover scratch files inside the git dir are harmless.
        let _ = std::fs::remove_file(path);
    }
    let merged = merged?;
    // Exit status is the number of conflicts; 255 (or a signal) means failure.
    if !merged.status.code().is_some_and(|c| (0..128).contains(&c)) {
        return Ok(None);
    }
    Ok(String::from_utf8(merged.stdout)
        .ok()
        .and_then(|text| resolve_markers(&text)))
}

#[derive(Clone, Copy)]
enum Section {
    Common,
    Ours,
    Base,
    Theirs,
}

/// Rewrites diff3-style conflict output, or `None` if any hunk is not trivial.
fn resolve_markers(text: &str) -> Option<String> {
    let [open, base_mark, sep, close] =
        ['<', '|', '=', '>'].map(|c| c.to_string().repeat(MARKER_LEN));
    let mut out = String::new();
    let (mut ours, mut base, mut theirs) = (Vec::new(), Vec::new(), Vec::new());
    let mut section = Section::Common;
    for line in text.split_inclusive('\n') {
        match section {
            Section::Common if line.starts_with(&open) => section = Section::Ours,
            Section::Common => out.push_str(line),
            Section::Ours if line.starts_with(&base_mark) => section = Section::Base,
            Section::Ours => ours.push(line),
            Section::Base if line.starts_with(&sep) => section = Section::Theirs,
            Section::Base => base.push(line),
            Section::Theirs if line.starts_with(&close) => {
                out.push_str(&resolve_hunk(&ours, &base, &theirs)?);
                ours.clear();
                base.clear();
                theirs.clear();
                section = Section::Common;
            }
            Section::Theirs => theirs.push(line),
        }
    }
    matches!(section, Section::Common).then_some(out)
}

fn resolve_hunk(ours: &[&str], base: &[&str], theirs: &[&str]) -> Option<String> {
    if ours == base {
        return Some(theirs.concat());
    }
    if theirs == base || ours == theirs {
        return Some(ours.concat());
    }
    if base.is_empty() {
        // A side containing the other would duplicate lines when concatenated.
        let contains = |big: &[&str], small: &[&str]| {
            !small.is_empty() && big.windows(small.len()).any(|w| w == small)
        };
        if contains(ours, theirs) || contains(theirs, ours) {
            return None;
        }
        return Some(ours.concat() + &theirs.concat());
    }
    resolve_table_rows(ours, base, theirs)
}

/// Row-by-row resolution of a Markdown table hunk whose rows were edited in place.
fn resolve_table_rows(ours: &[&str], base: &[&str], theirs: &[&str]) -> Option<String> {
    if ours.len() != base.len() || theirs.len() != base.len() {
        return None;
    }
    let mut out = String::new();
    for ((o, b), t) in ours.iter().zip(base).zip(theirs) {
        let key = |row: &str| {
            row.strip_prefix('|')
                .and_then(|r| r.split('|').next())
                .map(str::to_string)
        };
        // The same first cell proves the three lines are the same row.
        let id = key(b)?;
        if key(o).as_ref() != Some(&id) || key(t).as_ref() != Some(&id) {
            return None;
        }
        if o == b {
            out.push_str(t);
        } else if t == b || o == t {
            out.push_str(o);
        } else {
            out.push_str(&longer_suffixed_row(o, b, t)?);
        }
    }
    Some(out)
}

/// Both rows only appended `(...)` suffixes to cells, one extending the other.
fn longer_suffixed_row(ours: &str, base: &str, theirs: &str) -> Option<String> {
    let cells = |row: &str| -> Vec<String> { row.split('|').map(str::to_string).collect() };
    let (o, b, t) = (cells(ours), cells(base), cells(theirs));
    if o.len() != b.len() || t.len() != b.len() {
        return None;
    }
    let mut merged = Vec::with_capacity(b.len());
    for ((o, b), t) in o.iter().zip(&b).zip(&t) {
        let appended = |side: &str| {
            side.trim_end()
                .strip_prefix(b.trim_end())
                .map(str::trim)
                .is_some_and(|s| s.is_empty() || (s.starts_with('(') && s.ends_with(')')))
        };
        let cell = if o == b {
            t
        } else if t == b || o == t {
            o
        } else if !appended(o) || !appended(t) {
            return None;
        } else if o.trim_end().starts_with(t.trim_end()) {
            o
        } else if t.trim_end().starts_with(o.trim_end()) {
            t
        } else {
            return None;
        };
        merged.push(cell.as_str());
    }
    Some(merged.join("|"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hunk(o: &str, b: &str, t: &str) -> Option<String> {
        let lines = |s: &'static str| s.split_inclusive('\n').collect::<Vec<_>>();
        let leak = |s: &str| -> &'static str { Box::leak(s.to_string().into_boxed_str()) };
        resolve_hunk(&lines(leak(o)), &lines(leak(b)), &lines(leak(t)))
    }

    #[test]
    fn one_side_and_both_add_hunks_resolve() {
        assert_eq!(hunk("x\n", "x\n", "y\n").as_deref(), Some("y\n"));
        assert_eq!(hunk("a\n", "", "b\n").as_deref(), Some("a\nb\n"));
        assert_eq!(hunk("a\n", "", "a\nb\n"), None);
        assert_eq!(hunk("a\n", "x\n", "b\n"), None);
    }

    #[test]
    fn table_rows_edited_separately_or_suffixed_resolve() {
        let base = "| T1 | one | - |\n| T2 | two | - |\n";
        let ours = "| T1 | one (已完成) | - |\n| T2 | two | - |\n";
        let theirs = "| T1 | one | - |\n| T2 | two (已完成) | - |\n";
        assert_eq!(
            hunk(ours, base, theirs).as_deref(),
            Some("| T1 | one (已完成) | - |\n| T2 | two (已完成) | - |\n")
        );
        assert_eq!(
            hunk(
                "| T1 | one (已完成) | - |\n",
                "| T1 | one | - |\n",
                "| T1 | one (已完成) (v2) | - |\n"
            )
            .as_deref(),
            Some("| T1 | one (已完成) (v2) | - |\n")
        );
        assert_eq!(
            hunk(
                "| T1 | uno | - |\n",
                "| T1 | one | - |\n",
                "| T1 | eins | - |\n"
            ),
            None
        );
    }
}
