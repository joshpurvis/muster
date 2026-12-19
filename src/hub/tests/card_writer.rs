//! Exercise the real post, injection queue, reply and publication paths with two agents on
//! the fixture terminal host. Tests advance the card deadlines explicitly, without waiting.
use super::*;
use crate::terminal::testing::serving_host;
use crate::{agent_reply, agents, agy_guard, card_writer as writer, prs, questions};
use serde_json::{Value, json};

struct Fx {
    hub: Arc<Hub>,
    input: Arc<crate::terminal::testing::Received>,
    writer: i64,
    asker: i64,
}

impl Fx {
    fn new() -> Self {
        let (host, directory, input) = serving_host("card-writer");
        let hub = fixture(Some(host.clone()));
        for (sid, kind, name) in [
            (1, SessionKind::Antigravity, "card-writer"),
            (2, SessionKind::Claude, "planner"),
        ] {
            hub.edit_session_for_test(sid, |s| {
                s.kind = kind;
                s.state = AgentState::Idle;
            });
            install_terminal(&hub, &host, sid, 1, &directory);
            let a = agents::create(&hub, serde_json::from_value(json!({"name":name,"kind":kind})).unwrap()).unwrap();
            hub.agents.link_session(&hub.store, a.id, Some(sid)).unwrap();
        }
        let writer = hub.agents.get("card-writer").unwrap().id;
        let asker = hub.agents.get("planner").unwrap().id;
        crate::agy_switch::set(&hub, true, true).unwrap();
        hub.store.save_runtime("card-writer", &"card-writer").unwrap();
        Self { hub, input, writer, asker }
    }

    fn post(&self) -> Value {
        questions::post(&self.hub, 2, facts()).unwrap()
    }
    fn q(&self) -> questions::Question {
        self.hub.store.question(1).unwrap().unwrap()
    }
    fn rows(&self, agent: i64) -> Vec<agents::AgentMessage> {
        self.hub.store.agent_messages(Some(agent), None, 20).unwrap()
    }
    async fn tick(&self, now: i64) {
        writer::step(&self.hub, false, 1, now, false, Default::default()).await
    }
    async fn dispatch(&self) -> i64 {
        self.tick(now_ms()).await;
        self.rows(self.writer)[0].id
    }
    async fn reply(&self, msg: i64, text: &str) {
        self.hub.store.set_agent_message_delivered(msg, now_ms()).unwrap();
        let r = agent_reply::reply(&self.hub, 1, msg, text.into(), true).await.unwrap();
        assert!(r.to_string().contains("returned"), "{r}");
    }
    async fn write(&self, text: &str) {
        let msg = self.dispatch().await;
        self.reply(msg, text).await;
        self.tick(now_ms()).await;
    }
}
impl Drop for Fx {
    fn drop(&mut self) {
        for sid in [1, 2] {
            crate::inject::clear_queue(&self.hub, sid).unwrap();
        }
    }
}
fn facts() -> Value {
    json!({"product":"Bakery","question":"Which bread mix goes into the Friday box?",
        "context":"The bakery packs 4,789 orders each Friday.","example":"A household can choose a rye loaf for Friday.",
        "options":[{"text":"Choose rye","why":"Households asked for more rye."},{"text":"Keep white bread"}],"pick":"a",
        "if_no_answer":"Keep the current bread mix until next Friday.","note_to_self":"Open the private order book and update the bread mix on approval: 9987."})
}
const CARD: &str = "CARD\n{\"question\":\"Which bread should the bakery pack?\",\"pick\":[\"a\"]}\nCHECK: ok";

#[tokio::test]
async fn question_rewrite_preserves_media_and_copies_after_sources_disappear() {
    let f = Fx::new();
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("cover.svg");
    let clip = dir.path().join("clip.webm");
    std::fs::write(&image, "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>").unwrap();
    std::fs::copy("web/dev/checkout.webm", &clip).unwrap();
    let mut post = facts();
    post["options"][0]["pictures"] = json!([{"path": image, "caption":"Rye cover", "focus":{"x":30,"y":40}}]);
    post["options"][1]["video"] = json!({"path":clip,"caption":"White loaf","duration_s":4});
    post["videos"] = json!([{"path":clip,"caption":"Both loaves"}]);
    questions::post(&f.hub, 2, post).unwrap();
    let before = f.q();
    drop(dir);
    f.write(r#"CARD
{"videos":[],"options":[{"pictures":[]},{"video":{"path":"/other.webm"}}]}"#).await;
    let retry = f.q();
    assert_eq!(retry.status, questions::Status::Writing);
    assert_eq!(retry.options, before.options);
    assert_eq!(retry.extra.videos, before.extra.videos);
    f.write(r#"CARD
{"options":[{"text":"Pack rye"},{"text":"Keep white bread"}]}"#).await;
    let after = f.q();
    assert_eq!(after.status, questions::Status::Open);
    assert_eq!(after.options[0].text, "Pack rye");
    assert_eq!(after.options[0].pictures, before.options[0].pictures);
    assert_eq!(after.options[1].video, before.options[1].video);
    assert_eq!(after.extra.videos, before.extra.videos);
    assert_eq!(questions::picture(&f.hub, 1, 0).unwrap()["caption"], "Rye cover");
    for i in 0..2 {
        let ticket = crate::cards::read(&f.hub, "card.video", json!({"kind":"question","id":1,"index":i})).unwrap();
        let key = ticket["url"].as_str().unwrap().rsplit('/').next().unwrap();
        assert_eq!(crate::cards::video(&f.hub, key, None).unwrap().status(), 200);
    }
    assert!(!questions::view(&f.hub, &after, true).to_string().contains(image.to_str().unwrap()));
}

#[tokio::test]
async fn written_question_keeps_original_and_answer_goes_to_asker() {
    let f = Fx::new();
    assert_eq!(f.post()["status"], "writing");
    let mine = questions::tool(&f.hub, 2, "list_questions", json!({"mine":true}))
        .await
        .unwrap();
    assert_eq!(mine["questions"][0]["status"], "writing");
    assert_eq!(
        questions::list(&f.hub, questions::Filter::All, None, None, None, true).unwrap()["total"],
        0
    );
    f.write(CARD).await;
    let q = f.q();
    assert_eq!(q.question, "Which bread should the bakery pack?");
    assert_eq!(q.rewrite.asked_as.unwrap()["question"], facts()["question"]);
    assert_eq!(q.asker.agent_id, Some(f.asker));
    assert!(!f.rows(f.writer)[0].text.as_ref().unwrap().contains("9987"));
    questions::answer_in_tab(&f.hub, 1, vec!["a".into()], "", Default::default(), Duration::ZERO)
        .await
        .unwrap();
    questions::finish(&f.hub, 1).await.unwrap();
    assert!(
        f.rows(f.asker)
            .iter()
            .any(|m| m.text.as_ref().unwrap().contains("9987"))
    );
}

#[tokio::test]
async fn answer_quotes_each_selected_original_in_the_pick_and_the_repeated_question() {
    let f = Fx::new();
    let mut q = facts();
    q["kind"] = json!("pick_several");
    questions::post(&f.hub, 2, q).unwrap();
    f.write(r#"CARD
{"options":[{"text":"Stick with white bread"},{"text":"Switch to rye"}]}"#).await;
    questions::answer_in_tab(&f.hub, 1, vec!["a".into(), "b".into()], "", Default::default(), Duration::ZERO).await.unwrap();
    questions::finish(&f.hub, 1).await.unwrap();
    let rows = f.rows(f.asker);
    let text = rows[0].text.as_deref().unwrap();
    for pair in ["a) Stick with white bread (you wrote: Choose rye)", "b) Switch to rye (you wrote: Keep white bread)"] {
        assert_eq!(text.matches(pair).count(), 2, "{text}");
    }
}

#[tokio::test]
async fn links_in_any_written_field_need_the_exact_target_in_the_public_facts() {
    let f = Fx::new();
    let mut q = facts();
    q["details"] = json!("See https://bakery.example/orders and [menu](muster://agent/baker).");
    q["note_to_self"] = json!("Read https://private.example before changing the order book.");
    questions::post(&f.hub, 2, q).unwrap();
    f.write(r#"CARD
{"options":[{"why":"See [orders](https://bakery.example/order)."},{}],"technical":"Use https://private.example or muster://agent/cook."}"#).await;
    let retry = f.dispatch().await;
    let rows = f.rows(f.writer);
    let note = rows[0].text.as_deref().unwrap();
    for missing in ["https://bakery.example/order", "https://private.example", "muster://agent/cook"] {
        assert!(note.contains(&format!("link {missing} is missing")), "{note}");
    }
    f.reply(retry, r#"CARD
{"context":"Compare [Friday orders](https://bakery.example/orders) with muster://agent/baker."}"#).await;
    f.tick(now_ms()).await;
    assert!(f.q().rewrite.asked_as.is_some());
}

#[tokio::test]
async fn two_structural_failures_publish_fallback_with_reason() {
    let f = Fx::new();
    f.post();
    for _ in 0..2 {
        f.write("CARD\n{\"question\":\"?\"}").await;
    }
    assert!(
        serde_json::to_value(f.q()).unwrap()["rewritten"]["fallback"]
            .as_str()
            .unwrap()
            .contains("question")
    );
    assert_eq!(json!(f.q().question), facts()["question"]);
}

#[tokio::test]
async fn numbers_retry_accepts_an_existing_number_with_different_separators() {
    let f = Fx::new();
    f.post();
    f.write("CARD\n{\"context\":\"The bakery sends out 99 boxes each Friday.\"}")
        .await;
    assert_eq!(f.q().status, questions::Status::Writing);
    f.write("CARD\n{\"context\":\"The bakery sends out 4789 boxes each Friday.\"}")
        .await;
    assert!(f.rows(f.writer)[0].text.as_deref().unwrap().contains("number 99"));
    assert_eq!(f.q().status, questions::Status::Open);
    assert!(f.q().context.contains("4789"));
}

#[tokio::test]
async fn a_private_number_is_not_a_fact() {
    let f = Fx::new();
    f.post();
    for _ in 0..2 {
        f.write("CARD\n{\"example\":\"Imagine packing 9987 boxes on Friday.\"}")
            .await;
    }
    assert!(
        serde_json::to_value(f.q()).unwrap()["rewritten"]["fallback"]
            .as_str()
            .unwrap()
            .contains("9987")
    );
}

async fn sent_back(reply: &str) {
    let f = Fx::new();
    f.post();
    f.write(reply).await;
    assert_eq!(f.q().status, questions::Status::Withdrawn);
    f.tick(now_ms()).await;
    assert!(
        f.rows(f.asker)[0]
            .text
            .as_deref()
            .unwrap()
            .contains(&format!("sent Q1 back: {reply}"))
    );
    assert_eq!(
        questions::list(&f.hub, questions::Filter::All, None, None, None, true).unwrap()["total"],
        0
    );
}
#[tokio::test]
async fn missing_returns_to_asker() {
    sent_back("MISSING: How many orders?").await;
}
#[tokio::test]
async fn not_a_card_only_reaches_asker() {
    sent_back("NOT A CARD: Send the shift a note.").await;
}
#[tokio::test]
async fn split_returns_to_asker() {
    sent_back("SPLIT: Separate bread and delivery.").await;
}

#[tokio::test]
async fn silence_expires_ten_minutes_from_delivery() {
    let f = Fx::new();
    f.post();
    let msg = f.dispatch().await;
    let at = now_ms() + 12 * 60_000;
    f.tick(at - 1).await;
    f.hub.store.set_agent_message_delivered(msg, at).unwrap();
    f.tick(at + 599_999).await;
    assert_eq!(f.q().status, questions::Status::Writing);
    f.tick(at + 600_000).await;
    assert_eq!(f.q().status, questions::Status::Open);
}

#[tokio::test]
async fn queue_expires_at_thirty_minutes() {
    let f = Fx::new();
    f.post();
    f.dispatch().await;
    f.tick(f.q().created_at + 1_800_001).await;
    assert!(
        serde_json::to_value(f.q()).unwrap()["rewritten"]["fallback"]
            .as_str()
            .unwrap()
            .contains("30 minutes")
    );
}

#[tokio::test]
async fn a_late_reply_is_logged_and_cannot_change_a_visible_card() {
    let f = Fx::new();
    f.post();
    let msg = f.dispatch().await;
    f.hub
        .store
        .set_agent_message_delivered(msg, now_ms() - 600_001)
        .unwrap();
    f.tick(now_ms()).await;
    let before = f.q();
    f.reply(msg, CARD).await;
    f.tick(now_ms()).await;
    assert_eq!(f.q(), before);
    assert!(
        f.rows(f.writer)[0]
            .answer
            .as_ref()
            .unwrap()
            .note
            .as_ref()
            .unwrap()
            .contains("Late")
    );
}

#[tokio::test]
async fn hop_nine_card_is_written_at_hop_eight() {
    let f = Fx::new();
    f.hub
        .agents
        .set_prov(
            2,
            Some(agents::Prov {
                origin: agents::Origin::Human,
                hop: 8,
                msg_id: None,
            }),
        )
        .unwrap();
    f.post();
    f.write(CARD).await;
    assert_eq!((f.q().hop, f.rows(f.writer)[0].hop), (9, 8));
    assert!(f.q().rewrite.asked_as.is_some());
}

#[tokio::test]
async fn hop_nine_missing_reaches_the_asker_on_its_original_hop() {
    let f = Fx::new();
    f.hub.agents.set_prov(2, Some(agents::Prov { origin: agents::Origin::Human, hop: 8, msg_id: None })).unwrap();
    f.post();
    f.write("MISSING: Which orders are affected?").await;
    let rows = f.rows(f.asker);
    assert_eq!((f.q().hop, rows[0].hop), (9, 8));
    assert_eq!(rows[0].text.as_deref(), Some("Card-writer sent Q1 back: MISSING: Which orders are affected?"));
    assert!(f.hub.store.agent_message_delivered_at(rows[0].id).unwrap().is_some());
    assert_eq!(f.q().status, questions::Status::Withdrawn);
}

#[tokio::test]
async fn refused_return_publishes_the_original_card() {
    let f = Fx::new();
    f.post();
    f.hub.agents.update(f.hub.store(), f.asker, |a| a.accepts_origins.clear()).unwrap();
    f.write("SPLIT: Ask about each delivery separately.").await;
    let q = f.q();
    assert_eq!(q.status, questions::Status::Open);
    assert!(q.withdrawn.is_none());
    assert_eq!(json!(q.question), facts()["question"]);
    assert_eq!(json!(q.rewrite.rewritten)["fallback"], "card-writer sent it back, and the note couldn't reach the asker");
}

#[tokio::test]
async fn webhook_falls_back_before_dispatch() {
    let f = Fx::new();
    f.hub
        .agents
        .set_prov(
            2,
            Some(agents::Prov {
                origin: agents::Origin::Webhook,
                hop: 1,
                msg_id: None,
            }),
        )
        .unwrap();
    f.post();
    f.tick(now_ms()).await;
    assert_eq!(
        serde_json::to_value(f.q()).unwrap()["rewritten"]["fallback"],
        "posted from a webhook turn"
    );
    assert!(f.rows(f.writer).is_empty());
}

#[tokio::test]
async fn antigravity_messaging_off_falls_back_immediately() {
    let f = Fx::new();
    crate::agy_switch::set(&f.hub, false, true).unwrap();
    f.post();
    f.tick(now_ms()).await;
    assert_eq!(
        serde_json::to_value(f.q()).unwrap()["rewritten"]["fallback"],
        "Antigravity messages are off"
    );
}

#[tokio::test]
async fn resume_resends_only_once_and_restarts_delivery_clock() {
    let f = Fx::new();
    f.post();
    let old = f.dispatch().await;
    writer::step(&f.hub, false, 1, now_ms(), true, Default::default()).await;
    let new = f.dispatch().await;
    assert_ne!(old, new);
    writer::step(&f.hub, false, 1, now_ms(), true, Default::default()).await;
    assert_eq!(f.rows(f.writer).len(), 2);
    f.reply(old, "MISSING: stale").await;
    f.reply(new, CARD).await;
    f.tick(now_ms()).await;
    assert!(f.q().rewrite.asked_as.is_some());
}

#[tokio::test]
async fn off_preserves_the_original_response_and_card_shape() {
    let f = Fx::new();
    f.hub.store.delete_runtime("card-writer").unwrap();
    let response = f.post();
    assert_eq!(response["status"], "open");
    assert!(response["note"].as_str().unwrap().contains("Nothing waits"));
    let v = serde_json::to_value(f.q()).unwrap();
    for key in ["asked_as", "writing", "rewritten"] {
        assert!(v.get(key).is_none());
    }
    assert!(f.rows(f.writer).is_empty());
}

#[tokio::test]
async fn guard_deny_twice_folds_original_guard_problems_into_details() {
    let f = Fx::new();
    f.post();
    let guards = agy_guard::Config {
        cwd: "/tmp".into(),
        guards: vec![agy_guard::Guard {
            matcher: "mcp__muster__post_question".into(),
            command: "echo 'give a reason for the deadline' >&2; exit 2".into(),
            timeout_s: 2,
        }],
        stop: vec![],
    };
    for _ in 0..2 {
        let msg = f.dispatch().await;
        f.reply(msg, CARD).await;
        writer::step(&f.hub, false, 1, now_ms(), false, guards.clone()).await;
    }
    assert_eq!(
        serde_json::to_value(f.q()).unwrap()["rewritten"]["problems"][0],
        "give a reason for the deadline"
    );
}

#[tokio::test]
async fn context_resets_at_ten_deliveries() {
    let f = Fx::new();
    // A stored, resting Antigravity conversation. Each message counts once, at delivery.
    let hub = &f.hub;
    hub.agents
        .update(hub.store(), f.writer, |a| {
            a.resume_id = Some("bread-conversation".into())
        })
        .unwrap();
    hub.agents
        .set_asleep(hub.store(), f.writer, Some(now_ms()), None)
        .unwrap();
    let a = hub.agents.by_id(f.writer).unwrap();
    let held = hub.agents.start_lock.lock().await;
    for i in 1..=10 {
        let m = agents::message_record(&a, "muster", None, agents::outgoing(None), "write question card");
        let src = writer::Source::Card {
            kind: writer::Kind::Question,
            id: i,
            post: 1,
            retry: false,
            resumed: false,
        };
        let id = hub
            .store
            .insert_sourced_message(&m, 0, 200, None, None, Some(&src))
            .unwrap()
            .unwrap();
        hub.store.set_agent_message_delivered(id, now_ms()).unwrap();
        if i == 9 {
            writer::reset_if_due(hub, &a, &held).await.unwrap();
            assert!(hub.agents.by_id(f.writer).unwrap().resume_id.is_some());
        }
    }
    writer::reset_if_due(hub, &a, &held).await.unwrap();
    assert!(hub.agents.by_id(f.writer).unwrap().resume_id.is_none());
    assert_eq!(hub.store.card_jobs(f.writer).unwrap(), 0);
}

#[tokio::test]
async fn queued_eleventh_job_waits_for_a_new_conversation_before_paste() {
    let f = Fx::new();
    let hub = &f.hub;
    hub.agents.update(hub.store(), f.writer, |a| a.resume_id = Some("previous-conversation".into())).unwrap();
    let a = hub.agents.by_id(f.writer).unwrap();
    let message = agents::message_record(&a, "muster", None, agents::outgoing(None), "write PR card");
    let mut tenth = 0;
    for id in 1..=10 {
        let source = writer::Source::Card { kind: writer::Kind::Pr, id, post: 1, retry: false, resumed: false };
        let msg = hub.store.insert_sourced_message(&message, 0, 200, None, None, Some(&source)).unwrap().unwrap();
        if id < 10 { hub.store.set_agent_message_delivered(msg, now_ms()).unwrap(); } else { tenth = msg; }
    }

    // Job eleven enters the real injection queue before the tenth delivery is accounted for.
    hub.set_state_for_test(1, AgentState::Working);
    f.post();
    let queued = f.dispatch().await;
    assert!(crate::inject::waits_message(hub, queued));
    hub.store.set_agent_message_delivered(tenth, now_ms()).unwrap();
    assert_eq!(hub.store.card_jobs(f.writer).unwrap(), 10);
    hub.card_work.notified().await; // consume the post notification
    *f.input.screen.lock() = crate::adapters::tui::testutil::snap(include_str!("../../adapters/fixtures/antigravity_idle_auto.txt"));
    hub.set_state_for_test(1, AgentState::Idle);
    crate::inject::kick_initial(hub, 1);
    // The ready terminal could accept a paste. Injection yields this job to the card worker instead.
    tokio::time::timeout(Duration::from_secs(5), hub.card_work.notified()).await.unwrap();
    assert!(f.input.inputs.lock().is_empty());
    f.tick(now_ms()).await;
    assert!(!crate::inject::holds_message(hub, queued));

    // The fixture host has no stop/launch commands. Supply the resting state from sleep,
    // then observe the saved conversation at the instant the fixture terminal receives the job.
    hub.agents.set_asleep(hub.store(), f.writer, Some(now_ms()), None).unwrap();
    let on_paste = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let observed = on_paste.clone();
    let registry = hub.clone();
    *f.input.on_input.lock() = Some(Box::new(move |data, _| {
        if String::from_utf8_lossy(data).contains("write question card Q1") {
            observed.lock().push(registry.agents.get("card-writer").unwrap().resume_id);
        }
    }));
    f.tick(now_ms()).await;
    assert_eq!(*on_paste.lock(), vec![None]);
    assert_eq!(hub.store.card_jobs(f.writer).unwrap(), 1);
}

#[tokio::test]
async fn context_resets_above_sixty_thousand_tokens() {
    let f = Fx::new();
    let hub = &f.hub;
    hub.agents
        .update(hub.store(), f.writer, |a| {
            a.resume_id = Some("bread-conversation".into())
        })
        .unwrap();
    hub.agents
        .set_asleep(hub.store(), f.writer, Some(now_ms()), None)
        .unwrap();
    let a = hub.agents.by_id(f.writer).unwrap();
    let held = hub.agents.start_lock.lock().await;
    for tokens in [60_000, 60_001] {
        hub.agents
            .record_context(
                a.id,
                agents::ContextSize {
                    session: Some(1),
                    conversation: String::new(),
                    tokens,
                    run: hub.session_run(1),
                    window_size: Some(128_000),
                    observed_at: Some(tokens as i64),
                    api_ms: None,
                },
            )
            .unwrap();
        writer::reset_if_due(hub, &a, &held).await.unwrap();
        assert_eq!(
            hub.agents.by_id(f.writer).unwrap().resume_id.is_some(),
            tokens == 60_000
        );
    }
}

#[tokio::test]
async fn pr_repost_preserves_new_head_and_only_accepts_its_current_job() {
    let f = Fx::new();
    let mut p = json!({"repo":"bakery/notebook","number":12,"head_sha":"a".repeat(40),"summary":"The bakery adds rye to the order form.",
        "who_notices":"Households placing a bread order.","tests":"Placed a rye order in the mock.","undo":"Revert the commit.","after_merge":"Reload the order form."});
    prs::post(&f.hub, 2, p.clone()).unwrap();
    let tick = || writer::step(&f.hub, true, 1, now_ms(), false, Default::default());
    tick().await;
    let old = f.rows(f.writer)[0].id;
    p["head_sha"] = json!("b".repeat(40));
    prs::post(&f.hub, 2, p.clone()).unwrap();
    assert_eq!(prs::list(&f.hub).unwrap()["prs"], json!([]));
    tick().await;
    let msg = f.rows(f.writer)[0].id;
    f.reply(old, "NOT A CARD: stale").await;
    f.reply(msg, "CARD\n{\"summary\":\"Families can now order rye bread online.\"}")
        .await;
    tick().await;
    let result = prs::get(&f.hub, 1).unwrap();
    assert_eq!(result["status"], "waiting");
    assert_eq!(result["poster"]["agent_id"], f.asker);
    assert_eq!(result["head_sha"], p["head_sha"]);
    assert_eq!(result["asked_as"]["summary"], p["summary"]);
    assert_eq!(result["summary"], "Families can now order rye bread online.");
}

#[tokio::test]
async fn added_markdown_target_in_pr_summary_falls_back_after_retry() {
    let f = Fx::new();
    let summary = "Households can add rye to the Friday box.";
    let post = json!({"repo":"bakery/notebook","number":12,"head_sha":"a".repeat(40),"summary":summary,
        "who_notices":"Households placing a bread order.","tests":"Reviewed https://bakery.example/menu.",
        "undo":"Revert the commit.","after_merge":"Reload the order form."});
    prs::post(&f.hub, 2, post).unwrap();
    let tick = || writer::step(&f.hub, true, 1, now_ms(), false, Default::default());
    for _ in 0..2 {
        tick().await;
        let msg = f.rows(f.writer)[0].id;
        f.reply(msg, r#"CARD
{"summary":"Households can order [rye](https://bakery.example/menu?)."}"#).await;
        tick().await;
    }
    let result = prs::get(&f.hub, 1).unwrap();
    assert_eq!(result["summary"], summary);
    assert!(result["rewritten"]["fallback"].as_str().unwrap().contains("link https://bakery.example/menu? is missing"));
}

#[tokio::test]
async fn withdrawing_while_writing_never_publishes_the_card() {
    let f = Fx::new();
    f.post();
    let msg = f.dispatch().await;
    questions::withdraw(&f.hub, 2, 1, "Already settled").unwrap();
    f.reply(msg, CARD).await;
    assert_eq!(f.q().status, questions::Status::Withdrawn);
    assert_eq!(
        questions::list(&f.hub, questions::Filter::All, None, None, None, true).unwrap()["total"],
        0
    );
}

#[tokio::test]
async fn copied_svg_survives_a_move_and_only_the_caption_is_written() {
    let f = Fx::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bread.svg");
    std::fs::write(&path, "<svg xmlns='http://www.w3.org/2000/svg'></svg>").unwrap();
    let mut q = facts();
    q["pictures"] = json!([{"path":path,"side":"after","caption":"Friday order screen"}]);
    questions::post(&f.hub, 2, q).unwrap();
    std::fs::rename(&path, dir.path().join("moved.svg")).unwrap();
    assert!(questions::picture(&f.hub, 1, 0).is_err());
    f.write("CARD\n{\"pictures\":[{\"index\":0,\"caption\":\"Order form after choosing rye\"}]}")
        .await;
    let image = questions::picture(&f.hub, 1, 0).unwrap();
    assert!(image["src"].as_str().unwrap().starts_with("data:image/svg+xml;"));
    assert_eq!(image["caption"], "Order form after choosing rye");
    assert_eq!(f.q().pictures[0].path, path.to_str().unwrap());
}

#[tokio::test]
async fn validation_checks_publication_text_after_cleaning() {
    let f = Fx::new();
    let mut q = facts();
    q["context"] = json!("The bakery has 2 ovens and 4 shelves.");
    questions::post(&f.hub, 2, q).unwrap();
    f.write("CARD\n{\"context\":\"The bakery has 2\\u00004 shelves today.\"}")
        .await;
    assert_eq!(f.q().status, questions::Status::Writing);
    f.dispatch().await;
    assert!(f.rows(f.writer)[0].text.as_deref().unwrap().contains("number 24"));
}

#[tokio::test]
async fn changed_option_order_pick_and_identity_are_all_reported() {
    let f = Fx::new();
    f.post();
    f.write("CARD\n{\"asker\":\"another agent\",\"pick\":\"b\",\"options\":[{\"letter\":\"b\"},{\"letter\":\"a\"}]}")
        .await;
    f.dispatch().await;
    let rows = f.rows(f.writer);
    let text = rows[0].text.as_ref().unwrap();
    for why in ["asker is fixed", "pick letters", "option order"] {
        assert!(text.contains(why), "{text}");
    }
}

#[tokio::test]
async fn exhausted_gemini_quota_publishes_original() {
    let f = Fx::new();
    f.hub
        .store
        .save_runtime(
            crate::antigravity_usage::STATE_KEY,
            &json!({"buckets":{"gemini-5h":{
        "used_percentage":100,"resets_at":now_ms()/1000+100,"observed_at":now_ms()}}}),
        )
        .unwrap();
    f.post();
    f.tick(now_ms()).await;
    assert_eq!(
        serde_json::to_value(f.q()).unwrap()["rewritten"]["fallback"],
        "Gemini is out of quota"
    );
}
