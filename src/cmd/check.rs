use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output};
use std::time::Instant;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProjectStack {
    Rust,
    Node,
    DotNet,
    Python,
    Godot,
}

impl ProjectStack {
    fn name(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Node => "node",
            Self::DotNet => "dotnet",
            Self::Python => "python",
            Self::Godot => "godot",
        }
    }
}

pub(crate) fn detect_stacks(dir: &Path) -> Vec<ProjectStack> {
    let mut stacks = Vec::new();
    if dir.join("Cargo.toml").exists() {
        stacks.push(ProjectStack::Rust);
    }
    if dir.join("package.json").exists() {
        stacks.push(ProjectStack::Node);
    }
    if has_dotnet_project(dir) {
        stacks.push(ProjectStack::DotNet);
    }
    if ["pyproject.toml", "pytest.ini", "setup.py"]
        .iter()
        .any(|name| dir.join(name).exists())
    {
        stacks.push(ProjectStack::Python);
    }
    if dir.join("project.godot").is_file() {
        stacks.push(ProjectStack::Godot);
    }
    stacks
}

fn has_dotnet_project(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file()
            && matches!(
                path.extension().and_then(|v| v.to_str()),
                Some("sln" | "slnx" | "csproj")
            )
        {
            return true;
        }
        if path.is_dir() {
            let Ok(children) = fs::read_dir(path) else {
                continue;
            };
            if children
                .flatten()
                .any(|child| child.path().extension().and_then(|v| v.to_str()) == Some("csproj"))
            {
                return true;
            }
        }
    }
    false
}

pub(crate) fn strip_ansi(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut result = String::new();
    let mut i = 0;
    while i < chars.len() {
        let Some(&ch) = chars.get(i) else { break };
        if ch == '\x1b' && chars.get(i + 1) == Some(&'[') {
            i += 2;
            while let Some(&c) = chars.get(i) {
                i += 1;
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else if ch == '\x1b' && chars.get(i + 1) == Some(&']') {
            i += 2;
            while let Some(&c) = chars.get(i) {
                if c == '\x07' {
                    i += 1;
                    break;
                }
                if c == '\x1b' && chars.get(i + 1) == Some(&'\\') {
                    i += 2;
                    break;
                }
                i += 1;
            }
        } else {
            result.push(ch);
            i += 1;
        }
    }
    result
}

pub(crate) fn dehydrate_cargo_json(jsonl: &str, workspace_root: &Path) -> (usize, Vec<String>) {
    let mut lines = Vec::new();
    let mut seen = HashSet::new();
    for raw in jsonl.lines() {
        let Ok(value) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        if value.get("reason").and_then(Value::as_str) != Some("compiler-message") {
            continue;
        }
        let Some(message) = value.get("message") else {
            continue;
        };
        let Some(level) = message.get("level").and_then(Value::as_str) else {
            continue;
        };
        if !matches!(level, "error" | "warning") {
            continue;
        }
        let text = message.get("message").and_then(Value::as_str).unwrap_or("");
        let code = message.pointer("/code/code").and_then(Value::as_str);
        let span = message
            .get("spans")
            .and_then(Value::as_array)
            .and_then(|spans| {
                spans
                    .iter()
                    .find(|span| span.get("is_primary").and_then(Value::as_bool) == Some(true))
                    .or_else(|| spans.first())
            });
        let location = span
            .map(|span| {
                let file = span.get("file_name").and_then(Value::as_str).unwrap_or("?");
                let file = normalize_path(file, workspace_root);
                let line = span.get("line_start").and_then(Value::as_u64).unwrap_or(0);
                let column = span
                    .get("column_start")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                format!("{file}:{line}:{column}")
            })
            .unwrap_or_else(|| "?:0:0".to_owned());
        let code_part = code.map(|code| format!("[{code}]")).unwrap_or_default();
        let line = format!("{location}: {level}{code_part}: {text}");
        if seen.insert(line.clone()) {
            lines.push(line);
        }
    }
    (lines.len(), lines)
}

/// Most failing tests listed per run; the rest are only counted.
const MAX_FAILED_TESTS: usize = 20;
/// Most message lines shown per failing test.
const MAX_FAILURE_LINES: usize = 6;
/// Longest message line shown, in characters (`assert_eq!` can dump whole structures).
const MAX_FAILURE_LINE_CHARS: usize = 300;

struct TestFailure {
    name: String,
    message: Vec<String>,
}

/// Returns the passed and failed counts of `cargo test` output, and a bounded report naming
/// every failing test with the start of its message. `output` must have stdout and stderr in
/// the order they were written, so that cargo's `Running` line precedes each binary's results.
pub(crate) fn dehydrate_cargo_test_output(output: &str) -> (usize, usize, Vec<String>) {
    let mut passed = 0;
    let mut failed = 0;
    let mut target = String::new();
    let mut failures: Vec<TestFailure> = Vec::new();
    // Index of the failure whose captured output is being read.
    let mut block = None;
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("test result:") {
            let fields: Vec<_> = trimmed.split_whitespace().collect();
            for pair in fields.windows(2) {
                if let (Some(p0), Some(p1)) = (pair.first(), pair.get(1)) {
                    if let Ok(count) = p0.parse::<usize>() {
                        match p1.trim_end_matches(';') {
                            "passed" => passed += count,
                            "failed" => failed += count,
                            _ => {}
                        }
                    }
                }
            }
            block = None;
        } else if let Some(name) = trimmed
            .strip_prefix("---- ")
            .and_then(|rest| rest.strip_suffix(" stdout ----"))
        {
            block = Some(failure_index(&mut failures, &target, name));
        } else if trimmed == "failures:" {
            block = None;
        } else if let Some(failure) = block.and_then(|i| failures.get_mut(i)) {
            if !trimmed.is_empty() && !trimmed.starts_with("note: run with `RUST_BACKTRACE") {
                failure.message.push(line.trim_end().to_owned());
            }
        } else if let Some(binary) = test_binary(trimmed) {
            target = binary;
        } else if let Some(name) = trimmed
            .strip_prefix("test ")
            .and_then(|rest| rest.strip_suffix(" ... FAILED"))
        {
            let name = name.strip_suffix(" - should panic").unwrap_or(name);
            failure_index(&mut failures, &target, name);
        }
    }
    (passed, failed, render_failures(&failures))
}

/// The crate or test binary named by the line cargo prints before running it.
fn test_binary(line: &str) -> Option<String> {
    if let Some(name) = line.strip_prefix("Doc-tests ") {
        return Some(name.to_owned());
    }
    let path = line.strip_prefix("Running ")?.strip_suffix(')')?;
    let (_, path) = path.rsplit_once('(')?;
    let file = path.rsplit(['/', '\\']).next()?;
    Some(
        file.rsplit_once('-')
            .map_or(file, |(name, _)| name)
            .to_owned(),
    )
}

/// Finds the failure of `test` in `target`, adding it if new.
fn failure_index(failures: &mut Vec<TestFailure>, target: &str, test: &str) -> usize {
    let name = if target.is_empty() {
        test.to_owned()
    } else {
        format!("{target}::{test}")
    };
    if let Some(i) = failures.iter().position(|f| f.name == name) {
        return i;
    }
    failures.push(TestFailure {
        name,
        message: Vec::new(),
    });
    failures.len().saturating_sub(1)
}

fn render_failures(failures: &[TestFailure]) -> Vec<String> {
    let mut lines = Vec::new();
    for failure in failures.iter().take(MAX_FAILED_TESTS) {
        lines.push(format!("FAILED {}", failure.name));
        // Skip what the test printed before it failed, when the failure itself is recognizable.
        let start = failure
            .message
            .iter()
            .position(|l| l.starts_with("Error: ") || l.contains("panicked at "))
            .unwrap_or(0);
        let message = failure.message.get(start..).unwrap_or_default();
        for line in message.iter().take(MAX_FAILURE_LINES) {
            let mut short: String = line.chars().take(MAX_FAILURE_LINE_CHARS).collect();
            if short.len() < line.len() {
                short.push('…');
            }
            lines.push(format!("  {short}"));
        }
        let omitted = message.len().saturating_sub(MAX_FAILURE_LINES);
        if omitted > 0 {
            lines.push(format!("  ({omitted} more lines)"));
        }
    }
    let omitted = failures.len().saturating_sub(MAX_FAILED_TESTS);
    if omitted > 0 {
        lines.push(format!("({omitted} more failing tests omitted)"));
    }
    lines
}

/// Cargo's own `error:` lines, for a test run that failed without naming a test (a crash).
fn cargo_error_lines(output: &str) -> Vec<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("error") || line.starts_with("process didn't exit"))
        .map(str::to_owned)
        .collect()
}

pub(crate) fn dehydrate_node_output(raw: &str, workspace_root: &Path) -> Vec<String> {
    strip_ansi(raw)
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty()
                || is_node_noise(line)
                || (line.starts_with("at ") && line.contains("node_modules/"))
            {
                return None;
            }
            Some(normalize_path(line, workspace_root))
        })
        .collect()
}

fn is_node_noise(line: &str) -> bool {
    [
        "[vite] ", "vite v", "webpack ", "[webpack", "⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇",
        "⠏",
    ]
    .iter()
    .any(|prefix| line.starts_with(prefix))
}

pub(crate) fn dehydrate_dotnet_output(raw: &str, workspace_root: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    let mut seen = HashSet::new();
    for line in strip_ansi(raw).lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || is_dotnet_noise(trimmed)
            || trimmed.contains("at System.Runtime.CompilerServices.TaskAwaiter")
            || trimmed.starts_with("--- End of stack trace from previous location ---")
        {
            continue;
        }
        let mut line = trimmed.to_owned();
        if let Some(start) = line.rfind(" [") {
            if line.ends_with(']') && line[start..].contains(".csproj]") {
                line.truncate(start);
            }
        }
        line = normalize_path(&line, workspace_root);
        if (line.contains(": error ") || line.contains(": warning ")) && !seen.insert(line.clone())
        {
            continue;
        }
        lines.push(line);
    }
    lines
}

fn is_dotnet_noise(line: &str) -> bool {
    line.starts_with("Welcome to .NET")
        || line.starts_with("Telemetry")
        || line.starts_with("Learn about")
        || line.starts_with("Determining projects to restore")
        || line.starts_with("Restored ")
        || line == "Build succeeded."
        || line.starts_with("Time Elapsed ")
}

/// Condense Godot headless output: drop engine/renderer/audio startup noise,
/// fold `ERROR` + `at: ... (res://path:line)` pairs into `path:line: ERROR`,
/// strip `res://` prefixes, and drop duplicate lines (order preserved).
pub(crate) fn dehydrate_godot_output(raw: &str, workspace_root: &Path) -> Vec<String> {
    let clean = strip_ansi(raw);
    let lines: Vec<&str> = clean
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !is_godot_noise(line))
        .collect();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut i = 0;
    while i < lines.len() {
        let Some(&line) = lines.get(i) else { break };
        i += 1;
        let mut text = normalize_godot_line(line, workspace_root);
        if is_godot_error(line) {
            if let Some((path, number)) = lines.get(i).and_then(|next| godot_location(next)) {
                let path = normalize_godot_line(&path, workspace_root);
                text = format!("{path}:{number}: {text}");
                i += 1;
            }
        }
        if is_godot_noise(&text) {
            continue;
        }
        if seen.insert(text.clone()) {
            out.push(text);
        }
    }
    out
}

fn is_godot_shutdown_noise(line: &str) -> bool {
    line.contains("Capture not registered:")
        || line.contains("resources still in use at exit")
        || line.contains("ObjectDB instances leaked at exit")
        || line.contains("RID allocations of type")
        || line.contains("pages in use by")
}

fn is_godot_progress_noise(line: &str) -> bool {
    let Some(rest) = line.strip_prefix('[') else {
        return false;
    };
    let Some((inner, _)) = rest.split_once(']') else {
        return false;
    };
    let trimmed = inner.trim();
    trimmed == "DONE"
        || trimmed
            .strip_suffix('%')
            .is_some_and(|pct| !pct.is_empty() && pct.trim().chars().all(|c| c.is_ascii_digit()))
}

fn is_godot_noise(line: &str) -> bool {
    is_godot_shutdown_noise(line)
        || is_godot_progress_noise(line)
        || godot_location(line)
            .is_some_and(|(path, _)| path.starts_with("core/") || path.starts_with("servers/"))
        || [
            "Godot Engine v",
            "Vulkan ",
            "OpenGL ",
            "ALSA lib ",
            "PulseAudio",
            "core/",
            "servers/",
            "USER WARNING: ",
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix))
        || (line.starts_with("WARNING: ") && line.contains("lavapipe"))
}

fn is_godot_error(line: &str) -> bool {
    ["SCRIPT ERROR:", "USER ERROR:", "Parse Error:", "ERROR:"]
        .iter()
        .any(|prefix| line.starts_with(prefix))
}

/// Parse `at: <func> (<path>:<line>)` into `(path, line)`.
fn godot_location(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("at: ")?;
    let inner = rest.strip_suffix(')')?;
    let open = inner.rfind('(')?;
    let (path, number) = inner[open + 1..].rsplit_once(':')?;
    if path.is_empty() || number.is_empty() || !number.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((path.to_owned(), number.to_owned()))
}

fn normalize_godot_line(line: &str, workspace_root: &Path) -> String {
    normalize_path(&line.replace("res://", ""), workspace_root)
}

/// Godot executable: `ERTANGLE_GODOT_BIN`, else full path of `godot` / `godot4` on `PATH`, else `"godot"`.
fn resolve_godot_bin() -> String {
    if let Ok(bin) = std::env::var("ERTANGLE_GODOT_BIN") {
        let trimmed = bin.trim();
        if !trimmed.is_empty() {
            if !trimmed.contains('/') && !trimmed.contains('\\') {
                if let Some(found) = find_on_path(trimmed) {
                    return found.to_string_lossy().into_owned();
                }
            }
            return trimmed.to_owned();
        }
    }
    ["godot", "godot4"]
        .into_iter()
        .find_map(find_on_path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "godot".to_owned())
}

fn find_on_path(name: &str) -> Option<std::path::PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        let exe = candidate.with_extension("exe");
        if exe.is_file() {
            return Some(exe);
        }
    }
    None
}

fn on_path(name: &str) -> bool {
    find_on_path(name).is_some()
}

/// Godot may exit 0 even when scripts fail to parse, so inspect the messages too.
fn godot_messages_ok(messages: &[String]) -> bool {
    !messages.iter().any(|line| {
        if is_godot_shutdown_noise(line) {
            return false;
        }
        line.contains("SCRIPT ERROR:")
            || line.contains("Parse Error:")
            || line.contains("Failed to load script")
            || line.contains("ERROR:")
    })
}

/// Wrap gdUnit4 with `xvfb-run -a` when no display server is present.
fn gdunit4_command(has_display: bool, has_xvfb: bool) -> (&'static str, &'static [&'static str]) {
    if !has_display && has_xvfb {
        (
            "xvfb-run",
            &["-a", "sh", "addons/gdUnit4/runtest.sh", "-a", "test"],
        )
    } else {
        ("sh", &["addons/gdUnit4/runtest.sh", "-a", "test"])
    }
}

/// Condense gdUnit4 output: failures first (with full `Report:` / assertion
/// blocks), followed by `Overall Summary` / non-zero `Statistics` lines.
/// Drops per-suite `0 errors | 0 failures` stats, `STARTED`/`PASSED`,
/// `Run Test Suite`, `WARNING:`, startup prints, and engine runtime noise.
fn dehydrate_gdunit4_output(raw: &str, workspace_root: &Path) -> Vec<String> {
    let clean = strip_ansi(raw);
    let mut failures = Vec::new();
    let mut summary = Vec::new();
    let mut seen_failures = HashSet::new();
    let mut in_failure = false;
    let mut in_overall = false;
    for raw_line in clean.lines() {
        let line = raw_line.trim();
        if line.is_empty() || is_godot_noise(line) {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if line.starts_with("Overall Summary") {
            in_failure = false;
            in_overall = true;
            summary.push(normalize_godot_line(line, workspace_root));
            continue;
        }
        let is_stats_counts = lower.contains("errors") && lower.contains("failures");
        if is_stats_counts {
            in_failure = false;
            let has_nonzero = !(lower.contains("0 errors") && lower.contains("0 failures"));
            if in_overall || has_nonzero {
                summary.push(normalize_godot_line(line, workspace_root));
            }
            continue;
        }
        if line.starts_with("Statistics:")
            || line.contains("PASSED")
            || line.contains("STARTED")
            || line.starts_with("Run Test Suite")
            || line.starts_with("WARNING:")
            || line.starts_with("modules/")
            || line.starts_with("Exit code:")
        {
            in_failure = false;
            if line.starts_with("Exit code:") && in_overall {
                summary.push(normalize_godot_line(line, workspace_root));
            }
            continue;
        }
        let is_fail_header = line.contains("FAILED")
            || (line.contains("ERROR") && !line.starts_with("ERROR:") && !line.contains(".cpp:"));
        if is_fail_header {
            in_failure = true;
            in_overall = false;
            let text = normalize_godot_line(line, workspace_root);
            if seen_failures.insert(text.clone()) {
                failures.push(text);
            }
            continue;
        }
        if in_failure {
            let text = normalize_godot_line(line, workspace_root);
            if seen_failures.insert(text.clone()) {
                failures.push(text);
            }
        }
    }
    failures.extend(summary);
    failures
}

/// Inspect gdUnit4 `Statistics` summary lines (`0 errors` and `0 failures`).
fn gdunit4_stats_ok(messages: &[String]) -> bool {
    !messages.iter().any(|line| {
        let lower = line.to_ascii_lowercase();
        (lower.contains("errors") && lower.contains("failures"))
            && !(lower.contains("0 errors") && lower.contains("0 failures"))
    })
}

/// Collect changed or untracked `.gd` files in the workspace (skipping `addons/`).
fn changed_gd_files(dir: &Path) -> Vec<String> {
    let mut files = std::collections::BTreeSet::new();
    let mut push_gd = |path: &str| {
        if path.ends_with(".gd") && !path.starts_with("addons/") && dir.join(path).is_file() {
            files.insert(path.to_owned());
        }
    };
    if let Ok(out) = Command::new("git")
        .args([
            "-C",
            &dir.to_string_lossy(),
            "-c",
            "core.quotePath=false",
            "status",
            "--porcelain",
            "-z",
        ])
        .output()
    {
        if out.status.success() {
            let mut entries = out.stdout.split(|&b| b == 0);
            while let Some(raw) = entries.next() {
                if raw.is_empty() {
                    continue;
                }
                let entry = String::from_utf8_lossy(raw);
                let status = entry.get(..2).unwrap_or("");
                let path = entry.get(3..).unwrap_or(&entry);
                if status.contains('R') || status.contains('C') {
                    let _ = entries.next();
                }
                push_gd(path);
            }
        }
    }
    if let Ok(out) = Command::new("git")
        .args([
            "-C",
            &dir.to_string_lossy(),
            "-c",
            "core.quotePath=false",
            "diff",
            "--name-only",
            "-z",
            "HEAD",
        ])
        .output()
    {
        if out.status.success() {
            for raw in out.stdout.split(|&b| b == 0) {
                if !raw.is_empty() {
                    push_gd(&String::from_utf8_lossy(raw));
                }
            }
        }
    }
    files.into_iter().take(20).collect()
}

fn normalize_path(input: &str, root: &Path) -> String {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let root_text = root.to_string_lossy();
    let input_text = input.to_owned();
    input_text
        .replace(root_text.as_ref(), "")
        .replace("(/", "(")
        .replace("\\", "/")
        .trim_start_matches('/')
        .to_owned()
}

pub(crate) fn truncate_lines(lines: &[String], max_lines: usize) -> (Vec<String>, usize) {
    let omitted = lines.len().saturating_sub(max_lines);
    (lines.iter().take(max_lines).cloned().collect(), omitted)
}

pub(crate) fn cmd_check(
    cwd: Option<PathBuf>,
    stack: Option<String>,
    quick: bool,
    max_lines: usize,
    json: bool,
) -> Result<()> {
    let dir = cwd.unwrap_or(std::env::current_dir()?);
    let dir = dir
        .canonicalize()
        .with_context(|| format!("cannot access {}", dir.display()))?;
    let stacks = parse_stacks(stack.as_deref(), &dir)?;
    if stacks.is_empty() {
        bail!("no supported project stack detected");
    }
    let mut reports = Vec::new();
    for stack in stacks {
        reports.push(run_stack(stack, &dir, quick, max_lines)?);
    }
    let failed = reports.iter().any(|report| !report.success);
    if json {
        println!("{}", serde_json::to_string(&reports.iter().map(|report| serde_json::json!({"stack":report.stack,"success":report.success,"summary":report.summary,"lines":report.lines})).collect::<Vec<_>>())?);
    } else {
        for report in &reports {
            if report.success {
                println!("PASS [{}]: {}", report.stack, report.summary);
            } else {
                println!(
                    "FAIL [{}] ({} lines): {}",
                    report.stack,
                    report.lines.len(),
                    report.summary
                );
                for line in &report.lines {
                    println!("  {line}");
                }
            }
        }
    }
    if failed {
        bail!("check failed");
    }
    Ok(())
}

fn parse_stacks(explicit: Option<&str>, dir: &Path) -> Result<Vec<ProjectStack>> {
    let Some(explicit) = explicit else {
        return Ok(detect_stacks(dir));
    };
    match explicit.to_ascii_lowercase().as_str() {
        "auto" => Ok(detect_stacks(dir)),
        "rust" => Ok(vec![ProjectStack::Rust]),
        "node" => Ok(vec![ProjectStack::Node]),
        "dotnet" => Ok(vec![ProjectStack::DotNet]),
        "python" => Ok(vec![ProjectStack::Python]),
        "godot" => Ok(vec![ProjectStack::Godot]),
        _ => bail!("unsupported stack: {explicit}"),
    }
}

struct Report {
    stack: &'static str,
    success: bool,
    summary: String,
    lines: Vec<String>,
}

fn run_stack(stack: ProjectStack, dir: &Path, quick: bool, max_lines: usize) -> Result<Report> {
    let start = Instant::now();
    let mut outputs = Vec::new();
    // Reported first and exempt from `max_lines`; bounded on their own.
    let mut failures = Vec::new();
    let mut summary = Vec::new();
    let mut success = true;
    match stack {
        ProjectStack::Rust => {
            // Held until both cargo steps finish.
            let _lock = super::check_lock::lock_project(dir)?;
            let clippy = execute(
                dir,
                "cargo",
                &[
                    "clippy",
                    "--all-targets",
                    "--message-format=json",
                    "--",
                    "-D",
                    "warnings",
                ],
            )?;
            let (count, messages) = dehydrate_cargo_json(&combined(&clippy), dir);
            summary.push(format!("clippy ({count} warnings)"));
            outputs.extend(messages);
            success &= clippy.status.success();
            if !quick {
                let (status, log) = execute_merged(dir, "cargo", &["test", "--no-fail-fast"])?;
                let (passed, failed, messages) = dehydrate_cargo_test_output(&log);
                summary.push(format!("test ({passed} passed, {failed} failed)"));
                if !status.success() && messages.is_empty() {
                    outputs.extend(cargo_error_lines(&log));
                }
                failures = messages;
                success &= status.success();
            }
        }
        ProjectStack::Node => {
            let manager = if dir.join("pnpm-lock.yaml").exists() {
                "pnpm"
            } else if dir.join("yarn.lock").exists() {
                "yarn"
            } else if dir.join("bun.lock").exists() || dir.join("bun.lockb").exists() {
                "bun"
            } else {
                "npm"
            };
            if dir.join("tsconfig.json").exists() && dir.join("node_modules/.bin/tsc").exists() {
                let typecheck = execute(
                    dir,
                    "npx",
                    &["--no-install", "tsc", "--noEmit", "--pretty", "false"],
                )?;
                outputs.extend(dehydrate_node_output(&combined(&typecheck), dir));
                success &= typecheck.status.success();
                summary.push("typecheck".to_owned());
            }
            if !quick && package_has_test(dir) {
                let args: Vec<&str> = match manager {
                    "pnpm" => vec!["test", "--", "--run"],
                    "yarn" => vec!["test", "--run"],
                    "bun" => vec!["test", "--", "--run"],
                    _ => vec!["test", "--", "--run"],
                };
                let mut args = args;
                if package_script_mentions(dir, "jest") {
                    args = match manager {
                        "pnpm" => vec!["test", "--", "--watchAll=false"],
                        "yarn" => vec!["test", "--watchAll=false"],
                        "bun" => vec!["test", "--", "--watchAll=false"],
                        _ => vec!["test", "--", "--watchAll=false"],
                    };
                }
                let test = execute(dir, manager, &args)?;
                outputs.extend(dehydrate_node_output(&combined(&test), dir));
                success &= test.status.success();
                summary.push("test".to_owned());
            }
        }
        ProjectStack::DotNet => {
            let build = execute(
                dir,
                "dotnet",
                &[
                    "build",
                    "--nologo",
                    "-v",
                    "quiet",
                    "-clp:ErrorsOnly;NoSummary",
                ],
            )?;
            outputs.extend(dehydrate_dotnet_output(&combined(&build), dir));
            success &= build.status.success();
            summary.push("build".to_owned());
            if !quick {
                let test = execute(
                    dir,
                    "dotnet",
                    &["test", "--nologo", "--logger", "console;verbosity=minimal"],
                )?;
                outputs.extend(dehydrate_dotnet_output(&combined(&test), dir));
                success &= test.status.success();
                summary.push("test".to_owned());
            }
        }
        ProjectStack::Python => {
            if !quick {
                let test = execute(dir, "pytest", &["-q", "--tb=short", "--no-header"])?;
                outputs.extend(dehydrate_node_output(&combined(&test), dir));
                success &= test.status.success();
                summary.push("pytest".to_owned());
            }
        }
        ProjectStack::Godot => {
            let godot_bin = resolve_godot_bin();
            let project = dir.to_string_lossy();
            let check = execute(
                dir,
                &godot_bin,
                &["--headless", "--path", &project, "--import"],
            )?;
            let messages = dehydrate_godot_output(&combined(&check), dir);
            success &= check.status.success() && godot_messages_ok(&messages);
            outputs.extend(messages);
            summary.push("headless-import".to_owned());
            let gd_files = changed_gd_files(dir);
            if !gd_files.is_empty() {
                for gd in &gd_files {
                    let sc = execute(
                        dir,
                        &godot_bin,
                        &["--headless", "--path", &project, "--check-only", "-s", gd],
                    )?;
                    let msgs = dehydrate_godot_output(&combined(&sc), dir);
                    success &= sc.status.success() && godot_messages_ok(&msgs);
                    outputs.extend(msgs);
                }
                summary.push(format!("gdscript-check ({})", gd_files.len()));
            }
            if !quick && dir.join("addons/gut/gut_cmdln.gd").is_file() {
                let test = execute(
                    dir,
                    &godot_bin,
                    &[
                        "--headless",
                        "--path",
                        &project,
                        "-s",
                        "addons/gut/gut_cmdln.gd",
                        "-gexit",
                    ],
                )?;
                let messages = dehydrate_godot_output(&combined(&test), dir);
                success &= test.status.success() && godot_messages_ok(&messages);
                outputs.extend(messages);
                summary.push("gut".to_owned());
            }
            if !quick && dir.join("addons/gdUnit4/runtest.sh").is_file() {
                let has_display = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
                    || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
                let (prog, args) = gdunit4_command(has_display, on_path("xvfb-run"));
                let test = execute_with_env(dir, prog, args, &[("GODOT_BIN", &godot_bin)])?;
                let messages = dehydrate_gdunit4_output(&combined(&test), dir);
                success &= test.status.success() && gdunit4_stats_ok(&messages);
                outputs.extend(messages);
                summary.push("gdunit4".to_owned());
            }
            if success {
                outputs.clear();
            }
        }
    }
    if success && outputs.is_empty() {
        outputs.push(format!(
            "{} in {:.1}s",
            summary.join(", "),
            start.elapsed().as_secs_f32()
        ));
    }
    let (rest, omitted) = truncate_lines(&outputs, max_lines);
    let mut lines = failures;
    lines.extend(rest);
    let mut summary = summary.join(", ");
    if omitted > 0 {
        summary.push_str(&format!("; {omitted} lines omitted"));
    }
    Ok(Report {
        stack: stack.name(),
        success,
        summary,
        lines,
    })
}

fn execute(dir: &Path, program: &str, args: &[&str]) -> Result<Output> {
    execute_with_env(dir, program, args, &[])
}

fn execute_with_env(
    dir: &Path,
    program: &str,
    args: &[&str],
    envs: &[(&str, &str)],
) -> Result<Output> {
    command(dir, program, args, envs)
        .output()
        .with_context(|| format!("failed to execute {program}"))
}

/// Like [`execute`], with stdout and stderr sharing one pipe to keep their relative order.
fn execute_merged(dir: &Path, program: &str, args: &[&str]) -> Result<(ExitStatus, String)> {
    let (mut reader, writer) = std::io::pipe()?;
    let mut cmd = command(dir, program, args, &[]);
    cmd.stdout(writer.try_clone()?).stderr(writer);
    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to execute {program}"))?;
    // The command still holds the write ends; reading would never see the end.
    drop(cmd);
    let mut log = Vec::new();
    reader.read_to_end(&mut log)?;
    let status = child.wait()?;
    Ok((status, String::from_utf8_lossy(&log).into_owned()))
}

fn command(dir: &Path, program: &str, args: &[&str], envs: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(dir)
        .env("CI", "1")
        .env("NO_COLOR", "1")
        .env("FORCE_COLOR", "0")
        .env("DOTNET_NOLOGO", "1")
        .env("DOTNET_CLI_TELEMETRY_OPTOUT", "1");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd
}

fn combined(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn package_has_test(dir: &Path) -> bool {
    package_json(dir)
        .and_then(|v| {
            v.pointer("/scripts/test")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .is_some()
}
fn package_script_mentions(dir: &Path, needle: &str) -> bool {
    package_json(dir)
        .and_then(|v| {
            v.pointer("/scripts/test")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .is_some_and(|script| script.contains(needle))
}
fn package_json(dir: &Path) -> Option<Value> {
    fs::read_to_string(dir.join("package.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir() -> PathBuf {
        ertangle_test_support::temp_dir("ertangle-check")
    }

    #[test]
    fn detects_project_markers() {
        let root = temp_dir();
        for marker in ["Cargo.toml", "package.json", "App.sln", "pyproject.toml"] {
            fs::write(root.join(marker), "").expect("write marker");
        }
        assert_eq!(
            detect_stacks(&root),
            vec![
                ProjectStack::Rust,
                ProjectStack::Node,
                ProjectStack::DotNet,
                ProjectStack::Python
            ]
        );
        let nested = root.join("src").join("App");
        fs::create_dir_all(&nested).expect("create nested project");
        fs::write(nested.join("App.csproj"), "").expect("write project");
        assert!(detect_stacks(&root).contains(&ProjectStack::DotNet));
    }

    #[test]
    fn strips_csi_and_osc_sequences() {
        assert_eq!(
            strip_ansi("\x1b[31mred\x1b[0m \x1b]0;title\x07ok"),
            "red ok"
        );
    }

    #[test]
    fn dehydrates_and_deduplicates_cargo_messages() {
        let root = temp_dir();
        let diagnostic = r#"{"reason":"compiler-message","message":{"level":"warning","code":{"code":"dead_code"},"message":"unused","spans":[{"file_name":"src/lib.rs","line_start":3,"column_start":2,"is_primary":true}]}}"#;
        let (count, lines) = dehydrate_cargo_json(&format!("{diagnostic}\n{diagnostic}"), &root);
        assert_eq!(count, 1);
        assert_eq!(lines, vec!["src/lib.rs:3:2: warning[dead_code]: unused"]);
    }

    #[test]
    fn names_a_failure_reported_as_an_error_line() {
        let raw = r#"     Running unittests src/lib.rs (target/debug/deps/ertangle_daemon-0a1b2c)

running 2 tests
test xhost_link::tests::a_waiting_request ... FAILED

failures:

---- xhost_link::tests::a_waiting_request stdout ----
some log line
Error: "timed_out"


failures:
    xhost_link::tests::a_waiting_request

test result: FAILED. 600 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out

error: test failed, to rerun pass `-p ertangle-daemon --lib`
     Running unittests src/lib.rs (target/debug/deps/ertangle_tui-0a1b2c)
noise from a later binary
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"#;
        let (passed, failed, lines) = dehydrate_cargo_test_output(raw);
        assert_eq!((passed, failed), (603, 1));
        assert_eq!(
            lines,
            vec![
                "FAILED ertangle_daemon::xhost_link::tests::a_waiting_request",
                "  Error: \"timed_out\"",
            ]
        );
    }

    #[test]
    fn names_failures_across_crates() {
        let raw = r"     Running unittests src/lib.rs (target/debug/deps/alpha-11)
test a::one ... FAILED

failures:

---- a::one stdout ----

thread 'a::one' (7) panicked at src/a.rs:3:5:
assertion `left == right` failed
  left: 1
 right: 2
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace

failures:
    a::one

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
     Running tests/it.rs (target/debug/deps/it-22.exe)
test two - should panic ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
   Doc-tests beta
test src/lib.rs - f (line 3) ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out";
        let (_, failed, lines) = dehydrate_cargo_test_output(raw);
        assert_eq!(failed, 3);
        assert_eq!(
            lines,
            vec![
                "FAILED alpha::a::one",
                "  thread 'a::one' (7) panicked at src/a.rs:3:5:",
                "  assertion `left == right` failed",
                "    left: 1",
                "   right: 2",
                "FAILED it::two",
                "FAILED beta::src/lib.rs - f (line 3)",
            ]
        );
    }

    #[test]
    fn bounds_failing_tests_and_their_messages() {
        let mut raw = String::from("---- t0 stdout ----\n");
        raw.push_str(&"x".repeat(MAX_FAILURE_LINE_CHARS + 1));
        raw.push_str(&"\nmore".repeat(MAX_FAILURE_LINES + 1));
        for i in 1..MAX_FAILED_TESTS + 3 {
            raw.push_str(&format!("\n---- t{i} stdout ----\nboom"));
        }
        let (_, _, lines) = dehydrate_cargo_test_output(&raw);
        assert!(lines.iter().any(|l| l.ends_with("x…")));
        assert!(lines.contains(&"  (2 more lines)".to_owned()));
        assert!(!lines.contains(&format!("FAILED t{MAX_FAILED_TESTS}")));
        assert_eq!(
            lines.last().map(String::as_str),
            Some("(3 more failing tests omitted)")
        );
    }

    #[test]
    fn keeps_cargo_errors_of_a_run_that_names_no_test() {
        let raw = "running 1 test\nerror: test failed, to rerun pass `--lib`\nok";
        assert!(dehydrate_cargo_test_output(raw).2.is_empty());
        assert_eq!(
            cargo_error_lines(raw),
            vec!["error: test failed, to rerun pass `--lib`"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn merged_execution_keeps_stream_order() -> Result<()> {
        let script = "echo a; echo b >&2; echo c; exit 3";
        let (status, log) = execute_merged(Path::new("."), "sh", &["-c", script])?;
        assert_eq!((status.code(), log.as_str()), (Some(3), "a\nb\nc\n"));
        Ok(())
    }

    #[test]
    fn dehydrates_node_output() {
        let root = temp_dir();
        let root_text = root.to_string_lossy();
        let raw = format!("\x1b[31mError\x1b[0m\nat fn ({root_text}/src/main.ts:1:2)\nat fn (node_modules/pkg/a.js:3:4)\n\n vite v5 ready");
        let lines = dehydrate_node_output(&raw, &root);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1], "at fn (src/main.ts:1:2)");
    }

    #[test]
    fn dehydrates_dotnet_diagnostics() {
        let root = temp_dir();
        let absolute = root.join("src/App.cs");
        let raw = format!("{}(4,5): error CS1061: missing [{}]\n{}(4,5): error CS1061: missing [{}]\nat System.Runtime.CompilerServices.TaskAwaiter.GetResult()\n", absolute.display(), root.join("App.csproj").display(), absolute.display(), root.join("Other.csproj").display());
        let lines = dehydrate_dotnet_output(&raw, &root);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("src/App.cs(4,5): error CS1061"));
        assert!(!lines[0].contains(".csproj"));
    }

    #[test]
    fn detects_and_parses_godot_stack() {
        let root = temp_dir();
        assert!(!detect_stacks(&root).contains(&ProjectStack::Godot));
        fs::write(root.join("project.godot"), "config_version=5\n").expect("write marker");
        assert_eq!(detect_stacks(&root), vec![ProjectStack::Godot]);
        assert_eq!(
            parse_stacks(Some("godot"), &root).expect("parse godot"),
            vec![ProjectStack::Godot]
        );
        assert_eq!(ProjectStack::Godot.name(), "godot");
    }

    #[test]
    fn dehydrates_godot_output() {
        let root = temp_dir();
        let raw =
            "\x1b[1mGodot Engine v4.3.stable.official.77dcf97d8 - https://godotengine.org\x1b[0m\n\
Vulkan API 1.3.255 - Forward+ - Using Device #0: llvmpipe\n\
\n\
SCRIPT ERROR: Parse Error: Identifier \"foo\" not declared in the current scope.\n\
          at: GDScript::reload (res://scripts/player.gd:42)\n\
SCRIPT ERROR: Parse Error: Identifier \"foo\" not declared in the current scope.\n\
          at: GDScript::reload (res://scripts/player.gd:42)\n\
ERROR: Failed to load script \"res://scripts/player.gd\" with error \"Parse error\".\n\
   at: load (modules/gdscript/gdscript.cpp:2936)\n";
        let lines = dehydrate_godot_output(raw, &root);
        assert_eq!(
            lines,
            vec![
                "scripts/player.gd:42: SCRIPT ERROR: Parse Error: Identifier \"foo\" not declared in the current scope.",
                "modules/gdscript/gdscript.cpp:2936: ERROR: Failed to load script \"scripts/player.gd\" with error \"Parse error\".",
            ]
        );
        assert!(!godot_messages_ok(&lines));
        assert!(godot_messages_ok(&["all good".to_owned()]));
    }

    #[test]
    fn godot_filters_shutdown_noise_and_checks_gdunit4_stats() {
        let root = temp_dir();
        let raw = "\
ERROR: Capture not registered: 'beehave'\n\
   at: capture (core/debugger/engine_debugger.cpp:62)\n\
core/io/resource.cpp:810: ERROR: 3 resources still in use at exit\n\
WARNING: ObjectDB instances leaked at exit\n\
RID allocations of type 'N10RendererRD' leaked\n\
[  12% ] Importing...\n\
[ 100% ] Saving...\n\
[ DONE ] Editor layout\n\
| 0 errors | 0 failures |\n";
        let lines = dehydrate_godot_output(raw, &root);
        assert_eq!(lines, vec!["| 0 errors | 0 failures |"]);
        assert!(godot_messages_ok(&lines));
        assert!(gdunit4_stats_ok(&lines));
        assert!(!gdunit4_stats_ok(&["| 1 errors | 0 failures |".to_owned()]));
        assert!(godot_messages_ok(&[
            "core/debugger/engine_debugger.cpp:62: ERROR: Capture not registered: 'beehave'"
                .to_owned(),
            "WARNING: ObjectDB instances leaked at exit".to_owned(),
        ]));
        assert!(!godot_messages_ok(&[
            "scripts/a.gd:10: SCRIPT ERROR: Invalid call".to_owned(),
        ]));
        assert_eq!(
            gdunit4_command(false, true).0,
            "xvfb-run",
            "headless without DISPLAY should wrap with xvfb-run"
        );
        assert_eq!(
            gdunit4_command(true, true).0,
            "sh",
            "existing DISPLAY should run sh directly"
        );
    }

    #[test]
    fn dehydrates_gdunit4_output_and_ignores_runtime_error_on_pass() {
        let root = temp_dir();
        let passing_raw = "\
Beehave initialized!\n\
[MonsterEditor] loaded\n\
Run Test Suite res://test/foo_test.gd\n\
\tSTARTED test_a\n\
modules/gdscript/gdscript_lambda_callable.cpp:110: ERROR: Lambda capture at index 1 was freed\n\
player spawned\n\
\tPASSED test_a\n\
Statistics:\n\
| 1 tests cases | 0 errors | 0 failures |\n\
Overall Summary:\n\
| 1 tests cases | 0 errors | 0 failures |\n";
        let pass_lines = dehydrate_gdunit4_output(passing_raw, &root);
        assert_eq!(
            pass_lines,
            vec![
                "Overall Summary:",
                "| 1 tests cases | 0 errors | 0 failures |"
            ]
        );
        assert!(gdunit4_stats_ok(&pass_lines));

        let failing_raw = "\
Run Test Suite res://test/ok_test.gd\n\
\tPASSED test_ok\n\
Statistics:\n\
| 1 tests cases | 0 errors | 0 failures |\n\
Run Test Suite res://test/bar_test.gd\n\
\tSTARTED test_hp\n\
\tFAILED test_hp (res://test/bar_test.gd:42)\n\
\t\tReport:\n\
\t\tExpecting:\n\
\t\t '2'\n\
\t\t but was\n\
\t\t '1'\n\
\tPASSED test_other\n\
WARNING: unused signal\n\
Statistics:\n\
| 2 tests cases | 0 errors | 1 failures |\n\
Overall Summary:\n\
| 3 tests cases | 0 errors | 1 failures |\n";
        let fail_lines = dehydrate_gdunit4_output(failing_raw, &root);
        assert_eq!(
            fail_lines,
            vec![
                "FAILED test_hp (test/bar_test.gd:42)",
                "Report:",
                "Expecting:",
                "'2'",
                "but was",
                "'1'",
                "| 2 tests cases | 0 errors | 1 failures |",
                "Overall Summary:",
                "| 3 tests cases | 0 errors | 1 failures |",
            ]
        );
        assert!(!gdunit4_stats_ok(&fail_lines));
    }

    #[test]
    fn changed_gd_files_handles_non_ascii_paths() {
        let dir = temp_dir();
        let run_git = |args: &[&str]| {
            let out = Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .current_dir(&dir)
                .output()
                .expect("run git");
            assert!(out.status.success(), "git {args:?} failed");
        };
        run_git(&["init"]);
        fs::write(dir.join("腳本.gd"), "extends Node\n").expect("write initial gd");
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "init"]);

        fs::write(dir.join("腳本.gd"), "extends Node2D\n").expect("modify gd");
        fs::write(dir.join("新角色.gd"), "extends Node\n").expect("new gd");
        assert_eq!(
            changed_gd_files(&dir),
            vec!["新角色.gd".to_owned(), "腳本.gd".to_owned()]
        );
    }

    #[test]
    fn godot_location_requires_numeric_line() {
        assert_eq!(
            godot_location("at: f (res://a.gd:7)"),
            Some(("res://a.gd".to_owned(), "7".to_owned()))
        );
        assert_eq!(godot_location("at: f (res://a.gd:x)"), None);
        assert_eq!(godot_location("not a location"), None);
    }

    #[test]
    fn truncates_with_omission_count() {
        let lines = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        assert_eq!(
            truncate_lines(&lines, 2),
            (vec!["a".to_owned(), "b".to_owned()], 1)
        );
    }
}
