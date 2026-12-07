//! `ertangle skill install|uninstall|show`: manage the embedded `ertangle-ade` skill.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use tr::tr;

use crate::SkillCmd;
use ertangle_daemon::skill::{self, SKILL_TARGETS};

/// Resolve install root: `--global` uses home directory; otherwise current project (git root, or cwd if not in a repo).
fn base_dir(global: bool) -> Result<PathBuf> {
    if global {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .with_context(|| tr!("找不到家目錄 (HOME)"))?;
        return Ok(home);
    }
    let cwd = std::env::current_dir()?;
    Ok(cwd
        .ancestors()
        .find(|d| d.join(".git").exists())
        .unwrap_or(&cwd)
        .to_path_buf())
}

/// Targets covered by `all`: the detected ones, or every target when none is detected.
fn all_targets(detected: &[&'static str]) -> Vec<&'static str> {
    if detected.is_empty() {
        SKILL_TARGETS.to_vec()
    } else {
        detected.to_vec()
    }
}

/// Expand user choices (names, `all`) into concrete targets in [`SKILL_TARGETS`] order.
fn expand_targets(
    selected: &[String],
    all: bool,
    detected: &[&'static str],
) -> Result<Vec<String>> {
    let mut wanted: Vec<&'static str> = Vec::new();
    if all {
        wanted.extend(all_targets(detected));
    }
    for token in selected {
        if token == "all" {
            wanted.extend(all_targets(detected));
        } else if let Some(&known) = SKILL_TARGETS.iter().find(|name| **name == token.as_str()) {
            if !wanted.contains(&known) {
                wanted.push(known);
            }
        } else {
            bail!(tr!("未知的目標「{target}」", target = token));
        }
    }
    Ok(SKILL_TARGETS
        .iter()
        .filter(|name| wanted.contains(name))
        .map(|name| (*name).to_string())
        .collect())
}

/// Parse a comma-separated selection of option numbers and/or target names.
fn parse_selection(
    input: &str,
    options: &[&'static str],
) -> std::result::Result<Vec<String>, String> {
    let mut selected: Vec<&'static str> = Vec::new();
    for token in input.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        let chosen = if let Ok(number) = token.parse::<usize>() {
            let index = number.checked_sub(1);
            match index.and_then(|i| options.get(i)) {
                Some(name) => *name,
                None => {
                    return Err(tr!(
                        "沒有這個編號：{number} (可用編號 1-{max})",
                        number = token,
                        max = options.len()
                    ))
                }
            }
        } else if token == "all" {
            "all"
        } else if let Some(&name) = SKILL_TARGETS.iter().find(|name| **name == token) {
            name
        } else {
            return Err(tr!("未知的目標「{target}」", target = token));
        };
        if !selected.contains(&chosen) {
            selected.push(chosen);
        }
    }
    if selected.is_empty() {
        return Err(tr!("請至少選擇一個目標"));
    }
    Ok(selected.into_iter().map(str::to_string).collect())
}

/// Interactive target selection: numbered list of detected targets plus `all`.
fn prompt_targets(
    detected: &[&'static str],
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> Result<Vec<String>> {
    let mut options: Vec<&'static str> = detected.to_vec();
    options.push("all");
    writeln!(
        out,
        "{}",
        tr!("請選擇目標 agent (可輸入編號或名稱，逗號分隔多個)：")
    )?;
    for (index, name) in options.iter().enumerate() {
        writeln!(out, "  {}. {}", index + 1, name)?;
    }
    out.flush()?;

    let mut last_error = String::new();
    for _ in 0..3 {
        write!(out, "{}", tr!("> "))?;
        out.flush()?;
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            bail!(tr!("沒有讀到選擇，請用 --target 或 --all 指定目標"));
        }
        match parse_selection(line.trim(), &options) {
            Ok(selected) => return expand_targets(&selected, false, detected),
            Err(message) => {
                writeln!(out, "{message}")?;
                last_error = message;
            }
        }
    }
    bail!(last_error)
}

/// Non-interactive fallback: a single detected target, otherwise the historical `claude` default.
fn fallback_targets(detected: &[&'static str]) -> Vec<String> {
    match detected {
        [only] => vec![(*only).to_string()],
        _ => vec!["claude".to_string()],
    }
}

/// Resolve the final target list from explicit flags, interactive input, or the non-TTY fallback.
fn choose_targets(
    base: &Path,
    global: bool,
    targets: &[String],
    all: bool,
    interactive: bool,
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> Result<Vec<String>> {
    let detected = skill::detect_targets(base, global);
    if all || !targets.is_empty() {
        return expand_targets(targets, all, &detected);
    }
    if interactive {
        return prompt_targets(&detected, input, out);
    }
    Ok(fallback_targets(&detected))
}

fn install_targets(base: &Path, global: bool, targets: &[String]) -> Result<Vec<String>> {
    let mut lines = Vec::with_capacity(targets.len());
    for target in targets {
        let path = skill::install_scoped(base, target, global)?;
        lines.push(tr!(
            "已安裝 skill (target {target})：{path}",
            target = target,
            path = path.display()
        ));
    }
    Ok(lines)
}

fn uninstall_targets(base: &Path, global: bool, targets: &[String]) -> Result<Vec<String>> {
    let mut lines = Vec::with_capacity(targets.len());
    for target in targets {
        match skill::uninstall_scoped(base, target, global)? {
            Some(dir) => lines.push(tr!(
                "已移除 skill (target {target})：{path}",
                target = target,
                path = dir.display()
            )),
            None => lines.push(tr!("沒有安裝 skill (target {target})", target = target)),
        }
    }
    Ok(lines)
}

fn choose_targets_for_cli(
    base: &Path,
    global: bool,
    targets: &[String],
    all: bool,
) -> Result<Vec<String>> {
    let interactive = std::io::stdin().is_terminal();
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    choose_targets(
        base,
        global,
        targets,
        all,
        interactive,
        &mut input,
        &mut out,
    )
}

pub(crate) fn cmd_skill(cmd: SkillCmd) -> Result<()> {
    match cmd {
        SkillCmd::Show => print!("{}", skill::SKILL_MD),
        SkillCmd::Install {
            targets,
            all,
            global,
            ..
        } => {
            let base = base_dir(global)?;
            let chosen = choose_targets_for_cli(&base, global, &targets, all)?;
            for line in install_targets(&base, global, &chosen)? {
                println!("{line}");
            }
        }
        SkillCmd::Uninstall {
            targets,
            all,
            global,
            ..
        } => {
            let base = base_dir(global)?;
            let chosen = choose_targets_for_cli(&base, global, &targets, all)?;
            for line in uninstall_targets(&base, global, &chosen)? {
                println!("{line}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn install_cmd(targets: &[&str], all: bool, global: bool) -> SkillCmd {
        SkillCmd::Install {
            targets: targets.iter().map(|t| (*t).to_string()).collect(),
            all,
            global,
            project: !global,
        }
    }

    #[test]
    fn parse_selection_accepts_numbers_names_and_all() {
        let options = ["claude", "codex", "all"];
        assert_eq!(
            parse_selection("1, 3", &options).unwrap(),
            vec!["claude", "all"]
        );
        assert_eq!(
            parse_selection("agents,opencode", &options).unwrap(),
            vec!["agents", "opencode"]
        );
        assert_eq!(parse_selection("2", &options).unwrap(), vec!["codex"]);
        assert_eq!(parse_selection("all", &options).unwrap(), vec!["all"]);
        assert_eq!(
            parse_selection(" 1 , 1 ", &options).unwrap(),
            vec!["claude"]
        );
    }

    #[test]
    fn parse_selection_rejects_invalid_input() {
        let options = ["claude", "codex", "all"];
        assert!(parse_selection("", &options).is_err());
        assert!(parse_selection(" , ", &options).is_err());
        assert!(parse_selection("0", &options).is_err());
        assert!(parse_selection("4", &options).is_err());
        assert!(parse_selection("bogus", &options).is_err());
        assert!(parse_selection("1,bogus", &options).is_err());
    }

    #[test]
    fn prompt_lists_detected_targets_and_reprompts() {
        let detected = ["agents", "codex"];
        let mut input = Cursor::new(b"9\n1\n".to_vec());
        let mut out: Vec<u8> = Vec::new();
        let chosen = prompt_targets(&detected, &mut input, &mut out).unwrap();
        assert_eq!(chosen, vec!["agents"]);
        let rendered = String::from_utf8(out).unwrap();
        assert!(rendered.contains("  1. agents"));
        assert!(rendered.contains("  2. codex"));
        assert!(rendered.contains("  3. all"));
        assert!(rendered.contains("沒有這個編號"));
    }

    #[test]
    fn prompt_expands_all_to_detected_targets() {
        let detected = ["agents", "codex"];
        let mut input = Cursor::new(b"all\n".to_vec());
        let mut out: Vec<u8> = Vec::new();
        assert_eq!(
            prompt_targets(&detected, &mut input, &mut out).unwrap(),
            vec!["agents", "codex"]
        );
    }

    #[test]
    fn all_without_detected_targets_covers_every_target() {
        let chosen = expand_targets(&[], true, &[]).unwrap();
        assert_eq!(chosen, SKILL_TARGETS.to_vec());
    }

    #[test]
    fn choose_targets_prefers_explicit_flags() {
        let base = ertangle_test_support::temp_dir("skill-choose");
        let mut input = Cursor::new(Vec::new());
        let mut out: Vec<u8> = Vec::new();
        let chosen = choose_targets(
            &base,
            false,
            &["opencode".to_string()],
            false,
            false,
            &mut input,
            &mut out,
        )
        .unwrap();
        assert_eq!(chosen, vec!["opencode"]);
    }

    #[test]
    fn non_interactive_fallback_uses_single_detected_or_claude() {
        let base = ertangle_test_support::temp_dir("skill-fallback");
        let mut input = Cursor::new(Vec::new());
        let mut out: Vec<u8> = Vec::new();
        let empty = choose_targets(&base, false, &[], false, false, &mut input, &mut out).unwrap();
        assert_eq!(empty, vec!["claude"]);

        std::fs::create_dir_all(base.join(".agents")).unwrap();
        let single = choose_targets(&base, false, &[], false, false, &mut input, &mut out).unwrap();
        assert_eq!(single, vec!["agents"]);

        std::fs::create_dir_all(base.join(".codex")).unwrap();
        let multiple =
            choose_targets(&base, false, &[], false, false, &mut input, &mut out).unwrap();
        assert_eq!(multiple, vec!["claude"]);
    }

    #[test]
    fn multi_target_install_and_uninstall_in_temp_dir() {
        let base = ertangle_test_support::temp_dir("skillcli-multi");
        let chosen = vec!["claude".to_string(), "opencode".to_string()];
        let installed = install_targets(&base, false, &chosen).unwrap();
        assert_eq!(installed.len(), 2);
        assert!(base.join(".claude/skills/ertangle-ade/SKILL.md").is_file());
        assert!(base
            .join(".opencode/skills/ertangle-ade/SKILL.md")
            .is_file());

        let removed = uninstall_targets(&base, false, &chosen).unwrap();
        assert_eq!(removed.len(), 2);
        assert!(removed.iter().all(|line| line.contains("已移除 skill")));
        assert!(!base.join(".claude/skills/ertangle-ade").exists());
        assert!(!base.join(".opencode/skills/ertangle-ade").exists());

        // Uninstalling again still reports one line per target without failing.
        let missing = uninstall_targets(&base, false, &chosen).unwrap();
        assert_eq!(missing.len(), 2);
        assert!(missing.iter().all(|line| line.contains("沒有安裝 skill")));
    }

    #[test]
    fn global_opencode_uses_config_dir() {
        let base = ertangle_test_support::temp_dir("skillcli-global");
        install_targets(&base, true, &["opencode".to_string()]).unwrap();
        let path = base.join(".config/opencode/skills/ertangle-ade/SKILL.md");
        assert!(path.is_file());
        uninstall_targets(&base, true, &["opencode".to_string()]).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn non_interactive_default_falls_back_to_claude() {
        let base = ertangle_test_support::temp_dir("skillcli-show");
        let shown = choose_targets(
            &base,
            false,
            &[],
            false,
            false,
            &mut Cursor::new(Vec::new()),
            &mut Vec::new(),
        )
        .unwrap();
        assert_eq!(shown, vec!["claude"]);
        assert!(skill::SKILL_MD.contains("ertangle-ade"));
    }

    #[test]
    fn cli_install_uses_project_scoping() {
        // `install_cmd` keeps the CLI shape exercised by the parser tests in main.rs.
        let cmd = install_cmd(&["codex"], false, false);
        assert!(matches!(
            cmd,
            SkillCmd::Install { ref targets, all: false, global: false, project: true }
                if targets == &["codex".to_string()]
        ));
    }
}
