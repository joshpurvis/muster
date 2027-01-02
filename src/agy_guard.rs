//! The owner's Claude Code tool and Stop guards, run for Antigravity agents too.
//! Stop hooks use a private transcript of the current turn (see [`stop`]).
//!
//! An owner can register guard scripts as Claude Code `PreToolUse` hooks (settings.json
//! `hooks.PreToolUse`: a tool-name `matcher` and `command`s): a check that stops private details
//! leaving the machine, one that refuses unclear question cards, and so on. Antigravity runs none
//! of them. So for each Antigravity session Muster snapshots those guards at its start ([`crate::guards::load`]:
//! the user's `~/.claude/settings.json`, or the file `MUSTER_ANTIGRAVITY_GUARDS` names; `off` for
//! none) into the session's [`CONFIG`], and registers `muster hook antigravity guard <that file>`
//! as an agy `PreToolUse` hook ([`hooks_json`], written to `.agents/hooks.json` in the session's
//! Muster workspace by src/adapters/antigravity.rs). On each call [`run`] turns agy's payload into
//! Claude Code's ([`claude_call`]), runs every guard whose matcher names that tool, unchanged, with
//! Claude Code's input on stdin, and turns their answers into agy's ([`combine`]).
//!
//! Checked against agy 1.5.13 (26 Nov 2026): a `.agents/hooks.json` in an `--add-dir` folder is
//! loaded; the hook runs in that `.agents` folder with agy's environment (`MUSTER_SESSION_ID` and
//! the rest); its payload is `{toolCall: {id, name, args}, conversationId, transcriptPath, cwd,
//! workspacePaths, hookEventName, ...}`; a `deny` reason reaches the agent as "tool call denied by
//! pre-tool hook: <reason>"; and any failure of the hook itself (output that isn't JSON, a non-zero
//! exit, a timeout) blocks the call. So this command always answers, in time, with JSON.
//!
//! A guard's answer is read as Claude Code reads it: exit 2 refuses (stderr is the reason); exit 0
//! with `hookSpecificOutput.permissionDecision` `deny` / `ask` / `allow` (or the older top-level
//! `decision: "block"`) decides; any other exit, a guard that can't start, or one past its timeout
//! is a non-blocking error, so the call goes on, as it would on a Claude agent. A refusal from any
//! guard refuses the call (their reasons joined); otherwise an `ask` asks the human every time
//! (`force_ask`). When this command can't read agy's payload or its own configuration, it asks
//! too: a human looks before the call runs.
//!
//! Card checks are stricter ([`crate::guards::mcp_card_problems`], and [`crate::guards::card_problems`] for card-writer's
//! words): a guard that can't start, fails or times out refuses the card.

mod stop;

use crate::guards::{Config, Decision, Guard, GuardMode, MAX_STDIN, pre_tool_answer, read_config, run_guards, strictest, one_reason};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The session's guard list, in its session directory (outside the agent's workspace).
pub const CONFIG: &str = "antigravity-guards.json";
/// agy's tools that [`claude_call`] maps: the hook runs for these only. The last is every Muster
/// tool loaded up front, each a tool of its own to agy ([`DIRECT_MUSTER`]).
pub const AGY_MATCHER: &str =
    "run_command|call_mcp_tool|read_url_content|search_web|write_to_file|replace_file_content|multi_replace_file_content|ask_question|mcp_muster_.*";
/// agy 1.6.4 names an MCP tool marked `antigravity/alwaysLoad` `mcp_<server>_<tool>` and calls it
/// without `call_mcp_tool`, so a matcher for that one alone never sees it.
pub const DIRECT_MUSTER: &str = "mcp_muster_";
/// The agy hook file that sends the mapped tools' calls through `muster hook antigravity guard`.
pub fn hooks_json(bin: &Path, config_file: &Path, config: &Config) -> Value {
    let q = |p: &Path| crate::adapters::claude::sh_quote(&p.to_string_lossy());
    let handler = |verb: &str, guards: &[Guard]| json!([{
        "type": "command",
        "command": format!("{} hook antigravity {verb} {}", q(bin), q(config_file)),
        "timeout": guards.iter().map(|g| g.timeout_s).max().unwrap_or(0) + 10,
    }]);
    let mut events = json!({});
    if !config.guards.is_empty() {
        events["PreToolUse"] = json!([{"matcher":AGY_MATCHER, "hooks":handler("guard", &config.guards)}]);
    }
    if !config.stop.is_empty() {
        events["Stop"] = handler("stop", &config.stop);
    }
    json!({"muster-guards": events})
}

/// agy's tool call as Claude Code names it, with Claude Code's arguments. None: a tool no guard
/// is run for. `Err`: a call this can't read (an MCP call without its server or tool name).
pub fn claude_call(name: &str, args: &Value) -> Result<Option<(String, Value)>, String> {
    let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let any = |keys: &[&str]| keys.iter().find_map(|k| args.get(*k).and_then(Value::as_str)).unwrap_or("").to_string();
    Ok(Some(match name {
        "run_command" => ("Bash".into(), json!({"command": s("CommandLine"), "description": s("toolSummary")})),
        "read_url_content" => ("WebFetch".into(), json!({"url": s("Url"), "prompt": ""})),
        "search_web" => {
            let mut input = json!({"query": s("query")});
            if let Some(d) = args.get("domain").and_then(Value::as_str).filter(|d| !d.is_empty()) {
                input["allowed_domains"] = json!([d]);
            }
            ("WebSearch".into(), input)
        }
        "write_to_file" => ("Write".into(), json!({"file_path": s("TargetFile"), "content": s("CodeContent")})),
        "replace_file_content" => ("Edit".into(), json!({
            "file_path": s("TargetFile"),
            "old_string": s("TargetContent"),
            "new_string": s("ReplacementContent"),
            "replace_all": args.get("AllowMultiple").and_then(Value::as_bool).unwrap_or(false),
        })),
        "multi_replace_file_content" => {
            let edits: Vec<Value> = args.get("ReplacementChunks").and_then(Value::as_array).into_iter().flatten()
                .map(|c| json!({
                    "old_string": c.get("TargetContent").and_then(Value::as_str).unwrap_or(""),
                    "new_string": c.get("ReplacementContent").and_then(Value::as_str).unwrap_or(""),
                }))
                .collect();
            ("MultiEdit".into(), json!({"file_path": s("TargetFile"), "edits": edits}))
        }
        "ask_question" => ("AskUserQuestion".into(), json!({"questions": args.get("questions").cloned().unwrap_or(json!([]))})),
        "call_mcp_tool" => {
            let server = any(&["ServerName", "serverName", "server_name"]);
            let tool = any(&["ToolName", "toolName", "tool_name"]);
            if server.is_empty() || tool.is_empty() {
                return Err("an MCP call without its server or tool name".into());
            }
            let input = match args.get("Arguments").or_else(|| args.get("arguments")) {
                Some(Value::String(t)) => serde_json::from_str(t).unwrap_or_else(|_| json!({ "arguments": t })),
                Some(v) => v.clone(),
                None => json!({}),
            };
            (format!("mcp__{server}__{tool}"), input)
        }
        // The arguments are the tool's own, beside agy's caption for its screen, which agy drops
        // before the call too.
        _ if name.starts_with(DIRECT_MUSTER) => {
            let mut input = args.clone();
            if let Some(input) = input.as_object_mut() {
                input.remove("toolSummary");
            }
            (format!("mcp__muster__{}", &name[DIRECT_MUSTER.len()..]), input)
        }
        _ => return Ok(None),
    }))
}

/// One guard's answer, read as Claude Code reads a `PreToolUse` hook's.
pub fn answer(code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> (Decision, Option<String>) {
    pre_tool_answer(code, stdout, stderr, "a guard changed this call, which Muster can't pass on to Antigravity")
}

/// The answer agy reads: the strictest decision, with the reasons for it.
pub fn combine(answers: &[(Decision, Option<String>)]) -> Value {
    judge(answers).0
}

/// That answer, and what each guard behind it said.
fn judge(answers: &[(Decision, Option<String>)]) -> (Value, Vec<String>) {
    let (worst, said) = strictest(answers);
    let reason = one_reason(&said);
    let answer = match worst {
        Decision::Allow => json!({"decision": "allow"}),
        Decision::Ask => json!({"decision": "force_ask", "reason": reason}),
        Decision::Deny => json!({"decision": "deny", "reason": if reason.is_empty() { "refused by a guard".into() } else { reason }}),
    };
    (answer, said)
}

fn ask(why: &str) -> Value {
    json!({"decision": "force_ask", "reason": format!("Muster couldn't check this call against your guards ({why}); look before approving.")})
}

/// The answer for agy's `payload`, with the session's `config` (None: it couldn't be read), and what
/// each guard behind it said.
pub fn decide(payload: &[u8], config: Option<Config>) -> (Value, Vec<String>) {
    let ask = |why: &str| (ask(why), vec![]);
    let allow = || (json!({"decision": "allow"}), vec![]);
    let Some(config) = config else { return ask("its guard list is missing or unreadable") };
    let Ok(p) = serde_json::from_slice::<Value>(payload) else { return ask("agy's hook input isn't JSON") };
    let Some(name) = p.pointer("/toolCall/name").and_then(Value::as_str) else { return ask("agy's hook input names no tool") };
    let args = p.pointer("/toolCall/args").cloned().unwrap_or(json!({}));
    let (tool, tool_input) = match claude_call(name, &args) {
        Ok(Some(call)) => call,
        Ok(None) => return allow(),
        Err(why) => return ask(&why),
    };
    let guards = config.matching(&tool);
    if guards.is_empty() {
        return allow();
    }
    let cwd = PathBuf::from(if config.cwd.is_empty() { p.get("cwd").and_then(Value::as_str).unwrap_or("/") } else { &config.cwd });
    let input = json!({
        "session_id": p.get("conversationId").cloned().unwrap_or(Value::Null),
        "transcript_path": p.get("transcriptPath").cloned().unwrap_or(Value::Null),
        "cwd": cwd.to_string_lossy(),
        "permission_mode": "default",
        "hook_event_name": "PreToolUse",
        "tool_name": tool,
        "tool_input": tool_input,
        "tool_use_id": p.pointer("/toolCall/id").cloned().unwrap_or(Value::Null),
    });
    let input = serde_json::to_vec(&input).unwrap_or_default();
    judge(&run_guards(guards, &input, &cwd, GuardMode::Hook(answer), None))
}

/// Hook payload on stdin, decision on stdout. Leave time inside agy's timeout to
/// answer even if the writer leaves stdin open.
fn stdin_payload() -> Vec<u8> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut payload = Vec::new();
        if std::io::stdin().take(MAX_STDIN as u64 + 1).read_to_end(&mut payload).is_ok()
            && payload.len() <= MAX_STDIN
        {
            let _ = tx.send(payload);
        }
    });
    rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default()
}

pub fn run(config_file: Option<&str>, is_stop: bool) -> i32 {
    let payload = stdin_payload();
    let config = config_file.and_then(read_config);
    let dir = config_file.and_then(|p| Path::new(p).parent());
    let cwd = config.as_ref().map(|c| c.cwd.clone()).unwrap_or_default();
    let (answer, said) = if is_stop {
        (dir.and_then(|dir| stop::decide(&payload, config?, dir).ok()).unwrap_or_else(|| json!({"decision": "allow"})), vec![])
    } else {
        decide(&payload, config)
    };
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{answer}").and_then(|()| out.flush());
    if let Some(dir) = dir.map(Path::to_path_buf) {
        let sent = crate::guards::report::beside(move || { report(&dir, &payload, &cwd, &answer, said, is_stop); });
        let _ = sent.recv_timeout(crate::guards::report::WAIT);
    }
    0
}

/// Tell the backend about a refusal, or about the first call of that tool to pass after one.
/// Asking the human is neither.
fn report(dir: &Path, payload: &[u8], cwd: &str, answer: &Value, mut said: Vec<String>, is_stop: bool) -> Option<()> {
    let refused = match answer["decision"].as_str()? {
        "deny" | "continue" => true,
        "allow" => false,
        _ => return None,
    };
    if said.is_empty() { said.extend(answer["reason"].as_str().map(Into::into)); }
    let p: Value = serde_json::from_slice(payload).ok()?;
    let (tool, input) = if is_stop {
        ("Stop".into(), Value::Null)
    } else {
        claude_call(p.pointer("/toolCall/name")?.as_str()?, p.pointer("/toolCall/args").unwrap_or(&Value::Null)).ok()??
    };
    // A Stop guard runs in the payload's folder.
    let cwd = if cwd.is_empty() || is_stop { p["cwd"].as_str().unwrap_or("/") } else { cwd };
    crate::guards::report::tell(&crate::guards::report::Decided { agent: "antigravity", dir, tool: &tool, input: &input, cwd,
        refused: refused.then_some(said.as_slice()) });
    Some(())
}

#[cfg(test)]
mod tests;
