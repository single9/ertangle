//! Handoff: transfers a session's work (typically on quota exhaustion) to another agent.
//!
//! Inspired by Orca's "full handoff": the new agent starts with a briefing as its initial prompt, and the old one stops without waiting for results.
//! The difference is that when quota is exhausted, the old agent can no longer write its own briefing, so the daemon assembles it from event state and git.

use ertangle_core::{BusMessage, Role, Session, State, Target, Task};

/// Maximum number of recent transcript lines included in the briefing.
const TAIL_LINES: usize = 40;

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
    let lines: Vec<&String> = state
        .transcripts
        .get(&s.id)
        .map(|t| t.iter().collect())
        .unwrap_or_default();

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
    let tail: Vec<&str> = lines
        .iter()
        .rev()
        .take(TAIL_LINES)
        .rev()
        .map(|l| l.as_str())
        .collect();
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
        let (report_en, report_zh) = match new_parent {
            None => (
                "you now report to the user".to_string(),
                "你現在向使用者回報".to_string(),
            ),
            Some(pid) => (
                format!("you now report to parent session {pid}"),
                format!("你現在向父 session {pid} 回報"),
            ),
        };
        b.push_str(&format!(
            "Your role changed from {old_role} to {new_role}; {report_en}.\n\
             你的角色已由 {old_role} 變更為 {new_role}；{report_zh}。\n\
             你正在接手另一個 agent ({label}，{kind})的工作目錄，但你的身分與職責已調整。\n\
             以下原任務、最後輸出、未讀訊息與 diff 僅為背景資訊供參考，而非你要直接繼續執行的工作 (background context, not work to resume)；請依新角色的職責出發。\n\n",
            old_role = s.role.id(),
            new_role = new_role.id(),
            label = s.label,
            kind = s.kind.id(),
        ));
    } else {
        b.push_str(&format!(
            "你正在接手另一個 agent ({}，{})未完成的工作。它因為額度用完或中斷而停止，無法再回答問題，\n\
             請依下列資訊與工作目錄中的實際內容繼續；不要重做已完成的部分，先檢查目前的 git 狀態與附上的 diff 再動手。\n\n",
            s.label,
            s.kind.id()
        ));
    }

    if !live_children.is_empty() {
        b.push_str("## 警告：執行中的子 session (Warning: running children)\n");
        b.push_str("原 coordinator 降級時，下列子 session 仍在執行中：\n");
        for c in live_children {
            b.push_str(&format!("- {} ({})\n", c.id, c.label));
        }
        b.push('\n');
    }

    let bg_prefix = if role_changed { "背景資訊：" } else { "" };
    let bg_suffix = if role_changed { " (Background)" } else { "" };

    if let Some(first) = prompts.first() {
        b.push_str(&format!("## {bg_prefix}原始任務{bg_suffix}\n{first}\n\n"));
    }
    if prompts.len() > 1 {
        b.push_str(&format!("## {bg_prefix}之後的追加指示{bg_suffix}\n"));
        for p in prompts.iter().skip(1).rev().take(5).rev() {
            b.push_str(&format!("- {}\n", p.replace('\n', " ")));
        }
        b.push('\n');
    }
    if !tasks.is_empty() {
        b.push_str(&format!("## {bg_prefix}指派給它的任務{bg_suffix}\n"));
        for t in tasks {
            b.push_str(&format!(
                "- [{:?}] {}{}\n",
                t.status,
                t.title,
                if t.detail.is_empty() {
                    String::new()
                } else {
                    format!("：{}", t.detail)
                }
            ));
        }
        b.push('\n');
    }
    if !created_open_tasks.is_empty() {
        b.push_str(&format!("## {bg_prefix}它建立的未完成任務{bg_suffix}\n"));
        for t in created_open_tasks {
            let assignee_note = t
                .assignee
                .as_deref()
                .map(|a| format!(" (指派給 {a})"))
                .unwrap_or_default();
            b.push_str(&format!(
                "- [{:?}] {} ({}){}{}\n",
                t.status,
                t.title,
                t.id,
                assignee_note,
                if t.detail.is_empty() {
                    String::new()
                } else {
                    format!("：{}", t.detail)
                }
            ));
        }
        b.push('\n');
    }
    if let Some(n) = &s.status_note {
        b.push_str(&format!(
            "## {bg_prefix}它最後回報的狀態{bg_suffix}\n{n}\n\n"
        ));
    }
    if !unread.is_empty() {
        b.push_str(&format!(
            "## {bg_prefix}它收件匣裡尚未讀取的訊息{bg_suffix}\n"
        ));
        for m in unread {
            let to = match &m.to {
                Target::Direct(_) => "直接",
                Target::Broadcast => "廣播",
                Target::Channel(_) => "頻道",
            };
            b.push_str(&format!(
                "- 來自 {} ({}，{})：{}\n",
                m.from,
                to,
                m.kind.id(),
                m.body.replace('\n', "\n  ")
            ));
        }
        b.push_str("需要回覆時用 ertangle_send；之後送給舊 session 的訊息會自動轉給你。\n\n");
    }
    if let Some(n) = note.filter(|n| !n.trim().is_empty()) {
        b.push_str(&format!("## 補充說明\n{n}\n\n"));
    }
    b.push_str(&format!(
        "## {bg_prefix}工作目錄現況{bg_suffix}\n路徑：{}{}\n{git_summary}\n注意：未 commit 的變更已由 ertangle 自動 commit 到這個分支，可能是做到一半的狀態。\n\n",
        s.cwd,
        s.branch.as_deref().map(|b| format!("(分支 {b})")).unwrap_or_default()
    ));
    if let Some(cp) = state.checkpoints.get(&s.id).filter(|c| !c.is_empty()) {
        b.push_str(&format!("## {bg_prefix}Structured Checkpoint{bg_suffix}\n"));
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
    if !tail.is_empty() {
        b.push_str(&format!(
            "## {bg_prefix}它最後的輸出 (最近幾十行){bg_suffix}\n```\n"
        ));
        b.push_str(&tail.join("\n"));
        b.push_str("\n```\n");
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use ertangle_core::{AgentKind, Cost, PermissionPolicy, Role, SessionStatus};

    fn sess() -> Session {
        Session {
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
            handed_off_to: None,
            effort: None,
            slash_commands: Vec::new(),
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
            b.contains("## 原始任務\n實作 EU 郵遞區號驗證\n含單元測試"),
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
        t.push_back("» [ertangle] [ertangle 未讀訊息提醒] 你忙碌時收到 1 則訊息".into());
        t.push_back("  請呼叫 ertangle_inbox 查看".into());
        let s = sess();
        let b = build_handoff_brief(&st, &s, "", None, &[], &s.role, s.parent.as_deref(), &[]);
        assert!(b.contains("## 原始任務\n實作 T49\n照票上的步驟"), "{b}");
        assert!(!b.contains("照票上的步驟\n請呼叫"), "{b}");
        assert!(!b.contains("## 後續指示"), "{b}");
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
        assert!(b.contains("尚未讀取的訊息"), "{b}");
        assert!(
            b.contains("ses_other") && b.contains("超限時佇列怎麼處理？"),
            "{b}"
        );
        let none = build_handoff_brief(&st, &s, "", None, &[], &s.role, s.parent.as_deref(), &[]);
        assert!(!none.contains("尚未讀取的訊息"));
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
        assert!(b.contains("你的角色已由 worker 變更為 coordinator；你現在向使用者回報"));
        assert!(b.contains("## 背景資訊：原始任務 (Background)"));
        assert!(b.contains("## 背景資訊：工作目錄現況 (Background)"));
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
                updated_ms: 0,
            },
        );
        let s = sess();
        let b = build_handoff_brief(&st, &s, "", None, &[], &s.role, s.parent.as_deref(), &[]);
        assert!(
            b.contains("## 指派給它的任務\n- [Doing] Assigned and created"),
            "{b}"
        );
        assert!(
            b.contains(
                "## 它建立的未完成任務\n- [Doing] Delegated open task (t2) (指派給 w1)：check logs"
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
}
