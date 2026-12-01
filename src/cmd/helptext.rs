//! `--help` translation. clap help text comes from doc comments, which `xtr` cannot extract, so this works in two steps:
//!
//! 1. `ertangle __help-strings` walks the command tree and prints all help strings into `help_strings.rs`
//!    (each wrapped in `tr_noop!` so `xtr` can extract it); `scripts/i18n-extract.sh` regenerates it.
//! 2. At runtime, [`localize`] replaces each help string in the command tree with its translation (keeping original if missing).

use clap::Command;
use std::collections::BTreeSet;

mod help_strings;

/// Replace help strings across the entire command tree with translations for the current language.
pub(crate) fn localize(cmd: Command) -> Command {
    let tr = |s: String| ertangle_core::tr_dyn!(s.as_str());
    let mut cmd = cmd;
    if let Some(a) = cmd.get_about().map(|s| s.to_string()) {
        cmd = cmd.about(tr(a));
    }
    if let Some(a) = cmd.get_long_about().map(|s| s.to_string()) {
        cmd = cmd.long_about(tr(a));
    }
    let ids: Vec<_> = cmd.get_arguments().map(|a| a.get_id().clone()).collect();
    for id in ids {
        cmd = cmd.mut_arg(id, |mut a| {
            if let Some(h) = a.get_help().map(|s| s.to_string()) {
                a = a.help(tr(h));
            }
            if let Some(h) = a.get_long_help().map(|s| s.to_string()) {
                a = a.long_help(tr(h));
            }
            a
        });
    }
    let subs: Vec<String> = cmd
        .get_subcommands()
        .map(|s| s.get_name().to_string())
        .collect();
    for name in subs {
        cmd = cmd.mut_subcommand(name, localize);
    }
    cmd
}

fn collect(cmd: &Command, out: &mut BTreeSet<String>) {
    for s in [cmd.get_about(), cmd.get_long_about()]
        .into_iter()
        .flatten()
    {
        out.insert(s.to_string());
    }
    for a in cmd.get_arguments() {
        for s in [a.get_help(), a.get_long_help()].into_iter().flatten() {
            out.insert(s.to_string());
        }
    }
    for s in cmd.get_subcommands() {
        collect(s, out);
    }
}

/// Print the contents of `help_strings.rs` (`ertangle __help-strings > src/cmd/helptext/help_strings.rs`).
pub(crate) fn dump(cmd: &Command) {
    let mut set = BTreeSet::new();
    collect(cmd, &mut set);
    println!("//! 由 `ertangle __help-strings` 產生，請勿手改；用 `make i18n-extract` 更新。");
    println!("//! 只是讓 xtr 抽得到 clap 的說明文字，執行時期不使用。");
    println!();
    println!("#[expect(dead_code, reason = \"供 i18n 工具萃取字串使用，執行時期不直接參照\")]");
    println!("pub(super) const HELP_STRINGS: &[&str] = &[");
    for s in set {
        println!("    ertangle_core::tr_noop!({s:?}),");
    }
    println!("];");
}

#[cfg(test)]
mod tests {
    use super::*;
    use ertangle_core::i18n::{set_language, Language};

    #[test]
    fn localize_translates_about_args_and_subcommands() {
        let cmd = Command::new("t").about("啟動 TUI (預設行為)").subcommand(
            Command::new("s")
                .about("列出所有 session")
                .arg(
                    clap::Arg::new("a")
                        .long("a")
                        .help("附加檔案或圖片 (可重複)"),
                )
                .arg(clap::Arg::new("b").long("b").help("沒有翻譯的說明")),
        );
        set_language(Language::En).unwrap();
        let l = localize(cmd.clone());
        set_language(Language::ZhTw).unwrap();
        assert_eq!(
            l.get_about().unwrap().to_string(),
            "Start the TUI (default behavior)"
        );
        let s = l.find_subcommand("s").unwrap();
        assert_eq!(s.get_about().unwrap().to_string(), "List all sessions");
        let help = |c: &Command, id: &str| {
            c.get_arguments()
                .find(|a| a.get_id() == id)
                .and_then(|a| a.get_help())
                .map(|h| h.to_string())
        };
        assert_eq!(
            help(s, "a").as_deref(),
            Some("Attach files or images (repeatable)")
        );
        // Missing translation falls back to original text.
        assert_eq!(help(s, "b").as_deref(), Some("沒有翻譯的說明"));
    }
}
