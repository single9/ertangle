//! Bus messaging subcommands (send, inbox, wait, ask, artifact).

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use ertangle_core::{ArtifactKind, MsgKind, Target};
use ertangle_daemon::{mcp::is_remote_label, xhost::XHOST_SYSTEM_SENDER};
use ertangle_protocol::{Frame, Request};
use tr::tr;

use super::{join, resolve_self_session, roundtrip};

pub(crate) fn cmd_send(
    to: Option<String>,
    channel: Option<String>,
    broadcast: bool,
    from: Option<String>,
    kind: String,
    reply_to: Option<String>,
    body: Vec<String>,
) -> Result<()> {
    let (project, target) = if broadcast {
        (None, Target::Broadcast)
    } else if let Some(c) = channel {
        (None, Target::Channel(c))
    } else if let Some(t) = to {
        Target::parse_scoped(&t)
    } else {
        bail!("{}", tr!("請指定 --to、--channel 或 --broadcast"));
    };
    let kind = MsgKind::parse(&kind).with_context(|| {
        tr!(
            "未知的訊息種類：{kind} (chat/handoff/question/answer/status/artifact)",
            kind = kind
        )
    })?;
    let from = from.or_else(|| ertangle_core::env_var("ERTANGLE_SESSION"));
    let local = ertangle_daemon::remote_daemon_addr().is_none();
    let project = project.or_else(|| {
        let cwd = std::env::current_dir().ok()?;
        (local && from.is_none() && !matches!(target, Target::Direct(_))).then(|| repo_root(&cwd))
    });
    match roundtrip(&Request::BusSend {
        from,
        to: target,
        kind,
        body: join(body),
        reply_to,
        project,
    })? {
        Frame::Ok { note: Some(n) } => println!("{n}"),
        _ => println!("{}", tr!("已送出訊息")),
    }
    Ok(())
}

/// The main repository of `dir`, which is what sessions record, also from inside a worktree.
/// `dir` itself outside git.
fn repo_root(dir: &Path) -> String {
    let common = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()));
    common
        .as_deref()
        .filter(|c| c.ends_with(".git"))
        .and_then(Path::parent)
        .unwrap_or(dir)
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::repo_root;

    #[test]
    fn a_worktree_names_its_main_repository() {
        let base = ertangle_test_support::temp_dir("ertangle-repo-root").to_path_buf();
        let (repo, tree) = (base.join("repo"), base.join("tree"));
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "{args:?}");
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "x"]);
        git(&["worktree", "add", "-q", tree.to_str().unwrap()]);
        let expected = repo.canonicalize().unwrap().display().to_string();
        assert_eq!(repo_root(&repo.join("sub")), expected);
        assert_eq!(repo_root(&tree), expected);
        assert_eq!(repo_root(&base), base.display().to_string());
    }
}

pub(crate) fn cmd_inbox(
    session: Option<String>,
    unread_only: bool,
    channel: Option<String>,
    json: bool,
) -> Result<()> {
    let session = resolve_self_session(session)?;
    let Frame::Messages { messages, .. } = roundtrip(&Request::BusInbox {
        session,
        unread_only,
        channel,
    })?
    else {
        bail!("{}", tr!("未取得訊息清單"));
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&messages)?);
        return Ok(());
    }
    if messages.is_empty() {
        println!("{}", tr!("(收件匣為空)"));
        return Ok(());
    }
    for m in messages {
        println!(
            "{}  [{}] {} → {:?}: {}",
            m.id,
            m.kind.id(),
            m.from,
            m.to,
            m.body
        );
    }
    Ok(())
}

pub(crate) fn cmd_wait(
    session: Option<String>,
    from: Option<String>,
    channel: Option<String>,
    timeout_ms: u64,
    json: bool,
) -> Result<()> {
    let session = resolve_self_session(session)?;
    let Frame::Messages {
        messages,
        timed_out,
    } = roundtrip(&Request::BusWait {
        session,
        from,
        reply_to: None,
        timeout_ms,
        channel,
    })?
    else {
        bail!("{}", tr!("等待訊息失敗"));
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "messages": messages,
                "timed_out": timed_out,
            }))?
        );
        return Ok(());
    }
    if timed_out || messages.is_empty() {
        println!("{}", tr!("(等待逾時)"));
        return Ok(());
    }
    for m in messages {
        println!("{}  [{}] {}: {}", m.id, m.kind.id(), m.from, m.body);
    }
    Ok(())
}

pub(crate) fn cmd_ask(
    peer: String,
    session: Option<String>,
    timeout_ms: u64,
    json: bool,
    question: Vec<String>,
) -> Result<()> {
    let session = resolve_self_session(session)?;
    let question_str = join(question);
    // `project@host:target` peers are forwarded to another daemon, like `ertangle_ask` does.
    let (scoped_project, scoped_target) = Target::parse_scoped(&peer);
    let (to, project) = match scoped_project.filter(|p| p.contains('@')) {
        Some(project) => (scoped_target, Some(project)),
        None => (Target::Direct(peer.clone()), None),
    };
    let remote = project.is_some() || is_remote_label(&peer);
    let send_frame = roundtrip(&Request::BusSend {
        from: Some(session.clone()),
        to,
        kind: MsgKind::Question,
        body: question_str,
        reply_to: None,
        project,
    })?;
    let qid = match send_frame {
        Frame::Ok { note: Some(n) } => msg_id_in(&n).unwrap_or(n),
        _ => String::new(),
    };
    let Frame::Messages {
        mut messages,
        timed_out,
    } = roundtrip(&Request::BusWait {
        session,
        from: (!remote).then_some(peer),
        reply_to: if qid.is_empty() {
            None
        } else {
            Some(qid.clone())
        },
        timeout_ms,
        channel: None,
    })?
    else {
        bail!("{}", tr!("等待回覆失敗"));
    };
    let reply = messages.pop();
    // A dropped cross-host connection surfaces as a synthetic message (T152b).
    if let Some(failure) = reply.as_ref().filter(|m| m.from == XHOST_SYSTEM_SENDER) {
        bail!("{}", failure.body);
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "question_id": qid,
                "reply": reply,
                "timed_out": timed_out,
            }))?
        );
        return Ok(());
    }
    match reply {
        Some(m) => println!("{}", m.body),
        None => println!("{}", tr!("(等待回覆逾時)")),
    }
    Ok(())
}

pub(crate) fn cmd_artifact(
    path: String,
    kind: String,
    note: Option<String>,
    session: Option<String>,
) -> Result<()> {
    let session = resolve_self_session(session)?;
    let kind = ArtifactKind::parse(&kind)
        .with_context(|| tr!("未知的產出種類：{kind} (code/pr/doc/test/run)", kind = kind))?;
    let frame = roundtrip(&Request::ArtifactShare {
        session,
        kind,
        path,
        note: note.unwrap_or_default(),
    })?;
    if let Frame::Ok { note: Some(n) } = frame {
        println!("{n}");
    }
    Ok(())
}

pub(crate) fn cmd_subscribe(
    session: Option<String>,
    add: Vec<String>,
    remove: Vec<String>,
) -> Result<()> {
    let session = resolve_self_session(session)?;
    if let Frame::Ok { note: Some(n) } = roundtrip(&Request::BusSubscribe {
        session,
        add,
        remove,
    })? {
        println!("{n}");
    }
    Ok(())
}

/// Extract the message id (`msg_...`) from the daemon's reply note. The note is a translated sentence,
/// and the id's position depends on language and routing notes, so we cannot just take the "last word".
fn msg_id_in(note: &str) -> Option<String> {
    let start = note.find("msg_")?;
    let id: String = note[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    Some(id)
}

#[cfg(test)]
mod msg_id_tests {
    use super::msg_id_in;

    #[test]
    fn finds_id_regardless_of_language_and_suffix() {
        assert_eq!(
            msg_id_in("已送出訊息 msg_3f2a1b2c3d4e").as_deref(),
            Some("msg_3f2a1b2c3d4e")
        );
        assert_eq!(
            msg_id_in("Sent message msg_3f2a1b2c3d4e (peer ended)").as_deref(),
            Some("msg_3f2a1b2c3d4e")
        );
        assert_eq!(
            msg_id_in("已送出訊息 msg_ab12 (對方已結束)").as_deref(),
            Some("msg_ab12")
        );
        assert_eq!(msg_id_in("no id"), None);
    }
}
