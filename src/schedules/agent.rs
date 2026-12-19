//! Agents schedule for themselves (docs/SCHEDULING_PLAN.md feature 10, Phase 3), through the MCP
//! tools `list_schedules`, `propose_schedule`, `set_reminder`, `pause_schedule` and
//! `delete_schedule` (src/mcp/tools.rs; `muster schedule propose/remind/pause/rm` inside an agent's
//! session run the same tools).
//!
//! The owner's rule (docs/SCHEDULING_PLAN.md "Decisions", question 3, answer b): an agent
//! proposes, and the human approves each proposal with a click in Muster's sidebar (Needs you). The one
//! exception is a one-off reminder for the agent itself, at most 24 hours ahead, which runs
//! without approval. Recurring schedules are where runaway use comes from, so:
//!
//! - A proposal is stored with `made_by` and no time to run: the scheduler never sees it as due,
//!   and approving it (`schedules::approve`, the human's RPC only) checks it again as if made now.
//!   No tool approves, resumes or edits a schedule: an agent can pause or delete its own, never
//!   widen one (to change it, it proposes a new one, which may name the one it `replaces`: the
//!   human's click on Approve pauses that one too). A lead agent, or any session working for the
//!   human, may pause any schedule, with a notice naming who (owner, 27 Nov 2026; `pause`).
//! - Only a named agent proposes, and only while it is working for the human: a session handling
//!   scheduled or triggered work (any chain a schedule or trigger started) is refused, so a
//!   reminder can't set the next reminder and a schedule can't breed more schedules.
//! - A reminder is for the caller itself, a one-off 5 minutes to 24 hours ahead, at most
//!   `REMINDERS_WAITING_MAX` waiting at once, 15 minutes apart, `REMINDERS_PER_DAY` a day.
//!   Proposals: at most `PROPOSALS_WAITING_MAX` waiting, `PROPOSALS_PER_DAY` a day; an agent has
//!   at most `AGENT_MADE_MAX` live schedules it made. Agents propose times (a cron line or a
//!   one-off), not triggers, and no "Then…" steps: those stay the human's.
//! - Once made (a reminder) or approved (a proposal), it is an ordinary schedule: its agent must
//!   take scheduled work (a Claude subscription agent only if the human opted it in, with the
//!   7-day expiry and quiet hours on by default), and the caps, spend caps, busy, missed-run
//!   and quiet-hour rules all apply when it runs.
//!
//! Limit (as for every agent rule, docs/PROTOCOL.md "Limits"): an agent that calls the client API
//! with the client token directly, not through MCP or `muster`, is the human as far as the daemon
//! can tell. What it makes or widens that way is still held for the owner's click in Muster's
//! window (`super::Held`, `rpc::from_window`; docs/SCHEDULING_PLAN.md "Approval and its limits").

use std::collections::HashMap;

use anyhow::{Context, ensure};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};

use super::plan::{self, DAY_MS, MINUTE_MS};
use super::{At, Conversation, MadeBy, MadeKind, NoteChoice, Schedule, ScheduleInput, When, WhenInput, cron};
use crate::agents::{Agent, Origin};
use crate::hub::Hub;
use crate::model::*;

/// A reminder runs at least this far ahead...
pub const REMINDER_MIN_AHEAD_MS: i64 = 5 * MINUTE_MS;
/// ...and at most this far.
pub const REMINDER_MAX_AHEAD_MS: i64 = DAY_MS;
/// Reminders of one agent still to run, at most.
pub const REMINDERS_WAITING_MAX: usize = 3;
/// Reminders one agent sets per rolling 24 hours (deleted ones count).
pub const REMINDERS_PER_DAY: usize = 10;
/// Proposals of one agent waiting for approval, at most.
pub const PROPOSALS_WAITING_MAX: usize = 3;
/// Proposals one agent makes per rolling 24 hours (deleted or dismissed ones count).
pub const PROPOSALS_PER_DAY: usize = 10;
/// Schedules one agent made that are still live (waiting, active or paused), at most.
pub const AGENT_MADE_MAX: usize = 5;
/// A proposal nobody approved is removed after this long.
pub const PROPOSAL_KEEP_MS: i64 = 7 * DAY_MS;
/// A reminder that ran is removed this long after it ran (its message stays in the agent's log).
pub const DONE_REMINDER_KEEP_MS: i64 = DAY_MS;
pub const REASON_MAX: usize = 1000;

/// What each agent made lately (scheduler clock), for the per-day limits: kept in memory, so a
/// delete doesn't give the allowance back. (After a restart it counts at least the schedules
/// still there that were made in the last day: `made_today`.)
#[derive(Default)]
pub struct MadeLog {
    log: Mutex<HashMap<i64, Vec<(MadeKind, i64)>>>,
    /// Held from the first limit check to the record of what was made, so two calls at once
    /// (the MCP tool and `muster schedule remind` together, say) can't both pass a limit that
    /// only one of them fits in. One lock for every agent: making a schedule is rare and quick.
    making: Mutex<()>,
}

impl MadeLog {
    fn count(&self, agent: i64, kind: MadeKind, since: i64) -> usize {
        self.log.lock().get(&agent).map_or(0, |v| v.iter().filter(|(k, t)| *k == kind && *t > since).count())
    }
    fn add(&self, agent: i64, kind: MadeKind, at: i64) {
        let mut g = self.log.lock();
        let v = g.entry(agent).or_default();
        v.retain(|(_, t)| *t > at - DAY_MS);
        v.push((kind, at));
    }
}

/// How many `kind` schedules `agent` made in the 24 hours before `now`: what the log recorded,
/// or, if more (the log starts empty after a restart), those still there.
fn made_today(hub: &Hub, agent: i64, kind: MadeKind, now: i64) -> usize {
    let logged = hub.schedules.made.count(agent, kind, now - DAY_MS);
    let kept = hub
        .schedules
        .list()
        .iter()
        .filter(|s| s.made_by.as_ref().is_some_and(|m| m.agent_id == agent && m.kind == kind && m.at > now - DAY_MS))
        .count();
    logged.max(kept)
}

/// The calling agent: a named agent's own session.
fn me(hub: &Hub, caller: SessionId) -> anyhow::Result<Agent> {
    hub.agents().by_session(caller).context(
        "only named agents (the ones in Muster's sidebar) can have schedules: this session isn't one",
    )
}

/// Refused while handling scheduled or triggered work: a schedule can't make more schedules.
fn attended(hub: &Hub, caller: SessionId) -> anyhow::Result<()> {
    if let Some(p) = hub.agents().prov(caller)
        && p.origin != Origin::Human
    {
        let what = match p.origin {
            Origin::Webhook => "triggered",
            Origin::Lead => "scheduled (passed on by a lead agent)",
            _ => "scheduled",
        };
        anyhow::bail!(
            "you're handling {what} work, and nothing started by a schedule or trigger may make schedules \
             (so one can't set up the next). Once the human writes to you again you can propose one, or \
             say in your reply what you'd like scheduled."
        );
    }
    Ok(())
}

/// One schedule visible to an agent, with its slot (including a run already
/// claimed) and whether it occupies one of the agent's five places.
struct AgentSchedule {
    schedule: Schedule,
    runs_at: Option<i64>,
    counts: bool,
}

impl AgentSchedule {
    fn reminder(&self) -> bool {
        self.schedule.made_by.as_ref().is_some_and(|m| m.kind == MadeKind::Reminder)
    }

    fn proposed(&self) -> bool {
        self.schedule.made_by.as_ref().is_some_and(MadeBy::waiting)
    }

    fn label(&self) -> String {
        let s = &self.schedule;
        let state = if s.waiting_approval() {
            "waiting for approval".into()
        } else if s.paused {
            "paused".into()
        } else if self.reminder() && let Some(at) = self.runs_at {
            format!("reminder, runs {}", local(s, at))
        } else if matches!(s.when, When::Once { .. }) {
            "one-off, approved by the human".into()
        } else {
            "repeating, approved by the human".into()
        };
        format!("#{} {} ({state})", s.id, json!(s.name))
    }
}

fn is_live(hub: &Hub, s: &Schedule, runs_at: Option<i64>, now: i64) -> bool {
    if s.finished(now) { return false; }
    if s.waiting_approval() { return true; }
    if runs_at.is_none() && !s.when.is_trigger() { return false; }
    let Some(a) = hub.agents().by_id(s.agent_id) else { return false };
    plan::expires_at(s, &super::facts_for(hub, &a, s)).is_none_or(|end| now < end)
}

/// Read one snapshot under the scheduler's claim lock for both the list and its count.
fn agent_schedules(hub: &Hub, agent: i64) -> anyhow::Result<Vec<AgentSchedule>> {
    let now = hub.schedules.now();
    let (list, pending) = hub.schedules.with_pending().context("reading the schedules")?;
    let pending: HashMap<i64, i64> = pending.into_iter().map(|r| (r.schedule_id, r.slot)).collect();
    let mut result = Vec::new();
    for s in list {
        let made = s.made_by.as_ref().is_some_and(|m| m.agent_id == agent);
        if !made && s.agent_id != agent { continue; }
        let runs_at = if s.waiting_approval() || s.finished(now) { None } else { s.next_run.or_else(|| pending.get(&s.id).copied()) };
        let counts = made && is_live(hub, &s, runs_at, now);
        result.push(AgentSchedule { schedule: s, runs_at, counts });
    }
    Ok(result)
}

fn live_made(hub: &Hub, agent: i64) -> anyhow::Result<Vec<AgentSchedule>> {
    Ok(agent_schedules(hub, agent)?.into_iter().filter(|s| s.counts).collect())
}

fn places_full(what: String, schedules: &[&AgentSchedule]) -> String {
    let listed = schedules.iter().map(|s| s.label()).collect::<Vec<_>>().join(", ");
    let action = if schedules.iter().any(|s| s.reminder()) {
        "Use delete_schedule on one of your reminders to free a place; ask the human before deleting a schedule they approved."
    } else if schedules.iter().any(|s| s.proposed()) {
        "Use delete_schedule on a proposal waiting for approval to free a place; ask the human before deleting a schedule they approved."
    } else {
        "Ask the human before using delete_schedule on a schedule they approved to free a place."
    };
    format!("{what}: {listed}. {action}")
}

fn check_live_limit(mine: &[AgentSchedule]) -> anyhow::Result<()> {
    ensure!(mine.len() < AGENT_MADE_MAX, "{}", places_full(
        format!("you already have {AGENT_MADE_MAX} schedules you made"), &mine.iter().collect::<Vec<_>>()));
    Ok(())
}

/// When, as an agent gives it: exactly one of a cron line, a one-off time (`YYYY-MM-DDTHH:MM`
/// in `tz`, or unix ms) or minutes from now.
fn when_of(cron: Option<String>, at: Option<At>, in_minutes: Option<i64>, now: i64) -> anyhow::Result<WhenInput> {
    let given = cron.is_some() as u8 + at.is_some() as u8 + in_minutes.is_some() as u8;
    ensure!(given == 1, "give exactly one of cron (e.g. \"0 16 * * 5\"), at (\"YYYY-MM-DDTHH:MM\") or in_minutes");
    Ok(match (cron, at, in_minutes) {
        (Some(c), _, _) => WhenInput::Cron { cron: c },
        (_, Some(At::Ms(ms)), _) => WhenInput::Once { at: Some(ms), local: None },
        (_, Some(At::Local(l)), _) => WhenInput::Once { at: None, local: Some(l) },
        (_, _, Some(m)) => {
            ensure!((1..=366 * 24 * 60).contains(&m), "in_minutes is a whole number of minutes from 1");
            WhenInput::Once { at: Some(now + m * MINUTE_MS), local: None }
        }
        _ => unreachable!(),
    })
}

fn clean_reason(r: &str) -> anyhow::Result<String> {
    let r = crate::mcp::tools::clean_text(r).trim().to_string();
    ensure!(!r.is_empty(), "say why (reason): the human reads it before approving");
    ensure!(r.len() <= REASON_MAX, "the reason is at most {REASON_MAX} bytes");
    Ok(r)
}

fn local(s: &Schedule, ms: i64) -> String {
    let tz = cron::zone(&s.tz).unwrap_or_else(|_| jiff::tz::TimeZone::system());
    cron::format(&tz, ms, "%a %-d %b %Y %H:%M %Z")
}

/// A schedule as the agent tools show it.
fn brief(hub: &Hub, s: &Schedule, counts: bool) -> Value {
    let full = super::schedule_json(hub, s);
    json!({
        "schedule_id": s.id,
        "agent": full["agent"],
        "name": s.name,
        "prompt": s.prompt,
        "when": full["reading"],
        "status": full["status"],
        "next_run": full["next_run"].as_i64().map(|t| local(s, t)),
        "tz": s.tz,
        "starts_at": s.starts_at,
        "ends_at": s.ends_at,
        "max_runs": s.max_runs,
        "runs_completed": s.runs_completed,
        "estimate": full["estimate"]["text"],
        "made_by": s.made_by.as_ref().map(|m| json!({"agent": m.agent, "kind": m.kind, "approved": m.approved_at.is_some()})),
        "counts_toward_limit": counts,
        "last_run": full["last_run"].get("outcome"),
    })
}

/// The MCP schedule tools, run as session `caller` (src/mcp/tools.rs checks the rate limit).
pub fn tool(hub: &Hub, caller: SessionId, name: &str, args: Value) -> anyhow::Result<Value> {
    // Pausing is any session's, under its own rule (`pause`); the rest is a named agent's.
    if name == "pause_schedule" {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct P {
            schedule_id: i64,
        }
        let p: P = serde_json::from_value(args)?;
        return pause(hub, caller, p.schedule_id);
    }
    let me = me(hub, caller)?;
    let now = hub.schedules.now();
    match name {
        "list_schedules" => {
            ensure!(args.as_object().is_none_or(|o| o.is_empty()), "list_schedules takes no arguments");
            let schedules = agent_schedules(hub, me.id)?;
            let live = schedules.iter().filter(|s| s.counts).count();
            let list: Vec<_> = schedules.iter().map(|s| brief(hub, &s.schedule, s.counts)).collect();
            Ok(json!({
                "schedules": list,
                "takes_scheduled_work": me.accepts_origins.contains(&Origin::Schedule),
                "limits": {
                    "reminder": "a one-off for yourself, 5 minutes to 24 hours ahead, no approval",
                    "proposals": "the human approves each one in Muster's sidebar (Needs you)",
                    "reminders_waiting_max": REMINDERS_WAITING_MAX,
                    "proposals_waiting_max": PROPOSALS_WAITING_MAX,
                    "live_schedules_you_made": live,
                    "live_schedules_you_made_max": AGENT_MADE_MAX,
                },
            }))
        }
        "set_reminder" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct P {
                prompt: String,
                #[serde(default)]
                in_minutes: Option<i64>,
                #[serde(default)]
                at: Option<At>,
                #[serde(default)]
                name: Option<String>,
                #[serde(default)]
                tz: Option<String>,
            }
            let p: P = serde_json::from_value(args)?;
            attended(hub, caller)?;
            // Its own agent must take scheduled work at all (the human's opt-in), said first.
            super::check_agent(hub, &me, Origin::Schedule).map_err(reword)?;
            let when = when_of(None, p.at, p.in_minutes, now)?;
            let tz = p.tz.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).unwrap_or_else(cron::local_zone_name);
            let When::Once { at } = when.resolve(&tz)? else { unreachable!() };
            ensure!(
                at - now >= REMINDER_MIN_AHEAD_MS && at - now <= REMINDER_MAX_AHEAD_MS,
                "a reminder is a one-off for yourself 5 minutes to 24 hours ahead; for anything later or recurring, use propose_schedule (the human approves it)"
            );
            // From the first check to the record of it: one call at a time.
            let _making = hub.schedules.made.making.lock();
            let mine = live_made(hub, me.id)?;
            let waiting: Vec<_> = mine.iter().filter(|s| s.reminder() && s.runs_at.is_some()).collect();
            ensure!(waiting.len() < REMINDERS_WAITING_MAX, "{}", places_full(
                format!("you already have {} reminders waiting (at most {REMINDERS_WAITING_MAX})", waiting.len()), &waiting));
            ensure!(
                waiting.iter().filter_map(|s| s.runs_at).all(|t| (t - at).abs() >= plan::MIN_GAP_MS),
                "another of your reminders runs within 15 minutes of that time: reminders are at least 15 minutes apart"
            );
            check_live_limit(&mine)?;
            let today = made_today(hub, me.id, MadeKind::Reminder, now);
            ensure!(today < REMINDERS_PER_DAY, "you set {today} reminders in the last 24 hours (at most {REMINDERS_PER_DAY})");
            // Quiet hours: on by default for a Claude subscription agent, and not for the agent to
            // turn off. A reminder that would only be skipped is refused now.
            let f = super::facts(hub, &me);
            let settings = hub.schedules.settings();
            if f.subscription_claude && super::quiet_of(&settings).contains(at) {
                anyhow::bail!(
                    "that time is in the quiet hours ({}–{}), when your scheduled work is skipped: pick a time outside them",
                    settings.quiet_start,
                    settings.quiet_end
                );
            }
            let name = p.name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| {
                let first = p.prompt.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
                crate::agents::truncate_bytes(&format!("Reminder: {first}"), 60)
            });
            let req = ScheduleInput {
                agent: Some(me.name.clone()),
                name: Some(name),
                prompt: Some(p.prompt),
                when: Some(WhenInput::Once { at: Some(at), local: None }),
                tz: Some(tz),
                conversation: Some(Conversation::Continue),
                ..Default::default()
            };
            let made = MadeBy { agent_id: me.id, agent: me.name.clone(), session_id: Some(caller), kind: MadeKind::Reminder, reason: String::new(), at: now, approved_at: None, replaces: None };
            let s = super::create_as(hub, req, Some(made), None).map_err(reword)?;
            hub.schedules.made.add(me.id, MadeKind::Reminder, now);
            Ok(json!({
                "schedule_id": s.id,
                "status": "active",
                "runs_at": local(&s, at),
                "note": "Muster sends you this prompt then, marked as scheduled (no approval needed for a one-off reminder for yourself). \
                         While you handle it you can't set another reminder. delete_schedule cancels it.",
            }))
        }
        "propose_schedule" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct P {
                #[serde(default)]
                agent: Option<String>,
                prompt: String,
                reason: String,
                #[serde(default)]
                cron: Option<String>,
                #[serde(default)]
                at: Option<At>,
                #[serde(default)]
                in_minutes: Option<i64>,
                #[serde(default)]
                name: Option<String>,
                #[serde(default)]
                tz: Option<String>,
                #[serde(default)]
                conversation: Option<Conversation>,
                #[serde(default)]
                quiet_hours: Option<bool>,
                #[serde(default)]
                daily_cap: Option<u32>,
                starts_at: Option<At>,
                ends_at: Option<At>,
                max_runs: Option<u32>,
                #[serde(default)]
                note_id: Option<NoteId>,
                /// A schedule this one replaces: the human's click on Approve pauses it too.
                #[serde(default)]
                replaces: Option<i64>,
            }
            let p: P = serde_json::from_value(args)?;
            attended(hub, caller)?;
            let reason = clean_reason(&p.reason)?;
            // Any schedule that is there now: the human's click is what pauses it (owner, 27 Nov
            // 2026), so it needn't be one the caller could pause itself.
            let replaces = match p.replaces {
                Some(id) => {
                    let old = hub.schedules.get(id).with_context(|| format!("no schedule {id} to replace (see list_schedules)"))?;
                    Some(super::Replaces { id: old.id, name: old.name, created_at: old.created_at })
                }
                None => None,
            };
            let when = when_of(p.cron, p.at, p.in_minutes, now)?;
            let target = match p.agent.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
                Some(n) => hub.agents().get(n).ok_or_else(|| crate::agents::no_agent(hub, n))?,
                None => me.clone(),
            };
            let _making = hub.schedules.made.making.lock();
            let schedules = agent_schedules(hub, me.id)?;
            // A proposal past its end frees a live place but still occupies an approval card.
            let waiting = schedules.iter().filter(|s| s.proposed() && s.schedule.made_by.as_ref().is_some_and(|m| m.agent_id == me.id)).count();
            let mine: Vec<_> = schedules.into_iter().filter(|s| s.counts).collect();
            ensure!(waiting < PROPOSALS_WAITING_MAX, "{waiting} of your proposals are already waiting for the human (at most {PROPOSALS_WAITING_MAX})");
            check_live_limit(&mine)?;
            let today = made_today(hub, me.id, MadeKind::Proposal, now);
            ensure!(today < PROPOSALS_PER_DAY, "you made {today} proposals in the last 24 hours (at most {PROPOSALS_PER_DAY})");
            if let Some(n) = p.note_id {
                crate::notes::get(hub, n)?;
            }
            let req = ScheduleInput {
                agent: Some(target.name.clone()),
                name: p.name,
                prompt: Some(p.prompt),
                when: Some(when),
                tz: p.tz,
                conversation: p.conversation,
                quiet_hours: p.quiet_hours,
                daily_cap: p.daily_cap.map(Some),
                starts_at: p.starts_at.map(Some),
                ends_at: p.ends_at.map(Some),
                max_runs: p.max_runs.map(Some),
                note: p.note_id.map(|id| Some(NoteChoice::Id { id })),
                ..Default::default()
            };
            let replaced = replaces.as_ref().map(|r| format!(" Approving it pauses schedule {} ({}).", r.id, r.name)).unwrap_or_default();
            let made = MadeBy { agent_id: me.id, agent: me.name.clone(), session_id: Some(caller), kind: MadeKind::Proposal, reason, at: now, approved_at: None, replaces };
            let s = super::create_as(hub, req, Some(made), None).map_err(reword)?;
            hub.schedules.made.add(me.id, MadeKind::Proposal, now);
            drop(_making);
            let j = super::schedule_json(hub, &s);
            let reading = j["reading"].as_str().unwrap_or("").to_string();
            let on = if target.id == me.id { String::new() } else { format!(" on {}", target.name) };
            super::run::alert(
                hub,
                "info",
                &format!("{} proposes a schedule: \"{}\"", me.name, s.name),
                &format!("{reading}{on}.{replaced} Approve or dismiss it in Needs you at the top of Muster's sidebar."),
            );
            Ok(json!({
                "schedule_id": s.id,
                "status": "proposed",
                "agent": target.name,
                "when": reading,
                "estimate": j["estimate"]["text"],
                "note": "It doesn't run until the human approves it in Muster's sidebar (they may edit it first). \
                         list_schedules shows whether it was approved; dismissed proposals disappear.",
            }))
        }
        "delete_schedule" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct P {
                schedule_id: i64,
            }
            let p: P = serde_json::from_value(args)?;
            let s = hub.schedules.get(p.schedule_id).with_context(|| format!("no schedule {} (see list_schedules)", p.schedule_id))?;
            ensure!(
                s.made_by.as_ref().is_some_and(|m| m.agent_id == me.id),
                "you didn't make schedule {}: only the human can delete it (pause_schedule pauses one that runs on you)",
                s.id
            );
            super::remove(hub, s.id)?;
            Ok(json!({"deleted": s.id}))
        }
        _ => anyhow::bail!("unknown schedule tool"),
    }
}

/// Is the caller's current work the human's, for pausing any schedule (owner, 27 Nov 2026)? Read
/// from its route (`agents::send_prov`), never from anything it passes: the human typed its turn
/// (no provenance), or it came along a chain the human started (origin human), or a lead agent's
/// (origin lead: a lead's scheduled work, `agents::sending_prov`, and what it sent on). A trigger's
/// or an add-on's work, and a non-lead's scheduled work, isn't.
fn for_the_human(hub: &Hub, caller: SessionId) -> bool {
    hub.agents().send_prov(caller).is_none_or(|p| matches!(p.origin, Origin::Human | Origin::Lead))
}

/// `pause_schedule` (and `muster schedule pause` in a session): a schedule that runs on the
/// calling agent or that it made, always; any schedule for a lead agent (in any turn) and when
/// the caller works for the human (`for_the_human`). Muster says who paused what, so a pause
/// never goes unseen. Pausing only narrows: resuming, making and changing stay the human's.
fn pause(hub: &Hub, caller: SessionId, id: i64) -> anyhow::Result<Value> {
    let s = hub.schedules.get(id).with_context(|| format!("no schedule {id} (see list_schedules)"))?;
    let agent = hub.agents().by_session(caller);
    let own = agent.as_ref().is_some_and(|a| s.agent_id == a.id || s.made_by.as_ref().is_some_and(|m| m.agent_id == a.id));
    // A lead agent pauses any schedule in any turn (owner, 27 Nov 2026: "lead agents ... may
    // pause ANY schedule"); pausing only narrows, and the notice says who did it.
    let lead = agent.as_ref().is_some_and(crate::agents::is_lead);
    ensure!(
        own || lead || for_the_human(hub, caller),
        "schedule {id} neither runs on you nor was made by you, and you're handling scheduled or triggered work: \
         only the human (or a lead agent, or a session working for the human) can pause it"
    );
    let was_paused = s.paused;
    let j = super::set_paused(hub, s.id, true, None)?;
    if !was_paused {
        let who = crate::agents::sender_label(agent.as_ref(), caller);
        super::run::alert_schedule(hub, "info", &format!("{who} paused schedule {} ({})", s.id, s.name), "", s.id);
    }
    Ok(json!({"schedule_id": s.id, "status": j["status"], "note": "Only the human can resume it."}))
}

/// The human-facing errors of `create`, said to an agent.
fn reword(e: anyhow::Error) -> anyhow::Error {
    let t = format!("{e:#}");
    if t.contains("doesn't take scheduled work") {
        return anyhow::anyhow!(
            "{t} Only the human can change that: say in your reply what you'd like scheduled, and why."
        );
    }
    e
}

// ----- the estimate shown with a proposal -----

/// What a schedule would use: runs in the coming week (after quiet hours and the caps), what
/// pays for them, and the caps that bound them. Shown with every schedule an agent made.
pub fn estimate(hub: &Hub, agent: &Agent, s: &Schedule, now: i64) -> Value {
    let settings = hub.schedules.settings();
    let f = super::facts_for(hub, agent, s);
    let quiet = super::quiet_of(&settings);
    let tz = cron::zone(&s.tz).unwrap_or(jiff::tz::TimeZone::UTC);
    let per_day_cap = s.daily_cap.unwrap_or(u32::MAX).min(settings.unattended_cap);
    let horizon = now + 7 * DAY_MS;
    let expiry = plan::expiry_if_approved(s, &f, now);
    let mut first = None;
    let (week, busiest) = match &s.when {
        _ if s.finished(now) => (Some(0), Some(0)),
        When::Once { at } => {
            first = (*at > now && s.allows(*at)).then_some(*at);
            let n = u32::from(first.is_some_and(|t| t <= horizon));
            (Some(n), Some(n))
        }
        When::Cron { cron: line } => match cron::Cron::parse(line) {
            Ok(c) => {
                let mut days: std::collections::BTreeMap<String, u32> = Default::default();
                let mut t = s.starts_at.map_or(now, |a| now.max(a.saturating_sub(1)));
                let mut total = 0;
                for _ in 0..(7 * 24 * 4 + 8) {
                    let Some(n) = c.next_after(&tz, t) else { break };
                    if !s.allows(n) || total >= s.remaining() {
                        break;
                    }
                    first.get_or_insert(n);
                    if n > horizon || expiry.is_some_and(|end| n >= end) {
                        break;
                    }
                    t = n;
                    if s.quiet_hours && quiet.contains(n) {
                        continue;
                    }
                    let day = days.entry(cron::format(&tz, n, "%Y-%m-%d")).or_default();
                    if *day < per_day_cap {
                        *day += 1;
                        total += 1;
                    }
                }
                (Some(total), Some(days.values().copied().max().unwrap_or(0)))
            }
            Err(_) => (None, None),
        },
        // A trigger runs when its event comes: at most its daily cap.
        _ => (None, s.daily_cap.or(s.max_runs).map(|_| per_day_cap.min(s.remaining()))),
    };
    let warning = plan::expiry_warning(s, &f, first, now);
    let later = first.filter(|&t| t > horizon && s.starts_at.is_some());
    let billing = if f.subscription_claude {
        "claude_subscription"
    } else if crate::spend::bills_openrouter(hub, agent) {
        "openrouter"
    } else if agent.kind == SessionKind::Codex {
        "codex"
    } else {
        "other"
    };
    let recent = hub.store().count_unattended_since(agent.id, now_ms() - 7 * DAY_MS).unwrap_or(0);
    // Its times are in its own zone: said whenever that isn't this computer's, with the time
    // here for a one-off (an owner in London reading "08:30" for Los Angeles).
    let here = cron::local_zone_name();
    let other_zone = !s.when.is_trigger() && s.tz.trim() != here;
    // "America/Los Angeles", as the panel writes it.
    let zone = s.tz.trim().replace('_', " ");
    let mut lines = Vec::new();
    lines.push(match (&s.when, week, busiest) {
        _ if s.finished(now) => "Finished.".to_string(),
        _ if let Some(message) = warning => message.to_string(),
        _ if let Some(t) = later => format!("First run {}; none in the coming week.", local(s, t)),
        (When::Once { .. }, _, _) if first.is_none() => "No run within the remaining window.".to_string(),
        (When::Once { at }, _, _) if other_zone => format!(
            "One run, {} {} time ({} here).",
            cron::format(&tz, *at, "%a %-d %b at %H:%M"),
            zone,
            cron::format(&jiff::tz::TimeZone::system(), *at, "%a %H:%M")
        ),
        (When::Once { at }, _, _) => format!("One run, {}.", cron::format(&tz, *at, "%a %-d %b at %H:%M")),
        (_, Some(0), _) => "No run in the coming week (quiet hours or its timing).".to_string(),
        (_, Some(w), Some(b)) => format!(
            "About {w} run{} in the coming week (at most {b} a day){}.",
            if w == 1 { "" } else { "s" },
            if other_zone { format!(", at {zone} times") } else { String::new() }
        ),
        (_, None, Some(b)) => format!("Runs when its event comes, at most {b} a day."),
        _ => "Runs when its event comes.".to_string(),
    });
    // Cards already show a separate Limits row. Include the dates and progress in the
    // standalone text that the CLI and MCP tools receive.
    let mut limits = String::new();
    if let Some(t) = s.starts_at {
        limits.push_str(&format!(" Starts {}.", local(s, t)));
    }
    if let Some(t) = s.ends_at {
        limits.push_str(&format!(" Ends {} (exclusive).", local(s, t)));
    }
    if let Some(max) = s.max_runs {
        limits.push_str(&format!(" {} of {max} runs completed.", s.runs_completed));
    }
    lines.push(match billing {
        "claude_subscription" => format!(
            "Uses your Claude subscription ({} is opted in to scheduled work){}; quiet hours {}.",
            agent.name,
            if s.when.recurs() { ": stops 7 days after approval unless you renew it" } else { "" },
            if s.quiet_hours { "on" } else { "off" }
        ),
        "openrouter" => {
            let own = settings.agent_spend_caps.get(&agent.id).map(|c| format!("; {} at {}", agent.name, crate::spend::money(*c as f64 / 100.0))).unwrap_or_default();
            format!(
                "Pay per use on OpenRouter: each run costs what its tokens cost. All OpenRouter agents together stop at {} a day{own}.",
                crate::spend::money(settings.spend_cap_cents as f64 / 100.0)
            )
        }
        "codex" => "Uses this computer's Codex login (your OpenAI plan).".to_string(),
        _ => "Uses the agent's own login.".to_string(),
    });
    lines.push(format!(
        "{} takes at most {} scheduled or triggered messages a day in all ({recent} in the last 7 days).",
        agent.name, settings.unattended_cap
    ));
    json!({
        "runs_per_week": week,
        "max_per_day": busiest,
        "billing": billing,
        "recent_unattended_7d": recent,
        // How often, what pays for it, the caps that bound it: one sentence each.
        "lines": lines,
        "text": format!("{}{limits}", lines.join(" ")),
    })
}

/// The scheduler's tidying (`run::tick`): proposals nobody approved within 7 days go, and so do
/// schedules made outside Muster's window that nobody approved within 7 days (`Held`), and
/// reminders a day after they ran. Each is decided again as it is removed, under the schedules'
/// lock (`remove_if`): one approved meanwhile stays.
pub fn tidy(hub: &Hub, now: i64) {
    for s in hub.schedules.list() {
        if stale(hub, &s, now).is_none() {
            continue;
        }
        match super::remove_if(hub, s.id, |cur| stale(hub, cur, now)) {
            Ok(Some(Some(notice))) => hub.notice("info", notice),
            Ok(_) => {}
            Err(e) => tracing::warn!(schedule = s.id, "tidying a schedule: {e:#}"),
        }
    }
}

/// Should the tidying remove `s` now? `Some(the notice to show, if any)`.
fn stale(hub: &Hub, s: &Schedule, now: i64) -> Option<Option<String>> {
    if s.made_by.is_none()
        && let Some(h) = &s.held
        && h.what.contains(&super::HeldWhat::Made)
        && now - h.at >= super::HELD_KEEP_MS
    {
        return Some(Some(format!("The schedule \"{}\", made outside Muster's window, waited 7 days without approval and was removed.", s.name)));
    }
    let m = s.made_by.as_ref()?;
    if m.waiting() {
        return (now - m.at >= PROPOSAL_KEEP_MS)
            .then(|| Some(format!("{}'s proposal \"{}\" waited 7 days without approval and was removed.", m.agent, s.name)));
    }
    (m.kind == MadeKind::Reminder
        && s.next_run.is_none()
        && s.last_slot.is_some_and(|t| now - t >= DONE_REMINDER_KEEP_MS)
        && !hub.store().pending_runs().unwrap_or_default().iter().any(|r| r.schedule_id == s.id))
    .then_some(None)
}
