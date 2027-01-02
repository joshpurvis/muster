//! An Antigravity agent's self handoff (src/self_handoff.rs) through the real queue and injector:
//! the terminal host is a fixture whose screen, captured agy screens, changes as Muster's keys
//! arrive, and whose state callbacks name conversations the way agy 1.6.4 does (a new id right
//! after `/clear`).

use super::*;
use crate::adapters::tui::testutil::snap;
use crate::agents::{Agent, Origin, Prov};
use crate::terminal::testing::{Received, serving_host};
use serde_json::{Value, json};
use std::sync::atomic::AtomicBool;

const STARTUP: &str = include_str!("../../adapters/fixtures/antigravity_startup.txt");
const MENU: &str = include_str!("../../adapters/fixtures/antigravity_slash_menu.txt");
const TYPED: &str = include_str!("../../adapters/fixtures/antigravity_typed_prompt.txt");
const TOKEN: &str = "agy-handoff";
const CLEAR: &str = "\x1b[200~/clear\x1b[201~";

/// Agent alpha (Antigravity, allowed to start itself fresh) idle in conversation `conv-old` on
/// session 1, run 7, with the `antigravity-messaging` setting on.
struct Fx {
    hub: Arc<Hub>,
    received: Arc<Received>,
    terminal: Arc<PtySession>,
    /// agy answers Enter on `/clear` with a callback naming `conv-new` (off: none comes).
    clears: Arc<AtomicBool>,
    file: PathBuf,
}

impl Fx {
    fn new(name: &str) -> Self {
        let (host, directory, received) = serving_host(name);
        let hub = fixture_with(Some(host.clone()), |_| {});
        hub.edit_session_for_test(1, |s| { s.kind = SessionKind::Antigravity; s.state = AgentState::Idle; s.state_since = 0; });
        let terminal = install_terminal(&hub, &host, 1, 7, &directory);
        let a = crate::agents::create(&hub, serde_json::from_value(json!({"name": "alpha", "kind": "antigravity"})).unwrap()).unwrap();
        hub.agents.link_session(&hub.store, a.id, Some(1)).unwrap();
        hub.agents.update(&hub.store, a.id, |a| a.self_handoff = true).unwrap();
        hub.register_hook_for_test(TOKEN, 1);
        crate::agy_switch::set(&hub, true, true).unwrap();
        let file = PathBuf::from(&a.home_dir).join("memory/handoff.md");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "next: ship it\n").unwrap();
        *received.screen.lock() = snap(STARTUP);
        let clears = Arc::new(AtomicBool::new(true));
        let f = Self { hub, received, terminal, clears, file };
        f.script();
        f.says("idle", "conv-old");
        f
    }

    /// Answer Muster's keys as agy does.
    fn script(&self) {
        let (hub, clears) = (Arc::downgrade(&self.hub), self.clears.clone());
        let terminal = Arc::downgrade(&self.terminal);
        *self.received.on_input.lock() = Some(Box::new(move |data, screen| {
            let (Some(hub), Some(terminal)) = (hub.upgrade(), terminal.upgrade()) else { return };
            crate::terminal::testing::note_output(&terminal);
            match data {
                b"\x1b[200~/clear\x1b[201~" => *screen = snap(MENU),
                b"\r" if screen.contains("> /clear") => {
                    *screen = snap(STARTUP);
                    // A redraw of the old conversation still on its way, then the new one's.
                    says(&hub, "idle", "conv-old");
                    if clears.load(Ordering::SeqCst) { says(&hub, "idle", "conv-new") }
                }
                b"\r" => {
                    *screen = snap(STARTUP);
                    says(&hub, "working", "conv-new");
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
    assert_eq!(f.queued(), crate::inject::HandoffQueued { clear_waiting: false, clear_active: false, prompt: false });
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
