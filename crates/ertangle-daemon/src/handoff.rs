//! Handoff: transfers a session's work (typically on quota exhaustion) to another agent.
//!
//! Inspired by Orca's "full handoff": the new agent starts with a briefing as its initial prompt, and the old one stops without waiting for results.
//! The difference is that when quota is exhausted, the old agent can no longer write its own briefing, so the daemon assembles it from event state and git.

use ertangle_core::{BusMessage, Role, Session, State, Target, Task};

/// Maximum number of recent transcript lines included in the briefing.
const TAIL_LINES: usize = 40;
/// Maximum bytes per individual tail line.
const MAX_TAIL_LINE_BYTES: usize = 300;
/// Maximum total bytes across all tail lines.
const MAX_TAIL_TOTAL_BYTES: usize = 6 * 1024;
/// Maximum bytes for the initial task prompt.
const MAX_PROMPT_BYTES: usize = 2 * 1024;
/// Maximum bytes for each follow-up prompt.
const MAX_FOLLOWUP_BYTES: usize = 300;
/// Maximum bytes for an assigned task's detail.
const MAX_TASK_DETAIL_BYTES: usize = 200;
/// Maximum bytes for a delegated (created open) task's detail.
const MAX_CREATED_TASK_DETAIL_BYTES: usize = 120;
/// Maximum total bytes across unread bus messages.
const MAX_UNREAD_TOTAL_BYTES: usize = 4 * 1024;
/// Hard byte cap for the entire assembled handoff briefing.
pub(crate) const MAX_BRIEF_BYTES: usize = 16 * 1024;
/// Maximum byte size for the attached `handoff.diff`.
pub(crate) const MAX_HANDOFF_DIFF_BYTES: usize = 12 * 1024;

/// Truncates `s` to at most `max_bytes` on a UTF-8 char boundary, appending `…` when truncated.
pub(crate) fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    const ELLIPSIS: &str = "…";
    if max_bytes <= ELLIPSIS.len() {
        let mut end = max_bytes;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        return s.get(..end).unwrap_or("").to_string();
    }
    let mut end = max_bytes - ELLIPSIS.len();
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + ELLIPSIS.len());
    out.push_str(s.get(..end).unwrap_or(""));
    out.push_str(ELLIPSIS);
    out
}

/// Caps `handoff.diff` at [`MAX_HANDOFF_DIFF_BYTES`] on a UTF-8 char boundary with a hint when truncated.
pub(crate) fn cap_handoff_diff(diff: String) -> String {
    if diff.len() <= MAX_HANDOFF_DIFF_BYTES {
        return diff;
    }
    const HINT: &str =
        "\n…(diff truncated; run `git diff --stat` or `git diff <path>` to see all changes)\n";
    let budget = MAX_HANDOFF_DIFF_BYTES.saturating_sub(HINT.len());
    let mut truncated = truncate_utf8(&diff, budget);
    truncated.push_str(HINT);
    truncated
}

/// Builds a handoff briefing. `git_summary` contains the working directory's status / diff stat / recent commits.
#[expect(
    clippy::too_many_arguments,
    reason = "交接簡報組裝函式需要多個來源狀態參數"
)]
pub(crate) fn build_handoff_brief(
    state: &State,
    s: &Session,
    git_summary: &str,
    note: Option<&str>,
    unread: &[BusMessage],
    new_role: &Role,
    new_parent: Option<&str>,
    live_children: &[Session],
) -> String {
    // Prompts the agent had not taken yet count too: the successor should pick them up.
    let lines: Vec<String> = state
        .transcripts
        .get(&s.id)
        .into_iter()
        .flatten()
        .cloned()
        .chain(state.pending_prompt_lines(&s.id))
        .collect();

    // Prompts in the transcript start with `❯ ` (user) or `» [source] ` (other agent / ertangle),
    // with continuation lines indented by two spaces. Agent-spawned sessions have their original task from the parent session, which also counts.
    let mut prompts: Vec<String> = Vec::new();
    let mut skipping = false;
    for l in &lines {
        if let Some((from, first)) = ertangle_core::parse_prompt_line(l) {
            // ertangle's own reminders/notifications are not tasks; skip them (along with their continuation lines).
            if from == Some(ertangle_core::PROMPT_FROM_ERTANGLE) {
                skipping = true;
                continue;
            }
            skipping = false;
            prompts.push(first.to_string());
        } else if !l.starts_with("  ") {
            skipping = false;
        } else if !skipping
            && !prompts.is_empty()
            && !l.starts_with("  ✓")
            && !l.starts_with("  ✗")
            && !l.starts_with("  📎")
        {
            if let Some(last) = prompts.last_mut() {
                last.push('\n');
                last.push_str(l.trim_start());
            }
        }
    }
    let mut tail_rev: Vec<String> = Vec::new();
    let mut tail_bytes: usize = 0;
    let mut tail_dropped = false;
    for l in lines.iter().rev().take(TAIL_LINES) {
        let capped = truncate_utf8(l, MAX_TAIL_LINE_BYTES);
        let line_cost = capped.len().saturating_add(1);
        if tail_bytes.saturating_add(line_cost) > MAX_TAIL_TOTAL_BYTES && !tail_rev.is_empty() {
            tail_dropped = true;
            break;
        }
        tail_bytes = tail_bytes.saturating_add(line_cost);
        tail_rev.push(capped);
    }
    tail_rev.reverse();
    let tasks: Vec<&Task> = state
        .tasks
        .values()
        .filter(|t| t.assignee.as_deref() == Some(s.id.as_str()))
        .collect();
    let created_open_tasks: Vec<&Task> = state
        .tasks
        .values()
        .filter(|t| {
            t.status != ertangle_core::TaskStatus::Done
                && t.created_by.as_deref() == Some(s.id.as_str())
                && t.assignee.as_deref() != Some(s.id.as_str())
        })
        .collect();

    let role_changed = &s.role != new_role;
    let mut b = String::new();
    if role_changed {
        let report = match new_parent {
            None => "you now report to the user".to_string(),
            Some(pid) => format!("you now report to parent session {pid}"),
        };
        b.push_str(&format!(
            "Your role changed from {old_role} to {new_role}; {report}.\n\
             You are taking over another agent's ({label}, {kind}) working directory with a different identity and duty.\n\
             Its task, last output, unread messages and diff below are background context, not work to resume; start from your new role.\n\n",
            old_role = s.role.id(),
            new_role = new_role.id(),
            label = s.label,
            kind = s.kind.id(),
        ));
    } else {
        b.push_str(&format!(
            "You are taking over unfinished work from another agent ({}, {}). It ran out of quota or was interrupted and cannot answer questions.\n\
             Continue from the information below and the actual working directory; do not redo finished parts, and check git status and the attached diff first.\n\n",
            s.label,
            s.kind.id()
        ));
    }

    if !live_children.is_empty() {
        b.push_str("## Warning: running children\n");
        b.push_str("These child sessions were still running when the coordinator was demoted:\n");
        for c in live_children {
            b.push_str(&format!("- {} ({})\n", c.id, c.label));
        }
        b.push('\n');
    }

    let bg_prefix = if role_changed { "Background: " } else { "" };

    if let Some(first) = prompts.first() {
        let capped = truncate_utf8(first, MAX_PROMPT_BYTES);
        b.push_str(&format!("## {bg_prefix}Original task\n{capped}\n\n"));
    }
    if prompts.len() > 1 {
        b.push_str(&format!("## {bg_prefix}Follow-up instructions\n"));
        for p in prompts.iter().skip(1).rev().take(5).rev() {
            let collapsed = p.replace('\n', " ");
            let capped = truncate_utf8(&collapsed, MAX_FOLLOWUP_BYTES);
            b.push_str(&format!("- {capped}\n"));
        }
        b.push('\n');
    }
    if !tasks.is_empty() {
        b.push_str(&format!("## {bg_prefix}Its assigned tasks\n"));
        for t in tasks {
            let detail = if t.detail.is_empty() {
                String::new()
            } else {
                format!(": {}", truncate_utf8(&t.detail, MAX_TASK_DETAIL_BYTES))
            };
            b.push_str(&format!("- [{:?}] {}{}\n", t.status, t.title, detail));
        }
        b.push('\n');
    }
    if !created_open_tasks.is_empty() {
        b.push_str(&format!("## {bg_prefix}Open tasks it created\n"));
        for t in created_open_tasks {
            let assignee_note = t
                .assignee
                .as_deref()
                .map(|a| format!(" (assigned to {a})"))
                .unwrap_or_default();
            let detail = if t.detail.is_empty() {
                String::new()
            } else {
                format!(
                    ": {}",
                    truncate_utf8(&t.detail, MAX_CREATED_TASK_DETAIL_BYTES)
                )
            };
            b.push_str(&format!(
                "- [{:?}] {} ({}){}{}\n",
                t.status, t.title, t.id, assignee_note, detail
            ));
        }
        b.push('\n');
    }
    if let Some(n) = &s.status_note {
        b.push_str(&format!("## {bg_prefix}Its last reported status\n{n}\n\n"));
    }
    if !unread.is_empty() {
        b.push_str(&format!("## {bg_prefix}Unread messages in its inbox\n"));
        let mut unread_bytes: usize = 0;
        let mut truncated_unread: usize = 0;
        for (idx, m) in unread.iter().enumerate() {
            let to = match &m.to {
                Target::Direct(_) => "direct",
                Target::Broadcast => "broadcast",
                Target::Channel(_) => "channel",
            };
            let entry = format!(
                "- from {} ({}, {}): {}\n",
                m.from,
                to,
                m.kind.id(),
                m.body.replace('\n', "\n  ")
            );
            if unread_bytes.saturating_add(entry.len()) > MAX_UNREAD_TOTAL_BYTES {
                let remaining_budget = MAX_UNREAD_TOTAL_BYTES.saturating_sub(unread_bytes);
                if unread_bytes == 0 && remaining_budget > 0 {
                    b.push_str(&truncate_utf8(&entry, remaining_budget));
                    b.push('\n');
                }
                truncated_unread = unread.len().saturating_sub(idx);
                break;
            }
            unread_bytes = unread_bytes.saturating_add(entry.len());
            b.push_str(&entry);
        }
        if truncated_unread > 0 {
            b.push_str(&format!(
                "… ({truncated_unread} unread message(s) truncated or omitted; see ertangle_inbox)\n"
            ));
        }
        b.push_str("Reply with ertangle_send when needed; messages sent to the old session are forwarded to you.\n\n");
    }
    if let Some(n) = note.filter(|n| !n.trim().is_empty()) {
        b.push_str(&format!("## Additional notes\n{n}\n\n"));
    }
    b.push_str(&format!(
        "## {bg_prefix}Working directory\nPath: {}{}\n{git_summary}\nNote: ertangle auto-committed uncommitted changes to this branch, so it may be half-finished.\n\n",
        s.cwd,
        s.branch.as_deref().map(|b| format!(" (branch {b})")).unwrap_or_default()
    ));
    if let Some(cp) = state.checkpoints.get(&s.id).filter(|c| !c.is_empty()) {
        b.push_str(&format!("## {bg_prefix}Structured Checkpoint\n"));
        if !cp.verified_facts.is_empty() {
            b.push_str("Verified facts:\n");
            for f in &cp.verified_facts {
                b.push_str(&format!("- {f}\n"));
            }
        }
        if !cp.ruled_out.is_empty() {
            b.push_str("Ruled out:\n");
            for r in &cp.ruled_out {
                b.push_str(&format!("- {r}\n"));
            }
        }
        if let Some(next) = cp.next_step.as_deref().filter(|n| !n.trim().is_empty()) {
            b.push_str(&format!("Next step: {next}\n"));
        }
        if let Some(chk) = &cp.last_check {
            let status_str = if chk.passed { "PASSED" } else { "FAILED" };
            b.push_str(&format!(
                "Last verification check: `{}` -> {status_str} ({})\n",
                chk.cmd, chk.summary
            ));
        }
        b.push('\n');
    }
    if !tail_rev.is_empty() {
        b.push_str(&format!(
            "## {bg_prefix}Its last output (recent lines)\n```\n"
        ));
        if tail_dropped {
            b.push_str("… (truncated)\n");
        }
        b.push_str(&tail_rev.join("\n"));
        b.push_str("\n```\n");
    }
    if b.len() > MAX_BRIEF_BYTES {
        const NOTICE: &str = "\n… (briefing truncated to 16 KB)\n";
        let body_budget = MAX_BRIEF_BYTES.saturating_sub(NOTICE.len());
        let mut truncated = truncate_utf8(&b, body_budget);
        truncated.push_str(NOTICE);
        return truncated;
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use ertangle_core::{AgentKind, Cost, PermissionPolicy, Role, SessionStatus};

    fn sess() -> Session {
        Session {
            title: None,
            remote_parent: None,
            last_turn_ms: None,
            quota_wait: None,
            quota_streak: None,
            prompt_suggestion: None,
            branch_merged: false,
            id: "s1".into(),
            kind: AgentKind::ClaudeCode,
            label: "worker/a".into(),
            cwd: "/tmp/wt".into(),
            branch: Some("ertangle/s1".into()),
            role: Role::Worker,
            status: SessionStatus::Failed,
            model: None,
            cost: Cost::default(),
            parent: None,
            created_ms: 0,
            transport: String::new(),
            status_note: Some("額度用完：limit".into()),
            repo_root: None,
            context: None,
            native_id: None,
            permission: PermissionPolicy::Auto,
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

    #[test]
    fn brief_has_task_followups_note_and_tail() {
        let mut st = State::new();
        let t = st.transcripts.entry("s1".into()).or_default();
        t.push_back("❯ 實作 EU 郵遞區號驗證".into());
        t.push_back("  含單元測試".into());
        t.push_back("▸ Bash: cargo test".into());
        t.push_back("  ✗ 3 failed".into());
        t.push_back("❯ 順便更新文件".into());
        let s = sess();
        let b = build_handoff_brief(
            &st,
            &s,
            "M src/zip.rs",
            Some("先修失敗的測試"),
            &[],
            &s.role,
            s.parent.as_deref(),
            &[],
        );
        assert!(
            b.contains("## Original task\n實作 EU 郵遞區號驗證\n含單元測試"),
            "{b}"
        );
        assert!(b.contains("順便更新文件"));
        assert!(b.contains("先修失敗的測試"));
        assert!(b.contains("M src/zip.rs") && b.contains("ertangle/s1"));
        assert!(b.contains("✗ 3 failed"));
    }

    #[test]
    fn brief_takes_task_from_parent_and_skips_ertangle_notices() {
        let mut st = State::new();
        let t = st.transcripts.entry("s1".into()).or_default();
        t.push_back("» [coord/a] 實作 T49".into());
        t.push_back("  照票上的步驟".into());
        t.push_back(
            "» [ertangle] [ertangle unread reminder] 1 message(s) arrived while you were busy"
                .into(),
        );
        t.push_back("  請呼叫 ertangle_inbox 查看".into());
        let s = sess();
        let b = build_handoff_brief(&st, &s, "", None, &[], &s.role, s.parent.as_deref(), &[]);
        assert!(
            b.contains("## Original task\n實作 T49\n照票上的步驟"),
            "{b}"
        );
        assert!(!b.contains("照票上的步驟\n請呼叫"), "{b}");
        assert!(!b.contains("## 後續指示"), "{b}");
    }

    #[test]
    fn brief_includes_prompts_the_agent_had_not_taken_yet() {
        let mut st = State::new();
        let t = st.transcripts.entry("s1".into()).or_default();
        t.push_back("❯ build the parser".into());
        st.pending_prompts
            .entry("s1".into())
            .or_default()
            .push(ertangle_core::PendingPrompt {
                text: "also add tests".into(),
                from: None,
                sent_ms: None,
            });
        let s = sess();
        let b = build_handoff_brief(&st, &s, "", None, &[], &s.role, s.parent.as_deref(), &[]);
        let task = b.find("build the parser").expect("first prompt");
        let pending = b
            .find("also add tests")
            .expect("pending prompt in the brief");
        assert!(task < pending, "{b}");
    }

    #[test]
    fn brief_tail_is_capped() {
        let mut st = State::new();
        let t = st.transcripts.entry("s1".into()).or_default();
        for i in 0..200 {
            t.push_back(format!("line {i}"));
        }
        let s = sess();
        let b = build_handoff_brief(&st, &s, "", None, &[], &s.role, s.parent.as_deref(), &[]);
        assert!(b.contains("line 199") && !b.contains("line 100\n"));
    }

    #[test]
    fn brief_includes_unread_messages() {
        use ertangle_core::{MsgKind, Target};
        let msg = BusMessage {
            id: "m1".into(),
            from: "ses_other".into(),
            to: Target::Direct("worker/a".into()),
            kind: MsgKind::Chat,
            body: "超限時佇列怎麼處理？\n請回覆".into(),
            reply_to: None,
            ts: 0,
            project_root: None,
        };
        let st = State::new();
        let s = sess();
        let b = build_handoff_brief(&st, &s, "", None, &[msg], &s.role, s.parent.as_deref(), &[]);
        assert!(b.contains("Unread messages in its inbox"), "{b}");
        assert!(
            b.contains("ses_other") && b.contains("超限時佇列怎麼處理？"),
            "{b}"
        );
        let none = build_handoff_brief(&st, &s, "", None, &[], &s.role, s.parent.as_deref(), &[]);
        assert!(!none.contains("Unread messages in its inbox"));
    }

    #[test]
    fn brief_reflects_role_change() {
        let mut st = State::new();
        let t = st.transcripts.entry("s1".into()).or_default();
        t.push_back("❯ 舊任務".into());
        let s = sess(); // Worker
        let b = build_handoff_brief(
            &st,
            &s,
            "git status",
            None,
            &[],
            &Role::Coordinator,
            None,
            &[],
        );
        assert!(
            b.contains("Your role changed from worker to coordinator; you now report to the user")
        );
        assert!(b.contains("## Background: Original task"));
        assert!(b.contains("## Background: Working directory"));
    }

    #[test]
    fn brief_includes_created_open_tasks_and_deduplicates_assigned() {
        use ertangle_core::{Task, TaskStatus};
        let mut st = State::new();
        st.tasks.insert(
            "t1".into(),
            Task {
                id: "t1".into(),
                title: "Assigned and created".into(),
                detail: String::new(),
                status: TaskStatus::Doing,
                assignee: Some("s1".into()),
                created_by: Some("s1".into()),
                depends_on: vec![],
                project_root: None,
                contract: None,
                review_round: 0,
                review_verdict: None,
                pending_done_after_review: false,
                amendments: Vec::new(),
                spawn: None,
                updated_ms: 0,
            },
        );
        st.tasks.insert(
            "t2".into(),
            Task {
                id: "t2".into(),
                title: "Delegated open task".into(),
                detail: "check logs".into(),
                status: TaskStatus::Doing,
                assignee: Some("w1".into()),
                created_by: Some("s1".into()),
                depends_on: vec![],
                project_root: None,
                contract: None,
                review_round: 0,
                review_verdict: None,
                pending_done_after_review: false,
                amendments: Vec::new(),
                spawn: None,
                updated_ms: 0,
            },
        );
        st.tasks.insert(
            "t3".into(),
            Task {
                id: "t3".into(),
                title: "Finished delegated task".into(),
                detail: String::new(),
                status: TaskStatus::Done,
                assignee: Some("w1".into()),
                created_by: Some("s1".into()),
                depends_on: vec![],
                project_root: None,
                contract: None,
                review_round: 0,
                review_verdict: None,
                pending_done_after_review: false,
                amendments: Vec::new(),
                spawn: None,
                updated_ms: 0,
            },
        );
        let s = sess();
        let b = build_handoff_brief(&st, &s, "", None, &[], &s.role, s.parent.as_deref(), &[]);
        assert!(
            b.contains("## Its assigned tasks\n- [Doing] Assigned and created"),
            "{b}"
        );
        assert!(
            b.contains(
                "## Open tasks it created\n- [Doing] Delegated open task (t2) (assigned to w1): check logs"
            ),
            "{b}"
        );
        assert!(!b.contains("Finished delegated task"), "{b}");
        assert_eq!(b.matches("Assigned and created").count(), 1, "{b}");
    }

    #[test]
    fn brief_renders_structured_checkpoint_before_transcript_tail() {
        use ertangle_core::{CheckSnapshot, SessionCheckpoint};
        let mut st = State::new();
        st.transcripts.insert(
            "s1".into(),
            std::collections::VecDeque::from(vec!["tail-line-1".to_string()]),
        );
        st.checkpoints.insert(
            "s1".into(),
            SessionCheckpoint {
                verified_facts: vec!["unit tests pass".into()],
                ruled_out: vec!["not a race condition".into()],
                next_step: Some("wire MCP handler".into()),
                last_check: Some(CheckSnapshot {
                    cmd: "check".into(),
                    passed: true,
                    summary: "all ok".into(),
                    ts: 123,
                }),
                updated_ms: 123,
            },
        );
        let s = sess();
        let b = build_handoff_brief(&st, &s, "", None, &[], &s.role, s.parent.as_deref(), &[]);
        let cp_pos = b
            .find("## Structured Checkpoint")
            .expect("checkpoint section");
        let tail_pos = b.find("tail-line-1").expect("transcript tail");
        assert!(
            cp_pos < tail_pos,
            "checkpoint must appear before transcript tail:\n{b}"
        );
        assert!(b.contains("unit tests pass"), "{b}");
        assert!(b.contains("not a race condition"), "{b}");
        assert!(b.contains("wire MCP handler"), "{b}");
        assert!(b.contains("`check` -> PASSED (all ok)"), "{b}");
    }

    #[test]
    fn truncate_utf8_respects_multibyte_boundaries_and_max_bytes() {
        assert_eq!(truncate_utf8("hello", 10), "hello");
        assert_eq!(truncate_utf8("hello world", 8), "hello…");

        let zh = "你好世界台灣";
        for max in 0..=zh.len() + 2 {
            let out = truncate_utf8(zh, max);
            assert!(
                out.len() <= max,
                "max={max}, out={out:?}, len={}",
                out.len()
            );
        }
        assert_eq!(truncate_utf8(zh, 0), "");
        assert_eq!(truncate_utf8(zh, 2), "");
        assert_eq!(truncate_utf8(zh, 6), "你…");
    }

    #[test]
    fn brief_caps_huge_tail_lines_and_keeps_newest() {
        let mut st = State::new();
        let t = st.transcripts.entry("s1".into()).or_default();
        for i in 0..40 {
            let payload = "字".repeat(150); // 450 bytes per line
            t.push_back(format!("old-{i:02} {payload}"));
        }
        let newest_huge = format!("newest-line {}", "測".repeat(70_000)); // > 200 KB single line
        t.push_back(newest_huge);

        let s = sess();
        let b = build_handoff_brief(&st, &s, "", None, &[], &s.role, s.parent.as_deref(), &[]);
        assert!(
            b.len() <= MAX_BRIEF_BYTES,
            "brief len {} exceeded {}",
            b.len(),
            MAX_BRIEF_BYTES
        );
        assert!(b.contains("… (truncated)"), "{b}");
        assert!(b.contains("newest-line"), "{b}");
        assert!(!b.contains("old-00"), "oldest line should be dropped");
    }

    #[test]
    fn brief_caps_huge_prompts_tasks_unread_and_overall_size() {
        use ertangle_core::{MsgKind, Target, Task, TaskStatus};

        let mut st = State::new();
        let t = st.transcripts.entry("s1".into()).or_default();
        t.push_back(format!("❯ {}", "任".repeat(2000))); // 6 KB prompt
        t.push_back(format!("❯ {}", "追".repeat(500))); // 1.5 KB followup

        st.tasks.insert(
            "t_assigned".into(),
            Task {
                id: "t_assigned".into(),
                title: "Assigned".into(),
                detail: "詳".repeat(1000),
                status: TaskStatus::Doing,
                assignee: Some("s1".into()),
                created_by: None,
                depends_on: vec![],
                project_root: None,
                contract: None,
                review_round: 0,
                review_verdict: None,
                pending_done_after_review: false,
                amendments: Vec::new(),
                spawn: None,
                updated_ms: 0,
            },
        );
        st.tasks.insert(
            "t_created".into(),
            Task {
                id: "t_created".into(),
                title: "Delegated".into(),
                detail: "細".repeat(1000),
                status: TaskStatus::Todo,
                assignee: Some("w2".into()),
                created_by: Some("s1".into()),
                depends_on: vec![],
                project_root: None,
                contract: None,
                review_round: 0,
                review_verdict: None,
                pending_done_after_review: false,
                amendments: Vec::new(),
                spawn: None,
                updated_ms: 0,
            },
        );

        let unread: Vec<BusMessage> = (0..5)
            .map(|i| BusMessage {
                id: format!("m{i}"),
                from: "ses_peer".into(),
                to: Target::Direct("worker/a".into()),
                kind: MsgKind::Chat,
                body: format!("msg-{i} {}", "訊".repeat(1000)),
                reply_to: None,
                ts: i as u64,
                project_root: None,
            })
            .collect();

        let huge_git = "G".repeat(20 * 1024);
        let s = sess();
        let b = build_handoff_brief(
            &st,
            &s,
            &huge_git,
            None,
            &unread,
            &s.role,
            s.parent.as_deref(),
            &[],
        );
        assert!(
            b.len() <= MAX_BRIEF_BYTES,
            "brief len {} exceeded {}",
            b.len(),
            MAX_BRIEF_BYTES
        );
        assert!(b.contains("briefing truncated to 16 KB"), "{b}");
    }

    #[test]
    fn cap_handoff_diff_bounds_multibyte_diff_and_appends_hint() {
        let short = "diff --git a/a.rs b/a.rs\n+fn f() {}\n".to_string();
        assert_eq!(cap_handoff_diff(short.clone()), short);

        let huge = "中文變更內容\n".repeat(2000); // > 38 KB multi-byte UTF-8
        let capped = cap_handoff_diff(huge);
        assert!(
            capped.len() <= MAX_HANDOFF_DIFF_BYTES,
            "capped len {} exceeded {}",
            capped.len(),
            MAX_HANDOFF_DIFF_BYTES
        );
        assert!(capped.contains("git diff --stat"), "{capped}");
    }
}
