use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::net::UnixListener;

use super::*;

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

fn record(source: &str) -> String {
    format!(
        r#"{{"installs":{{"other 1.0.0 (registry+x)":{{"bins":["other"]}},"ertangle 1.6.0 ({source})":{{"bins":["ertangle"]}}}}}}"#
    )
}

#[test]
fn detects_each_installation_method() {
    let exe = Path::new("/r/bin/ertangle");
    let root = PathBuf::from("/r");
    let registry = record("registry+https://github.com/rust-lang/crates.io-index");
    let sparse = record("sparse+https://index.crates.io/");
    let git = record("git+https://github.com/single9/ertangle?tag=v1.6.0#abc123");
    let path = record("path+file:///src/ertangle");

    assert_eq!(detect(true, exe, None), Method::Script);
    assert_eq!(
        detect(true, exe, Some(&registry)),
        Method::Binstall { root: root.clone() }
    );
    for r in [&registry, &sparse] {
        assert_eq!(
            detect(false, exe, Some(r)),
            Method::CargoRegistry { root: root.clone() }
        );
    }
    assert_eq!(
        detect(false, exe, Some(&git)),
        Method::CargoGit {
            root,
            url: "https://github.com/single9/ertangle".into()
        }
    );
    assert_eq!(detect(false, exe, Some(&path)), Method::Source);
    assert_eq!(detect(false, exe, None), Method::Source);
}

#[test]
fn ignores_malformed_and_unrelated_records() {
    let exe = Path::new("/r/bin/ertangle");
    for bad in [
        "not json",
        "{}",
        r#"{"installs":[]}"#,
        r#"{"installs":{"x 1 (y)":{"bins":["x"]}}}"#,
    ] {
        assert_eq!(detect(true, exe, Some(bad)), Method::Script);
        assert_eq!(detect(false, exe, Some(bad)), Method::Source);
    }
}

#[test]
fn reads_only_the_record_beside_the_binary() {
    // A stale record in another root, such as `~/.cargo` for a binary in `~/.local/bin`.
    let home = ertangle_test_support::temp_dir("update-test");
    let exe = home.join(".local/bin/ertangle");
    assert_eq!(
        record_path(&exe, ".crates2.json"),
        Some(home.join(".local/.crates2.json"))
    );
    assert_eq!(
        record_path(&home.join("target/release/ertangle"), ".crates2.json"),
        None
    );
}

#[test]
fn falls_back_to_the_older_cargo_record() {
    let home = ertangle_test_support::temp_dir("update-test");
    let exe = home.join("bin/ertangle");
    let source = "registry+https://github.com/rust-lang/crates.io-index";
    let old = format!("[v1]\n\"ertangle 1.6.0 ({source})\" = [\"ertangle\"]\n");
    fs::write(home.join(".crates.toml"), &old).unwrap();
    assert_eq!(record_source(&old).as_deref(), Some(source));
    assert_ne!(method_of(&exe), Method::Source);
    // A record without ertangle does not hide the other file.
    fs::write(home.join(".crates2.json"), r#"{"installs":{}}"#).unwrap();
    assert_ne!(method_of(&exe), Method::Source);
}

#[test]
fn compares_versions() {
    assert!(v("1.10.0") > v("1.9.9"));
    assert!(v("v2.0.0") > v("1.99.99"));
    assert!(v("1.2.0") > v("1.2.0-rc.1"));
    assert!(v("1.2.0-rc.10") > v("1.2.0-rc.2"));
    assert_eq!(v("1.2.3+abc"), v("1.2.3"));
    for bad in ["", "1.2", "1.2.3.4", "a.b.c", "1.2.3-", "1.2.3-;rm"] {
        assert_eq!(Version::parse(bad), None, "{bad}");
    }
}

#[test]
fn never_offers_an_older_or_equal_version() {
    let plan = |latest| Plan {
        method: Method::Script,
        current: v("1.5.0"),
        latest: Some(v(latest)),
        exe: PathBuf::from("/nonexistent/bin/ertangle"),
    };
    assert!(plan("1.5.0").upgrade().is_none());
    assert!(plan("1.4.0").upgrade().is_none());
    assert!(install(&plan("1.4.0"), Output::Capture, &Env::default()).is_err());
}

#[test]
fn tells_an_older_daemon_from_a_current_one() {
    assert!(is_older("1.0.0+abc", &v("1.1.0")));
    assert!(!is_older("1.1.0+abc", &v("1.1.0")));
    assert!(!is_older("1.2.0", &v("1.1.0")));
    assert!(!is_older("garbage", &v("1.1.0")));
}

#[test]
fn parses_latest_version_replies() {
    let url = "https://github.com/single9/ertangle/releases/tag/v1.16.0";
    assert_eq!(version_from_tag_url(url), Some(v("1.16.0")));
    assert_eq!(
        version_from_tag_url(&format!("{url} [following]")),
        Some(v("1.16.0"))
    );
    assert_eq!(version_from_tag_url("https://github.com/login"), None);
    let json = r#"{"crate":{"max_stable_version":"1.15.0"}}"#;
    assert_eq!(version_from_crate_json(json), Some(v("1.15.0")));
    assert_eq!(version_from_crate_json("<html>"), None);
}

#[test]
fn builds_exact_cargo_commands() {
    let root = PathBuf::from("/r");
    let line = |m| {
        let args = cargo_args(&m, &v("1.7.0")).unwrap();
        args.join(OsStr::new(" ")).into_string().unwrap()
    };
    assert_eq!(
        line(Method::Binstall { root: root.clone() }),
        "binstall ertangle --version =1.7.0 --no-confirm --locked --force --root /r"
    );
    assert_eq!(
        line(Method::CargoRegistry { root: root.clone() }),
        "install ertangle --version =1.7.0 --locked --force --root /r"
    );
    assert_eq!(
        line(Method::CargoGit {
            root,
            url: "https://example.invalid/r".into()
        }),
        "install --git https://example.invalid/r --tag v1.7.0 ertangle --locked --force --root /r"
    );
}

#[test]
fn missing_cargo_is_one_line() {
    let env = Env {
        vars: vec![(
            "PATH",
            ertangle_test_support::temp_dir("update-test").into(),
        )],
    };
    let method = Method::CargoRegistry { root: "/r".into() };
    let err = run_cargo(&method, Path::new("/"), &[], Output::Capture, &env).unwrap_err();
    assert!(err.to_string().contains("cargo"));
    assert_eq!(err.to_string().lines().count(), 1);
}

const OLD: &[u8] = b"old binary";

/// A release served by a fake `curl` in a `PATH` that only holds what `install.sh` needs.
struct Sandbox {
    root: PathBuf,
    exe: PathBuf,
    env: Env,
}

fn sh(script: &str, dir: &Path) {
    let status = Command::new("sh")
        .args(["-ec", script])
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success(), "{script}");
}

/// Puts a release whose binary runs `body` into `fixtures`.
fn publish(fixtures: &Path, body: &str) {
    fs::write(fixtures.join("binary"), format!("#!/bin/sh\n{body}\n")).unwrap();
    sh(
        r#"for a in linux-x86_64 linux-arm64 macos-x86_64 macos-arm64; do
  cp binary ertangle-$a
  chmod 755 ertangle-$a
  tar -czf ertangle-$a.tar.gz ertangle-$a
  (sha256sum ertangle-$a.tar.gz 2>/dev/null || shasum -a 256 ertangle-$a.tar.gz) > ertangle-$a.tar.gz.sha256
done"#,
        fixtures,
    );
}

fn find_tool(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

impl Sandbox {
    fn new(sha_tool: bool) -> Self {
        let root = ertangle_test_support::temp_dir("update-test");
        let (tools, fixtures, bin) = (root.join("tools"), root.join("fx"), root.join("bin"));
        for dir in [&tools, &fixtures, &bin] {
            fs::create_dir_all(dir).unwrap();
        }
        let mut names = vec![
            "sh", "tar", "gzip", "uname", "awk", "mktemp", "mkdir", "chmod", "mv", "cp", "rm",
            "ln", "readlink",
        ];
        if sha_tool {
            names.push(if find_tool("sha256sum").is_some() {
                "sha256sum"
            } else {
                "shasum"
            });
        }
        for name in names {
            symlink(find_tool(name).unwrap(), tools.join(name)).unwrap();
        }
        // Written by a child, so no write handle of ours can make its execution fail.
        sh(
            "printf '%s\\n' '#!/bin/sh' 'cp \"$FIXTURES/${2##*/}\" \"$4\"' > curl; chmod 755 curl",
            &tools,
        );
        publish(&fixtures, r#"echo "ertangle 9.9.9""#);
        let exe = bin.join("ertangle");
        fs::write(&exe, OLD).unwrap();
        let env = Env {
            vars: vec![
                ("PATH", tools.into()),
                ("HOME", root.clone().into()),
                ("FIXTURES", fixtures.into()),
            ],
        };
        Self { root, exe, env }
    }

    fn install(&self) -> Result<Outcome> {
        let plan = Plan {
            method: Method::Script,
            current: v("1.0.0"),
            latest: Some(v("9.9.9")),
            exe: self.exe.clone(),
        };
        install(&plan, Output::Capture, &self.env)
    }

    fn bin_entries(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.root.join("bin"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn assert_untouched(&self, expected_in_error: &str) {
        let err = self.install().unwrap_err().to_string();
        assert!(err.contains(expected_in_error), "{err}");
        assert_eq!(err.lines().count(), 1);
        assert_eq!(fs::read(&self.exe).unwrap(), OLD);
        assert_eq!(self.bin_entries(), ["ertangle"]);
    }
}

#[test]
fn script_replaces_the_binary_and_links_ert() {
    let sandbox = Sandbox::new(true);
    let outcome = sandbox.install().unwrap();
    assert_eq!(outcome.installed, "9.9.9");
    assert_eq!(sandbox.bin_entries(), ["ert", "ertangle"]);
    let link = fs::read_link(sandbox.root.join("bin/ert")).unwrap();
    assert_eq!(link, Path::new("ertangle"));
}

#[test]
fn script_leaves_a_foreign_ert_alone() {
    let sandbox = Sandbox::new(true);
    let ert = sandbox.root.join("bin/ert");
    fs::write(&ert, "someone else").unwrap();
    let outcome = sandbox.install().unwrap();
    assert!(outcome.log.contains("left as is"), "{}", outcome.log);
    assert_eq!(fs::read_to_string(ert).unwrap(), "someone else");
}

#[test]
fn wrong_checksum_keeps_the_old_binary() {
    let sandbox = Sandbox::new(true);
    sh(
        "for f in *.sha256; do echo '0000  x' > $f; done",
        &sandbox.root.join("fx"),
    );
    sandbox.assert_untouched("checksum mismatch");
}

#[test]
fn a_binary_that_cannot_run_keeps_the_old_one() {
    let sandbox = Sandbox::new(true);
    publish(&sandbox.root.join("fx"), "exit 1");
    sandbox.assert_untouched("does not run on this system");
}

#[test]
fn cargo_runs_outside_the_current_project() {
    let sandbox = Sandbox::new(true);
    sh(
        "printf '%s\\n' '#!/bin/sh' 'pwd -P' > cargo; chmod 755 cargo",
        &sandbox.root.join("tools"),
    );
    let method = Method::CargoRegistry {
        root: sandbox.root.clone(),
    };
    let bin = sandbox.root.join("bin");
    let log = run_cargo(&method, &bin, &[], Output::Capture, &sandbox.env).unwrap();
    assert_eq!(Path::new(log.trim()), bin);
}

#[test]
fn missing_sha_tool_keeps_the_old_binary() {
    Sandbox::new(false).assert_untouched("sha256sum/shasum not found");
}

#[test]
fn unwritable_directory_keeps_the_old_binary() {
    let sandbox = Sandbox::new(true);
    let bin = sandbox.root.join("bin");
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o555)).unwrap();
    // Root ignores the mode, which leaves nothing to test.
    if ensure_writable(&bin).is_err() {
        sandbox.assert_untouched("bin");
    }
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn renamed_binary_is_refused() {
    let mut sandbox = Sandbox::new(true);
    let renamed = sandbox.root.join("bin/ertangle-linux");
    fs::rename(&sandbox.exe, &renamed).unwrap();
    sandbox.exe = renamed;
    assert!(sandbox.install().is_err());
    assert_eq!(sandbox.bin_entries(), ["ertangle-linux"]);
}

#[test]
fn reads_the_daemon_version_from_its_greeting() {
    let dir = ertangle_test_support::temp_dir("update-test");
    let socket = dir.join("s");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(conn.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        conn.write_all(b"{\"ev\":\"ready\",\"pid\":1,\"version\":\"1.0.0+a\"}\n")
            .unwrap();
    });
    assert_eq!(daemon_version_at(&socket, None).as_deref(), Some("1.0.0+a"));
    server.join().unwrap();
    assert_eq!(daemon_version_at(&dir.join("none"), None), None);
}

#[test]
fn only_one_update_runs_at_a_time() {
    let dir = ertangle_test_support::temp_dir("update-test");
    let first = lock(&dir).unwrap();
    assert!(lock(&dir).is_err());
    drop(first);
    assert!(lock(&dir).is_ok());
}

#[test]
fn a_detached_update_reports_the_version_or_the_reason() {
    let dir = ertangle_test_support::temp_dir("update-test");
    let run = |body: &str| {
        let line = format!("printf '%s\\n' '#!/bin/sh' '{body}' > ertangle; chmod 755 ertangle");
        sh(&line, &dir);
        let plan = Plan {
            method: Method::Script,
            current: v("1.0.0"),
            latest: Some(v("9.9.9")),
            exe: dir.join("ertangle"),
        };
        run_logged(&plan, &dir.join("update.log")).map_err(|e| e.to_string())
    };
    assert_eq!(run("echo ertangle 9.9.9").as_deref(), Ok("9.9.9"));
    let script = "echo working; echo Error: no space >&2; exit 1";
    assert_eq!(run(script).unwrap_err(), "no space");
    let cargo = "echo error: linker failed >&2; echo Error: exit status 101 >&2; exit 1";
    assert_eq!(run(cargo).unwrap_err(), "error: linker failed");
}
