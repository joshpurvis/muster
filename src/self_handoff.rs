//! Self handoff: a named agent the human promoted asks Muster to start it fresh, from a handoff
//! file it wrote (docs/MCP.md "Self handoff").
//!
//! Long-running agents grow large conversations, and only the human could clear one (`/clear`,
//! then a "resume" line). The owner's decision (15 Nov 2026): agents can be promoted to do it
//! themselves; only the ones the human picks.
//!
//! - The right (`Agent::self_handoff`) is off by default. Only the human turns it on: a click in
//!   Edit agent in Muster's window, or `muster agent edit NAME --self-handoff on` from a terminal
//!   outside every Muster session (`check_grant`, `rpc::owner_terminal`). No MCP tool changes it,
//!   and a call made from inside a session (an agent's, a shell tab's) is refused. Anyone may
//!   turn it off.
//! - A promoted agent (Claude or Antigravity, `supported`) asks with the MCP tool `start_fresh`
//!   (`muster start-fresh FILE` calls it with the session's own token): only for itself, with a
//!   handoff file that exists, is a
//!   regular file and lies inside its home folder or its session's working directory once
//!   symlinks are resolved (`resolve_file`). One request waits at a time per agent; one fresh
//!   start per `MIN_GAP_MS` (30 minutes, this constant).
//! - Muster waits for the turn that asked to end (idle, nothing queued, no draft of the human's in
//!   its input box, for `SETTLE`), types `/clear` (the CLI's own new conversation: its
//!   process and background tasks keep running), waits for the CLI to say the new conversation
//!   started (a `/clear` that never got typed in that time is taken back), then types one prompt
//!   naming the file, saying the agent asked for it and when (`first_prompt`). Both carry the
//!   asking turn's origin at hop zero. A handoff asked while handling scheduled or triggered work
//!   stays that work and never becomes the human's.
//! - Every request, refusal, cancellation, failure and finished handoff is a `system` event in the
//!   agent's tab (`channel.timeline`, data `self_handoff`); a finished or failed one is a notice too.
//! - How the CLI says so: Claude with its SessionStart hook, source `clear` (`cleared_event`).
//!   Antigravity has no such hook; its state callback names the conversation on screen, and `/clear`
//!   always opens one with a new id (agy 1.6.4, checked 2 Jan 2027: idle with the new id about
//!   0.3 s after Enter, also when the old conversation was unused; a command it had started in the
//!   background kept running). So the id differing from the one right before Enter, read after the
//!   last waiting callback (`inject::note_clearing`), says it (`new_conversation`), never the
//!   screen, which looks cleared in other states too.
//! - Antigravity agents need `antigravity-messaging` on (src/agy_switch.rs): `/clear` and the prompt
//!   are Muster's own typing. Off, asking is refused, and a waiting request is cancelled.
//! - Codex agents: not supported yet (granting and asking are refused).
//!
//! - Only the caller session's own processes may ask (`mcp::own_processes`): a session's token sits in
//!   files other programs of the user can read.
//! - `/clear` and the prompt are queued together, the prompt held at the head of the queue until
//!   the new conversation starts, so nothing queued meanwhile goes first
//!   (`inject::enqueue_handoff`). Before every Enter on `/clear` the injector checks again that the
//!   human still allows it and that the prompt still waits to follow it.
//! - A fresh start counts for the rate limit from before `/clear` is typed, and no longer once it
//!   ended with `/clear` known not to have been entered (`settle`).
//! - What was queued is saved with the queue (`Queued`). After a backend restart (`muster reload`)
//!   `recover` goes on from there: the prompt goes only once the new conversation is confirmed,
//!   else it is taken back and the human is told.
//!
//! Known gaps: without session isolation (`MUSTER_ISOLATION=off`) a program an agent detached
//! from its session can't be told from the owner's terminal or window (docs/MCP.md "Self
//! handoff", Limit). A request still waiting for the agent to come to rest is in this backend's
//! memory only, so a backend restart forgets it (the agent can ask again). The file is checked when
//! asked and again before `/clear`, not when the new conversation reads it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agents::{Agent, Origin, Prov, Source};
use crate::hub::{Hub, ServerEvent};
use crate::model::*;

/// The MCP tool's name (`muster start-fresh` calls it).
pub const TOOL: &str = "start_fresh";
/// The rate limit: one fresh start per agent per this long (from the `/clear` Muster typed).
pub const MIN_GAP_MS: i64 = 30 * 60_000;
/// How long the agent must stay idle, with nothing queued, before `/clear` is typed.
const SETTLE: Duration = Duration::from_secs(2);
/// How long a request waits for the agent to come to rest before it is given up.
const WAIT_IDLE_MAX: Duration = Duration::from_secs(2 * 3600);
/// How long Muster waits for the CLI to say it started the new conversation after `/clear`.
const CLEAR_WAIT: Duration = Duration::from_secs(5 * 60);
/// A later backend gives the new conversation at least this long to be reported: callbacks that
/// came while no backend ran are read first.
const RECOVER_WAIT: Duration = Duration::from_secs(30);
/// How long `recover` waits before its first look, so Muster's windows are connected again and see
/// its notices. The prompt is held meanwhile.
const RECOVER_AFTER: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 3 });
/// How often the wait for idle looks again.
const POLL: Duration = Duration::from_millis(250);
/// `from` on the prompts Muster types for a handoff (the timeline's `prompt` events).
const FROM: &str = "self-handoff";

/// Why an agent of another kind can't be promoted, or ask.
pub const UNSUPPORTED: &str = "only Claude and Antigravity agents support self handoff";

/// The kinds of agent that can start themselves fresh (`self_handoff_kinds` in `agents::agent_json`).
pub const KINDS: [SessionKind; 2] = [SessionKind::Claude, SessionKind::Antigravity];

/// Can agents of `kind` start themselves fresh?
pub fn supported(kind: SessionKind) -> bool {
    KINDS.contains(&kind)
}

/// `CLEAR_WAIT`, unless a test shortened it.
fn clear_wait(_hub: &Hub) -> Duration {
    #[cfg(test)]
    if let Some(wait) = *_hub.agents().self_handoff.clear_wait.lock() {
        return wait;
    }
    CLEAR_WAIT
}

/// `MIN_GAP_MS`; a debug build can shorten it for the smoke test.
fn min_gap_ms() -> i64 {
    if cfg!(debug_assertions)
        && let Some(v) = std::env::var("MUSTER_TEST_SELF_HANDOFF_GAP_MS").ok().and_then(|v| v.parse().ok())
    {
        return v;
    }
    MIN_GAP_MS
}

/// Requests waiting for their agent to come to rest: agent id -> when it asked (Unix ms).
#[derive(Default)]
pub struct State {
    pending: Mutex<HashMap<i64, i64>>,
    /// Per session: what the injector entered of its handoff.
    typed: Mutex<HashMap<SessionId, Typed>>,
    /// `CLEAR_WAIT`, shortened by a test.
    #[cfg(test)]
    pub(crate) clear_wait: Mutex<Option<Duration>>,
}

/// What was entered of a session's handoff.
#[derive(Debug, Default, Clone)]
struct Typed {
    /// `/clear`, unless it is known not to have gone in.
    clear: Option<Cleared>,
    prompt: bool,
}

/// Enter on a handoff's `/clear`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Cleared {
    /// When (Unix ms).
    pub at: i64,
    /// The conversation its CLI was in right before. Read then and not when the handoff is queued: the
    /// human may have changed conversations in between.
    pub conversation: Option<String>,
}

/// A handoff whose prompts were queued, saved with the queue (`inject::SessQ`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Queued {
    pub ask: Ask,
    /// When it was counted for the rate limit (`Agent::self_handoff_at`), and the time that replaced.
    counted_at: i64,
    counted_before: Option<i64>,
    /// Enter was pressed on `/clear` (None: never, or it is known not to have gone in).
    #[serde(default)]
    pub cleared: Option<Cleared>,
    /// The prompt was submitted.
    #[serde(default)]
    pub prompted: bool,
}

/// The injector is about to press Enter on session `id`'s `/clear`, or knows that it didn't go in.
pub(crate) fn set_cleared(hub: &Hub, id: SessionId, cleared: Option<Cleared>) {
    hub.agents().self_handoff.typed.lock().entry(id).or_default().clear = cleared;
}

pub(crate) fn cleared(hub: &Hub, id: SessionId) -> Option<Cleared> {
    typed(hub, id).clear
}

/// The injector submitted the prompt of session `id`'s handoff.
pub(crate) fn prompted(hub: &Hub, id: SessionId) {
    hub.agents().self_handoff.typed.lock().entry(id).or_default().prompt = true;
}

fn typed(hub: &Hub, id: SessionId) -> Typed {
    hub.agents().self_handoff.typed.lock().get(&id).cloned().unwrap_or_default()
}

/// Has agent `agent` asked to start itself fresh, waiting for it to rest? (Muster leaves its
/// conversation to that: src/relay.rs `fresh_facts`.)
pub(crate) fn pending(hub: &Hub, agent: i64) -> bool {
    hub.agents().self_handoff.pending.lock().contains_key(&agent)
}

/// Does session `id` still belong to an agent allowed to start itself fresh? The injector asks
/// right before it types a handoff's `/clear`.
pub(crate) fn still_allowed(hub: &Hub, id: SessionId) -> bool {
    hub.agents().by_session(id).is_some_and(|a| a.self_handoff)
}

/// Removes an agent's waiting request when its handoff ends, however it ends.
struct PendingGuard {
    hub: Arc<Hub>,
    agent: i64,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.hub.agents().self_handoff.pending.lock().remove(&self.agent);
    }
}

/// How the human grants the right, for refusals.
pub fn grant_how(name: &str) -> String {
    format!(
        "the human turns it on in Edit agent (More options, \"Can start itself fresh\") in Muster's window, or with \
         `muster agent edit {name} --self-handoff on` in a terminal outside Muster"
    )
}

/// May this `agent.update` turn the right on for `a`? `by_owner`: the call is the human's own
/// (a click in Muster's window, or the CLI from a terminal outside every session).
pub fn check_grant(a: &Agent, by_owner: bool) -> anyhow::Result<()> {
    anyhow::ensure!(supported(a.kind), UNSUPPORTED);
    anyhow::ensure!(
        by_owner,
        "only the human can let {} start itself fresh: {}. This call came from inside a Muster session (an agent, or a \
         shell tab), from a script, or from a program Muster can't identify, so it may be an agent's",
        a.name,
        grant_how(&a.name)
    );
    Ok(())
}

/// The section a promoted agent's CLAUDE.md or AGENTS.md gets (`agents::persona_text_for`).
/// Antigravity reaches Muster's tools through its `call_mcp_tool` (src/adapters/antigravity.rs).
pub fn persona_section(kind: SessionKind) -> String {
    let call = if kind == SessionKind::Antigravity {
        format!("Call the muster tool `{TOOL}` using `call_mcp_tool` (ServerName `muster`, ToolName `{TOOL}`, Arguments \
            `{{\"file\": \"<path>\"}}`), or run `muster start-fresh <path>`")
    } else {
        format!("Call the muster MCP tool `{TOOL}` with its path (or run `muster start-fresh <path>`)")
    };
    format!(
        "\n## Starting fresh\n\n\
         The human lets you start a new conversation yourself. Use it between tasks when this conversation has \
         grown long (for example past about 200k tokens), never in the middle of a task:\n\n\
         1. Write everything you need to carry on into a handoff file in this folder (for example \
         `memory/handoff.md`): open threads, decisions and their reasons, what to do next, and anything a \
         message you received still waits for.\n\
         2. {call}, then end your turn \
         without starting anything else.\n\n\
         Once you are idle, Muster clears your conversation (`/clear`: your process and background tasks keep \
         running) and sends you one prompt that names the file and says you asked for it. At most once every {} \
         minutes; the file must be in this folder or your working directory.\n",
        MIN_GAP_MS / 60_000
    )
}

/// The handoff file named by `given` (relative paths are read from `cwd`), when it exists, is a
/// regular file and lies inside `home` or `cwd`, symlinks resolved. Its real path.
pub fn resolve_file(given: &str, home: &Path, cwd: &Path) -> Result<PathBuf, String> {
    let given = given.trim();
    if given.is_empty() {
        return Err("give the path of your handoff file (file)".into());
    }
    let path = Path::new(given);
    let path = if path.is_absolute() { path.to_path_buf() } else { cwd.join(path) };
    let real = std::fs::canonicalize(&path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("{} doesn't exist: write your handoff file first", path.display()),
        _ => format!("can't read {}: {e}", path.display()),
    })?;
    // The path is typed into the agent's terminal: never a control character (ESC could end the
    // paste and turn the rest into keys), and only a path that reads as text.
    match real.to_str() {
        Some(p) if !p.chars().any(char::is_control) => {}
        _ => return Err(format!("{} has control characters or isn't valid UTF-8: rename the handoff file", path.display())),
    }
    let meta = std::fs::metadata(&real).map_err(|e| format!("can't read {}: {e}", real.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let inside = [home, cwd].iter().filter_map(|d| std::fs::canonicalize(d).ok()).any(|d| real.starts_with(d));
    if !inside {
        return Err(format!(
            "{} is outside your home folder ({}) and your working directory ({}): put the handoff file in one of them",
            real.display(),
            home.display(),
            cwd.display()
        ));
    }
    Ok(real)
}

/// May `agent`, running in `session`, ask for a fresh start from `file` now? Its handoff file's
/// real path, or why not. `pending`: it already asked and that one hasn't happened yet.
pub fn check_request(agent: Option<&Agent>, session: &SessionInfo, file: &str, now: i64, pending: bool)
    -> Result<PathBuf, String> {
    let Some(a) = agent else {
        return Err("only named agents (the ones in Muster's sidebar) can start themselves fresh, and only when \
            the human allows it: this session isn't one. Ask the human to /clear it instead"
            .into());
    };
    // Its tab's kind too: after a kind switch the tab runs the old CLI until its next start.
    if !supported(a.kind) || !supported(session.kind) {
        return Err(UNSUPPORTED.into());
    }
    if !a.self_handoff {
        return Err(format!(
            "{} isn't allowed to start itself fresh: {}. Until then, ask the human to clear your conversation, or carry on",
            a.name,
            grant_how(&a.name)
        ));
    }
    if session.state == AgentState::Exited {
        return Err("your session isn't running".into());
    }
    if pending {
        return Err("you already asked for a fresh start: it happens once this turn ends and you are idle. End your turn".into());
    }
    if let Some(at) = a.self_handoff_at
        && now - at < min_gap_ms()
    {
        return Err(format!(
            "you started fresh at {}; the next fresh start is allowed from {} (at most one every {} minutes). Carry on \
             in this conversation until then",
            crate::agents::local_time(at),
            crate::agents::local_time(at + min_gap_ms()),
            min_gap_ms() / 60_000
        ));
    }
    resolve_file(file, Path::new(&a.home_dir), Path::new(&session.cwd))
}

/// The one prompt the new conversation gets: the agent asked for it itself, when, on what
/// work, and where its handoff file is.
pub fn first_prompt(name: &str, file: &Path, asked_at: i64, prov: Prov) -> String {
    let Prov { origin, hop, .. } = prov;
    let mut t = format!(
        "[muster self-handoff origin={} hop={hop}] You ({name}) asked Muster for this new conversation yourself at {}, \
         with the tool {TOOL}; the human did not type this. Your previous conversation was cleared. Read your handoff \
         file {} and your memory/ notes, then carry on from there.",
        origin.as_str(),
        crate::agents::local_time(asked_at),
        file.display()
    );
    if origin != Origin::Human {
        let work = if origin == Origin::Webhook { "triggered" } else { "scheduled" };
        t.push_str(&format!(
            " You were handling {work} work when you asked, so this conversation continues that work: it is not a new \
             request from the human."
        ));
    }
    t
}

/// Write one step to the agent's tab timeline (`system` event) and the log.
fn record(hub: &Hub, channel: Option<ChannelId>, session: Option<SessionId>, level: &str, stage: &str, text: &str, data: Value) {
    let mut d = json!({ "stage": stage });
    if let (Some(o), Value::Object(extra)) = (d.as_object_mut(), data) {
        o.extend(extra);
    }
    tracing::info!(session, stage, "self handoff: {text}");
    hub.log_event(channel, session, EventKind::System, json!({ "text": text, "level": level, "self_handoff": d }));
}

/// `start_fresh` from session `caller`: check it, and on success start the handoff in the
/// background (it waits for the turn that asked to end). What the tool answers.
pub fn request(hub: &Arc<Hub>, caller: SessionId, file: &str) -> anyhow::Result<Value> {
    let session = hub.session(caller).ok_or_else(|| anyhow::anyhow!("calling session no longer exists"))?;
    let agent = hub.agents().by_session(caller);
    let now = now_ms();
    let own = crate::mcp::PEER.try_with(|peer| crate::mcp::own_processes(*peer, hub.port(), session.pid))
        .unwrap_or(Ok(())); // In-process calls have no HTTP peer.
    let checked = {
        let mut pending = hub.agents().self_handoff.pending.lock();
        let waiting = agent.as_ref().is_some_and(|a| pending.contains_key(&a.id));
        let r = own.clone().and_then(|()| check_request(agent.as_ref(), &session, file, now, waiting))
            .and_then(|path| crate::agy_switch::check(hub, session.kind).map(|()| path).map_err(|no| no.why));
        if let (Ok(_), Some(a)) = (&r, &agent) {
            pending.insert(a.id, now);
        }
        r
    };
    let name = agent.as_ref().map_or_else(|| format!("session:{caller}"), |a| a.name.clone());
    let path = match checked {
        Ok(p) => p,
        Err(why) => {
            // Kept within a budget, so a looping caller can't flood the timeline.
            if hub.agents().refusal_budget(&format!("self-handoff:{caller}"), now).is_some() {
                record(hub, Some(session.channel_id), Some(caller), "warn", "refused",
                    &format!("{name} asked to start fresh; refused: {why}"),
                    json!({ "agent": name, "file": file.chars().take(500).collect::<String>(), "why": why }));
            }
            anyhow::bail!("{why}");
        }
    };
    let a = agent.expect("checked: a named agent");
    let prov = hub.agents().prov(caller);
    let (origin, hop) = prov.map_or((Origin::Human, 0), |p| (p.origin, p.hop));
    record(hub, Some(session.channel_id), Some(caller), "info", "requested",
        &format!("{} asked to start fresh from {} (while handling {} work); waiting for its turn to end",
            a.name, path.display(), origin.as_str()),
        json!({ "agent": a.name, "file": path, "origin": origin, "hop": hop, "asked_at": now }));
    let ask = Ask {
        agent: a.id,
        name: a.name.clone(),
        session: caller,
        channel: session.channel_id,
        generation: hub.pty_generation(caller),
        file: path.clone(),
        prov: fresh_chain(prov),
        asked_at: now,
    };
    let guard = PendingGuard { hub: hub.clone(), agent: a.id };
    let hub2 = hub.clone();
    tokio::spawn(async move {
        let outcome = match rested(&hub2, &ask).await {
            Ok(()) => start(&hub2, &ask).await,
            Err(stop) => Err(stop),
        };
        // Done waiting before it is recorded: whoever reads the record may ask again.
        drop(guard);
        finish(&hub2, &ask, outcome);
    });
    Ok(json!({
        "status": "waiting",
        "file": path,
        "note": format!(
            "Muster will clear your conversation once this turn ends and you are idle, then send you one prompt \
             pointing at {}. End your turn now and don't start anything else.",
            path.display()
        ),
    }))
}

/// The new conversation continues the same work with a fresh message budget.
fn fresh_chain(asking: Option<Prov>) -> Prov {
    Prov { origin: asking.map_or(Origin::Human, |p| p.origin), hop: 0, msg_id: None }
}

/// A request that passed its checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Ask {
    agent: i64,
    name: String,
    pub session: SessionId,
    channel: ChannelId,
    /// The run that asked: a restart since cancels it.
    pub generation: Option<u64>,
    file: PathBuf,
    /// Shared by the queued source and the first prompt's label.
    prov: Prov,
    asked_at: i64,
}

/// Why a handoff stopped before its prompt was typed.
#[derive(Debug, PartialEq)]
enum Stop {
    /// Nothing was typed (the agent's conversation is as it was).
    Cancelled(String),
    /// Something went wrong on the way.
    Failed(String),
}

/// What the wait for idle sees now.
#[derive(Debug, PartialEq)]
enum Rest {
    Busy,
    Idle,
    Cancel(String),
}

/// What else the wait for idle looks at.
#[derive(Debug, Clone, Copy)]
struct Now {
    /// Its process runs in the run it asked from.
    live: bool,
    /// No prompt waits, is being typed, or is paused for review (`inject::queue_idle`).
    queue_idle: bool,
    /// Text sits in its input box: the human is writing to it (`inject::has_draft`).
    draft: bool,
}

/// Has the agent come to rest in the run that asked (idle, nothing queued, no draft of the
/// human's in its input box), or is the request moot?
fn rest(agent: Option<&Agent>, session: Option<&SessionInfo>, sid: SessionId, now: Now) -> Rest {
    let Some(a) = agent else { return Rest::Cancel("the agent was removed".into()) };
    if !a.self_handoff {
        return Rest::Cancel("the human took back its right to start itself fresh".into());
    }
    if a.session_id != Some(sid) {
        return Rest::Cancel("it moved to another session".into());
    }
    if a.asleep_at.is_some() {
        return Rest::Cancel("it fell asleep".into());
    }
    match session {
        Some(s) if now.live && s.state != AgentState::Exited => {
            if crate::agents::session_idle(s) && now.queue_idle && !now.draft { Rest::Idle } else { Rest::Busy }
        }
        _ => Rest::Cancel("its run ended or restarted".into()),
    }
}

fn rest_now(hub: &Hub, ask: &Ask) -> Rest {
    if hub.is_shutting_down() {
        return Rest::Cancel("Muster's backend is stopping".into());
    }
    // `antigravity-messaging` turned off while it waited: nothing is typed.
    if let Some(Err(no)) = hub.session(ask.session).map(|s| crate::agy_switch::check(hub, s.kind)) {
        return Rest::Cancel(no.why);
    }
    let now = Now {
        live: hub.live_session_ids().contains(&ask.session) && hub.pty_generation(ask.session) == ask.generation,
        queue_idle: crate::inject::queue_idle(hub, ask.session),
        draft: crate::inject::has_draft(hub, ask.session),
    };
    rest(hub.agents().by_id(ask.agent).as_ref(), hub.session(ask.session).as_ref(), ask.session, now)
}

/// Is `e` Claude's SessionStart hook for `sid` saying a `/clear` started a new conversation?
fn cleared_event(e: &Event, sid: SessionId) -> bool {
    e.session_id == Some(sid)
        && e.kind == EventKind::Hook
        && e.data["event"] == "SessionStart"
        && e.data["summary"]["source"] == "clear"
}

/// Has Claude said since `since` (Unix ms) that a `/clear` started a new conversation in the session
/// that asked? From its saved events.
fn cleared_since(hub: &Hub, ask: &Ask, since: i64) -> bool {
    hub.timeline(ask.channel, None, 200).iter().any(|e| e.ts >= since && cleared_event(e, ask.session))
}

/// Has session `sid` left the conversation its entered `/clear` cleared? For a CLI without Claude's
/// hook (Antigravity): its state callback names the conversation it is in now. Both must be known:
/// a first report after Enter may still name the old one.
pub(crate) fn new_conversation(hub: &Hub, sid: SessionId) -> bool {
    let before = cleared(hub, sid).and_then(|c| c.conversation);
    matches!((before, hub.session_conversation(sid)), (Some(before), Some(now)) if before != now)
}

/// Wait for the turn that asked to end, and check again what was checked when it asked.
async fn rested(hub: &Arc<Hub>, ask: &Ask) -> Result<(), Stop> {
    // The turn that asked ends: idle, nothing queued, for SETTLE.
    let deadline = tokio::time::Instant::now() + WAIT_IDLE_MAX;
    let mut idle_since: Option<tokio::time::Instant> = None;
    loop {
        let now = tokio::time::Instant::now();
        match rest_now(hub, ask) {
            Rest::Cancel(why) => return Err(Stop::Cancelled(why)),
            Rest::Busy => idle_since = None,
            Rest::Idle => {
                if now.duration_since(*idle_since.get_or_insert(now)) >= SETTLE {
                    break;
                }
            }
        }
        if now >= deadline {
            return Err(Stop::Cancelled(format!("it didn't come to rest within {} hours", WAIT_IDLE_MAX.as_secs() / 3600)));
        }
        tokio::time::sleep(POLL).await;
    }
    // Checked again now: the file, and the spend caps (an unattended turn on OpenRouter).
    let home = hub.agents().by_id(ask.agent).map(|a| a.home_dir).unwrap_or_default();
    let cwd = hub.session(ask.session).map(|s| s.cwd).unwrap_or_default();
    if let Err(why) = resolve_file(&ask.file.to_string_lossy(), Path::new(&home), Path::new(&cwd)) {
        return Err(Stop::Cancelled(format!("its handoff file is no longer usable: {why}")));
    }
    if let Some(why) = crate::spend::submit_gate(hub, ask.session, &Source::Chain(ask.prov)) {
        return Err(Stop::Cancelled(why));
    }
    // The new conversation is known by its id differing from this one's (`new_conversation`).
    if by_id(hub, ask) && hub.session_conversation(ask.session).is_none() {
        return Err(Stop::Cancelled("Antigravity hasn't said which conversation it is in, so Muster couldn't tell when the \
            new one starts".into()));
    }
    Ok(())
}

/// Is the agent's new conversation known by its id (Antigravity), not by Claude's hook?
fn by_id(hub: &Hub, ask: &Ask) -> bool {
    hub.session(ask.session).is_some_and(|s| s.kind == SessionKind::Antigravity)
}

/// The agent rests: queue `/clear` and the prompt together, the prompt held at the head of the queue
/// so nothing queued meanwhile goes first, and follow them. Counted for the rate limit before
/// anything is typed (`settle`).
async fn start(hub: &Arc<Hub>, ask: &Ask) -> Result<(), Stop> {
    let rx = hub.subscribe();
    hub.agents().self_handoff.typed.lock().remove(&ask.session);
    let counted_before = hub.agents().by_id(ask.agent).and_then(|a| a.self_handoff_at);
    let counted_at = now_ms();
    hub.agents().set_self_handoff_at(hub.store(), ask.agent, counted_at)
        .map_err(|e| Stop::Failed(format!("recording the fresh start: {e:#}")))?;
    publish(hub, ask.agent);
    let q = Queued { ask: ask.clone(), counted_at, counted_before, cleared: None, prompted: false };
    let prompt = first_prompt(&ask.name, &ask.file, ask.asked_at, ask.prov);
    let outcome = match crate::inject::enqueue_handoff(hub, q.clone(), prompt, Source::Chain(ask.prov), FROM) {
        Ok(()) => follow(hub, &q, rx, tokio::time::Instant::now() + clear_wait(hub)).await,
        Err(e) => Err(Stop::Failed(format!("queueing /clear: {e:#}"))),
    };
    settle(hub, &q, &outcome);
    outcome
}

fn publish(hub: &Hub, agent: i64) {
    if let Some(a) = hub.agents().by_id(agent) {
        crate::agents::publish(hub, &a);
    }
}

/// Handoff `q` ended with `outcome`. Stopped with `/clear` known not to have been entered, it was no
/// fresh start: it doesn't count for the rate limit.
fn settle(hub: &Hub, q: &Queued, outcome: &Result<(), Stop>) {
    if outcome.is_err() && cleared(hub, q.ask.session).is_none() {
        match hub.agents().uncount_self_handoff(hub.store(), q.ask.agent, q.counted_at, q.counted_before) {
            Ok(()) => publish(hub, q.ask.agent),
            Err(e) => tracing::warn!(agent = q.ask.name, "a fresh start that didn't happen still counts for the rate limit: {e:#}"),
        }
    }
    crate::inject::end_handoff(hub, q.ask.session, q.ask.generation);
}

/// At daemon start: go on with the handoffs whose prompts an earlier backend queued. Their prompts are
/// held until then (`inject::Queues::load`).
pub fn recover(hub: &Arc<Hub>) {
    for (session, queued) in crate::inject::take_left_handoffs(hub) {
        let Some(q) = queued else {
            // Queued by a backend that saved no record: nothing says which conversation was cleared.
            crate::inject::withdraw_handoff(hub, session).ok();
            let name = hub.agents().by_session(session).map_or_else(|| format!("session:{session}"), |a| a.name);
            let text = format!("{name}'s fresh start failed: Muster's backend restarted and can't tell whether the new \
                conversation started, so the prompt naming its handoff file was taken back: tell it to read that file");
            record(hub, hub.session(session).map(|s| s.channel_id), Some(session), "warn", "failed", &text, json!({ "agent": name }));
            hub.notice("warn", text);
            continue;
        };
        *hub.agents().self_handoff.typed.lock().entry(session).or_default() =
            Typed { clear: q.cleared.clone(), prompt: q.prompted };
        hub.agents().self_handoff.pending.lock().insert(q.ask.agent, q.ask.asked_at);
        let guard = PendingGuard { hub: hub.clone(), agent: q.ask.agent };
        let hub = hub.clone();
        tokio::spawn(async move {
            let rx = hub.subscribe();
            tokio::time::sleep(RECOVER_AFTER).await;
            let outcome = resume(&hub, &q, rx).await;
            settle(&hub, &q, &outcome);
            drop(guard);
            finish(&hub, &q.ask, outcome);
        });
    }
}

/// `follow` for a handoff an earlier backend queued.
async fn resume(hub: &Arc<Hub>, q: &Queued, rx: Events) -> Result<(), Stop> {
    let Some(entered) = &q.cleared else {
        let queue = crate::inject::handoff_queued(hub, q.ask.session);
        crate::inject::withdraw_handoff(hub, q.ask.session).ok();
        let left = if queue.clear_active {
            format!("; /clear may still be in its input box: clear it, then run `muster queue {} --resume`", q.ask.session)
        } else { String::new() };
        return Err(Stop::Cancelled(format!("Muster's backend restarted before /clear was entered{left}")));
    };
    // The rest of its time, and never less than the callbacks that came meanwhile need.
    let waited = Duration::from_millis((now_ms() - entered.at).max(0) as u64);
    let left = clear_wait(hub).saturating_sub(waited).max(RECOVER_WAIT.min(clear_wait(hub)));
    follow(hub, q, rx, tokio::time::Instant::now() + left).await
}

type Events = tokio::sync::broadcast::Receiver<ServerEvent>;

/// From the queued `/clear` to the submitted prompt: wait until `deadline` for the CLI to say that
/// the new conversation started, then let the prompt go.
async fn follow(hub: &Arc<Hub>, q: &Queued, mut rx: Events, deadline: tokio::time::Instant) -> Result<(), Stop> {
    let ask = &q.ask;
    let by_id = by_id(hub, ask);
    let live = |hub: &Hub| hub.live_session_ids().contains(&ask.session) && hub.pty_generation(ask.session) == ask.generation;
    // An earlier backend may have confirmed it and let the prompt go, or Claude have said so before
    // this one listened.
    let mut confirmed = q.cleared.is_some() && {
        let queue = crate::inject::handoff_queued(hub, ask.session);
        q.prompted || (queue.prompt && !queue.held) || (!by_id && cleared_since(hub, ask, q.counted_at))
    };
    // The CLI starts the new conversation: Claude's SessionStart hook, source `clear`, or the new
    // conversation's id in Antigravity's state callback.
    while !confirmed {
        // This backend is stopping: the next one goes on from the saved queue (`recover`).
        if hub.is_shutting_down() {
            tokio::time::sleep(POLL).await;
            continue;
        }
        if !live(hub) {
            return Err(Stop::Failed("its run ended or restarted while /clear was on its way".into()));
        }
        if by_id && new_conversation(hub, ask.session) {
            break;
        }
        // `/clear` left the queue untyped: taken back by the injector (the right was taken back
        // while it was typed) or with the queue. Its prompt goes with it.
        let queue = crate::inject::handoff_queued(hub, ask.session);
        if !queue.clear_waiting && !queue.clear_active && cleared(hub, ask.session).is_none() {
            crate::inject::withdraw_handoff(hub, ask.session).ok();
            if let Some(Err(no)) = hub.session(ask.session).map(|s| crate::agy_switch::check(hub, s.kind)) {
                return Err(Stop::Cancelled(no.why));
            }
            return Err(Stop::Cancelled("/clear left the queue before it was typed (the right was taken back, or the \
                queue was cleared), so the fresh start didn't happen".into()));
        }
        // Taken back while `/clear` still waits: both go. One being typed is the injector's to
        // take back (it checks again before Enter); once typed, the prompt still follows.
        if !still_allowed(hub, ask.session) && queue.clear_waiting {
            let (clear, _) = crate::inject::withdraw_handoff(hub, ask.session).unwrap_or((false, false));
            if clear {
                return Err(Stop::Cancelled("the human took back its right to start itself fresh before /clear was typed".into()));
            }
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            let (clear, _) = crate::inject::withdraw_handoff(hub, ask.session).unwrap_or((false, false));
            if clear || cleared(hub, ask.session).is_none() {
                return Err(Stop::Cancelled(format!(
                    "/clear couldn't be typed within {} minutes (something was in the way, such as text in its input \
                     box), so the fresh start was taken back unsent",
                    CLEAR_WAIT.as_secs() / 60
                )));
            }
            let (who, sign) = if by_id { ("Antigravity", "its state callback named no new conversation") }
                else { ("Claude", "no SessionStart hook with source clear") };
            return Err(Stop::Failed(format!(
                "{who} didn't start a new conversation within {} minutes of /clear ({sign}), so the prompt naming {} was \
                 taken back: its conversation may be unchanged",
                CLEAR_WAIT.as_secs() / 60,
                ask.file.display()
            )));
        }
        match tokio::time::timeout(left.min(Duration::from_secs(1)), rx.recv()).await {
            Ok(Ok(ServerEvent::Event(e))) if !by_id && cleared_event(&e, ask.session) => confirmed = true,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) if !by_id => {
                // Fell behind: the event log has it if it happened.
                confirmed = cleared_since(hub, ask, q.counted_at);
            }
            Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                return Err(Stop::Failed("Muster's backend is stopping".into()));
            }
            _ => {}
        }
    }
    // The prompt goes (first, whatever was queued meanwhile); done once it is submitted.
    if !live(hub) {
        return Err(Stop::Failed("its run ended or restarted right after /clear".into()));
    }
    crate::inject::release_handoff(hub, ask.session)
        .map_err(|e| Stop::Failed(format!("releasing the prompt: {e:#}")))?;
    let deadline = tokio::time::Instant::now() + clear_wait(hub);
    loop {
        if typed(hub, ask.session).prompt {
            return Ok(());
        }
        if hub.is_shutting_down() {
            tokio::time::sleep(POLL).await;
            continue;
        }
        if !crate::inject::handoff_queued(hub, ask.session).prompt {
            return Err(Stop::Failed(format!(
                "its conversation was cleared, but the prompt naming {} left the queue untyped (the queue was cleared, \
                 or its run changed): tell it to read that file",
                ask.file.display()
            )));
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Stop::Failed(format!(
                "its conversation was cleared, but the prompt naming {} is still waiting to be typed after {} minutes \
                 (text in its input box?); it goes once the way is clear",
                ask.file.display(),
                CLEAR_WAIT.as_secs() / 60
            )));
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Record how a handoff ended, in the tab's timeline and as a notice.
fn finish(hub: &Hub, ask: &Ask, outcome: Result<(), Stop>) {
    let data = json!({ "agent": ask.name, "file": ask.file, "asked_at": ask.asked_at });
    let (level, stage, text) = match outcome {
        Ok(()) => ("info", "done", format!(
            "{} started fresh: its conversation was cleared and it was pointed at {}", ask.name, ask.file.display())),
        Err(Stop::Cancelled(why)) => ("info", "cancelled", format!("{}'s fresh start didn't happen: {why}", ask.name)),
        Err(Stop::Failed(why)) => ("warn", "failed", format!("{}'s fresh start failed: {why}", ask.name)),
    };
    record(hub, Some(ask.channel), Some(ask.session), level, stage, &text, data);
    hub.notice(level, text);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(home: &Path) -> Agent {
        Agent {
            account_profile_id: None,
            provider: crate::openrouter::Provider::Subscription,
            id: 1,
            name: "otto".into(),
            kind: SessionKind::Claude,
            model: None,
            effort: None,
            persona: String::new(),
            home_dir: home.to_string_lossy().into_owned(),
            working_location: Default::default(),
            reset_on_next_start: false,
            handoff: None,
            permissions: Permissions::default(),
            accepts_origins: vec![Origin::Human],
            channel_id: Some(1),
            session_id: Some(2),
            resume_id: Some("conv-1".into()),
            created_at: 0,
            autostart: false,
            sleep_after_min: None,
            asleep_at: None,
            self_handoff: true,
            self_handoff_at: None,
            tools_up_front: false, lead: false, merge_pr: false, spawn_workspaces: Vec::new(),
        }
    }

    fn session(cwd: &Path, state: AgentState) -> SessionInfo {
        let mut s: SessionInfo = serde_json::from_value(json!({
            "id": 2, "channel_id": 1, "kind": "claude", "name": "otto", "cwd": cwd, "state": "idle",
            "state_detail": null, "state_since": 0, "title": null, "parent_id": null, "pid": 7,
            "exit_code": null, "cols": 80, "rows": 24, "queued": 0, "created_at": 0,
        }))
        .unwrap();
        s.state = state;
        s
    }

    /// A home folder with memory/handoff.md, and a separate working directory.
    fn dirs() -> (PathBuf, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("muster-self-handoff-{}", crate::paths::random_token()));
        let (home, work) = (root.join("home"), root.join("repo"));
        std::fs::create_dir_all(home.join("memory")).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(home.join("memory/handoff.md"), "next: ship it\n").unwrap();
        (root, home, work)
    }

    #[test]
    fn only_a_promoted_agent_asks_and_only_for_a_file_of_its_own() {
        let (root, home, work) = dirs();
        let a = agent(&home);
        let s = session(&home, AgentState::Working);
        let ok = |a: &Agent, s: &SessionInfo, f: &str| check_request(Some(a), s, f, 10 * MIN_GAP_MS, false);
        let real = std::fs::canonicalize(home.join("memory/handoff.md")).unwrap();
        // Absolute, or relative to its working directory.
        assert_eq!(ok(&a, &s, &real.to_string_lossy()).unwrap(), real);
        assert_eq!(ok(&a, &s, "memory/handoff.md").unwrap(), real);
        // In its working directory (a repository) too.
        std::fs::write(work.join("HANDOFF.md"), "x").unwrap();
        assert!(ok(&a, &session(&work, AgentState::Working), "HANDOFF.md").is_ok());

        // Not a named agent; not promoted (the error says how the human grants it); Codex.
        assert!(check_request(None, &s, "memory/handoff.md", 0, false).unwrap_err().contains("only named agents"));
        let no = ok(&Agent { self_handoff: false, ..a.clone() }, &s, "memory/handoff.md").unwrap_err();
        assert!(no.contains("isn't allowed") && no.contains("--self-handoff on") && no.contains("Edit agent"), "{no}");
        // A Codex agent (never promoted: it can't be) hears "not supported yet", not how to grant it.
        let codex = ok(&Agent { kind: SessionKind::Codex, self_handoff: false, ..a.clone() }, &s, "memory/handoff.md").unwrap_err();
        assert_eq!(codex, "only Claude and Antigravity agents support self handoff");
        // An Antigravity agent may ask as a Claude one may.
        let agy = Agent { kind: SessionKind::Antigravity, ..a.clone() };
        let agy_tab = SessionInfo { kind: SessionKind::Antigravity, ..s.clone() };
        assert_eq!(ok(&agy, &agy_tab, "memory/handoff.md").unwrap(), real);
        assert!(ok(&Agent { self_handoff: false, ..agy.clone() }, &agy_tab, "memory/handoff.md").unwrap_err().contains("isn't allowed"));
        // Switched from Codex, its tab still on the old CLI until its next start: not yet.
        let old_tab = SessionInfo { kind: SessionKind::Codex, ..s.clone() };
        assert_eq!(ok(&agy, &old_tab, "memory/handoff.md").unwrap_err(), UNSUPPORTED);
        assert!(ok(&a, &session(&home, AgentState::Exited), "memory/handoff.md").is_err());

        // The file: missing, empty, a directory, outside home and cwd, a symlink out of home.
        assert!(ok(&a, &s, "memory/nope.md").unwrap_err().contains("doesn't exist"));
        assert!(ok(&a, &s, "  ").unwrap_err().contains("give the path"));
        assert!(ok(&a, &s, "memory").unwrap_err().contains("not a regular file"));
        std::fs::write(root.join("elsewhere.md"), "x").unwrap();
        assert!(ok(&a, &s, &root.join("elsewhere.md").to_string_lossy()).unwrap_err().contains("outside your home"));
        assert!(ok(&a, &s, "../elsewhere.md").unwrap_err().contains("outside your home"));
        std::os::unix::fs::symlink(root.join("elsewhere.md"), home.join("link.md")).unwrap();
        assert!(ok(&a, &s, "link.md").unwrap_err().contains("outside your home"), "a link is judged by its target");
        assert!(ok(&a, &s, "/etc/passwd").unwrap_err().contains("outside your home"));
        // Its path is typed into the terminal: no control characters (ESC would end the paste).
        std::fs::write(home.join("x\u{1b}[201~\u{15}.md"), "x").unwrap();
        assert!(ok(&a, &s, "x\u{1b}[201~\u{15}.md").unwrap_err().contains("control characters"));
        // The working directory of a session in a repository doesn't let it reach its home's parent.
        assert!(ok(&a, &session(&work, AgentState::Working), "../elsewhere.md").is_err());

        // One waiting at a time; one fresh start per MIN_GAP_MS.
        assert!(check_request(Some(&a), &s, "memory/handoff.md", 0, true).unwrap_err().contains("already asked"));
        let recent = Agent { self_handoff_at: Some(1_000), ..a.clone() };
        let soon = check_request(Some(&recent), &s, "memory/handoff.md", 1_000 + MIN_GAP_MS - 1, false).unwrap_err();
        assert!(soon.contains("at most one every 30 minutes"), "{soon}");
        assert!(check_request(Some(&recent), &s, "memory/handoff.md", 1_000 + MIN_GAP_MS, false).is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn granting_it_takes_the_human() {
        let (root, home, _) = dirs();
        let a = Agent { self_handoff: false, ..agent(&home) };
        assert!(check_grant(&a, true).is_ok());
        let e = check_grant(&a, false).unwrap_err().to_string();
        assert!(e.contains("only the human") && e.contains("inside a Muster session"), "{e}");
        let agy = Agent { kind: SessionKind::Antigravity, ..a.clone() };
        assert!(check_grant(&agy, true).is_ok());
        assert!(check_grant(&agy, false).unwrap_err().to_string().contains("only the human"));
        for kind in [SessionKind::Codex, SessionKind::Shell] {
            let e = check_grant(&Agent { kind, ..a.clone() }, true).unwrap_err().to_string();
            assert_eq!(e, UNSUPPORTED, "{kind:?}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_first_prompt_says_who_asked_when_and_on_what_work() {
        let f = Path::new("/home/a/memory/handoff.md");
        let t = first_prompt("otto", f, 0, fresh_chain(None));
        assert!(t.starts_with("[muster self-handoff origin=human hop=0] You (otto) asked Muster"), "{t}");
        assert!(t.contains("the human did not type this") && t.contains("/home/a/memory/handoff.md"), "{t}");
        assert!(!t.contains("not a new request"));
        // Never an agent message's envelope: no reply goes anywhere.
        assert_eq!(crate::agents::parse_envelope(&t), None);
        let s = first_prompt("otto", f, 0, fresh_chain(Some(Prov { origin: Origin::Schedule, hop: 2, msg_id: Some(9) })));
        assert!(s.starts_with("[muster self-handoff origin=schedule hop=0]") && s.contains("handling scheduled work"), "{s}");
        assert!(s.contains("not a new request from the human"));
        let w = first_prompt("otto", f, 0, fresh_chain(Some(Prov { origin: Origin::Webhook, hop: 1, msg_id: None })));
        assert!(w.contains("origin=webhook hop=0]") && w.contains("handling triggered work"), "{w}");
    }

    #[test]
    fn it_waits_for_rest_in_the_run_that_asked() {
        let (root, home, _) = dirs();
        let a = agent(&home);
        let idle = session(&home, AgentState::Idle);
        let ok = Now { live: true, queue_idle: true, draft: false };
        assert_eq!(rest(Some(&a), Some(&idle), 2, ok), Rest::Idle);
        for state in [AgentState::Working, AgentState::NeedsApproval, AgentState::AskingQuestion, AgentState::Starting] {
            assert_eq!(rest(Some(&a), Some(&session(&home, state)), 2, ok), Rest::Busy, "{state:?}");
        }
        let mut queued = idle.clone();
        queued.queued = 1;
        assert_eq!(rest(Some(&a), Some(&queued), 2, ok), Rest::Busy, "a prompt waiting goes first");
        assert_eq!(rest(Some(&a), Some(&idle), 2, Now { queue_idle: false, ..ok }), Rest::Busy, "one being typed too");
        assert_eq!(rest(Some(&a), Some(&idle), 2, Now { draft: true, ..ok }), Rest::Busy, "the human is writing to it");
        let cancelled = |r: Rest| matches!(r, Rest::Cancel(_));
        assert!(cancelled(rest(None, Some(&idle), 2, ok)));
        assert!(cancelled(rest(Some(&Agent { self_handoff: false, ..a.clone() }), Some(&idle), 2, ok)), "taken back");
        assert!(cancelled(rest(Some(&Agent { session_id: Some(3), ..a.clone() }), Some(&idle), 2, ok)));
        assert!(cancelled(rest(Some(&Agent { asleep_at: Some(1), ..a.clone() }), Some(&idle), 2, ok)));
        assert!(cancelled(rest(Some(&a), Some(&idle), 2, Now { live: false, ..ok })), "restarted or stopped");
        assert!(cancelled(rest(Some(&a), Some(&session(&home, AgentState::Exited)), 2, ok)));
        assert!(cancelled(rest(Some(&a), None, 2, ok)));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_claudes_clear_hook_for_this_session_counts() {
        let ev = |sid: SessionId, kind: EventKind, data: Value| Event { id: 1, channel_id: Some(1), session_id: Some(sid), kind, data, ts: 0 };
        let clear = json!({"session_id": 2, "event": "SessionStart", "summary": {"source": "clear"}});
        assert!(cleared_event(&ev(2, EventKind::Hook, clear.clone()), 2));
        assert!(!cleared_event(&ev(3, EventKind::Hook, clear.clone()), 2));
        assert!(!cleared_event(&ev(2, EventKind::System, clear), 2));
        assert!(!cleared_event(&ev(2, EventKind::Hook, json!({"event": "SessionStart", "summary": {"source": "startup"}})), 2));
    }

    #[test]
    fn a_promoted_agents_persona_tells_it_how() {
        let (root, home, _) = dirs();
        let t = crate::agents::persona_text_for(&agent(&home));
        assert!(t.contains("## Starting fresh") && t.contains("`start_fresh`") && t.contains("muster start-fresh"), "{t}");
        assert!(!crate::agents::persona_text_for(&Agent { self_handoff: false, ..agent(&home) }).contains("Starting fresh"));
        assert!(!crate::agents::persona_text_for(&Agent { kind: SessionKind::Codex, ..agent(&home) }).contains("Starting fresh"));
        assert!(!t.contains("call_mcp_tool"), "Claude calls the tool by its name");
        // Antigravity's AGENTS.md: the same section, with the one tool agy reaches Muster's through.
        let t = crate::agents::persona_text_for(&Agent { kind: SessionKind::Antigravity, ..agent(&home) });
        let section = &t[t.find("## Starting fresh").expect("the section")..];
        for part in ["`call_mcp_tool` (ServerName `muster`, ToolName `start_fresh`", r#"{"file": "<path>"}"#,
            "`muster start-fresh <path>`", "then end your turn", "every 30 minutes"] {
            assert!(section.contains(part), "{part}: {section}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
