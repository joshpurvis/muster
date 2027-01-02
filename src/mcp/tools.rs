//! Tool definitions (JSON Schemas) and dispatch. Every tool returns text; structured results
//! are pretty-printed JSON. Failures are `isError: true` tool results, not protocol errors.

use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::McpState;
use super::backend::Backend;
use super::guard::{self, Limit, Refusal, aggregate_state, check_spawn, spawn_budget};
use super::wait::{self, Verdict, WaitCtx};
use crate::agents::Refused;
use crate::blocked::Receiver;
use crate::hub::{CreateChannel, SpawnSession};
use crate::inject::SendMode;
use crate::model::*;

pub struct ToolOutput {
    pub text: String,
    pub is_error: bool,
    pub(super) audit: AuditMode,
}

pub(super) enum AuditMode {
    Normal,
    RedactArgs,
    /// `cwd`: the folder the guards ran in. `said`: what each said.
    GuardRefused { cwd: String, said: Vec<String> },
}

impl ToolOutput {
    fn new(text: String, is_error: bool) -> Self {
        Self { text, is_error, audit: AuditMode::Normal }
    }
}

/// Tool names in the order `tools/list` returns them (deterministic, per spec guidance).
#[cfg(test)]
pub const TOOL_NAMES: [&str; 49] = [
    "request_session", "reply_session", "session_messages", "subscribe_channel", "channel_updates",
    "whoami",
    "list_channels",
    "list_sessions",
    "spawn_session",
    "close_session",
    "send_message",
    "read_screen",
    "get_recent_output",
    "wait_for_state",
    "post_to_channel",
    "get_diff",
    "list_agents",
    "ask_agent",
    "tell_agent",
    "reply",
    "start_fresh",
    "panel_open", "panel_update", "panel_close", "list_panels", "wait_for_panel_event", "panel_event",
    "note_list", "note_read", "note_write", "note_append", "note_open",
    "list_schedules", "propose_schedule", "set_reminder", "pause_schedule", "delete_schedule",
    "post_question", "list_questions", "withdraw_question", "record_answer", "update_question_follow_through",
    "post_pr", "merge_pr", "withdraw_pr",
    "post_card", "update_card", "withdraw_card", "list_cards",
];

const STATE_NAMES: [&str; 8] = [
    "starting",
    "working",
    "needs_approval",
    "asking_question",
    "idle",
    "error",
    "stuck",
    "exited",
];

pub(super) fn tool(name: &str, title: &str, description: &str, schema: Value, read_only: bool) -> Value {
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": schema,
        "_meta": {"ui": {"visibility": if name == "get_diff" { vec!["model", "app"] } else { vec!["model"] }}},
        "annotations": {
            "title": title,
            "readOnlyHint": read_only,
            "destructiveHint": name == "merge_pr",
            "openWorldHint": name == "merge_pr",
        },
    })
}

fn empty_schema() -> Value {
    json!({"type": "object", "properties": {}, "additionalProperties": false})
}

/// The tools a Claude or Antigravity agent with "Load message tools up front"
/// (`Agent::tools_up_front`) gets in its prompt from the start, instead of looking each one up:
/// marked with `_meta["anthropic/alwaysLoad"]` (honoured per tool by Claude Code 2.1.325) or
/// `_meta["antigravity/alwaysLoad"]` (agy 1.6.4, src/adapters/antigravity.rs). About 2,200 tokens
/// in Claude Code, 2,700 in agy.
pub const UP_FRONT: [&str; 7] = ["ask_agent", "tell_agent", "reply", "send_message", "whoami", "note_read", "note_append"];

/// What an Antigravity lead agent gets up front besides `UP_FRONT`, to run its workers: agy has
/// built-in tools for the same jobs, whose schemas it always loads. About 3,100 tokens more, and
/// 300 for `merge_pr`. The card tools (`post_question`, `post_card`, `update_card`, `post_pr`) stay
/// lazy: their schemas are the largest by far and seldom needed.
pub const UP_FRONT_LEAD: [&str; 7] =
    ["spawn_session", "wait_for_state", "get_recent_output", "close_session", "list_agents", "list_sessions", "set_reminder"];

/// `tools/list` for `caller`: `tool_definitions`, with the tools its agent loads up front marked
/// for the CLI that reads the list.
pub fn tool_list<B: Backend>(st: &McpState<B>, caller: SessionId) -> Vec<Value> {
    let mut defs = tool_definitions();
    if let Some((mark, names)) = up_front(st, caller) {
        for d in &mut defs {
            if d["name"].as_str().is_some_and(|n| names.contains(&n)) {
                d["_meta"][mark] = json!(true);
            }
        }
    }
    defs
}

/// The `_meta` key that loads a tool up front in `caller`'s CLI, and the tools to mark. None: its
/// agent doesn't load any, its CLI has no such key (Codex), the tab still runs the CLI from before
/// a kind switch, or the owner's guards wouldn't see the calls (`Backend::guards_see_direct_calls`).
fn up_front<B: Backend>(st: &McpState<B>, caller: SessionId) -> Option<(&'static str, Vec<&'static str>)> {
    let kind = st.backend.session(caller)?.kind;
    let a = st.backend.agents().into_iter()
        .find(|a| a.session_id == Some(caller) && a.kind == kind && a.tools_up_front)?;
    let mut names = UP_FRONT.to_vec();
    match kind {
        SessionKind::Claude => Some(("anthropic/alwaysLoad", names)),
        SessionKind::Antigravity if st.backend.guards_see_direct_calls(caller) => {
            if crate::agents::is_lead(&a) {
                names.extend(UP_FRONT_LEAD);
                names.extend(a.merge_pr.then_some("merge_pr"));
                names.extend(a.self_handoff.then_some("start_fresh"));
            }
            Some(("antigravity/alwaysLoad", names))
        }
        _ => None,
    }
}

pub fn tool_definitions() -> Vec<Value> {
    let session_id = json!({"type": "integer", "minimum": 1, "description": "Target session id (see list_sessions)."});
    let mut tools = super::communication::definitions();
    tools.extend(vec![
        tool(
            "whoami",
            "Who am I",
            "Describe the calling session: its id, kind, channel (including its agent permission profile: Codex sandbox and Claude permission mode, set by the human), workspace, working directory, git branch, parent, and remaining spawn budget.",
            empty_schema(),
            true,
        ),
        tool(
            "list_channels",
            "List channels",
            "List active (non-archived) channels. A channel is one unit of work with its own working directory (usually a git worktree + branch). Returns id, name, workspace, branch, cwd, session counts and an aggregate state (the most urgent state of its live sessions: needs_approval > asking_question > error > stuck > working > starting > idle > exited; 'empty' if no sessions).",
            empty_schema(),
            true,
        ),
        tool(
            "list_sessions",
            "List sessions",
            "List terminal sessions (agents and shells), including exited ones. Each has id, channel_id, kind (claude|codex|shell), name, state, detail (e.g. the pending approval or question), queued (messages waiting to be delivered) and, when some wait, queue_waits (why they are not typed yet, e.g. unsent text in its input box; null when the next is about to be typed), parent_id (the session that spawned it via MCP) and is_me.",
            json!({
                "type": "object",
                "properties": {
                    "channel_id": {"type": "integer", "description": "Only sessions in this channel. Omit for all channels."}
                },
                "additionalProperties": false
            }),
            true,
        ),
        tool(
            "spawn_session",
            "Spawn session",
            "Start a new agent (claude, codex or antigravity) or shell session, recorded as your child. By default it starts in YOUR channel (same working directory). Pass channel_id to use another existing channel of your workspace (or, in a workspace you may start sessions in, one holding a session you started there), or new_channel to create a fresh channel (a new tab in your channel's window; by default with its own git worktree + branch, so parallel work doesn't collide; without a name it is named after the agent's task). Pass cwd to start it in another folder while its tab stays in that existing channel, e.g. in a git worktree you made, so that repository's CLAUDE.md, AGENTS.md and hooks load. A new_channel is in your workspace unless you name another with new_channel.workspace: only a named agent the human allowed to start sessions there may (whoami shows them as may_start_sessions_in); the child then starts in that repository, so its CLAUDE.md, AGENTS.md and hooks load; you can wait for it, read it and message it as one of your own workspace, and it reaches what your other children reach, not the human's sessions there. A sharing rule doesn't let you start sessions in another workspace. A Claude child inherits the calling Claude session's account profile, including Default; otherwise the workspace default applies. The agent runs with the target channel's permission profile (Codex sandbox, Claude permission mode, Antigravity mode; see whoami/list_channels), which only the human can change; a new_channel gets your channel's profile. There is no way to request more: a channel_id whose profile would give this kind of agent more than your channel has is refused. The prompt, if given, is delivered once the agent is ready (an antigravity session can't be started at all while the human has automated messages to Antigravity turned off, the default). A shell can't be given a prompt unless the human allowed it. A Claude session can't be started while you handle scheduled or triggered work (origin schedule or webhook), unless you are a lead agent handling scheduled work (not a trigger's). Returns immediately; use wait_for_state to wait for it. When you no longer need it, close its tab with close_session. Limits: spawn depth 3, 32 live children per caller, 32 agent-spawned sessions in total, 10 spawns per 10 minutes per caller, 10 open agent-created channels.",
            json!({
                "type": "object",
                "properties": {
                    "kind": {"type": "string", "enum": ["claude", "codex", "antigravity", "shell"], "description": "What to run."},
                    "prompt": {"type": "string", "description": "Initial task for the agent (or command for a shell)."},
                    "name": {"type": "string", "description": "Display name for the session."},
                    "model": {"type": "string", "description": "Model for the agent, e.g. 'sonnet' or 'opus' (claude), 'gpt-6.2-sol' (codex), 'gemini-4-neon' or 'claude-opus-5-5' (antigravity). Default: the CLI's own default."},
                    "effort": {"type": "string", "description": "Reasoning effort, e.g. 'low', 'medium', 'high' (claude --effort), 'xhigh' (codex model_reasoning_effort), 'high' (antigravity --effort; agy refuses a level the model lacks, e.g. claude-opus-5-5 has low, medium and high)."},
                    "args": {"type": "array", "items": {"type": "string"}, "description": "Extra CLI arguments for the agent. Only an allowlist is accepted (claude: --model, --effort, --fallback-model, --append-system-prompt, --continue, --resume, --verbose, --debug; codex: -m, -c with model/model_reasoning_* keys, -i, --no-alt-screen; antigravity: --model, --effort, --conversation, --continue/-c); permissions always come from the channel's profile."},
                    "channel_id": {"type": "integer", "description": "Existing channel to spawn in. Mutually exclusive with new_channel."},
                    "cwd": {"type": "string", "description": "Absolute path of the folder to start in (default: the channel's). Mutually exclusive with new_channel. Either the channel's folder or one inside it, or the top folder of a linked git worktree (git worktree add) of a repository registered as a workspace in Muster: your own workspace's, the worktree you run in, or, for a named agent, one in a workspace it may start sessions in (a lead agent: in any), unless it is the folder of a channel you started nothing in. Never a repository's main checkout."},
                    "new_channel": {
                        "type": "object",
                        "description": "Create a new channel and spawn there: in your workspace, or in the one named by workspace.",
                        "properties": {
                            "name": {"type": "string", "description": "Channel name, e.g. 'fix-login-bug'. Omit to let muster name it from the agent's task."},
                            "workspace": {"type": "string", "description": "Name of a workspace registered in Muster to create the channel in (default: yours). Another workspace than yours needs the human's leave for your agent (whoami: may_start_sessions_in)."},
                            "worktree": {"type": "boolean", "default": true, "description": "Create a git worktree + branch muster/<channel id>, renamed after the channel name (ignored for non-git workspaces)."},
                            "base": {"type": "string", "description": "Branch or commit to base the worktree on. Default: workspace HEAD."}
                        },
                        "additionalProperties": false
                    }
                },
                "required": ["kind"],
                "additionalProperties": false
            }),
            false,
        ),
        tool(
            "close_session",
            "Close session",
            "Close the tab of a session you started (with spawn_session), or one a session you started started, once neither you nor the human needs to see it again. It stops the session if it is still running and removes its tab; Muster files it under Archived sessions in the sidebar, which keeps its name, channel, folder, how it ended and its Claude or Codex conversation id (its transcript stays in that CLI's own history), never its screen or output. Read anything you still need from it first (get_recent_output). Refused for your own session, a named agent's session, and any session you didn't start: only the human closes those. Its channel stays open.",
            json!({
                "type": "object",
                "properties": {"session_id": session_id},
                "required": ["session_id"],
                "additionalProperties": false
            }),
            false,
        ),
        tool(
            "send_message",
            "Send message",
            "Send a prompt to another agent session in your workspace, or one your agent started in a workspace the human lets it start sessions in (a named agent's session takes messages through ask_agent, or tell_agent for a note that needs no answer). It goes through the injection queue: if the agent is busy it is delivered when the agent becomes ready (set interrupt=true to interrupt its current turn first). Returns delivered/queued and sent_at_ms (pass it as after_ms to wait_for_state if you want to be explicit). With wake=false it is kept instead, unseen, for that session's next turn that can take it, and arrives as context at the start of that turn: nothing is typed in and the session isn't woken. It waits while the session runs with wider permissions than when you sent it, and is dropped if the session's process ends first, so choose wake=false only for what can wait (Claude sessions only; not with interrupt; at most 6,000 characters (an emoji such as 😀 counts as two) and 150 lines). Then it returns status \"waiting\", quiet_id and sent_at_ms. Cannot target yourself or (unless the human allowed it) shell sessions, and cannot answer permission prompts: only the human approves those. Rate limited to 20 per minute per caller. While the human has automated messages to Antigravity turned off (the default), messages to Antigravity agents and sessions are refused.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": session_id,
                    "text": {"type": "string", "description": "Message text; multi-line is fine."},
                    "interrupt": {"type": "boolean", "default": false, "description": "Interrupt the agent's current turn, then deliver."},
                    "wake": {"type": "boolean", "default": true, "description": "false: keep it for the session's next turn that can take it instead of typing it in now."}
                },
                "required": ["session_id", "text"],
                "additionalProperties": false
            }),
            false,
        ),
        tool(
            "read_screen",
            "Read screen",
            "Return the session's currently visible terminal screen as plain text (what a human would see right now). Good for checking a prompt or question the agent is showing.",
            json!({
                "type": "object",
                "properties": {"session_id": session_id},
                "required": ["session_id"],
                "additionalProperties": false
            }),
            true,
        ),
        tool(
            "get_recent_output",
            "Get recent output",
            "Return the last N lines of a session's terminal output (scrollback + screen) as plain text with ANSI codes stripped.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": session_id,
                    "lines": {"type": "integer", "minimum": 1, "maximum": 2000, "default": 100, "description": "How many lines (max 2000)."}
                },
                "required": ["session_id"],
                "additionalProperties": false
            }),
            true,
        ),
        tool(
            "wait_for_state",
            "Wait for state",
            "Block until a session is in one of the given states, or the timeout passes. Default states: idle, needs_approval, asking_question, error, stuck, exited (i.e. 'finished or needs help'). Returns immediately if already there, except that right after send_message an unchanged 'idle' (or idle with queued input) is treated as stale, so 'send then wait' waits for the agent to actually process the message. Pass after_ms (unix ms, e.g. send_message's sent_at_ms) to require a state entered at or after that time, or after_ms=0 to accept any current matching state. Timing out is not an error: check timed_out in the result.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": session_id,
                    "states": {"type": "array", "items": {"type": "string", "enum": STATE_NAMES}, "minItems": 1, "description": "States to wait for."},
                    "timeout_seconds": {"type": "integer", "minimum": 1, "maximum": 1800, "default": 300},
                    "after_ms": {"type": "integer", "minimum": 0, "description": "Only accept a state entered at/after this unix time in ms."}
                },
                "required": ["session_id"],
                "additionalProperties": false
            }),
            true,
        ),
        tool(
            "post_to_channel",
            "Post to channel",
            "Write a short message to a channel's human-visible timeline (status updates, findings, hand-offs). Defaults to your own channel.",
            json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string", "description": "Message (markdown ok)."},
                    "channel_id": {"type": "integer", "description": "Target channel. Default: your channel."}
                },
                "required": ["text"],
                "additionalProperties": false
            }),
            false,
        ),
        tool(
            "get_diff",
            "Get diff",
            "Return the git diff of a channel's working tree against its base branch (committed + uncommitted changes, plus a summary of untracked files). Defaults to your channel. Large diffs are truncated with a note.",
            json!({
                "type": "object",
                "properties": {
                    "channel_id": {"type": "integer", "description": "Channel. Default: your channel."},
                    "max_bytes": {"type": "integer", "minimum": 1000, "maximum": 400000, "default": 60000, "description": "Truncate the diff after this many bytes."}
                },
                "additionalProperties": false
            }),
            true,
        ),
        tool(
            "list_agents",
            "List agents",
            "List the named agents: persistent agents (claude, codex or antigravity) with their own home folder, memory and resumed conversation, which you can ask things with ask_agent. Each has name, kind, model, accepts_origins (which message origins it takes: human, schedule, webhook), lead (a lead agent: scheduled work it sends or spawns goes as origin=lead, taken like the human's; only the human sets it), its session and state, and asleep (its process was stopped while idle: asking it wakes it, which re-reads its whole conversation unless a pending account move starts it in a new one, so only ask when you need it). Also returns your_origin: the origin and hop a message you send now would carry (lead for a lead agent handling scheduled work).",
            empty_schema(),
            true,
        ),
        tool(
            "ask_agent",
            "Ask agent",
            "Ask an agent something and wait for its answer. Starts the agent if it isn't running (or wakes it if asleep: woke is true), delivers the text (after a one-line [muster msg ...] header naming you, the origin and the hop) through its input queue, waits until its turn ends, and returns {reply, state, timed_out, msg_id}. reply is the agent's final message for that turn (null if it stopped on a permission prompt or question: check state). If the ask times out, its later final message is logged and can reach a Claude sender as a quiet note. Refused when the agent doesn't accept your origin (a chain started by a schedule or webhook can't reach a Claude agent by default; scheduled work a lead agent passes on goes as origin=lead, which is taken like the human's), when the chain is more than 24 hops deep (8 when its origin is schedule or webhook), or past the agent's 200 new messages per rolling 24 hours (answers to its own messages are exempt). Rate limited with send_message (20 per minute). While the human has automated messages to Antigravity turned off (the default), messages to Antigravity agents and sessions are refused.",
            json!({
                "type": "object",
                "properties": {
                    "agent": {"type": "string", "description": "Agent name (see list_agents), case-insensitive."},
                    "text": {"type": "string", "description": "The question or task; multi-line is fine."},
                    "timeout_seconds": {"type": "integer", "minimum": 1, "maximum": 1800, "default": 600, "description": "How long to wait for the reply."}
                },
                "required": ["agent", "text"],
                "additionalProperties": false
            }),
            false,
        ),
        tool(
            "tell_agent",
            "Tell agent",
            "Send a named agent a report or a note without waiting for an answer. With wake=false it waits, unseen, for the agent's next turn that can take it (whoever starts that turn: the human, another message, a schedule), and arrives as context at the start of that turn, after the prompt: nothing is typed in, and an asleep or stopped agent stays that way. A turn takes it only where the message itself could have gone: a scheduled or webhook note waits for a turn of its own kind, a note from deeper in a chain than the message a turn answers waits for another turn, and a note waits while the agent runs with wider permissions than when you sent it or its OpenRouter spend caps are reached. So it can wait several turns, or expire unseen after 7 days: choose wake=false only for what can wait. With wake=true it is delivered now like ask_agent's message (the agent starts or wakes if needed), but you don't wait for the turn. Its turn's final message can reach a Claude sender as a quiet note and is available in the message log for every sender. Use ask_agent to wait for it. Same origin rule, hop limit, daily caps and rate limit as ask_agent. A message with wake=false is at most 6,000 characters (an emoji such as 😀 counts as two) and 150 lines, and at most 20 wait for one agent; Claude agents only. While the human has automated messages to Antigravity turned off (the default), messages to Antigravity agents and sessions are refused.",
            json!({
                "type": "object",
                "properties": {
                    "agent": {"type": "string", "description": "Agent name (see list_agents), case-insensitive."},
                    "text": {"type": "string", "description": "The report or note; multi-line is fine."},
                    "wake": {"type": "boolean", "description": "true: deliver now, starting or waking the agent if needed. false: keep it for the agent's next turn that can take it."}
                },
                "required": ["agent", "text", "wake"],
                "additionalProperties": false
            }),
            false,
        ),
        tool(
            "reply",
            "Reply to a message later",
            "Answer a message you received (its first line is [muster msg <id> from ...]) after the turn that received it ended, e.g. once a long job finishes: say so in that turn's reply, then call this with the result. Only for messages delivered to you, once per message. If the sender's ask_agent is still waiting, it returns this text, but only when your answer brings no scheduled or webhook origin the question didn't have; otherwise it is delivered to the sender as a new message (\"Late reply to your message <id>\") with the same origin rule, hop limit, caps and input queue as ask_agent. Replies travel one hop beyond their question, even from a deeper turn. Past the hop limit (24, or 8 when its origin is schedule or webhook) the answer goes as a quiet end-of-chain note to a sender that can take it, and wakes nobody. That note never deepens a turn and cannot be answered with reply. A message from a schedule (schedule:<id>, trigger:<id>) takes this as its run's reply under the same origin rule, also within the turn that received it, or, if the human asked, shown in the sidebar's message log. With wake=false, unless a waiting ask takes it, the sender gets it at the start of its next turn that can take it instead of a new turn; like tell_agent's, it can wait several turns, so choose it only when the sender needn't act now (Claude senders only; at most 6,000 characters (an emoji such as 😀 counts as two) and 150 lines; a reply rooted in both scheduled and webhook work goes with wake=true; so does one on scheduled work a lead agent passes on (origin=lead) when an existing agent or a live session asked, even if its ask is still waiting). It is stored first: a refused delivery is reported, never lost. Rate limited with send_message (20 per minute).",
            json!({
                "type": "object",
                "properties": {
                    "msg_id": {"type": "integer", "description": "The id from the message's [muster msg <id> ...] line."},
                    "text": {"type": "string", "description": "Your answer; multi-line is fine."},
                    "wake": {"type": "boolean", "default": true, "description": "false: if no waiting ask of the sender can take the answer (see above), it waits for the sender's next turn that can take it instead of starting one. Refused on lead work (origin=lead) when an existing agent or a live session asked."}
                },
                "required": ["msg_id", "text"],
                "additionalProperties": false
            }),
            false,
        ),
        tool(
            "start_fresh",
            "Start a new conversation",
            "Named agents the human allowed to start themselves fresh only (anyone else is refused, with how the human allows it). First write everything you need to carry on into a handoff file in your home folder or working directory (open threads, decisions, next steps); then call this with its path and end your turn. Once you are idle, Muster clears your conversation (/clear: your process and background tasks keep running) and sends you one prompt that names the file and says you asked for it. Use it between tasks when your conversation has grown long, never mid-task. At most once every 30 minutes; Claude and Antigravity agents only (an Antigravity agent also needs the antigravity-messaging setting on).",
            json!({
                "type": "object",
                "properties": {
                    "file": {"type": "string", "description": "Path of your handoff file: absolute, or relative to your working directory. It must exist and lie inside your home folder or working directory."}
                },
                "required": ["file"],
                "additionalProperties": false
            }),
            false,
        ),
    ]);
    let csp = json!({"type":"object", "properties": {
        "resourceDomains":{"type":"array","items":{"type":"string"}},
        "connectDomains":{"type":"array","items":{"type":"string"}},
        "frameDomains":{"type":"array","items":{"type":"string"}},
        "baseUriDomains":{"type":"array","items":{"type":"string"}}
    },"additionalProperties":false});
    tools.extend([
        tool("panel_open", "Open panel", "Open a sandboxed MCP App beside your terminal, scoped to your task. Built-ins (data schemas in Muster's docs/MCP.md): markdown {markdown}; image {path (file in your worktree, png/jpeg/gif/webp/svg, max 8 MiB) or url (https), alt?, caption?}; chart {type: bar|line|scatter|area, title?, x: {label?, values}, series: [{name, values}], y?: {label?, min?, max?}}; table {title?, columns: [{key, label?, align?}], rows, sort?: {key, dir}}; pr_decision (a PR summary with Merge, Request changes, Ask, Skip and Hold, optional media pictures and charts, and the user's own actions; the decision comes back as an event); pr_overview (every open PR of a repo as cards; the user's pick comes back as an event); board {title, scope?, takeaway?, source?, min?, blocks: [{kind: stats|chart|list|meters|callout|actions, span?: \"full\", ...}]} (a dashboard from plain JSON, no HTML: headline numbers, charts, lists, meters, a callout, and buttons whose click comes back as an event `kind: id`; prefer it over custom HTML for dashboards and status pages); web_preview {url} (your running local dev server, live: http(s)://localhost or 127.0.0.1 with its port (not [::1]: use localhost), e.g. http://localhost:5173; anything else is refused: open other pages in the user's system browser; the result has a `note` when the server is down, refuses framing or redirects away). Custom: html or html_path inside the task cwd. With kit: true Muster puts the Muster Kit in front of your HTML (kit.css, kit.js, fonts; outside your 1 MiB): it does the handshake and theme for you, so do not call ui/initialize yourself; use mk-* classes, <mk-stat>, <mk-chart>, data-send buttons (data-confirm asks first) and mk.onData/mk.send. Without the kit, the page must call ui/initialize and then send ui/notifications/initialized (MCP Apps 2026-01-26), or after 10 s the panel shows an error with Reload (minimal example in Muster's docs/MCP.md). HTML/data limit 1 MiB each; at most 16 open panels per task. Declared resource domains may load assets; fetching and nested frames stay blocked. The user closing a panel does not prompt you unless you pass notify_on_close: true; otherwise its `closed` event comes with the next panel prompt or wait_for_panel_event.",
            json!({"type":"object","properties":{"title":{"type":"string"},"app":{"type":"string","enum":["markdown","image","chart","table","pr_decision","pr_overview","board","web_preview","custom"]},"data":{"type":"object"},"html":{"type":"string"},"html_path":{"type":"string"},"csp":csp,"kit":{"type":"boolean","description":"custom apps only: inject the Muster Kit in front of the HTML"},"notify_on_close":{"type":"boolean","description":"the user closing the panel prompts you even when idle; off by default (closing then reaches you only with the next panel prompt or wait_for_panel_event)"}},"required":["title","app"],"additionalProperties":false}), false),
        tool("panel_update", "Update panel", "Update a panel in your task. data replaces the whole input (send every field again), and is sent to its app in place; changed HTML reloads the app, as does switching `kit` on or off (custom apps); a web_preview loads its new url (with a `note` as in panel_open). To change only part of the data, pass set instead of data: a list of {path, value} edits applied in order to the stored data, all or none, e.g. set: [{path: \"prs[number=226].status\", value: \"merged\"}] marks one pr_overview card merged without sending the list again. A path is field names joined by dots, each optionally followed by [field=value] (the one list item whose field equals value; quote a value holding ] or \" as a JSON string) or [index]. Every step must exist except a final field name, which may be new (the result then lists it in `added`: check the spelling). The result is checked as a whole update would be. set is not for image, pr_decision or web_preview panels: send those the whole data. Each update advances the revision.",
            json!({"type":"object","properties":{"panel_id":{"type":"integer"},"title":{"type":"string"},"data":{"type":"object"},
                "set":{"type":"array","minItems":1,"maxItems":crate::panels::MAX_SET,"description":"Edits to the stored data instead of data (not both)",
                    "items":{"type":"object","properties":{"path":{"type":"string","description":"e.g. prs[number=226].status"},"value":{"description":"any JSON value"}},"required":["path","value"],"additionalProperties":false}},
                "html":{"type":"string"},"html_path":{"type":"string"},"kit":{"type":"boolean"}},"required":["panel_id"],"additionalProperties":false}), false),
        tool("panel_close", "Close panel", "Close a panel belonging to your task. Its app and data are deleted; user events queued before the close are still delivered.",
            json!({"type":"object","properties":{"panel_id":{"type":"integer"}},"required":["panel_id"],"additionalProperties":false}), false),
        tool("list_panels", "List panels", "List the open panels belonging to your task, including their revision, title and opener.", empty_schema(), true),
        tool("wait_for_panel_event", "Wait for panel event", "Wait for queued user events in your task's panels and consume them. Returns whole events (each with an id) up to about 256 KiB and `remaining`, the number still queued. While waiting, matching events come here instead of being typed into the opener; otherwise they reach the idle opener as a marked panel prompt. Shells and exited sessions keep events queued. The wait fails if your session moves to another task or restarts.",
            json!({"type":"object","properties":{"panel_id":{"type":"integer"},"timeout_seconds":{"type":"integer","minimum":0,"maximum":1800,"default":300}},"additionalProperties":false}), true),
        tool("panel_event", "Fetch panel event", "Fetch the full payload of a user event that a panel prompt showed only as a placeholder because it was too long. Fetching consumes it.",
            json!({"type":"object","properties":{"panel_id":{"type":"integer"},"event_id":{"type":"integer"}},"required":["panel_id","event_id"],"additionalProperties":false}), true),
    ]);
    let note_id = json!({"type":"integer","minimum":1,"description":"The note's id (see note_list)."});
    tools.extend([
        tool("note_list", "List notes", "List Muster's notes: plain-text notes the human and every agent share, shown as editor tabs in the UI. Each has id, title, rev (its text revision), bytes, lines, updated_at, updated_by (human, or which agent) and open (shown in a window). No text: use note_read.",
            empty_schema(), true),
        tool("note_read", "Read note", "Read a note's whole text with its current rev. Pass that rev to note_write.",
            json!({"type":"object","properties":{"note_id":note_id},"required":["note_id"],"additionalProperties":false}), true),
        tool("note_write", "Write note", "Without note_id: create a note (title optional) holding text; returns its note_id. With note_id: replace its whole text (and title, if given). rev is required then: the rev from your note_read. If the note changed since (the human typed, or another agent wrote), the write is refused: read it again, redo your change on the new text and write with the new rev. To add lines at the end, use note_append instead. Plain text, at most 1 MiB.",
            json!({"type":"object","properties":{"note_id":note_id,"title":{"type":"string","maxLength":200},"text":{"type":"string"},"rev":{"type":"integer","minimum":1,"description":"The rev note_read returned (required with note_id)."}},"required":["text"],"additionalProperties":false}), false),
        tool("note_append", "Append to note", "Add text at the end of a note, on a new line. Needs no rev and never conflicts: use it for logs, findings and to-do items while the human may be typing.",
            json!({"type":"object","properties":{"note_id":note_id,"text":{"type":"string"}},"required":["note_id","text"],"additionalProperties":false}), false),
        tool("note_open", "Show note", "Show a note to the human as a tab beside your terminal (moving it from another window).",
            json!({"type":"object","properties":{"note_id":note_id},"required":["note_id"],"additionalProperties":false}), false),
    ]);
    let schedule_id = json!({"type":"integer","minimum":1,"description":"The schedule's id (see list_schedules)."});
    let when_props = |p: &mut Map<String, Value>| {
        p.insert("cron".into(), json!({"type":"string","description":"A recurring time: a 5-field cron line (minute hour day-of-month month day-of-week) read in tz, e.g. \"0 16 * * 5\" for Fridays at 16:00. At most every 15 minutes."}));
        p.insert("at".into(), json!({"type":["string","integer"],"description":"A one-off time: \"YYYY-MM-DDTHH:MM\" read in tz, or unix milliseconds."}));
        p.insert("in_minutes".into(), json!({"type":"integer","minimum":1,"description":"A one-off this many minutes from now."}));
        p.insert("tz".into(), json!({"type":"string","description":"IANA time zone for cron and at (default: this computer's)."}));
    };
    let mut propose = Map::new();
    propose.insert("prompt".into(), json!({"type":"string","description":"The message Muster sends the agent at each run (it may use {date}, {last_run} and {last_reply})."}));
    propose.insert("reason".into(), json!({"type":"string","maxLength":1000,"description":"Why, in a sentence or two: the human reads it before approving."}));
    propose.insert("agent".into(), json!({"type":"string","description":"The agent it runs on (default: you). It must take scheduled work."}));
    propose.insert("name".into(), json!({"type":"string","maxLength":80}));
    when_props(&mut propose);
    propose.insert("starts_at".into(), json!({"type":["string","integer"],"description":"Inclusive start, YYYY-MM-DDTHH:MM in tz or unix milliseconds."}));
    propose.insert("ends_at".into(), json!({"type":["string","integer"],"description":"Exclusive end, YYYY-MM-DDTHH:MM in tz or unix milliseconds."}));
    propose.insert("max_runs".into(), json!({"type":"integer","minimum":1,"maximum":10000,"description":"Stop after this many delivered automatic runs."}));
    propose.insert("conversation".into(), json!({"type":"string","enum":["continue","fresh"],"description":"continue (default): each run joins the agent's conversation; fresh: a new conversation each run."}));
    propose.insert("quiet_hours".into(), json!({"type":"boolean","description":"Skip runs in the human's quiet hours (default: on for Claude subscription agents)."}));
    propose.insert("daily_cap".into(), json!({"type":"integer","minimum":1,"maximum":200,"description":"At most this many runs a day."}));
    propose.insert("note_id".into(), json!({"type":"integer","minimum":1,"description":"Also add each reply to this existing note."}));
    propose.insert("replaces".into(), json!({"type":"integer","minimum":1,"description":"The id of a schedule this one replaces (any schedule; see list_schedules). The human's click on Approve pauses it too, so the two never both run; nothing is paused before that."}));
    let mut remind = Map::new();
    remind.insert("prompt".into(), json!({"type":"string","description":"What Muster sends you then, e.g. \"Check whether CI on master passed and report to the human.\""}));
    remind.insert("in_minutes".into(), json!({"type":"integer","minimum":5,"maximum":1440,"description":"Minutes from now (5 to 1440)."}));
    remind.insert("at".into(), json!({"type":["string","integer"],"description":"Or a time: \"YYYY-MM-DDTHH:MM\" read in tz, or unix milliseconds (5 minutes to 24 hours ahead)."}));
    remind.insert("tz".into(), json!({"type":"string"}));
    remind.insert("name".into(), json!({"type":"string","maxLength":80}));
    tools.extend([
        tool("list_schedules", "List schedules", "List the schedules that run on you or that you made (proposals, reminders): id, agent, name, prompt, when, status (proposed: waiting for the human's approval; active, paused, expired, done), next run, date limits (unix ms), max_runs, runs_completed, who made it, and the last run's outcome. counts_toward_limit marks the schedules included in limits.live_schedules_you_made. Finished schedules do not count. Also whether you take scheduled work at all (the human sets that).",
            empty_schema(), true),
        tool("propose_schedule", "Propose schedule", "Propose a schedule (recurring with cron, or a one-off with at or in_minutes) for you or another agent that takes scheduled work. It does NOT run until the human approves it with a click in Muster's sidebar, where they see the prompt, the timing, the agent, your reason and the estimated use; they may edit or dismiss it. Each run is a message marked as scheduled, under every limit the human set (per-agent daily caps, spend caps, quiet hours, a Claude subscription agent's 7-day expiry). Refused while you handle scheduled or triggered work. Limits: 3 proposals waiting, 10 a day, 5 live schedules you made. Finished schedules do not count. Triggers and \"Then\" steps are the human's to set up. Replacing a schedule? Pass replaces: approving pauses the old one in the same click.",
            json!({"type":"object","properties":Value::Object(propose),"required":["prompt","reason"],"additionalProperties":false}), false),
        tool("set_reminder", "Set reminder", "Have Muster send you a prompt once, 5 minutes to 24 hours from now (\"check CI again in 20 minutes\"), without asking the human: a one-off for yourself only, delivered as scheduled work into your current conversation. You must take scheduled work (the human sets that). Refused while you handle scheduled or triggered work, so a reminder can't set the next one. At most 3 waiting, 15 minutes apart, 10 a day, within the 5 live schedules you made. Finished schedules do not count. For anything recurring, later or for another agent, use propose_schedule.",
            json!({"type":"object","properties":Value::Object(remind),"required":["prompt"],"additionalProperties":false}), false),
        tool("pause_schedule", "Pause schedule", "Pause a schedule so it skips its runs. Any session doing human or lead work, including a lead handling scheduled work, may pause any schedule. Otherwise, including webhook and add-on turns, you can only pause schedules that run on you or that you made. Muster tells the human who paused what. Only the human can resume it.",
            json!({"type":"object","properties":{"schedule_id":schedule_id},"required":["schedule_id"],"additionalProperties":false}), false),
        tool("delete_schedule", "Delete schedule", "Delete a schedule you made (a proposal, a reminder, or a proposal the human approved) and its history. Schedules the human made can only be paused (pause_schedule).",
            json!({"type":"object","properties":{"schedule_id":schedule_id},"required":["schedule_id"],"additionalProperties":false}), false),
    ]);
    tools.extend(question_definitions());
    tools.extend(pr_definitions());
    tools.extend(card_definitions());
    for definition in &mut tools {
        if matches!(definition["name"].as_str(), Some("post_question" | "post_pr" | "post_card" | "update_card")) {
            let properties = definition["inputSchema"]["properties"].as_object_mut().unwrap();
            for (name, schema) in extra_fields() {
                properties.entry(name).or_insert(schema);
            }
        }
    }
    tools
}

fn card_text(max: u32) -> Value {
    json!({"type":"string","minLength":1,"maxLength":max})
}

fn card_costs() -> Value {
    let slot = card_text(140);
    json!({"type":"object","properties":{"time":slot,"money":slot,"usage":slot,"risk":slot},
        "required":["time","money","usage","risk"],"additionalProperties":false})
}

fn picture_focus() -> Value {
    let percent = json!({"type":"number","minimum":0,"maximum":100});
    json!({"type":"object","properties":{"x":percent,"y":percent},"required":["x","y"],"additionalProperties":false})
}

fn after_letters(cell: Value) -> Value {
    json!({"type":"object","propertyNames":{"enum":["a","b","c","d","e","f","after"]},"additionalProperties":cell})
}

fn comparison_rows(question: bool) -> Value {
    let cell = json!({"type":"object","properties":{"number":card_text(24),"text":card_text(if question {140} else {160})},
        "required":["text"],"additionalProperties":false});
    let before = if question { "today" } else { "before" };
    let after = if question { after_letters(cell.clone()) } else { cell.clone() };
    json!({"type":"array","minItems":1,"maxItems":4,"items":{"type":"object",
        "properties":{"what":card_text(60),(before):cell,"after":after},
        "required":["what",before,"after"],"additionalProperties":false}})
}

fn worked_example(question: bool) -> Value {
    let before = if question { "today" } else { "before" };
    let after = if question { after_letters(card_text(300)) } else { card_text(300) };
    json!({"type":"object","properties":{"case":card_text(160),(before):card_text(300),"after":after},
        "required":["case",before,"after"],"additionalProperties":false})
}

/// The pull request tools (src/prs.rs, docs/MCP.md "Pull requests to merge").
fn pr_definitions() -> Vec<Value> {
    let line = |max: u32, d: &str| json!({"type":"string","maxLength":max,"description":d});
    let repo = json!({"type":"string","maxLength":201,"description":"OWNER/NAME on GitHub, e.g. acme/notes-app."});
    let number = json!({"type":"integer","minimum":1,"description":"The pull request's number on GitHub."});
    vec![
        tool("post_pr", "Post a pull request for the human to merge",
            "When enabled, card-writer rewords your facts before the owner sees the card. Put a pull request you want merged in the human's Needs you rail, as a card: what changes, before and after pictures, the tests you ran, how to undo it and what comes after. The human merges it there with one click, and Muster's own code merges it (never a model): it reads the pull request from GitHub again and merges only if it is open and not a draft, its newest commit is head_sha, it fits onto its base without conflicts and no GitHub check failed or is still running; then a merge commit (never squash), the branch kept. Returns at once, without calling GitHub. You get a message starting \"Merge result for <repo> #<n>\" (merged as commit X, or not and why) or \"Changes asked on\" with the human's words, by name if you are a named agent (also after a restart or fresh start), else to this session or the one that started it. Push first: if GitHub's newest commit isn't head_sha, the card goes stale, Merge is off and you are told to post it again. Posting the same repo and number again replaces your card (new commit, new pictures). Write for someone who knows the product but not the code: no file names or internal labels in summary or who_notices (put them in details). Pictures: screenshots of what changes, before and after, posted in pairs in order (first before with first after); a new page has an after alone. A picture more than 3 times as tall as it is wide (a full-page phone screenshot, 390 x 8000) is too tall to read and is left out of the card, its place kept: the result lists it under left_out; post one screen (a phone: about 390 x 844), or a few such crops, instead. Muster keeps its own copy of each picture when you post. Refused, with every problem listed, without summary, who_notices, tests, undo or after_merge, or with a bad repo, number, commit id or picture. At most 20 open cards per poster. Optional changes show a before/after table with a number on both sides of row 1. Send changes with costs or worked_example because they appear only in the before/after table. You can also add a subject, picture focus and folded technical notes.",
            json!({"type":"object","properties":{
                "repo":repo,
                "number":number,
                "title":{"type":"string","minLength":1,"maxLength":160,"description":"The card's headline, one line of plain English: what changes for the people who notice it. Without it the card shows the pull request's title from GitHub; with it, that title is in the details."},
                "changes":comparison_rows(false), "subject":card_text(40), "worked_example":worked_example(false),
                "costs":card_costs(), "technical":card_text(1600),
                "head_sha":{"type":"string","minLength":40,"maxLength":40,"description":"The full 40-character id of the commit you want merged, as pushed (git rev-parse HEAD). Merge merges only this commit."},
                "summary":line(600, "One to three plain sentences: what changes, and why it matters."),
                "who_notices":line(300, "Who notices it, and where (\"anyone who opens Settings\")."),
                "pictures":{"type":"array","maxItems":6,"items":{"type":"object","properties":{"path":{"type":"string","description":"Absolute path of a png, jpg, gif, webp or svg (8 MiB at most; 24 MiB for all the pictures kept). At most 3 times as tall as wide: a taller one is left out."},"caption":line(200, "What it shows."),"focus":picture_focus(),"side":{"type":"string","enum":["before","after"]}},"required":["path","caption","side"],"additionalProperties":false},"description":"Before and after pictures, in pairs in this order."},
                "tests":line(1000, "The tests you ran and their result, in your own words (the card labels it as yours)."),
                "undo":line(500, "How to undo it if it goes wrong."),
                "after_merge":line(500, "What has to happen after the merge and who does it, or \"nothing\"; it comes back to you with the result."),
                "details":line(2000, "File names, the plan, review notes: shown only when the human opens the details.")
            },"required":["repo","number","head_sha","summary","who_notices","tests","undo","after_merge"],"additionalProperties":false}), false),
        tool("merge_pr", "Merge a plumbing pull request on GitHub",
            "Only a Lead agent with the separate owner grant Merge plumbing PRs on an active human-origin turn. Merges directly without a human click. Active PR cards block it. Muster checks the exact head, base, checks and queue live. Only status merged confirms success. For unknown, check GitHub before taking further action. Every attempt is logged.",
            json!({"type":"object","properties":{
                "repo":repo, "number":{"type":"integer","minimum":1,"maximum":9007199254740992u64},
                "head_sha":{"type":"string","pattern":"^[0-9a-f]{40}$"},
                "base":{"type":"string","minLength":1,"maxLength":255,"description":"Exact target branch on GitHub."},
                "reason":line(240, "Why this plumbing change can merge, in plain English.")
            },"required":["repo","number","head_sha","base","reason"],"additionalProperties":false}), false),
        tool("withdraw_pr", "Withdraw a pull request card",
            "Take back the card you posted for a pull request (it is no longer meant for merging, or you will post it again later). Only its poster can, and not while the human is merging it.",
            json!({"type":"object","properties":{"repo":repo,"number":number,"reason":line(500, "Why, in a few words.")},"required":["repo","number","reason"],"additionalProperties":false}), false),
    ]
}

/// The question tools (src/questions.rs, docs/MCP.md "Questions for the human").
fn question_definitions() -> Vec<Value> {
    let number = json!({"type":"integer","minimum":1,"description":"The question's number: 3 for Q3."});
    let line = |max: u32, d: &str| json!({"type":"string","maxLength":max,"description":d});
    let picture = json!({"type":"object","properties":{"path":{"type":"string","description":"Absolute path of a png, jpg, gif, webp or svg."},"caption":line(200, "What it shows."),"focus":picture_focus(),"side":{"type":"string","enum":["before","after"]}},"required":["path","caption"],"additionalProperties":false});
    let video = video_schema(128);
    let letters = json!({"description":"A letter (\"a\") or, for pick_several, a list of letters.","anyOf":[{"type":"string"},{"type":"array","items":{"type":"string"},"maxItems":6}]});
    vec![
        tool("post_question", "Post a question for the human",
            "When enabled, card-writer rewords your facts before the owner sees the question. Ask the human something without waiting: Muster stores the question and this call returns at once, so your turn goes on and messages to you keep arriving. Use it instead of an interview box or a form. When the human answers, Muster sends you a message starting \"Answer to your question Q<n>\" that repeats the whole question and your note_to_self, addressed to you by name if you are a named agent (it reaches you after a restart or fresh start too), else to this session or, if it has ended, to the session that started it. Usually a lead passes questions on: if a lead started you or you work for one, ask the lead (request_session, ask_agent) unless the human has been talking to you directly. Write for someone who knows the product but not the code: no file names, PR numbers or internal labels in question, context, example or options (put them in details). To point at something, write [label](url) in context, example or an option, with an http(s) address or a Muster link (muster://panel/<id>, the `mention` tools return): the card shows it as a link; or add it to links. Refused, with every problem listed, without: context, a concrete example of what changes, 2-6 options with your pick and its why (a single pick goes first, as a; kind own_words takes no options), if_no_answer, note_to_self. Lettered a-f in the order given. Never ask for a password, key or token: leads and other agents read questions and answers. At most 20 open per asker; the same open question is refused with its number. Optional changes compare today (a number in row 1) with each option by letter, or after for own_words. Send changes with worked_example, option costs (all four on every option) or needs_you because they appear only in the before/after table. You can also add a subject, picture side/focus and folded background or technical notes. If an option leaves the human something to do, such as adding a DNS record, put it in that option's action_steps: when they pick it, Muster opens the action card for you, and the answer names it. Don't post that card yourself.",
            json!({"type":"object","properties":{
                "changes":comparison_rows(true), "subject":card_text(40), "worked_example":worked_example(true),
                "background":card_text(1200), "technical":card_text(1600),
                "track_follow_through":{"type":"boolean","default":true,"description":"Set to false when you only need information."},
                "question":line(300, "The question, one sentence on one line."),
                "context":line(1000, "One or two sentences in plain words: what this is about."),
                "example":line(800, "A concrete example of what changes for a customer or for the human with each answer."),
                "kind":{"type":"string","enum":["pick_one","yes_no","pick_several","own_words"],"default":"pick_one","description":"pick_one (default); yes_no (exactly two options); pick_several (any number, pick lists those you recommend); own_words (a paste or a value: no options, no pick)."},
                "options":{"type":"array","maxItems":6,"items":{"type":"object","properties":{"text":line(200, "The option, one line."),"why":line(300, "One line of why; required for your pick."),"pictures":{"type":"array","maxItems":8,"items":picture},"video":video,"costs":card_costs(),"needs_you":card_text(160),
                    "action_steps":{"type":"array","maxItems":100,"items":step_schema(),"description":"What the human has to do if they pick this option, as post_card's steps. Their answer opens an action card with these steps at once and marks the question blocked by it. Works without changes. With pick_several, at most 100 across the options."},
                    "action_blocking_prod":{"type":"boolean","default":false,"description":"Only with action_steps: that card has blocking_prod, because something can't reach production until the human finishes it."}
                },"required":["text"],"additionalProperties":false},"description":"Lettered a, b, c... in this order; your pick first."},
                "pick":letters,
                "if_no_answer":line(500, "What you do if the human never answers, and when."),
                "note_to_self":line(4000, "For you, sent back with the answer: what you will do with each answer and which files to reopen, so you can act on it after a restart."),
                "holding_up":line(300, "What waits on this answer, if anything."),
                "product":line(60, "The product or project it is about."),
                "area":{"type":"string","enum":["merge","money","public","customer_dns","other"],"default":"other","description":"merge, money, public (anything published) or customer_dns questions never take a default answer."},
                "details":line(2000, "File names, job and PR numbers: shown only when the human opens the details."),
                "pictures":{"type":"array","maxItems":24,"items":picture,"description":"Up to 24 pictures and 48 MiB across the question and its options."},
                "videos":{"type":"array","maxItems":8,"items":video,"description":"Up to 8 clips and 128 MiB across the question and its options."},
                "links":links_schema(4, "Pages about the question.")
            },"required":["question","context","example","if_no_answer","note_to_self"],"additionalProperties":false}), false),
        tool("list_questions", "List questions for the human",
            "List the questions agents posted for the human: number (Q<n>), asker, product, question, options with the asker's pick, what it holds up, and for open ones the asker's state now (running, asleep, cold: whether its next message re-reads its whole conversation). Answered ones carry the answer, who recorded it, how it was delivered and any follow_through updates (a blocker you may not read is left out). Oldest first, the newest limit; shown are those you may read: your own, those of sessions you started, those asked in your workspace or one whose output a sharing rule lets you read (named agents read all). With number: that question in full, including note_to_self and each attachment's original path and stored_path for its reviewed copy. With mine=true: only yours (as a named agent, also those you asked before a restart), e.g. to check an answer before asking again.",
            json!({"type":"object","properties":{
                "number":number,
                "status":{"type":"string","enum":["open","writing","answered","withdrawn","rejected","all"],"default":"open"},
                "mine":{"type":"boolean","default":false},
                "limit":{"type":"integer","minimum":1,"maximum":200,"default":200,"description":"At most this many (the newest)."}
            },"additionalProperties":false}), true),
        tool("withdraw_question", "Withdraw a question",
            "Take back a question you posted that is still open (it no longer matters, or you found the answer). Only the asker can.",
            json!({"type":"object","properties":{"number":number,"reason":line(500, "Why, in a few words.")},"required":["number","reason"],"additionalProperties":false}), false),
        tool("record_answer", "Record the human's answer",
            "Record the answer the human gave you in chat to an open question (\"Q3 a\"), for a lead relaying it. Only the human's own words, never your opinion: provide at least one of words (verbatim), pick (chosen letters), or option_notes (their comments on any option, even unpicked). Muster stores it, then delivers it to the asker as a message from you (your envelope, origin and hop, the same guards and caps as ask_agent), repeating the whole question and the asker's note to itself; it never arrives as the human's own input. Allowed for the asker itself (then nothing is sent), any named agent, or the session that started the asker, and only while you handle what the human typed to you (not another agent's message or scheduled work, unless you started the asker). Refused, with nothing stored, when the answer couldn't reach the asker under the rules your own messages follow: a shell, another workspace without a sharing rule, a tab with wider permissions than your channel, the asker's origin rule, hop limit or daily cap. Once answered or withdrawn it is refused; if its delivery failed, the one who recorded it sends it again by recording the same words, pick and option_notes. The result says how it was delivered.",
            json!({"type":"object","properties":{
                "number":number,
                "words":line(4000, "What the human typed, verbatim, e.g. \"Q3 a, but ask the lead first\"."),
                "pick":letters,
                "option_notes":{"type":"object","propertyNames":{"pattern":"^[a-f]$"},"additionalProperties":{"type":"string","maxLength":500}}
            },"required":["number"],"additionalProperties":false}), false),
        tool("update_question_follow_through", "Report progress after an answer",
            "Report what happened after the human answered a question. Each report replaces the previous update and clears any stalled reminder. Use blocked only while the human still has something to do or decide: first post an Action Card (post_card) or a Question (post_question) with what you need, then pass its number in blocked_by_card or blocked_by. Muster refuses blocked without an open one. When the last one closes, the question is pending again and waits for your next report. Use not_applicable when the answer is for information only. The asker, a named agent or the session that started the asker can report progress.",
            json!({"type":"object","properties":{
                "number":number,
                "stage":{"type":"string","enum":["merged","staging_verified","done","blocked","not_applicable"]},
                "note":{"type":"string","minLength":1,"maxLength":500},
                "url":line(2000,"Web address or Muster link to the work."),
                "blocked_by":{"type":"integer","minimum":1,"description":"With stage blocked: the number of another question, still open, that holds up this work."},
                "blocked_by_card":{"type":"integer","minimum":1,"description":"With stage blocked: the id of an action card, still open, that holds up this work."}
            },"required":["number","stage"],"additionalProperties":false}), false),
    ]
}

// ----- argument helpers -----

type TResult = Result<String, String>;

/// What a tool finds out about a call that its result, plain text, doesn't say. The ledger of blocked
/// work goes by this, never by the arguments or an error's words: a call can carry two receivers, and
/// an error can quote anything the caller sent.
#[derive(Default)]
pub(super) struct Found {
    to: OnceLock<Receiver>,
    limit: OnceLock<Limit>,
}

impl Found {
    /// Who the call is for, once it may reach them.
    pub(super) fn receiver(&self, to: Receiver) {
        let _ = self.to.set(to);
    }
    /// `no` ends the call. Returns what the caller is told.
    pub(super) fn refused(&self, no: impl Into<Refused>) -> String {
        let Refused(why, limit) = no.into();
        if let Some(limit) = limit { let _ = self.limit.set(limit); }
        why
    }
    /// The same for an error that can be a refusal.
    fn error(&self, e: &anyhow::Error) -> String {
        if let Some(limit) = crate::agents::limit_of(e) { let _ = self.limit.set(limit); }
        format!("{e:#}")
    }
}

struct Args<'a> {
    map: &'a Map<String, Value>,
    found: &'a Found,
}

impl Args<'_> {
    fn get(&self, k: &str) -> Option<&Value> {
        self.map.get(k).filter(|v| !v.is_null())
    }
    /// Integer; tolerates numeric strings ("3") since some models send those.
    fn int(&self, k: &str) -> Result<Option<i64>, String> {
        match self.get(k) {
            None => Ok(None),
            Some(Value::Number(n)) => n
                .as_i64()
                .or_else(|| n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64))
                .map(Some)
                .ok_or_else(|| format!("`{k}` must be an integer")),
            Some(Value::String(s)) => s
                .trim()
                .parse::<i64>()
                .map(Some)
                .map_err(|_| format!("`{k}` must be an integer")),
            Some(_) => Err(format!("`{k}` must be an integer")),
        }
    }
    fn req_int(&self, k: &str) -> Result<i64, String> {
        self.int(k)?
            .ok_or_else(|| format!("missing required argument `{k}`"))
    }
    fn session_id(&self, k: &str) -> Result<SessionId, String> {
        let v = self.req_int(k)?;
        SessionId::try_from(v).map_err(|_| format!("`{k}` out of range"))
    }
    fn str(&self, k: &str) -> Result<Option<&str>, String> {
        match self.get(k) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(_) => Err(format!("`{k}` must be a string")),
        }
    }
    fn req_str(&self, k: &str) -> Result<&str, String> {
        self.str(k)?
            .ok_or_else(|| format!("missing required argument `{k}`"))
    }
    fn bool(&self, k: &str) -> Result<Option<bool>, String> {
        match self.get(k) {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(Value::String(s)) if s == "true" || s == "false" => Ok(Some(s == "true")),
            Some(_) => Err(format!("`{k}` must be a boolean")),
        }
    }
}

fn parse_state(s: &str) -> Option<AgentState> {
    if s == "done" {
        return Some(AgentState::Idle);
    }
    serde_json::from_value(Value::String(s.to_string())).ok()
}

pub(super) fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
}

/// A session as the tools describe it, with its tab's `link` and `mention` (src/links.rs).
fn session_json(s: &SessionInfo, caller: SessionId) -> Value {
    let mut v = json!({
        "id": s.id,
        "channel_id": s.channel_id,
        "kind": s.kind,
        "account_profile_id": s.account_profile_id,
        "name": s.name,
        "cwd": s.cwd,
        "state": s.state,
        "detail": s.state_detail,
        "state_since_ms": s.state_since,
        "queued": s.queued,
        "quiet_waiting": s.quiet_waiting,
        "parent_id": s.parent_id,
        "title": s.title,
        "exit_code": s.exit_code,
        "is_me": s.id == caller,
    });
    crate::links::add(&mut v, crate::links::tab(s.id), &crate::links::tab_title(&s.name, s.kind.as_str()));
    v
}

fn channel_json(c: &Channel, ws: Option<&Workspace>) -> Value {
    json!({
        "id": c.id,
        "name": c.name,
        "workspace_id": c.workspace_id,
        "workspace": ws.map(|w| w.name.clone()),
        "cwd": c.cwd,
        "branch": c.branch,
        "base_branch": c.base_branch,
        "permissions": permissions_json(&c.permissions),
    })
}

/// The channel's agent permission profile, with the CLI flags it maps to, so agents know what
/// they and their children may do. Only the human can change it.
fn permissions_json(p: &Permissions) -> Value {
    let codex = crate::adapters::codex::sandbox_args(p.codex_sandbox);
    json!({
        "codex_sandbox": p.codex_sandbox,
        "claude_mode": p.claude_mode,
        "antigravity_mode": p.antigravity_mode,
        "antigravity_flags": crate::adapters::antigravity::mode_args(p.antigravity_mode).join(" "),
        "codex_flags": codex.join(" "),
        "claude_permission_mode": crate::adapters::claude::permission_mode(p.claude_mode).unwrap_or("user default"),
        "set_by": "human (muster UI); agents can't change it",
    })
}

/// Truncate to at most `max` bytes on a char boundary.
pub fn truncate_str(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Shorten long strings inside tool args before they go into the event log.
pub fn truncate_args(v: &Value) -> Value {
    const MAX_STR: usize = 500;
    const MAX_TOTAL: usize = 4000;
    fn walk(v: &Value) -> Value {
        match v {
            Value::String(s) if s.len() > MAX_STR => {
                Value::String(format!("{}… [{} bytes]", truncate_str(s, MAX_STR), s.len()))
            }
            Value::Array(a) => Value::Array(a.iter().map(walk).collect()),
            Value::Object(o) => {
                Value::Object(o.iter().map(|(k, v)| (k.clone(), walk(v))).collect())
            }
            other => other.clone(),
        }
    }
    let out = walk(v);
    let s = out.to_string();
    if s.len() > MAX_TOTAL {
        json!({"_truncated": format!("{}…", truncate_str(&s, MAX_TOTAL))})
    } else {
        out
    }
}

// ----- dispatch -----

pub(crate) fn card_write(name: &str) -> bool {
    matches!(name, "post_question" | "post_pr" | "post_card" | "update_card")
}

pub(crate) fn clean_card_input(value: &mut Value) {
    match value {
        Value::String(s) => *s = clean_text(s),
        Value::Array(items) => items.iter_mut().for_each(clean_card_input),
        Value::Object(fields) => fields.values_mut().for_each(clean_card_input),
        _ => {}
    }
}

/// Only guard decisions may suppress the audit. Setup errors leave a redacted event.
async fn guard_card<B: Backend>(
    st: &McpState<B>, caller: SessionId, name: &str, map: &Map<String, Value>,
) -> Result<Option<AuditMode>, String> {
    let me = caller_session(st, caller)?;
    if me.kind == SessionKind::Shell {
        return Err("only agent sessions post cards".into());
    }
    let cwd = st.backend.channel(me.channel_id).ok_or("calling channel no longer exists")?.cwd;
    let permit = st.card_guard_slots.clone().try_acquire_owned()
        .map_err(|_| "card guards are busy, try again shortly")?;
    st.card_guard_attempts.lock().check_and_record(
        caller, now_ms(), st.limits.post_per_window, st.limits.send_window_ms,
    ).map_err(|wait| format!("card guard rate limit reached, try again in {wait}s"))?;
    let name = name.to_owned();
    let mut args = Value::Object(map.clone());
    tokio::task::spawn_blocking(move || {
        // Disconnecting the client must not release the slot while the guards still run.
        let _permit = permit;
        clean_card_input(&mut args);
        let said = crate::guards::mcp_card_problems(me.kind, std::path::Path::new(&cwd), &name, &args);
        (!said.is_empty()).then_some(AuditMode::GuardRefused { cwd, said })
    }).await.map_err(|error| {
        tracing::warn!(caller, %error, "MCP card guard task failed");
        "could not check card guards".to_string()
    })
}

/// Err(()) = unknown tool (a protocol error per spec).
pub async fn call_tool<B: Backend>(
    st: &McpState<B>,
    caller: SessionId,
    name: &str,
    args: &Value,
) -> Result<ToolOutput, ()> {
    use crate::blocked::End;
    let found = Found::default();
    let out = run_tool(st, caller, name, args, &found).await?;
    let limit = found.limit.get().copied().filter(|l| *l != Limit::Waiting);
    let end = match &out.audit {
        AuditMode::GuardRefused { cwd, said } => Some(End::Guarded { cwd: cwd.clone(), said: said.clone() }),
        // Its delivery can end after this call, or without it: src/agent_reply.rs keeps how.
        _ if name == "reply" => None,
        _ if out.is_error => (name == "update_question_follow_through" || limit.is_some())
            .then(|| End::Refused { why: out.text.clone(), limit }),
        _ => Some(End::Done),
    };
    if let Some(end) = end {
        st.backend.called(caller, name, args, found.to.into_inner(), end).await;
    }
    Ok(out)
}

async fn run_tool<B: Backend>(
    st: &McpState<B>,
    caller: SessionId,
    name: &str,
    args: &Value,
    found: &Found,
) -> Result<ToolOutput, ()> {
    // Even malformed attempts go through the durable audit and its per-session rate limit.
    if name == "merge_pr" {
        return Ok(match st.backend.merge_pr(caller, args.clone()).await {
            Ok(v) => ToolOutput::new(pretty(&v), v["status"] != "merged"),
            Err(e) => ToolOutput::new(format!("{e:#}"), true),
        });
    }
    let empty = Map::new();
    let map = match args {
        Value::Object(m) => m,
        Value::Null => &empty,
        _ => return Ok(ToolOutput::new("arguments must be an object".into(), true)),
    };
    if card_write(name) {
        match guard_card(st, caller, name, map).await {
            Ok(Some(AuditMode::GuardRefused { cwd, said })) => {
                tracing::info!(caller, tool = name, "card guard refused MCP call");
                let text = format!("Card refused by owner guards:\n- {}", said.join("\n- "));
                return Ok(ToolOutput { text, is_error: true, audit: AuditMode::GuardRefused { cwd, said } });
            }
            Ok(_) => {}
            Err(text) => return Ok(ToolOutput { text, is_error: true, audit: AuditMode::RedactArgs }),
        }
    }
    let a = Args { map, found };
    let res = match name {
        "request_session" | "reply_session" | "session_messages" | "subscribe_channel" | "channel_updates" => super::communication::call(st, caller, name, args, found).await,
        "whoami" => whoami(st, caller),
        "list_channels" => list_channels(st, caller),
        "list_sessions" => list_sessions(st, caller, &a),
        // `spawn_agent`: the tool's name before named agents existed; still accepted, not listed.
        "spawn_session" | "spawn_agent" => spawn_session(st, caller, &a).await,
        "close_session" => close_session(st, caller, &a),
        "send_message" => send_message(st, caller, &a).await,
        "read_screen" => read_screen(st, caller, &a),
        "get_recent_output" => get_recent_output(st, caller, &a),
        "wait_for_state" => wait_for_state(st, caller, &a).await,
        "post_to_channel" => post_to_channel(st, caller, &a),
        "get_diff" => get_diff(st, caller, &a).await,
        // `list_bots` / `ask_bot`: the first pass's names, which older persona files still use;
        // accepted (same guards), not listed.
        "list_agents" | "list_bots" => list_agents(st, caller),
        "ask_agent" | "ask_bot" => ask_agent(st, caller, &a).await,
        "tell_agent" => tell_agent(st, caller, &a).await,
        "reply" => reply(st, caller, &a).await,
        "start_fresh" => start_fresh(st, caller, &a),
        "panel_open" | "panel_update" | "panel_close" | "list_panels" | "wait_for_panel_event" | "panel_event" => panel_tool(st, caller, name, map).await,
        "note_list" | "note_read" | "note_write" | "note_append" | "note_open" => note_tool(st, caller, name, map),
        "list_schedules" | "propose_schedule" | "set_reminder" | "pause_schedule" | "delete_schedule" => schedule_tool(st, caller, name, map),
        "post_question" | "list_questions" | "withdraw_question" | "record_answer" | "update_question_follow_through" => question_tool(st, caller, name, &a).await,
        "post_card" | "list_cards" | "update_card" | "withdraw_card" | "post_pr" | "withdraw_pr" => pr_tool(st, caller, name, map),
        _ => return Err(()),
    };
    Ok(match res {
        Ok(text) => ToolOutput::new(text, false),
        Err(text) => ToolOutput::new(text, true),
    })
}

/// `antigravity-messaging` (src/agy_switch.rs): an automated message may go to a session of `kind`.
pub(super) fn check_antigravity<B: Backend>(st: &McpState<B>, kind: SessionKind) -> Result<(), Refusal> {
    if crate::agy_switch::blocks(st.backend.antigravity_messaging(), kind) { Err(crate::agy_switch::refusal()) } else { Ok(()) }
}

pub(super) fn caller_session<B: Backend>(st: &McpState<B>, caller: SessionId) -> Result<SessionInfo, String> {
    st.backend
        .session(caller)
        .ok_or_else(|| "calling session no longer exists".to_string())
}

async fn panel_tool<B: Backend>(st: &McpState<B>, caller: SessionId, name: &str, args: &Map<String, Value>) -> TResult {
    let me = caller_session(st, caller)?;
    open_channel(st, me.channel_id)?;
    if matches!(name, "panel_open" | "panel_update") {
        if let Err(wait_s) = st.edit_guard(|g| g.posts.check_and_record(
            caller, now_ms(), st.limits.post_per_window, st.limits.send_window_ms,
        ))? {
            return Err(format!("rate limit: at most {} panel opens/updates or posts per minute; try again in {wait_s}s", st.limits.post_per_window));
        }
    }
    if name == "wait_for_panel_event" {
        super::report_progress(|| "Waiting for a panel event".into());
    }
    st.backend.panel_tool(caller, name, Value::Object(args.clone())).await
        .map(|v| pretty(&v)).map_err(|e| format!("{e:#}"))
}

/// Notes are shared by every session (not task-scoped). Writes and appends share the post rate
/// limit, so a runaway loop can't flood the human's notes.
fn note_tool<B: Backend>(st: &McpState<B>, caller: SessionId, name: &str, args: &Map<String, Value>) -> TResult {
    caller_session(st, caller)?;
    if matches!(name, "note_write" | "note_append") {
        if let Err(wait_s) = st.edit_guard(|g| g.posts.check_and_record(
            caller, now_ms(), st.limits.post_per_window, st.limits.send_window_ms,
        ))? {
            return Err(format!("rate limit: at most {} note writes, panel updates or posts per minute; try again in {wait_s}s", st.limits.post_per_window));
        }
    }
    st.backend.note_tool(caller, name, Value::Object(args.clone()))
        .map(|v| pretty(&v)).map_err(|e| format!("{e:#}"))
}

/// Schedules for the calling agent (src/schedules/agent.rs has the rules). Proposals and
/// reminders share the post rate limit, so a loop can't flood the human with proposals.
fn schedule_tool<B: Backend>(st: &McpState<B>, caller: SessionId, name: &str, args: &Map<String, Value>) -> TResult {
    caller_session(st, caller)?;
    if matches!(name, "propose_schedule" | "set_reminder") {
        if let Err(wait_s) = st.edit_guard(|g| g.posts.check_and_record(
            caller, now_ms(), st.limits.post_per_window, st.limits.send_window_ms,
        ))? {
            return Err(format!("rate limit: at most {} proposals, reminders, note writes or posts per minute; try again in {wait_s}s", st.limits.post_per_window));
        }
    }
    st.backend.schedule_tool(caller, name, Value::Object(args.clone()))
        .map(|v| pretty(&v)).map_err(|e| format!("{e:#}"))
}

/// Questions for the human (src/questions.rs). All writes, including progress reports, share the post
/// rate limit, so a loop can't flood the human with questions.
async fn question_tool<B: Backend>(st: &McpState<B>, caller: SessionId, name: &str, a: &Args<'_>) -> TResult {
    caller_session(st, caller)?;
    if name != "list_questions" {
        if let Err(wait_s) = st.edit_guard(|g| g.posts.check_and_record(
            caller, now_ms(), st.limits.post_per_window, st.limits.send_window_ms,
        ))? {
            return Err(format!("rate limit: at most {} questions, answers, note writes or posts per minute; try again in {wait_s}s", st.limits.post_per_window));
        }
    }
    st.backend.question_tool(caller, name, Value::Object(a.map.clone())).await
        .map(|v| pretty(&v)).map_err(|e| a.found.error(&e))
}

/// Pull requests for the human to merge (src/prs.rs). Posting and withdrawing share the post
/// rate limit, so a loop can't flood the human's tab.
fn pr_tool<B: Backend>(st: &McpState<B>, caller: SessionId, name: &str, args: &Map<String, Value>) -> TResult {
    caller_session(st, caller)?;
    if name != "list_cards" && let Err(wait_s) = st.edit_guard(|g| g.posts.check_and_record(
        caller, now_ms(), st.limits.post_per_window, st.limits.send_window_ms,
    ))? {
        return Err(format!("rate limit: at most {} cards, questions, note writes or posts per minute; try again in {wait_s}s", st.limits.post_per_window));
    }
    if name.ends_with("_card") || name == "list_cards" {
        return st.backend.card_tool(caller, name, Value::Object(args.clone()))
            .map(|v| pretty(&v)).map_err(|e| format!("{e:#}"));
    }
    st.backend.pr_tool(caller, name, Value::Object(args.clone()))
        .map(|v| pretty(&v)).map_err(|e| format!("{e:#}"))
}

fn target_session<B: Backend>(st: &McpState<B>, id: SessionId) -> Result<SessionInfo, String> {
    st.backend
        .session(id)
        .ok_or_else(|| format!("no session with id {id} (see list_sessions)"))
}

fn open_channel<B: Backend>(st: &McpState<B>, id: ChannelId) -> Result<Channel, String> {
    match st.backend.channel(id) {
        Some(c) if !c.archived => Ok(c),
        Some(_) => Err(format!("channel {id} is archived")),
        None => Err(format!("no channel with id {id} (see list_channels)")),
    }
}

// ----- reach policy -----

const HOW_SHELL: &str =
    "The human can allow it by starting the muster daemon with MUSTER_MCP_ALLOW_SHELL=1.";
const HOW_CROSS: &str =
    "The human can add a sharing rule in Muster's sidebar: Channels ⋯ → Session communication.";

/// Text an agent sends to another session is typed into its terminal, so it must stay text:
/// escape sequences could end the bracketed paste (`ESC [ 201 ~`) and turn the rest into raw
/// keystrokes (answering a permission dialog, switching modes). Drops ESC and every other C0/C1
/// control except newline and tab; CR and CRLF become newline.
pub fn clean_text(s: &str) -> String {
    s.replace("\r\n", "\n")
        .chars()
        .map(|c| if c == '\r' { '\n' } else { c })
        .filter(|&c| c == '\n' || c == '\t' || !(c.is_control()))
        .collect()
}

/// Claude Code and Codex run a message that starts with `!` as a shell command.
fn check_no_shell_escape<B: Backend>(
    st: &McpState<B>,
    kind: SessionKind,
    text: &str,
) -> Result<(), String> {
    if kind != SessionKind::Shell && !st.limits.allow_shell && text.trim_start().starts_with('!') {
        return Err(format!(
            "a message starting with `!` runs as a shell command in {}, which agents may not do. Rephrase it. {HOW_SHELL}",
            kind.as_str()
        ));
    }
    Ok(())
}

const HOW_PERMS: &str = "Only the human can grant that: ask them to change your channel's permissions, or to run it themselves.";

/// Agents can't reach an agent of `kind` that runs with more than they have: spawning into, or
/// messaging a session in, a channel whose profile is more permissive (for that kind of agent)
/// than the caller's channel is refused.
pub(super) fn check_not_more_permissive<B: Backend>(
    st: &McpState<B>,
    me: &SessionInfo,
    target: &Channel,
    kind: SessionKind,
) -> Result<(), String> {
    check_perms_not_wider(st, me, &target.permissions, kind, &format!("channel {}", target.id))
}

/// `check_not_more_permissive` for a profile that may not have a channel yet (an agent that
/// isn't running: its tab will get the agent's profile).
fn check_perms_not_wider<B: Backend>(
    st: &McpState<B>,
    me: &SessionInfo,
    target: &Permissions,
    kind: SessionKind,
    what: &str,
) -> Result<(), String> {
    let mine = st
        .backend
        .channel(me.channel_id)
        .map(|c| c.permissions)
        .ok_or("your channel no longer exists")?;
    // A sender of another kind is compared by its own mode too (`Permissions::exceeds_from`).
    if target.exceeds_from(&mine, kind, me.kind) {
        let mode = |p: &Permissions, k: SessionKind| match k {
            SessionKind::Antigravity => format!("{:?}", p.antigravity_mode),
            SessionKind::Codex => format!("{:?}", p.codex_sandbox),
            _ => format!("{:?}", p.claude_mode),
        };
        let own = if me.kind != kind && me.kind != SessionKind::Shell {
            format!(", and your own {} mode {} is narrower", me.kind.as_str(), mode(&mine, me.kind))
        } else {
            String::new()
        };
        return Err(format!(
            "{what} lets {} do more than your channel does ({} {} vs {}{own}); agents can't use another channel's permissions. {HOW_PERMS}",
            kind.as_str(),
            if kind == SessionKind::Codex { "sandbox" } else { "mode" },
            mode(target, kind),
            mode(&mine, kind),
        ));
    }
    Ok(())
}

/// Origin and hop of a message the caller sends now (None inbound: human-rooted, hop 0).
pub(super) fn caller_origin<B: Backend>(st: &McpState<B>, caller: SessionId) -> (crate::agents::Origin, u32) {
    let r = caller_route(st, caller);
    (r.origin, r.hop)
}

/// The route of anything the caller sends or spawns now: its provenance, one hop on (a lead
/// agent's as the human's, `agents::sending_prov`).
pub(super) fn caller_route<B: Backend>(st: &McpState<B>, caller: SessionId) -> crate::agents::Route {
    crate::agents::outgoing(caller_prov(st, caller))
}

/// The provenance what the caller sends or spawns starts from: its own, or the human's when it is
/// a lead agent's session (`agents::sending_prov`).
pub(super) fn caller_prov<B: Backend>(st: &McpState<B>, caller: SessionId) -> Option<crate::agents::Prov> {
    st.backend.send_prov(caller)
}

/// The caller's workspace for reach (None if its channel is gone): its channel's. A session
/// started under a named agent's "May start sessions in" grant (`SessionInfo::delegated_by`) counts
/// as one of that agent's workspace instead, wherever it runs, so it reaches what the agent's own
/// children reach and never the other sessions of the workspace it was started in.
pub(super) fn caller_workspace<B: Backend>(st: &McpState<B>, caller: SessionId) -> Option<WorkspaceId> {
    let me = st.backend.session(caller)?;
    let channel = me.reach_channel(|id| st.backend.agents().into_iter().find(|a| a.id == id)?.channel_id)?;
    st.backend.channel(channel).map(|c| c.workspace_id)
}

/// Is channel `ch` reachable for `caller`? Also a channel that holds a session its agent started
/// in a workspace the human lets it start sessions in (`started_there`).
fn in_reach<B: Backend>(st: &McpState<B>, caller: SessionId, ch: &Channel) -> bool {
    super::communication::allowed(st, caller, ch, false)
        || super::communication::allowed(st, caller, ch, true)
        || channel_started_there(st, caller, ch)
}

/// The named agent whose current session `caller` is.
pub(super) fn caller_agent<B: Backend>(st: &McpState<B>, caller: SessionId) -> Option<crate::agents::Agent> {
    st.backend.agents().into_iter().find(|a| a.session_id == Some(caller))
}

/// The named agent `caller` acts for: its own session's, or the one whose grant started it
/// (`SessionInfo::delegated_by`, also for that session's own children).
fn acting_agent<B: Backend>(st: &McpState<B>, caller: SessionId) -> Option<crate::agents::Agent> {
    let agents = st.backend.agents();
    if let Some(a) = agents.iter().find(|a| a.session_id == Some(caller)) {
        return Some(a.clone());
    }
    let id = st.backend.session(caller)?.delegated_by?;
    agents.into_iter().find(|a| a.id == id)
}

/// May `caller` start sessions in workspace `ws`? In its own workspace (`caller_workspace`),
/// always (the other spawn rules apply); in another, only for a named agent the human let start
/// sessions there (`Agent::spawn_workspaces`, set only in Muster's window): its own session, or
/// one started under that grant while the grant holds. A sharing rule is not enough: it lets
/// sessions message or read each other, not start new agents.
pub(super) fn check_start_in<B: Backend>(st: &McpState<B>, caller: SessionId, ws: WorkspaceId) -> Result<(), String> {
    if caller_workspace(st, caller) == Some(ws) {
        return Ok(());
    }
    let name = st.backend.workspace(ws).map_or_else(|| format!("{ws}"), |w| w.name);
    match acting_agent(st, caller) {
        Some(a) if a.spawn_workspaces.contains(&ws) => Ok(()),
        Some(a) => Err(format!(
            "{} may not start sessions in the workspace \"{name}\": agents start sessions in their own workspace. The human \
             can allow it for this agent and workspace in {}",
            a.name,
            crate::agents::SPAWN_WORKSPACES_SETTING
        )),
        None => Err(format!(
            "this session may not start sessions in the workspace \"{name}\": only a named agent can be allowed to start \
             sessions outside its own workspace (by the human, in {}). Start it in your own workspace, or ask the agent that \
             started you",
            crate::agents::SPAWN_WORKSPACES_SETTING
        )),
    }
}

/// Was `s` started under the grant of the agent `caller` acts for (`SessionInfo::delegated_by`),
/// in a workspace the human still lets that agent start sessions in? Then `caller` may reach `s`
/// as if `s` were in its own workspace: wait for it, read its output, message it, look at its
/// diff. Recorded on `s` at its start, so the agent's later sessions keep it. Taking the
/// workspace off the agent's list ends that reach, not `s`.
pub(super) fn started_there<B: Backend>(st: &McpState<B>, caller: SessionId, s: &SessionInfo) -> bool {
    let Some(by) = s.delegated_by else { return false };
    let Some(a) = acting_agent(st, caller) else { return false };
    a.id == by && st.backend.channel(s.channel_id).is_some_and(|ch| a.spawn_workspaces.contains(&ch.workspace_id))
}

/// Does channel `ch` hold a session `started_there` for `caller`?
pub(super) fn channel_started_there<B: Backend>(st: &McpState<B>, caller: SessionId, ch: &Channel) -> bool {
    acting_agent(st, caller).is_some_and(|a| a.spawn_workspaces.contains(&ch.workspace_id))
        && st.backend.sessions().iter().any(|s| s.channel_id == ch.id && started_there(st, caller, s))
}

/// The workspace `new_channel.workspace` names (exact name). Unknown: refused, naming the
/// workspaces this caller may start sessions in. Several with that name: the one of them this
/// caller may start sessions in, if only one.
fn workspace_named<B: Backend>(st: &McpState<B>, caller: SessionId, name: &str) -> Result<WorkspaceId, String> {
    let all = st.backend.workspaces();
    let own = caller_workspace(st, caller);
    let granted = acting_agent(st, caller).map(|a| a.spawn_workspaces).unwrap_or_default();
    let mine = |w: &Workspace| Some(w.id) == own || granted.contains(&w.id);
    let found: Vec<&Workspace> = all.iter().filter(|w| w.name == name).collect();
    let usable: Vec<&Workspace> = found.iter().copied().filter(|w| mine(w)).collect();
    match (found.as_slice(), usable.as_slice()) {
        ([w], _) | (_, [w]) => Ok(w.id),
        ([], _) => {
            let mut names: Vec<String> = all.iter().filter(|w| mine(w)).map(|w| format!("\"{}\"", w.name)).collect();
            names.sort();
            Err(format!("no workspace named \"{name}\". You may start sessions in: {}", names.join(", ")))
        }
        _ => Err(format!(
            "{} workspaces are named \"{name}\", so the name doesn't say which one; ask the human (they can remove one \
             and add it again under another name)",
            found.len()
        )),
    }
}

fn check_channel_reach<B: Backend>(
    st: &McpState<B>,
    caller: SessionId,
    ch: &Channel,
) -> Result<(), String> {
    if super::communication::allowed(st, caller, ch, false) {
        return Ok(());
    }
    Err(format!(
        "channel {} is in another workspace; agents can only reach their own workspace. {HOW_CROSS}",
        ch.id
    ))
}

fn check_session_reach<B: Backend>(
    st: &McpState<B>,
    caller: SessionId,
    s: &SessionInfo,
) -> Result<(), String> {
    match st.backend.channel(s.channel_id) {
        Some(ch) if super::communication::allowed(st, caller, &ch, false)
            || super::communication::allowed(st, caller, &ch, true)
            || started_there(st, caller, s) => Ok(()),
        _ => Err(format!(
            "session {} is in another workspace; agents can only reach their own workspace. {HOW_CROSS}",
            s.id
        )),
    }
}

/// A session the caller may look at or message.
fn reachable_session<B: Backend>(
    st: &McpState<B>,
    caller: SessionId,
    id: SessionId,
) -> Result<SessionInfo, String> {
    let s = target_session(st, id)?;
    check_session_reach(st, caller, &s)?;
    Ok(s)
}

fn budget<B: Backend>(st: &McpState<B>, caller: SessionId) -> guard::SpawnBudget {
    let sessions = st.backend.sessions();
    let live: HashSet<SessionId> = st.backend.live_session_ids().into_iter().collect();
    let recorded = st.guard.lock().spawned_depth.clone();
    spawn_budget(&sessions, &live, &recorded, caller, &st.limits)
}

fn whoami<B: Backend>(st: &McpState<B>, caller: SessionId) -> TResult {
    let me = caller_session(st, caller)?;
    let (origin, hop) = caller_origin(st, caller);
    let origin_json = json!({"origin": origin, "hop": hop});
    let ch = st.backend.channel(me.channel_id);
    let ws = ch
        .as_ref()
        .and_then(|c| st.backend.workspace(c.workspace_id));
    Ok(pretty(&json!({
        "session": session_json(&me, caller),
        "cwd": me.cwd,
        "channel": ch.as_ref().map(|c| channel_json(c, ws.as_ref())),
        "workspace": ws.as_ref().map(|w| json!({"id": w.id, "name": w.name, "path": w.path, "is_git": w.is_git})),
        "spawn_budget": budget(st, caller),
        "agents_may_approve_prompts": guard::AGENTS_MAY_APPROVE,
        "agent": st.backend.agents().into_iter().find(|b| b.session_id == Some(caller)).map(|b| b.name),
        "origin": origin_json,
        "policy": {
            "shell_commands": st.limits.allow_shell,
            "sharing_rules": st.communication.lock().grants.iter().filter(|g| Some(g.from_workspace) == caller_workspace(st, caller) && g.from_session.is_none_or(|s| s == caller)).collect::<Vec<_>>(),
            // Workspaces besides its own this agent may start sessions in (`new_channel.workspace`).
            "may_start_sessions_in": caller_agent(st, caller).map(|a| a.spawn_workspaces).unwrap_or_default().into_iter()
                .filter_map(|w| st.backend.workspace(w).map(|w| w.name)).collect::<Vec<_>>(),
        },
    })))
}

fn list_channels<B: Backend>(st: &McpState<B>, caller: SessionId) -> TResult {
    let sessions = st.backend.sessions();
    let live: HashSet<SessionId> = st.backend.live_session_ids().into_iter().collect();
    let out: Vec<Value> = st
        .backend
        .channels()
        .into_iter()
        .filter(|c| !c.archived && in_reach(st, caller, c))
        .map(|c| {
            let ws = st.backend.workspace(c.workspace_id);
            let mine: Vec<&SessionInfo> =
                sessions.iter().filter(|s| s.channel_id == c.id).collect();
            let mut v = channel_json(&c, ws.as_ref());
            v["state"] = json!(aggregate_state(mine.iter().map(|s| s.state)));
            v["sessions"] = json!(mine.len());
            v["live_sessions"] = json!(mine.iter().filter(|s| live.contains(&s.id)).count());
            v
        })
        .collect();
    Ok(pretty(&Value::Array(out)))
}

fn list_sessions<B: Backend>(st: &McpState<B>, caller: SessionId, a: &Args<'_>) -> TResult {
    let filter = a.int("channel_id")?;
    let out: Vec<Value> = st
        .backend
        .sessions()
        .iter()
        .filter(|s| filter.is_none_or(|c| s.channel_id == c))
        .filter(|s| check_session_reach(st, caller, s).is_ok())
        .map(|s| {
            let mut v = session_json(s, caller);
            v["reachability"] = super::communication::reachability(st, caller, s);
            // Prompts that wait: why, in plain words (a draft in the input box, a delivery to review).
            if s.queued > 0 { v["queue_waits"] = json!(st.backend.queue_waits(s.id)); }
            v
        })
        .collect();
    Ok(pretty(&Value::Array(out)))
}

/// `spawn_session`'s `model`, `effort` and `args` as CLI arguments, checked against the agent
/// argument allowlist (so they can't widen the channel's permission profile).
fn agent_args(kind: SessionKind, a: &Args<'_>) -> Result<Vec<String>, String> {
    let model = a.str("model")?.map(str::trim).filter(|m| !m.is_empty());
    let effort = a.str("effort")?.map(str::trim).filter(|e| !e.is_empty());
    let mut out = Vec::new();
    match (kind, model, effort) {
        (SessionKind::Shell, None, None) => {}
        (SessionKind::Shell, _, _) => return Err("model and effort are for claude, codex and antigravity agents".into()),
        (SessionKind::Claude | SessionKind::Antigravity, m, e) => {
            if let Some(m) = m {
                out.extend(["--model".to_string(), m.to_string()]);
            }
            if let Some(e) = e {
                out.extend(["--effort".to_string(), e.to_string()]);
            }
        }
        (SessionKind::Codex, m, e) => {
            if let Some(m) = m {
                out.extend(["-m".to_string(), m.to_string()]);
            }
            if let Some(e) = e {
                out.extend(["-c".to_string(), format!("model_reasoning_effort={e}")]);
            }
        }
    }
    match a.get("args") {
        None | Some(Value::Null) => {}
        Some(Value::Array(v)) => {
            for x in v {
                out.push(x.as_str().ok_or("`args` must be an array of strings")?.to_string());
            }
        }
        Some(_) => return Err("`args` must be an array of strings".into()),
    }
    crate::adapters::check_extra_args(kind, &out).map_err(|e| format!("{e:#}"))?;
    Ok(out)
}

/// `out`, with a `warning` if the message went on the last hop, so the caller doesn't wait for one
/// back (`guard::dead_end_warning`).
fn with_dead_end(mut out: Value, who: &str, session: Option<SessionId>, route: crate::agents::Route, lead: bool) -> Value {
    if let Some(warning) = guard::dead_end_warning(who, session, route, lead) {
        out["warning"] = json!(warning);
    }
    out
}

async fn spawn_session<B: Backend>(st: &McpState<B>, caller: SessionId, a: &Args<'_>) -> TResult {
    let kind_s = a.req_str("kind")?;
    let kind = SessionKind::parse(kind_s)
        .ok_or_else(|| format!("unknown kind `{kind_s}` (expected claude, codex, antigravity or shell)"))?;
    a.found.receiver(Receiver::Start(kind));
    let prompt = a
        .str("prompt")?
        .map(clean_text)
        .filter(|p| !p.trim().is_empty());
    // An agent starts no Antigravity session while `antigravity-messaging` is off, prompt or not.
    check_antigravity(st, kind).map_err(|no| a.found.refused(no))?;
    let name = a
        .str("name")?
        .filter(|n| !n.trim().is_empty())
        .map(str::to_string);
    let extra_args = agent_args(kind, a)?;
    let channel_id = a.int("channel_id")?;
    let new_channel = match a.get("new_channel") {
        None => None,
        Some(Value::Object(m)) => Some(m),
        Some(_) => return Err("`new_channel` must be an object".into()),
    };
    if channel_id.is_some() && new_channel.is_some() {
        return Err("pass either channel_id or new_channel, not both".into());
    }
    let cwd = a.str("cwd")?;
    if cwd.is_some() && new_channel.is_some() {
        return Err("pass either cwd or new_channel, not both: a new channel comes with its own folder".into());
    }
    // Arguments to a shell are a command too (`-c ...`, a script path): the same rule.
    if kind == SessionKind::Shell && !extra_args.is_empty() && !st.limits.allow_shell {
        return Err(format!(
            "agents can't pass arguments to a shell (they would run a command); spawn it without args for the human to use, or spawn an agent instead. {HOW_SHELL}"
        ));
    }
    if kind == SessionKind::Shell && prompt.is_some() && !st.limits.allow_shell {
        return Err(format!(
            "agents can't start a shell with a command (prompt); spawn it without a prompt for the human to use, or spawn an agent instead. {HOW_SHELL}"
        ));
    }
    if let Some(p) = &prompt {
        check_no_shell_escape(st, kind, p)?;
    }
    // One route for the check and the child's provenance: a lead flag changed meanwhile can't
    // start a child the check didn't pass. The child starts at that hop: no deeper than a message.
    let route = caller_route(st, caller);
    guard::check_session_route(kind, route.origin, route.hop, st.backend.hop_sender(route).as_deref()).map_err(|no| a.found.refused(no))?;
    let me = caller_session(st, caller)?;
    let target_channel = match new_channel {
        Some(_) => None,
        None => Some(open_channel(st, channel_id.unwrap_or(me.channel_id))?),
    };
    // Another workspace takes the human's leave for this agent (`check_start_in`), for an
    // existing channel there as for a new one; a sharing rule alone is not enough. A new
    // channel without a `workspace` goes in the caller's channel's workspace.
    let new_ws = match new_channel {
        Some(m) => match (Args { map: m, found: a.found }).str("workspace")? {
            Some(name) if name.trim().is_empty() => {
                return Err("new_channel.workspace is blank: name a workspace, or leave it out for your own".into());
            }
            Some(name) => Some(workspace_named(st, caller, name.trim())?),
            None => Some(open_channel(st, me.channel_id)?.workspace_id),
        },
        None => None,
    };
    if let Some(ws) = new_ws {
        check_start_in(st, caller, ws)?;
    }
    if let Some(ch) = &target_channel {
        check_start_in(st, caller, ch.workspace_id)?;
        // In another workspace, only a channel this agent's grant started sessions in: the
        // human's own channels there (their checkout, their sessions) stay theirs.
        if caller_workspace(st, caller) != Some(ch.workspace_id) && !channel_started_there(st, caller, ch) {
            return Err(format!(
                "channel {} is in another workspace and holds no session you started there; start one with \
                 new_channel.workspace instead (its own worktree)",
                ch.id
            ));
        }
        check_not_more_permissive(st, &me, ch, kind)?;
    }

    // Serialize spawns so concurrent calls can't overshoot the limits.
    let _lock = st.spawn_lock.lock().await;
    // Under the lock, so a spawn that waited for it is judged by what holds now.
    let checked_cwd = match (cwd, &target_channel) {
        (Some(raw), Some(ch)) => super::spawn_cwd::check(st, caller, &me, ch, raw).await?,
        _ => None,
    };
    let b = budget(st, caller);
    check_spawn(&b)?;
    let open_mcp_channels = {
        let ids: Vec<ChannelId> = st.guard.lock().mcp_channels.iter().copied().collect();
        ids.into_iter()
            .filter(|id| st.backend.channel(*id).is_some_and(|c| !c.archived))
            .count()
    };
    if new_channel.is_some() && open_mcp_channels >= st.limits.max_mcp_channels {
        return Err(format!(
            "{open_mcp_channels} agent-created channels are open (max {}). Reuse one with channel_id, or ask the human to archive some.",
            st.limits.max_mcp_channels
        ));
    }
    if let Err(wait_s) = st.edit_guard(|g| {
        let allowed = g.spawns.check_and_record(caller, now_ms(), st.limits.spawn_per_window, st.limits.spawn_window_ms);
        if allowed.is_ok() { g.spawned_depth.insert(caller, b.caller_depth); }
        allowed
    })? {
        return Err(format!(
            "rate limit: at most {} spawns per {} minutes. Try again in {wait_s}s.",
            st.limits.spawn_per_window,
            st.limits.spawn_window_ms / 60_000
        ));
    }
    let refund = || {
        if let Err(error) = st.edit_guard(|g| g.spawns.refund(caller)) { tracing::warn!("{error}"); }
    };

    let (channel, created) = if let Some(nc) = new_channel {
        let nc = Args { map: nc, found: a.found };
        let parsed = (|| -> Result<CreateChannel, String> {
            // Blank or missing: auto-named from the agent's title / prompt.
            let ch_name = nc
                .str("name")?
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_string);
            let my_ch = st
                .backend
                .channel(me.channel_id)
                .ok_or("your channel no longer exists")?;
            // Checked above (`check_start_in`) and again here, in case the human took the
            // workspace off this agent's list meanwhile.
            let workspace_id = new_ws.unwrap_or(my_ch.workspace_id);
            check_start_in(st, caller, workspace_id)?;
            Ok(CreateChannel {
                account_profile: None,
                workspace_id,
                name: ch_name,
                worktree: nc.bool("worktree")?.unwrap_or(true),
                base: nc.str("base")?.map(str::to_string),
                agent: None,
                prompt: None,
                extra_args: Vec::new(),
                // Never more than the caller has: the new channel gets the caller's profile.
                permissions: Some(my_ch.permissions),
                window_id: None,
                // The caller's window (its task's, if the caller has none).
                prefer_window: me.window_id.or(my_ch.window_id),
                cols: crate::hub::default_cols(),
                rows: crate::hub::default_rows(),
                from_session: None,
                prov: None,
            })
        })();
        let req = parsed.inspect_err(|_| refund())?;
        let ch = st.backend.create_channel(req).await.map_err(|e| {
            refund();
            format!("could not create channel: {e:#}")
        })?;
        st.edit_guard(|g| g.mcp_channels.insert(ch.id))?;
        (ch, true)
    } else {
        (
            target_channel.expect("set when new_channel is absent"),
            false,
        )
    };

    // Started under an agent's grant: outside the caller's workspace, or by a session that was
    // itself (`SessionInfo::delegated_by`); its reach is then that agent's (`caller_workspace`).
    let delegated_by = match me.delegated_by {
        Some(id) => Some(id),
        None if caller_workspace(st, caller) != Some(channel.workspace_id) => acting_agent(st, caller).map(|a| a.id),
        None => None,
    };
    let req = SpawnSession {
        account_profile: None,
        channel_id: channel.id,
        kind,
        name,
        cwd: None,
        prompt,
        extra_args,
        cols: 120,
        rows: 32,
        parent_id: Some(caller),
        // The caller's window (as the parent): a new tab next to the caller's.
        window_id: None,
        from_session: None,
        // The child starts with the caller's provenance and keeps it (agents.rs).
        prov: Some(route.prov(None)),
        agent_id: None,
        delegated_by,
        checked_cwd,
    };
    let info = match st.backend.spawn_session(req).await {
        Ok(info) => info,
        Err(ref e) if let Some(&crate::hub::SpawnRetained(id)) = e.downcast_ref::<crate::hub::SpawnRetained>() => {
            // The agent may be running its task already. Keep the reservation, the channel
            // and its worktree; cleaning up could kill it and delete its work.
            if let Err(error) = st.edit_guard(|g| g.spawned_depth.insert(id, b.caller_depth + 1)) {
                tracing::warn!(session = id, "unconfirmed spawn; guard snapshot pending: {error}");
            }
            return Err(format!(
                "spawn outcome unconfirmed: session {id} in channel {} was kept and is being confirmed. Do not spawn again; use wait_for_state(session_id={id}).",
                channel.id
            ));
        }
        Err(e) => {
            refund();
            // Don't leave an empty channel/worktree behind for a failed spawn.
            let mut msg = format!("spawn failed: {}", a.found.error(&e));
            if created {
                if let Err(e2) = st.backend.archive_channel(channel.id, true).await {
                    msg.push_str(&format!(
                        " (the new channel {} could not be cleaned up: {e2:#}; pass channel_id={} to retry in it)",
                        channel.id, channel.id
                    ));
                } else {
                    msg.push_str(" (the new channel was removed again)");
                }
            }
            return Err(msg);
        }
    };
    if let Err(error) = st.edit_guard(|g| g.spawned_depth.insert(info.id, b.caller_depth + 1)) {
        // Parent depth was persisted before spawning; reconstruction also finds this child.
        tracing::warn!(session = info.id, "spawn completed; guard snapshot pending: {error}");
    }
    // The spawn's prompt may have named an auto-named channel: report it as it is now.
    let channel = st.backend.channel(channel.id).unwrap_or(channel);
    let ws = st.backend.workspace(channel.workspace_id);
    let out = json!({
        "session": session_json(&info, caller),
        "channel": channel_json(&channel, ws.as_ref()),
        "channel_created": created,
        "next": format!("Use wait_for_state(session_id={}) to wait until it finishes or needs help.", info.id),
    });
    // A shell sends nothing by itself.
    if kind == SessionKind::Shell {
        return Ok(pretty(&out));
    }
    Ok(pretty(&with_dead_end(out, &format!("session {}", info.id), Some(info.id), route, false)))
}

async fn send_message<B: Backend>(st: &McpState<B>, caller: SessionId, a: &Args<'_>) -> TResult {
    let target = a.session_id("session_id")?;
    let text = a.req_str("text")?;
    let interrupt = a.bool("interrupt")?.unwrap_or(false);
    let wake = a.bool("wake")?.unwrap_or(true);
    if !wake && interrupt {
        return Err("interrupt and wake=false can't be used together: a message kept for a later turn can't interrupt. Use wake=true with interrupt=true.".into());
    }
    if target == caller {
        return Err("you cannot send a message to yourself".into());
    }
    if text.trim().is_empty() {
        return Err("text must not be empty".into());
    }
    if text.chars().count() > st.limits.max_message_chars {
        return Err(format!(
            "text too long (max {} characters)",
            st.limits.max_message_chars
        ));
    }
    let info = reachable_session(st, caller, target)?;
    a.found.receiver(Receiver::Session(target));
    check_antigravity(st, info.kind).map_err(|no| a.found.refused(no))?;
    // The run these checks are about: a message kept for a later turn is for this run only.
    let run = st.backend.session_run(target);
    super::communication::check(st, caller, &info, false)?;
    // An agent only takes messages through ask_agent or tell_agent, which apply its origin rules.
    if let Some(b) = st.backend.agents().into_iter().find(|b| b.session_id == Some(target)) {
        return Err(format!(
            "session {target} is the agent {}: use ask_agent(agent=\"{}\") so its origin rules apply and you get its reply, \
             or tell_agent(agent=\"{}\") for a note that doesn't need an answer",
            b.name, b.name, b.name
        ));
    }
    // One route for the checks and the message (quiet or typed in).
    let route = caller_route(st, caller);
    guard::check_session_route(info.kind, route.origin, route.hop, st.backend.hop_sender(route).as_deref()).map_err(|no| a.found.refused(no))?;
    let mut width = None;
    if let (Some(me), Some(ch)) = (
        st.backend.session(caller),
        st.backend.channel(info.channel_id),
    ) {
        check_not_more_permissive(st, &me, &ch, info.kind)?;
        width = Some(crate::quiet::width(ch.permissions.claude_mode));
    }
    if info.kind == SessionKind::Shell && !st.limits.allow_shell {
        return Err(format!(
            "session {target} is a shell: a message would run as a shell command, which agents may not do. {HOW_SHELL}"
        ));
    }
    let text = clean_text(text);
    if text.trim().is_empty() {
        return Err("text must not be empty".into());
    }
    check_no_shell_escape(st, info.kind, &text)?;
    if info.state == AgentState::Exited {
        return Err(format!("session {target} has exited"));
    }
    if !wake {
        crate::quiet::check_receiver(info.kind, &format!("session {target}")).map_err(|no| a.found.refused(no))?;
        crate::quiet::check_text(&text)?;
        crate::quiet::check_quiet_origin(route.origin).map_err(|no| a.found.refused(no))?;
        if let Err(wait_s) = st.edit_guard(|g| g.sends.check_and_record(
            caller, now_ms(), st.limits.send_per_window, st.limits.send_window_ms,
        ))? {
            return Err(format!(
                "rate limit: at most {} messages per minute. Try again in {wait_s}s.",
                st.limits.send_per_window
            ));
        }
        let from = crate::agents::sender_label(st.backend.agents().iter().find(|b| b.session_id == Some(caller)), caller);
        let bind = run.zip(width).map(|(run, width)| crate::quiet::Bind { run, width });
        return match st.backend.session_quiet(&info, from, Some(caller), route, text, bind) {
            Ok(v) => Ok(pretty(&with_dead_end(v, &format!("session {target}"), Some(target), route, false))),
            Err(e) => {
                if let Err(error) = st.edit_guard(|g| g.sends.refund(caller)) { tracing::warn!("{error}"); }
                Err(a.found.error(&e))
            }
        };
    }
    if interrupt && info.state == AgentState::NeedsApproval {
        return Err(format!(
            "session {target} is waiting on a permission prompt; only the human can answer it. \
             Send without interrupt to queue the message, or post_to_channel to ask the human."
        ));
    }
    let now = now_ms();
    let prev_send = st.edit_guard(|g| {
        if let Err(wait_s) = g.sends.check_and_record(
            caller,
            now,
            st.limits.send_per_window,
            st.limits.send_window_ms,
        ) {
            return Err(format!(
                "rate limit: at most {} messages per minute. Try again in {wait_s}s.",
                st.limits.send_per_window
            ));
        }
        Ok(g.last_send.insert(target, now))
    })??;
    let mode = if interrupt {
        SendMode::Interrupt
    } else {
        SendMode::Queue
    };
    let out = match st
        .backend
        .send(
            target,
            text,
            mode,
            format!("session:{caller}"),
            crate::agents::Source::Chain(route.prov(None)),
        )
        .await
    {
        Ok(out) => out,
        Err(e) => {
            // Only a refusal before durable queue acceptance can be refunded. A
            // partially submitted or retained prompt still counts as agent work.
            if e.downcast_ref::<crate::inject::DeliveryPending>().is_none() {
                if let Err(error) = st.edit_guard(|g| {
                    g.sends.refund(caller);
                    match prev_send {
                        Some(t) => g.last_send.insert(target, t),
                        None => g.last_send.remove(&target),
                    };
                }) { tracing::warn!("{error}"); }
            }
            return Err(format!("send failed: {}", a.found.error(&e)));
        }
    };
    if !out.delivered {
        if let Err(error) = st.edit_guard(|g| g.note_queued(target, out.queued)) { tracing::warn!("{error}"); }
    }
    let sent = json!({
        "session_id": target,
        "delivered": out.delivered,
        "queued": out.queued,
        "sent_at_ms": now,
    });
    if info.kind == SessionKind::Shell {
        return Ok(pretty(&sent));
    }
    Ok(pretty(&with_dead_end(sent, &format!("session {target}"), Some(target), route, false)))
}

fn read_screen<B: Backend>(st: &McpState<B>, caller: SessionId, a: &Args<'_>) -> TResult {
    let id = a.session_id("session_id")?;
    let info = reachable_session(st, caller, id)?;
    super::communication::check(st, caller, &info, true)?;
    let text = st
        .backend
        .screen_text(id)
        .ok_or_else(|| format!("no screen available for session {id}"))?;
    Ok(format!(
        "[session {id} ({}) state={}]\n{}",
        info.kind.as_str(),
        info.state.as_str(),
        text.trim_end()
    ))
}

fn get_recent_output<B: Backend>(st: &McpState<B>, caller: SessionId, a: &Args<'_>) -> TResult {
    let id = a.session_id("session_id")?;
    let info = reachable_session(st, caller, id)?;
    super::communication::check(st, caller, &info, true)?;
    let lines = a
        .int("lines")?
        .unwrap_or(st.limits.recent_default_lines as i64)
        .clamp(1, st.limits.recent_max_lines as i64) as usize;
    st.backend
        .recent_output(id, lines)
        .ok_or_else(|| format!("no output available for session {id}"))
}

async fn wait_for_state<B: Backend>(st: &McpState<B>, caller: SessionId, a: &Args<'_>) -> TResult {
    let id = a.session_id("session_id")?;
    let states: Vec<AgentState> = match a.get("states") {
        None => wait::DEFAULT_STATES.to_vec(),
        Some(Value::Array(items)) if !items.is_empty() => {
            let mut v = Vec::new();
            for it in items {
                let s = it.as_str().ok_or("`states` must be an array of strings")?;
                v.push(parse_state(s).ok_or_else(|| {
                    format!(
                        "unknown state `{s}` (expected one of {})",
                        STATE_NAMES.join(", ")
                    )
                })?);
            }
            v
        }
        Some(Value::String(s)) => {
            vec![parse_state(s).ok_or_else(|| format!("unknown state `{s}`"))?]
        }
        Some(_) => return Err("`states` must be a non-empty array of strings".into()),
    };
    let timeout_s = a
        .int("timeout_seconds")?
        .unwrap_or(st.limits.wait_default_s as i64)
        .clamp(0, st.limits.wait_max_s as i64) as u64;
    let after_ms = a.int("after_ms")?;
    reachable_session(st, caller, id)?;
    let (info, verdict, waited_ms) = wait_loop(st, caller, id, &states, timeout_s, after_ms).await?;
    let mut out = json!({
        "session_id": id,
        "state": info.state,
        "detail": info.state_detail,
        "state_since_ms": info.state_since,
        "queued": info.queued,
        "reached": verdict == Verdict::Reached,
        "timed_out": verdict == Verdict::Wait,
        "ended": (verdict == Verdict::Ended).then_some("exited"),
        "waited_ms": waited_ms,
    });
    crate::links::add(&mut out, crate::links::tab(id), &crate::links::tab_title(&info.name, info.kind.as_str()));
    Ok(pretty(&out))
}

/// The wait_for_state loop: until `id` is in one of `states` (staleness rules in mcp::wait),
/// exits, or `timeout_s` passes. Returns the last info, the verdict (`Wait` = timed out) and
/// the time waited.
async fn wait_loop<B: Backend>(
    st: &McpState<B>,
    caller: SessionId,
    id: SessionId,
    states: &[AgentState],
    timeout_s: u64,
    after_ms: Option<i64>,
) -> Result<(SessionInfo, Verdict, u64), String> {
    let started = Instant::now();
    let deadline = started + Duration::from_secs(timeout_s);
    let mut rx = st.backend.subscribe();
    loop {
        let info = st
            .backend
            .session(id)
            .ok_or_else(|| format!("session {id} was removed while waiting"))?;
        let now_unix = now_ms();
        let (last_send_ms, last_delivery_ms) = st.edit_guard(|g| {
            // Also observe here: the tracker task may not have seen this update yet.
            g.observe_session(&info, now_unix);
            (
                g.last_send.get(&id).copied(),
                g.last_delivery.get(&id).copied(),
            )
        })?;
        let ctx = WaitCtx {
            after_ms,
            last_send_ms,
            last_delivery_ms,
            settle_grace_ms: st.limits.settle_grace_ms,
            now_ms: now_unix,
        };
        let verdict = wait::evaluate(&info, states, &ctx);
        // Reach can change while waiting. Check it before exposing this state in either output.
        check_session_reach(st, caller, &info)?;
        let now = Instant::now();
        if verdict != Verdict::Wait || now >= deadline {
            return Ok((info, verdict, started.elapsed().as_millis() as u64));
        }
        super::report_progress(|| format!("Waiting for session {id}: {}", info.state.as_str()));
        // Re-check at least every second (grace expiry, missed events).
        let tick = (deadline - now).min(Duration::from_secs(1));
        wait::next_change(&mut rx, id, tick).await;
    }
}

fn list_agents<B: Backend>(st: &McpState<B>, caller: SessionId) -> TResult {
    let agents: Vec<Value> = st
        .backend
        .agents()
        .iter()
        .map(|b| {
            let s = b.session_id.and_then(|s| st.backend.session(s));
            let mut v = crate::agents::agent_json(b, s.as_ref());
            v["is_me"] = json!(b.session_id == Some(caller));
            crate::links::add(&mut v, crate::links::agent(&b.name), &b.name);
            v
        })
        .collect();
    let (origin, hop) = caller_origin(st, caller);
    Ok(pretty(&json!({
        "agents": agents,
        "your_origin": {"origin": origin, "hop": hop},
    })))
}

/// Agents are a shared service: any session may ask one, whatever its workspace (asking runs no
/// command anywhere, and the origin rule, hop limit, daily cap and permission check apply).
/// Driving an agent's terminal with the other tools stays under the workspace rule.
/// An agent message that passed every check `ask_agent` and `tell_agent` share (the rate
/// limit's slot is taken: refund it if nothing is stored).
struct AgentSend {
    agent: crate::agents::Agent,
    out: crate::agents::Outgoing,
    /// The receiver's Claude permission mode the permission check ran against (`quiet::width`):
    /// a quiet message keeps it, so a wider run never takes it.
    width: i64,
}

/// The checks before any message to a named agent: the name, size and text rules, the
/// permission width over the agent's tabs, the origin rule, hop limit and daily cap, then the
/// rate limit. Policy refusals are kept for the sidebar's message log.
fn agent_send<B: Backend>(st: &McpState<B>, caller: SessionId, name: &str, text: &str, wake: bool, found: &Found) -> Result<AgentSend, String> {
    let agent = st
        .backend
        .agents()
        .into_iter()
        .find(|b| b.name.eq_ignore_ascii_case(name.trim()))
        .ok_or_else(|| {
            let names: Vec<String> = st.backend.agents().into_iter().map(|b| b.name).collect();
            format!(
                "no agent named {name} ({})",
                if names.is_empty() { "there are none; the human creates them with `muster agent new`".to_string() } else { format!("agents: {}", names.join(", ")) }
            )
        })?;
    found.receiver(Receiver::agent(&agent));
    if agent.session_id == Some(caller) {
        return Err("you cannot ask yourself".into());
    }
    if text.trim().is_empty() {
        return Err("text must not be empty".into());
    }
    if text.chars().count() > st.limits.max_message_chars {
        return Err(format!("text too long (max {} characters)", st.limits.max_message_chars));
    }
    let text = clean_text(text);
    if text.trim().is_empty() {
        return Err("text must not be empty".into());
    }
    check_no_shell_escape(st, agent.kind, &text)?;
    let me = caller_session(st, caller)?;
    let from = crate::agents::sender_label(st.backend.agents().iter().find(|b| b.session_id == Some(caller)), caller);
    let prov = caller_prov(st, caller);
    // Policy refusals (permissions, origin, hops, cap) are kept for the sidebar's message log.
    let refused = |no: Refused| {
        let proposed = crate::agents::proposed_route(prov, None);
        st.backend
            .agent_refused(crate::agents::message_record(&agent, &from, Some(caller), proposed, &text), &no.0);
        found.refused(no)
    };
    // `antigravity-messaging`, for either kind it may reach (`agents::reach_kinds`).
    let session = agent.session_id.and_then(|s| st.backend.session(s));
    for kind in crate::agents::reach_kinds(&agent, session.as_ref()) {
        check_antigravity(st, kind).map_err(|no| refused(no.into()))?;
    }
    // The widest profile the message could reach: the agent session's current tab and the agent's
    // own tab (what its next restart gets), else the profile its tab will get.
    let session_ch = session.as_ref().filter(|s| s.state != AgentState::Exited).and_then(|s| st.backend.channel(s.channel_id));
    let own_ch = agent.channel_id.and_then(|c| st.backend.channel(c));
    let (_, perms) = crate::agents::reach_profile(&agent, session_ch.as_ref(), own_ch.as_ref(), |id| st.backend.workspace(id));
    // Checked for the kind it is saved as and, after a switch not yet applied, the kind its tab
    // still runs (`agents::reach_kinds`): the message may reach either.
    for kind in crate::agents::reach_kinds(&agent, session.as_ref()) {
        check_perms_not_wider(st, &me, &perms, kind, &format!("agent {}'s tab", agent.name)).map_err(|why| refused(why.into()))?;
    }
    let proposed = crate::agents::outgoing(prov);
    let recent = st
        .backend
        .daily_cap_usage_for(agent.id, now_ms() - guard::AGENT_CAP_WINDOW_MS, proposed.reply_to).map_err(|e| e.to_string())?;
    let route = crate::agents::route(&agent, prov, None, recent, st.backend.hop_sender(proposed).as_deref()).map_err(|no| refused(no.into()))?;
    if !wake {
        crate::quiet::check_quiet_origin(route.origin).map_err(|no| found.refused(no))?;
    }
    reserve_send(st, caller)?;
    let out = crate::agents::Outgoing {
        agent: agent.name.clone(),
        agent_id: Some(agent.id),
        text,
        from,
        from_session: Some(caller),
        route,
    };
    Ok(AgentSend { agent, out, width: crate::quiet::width(perms.claude_mode) })
}

async fn ask_agent<B: Backend>(st: &McpState<B>, caller: SessionId, a: &Args<'_>) -> TResult {
    // `bot`: the argument's name under the old `ask_bot`.
    let name = match a.req_str("agent") {
        Ok(n) => n,
        Err(e) => a.req_str("bot").map_err(|_| e)?,
    };
    let text = a.req_str("text")?;
    let timeout_s = a
        .int("timeout_seconds")?
        .unwrap_or(AGENT_ASK_DEFAULT_S)
        .clamp(1, st.limits.wait_max_s as i64) as u64;
    let AgentSend { agent, out, .. } = agent_send(st, caller, name, text, true, a.found)?;
    let route = out.route;
    // A reply that comes before this ask starts waiting below still goes to it.
    let asking = st.backend.agent_asking(agent.id, caller);
    let d = match st.backend.agent_deliver(out).await {
        Ok(d) => d,
        Err(e) => {
            if e.downcast_ref::<crate::inject::DeliveryPending>().is_none() {
                if let Err(error) = st.edit_guard(|g| g.sends.refund(caller)) { tracing::warn!("{error}"); }
            }
            return Err(format!("could not deliver to agent {}: {}", agent.name, a.found.error(&e)));
        }
    };
    if let Err(error) = st.edit_guard(|g| {
        g.last_send.insert(d.session_id, d.sent_at_ms);
        if !d.delivered { g.note_queued(d.session_id, d.queued); }
    }) { tracing::warn!("{error}"); }
    // Wait for this message's own turn (not whatever runs before it in the queue); the agent's
    // `reply` to it meanwhile ends the wait too.
    let mut rx = st.backend.subscribe();
    let _waiting = st.backend.agent_wait(d.msg_id);
    drop(asking);
    let (info, verdict, waited_ms) = crate::agents::wait_for_reply(
        &mut rx,
        d.session_id,
        Duration::from_secs(timeout_s),
        || st.backend.session(d.session_id).inspect(|info| {
            super::report_progress(|| format!("Waiting for {}: {}", agent.name, info.state.as_str()));
        }),
        || st.backend.agent_message_status(d.msg_id),
    )
    .await?;
    let tail = (verdict == crate::agents::AskVerdict::Unattributed)
        .then(|| st.backend.recent_output(d.session_id, AGENT_FALLBACK_LINES))
        .flatten();
    let out = crate::agents::ask_result(&agent.name, &d, route, &info, &verdict, waited_ms, tail);
    Ok(pretty(&with_dead_end(out, &agent.name, Some(d.session_id), route, crate::agents::is_lead(&agent))))
}

/// `tell_agent`: an agent message nobody waits for. wake=true delivers it as `ask_agent` does,
/// without waiting for the turn; wake=false keeps it for the agent's next turn that can take it (src/quiet.rs),
/// after the same checks.
async fn tell_agent<B: Backend>(st: &McpState<B>, caller: SessionId, a: &Args<'_>) -> TResult {
    let name = a.req_str("agent")?;
    let text = a.req_str("text")?;
    let wake = a.bool("wake")?.ok_or_else(|| {
        "wake is required: true delivers it now (starting or waking the agent), false keeps it for the agent's next turn that can take it".to_string()
    })?;
    if !wake {
        // Refused before the rate limit's slot is taken.
        if let Some(agent) = st.backend.agents().into_iter().find(|b| b.name.eq_ignore_ascii_case(name.trim())) {
            a.found.receiver(Receiver::agent(&agent));
            check_antigravity(st, agent.kind).map_err(|no| a.found.refused(no))?;
            crate::quiet::check_receiver(agent.kind, &agent.name).map_err(|no| a.found.refused(no))?;
        }
        crate::quiet::check_text(&clean_text(text))?;
    }
    let AgentSend { agent, out, width } = agent_send(st, caller, name, text, wake, a.found)?;
    let route = out.route;
    if !wake {
        return match st.backend.agent_quiet(out, width).await {
            Ok(q) => Ok(pretty(&with_dead_end(json!({
                "agent": agent.name,
                "msg_id": q.msg_id,
                "wake": false,
                "status": "waiting",
                "waiting": q.waiting,
                "origin": route.origin,
                "hop": route.hop,
                "sent_at_ms": q.sent_at_ms,
                "note": format!("{} sees this at the start of its next turn that can take it; it was not woken", agent.name),
            }), &agent.name, q.session_id, route, crate::agents::is_lead(&agent)))),
            Err(e) => {
                if let Err(error) = st.edit_guard(|g| g.sends.refund(caller)) { tracing::warn!("{error}"); }
                Err(format!("could not keep the message for agent {}: {}", agent.name, a.found.error(&e)))
            }
        };
    }
    let d = match st.backend.agent_deliver(out).await {
        Ok(d) => d,
        Err(e) => {
            if e.downcast_ref::<crate::inject::DeliveryPending>().is_none() {
                if let Err(error) = st.edit_guard(|g| g.sends.refund(caller)) { tracing::warn!("{error}"); }
            }
            return Err(format!("could not deliver to agent {}: {}", agent.name, a.found.error(&e)));
        }
    };
    if let Err(error) = st.edit_guard(|g| {
        g.last_send.insert(d.session_id, d.sent_at_ms);
        if !d.delivered { g.note_queued(d.session_id, d.queued); }
    }) { tracing::warn!("{error}"); }
    let note = match (d.woke, d.started, d.delivered) {
        (true, _, _) => format!("{} was asleep: it is waking, and the message is typed in once it is ready", agent.name),
        (_, true, _) => format!("{} wasn't running: it is starting, and the message is typed in once it is ready", agent.name),
        (_, _, true) => format!("typed into {}'s input", agent.name),
        _ => format!("queued for {}: typed in when its current turn ends", agent.name),
    };
    Ok(pretty(&with_dead_end(json!({
        "agent": agent.name,
        "msg_id": d.msg_id,
        "wake": true,
        "status": if d.delivered { "delivered" } else { "queued" },
        "session_id": d.session_id,
        "woke": d.woke,
        "started": d.started,
        "origin": route.origin,
        "hop": route.hop,
        "sent_at_ms": d.sent_at_ms,
        "note": note,
    }), &agent.name, Some(d.session_id), route, crate::agents::is_lead(&agent))))
}

/// The caller (a named agent) answers a message it received, after the turn that received it
/// (src/agent_reply.rs). Same size limit, text cleaning, `!` rule and rate limit as ask_agent.
async fn reply<B: Backend>(st: &McpState<B>, caller: SessionId, a: &Args<'_>) -> TResult {
    let msg_id = a.req_int("msg_id")?;
    let text = a.req_str("text")?;
    let wake = a.bool("wake")?.unwrap_or(true);
    caller_session(st, caller)?;
    if text.chars().count() > st.limits.max_message_chars {
        return Err(format!("text too long (max {} characters)", st.limits.max_message_chars));
    }
    let text = clean_text(text);
    if text.trim().is_empty() {
        return Err("text must not be empty".into());
    }
    // Where it is typed (an agent or session), a leading `!` would run as a shell command.
    if !st.limits.allow_shell && text.trim_start().starts_with('!') {
        return Err(format!(
            "a reply starting with `!` would run as a shell command where it is typed, which agents may not do. Rephrase it. {HOW_SHELL}"
        ));
    }
    // Refused before the rate limit's slot is taken.
    if !wake {
        crate::quiet::check_text(&text)?;
    }
    st.backend.agent_reply(caller, msg_id, text, wake).await.map(|v| pretty(&v)).map_err(|e| format!("{e:#}"))
}

pub(crate) fn reserve_send<B: Backend>(st: &McpState<B>, caller: SessionId) -> Result<(), String> {
    if let Err(wait_s) = st.edit_guard(|g| g.sends.check_and_record(
        caller, now_ms(), st.limits.send_per_window, st.limits.send_window_ms,
    ))? {
        return Err(rate_limited(st, wait_s));
    }
    Ok(())
}

fn rate_limited<B: Backend>(st: &McpState<B>, wait_s: u64) -> String {
    format!("rate limit: at most {} messages per minute. Try again in {wait_s}s.", st.limits.send_per_window)
}

/// Take one of `caller`'s send slots and run `act` under the rate limiter's lock, so no other
/// send takes or gives back a slot in between (`agent_reply::keep`). `act` runs only when a slot
/// is free and returns its result and whether the slot stays taken. Once `act` has run, its
/// result stands even if saving the limiter fails (logged; the slot then isn't charged).
pub(crate) fn with_send_slot<B: Backend, T>(
    st: &McpState<B>,
    caller: SessionId,
    act: impl FnOnce() -> (T, bool),
) -> Result<T, String> {
    let mut out = None;
    let saved = st.edit_guard(|g| {
        g.sends.check_and_record(caller, now_ms(), st.limits.send_per_window, st.limits.send_window_ms)?;
        let (t, charged) = act();
        if !charged {
            g.sends.refund(caller);
        }
        out = Some(t);
        Ok(())
    });
    match (out, saved) {
        (Some(t), saved) => {
            if let Err(e) = saved {
                tracing::warn!("{e}");
            }
            Ok(t)
        }
        (None, Ok(Err(wait_s))) => Err(rate_limited(st, wait_s)),
        (None, Err(e)) => Err(e),
        (None, Ok(Ok(()))) => unreachable!("act runs whenever a slot is free"),
    }
}

/// `start_fresh`: a promoted named agent asks for its own fresh start (src/self_handoff.rs). Only
/// ever for the caller itself: the tool takes no target.
fn start_fresh<B: Backend>(st: &McpState<B>, caller: SessionId, a: &Args<'_>) -> TResult {
    let file = a.req_str("file")?;
    caller_session(st, caller)?;
    if file.len() > 4096 {
        return Err("file: a path of at most 4096 bytes".into());
    }
    if let Err(wait_s) = st.edit_guard(|g| g.posts.check_and_record(
        caller, now_ms(), st.limits.post_per_window, st.limits.send_window_ms,
    ))? {
        return Err(format!("rate limit: too many calls this minute; try again in {wait_s}s"));
    }
    st.backend.agent_start_fresh(caller, file).map(|v| pretty(&v)).map_err(|e| format!("{e:#}"))
}

/// `close_session`: the caller closes the tab of a session it started, directly or through
/// sessions it started (`guard::started_by`), filing it under Archived sessions
/// (`Hub::remove_session`). Never the caller itself or a named agent's session.
fn close_session<B: Backend>(st: &McpState<B>, caller: SessionId, a: &Args<'_>) -> TResult {
    let id = a.session_id("session_id")?;
    caller_session(st, caller)?;
    if id == caller {
        return Err("you can't close your own session; the human closes its tab".into());
    }
    let target = target_session(st, id)?;
    if st.backend.agents().iter().any(|ag| ag.session_id == Some(id)) {
        return Err(format!("session {id} is a named agent's; only the human closes or stops it"));
    }
    if !guard::started_by(&st.backend.sessions(), caller, id) {
        return Err(format!("session {id} wasn't started by you or a session you started; only the human closes its tab"));
    }
    let was_running = st.backend.session_is_live(id);
    // The guard forgets it on `session_removed` (`spawn_tracker`), as for a tab the human closes.
    st.backend.close_session(id).map_err(|e| format!("{e:#}"))?;
    Ok(pretty(&json!({
        "closed": id,
        "name": target.name,
        "was_running": was_running,
        "exit_code": target.exit_code,
        "archived": "listed under Archived sessions in Muster's sidebar",
    })))
}

/// ask_agent's default wait, and how much terminal output stands in for a reply no hook
/// attributed to the message.
const AGENT_ASK_DEFAULT_S: i64 = 600;
const AGENT_FALLBACK_LINES: usize = 60;

fn post_to_channel<B: Backend>(st: &McpState<B>, caller: SessionId, a: &Args<'_>) -> TResult {
    let text = a.req_str("text")?;
    if text.trim().is_empty() {
        return Err("text must not be empty".into());
    }
    if text.chars().count() > st.limits.max_post_chars {
        return Err(format!(
            "text too long (max {} characters)",
            st.limits.max_post_chars
        ));
    }
    let ch_id = match a.int("channel_id")? {
        Some(c) => c,
        None => caller_session(st, caller)?.channel_id,
    };
    let ch = open_channel(st, ch_id)?;
    check_channel_reach(st, caller, &ch)?;
    if let Err(wait_s) = st.edit_guard(|g| g.posts.check_and_record(
        caller, now_ms(), st.limits.post_per_window, st.limits.send_window_ms,
    ))? {
        return Err(format!(
            "rate limit: at most {} posts per minute. Try again in {wait_s}s.",
            st.limits.post_per_window
        ));
    }
    st.backend.log_event(
        Some(ch.id),
        Some(caller),
        EventKind::AgentPost,
        json!({"session_id": caller, "text": text}),
    );
    super::communication::publish(st, caller, ch.id, text)?;
    Ok(format!("Posted to channel {} (#{}).", ch.id, ch.name))
}

async fn get_diff<B: Backend>(st: &McpState<B>, caller: SessionId, a: &Args<'_>) -> TResult {
    let ch_id = match a.int("channel_id")? {
        Some(c) => c,
        None => caller_session(st, caller)?.channel_id,
    };
    let max = a
        .int("max_bytes")?
        .unwrap_or(st.limits.diff_default_bytes as i64)
        .clamp(1000, st.limits.diff_max_bytes as i64) as usize;
    let ch = open_channel(st, ch_id)?;
    if !super::communication::allowed(st, caller, &ch, true) && !channel_started_there(st, caller, &ch) { return Err(format!("channel {} is in another workspace; output reading requires a sharing rule. {HOW_CROSS}", ch.id)); }
    let diff = st
        .backend
        .diff(ch.cwd.clone(), ch.base_branch.clone())
        .await
        .map_err(|e| format!("diff failed: {e:#}"))?;
    if diff.trim().is_empty() {
        return Ok(format!(
            "No changes in channel {} against {}.",
            ch.id,
            ch.base_branch.as_deref().unwrap_or("HEAD")
        ));
    }
    if diff.len() <= max {
        return Ok(diff);
    }
    let cut = truncate_str(&diff, max);
    let cut = &cut[..cut.rfind('\n').map(|i| i + 1).unwrap_or(cut.len())];
    let files: Vec<&str> = diff
        .lines()
        .filter_map(|l| l.strip_prefix("diff --git "))
        .collect();
    const MAX_FILES: usize = 200;
    let listed = files.len().min(MAX_FILES);
    let mut file_list = files[..listed].join("\n");
    if files.len() > listed {
        file_list.push_str(&format!("\n… and {} more", files.len() - listed));
    }
    Ok(format!(
        "{cut}\n[diff truncated: showing {} of {} bytes. Files in full diff ({}):\n{}\nRaise max_bytes (max {}) or run `git diff` in {} for the rest.]",
        cut.len(),
        diff.len(),
        files.len(),
        file_list,
        st.limits.diff_max_bytes,
        ch.cwd
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definitions_are_complete_and_ordered() {
        let defs = tool_definitions();
        let names: Vec<&str> = defs.iter().map(|d| d["name"].as_str().unwrap()).collect();
        assert_eq!(names, TOOL_NAMES);
        for d in &defs {
            assert_eq!(d["inputSchema"]["type"], "object", "{}", d["name"]);
            assert!(d["description"].as_str().unwrap().len() > 30);
            if matches!(d["name"].as_str(), Some("list_schedules" | "propose_schedule" | "set_reminder")) {
                assert!(d["description"].as_str().unwrap().contains("Finished schedules do not count."));
            }
        }
        assert!(!names.iter().any(|n| n.contains("approve")));
    }

    #[test]
    fn args_are_lenient_about_numeric_strings() {
        let m = json!({"session_id": "7", "lines": 5.0, "x": null, "b": "true"});
        let a = Args { map: m.as_object().unwrap(), found: &Found::default() };
        assert_eq!(a.session_id("session_id").unwrap(), 7);
        assert_eq!(a.int("lines").unwrap(), Some(5));
        assert_eq!(a.int("x").unwrap(), None);
        assert_eq!(a.bool("b").unwrap(), Some(true));
        assert!(a.req_str("text").unwrap_err().contains("missing"));
    }

    #[test]
    fn truncation() {
        assert_eq!(truncate_str("héllo", 2), "h");
        let big = "x".repeat(2000);
        let t = truncate_args(&json!({"text": big, "n": 1}));
        assert!(t["text"].as_str().unwrap().ends_with("[2000 bytes]"));
        assert_eq!(t["n"], 1);
        let huge = json!({"a": vec!["y".repeat(400); 50]});
        assert!(truncate_args(&huge).get("_truncated").is_some());
    }

    #[test]
    fn clean_text_keeps_text_only() {
        assert_eq!(
            clean_text("a\x1b[201~\r1\r\n\tb\u{9b}c\u{7f}"),
            "a[201~\n1\n\tbc"
        );
        assert_eq!(clean_text("héllo\nwörld"), "héllo\nwörld");
    }

    #[test]
    fn done_alias() {
        assert_eq!(parse_state("done"), Some(AgentState::Idle));
        assert_eq!(
            parse_state("needs_approval"),
            Some(AgentState::NeedsApproval)
        );
        assert_eq!(parse_state("nope"), None);
    }
}

fn video_schema(total: u32) -> Value {
    json!({"type":"object","required":["path","caption"],
        "properties":{"path":{"type":"string","description":format!("Absolute mp4 or webm path, 32 MiB each, {total} MiB total.")},
        "caption":card_text(200),"duration_s":{"type":"integer","minimum":0}}})
}

fn copy_schema(description: &str) -> Value {
    json!({"type":"array","maxItems":20,"description":description,"items":{"type":"object","required":["label","text"],
        "properties":{"label":card_text(120),"text":card_text(65536),"hint":card_text(200),"mono":{"type":"boolean","description":"Show as code: a command, an id, an address."}}}})
}

fn links_schema(max: u32, description: &str) -> Value {
    json!({"type":"array","maxItems":max,"description":description,"items":{"type":"object","properties":{
        "label":{"type":"string","maxLength":80,"description":"What it opens, e.g. Open the pull request."},
        "url":{"type":"string","description":"An http(s) address (opens in the browser), or a Muster link to show in Muster's window: muster://panel/<id>, muster://note/<id>, muster://tab/<id> or muster://agent/<name> (the `link` that panel_open, note_write and the other tools return)."}},
        "required":["label","url"],"additionalProperties":false}})
}

/// One step for the human, on an action card or on the option that opens one.
fn step_schema() -> Value {
    json!({"type":"object","properties":{"text":card_text(500),
        "copy":copy_schema("Each value this step pastes, on its own: one address, command or field per entry. Shown under the step with a Copy button."),
        "links":links_schema(20, "Pages this step opens, shown as buttons under the step.")},"required":["text"]})
}

fn extra_fields() -> Map<String, Value> {
    json!({
        "project":card_text(80), "due_at":{"type":"integer","description":"Unix milliseconds"},
        "due_label":card_text(120), "est_minutes":{"type":"integer","minimum":0},
        "copy_blocks":copy_schema("Text the human copies with one click, shown whole under Ready to copy."),
        "videos":{"type":"array","maxItems":8,"items":video_schema(64)}
    }).as_object().unwrap().clone()
}

fn card_definitions() -> Vec<Value> {
    let id = json!({"type":"integer","minimum":1});
    let question = &question_definitions()[0]["inputSchema"]["properties"];
    let mut step = step_schema();
    step["properties"]["done"] = json!({"type":"boolean","description":"Leave out to keep the human's tick when you repost the same text."});
    let mut fields = json!({
        "title":card_text(200),"summary":card_text(1200),
        "external_id":{"type":"string","minLength":1,"maxLength":200,"description":"Your key for this card. One that starts with question-action- is refused: Muster gives those to the cards that answers open."},
        "reopen":{"type":"boolean","description":"Reopen your done or withdrawn card with this external_id. Rejected cards stay closed. Supplied steps start unchecked."},
        "alert":{"type":"boolean","description":"Alert on creation or reopening, deferred during quiet hours. Defaults to false."},
        "nag_every_min":{"type":["integer","null"],"minimum":15,"maximum":1440,"description":"Implies an alert. Repeat outside quiet hours while open and awake. Use null to stop repeating."},
        "blocking_prod":{"type":"boolean","default":false,"description":"True only while something can't reach production until the human finishes this card. Pins it above every other card in Needs you. Set it to false once production no longer waits for it."},
        "kind":{"type":"string","enum":["action","outreach","review","approval"]},
        "changes":comparison_rows(false),"worked_example":worked_example(false),
        "steps":{"type":"array","maxItems":100,"description":"What the human does, in order: one short action each. Put what a step pastes in its copy and what it opens in its links, right where the human needs them, never in details.",
            "items":step},
        "pictures":{"type":"array","maxItems":6,"items":question["pictures"]["items"]},
        "links":links_schema(20, "Pages for the whole card, shown above Details. Put a page only one step needs in that step's links."),
        "details":{"type":"string","minLength":1,"maxLength":4000,"description":"Folded background and technical notes. The human may never open them: nothing to copy, open or do belongs here."},
        "note_to_self":card_text(4000),
        "callback_url":{"type":"string","description":"Optional loopback HTTP endpoint for human outcomes."},
        "resume_schedule_id":{"type":["integer","null"],"minimum":1,"description":"Offer to resume a paused schedule when the human marks this card done. Named agents may link schedules they run or made, leads may link any except during webhook or add-on work. Use null to clear."},
        "primary_action":{"type":"object","properties":{"label":card_text(60),"url":card_text(2048),"style":card_text(40)},"required":["label"]}
    });
    let post = tool("post_card","Post an action card",
        "When enabled, card-writer rewords your facts before the owner sees the card, and the result has status writing. Ask the human to do something in Needs you. Give a 4–200 character title, a 10–1200 character summary and steps that each carry their own copy and links. Reuse your external_id to replace an open card.",
        json!({"type":"object","properties":fields,"required":["title","summary","project"],"additionalProperties":false}),false);
    fields.as_object_mut().unwrap().remove("external_id");
    fields.as_object_mut().unwrap().remove("reopen");
    fields["id"] = id.clone();
    vec![post,
        tool("update_card","Update an action card","Change the supplied fields on your open card. Supplied steps replace all of them, with their copy, links and ticks. When card-writer is enabled, new words hide the card until it has reworded them; a new deadline, reminder or tick alone doesn't.",
            json!({"type":"object","properties":fields,"required":["id"],"additionalProperties":false}),false),
        tool("withdraw_card","Withdraw an action card","Withdraw an open action card you posted.",
            json!({"type":"object","properties":{"id":id,"reason":card_text(500)},"required":["id","reason"],"additionalProperties":false}),false),
        tool("list_cards","List action cards","List open action cards by default, with mine also those card-writer still has. Unnamed sessions see their own.",
            json!({"type":"object","properties":{"project":card_text(80),"mine":{"type":"boolean"},"limit":{"type":"integer","minimum":1,"maximum":200},
                "status":{"type":"string","enum":["open","writing","done","withdrawn","rejected","all"],"description":"writing: with card-writer, only listed with mine."}},"additionalProperties":false}),true)]
}
