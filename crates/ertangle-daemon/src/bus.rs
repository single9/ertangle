//! Message bus: circuit breaker, waiters, message delivery, and mailbox fallback.

use super::*;
use tr::tr;

fn quota_exhausted(state: &ertangle_core::State, sid: &str) -> bool {
    let now = ertangle_core::now_millis();
    state
        .sessions
        .get(sid)
        .and_then(|session| state.quotas.get(session.kind.id()))
        .is_some_and(|quota| quota.is_reached(now) || quota.max_used_live(now) >= 100.0)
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
        // Handed-off recipients are rerouted to their successor (T24); budget checks apply to the actual recipient (T25).
        let (over_budget_target, quota_blocked_target) = match &to {
            Target::Direct(t) => {
                let inner = lock(&self.inner);
                let target_proj = if let Some(p) = project.as_deref().filter(|p| *p != "*") {
                    inner.state.resolve_project_root(p).ok()
                } else {
                    from.as_deref()
                        .and_then(|f| inner.state.resolve_session_id(f))
                        .and_then(|fid| inner.state.sessions.get(&fid))
                        .map(|s| s.project_root().to_string())
                };
                let sid = match target_proj.as_deref() {
                    Some(proj) => inner
                        .state
                        .resolve_session_in_project(proj, t)
                        .unwrap_or_else(|_| t.clone()),
                    None => inner
                        .state
                        .resolve_session_id(t)
                        .unwrap_or_else(|| t.clone()),
                };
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
                        "已送出訊息 {msg_id} (收件者已超過成本上限 over_budget，拒絕自動喚醒)",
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
    /// * Only `Idle` / `Sleeping` sessions are woken; `Busy` means currently working, so the message stays in
    ///   the inbox and is recorded in `pending_nudge`: once the session returns to `Idle` and queued prompts
    ///   (T19) have drained, [`Self::nudge_unread_if_idle`] merges any still-unread messages into a single nudge
    ///   (each message is nudged at most once; messages already consumed by a waiter or `ertangle_inbox`, or
    ///   sessions that are `over_budget`, are skipped).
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
        mut body: String,
        reply_to: Option<MsgId>,
        project: Option<String>,
    ) -> std::result::Result<(MsgId, Vec<String>), String> {
        let now = now_millis();
        let mut route_notes: Vec<String> = Vec::new();
        let (from_sid, resolved_to, stamped_project_root) = {
            let mut inner = lock(&self.inner);
            let from_sid = from
                .map(|f| inner.state.resolve_session_id(&f).unwrap_or(f))
                .unwrap_or_else(|| "human".into());

            let target_proj: Option<String> = if project.as_deref() == Some("*") {
                if from_sid != "human" {
                    return Err(tr!(
                        "全域廣播 *:* 僅限人類使用；跨專案廣播請使用 <project>:*"
                    ));
                }
                None
            } else if let Some(p) = project.as_deref() {
                Some(inner.state.resolve_project_root(p)?)
            } else if from_sid != "human" {
                inner
                    .state
                    .sessions
                    .get(&from_sid)
                    .map(|s| s.project_root().to_string())
            } else {
                match &to {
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
                }
            };

            let (resolved_to, stamped_project_root) = match to {
                Target::Direct(t) => {
                    if t.trim().is_empty() {
                        return Err(tr!("收件者不可為空"));
                    }
                    let mut sid = if let Some(proj) = target_proj.as_deref() {
                        match inner.state.resolve_session_in_project(proj, &t) {
                            Ok(id) => id,
                            Err(err) if err.starts_with("Ambiguous ") => return Err(err),
                            Err(_) => t.clone(),
                        }
                    } else {
                        inner
                            .state
                            .resolve_session_id(&t)
                            .unwrap_or_else(|| t.clone())
                    };
                    let unusable = |st: &ertangle_core::State, id: &str| {
                        st.sessions.get(id).is_some_and(|s| !s.status.is_live())
                            || quota_exhausted(st, id)
                    };
                    if unusable(&inner.state, &sid) {
                        let succ = inner.state.successor_of(&sid);
                        if succ != sid && !unusable(&inner.state, &succ) {
                            let succ_label = inner
                                .state
                                .sessions
                                .get(&succ)
                                .map(|s| s.label.clone())
                                .unwrap_or_else(|| succ.clone());
                            body = format!("(原收件者 {t}，已交接)\n{body}");
                            route_notes.push(tr!(
                                "收件者 {t} 已交接，訊息改投給接手的 {succ_label} ({succ})",
                                t = t,
                                succ_label = succ_label,
                                succ = succ
                            ));
                            sid = succ;
                        }
                        if unusable(&inner.state, &sid) {
                            if quota_exhausted(&inner.state, &sid) {
                                route_notes.push(tr!(
                                    "目標 agent 額度已用完，訊息留在 mailbox，額度恢復前不會被讀取",
                                    sid = sid
                                ));
                            } else {
                                route_notes
                                    .push(tr!("對方 {sid} 已結束，訊息不會被讀取", sid = sid));
                            }
                        }
                    } else if !inner.state.sessions.contains_key(&sid) {
                        route_notes.push(tr!("找不到收件者 {sid}，訊息不會被讀取", sid = sid));
                    }
                    let recipient_proj = inner
                        .state
                        .sessions
                        .get(&sid)
                        .map(|s| s.project_root().to_string())
                        .or(target_proj);
                    (Target::Direct(sid), recipient_proj)
                }
                Target::Channel(ch) => {
                    let Some(normalized) = ertangle_core::normalize_channel(&ch) else {
                        return Err(tr!("頻道名稱不可為空"));
                    };
                    let has_live_subscriber = inner.state.sessions.values().any(|s| {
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
                    (Target::Channel(normalized), target_proj)
                }
                Target::Broadcast => (Target::Broadcast, target_proj),
            };
            inner
                .bus_guard
                .check(&from_sid, &resolved_to, &body, now)
                .map_err(|e| e.to_string())?;
            (from_sid, resolved_to, stamped_project_root)
        };

        let msg_id = new_id("msg");
        let message = BusMessage {
            id: msg_id.clone(),
            from: from_sid.clone(),
            to: resolved_to.clone(),
            kind,
            body: body.clone(),
            reply_to,
            ts: now,
            project_root: stamped_project_root,
        };
        self.emit(Event::BusMessage {
            message: message.clone(),
        });

        let mut woken_by_waiter: HashSet<SessionId> = HashSet::new();
        let mut idle_targets: Vec<(SessionId, Arc<dyn AgentControl>, Option<String>)> = Vec::new();
        let mut mailbox_dirs: Vec<(PathBuf, String)> = Vec::new();
        {
            let mut inner = lock(&self.inner);
            let waiters = std::mem::take(&mut inner.waiters);
            let mut remaining = Vec::with_capacity(waiters.len());
            for w in waiters {
                if w.matches(&inner.state, &message) && w.tx.send(message.clone()).is_ok() {
                    woken_by_waiter.insert(w.session.clone());
                } else {
                    remaining.push(w);
                }
            }
            inner.waiters = remaining;
            for sid in &woken_by_waiter {
                self.advance_inbox_cursor_if_oldest(&mut inner, sid, &message.id);
            }

            let sender_proj = if from_sid == "human" {
                None
            } else {
                inner
                    .state
                    .infer_sender_project(&from_sid)
                    .map(str::to_string)
            };

            let mut busy_nudge_sids: Vec<SessionId> = Vec::new();
            for s in inner.state.sessions.values() {
                if !inner.state.message_matches_session(&message, s) {
                    continue;
                }
                mailbox_dirs.push((PathBuf::from(&s.cwd), s.id.clone()));

                if !kind_wakes_recipient(kind) || quota_exhausted(&inner.state, &s.id) {
                    continue;
                }
                if s.status == SessionStatus::Busy
                    && s.id != from_sid
                    && !s.over_budget
                    && !woken_by_waiter.contains(&s.id)
                {
                    busy_nudge_sids.push(s.id.clone());
                    continue;
                }
                if s.id == from_sid
                    || s.over_budget
                    || woken_by_waiter.contains(&s.id)
                    || !matches!(s.status, SessionStatus::Idle | SessionStatus::Sleeping)
                    || inner.queues.get(&s.id).is_some_and(|q| !q.is_empty())
                {
                    continue;
                }
                if let Some(entry) = inner.sessions.get(&s.id) {
                    let cross_proj_badge = match (&sender_proj, s.project_root()) {
                        (Some(sp), rp) if sp != rp => {
                            Some(ertangle_core::State::project_name_of(sp).to_string())
                        }
                        _ => None,
                    };
                    idle_targets.push((s.id.clone(), entry.ctl.clone(), cross_proj_badge));
                }
            }
            for sid in busy_nudge_sids {
                inner
                    .pending_nudge
                    .entry(sid)
                    .or_default()
                    .push(message.id.clone());
            }
        }

        for (cwd, sid) in mailbox_dirs {
            // Do not interrupt message delivery if appending to the mailbox fails
            let _ = append_mailbox(&cwd, &sid, &message);
        }

        for (target_sid, ctl, cross_proj_badge) in idle_targets {
            self.wake_if_sleeping(&target_sid, &ctl);
            let reply_hint = match &message.to {
                Target::Direct(_) => format!(
                    "請處理並使用 ertangle_send (或 `ertangle send --to {}`)回覆。",
                    message.from
                ),
                _ => "請處理；可先呼叫 ertangle_inbox 查看完整收件匣，再用 ertangle_send 回覆。"
                    .to_string(),
            };
            let proj_tag = cross_proj_badge
                .as_deref()
                .map(|p| format!("[{p}] "))
                .unwrap_or_default();
            let nudge = format!(
                "[ertangle 匯流排訊息 {proj_tag}id={} 來自 {} ({})]: {}\n{reply_hint}",
                message.id,
                message.from,
                message.kind.id(),
                message.body,
            );
            // Ignore nudge send failure (e.g. process has already exited)
            let _ = ctl.send_input(&nudge);
        }

        Ok((msg_id, route_notes))
    }

    /// On returning to `Idle`, merges messages received while busy that are still unread into a single nudge prompt (T25).
    ///
    /// Messages already covered by `inbox_cursors` (consumed by a waiter or read via `ertangle_inbox`) are skipped;
    /// `over_budget` sessions keep their pending record without sending, and will be nudged on the next `Idle` after raising the limit.
    pub(crate) fn nudge_unread_if_idle(self: &Arc<Self>, sid: &SessionId) {
        let (ids, text) = {
            let mut inner = lock(&self.inner);
            let idle = inner
                .state
                .sessions
                .get(sid)
                .is_some_and(|s| s.status == SessionStatus::Idle && !s.over_budget);
            if !idle {
                return;
            }
            let Some(ids) = inner.pending_nudge.remove(sid) else {
                return;
            };
            let pos = |id: &str| inner.state.messages.iter().position(|m| m.id == id);
            let cursor = inner.state.inbox_cursors.get(sid).and_then(|c| pos(c));
            let unread: Vec<&BusMessage> = ids
                .iter()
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
                    let badge = if m.from == "human" {
                        String::new()
                    } else {
                        match (
                            inner.state.infer_sender_project(&m.from),
                            recipient_proj.as_deref(),
                        ) {
                            (Some(sp), Some(rp)) if sp != rp => {
                                format!("[{}] ", ertangle_core::State::project_name_of(sp))
                            }
                            _ => String::new(),
                        }
                    };
                    format!("{badge}id={} 來自 {} ({})", m.id, m.from, m.kind.id())
                })
                .collect();
            let text = format!(
                "[ertangle 未讀訊息提醒] 你忙碌時收到 {} 則訊息：{}。\n請呼叫 ertangle_inbox 查看 (僅在需要時以 ertangle_send 回覆；收到 ACK / ANSWER / TASK_DONE 不需回覆，亦不需向使用者重複說明規則)。",
                unread.len(),
                list.join("；"),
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
            if let Some(found) = unread.into_iter().find(|m| waiter.matches(&inner.state, m)) {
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
                let err_frame = Frame::error(tr!(
                    "連續多次等待逾時且無新訊息；請結束回合進入 Idle，待對方送出訊息時 daemon 會自動喚醒 (0 token 成本)"
                ));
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
        std::thread::spawn(
            move || match rx.recv_timeout(Duration::from_millis(clamped_ms)) {
                Ok(msg) => {
                    if let Some(shared) = shared_weak.upgrade() {
                        lock(&shared.inner)
                            .consecutive_wait_timeouts
                            .remove(&sid_for_wait);
                    }
                    // Client may have disconnected before reading the reply.
                    let _ = reply.send(Frame::Messages {
                        messages: vec![msg],
                        timed_out: false,
                    });
                }
                Err(_) => {
                    if let Some(shared) = shared_weak.upgrade() {
                        let mut inner = lock(&shared.inner);
                        let count = inner
                            .consecutive_wait_timeouts
                            .entry(sid_for_wait)
                            .or_insert(0);
                        *count = count.saturating_add(1);
                    }
                    // Client may have disconnected before reading the reply.
                    let _ = reply.send(Frame::Messages {
                        messages: vec![],
                        timed_out: true,
                    });
                }
            },
        );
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
