//! `antigravity-messaging` (src/agy_switch.rs) at fire time: a schedule's, a reminder's and a
//! trigger's run for an Antigravity agent is refused while the setting is off, with its reason
//! on the run, and goes on to delivery while it is on (here it then fails: no terminal host).

use super::*;
use crate::agy_switch::REFUSAL;
use std::sync::Arc;
use std::sync::atomic::AtomicI64;

const MINUTE: i64 = 60_000;

/// Agent alpha (Antigravity, every origin) linked to session 41; the setting as `on`.
fn with_alpha(now: i64, on: bool) -> Fixture {
    let store = crate::store::Store::open_memory().unwrap();
    let all = vec![Origin::Human, Origin::Schedule, Origin::Webhook];
    store.insert_agent(&agent("alpha", SessionKind::Antigravity, Provider::Subscription, all)).unwrap();
    let config = crate::hub::HubConfig {
        port: 0,
        client_token: "fixture".into(),
        muster_bin: "/bin/true".into(),
        terminal_host: None,
        openrouter_key: None,
    };
    let hub = Hub::new(config, store).unwrap();
    hub.set_ui_prefs(crate::model::UiPrefsChange { antigravity_messaging: Some(on), ..Default::default() }).unwrap();
    let a = hub.agents().get("alpha").unwrap();
    hub.agents().link_session(hub.store(), a.id, Some(41)).unwrap();
    let clock = Arc::new(FakeClock(AtomicI64::new(now)));
    hub.schedules.set_clock(clock.clone());
    set_settings(&hub, serde_json::from_value(json!({"quiet_start": "00:00", "quiet_end": "00:00"})).unwrap(), true).unwrap();
    Fixture { hub, clock }
}

/// Start the runs due now and wait for each to end (each ends by itself here: refused, or failed
/// for want of a terminal host).
async fn run_due(f: &Fixture) -> Vec<Run> {
    let started = f.tick();
    for r in &started {
        run::spawn_execute(f.hub.clone(), r.clone());
    }
    let mut done = vec![];
    for r in started {
        let mut end = None;
        for _ in 0..400 {
            tokio::task::yield_now().await;
            let now = f.hub.store().run(r.id).unwrap().unwrap();
            if now.outcome != Outcome::Pending {
                end = Some(now);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        done.push(end.expect("the run ended"));
    }
    done
}

/// Each kind of run, made at `t0` for alpha: (what, how it comes due).
async fn fire_each(on: bool) -> Vec<(&'static str, Run)> {
    let t0 = at(LONDON, "2026-11-29T10:00");
    let mut out = vec![];
    // A schedule.
    let f = with_alpha(t0, on);
    f.create(json!({"agent": "alpha", "prompt": "Pace check.", "tz": LONDON, "when": {"kind": "cron", "cron": "30 10 * * *"}})).unwrap();
    f.set(t0 + 30 * MINUTE + 500);
    out.extend(run_due(&f).await.into_iter().map(|r| ("schedule", r)));
    // A reminder alpha set itself.
    let f = with_alpha(t0, on);
    agent::tool(&f.hub, 41, "set_reminder", json!({"prompt": "Check CI again", "in_minutes": 20})).unwrap();
    f.set(t0 + 20 * MINUTE + 500);
    out.extend(run_due(&f).await.into_iter().map(|r| ("reminder", r)));
    // A trigger, fired from its URL.
    let f = with_alpha(t0, on);
    let s = f.create(json!({"agent": "alpha", "prompt": "The deploy finished.", "when": {"kind": "url", "name": "deploy-done"}})).unwrap();
    triggers::fire_url(&f.hub, "deploy-done", s.secret.as_deref(), Some(b"build 42"), "called").unwrap();
    out.extend(run_due(&f).await.into_iter().map(|r| ("trigger", r)));
    out
}

#[tokio::test]
async fn runs_for_an_antigravity_agent_are_refused_at_fire_time_while_off() {
    let runs = fire_each(false).await;
    assert_eq!(runs.iter().map(|(what, _)| *what).collect::<Vec<_>>(), ["schedule", "reminder", "trigger"]);
    for (what, r) in &runs {
        assert_eq!((r.outcome, r.reason.as_deref()), (Outcome::Refused, Some(REFUSAL)), "{what}: {r:?}");
        assert_eq!(r.msg_id, None, "{what}: no message was sent");
    }
}

#[tokio::test]
async fn runs_for_an_antigravity_agent_go_on_to_delivery_while_on() {
    let runs = fire_each(true).await;
    assert_eq!(runs.len(), 3);
    for (what, r) in &runs {
        assert_ne!(r.reason.as_deref(), Some(REFUSAL), "{what}: {r:?}");
        // Past every check, the start finds no terminal host in this fixture.
        assert_eq!(r.outcome, Outcome::Failed, "{what}: {r:?}");
    }
}
