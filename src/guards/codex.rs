//! Codex CLI 0.180.0 already sends Claude-style Bash and MCP inputs. Return only
//! refusals. Codex treats "ask" as an invalid hook response and proceeds.
use super::{
    Config, Decision, GuardMode, MAX_CONFIG, MAX_GUARDS, checked_settings, pre_tool_answer, read_config, run_guards,
    settings_file, snapshot, stop_answer, strictest, validate_event,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

mod stop;

const CONFIG: &str = "codex-guards.json";
/// Distinguish a lost snapshot from a session launched without guards.
pub const REQUIRED: &str = "MUSTER_CODEX_GUARDS_REQUIRED";
pub const BUDGET: Duration = Duration::from_secs(8);

/// Replace the previous run's snapshot or remove it when guards are disabled.
/// Bad settings fail the launch before Codex can make an unchecked call.
pub fn install(dir: &Path, cwd: &Path, source: Option<std::ffi::OsString>) -> Result<bool> {
    let path = dir.join(CONFIG);
    let Some((file, explicit)) = settings_file(source) else {
        return disable(&path);
    };
    let settings = checked_settings(&file, explicit)
        .with_context(|| format!("could not read Codex guard settings from {}", file.display()))?;
    for event in ["PreToolUse", "Stop"] {
        let count = validate_event(&settings, event)
            .with_context(|| format!("invalid {event} guards in {}", file.display()))?;
        ensure!(count <= MAX_GUARDS, "more than {MAX_GUARDS} Codex {event} guards");
    }
    let config = snapshot(cwd, &settings);
    if config.guards.is_empty() && config.stop.is_empty() {
        return disable(&path);
    }
    let bytes = serde_json::to_vec(&config)?;
    ensure!(bytes.len() <= MAX_CONFIG, "Codex guard snapshot exceeds 1 MiB");
    crate::paths::write_private(&path, &bytes)?;
    Ok(true)
}

fn disable(path: &Path) -> Result<bool> {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e.into());
    }
    Ok(false)
}

fn refusal(event: &str, reason: &str) -> Value {
    let reason = if reason.trim().is_empty() { "refused by a guard" } else { reason };
    if event == "Stop" {
        json!({"decision":"block", "reason":reason})
    } else {
        json!({"hookSpecificOutput":{"hookEventName":"PreToolUse",
            "permissionDecision":"deny", "permissionDecisionReason":reason}})
    }
}

pub fn decide(dir: Option<&Path>, required: bool, event: &str, raw: &[u8], until: Instant) -> Option<Value> {
    let path = dir.map(|d| d.join(CONFIG));
    if !required
        && path.as_ref().is_none_or(|p| p.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound))
    {
        return None;
    }
    let mut payload = serde_json::from_slice::<Value>(raw).unwrap_or_default();
    // Still run the owner's Stop scripts on continuation, but never loop on
    // an unconditional blocker (including a broken snapshot).
    let active = event == "Stop" && payload["stop_hook_active"] == true;
    let result = check(dir, event, &mut payload, until);
    if active {
        return None;
    }
    match result {
        Ok(Some(reason)) => Some(refusal(event, &reason)),
        Ok(None) => None,
        Err(e) => Some(refusal(event, &format!("Muster couldn't check your guards ({e})."))),
    }
}

fn check(dir: Option<&Path>, event: &str, payload: &mut Value, until: Instant) -> Result<Option<String>> {
    let dir = dir.context("missing session directory")?;
    let config = read_config(dir.join(CONFIG)).context("missing or unreadable Codex guard list")?;
    ensure!(
        !config.cwd.is_empty() && config.guards.iter().chain(&config.stop).all(|g| !g.command.trim().is_empty()),
        "invalid Codex guard list"
    );
    ensure!(payload["hook_event_name"] == event, "invalid Codex hook input");
    payload["cwd"] = json!(config.cwd);
    if event == "Stop" {
        if config.stop.is_empty() {
            return Ok(None);
        }
        let _transcript = stop::prepare(dir, payload)?;
        return Ok(run(&config, payload, GuardMode::Hook(stop_answer), until));
    }

    let tool = payload["tool_name"].as_str().filter(|s| !s.is_empty()).context("missing tool name")?;
    ensure!(payload["tool_input"].is_object(), "missing tool input");
    if matches!(tool, "Bash" | "apply_patch") {
        ensure!(payload["tool_input"]["command"].is_string(), "missing command");
    }
    let patch = tool == "apply_patch";
    let card = tool.strip_prefix("mcp__muster__").is_some_and(crate::mcp::tools::card_write);
    let mode = if card {
        crate::mcp::tools::clean_card_input(&mut payload["tool_input"]);
        GuardMode::Card { writer: false }
    } else {
        GuardMode::Hook(|code, out, err| {
            pre_tool_answer(code, out, err, "a guard changed this call, which Muster can't pass on to Codex")
        })
    };
    let reason = run(&config, payload, mode, until);
    if reason.is_some() || !patch {
        return Ok(reason);
    }
    check_patch(&config, payload, mode, until)
}

/// Also give Claude Write/Edit matchers the changed text per file, without
/// opening any path supplied by the model. All files share the same deadline.
fn check_patch(config: &Config, payload: &mut Value, mode: GuardMode, until: Instant) -> Result<Option<String>> {
    let write = !config.matching("Write").is_empty();
    let edit = !config.matching("Edit").is_empty();
    if !write && !edit {
        return Ok(None);
    }
    let command = payload["tool_input"].take();
    let mut lines = command["command"].as_str().context("missing patch")?.lines().peekable();
    while let Some(header) = lines.next() {
        let (tool, mut path) = if let Some(path) = header.strip_prefix("*** Add File: ") {
            ("Write", path)
        } else if let Some(path) = header.strip_prefix("*** Update File: ") {
            ("Edit", path)
        } else {
            continue;
        };
        if (tool == "Write" && !write) || (tool == "Edit" && !edit) {
            continue;
        }
        ensure!(Instant::now() < until, "patch guard deadline exceeded");
        if let Some(dest) = lines.peek().and_then(|s| s.strip_prefix("*** Move to: ")) {
            path = dest;
            lines.next();
        }
        let (mut old, mut new) = (String::new(), String::new());
        while let Some(line) = lines.next_if(|s| !s.starts_with("*** ")) {
            if let Some(rest) = line.strip_prefix('+') {
                new.push_str(rest);
                new.push('\n');
            } else if let Some(rest) = line.strip_prefix('-') {
                old.push_str(rest);
                old.push('\n');
            }
        }
        let path = Path::new(&config.cwd).join(path.trim());
        payload["tool_name"] = json!(tool);
        payload["tool_input"] = if tool == "Write" {
            json!({"file_path":path,"content":new})
        } else {
            json!({"file_path":path,"old_string":old,"new_string":new,"replace_all":false})
        };
        if let Some(reason) = run(config, payload, mode, until) {
            return Ok(Some(reason));
        }
    }
    Ok(None)
}

fn run(config: &Config, payload: &Value, mode: GuardMode, until: Instant) -> Option<String> {
    let guards: Vec<_> = if payload["hook_event_name"] == "Stop" {
        config.stop.iter().collect()
    } else {
        config.matching(payload["tool_name"].as_str()?)
    };
    if guards.is_empty() {
        return None;
    }
    let answers = run_guards(guards, &serde_json::to_vec(payload).unwrap(), Path::new(&config.cwd), mode, Some(until));
    let (decision, reason) = strictest(&answers);
    (decision != Decision::Allow).then_some(reason)
}

#[cfg(test)]
mod tests;
