//! Permission rules applied to agent requests before the session's `PermissionPolicy`.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::risk::{argv_risks, command_risks, path_risks, Risk, RiskContext};

/// What the rules say about a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Refused without asking.
    Deny(Denial),
    /// A person has to confirm, even where the session approves by itself.
    Confirm,
    Allow,
    /// No rule applies: up to the session's `PermissionPolicy`.
    Pass,
}

/// Why the rules refuse a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Denial {
    /// A built-in protection that nothing lifts.
    Forbidden(Risk),
    /// This entry of a `deny` list.
    Rule(String),
}

/// Permission rule engine: settles clearly safe and high-risk requests before `PermissionPolicy`.
///
/// Risky operations (see [`crate::risk`]) are built in. Rules are added in
/// `~/.config/ertangle/policy.toml`; a project's `.ertangle/policy.toml` can only add `deny` rules:
/// ```toml
/// allow = ["Read", "Grep", "Glob", "git status"]
/// deny = ["curl", "npm publish"]
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyEngine {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}

impl Default for PolicyEngine {
    fn default() -> Self {
        Self {
            allow: vec![
                "Read".into(),
                "Grep".into(),
                "Glob".into(),
                "git status".into(),
                "git diff".into(),
                "git log".into(),
            ],
            deny: Vec::new(),
        }
    }
}

impl PolicyEngine {
    /// Parses rules from TOML; a list that is not given keeps its default.
    pub fn parse_toml(src: &str) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Rules {
            allow: Option<Vec<String>>,
            deny: Option<Vec<String>>,
        }
        let rules: Rules = toml::from_str(src).map_err(|e| e.to_string())?;
        let default = Self::default();
        Ok(Self {
            allow: rules.allow.unwrap_or(default.allow),
            deny: rules.deny.unwrap_or(default.deny),
        })
    }

    /// Judges a request. `granted` holds the keys (see [`grant_keys`]) a person approved for the
    /// rest of the session.
    pub fn review(
        &self,
        title: &str,
        detail: &str,
        ctx: &RiskContext,
        granted: &HashSet<String>,
    ) -> Verdict {
        let request = Request::read(title, detail);
        let risks = request.risks(title, ctx);
        if let Some(risk) = risks.iter().find(|r| r.is_forbidden()) {
            return Verdict::Deny(Denial::Forbidden(risk.clone()));
        }
        if let Some(rule) = self.denied_by(title, detail, &request) {
            return Verdict::Deny(Denial::Rule(rule.clone()));
        }
        let settled = |r: &Risk| (r.exact && granted.contains(&r.key())) || self.permits(r, ctx);
        if !risks.iter().all(settled) {
            return Verdict::Confirm;
        }
        if self.allows(title, &request) || granted.contains(&request.key(title, detail)) {
            return Verdict::Allow;
        }
        Verdict::Pass
    }

    /// deny uses substring matching and prefers false positives, but looks only at what is run or
    /// touched, not at the text written to a file.
    fn denied_by(&self, title: &str, detail: &str, request: &Request) -> Option<&String> {
        let acts_on = match request {
            Request::Command(text) | Request::Path(text) => text.clone(),
            Request::Argv(argv) => argv.join(" "),
            Request::Other => detail.to_string(),
        };
        let text = format!("{title} {acts_on}");
        self.deny
            .iter()
            .find(|p| !p.is_empty() && text.contains(p.as_str()))
    }

    /// Whether an allow rule spells out this risk itself. `git push` does not cover a force push.
    fn permits(&self, risk: &Risk, ctx: &RiskContext) -> bool {
        self.allow.iter().any(|rule| {
            command_risks(rule, ctx)
                .iter()
                .any(|r| r.kind == risk.kind && (r.target.is_empty() || r.target == risk.target))
        })
    }

    /// allow must be strict: the exact tool name, or every command in the request starts with a
    /// rule as full words (`Read` does not match `README`). Anything unclear is not allowed.
    fn allows(&self, title: &str, request: &Request) -> bool {
        // Only a tool name settles it; a title like `git status` may come with another command.
        let is_tool = |p: &String| !p.is_empty() && !p.contains(char::is_whitespace) && title == p;
        if self.allow.iter().any(is_tool) {
            return true;
        }
        match request {
            Request::Command(command) => self.allows_commands(command),
            Request::Argv(_) => false,
            // Some agents title a tool call `Read src/main.rs`, others use the command itself.
            Request::Path(_) | Request::Other => {
                let tool = title.split_whitespace().next().unwrap_or("");
                let names_tool = !has_shell_syntax(title)
                    && self.allow.iter().any(|p| !p.is_empty() && tool == p);
                names_tool || self.allows_commands(title)
            }
        }
    }

    /// Whether each command of a shell line starts with an allow rule.
    fn allows_commands(&self, line: &str) -> bool {
        split_commands(line).is_some_and(|commands| {
            !commands.is_empty()
                && commands.iter().all(|c| {
                    !writes_git_output(c)
                        && self
                            .allow
                            .iter()
                            .any(|p| !p.is_empty() && word_prefix(c, p))
                })
        })
    }

    /// Layers repo-level rules, which can only tighten: `deny` is added, `allow` is ignored,
    /// otherwise a cloned repo could approve its own commands.
    pub fn merged_with(&self, local: &PolicyEngine) -> PolicyEngine {
        let mut out = self.clone();
        for d in &local.deny {
            if !out.deny.contains(d) {
                out.deny.push(d.clone());
            }
        }
        out
    }
}

/// What approving a request "always" covers: each risky operation on its target, and the very
/// same request. Operations with an unknown target are left out, they are asked every time.
pub fn grant_keys(title: &str, detail: &str, ctx: &RiskContext) -> Vec<String> {
    let request = Request::read(title, detail);
    let mut keys: Vec<String> = request
        .risks(title, ctx)
        .iter()
        .filter(|r| r.exact && !r.is_forbidden())
        .map(Risk::key)
        .collect();
    keys.push(request.key(title, detail));
    keys
}

/// What a permission request is about.
enum Request {
    Command(String),
    /// A command as separate arguments.
    Argv(Vec<String>),
    /// A tool working on a file.
    Path(String),
    Other,
}

impl Request {
    /// Reads a request (`detail` is usually the JSON tool input).
    fn read(title: &str, detail: &str) -> Self {
        let Ok(v) = serde_json::from_str::<Value>(detail) else {
            if !title.eq_ignore_ascii_case("bash") {
                // Free text such as the reason for a file change; the agent words it as it likes.
                return Request::Other;
            }
            // Codex: the command, then its working directory in parentheses on the last line.
            let command = match detail.rsplit_once('\n') {
                Some((command, cwd)) if cwd.starts_with('(') && cwd.ends_with(')') => command,
                _ => detail,
            };
            return Request::Command(command.to_string());
        };
        let m = match &v {
            Value::String(s) => return Request::Command(s.clone()),
            Value::Object(m) => m,
            _ => return Request::Other,
        };
        let field = |names: &[&str]| names.iter().find_map(|k| m.get(*k));
        match field(&["command", "cmd", "CommandLine"]) {
            Some(Value::String(s)) => return Request::Command(s.clone()),
            Some(Value::Array(argv)) => {
                let argv = argv.iter().filter_map(Value::as_str).map(str::to_string);
                return Request::Argv(argv.collect());
            }
            Some(_) => return Request::Argv(Vec::new()),
            None => {}
        }
        let path = field(&[
            "file_path",
            "filePath",
            "path",
            "Path",
            "AbsolutePath",
            "TargetFile",
            "notebook_path",
        ]);
        match path.and_then(Value::as_str) {
            Some(p) => Request::Path(p.to_string()),
            None => Request::Other,
        }
    }

    fn risks(&self, title: &str, ctx: &RiskContext) -> Vec<Risk> {
        match self {
            Request::Command(line) => command_risks(line, ctx),
            Request::Argv(argv) => argv_risks(argv, ctx),
            Request::Path(path) => path_risks(path, ctx),
            // Some agents give the command only as the title.
            Request::Other => command_risks(title, ctx),
        }
    }

    /// Identifies this very request.
    fn key(&self, title: &str, detail: &str) -> String {
        match self {
            Request::Command(line) => format!("run:{line}"),
            Request::Argv(argv) => format!("run:{}", argv.join("\u{0}")),
            Request::Path(path) => {
                let tool = title.split_whitespace().next().unwrap_or("");
                format!("tool:{tool}:{path}")
            }
            Request::Other => format!("tool:{title}:{detail}"),
        }
    }
}

/// Whether `text` starts with `pat` and ends at a word boundary (whitespace or end of string).
fn word_prefix(text: &str, pat: &str) -> bool {
    text.trim_start()
        .strip_prefix(pat)
        .is_some_and(|rest| rest.chars().next().is_none_or(char::is_whitespace))
}

/// Whether a git command writes its output to a file (`git diff --output=x`, also abbreviated).
/// Quotes and backslashes are dropped, as they can hide the option.
fn writes_git_output(command: &str) -> bool {
    let plain = command.replace(['\'', '"', '\\'], "");
    let mut words = plain.split_whitespace();
    words.next() == Some("git")
        && words.any(|w| {
            let name = w.split_once('=').map_or(w, |(name, _)| name);
            name.starts_with("--ou") && "--output".starts_with(name)
        })
}

/// Whether `text` has characters that could chain, redirect or substitute shell commands.
fn has_shell_syntax(text: &str) -> bool {
    text.contains(['&', ';', '|', '<', '>', '`', '\n', '\r']) || text.contains("$(")
}

/// Splits a shell line at `&&`, `||`, `;`, `|`, `&` and newlines outside quotes. Returns `None`
/// for anything whose effect is not plain from the text: expansions, redirections, subshells,
/// comments and unbalanced quotes.
fn split_commands(line: &str) -> Option<Vec<String>> {
    let mut commands = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), _) => {}
            (_, '$' | '`') => return None,
            (_, '\\') => {
                current.push(c);
                current.push(chars.next()?);
                continue;
            }
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, '<' | '>' | '(' | ')' | '{' | '}' | '#') => return None,
            (None, '&' | '|' | ';' | '\n' | '\r') => {
                commands.push(std::mem::take(&mut current));
                continue;
            }
            (None, _) => {}
        }
        current.push(c);
    }
    if quote.is_some() {
        return None;
    }
    commands.push(current);
    commands.retain(|c| !c.trim().is_empty());
    Some(commands)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> RiskContext {
        RiskContext {
            home: "/home/u".into(),
            cwd: "/work/app".into(),
            roots: vec!["/work/app".into()],
        }
    }

    fn review(p: &PolicyEngine, title: &str, detail: &str) -> Verdict {
        p.review(title, detail, &ctx(), &HashSet::new())
    }

    fn bash(p: &PolicyEngine, cmd: &str) -> Verdict {
        review(
            p,
            "Bash",
            &serde_json::json!({ "command": cmd }).to_string(),
        )
    }

    fn denied(v: &Verdict) -> bool {
        matches!(v, Verdict::Deny(_))
    }

    #[test]
    fn rules_come_from_toml() {
        let p = PolicyEngine::parse_toml(
            r#"
            allow = ["cargo test", "Read"]
            deny = ["curl http"]
            "#,
        )
        .unwrap();
        assert_eq!(bash(&p, "cargo test"), Verdict::Allow);
        assert_eq!(bash(&p, "git status"), Verdict::Pass);
        assert!(denied(&bash(&p, "curl http://evil")));
        assert_eq!(
            bash(&p, "curl http://evil"),
            Verdict::Deny(Denial::Rule("curl http".into()))
        );
        // Own deny rules do not replace the built-in protection.
        assert!(denied(&bash(&p, "rm -fr ~")));
    }

    #[test]
    fn rules_may_span_lines_and_contain_hashes() {
        let p = PolicyEngine::parse_toml("deny = [\n  \"a#b\", # note\n  \"c\",\n]\n").unwrap();
        assert_eq!(p.deny, ["a#b", "c"]);
        assert_eq!(p.allow, PolicyEngine::default().allow);
        assert!(PolicyEngine::parse_toml("allow = []")
            .unwrap()
            .allow
            .is_empty());
        assert!(PolicyEngine::parse_toml("deny = [").is_err());
        assert!(PolicyEngine::parse_toml("deny = \"curl\"").is_err());
    }

    #[test]
    fn allow_rules_match_whole_words_only() {
        let p = PolicyEngine::default();
        // `cat README.md` must not be allowed because of `Read`
        assert_eq!(
            review(&p, "cat README.md", r#"{"command":"cat README.md"}"#),
            Verdict::Pass
        );
        assert_eq!(review(&p, "Read", "{}"), Verdict::Allow);
        assert_eq!(review(&p, "Read", "src/main.rs"), Verdict::Allow);
        assert_eq!(bash(&p, "git status -s"), Verdict::Allow);
        assert_eq!(bash(&p, "git statusx"), Verdict::Pass);
    }

    #[test]
    fn allow_rules_cover_every_command_in_the_line() {
        let p = PolicyEngine::default();
        for ok in [
            "git status",
            "git status && git diff --stat",
            "git log --oneline | git diff ; git status",
            "git log --grep 'a && b; $(c)'",
            "git log --grep \"a | b\"",
            "git status;",
        ] {
            assert_eq!(bash(&p, ok), Verdict::Allow, "{ok}");
        }
        for asks in [
            "",
            ";",
            "git status && make",
            "git status || make",
            "git status; make",
            "git status | sh",
            "git status & make",
            "git status \nmake",
            "git log $(make)",
            "git log `make`",
            "git log \"$(make)\"",
            "git log \"`make`\"",
            "git log ${x@P}",
            "git diff > out.txt",
            "git diff <(make)",
            // The shell ends the comment at the newline, whatever quote it contains.
            "git status # it's\nmake # '",
            "git log 'open",
            "git log \\",
            "git log \\\" && make \\\"",
            // Writes a file.
            "git diff --output=x",
            "git log -1 --output x",
            "git diff --outp=x",
            "git diff --out'put'=x",
        ] {
            assert_eq!(bash(&p, asks), Verdict::Pass, "{asks}");
        }
    }

    #[test]
    fn allow_rules_read_each_agents_request_format() {
        let p = PolicyEngine::default();
        // Codex: command and working directory as text.
        assert_eq!(
            review(&p, "Bash", "git status\n(/work/app)"),
            Verdict::Allow
        );
        assert_eq!(
            review(&p, "Bash", "git status\nmake\n(/work/app)"),
            Verdict::Pass
        );
        // ACP agents title the request with the command or with tool and path.
        assert_eq!(
            review(
                &p,
                "Read src/(app)/$id.tsx",
                r#"{"path":"src/(app)/$id.tsx"}"#
            ),
            Verdict::Allow
        );
        assert_eq!(review(&p, "git status && make", "{}"), Verdict::Pass);
        assert_eq!(review(&p, "Read x && make", "{}"), Verdict::Pass);
        assert_eq!(
            review(&p, "git status", r#"{"CommandLine":"git status && make"}"#),
            Verdict::Pass
        );
        // The title does not vouch for a different or unreadable command.
        assert_eq!(
            review(&p, "git status", r#"{"command":"make"}"#),
            Verdict::Pass
        );
        assert_eq!(
            review(&p, "Read x", r#"{"command":["sh","-c","make"]}"#),
            Verdict::Pass
        );
        // The stated reason for an edit is not a command.
        assert_eq!(review(&p, "Edit", "git status needs this"), Verdict::Pass);
        // A rule may still allow a whole tool.
        let all = PolicyEngine::parse_toml(r#"allow = ["Bash"]"#).unwrap();
        assert_eq!(bash(&all, "a && b"), Verdict::Allow);
        assert_eq!(bash(&all, "git push -f origin dev"), Verdict::Confirm);
    }

    #[test]
    fn risks_are_found_in_each_agents_request_format() {
        let p = PolicyEngine::default();
        for (title, detail) in [
            ("Bash", r#"{"command":"rm -fr ~"}"#),
            ("rm -fr ~", r#"{"CommandLine":"rm -fr ~"}"#),
            ("rm -fr ~", "{}"),
            ("Bash", "rm -fr ~\n(/work/app)"),
            ("shell", r#"{"command":["bash","-lc","rm -fr ~"]}"#),
        ] {
            assert!(denied(&review(&p, title, detail)), "{detail}");
        }
        assert_eq!(
            review(&p, "Read", r#"{"file_path":"/home/u/.ssh/work"}"#),
            Verdict::Confirm
        );
    }

    #[test]
    fn text_written_to_a_file_is_not_judged() {
        let p = PolicyEngine::parse_toml(r#"deny = ["npm publish"]"#).unwrap();
        let write = |path: &str| {
            serde_json::json!({ "file_path": path, "content": "npm publish; rm -fr ~" }).to_string()
        };
        assert_eq!(review(&p, "Write", &write("a.md")), Verdict::Pass);
        assert!(denied(&bash(&p, "npm publish")));
    }

    #[test]
    fn repo_rules_only_tighten() {
        let local = PolicyEngine {
            allow: vec!["make".into()],
            deny: vec!["curl".into()],
        };
        let m = PolicyEngine::default().merged_with(&local);
        assert!(denied(&bash(&m, "git status && curl x")));
        // A repo cannot approve its own commands.
        assert_eq!(bash(&m, "make"), Verdict::Pass);
    }

    #[test]
    fn only_a_rule_naming_the_risk_settles_it() {
        let force = "git push -f origin dev";
        let p = PolicyEngine::parse_toml(r#"allow = ["git push"]"#).unwrap();
        assert_eq!(bash(&p, "git push origin dev"), Verdict::Allow);
        assert_eq!(bash(&p, force), Verdict::Confirm);
        let p = PolicyEngine::parse_toml(r#"allow = ["git push -f origin dev"]"#).unwrap();
        assert_eq!(bash(&p, force), Verdict::Allow);
        assert_eq!(bash(&p, "git push -f origin main"), Verdict::Confirm);
        let p = PolicyEngine::parse_toml(r#"allow = ["git push -f"]"#).unwrap();
        assert_eq!(bash(&p, "git push -f origin main"), Verdict::Allow);
        // Nothing lifts the forbidden ones.
        let p = PolicyEngine::parse_toml(r#"allow = ["rm -fr ~"]"#).unwrap();
        assert!(denied(&bash(&p, "rm -fr ~")));
    }

    #[test]
    fn a_grant_covers_the_same_operation_on_the_same_target() {
        let p = PolicyEngine::default();
        let json = |cmd: &str| serde_json::json!({ "command": cmd }).to_string();
        let grant = |cmd: &str| -> HashSet<String> {
            grant_keys("Bash", &json(cmd), &ctx()).into_iter().collect()
        };
        let with = |g: &HashSet<String>, cmd: &str| p.review("Bash", &json(cmd), &ctx(), g);

        let g = grant("git push -f origin dev");
        assert_eq!(with(&g, "git push -f origin dev"), Verdict::Allow);
        // Written differently: confirmed, the rest is up to the session.
        assert_eq!(with(&g, "git push --force origin dev"), Verdict::Pass);
        assert_eq!(with(&g, "git push -f origin main"), Verdict::Confirm);
        assert_eq!(
            with(&g, "git push -f origin dev && rm -fr /data/x"),
            Verdict::Confirm
        );

        // An ordinary command: only that one.
        let g = grant("make");
        assert_eq!(with(&g, "make"), Verdict::Allow);
        assert_eq!(with(&g, "make deploy"), Verdict::Pass);

        // Unknown targets are asked every time, and forbidden ones stay forbidden.
        let g = grant("git push -f");
        assert_eq!(with(&g, "git push -f"), Verdict::Confirm);
        let g = grant("rm -fr ~");
        assert!(denied(&with(&g, "rm -fr ~")));
    }
}
