//! A closed tab's record says what last ran, not what a later start tried: real starts,
//! restarts, lost answers and reloads of a named agent's tab against a scripted terminal host.
use super::*;
use crate::terminal::testing::{fake_host, mark_exited};
use muster_terminal_protocol::{Command, Request, Response, TerminalStatus, wire::{self, Frame}};
use serde_json::{Value, json};
use SessionKind::{Claude, Codex};

/// What the host does with the next launches.
#[derive(Clone, Copy, PartialEq)]
enum Answer {
    Start,
    /// A definite refusal (its program is missing): nothing starts.
    Refuse,
    /// The run starts, but no answer arrives.
    Lose,
}

struct Host {
    answer: Mutex<Answer>,
    runs: Mutex<Vec<TerminalStatus>>,
}

impl Host {
    fn answer(&self, command: Command) -> Option<Response> {
        let mut runs = self.runs.lock();
        Some(match command {
            Command::Inventory => Response::Inventory(runs.clone()),
            Command::Spawn(spec) => {
                let answer = *self.answer.lock();
                if answer == Answer::Refuse {
                    return Some(Response::Error { code: "operation".into(), message: "no such program".into() });
                }
                // As the real host: the same run is started once.
                if !runs.iter().any(|r| r.run == spec.run) {
                    runs.push(TerminalStatus { run: spec.run, pid: Some(1), alive: true, drained: false,
                        has_processes: true, exit_code: None, title: None, cols: spec.cols, rows: spec.rows,
                        output_seq: 0, last_output_at: 0, application_cursor: false, log_persisted: true, cwd: spec.cwd });
                }
                if answer == Answer::Lose { return None }
                Response::Status(runs.iter().find(|r| r.run == spec.run).unwrap().clone())
            }
            Command::Status { run } => Response::Status(runs.iter().find(|r| r.run == run).unwrap().clone()),
            Command::Forget { run } => { runs.retain(|r| r.run != run); Response::Ok }
            Command::Screen { .. } => Response::Screen(Default::default()),
            _ => Response::Ok,
        })
    }
}

/// The tab of a named agent, session `id`.
struct Tab {
    hub: Arc<Hub>,
    host: Arc<Host>,
    id: SessionId,
}

impl Tab {
    fn new() -> Self {
        Self::keyed(None)
    }

    fn keyed(key: Option<crate::openrouter::ApiKey>) -> Self {
        let host = Arc::new(Host { answer: Mutex::new(Answer::Start), runs: Default::default() });
        let shared = host.clone();
        let (service, _dir, _server) = fake_host("last-launch", move |listener| {
            let mut subscriptions = Vec::new();
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let Ok(request) = wire::read(&mut stream).and_then(|f| f.decode::<Request>()) else { continue };
                if matches!(request.command, Command::Events | Command::InputStream) {
                    let _ = wire::write(&mut stream, &Frame::json(&Response::Attached).unwrap());
                    subscriptions.push(stream);
                } else if let Some(response) = shared.answer(request.command) {
                    let _ = wire::write(&mut stream, &Frame::json(&response).unwrap());
                }
            }
        });
        // Its own in every test: closing a tab deletes its folder, which tests share by id.
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(50_000);
        let id = NEXT.fetch_add(1, Ordering::SeqCst);
        let hub = fixture_keyed(Some(service), key, |store| {
            store.next_session_id_for_test(id);
            let mut info = crate::mcp::guard::test_session(0, None);
            (info.kind, info.window_id) = (Claude, Some(1));
            assert_eq!(store.insert_session(&StoredSession { info, extra_args: vec![] }).unwrap(), id);
        });
        let agent = crate::agents::create(&hub, serde_json::from_value(json!({"name": format!("ada-{id}")})).unwrap()).unwrap();
        hub.agents.link_session(&hub.store, agent.id, Some(id)).unwrap();
        Tab { hub, host, id }
    }

    /// The agent's settings, for its next start.
    fn edit(&self, kind: SessionKind, model: Option<&str>, effort: Option<&str>) {
        let id = self.hub.agents.by_session(self.id).unwrap().id;
        self.hub.agents.update(&self.hub.store, id, |a| {
            (a.kind, a.model, a.effort) = (kind, model.map(Into::into), effort.map(Into::into));
        }).unwrap();
        // `Registry::update` saves only the agent's tab and conversation.
        self.hub.store.update_agent_config(&self.hub.agents.by_id(id).unwrap()).unwrap();
    }

    async fn restart(&self, answer: Answer) -> anyhow::Result<SessionInfo> {
        *self.host.answer.lock() = answer;
        self.hub.restart_session(self.id).await
    }

    /// The run ends.
    fn exit(&self) {
        let run = self.hub.pty(self.id).unwrap();
        for r in self.host.runs.lock().iter_mut() {
            (r.alive, r.drained, r.has_processes, r.exit_code) = (false, true, false, Some(0));
        }
        mark_exited(&run);
        self.hub.pty_exited(self.id, run.generation, 0);
        let mut g = self.hub.inner.lock();
        self.hub.set_pty(self.id, g.sessions.get_mut(&self.id).unwrap(), None);
    }

    /// A tab whose run on `kind`, `model` and `effort` has ended.
    async fn ran(kind: SessionKind, model: Option<&str>, effort: Option<&str>) -> Self {
        let tab = Tab::new();
        tab.edit(kind, model, effort);
        tab.restart(Answer::Start).await.unwrap();
        tab.exit();
        tab
    }

    /// The backend is replaced (`muster reload`).
    fn reload(self) -> Self {
        let Tab { hub, host, id } = self;
        let (cfg, store) = (hub.cfg.clone(), hub.store.clone());
        drop(hub);
        Tab { hub: Hub::new(cfg, store).unwrap(), host, id }
    }

    fn reload_if(self, reload: bool) -> Self {
        if reload { self.reload() } else { self }
    }

    /// Closes the tab, and what `session.ended_list` then says: kind, model, effort. (An agent's
    /// tab is only hidden by the `session.remove` method; this is the removal behind both it and
    /// `channel.archive`.)
    async fn close(self) -> (String, Value, Value) {
        let row = self.close_row().await;
        (row["kind"].as_str().unwrap().into(), row["model"].clone(), row["effort"].clone())
    }

    async fn close_row(self) -> Value {
        self.hub.remove_session(self.id).unwrap();
        assert_eq!(self.hub.store.last_launch(self.id).unwrap(), None, "nothing of it is left behind");
        let list = crate::rpc::dispatch(&self.hub, &crate::devices::Principal::Local, "session.ended_list", json!({}))
            .await.map_err(|e| e.0).unwrap();
        assert_eq!((list.as_array().unwrap().len(), &list[0]["id"], &list[0]["agent"]),
            (1, &json!(self.id), &json!(format!("ada-{}", self.id))));
        list[0].clone()
    }
}

fn row(kind: SessionKind, model: Option<&str>, effort: Option<&str>) -> (String, Value, Value) {
    (kind.as_str().into(), json!(model), json!(effort))
}

#[tokio::test]
async fn launch_redaction_covers_confirmed_starts_and_unstarted_agent_settings() {
    const KEY: &str = "sk-or-fixture-secret-4242";
    for start in [true, false] {
        let tab = Tab::keyed(crate::openrouter::ApiKey::new(KEY));
        tab.edit(Claude, Some(KEY), Some(KEY));
        if start {
            tab.restart(Answer::Start).await.unwrap();
            let saved = tab.hub.store.load_terminals().unwrap().remove(&tab.id).unwrap();
            assert!(!serde_json::to_string(&saved).unwrap().contains(KEY));
            let last = tab.hub.store.last_launch(tab.id).unwrap().unwrap();
            assert!(!serde_json::to_string(&last).unwrap().contains(KEY));
            assert_eq!(saved.launch, Some(last.launch));
        }
        let removed = Some("<muster: removed OpenRouter key>");
        assert_eq!(tab.close().await, row(Claude, removed, removed));
    }
}

#[tokio::test]
async fn an_edit_after_the_start_is_not_what_ran() {
    for reload in [false, true] {
        let tab = Tab::ran(Claude, Some("haiku"), Some("low")).await;
        tab.edit(Claude, Some("opus"), Some("high"));
        assert_eq!(tab.reload_if(reload).close().await, row(Claude, Some("haiku"), Some("low")));
    }
}

#[tokio::test]
async fn a_failed_restart_keeps_the_last_runs_model_and_effort() {
    for reload in [false, true] {
        let tab = Tab::ran(Claude, Some("haiku"), Some("low")).await;
        tab.edit(Claude, Some("opus"), Some("high"));
        // More than one try, also across the backend's cleanup of the refused launch.
        assert!(tab.restart(Answer::Refuse).await.is_err());
        tab.hub.reconcile_retired().unwrap();
        assert!(tab.restart(Answer::Refuse).await.is_err());
        // The next start's arguments are saved all the same.
        assert_eq!(tab.hub.inner.lock().sessions[&tab.id].extra_args, ["--model", "opus", "--effort", "high"]);
        assert_eq!(tab.reload_if(reload).close().await, row(Claude, Some("haiku"), Some("low")));
    }
}

#[tokio::test]
async fn a_retry_that_starts_replaces_the_last_runs_model_and_effort() {
    for reload in [false, true] {
        let tab = Tab::ran(Claude, Some("haiku"), Some("low")).await;
        tab.edit(Claude, Some("opus"), Some("high"));
        assert!(tab.restart(Answer::Refuse).await.is_err());
        let tab = tab.reload_if(reload);
        tab.restart(Answer::Start).await.unwrap();
        // Still running when it closes.
        assert_eq!(tab.reload_if(reload).close().await, row(Claude, Some("opus"), Some("high")));
    }
}

#[tokio::test]
async fn a_run_without_flags_stays_the_clis_defaults() {
    for (model, effort) in [(None, None), (Some("haiku"), None), (None, Some("low"))] {
        for reload in [false, true] {
            let tab = Tab::ran(Claude, model, effort).await;
            tab.edit(Claude, Some("opus"), Some("high"));
            assert!(tab.restart(Answer::Refuse).await.is_err());
            assert_eq!(tab.reload_if(reload).close().await, row(Claude, model, effort));
        }
    }
}

#[tokio::test]
async fn a_failed_switch_to_another_cli_keeps_the_cli_that_ran() {
    for reload in [false, true] {
        let tab = Tab::ran(Claude, Some("haiku"), Some("low")).await;
        // The run's account, which the switch drops from the tab.
        let account = tab.hub.session(tab.id).unwrap().account_profile_id;
        tab.edit(Codex, Some("gpt-6-sol"), Some("xhigh"));
        assert!(tab.restart(Answer::Refuse).await.is_err());
        assert_eq!(tab.hub.session(tab.id).unwrap().kind, Codex);
        let tab = tab.reload_if(reload);
        assert_eq!(tab.hub.session(tab.id).unwrap().kind, Codex);
        let closed = tab.close_row().await;
        assert_eq!((&closed["kind"], &closed["model"], &closed["effort"], &closed["account_profile_id"]),
            (&json!("claude"), &json!("haiku"), &json!("low"), &json!(account)));

        // The switch works at the next try.
        let tab = Tab::ran(Claude, Some("haiku"), Some("low")).await;
        tab.edit(Codex, Some("gpt-6-sol"), Some("xhigh"));
        assert!(tab.restart(Answer::Refuse).await.is_err());
        tab.restart(Answer::Start).await.unwrap();
        assert_eq!(tab.reload_if(reload).close().await, row(Codex, Some("gpt-6-sol"), Some("xhigh")));
    }
}

#[tokio::test]
async fn a_launch_confirmed_late_is_what_it_was_started_with() {
    for reload in [false, true] {
        let tab = Tab::ran(Claude, Some("haiku"), Some("low")).await;
        tab.edit(Claude, Some("sonnet"), None);
        // It started, but the answer was lost.
        assert!(tab.restart(Answer::Lose).await.unwrap_err().downcast_ref::<crate::terminal::SpawnUncertain>().is_some());
        // A restart meanwhile is refused, but already saved the next start's arguments.
        tab.edit(Claude, Some("opus"), Some("high"));
        assert!(format!("{:#}", tab.restart(Answer::Start).await.unwrap_err()).contains("unconfirmed"));
        assert_eq!(tab.hub.inner.lock().sessions[&tab.id].extra_args, ["--model", "opus", "--effort", "high"]);
        let tab = match reload {
            true => tab.reload(),
            false => { tab.hub.reconcile_pending().unwrap(); tab }
        };
        assert!(tab.hub.pty(tab.id).is_some_and(|p| p.is_alive()), "recovered");
        assert_eq!(tab.close().await, row(Claude, Some("sonnet"), None));
    }
}

#[tokio::test]
async fn an_unconfirmed_launch_is_not_what_last_ran_until_it_is_confirmed() {
    let tab = Tab::ran(Claude, Some("haiku"), Some("low")).await;
    tab.edit(Claude, Some("opus"), Some("high"));
    assert!(tab.restart(Answer::Lose).await.is_err());
    assert_eq!(tab.close().await, row(Claude, Some("haiku"), Some("low")));
}

#[tokio::test]
async fn an_older_backends_runs_are_read_from_the_tabs_arguments() {
    // `save_terminal` without `launch`: what an older backend writes for a run it started.
    let older = |tab: &Tab, later: u64, retired: bool, args: &[&str]| {
        let mut record = tab.hub.terminal_records.lock()[&tab.id].clone();
        record.launch = None;
        record.spec.run.generation += later;
        record.retired = retired;
        for r in tab.host.runs.lock().iter_mut() { r.run = record.spec.run }
        tab.hub.store.save_terminal(tab.id, &record).unwrap();
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        tab.hub.store.set_session_extra_args(tab.id, &args).unwrap();
    };
    // Started before this backend: nothing else was saved. Kept from the upgrade on, so a
    // restart that fails afterwards doesn't change it.
    let tab = Tab::ran(Claude, Some("haiku"), Some("low")).await;
    tab.hub.store.delete_runtime(&format!("last-launch:{}", tab.id)).unwrap();
    older(&tab, 0, false, &["--model", "sonnet"]);
    let tab = tab.reload();
    tab.edit(Claude, Some("opus"), Some("high"));
    assert!(tab.restart(Answer::Refuse).await.is_err());
    assert_eq!(tab.close().await, row(Claude, Some("sonnet"), None));
    // One it started after this backend's last run replaces that run's; one it couldn't start doesn't.
    for (retired, expected) in [(false, row(Claude, Some("sonnet"), None)), (true, row(Claude, Some("haiku"), Some("low")))] {
        let tab = Tab::ran(Claude, Some("haiku"), Some("low")).await;
        older(&tab, 1, retired, &["--model", "sonnet"]);
        assert_eq!(tab.reload().close().await, expected);
    }
}

#[tokio::test]
async fn two_codex_model_flags_name_no_model() {
    // The process starts and Codex exits at once with a usage error.
    let tab = Tab::new();
    tab.hub.agents.update(&tab.hub.store, tab.hub.agents.by_session(tab.id).unwrap().id, |a| a.session_id = None).unwrap();
    tab.hub.set_session_kind(tab.id, Codex, None).unwrap();
    let args = ["-m", "gpt-6-sol", "--model=gpt-6-luna", "-c", "model_reasoning_effort=low"];
    tab.hub.set_session_extra_args(tab.id, args.map(String::from).to_vec()).unwrap();
    tab.restart(Answer::Start).await.unwrap();
    tab.exit();
    // A plain tab closes through the method itself.
    let call = |method: &'static str, params: Value| {
        let hub = tab.hub.clone();
        async move { crate::rpc::dispatch(&hub, &crate::devices::Principal::Local, method, params).await.map_err(|e| e.0).unwrap() }
    };
    call("session.remove", json!({"id": tab.id})).await;
    let list = call("session.ended_list", json!({})).await;
    assert_eq!((&list[0]["kind"], &list[0]["model"], &list[0]["effort"]), (&json!("codex"), &Value::Null, &json!("low")));
}

/// A named agent's guards refused Bash in its last session. Its next one has a folder of its own, and
/// the first call that passes there still says so (src/guards/report.rs), over HTTP.
#[tokio::test(flavor = "multi_thread")]
async fn a_named_agents_next_session_reports_the_first_pass_after_a_refusal() {
    use crate::guards::report::{Decided, tell_to};
    // What the guard process in session `sid` does after its decision.
    let decided = async |hub: &Arc<Hub>, sid: SessionId, tool: &'static str, said: Option<&'static str>| {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::server::router(hub.clone()).unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap()
        });
        let token = format!("run-{sid}");
        hub.register_hook_for_test(&token, sid);
        tokio::task::spawn_blocking(move || {
            let said = said.map(|s| vec![s.to_string()]);
            tell_to(&url, &token, &Decided { agent: "codex", dir: &paths::session_dir(sid), tool, input: &json!({}), cwd: "/tmp", refused: said.as_deref() });
        }).await.unwrap();
        server.abort();
        hub.store.blocked_events(None, true, 9).unwrap().into_iter().map(|e| (e.tool, e.agent_id)).collect::<Vec<_>>()
    };
    let tab = Tab::new();
    tab.edit(Codex, None, None);
    tab.restart(Answer::Start).await.unwrap();
    let agent = tab.hub.agents.by_session(tab.id).unwrap().id;
    let refused = [("Bash".to_string(), Some(agent))];
    assert_eq!(decided(&tab.hub, tab.id, "Bash", Some("Name the tests.")).await, refused);

    // The agent gets a new session, with an id no other test uses.
    tab.exit();
    let store = &tab.hub.store;
    store.next_session_id_for_test(tab.id + 10_000);
    let mut info = crate::mcp::guard::test_session(0, None);
    (info.kind, info.window_id) = (Codex, Some(1));
    let next = store.insert_session(&StoredSession { info, extra_args: vec![] }).unwrap();
    let tab = tab.reload();
    tab.hub.agents.link_session(&tab.hub.store, agent, Some(next)).unwrap();
    tab.hub.restart_session(next).await.unwrap();
    // A tool nobody refused has nothing to say.
    assert_eq!(decided(&tab.hub, next, "Edit", None).await, refused);
    assert_eq!(decided(&tab.hub, next, "Bash", None).await, []);
    let left = std::fs::read_dir(paths::session_dir(next).join("guard-denied")).unwrap().count();
    assert_eq!(left, 0, "said once");
    let _ = std::fs::remove_dir_all(paths::session_dir(next));
}
