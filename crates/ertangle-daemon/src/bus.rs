//! Message bus: circuit breaker, waiters, message delivery, and mailbox fallback.

use super::*;
use crate::report_dedupe::{strip_reroute_note, ReportKey};
use tr::tr;

pub(crate) fn quota_exhausted(state: &ertangle_core::State, sid: &str) -> bool {
    let now = ertangle_core::now_millis();
    state.sessions.get(sid).is_some_and(|session| {
        let model = session.model.as_deref();
        state.quotas.get(session.kind.id()).is_some_and(|quota| {
            quota.is_reached_for(model, now) || quota.max_used_live_for(model, now) >= 100.0
        })
    })
}

// ---------------------------------------------------------------------------
// Safeguards: rate limiting and loop detection
// ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct PairStats {
    last_body: String,
    repeat_count: usize,
    timestamps_ms: VecDeque<u64>,
}

/// Tracks each `(from, to)` pair for infinite loops or message storms.
#[derive(Default)]
pub struct BusGuard {
    pairs: HashMap<(String, String), PairStats>,
}

impl BusGuard {
    pub fn check(&mut self, from: &str, to: &Target, body: &str, now_ms: u64) -> Result<()> {
        let to_key = match to {
            Target::Direct(s) => format!("@{s}"),
            Target::Channel(c) => format!("#{c}"),
            Target::Broadcast => "*".to_string(),
        };
        let entry = self
            .pairs
            .entry((from.to_string(), to_key.clone()))
            .or_default();

        // 1) Rate limiting: sliding 60-second window.
        while let Some(&front) = entry.timestamps_ms.front() {
            if now_ms.saturating_sub(front) > 60_000 {
                entry.timestamps_ms.pop_front();
            } else {
                break;
            }
        }
        if entry.timestamps_ms.len() >= PAIR_RATE_CAP_PER_MIN {
            bail!(
                "{}",
                tr!(
                    "速率限制：{from} → {to_key} 在 1 分鐘內已傳送超過 {cap} 則訊息",
                    from = from,
                    to_key = to_key,
                    cap = PAIR_RATE_CAP_PER_MIN
                )
            );
        }

        // 2) Loop detection: trip circuit breaker after LOOP_REPEAT_CAP consecutive identical bodies.
        if !body.is_empty() && entry.last_body == body {
            if entry.repeat_count >= LOOP_REPEAT_CAP {
                bail!(
                    "{}",
                    tr!(
                        "迴圈偵測：{from} → {to_key} 連續傳送相同內容超過 {cap} 次，已斷路",
                        from = from,
                        to_key = to_key,
                        cap = LOOP_REPEAT_CAP
                    )
                );
            }
            entry.repeat_count += 1;
        } else {
            entry.last_body = body.to_string();
            entry.repeat_count = 1;
        }

        entry.timestamps_ms.push_back(now_ms);
        Ok(())
    }
}

/// Which message kinds should actively wake an idle recipient.
///
/// `Status` and `Artifact` are passive info (status updates, artifact sharing) that can stay in the inbox;
/// all others (`chat` / `handoff` / `question` / `answer`) indicate the recipient may need to act.
pub(crate) fn kind_wakes_recipient(kind: MsgKind) -> bool {
    !matches!(kind, MsgKind::Status | MsgKind::Artifact)
}

/// Registration entry for blocking message waits (`BusWait` / `ertangle_wait` / `ertangle_ask`).
pub(crate) struct Waiter {
    pub(crate) session: SessionId,
    pub(crate) from: Option<SessionId>,
    pub(crate) reply_to: Option<MsgId>,
    pub(crate) channel: Option<String>,
    pub(crate) tx: Sender<BusMessage>,
}

impl Waiter {
    pub(crate) fn matches(&self, state: &State, msg: &BusMessage) -> bool {
        let matched = match state.sessions.get(&self.session) {
            Some(sess) => state.message_matches_session(msg, sess),
            None => msg.matches_recipient(&self.session, None),
        };
        if !matched {
            return false;
        }
        if let Some(expected_ch) = &self.channel {
            if !matches!(&msg.to, Target::Channel(c) if c == expected_ch) {
                return false;
            }
        }
        if let Some(expected_from) = &self.from {
            let resolved_expected = state
                .resolve_session_id(expected_from)
                .unwrap_or_else(|| expected_from.clone());
            let resolved_actual = state
                .resolve_session_id(&msg.from)
                .unwrap_or_else(|| msg.from.clone());
            if resolved_expected != resolved_actual {
                return false;
            }
        }
        if let Some(expected_reply) = &self.reply_to {
            if let Some(actual_reply) = &msg.reply_to {
                if actual_reply != expected_reply {
                    return false;
                }
            } else if self.from.is_none() {
                return false;
            }
        }
        true
    }
}

/// Parameters for [`Shared::handle_bus_send`].
pub(crate) struct BusSendParams {
    pub(crate) from: Option<SessionId>,
    pub(crate) to: Target,
    pub(crate) kind: MsgKind,
    pub(crate) body: String,
    pub(crate) reply_to: Option<MsgId>,
    pub(crate) project: Option<String>,
}

struct IdleNudgeTarget {
    sid: SessionId,
    ctl: Arc<dyn AgentControl>,
    proj_tag: String,
}

struct DeliveryTargets {
    mailbox_dirs: Vec<(PathBuf, String)>,
    idle_targets: Vec<IdleNudgeTarget>,
    /// Recipients without a process, to be resumed before they can be told.
    dormant: Vec<SessionId>,
    /// What happens to a direct message; `None` when another note already says it, and for
    /// broadcasts and channels, where a list of recipients would cost the sender tokens.
    reception: Option<Reception>,
}

/// What a direct message's recipient does with it, told to the sender in the reply to the send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reception {
    /// Handed to a pending `ertangle_wait` / `ertangle_ask`, whether or not it still reads it.
    TakenByWaiter,
    /// Prompted right away.
    Woken,
    /// Has no process; told once it is resumed.
    Resuming,
    /// Told once it is idle and its queue is empty.
    AfterCurrentWork,
    /// Like [`Self::AfterCurrentWork`], but a person has to answer an approval or a question first.
    AfterUserAnswers,
    /// A kind that never wakes anyone.
    InboxOnly,
    /// The prompt could not be sent; told by the unread reminder at the next idle, if there is one.
    NudgeFailed,
}

impl Reception {
    fn note(self) -> String {
        match self {
            Self::TakenByWaiter => tr!("已交給收件者等候中的 ertangle_wait"),
            Self::Woken => tr!("已喚醒收件者"),
            Self::Resuming => tr!("收件者休眠中，正在恢復，恢復後會收到提醒"),
            Self::AfterCurrentWork => tr!("收件者忙碌中，做完手上的工作後會收到提醒"),
            Self::AfterUserAnswers => tr!("收件者正在等使用者回應，做完手上的工作後會收到提醒"),
            Self::InboxOnly => tr!("僅存入 inbox，不喚醒收件者"),
            Self::NudgeFailed => tr!("無法喚醒收件者，訊息留在 inbox"),
        }
    }
}

fn cross_project_badge(sender_proj: Option<&str>, recipient_proj: Option<&str>) -> String {
    match (sender_proj, recipient_proj) {
        (Some(sp), Some(rp)) if sp != rp => {
            format!("[{}] ", ertangle_core::State::project_name_of(sp))
        }
        _ => String::new(),
    }
}

impl Shared {
    pub(crate) fn handle_bus_send(self: &Arc<Self>, reply: &ClientTx, params: BusSendParams) {
        let BusSendParams {
            from,
            to,
            kind,
            body,
            reply_to,
            project,
        } = params;
        let reply_route = match project {
            Some(_) => None,
            None => self.reply_route(from.as_deref(), &to),
        };
        let (project, to) = match reply_route {
            Some((project, to)) => (Some(project), to),
            None => (project, to),
        };
        if self.is_cross_send(project.as_deref(), &to) {
            let proj = project.as_deref().unwrap_or_default();
            let r = self.send_cross(from, &to, kind, body, reply_to, proj);
            // Client may have disconnected before reading the reply.
            let _ = reply.send(match r {
                Ok((id, note)) => Frame::ok_note(format!(
                    "{} ({note})",
                    tr!("已送出訊息 {msg_id}", msg_id = id)
                )),
                Err(e) => Frame::error(e),
            });
            return;
        }
        // Handed-off recipients are rerouted to their successor (T24); budget checks apply to the actual recipient (T25).
        let (over_budget_target, quota_blocked_target) = match &to {
            Target::Direct(t) => {
                let inner = lock(&self.inner);
                let from_sid = from
                    .as_deref()
                    .and_then(|f| inner.state.resolve_session_id(f))
                    .unwrap_or_else(|| "human".into());
                let target_proj =
                    resolve_target_project(&inner, &from_sid, &to, project.as_deref())
                        .ok()
                        .flatten();
                let sid = resolve_direct_recipient(&inner.state, target_proj.as_deref(), t)
                    .unwrap_or_else(|_| t.clone());
                let usable =
                    |id: &str| {
                        inner.state.sessions.get(id).is_some_and(|s| {
                            s.status.is_live() && !quota_exhausted(&inner.state, id)
                        })
                    };
                let actual = if usable(&sid) {
                    sid.clone()
                } else {
                    let successor = inner.state.successor_of(&sid);
                    if successor != sid && usable(&successor) {
                        successor
                    } else {
                        sid.clone()
                    }
                };
                let over_budget = inner
                    .state
                    .sessions
                    .get(&actual)
                    .is_some_and(|s| s.over_budget);
                let quota_blocked = quota_exhausted(&inner.state, &actual);
                (over_budget, quota_blocked)
            }
            _ => (false, false),
        };
        match self.deliver_message_noted(from, to, kind, body, reply_to, project) {
            Ok((msg_id, route_notes)) => {
                let mut note = if over_budget_target && kind_wakes_recipient(kind) {
                    tr!(
                        "已送出訊息 {msg_id} (收件者已達用量上限 over_budget，調高上限前不會被喚醒)",
                        msg_id = msg_id
                    )
                } else {
                    tr!("已送出訊息 {msg_id}", msg_id = msg_id)
                };
                for n in route_notes {
                    note.push_str(&tr!("({n})", n = n));
                }
                if quota_blocked_target && kind_wakes_recipient(kind) {
                    note.push_str(&format!(
                        "\n{}",
                        tr!("{prefix}target quota is exhausted; message queued but the peer will not be woken", prefix = crate::handlers::task::WARNING_PREFIX)
                    ));
                }
                // Client may have disconnected before reading the reply.
                let _ = reply.send(Frame::ok_note(note));
            }
            Err(e) => {
                // Client may have disconnected before reading the reply.
                let _ = reply.send(Frame::error(e));
            }
        }
    }

    /// Delivers a message onto the bus: runs safeguards, wakes blocking waiters, appends to each session's
    /// mailbox, and actively wakes `Idle` or `Sleeping` recipients.
    ///
    /// Wake rules:
    /// * Direct messages (`Direct`) and broadcast/channel messages (`Broadcast` / `Channel`) wake recipients.
    /// * Only `Sleeping` sessions and `Idle` ones with an empty queue are woken; any other live session (working,
    ///   starting, waiting for its user, held by a budget or quota limit) cannot take a prompt yet, so the message stays in the inbox and
    ///   is recorded in `pending_nudge`: once the session returns to `Idle` and queued prompts
    ///   (T19) have drained, [`Self::nudge_unread_if_idle`] merges any still-unread messages into a single nudge
    ///   (each message is nudged at most once; messages already consumed by a waiter or `ertangle_inbox` are
    ///   skipped).
    /// * Sessions already receiving the message via `ertangle_wait` / `ertangle_ask` are not nudged again.
    /// * `Status` / `Artifact` are passive info and never actively wake anyone.
    pub(crate) fn deliver_message(
        self: &Arc<Self>,
        from: Option<SessionId>,
        to: Target,
        kind: MsgKind,
        body: String,
        reply_to: Option<MsgId>,
    ) -> std::result::Result<MsgId, String> {
        self.deliver_message_noted(from, to, kind, body, reply_to, None)
            .map(|(id, _)| id)
    }

    /// Like [`Self::deliver_message`], but also returns a delivery note (rerouted to successor, recipient ended, etc.).
    ///
    /// If a direct message's recipient has ended and been handed off, it is rerouted to [`State::successor_of`]
    /// with the original recipient noted at the start of the body; if ended with no successor, it is still delivered
    /// (for the record) with a note that it will not be read.
    pub(crate) fn deliver_message_noted(
        self: &Arc<Self>,
        from: Option<SessionId>,
        to: Target,
        kind: MsgKind,
        body: String,
        reply_to: Option<MsgId>,
        project: Option<String>,
    ) -> std::result::Result<(MsgId, Vec<String>), String> {
        self.deliver_message_inner(from, to, kind, body, reply_to, project, None)
    }

    /// [`Self::deliver_message_noted`] with an optional pre-assigned message id (cross-host relay keeps the origin's id).
    #[expect(
        clippy::too_many_arguments,
        reason = "thin wrapper target; params mirror deliver_message_noted plus a fixed id"
    )]
    pub(crate) fn deliver_message_inner(
        self: &Arc<Self>,
        from: Option<SessionId>,
        to: Target,
        kind: MsgKind,
        mut body: String,
        reply_to: Option<MsgId>,
        project: Option<String>,
        fixed_id: Option<MsgId>,
    ) -> std::result::Result<(MsgId, Vec<String>), String> {
        let now = now_millis();
        let mut route_notes: Vec<String> = Vec::new();
        let (from_sid, resolved_to, stamped_project_root, quiet) = {
            let original = body.clone();
            let mut inner = lock(&self.inner);
            let from_sid = from
                .map(|f| inner.state.resolve_session_id(&f).unwrap_or(f))
                .unwrap_or_else(|| "human".into());
            let (resolved_to, stamped_project_root) = resolve_delivery_target(
                &inner,
                &from_sid,
                to,
                &mut body,
                project.as_deref(),
                &mut route_notes,
            )?;
            let mut quiet = false;
            let report = ReportKey::parse(&from_sid, &original);
            let is_report = report.is_some();
            if let Target::Direct(to_sid) = &resolved_to {
                quiet = report
                    .as_ref()
                    .is_some_and(|key| key.is_duplicate(&inner.report_wakes, &inner.state, to_sid));
                // A rerouted copy of what the successor already has; a new report is not one.
                if body != original && (report.is_none() || quiet) {
                    if let Some(id) =
                        already_received(&inner.state, &from_sid, to_sid, &original, now)
                    {
                        route_notes.push(tr!("收件者已收到相同訊息，不重複投遞"));
                        return Ok((id, route_notes));
                    }
                }
            }
            inner
                .bus_guard
                .check(&from_sid, &resolved_to, &body, now)
                .map_err(|e| e.to_string())?;
            if quiet {
                route_notes.push(tr!("重複的任務回報，僅存入 inbox，不喚醒收件者"));
            } else if let (Some(key), Target::Direct(to_sid)) = (report, &resolved_to) {
                if kind_wakes_recipient(kind) {
                    inner.report_wakes.insert(key, to_sid.clone());
                }
            }
            if let (false, true, Target::Direct(to_sid)) =
                (is_report, kind_wakes_recipient(kind), &resolved_to)
            {
                let inner = &mut *inner;
                crate::report_dedupe::on_message_to_reporter(
                    &mut inner.report_wakes,
                    &inner.state,
                    to_sid,
                    &from_sid,
                );
            }
            (from_sid, resolved_to, stamped_project_root, quiet)
        };

        let msg_id = fixed_id.unwrap_or_else(|| new_id("msg"));
        let message = BusMessage {
            id: msg_id.clone(),
            from: from_sid.clone(),
            to: resolved_to,
            kind,
            body,
            reply_to,
            ts: now,
            project_root: stamped_project_root,
        };
        if quiet {
            lock(&self.inner).quiet_messages.insert(msg_id.clone());
        }
        self.emit(Event::BusMessage {
            message: message.clone(),
        });

        // A duplicate report is delivered like passive info: inbox and mailbox only.
        let wake_kind = if quiet { MsgKind::Status } else { kind };
        let targets = {
            let mut inner = lock(&self.inner);
            self.collect_delivery_targets(&mut inner, &message, &from_sid, wake_kind)
        };

        for (cwd, sid) in targets.mailbox_dirs {
            // Do not interrupt message delivery if appending to the mailbox fails
            let _ = append_mailbox(&cwd, &sid, &message);
        }

        let all_told = self.send_idle_nudges(&message, targets.idle_targets);
        self.wake_recipients(targets.dormant);
        let reception = targets.reception.map(|r| match r {
            Reception::Woken if !all_told => Reception::NudgeFailed,
            other => other,
        });
        // A quiet duplicate already has its own note.
        if let (false, Some(reception)) = (quiet, reception) {
            route_notes.push(reception.note());
        }

        Ok((msg_id, route_notes))
    }

    fn collect_delivery_targets(
        &self,
        inner: &mut Inner,
        message: &BusMessage,
        from_sid: &str,
        kind: MsgKind,
    ) -> DeliveryTargets {
        let mut woken_by_waiter: HashSet<SessionId> = HashSet::new();
        let waiters = std::mem::take(&mut inner.waiters);
        let mut remaining = Vec::with_capacity(waiters.len());
        let quiet = inner.quiet_messages.contains(&message.id);
        for w in waiters {
            if !quiet && w.matches(&inner.state, message) && w.tx.send(message.clone()).is_ok() {
                woken_by_waiter.insert(w.session.clone());
            } else {
                remaining.push(w);
            }
        }
        inner.waiters = remaining;
        for sid in &woken_by_waiter {
            mark_delivered(inner, sid, &message.id);
            self.advance_inbox_cursor_if_oldest(inner, sid, &message.id);
        }

        let sender_proj = if from_sid == "human" {
            None
        } else {
            inner
                .state
                .infer_sender_project(from_sid)
                .map(str::to_string)
        };

        let mut mailbox_dirs = Vec::new();
        let mut idle_targets = Vec::new();
        let mut busy_nudge_sids = Vec::new();
        let mut dormant = Vec::new();
        let mut reception = None;
        for s in inner.state.sessions.values() {
            if !inner.state.message_matches_session(message, s) {
                continue;
            }
            mailbox_dirs.push((PathBuf::from(&s.cwd), s.id.clone()));

            // Read by the unread reminder once the daemon has resumed it.
            if s.quota_wait.is_some() && kind_wakes_recipient(kind) && s.id != from_sid {
                busy_nudge_sids.push(s.id.clone());
                continue;
            }

            let held_by_limit = s.over_budget || quota_exhausted(&inner.state, &s.id);
            if woken_by_waiter.contains(&s.id) {
                // `handle_bus_send` already warns about the limit; do not contradict it.
                reception = (!held_by_limit).then_some(Reception::TakenByWaiter);
                continue;
            }
            // An ended recipient is already reported when the target is resolved.
            if !s.status.is_live() {
                continue;
            }
            if !kind_wakes_recipient(kind) {
                reception = Some(Reception::InboxOnly);
                continue;
            }
            if s.id == from_sid {
                continue;
            }
            // Told by the unread reminder once it is idle and the limit is gone.
            if held_by_limit {
                busy_nudge_sids.push(s.id.clone());
                continue;
            }
            // A sleeping session is woken even with queued prompts: nothing else would send them.
            let can_take_prompt = match s.status {
                SessionStatus::Sleeping => true,
                SessionStatus::Idle => inner.queues.get(&s.id).is_none_or(|q| q.is_empty()),
                _ => false,
            };
            if !can_take_prompt {
                reception = Some(if s.status == SessionStatus::WaitingApproval {
                    Reception::AfterUserAnswers
                } else {
                    Reception::AfterCurrentWork
                });
                busy_nudge_sids.push(s.id.clone());
                continue;
            }
            if let Some(entry) = inner.sessions.get(&s.id) {
                let proj_tag = cross_project_badge(sender_proj.as_deref(), Some(s.project_root()));
                idle_targets.push(IdleNudgeTarget {
                    sid: s.id.clone(),
                    ctl: entry.ctl.clone(),
                    proj_tag,
                });
                reception = Some(Reception::Woken);
            } else if inner.is_dormant(s) {
                reception = Some(Reception::Resuming);
                dormant.push(s.id.clone());
                // Delivered by the unread reminder once resumed.
                busy_nudge_sids.push(s.id.clone());
            }
        }
        for sid in busy_nudge_sids {
            inner
                .pending_nudge
                .entry(sid)
                .or_default()
                .push(message.id.clone());
        }
        DeliveryTargets {
            mailbox_dirs,
            idle_targets,
            dormant,
            reception: reception.filter(|_| matches!(message.to, Target::Direct(_))),
        }
    }

    /// Resumes dormant recipients in the background (starting an agent is slow), then reminds
    /// them of what is unread.
    fn wake_recipients(self: &Arc<Self>, dormant: Vec<SessionId>) {
        for sid in dormant {
            let shared = Arc::clone(self);
            std::thread::spawn(move || match shared.wake_dormant(&sid) {
                Ok(()) => shared.nudge_unread_if_idle(&sid),
                Err(e) => tracing::warn!("無法喚醒 session {sid}：{e}"),
            });
        }
    }

    /// Returns whether every target took the prompt.
    fn send_idle_nudges(&self, message: &BusMessage, idle_targets: Vec<IdleNudgeTarget>) -> bool {
        let mut all_told = true;
        for IdleNudgeTarget { sid, ctl, proj_tag } in idle_targets {
            self.wake_if_sleeping(&sid, &ctl);
            let reply_hint = match &message.to {
                Target::Direct(_) => format!(
                    "Handle it and reply with ertangle_send (or `ertangle send --to {}`).",
                    message.from
                ),
                _ => "Handle it; call ertangle_inbox for the full inbox, then reply with ertangle_send."
                    .to_string(),
            };
            let nudge = format!(
                "[ertangle bus message {proj_tag}id={} from {} ({})]: {}\n{reply_hint}",
                message.id,
                message.from,
                message.kind.id(),
                message.body,
            );
            // A failed nudge (e.g. process has already exited) does not fail the send
            if ctl.send_input(&nudge).is_ok() {
                mark_delivered(&mut lock(&self.inner), &sid, &message.id);
            } else {
                all_told = false;
                lock(&self.inner)
                    .pending_nudge
                    .entry(sid)
                    .or_default()
                    .push(message.id.clone());
            }
        }
        all_told
    }
}

fn resolve_target_project(
    inner: &Inner,
    from_sid: &str,
    to: &Target,
    project: Option<&str>,
) -> std::result::Result<Option<String>, String> {
    if project == Some("*") {
        if from_sid != "human" {
            return Err(tr!(
                "全域廣播 *:* 僅限人類使用；跨專案廣播請使用 <project>:*"
            ));
        }
        if !matches!(to, Target::Broadcast) {
            return Err(
                "Global prefix `*:` is only supported for `*:*` broadcast; use `<project>:#topic` or `<project>:<target>`"
                    .to_string(),
            );
        }
        return Ok(None);
    }
    if let Some(p) = project {
        return inner.state.resolve_project_root(p).map(Some);
    }
    if from_sid != "human" {
        return Ok(inner
            .state
            .sessions
            .get(from_sid)
            .map(|s| s.project_root().to_string()));
    }
    Ok(match to {
        Target::Direct(t) => {
            let sid = inner
                .state
                .resolve_session_id(t)
                .unwrap_or_else(|| t.clone());
            inner
                .state
                .sessions
                .get(&sid)
                .map(|s| s.project_root().to_string())
        }
        Target::Broadcast | Target::Channel(_) => {
            let def = inner.default_cwd.to_string_lossy().to_string();
            Some(inner.state.resolve_project_root(&def).unwrap_or(def))
        }
    })
}

fn resolve_direct_recipient(
    state: &ertangle_core::State,
    target_proj: Option<&str>,
    target: &str,
) -> std::result::Result<SessionId, String> {
    let Some(proj) = target_proj else {
        return Ok(state
            .resolve_session_id(target)
            .unwrap_or_else(|| target.to_string()));
    };
    match state.resolve_session_in_project(proj, target) {
        Ok(id) => Ok(id),
        Err(err @ ertangle_core::ResolveSessionError::Ambiguous { .. }) => Err(err.to_string()),
        Err(_) => Ok(target.to_string()),
    }
}

fn session_unusable(state: &ertangle_core::State, id: &str) -> bool {
    state.sessions.get(id).is_some_and(|s| !s.status.is_live()) || quota_exhausted(state, id)
}

/// How long an identical rerouted message counts as the same one.
const FORWARD_DEDUPE_MS: u64 = 10 * 60 * 1000;

fn mark_delivered(inner: &mut Inner, session: &str, msg: &str) {
    inner
        .delivered
        .entry(session.to_string())
        .or_default()
        .insert(msg.to_string());
}

/// The id of a recent identical message from `from` to `successor` or one of its predecessors.
fn already_received(
    state: &ertangle_core::State,
    from: &str,
    successor: &str,
    body: &str,
    now: u64,
) -> Option<MsgId> {
    state
        .messages
        .iter()
        .rev()
        .find(|m| {
            m.from == from
                && now.saturating_sub(m.ts) <= FORWARD_DEDUPE_MS
                && strip_reroute_note(&m.body) == body
                && matches!(&m.to, Target::Direct(r)
                    if r == successor || state.successor_of(r) == successor)
        })
        .map(|m| m.id.clone())
}

fn resolve_direct_delivery(
    state: &ertangle_core::State,
    target_proj: Option<String>,
    t: String,
    body: &mut String,
    route_notes: &mut Vec<String>,
) -> std::result::Result<(Target, Option<String>), String> {
    if t.trim().is_empty() {
        return Err(tr!("收件者不可為空"));
    }
    let mut sid = resolve_direct_recipient(state, target_proj.as_deref(), &t)?;
    if session_unusable(state, &sid) {
        let succ = state.successor_of(&sid);
        if succ != sid && !session_unusable(state, &succ) {
            let succ_label = state
                .sessions
                .get(&succ)
                .map(|s| s.label.clone())
                .unwrap_or_else(|| succ.clone());
            *body = format!("(originally to {t}, handed off)\n{body}");
            route_notes.push(tr!(
                "收件者 {t} 已交接，訊息改投給接手的 {succ_label} ({succ})",
                t = t,
                succ_label = succ_label,
                succ = succ
            ));
            sid = succ;
        }
        if session_unusable(state, &sid) {
            let note = if quota_exhausted(state, &sid) {
                tr!(
                    "目標 agent 額度已用完，訊息留在 mailbox，額度恢復前不會被讀取",
                    sid = sid
                )
            } else {
                tr!("對方 {sid} 已結束，訊息不會被讀取", sid = sid)
            };
            route_notes.push(note);
        }
    } else if !state.sessions.contains_key(&sid) {
        route_notes.push(tr!("找不到收件者 {sid}，訊息不會被讀取", sid = sid));
    }
    let recipient_proj = state
        .sessions
        .get(&sid)
        .map(|s| s.project_root().to_string())
        .or(target_proj);
    Ok((Target::Direct(sid), recipient_proj))
}

fn resolve_channel_delivery(
    state: &ertangle_core::State,
    from_sid: &str,
    target_proj: Option<String>,
    ch: &str,
    route_notes: &mut Vec<String>,
) -> std::result::Result<(Target, Option<String>), String> {
    let Some(normalized) = ertangle_core::normalize_channel(ch) else {
        return Err(tr!("頻道名稱不可為空"));
    };
    let has_live_subscriber = state.sessions.values().any(|s| {
        s.id != from_sid
            && s.status.is_live()
            && s.channels.contains(&normalized)
            && target_proj.as_deref() == Some(s.project_root())
    });
    if !has_live_subscriber {
        let proj_label = target_proj
            .as_deref()
            .map(ertangle_core::State::project_name_of)
            .unwrap_or("*");
        route_notes.push(tr!(
            "目前專案 {proj} 無任何活躍 session 訂閱 #{channel}，不會喚醒收件者",
            proj = proj_label,
            channel = normalized
        ));
    }
    Ok((Target::Channel(normalized), target_proj))
}

fn resolve_delivery_target(
    inner: &Inner,
    from_sid: &str,
    to: Target,
    body: &mut String,
    project: Option<&str>,
    route_notes: &mut Vec<String>,
) -> std::result::Result<(Target, Option<String>), String> {
    let target_proj = resolve_target_project(inner, from_sid, &to, project)?;
    match to {
        Target::Direct(t) => {
            resolve_direct_delivery(&inner.state, target_proj, t, body, route_notes)
        }
        Target::Channel(ch) => {
            resolve_channel_delivery(&inner.state, from_sid, target_proj, &ch, route_notes)
        }
        Target::Broadcast => Ok((Target::Broadcast, target_proj)),
    }
}

impl Shared {
    /// On returning to `Idle`, merges messages received while busy that are still unread into a single nudge prompt (T25).
    ///
    /// Messages already covered by `inbox_cursors` (consumed by a waiter or read via `ertangle_inbox`) are skipped;
    /// `over_budget` sessions keep their pending record without sending, and will be nudged on the next `Idle` after raising the limit.
    /// Sessions whose quota is used up keep it too, until the first `Idle` after the reset.
    pub(crate) fn nudge_unread_if_idle(self: &Arc<Self>, sid: &SessionId) {
        let (ids, text) = {
            let mut inner = lock(&self.inner);
            let idle = inner
                .state
                .sessions
                .get(sid)
                .is_some_and(|s| s.status == SessionStatus::Idle && !s.over_budget);
            if !idle || quota_exhausted(&inner.state, sid) {
                return;
            }
            let Some(ids) = inner.pending_nudge.remove(sid) else {
                return;
            };
            let pos = |id: &str| inner.state.messages.iter().position(|m| m.id == id);
            let cursor = inner.state.inbox_cursors.get(sid).and_then(|c| pos(c));
            let delivered = inner.delivered.get(sid);
            let unread: Vec<&BusMessage> = ids
                .iter()
                .filter(|id| !delivered.is_some_and(|d| d.contains(*id)))
                .filter(|id| match (pos(id), cursor) {
                    (Some(i), Some(c)) => i > c,
                    (Some(_), None) => true,
                    (None, _) => false,
                })
                .filter_map(|id| inner.state.messages.iter().find(|m| &m.id == id))
                .collect();
            if unread.is_empty() {
                return;
            }
            let recipient_proj = inner
                .state
                .sessions
                .get(sid)
                .map(|s| s.project_root().to_string());
            let list: Vec<String> = unread
                .iter()
                .map(|m| {
                    let sender_proj = (m.from != "human")
                        .then(|| inner.state.infer_sender_project(&m.from))
                        .flatten();
                    let badge = cross_project_badge(sender_proj, recipient_proj.as_deref());
                    format!("{badge}id={} from {} ({})", m.id, m.from, m.kind.id())
                })
                .collect();
            let text = format!(
                "[ertangle unread reminder] {} message(s) arrived while you were busy or asleep: {}.\nRead them with ertangle_inbox (reply with ertangle_send only if needed; ACK / ANSWER / TASK_DONE need no reply, and do not explain this rule to the user).",
                unread.len(),
                list.join("; "),
            );
            (ids, text)
        };
        if handlers::session::send_prompt(
            self,
            sid,
            &text,
            &[],
            Some(ertangle_core::PROMPT_FROM_ERTANGLE),
        )
        .is_err()
        {
            lock(&self.inner).pending_nudge.insert(sid.clone(), ids);
        }
    }

    pub(crate) fn handle_bus_wait(
        self: &Arc<Self>,
        reply: &ClientTx,
        session: SessionId,
        from: Option<SessionId>,
        reply_to: Option<MsgId>,
        timeout_ms: u64,
        channel: Option<String>,
    ) {
        let sid = self.resolve_session(&session);
        let normalized_channel = channel
            .as_deref()
            .and_then(ertangle_core::normalize_channel);
        // A cross-host ask whose connection already dropped will never be answered (T152b).
        if let Some(msg) = reply_to
            .as_deref()
            .and_then(|r| self.failed_ask_message(&sid, r))
        {
            let _ = reply.send(Frame::Messages {
                messages: vec![msg],
                timed_out: false,
            });
            return;
        }
        let (tx, rx) = mpsc::channel();
        let waiter = Waiter {
            session: sid.clone(),
            from,
            reply_to,
            channel: normalized_channel.clone(),
            tx,
        };

        {
            let mut inner = lock(&self.inner);
            let after = inner.state.inbox_cursors.get(&sid).cloned();
            let unread = inner.state.inbox_for_filtered(
                &sid,
                after.as_deref(),
                normalized_channel.as_deref(),
            );
            let found = unread
                .into_iter()
                .find(|m| !inner.quiet_messages.contains(&m.id) && waiter.matches(&inner.state, m));
            if let Some(found) = found {
                mark_delivered(&mut inner, &sid, &found.id);
                inner.consecutive_wait_timeouts.remove(&sid);
                self.advance_inbox_cursor_if_oldest(&mut inner, &sid, &found.id);
                // Client may have disconnected before reading the reply.
                let _ = reply.send(Frame::Messages {
                    messages: vec![found],
                    timed_out: false,
                });
                return;
            }
            if inner
                .consecutive_wait_timeouts
                .get(&sid)
                .copied()
                .unwrap_or(0)
                >= MAX_CONSECUTIVE_WAIT_TIMEOUTS
            {
                let err_frame = Frame::error("Several waits in a row timed out with no new message; end your turn (Idle) and the daemon wakes you when one arrives (0 token cost)."
                );
                // Client may have disconnected before reading the reply.
                let _ = reply.send(err_frame);
                return;
            }
            inner.waiters.push(waiter);
        }

        let reply = reply.clone();
        let clamped_ms = timeout_ms.clamp(1, MAX_WAIT_MS);
        let shared_weak = Arc::downgrade(self);
        let sid_for_wait = sid;
        std::thread::spawn(move || {
            let received = match rx.recv_timeout(Duration::from_millis(clamped_ms)) {
                Ok(msg) => {
                    if let Some(shared) = shared_weak.upgrade() {
                        lock(&shared.inner)
                            .consecutive_wait_timeouts
                            .remove(&sid_for_wait);
                    }
                    Some(msg)
                }
                Err(_) => {
                    if let Some(shared) = shared_weak.upgrade() {
                        let mut inner = lock(&shared.inner);
                        // Check if deliver_message sent a message between timeout and lock acquisition.
                        if let Ok(msg) = rx.try_recv() {
                            inner.consecutive_wait_timeouts.remove(&sid_for_wait);
                            Some(msg)
                        } else {
                            // Drop receiver while holding the lock so no subsequent deliver_message
                            // can send into this timed-out waiter and swallow a message.
                            drop(rx);
                            let count = inner
                                .consecutive_wait_timeouts
                                .entry(sid_for_wait)
                                .or_insert(0);
                            *count = count.saturating_add(1);
                            None
                        }
                    } else {
                        None
                    }
                }
            };
            let frame = match received {
                Some(msg) => Frame::Messages {
                    messages: vec![msg],
                    timed_out: false,
                },
                None => Frame::Messages {
                    messages: vec![],
                    timed_out: true,
                },
            };
            // Client may have disconnected before reading the reply.
            let _ = reply.send(frame);
        });
    }

    pub(crate) fn handle_bus_inbox(
        self: &Arc<Self>,
        reply: &ClientTx,
        session: String,
        unread_only: bool,
        channel: Option<String>,
    ) {
        let sid = self.resolve_session(&session);
        let normalized_channel = channel
            .as_deref()
            .and_then(ertangle_core::normalize_channel);
        let mut inner = lock(&self.inner);
        let after = if unread_only {
            inner.state.inbox_cursors.get(&sid).cloned()
        } else {
            None
        };
        let messages =
            inner
                .state
                .inbox_for_filtered(&sid, after.as_deref(), normalized_channel.as_deref());
        for m in &messages {
            mark_delivered(&mut inner, &sid, &m.id);
        }
        if unread_only {
            if normalized_channel.is_none() {
                if let Some(last) = messages.last() {
                    let last_id = last.id.clone();
                    self.advance_inbox_cursor(&mut inner, &sid, &last_id);
                }
            } else {
                for m in &messages {
                    self.advance_inbox_cursor_if_oldest(&mut inner, &sid, &m.id);
                }
            }
        }
        // Client may have disconnected before reading the reply.
        let _ = reply.send(Frame::Messages {
            messages,
            timed_out: false,
        });
    }

    pub(crate) fn handle_bus_subscribe(
        self: &Arc<Self>,
        reply: &ClientTx,
        session: SessionId,
        add: Vec<String>,
        remove: Vec<String>,
    ) {
        let sid = self.resolve_session(&session);
        let channels = {
            let inner = lock(&self.inner);
            let Some(sess) = inner.state.sessions.get(&sid) else {
                let err_frame = Frame::error(tr!("找不到 session {sid}", sid = sid));
                // Client may have disconnected before reading the reply.
                let _ = reply.send(err_frame);
                return;
            };
            let mut channels = sess.channels.clone();
            for ch in add {
                if let Some(norm) = ertangle_core::normalize_channel(&ch) {
                    channels.insert(norm);
                }
            }
            for ch in remove {
                if let Some(norm) = ertangle_core::normalize_channel(&ch) {
                    channels.remove(&norm);
                }
            }
            channels
        };
        self.emit(Event::SessionChannels {
            session: sid,
            channels: channels.clone(),
        });
        let list = if channels.is_empty() {
            "(none)".to_string()
        } else {
            channels
                .iter()
                .map(|c| format!("#{c}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let ok_frame = Frame::ok_note(tr!("目前訂閱頻道：{channels}", channels = list));
        // Client may have disconnected before reading the reply.
        let _ = reply.send(ok_frame);
    }
}

/// Mechanism C fallback: appends received messages to `<cwd>/.ertangle/mailbox/<session>.jsonl`.
pub(crate) fn append_mailbox(cwd: &Path, session: &str, msg: &BusMessage) -> Result<()> {
    let dir = cwd.join(".ertangle").join("mailbox");
    fs::create_dir_all(&dir)?;
    let file_path = dir.join(format!("{session}.jsonl"));
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(file_path)?;
    let mut line = serde_json::to_string(msg)?;
    line.push('\n');
    f.write_all(line.as_bytes())?;
    Ok(())
}
