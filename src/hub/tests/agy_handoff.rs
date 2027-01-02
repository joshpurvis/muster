//! An Antigravity agent's self handoff (src/self_handoff.rs) through the real queue and injector:
//! the terminal host is a fixture whose screen, captured agy screens, changes as Muster's keys
//! arrive, and whose state callbacks name conversations the way agy 1.6.4 does (a new id right
//! after `/clear`).

use super::*;
use crate::adapters::tui::testutil::snap;
use crate::agents::{Agent, Origin, Prov};
use crate::terminal::testing::{Received, serving_host};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicUsize};

const STARTUP: &str = include_str!("../../adapters/fixtures/antigravity_startup.txt");
const MENU: &str = include_str!("../../adapters/fixtures/antigravity_slash_menu.txt");
const TYPED: &str = include_str!("../../adapters/fixtures/antigravity_typed_prompt.txt");
const TOKEN: &str = "agy-handoff";
const CLEAR: &str = "\x1b[200~/clear\x1b[201~";
/// Ctrl-U: Muster takes its one line of text back out of agy's box.
const TAKEN_OUT: &str = "\x15";

/// Agent alpha (Antigravity, allowed to start itself fresh) idle in conversation `conv-old` on
/// session 1, run 7, with the `antigravity-messaging` setting on.
struct Fx {
    hub: Arc<Hub>,
    received: Arc<Received>,
    terminal: Arc<PtySession>,
    /// agy answers Enter on `/clear` with a callback naming `conv-new` (off: none comes).
    clears: Arc<AtomicBool>,
    /// How many more Enters on `/clear` agy doesn't react to (its menu stays up).
    deaf: Arc<AtomicUsize>,
    file: PathBuf,
}

impl Fx {
    fn new(name: &str) -> Self {
        let (host, directory, received) = serving_host(name);
        let hub = fixture_with(Some(host.clone()), |_| {});
        // Saved too: a restarted backend reads it (`restarted`).
        hub.store.set_session_kind(1, SessionKind::Antigravity, None).unwrap();
        hub.edit_session_for_test(1, |s| { s.kind = SessionKind::Antigravity; s.state = AgentState::Idle; s.state_since = 0; });
        let terminal = install_terminal(&hub, &host, 1, 7, &directory);
        let a = crate::agents::create(&hub, serde_json::from_value(json!({"name": "alpha", "kind": "antigravity"})).unwrap()).unwrap();
        hub.agents.link_session(&hub.store, a.id, Some(1)).unwrap();
        // As Edit agent saves it, so a restarted backend still has it.
        hub.agents.set_config(&hub.store, &Agent { self_handoff: true, ..a.clone() }, None).unwrap();
        hub.register_hook_for_test(TOKEN, 1);
        crate::agy_switch::set(&hub, true, true).unwrap();
        let file = PathBuf::from(&a.home_dir).join("memory/handoff.md");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "next: ship it\n").unwrap();
        *received.screen.lock() = snap(STARTUP);
        let (clears, deaf) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicUsize::new(0)));
        let f = Self { hub, received, terminal, clears, deaf, file };
        f.script();
        f.says("idle", "conv-old");
        f
    }

    /// The backend restarts (`muster reload`) while the terminal host keeps agy running: another
    /// backend on the same store, which hasn't looked at the left handoff yet (`self_handoff::recover`).
    fn restarted(&self, name: &str) -> Self { self.restarted_after(name, "conv-old") }

    /// The same, agy being in `conversation`.
    fn restarted_after(&self, name: &str, conversation: &str) -> Self {
        use muster_terminal_protocol::TerminalStatus;
        self.hub.stop_for_test();
        let run = RunId { id: 1, generation: 7 };
        let cwd = std::env::temp_dir();
        let status = TerminalStatus { run, pid: Some(1), alive: true, drained: false, has_processes: true, exit_code: None,
            title: None, cols: 80, rows: 24, output_seq: 9, last_output_at: 0, application_cursor: false, log_persisted: true,
            cwd: cwd.clone() };
        self.hub.store.save_terminal(1, &StoredTerminal { host_instance: "input-host".into(), token: TOKEN.into(),
            key_refs: Default::default(), key_fp: None, launch: None, port_base: 20000, pending: false, retired: false,
            spec: SpawnSpec { run, program: "/bin/true".into(), args: vec![], env: BTreeMap::new(), cwd, cols: 80, rows: 24 } }).unwrap();
        let (host, _, received) = crate::terminal::testing::serving_host_with(name, vec![status]);
        *received.screen.lock() = self.received.screen.lock().clone();
        let hub = Hub::new(HubConfig { port: 0, client_token: "fixture".into(), muster_bin: "/bin/true".into(),
            terminal_host: Some(host), openrouter_key: None }, self.hub.store.clone()).unwrap();
        let terminal = hub.pty(1).expect("the run goes on");
        assert_eq!((terminal.generation, hub.session_conversation(1).as_deref()), (7, Some(conversation)));
        let f = Self { hub, received, terminal, clears: self.clears.clone(), deaf: self.deaf.clone(), file: self.file.clone() };
        f.script();
        f
    }

    /// Answer Muster's keys as agy does.
    fn script(&self) {
        let (hub, clears, deaf) = (Arc::downgrade(&self.hub), self.clears.clone(), self.deaf.clone());
        let terminal = Arc::downgrade(&self.terminal);
        *self.received.on_input.lock() = Some(Box::new(move |data, screen| {
            let (Some(hub), Some(terminal)) = (hub.upgrade(), terminal.upgrade()) else { return };
            crate::terminal::testing::note_output(&terminal);
            match data {
                b"\x1b[200~/clear\x1b[201~" => *screen = snap(MENU),
                b"\r" if screen.contains("> /clear") => {
                    if deaf.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() { return }
                    *screen = snap(STARTUP);
                    // A redraw of the old conversation still on its way, then the new one's.
                    let old = hub.session_conversation(1).unwrap();
                    says(&hub, "idle", &old);
                    if clears.load(Ordering::SeqCst) { says(&hub, "idle", "conv-new") }
                }
                b"\r" => {
                    *screen = snap(STARTUP);
                    says(&hub, "working", "conv-new");
                }
                b"\x15" => *screen = snap(STARTUP),
                // Esc ends agy's turn.
                b"\x1b" => {
                    *screen = snap(STARTUP);
                    let now = hub.session_conversation(1).unwrap();
                    says(&hub, "idle", &now);
                }
                _ => *screen = snap(TYPED),
            }
        }));
    }

    fn says(&self, state: &str, conversation: &str) { says(&self.hub, state, conversation) }

    fn agent(&self) -> Agent { self.hub.agents.get("alpha").unwrap() }

    fn ask(&self) -> Result<Value, String> {
        crate::self_handoff::request(&self.hub, 1, self.file.to_str().unwrap()).map_err(|e| format!("{e:#}"))
    }

    fn typed(&self) -> Vec<String> {
        self.received.inputs.lock().iter().map(|(_, d)| String::from_utf8_lossy(d).into_owned()).collect()
    }

    /// The record of how the handoff reached `stage`.
    async fn stage(&self, stage: &str) -> String {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let hit = self.hub.timeline(1, None, 200).into_iter().find(|e| e.data["self_handoff"]["stage"] == stage);
            if let Some(e) = hit { return e.data["text"].as_str().unwrap_or_default().to_string() }
            assert!(std::time::Instant::now() < deadline, "never {stage}; typed {:?}", self.typed());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Ask, and hold agy busy from the moment `/clear` is queued, so it waits there untyped.
    async fn ask_and_leave_clear_waiting(&self) {
        let before = self.agent().self_handoff_at;
        self.ask().unwrap();
        wait_for(|| self.agent().self_handoff_at != before, "the handoff is queued").await;
        self.says("working", "conv-old");
        wait_for(|| self.queued().clear_waiting, "/clear waits").await;
    }

    /// `/clear` is entered and agy doesn't react.
    async fn enter_clear(&self) {
        self.ask().unwrap();
        wait_for(|| self.typed().len() == 2, "/clear entered").await;
        assert_eq!(self.typed(), [CLEAR, "\r"]);
    }

    fn queued(&self) -> crate::inject::HandoffQueued { crate::inject::handoff_queued(&self.hub, 1) }
}

impl Drop for Fx {
    fn drop(&mut self) { self.hub.stop_for_test(); }
}

fn says(hub: &Arc<Hub>, state: &str, conversation: &str) {
    hub.handle_hook(TOKEN, "state", json!({"agent_state": state, "conversation_id": conversation, "session_id": conversation})).unwrap();
}

/// The whole way: `/clear` is typed once the agent rests, the prompt goes only when agy names a new
/// conversation, and it carries the asking turn's origin in a new chain at hop 0. One per 30 minutes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_fresh_clears_an_antigravity_agent_and_sends_its_prompt_into_the_new_conversation() {
    let f = Fx::new("agy-handoff");
    f.says("working", "conv-old");
    f.hub.agents.set_prov(1, Some(Prov { origin: Origin::Schedule, hop: 3, msg_id: Some(9) })).unwrap();
    assert_eq!(f.ask().unwrap()["status"], "waiting");
    assert!(f.ask().unwrap_err().contains("already asked"));
    // Its turn goes on: nothing is typed into it.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(f.typed().is_empty() && f.agent().self_handoff_at.is_none());
    f.says("idle", "conv-old");
    f.stage("done").await;
    let typed = f.typed();
    assert_eq!(typed[..2], [CLEAR.to_string(), "\r".into()], "{typed:?}");
    let prompt = &typed[2];
    assert!(prompt.contains("[muster self-handoff origin=schedule hop=0] You (alpha) asked Muster"), "{prompt}");
    assert!(prompt.contains(f.file.to_str().unwrap()) && prompt.contains("handling scheduled work"), "{prompt}");
    assert_eq!(typed[3..], ["\r".to_string()], "{typed:?}");
    assert_eq!(f.agent().resume_id.as_deref(), Some("conv-new"), "its next start resumes the new conversation");
    let prov = f.hub.agents.prov(1);
    assert_eq!(prov, Some(Prov { origin: Origin::Schedule, hop: 0, msg_id: None }), "still scheduled work");
    // The rate limit is Claude's: one every 30 minutes.
    assert!(f.agent().self_handoff_at.is_some());
    f.says("idle", "conv-new");
    assert!(f.ask().unwrap_err().contains("at most one every 30 minutes"));
}

/// No callback names a new conversation: the prompt is never typed into what may be the old one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_new_conversation_the_prompt_is_taken_back() {
    let f = Fx::new("agy-handoff-unclear");
    f.clears.store(false, Ordering::SeqCst);
    *f.hub.agents.self_handoff.clear_wait.lock() = Some(Duration::from_secs(3));
    f.ask().unwrap();
    let why = f.stage("failed").await;
    assert!(why.contains("Antigravity didn't start a new conversation") && why.contains("taken back"), "{why}");
    assert_eq!(f.typed(), [CLEAR, "\r"]);
    assert_eq!(f.queued(), crate::inject::HandoffQueued::default());
    // The new conversation named late changes nothing: no prompt is left to go.
    f.says("idle", "conv-new");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(f.typed().len(), 2);
}

/// `antigravity-messaging` off: asking is refused with how to turn it on; turned off while the
/// request waits, nothing is typed and no fresh start is used up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_antigravity_messaging_setting_gates_it() {
    let f = Fx::new("agy-handoff-switch");
    crate::agy_switch::set(&f.hub, false, true).unwrap();
    assert_eq!(f.ask().unwrap_err(), crate::agy_switch::REFUSAL);
    assert_eq!(f.stage("refused").await, format!("alpha asked to start fresh; refused: {}", crate::agy_switch::REFUSAL));
    crate::agy_switch::set(&f.hub, true, true).unwrap();
    f.says("working", "conv-old");
    f.ask().unwrap();
    crate::agy_switch::set(&f.hub, false, true).unwrap();
    f.says("idle", "conv-old");
    let why = f.stage("cancelled").await;
    assert!(why.contains(crate::agy_switch::REFUSAL), "{why}");
    assert!(f.typed().is_empty() && f.agent().self_handoff_at.is_none());
}

/// The right taken back, or the run ended, while the request waits: cancelled, nothing typed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revoked_right_or_an_ended_run_cancels_it() {
    let f = Fx::new("agy-handoff-revoked");
    f.says("working", "conv-old");
    f.ask().unwrap();
    f.hub.agents.update(&f.hub.store, f.agent().id, |a| a.self_handoff = false).unwrap();
    f.says("idle", "conv-old");
    assert!(f.stage("cancelled").await.contains("took back its right"));
    assert!(f.typed().is_empty() && f.agent().self_handoff_at.is_none());

    let f = Fx::new("agy-handoff-ended");
    f.says("working", "conv-old");
    f.ask().unwrap();
    crate::terminal::testing::mark_exited(&f.terminal);
    f.stage("cancelled").await;
    assert!(f.typed().is_empty() && f.agent().self_handoff_at.is_none());
}

/// A run that ends after `/clear`, before agy names the new conversation: failed, and the prompt
/// doesn't wait for another run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_ends_after_clear_fails_it() {
    let f = Fx::new("agy-handoff-died");
    f.clears.store(false, Ordering::SeqCst);
    f.ask().unwrap();
    wait_for(|| f.typed().len() == 2, "/clear entered").await;
    crate::terminal::testing::mark_exited(&f.terminal);
    let why = f.stage("failed").await;
    assert!(why.contains("run ended or restarted"), "{why}");
    assert_eq!(f.typed(), [CLEAR, "\r"]);
}

/// Muster doesn't know which conversation agy is in, so it couldn't tell a new one: not typed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_conversation_cancels_it_before_clear() {
    let f = Fx::new("agy-handoff-unknown");
    f.hub.inner.lock().sessions.get_mut(&1).unwrap().conversation = None;
    f.ask().unwrap();
    let why = f.stage("cancelled").await;
    assert!(why.contains("hasn't said which conversation"), "{why}");
    assert!(f.typed().is_empty() && f.agent().self_handoff_at.is_none());
}

async fn wait_for(done: impl Fn() -> bool, what: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// Review findings (2 Jan 2027).

/// Finding 3: the second Enter on a `/clear` that still sits in the box needs what the first one
/// needed. Messaging turned off or the right taken back in between, it is taken back out of the box;
/// the conversation was never cleared, so the rate limit isn't used up (finding 9).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clear_is_not_entered_again_once_its_leave_is_gone() {
    for revoked in [false, true] {
        let f = Fx::new("agy-handoff-again");
        f.deaf.store(9, Ordering::SeqCst);
        f.enter_clear().await;
        if revoked {
            f.hub.agents.update(&f.hub.store, f.agent().id, |a| a.self_handoff = false).unwrap();
        } else {
            crate::agy_switch::set(&f.hub, false, true).unwrap();
        }
        let why = f.stage("cancelled").await;
        assert!(why.contains(if revoked { "the right was taken back" } else { crate::agy_switch::REFUSAL }), "{why}");
        assert_eq!(f.typed(), [CLEAR, "\r", TAKEN_OUT], "revoked {revoked}");
        assert_eq!(f.queued(), crate::inject::HandoffQueued::default());
        assert_eq!(f.agent().self_handoff_at, None);
    }
}

/// With nothing taken back, the second Enter goes and the handoff completes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clear_agy_did_not_take_is_entered_again() {
    let f = Fx::new("agy-handoff-second-enter");
    f.deaf.store(1, Ordering::SeqCst);
    f.ask().unwrap();
    f.stage("done").await;
    let typed = f.typed();
    assert_eq!(typed[..3], [CLEAR.to_string(), "\r".into(), "\r".into()], "{typed:?}");
    assert!(typed[3].contains("[muster self-handoff") && typed.len() == 5, "{typed:?}");
}

/// Finding 6: a callback still unread when Enter goes names another conversation. That change came
/// before `/clear`, so it is the baseline, never the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_conversation_change_still_unread_before_enter_does_not_confirm_the_clear() {
    let f = Fx::new("agy-handoff-pending");
    f.clears.store(false, Ordering::SeqCst);
    *f.hub.agents.self_handoff.clear_wait.lock() = Some(Duration::from_secs(3));
    let directory = std::env::temp_dir().join(format!("muster-agy-pending-{}", paths::random_token()));
    let path = directory.join("hooks.sqlite");
    let run = f.terminal.run();
    f.hub.terminal_records.lock().insert(1, StoredTerminal { host_instance: "input-host".into(), token: TOKEN.into(),
        key_refs: Default::default(), key_fp: None, launch: None, port_base: 20000, pending: false, retired: false,
        spec: SpawnSpec { run, program: "/bin/true".into(), args: vec![], env: BTreeMap::new(), cwd: std::env::temp_dir(), cols: 80, rows: 24 } });
    f.hub.hook_inbox_path.set(path.clone()).unwrap();
    *f.hub.callback_inbox.lock() = Some(crate::hook_inbox::Inbox::open(&path).unwrap());
    f.hub.injection.before_enter.set(|hub, _| {
        let mut inbox = crate::hook_inbox::Inbox::open(hub.hook_inbox_path.get().unwrap()).unwrap();
        inbox.enqueue(TOKEN, "state", br#"{"agent_state":"idle","conversation_id":"conv-other","session_id":"conv-other"}"#).unwrap();
    }).unwrap();
    f.ask().unwrap();
    let why = f.stage("failed").await;
    assert!(why.contains("didn't start a new conversation"), "{why}");
    assert_eq!(f.hub.session_conversation(1).as_deref(), Some("conv-other"), "the unread callback was read");
    assert_eq!(f.typed(), [CLEAR, "\r"], "the prompt never went");
    assert!(f.agent().self_handoff_at.is_some(), "/clear was entered: it counts");
    drop(f);
    std::fs::remove_dir_all(directory).unwrap();
}

/// Finding 7: an interrupting prompt sent after the handoff prompt was released, before it is
/// typed, goes behind it: the new conversation reads its handoff file first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interrupting_prompt_never_overtakes_the_released_prompt() {
    let f = Fx::new("agy-handoff-interrupt");
    crate::inject::spawn_tasks(f.hub.clone());
    f.clears.store(false, Ordering::SeqCst);
    f.enter_clear().await;
    // The new conversation starts with a turn, so the released prompt waits.
    f.says("working", "conv-new");
    wait_for(|| { let q = f.queued(); q.prompt && !q.held && !q.clear_active }, "the prompt is released").await;
    crate::inject::send(&f.hub, 1, "URGENT".into(), crate::inject::SendMode::Interrupt, "human".into(), crate::agents::Source::Human).await.unwrap();
    f.stage("done").await;
    f.says("idle", "conv-new");
    wait_for(|| f.typed().iter().any(|t| t.contains("URGENT")), "the interrupting prompt").await;
    let typed = f.typed();
    let at = |what: &str| typed.iter().position(|t| t.contains(what)).unwrap();
    assert!(at("[muster self-handoff") < at("URGENT"), "{typed:?}");
}

/// Finding 4: a backend restart after `/clear` was entered doesn't confirm anything. With no new
/// conversation named, the prompt is taken back and the human told.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_restart_an_unconfirmed_clear_takes_the_prompt_back() {
    let old = Fx::new("agy-handoff-restart-old");
    old.clears.store(false, Ordering::SeqCst);
    old.enter_clear().await;
    wait_for(|| !old.queued().clear_active, "/clear left the queue").await;
    let f = old.restarted("agy-handoff-restart");
    assert!(f.queued().held, "held until the new conversation is known");
    *f.hub.agents.self_handoff.clear_wait.lock() = Some(Duration::from_secs(2));
    let mut notices = f.hub.subscribe();
    crate::self_handoff::recover(&f.hub);
    let again = f.ask().unwrap_err();
    assert!(again.contains("already asked"), "still the same request: {again}");
    let why = f.stage("failed").await;
    assert!(why.contains("didn't start a new conversation") && why.contains("taken back"), "{why}");
    assert_eq!(f.queued(), crate::inject::HandoffQueued::default());
    f.says("idle", "conv-new");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(f.typed().is_empty(), "{:?}", f.typed());
    assert!(f.agent().self_handoff_at.is_some(), "/clear was entered: it counts");
    let mut told = false;
    while let Ok(event) = notices.try_recv() {
        told |= matches!(event, ServerEvent::Notice { text, .. } if text.contains("fresh start failed"));
    }
    assert!(told);
}

/// Queued by a backend that saved no record (before this one): which conversation was cleared is
/// unknown, so even a changed one confirms nothing. Taken back, with a notice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_prompt_without_a_record_is_taken_back() {
    let old = Fx::new("agy-handoff-legacy-old");
    old.clears.store(false, Ordering::SeqCst);
    old.enter_clear().await;
    wait_for(|| !old.queued().clear_active, "/clear left the queue").await;
    old.hub.stop_for_test();
    let mut saved: Value = old.hub.store.load_runtime("prompt-queues").unwrap().unwrap();
    assert!(saved["1"].as_object_mut().unwrap().remove("handoff").is_some(), "{saved}");
    old.hub.store.save_runtime("prompt-queues", &saved).unwrap();
    let f = old.restarted("agy-handoff-legacy");
    assert!(f.queued().held);
    f.says("idle", "conv-new");
    crate::self_handoff::recover(&f.hub);
    assert!(f.stage("failed").await.contains("can't tell whether the new conversation started"));
    assert_eq!(f.queued(), crate::inject::HandoffQueued::default());
    assert!(f.typed().is_empty());
}

/// The other half: agy named the new conversation while the backend restarted, so the prompt goes,
/// and nothing of it is left for the next restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_restart_a_confirmed_clear_sends_the_prompt() {
    let old = Fx::new("agy-handoff-reload-old");
    old.clears.store(false, Ordering::SeqCst);
    old.enter_clear().await;
    wait_for(|| !old.queued().clear_active, "/clear left the queue").await;
    let f = old.restarted("agy-handoff-reload");
    f.says("idle", "conv-new");
    crate::inject::spawn_tasks(f.hub.clone());
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(f.typed().is_empty(), "held until `recover`: {:?}", f.typed());
    crate::self_handoff::recover(&f.hub);
    f.stage("done").await;
    let typed = f.typed();
    assert!(typed.len() == 2 && typed[0].contains("[muster self-handoff origin=human hop=0]"), "{typed:?}");
    assert!(f.agent().self_handoff_at.is_some());
    let next = f.restarted_after("agy-handoff-reload-next", "conv-new");
    assert!(crate::inject::take_left_handoffs(&next.hub).is_empty());
}

/// A `/clear` a restart found untyped is never typed: cancelled, and not counted (finding 9).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_before_clear_cancels_it_and_gives_the_allowance_back() {
    let old = Fx::new("agy-handoff-early-old");
    let earlier = now_ms() - 2 * crate::self_handoff::MIN_GAP_MS;
    old.hub.agents.set_self_handoff_at(&old.hub.store, old.agent().id, earlier).unwrap();
    old.ask_and_leave_clear_waiting().await;
    let f = old.restarted("agy-handoff-early");
    crate::self_handoff::recover(&f.hub);
    let why = f.stage("cancelled").await;
    assert!(why.contains("restarted before /clear was entered"), "{why}");
    assert_eq!(f.agent().self_handoff_at, Some(earlier));
    f.says("idle", "conv-old");
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(f.typed().is_empty() && f.queued() == crate::inject::HandoffQueued::default());
}

/// Finding 9: taken back while `/clear` waits in the queue, the fresh start didn't happen: the
/// previous time stands again, on disk too, and the agent may ask at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handoff_cancelled_before_clear_does_not_use_the_allowance() {
    let f = Fx::new("agy-handoff-refund");
    let earlier = now_ms() - 2 * crate::self_handoff::MIN_GAP_MS;
    f.hub.agents.set_self_handoff_at(&f.hub.store, f.agent().id, earlier).unwrap();
    f.ask_and_leave_clear_waiting().await;
    let right = |on: bool| f.hub.agents.update(&f.hub.store, f.agent().id, |a| a.self_handoff = on).unwrap();
    right(false);
    assert!(f.stage("cancelled").await.contains("took back its right"));
    assert_eq!(f.agent().self_handoff_at, Some(earlier));
    assert_eq!(f.hub.store.load_agents().unwrap()[0].self_handoff_at, Some(earlier));
    assert!(f.typed().is_empty());
    right(true);
    assert_eq!(f.ask().unwrap()["status"], "waiting");
}
