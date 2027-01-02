//! Phase 3 with a fake clock: agents' proposals (nothing runs before the human approves, and the
//! approval checks again), reminders (one-off, self, 24 hours, the limits that stop chains and
//! bursts), what an agent may pause or delete, the estimate, and the file-change trigger (the
//! owner's folders only, ctime cursor, debounce, an agent's own changes ignored).

use serde_json::{Value, json};

use super::super::plan::{self, Action};
use super::super::*;
use super::{Fixture, LONDON, at};
use crate::agents::{Origin, Prov};

const MIN: i64 = 60_000;

/// Link agent `name` to session `sid`, so tool calls from `sid` are that agent's.
fn as_agent(f: &Fixture, name: &str, sid: SessionId) {
    let a = f.hub.agents().get(name).unwrap();
    f.hub.agents().link_session(f.hub.store(), a.id, Some(sid)).unwrap();
}

fn tool(f: &Fixture, sid: SessionId, name: &str, args: Value) -> anyhow::Result<Value> {
    agent::tool(&f.hub, sid, name, args)
}

fn err(r: anyhow::Result<Value>) -> String {
    format!("{:#}", r.unwrap_err())
}

fn no_quiet_hours(f: &Fixture) {
    set_settings(&f.hub, serde_json::from_value(json!({"quiet_start": "00:00", "quiet_end": "00:00"})).unwrap(), true).unwrap();
}

// ----- proposals -----

#[test]
fn subscription_expiry_must_follow_the_first_slot() {
    let now = at("UTC", "2027-01-01T09:00");
    let f = Fixture::new(now);
    as_agent(&f, "worker", 41);
    let expiry = now + plan::EXPIRY_MS;
    let timing = |start| json!({"agent":"cleo", "tz":"UTC", "starts_at":start, "when":{"kind":"cron","cron":"0 9 * * *"}});
    let propose = |start| tool(&f, 41, "propose_schedule", json!({
        "agent":"cleo", "prompt":"Check", "reason":"Trial", "cron":"0 9 * * *", "tz":"UTC", "starts_at":start,
    }));
    // Both a start eight days out and one just inside the week with its first slot at expiry.
    for start in [expiry + plan::DAY_MS, expiry - MIN] {
        let p = preview(&f.hub, serde_json::from_value(timing(start)).unwrap()).unwrap();
        assert_eq!(p["expiry_warning"], plan::EXPIRES_BEFORE_START);
        let mut input = timing(start);
        input["prompt"] = json!("Check");
        assert_eq!(f.create(input).unwrap_err().to_string(), plan::EXPIRES_BEFORE_START);
        assert!(err(propose(start)).contains(plan::EXPIRES_BEFORE_START));
    }
    assert!(f.hub.schedules.list().is_empty());
    let id = propose(expiry - plan::DAY_MS).unwrap()["schedule_id"].as_i64().unwrap();
    let j = update(&f.hub, serde_json::from_value(json!({"id":id,"starts_at":expiry})).unwrap()).unwrap();
    assert_eq!(j["estimate"]["lines"][0], plan::EXPIRES_BEFORE_START);
    assert_eq!(j["estimate"]["runs_per_week"], 0);
    assert!(err(approve(&f.hub, id, None)).contains(plan::EXPIRES_BEFORE_START));
    assert!(f.hub.schedules.get(id).unwrap().waiting_approval());
    // Approving later grants exactly seven days from approval, never from starts_at.
    f.set(now + MIN);
    let j = approve(&f.hub, id, None).unwrap();
    assert_eq!(j["next_run"], expiry);
    assert_eq!(j["expires_at"], expiry + MIN);
    // An outside edit does not restart those seven days.
    f.set(now + plan::DAY_MS);
    update_held(&f.hub, serde_json::from_value(json!({"id":id, "prompt":"Review","starts_at":expiry + MIN})).unwrap(), WHY).unwrap();
    assert!(err(approve(&f.hub, id, None)).contains(plan::EXPIRES_BEFORE_START));
    renew(&f.hub, id, Some(WHY)).unwrap();
    f.set(now + plan::DAY_MS + MIN);
    assert_eq!(approve(&f.hub, id, None).unwrap()["expires_at"], expiry + plan::DAY_MS + MIN);
}

#[test]
fn later_phases_estimate_the_first_actual_slot_in_the_schedule_zone() {
    let now = at(LONDON, "2027-01-01T08:00");
    let f = Fixture::new(now);
    as_agent(&f, "worker", 41);
    for (agent, start) in [("worker", "2027-01-08T07:00"), ("orla", "2027-01-09T12:00")] {
        let r = tool(&f, 41, "propose_schedule", json!({
            "agent":agent, "tz":LONDON, "prompt":"Review", "reason":"Trial", "cron":"0 9 * * 1", "starts_at":start,
        })).unwrap();
        let j = approve(&f.hub, r["schedule_id"].as_i64().unwrap(), None).unwrap();
        assert_eq!(j["estimate"]["runs_per_week"], 0);
        assert_eq!(j["estimate"]["lines"][0], "First run Mon 11 Jan 2027 09:00 GMT; none in the coming week.");
        assert_eq!(j["next_run"], at(LONDON, "2027-01-11T09:00"));
    }
    // Subscription one-offs don't expire.
    let t = now + 8 * plan::DAY_MS;
    assert_eq!(f.create(json!({"agent":"cleo","prompt":"Review","when":{"kind":"once","at":t},"starts_at":t})).unwrap().next_run, Some(t));
}

#[test]
fn empty_windows_are_refused_before_any_schedule_or_proposal_is_saved() {
    let now = at("UTC", "2027-01-01T08:00");
    let f = Fixture::new(now);
    as_agent(&f, "worker", 41);
    let message = "no run falls inside these dates or run limit";
    for mut v in [
        json!({"when":{"kind":"once","at":now + MIN},"starts_at":now + 2 * MIN}),
        json!({"when":{"kind":"cron","cron":"0 9 * * *"},"ends_at":now}),
        json!({"when":{"kind":"cron","cron":"0 9 * * *"},"ends_at":now + plan::HOUR_MS}),
    ] {
        v["tz"] = json!("UTC");
        v["agent"] = json!("worker");
        let p = preview(&f.hub, serde_json::from_value(v.clone()).unwrap()).unwrap();
        assert_eq!(p["next"], json!([]));
        v["prompt"] = json!("Check");
        assert_eq!(f.create(v).unwrap_err().to_string(), message);
    }
    let r = tool(&f, 41, "propose_schedule", json!({"cron":"@daily", "prompt":"Check","reason":"Trial","ends_at":now}));
    assert!(err(r).contains(message));
    assert!(f.hub.schedules.list().is_empty());
    let trigger = f.create(json!({"agent":"worker","prompt":"Check","when":{"kind":"url","name":"release"},"max_runs":1})).unwrap();
    assert!(trigger.next_run.is_none());
}

#[test]
fn proposal_estimates_and_live_places_respect_windows() {
    let f = Fixture::new(at(LONDON, "2026-10-19T08:00"));
    as_agent(&f, "worker", 41);
    let start = at(LONDON, "2026-10-21T09:00");
    let end = at(LONDON, "2026-10-23T09:00");
    for max in [1, 7] {
        let p = tool(&f, 41, "propose_schedule", json!({
            "prompt": "Check queue", "reason": "Trial", "cron": "0 9 * * *", "tz": LONDON,
            "starts_at": "2026-10-21T09:00", "ends_at": end, "max_runs": max,
        })).unwrap();
        let id = p["schedule_id"].as_i64().unwrap();
        let estimate = p["estimate"].as_str().unwrap();
        assert!(estimate.contains("Starts") && estimate.contains("Ends") && estimate.contains(&format!("0 of {max}")));
        let j = approve(&f.hub, id, None).unwrap();
        assert_eq!(j["estimate"]["runs_per_week"], max.min(2));
        assert_eq!(j["next_run"], start);
    }
    f.set(start);
    for mut r in f.tick() {
        let s = f.hub.schedules.get(r.schedule_id).unwrap();
        run::finish(&f.hub, &s, &mut r, Outcome::Replied, None).unwrap();
    }
    let list = || tool(&f, 41, "list_schedules", json!({})).unwrap();
    let j = list();
    assert_eq!(j["limits"]["live_schedules_you_made"], 1);
    for s in j["schedules"].as_array().unwrap() {
        assert_eq!(s["starts_at"], start);
        assert_eq!(s["ends_at"], end);
        assert_eq!(s["runs_completed"], 1);
        assert_eq!(s["counts_toward_limit"], s["max_runs"] == 7);
    }
    f.set(end);
    assert_eq!(list()["limits"]["live_schedules_you_made"], 0);
    assert!(f.tick().is_empty(), "no catch-up at the exclusive end");
    assert!(f.hub.schedules.list().iter().all(|s| s.next_run.is_none()));
}

#[test]
fn a_queued_slot_cannot_cross_the_end_but_manual_runs_do_not_use_the_limit() {
    let t = at(LONDON, "2026-10-19T09:00");
    let f = Fixture::new(t - MIN);
    let s = f.create(json!({"agent":"worker", "prompt":"Check", "tz":LONDON, "when":{"kind":"cron","cron":"0 * * * *"},
        "ends_at":t + MIN, "max_runs":1})).unwrap();
    let worker = f.hub.agents().get("worker").unwrap();
    let route = crate::agents::Route { origin: Origin::Schedule, hop: 0, reply_to: None };
    let msg = f.hub.store().insert_agent_message(&crate::agents::message_record(&worker, &s.sender(), None, route, "Check")).unwrap();
    f.set(t);
    let mut r = f.tick().pop().unwrap();
    r.msg_id = Some(msg);
    f.hub.store().update_run(&r).unwrap();
    let source = crate::agents::Source::Chain(Prov { origin: Origin::Schedule, hop: 0, msg_id: Some(msg) });
    assert!(submit_gate(&f.hub, &source, true).is_none());
    // Another Enter on the same prompt: its own first one isn't "the previous run".
    assert!(matches!(submit_gate(&f.hub, &source, true), Some(Action::Skip(why)) if why.starts_with("too soon")));
    assert!(resubmit_gate(&f.hub, &source).is_none());
    f.set(t + MIN);
    assert_eq!(resubmit_gate(&f.hub, &source), Some(Action::Skip(plan::OUTSIDE_WINDOW.into())));
    let action = submit_gate(&f.hub, &source, true).unwrap();
    assert_eq!(action, Action::Skip(plan::OUTSIDE_WINDOW.into()));
    run::unsent(&f.hub, msg, action);
    let mut manual = Run::new(s.id, t + MIN, RunKind::Manual, t + MIN);
    manual.id = f.hub.store().insert_run(&manual).unwrap();
    run::finish(&f.hub, &s, &mut manual, Outcome::Replied, None).unwrap();
    assert_eq!(f.hub.schedules.get(s.id).unwrap().runs_completed, 0);
}

#[test]
fn an_ended_proposal_cannot_pause_its_replacement_target() {
    let now = at(LONDON, "2026-10-19T08:00");
    let f = Fixture::new(now);
    as_agent(&f, "worker", 41);
    let old = f.create(json!({"agent":"worker", "prompt":"Check", "when":{"kind":"cron","cron":"@daily"}})).unwrap();
    let p = tool(&f, 41, "propose_schedule", json!({
        "prompt":"Check", "reason":"Trial", "cron":"0 9 * * *", "tz":LONDON,
        "ends_at":now + 2 * plan::HOUR_MS, "replaces":old.id,
    })).unwrap();
    f.set(now + 2 * plan::HOUR_MS);
    assert!(approve(&f.hub, p["schedule_id"].as_i64().unwrap(), None).is_err());
    assert!(!f.hub.schedules.get(old.id).unwrap().paused);
}

#[test]
fn window_edits_only_hold_widening_changes() {
    let now = at(LONDON, "2026-10-19T08:00");
    let f = Fixture::new(now);
    for (key, value) in [
        ("starts_at", json!(now)), ("ends_at", json!(now + 3 * plan::DAY_MS)), ("max_runs", json!(8)),
        ("starts_at", Value::Null), ("ends_at", Value::Null), ("max_runs", Value::Null),
    ] {
        let s = f.create(json!({"agent":"worker", "prompt":"Check", "tz":LONDON, "when":{"kind":"cron","cron":"0 9 * * *"}})).unwrap();
        let change = |p| update_held(&f.hub, serde_json::from_value(p).unwrap(), HELD_WHY).unwrap();
        let j = change(json!({"id":s.id, "starts_at":now + plan::DAY_MS, "ends_at":now + 2 * plan::DAY_MS, "max_runs":7}));
        assert_eq!(j["status"], "active");
        assert_eq!(j["next_run"], now + plan::DAY_MS + plan::HOUR_MS);
        let j = change(json!({"id":s.id, (key):value}));
        assert_eq!(j["held"]["what"], json!(["changed"]));
        assert!(j["next_run"].is_null());
    }
}

#[test]
fn windows_validate_and_include_only_slots_before_the_end() {
    let start = at(LONDON, "2026-10-21T09:00");
    let f = Fixture::new(start - 2 * plan::DAY_MS);
    let make = |end, max| f.create(json!({"agent":"worker","prompt":"Check","tz":LONDON,"when":{"kind":"cron","cron":"0 9 * * *"},
        "starts_at":start,"ends_at":end,"max_runs":max}));
    for end in [start, start - 1] {
        assert!(make(end, 1).unwrap_err().to_string().contains("starts_at"));
    }
    for n in [0, 10001] {
        assert!(make(start + 1, n).unwrap_err().to_string().contains("max_runs"));
    }
    let s = make(start + plan::DAY_MS, 7).unwrap();
    assert_eq!(s.next_run, Some(start));
    f.set(start - 1);
    assert!(f.tick().is_empty());
    f.set(start);
    assert_eq!(f.tick()[0].slot, start);
    assert_eq!(f.hub.schedules.get(s.id).unwrap().next_run, None);
    assert!(renew(&f.hub, s.id, None).unwrap()["next_run"].is_null());
}

#[test]
fn automatic_deliveries_count_once_across_reload_and_edits() {
    let now = at(LONDON, "2026-10-19T08:00");
    let f = Fixture::new(now);
    let s = f.create(json!({"agent":"worker","prompt":"Check","tz":LONDON,"when":{"kind":"cron","cron":"0 * * * *"},
        "max_runs":2,"notify":"never"})).unwrap();
    let mut legacy = serde_json::to_value(&s).unwrap();
    legacy.as_object_mut().unwrap().remove("runs_completed");
    legacy.as_object_mut().unwrap().remove("max_runs");
    assert_eq!(serde_json::from_value::<Schedule>(legacy).unwrap().runs_completed, 0);
    for (i, outcome) in [Outcome::Skipped, Outcome::Refused, Outcome::Failed, Outcome::Replied, Outcome::TimedOut].into_iter().enumerate() {
        f.set(now + (i as i64 + 1) * plan::HOUR_MS);
        let mut r = f.tick().pop().unwrap();
        if outcome == Outcome::TimedOut {
            let a = f.hub.agents().get("worker").unwrap();
            let route = crate::agents::Route { origin: Origin::Schedule, hop: 0, reply_to: None };
            let msg = f.hub.store().insert_agent_message(&crate::agents::message_record(&a, &s.sender(), None, route, "Check")).unwrap();
            f.hub.store().set_agent_message_delivered(msg, now).unwrap();
            r.msg_id = Some(msg);
        }
        for _ in 0..2 {
            run::finish(&f.hub, &s, &mut r, outcome, None).unwrap();
        }
        let loaded = Schedules::load(f.hub.store(), f.clock.clone()).unwrap().get(s.id).unwrap();
        assert_eq!(loaded.runs_completed, (i as u32).saturating_sub(2));
        assert_eq!(loaded.next_run.is_none(), i == 4);
    }
    f.set(now + 6 * plan::HOUR_MS);
    assert!(f.tick().is_empty());
    let j = update(&f.hub, serde_json::from_value(json!({"id":s.id,"max_runs":null})).unwrap()).unwrap();
    assert_eq!(j["runs_completed"], 2);
    assert_eq!(j["next_run"], now + 7 * plan::HOUR_MS);
}

#[test]
fn a_proposal_never_runs_until_the_human_approves_it() {
    let t0 = at(LONDON, "2026-10-19T10:00");
    let f = Fixture::new(t0);
    as_agent(&f, "worker", 41);
    let r = tool(&f, 41, "propose_schedule", json!({
        "prompt": "Summarise the Ideas note", "cron": "0 16 * * 5", "tz": LONDON,
        "reason": "You asked for a weekly summary",
    }))
    .unwrap();
    assert_eq!(r["status"], "proposed");
    let id = r["schedule_id"].as_i64().unwrap();
    let s = f.hub.schedules.get(id).unwrap();
    assert!(s.waiting_approval() && s.next_run.is_none(), "no time to run while it waits");
    let j = schedule_json(&f.hub, &s);
    assert_eq!((j["status"].as_str(), j["made_by"]["agent"].as_str(), j["made_by"]["kind"].as_str()), (Some("proposed"), Some("worker"), Some("proposal")));
    assert_eq!(j["made_by"]["reason"], "You asked for a weekly summary");
    assert_eq!(j["estimate"]["runs_per_week"], 1);
    assert!(j["estimate"]["text"].as_str().unwrap().contains("About 1 run in the coming week"), "{}", j["estimate"]["text"]);
    // Nothing makes it due: not the clock, not Run now, not Skip next, not an edit of its timing.
    f.set(at(LONDON, "2026-10-23T16:00"));
    assert!(f.tick().is_empty());
    assert!(plan::due(&Schedule { next_run: Some(0), ..s.clone() }, f.hub.schedules.now(), &Settings::default(), &super::quiet_london(), &Facts::default(), 0, None).is_none());
    assert!(run_now(&f.hub, id).unwrap_err().to_string().contains("approve it"));
    assert!(set_skip(&f.hub, id, true, None).is_err());
    update(&f.hub, serde_json::from_value(json!({"id": id, "when": {"kind": "cron", "cron": "0 17 * * 5"}})).unwrap()).unwrap();
    assert!(f.hub.schedules.get(id).unwrap().next_run.is_none(), "the human's edit keeps it waiting");
    assert!(matches!(plan::still_ok(&s, 0, &Settings::default(), &super::quiet_london(), &Facts::default(), 0, 0, None), Some(Action::Skip(_))));
    // Approved: it runs like any schedule, from now on.
    let j = approve(&f.hub, id, None).unwrap();
    assert_eq!(j["status"], "active");
    let s = f.hub.schedules.get(id).unwrap();
    assert_eq!(s.next_run, Some(at(LONDON, "2026-10-23T17:00")));
    assert!(s.made_by.as_ref().unwrap().approved_at.is_some());
    assert!(approve(&f.hub, id, None).is_err(), "only once");
}

#[test]
fn dismiss_removes_only_what_still_waits() {
    let f = Fixture::new(at(LONDON, "2026-10-19T10:00"));
    as_agent(&f, "worker", 41);
    let propose = |prompt: &str| {
        tool(&f, 41, "propose_schedule", json!({"prompt": prompt, "cron": "0 16 * * 5", "tz": LONDON, "reason": "r"})).unwrap()
            ["schedule_id"].as_i64().unwrap()
    };
    let a = propose("First");
    assert_eq!(dismiss(&f.hub, a).unwrap()["removed"], a);
    assert!(f.hub.schedules.get(a).is_none());
    // Approved in one window, then dismissed from another that hadn't seen it yet: it stays.
    let b = propose("Second");
    approve(&f.hub, b, None).unwrap();
    assert!(err(dismiss(&f.hub, b)).contains("so it stays"));
    assert!(f.hub.schedules.get(b).is_some());
    assert!(err(dismiss(&f.hub, 99_999)).contains("no schedule"));
}

#[test]
fn approving_checks_the_proposal_again() {
    let f = Fixture::new(at(LONDON, "2026-10-19T10:00"));
    as_agent(&f, "worker", 41);
    let r = tool(&f, 41, "propose_schedule", json!({"prompt": "p", "in_minutes": 30, "reason": "follow up"})).unwrap();
    let id = r["schedule_id"].as_i64().unwrap();
    // Its time passed before the human looked: it can't be approved as it is.
    f.set(at(LONDON, "2026-10-19T11:00"));
    let e = approve(&f.hub, id, None).unwrap_err().to_string();
    assert!(e.contains("passed") && e.contains("dismiss"), "{e}");
    // A proposal for cleo (a Claude subscription agent that opted in), then the human takes the
    // opt-in back: approving is refused.
    let r = tool(&f, 41, "propose_schedule", json!({"agent": "cleo", "prompt": "p", "cron": "0 9 * * 1-5", "reason": "r"})).unwrap();
    let id = r["schedule_id"].as_i64().unwrap();
    let j = schedule_json(&f.hub, &f.hub.schedules.get(id).unwrap());
    assert_eq!(j["expires_at"], Value::Null, "the 7 days start at approval");
    assert!(j["estimate"]["text"].as_str().unwrap().contains("Claude subscription"), "{}", j["estimate"]["text"]);
    let edit: crate::agents::AgentUpdate = serde_json::from_value(json!({"name": "cleo", "accepts": ["human"]})).unwrap();
    crate::agents::update(&f.hub, edit, false).unwrap();
    assert!(approve(&f.hub, id, None).unwrap_err().to_string().contains("doesn't take scheduled work"));
}

#[test]
fn proposals_are_refused_from_unattended_work_and_for_agents_that_dont_take_it() {
    let f = Fixture::new(at(LONDON, "2026-10-19T10:00"));
    no_quiet_hours(&f);
    as_agent(&f, "worker", 41);
    // Handling a scheduled run (or anything a schedule or trigger started, scheduled work a lead
    // agent passed on included: a builder reporting back to its lead): no new schedules.
    for origin in [Origin::Schedule, Origin::Webhook, Origin::Lead] {
        f.hub.agents().set_prov(41, Some(Prov { origin, hop: 0, msg_id: Some(1) })).unwrap();
        let e = err(tool(&f, 41, "propose_schedule", json!({"prompt": "p", "cron": "0 9 * * *", "reason": "r"})));
        assert!(e.contains("nothing started by a schedule or trigger may make schedules"), "{e}");
        let e = err(tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 20})));
        assert!(e.contains("nothing started by a schedule or trigger"), "{e}");
    }
    // An ask from another agent the human started is the human's work.
    f.hub.agents().set_prov(41, Some(Prov { origin: Origin::Human, hop: 1, msg_id: Some(2) })).unwrap();
    assert!(tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 20})).is_ok());
    // ada (Claude subscription) never opted in: no reminder for it, no proposal for it.
    as_agent(&f, "ada", 42);
    let e = err(tool(&f, 42, "set_reminder", json!({"prompt": "p", "in_minutes": 20})));
    assert!(e.contains("doesn't take scheduled work") && e.contains("Only the human"), "{e}");
    let e = err(tool(&f, 41, "propose_schedule", json!({"agent": "ada", "prompt": "p", "cron": "0 9 * * *", "reason": "r"})));
    assert!(e.contains("doesn't take scheduled work"), "{e}");
    // A session that isn't a named agent has no schedules.
    assert!(err(tool(&f, 99, "list_schedules", json!({}))).contains("only named agents"));
    // A reason is required, and triggers and steps aren't the agent's to set.
    assert!(err(tool(&f, 41, "propose_schedule", json!({"prompt": "p", "cron": "0 9 * * *", "reason": " "}))).contains("say why"));
    assert!(tool(&f, 41, "propose_schedule", json!({"prompt": "p", "when": {"kind": "url", "name": "x"}, "reason": "r"})).is_err());
    assert!(tool(&f, 41, "propose_schedule", json!({"prompt": "p", "cron": "0 9 * * *", "reason": "r", "then": {}})).is_err());
    // The cron floor applies as for the human's schedules.
    assert!(err(tool(&f, 41, "propose_schedule", json!({"prompt": "p", "cron": "*/5 * * * *", "reason": "r"}))).contains("15 minutes"));
}

#[test]
fn proposal_limits_count_waiting_live_and_daily() {
    let f = Fixture::new(at(LONDON, "2026-10-19T10:00"));
    as_agent(&f, "worker", 41);
    let p = |n: u32| json!({"prompt": format!("p{n}"), "cron": format!("{n} 9 * * *"), "reason": "r"});
    let ids: Vec<i64> = (0..3).map(|n| tool(&f, 41, "propose_schedule", p(n)).unwrap()["schedule_id"].as_i64().unwrap()).collect();
    assert!(err(tool(&f, 41, "propose_schedule", p(3))).contains("already waiting"));
    // Approved ones still count toward the 5 live schedules it made.
    for id in &ids {
        approve(&f.hub, *id, None).unwrap();
    }
    tool(&f, 41, "propose_schedule", p(4)).unwrap();
    tool(&f, 41, "propose_schedule", p(5)).unwrap();
    let refusal = err(tool(&f, 41, "propose_schedule", p(6)));
    assert!(refusal.contains("5 schedules you made") && refusal.contains("Use delete_schedule on a proposal waiting for approval"), "{refusal}");
    // Deleting gives the room back, but not the day's allowance.
    for n in 0..5 {
        let list = f.hub.schedules.list();
        let id = list.iter().find(|s| s.waiting_approval()).or_else(|| list.iter().find(|s| s.made_by.is_some())).unwrap().id;
        tool(&f, 41, "delete_schedule", json!({"schedule_id": id})).unwrap();
        let new = tool(&f, 41, "propose_schedule", p(10 + n)).unwrap()["schedule_id"].as_i64().unwrap();
        approve(&f.hub, new, None).unwrap();
    }
    let id = f.hub.schedules.list().into_iter().find(|s| s.made_by.is_some()).unwrap().id;
    tool(&f, 41, "delete_schedule", json!({"schedule_id": id})).unwrap();
    assert!(err(tool(&f, 41, "propose_schedule", p(20))).contains("10 proposals in the last 24 hours"));
}

#[test]
fn schedule_caps_list_exactly_what_counts_and_deleting_a_reminder_frees_a_place() {
    let t0 = at(LONDON, "2026-10-19T10:00");
    let f = Fixture::new(t0);
    as_agent(&f, "worker", 41);
    let remind = |name, minutes| tool(&f, 41, "set_reminder", json!({
        "name": name, "prompt": "Check progress", "in_minutes": minutes, "tz": LONDON
    }));
    let propose = |name| tool(&f, 41, "propose_schedule", json!({
        "name": name, "prompt": "Check progress", "cron": "0 9 * * 1", "reason": "Weekly report", "tz": LONDON
    }));
    let list = || tool(&f, 41, "list_schedules", json!({})).unwrap();
    let remove = |id| tool(&f, 41, "delete_schedule", json!({"schedule_id":id})).unwrap();
    remind("First check", 5).unwrap();
    f.set(t0 + 5 * MIN);
    let mut run = f.tick().pop().unwrap();
    assert_eq!(list()["limits"]["live_schedules_you_made"], 1);
    run::finish(&f.hub, &f.hub.schedules.get(1).unwrap(), &mut run, Outcome::Replied, None).unwrap();
    for (name, minutes) in [("Build", 15), ("Review", 35), ("Publish", 55)] {
        remind(name, minutes).unwrap();
    }
    let advice = "Use delete_schedule on one of your reminders to free a place; ask the human before deleting a schedule they approved.";
    assert_eq!(err(remind("Another", 75)), format!(r#"you already have 3 reminders waiting (at most 3): #2 "Build" (reminder, runs Mon 19 Oct 2026 10:20 BST), #3 "Review" (reminder, runs Mon 19 Oct 2026 10:40 BST), #4 "Publish" (reminder, runs Mon 19 Oct 2026 11:00 BST). {advice}"#));
    remove(3);
    remind("Follow up", 75).unwrap();
    remove(2);
    for name in ["Weekly", "Monthly", "Proposed"] { propose(name).unwrap(); }
    approve(&f.hub, 6, None).unwrap();
    approve(&f.hub, 7, None).unwrap();
    set_paused(&f.hub, 7, true, None).unwrap();
    let expected = format!(r#"you already have 5 schedules you made: #4 "Publish" (reminder, runs Mon 19 Oct 2026 11:00 BST), #5 "Follow up" (reminder, runs Mon 19 Oct 2026 11:20 BST), #6 "Weekly" (repeating, approved by the human), #7 "Monthly" (paused), #8 "Proposed" (waiting for approval). {advice}"#);
    assert_eq!(err(remind("Another", 95)), expected);
    assert_eq!(err(propose("Another")), expected);
    let listed = list();
    assert_eq!(listed["limits"]["live_schedules_you_made"], 5);
    let counted: Vec<_> = listed["schedules"].as_array().unwrap().iter()
        .map(|s| (s["schedule_id"].as_i64().unwrap(), s["counts_toward_limit"].as_bool().unwrap())).collect();
    assert_eq!(counted, [(1,false), (4,true), (5,true), (6,true), (7,true), (8,true)]);
    remove(5);
    remind("Another", 95).unwrap();
}

#[test]
fn stale_proposals_and_done_reminders_are_tidied() {
    let t0 = at(LONDON, "2026-10-19T10:00");
    let f = Fixture::new(t0);
    as_agent(&f, "worker", 41);
    let p = tool(&f, 41, "propose_schedule", json!({"prompt": "p", "cron": "0 9 * * *", "reason": "r"})).unwrap()["schedule_id"].as_i64().unwrap();
    let r = tool(&f, 41, "set_reminder", json!({"prompt": "check CI", "in_minutes": 20})).unwrap()["schedule_id"].as_i64().unwrap();
    f.set(t0 + 20 * MIN);
    let started = f.tick();
    assert_eq!(started.len(), 1, "the reminder runs");
    // It ran (the fixture delivers nothing: end it by hand) and is done.
    let mut run = started[0].clone();
    run::finish(&f.hub, &f.hub.schedules.get(r).unwrap(), &mut run, Outcome::Replied, None).unwrap();
    f.set(t0 + 20 * MIN + agent::DONE_REMINDER_KEEP_MS);
    f.tick();
    assert!(f.hub.schedules.get(r).is_none(), "a reminder goes a day after it ran");
    assert!(f.hub.schedules.get(p).is_some());
    f.set(t0 + agent::PROPOSAL_KEEP_MS);
    f.tick();
    assert!(f.hub.schedules.get(p).is_none(), "a proposal nobody approved goes after 7 days");
}

// ----- reminders -----

#[test]
fn a_reminder_runs_without_approval_within_its_limits() {
    let t0 = at(LONDON, "2026-10-19T10:00");
    let f = Fixture::new(t0);
    as_agent(&f, "worker", 41);
    let r = tool(&f, 41, "set_reminder", json!({"prompt": "Check CI again", "in_minutes": 20})).unwrap();
    assert_eq!(r["status"], "active");
    let s = f.hub.schedules.get(r["schedule_id"].as_i64().unwrap()).unwrap();
    assert_eq!((s.when.clone(), s.next_run, s.agent_id), (When::Once { at: t0 + 20 * MIN }, Some(t0 + 20 * MIN), f.hub.agents().get("worker").unwrap().id));
    assert_eq!(s.made_by.as_ref().unwrap().kind, MadeKind::Reminder);
    assert!(!s.waiting_approval());
    assert_eq!(s.name, "Reminder: Check CI again");
    assert_eq!(s.conversation, Conversation::Continue);
    // Too soon, too late, recurring, for another agent: refused.
    assert!(err(tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 2}))).contains("5 minutes to 24 hours"));
    assert!(err(tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 24 * 60 + 1}))).contains("propose_schedule"));
    assert!(tool(&f, 41, "set_reminder", json!({"prompt": "p", "cron": "0 9 * * *"})).is_err());
    assert!(tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 60, "agent": "orla"})).is_err());
    // 15 minutes apart, at most 3 waiting.
    assert!(err(tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 30}))).contains("15 minutes apart"));
    tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 40})).unwrap();
    tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 60})).unwrap();
    assert!(err(tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 90}))).contains("3 reminders waiting"));
    // When it runs, it is an ordinary scheduled run, and while the agent handles it, it can't set
    // the next one (its session's provenance is the schedule's).
    f.set(t0 + 20 * MIN);
    let started = f.tick();
    assert_eq!((started.len(), started[0].kind), (1, RunKind::Scheduled));
    assert_eq!(s.origin(), Origin::Schedule);
}

#[test]
fn reminders_per_day_count_deleted_ones() {
    let t0 = at(LONDON, "2026-10-19T10:00");
    let f = Fixture::new(t0);
    as_agent(&f, "worker", 41);
    for _ in 0..agent::REMINDERS_PER_DAY {
        let id = tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 30})).unwrap()["schedule_id"].as_i64().unwrap();
        tool(&f, 41, "delete_schedule", json!({"schedule_id": id})).unwrap();
    }
    assert!(err(tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 30}))).contains("10 reminders in the last 24 hours"));
    f.set(t0 + plan::DAY_MS);
    assert!(tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 30})).is_ok());
}

#[test]
fn a_claude_reminder_keeps_quiet_hours() {
    let f = Fixture::new(at(LONDON, "2026-10-19T10:00"));
    as_agent(&f, "cleo", 43);
    // Quiet hours nearly all day: a reminder that would only be skipped is refused.
    set_settings(&f.hub, serde_json::from_value(json!({"quiet_start": "00:00", "quiet_end": "23:59"})).unwrap(), true).unwrap();
    let e = err(tool(&f, 43, "set_reminder", json!({"prompt": "p", "in_minutes": 20})));
    assert!(e.contains("quiet hours"), "{e}");
    no_quiet_hours(&f);
    let r = tool(&f, 43, "set_reminder", json!({"prompt": "p", "in_minutes": 20})).unwrap();
    let s = f.hub.schedules.get(r["schedule_id"].as_i64().unwrap()).unwrap();
    assert!(s.quiet_hours, "on for a Claude subscription agent, and not the agent's to turn off");
}

// ----- pausing and deleting -----

#[test]
fn an_agent_pauses_its_own_or_its_schedules_and_deletes_only_what_it_made() {
    let f = Fixture::new(at(LONDON, "2026-10-19T10:00"));
    as_agent(&f, "worker", 41);
    as_agent(&f, "orla", 44);
    let human_on_worker = f.create(json!({"agent": "worker", "prompt": "nightly", "when": {"kind": "cron", "cron": "0 2 * * *"}})).unwrap();
    let human_on_orla = f.create(json!({"agent": "orla", "prompt": "x", "when": {"kind": "cron", "cron": "0 3 * * *"}})).unwrap();
    let list = tool(&f, 41, "list_schedules", json!({})).unwrap();
    let ids: Vec<i64> = list["schedules"].as_array().unwrap().iter().map(|s| s["schedule_id"].as_i64().unwrap()).collect();
    assert_eq!(ids, vec![human_on_worker.id], "its own, not orla's");
    assert_eq!(list["takes_scheduled_work"], true);
    // Pause: one that runs on it, yes; another agent's, not from scheduled work (`who_may_pause_any_schedule`);
    // resuming isn't a tool.
    assert_eq!(tool(&f, 41, "pause_schedule", json!({"schedule_id": human_on_worker.id})).unwrap()["status"], "paused");
    f.hub.agents().set_prov(41, Some(Prov { origin: Origin::Schedule, hop: 0, msg_id: Some(1) })).unwrap();
    assert!(err(tool(&f, 41, "pause_schedule", json!({"schedule_id": human_on_orla.id}))).contains("only the human"));
    f.hub.agents().set_prov(41, None).unwrap();
    // Delete: the human's, no; its proposal for orla, yes.
    assert!(err(tool(&f, 41, "delete_schedule", json!({"schedule_id": human_on_worker.id}))).contains("didn't make"));
    let p = tool(&f, 41, "propose_schedule", json!({"agent": "orla", "prompt": "p", "cron": "0 9 * * *", "reason": "r"})).unwrap()["schedule_id"].as_i64().unwrap();
    assert!(err(tool(&f, 44, "delete_schedule", json!({"schedule_id": p}))).contains("didn't make"), "orla didn't make it");
    assert_eq!(tool(&f, 44, "list_schedules", json!({})).unwrap()["schedules"].as_array().unwrap().len(), 2, "orla sees the proposal for it");
    tool(&f, 41, "delete_schedule", json!({"schedule_id": p})).unwrap();
    assert!(f.hub.schedules.get(p).is_none());
}

/// The notices sent since the last call.
fn notices(rx: &mut tokio::sync::broadcast::Receiver<crate::hub::ServerEvent>) -> Vec<(String, Option<i64>)> {
    let mut out = vec![];
    while let Ok(ev) = rx.try_recv() {
        if let crate::hub::ServerEvent::Notice { text, schedule, .. } = ev {
            out.push((text, schedule));
        }
    }
    out
}

fn paused(f: &Fixture, id: i64) -> bool {
    f.hub.schedules.get(id).unwrap().paused
}

fn unpause(f: &Fixture, id: i64) {
    set_paused(&f.hub, id, false, None).unwrap();
}

/// A lead's scheduled turn and sessions working for the human or a lead can pause any
/// schedule. Triggers and add-ons never gain that right. Resuming stays the human's.
#[test]
fn who_may_pause_any_schedule() {
    let f = Fixture::new(at(LONDON, "2026-10-19T10:00"));
    as_agent(&f, "worker", 41);
    as_agent(&f, "cleo", 45);
    let mut edit: crate::agents::AgentUpdate = serde_json::from_value(json!({"name": "cleo", "lead": true})).unwrap();
    edit.by_owner = true;
    crate::agents::update(&f.hub, edit, false).unwrap();
    let orla = f.create(json!({"agent": "orla", "name": "Nightly scout", "prompt": "x", "when": {"kind": "cron", "cron": "0 3 * * *"}})).unwrap();
    let mut rx = f.hub.subscribe();
    let prov = |sid: SessionId, origin: Option<Origin>| {
        f.hub.agents().set_prov(sid, origin.map(|origin| Prov { origin, hop: 1, msg_id: Some(1) })).unwrap();
    };
    let pause = |sid: SessionId| tool(&f, sid, "pause_schedule", json!({"schedule_id": orla.id}));
    for origin in [None, Some(Origin::Human), Some(Origin::Schedule), Some(Origin::Lead)] {
        prov(45, origin);
        assert_eq!(pause(45).unwrap()["status"], "paused", "{origin:?}");
        assert_eq!(notices(&mut rx), vec![(format!("cleo paused schedule {} (Nightly scout)", orla.id), Some(orla.id))]);
        unpause(&f, orla.id);
    }
    // A non-lead agent: in the human's turn (typed, or asked by an agent the human started), yes.
    for origin in [None, Some(Origin::Human), Some(Origin::Lead)] {
        prov(41, origin);
        assert_eq!(pause(41).unwrap()["status"], "paused", "{origin:?}");
        assert_eq!(notices(&mut rx).len(), 1);
        unpause(&f, orla.id);
    }
    // In scheduled or triggered work, no: as before.
    for origin in [Origin::Schedule, Origin::Webhook] {
        prov(41, Some(origin));
        let e = err(pause(41));
        assert!(e.contains("only the human") && e.contains("neither runs on you"), "{e}");
        assert!(!paused(&f, orla.id));
    }
    let _ = notices(&mut rx); // the unpauses' own events aren't notices; drain anything else
    // The same Codex worker after promotion can pause another agent's schedule, but
    // neither its own scheduled work nor work passed on by a lead can create schedules.
    let mut edit: crate::agents::AgentUpdate = serde_json::from_value(json!({"name": "worker", "lead": true})).unwrap();
    edit.by_owner = true;
    crate::agents::update(&f.hub, edit, false).unwrap();
    for origin in [Origin::Schedule, Origin::Lead] {
        prov(41, Some(origin));
        assert_eq!(pause(41).unwrap()["status"], "paused");
        assert_eq!(notices(&mut rx), vec![(format!("worker paused schedule {} (Nightly scout)", orla.id), Some(orla.id))]);
        unpause(&f, orla.id);
        for (name, args) in [
            ("set_reminder", json!({"prompt": "p", "in_minutes": 20})),
            ("propose_schedule", json!({"prompt": "p", "cron": "0 9 * * *", "reason": "r"})),
        ] {
            let e = err(tool(&f, 41, name, args));
            assert!(e.contains("nothing started by a schedule or trigger may make schedules"), "{e}");
        }
    }
    // Neither lead can pause another agent's schedule from a webhook or add-on.
    for sid in [41, 45] {
        for origin in [Origin::Webhook, Origin::parse("addon:counter").unwrap()] {
            prov(sid, Some(origin));
            assert!(err(pause(sid)).contains("neither runs on you"));
            assert!(!paused(&f, orla.id));
        }
    }
    assert!(notices(&mut rx).is_empty());
    // A session that isn't a named agent: when the human typed its turn, yes; scheduled work, no.
    assert_eq!(pause(99).unwrap()["status"], "paused");
    assert_eq!(notices(&mut rx), vec![(format!("session:99 paused schedule {} (Nightly scout)", orla.id), Some(orla.id))]);
    // Already paused: nothing changes, nothing is said.
    assert_eq!(pause(99).unwrap()["status"], "paused");
    assert!(notices(&mut rx).is_empty());
    unpause(&f, orla.id);
    prov(99, Some(Origin::Schedule));
    assert!(err(pause(99)).contains("only the human"));
    // Listing, proposing and the rest stay a named agent's.
    assert!(err(tool(&f, 98, "list_schedules", json!({}))).contains("only named agents"));
    // Resuming is no tool, for a lead too.
    prov(45, None);
    assert!(err(tool(&f, 45, "resume_schedule", json!({"schedule_id": orla.id}))).contains("unknown schedule tool"));
    assert!(tool(&f, 45, "pause_schedule", json!({"schedule_id": orla.id, "on": false})).is_err(), "no way to unpause");
    assert!(err(tool(&f, 45, "pause_schedule", json!({"schedule_id": 99_999}))).contains("no schedule"));
}

/// Owner, 27 Nov 2026: a proposal may name a schedule it replaces; the human's click on Approve
/// pauses that one too, in the same step, so the two never both run.
#[test]
fn approving_a_proposal_that_replaces_a_schedule_pauses_the_old_one() {
    let f = Fixture::new(at(LONDON, "2026-10-19T10:00"));
    as_agent(&f, "worker", 41);
    let old = f.create(json!({"agent": "orla", "name": "Old scout", "prompt": "x", "when": {"kind": "cron", "cron": "0 3 * * *"}})).unwrap();
    let propose = |replaces: Value| tool(&f, 41, "propose_schedule", json!({
        "prompt": "scout v2", "cron": "0 4 * * *", "reason": "replaces the old scout", "replaces": replaces,
    }));
    // A schedule that isn't there is refused at once.
    assert!(err(propose(json!(99_999))).contains("no schedule 99999"));
    let id = propose(json!(old.id)).unwrap()["schedule_id"].as_i64().unwrap();
    let j = schedule_json(&f.hub, &f.hub.schedules.get(id).unwrap());
    assert_eq!(j["made_by"]["replaces"], json!({"id": old.id, "name": "Old scout", "gone": false, "paused": false}));
    // Nothing is paused before the click: not by proposing, not by a dismissed proposal.
    assert!(!paused(&f, old.id));
    let other = propose(json!(old.id)).unwrap()["schedule_id"].as_i64().unwrap();
    dismiss(&f.hub, other).unwrap();
    assert!(!paused(&f, old.id));
    // Approve: the new one runs and the old one is paused, both saved (read back from the database).
    let mut rx = f.hub.subscribe();
    let r = approve(&f.hub, id, None).unwrap();
    assert_eq!(r["status"], "active");
    assert_eq!(r["replaced"], json!({"id": old.id, "name": "Old scout", "paused": true}));
    assert!(paused(&f, old.id));
    let saved = f.hub.store().load_schedules().unwrap();
    assert!(saved.iter().find(|s| s.id == old.id).unwrap().paused, "saved paused");
    assert!(!saved.iter().find(|s| s.id == id).unwrap().waiting_approval(), "saved approved");
    let said: Vec<String> = notices(&mut rx).into_iter().map(|(t, _)| t).collect();
    assert!(said.iter().any(|t| t.contains(&format!("paused schedule {} (Old scout)", old.id))), "{said:?}");
    // The replaced schedule was removed before the click: the approval still goes ahead.
    unpause(&f, old.id);
    let gone = f.create(json!({"agent": "orla", "name": "Gone scout", "prompt": "x", "when": {"kind": "cron", "cron": "0 5 * * *"}})).unwrap();
    let id = propose(json!(gone.id)).unwrap()["schedule_id"].as_i64().unwrap();
    remove(&f.hub, gone.id).unwrap();
    let j = schedule_json(&f.hub, &f.hub.schedules.get(id).unwrap());
    assert_eq!(j["made_by"]["replaces"], json!({"id": gone.id, "name": "Gone scout", "gone": true, "paused": false}));
    let r = approve(&f.hub, id, None).unwrap();
    assert_eq!(r["status"], "active");
    assert_eq!(r["replaced"], json!({"id": gone.id, "name": "Gone scout", "paused": false, "gone": true}));
    assert!(!paused(&f, old.id), "no other schedule touched");
}

// ----- the estimate -----

#[test]
fn the_estimate_counts_runs_after_quiet_hours_and_caps() {
    let f = Fixture::new(at(LONDON, "2026-10-19T10:00"));
    as_agent(&f, "worker", 41);
    no_quiet_hours(&f);
    let r = tool(&f, 41, "propose_schedule", json!({"prompt": "p", "cron": "*/15 * * * *", "reason": "r"})).unwrap();
    let s = f.hub.schedules.get(r["schedule_id"].as_i64().unwrap()).unwrap();
    let worker = f.hub.agents().get("worker").unwrap();
    let e = agent::estimate(&f.hub, &worker, &s, f.hub.schedules.now());
    // 96 a day by its timing, but the agent takes at most 24 unattended messages a day.
    assert_eq!(e["max_per_day"], 24);
    assert!(e["runs_per_week"].as_u64().unwrap() <= 7 * 24 + 24, "{e}");
    assert_eq!(e["billing"], "codex");
    let orla = f.hub.agents().get("orla").unwrap();
    let e = agent::estimate(&f.hub, &orla, &s, f.hub.schedules.now());
    assert_eq!(e["billing"], "openrouter");
    assert!(e["text"].as_str().unwrap().contains("$5.00 a day"), "{e}");
}

// ----- the file-change trigger -----

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("muster-files-{tag}-{}-{}", std::process::id(), crate::paths::random_token()));
    std::fs::create_dir_all(&d).unwrap();
    std::fs::canonicalize(&d).unwrap()
}

fn allow(f: &Fixture, dirs: &[&std::path::Path]) {
    let v: Vec<String> = dirs.iter().map(|d| d.to_string_lossy().into_owned()).collect();
    set_settings(&f.hub, serde_json::from_value(json!({"watch_folders": v})).unwrap(), true).unwrap();
}

#[test]
fn file_triggers_are_off_until_the_human_chooses_a_folder() {
    let f = Fixture::new(at(LONDON, "2026-10-19T10:00"));
    let root = temp_dir("off");
    let inbox = root.join("inbox");
    std::fs::create_dir(&inbox).unwrap();
    let other = temp_dir("other");
    let w = json!({"agent": "worker", "prompt": "File it", "when": {"kind": "files", "folder": inbox, "pattern": "*.pdf"}});
    let e = f.create(w.clone()).unwrap_err().to_string();
    assert!(e.contains("Watched folders"), "{e}");
    allow(&f, &[&other]);
    let e = f.create(w.clone()).unwrap_err().to_string();
    assert!(e.contains("isn't inside a folder you allow"), "{e}");
    allow(&f, &[&root]);
    let s = f.create(w).unwrap();
    assert!(matches!(&s.when, When::Files { pattern: Some(p), recursive: false, quiet_min: 2, .. } if p == "*.pdf"));
    assert_eq!(s.origin(), Origin::Webhook);
    assert_eq!(s.daily_cap, Some(triggers::DAILY_CAP_DEFAULT));
    assert!(schedule_json(&f.hub, &s)["reading"].as_str().unwrap().contains("files named *.pdf appear or change in"));
    // Taking the folder away stops it.
    allow(&f, &[&other]);
    assert!(matches!(triggers::event_flag(&f.hub, &s), Some(Action::Skip(w)) if w.contains("no longer")));
    // The settings check their folders.
    assert!(set_settings(&f.hub, serde_json::from_value(json!({"watch_folders": ["/"]})).unwrap(), true).is_err());
    assert!(set_settings(&f.hub, serde_json::from_value(json!({"watch_folders": ["relative/x"]})).unwrap(), true).is_err());
    assert!(set_settings(&f.hub, serde_json::from_value(json!({"watch_folders": [root.join("missing")]})).unwrap(), true).is_err());
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&other);
}

fn rels(v: &[triggers::FileSeen]) -> Vec<String> {
    v.iter().map(|f| f.rel.clone()).collect()
}

/// One look and what it found new, as `check_files` does (boundary: a little before it began).
fn look_news(d: &std::path::Path, pattern: Option<&str>, recursive: bool, w: &WatchState) -> (Vec<String>, WatchState) {
    let boundary = now_ns().saturating_sub(triggers::FILES_SCAN_MARGIN_NS);
    let look = triggers::look_at_folder(d, pattern, recursive, w.dirs.as_deref()).unwrap();
    let (fresh, next) = triggers::files_news(w, &look, boundary);
    (rels(&fresh), next.unwrap_or_else(|| w.clone()))
}

fn now_ns() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64
}

#[test]
fn a_folder_look_finds_new_and_changed_files_only() {
    let d = temp_dir("look");
    std::fs::write(d.join("old.pdf"), "a").unwrap();
    std::fs::write(d.join(".hidden.pdf"), "a").unwrap();
    std::fs::write(d.join("note.txt"), "a").unwrap();
    let (first, w) = look_news(&d, Some("*.pdf"), false, &WatchState::default());
    assert!(first.is_empty() && w.stamp.is_some(), "the first look only records");
    std::fs::write(d.join("new.pdf"), "b").unwrap();
    std::fs::write(d.join("other.txt"), "b").unwrap();
    std::fs::write(d.join("dl.pdf.part"), "b").unwrap();
    std::fs::create_dir(d.join("sub")).unwrap();
    std::fs::write(d.join("sub/deep.pdf"), "b").unwrap();
    let (next, w2) = look_news(&d, Some("*.pdf"), false, &w);
    assert_eq!(next, vec!["new.pdf".to_string()]);
    // Seen once, not again (the overlap between looks reports nothing twice).
    assert!(look_news(&d, Some("*.pdf"), false, &w2).0.is_empty());
    let look = triggers::look_at_folder(&d, Some("*.pdf"), true, None).unwrap();
    assert_eq!(rels(&look.files), vec!["new.pdf", "old.pdf", "sub/deep.pdf"]);
    // A file moved in keeps its old contents' times but gets a new change time.
    let elsewhere = temp_dir("elsewhere");
    std::fs::write(elsewhere.join("moved.pdf"), "c").unwrap();
    std::fs::rename(elsewhere.join("moved.pdf"), d.join("moved.pdf")).unwrap();
    assert_eq!(look_news(&d, Some("*.pdf"), false, &w2).0, vec!["moved.pdf".to_string()]);
    // Too big a tree is refused, not read.
    let big = temp_dir("big");
    for i in 0..=triggers::FILES_SCAN_MAX {
        std::fs::write(big.join(format!("f{i}")), "").unwrap();
    }
    assert!(triggers::look_at_folder(&big, None, false, None).unwrap_err().to_string().contains("more than"));
    assert!(triggers::glob_match("*.pdf", "a.pdf") && !triggers::glob_match("*.pdf", "a.pdfx") && triggers::glob_match("r?port*", "report-1"));
    for p in [d, elsewhere, big] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn a_file_changed_during_a_look_is_not_skipped() {
    // A look lists b (old) then a (just changed); b changes while it runs. The old cursor (the
    // newest change seen, a's) would skip b's change; the boundary (before the look began) and
    // the per-file record don't.
    let f = |rel: &str, stamp: u64| triggers::FileSeen { rel: rel.into(), stamp, moved_in: None };
    let prev = WatchState { stamp: Some(100), ..Default::default() };
    let look1 = triggers::FolderLook { files: vec![f("a", 300), f("b", 50)], dirs: None };
    let (fresh, w) = triggers::files_news(&prev, &look1, 250);
    assert_eq!(rels(&fresh), vec!["a"]);
    let w = w.unwrap();
    assert_eq!((w.stamp, w.recent.clone()), (Some(250), vec![("a".to_string(), 300)]));
    // Next look: b changed at 280 (after the boundary, before a's time): reported; a isn't again.
    let look2 = triggers::FolderLook { files: vec![f("a", 300), f("b", 280)], dirs: None };
    let (fresh, w) = triggers::files_news(&w, &look2, 400);
    assert_eq!(rels(&fresh), vec!["b"]);
    // Nothing new: nothing to save.
    let w = w.unwrap();
    assert!(triggers::files_news(&w, &look2, 500).1.is_none());
    // a changed again (a new time): reported.
    let look3 = triggers::FolderLook { files: vec![f("a", 450), f("b", 280)], dirs: None };
    assert_eq!(rels(&triggers::files_news(&w, &look3, 600).0), vec!["a"]);
}

#[test]
fn a_folder_moved_in_counts_its_files_as_new() {
    let d = temp_dir("movedir");
    std::fs::create_dir(d.join("kept")).unwrap();
    std::fs::write(d.join("kept/x.pdf"), "x").unwrap();
    let (_, w) = look_news(&d, None, true, &WatchState::default());
    assert_eq!(w.dirs.as_ref().map(Vec::len), Some(1));
    // A folder full of old files, moved in: only the folder's change time is new.
    let elsewhere = temp_dir("movedir-src");
    std::fs::create_dir_all(elsewhere.join("batch/inner")).unwrap();
    std::fs::write(elsewhere.join("batch/a.pdf"), "a").unwrap();
    std::fs::write(elsewhere.join("batch/inner/b.pdf"), "b").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    let (_, w) = look_news(&d, None, true, &w); // the boundary moves past the files' own times
    let w = WatchState { stamp: Some(now_ns()), ..w };
    std::fs::rename(elsewhere.join("batch"), d.join("batch")).unwrap();
    let (fresh, w2) = look_news(&d, None, true, &w);
    assert_eq!(fresh, vec!["batch/a.pdf".to_string(), "batch/inner/b.pdf".to_string()], "everything in it is new");
    assert_eq!(w2.dirs.as_ref().map(Vec::len), Some(3));
    assert!(look_news(&d, None, true, &w2).0.is_empty(), "once");
    // Renamed within the watched folder: not new content.
    std::fs::rename(d.join("batch"), d.join("batch2")).unwrap();
    let w3 = WatchState { stamp: Some(now_ns()), recent: vec![], ..w2 };
    assert!(look_news(&d, None, true, &w3).0.is_empty(), "the same folders, moved: nothing new");
    for p in [d, elsewhere] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn a_look_never_follows_a_folder_swapped_for_a_link() {
    let d = temp_dir("swap");
    let secret = temp_dir("swap-secret");
    std::fs::write(secret.join("secret.pdf"), "s").unwrap();
    std::fs::create_dir(d.join("sub")).unwrap();
    std::fs::write(d.join("sub/mine.pdf"), "m").unwrap();
    // A subfolder that is a link from the start: never read.
    std::os::unix::fs::symlink(&secret, d.join("link")).unwrap();
    let look = triggers::look_at_folder(&d, None, true, None).unwrap();
    assert_eq!(rels(&look.files), vec!["sub/mine.pdf"]);
    // Swapped for a link again and again while looks run: no look ever lists the other folder.
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let swapper = {
        let (d, secret, stop) = (d.clone(), secret.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = std::fs::rename(d.join("sub"), d.join(".sub-real"));
                let _ = std::os::unix::fs::symlink(&secret, d.join("sub"));
                std::thread::yield_now();
                let _ = std::fs::remove_file(d.join("sub"));
                let _ = std::fs::rename(d.join(".sub-real"), d.join("sub"));
            }
        })
    };
    for _ in 0..400 {
        if let Ok(look) = triggers::look_at_folder(&d, None, true, None) {
            assert!(look.files.iter().all(|f| !f.rel.contains("secret")), "{:?}", rels(&look.files));
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    swapper.join().unwrap();
    // The watched folder itself swapped for a link: refused, wherever the link leads.
    let watched = temp_dir("swap-root");
    std::fs::write(watched.join("w.pdf"), "w").unwrap();
    std::fs::rename(&watched, watched.with_extension("real")).unwrap();
    std::os::unix::fs::symlink(&secret, &watched).unwrap();
    let e = triggers::look_at_folder(&watched, None, false, None).unwrap_err().to_string();
    assert!(e.contains("replaced by a link"), "{e}");
    // An earlier part of its path swapped: the open handle's real place shows it.
    let parent = temp_dir("swap-parent");
    std::fs::create_dir(parent.join("in")).unwrap();
    let inner = parent.join("in");
    std::fs::rename(&parent, parent.with_extension("real")).unwrap();
    std::fs::create_dir_all(secret.join("in")).unwrap();
    std::os::unix::fs::symlink(&secret, &parent).unwrap();
    assert!(triggers::look_at_folder(&inner, None, false, None).is_err(), "a path through a link is refused");
    for p in [d, secret, watched.with_extension("real"), parent.with_extension("real")] {
        let _ = std::fs::remove_dir_all(p);
    }
    let _ = std::fs::remove_file(&watched);
    let _ = std::fs::remove_file(&parent);
}

#[test]
fn a_held_event_stops_when_its_folder_is_swapped_for_a_link() {
    let t0 = at(LONDON, "2026-10-19T10:00");
    let f = Fixture::new(t0);
    let root = temp_dir("held");
    let d = root.join("inbox");
    std::fs::create_dir(&d).unwrap();
    let elsewhere_allowed = root.join("other");
    std::fs::create_dir(&elsewhere_allowed).unwrap();
    allow(&f, &[&root]);
    let s = f.create(json!({"agent": "worker", "prompt": "File it", "when": {"kind": "files", "folder": d, "quiet_min": 3}})).unwrap();
    triggers::check_files(&f.hub);
    std::fs::write(d.join("a.pdf"), "1").unwrap();
    triggers::check_files(&f.hub);
    assert!(f.hub.schedules.get(s.id).unwrap().event.is_some(), "an event waits out its quiet minutes");
    // The folder is swapped for a link (even to another allowed folder) while it waits.
    std::fs::rename(&d, root.join("inbox-real")).unwrap();
    std::os::unix::fs::symlink(&elsewhere_allowed, &d).unwrap();
    let held = f.hub.schedules.get(s.id).unwrap();
    assert!(matches!(triggers::event_flag(&f.hub, &held), Some(Action::Skip(w)) if w.contains("replaced by a link")), "checked again before it runs");
    triggers::check_files(&f.hub);
    let after = f.hub.schedules.get(s.id).unwrap();
    assert!(after.event.is_none() && after.next_run.is_none(), "what it had waiting is dropped");
    assert!(f.hub.triggers.live(s.id).unwrap().detail.unwrap().contains("replaced by a link"));
    // The folder gone altogether: the same.
    std::fs::remove_file(&d).unwrap();
    assert!(matches!(triggers::event_flag(&f.hub, &after), Some(Action::Skip(w)) if w.contains("can't read")));
    let _ = std::fs::remove_dir_all(&root);
}

/// `worker` is session 41; a span of its work, or of unattended work, from `start` to `end`
/// (unix ms, real clock).
fn worked(f: &Fixture, sid: SessionId, start: i64, end: Option<i64>) {
    obs(f, sid, true, start);
    if let Some(e) = end {
        obs(f, sid, false, e);
    }
}

/// A session event for `sid`, as `Hub::emit` passes it on: working or not since `at`, with
/// whether its provenance is unattended work now.
fn obs(f: &Fixture, sid: SessionId, working: bool, at: i64) {
    f.hub.triggers.observe(sid, working, at, f.hub.agents().unattended_now(sid));
}

#[test]
fn file_changes_are_debounced_and_an_agents_own_are_ignored() {
    let t0 = at(LONDON, "2026-10-19T10:00");
    let f = Fixture::new(t0);
    as_agent(&f, "worker", 41);
    let d = temp_dir("trig");
    allow(&f, &[&d]);
    let s = f.create(json!({"agent": "worker", "prompt": "File it", "when": {"kind": "files", "folder": d, "quiet_min": 3}})).unwrap();
    triggers::check_files(&f.hub);
    let base = f.hub.schedules.get(s.id).unwrap();
    assert!(base.watch.stamp.is_some() && base.event.is_none(), "the first look only records");
    std::fs::write(d.join("a.pdf"), "1").unwrap();
    triggers::check_files(&f.hub);
    let held = f.hub.schedules.get(s.id).unwrap();
    assert_eq!(held.next_run, Some(t0 + 3 * MIN));
    assert!(held.event.as_ref().unwrap().text.contains("New or changed in") && held.event.as_ref().unwrap().text.contains("a.pdf"));
    // Another change a minute later moves the run on (one run for both).
    f.set(t0 + MIN);
    std::fs::write(d.join("b.pdf"), "2").unwrap();
    triggers::check_files(&f.hub);
    let held = f.hub.schedules.get(s.id).unwrap();
    assert_eq!((held.next_run, held.event.as_ref().unwrap().count), (Some(t0 + 4 * MIN), 2));
    f.set(t0 + 4 * MIN);
    let started = f.tick();
    assert_eq!((started.len(), started[0].kind), (1, RunKind::Triggered));
    // Its agent's turn started, wrote and ended between two looks: still its own (the turn is
    // recorded from the session's state changes, not seen at a look).
    let real = now_ms();
    obs(&f, 41, true, real - 2_000);
    std::fs::write(d.join("written-by-agent.pdf"), "3").unwrap();
    obs(&f, 41, false, now_ms());
    triggers::check_files(&f.hub);
    let after = f.hub.schedules.get(s.id).unwrap();
    assert!(after.event.is_none(), "an agent's own change doesn't count");
    assert!(after.watch.recent.iter().any(|(r, _)| r == "written-by-agent.pdf"), "but it is recorded as seen");
    // Unattended work by any session (here 77, on a scheduled chain): its changes don't count.
    f.hub.agents().set_prov(77, Some(Prov { origin: Origin::Schedule, hop: 0, msg_id: Some(1) })).unwrap();
    worked(&f, 77, now_ms() - 1_000, None);
    std::fs::write(d.join("by-a-schedule.pdf"), "4").unwrap();
    triggers::check_files(&f.hub);
    assert!(f.hub.schedules.get(s.id).unwrap().event.is_none(), "unattended work's change doesn't count");
    obs(&f, 77, false, now_ms());
    // Turns that ended well over 30 s ago don't make a change now anyone's own.
    f.hub.triggers.forget_activity_for_test();
    worked(&f, 41, now_ms() - 120_000, Some(now_ms() - 60_000));
    std::fs::write(d.join("by-you.pdf"), "5").unwrap();
    triggers::check_files(&f.hub);
    let e = f.hub.schedules.get(s.id).unwrap().event.expect("a change of yours fires it");
    assert!(e.text.contains("by-you.pdf") && !e.text.contains("by-a-schedule.pdf"), "{}", e.text);
    // The folder taken off the list: nothing is looked at or held.
    let other = temp_dir("trig-other");
    allow(&f, &[&other]);
    std::fs::write(d.join("c.pdf"), "4").unwrap();
    triggers::check_files(&f.hub);
    assert!(f.hub.schedules.get(s.id).unwrap().event.is_none());
    assert_eq!(f.hub.triggers.live(s.id).unwrap().state, "error");
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&other);
}

#[test]
fn who_was_working_is_kept_across_a_reload() {
    let f = Fixture::new(at(LONDON, "2026-10-19T10:00"));
    as_agent(&f, "worker", 41);
    // Kept only while there is a file trigger to use it.
    let d = temp_dir("reload");
    allow(&f, &[&d]);
    f.create(json!({"agent": "worker", "prompt": "File it", "when": {"kind": "files", "folder": d}})).unwrap();
    let real = now_ms();
    worked(&f, 41, real - 5_000, Some(real - 1_000));
    worked(&f, 42, real - 500, None);
    triggers::check_files(&f.hub); // settles (worker's agent id) and saves
    let before = f.hub.triggers.spans_for_test();
    assert_eq!(before.len(), 2);
    assert_eq!(before[0].agent, Some(f.hub.agents().get("worker").unwrap().id));
    // A reload: the backend's memory is gone, the saved spans come back.
    f.hub.triggers.forget_activity_for_test();
    triggers::restore_activity(&f.hub);
    let after = f.hub.triggers.spans_for_test();
    assert_eq!(after[0], before[0]);
    // Session 42's span was open at the save and the session isn't working now (it is gone):
    // it is closed, at the save at the latest.
    assert!(after[1].session == 42 && after[1].end.is_some_and(|e| e >= after[1].start), "{after:?}");
    assert!(triggers::own_change(&after, 0, -1, Some(42), real, now_ms()), "a change then is still its own");
    let _ = std::fs::remove_dir_all(&d);
}

// ----- limits under concurrency, pending runs, the CLI's relative times -----

#[test]
fn reminders_made_at_once_still_keep_every_limit() {
    let t0 = at(LONDON, "2026-10-19T10:00");
    let f = Fixture::new(t0);
    as_agent(&f, "worker", 41);
    // Eight calls at once for the same time: one gets it (15 minutes apart).
    let ok = std::thread::scope(|sc| {
        let hs: Vec<_> = (0..8).map(|_| sc.spawn(|| tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 20})).is_ok())).collect();
        hs.into_iter().map(|h| h.join().unwrap()).filter(|x| *x).count()
    });
    assert_eq!(ok, 1, "no two reminders at the same time");
    // Eight at once, each at its own time: only 3 may wait.
    let f = Fixture::new(t0);
    as_agent(&f, "worker", 41);
    let ok = std::thread::scope(|sc| {
        let hs: Vec<_> = (0..8)
            .map(|i| {
                let f = &f;
                sc.spawn(move || tool(f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 20 + 20 * i})).is_ok())
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).filter(|x| *x).count()
    });
    assert_eq!(ok, agent::REMINDERS_WAITING_MAX);
    // Proposals at once: at most 3 waiting.
    let f = Fixture::new(t0);
    as_agent(&f, "worker", 41);
    let ok = std::thread::scope(|sc| {
        let hs: Vec<_> = (0..8)
            .map(|i| {
                let f = &f;
                sc.spawn(move || tool(f, 41, "propose_schedule", json!({"prompt": "p", "cron": format!("{i} 9 * * *"), "reason": "r"})).is_ok())
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).filter(|x| *x).count()
    });
    assert_eq!(ok, agent::PROPOSALS_WAITING_MAX);
}

#[test]
fn a_reminder_whose_run_is_still_to_happen_still_counts() {
    let t0 = at(LONDON, "2026-10-19T10:00");
    let f = Fixture::new(t0);
    as_agent(&f, "worker", 41);
    let r = tool(&f, 41, "set_reminder", json!({"prompt": "check CI", "in_minutes": 20})).unwrap()["schedule_id"].as_i64().unwrap();
    // Its time comes: the run is claimed (no next run any more) but waits, say behind a turn of
    // the human's.
    f.set(t0 + 20 * MIN);
    assert_eq!(f.tick().len(), 1);
    assert!(f.hub.schedules.get(r).unwrap().next_run.is_none());
    // Still 15 minutes apart from it, and still one of the 3 waiting.
    let e = err(tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 5})));
    assert!(e.contains("15 minutes apart"), "{e}");
    tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 20})).unwrap();
    tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 40})).unwrap();
    let e = err(tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 60})));
    assert!(e.contains("3 reminders waiting"), "{e}");
    // Exactly 5 minutes ahead is allowed (what `muster schedule remind --at +5m` sends).
    let f = Fixture::new(t0);
    as_agent(&f, "worker", 41);
    assert!(tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 5})).is_ok());
}

#[test]
fn a_proposals_timing_says_its_time_zone_when_it_isnt_this_computers() {
    let f = Fixture::new(at(LONDON, "2026-10-19T10:00"));
    as_agent(&f, "worker", 41);
    let here = cron::local_zone_name();
    let tz = if here == "America/Los_Angeles" { "Asia/Tokyo" } else { "America/Los_Angeles" };
    let r = tool(&f, 41, "propose_schedule", json!({"prompt": "p", "cron": "30 8 * * 1-5", "tz": tz, "reason": "r"})).unwrap();
    let zone = tz.replace('_', " ");
    assert!(r["estimate"].as_str().unwrap().contains(&format!("at {zone} times")), "{}", r["estimate"]);
    let r = tool(&f, 41, "propose_schedule", json!({"prompt": "p", "in_minutes": 120, "tz": tz, "reason": "r"})).unwrap();
    let e = r["estimate"].as_str().unwrap();
    assert!(e.contains(&format!("{zone} time")) && e.contains("here)"), "{e}");
}

// ----- made or widened outside Muster's window: held for the owner's click (fix round 2) -----

const WHY: &str = HELD_WHY;

fn held_what(f: &Fixture, id: i64) -> Option<Vec<HeldWhat>> {
    f.hub.schedules.get(id).unwrap().held.map(|h| h.what)
}

#[test]
fn a_schedule_made_outside_the_window_waits_for_the_owners_click() {
    let t0 = at(LONDON, "2026-10-19T08:00");
    let f = Fixture::new(t0);
    let j = create_held(&f.hub, serde_json::from_value(json!({"agent": "worker", "prompt": "p", "tz": LONDON, "when": {"kind": "cron", "cron": "0 9 * * *"}})).unwrap(), WHY).unwrap();
    let id = j["id"].as_i64().unwrap();
    assert_eq!((j["status"].as_str(), j["next_run"].as_i64()), (Some("held"), None));
    assert_eq!(j["held"]["what"], json!(["made"]));
    assert!(j["held"]["why"].as_str().unwrap().contains("command line"));
    assert!(j["estimate"]["text"].as_str().unwrap().contains("run"), "the card says what it would use");
    // Nothing runs it: not its time, not Run now, not Skip next.
    f.set(at(LONDON, "2026-10-19T09:00"));
    assert!(f.tick().is_empty());
    assert!(run_now(&f.hub, id).unwrap_err().to_string().contains("approve it"));
    assert!(set_skip(&f.hub, id, true, None).is_err());
    // The owner's own edit in the window keeps it held (only Approve lets it run).
    update(&f.hub, serde_json::from_value(json!({"id": id, "name": "renamed"})).unwrap()).unwrap();
    assert_eq!(held_what(&f, id), Some(vec![HeldWhat::Made]));
    // Approving what was looked at: a schedule changed since is refused.
    let seen = f.hub.schedules.get(id).unwrap().updated_at;
    f.set(at(LONDON, "2026-10-19T09:30"));
    update_held(&f.hub, serde_json::from_value(json!({"id": id, "prompt": "wider"})).unwrap(), WHY).unwrap();
    let e = approve(&f.hub, id, Some(seen)).unwrap_err().to_string();
    assert!(e.contains("changed since you looked"), "{e}");
    let seen = f.hub.schedules.get(id).unwrap().updated_at;
    let j = approve(&f.hub, id, Some(seen)).unwrap();
    assert_eq!(j["status"], "active");
    let s = f.hub.schedules.get(id).unwrap();
    assert!(s.held.is_none() && s.next_run == Some(at(LONDON, "2026-10-20T09:00")) && s.renewed_at == at(LONDON, "2026-10-19T09:30"));
    // At most HELD_NEW_MAX new ones wait at once; nobody approving them for 7 days removes them.
    for i in 0..HELD_NEW_MAX {
        create_held(&f.hub, serde_json::from_value(json!({"agent": "worker", "prompt": format!("p{i}"), "when": {"kind": "cron", "cron": "0 9 * * *"}})).unwrap(), WHY).unwrap();
    }
    let e = create_held(&f.hub, serde_json::from_value(json!({"agent": "worker", "prompt": "one more", "when": {"kind": "cron", "cron": "0 9 * * *"}})).unwrap(), WHY).unwrap_err().to_string();
    assert!(e.contains("already wait for your approval"), "{e}");
    f.set(at(LONDON, "2026-10-26T09:31"));
    f.tick();
    let left: Vec<Schedule> = f.hub.schedules.list();
    assert_eq!(left.len(), 1, "only the approved one stays");
    assert_eq!(left[0].id, id);
}

#[test]
fn outside_the_window_widening_holds_and_narrowing_applies() {
    let t0 = at(LONDON, "2026-10-19T08:00");
    let f = Fixture::new(t0);
    let s = f.create(json!({"agent": "worker", "prompt": "p", "tz": LONDON, "daily_cap": 5, "when": {"kind": "cron", "cron": "0 9 * * *"}})).unwrap();
    let narrow = |v: Value| update_held(&f.hub, serde_json::from_value(v).unwrap(), WHY).unwrap();
    // A rename, its alerts, quiet hours on, a lower cap, pausing: applied at once.
    narrow(json!({"id": s.id, "name": "new name", "notify": "always", "quiet_hours": true, "daily_cap": 3}));
    assert_eq!(held_what(&f, s.id), None);
    set_paused(&f.hub, s.id, true, Some(WHY)).unwrap();
    assert_eq!(held_what(&f, s.id), None);
    // Resuming from outside: held, with no time to run until approved.
    let j = set_paused(&f.hub, s.id, false, Some(WHY)).unwrap();
    assert_eq!((j["status"].as_str(), j["next_run"].as_i64()), (Some("held"), None));
    assert_eq!(held_what(&f, s.id), Some(vec![HeldWhat::Resumed]));
    approve(&f.hub, s.id, None).unwrap();
    let a = f.hub.schedules.get(s.id).unwrap();
    assert!(a.held.is_none() && !a.paused && a.next_run == Some(at(LONDON, "2026-10-19T09:00")));
    assert_eq!(a.renewed_at, t0, "a change keeps its 7 days as they were");
    // A higher cap, no cap, quiet hours off, a new prompt or timing: held.
    for v in [
        json!({"id": s.id, "daily_cap": 4}),
        json!({"id": s.id, "daily_cap": null}),
        json!({"id": s.id, "quiet_hours": false}),
        json!({"id": s.id, "prompt": "do more"}),
        json!({"id": s.id, "when": {"kind": "cron", "cron": "0 10 * * *"}}),
    ] {
        let j = narrow(v.clone());
        assert_eq!(j["status"], "held", "{v}");
        approve(&f.hub, s.id, None).unwrap();
    }
    // Undoing Skip next from outside: held.
    set_skip(&f.hub, s.id, true, None).unwrap();
    set_skip(&f.hub, s.id, false, Some(WHY)).unwrap();
    assert_eq!(held_what(&f, s.id), Some(vec![HeldWhat::Unskipped]));
    approve(&f.hub, s.id, None).unwrap();
    // Renewing a Claude subscription agent's schedule from outside: held, and the approval
    // renews it; one that doesn't expire has nothing to renew.
    let c = f.create(json!({"agent": "cleo", "prompt": "p", "tz": LONDON, "when": {"kind": "cron", "cron": "0 12 * * *"}})).unwrap();
    f.set(t0 + 3 * plan::DAY_MS);
    renew(&f.hub, c.id, Some(WHY)).unwrap();
    assert_eq!(held_what(&f, c.id), Some(vec![HeldWhat::Renewed]));
    assert_eq!(f.hub.schedules.get(c.id).unwrap().renewed_at, t0, "not renewed before the click");
    approve(&f.hub, c.id, None).unwrap();
    assert_eq!(f.hub.schedules.get(c.id).unwrap().renewed_at, t0 + 3 * plan::DAY_MS);
    renew(&f.hub, s.id, Some(WHY)).unwrap();
    assert_eq!(held_what(&f, s.id), None);
    // Removing is narrowing: it applies.
    remove(&f.hub, c.id).unwrap();
}

#[test]
fn outside_the_window_settings_only_tighten_except_the_cap_and_quiet_hours() {
    let f = Fixture::new(at(LONDON, "2026-10-19T08:00"));
    let d = temp_dir("settings");
    let set = |v: Value| set_settings(&f.hub, serde_json::from_value(v).unwrap(), false).map_err(|e| e.to_string());
    let worker = f.hub.agents().get("worker").unwrap().id;
    // Tightening applies: pause all, lower caps, a cap for an agent, fewer folders.
    allow(&f, &[&d]);
    set(json!({"paused": true, "unattended_cap": 10, "spend_cap": 2.0, "agent_spend_caps": {"worker": 1.0}, "watch_folders": []})).unwrap();
    let st = f.hub.schedules.settings();
    assert!(st.paused && st.unattended_cap == 10 && st.spend_cap_cents == 200 && st.agent_spend_caps.get(&worker) == Some(&100) && st.watch_folders.is_empty());
    // Loosening is refused, and nothing changes.
    for (v, what) in [
        (json!({"paused": false}), "Resuming all schedules"),
        (json!({"spend_cap": 3.0}), "higher spend cap"),
        (json!({"agent_spend_caps": {"worker": null}}), "cleared agent spend cap"),
        (json!({"watch_folders": [d]}), "another watched folder"),
        // With a cap or quiet hours beside it, the whole change is refused.
        (json!({"paused": false, "unattended_cap": 11, "quiet_start": "01:00"}), "Resuming all schedules"),
    ] {
        let e = set(v.clone()).unwrap_err();
        assert!(e.to_lowercase().contains(&what.to_lowercase()) && e.contains("Muster's window"), "{v}: {e}");
        let what_loosens = e.split(" would let").next().unwrap();
        assert!(!what_loosens.contains("unattended cap") && !what_loosens.contains("quiet hours"), "{v}: {e}");
    }
    assert_eq!(f.hub.schedules.settings(), st);
    // The unattended cap and the quiet hours change either way from outside the window too (the
    // owner, 21 Nov 2026).
    set(json!({"unattended_cap": 150, "quiet_start": "01:00", "quiet_end": "05:30"})).unwrap();
    let st = f.hub.schedules.settings();
    assert!(st.unattended_cap == 150 && st.quiet_start == "01:00" && st.quiet_end == "05:30" && st.paused);
    // From the window: anything.
    set_settings(&f.hub, serde_json::from_value(json!({"paused": false, "watch_folders": [d]})).unwrap(), true).unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

// ----- file triggers: who worked when (fix round 2) -----

#[test]
fn an_earlier_unattended_turn_stays_unattended_when_a_later_one_begins() {
    let f = Fixture::new(at(LONDON, "2026-10-19T10:00"));
    as_agent(&f, "worker", 41);
    let d = temp_dir("turns");
    allow(&f, &[&d]);
    let s = f.create(json!({"agent": "worker", "prompt": "File it", "when": {"kind": "files", "folder": d}})).unwrap();
    triggers::check_files(&f.hub);
    // Session 77 does a scheduled turn that writes, then (well over the start slack later) a
    // turn of the human's begins, all between two looks.
    f.hub.agents().set_prov(77, Some(Prov { origin: Origin::Schedule, hop: 0, msg_id: Some(1) })).unwrap();
    assert!(f.hub.agents().unattended_now(77));
    obs(&f, 77, true, now_ms() - 1_000);
    std::fs::write(d.join("by-a-schedule.pdf"), "1").unwrap();
    obs(&f, 77, false, now_ms());
    f.hub.agents().set_prov(77, None).unwrap();
    assert!(!f.hub.agents().unattended_now(77));
    obs(&f, 77, true, now_ms() + 10_000);
    triggers::check_files(&f.hub);
    assert!(f.hub.schedules.get(s.id).unwrap().event.is_none(), "the scheduled turn's change is still an agent's own");
    let spans = f.hub.triggers.spans_for_test();
    assert!(spans[0].unattended && !spans[1].unattended, "{spans:?}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn work_that_starts_while_a_folder_is_read_still_counts() {
    let f = Fixture::new(at(LONDON, "2026-10-19T10:00"));
    as_agent(&f, "worker", 41);
    let d = temp_dir("during");
    allow(&f, &[&d]);
    let s = f.create(json!({"agent": "worker", "prompt": "File it", "when": {"kind": "files", "folder": d}})).unwrap();
    triggers::check_files(&f.hub);
    // A scheduled turn starts and writes; its start is recorded only while the folder is read.
    f.hub.agents().set_prov(77, Some(Prov { origin: Origin::Schedule, hop: 0, msg_id: Some(1) })).unwrap();
    let start = now_ms() - 500;
    std::fs::write(d.join("written-meanwhile.pdf"), "1").unwrap();
    let hub = f.hub.clone();
    triggers::AFTER_LOOK.with(|h| *h.borrow_mut() = Some(Box::new(move || hub.triggers.observe(77, true, start, true))));
    triggers::check_files(&f.hub);
    triggers::AFTER_LOOK.with(|h| *h.borrow_mut() = None);
    let after = f.hub.schedules.get(s.id).unwrap();
    assert!(after.event.is_none(), "judged with the work seen during the look");
    assert!(after.watch.recent.iter().any(|(r, _)| r == "written-meanwhile.pdf"), "recorded as seen");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn who_worked_when_is_kept_until_every_file_trigger_has_looked_past_it() {
    let f = Fixture::new(at(LONDON, "2026-10-19T10:00"));
    let worker = f.hub.agents().get("worker").unwrap().id;
    f.hub.agents().set_prov(77, Some(Prov { origin: Origin::Schedule, hop: 0, msg_id: Some(1) })).unwrap();
    let real = now_ms();
    let (start, end) = (real - 2 * 3_600_000, real - 2 * 3_600_000 + 60_000);
    worked(&f, 77, start, Some(end));
    // A file trigger (a paused one) last looked three hours ago: the span two hours old stays.
    let (spans, complete) = f.hub.triggers.settled_for_test(&f.hub, real, Some(real - 3 * 3_600_000));
    assert_eq!((spans.len(), complete), (1, 0));
    assert!(triggers::own_change(&spans, complete, worker, None, start + 30_000, real));
    // Once every trigger has looked past it, it goes after the hour, and what happened up to its
    // end is no longer known: a change then counts as an agent's own; a later one doesn't.
    let (spans, complete) = f.hub.triggers.settled_for_test(&f.hub, real, Some(real - 60_000));
    assert!(spans.is_empty() && complete >= end, "{complete} vs {end}");
    assert!(triggers::own_change(&spans, complete, worker, None, start + 30_000, real), "unknown: not a run");
    assert!(!triggers::own_change(&spans, complete, worker, None, real - 600_000, real));
    // check_files keeps them for a paused trigger whose boundary is old.
    let d = temp_dir("keep");
    allow(&f, &[&d]);
    let s = f.create(json!({"agent": "worker", "prompt": "File it", "when": {"kind": "files", "folder": d}})).unwrap();
    triggers::check_files(&f.hub);
    set_paused(&f.hub, s.id, true, None).unwrap();
    f.hub.schedules.edit(s.id, |x| {
        x.watch.stamp = Some(((real - 3 * 3_600_000) as u64) * 1_000_000);
        Ok(())
    }).unwrap();
    worked(&f, 77, start, Some(end));
    triggers::check_files(&f.hub);
    assert!(f.hub.triggers.spans_for_test().iter().any(|x| x.start == start), "kept for the paused trigger");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_folder_with_too_many_entries_is_never_read_whole() {
    let d = temp_dir("many");
    for i in 0..5 {
        std::fs::write(d.join(format!("{i}.txt")), "x").unwrap();
    }
    assert_eq!(triggers::names_for_test(&d, 5), Ok(5));
    assert_eq!(triggers::names_for_test(&d, 3), Err(()), "stops at the first entry over the budget");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_reminder_being_claimed_is_never_missed_by_the_limits() {
    // Three reminders due at once; while the scheduler claims them, a fourth is asked for
    // again and again: it is refused every time (the reads share the claim lock).
    for _ in 0..20 {
        let t0 = at(LONDON, "2026-10-19T10:00");
        let f = Fixture::new(t0);
        as_agent(&f, "worker", 41);
        for m in [20, 40, 60] {
            tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": m})).unwrap();
        }
        f.set(t0 + 60 * MIN);
        let admitted = std::thread::scope(|sc| {
            let ask = sc.spawn(|| (0..200).filter(|_| tool(&f, 41, "set_reminder", json!({"prompt": "p", "in_minutes": 200})).is_ok()).count());
            f.tick();
            ask.join().unwrap()
        });
        assert_eq!(admitted, 0, "a fourth reminder slipped in while the others were claimed");
    }
}

// ----- fix round 3 -----

fn edit_agent(f: &Fixture, v: Value, outside: bool) -> Result<crate::agents::Agent, String> {
    crate::agents::update(&f.hub, serde_json::from_value(v).unwrap(), outside).map_err(|e| format!("{e:#}"))
}

#[test]
fn outside_the_window_an_agents_provider_stays_while_it_takes_unattended_work() {
    let f = Fixture::new(at(LONDON, "2026-10-19T08:00"));
    // orla (OpenRouter, takes scheduled work): moving it onto the subscription from outside is
    // refused; from the window it applies.
    let e = edit_agent(&f, json!({"name": "orla", "provider": "subscription"}), true).unwrap_err();
    assert!(e.contains("changing the provider of orla") && e.contains("Muster's window"), "{e}");
    assert_eq!(f.hub.agents().get("orla").unwrap().provider, crate::openrouter::Provider::OpenRouter);
    // Named in a schedule (a "Then…" step) but taking no unattended work itself: still refused.
    let orla = f.hub.agents().get("orla").unwrap().id;
    let s = f.create(json!({"agent": "worker", "prompt": "p", "when": {"kind": "cron", "cron": "0 9 * * *"},
        "then": {"on_success": {"agent": "orla", "prompt": "q"}}})).unwrap();
    edit_agent(&f, json!({"name": "orla", "accepts": ["human"]}), true).unwrap();
    assert!(names_agent(&f.hub, orla));
    assert!(edit_agent(&f, json!({"name": "orla", "provider": "subscription"}), true).is_err());
    remove(&f.hub, s.id).unwrap();
    // Neither: it applies from anywhere, as do changes that don't widen (autostart, accepted
    // work shrinking).
    edit_agent(&f, json!({"name": "orla", "provider": "subscription"}), true).unwrap();
    edit_agent(&f, json!({"name": "cleo", "autostart": true}), true).unwrap();
    // Taking scheduled work: only from the window.
    let e = edit_agent(&f, json!({"name": "ada", "accepts": ["human", "webhook"]}), true).unwrap_err();
    assert!(e.contains("letting ada take scheduled or triggered work"), "{e}");
    edit_agent(&f, json!({"name": "ada", "accepts": ["human", "webhook"]}), false).unwrap();
}

#[test]
fn an_older_edit_never_puts_back_scheduled_work_the_owner_took_away() {
    // A script's edits (autostart) race the owner unticking Schedule in the window: whichever
    // order they land in, cleo ends up not taking scheduled work.
    for _ in 0..20 {
        let f = Fixture::new(at(LONDON, "2026-10-19T08:00"));
        std::thread::scope(|sc| {
            let script = sc.spawn(|| {
                for i in 0..50 {
                    edit_agent(&f, json!({"name": "cleo", "autostart": i % 2 == 0}), true).unwrap();
                }
            });
            edit_agent(&f, json!({"name": "cleo", "accepts": ["human"]}), false).unwrap();
            script.join().unwrap();
        });
        assert_eq!(f.hub.agents().get("cleo").unwrap().accepts_origins, vec![Origin::Human]);
    }
}

#[test]
fn a_run_now_of_a_schedule_held_meanwhile_never_goes_out() {
    let f = Fixture::new(at(LONDON, "2026-10-19T08:00"));
    let s = f.create(json!({"agent": "worker", "prompt": "approved prompt", "when": {"kind": "cron", "cron": "0 9 * * *"}})).unwrap();
    // A Run now's prompt waits in the agent's prompt queue.
    let worker = f.hub.agents().get("worker").unwrap();
    let route = crate::agents::Route { origin: Origin::Schedule, hop: 0, reply_to: None };
    let msg = f.hub.store().insert_agent_message(&crate::agents::message_record(&worker, &s.sender(), None, route, "approved prompt")).unwrap();
    let mut r = Run::new(s.id, 1, RunKind::Manual, 1);
    r.msg_id = Some(msg);
    r.id = f.hub.store().insert_run(&r).unwrap();
    let source = crate::agents::Source::Chain(Prov { origin: Origin::Schedule, hop: 0, msg_id: Some(msg) });
    assert!(submit_gate(&f.hub, &source, false).is_none(), "approved: it may go");
    // Its prompt is changed from the command line: held, and the queued prompt no longer goes.
    update_held(&f.hub, serde_json::from_value(json!({"id": s.id, "prompt": "something else"})).unwrap(), WHY).unwrap();
    assert!(matches!(submit_gate(&f.hub, &source, false), Some(Action::Skip(w)) if w == plan::WAITING));
}

#[tokio::test]
async fn a_run_waiting_in_line_for_a_held_schedule_is_skipped() {
    let f = Fixture::new(at(LONDON, "2026-10-19T08:00"));
    let s = f.create(json!({"agent": "worker", "prompt": "p", "when": {"kind": "cron", "cron": "0 9 * * *"}})).unwrap();
    let mut r = Run::new(s.id, 1, RunKind::Manual, f.hub.schedules.now());
    r.id = f.hub.store().insert_run(&r).unwrap();
    update_held(&f.hub, serde_json::from_value(json!({"id": s.id, "prompt": "held"})).unwrap(), WHY).unwrap();
    run::spawn_execute(f.hub.clone(), r.clone());
    let mut done = None;
    for _ in 0..200 {
        tokio::task::yield_now().await;
        let now = f.hub.store().run(r.id).unwrap().unwrap();
        if now.outcome != Outcome::Pending {
            done = Some(now);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let done = done.expect("the run ended");
    assert_eq!((done.outcome, done.reason.as_deref()), (Outcome::Skipped, Some(plan::WAITING)));
    assert!(done.msg_id.is_none(), "nothing was sent");
}

#[test]
fn a_span_marked_unattended_while_it_is_settled_stays_marked() {
    let f = Fixture::new(at(LONDON, "2026-10-19T10:00"));
    as_agent(&f, "worker", 77);
    // A turn starts as the human's; while its agent is looked up, it is seen to be a schedule's
    // and ends.
    let start = now_ms() - 1_000;
    f.hub.triggers.observe(77, true, start, false);
    let hub = f.hub.clone();
    f.hub.triggers.settle_around_for_test(&f.hub, || hub.triggers.observe(77, false, now_ms(), true));
    let spans = f.hub.triggers.spans_for_test();
    assert!(spans[0].unattended && spans[0].end.is_some(), "{spans:?}");
    assert_eq!(spans[0].agent, Some(f.hub.agents().get("worker").unwrap().id));
}

#[test]
fn held_schedules_made_at_once_never_pass_the_limit() {
    for _ in 0..10 {
        let f = Fixture::new(at(LONDON, "2026-10-19T08:00"));
        for i in 0..HELD_NEW_MAX - 1 {
            create_held(&f.hub, serde_json::from_value(json!({"agent": "worker", "prompt": format!("p{i}"), "when": {"kind": "cron", "cron": "0 9 * * *"}})).unwrap(), WHY).unwrap();
        }
        let made: usize = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..8)
                .map(|i| {
                    let f = &f;
                    sc.spawn(move || {
                        let v = json!({"agent": "worker", "prompt": format!("q{i}"), "when": {"kind": "cron", "cron": "0 9 * * *"}});
                        usize::from(create_held(&f.hub, serde_json::from_value(v).unwrap(), WHY).is_ok())
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).sum()
        });
        assert_eq!(made, 1, "only one more fits");
        assert_eq!(f.hub.schedules.list().len(), HELD_NEW_MAX);
    }
}

#[test]
fn the_tidying_keeps_a_schedule_approved_as_it_goes() {
    let t0 = at(LONDON, "2026-10-19T08:00");
    let f = Fixture::new(t0);
    let j = create_held(&f.hub, serde_json::from_value(json!({"agent": "worker", "prompt": "p", "tz": LONDON, "when": {"kind": "cron", "cron": "0 9 * * *"}})).unwrap(), WHY).unwrap();
    let id = j["id"].as_i64().unwrap();
    let late = t0 + HELD_KEEP_MS;
    // The tidying decided to remove it from its list; the owner approves it before the removal:
    // decided again under the lock, it stays.
    approve(&f.hub, id, None).unwrap();
    let kept = remove_if(&f.hub, id, |cur| {
        (cur.held.as_ref().is_some_and(|h| late - h.at >= HELD_KEEP_MS)).then_some(())
    })
    .unwrap();
    assert!(kept.is_none() && f.hub.schedules.get(id).is_some());
    f.set(late);
    agent::tidy(&f.hub, late);
    assert!(f.hub.schedules.get(id).is_some(), "approved: not tidied");
}
