//! Idle agent resets: one test per line of the rule, at the sweep (the verdict's own lines are
//! src/relay.rs's tests). The fixture has no terminal host, so its agents rest asleep: a running
//! agent's restart is the same start the cold-answer rule uses (its tests in src/questions.rs).

use super::*;
use crate::agents::{NewAgent, Source};

const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;

/// Session 1 Claude, 2 Codex and 3 Antigravity, all in channel 1.
fn fixture() -> Arc<Hub> {
    fixture_on(crate::store::Store::open_memory().unwrap())
}

fn fixture_on(store: crate::store::Store) -> Arc<Hub> {
    let ws = store.insert_workspace("repo", "/w/repo", false, 0).unwrap();
    let mut ch = crate::mcp::guard::test_channel(0);
    ch.workspace_id = ws;
    store.insert_channel(&ch).unwrap();
    for kind in [SessionKind::Claude, SessionKind::Codex, SessionKind::Antigravity] {
        let mut info = crate::mcp::guard::test_session(0, None);
        info.kind = kind;
        store.insert_session(&crate::store::StoredSession { info, extra_args: vec![] }).unwrap();
    }
    backend(store)
}

/// A backend on `store`, as one starts.
fn backend(store: crate::store::Store) -> Arc<Hub> {
    let cfg = crate::hub::HubConfig {
        port: 0,
        client_token: "t".into(),
        muster_bin: std::path::PathBuf::from("/bin/true"),
        terminal_host: None,
        openrouter_key: None,
    };
    Hub::new(cfg, store).unwrap()
}

fn turn_on(hub: &Hub, on: bool) {
    hub.set_ui_prefs(UiPrefsChange { auto_reset: Some(on), ..Default::default() }).unwrap();
}

/// Agent `name` of `kind` on session `sid`, asleep in conversation "conv-old", its last turn
/// `idle` before `now`, its 60-minute cache gone once that is over an hour, with `tokens`
/// reported for that conversation (None: never reported).
fn resting(hub: &Arc<Hub>, name: &str, kind: SessionKind, sid: SessionId, tokens: Option<u64>, idle: i64, now: i64) -> Agent {
    let a = crate::agents::create(hub, NewAgent {
        working_location: None, account_profile: None, provider: None, name: name.into(), kind: Some(kind),
        model: None, effort: None, persona: None, accepts: None, permissions: None, autostart: false, sleep_after_min: None,
    })
    .unwrap();
    hub.agents().link_session(hub.store(), a.id, Some(sid)).unwrap();
    hub.agents().update(hub.store(), a.id, |b| b.resume_id = Some("conv-old".into())).unwrap();
    hub.agents().set_asleep(hub.store(), a.id, Some(now - idle), None).unwrap();
    if let Some(t) = tokens {
        hub.agents().note_context(a.id, "conv-old", t, 1, 1.0).unwrap();
    }
    hub.edit_session_for_test(sid, |i| {
        i.state = AgentState::Exited;
        i.state_since = now - idle;
        i.last_turn_at = Some(now - idle);
        i.cache_cold_at = Some(now - idle + 60 * MIN);
    });
    hub.agents().by_id(a.id).unwrap()
}

fn claude(hub: &Arc<Hub>, tokens: Option<u64>, idle: i64, now: i64) -> Agent {
    resting(hub, "alpha", SessionKind::Claude, 1, tokens, idle, now)
}

/// An Antigravity agent on session 3. Its size comes as its tab's usage report does.
fn agy(hub: &Arc<Hub>, tokens: Option<u64>, idle: i64, now: i64) -> Agent {
    let a = resting(hub, "gamma", SessionKind::Antigravity, 3, None, idle, now);
    if let Some(t) = tokens {
        agy_size(hub, &a, "conv-old", t, now - idle);
    }
    a
}

/// Session 3's report at `at`: `tokens` in `conversation`.
fn agy_size(hub: &Hub, a: &Agent, conversation: &str, tokens: u64, at: i64) {
    hub.agents().record_context(a.id, crate::agents::ContextSize {
        conversation: conversation.into(), session: Some(3), tokens, run: hub.session_run(3),
        window_size: Some(1_048_576), observed_at: Some(at), api_ms: None,
    }).unwrap();
}

fn resume_of(hub: &Hub, a: &Agent) -> Option<String> {
    hub.agents().by_id(a.id).unwrap().resume_id
}

/// Sweep once at `now`: whether `a` was reset (and, when it was, that its conversation is gone).
async fn reset(hub: &Arc<Hub>, a: &Agent, now: i64) -> bool {
    let done = sweep(hub, now).await;
    let hit = done.iter().any(|r| r.agent == a.name);
    assert_eq!(resume_of(hub, a).is_none(), hit, "{done:?}");
    hit
}

#[tokio::test]
async fn cold_resets_from_100k() {
    let now = now_ms();
    let hub = fixture();
    turn_on(&hub, true);
    let a = claude(&hub, Some(99_999), 3 * HOUR, now);
    assert!(!reset(&hub, &a, now).await);
    hub.agents().note_context(a.id, "conv-old", 100_000, 1, 2.0).unwrap();
    assert!(reset(&hub, &a, now).await);
}

#[tokio::test]
async fn warm_resets_from_200k_after_the_grace() {
    let now = now_ms();
    let hub = fixture();
    turn_on(&hub, true);
    // 20 minutes idle: the 60-minute cache is still warm.
    let a = claude(&hub, Some(199_999), 20 * MIN, now);
    assert!(!reset(&hub, &a, now).await);
    hub.agents().note_context(a.id, "conv-old", 200_000, 1, 2.0).unwrap();
    // Within the grace after its last turn: kept, then reset once it has passed.
    let early = now - 20 * MIN + crate::cache::FRESH_WARM_AFTER_MS - MIN;
    assert!(!reset(&hub, &a, early).await);
    assert!(reset(&hub, &a, now).await);
}

#[tokio::test]
async fn the_humans_prompt_in_the_last_24_hours_keeps_it() {
    let now = now_ms();
    let hub = fixture();
    turn_on(&hub, true);
    let a = claude(&hub, Some(216_003), 3 * HOUR, now);
    hub.agents().on_delivered(1, Source::Human, now - 23 * HOUR).unwrap();
    assert!(!reset(&hub, &a, now).await);
    // A day and more ago no longer counts.
    hub.agents().on_delivered(1, Source::Human, now - 25 * HOUR).unwrap();
    assert!(reset(&hub, &a, now).await);
}

#[tokio::test]
async fn a_message_on_its_way_keeps_it() {
    let now = now_ms();
    let hub = fixture();
    turn_on(&hub, true);
    let a = claude(&hub, Some(216_003), 3 * HOUR, now);
    let on_its_way = crate::sleep::delivering(&hub, a.id);
    assert!(!reset(&hub, &a, now).await);
    drop(on_its_way);
    assert!(reset(&hub, &a, now).await);
}

#[tokio::test]
async fn a_codex_agent_and_an_unknown_size_are_kept() {
    let now = now_ms();
    let hub = fixture();
    turn_on(&hub, true);
    let codex = resting(&hub, "beta", SessionKind::Codex, 2, Some(500_000), 3 * HOUR, now);
    let unknown = claude(&hub, None, 3 * HOUR, now);
    assert!(sweep(&hub, now).await.is_empty());
    assert_eq!(resume_of(&hub, &codex).as_deref(), Some("conv-old"));
    assert_eq!(resume_of(&hub, &unknown).as_deref(), Some("conv-old"));
    // A size reported for another conversation is unknown for this one.
    hub.agents().note_context(unknown.id, "conv-other", 500_000, 1, 2.0).unwrap();
    assert!(!reset(&hub, &unknown, now).await);
}

#[tokio::test]
async fn with_the_setting_off_nothing_is_reset() {
    let now = now_ms();
    let hub = fixture();
    assert!(!hub.ui_prefs().auto_reset, "off by default");
    let a = claude(&hub, Some(216_003), 3 * HOUR, now);
    assert!(!reset(&hub, &a, now).await);
    turn_on(&hub, true);
    turn_on(&hub, false);
    assert!(!reset(&hub, &a, now).await);
}

#[tokio::test]
async fn a_full_daily_cap_keeps_it_and_records_nothing() {
    let now = now_ms();
    let hub = fixture();
    turn_on(&hub, true);
    let a = claude(&hub, Some(216_003), 3 * HOUR, now);
    let route = Route { origin: Origin::Human, hop: 0, reply_to: None };
    for _ in 0..crate::mcp::guard::AGENT_DAILY_PROMPT_CAP {
        hub.store().insert_agent_message(&agents::message_record(&a, "lead", None, route, "x")).unwrap();
    }
    let before = hub.store().count_agent_messages_since(a.id, 0).unwrap();
    assert!(!reset(&hub, &a, now).await);
    // Swept again and again, it adds no refused rows to the log.
    assert!(!reset(&hub, &a, now).await);
    assert_eq!(hub.store().count_agent_messages_since(a.id, 0).unwrap(), before);
}

#[tokio::test]
async fn a_reset_leaves_a_note_and_a_log_line_once() {
    let now = now_ms();
    let hub = fixture();
    turn_on(&hub, true);
    claude(&hub, Some(182_400), 10 * HOUR, now);
    let mut rx = hub.subscribe();
    let done = sweep(&hub, now).await;
    let why = "the old one was cold and large, about 182k tokens and idle 10 h";
    assert_eq!(done.len(), 1, "{done:?}");
    assert_eq!((done[0].why.as_str(), done[0].stopped), (why, false));
    // The note: a quiet message from Muster, the first thing the new conversation reads.
    let m = hub.store().agent_message(done[0].note.expect("a note")).unwrap().unwrap();
    assert!(m.quiet && m.from == FROM && m.origin == Origin::Human && m.hop == 0, "{m:?}");
    assert_eq!(m.text.as_deref(), Some(format!("Muster started you in a new conversation while you were idle, because {why}. \
        Read your memory/ notes first, before anything else.").as_str()));
    // The log line in its tab.
    let ev = loop {
        if let crate::hub::ServerEvent::Event(e) = rx.recv().await.unwrap()
            && e.data.get("auto_reset").is_some()
        {
            break e;
        }
    };
    assert_eq!(ev.session_id, Some(1));
    assert_eq!(ev.data["text"], format!("Idle agent reset: alpha is asleep, and its next start is a new conversation, \
        because {why}. Whatever wakes it starts the new one; its memory/ notes are kept."));
    assert_eq!(ev.data["auto_reset"]["size_k"], 182);
    // The stopped run's clock is gone with its conversation: a wake isn't announced as costly.
    let info = hub.session(1).unwrap();
    assert_eq!((info.last_turn_at, info.cache_cold_at), (None, None));
    // Its next sweep finds nothing to do: the new conversation's size is unknown until reported.
    assert!(sweep(&hub, now + HOUR).await.is_empty());
}

#[tokio::test]
async fn a_full_quiet_inbox_keeps_it() {
    let now = now_ms();
    let hub = fixture();
    turn_on(&hub, true);
    let a = claude(&hub, Some(216_003), 3 * HOUR, now);
    let route = Route { origin: Origin::Human, hop: 0, reply_to: None };
    for _ in 0..crate::quiet::WAITING_MAX {
        let mut m = agents::message_record(&a, "lead", None, route, "x");
        m.quiet = true;
        hub.store().insert_agent_message(&m).unwrap();
    }
    assert!(!reset(&hub, &a, now).await);
}

#[tokio::test]
async fn a_running_agent_is_kept_in_a_turn_and_when_not_asleep() {
    let now = now_ms();
    let hub = fixture();
    turn_on(&hub, true);
    let a = claude(&hub, Some(216_003), 3 * HOUR, now);
    // Awake, in a turn (this fixture has no live run): never touched.
    hub.agents().set_asleep(hub.store(), a.id, None, None).unwrap();
    hub.edit_session_for_test(1, |i| i.state = AgentState::Working);
    assert!(!reset(&hub, &a, now).await);
}

#[tokio::test]
async fn an_asleep_antigravity_agent_resets_on_the_same_lines() {
    let now = now_ms();
    // Cold: 100k and over.
    let hub = fixture();
    turn_on(&hub, true);
    let a = agy(&hub, Some(99_999), 3 * HOUR, now);
    assert!(!reset(&hub, &a, now).await);
    agy_size(&hub, &a, "conv-old", 100_000, now - 3 * HOUR);
    assert!(reset(&hub, &a, now).await);
    // Warm: 200k and over, once it has rested 15 minutes.
    let hub = fixture();
    turn_on(&hub, true);
    let a = agy(&hub, Some(199_999), 20 * MIN, now);
    assert!(!reset(&hub, &a, now).await);
    agy_size(&hub, &a, "conv-old", 200_000, now - 20 * MIN);
    assert!(!reset(&hub, &a, now - 6 * MIN).await, "14 minutes after its last turn");
    assert!(reset(&hub, &a, now).await);
}

#[tokio::test]
async fn a_running_antigravity_agent_is_kept_even_idle() {
    let now = now_ms();
    let (host, dir, _input) = crate::terminal::testing::serving_host("agy-reset-awake");
    let hub = fixture();
    turn_on(&hub, true);
    let a = agy(&hub, Some(500_000), 3 * HOUR, now);
    hub.agents().set_asleep(hub.store(), a.id, None, None).unwrap();
    hub.install_terminal_for_test(3, crate::terminal::testing::live(&host, 3, 1, &dir));
    for state in [AgentState::Idle, AgentState::Working] {
        hub.edit_session_for_test(3, |i| i.state = state);
        assert!(!reset(&hub, &a, now).await, "{state:?}");
    }
    assert_eq!(hub.agents().by_id(a.id).unwrap().asleep_at, None, "nor put to sleep for it");
}

#[tokio::test]
async fn the_humans_prompt_and_a_message_on_its_way_keep_an_antigravity_agent() {
    let now = now_ms();
    let hub = fixture();
    turn_on(&hub, true);
    let a = agy(&hub, Some(216_003), 3 * HOUR, now);
    hub.agents().on_delivered(3, Source::Human, now - 23 * HOUR).unwrap();
    assert!(!reset(&hub, &a, now).await);
    hub.agents().on_delivered(3, Source::Human, now - 25 * HOUR).unwrap();
    let on_its_way = crate::sleep::delivering(&hub, a.id);
    assert!(!reset(&hub, &a, now).await);
    drop(on_its_way);
    assert!(reset(&hub, &a, now).await);
}

/// Never another conversation's size, nor one from before its last turns.
#[tokio::test]
async fn an_antigravity_size_that_is_unknown_stale_or_anothers_keeps_it() {
    let now = now_ms();
    let idle = 3 * HOUR;
    let hub = fixture();
    turn_on(&hub, true);
    let a = agy(&hub, None, idle, now);
    assert!(!reset(&hub, &a, now).await, "never reported");
    agy_size(&hub, &a, "conv-other", 500_000, now - idle);
    assert!(!reset(&hub, &a, now).await, "another conversation's, from the same run");
    agy_size(&hub, &a, "conv-old", 500_000, now - idle - HOUR);
    assert!(!reset(&hub, &a, now).await, "an hour before its last turn");
    agy_size(&hub, &a, "conv-old", 500_000, now - idle);
    assert!(reset(&hub, &a, now).await);
}

/// Antigravity takes no quiet messages: a reset there leaves no note and needs no room for one, and
/// everything else is as for Claude: the log line, the notice, the forgotten conversation and clock.
#[tokio::test]
async fn an_antigravity_reset_is_logged_without_a_note() {
    let now = now_ms();
    let hub = fixture();
    turn_on(&hub, true);
    assert!(!hub.ui_prefs().antigravity_messaging, "nothing is typed or sent, so the setting plays no part");
    let a = agy(&hub, Some(182_400), 10 * HOUR, now);
    // What keeps a Claude agent, which couldn't take its note: a full quiet inbox and daily cap.
    let route = Route { origin: Origin::Human, hop: 0, reply_to: None };
    for n in 0..crate::mcp::guard::AGENT_DAILY_PROMPT_CAP {
        let mut m = agents::message_record(&a, "lead", None, route, "x");
        m.quiet = n < crate::quiet::WAITING_MAX;
        hub.store().insert_agent_message(&m).unwrap();
    }
    let messages = hub.store().count_agent_messages_since(a.id, 0).unwrap();
    let mut rx = hub.subscribe();
    let done = sweep(&hub, now).await;
    let why = "the old one was cold and large, about 182k tokens and idle 10 h";
    assert_eq!(done, [Reset { agent: "gamma".into(), why: why.into(), stopped: false, note: None }]);
    assert_eq!(hub.store().count_agent_messages_since(a.id, 0).unwrap(), messages, "no message, no refused one either");
    let text = format!("Idle agent reset: gamma is asleep, and its next start is a new conversation, because {why}. \
        Whatever wakes it starts the new one; its memory/ notes are kept.");
    let (mut event, mut notice) = (None, None);
    while event.is_none() || notice.is_none() {
        match rx.recv().await.unwrap() {
            crate::hub::ServerEvent::Event(e) if e.data.get("auto_reset").is_some() => event = Some(e),
            crate::hub::ServerEvent::Notice { text, .. } => notice = Some(text),
            _ => {}
        }
    }
    let event = event.unwrap();
    assert_eq!((event.session_id, event.data["text"].as_str()), (Some(3), Some(text.as_str())));
    assert_eq!(event.data["auto_reset"]["note_msg"], serde_json::Value::Null);
    assert_eq!(event.data["auto_reset"]["size_k"], 182);
    assert_eq!(notice.as_deref(), Some(text.as_str()));
    let after = hub.agents().by_id(a.id).unwrap();
    assert_eq!((after.resume_id, after.asleep_at), (None, Some(now - 10 * HOUR)), "asleep, in no conversation");
    let info = hub.session(3).unwrap();
    assert_eq!((info.last_turn_at, info.cache_cold_at), (None, None));
    assert!(sweep(&hub, now + HOUR).await.is_empty());
}

/// Review finding 2: `/clear` changes the conversation but neither the session nor its run, so a size
/// that names no conversation (an older helper's) may be the one before it. `agent context` still
/// shows it; a reset never acts on it.
#[tokio::test]
async fn an_antigravity_size_without_its_conversation_never_resets() {
    let now = now_ms();
    let hub = fixture();
    turn_on(&hub, true);
    let a = agy(&hub, None, 3 * HOUR, now);
    agy_size(&hub, &a, "", 500_000, now - 3 * HOUR);
    hub.agents().update(hub.store(), a.id, |b| b.resume_id = Some("conv-new".into())).unwrap();
    let b = hub.agents().by_id(a.id).unwrap();
    assert_eq!(hub.agents().context_size(&b, hub.session_run(3)), Some(500_000), "the same session and run");
    assert!(sweep(&hub, now).await.is_empty());
    assert_eq!(resume_of(&hub, &a).as_deref(), Some("conv-new"));
}

/// Review finding 8: started in a repository, agy doesn't get its home's AGENTS.md, which says to
/// read memory/, and a reset leaves it no note: it keeps its conversation. Claude's persona goes along.
#[tokio::test]
async fn an_antigravity_agent_in_a_repository_is_kept() {
    use crate::agents::WorkingLocation;
    let now = now_ms();
    let hub = fixture();
    turn_on(&hub, true);
    let a = agy(&hub, Some(500_000), 3 * HOUR, now);
    let works_in = |id: i64, place: WorkingLocation| hub.agents().update(hub.store(), id, |b| b.working_location = place.clone()).unwrap();
    for place in [WorkingLocation::Main { workspace_id: 1 }, WorkingLocation::Worktree { workspace_id: 1 }] {
        works_in(a.id, place);
        assert!(!reset(&hub, &a, now).await);
    }
    let c = claude(&hub, Some(500_000), 3 * HOUR, now);
    works_in(c.id, WorkingLocation::Main { workspace_id: 1 });
    assert!(reset(&hub, &c, now).await);
    works_in(a.id, WorkingLocation::Home);
    assert!(reset(&hub, &a, now).await);
}

/// Its size outlives the run that reported it: a backend restart while it sleeps, and a wake that
/// failed (the session is on another run then).
#[tokio::test]
async fn an_asleep_antigravity_agents_size_survives_a_backend_restart() {
    let now = now_ms();
    let dir = std::env::temp_dir().join(format!("muster-agy-reset-{}", crate::paths::random_token()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("muster.sqlite");
    let hub = fixture_on(crate::store::Store::open(&db).unwrap());
    let a = agy(&hub, Some(216_003), 3 * HOUR, now);
    hub.set_generation_for_test(3, 41);
    agy_size(&hub, &a, "conv-old", 216_003, now - 3 * HOUR);
    hub.store().update_session(&hub.session(3).unwrap()).unwrap();
    drop(hub);
    let hub = backend(crate::store::Store::open(&db).unwrap());
    turn_on(&hub, true);
    assert_ne!(hub.session_run(3), Some(41), "the run that reported it is gone");
    let back = hub.agents().by_id(a.id).unwrap();
    assert_eq!((back.resume_id.as_deref(), back.asleep_at), (Some("conv-old"), Some(now - 3 * HOUR)));
    assert_eq!(hub.agents().context_size(&back, hub.session_run(3)), Some(216_003));
    assert!(reset(&hub, &a, now).await);
    // The conversation it starts next is another: the old size never counts for it.
    hub.agents().update(hub.store(), a.id, |b| b.resume_id = Some("conv-new".into())).unwrap();
    assert_eq!(hub.agents().context_size(&hub.agents().by_id(a.id).unwrap(), hub.session_run(3)), None);
    drop(hub);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_rule_lines_are_named_constants() {
    assert_eq!((crate::cache::FRESH_ANSWER_MIN_TOKENS, crate::cache::FRESH_WARM_MIN_TOKENS), (100_000, 200_000));
    assert_eq!(crate::cache::FRESH_WARM_AFTER_MS, 15 * MIN);
    assert_eq!(SWEEP_EVERY, Duration::from_secs(300));
}
