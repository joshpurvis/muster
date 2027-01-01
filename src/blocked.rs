//! Work that was stopped, and whether it got through afterwards.
//!
//! Three things stop an agent without the human seeing it: a guard refuses a tool call, card-writer
//! sends a card back, or a messaging limit refuses a message. Each becomes a row in the ledger
//! (`blocked_events`, src/store/blocked.rs). Most agents fix the problem and try again, and that
//! settles the row. [`check_blocked_watchdogs`] runs every five minutes and puts what stays open on
//! one Needs You card:
//! - a card that came back and wasn't posted again within `MUSTER_WATCHDOG_BOUNCE_SECS` (2 hours);
//! - a tool that guards refused the same agent twice within 24 hours, with no success since.
//!
//! The hop limit doesn't wait for that check. Whoever the stopped message was for never hears of it
//! and can stay idle for good, so one refusal goes on the card at once and in the timelines of the
//! channels it is about ([`Alert`]). The other messaging limits are kept for the record. They never
//! open the card. Which limit it was and who the message was for come from the code that decided
//! ([`Limit`], [`Receiver`]), never from an error's words or a call's arguments. The limit is met in
//! three places: Muster's tools (`mcp::tools::call_tool`), an agent's `muster new` and `muster keys`
//! (src/rpc.rs), and the delivery of a `reply` ([`reply_ended`]), which can end long after the call.
//!
//! Where guard refusals come from:
//! - Muster's own card guard on MCP calls (`mcp-card-guard`);
//! - the guards Muster runs inside Antigravity and Codex, reported to `POST /hook/guard_denied`
//!   (src/guards/report.rs);
//! - the log a guard script keeps itself (src/blocked/log.rs). Claude Code runs its hooks without
//!   Muster, so the log is the only trace of those.
//!
//! The same script also logs what it refuses for the first two, so one refusal can arrive twice.
//! A row keeps what each of its guards said (`Details::said`). A log line with the same folder and
//! tool, from around the same time, whose reason is part of what one guard said, joins the row
//! instead of adding one. Each guard takes one line, so two equal refusals stay two.
use crate::{
    agent_reply::{Answer, AnswerStatus},
    agents::AgentMessage,
    hub::Hub,
    mcp::guard::{self, Hop, Limit},
    model::{ChannelId, SessionId, SessionKind, now_ms},
    relay::{self, Who},
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;

mod log;
#[cfg(test)]
mod tests;

pub use log::{LogMark, Pass, Place, Success};

/// `source` of a refusal known only from the log its guard keeps.
pub const GUARD_LOG: &str = "card-guard-jsonl";
/// How far apart a refusal's row and its line in the guard log can be. The log can name only the
/// minute, and a guard may run for two.
pub const PAIR_MS: i64 = 10 * 60_000;
/// Two refusals within this time open the card.
pub const WINDOW_MS: i64 = 24 * 3_600_000;
/// The most rows one listing returns, and one dismissal names.
pub const LIST_MAX: usize = 500;
const LIST_DEFAULT: usize = 200;
const DENIED_MIN: usize = 2;
/// A caller that keeps trying at the hop limit is in the timelines again after this long without a
/// try. The card counts every one.
pub(crate) const NOTICE_MS: i64 = 10 * 60_000;

const REASON_MAX: usize = 1000;
const NAME_MAX: usize = 200;
/// GitHub's longest repository name (`pr::split_repo`) and a number.
const TARGET_MAX: usize = 240;
/// Room for what all the guards said about one call.
pub(crate) const SAID_MAX: usize = 2 * crate::guards::MAX_REASON;
const MUSTER_TOOL: &str = "mcp__muster__";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    GuardDenied,
    CardBounced,
    McpRefused,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::GuardDenied => "guard_denied",
            Kind::CardBounced => "card_bounced",
            Kind::McpRefused => "mcp_refused",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        [Kind::GuardDenied, Kind::CardBounced, Kind::McpRefused].into_iter().find(|k| k.as_str() == s)
    }
}

/// Who was stopped, or got through.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Actor {
    pub agent_id: Option<i64>,
    pub name: Option<String>,
    pub session_id: Option<SessionId>,
    /// The folders it works in: all that a line in the guard log can say about its session.
    pub dirs: Vec<String>,
}

impl Actor {
    fn of(hub: &Hub, who: &Who) -> Self {
        let session = hub.session(who.session_id);
        let channel = session.as_ref().and_then(|s| hub.channel(s.channel_id));
        let agent = who.agent_id.and_then(|id| hub.agents().by_id(id));
        let mut dirs: Vec<String> = session.map(|s| s.cwd).into_iter().chain(channel.map(|c| c.cwd)).chain(agent.map(|a| a.home_dir)).collect();
        dirs.dedup();
        Actor { agent_id: who.agent_id, name: Some(who.label.clone()), session_id: Some(who.session_id), dirs }
    }

    fn session(hub: &Hub, id: SessionId) -> Self {
        relay::who(hub, id).map_or_else(|| Actor { session_id: Some(id), ..Default::default() }, |who| Self::of(hub, &who))
    }

    /// The same in every session of a named agent.
    pub(crate) fn key(&self) -> Option<String> {
        self.agent_id.map(|id| format!("agent:{id}")).or_else(|| self.session_id.map(|id| format!("session:{id}")))
    }
}

/// What one guard said about a call.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Said {
    pub text: String,
    /// Its line in the guard log has come.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub logged: bool,
}

impl Said {
    /// What each guard said, each on one line and all of it within `SAID_MAX`.
    fn all(said: &[String]) -> Vec<Self> {
        let said = &said[..said.len().min(crate::guards::MAX_GUARDS)];
        said.iter().map(|s| Said { text: clip(&squash(&crate::mcp::tools::clean_text(s)), SAID_MAX / said.len()), logged: false }).collect()
    }

    /// Is `why`, one line of the log, about this? A log can keep only the start of a reason, and
    /// long texts are cut here too.
    fn matches(&self, why: &str) -> bool {
        let (said, line) = (self.text.trim_end_matches('…'), why.trim_end_matches('…').trim_end());
        !said.is_empty() && !line.is_empty() && (said.contains(line) || (said.len() < self.text.len() && line.starts_with(said)))
    }
}

/// What a row keeps besides its columns. It never leaves this machine, and the window gets only
/// what it shows ([`Event::view`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Details {
    /// The folder the guards ran in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// For a line of the guard log: the session folder `cwd` is in, or `cwd` itself. It groups
    /// lines that name no agent or session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    /// For a line of the guard log: how the refused card starts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card: Option<String>,
    /// The number of the card that came back, where `target` names a pull request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// What the guards said, to know their log lines by.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub said: Vec<Said>,
    /// Earlier refusals whose rows made room (`GROUP_MAX` in src/store/blocked.rs).
    #[serde(skip_serializing_if = "is_zero")]
    pub repeats: u32,
    /// The route the hop limit stopped. Only a row with this is about the hop limit, whatever its
    /// reason says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hop: Option<Hop>,
    /// The message a refused `reply` answers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub msg: Option<i64>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Details {
    /// Take a log line that says `why`, for a guard that said it and has no line yet. False: none did.
    pub(crate) fn take(&mut self, why: &str) -> bool {
        let why = squash(why);
        // The closest one, so that a guard that said more keeps its own line.
        let guard = self.said.iter_mut().filter(|s| !s.logged && s.matches(&why)).min_by_key(|s| s.text.len());
        guard.map(|s| s.logged = true).is_some()
    }
}

/// A row to keep. [`New::at`] bounds every text.
#[derive(Clone, Debug)]
pub struct New {
    pub created_at: i64,
    pub kind: Kind,
    pub actor: Actor,
    pub tool: String,
    pub target: Option<String>,
    pub reason: String,
    pub source: &'static str,
    pub details: Details,
}

impl New {
    fn at(created_at: i64, kind: Kind, actor: Actor, tool: &str, target: Option<&str>, reason: &str, source: &'static str) -> Self {
        let some = |s: &str, max: usize| Some(clip(&squash(&crate::mcp::tools::clean_text(s)), max)).filter(|s| !s.is_empty());
        let name = actor.name.as_deref().and_then(|s| some(s, NAME_MAX));
        New {
            created_at,
            kind,
            actor: Actor { name, ..actor },
            tool: bounded(tool_name(tool), NAME_MAX),
            target: target.and_then(|s| some(s, TARGET_MAX)),
            reason: some(reason, 1).map_or_else(|| "no reason given".into(), |_| bounded(reason, REASON_MAX)),
            source,
            details: Details::default(),
        }
    }
}

/// A row of the ledger.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Event {
    pub id: i64,
    pub created_at: i64,
    pub kind: Kind,
    pub agent_id: Option<i64>,
    pub agent_name: Option<String>,
    pub session_id: Option<SessionId>,
    pub tool: String,
    pub target: Option<String>,
    pub reason: String,
    pub source: String,
    pub resolved_at: Option<i64>,
    pub dismissed_at: Option<i64>,
    pub details: Details,
}

impl Event {
    pub fn open(&self) -> bool {
        self.resolved_at.is_none() && self.dismissed_at.is_none()
    }

    /// The row for the window (`blocked.list`). What only tells rows apart stays here: where the
    /// guards ran, what each one said and the message a reply was for.
    fn view(&self) -> Value {
        let d = &self.details;
        json!({
            "id": self.id, "created_at": self.created_at, "kind": self.kind,
            "agent_id": self.agent_id, "agent_name": self.agent_name, "session_id": self.session_id,
            "tool": self.tool, "target": self.target, "reason": self.reason, "source": self.source,
            "repeats": d.repeats, "resolved_at": self.resolved_at, "dismissed_at": self.dismissed_at,
            "details": {"dir": d.dir, "card": d.card, "label": d.label, "hop": d.hop},
        })
    }

    /// Did the hop limit stop a message?
    pub(crate) fn hop_limit(&self) -> bool {
        self.kind == Kind::McpRefused && self.details.hop.is_some()
    }

    /// The same for every event of one agent, session or, for lines that name neither, folder.
    fn actor_key(&self) -> String {
        match (self.agent_id, self.session_id, &self.details.dir) {
            (Some(id), ..) => format!("agent:{id}"),
            (None, Some(id), _) => format!("session:{id}"),
            (None, None, Some(dir)) => format!("cwd:{dir}"),
            _ => format!("event:{}", self.id),
        }
    }

    /// Who it stopped, as the middle of a sentence has it.
    fn who(&self) -> String {
        let folder = || self.details.dir.as_deref().and_then(|d| d.rsplit('/').find(|s| !s.is_empty())).map(|d| format!("an agent in {d}"));
        clip(&self.agent_name.clone().or_else(|| self.session_id.map(|id| format!("session {id}"))).or_else(folder)
            .unwrap_or_else(|| "an agent".into()), 60)
    }

    /// The same at the start of one. A name keeps its own spelling.
    fn starts(&self) -> String {
        if self.agent_name.is_some() { self.who() } else { capital(&self.who()) }
    }
}

/// One line of plain text: every run of spaces and line breaks is one space.
pub(crate) fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max { return text.into() }
    text.chars().take(max - 1).chain(['…']).collect()
}

fn bounded(text: &str, max: usize) -> String {
    clip(crate::mcp::tools::clean_text(text).trim(), max)
}

/// Muster's own tools go by their plain name, whichever client called them.
fn tool_name(tool: &str) -> &str {
    tool.strip_prefix(MUSTER_TOOL).unwrap_or(tool)
}

fn number(args: &Value, key: &str) -> Option<i64> {
    args[key].as_i64().filter(|n| *n > 0)
}

/// The pull request, card or question a call was about, from its arguments.
fn numbered(tool: &str, args: &Value) -> Option<String> {
    let number = |key: &str| number(args, key);
    match tool_name(tool) {
        "post_pr" | "withdraw_pr" | "merge_pr" => {
            let repo = args["repo"].as_str().map(str::trim).filter(|r| crate::pr::split_repo(r).is_some())?;
            Some(pr_target(repo, number("number")?))
        }
        "update_card" | "withdraw_card" => number("id").map(|n| format!("A{n}")),
        "withdraw_question" | "record_answer" | "update_question_follow_through" => number("number").map(|n| format!("Q{n}")),
        _ => None,
    }
}

/// What a call that a guard refused was about, from its arguments: `numbered`, or the agent or session
/// it names. Nothing has checked them, so only short names of a known shape count, and it is only a
/// label on the row. A call that dispatch let through has a [`Receiver`].
pub(crate) fn target(tool: &str, args: &Value) -> Option<String> {
    let text = |key: &str| args[key].as_str().map(str::trim).filter(|s| !s.is_empty() && s.chars().count() <= 100).map(str::to_owned);
    numbered(tool, args).or_else(|| match tool_name(tool) {
        "spawn_session" | "spawn_agent" => text("kind"),
        _ => text("agent").or_else(|| text("bot")).or_else(|| number(args, "session_id").map(|n| format!("session {n}"))),
    })
}

fn pr_target(repo: &str, number: impl std::fmt::Display) -> String {
    format!("{repo}#{number}")
}

// ----- keeping -----

/// The ledger is a side record: a failure to keep it never fails the work it is about.
fn keep<T>(what: &str, result: Result<T>) -> Option<T> {
    result.inspect_err(|e| tracing::warn!("{what}: {e:#}")).ok()
}

/// The ledger changed. The windows count its open rows on a badge, and an open Blocked log reads it
/// again.
pub(crate) fn changed(hub: &Hub) {
    let tell = |open_count| hub.emit(crate::hub::ServerEvent::BlockedChanged { open_count });
    keep("telling the windows about blocked work", hub.store().tell_open_blocked(tell));
}

/// Who a call was for, as the dispatch that checked it found them. A call's own arguments can name
/// one receiver and be labelled with another, so they never say it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Receiver {
    Session(SessionId),
    Agent { id: i64, name: String },
    /// A new session of this kind.
    Start(SessionKind),
}

impl Receiver {
    pub fn agent(a: &crate::agents::Agent) -> Self {
        Receiver::Agent { id: a.id, name: a.name.clone() }
    }

    /// Whoever sent `m`. A reply to it is for them. None: the human, or a schedule.
    fn asker(hub: &Hub, m: &AgentMessage) -> Option<Self> {
        let session = m.from_session?;
        if m.from == format!("session:{session}") { return Some(Receiver::Session(session)) }
        hub.agents().get(&m.from).map(|a| Self::agent(&a))
    }

    /// Whoever posted question `number`. Its recorded answer is for them.
    fn poster(hub: &Hub, number: i64) -> Option<Self> {
        let who = keep("reading an answered question", hub.store().question(number))??.asker;
        let agent = who.agent_id.and_then(|id| hub.agents().by_id(id));
        Some(agent.map_or(Receiver::Session(who.session_id), |a| Self::agent(&a)))
    }

    fn label(&self) -> String {
        match self {
            Receiver::Session(id) => format!("session {id}"),
            Receiver::Agent { name, .. } => name.clone(),
            Receiver::Start(kind) => kind.as_str().into(),
        }
    }

    /// The channel and session it is in.
    fn place(&self, hub: &Hub) -> Option<(ChannelId, Option<SessionId>)> {
        let session = |id: SessionId| hub.session(id).map(|s| (s.channel_id, Some(id)));
        match self {
            Receiver::Session(id) => session(*id),
            Receiver::Agent { id, .. } => {
                let agent = hub.agents().by_id(*id)?;
                agent.session_id.and_then(session).or_else(|| Some((agent.channel_id?, None)))
            }
            Receiver::Start(_) => None,
        }
    }
}

/// How a call ended, for the ledger.
pub enum End {
    /// The card guards refused it in `cwd`. `said`: what each said.
    Guarded { cwd: String, said: Vec<String> },
    /// A messaging limit refused it, or a rule about progress reports (`limit` is None).
    Refused { why: String, limit: Option<Limit> },
    Done,
}

impl End {
    pub fn refused(r: &guard::Refusal) -> Self {
        End::Refused { why: r.why.clone(), limit: Some(r.limit) }
    }
}

/// The ledger, the timelines and the guard log are on disk, so nothing here runs on the threads that
/// serve every session. Once started it finishes, also when the client that called goes away.
async fn beside<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(work).await.inspect_err(|e| tracing::warn!("the ledger of blocked work: {e}")).ok()
}

/// Session `caller` called Muster's tool `tool`, or ran the command that does the same. `to`: who
/// that was for. Kept before the caller has its answer, so its next call comes after this one.
pub async fn called(hub: &Arc<Hub>, caller: SessionId, tool: &str, args: &Value, to: Option<Receiver>, end: End) {
    let (hub, tool, about) = (hub.clone(), tool.to_owned(), numbered(tool, args));
    let question = args["number"].as_i64().filter(|_| tool == "record_answer");
    beside(move || {
        let to = to.or_else(|| Receiver::poster(&hub, question?));
        ended(&hub, caller, &Call { target: about.or_else(|| Some(to.as_ref()?.label())), tool, to }, end);
    }).await;
}

/// GitHub confirmed that `caller` merged pull request `number` of `repo`.
pub async fn merged(hub: &Arc<Hub>, caller: SessionId, repo: &str, number: i64) {
    let (hub, target) = (hub.clone(), pr_target(repo, number));
    beside(move || {
        let settled = hub.store().resolve_bounced(None, "post_pr", &target, now_ms());
        settle(&hub, keep("settling a merged pull request", settled).unwrap_or(0), now_ms());
        ended(&hub, caller, &Call { tool: "merge_pr".into(), target: Some(target), to: None }, End::Done);
    }).await;
}

/// A tool call, without its arguments.
struct Call {
    tool: String,
    /// What it was about, or who it was for, as the ledger names it.
    target: Option<String>,
    to: Option<Receiver>,
}

fn ended(hub: &Hub, caller: SessionId, call: &Call, end: End) {
    let target = call.target.as_deref();
    match end {
        End::Guarded { cwd, said } => guard_denied(hub, caller, &call.tool, target, Some(&cwd), &said, "mcp-card-guard"),
        End::Refused { why, limit } => {
            let alert = Alert::refused(hub, caller, call, &why, limit, None);
            show(hub, &alert, keep("keeping a refused call", hub.store().record_alert(&alert)).unwrap_or_default());
        }
        End::Done => {
            let kinds = [Kind::GuardDenied, Kind::McpRefused];
            keep("settling refusals", succeeded(hub, caller, &call.tool, target, &kinds, log::path().as_deref()));
        }
    }
}

fn record(hub: &Hub, what: &str, e: &New) {
    if keep(what, hub.store().record_blocked(e)).is_some() { changed(hub) }
}

/// Guards refused a call of `tool` by session `caller`. `cwd`: where they ran. `said`: what each
/// said.
fn guard_denied(hub: &Hub, caller: SessionId, tool: &str, target: Option<&str>, cwd: Option<&str>, said: &[String], source: &'static str) {
    let mut e = New::at(now_ms(), Kind::GuardDenied, Actor::session(hub, caller), tool, target, &said.join("\n"), source);
    e.details.cwd = cwd.map(Into::into);
    e.details.said = Said::all(said);
    record(hub, "keeping a guard's refusal", &e);
}

/// The delivery of `done`, the reply to `m`, ended. `limit`: what stopped it. This stores that, and what
/// the hop limit did to it, together (`Store::settle_agent_answer`): the reply's caller can be gone, and
/// a restart can come at any moment. False: the delivery had ended already.
pub async fn reply_ended(hub: &Arc<Hub>, m: &AgentMessage, done: &Answer, limit: Option<Limit>) -> Result<bool> {
    let (hub, m, done) = (hub.clone(), m.clone(), done.clone());
    beside(move || {
        let caller = replier(&hub, &m, &done);
        let call = Call::reply(&hub, &m);
        let alert = match (done.status, done.wake_lost) {
            (AnswerStatus::Refused, _) => Some(Alert::refused(&hub, caller, &call, done.note.as_deref().unwrap_or("refused"), limit, Some(m.id))),
            (AnswerStatus::Delivered, true) => {
                Some(Alert { row: None, notices: notices(&hub, caller, &call, Hop { origin: done.origin, hop: done.hop }, true) })
            }
            _ => None,
        };
        let stored = match keep("keeping a reply's alert", hub.store().settle_agent_answer(m.id, &done, alert.as_ref())) {
            Some(stored) => stored,
            // The reply's own state must not depend on a damaged ledger.
            None => hub.store().settle_agent_answer(m.id, &done, None)?,
        };
        let Some(told) = stored else { return Ok(false) };
        if let Some(alert) = &alert { show(&hub, alert, told) }
        if done.got_through() { ended(&hub, caller, &call, End::Done) }
        Ok(true)
    }).await.context("storing how a reply ended")?
}

/// An ask that was waiting took `a`, the reply to `m`, so nothing had to be delivered.
pub async fn reply_taken(hub: &Arc<Hub>, m: &AgentMessage, a: &Answer) {
    let (hub, m, a) = (hub.clone(), m.clone(), a.clone());
    beside(move || ended(&hub, replier(&hub, &m, &a), &Call::reply(&hub, &m), End::Done)).await;
}

/// `caller` can't answer `m` with a quiet reply (`no`). Nothing was stored: the message still takes one.
pub async fn reply_refused(hub: &Arc<Hub>, caller: SessionId, m: &AgentMessage, no: &guard::Refusal) {
    let (hub, m, end) = (hub.clone(), m.clone(), End::refused(no));
    beside(move || ended(&hub, caller, &Call::reply(&hub, &m), end)).await;
}

impl Call {
    fn reply(hub: &Hub, m: &AgentMessage) -> Self {
        let to = Receiver::asker(hub, m);
        Call { tool: "reply".into(), target: to.as_ref().map(Receiver::label), to }
    }
}

/// The session of the agent that answers `m`: the one it has now, or the one that answered.
fn replier(hub: &Hub, m: &AgentMessage, a: &Answer) -> SessionId {
    hub.agents().by_id(m.to_agent).and_then(|agent| agent.session_id).unwrap_or(a.from_session)
}

/// What a message that was stopped, or that woke nobody, leaves for the human.
/// `Store::record_alert` keeps all of it or nothing.
pub struct Alert {
    /// For the ledger. None: nothing was refused.
    pub(crate) row: Option<New>,
    /// For the timelines, one for each channel it is about.
    pub(crate) notices: Vec<Notice>,
}

/// An entry in the timeline of `channel`.
pub(crate) struct Notice {
    pub channel: ChannelId,
    pub session: Option<SessionId>,
    pub data: Value,
}

impl Alert {
    /// `msg`: the message a refused reply answers. It is in the ledger once.
    fn refused(hub: &Hub, caller: SessionId, call: &Call, why: &str, limit: Option<Limit>, msg: Option<i64>) -> Self {
        let mut row = New::at(now_ms(), Kind::McpRefused, Actor::session(hub, caller), &call.tool, call.target.as_deref(), why, "mcp");
        row.details.msg = msg;
        row.details.hop = match limit { Some(Limit::Hop(hop)) => Some(hop), _ => None };
        let notices = row.details.hop.map(|hop| notices(hub, caller, call, hop, false)).unwrap_or_default();
        Alert { row: Some(row), notices }
    }
}

/// `alert` is stored, with the timeline entries `told`: show them in open windows. Whoever the message
/// was for waits without knowing, so the card changes now, not at the next check.
fn show(hub: &Hub, alert: &Alert, told: Vec<crate::model::Event>) {
    for event in told { hub.emit(crate::hub::ServerEvent::Event(event)); }
    if alert.row.as_ref().is_some_and(|r| r.details.hop.is_some()) {
        keep("updating the blocked work card", refresh(hub, now_ms(), None));
    }
    if alert.row.is_some() { changed(hub) }
}

/// What the timelines say when the hop limit stops `caller`'s `call`: in the caller's channel, in its
/// parent's and in the receiver's, once each. Each is an event for the human. It is typed into no
/// session, starts no turn and has no hop of its own, so it can't add to a loop. `quiet`: a reply sent
/// to wake its asker that waits as a note instead.
fn notices(hub: &Hub, caller: SessionId, call: &Call, Hop { origin, hop }: Hop, quiet: bool) -> Vec<Notice> {
    let me = hub.session(caller);
    let from = relay::who(hub, caller).map_or_else(|| format!("session {caller}"), |who| who.label);
    let (max, on, tool) = (guard::max_agent_hops(origin), origin.as_str(), &call.tool);
    let spawn = matches!(call.to, Some(Receiver::Start(_)));
    let to = call.target.as_deref().unwrap_or(if spawn { "a session" } else { "its receiver" });
    let limit = format!("hop {hop}, and the maximum is {max} for origin={on}");
    let text = match (quiet, spawn) {
        (true, _) => format!("{from}’s {tool} to {to} is past the hop limit ({limit}). It waits as a quiet note and wakes nobody. \
            Your next message to {to} starts again at hop 0."),
        (_, true) => format!("The hop limit stopped {from}’s {tool} ({to}): {limit}. No session was started. \
            Your next message to {from} starts again at hop 0."),
        _ => format!("The hop limit stopped {from}’s {tool} to {to}: {limit}. {to} didn’t get it and wasn’t woken. \
            Your next message to either of them starts again at hop 0."),
    };
    let data = json!({"text": text, "level": "warn", "hop_limit": {
        "from": from, "from_session": caller, "to": call.target, "tool": tool, "origin": on, "hop": hop, "max": max, "quiet": quiet,
    }});
    let own = me.as_ref().map(|s| (s.channel_id, Some(s.id)));
    let parent = me.and_then(|s| hub.session(s.parent_id?)).map(|s| (s.channel_id, Some(s.id)));
    let receiver = call.to.as_ref().and_then(|to| to.place(hub));
    let mut all: Vec<Notice> = Vec::new();
    for (channel, session) in [own, parent, receiver].into_iter().flatten() {
        if all.iter().all(|n| n.channel != channel) { all.push(Notice { channel, session, data: data.clone() }) }
    }
    all
}

/// `caller` got through with `tool`. Refusals from before this can still wait in the guard log. This
/// keeps only where the log ends, and the check that reads those lines settles them.
fn succeeded(hub: &Hub, caller: SessionId, tool: &str, target: Option<&str>, kinds: &[Kind], log: Option<&std::path::Path>) -> Result<()> {
    let now = now_ms();
    let who = Actor::session(hub, caller);
    let settled = hub.store().resolve_blocked(&who, tool_name(tool), target, kinds, now, log.and_then(log::place))?;
    settle(hub, settled, now);
    Ok(())
}

/// `settled` rows are no longer open. Something on the card may be among them: change the card now
/// instead of at the next check. Only the check and the hop limit add to it, so an agent on its next
/// try isn't on the card in between.
fn settle(hub: &Hub, settled: usize, now: i64) {
    if settled > 0 {
        keep("updating the blocked work card", refresh(hub, now, None));
        changed(hub);
    }
}

/// A card as its poster knows it.
pub struct Posted<'a> {
    pub who: &'a Who,
    /// `post_question`, `post_pr` or `post_card`.
    tool: &'static str,
    /// `Q5`, `A7`, or the pull request: its card gets a new number when it is posted again.
    target: String,
    label: Option<String>,
}

impl<'a> Posted<'a> {
    pub fn question(q: &'a crate::questions::Question) -> Self {
        Posted { who: &q.asker, tool: "post_question", target: format!("Q{}", q.id), label: None }
    }
    pub fn pr(p: &'a crate::prs::Pr) -> Self {
        Posted { who: &p.poster, tool: "post_pr", target: pr_target(&p.repo, p.number), label: Some(format!("P{}", p.id)) }
    }
    /// None: an app's card. Those never go to card-writer.
    pub fn card(c: &'a crate::cards::Card) -> Option<Self> {
        Some(Posted { who: c.poster.as_ref()?, tool: "post_card", target: format!("A{}", c.id), label: None })
    }
}

/// Card-writer sent `card` back to its poster.
pub fn card_bounced(hub: &Hub, card: Posted, reason: &str, now: i64) {
    let mut e = New::at(now, Kind::CardBounced, Actor::of(hub, card.who), card.tool, Some(&card.target), reason, "card-writer");
    e.details.label = card.label;
    record(hub, "keeping a returned card", &e);
}

/// `card` reached the human. That settles every card of its kind that came back to its poster.
pub fn card_landed(hub: &Hub, card: Posted) {
    let now = now_ms();
    let settled = hub.store().resolve_bounced(Some(&Actor::of(hub, card.who)), card.tool, &card.target, now);
    settle(hub, keep("settling returned cards", settled).unwrap_or(0), now);
}

/// Its poster took `card` back. Nothing more will come of it.
pub fn card_withdrawn(hub: &Hub, card: Posted) {
    let now = now_ms();
    let settled = hub.store().resolve_bounced(None, card.tool, &card.target, now);
    settle(hub, keep("settling a returned card", settled).unwrap_or(0), now);
}

/// `me` withdraws `target`, a card that isn't open. True: card-writer had sent it back to them, so
/// this is how they give it up.
pub fn gives_up(hub: &Hub, me: &Who, tool: &str, target: &str) -> Result<bool> {
    let now = now_ms();
    let settled = hub.store().give_up_bounced(&Actor::of(hub, me), tool, target, now)?;
    settle(hub, settled, now);
    Ok(settled > 0)
}

/// The most a guard process sends about one decision. What its guards said is cut to `SAID_MAX`.
pub const REPORT_MAX: usize = 64 * 1024;

/// `POST /hook/guard_denied`, or `/hook/guard_passed` (`passed`), from session `caller`'s own guard
/// process.
pub fn reported(hub: &Hub, caller: SessionId, passed: bool, body: &Value) -> Result<()> {
    let session = hub.session(caller).context("the session is gone")?;
    let source = match session.kind {
        SessionKind::Antigravity => "agy-guard",
        SessionKind::Codex => "codex-guard",
        // Claude Code runs its own hooks, and a shell has none.
        _ => anyhow::bail!("only Antigravity and Codex sessions report their guards"),
    };
    let text = |key: &str| body[key].as_str().filter(|s| !s.is_empty());
    let tool = text("tool").context("tool required")?;
    if passed {
        return succeeded(hub, caller, tool, None, &[Kind::GuardDenied], log::path().as_deref());
    }
    // The guards ran in the session's folder, or in its channel's. The report only says which.
    let channel = hub.channel(session.channel_id).map(|c| c.cwd);
    let cwd = channel.filter(|c| text("cwd") == Some(c)).unwrap_or(session.cwd);
    let said: Vec<String> = body["said"].as_array().into_iter().flatten().filter_map(Value::as_str)
        .filter(|s| !s.trim().is_empty()).take(crate::guards::MAX_GUARDS).map(Into::into).collect();
    guard_denied(hub, caller, tool, text("target"), Some(&cwd), &said, source);
    Ok(())
}

/// A session of a named agent starts, with its files in `dir`. Its guard processes report the first
/// call that passes after a refusal, and only this knows of refusals in the agent's earlier session.
pub fn carry_over(hub: &Hub, agent_id: i64, dir: &std::path::Path) {
    for tool in keep("reading what an agent was refused", hub.store().denied_tools(agent_id)).into_iter().flatten() {
        crate::guards::report::mark(dir, &tool);
    }
}

// ----- the window's Blocked log -----

/// Why `blocked.dismiss` was refused from anything but a click in Muster's window.
pub const DISMISS_BY_CLICK: &str = "only a click in Muster's window dismisses blocked work: open the Blocked log at the top of Needs you there. \
    An agent's own item closes once it gets through";

/// `blocked.list`: the ledger, newest first. `open_count` counts every open row, whatever the filter.
pub fn list(hub: &Hub, kind: Option<Kind>, open_only: bool, limit: Option<usize>) -> Result<Value> {
    let (events, open) = hub.store().list_blocked(kind, open_only, limit.unwrap_or(LIST_DEFAULT).clamp(1, LIST_MAX))?;
    Ok(json!({"events": events.iter().map(Event::view).collect::<Vec<_>>(), "open_count": open}))
}

/// `blocked.dismiss`, once its caller is known to be the human: put exactly these rows aside. One
/// that isn't open stays as it is. The card about blocked work changes with them, or nothing does.
pub async fn dismiss(hub: &Arc<Hub>, ids: Vec<i64>) -> Result<Value> {
    anyhow::ensure!((1..=LIST_MAX).contains(&ids.len()), "name 1 to {LIST_MAX} items to dismiss");
    let hub = hub.clone();
    beside(move || {
        let done = hub.store().dismiss_blocked(&ids, now_ms())?;
        if let Some(card) = &done.card { publish(&hub, card) }
        if done.rows > 0 { changed(&hub) }
        Ok(json!({"dismissed": done.rows, "open_count": done.open}))
    }).await.context("dismissing blocked work")?
}

// ----- the watchdog -----

fn read_log(hub: &Hub, now: i64) {
    if let Some(path) = log::path() {
        keep("reading the guard log", log::ingest(hub, &path, now));
    }
}

/// Read the guard log, then open, change or withdraw the card about blocked work.
pub fn check_blocked_watchdogs(hub: &Hub, now: i64) -> Result<()> {
    read_log(hub, now);
    refresh(hub, now, Some(crate::questions::threshold_ms("MUSTER_WATCHDOG_BOUNCE_SECS", 2)))
}

fn refresh(hub: &Hub, now: i64, bounce: Option<i64>) -> Result<()> {
    if let Some(card) = hub.store().refresh_watchdog_card(now, bounce)? { publish(hub, &card) }
    Ok(())
}

fn publish(hub: &Hub, card: &crate::cards::Card) {
    tracing::info!(card = card.id, status = card.status, "changed the blocked work card");
    card.publish(hub);
}

/// What the card about blocked work says, and the events it is about.
pub(crate) struct Rollup {
    pub title: String,
    pub summary: String,
    pub details: String,
    /// Who each message is for, and its text. It names nobody else's work: the agents can be in
    /// different workspaces.
    pub messages: Vec<(String, String)>,
    pub covers: Vec<i64>,
}

/// A returned card, everything guards refused one agent on one tool, or everything the hop limit
/// stopped of one agent's calls of one tool for one receiver.
struct Incident(Vec<Event>);

impl Incident {
    fn latest(&self) -> &Event {
        self.0.iter().max_by_key(|e| (e.created_at, e.id)).expect("an incident has events")
    }

    /// "card-writer sent Q5 back 3 hours ago".
    fn what(&self, now: i64) -> String {
        let e = self.latest();
        let ago = crate::cards::age(now.saturating_sub(e.created_at).max(0));
        if e.kind == Kind::CardBounced {
            let target = e.target.as_deref().unwrap_or("a card");
            let card = e.details.label.as_ref().map_or_else(|| target.into(), |label| format!("{label} ({target})"));
            return format!("card-writer sent {card} back {ago} ago");
        }
        let times = self.0.iter().map(|e| 1 + e.details.repeats as usize).sum::<usize>();
        if e.hop_limit() {
            let to = e.target.as_deref().map(|t| if e.tool.starts_with("spawn_") { format!(" ({t})") } else { format!(" to {t}") });
            let often = if times > 1 { format!(" {times} times, last") } else { String::new() };
            return format!("the hop limit stopped its {}{}{often} {ago} ago", clip(&e.tool, 80), clip(&to.unwrap_or_default(), 80));
        }
        format!("a guard refused {} {times} times, last {ago} ago", clip(&e.tool, 80))
    }
}

/// The card's words for the open `events`, oldest first. An event stays on the card until it is
/// settled, so `covered`, those on it now, need no threshold. None: nothing calls for the human.
pub(crate) fn rollup(events: Vec<Event>, covered: &[i64], now: i64, bounce_ms: i64) -> Option<Rollup> {
    let covered: std::collections::HashSet<i64> = covered.iter().copied().collect();
    let on_card = |e: &Event| covered.contains(&e.id);
    let mut all: Vec<Incident> = Vec::new();
    let mut groups: std::collections::HashMap<(String, String, Option<String>), usize> = Default::default();
    for e in events {
        match e.kind {
            Kind::CardBounced if on_card(&e) || now.saturating_sub(e.created_at) >= bounce_ms => all.push(Incident(vec![e])),
            Kind::GuardDenied | Kind::McpRefused if e.kind == Kind::GuardDenied || e.hop_limit() => {
                // A refused message is about its receiver, as in `Store::resolve_blocked`.
                let to = e.hop_limit().then(|| e.target.as_deref().unwrap_or_default().to_lowercase());
                let at = *groups.entry((e.actor_key(), e.tool.clone(), to)).or_insert_with(|| {
                    all.push(Incident(vec![]));
                    all.len() - 1
                });
                all[at].0.push(e);
            }
            _ => {}
        }
    }
    all.retain(|i| i.0[0].kind != Kind::GuardDenied || i.0.len() >= DENIED_MIN || i.0.iter().any(on_card));
    (!all.is_empty()).then(|| words(&all, now))
}

fn words(all: &[Incident], now: i64) -> Rollup {
    /// The most copy buttons a card takes.
    const MESSAGES: usize = 20;
    // As many items as fit in `max`, and how many that leaves out.
    let fill = |max: usize, line: &dyn Fn(&Incident) -> String| {
        let mut out = String::new();
        let mut shown = 0;
        for i in all {
            let line = line(i);
            if out.chars().count() + line.chars().count() > max { break }
            out.push_str(&line);
            shown += 1;
        }
        if shown < all.len() { out.push_str(&format!("And {} more.", all.len() - shown)); }
        out.trim_end().to_string()
    };
    let reason = |e: &Event, max: usize| clip(&squash(&e.reason), max);
    let summary = format!("These agents were stopped and haven’t got through since: {}", fill(1050, &|i| {
        let e = i.latest();
        format!("{}: {} (“{}”). ", e.starts(), i.what(now), reason(e, 160))
    }));
    let details = format!("{}\n\nEach item leaves this card when its agent gets through. Marking the card done or rejecting it \
        puts aside what is on it now. Anything stopped after that opens it again.", fill(3400, &|i| {
        let e = i.latest();
        let card = e.details.card.as_deref().map(|c| format!(" The card: “{}”.", clip(&squash(c), 160))).unwrap_or_default();
        format!("{}: {}.{card} The reason: “{}”\n\n", e.starts(), i.what(now), reason(e, 400))
    }));

    const AGAIN: &str = " This message starts at hop 0, so what the hop limit stopped can go now.";
    let mut messages: Vec<(String, String, String, bool)> = Vec::new();
    for i in all {
        let e = i.latest();
        let key = e.actor_key();
        let line = format!("\n- {}. The reason: “{}”", capital(&i.what(now)), reason(e, 400));
        if let Some((_, _, text, hops)) = messages.iter_mut().find(|(k, ..)| *k == key) {
            // Past this the agent has enough to start on.
            if text.chars().count() + line.chars().count() <= 3400 { text.push_str(&line) }
            *hops |= e.hop_limit();
        } else if messages.len() < MESSAGES {
            messages.push((key, e.who(), format!("You were stopped here and haven’t got through since:{line}"), e.hop_limit()));
        }
    }
    let messages = messages.into_iter().map(|(_, who, text, hops)| (who, format!("{text}\n\nFix what each reason names and try again.{} \
        If you no longer need a card that came back, withdraw it. If you can’t fix it, tell me what is in the way.",
        if hops { AGAIN } else { "" }))).collect();
    Rollup {
        title: format!("Blocked work · {} stopped", if all.len() == 1 { "1 item".into() } else { format!("{} items", all.len()) }),
        summary, details, messages,
        covers: all.iter().flat_map(|i| i.0.iter().map(|e| e.id)).collect(),
    }
}

fn capital(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}
