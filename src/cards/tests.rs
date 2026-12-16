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
