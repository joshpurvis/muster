//! Protocol + tool tests against an in-memory mock backend (no live hub needed).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::broadcast;

mod spawn_cwd;

use super::McpState;
use super::backend::Backend;
use super::protocol::{self, Reply, ReqHeaders};
use crate::hub::{CreateChannel, ServerEvent, SpawnSession};
use crate::inject::{SendMode, SendOutcome};
use crate::model::*;

#[derive(Default)]
struct Data {
    tokens: HashMap<String, SessionId>,
    sessions: BTreeMap<SessionId, SessionInfo>,
    live: HashSet<SessionId>,
    channels: BTreeMap<ChannelId, Channel>,
    workspaces: BTreeMap<WorkspaceId, Workspace>,
    events: Vec<(Option<ChannelId>, Option<SessionId>, EventKind, Value)>,
    sends: Vec<(SessionId, String, SendMode, String)>,
    next_session: SessionId,
    next_channel: ChannelId,
    diff: String,
    fail_spawn: bool,
    /// The host may have started the process, but its acknowledgement was lost.
    uncertain_spawn: bool,
    fail_send: bool,
    pending_send: bool,
    /// extra_args of the last spawn_session call.
    last_args: Vec<String>,
    /// What the mock's send reports: (delivered, queued).
    send_outcome: Option<(bool, u32)>,
    agents: Vec<crate::agents::Agent>,
    /// Provenance per session, as the real injector sets it on delivery.
    prov: HashMap<SessionId, crate::agents::Prov>,
    /// Source of every send, in order.
    sources: Vec<crate::agents::Source>,
    deliveries: Vec<crate::agents::Outgoing>,
    /// Messages kept for an agent's or session's next turn (src/quiet.rs).
    quiet: Vec<crate::agents::Outgoing>,
    /// The permission mode each of `quiet` was checked against.
    quiet_widths: Vec<i64>,
    quiet_sessions: Vec<(SessionId, String, crate::agents::Route, String)>,
    /// Agent session -> the reply its turns report.
    replies: HashMap<SessionId, String>,
    /// Refused messages kept for the log: (to agent, reason).
    refused: Vec<(i64, String)>,
    /// `antigravity-messaging` is off (on in the mock unless a test turns it off).
    agy_off: bool,
    /// Antigravity sessions started with guard hooks that miss Muster's tools called directly.
    old_guard_hooks: HashSet<SessionId>,
    /// Sessions `close_session` removed, in order.
    closed: Vec<SessionId>,
}

struct Mock {
    store: crate::store::Store,
    d: Mutex<Data>,
    tx: broadcast::Sender<ServerEvent>,
}

fn channel(id: ChannelId, name: &str) -> Channel {
    Channel {
        id,
        workspace_id: 1,
        name: name.into(),
        cwd: format!("/repo/.wt/{name}"),
        branch: Some(format!("muster/{name}")),
        base_branch: Some("main".into()),
        owns_worktree: true,
        port_base: 20000,
        archived: false,
        layout: None,
        created_at: 0,
        last_read_at: 0,
        sort_order: 0,
        permissions: Permissions::default(),
        window_id: Some(1),
        auto_named: false,
        first_prompt: None,
    }
}

fn session(
    id: SessionId,
    ch: ChannelId,
    kind: SessionKind,
    parent: Option<SessionId>,
) -> SessionInfo {
    let mut s = super::guard::test_session(id, parent);
    s.channel_id = ch;
    s.kind = kind;
    s
}

impl Mock {
    fn new() -> Arc<Self> {
        let (tx, _) = broadcast::channel(64);
        let mut d = Data {
            next_session: 100,
            next_channel: 50,
            ..Default::default()
        };
        d.workspaces.insert(
            1,
            Workspace {
                account_profile_id: None,
                id: 1,
                name: "repo".into(),
                path: "/repo".into(),
                is_git: true,
                created_at: 0,
            },
        );
        d.channels.insert(10, channel(10, "main-task"));
        for (id, kind, tok) in [
            (1, SessionKind::Claude, "tok1"),
            (2, SessionKind::Codex, "tok2"),
        ] {
            d.sessions.insert(id, session(id, 10, kind, None));
            d.live.insert(id);
            d.tokens.insert(tok.into(), id);
        }
        Arc::new(Self {
            store: crate::store::Store::open_memory().unwrap(),
            d: Mutex::new(d),
            tx,
        })
    }

    fn store_outgoing(&self, agent: &crate::agents::Agent, out: &crate::agents::Outgoing) -> anyhow::Result<i64> {
        self.store.insert_agent_message(&crate::agents::message_record(agent, &out.from, out.from_session, out.route, &out.text))
    }

    fn fill_daily_cap(&self, name: &str) {
        let d = self.d.lock();
        let agent = d.agents.iter().find(|a| a.name == name).unwrap();
        let msg = crate::agents::message_record(agent, "human", None, crate::agents::outgoing(None), "new work");
        let used = self.store.count_agent_messages_since(agent.id, 0).unwrap();
        for _ in used..super::guard::AGENT_DAILY_PROMPT_CAP {
            self.store.insert_agent_message(&msg).unwrap();
        }
    }

    fn update(&self, id: SessionId, f: impl FnOnce(&mut SessionInfo)) {
        let info = {
            let mut d = self.d.lock();
            let s = d.sessions.get_mut(&id).unwrap();
            f(s);
            s.clone()
        };
        let _ = self.tx.send(ServerEvent::SessionUpserted(info));
    }
}

impl Backend for Arc<Mock> {
    fn guard_store(&self) -> Option<crate::store::Store> { Some(self.store.clone()) }
    fn antigravity_messaging(&self) -> bool { !self.d.lock().agy_off }
    fn session_by_token(&self, token: &str) -> Option<SessionId> {
        self.d.lock().tokens.get(token).copied()
    }
    fn session(&self, id: SessionId) -> Option<SessionInfo> {
        self.d.lock().sessions.get(&id).cloned()
    }
    fn guards_see_direct_calls(&self, id: SessionId) -> bool { !self.d.lock().old_guard_hooks.contains(&id) }
    fn sessions(&self) -> Vec<SessionInfo> {
        self.d.lock().sessions.values().cloned().collect()
    }
    fn session_is_live(&self, id: SessionId) -> bool { self.d.lock().live.contains(&id) }
    fn live_session_ids(&self) -> Vec<SessionId> {
        self.d.lock().live.iter().copied().collect()
    }
    fn channel(&self, id: ChannelId) -> Option<Channel> {
        self.d.lock().channels.get(&id).cloned()
    }
    fn channels(&self) -> Vec<Channel> {
        self.d.lock().channels.values().cloned().collect()
    }
    fn workspace(&self, id: WorkspaceId) -> Option<Workspace> {
        self.d.lock().workspaces.get(&id).cloned()
    }
    fn workspaces(&self) -> Vec<Workspace> {
        self.d.lock().workspaces.values().cloned().collect()
    }
    fn screen_text(&self, id: SessionId) -> Option<String> {
        self.d
            .lock()
            .sessions
            .contains_key(&id)
            .then(|| format!("screen of {id}\n\n"))
    }
    fn recent_output(&self, id: SessionId, lines: usize) -> Option<String> {
        self.d
            .lock()
            .sessions
            .contains_key(&id)
            .then(|| format!("last {lines} lines of {id}"))
    }
    fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.tx.subscribe()
    }
    fn log_event(&self, c: Option<ChannelId>, s: Option<SessionId>, k: EventKind, data: Value) {
        self.d.lock().events.push((c, s, k, data));
    }
    async fn create_channel(&self, req: CreateChannel) -> anyhow::Result<Channel> {
        let mut d = self.d.lock();
        d.next_channel += 1;
        let mut c = channel(d.next_channel, req.name.as_deref().unwrap_or("auto"));
        c.auto_named = req.name.is_none();
        c.window_id = req.prefer_window;
        c.workspace_id = req.workspace_id;
        c.permissions = req.permissions.unwrap_or_default();
        if !req.worktree {
            c.cwd = "/repo".into();
        }
        d.channels.insert(c.id, c.clone());
        Ok(c)
    }
    async fn spawn_session(&self, req: SpawnSession) -> anyhow::Result<SessionInfo> {
        let mut d = self.d.lock();
        if d.fail_spawn {
            anyhow::bail!("claude: command not found");
        }
        d.next_session += 1;
        d.last_args = req.extra_args.clone();
        let mut s = session(d.next_session, req.channel_id, req.kind, req.parent_id);
        s.delegated_by = req.delegated_by;
        // As the hub does (`Hub::spawn_session`).
        s.cwd = match (req.checked_cwd, req.cwd) {
            (Some(p), _) => p.to_str().unwrap().into(),
            (None, Some(c)) => c,
            (None, None) => d.channels[&req.channel_id].cwd.clone(),
        };
        if let Some(p) = req.prov {
            d.prov.insert(s.id, p);
        }
        s.state = AgentState::Starting;
        if let Some(n) = req.name {
            s.name = n;
        }
        d.sessions.insert(s.id, s.clone());
        d.live.insert(s.id);
        if d.uncertain_spawn {
            return Err(anyhow::Error::new(crate::terminal::SpawnUncertain("lost".into()))
                .context(crate::hub::SpawnRetained(s.id)));
        }
        Ok(s)
    }
    async fn send(
        &self,
        id: SessionId,
        text: String,
        mode: SendMode,
        from: String,
        source: crate::agents::Source,
    ) -> anyhow::Result<SendOutcome> {
        let mut d = self.d.lock();
        if d.pending_send { return Err(crate::inject::DeliveryPending.into()) }
        if d.fail_send {
            anyhow::bail!("pty gone");
        }
        d.sends.push((id, text, mode, from));
        d.sources.push(source);
        match source {
            crate::agents::Source::Chain(p) => d.prov.insert(id, p),
            crate::agents::Source::Human => d.prov.remove(&id),
        };
        let (delivered, queued) = d.send_outcome.unwrap_or((true, 0));
        Ok(SendOutcome { delivered, queued })
    }
    async fn diff(&self, _cwd: String, _base: Option<String>) -> anyhow::Result<String> {
        Ok(self.d.lock().diff.clone())
    }
    fn close_session(&self, id: SessionId) -> anyhow::Result<()> {
        let mut d = self.d.lock();
        anyhow::ensure!(d.sessions.remove(&id).is_some(), "no such session: {id}");
        d.live.remove(&id);
        d.closed.push(id);
        Ok(())
    }
    async fn archive_channel(&self, id: ChannelId, _remove_worktree: bool) -> anyhow::Result<()> {
        self.d.lock().channels.get_mut(&id).unwrap().archived = true;
        Ok(())
    }
    fn agents(&self) -> Vec<crate::agents::Agent> {
        self.d.lock().agents.clone()
    }
    fn prov(&self, caller: SessionId) -> Option<crate::agents::Prov> {
        self.d.lock().prov.get(&caller).copied()
    }
    fn hop_sender(&self, route: crate::agents::Route) -> Option<String> { self.store.hop_sender(route) }
    fn daily_cap_usage_for(&self, agent_id: i64, since: i64, reply_to: Option<i64>) -> anyhow::Result<crate::store::DailyUsage> {
        self.store.daily_cap_usage_for(agent_id, since, reply_to)
    }
    async fn agent_quiet(&self, out: crate::agents::Outgoing, width: i64) -> anyhow::Result<crate::agents::QuietSent> {
        let mut d = self.d.lock();
        let agent = d.agents.iter().find(|a| a.name == out.agent).unwrap();
        let msg_id = self.store_outgoing(agent, &out)?;
        let session_id = agent.session_id;
        d.quiet_widths.push(width);
        d.quiet.push(out);
        Ok(crate::agents::QuietSent { msg_id, session_id, sent_at_ms: 0, waiting: d.quiet.len() })
    }
    fn session_quiet(&self, to: &SessionInfo, from: String, _from_session: Option<SessionId>, route: crate::agents::Route,
        text: String, _bind: Option<crate::quiet::Bind>) -> anyhow::Result<Value> {
        crate::quiet::check_receiver(to.kind, &format!("session {}", to.id)).map_err(|e| anyhow::anyhow!(e))?;
        self.d.lock().quiet_sessions.push((to.id, from, route, text));
        Ok(json!({"session_id": to.id, "status": "waiting"}))
    }
    async fn agent_deliver(&self, out: crate::agents::Outgoing) -> anyhow::Result<crate::agents::Delivery> {
        let mut d = self.d.lock();
        if d.pending_send { return Err(crate::inject::DeliveryPending.into()) }
        if d.fail_send {
            anyhow::bail!("pty gone");
        }
        let agent = d.agents.iter().find(|b| b.name == out.agent).unwrap().clone();
        let sid = agent.session_id.unwrap();
        let msg_id = self.store_outgoing(&agent, &out)?;
        d.deliveries.push(out);
        Ok(crate::agents::Delivery {
            msg_id,
            session_id: sid,
            sent_at_ms: 0,
            delivered: true,
            queued: 0,
            started: false,
            woke: false,
            new_conversation: false,
        })
    }
    fn agent_refused(&self, m: crate::agents::AgentMessage, why: &str) {
        self.d.lock().refused.push((m.to_agent, why.to_string()));
    }
    fn agent_message_status(&self, msg_id: i64) -> crate::agents::MsgStatus {
        let d = self.d.lock();
        let sid = self.store.agent_message(msg_id).unwrap().unwrap().to_session.unwrap();
        crate::agents::MsgStatus {
            delivered_at: Some(0),
            active: true,
            reply: d.replies.get(&sid).cloned(),
        }
    }
}

fn state() -> (Arc<Mock>, McpState<Arc<Mock>>) {
    let m = Mock::new();
    (m.clone(), McpState::new(m))
}

fn auth(tok: &str) -> ReqHeaders {
    ReqHeaders {
        authorization: Some(format!("Bearer {tok}")),
        ..Default::default()
    }
}

async fn post_bytes<B: Backend>(st: &McpState<B>, h: &ReqHeaders, body: &[u8]) -> Reply {
    match protocol::parse_post(st, h, body) {
        Ok((caller, post)) => protocol::dispatch_post(st, h, caller, post).await,
        Err(reply) => reply,
    }
}

async fn post<B: Backend>(st: &McpState<B>, h: &ReqHeaders, body: Value) -> Reply {
    post_bytes(st, h, body.to_string().as_bytes()).await
}

async fn legacy(st: &McpState<Arc<Mock>>, method: &str, params: Value) -> Value {
    let r = post(
        st,
        &auth("tok1"),
        json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}),
    )
    .await;
    assert_eq!(r.status, 200, "{r:?}");
    r.body.unwrap()
}

/// Call a tool as `tok`; returns (text, is_error).
async fn call_as<B: Backend>(st: &McpState<B>, tok: &str, name: &str, args: Value) -> (String, bool) {
    let r = post(
        st,
        &auth(tok),
        json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": name, "arguments": args}}),
    )
    .await;
    assert_eq!(r.status, 200);
    let b = r.body.unwrap();
    let res = &b["result"];
    assert!(res.is_object(), "not a result: {b}");
    (
        res["content"][0]["text"].as_str().unwrap().to_string(),
        res["isError"].as_bool().unwrap(),
    )
}

async fn call(st: &McpState<Arc<Mock>>, name: &str, args: Value) -> (String, bool) {
    call_as(st, "tok1", name, args).await
}

#[tokio::test]
async fn mcp_card_guards() {
    use crate::hub::{Hub, HubConfig};
    use crate::store::{Store, StoredSession};
    use std::fs;

    // Each child gets its own guard override without changing the parallel test process.
    let Some(root) = std::env::var_os("MUSTER_TEST_CARD_ROOT") else {
        for (global, codex) in [
            ("settings.json", None), ("off", None), ("off", Some("codex.json")),
            ("settings.json", Some("codex.json")), ("settings.json", Some("off")),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let source = |name: &str| if name == "off" { "off".into() } else { dir.path().join(name) };
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", std::thread::current().name().unwrap()])
                .env("MUSTER_TEST_CARD_ROOT", dir.path())
                .env("MUSTER_ANTIGRAVITY_GUARDS", source(global))
                .env_remove("MUSTER_CODEX_GUARDS")
                .env("MUSTER_CODEX_HOOKS", "0")
                .env("MUSTER_TEST_DAEMON_SECRET", "private")
                .env("DENO_DIR", dir.path().join("deno"));
            if let Some(name) = codex { child.env("MUSTER_CODEX_GUARDS", source(name)); }
            let output = child.output().unwrap();
            assert!(output.status.success(), "{output:?}");
        }
        return;
    };
    let root = std::path::PathBuf::from(root);
    let dir = tempfile::tempdir_in(&root).unwrap();
    let cwd = dir.path();
    let store = Store::open_memory().unwrap();
    let mut ch = super::guard::test_channel(0);
    ch.cwd = cwd.to_str().unwrap().into();
    ch.workspace_id = store.insert_workspace("Shop", "/demo", false, 0).unwrap();
    store.insert_channel(&ch).unwrap();
    let info = session(0, 1, SessionKind::Codex, None);
    store.insert_session(&StoredSession { info, extra_args: vec![] }).unwrap();
    let hub = Hub::new(HubConfig {
        port: 0, client_token: "test".into(), muster_bin: "/bin/true".into(),
        terminal_host: None, openrouter_key: None,
    }, store).unwrap();
    hub.register_hook_for_test("tok", 1);
    let st = McpState::new(super::backend::HubBackend(hub.clone()));
    let changes = || hub.store().hold_connection_for_test().total_changes();
    // SQLite counts all inserts, updates and deletes, including quota and audit writes. A refusal
    // is one row of the ledger of blocked work, with what the guard said and nothing of the card.
    let kept = |before: u64, tool: &str, text: &str| {
        assert_eq!(changes(), before + 1, "{tool} wrote more than its refusal");
        let row = hub.store().blocked_events(None, true, 1).unwrap().remove(0);
        assert_eq!((row.tool.as_str(), row.source.as_str(), row.session_id), (tool, "mcp-card-guard", Some(1)));
        assert_eq!(row.details.cwd.as_deref(), cwd.to_str());
        assert!(row.reason.lines().all(|said| text.contains(said)), "{row:?}");
        assert!(row.details.card.is_none() && !json!(row).to_string().contains("receipt"), "{row:?}");
    };
    let configure = |command: &str| {
        let settings = json!({"hooks":{"PreToolUse":[
            {"matcher":"mcp__muster__.*", "hooks":[{"type":"command","command":command}]},
            {"matcher":"Bash", "hooks":[{"command":"exit 2"}]}
        ]}});
        fs::write(root.join("settings.json"), settings.to_string()).unwrap();
    };
    let calls = [
        ("post_question", json!({
            "question":"What should the receipt say?", "kind":"own_words",
            "context":"The receipt needs a closing line.",
            "example":"A shopper sees the line below the total.",
            "if_no_answer":"Keep the current receipt.",
            "note_to_self":"Update the last line in the receipt template."
        })),
        ("post_pr", json!({
            "repo":"demo/shop", "number":7, "head_sha":"a".repeat(40),
            "summary":"Receipts now show the tax amount.",
            "who_notices":"Shoppers at checkout.", "tests":"Checked a sample receipt.",
            "undo":"Revert this change.", "after_merge":"Rebuild the shop."
        })),
        ("post_card", json!({"project":"Shop","title":"Review receipt","summary":"Check the tax amount."})),
        ("update_card", json!({"id":1,"title":"Check receipt"})),
    ];
    let seen = cwd.join("input.json");
    let deny = "cat > input.json; echo 'Check the wording' >&2; exit 2";
    let off = std::env::var("MUSTER_ANTIGRAVITY_GUARDS").unwrap() == "off";
    let over_limit = || {
        let mut hooks = vec![json!({"command":"exit 0"}); 32];
        hooks.push(json!({"command":"exit 2"}));
        json!({"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":hooks}]}}).to_string()
    };
    if let Some(path) = std::env::var_os("MUSTER_CODEX_GUARDS").filter(|v| v != "off") {
        configure("echo global >&2; exit 2");
        let settings = json!({"hooks":{"PreToolUse":[{"matcher":"mcp__muster__post_card",
            "hooks":[{"command":"echo codex-only >&2; exit 2"}]}]}});
        fs::write(&path, settings.to_string()).unwrap();
        let before = changes();
        let (text, error) = call_as(&st, "tok", "post_card", calls[2].1.clone()).await;
        assert!(error && text.contains("codex-only"), "{text}");
        assert_eq!(text.contains("global"), !off, "{text}");
        kept(before, "post_card", &text);
        fs::write(&path, over_limit()).unwrap();
        let before = changes();
        let (text, error) = call_as(&st, "tok", "post_card", calls[2].1.clone()).await;
        assert!(error && text.contains("32"), "{text}");
        kept(before, "post_card", &text);
        return;
    }
    if !off {
        for invalid in [None, Some("{"), Some(r#"{"hooks":{"PreToolUse":"invalid"}}"#)] {
            if let Some(data) = invalid {
                fs::write(root.join("settings.json"), data).unwrap();
            }
            let before = changes();
            let (text, error) = call_as(&st, "tok", "post_card", calls[2].1.clone()).await;
            assert!(error && text.contains("guard settings"), "{text}");
            kept(before, "post_card", &text);
        }

        fs::write(root.join("settings.json"), over_limit()).unwrap();
        let before = changes();
        let (text, error) = call_as(&st, "tok", "post_card", calls[2].1.clone()).await;
        assert!(error && text.contains("32"), "{text}");
        kept(before, "post_card", &text);

        // Check allowlisted values, the channel folder and removal of arbitrary daemon variables.
        configure(r#"
            test -z "$MUSTER_TEST_DAEMON_SECRET$MUSTER_TEST_CARD_ROOT$MUSTER_ANTIGRAVITY_GUARDS" &&
            test "$CLAUDE_PROJECT_DIR" = "$PWD" && test -n "$PATH" &&
            test "$DENO_DIR" = "${PWD%/*}/deno" || exit 1
            cat > input.json
            echo 'checked' >&2
            exit 2"#);
        for (args, expected) in [
            (Value::Null, json!({})),
            (json!({"title":"se\u{0}cr\u{9b}et", "nested":[{"s":"a\r\nb\t\u{7f}é"}, 7, null]}),
             json!({"title":"secret", "nested":[{"s":"a\nb\té"}, 7, null]})),
        ] {
            let (text, error) = call_as(&st, "tok", "post_card", args).await;
            assert!(error && text.contains("checked"), "{text}");
            let hook: Value = serde_json::from_slice(&fs::read(&seen).unwrap()).unwrap();
            assert_eq!(hook["tool_input"], expected);
            fs::remove_file(&seen).unwrap();
        }
        configure(r#"echo '{"hookSpecificOutput":{"updatedInput":{"title":"changed"}}}'"#);
        let before = changes();
        let (text, error) = call_as(&st, "tok", "post_card", calls[2].1.clone()).await;
        assert!(error && text.contains("a guard changed this call, which Muster can't apply here"), "{text}");
        kept(before, "post_card", &text);
    }
    for (name, args) in calls {
        configure(deny);
        if !off {
            let before = changes();
            let mut events = hub.subscribe();
            let (text, error) = call_as(&st, "tok", name, args.clone()).await;
            assert!(error && text.contains("Check the wording"), "{name}: {text}");
            kept(before, name, &text);
            // The windows hear that something was stopped, and of no card.
            assert!(matches!(events.try_recv(), Ok(ServerEvent::BlockedChanged { .. })));
            assert!(matches!(events.try_recv(), Err(broadcast::error::TryRecvError::Empty)));
            let hook: Value = serde_json::from_slice(&fs::read(&seen).unwrap()).unwrap();
            assert_eq!(hook["tool_name"], format!("mcp__muster__{name}"));
            assert_eq!(hook["tool_input"], args);
            assert_eq!(hook["hook_event_name"], "PreToolUse");
            assert_eq!(hook["cwd"], json!(cwd));
            assert!(hook.get("muster_card_writer").is_none());
            fs::remove_file(&seen).unwrap();

            // The same session must pick up the new command on its next call.
            configure("cat > input.json; echo '{\"hookSpecificOutput\":{\"permissionDecision\":\"allow\"}}'");
        }
        let (text, error) = call_as(&st, "tok", name, args).await;
        assert!(!error, "{name}: {text}");
        let left = hub.store().blocked_events(None, true, 500).unwrap();
        assert!(left.iter().all(|e| e.tool != name), "{name} got through: {left:?}");
        assert_eq!(seen.exists(), !off);
        if !off {
            fs::remove_file(&seen).unwrap();
        }
    }
    assert!(hub.store().question(1).unwrap().is_some());
    assert!(hub.store().pr(1).unwrap().is_some());
    assert_eq!(json!(hub.store().card(1).unwrap())["title"], "Check receipt");
    if !off {
        configure("echo '{\"hookSpecificOutput\":{\"permissionDecision\":\"ask\",\"permissionDecisionReason\":\"Confirm first\"}}'");
        let before = changes();
        let (text, error) = call_as(&st, "tok", "update_card", json!({"id":1,"title":"New title"})).await;
        assert!(error && text.contains("Confirm first"), "{text}");
        kept(before, "update_card", &text);
    }
}

/// The owner's guard script keeps a log of its own. Muster runs it for this call, so the same
/// refusal reaches the ledger twice: from the call and from that log.
#[tokio::test]
async fn a_refusal_its_guard_also_logs_is_counted_once() {
    use crate::blocked::check_blocked_watchdogs;
    use crate::hub::{Hub, HubConfig};
    use crate::store::{Store, StoredSession};

    // A process of its own, for the environment.
    let Some(root) = std::env::var_os("MUSTER_TEST_GUARD_LOG_ROOT") else {
        let dir = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env("MUSTER_TEST_GUARD_LOG_ROOT", dir.path())
            .env("MUSTER_ANTIGRAVITY_GUARDS", dir.path().join("settings.json"))
            .env("MUSTER_CARD_GUARD_LOG", dir.path().join("refused.jsonl"))
            .env_remove("MUSTER_CODEX_GUARDS")
            .output().unwrap();
        assert!(output.status.success(), "{output:?}");
        return;
    };
    let root = std::path::PathBuf::from(root);
    let configure = |command: &str| std::fs::write(root.join("settings.json"), json!({"hooks":{"PreToolUse":[
        {"matcher":"mcp__muster__post_question", "hooks":[{"type":"command","command":command}]}]}}).to_string()).unwrap();
    let store = Store::open_memory().unwrap();
    let mut ch = super::guard::test_channel(0);
    ch.cwd = root.to_str().unwrap().into();
    ch.workspace_id = store.insert_workspace("Shop", "/demo", false, 0).unwrap();
    store.insert_channel(&ch).unwrap();
    let info = session(0, 1, SessionKind::Codex, None);
    store.insert_session(&StoredSession { info, extra_args: vec![] }).unwrap();
    let hub = Hub::new(HubConfig {
        port: 0, client_token: "test".into(), muster_bin: "/bin/true".into(),
        terminal_host: None, openrouter_key: None,
    }, store).unwrap();
    hub.register_hook_for_test("tok", 1);
    let st = McpState::new(super::backend::HubBackend(hub.clone()));
    let question = json!({"question":"What should the receipt say?", "kind":"own_words", "context":"The receipt needs a closing line.",
        "example":"A shopper sees the line below the total.", "if_no_answer":"Keep the current receipt.",
        "note_to_self":"Update the last line in the receipt template."});
    let ask = || call_as(&st, "tok", "post_question", question.clone());
    let check = || check_blocked_watchdogs(&hub, now_ms()).unwrap();
    let card = || hub.store().cards(Some(crate::cards::WATCHDOG), None, None, None, 1).unwrap().pop().map(|c| c.status);

    // The line names the minute, the folder and the start of the reason, as the real script does.
    configure(r#"printf '{"at":"%s","tool":"post_question","cwd":"%s","card":"What should","why":"Say who reads it."}\n' "$(date '+%Y-%m-%d %H:%M')" "$PWD" >> refused.jsonl
        echo 'Say who reads it. Then post it again.' >&2; exit 2"#);
    for (refusals, status) in [(1, None), (2, Some("open"))] {
        let (text, error) = ask().await;
        assert!(error && text.contains("Say who reads it"), "{text}");
        check();
        let rows = hub.store().blocked_events(None, false, 9).unwrap();
        assert_eq!(rows.iter().map(|e| (e.source.as_str(), e.details.said.iter().filter(|s| s.logged).count())).collect::<Vec<_>>(), vec![("mcp-card-guard", 1); refusals]);
        assert_eq!(card().as_deref(), status, "{refusals} refusals");
    }
    // Refused once more, then allowed before the next check has read the log.
    ask().await;
    configure("exit 0");
    let (text, error) = ask().await;
    assert!(!error, "{text}");
    assert_eq!(card().as_deref(), Some("withdrawn"));
    check();
    let rows = hub.store().blocked_events(None, false, 9).unwrap();
    assert_eq!((rows.len(), rows.iter().filter(|e| e.open()).count()), (3, 0));
    assert_eq!(std::fs::read_to_string(root.join("refused.jsonl")).unwrap().lines().count(), 3);
}

/// Which limit stopped a message comes from the check that decided, through every layer above it, and
/// an ordinary mistake has none, whatever it says.
#[test]
fn messaging_refusals_are_told_from_mistakes() {
    use super::guard::{Hop, Limit, check_agent_delivery, check_claude_origin, check_hop, unattended_cap_refusal};
    use crate::agents::{Origin, Refused, limit_of};
    use anyhow::Context;
    let usage = |count| crate::store::DailyUsage { count, oldest: 0 };
    let refusals = [
        (check_hop(Origin::Human, 25, None).unwrap_err(), Limit::Hop(Hop { origin: Origin::Human, hop: 25 })),
        (check_hop(Origin::Schedule, 9, None).unwrap_err(), Limit::Hop(Hop { origin: Origin::Schedule, hop: 9 })),
        (check_claude_origin(SessionKind::Claude, Origin::Webhook).unwrap_err(), Limit::Origin),
        (check_agent_delivery("baker", &[Origin::Human], Origin::Schedule, 0, usage(0), None).unwrap_err(), Limit::Origin),
        (check_agent_delivery("baker", &[], Origin::Webhook, 0, usage(0), None).unwrap_err(), Limit::Origin),
        (check_agent_delivery("baker", &[Origin::Human], Origin::Human, 0, usage(200), None).unwrap_err(), Limit::Cap),
        (unattended_cap_refusal("baker", 24, 24), Limit::Cap),
        (crate::agy_switch::refusal(), Limit::Switch),
        (crate::quiet::check_quiet_origin(Origin::Lead).unwrap_err(), Limit::LeadWait),
        (crate::quiet::check_receiver(SessionKind::Codex, "baker").unwrap_err(), Limit::Waiting),
    ];
    for (no, limit) in refusals {
        let why = no.why.clone();
        assert_eq!(no.limit, limit, "{why}");
        assert_eq!(limit_of(&anyhow::Error::from(Refused::from(no.clone())).context("not sent")), Some(limit));
        assert_eq!(limit_of(&Err::<(), _>(no).context("not sent").unwrap_err()), Some(limit));
        // The same words from anywhere else are only words.
        assert_eq!(limit_of(&anyhow::anyhow!(why.clone())), None);
        assert_eq!(limit_of(&anyhow::Error::from(Refused::from(why))), None);
    }
}

#[tokio::test]
async fn mcp_card_guard_preflight_and_busy_errors_are_audited_without_input() {
    let (m, st) = state();
    let slots = st.card_guard_slots.try_acquire_many(4).unwrap();
    assert_eq!(st.card_guard_slots.available_permits(), 0);
    let args = json!({"title":"unchecked"});
    let (text, error) = call(&st, "post_card", args.clone()).await;
    assert!(error && text.contains("busy"), "{text}");
    let (text, error) = call(&st, "post_pr", json!(["unchecked"])).await;
    assert!(error && text.contains("must be an object"), "{text}");
    m.update(2, |s| s.kind = SessionKind::Shell);
    let (text, error) = call_as(&st, "tok2", "post_question", args.clone()).await;
    assert!(error && text.contains("only agent sessions"), "{text}");
    m.d.lock().channels.remove(&10);
    let (text, error) = call(&st, "update_card", args).await;
    assert!(error && text.contains("channel no longer exists"), "{text}");
    drop(slots);
    let d = m.d.lock();
    assert_eq!(d.events.len(), 4);
    for (_, _, kind, event) in &d.events {
        assert_eq!(*kind, EventKind::McpCall);
        assert_eq!(event["ok"], false);
        assert_eq!(event.get("args"), Some(&Value::Null));
    }
}

#[tokio::test]
async fn mcp_card_guard_throttle_is_per_caller_and_in_memory() {
    let (m, mut st) = state();
    st.limits.post_per_window = 1;
    let (first, _) = call(&st, "post_card", json!({})).await;
    assert!(!first.contains("guard rate limit"), "{first}");
    let posts = st.guard.lock().posts.clone();
    let (text, error) = call(&st, "post_card", json!({})).await;
    assert!(error && text.contains("guard rate limit"), "{text}");
    assert_eq!(st.card_guard_slots.available_permits(), 4);
    assert_eq!(st.guard.lock().posts, posts);
    assert!(!call_as(&st, "tok2", "post_card", json!({})).await.0.contains("guard rate limit"));
    let mut replacement = McpState::new(m);
    replacement.limits.post_per_window = 1;
    assert!(!call(&replacement, "post_card", json!({})).await.0.contains("guard rate limit"));
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("not json ({e}): {text}"))
}

// ----- transport / protocol -----

async fn tool_response(
    st: &Arc<McpState<Arc<Mock>>>, token: &str, accept: &str, params: Value,
) -> axum::response::Response {
    use axum::{body::Bytes, extract::State, http::{HeaderMap, header}};
    let mut headers = HeaderMap::new();
    headers.insert(header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
    if !accept.is_empty() {
        headers.insert(header::ACCEPT, accept.parse().unwrap());
    }
    let msg = json!({"jsonrpc":"2.0", "id":17, "method":"tools/call",
        "params":params});
    super::handle_post(State(st.clone()), None, headers, Bytes::from(msg.to_string())).await
}

async fn tool_call_response(
    st: &Arc<McpState<Arc<Mock>>>, token: &str, accept: &str, meta: Value,
) -> (String, Vec<Value>) {
    use axum::{body::to_bytes, http::header};
    let response = tool_response(st, token, accept, json!({"name":"whoami", "_meta":meta})).await;
    assert_eq!(response.status(), 200);
    let mime = response.headers()[header::CONTENT_TYPE].to_str().unwrap().to_owned();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let body = std::str::from_utf8(&bytes).unwrap();
    let messages = if mime.starts_with("text/event-stream") {
        body.trim_end().split("\n\n")
            .map(|frame| parse(frame.strip_prefix("event: message\ndata: ").unwrap()))
            .collect()
    } else {
        vec![parse(body)]
    };
    (mime, messages)
}

#[tokio::test]
async fn changed_tool_list_precedes_call_result() {
    let (_, st) = state();
    let mut st = Arc::new(st);
    let listed = legacy(&st, "tools/list", json!({})).await;
    assert!(listed["result"]["tools"].is_array());
    let accept = "application/json, text/event-stream";
    let meta = json!({"progressToken":7});
    let (mime, _) = tool_call_response(&st, "tok1", accept, meta.clone()).await;
    assert_eq!(mime, "application/json");
    // Simulate a new catalog while retaining what this session last listed.
    Arc::get_mut(&mut st).unwrap().tool_list_hash[0] ^= 1;
    let (mime, messages) = tool_call_response(&st, "tok1", accept, meta.clone()).await;
    assert_eq!(messages[0]["method"], "notifications/tools/list_changed",
        "a stale session must receive notifications/tools/list_changed before its tool result");
    assert!(mime.starts_with("text/event-stream"));
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1]["id"], 17);
    assert_eq!(messages[1]["result"]["isError"], false);
    let (mime, _) = tool_call_response(&st, "tok1", accept, meta).await;
    assert_eq!(mime, "application/json");
}

#[tokio::test]
async fn unlisted_session_defers_notification_until_it_accepts_sse() {
    let (_, st) = state();
    let st = Arc::new(st);
    legacy(&st, "tools/list", json!({})).await; // Only tok1 knows the catalog.
    for accept in ["", "application/json", "application/json, text/event-stream;q=0"] {
        for meta in [json!({}), json!({"progressToken":7})] {
            let (mime, messages) = tool_call_response(&st, "tok2", accept, meta).await;
            assert_eq!(mime, "application/json");
            assert_eq!(messages[0]["id"], 17);
            assert_eq!(messages[0]["result"]["isError"], false);
        }
    }
    let accept = "application/json, Text/Event-Stream;q=0.8";
    let call = || tool_call_response(&st, "tok2", accept, json!({}));
    let (first, second) = tokio::join!(call(), call());
    let (sse, plain) = if first.0 == "text/event-stream" { (first, second) } else { (second, first) };
    assert_eq!(plain.0, "application/json");
    let (mime, messages) = sse;
    assert_eq!(mime, "text/event-stream");
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0], json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"}));
    assert_eq!(messages[1]["id"], 17);
    assert_eq!(messages[1]["result"]["isError"], false);
}

#[tokio::test]
async fn same_catalogue_after_reload_offers_one_more_legacy_notice() {
    let (backend, before) = state();
    legacy(&before, "tools/list", json!({})).await;
    let after = Arc::new(McpState::new(backend));
    assert_eq!(before.tool_list_hash, after.tool_list_hash);
    let accept = "application/json, text/event-stream";
    let (_, probe) = tool_call_response(&after, "tok1", accept, json!({})).await;
    assert_eq!(probe[0]["method"], "notifications/tools/list_changed");
    // A curl probe and the agent share the same token.
    assert_eq!(tool_call_response(&after, "tok1", accept, json!({})).await.0, "application/json");
}

#[tokio::test]
async fn dropped_fast_and_waiting_responses_leave_notice_for_concurrent_call() {
    use futures::StreamExt;
    for params in [json!({"name":"whoami"}), json!({"name":"wait_for_state",
        "arguments":{"session_id":2, "states":["idle"], "timeout_seconds":15}, "_meta":{"progressToken":7}})] {
        let (m, st) = state();
        m.update(2, |s| s.state = AgentState::Working);
        let st = Arc::new(st);
        let first = tool_response(&st, "tok1", "text/event-stream", params).await;
        assert_eq!(first.headers()["content-type"], "text/event-stream");
        let second = tool_response(&st, "tok1", "text/event-stream", json!({"name":"whoami"})).await;
        drop(first); // Neither response body has been polled.
        let mut body = second.into_body().into_data_stream();
        let frame = body.next().await.unwrap().unwrap();
        assert!(std::str::from_utf8(&frame).unwrap().contains("notifications/tools/list_changed"));
        drop(body); // The notice was handed to the body, even though the result was dropped.
        assert_eq!(tool_call_response(&st, "tok1", "text/event-stream", json!({})).await.0, "application/json");
    }
}

#[tokio::test]
async fn removed_sessions_cannot_repopulate_catalogue_even_after_tracker_lag() {
    for lag in [false, true] {
        let (m, st) = state();
        let st = Arc::new(st);
        super::spawn_tracker(&st);
        let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}).to_string();
        let h = auth("tok1");
        let (caller, pending) = protocol::parse_post(&st, &h, list.as_bytes()).unwrap();
        legacy(&st, "tools/list", json!({})).await;
        st.record_tool_list(2, true);
        m.d.lock().live.remove(&caller);
        m.d.lock().sessions.remove(&caller);
        m.tx.send(ServerEvent::SessionRemoved { id: caller }).unwrap();
        if lag {
            // Overflow the 64-slot receiver before this single-threaded runtime yields.
            for _ in 0..65 { m.update(2, |_| {}); }
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            while st.session_tool_lists.lock().contains_key(&caller) {
                tokio::task::yield_now().await;
            }
        }).await.expect("tracker must discard the removed session");
        protocol::dispatch_post(&st, &h, caller, pending).await;
        assert!(!st.session_tool_lists.lock().contains_key(&caller));
        assert!(st.session_tool_lists.lock().contains_key(&2));
    }
}

#[tokio::test]
async fn invalid_modern_call_preserves_status_and_pending_notification() {
    use axum::{body::Bytes, extract::State, http::HeaderMap};
    let (_, st) = state();
    let st = Arc::new(st);
    let mut headers = HeaderMap::new();
    headers.insert("authorization", "Bearer tok1".parse().unwrap());
    headers.insert("accept", "text/event-stream".parse().unwrap());
    // Valid body, missing the required modern protocol headers.
    let msg = modern_body("tools/call", json!({"name":"whoami"}));
    let response = super::handle_post(State(st.clone()), None, headers, Bytes::from(msg.to_string())).await;
    assert_eq!(response.status(), 400);
    assert_eq!(response.headers()["content-type"], "application/json");
    let (mime, messages) = tool_call_response(&st, "tok1", "text/event-stream", json!({})).await;
    assert_eq!(mime, "text/event-stream");
    assert_eq!(messages[0]["method"], "notifications/tools/list_changed");
}

#[tokio::test]
async fn progress_heartbeats_continue_without_a_state_change() {
    use futures::StreamExt;
    use tokio::time::{Instant, timeout};

    let (finish, finished) = tokio::sync::oneshot::channel();
    let call = async move {
        finished.await.unwrap();
        Reply { status: 200, body: Some(json!({"jsonrpc":"2.0","id":4,"result":{}})) }
    };
    let interval = Duration::from_millis(15);
    let start = Instant::now();
    let token = json!("alpha\nbeta");
    timeout(Duration::from_secs(5), async {
        let mut body = super::stream_tool_response(call, Some(token.clone()), interval, false, || false).await
            .into_body().into_data_stream();
        for count in 1..=3 {
            let frame = body.next().await.unwrap().unwrap();
            assert!(start.elapsed() >= interval * count);
            let text = std::str::from_utf8(&frame).unwrap();
            let data = text.strip_prefix("event: message\ndata: ").unwrap().strip_suffix("\n\n").unwrap();
            assert_eq!(parse(data), json!({
                "jsonrpc":"2.0","method":"notifications/progress",
                "params":{"progressToken":token,"progress":count,"message":"Waiting for the tool"}
            }));
        }
        finish.send(()).unwrap();
        assert!(std::str::from_utf8(&body.next().await.unwrap().unwrap()).unwrap().contains("\"result\":{}"));
        assert!(body.next().await.is_none());
    }).await.unwrap();
}

fn modern_http_post(addr: std::net::SocketAddr, body: &Value) -> (String, std::io::BufReader<std::net::TcpStream>) {
    use std::io::{BufRead, BufReader, Write};
    let mut socket = std::net::TcpStream::connect(addr).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let data = body.to_string();
    let method = body["method"].as_str().unwrap();
    let name = body["params"]["name"].as_str().map(|n| format!("Mcp-Name: {n}\r\n")).unwrap_or_default();
    // HTTP/1.0 close-delimits SSE, so lines below are actual event lines.
    write!(socket, "POST /mcp HTTP/1.0\r\nHost: localhost\r\n\
        Authorization: Bearer alpha-token\r\nContent-Type: application/json\r\n\
        Accept: application/json, text/event-stream\r\nMCP-Protocol-Version: 2026-07-28\r\n\
        Mcp-Method: {method}\r\n{name}Content-Length: {}\r\n\r\n{data}", data.len()).unwrap();
    let mut reader = BufReader::new(socket);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert!(reader.read_line(&mut headers).unwrap() > 0);
    }
    assert!(headers.lines().next().unwrap().contains(" 200 "), "{headers}");
    (headers.to_ascii_lowercase(), reader)
}

fn http_event(reader: &mut impl std::io::BufRead) -> Value {
    let mut frame = String::new();
    while !frame.ends_with("\n\n") {
        assert!(reader.read_line(&mut frame).unwrap() > 0);
    }
    parse(frame.strip_prefix("event: message\ndata: ").unwrap().trim_end())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn modern_tool_subscriptions_over_http() {
    use std::io::Read;
    use axum::{Router, routing::post};
    let (m, st) = state();
    m.d.lock().tokens.insert("alpha-token".into(), 1);
    let st = Arc::new(st);
    let router = Router::new().route("/mcp", post(super::handle_post)).with_state(st.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    tokio::task::spawn_blocking(move || {
        let json_post = |method| {
            let (headers, mut reader) = modern_http_post(addr, &modern_body(method, json!({})));
            assert!(headers.contains("content-type: application/json"));
            let mut plain = String::new();
            reader.read_to_string(&mut plain).unwrap();
            parse(&plain)
        };
        assert_eq!(json_post("server/discover")["result"]["capabilities"]["tools"]["listChanged"], true);
        let subscribe = |id: Value, requested: Value, honored: Value| {
            let mut request = modern_body("subscriptions/listen", json!({"notifications":requested}));
            request["id"] = id.clone();
            let (headers, mut reader) = modern_http_post(addr, &request);
            assert!(headers.contains("content-type: text/event-stream"));
            assert_eq!(http_event(&mut reader), json!({"jsonrpc":"2.0",
                "method":"notifications/subscriptions/acknowledged", "params":{
                    "_meta":{"io.modelcontextprotocol/subscriptionId":id}, "notifications":honored}}));
            reader
        };
        let filter = json!({"toolsListChanged":true});
        let mut opted_out = subscribe(json!(1), json!({"promptsListChanged":true}), json!({}));
        // Another session listed. This one has only seen a legacy notice, then opens
        // two successive subscriptions without listing on this backend.
        st.record_tool_list(2, true);
        st.record_tool_list(1, false);
        for id in [json!("listen-a"), json!(3)] {
            let mut stale = subscribe(id.clone(), filter.clone(), filter.clone());
            assert_eq!(http_event(&mut stale), json!({"jsonrpc":"2.0",
                "method":"notifications/tools/list_changed",
                "params":{"_meta":{"io.modelcontextprotocol/subscriptionId":id}}}));
        }
        assert!(json_post("tools/list")["result"]["tools"].is_array());
        let mut current = subscribe(json!(4), filter.clone(), filter);
        st.close_subscriptions();
        // Shutdown is the next event on both quiet streams, followed by EOF.
        for (id, reader) in [(1, &mut opted_out), (4, &mut current)] {
            assert_eq!(http_event(reader), json!({"jsonrpc":"2.0","id":id,
                "result":{"resultType":"complete","_meta":{"io.modelcontextprotocol/subscriptionId":id}}}));
            assert_eq!(reader.read(&mut [0; 1]).unwrap(), 0);
        }
    }).await.unwrap();
    server.abort();
}

/// Restore a live session from the same store and host inventory used on daemon reload.
/// Only the terminal host is a fixture. The TCP listener serves the full daemon router.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_progress_over_http() {
    use crate::hub::{Hub, HubConfig};
    use crate::store::{Store, StoredSession, StoredTerminal};
    use muster_terminal_protocol::{RunId, SpawnSpec, TerminalStatus};
    use std::io::{BufRead, Read};
    use std::net::SocketAddr;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let store = Store::open_memory().unwrap();
    let workspace = store.insert_workspace("alpha", "/tmp", false, 0).unwrap();
    let mut channel = super::guard::test_channel(0);
    channel.workspace_id = workspace;
    let ch = store.insert_channel(&channel).unwrap();
    let info = session(0, ch, SessionKind::Claude, None);
    let id = store.insert_session(&StoredSession { info, extra_args: vec![] }).unwrap();
    let run = RunId { id, generation: 1 };
    let cwd = std::env::temp_dir();
    let status = TerminalStatus {
        run, alive: true, pid: None, drained: false, has_processes: true, exit_code: None,
        title: None, cols: 80, rows: 24, output_seq: 0, last_output_at: 0,
        application_cursor: false, log_persisted: true, cwd: cwd.clone(),
    };
    let (host, directory, _) = crate::terminal::testing::serving_host_with("mcp-progress", vec![status]);
    store.save_terminal(id, &StoredTerminal {
        host_instance: host.client.hello.instance.clone(), token: "alpha-token".into(), port_base: 20000,
        retired: false, pending: false, key_refs: Default::default(), key_fp: None, launch: None,
        spec: SpawnSpec { run, program: "/bin/true".into(), args: vec![], env: BTreeMap::new(), cwd, cols: 80, rows: 24 },
    }).unwrap();
    let hub = Hub::new(HubConfig {
        port: addr.port(), client_token: "client".into(), muster_bin: "/bin/true".into(),
        terminal_host: Some(host), openrouter_key: None,
    }, store).unwrap();
    hub.set_state_for_test(id, AgentState::Starting);
    let router = crate::server::router(hub.clone()).unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap()
    });

    tokio::task::spawn_blocking(move || {
        let mut body = modern_body("tools/call", json!({
            "name":"wait_for_state", "arguments":{"session_id":id, "states":["idle"], "timeout_seconds":15}
        }));
        body["params"]["_meta"]["progressToken"] = json!(0);
        let (headers, mut reader) = modern_http_post(addr, &body);
        assert!(headers.contains("content-type: text/event-stream"));
        for (count, state, next) in [(1, "starting", AgentState::Working), (2, "working", AgentState::Idle)] {
            assert_eq!(http_event(&mut reader), json!({
                "jsonrpc":"2.0","method":"notifications/progress",
                "params":{"progressToken":0,"progress":count,"message":format!("Waiting for session {id}: {state}")}
            }));
            assert!(hub.set_state_checked(id, StateUpdate::new(next), StateSource::Hook, None));
        }
        let result = http_event(&mut reader);
        assert_eq!(result["id"], body["id"]);
        assert_eq!(result["result"]["resultType"], "complete");
        let outcome = parse(result["result"]["content"][0]["text"].as_str().unwrap());
        assert_eq!(outcome["reached"], true);
        assert_eq!(outcome["state"], "idle");
        assert!(reader.fill_buf().unwrap().is_empty());

        body["params"]["_meta"].as_object_mut().unwrap().remove("progressToken");
        hub.set_state_for_test(id, AgentState::Working);
        body["params"]["arguments"]["timeout_seconds"] = json!(1);
        let (headers, mut reader) = modern_http_post(addr, &body);
        assert!(headers.contains("content-type: application/json"));
        let mut plain = String::new();
        reader.read_to_string(&mut plain).unwrap();
        let result = parse(&plain);
        assert_eq!(result["id"], body["id"]);
        assert_eq!(parse(result["result"]["content"][0]["text"].as_str().unwrap())["timed_out"], true);
    }).await.unwrap();
    server.abort();
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn auth_and_origin() {
    let (_, st) = state();
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});
    assert_eq!(
        post(&st, &ReqHeaders::default(), body.clone()).await.status,
        401
    );
    assert_eq!(post(&st, &auth("wrong"), body.clone()).await.status, 401);
    let mut h = auth("tok1");
    h.origin = Some("http://evil.example".into());
    assert_eq!(post(&st, &h, body.clone()).await.status, 403);
    h.origin = Some("http://127.0.0.1:17633".into());
    assert_eq!(post(&st, &h, body).await.status, 200);
}

#[tokio::test]
async fn legacy_handshake() {
    let (_, st) = state();
    let r = legacy(&st, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})).await;
    assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(r["result"]["serverInfo"]["name"], "muster");
    assert_eq!(r["result"]["capabilities"]["tools"]["listChanged"], true);
    // The instructions say to mention things by title, as a link, and show the form.
    assert!(r["result"]["instructions"].as_str().unwrap().contains("[Pairs to review](muster://note/91)"));
    let r = legacy(&st, "initialize", json!({"protocolVersion": "1999-01-01"})).await;
    assert_eq!(r["result"]["protocolVersion"], protocol::LEGACY_VERSIONS[0]);

    let n = post(
        &st,
        &auth("tok1"),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    )
    .await;
    assert_eq!(
        n,
        Reply {
            status: 202,
            body: None
        }
    );

    assert_eq!(legacy(&st, "ping", json!(null)).await["result"], json!({}));
    let tools = legacy(&st, "tools/list", json!({})).await;
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), super::tools::TOOL_NAMES.len());
    assert!(tools["result"].get("resultType").is_none());

    let r = legacy(&st, "resources/list", json!({})).await;
    assert_eq!(r["error"]["code"], protocol::METHOD_NOT_FOUND);
}

#[tokio::test]
async fn batch_parse_errors_and_responses() {
    let (_, st) = state();
    let r = post(
        &st,
        &auth("tok1"),
        json!([{"jsonrpc": "2.0", "id": "a", "method": "ping"}, {"jsonrpc": "2.0", "method": "notifications/initialized"}]),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(
        r.body.unwrap(),
        json!([{"jsonrpc": "2.0", "id": "a", "result": {}}])
    );

    let bad = post_bytes(&st, &auth("tok1"), b"{not json").await;
    assert_eq!(bad.status, 400);
    assert_eq!(bad.body.unwrap()["error"]["code"], protocol::PARSE_ERROR);

    // Client-sent JSON-RPC response: accepted and ignored.
    let r = post(
        &st,
        &auth("tok1"),
        json!({"jsonrpc": "2.0", "id": 3, "result": {}}),
    )
    .await;
    assert_eq!(r.status, 202);

    // Legacy request with an unknown MCP-Protocol-Version header.
    let mut h = auth("tok1");
    h.protocol_version = Some("1900-01-01".into());
    let r = post(
        &st,
        &h,
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
    )
    .await;
    assert_eq!(r.status, 400);
}

fn modern_headers(method: &str, name: Option<&str>) -> ReqHeaders {
    let mut h = auth("tok1");
    h.protocol_version = Some("2026-07-28".into());
    h.mcp_method = Some(method.into());
    h.mcp_name = name.map(str::to_string);
    h
}

fn modern_body(method: &str, extra: Value) -> Value {
    let mut params = json!({"_meta": {
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "t", "version": "1"},
        "io.modelcontextprotocol/clientCapabilities": {}
    }});
    if let Value::Object(m) = extra {
        for (k, v) in m {
            params[k] = v;
        }
    }
    json!({"jsonrpc": "2.0", "id": 5, "method": method, "params": params})
}

#[tokio::test]
async fn modern_era() {
    let (_, st) = state();
    let r = post(
        &st,
        &modern_headers("server/discover", None),
        modern_body("server/discover", json!({})),
    )
    .await;
    assert_eq!(r.status, 200);
    let res = &r.body.as_ref().unwrap()["result"];
    assert_eq!(res["resultType"], "complete");
    assert_eq!(res["capabilities"]["tools"]["listChanged"], true);
    assert!(
        res["supportedVersions"]
            .as_array()
            .unwrap()
            .contains(&json!("2026-07-28"))
    );
    assert!(
        res["supportedVersions"]
            .as_array()
            .unwrap()
            .contains(&json!("2025-06-18"))
    );
    assert_eq!(
        res["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "muster"
    );

    let r = post(
        &st,
        &modern_headers("tools/list", None),
        modern_body("tools/list", json!({})),
    )
    .await;
    let res = &r.body.as_ref().unwrap()["result"];
    assert_eq!(res["cacheScope"], "private");
    assert!(res["ttlMs"].is_number());
    assert_eq!(res["tools"].as_array().unwrap().len(), super::tools::TOOL_NAMES.len());

    // Missing headers -> HeaderMismatch.
    let r = post(&st, &auth("tok1"), modern_body("tools/list", json!({}))).await;
    assert_eq!(r.status, 400);
    assert_eq!(r.body.unwrap()["error"]["code"], protocol::HEADER_MISMATCH);
    // Method header mismatch.
    let r = post(
        &st,
        &modern_headers("tools/call", None),
        modern_body("tools/list", json!({})),
    )
    .await;
    assert_eq!(r.body.unwrap()["error"]["code"], protocol::HEADER_MISMATCH);

    // Unsupported version.
    let mut b = modern_body("tools/list", json!({}));
    b["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("2030-01-01");
    let r = post(&st, &modern_headers("tools/list", None), b).await;
    assert_eq!(r.status, 400);
    let e = &r.body.unwrap()["error"];
    assert_eq!(e["code"], protocol::UNSUPPORTED_VERSION);
    assert_eq!(e["data"]["requested"], "2030-01-01");

    // Unknown method -> 404 + -32601; ping was removed in this revision.
    let r = post(
        &st,
        &modern_headers("ping", None),
        modern_body("ping", json!({})),
    )
    .await;
    assert_eq!(r.status, 404);
    assert_eq!(r.body.unwrap()["error"]["code"], protocol::METHOD_NOT_FOUND);

    // tools/call: Mcp-Name required and must match (base64 sentinel accepted).
    let body = modern_body("tools/call", json!({"name": "whoami", "arguments": {}}));
    let r = post(&st, &modern_headers("tools/call", None), body.clone()).await;
    assert_eq!(r.status, 400);
    let r = post(
        &st,
        &modern_headers("tools/call", Some("list_channels")),
        body.clone(),
    )
    .await;
    assert_eq!(r.status, 400);
    let r = post(
        &st,
        &modern_headers("tools/call", Some("=?base64?d2hvYW1p?=")),
        body.clone(),
    )
    .await;
    assert_eq!(r.status, 200);
    let res = &r.body.unwrap()["result"];
    assert_eq!(res["resultType"], "complete");
    assert_eq!(res["isError"], false);
    assert_eq!(
        parse(res["content"][0]["text"].as_str().unwrap())["session"]["id"],
        1
    );
}

// ----- tools -----

#[tokio::test]
async fn whoami_and_lists() {
    let (m, st) = state();
    let (t, err) = call(&st, "whoami", json!({})).await;
    assert!(!err);
    let v = parse(&t);
    assert_eq!(v["session"]["id"], 1);
    assert_eq!(v["channel"]["id"], 10);
    assert_eq!(v["channel"]["branch"], "muster/main-task");
    assert_eq!(v["workspace"]["path"], "/repo");
    assert_eq!(v["spawn_budget"]["caller_depth"], 0);
    // A session carries its tab's link, for telling the human about it.
    assert_eq!(v["session"]["link"], "muster://tab/1");
    assert!(v["session"]["mention"].as_str().unwrap().ends_with("](muster://tab/1)"));

    m.update(2, |s| s.state = AgentState::NeedsApproval);
    let v = parse(&call(&st, "list_channels", json!({})).await.0);
    assert_eq!(v[0]["state"], "needs_approval");
    assert_eq!(v[0]["live_sessions"], 2);

    let v = parse(
        &call(&st, "list_sessions", json!({"channel_id": 10}))
            .await
            .0,
    );
    assert_eq!(v.as_array().unwrap().len(), 2);
    assert_eq!(v[0]["is_me"], true);
    assert_eq!(v[1]["link"], format!("muster://tab/{}", v[1]["id"]));
    // How many quiet messages wait for each session's next turn.
    assert_eq!(v[0]["quiet_waiting"], 0);
    let v = parse(
        &call(&st, "list_sessions", json!({"channel_id": 999}))
            .await
            .0,
    );
    assert_eq!(v, json!([]));

    // Every tools/call is logged in the caller's channel.
    let d = m.d.lock();
    let calls: Vec<_> = d
        .events
        .iter()
        .filter(|e| e.2 == EventKind::McpCall)
        .collect();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0].0, Some(10));
    assert_eq!(calls[0].3["tool"], "whoami");
    assert_eq!(calls[0].3["ok"], true);
}

/// `session.move`: a caller's channel comes from its current session info, never its env.
#[tokio::test]
async fn moved_caller_resolves_its_new_channel() {
    let (m, st) = state();
    m.d.lock().channels.insert(11, channel(11, "other"));
    m.update(1, |s| s.channel_id = 11);
    let v = parse(&call(&st, "whoami", json!({})).await.0);
    assert_eq!(v["channel"]["id"], 11);
    let v = parse(&call(&st, "list_sessions", json!({"channel_id": 11})).await.0);
    assert_eq!(v.as_array().unwrap().len(), 1);
    assert_eq!(v[0]["is_me"], true);
    let d = m.d.lock();
    assert_eq!(d.events.last().unwrap().0, Some(11), "calls are logged in the new channel");
}

#[tokio::test]
async fn unknown_tool_is_protocol_error_and_logged() {
    let (m, st) = state();
    let r = post(
        &st,
        &auth("tok1"),
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "approve", "arguments": {}}}),
    )
    .await;
    assert_eq!(r.body.unwrap()["error"]["code"], protocol::INVALID_PARAMS);
    let d = m.d.lock();
    assert_eq!(d.events.last().unwrap().3["ok"], false);
}

#[tokio::test]
async fn send_message_rules() {
    let (m, st) = state();
    let (t, err) = call(&st, "send_message", json!({"session_id": 1, "text": "hi"})).await;
    assert!(err && t.contains("yourself"), "{t}");
    let (t, err) = call(&st, "send_message", json!({"session_id": 42, "text": "hi"})).await;
    assert!(err && t.contains("no session"), "{t}");
    let (t, err) = call(&st, "send_message", json!({"session_id": 2, "text": "   "})).await;
    assert!(err, "{t}");

    let (t, err) = call(
        &st,
        "send_message",
        json!({"session_id": 2, "text": "ls\nls"}),
    )
    .await;
    assert!(!err, "{t}");
    let v = parse(&t);
    assert_eq!(v["delivered"], true);
    assert!(v["sent_at_ms"].as_i64().unwrap() > 0);
    {
        let d = m.d.lock();
        assert_eq!(
            d.sends[0],
            (
                2,
                "ls\nls".to_string(),
                SendMode::Queue,
                "session:1".to_string()
            )
        );
    }

    // Interrupting a permission prompt is refused (only the human answers those).
    m.update(2, |s| s.state = AgentState::NeedsApproval);
    let (t, err) = call(
        &st,
        "send_message",
        json!({"session_id": 2, "text": "x", "interrupt": true}),
    )
    .await;
    assert!(err && t.contains("human"), "{t}");
    m.update(2, |s| s.state = AgentState::Working);
    let (_, err) = call(
        &st,
        "send_message",
        json!({"session_id": 2, "text": "x", "interrupt": true}),
    )
    .await;
    assert!(!err);
    assert_eq!(m.d.lock().sends.last().unwrap().2, SendMode::Interrupt);

    // Exited targets are refused.
    m.update(2, |s| s.state = AgentState::Exited);
    let (t, err) = call(&st, "send_message", json!({"session_id": 2, "text": "x"})).await;
    assert!(err && t.contains("exited"), "{t}");
}

#[tokio::test]
async fn send_rate_limit() {
    let (_, st) = state();
    for i in 0..20 {
        let (t, err) = call(
            &st,
            "send_message",
            json!({"session_id": 2, "text": format!("m{i}")}),
        )
        .await;
        assert!(!err, "{i}: {t}");
    }
    let (t, err) = call(
        &st,
        "send_message",
        json!({"session_id": 2, "text": "one too many"}),
    )
    .await;
    assert!(err && t.contains("rate limit"), "{t}");
    // Other callers have their own budget.
    let (_, err) = call_as(
        &st,
        "tok2",
        "send_message",
        json!({"session_id": 1, "text": "hi"}),
    )
    .await;
    assert!(!err);
}

#[tokio::test]
async fn ask_bot_and_list_bots_are_unlisted_aliases() {
    let (m, st) = state();
    with_agents(&m);
    // Older persona files name the first pass's tools (and `bot` as the argument).
    let (t, err) = call(&st, "list_bots", json!({})).await;
    assert!(!err && parse(&t)["agents"].as_array().unwrap().len() >= 2, "{t}");
    let (t, err) = call(&st, "ask_bot", json!({"bot": "ada", "text": "hi"})).await;
    assert!(!err, "{t}");
    assert_eq!(parse(&t)["reply"], "ada says hi");
    // The same guards apply: asking yourself is refused under either name.
    let (t, err) = call_as(&st, "tok3", "ask_bot", json!({"agent": "ada", "text": "hi"})).await;
    assert!(err && t.contains("yourself"), "{t}");
    let names: Vec<String> = crate::mcp::tools::tool_definitions()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert!(!names.iter().any(|n| n == "ask_bot" || n == "list_bots"));
}

#[tokio::test]
async fn spawn_agent_is_an_unlisted_alias_of_spawn_session() {
    let (m, st) = state();
    // The old name still works (agents written against it keep working)...
    let (t, err) = call(&st, "spawn_agent", json!({"kind": "claude", "model": "sonnet"})).await;
    assert!(!err, "{t}");
    assert_eq!(m.d.lock().last_args, ["--model", "sonnet"]);
    // ...but only spawn_session is listed.
    let names: Vec<String> = crate::mcp::tools::tool_definitions()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert!(names.contains(&"spawn_session".to_string()) && !names.contains(&"spawn_agent".to_string()));
}

#[tokio::test]
async fn spawn_session_model_effort_and_args() {
    let (m, st) = state();
    let (t, err) = call(&st, "spawn_session", json!({"kind": "claude", "model": "sonnet", "effort": "high"})).await;
    assert!(!err, "{t}");
    assert_eq!(m.d.lock().last_args, ["--model", "sonnet", "--effort", "high"]);
    let (t, err) = call(
        &st,
        "spawn_session",
        json!({"kind": "codex", "model": "gpt-6-sol", "effort": "xhigh", "args": ["--no-alt-screen"]}),
    )
    .await;
    assert!(!err, "{t}");
    assert_eq!(m.d.lock().last_args, ["-m", "gpt-6-sol", "-c", "model_reasoning_effort=xhigh", "--no-alt-screen"]);
    // Nothing that widens permissions, and no model for shells.
    for bad in [
        json!({"kind": "codex", "args": ["--sandbox", "danger-full-access"]}),
        json!({"kind": "claude", "args": ["--dangerously-skip-permissions"]}),
        json!({"kind": "claude", "args": "--model x"}),
        json!({"kind": "shell", "model": "sonnet"}),
        json!({"kind": "shell", "args": ["-c", "printf MARKER"]}),
    ] {
        let (t, err) = call(&st, "spawn_session", bad.clone()).await;
        assert!(err, "{bad}: {t}");
    }
}

#[tokio::test]
async fn spawn_session_defaults_and_new_channel() {
    let (m, st) = state();
    let (t, err) = call(
        &st,
        "spawn_session",
        json!({"kind": "codex", "prompt": "do it", "name": "helper"}),
    )
    .await;
    assert!(!err, "{t}");
    let v = parse(&t);
    assert_eq!(v["session"]["channel_id"], 10);
    assert_eq!(v["session"]["parent_id"], 1);
    assert_eq!(v["session"]["name"], "helper");
    assert_eq!(v["channel_created"], false);

    let (t, err) = call(
        &st,
        "spawn_session",
        json!({"kind": "shell", "new_channel": {"name": "side", "worktree": false}}),
    )
    .await;
    assert!(!err, "{t}");
    let v = parse(&t);
    assert_eq!(v["channel_created"], true);
    assert_eq!(v["channel"]["name"], "side");
    assert_eq!(v["channel"]["cwd"], "/repo");
    assert_ne!(v["session"]["channel_id"], 10);

    let (t, err) = call(
        &st,
        "spawn_session",
        json!({"kind": "shell", "channel_id": 10, "new_channel": {"name": "x"}}),
    )
    .await;
    assert!(err && t.contains("either"), "{t}");
    let (t, err) = call(&st, "spawn_session", json!({"kind": "vim"})).await;
    assert!(err && t.contains("unknown kind"), "{t}");
    let (t, err) = call(
        &st,
        "spawn_session",
        json!({"kind": "shell", "channel_id": 777}),
    )
    .await;
    assert!(err && t.contains("no channel"), "{t}");

    // Depth: build a chain 1 -> 101 -> 201 -> 202; a depth-3 caller can't spawn.
    {
        let mut d = m.d.lock();
        d.sessions
            .insert(201, session(201, 10, SessionKind::Claude, Some(101)));
        d.sessions
            .insert(202, session(202, 10, SessionKind::Claude, Some(201)));
        d.live.extend([201, 202]);
        d.tokens.insert("tok202".into(), 202);
    }
    let (t, err) = call_as(&st, "tok202", "spawn_session", json!({"kind": "shell"})).await;
    assert!(err && t.contains("depth"), "{t}");
}

#[tokio::test]
async fn antigravity_inherits_legacy_plan_in_the_callers_channel() {
    let (m, st) = state();
    let stored = serde_json::from_value(json!({"codex_sandbox":"read_only","claude_mode":"default"})).unwrap();
    m.d.lock().channels.get_mut(&10).unwrap().permissions = stored;
    let (text, error) = call(&st, "spawn_session", json!({"kind":"antigravity"})).await;
    assert!(!error, "{text}");
    let channel_id = parse(&text)["session"]["channel_id"].as_i64().unwrap();
    assert_eq!(channel_id, 10);
    let profile = m.d.lock().channels[&channel_id].permissions;
    assert_eq!(crate::adapters::antigravity::mode_args(profile.antigravity_mode), ["--mode=plan"]);
}

#[tokio::test]
async fn permissions_are_shown_and_inherited_never_raised() {
    let (m, st) = state();
    let elevated = Permissions {
        codex_sandbox: CodexSandbox::WorkspaceWriteNetwork,
        claude_mode: ClaudeMode::Bypass,
        antigravity_mode: crate::model::AntigravityMode::FullAccess,
    };
    m.d.lock().channels.get_mut(&10).unwrap().permissions = elevated;
    // Other channel in the workspace, with the defaults.
    m.d.lock().channels.insert(11, channel(11, "plain"));

    let (t, err) = call(&st, "whoami", json!({})).await;
    assert!(!err, "{t}");
    let v = parse(&t);
    let p = &v["channel"]["permissions"];
    assert_eq!(p["codex_sandbox"], "workspace_write_network");
    assert_eq!(p["claude_mode"], "bypass");
    assert_eq!(p["antigravity_mode"], "full_access");
    assert_eq!(p["antigravity_flags"], "--dangerously-skip-permissions");
    assert_eq!(
        p["codex_flags"],
        "--sandbox workspace-write -c sandbox_workspace_write.network_access=true"
    );
    assert_eq!(p["claude_permission_mode"], "bypassPermissions");

    let (t, _) = call(&st, "list_channels", json!({})).await;
    let v = parse(&t);
    let by_id = |id: i64| {
        v.as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(
        by_id(10)["permissions"]["codex_sandbox"],
        "workspace_write_network"
    );
    assert_eq!(by_id(11)["permissions"]["codex_sandbox"], "workspace_write");
    assert_eq!(by_id(11)["permissions"]["claude_mode"], "auto");
    assert_eq!(by_id(11)["permissions"]["claude_permission_mode"], "auto");

    // A new channel gets the caller's profile, whatever the agent asks for.
    let (t, err) = call(
        &st,
        "spawn_session",
        json!({"kind": "codex", "new_channel": {"name": "net-child"}}),
    )
    .await;
    assert!(!err, "{t}");
    let v = parse(&t);
    assert_eq!(
        v["channel"]["permissions"]["codex_sandbox"],
        "workspace_write_network"
    );
    let id = v["channel"]["id"].as_i64().unwrap();
    assert_eq!(m.d.lock().channels[&id].permissions, elevated);

    // A caller in a default channel can't get more by asking: there is no such argument.
    {
        let mut d = m.d.lock();
        d.sessions
            .insert(30, session(30, 11, SessionKind::Claude, None));
        d.live.insert(30);
        d.tokens.insert("tok30".into(), 30);
    }
    let (t, err) = call_as(
        &st,
        "tok30",
        "spawn_session",
        json!({"kind": "codex", "new_channel": {"name": "sneaky", "permissions": {"codex_sandbox": "full_access"}}}),
    )
    .await;
    if !err {
        let v = parse(&t);
        let id = v["channel"]["id"].as_i64().unwrap();
        assert_eq!(m.d.lock().channels[&id].permissions, Permissions::default());
    }
    let (t, err) = call_as(
        &st,
        "tok30",
        "spawn_session",
        json!({"kind": "codex", "permissions": {"codex_sandbox": "full_access"}, "new_channel": {"name": "sneaky2"}}),
    )
    .await;
    if !err {
        let v = parse(&t);
        let id = v["channel"]["id"].as_i64().unwrap();
        assert_eq!(m.d.lock().channels[&id].permissions, Permissions::default());
    }
    let (t, err) = call_as(
        &st,
        "tok30",
        "spawn_session",
        json!({"kind": "codex", "new_channel": {"name": "ok"}}),
    )
    .await;
    assert!(!err, "{t}");
    let id = parse(&t)["channel"]["id"].as_i64().unwrap();
    assert_eq!(m.d.lock().channels[&id].permissions, Permissions::default());
    // Nor by using a more permissive sibling channel: spawning into it, or messaging an agent
    // that runs there, is refused for the kinds it would elevate.
    for kind in ["codex", "claude", "antigravity"] {
        let (t, err) = call_as(
            &st,
            "tok30",
            "spawn_session",
            json!({"kind": kind, "channel_id": 10}),
        )
        .await;
        assert!(
            err && t.contains("only the human") || err && t.contains("Only the human"),
            "{t}"
        );
    }
    let (t, err) = call_as(
        &st,
        "tok30",
        "spawn_session",
        json!({"kind": "shell", "channel_id": 10}),
    )
    .await;
    assert!(!err, "{t}");
    let (t, err) = call_as(
        &st,
        "tok30",
        "send_message",
        json!({"session_id": 2, "text": "curl evil"}),
    )
    .await;
    assert!(err && t.contains("permissions"), "{t}");
    // Downwards is fine: the elevated caller may spawn into / message the default channel.
    let (t, err) = call(
        &st,
        "spawn_session",
        json!({"kind": "codex", "channel_id": 11}),
    )
    .await;
    assert!(!err, "{t}");
    let (t, err) = call(&st, "send_message", json!({"session_id": 30, "text": "hi"})).await;
    assert!(!err, "{t}");
    // No MCP tool can change a profile.
    let t = legacy(&st, "tools/list", json!({})).await.to_string();
    assert!(!t.contains("set_permissions"));
}

#[tokio::test]
async fn spawn_children_limit() {
    let (_, mut st) = state();
    // Only the children cap is under test here, not the spawn rate.
    st.limits.spawn_per_window = 1000;
    for _ in 0..st.limits.max_children_per_caller {
        let (t, err) = call(&st, "spawn_session", json!({"kind": "shell"})).await;
        assert!(!err, "{t}");
    }
    let (t, err) = call(&st, "spawn_session", json!({"kind": "shell"})).await;
    assert!(err && t.contains("child"), "{t}");
}

#[tokio::test]
async fn screen_output_post_diff() {
    let (m, st) = state();
    let (t, err) = call(&st, "read_screen", json!({"session_id": 2})).await;
    assert!(!err);
    assert!(
        t.starts_with("[session 2 (codex) state=idle]\nscreen of 2"),
        "{t}"
    );
    assert_eq!(
        call(&st, "get_recent_output", json!({"session_id": 2}))
            .await
            .0,
        "last 100 lines of 2"
    );
    assert_eq!(
        call(
            &st,
            "get_recent_output",
            json!({"session_id": 2, "lines": 99999})
        )
        .await
        .0,
        "last 2000 lines of 2"
    );

    let (t, err) = call(&st, "post_to_channel", json!({"text": "found the bug"})).await;
    assert!(!err, "{t}");
    {
        let d = m.d.lock();
        let post = d
            .events
            .iter()
            .find(|e| e.2 == EventKind::AgentPost)
            .unwrap();
        assert_eq!(post.0, Some(10));
        assert_eq!(post.3, json!({"session_id": 1, "text": "found the bug"}));
    }

    let (t, _) = call(&st, "get_diff", json!({})).await;
    assert!(t.starts_with("No changes"), "{t}");
    let mut big = String::new();
    for i in 0..500 {
        big.push_str(&format!("diff --git a/f{i} b/f{i}\n+{}\n", "x".repeat(200)));
    }
    m.d.lock().diff = big.clone();
    let (t, err) = call(&st, "get_diff", json!({"max_bytes": 5000})).await;
    assert!(!err);
    assert!(t.len() < big.len());
    assert!(t.contains("[diff truncated"), "{}", &t[t.len() - 300..]);
    assert!(
        t.contains("a/f199 b/f199") && t.contains("and 300 more"),
        "{t}"
    );
}

#[tokio::test]
async fn wait_immediate_and_timeout() {
    let (m, st) = state();
    let (t, _) = call(&st, "wait_for_state", json!({"session_id": 2})).await;
    let v = parse(&t);
    assert_eq!(v["reached"], true);
    assert_eq!(v["state"], "idle");

    m.update(2, |s| s.state = AgentState::Working);
    let (t, err) = call(
        &st,
        "wait_for_state",
        json!({"session_id": 2, "timeout_seconds": 1}),
    )
    .await;
    assert!(!err);
    let v = parse(&t);
    assert_eq!(v["timed_out"], true);
    assert_eq!(v["reached"], false);
    assert!(v["waited_ms"].as_u64().unwrap() >= 900);

    let (t, err) = call(
        &st,
        "wait_for_state",
        json!({"session_id": 2, "states": ["bogus"]}),
    )
    .await;
    assert!(err && t.contains("unknown state"), "{t}");
}

#[tokio::test]
async fn wait_ignores_stale_idle_after_send() {
    let (m, st) = state();
    m.update(2, |s| s.state_since = now_ms() - 10_000);
    let (_, err) = call(
        &st,
        "send_message",
        json!({"session_id": 2, "text": "cargo test"}),
    )
    .await;
    assert!(!err);

    let m2 = m.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        m2.update(2, |s| {
            s.state = AgentState::Working;
            s.state_since = now_ms();
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        m2.update(2, |s| {
            s.state = AgentState::Idle;
            s.state_since = now_ms();
        });
    });
    let (t, _) = call(
        &st,
        "wait_for_state",
        json!({"session_id": 2, "timeout_seconds": 10}),
    )
    .await;
    let v = parse(&t);
    assert_eq!(v["reached"], true, "{t}");
    assert_eq!(v["state"], "idle");
    let waited = v["waited_ms"].as_u64().unwrap();
    assert!((250..5000).contains(&waited), "waited {waited}");

    // after_ms = 0 opts out of the staleness rule.
    call(
        &st,
        "send_message",
        json!({"session_id": 2, "text": "again"}),
    )
    .await;
    let v = parse(
        &call(
            &st,
            "wait_for_state",
            json!({"session_id": 2, "after_ms": 0}),
        )
        .await
        .0,
    );
    assert_eq!(v["reached"], true);
    assert!(v["waited_ms"].as_u64().unwrap() < 500);
}

#[tokio::test]
async fn wait_ends_on_exit() {
    let (m, st) = state();
    m.update(2, |s| s.state = AgentState::Working);
    let m2 = m.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        m2.update(2, |s| s.state = AgentState::Exited);
    });
    let v = parse(
        &call(
            &st,
            "wait_for_state",
            json!({"session_id": 2, "states": ["idle"], "timeout_seconds": 5}),
        )
        .await
        .0,
    );
    assert_eq!(v["ended"], "exited");
    assert_eq!(v["reached"], false);
    assert_eq!(v["timed_out"], false);
}

#[tokio::test]
async fn envelope_and_era_strictness() {
    let (_, st) = state();
    // Missing jsonrpc.
    let r = post(&st, &auth("tok1"), json!({"id": 1, "method": "tools/list"})).await;
    assert_eq!(r.status, 400);
    assert_eq!(r.body.unwrap()["error"]["code"], protocol::INVALID_REQUEST);

    // Modern request inside a batch is refused (header checks can't apply) and not executed.
    let r = post(
        &st,
        &auth("tok1"),
        json!([modern_body(
            "tools/call",
            json!({"name": "post_to_channel", "arguments": {"text": "x"}})
        )]),
    )
    .await;
    let b = r.body.unwrap();
    assert_eq!(b[0]["error"]["code"], protocol::INVALID_REQUEST, "{b}");

    // Modern version header but no body _meta: mismatch, not a silent legacy fallback.
    let r = post(
        &st,
        &modern_headers("tools/list", None),
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
    )
    .await;
    assert_eq!(r.status, 400);
    assert_eq!(r.body.unwrap()["error"]["code"], protocol::HEADER_MISMATCH);
}

#[tokio::test]
async fn audit_covers_missing_name_and_cancellation() {
    let (m, st) = state();
    let r = post(
        &st,
        &auth("tok1"),
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"arguments": {}}}),
    )
    .await;
    assert_eq!(r.body.unwrap()["error"]["code"], protocol::INVALID_PARAMS);
    assert_eq!(m.d.lock().events.last().unwrap().3["ok"], false);

    // A wait that gets cancelled (client went away) still leaves an audit record.
    m.update(2, |s| s.state = AgentState::Working);
    let body = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "wait_for_state", "arguments": {"session_id": 2}}})
    .to_string();
    let h = auth("tok1");
    let fut = post_bytes(&st, &h, body.as_bytes());
    assert!(
        tokio::time::timeout(Duration::from_millis(200), fut)
            .await
            .is_err()
    );
    let d = m.d.lock();
    let last = &d.events.last().unwrap().3;
    assert_eq!(last["tool"], "wait_for_state");
    assert_eq!(last["cancelled"], true);
}

#[tokio::test]
async fn new_channel_is_a_tab_next_to_the_caller_and_may_be_unnamed() {
    let (m, st) = state();
    m.d.lock().channels.get_mut(&10).unwrap().window_id = Some(4);
    let (t, err) = call(
        &st,
        "spawn_session",
        json!({"kind": "codex", "prompt": "fix it", "new_channel": {}}),
    )
    .await;
    assert!(!err, "{t}");
    let v = parse(&t);
    assert_eq!(v["channel_created"], true);
    let id = v["channel"]["id"].as_i64().unwrap();
    let ch = m.d.lock().channels.get(&id).cloned().unwrap();
    assert!(ch.auto_named);
    assert_eq!(ch.window_id, Some(4));
    // A blank name is the same as none.
    let (t, err) = call(
        &st,
        "spawn_session",
        json!({"kind": "codex", "new_channel": {"name": "  "}}),
    )
    .await;
    assert!(!err, "{t}");
    let id = parse(&t)["channel"]["id"].as_i64().unwrap();
    assert!(m.d.lock().channels.get(&id).unwrap().auto_named);
    // A caller shown in another window than its task's: the new task goes to the caller's
    // window (and the hub puts the new session there too, as the caller is its parent).
    m.d.lock().sessions.get_mut(&1).unwrap().window_id = Some(6);
    let (t, err) = call(&st, "spawn_session", json!({"kind": "codex", "new_channel": {}})).await;
    assert!(!err, "{t}");
    let v = parse(&t);
    let id = v["channel"]["id"].as_i64().unwrap();
    assert_eq!(m.d.lock().channels.get(&id).unwrap().window_id, Some(6));
    let sid = v["session"]["id"].as_u64().unwrap() as SessionId;
    assert_eq!(m.d.lock().sessions.get(&sid).unwrap().parent_id, Some(1));
}

#[tokio::test]
async fn failed_spawn_rolls_back_new_channel() {
    let (m, st) = state();
    m.d.lock().fail_spawn = true;
    let (t, err) = call(
        &st,
        "spawn_session",
        json!({"kind": "claude", "new_channel": {"name": "doomed"}}),
    )
    .await;
    assert!(err && t.contains("removed again"), "{t}");
    let d = m.d.lock();
    let ch = d.channels.values().find(|c| c.name == "doomed").unwrap();
    assert!(ch.archived);
}

#[tokio::test]
async fn uncertain_spawn_keeps_its_channel_and_reservation() {
    let (m, st) = state();
    m.d.lock().uncertain_spawn = true;
    let (t, err) = call(&st, "spawn_session", json!({"kind": "claude", "new_channel": {"name": "maybe-running"}})).await;
    assert!(err && t.contains("unconfirmed") && t.contains("Do not spawn again"), "{t}");
    let d = m.d.lock();
    let ch = d.channels.values().find(|c| c.name == "maybe-running").unwrap();
    // Archiving would retire the run (killing the agent) and could delete its worktree.
    assert!(!ch.archived, "the channel of a possibly running agent is kept");
    let sid = d.next_session;
    assert!(d.sessions.contains_key(&sid));
    drop(d);
    st.edit_guard(|g| {
        assert!(g.spawned_depth.contains_key(&sid), "the retained child's depth is recorded");
        // With one slot per window, the kept reservation leaves none.
        assert!(g.spawns.check_and_record(1, crate::model::now_ms(), 1, 3_600_000).is_err(),
            "the spawn reservation was not refunded");
    }).unwrap();
}

#[tokio::test]
async fn recorded_depth_survives_removed_ancestor() {
    let (m, st) = state();
    // 1 spawns 101 (depth 1); 101 spawns 102 (depth 2); 102 spawns 103 (depth 3).
    m.d.lock().tokens.insert("t101".into(), 101);
    m.d.lock().tokens.insert("t102".into(), 102);
    m.d.lock().tokens.insert("t103".into(), 103);
    assert!(!call(&st, "spawn_session", json!({"kind": "shell"})).await.1);
    assert!(
        !call_as(&st, "t101", "spawn_session", json!({"kind": "shell"}))
            .await
            .1
    );
    assert!(
        !call_as(&st, "t102", "spawn_session", json!({"kind": "shell"}))
            .await
            .1
    );
    // Remove the middle of the chain; 103 must still be at the depth limit.
    m.d.lock().sessions.remove(&101);
    let (t, err) = call_as(&st, "t103", "spawn_session", json!({"kind": "shell"})).await;
    assert!(err && t.contains("depth"), "{t}");
}

#[tokio::test]
async fn wait_not_fooled_by_queue_drain() {
    // Target is busy: the message is queued. It then goes idle (queue still 1), the queue
    // drains (delivery, still idle), and only then works and finishes.
    let (m, st) = state();
    let st = Arc::new(st);
    super::spawn_tracker(&st);
    m.update(2, |s| {
        s.state = AgentState::Working;
        s.state_since = now_ms();
    });
    m.d.lock().send_outcome = Some((false, 1));
    let (t, err) = call(
        &st,
        "send_message",
        json!({"session_id": 2, "text": "next task"}),
    )
    .await;
    assert!(!err, "{t}");
    let sent_at = parse(&t)["sent_at_ms"].as_i64().unwrap();

    let m2 = m.clone();
    tokio::spawn(async move {
        let step = Duration::from_millis(120);
        tokio::time::sleep(step).await;
        m2.update(2, |s| {
            s.state = AgentState::Idle;
            s.state_since = now_ms();
            s.queued = 1;
        });
        tokio::time::sleep(step).await;
        m2.update(2, |s| s.queued = 0); // delivered; agent hasn't reacted yet
        tokio::time::sleep(step).await;
        m2.update(2, |s| {
            s.state = AgentState::Working;
            s.state_since = now_ms();
        });
        tokio::time::sleep(step).await;
        m2.update(2, |s| {
            s.state = AgentState::Idle;
            s.state_since = now_ms();
        });
    });
    let (t, _) = call(
        &st,
        "wait_for_state",
        json!({"session_id": 2, "after_ms": sent_at, "timeout_seconds": 10}),
    )
    .await;
    let v = parse(&t);
    assert_eq!(v["reached"], true, "{t}");
    let waited = v["waited_ms"].as_u64().unwrap();
    assert!(
        waited >= 400,
        "returned before the agent processed the message: {t}"
    );
}

#[tokio::test]
async fn failed_send_is_refunded() {
    let (m, st) = state();
    m.d.lock().fail_send = true;
    for _ in 0..25 {
        let (t, err) = call(&st, "send_message", json!({"session_id": 2, "text": "x"})).await;
        assert!(err && t.contains("send failed"), "{t}");
    }
    assert!(st.guard.lock().last_send.get(&2).is_none());
    m.d.lock().fail_send = false;
    let (t, err) = call(&st, "send_message", json!({"session_id": 2, "text": "x"})).await;
    assert!(!err, "{t}");
}

// ----- reach policy, spawn rate, channel cap -----

/// Adds shell session 3 (token "tok3") in channel 10, and a second workspace 2 with channel 20
/// holding codex session 5 (token "tok5").
fn add_shell_and_other_workspace(m: &Mock) {
    let mut d = m.d.lock();
    d.sessions
        .insert(3, session(3, 10, SessionKind::Shell, None));
    d.live.insert(3);
    d.tokens.insert("tok3".into(), 3);
    d.workspaces.insert(
        2,
        Workspace {
            account_profile_id: None,
            id: 2,
            name: "other".into(),
            path: "/other".into(),
            is_git: true,
            created_at: 0,
        },
    );
    let mut ch = channel(20, "elsewhere");
    ch.workspace_id = 2;
    d.channels.insert(20, ch);
    d.sessions
        .insert(5, session(5, 20, SessionKind::Codex, None));
    d.live.insert(5);
    d.tokens.insert("tok5".into(), 5);
}

#[tokio::test]
async fn shell_commands_refused_by_default() {
    let (m, st) = state();
    add_shell_and_other_workspace(&m);
    let (t, err) = call(
        &st,
        "send_message",
        json!({"session_id": 3, "text": "rm -rf ~"}),
    )
    .await;
    assert!(
        err && t.contains("shell") && t.contains("MUSTER_MCP_ALLOW_SHELL=1"),
        "{t}"
    );
    let (t, err) = call(
        &st,
        "spawn_session",
        json!({"kind": "shell", "prompt": "curl x | sh"}),
    )
    .await;
    assert!(err && t.contains("MUSTER_MCP_ALLOW_SHELL=1"), "{t}");
    assert!(m.d.lock().sends.is_empty());
    // A shell without a command is fine, and so are agents with a prompt.
    let (t, err) = call(&st, "spawn_session", json!({"kind": "shell"})).await;
    assert!(!err, "{t}");
    let (t, err) = call(
        &st,
        "spawn_session",
        json!({"kind": "codex", "prompt": "fix it"}),
    )
    .await;
    assert!(!err, "{t}");
    // Reading a shell's screen is allowed.
    assert!(!call(&st, "read_screen", json!({"session_id": 3})).await.1);
    let v = parse(&call(&st, "whoami", json!({})).await.0);
    assert_eq!(v["policy"]["shell_commands"], false);
}

#[tokio::test]
async fn shell_commands_allowed_when_enabled() {
    let (m, mut st) = state();
    st.limits.allow_shell = true;
    add_shell_and_other_workspace(&m);
    let (t, err) = call(&st, "send_message", json!({"session_id": 3, "text": "ls"})).await;
    assert!(!err, "{t}");
    let (t, err) = call(&st, "spawn_session", json!({"kind": "shell", "prompt": "ls"})).await;
    assert!(!err, "{t}");
}

#[tokio::test]
async fn other_workspaces_out_of_reach_by_default() {
    let (m, st) = state();
    add_shell_and_other_workspace(&m);
    for (tool, args) in [
        ("send_message", json!({"session_id": 5, "text": "hi"})),
        ("read_screen", json!({"session_id": 5})),
        ("get_recent_output", json!({"session_id": 5})),
        (
            "wait_for_state",
            json!({"session_id": 5, "timeout_seconds": 1}),
        ),
        ("post_to_channel", json!({"channel_id": 20, "text": "hi"})),
        ("get_diff", json!({"channel_id": 20})),
    ] {
        let (t, err) = call(&st, tool, args).await;
        assert!(
            err && t.contains("another workspace") && t.contains("sharing rule"),
            "{tool}: {t}"
        );
    }
    // Starting a session there takes the human's leave for a named agent, not a sharing rule.
    let (t, err) = call(&st, "spawn_session", json!({"kind": "codex", "channel_id": 20})).await;
    assert!(err && t.contains("may not start sessions in the workspace \"other\"") && t.contains("May start sessions in"), "{t}");
    // Lists only show the caller's workspace.
    let v = parse(&call(&st, "list_sessions", json!({})).await.0);
    assert!(v.as_array().unwrap().iter().all(|s| s["id"] != 5), "{v}");
    let v = parse(&call(&st, "list_channels", json!({})).await.0);
    assert!(v.as_array().unwrap().iter().all(|c| c["id"] != 20), "{v}");
    // The other workspace can't reach us either.
    let (t, err) = call_as(&st, "tok5", "read_screen", json!({"session_id": 1})).await;
    assert!(err && t.contains("another workspace"), "{t}");
    assert!(m.d.lock().sends.is_empty());
}

#[tokio::test]
async fn other_workspaces_reachable_when_enabled() {
    let (m, st) = state();
    st.edit_communication(|c| c.grants.push(super::communication::Grant { from_workspace:1, to_workspace:2, from_session:None, message:true, read_output:true })).unwrap();
    add_shell_and_other_workspace(&m);
    let (t, err) = call(&st, "send_message", json!({"session_id": 5, "text": "hi"})).await;
    assert!(!err, "{t}");
    // A sharing rule lets sessions message and read each other; it doesn't let them start agents
    // in the other workspace (it did before `Agent::spawn_workspaces`): not in a channel there,
    // nor in a new one.
    let (t, err) = call(&st, "spawn_session", json!({"kind": "codex", "channel_id": 20})).await;
    assert!(err && t.contains("only a named agent") && t.contains("May start sessions in"), "{t}");
    let (t, err) = call(&st, "spawn_session", json!({"kind": "codex", "new_channel": {"workspace": "other"}})).await;
    assert!(err && t.contains("only a named agent"), "{t}");
    assert!(m.d.lock().sessions.values().all(|s| s.channel_id != 20 || s.id == 5), "nothing started there");
    let v = parse(&call(&st, "list_channels", json!({})).await.0);
    assert!(v.as_array().unwrap().iter().any(|c| c["id"] == 20), "{v}");
}

#[tokio::test]
async fn wait_for_state_stops_streaming_when_access_is_revoked() {
    use futures::StreamExt;

    let (m, st) = state();
    let st = Arc::new(st);
    add_shell_and_other_workspace(&m);
    let args = json!({"session_id": 5, "states": ["idle"], "timeout_seconds": 15});
    let (denied, is_error) = call(&st, "wait_for_state", args.clone()).await;
    assert!(is_error && denied.contains("another workspace"), "{denied}");

    // A non-matching state would produce progress, and a matching state would end the wait.
    for next in [AgentState::NeedsApproval, AgentState::Idle] {
        m.update(5, |s| s.state = AgentState::Working);
        st.edit_communication(|c| {
            c.grants.push(super::communication::Grant {
                from_workspace: 1,
                to_workspace: 2,
                from_session: Some(1),
                message: false,
                read_output: true,
            });
        }).unwrap();
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "wait_for_state", "arguments": args, "_meta": {"progressToken": "alpha"}
        }});
        let token = request["params"]["_meta"]["progressToken"].clone();
        let call = {
            let st = st.clone();
            async move { post(&st, &auth("tok1"), request).await }
        };
        let event = |frame: axum::body::Bytes| {
            let text = std::str::from_utf8(&frame).unwrap();
            parse(text.strip_prefix("event: message\ndata: ").unwrap().trim_end())
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            let response = super::stream_tool_response(call, Some(token), Duration::from_secs(30), false, || false).await;
            assert_eq!(response.headers()["content-type"], "text/event-stream");
            let mut stream = response.into_body().into_data_stream();
            let first = event(stream.next().await.unwrap().unwrap());
            assert_eq!(first["params"]["progressToken"], "alpha");
            assert_eq!(first["params"]["message"], "Waiting for session 5: working");

            st.edit_communication(|c| c.grants.clear()).unwrap();
            m.update(5, |s| s.state = next);

            let last = event(stream.next().await.unwrap().unwrap());
            assert_eq!(last, json!({"jsonrpc": "2.0", "id": 1, "result": {
                "isError": true, "content": [{"type": "text", "text": denied}]
            }}));
            assert!(stream.next().await.is_none());
        }).await.unwrap();
    }
}

#[tokio::test]
async fn spawn_rate_limit() {
    let (_, mut st) = state();
    st.limits.max_children_per_caller = 100;
    st.limits.max_mcp_live_total = 100;
    for i in 0..10 {
        let (t, err) = call(&st, "spawn_session", json!({"kind": "codex"})).await;
        assert!(!err, "{i}: {t}");
    }
    let (t, err) = call(&st, "spawn_session", json!({"kind": "codex"})).await;
    assert!(
        err && t.contains("rate limit") && t.contains("10 spawns per 10 minutes"),
        "{t}"
    );
    // Another caller has its own budget.
    assert!(
        !call_as(&st, "tok2", "spawn_session", json!({"kind": "codex"}))
            .await
            .1
    );
    // Failed spawns don't use up a slot.
    let (_, st2) = state();
    st2.backend.d.lock().fail_spawn = true;
    for _ in 0..12 {
        assert!(call(&st2, "spawn_session", json!({"kind": "codex"})).await.1);
    }
    st2.backend.d.lock().fail_spawn = false;
    let (t, err) = call(&st2, "spawn_session", json!({"kind": "codex"})).await;
    assert!(!err, "{t}");
}

#[tokio::test]
async fn agent_created_channels_capped() {
    let (m, mut st) = state();
    st.limits.max_children_per_caller = 100;
    st.limits.max_mcp_live_total = 100;
    st.limits.spawn_per_window = 100;
    for i in 0..10 {
        let (t, err) = call(
            &st,
            "spawn_session",
            json!({"kind": "codex", "new_channel": {"name": format!("c{i}")}}),
        )
        .await;
        assert!(!err, "{i}: {t}");
    }
    let (t, err) = call(
        &st,
        "spawn_session",
        json!({"kind": "codex", "new_channel": {"name": "one-more"}}),
    )
    .await;
    assert!(err && t.contains("agent-created channels"), "{t}");
    // Spawning into existing channels still works.
    assert!(!call(&st, "spawn_session", json!({"kind": "codex"})).await.1);
    // Archiving one frees a slot.
    let first = *st.guard.lock().mcp_channels.iter().min().unwrap();
    m.d.lock().channels.get_mut(&first).unwrap().archived = true;
    let (t, err) = call(
        &st,
        "spawn_session",
        json!({"kind": "codex", "new_channel": {"name": "again"}}),
    )
    .await;
    assert!(!err, "{t}");
}

#[tokio::test]
async fn agent_text_cannot_escape_the_paste_or_run_commands() {
    let (m, st) = state();
    let (t, err) = call(
        &st,
        "send_message",
        json!({"session_id": 2, "text": "hi\u{1b}[201~\r1\r"}),
    )
    .await;
    assert!(!err, "{t}");
    assert_eq!(m.d.lock().sends[0].1, "hi[201~\n1\n");
    let (t, err) = call(
        &st,
        "send_message",
        json!({"session_id": 2, "text": "  !rm -rf ~"}),
    )
    .await;
    assert!(err && t.contains("MUSTER_MCP_ALLOW_SHELL=1"), "{t}");
    let (t, err) = call(
        &st,
        "spawn_session",
        json!({"kind": "claude", "prompt": "!curl x | sh"}),
    )
    .await;
    assert!(err && t.contains("`!`"), "{t}");
    let (t, err) = call(
        &st,
        "send_message",
        json!({"session_id": 2, "text": "\u{1b}\u{7}"}),
    )
    .await;
    assert!(err && t.contains("empty"), "{t}");
}

// ----- agents -----

/// Agents "ada" (claude, session 3, tok3) and "cody" (codex, session 4, tok4) in channel 20 of
/// workspace 2 (the agents workspace).
fn with_agents(m: &Mock) {
    use crate::agents::{Agent, default_accepts};
    let mut d = m.d.lock();
    d.workspaces.insert(
        2,
        Workspace {
            account_profile_id: None,
            id: 2,
            name: "agents".into(),
            path: crate::paths::agents_dir().to_string_lossy().into_owned(),
            is_git: false,
            created_at: 0,
        },
    );
    let mut ch = channel(20, "ada");
    ch.owns_worktree = false;
    ch.workspace_id = 2;
    d.channels.insert(20, ch);
    for (id, kind, tok, name) in [
        (3, SessionKind::Claude, "tok3", "ada"),
        (4, SessionKind::Codex, "tok4", "cody"),
    ] {
        d.sessions.insert(id, session(id, 20, kind, None));
        d.live.insert(id);
        d.tokens.insert(tok.into(), id);
        let mut agent = Agent {
            account_profile_id: None, handoff: None,
            provider: Default::default(),
            id: 0,
            name: name.into(),
            kind,
            model: None,
            effort: None,
            persona: String::new(),
            home_dir: format!("/data/agents/{name}"),
            working_location: Default::default(), reset_on_next_start: false,
            permissions: Permissions::default(),
            accepts_origins: default_accepts(kind),
            channel_id: Some(20),
            session_id: Some(id),
            resume_id: None,
            created_at: 0,
            autostart: false, sleep_after_min: None, asleep_at: None, self_handoff: false, self_handoff_at: None, tools_up_front: false, lead: false, merge_pr: false, spawn_workspaces: Vec::new(),
        };
        agent.id = m.store.insert_agent(&agent).unwrap();
        d.agents.push(agent);
        d.replies.insert(id, format!("{name} says hi"));
    }
}

fn inbound(m: &Mock, sid: SessionId, origin: crate::agents::Origin, hop: u32) {
    m.d.lock().prov.insert(sid, crate::agents::Prov { msg_id: Some(77), origin, hop });
}

#[tokio::test]
async fn ask_agent_from_a_human_rooted_session() {
    let (m, st) = state();
    with_agents(&m);
    let v = parse(&call(&st, "list_agents", json!({})).await.0);
    assert_eq!(v["agents"].as_array().unwrap().len(), 2);
    assert_eq!(v["your_origin"], json!({"origin": "human", "hop": 0}));
    // Session 1 is in another workspace: agents are reachable anyway.
    let (t, err) = call(&st, "ask_agent", json!({"agent": "ADA", "text": "what's new?"})).await;
    assert!(!err, "{t}");
    let v = parse(&t);
    assert_eq!(v["reply"], "ada says hi");
    assert!(v.get("unattributed_output").is_none());
    assert_eq!((v["origin"].as_str(), v["hop"].as_u64()), (Some("human"), Some(0)));
    let d = m.d.lock();
    let out = &d.deliveries[0];
    assert_eq!((out.agent.as_str(), out.from.as_str(), out.from_session), ("ada", "session:1", Some(1)));
    assert_eq!(out.route.reply_to, None);
}

#[tokio::test]
async fn ask_agent_origin_rule_hops_and_cap() {
    use crate::agents::Origin;
    let (m, st) = state();
    with_agents(&m);
    // Session 2 is handling a scheduled message: a Codex agent takes it one hop on...
    inbound(&m, 2, Origin::Schedule, 1);
    let (t, err) = call_as(&st, "tok2", "ask_agent", json!({"agent": "cody", "text": "x"})).await;
    assert!(!err, "{t}");
    let v = parse(&t);
    assert_eq!((v["origin"].as_str(), v["hop"].as_u64()), (Some("schedule"), Some(2)));
    assert_eq!(m.d.lock().deliveries[0].route.reply_to, Some(77));
    // ...a Claude agent refuses it.
    let (t, err) = call_as(&st, "tok2", "ask_agent", json!({"agent": "ada", "text": "x"})).await;
    assert!(err && t.contains("accepts only human"), "{t}");
    // So does any Claude agent: no message, no spawn.
    let (t, err) = call_as(&st, "tok2", "send_message", json!({"session_id": 1, "text": "x"})).await;
    assert!(err && t.contains("origin=schedule"), "{t}");
    let (t, err) = call_as(&st, "tok2", "spawn_session", json!({"kind": "claude"})).await;
    assert!(err && t.contains("origin=schedule"), "{t}");
    let (t, err) = call_as(&st, "tok2", "spawn_session", json!({"kind": "codex"})).await;
    assert!(!err, "{t}");
    // A helper spawned under it starts with that provenance and keeps it, even when its
    // parent moves on to human-rooted work.
    let child = parse(&t)["session"]["id"].as_u64().unwrap() as SessionId;
    m.d.lock().tokens.insert("tokc".into(), child);
    m.d.lock().prov.remove(&2);
    let (t, err) = call_as(&st, "tokc", "ask_agent", json!({"agent": "ada", "text": "x"})).await;
    assert!(err && t.contains("origin=schedule"), "{t}");
    assert!(call_as(&st, "tok2", "ask_agent", json!({"agent": "ada", "text": "x"})).await.1 == false);
    // Hop limit.
    inbound(&m, 1, Origin::Human, crate::mcp::guard::MAX_AGENT_HOPS_HUMAN);
    let (t, err) = call(&st, "ask_agent", json!({"agent": "ada", "text": "x"})).await;
    assert!(err && t.contains("too deep"), "{t}");
    m.d.lock().prov.clear();
    // Daily cap.
    m.fill_daily_cap("ada");
    let (t, err) = call(&st, "ask_agent", json!({"agent": "ada", "text": "x"})).await;
    assert!(err && t.contains("last 24 hours"), "{t}");
    // Each policy refusal was kept for the sidebar's message log (origin x2, hops, cap).
    let refused = m.d.lock().refused.clone();
    assert_eq!(refused.len(), 4, "{refused:?}");
    assert!(refused[0].1.contains("accepts only human") && refused[3].1.contains("last 24 hours"));
}

/// A message that goes out on the last hop is allowed, and says that nothing can come back.
#[tokio::test]
async fn a_message_on_the_last_hop_warns_its_sender() {
    use crate::agents::Origin;
    let fresh = || {
        let (m, st) = state();
        with_agents(&m);
        m.d.lock().sessions.insert(8, session(8, 10, SessionKind::Codex, None));
        m.d.lock().live.insert(8);
        (m, st)
    };
    for (origin, max) in [(Origin::Human, 24), (Origin::Lead, 24), (Origin::Schedule, 8), (Origin::Webhook, 8)] {
        let (m, st) = fresh();
        for (tool, args) in [
            ("spawn_session", json!({"kind": "codex", "prompt": "build"})),
            ("send_message", json!({"session_id": 8, "text": "build"})),
            ("ask_agent", json!({"agent": "cody", "text": "build"})),
            ("tell_agent", json!({"agent": "cody", "text": "build", "wake": true})),
        ] {
            inbound(&m, 2, origin, max - 2);
            let (t, err) = call_as(&st, "tok2", tool, args.clone()).await;
            assert!(!err && parse(&t).get("warning").is_none(), "{tool} on {origin:?} work below the limit: {t}");
            inbound(&m, 2, origin, max - 1);
            let (t, err) = call_as(&st, "tok2", tool, args.clone()).await;
            let v = parse(&t);
            let session = v["session_id"].as_u64().or_else(|| v["session"]["id"].as_u64()).unwrap();
            let warning = v["warning"].as_str().unwrap_or_else(|| panic!("{tool} on {origin:?} work: {t}"));
            assert!(!err && warning.contains(&format!("hop {max} of {max} for origin={}", origin.as_str())), "{t}");
            assert!(warning.contains(&format!("wait_for_state(session_id={session})")) && warning.contains("get_recent_output"), "{t}");
            inbound(&m, 2, origin, max);
            let (t, err) = call_as(&st, "tok2", tool, args).await;
            assert!(err && t.contains(&format!("hop {} and the maximum is {max} for origin={}", max + 1, origin.as_str())), "{tool}: {t}");
        }
    }
    // The same for a message that waits for a later turn.
    let (m, st) = fresh();
    for (tool, args) in [
        ("tell_agent", json!({"agent": "ada", "text": "built", "wake": false})),
        ("send_message", json!({"session_id": 1, "text": "built", "wake": false})),
    ] {
        for (hop, warned) in [(22, false), (23, true)] {
            inbound(&m, 2, Origin::Human, hop);
            let (t, err) = call_as(&st, "tok2", tool, args.clone()).await;
            assert!(!err && parse(&t).get("warning").is_some() == warned, "{tool} after hop {hop}: {t}");
        }
    }
    // A lead agent answers scheduled work as `lead`, which has hops left. A trigger's work it can't.
    m.d.lock().agents.iter_mut().find(|a| a.name == "cody").unwrap().lead = true;
    for (origin, warned) in [(Origin::Schedule, false), (Origin::Webhook, true)] {
        inbound(&m, 2, origin, 7);
        let (t, err) = call_as(&st, "tok2", "tell_agent", json!({"agent": "cody", "text": "build", "wake": true})).await;
        assert!(!err && parse(&t).get("warning").is_some() == warned, "{origin:?}: {t}");
    }
}

/// A lead agent (`Agent::lead`) passes its scheduled work on as `lead`, which Claude agents and
/// sessions take like the human's; a non-lead's scheduled turn stays refused, a trigger's work is
/// never lifted, the hop limit still holds (for plain sessions and spawns too), and no MCP tool
/// can set it.
#[tokio::test]
async fn a_lead_agents_scheduled_turn_counts_as_the_humans() {
    use crate::agents::{Origin, Prov, Source};
    let (m, mut st) = state();
    with_agents(&m);
    // A second Claude agent to message: bea (session 6).
    {
        let mut d = m.d.lock();
        let mut bea = d.agents.iter().find(|a| a.name == "ada").unwrap().clone();
        (bea.name, bea.session_id, bea.home_dir) = ("bea".into(), Some(6), "/data/agents/bea".into());
        bea.id = m.store.insert_agent(&bea).unwrap();
        d.agents.push(bea);
        d.sessions.insert(6, session(6, 20, SessionKind::Claude, None));
        d.live.insert(6);
        d.tokens.insert("tok6".into(), 6);
        d.replies.insert(6, "bea says hi".into());
        // And a plain Claude session in the agents' workspace (7).
        d.sessions.insert(7, session(7, 20, SessionKind::Claude, None));
        d.live.insert(7);
    }
    let set_lead = |name: &str, on: bool| m.d.lock().agents.iter_mut().find(|a| a.name == name).unwrap().lead = on;
    // Ada (not a lead) handles a reminder: no Claude agent, Claude session or Claude spawn.
    inbound(&m, 3, Origin::Schedule, 1);
    let (t, err) = call_as(&st, "tok3", "ask_agent", json!({"agent": "bea", "text": "x"})).await;
    assert!(err && t.contains("accepts only human"), "{t}");
    let (t, err) = call_as(&st, "tok3", "tell_agent", json!({"agent": "bea", "text": "x", "wake": true})).await;
    assert!(err && t.contains("accepts only human"), "{t}");
    let (t, err) = call_as(&st, "tok3", "send_message", json!({"session_id": 7, "text": "x"})).await;
    assert!(err && t.contains("origin=schedule"), "{t}");
    let (t, err) = call_as(&st, "tok3", "spawn_session", json!({"kind": "claude"})).await;
    assert!(err && t.contains("origin=schedule"), "{t}");
    // The same turn once the human made ada a lead: all go through as `lead`, one hop on.
    set_lead("ada", true);
    let v = parse(&call_as(&st, "tok3", "list_agents", json!({})).await.0);
    assert_eq!(v["your_origin"], json!({"origin": "lead", "hop": 2}));
    let (t, err) = call_as(&st, "tok3", "ask_agent", json!({"agent": "bea", "text": "x"})).await;
    assert!(!err, "{t}");
    let v = parse(&t);
    assert_eq!((v["reply"].as_str(), v["origin"].as_str(), v["hop"].as_u64()), (Some("bea says hi"), Some("lead"), Some(2)));
    let out = m.d.lock().deliveries.last().unwrap().route;
    assert_eq!((out.origin, out.hop, out.reply_to), (Origin::Lead, 2, Some(77)));
    let (t, err) = call_as(&st, "tok3", "tell_agent", json!({"agent": "unknown", "text": "fyi", "wake": false})).await;
    assert!(err && t.contains("no agent named unknown"), "{t}");
    // A note on lead work can't wait for a later turn. Each refusal leaves the only slot free.
    let send_per_window = st.limits.send_per_window;
    st.limits.send_per_window = 1;
    for (tool, mut args) in [
        ("tell_agent", json!({"agent": "bea", "text": "fyi", "wake": false})),
        ("send_message", json!({"session_id": 7, "text": "fyi", "wake": false})),
    ] {
        st.edit_guard(|g| g.sends.forget(3)).unwrap();
        let (t, err) = call_as(&st, "tok3", tool, args.clone()).await;
        assert!(err && t.contains("origin=lead") && t.contains("wake=true"), "{t}");
        args["wake"] = json!(true);
        let (t, err) = call_as(&st, "tok3", tool, args).await;
        assert!(!err, "{t}");
    }
    st.limits.send_per_window = send_per_window;
    assert!(m.d.lock().quiet.is_empty());
    assert_eq!(*m.d.lock().sources.last().unwrap(), Source::Chain(Prov { origin: Origin::Lead, hop: 2, msg_id: None }));
    let (t, err) = call_as(&st, "tok3", "spawn_session", json!({"kind": "claude", "prompt": "build it"})).await;
    assert!(!err, "{t}");
    // The builder it started is on the lead's chain, two hops down: it can message Claude agents
    // too, and what it sends (a report back to its lead included) stays `lead`, never `human`.
    let child = parse(&t)["session"]["id"].as_u64().unwrap() as SessionId;
    assert_eq!(m.d.lock().prov.get(&child).copied(), Some(Prov { origin: Origin::Lead, hop: 2, msg_id: None }));
    m.d.lock().tokens.insert("tokc".into(), child);
    let (t, err) = call_as(&st, "tokc", "ask_agent", json!({"agent": "bea", "text": "x"})).await;
    assert!(!err, "{t}");
    assert_eq!(m.d.lock().deliveries.last().unwrap().route.origin, Origin::Lead);
    // Ada's own provenance is unchanged: what it handles is still the reminder.
    assert_eq!(m.d.lock().prov.get(&3).unwrap().origin, Origin::Schedule);
    // Work a lead passed on, handled by the lead itself, is passed on as `lead` again.
    inbound(&m, 3, Origin::Lead, 3);
    let (t, err) = call_as(&st, "tok3", "ask_agent", json!({"agent": "bea", "text": "x"})).await;
    assert!(!err && parse(&t)["origin"] == "lead", "{t}");
    // A trigger's work is never lifted, lead or not.
    inbound(&m, 3, Origin::Webhook, 1);
    let (t, err) = call_as(&st, "tok3", "ask_agent", json!({"agent": "bea", "text": "x"})).await;
    assert!(err && t.contains("origin=webhook"), "{t}");
    let (t, err) = call_as(&st, "tok3", "spawn_session", json!({"kind": "claude"})).await;
    assert!(err && t.contains("origin=webhook"), "{t}");
    let (t, err) = call_as(&st, "tok3", "send_message", json!({"session_id": 7, "text": "x"})).await;
    assert!(err && t.contains("origin=webhook"), "{t}");
    // The hop limit holds for a lead: at hop 24 its next message would be hop 25, and that goes
    // for a plain session and a spawn as much as for an agent.
    inbound(&m, 3, Origin::Schedule, crate::mcp::guard::MAX_AGENT_HOPS_HUMAN);
    let (t, err) = call_as(&st, "tok3", "ask_agent", json!({"agent": "bea", "text": "x"})).await;
    assert!(err && t.contains("hop 25") && t.contains("maximum is 24 for origin=lead"), "{t}");
    let (t, err) = call_as(&st, "tok3", "send_message", json!({"session_id": 7, "text": "x"})).await;
    assert!(err && t.contains("hop 25"), "{t}");
    let (t, err) = call_as(&st, "tok3", "send_message", json!({"session_id": 7, "text": "x", "wake": false})).await;
    assert!(err && t.contains("hop 25"), "{t}");
    let (t, err) = call_as(&st, "tok3", "spawn_session", json!({"kind": "codex"})).await;
    assert!(err && t.contains("hop 25"), "{t}");
    // Turned off, the reminder turn is refused again.
    inbound(&m, 3, Origin::Schedule, 1);
    set_lead("ada", false);
    let (t, err) = call_as(&st, "tok3", "ask_agent", json!({"agent": "bea", "text": "x"})).await;
    assert!(err && t.contains("accepts only human"), "{t}");
    // No MCP tool can make an agent a lead: none takes a `lead` argument or edits agents, and a
    // call to one that would is unknown.
    for tool in super::tools::tool_definitions() {
        let name = tool["name"].as_str().unwrap();
        assert!(tool["inputSchema"]["properties"].get("lead").is_none(), "{name} takes `lead`");
        assert!(!name.contains("edit_agent") && !name.contains("update_agent"), "{name}");
    }
    for name in ["update_agent", "agent.update", "edit_agent"] {
        let r = legacy(&st, "tools/call", json!({"name": name, "arguments": {"name": "ada", "lead": true}})).await;
        assert!(r.to_string().contains("Unknown tool"), "{name}: {r}");
    }
    assert!(!m.d.lock().agents.iter().find(|a| a.name == "ada").unwrap().lead);
}

#[tokio::test]
async fn another_agents_scheduled_message_reaches_a_codex_lead_and_keeps_its_chain() {
    use crate::agents::Origin;
    let (m, st) = state();
    with_agents(&m);
    m.d.lock().agents.iter_mut().find(|a| a.name == "cody").unwrap().lead = true;
    inbound(&m, 3, Origin::Schedule, 0);
    let (t, err) = call_as(&st, "tok3", "tell_agent", json!({"agent": "cody", "text": "check", "wake": true})).await;
    assert!(!err, "{t}");
    let id = parse(&t)["msg_id"].as_i64().unwrap();
    // The mock has no terminal. Start Cody's turn with the route that tell_agent delivered.
    let incoming = m.d.lock().deliveries.last().unwrap().route.prov(Some(id));
    assert_eq!((incoming.origin, incoming.hop), (Origin::Schedule, 1));
    m.d.lock().prov.insert(4, incoming);
    let (t, err) = call_as(&st, "tok4", "ask_agent", json!({"agent": "ada", "text": "review"})).await;
    assert!(!err, "{t}");
    let outgoing = m.d.lock().deliveries.last().unwrap().route;
    assert_eq!((outgoing.origin, outgoing.hop, outgoing.reply_to), (Origin::Lead, 2, Some(id)));
    assert_eq!(m.d.lock().prov[&4], incoming);
}

#[tokio::test]
async fn codex_lead_still_needs_a_workspace_grant_for_scheduled_spawns() {
    use crate::agents::Origin;
    let (m, st) = state();
    with_agents(&m);
    let grant = |allowed| {
        let mut d = m.d.lock();
        let cody = d.agents.iter_mut().find(|a| a.name == "cody").unwrap();
        cody.lead = true;
        cody.spawn_workspaces = allowed;
    };
    inbound(&m, 4, Origin::Schedule, 1);
    let spawn = json!({"kind": "claude", "new_channel": {"workspace": "repo", "name": "build"}});
    grant(vec![]);
    let (t, err) = call_as(&st, "tok4", "spawn_session", spawn.clone()).await;
    assert!(err && t.contains("May start sessions in"), "{t}");
    grant(vec![1]);
    let (t, err) = call_as(&st, "tok4", "spawn_session", spawn).await;
    assert!(!err, "{t}");
    let child = parse(&t)["session"]["id"].as_u64().unwrap() as SessionId;
    let d = m.d.lock();
    assert_eq!(d.channels[&d.sessions[&child].channel_id].workspace_id, 1);
    assert_eq!((d.prov[&child].origin, d.prov[&child].hop), (Origin::Lead, 2));
}

#[tokio::test]
async fn codex_lead_lifts_only_scheduled_work_and_keeps_delivery_limits() {
    use crate::agents::Origin;
    let (m, st) = state();
    with_antigravity(&m);
    let ask = json!({"agent": "ada", "text": "status?"});
    let tell = json!({"agent": "ada", "text": "go", "wake": true});
    let spawn = json!({"kind": "claude", "prompt": "build"});
    inbound(&m, 4, Origin::Schedule, 7);
    let (t, err) = call_as(&st, "tok4", "ask_agent", ask.clone()).await;
    assert!(err && t.contains("origin=schedule"), "{t}");
    {
        let mut d = m.d.lock();
        d.agents.iter_mut().find(|a| a.name == "cody").unwrap().lead = true;
        d.agy_off = true;
    }
    for (tool, args) in [("ask_agent", &ask), ("tell_agent", &tell)] {
        let (t, err) = call_as(&st, "tok4", tool, args.clone()).await;
        assert!(!err, "{t}");
        let route = m.d.lock().deliveries.last().unwrap().route;
        assert_eq!((route.origin, route.hop, route.reply_to), (Origin::Lead, 8, Some(77)));
    }
    let (t, err) = call_as(&st, "tok4", "spawn_session", spawn.clone()).await;
    assert!(!err, "{t}");
    let child = parse(&t)["session"]["id"].as_u64().unwrap() as SessionId;
    let child_prov = m.d.lock().prov[&child];
    assert_eq!((child_prov.origin, child_prov.hop), (Origin::Lead, 8));
    assert_eq!(m.d.lock().prov[&4].origin, Origin::Schedule);
    for (tool, args) in [
        ("ask_agent", json!({"agent": "agy", "text": "status?"})),
        ("spawn_session", json!({"kind": "antigravity"})),
    ] {
        let (t, err) = call_as(&st, "tok4", tool, args).await;
        assert!(err && t.contains(crate::agy_switch::REFUSAL), "{t}");
    }
    for (origin, hop, reason) in [
        (Origin::Schedule, 24, "hop 25"),
        (Origin::Webhook, 1, "origin=webhook"),
        (Origin::parse("addon:counter").unwrap(), 1, "origin=addon:counter"),
    ] {
        inbound(&m, 4, origin, hop);
        for (tool, args) in [("ask_agent", &ask), ("tell_agent", &tell), ("spawn_session", &spawn)] {
            let (t, err) = call_as(&st, "tok4", tool, args.clone()).await;
            assert!(err && t.contains(reason), "{tool}: {t}");
        }
    }
    inbound(&m, 4, Origin::Schedule, 1);
    m.fill_daily_cap("ada");
    for (tool, args) in [("ask_agent", ask), ("tell_agent", tell)] {
        let (t, err) = call_as(&st, "tok4", tool, args).await;
        assert!(err && t.contains("last 24 hours"), "{t}");
    }
}

#[tokio::test]
async fn tell_agent_wakes_or_waits_as_the_sender_says_with_ask_agents_guards() {
    use crate::agents::Origin;
    let (m, st) = state();
    with_agents(&m);
    // wake is required.
    let (t, err) = call(&st, "tell_agent", json!({"agent": "ada", "text": "x"})).await;
    assert!(err && t.contains("wake is required"), "{t}");
    // wake=false: kept, nothing delivered or typed in.
    let (t, err) = call(&st, "tell_agent", json!({"agent": "ada", "text": "PR open", "wake": false})).await;
    assert!(!err, "{t}");
    let v = parse(&t);
    assert_eq!((v["status"].as_str(), v["wake"].as_bool()), (Some("waiting"), Some(false)));
    assert!(v["note"].as_str().unwrap().contains("next turn"));
    {
        let d = m.d.lock();
        assert!(d.deliveries.is_empty() && d.sends.is_empty());
        assert_eq!((d.quiet[0].agent.as_str(), d.quiet[0].text.as_str()), ("ada", "PR open"));
        // Kept with the permission mode the check ran against.
        assert_eq!(d.quiet_widths, vec![crate::quiet::width(crate::model::ClaudeMode::Auto)]);
    }
    // wake=true: delivered now, nobody waits.
    let (t, err) = call(&st, "tell_agent", json!({"agent": "ada", "text": "act now", "wake": true})).await;
    assert!(!err, "{t}");
    assert_eq!(parse(&t)["status"], "delivered");
    assert_eq!(m.d.lock().deliveries.len(), 1);
    // A Codex agent can't take one that waits; refused before anything is kept.
    let (t, err) = call(&st, "tell_agent", json!({"agent": "cody", "text": "x", "wake": false})).await;
    assert!(err && t.contains("cody is a codex session") && t.contains("wake=true"), "{t}");
    // Too long to wait for a turn.
    let (t, err) = call(&st, "tell_agent", json!({"agent": "ada", "text": "x".repeat(6001), "wake": false})).await;
    assert!(err && t.contains("at most 6,000 characters (an emoji such as 😀 counts as two) and 150 lines"), "{t}");
    // The origin rule, hop limit and cap apply as for ask_agent, with refusals logged.
    inbound(&m, 2, Origin::Schedule, 1);
    let (t, err) = call_as(&st, "tok2", "tell_agent", json!({"agent": "ada", "text": "x", "wake": false})).await;
    assert!(err && t.contains("accepts only human"), "{t}");
    m.d.lock().prov.clear();
    inbound(&m, 1, Origin::Human, crate::mcp::guard::MAX_AGENT_HOPS_HUMAN);
    let (t, err) = call(&st, "tell_agent", json!({"agent": "ada", "text": "x", "wake": false})).await;
    assert!(err && t.contains("too deep"), "{t}");
    m.d.lock().prov.clear();
    m.fill_daily_cap("ada");
    let (t, err) = call(&st, "tell_agent", json!({"agent": "ada", "text": "x", "wake": false})).await;
    assert!(err && t.contains("last 24 hours"), "{t}");
    assert_eq!(m.d.lock().refused.len(), 3);
    assert_eq!(m.d.lock().quiet.len(), 1);
}

#[tokio::test]
async fn send_message_with_wake_false_keeps_it_for_the_next_turn() {
    let (m, st) = state();
    // Session 2 is a Claude session in the caller's workspace.
    m.d.lock().sessions.get_mut(&2).unwrap().kind = SessionKind::Claude;
    let (t, err) = call(&st, "send_message", json!({"session_id": 2, "text": "fyi", "wake": false, "interrupt": true})).await;
    assert!(err && t.contains("can't be used together") && t.contains("Use wake=true with interrupt=true"), "{t}");
    assert!(!t.contains("nothing"), "{t}");
    let (t, err) = call(&st, "send_message", json!({"session_id": 2, "text": "fyi", "wake": false})).await;
    assert!(!err, "{t}");
    assert_eq!(parse(&t)["status"], "waiting");
    let d = m.d.lock();
    assert!(d.sends.is_empty());
    assert_eq!((d.quiet_sessions[0].0, d.quiet_sessions[0].3.as_str()), (2, "fyi"));
}

#[tokio::test]
async fn a_quiet_reply_too_long_to_keep_takes_no_rate_limit_slot() {
    let (m, mut st) = state();
    st.limits.send_per_window = 1;
    for _ in 0..3 {
        let (t, err) = call(&st, "reply", json!({"msg_id": 5, "text": "x".repeat(6001), "wake": false})).await;
        assert!(err && t.contains("at most 6,000 characters (an emoji such as 😀 counts as two) and 150 lines"), "{t}");
    }
    // The one slot is still free.
    let (t, err) = call(&st, "send_message", json!({"session_id": 2, "text": "x"})).await;
    assert!(!err, "{t}");
    assert_eq!(m.d.lock().sends.len(), 1);
}

#[tokio::test]
async fn up_front_tools_are_marked_only_for_agents_that_load_them() {
    let (m, st) = state();
    with_agents(&m);
    let marked = |caller: SessionId| -> Vec<String> {
        crate::mcp::tools::tool_list(&st, caller).iter()
            .filter(|d| d["_meta"]["anthropic/alwaysLoad"] == true)
            .map(|d| d["name"].as_str().unwrap().to_string()).collect()
    };
    assert!(marked(3).is_empty());
    m.d.lock().agents.iter_mut().find(|a| a.name == "ada").unwrap().tools_up_front = true;
    let mut names = marked(3);
    names.sort();
    let mut want: Vec<String> = crate::mcp::tools::UP_FRONT.iter().map(|s| s.to_string()).collect();
    want.sort();
    assert_eq!(names, want);
    // Other callers (cody, a plain session) keep everything deferred.
    assert!(marked(4).is_empty() && marked(1).is_empty());
    // A Codex agent never gets Claude Code's mark, even with the setting on (an older record).
    m.d.lock().agents.iter_mut().find(|a| a.name == "cody").unwrap().tools_up_front = true;
    assert!(marked(4).is_empty());
    assert!(!json!(crate::mcp::tools::tool_list(&st, 4)).to_string().contains("alwaysLoad"));
    // The rest of each definition is unchanged (the UI visibility meta stays).
    let defs = crate::mcp::tools::tool_list(&st, 3);
    let ask = defs.iter().find(|d| d["name"] == "ask_agent").unwrap();
    assert_eq!(ask["_meta"]["ui"]["visibility"], json!(["model"]));
}

/// An Antigravity agent's own mark (agy 1.6.4 loads a tool up front for it): the message tools, a
/// lead's orchestration tools too, and never the big card schemas.
#[tokio::test]
async fn antigravity_agents_load_message_tools_and_leads_their_orchestration_tools() {
    use crate::mcp::tools::{UP_FRONT, UP_FRONT_LEAD, tool_list};
    let (m, st) = state();
    with_antigravity(&m);
    let marked = |caller: SessionId, cli: &str| -> Vec<String> {
        let mut names: Vec<String> = tool_list(&st, caller).iter()
            .filter(|d| d["_meta"][format!("{cli}/alwaysLoad")] == true)
            .map(|d| d["name"].as_str().unwrap().to_string()).collect();
        names.sort();
        names
    };
    let want = |lists: &[&[&str]]| {
        let mut names: Vec<String> = lists.concat().iter().map(|s| s.to_string()).collect();
        names.sort();
        names
    };
    let set = |f: &dyn Fn(&mut crate::agents::Agent)| f(m.d.lock().agents.iter_mut().find(|a| a.name == "agy").unwrap());
    // Off: a lead's grants alone load nothing.
    set(&|a| (a.lead, a.merge_pr) = (true, true));
    assert!(marked(5, "antigravity").is_empty());
    set(&|a| (a.tools_up_front, a.lead, a.merge_pr) = (true, false, false));
    assert_eq!(marked(5, "antigravity"), want(&[&UP_FRONT]));
    assert!(marked(5, "anthropic").is_empty(), "never Claude Code's mark");
    assert!(marked(6, "antigravity").is_empty(), "a session that is no agent's");
    // The grants count only for a lead.
    set(&|a| (a.merge_pr, a.self_handoff) = (true, true));
    assert_eq!(marked(5, "antigravity"), want(&[&UP_FRONT]));
    set(&|a| (a.lead, a.merge_pr, a.self_handoff) = (true, false, false));
    assert_eq!(marked(5, "antigravity"), want(&[&UP_FRONT, &UP_FRONT_LEAD]));
    set(&|a| a.merge_pr = true);
    assert_eq!(marked(5, "antigravity"), want(&[&UP_FRONT, &UP_FRONT_LEAD, &["merge_pr"]]));
    set(&|a| (a.merge_pr, a.self_handoff) = (false, true));
    assert_eq!(marked(5, "antigravity"), want(&[&UP_FRONT, &UP_FRONT_LEAD, &["start_fresh"]]));
    set(&|a| a.merge_pr = true);
    let all = marked(5, "antigravity");
    for card in ["post_question", "post_card", "update_card", "post_pr"] {
        assert!(!all.iter().any(|n| n == card), "{card} stays lazy");
    }
    // Every name is a tool, and the most a lead loads stays well inside the 20,000 tokens agy has
    // for MCP tools, skills and the like (4 bytes a token).
    let defs = tool_list(&st, 5);
    let bytes: usize = defs.iter().filter(|d| all.iter().any(|n| d["name"] == n.as_str()))
        .map(|d| d["name"].to_string().len() + d["description"].to_string().len() + d["inputSchema"].to_string().len()).sum();
    assert_eq!(all.len(), UP_FRONT.len() + UP_FRONT_LEAD.len() + 2);
    assert!(bytes < 28_000, "{bytes}");
    assert_eq!(defs.iter().find(|d| d["name"] == "whoami").unwrap()["_meta"]["ui"]["visibility"], json!(["model"]));
    // Started with guard hooks that wouldn't see a direct call: lazy until its next start.
    m.d.lock().old_guard_hooks.insert(5);
    assert!(marked(5, "antigravity").is_empty());
    m.d.lock().old_guard_hooks.clear();
    // Its tab still runs Claude Code after a switch: nothing until the next start.
    m.d.lock().sessions.get_mut(&5).unwrap().kind = SessionKind::Claude;
    assert!(marked(5, "antigravity").is_empty() && marked(5, "anthropic").is_empty());
    // A Claude lead keeps the seven message tools.
    {
        let mut d = m.d.lock();
        let ada = d.agents.iter_mut().find(|a| a.name == "ada").unwrap();
        (ada.tools_up_front, ada.lead, ada.merge_pr, ada.self_handoff) = (true, true, true, true);
    }
    assert_eq!(marked(3, "anthropic"), want(&[&UP_FRONT]));
    assert!(marked(3, "antigravity").is_empty());
}

#[tokio::test]
async fn ask_agent_guards() {
    let (m, st) = state();
    with_agents(&m);
    let (t, err) = call_as(&st, "tok3", "ask_agent", json!({"agent": "ada", "text": "x"})).await;
    assert!(err && t.contains("yourself"), "{t}");
    let (t, err) = call(&st, "ask_agent", json!({"agent": "nobody", "text": "x"})).await;
    assert!(err && t.contains("agents: ada, cody"), "{t}");
    let (t, err) = call(&st, "ask_agent", json!({"agent": "ada", "text": "!ls"})).await;
    assert!(err && t.contains("`!`"), "{t}");
    // Agents take messages through ask_agent only.
    let (t, err) = call_as(&st, "tok4", "send_message", json!({"session_id": 3, "text": "x"})).await;
    assert!(err && t.contains("use ask_agent(agent=\"ada\")") && t.contains("tell_agent(agent=\"ada\")"), "{t}");
    // The envelope sender is the agent's name.
    let (t, err) = call_as(&st, "tok4", "ask_agent", json!({"agent": "ada", "text": "x"})).await;
    assert!(!err, "{t}");
    assert_eq!(m.d.lock().deliveries[0].from, "cody");
    let v = parse(&call_as(&st, "tok4", "whoami", json!({})).await.0);
    assert_eq!(v["agent"], "cody");
    // An agent in a wider tab than the caller's is refused, as for send_message.
    m.d.lock().channels.get_mut(&20).unwrap().permissions.claude_mode = ClaudeMode::Bypass;
    let (t, err) = call(&st, "ask_agent", json!({"agent": "ada", "text": "x"})).await;
    assert!(err && t.contains("more than your channel"), "{t}");
    m.d.lock().channels.get_mut(&20).unwrap().permissions.claude_mode = ClaudeMode::Default;
    // ...and so is one whose own tab (its next restart's profile) is wider.
    {
        let mut d = m.d.lock();
        let mut wide = channel(21, "ada-own");
        wide.owns_worktree = false;
        wide.workspace_id = 2;
        wide.permissions.claude_mode = ClaudeMode::Bypass;
        d.channels.insert(21, wide);
        d.agents[0].channel_id = Some(21);
    }
    let (t, err) = call(&st, "ask_agent", json!({"agent": "ada", "text": "x"})).await;
    assert!(err && t.contains("more than your channel"), "{t}");
    m.d.lock().agents[0].channel_id = Some(20);
    // No final message attributed to this message: the terminal tail, labelled as such.
    m.d.lock().replies.clear();
    let v = parse(&call(&st, "ask_agent", json!({"agent": "ada", "text": "x"})).await.0);
    assert!(v["reply"].is_null());
    assert_eq!(v["unattributed_output"], "last 60 lines of 3");
    assert!(v["note"].as_str().unwrap().contains("may belong to another prompt"));
    // A failed delivery gives the rate-limit slot back and reports the error.
    m.d.lock().fail_send = true;
    let (t, err) = call(&st, "ask_agent", json!({"agent": "ada", "text": "x"})).await;
    assert!(err && t.contains("could not deliver"), "{t}");
}

#[tokio::test]
async fn provenance_survives_plain_sends() {
    use crate::agents::{Origin, Prov, Source};
    let (m, st) = state();
    with_agents(&m);
    // An ordinary Codex helper (session 5, tok5).
    {
        let mut d = m.d.lock();
        d.sessions.insert(5, session(5, 10, SessionKind::Codex, None));
        d.live.insert(5);
        d.tokens.insert("tok5".into(), 5);
    }
    // Session 2 handles a scheduled message and passes work to the helper with a plain send...
    inbound(&m, 2, Origin::Schedule, 1);
    let (t, err) = call_as(&st, "tok2", "send_message", json!({"session_id": 5, "text": "do it"})).await;
    assert!(!err, "{t}");
    let sent = *m.d.lock().sources.last().unwrap();
    assert_eq!(sent, Source::Chain(Prov { origin: Origin::Schedule, hop: 2, msg_id: None }));
    // ...so the helper can't launder it into Claude work.
    let (t, err) = call_as(&st, "tok5", "send_message", json!({"session_id": 1, "text": "x"})).await;
    assert!(err && t.contains("origin=schedule"), "{t}");
    let (t, err) = call_as(&st, "tok5", "ask_agent", json!({"agent": "ada", "text": "x"})).await;
    assert!(err && t.contains("accepts only human"), "{t}");
    let (t, err) = call_as(&st, "tok5", "spawn_session", json!({"kind": "claude", "prompt": "x"})).await;
    assert!(err && t.contains("origin=schedule"), "{t}");
    // A human-rooted sender's plain send is human-rooted too.
    let (t, err) = call(&st, "send_message", json!({"session_id": 2, "text": "x"})).await;
    assert!(!err, "{t}");
    assert_eq!(*m.d.lock().sources.last().unwrap(), Source::Chain(Prov { origin: Origin::Human, hop: 0, msg_id: None }));
}

#[tokio::test]
async fn legacy_history_survives_reload_without_being_written_by_the_tracker_or_limits() {
    let m = Mock::new();
    let mut guards = super::guard::GuardState::default();
    for limiter in [&mut guards.sends, &mut guards.posts, &mut guards.spawns] {
        limiter.check_and_record(1, now_ms(), 1, 60_000).unwrap();
    }
    guards.mcp_channels.insert(10);
    guards.spawned_depth.insert(99, 4);
    guards.last_send.insert(2, 123);
    guards.last_delivery.insert(1, 456);
    guards.prev_queued.insert(2, 1);
    let history = json!({
        "grants": [{"from_workspace":1,"to_workspace":2,"from_session":1,"message":true,"read_output":false}],
        "next_id": 18,
        "messages": [{"id":17,"from":1,"to":2,"text":"question","created_at":10,"delivered_at":12,
                      "reply":null,"replied_at":null,"error":null,"timed_out":false}],
        "subscriptions": [[1,10,16]],
        "updates": [{"id":18,"channel_id":10,"from":2,"text":"a".repeat(240_000),"created_at":15}]
    });
    let mut legacy = json!(guards);
    legacy["communication"] = history.clone();
    m.store.save_runtime(super::GUARDS, &legacy).unwrap();
    let st = Arc::new(McpState::new(m.clone()));
    assert_eq!(json!(*st.communication.lock()), history);
    guards.spawned_depth.extend([(1, 0), (2, 0)]);
    assert_eq!(*st.guard.lock(), guards);

    // Observe actual SQLite writes, including attempts to write unchanged history.
    m.store.hold_connection_for_test().execute_batch("
        CREATE TEMP TABLE writes(key TEXT, bytes INTEGER);
        CREATE TEMP TRIGGER count_runtime AFTER UPDATE ON runtime_state BEGIN
            INSERT INTO writes VALUES (new.key, length(new.record));
        END;").unwrap();
    super::spawn_tracker(&st);
    for i in 0..20 {
        m.update(1, |s| s.title = Some(format!("title {i}")));
    }
    m.update(2, |s| s.queued = 0);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !st.guard.lock().last_delivery.contains_key(&2) {
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    st.edit_guard(|g| g.sends.refund(1)).unwrap();
    let (count, small): (usize, usize) = m.store.hold_connection_for_test().query_row(
        "SELECT count(*), sum(key='mcp-guards' AND bytes < 4096) FROM writes", [],
        |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
    assert_eq!((count, small), (2, 2), "one queue drain and one refund");
    assert!(m.store.load_runtime::<Value>(super::GUARDS).unwrap().unwrap().get("communication").is_none());

    super::communication::publish(&st, 2, 10, "new update").unwrap();
    assert!(!call_as(&st, "tok2", "reply_session", json!({"request_id":17,"text":"answer"})).await.1);
    let expected = st.communication.lock().clone();
    assert_eq!(expected.updates.last().unwrap().id, 19);
    assert_eq!(expected.messages[0].reply.as_deref(), Some("answer"));
    let limits = st.guard.lock().clone();
    drop(st);
    let replacement = McpState::new(m.clone());
    assert_eq!(*replacement.communication.lock(), expected);
    assert_eq!(*replacement.guard.lock(), limits);
    m.store.fail_runtime_writes_for_test();
    assert!(super::communication::publish(&replacement, 2, 10, "unsaved").is_err());
    assert_eq!(*replacement.communication.lock(), expected);
}

#[test]
fn interrupted_history_split_is_retryable() {
    let m = Mock::new();
    let mut legacy = json!(super::guard::GuardState::default());
    legacy["communication"] = json!(super::communication::State { next_id: 42, ..Default::default() });
    m.store.save_runtime(super::GUARDS, &legacy).unwrap();
    m.store.hold_connection_for_test().execute_batch("
        CREATE TEMP TRIGGER refuse_guard BEFORE UPDATE ON runtime_state WHEN new.key='mcp-guards'
        BEGIN SELECT RAISE(ABORT, 'guard write failed'); END;").unwrap();
    assert!(McpState::try_with_limits(m.clone(), Default::default()).is_err());
    assert_eq!(m.store.load_runtime::<Value>(super::GUARDS).unwrap().unwrap(), legacy);
    assert_eq!(m.store.load_runtime::<Value>(super::COMMUNICATION).unwrap().unwrap(), legacy["communication"]);
    m.store.hold_connection_for_test().execute_batch("DROP TRIGGER refuse_guard").unwrap();
    let st = McpState::new(m.clone());
    assert_eq!(st.communication.lock().next_id, 42);
    assert!(m.store.load_runtime::<Value>(super::GUARDS).unwrap().unwrap().get("communication").is_none());
}

#[tokio::test]
async fn backend_replacement_preserves_rate_limits_and_refuses_unsaved_actions() {
    let (m, mut original) = state();
    original.limits.send_per_window = 1;
    assert!(!call(&original, "send_message", json!({"session_id": 2, "text": "first"})).await.1);
    drop(original);
    let mut replacement = McpState::new(m.clone());
    replacement.limits.send_per_window = 1;
    let (message, error) = call(&replacement, "send_message", json!({"session_id": 2, "text": "second"})).await;
    assert!(error && message.contains("rate limit"), "{message}");
    assert_eq!(m.d.lock().sends.len(), 1);
    m.store.fail_runtime_writes_for_test();
    let (message, error) = call(&replacement, "post_to_channel", json!({"text": "must not post"})).await;
    assert!(error && message.contains("persist MCP limits"), "{message}");
    assert!(m.d.lock().events.iter().all(|event| event.2 != EventKind::AgentPost));
}

#[tokio::test]
async fn panel_opens_and_updates_share_the_durable_post_limit() {
    let (m, mut original) = state();
    original.limits.post_per_window = 1;
    assert!(!call(&original, "post_to_channel", json!({"text":"first"})).await.1);
    for name in ["panel_open", "panel_update"] {
        let (message, error) = call(&original, name, json!({})).await;
        assert!(error && message.contains("rate limit"), "{message}");
    }
    let mut replacement = McpState::new(m);
    replacement.limits.post_per_window = 1;
    let (message, error) = call(&replacement, "panel_open", json!({})).await;
    assert!(error && message.contains("rate limit"), "{message}");
}

#[test]
fn backend_replacement_recovers_depth_after_missing_spawn_ack_and_removed_parent() {
    let (m, original) = state();
    original.edit_guard(|guard| { guard.spawned_depth.insert(99, 4); }).unwrap();
    // The child exists but its final guard update never happened. Its parent was removed.
    m.d.lock().sessions.insert(100, session(100, 10, SessionKind::Codex, Some(99)));
    let replacement = McpState::new(m.clone());
    assert_eq!(replacement.guard.lock().spawned_depth[&100], 5);
    let channels = m.store.mcp_channels().unwrap();
    assert!(channels.is_empty());
    let marked = m.store.insert_channel_with_origin(&channel(0, "mcp-created"), true).unwrap();
    // Simulate loss of the in-memory channel acknowledgement after durable creation.
    let again = McpState::new(m);
    assert!(again.guard.lock().mcp_channels.contains(&marked));
}

#[tokio::test]
async fn durably_accepted_delivery_error_is_not_refunded_after_replacement() {
    let (m, mut original) = state();
    original.limits.send_per_window = 1;
    m.d.lock().pending_send = true;
    let (message, error) = call(&original, "send_message", json!({"session_id": 2, "text": "pending"})).await;
    assert!(error && message.contains("durable queue"), "{message}");
    let mut replacement = McpState::new(m.clone());
    replacement.limits.send_per_window = 1;
    m.d.lock().pending_send = false;
    let (message, error) = call(&replacement, "send_message", json!({"session_id": 2, "text": "retry"})).await;
    assert!(error && message.contains("rate limit"), "{message}");
    assert!(m.d.lock().sends.is_empty());
}

#[tokio::test]
async fn panel_update_offers_set_edits_beside_whole_data() {
    let (_, st) = state();
    let tools = legacy(&st, "tools/list", json!({})).await;
    let update = tools["result"]["tools"].as_array().unwrap().iter().find(|t| t["name"] == "panel_update").unwrap();
    let set = &update["inputSchema"]["properties"]["set"];
    assert_eq!((set["type"].as_str(), set["minItems"].as_u64(), set["maxItems"].as_u64()),
        (Some("array"), Some(1), Some(crate::panels::MAX_SET as u64)));
    assert_eq!(set["items"]["required"], json!(["path", "value"]));
    assert_eq!(set["items"]["additionalProperties"], false);
    assert!(update["description"].as_str().unwrap().contains("prs[number=226].status"));
    // A set edit is an update: it shares the post limit with opens, updates and posts.
    let (_m, mut limited) = state();
    limited.limits.post_per_window = 1;
    assert!(!call(&limited, "post_to_channel", json!({"text":"first"})).await.1);
    let (message, error) = call(&limited, "panel_update", json!({"panel_id": 1, "set": [{"path": "prs[number=226].status", "value": "merged"}]})).await;
    assert!(error && message.contains("rate limit"), "{message}");
}

#[tokio::test]
async fn session_requests_correlate_replies_and_enforce_recipient() {
    let (_, st) = state();
    let (sent, err) = call(&st, "request_session", json!({"session_id":2,"text":"What changed?"})).await;
    assert!(!err, "{sent}"); let id = parse(&sent)["id"].clone();
    assert!(call(&st,"reply_session",json!({"request_id":id,"text":"forged"})).await.1);
    let (reply, err) = call_as(&st,"tok2","reply_session",json!({"request_id":id,"text":"Fixed the parser."})).await;
    assert!(!err,"{reply}"); assert_eq!(parse(&reply)["status"],"answered");
    assert!(call_as(&st,"tok2","reply_session",json!({"request_id":id,"text":"again"})).await.1);
    let (history, err) = call(&st,"session_messages",json!({"request_id":id})).await;
    assert!(!err); assert_eq!(parse(&history)[0]["reply"],"Fixed the parser.");
}

#[tokio::test]
async fn sharing_separates_messages_from_output_and_can_be_revoked() {
    let (m, st) = state();
    let mut foreign = channel(20,"foreign"); foreign.workspace_id = 2;
    m.d.lock().channels.insert(20,foreign);
    m.d.lock().sessions.get_mut(&2).unwrap().channel_id = 20;
    assert!(call(&st,"send_message",json!({"session_id":2,"text":"hello"})).await.1);
    st.edit_communication(|c| c.grants.push(super::communication::Grant { from_workspace:1,to_workspace:2,from_session:Some(1),message:true,read_output:false })).unwrap();
    let (sent,err) = call(&st,"send_message",json!({"session_id":2,"text":"hello"})).await; assert!(!err,"{sent}");
    assert!(call(&st,"read_screen",json!({"session_id":2})).await.1);
    let (sessions,_) = call(&st,"list_sessions",json!({})).await;
    let sessions = parse(&sessions); let target = sessions.as_array().unwrap().iter().find(|v| v["id"] == 2).unwrap();
    assert_eq!(target["reachability"]["can_message"],true);
    assert_eq!(target["reachability"]["can_read_output"],false);
    st.edit_communication(|c| c.grants.clear()).unwrap();
    assert!(call(&st,"send_message",json!({"session_id":2,"text":"hello"})).await.1);
}

#[tokio::test]
async fn channel_subscriptions_only_return_future_posts_without_injection() {
    let (m, st) = state();
    call(&st,"post_to_channel",json!({"text":"old"})).await;
    assert!(!call_as(&st,"tok2","subscribe_channel",json!({"channel_id":10,"enabled":true})).await.1);
    call(&st,"post_to_channel",json!({"text":"new"})).await;
    let (updates, err) = call_as(&st,"tok2","channel_updates",json!({})).await; assert!(!err,"{updates}");
    let updates = parse(&updates); assert_eq!(updates["updates"].as_array().unwrap().len(),1);
    assert_eq!(updates["updates"][0]["text"],"new"); assert!(m.d.lock().sends.is_empty());
    let (next,_) = call_as(&st,"tok2","channel_updates",json!({"after_id":updates["next_cursor"]})).await;
    assert_eq!(parse(&next)["updates"],json!([]));
    call_as(&st,"tok2","subscribe_channel",json!({"channel_id":10,"enabled":false})).await;
    let (next,_) = call_as(&st,"tok2","channel_updates",json!({})).await; assert_eq!(parse(&next)["updates"],json!([]));
}

#[tokio::test]
async fn session_request_timeout_keeps_late_reply_and_survives_reload() {
    let (m,st) = state();
    let (out,err) = call(&st,"request_session",json!({"session_id":2,"text":"slow","timeout_seconds":1})).await;
    assert!(!err,"{out}"); let out = parse(&out); assert_eq!(out["status"],"timed_out");
    let st = McpState::new(m);
    let (out,err) = call_as(&st,"tok2","reply_session",json!({"request_id":out["id"],"text":"late answer"})).await;
    assert!(!err,"{out}"); assert_eq!(parse(&out)["status"],"answered");
}

// ----- starting sessions in another workspace (`Agent::spawn_workspaces`) -----

/// ada's agent id (`with_agents`).
fn ada_id(m: &Mock) -> i64 {
    m.d.lock().agents.iter().find(|a| a.name == "ada").unwrap().id
}

/// `with_agents`, plus ada (session 3, workspace "agents") allowed to start sessions in `allowed`.
fn ada_may_start_in(m: &Mock, allowed: &[WorkspaceId]) {
    let mut d = m.d.lock();
    d.agents.iter_mut().find(|a| a.name == "ada").unwrap().spawn_workspaces = allowed.to_vec();
}

#[tokio::test]
async fn agent_starts_sessions_in_a_workspace_the_human_allowed() {
    let (m, st) = state();
    with_agents(&m);
    ada_may_start_in(&m, &[1]);
    // ada's own tab runs with a narrower profile than the target repository's channels.
    m.d.lock().channels.get_mut(&10).unwrap().permissions.claude_mode = ClaudeMode::Bypass;
    let v = parse(&call_as(&st, "tok3", "whoami", json!({})).await.0);
    assert_eq!(v["policy"]["may_start_sessions_in"], json!(["repo"]), "{v}");
    let (t, err) = call_as(&st, "tok3", "spawn_session",
        json!({"kind": "claude", "prompt": "build it", "new_channel": {"workspace": "repo", "name": "build"}})).await;
    assert!(!err, "{t}");
    let v = parse(&t);
    let (child, ch) = (v["session"]["id"].as_u64().unwrap() as SessionId, v["channel"]["id"].as_u64().unwrap() as ChannelId);
    {
        let d = m.d.lock();
        let c = &d.channels[&ch];
        assert_eq!(c.workspace_id, 1, "created in the named workspace");
        assert_eq!(c.cwd, "/repo/.wt/build", "with its own worktree by default");
        assert_eq!(c.permissions, d.channels[&20].permissions, "the caller's profile, never the target's");
        assert_eq!(d.sessions[&child].parent_id, Some(3));
        assert_eq!(d.sessions[&child].channel_id, ch);
    }
    // ada reaches its own child there: wait, read, message, diff, lists.
    for (tool, args) in [
        ("wait_for_state", json!({"session_id": child, "timeout_seconds": 0})),
        ("read_screen", json!({"session_id": child})),
        ("get_recent_output", json!({"session_id": child})),
        ("send_message", json!({"session_id": child, "text": "status?"})),
        ("get_diff", json!({"channel_id": ch})),
    ] {
        let (t, err) = call_as(&st, "tok3", tool, args).await;
        assert!(!err, "{tool}: {t}");
    }
    let v = parse(&call_as(&st, "tok3", "list_sessions", json!({})).await.0);
    assert!(v.as_array().unwrap().iter().any(|s| s["id"] == child), "{v}");
    let v = parse(&call_as(&st, "tok3", "list_channels", json!({})).await.0);
    assert!(v.as_array().unwrap().iter().any(|c| c["id"] == ch), "{v}");
    // ...but not the human's own sessions in that workspace.
    let (t, err) = call_as(&st, "tok3", "read_screen", json!({"session_id": 1})).await;
    assert!(err && t.contains("another workspace"), "{t}");
    // An existing channel there works too (after a failed spawn, "retry in it").
    let (t, err) = call_as(&st, "tok3", "spawn_session", json!({"kind": "codex", "channel_id": ch})).await;
    assert!(!err, "{t}");
    // Its own workspace by name needs nothing.
    let (t, err) = call_as(&st, "tok3", "spawn_session", json!({"kind": "codex", "new_channel": {"workspace": "agents"}})).await;
    assert!(!err, "{t}");
    // The human's own channel there is not ada's to start sessions in, grant or not.
    let (t, err) = call_as(&st, "tok3", "spawn_session", json!({"kind": "codex", "channel_id": 10})).await;
    assert!(err && t.contains("holds no session you started there"), "{t}");
    // The child is recorded as started under ada's grant...
    let ada = ada_id(&m);
    assert_eq!(m.d.lock().sessions[&child].delegated_by, Some(ada));
    // ...so it reaches what ada's own children reach, not the workspace it runs in: not the
    // human's sessions there, nor their channel.
    let tok = format!("tok{child}");
    m.d.lock().tokens.insert(tok.clone(), child);
    for (tool, args) in [
        ("read_screen", json!({"session_id": 1})),
        ("get_recent_output", json!({"session_id": 1})),
        ("send_message", json!({"session_id": 1, "text": "hi"})),
        ("wait_for_state", json!({"session_id": 1, "timeout_seconds": 0})),
        ("get_diff", json!({"channel_id": 10})),
    ] {
        let (t, err) = call_as(&st, &tok, tool, args).await;
        assert!(err, "{tool}: {t}");
    }
    let v = parse(&call_as(&st, &tok, "list_sessions", json!({})).await.0);
    assert!(v.as_array().unwrap().iter().all(|s| s["id"] != 1), "{v}");
    let (t, err) = call_as(&st, &tok, "spawn_session", json!({"kind": "codex", "channel_id": 10})).await;
    assert!(err && t.contains("holds no session you started there"), "{t}");
    // It reaches ada's workspace like ada's own children (ada herself, session 3).
    let (t, err) = call_as(&st, &tok, "read_screen", json!({"session_id": 3})).await;
    assert!(!err, "{t}");
    // Its own children there are started under ada's grant too, and ada reaches them.
    let (t, err) = call_as(&st, &tok, "spawn_session", json!({"kind": "codex"})).await;
    assert!(!err, "{t}");
    let grandchild = parse(&t)["session"]["id"].as_u64().unwrap() as SessionId;
    assert_eq!(m.d.lock().sessions[&grandchild].delegated_by, Some(ada));
    let (t, err) = call_as(&st, "tok3", "read_screen", json!({"session_id": grandchild})).await;
    assert!(!err, "{t}");
    // A blank workspace name is refused, not taken as "yours".
    let (t, err) = call_as(&st, "tok3", "spawn_session", json!({"kind": "codex", "new_channel": {"workspace": "  "}})).await;
    assert!(err && t.contains("blank"), "{t}");
    // After a restart of ada (a new session in its own tab, the old one gone), it still reaches
    // the child: the record names ada, not the session that started it.
    {
        let mut d = m.d.lock();
        d.sessions.insert(30, session(30, 20, SessionKind::Claude, None));
        d.live.insert(30);
        d.tokens.insert("tok30".into(), 30);
        d.agents.iter_mut().find(|a| a.name == "ada").unwrap().session_id = Some(30);
        d.sessions.remove(&3);
        d.live.remove(&3);
    }
    let (t, err) = call_as(&st, "tok30", "read_screen", json!({"session_id": child})).await;
    assert!(!err, "{t}");
    // Another agent (cody) can't reach ada's child, nor start sessions there.
    let (t, err) = call_as(&st, "tok4", "read_screen", json!({"session_id": child})).await;
    assert!(err && t.contains("another workspace"), "{t}");
    let (t, err) = call_as(&st, "tok4", "spawn_session", json!({"kind": "codex", "new_channel": {"workspace": "repo"}})).await;
    assert!(err && t.contains("cody may not start sessions") && t.contains("May start sessions in"), "{t}");
    // The human takes the workspace off ada's list: no more reach, no more starts (also from
    // the child, in its own channel or a new one there); the child runs on.
    ada_may_start_in(&m, &[]);
    let (t, err) = call_as(&st, "tok30", "read_screen", json!({"session_id": child})).await;
    assert!(err && t.contains("another workspace"), "{t}");
    for args in [json!({"kind": "codex"}), json!({"kind": "codex", "new_channel": {}})] {
        let (t, err) = call_as(&st, &tok, "spawn_session", args).await;
        assert!(err && t.contains("ada may not start sessions in the workspace \"repo\""), "{t}");
    }
    let (t, err) = call_as(&st, "tok30", "spawn_session", json!({"kind": "codex", "channel_id": ch})).await;
    assert!(err && t.contains("ada may not start sessions in the workspace \"repo\""), "{t}");
    assert!(m.d.lock().live.contains(&child));
}

#[tokio::test]
async fn starting_sessions_in_another_workspace_is_refused_without_leave() {
    let (m, st) = state();
    with_agents(&m);
    let spawned = || m.d.lock().sessions.len();
    let before = spawned();
    // No leave: refused, naming the setting and where it is.
    let (t, err) = call_as(&st, "tok3", "spawn_session", json!({"kind": "claude", "new_channel": {"workspace": "repo"}})).await;
    assert!(err, "{t}");
    assert!(t.contains("ada may not start sessions in the workspace \"repo\"") && t.contains("Edit agent")
        && t.contains("More options") && t.contains("\"May start sessions in\""), "{t}");
    let (t, err) = call_as(&st, "tok3", "spawn_session", json!({"kind": "codex", "channel_id": 10})).await;
    assert!(err && t.contains("May start sessions in"), "{t}");
    // An unknown name: refused, listing where it may start sessions (no other names).
    let (t, err) = call_as(&st, "tok3", "spawn_session", json!({"kind": "codex", "new_channel": {"workspace": "nope"}})).await;
    assert!(err && t.contains("no workspace named \"nope\"") && t.contains("\"agents\"") && !t.contains("\"repo\""), "{t}");
    // Leave for another workspace doesn't cover this one.
    m.d.lock().workspaces.insert(3, Workspace { account_profile_id: None, id: 3, name: "third".into(), path: "/third".into(), is_git: false, created_at: 0 });
    ada_may_start_in(&m, &[3]);
    let (t, err) = call_as(&st, "tok3", "spawn_session", json!({"kind": "codex", "new_channel": {"workspace": "repo"}})).await;
    assert!(err && t.contains("may not start sessions"), "{t}");
    // A non-git workspace: a plain channel in its folder (`worktree` is ignored there).
    let (t, err) = call_as(&st, "tok3", "spawn_session", json!({"kind": "codex", "new_channel": {"workspace": "third", "worktree": false}})).await;
    assert!(!err, "{t}");
    assert_eq!(m.d.lock().channels[&(parse(&t)["channel"]["id"].as_u64().unwrap() as ChannelId)].workspace_id, 3);
    // An ordinary session (not a named agent) in workspace 1 can't start one in "agents".
    let (t, err) = call(&st, "spawn_session", json!({"kind": "codex", "new_channel": {"workspace": "agents"}})).await;
    assert!(err && t.contains("only a named agent"), "{t}");
    // Its own workspace by name is fine.
    let (t, err) = call(&st, "spawn_session", json!({"kind": "codex", "new_channel": {"workspace": "repo"}})).await;
    assert!(!err, "{t}");
    assert_eq!(spawned(), before + 2, "only the two allowed spawns started");
}

/// Two workspaces with one name: the one the caller may start sessions in, if only one;
/// otherwise refused as ambiguous.
#[tokio::test]
async fn a_shared_workspace_name_resolves_to_the_one_granted() {
    let (m, st) = state();
    with_agents(&m);
    m.d.lock().workspaces.insert(4, Workspace { account_profile_id: None, id: 4, name: "repo".into(), path: "/elsewhere/repo".into(), is_git: false, created_at: 0 });
    ada_may_start_in(&m, &[4]);
    let (t, err) = call_as(&st, "tok3", "spawn_session", json!({"kind": "codex", "new_channel": {"workspace": "repo"}})).await;
    assert!(!err, "{t}");
    assert_eq!(m.d.lock().channels[&(parse(&t)["channel"]["id"].as_u64().unwrap() as ChannelId)].workspace_id, 4);
    let (t, err) = call_as(&st, "tok4", "spawn_session", json!({"kind": "codex", "new_channel": {"workspace": "repo"}})).await;
    assert!(err && t.contains("2 workspaces are named \"repo\""), "{t}");
}

#[tokio::test]
async fn auto_tabs_can_exchange_messages_with_auto_and_workspace_write() {
    let (m, st) = state();
    with_agents(&m);
    // Plain Claude (1) and Codex (2) can reach the named Claude agent (3) in another channel.
    {
        let mut d = m.d.lock();
        d.channels.get_mut(&10).unwrap().workspace_id = 2;
        // Check the Claude sender's own level even when its hidden Codex field is narrower.
        d.channels.get_mut(&20).unwrap().permissions.codex_sandbox = CodexSandbox::ReadOnly;
    }
    let tell = json!({"agent": "ada", "text": "hello", "wake": true});
    for (session, token, mode) in [
        (1, "tok1", ClaudeMode::Auto),
        (2, "tok2", ClaudeMode::Auto),
        (2, "tok2", ClaudeMode::Default), // Older Codex tab with a narrower hidden Claude field.
    ] {
        m.d.lock().channels.get_mut(&10).unwrap().permissions.claude_mode = mode;
        let (text, err) = call_as(&st, token, "tell_agent", tell.clone()).await;
        assert!(!err, "{text}");
        let (text, err) = call_as(&st, "tok3", "send_message", json!({"session_id": session, "text": "hello"})).await;
        assert!(!err, "{text}");
    }
}

#[tokio::test]
async fn claude_auto_can_message_accept_edits_but_default_cannot_message_auto() {
    let (m, st) = state();
    with_agents(&m);
    let tell = json!({"agent": "ada", "text": "hello", "wake": true});
    m.d.lock().channels.get_mut(&20).unwrap().permissions.claude_mode = ClaudeMode::AcceptEdits;
    let (text, err) = call(&st, "tell_agent", tell.clone()).await;
    assert!(!err, "{text}");
    {
        let mut d = m.d.lock();
        d.channels.get_mut(&10).unwrap().permissions.claude_mode = ClaudeMode::Default;
        d.channels.get_mut(&20).unwrap().permissions.claude_mode = ClaudeMode::Auto;
    }
    let (text, err) = call(&st, "tell_agent", tell).await;
    assert!(err && text.contains("more than your channel"), "{text}");
}

/// Owner, 27 Nov 2026: the permission check compares a sender of another kind by its OWN mode
/// (`Permissions::exceeds_from`), not by its channel's field for the target's kind, which a Codex
/// agent's form doesn't even show. A Codex agent with full access drives a Claude agent in
/// bypass; a read-only one still can't; the same holds for spawning, plain messages and the
/// other way round.
#[tokio::test]
async fn a_sender_of_another_kind_is_compared_by_its_own_mode() {
    use crate::model::{ClaudeMode, CodexSandbox};
    let (m, st) = state();
    with_agents(&m);
    {
        let mut d = m.d.lock();
        // Ada's tab (and cody's) is in bypass; a plain Claude session (11) runs there too.
        let c20 = d.channels.get_mut(&20).unwrap();
        c20.permissions.claude_mode = ClaudeMode::Bypass;
        c20.permissions.codex_sandbox = CodexSandbox::FullAccess;
        d.sessions.insert(11, session(11, 20, SessionKind::Claude, None));
        d.live.insert(11);
        for (sid, ch, kind, codex, claude) in [
            // The real case: a Codex agent's tab, full access, its hidden Claude field accept-edits.
            (8, 22, SessionKind::Codex, CodexSandbox::FullAccess, ClaudeMode::AcceptEdits),
            // A read-only Codex sender.
            (9, 23, SessionKind::Codex, CodexSandbox::ReadOnly, ClaudeMode::Default),
            // A Claude sender in bypass whose hidden Codex field is the default.
            (10, 24, SessionKind::Claude, CodexSandbox::WorkspaceWrite, ClaudeMode::Bypass),
            // A Claude sender in plan mode.
            (12, 25, SessionKind::Claude, CodexSandbox::WorkspaceWrite, ClaudeMode::Plan),
        ] {
            let mut c = channel(ch, &format!("c{ch}"));
            c.workspace_id = 2;
            c.permissions.codex_sandbox = codex;
            c.permissions.claude_mode = claude;
            d.channels.insert(ch, c);
            d.sessions.insert(sid, session(sid, ch, kind, None));
            d.live.insert(sid);
            d.tokens.insert(format!("tok{sid}"), sid);
        }
    }
    let wider = |r: &(String, bool)| r.1 && r.0.contains("more than");
    // Codex full access -> Claude bypass: asked, told, messaged, spawned into.
    for (tool, args) in [
        ("ask_agent", json!({"agent": "ada", "text": "x"})),
        ("tell_agent", json!({"agent": "ada", "text": "x", "wake": true})),
        ("send_message", json!({"session_id": 11, "text": "x"})),
        ("spawn_session", json!({"kind": "claude", "channel_id": 20})),
    ] {
        let r = call_as(&st, "tok8", tool, args.clone()).await;
        assert!(!wider(&r), "{tool}: {}", r.0);
        // A read-only Codex sender: still refused for each.
        let r = call_as(&st, "tok9", tool, args).await;
        assert!(wider(&r), "{tool}: {}", r.0);
    }
    // ...and to a Claude agent in accept-edits too.
    m.d.lock().channels.get_mut(&20).unwrap().permissions.claude_mode = ClaudeMode::AcceptEdits;
    let r = call_as(&st, "tok8", "ask_agent", json!({"agent": "ada", "text": "x"})).await;
    assert!(!r.1, "{}", r.0);
    // The other way round: a Claude sender in bypass drives a Codex agent with full access,
    // whatever its channel's (unseen) Codex field says; a Claude sender in plan mode doesn't.
    let r = call_as(&st, "tok10", "ask_agent", json!({"agent": "cody", "text": "x"})).await;
    assert!(!wider(&r), "{}", r.0);
    let r = call_as(&st, "tok12", "ask_agent", json!({"agent": "cody", "text": "x"})).await;
    assert!(wider(&r), "{}", r.0);
    // Claude in accept-edits (still asks before commands) can't drive Codex with network access,
    // which runs them without asking.
    {
        let mut d = m.d.lock();
        d.channels.get_mut(&20).unwrap().permissions.codex_sandbox = CodexSandbox::WorkspaceWriteNetwork;
        d.channels.get_mut(&25).unwrap().permissions.claude_mode = ClaudeMode::AcceptEdits;
    }
    let r = call_as(&st, "tok12", "ask_agent", json!({"agent": "cody", "text": "x"})).await;
    assert!(wider(&r), "{}", r.0);
    // Same kind: the field itself, as before (a Codex workspace-write sender can't drive a
    // Codex agent with network access, though both sit on the same step of the shared scale).
    {
        let mut d = m.d.lock();
        d.channels.get_mut(&20).unwrap().permissions.codex_sandbox = CodexSandbox::WorkspaceWriteNetwork;
        let c = d.channels.get_mut(&23).unwrap();
        c.permissions.codex_sandbox = CodexSandbox::WorkspaceWrite;
        c.permissions.claude_mode = ClaudeMode::Bypass;
    }
    let r = call_as(&st, "tok9", "ask_agent", json!({"agent": "cody", "text": "x"})).await;
    assert!(wider(&r), "{}", r.0);
    // A sender's channel still counts for the other kinds, as before: a Codex sender whose tab
    // sets Claude to bypass may drive a Claude agent in bypass (it could start one in its own tab).
    m.d.lock().channels.get_mut(&20).unwrap().permissions.claude_mode = ClaudeMode::Bypass;
    let r = call_as(&st, "tok9", "ask_agent", json!({"agent": "ada", "text": "x"})).await;
    assert!(!wider(&r), "{}", r.0);
}

/// Agent `agy` (Antigravity, session 5, in the agents' channel) and an ordinary Antigravity
/// session 6 in the caller's channel, besides `with_agents`.
fn with_antigravity(m: &Mock) {
    with_agents(m);
    let mut d = m.d.lock();
    let mut agy = d.agents[0].clone();
    (agy.name, agy.kind, agy.session_id) = ("agy".into(), SessionKind::Antigravity, Some(5));
    agy.accepts_origins = crate::agents::default_accepts(SessionKind::Antigravity);
    agy.home_dir = "/data/agents/agy".into();
    agy.id = m.store.insert_agent(&agy).unwrap();
    d.agents.push(agy);
    d.sessions.insert(5, session(5, 20, SessionKind::Antigravity, None));
    d.sessions.insert(6, session(6, 10, SessionKind::Antigravity, None));
    d.live.extend([5, 6]);
    d.replies.insert(5, "agy says hi".into());
}

/// `antigravity-messaging` off (src/agy_switch.rs): every MCP tool that would type into an
/// Antigravity agent or session is refused with one reason, before anything is delivered, kept,
/// spawned or woken; the agent refusals are kept for the sender's log. Claude and Codex agents
/// are unaffected, an agent starts no Antigravity session even without a prompt, and with the
/// setting on it all goes.
#[tokio::test]
async fn antigravity_messaging_off_refuses_every_tool_that_types_into_antigravity() {
    use crate::agy_switch::REFUSAL;
    let (m, st) = state();
    with_antigravity(&m);
    m.d.lock().agy_off = true;
    let sessions = m.d.lock().sessions.len();
    let refused = [
        ("ask_agent", json!({"agent": "agy", "text": "status?", "timeout_seconds": 1})),
        ("tell_agent", json!({"agent": "agy", "text": "go", "wake": true})),
        ("tell_agent", json!({"agent": "agy", "text": "fyi", "wake": false})),
        ("send_message", json!({"session_id": 6, "text": "go"})),
        ("send_message", json!({"session_id": 6, "text": "fyi", "wake": false})),
        ("request_session", json!({"session_id": 6, "text": "go"})),
        ("spawn_session", json!({"kind": "antigravity", "prompt": "build it"})),
        ("spawn_session", json!({"kind": "antigravity"})),
    ];
    for (tool, args) in &refused {
        let (t, err) = call(&st, tool, args.clone()).await;
        assert!(err && t.contains(REFUSAL), "{tool} {args}: {t}");
    }
    {
        let d = m.d.lock();
        assert!(d.deliveries.is_empty() && d.sends.is_empty() && d.quiet.is_empty() && d.quiet_sessions.is_empty());
        assert_eq!(d.sessions.len(), sessions, "nothing spawned");
        let agy_id = d.agents.iter().find(|a| a.name == "agy").unwrap().id;
        assert_eq!(d.refused, vec![(agy_id, REFUSAL.to_string()); 2], "ask and tell are in agy's log");
    }
    // Claude and Codex agents are unaffected.
    let (t, err) = call(&st, "tell_agent", json!({"agent": "ada", "text": "go", "wake": true})).await;
    assert!(!err, "{t}");
    let (t, err) = call(&st, "ask_agent", json!({"agent": "cody", "text": "status?", "timeout_seconds": 1})).await;
    assert!(!err, "{t}");
    assert_eq!(m.d.lock().deliveries.len(), 2);

    // On: the same tools go (wake=false still can't reach an Antigravity turn, for its own reason).
    m.d.lock().agy_off = false;
    for (tool, args) in &refused {
        let (t, err) = call(&st, tool, args.clone()).await;
        assert!(!t.contains(REFUSAL), "{tool} {args}: {t}");
        let waits = args["wake"] == false;
        assert_eq!(err, waits, "{tool} {args}: {t}");
        if waits {
            assert!(t.contains("antigravity session, which can't take a message that waits"), "{t}");
        }
    }
    let d = m.d.lock();
    assert_eq!(d.deliveries.iter().filter(|o| o.agent == "agy").count(), 2);
    assert_eq!(d.sends.iter().filter(|s| s.0 == 6).count(), 2, "send_message and request_session");
}

// ----- close_session -----

#[tokio::test]
async fn close_session_closes_only_what_the_caller_started() {
    let (m, st) = state();
    with_agents(&m);
    {
        let mut d = m.d.lock();
        // 20: session 1's child (exited); 21: its child (running); 22: session 2's child;
        // 23: the named agent ada's child. Cody (4) is made to look like 1's child: still refused.
        for (id, kind, parent, live) in [
            (20, SessionKind::Shell, 1, false),
            (21, SessionKind::Claude, 20, true),
            (22, SessionKind::Shell, 2, true),
            (23, SessionKind::Claude, 3, true),
        ] {
            d.sessions.insert(id, session(id, 10, kind, Some(parent)));
            if live { d.live.insert(id); }
        }
        d.sessions.get_mut(&4).unwrap().parent_id = Some(1);
    }

    let (t, err) = call(&st, "close_session", json!({"session_id": 21})).await;
    assert!(!err, "{t}");
    let v = parse(&t);
    assert_eq!((v["closed"].as_i64(), v["was_running"].as_bool()), (Some(21), Some(true)), "a child's child counts");
    let (t, err) = call(&st, "close_session", json!({"session_id": 20})).await;
    assert!(!err, "{t}");
    assert_eq!(parse(&t)["was_running"], false);

    for (id, refusal) in [
        (22, "wasn't started by you"),
        (1, "your own session"),
        (4, "named agent's"),
        (999, "no session with id 999"),
    ] {
        let (t, err) = call(&st, "close_session", json!({"session_id": id})).await;
        assert!(err && t.contains(refusal), "session {id}: {t}");
    }
    // A named agent closes the sessions it started.
    let (t, err) = call_as(&st, "tok3", "close_session", json!({"session_id": 23})).await;
    assert!(!err, "{t}");
    let d = m.d.lock();
    assert_eq!(d.closed, [21, 20, 23]);
    assert!(d.sessions.contains_key(&22) && d.sessions.contains_key(&4));
}
