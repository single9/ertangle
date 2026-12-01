//! `ertangle-ade` skill: embedded `SKILL.md` for `ertangle skill install|uninstall|show` and `[collab] inject_skill`.

use std::path::{Path, PathBuf};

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

/// Install target: `claude` -> `.claude/skills`, `agents` -> `.agents/skills`, `codex` -> `.codex/skills`.
pub fn target_dir(target: &str) -> Option<&'static str> {
    match target {
        "claude" => Some(".claude/skills"),
        "agents" => Some(".agents/skills"),
        "codex" => Some(".codex/skills"),
        _ => None,
    }
}

/// Full path to `SKILL.md`; `base` is the home directory (global) or project root (project).
pub fn skill_path(base: &Path, target: &str) -> Option<PathBuf> {
    Some(
        base.join(target_dir(target)?)
            .join(SKILL_NAME)
            .join("SKILL.md"),
    )
}

pub fn install(base: &Path, target: &str) -> std::io::Result<PathBuf> {
    let path = skill_path(base, target).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "unknown skill target")
    })?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, SKILL_MD)?;
    Ok(path)
}

/// Legacy skill directory name (`termade-ade`); compatibility layer retained until v1.0.
const LEGACY_SKILL_NAME: &str = "termade-ade";

/// Removes installed skill directory (including legacy `termade-ade`); returns `Ok(None)` if neither existed.
pub fn uninstall(base: &Path, target: &str) -> std::io::Result<Option<PathBuf>> {
    let root = base.join(target_dir(target).ok_or_else(|| {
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
    fn install_and_uninstall_paths() {
        let t = ertangle_test_support::temp_dir("skill");
        for (target, rel) in [
            ("claude", ".claude/skills/ertangle-ade/SKILL.md"),
            ("agents", ".agents/skills/ertangle-ade/SKILL.md"),
            ("codex", ".codex/skills/ertangle-ade/SKILL.md"),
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
        assert_eq!(skill_path(base, "unknown"), None);
        assert_eq!(skill_path(base, ""), None);
        assert!(uninstall(base, "unknown").is_err());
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
}
