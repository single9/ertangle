//! Task deterministic contracts and structured session checkpoints.

use serde::{Deserialize, Serialize};

/// Maximum number of entries retained in `verified_facts` or `ruled_out` to prevent prompt bloat.
pub const MAX_CHECKPOINT_ITEMS: usize = 20;

/// Deterministic completion contract attached to a task.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskContract {
    /// Repo-relative glob patterns of allowed modified files (empty = unrestricted).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_paths: Vec<String>,
    /// Repo-relative glob patterns of forbidden modified files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forbidden_paths: Vec<String>,
    /// Verification command (`"check"` / `"ertangle check"` built-in verifier, or custom shell command).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_cmd: Option<String>,
    /// Maximum allowed total changed lines (added + removed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_diff_lines: Option<usize>,
    /// Require the working tree to have no uncommitted/untracked changes (excluding `.ertangle/`).
    #[serde(default)]
    pub require_clean_tree: bool,
}

impl TaskContract {
    /// Returns `true` when no contract constraints are configured.
    pub fn is_empty(&self) -> bool {
        self.allowed_paths.is_empty()
            && self.forbidden_paths.is_empty()
            && self
                .verify_cmd
                .as_deref()
                .is_none_or(|cmd| cmd.trim().is_empty())
            && self.max_diff_lines.is_none()
            && !self.require_clean_tree
    }

    /// Pure-Rust glob matcher supporting `*`, `**`, and `?` over `/` path segments.
    pub fn glob_match(pattern: &str, path: &str) -> bool {
        let pat = pattern.trim().trim_start_matches("./");
        let target = path.trim().trim_start_matches("./");
        if pat.is_empty() {
            return target.is_empty();
        }
        let pat_segs: Vec<&str> = pat.split('/').filter(|s| !s.is_empty()).collect();
        let path_segs: Vec<&str> = target.split('/').filter(|s| !s.is_empty()).collect();
        match_segments(&pat_segs, &path_segs)
    }

    /// Validates `changed_files` against `allowed_paths` and `forbidden_paths`, returning violation descriptions.
    pub fn check_paths(&self, changed_files: &[String]) -> Vec<String> {
        let mut violations = Vec::new();
        for file in changed_files {
            if !self.allowed_paths.is_empty()
                && !self
                    .allowed_paths
                    .iter()
                    .any(|pat| Self::glob_match(pat, file))
            {
                violations.push(format!(
                    "file `{file}` is outside allowed_paths ({})",
                    self.allowed_paths.join(", ")
                ));
            }
            for pat in &self.forbidden_paths {
                if Self::glob_match(pat, file) {
                    violations.push(format!(
                        "file `{file}` matches forbidden_paths pattern `{pat}`"
                    ));
                }
            }
        }
        violations
    }
}

/// Matches pattern segments against path segments (`**` matches zero or more segments).
fn match_segments(pat_segs: &[&str], path_segs: &[&str]) -> bool {
    let mut pi = 0usize;
    let mut si = 0usize;
    let mut star_pi: Option<usize> = None;
    let mut star_si = 0usize;

    while si < path_segs.len() {
        let p_seg = pat_segs.get(pi).copied();
        let s_seg = path_segs.get(si).copied();
        if p_seg == Some("**") {
            star_pi = Some(pi);
            star_si = si;
            pi = pi.saturating_add(1);
        } else if p_seg
            .zip(s_seg)
            .is_some_and(|(p, s)| match_single_segment(p, s))
        {
            pi = pi.saturating_add(1);
            si = si.saturating_add(1);
        } else if let Some(sp) = star_pi {
            star_si = star_si.saturating_add(1);
            si = star_si;
            pi = sp.saturating_add(1);
        } else {
            return false;
        }
    }

    while pat_segs.get(pi).copied() == Some("**") {
        pi = pi.saturating_add(1);
    }
    pi == pat_segs.len()
}

/// Matches a single path segment against a pattern segment supporting `*` and `?`.
fn match_single_segment(pattern: &str, text: &str) -> bool {
    let p_chars: Vec<char> = pattern.chars().collect();
    let t_chars: Vec<char> = text.chars().collect();
    let mut pi = 0usize;
    let mut ti = 0usize;
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t_chars.len() {
        let pc = p_chars.get(pi).copied();
        let tc = t_chars.get(ti).copied();
        if pc == Some('*') {
            star_pi = Some(pi);
            star_ti = ti;
            pi = pi.saturating_add(1);
        } else if pc == Some('?') || (pc.is_some() && pc == tc) {
            pi = pi.saturating_add(1);
            ti = ti.saturating_add(1);
        } else if let Some(sp) = star_pi {
            star_ti = star_ti.saturating_add(1);
            ti = star_ti;
            pi = sp.saturating_add(1);
        } else {
            return false;
        }
    }

    while p_chars.get(pi).copied() == Some('*') {
        pi = pi.saturating_add(1);
    }
    pi == p_chars.len()
}

/// Result snapshot of the most recent verification command run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckSnapshot {
    pub cmd: String,
    pub passed: bool,
    pub summary: String,
    pub ts: u64,
}

/// Structured handoff checkpoint for a session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCheckpoint {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verified_facts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ruled_out: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_check: Option<CheckSnapshot>,
    #[serde(default)]
    pub updated_ms: u64,
}

impl SessionCheckpoint {
    /// Returns `true` when the checkpoint has no recorded facts, hypotheses, next step, or check snapshot.
    pub fn is_empty(&self) -> bool {
        self.verified_facts.is_empty()
            && self.ruled_out.is_empty()
            && self
                .next_step
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            && self.last_check.is_none()
    }

    /// Merges an incremental or replacing checkpoint update, deduplicating and capping lists at [`MAX_CHECKPOINT_ITEMS`].
    pub fn merge_update(
        &mut self,
        verified_facts: Option<Vec<String>>,
        ruled_out: Option<Vec<String>>,
        next_step: Option<String>,
        last_check: Option<CheckSnapshot>,
        replace: bool,
        updated_ms: u64,
    ) {
        if let Some(facts) = verified_facts {
            merge_string_list(&mut self.verified_facts, facts, replace);
        }
        if let Some(ruled) = ruled_out {
            merge_string_list(&mut self.ruled_out, ruled, replace);
        }
        if let Some(next) = next_step {
            let trimmed = next.trim();
            self.next_step = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Some(check) = last_check {
            self.last_check = Some(check);
        }
        self.updated_ms = updated_ms;
    }
}

fn merge_string_list(existing: &mut Vec<String>, incoming: Vec<String>, replace: bool) {
    if replace {
        existing.clear();
    }
    for item in incoming {
        let trimmed = item.trim();
        if !trimmed.is_empty() && !existing.iter().any(|e| e == trimmed) {
            existing.push(trimmed.to_string());
        }
    }
    if existing.len() > MAX_CHECKPOINT_ITEMS {
        let excess = existing.len().saturating_sub(MAX_CHECKPOINT_ITEMS);
        existing.drain(..excess);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_match_supports_wildcards_and_double_star() {
        assert!(TaskContract::glob_match(
            "crates/**/*.rs",
            "crates/core/src/lib.rs"
        ));
        assert!(TaskContract::glob_match("crates/**/*.rs", "crates/lib.rs"));
        assert!(TaskContract::glob_match(
            "**/lib.rs",
            "crates/core/src/lib.rs"
        ));
        assert!(TaskContract::glob_match("**/lib.rs", "lib.rs"));
        assert!(TaskContract::glob_match(
            "crates/ertangle-core/**",
            "crates/ertangle-core/src/a/b.rs"
        ));
        assert!(TaskContract::glob_match("src/?.rs", "src/a.rs"));
        assert!(!TaskContract::glob_match("src/?.rs", "src/ab.rs"));
        assert!(!TaskContract::glob_match("src/*.rs", "src/nested/a.rs"));
        assert!(TaskContract::glob_match("./src/*.rs", "src/main.rs"));
        assert!(TaskContract::glob_match("Cargo.toml", "./Cargo.toml"));
        assert!(!TaskContract::glob_match("", "a.rs"));
        assert!(TaskContract::glob_match("", ""));
    }

    #[test]
    fn check_paths_reports_allowed_and_forbidden_violations() {
        let contract = TaskContract {
            allowed_paths: vec!["crates/ertangle-core/**".into()],
            forbidden_paths: vec!["**/secret*".into()],
            ..Default::default()
        };
        let files = vec![
            "crates/ertangle-core/src/lib.rs".to_string(),
            "crates/ertangle-core/src/secrets.rs".to_string(),
            "crates/ertangle-daemon/src/lib.rs".to_string(),
        ];
        let violations = contract.check_paths(&files);
        assert_eq!(violations.len(), 2, "violations: {violations:?}");
        assert!(violations[0].contains("secrets.rs") && violations[0].contains("forbidden_paths"));
        assert!(
            violations[1].contains("ertangle-daemon") && violations[1].contains("allowed_paths")
        );
    }

    #[test]
    fn checkpoint_merge_dedups_caps_and_replaces() {
        let mut cp = SessionCheckpoint::default();
        assert!(cp.is_empty());

        let batch1: Vec<String> = (1..=15).map(|i| format!("fact-{i}")).collect();
        cp.merge_update(
            Some(batch1),
            None,
            Some("  run tests ".into()),
            None,
            false,
            100,
        );
        assert!(!cp.is_empty());
        assert_eq!(cp.verified_facts.len(), 15);
        assert_eq!(cp.next_step.as_deref(), Some("run tests"));
        assert_eq!(cp.updated_ms, 100);

        // Duplicate entries are skipped; exceeding 20 drops oldest.
        let mut batch2 = vec!["fact-1".into(), "  ".into()];
        batch2.extend((16..=25).map(|i| format!("fact-{i}")));
        cp.merge_update(
            Some(batch2),
            Some(vec!["bad-theory".into()]),
            None,
            None,
            false,
            200,
        );
        assert_eq!(cp.verified_facts.len(), MAX_CHECKPOINT_ITEMS);
        assert_eq!(
            cp.verified_facts.first().map(String::as_str),
            Some("fact-6")
        );
        assert_eq!(
            cp.verified_facts.last().map(String::as_str),
            Some("fact-25")
        );
        assert_eq!(cp.ruled_out, vec!["bad-theory"]);

        // Replace mode overwrites list and empty next_step clears it.
        cp.merge_update(
            Some(vec!["only-fact".into()]),
            None,
            Some("   ".into()),
            Some(CheckSnapshot {
                cmd: "check".into(),
                passed: true,
                summary: "ok".into(),
                ts: 300,
            }),
            true,
            300,
        );
        assert_eq!(cp.verified_facts, vec!["only-fact"]);
        assert_eq!(cp.ruled_out, vec!["bad-theory"]);
        assert_eq!(cp.next_step, None);
        assert!(cp.last_check.as_ref().is_some_and(|c| c.passed));
    }
}
