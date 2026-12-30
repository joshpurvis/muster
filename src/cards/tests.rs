use super::*;
use crate::server::tests::{card_server, http};
use std::fs;
use tokio::sync::broadcast::error::TryRecvError;

fn snapshot(dir: &Path) -> Value {
    let picture = dir.join("total.png");
    let clip = dir.join("demo.webm");
    fs::write(&picture, include_bytes!("../../web/m/icon-192.png")).unwrap();
    fs::write(&clip, include_bytes!("../../web/dev/checkout.webm")).unwrap();
    json!({
        "source":"app:beacon","external_id":"42","project":"Beacon",
        "title":"Review the new checkout","summary":"Check the total after a discount.",
        "steps":[{"text":"Compare totals"}],
        "pictures":[{"path":picture,"caption":"Total"}],
        "videos":[{"path":clip,"caption":"New checkout"}]
    })
}

fn upsert(hub: &Hub, args: &Value) -> Value {
    let (status, _, body) = http(
        hub.port(),
        "POST",
        "/api/cards/upsert",
        &["Authorization: Bearer tok"],
        &args.to_string(),
    );
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

fn ticket(hub: &Hub) -> String {
    read(hub, "card.video", json!({"kind":"card","id":1,"index":0})).unwrap()["url"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn repeated_upsert_preserves_human_changes_and_video_ticket_without_publishing() {
    let (hub, dir) = card_server().await;
    let args = snapshot(dir.path());
    upsert(&hub, &args);
    human(&hub, "card.toggle_step", json!({"id":1,"index":0})).unwrap();
    let before = human(
        &hub,
        "card.snooze",
        json!({"id":1,"snoozed_until":now_ms()+60000}),
    )
    .unwrap();
    let url = ticket(&hub);
    let mut events = hub.subscribe();

    let after = upsert(&hub, &args);
    assert_eq!(after, before);
    assert_eq!(json!(hub.store().card(1).unwrap()), before);
    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
    assert_eq!(http(hub.port(), "GET", &url, &[], "").0, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn text_upsert_keeps_media_and_video_ticket_without_source_files() {
    let (hub, dir) = card_server().await;
    let mut args = snapshot(dir.path());
    let before = upsert(&hub, &args);
    let url = ticket(&hub);
    fs::remove_file(dir.path().join("demo.webm")).unwrap();
    fs::remove_file(dir.path().join("total.png")).unwrap();
    let mut events = hub.subscribe();

    args["title"] = json!("Check the discounted total");
    args["summary"] = json!("Confirm the discount appears once.");
    let after = upsert(&hub, &args);
    assert_eq!(after["title"], args["title"]);
    assert_eq!(after["summary"], args["summary"]);
    assert!(after["updated_at"].as_i64().unwrap() > before["updated_at"].as_i64().unwrap());
    assert_eq!(after["media_version"], before["media_version"]);
    assert!(matches!(events.try_recv(), Ok(ServerEvent::CardUpserted(v)) if v == after));
    assert_eq!(
        http(hub.port(), "GET", &url, &["Range: bytes=0-3"], "").0,
        206
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn upsert_reuses_unchanged_media_and_removes_the_last_files() {
    let (hub, dir) = card_server().await;
    let mut args = snapshot(dir.path());
    upsert(&hub, &args);
    fs::remove_file(dir.path().join("demo.webm")).unwrap();
    args["pictures"] = json!([]);
    upsert(&hub, &args);
    assert_eq!(http(hub.port(), "GET", &ticket(&hub), &[], "").0, 200);

    let old = hub.store().card(1).unwrap();
    args["videos"] = json!([]);
    let after = upsert(&hub, &args);
    assert_ne!(after["media_version"], old.media_version);
    assert!(!old.dir(&hub).exists());
}

use crate::notify::{Note, Sink};
use crate::schedules::{SettingsChange, set_settings};
use std::sync::mpsc::{Receiver, Sender, channel};

struct Recorder(Sender<Note>);
impl Sink for Recorder {
    fn send(&self, note: &Note) {
        self.0.send(note.clone()).unwrap();
    }
}

fn agent_hub_without_sinks(path: &Path) -> Arc<Hub> {
    use crate::mcp::guard::{test_channel, test_session};
    use crate::store::{Store, StoredSession};
    let store = Store::open(path).unwrap();
    if store.load_sessions().unwrap().is_empty() {
        let mut ch = test_channel(0);
        ch.workspace_id = store.insert_workspace("Shop", "/demo", false, 0).unwrap();
        store.insert_channel(&ch).unwrap();
        let mut info = test_session(0, None);
        info.kind = crate::model::SessionKind::Codex;
        store.insert_session(&StoredSession { info, extra_args: vec![] }).unwrap();
    }
    let hub = Hub::new(
        crate::hub::HubConfig {
            port: 0,
            client_token: "demo".into(),
            muster_bin: "/bin/true".into(),
            terminal_host: None,
            openrouter_key: None,
        },
        store,
    ).unwrap();
    quiet(&hub, "00:00", "00:00");
    hub
}

fn agent_hub(path: &Path) -> (Arc<Hub>, Receiver<Note>) {
    let hub = agent_hub_without_sinks(path);
    let (tx, rx) = channel();
    assert!(hub.notification_sinks.set(vec![Box::new(Recorder(tx))]).is_ok());
    (hub, rx)
}

fn order() -> Value {
    json!({
        "project":"Shop", "title":"Review the order", "summary":"Check the weekly order.",
        "external_id":"weekly-order", "steps":[{"text":"Check the total"}]
    })
}

fn quiet(hub: &Hub, start: &str, end: &str) {
    set_settings(hub, SettingsChange {
        quiet_start: Some(start.into()),
        quiet_end: Some(end.into()),
        ..Default::default()
    }, true).unwrap();
}

#[tokio::test]
async fn closed_keys_need_explicit_reopening_and_alert_once_per_occurrence() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, notes) = agent_hub(&dir.path().join("cards.db"));
    let mut args = order();
    args["alert"] = json!(true);
    let post = |v: &Value| tool(&hub, 1, "post_card", v.clone());
    let first = post(&args).unwrap();
    let note = notes.try_recv().unwrap();
    assert_eq!(first["opened_at"], first["created_at"]);
    assert_eq!((note.card, note.session_id), (Some(CardTarget::One(1)), None));
    assert!(note.summary.contains("Review the order"));
    assert_eq!(note.body, first["summary"]);
    assert_eq!(post(&args).unwrap(), first);
    assert!(notes.try_recv().is_err());
    for action in ["complete", "withdraw"] {
        human(&hub, "card.toggle_step", json!({"id":1,"index":0})).unwrap();
        let closed = if action == "withdraw" {
            human(&hub, "card.snooze", json!({"id":1,"snoozed_until":now_ms()+60000})).unwrap();
            tool(&hub, 1, "withdraw_card", json!({"id":1,"reason":"Outdated"})).unwrap()
        } else {
            human(&hub, &format!("card.{action}"), json!({"id":1,"reason":"Outdated"})).unwrap()
        };
        assert_eq!(post(&args).unwrap_err().to_string(), "card is already closed");
        let mut next = args.clone();
        next["reopen"] = json!(false);
        assert!(post(&next).is_err());
        assert!(notes.try_recv().is_err());
        next["reopen"] = json!(true);
        if action == "withdraw" {
            next["steps"][0]["done"] = json!(true);
            next["title"] = json!("Review the revised order");
        }
        let mut events = hub.subscribe();
        let opened = post(&next).unwrap();
        assert_eq!(opened["id"], first["id"]);
        assert_eq!(opened["created_at"], first["created_at"]);
        assert!(opened["updated_at"].as_i64().unwrap() > closed["updated_at"].as_i64().unwrap());
        assert_eq!(opened["title"], next["title"]);
        assert_eq!(opened["status"], "open");
        assert_eq!(opened["steps"][0]["done"], false);
        for field in ["snoozed_until", "withdraw_reason", "rejected"] {
            assert!(opened[field].is_null());
        }
        assert!(matches!(events.try_recv(), Ok(ServerEvent::CardUpserted(v)) if v == opened));
        assert_eq!(notes.try_recv().unwrap().card, Some(CardTarget::One(1)));
        post(&args).unwrap();
        assert!(notes.try_recv().is_err());
    }
}

#[test]
fn blocking_production_is_off_until_set_and_stays_through_other_updates() {
    let dir = tempfile::tempdir().unwrap();
    let hub = agent_hub_without_sinks(&dir.path().join("cards.db"));
    let write = |name: &str, change: Value| {
        let mut args = if name == "post_card" { order() } else { json!({"id":1}) };
        args.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
        tool(&hub, 1, name, args)
    };
    // Stored cards and other clients see the field only when it is true.
    assert!(write("post_card", json!({})).unwrap().get("blocking_prod").is_none());
    assert_eq!(write("update_card", json!({"blocking_prod":true})).unwrap()["blocking_prod"], true);
    let kept = write("update_card", json!({"summary":"Check the weekly order again."})).unwrap();
    assert_eq!((&kept["blocking_prod"], &kept["id"]), (&json!(true), &json!(1)));
    human(&hub, "card.toggle_step", json!({"id":1,"index":0})).unwrap();
    assert!(hub.store().card(1).unwrap().fields.blocking_prod);
    assert_eq!(tool(&hub, 1, "list_cards", json!({})).unwrap()["cards"][0]["blocking_prod"], true);
    assert!(write("update_card", json!({"blocking_prod":"soon"})).is_err());
    assert!(write("update_card", json!({"blocking_prod":false})).unwrap().get("blocking_prod").is_none());

    // A whole new post says it again or it is off, as with the other settings.
    assert_eq!(write("post_card", json!({"blocking_prod":true})).unwrap()["blocking_prod"], true);
    assert!(write("post_card", json!({})).unwrap().get("blocking_prod").is_none());
    assert!(write("post_card", json!({"covers":[{"question":1,"reported_at":1}]})).unwrap_err().to_string().contains("cannot set covers"));
}

#[test]
fn nag_bounds_and_post_only_options_are_enforced() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, notes) = agent_hub(&dir.path().join("cards.db"));
    let mut args = order();
    args["reopen"] = json!(true);
    args.as_object_mut().unwrap().remove("external_id");
    assert!(tool(&hub, 1, "post_card", args).is_err());
    let mut args = order();
    args["nag_every_min"] = json!(14);
    assert!(tool(&hub, 1, "post_card", args).is_err());
    tool(&hub, 1, "post_card", order()).unwrap();
    let update = |v| tool(&hub, 1, "update_card", v);
    for bad in [json!(0), json!(-1), json!(14), json!(1441), json!(15.5)] {
        assert!(update(json!({"id":1,"nag_every_min":bad})).is_err());
    }
    assert!(update(json!({"id":1,"reopen":true})).is_err());
    for key in ["last_nagged_at", "pending_alert", "opened_at"] {
        assert!(update(json!({"id":1,key:0})).is_err());
    }
    for min in [15, 1440] {
        assert_eq!(update(json!({"id":1,"nag_every_min":min})).unwrap()["nag_every_min"], min);
    }
    update(json!({"id":1,"nag_every_min":null,"alert":true})).unwrap();
    quiet(&hub, "00:00", "00:00");
    nag_tick(&hub, now_ms()+2*86400000).unwrap();
    assert!(notes.try_recv().is_err());
}

#[tokio::test]
async fn nags_wait_out_quiet_hours_and_snooze_and_survive_reload() {
    const GAP: i64 = 15 * 60_000;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cards.db");
    let (hub, notes) = agent_hub(&path);
    let mut args = order();
    args["nag_every_min"] = json!(15);
    let first = tool(&hub, 1, "post_card", args.clone()).unwrap();
    let start = first["created_at"].as_i64().unwrap();
    assert_eq!(notes.try_recv().unwrap().state_since, start);
    quiet(&hub, "00:00", "00:00");
    nag_tick(&hub, start + GAP - 1).unwrap();
    let due = start + GAP;
    let minute = crate::schedules::cron::minute_of_day(&jiff::tz::TimeZone::system(), due).unwrap();
    let (from, to) = if minute < 720 { ("00:00", "12:00") } else { ("12:00", "00:00") };
    quiet(&hub, from, to);
    nag_tick(&hub, due).unwrap();
    assert!(notes.try_recv().is_err());
    quiet(&hub, "00:00", "00:00");
    nag_tick(&hub, due).unwrap();
    assert_eq!(notes.try_recv().unwrap().state_since, due);
    drop(hub);

    let (hub, notes) = agent_hub(&path);
    assert_eq!(hub.store().card(1).unwrap().last_nagged_at, Some(due));
    tool(&hub, 1, "post_card", args).unwrap();
    nag_tick(&hub, due + 1).unwrap();
    let wake = due + 2 * GAP;
    human(&hub, "card.snooze", json!({"id":1,"snoozed_until":wake})).unwrap();
    nag_tick(&hub, wake - 1).unwrap();
    assert!(notes.try_recv().is_err());
    nag_tick(&hub, wake).unwrap();
    assert_eq!(notes.try_recv().unwrap().state_since, wake);
    nag_tick(&hub, wake + GAP - 1).unwrap();
    assert!(notes.try_recv().is_err());
}

#[tokio::test]
async fn all_closures_stop_nags_even_when_already_due() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, notes) = agent_hub(&dir.path().join("cards.db"));
    quiet(&hub, "00:00", "00:00");
    let mut args = order();
    args["nag_every_min"] = json!(15);
    args["reopen"] = json!(true);
    for action in ["complete", "withdraw", "reject"] {
        let c = tool(&hub, 1, "post_card", args.clone()).unwrap();
        let due = c["last_nagged_at"].as_i64().unwrap() + 900000;
        assert_eq!(notes.try_recv().unwrap().card, Some(CardTarget::One(1)));
        assert_eq!(hub.store().due_card_nags(due).unwrap().len(), 1);
        if action == "withdraw" {
            tool(&hub, 1, "withdraw_card", json!({"id":1,"reason":"Outdated"})).unwrap();
        } else {
            human(&hub, &format!("card.{action}"), json!({"id":1})).unwrap();
        }
        nag_tick(&hub, due).unwrap();
        assert!(notes.try_recv().is_err());
    }
}

fn quiet_now(hub: &Hub) {
    let minute = crate::schedules::cron::minute_of_day(&jiff::tz::TimeZone::system(), now_ms()).unwrap();
    let hour = |offset| format!("{:02}:00", (minute / 60 + offset) % 24);
    quiet(hub, &hour(23), &hour(2));
}

#[tokio::test]
async fn rejection_is_final_and_false_reopen_is_inert() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, notes) = agent_hub(&dir.path().join("cards.db"));
    let mut args = order();
    args["reopen"] = json!(false);
    args["source"] = json!("app:demo");
    app(&hub, "upsert", args.clone()).unwrap();
    args.as_object_mut().unwrap().remove("external_id");
    tool(&hub, 1, "post_card", args).unwrap();
    tool(&hub, 1, "post_card", order()).unwrap();
    tool(&hub, 1, "update_card", json!({"id":3,"reopen":false})).unwrap();
    let closed = human(&hub, "card.reject", json!({"id":3,"reason":"No longer needed"})).unwrap();
    let mut retry = order();
    retry["alert"] = json!(true);
    retry["reopen"] = json!(true);
    let err = tool(&hub, 1, "post_card", retry).unwrap_err();
    assert!(err.to_string().contains("the human rejected this card"));
    assert_eq!(json!(hub.store().card(3).unwrap()), closed);
    assert!(notes.try_recv().is_err());
}

#[test]
fn reminders_do_not_change_revisions_or_lose_claims_to_concurrent_edits() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, notes) = agent_hub(&dir.path().join("cards.db"));
    let mut args = order();
    args["nag_every_min"] = json!(15);
    let first = tool(&hub, 1, "post_card", args).unwrap();
    notes.try_recv().unwrap();
    let mut events = hub.subscribe();
    let due = first["created_at"].as_i64().unwrap() + 900_000;
    let stale = hub.store().due_card_nags(due).unwrap();
    nag_tick(&hub, due).unwrap();
    assert!(notes.try_recv().is_ok());
    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
    assert!(hub.store().claim_card_nags(stale, due + 1).unwrap().is_empty());
    let checked = human(&hub, "card.toggle_step",
        json!({"id":1,"index":0,"updated_at":first["updated_at"]})).unwrap();
    assert_eq!(checked["steps"][0]["done"], true);
    assert_eq!(checked["last_nagged_at"], due);

    let mut edit = hub.store().card(1).unwrap();
    nag_tick(&hub, due + 900_000).unwrap();
    edit.fields.title = "Review the invoice".into();
    edit.save(&hub).unwrap();
    assert_eq!(hub.store().card(1).unwrap().last_nagged_at, Some(due + 900_000));
    let stale = hub.store().due_card_nags(due + 1_800_000).unwrap();
    human(&hub, "card.snooze", json!({"id":1,"snoozed_until":due+3_000_000})).unwrap();
    assert!(hub.store().claim_card_nags(stale, due + 1_800_000).unwrap().is_empty());
}

#[test]
fn adding_or_shortening_an_interval_starts_a_fresh_wait() {
    for prior in [None, Some(120)] {
        let dir = tempfile::tempdir().unwrap();
        let (hub, notes) = agent_hub(&dir.path().join("cards.db"));
        let mut args = order();
        args["external_id"] = json!(format!("demo-{prior:?}"));
        args["nag_every_min"] = json!(prior);
        let mut c = Card {
            id: 0, source: "session:1".into(), status: "open".into(),
            created_at: 1, opened_at: None, updated_at: 1, poster: None,
            withdraw_reason: None, last_nagged_at: prior.map(|_| 1), pending_alert: false,
            post: 1, rewrite: Default::default(), prov: None,
            media_version: 0, covers: vec![], covered_events: vec![], unlisted: None, fields: serde_json::from_value(args).unwrap(),
        };
        assert!(hub.store().save_card(&mut c, None, |_| Ok(())).unwrap().is_empty());
        let now = now_ms();
        let changed = tool(&hub, 1, "update_card", json!({"id":c.id,"nag_every_min":15})).unwrap();
        assert_eq!(changed["opened_at"], 1);
        assert!(changed["last_nagged_at"].as_i64().unwrap() >= now);
        let due = changed["last_nagged_at"].as_i64().unwrap() + 900_000;
        nag_tick(&hub, due - 1).unwrap();
        assert!(notes.try_recv().is_err());
        nag_tick(&hub, due).unwrap();
        assert_eq!(notes.try_recv().unwrap().card, Some(CardTarget::One(c.id)));
    }
}

#[tokio::test]
async fn quiet_openings_defer_once_across_reload_and_cancel_on_close_or_snooze() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cards.db");
    let (hub, notes) = agent_hub(&path);
    quiet_now(&hub);
    for id in 1..=4 {
        let mut args = order();
        args["external_id"] = json!(format!("demo-{id}"));
        args["alert"] = json!(true);
        if id == 2 {
            let mut old: Card = serde_json::from_value(json!({
                "id":0,"source":"session:1","status":"done","created_at":1,"updated_at":1,
                "media_version":0,"external_id":"demo-2","project":"Shop","title":"Past order",
                "summary":"Review the past order."
            })).unwrap();
            assert!(hub.store().save_card(&mut old, None, |_| Ok(())).unwrap().is_empty());
            args["reopen"] = json!(true);
            args["nag_every_min"] = json!(1440);
        }
        let posted = tool(&hub, 1, "post_card", args).unwrap();
        assert_eq!(posted["pending_alert"], true);
        if id == 2 {
            assert_eq!(posted["created_at"], 1);
            assert!(posted["opened_at"].as_i64().unwrap() > 1);
        }
    }
    nag_tick(&hub, now_ms()).unwrap();
    assert!(notes.try_recv().is_err());
    human(&hub, "card.snooze", json!({"id":3,"snoozed_until":now_ms()+60000})).unwrap();
    human(&hub, "card.complete", json!({"id":4})).unwrap();
    for id in [3, 4] {
        assert!(!hub.store().card(id).unwrap().pending_alert);
    }
    drop(hub);
    let (hub, notes) = agent_hub(&path);
    let mut edit = hub.store().card(1).unwrap();
    let now = now_ms();
    nag_tick(&hub, now).unwrap();
    for id in [1, 2] {
        assert_eq!(notes.try_recv().unwrap().card, Some(CardTarget::One(id)));
        assert!(!hub.store().card(id).unwrap().pending_alert);
    }
    edit.fields.title = "Revised order".into();
    edit.save(&hub).unwrap();
    nag_tick(&hub, now + 120_000).unwrap();
    assert!(notes.try_recv().is_err());
}

#[test]
fn a_burst_claims_every_card_but_dispatches_one_summary() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, notes) = agent_hub(&dir.path().join("cards.db"));
    quiet_now(&hub);
    for id in 1..=30 {
        let mut args = order();
        args["external_id"] = json!(format!("demo-{id}"));
        args["nag_every_min"] = json!(15);
        tool(&hub, 1, "post_card", args).unwrap();
    }
    quiet(&hub, "00:00", "00:00");
    let now = now_ms();
    for tick in [now, now + 900_000] {
        nag_tick(&hub, tick).unwrap();
        let note = notes.try_recv().unwrap();
        assert_eq!(note.card, Some(CardTarget::Summary));
        assert_eq!(note.summary, "30 action cards need you");
        assert!(note.body.starts_with("A1, A2, A3"));
        for id in 1..=30 {
            let c = hub.store().card(id).unwrap();
            assert_eq!(c.last_nagged_at, Some(tick));
            assert!(!c.pending_alert);
        }
        nag_tick(&hub, tick + 1).unwrap();
        assert!(notes.try_recv().is_err());
    }
}

#[test]
fn no_sink_leaves_due_cards_unclaimed() {
    let dir = tempfile::tempdir().unwrap();
    let hub = agent_hub_without_sinks(&dir.path().join("cards.db"));
    // Posted in quiet hours, then outside them.
    for id in [1, 2] {
        if id == 1 { quiet_now(&hub) } else { quiet(&hub, "00:00", "00:00") }
        let mut args = order();
        args["external_id"] = json!(id.to_string());
        args["alert"] = json!(true);
        tool(&hub, 1, "post_card", args).unwrap();
    }
    let now = now_ms();
    assert_eq!(hub.store().due_card_nags(now).unwrap().len(), 2);
    nag_tick(&hub, now).unwrap();
    for id in [1, 2] {
        let c = hub.store().card(id).unwrap();
        assert!(c.pending_alert && c.last_nagged_at.is_none());
    }
}

#[test]
fn an_update_keeps_links_from_before_they_were_checked() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _notes) = agent_hub(&dir.path().join("cards.db"));
    tool(&hub, 1, "post_card", order()).unwrap();
    let mut old = hub.store().card(1).unwrap();
    old.fields.links = vec![Link { label: "x".repeat(121), url: "https://shop.example/orders".into() }; 21];
    old.save(&hub).unwrap();

    let update = |args| tool(&hub, 1, "update_card", args);
    let after = update(json!({"id":1,"summary":"Check the monthly order.","est_minutes":5})).unwrap();
    assert_eq!((&after["links"], &after["est_minutes"]), (&json!(old.fields.links), &json!(5)));
    // Links the update brings are checked, also the same ones.
    let error = update(json!({"id":1,"links":old.fields.links})).unwrap_err().to_string();
    assert!(error.contains("invalid link"), "{error}");
    update(json!({"id":1,"links":[{"label":"Order","url":"https://shop.example/orders"}]})).unwrap();
}

#[test]
fn reminder_switch_disables_both_opening_and_repeat_alerts() {
    // Give this test its own environment without changing other tests' settings.
    if std::env::var_os("MUSTER_CARD_REMINDERS").as_deref() != Some(std::ffi::OsStr::new("0")) {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env("MUSTER_CARD_REMINDERS", "0")
            .output().unwrap();
        assert!(output.status.success(), "{output:?}");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (hub, notes) = agent_hub(&dir.path().join("cards.db"));
    let mut args = order();
    args["nag_every_min"] = json!(15);
    tool(&hub, 1, "post_card", args).unwrap();
    nag_tick(&hub, now_ms() + 1_000_000).unwrap();
    assert!(notes.try_recv().is_err());
    assert!(hub.store().card(1).unwrap().last_nagged_at.is_none());
}

#[test]
fn a_step_keeps_its_own_copy_and_links_and_old_steps_still_load() {
    let old: Step = serde_json::from_value(json!({"text":"Check the total","done":true})).unwrap();
    assert_eq!(json!(old), json!({"text":"Check the total","done":true}));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cards.db");
    let (hub, _notes) = agent_hub(&path);
    let mut args = order();
    args["steps"] = json!([
        {"text":"Open the order","links":[{"label":"Order 42","url":"https://shop.example/orders/42"},
            {"label":"Notes","url":"muster://note/7"}]},
        {"text":"Run the export","copy":[{"label":"Command","text":"shop export 42","mono":true},
            {"label":"File name","text":"order-42.csv","hint":"Keep the date"}]},
    ]);
    let first = tool(&hub, 1, "post_card", args.clone()).unwrap();
    assert_eq!(first["post"], 1);
    assert_eq!(first["steps"][0]["links"], args["steps"][0]["links"]);
    assert_eq!(first["steps"][1]["copy"][0]["text"], "shop export 42");
    assert!(first["steps"][0].get("copy").is_none());
    human(&hub, "card.toggle_step", json!({"id":1,"index":1})).unwrap();
    drop(hub);

    // The tick stays with the text, also when a repost changes what the step carries.
    let (hub, _notes) = agent_hub(&path);
    args["steps"][1]["copy"] = json!([{"label":"Command","text":"shop export 42 --csv"}]);
    args["steps"][0]["text"] = json!("Open the order page");
    let again = tool(&hub, 1, "post_card", args).unwrap();
    assert_eq!(again["post"], 2);
    assert_eq!(again["steps"][0]["done"], false);
    assert_eq!(again["steps"][1]["done"], true);
    assert_eq!(again["steps"][1]["copy"][0]["text"], "shop export 42 --csv");
}

#[test]
fn step_copy_and_links_follow_the_cards_own_rules() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _notes) = agent_hub(&dir.path().join("cards.db"));
    let link = |url: &str| json!([{"label":"Order","url":url}]);
    let copy = json!({"label":"Command","text":"shop export"});
    for (field, step_field, bad) in [
        ("links", "links", link("shop.example/orders")),
        ("links", "links", link("https://shop.example@other.example/")),
        ("links", "links", json!([{"label":" ","url":"https://shop.example"}])),
        ("links", "links", json!(vec![json!({"label":"Order","url":"https://shop.example"}); 21])),
        ("copy_blocks", "copy", json!([{"label":"","text":"shop export"}])),
        ("copy_blocks", "copy", json!([{"label":"Command","text":" "}])),
        ("copy_blocks", "copy", json!(vec![copy.clone(); 21])),
    ] {
        let mut card = order();
        card[field] = bad.clone();
        assert!(tool(&hub, 1, "post_card", card).is_err(), "{field}: {bad}");
        let mut card = order();
        card["steps"] = json!([{"text":"Check the total"}, {"text":"Export it", step_field:bad}]);
        let error = tool(&hub, 1, "post_card", card).unwrap_err().to_string();
        assert!(error.contains("step 2"), "{error}");
    }
    let mut card = order();
    card["steps"] = json!([{"text":"Export it","copy":vec![copy; 20],"links":link("https://shop.example")}]);
    tool(&hub, 1, "post_card", card).unwrap();
}

#[test]
fn option_text_becomes_a_title_without_its_links() {
    for (text, title) in [
        ("Add the record", "Add the record"),
        ("Follow [the plan](https://plans.example/a) or [note 7](muster://note/7) today", "Follow the plan or note 7 today"),
        // Not links on a card, so they show as they were written.
        ("Keep [x](y), [ ](https://a.example), [a [b](javascript:1) and [open", "Keep [x](y), [ ](https://a.example), [a [b](javascript:1) and [open"),
        ("Use [é] then [ü](https://a.example)", "Use [é] then ü"),
        ("[", "["), ("", ""),
    ] {
        assert_eq!(link_labels(text), title);
    }
}
