//! Codex CLI 0.180.0 already sends Claude-style Bash and MCP inputs. Return only
//! refusals. Codex treats "ask" as an invalid hook response and proceeds.
use super::{
    Config, Decision, GuardMode, MAX_CONFIG, MAX_GUARDS, checked_settings, one_reason, pre_tool_answer, read_config, run_guards,
    settings_file, snapshot, stop_answer, strictest, validate_event,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

mod patch;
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

/// A refusal.
#[derive(Clone)]
pub struct Refused {
    /// What Codex reads.
    pub answer: Value,
    /// What each guard said.
    pub said: Vec<String>,
}

fn refusal(event: &str, said: Vec<String>) -> Refused {
    let reason = one_reason(&said);
    let reason = if reason.trim().is_empty() { "refused by a guard" } else { &reason };
    let answer = if event == "Stop" {
        json!({"decision":"block", "reason":reason})
    } else {
        json!({"hookSpecificOutput":{"hookEventName":"PreToolUse",
            "permissionDecision":"deny", "permissionDecisionReason":reason}})
    };
    Refused { answer, said }
}

fn card(tool: &str) -> bool {
    tool.strip_prefix("mcp__muster__").is_some_and(crate::mcp::tools::card_write)
}

/// A stalled file read, process startup or child wait must not consume the
/// time needed to send Codex a decision. Leave a little time for reaping.
pub fn evaluate(event: &str, raw: &Arc<Vec<u8>>, until: Instant) -> Option<Refused> {
    let dir = std::env::var("MUSTER_SESSION_ID").ok().and_then(|s| s.parse().ok()).map(crate::paths::session_dir);
    let required = std::env::var(REQUIRED).as_deref() == Ok("1");
    let (tx, rx) = std::sync::mpsc::channel();
    let input = raw.clone();
    let name = event.to_owned();
    let _ = std::thread::Builder::new().spawn(move || {
        let _ = tx.send(decide(dir.as_deref(), required, &name, &input, until));
    });
    let limit = until + Duration::from_millis(250);
    rx.recv_timeout(limit.saturating_duration_since(Instant::now())).unwrap_or_else(|_| {
        // The worker itself failed. Use the same failure policy as run_guards.
        let p = serde_json::from_slice::<Value>(raw).unwrap_or_default();
        (event == "PreToolUse" && p["tool_name"].as_str().is_none_or(card))
            .then(|| refusal(event, vec!["Muster could not complete the guard checks.".into()]))
    })
}

/// Tell the backend about a refusal, or about the first call of that tool to pass after one.
pub(crate) fn report(event: &str, raw: &[u8], refused: Option<&Refused>) -> Option<()> {
    let dir = crate::paths::session_dir(std::env::var("MUSTER_SESSION_ID").ok()?.trim().parse().ok()?);
    let p: Value = serde_json::from_slice(raw).ok()?;
    let tool = if event == "Stop" { event } else { p["tool_name"].as_str()? };
    // The guards ran in the snapshot's folder.
    let config = refused.and_then(|_| read_config(dir.join(CONFIG)));
    let cwd = config.as_ref().map(|c| c.cwd.as_str()).or_else(|| p["cwd"].as_str()).unwrap_or_default();
    super::report::tell(&super::report::Decided { agent: "codex", dir: &dir, tool, input: &p["tool_input"], cwd, refused: refused.map(|r| r.said.as_slice()) });
    Some(())
}

fn decide(dir: Option<&Path>, required: bool, event: &str, raw: &[u8], until: Instant) -> Option<Refused> {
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
        Ok(Some(said)) => Some(refusal(event, said)),
        Ok(None) => None,
        Err(e) => Some(refusal(event, vec![format!("Muster couldn't check your guards ({e}).")])),
    }
}

/// What each guard that refused it said. None: it can go ahead.
fn check(dir: Option<&Path>, event: &str, payload: &mut Value, until: Instant) -> Result<Option<Vec<String>>> {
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
    // 0.180.0 concatenates the collaboration namespace and function name.
    let spawn = matches!(tool, "spawn_agent" | "collaborationspawn_agent");
    let mode = if card(tool) {
        crate::mcp::tools::clean_card_input(&mut payload["tool_input"]);
        GuardMode::Card { writer: false }
    } else {
        GuardMode::Hook(|code, out, err| {
            pre_tool_answer(code, out, err, "a guard changed this call, which Muster can't pass on to Codex")
        })
    };
    let said = run(&config, payload, mode, until);
    if said.is_some() {
        return Ok(said);
    }
    if spawn {
        payload["tool_name"] = json!("Agent");
        return Ok(run(&config, payload, mode, until));
    }
    if patch {
        return patch::check(&config, payload, mode, until);
    }
    Ok(None)
}

fn run(config: &Config, payload: &Value, mode: GuardMode, until: Instant) -> Option<Vec<String>> {
    let guards: Vec<_> = if payload["hook_event_name"] == "Stop" {
        config.stop.iter().collect()
    } else {
        config.matching(payload["tool_name"].as_str()?)
    };
    if guards.is_empty() {
        return None;
    }
    let answers = run_guards(guards, &serde_json::to_vec(payload).unwrap(), Path::new(&config.cwd), mode, Some(until));
    let (decision, said) = strictest(&answers);
    (decision != Decision::Allow).then_some(said)
}

#[cfg(test)]
mod tests;
