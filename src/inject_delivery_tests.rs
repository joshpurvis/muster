//! `deliver` end to end against a scripted terminal: a fake terminal host (`serving_host`) whose
//! screen, a real captured agy or Claude screen, changes as Muster's keys arrive.

use super::*;
use crate::adapters::tui::testutil::snap;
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
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.directory); }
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
        PromptKey::Paste, || hub.screen(1), || Ok(true)).unwrap();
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
