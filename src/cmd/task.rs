//! Task board subcommands (tasks, task, task-update).

use anyhow::{bail, Context, Result};
use ertangle_core::TaskStatus;
use ertangle_protocol::{Frame, Request};
use tr::tr;

use super::roundtrip;

pub(crate) fn cmd_tasks(json: bool) -> Result<()> {
    let frame = roundtrip(&Request::StateSummary)?;
    let Frame::Snapshot { state } = frame else {
        bail!("{}", tr!("未取得快照"));
    };
    if json {
        let tasks: Vec<_> = state.tasks.values().collect();
        println!("{}", serde_json::to_string_pretty(&tasks)?);
        return Ok(());
    }
    if state.tasks.is_empty() {
        println!("{}", tr!("(沒有任務)"));
        return Ok(());
    }
    for t in state.tasks.values() {
        let assignee = t.assignee.as_deref().unwrap_or("-");
        let waiting: Vec<&str> = state
            .unfinished_deps(t)
            .iter()
            .map(|d| d.id.as_str())
            .collect();
        let waiting = if waiting.is_empty() {
            String::new()
        } else {
            tr!("  (等待 {list})", list = waiting.join("、"))
        };
        println!(
            "{}  {:<9} {:<16} {}{waiting}",
            t.id,
            t.status.id(),
            assignee,
            t.title
        );
    }
    Ok(())
}

pub(crate) fn cmd_task_create(
    title: String,
    detail: Option<String>,
    assignee: Option<String>,
    depends_on: Vec<String>,
) -> Result<()> {
    let created_by = ertangle_core::env_var("ERTANGLE_SESSION");
    let frame = roundtrip(&Request::TaskCreate {
        title,
        detail: detail.unwrap_or_default(),
        assignee,
        created_by,
        depends_on,
        project_root: None,
        contract: None,
    })?;
    if let Frame::Ok { note: Some(n) } = frame {
        println!("{n}");
    }
    Ok(())
}

pub(crate) fn cmd_task_update(
    id: String,
    status: Option<String>,
    assignee: Option<String>,
    detail: Option<String>,
) -> Result<()> {
    let status = match status.as_deref() {
        Some(s) => Some(
            TaskStatus::parse(s)
                .with_context(|| tr!("未知的狀態：{s} (todo/doing/done/blocked)", s = s))?,
        ),
        None => None,
    };
    let frame = roundtrip(&Request::TaskUpdate {
        id,
        status,
        assignee,
        detail,
        amend: None,
        ack_amendments: Vec::new(),
        // A session running the CLI is subject to the open-amendment gate; a human is not.
        actor: ertangle_core::env_var("ERTANGLE_SESSION"),
    })?;
    if let Frame::Ok { note: Some(n) } = frame {
        println!("{n}");
    }
    Ok(())
}
