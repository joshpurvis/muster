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
//! Messaging limits are kept for the record. They never open the card.
//!
//! Where guard refusals come from:
//! - Muster's own card guard on MCP calls (`mcp-card-guard`);
//! - the guards Muster runs inside Antigravity and Codex, reported to `POST /hook/guard_denied`
//!   (src/guards/report.rs);
//! - the log a guard script keeps itself (src/blocked/log.rs). Claude Code runs its hooks without
//!   Muster, so the log is the only trace of those.
//!
//! The same script also logs what it refuses for the first two, so one refusal can arrive twice.
//! A row keeps what its guards said (`Details::said`). A log line with the same folder and tool,
//! from around the same time, whose reason is part of that, joins the row instead of adding one.
//! A row takes a line once for each guard that said it, so two equal refusals stay two.
use crate::{
    hub::Hub,
    model::{SessionId, SessionKind, now_ms},
    relay::{self, Who},
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod log;
#[cfg(test)]
mod tests;

pub use log::LogMark;

/// `source` of a refusal known only from the log its guard keeps.
pub const GUARD_LOG: &str = "card-guard-jsonl";
/// How far apart a refusal's row and its line in the guard log can be. The log can name only the
/// minute, and a guard may run for two.
pub const PAIR_MS: i64 = 10 * 60_000;
/// Two refusals within this time open the card.
pub const WINDOW_MS: i64 = 24 * 3_600_000;
const DENIED_MIN: usize = 2;

const REASON_MAX: usize = 1000;
const NAME_MAX: usize = 200;
/// Room for what several guards said about one call.
const SAID_MAX: usize = 2 * crate::guards::MAX_REASON;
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
    /// The folders it works in: all that a line in the guard log says about its session.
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
}

/// What a row keeps besides its columns. It never leaves this machine's database.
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub said: Option<String>,
    /// The log lines this row has taken.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub logged: Vec<String>,
    /// Later refusals counted here instead of on rows of their own.
    #[serde(skip_serializing_if = "is_zero")]
    pub repeats: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Details {
    /// Can this refusal still take a log line that says `why`? Once for each guard that said it.
    pub(crate) fn logs(&self, why: &str) -> bool {
        // A long reason is cut on its row.
        let said = self.said.as_ref().map_or(0, |said| said.matches(why.trim_end_matches('…')).count());
        self.logged.iter().filter(|w| *w == why).count() < said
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
        let some = |s: &str| Some(clip(&squash(&crate::mcp::tools::clean_text(s)), NAME_MAX)).filter(|s| !s.is_empty());
        let name = actor.name.as_deref().and_then(some);
        New {
            created_at,
            kind,
            actor: Actor { name, ..actor },
            tool: bounded(tool_name(tool), NAME_MAX),
            target: target.and_then(some),
            reason: some(reason).map_or_else(|| "no reason given".into(), |_| bounded(reason, REASON_MAX)),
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

fn clip(text: &str, max: usize) -> String {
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

/// What a call was about, from its arguments: a pull request, a card, a question, or the agent or
/// session it was for. The arguments are unchecked, so only short names of a known shape count.
pub(crate) fn target(tool: &str, args: &Value) -> Option<String> {
    let number = |key: &str| args[key].as_i64().filter(|n| *n > 0);
    let text = |key: &str| args[key].as_str().map(str::trim).filter(|s| !s.is_empty() && s.chars().count() <= 100);
    match tool_name(tool) {
        "post_pr" | "withdraw_pr" | "merge_pr" => {
            let name = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
            let repo = text("repo").filter(|r| r.split_once('/').is_some_and(|(owner, repo)| name(owner) && name(repo)))?;
            Some(pr_target(repo, number("number")?))
        }
        "update_card" | "withdraw_card" => number("id").map(|n| format!("A{n}")),
        "withdraw_question" | "record_answer" | "update_question_follow_through" => number("number").map(|n| format!("Q{n}")),
        "spawn_session" | "spawn_agent" => text("kind").map(Into::into),
        _ => text("agent").or_else(|| text("bot")).map(Into::into)
            .or_else(|| number("session_id").map(|n| format!("session {n}"))),
    }
}

fn pr_target(repo: &str, number: impl std::fmt::Display) -> String {
    format!("{repo}#{number}")
}

// ----- keeping -----

/// The ledger is a side record: a failure to keep it never fails the work it is about.
fn keep<T>(what: &str, result: Result<T>) -> Option<T> {
    result.inspect_err(|e| tracing::warn!("{what}: {e:#}")).ok()
}

/// How an MCP call ended, for the ledger.
pub enum End<'a> {
    /// The card guards refused it in `cwd`. `said`: what each said.
    Guarded { cwd: &'a str, said: &'a [String] },
    /// A messaging limit, or a rule about progress reports, refused it.
    Refused(&'a str),
    Done,
}

/// Session `caller` called Muster's tool `tool`.
pub fn called(hub: &Hub, caller: SessionId, tool: &str, args: &Value, end: End) {
    let target = target(tool, args);
    match end {
        End::Guarded { cwd, said } => guard_denied(hub, caller, tool, target.as_deref(), Some(cwd), said, "mcp-card-guard"),
        End::Refused(why) => mcp_refused(hub, caller, tool, target.as_deref(), why),
        End::Done => succeeded(hub, caller, tool, target.as_deref()),
    }
}

/// Guards refused a call of `tool` by session `caller`. `cwd`: where they ran. `said`: what each
/// said.
fn guard_denied(hub: &Hub, caller: SessionId, tool: &str, target: Option<&str>, cwd: Option<&str>, said: &[String], source: &'static str) {
    let mut e = New::at(now_ms(), Kind::GuardDenied, Actor::session(hub, caller), tool, target, &said.join("\n"), source);
    e.details.cwd = cwd.map(Into::into);
    e.details.said = Some(clip(&said.iter().map(|s| squash(&crate::mcp::tools::clean_text(s))).collect::<Vec<_>>().join("\n"), SAID_MAX));
    keep("keeping a guard's refusal", hub.store().record_blocked(&e));
}

fn mcp_refused(hub: &Hub, caller: SessionId, tool: &str, target: Option<&str>, why: &str) {
    let e = New::at(now_ms(), Kind::McpRefused, Actor::session(hub, caller), tool, target, why, "mcp");
    keep("keeping a refused call", hub.store().record_blocked(&e));
}

fn succeeded(hub: &Hub, caller: SessionId, tool: &str, target: Option<&str>) {
    let now = now_ms();
    // The refusals before this success may still wait in the log. Read them first, or they would
    // come in later as if nothing had followed.
    if crate::mcp::tools::card_write(tool) {
        read_log(hub, now);
    }
    let who = Actor::session(hub, caller);
    let kinds = [Kind::GuardDenied, Kind::McpRefused];
    let mut settled = keep("settling refusals", hub.store().resolve_blocked(&who, tool_name(tool), target, &kinds, now)).unwrap_or(0);
    if tool_name(tool) == "merge_pr" && let Some(pr) = target {
        settled += keep("settling a merged pull request", hub.store().resolve_bounced(None, "post_pr", pr, now)).unwrap_or(0);
    }
    settle(hub, settled, now);
}

/// Something on the card may be settled: change the card now instead of at the next check. Only
/// the check adds to it, so an agent on its next try isn't on the card in between.
fn settle(hub: &Hub, settled: usize, now: i64) {
    if settled > 0 {
        keep("updating the blocked work card", refresh(hub, now, None));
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
    keep("keeping a returned card", hub.store().record_blocked(&e));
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

/// `POST /hook/guard_denied` and `/hook/guard_passed` from session `caller`'s own guard process.
/// None: another event.
pub fn hook(hub: &Hub, caller: SessionId, event: &str, body: &Value) -> Option<Result<()>> {
    let passed = match event {
        "guard_denied" => false,
        "guard_passed" => true,
        _ => return None,
    };
    let text = |key: &str| body[key].as_str().filter(|s| !s.is_empty());
    Some((|| {
        let tool = text("tool").context("tool required")?;
        if passed {
            let now = now_ms();
            let who = Actor::session(hub, caller);
            settle(hub, hub.store().resolve_blocked(&who, tool_name(tool), None, &[Kind::GuardDenied], now)?, now);
            return Ok(());
        }
        let source = match hub.session(caller).map(|s| s.kind) {
            Some(SessionKind::Antigravity) => "agy-guard",
            Some(SessionKind::Codex) => "codex-guard",
            _ => "guard",
        };
        guard_denied(hub, caller, tool, text("target"), text("cwd"), &[text("reason").unwrap_or_default().into()], source);
        Ok(())
    })())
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
    if let Some(card) = hub.store().refresh_watchdog_card(now, bounce)? {
        tracing::info!(card = card.id, status = card.status, "changed the blocked work card");
        card.publish(hub);
    }
    Ok(())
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

/// A returned card, or everything guards refused one agent on one tool.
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
        format!("a guard refused {} {times} times, last {ago} ago", clip(&e.tool, 80))
    }
}

/// The card's words for the open `events`, oldest first. An event stays on the card until it is
/// settled, so `covered`, those on it now, need no threshold. None: nothing calls for the human.
pub(crate) fn rollup(events: Vec<Event>, covered: &[i64], now: i64, bounce_ms: i64) -> Option<Rollup> {
    let covered: std::collections::HashSet<i64> = covered.iter().copied().collect();
    let on_card = |e: &Event| covered.contains(&e.id);
    let mut all: Vec<Incident> = Vec::new();
    let mut denied: std::collections::HashMap<(String, String), usize> = Default::default();
    for e in events {
        match e.kind {
            Kind::CardBounced if on_card(&e) || now.saturating_sub(e.created_at) >= bounce_ms => all.push(Incident(vec![e])),
            Kind::GuardDenied => {
                let at = *denied.entry((e.actor_key(), e.tool.clone())).or_insert_with(|| {
                    all.push(Incident(vec![]));
                    all.len() - 1
                });
                all[at].0.push(e);
            }
            _ => {}
        }
    }
    all.retain(|i| i.0[0].kind == Kind::CardBounced || i.0.len() >= DENIED_MIN || i.0.iter().any(on_card));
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

    let mut messages: Vec<(String, String, String)> = Vec::new();
    for i in all {
        let e = i.latest();
        let key = e.actor_key();
        let line = format!("\n- {}. The reason: “{}”", capital(&i.what(now)), reason(e, 400));
        if let Some((_, _, text)) = messages.iter_mut().find(|(k, ..)| *k == key) {
            // Past this the agent has enough to start on.
            if text.chars().count() + line.chars().count() <= 3400 { text.push_str(&line) }
        } else if messages.len() < MESSAGES {
            messages.push((key, e.who(), format!("You were stopped here and haven’t got through since:{line}")));
        }
    }
    let messages = messages.into_iter().map(|(_, who, text)| (who, format!("{text}\n\nFix what each reason names and try again. \
        If you no longer need a card that came back, withdraw it. If you can’t fix it, tell me what is in the way."))).collect();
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
