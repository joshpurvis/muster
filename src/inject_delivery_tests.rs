//! `deliver` end to end against a scripted terminal: a fake terminal host (`serving_host`) whose
//! screen, a real captured agy or Claude screen, changes as Muster's keys arrive.

use super::*;
use crate::adapters::tui::testutil::{snap, tall_snap};
use crate::terminal::testing::Received;

const PASTE: &[u8] = b"\x1b[200~";

/// What a key Muster sent was.
fn is_paste(data: &[u8]) -> bool { data.starts_with(PASTE) }
fn is_ctrl_u(data: &[u8]) -> bool { !data.is_empty() && data.iter().all(|b| *b == 0x15) }

/// Session 1 (`kind`, idle) on run 7 of a scripted terminal showing `screen`.
struct Rig { hub: Arc<Hub>, received: Arc<Received>, _terminal: Arc<crate::terminal::Terminal>, directory: std::path::PathBuf }

impl Rig {
    fn new(name: &str, kind: SessionKind, screen: &str) -> Self {
        let (service, directory, received) = crate::terminal::testing::serving_host(name);
        let store = crate::store::Store::open_memory().unwrap();
        store.insert_workspace("test", "/tmp", false, 0).unwrap();
        store.insert_channel(&crate::mcp::guard::test_channel(1)).unwrap();
        let mut info = crate::mcp::guard::test_session(0, None);
        info.kind = kind;
        store.insert_session(&crate::store::StoredSession { info, extra_args: vec![] }).unwrap();
        let hub = Hub::new(crate::hub::HubConfig { port: 0, client_token: "fixture".into(), muster_bin: "/bin/true".into(),
            terminal_host: Some(service.clone()), openrouter_key: None }, store).unwrap();
        let terminal = crate::terminal::testing::live(&service, 1, 7, &directory);
        hub.install_terminal_for_test(1, terminal.clone());
        hub.edit_session_for_test(1, |s| { s.kind = kind; s.state = AgentState::Idle; s.state_since = 0; });
        *received.screen.lock() = snap(screen);
        Rig { hub, received, _terminal: terminal, directory }
    }

    /// `script` runs on each input as it reaches the terminal, and may change the screen.
    fn script(&self, script: impl FnMut(&[u8], &mut crate::adapters::ScreenSnapshot) + Send + 'static) {
        *self.received.on_input.lock() = Some(Box::new(script));
    }

    /// `item` taken off the queue for an attempt, as `kick` does, then delivered.
    async fn deliver(&self, item: Item) -> anyhow::Result<bool> {
        self.hub.injection.edit(1, |q| {
            q.generation = Some(7);
            q.busy = true;
            q.active = Some(Active { item: item.clone(), stage: Stage::Selected });
        }).unwrap();
        deliver(&self.hub, 1, item).await
    }

    fn inputs(&self) -> Vec<Vec<u8>> { self.received.inputs.lock().iter().map(|(_, d)| d.clone()).collect() }
}

impl Drop for Rig {
    fn drop(&mut self) {
        // As a real stop does: a failed test drops its runtime with an attempt still waiting, and
        // each dropped attempt would start the next one on it until the stack runs out.
        self.hub.stop_for_test();
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn item(text: &str) -> Item {
    Item { generation: Some(7), text: text.into(), clear_first: false, attempts: 0, draft_noticed: false,
        // The human's own prompt: an agent's is not typed into Antigravity while
        // `antigravity-messaging` is off (src/agy_switch.rs), as it is by default.
        source: crate::agents::Source::Human,
        panel: None, handoff: None, new_conversation: false }
}

const TYPED: &str = "[muster msg 3872 from demo-agent origin=human hop=2]\nanswer writing issue demo/app#1335";
const IN_BOX: &str = "> [muster msg 3872 from demo-agent origin=human hop=2]\n  answer writing issue demo/app#1335";

fn task_wait(with_text: bool) -> String {
    let screen = include_str!("adapters/fixtures/antigravity_task_wait_typed.txt");
    if with_text { screen.into() } else { screen.replace(IN_BOX, ">") }
}

/// The screen check saw Muster's /exit. Before Enter joins the input queue the
/// human replaces it with /clear, while the session still reports Idle.
#[tokio::test]
async fn antigravity_human_edit_after_the_slash_menu_check_blocks_enter() {
    const EDIT: &[u8] = b"\x15/clear";
    let rig = Rig::new("rig-slash-edit", SessionKind::Antigravity, &task_wait(false));
    rig.script(|data, screen| {
        if is_paste(data) {
            *screen = snap(include_str!("adapters/fixtures/antigravity_slash_menu_34_cols.txt"));
        } else if data == EDIT {
            *screen = snap(include_str!("adapters/fixtures/antigravity_slash_menu.txt"));
        }
    });
    rig.hub.injection.before_enter.set(|hub, id| {
        hub.note_human_keys(id, EDIT);
        hub.write_input(id, EDIT).unwrap();
    }).unwrap();
    let result = rig.deliver(item("/exit")).await;
    assert_eq!(rig.inputs(), [b"\x1b[200~/exit\x1b[201~".to_vec(), EDIT.to_vec()]);
    let error = result.expect_err("leave the human's command for review");
    assert!(error.to_string().contains("prompt typed but not submitted"), "{error:#}");
    assert_eq!(rig.hub.injection.inner.lock()[&1].active.as_ref().unwrap().stage, Stage::Typing);
}

/// Review finding 1: the take-back's ownership check and its Ctrl-U were separate steps, so a key
/// of the human's noted between them was deleted with Muster's text, and the empty box that
/// followed was called a clean take-back. Here the agent's turn goes on right after the paste,
/// and a key of the human's is noted just as the Ctrl-U goes out: the delivery stops for review.
#[tokio::test]
async fn a_key_that_lands_with_the_take_back_stops_it_for_review() {
    let rig = Rig::new("rig-take-back-key", SessionKind::Antigravity, &task_wait(false));
    let hub = Arc::downgrade(&rig.hub);
    rig.script(move |data, screen| {
        if is_paste(data) {
            *screen = snap(include_str!("adapters/fixtures/antigravity_working_typed_task.txt"));
        } else if is_ctrl_u(data) {
            if let Some(hub) = hub.upgrade() { hub.note_human_keys(1, b"x") }
            *screen = snap(include_str!("adapters/fixtures/antigravity_working_cleared.txt"));
        }
    });
    let result = rig.deliver(item(TYPED)).await;
    assert!(rig.inputs().iter().any(|d| is_ctrl_u(d)), "it was taken back");
    let error = result.expect_err("not reported as a clean take-back");
    assert!(format!("{error:#}").contains("a key of yours reached the terminal"), "{error:#}");
}

/// The same race before a paste: Muster's own leftover is cleared and a key of the human's is noted
/// meanwhile. Nothing is typed into what they may be writing, and they are told.
#[tokio::test]
async fn a_key_that_lands_with_a_leftover_clear_stops_the_paste() {
    let rig = Rig::new("rig-leftover-key", SessionKind::Antigravity, &task_wait(true));
    rig.hub.injection.edit(1, |q| q.last_sent = Some(TYPED.into())).unwrap();
    rig.hub.injection.typed.lock().insert(1, rig.hub.human_input_of(1).map(|(seq, _)| seq));
    let hub = Arc::downgrade(&rig.hub);
    rig.script(move |data, screen| {
        if is_ctrl_u(data) {
            if let Some(hub) = hub.upgrade() { hub.note_human_keys(1, b"x") }
            *screen = snap(&task_wait(false));
        }
    });
    let mut notices = rig.hub.subscribe();
    let result = rig.deliver(item("[muster msg 3874 from demo-agent origin=human hop=2]\nnext job")).await;
    assert!(rig.inputs().iter().any(|d| is_ctrl_u(d)), "the leftover was cleared");
    assert!(!rig.inputs().iter().any(|d| is_paste(d)), "nothing typed after a key of the human's");
    assert!(!result.unwrap(), "back in the queue");
    let mut told = false;
    while let Ok(event) = notices.try_recv() {
        told |= matches!(event, ServerEvent::Notice { text, .. } if text.contains("may have been cleared"));
    }
    assert!(told);
}

/// Review finding 2: a prompt that mentions agy's working hint ("esc to cancel") made its own paste
/// read as a resumed turn, so it was taken back and requeued forever. Now it is entered.
#[tokio::test]
async fn a_prompt_that_says_esc_to_cancel_is_entered() {
    let text = "The UI says esc to cancel. Explain it.";
    let idle = include_str!("adapters/fixtures/antigravity_idle_auto.txt");
    let typed = include_str!("adapters/fixtures/antigravity_typed_prompt.txt").replace(IN_BOX_DEMO, &format!("> {text}"));
    assert!(typed.contains(text));
    let rig = Rig::new("rig-esc-prompt", SessionKind::Antigravity, idle);
    let hub = Arc::downgrade(&rig.hub);
    rig.script(move |data, screen| {
        if is_paste(data) {
            *screen = snap(&typed);
        } else if data == b"\r" {
            // agy takes it and starts work.
            if let Some(hub) = hub.upgrade() { hub.edit_session_for_test(1, |s| s.state = AgentState::Working) }
        }
    });
    let result = rig.deliver(item(text)).await;
    assert!(rig.inputs().iter().any(|d| d == b"\r"), "Enter pressed: {:?}", rig.inputs());
    assert!(!rig.inputs().iter().any(|d| is_ctrl_u(d)), "not taken back");
    assert!(result.unwrap());
}

const IN_BOX_DEMO: &str = "> [muster msg 1 from human origin=human hop=0]\n  What is 17 plus 25? Answer with the number.";

/// Review finding 4: the leftover clear before a paste recorded the prompt as being typed, so a
/// review then said it was typed and not entered. While Muster clears its leftover, the prompt
/// waiting to go is still only selected.
#[tokio::test]
async fn clearing_a_leftover_does_not_count_as_typing_the_next_prompt() {
    let rig = Rig::new("rig-leftover-stage", SessionKind::Antigravity, &task_wait(true));
    rig.hub.injection.edit(1, |q| q.last_sent = Some(TYPED.into())).unwrap();
    rig.hub.injection.typed.lock().insert(1, rig.hub.human_input_of(1).map(|(seq, _)| seq));
    let hub = Arc::downgrade(&rig.hub);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let stages = seen.clone();
    rig.script(move |data, screen| {
        let Some(hub) = hub.upgrade() else { return };
        if is_ctrl_u(data) {
            stages.lock().push(hub.injection.inner.lock()[&1].active.as_ref().map(|a| a.stage));
            *screen = snap(&task_wait(false));
        } else if is_paste(data) {
            *screen = snap(&task_wait(true).replace("3872", "3874"));
        } else if data == b"\r" {
            hub.edit_session_for_test(1, |s| s.state = AgentState::Working);
        }
    });
    let result = rig.deliver(item(&TYPED.replace("3872", "3874"))).await;
    assert_eq!(*seen.lock(), [Some(Stage::Selected)]);
    assert!(result.unwrap());
}

/// Finding 4 again: after two Enters left a prompt in Claude's box, Muster clears it and gives up
/// on the third attempt. Enter was pressed, so the review must not say it wasn't.
#[tokio::test]
async fn a_prompt_entered_twice_is_never_reviewed_as_not_entered() {
    let idle = include_str!("adapters/fixtures/claude_idle_done.txt");
    let text = "check the build please";
    let typed = idle.replacen("\n❯\n", &format!("\n❯ {text}\n"), 1);
    assert_ne!(typed, idle);
    let rig = Rig::new("rig-entered-twice", SessionKind::Claude, idle);
    // The human typed into the tab before this (its text is not a dim suggestion).
    rig.hub.note_human_keys(1, b"x");
    let empty = idle.to_string();
    rig.script(move |data, screen| {
        if is_paste(data) { *screen = snap(&typed) } else if data == [0x03] { *screen = snap(&empty) }
    });
    let result = rig.deliver(Item { attempts: MAX_ATTEMPTS - 1, ..item(text) }).await;
    assert_eq!(rig.inputs().iter().filter(|d| *d == b"\r").count(), 2, "{:?}", rig.inputs());
    assert!(result.is_err(), "gave up after its attempts");
    finish(&rig.hub, 1, Some(7), &result);
    let review = wait_reason(&rig.hub, 1).unwrap().text;
    assert!(!review.contains("did not press Enter"), "{review}");
    assert!(review.contains("may already be in the terminal"), "{review}");
}

/// Self handoff review, finding 3: every Enter needs what the first one needed. An agent's message
/// that agy didn't take is not entered again once `antigravity-messaging` is off: it is taken back out
/// of the box. With the setting still on, the second Enter goes.
#[tokio::test]
async fn a_prompt_is_not_entered_again_once_messaging_is_off() {
    for off in [true, false] {
        let rig = Rig::new("rig-second-enter", SessionKind::Antigravity, &task_wait(false));
        crate::agy_switch::set(&rig.hub, true, true).unwrap();
        rig.script(|data, screen| {
            if is_paste(data) { *screen = snap(&task_wait(true)) } else if is_ctrl_u(data) { *screen = snap(&task_wait(false)) }
        });
        let hub = rig.hub.clone();
        let received = rig.received.clone();
        let switch = tokio::spawn(async move {
            while !received.inputs.lock().iter().any(|(_, d)| d == b"\r") { tokio::time::sleep(Duration::from_millis(10)).await; }
            if off { crate::agy_switch::set(&hub, false, true).unwrap(); }
        });
        let from = crate::agents::Source::Chain(crate::agents::Prov { origin: crate::agents::Origin::Human, hop: 2, msg_id: None });
        let result = rig.deliver(Item { source: from, ..item(TYPED) }).await;
        switch.await.unwrap();
        let inputs = rig.inputs();
        assert_eq!(inputs.iter().filter(|d| *d == b"\r").count(), if off { 1 } else { 2 }, "{inputs:?}");
        assert!(is_ctrl_u(inputs.last().unwrap()), "taken back out: {inputs:?}");
        // Refused for good, or back in the queue for another attempt.
        assert_eq!(result.unwrap(), off);
        assert!(rig.hub.injection.inner.lock()[&1].active.is_none());
    }
}

/// A phone takes the size before sending. An idle hook is already in, but both the
/// draft gate and the final paste check still have to read the narrow screen.
#[tokio::test]
async fn phone_width_idle_prompt_reaches_enter_without_a_desktop_redraw() {
    let rule = "─".repeat(58);
    let idle = format!("{rule}\n> Auto mode: edits & safe commands auto-approved\n  (shift+tab to cycle)\n{rule}\n? for shortcuts                auto · Gemini 4 Neon · high");
    let rig = Rig::new("phone-idle", SessionKind::Antigravity, &idle);
    rig.received.screen.lock().cols = 58;
    let hub = Arc::downgrade(&rig.hub);
    rig.script(move |data, screen| {
        if is_paste(data) {
            *screen = snap(&format!("{rule}\n> run checks\n{rule}\n                               auto · Gemini 4 Neon · high"));
        } else if data == b"\r" {
            hub.upgrade().unwrap().edit_session_for_test(1, |s| s.state = AgentState::Working);
        }
        screen.cols = 58;
    });
    assert!(rig.deliver(item("run checks")).await.unwrap(), "held as a draft");
    assert_eq!(rig.inputs(), [b"\x1b[200~run checks\x1b[201~".to_vec(), b"\r".to_vec()]);
}

#[test]
fn phone_width_clipped_mode_hint_is_not_a_draft() {
    let rule = "─".repeat(58);
    let hint = "Auto mode: edits & safe commands auto-approved (shift+tab to cycle)";
    let read = |text: &str| {
        let mut screen = snap(&format!("{rule}\n> {text}\n{rule}\n? for shortcuts                auto · Gemini 4 Neon · high"));
        screen.cols = 58;
        adapter_for(SessionKind::Antigravity).composer_text(&screen).unwrap()
    };
    assert_eq!(read(&hint[..56]), "");
    assert_eq!(read(&format!("{}…", &hint[..55])), "");
    for draft in ["Auto mode:", "Auto mode: edits & safe", "Auto mode: edits & safe commands before a release"] {
        assert_eq!(read(draft), draft);
    }
}

#[test]
fn phone_width_codex_placeholder_across_rows() {
    let mut screen = snap("› Improve documentation in\n  @filename\n\n  model");
    screen.cols = 28;
    let codex = adapter_for(SessionKind::Codex);
    assert_eq!(codex.composer_text(&screen).as_deref(), Some(""));
    screen.lines[1] = "  README".into();
    assert_eq!(codex.composer_text(&screen).as_deref(), Some("Improve documentation in\nREADME"));
}

#[test]
fn phone_width_claude_wrapped_idle_suggestion_respects_human_keys() {
    let rig = Rig::new("phone-suggestion", SessionKind::Claude,
        "────────────────────\n❯ check the shipping\n  costs\n────────────────────");
    let hub = &rig.hub;
    hub.edit_session_for_test(1, |s| s.state_since = crate::model::now_ms() - 1000);
    {
        let mut s = rig.received.screen.lock();
        (s.cols, s.cursor_row, s.cursor_col) = (20, 1, 2);
    }
    assert!(has_any_text(hub, 1));
    assert!(!has_draft(hub, 1));
    hub.note_human_keys(1, b"x");
    assert!(has_draft(hub, 1));
}

#[test]
fn phone_width_codex_clipped_hint_requires_a_parked_cursor_and_no_keys() {
    let rig = Rig::new("phone-codex", SessionKind::Codex, "› Improve documentation in");
    let hub = &rig.hub;
    hub.edit_session_for_test(1, |s| s.state_since = crate::model::now_ms() - 1000);
    {
        let mut s = rig.received.screen.lock();
        (s.cols, s.cursor_col) = (26, 2);
    }
    assert!(!has_draft(hub, 1));
    rig.received.screen.lock().cursor_col = 12;
    assert!(has_draft(hub, 1));
    rig.received.screen.lock().cursor_col = 2;
    hub.note_human_keys(1, b"x");
    assert!(has_draft(hub, 1));
}

/// At 34 columns only the right-aligned status fits under the box.
/// Compare with the same prompt after a desktop redraw, keeping the queued
/// item and the run identical. A genuine draft must still hold the queue.
#[test]
fn phone_width_queue_gate_matches_desktop_with_only_the_mode_footer() {
    let rig = Rig::new("phone-redraw", SessionKind::Antigravity, "");
    let hub = &rig.hub;
    hub.injection.edit(1, |q| {
        q.generation = Some(7);
        q.items.push_back(item("run checks"));
    }).unwrap();
    let redraw = |cols: u16, text: &str, footer: &str| {
        let rule = "─".repeat(cols.into());
        let mut screen = snap(&format!("{rule}\n> {text}\n{rule}\n{footer}"));
        screen.cols = cols;
        *rig.received.screen.lock() = screen;
        deferred(hub, 1, Some(7))
    };
    let status = "       auto · Gemini 4 Neon · high";
    let full = "Auto mode: edits & safe commands auto-approved (shift+tab to cycle)";
    assert!(!redraw(93, full, &format!("? for shortcuts{status}")));
    assert!(wait_reason(hub, 1).is_none());
    let wrapped = "Auto mode: edits & safe commands\n  auto-approved (shift+tab to\n  cycle)";
    assert!(!redraw(34, wrapped, status));
    assert!(wait_reason(hub, 1).is_none());
    assert!(!redraw(34, "Auto mode: edits & safe commands", status));
    hub.note_human_keys(1, b"x");
    assert!(redraw(34, "Auto mode: edits & safe commands", status));
    assert!(wait_reason(hub, 1).unwrap().needs_human);
    assert!(redraw(34, wrapped, "       plan · Gemini 4 Neon · high"));
}

#[test]
fn phone_width_claude_word_wrap_is_one_suggestion_but_paragraphs_are_drafts() {
    let rig = Rig::new("phone-words", SessionKind::Claude, "");
    let hub = &rig.hub;
    hub.edit_session_for_test(1, |s| s.state_since = crate::model::now_ms() - 1000);
    let show = |text: &str| {
        let rule = "─".repeat(52);
        let mut screen = snap(&format!("{rule}\n❯ {text}\n{rule}"));
        (screen.cols, screen.cursor_row, screen.cursor_col) = (52, 1, 2);
        *rig.received.screen.lock() = screen;
        has_draft(hub, 1)
    };
    let suggestion = "Run the remaining checks and summarize the\n  deployment results";
    assert!(!show(suggestion));
    assert!(show("First paragraph\n  second paragraph"));
    assert!(show("Run the remaining checks and summarize the\n\n  deployment results"));
    assert!(show("Run the remaining checks and summarize the\n  deployment results\n  plus one more thing"));
    hub.note_human_keys(1, b"x");
    assert!(show(suggestion));
}

#[test]
fn phone_width_codex_right_padding_and_ellipsis_require_no_typing() {
    let rig = Rig::new("phone-margin", SessionKind::Codex, "");
    let hub = &rig.hub;
    hub.edit_session_for_test(1, |s| s.state_since = crate::model::now_ms() - 1000);
    let show = |text: &str| {
        let mut screen = snap(&format!("› {text}\n\n  model"));
        (screen.cols, screen.cursor_col) = (34, 2);
        *rig.received.screen.lock() = screen;
        has_draft(hub, 1)
    };
    assert!(!show("Improve documentation in @file"));
    assert!(!show("Improve documentation in @fil…"));
    assert!(!show("Improve documentation in @f..."));
    assert!(show("Improve documentation in"));
    assert!(show("Improve documentation in @mine"));
    hub.note_human_keys(1, b"x");
    assert!(show("Improve documentation in @file"));
}

#[test]
fn phone_width_status_only_clipped_hint_allows_paste_until_a_key_arrives() {
    let rule = "─".repeat(46);
    let footer = "                   auto · Gemini 4 Neon · high";
    let hint = "Auto mode: edits & safe commands auto-approved (shift+tab to cycle)";
    let idle = format!("{rule}\n> {}\n{rule}\n{footer}", &hint[..44]);
    let rig = Rig::new("phone-clipped", SessionKind::Antigravity, &idle);
    let hub = &rig.hub;
    hub.edit_session_for_test(1, |s| s.state_since = crate::model::now_ms() - 1000);
    rig.received.screen.lock().cols = 46;
    let paste = || write_antigravity_input(hub, 1, adapter_for(SessionKind::Antigravity),
        PromptKey::Paste, || hub.screen(1), |_| Ok(true)).unwrap();
    assert!(has_any_text(hub, 1));
    assert!(!has_draft(hub, 1));
    assert!(paste());
    rig.received.screen.lock().lines[3] = footer.replace("auto", "plan");
    assert!(has_draft(hub, 1));
    rig.received.screen.lock().lines[3] = footer.into();
    hub.note_human_keys(1, b"x");
    assert!(has_draft(hub, 1));
    assert!(!paste());
}

// ----- Antigravity's startup step (`prepare_antigravity_mcp`) -----

const SIGNING_IN: &str = include_str!("adapters/fixtures/antigravity_signing_in.txt");
const STARTUP: &str = include_str!("adapters/fixtures/antigravity_startup.txt");
/// The end of a long answer: the prompt above it has scrolled off the screen.
const ANSWER: &str = include_str!("adapters/fixtures/antigravity_answer_scrolled.txt");
const HOOK_TOKEN: &str = "agy-startup";

impl Rig {
    /// Run 7 of Antigravity, just launched with Muster's tools (`resume`: reopening a
    /// conversation), with the backend's own queue loop running. agy says it is idle while it
    /// still signs in, as 1.6.1 does.
    fn launched(name: &str, resume: bool) -> Self {
        let rig = Rig::new(name, SessionKind::Antigravity, SIGNING_IN);
        rig.hub.edit_session_for_test(1, |s| s.state = AgentState::Starting);
        rig.hub.register_hook_for_test(HOOK_TOKEN, 1);
        let mut args = vec!["--add-dir=/session/antigravity-workspace".to_string()];
        if resume { args.push("--conversation=demo".into()); }
        prepare_antigravity_mcp(&rig.hub, 1, 7, &args).unwrap();
        spawn_tasks(rig.hub.clone());
        rig.state("idle");
        rig
    }

    /// A status callback of agy's.
    fn state(&self, state: &str) {
        self.hub.handle_hook(HOOK_TOKEN, "state", serde_json::json!({"agent_state": state, "conversation_id": "conv-demo"})).unwrap();
    }

    fn show(&self, screen: &str) { *self.received.screen.lock() = snap(screen); }

    fn startup_queued(&self) -> bool {
        self.hub.injection.inner.lock().get(&1).is_some_and(|q| q.items.iter().any(|i| i.new_conversation))
    }

    /// Answer `/mcp`, Esc and `/clear` as agy does.
    fn script_startup(&self) { self.script_startup_on(STARTUP, |_, _| {}) }

    /// The same on another `startup` screen. `then` runs after agy's answer to each input, and may
    /// change the screen again.
    fn script_startup_on(&self, startup: &str,
        mut then: impl FnMut(&[u8], &mut crate::adapters::ScreenSnapshot) + Send + 'static) {
        let (above, below) = startup.split_once("? for shortcuts").unwrap();
        let startup = startup.to_string();
        let panel = format!("{above}MCP Servers\n>  ✓ muster  Tools: request_session, reply_session\nKeyboard: esc Exit\n");
        let below = below.to_string();
        let above = above.to_string();
        self.script(move |data, screen| {
            let in_box = |text: &str| snap(&format!("{}? for shortcuts{below}", above.replace("\n>\n", &format!("\n> {text}\n"))));
            match data {
                b"/mcp" => *screen = in_box("/mcp"),
                b"/clear" => *screen = in_box("/clear"),
                b"\r" if screen.contains("> /mcp") => *screen = snap(&panel),
                _ => *screen = snap(&startup),
            }
            then(data, screen);
        });
    }

    async fn until(&self, what: &str, done: impl Fn(&Rig) -> bool) {
        let start = std::time::Instant::now();
        while !done(self) {
            assert!(start.elapsed() < Duration::from_secs(10), "timed out: {what}; typed {:?}", self.typed());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn typed(&self) -> Vec<String> {
        self.inputs().iter().map(|d| String::from_utf8_lossy(d).into_owned()).collect()
    }
}

/// Long enough for the queue's next attempts (one a second, each after `SETTLE`).
const SEVERAL_ATTEMPTS: Duration = Duration::from_millis(2500);

/// agy 1.6.1 reports `idle` while its sign-in screen is still up, so the first attempt finds no
/// input box. The step waits for it, also when the human pressed keys before (they answered
/// agy's trust or sign-in questions), then loads the tools and opens a new conversation, once.
#[tokio::test]
async fn a_fresh_startup_waits_out_the_sign_in_screen() {
    let rig = Rig::launched("rig-startup-fresh", false);
    rig.script_startup();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(rig.startup_queued() && rig.typed().is_empty(), "nothing typed without an input box: {:?}", rig.typed());
    rig.hub.note_human_keys(1, b"\r");
    rig.show(STARTUP);
    rig.until("the startup commands", |r| r.typed().len() >= 5).await;
    rig.until("the queue to settle", |r| queue_idle(&r.hub, 1)).await;
    // A later turn, answered at length, brings nothing back.
    rig.state("working");
    rig.show(ANSWER);
    rig.state("idle");
    tokio::time::sleep(SEVERAL_ATTEMPTS).await;
    assert_eq!(rig.typed(), ["/mcp", "\r", "\x1b", "/clear", "\r"]);
}

/// agy 1.6.4 replaces the shortcuts hint with a slash menu while each command is in the box.
#[tokio::test]
async fn tall_screen_startup_runs_both_slash_commands() {
    let rig = Rig::launched("rig-startup-tall", false);
    rig.script_startup_on(STARTUP, |data, screen| {
        let text = screen.text();
        let menu = |result: &str| {
            let (above, _) = text.split_once("? for shortcuts").unwrap();
            tall_snap(&format!("{above}> {result}\n\n  ↑/↓ Navigate · enter Select · tab Complete\n\
                esc to cancel                                    auto · Gemini Neon · high\n\
                Gemini Neon (High) · ctx 0% · demo-app"))
        };
        *screen = match data {
            b"/mcp" => menu("/mcp  Manage MCP servers"),
            b"/clear" => menu("/clear  Clear conversation and start a new one"),
            _ => tall_snap(&text),
        };
    });
    *rig.received.screen.lock() = tall_snap(STARTUP);
    rig.until("the step to end", |r| !r.startup_queued() && queue_idle(&r.hub, 1)).await;
    assert_eq!(rig.typed(), ["/mcp", "\r", "\x1b", "/clear", "\r"]);
}

/// A resumed conversation only has its tools loaded; it is never cleared.
#[tokio::test]
async fn a_resumed_startup_waits_for_the_box_and_never_clears() {
    let rig = Rig::launched("rig-startup-resumed", true);
    rig.script_startup();
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(rig.typed().is_empty());
    rig.show(STARTUP);
    rig.until("the startup command", |r| r.typed().len() >= 3).await;
    rig.until("the queue to settle", |r| queue_idle(&r.hub, 1)).await;
    assert_eq!(rig.typed(), ["/mcp", "\r", "\x1b"]);
}

/// 23 Dec, a restarted agent: the step was put off while agy signed in, the human sent a prompt, and
/// when its long answer was done Muster typed `/mcp` and `/clear` over it. Each sign of a turn alone now
/// takes the step out of the queue at once, on a fresh and on a resumed run.
#[tokio::test]
async fn a_turn_cancels_a_startup_step_put_off_during_sign_in() {
    let case = |name: &'static str, resume: bool, prompt_hook: bool| async move {
        let rig = Rig::launched(name, resume);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(rig.startup_queued() && rig.typed().is_empty(), "{name}: put off");
        if prompt_hook {
            rig.hub.handle_hook(HOOK_TOKEN, "UserPromptSubmit", serde_json::json!({"prompt": "what next?"})).unwrap();
        } else {
            rig.state("working");
        }
        assert!(!rig.startup_queued(), "{name}: gone as soon as the turn is reported");
        rig.state("working");
        rig.show(ANSWER);
        rig.state("idle");
        tokio::time::sleep(SEVERAL_ATTEMPTS).await;
        assert!(rig.typed().is_empty(), "{name}: typed over the answer: {:?}", rig.typed());
    };
    tokio::join!(case("rig-turn-fresh-prompt", false, true), case("rig-turn-fresh-working", false, false),
        case("rig-turn-resumed-prompt", true, true), case("rig-turn-resumed-working", true, false));
}

/// The human's own keys are enough, with no callback at all: a draft in the box when it first
/// shows, or any key after that (on a resumed run, after its launch).
#[tokio::test]
async fn the_human_s_keys_cancel_a_startup_step() {
    let draft = async {
        let rig = Rig::launched("rig-keys-draft", false);
        tokio::time::sleep(Duration::from_millis(500)).await;
        rig.hub.note_human_keys(1, b"/next");
        rig.show(&STARTUP.replace("\n>\n", "\n> /next\n"));
        rig.until("the step to go", |r| !r.startup_queued()).await;
        rig.show(ANSWER);
        tokio::time::sleep(SEVERAL_ATTEMPTS).await;
        assert!(rig.typed().is_empty(), "{:?}", rig.typed());
    };
    let resumed = async {
        let rig = Rig::launched("rig-keys-resumed", true);
        rig.hub.note_human_keys(1, b"x");
        rig.show(ANSWER);
        rig.until("the step to go", |r| !r.startup_queued()).await;
        tokio::time::sleep(SEVERAL_ATTEMPTS).await;
        assert!(rig.typed().is_empty(), "{:?}", rig.typed());
    };
    // Seen unused, then a key while `/mcp` is being typed: no Enter follows it.
    let armed = async {
        let rig = Rig::launched("rig-keys-armed", false);
        let hub = Arc::downgrade(&rig.hub);
        rig.script(move |data, screen| {
            if data != b"/mcp" { return }
            if let Some(hub) = hub.upgrade() { hub.note_human_keys(1, b"h") }
            *screen = snap(&STARTUP.replace("\n>\n", "\n> /mcp\n"));
        });
        rig.show(STARTUP);
        rig.until("the first command", |r| !r.typed().is_empty()).await;
        tokio::time::sleep(SEVERAL_ATTEMPTS).await;
        assert_eq!(rig.typed(), ["/mcp"]);
        assert!(!rig.startup_queued());
    };
    tokio::join!(draft, resumed, armed);
}

/// Neither a callback nor a key seen (the turn came some other way): the screen alone keeps the
/// step off an answer, since its banner is gone.
#[tokio::test]
async fn a_scrolled_answer_alone_keeps_the_startup_step_away() {
    let rig = Rig::launched("rig-startup-scrolled", false);
    rig.show(ANSWER);
    rig.until("the step to go", |r| !r.startup_queued()).await;
    tokio::time::sleep(SEVERAL_ATTEMPTS).await;
    assert!(rig.typed().is_empty(), "{:?}", rig.typed());
}

/// A turn reported while the step is being typed stops it before its next key.
#[tokio::test]
async fn a_turn_stops_a_startup_step_being_typed() {
    let rig = Rig::launched("rig-startup-mid", false);
    let hub = Arc::downgrade(&rig.hub);
    rig.script(move |data, screen| {
        if data != b"/mcp" { return }
        *screen = snap(&STARTUP.replace("\n>\n", "\n> /mcp\n"));
        if let Some(hub) = hub.upgrade() {
            hub.handle_hook(HOOK_TOKEN, "state", serde_json::json!({"agent_state": "working"})).unwrap();
        }
    });
    rig.show(STARTUP);
    rig.until("the first command", |r| !r.typed().is_empty()).await;
    tokio::time::sleep(SEVERAL_ATTEMPTS).await;
    assert_eq!(rig.typed(), ["/mcp"]);
}

/// The terminal host takes a moment to answer a screen request. Ownership was checked before that
/// request, so a key of the human's or a turn that arrived during it was missed, and Muster's next
/// key went in. Here one arrives during each of the step's screen requests in turn, once the answer
/// is taken: nothing is typed after it.
#[tokio::test]
async fn a_cancellation_during_any_screen_request_stops_the_startup_step() {
    /// Cancel during screen request `at` (0: never). Returns how many requests there were, how much
    /// was typed when the cancellation came, and what was typed in all.
    async fn run(at: usize, key: bool) -> (usize, Option<usize>, Vec<String>) {
        let rig = Rig::launched(&format!("rig-mid-screen-{at}-{key}"), false);
        rig.script_startup();
        // Now the first attempt watches for the input box.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let seen = Arc::new(Mutex::new((0, None)));
        let (hub, received, counts) = (Arc::downgrade(&rig.hub), Arc::downgrade(&rig.received), seen.clone());
        *rig.received.on_screen.lock() = Some(Arc::new(move |_| {
            let (Some(hub), Some(received)) = (hub.upgrade(), received.upgrade()) else { return };
            {
                let mut counts = counts.lock();
                counts.0 += 1;
                if counts.0 != at { return }
                counts.1 = Some(received.inputs.lock().len());
            }
            if key {
                hub.note_human_keys(1, b"h");
            } else {
                hub.handle_hook(HOOK_TOKEN, "state", serde_json::json!({"agent_state": "working"})).unwrap();
            }
        }));
        rig.show(STARTUP);
        rig.until("the step to end", |r| !r.startup_queued() && queue_idle(&r.hub, 1)).await;
        let (requests, typed_before) = *seen.lock();
        (requests, typed_before, rig.typed())
    }
    let (requests, _, typed) = run(0, true).await;
    assert_eq!(typed, ["/mcp", "\r", "\x1b", "/clear", "\r"]);
    for key in [true, false] {
        let runs: Vec<_> = (1..=requests).map(|at| (at, tokio::spawn(run(at, key)))).collect();
        // All of them end before any is judged: a failed test must not drop the others half way
        // (see `Rig::drop`).
        let mut ended = Vec::new();
        for (at, run) in runs { ended.push((at, run.await)); }
        let mut covered = std::collections::BTreeSet::new();
        for (at, run) in ended {
            let (_, before, typed) = run.unwrap();
            let Some(before) = before else { continue };
            assert_eq!(typed.len(), before, "typed after a cancellation (key: {key}) during screen request {at}: {typed:?}");
            covered.insert(before);
        }
        assert!((0..5).all(|n| covered.contains(&n)), "one came before each of the five keys: {covered:?}");
    }
}

/// Only the screen before `/mcp` was checked for an unused conversation. An answer that shows later,
/// with no key or callback seen, keeps `/clear` out of the box, or unsent if it is in it already.
#[tokio::test]
async fn an_answer_that_shows_before_clear_is_never_cleared() {
    let case = |name: &'static str, after: &'static str, in_box: &'static str| async move {
        let rig = Rig::launched(name, false);
        rig.script_startup_on(STARTUP, move |data, screen| {
            if data == after.as_bytes() { *screen = snap(&ANSWER.replace("\n>\n", &format!("\n{in_box}\n"))) }
        });
        rig.show(STARTUP);
        rig.until("the step to end", |r| !r.startup_queued() && queue_idle(&r.hub, 1)).await;
        rig.typed()
    };
    let (after_esc, after_typing) = tokio::join!(case("rig-answer-esc", "\x1b", ">"), case("rig-answer-clear", "/clear", "> /clear"));
    assert_eq!(after_esc, ["/mcp", "\r", "\x1b"]);
    assert_eq!(after_typing, ["/mcp", "\r", "\x1b", "/clear"], "no Enter");
}

/// At a phone's 34 columns agy's banner row ends right after its name, and the startup step still
/// runs.
#[tokio::test]
async fn a_narrow_startup_screen_gets_the_startup_step() {
    let narrow: String = STARTUP.lines().map(|l| l.chars().take(34).collect::<String>() + "\n").collect();
    assert!(snap(&narrow).lines[1].ends_with("  Antigravity CLI"), "{narrow}");
    let rig = Rig::launched("rig-startup-narrow", false);
    rig.script_startup_on(&narrow, |_, screen| screen.cols = 34);
    rig.show(&narrow);
    rig.received.screen.lock().cols = 34;
    rig.until("the step to end", |r| !r.startup_queued() && queue_idle(&r.hub, 1)).await;
    assert_eq!(rig.typed(), ["/mcp", "\r", "\x1b", "/clear", "\r"]);
}

/// A callback of the run before never takes the new run's startup step.
#[test]
fn only_its_own_run_cancels_a_startup_step() {
    let rig = Rig::new("rig-startup-run", SessionKind::Antigravity, SIGNING_IN);
    prepare_antigravity_mcp(&rig.hub, 1, 7, &["--add-dir=/session/antigravity-workspace".into()]).unwrap();
    cancel_startup(&rig.hub, 1, 6, "a turn began");
    assert!(rig.startup_queued());
    rig.hub.injection.edit(1, |q| q.items.push_back(item("the human's prompt"))).unwrap();
    cancel_startup(&rig.hub, 1, 7, "a turn began");
    let q = rig.hub.injection.inner.lock()[&1].clone();
    assert_eq!(q.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["the human's prompt"], "only the step goes");
    assert!(!may_open(&rig.hub, 1, Some(7)));
}
