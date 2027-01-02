//! TUI command palette, navigation, spawning, and approval replies.

use anyhow::{bail, Result};
use ertangle_core::{AgentKind, Decision, MsgKind, PermissionPolicy, Role, Target};
use ertangle_protocol::{MergeStrategy, Request, SpawnRequest, Transport};
use tr::tr;

use crate::app::{
    toggle_ended, toggle_long, toggle_scope, toggle_thoughts, toggle_tools, App, CenterView,
    LayoutMode, Mode,
};
use crate::clipboard::copy_main_pane;
use crate::hosts::HostRouter;
use crate::{request_selected_diff, send};

/// In the input box, support `@session msg`, `#channel msg`, `/agent-command`, or sending a prompt directly to the current session.
pub(crate) fn submit_prompt_or_route(
    app: &mut App,
    writer: &mut HostRouter,
    text: &str,
) -> Result<()> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if trimmed.starts_with('/') {
        return execute_slash(app, writer, trimmed);
    }
    if let Some(result) = route_shell(app, writer, trimmed) {
        return result;
    }
    // `@existing_file` is an attachment, not an `@peer` message; bare `@` or `#` without a target name is treated as a normal prompt.
    if is_routed_bus_message(trimmed, &app.search_root()) {
        if let Some((target_str, body)) = split_bus_send_args(trimmed) {
            send_bus_message(app, writer, target_str, body)?;
            return Ok(());
        }
    }
    let (body, attachments) = match crate::attach::extract_attachments(trimmed, &app.search_root())
    {
        Ok(r) => r,
        Err(e) => {
            app.status = tr!("附件錯誤：{e}", e = e);
            return Ok(());
        }
    };
    if let Some(id) = app.selected_id() {
        let session_opt = app
            .state
            .sessions
            .get(&id)
            .or_else(|| app.state.archived_sessions.get(&id))
            .or_else(|| {
                app.hosts.get(&app.selected_host()).and_then(|h| {
                    h.state
                        .sessions
                        .get(&id)
                        .or_else(|| h.state.archived_sessions.get(&id))
                })
            })
            .cloned();
        if let Some(s) = session_opt {
            if matches!(
                s.status,
                ertangle_core::SessionStatus::Exited
                    | ertangle_core::SessionStatus::Failed
                    | ertangle_core::SessionStatus::Sleeping
            ) {
                let resumable = s.native_id.is_some();
                crate::menu::start_confirm_resume_prompt(
                    app,
                    id,
                    s.display_name().to_string(),
                    s.status,
                    resumable,
                    body,
                    attachments,
                );
                return Ok(());
            }
        }
        let n = attachments.len();
        send(
            writer,
            &Request::Prompt {
                session: id,
                text: body,
                attachments,
                queue: false,
            },
        )?;
        app.status = if n > 0 {
            tr!("已送出 prompt (含 {n} 個附件)", n = n)
        } else {
            tr!("已送出 prompt")
        };
    } else {
        crate::menu::start_no_session_prompt(app, body, attachments);
    }
    Ok(())
}

/// Route shell input: `!<cmd>` runs in the selected session's working directory without
/// involving the agent; `!!<cmd>` also attaches the redacted output summary to the next prompt.
/// Returns `None` when `input` is not a shell command.
fn route_shell(app: &mut App, writer: &mut HostRouter, input: &str) -> Option<Result<()>> {
    let rest = input.strip_prefix('!')?;
    let (command, attach) = match rest.strip_prefix('!') {
        Some(command) => (command, true),
        None => (rest, false),
    };
    Some(exec_shell_command_with_attach(app, writer, command, attach))
}

/// Execute a shell command in the selected session's working directory (T74).
pub(crate) fn exec_shell_command(
    app: &mut App,
    writer: &mut HostRouter,
    command: &str,
) -> Result<()> {
    exec_shell_command_with_attach(app, writer, command, false)
}

/// Execute a shell command in the selected session's working directory, optionally attaching its
/// redacted output summary to the next user prompt (`!! <cmd>`, T118).
pub(crate) fn exec_shell_command_with_attach(
    app: &mut App,
    writer: &mut HostRouter,
    command: &str,
    attach_to_prompt: bool,
) -> Result<()> {
    let command = command.trim();
    if command.is_empty() {
        app.status = tr!("命令不可為空");
        return Ok(());
    }
    let Some(session) = app.selected_id() else {
        app.status = tr!("沒有選取的 session");
        return Ok(());
    };
    send(
        writer,
        &Request::Exec {
            session,
            command: command.to_string(),
            attach_to_prompt,
            caller: None,
        },
    )?;
    app.status = if attach_to_prompt {
        tr!(
            "已送出 Shell 命令 (結果將附加至下一個 prompt)：!! {command}",
            command = command
        )
    } else {
        tr!("已送出 Shell 命令：! {command}", command = command)
    };
    Ok(())
}

/// Split `<target> <body>` for routed bus messages and `:send`.
fn split_bus_send_args(input: &str) -> Option<(&str, &str)> {
    let mut parts = input.splitn(2, char::is_whitespace);
    let target = parts.next()?.trim();
    let body = parts.next()?.trim();
    if target.is_empty() || body.is_empty() {
        return None;
    }
    Some((target, body))
}

/// The project a broadcast or channel message is meant for. The default of a daemon is its own
/// directory, which for one started at boot holds no session. Another host picks its own.
fn broadcast_project(app: &App, to: &Target) -> Option<String> {
    let local = app.active_host == "local" && app.remote_addr.is_none();
    (local && !matches!(to, Target::Direct(_)) && !app.home_project.is_empty())
        .then(|| app.home_project.clone())
}

/// Send a bus chat message using `Target::parse_scoped` so `<project>:<target>` works uniformly.
fn send_bus_message(
    app: &mut App,
    writer: &mut HostRouter,
    target_str: &str,
    body: &str,
) -> Result<()> {
    let (project, to) = Target::parse_scoped(target_str);
    let project = project.or_else(|| broadcast_project(app, &to));
    send(
        writer,
        &Request::BusSend {
            from: None,
            to,
            kind: MsgKind::Chat,
            body: body.to_string(),
            reply_to: None,
            project,
        },
    )?;
    app.status = tr!("已傳送訊息至 {target_str}", target_str = target_str);
    Ok(())
}

/// Determine whether input is an `@peer ...` or `#channel ...` bus message (requires a non-empty target name and not starting with `@existing_file`).
fn is_routed_bus_message(trimmed: &str, root: &std::path::Path) -> bool {
    let Some(first) = trimmed.split_whitespace().next() else {
        return false;
    };
    if let Some(target) = first.strip_prefix('@') {
        !target.is_empty() && !crate::attach::leads_with_file(trimmed, root)
    } else if let Some(ch) = first.strip_prefix('#') {
        !ch.is_empty()
    } else {
        false
    }
}

/// Whether `text` is more than a prompt for the selected session: an agent command, a shell line,
/// or a message to a peer or channel.
pub(crate) fn is_routed(app: &App, text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.starts_with(['/', '!']) || is_routed_bus_message(trimmed, &app.search_root())
}

/// The `@peer` or `#channel` that gets the text in the input box, when it does not go to the
/// selected session.
pub(crate) fn bus_target_of_input(app: &App) -> Option<&str> {
    let trimmed = app.input.trim();
    let (target, _) = split_bus_send_args(trimmed)?;
    is_routed_bus_message(trimmed, &app.search_root()).then_some(target)
}

/// Enqueue a prompt to the selected session (managed by daemon); sends immediately if already idle.
/// Handles only regular prompts (with `@file` attachments); `/command`, `@peer`, and `#channel` are not queued.
pub(crate) fn queue_prompt(app: &mut App, writer: &mut HostRouter, text: &str) -> Result<()> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let routed = trimmed.starts_with('/') || is_routed_bus_message(trimmed, &app.search_root());
    let Some(id) = app.selected_id() else {
        app.status = tr!("沒有選取的 session");
        return Ok(());
    };
    if routed {
        return submit_prompt_or_route(app, writer, text);
    }
    if let Some(s) = app.state.sessions.get(&id).filter(|s| s.over_budget) {
        app.status = match s.limit_hit {
            Some(hit) if hit.kind == ertangle_core::LimitKind::Tokens => {
                tr!("{what}，先用 :budget <數量>M 調高", what = hit.describe())
            }
            _ => tr!("已超過成本上限，先用 :budget <金額> 調高"),
        };
        return Ok(());
    }
    let (body, attachments) = match crate::attach::extract_attachments(trimmed, &app.search_root())
    {
        Ok(r) => r,
        Err(e) => {
            app.status = tr!("附件錯誤：{e}", e = e);
            return Ok(());
        }
    };
    let n_att = attachments.len();
    send(
        writer,
        &Request::Prompt {
            session: id.clone(),
            text: body,
            attachments,
            queue: true,
        },
    )?;
    let idle_and_empty = app
        .state
        .sessions
        .get(&id)
        .is_some_and(|s| s.status == ertangle_core::SessionStatus::Idle)
        && app.state.queues.get(&id).is_none_or(|q| q.is_empty());
    if idle_and_empty {
        app.status = if n_att > 0 {
            tr!("已送出 prompt (含 {n_att} 個附件)", n_att = n_att)
        } else {
            tr!("已送出 prompt")
        };
    } else {
        let q = app.state.queues.entry(id).or_default();
        if q.len() < 20 {
            q.push(trimmed.to_string());
        }
        app.status = tr!("已排隊 (共 {n} 則，閒下來自動送出)", n = q.len());
    }
    Ok(())
}

/// `:queue [text|clear]`, `:unqueue`.
fn queue_command(app: &mut App, writer: &mut HostRouter, rest: &str) -> Result<()> {
    let Some(id) = app.selected_id() else {
        app.status = tr!("沒有選取的 session");
        return Ok(());
    };
    match rest.trim() {
        "" => {
            let items = app.state.queues.get(&id).cloned().unwrap_or_default();
            app.status = if items.is_empty() {
                tr!("排隊為空 (:queue <文字> 排入，或在輸入框按 Alt-Enter)")
            } else {
                let list: Vec<String> = items
                    .iter()
                    .enumerate()
                    .map(|(i, t)| format!("{}.{}", i + 1, t.chars().take(24).collect::<String>()))
                    .collect();
                tr!(
                    "排隊 {n} 則：{list}",
                    n = items.len(),
                    list = list.join(" | ")
                )
            };
            Ok(())
        }
        "clear" => {
            let n = app.state.queues.remove(&id).map_or(0, |q| q.len());
            send(writer, &Request::QueueClear { session: id })?;
            app.status = tr!("已清空 {n} 則排隊 prompt", n = n);
            Ok(())
        }
        text => queue_prompt(app, writer, text),
    }
}

/// `:command` command: `:unqueue`.
fn unqueue(app: &mut App, writer: &mut HostRouter) -> Result<()> {
    let Some(id) = app.selected_id() else {
        return Ok(());
    };
    let has_queue = app.state.queues.get(&id).is_some_and(|q| !q.is_empty());
    if has_queue {
        send(
            writer,
            &Request::QueuePop {
                session: id.clone(),
            },
        )?;
    }
    let popped = {
        let item = app.state.queues.get_mut(&id).and_then(|q| q.pop());
        if app.state.queues.get(&id).is_some_and(|q| q.is_empty()) {
            app.state.queues.remove(&id);
        }
        item
    };
    match popped {
        Some(text) => {
            app.taken_back = Some(text.clone());
            // Restore to input box for easy editing and re-queuing.
            let session = app.selected_id();
            let note = crate::drafts::add(app, session, text);
            app.start_prompt();
            let headline = tr!("已取消最後一則排隊，內容放回輸入框");
            app.status = match note {
                Some(note) => format!("{headline} · {note}"),
                None => headline,
            };
        }
        None => {
            app.status = tr!("沒有排隊中的 prompt");
        }
    }
    Ok(())
}

/// Commands available in the `:` command line: `(name, usage_and_description)` for hints and Tab completion.
pub(crate) const COMMANDS: &[(&str, &str)] = &[
    (
        "spawn",
        ertangle_core::tr_noop!("[agent[:model] prompt]  新增 agent；不帶參數開選擇器"),
    ),
    ("new", ertangle_core::tr_noop!("開選擇器：agent → model → prompt")),
    (
        "playbook",
        ertangle_core::tr_noop!("[名稱 [目標需求]]  啟動多 Agent 團隊範本；不帶參數開選擇器"),
    ),
    (
        "export",
        ertangle_core::tr_noop!("[路徑]  匯出目前 session 樹為 Markdown，寫檔並複製到剪貼簿"),
    ),
    ("help", ertangle_core::tr_noop!("說明面板：所有按鍵與命令")),
    (
        "exec",
        ertangle_core::tr_noop!("<命令>  在選取 session 的工作目錄執行 shell 命令 (亦可在輸入框打 !<命令>)"),
    ),
    (
        "login",
        ertangle_core::tr_noop!("<agent>  暫停 TUI 並執行該 agent 的原生登入流程，結束後更新登入狀態 (僅限本機)"),
    ),
    (
        "shell",
        ertangle_core::tr_noop!("[命令]  暫停 TUI 並開啟 $SHELL (或執行互動式命令)，結束後回到 TUI (僅限本機)"),
    ),
    (
        "interactive",
        ertangle_core::tr_noop!("[命令]  同 :shell：暫停 TUI 執行前景互動式命令 (僅限本機)"),
    ),
    (
        "hosts",
        ertangle_core::tr_noop!("[status|pair|rename|enable|disable|forget]  開啟主機面板；配對與管理其他主機"),
    ),
    ("quota", ertangle_core::tr_noop!("開啟額度面板：已安裝 agent 的各視窗用量與重置時間")),
    (
        "budget",
        ertangle_core::tr_noop!("[session] <金額|token 數>  調高用量上限，例如 10 (美元) 或 30M (token)；不帶參數時處理已達上限的 session"),
    ),
    (
        "handoff",
        ertangle_core::tr_noop!("[agent[:model]] [說明]  把選取 session 的工作交接給另一個 agent"),
    ),
    (
        "resume",
        ertangle_core::tr_noop!("[prompt]  不帶參數開選擇器 (Tab 切換專案範圍)；有 prompt 時接續選取的 session"),
    ),
    ("rename", ertangle_core::tr_noop!("<新名稱>  重新命名選取的 session (亦可用 :label)")),
    (
        "clear",
        ertangle_core::tr_noop!("[force]  重設選取 session 的上下文 (同一個 id、worktree 與任務，agent 以全新對話重啟)"),
    ),
    (
        "model",
        ertangle_core::tr_noop!("[名稱]  切換選取 session 的 model (下一回合起生效)；不帶參數開選擇器"),
    ),
    (
        "effort",
        ertangle_core::tr_noop!("[low|medium|high|xhigh|max]  切換選取 session 的推理強度；不帶參數顯示目前值"),
    ),
    ("settings", ertangle_core::tr_noop!("開啟設定面板：用清單切換預設 model、effort、權限、agent 建立 session 的防呆")),
    (
        "set",
        ertangle_core::tr_noop!("不帶參數開設定面板；[--repo] <agent|permission|model|effort> <值>  直接寫入 config.toml (空值＝刪除)"),
    ),
    ("kill", ertangle_core::tr_noop!("結束選取的 session")),
    ("cancel", ertangle_core::tr_noop!("中斷選取 session 的目前回合")),
    ("sleep", ertangle_core::tr_noop!("休眠選取的 session")),
    ("wake", ertangle_core::tr_noop!("喚醒選取的 session")),
    ("rm", ertangle_core::tr_noop!("[session] [--force]  移除已結束的 session")),
    (
        "clean",
        ertangle_core::tr_noop!(
            "[--force]  清除所有已結束的 session (預設保留未合併或有變更的 worktree)"
        ),
    ),
    ("merge", ertangle_core::tr_noop!("[session] [--dry-run] [--resolve]  合併 worktree 回主工作區")),
    ("diff", ertangle_core::tr_noop!("顯示選取 session 的 diff")),
    (
        "discard",
        ertangle_core::tr_noop!("(Diff 視圖) 退回游標所在的 hunk 或整個檔案；:discard! 直接執行"),
    ),
    ("gc", ertangle_core::tr_noop!("[session]  清理已合併的 worktree")),
    (
        "prune",
        ertangle_core::tr_noop!("封存已結束且已合併 (或沒有 worktree) 的 session；未合併的保留"),
    ),
    ("ended", ertangle_core::tr_noop!("[show|hide]  展開／摺疊側欄的已結束群組")),
    ("worktrees", ertangle_core::tr_noop!("顯示 worktree 清單")),
    ("overview", ertangle_core::tr_noop!("回到 transcript 視圖")),
    (
        "find",
        ertangle_core::tr_noop!("[文字]  在逐字稿或 diff 裡搜尋畫面上顯示的內容 (同 f)"),
    ),
    ("layout", ertangle_core::tr_noop!("[three|two|tabs|auto]  切換版面")),
    (
        "theme",
        ertangle_core::tr_noop!("[name]  顯示或切換 TUI 主題 (設定面板可即時預覽)"),
    ),
    ("raw", ertangle_core::tr_noop!("原始文字／Markdown 切換")),
    ("thoughts", ertangle_core::tr_noop!("顯示／隱藏思考")),
    ("tools", ertangle_core::tr_noop!("展開／摺疊工具呼叫")),
    ("long", ertangle_core::tr_noop!("展開／摺疊長訊息與 shell 輸出")),
    ("scope", ertangle_core::tr_noop!("[here|all]  只看本專案／顯示全部專案 (session、Bus、任務)")),
    (
        "project",
        ertangle_core::tr_noop!("[here|all|browse|open <路徑>]  切換專案範圍或開啟專案 (browse 瀏覽資料夾；open 省略路徑開專案清單)"),
    ),
    (
        "skill",
        ertangle_core::tr_noop!("[install|uninstall|show] [claude|agents|codex] [global]  安裝 ertangle-ade skill"),
    ),
    (
        "notify",
        ertangle_core::tr_noop!("[on|off|test]  開關通知 (回合結束／等待核准／失敗／額度用完)；不帶參數顯示狀態"),
    ),
    (
        "queue",
        ertangle_core::tr_noop!("[文字|clear]  排隊 prompt，session 閒下來自動送；不帶參數列出"),
    ),
    ("unqueue", ertangle_core::tr_noop!("取消最後一則排隊並放回輸入框")),
    (
        "move",
        ertangle_core::tr_noop!("[過濾文字]  把最後一則 prompt 移到另一個 session (送錯時用；輸入中按 Ctrl-T 移動草稿)"),
    ),
    ("sendnow", ertangle_core::tr_noop!("中斷目前回合併立即送出等待中的提示詞")),
    ("web", ertangle_core::tr_noop!("[on|off|status|qr|copy|<addr>]  設定與啟動 Web 版")),
    ("remote", ertangle_core::tr_noop!("顯示 Web 版網址與連線資訊")),
    ("bus", ertangle_core::tr_noop!("顯示／隱藏 Bus 浮層")),
    ("task", ertangle_core::tr_noop!("<標題>  新增任務")),
    ("tasks", ertangle_core::tr_noop!("任務視圖：依狀態分組，Enter 跳到負責人")),
    ("flow", ertangle_core::tr_noop!("流程儀表板：session 節點與訊息流向 (同 F)")),
    (
        "task-status",
        ertangle_core::tr_noop!("<todo|doing|blocked|review|done>  改任務視圖選取任務的狀態"),
    ),
    ("task-delete", ertangle_core::tr_noop!("刪除任務視圖選取的任務")),
    ("broadcast", ertangle_core::tr_noop!("<訊息>  廣播給所有 session")),
    (
        "copy",
        ertangle_core::tr_noop!("[編號]  複製主要區塊；Transcript 可指定第幾則訊息 (預設最新)"),
    ),
    ("quit", ertangle_core::tr_noop!("離開 (保留 daemon)")),
    (
        "stop",
        ertangle_core::tr_noop!("結束本專案所有執行中的 session (不動 daemon 與其他專案)"),
    ),
    (
        "shutdown",
        ertangle_core::tr_noop!("關閉共用 daemon (結束所有專案的 session)並離開；有 session 在跑時需 :shutdown! 確認"),
    ),
    (
        "restart",
        ertangle_core::tr_noop!("重啟共用 daemon (換上新執行檔)；執行中的 session 自動接續，TUI 會自動重連；會中斷 session 時需 :restart! 確認"),
    ),
    (
        "update",
        ertangle_core::tr_noop!("依安裝方式把本機的 ertangle 更新到最新版本 (不會重啟 daemon)"),
    ),
];

/// Give hints based on current input: list matching commands while typing command name; show usage once command name is complete.
pub(crate) fn command_hints(input: &str) -> Vec<(&'static str, &'static str)> {
    let input = input.trim_start().trim_start_matches(['/', ':']);
    let verb = input.split_whitespace().next().unwrap_or("");
    if input.contains(char::is_whitespace) {
        return COMMANDS
            .iter()
            .copied()
            .filter(|(n, _)| *n == verb)
            .collect();
    }
    COMMANDS
        .iter()
        .copied()
        .filter(|(n, _)| n.starts_with(verb))
        .collect()
}

/// Candidates for `:clean`: all ended sessions within the current view scope (project and host filters).
pub(crate) fn clean_candidates(app: &App) -> Vec<String> {
    // Ended sessions count even while the sidebar group is collapsed.
    app.visible_sessions_with(true)
        .into_iter()
        .filter_map(|(host, id)| {
            let state = app.hosts.get(&host).map_or(&app.state, |h| &h.state);
            state
                .sessions
                .get(&id)
                .filter(|s| !s.status.is_live())
                .map(|_| id)
        })
        .collect()
}

pub(crate) fn execute_command(app: &mut App, writer: &mut HostRouter, raw: &str) -> Result<()> {
    // `//name ...`: force-forward to the agent (even if it shares a name with a TUI command).
    if let Some(native) = raw.trim().strip_prefix('/').filter(|r| r.starts_with('/')) {
        let native = native.trim_start_matches('/');
        let mut p = native.splitn(2, char::is_whitespace);
        let verb = p.next().unwrap_or("").to_string();
        let rest = p.next().unwrap_or("").trim().to_string();
        return forward_native(app, writer, &verb, &rest);
    }
    let raw = raw.trim().trim_start_matches('/');
    // `:!<cmd>` / `:!!<cmd>` (case must be preserved, so handle before lowercasing).
    if let Some(result) = route_shell(app, writer, raw) {
        return result;
    }
    let mut parts = raw.splitn(2, char::is_whitespace);
    let verb = parts.next().unwrap_or("").to_ascii_lowercase();
    let rest = parts.next().unwrap_or("").trim();

    match verb.as_str() {
        "exec" | "sh" => exec_shell_command(app, writer, rest)?,
        "login" => crate::passthrough::login_command(app, rest),
        "shell" | "interactive" => crate::passthrough::interactive_command(app, rest),
        "help" | "h" | "?" => crate::help::open_help(app),
        "find" => crate::search::open(app, (!rest.is_empty()).then_some(rest)),
        "quota" => crate::quota::open(app),
        "model" | "effort" => session_config_command(app, writer, &verb, rest)?,
        "settings" => crate::settings::open(app),
        "set" if rest.is_empty() => crate::settings::open(app),
        "set" => set_default_command(app, rest),
        "budget" => {
            let tokens: Vec<&str> = rest.split_whitespace().collect();
            let (target, amount_str) = match tokens.as_slice() {
                [] if crate::menu::start_limit_picker(app) => return Ok(()),
                [amt] => (app.selected_id(), *amt),
                [ses, amt] => (Some((*ses).to_string()), *amt),
                _ => {
                    app.status = tr!("用法：:budget [session] <金額，或 token 數如 30M>");
                    return Ok(());
                }
            };
            let Some(session) = target else {
                app.status = tr!("沒有選取的 session");
                return Ok(());
            };
            // `30M` / `500k` are tokens, a plain number is USD.
            if amount_str.ends_with(['m', 'M', 'k', 'K']) {
                let Some(tokens) = ertangle_core::parse_tokens(amount_str) else {
                    app.status = tr!("無效的 token 數量：{text}", text = amount_str);
                    return Ok(());
                };
                send(writer, &Request::SessionTokenLimit { session, tokens })?;
                app.status = tr!(
                    "已要求將 token 上限設為 {limit}",
                    limit = ertangle_core::human_tokens(tokens)
                );
                return Ok(());
            }
            let clean = amount_str.trim_start_matches('$');
            let Ok(budget_usd) = clean.parse::<f64>() else {
                app.status = tr!("無效的金額：{amount_str}", amount_str = amount_str);
                return Ok(());
            };
            send(
                writer,
                &Request::SessionBudget {
                    session,
                    budget_usd,
                },
            )?;
            app.status = tr!(
                "已設定成本上限為 {limit}",
                limit = ertangle_core::format_usd_limit(budget_usd)
            );
        }
        "handoff" => {
            let Some(src) = app.selected_id() else {
                app.status = tr!("沒有選取的 session");
                return Ok(());
            };
            if rest.is_empty() {
                crate::menu::start_handoff_picker(app);
                return Ok(());
            }
            let mut parts = rest.splitn(2, char::is_whitespace);
            let head = parts.next().unwrap_or("");
            let note = parts
                .next()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let (kind_str, model) = match head.split_once(':') {
                Some((k, m)) if !m.is_empty() => (k, Some(m.to_string())),
                _ => (head, None),
            };
            let Some(kind) = AgentKind::parse(kind_str) else {
                app.status = tr!("未知的 agent：{kind_str}", kind_str = kind_str);
                return Ok(());
            };
            send(
                writer,
                &Request::Handoff {
                    session: src,
                    kind: kind.clone(),
                    model,
                    effort: None,
                    note,
                    role: None,
                    parent: None,
                    force: false,
                },
            )?;
            app.status = tr!("已要求交接給 {kind}", kind = kind);
        }
        "spawn" if rest.is_empty() => crate::menu::start_spawn_picker(app),
        "new" => crate::menu::start_spawn_picker(app),
        "spawn" => {
            // A typed `:spawn <agent> ...` targets the cursor's host, not a stale picker pin.
            app.spawn_host = None;
            app.spawn_cwd = None;
            submit_spawn(app, writer, rest)?
        }
        "playbook" if rest.is_empty() => crate::menu::start_playbook_picker(app),
        "playbook" => {
            let mut parts = rest.splitn(2, char::is_whitespace);
            let name = parts.next().unwrap_or("").to_string();
            let goal = parts.next().unwrap_or("").trim().to_string();
            if goal.is_empty() {
                app.open_command_line(format!("playbook {name} "));
                app.status = tr!("輸入目標需求後按 Enter 啟動 playbook {name}", name = name);
            } else {
                launch_playbook(app, writer, &name, &goal)?;
            }
        }
        "export" => export_session(app, (!rest.is_empty()).then_some(rest)),
        "kill" => {
            if let Some(id) = app.selected_id() {
                send(writer, &Request::Kill { session: id })?;
                app.status = tr!("已送出結束");
            }
        }
        "resume" => {
            resume_command(app, writer, rest)?;
        }
        "rename" | "label" => {
            if rest.is_empty() {
                app.status = tr!("用法：:rename <新名稱>");
                return Ok(());
            }
            if let Some(session) = app.selected_id() {
                send(
                    writer,
                    &Request::SessionLabel {
                        session,
                        label: rest.to_string(),
                    },
                )?;
                app.status = tr!("已重新命名為 {label}", label = rest);
            } else {
                app.status = tr!("沒有選取的 session");
            }
        }
        "clear" => {
            if let Some(id) = app.selected_id() {
                let force = rest.trim() == "force";
                send(writer, &Request::Clear { session: id, force })?;
                app.status = tr!("已要求重設上下文");
            } else {
                app.status = tr!("沒有選取的 session");
            }
        }
        "cancel" => {
            if let Some(id) = app.selected_id() {
                send(writer, &Request::Cancel { session: id })?;
                app.status = tr!("已送出中斷");
            }
        }
        "ps" => crate::ps::open(app),
        "hosts" => crate::xhost::run_command(app, writer, rest)?,
        "bg-kill" => {
            let Some(id) = app.selected_id() else {
                app.status = tr!("沒有選取的 session");
                return Ok(());
            };
            if rest.is_empty() {
                app.status = tr!("用法：:bg-kill <PID> (或 :bg-kill --all)");
                return Ok(());
            }
            if rest == "--all" || rest == "-a" || rest == "all" {
                send(
                    writer,
                    &Request::KillBgProc {
                        session: id.clone(),
                        pid: None,
                        force: false,
                    },
                )?;
                app.status = tr!("已要求清理 {session} 底下所有背景處理程序", session = id);
            } else if let Ok(pid) = rest.parse::<u32>() {
                send(
                    writer,
                    &Request::KillBgProc {
                        session: id,
                        pid: Some(pid),
                        force: false,
                    },
                )?;
                app.status = tr!("已請求終止處理程序 PID {pid}", pid = pid);
            } else {
                app.status = tr!("無效的 PID：{rest}", rest = rest);
            }
        }
        "rm" | "remove" => {
            let force = rest.split_whitespace().any(|w| w == "--force" || w == "-f");
            let target = rest
                .split_whitespace()
                .find(|w| !w.starts_with('-'))
                .map(str::to_string)
                .or_else(|| app.selected_id());
            if let Some(session) = target {
                send(writer, &Request::SessionRemove { session, force })?;
            } else {
                app.status = tr!("沒有選取的 session");
            }
        }
        "clean" => {
            // Clean up all ended sessions (including worktrees) in the current view scope; safe mode by default:
            // unmerged or uncommitted worktrees are kept by the daemon unless `--force` is passed.
            let force = rest.split_whitespace().any(|w| w == "--force" || w == "-f");
            let ids = clean_candidates(app);
            if ids.is_empty() {
                app.status = tr!("沒有可清除的已結束 session");
                return Ok(());
            }
            let n = ids.len();
            for session in ids {
                send(writer, &Request::SessionRemove { session, force })?;
            }
            app.status = tr!("已要求清除 {n} 個已結束的 session", n = n);
        }
        "raw" => {
            app.raw_md = !app.raw_md;
            app.md_cache = None;
            app.selection = None;
            app.status = if app.raw_md {
                tr!("逐字稿顯示：原始文字")
            } else {
                tr!("逐字稿顯示：Markdown 渲染")
            };
        }
        "bus" => app.toggle_bus(),
        "grid" => crate::project::toggle_grid(app),
        "merge" => {
            let parsed = parse_merge_args(rest);
            let target = parsed.target.or_else(|| app.selected_id());
            if let Some(s) = target {
                send(
                    writer,
                    &Request::WorktreeMerge {
                        session: s,
                        dry_run: parsed.dry_run,
                        resolve: parsed.resolve,
                        auto_resolve: false,
                        requester: None,
                        strategy: parsed.strategy,
                    },
                )?;
            }
        }
        "diff" => {
            app.view = CenterView::Diff;
            app.selection = None;
            request_selected_diff(app, writer)?;
        }
        "discard" | "discard!" => {
            let force = verb == "discard!"
                || rest == "!"
                || rest.split_whitespace().any(|w| w == "--force" || w == "-f");
            discard_diff(app, writer, force)?;
        }
        "transcript" | "overview" => {
            app.view = CenterView::Transcript;
            app.selection = None;
        }
        "worktrees" | "wt" => {
            app.view = CenterView::Worktrees;
            app.selection = None;
            send(writer, &Request::WorktreeList)?;
        }
        "tasks" => {
            app.view = CenterView::Tasks;
            app.selection = None;
        }
        "flow" => crate::app::toggle_flow(app),
        "task-status" => crate::tasks::set_selected_status(app, writer, rest)?,
        "task-delete" => crate::tasks::delete_selected_task(app, writer)?,
        "thoughts" | "think" => toggle_thoughts(app),
        "tools" => toggle_tools(app),
        "long" | "expand" => toggle_long(app),
        "skill" => skill_command(app, rest)?,
        "scope" => match rest {
            "here" | "this" => toggle_scope(app, Some(true)),
            "all" => toggle_scope(app, Some(false)),
            "" => toggle_scope(app, None),
            _ => app.status = tr!("用法：:scope [here|all]"),
        },
        "project" => project_command(app, rest)?,
        "notify" => match rest {
            "on" | "off" => {
                app.notify.enabled = rest == "on";
                app.status = app.notify.describe();
            }
            "" => app.status = app.notify.describe(),
            "test" => {
                app.notify.pending.push(crate::notify::Notice {
                    kind: crate::notify::NoticeKind::Done,
                    session: app.selected_id().unwrap_or_default(),
                    label: "ertangle".into(),
                    text: tr!("ertangle：測試通知"),
                });
                app.status = tr!("已送出測試通知；{state}", state = app.notify.describe());
            }
            _ => app.status = tr!("用法：:notify [on|off|test]"),
        },
        "queue" => queue_command(app, writer, rest)?,
        "unqueue" => unqueue(app, writer)?,
        "move" => crate::redirect::start(app, rest),
        "sendnow" => {
            let Some(id) = app.selected_id() else {
                app.status = tr!("請先選取一個 session");
                return Ok(());
            };
            send(writer, &Request::SendNow { session: id })?;
            app.status = tr!("已要求立即送出等待中的提示詞");
        }
        "remote" | "web" => {
            let cmd_arg = rest.trim();
            let config_p = crate::paths::config_dir().join("config.toml");
            let cfg = ertangle_daemon::config::Config::load_file(&config_p);
            if cmd_arg == "off" {
                send(
                    writer,
                    &Request::WebControl {
                        enabled: Some(false),
                        addr: None,
                    },
                )?;
                // Update config file; keep current state on failure.
                let _ = ertangle_daemon::config::Config::set_toml(
                    &config_p,
                    &["web"],
                    "enabled",
                    Some(ertangle_daemon::config::TomlValue::Boolean(false)),
                );
                // Reset addr setting.
                let _ =
                    ertangle_daemon::config::Config::set_toml(&config_p, &["web"], "addr", None);
                app.status = tr!("已關閉 Web 版並儲存至設定檔");
                return Ok(());
            }

            let is_start = cmd_arg == "on"
                || cmd_arg.starts_with("on ")
                || (!cmd_arg.is_empty()
                    && !matches!(cmd_arg, "qr" | "show" | "status" | "copy" | "url"));

            if is_start {
                let spec = if cmd_arg == "on" {
                    ""
                } else if let Some(s) = cmd_arg.strip_prefix("on ") {
                    s.trim()
                } else {
                    cmd_arg
                };
                let addr = if spec.is_empty() {
                    cfg.web.resolved_addr()
                } else {
                    spec.to_string()
                };
                send(
                    writer,
                    &Request::WebControl {
                        enabled: Some(true),
                        addr: Some(addr.clone()),
                    },
                )?;
                // Update config file; keep current state on failure.
                let _ = ertangle_daemon::config::Config::set_toml(
                    &config_p,
                    &["web"],
                    "enabled",
                    Some(ertangle_daemon::config::TomlValue::Boolean(true)),
                );
                if let Ok(port) = addr.parse::<u16>() {
                    // Update port setting.
                    let _ = ertangle_daemon::config::Config::set_toml(
                        &config_p,
                        &["web"],
                        "port",
                        Some(ertangle_daemon::config::TomlValue::Integer(port as i64)),
                    );
                } else {
                    // Update addr setting.
                    let _ = ertangle_daemon::config::Config::set_toml(
                        &config_p,
                        &["web"],
                        "addr",
                        Some(ertangle_daemon::config::TomlValue::String(addr)),
                    );
                }
                app.status = tr!("正在啟動 Web 版…");
                return Ok(());
            }

            // The daemon issues the one-time link; `on_web_pair_link` handles the answer.
            let project =
                (app.scope_here && !app.home_project.is_empty()).then(|| app.home_project.clone());
            app.web_pair = Some(PendingWebPair {
                copy_only: matches!(cmd_arg, "copy" | "url"),
                refresh: false,
                project,
            });
            send(writer, &Request::WebPairLink)?;
        }
        "host" => {
            let target = rest.trim();
            if target.is_empty() || target == "all" || target == "*" {
                app.host_filter = None;
                app.status = tr!("主機篩選：全部主機");
            } else if app.hosts.contains_key(target) {
                app.host_filter = Some(target.to_string());
                app.status = tr!("主機篩選：{target}", target = target);
            } else {
                let avail = app.hosts.keys().cloned().collect::<Vec<_>>().join(", ");
                bail!(
                    "{}",
                    tr!(
                        "未知的主機：{target}，可用主機：{avail}",
                        target = target,
                        avail = avail
                    )
                );
            }
            app.clamp_selection();
            writer.set_active(&app.active_host);
        }
        "layout" => {
            if rest.is_empty() {
                app.cycle_layout();
            } else if rest.trim().eq_ignore_ascii_case("auto") {
                app.set_layout_auto();
            } else if let Some(mode) = LayoutMode::parse(rest) {
                app.set_layout(mode);
            } else {
                app.status = tr!("用法：/layout three|two|tabs|auto");
            }
        }
        "theme" => theme_command(app, rest),
        "prune" => {
            let project = app.scope_here.then(|| app.home_project.clone());
            send(writer, &Request::Prune { project })?;
        }
        "ended" => match rest {
            "show" => toggle_ended(app, Some(true)),
            "hide" => toggle_ended(app, Some(false)),
            "" => toggle_ended(app, None),
            _ => app.status = tr!("用法：:ended [show|hide]"),
        },
        "gc" => {
            let session = if rest.is_empty() {
                None
            } else {
                Some(rest.to_string())
            };
            send(
                writer,
                &Request::WorktreeGc {
                    session,
                    force: false,
                },
            )?;
        }
        "sleep" => {
            if let Some(id) = app.selected_id() {
                send(writer, &Request::Sleep { session: id })?;
            }
        }
        "wake" => {
            if let Some(id) = app.selected_id() {
                send(writer, &Request::Wake { session: id })?;
            }
        }
        "task" if rest.is_empty() || rest.eq_ignore_ascii_case("list") => {
            app.view = CenterView::Tasks;
            app.selection = None;
        }
        "task" => {
            send(
                writer,
                &Request::TaskCreate {
                    title: rest.to_string(),
                    detail: String::new(),
                    assignee: None,
                    created_by: None,
                    depends_on: Vec::new(),
                    project_root: Some(app.home_project.clone()),
                    contract: None,
                },
            )?;
        }
        "send" if !rest.is_empty() => {
            if let Some((target_str, body)) = split_bus_send_args(rest) {
                send_bus_message(app, writer, target_str, body)?;
            }
        }
        "broadcast" if !rest.is_empty() => {
            send(
                writer,
                &Request::BusSend {
                    from: None,
                    to: Target::Broadcast,
                    kind: MsgKind::Chat,
                    body: rest.to_string(),
                    reply_to: None,
                    project: broadcast_project(app, &Target::Broadcast),
                },
            )?;
        }
        "copy" | "yank" => {
            let msg = if rest.is_empty() {
                None
            } else {
                match rest.trim().parse::<usize>() {
                    Ok(n) => Some(n),
                    Err(_) => {
                        app.status = tr!("用法：copy [訊息編號]",);
                        return Ok(());
                    }
                }
            };
            copy_main_pane(app, msg);
        }
        "shutdown" | "shutdown!" => {
            // The daemon is shared across all projects: shutting it down kills agents in every project. Confirm if any are running.
            let live: Vec<&ertangle_core::Session> = app.state.live_sessions().collect();
            let others = live
                .iter()
                .filter(|s| s.project_root() != app.home_project)
                .count();
            if verb == "shutdown" && !live.is_empty() {
                app.status = tr!(
                    "shutdown 會關掉共用的 daemon，結束 {n} 個執行中的 session (其他專案 {others} 個)。確定請輸入 :shutdown!；只想結束本專案請用 :stop；只離開 TUI 用 :quit",
                    n = live.len(),
                    others = others
                );
            } else {
                send(writer, &Request::Shutdown)?;
                app.should_quit = true;
            }
        }
        "update" => app.status = app.upgrader.start(),
        "restart" | "restart!" => {
            // Restarting interrupts running turns across all projects (new daemon auto-resumes). Confirm if any are running.
            let live = app.state.interrupted_by_restart().count();
            if verb == "restart" && live > 0 {
                app.status = tr!(
                    "restart 會重啟共用的 daemon，中斷 {n} 個 session (可接續的會自動接續)。確定請輸入 :restart!",
                    n = live
                );
            } else {
                let local =
                    writer.target_host(&Request::Restart) == "local" && app.remote_addr.is_none();
                send(writer, &Request::Restart)?;
                app.restart_issued = local;
                app.status = tr!("已要求 daemon 重啟，等待重連…");
            }
        }
        "stop" => {
            // Kill only running sessions in this project; leave the daemon and other projects untouched.
            let ids: Vec<String> = app
                .state
                .live_sessions()
                .filter(|s| s.project_root() == app.home_project)
                .map(|s| s.id.clone())
                .collect();
            for id in &ids {
                send(
                    writer,
                    &Request::Kill {
                        session: id.clone(),
                    },
                )?;
            }
            app.status = tr!("已要求結束本專案 {n} 個執行中的 session", n = ids.len());
        }
        "q" | "quit" => {
            app.should_quit = true;
        }
        other => unknown_command(app, other),
    }
    Ok(())
}

/// `:name` that ertangle does not know: nothing is sent; point to `/name` when the agent reported it.
fn unknown_command(app: &mut App, verb: &str) {
    if verb.is_empty() {
        return;
    }
    app.status =
        if selected_agent_commands(app).is_some_and(|(_, cmds)| cmds.iter().any(|c| c == verb)) {
            tr!(
                "未知的命令：{verb} (這是 agent 的指令，請用 /{verb})",
                verb = verb
            )
        } else {
            tr!("未知的命令：{verb}", verb = verb)
        };
}

/// Whether `verb` names an ertangle command (the `:` side).
fn is_ertangle_command(verb: &str) -> bool {
    COMMANDS.iter().any(|(n, _)| *n == verb)
}

/// The selected session's agent name and its reported slash commands (without `/`).
fn selected_agent_commands(app: &App) -> Option<(&str, &[String])> {
    let id = app.selected_id()?;
    let s = app.state.sessions.get(&id)?;
    Some((s.kind.id(), s.slash_commands.as_slice()))
}

/// Run the `/` side: the text is an agent slash command for the selected session.
/// A name the agent reported goes to the agent even when ertangle has the same command;
/// a name that only ertangle knows sends nothing and points to `:name`. `//name` forwards unconditionally.
pub(crate) fn execute_slash(app: &mut App, writer: &mut HostRouter, raw: &str) -> Result<()> {
    let raw = raw.trim();
    let forced = raw.starts_with("//");
    let body = raw.trim_start_matches('/');
    let mut parts = body.splitn(2, char::is_whitespace);
    let verb = parts.next().unwrap_or("").to_string();
    let rest = parts.next().unwrap_or("").trim().to_string();
    if verb.is_empty() {
        return Ok(());
    }
    let reported = selected_agent_commands(app).is_some_and(|(_, cmds)| cmds.contains(&verb));
    if !forced && !reported && is_ertangle_command(&verb) {
        app.status = tr!(
            "/{verb} 是 ertangle 命令，沒有送給 agent；請用 :{verb}",
            verb = verb
        );
        return Ok(());
    }
    forward_native(app, writer, &verb, &rest)
}

/// Status text when `/` opens the input box.
pub(crate) fn slash_line_status(app: &App) -> String {
    match selected_agent_commands(app) {
        None => tr!("沒有選取的 session，/ 指令會送給選取的 session"),
        // The list names the agent, and a status would hide its keys.
        Some(_) => String::new(),
    }
}

/// Title of the hint box for agent commands, naming the agent.
pub(crate) fn slash_line_title(app: &App) -> String {
    match selected_agent_commands(app) {
        Some((agent, _)) => tr!(" {agent} 指令 ", agent = agent),
        None => tr!(" agent 指令 "),
    }
}

fn project_command(app: &mut App, rest: &str) -> Result<()> {
    let rest = rest.trim();
    if rest.is_empty() {
        toggle_scope(app, None);
    } else if rest == "here" || rest == "this" {
        toggle_scope(app, Some(true));
    } else if rest == "all" {
        toggle_scope(app, Some(false));
    } else if let Some(path_arg) = rest
        .strip_prefix("open")
        .or_else(|| rest.strip_prefix("set"))
    {
        let path_str = path_arg.trim();
        if path_str.is_empty() {
            crate::menu::start_project_picker(app);
        } else if app.active_host != "local" {
            app.status = tr!("開啟資料夾路徑僅支援本機主機");
        } else if let Err(err) = app.set_active_project(&crate::menu::expand_tilde_path(path_str)) {
            app.status = err;
        }
    } else if rest == "browse" || rest == "folder" {
        if app.active_host != "local" {
            app.status = tr!("瀏覽資料夾僅支援本機主機");
        } else {
            crate::menu::start_folder_browser(app);
        }
    } else if rest == "pick" || rest == "select" || rest == "list" {
        crate::menu::start_project_picker(app);
    } else {
        app.status = tr!("用法：:project [here|all|browse|open <路徑>]");
    }
    Ok(())
}

/// Handle `:resume`: with no args (or `--list`), open the resume picker;
/// with args, if the first word matches an ended or archived session id/label/native_id, target that session and send the rest as prompt.
fn resume_command(app: &mut App, writer: &mut HostRouter, rest: &str) -> Result<()> {
    let rest = rest.trim();
    if rest.is_empty() || rest == "--list" || rest == "-l" || rest == "--pick" {
        crate::menu::start_resume_picker(app);
        return Ok(());
    }
    let resolve_known = |token: &str| -> Option<String> {
        for h in app.hosts.values() {
            if let Some((s, is_arch)) = h.state.resolve_resumable_session(token) {
                if is_arch || !s.status.is_live() {
                    return Some(s.id);
                }
            }
        }
        if let Some((s, is_arch)) = app.state.resolve_resumable_session(token) {
            if is_arch || !s.status.is_live() {
                return Some(s.id);
            }
        }
        None
    };
    let mut parts = rest.splitn(2, char::is_whitespace);
    let first = parts.next().unwrap_or("");
    let after = parts
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let (target, prompt) = if let Some(sid) = resolve_known(first) {
        (Some(sid), after)
    } else if first.starts_with("ses_") {
        (Some(first.to_string()), after)
    } else {
        (app.selected_id(), Some(rest.to_string()))
    };
    if let Some(session) = target {
        app.select_or_pend(&session);
        send(writer, &Request::Resume { session, prompt })?;
        app.status = tr!("已要求接續");
    } else {
        app.status = tr!("沒有選取的 session");
    }
    Ok(())
}

/// Send an agent-native slash command verbatim to the selected session, warning when the agent did not report it.
fn forward_native(app: &mut App, writer: &mut HostRouter, verb: &str, rest: &str) -> Result<()> {
    let Some(id) = app.selected_id() else {
        app.status = tr!("未知的命令：/{verb} (沒有選取的 session)", verb = verb);
        return Ok(());
    };
    let known = app
        .state
        .sessions
        .get(&id)
        .map(|s| s.slash_commands.iter().any(|c| c == verb));
    let text = if rest.is_empty() {
        format!("/{verb}")
    } else {
        format!("/{verb} {rest}")
    };
    send(
        writer,
        &Request::Prompt {
            session: id,
            text,
            attachments: vec![],
            queue: false,
        },
    )?;
    app.status = match known {
        Some(false) => tr!(
            "agent 沒有回報 /{verb} 這個指令，可能被當成一般文字",
            verb = verb
        ),
        _ => tr!("已送出 /{verb}", verb = verb),
    };
    Ok(())
}

/// Command-line hints for the active side: ertangle commands (and argument candidates) on `:`,
/// the selected agent's slash commands in prompt input starting with `/`.
pub(crate) fn line_hints(app: &App) -> Vec<(String, String)> {
    if app.on_slash_side() {
        return agent_hints(app);
    }
    // Command name complete: replace usage line with argument candidates (usage remains in `:help`).
    if let Some((_, cands)) = arg_candidates(app, &app.input) {
        if !cands.is_empty() {
            return cands;
        }
    }
    command_hints(&app.input)
        .into_iter()
        .map(|(n, d)| (n.to_string(), ertangle_core::tr_dyn!(d)))
        .collect()
}

/// `/` side hints: the selected agent's reported commands matching the typed name.
/// With no session or no reported commands, one line with an empty name says so.
fn agent_hints(app: &App) -> Vec<(String, String)> {
    let input = app.input.trim_start().trim_start_matches('/');
    if input.contains(char::is_whitespace) {
        return Vec::new();
    }
    let Some((agent, cmds)) = selected_agent_commands(app) else {
        return vec![(String::new(), tr!("沒有選取的 session"))];
    };
    if cmds.is_empty() {
        return vec![(
            String::new(),
            tr!("{agent} 沒有回報任何指令", agent = agent),
        )];
    }
    // A recalled entry is walked through with the arrows, so no list opens over it.
    if app.prompt_history.is_recalled(&app.input) {
        return Vec::new();
    }
    let described = app
        .selected_id()
        .and_then(|id| app.state.sessions.get(&id))
        .map_or(&[][..], |s| s.command_info.as_slice());
    matching_commands(cmds, input)
        .into_iter()
        .map(|c| (c.clone(), command_text(described, c)))
        .collect()
}

/// The argument hint and description of `name`, empty when the agent gave none.
fn command_text(described: &[ertangle_core::CommandInfo], name: &str) -> String {
    let Some(info) = described.iter().find(|i| i.name == name) else {
        return String::new();
    };
    [info.hint.as_str(), info.description.as_str()]
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("  ")
}

/// Commands matching `typed`, ignoring case: the exact name, then names that start with it, then
/// names that contain it.
fn matching_commands<'a>(cmds: &'a [String], typed: &str) -> Vec<&'a String> {
    let needle = typed.to_lowercase();
    let mut matches: Vec<(u8, &String)> = cmds
        .iter()
        .filter_map(|c| {
            let name = c.to_lowercase();
            let rank = if c == typed {
                0
            } else if name.starts_with(&needle) {
                1
            } else if name.contains(&needle) {
                2
            } else {
                return None;
            };
            Some((rank, c))
        })
        .collect();
    // Stable, so the agent's order holds within a rank.
    matches.sort_by_key(|(rank, _)| *rank);
    matches.into_iter().map(|(_, c)| c).collect()
}

/// The name typed after a single `/`; `//name` and typed arguments have no list.
pub(crate) fn slash_name(app: &App) -> Option<&str> {
    let name = app.input.trim_start().strip_prefix('/')?;
    (app.on_slash_side() && !name.starts_with('/') && !name.contains(char::is_whitespace))
        .then_some(name)
}

/// The open list of agent commands the keyboard picks from.
pub(crate) struct SlashList {
    pub(crate) names: Vec<String>,
    pub(crate) selected: usize,
    /// Whether `Enter` sends the text: it is a reported command and no other row was chosen.
    pub(crate) sends: bool,
}

/// `None` when there is nothing to pick.
pub(crate) fn slash_list(app: &App) -> Option<SlashList> {
    let typed = slash_name(app)?;
    let (_, cmds) = selected_agent_commands(app)?;
    if app.prompt_history.is_recalled(&app.input) {
        return None;
    }
    let names: Vec<String> = matching_commands(cmds, typed)
        .into_iter()
        .cloned()
        .collect();
    let last = names.len().checked_sub(1)?;
    let moved = app
        .slash_sel
        .as_ref()
        .filter(|(name, _)| name == typed)
        .map(|(_, row)| (*row).min(last));
    Some(SlashList {
        sends: moved.is_none() && cmds.iter().any(|c| c == typed),
        selected: moved.unwrap_or(0),
        names,
    })
}

/// Check whether the agent executable exists in PATH (pre-spawn check to avoid leaving a half-created team).
fn agent_available(kind: &AgentKind) -> bool {
    let (bin, _) = kind.pty_command();
    if bin.contains('/') {
        return std::path::Path::new(bin).is_file();
    }
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(bin).is_file()))
}

/// Expand and spawn a multi-agent team. The lead session is spawned first, and other members use the lead's label as `parent`
/// (the daemon processes requests in order, so the label is resolvable before child sessions are spawned).
pub(crate) fn launch_playbook(
    app: &mut App,
    writer: &mut HostRouter,
    name: &str,
    goal: &str,
) -> Result<()> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let cfg = ertangle_daemon::config::Config::load(&crate::paths::config_dir(), &cwd);
    let Ok(mut spawns) = cfg.playbook_spawns(name, goal) else {
        app.status = tr!("未知的 playbook：{name}", name = name);
        return Ok(());
    };
    if spawns.is_empty() {
        app.status = tr!("playbook {name} 沒有成員", name = name);
        return Ok(());
    }
    for kind in spawns.iter().filter_map(|req| req.kind.as_ref()) {
        if !agent_available(kind) {
            app.status = tr!(
                "agent {kind} 未安裝；無法啟動 playbook {name}",
                kind = kind.id(),
                name = name
            );
            return Ok(());
        }
    }
    let main_label = spawns
        .first()
        .and_then(|req| req.label.clone())
        .unwrap_or_default();
    let target_host = writer.active_host.clone();
    let default_kind = cfg.defaults.agent.as_deref().and_then(AgentKind::parse);
    let count = spawns.len();
    for (i, mut req) in spawns.drain(..).enumerate() {
        if i > 0 {
            req.parent = Some(main_label.clone());
        }
        let main_kind = req.kind.clone().or_else(|| default_kind.clone());
        send(writer, &Request::Spawn(req))?;
        if i == 0 {
            app.pending_spawn = Some(crate::app::PendingSpawn::new(
                target_host.clone(),
                main_kind,
            ));
        }
    }
    app.status = tr!(
        "已從 playbook {name} 啟動 {count} 個 session",
        name = name,
        count = count
    );
    Ok(())
}

/// `:export [path]`: export the currently selected session tree to Markdown, write to file, and copy to clipboard via OSC 52.
pub(crate) fn export_session(app: &mut App, path: Option<&str>) {
    let Some(id) = app.selected_id() else {
        app.status = tr!("沒有選取的 session");
        return;
    };
    let diff = if app.view == CenterView::Diff
        && app.diff_session.as_deref() == Some(id.as_str())
        && !app.diff_raw_lines.is_empty()
    {
        Some(app.diff_raw_lines.join("\n"))
    } else {
        None
    };
    let md = match app.state.export_markdown(&id, true, diff.as_deref()) {
        Ok(md) => md,
        Err(e) => {
            app.status = e;
            return;
        }
    };
    let target = match path {
        Some(p) if !p.trim().is_empty() => std::path::PathBuf::from(p.trim()),
        _ => {
            let label = app
                .state
                .sessions
                .get(&id)
                .map(|s| {
                    s.label
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                                c
                            } else {
                                '-'
                            }
                        })
                        .collect::<String>()
                })
                .unwrap_or_else(|| "session".to_string());
            let ts = ertangle_core::now_millis() / 1000;
            std::path::Path::new(".ertangle")
                .join("exports")
                .join(format!("{label}-{ts}.md"))
        }
    };
    if let Some(parent) = target.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            app.status = tr!("建立匯出目錄失敗：{e}", e = e);
            return;
        }
    }
    if let Err(e) = std::fs::write(&target, &md) {
        app.status = tr!("寫入匯出檔失敗：{e}", e = e);
        return;
    }
    let path = target.display().to_string();
    match crate::clipboard::write_clipboard(&md) {
        Ok(backend) => {
            app.status = tr!(
                "已匯出至 {path} 並複製到剪貼簿 ({backend})",
                path = path,
                backend = backend
            );
        }
        Err(e) => {
            app.status = tr!("已匯出至 {path} (剪貼簿失敗：{e})", path = path, e = e);
        }
    }
}

pub(crate) fn execute_jump(app: &mut App, writer: &mut HostRouter, query: &str) -> Result<()> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Ok(());
    }
    let sessions = app.state.sessions_sorted();
    if let Some((idx, s)) = sessions.iter().enumerate().find(|(_, s)| {
        s.label.to_ascii_lowercase().contains(&q)
            || s.display_name().to_ascii_lowercase().contains(&q)
            || s.id.to_ascii_lowercase().contains(&q)
            || s.kind.id().to_ascii_lowercase().contains(&q)
            || s.branch
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase()
                .contains(&q)
    }) {
        app.selected = idx;
        app.status = tr!(
            "已跳轉至 {label} ({id})",
            label = s.name_with_label(),
            id = s.id
        );
        if app.view == CenterView::Diff {
            request_selected_diff(app, writer)?;
        }
    } else {
        app.status = tr!("找不到符合 `{query}` 的 session", query = query);
    }
    Ok(())
}

fn extract_named_flag(text: &str, flag: &str) -> (Option<String>, String) {
    for (idx, _) in text.match_indices(flag) {
        let before_ok = idx == 0 || text[..idx].ends_with(char::is_whitespace);
        let after_idx = idx + flag.len();
        let after_ok =
            after_idx == text.len() || text[after_idx..].starts_with(char::is_whitespace);
        if before_ok && after_ok {
            let after = &text[after_idx..];
            let mut parts = after.split_whitespace();
            if let Some(val) = parts.next() {
                let before = &text[..idx];
                if let Some(val_start) = after.find(val) {
                    let remainder = &after[val_start + val.len()..];
                    let rest_text = format!("{}{}", before, remainder).trim().to_string();
                    return (Some(val.to_string()), rest_text);
                }
            }
        }
    }
    (None, text.to_string())
}

pub(crate) fn submit_spawn(app: &mut App, writer: &mut HostRouter, text: &str) -> Result<()> {
    // Support specifying host: --host <name>
    let (target_host, clean_text) = if let Some(idx) = text.find("--host") {
        let after = &text[idx + "--host".len()..];
        let mut parts = after.split_whitespace();
        if let Some(h) = parts.next() {
            let before = &text[..idx];
            let remainder = parts.collect::<Vec<_>>().join(" ");
            let rest_text = format!("{} {}", before.trim(), remainder.trim())
                .trim()
                .to_string();
            (Some(h.to_string()), rest_text)
        } else {
            (None, text.to_string())
        }
    } else {
        (None, text.to_string())
    };
    let target_host = target_host
        .or_else(|| app.spawn_host.clone())
        .unwrap_or_else(|| writer.active_host.clone());
    writer.set_active(&target_host);
    // `--cwd <path>` overrides the working directory (e.g. a path on a remote host).
    let (explicit_cwd, clean_text) = extract_named_flag(&clean_text, "--cwd");
    // Support specifying role: --role <role> or -r <role>
    let (target_role, clean_text) = {
        let (r, t) = extract_named_flag(&clean_text, "--role");
        if r.is_some() {
            (r, t)
        } else {
            extract_named_flag(&clean_text, "-r")
        }
    };
    let role = match target_role {
        Some(r) => Role::parse(&r),
        None => app.spawn_role.clone(),
    };
    let text = clean_text.as_str();
    // When agent/model was chosen via picker, the input box content is the prompt itself;
    // otherwise keep legacy `<agent[:model]> <prompt>` format (`:spawn claude:opus ...`).
    let (kind, model, prompt) = if let Some((kind, model)) = app.spawn_target.clone() {
        (kind, model, Some(text.trim().to_string()))
    } else {
        let mut parts = text.splitn(2, char::is_whitespace);
        let head = parts.next().unwrap_or("");
        let (kind_str, model) = match head.split_once(':') {
            Some((k, m)) if !m.is_empty() => (k, Some(m.to_string())),
            _ => (head, None),
        };
        let prompt = parts.next().map(|s| s.trim().to_string());
        let Some(kind) = AgentKind::parse(kind_str) else {
            app.status = tr!(
                "未知的 agent：{kind_str} (opencode/claude/codex/antigravity/copilot)",
                kind_str = kind_str
            );
            return Ok(());
        };
        (kind, model, prompt)
    };
    let prompt = prompt.filter(|p| !p.is_empty());
    let root = app.search_root();
    let (prompt, mut attachments) = match prompt
        .as_deref()
        .map(|p| crate::attach::extract_attachments(p, &root))
    {
        Some(Ok((body, atts))) => (Some(body), atts),
        Some(Err(e)) => {
            app.status = tr!("附件錯誤：{e}", e = e);
            app.mode = Mode::Spawn;
            app.input = text.to_string();
            app.input_cursor = app.input.chars().count();
            return Ok(());
        }
        None => (None, Vec::new()),
    };
    attachments.extend(std::mem::take(&mut app.pending_spawn_attachments));
    // `bypass` requires pressing Enter again to confirm.
    if app.spawn_permission == Some(PermissionPolicy::Bypass) && !app.spawn_bypass_armed {
        app.spawn_bypass_armed = true;
        app.mode = Mode::Spawn;
        app.input = text.to_string();
        app.input_cursor = app.input.chars().count();
        app.status = tr!("⚠ bypass 會跳過所有權限檢查；再按一次 Enter 確認");
        return Ok(());
    }
    app.spawn_target = None;
    app.spawn_host = None;
    let spawn_cwd = app.spawn_cwd.take();
    let effort = app.spawn_effort.take();
    app.spawn_variants.clear();
    send(
        writer,
        &Request::Spawn(SpawnRequest {
            kind: Some(kind.clone()),
            cwd: explicit_cwd
                .or(spawn_cwd)
                .or_else(|| app.spawn_cwd_for(&target_host)),
            label: None,
            role: Some(role),
            prompt,
            worktree: app.spawn_worktree,
            transport: Transport::Auto,
            permission: app.spawn_permission,
            parent: None,
            model,
            effort,
            attachments,
            inherit_from: None,
            scratch: false,
            args: vec![],
            budget_usd: None,
            channels: vec![],
            project: None,
        }),
    )?;
    app.pending_spawn = Some(crate::app::PendingSpawn::new(
        target_host,
        Some(kind.clone()),
    ));
    app.status = tr!("已要求啟動 {kind}", kind = kind);
    Ok(())
}

/// In Diff view, discard the hunk or whole file at the current cursor (`force = false` requires a second confirmation).
pub(crate) fn discard_diff(app: &mut App, writer: &mut HostRouter, force: bool) -> Result<()> {
    if app.view != CenterView::Diff {
        app.status = tr!("請先切換到 Diff 視圖再執行退回");
        return Ok(());
    }
    let Some(session) = app.selected_id() else {
        app.status = tr!("沒有選取的 session");
        return Ok(());
    };
    let Some((file, patch)) = crate::diff::extract_current_hunk_patch(app) else {
        app.status = tr!("目前位置沒有可退回的變更");
        return Ok(());
    };
    let target = (session.clone(), file.clone(), patch.clone());
    if force || app.diff_discard_armed.as_ref() == Some(&target) {
        app.diff_discard_armed = None;
        send(
            writer,
            &Request::WorktreeDiscard {
                session,
                file,
                patch,
            },
        )?;
    } else {
        app.diff_discard_armed = Some(target);
        app.status = if patch.is_some() {
            tr!(
                "⚠ 將退回 {file} 的目前 hunk；再按一次 X 或輸入 :discard! 確認",
                file = file
            )
        } else {
            tr!(
                "⚠ 將還原整個檔案 {file} 的變更；再按一次 X 或輸入 :discard! 確認",
                file = file
            )
        };
    }
    Ok(())
}

pub(crate) fn respond_permission(
    app: &mut App,
    writer: &mut HostRouter,
    decision: Decision,
) -> Result<()> {
    let Some(id) = app.selected_id() else {
        return Ok(());
    };
    let Some(req) = app.selected_permission() else {
        app.status = tr!("此 session 沒有待核准請求");
        return Ok(());
    };
    // A request that just arrived is drawn first: nobody meant to answer it yet.
    if app.approval.req != req {
        app.status = tr!("有新的核准請求，請先確認內容再回覆");
        return Ok(());
    }
    let remembered = app
        .state
        .pending_permissions
        .get(&req)
        .is_some_and(|p| !p.once_only && p.risks.iter().all(|r| r.exact));
    send(
        writer,
        &Request::Permission {
            session: id,
            req,
            decision,
        },
    )?;
    app.status = match decision {
        Decision::AllowAlways if remembered => tr!("已允許，這個 session 內的相同操作不再詢問"),
        Decision::Allow | Decision::AllowAlways => tr!("已允許"),
        Decision::Deny => tr!("已拒絕"),
    };
    Ok(())
}

/// `:model [name]`, `:effort [level]`: switch at runtime for the selected session; displays current value if no args.
fn session_config_command(
    app: &mut App,
    writer: &mut HostRouter,
    verb: &str,
    rest: &str,
) -> Result<()> {
    if verb == "model" && rest.is_empty() {
        crate::menu::start_model_picker(app);
        return Ok(());
    }
    let Some(id) = app.selected_id() else {
        app.status = tr!("沒有選取的 session");
        return Ok(());
    };
    let Some(sess) = app.state.sessions.get(&id).cloned() else {
        return Ok(());
    };
    // `:model` with no args already opened the picker above; only `:effort` reaches here.
    if rest.is_empty() {
        app.status = tr!(
            "effort：{current}　可選：{choices}",
            current = sess.effort.clone().unwrap_or_else(|| tr!("(預設)")),
            choices = ertangle_adapter::EFFORT_LEVELS.join(", ")
        );
        return Ok(());
    }
    let value = rest.to_string();
    let (model, effort) = if verb == "model" {
        (Some(value.clone()), None)
    } else {
        (None, Some(value.clone()))
    };
    send(
        writer,
        &Request::SessionConfig {
            session: id,
            model,
            effort,
        },
    )?;
    app.status = tr!(
        "切換 {verb} → {value} (下一回合起生效)",
        verb = verb,
        value = value
    );
    Ok(())
}

/// Whether `[defaults] key = value` would be ignored in the config of the project at `cwd`.
fn project_refuses_default(cwd: &std::path::Path, key: &str, value: &str) -> bool {
    use ertangle_daemon::config::Config;

    let global = Config::load_file(&crate::paths::config_dir().join("config.toml"));
    Config::is_refused_in_project(&global, cwd, &["defaults"], key, value.into())
}

/// `:set [--repo] <key> <value>`: write defaults into config.toml. Affects only newly spawned sessions,
/// not running ones; use `:model` / `:effort` to change a running session.
fn set_default_command(app: &mut App, rest: &str) {
    let mut words: Vec<&str> = rest.split_whitespace().collect();
    let repo = if let Some(i) = words.iter().position(|w| *w == "--repo") {
        words.remove(i);
        true
    } else {
        false
    };
    let cwd = app
        .selected_cwd()
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let path = if repo {
        cwd.join(".ertangle").join("config.toml")
    } else {
        crate::paths::config_dir().join("config.toml")
    };
    let Some(key) = words.first().copied() else {
        let cfg = ertangle_daemon::config::Config::load(&crate::paths::config_dir(), &cwd);
        let agent = app.selected_kind_id();
        let a = agent.as_deref().and_then(|k| cfg.agents.get(k));
        app.status = tr!(
            "預設：agent={agent} permission={permission} model={model} effort={effort} ({target})",
            agent = cfg.defaults.agent.as_deref().unwrap_or("-"),
            permission = cfg.defaults.permission.as_deref().unwrap_or("-"),
            model = a.and_then(|a| a.model.as_deref()).unwrap_or("-"),
            effort = a.and_then(|a| a.effort.as_deref()).unwrap_or("-"),
            target = agent
                .clone()
                .unwrap_or_else(|| tr!("未選 session，model／effort 不顯示")),
        );
        return;
    };
    let value = words.get(1..).unwrap_or(&[]).join(" ");
    let result = match key {
        "agent" | "permission" => {
            if !value.is_empty()
                && key == "permission"
                && !["ask", "auto", "bypass"].contains(&value.as_str())
            {
                app.status = tr!("permission 只能是 ask、auto、bypass");
                return;
            }
            if repo && !value.is_empty() && project_refuses_default(&cwd, key, &value) {
                app.status = crate::settings::untrusted_message(&format!("defaults.{key}"));
                return;
            }
            ertangle_daemon::config::Config::set_value(&path, &["defaults"], key, &value)
        }
        "model" | "effort" => {
            let Some(agent) = app.selected_kind_id() else {
                app.status = tr!("model／effort 預設是針對某個 agent；先選取一個 session");
                return;
            };
            if key == "effort" && !value.is_empty() {
                if let Err(e) = ertangle_adapter::check_effort(&value) {
                    app.status = e.to_string();
                    return;
                }
            }
            ertangle_daemon::config::Config::set_value(&path, &["agents", &agent], key, &value)
        }
        "web" => {
            if value.is_empty() || value == "off" {
                // Disable Web config; overwrite addr directly if setting enabled fails.
                let _ = ertangle_daemon::config::Config::set_toml(
                    &path,
                    &["web"],
                    "enabled",
                    Some(ertangle_daemon::config::TomlValue::Boolean(false)),
                );
                ertangle_daemon::config::Config::set_toml(&path, &["web"], "addr", None)
            } else if let Ok(port) = value.parse::<u16>() {
                // Enable Web config; continue setting port even if setting enabled fails.
                let _ = ertangle_daemon::config::Config::set_toml(
                    &path,
                    &["web"],
                    "enabled",
                    Some(ertangle_daemon::config::TomlValue::Boolean(true)),
                );
                ertangle_daemon::config::Config::set_toml(
                    &path,
                    &["web"],
                    "port",
                    Some(ertangle_daemon::config::TomlValue::Integer(port as i64)),
                )
            } else {
                // Enable Web config; continue setting address on success.
                let _ = ertangle_daemon::config::Config::set_toml(
                    &path,
                    &["web"],
                    "enabled",
                    Some(ertangle_daemon::config::TomlValue::Boolean(true)),
                );
                ertangle_daemon::config::Config::set_toml(
                    &path,
                    &["web"],
                    "addr",
                    Some(ertangle_daemon::config::TomlValue::String(value.clone())),
                )
            }
        }
        "web-port" | "web_port" => {
            if value.is_empty() {
                ertangle_daemon::config::Config::set_toml(&path, &["web"], "port", None)
            } else if let Ok(port) = value.parse::<u16>() {
                ertangle_daemon::config::Config::set_toml(
                    &path,
                    &["web"],
                    "port",
                    Some(ertangle_daemon::config::TomlValue::Integer(port as i64)),
                )
            } else {
                app.status = tr!("無效的 port 設定：{value}", value = value);
                return;
            }
        }
        _ => {
            app.status = tr!("可設定：agent、permission、model、effort、web、web-port");
            return;
        }
    };
    app.status = match result {
        Ok(()) if value.is_empty() => tr!(
            "已移除 {key} 預設 ({path})",
            key = key,
            path = path.display()
        ),
        Ok(()) => tr!(
            "已將預設 {key} 設為 {value} ({path})，新建立的 session 起生效",
            key = key,
            value = value,
            path = path.display()
        ),
        Err(e) => tr!("寫入設定失敗：{e}", e = e),
    };
}

/// Subcommand / flag candidates for commands. Hint overlay and Tab completion share this data;
/// descriptions are marked with `tr_noop!` so `make i18n-extract` can collect them.
const SUBCOMMANDS: &[(&str, &[(&str, &str)])] = &[
    (
        "hosts",
        &[
            ("status", ertangle_core::tr_noop!("顯示本機公鑰與 Web 裝置")),
            ("pair", ertangle_core::tr_noop!("與另一台主機配對")),
            ("rename", ertangle_core::tr_noop!("變更已配對主機的名稱")),
            ("enable", ertangle_core::tr_noop!("重新啟用已停用的主機")),
            (
                "disable",
                ertangle_core::tr_noop!("停用主機：中斷連線並拒絕它"),
            ),
            ("forget", ertangle_core::tr_noop!("刪除已配對主機與其金鑰")),
        ],
    ),
    (
        "project",
        &[
            ("here", ertangle_core::tr_noop!("只看本專案")),
            ("all", ertangle_core::tr_noop!("顯示所有專案")),
            ("browse", ertangle_core::tr_noop!("瀏覽資料夾，開啟新專案")),
            (
                "open",
                ertangle_core::tr_noop!("開啟或切換專案；省略路徑開專案清單"),
            ),
            ("set", ertangle_core::tr_noop!("同 open")),
            ("pick", ertangle_core::tr_noop!("開啟專案選擇器")),
        ],
    ),
    (
        "scope",
        &[
            ("here", ertangle_core::tr_noop!("只看本專案")),
            ("all", ertangle_core::tr_noop!("顯示所有專案")),
        ],
    ),
    (
        "sidebar",
        &[
            ("scope", ertangle_core::tr_noop!("依專案／主機範圍顯示")),
            ("hosts", ertangle_core::tr_noop!("依主機拓樸展開")),
        ],
    ),
    (
        "layout",
        &[
            (
                "three",
                ertangle_core::tr_noop!("三欄：Sessions／中央／Project"),
            ),
            ("two", ertangle_core::tr_noop!("兩欄")),
            ("tabs", ertangle_core::tr_noop!("分頁")),
            ("auto", ertangle_core::tr_noop!("依終端機寬度自動調整")),
        ],
    ),
    (
        "notify",
        &[
            ("on", ertangle_core::tr_noop!("開啟通知")),
            ("off", ertangle_core::tr_noop!("關閉通知")),
            ("test", ertangle_core::tr_noop!("送出測試通知")),
        ],
    ),
    (
        "web",
        &[
            ("on", ertangle_core::tr_noop!("啟動 Web 版")),
            ("off", ertangle_core::tr_noop!("關閉 Web 版")),
            ("status", ertangle_core::tr_noop!("顯示 Web 版狀態")),
            ("qr", ertangle_core::tr_noop!("顯示網址與 QR Code")),
            ("copy", ertangle_core::tr_noop!("複製網址到剪貼簿")),
        ],
    ),
    (
        "ended",
        &[
            ("show", ertangle_core::tr_noop!("展開已結束的 session 群組")),
            ("hide", ertangle_core::tr_noop!("摺疊已結束的 session 群組")),
        ],
    ),
    (
        "queue",
        &[("clear", ertangle_core::tr_noop!("清空待送的 prompt 佇列"))],
    ),
    (
        "task-status",
        &[
            ("todo", ertangle_core::tr_noop!("待處理")),
            ("doing", ertangle_core::tr_noop!("進行中")),
            ("blocked", ertangle_core::tr_noop!("阻塞中")),
            ("review", ertangle_core::tr_noop!("審查中")),
            ("done", ertangle_core::tr_noop!("已完成")),
        ],
    ),
    (
        "spawn",
        &[
            ("opencode", ertangle_core::tr_noop!("OpenCode agent")),
            ("claude", ertangle_core::tr_noop!("Claude Code agent")),
            ("codex", ertangle_core::tr_noop!("Codex agent")),
            ("antigravity", ertangle_core::tr_noop!("Antigravity agent")),
            (
                "copilot",
                ertangle_core::tr_noop!("GitHub Copilot CLI agent"),
            ),
        ],
    ),
    (
        "handoff",
        &[
            ("opencode", ertangle_core::tr_noop!("OpenCode agent")),
            ("claude", ertangle_core::tr_noop!("Claude Code agent")),
            ("codex", ertangle_core::tr_noop!("Codex agent")),
            ("antigravity", ertangle_core::tr_noop!("Antigravity agent")),
            (
                "copilot",
                ertangle_core::tr_noop!("GitHub Copilot CLI agent"),
            ),
        ],
    ),
    (
        "rm",
        &[(
            "--force",
            ertangle_core::tr_noop!("強制移除，不檢查 worktree"),
        )],
    ),
    (
        "clean",
        &[(
            "--force",
            ertangle_core::tr_noop!("連未合併或有變更的 worktree 一起清除"),
        )],
    ),
    (
        "merge",
        &[
            (
                "--dry-run",
                ertangle_core::tr_noop!("只看會合併什麼，不真的合併"),
            ),
            (
                "--resolve",
                ertangle_core::tr_noop!("合併並委派 agent 解衝突"),
            ),
            ("--squash", ertangle_core::tr_noop!("使用 squash 策略")),
        ],
    ),
];

fn subcommand_candidates(verb: &str) -> Vec<(String, String)> {
    SUBCOMMANDS
        .iter()
        .find(|(name, _)| *name == verb)
        .map(|(_, items)| {
            items
                .iter()
                .map(|(v, d)| (v.to_string(), ertangle_core::tr_dyn!(d)))
                .collect()
        })
        .unwrap_or_default()
}

/// Path argument candidates (e.g. `:project open <path>`): reuses filesystem reading from `@` attachment completion.
fn path_candidates(prefix: &str) -> Vec<(String, String)> {
    crate::attach::complete_path(prefix)
        .into_iter()
        .take(20)
        .map(|p| (p, String::new()))
        .collect()
}

/// Skill command candidates: detected targets first, then every supported target, `all`, and scope flags.
fn skill_arg_candidates(app: &App, words: &[&str]) -> Vec<(String, String)> {
    let Some(action) = words.first().copied() else {
        return Vec::new();
    };
    if !matches!(action, "install" | "uninstall" | "show") {
        return Vec::new();
    }
    let global = words
        .iter()
        .rev()
        .find(|word| matches!(**word, "global" | "--global" | "project" | "--project"))
        .is_some_and(|word| matches!(*word, "global" | "--global"));
    let base =
        skill_base(app, global).unwrap_or_else(|_| std::path::PathBuf::from(&app.home_project));
    let mut out: Vec<(String, String)> = ertangle_daemon::skill::detect_targets(&base, global)
        .into_iter()
        .map(|target| (target.to_string(), tr!("已偵測到")))
        .collect();
    for target in ertangle_daemon::skill::SKILL_TARGETS {
        if out.iter().any(|(value, _)| value == target) {
            continue;
        }
        let description = ertangle_daemon::skill::skill_path_in(&base, target, global)
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        out.push((target.to_string(), description));
    }
    out.push(("all".into(), tr!("所有目標")));
    for flag in ["global", "--global", "project", "--project"] {
        if !words.contains(&flag) {
            let description = if matches!(flag, "global" | "--global") {
                tr!("安裝到家目錄 (所有專案共用)")
            } else {
                tr!("安裝到目前專案")
            };
            out.push((flag.to_string(), description));
        }
    }
    out
}

/// Candidates for the 2nd+ word of a command: `(currently_typed_word, [(value, description)])`. Lists only those starting with the typed word.
/// Supports `:set` (keys and per-key values), `:model`, `:effort`, and command subcommands/flags/paths.
pub(crate) fn arg_candidates(app: &App, input: &str) -> Option<(String, Vec<(String, String)>)> {
    let input = input.trim_start().trim_start_matches(['/', ':']);
    if !input.contains(char::is_whitespace) {
        return None;
    }
    let ends_space = input.ends_with(char::is_whitespace);
    let mut words: Vec<&str> = input.split_whitespace().collect();
    let verb = words.remove(0);
    let cur = if ends_space {
        ""
    } else {
        words.pop().unwrap_or("")
    };
    let kind = app
        .selected_id()
        .and_then(|id| app.state.sessions.get(&id))
        .map(|s| s.kind.clone());
    let models = |kind: &Option<ertangle_core::AgentKind>| -> Vec<(String, String)> {
        kind.as_ref()
            .map(crate::menu::model_choices)
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(label, v)| (v, label))
            .collect()
    };
    let efforts = || -> Vec<(String, String)> {
        ertangle_adapter::EFFORT_LEVELS
            .iter()
            .map(|l| (l.to_string(), tr!("推理強度")))
            .collect()
    };
    // Model names are long; use fuzzy matching (e.g. `son4` finds `claude-sonnet-4-5`).
    let fuzzy = match verb {
        "model" => words.is_empty(),
        "set" => words
            .iter()
            .filter(|w| **w != "--repo")
            .eq(["model"].iter()),
        _ => false,
    };
    let list: Vec<(String, String)> = match verb {
        "model" if words.is_empty() => models(&kind),
        "skill" if words.is_empty() => vec![
            (
                "install".into(),
                tr!("安裝到目前專案 (加 global 則裝到家目錄)"),
            ),
            ("uninstall".into(), tr!("移除已安裝的 skill")),
            ("show".into(), tr!("顯示 skill 安裝位置與注入設定")),
        ],
        "skill" => skill_arg_candidates(app, &words),
        "effort" if words.is_empty() => efforts(),
        "set" => {
            words.retain(|w| *w != "--repo");
            match words.first().copied() {
                None => {
                    let mut v: Vec<(String, String)> = vec![
                        ("agent".into(), tr!("預設的 agent")),
                        ("permission".into(), tr!("預設權限 (ask／auto／bypass)")),
                        ("model".into(), tr!("選取 session 的 agent 的預設 model")),
                        ("effort".into(), tr!("選取 session 的 agent 的預設 effort")),
                        ("web".into(), tr!("Web 版支援 (off／tailscale／位址／port)")),
                        ("web-port".into(), tr!("Web 版自訂連接埠 (例如 7421、8080)")),
                    ];
                    if !input.contains("--repo") {
                        v.push(("--repo".into(), tr!("寫到 .ertangle/config.toml")));
                    }
                    v
                }
                Some("agent") if words.len() == 1 => {
                    ["opencode", "claude", "codex", "antigravity", "copilot"]
                        .iter()
                        .map(|a| (a.to_string(), "agent".to_string()))
                        .collect()
                }
                Some("permission") if words.len() == 1 => [
                    ("ask", tr!("每個動作都要人同意")),
                    ("auto", tr!("自動核准一般動作")),
                    ("bypass", tr!("完全不問")),
                ]
                .into_iter()
                .map(|(a, d)| (a.to_string(), d))
                .collect(),
                Some("model") if words.len() == 1 => models(&kind),
                Some("effort") if words.len() == 1 => efforts(),
                Some("web") if words.len() == 1 => [
                    ("off", tr!("關閉")),
                    ("tailscale", tr!("Tailscale 自動偵測")),
                    ("127.0.0.1:7421", tr!("本機位址")),
                    ("0.0.0.0:7421", tr!("所有網路介面")),
                ]
                .into_iter()
                .map(|(a, d)| (a.to_string(), d))
                .collect(),
                Some("web-port") if words.len() == 1 => [
                    ("7421", tr!("預設連接埠")),
                    ("8080", tr!("常用連接埠")),
                    ("8000", tr!("常用連接埠")),
                    ("3000", tr!("常用連接埠")),
                ]
                .into_iter()
                .map(|(a, d)| (a.to_string(), d))
                .collect(),
                _ => Vec::new(),
            }
        }
        "theme" => crate::theme::available_themes(crate::paths::themes_dir().as_deref())
            .into_iter()
            .map(|name| (name.clone(), tr!("主題 {name}", name = name)))
            .collect(),
        "project" if words.len() == 1 => path_candidates(cur),
        "export" => path_candidates(cur),
        _ if words.is_empty() => subcommand_candidates(verb),
        _ => Vec::new(),
    };
    let out: Vec<(String, String)> = if fuzzy && !cur.is_empty() {
        let mut scored: Vec<(i32, (String, String))> = list
            .into_iter()
            .filter_map(|(v, desc)| {
                let score =
                    crate::menu::fuzzy_score(cur, &v).max(crate::menu::fuzzy_score(cur, &desc))?;
                Some((score, (v, desc)))
            })
            .collect();
        scored.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
        scored.into_iter().map(|(_, item)| item).collect()
    } else {
        list.into_iter()
            .filter(|(v, _)| v.starts_with(cur))
            .collect()
    };
    Some((cur.to_string(), out))
}

/// `:theme` — list available themes or apply/persist one by name.
fn theme_command(app: &mut App, rest: &str) {
    let name = rest.trim();
    let available = crate::theme::available_themes(crate::paths::themes_dir().as_deref());
    if name.is_empty() {
        app.status = tr!(
            "目前主題：{current} · 可用：{available}",
            current = app.theme_name,
            available = available.join(", ")
        );
        return;
    }
    if !available.iter().any(|candidate| candidate == name) {
        app.status = tr!(
            "未知的主題：{name} (可用：{available})",
            name = name,
            available = available.join(", ")
        );
        return;
    }
    app.set_theme(name);
}

/// What `:web qr|copy` does with the pairing link once the daemon sends it.
#[derive(Debug, Clone)]
pub(crate) struct PendingWebPair {
    copy_only: bool,
    /// `r` in the QR modal: replace the code in place without touching the clipboard.
    refresh: bool,
    project: Option<String>,
}

/// `r` in the QR modal: ask the daemon for a fresh one-time pairing link.
pub(crate) fn refresh_web_pair(app: &mut App, writer: &mut HostRouter) -> Result<()> {
    let Some(pairing) = app.qr_modal.as_ref().and_then(|m| m.pairing.as_ref()) else {
        return Ok(());
    };
    app.web_pair = Some(PendingWebPair {
        copy_only: false,
        refresh: true,
        project: pairing.project.clone(),
    });
    app.status = tr!("正在產生新的配對連結…");
    send(writer, &Request::WebPairLink)
}

/// Handle `Frame::WebPairLink`: copy the link and, unless only copying, show its QR code.
/// The link carries a secret, so it never goes into the status line.
pub(crate) fn on_web_pair_link(app: &mut App, mut url: String) {
    let Some(pending) = app.web_pair.take() else {
        return;
    };
    // Only the project's directory name: the link is shown on screen and may sit in
    // clipboard history, so it must not reveal the full local path.
    if let Some(name) = pending.project.as_deref().and_then(project_link_name) {
        url.push_str("&project=");
        url.push_str(&percent_encode(name));
    }
    let copied = if pending.refresh {
        app.status = tr!("已更新配對 QR Code，5 分鐘內有效，限用一次");
        false
    } else {
        copy_pair_link(app, &url)
    };
    if pending.copy_only && copied {
        return;
    }
    if let Some(qr) = ertangle_daemon::web::qr::QrCode::encode(&url) {
        app.qr_modal = Some(crate::app::QrModal {
            title: tr!("Web 版配對 QR Code"),
            url,
            qr_lines: qr.render_lines(),
            copied,
            pairing: Some(crate::app::QrPairing {
                issued_at: std::time::Instant::now(),
                project: pending.project,
            }),
        });
        app.mode = crate::app::Mode::Qr;
    }
}

/// Copies a pairing link, reporting the outcome in the status line (never the link itself).
fn copy_pair_link(app: &mut App, url: &str) -> bool {
    match crate::clipboard::write_clipboard(url) {
        Ok(backend) => {
            app.status = tr!(
                "已複製 Web 配對連結 ({backend})，5 分鐘內有效，限用一次",
                backend = backend
            );
            true
        }
        Err(e) => {
            app.status = tr!("剪貼簿失敗：{e}", e = e);
            false
        }
    }
}

/// Last path component of a project root, used to scope a pairing link.
fn project_link_name(root: &str) -> Option<&str> {
    std::path::Path::new(root.trim_end_matches('/'))
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
}

/// Percent-encode URL query values (keeps only unreserved characters).
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Supported `:skill` subcommands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SkillAction {
    Install,
    Uninstall,
    Show,
}

impl std::str::FromStr for SkillAction {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "install" => Ok(Self::Install),
            "uninstall" => Ok(Self::Uninstall),
            "show" => Ok(Self::Show),
            _ => bail!("{}", skill_usage()),
        }
    }
}

impl std::fmt::Display for SkillAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::Install => "install",
            Self::Uninstall => "uninstall",
            Self::Show => "show",
        };
        f.write_str(s)
    }
}

/// Parsed `:skill` arguments shared by the command and tests.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SkillArgs {
    pub action: SkillAction,
    /// Explicit targets, or `all` when the user asked for every detected target.
    pub targets: Vec<String>,
    pub global: bool,
    /// Whether the command needs the target picker because no target was given.
    pub needs_picker: bool,
}

fn skill_usage() -> String {
    tr!("用法：:skill [install|uninstall|show] [claude|agents|codex|opencode|all]... [global|project]")
}

fn parse_skill_target_word(
    word: &str,
    action: SkillAction,
    targets: &mut Vec<String>,
) -> Result<()> {
    for token in word.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        let is_all = token == "all";
        if is_all && action == SkillAction::Show {
            bail!("{}", skill_usage());
        }
        if !is_all && !ertangle_daemon::skill::SKILL_TARGETS.contains(&token) {
            bail!("{}", skill_usage());
        }
        if !targets.iter().any(|target| target == token) {
            targets.push(token.to_string());
        }
    }
    Ok(())
}

/// Parse `:skill` arguments; targets may repeat, be comma-delimited, or be `all`.
pub(crate) fn parse_skill_args(rest: &str) -> Result<SkillArgs> {
    let mut words = rest.split_whitespace();
    let action = words
        .next()
        .map(str::parse::<SkillAction>)
        .transpose()?
        .unwrap_or(SkillAction::Show);
    let mut targets: Vec<String> = Vec::new();
    let mut global = false;
    for word in words {
        match word {
            "global" | "--global" => global = true,
            "project" | "--project" => global = false,
            _ => parse_skill_target_word(word, action, &mut targets)?,
        }
    }
    let needs_picker = action != SkillAction::Show && targets.is_empty();
    Ok(SkillArgs {
        action,
        targets,
        global,
        needs_picker,
    })
}

/// Base directory for a scoped skill operation: home for global, the active project otherwise.
fn skill_base(app: &App, global: bool) -> Result<std::path::PathBuf> {
    if global {
        std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .ok_or_else(|| anyhow::anyhow!("{}", tr!("找不到家目錄 (HOME)")))
    } else {
        Ok(std::path::PathBuf::from(&app.home_project))
    }
}

/// Rows for the skill target picker: detected targets first, followed by `all`.
pub(crate) fn skill_picker_items(base: &std::path::Path, global: bool) -> Vec<(String, String)> {
    let mut items: Vec<(String, String)> = ertangle_daemon::skill::detect_targets(base, global)
        .into_iter()
        .map(|target| {
            let path = ertangle_daemon::skill::skill_path_in(base, target, global)
                .map(|path| path.display().to_string())
                .unwrap_or_default();
            (format!("{target}  {path}"), target.to_string())
        })
        .collect();
    items.push((tr!("所有目標"), "all".to_string()));
    items
}

/// `:skill [install|uninstall|show] [targets...] [global|project]`: manage the embedded ertangle-ade skill.
fn skill_command(app: &mut App, rest: &str) -> Result<()> {
    let args = parse_skill_args(rest)?;
    let base = skill_base(app, args.global)?;
    if args.needs_picker {
        crate::menu::start_skill_target_picker(app, base, args.global, args.action);
        return Ok(());
    }
    let targets = if args.action == SkillAction::Show {
        args.targets
            .first()
            .map(|target| vec![target.clone()])
            .unwrap_or_else(|| vec!["claude".to_string()])
    } else {
        let detected = ertangle_daemon::skill::detect_targets(&base, args.global);
        ertangle_daemon::skill::expand_targets(&args.targets, false, &detected)?
    };
    app.status = skill_actions(&base, args.action, &targets, args.global)?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MergeArgs {
    pub target: Option<String>,
    pub dry_run: bool,
    pub resolve: bool,
    pub strategy: Option<MergeStrategy>,
}

pub(crate) fn parse_merge_args(rest: &str) -> MergeArgs {
    let mut dry_run = false;
    let mut resolve = false;
    let mut strategy = None;
    let mut target = None;

    let mut iter = rest.split_whitespace().peekable();
    while let Some(p) = iter.next() {
        if p == "--dry-run" || p == "-n" || p == "dry-run" {
            dry_run = true;
        } else if p == "--resolve" || p == "-r" || p == "resolve" {
            resolve = true;
        } else if p == "--squash" {
            strategy = Some(MergeStrategy::Squash);
        } else if p == "--rebase" {
            strategy = Some(MergeStrategy::Rebase);
        } else if let Some(val) = p.strip_prefix("--strategy=") {
            strategy = val.parse::<MergeStrategy>().ok();
        } else if p == "--strategy" {
            if let Some(val) = iter.next() {
                strategy = val.parse::<MergeStrategy>().ok();
            }
        } else if target.is_none() {
            target = Some(p.to_string());
        }
    }

    MergeArgs {
        target,
        dry_run,
        resolve,
        strategy,
    }
}

/// Actual install / uninstall / show logic for one or more targets, returning status bar text.
pub(crate) fn skill_actions(
    base: &std::path::Path,
    action: SkillAction,
    targets: &[String],
    global: bool,
) -> Result<String> {
    use ertangle_daemon::skill;
    let mut lines = Vec::with_capacity(targets.len());
    for target in targets {
        let line = match action {
            SkillAction::Install => {
                let p = skill::install_scoped(base, target, global)?;
                tr!(
                    "已安裝 skill (target {t})：{p}",
                    t = target,
                    p = p.display()
                )
            }
            SkillAction::Uninstall => match skill::uninstall_scoped(base, target, global)? {
                Some(d) => {
                    tr!(
                        "已移除 skill (target {t})：{p}",
                        t = target,
                        p = d.display()
                    )
                }
                None => tr!("沒有安裝 skill (target {t})", t = target),
            },
            SkillAction::Show => {
                let path = skill::skill_path_in(base, target, global).unwrap_or_default();
                let installed = path.is_file();
                tr!(
                    "skill {state} (target {t})：{p} (注入協作說明可在 :settings 開關)",
                    state = if installed {
                        tr!("已安裝")
                    } else {
                        tr!("未安裝")
                    },
                    t = target,
                    p = path.display()
                )
            }
        };
        lines.push(line);
    }
    Ok(lines.join("  |  "))
}

/// Single-target, project-scoped wrapper kept for existing callers and tests.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "single-target compatibility wrapper used by tests"
    )
)]
pub(crate) fn skill_action(
    base: &std::path::Path,
    action: SkillAction,
    target: &str,
) -> Result<String> {
    skill_actions(base, action, &[target.to_string()], false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_merge_args_defaults() {
        let parsed = parse_merge_args("");
        assert_eq!(
            parsed,
            MergeArgs {
                target: None,
                dry_run: false,
                resolve: false,
                strategy: None,
            }
        );
    }

    #[test]
    fn parse_merge_args_flags_and_target() {
        let parsed = parse_merge_args("ses_1 --dry-run --resolve");
        assert_eq!(
            parsed,
            MergeArgs {
                target: Some("ses_1".into()),
                dry_run: true,
                resolve: true,
                strategy: None,
            }
        );

        let parsed = parse_merge_args("-n -r ses_2");
        assert_eq!(
            parsed,
            MergeArgs {
                target: Some("ses_2".into()),
                dry_run: true,
                resolve: true,
                strategy: None,
            }
        );
    }

    #[test]
    fn parse_merge_args_strategy_options() {
        assert_eq!(
            parse_merge_args("ses_1 --squash").strategy,
            Some(MergeStrategy::Squash)
        );
        assert_eq!(
            parse_merge_args("ses_1 --rebase").strategy,
            Some(MergeStrategy::Rebase)
        );
        assert_eq!(
            parse_merge_args("ses_1 --strategy squash").strategy,
            Some(MergeStrategy::Squash)
        );
        assert_eq!(
            parse_merge_args("ses_1 --strategy=rebase").strategy,
            Some(MergeStrategy::Rebase)
        );
        assert_eq!(
            parse_merge_args("ses_1 --strategy=SQUASH").strategy,
            Some(MergeStrategy::Squash)
        );
        assert_eq!(
            parse_merge_args("ses_1 --strategy merge").strategy,
            Some(MergeStrategy::Merge)
        );
        assert_eq!(parse_merge_args("ses_1 --strategy invalid").strategy, None);
        assert_eq!(parse_merge_args("ses_1 --strategy=invalid").strategy, None);
        assert_eq!(parse_merge_args("ses_1 --strategy").strategy, None);
    }
}

#[cfg(test)]
mod project_tests {
    use super::*;

    #[test]
    fn only_local_broadcasts_and_channels_name_the_tui_project() {
        let mut app = App::new();
        app.home_project = "/p".into();
        app.remote_addr = None;
        let to = Target::Broadcast;
        assert_eq!(broadcast_project(&app, &to).as_deref(), Some("/p"));
        let channel = Target::Channel("ci".into());
        assert_eq!(broadcast_project(&app, &channel).as_deref(), Some("/p"));
        assert_eq!(broadcast_project(&app, &Target::Direct("a".into())), None);
        app.active_host = "box".into();
        assert_eq!(broadcast_project(&app, &to), None);
        app.active_host = "local".into();
        app.remote_addr = Some("box:1".into());
        assert_eq!(broadcast_project(&app, &to), None);
    }
}
