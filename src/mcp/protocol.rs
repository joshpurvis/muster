//! JSON-RPC + MCP protocol handling for the Streamable HTTP transport, independent of axum.
//!
//! Dual-era server (see modelcontextprotocol.io/specification/2026-07-28/basic/versioning):
//! - **Modern** (2026-07-28): stateless. Every request carries
//!   `params._meta["io.modelcontextprotocol/protocolVersion"]`; HTTP headers
//!   `MCP-Protocol-Version`, `Mcp-Method` and (for tools/call) `Mcp-Name` must mirror the body.
//!   Methods: server/discover, subscriptions/listen, tools/list, tools/call. Results carry `resultType`.
//! - **Legacy** (2025-11-25, 2025-06-18, 2025-03-26): `initialize` handshake,
//!   `notifications/initialized`, `ping`, tools/list, tools/call. We never mint
//!   `Mcp-Session-Id` (auth is the bearer token; the server is stateless), which the legacy
//!   spec allows. JSON-RPC batches (2025-03-26 only) are accepted.
//! The HTTP handler can stream progress around a single tools/call and send its reply last.

use base64::Engine;
use serde_json::{Map, Value, json};

use super::McpState;
use super::backend::Backend;
use super::tools;
use crate::model::{EventKind, SessionId};

pub const SERVER_NAME: &str = "muster";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const MODERN_VERSIONS: &[&str] = &["2026-07-28"];
/// Newest first; the first entry is our answer when a client asks for something unknown.
pub const LEGACY_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];
const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const HEADER_MISMATCH: i64 = -32020;
pub const UNSUPPORTED_VERSION: i64 = -32022;

const INSTRUCTIONS: &str = "muster runs many coding agents and shells side by side, grouped into channels \
(one task each, usually its own git worktree). You are one of those sessions. Use whoami to orient, \
list_channels/list_sessions to see what's running, spawn_session to delegate, send_message + wait_for_state \
to drive another agent, read_screen/get_recent_output to inspect it, post_to_channel to tell the human \
something, and get_diff to review work. Notes (note_list, note_read, note_write, note_append, note_open) are \
plain-text notes the human and every agent share: append to add without conflicts; a full write needs the rev \
from note_read. A named agent can set itself a one-off reminder up to 24 hours ahead (set_reminder) or propose a \
schedule that the human approves (propose_schedule). You cannot approve permission prompts; the human does that.";

/// What the server tells every agent about itself: INSTRUCTIONS, then how to mention things to
/// the human (src/links.rs).
fn instructions() -> String {
    format!("{INSTRUCTIONS} {}", crate::links::INSTRUCTION)
}

/// The HTTP headers we look at, already extracted (case-insensitively) by the caller.
#[derive(Debug, Default, Clone)]
pub struct ReqHeaders {
    pub authorization: Option<String>,
    pub origin: Option<String>,
    pub protocol_version: Option<String>,
    pub mcp_method: Option<String>,
    pub mcp_name: Option<String>,
}

impl ReqHeaders {
    pub fn bearer(&self) -> Option<&str> {
        let a = self.authorization.as_deref()?.trim();
        let (scheme, tok) = a.split_once(' ')?;
        scheme
            .eq_ignore_ascii_case("bearer")
            .then(|| tok.trim())
            .filter(|t| !t.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub status: u16,
    /// None = empty body (202 / 405).
    pub body: Option<Value>,
}

impl Reply {
    pub(super) fn json(status: u16, body: Value) -> Self {
        Self {
            status,
            body: Some(body),
        }
    }
    fn accepted() -> Self {
        Self {
            status: 202,
            body: None,
        }
    }
}

pub fn error_obj(id: Value, code: i64, message: impl Into<String>, data: Option<Value>) -> Value {
    let mut err = json!({"code": code, "message": message.into()});
    if let Some(d) = data {
        err["data"] = d;
    }
    json!({"jsonrpc": "2.0", "id": id, "error": err})
}

fn result_obj(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

/// Allow only loopback origins (DNS-rebinding protection). Absent Origin is fine (CLI clients).
pub fn origin_allowed(origin: &str) -> bool {
    let rest = match origin.split_once("://") {
        Some((scheme, rest)) if matches!(scheme, "http" | "https" | "tauri" | "wry") => rest,
        _ => return false,
    };
    let host = rest.split('/').next().unwrap_or("");
    let host = if let Some(h) = host.strip_prefix('[') {
        h.split(']').next().unwrap_or("")
    } else {
        host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host)
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
        || origin.starts_with("tauri://")
        || origin.starts_with("wry://")
}

/// Decode an `Mcp-Name`/`Mcp-Param-*` value that may use the `=?base64?...?=` sentinel.
pub fn decode_header_value(v: &str) -> Option<String> {
    match v
        .strip_prefix("=?base64?")
        .and_then(|r| r.strip_suffix("?="))
    {
        Some(b64) => base64::engine::general_purpose::STANDARD
            .decode(b64)
            .ok()
            .and_then(|b| String::from_utf8(b).ok()),
        None => Some(v.to_string()),
    }
}

fn all_versions() -> Vec<&'static str> {
    MODERN_VERSIONS
        .iter()
        .chain(LEGACY_VERSIONS)
        .copied()
        .collect()
}

fn server_info() -> Value {
    json!({"name": SERVER_NAME, "title": "muster", "version": SERVER_VERSION})
}

fn capabilities() -> Value {
    json!({"tools": {"listChanged": true}})
}

/// Authenticate before decoding the body or choosing a response transport.
pub(super) fn parse_post<B: Backend>(
    st: &McpState<B>, h: &ReqHeaders, body: &[u8],
) -> Result<(SessionId, Post), Reply> {
    if let Some(o) = &h.origin
        && !origin_allowed(o)
    {
        return Err(Reply::json(
            403,
            json!({"jsonrpc": "2.0", "error": {"code": INVALID_REQUEST, "message": "Forbidden origin"}}),
        ));
    }
    let Some(caller) = h.bearer().and_then(|t| st.backend.session_by_token(t)) else {
        return Err(Reply::json(
            401,
            json!({"jsonrpc": "2.0", "error": {"code": INVALID_REQUEST, "message": "Unauthorized: send `Authorization: Bearer <MUSTER_TOKEN>` (this session's token)"}}),
        ));
    };
    let msg = serde_json::from_slice(body).map_err(|e| Reply::json(
        400, error_obj(Value::Null, PARSE_ERROR, format!("Parse error: {e}"), None),
    ))?;
    Ok((caller, prepare_post(h, msg)?))
}

pub(super) enum Post {
    Batch(Vec<Value>),
    Single(Request),
}

pub(super) struct Request {
    pub id: Value,
    pub method: String,
    pub params: Map<String, Value>,
    pub modern: bool,
}

fn prepare_post(h: &ReqHeaders, msg: Value) -> Result<Post, Reply> {
    match msg {
        Value::Array(items) if items.is_empty() => Err(Reply::json(
            400, error_obj(Value::Null, INVALID_REQUEST, "Empty batch", None),
        )),
        Value::Array(items) => Ok(Post::Batch(items)),
        other => parse_message(h, other, false).map(Post::Single),
    }
}

pub(super) async fn dispatch_post<B: Backend>(
    st: &McpState<B>, h: &ReqHeaders, caller: SessionId, post: Post,
) -> Reply {
    match post {
        Post::Batch(items) => {
            let mut out = Vec::new();
            for item in items {
                let reply = match parse_message(h, item, true) {
                    Ok(request) => dispatch_request(st, h, caller, request).await,
                    Err(reply) => reply,
                };
                out.extend(reply.body);
            }
            if out.is_empty() { Reply::accepted() } else { Reply::json(200, Value::Array(out)) }
        }
        Post::Single(request) => dispatch_request(st, h, caller, request).await,
    }
}

async fn dispatch_request<B: Backend>(
    st: &McpState<B>, h: &ReqHeaders, caller: SessionId, request: Request,
) -> Reply {
    let Request { id, method, params, modern } = request;
    if modern {
        handle_modern(st, caller, id, &method, &params).await
    } else {
        handle_legacy(st, h, caller, id, &method, &params).await
    }
}

fn parse_message(h: &ReqHeaders, msg: Value, in_batch: bool) -> Result<Request, Reply> {
    let Value::Object(mut m) = msg else {
        return Err(Reply::json(
            400,
            error_obj(
                Value::Null,
                INVALID_REQUEST,
                "Invalid Request: expected a JSON-RPC object",
                None,
            ),
        ));
    };
    let id = m.remove("id");
    if m.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(Reply::json(
            400,
            error_obj(
                id.unwrap_or(Value::Null),
                INVALID_REQUEST,
                "Invalid Request: jsonrpc must be \"2.0\"",
                None,
            ),
        ));
    }
    let Some(method) = m.get("method").and_then(Value::as_str).map(str::to_string) else {
        // A JSON-RPC response from the client: we never send requests, so just accept it.
        if id.is_some() && (m.contains_key("result") || m.contains_key("error")) {
            return Err(Reply::accepted());
        }
        return Err(Reply::json(
            400,
            error_obj(
                id.unwrap_or(Value::Null),
                INVALID_REQUEST,
                "Invalid Request: missing method",
                None,
            ),
        ));
    };
    let Some(id) = id else {
        // Notification (notifications/initialized, notifications/cancelled, ...): accept.
        return Err(Reply::accepted());
    };
    if !(id.is_string() || id.is_number()) {
        return Err(Reply::json(
            400,
            error_obj(
                Value::Null,
                INVALID_REQUEST,
                "Invalid Request: id must be a string or number",
                None,
            ),
        ));
    }
    let params = match m.remove("params") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(p)) => p,
        Some(_) => {
            return Err(Reply::json(
                200,
                error_obj(id, INVALID_PARAMS, "params must be an object", None),
            ));
        }
    };
    let version = params.get("_meta").and_then(|meta| meta.get(META_VERSION)).and_then(Value::as_str);
    if version.is_some() && in_batch {
        return Err(Reply::json(200, error_obj(id, INVALID_REQUEST,
            "JSON-RPC batches are not supported for protocol 2026-07-28; send one request per POST", None)));
    }
    let modern = if let Some(ver) = version.filter(|_| method != "initialize") {
        validate_modern(h, &id, &method, &params, ver)?;
        true
    } else { false };
    Ok(Request { id, method, params, modern })
}

fn validate_modern(
    h: &ReqHeaders, id: &Value, method: &str, params: &Map<String, Value>, ver: &str,
) -> Result<(), Reply> {
    if !MODERN_VERSIONS.contains(&ver) {
        return Err(Reply::json(
            400,
            error_obj(
                id.clone(),
                UNSUPPORTED_VERSION,
                "Unsupported protocol version",
                Some(json!({"supported": all_versions(), "requested": ver})),
            ),
        ));
    }
    let mismatch = |what: String| {
        Reply::json(
            400,
            error_obj(
                id.clone(),
                HEADER_MISMATCH,
                format!("Header mismatch: {what}"),
                None,
            ),
        )
    };
    match h.protocol_version.as_deref() {
        Some(v) if v == ver => {}
        Some(v) => {
            return Err(mismatch(format!(
                "MCP-Protocol-Version header '{v}' does not match body '{ver}'"
            )));
        }
        None => return Err(mismatch("missing MCP-Protocol-Version header".into())),
    }
    match h.mcp_method.as_deref() {
        Some(v) if v == method => {}
        Some(v) => {
            return Err(mismatch(format!(
                "Mcp-Method header '{v}' does not match body '{method}'"
            )));
        }
        None => return Err(mismatch("missing Mcp-Method header".into())),
    }
    if method == "tools/call" {
        let body_name = params.get("name").and_then(Value::as_str).unwrap_or("");
        match h.mcp_name.as_deref().map(decode_header_value) {
            Some(Some(v)) if v == body_name => {}
            Some(Some(v)) => {
                return Err(mismatch(format!(
                    "Mcp-Name header '{v}' does not match body '{body_name}'"
                )));
            }
            Some(None) => return Err(mismatch("malformed Mcp-Name header".into())),
            None => return Err(mismatch("missing Mcp-Name header".into())),
        }
    }
    Ok(())
}

async fn handle_modern<B: Backend>(
    st: &McpState<B>, caller: SessionId, id: Value, method: &str, params: &Map<String, Value>,
) -> Reply {
    let meta = json!({META_SERVER_INFO: server_info()});
    let result = match method {
        "server/discover" => json!({
            "resultType": "complete",
            "supportedVersions": all_versions(),
            "capabilities": capabilities(),
            "instructions": instructions(),
            "ttlMs": 300_000,
            "cacheScope": "private",
            "_meta": meta,
        }),
        "tools/list" => json!({
            "resultType": "complete",
            "tools": st.list_tools(caller),
            "ttlMs": 300_000,
            "cacheScope": "private",
            "_meta": meta,
        }),
        "tools/call" => match call(st, caller, params).await {
            Ok(mut r) => {
                r["resultType"] = json!("complete");
                r["_meta"] = meta;
                r
            }
            Err((code, msg)) => return Reply::json(200, error_obj(id, code, msg, None)),
        },
        _ => {
            return Reply::json(
                404,
                error_obj(
                    id,
                    METHOD_NOT_FOUND,
                    format!("Method not found: {method}"),
                    None,
                ),
            );
        }
    };
    Reply::json(200, result_obj(id, result))
}

async fn handle_legacy<B: Backend>(
    st: &McpState<B>,
    h: &ReqHeaders,
    caller: SessionId,
    id: Value,
    method: &str,
    params: &Map<String, Value>,
) -> Reply {
    if let Some(v) = h.protocol_version.as_deref()
        && MODERN_VERSIONS.contains(&v)
    {
        return Reply::json(
            400,
            error_obj(
                id,
                HEADER_MISMATCH,
                format!(
                    "Header mismatch: MCP-Protocol-Version is '{v}' but the body has no \
                     params._meta[\"{META_VERSION}\"]"
                ),
                None,
            ),
        );
    }
    if let Some(v) = h.protocol_version.as_deref()
        && method != "initialize"
        && !LEGACY_VERSIONS.contains(&v)
    {
        return Reply::json(
            400,
            error_obj(
                id,
                INVALID_REQUEST,
                format!("Unsupported MCP-Protocol-Version: {v}"),
                Some(json!({"supported": all_versions()})),
            ),
        );
    }
    let result = match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("");
            let version = if LEGACY_VERSIONS.contains(&requested) {
                requested
            } else {
                LEGACY_VERSIONS[0]
            };
            json!({
                "protocolVersion": version,
                "capabilities": capabilities(),
                "serverInfo": server_info(),
                "instructions": instructions(),
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": st.list_tools(caller)}),
        "server/discover" => json!({
            "supportedVersions": all_versions(),
            "capabilities": capabilities(),
            "serverInfo": server_info(),
            "instructions": instructions(),
        }),
        "tools/call" => match call(st, caller, params).await {
            Ok(r) => r,
            Err((code, msg)) => return Reply::json(200, error_obj(id, code, msg, None)),
        },
        _ => {
            return Reply::json(
                200,
                error_obj(
                    id,
                    METHOD_NOT_FOUND,
                    format!("Method not found: {method}"),
                    None,
                ),
            );
        }
    };
    Reply::json(200, result_obj(id, result))
}

/// Log completed and cancelled calls once. An owner guard's refusal is no event: the ledger of
/// blocked work keeps its reason (src/blocked.rs), and what was in the refused card stays out of
/// the store.
struct Audit<'a, B: Backend> {
    st: &'a McpState<B>,
    caller: SessionId,
    tool: String,
    args: Value,
    done: bool,
}

impl<B: Backend> Audit<'_, B> {
    fn finish(&mut self, out: &Result<tools::ToolOutput, ()>) {
        if let Ok(o) = out {
            match o.audit {
                tools::AuditMode::GuardRefused { .. } => {
                    self.done = true;
                    return;
                }
                tools::AuditMode::RedactArgs => self.args = Value::Null,
                tools::AuditMode::Normal => {}
            }
        }
        self.write(matches!(out, Ok(o) if !o.is_error), false);
    }

    fn write(&mut self, ok: bool, cancelled: bool) {
        self.done = true;
        // Malformed calls and disconnected clients may never have passed the guards.
        if tools::card_write(&self.tool) && (cancelled || !self.args.is_object()) {
            self.args = Value::Null;
        }
        let channel = self.st.backend.session(self.caller).map(|s| s.channel_id);
        let mut data = json!({
            "session_id": self.caller,
            "tool": self.tool,
            "args": tools::truncate_args(&self.args),
            "ok": ok,
        });
        if cancelled {
            data["cancelled"] = json!(true);
        }
        self.st
            .backend
            .log_event(channel, Some(self.caller), EventKind::McpCall, data);
    }
}

impl<B: Backend> Drop for Audit<'_, B> {
    fn drop(&mut self) {
        if !self.done {
            self.write(false, true);
        }
    }
}

/// A tool call made for a session outside the MCP transport (its `muster send`/`ask` through
/// the CLI, rpc.rs): the same tool code and the same McpCall audit event (`via: "cli"`).
pub async fn call_audited<B: Backend>(
    st: &McpState<B>,
    caller: SessionId,
    name: &str,
    mut args: Value,
) -> Result<tools::ToolOutput, ()> {
    let out = tools::call_tool(st, caller, name, &args).await;
    if let Value::Object(m) = &mut args {
        m.insert("via".into(), json!("cli"));
    }
    let mut audit = Audit {
        st,
        caller,
        tool: name.to_string(),
        args,
        done: false,
    };
    audit.finish(&out);
    out
}

/// tools/call: run the tool, log an McpCall event in the caller's channel.
async fn call<B: Backend>(
    st: &McpState<B>,
    caller: SessionId,
    params: &Map<String, Value>,
) -> Result<Value, (i64, String)> {
    let name = params.get("name").and_then(Value::as_str);
    let args = params.get("arguments").cloned().unwrap_or(Value::Null);
    let mut audit = Audit {
        st,
        caller,
        tool: name.unwrap_or("").to_string(),
        args,
        done: false,
    };
    let Some(name) = name else {
        audit.write(false, false);
        return Err((INVALID_PARAMS, "tools/call requires params.name".into()));
    };
    let out = tools::call_tool(st, caller, name, &audit.args).await;
    audit.finish(&out);
    match out {
        Ok(o) => Ok(json!({"content": [{"type": "text", "text": o.text}], "isError": o.is_error})),
        Err(()) => Err((INVALID_PARAMS, format!("Unknown tool: {name}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins() {
        assert!(origin_allowed("http://127.0.0.1:7433"));
        assert!(origin_allowed("http://localhost"));
        assert!(origin_allowed("http://[::1]:9000"));
        assert!(origin_allowed("tauri://localhost"));
        assert!(!origin_allowed("http://evil.com"));
        assert!(!origin_allowed("http://127.0.0.1.evil.com:80"));
        assert!(!origin_allowed("null"));
    }

    #[test]
    fn header_decoding() {
        assert_eq!(decode_header_value("whoami").as_deref(), Some("whoami"));
        assert_eq!(
            decode_header_value("=?base64?SGVsbG8sIOS4lueVjA==?=").as_deref(),
            Some("Hello, 世界")
        );
        assert_eq!(decode_header_value("=?base64?!!!?="), None);
    }

    #[test]
    fn bearer_parsing() {
        let h = |a: &str| ReqHeaders {
            authorization: Some(a.into()),
            ..Default::default()
        };
        assert_eq!(h("Bearer abc").bearer(), Some("abc"));
        assert_eq!(h("bearer  abc ").bearer(), Some("abc"));
        assert_eq!(h("Basic abc").bearer(), None);
        assert_eq!(h("Bearer ").bearer(), None);
    }
}
