//! Start the daemon at boot: a systemd user unit on Linux, a LaunchAgent on macOS.
//!
//! The state is whatever is on disk, so reading it needs no external command. Turning it on or
//! off never starts or stops a daemon.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use tr::tr;

/// Set in the generated files, see [`take_env`].
pub(crate) const ENV: &str = "ERTANGLE_AUTOSTART";

const MARKER: &str = "Managed by `ertangle autostart`";
const UNIT: &str = "ertangle.service";
const LABEL: &str = "com.github.single9.ertangle";

/// Variables of the shell running `on` that the daemon gets besides `PATH`. Nothing else is
/// copied, because the environment may hold secrets.
const COPIED_VARS: &[&str] = &[
    "XDG_CONFIG_HOME",
    "XDG_STATE_HOME",
    "ERTANGLE_SOCKET",
    "LANG",
    "LC_ALL",
    "LC_MESSAGES",
];

/// Whether this daemon was started by the boot entry. Removes the variable, so that agents do not
/// pass it on to daemons of their own. Call it before starting any thread.
pub(crate) fn take_env() -> bool {
    let set = std::env::var_os(ENV).is_some();
    std::env::remove_var(ENV);
    set
}

/// The service manager of the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Systemd,
    Launchd,
}

/// When an enabled daemon starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Boot,
    Login,
}

/// What is on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub enabled: bool,
    pub trigger: Trigger,
    pub path: PathBuf,
    /// The executable recorded in the file, when it no longer exists.
    pub missing_exe: Option<PathBuf>,
}

/// Result of [`Autostart::on`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enabled {
    pub path: PathBuf,
    pub trigger: Trigger,
    /// Set when linger could not be enabled, so the daemon only starts at login.
    pub linger_error: Option<LingerError>,
}

/// Why linger could not be enabled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LingerError {
    pub reason: String,
    /// The command to run by hand.
    pub command: String,
}

/// Result of [`Autostart::off`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Disabled {
    /// False when it was off already.
    pub was_on: bool,
    /// Linger is left as it is, other user services may rely on it.
    pub linger: bool,
}

struct CommandResult {
    success: bool,
    stderr: String,
}

type Runner = Box<dyn Fn(&str, &[&str]) -> io::Result<CommandResult>>;
type Lookup = Box<dyn Fn(&str) -> Option<OsString>>;

/// Directories and external commands, so tests never touch the real service manager.
pub struct Autostart {
    platform: Platform,
    home: PathBuf,
    state_dir: PathBuf,
    linger_file: PathBuf,
    user: String,
    exe: PathBuf,
    var: Lookup,
    run: Runner,
}

impl Autostart {
    /// The real machine.
    pub fn system() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|h| h.is_absolute())
            .ok_or_else(|| anyhow!(tr!("找不到家目錄 (HOME 未設定)")))?;
        let user = nix::unistd::User::from_uid(nix::unistd::getuid())
            .ok()
            .flatten()
            .map(|u| u.name)
            .ok_or_else(|| anyhow!(tr!("找不到目前的使用者名稱")))?;
        Ok(Self {
            platform: if cfg!(target_os = "macos") {
                Platform::Launchd
            } else {
                Platform::Systemd
            },
            home,
            state_dir: crate::state_dir(),
            linger_file: Path::new("/var/lib/systemd/linger").join(&user),
            user,
            exe: crate::current_exe_path().with_context(|| tr!("取得自身執行檔路徑失敗"))?,
            var: Box::new(|name| std::env::var_os(name)),
            run: Box::new(|program, args| {
                let out = std::process::Command::new(program)
                    .args(args)
                    .stdin(std::process::Stdio::null())
                    .output()?;
                Ok(CommandResult {
                    success: out.status.success(),
                    stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
                })
            }),
        })
    }

    /// The file that makes the daemon start.
    pub fn path(&self) -> PathBuf {
        match self.platform {
            Platform::Systemd => self.unit_dir().join(UNIT),
            Platform::Launchd => self
                .home
                .join("Library/LaunchAgents")
                .join(format!("{LABEL}.plist")),
        }
    }

    fn unit_dir(&self) -> PathBuf {
        (self.var)("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|d| d.is_absolute())
            .unwrap_or_else(|| self.home.join(".config"))
            .join("systemd/user")
    }

    fn trigger(&self) -> Trigger {
        match self.platform {
            Platform::Systemd if self.linger_file.exists() => Trigger::Boot,
            _ => Trigger::Login,
        }
    }

    /// Reads files only.
    pub fn status(&self) -> Status {
        let path = self.path();
        let ours = std::fs::read_to_string(&path)
            .ok()
            .filter(|text| is_ours(text));
        let linked = match self.platform {
            Platform::Systemd => self
                .unit_dir()
                .join("default.target.wants")
                .join(UNIT)
                .symlink_metadata()
                .is_ok(),
            Platform::Launchd => true,
        };
        let missing_exe = ours
            .as_deref()
            .and_then(|text| recorded_exe(self.platform, text))
            .filter(|exe| !exe.exists());
        Status {
            enabled: ours.is_some() && linked,
            trigger: self.trigger(),
            path,
            missing_exe,
        }
    }

    /// The current content of the file, `None` when there is none. Fails for a file that was not
    /// written by ertangle, which must not be overwritten or removed.
    fn read_own(&self, path: &Path) -> Result<Option<String>> {
        if path.symlink_metadata().is_err() {
            return Ok(None);
        }
        match std::fs::read_to_string(path) {
            Ok(text) if is_ours(&text) => Ok(Some(text)),
            _ => bail!(
                "{}",
                tr!(
                    "{path} 不是 ertangle 建立的檔案，未做任何變更。請先自行移除或改名",
                    path = path.display().to_string()
                )
            ),
        }
    }

    /// Writes the file, or refreshes it, and enables it.
    pub fn on(&self) -> Result<Enabled> {
        let path = self.path();
        let previous = self.read_own(&path)?;
        let text = self.file_text()?;
        if self.platform == Platform::Launchd {
            // launchd does not create the directory of the log file.
            std::fs::create_dir_all(&self.state_dir)
                .with_context(|| tr!("建立 {dir} 失敗", dir = format!("{:?}", self.state_dir)))?;
            write_atomic(&path, &text)?;
            return Ok(Enabled {
                path,
                trigger: Trigger::Login,
                linger_error: None,
            });
        }
        // Fails without systemd or a user manager, before anything is written.
        self.systemctl(&["daemon-reload"])?;
        write_atomic(&path, &text)?;
        if let Err(e) = self
            .systemctl(&["daemon-reload"])
            .and_then(|()| self.systemctl(&["enable", UNIT]))
        {
            // The error being returned matters more than a failed cleanup.
            let _ = match &previous {
                Some(old) => write_atomic(&path, old),
                None => std::fs::remove_file(&path).map_err(Into::into),
            };
            let _ = self.systemctl(&["daemon-reload"]);
            return Err(e);
        }
        let linger_error = self.enable_linger().err().map(|e| LingerError {
            reason: e.to_string(),
            command: format!("sudo loginctl enable-linger {}", self.user),
        });
        Ok(Enabled {
            path,
            trigger: if linger_error.is_some() {
                Trigger::Login
            } else {
                Trigger::Boot
            },
            linger_error,
        })
    }

    /// Disables and removes the file. A running daemon goes on.
    pub fn off(&self) -> Result<Disabled> {
        let path = self.path();
        let was_on = self.read_own(&path)?.is_some();
        if was_on {
            if self.platform == Platform::Systemd {
                self.systemctl(&["disable", UNIT])?;
            }
            std::fs::remove_file(&path)
                .with_context(|| tr!("無法移除 {path}", path = path.display().to_string()))?;
            if self.platform == Platform::Systemd {
                // The file is gone, so it is off even if systemd has not noticed yet.
                let _ = self.systemctl(&["daemon-reload"]);
            }
        }
        Ok(Disabled {
            was_on,
            linger: self.platform == Platform::Systemd && self.linger_file.exists(),
        })
    }

    fn systemctl(&self, args: &[&str]) -> Result<()> {
        let mut full = vec!["--user"];
        full.extend_from_slice(args);
        self.command("systemctl", &full)
    }

    fn enable_linger(&self) -> Result<()> {
        if self.linger_file.exists() {
            return Ok(());
        }
        self.command("loginctl", &["enable-linger"])
    }

    fn command(&self, program: &str, args: &[&str]) -> Result<()> {
        let line = format!("{program} {}", args.join(" "));
        let out = (self.run)(program, args)
            .with_context(|| tr!("無法執行 `{command}`", command = line.clone()))?;
        if !out.success {
            bail!(
                "{}",
                tr!(
                    "`{command}` 失敗：{reason}",
                    command = line,
                    reason = out.stderr
                )
            );
        }
        Ok(())
    }

    /// `PATH` without relative, missing and duplicate entries.
    fn search_path(&self) -> Option<String> {
        let path = (self.var)("PATH")?;
        let mut seen = std::collections::HashSet::new();
        let dirs: Vec<String> = std::env::split_paths(&path)
            .filter(|d| d.is_absolute() && d.is_dir())
            .filter_map(|d| d.to_str().map(str::to_string))
            .filter(|d| !has_control(d) && seen.insert(d.clone()))
            .collect();
        (!dirs.is_empty()).then(|| dirs.join(":"))
    }

    fn environment(&self) -> Vec<(&'static str, String)> {
        let value = |name: &str| {
            (self.var)(name)
                .and_then(|v| v.into_string().ok())
                .filter(|v| !v.is_empty() && !has_control(v))
        };
        let mut vars = vec![(ENV, "1".to_string())];
        vars.extend(self.search_path().map(|p| ("PATH", p)));
        vars.extend(
            COPIED_VARS
                .iter()
                .filter_map(|name| value(name).map(|v| (*name, v))),
        );
        if self.platform == Platform::Systemd {
            vars.extend(
                crate::DAEMON_MALLOC_ENV
                    .iter()
                    .map(|(k, default)| (*k, value(k).unwrap_or_else(|| (*default).to_string()))),
            );
        }
        vars
    }

    fn file_text(&self) -> Result<String> {
        let exe = self.exe.to_str().filter(|e| !has_control(e));
        let Some(exe) = exe.filter(|_| self.exe.is_absolute()) else {
            bail!(
                "{}",
                tr!(
                    "無法以這個執行檔路徑設定自動執行：{path}",
                    path = self.exe.display().to_string()
                )
            );
        };
        match self.platform {
            Platform::Systemd => {
                // systemd refuses these in the path of a program, however they are escaped.
                if exe.contains(['"', '\'', '\\']) {
                    bail!(
                        "{}",
                        tr!(
                            "systemd 不接受含引號或反斜線的執行檔路徑：{path}",
                            path = exe
                        )
                    );
                }
                Ok(unit_text(exe, &self.environment()))
            }
            Platform::Launchd => Ok(plist_text(
                exe,
                &self.environment(),
                &self.home.to_string_lossy(),
                &self.state_dir.join("daemon.log").to_string_lossy(),
            )),
        }
    }
}

fn is_ours(text: &str) -> bool {
    text.lines().take(3).any(|line| line.contains(MARKER))
}

fn has_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

/// Escapes a value inside double quotes in a unit file.
fn unit_quote(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
}

fn unit_text(exe: &str, env: &[(&str, String)]) -> String {
    // systemd expands specifiers in the program path but no variables, so `$` stays as it is.
    let exe = exe.replace('%', "%%");
    let env: String = env
        .iter()
        .map(|(k, v)| format!("Environment=\"{k}={}\"\n", unit_quote(v)))
        .collect();
    format!(
        "# {MARKER}. Changes are lost on the next `ertangle autostart on`.\n\
         [Unit]\n\
         Description=ertangle daemon\n\
         StartLimitIntervalSec=600\n\
         StartLimitBurst=30\n\
         \n\
         [Service]\n\
         Type=exec\n\
         ExecStart=\"{exe}\" daemon\n\
         WorkingDirectory=%h\n\
         Restart=on-failure\n\
         RestartSec=10\n\
         OOMPolicy=continue\n\
         KillMode=mixed\n\
         {env}\
         \n\
         [Install]\n\
         WantedBy=default.target\n"
    )
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn xml_unescape(value: &str) -> String {
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn plist_text(exe: &str, env: &[(&str, String)], home: &str, log: &str) -> String {
    let env: String = env
        .iter()
        .map(|(k, v)| {
            format!(
                "    <key>{k}</key>\n    <string>{}</string>\n",
                xml_escape(v)
            )
        })
        .collect();
    let (exe, home, log) = (xml_escape(exe), xml_escape(home), xml_escape(log));
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- {MARKER}. Changes are lost on the next `ertangle autostart on`. -->
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
    <string>daemon</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>ThrottleInterval</key>
  <integer>10</integer>
  <key>WorkingDirectory</key>
  <string>{home}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
  <key>EnvironmentVariables</key>
  <dict>
{env}  </dict>
</dict>
</plist>
"#
    )
}

/// The executable a generated file starts.
fn recorded_exe(platform: Platform, text: &str) -> Option<PathBuf> {
    match platform {
        Platform::Systemd => {
            let line = text.lines().find_map(|l| l.strip_prefix("ExecStart=\""))?;
            let exe = line.strip_suffix("\" daemon")?;
            Some(PathBuf::from(exe.replace("%%", "%")))
        }
        Platform::Launchd => {
            let (_, args) = text.split_once("<key>ProgramArguments</key>")?;
            let (_, rest) = args.split_once("<string>")?;
            let (exe, _) = rest.split_once("</string>")?;
            Some(PathBuf::from(xml_unescape(exe)))
        }
    }
}

fn write_atomic(path: &Path, text: &str) -> Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let failed = || tr!("無法寫入 {path}", path = path.display().to_string());
    std::fs::create_dir_all(dir).with_context(failed)?;
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let written = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        // The write error is the one to report.
        let _ = std::fs::remove_file(&tmp);
    }
    written.with_context(failed)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    use super::*;

    type Calls = Rc<RefCell<Vec<String>>>;

    /// A fake machine under `root`. Commands whose line contains `failing` fail, and the program
    /// named `missing` does not exist.
    fn fake(
        root: &Path,
        platform: Platform,
        failing: &'static str,
        missing: &'static str,
    ) -> (Autostart, Calls) {
        let calls = Calls::default();
        let seen = calls.clone();
        let home = root.join("home");
        let units = home.join(".config/systemd/user");
        let linger_file = root.join("linger");
        let linger = linger_file.clone();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        let exe = root.join("bin/ertangle");
        std::fs::write(&exe, "").unwrap();
        let bin = root.join("bin").display().to_string();
        let vars: HashMap<&str, String> = [
            ("PATH", format!("{bin}:relative:{bin}:/no/such/dir:")),
            ("LANG", "zh_TW.UTF-8".to_string()),
            ("OPENAI_API_KEY", "secret".to_string()),
        ]
        .into();
        let run: Runner = Box::new(move |program, args| {
            let line = format!("{program} {}", args.join(" "));
            seen.borrow_mut().push(line.clone());
            if program == missing {
                return Err(io::ErrorKind::NotFound.into());
            }
            let success = failing.is_empty() || !line.contains(failing);
            if success && line.ends_with("enable ertangle.service") {
                let wants = units.join("default.target.wants");
                std::fs::create_dir_all(&wants).unwrap();
                if !wants.join(UNIT).is_symlink() {
                    std::os::unix::fs::symlink(units.join(UNIT), wants.join(UNIT))?;
                }
            }
            if success && line.ends_with("disable ertangle.service") {
                std::fs::remove_file(units.join("default.target.wants").join(UNIT))?;
            }
            if success && program == "loginctl" {
                std::fs::write(&linger, "")?;
            }
            Ok(CommandResult {
                success,
                stderr: "boom".into(),
            })
        });
        let autostart = Autostart {
            platform,
            home,
            state_dir: root.join("state"),
            linger_file,
            user: "me".into(),
            exe,
            var: Box::new(move |name| vars.get(name).map(OsString::from)),
            run,
        };
        (autostart, calls)
    }

    fn root() -> PathBuf {
        ertangle_test_support::temp_dir("ertangle-autostart").to_path_buf()
    }

    #[test]
    fn on_and_off_only_change_the_boot_entry() {
        let root = root();
        let (a, calls) = fake(&root, Platform::Systemd, "", "");
        assert!(!a.status().enabled);
        assert_eq!(a.status().trigger, Trigger::Login);

        let on = a.on().unwrap();
        assert_eq!(on.trigger, Trigger::Boot);
        assert_eq!(on.linger_error, None);
        let status = a.status();
        assert!(status.enabled);
        assert_eq!(status.trigger, Trigger::Boot);
        assert_eq!(status.missing_exe, None);

        // Running it again refreshes the file and does not enable linger twice.
        calls.borrow_mut().clear();
        a.on().unwrap();
        assert!(!calls.borrow().iter().any(|c| c.starts_with("loginctl")));

        let off = a.off().unwrap();
        assert!(off.was_on && off.linger);
        assert!(!a.path().exists() && !a.status().enabled);
        assert!(!a.off().unwrap().was_on);
        let all = calls.borrow().join("\n");
        assert!(!all.contains("--now") && !all.contains("start") && !all.contains("stop"));
        assert!(!all.contains("disable-linger"), "{all}");
    }

    #[test]
    fn the_unit_keeps_only_the_listed_variables() {
        let root = root();
        let (a, _) = fake(&root, Platform::Systemd, "", "");
        a.on().unwrap();
        let text = std::fs::read_to_string(a.path()).unwrap();
        let bin = root.join("bin").display().to_string();
        assert!(
            text.contains(&format!("Environment=\"PATH={bin}\"\n")),
            "{text}"
        );
        assert!(text.contains("Environment=\"LANG=zh_TW.UTF-8\"\n"));
        assert!(text.contains("Environment=\"ERTANGLE_AUTOSTART=1\"\n"));
        assert!(!text.contains("secret") && !text.contains("XDG_STATE_HOME"));
        for line in [
            "Type=exec",
            "Restart=on-failure",
            "RestartSec=10",
            "StartLimitIntervalSec=600",
            "StartLimitBurst=30",
            "OOMPolicy=continue",
            "WantedBy=default.target",
        ] {
            assert!(text.lines().any(|l| l == line), "{line} 不在 {text}");
        }
    }

    #[test]
    fn unit_values_are_escaped() {
        let text = unit_text("/a b/$x%y/ertangle", &[("LANG", "q\"\\%$".to_string())]);
        assert!(
            text.contains("ExecStart=\"/a b/$x%%y/ertangle\" daemon\n"),
            "{text}"
        );
        assert!(
            text.contains("Environment=\"LANG=q\\\"\\\\%%$\"\n"),
            "{text}"
        );
        assert_eq!(
            recorded_exe(Platform::Systemd, &text),
            Some(PathBuf::from("/a b/$x%y/ertangle"))
        );
    }

    #[test]
    fn paths_systemd_refuses_are_rejected() {
        let root = root();
        let (mut a, _) = fake(&root, Platform::Systemd, "", "");
        for bad in ["/a\"b/e", "/a'b/e", "/a\\b/e", "/a\nb/e", "relative/e"] {
            a.exe = PathBuf::from(bad);
            assert!(a.on().is_err(), "{bad}");
            assert!(!a.path().exists());
        }
    }

    #[test]
    fn a_linger_failure_leaves_it_on_at_login() {
        let root = root();
        let (a, _) = fake(&root, Platform::Systemd, "enable-linger", "");
        let on = a.on().unwrap();
        assert_eq!(on.trigger, Trigger::Login);
        let error = on.linger_error.unwrap();
        assert!(error.reason.contains("boom"), "{}", error.reason);
        assert_eq!(error.command, "sudo loginctl enable-linger me");
        assert!(a.status().enabled);
    }

    #[test]
    fn nothing_is_left_behind_without_a_service_manager() {
        for (failing, missing) in [
            ("", "systemctl"),
            ("daemon-reload", ""),
            ("enable ertangle", ""),
        ] {
            let root = root();
            let (a, _) = fake(&root, Platform::Systemd, failing, missing);
            assert!(a.on().is_err(), "{failing}{missing}");
            assert!(!a.path().exists(), "{failing}{missing}");
        }
    }

    #[test]
    fn a_failed_refresh_restores_the_previous_file() {
        let root = root();
        let (a, _) = fake(&root, Platform::Systemd, "", "");
        a.on().unwrap();
        let old = std::fs::read_to_string(a.path()).unwrap() + "# old\n";
        std::fs::write(a.path(), &old).unwrap();
        let (a, _) = fake(&root, Platform::Systemd, "enable ertangle", "");
        assert!(a.on().is_err());
        assert_eq!(std::fs::read_to_string(a.path()).unwrap(), old);
    }

    #[test]
    fn a_failed_disable_keeps_it_on() {
        let root = root();
        let (a, _) = fake(&root, Platform::Systemd, "", "");
        a.on().unwrap();
        let (a, _) = fake(&root, Platform::Systemd, "disable", "");
        assert!(a.off().is_err());
        assert!(a.path().exists() && a.status().enabled);
    }

    #[test]
    fn a_foreign_file_is_neither_overwritten_nor_removed() {
        for platform in [Platform::Systemd, Platform::Launchd] {
            let root = root();
            let (a, calls) = fake(&root, platform, "", "");
            std::fs::create_dir_all(a.path().parent().unwrap()).unwrap();
            std::fs::write(a.path(), "[Service]\n").unwrap();
            assert!(a.on().is_err() && a.off().is_err());
            assert_eq!(std::fs::read_to_string(a.path()).unwrap(), "[Service]\n");
            assert!(!a.status().enabled);
            assert!(calls.borrow().is_empty());
        }
    }

    #[test]
    fn a_vanished_executable_is_reported() {
        for platform in [Platform::Systemd, Platform::Launchd] {
            let root = root();
            let (a, _) = fake(&root, platform, "", "");
            a.on().unwrap();
            std::fs::remove_file(&a.exe).unwrap();
            assert_eq!(a.status().missing_exe.as_ref(), Some(&a.exe));
        }
    }

    #[test]
    fn launchd_only_writes_and_removes_the_file() {
        let root = root();
        let (a, calls) = fake(&root, Platform::Launchd, "", "");
        assert_eq!(a.on().unwrap().trigger, Trigger::Login);
        assert!(a.status().enabled);
        assert!(root.join("state").is_dir());
        let off = a.off().unwrap();
        assert!(off.was_on && !off.linger);
        assert!(!a.path().exists());
        assert!(calls.borrow().is_empty());
    }

    #[test]
    fn plist_values_are_escaped() {
        let text = plist_text(
            "/a<&>/ertangle",
            &[("PATH", "/b&\"'".to_string())],
            "/h<",
            "/l>",
        );
        assert!(
            text.contains("<string>/a&lt;&amp;&gt;/ertangle</string>"),
            "{text}"
        );
        assert!(text.contains("<string>/b&amp;&quot;&apos;</string>"));
        assert!(
            text.contains("<string>/h&lt;</string>") && text.contains("<string>/l&gt;</string>")
        );
        assert!(text.starts_with("<?xml") && is_ours(&text));
        for part in [
            "<key>RunAtLoad</key>",
            "<key>SuccessfulExit</key>",
            "<integer>10</integer>",
        ] {
            assert!(text.contains(part), "{part}");
        }
        assert_eq!(
            recorded_exe(Platform::Launchd, &text),
            Some(PathBuf::from("/a<&>/ertangle"))
        );
    }
}
