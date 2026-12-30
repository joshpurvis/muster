//! Late replies (PLAN.md §10, docs/MCP.md "Late replies"): the agent a message was delivered to
//! answers it after the turn that received it, for example once a long job finishes (MCP `reply`;
//! `muster reply` inside its session runs that tool).
//!
//! Only that agent may reply, once per message, and only to a message Muster actually typed into
//! it. The answer is stored on the message's row (`agent_messages.answer`) before anything else,
//! then reaches the asker:
//! - an ask still waiting for that message (`ask_agent`, `agent.ask`) returns it as its reply;
//! - a named agent gets it as a new agent message (`[muster msg <new id> …]`, `reply_to` = the
//!   message answered) through `agents::send_checked`, so the origin rule, hop limit, both daily
//!   caps, the spend caps and the injection queue apply, and a stopped agent starts as for any
//!   message;
//! - another Claude or Codex session gets it typed in through its injection queue after a
//!   `[muster reply to msg <id> …]` header, under `send_message`'s Claude origin rule;
//! - a schedule run (or a trigger's, or a "Then…" step) takes it as the run's reply when the
//!   turn left no final message and it brings no origin the message's chain didn't have
//!   (`returnable`): `Returned`, as for a waiting ask, also after the run stopped waiting
//!   (src/schedules: a late reply, as a late final message is);
//! - the human (also through a shell tab) or a schedule otherwise sees it in the sidebar's
//!   message log, with a desktop notification when the human asked.
//!
//! Each answer travels one hop beyond its question. Explicit replies retain both chains'
//! origin checks. Past the hop limit the carrier is a quiet, unanswerable end-of-chain note.
//! An attributed final message is returned by a waiting ask or offered to its sender as a
//! quiet note. The log holds the full text even for senders without quiet delivery. The
//! final message and the one explicit reply settle separately and survive restart (`resume`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agents::{self, Agent, AgentMessage, MsgStatus, Origin, Prov, Route, Source};
use crate::hub::Hub;
use crate::mcp::guard::{Hop, Limit, Refusal};
use crate::model::*;

/// Disposition of the turn's final message, independent of its explicit `reply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinalDelivery {
    Pending,
    Returned,
    Agent { msg: i64 },
    Session { quiet_id: i64 },
    Log { reason: String },
}

/// How a late reply stands. `Pending` and `Delivering` are unfinished (a restart resumes them).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerStatus {
    /// Stored; nothing has taken it yet.
    Pending,
    /// Being delivered to the asker.
    Delivering,
    /// The ask that was waiting for the message returned it, or a schedule run took it as its
    /// reply (`AgentMessage::run_reply`).
    Returned,
    /// Delivered to the asker (`msg` for an agent, `session` for where it was typed).
    Delivered,
    /// In the sidebar's message log only: the human, a shell or a schedule asked.
    Shown,
    /// A guard refused the delivery (`note` says which). Still kept here.
    Refused,
    /// It couldn't be delivered (`note`: the asker is gone, an error). Still kept here.
    Undelivered,
}

/// An agent's later answer to a message, as stored on that message's row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub text: String,
    /// When the agent replied (unix ms).
    pub at: i64,
    /// The session that replied.
    pub from_session: SessionId,
    /// The stricter origin and one hop beyond the question.
    pub origin: Origin,
    pub hop: u32,
    /// Every non-human origin the reply is rooted in: the message's chain and the work the
    /// replier was handling when it replied. The route carries one origin, so a receiver must
    /// accept each of these (a webhook-rooted question answered during scheduled work is both).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub origins: Vec<Origin>,
    pub status: AnswerStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The message that carried it to an asking agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg: Option<i64>,
    /// The session it was typed into.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    /// Sent with wake=false (src/quiet.rs): unless a waiting ask takes it (`returnable`), the
    /// asker gets it at the start of its next turn, as a quiet message, instead of a new turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub quiet: bool,
    /// An end-of-chain note: past the last hop its origin allowed when it was given, so it is
    /// `quiet` whatever the replier asked for (`quiet::Carrier::terminal`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub terminal: bool,
    /// A `terminal` one that was sent to wake the asker. The human is told that it didn't.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wake_lost: bool,
}

impl Answer {
    /// Did it reach whoever asked, or what they read?
    pub fn got_through(&self) -> bool {
        matches!(self.status, AnswerStatus::Returned | AnswerStatus::Delivered | AnswerStatus::Shown)
    }
}

/// The longest a reply waits for an ask that is (or is about to be) waiting for its message to
/// take it. A waiting ask re-checks every second; one still delivering its message (typing it
/// in and confirming it, a few seconds) starts waiting once that returns; one that goes away
/// stops counting at once.
pub const WAITER_MAX: Duration = Duration::from_secs(30);
/// The question is quoted in a delivered reply up to this many characters.
const QUOTE_MAX: usize = 80;

/// What a timed-out ask says about late replies.
pub const TIMED_OUT_NOTE: &str = "no reply yet; the message stays delivered. A later final message is in the message log and can arrive as a quiet note on your next eligible Claude turn. An explicit reply normally comes as a new message, or as a quiet note with wake=false or at the end of the chain. The human sees answers in the sidebar's message log";

/// The asks in progress (in memory: no ask survives a restart): those waiting for a message's
/// turn, and those still delivering theirs (the message id isn't theirs to know yet).
#[derive(Default, Clone)]
pub struct Waiters(Arc<Mutex<ActiveAsks>>);

#[derive(Default)]
struct ActiveAsks {
    next: u64,
    guards: HashMap<u64, WaitKey>,
    changed: tokio::sync::watch::Sender<()>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum WaitKey {
    Msg(i64),
    /// An ask from this session (None: the human) to this agent, before its delivery returned.
    Asking(i64, Option<SessionId>),
}

impl Waiters {
    fn hold(&self, key: WaitKey) -> WaitGuard {
        let mut active = self.0.lock();
        active.next += 1;
        let id = active.next;
        active.guards.insert(id, key);
        WaitGuard { waiters: self.clone(), id }
    }

    /// An ask waits for message `msg` until the guard is dropped.
    pub fn wait(&self, msg: i64) -> WaitGuard {
        self.hold(WaitKey::Msg(msg))
    }

    /// An ask from `from` to agent `agent` is delivering its message (until the guard drops).
    pub fn asking(&self, agent: i64, from: Option<SessionId>) -> WaitGuard {
        self.hold(WaitKey::Asking(agent, from))
    }

    /// Could an ask be (about to be) waiting for message `m`?
    pub fn may_wait(&self, m: &AgentMessage) -> bool {
        self.0.lock().guards.values().any(|key| *key == WaitKey::Msg(m.id)
            || *key == WaitKey::Asking(m.to_agent, m.from_session))
    }

    /// Only an ask already sending when the final became available could own this question.
    /// Each ask registers its exact message id before dropping its sending guard.
    async fn until_final_unclaimed(&self, m: &AgentMessage) {
        let (last, mut changes) = {
            let active = self.0.lock();
            (active.next, active.changed.subscribe())
        };
        loop {
            let waiting = self.0.lock().guards.iter().any(|(&id, &key)| {
                key == WaitKey::Msg(m.id) || (id <= last && key == WaitKey::Asking(m.to_agent, m.from_session))
            });
            if !waiting { return; }
            if changes.changed().await.is_err() { return; }
        }
    }
}

pub struct WaitGuard {
    waiters: Waiters,
    id: u64,
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        let mut g = self.waiters.0.lock();
        g.guards.remove(&self.id);
        g.changed.send_replace(());
    }
}

/// `Registry::msg_status` for an ask waiting on message `msg`: a late reply nothing else has
/// taken yet becomes this ask's reply.
pub fn status(hub: &Hub, msg: i64) -> MsgStatus {
    let mut s = hub.agents().msg_status(hub.store(), msg);
    let Some(m) = hub.store().agent_message(msg).ok().flatten() else { return s };
    if !m.answer.as_ref().is_some_and(|a| returnable(&m, a)) {
        take_final(hub, &m, &s);
        return s;
    }
    let taken = hub.store().update_agent_answer(msg, &[AnswerStatus::Pending, AnswerStatus::Returned], |a| {
        a.status = AnswerStatus::Returned;
        a.note = Some("returned to the ask that was waiting for it".into());
    });
    match taken {
        Ok(Some((before, after))) => {
            if before != after {
                agents::publish_message(hub, msg);
            }
            s.delivered_at.get_or_insert(0);
            s.reply = Some(after.text);
        }
        Ok(None) => take_final(hub, &m, &s),
        Err(e) => tracing::warn!(msg, "taking a late reply: {e:#}"),
    }
    s
}

fn take_final(hub: &Hub, m: &AgentMessage, status: &MsgStatus) {
    if status.reply.is_some() && m.final_delivery == Some(FinalDelivery::Pending) {
        match hub.store().settle_final(m.id, &FinalDelivery::Returned) {
            Ok(true) => agents::publish_message(hub, m.id),
            Ok(false) => {}
            Err(e) => tracing::warn!(msg = m.id, "recording the final message returned to its ask: {e:#}"),
        }
    }
}

/// The route of a reply to `m` from a session whose provenance is `now`. A lead agent's reply
/// (`lead`, `agents::sending_prov`) passes scheduled work on as `lead` (`Origin::lifted`); the
/// hop as for anyone.
pub fn answer_route(m: &AgentMessage, now: Option<Prov>, lead: bool) -> Route {
    let origin = now.map_or(Origin::Human, |p| p.origin);
    let origin = m.origin.max(origin);
    let origin = if lead { origin.lifted() } else { origin };
    agents::outgoing(Some(Prov { origin, hop: m.hop, msg_id: Some(m.id) }))
}

/// The non-human origins a reply to `m` from a session whose provenance is `now` is rooted in
/// (a lead agent's scheduled work as `lead`).
pub fn answer_origins(m: &AgentMessage, now: Option<Prov>, lead: bool) -> Vec<Origin> {
    let mut o: Vec<Origin> = [Some(m.origin), now.map(|p| p.origin)].into_iter().flatten()
        .map(|o| if lead { o.lifted() } else { o })
        .filter(|o| *o != Origin::Human).collect();
    o.sort();
    o.dedup();
    o
}

/// May a waiting ask for `m` take answer `a` as its reply? Only when the answer brings no origin
/// the question's own chain didn't have and is no deeper in the chain than an answer in the
/// question's own turn (one hop on): otherwise it goes the guarded way, as a new message.
fn returnable(m: &AgentMessage, a: &Answer) -> bool {
    // A lead's reply to scheduled work it was asked in is that work passed on (`Origin::lifted`).
    !(m.from_session.is_some() && a.terminal)
        && a.origins.iter().all(|o| *o == m.origin || *o == m.origin.lifted())
        && a.hop <= m.hop.saturating_add(1) // also check routes saved by older backends
}

/// An answer to a quiet offer can arrive before the hook confirming receipt.
fn received(hub: &Hub, caller: SessionId, m: &AgentMessage) -> anyhow::Result<bool> {
    if m.quiet && m.shown_at.is_none() && let Some(run) = hub.session_run(caller)
        && hub.with_run(caller, run, || hub.store().confirm_agent_offer(m.id, run)).transpose()? == Some(true)
    {
        crate::quiet::shown(hub, caller, &crate::quiet::Shown { agent: vec![m.id], ..Default::default() });
        return Ok(true);
    }
    // A hook may have confirmed the offer first.
    Ok(m.reply.is_some() || hub.store().agent_message_delivered_at(m.id)?.is_some()
        || hub.agents().msg_status(hub.store(), m.id).delivered_at.is_some())
}

/// Who asked message `m`, as far as a reply can reach them.
enum Asker {
    Agent(Agent),
    Session(SessionInfo),
    /// Shown in the log only (`human`: the human asked, from a client or a shell tab).
    Log { human: bool },
    Gone(String),
}

fn asker(hub: &Hub, m: &AgentMessage) -> Asker {
    let Some(s) = m.from_session else {
        return Asker::Log { human: m.from == Origin::Human.as_str() };
    };
    // An agent's envelope names it; any other session is `session:<id>`.
    if m.from != format!("session:{s}") {
        return match hub.agents().get(&m.from) {
            // Made after the question: the agent that asked was removed and its name reused.
            Some(a) if a.created_at > m.created_at => {
                Asker::Gone(format!("the agent {} that asked was removed (a newer agent has its name)", m.from))
            }
            Some(a) => Asker::Agent(a),
            None => Asker::Gone(format!("the agent {} that asked no longer exists", m.from)),
        };
    }
    match hub.session(s) {
        Some(i) if i.kind == SessionKind::Shell => Asker::Log { human: true },
        Some(i) if i.state != AgentState::Exited && hub.live_session_ids().contains(&s) => Asker::Session(i),
        _ => Asker::Gone(format!("session {s}, which asked, has ended")),
    }
}

/// The replying agent's name for envelopes (its record may be gone by a resume).
fn replier_name(hub: &Hub, m: &AgentMessage) -> String {
    hub.agents()
        .by_id(m.to_agent)
        .map(|a| a.name)
        .or_else(|| m.to_name.clone())
        .unwrap_or_else(|| format!("agent:{}", m.to_agent))
}

/// The text a reply is delivered with: which message it answers (a header that is always one
/// line: every line break in the quote is a space), then the answer.
pub fn delivered_text(m: &AgentMessage, a: &Answer) -> String {
    let quote: String = m
        .text
        .as_deref()
        .and_then(|t| t.lines().map(str::trim).find(|l| !l.is_empty()))
        .map(|l| l.replace(crate::quiet::LINE_BREAKS, " "))
        .map(|l| {
            let mut q: String = l.chars().take(QUOTE_MAX).collect();
            if l.chars().count() > QUOTE_MAX {
                q.push('…');
            }
            q
        })
        .unwrap_or_default();
    let quote = if quote.is_empty() { String::new() } else { format!(" (\"{quote}\")") };
    if a.terminal {
        return format!("Late reply to your message {}{quote} (end of chain):\n{}", m.id, crate::quiet::answer_body(&a.text, m.id));
    }
    format!("Late reply to your message {}{quote}:\n{}", m.id, a.text)
}

/// The header before a reply typed into a session that isn't a named agent (it has no message
/// row of its own, so no `[muster msg <id> …]` the agents' attribution would act on).
pub fn reply_envelope(msg_id: i64, from: &str, origin: Origin, hop: u32) -> String {
    let from: String = from
        .chars()
        .map(|c| if c.is_whitespace() || c == ']' || c == '[' || c.is_control() { '_' } else { c })
        .collect();
    format!("[muster reply to msg {msg_id} from {from} origin={} hop={hop}]", origin.as_str())
}

/// MCP `reply`: the agent in session `caller` answers message `msg_id` (text already cleaned and
/// checked by the tool). Errors are refusals before anything was stored; once it is stored the
/// result says how it reached the asker, refused deliveries included.
pub async fn reply(hub: &Arc<Hub>, caller: SessionId, msg_id: i64, text: String, wake: bool) -> anyhow::Result<Value> {
    let me = hub.agents().by_session(caller).ok_or_else(|| {
        anyhow::anyhow!("reply answers a message Muster delivered to a named agent, and this session isn't one")
    })?;
    let m = hub
        .store()
        .agent_message(msg_id)?
        .filter(|m| m.to_agent == me.id && m.refused.is_none())
        .ok_or_else(|| anyhow::anyhow!(
            "no message {msg_id} was delivered to you (its id is on its [muster msg <id> …] line)"
        ))?;
    if m.terminal {
        anyhow::bail!("message {msg_id} is an end-of-chain note and cannot be answered with reply");
    }
    if m.answer.is_some() {
        anyhow::bail!("you already replied to message {msg_id}; a message takes one reply");
    }
    if text.trim().is_empty() {
        anyhow::bail!("text must not be empty");
    }
    // A reply kept for the asker's next turn has the quiet size rule, checked before it is
    // stored: once stored, the message has had its one reply (the tool checks it first too).
    if !wake {
        crate::quiet::check_text(&text).map_err(|e| anyhow::anyhow!(e))?;
    }
    if !received(hub, caller, &m)? {
        let arrival = if m.quiet { "at the start of a turn that can take it" } else { "when Muster starts its turn from the queue" };
        anyhow::bail!("message {msg_id} hasn't reached you yet (it is still waiting in your input queue). Watch for [muster msg {msg_id} …] {arrival}, then call reply with msg_id {msg_id}.");
    }
    // The agent this session is now, its lead flag and its provenance, read together: a lead flag
    // turned off meanwhile can't lift newer scheduled work.
    let (now_agent, now) = hub.agents().session_agent_prov(caller);
    let Some(me) = now_agent.filter(|a| a.id == me.id) else {
        anyhow::bail!("this session is no longer the agent {} that message {msg_id} was delivered to", me.name);
    };
    let lead = agents::is_lead(&me);
    let route = answer_route(&m, now, lead);
    let origins = answer_origins(&m, now, lead);
    let terminal = crate::quiet::end_of_chain(route.origin, route.hop);
    // Lead work can't wait for a later turn (only a lead turn could show it): a quiet reply that
    // would wait for one is refused before it is stored, so the message's one reply is still
    // there for wake=true. One shown in the message log (the human or a schedule asked) or that
    // can't be delivered waits for no turn. Neither does one a waiting ask takes, but that case
    // is rare and is refused too: the retry with wake=true still reaches the ask.
    if !wake && !terminal
        && matches!(asker(hub, &m), Asker::Agent(_) | Asker::Session(_))
        && let Err(no) = crate::quiet::check_quiet_origin(route.origin)
    {
        crate::blocked::reply_refused(hub, caller, &m, &no).await;
        return Err(no.into());
    }
    // Kept for a later turn, it carries one origin to check when that turn takes it: a reply
    // rooted in two kinds of unattended work goes the waking way, checked against both now.
    if !wake && origins.len() > 1 {
        let list: Vec<&str> = origins.iter().map(Origin::as_str).collect();
        anyhow::bail!(
            "this reply is rooted in two kinds of unattended work ({}), and only a reply sent now is checked against both: send it with wake=true",
            list.join(" and ")
        );
    }
    let answer = Answer {
        text,
        at: now_ms(),
        from_session: caller,
        origin: route.origin,
        hop: route.hop,
        origins,
        status: AnswerStatus::Pending,
        note: None,
        msg: None,
        session: None,
        quiet: !wake || terminal,
        terminal,
        wake_lost: wake && terminal,
    };
    keep(hub, msg_id, &answer)?;
    // In its own task, so a caller that goes away doesn't leave it half delivered, or the human
    // unaware that the hop limit stopped it (`finish`).
    let h = hub.clone();
    let returnable = returnable(&m, &answer);
    let done = tokio::spawn(async move {
        // An ask waiting for this message (or about to) takes it at its next check.
        let start = tokio::time::Instant::now();
        while returnable
            && start.elapsed() < WAITER_MAX
            && h.replies.may_wait(&m)
            && current(&h, msg_id).is_some_and(|a| a.status == AnswerStatus::Pending)
        {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        finish(&h, msg_id).await
    })
    .await??;
    Ok(result_json(msg_id, &done))
}

/// Store the answer, charging the replier's send slot (MCP's rate limit) under the limiter's
/// lock: a reply over the limit isn't stored, and one that lost to another reply isn't charged
/// (nothing else can take a slot in between, so the refund is this reply's own). The charge is
/// saved after the answer: a restart in between leaves the reply uncharged, never charged and lost.
fn keep(hub: &Hub, msg_id: i64, answer: &Answer) -> anyhow::Result<()> {
    let store = || hub.store().set_agent_answer(msg_id, answer);
    let stored = match hub.mcp() {
        Some(st) => crate::mcp::tools::with_send_slot(&st, answer.from_session, || {
            let r = store();
            let charged = matches!(r, Ok(true));
            (r, charged)
        })
        .map_err(|e| anyhow::anyhow!(e))?,
        None => store(),
    };
    if !stored? {
        anyhow::bail!("you already replied to message {msg_id}; a message takes one reply");
    }
    agents::publish_message(hub, msg_id);
    Ok(())
}

fn current(hub: &Hub, msg: i64) -> Option<Answer> {
    hub.store().agent_message(msg).ok().flatten().and_then(|m| m.answer)
}

/// What the replier is told.
fn result_json(msg_id: i64, a: &Answer) -> Value {
    json!({
        "msg_id": msg_id,
        "status": a.status,
        "delivered": a.got_through(),
        "note": a.note,
        "delivered_as": a.msg,
        "session_id": a.session,
        "origin": a.origin,
        "hop": a.hop,
    })
}

/// Deliver message `msg_id`'s pending late reply to its asker, unless something took it already.
/// Returns the reply as it stands afterwards. The ledger of blocked work hears here how it ended,
/// so that never depends on who called, or on whether they are still there.
pub async fn finish(hub: &Arc<Hub>, msg_id: i64) -> anyhow::Result<Answer> {
    let claimed = hub.store().update_agent_answer(msg_id, &[AnswerStatus::Pending], |a| a.status = AnswerStatus::Delivering)?;
    let m = hub.store().agent_message(msg_id)?.ok_or_else(|| anyhow::anyhow!("message {msg_id} is gone"))?;
    let Some((_, mut a)) = claimed else {
        let a = m.answer.clone().ok_or_else(|| anyhow::anyhow!("message {msg_id} is gone"))?;
        if a.status == AnswerStatus::Returned { crate::blocked::reply_taken(hub, &m, &a).await }
        return Ok(a);
    };
    let card = hub.store().card_source(msg_id)?;
    let limit = if let Some(source) = &card {
        a.status = AnswerStatus::Returned;
        a.note = Some(crate::card_writer::receipt(hub, source, msg_id, a.at)?);
        None
    } else { deliver(hub, &m, &mut a).await };
    crate::blocked::reply_ended(hub, &m, &a, limit).await?;
    agents::publish_message(hub, msg_id);
    if card.is_some() {
        hub.card_work.notify_one();
    } else if a.status == AnswerStatus::Returned {
        // Taken by a schedule run after it stopped waiting: its note and its history line.
        crate::schedules::on_reply(hub, msg_id);
    }
    Ok(a)
}

/// `no` kept `a` from `to`: say so on it, and return the limit that did it. An end-of-chain answer can
/// only go as a quiet note. When that is all that is in the way, the hop limit is the reason: one hop
/// earlier the answer would have gone as a message.
fn refused(a: &mut Answer, to: &str, agents::Refused(why, limit): agents::Refused) -> Option<Limit> {
    a.status = AnswerStatus::Refused;
    if !a.terminal || !matches!(limit, Some(Limit::LeadWait | Limit::Waiting)) {
        a.note = Some(format!("not delivered to {to}: {why}"));
        return limit;
    }
    // wake=true can't help here.
    let why = [". Send it with wake=true", "; send with wake=true"].iter().fold(why.as_str(), |w, advice| w.split(advice).next().unwrap_or(w));
    let hop = Hop { origin: a.origin, hop: a.hop };
    a.note = Some(format!("not delivered to {to}: {} It can only go as a quiet end-of-chain note, and {why}. The answer is in the message log.",
        crate::mcp::guard::too_deep(hop)));
    Some(Limit::Hop(hop))
}

/// Deliver `a` (a reply to `m`) to whoever asked `m`, and give it its final status. Returns the limit
/// that stopped it, if one did.
async fn deliver(hub: &Arc<Hub>, m: &AgentMessage, a: &mut Answer) -> Option<Limit> {
    let from = replier_name(hub, m);
    let carrier = crate::quiet::Carrier::Reply { to: m.id, terminal: a.terminal };
    let guard_hop = if a.quiet { carrier.guard_hop(a.origin, a.hop) } else { a.hop };
    let set = |a: &mut Answer, status: AnswerStatus, note: String| {
        a.status = status;
        a.note = Some(if a.terminal && status == AnswerStatus::Delivered {
            format!("delivered as an end-of-chain note: {note}")
        } else { note });
    };
    match asker(hub, m) {
        // A schedule run's message whose turn left no final message: the reply is the run's, as
        // it would have been had the run still waited (`status`), under the same rule.
        Asker::Log { human: false } if crate::schedules::is_run_sender(&m.from) && m.reply.is_none() && returnable(m, a) => {
            set(a, AnswerStatus::Returned, "taken as the reply of its schedule's run".into());
        }
        Asker::Log { human } => {
            let who = if human { "the human".to_string() } else { m.from.clone() };
            set(a, AnswerStatus::Shown, format!("{who} asked: shown in the sidebar's message log"));
            if human {
                let first = a.text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
                crate::notify::alert(&format!("{from} replied to message {}", m.id), first);
            }
        }
        Asker::Gone(why) => set(a, AnswerStatus::Undelivered, format!("not delivered: {why}")),
        Asker::Agent(to) if to.id == m.to_agent => {
            set(a, AnswerStatus::Undelivered, "not delivered: an agent can't message itself".into());
        }
        Asker::Agent(to) => {
            let text = delivered_text(m, a);
            // The route carries one origin: the asker must accept every one the reply is rooted in.
            if let Some(no) = a.origins.iter().find_map(|o| {
                crate::mcp::guard::check_agent_delivery(&to.name, &to.accepts_origins, *o, guard_hop, Default::default(), Some(&m.from)).err()
            }) {
                let route = Route { origin: a.origin, hop: a.hop, reply_to: Some(m.id) };
                let sender = hub.agents().by_id(m.to_agent).and_then(|r| r.session_id).unwrap_or(a.from_session);
                agents::record_refused(hub, &agents::message_record(&to, &from, Some(sender), route, &text), &no.why);
                return refused(a, &to.name, no.into());
            }
            let sender = hub.agents().by_id(m.to_agent).and_then(|r| r.session_id).unwrap_or(a.from_session);
            if a.quiet {
                // Kept for the asker's next turn (src/quiet.rs), with the reply's own route:
                // `agents::quiet` checks it against the asker's accepted origins and the hop
                // limit, as `send_checked` does below.
                let out = agents::Outgoing {
                    agent: to.name.clone(),
                    agent_id: Some(to.id),
                    text,
                    from: from.clone(),
                    from_session: Some(sender),
                    route: Route { origin: a.origin, hop: a.hop, reply_to: Some(m.id) },
                };
                if a.origins.len() > 1 {
                    return refused(a, &to.name, agents::Refused("no quiet turn can take both of its unattended origins".into(), Some(Limit::Waiting)));
                }
                match agents::quiet_carrier(hub, out, None, carrier).await {
                    Ok(q) => {
                        a.msg = Some(q.msg_id);
                        a.session = q.session_id;
                        set(a, AnswerStatus::Delivered, format!("waits for {}'s next turn that can take it, as message {}", to.name, q.msg_id));
                    }
                    Err(e) => match e.downcast::<agents::Refused>() {
                        Ok(no) => return refused(a, &to.name, no),
                        Err(e) => set(a, AnswerStatus::Undelivered, format!("not delivered to {}: {e:#}", to.name)),
                    },
                }
                return None;
            }
            // send_checked routes one hop past this provenance: the reply's own route.
            let prov = Prov { origin: a.origin, hop: a.hop.saturating_sub(1), msg_id: Some(m.id) };
            match agents::send_checked(hub, &to, text.clone(), from.clone(), Some(sender), Some(prov), None).await {
                Ok((d, _)) => {
                    a.msg = Some(d.msg_id);
                    a.session = Some(d.session_id);
                    set(a, AnswerStatus::Delivered, format!("delivered to {} as message {}", to.name, d.msg_id));
                }
                Err(e) if e.downcast_ref::<crate::inject::DeliveryPending>().is_some() => {
                    a.msg = hub.store().find_answer_delivery(to.id, m.id, &from, &text).ok().flatten();
                    set(a, AnswerStatus::Delivered, format!("queued for {}; Muster is confirming its delivery", to.name));
                }
                Err(e) => match e.downcast::<agents::Refused>() {
                    Ok(no) => return refused(a, &to.name, no),
                    Err(_) if hub.is_shutting_down() => interrupted(a),
                    Err(e) => set(a, AnswerStatus::Undelivered, format!("not delivered to {}: {e:#}", to.name)),
                },
            }
        }
        Asker::Session(s) => {
            let to = format!("session {}", s.id);
            if let Err(no) = crate::agy_switch::check(hub, s.kind) {
                return refused(a, &to, no.into());
            }
            let claude = std::iter::once(a.origin).chain(a.origins.iter().copied());
            if let Some(no) = claude.map(|o| crate::mcp::guard::check_session_route(s.kind, o, guard_hop, Some(&m.from))).find_map(Result::err) {
                return refused(a, &to, no.into());
            }
            if a.quiet {
                // Kept once per answered message (`quiet_messages.late_reply_to`): a resumed
                // delivery finds the row a previous backend stored. `send_session` checks the
                // final route (the hop limit, the plain Claude rule) and binds it to this run.
                let route = Route { origin: a.origin, hop: a.hop, reply_to: Some(m.id) };
                match crate::quiet::send_session(hub, &s, from.clone(), Some(a.from_session), route, delivered_text(m, a), None, carrier) {
                    Ok(_) => {
                        a.session = Some(s.id);
                        set(a, AnswerStatus::Delivered, format!("waits for session {}'s next turn that can take it", s.id));
                    }
                    Err(e) => match e.downcast::<Refusal>() {
                        // The one way it had left.
                        Ok(no) if a.terminal => return refused(a, &to, no.into()),
                        Ok(no) => set(a, AnswerStatus::Undelivered, format!("not delivered to {to}: {no}")),
                        Err(e) => set(a, AnswerStatus::Undelivered, format!("not delivered to {to}: {e:#}")),
                    },
                }
                return None;
            }
            let text = format!("{}\n{}", reply_envelope(m.id, &from, a.origin, a.hop), delivered_text(m, a));
            let source = Source::Chain(Prov { origin: a.origin, hop: a.hop, msg_id: None });
            let log_from = format!("session:{}", a.from_session);
            match crate::inject::send(hub, s.id, text, crate::inject::SendMode::Queue, log_from, source).await {
                Ok(_) => {
                    a.session = Some(s.id);
                    set(a, AnswerStatus::Delivered, format!("typed into session {} ({})", s.id, s.name));
                }
                Err(e) if e.downcast_ref::<crate::inject::DeliveryPending>().is_some() => {
                    a.session = Some(s.id);
                    set(a, AnswerStatus::Delivered, format!("queued for session {}; Muster is confirming its delivery", s.id));
                }
                Err(_) if hub.is_shutting_down() => interrupted(a),
                Err(e) => set(a, AnswerStatus::Undelivered, format!("not delivered to {to}: {e:#}")),
            }
        }
    }
    None
}

/// Settle an attributed final message. While an ask is delivering or waiting, let its status
/// read claim the text. A cancelled or timed-out ask drops its guards without claiming it.
pub(crate) async fn finish_final(hub: &Hub, id: i64) -> anyhow::Result<()> {
    let Some(m) = hub.store().agent_message(id)? else { return Ok(()) };
    if m.final_delivery != Some(FinalDelivery::Pending) { return Ok(()); }
    if hub.replies.may_wait(&m) {
        hub.replies.until_final_unclaimed(&m).await;
        if hub.store().agent_message(id)?.and_then(|m| m.final_delivery) != Some(FinalDelivery::Pending) {
            return Ok(());
        }
    }
    // The ask may have claimed the answer just before dropping its guard. Carrier insertion
    // and the change from pending are one transaction, including across restart.
    let Some(reply) = &m.reply else { return Ok(()) };
    let route = agents::outgoing(Some(Prov { origin: m.origin, hop: m.hop, msg_id: Some(id) }));
    let end = if crate::quiet::end_of_chain(route.origin, route.hop) { "End of chain — " } else { "" };
    let text = format!("{end}Answer to your message {id} (its turn's final message):\n{}", crate::quiet::answer_body(reply, id));
    let from = replier_name(hub, &m);
    let carrier = crate::quiet::Carrier::Final(id);
    let result = match asker(hub, &m) {
        Asker::Agent(to) if to.id != m.to_agent => {
            let out = agents::Outgoing { agent: to.name, agent_id: Some(to.id), text, from,
                from_session: m.to_session, route };
            agents::quiet_carrier(hub, out, None, carrier).await.map(|_| ())
        }
        Asker::Session(to) => crate::quiet::send_session(hub, &to, from, m.to_session,
            route, text, None, carrier).map(|_| ()),
        Asker::Gone(why) => Err(anyhow::anyhow!(why)),
        _ => Err(anyhow::anyhow!("shown in the sender's message log")),
    };
    if let Err(e) = result {
        hub.store().settle_final(id, &FinalDelivery::Log { reason: format!("{e:#}") })?;
    }
    agents::publish_message(hub, id);
    Ok(())
}

/// A delivery the backend's shutdown cut off before it reached a queue: pending again, so the
/// next backend sends it (`resume`).
fn interrupted(a: &mut Answer) {
    a.status = AnswerStatus::Pending;
    a.note = Some("a backend restart interrupted its delivery; it is sent when Muster is back".into());
}

/// The explicit replies a previous backend stored but didn't finish. Read at daemon start before
/// the server takes requests, so none of this backend's own deliveries is among them.
pub fn unfinished(hub: &Hub) -> Vec<i64> {
    hub.store().unfinished_agent_answers().unwrap_or_else(|e| {
        tracing::warn!("reading unfinished late replies: {e:#}");
        Vec::new()
    })
}

pub async fn resume_finals(hub: &Hub, ids: Vec<i64>) {
    for id in ids {
        if let Err(e) = finish_final(hub, id).await {
            tracing::warn!(msg = id, "finishing final-message delivery: {e:#}");
        }
    }
}

/// At daemon start: deliver the late replies in `ids` (`unfinished`).
pub async fn resume(hub: &Arc<Hub>, ids: Vec<i64>) {
    for id in ids {
        if let Err(e) = resume_one(hub, id).await {
            tracing::warn!(msg = id, "finishing a late reply: {e:#}");
        }
    }
}

async fn resume_one(hub: &Arc<Hub>, id: i64) -> anyhow::Result<()> {
    let Some(m) = hub.store().agent_message(id)? else { return Ok(()) };
    let Some(a) = m.answer.clone() else { return Ok(()) };
    if a.status == AnswerStatus::Delivering {
        // The restart came while it was being delivered: what got through? A quiet one kept for
        // a session is found by its link to this message, even after that session ended.
        let session_carrier = match (a.quiet, m.from_session) {
            (true, Some(s)) => hub.store().quiet_session_carrier(s, m.id)?,
            _ => None,
        };
        let carrier_session = session_carrier.as_ref().map(|c| c.to_session);
        let outcome = if let Some(c) = session_carrier {
            Some(carried(c.shown_at, c.dropped.as_deref(), None, &format!("session {}", c.to_session)))
        } else {
            match asker(hub, &m) {
                Asker::Agent(to) => {
                    match hub.store().find_answer_delivery(to.id, m.id, &replier_name(hub, &m), &delivered_text(&m, &a))? {
                        None => None,
                        Some(n) => match hub.store().agent_message(n)? {
                            // Kept for a later turn: what became of it.
                            Some(c) if c.quiet => {
                                let expired = c.expired_at.map(|_| "expired");
                                Some(carried(c.shown_at, expired, Some(n), &to.name))
                            }
                            Some(c) if c.reply.is_some()
                                || hub.store().agent_message_delivered_at(n)?.is_some()
                                || crate::inject::holds_message(hub, n) =>
                            {
                                Some((AnswerStatus::Delivered, Some(n), format!("delivered to {} as message {n}", to.name)))
                            }
                            // Recorded, but the restart came before it was queued: nothing will type
                            // it in. Drop that row (as a failed delivery does) and send it again.
                            // So too when it was refused, and the restart came before the reply said
                            // so: the check that is made again names the limit, for the human.
                            _ => {
                                hub.store().delete_agent_message(n)?;
                                None
                            }
                        },
                    }
                }
                // Not kept (looked up above): `finish` keeps it now.
                Asker::Session(_) if a.quiet => None,
                // Its queue may have it: typing it again could show it twice.
                Asker::Session(s) => Some((AnswerStatus::Undelivered, None, format!(
                    "a backend restart interrupted typing it into session {}; it may not have arrived", s.id
                ))),
                _ => None,
            }
        };
        let changed = match outcome {
            Some((status, msg, note)) => {
                let (msg, session) = (msg.or(a.msg), carrier_session.or(a.session));
                let done = Answer { status, msg, session, note: Some(note), ..a.clone() };
                crate::blocked::reply_ended(hub, &m, &done, None).await?
            }
            None => hub.store().update_agent_answer(id, &[AnswerStatus::Delivering], |x| x.status = AnswerStatus::Pending)?.is_some(),
        };
        if changed {
            agents::publish_message(hub, id);
        }
    }
    // Earlier backends saved the replier’s turn depth on pending replies. Once recovery
    // has ruled out an existing carrier, deliver any still-pending answer on its question’s route.
    // One that ended its chain then still does, however many hops this backend allows.
    let hop = m.hop.saturating_add(1);
    let terminal = crate::quiet::end_of_chain(a.origin, hop) || (a.terminal && a.hop == hop);
    if a.hop != hop || a.terminal != terminal || (terminal && !a.quiet) {
        hub.store().update_agent_answer(id, &[AnswerStatus::Pending], |answer| {
            answer.hop = hop;
            answer.terminal = terminal;
            answer.quiet |= terminal;
        })?;
    }
    finish(hub, id).await?;
    Ok(())
}

/// The outcome of a quiet late reply from its carrier's state (`resume_one`): kept and waiting
/// or shown is delivered; expired or dropped (`gone`: why) is not. `to`: who it was kept for.
fn carried(shown_at: Option<i64>, gone: Option<&str>, msg: Option<i64>, to: &str) -> (AnswerStatus, Option<i64>, String) {
    let as_msg = msg.map(|n| format!(" as message {n}")).unwrap_or_default();
    match (shown_at, gone) {
        (Some(_), _) => (AnswerStatus::Delivered, msg, format!("shown to {to} at the start of a turn{as_msg}")),
        (None, Some("expired")) => (AnswerStatus::Undelivered, msg, format!("not delivered: it expired before a turn of {to} took it")),
        (None, Some(why)) => (AnswerStatus::Undelivered, msg, format!("not delivered: {why}")),
        (None, None) => (AnswerStatus::Delivered, msg, format!("waits for {to}'s next turn that can take it{as_msg}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Arc<Hub> {
        let store = crate::store::Store::open_memory().unwrap();
        let ws = store.insert_workspace("repo", "/w/repo", false, 0).unwrap();
        let mut ch = crate::mcp::guard::test_channel(0);
        ch.workspace_id = ws;
        store.insert_channel(&ch).unwrap();
        for kind in [SessionKind::Shell, SessionKind::Claude, SessionKind::Codex, SessionKind::Codex] {
            let mut info = crate::mcp::guard::test_session(0, None);
            info.kind = kind;
            store.insert_session(&crate::store::StoredSession { info, extra_args: vec![] }).unwrap();
        }
        let cfg = crate::hub::HubConfig {
            port: 0,
            client_token: "t".into(),
            muster_bin: std::path::PathBuf::from("/bin/true"),
            terminal_host: None,
            openrouter_key: None,
        };
        Hub::new(cfg, store).unwrap()
    }

    /// A named agent `name` of `kind` linked to session `sid`.
    fn agent(hub: &Hub, name: &str, kind: SessionKind, sid: SessionId) -> Agent {
        agent_accepting(hub, name, kind, sid, None)
    }

    fn agent_accepting(hub: &Hub, name: &str, kind: SessionKind, sid: SessionId, accepts: Option<Vec<Origin>>) -> Agent {
        let a = agents::create(hub, agents::NewAgent {
            working_location: None,
            account_profile: None,
            provider: None,
            name: name.into(),
            kind: Some(kind),
            model: None,
            effort: None,
            persona: None,
            accepts,
            permissions: None,
            autostart: false,
            sleep_after_min: None,
        })
        .unwrap();
        hub.agents().link_session(hub.store(), a.id, Some(sid)).unwrap();
        hub.agents().by_id(a.id).unwrap()
    }

    /// A message to `to` from `from` (label, session), delivered unless `queued`.
    fn msg(hub: &Hub, to: &Agent, from: &str, from_session: Option<SessionId>, origin: Origin, hop: u32, queued: bool) -> i64 {
        let route = Route { origin, hop, reply_to: None };
        let m = agents::message_record(to, from, from_session, route, "run the benchmarks\nand report");
        let id = hub.store().insert_agent_message(&m).unwrap();
        if !queued {
            hub.store().set_agent_message_delivered(id, now_ms() - 60_000).unwrap();
        }
        id
    }

    fn answer_of(hub: &Hub, id: i64) -> Answer {
        hub.store().agent_message(id).unwrap().unwrap().answer.unwrap()
    }

    #[tokio::test]
    async fn daily_cap_own_answers_reach_the_asking_agent_at_the_limit() {
        let hub = fixture();
        let manager = agent(&hub, "manager", SessionKind::Claude, 2);
        let worker = agent(&hub, "worker", SessionKind::Codex, 3);
        let st = Arc::new(crate::mcp::McpState::new(crate::mcp::backend::HubBackend(hub.clone())));
        hub.set_mcp(Arc::downgrade(&st));
        let ask = msg(&hub, &worker, "manager", Some(2), Origin::Human, 0, false);
        let oldest = now_ms() - 3_600_000;
        let mut prompt = agents::message_record(&manager, "human", None, agents::outgoing(None), "Review");
        for i in 0..crate::mcp::guard::AGENT_DAILY_PROMPT_CAP {
            prompt.created_at = oldest + i as i64;
            hub.store().insert_agent_message(&prompt).unwrap();
        }
        let tell = |text| crate::mcp::call_as(&hub, 3, "tell_agent", json!({"agent":"manager", "text":text, "wake":false}));
        hub.agents().set_prov(3, Some(Prov { msg_id: Some(ask), origin: Origin::Human, hop: 0 })).unwrap();
        tell("work finished").await.unwrap();
        let turn = crate::quiet::take(&hub, 2, None).await.unwrap();
        assert!(turn["context"].as_str().unwrap().contains("work finished"), "{turn}");
        // Even a reply to the manager's own ask must pass the origin and hop checks.
        for (origin, hop, reason) in [(Origin::Schedule, 0, "accepts only human"), (Origin::Human, crate::mcp::guard::MAX_AGENT_HOPS_HUMAN, "too deep")] {
            hub.agents().set_prov(3, Some(Prov { msg_id: Some(ask), origin, hop })).unwrap();
            let err = tell("work finished").await.unwrap_err();
            assert!(err.contains(reason), "{err}");
        }
        hub.agents().set_prov(3, None).unwrap();
        let err = tell("new work").await.unwrap_err();
        let cutoff = oldest + crate::mcp::guard::AGENT_CAP_WINDOW_MS;
        let time = jiff::Timestamp::from_millisecond(cutoff).unwrap().to_zoned(jiff::tz::TimeZone::system());
        assert_eq!(err, format!("agent manager already got 200 new messages in the last 24 hours (cap 200; answers to its own messages don't count). Retry after {}, or use note_append to leave an update in a shared note that manager reads.", time.strftime("%F %T%.3f %Z")));
        let call = |sid, name, args| crate::mcp::call_as(&hub, sid, name, args);
        let note: Value = serde_json::from_str(&call(2, "note_write", json!({"title":"Reports","text":"Today"})).await.unwrap()).unwrap();
        let id = &note["note_id"];
        call(3, "note_append", json!({"note_id":id, "text":"Review complete"})).await.unwrap();
        let read: Value = serde_json::from_str(&call(2, "note_read", json!({"note_id":id})).await.unwrap()).unwrap();
        assert_eq!(read["text"].as_str().unwrap().lines().last(), Some("Review complete"));
        // At the reported instant the oldest row still counts. One millisecond later it drops out.
        let store = hub.store();
        let cap = crate::mcp::guard::AGENT_DAILY_PROMPT_CAP;
        assert!(store.insert_agent_message_capped(&prompt, oldest, cap, None).unwrap().is_err());
        assert!(store.insert_agent_message_capped(&prompt, oldest + 1, cap, None).unwrap().is_ok());
    }

    #[tokio::test]
    async fn only_the_receiving_agent_replies_once_to_what_it_received() {
        let hub = fixture();
        let scout = agent(&hub, "scout", SessionKind::Codex, 3);
        let other = agent(&hub, "other", SessionKind::Codex, 4);
        let m = msg(&hub, &scout, "human", None, Origin::Human, 0, false);
        // Not an agent, another agent, an unknown id, a queued message.
        let e = reply(&hub, 2, m, "x".into(), true).await.unwrap_err().to_string();
        assert!(e.contains("isn't one"), "{e}");
        let e = reply(&hub, 4, m, "x".into(), true).await.unwrap_err().to_string();
        assert!(e.contains("no message"), "{e}");
        let e = reply(&hub, 3, 999, "x".into(), true).await.unwrap_err().to_string();
        assert!(e.contains("no message"), "{e}");
        let queued = msg(&hub, &scout, "human", None, Origin::Human, 0, true);
        let e = reply(&hub, 3, queued, "x".into(), true).await.unwrap_err().to_string();
        assert!(e.contains("hasn't reached you"), "{e}");
        // A refused message was never delivered.
        let mut r = agents::message_record(&scout, "human", None, Route { origin: Origin::Human, hop: 0, reply_to: None }, "no");
        r.to_session = Some(3);
        let refused = hub.store().insert_refused_agent_message(&r, "cap").unwrap();
        assert!(reply(&hub, 3, refused, "x".into(), true).await.unwrap_err().to_string().contains("no message"));
        // The human asked: the answer is kept and shown in the log.
        let v = reply(&hub, 3, m, "all green".into(), true).await.unwrap();
        assert_eq!(v["status"], "shown", "{v}");
        let a = answer_of(&hub, m);
        assert_eq!((a.text.as_str(), a.status, a.origin, a.hop), ("all green", AnswerStatus::Shown, Origin::Human, 1));
        let e = reply(&hub, 3, m, "again".into(), true).await.unwrap_err().to_string();
        assert!(e.contains("already replied"), "{e}");
        assert_eq!(answer_of(&hub, m).text, "all green");
        let _ = other;
    }

    #[test]
    fn a_reply_keeps_the_stricter_origin_and_the_questions_hop_plus_one() {
        let hub = fixture();
        let scout = agent(&hub, "scout", SessionKind::Codex, 3);
        let id = msg(&hub, &scout, "ada", Some(2), Origin::Human, 2, false);
        let m = hub.store().agent_message(id).unwrap().unwrap();
        assert_eq!(answer_route(&m, None, false), Route { origin: Origin::Human, hop: 3, reply_to: Some(id) });
        // Replying while it handles a scheduled message: the reply is unattended work too.
        let sched = Prov { origin: Origin::Schedule, hop: 0, msg_id: Some(1) };
        assert_eq!(answer_route(&m, Some(sched), false), Route { origin: Origin::Schedule, hop: 3, reply_to: Some(id) });
        let deep = Prov { origin: Origin::Human, hop: 8, msg_id: None };
        assert_eq!(answer_route(&m, Some(deep), false).hop, 3);
    }

    #[tokio::test]
    async fn a_reply_to_an_agent_follows_its_policy_and_hop_limit() {
        let hub = fixture();
        let scout = agent(&hub, "scout", SessionKind::Codex, 3);
        let ada = agent(&hub, "ada", SessionKind::Claude, 2);
        // Ada (Claude: human only) asked; the reply comes from a scheduled chain: refused, kept.
        let m = msg(&hub, &scout, "ada", Some(2), Origin::Human, 1, false);
        hub.agents().set_prov(3, Some(Prov { origin: Origin::Schedule, hop: 0, msg_id: None })).unwrap();
        let v = reply(&hub, 3, m, "done".into(), true).await.unwrap();
        assert_eq!(v["status"], "refused", "{v}");
        assert!(v["note"].as_str().unwrap().contains("accepts only human"), "{v}");
        let a = answer_of(&hub, m);
        assert_eq!((a.status, a.origin, a.text.as_str()), (AnswerStatus::Refused, Origin::Schedule, "done"));
        // The refusal is in Ada's log, as any refused message, with the reply's text.
        let log = hub.store().agent_messages(Some(ada.id), None, 10).unwrap();
        assert!(log.iter().any(|x| x.refused.is_some() && x.reply_to == Some(m)
            && x.text.as_deref().is_some_and(|t| t.starts_with("Late reply to your message"))));
        // At the hop limit a reply chain ends.
        hub.agents().set_prov(3, None).unwrap();
        let deep = msg(&hub, &scout, "ada", Some(2), Origin::Human, crate::mcp::guard::MAX_AGENT_HOPS_HUMAN, false);
        let v = reply(&hub, 3, deep, "deep".into(), true).await.unwrap();
        assert_eq!(v["status"], "delivered", "{v}");
        assert!(v["note"].as_str().unwrap().contains("end-of-chain note"), "{v}");
    }

    /// A lead agent's late reply from a scheduled turn goes as `lead` (`Agent::lead`): it reaches a
    /// Claude asker that refuses the same reply from a non-lead. A trigger's work isn't lifted, and
    /// its hop still counts.
    #[tokio::test]
    async fn a_lead_agents_reply_counts_as_the_humans() {
        let hub = fixture();
        let lena = agent(&hub, "lena", SessionKind::Claude, 3);
        agent(&hub, "ada", SessionKind::Claude, 2);
        let make_lead = |on: bool| {
            let mut u: agents::AgentUpdate = serde_json::from_value(json!({"name": "lena", "lead": on})).unwrap();
            u.by_owner = true;
            agents::update_switch(&hub, u, false).unwrap();
        };
        let sched = Some(Prov { origin: Origin::Schedule, hop: 0, msg_id: None });
        // Not a lead: replying from a reminder turn is refused at Ada (human only).
        let m = msg(&hub, &lena, "ada", Some(2), Origin::Human, 1, false);
        hub.agents().set_prov(3, sched).unwrap();
        let v = reply(&hub, 3, m, "done".into(), true).await.unwrap();
        assert_eq!(v["status"], "refused", "{v}");
        // A lead: the same reply goes as `lead`, one hop on, and Ada (human only) takes it.
        make_lead(true);
        let m = msg(&hub, &lena, "ada", Some(2), Origin::Human, 1, false);
        hub.agents().set_prov(3, sched).unwrap();
        // Kept for a later turn it would wait unseen: refused before it is stored, so the one
        // reply is still there for wake=true.
        let e = reply(&hub, 3, m, "done".into(), false).await.unwrap_err().to_string();
        assert!(e.contains("origin=lead") && e.contains("wake=true"), "{e}");
        let v = reply(&hub, 3, m, "done".into(), true).await.unwrap();
        // Past every guard: this fixture has no terminals, so only the typing itself fails.
        assert!(v["status"] == "undelivered" && v["note"].as_str().unwrap().contains("terminal host is not configured"), "{v}");
        let a = answer_of(&hub, m);
        assert_eq!((a.origin, a.hop, a.origins.clone()), (Origin::Lead, 2, vec![Origin::Lead]));
        let mm = hub.store().agent_message(m).unwrap().unwrap();
        assert_eq!(answer_route(&mm, sched, true), Route { origin: Origin::Lead, hop: 2, reply_to: Some(m) });
        // The human's work stays the human's; a trigger's is never lifted.
        assert_eq!(answer_route(&mm, None, true).origin, Origin::Human);
        let w = msg(&hub, &lena, "ada", Some(2), Origin::Webhook, 1, false);
        let ww = hub.store().agent_message(w).unwrap().unwrap();
        assert_eq!(answer_route(&ww, sched, true).origin, Origin::Webhook);
        assert_eq!(answer_origins(&ww, sched, true), vec![Origin::Lead, Origin::Webhook]);
        // A lead-origin terminal note can wait for a lead-origin turn.
        let deep = msg(&hub, &lena, "ada", Some(2), Origin::Human, crate::mcp::guard::MAX_AGENT_HOPS_HUMAN, false);
        let v = reply(&hub, 3, deep, "deep".into(), true).await.unwrap();
        assert_eq!(v["status"], "delivered", "{v}");
        assert!(v["note"].as_str().unwrap().contains("end-of-chain note"), "{v}");
        // The owner turns lead off: the next reply from scheduled work is the schedule's again.
        make_lead(false);
        let m = msg(&hub, &lena, "ada", Some(2), Origin::Human, 1, false);
        let v = reply(&hub, 3, m, "done".into(), true).await.unwrap();
        assert_eq!((v["status"].as_str(), v["origin"].as_str()), (Some("refused"), Some("schedule")), "{v}");
        assert_eq!(hub.agents().send_prov(3).map(|p| p.origin), Some(Origin::Schedule));
    }

    #[tokio::test]
    async fn a_waiting_ask_takes_the_reply_and_nothing_else_does() {
        let hub = fixture();
        let scout = agent(&hub, "scout", SessionKind::Codex, 3);
        let ada = agent(&hub, "ada", SessionKind::Claude, 2);
        let m = msg(&hub, &scout, "ada", Some(2), Origin::Human, 1, false);
        let waiting = hub.replies.wait(m);
        let h = hub.clone();
        let replied = tokio::spawn(async move { reply(&h, 3, m, "here it is".into(), true).await });
        // The ask's next check takes it.
        let mut got = None;
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            if let Some(r) = status(&hub, m).reply { got = Some(r); break; }
        }
        assert_eq!(got.as_deref(), Some("here it is"));
        drop(waiting);
        let v = replied.await.unwrap().unwrap();
        assert_eq!(v["status"], "returned", "{v}");
        // Nothing went to Ada as a new message.
        assert!(hub.store().agent_messages(Some(ada.id), None, 10).unwrap().is_empty());
        // A finished reply is never taken or delivered again.
        assert_eq!(finish(&hub, m).await.unwrap().status, AnswerStatus::Returned);
    }

    /// On lead work a quiet reply to an asking agent is refused even while an ask waits for it
    /// (rare; it would wait for no turn there): nothing is kept or charged, and the waking retry
    /// reaches the waiting ask.
    #[tokio::test]
    async fn a_quiet_lead_reply_is_refused_and_the_waking_retry_reaches_the_waiting_ask() {
        let hub = fixture();
        let scout = agent(&hub, "scout", SessionKind::Codex, 3);
        agent(&hub, "ada", SessionKind::Claude, 2);
        let mut st = crate::mcp::McpState::new(crate::mcp::backend::HubBackend(hub.clone()));
        st.limits.send_per_window = 1;
        let st = Arc::new(st);
        hub.set_mcp(Arc::downgrade(&st));
        let m = msg(&hub, &scout, "ada", Some(2), Origin::Lead, 1, false);
        let waiting = hub.replies.wait(m);
        let e = crate::mcp::call_as(&hub, 3, "reply", json!({"msg_id": m, "text": "done", "wake": false})).await.unwrap_err();
        assert!(e.contains("origin=lead") && e.contains("wake=true"), "{e}");
        assert!(current(&hub, m).is_none());
        // The retry takes the one slot the refusal left free, and the ask's next check takes it.
        let ask = async {
            let mut got = None;
            for _ in 0..50 {
                tokio::time::sleep(Duration::from_millis(20)).await;
                if let Some(r) = status(&hub, m).reply { got = Some(r); break; }
            }
            drop(waiting);
            got
        };
        let (v, got) = tokio::join!(crate::mcp::call_as(&hub, 3, "reply", json!({"msg_id": m, "text": "waking retry"})), ask);
        assert_eq!(got.as_deref(), Some("waking retry"));
        assert!(v.unwrap().contains("\"returned\""));
        assert_eq!(answer_of(&hub, m).status, AnswerStatus::Returned);
        // The slot is used now: a reply over the limit isn't kept.
        let next = msg(&hub, &scout, "ada", Some(2), Origin::Lead, 1, false);
        let e = crate::mcp::call_as(&hub, 3, "reply", json!({"msg_id": next, "text": "done"})).await.unwrap_err();
        assert!(e.contains("rate limit"), "{e}");
        assert!(current(&hub, next).is_none());
    }

    #[tokio::test]
    async fn a_quiet_lead_reply_can_go_to_the_message_log() {
        let hub = fixture();
        let scout = agent(&hub, "scout", SessionKind::Codex, 3);
        for from in ["human", "schedule"] {
            let m = msg(&hub, &scout, from, None, Origin::Lead, 1, false);
            let v = reply(&hub, 3, m, "done".into(), false).await.unwrap();
            assert_eq!(v["status"], "shown", "{v}");
        }
    }

    #[tokio::test]
    async fn a_reply_waits_for_the_ask_still_delivering_its_message() {
        let hub = fixture();
        let scout = agent(&hub, "scout", SessionKind::Codex, 3);
        agent(&hub, "ada", SessionKind::Claude, 2);
        // Ada's ask is still delivering (typing it in, confirming it) when Scout already replies.
        let asking = hub.replies.asking(scout.id, Some(2));
        let m = msg(&hub, &scout, "ada", Some(2), Origin::Human, 1, false);
        let h = hub.clone();
        let replied = tokio::spawn(async move { reply(&h, 3, m, "fast".into(), true).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        // Its delivery returned: now it waits for the message, and takes the reply.
        let _waiting = hub.replies.wait(m);
        drop(asking);
        assert_eq!(status(&hub, m).reply.as_deref(), Some("fast"));
        assert_eq!(replied.await.unwrap().unwrap()["status"], "returned");
    }

    #[tokio::test]
    async fn a_reply_stored_before_a_restart_is_finished_at_the_next_start() {
        let hub = fixture();
        let scout = agent(&hub, "scout", SessionKind::Codex, 3);
        let m = msg(&hub, &scout, "human", None, Origin::Human, 0, false);
        let pending = Answer {
            text: "kept".into(), at: now_ms(), from_session: 3, origin: Origin::Human, hop: 9,
            origins: vec![], status: AnswerStatus::Pending, note: None, msg: None, session: None, quiet: false, terminal: false, wake_lost: false,
        };
        assert!(hub.store().set_agent_answer(m, &pending).unwrap());
        assert!(!hub.store().set_agent_answer(m, &pending).unwrap(), "once");
        assert_eq!(hub.store().unfinished_agent_answers().unwrap(), vec![m]);
        resume(&hub, unfinished(&hub)).await;
        let done = answer_of(&hub, m);
        assert_eq!((done.status, done.hop), (AnswerStatus::Shown, 1));
        assert!(hub.store().unfinished_agent_answers().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_interrupted_delivery_to_an_agent_is_found_not_repeated() {
        let hub = fixture();
        let scout = agent(&hub, "scout", SessionKind::Codex, 3);
        let ada = agent(&hub, "ada", SessionKind::Codex, 2);
        let m = msg(&hub, &scout, "ada", Some(2), Origin::Human, 1, false);
        let a = Answer {
            text: "found".into(), at: now_ms(), from_session: 3, origin: Origin::Human, hop: 2,
            origins: vec![], status: AnswerStatus::Delivering, note: None, msg: None, session: None, quiet: false, terminal: false, wake_lost: false,
        };
        hub.store().set_agent_answer(m, &a).unwrap();
        // The delivery's row got in before the restart.
        let orig = hub.store().agent_message(m).unwrap().unwrap();
        let mut d = agents::message_record(&ada, "scout", Some(3), Route { origin: Origin::Human, hop: 2, reply_to: Some(m) },
            &delivered_text(&orig, &a));
        d.created_at = a.at;
        let carried = hub.store().insert_agent_message(&d).unwrap();
        // ...and was typed in (a clock that stepped back since doesn't matter).
        hub.store().set_agent_message_delivered(carried, a.at - 3_600_000).unwrap();
        resume(&hub, unfinished(&hub)).await;
        let a = answer_of(&hub, m);
        assert_eq!((a.status, a.msg), (AnswerStatus::Delivered, Some(carried)));
        assert_eq!(hub.store().agent_messages(Some(ada.id), None, 10).unwrap().len(), 1);
    }

    /// At daemon start expiry runs before recovery (src/main.rs): a quiet carrier whose week
    /// ran out while no backend ran is recovered as not delivered, as the overlay shows it.
    #[tokio::test]
    async fn an_overdue_quiet_carrier_is_recovered_as_expired() {
        let hub = fixture();
        let scout = agent(&hub, "scout", SessionKind::Codex, 3);
        let beta = agent(&hub, "beta", SessionKind::Claude, 2);
        let m = msg(&hub, &scout, "beta", Some(2), Origin::Human, 1, false);
        let a = Answer {
            text: "late".into(), at: now_ms(), from_session: 3, origin: Origin::Human, hop: 2,
            origins: vec![], status: AnswerStatus::Delivering, note: None, msg: None, session: None, quiet: true, terminal: false, wake_lost: false,
        };
        hub.store().set_agent_answer(m, &a).unwrap();
        // Its carrier got in before the crash, more than a week ago.
        let orig = hub.store().agent_message(m).unwrap().unwrap();
        let mut d = agents::message_record(&beta, "scout", Some(3), Route { origin: Origin::Human, hop: 2, reply_to: Some(m) },
            &delivered_text(&orig, &a));
        d.quiet = true;
        d.created_at = now_ms() - crate::quiet::EXPIRE_MS - 60_000;
        let carrier = hub.store().insert_agent_message(&d).unwrap();
        let ids = unfinished(&hub);
        crate::quiet::expire(&hub, now_ms());
        resume(&hub, ids).await;
        let a = answer_of(&hub, m);
        assert_eq!((a.status, a.msg), (AnswerStatus::Undelivered, Some(carrier)));
        assert!(a.note.unwrap().contains("expired"));
    }

    #[tokio::test]
    async fn a_carrying_row_never_queued_is_dropped_and_sent_again() {
        let hub = fixture();
        let scout = agent(&hub, "scout", SessionKind::Codex, 3);
        let ada = agent(&hub, "ada", SessionKind::Codex, 2);
        let m = msg(&hub, &scout, "ada", Some(2), Origin::Human, 1, false);
        let a = Answer {
            text: "orphan".into(), at: now_ms(), from_session: 3, origin: Origin::Human, hop: 2,
            origins: vec![], status: AnswerStatus::Delivering, note: None, msg: None, session: None, quiet: false, terminal: false, wake_lost: false,
        };
        hub.store().set_agent_answer(m, &a).unwrap();
        // The restart came after its row was recorded, before it was queued: nothing types it in.
        let orig = hub.store().agent_message(m).unwrap().unwrap();
        let d = agents::message_record(&ada, "scout", Some(3), Route { origin: Origin::Human, hop: 2, reply_to: Some(m) },
            &delivered_text(&orig, &a));
        let orphan = hub.store().insert_agent_message(&d).unwrap();
        resume(&hub, unfinished(&hub)).await;
        // Sent again (in this fixture the agent has no terminal, so that send fails): never
        // taken as delivered by the orphan.
        assert!(hub.store().agent_message(orphan).unwrap().is_none(), "the orphan row is gone");
        assert_ne!(answer_of(&hub, m).msg, Some(orphan));
        assert_ne!(answer_of(&hub, m).status, AnswerStatus::Delivered);
    }

    #[tokio::test]
    async fn a_refused_carrier_marks_the_late_reply_refused() {
        let hub = fixture();
        let scout = agent(&hub, "scout", SessionKind::Codex, 3);
        let ada = agent(&hub, "ada", SessionKind::Codex, 2);
        let m = msg(&hub, &scout, "ada", Some(2), Origin::Human, 1, false);
        let orig = hub.store().agent_message(m).unwrap().unwrap();
        let mut a = Answer {
            text: "queued".into(), at: now_ms(), from_session: 3, origin: Origin::Human, hop: 2,
            origins: vec![], status: AnswerStatus::Delivered, note: None, msg: None, session: None, quiet: false, terminal: false, wake_lost: false,
        };
        let d = agents::message_record(&ada, "scout", Some(3), Route { origin: Origin::Human, hop: 2, reply_to: Some(m) },
            &delivered_text(&orig, &a));
        let carrier = hub.store().insert_agent_message(&d).unwrap();
        a.msg = Some(carrier);
        hub.store().set_agent_answer(m, &a).unwrap();
        // The spend cap refuses the carrier while it waits in Ada's queue.
        assert_eq!(hub.store().set_agent_message_refused(carrier, "spend cap").unwrap(), Some(m));
        let after = answer_of(&hub, m);
        assert_eq!(after.status, AnswerStatus::Refused);
        assert!(after.note.unwrap().contains("spend cap"));
    }

    #[tokio::test]
    async fn the_asker_is_the_agent_that_asked_not_a_new_one_with_its_name() {
        let hub = fixture();
        let scout = agent(&hub, "scout", SessionKind::Codex, 3);
        let ada = agent(&hub, "ada", SessionKind::Codex, 2);
        let m = msg(&hub, &scout, "ada", Some(2), Origin::Human, 1, false);
        agents::remove(&hub, "ada").unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        let again = agent(&hub, "ada", SessionKind::Codex, 4);
        assert_ne!(again.id, ada.id);
        let v = reply(&hub, 3, m, "for the old ada".into(), true).await.unwrap();
        assert_eq!(v["status"], "undelivered", "{v}");
        assert!(v["note"].as_str().unwrap().contains("removed"), "{v}");
        assert!(hub.store().agent_messages(Some(again.id), None, 10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_reply_rooted_in_another_origin_needs_the_asker_to_accept_it() {
        let hub = fixture();
        let scout = agent(&hub, "scout", SessionKind::Codex, 3);
        // Ada takes webhook work but not scheduled work.
        agent_accepting(&hub, "ada", SessionKind::Codex, 2, Some(vec![Origin::Human, Origin::Webhook]));
        let m = msg(&hub, &scout, "ada", Some(2), Origin::Webhook, 1, false);
        // Scout answers while handling a scheduled job: the reply is rooted in both.
        hub.agents().set_prov(3, Some(Prov { origin: Origin::Schedule, hop: 0, msg_id: None })).unwrap();
        // Even an ask still waiting doesn't take it: it would hide the scheduled origin.
        let _waiting = hub.replies.wait(m);
        let v = reply(&hub, 3, m, "done".into(), true).await.unwrap();
        assert_eq!(v["status"], "refused", "{v}");
        assert!(v["note"].as_str().unwrap().contains("schedule"), "{v}");
        assert_eq!(answer_of(&hub, m).origins, vec![Origin::Schedule, Origin::Webhook]);
        assert!(status(&hub, m).reply.is_none());
    }

    #[test]
    fn delivered_text_names_the_message_and_quotes_its_first_line() {
        let hub = fixture();
        let scout = agent(&hub, "scout", SessionKind::Codex, 3);
        let id = msg(&hub, &scout, "ada", Some(2), Origin::Human, 1, false);
        let m = hub.store().agent_message(id).unwrap().unwrap();
        let a = Answer {
            text: "42".into(), at: 0, from_session: 3, origin: Origin::Human, hop: 2,
            origins: vec![], status: AnswerStatus::Pending, note: None, msg: None, session: None, quiet: false, terminal: false, wake_lost: false,
        };
        assert_eq!(delivered_text(&m, &a), format!("Late reply to your message {id} (\"run the benchmarks\"):\n42"));
        // The header for a plain session is no agent envelope.
        let e = reply_envelope(id, "sc out]", Origin::Human, 2);
        assert_eq!(e, format!("[muster reply to msg {id} from sc_out_ origin=human hop=2]"));
        assert_eq!(agents::parse_envelope(&e), None);
    }

    /// Only a new unattended origin prevents a reply within the hop limit returning to the ask.
    #[test]
    fn a_waiting_ask_checks_origins_even_when_another_turn_answers() {
        let hub = fixture();
        let b = agent(&hub, "beta", SessionKind::Claude, 2);
        let m = hub.store().agent_message(msg(&hub, &b, "human", None, Origin::Human, 1, false)).unwrap().unwrap();
        let a = |now: Option<Prov>| {
            let r = answer_route(&m, now, false);
            Answer { text: "x".into(), at: 0, from_session: 2, origin: r.origin, hop: r.hop, origins: answer_origins(&m, now, false),
                status: AnswerStatus::Pending, note: None, msg: None, session: None, quiet: false, terminal: false, wake_lost: false }
        };
        assert!(returnable(&m, &a(None)));
        assert!(returnable(&m, &a(Some(Prov { origin: Origin::Human, hop: 1, msg_id: Some(m.id) }))));
        assert!(returnable(&m, &a(Some(Prov { origin: Origin::Human, hop: 4, msg_id: None }))));
        // A lead's reply in the scheduled turn it was asked in is that work passed on: taken.
        let s = hub.store().agent_message(msg(&hub, &b, "human", None, Origin::Schedule, 1, false)).unwrap().unwrap();
        let sched = Some(Prov { origin: Origin::Schedule, hop: 1, msg_id: Some(s.id) });
        let r = answer_route(&s, sched, true);
        let lead = Answer { text: "x".into(), at: 0, from_session: 2, origin: r.origin, hop: r.hop, origins: answer_origins(&s, sched, true),
            status: AnswerStatus::Pending, note: None, msg: None, session: None, quiet: false, terminal: false, wake_lost: false };
        assert!(returnable(&s, &lead));
        // A non-lead's reply from a trigger's work to a scheduled question is not.
        let hook = Some(Prov { origin: Origin::Webhook, hop: 1, msg_id: None });
        let w = Answer { origins: answer_origins(&s, hook, false), ..lead };
        assert!(!returnable(&s, &w));
    }

}
