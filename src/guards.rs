//! Claude Code command guards shared by Antigravity, Codex, MCP and the card writer.
pub mod codex;
pub mod report;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Claude Code's default hook timeout.
const DEFAULT_TIMEOUT_S: u64 = 60;
const MAX_TIMEOUT_S: u64 = 120;
pub const MAX_GUARDS: usize = 32;
pub const MAX_STDIN: usize = 16 << 20;
const MAX_OUTPUT: usize = 1 << 20;
pub const MAX_REASON: usize = 4000;
const MAX_CONFIG: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guard {
    /// Claude Code's tool-name matcher (`Bash|WebFetch`, `mcp__.*`).
    pub matcher: String,
    /// A shell command, run with `sh -c`.
    pub command: String,
    pub timeout_s: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// The session's working folder: the guards run there, with `CLAUDE_PROJECT_DIR` set to it.
    pub cwd: String,
    pub guards: Vec<Guard>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stop: Vec<Guard>,
}

impl Config {
    pub fn matching(&self, tool: &str) -> Vec<&Guard> {
        self.guards.iter().filter(|g| matches(&g.matcher, tool)).collect()
    }
}

/// The command hooks for one event in a Claude Code settings file.
fn from_claude_settings(v: &Value, event: &str) -> Vec<Guard> {
    let mut out = Vec::new();
    for m in v.get("hooks").and_then(|hooks| hooks.get(event)).and_then(Value::as_array).into_iter().flatten() {
        let matcher = m.get("matcher").and_then(Value::as_str).unwrap_or("").to_string();
        for h in m.get("hooks").and_then(Value::as_array).into_iter().flatten() {
            if h.get("type").and_then(Value::as_str).is_some_and(|t| t != "command") {
                continue;
            }
            let Some(command) = h.get("command").and_then(Value::as_str).filter(|c| !c.trim().is_empty()) else { continue };
            let timeout_s = h.get("timeout").and_then(Value::as_u64).unwrap_or(DEFAULT_TIMEOUT_S).clamp(1, MAX_TIMEOUT_S);
            out.push(Guard { matcher: matcher.clone(), command: command.to_string(), timeout_s });
        }
    }
    out.truncate(MAX_GUARDS);
    out
}

/// Only the default settings file is optional for Codex and MCP writes.
fn settings_file(value: Option<std::ffi::OsString>) -> Option<(PathBuf, bool)> {
    match value {
        Some(v) => {
            let file = match v.to_str().map(str::trim) {
                Some(s) if matches!(s.to_ascii_lowercase().as_str(), "" | "0" | "off" | "false" | "no") => return None,
                Some(s) => PathBuf::from(s),
                None => PathBuf::from(v),
            };
            Some((file, true))
        }
        // Unit tests may opt in with a fixture file, but never inherit the owner's hooks.
        None if cfg!(test) => None,
        None => Some((crate::paths::home_dir().join(".claude/settings.json"), false)),
    }
}

/// Best-effort snapshot for Antigravity and the card writer. Codex and MCP
/// writes validate the settings before accepting a snapshot.
pub fn load(cwd: &Path) -> Config {
    let Some((file, _)) = settings_file(std::env::var_os("MUSTER_ANTIGRAVITY_GUARDS")) else { return Config::default() };
    let settings = crate::paths::read_json(&file).unwrap_or_default();
    snapshot(cwd, &settings)
}

fn snapshot(cwd: &Path, settings: &Value) -> Config {
    Config {
        cwd: cwd.to_string_lossy().into(),
        guards: from_claude_settings(settings, "PreToolUse"),
        stop: from_claude_settings(settings, "Stop"),
    }
}

/// Does Claude Code's `matcher` name `tool`? Alternatives split on `|` (or `,`), anchors dropped,
/// `.*` as a wildcard. Any other regular-expression syntax, grouping too, counts as a match:
/// running a guard for a tool it doesn't check is harmless (each checks the tool name itself),
/// skipping one is not.
fn matches(matcher: &str, tool: &str) -> bool {
    let m: String = matcher.trim().chars().filter(|c| !matches!(c, '^' | '$')).collect();
    if m.is_empty() || m == "*" || m.contains(['(', ')']) {
        return true;
    }
    m.split(['|', ',']).map(str::trim).any(|alt| {
        let plain = alt.replace(".*", "");
        if plain.chars().any(|c| "[]{}+?*.\\".contains(c)) {
            return true;
        }
        let parts: Vec<&str> = alt.split(".*").collect();
        if parts.len() == 1 {
            return alt == tool;
        }
        let (first, last) = (parts[0], parts[parts.len() - 1]);
        if !tool.starts_with(first) || !tool[first.len()..].ends_with(last) || tool.len() < first.len() + last.len() {
            return false;
        }
        let mut rest = &tool[first.len()..tool.len() - last.len()];
        for p in &parts[1..parts.len() - 1] {
            match rest.find(p) {
                Some(i) => rest = &rest[i + p.len()..],
                None => return false,
            }
        }
        true
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Decision {
    Allow,
    Ask,
    Deny,
}

pub fn pre_tool_answer(code: Option<i32>, stdout: &[u8], stderr: &[u8], rewrite: &str) -> (Decision, Option<String>) {
    let text = |b: &[u8]| Some(String::from_utf8_lossy(b).trim().to_string()).filter(|t| !t.is_empty());
    match code {
        Some(2) => (Decision::Deny, text(stderr).or_else(|| Some("refused by a guard".into()))),
        Some(0) => {
            let Ok(v) = serde_json::from_slice::<Value>(stdout) else { return (Decision::Allow, None) };
            let reason = |k: &str, o: &Value| o.get(k).and_then(Value::as_str).map(str::to_string);
            if let Some(h) = v.get("hookSpecificOutput") {
                match h.get("permissionDecision").and_then(Value::as_str) {
                    Some("deny") => return (Decision::Deny, reason("permissionDecisionReason", h)),
                    Some("ask") => return (Decision::Ask, reason("permissionDecisionReason", h)),
                    _ => {}
                }
                // Never approve the original call when a guard expects a rewrite.
                if h.get("updatedInput").is_some_and(|u| !u.is_null()) {
                    return (Decision::Ask, Some(rewrite.into()));
                }
            }
            match v.get("decision").and_then(Value::as_str) {
                Some("block") => (Decision::Deny, reason("reason", &v)),
                _ => (Decision::Allow, None),
            }
        }
        _ => (Decision::Allow, None),
    }
}

pub fn stop_answer(code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> (Decision, Option<String>) {
    match code {
        Some(2) => (
            Decision::Deny,
            Some(String::from_utf8_lossy(stderr).trim().into()),
        ),
        Some(0) => {
            if let Ok(v) = serde_json::from_slice::<Value>(stdout)
                && v["decision"] == "block"
            {
                return (Decision::Deny, v["reason"].as_str().map(str::to_owned));
            }
            (Decision::Allow, None)
        }
        _ => (Decision::Allow, None),
    }
}

/// Join only reasons for the strictest decision, in configuration order.
pub fn strictest(answers: &[GuardAnswer]) -> (Decision, Vec<String>) {
    let worst = answers.iter().map(|a| a.0).max().unwrap_or(Decision::Allow);
    (worst, answers.iter().filter(|a| a.0 == worst).filter_map(|a| a.1.clone()).collect())
}

/// What the guards said, as the one reason an agent gets.
pub fn one_reason(said: &[String]) -> String {
    let mut reason = said.join(" ");
    if let Some((i, _)) = reason.char_indices().nth(MAX_REASON) {
        reason.truncate(i);
        reason.push('…');
    }
    reason
}

type GuardAnswer = (Decision, Option<String>);

#[derive(Clone, Copy)]
pub enum GuardMode {
    Hook(fn(Option<i32>, &[u8], &[u8]) -> GuardAnswer),
    /// A card, checked by Muster itself: only a guard that ran and allowed it lets it through.
    Card { writer: bool },
}

impl GuardMode {
    fn failure(self, reason: &str) -> GuardAnswer {
        match self {
            Self::Hook(_) => (Decision::Allow, None),
            Self::Card { .. } => (Decision::Deny, Some(reason.into())),
        }
    }
}

/// Read without letting a descendant holding a pipe open outlive the hook deadline.
type Pipe = std::sync::mpsc::Receiver<std::io::Result<(Vec<u8>, bool)>>;
fn read_pipe(pipe: Option<impl Read + Send + 'static>) -> std::io::Result<Pipe> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new().spawn(move || { let _ = tx.send(capped(pipe)); })?;
    Ok(rx)
}

/// Run one guard with Claude Code's input on stdin, in `cwd`, for at most its timeout.
fn run_guard(g: &Guard, input: &[u8], cwd: &Path, mode: GuardMode, until: Option<Instant>) -> GuardAnswer {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    if until.is_some_and(|limit| Instant::now() >= limit) {
        return mode.failure("a card guard timed out");
    }
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(&g.command)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .process_group(0);
    if matches!(mode, GuardMode::Card { .. }) || cwd.is_dir() {
        cmd.current_dir(cwd);
    }
    if matches!(mode, GuardMode::Card { writer: false }) {
        cmd.env_clear();
        for key in [
            "PATH", "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "LC_CTYPE", "TERM", "TMPDIR",
            "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME", "DENO_DIR",
            // Set in a spawned session's own hooks (Codex cards), never in the backend.
            "MUSTER_PARENT_SESSION_ID",
        ] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
    }
    cmd.env("CLAUDE_PROJECT_DIR", cwd);
    let Ok(mut child) = cmd.spawn() else {
        return mode.failure("could not start a card guard in its folder");
    };
    let pid = child.id() as i32;
    let (mut stdin, out, err) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let data = input.to_vec();
    let writer = std::thread::Builder::new().spawn(move || {
        if let Some(mut w) = stdin.take() { let _ = w.write_all(&data); }
    });
    let (Ok(_), Ok(stdout), Ok(stderr)) = (writer, read_pipe(out), read_pipe(err)) else {
        // SAFETY: this guard leads its own process group.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
        let _ = child.wait();
        return mode.failure("could not start a card guard I/O thread");
    };
    let deadline = Instant::now() + Duration::from_secs(g.timeout_s.clamp(1, MAX_TIMEOUT_S));
    let deadline = until.map_or(deadline, |limit| deadline.min(limit));
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            result => {
                // Past its timeout: the whole group goes, as Claude Code cancels a hook.
                // SAFETY: signalling the process group this guard leads.
                unsafe { libc::kill(-pid, libc::SIGKILL) };
                let _ = child.wait();
                return mode.failure(if result.is_err() {
                    "could not check whether a card guard finished"
                } else {
                    "a card guard timed out"
                });
            }
        }
    };
    // Its group too: a guard that left a child holding the pipes open can't hold this answer.
    // SAFETY: as above.
    unsafe { libc::kill(-pid, libc::SIGKILL) };
    let remaining = || deadline.saturating_duration_since(Instant::now());
    let (Ok(Ok((stdout, too_long))), Ok(Ok((stderr, _)))) =
        (stdout.recv_timeout(remaining()), stderr.recv_timeout(remaining()))
    else { return mode.failure("could not read a card guard's output") };
    if code == Some(0) && too_long {
        // Its decision is past what this reads: a human looks instead of guessing it was allow.
        return (Decision::Ask, Some("a guard's answer was too long to read".into()));
    }
    match mode {
        GuardMode::Hook(read_answer) => read_answer(code, &stdout, &stderr),
        GuardMode::Card { .. } if matches!(code, Some(0 | 2)) =>
            pre_tool_answer(code, &stdout, &stderr, "a guard changed this call, which Muster can't apply here"),
        GuardMode::Card { .. } => mode.failure("a card guard failed"),
    }
}

/// The first `MAX_OUTPUT` bytes of a guard's pipe, and whether it wrote more. The rest is read
/// and dropped: a guard that writes past the cap and then exits 2 must not die of a closed pipe
/// first, which would read as a guard error and let the call go on.
fn capped(r: Option<impl Read>) -> std::io::Result<(Vec<u8>, bool)> {
    let mut b = Vec::new();
    let mut r = r.ok_or_else(|| std::io::Error::other("missing guard pipe"))?;
    r.by_ref().take(MAX_OUTPUT as u64).read_to_end(&mut b)?;
    let more = std::io::copy(&mut r, &mut std::io::sink())? > 0;
    Ok((b, more))
}

/// What the guards refuse in card-writer's words. A guard that couldn't check them refuses them.
pub(crate) fn card_problems(config: &Config, tool: &str, fields: &Value) -> Vec<String> {
    check_card(config, tool, fields, true)
}

/// Direct calls carry the asking agent's fields, including only the patch for update_card.
pub(crate) fn mcp_card_problems(kind: crate::model::SessionKind, cwd: &Path, name: &str, args: &Value) -> Vec<String> {
    // The global backstop remains independent of whether the caller trusts client hooks.
    // A Codex override can add policy, never turn off a global check.
    let global = settings_file(std::env::var_os("MUSTER_ANTIGRAVITY_GUARDS"));
    let codex = std::env::var_os("MUSTER_CODEX_GUARDS")
        .filter(|_| kind == crate::model::SessionKind::Codex)
        .and_then(|v| settings_file(Some(v)));
    let mut guards = Vec::new();
    let global = global.filter(|(path, _)| codex.as_ref().is_none_or(|(other, _)| other != path));
    for (file, explicit) in codex.into_iter().chain(global) {
        let Some(commands) = mcp_guards(&file, explicit).filter(|cmds| guards.len() + cmds.len() <= MAX_GUARDS) else {
            tracing::warn!(path = %file.display(), "invalid, unreadable or over-limit MCP card guard settings");
            return vec![format!("Check card guard settings and the limit of {MAX_GUARDS} PreToolUse commands.")];
        };
        guards.extend(commands);
    }
    let config = Config { cwd: cwd.to_string_lossy().into_owned(), guards, ..Default::default() };
    check_card(&config, &format!("mcp__muster__{name}"), args, false)
}

/// Don't let a broken symlink, unreadable file or malformed command list silently disable checks.
fn mcp_guards(file: &Path, explicit: bool) -> Option<Vec<Guard>> {
    let settings = checked_settings(file, explicit)?;
    if validate_event(&settings, "PreToolUse")? > MAX_GUARDS {
        return None;
    }
    Some(from_claude_settings(&settings, "PreToolUse"))
}

fn checked_settings(file: &Path, explicit: bool) -> Option<Value> {
    if !explicit && file.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return Some(json!({}));
    }
    crate::paths::read_json(file)
}

/// Count command hooks before the best-effort loader applies its cap.
fn validate_event(settings: &Value, event: &str) -> Option<usize> {
    let Some(hooks) = settings.as_object()?.get("hooks") else { return Some(0) };
    let Some(groups) = hooks.as_object()?.get(event) else { return Some(0) };
    let mut count = 0;
    for group in groups.as_array()? {
        if group.get("matcher").is_some_and(|m| !m.is_string()) {
            return None;
        }
        for hook in group.get("hooks")?.as_array()? {
            if let Some(kind) = hook.as_object()?.get("type") && kind.as_str()? != "command" {
                continue;
            }
            count += 1;
            if hook.get("command")?.as_str()?.trim().is_empty() {
                return None;
            }
        }
    }
    Some(count)
}

fn check_card(config: &Config, tool: &str, fields: &Value, writer: bool) -> Vec<String> {
    let guards = config.matching(tool);
    if guards.is_empty() {
        return Vec::new();
    }
    let mut input = json!({"hook_event_name": "PreToolUse",
        "cwd": config.cwd, "permission_mode": "default", "tool_name": tool, "tool_input": fields});
    // Only the writer asks the owner's hook for its full wording checks.
    if writer {
        input["muster_card_writer"] = json!(true);
    }
    run_guards(guards, &serde_json::to_vec(&input).unwrap(), Path::new(&config.cwd), GuardMode::Card { writer }, None)
        .into_iter().filter_map(|(decision, reason)| (decision != Decision::Allow)
            .then(|| reason.unwrap_or_else(|| format!("card guard returned {decision:?}")).chars().take(MAX_REASON).collect())).collect()
}

pub fn run_guards(guards: Vec<&Guard>, input: &[u8], cwd: &Path, mode: GuardMode, until: Option<Instant>) -> Vec<GuardAnswer> {
    std::thread::scope(|s| {
        let runs: Vec<_> = guards.into_iter().map(|g| {
            std::thread::Builder::new().spawn_scoped(s, move || run_guard(g, input, cwd, mode, until))
        }).collect();
        runs.into_iter().map(|r| match r {
            Ok(thread) => thread.join().unwrap_or_else(|_| mode.failure("a card guard stopped unexpectedly")),
            Err(_) => mode.failure("could not start a card guard thread"),
        }).collect()
    })
}

pub fn read_config(file: impl AsRef<Path>) -> Option<Config> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW).open(file).ok()?;
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    let data = crate::paths::read_capped(f, MAX_CONFIG)?;
    let config: Config = serde_json::from_slice(&data).ok()?;
    (config.guards.len() <= MAX_GUARDS && config.stop.len() <= MAX_GUARDS).then_some(config)
}

/// Bound reads even for long sessions, and skip any partial first line.
pub fn transcript_tail(path: &Path) -> anyhow::Result<Vec<u8>> {
    use std::io::{Seek, SeekFrom};
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    anyhow::ensure!(metadata.is_file(), "expected a transcript file");
    let start = metadata.len().saturating_sub(MAX_STDIN as u64);
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    file.take(metadata.len() - start).read_to_end(&mut tail)?;
    if start != 0 {
        let first = tail.iter().position(|&b| b == b'\n').map_or(tail.len(), |i| i + 1);
        tail.drain(..first);
    }
    Ok(tail)
}

/// The time each row of a Stop guard's transcript carries. Guards use it to find when the turn
/// began, so every row has one: its own, else the last one seen, else the turn's first, else now.
pub struct RowTime(String);

impl RowTime {
    /// `times`: each row's own ([`utc`]), in order.
    pub fn new(times: impl IntoIterator<Item = Option<String>>) -> Self {
        // Milliseconds, as in Claude Code's own transcripts.
        Self(times.into_iter().flatten().next().unwrap_or_else(|| format!("{:.3}", jiff::Timestamp::now())))
    }

    /// Move on to the next row, with its own time.
    pub fn see(&mut self, time: Option<String>) {
        if let Some(time) = time {
            self.0 = time;
        }
    }
}

/// The time a CLI wrote, as RFC 3339 in UTC with as many decimals. Printed again, never copied:
/// jiff reads more forms than guards do (a leap second's `:60`, which it takes as `:59`). None for
/// anything that isn't a time, or is only a zero date.
pub fn utc(time: &Value) -> Option<String> {
    let text = time.as_str()?;
    let at = text.parse::<jiff::Timestamp>().ok().filter(|at| *at > jiff::Timestamp::UNIX_EPOCH)?;
    let decimals = text.split_once(['.', ',']).map_or(0, |(_, rest)| rest.bytes().take_while(u8::is_ascii_digit).count());
    Some(format!("{at:.decimals$}"))
}

pub fn message(out: &mut impl Write, role: &str, at: &RowTime, blocks: Vec<Value>) -> anyhow::Result<()> {
    if !blocks.is_empty() {
        serde_json::to_writer(
            &mut *out,
            &json!({"type": role, "timestamp": at.0, "message": {"role": role, "content": blocks}}),
        )?;
        out.write_all(b"\n")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
