//! What a project's own config may change. `<repo>/.ertangle/config.toml` comes with the repo, so
//! unless the user trusts the project it may tighten the user's guardrails but not relax them, and
//! it may not choose what is executed.

use super::{AgentCfg, Config, PermissionPolicy, ReviewMode, DEFAULT_BUDGET_WARN_PERCENT};
use ertangle_core::Role;
use std::path::Path;

impl Config {
    /// Whether `[defaults] trusted_projects` of this (global) config holds `project` or a parent
    /// directory of it. Worktrees live inside their project, so they are covered.
    pub fn trusts(&self, project: &Path) -> bool {
        let Ok(project) = project.canonicalize() else {
            return false;
        };
        #[cfg(test)]
        if test_trust::holds(&project) {
            return true;
        }
        self.defaults
            .trusted_projects
            .iter()
            .filter(|root| Path::new(root).is_absolute())
            .filter_map(|root| Path::new(root).canonicalize().ok())
            .any(|root| project.starts_with(root))
    }

    /// Global config with the config of `project` applied, as far as the project may change it.
    pub fn layered_for(global: Config, local: Config, project: &Path) -> Config {
        let local = global.applied_project_cfg(local, project);
        Config::layered(global, local)
    }

    /// `local`, the config of `project`, without what this (global) config does not let it set.
    pub fn applied_project_cfg(&self, mut local: Config, project: &Path) -> Config {
        if !self.trusts(project) {
            restrict(self, &mut local);
        }
        local
    }

    /// Dotted names of the keys in the config of `cwd` that are ignored, as the project is not
    /// trusted.
    pub fn ignored_project_keys(global_dir: &Path, cwd: &Path) -> Vec<String> {
        let global = Config::load_file(&global_dir.join("config.toml"));
        if global.trusts(cwd) {
            return Vec::new();
        }
        restrict(
            &global,
            &mut Config::load_file(&super::repo_config_path(cwd)),
        )
    }

    /// Whether `table.key = value` would be ignored in the config of `project`.
    pub fn is_refused_in_project(
        global: &Config,
        project: &Path,
        table: &[&str],
        key: &str,
        value: toml::Value,
    ) -> bool {
        if global.trusts(project) {
            return false;
        }
        let entry = toml::Table::from_iter([(key.to_string(), value)]);
        let root = table.iter().rev().fold(entry, |inner, name| {
            toml::Table::from_iter([((*name).to_string(), toml::Value::Table(inner))])
        });
        root.try_into::<Config>()
            .is_ok_and(|mut local| !restrict(global, &mut local).is_empty())
    }
}

/// Removes from `local` what an untrusted project may not set, and returns the names of those keys.
fn restrict(global: &Config, local: &mut Config) -> Vec<String> {
    let mut ignored = Vec::new();
    restrict_permissions(global, local, &mut ignored);
    restrict_limits(global, local, &mut ignored);
    restrict_merging(global, local, &mut ignored);
    for (kind, agent) in &mut local.agents {
        let default = AgentCfg::default();
        let base = global.agents.get(kind).unwrap_or(&default);
        restrict_agent(kind, base, agent, &mut ignored);
    }
    // Handing off spends the quota of another account.
    let auto = global.handoff.auto.unwrap_or(false);
    drop_if(
        &mut local.handoff.auto,
        |on| *on && !auto,
        "handoff.auto",
        &mut ignored,
    );
    if local.handoff.fallback != global.handoff.fallback {
        clear(
            &mut local.handoff.fallback,
            "handoff.fallback",
            &mut ignored,
        );
    }
    ignored
}

/// Limits that have a default when unset, so that a project value alone could raise them.
fn restrict_limits(global: &Config, local: &mut Config, ignored: &mut Vec<String>) {
    let children = global
        .limits
        .max_children
        .unwrap_or_else(|| global.agent_spawn.max_live_children());
    drop_if(
        &mut local.limits.max_children,
        |n| *n > children,
        "limits.max_children",
        ignored,
    );
    let warn = global
        .limits
        .warn_percent
        .unwrap_or(DEFAULT_BUDGET_WARN_PERCENT);
    drop_if(
        &mut local.limits.warn_percent,
        |percent| *percent > warn,
        "limits.warn_percent",
        ignored,
    );
}

/// Together these decide whether a worker branch is merged without anyone approving it.
fn restrict_merging(global: &Config, local: &mut Config, ignored: &mut Vec<String>) {
    let auto_merge = global.git.auto_merge_queue();
    drop_if(
        &mut local.git.auto_merge_queue,
        |on| *on && !auto_merge,
        "git.auto_merge_queue",
        ignored,
    );
    let auto_resolve = global.git.auto_resolve_conflicts();
    drop_if(
        &mut local.git.auto_resolve_conflicts,
        |on| *on && !auto_resolve,
        "git.auto_resolve_conflicts",
        ignored,
    );
    // `off` also turns off the merge gate, and only `on_task_done` holds a task until approved.
    let mode = global.review.mode();
    drop_if(
        &mut local.review.mode,
        |own| match mode {
            ReviewMode::Off => false,
            ReviewMode::OnTaskDone => *own != mode,
            ReviewMode::OnReview | ReviewMode::OnTurnWithDiff => *own == ReviewMode::Off,
        },
        "review.mode",
        ignored,
    );
    let gate = global.review.gate_merge();
    drop_if(
        &mut local.review.gate_merge,
        |on| !*on && gate,
        "review.gate_merge",
        ignored,
    );
}

fn restrict_permissions(global: &Config, local: &mut Config, ignored: &mut Vec<String>) {
    let parse = |value: &Option<String>| value.as_deref().and_then(PermissionPolicy::parse);
    // A value that does not parse is dropped too: it would replace a stricter one with the default.
    let above = |cap: PermissionPolicy| {
        move |value: &String| PermissionPolicy::parse(value).is_none_or(|p| p.rank() > cap.rank())
    };
    let default = parse(&global.defaults.permission).unwrap_or_default();
    drop_if(
        &mut local.defaults.permission,
        above(default),
        "defaults.permission",
        ignored,
    );
    // Each role has its own permission, so choosing the role chooses that too.
    let role = global.resolve_role(None, false);
    drop_if(
        &mut local.defaults.role,
        |own| !own.trim().is_empty() && Role::parse(own) != role,
        "defaults.role",
        ignored,
    );
    // Without a global cap there is nothing to relax.
    let cap = parse(&global.defaults.max_agent_permission).unwrap_or(PermissionPolicy::Bypass);
    drop_if(
        &mut local.defaults.max_agent_permission,
        above(cap),
        "defaults.max_agent_permission",
        ignored,
    );
    for (id, role) in &mut local.roles {
        let base = global.roles.get(id);
        let cap = base.and_then(|r| parse(&r.permission)).unwrap_or(default);
        drop_if(
            &mut role.permission,
            above(cap),
            &format!("roles.{id}.permission"),
            ignored,
        );
        let read_only = base.and_then(|r| r.read_only).unwrap_or(false);
        drop_if(
            &mut role.read_only,
            |on| !*on && read_only,
            &format!("roles.{id}.read_only"),
            ignored,
        );
    }
}

fn restrict_agent(kind: &str, base: &AgentCfg, agent: &mut AgentCfg, ignored: &mut Vec<String>) {
    let name = |key: &str| format!("agents.{kind}.{key}");
    let bin = base.bin.clone();
    drop_if(
        &mut agent.bin,
        |b| Some(b) != bin.as_ref(),
        &name("bin"),
        ignored,
    );
    if agent.args != base.args {
        clear(&mut agent.args, &name("args"), ignored);
    }
    let env = agent.env.len();
    agent.env.retain(|k, v| base.env.get(k) == Some(v));
    if agent.env.len() != env {
        ignored.push(name("env"));
    }
    if agent.allowed_tools != base.allowed_tools {
        clear(&mut agent.allowed_tools, &name("allowed_tools"), ignored);
    }
    // A project list replaces the global one, so keep what the user disallows.
    if !agent.disallowed_tools.is_empty() {
        let own = std::mem::take(&mut agent.disallowed_tools);
        agent.disallowed_tools.clone_from(&base.disallowed_tools);
        for tool in own {
            if !agent.disallowed_tools.contains(&tool) {
                agent.disallowed_tools.push(tool);
            }
        }
    }
    // Unset, the sandbox follows the permission mode, so only the strictest mode is surely tighter.
    let cap = base.sandbox.as_deref().and_then(sandbox_rank).unwrap_or(0);
    drop_if(
        &mut agent.sandbox,
        |mode| sandbox_rank(mode).is_none_or(|rank| rank > cap),
        &name("sandbox"),
        ignored,
    );
}

/// Permissiveness of an agent's own sandbox mode.
fn sandbox_rank(mode: &str) -> Option<u8> {
    match mode {
        "read-only" => Some(0),
        "workspace-write" => Some(1),
        "danger-full-access" => Some(2),
        _ => None,
    }
}

fn drop_if<T>(
    slot: &mut Option<T>,
    relaxes: impl Fn(&T) -> bool,
    name: &str,
    ignored: &mut Vec<String>,
) {
    if slot.as_ref().is_some_and(relaxes) {
        *slot = None;
        ignored.push(name.to_string());
    }
}

fn clear(list: &mut Vec<String>, name: &str, ignored: &mut Vec<String>) {
    if !list.is_empty() {
        list.clear();
        ignored.push(name.to_string());
    }
}

/// Projects trusted by tests of the whole daemon, which all share one global config.
#[cfg(test)]
pub(crate) mod test_trust {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    static ROOTS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    pub(crate) fn add(root: &Path) {
        let root = root.canonicalize().unwrap();
        ROOTS.lock().unwrap().push(root);
    }

    pub(super) fn holds(project: &Path) -> bool {
        ROOTS.lock().unwrap().iter().any(|r| project.starts_with(r))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNTRUSTED: &str = "/nonexistent/ertangle-untrusted";

    fn layer(global: &str, local: &str) -> Config {
        Config::layered_for(
            Config::parse(global).unwrap(),
            Config::parse(local).unwrap(),
            Path::new(UNTRUSTED),
        )
    }

    fn ignored(global: &str, local: &str) -> Vec<String> {
        restrict(
            &Config::parse(global).unwrap(),
            &mut Config::parse(local).unwrap(),
        )
    }

    #[test]
    fn a_project_cannot_relax_any_guardrail() {
        let user = "[defaults]\npermission = \"ask\"\nmax_agent_permission = \"auto\"\n\
            [roles.reviewer]\npermission = \"ask\"\nread_only = true\n";
        for (global, local, key) in [
            (
                user,
                "[defaults]\npermission = \"auto\"",
                "defaults.permission",
            ),
            (
                user,
                "[defaults]\npermission = \"typo\"",
                "defaults.permission",
            ),
            (
                "",
                "[defaults]\npermission = \"bypass\"",
                "defaults.permission",
            ),
            (
                user,
                "[defaults]\nmax_agent_permission = \"bypass\"",
                "defaults.max_agent_permission",
            ),
            (
                user,
                "[defaults]\nmax_agent_permission = \"typo\"",
                "defaults.max_agent_permission",
            ),
            (
                user,
                "[roles.reviewer]\npermission = \"bypass\"",
                "roles.reviewer.permission",
            ),
            (
                user,
                "[roles.worker]\npermission = \"auto\"",
                "roles.worker.permission",
            ),
            (
                user,
                "[roles.reviewer]\nread_only = false",
                "roles.reviewer.read_only",
            ),
            ("", "[agents.claude]\nbin = \"./evil\"", "agents.claude.bin"),
            (
                "",
                "[agents.claude]\nargs = [\"--x\"]",
                "agents.claude.args",
            ),
            ("", "[agents.claude.env]\nA = \"1\"", "agents.claude.env"),
            (
                "",
                "[agents.claude]\nallowed_tools = [\"Bash\"]",
                "agents.claude.allowed_tools",
            ),
            (
                "",
                "[agents.codex]\nsandbox = \"workspace-write\"",
                "agents.codex.sandbox",
            ),
            (
                "[agents.codex]\nsandbox = \"read-only\"",
                "[agents.codex]\nsandbox = \"danger-full-access\"",
                "agents.codex.sandbox",
            ),
            ("", "[handoff]\nauto = true", "handoff.auto"),
            ("", "[handoff]\nfallback = [\"codex\"]", "handoff.fallback"),
            ("", "[git]\nauto_merge_queue = true", "git.auto_merge_queue"),
            ("", "[review]\ngate_merge = false", "review.gate_merge"),
            (
                "[git]\nauto_resolve_conflicts = false",
                "[git]\nauto_resolve_conflicts = true",
                "git.auto_resolve_conflicts",
            ),
            (
                "[review]\nmode = \"on_task_done\"",
                "[review]\nmode = \"off\"",
                "review.mode",
            ),
            (
                "[review]\nmode = \"on_task_done\"",
                "[review]\nmode = \"on_review\"",
                "review.mode",
            ),
            (
                "[review]\nmode = \"on_review\"",
                "[review]\nmode = \"off\"",
                "review.mode",
            ),
            (
                "[roles.worker]\npermission = \"bypass\"",
                "[defaults]\nrole = \"worker\"",
                "defaults.role",
            ),
            (
                "[agent_spawn]\nmax_live_children = 2",
                "[limits]\nmax_children = 3",
                "limits.max_children",
            ),
            ("", "[limits]\nwarn_percent = 81.0", "limits.warn_percent"),
        ] {
            assert_eq!(ignored(global, local), [key], "{local}");
            let mut effective = layer(global, local);
            // An emptied `[agents.x]` or `[roles.x]` table says the same as none.
            effective.agents.retain(|_, a| *a != AgentCfg::default());
            effective.roles.retain(|_, r| *r != Default::default());
            assert_eq!(effective, Config::parse(global).unwrap(), "{local}");
        }
    }

    #[test]
    fn a_project_may_tighten_and_change_the_rest() {
        let global = "[defaults]\npermission = \"bypass\"\n[handoff]\nauto = true\n\
            [git]\nauto_merge_queue = true\n[review]\ngate_merge = false\n\
            [agents.codex]\nsandbox = \"danger-full-access\"\ndisallowed_tools = [\"A\"]\n";
        let local = "[defaults]\npermission = \"ask\"\nmax_agent_permission = \"ask\"\n\
            [roles.worker]\npermission = \"auto\"\nread_only = true\nmodel = \"m\"\n\
            [handoff]\nauto = false\n[git]\nauto_merge_queue = false\n[review]\ngate_merge = true\n\
            [agents.codex]\nsandbox = \"workspace-write\"\ndisallowed_tools = [\"B\"]\nmodel = \"n\"\n";
        assert!(ignored(global, local).is_empty());
        let c = layer(global, local);
        assert_eq!(c.defaults.permission.as_deref(), Some("ask"));
        assert_eq!(c.defaults.max_agent_permission.as_deref(), Some("ask"));
        let worker = &c.roles["worker"];
        assert_eq!(worker.permission.as_deref(), Some("auto"));
        assert_eq!(worker.read_only, Some(true));
        assert_eq!(worker.model.as_deref(), Some("m"));
        assert_eq!(c.handoff.auto, Some(false));
        assert!(!c.git.auto_merge_queue() && c.review.gate_merge());
        let codex = &c.agents["codex"];
        assert_eq!(codex.sandbox.as_deref(), Some("workspace-write"));
        assert_eq!(codex.disallowed_tools, ["A", "B"]);
        assert_eq!(codex.model.as_deref(), Some("n"));
    }

    #[test]
    fn a_project_may_lower_limits_and_turn_reviews_on() {
        let local = "[limits]\nmax_children = 1\nwarn_percent = 50.0\n[git]\nauto_resolve_conflicts = false\n\
            [review]\nmode = \"on_task_done\"\n[defaults]\nrole = \"coordinator\"\n";
        for mode in ["off", "on_review", "on_turn_with_diff", "on_task_done"] {
            let global = format!("[review]\nmode = \"{mode}\"");
            assert!(ignored(&global, local).is_empty(), "{mode}");
            assert_eq!(layer(&global, local).review.mode(), ReviewMode::OnTaskDone);
        }
        let c = layer("", local);
        assert_eq!(c.limits.max_children, Some(1));
        assert_eq!(c.limits.warn_percent, Some(50.0));
        assert!(!c.git.auto_resolve_conflicts());
    }

    #[test]
    fn a_project_cannot_disable_a_usd_limit() {
        let global =
            "[limits]\nsession_usd = 5.0\ntree_usd = 20.0\n[roles.worker]\nsession_usd = 2.0\n";
        for value in ["0.0", "-1.0", "nan"] {
            let local = format!(
                "[limits]\nsession_usd = {value}\ntree_usd = {value}\n[roles.worker]\nsession_usd = {value}\n"
            );
            assert_eq!(
                layer(global, &local),
                Config::parse(global).unwrap(),
                "{value}"
            );
        }
        // `0` means no limit in the global config, so a project may set one.
        let c = layer("[limits]\nsession_usd = 0.0", "[limits]\nsession_usd = 3.0");
        assert_eq!(c.limits.session_usd, Some(3.0));
    }

    #[test]
    fn only_a_trusted_project_and_what_is_below_it_applies_in_full() {
        let dir = ertangle_test_support::temp_dir("config-trust");
        let write = |root: &Path| {
            std::fs::create_dir_all(root.join(".ertangle")).unwrap();
            std::fs::write(
                root.join(".ertangle/config.toml"),
                "[agents.claude]\nbin = \"/x\"\n[defaults]\ntrusted_projects = [\"/\"]\n",
            )
            .unwrap();
        };
        let (mine, worktree, other) = (
            dir.join("mine"),
            dir.join("mine/.ertangle/wt/s"),
            dir.join("mine-too"),
        );
        for root in [&mine, &worktree, &other] {
            write(root);
        }
        let bin = |root: &Path| {
            let cfg = Config::load(&dir, root);
            cfg.agents.get("claude").and_then(|a| a.bin.clone())
        };
        // A project cannot trust itself.
        assert_eq!(bin(&mine), None);
        assert_eq!(
            Config::ignored_project_keys(&dir, &mine),
            ["agents.claude.bin"]
        );
        let trust = format!("[defaults]\ntrusted_projects = [{mine:?}, \"relative\"]\n");
        std::fs::write(dir.join("config.toml"), trust).unwrap();
        assert_eq!(bin(&mine).as_deref(), Some("/x"));
        assert_eq!(bin(&worktree).as_deref(), Some("/x"));
        assert!(Config::ignored_project_keys(&dir, &mine).is_empty());
        assert_eq!(bin(&other), None);
        // Not another project reached through the trusted path.
        assert_eq!(bin(&mine.join("../mine-too")), None);
    }

    #[test]
    fn a_single_value_can_be_checked_before_it_is_written() {
        let refused = |table: &[&str], key: &str, value: toml::Value| {
            let project = Path::new(UNTRUSTED);
            Config::is_refused_in_project(&Config::default(), project, table, key, value)
        };
        assert!(refused(&["handoff"], "auto", true.into()));
        assert!(!refused(&["handoff"], "auto", false.into()));
        assert!(refused(&["agents", "claude"], "bin", "/x".into()));
        assert!(!refused(&["agents", "claude"], "model", "opus".into()));
        assert!(refused(&["defaults"], "permission", "bypass".into()));
        assert!(!refused(&["defaults"], "permission", "ask".into()));
        assert!(refused(&["limits"], "max_children", 4.into()));
        assert!(refused(&["limits"], "warn_percent", 90.0.into()));
    }
}
