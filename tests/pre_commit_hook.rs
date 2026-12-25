//! `scripts/setup-hooks.sh` 安裝的 commit hook 整合測試。
//!
//! `cargo` 與 `make` 以 stub 取代 (記錄呼叫內容)，`git` 與 `rustfmt` 使用真實程式。

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const FORMATTED: &str = "fn main() {}\n";
const UNFORMATTED: &str = "fn  main( ) {}\n";
const WORKTREE: &str = ".ertangle/wt/ses_test";

struct Repo {
    tmp: tempfile::TempDir,
}

impl Repo {
    fn new() -> Self {
        let repo = Repo {
            tmp: tempfile::tempdir().unwrap(),
        };
        let stubs = repo.tmp.path().join("stubs");
        fs::create_dir(&stubs).unwrap();
        for tool in ["cargo", "make"] {
            let stub = stubs.join(tool);
            fs::write(&stub, "#!/bin/sh\necho \"${0##*/} $*\" >> \"$HOOK_LOG\"\n").unwrap();
            fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let main = repo.main();
        fs::create_dir_all(main.join("scripts")).unwrap();
        for script in ["pre-commit.sh", "setup-hooks.sh", "deny-check.sh"] {
            let src = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("scripts")
                .join(script);
            fs::copy(src, main.join("scripts").join(script)).unwrap();
        }
        repo.git(&main, &["init", "-q", "-b", "main"]);
        repo.git(&main, &["add", "."]);
        repo.git(&main, &["commit", "-q", "-m", "init"]);
        repo.git(
            &main,
            &["worktree", "add", "-q", WORKTREE, "-b", "ertangle/ses_test"],
        );
        // 從 worktree 安裝，確認 hooks 會裝到共用的目錄。
        let out = repo
            .cmd("sh", &repo.worker())
            .arg("scripts/setup-hooks.sh")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        repo
    }

    fn main(&self) -> PathBuf {
        self.tmp.path().join("repo")
    }

    fn worker(&self) -> PathBuf {
        self.main().join(WORKTREE)
    }

    fn cmd(&self, program: &str, dir: &Path) -> Command {
        let root = self.tmp.path();
        let path = std::env::join_paths(
            std::iter::once(root.join("stubs"))
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let mut cmd = Command::new(program);
        cmd.current_dir(dir)
            .env_remove("ERTANGLE_FULL_HOOK")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("PATH", path)
            .env("HOOK_LOG", root.join("hook.log"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com");
        // rustup 的 rustfmt proxy 需要原本的 HOME，因此不覆寫。
        cmd
    }

    fn git(&self, dir: &Path, args: &[&str]) {
        let out = self.cmd("git", dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    /// 寫入並 stage `main.rs` 後 commit，回傳是否成功與 stub 被呼叫的紀錄。
    fn commit(&self, dir: &Path, source: &str, subject: &str, full: bool) -> (bool, String) {
        let log = self.tmp.path().join("hook.log");
        fs::write(&log, "").unwrap();
        fs::write(dir.join("main.rs"), source).unwrap();
        self.git(dir, &["add", "main.rs"]);
        let mut cmd = self.cmd("git", dir);
        if full {
            cmd.env("ERTANGLE_FULL_HOOK", "1");
        }
        let out = cmd.args(["commit", "-q", "-m", subject]).output().unwrap();
        (out.status.success(), fs::read_to_string(log).unwrap())
    }
}

const FULL_CHECKS: &str = "cargo fmt --check\n\
                           cargo clippy --all-targets -- -D warnings\n\
                           make i18n-check\n\
                           cargo deny --version\n\
                           cargo deny check advisories sources\n";

#[test]
fn main_branch_runs_full_checks_even_for_wip() {
    let repo = Repo::new();
    let (ok, log) = repo.commit(&repo.main(), FORMATTED, "wip: main", false);
    assert!(ok);
    assert_eq!(log, FULL_CHECKS);
}

#[test]
fn worker_branch_checks_only_staged_format() {
    let repo = Repo::new();
    let (ok, log) = repo.commit(&repo.worker(), UNFORMATTED, "feat: bad", false);
    assert!(!ok);
    assert_eq!(log, "");

    let (ok, log) = repo.commit(&repo.worker(), FORMATTED, "feat: good", false);
    assert!(ok);
    assert_eq!(log, "");
}

#[test]
fn worker_wip_commit_skips_checks() {
    let repo = Repo::new();
    for (i, subject) in ["wip", "WIP: half done", "wip(tui): x"].iter().enumerate() {
        let source = format!("{UNFORMATTED}// {i}\n");
        let (ok, log) = repo.commit(&repo.worker(), &source, subject, false);
        assert!(ok, "{subject}");
        assert_eq!(log, "");
    }
    let (ok, _) = repo.commit(&repo.worker(), UNFORMATTED, "wipe: not wip", false);
    assert!(!ok);
}

#[test]
fn worktree_path_marks_worker_on_other_branch() {
    let repo = Repo::new();
    repo.git(&repo.worker(), &["switch", "-q", "-c", "topic"]);
    let (ok, log) = repo.commit(&repo.worker(), FORMATTED, "feat: topic", false);
    assert!(ok);
    assert_eq!(log, "");
}

#[test]
fn env_override_forces_full_checks_on_worker_branch() {
    let repo = Repo::new();
    let (ok, log) = repo.commit(&repo.worker(), FORMATTED, "wip: full", true);
    assert!(ok);
    assert_eq!(log, FULL_CHECKS);
}

#[test]
fn merge_commit_is_not_checked() {
    let repo = Repo::new();
    let (ok, _) = repo.commit(&repo.worker(), FORMATTED, "feat: worker", false);
    assert!(ok);
    let log = repo.tmp.path().join("hook.log");
    fs::write(&log, "").unwrap();
    repo.git(
        &repo.main(),
        &["merge", "-q", "--no-ff", "-m", "merge", "ertangle/ses_test"],
    );
    assert_eq!(fs::read_to_string(log).unwrap(), "");
}
