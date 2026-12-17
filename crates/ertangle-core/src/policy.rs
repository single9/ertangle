//! Permission rules applied to agent requests before the session's `PermissionPolicy`.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::risk::{argv_risks, command_risks, path_risks, Risk, RiskContext, RiskKind};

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
    /// A risky operation the user chose to refuse.
    Risk(Risk),
    /// This entry of a `deny` list.
    Rule(String),
}

/// What to do about a risky operation, from lax to strict.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskAction {
    /// Nothing special: up to the rules and the session's `PermissionPolicy`.
    Allow,
    #[default]
    Ask,
    Deny,
}

impl RiskAction {
    pub fn id(self) -> &'static str {
        match self {
            RiskAction::Allow => "allow",
            RiskAction::Ask => "ask",
            RiskAction::Deny => "deny",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        [RiskAction::Allow, RiskAction::Ask, RiskAction::Deny]
            .into_iter()
            .find(|a| a.id() == id)
    }
}

/// The `[risks]` table; an operation that is not named asks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RiskRules {
    pub force_push: Option<RiskAction>,
    pub ssh_key: Option<RiskAction>,
    pub delete_outside: Option<RiskAction>,
}

impl RiskRules {
    pub fn action(&self, kind: RiskKind) -> RiskAction {
        let set = match kind {
            RiskKind::Destroy => Some(RiskAction::Deny),
            RiskKind::Unclear => Some(RiskAction::Ask),
            RiskKind::ForcePush => self.force_push,
            RiskKind::SshKey => self.ssh_key,
            RiskKind::Delete => self.delete_outside,
        };
        set.unwrap_or_default()
    }

    /// Takes what `local` names when it is stricter.
    fn tightened_by(&self, local: &RiskRules) -> RiskRules {
        let stricter = |kind, named: Option<RiskAction>| {
            let own = self.action(kind);
            Some(named.map_or(own, |n| n.max(own)))
        };
        RiskRules {
            force_push: stricter(RiskKind::ForcePush, local.force_push),
            ssh_key: stricter(RiskKind::SshKey, local.ssh_key),
            delete_outside: stricter(RiskKind::Delete, local.delete_outside),
        }
    }
}

/// Permission rule engine: settles clearly safe and high-risk requests before `PermissionPolicy`.
///
/// Risky operations (see [`crate::risk`]) are built in. Rules are added in
/// `~/.config/ertangle/policy.toml`; a project's `.ertangle/policy.toml` can only add `deny` rules:
/// ```toml
/// allow = ["Read", "Grep", "Glob", "git status"]
/// deny = ["curl", "npm publish"]
///
/// [risks]
/// force_push = "deny"
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyEngine {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    #[serde(default)]
    pub risks: RiskRules,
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
            risks: RiskRules::default(),
        }
    }
}

impl PolicyEngine {
    /// Rules that change nothing when layered on others.
    pub fn empty() -> Self {
        Self {
            allow: Vec::new(),
            ..Self::default()
        }
    }

    /// Parses rules from TOML; a list that is not given keeps its default.
    pub fn parse_toml(src: &str) -> Result<Self, String> {
        // A misspelled name must not leave its rules without effect in silence.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Rules {
            allow: Option<Vec<String>>,
            deny: Option<Vec<String>>,
            #[serde(default)]
            risks: RiskRules,
        }
        let rules: Rules = toml::from_str(src).map_err(|e| e.to_string())?;
        let default = Self::default();
        Ok(Self {
            allow: rules.allow.unwrap_or(default.allow),
            deny: rules.deny.unwrap_or(default.deny),
            risks: rules.risks,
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
        let ctx = &request.context(ctx);
        let risks = request.risks(title, ctx);
        if let Some(risk) = risks.iter().find(|r| r.is_forbidden()) {
            return Verdict::Deny(Denial::Forbidden(risk.clone()));
        }
        if let Some(rule) = self.denied_by(title, detail, &request) {
            return Verdict::Deny(Denial::Rule(rule.clone()));
        }
        let refused = |r: &&Risk| self.risks.action(r.kind) == RiskAction::Deny;
        if let Some(risk) = risks.iter().find(refused) {
            return Verdict::Deny(Denial::Risk(risk.clone()));
        }
        if !risks.iter().all(|r| self.settles(r, ctx, granted)) {
            return Verdict::Confirm;
        }
        let approved = || {
            request
                .keys(title, detail)
                .iter()
                .all(|k| granted.contains(k))
        };
        if self.allows(title, &request) || approved() {
            return Verdict::Allow;
        }
        Verdict::Pass
    }

    /// Whether a risky operation needs no further approval.
    fn settles(&self, risk: &Risk, ctx: &RiskContext, granted: &HashSet<String>) -> bool {
        self.risks.action(risk.kind) == RiskAction::Allow
            || (risk.exact && granted.contains(&risk.key()))
            || self.permits(risk, ctx)
    }

    /// The risky operations in a request that a person has to approve.
    pub fn risks_to_confirm(
        &self,
        title: &str,
        detail: &str,
        ctx: &RiskContext,
        granted: &HashSet<String>,
    ) -> Vec<Risk> {
        let request = Request::read(title, detail);
        let ctx = &request.context(ctx);
        let mut risks = request.risks(title, ctx);
        risks.retain(|r| !self.settles(r, ctx, granted));
        risks
    }

    /// deny uses substring matching and prefers false positives, but looks only at what is run or
    /// touched, not at the text written to a file.
    fn denied_by(&self, title: &str, detail: &str, request: &Request) -> Option<&String> {
        let acts_on = match &request.acts {
            Acts::Command(text) => text.clone(),
            Acts::Argv(words) | Acts::Files(words) => words.join(" "),
            Acts::Other => detail.to_string(),
        };
        let text = format!("{title} {acts_on}");
        self.deny
            .iter()
            .find(|p| !p.is_empty() && text.contains(p.as_str()))
    }

    /// Whether an allow rule spells out this risk itself. `git push` does not cover a force push.
    fn permits(&self, risk: &Risk, ctx: &RiskContext) -> bool {
        // A rule means the same wherever the request runs.
        let ctx = &RiskContext {
            run_in: None,
            ..ctx.clone()
        };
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
        match &request.acts {
            Acts::Command(command) => self.allows_commands(command),
            Acts::Argv(_) => false,
            // Some agents title a tool call `Read src/main.rs`, others use the command itself.
            Acts::Files(_) | Acts::Other => {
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
        out.risks = self.risks.tightened_by(&local.risks);
        out
    }
}

/// What approving a request "always" covers: each risky operation on its target, and the very
/// same request. Operations with an unknown target are left out, they are asked every time.
pub fn grant_keys(title: &str, detail: &str, ctx: &RiskContext) -> Vec<String> {
    let request = Request::read(title, detail);
    let mut keys: Vec<String> = request
        .risks(title, &request.context(ctx))
        .iter()
        .filter(|r| r.exact && !r.is_forbidden())
        .map(Risk::key)
        .collect();
    keys.extend(request.keys(title, detail));
    keys
}

/// A permission request in a form people can read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestView {
    pub kind: RequestKind,
    /// The whole command, the files (one per line), or the request as the agent worded it.
    pub subject: String,
    /// The other fields of the request, such as the new content of a file.
    pub fields: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    Command,
    File,
    Other,
}

/// Fields holding the command or the file itself.
const COMMAND_FIELDS: [&str; 3] = ["command", "cmd", "CommandLine"];
const PATH_FIELDS: [&str; 7] = [
    "file_path",
    "filePath",
    "path",
    "Path",
    "AbsolutePath",
    "TargetFile",
    "notebook_path",
];
/// Field holding several files.
const FILES_FIELD: &str = "paths";
/// Fields holding the directory a request runs in.
const DIR_FIELDS: [&str; 4] = ["cwd", "Cwd", "workdir", "working_directory"];

/// Whether the title names an MCP tool, whose approval covers the identical request only.
pub fn is_mcp_tool(title: &str) -> bool {
    title.starts_with("mcp__")
}

/// Spells out a request, leaving nothing of it out.
pub fn view_request(title: &str, detail: &str) -> RequestView {
    let (kind, subject) = match Request::read(title, detail).acts {
        Acts::Command(line) => (RequestKind::Command, line),
        Acts::Argv(argv) => (RequestKind::Command, join_argv(&argv)),
        Acts::Files(paths) => (RequestKind::File, paths.join("\n")),
        Acts::Other => (RequestKind::Other, String::new()),
    };
    let used: &[&str] = match kind {
        RequestKind::Command => &COMMAND_FIELDS,
        RequestKind::File => &PATH_FIELDS,
        RequestKind::Other => &[],
    };
    let mut fields = Vec::new();
    let mut rest = String::new();
    match serde_json::from_str::<Value>(detail) {
        Ok(Value::Object(m)) => {
            // The same lookup order as `Request::read`, so a second spelling still shows.
            let shown = used.iter().find(|k| m.contains_key(**k));
            let is_shown =
                |k: &str| shown == Some(&k) || (kind == RequestKind::File && k == FILES_FIELD);
            for (name, value) in m.iter().filter(|(k, _)| !is_shown(k)) {
                let text = match value {
                    Value::String(s) => s.clone(),
                    Value::Null => continue,
                    other => other.to_string(),
                };
                fields.push((name.clone(), text));
            }
        }
        Ok(Value::String(_)) => {}
        _ if kind == RequestKind::Command => {}
        _ => rest = detail.to_string(),
    }
    // What the agent says it is for comes first, and the old text before the new one.
    fields.sort_by_key(|(name, _)| match name.as_str() {
        "description" => 0,
        "old_string" => 1,
        _ => 2,
    });
    let subject = match kind {
        RequestKind::Other => rest,
        RequestKind::Command | RequestKind::File => subject,
    };
    RequestView {
        kind,
        subject,
        fields,
    }
}

/// Joins arguments so that their boundaries stay visible.
fn join_argv(argv: &[String]) -> String {
    let quoted = argv.iter().map(|a| {
        let plain = !a.is_empty()
            && !a.contains(|c: char| c.is_whitespace() || "'\"\\$`;&|<>()*?#".contains(c));
        if plain {
            a.clone()
        } else {
            format!("'{}'", a.replace('\'', "'\\''"))
        }
    });
    quoted.collect::<Vec<_>>().join(" ")
}

/// What a permission request is about.
struct Request {
    acts: Acts,
    /// The directory it runs in, when the request names one.
    run_in: Option<String>,
}

enum Acts {
    Command(String),
    /// A command as separate arguments.
    Argv(Vec<String>),
    /// A tool working on these files.
    Files(Vec<String>),
    Other,
}

impl Request {
    /// Reads a request (`detail` is usually the JSON tool input).
    fn read(title: &str, detail: &str) -> Self {
        let plain = |acts| Request { acts, run_in: None };
        let Ok(v) = serde_json::from_str::<Value>(detail) else {
            return plain(if title.eq_ignore_ascii_case("bash") {
                Acts::Command(detail.to_string())
            } else {
                // Free text such as a reason; the agent words it as it likes.
                Acts::Other
            });
        };
        match &v {
            Value::String(s) => plain(Acts::Command(s.clone())),
            Value::Object(m) => Request {
                acts: Acts::read(m),
                run_in: DIR_FIELDS
                    .iter()
                    .find_map(|k| m.get(*k)?.as_str())
                    .filter(|dir| !dir.is_empty())
                    .map(str::to_string),
            },
            _ => plain(Acts::Other),
        }
    }

    /// Where this request runs: its own directory if it names one, else the session's.
    fn context(&self, ctx: &RiskContext) -> RiskContext {
        RiskContext {
            run_in: self.run_in.clone().or_else(|| ctx.run_in.clone()),
            ..ctx.clone()
        }
    }

    /// `ctx` is the one [`Self::context`] returns.
    fn risks(&self, title: &str, ctx: &RiskContext) -> Vec<Risk> {
        match &self.acts {
            Acts::Command(line) => command_risks(line, ctx),
            Acts::Argv(argv) => argv_risks(argv, ctx),
            Acts::Files(paths) => paths.iter().flat_map(|p| path_risks(p, ctx)).collect(),
            // Some agents give the command only as the title.
            Acts::Other => {
                let mut risks = command_risks(title, ctx);
                // A title in plain words is not a broken command.
                risks.retain(|r| r.kind != RiskKind::Unclear);
                risks
            }
        }
    }

    /// Identify this very request; never empty. One per file, so that an approval covers the
    /// files it was given for in any combination.
    fn keys(&self, title: &str, detail: &str) -> Vec<String> {
        let keys = match &self.acts {
            Acts::Command(line) => vec![format!("run:{line}")],
            Acts::Argv(argv) => vec![format!("run:{}", argv.join("\u{0}"))],
            // The path of an MCP tool may lie in something else, such as a repository it names.
            Acts::Files(_) if is_mcp_tool(title) => {
                return vec![format!("tool:{title}:{detail}")];
            }
            Acts::Files(paths) => {
                let tool = title.split_whitespace().next().unwrap_or("");
                paths.iter().map(|p| format!("tool:{tool}:{p}")).collect()
            }
            // The whole request, with its directory.
            Acts::Other => return vec![format!("tool:{title}:{detail}")],
        };
        match &self.run_in {
            Some(dir) => keys.iter().map(|k| format!("{k}\u{0}@{dir}")).collect(),
            None => keys,
        }
    }
}

impl Acts {
    fn read(m: &Map<String, Value>) -> Self {
        let field = |names: &[&str]| names.iter().find_map(|k| m.get(*k));
        match field(&COMMAND_FIELDS) {
            Some(Value::String(s)) => return Acts::Command(s.clone()),
            Some(Value::Array(argv)) => {
                let argv = argv.iter().filter_map(Value::as_str).map(str::to_string);
                return Acts::Argv(argv.collect());
            }
            Some(_) => return Acts::Argv(Vec::new()),
            None => {}
        }
        let mut paths: Vec<String> = field(&PATH_FIELDS)
            .and_then(Value::as_str)
            .map(str::to_string)
            .into_iter()
            .collect();
        if let Some(several) = m.get(FILES_FIELD) {
            let several: Option<Vec<&str>> = several
                .as_array()
                .and_then(|list| list.iter().map(Value::as_str).collect());
            // A list that cannot be read may hold anything.
            let Some(several) = several else {
                return Acts::Other;
            };
            paths.extend(several.into_iter().map(str::to_string));
        }
        if paths.is_empty() {
            Acts::Other
        } else {
            Acts::Files(paths)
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
            run_in: None,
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
    fn risky_operations_follow_their_setting() {
        let rules = |action: &str| {
            let src = format!("[risks]\ndelete_outside = \"{action}\"\n");
            PolicyEngine::parse_toml(&src).unwrap()
        };
        let outside = "rm -r /srv/x";
        assert_eq!(bash(&PolicyEngine::default(), outside), Verdict::Confirm);
        assert_eq!(bash(&rules("ask"), outside), Verdict::Confirm);
        assert_eq!(bash(&rules("allow"), outside), Verdict::Pass);
        assert!(matches!(
            bash(&rules("deny"), outside),
            Verdict::Deny(Denial::Risk(_))
        ));
        // Forbidden operations have no setting.
        assert!(matches!(
            bash(&rules("allow"), "rm -r /usr"),
            Verdict::Deny(Denial::Forbidden(_))
        ));
        assert!(PolicyEngine::parse_toml("[risks]\ndestroy = \"allow\"").is_err());
        assert!(PolicyEngine::parse_toml("[risks]\nssh_key = \"yes\"").is_err());
        for action in [RiskAction::Allow, RiskAction::Ask, RiskAction::Deny] {
            assert_eq!(RiskAction::parse(action.id()), Some(action));
        }
    }

    #[test]
    fn a_project_can_only_tighten_risky_operations() {
        use RiskAction::{Allow, Ask, Deny};
        let with = |delete_outside| PolicyEngine {
            risks: RiskRules {
                delete_outside,
                ..RiskRules::default()
            },
            ..PolicyEngine::empty()
        };
        let merged = |global, local| {
            let risks = with(global).merged_with(&with(local)).risks;
            risks.action(RiskKind::Delete)
        };
        assert_eq!(merged(Some(Allow), None), Allow);
        assert_eq!(merged(Some(Allow), Some(Ask)), Ask);
        assert_eq!(merged(None, Some(Allow)), Ask);
        assert_eq!(merged(Some(Deny), Some(Allow)), Deny);
        assert_eq!(merged(None, Some(Deny)), Deny);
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
        assert!(PolicyEngine::parse_toml("denny = [\"curl\"]").is_err());
        assert!(PolicyEngine::parse_toml("[risk]\nforce_push = \"deny\"").is_err());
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
            "git status | tee x",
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
        // What the shell runs cannot be read.
        assert_eq!(bash(&p, "git status | sh"), Verdict::Confirm);
    }

    #[test]
    fn allow_rules_read_each_agents_request_format() {
        let p = PolicyEngine::default();
        assert_eq!(review(&p, "Bash", "git status"), Verdict::Allow);
        assert_eq!(review(&p, "Bash", "git status\nmake"), Verdict::Pass);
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
        assert_eq!(review(&p, "Say \"hi", "{}"), Verdict::Pass);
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
            ("Bash", "rm -fr ~"),
            ("Bash", r#"{"command":"rm -fr *","cwd":"/home/u"}"#),
            (
                "Bash",
                r#"{"command":["rm","-fr","."],"workdir":"/home/u"}"#,
            ),
            ("Bash", r#"{"CommandLine":"rm -fr .","Cwd":"/home/u"}"#),
            ("shell", r#"{"command":["bash","-lc","rm -fr ~"]}"#),
        ] {
            assert!(denied(&review(&p, title, detail)), "{detail}");
        }
        for detail in [
            r#"{"file_path":"/home/u/.ssh/work"}"#,
            r#"{"paths":["a.md","/home/u/.ssh/work"]}"#,
            r#"{"path":"a.md","paths":["/home/u/.ssh/work"]}"#,
            r#"{"path":"work","cwd":"/home/u/.ssh"}"#,
        ] {
            assert_eq!(review(&p, "Read", detail), Verdict::Confirm, "{detail}");
        }
    }

    #[test]
    fn a_request_is_judged_where_it_runs() {
        let p = PolicyEngine::default();
        let run =
            |cmd: &str, cwd: &str| serde_json::json!({ "command": cmd, "cwd": cwd }).to_string();
        assert_eq!(review(&p, "Bash", &run("rm -fr x", "sub")), Verdict::Pass);
        let outside = run("rm -fr x", "/data");
        assert_eq!(review(&p, "Bash", &outside), Verdict::Confirm);
        let risks = p.risks_to_confirm("Bash", &outside, &ctx(), &HashSet::new());
        assert!(matches!(risks.as_slice(), [r] if r.target == "/data/x"));

        // An approval holds for that directory only.
        let granted: HashSet<String> = grant_keys("Bash", &run("make", "/data"), &ctx())
            .into_iter()
            .collect();
        let again = |cwd: &str| p.review("Bash", &run("make", cwd), &ctx(), &granted);
        assert_eq!(again("/data"), Verdict::Allow);
        assert_eq!(again("/srv"), Verdict::Pass);

        // An allow rule does not move with the request.
        let push = run("git push -f origin dev", "/data/lib");
        let with = |rule: &str| {
            let p = PolicyEngine::parse_toml(&format!("allow = [\"{rule}\"]")).unwrap();
            review(&p, "Bash", &push)
        };
        assert_eq!(with("git push -f"), Verdict::Allow);
        assert_eq!(with("git push -f origin dev"), Verdict::Confirm);
    }

    #[test]
    fn approving_files_covers_those_files_only() {
        let p = PolicyEngine::default();
        let mcp = |repo: &str| format!(r#"{{"repo":"{repo}","path":"README.md"}}"#);
        let granted: HashSet<String> = grant_keys("mcp__git__write", &mcp("a"), &ctx())
            .into_iter()
            .collect();
        let again = |repo: &str| p.review("mcp__git__write", &mcp(repo), &ctx(), &granted);
        assert_eq!(again("a"), Verdict::Allow);
        assert_eq!(again("b"), Verdict::Pass);

        let edit =
            |paths: &[&str]| serde_json::json!({ "paths": paths, "diff": paths.len() }).to_string();
        let granted: HashSet<String> = grant_keys("Edit", &edit(&["a", "b"]), &ctx())
            .into_iter()
            .collect();
        let again = |paths: &[&str]| p.review("Edit", &edit(paths), &ctx(), &granted);
        assert_eq!(again(&["a", "b"]), Verdict::Allow);
        assert_eq!(again(&["b"]), Verdict::Allow);
        assert_eq!(again(&["a", "c"]), Verdict::Pass);
        // Nothing known about the files: only the very same request.
        assert_eq!(again(&[]), Verdict::Pass);
        assert_eq!(
            p.review("Edit", r#"{"paths":["a",1]}"#, &ctx(), &granted),
            Verdict::Pass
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
    fn requests_are_spelled_out_in_full() {
        let bash = view_request(
            "Bash",
            r#"{"command":"make\ntest","timeout":5,"description":"Run"}"#,
        );
        assert_eq!(bash.kind, RequestKind::Command);
        assert_eq!(bash.subject, "make\ntest");
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            bash.fields,
            [pair("description", "Run"), pair("timeout", "5")]
        );

        let edit = view_request(
            "Edit",
            r#"{"file_path":"/a","new_string":"n","old_string":"o"}"#,
        );
        assert_eq!(
            (edit.kind, edit.subject.as_str()),
            (RequestKind::File, "/a")
        );
        assert_eq!(
            edit.fields,
            [pair("old_string", "o"), pair("new_string", "n")]
        );

        let codex = view_request("Bash", r#"{"command":"cargo test","cwd":"/work"}"#);
        assert_eq!(codex.subject, "cargo test");
        assert_eq!(codex.fields, [pair("cwd", "/work")]);

        let files = view_request("Edit", r#"{"paths":["a","b"],"diff":"+x"}"#);
        assert_eq!(
            (files.kind, files.subject.as_str()),
            (RequestKind::File, "a\nb")
        );
        assert_eq!(files.fields, [pair("diff", "+x")]);

        let argv = view_request("shell", r#"{"cmd":["rm","a b","c"]}"#);
        assert_eq!(argv.subject, "rm 'a b' c");

        // A second field that also looks like the command is not dropped.
        let two = view_request("Bash", r#"{"command":"ls","cmd":"other"}"#);
        assert_eq!(two.fields, [pair("cmd", "other")]);

        let text = view_request("Permissions", "needs network");
        assert_eq!(text.kind, RequestKind::Other);
        assert_eq!(text.subject, "needs network");
    }

    #[test]
    fn repo_rules_only_tighten() {
        let local = PolicyEngine {
            allow: vec!["make".into()],
            deny: vec!["curl".into()],
            ..PolicyEngine::empty()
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
