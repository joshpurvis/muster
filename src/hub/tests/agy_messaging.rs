//! `antigravity-messaging` (src/agy_switch.rs) through the real injector, agents and replies: the
//! terminal host is a fixture that records every key it is sent, and the store is SQLite.

use super::*;
use crate::agents::{self, Agent, Origin, Outgoing, Prov, Route, Source};
use crate::agy_switch::REFUSAL;
use crate::mcp::{McpState, backend::HubBackend};
use crate::terminal::testing::{Received, serving_host};
use serde_json::{Value, json};

/// Sessions 1 (agent alpha, Antigravity), 2 (agent beta, Claude), 3 (an ordinary Antigravity
/// session) and 4 (agent gamma, Claude), each with a live run on the fixture host.
struct Fx {
    hub: Arc<Hub>,
    input: Arc<Received>,
    st: Arc<McpState<HubBackend>>,
}

impl Fx {
    fn new() -> Self {
        let (host, directory, input) = serving_host("agy-messaging");
        let hub = fixture_with(Some(host.clone()), |store| {
            for _ in 0..2 {
                let info = crate::mcp::guard::test_session(0, None);
                store.insert_session(&StoredSession { info, extra_args: vec![] }).unwrap();
            }
        });
        for (id, kind) in [(1, SessionKind::Antigravity), (2, SessionKind::Claude), (3, SessionKind::Antigravity), (4, SessionKind::Claude)] {
            hub.edit_session_for_test(id, |s| { s.kind = kind; s.state = AgentState::Idle; });
            install_terminal(&hub, &host, id, 1, &directory);
        }
        for (id, name, kind) in [(1, "alpha", "antigravity"), (2, "beta", "claude"), (4, "gamma", "claude")] {
            let a = agents::create(&hub, serde_json::from_value(json!({"name": name, "kind": kind})).unwrap()).unwrap();
            hub.agents.link_session(&hub.store, a.id, Some(id)).unwrap();
        }
        let st = Arc::new(McpState::new(HubBackend(hub.clone())));
        hub.set_mcp(Arc::downgrade(&st));
        Self { hub, input, st }
    }

    fn agent(&self, name: &str) -> Agent {
        self.hub.agents.get(name).unwrap()
    }

    /// Every key the host got for session `id`.
    fn typed(&self, id: SessionId) -> String {
        let inputs = self.input.inputs.lock();
        inputs.iter().filter(|(run, _)| run.id == id).map(|(_, b)| String::from_utf8_lossy(b).into_owned()).collect()
    }

    fn row(&self, id: i64) -> agents::AgentMessage {
        self.hub.store.agent_message(id).unwrap().unwrap()
    }

    /// A message `from` (an agent's name, or `session:<id>`) sent `to`, typed in a minute ago.
    fn asked(&self, from: &str, from_session: SessionId, to: &Agent) -> i64 {
        let route = Route { origin: Origin::Human, hop: 1, reply_to: None };
        let id = self.hub.store.insert_agent_message(&agents::message_record(to, from, Some(from_session), route, "Any news?")).unwrap();
        self.hub.store.set_agent_message_delivered(id, now_ms() - 60_000).unwrap();
        id
    }

    async fn tool(&self, caller: SessionId, name: &str, args: Value) -> (String, bool) {
        let out = crate::mcp::tools::call_tool(&self.st, caller, name, &args).await.unwrap();
        (out.text, out.is_error)
    }

    fn on(&self, on: bool) {
        crate::agy_switch::set(&self.hub, on, true).unwrap();
    }

    /// Empty every queue before the runtime ends: a delivery cancelled by the runtime's shutdown
    /// settles itself and kicks its queue again, which the ending runtime cancels at once
    /// (parked/2026-11-29-feat-antigravity-messaging-switch.md).
    fn settle(&self) {
        for id in 1..=4 {
            crate::inject::clear_queue(&self.hub, id).unwrap();
        }
    }
}

/// Whatever queued it, the injector types no automated prompt into an Antigravity session while
/// the setting is off: `send` refuses one at once, and one already in a queue (here a first
/// prompt saved for the run, which no entry check looks at) is refused to its sender as the queue
/// is kicked, whatever the screen shows. The owner's own prompt still queues.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_injector_never_types_an_automated_prompt_into_antigravity_while_off() {
    let f = Fx::new();
    let hub = &f.hub;
    let chain = Source::Chain(Prov { origin: Origin::Human, hop: 1, msg_id: None });
    let e = crate::inject::send(hub, 3, "go".into(), crate::inject::SendMode::Queue, "session:2".into(), chain).await.unwrap_err();
    assert!(e.to_string().contains(REFUSAL), "{e:#}");
    assert!(crate::inject::send(hub, 3, "the owner's own".into(), crate::inject::SendMode::Queue, "human".into(), Source::Human).await.is_ok());
    // The backstop: a message's prompt put straight in alpha's queue.
    let alpha = f.agent("alpha");
    let m = hub.store.insert_agent_message(&agents::message_record(&alpha, "beta", Some(2),
        Route { origin: Origin::Human, hop: 1, reply_to: None }, "Next step")).unwrap();
    let source = Source::Chain(Prov { origin: Origin::Human, hop: 1, msg_id: Some(m) });
    crate::inject::prepare_initial(hub, 1, hub.pty_generation(1).unwrap(), "[muster msg] Next step".into(), source).unwrap();
    crate::inject::kick_initial(hub, 1);
    assert_eq!(f.row(m).refused.as_deref(), Some(REFUSAL));
    assert!(!crate::inject::holds_message(hub, m));
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(f.typed(1), "", "nothing reached alpha's terminal");
    assert!(!f.typed(3).contains("go"));
    f.settle();
}

/// Turning the setting off takes back what already waits for an Antigravity agent, refused to its
/// sender, so it isn't typed in once the setting is on again. A Claude agent's is left alone and
/// typed in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_it_off_takes_back_what_waits_for_antigravity() {
    let f = Fx::new();
    let hub = &f.hub;
    f.on(true);
    let (beta, alpha, gamma) = (f.agent("beta"), f.agent("alpha"), f.agent("gamma"));
    let prov = hub.agents.send_prov(2);
    let (to_alpha, _) = agents::send_checked(hub, &alpha, "Next step".into(), beta.name.clone(), Some(2), prov, None).await.unwrap();
    assert!(crate::inject::holds_message(hub, to_alpha.msg_id), "it waits (this fixture's screen never shows agy's input box)");
    assert_eq!(f.row(to_alpha.msg_id).refused, None);
    f.on(false);
    assert_eq!(f.row(to_alpha.msg_id).refused.as_deref(), Some(REFUSAL));
    assert!(!crate::inject::holds_message(hub, to_alpha.msg_id));
    // Claude agents are unaffected while it is off.
    let (to_gamma, _) = agents::send_checked(hub, &gamma, "Claude step".into(), beta.name.clone(), Some(2), prov, None).await.unwrap();
    assert_eq!(f.row(to_gamma.msg_id).refused, None);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !f.typed(4).contains("Claude step") {
        assert!(std::time::Instant::now() < deadline, "gamma's prompt was never typed");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    f.on(true);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(f.typed(1), "", "the refused one stays refused");
    f.settle();
}

/// A reply (`reply` with wake=true) to an Antigravity asker, an agent or an ordinary session, is
/// refused while the setting is off, and delivered while it is on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replies_to_antigravity_askers_are_refused_while_off() {
    let f = Fx::new();
    let gamma = f.agent("gamma");
    for on in [false, true] {
        f.on(on);
        for (from, session) in [("alpha", 1), ("session:3", 3)] {
            let ask = f.asked(from, session, &gamma);
            let v = crate::agent_reply::reply(&f.hub, 4, ask, "News".into(), true).await.unwrap();
            let note = v["note"].as_str().unwrap_or("");
            if on {
                assert_eq!(v["status"], "delivered", "{from}: {v}");
            } else {
                assert_eq!(v["status"], "refused", "{from}: {v}");
                assert!(note.contains(REFUSAL), "{from}: {v}");
            }
        }
    }
    f.settle();
}

/// The ledger of blocked work: a reply is about whoever asked, and only one that got there settles
/// a refused one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_to_one_asker_never_settles_the_refused_reply_to_another() {
    let f = Fx::new();
    let gamma = f.agent("gamma");
    let open = || f.hub.store.blocked_events(None, true, 9).unwrap().into_iter().rev()
        .map(|e| (e.tool, e.target.unwrap())).collect::<Vec<_>>();
    let reply = async |from: &str, session: SessionId| {
        let ask = f.asked(from, session, &gamma);
        let (text, error) = f.tool(4, "reply", json!({"msg_id": ask, "text": "News", "wake": true})).await;
        assert!(!error, "{text}");
        serde_json::from_str::<Value>(&text).unwrap()["status"].as_str().unwrap().to_string()
    };
    let refused = |names: &[&str]| names.iter().map(|n| ("reply".to_string(), n.to_string())).collect::<Vec<_>>();
    assert_eq!(reply("alpha", 1).await, "refused");
    assert_eq!(reply("session:3", 3).await, "refused");
    assert_eq!(open(), refused(&["alpha", "session 3"]));
    // Another asker gets its reply.
    assert_eq!(reply("beta", 2).await, "delivered");
    assert_eq!(open(), refused(&["alpha", "session 3"]));
    // One that can't get there is neither a success nor a limit.
    f.on(true);
    f.hub.agents.link_session(&f.hub.store, f.agent("alpha").id, None).unwrap();
    f.hub.set_state_for_test(3, AgentState::Exited);
    assert_eq!(reply("session:3", 3).await, "undelivered");
    assert_eq!(open(), refused(&["alpha", "session 3"]));
    f.hub.agents.link_session(&f.hub.store, f.agent("alpha").id, Some(1)).unwrap();
    assert_eq!(reply("alpha", 1).await, "delivered");
    assert_eq!(open(), refused(&["session 3"]));
    f.settle();
}

/// An asleep Antigravity agent stays asleep for a message while the setting is off: refused before
/// it is woken (nothing is launched), and a panel click doesn't wake it either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_asleep_antigravity_agent_stays_asleep_while_off() {
    let f = Fx::new();
    let hub = &f.hub;
    let alpha = f.agent("alpha");
    hub.set_state_for_test(1, AgentState::Exited);
    hub.agents.set_asleep(&hub.store, alpha.id, Some(now_ms()), hub.pty_generation(1)).unwrap();
    let out = Outgoing { agent: alpha.name.clone(), agent_id: Some(alpha.id), text: "wake up".into(), from: "beta".into(),
        from_session: Some(2), route: Route { origin: Origin::Human, hop: 1, reply_to: None } };
    let e = agents::deliver(hub, out).await.unwrap_err();
    assert!(e.downcast_ref::<agents::Refused>().is_some_and(|r| r.0 == REFUSAL), "{e:#}");
    let (t, err) = f.tool(2, "tell_agent", json!({"agent": "alpha", "text": "wake up", "wake": true})).await;
    assert!(err && t.contains(REFUSAL), "{t}");
    crate::sleep::wake_soon(hub, alpha.id, None, crate::sleep::Cause::Panel);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(f.agent("alpha").asleep_at.is_some(), "still asleep");
    assert!(f.input.spawns.lock().is_empty(), "nothing was launched");
}

/// The setting is kept in the store: off on a fresh database and on one saved before the setting
/// existed, and a value set survives reopening the database (a backend restart).
#[test]
fn the_setting_is_off_by_default_and_survives_a_restart() {
    let dir = std::env::temp_dir().join(format!("muster-agy-switch-{}-{:x}", std::process::id(), rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let open = |name: &str| {
        let store = Store::open(&dir.join(name)).unwrap();
        let cfg = HubConfig { port: 0, client_token: "t".into(), muster_bin: "/bin/true".into(), terminal_host: None, openrouter_key: None };
        Hub::new(cfg, store).unwrap()
    };
    let hub = open("fresh.db");
    assert!(!crate::agy_switch::on(&hub));
    crate::agy_switch::set(&hub, true, true).unwrap();
    drop(hub);
    let hub = open("fresh.db");
    assert!(crate::agy_switch::on(&hub), "kept across a restart");
    crate::agy_switch::set(&hub, false, false).unwrap();
    drop(hub);
    assert!(!crate::agy_switch::on(&open("fresh.db")));
    // Preferences an older backend saved, without the setting: off, the rest kept.
    let store = Store::open(&dir.join("old.db")).unwrap();
    store.save_runtime(UI_PREFS_KEY, &json!({"decorations": false, "cache_warn": true, "auto_reset": false, "revision": 7})).unwrap();
    drop(store);
    let hub = open("old.db");
    assert!(!crate::agy_switch::on(&hub));
    assert!(!hub.ui_prefs().decorations && hub.ui_prefs().revision == 7);
    drop(hub);
    let _ = std::fs::remove_dir_all(&dir);
}
