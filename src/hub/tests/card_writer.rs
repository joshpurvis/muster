//! Exercise the real post, injection queue, reply and publication paths with two agents on
//! the fixture terminal host. Tests advance the card deadlines explicitly, without waiting.
use super::*;
use crate::terminal::testing::serving_host;
use crate::{agent_reply, agents, guards, card_writer as writer, prs, questions};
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
        writer::step(&self.hub, writer::Kind::Question, 1, now, false, Default::default()).await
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
async fn a_card_past_the_hop_limit_is_written_at_the_last_hop() {
    for (origin, max) in [(agents::Origin::Human, 24), (agents::Origin::Lead, 24), (agents::Origin::Schedule, 8)] {
        let f = Fx::new();
        f.hub.agents.update(f.hub.store(), f.writer, |a| a.accepts_origins.push(agents::Origin::Schedule)).unwrap();
        f.hub.agents.set_prov(2, Some(agents::Prov { origin, hop: max, msg_id: None })).unwrap();
        f.post();
        f.write(CARD).await;
        let job = &f.rows(f.writer)[0];
        assert_eq!((f.q().hop, job.origin, job.hop), (max + 1, origin, max));
        assert!(f.q().rewrite.asked_as.is_some());
    }
}

#[tokio::test]
async fn a_card_returned_past_the_hop_limit_reaches_the_asker_on_its_original_hop() {
    let f = Fx::new();
    f.hub.agents.set_prov(2, Some(agents::Prov { origin: agents::Origin::Human, hop: 24, msg_id: None })).unwrap();
    f.post();
    f.write("MISSING: Which orders are affected?").await;
    let rows = f.rows(f.asker);
    assert_eq!((f.q().hop, rows[0].hop), (25, 24));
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
    writer::step(&f.hub, writer::Kind::Question, 1, now_ms(), true, Default::default()).await;
    let new = f.dispatch().await;
    assert_ne!(old, new);
    writer::step(&f.hub, writer::Kind::Question, 1, now_ms(), true, Default::default()).await;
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
    let guards = guards::Config {
        cwd: "/tmp".into(),
        guards: vec![guards::Guard {
            matcher: "mcp__muster__post_question".into(),
            command: "echo 'give a reason for the deadline' >&2; exit 2".into(),
            timeout_s: 2,
        }],
        stop: vec![],
    };
    for _ in 0..2 {
        let msg = f.dispatch().await;
        f.reply(msg, CARD).await;
        writer::step(&f.hub, writer::Kind::Question, 1, now_ms(), false, guards.clone()).await;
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
    let tick = || writer::step(&f.hub, writer::Kind::Pr, 1, now_ms(), false, Default::default());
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
async fn a_pr_title_is_rewritten_and_an_invented_number_in_it_keeps_the_posters() {
    let f = Fx::new();
    let posted = json!({"repo":"bakery/notebook","number":12,"head_sha":"a".repeat(40),"title":"Add rye to the order form",
        "summary":"The bakery adds rye to the order form.","who_notices":"Households placing a bread order.",
        "tests":"Placed a rye order in the mock.","undo":"Revert the commit.","after_merge":"Reload the order form."});
    let tick = || writer::step(&f.hub, writer::Kind::Pr, 1, now_ms(), false, Default::default());
    let answer = async |title: &str| {
        tick().await;
        f.reply(f.rows(f.writer)[0].id, &format!("CARD\n{}", json!({"title":title}))).await;
        tick().await;
        json!(f.hub.store.pr(1).unwrap().unwrap())
    };
    prs::post(&f.hub, 2, posted.clone()).unwrap();
    let card = answer("Order rye bread online").await;
    assert_eq!((&card["status"], &card["title"]), (&json!("waiting"), &json!("Order rye bread online")));
    assert_eq!(card["asked_as"]["title"], posted["title"]);
    // Posted again: the poster's new words wait for the writer. Two refused replies keep them.
    prs::post(&f.hub, 2, posted.clone()).unwrap();
    assert_eq!(answer("Order rye in 45 seconds").await["status"], "writing");
    let card = answer("Order rye in 45 seconds").await;
    assert_eq!((&card["status"], &card["title"]), (&json!("waiting"), &posted["title"]));
    assert!(card["rewritten"]["fallback"].as_str().unwrap().contains("number 45 is missing"), "{card}");
}

#[tokio::test]
async fn added_markdown_target_in_pr_summary_falls_back_after_retry() {
    let f = Fx::new();
    let summary = "Households can add rye to the Friday box.";
    let post = json!({"repo":"bakery/notebook","number":12,"head_sha":"a".repeat(40),"summary":summary,
        "who_notices":"Households placing a bread order.","tests":"Reviewed https://bakery.example/menu.",
        "undo":"Revert the commit.","after_merge":"Reload the order form."});
    prs::post(&f.hub, 2, post).unwrap();
    let tick = || writer::step(&f.hub, writer::Kind::Pr, 1, now_ms(), false, Default::default());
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

// ----- action cards -----

use crate::cards;
use crate::notify::{Note, Sink};

/// A sink that can be off, as phone alerts are before a phone turns them on.
struct Alerts(std::sync::mpsc::Sender<Note>, Arc<std::sync::atomic::AtomicBool>);
impl Sink for Alerts {
    fn active(&self) -> bool {
        self.1.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn send(&self, note: &Note) {
        let _ = self.0.send(note.clone());
    }
}

const KEY_PAGE: &str = "https://bakery.example/settings/keys";
const STAFF_PAGE: &str = "https://bakery.example/staff";

/// What an agent tends to post: the useful parts are buried in the details.
fn chore() -> Value {
    json!({"project":"Bakery","external_id":"oven-key","title":"Rotate the oven API key",
        "summary":"The oven key expires on Friday, so 3 shops can't bake after that.",
        "steps":[{"text":"Make a key (see below)"},{"text":"Store it"}],
        "copy_blocks":[{"label":"Key name","text":"oven-2027"}],
        "links":[{"label":"staff","url":STAFF_PAGE}],
        "details":format!("Create it at {KEY_PAGE} then run `bakery secrets set OVEN_KEY`."),
        "primary_action":{"label":"Done","url":STAFF_PAGE},
        "due_label":"before Friday","est_minutes":4,
        "callback_url":"http://127.0.0.1:9/private-hook",
        "note_to_self":"Restart the oven service: 9987."})
}

fn chore_reply() -> String {
    format!("CARD\n{}\nCHECK: ok", json!({
        "title":"Replace the oven key before Friday",
        "steps":[
            {"text":"Create a new key","done":true,"links":[{"label":"Open the key page","url":KEY_PAGE}],
                "copy":[{"label":"Key name","text":"oven-2027"}]},
            {"text":"Save the key","copy":[{"label":"Command","text":"bakery secrets set OVEN_KEY","mono":true}]},
            {"text":"Tell the shops","links":[{"label":"Staff list","url":STAFF_PAGE}]}],
        "copy_blocks":[], "links":[{"label":"Open the staff list"}],
        "details":"The shops keep baking with the old key until then.",
        "primary_action":{"label":"Key replaced"}
    }))
}

impl Fx {
    fn act(&self, tool: &str, args: Value) -> Value {
        cards::tool(&self.hub, 2, tool, args).unwrap()
    }
    /// The first action card as it is stored.
    fn a(&self) -> Value {
        json!(self.hub.store.card(1).unwrap())
    }
    /// Its steps and their ticks.
    fn ticked(&self) -> Vec<(String, bool)> {
        self.a()["steps"].as_array().unwrap().iter()
            .map(|s| (s["text"].as_str().unwrap().into(), s["done"] == true)).collect()
    }
    async fn a_tick(&self, now: i64) {
        writer::step(&self.hub, writer::Kind::Action, 1, now, false, Default::default()).await
    }
    async fn a_dispatch(&self) -> i64 {
        self.a_tick(now_ms()).await;
        self.rows(self.writer)[0].id
    }
    async fn a_write(&self, text: &str) {
        let msg = self.a_dispatch().await;
        self.reply(msg, text).await;
        self.a_tick(now_ms()).await;
    }
    fn alerts(&self) -> std::sync::mpsc::Receiver<Note> {
        self.alerts_when(Arc::new(true.into()))
    }
    fn alerts_when(&self, on: Arc<std::sync::atomic::AtomicBool>) -> std::sync::mpsc::Receiver<Note> {
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(self.hub.notification_sinks.set(vec![Box::new(Alerts(tx, on))]).is_ok());
        crate::schedules::set_settings(&self.hub, crate::schedules::SettingsChange {
            quiet_start: Some("00:00".into()), quiet_end: Some("00:00".into()), ..Default::default()
        }, true).unwrap();
        rx
    }
}

#[tokio::test]
async fn action_card_is_hidden_until_copy_and_links_move_from_the_details_into_steps() {
    let f = Fx::new();
    let posted = f.act("post_card", chore());
    assert_eq!((&posted["status"], &posted["card"]), (&json!("writing"), &json!("A1")));
    assert!(posted["note"].as_str().unwrap().starts_with("Posted as A1. Card-writer is rewording it."));
    assert!(posted.get("writing").is_none());
    // Only its poster can see it.
    let read = |method: &str, args| cards::read(&f.hub, method, args).unwrap();
    assert_eq!(read("card.list", json!({}))["cards"], json!([]));
    let stub = read("card.get", json!({"id":1}));
    assert_eq!((&stub["status"], stub.get("title")), (&json!("writing"), None));
    assert_eq!(f.act("list_cards", json!({}))["cards"], json!([]));
    assert_eq!(f.act("list_cards", json!({"mine":true}))["cards"][0]["status"], "writing");
    assert!(cards::human(&f.hub, "card.complete", json!({"id":1})).is_err());

    let msg = f.a_dispatch().await;
    let rows = f.rows(f.writer);
    let prompt = rows[0].text.as_deref().unwrap();
    assert!(prompt.starts_with("write action card A1\n"), "{prompt}");
    let facts: Value = serde_json::from_str(prompt.lines().nth(1).unwrap()).unwrap();
    for key in ["title", "summary", "steps", "copy_blocks", "links", "details", "primary_action", "due_label"] {
        assert_eq!(facts[key].is_null(), false, "{key} is missing from {facts}");
    }
    assert_eq!(facts["copy_blocks"], chore()["copy_blocks"]);
    for private in ["9987", "private-hook", "oven-key"] {
        assert!(!prompt.contains(private), "{private} reached card-writer");
    }

    let mut events = f.hub.subscribe();
    f.reply(msg, &chore_reply()).await;
    f.a_tick(now_ms()).await;
    let card = read("card.get", json!({"id":1}));
    assert_eq!(card["status"], "open");
    assert_eq!(card["title"], "Replace the oven key before Friday");
    assert_eq!(card["summary"], chore()["summary"], "a field left out keeps the poster's words");
    assert_eq!(card["steps"][0]["links"][0]["url"], KEY_PAGE);
    assert_eq!(card["steps"][1]["copy"][0]["text"], "bakery secrets set OVEN_KEY");
    assert_eq!(card["steps"].as_array().unwrap().len(), 3);
    assert_eq!(card["steps"][0]["done"], false, "card-writer can't tick a step");
    assert!(card.get("copy_blocks").is_none());
    assert_eq!(card["links"], json!([{"label":"Open the staff list","url":STAFF_PAGE}]));
    assert_eq!(card["primary_action"]["label"], "Key replaced");
    assert_eq!(card["primary_action"]["url"], STAFF_PAGE);
    for key in ["external_id", "callback_url", "due_label", "est_minutes", "note_to_self"] {
        assert_eq!(card[key], chore()[key], "{key}");
    }
    assert_eq!(card["rewritten"]["by"], "card-writer");
    assert_eq!(card["asked_as"]["details"], chore()["details"]);
    assert!(card["asked_as"].get("note_to_self").is_none());
    let mut shown = vec![];
    while let Ok(e) = events.try_recv() {
        if let ServerEvent::CardUpserted(v) = e {
            shown.push(v);
        }
    }
    assert_eq!(shown, [card]);
}

#[tokio::test]
async fn action_card_refuses_new_addresses_numbers_and_settings_then_shows_the_original() {
    let f = Fx::new();
    f.act("post_card", chore());
    let bad = format!("CARD\n{}", json!({
        "steps":[
            {"text":"Create 6 keys","links":[{"label":"Open","url":"https://bakery.example/settings/key"}]},
            {"text":"Save it","copy":[{"label":"Command","text":"curl https://files.example/install"}]}],
        "copy_blocks":[{"label":"Hook","text":"http://127.0.0.1:9/private-hook"}],
        "due_label":"before Monday","callback_url":"http://127.0.0.1:9/other","status":"done",
        "primary_action":{"label":"Done","url":KEY_PAGE}
    }));
    f.a_write(&bad).await;
    assert_eq!(f.a()["status"], "writing");
    let retry = f.a_dispatch().await;
    let rows = f.rows(f.writer);
    let note = rows[0].text.as_deref().unwrap();
    for problem in [
        "due_label is fixed", "callback_url is fixed", "status is fixed", "primary_action's url is fixed",
        "link https://bakery.example/settings/key is missing", "link https://files.example/install is missing",
        "link http://127.0.0.1:9/private-hook is missing", "number 6 is missing",
    ] {
        assert!(note.contains(problem), "{problem}: {note}");
    }
    f.reply(retry, "CARD\n{\"steps\":[{\"text\":\"\"}],\"title\":\"?\"}").await;
    f.a_tick(now_ms()).await;
    let card = f.a();
    assert_eq!(card["status"], "open");
    for key in ["title", "summary", "links", "details"] {
        assert_eq!(card[key], chore()[key], "{key}");
    }
    let why = card["rewritten"]["fallback"].as_str().unwrap();
    assert!(why.contains("title needs") && why.contains("check the steps"), "{why}");
    assert!(card.get("asked_as").is_none());
}

#[tokio::test]
async fn reordered_steps_never_get_another_steps_copy_or_links() {
    let f = Fx::new();
    let mut args = chore();
    let copy = json!([{"label":"Command","text":"bakery secrets set OVEN_KEY","hint":"One line","mono":true}]);
    args["steps"][0]["links"] = json!([{"label":"Key page","url":KEY_PAGE}]);
    args["steps"][1]["copy"] = copy.clone();
    f.act("post_card", args);
    // As many steps as were posted, the other way round. The first brings nothing along.
    f.a_write(&format!("CARD\n{}", json!({"steps":[{"text":"Store it"},
        {"text":"Make a key","copy":copy}]}))).await;
    let steps = &f.a()["steps"];
    assert_eq!(*steps, json!([{"text":"Store it","done":false}, {"text":"Make a key","done":false,"copy":copy}]));
}

#[tokio::test]
async fn action_card_goes_back_to_its_poster() {
    for reply in ["MISSING: Which shops?", "SPLIT: Key and staff list.", "NOT A CARD: Do it yourself."] {
        let f = Fx::new();
        let alerts = f.alerts();
        let mut args = chore();
        args["alert"] = json!(true);
        f.act("post_card", args);
        f.a_write(reply).await;
        let card = f.a();
        assert_eq!(card["status"], "withdrawn");
        assert!(card["withdraw_reason"].as_str().unwrap().starts_with("sent back by card-writer: "));
        assert!(f.rows(f.asker)[0].text.as_deref().unwrap().contains(&format!("sent A1 back: {reply}")));
        assert!(alerts.try_recv().is_err());
        assert!(f.hub.store.writing_cards().unwrap().is_empty());
    }
}

#[tokio::test]
async fn silence_and_webhook_turns_publish_the_original_action_card() {
    let f = Fx::new();
    f.act("post_card", chore());
    let msg = f.a_dispatch().await;
    let at = now_ms();
    f.hub.store.set_agent_message_delivered(msg, at).unwrap();
    f.a_tick(at + 599_999).await;
    assert_eq!(f.a()["status"], "writing");
    f.a_tick(at + 600_000).await;
    assert_eq!((&f.a()["status"], &f.a()["title"]), (&json!("open"), &chore()["title"]));

    let f = Fx::new();
    let webhook = agents::Prov { origin: agents::Origin::Webhook, hop: 1, msg_id: None };
    f.hub.agents.set_prov(2, Some(webhook)).unwrap();
    f.act("post_card", chore());
    f.a_tick(now_ms()).await;
    assert_eq!(f.a()["rewritten"]["fallback"], "posted from a webhook turn");
    assert_eq!(f.a()["status"], "open");
    assert!(f.rows(f.writer).is_empty());
}

#[tokio::test]
async fn withdrawing_or_changing_a_card_in_writing_takes_the_old_job_back() {
    let f = Fx::new();
    f.act("post_card", chore());
    let old = f.a_dispatch().await;
    // The same facts, or a setting card-writer never sees, leave the job alone.
    f.act("post_card", chore());
    f.act("update_card", json!({"id":1,"note_to_self":"Restart both ovens."}));
    assert_eq!(f.a()["post"], 1);
    assert_eq!(f.a_dispatch().await, old);

    let updated = f.act("update_card", json!({"id":1,"summary":"The oven key expires on Thursday."}));
    assert_eq!((&updated["status"], &updated["post"]), (&json!("writing"), &json!(2)));
    assert!(!crate::inject::holds_message(&f.hub, old));
    let new = f.a_dispatch().await;
    assert_ne!(old, new);
    f.reply(old, "NOT A CARD: stale").await;
    f.a_tick(now_ms()).await;
    assert_eq!(f.a()["status"], "writing");

    f.act("withdraw_card", json!({"id":1,"reason":"Already replaced"}));
    assert!(!crate::inject::holds_message(&f.hub, new));
    f.reply(new, &chore_reply()).await;
    let card = f.a();
    assert_eq!((&card["status"], &card["title"]), (&json!("withdrawn"), &chore()["title"]));
    assert!(card.get("writing").is_none());
}

#[tokio::test]
async fn only_new_words_send_an_open_action_card_back_to_writing() {
    let f = Fx::new();
    f.act("post_card", chore());
    f.a_write(&chore_reply()).await;
    cards::human(&f.hub, "card.toggle_step", json!({"id":1,"index":1})).unwrap();
    let written = f.a();

    // The poster repeats itself, then changes a deadline: the written card stays up.
    assert_eq!(f.act("post_card", chore())["updated_at"], written["updated_at"]);
    let due = now_ms() + 3_600_000;
    let kept = f.act("update_card", json!({"id":1,"due_at":due}));
    assert_eq!((&kept["status"], &kept["due_at"]), (&json!("open"), &json!(due)));
    for key in ["title", "steps", "details", "asked_as", "opened_at"] {
        assert_eq!(kept[key], written[key], "{key}");
    }

    // New words start from the poster's own, not card-writer's, and leave the window meanwhile.
    let mut events = f.hub.subscribe();
    f.act("update_card", json!({"id":1,"summary":"The oven key expires on Thursday."}));
    let hidden = std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|e| if let ServerEvent::CardUpserted(v) = e { Some(v) } else { None }).unwrap();
    assert_eq!((&hidden["status"], hidden.get("summary")), (&json!("writing"), None));
    f.a_dispatch().await;
    let rows = f.rows(f.writer);
    let prompt = rows[0].text.as_deref().unwrap();
    assert!(prompt.contains("Make a key (see below)") && prompt.contains("bakery secrets set OVEN_KEY`"), "{prompt}");
    f.a_write(&chore_reply()).await;
    let card = f.a();
    assert_eq!((&card["status"], &card["opened_at"]), (&json!("open"), &written["opened_at"]));
    assert_eq!(card["summary"], "The oven key expires on Thursday.");
    // The human ticked a step the post doesn't have. It is on the card again, still ticked.
    assert_eq!(f.ticked(), [("Create a new key", false), ("Save the key", true), ("Tell the shops", false)]
        .map(|(text, done)| (text.to_owned(), done)));
}

#[tokio::test]
async fn ticks_survive_rewrites_that_change_the_number_and_words_of_the_steps() {
    let f = Fx::new();
    let steps = |texts: &[&str]| format!("CARD\n{}",
        json!({"steps":texts.iter().map(|t| json!({"text":t})).collect::<Vec<_>>()}));
    let tick = |index: usize| cards::human(&f.hub, "card.toggle_step", json!({"id":1,"index":index})).unwrap();
    let done = || f.ticked().into_iter().filter(|s| s.1).map(|s| s.0).collect::<Vec<_>>();
    let summary = |day: &str| json!({"id":1,"summary":format!("The oven key expires on {day}.")});

    // Two posted steps become three.
    f.act("post_card", chore());
    f.a_write(&steps(&["Create a new key", "Save the key", "Tell the shops"])).await;
    tick(1);
    // As many steps in other words, over two updates and a backend restart in the middle.
    f.act("update_card", summary("Monday"));
    f.act("update_card", summary("Tuesday"));
    writer::resume(&f.hub).unwrap();
    f.a_write(&steps(&["Make the key", "Put the key in the vault", "Tell every shop"])).await;
    assert_eq!(done(), ["Put the key in the vault"]);
    // More steps, and only the ticked one keeps its words.
    f.act("update_card", summary("Wednesday"));
    f.a_write(&steps(&["Sign in", "Make a key", "Put the key in the vault", "Call the shops"])).await;
    assert_eq!(done(), ["Put the key in the vault"]);
    // A posted step in the poster's words, which the human saw split up: its place decides.
    f.act("update_card", summary("Thursday"));
    f.a_write(&steps(&["Open the site", "Create it", "Store it", "Ring the shops"])).await;
    assert_eq!(done(), ["Store it"]);

    // New steps from the poster in the same number get no ticks by their place.
    f.act("update_card", json!({"id":1,"steps":[{"text":"Bake"},{"text":"Cool"},{"text":"Slice"},{"text":"Pack"}]}));
    f.a_write(&steps(&["Bake it", "Cool it", "Slice it", "Pack it"])).await;
    assert_eq!(done(), Vec::<String>::new());
    // The poster's own tick, given with new words, holds against what the human saw.
    tick(0);
    f.act("update_card", json!({"id":1,"summary":"The bread is for Friday.",
        "steps":[{"text":"Bake"},{"text":"Cool","done":true},{"text":"Slice"},{"text":"Pack"}]}));
    f.a_write(&steps(&["Bake it", "Cool it", "Slice it", "Pack it"])).await;
    assert_eq!(done(), ["Cool it"]);
}

#[tokio::test]
async fn a_new_deadline_setting_or_tick_leaves_the_job_in_writing_alone() {
    let f = Fx::new();
    f.act("post_card", chore());
    let msg = f.a_dispatch().await;
    let since = f.a()["writing"]["since"].clone();
    let due = now_ms() + 3_600_000;
    for change in [
        json!({"due_at":due}), json!({"due_label":"before Monday"}), json!({"est_minutes":9}),
        json!({"alert":true}), json!({"nag_every_min":30}), json!({"blocking_prod":true}),
        json!({"steps":[{"text":"Make a key (see below)","done":true},{"text":"Store it"}]}),
    ] {
        let mut args = change.clone();
        args["id"] = json!(1);
        let card = f.act("update_card", args);
        assert_eq!((&card["status"], &card["post"]), (&json!("writing"), &json!(1)), "{change}");
        assert_eq!(f.a()["writing"]["since"], since, "{change}");
        assert_eq!(f.a_dispatch().await, msg, "{change}");
        assert!(crate::inject::holds_message(&f.hub, msg), "{change}");
    }
    assert_eq!(f.rows(f.writer).len(), 1);

    f.reply(msg, "CARD\n{\"steps\":[{\"text\":\"Create a key\"},{\"text\":\"Save the key\"}]}").await;
    f.a_tick(now_ms()).await;
    let card = f.a();
    assert_eq!(card["status"], "open");
    assert_eq!((&card["due_at"], &card["due_label"], &card["est_minutes"], &card["nag_every_min"]),
        (&json!(due), &json!("before Monday"), &json!(9), &json!(30)));
    assert_eq!(card["blocking_prod"], true);
    assert_eq!(f.ticked(), [("Create a key".into(), true), ("Save the key".into(), false)]);
    assert_eq!(card["asked_as"]["due_label"], "before Monday");
}

#[tokio::test]
async fn card_writer_never_drops_or_flips_blocking_prod() {
    let flips = |to: bool| format!("CARD\n{}", json!({"title":"Replace the oven key","blocking_prod":to}));
    for on in [true, false] {
        let f = Fx::new();
        let mut args = chore();
        args["blocking_prod"] = json!(on);
        f.act("post_card", args);
        let stored = || f.a().get("blocking_prod").is_some_and(|v| v == true);
        let msg = f.a_dispatch().await;
        assert!(!f.rows(f.writer)[0].text.as_deref().unwrap().contains("blocking_prod"), "a setting says nothing about the task");
        f.reply(msg, &flips(!on)).await;
        f.a_tick(now_ms()).await;
        assert_eq!((&f.a()["status"], stored()), (&json!("writing"), on));
        f.a_write(&chore_reply()).await;
        let card = f.a();
        assert_eq!((&card["title"], stored()), (&json!("Replace the oven key before Friday"), on));

        // New words, then a writer that fails twice: the poster's own card comes back as it was set.
        f.act("update_card", json!({"id":1,"summary":"The oven key expires on Thursday."}));
        assert_eq!(stored(), on);
        for _ in 0..2 { f.a_write(&flips(!on)).await; }
        let card = f.a();
        assert!(card["status"] == "open" && card["rewritten"]["fallback"].as_str().unwrap().contains("blocking_prod is fixed"), "{card}");
        assert_eq!(stored(), on);

        // The poster can change it at any time, without another rewrite.
        f.act("update_card", json!({"id":1,"blocking_prod":!on}));
        assert_eq!((&f.a()["status"], stored()), (&json!("open"), !on));
    }
}

#[tokio::test]
async fn older_links_stay_when_card_writer_leaves_them_alone() {
    let f = Fx::new();
    f.act("post_card", chore());
    let links = json!(vec![json!({"label":"", "url":STAFF_PAGE}); 21]);
    let (.., rearmed) = f.hub.store.update_card(1, |c| {
        let mut raw = json!(c);
        raw["links"] = links.clone();
        *c = serde_json::from_value(raw)?;
        Ok(true)
    }).unwrap();
    assert!(rearmed.is_empty());
    f.act("update_card", json!({"id":1,"summary":"The oven key expires on Thursday."}));
    f.a_write("CARD\n{\"title\":\"Replace the oven key\"}").await;
    let card = f.a();
    assert_eq!((&card["title"], &card["links"]), (&json!("Replace the oven key"), &links));
    assert_eq!(card["rewritten"]["by"], "card-writer");
}

#[tokio::test]
async fn a_guard_that_cannot_run_blocks_card_writers_words() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap().to_owned();
    for (cwd, command, why) in [
        (cwd.clone(), "exit 1", "a card guard failed"),
        (cwd.clone(), "sleep 30", "a card guard timed out"),
        (format!("{cwd}/removed"), "exit 0", "could not start a card guard"),
    ] {
        let f = Fx::new();
        f.act("post_card", chore());
        let guards = guards::Config {
            cwd,
            guards: vec![guards::Guard { matcher: "mcp__muster__post_card".into(), command: command.into(), timeout_s: 1 }],
            stop: vec![],
        };
        for _ in 0..2 {
            assert_eq!(f.a()["status"], "writing");
            let msg = f.a_dispatch().await;
            f.reply(msg, &chore_reply()).await;
            writer::step(&f.hub, writer::Kind::Action, 1, now_ms(), false, guards.clone()).await;
        }
        let card = f.a();
        assert_eq!((&card["status"], &card["title"]), (&json!("open"), &chore()["title"]), "{command}");
        assert!(card["rewritten"]["fallback"].as_str().unwrap().contains(why), "{card}");
        assert!(card["rewritten"]["problems"][0].as_str().unwrap().contains(why), "{card}");
    }
}

#[tokio::test]
async fn ticks_follow_reworded_steps_through_an_update() {
    let f = Fx::new();
    f.act("post_card", chore());
    let words = "CARD\n{\"steps\":[{\"text\":\"Create a key\"},{\"text\":\"Save the key\"}]}";
    f.a_write(words).await;
    cards::human(&f.hub, "card.toggle_step", json!({"id":1,"index":0})).unwrap();
    let mut args = chore();
    args["summary"] = json!("The oven key expires on Thursday.");
    assert_eq!(f.act("post_card", args)["steps"][0]["done"], true);
    f.a_write(words).await;
    let steps = f.a()["steps"].clone();
    assert_eq!((&steps[0]["done"], &steps[1]["done"]), (&json!(true), &json!(false)));

    cards::human(&f.hub, "card.complete", json!({"id":1})).unwrap();
    let mut args = chore();
    args["reopen"] = json!(true);
    let again = f.act("post_card", args);
    assert_eq!((&again["status"], &again["steps"][0]["done"]), (&json!("writing"), &json!(false)));
    assert!(again.get("opened_at").is_none());
    f.a_write(words).await;
    assert_eq!(f.a()["steps"][0]["done"], false);
    assert!(f.a()["opened_at"].as_i64().unwrap() >= again["updated_at"].as_i64().unwrap());
}

#[tokio::test]
async fn the_opening_alert_waits_for_card_writer_and_sounds_once() {
    let f = Fx::new();
    let alerts = f.alerts();
    let mut args = chore();
    args["nag_every_min"] = json!(15);
    f.act("post_card", args);
    let later = now_ms() + 86_400_000;
    assert!(f.hub.store.due_card_nags(later).unwrap().is_empty());
    assert!(alerts.try_recv().is_err());
    f.a_write(&chore_reply()).await;
    let note = alerts.try_recv().unwrap();
    assert_eq!(note.card, Some(crate::notify::CardTarget::One(1)));
    assert!(note.summary.contains("Replace the oven key before Friday"));
    assert!(f.a().get("pending_alert").is_none());
    assert_eq!(f.hub.store.due_card_nags(later).unwrap().len(), 1);

    f.act("update_card", json!({"id":1,"summary":"The oven key expires on Thursday."}));
    f.a_write(&chore_reply()).await;
    assert_eq!(f.a()["status"], "open");
    assert!(alerts.try_recv().is_err(), "the human was told about this card already");
}

#[tokio::test]
async fn the_opening_alert_waits_until_something_can_show_it() {
    let f = Fx::new();
    let on = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let alerts = f.alerts_when(on.clone());
    let mut args = chore();
    args["alert"] = json!(true);
    f.act("post_card", args);
    f.a_write(&chore_reply()).await;
    let card = f.a();
    assert_eq!((&card["status"], &card["pending_alert"]), (&json!("open"), &json!(true)));
    assert!(card.get("last_nagged_at").is_none());
    let now = now_ms();
    cards::nag_tick(&f.hub, now).unwrap();
    assert_eq!(f.a()["pending_alert"], true);
    assert!(alerts.try_recv().is_err());

    on.store(true, std::sync::atomic::Ordering::SeqCst);
    for _ in 0..2 {
        cards::nag_tick(&f.hub, now).unwrap();
    }
    assert!(alerts.try_recv().unwrap().summary.contains("Replace the oven key before Friday"));
    assert!(alerts.try_recv().is_err());
    assert_eq!((f.a().get("pending_alert"), &f.a()["last_nagged_at"]), (None, &json!(now)));
}

#[tokio::test]
async fn app_cards_and_a_writer_that_is_off_skip_card_writer() {
    let f = Fx::new();
    let mut feed = chore();
    feed["source"] = json!("app:bakery");
    let card = cards::app(&f.hub, "upsert", feed.clone()).unwrap();
    assert_eq!((&card["status"], card.get("note")), (&json!("open"), None));
    feed["title"] = json!("Replace the oven key");
    assert_eq!(cards::app(&f.hub, "upsert", feed).unwrap()["status"], "open");
    assert!(f.hub.store.writing_cards().unwrap().is_empty());

    f.hub.store.delete_runtime("card-writer").unwrap();
    let card = f.act("post_card", chore());
    assert_eq!((&card["status"], card.get("note")), (&json!("open"), None));
    for key in ["writing", "asked_as", "rewritten", "prov"] {
        assert!(json!(f.hub.store.card(2).unwrap()).get(key).is_none(), "{key}");
    }
    assert!(f.rows(f.writer).is_empty());
}

#[tokio::test]
async fn a_restart_sends_an_action_job_again_once() {
    let f = Fx::new();
    f.act("post_card", chore());
    let old = f.a_dispatch().await;
    writer::resume(&f.hub).unwrap();
    let new = f.a_dispatch().await;
    assert_ne!(old, new);
    writer::resume(&f.hub).unwrap();
    assert_eq!(f.a_dispatch().await, new);
    f.reply(new, &chore_reply()).await;
    f.a_tick(now_ms()).await;
    assert_eq!(f.a()["title"], "Replace the oven key before Friday");
}

#[tokio::test]
async fn action_guards_see_the_whole_card_and_the_poster_hears_its_own_words() {
    let f = Fx::new();
    f.act("post_card", chore());
    let dir = tempfile::tempdir().unwrap();
    let guards = guards::Config {
        cwd: dir.path().to_str().unwrap().into(),
        guards: vec![guards::Guard {
            matcher: "mcp__muster__post_card".into(),
            command: "cat > seen.json".into(),
            timeout_s: 5,
        }],
        stop: vec![],
    };
    let msg = f.a_dispatch().await;
    f.reply(msg, &chore_reply()).await;
    writer::step(&f.hub, writer::Kind::Action, 1, now_ms(), false, guards).await;
    let seen: Value = serde_json::from_slice(&std::fs::read(dir.path().join("seen.json")).unwrap()).unwrap();
    assert_eq!(seen["tool_input"]["title"], "Replace the oven key before Friday");
    assert_eq!(seen["tool_input"]["note_to_self"], chore()["note_to_self"]);

    cards::human(&f.hub, "card.complete", json!({"id":1})).unwrap();
    for _ in 0..500 {
        if !f.rows(f.asker).is_empty() { break }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let rows = f.rows(f.asker);
    let told = rows[0].text.as_deref().unwrap();
    assert!(told.contains("A1 (Rotate the oven API key) done") && told.contains("9987"), "{told}");
}

#[tokio::test]
async fn sending_a_blocker_back_starts_the_question_again() {
    let f = Fx::new();
    f.post();
    f.write(CARD).await;
    questions::answer_in_tab(&f.hub, 1, vec!["a".into()], "", Default::default(), Duration::from_secs(600)).await.unwrap();
    let stage = || f.q().follow_through.unwrap().stage;
    let report = |by: Value| {
        let mut args = json!({"number":1,"stage":"blocked"});
        args.as_object_mut().unwrap().extend(by.as_object().unwrap().clone());
        questions::tool(&f.hub, 2, "update_question_follow_through", args)
    };

    // Card-writer still has both: the poster may wait for them already.
    f.act("post_card", chore());
    report(json!({"blocked_by_card":1})).await.unwrap();
    f.a_write("MISSING: Which shops?").await;
    assert_eq!(f.a()["status"], "withdrawn");
    assert_eq!(stage(), questions::FollowThroughStage::Pending);

    let mut next = facts();
    next["question"] = json!("Which jam goes into the Friday box?");
    assert_eq!(questions::post(&f.hub, 2, next).unwrap()["status"], "writing");
    report(json!({"blocked_by":2})).await.unwrap();
    writer::step(&f.hub, writer::Kind::Question, 2, now_ms(), false, Default::default()).await;
    let msg = f.rows(f.writer).iter().map(|m| m.id).max().unwrap();
    f.reply(msg, "MISSING: How many jars?").await;
    writer::step(&f.hub, writer::Kind::Question, 2, now_ms(), false, Default::default()).await;
    assert_eq!(f.hub.store.question(2).unwrap().unwrap().status, questions::Status::Withdrawn);
    assert_eq!(stage(), questions::FollowThroughStage::Pending);
}

#[tokio::test]
async fn completing_a_card_names_the_questions_it_held_up_to_each_agent_once() {
    for (action, status, held) in [("card.complete", "done", vec![1, 2]), ("card.reject", "rejected", vec![1]), ("card.complete", "done", vec![])] {
        let f = Fx::new();
        f.hub.store.save_runtime("card-writer", &"off").unwrap();
        // Q1 is the poster's own, Q2 another agent's.
        for (sid, n) in [(2, 1), (1, 2)] {
            let mut q = facts();
            q["question"] = json!(format!("Which bread goes into Friday box number {n}?"));
            questions::post(&f.hub, sid, q).unwrap();
            questions::answer_in_tab(&f.hub, n, vec!["a".into()], "", Default::default(), Duration::from_secs(600)).await.unwrap();
        }
        let id = f.act("post_card", chore())["id"].as_i64().unwrap();
        for n in &held {
            questions::tool(&f.hub, 2, "update_question_follow_through", json!({"number":n,"stage":"blocked","blocked_by_card":id})).await.unwrap();
        }
        cards::human(&f.hub, action, json!({"id":id})).unwrap();
        let outcome = format!("The human marked A{id} ");
        let sent = |agent| f.rows(agent).into_iter().filter_map(|m| m.text).filter(|t| t.contains(&outcome)).collect::<Vec<_>>();
        let others = usize::from(held.contains(&2));
        for _ in 0..300 {
            if sent(f.asker).len() == 1 && sent(f.writer).len() == others { break }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Long enough for a second message to show up, if one were on its way.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let (poster, other) = (sent(f.asker), sent(f.writer));
        assert_eq!((poster.len(), other.len()), (1, others), "{poster:?} {other:?}");
        assert!(poster[0].contains(status) && poster[0].contains(chore()["title"].as_str().unwrap()));
        let names = held.iter().map(|n| format!("Q{n}")).collect::<Vec<_>>().join(", ");
        match held.len() {
            0 => assert!(!poster[0].contains("waiting for"), "{}", poster[0]),
            1 => assert!(poster[0].contains(&format!("{names} was waiting for A{id}")), "{}", poster[0]),
            _ => assert!(poster[0].contains(&format!("{names} were waiting for A{id}")), "{}", poster[0]),
        }
        if let Some(text) = other.first() {
            assert!(text.contains(&format!("Q2 was waiting for A{id}")) && !text.contains("Q1"), "{text}");
            assert!(!text.contains(chore()["title"].as_str().unwrap()), "only the poster gets the card's words: {text}");
        }
    }
}

#[tokio::test]
async fn the_steps_an_option_opens_a_card_with_stay_the_posters_own() {
    let f = Fx::new();
    let mut post = facts();
    post["options"][0]["action_steps"] = json!([{"text":"Order 5,113 bags",
        "links":[{"label":"Mill","url":"https://mill.example/rye"}],"copy":[{"label":"Code","text":"RYE-77120"}]}]);
    post["options"][0]["action_blocking_prod"] = json!(true);
    questions::post(&f.hub, 2, post).unwrap();
    let before = f.q().options;
    let dir = tempfile::tempdir().unwrap();
    let guards = guards::Config {
        cwd: dir.path().to_str().unwrap().into(),
        guards: vec![guards::Guard { matcher: "mcp__muster__post_question".into(), command: "cat > seen.json".into(), timeout_s: 5 }],
        stop: vec![],
    };

    let msg = f.dispatch().await;
    let sent = f.rows(f.writer)[0].text.clone().unwrap();
    for hidden in ["action_", "5,113", "mill.example", "RYE-77120"] {
        assert!(!sent.contains(hidden), "{hidden}: {sent}");
    }
    f.reply(msg, r#"CARD
{"options":[{"text":"Pack rye","action_steps":[{"text":"Do nothing"}]},{"text":"Keep white bread","action_blocking_prod":false}]}"#).await;
    f.tick(now_ms()).await;
    let q = f.q();
    assert_eq!((q.status, &q.options), (questions::Status::Writing, &before));
    let msg = f.dispatch().await;
    let retry = f.rows(f.writer)[0].text.clone().unwrap();
    assert!(retry.contains("option 0: action_steps is fixed by the post") && retry.contains("option 1: action_blocking_prod is fixed by the post"), "{retry}");
    f.reply(msg, r#"CARD
{"options":[{"text":"Pack rye"},{"text":"Keep white bread"}]}"#).await;
    writer::step(&f.hub, writer::Kind::Question, 1, now_ms(), false, guards).await;

    // The numbers and links in the steps were never the writer's to get wrong.
    let q = f.q();
    assert!(q.status == questions::Status::Open && json!(q)["rewritten"]["by"] == "card-writer", "{:?}", q.rewrite);
    assert_eq!(q.options[0].text, "Pack rye");
    for (now, was) in q.options.iter().zip(&before) {
        assert_eq!((&now.action_steps, now.action_blocking_prod), (&was.action_steps, was.action_blocking_prod));
    }
    let seen: Value = serde_json::from_slice(&std::fs::read(dir.path().join("seen.json")).unwrap()).unwrap();
    assert_eq!(seen["tool_input"]["options"][0]["action_steps"], json!(before[0].action_steps), "guards read the whole post");

    // The answer opens the card at once: the human has read the question already.
    let answered = questions::answer_in_tab(&f.hub, 1, vec!["a".into()], "", Default::default(), Duration::from_secs(600)).await.unwrap();
    let card = f.a();
    assert_eq!((&card["id"], &card["status"], &card["title"]), (&answered["action_card_id"], &json!("open"), &json!("Q1: Pack rye")));
    assert!(card["blocking_prod"] == true && card["steps"] == json!(before[0].action_steps) && card.get("writing").is_none(), "{card}");
    assert_eq!(card["source"], format!("agent:{}", f.asker));

    // Its poster gives it new words, and the human takes the answer back before they are written.
    f.act("update_card", json!({"id":1,"summary":"The mill needs the order by Thursday."}));
    f.a_tick(now_ms()).await;
    let job = f.rows(f.writer)[0].id;
    assert!(f.a()["status"] == "writing" && f.hub.store.agent_message(job).unwrap().unwrap().refused.is_none());
    questions::undo(&f.hub, 1, None).unwrap();
    assert!(f.a()["status"] == "withdrawn" && f.a().get("writing").is_none(), "{}", f.a());
}

#[tokio::test]
async fn guards_read_the_steps_of_a_question_card_writer_gives_up_on() {
    for answered in [true, false] {
        let f = Fx::new();
        let mut post = facts();
        post["options"][0]["action_steps"] = json!([{"text":"Order 5,113 bags"}]);
        post["options"][0]["action_blocking_prod"] = json!(true);
        questions::post(&f.hub, 2, post.clone()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let config = || guards::Config {
            cwd: dir.path().to_str().unwrap().into(),
            guards: vec![guards::Guard { matcher: "mcp__muster__post_question".into(), timeout_s: 5,
                command: "cat > seen.json; if grep -q '5,113' seen.json; then echo 'Say how many bags fit.' >&2; exit 2; fi".into() }],
            stop: vec![],
        };
        if answered {
            for _ in 0..2 {
                let msg = f.dispatch().await;
                f.reply(msg, "CARD\n{\"question\":\"?\"}").await;
                writer::step(&f.hub, writer::Kind::Question, 1, now_ms(), false, config()).await;
            }
        } else {
            // Card-writer never got to it.
            writer::step(&f.hub, writer::Kind::Question, 1, now_ms() + 60 * 60_000, false, config()).await;
        }
        let q = f.q();
        let mark = json!(q)["rewritten"].clone();
        assert_eq!(q.status, questions::Status::Open);
        assert!(mark["fallback"].is_string() && mark["problems"].to_string().contains("how many bags fit"), "{mark}");
        let seen: Value = serde_json::from_slice(&std::fs::read(dir.path().join("seen.json")).unwrap()).unwrap();
        let (first, second) = (&seen["tool_input"]["options"][0], &seen["tool_input"]["options"][1]);
        assert_eq!((&first["action_steps"], &first["action_blocking_prod"]), (&json!(q.options[0].action_steps), &json!(true)));
        assert!(second.get("action_steps").is_none() && second.get("action_blocking_prod").is_none(), "{second}");
        assert_eq!(seen["tool_input"]["note_to_self"], post["note_to_self"]);
    }
}

// ----- the ledger of blocked work (src/blocked.rs) -----

const BOUNCE: i64 = 2 * 3_600_000;

impl Fx {
    /// (target, reason, is it open) of every returned card, oldest first.
    fn returned(&self) -> Vec<(String, String, bool)> {
        let mut all = self.hub.store.blocked_events(Some(crate::blocked::Kind::CardBounced), false, 99).unwrap();
        all.reverse();
        assert!(all.iter().all(|e| e.agent_id == Some(self.asker) && e.session_id == Some(2) && e.agent_name.as_deref() == Some("planner")
            && e.source == "card-writer"), "{all:?}");
        all.into_iter().map(|e| (e.target.clone().unwrap(), e.reason.clone(), e.open())).collect()
    }
    fn blocked_card(&self) -> Option<Value> {
        self.hub.store.cards(Some(cards::WATCHDOG), None, None, None, 1).unwrap().pop().map(|c| json!(c))
    }
    fn check_blocked(&self, later: i64) {
        crate::blocked::check_blocked_watchdogs(&self.hub, now_ms() + later).unwrap();
    }
    /// Card-writer's answer to the newest question.
    async fn write_question(&self, id: i64, text: &str) {
        let tick = || writer::step(&self.hub, writer::Kind::Question, id, now_ms(), false, Default::default());
        tick().await;
        let msg = self.rows(self.writer).iter().map(|m| m.id).max().unwrap();
        self.reply(msg, text).await;
        tick().await;
    }
}

#[tokio::test]
async fn a_returned_question_opens_the_blocked_work_card_after_two_hours_and_a_new_one_settles_it() {
    let f = Fx::new();
    f.post();
    f.write_question(1, "MISSING: How many orders?").await;
    assert_eq!(f.returned(), [("Q1".into(), "MISSING: How many orders?".into(), true)]);
    f.check_blocked(BOUNCE - 60_000);
    assert_eq!(f.blocked_card(), None, "the asker may still be at it");
    f.check_blocked(BOUNCE + 60_000);
    let card = f.blocked_card().unwrap();
    assert_eq!((&card["status"], &card["covered_events"]), (&json!("open"), &json!([1])));
    let summary = card["summary"].as_str().unwrap();
    assert!(summary.contains("planner: card-writer sent Q1 back") && summary.contains("How many orders?"), "{summary}");

    // Posted again: nothing is settled until it gets through.
    let mut again = facts();
    again["question"] = json!("Which jam goes into the Friday box?");
    questions::post(&f.hub, 2, again).unwrap();
    assert!(f.returned()[0].2);
    f.write_question(2, "SPLIT: Jam and bread are two questions.").await;
    assert_eq!(f.returned().iter().map(|r| r.2).collect::<Vec<_>>(), [true, true]);
    let mut again = facts();
    again["question"] = json!("Which rye goes into the Friday box?");
    questions::post(&f.hub, 2, again).unwrap();
    f.write_question(3, CARD).await;
    assert_eq!(f.returned().iter().map(|r| r.2).collect::<Vec<_>>(), [false, false]);
    assert_eq!(f.blocked_card().unwrap()["status"], "withdrawn");
}

#[tokio::test]
async fn every_kind_of_returned_card_is_kept_until_its_poster_gets_through_or_gives_it_up() {
    let f = Fx::new();
    let pr = json!({"repo":"Bakery/notebook","number":12,"head_sha":"a".repeat(40),"summary":"The bakery adds rye to the order form.",
        "who_notices":"Households placing a bread order.","tests":"Placed a rye order in the mock.","undo":"Revert the commit.","after_merge":"Reload the order form."});
    let write_pr = async |id: i64, text: &str| {
        let tick = || writer::step(&f.hub, writer::Kind::Pr, id, now_ms(), false, Default::default());
        tick().await;
        let msg = f.rows(f.writer).iter().map(|m| m.id).max().unwrap();
        f.reply(msg, text).await;
        tick().await;
    };
    prs::post(&f.hub, 2, pr.clone()).unwrap();
    write_pr(1, "NOT A CARD: Merge it yourself.").await;
    f.act("post_card", chore());
    f.a_write("SPLIT: Key and staff list.").await;
    f.post();
    f.write_question(1, "MISSING: How many orders?").await;
    let open = || f.returned().into_iter().filter(|r| r.2).map(|r| r.0).collect::<Vec<_>>();
    assert_eq!(open(), ["Bakery/notebook#12", "A1", "Q1"]);
    f.check_blocked(BOUNCE + 60_000);
    let card = f.blocked_card().unwrap();
    assert_eq!(card["title"], "Blocked work · 3 items stopped");
    assert!(card["summary"].as_str().unwrap().contains("sent P1 (Bakery/notebook#12) back"), "{card}");
    assert_eq!(card["copy_blocks"].as_array().unwrap().len(), 1, "one agent, one message");

    // Its poster withdraws what it no longer wants, though the card is closed already.
    questions::withdraw(&f.hub, 2, 1, "Answered elsewhere").unwrap();
    assert_eq!(open(), ["Bakery/notebook#12", "A1"]);
    assert!(questions::withdraw(&f.hub, 2, 1, "Answered elsewhere").unwrap_err().to_string().contains("already"));
    assert!(cards::tool(&f.hub, 1, "withdraw_card", json!({"id":1,"reason":"Not mine"})).is_err());
    assert_eq!(f.act("withdraw_card", json!({"id":1,"reason":"Done another way"}))["status"], "withdrawn");
    assert_eq!(open(), ["Bakery/notebook#12"]);
    // Shown in the poster's own words after a failed rewrite is getting through too.
    prs::post(&f.hub, 2, pr).unwrap();
    write_pr(2, "nonsense").await;
    assert_eq!(open(), ["Bakery/notebook#12"], "card-writer gets another try");
    write_pr(2, "nonsense").await;
    assert!(prs::get(&f.hub, 2).unwrap()["rewritten"]["fallback"].is_string());
    assert_eq!(open(), Vec::<String>::new());
    assert_eq!(f.blocked_card().unwrap()["status"], "withdrawn");
}

#[tokio::test]
async fn a_returned_pull_request_can_be_given_up() {
    let f = Fx::new();
    prs::post(&f.hub, 2, json!({"repo":"bakery/notebook","number":12,"head_sha":"a".repeat(40),"summary":"The bakery adds rye to the order form.",
        "who_notices":"Households placing a bread order.","tests":"Placed a rye order in the mock.","undo":"Revert the commit.","after_merge":"Reload the order form."})).unwrap();
    let tick = || writer::step(&f.hub, writer::Kind::Pr, 1, now_ms(), false, Default::default());
    tick().await;
    f.reply(f.rows(f.writer)[0].id, "NOT A CARD: Merge it yourself.").await;
    tick().await;
    let give_up = |sid| prs::withdraw(&f.hub, sid, "Bakery/Notebook", 12, "Merged another way");
    assert!(give_up(1).unwrap_err().to_string().contains("no card for"), "not the poster");
    assert!(f.returned()[0].2);
    assert_eq!(give_up(2).unwrap()["status"], "withdrawn");
    assert!(!f.returned()[0].2);
    assert!(give_up(2).is_err());
}
