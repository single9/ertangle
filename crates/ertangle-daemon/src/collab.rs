//! Collaboration instructions: tells each agent who it is, whom to report to, and how to use `ertangle_*` tools.
//!
//! Two injection channels (see "Collaboration Instructions" in `docs/DESIGN.md`):
//! 1. Passed to the adapter via `SessionSpec::system_append` when spawning the agent (`handlers/session.rs`).
//! 2. `ertangle mcp` returns them in `instructions` of the MCP `initialize` response (`mcp.rs`), unless the
//!    adapter already delivers them (`--no-instructions`). OpenCode, PTY sessions and a manual `ertangle mcp` rely on this.
//!
//! Not written as `AGENTS.md` in the worktree: pre-merge auto-commit would commit it onto the user's branch
//! and interfere with the repo's own `AGENTS.md`.

use std::path::Path;

use ertangle_core::{Role, Session, State};

use crate::config::{Config, DelegationMode};

/// Max bytes read from `.ertangle/instructions.md` to avoid stuffing the entire doc into every agent's context.
const MAX_REPO_INSTRUCTIONS: usize = 8 * 1024;

const HEADER: &str = "[ertangle collaboration instructions]";

/// Verdict protocol for Reviewer sessions.
const REVIEWER_RULES: &str = "- Review: Call ertangle_diff(session=..., stat_only=true) first, then inspect only relevant `paths`. Conclude each review with exactly one ertangle_review_submit(verdict=approve|request_changes|comment, summary=..., task_id or session as given in the request), then end your turn immediately.\n";

const BUS_SCOPE_RULE: &str = "- Bus Scope & Channels: `*`, `#topic`, and labels are scoped to your current project; `#topic` delivers only to sessions that opted in via `channels` on spawn or `ertangle_subscribe`. For cross-project messages, use `project:target` (e.g. `project:coordinator`, `project:#topic`, `project:*`).\n";

/// CLI fallback for PTY / non-MCP agents (T139): `ERTANGLE_SESSION` and `ERTANGLE_SOCKET` are always set.
const CLI_FALLBACK_RULE: &str = "- CLI fallback: if ertangle_* tools are unavailable or fail, run `ertangle sessions|send|task-update|status` (env already set).\n";

/// Antigravity 1.5.27+ may not emit ACP `elicitation/create` for native `ask_question`, leaving turns stalled;
/// steer Antigravity sessions to use the MCP `ertangle_question` tool instead.
const ANTIGRAVITY_QUESTION_RULE: &str = "- Interactive Questions: When asking the user structured or multiple-choice questions (e.g. /grill-me), use the MCP tool ertangle_question instead of the native ask_question tool (some agy versions do not bridge ask_question over ACP).\n";

/// General guidelines shared by all sessions (returned alone when the session is not found).
fn general_rules(out: &mut String) {
    out.push_str(
        "- Progress: While working, keep a one-line progress update via ertangle_status.\n\
         - Tasks: When assigned a task, change its status to doing via ertangle_task_update, and to done upon completion.\n\
         - Questions: Use ertangle_ask when blocked waiting for peer answers; use ertangle_peers to query active sessions (scoped to your project by default).\n",
    );
    out.push_str(BUS_SCOPE_RULE);
    out.push_str(CLI_FALLBACK_RULE);
    out.push_str(
        "- Communication Protocol: All inter-agent messages MUST use concise English format (`TASK_DONE <id> <summary>`, `TASK_BLOCKED <id> <reason>`, `QUERY: <question>`, `ANSWER: <reply>`, `ACK`) to minimize token usage.\n\
         - Zero Pleasantries Policy: Strictly forbid pleasantries, courtesy ping-pong, and polite sign-offs (e.g. \"Thank you\", \"Goodbye\", \"辛苦了\", \"合作愉快\"). Once `TASK_DONE` is sent, terminate your turn immediately without further replies. When reading `ACK`/`ANSWER`/`TASK_DONE`, do not reply and do not repeat this policy to the user—only summarize what was read.\n",
    );
}

/// Tool-use hints appended when `[collab] token_hints = true`: every extra turn re-reads the whole context,
/// so the key is fewer turns and smaller outputs (see `docs/tickets/T47-agent-token-savings.md`).
const TOKEN_HINTS: &str = "Token economy (tool use): every extra turn re-reads the whole context, so fewer turns and smaller outputs save the most.\n\
- Issue independent tool calls together in one turn instead of one per turn.\n\
- Combine read-only probes (git status, git log, ls, head) into a single shell command.\n\
- Limit output: use line ranges, `| head -n 50`, `git diff --stat`, `git log -n 20`, `ertangle check` (low-token build/test verifier), and `ertangle outline <path>` (symbol line ranges); do not dump whole large files or logs.\n\
- Do not re-read a file you already read unless it has changed.\n\
- Prefer a one-line tool (rg, jq) over writing a throwaway script.";

fn push_extra(out: &mut String, extra: &str) {
    let extra = extra.trim();
    if !extra.is_empty() {
        out.push('\n');
        out.push_str(extra);
        out.push('\n');
    }
}

/// Builds collaboration instructions for a session. `parent` is the spawning session (`None` if human-created);
/// `extra` is appended verbatim at the end.
pub fn collab_instructions(me: &Session, parent: Option<&Session>, extra: &str) -> String {
    collab_instructions_with(me, parent, extra, DelegationMode::Balanced)
}

/// Like [`collab_instructions`], with explicit coordinator [`DelegationMode`].
pub fn collab_instructions_with(
    me: &Session,
    parent: Option<&Session>,
    extra: &str,
    delegation: DelegationMode,
) -> String {
    collab_instructions_inner(me, parent, extra, delegation, false)
}

fn collab_instructions_inner(
    me: &Session,
    parent: Option<&Session>,
    extra: &str,
    delegation: DelegationMode,
    compact: bool,
) -> String {
    let mut out = format!("{HEADER}\n");
    let spawned_by = match (parent, me.parent.as_deref()) {
        (Some(p), _) => format!("session \"{}\" ({})", p.label, p.id),
        (None, Some(pid)) => format!("session {pid}"),
        (None, None) => "the user".to_string(),
    };
    out.push_str(&format!(
        "You are agent session \"{}\" (id {}, role {}), spawned by {spawned_by}.\n",
        me.label,
        me.id,
        me.role.id()
    ));
    match parent.map(|p| p.id.as_str()).or(me.parent.as_deref()) {
        Some(pid) => out.push_str(&format!(
            "- Reporting: When finished or blocked, pass `report` to ertangle_task_update (status=\"done\" or \"blocked\") and do not also send `TASK_DONE` / `TASK_BLOCKED` yourself; only without a task id, use ertangle_send (to=\"{pid}\") with concise English protocol (`TASK_DONE <task_id> <summary>` or `TASK_BLOCKED <task_id> <reason>`). Then stop your turn immediately; do not stop silently without reporting.\n"
        )),
        None => out.push_str(
            "- Reporting: You were directly spawned by the user; answer directly in your response.\n",
        ),
    }
    if compact {
        out.push_str(BUS_SCOPE_RULE);
    } else {
        general_rules(&mut out);
    }
    if me.kind.id() == "antigravity" {
        out.push_str(ANTIGRAVITY_QUESTION_RULE);
    }
    if let Some(branch) = &me.branch {
        out.push_str(&format!(
            "- Worktree: You are working in an isolated git worktree (branch {branch}). Keep your commits on this branch; do not merge into the main branch unless explicitly requested. Never use `git stash`: the stash stack is shared with every other worktree, so a pop can apply another session's changes; set work aside with a WIP commit instead.\n"
        ));
    }
    let has_parent = parent.is_some() || me.parent.is_some();
    if me.role == Role::Coordinator {
        let delegation_line = match delegation {
            DelegationMode::Proactive => {
                "- Delegation (proactive): Your role is orchestration—decompose tasks, locate exact files/line ranges, dispatch implementation to workers via ertangle_spawn (using cheaper default models), review diffs via ertangle_diff, and merge via ertangle_merge. Delegate multi-file changes, build/test iteration loops, and parallelizable subtasks to workers instead of implementing them inline; only answer questions or 1-2 line fixes inline."
            }
            DelegationMode::Balanced => {
                "- Delegation (balanced): Do trivial queries or 1-2 step single-file edits inline. For multi-file implementation, iterative build/test loops, or parallelizable subtasks, proactively delegate via ertangle_spawn to cheaper default workers instead of running long inline loops on the coordinator model."
            }
            DelegationMode::Manual => {
                "- Delegation (manual): Spawn the fewest workers; do small tasks inline unless the user explicitly asks to delegate or parallelism is clearly needed."
            }
        };
        if compact {
            out.push_str(delegation_line);
            out.push('\n');
        } else {
            out.push_str(&format!(
                "- Coordination: Spawn workers using ertangle_spawn and schedule dependencies with ertangle_task_create (via depends_on). After spawning workers, end your turn (Idle) so ertangle daemon automatically wakes you when they report TASK_DONE / TASK_BLOCKED / QUERY (0 token cost while waiting); reserve ertangle_wait / ertangle_ask strictly for brief synchronous handshakes (< 2 min) and never loop on ertangle_wait.\n\
                 - Budget & Models: Sessions spawned via ertangle_spawn get independent workspaces by default. Do not self-select expensive models or effort; use defaults unless needed. Ask the user before using high-tier models. If usage exceeds configured limits, the system will prompt for confirmation.\n\
                 {delegation_line} Give self-contained prompts with exact files/line ranges so workers do not re-explore. Prefer cheaper default models for mechanical work. Check quota via ertangle_whoami before spawning; when `QUOTA_WARN <agent>` arrives, stop spawning `<agent>` workers (other agents with available quota can still be used) and have active `<agent>` sessions commit and report. Reuse an idle worker via ertangle_task_create only for follow-up work on the same topic (e.g. fixing review findings or continuing the same ticket); send unrelated tasks to a new worker.\n",
            ));
        }
        out.push_str("- Review Suggestions: On `REVIEW_SUGGESTED`, ask the user whether to review that branch and do not merge it until they answer; if they want it, review the branch (with a code-review skill if available).\n");
    } else {
        let report_target = if has_parent {
            "via ertangle_send"
        } else {
            "directly in your response"
        };
        out.push_str(&format!(
            "- Scope: Focus strictly on your assigned task. Do not call ertangle_spawn to create new sessions unless explicitly instructed by the user or coordinator. If blocked or if a task requires decomposition, report back {report_target}.\n"
        ));
    }
    if me.role == Role::Reviewer {
        out.push_str(REVIEWER_RULES);
    }
    push_extra(&mut out, extra);
    out
}

/// General guidelines when no session is found (e.g. user manually running `ertangle mcp`).
pub fn general_instructions(extra: &str) -> String {
    general_instructions_inner(extra, false)
}

fn general_instructions_inner(extra: &str, compact: bool) -> String {
    let mut out = format!("{HEADER}\n");
    if compact {
        out.push_str(BUS_SCOPE_RULE);
    } else {
        general_rules(&mut out);
    }
    push_extra(&mut out, extra);
    out
}

fn truncate_text(mut t: String, name: &str) -> String {
    if t.len() > MAX_REPO_INSTRUCTIONS {
        let mut cut = MAX_REPO_INSTRUCTIONS;
        while !t.is_char_boundary(cut) {
            cut -= 1;
        }
        t.truncate(cut);
        t.push_str(&format!("\n… ({name} truncated because it was too long)"));
    }
    t.trim().to_string()
}

/// Extra text provided by config and repo: `[collab] extra`, `[roles.<role>] instructions`,
/// followed by `<project>/.ertangle/instructions.md`.
fn extra_text(cfg: &Config, role: Option<&Role>, project: &Path, global_dir: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    // Global ADE system prompt: file specified by global config (only trusted from global config; repo config cannot point to arbitrary files).
    if let Some(f) = cfg.collab.prompt_file.as_deref() {
        let path = std::path::PathBuf::from(f);
        let path = if path.is_absolute() {
            path
        } else {
            global_dir.join(path)
        };
        match std::fs::read_to_string(&path) {
            Ok(t) => parts.push(truncate_text(t, "collab.prompt_file")),
            Err(e) => tracing::warn!("讀不到 collab.prompt_file {path:?}：{e}"),
        }
    }
    if let Some(e) = cfg.collab.extra.as_deref() {
        parts.push(e.trim().to_string());
    }
    if let Some(r) = role
        .and_then(|r| cfg.roles.get(r.id()))
        .and_then(|r| r.instructions.as_deref())
    {
        parts.push(r.trim().to_string());
    }
    if let Ok(md) = std::fs::read_to_string(project.join(".ertangle").join("instructions.md")) {
        parts.push(truncate_text(md, ".ertangle/instructions.md"));
    }
    parts.retain(|p| !p.is_empty());
    parts.join("\n\n")
}

/// Builds collaboration instructions for `session` (id or label) per config; returns `None` when `[collab] instructions = false`.
///
/// Config and `.ertangle/instructions.md` are loaded from the session's project (main repo for worktrees,
/// since `.ertangle/` is untracked and absent in worktrees). If the session is not found, `fallback_cwd` is used as the project
/// and only general guidelines are returned.
pub fn for_session(
    state: &State,
    session: &str,
    global_dir: &Path,
    fallback_cwd: &Path,
) -> Option<String> {
    let me = state
        .resolve_session_id(session)
        .and_then(|id| state.sessions.get(&id));
    let project = me.map_or(fallback_cwd, |s| Path::new(s.project_root()));
    let cfg = Config::load(global_dir, project);
    if cfg.collab.instructions == Some(false) {
        return None;
    }
    let mut extra = extra_text(&cfg, me.map(|s| &s.role), project, global_dir);
    if cfg.collab.token_hints == Some(true) {
        if !extra.is_empty() {
            extra.push_str("\n\n");
        }
        extra.push_str(TOKEN_HINTS);
    }
    let inject_skill = cfg.collab.inject_skill == Some(true);
    if inject_skill {
        if !extra.is_empty() {
            extra.push_str("\n\n");
        }
        match me {
            Some(s) => extra.push_str(&crate::skill::skill_body_for(&s.role, s.parent.is_some())),
            None => extra.push_str(crate::skill::skill_body()),
        }
    }
    Some(match me {
        Some(s) => {
            let parent = s.parent.as_ref().and_then(|p| state.sessions.get(p));
            collab_instructions_inner(s, parent, &extra, cfg.delegation_mode(), inject_skill)
        }
        None => general_instructions_inner(&extra, inject_skill),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ertangle_core::{AgentKind, SessionStatus};

    fn sess(id: &str, label: &str, role: Role) -> Session {
        Session {
            title: None,
            remote_parent: None,
            last_turn_ms: None,
            quota_wait: None,
            quota_streak: None,
            prompt_suggestion: None,
            branch_merged: false,
            id: id.into(),
            kind: AgentKind::ClaudeCode,
            label: label.into(),
            cwd: "/tmp".into(),
            branch: None,
            role,
            status: SessionStatus::Idle,
            model: None,
            cost: Default::default(),
            parent: None,
            created_ms: 0,
            transport: String::new(),
            status_note: None,
            repo_root: None,
            permission: Default::default(),
            context: None,
            native_id: None,
            budget_usd: None,
            over_budget: false,
            limit_hit: None,
            token_limit: None,
            token_limit_manual: false,
            handed_off_to: None,
            scratch: false,
            effort: None,
            slash_commands: Vec::new(),
            command_info: Vec::new(),
            active_tools: Vec::new(),
            bg_procs: Vec::new(),
            tool_calls: 0,
            ended_ms: None,
            channels: Default::default(),
        }
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let d = ertangle_test_support::temp_dir(tag);
        std::fs::create_dir_all(d.join(".ertangle")).unwrap();
        d
    }

    #[test]
    fn general_rules_include_concise_cli_fallback() {
        let mut out = String::new();
        general_rules(&mut out);
        assert!(out.contains(CLI_FALLBACK_RULE));
        for sub in ["sessions", "send", "task-update", "status"] {
            assert!(CLI_FALLBACK_RULE.contains(sub), "missing `{sub}`");
        }
        // Roughly 25 tokens: keep the line short so every session pays little for it.
        assert!(CLI_FALLBACK_RULE.split_whitespace().count() <= 25);
        assert!(CLI_FALLBACK_RULE.len() <= 160);
    }

    #[test]
    fn human_spawned_worker_without_worktree() {
        let me = sess("ses_w", "worker/a", Role::Worker);
        let t = collab_instructions(&me, None, "");
        assert!(t.contains("worker/a") && t.contains("ses_w") && t.contains("role worker"));
        assert!(t.contains("spawned by the user"));
        assert!(t.contains("answer directly in your response"));
        assert!(t.contains("ertangle_status") && t.contains("ertangle_task_update"));
        assert!(t.contains("ertangle_ask"));
        assert!(t.contains("Communication Protocol") && t.contains("TASK_DONE"));
        assert!(
            t.contains("Zero Pleasantries Policy") && t.contains("terminate your turn immediately")
        );
        assert!(t.contains("Do not call ertangle_spawn"));
        // Unrelated sections are omitted.
        assert!(!t.contains("ertangle_send"), "{t}");
        assert!(!t.contains("Worktree"), "{t}");
        assert!(
            !t.contains("ertangle_task_create") && !t.contains("ertangle_wait"),
            "{t}"
        );
        assert!(t.lines().count() <= 30);
    }

    #[test]
    fn agent_spawned_worker_in_worktree_reports_to_parent() {
        let parent = sess("ses_p", "coord", Role::Coordinator);
        let mut me = sess("ses_w", "worker/a", Role::Worker);
        me.parent = Some("ses_p".into());
        me.branch = Some("ertangle/ses_w".into());
        let t = collab_instructions(&me, Some(&parent), "");
        assert!(t.contains("spawned by session \"coord\" (ses_p)"), "{t}");
        assert!(t.contains("ertangle_send (to=\"ses_p\")"), "{t}");
        assert!(t.contains("TASK_DONE") && t.contains("TASK_BLOCKED"), "{t}");
        assert!(t.contains("Zero Pleasantries Policy"), "{t}");
        assert!(t.contains("branch ertangle/ses_w") && t.contains("do not merge"));
        assert!(!t.contains("answer directly in your response"), "{t}");
        assert!(!t.contains("ertangle_task_create"), "{t}");
        assert!(t.contains("Do not call ertangle_spawn"), "{t}");
    }

    #[test]
    fn parent_gone_still_names_its_id() {
        let mut me = sess("ses_w", "worker/a", Role::Worker);
        me.parent = Some("ses_gone".into());
        let t = collab_instructions(&me, None, "");
        assert!(t.contains("ertangle_send (to=\"ses_gone\")"), "{t}");
        assert!(!t.contains("answer directly in your response"));
    }

    #[test]
    fn coordinator_gets_orchestration_section() {
        let me = sess("ses_c", "coord", Role::Coordinator);
        let t = collab_instructions(&me, None, "");
        assert!(t.contains("ertangle_task_create") && t.contains("depends_on"));
        assert!(
            t.contains("ertangle daemon")
                && t.contains("Idle")
                && t.contains("0 token cost")
                && t.contains("never loop on ertangle_wait")
        );
        assert!(t.contains("ertangle_spawn"));
        assert!(!t.contains("Do not call ertangle_spawn"), "{t}");
        assert!(!t.contains("Worktree"), "{t}");
        // Coordinator also in a worktree and spawned by an agent: all sections present, still under 30 lines.
        let top = sess("ses_top", "top", Role::Coordinator);
        let mut sub = sess("ses_c", "coord", Role::Coordinator);
        sub.parent = Some("ses_top".into());
        sub.branch = Some("ertangle/ses_c".into());
        let t = collab_instructions(&sub, Some(&top), "");
        assert!(
            t.contains("do not merge")
                && t.contains("ertangle_send")
                && t.contains("never loop on ertangle_wait")
        );
        assert!(t.lines().count() <= 30);
    }

    #[test]
    fn reviewer_gets_verdict_instructions() {
        let r = collab_instructions(&sess("ses_r", "r", Role::Reviewer), None, "");
        assert!(r.contains("ertangle_review_submit"), "{r}");
        let w = collab_instructions(&sess("ses_w", "w", Role::Worker), None, "");
        assert!(!w.contains("ertangle_review_submit"), "{w}");
    }

    #[test]
    fn extra_is_appended_last() {
        let me = sess("ses_w", "worker/a", Role::Worker);
        let t = collab_instructions(&me, None, "一律用繁體中文回報。");
        assert!(t.trim_end().ends_with("一律用繁體中文回報。"));
        assert!(general_instructions("x-extra")
            .trim_end()
            .ends_with("x-extra"));
    }

    #[test]
    fn for_session_layers_config_role_and_repo_file_in_order() {
        let global = temp_dir("collab-g");
        let repo = temp_dir("collab-r");
        std::fs::write(
            repo.join(".ertangle/config.toml"),
            "[collab]\nextra = \"EXTRA-CFG\"\n[roles.reviewer]\ninstructions = \"ROLE-REVIEWER\"\n",
        )
        .unwrap();
        std::fs::write(repo.join(".ertangle/instructions.md"), "REPO-FILE 最後\n").unwrap();
        let mut st = State::new();
        // Worktree session: cwd is in worktree, config and instructions.md come from main repo.
        let mut rv = sess("ses_r", "reviewer/x", Role::Reviewer);
        rv.cwd = repo
            .join(".ertangle/wt/ses_r")
            .to_string_lossy()
            .to_string();
        rv.repo_root = Some(repo.to_string_lossy().to_string());
        let mut wk = sess("ses_w", "worker/x", Role::Worker);
        wk.cwd = repo.to_string_lossy().to_string();
        st.sessions.insert(rv.id.clone(), rv);
        st.sessions.insert(wk.id.clone(), wk);

        let t = for_session(&st, "reviewer/x", &global, &global).unwrap();
        let (a, b, c) = (
            t.find("EXTRA-CFG").unwrap(),
            t.find("ROLE-REVIEWER").unwrap(),
            t.find("REPO-FILE").unwrap(),
        );
        assert!(t.find("ertangle_status").unwrap() < a && a < b && b < c);
        assert!(t.trim_end().ends_with("REPO-FILE 最後"), "{t}");

        // Other roles do not receive reviewer instructions.
        let t = for_session(&st, "ses_w", &global, &global).unwrap();
        assert!(!t.contains("ROLE-REVIEWER") && t.contains("EXTRA-CFG"));
        assert!(t.trim_end().ends_with("REPO-FILE 最後"));
    }

    #[test]
    fn for_session_unknown_session_gets_general_rules_only() {
        let global = temp_dir("collab-g");
        let cwd = temp_dir("collab-c");
        let t = for_session(&State::new(), "human", &global, &cwd).unwrap();
        assert!(t.contains("ertangle_status") && t.contains("ertangle_ask"));
        assert!(!t.contains("You are agent session"), "{t}");
        assert!(!t.contains("Reporting:"), "{t}");
    }

    #[test]
    fn for_session_disabled_by_config() {
        let global = temp_dir("collab-g");
        std::fs::write(
            global.join("config.toml"),
            "[collab]\ninstructions = false\n",
        )
        .unwrap();
        let cwd = temp_dir("collab-c");
        let mut st = State::new();
        let mut me = sess("ses_w", "worker/x", Role::Worker);
        me.cwd = cwd.to_string_lossy().to_string();
        st.sessions.insert(me.id.clone(), me);
        assert_eq!(for_session(&st, "ses_w", &global, &cwd), None);
        assert_eq!(for_session(&st, "nobody", &global, &cwd), None);
        // Repo config can re-enable it.
        std::fs::write(
            cwd.join(".ertangle/config.toml"),
            "[collab]\ninstructions = true\n",
        )
        .unwrap();
        assert!(for_session(&st, "ses_w", &global, &cwd).is_some());
    }

    #[test]
    fn oversized_repo_file_is_truncated() {
        let global = temp_dir("collab-g");
        let cwd = temp_dir("collab-c");
        std::fs::write(cwd.join(".ertangle/instructions.md"), "字".repeat(10_000)).unwrap();
        let t = for_session(&State::new(), "x", &global, &cwd).unwrap();
        assert!(t.len() < MAX_REPO_INSTRUCTIONS + 2048);
        assert!(t.contains("truncated"));
    }

    #[test]
    fn global_prompt_file_is_included_before_extra() {
        let dir = temp_dir("pf");
        std::fs::write(dir.join("ade.md"), "全域規範：先寫測試").unwrap();
        std::fs::write(
            dir.join("config.toml"),
            "[collab]\nprompt_file = \"ade.md\"\nextra = \"附註\"\n",
        )
        .unwrap();
        let project = temp_dir("proj");
        let t = for_session(&State::default(), "nope", &dir, &project).unwrap();
        let (a, b) = (t.find("全域規範").unwrap(), t.find("附註").unwrap());
        assert!(a < b, "{t}");
    }

    #[test]
    fn coordinator_gets_token_economy_rules() {
        let me = sess("ses_c", "coordinator/x", Role::Coordinator);
        let t = collab_instructions(&me, None, "");
        assert!(
            t.contains("Delegation (balanced):") && t.contains("QUOTA_WARN"),
            "{t}"
        );
        let w = collab_instructions(&sess("ses_w", "w", Role::Worker), None, "");
        assert!(!w.contains("Delegation ("));
    }

    #[test]
    fn token_hints_are_added_only_when_enabled() {
        let global = temp_dir("collab-hints-g");
        let repo = temp_dir("collab-hints-r");
        let st = State::new();
        let off = for_session(&st, "nobody", &global, &repo).unwrap();
        assert!(!off.contains("Token economy (tool use)"));
        std::fs::write(global.join("config.toml"), "[collab]\ntoken_hints = true\n").unwrap();
        let on = for_session(&st, "nobody", &global, &repo).unwrap();
        assert!(on.contains("Token economy (tool use)"), "{on}");
        // Project config can override global config.
        std::fs::write(
            repo.join(".ertangle").join("config.toml"),
            "[collab]\ntoken_hints = false\n",
        )
        .unwrap();
        let local_off = for_session(&st, "nobody", &global, &repo).unwrap();
        assert!(
            !local_off.contains("Token economy (tool use)"),
            "{local_off}"
        );
    }

    #[test]
    fn inject_skill_appends_body_only_when_enabled() {
        let global = temp_dir("collab-skill-g");
        let repo = temp_dir("collab-skill-r");
        let st = State::new();
        let off = for_session(&st, "nobody", &global, &repo).unwrap();
        assert!(!off.contains("# ertangle ADE collaboration"));
        std::fs::write(
            global.join("config.toml"),
            "[collab]\ninject_skill = true\n",
        )
        .unwrap();
        let on = for_session(&st, "nobody", &global, &repo).unwrap();
        assert!(on.contains("# ertangle ADE collaboration"), "{on}");
    }

    #[test]
    fn delegation_mode_controls_coordinator_guidance() {
        let global = temp_dir("collab-del-g");
        let repo = temp_dir("collab-del-r");
        let mut st = State::new();
        let mut c = sess("ses_c", "coord", Role::Coordinator);
        c.cwd = repo.to_string_lossy().into();
        st.sessions.insert("ses_c".into(), c);

        let def = for_session(&st, "ses_c", &global, &repo).unwrap();
        assert!(def.contains("Delegation (balanced):"), "{def}");

        std::fs::write(
            global.join("config.toml"),
            "[collab]\ndelegation = \"proactive\"\n",
        )
        .unwrap();
        let pro = for_session(&st, "ses_c", &global, &repo).unwrap();
        assert!(pro.contains("Delegation (proactive):"), "{pro}");

        std::fs::create_dir_all(repo.join(".ertangle")).unwrap();
        std::fs::write(
            repo.join(".ertangle").join("config.toml"),
            "[collab]\ndelegation = \"manual\"\n",
        )
        .unwrap();
        let man = for_session(&st, "ses_c", &global, &repo).unwrap();
        assert!(man.contains("Delegation (manual):"), "{man}");
    }

    #[test]
    fn inject_skill_deduplicates_verbose_sections_and_shrinks_prompt() {
        let global = temp_dir("collab-dedup-g");
        let repo = temp_dir("collab-dedup-r");
        let mut st = State::new();
        let mut c = sess("ses_c", "coord", Role::Coordinator);
        c.cwd = repo.to_string_lossy().into();
        c.branch = Some("ertangle/ses_c".into());
        st.sessions.insert("ses_c".into(), c);

        let without_skill = for_session(&st, "ses_c", &global, &repo).unwrap();
        assert!(without_skill.contains("Zero Pleasantries Policy:"));
        assert!(without_skill.contains("- Coordination:"));

        std::fs::write(
            global.join("config.toml"),
            "[collab]\ninject_skill = true\n",
        )
        .unwrap();
        let with_skill = for_session(&st, "ses_c", &global, &repo).unwrap();
        assert!(with_skill.contains("coord") && with_skill.contains("ses_c"));
        assert!(with_skill.contains("branch ertangle/ses_c"));
        assert!(with_skill.contains("Bus Scope & Channels:"));
        assert!(with_skill.contains("Delegation (balanced):"));
        assert!(with_skill.contains("# ertangle ADE collaboration"));
        assert!(with_skill.contains("## Coordinator workflow"));
        assert!(!with_skill.contains("## Worker workflow"));
        assert!(!with_skill.contains("Zero Pleasantries Policy:"));
        assert!(!with_skill.contains("- Coordination:"));
        assert!(!with_skill.contains("- Budget & Models:"));
        assert!(
            with_skill.len() < without_skill.len() + crate::skill::skill_body().len() - 500,
            "expected deduped prompt to save >500 bytes (got {} vs {})",
            with_skill.len(),
            without_skill.len() + crate::skill::skill_body().len()
        );
    }
}
