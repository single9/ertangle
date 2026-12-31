use ertangle_core::{Event, Record, Task};

use super::*;

const S: &str = "ses_main";

fn session(id: &str) -> Session {
    crate::screenshots::session(
        id,
        "worker/x",
        "/tmp",
        ertangle_core::AgentKind::ClaudeCode,
        "m",
    )
}

fn state() -> State {
    let mut state = State::default();
    state.sessions.insert(S.into(), session(S));
    state
}

fn main_session(state: &mut State) -> &mut Session {
    state.sessions.entry(S.into()).or_insert_with(|| session(S))
}

fn apply(state: &mut State, event: Event) {
    state.apply(&Record {
        seq: state.seq + 1,
        ts: 1,
        event,
    });
}

fn child<'a>(state: &'a mut State, id: &str, active_ms: u64) -> &'a mut Session {
    let mut c = session(id);
    c.label = format!("worker/{id}");
    c.parent = Some(S.into());
    c.branch = Some(format!("ertangle/{id}"));
    c.last_turn_ms = Some(active_ms);
    state
        .transcripts
        .insert(id.into(), ["▸ Bash: make".to_string()].into());
    state.sessions.entry(id.into()).or_insert(c)
}

fn done_task(assignee: &str) -> Task {
    serde_json::from_value(serde_json::json!({
        "id": "task_1", "title": "t", "status": "done", "assignee": assignee, "updated_ms": 1,
    }))
    .expect("task literal")
}

#[test]
fn nothing_to_say_is_none_and_the_switch_hides_everything() {
    let mut state = state();
    assert_eq!(suggest(&state, S, true), None);
    main_session(&mut state).prompt_suggestion = Some("run it".into());
    assert_eq!(suggest(&state, S, true).as_deref(), Some("run it"));
    assert_eq!(suggest(&state, S, false), None);
}

#[test]
fn unavailable_sessions_get_no_suggestion() {
    let mut state = state();
    main_session(&mut state).prompt_suggestion = Some("run it".into());
    for status in [
        SessionStatus::Starting,
        SessionStatus::Busy,
        SessionStatus::WaitingApproval,
        SessionStatus::Exited,
    ] {
        main_session(&mut state).status = status;
        assert_eq!(suggest(&state, S, true), None, "{status:?}");
    }
    let s = main_session(&mut state);
    s.status = SessionStatus::Idle;
    s.over_budget = true;
    assert_eq!(suggest(&state, S, true), None);
}

#[test]
fn prompts_clears_and_exits_withdraw_the_native_suggestion() {
    let events = [
        Event::UserPrompt {
            session: S.into(),
            text: "go".into(),
            from: None,
            pending: true,
            sent_ms: None,
            shell: false,
        },
        Event::SessionCleared { session: S.into() },
        Event::SessionExited {
            session: S.into(),
            code: Some(0),
        },
    ];
    for event in events {
        let mut state = state();
        apply(
            &mut state,
            Event::PromptSuggestion {
                session: S.into(),
                text: Some("run it".into()),
            },
        );
        assert!(main_session(&mut state).prompt_suggestion.is_some());
        apply(&mut state, event);
        assert_eq!(main_session(&mut state).prompt_suggestion, None);
    }
}

#[test]
fn a_finished_child_with_a_branch_is_offered_for_merging() {
    let mut state = state();
    child(&mut state, "old", 1);
    child(&mut state, "new", 2);
    let offered = |state: &State| suggest(state, S, true).unwrap_or_default();
    assert!(offered(&state).contains("worker/new"));
    state.tasks.insert("task_1".into(), done_task("old"));
    assert!(offered(&state).contains("worker/old"));
    for c in state.sessions.values_mut().filter(|c| c.id != S) {
        c.status = SessionStatus::Busy;
    }
    assert_eq!(suggest(&state, S, true), None);
    for c in state.sessions.values_mut().filter(|c| c.id != S) {
        c.status = SessionStatus::Exited;
        c.branch = None;
    }
    assert_eq!(suggest(&state, S, true), None);
}

#[test]
fn a_failed_session_is_asked_to_look_into_it() {
    let mut state = state();
    main_session(&mut state).status = SessionStatus::Failed;
    assert_eq!(suggest(&state, S, true), Some(tr!("檢查失敗原因並修正")));
}

#[test]
fn only_an_unrecovered_tool_failure_since_the_last_prompt_counts() {
    let expected = Some(tr!("修正失敗的指令並重新驗證"));
    let prompt = format!("{USER_PROMPT_MARK}go");
    let with = |lines: &[&str]| {
        let mut state = state();
        state
            .transcripts
            .insert(S.into(), lines.iter().map(|l| l.to_string()).collect());
        suggest(&state, S, true)
    };
    assert_eq!(with(&[&prompt, "▸ Bash: t", "  ✗ boom", "done"]), expected);
    assert_eq!(with(&["▸ Bash: t", "  ✗ boom", "▸ Bash: t", "  ✓"]), None);
    assert_eq!(with(&["▸ Bash: t", "  ✗ boom", &prompt, "ok"]), None);
    assert_eq!(with(&["▸ Bash: t", "  ✗ boom", "▸ Bash: t"]), expected);
    assert_eq!(with(&[&prompt, "  ✗ a list item in prose"]), None);
}

#[test]
fn a_merged_child_is_offered_again_only_after_new_work() {
    let mut state = state();
    child(&mut state, "w", 1);
    assert!(suggest(&state, S, true).is_some());
    apply(
        &mut state,
        Event::SessionMerged {
            session: "w".into(),
            tip: Some("abc".into()),
        },
    );
    assert_eq!(suggest(&state, S, true), None);
    apply(
        &mut state,
        Event::UserPrompt {
            session: "w".into(),
            text: "more".into(),
            from: None,
            pending: false,
            sent_ms: None,
            shell: false,
        },
    );
    assert_eq!(suggest(&state, S, true), None);
    apply(
        &mut state,
        Event::SessionMerged {
            session: "w".into(),
            tip: None,
        },
    );
    assert!(suggest(&state, S, true).is_some());
}

#[test]
fn reviewers_and_untouched_children_are_not_offered_for_merging() {
    let mut state = state();
    child(&mut state, "rev", 1).role = Role::Reviewer;
    child(&mut state, "new", 2);
    let prompt = format!("{USER_PROMPT_MARK}start");
    state
        .transcripts
        .insert("new".into(), [prompt, "  and more".into()].into());
    assert_eq!(suggest(&state, S, true), None);
    state.tasks.insert("task_1".into(), done_task("new"));
    assert!(suggest(&state, S, true).is_some());
}
