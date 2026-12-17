//! `ertangle-ade` skill: embedded `SKILL.md` for `ertangle skill install|uninstall|show` and `[collab] inject_skill`.

use std::path::{Path, PathBuf};

use ertangle_core::Role;

/// Full embedded `SKILL.md` content.
pub const SKILL_MD: &str = include_str!("skills/ertangle-ade/SKILL.md");
pub const SKILL_NAME: &str = "ertangle-ade";

/// Body after stripping frontmatter (used by `inject_skill`).
pub fn skill_body() -> &'static str {
    let rest = SKILL_MD.strip_prefix("---\n").unwrap_or(SKILL_MD);
    match rest.split_once("\n---\n") {
        Some((_, body)) => body.trim(),
        None => SKILL_MD.trim(),
    }
}

const COORDINATOR_SECTION: &str = "## Coordinator workflow";
const WORKER_SECTION: &str = "## Worker workflow";

/// [`skill_body`] without the workflow the session has no use for.
///
/// A coordinator that was itself spawned by another session also works on assigned tasks, so it keeps both.
pub fn skill_body_for(role: &Role, has_parent: bool) -> String {
    match (role, has_parent) {
        (Role::Coordinator, true) => skill_body().to_string(),
        (Role::Coordinator, false) => without_section(skill_body(), WORKER_SECTION),
        _ => without_section(skill_body(), COORDINATOR_SECTION),
    }
}

/// Removes the section starting at the `heading` line, up to the next `## ` heading.
fn without_section(body: &str, heading: &str) -> String {
    let mut skipping = false;
    let kept: Vec<&str> = body
        .lines()
        .filter(|line| {
            if line.starts_with("## ") {
                skipping = *line == heading;
            }
            !skipping
        })
        .collect();
    kept.join("\n").trim_end().to_string()
}

/// All supported install targets, in deterministic display order.
pub const SKILL_TARGETS: [&str; 4] = ["claude", "agents", "codex", "opencode"];

struct TargetDescriptor {
    name: &'static str,
    project_skills_dir: &'static str,
    global_skills_dir: &'static str,
    project_presence_dir: &'static str,
    global_presence_dir: &'static str,
}

impl TargetDescriptor {
    const fn skills_dir(&self, global: bool) -> &'static str {
        if global {
            self.global_skills_dir
        } else {
            self.project_skills_dir
        }
    }

    const fn presence_dir(&self, global: bool) -> &'static str {
        if global {
            self.global_presence_dir
        } else {
            self.project_presence_dir
        }
    }
}

const TARGET_DESCRIPTORS: [TargetDescriptor; 4] = [
    TargetDescriptor {
        name: "claude",
        project_skills_dir: ".claude/skills",
        global_skills_dir: ".claude/skills",
        project_presence_dir: ".claude",
        global_presence_dir: ".claude",
    },
    TargetDescriptor {
        name: "agents",
        project_skills_dir: ".agents/skills",
        global_skills_dir: ".agents/skills",
        project_presence_dir: ".agents",
        global_presence_dir: ".agents",
    },
    TargetDescriptor {
        name: "codex",
        project_skills_dir: ".codex/skills",
        global_skills_dir: ".codex/skills",
        project_presence_dir: ".codex",
        global_presence_dir: ".codex",
    },
    TargetDescriptor {
        name: "opencode",
        project_skills_dir: ".opencode/skills",
        global_skills_dir: ".config/opencode/skills",
        project_presence_dir: ".opencode",
        global_presence_dir: ".config/opencode",
    },
];

fn find_target(target: &str) -> Option<&'static TargetDescriptor> {
    TARGET_DESCRIPTORS.iter().find(|desc| desc.name == target)
}

/// Install target: `claude` -> `.claude/skills`, `agents` -> `.agents/skills`, `codex` -> `.codex/skills`.
///
/// `opencode` is scope-dependent and therefore only handled by [`skill_path_in`].
pub fn target_dir(target: &str) -> Option<&'static str> {
    if target == "opencode" {
        return None;
    }
    find_target(target).map(|desc| desc.project_skills_dir)
}

/// Skills directory for `target`; `global` selects the home-relative layout (`opencode` only differs).
fn target_skills_dir(target: &str, global: bool) -> Option<&'static str> {
    find_target(target).map(|desc| desc.skills_dir(global))
}

/// Directory whose existence marks `target` as installed under `base`.
fn target_presence_dir(target: &str, global: bool) -> Option<&'static str> {
    find_target(target).map(|desc| desc.presence_dir(global))
}

/// Error returned by [`expand_targets`] when a requested target name is not recognized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownTarget(pub String);

impl std::fmt::Display for UnknownTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unknown skill target: {}", self.0)
    }
}

impl std::error::Error for UnknownTarget {}

/// Expand requested target names (including `"all"` or `include_all`) into concrete targets in [`SKILL_TARGETS`] order.
pub fn expand_targets(
    requested: &[String],
    include_all: bool,
    detected: &[&'static str],
) -> Result<Vec<String>, UnknownTarget> {
    let all_targets = if detected.is_empty() {
        SKILL_TARGETS.as_slice()
    } else {
        detected
    };
    let mut wanted: Vec<&'static str> = Vec::new();
    if include_all {
        wanted.extend_from_slice(all_targets);
    }
    for token in requested {
        if token == "all" {
            wanted.extend_from_slice(all_targets);
        } else if let Some(desc) = find_target(token) {
            if !wanted.contains(&desc.name) {
                wanted.push(desc.name);
            }
        } else {
            return Err(UnknownTarget(token.clone()));
        }
    }
    Ok(SKILL_TARGETS
        .iter()
        .filter(|name| wanted.contains(name))
        .map(|name| (*name).to_string())
        .collect())
}

/// Targets whose presence directory exists under `base`, in [`SKILL_TARGETS`] order.
pub fn detect_targets(base: &Path, global: bool) -> Vec<&'static str> {
    SKILL_TARGETS
        .iter()
        .copied()
        .filter(|target| {
            target_presence_dir(target, global).is_some_and(|dir| base.join(dir).exists())
        })
        .collect()
}

/// Full path to `SKILL.md`; `base` is the home directory (global) or project root (project).
pub fn skill_path_in(base: &Path, target: &str, global: bool) -> Option<PathBuf> {
    Some(
        base.join(target_skills_dir(target, global)?)
            .join(SKILL_NAME)
            .join("SKILL.md"),
    )
}

/// Project-scoped [`skill_path_in`] wrapper (kept for compatibility).
pub fn skill_path(base: &Path, target: &str) -> Option<PathBuf> {
    skill_path_in(base, target, false)
}

/// Install the skill for `target`; `global` selects the home-relative layout.
pub fn install_scoped(base: &Path, target: &str, global: bool) -> std::io::Result<PathBuf> {
    let path = skill_path_in(base, target, global).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "unknown skill target")
    })?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, SKILL_MD)?;
    Ok(path)
}

/// Project-scoped [`install_scoped`] wrapper (kept for compatibility).
pub fn install(base: &Path, target: &str) -> std::io::Result<PathBuf> {
    install_scoped(base, target, false)
}

/// Remove the skill for `target`; `global` selects the home-relative layout.
pub fn uninstall_scoped(
    base: &Path,
    target: &str,
    global: bool,
) -> std::io::Result<Option<PathBuf>> {
    let root = base.join(target_skills_dir(target, global).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "unknown skill target")
    })?);
    let mut removed = None;
    for name in [SKILL_NAME, LEGACY_SKILL_NAME] {
        let dir = root.join(name);
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
            removed.get_or_insert(dir);
        }
    }
    Ok(removed)
}

/// Legacy skill directory name (`termade-ade`); compatibility layer retained until v1.0.
const LEGACY_SKILL_NAME: &str = "termade-ade";

/// Project-scoped [`uninstall_scoped`] wrapper (kept for compatibility).
pub fn uninstall(base: &Path, target: &str) -> std::io::Result<Option<PathBuf>> {
    uninstall_scoped(base, target, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_is_short_and_has_frontmatter() {
        assert!(SKILL_MD.starts_with("---\nname: ertangle-ade\n"));
        assert!(SKILL_MD.lines().count() < 120);
        assert!(skill_body().starts_with("# ertangle ADE"));
    }

    #[test]
    fn skill_body_for_keeps_only_the_workflow_of_the_role() {
        let sections = |role, has_parent| {
            let body = skill_body_for(&role, has_parent);
            assert!(body.contains("## Message protocol"), "{body}");
            assert!(body.contains("## Token and quota economy"), "{body}");
            (
                body.contains(COORDINATOR_SECTION),
                body.contains(WORKER_SECTION),
            )
        };
        assert_eq!(sections(Role::Coordinator, false), (true, false));
        assert_eq!(sections(Role::Coordinator, true), (true, true));
        assert_eq!(sections(Role::Worker, true), (false, true));
        assert_eq!(sections(Role::Worker, false), (false, true));
        assert_eq!(sections(Role::Reviewer, true), (false, true));
    }

    #[test]
    fn install_and_uninstall_paths() {
        let t = ertangle_test_support::temp_dir("skill");
        for (target, rel) in [
            ("claude", ".claude/skills/ertangle-ade/SKILL.md"),
            ("agents", ".agents/skills/ertangle-ade/SKILL.md"),
            ("codex", ".codex/skills/ertangle-ade/SKILL.md"),
            ("opencode", ".opencode/skills/ertangle-ade/SKILL.md"),
        ] {
            let p = install(&t, target).unwrap();
            assert_eq!(p, t.join(rel));
            assert_eq!(std::fs::read_to_string(&p).unwrap(), SKILL_MD);
            assert!(uninstall(&t, target).unwrap().is_some());
            assert!(!p.exists());
            assert!(uninstall(&t, target).unwrap().is_none());
        }
        assert!(install(&t, "bogus").is_err());
        assert!(uninstall(&t, "bogus").is_err());
    }

    #[test]
    fn skill_path_handling() {
        let base = Path::new("/tmp/test_dir");
        assert_eq!(
            skill_path(base, "claude"),
            Some(base.join(".claude/skills/ertangle-ade/SKILL.md"))
        );
        assert_eq!(
            skill_path(base, "agents"),
            Some(base.join(".agents/skills/ertangle-ade/SKILL.md"))
        );
        assert_eq!(
            skill_path(base, "codex"),
            Some(base.join(".codex/skills/ertangle-ade/SKILL.md"))
        );
        assert_eq!(
            skill_path(base, "opencode"),
            Some(base.join(".opencode/skills/ertangle-ade/SKILL.md"))
        );
        assert_eq!(skill_path(base, "unknown"), None);
        assert_eq!(skill_path(base, ""), None);
        assert!(uninstall(base, "unknown").is_err());
    }

    #[test]
    fn scoped_paths_use_opencode_global_layout() {
        let base = Path::new("/tmp/test_dir");
        assert_eq!(
            skill_path_in(base, "opencode", true),
            Some(base.join(".config/opencode/skills/ertangle-ade/SKILL.md"))
        );
        assert_eq!(
            skill_path_in(base, "claude", true),
            Some(base.join(".claude/skills/ertangle-ade/SKILL.md"))
        );
        assert_eq!(
            skill_path_in(base, "agents", true),
            Some(base.join(".agents/skills/ertangle-ade/SKILL.md"))
        );
        assert_eq!(
            skill_path_in(base, "codex", true),
            Some(base.join(".codex/skills/ertangle-ade/SKILL.md"))
        );
        assert_eq!(skill_path_in(base, "unknown", true), None);
        assert_eq!(
            skill_path_in(base, "opencode", false),
            Some(base.join(".opencode/skills/ertangle-ade/SKILL.md"))
        );
    }

    #[test]
    fn detect_targets_uses_presence_dirs_in_order() {
        let base = ertangle_test_support::temp_dir("skill-detect");
        assert!(detect_targets(&base, false).is_empty());
        assert!(detect_targets(&base, true).is_empty());

        std::fs::create_dir_all(base.join(".codex")).unwrap();
        std::fs::create_dir_all(base.join(".agents")).unwrap();
        std::fs::create_dir_all(base.join(".opencode")).unwrap();
        assert_eq!(
            detect_targets(&base, false),
            vec!["agents", "codex", "opencode"]
        );
        // Global uses `.config/opencode`, so the project `.opencode` is ignored.
        assert_eq!(detect_targets(&base, true), vec!["agents", "codex"]);

        std::fs::create_dir_all(base.join(".config/opencode")).unwrap();
        std::fs::create_dir_all(base.join(".claude")).unwrap();
        assert_eq!(
            detect_targets(&base, true),
            vec!["claude", "agents", "codex", "opencode"]
        );
    }

    #[test]
    fn scoped_install_and_uninstall() {
        let base = ertangle_test_support::temp_dir("skill-scoped");
        let path = install_scoped(&base, "opencode", true).unwrap();
        assert_eq!(
            path,
            base.join(".config/opencode/skills/ertangle-ade/SKILL.md")
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SKILL_MD);
        assert_eq!(
            uninstall_scoped(&base, "opencode", true).unwrap(),
            Some(base.join(".config/opencode/skills/ertangle-ade"))
        );
        assert_eq!(uninstall_scoped(&base, "opencode", true).unwrap(), None);

        let project_path = install_scoped(&base, "opencode", false).unwrap();
        assert_eq!(
            project_path,
            base.join(".opencode/skills/ertangle-ade/SKILL.md")
        );
        assert!(uninstall_scoped(&base, "opencode", false)
            .unwrap()
            .is_some());
    }

    #[test]
    fn scoped_unknown_target_errors() {
        let base = ertangle_test_support::temp_dir("skill-unknown");
        assert_eq!(
            install_scoped(&base, "bogus", false).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(
            uninstall_scoped(&base, "bogus", true).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn uninstall_removes_legacy_skill_dir() {
        let base = ertangle_test_support::temp_dir("skill-legacy");
        let legacy = base.join(".claude/skills").join(LEGACY_SKILL_NAME);
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("SKILL.md"), "old").unwrap();
        let removed = uninstall(&base, "claude").unwrap();
        assert_eq!(removed, Some(legacy.clone()));
        assert!(!legacy.exists());
        assert_eq!(uninstall(&base, "claude").unwrap(), None);
    }

    #[test]
    fn expand_targets_resolves_all_dedups_and_orders() {
        assert_eq!(
            expand_targets(&[], true, &["opencode", "agents"]).unwrap(),
            vec!["agents", "opencode"]
        );
        assert_eq!(
            expand_targets(&["all".to_string()], false, &[]).unwrap(),
            SKILL_TARGETS.to_vec()
        );
        assert_eq!(
            expand_targets(
                &[
                    "opencode".to_string(),
                    "claude".to_string(),
                    "opencode".to_string(),
                ],
                false,
                &[],
            )
            .unwrap(),
            vec!["claude", "opencode"]
        );
        assert!(expand_targets(&["bogus".to_string()], false, &[]).is_err());
    }
}
