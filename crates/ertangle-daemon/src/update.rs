//! Updating the running ertangle to the latest release, however it was installed.
//!
//! [`plan`] finds the installation method and the latest version, [`run`] installs it. Neither
//! needs a terminal, and neither restarts the daemon or calls `sudo`.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use ertangle_protocol::{decode_line, encode_line, Frame, Request};
use nix::fcntl::{Flock, FlockArg};
use tr::tr;

mod releases;
pub use releases::new_version;

/// Whether this binary was built by the release workflow.
pub const RELEASE_BUILD: bool = option_env!("ERTANGLE_RELEASE_BUILD").is_some();

const INSTALL_SCRIPT: &str = include_str!("../install.sh");
const LOCK_FILE: &str = "update.lock";
const BIN_NAME: &str = "ertangle";
const LATEST_RELEASE_URL: &str = "https://github.com/single9/ertangle/releases/latest";
const CRATE_URL: &str = "https://crates.io/api/v1/crates/ertangle";
const USER_AGENT: &str = "ertangle-update";
const HTTP_TIMEOUT_SECS: &str = "20";
const DAEMON_TIMEOUT: Duration = Duration::from_secs(3);

/// How the running binary was installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    /// A release binary placed by `install.sh` or downloaded by hand.
    Script,
    /// `cargo binstall` into `root`.
    Binstall { root: PathBuf },
    /// `cargo install` from crates.io into `root`.
    CargoRegistry { root: PathBuf },
    /// `cargo install --git` into `root`.
    CargoGit { root: PathBuf, url: String },
    /// Built from local source, so there is nothing to download.
    Source,
}

impl Method {
    /// Whether installing compiles from source.
    pub fn compiles(&self) -> bool {
        matches!(self, Self::CargoRegistry { .. } | Self::CargoGit { .. })
    }

    /// Short name of the method, for display.
    pub fn name(&self) -> String {
        match self {
            Self::Script => tr!("安裝腳本"),
            Self::Binstall { .. } => "cargo binstall".into(),
            Self::CargoRegistry { .. } => "cargo install".into(),
            Self::CargoGit { .. } => "cargo install --git".into(),
            Self::Source => tr!("原始碼建置"),
        }
    }
}

/// A release version. Build metadata is ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    core: (u64, u64, u64),
    pre: Option<String>,
}

impl Version {
    /// Parses `1.2.3`, `v1.2.3`, `1.2.3-rc.1` or `1.2.3+hash`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix('v').unwrap_or(text);
        let text = text.split_once('+').map_or(text, |(v, _)| v);
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (text, None),
        };
        let valid_pre = |p: &str| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        };
        if pre.is_some_and(|p| !valid_pre(p)) {
            return None;
        }
        let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
        let core = (parts.next()??, parts.next()??, parts.next()??);
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            core,
            pre: pre.map(str::to_string),
        })
    }

    fn pre_key(&self) -> Vec<(bool, u64, &str)> {
        let ids = self.pre.iter().flat_map(|p| p.split('.'));
        ids.map(|id| match id.parse::<u64>() {
            Ok(n) => (false, n, ""),
            Err(_) => (true, 0, id),
        })
        .collect()
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // A pre-release is older than the release of the same number.
        self.core
            .cmp(&other.core)
            .then_with(|| self.pre.is_none().cmp(&other.pre.is_none()))
            .then_with(|| self.pre_key().cmp(&other.pre_key()))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (major, minor, patch) = self.core;
        write!(f, "{major}.{minor}.{patch}")?;
        match &self.pre {
            Some(pre) => write!(f, "-{pre}"),
            None => Ok(()),
        }
    }
}

/// What [`run`] is going to do.
#[derive(Debug, Clone)]
pub struct Plan {
    pub method: Method,
    /// Version of the binary at [`Plan::exe`].
    pub current: Version,
    /// Latest published version, not looked up for source builds.
    pub latest: Option<Version>,
    /// The binary to replace.
    pub exe: PathBuf,
}

impl Plan {
    /// The version to install, if one newer than the current binary exists.
    pub fn upgrade(&self) -> Option<&Version> {
        self.latest.as_ref().filter(|v| **v > self.current)
    }
}

/// Where the installer's output goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    /// Straight to this process's terminal.
    Stream,
    /// Collected into [`Outcome::log`].
    Capture,
}

/// Result of a successful [`run`].
#[derive(Debug, Clone)]
pub struct Outcome {
    /// Version the installed binary reports.
    pub installed: String,
    /// Version of the running daemon, when one runs and it differs from `installed`.
    pub daemon: Option<String>,
    /// Installer output, empty with [`Output::Stream`].
    pub log: String,
}

fn method_of(exe: &Path) -> Method {
    // Older cargo-binstall versions only write the second one.
    let record = [".crates2.json", ".crates.toml"].iter().find_map(|name| {
        let text = std::fs::read_to_string(record_path(exe, name)?).ok()?;
        record_source(&text).is_some().then_some(text)
    });
    detect(RELEASE_BUILD, exe, record.as_deref())
}

/// Version of the binary at `exe`, which may be newer than this process. `None` for source
/// builds, which are rebuilt too often to be worth announcing.
pub fn installed_version(exe: &Path) -> Option<Version> {
    let exe = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    if method_of(&exe) == Method::Source {
        return None;
    }
    probe_version(&exe, &Env::default()).and_then(|v| Version::parse(&v))
}

/// The running daemon's version, when it is older than `current`.
pub fn outdated_daemon(current: &Version) -> Option<String> {
    daemon_version().filter(|v| is_older(v, current))
}

fn is_older(version: &str, than: &Version) -> bool {
    Version::parse(version).is_some_and(|v| v < *than)
}

/// Finds the installation method of the running binary and the latest version.
pub fn plan() -> Result<Plan> {
    let exe = crate::current_exe_path().context(tr!("無法取得目前執行檔的路徑"))?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let method = method_of(&exe);
    let env = Env::default();
    let running = Version::parse(env!("CARGO_PKG_VERSION"))
        .ok_or_else(|| anyhow!(tr!("無法解析目前的版本號")))?;
    // The file may already be newer than this process, after an earlier update.
    let on_disk = probe_version(&exe, &env).and_then(|v| Version::parse(&v));
    let current = on_disk.map_or(running.clone(), |v| v.max(running));
    let latest = match method {
        Method::Source => None,
        Method::CargoRegistry { .. } | Method::Binstall { .. } => Some(latest_on_crates_io(&env)?),
        Method::Script | Method::CargoGit { .. } => Some(latest_on_github(&env)?),
    };
    Ok(Plan {
        method,
        current,
        latest,
        exe,
    })
}

/// Installs the version of `plan`. The old binary stays in place on any failure, and only one
/// update runs on this machine at a time.
pub fn run(plan: &Plan, output: Output) -> Result<Outcome> {
    let _lock = lock(&crate::state_dir())?;
    let mut outcome = install(plan, output, &Env::default())?;
    outcome.daemon = daemon_version().filter(|v| *v != outcome.installed);
    Ok(outcome)
}

fn lock(dir: &Path) -> Result<Flock<File>> {
    Flock::lock(open_lock(dir, LOCK_FILE)?, FlockArg::LockExclusiveNonblock)
        .map_err(|_| anyhow!(tr!("更新正在進行中")))
}

fn open_lock(dir: &Path, name: &str) -> Result<File> {
    std::fs::create_dir_all(dir)?;
    let mut options = File::options();
    Ok(options.create(true).append(true).open(dir.join(name))?)
}

/// Whether an update is running on this machine.
pub fn in_progress() -> bool {
    let file = File::open(crate::state_dir().join(LOCK_FILE));
    file.is_ok_and(|f| Flock::lock(f, FlockArg::LockSharedNonblock).is_err())
}

/// Output of the last update started by [`run_detached`].
pub fn log_path() -> PathBuf {
    crate::state_dir().join("update.log")
}

/// Like [`run`], but in a process of its own, which goes on when this one ends or its terminal is
/// closed. Waits for it and returns the installed version.
pub fn run_detached(plan: &Plan) -> Result<String> {
    if in_progress() {
        bail!(tr!("更新正在進行中"));
    }
    std::fs::create_dir_all(crate::state_dir())?;
    run_logged(plan, &log_path())
}

fn run_logged(plan: &Plan, log_path: &Path) -> Result<String> {
    let log = File::create(log_path)?;
    let status = Command::new(&plan.exe)
        .arg("update")
        .env(crate::DETACH_ENV, "1")
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .status()?;
    if !status.success() {
        let log = std::fs::read_to_string(log_path).unwrap_or_default();
        let reason = failure_reason(&log);
        bail!("{}", reason.strip_prefix("Error: ").unwrap_or(reason));
    }
    probe_version(&plan.exe, &Env::default()).ok_or_else(|| anyhow!(tr!("無法解析目前的版本號")))
}

/// Overrides for the child processes, so tests can isolate them.
#[derive(Default)]
struct Env {
    vars: Vec<(&'static str, OsString)>,
}

impl Env {
    fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut cmd = Command::new(program);
        cmd.envs(self.vars.iter().map(|(k, v)| (k, v)));
        cmd
    }
}

/// `<dir of exe>/../<name>`, a record of the cargo root that holds `exe`.
fn record_path(exe: &Path, name: &str) -> Option<PathBuf> {
    cargo_root(exe).map(|root| root.join(name))
}

fn cargo_root(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    // `cargo --root R` only ever installs into `R/bin`.
    (dir.file_name()? == "bin").then(|| dir.parent().map(Path::to_path_buf))?
}

/// Cargo's source id of the entry that owns the `ertangle` binary, in the text of
/// `.crates2.json` or `.crates.toml`.
fn record_source(text: &str) -> Option<String> {
    let key = json_record_key(text).or_else(|| toml_record_key(text))?;
    // The key reads `<name> <version> (<source>)`.
    let (_, source) = key.split_once(" (")?;
    source.strip_suffix(')').map(str::to_string)
}

fn json_record_key(text: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let installs = value.get("installs")?.as_object()?;
    let (key, _) = installs.iter().find(|(_, info)| {
        info.get("bins")
            .and_then(|b| b.as_array())
            .is_some_and(|b| b.iter().any(|v| v.as_str() == Some(BIN_NAME)))
    })?;
    Some(key.clone())
}

fn toml_record_key(text: &str) -> Option<String> {
    let value: toml::Table = toml::from_str(text).ok()?;
    let (key, _) = value.get("v1")?.as_table()?.iter().find(|(_, bins)| {
        bins.as_array()
            .is_some_and(|b| b.iter().any(|v| v.as_str() == Some(BIN_NAME)))
    })?;
    Some(key.clone())
}

fn detect(release: bool, exe: &Path, record: Option<&str>) -> Method {
    let found = cargo_root(exe).zip(record.and_then(record_source));
    let Some((root, source)) = found else {
        return if release {
            Method::Script
        } else {
            Method::Source
        };
    };
    if release {
        return Method::Binstall { root };
    }
    if source.starts_with("registry+") || source.starts_with("sparse+") {
        Method::CargoRegistry { root }
    } else if let Some(url) = source.strip_prefix("git+") {
        let url = url.split(['?', '#']).next().unwrap_or(url).to_string();
        Method::CargoGit { root, url }
    } else {
        Method::Source
    }
}

/// Runs curl, or wget where curl is missing.
fn fetch(env: &Env, curl: &[&str], wget: &[&str]) -> Result<(bool, String, String)> {
    let result = match env.command("curl").args(curl).output() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            env.command("wget").args(wget).output()
        }
        other => other,
    };
    let out = result.map_err(|e| anyhow!(tr!("無法執行 curl 或 wget：{e}", e = e)))?;
    Ok((
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

/// Reads the redirect of the latest-release page, which has no API rate limit.
fn latest_on_github(env: &Env) -> Result<Version> {
    let t = HTTP_TIMEOUT_SECS;
    let (_, stdout, stderr) = fetch(
        env,
        &[
            "-sS",
            "-o",
            "/dev/null",
            "-w",
            "%{redirect_url}",
            "--max-time",
            t,
            "-A",
            USER_AGENT,
            LATEST_RELEASE_URL,
        ],
        &[
            "-S",
            "--spider",
            "-T",
            t,
            "-U",
            USER_AGENT,
            LATEST_RELEASE_URL,
        ],
    )?;
    // curl prints the bare URL, wget a `Location:` header.
    let headers = stderr
        .lines()
        .filter_map(|l| l.trim().strip_prefix("Location:"));
    std::iter::once(stdout.as_str())
        .chain(headers)
        .find_map(version_from_tag_url)
        .ok_or_else(|| {
            let reason = last_line(&stderr);
            anyhow!(tr!("無法從 GitHub 取得最新版本 {reason}", reason = reason))
        })
}

fn version_from_tag_url(text: &str) -> Option<Version> {
    let (_, tag) = text.split_once("/releases/tag/")?;
    Version::parse(tag.split_whitespace().next()?)
}

/// Body of `url`, with a generic client name and nothing else about the user.
fn fetch_json(env: &Env, url: &str) -> Result<String> {
    let t = HTTP_TIMEOUT_SECS;
    let (ok, stdout, stderr) = fetch(
        env,
        &["-fsSL", "--max-time", t, "-A", USER_AGENT, url],
        &["-qO-", "-T", t, "-U", USER_AGENT, url],
    )?;
    if !ok {
        bail!("{}", last_line(&stderr));
    }
    Ok(stdout)
}

/// crates.io skips some versions, so cargo installs ask it rather than GitHub.
fn latest_on_crates_io(env: &Env) -> Result<Version> {
    let reply = fetch_json(env, CRATE_URL);
    let version = reply.as_deref().ok().and_then(version_from_crate_json);
    version.ok_or_else(|| {
        let reason = reply.err().map(|e| e.to_string()).unwrap_or_default();
        anyhow!(tr!(
            "無法從 crates.io 取得最新版本 {reason}",
            reason = reason
        ))
    })
}

fn version_from_crate_json(json: &str) -> Option<Version> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    Version::parse(value.get("crate")?.get("max_stable_version")?.as_str()?)
}

fn last_line(text: &str) -> &str {
    text.lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default()
}

/// The line of installer output that explains a failure.
fn failure_reason(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|l| l.starts_with("error"))
        .unwrap_or_else(|| last_line(text))
}

/// `<exe> --version` without the program name.
fn probe_version(exe: &Path, env: &Env) -> Option<String> {
    let out = env.command(exe).arg("--version").output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let version = text.trim().strip_prefix(BIN_NAME)?.trim();
    (out.status.success() && !version.is_empty()).then(|| version.to_string())
}

fn ensure_writable(dir: &Path) -> Result<()> {
    let probe = dir.join(format!(".ertangle-update-{}", crate::new_id("probe")));
    File::create_new(&probe)
        .and_then(|_| std::fs::remove_file(&probe))
        .map_err(|e| {
            anyhow!(tr!(
                "無法寫入 {dir}：{e}",
                dir = dir.display().to_string(),
                e = e
            ))
        })
}

fn cargo_args(method: &Method, version: &Version) -> Option<Vec<OsString>> {
    let exact = format!("={version}");
    let tag = format!("v{version}");
    let (mut args, root): (Vec<OsString>, &PathBuf) = match method {
        Method::Binstall { root } => (
            ["binstall", BIN_NAME, "--version", &exact, "--no-confirm"]
                .map(OsString::from)
                .to_vec(),
            root,
        ),
        Method::CargoRegistry { root } => (
            ["install", BIN_NAME, "--version", &exact]
                .map(OsString::from)
                .to_vec(),
            root,
        ),
        Method::CargoGit { root, url } => (
            ["install", "--git", url, "--tag", &tag, BIN_NAME]
                .map(OsString::from)
                .to_vec(),
            root,
        ),
        Method::Script | Method::Source => return None,
    };
    // `--force`: the record may name a newer version than the binary that is actually there.
    args.extend(["--locked", "--force", "--root"].map(OsString::from));
    args.push(root.into());
    Some(args)
}

fn install(plan: &Plan, output: Output, env: &Env) -> Result<Outcome> {
    let Some(version) = plan.upgrade() else {
        bail!(tr!("沒有比目前更新的版本可安裝"));
    };
    let dir = plan
        .exe
        .parent()
        .ok_or_else(|| anyhow!(tr!("無法取得目前執行檔的路徑")))?;
    ensure_writable(dir)?;
    let log = match cargo_args(&plan.method, version) {
        Some(args) => run_cargo(&plan.method, dir, &args, output, env)?,
        None if plan.method == Method::Script => run_script(&plan.exe, dir, version, output, env)?,
        None => bail!(tr!("原始碼建置的版本無法自動更新")),
    };
    let installed =
        probe_version(&plan.exe, env).filter(|v| Version::parse(v).is_some_and(|v| v >= *version));
    let installed = installed.ok_or_else(|| {
        anyhow!(tr!(
            "安裝結束，但 {path} 不是 {version} 版",
            path = plan.exe.display().to_string(),
            version = version.to_string()
        ))
    })?;
    Ok(Outcome {
        installed,
        daemon: None,
        log,
    })
}

fn run_cargo(
    method: &Method,
    dir: &Path,
    args: &[OsString],
    output: Output,
    env: &Env,
) -> Result<String> {
    // Outside the user's project, whose `rust-toolchain.toml` and `.cargo/config.toml` would
    // otherwise apply to this build.
    let cargo = || {
        let mut cmd = env.command("cargo");
        cmd.current_dir(dir);
        cmd
    };
    let binstall = matches!(method, Method::Binstall { .. });
    if cargo().arg("--version").output().is_err() {
        bail!(tr!("找不到 cargo，請先安裝 Rust 工具鏈"));
    }
    if binstall {
        let probe = cargo().args(["binstall", "-V"]).output();
        if !probe.is_ok_and(|o| o.status.success()) {
            bail!(tr!("找不到 cargo-binstall，請先安裝"));
        }
    }
    let mut cmd = cargo();
    cmd.args(args).stdin(Stdio::null());
    let (status, log) = match output {
        Output::Stream => (cmd.status()?, String::new()),
        Output::Capture => {
            let out = cmd.output()?;
            let mut log = String::from_utf8_lossy(&out.stdout).into_owned();
            log.push_str(&String::from_utf8_lossy(&out.stderr));
            (out.status, log)
        }
    };
    if !status.success() {
        let reason = match output {
            Output::Stream => status.to_string(),
            Output::Capture => failure_reason(&log).to_string(),
        };
        bail!(tr!("cargo 安裝失敗：{reason}", reason = reason));
    }
    Ok(log)
}

/// Feeds the embedded `install.sh` to `sh`, targeting the directory of the running binary.
fn run_script(
    exe: &Path,
    dir: &Path,
    version: &Version,
    output: Output,
    env: &Env,
) -> Result<String> {
    // The script always installs under this name, so another name would be left as it is.
    if exe.file_name() != Some(OsStr::new(BIN_NAME)) {
        bail!(tr!(
            "{path} 的檔名不是 ertangle，請手動下載更新",
            path = exe.display().to_string()
        ));
    }
    let mut cmd = env.command("sh");
    cmd.arg("-s")
        .env("VERSION", format!("v{version}"))
        .env("BINDIR", dir)
        .env("ERTANGLE_REQUIRE_SHA256", "1")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .stdout(match output {
            Output::Stream => Stdio::inherit(),
            Output::Capture => Stdio::piped(),
        });
    let mut child = cmd
        .spawn()
        .map_err(|e| anyhow!(tr!("無法執行 sh：{e}", e = e)))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(INSTALL_SCRIPT.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        let reason = failure_reason(&stderr);
        bail!(tr!("安裝腳本失敗：{reason}", reason = reason));
    }
    let mut log = String::from_utf8_lossy(&out.stdout).into_owned();
    match output {
        Output::Stream => eprint!("{stderr}"),
        Output::Capture => log.push_str(&stderr),
    }
    Ok(log)
}

/// Version of the daemon on this machine, never a remote one.
fn daemon_version() -> Option<String> {
    daemon_version_at(&crate::client_socket_path(), crate::get_client_token())
}

fn daemon_version_at(socket: &Path, token: Option<String>) -> Option<String> {
    let mut stream = UnixStream::connect(socket).ok()?;
    stream.set_read_timeout(Some(DAEMON_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(DAEMON_TIMEOUT)).ok()?;
    let hello = Request::Hello {
        client: "cli".into(),
        since: None,
        token,
        epoch: None,
        caps: Vec::new(),
    };
    stream
        .write_all(encode_line(&hello).ok()?.as_bytes())
        .ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    match decode_line(line.trim()).ok()? {
        Frame::Ready { version, .. } => Some(version),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
