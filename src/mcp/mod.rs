//! MCP server (Streamable HTTP). OWNER: mcp implementer. See docs/MCP.md.
//!
//! `router(hub)` serves the MCP endpoint at "/" of the returned router; the server nests it at
//! `/mcp`. Layout:
//! - `protocol`: JSON-RPC parsing, era/version handling, header validation, method dispatch.
//! - `tools`: tool schemas and implementations.
//! - `guard`: spawn/rate-limit guardrails (pure).
//! - `spawn_cwd`: which folders `spawn_session`'s `cwd` takes (the security boundary).
//! - `wait`: wait_for_state staleness rules (pure) + event waiting.
//! - `backend`: the `Backend` trait (hub surface we use) and `HubBackend`.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::response::sse::{Event, Sse};
use futures::{FutureExt, Stream, StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;

use crate::hub::{Hub, ServerEvent};
use crate::model::SessionId;

pub mod backend;
pub mod communication;
pub mod guard;
pub mod protocol;
mod spawn_cwd;
pub mod tools;
pub mod wait;

#[cfg(test)]
mod tests;

use backend::{Backend, HubBackend};
use protocol::ReqHeaders;

/// A legacy notice suppresses further inline notices. Only a listing makes a new
/// modern subscription current, even if a previous stream delivered a notice.
struct SeenCatalogue {
    hash: [u8; 32],
    listed: bool,
}

const HEARTBEAT: Duration = Duration::from_secs(30);

const GUARDS: &str = "mcp-guards";
const COMMUNICATION: &str = "mcp-communication";

/// Older backends embedded the entire conversation history in the guard row.
/// Copy it first, before rewriting the guards. A crash between writes leaves
/// both copies and the separate row always wins on the next start.
fn restore_mcp(store: &crate::store::Store) -> anyhow::Result<(guard::GuardState, communication::State)> {
    let guards = store.load_runtime(GUARDS)?.unwrap_or_default();
    let communication = match store.load_runtime(COMMUNICATION)? {
        Some(saved) => saved,
        None => {
            #[derive(Default, Deserialize)]
            struct Legacy {
                #[serde(default)]
                communication: communication::State,
            }
            let saved = store.load_runtime::<Legacy>(GUARDS)?.unwrap_or_default().communication;
            store.save_runtime(COMMUNICATION, &saved)?;
            saved
        }
    };
    Ok((guards, communication))
}

/// Shared state for all MCP requests.
pub struct McpState<B> {
    /// Fingerprint of the shared tool definitions, before any caller-specific load hints.
    tool_list_hash: [u8; 32],
    /// Last catalog listed or announced to each authenticated session. Empty after reload.
    session_tool_lists: parking_lot::Mutex<HashMap<SessionId, SeenCatalogue>>,
    subscriptions_closing: watch::Sender<bool>,
    pub backend: B,
    pub limits: guard::Limits,
    pub guard: parking_lot::Mutex<guard::GuardState>,
    // Bound external checks separately from the durable quota for accepted posts.
    card_guard_slots: Arc<tokio::sync::Semaphore>,
    card_guard_attempts: parking_lot::Mutex<guard::RateLimiter>,
    pub communication: parking_lot::Mutex<communication::State>,
    guard_store: Option<crate::store::Store>,
    /// Serializes spawn_session so concurrent calls can't overshoot the spawn limits.
    pub spawn_lock: tokio::sync::Mutex<()>,
}

impl<B: Backend> McpState<B> {
    #[cfg(test)]
    pub fn new(backend: B) -> Self {
        Self::try_with_limits(backend, guard::Limits::default()).expect("fixture guard state")
    }

    pub fn try_with_limits(backend: B, limits: guard::Limits) -> anyhow::Result<Self> {
        let guard_store = backend.guard_store();
        let (mut restored, communication) = match &guard_store {
            Some(store) => restore_mcp(store)?,
            None => Default::default(),
        };
        if let Some(store) = &guard_store { restored.mcp_channels.extend(store.mcp_channels()?); }
        // A spawn may have completed just before a crash. Its parent's depth was saved
        // before spawning, so removed ancestors cannot shorten the surviving lineage.
        let sessions = backend.sessions();
        for session in &sessions {
            let depth = guard::spawn_depth(&sessions, &restored.spawned_depth, session.id);
            restored.spawned_depth.insert(session.id, depth);
        }
        if let Some(store) = &guard_store { store.save_runtime(GUARDS, &restored)?; }
        let definitions = serde_json::to_vec(&tools::tool_definitions())?;
        Ok(Self {
            backend, limits, guard_store,
            guard: parking_lot::Mutex::new(restored),
            card_guard_slots: Arc::new(tokio::sync::Semaphore::new(4)),
            card_guard_attempts: Default::default(),
            communication: parking_lot::Mutex::new(communication),
            spawn_lock: Default::default(),
            tool_list_hash: Sha256::digest(definitions).into(),
            session_tool_lists: Default::default(),
            subscriptions_closing: watch::channel(false).0,
        })
    }

    fn list_tools(&self, caller: SessionId) -> Vec<Value> {
        let tools = tools::tool_list(self, caller);
        self.record_tool_list(caller, true);
        tools
    }

    fn needs_tool_list(&self, caller: SessionId, listed_only: bool) -> bool {
        let seen = self.session_tool_lists.lock();
        self.backend.session_is_live(caller) && !seen.get(&caller).is_some_and(|entry|
            entry.hash == self.tool_list_hash && (!listed_only || entry.listed))
    }

    fn record_tool_list(&self, caller: SessionId, listed: bool) -> bool {
        let mut seen = self.session_tool_lists.lock();
        if !self.backend.session_is_live(caller) {
            seen.remove(&caller);
            return false;
        }
        if let Some(entry) = seen.get_mut(&caller) && entry.hash == self.tool_list_hash {
            entry.listed |= listed;
            return false;
        }
        seen.insert(caller, SeenCatalogue { hash: self.tool_list_hash, listed });
        true
    }

    pub(crate) fn close_subscriptions(&self) {
        self.subscriptions_closing.send_replace(true);
    }

    /// Publish guard mutations only after they are durable. A failed write refuses
    /// new agent work instead of silently restoring an exhausted allowance.
    pub fn edit_guard<T>(&self, edit: impl FnOnce(&mut guard::GuardState) -> T) -> Result<T, String> {
        self.edit(&self.guard, GUARDS, "limits", edit)
    }

    pub fn edit_communication<T>(&self, edit: impl FnOnce(&mut communication::State) -> T) -> Result<T, String> {
        self.edit(&self.communication, COMMUNICATION, "communication", edit)
    }

    fn edit<S: Clone + PartialEq + serde::Serialize, T>(
        &self, state: &parking_lot::Mutex<S>, key: &str, label: &str, edit: impl FnOnce(&mut S) -> T,
    ) -> Result<T, String> {
        let mut current = state.lock();
        let mut next = current.clone();
        let result = edit(&mut next);
        if next != *current {
            if let Some(store) = &self.guard_store {
                store.save_runtime(key, &next).map_err(|error| format!("could not persist MCP {label}: {error:#}"))?;
            }
            *current = next;
        }
        Ok(result)
    }
}

/// Watch session updates so wait_for_state knows when queued messages were delivered.
/// Needs a Tokio runtime; without one (never the case in the daemon) waits still work, they
/// just only see deliveries they observe themselves.
pub fn spawn_tracker<B: Backend>(st: &Arc<McpState<B>>) {
    let Ok(rt) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let mut rx = st.backend.subscribe();
    let weak = Arc::downgrade(st);
    rt.spawn(async move {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            let received = rx.recv().await;
            let Some(st) = weak.upgrade() else { return };
            let ev = match received {
                Ok(ev) => ev,
                Err(RecvError::Lagged(_)) => {
                    let mut seen = st.session_tool_lists.lock();
                    let live: HashSet<_> = st.backend.live_session_ids().into_iter().collect();
                    seen.retain(|id, _| live.contains(id));
                    continue;
                }
                Err(RecvError::Closed) => return,
            };
            let result = match ev {
                ServerEvent::SessionUpserted(info) => {
                    // Most updates only change metadata. Avoid cloning the guard
                    // maps unless the queue actually moved.
                    if st.guard.lock().previous_queue_len(info.id) == info.queued { continue; }
                    st.edit_guard(|guard| guard.observe_session(&info, crate::model::now_ms()))
                }
                ServerEvent::SessionRemoved { id } => {
                    st.session_tool_lists.lock().remove(&id);
                    st.card_guard_attempts.lock().forget(id);
                    st.edit_guard(|guard| guard.forget(id))
                }
                _ => continue,
            };
            if let Err(error) = result { tracing::warn!("{error}"); }
        }
    });
}

/// Largest request body for `POST /mcp` and `POST /api/rpc`: a 1 MiB note or panel HTML whose
/// every character arrives `\uXXXX`-escaped is about 6 MiB (Axum's default would be 2 MiB).
pub const BODY_MAX: usize = 8 * 1024 * 1024;

pub fn router(hub: Arc<Hub>) -> anyhow::Result<Router> {
    let limits = guard::Limits::from_env();
    if limits.allow_shell {
        tracing::warn!(
            "{}=1: agents may run shell commands through MCP",
            guard::ENV_ALLOW_SHELL
        );
    }
    if limits.cross_workspace {
        tracing::warn!(
            "{} is retired: use directional sharing rules in Muster's sidebar (Channels ⋯ → Session communication)",
            guard::ENV_CROSS_WORKSPACE
        );
    }
    let st = Arc::new(McpState::try_with_limits(HubBackend(hub.clone()), limits)?);
    hub.set_mcp(Arc::downgrade(&st));
    spawn_tracker(&st);
    Ok(Router::new()
        .route("/", post(handle_post).layer(axum::extract::DefaultBodyLimit::max(BODY_MAX)).get(not_allowed).delete(not_allowed))
        .with_state(st))
}

/// Run tool `name` as session `caller`, for a call that session made through the CLI (rpc.rs):
/// the same guards and rate limits as over MCP. Ok(text) or Err(the tool's error text).
pub async fn call_as(hub: &Hub, caller: crate::model::SessionId, name: &str, args: serde_json::Value) -> Result<String, String> {
    let st = hub.mcp().ok_or("the MCP server isn't running")?;
    match protocol::call_audited(&st, caller, name, args).await {
        Ok(o) if !o.is_error => Ok(o.text),
        Ok(o) => Err(o.text),
        Err(()) => Err(format!("unknown tool {name}")),
    }
}

fn header_str(h: &HeaderMap, name: &str) -> Option<String> {
    h.get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

fn accepts_event_stream(headers: &HeaderMap) -> bool {
    headers.get_all(header::ACCEPT).iter().filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(',')).any(|range| {
            let mut parts = range.split(';');
            parts.next().unwrap_or_default().trim().eq_ignore_ascii_case("text/event-stream")
                && parts.filter_map(|p| p.trim().split_once('=')).all(|(key, value)| {
                    !key.trim().eq_ignore_ascii_case("q")
                        || value.trim().parse::<f32>().is_ok_and(|q| q > 0.0 && q <= 1.0)
                })
        })
}

pub fn extract_headers(h: &HeaderMap) -> ReqHeaders {
    ReqHeaders {
        authorization: header_str(h, "authorization"),
        origin: header_str(h, "origin"),
        protocol_version: header_str(h, "mcp-protocol-version"),
        mcp_method: header_str(h, "mcp-method"),
        mcp_name: header_str(h, "mcp-name"),
    }
}

tokio::task_local! {
    /// The TCP peer of the `/mcp` request being handled, for tools that check which program
    /// called them (`start_fresh` and `merge_pr`).
    pub static PEER: Option<std::net::SocketAddr>;
}

/// A session token may be readable by other processes of the same user. Sensitive
/// tools also require evidence that the TCP connection belongs to the calling run.
pub(crate) fn own_processes(peer: Option<std::net::SocketAddr>, port: u16, pid: Option<u32>) -> Result<(), String> {
    let (Some(peer), Some(pid)) = (peer, pid) else {
        return Err("Muster can't tell which program made this call, so it can't be sure it is your own".into());
    };
    let server = std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), port);
    let roots = std::collections::HashSet::from([pid]);
    // A non-isolated terminal host can put every session in one cgroup distinct
    // from the daemon's. Only a visible holder in the caller's process tree proves ownership.
    match crate::server::connection_holder_seen(peer, server, &roots, &[]) {
        crate::server::Holder::Inside(_) => Ok(()),
        crate::server::Holder::Outside => Err("this call doesn't come from your own session's processes".into()),
        crate::server::Holder::Unknown(why) => Err(format!("Muster can't tell which program made this call ({why})")),
    }
}

async fn handle_post<B: Backend>(
    State(st): State<Arc<McpState<B>>>,
    peer: Option<axum::Extension<crate::server::Peer>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let peer = peer.and_then(|p| p.0.addr);
    let accepts_sse = accepts_event_stream(&headers);
    let headers = extract_headers(&headers);
    let (caller, post) = match protocol::parse_post(&st, &headers, &body) {
        Ok(request) => request,
        Err(reply) => return json_response(reply),
    };
    if let protocol::Post::Single(request) = &post {
        tracing::debug!(method = %request.method, modern = request.modern, "MCP request");
        if request.modern && request.method == "subscriptions/listen" {
            return subscription_response(st, caller, request, accepts_sse);
        }
        if accepts_sse && request.method == "tools/call" {
            let token = request.params.get("_meta").and_then(|meta| meta.get("progressToken"))
                .filter(|t| t.is_string() || t.is_i64() || t.is_u64()).cloned();
            let notice_due = !request.modern && st.needs_tool_list(caller, false);
            if token.is_some() || notice_due {
                let state = st.clone();
                let call = PEER.scope(peer, async move {
                    protocol::dispatch_post(&state, &headers, caller, post).await
                });
                return stream_tool_response(call, token, HEARTBEAT, notice_due,
                    move || st.record_tool_list(caller, false)).await;
            }
        }
    }
    json_response(PEER.scope(peer, protocol::dispatch_post(&st, &headers, caller, post)).await)
}

/// The catalogue is immutable for the lifetime of this backend. Recheck it after
/// acknowledgment in case tools/list raced the opening of this subscription.
fn subscription_response<B: Backend>(
    st: Arc<McpState<B>>, caller: SessionId, request: &protocol::Request, accepts_sse: bool,
) -> Response {
    let id = &request.id;
    let error = |status, message| json_response(protocol::Reply::json(status,
        protocol::error_obj(id.clone(), protocol::INVALID_PARAMS, message, None)));
    if !accepts_sse {
        return error(406, "subscriptions/listen requires Accept: text/event-stream");
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Filter {
        #[serde(default)]
        tools_list_changed: bool,
    }
    let Some(filter) = request.params.get("notifications").filter(|v| v.is_object())
        .and_then(|v| Filter::deserialize(v).ok()) else {
        return error(200, "subscriptions/listen requires a valid notifications filter");
    };
    let tools = filter.tools_list_changed;
    let meta = json!({"io.modelcontextprotocol/subscriptionId": id});
    let ack = sse_message(json!({"jsonrpc":"2.0", "method":"notifications/subscriptions/acknowledged",
        "params":{"_meta":meta, "notifications": if tools { json!({"toolsListChanged":true}) } else { json!({}) }}}));
    let complete = sse_message(json!({"jsonrpc":"2.0", "id":id,
        "result":{"resultType":"complete", "_meta":meta}}));
    let mut closing = st.subscriptions_closing.subscribe();
    let notice = stream::iter([()]).filter_map(move |_| {
        let due = tools && !*st.subscriptions_closing.borrow() && st.needs_tool_list(caller, true);
        std::future::ready(due.then(|| sse_message(json!({"jsonrpc":"2.0",
            "method":"notifications/tools/list_changed", "params":{"_meta":meta}}))))
    });
    let end = stream::once(async move {
        let _ = closing.wait_for(|stopping| *stopping).await;
        complete
    });
    let messages = stream::iter([ack]).chain(notice).chain(end);
    let sse = Sse::new(messages.map(Ok::<_, Infallible>))
        .keep_alive(axum::response::sse::KeepAlive::new().interval(HEARTBEAT));
    ([("x-accel-buffering", "no")], sse).into_response()
}

tokio::task_local! {
    /// Only the authenticated call being polled for this POST may publish to its stream.
    static PROGRESS: watch::Sender<String>;
}

fn report_progress(message: impl FnOnce() -> String) {
    let _ = PROGRESS.try_with(|tx| {
        let message = message();
        tx.send_if_modified(|previous| {
            if *previous == message { return false; }
            *previous = message;
            true
        });
    });
}

struct Progress {
    token: Option<Value>,
    updates: watch::Receiver<String>,
    ticks: tokio::time::Interval,
    count: u64,
}

impl Progress {
    async fn next(&mut self) -> Event {
        let Some(token) = &self.token else { return std::future::pending().await };
        tokio::select! {
            _ = self.ticks.tick() => {}
            _ = self.updates.changed() => {}
        }
        self.count += 1;
        sse_message(json!({
            "jsonrpc": "2.0", "method": "notifications/progress",
            "params": {"progressToken": token, "progress": self.count,
                       "message": *self.updates.borrow_and_update()}
        }))
    }
}

/// Own the tool future in the HTTP body. Disconnecting drops it (including its audit and
/// wait guards). Let protocol validation run before committing to SSE and marking the catalog.
async fn stream_tool_response(
    call: impl Future<Output = protocol::Reply> + Send + 'static,
    token: Option<Value>,
    interval: Duration,
    notice_due: bool,
    claim_change: impl FnOnce() -> bool + Send + 'static,
) -> Response {
    let (tx, updates) = watch::channel("Waiting for the tool".to_owned());
    let mut call = Box::pin(if token.is_some() {
        PROGRESS.scope(tx, call).left_future()
    } else {
        call.right_future()
    });
    // Claim on the poll that returns the frame to the HTTP body. A response dropped
    // before that poll leaves another concurrent response free to deliver the notice.
    let notice = stream::once(async move { notice_due && claim_change() })
        .filter_map(|claimed| std::future::ready(claimed.then(list_changed)));
    if let Some(reply) = call.as_mut().now_or_never() {
        if reply.status == 200 && notice_due {
            let result = sse_message(reply.body.expect("tool call response"));
            return sse_events(notice.chain(stream::iter([result])));
        }
        return json_response(reply);
    }
    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut progress = Progress { token, updates, ticks, count: 0 };
    let mut first_progress = None;
    if !notice_due {
        tokio::select! {
            biased;
            reply = &mut call => return json_response(reply),
            event = progress.next() => first_progress = Some(event),
        }
    }
    let rest = stream::unfold(Some((call, progress)), |state| async move {
        let (mut call, mut progress) = state?;
        tokio::select! {
            biased;
            reply = &mut call => Some((sse_message(reply.body.expect("tool call response")), None)),
            event = progress.next() => Some((event, Some((call, progress)))),
        }
    });
    sse_events(notice.chain(stream::iter(first_progress)).chain(rest))
}

fn list_changed() -> Event {
    sse_message(json!({"jsonrpc":"2.0", "method":"notifications/tools/list_changed"}))
}

fn sse_events(events: impl Stream<Item = Event> + Send + 'static) -> Response {
    Sse::new(events.map(Ok::<_, Infallible>)).into_response()
}

fn sse_message(value: Value) -> Event {
    Event::default().event("message").data(value.to_string())
}

fn json_response(reply: protocol::Reply) -> Response {
    let status = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    match reply.body {
        Some(v) => (
            status,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            )],
            v.to_string(),
        )
            .into_response(),
        None => status.into_response(),
    }
}

/// No standalone SSE stream (legacy GET) and no sessions to delete.
async fn not_allowed() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, HeaderValue::from_static("POST"))],
    )
        .into_response()
}
