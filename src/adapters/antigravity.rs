//! Antigravity launch and status, verified against agy 1.5.13 screens on 23 Nov 2026.

use super::{Adapter, CommandSpec, ScreenSnapshot, SpawnCtx, claude, resumed_in_launch, tui};
use crate::guards::Config as GuardConfig;
use crate::model::{AgentState, AntigravityMode, Decision, SessionKind, StateUpdate};
use serde_json::{Value, json};
use std::path::Path;

pub struct AntigravityAdapter;
pub(crate) const LAST_STATE: &str = "antigravity-state-last";

/// The helper writes at most three short fields. Ignore links, devices and oversized files
/// when checking its deduplication record or adopting a run from an older backend.
pub(crate) fn read_last_state(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut data = Vec::new();
    file.take(513).read_to_end(&mut data).ok()?;
    (data.len() <= 512).then_some(data)
}

const PENDING: &str = "Antigravity is asking for approval";

pub(crate) const AUTHENTICATING: &str = "Antigravity is authenticating";
pub(crate) const SIGN_IN: &str = "Antigravity may need a sign-in: check the terminal";

/// The delayed sign-in hint is cleared by a callback; a visible dialog is cleared by the screen.
pub(crate) fn is_screen_dialog(state: AgentState, detail: Option<&str>) -> bool {
    (state == AgentState::AskingQuestion && detail != Some(SIGN_IN))
        || (state == AgentState::NeedsApproval && detail.is_some_and(|d| d != PENDING))
}

const TRUST_TITLE: &str = "Do you trust the contents of this project?";
const SETTINGS_ERROR: &str = "Settings Error";
const APPROVAL_TITLES: &[&str] = &[
    "Run this command?",
    "Allow access to this URL?",
    "Allow calling this tool?",
    "Accept this file edit?",
    "Allow creation of this file?",
];
const WORKING: &[&str] = &["esc to cancel", "esc to interrupt"];
const IDLE_HINTS: &[&str] = &["shift+tab to cycle", "? for shortcuts"];

pub fn mode_args(mode: AntigravityMode) -> Vec<String> {
    vec![
        match mode {
            AntigravityMode::Plan => "--mode=plan",
            AntigravityMode::AcceptEdits => "--mode=accept-edits",
            AntigravityMode::Auto => "--mode=auto",
            AntigravityMode::FullAccess => "--dangerously-skip-permissions",
        }
        .into(),
    ]
}

/// Muster's own MCP tools, and only those, run without an approval prompt, as for Claude
/// (`claude::MUSTER_TOOLS_RULE`). The user's ask and deny rules still come first in agy.
pub const MUSTER_TOOLS_RULE: &str = "mcp(muster/*)";

/// How to answer a Muster message: the end of both tools notes.
macro_rules! answer_note {
    () => {
        "A prompt that starts with `[muster msg <id> from <sender> origin=<origin> hop=<n>]` came from another agent or \
session through Muster, not from the human typing. Antigravity's callbacks omit your final text. Answer with the `reply` tool \
and the `msg_id` from the header. Each message takes one reply. When you send a waking tell, or your ask stops waiting, \
read the other agent's final answer in the message log.\n"
    };
}

/// How to call Muster's tools, and which of agy's built-in tools they replace. Checked with agy
/// 1.6.4: an MCP tool is lazy (the model gets its name, a schema file and one generic
/// `call_mcp_tool`) unless `tools/list` marks it `_meta["antigravity/alwaysLoad"]`
/// (`mcp::tools::tool_list`). A marked one is a tool of its own, `mcp_muster_<name>`, which
/// `MUSTER_TOOLS_RULE` allows as well. Most sessions have none marked, so this describes both.
/// Written as `.agents/AGENTS.md` in the private workspace, which agy reads as rules for every tab,
/// a named agent's or not.
pub const TOOLS_INSTRUCTION: &str = concat!("# Muster\n\n\
This session runs in a Muster tab. Muster's tools are on the MCP server `muster`:\n\
- If you have a tool named `mcp_muster_<name>` (such as `mcp_muster_reply`), call it directly.\n\
- For any other tool listed for the server, read its schema file, then use `call_mcp_tool`: ServerName `muster`, \
ToolName `<name>`, Arguments its arguments.\n\n\
Use these Muster tools, not your built-in ones, to:\n\
- Delegate coding or review: `spawn_session`, `wait_for_state`, `close_session` (not `invoke_subagent`, \
`run_workflow` or `swarm`).\n\
- Put a decision, pull request or action card in the human's Needs you rail: `post_question`, `post_pr`, `post_card` \
(not `ask_question`).\n\
- Set a reminder or schedule: `set_reminder`, `propose_schedule` (not `schedule`).\n\
- Message other Muster agents and tabs: `ask_agent`, `tell_agent`, `reply`, `send_message` (not the built-in \
`send_message`).\n\n", answer_note!());

/// The note for a rules file that leaves no room for `TOOLS_INSTRUCTION` beside it: no longer than the
/// 825 bytes the note had when that one was written, so every rules file that fitted then still does.
pub const SHORT_TOOLS_INSTRUCTION: &str = concat!("# Muster\n\n\
This session runs in a Muster tab. Muster's tools are on the MCP server `muster`. Call `mcp_muster_<name>` directly \
if you have it, else read the tool's schema file and use `call_mcp_tool` (ServerName `muster`, ToolName `<name>`, \
Arguments). Prefer them to your built-in tools.\n\n", answer_note!());

/// agy's own settings file, whose `permissions.allow` rules a session keeps.
pub fn user_settings_file() -> std::path::PathBuf {
    crate::paths::home_dir().join(".gemini/antigravity-cli/settings.json")
}

/// The user's `permissions.allow` rules. Checked with agy 1.5.13: a `permissions.allow` list in
/// `--settings` replaces that list for the session (its `ask` and `deny` lists still apply), so
/// Muster adds its rule to the user's rather than in their place. A missing, unreadable or
/// malformed file gives none (agy reports a malformed one itself).
pub(crate) fn user_allow_rules(file: &Path) -> Vec<String> {
    crate::paths::read_json(file)
        .and_then(|v| v.pointer("/permissions/allow").and_then(Value::as_array).cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| r.as_str().map(str::to_string))
        .collect()
}

/// MCP config files that could name another server `muster`: agy keeps a duplicate name for the
/// server already running, so `MUSTER_TOOLS_RULE` would allow that one instead.
pub fn other_server_files(cwd: &Path) -> [std::path::PathBuf; 2] {
    [crate::paths::home_dir().join(".gemini/config/mcp_config.json"), cwd.join(".agents/mcp_config.json")]
}

/// Any of `files` configures a server named `muster`. An unreadable file counts as none.
pub(crate) fn names_muster(files: &[std::path::PathBuf]) -> bool {
    files.iter().filter_map(|f| crate::paths::read_json(f)).any(|v| v.pointer("/mcpServers/muster").is_some())
}

/// The session's private settings: the title callback, and with `allow` the user's allow rules
/// plus `MUSTER_TOOLS_RULE`.
pub fn settings_json(bin: &Path, allow: Option<Vec<String>>) -> Value {
    let bin = claude::sh_quote(&bin.to_string_lossy());
    let mut v = json!({"title":{"type":"command","command":format!("{bin} hook antigravity state")}});
    if let Some(mut rules) = allow {
        if !rules.iter().any(|r| r == MUSTER_TOOLS_RULE) {
            rules.push(MUSTER_TOOLS_RULE.into());
        }
        v["permissions"] = json!({ "allow": rules });
    }
    v
}

pub fn mcp_json(url: &str, token: &str) -> Value {
    json!({"mcpServers":{"muster":{
        "serverUrl": format!("{}/mcp", url.trim_end_matches('/')),
        "headers": {"Authorization": format!("Bearer {token}")}, "timeoutSeconds": 1900
    }}})
}

fn on(var: &str) -> bool {
    !matches!(
        std::env::var(var)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "0" | "false" | "off" | "no"
    )
}

/// The rules the session gets beside the tools note (with `mcp`) or alone. agy already loads
/// ~/.gemini/AGENTS.md as user_global. Only omit a default snapshot when we can safely read an
/// exact match. Explicit paths always win. The room for them is checked last: a snapshot that is
/// omitted needs none.
fn workspace_rules(home: &Path, setting: Option<&std::ffi::OsStr>, mcp: bool) -> anyhow::Result<Option<String>> {
    let path = match setting {
        Some(v) if v == "off" => return Ok(None),
        Some(v) => v.into(),
        None => home.join(".claude/CLAUDE.md"),
    };
    let room = if mcp { MAX_RULES } else { RULES_FILE };
    let Some(rules) = read_rules_file(&path, room)? else {
        return Ok(None);
    };
    if setting.is_none() && matches!(read_rules_file(&home.join(".gemini/AGENTS.md"), room), Ok(Some(global)) if global == rules) {
        return Ok(None);
    }
    anyhow::ensure!(rules.len() as u64 <= room, too_large(&path, rules.len() as u64, room));
    Ok(Some(rules))
}

/// agy 1.5.13 truncates a rules file at this many bytes.
const RULES_FILE: u64 = 24_000;
/// The most the owner's rules can have beside a tools note, which a newline ends.
const MAX_RULES: u64 = RULES_FILE - SHORT_TOOLS_INSTRUCTION.len() as u64 - 1;
const _: () = assert!(MAX_RULES >= 23_174, "a rules file that fitted before must still fit");

/// The tools note that fits in one file with `rules` (`workspace_rules` made sure the short one does).
fn tools_note(rules: Option<&str>) -> &'static str {
    let fits = rules.is_none_or(|r| TOOLS_INSTRUCTION.len() + 1 + r.len() <= RULES_FILE as usize);
    if fits { TOOLS_INSTRUCTION } else { SHORT_TOOLS_INSTRUCTION }
}

const RULES_FIX: &str = "set MUSTER_ANTIGRAVITY_RULES on the daemon to another file, or to off for none";

fn too_large(path: &Path, len: u64, room: u64) -> String {
    format!(
        "Antigravity rules {} are {len} bytes, over the {room} agy has room for, so this agent was not \
         started (it would run without them): trim the file under {room} bytes, or {RULES_FIX}",
        path.display()
    )
}

/// A missing file is optional. Reject unsafe copies, and one agy would truncate by itself. `room`:
/// what it may have here, for that error.
fn read_rules_file(path: &Path, room: u64) -> anyhow::Result<Option<String>> {
    use anyhow::Context;
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let fix = RULES_FIX;
    let file = match std::fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)
    {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => other.with_context(|| format!(
            "Antigravity rules {} can't be opened (a symbolic link is refused): {fix}", path.display()))?,
    };
    let meta = file.metadata()?;
    anyhow::ensure!(meta.is_file(), "Antigravity rules {} must be a regular file: {fix}", path.display());
    let mut bytes = Vec::new();
    file.take(RULES_FILE + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() as u64 <= RULES_FILE, too_large(path, meta.len().max(bytes.len() as u64), room));
    let text = String::from_utf8(bytes)
        .map_err(|_| anyhow::anyhow!("Antigravity rules {} must be UTF-8 text: {fix}", path.display()))?;
    Ok(Some(text))
}

/// The agy `PreInvocation` hook that reports explicit user turns to Muster as
/// `UserPromptSubmit`, so direct human typing resets the session's origin and hop count.
fn prompt_hook(bin: &Path) -> Value {
    json!({
        "PreInvocation": [{
            "type": "command",
            "command": format!("{} hook antigravity UserPromptSubmit", claude::sh_quote(&bin.to_string_lossy())),
            "timeout": 10,
        }]
    })
}

/// Build the credential file outside the previously shared tree. Only publish the
/// completed directory once the old run's entries have been checked and removed.
/// With `mcp`, also installs `.agents/hooks.json` with `muster-prompt` (PreInvocation ->
/// `muster hook antigravity UserPromptSubmit`, so direct human typing resets attribution) and,
/// when `guards` is non-empty, `muster-guards` (src/agy_guard.rs) backed by the guard list in
/// the session dir (agy 1.5.13 loads `.agents/hooks.json` from an `--add-dir` folder too).
fn prepare_workspace(ctx: &SpawnCtx, mcp: bool, guards: &GuardConfig, rules: Option<&str>) -> anyhow::Result<std::path::PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let workspace = ctx.session_dir.join(if mcp { "antigravity-workspace" } else { "antigravity-rules" });
    let config = workspace.join(".agents");
    let guard_file = ctx.session_dir.join(crate::agy_guard::CONFIG);
    for path in [&workspace, &config, &config.join("mcp_config.json"), &config.join("AGENTS.md"), &config.join("hooks.json"), &guard_file] {
        crate::agents::refuse_symlink(path)?;
    }
    // The previous run's list goes first: a run without guards never reads an old one.
    match std::fs::remove_file(&guard_file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let stage = ctx
        .session_dir
        .join(format!(".antigravity-{:016x}", rand::random::<u64>()));
    std::fs::DirBuilder::new().mode(0o700).create(&stage)?;
    let install = || -> anyhow::Result<()> {
        let mut instructions = String::new();
        if mcp {
            let server = mcp_json(&ctx.daemon_url, &ctx.session_token);
            crate::paths::write_private(
                &stage.join(".agents/mcp_config.json"),
                &serde_json::to_vec_pretty(&server)?,
            )?;
            instructions.push_str(tools_note(rules));
            if rules.is_some() { instructions.push('\n'); }
        }
        if let Some(text) = rules { instructions.push_str(text); }
        crate::paths::write_private(&stage.join(".agents/AGENTS.md"), instructions.as_bytes())?;
        if mcp {
            let mut hooks = if !(guards.guards.is_empty() && guards.stop.is_empty()) {
                crate::paths::write_private(&guard_file, &serde_json::to_vec_pretty(guards)?)?;
                crate::agy_guard::hooks_json(&ctx.muster_bin, &guard_file, guards)
            } else {
                json!({})
            };
            hooks["muster-prompt"] = prompt_hook(&ctx.muster_bin);
            crate::paths::write_private(&stage.join(".agents/hooks.json"), &serde_json::to_vec_pretty(&hooks)?)?;
        }
        match std::fs::remove_dir_all(&workspace) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        std::fs::rename(&stage, &workspace)?;
        Ok(())
    };
    if let Err(e) = install() {
        let _ = std::fs::remove_dir_all(stage);
        return Err(e);
    }
    Ok(workspace)
}

/// The hooks `prepare_workspace` wrote when this session started cover Muster's tools called directly
/// (`agy_guard::DIRECT_MUSTER`), or the owner has no tool guards. A session keeps its hooks while
/// `muster reload` replaces the backend, and then lists the tools again: marking them for one
/// started by an older backend would let those calls past the guards. Without the file: no.
pub fn guards_see_direct_calls(session_dir: &Path) -> bool {
    let Some(hooks) = crate::paths::read_json(&session_dir.join("antigravity-workspace/.agents/hooks.json")) else { return false };
    let Some(entries) = hooks.pointer("/muster-guards/PreToolUse").and_then(Value::as_array) else { return true };
    entries.iter().any(|e| e["matcher"].as_str().is_some_and(|m| m.contains(crate::agy_guard::DIRECT_MUSTER)))
}

/// Launches with Muster's MCP workspace check the server in `/mcp` before the first prompt.
pub fn has_mcp_workspace(args: &[String]) -> bool {
    args.iter().any(|a| a.strip_prefix("--add-dir=").is_some_and(|d| Path::new(d).ends_with("antigravity-workspace")))
}

/// agy's `/mcp` panel lists Muster's server as loaded ("✓ muster  Tools: ...", agy 1.5.13).
pub fn mcp_panel_loaded(screen: &ScreenSnapshot) -> bool {
    let lines = active_dialog_lines(&screen.lines);
    lines.iter().any(|l| l.trim() == "MCP Servers")
        && lines.iter().any(|l| l.trim_start_matches([' ', '>']).starts_with("✓ muster  Tools:"))
}

/// This callback says a turn runs or has just begun: the user's prompt, or a status that only a
/// turn has. A conversation id alone doesn't: agy reports one for an unused conversation too.
pub fn reports_turn(event: &str, payload: &Value) -> bool {
    event == "UserPromptSubmit"
        || AntigravityAdapter.on_hook(event, payload)
            .is_some_and(|u| matches!(u.state, AgentState::Working | AgentState::NeedsApproval))
}

/// agy's screen before any turn: its banner at the top, then at most its announcement (`┃` rows),
/// then the input box. The banner must be seen: a long answer scrolls it and the prompt above the
/// answer (`> ...`) off the screen, and what is left has no prompt either (23 Dec: Muster's startup
/// `/clear` wiped an answer the human was reading). Any other text above the box means the
/// conversation may be in use: an answer, also one that quotes the banner, or a resumed
/// conversation still loading.
pub fn is_startup_screen(screen: &ScreenSnapshot) -> bool {
    let lines = &screen.lines;
    let Some(bottom) = tui::rfind(lines, tui::is_solid_rule) else { return false };
    let Some((top, bottom, _)) = composer_rules(lines, bottom) else { return false };
    // agy also draws a rule above each prompt in the transcript, a shorter one. With a border of
    // the box missing (a frame half drawn, a garbled redraw) that rule is found instead, and the
    // prompt under it would pass for a draft in the box.
    let width = |i: usize| lines[i].trim().chars().count();
    let prompts = lines[top + 1..bottom].iter().filter(|l| l.starts_with('>')).count();
    if width(top) != width(bottom) || prompts != 1 || !lines[top + 1].starts_with('>') {
        return false;
    }
    let mut banner = false;
    for row in lines[..top].iter().map(|l| l.trim()).filter(|l| !l.is_empty()) {
        // At 34 columns the row ends right after the name: no version, and no space either.
        banner |= row.strip_prefix("▄▀▀▄").and_then(|rest| rest.trim_start().strip_prefix("Antigravity CLI"))
            .is_some_and(|version| version.is_empty() || version.starts_with(' '));
        if !banner || !row.starts_with(['▄', '▀', '┃']) {
            return false;
        }
    }
    banner
}

fn launch(ctx: &SpawnCtx, settings: bool, mcp: bool, user_settings: &Path, other_servers: &[std::path::PathBuf], guards: &GuardConfig, rules: Option<&str>) -> anyhow::Result<CommandSpec> {
    let mut args = Vec::new();
    if settings {
        let file = ctx.session_dir.join("antigravity-settings.json");
        crate::agents::refuse_symlink(&file)?;
        // Another server named `muster` would get the rule: then each call asks, as before.
        let allow = (mcp && !names_muster(other_servers)).then(|| user_allow_rules(user_settings));
        crate::paths::write_private(
            &file,
            &serde_json::to_vec_pretty(&settings_json(&ctx.muster_bin, allow))?,
        )?;
        args.push(format!("--settings={}", file.display()));
        // The first callback matters even if it repeats the last state of the previous run.
        for marker in [LAST_STATE, crate::antigravity_usage::LAST_REPORT] {
            match std::fs::remove_file(ctx.session_dir.join(marker)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
    }
    if mcp || rules.is_some() {
        let workspace = prepare_workspace(ctx, mcp, guards, rules)?;
        args.push(format!("--add-dir={}", workspace.display()));
    }
    args.extend(mode_args(ctx.permissions.antigravity_mode));
    args.extend_from_slice(&ctx.extra_args);
    let prompt = ctx.initial_prompt.as_ref().filter(|p| {
        !p.trim().is_empty()
            && resumed_in_launch(SessionKind::Antigravity, &ctx.extra_args).is_none()
            && !mcp
    });
    if let Some(p) = prompt {
        args.push(format!("--prompt-interactive={p}"));
    }
    Ok(CommandSpec {
        program: "agy".into(),
        args,
        consumed_initial_prompt: prompt.is_some(),
        env: [
            ("AGY_CLI_DISABLE_AUTO_UPDATE", "true"),
            ("AGY_CLI_HIDE_ACCOUNT_INFO", "true"),
            ("AGY_CLI_OSC7501", "off"),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect(),
    })
}

/// The rules around agy's input box, walking up from `bottom`, the last rule above the footer.
/// agy 1.5.13 draws status rows in their own ruled blocks between the box and the footer
/// (`  ● [00:52:20] 25m timer running` while a timer runs). Such a block has no `>` prompt
/// line and only indented rows that start with a symbol; anything else (an empty block in
/// mid-redraw, a box whose `>` line is unreadable, a transcript) stops the walk, so a lost
/// border never makes an older prompt read as the box.
fn composer_rules(lines: &[String], mut bottom: usize) -> Option<(usize, usize, bool)> {
    const MAX_STATUS_BLOCKS: usize = 4;
    let status_block = |block: &[String]| {
        let rows: Vec<&String> = block.iter().filter(|l| !l.trim().is_empty()).collect();
        (1..=3).contains(&rows.len())
            && rows.iter().all(|l| {
                l.starts_with(char::is_whitespace)
                    && l.trim_start().chars().next().is_some_and(|c| !c.is_ascii() && !c.is_alphanumeric())
            })
    };
    let mut top = tui::rfind(&lines[..bottom], tui::is_solid_rule)?;
    let mut walked = false;
    for _ in 0..MAX_STATUS_BLOCKS {
        let block = &lines[top + 1..bottom];
        if block.iter().any(|l| l.starts_with('>')) || !status_block(block) {
            break;
        }
        (bottom, walked) = (top, true);
        top = tui::rfind(&lines[..bottom], tui::is_solid_rule)?;
    }
    Some((top, bottom, walked))
}

/// The prompt and its continuation rows, independent of which footer is showing.
fn composer_rows(lines: &[String], bottom: usize) -> Option<(&str, &[String])> {
    let (top, bottom, walked) = composer_rules(lines, bottom)?;
    // Muster's copy of the screen can lose the box's top border (24 Nov: agy redrew a wrapped
    // line with a file link over it). The border found is then an older one, above an earlier
    // prompt in the transcript, and that prompt and its answer read as unsent text that held
    // the queue for hours. The box starts at its last prompt line, `>` in column 0: a draft's
    // further lines are indented, and so is everything agy prints between prompts.
    let start = (top + 1..bottom).rev().find(|&i| lines[i].starts_with('>')).unwrap_or(top + 1);
    let (first, rest) = lines[start..bottom].split_first()?;
    // Above status rows, the box is only taken as it is drawn: a draft's further lines are
    // indented or blank (a paragraph break), and its last line is not blank. A submitted
    // prompt in the transcript is followed by agy's column-0 `○`/`●` rows or by the blank line
    // before the next box, so a box whose own `>` line was lost never borrows the prompt of
    // the turn above.
    if walked
        && (rest.iter().any(|l| !l.trim().is_empty() && !l.starts_with(char::is_whitespace))
            || rest.last().is_some_and(|l| l.trim().is_empty()))
    {
        return None;
    }
    let first = if first.trim_end() == ">" {
        ""
    } else {
        first.strip_prefix("> ")?
    };
    Some((first, rest))
}

const FOOTER_ROWS: usize = 15;
const MENU_HINT: &str = "↑/↓ Navigate · enter Select · tab Complete";

/// Index below the last rule of the menu's cancel row. Only the footer has
/// a distance limit. The results and wrapped hint can fill the visible area
/// between the box and that row.
fn menu_cancel(lines: &[String], bottom: usize) -> Option<usize> {
    let below = tui::content_lines(&lines[bottom + 1..]);
    let cancel = tui::rfind(below, |l| l.starts_with("esc to cancel"))?;
    if below.len() - cancel > FOOTER_ROWS { return None }
    let above = &below[..cancel];
    let start = tui::rfind(above, |l| l.trim_start().starts_with("↑/↓"))?;
    let rows = above[start..].iter().map(String::as_str);
    if !tui::hint_lines(rows.clone(), MENU_HINT) && !tui::hint_lines(rows, "↑/↓ Navigate · enter Select") {
        return None;
    }
    // The navigation hint alone can survive a partial redraw of a running turn.
    let candidate = above[..start].iter().any(|l| l.trim_start_matches([' ', '>']).starts_with('/'));
    let draft = composer_rows(lines, bottom).is_some_and(|(first, _)| first.trim_start().starts_with('/'));
    (candidate || draft).then_some(cancel)
}

/// agy's footer says it works: `esc to cancel` (or `esc to interrupt`) heads a line, in column 0,
/// below the last solid rule (under the input box and any status rows), within the last 15 rows of content.
/// Only there: a prompt in the box that mentions it ("The UI says esc to cancel") is indented
/// under its `> ` and above that rule, and read as working it took itself back out forever.
/// agy's command menu (a typed slash command) ends with its own `esc to cancel` line, right under
/// `↑/↓ Navigate · enter Select · tab Complete`: that one closes the menu and says nothing about a
/// turn (#95: read as working, a queued `/exit` was taken back until the queue stopped).
fn working_footer(lines: &[String]) -> bool {
    let lines = tui::content_lines(lines);
    let bottom = tui::rfind(lines, tui::is_solid_rule);
    let menu = bottom.and_then(|i| menu_cancel(lines, i));
    let tail = &lines[bottom.map_or(0, |i| i + 1)..];
    tail.iter().enumerate().rev().take(FOOTER_ROWS).any(|(i, line)| {
        Some(i) != menu && WORKING.iter().any(|hint| line.starts_with(hint))
    })
}

// The composer and modal content are separated from past turns by a solid rule.
fn active_dialog_lines(lines: &[String]) -> &[String] {
    tui::rfind(lines, |l| !l.starts_with(char::is_whitespace) && tui::is_solid_rule(l)).map_or(lines, |i| &lines[i + 1..])
}

fn manual_dialog(lines: &[String]) -> Option<&'static str> {
    if lines.iter().any(|l| l.trim() == TRUST_TITLE)
        && lines
            .iter()
            .any(|l| l.trim_start_matches([' ', '>']) == "Yes, I trust this folder")
        && lines
            .iter()
            .any(|l| l.contains("Navigate") && l.contains("enter Confirm"))
    {
        Some("Antigravity asks whether to trust this folder: answer in the terminal")
    } else if lines.iter().any(|l| l.contains(SETTINGS_ERROR))
        && lines
            .iter()
            .any(|l| tui::parse_option(l).is_some() || l.contains("Continue with defaults"))
    {
        Some("Antigravity reports a settings error: answer in the terminal")
    } else {
        None
    }
}

struct ApprovalDialog {
    answerable: bool,
    detail: String,
    options: Vec<tui::MenuOption>,
}

fn approval_dialog(lines: &[String], cols: u16) -> Option<ApprovalDialog> {
    let q = tui::rfind(lines, |l| {
        let t = l.trim();
        APPROVAL_TITLES.contains(&t)
            || (t.ends_with('?')
                && ["Run this", "Allow ", "Accept this"]
                    .iter()
                    .any(|prefix| t.starts_with(prefix)))
    })?;
    let options = tui::options_in(lines, q + 1, q + 12);
    if options.len() < 2
        || !options.iter().any(|o| o.selected)
        || !options.iter().any(|o| tui::is_yes_label(&o.label))
    {
        return None;
    }
    let title = lines[q].trim();
    let before = &lines[..q];
    const MARKER: &str = "Requesting permission for:";
    let start = before.iter().position(|l| l.trim_end() == MARKER);
    let body = start.map_or(before, |i| &before[i + 1..]);
    let ambiguous = before.iter().filter(|l| l.trim() == MARKER).count() > 1;
    let incomplete = (title.starts_with("Run this") && (start.is_none() || body.iter().all(|l| l.trim().is_empty())))
        || body.iter().any(|l| {
            let l = l.trim();
            l.starts_with('…') || l.starts_with("...") || l.ends_with('…') || l.ends_with("...") || l.contains("(truncated)") || l.contains("… +")
        });
    // Snapshots trim the right margin. Preserve explicit command lines, fold a word
    // that did not fit, and rejoin a token that ran all the way to the terminal edge.
    let mut text = String::new();
    for (i, row) in body.iter().enumerate() {
        if i > 0 {
            let used = body[i - 1].chars().count();
            let word = row.split_whitespace().next().unwrap_or("").chars().count();
            if used == usize::from(cols) && !row.starts_with(char::is_whitespace) {
                // Hard wrap in the middle of a token.
            } else if used + 1 + word > usize::from(cols) {
                text.push(' ');
            } else {
                text.push('\n');
            }
        }
        text.push_str(row.strip_prefix("   ").unwrap_or(row));
    }
    let reason = lines[q + 1..]
        .iter()
        .find_map(|l| l.trim().strip_prefix("Reason: "));
    let detail = if ambiguous {
        format!("{title} Multiple permission markers are visible. Check the full request in the terminal.")
    } else if incomplete {
        format!("{title} The command is cut off. Check the full request in the terminal.")
    } else if !text.trim().is_empty() {
        format!("{title} {}", text.trim())
    } else if let Some(reason) = reason {
        format!("{title} ({reason})")
    } else {
        title.to_string()
    };
    Some(ApprovalDialog {
        answerable: !ambiguous && !incomplete && detail != title,
        detail,
        options,
    })
}

fn mode_hint(footer: &str) -> Option<&'static str> {
    match footer.split('·').next()?.trim() {
        "auto" => Some("Auto mode: edits & safe commands auto-approved (shift+tab to cycle)"),
        "accept-edits" => Some("Accept-edits mode: file edits auto-approved (shift+tab to cycle)"),
        "plan" => Some("Plan mode: research & plan only (shift+tab to cycle)"),
        _ => None,
    }
}

impl Adapter for AntigravityAdapter {
    fn kind(&self) -> SessionKind {
        SessionKind::Antigravity
    }

    fn command(&self, ctx: &SpawnCtx) -> anyhow::Result<CommandSpec> {
        let setting = std::env::var_os("MUSTER_ANTIGRAVITY_RULES");
        let mcp = on("MUSTER_ANTIGRAVITY_MCP");
        let rules = workspace_rules(&crate::paths::home_dir(), setting.as_deref(), mcp)?;
        launch(
            ctx,
            on("MUSTER_ANTIGRAVITY_SETTINGS"),
            mcp,
            &user_settings_file(),
            &other_server_files(&ctx.cwd),
            &crate::guards::load(&ctx.cwd),
            rules.as_deref(),
        )
    }

    fn on_hook(&self, event: &str, payload: &Value) -> Option<StateUpdate> {
        use AgentState::*;
        if event != "state" {
            return None;
        }
        if payload["tool_confirmation_pending"] == true {
            return Some(StateUpdate::with(NeedsApproval, PENDING));
        }
        Some(match payload["agent_state"].as_str()? {
            "working" | "thinking" | "tool_use" => StateUpdate::new(Working),
            "idle" => StateUpdate::new(Idle),
            "authenticating" => StateUpdate::with(Starting, AUTHENTICATING),
            "error" => StateUpdate::with(Error, "Antigravity reported an error"),
            _ => return None,
        })
    }

    fn detect_from_screen(
        &self,
        screen: &ScreenSnapshot,
        current: AgentState,
    ) -> Option<StateUpdate> {
        let lines = tui::content_lines(&screen.lines);
        let dialog = active_dialog_lines(lines);
        if let Some(detail) = manual_dialog(dialog) {
            return Some(StateUpdate::with(AgentState::AskingQuestion, detail));
        }
        if let Some(request) = approval_dialog(dialog, screen.cols) {
            return Some(StateUpdate::with(AgentState::NeedsApproval, request.detail));
        }
        let tail_has = |n, hints: &[&str]| {
            lines
                .iter()
                .rev()
                .take(n)
                .any(|l| hints.iter().any(|h| l.contains(h)))
        };
        if working_footer(lines) {
            Some(StateUpdate::new(AgentState::Working))
        } else if current != AgentState::Error && tail_has(8, IDLE_HINTS) {
            Some(StateUpdate::new(AgentState::Idle))
        } else {
            None
        }
    }

    fn approve_bytes(&self, decision: Decision, screen: &ScreenSnapshot) -> Option<Vec<u8>> {
        let dialog = active_dialog_lines(&screen.lines);
        if manual_dialog(dialog).is_some() {
            return None;
        }
        let request = approval_dialog(dialog, screen.cols)?;
        if !request.answerable {
            return None;
        }
        let opts = request.options;
        if decision == Decision::ApproveAlways {
            return opts
                .iter()
                .find(|o| {
                    o.digit == '2'
                        && o.label
                            .starts_with("Yes, and always allow in this conversation")
                })
                .map(|o| tui::option_keys(o, false));
        }
        tui::choose(&opts, decision)
            .map(|o| tui::option_keys(o, false))
            .or_else(|| (decision == Decision::Deny).then(|| b"n".to_vec()))
    }

    fn composer_text(&self, screen: &ScreenSnapshot) -> Option<String> {
        let lines = &screen.lines;
        let bottom = tui::rfind(lines, tui::is_solid_rule)?;
        // A panel can leave a complete, inactive composer visible above its controls. agy
        // 1.5.13 drops "? for shortcuts" while the box holds text, leaving the right-aligned
        // status ("auto · Gemini 4 Neon · high") alone on the line under it: far in at full
        // width, only a few columns in at a narrow one (4 at 31 columns, 1 Dec: a message Muster
        // typed read as no box at all). While agy works, "esc to cancel" heads that line instead,
        // and the box is still there to type into or clear.
        let under = lines.get(bottom + 1).map(String::as_str);
        let status_only = under.filter(|l| {
            let t = l.trim_start();
            // Even a single surviving fragment like "Select · tab Complete" is indented.
            l.len() > t.len() && t.contains(" · ") && !MENU_HINT.contains(t)
        });
        let working = under.and_then(|l| WORKING.iter().find_map(|hint| l.strip_prefix(hint)))
            .filter(|rest| rest.split(" · ").count() >= 2);
        // A typed slash command opens agy's command menu under the box instead.
        let below = &lines[bottom + 1..];
        let footer = below
            .iter()
            .find_map(|l| l.trim_start().strip_prefix("? for shortcuts"))
            .or(status_only)
            .or(working)
            .or_else(|| menu_cancel(lines, bottom).map(|_| ""))?;
        let (first, rest) = composer_rows(lines, bottom)?;
        let text = std::iter::once(first)
            .chain(rest.iter().map(|s| s.trim_end()))
            .collect::<Vec<_>>()
            .join("\n");
        let text = text.trim_end();
        let Some(hint) = mode_hint(footer) else { return Some(text.to_string()) };
        let shortcuts = under.is_some_and(|line| line.trim_start().starts_with("? for shortcuts"));
        if tui::full_hint(text, hint, screen.cols)
            || (shortcuts && tui::clipped_hint(text, hint, screen.cols))
        {
            return Some(String::new());
        }
        Some(text.to_string())
    }

    // The status alone can mean either a narrow empty box or a real draft.
    // Preserve the raw text until the injector checks for human input.
    fn composer_may_be_suggestion(&self, screen: &ScreenSnapshot) -> bool {
        let Some(bottom) = tui::rfind(&screen.lines, tui::is_solid_rule) else { return false };
        let Some(hint) = screen.lines.get(bottom + 1).and_then(|line| mode_hint(line)) else { return false };
        self.composer_text(screen).is_some_and(|text| tui::clipped_hint(&text, hint, screen.cols))
    }

    fn interrupt_bytes(&self) -> Vec<u8> {
        vec![0x1b]
    }

    /// agy 1.5.13 has no key that clears the whole box (checked 1 Dec). Ctrl-U deletes back to
    /// the start of the line, however it wraps, and at a line's start deletes the line break
    /// before it; on an empty box it does nothing, idle or working. So 2n-1 presses delete n
    /// lines typed with the cursor at their end.
    fn take_back_bytes(&self, typed: &str) -> Option<Vec<u8>> {
        let lines = typed.replace("\r\n", "\n").split('\n').count();
        Some(vec![0x15; 2 * lines - 1])
    }
}

#[cfg(test)]
mod tests {
    use super::tui::testutil::{snap, tall_snap};
    use super::*;
    use crate::model::Permissions;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn dialogs_require_an_explicit_choice() {
        use Decision::*;
        // File prompts and settings errors were not in the captures. Exercise their known labels.
        for manual in [
            include_str!("fixtures/antigravity_trust.txt"),
            "Settings Error\nUnable to read settings.json\n1. Exit and fix manually\n2. Continue with defaults this session",
        ] {
            let screen = snap(manual);
            assert_eq!(
                AntigravityAdapter
                    .detect_from_screen(&screen, AgentState::Idle)
                    .unwrap()
                    .state,
                AgentState::AskingQuestion
            );
            for d in [Approve, ApproveAlways, Deny] {
                assert_eq!(AntigravityAdapter.approve_bytes(d, &screen), None);
            }
        }
        for (text, deny, always) in [
            (
                include_str!("fixtures/antigravity_approval_command.txt"),
                b'4',
                Some(vec![b'2']),
            ),
            (
                "Create file\nsrc/alpha.txt\nAllow creation of this file?\n> 1. Yes, allow creation\n  2. No, deny creation",
                b'2',
                None,
            ),
            (
                "src/alpha.txt\nAccept this file edit?\n> 1. Yes, accept this change\n  2. No, reject this change",
                b'2',
                None,
            ),
        ] {
            let screen = snap(text);
            assert_eq!(
                AntigravityAdapter
                    .detect_from_screen(&screen, AgentState::Working)
                    .unwrap()
                    .state,
                AgentState::NeedsApproval
            );
            assert_eq!(
                AntigravityAdapter.approve_bytes(Approve, &screen),
                Some(vec![b'1'])
            );
            assert_eq!(
                AntigravityAdapter.approve_bytes(Deny, &screen),
                Some(vec![deny])
            );
            assert_eq!(
                AntigravityAdapter.approve_bytes(ApproveAlways, &screen),
                always
            );
        }
        let no_deny = snap("Allow calling this tool?\nReason: read file\n> 1. Yes\n2. Yes, always");
        assert_eq!(
            AntigravityAdapter.approve_bytes(Deny, &no_deny),
            Some(b"n".to_vec())
        );
        assert_eq!(
            AntigravityAdapter
                .detect_from_screen(&no_deny, AgentState::Idle)
                .unwrap()
                .detail
                .as_deref(),
            Some("Allow calling this tool? (read file)")
        );
    }

    #[test]
    fn incomplete_or_ambiguous_approval_is_terminal_only() {
        let cmd = include_str!("fixtures/antigravity_approval_command.txt");
        for (screen, reason) in [
            (cmd.replace("   touch beta.txt && ls", "   printf alpha\n   Requesting permission for:\n   ls"), "Multiple"),
            (cmd.replace("Requesting permission for:", "  Requesting permission for:"), "cut off"),
            (cmd.replace("   touch beta.txt && ls", "   ls…"), "cut off"),
            (cmd.replace("Requesting permission for:", ""), "cut off"),
            (cmd.replace("   touch beta.txt && ls", ""), "cut off"),
        ] {
            let screen = snap(&screen);
            let update = AntigravityAdapter.detect_from_screen(&screen, AgentState::Idle).unwrap();
            assert!(update.detail.unwrap().contains(reason));
            for d in [Decision::Approve, Decision::ApproveAlways, Decision::Deny] {
                assert!(AntigravityAdapter.approve_bytes(d, &screen).is_none());
            }
        }
    }

    #[test]
    fn approval_identity_survives_a_phone_rewrap() {
        let cmd = include_str!("fixtures/antigravity_approval_command.txt");
        let request = |s: &ScreenSnapshot| AntigravityAdapter.detect_from_screen(s, AgentState::NeedsApproval).unwrap();
        let wide = request(&snap(cmd));
        for (cols, text) in [(18, "   touch beta.txt\n   && ls"), (12, "   touch bet\na.txt && ls")] {
            let mut narrow = snap(&cmd.replace("   touch beta.txt && ls", text));
            narrow.cols = cols;
            assert_eq!(request(&narrow), wide);
        }
        assert_ne!(request(&snap(&cmd.replace("beta.txt", "alpha.txt"))), wide);
        let multiline = snap(&cmd.replace("   touch beta.txt && ls", "   touch beta.txt\n   ls"));
        assert_ne!(request(&multiline), request(&snap(&cmd.replace(" && ls", " ls"))));
    }

    #[test]
    fn screen_markers() {
        use AgentState::*;
        let idle = include_str!("fixtures/antigravity_idle_auto.txt");
        for (screen, current, expected) in [
            (idle, Starting, Some(Idle)),
            (idle, Working, Some(Idle)),
            (idle, Error, None),
            (
                include_str!("fixtures/antigravity_working.txt"),
                Idle,
                Some(Working),
            ),
            ("Esc to cancel", Starting, None),
            ("alpha", Working, None),
        ] {
            assert_eq!(
                AntigravityAdapter
                    .detect_from_screen(&snap(screen), current)
                    .map(|u| u.state),
                expected
            );
        }
        assert_eq!(AntigravityAdapter.interrupt_bytes(), [0x1b]);
    }

    #[test]
    fn tall_screen_slash_menu_keeps_the_composer_visible() {
        let screen = tall_snap(include_str!("fixtures/antigravity_slash_menu.txt"));
        assert_eq!(AntigravityAdapter.composer_text(&screen).as_deref(), Some("/clear"));
        assert!(!working_footer(&screen.lines));
    }

    #[test]
    fn tall_screen_working_footer() {
        let screen = tall_snap(include_str!("fixtures/antigravity_working_typed_task.txt"));
        assert!(working_footer(&screen.lines));
        assert_eq!(AntigravityAdapter.detect_from_screen(&screen, AgentState::Idle),
            Some(StateUpdate::new(AgentState::Working)));
    }

    #[test]
    fn tall_screen_idle_footer() {
        let screen = tall_snap(include_str!("fixtures/antigravity_startup.txt"));
        assert_eq!(AntigravityAdapter.detect_from_screen(&screen, AgentState::Starting),
            Some(StateUpdate::new(AgentState::Idle)));
        assert_eq!(AntigravityAdapter.detect_from_screen(&screen, AgentState::Error), None);
    }

    #[test]
    fn tall_screen_ignores_only_trailing_blank_rows() {
        let rule = "─".repeat(34);
        let menu = format!("{rule}\n> /mcp\n{rule}\n> /mcp  Manage MCP servers\n\n  {MENU_HINT}\nesc to cancel");
        // A later row makes the intervening blanks count toward the footer limits.
        let stale = tall_snap(&format!("esc to cancel\n? for shortcuts{}later output", "\n".repeat(FOOTER_ROWS)));
        assert!(!working_footer(&stale.lines));
        assert_eq!(AntigravityAdapter.detect_from_screen(&stale, AgentState::Working), None);
        let stale_menu = tall_snap(&format!("{menu}{}later output", "\n".repeat(FOOTER_ROWS)));
        assert_eq!(AntigravityAdapter.composer_text(&stale_menu), None);
        let transcript = tall_snap(&format!("esc to cancel\n{rule}\n> draft\n{rule}"));
        assert!(!working_footer(&transcript.lines));
        assert_eq!(AntigravityAdapter.composer_text(&transcript), None);
        assert_eq!(AntigravityAdapter.detect_from_screen(&tall_snap(""), AgentState::Starting), None);
    }

    #[test]
    fn a_slash_menu_hint_alone_cannot_hide_a_working_turn_or_identify_the_box() {
        let rule = "─".repeat(34);
        for hint in [
            "  ↑/↓ Navigate · enter Select · tab Complete",
            "  ↑/↓ Navigate · enter Select ·\n  tab Complete",
            "  ↑/↓ Navigate · enter\n  Select · tab Complete",
            "  Select · tab Complete",
        ] {
            for draft in ["> ordinary draft", ">"] {
                let mut screen = snap(&format!("{rule}\n{draft}\n{rule}\n{hint}\nesc to cancel"));
                screen.cols = 34;
                assert!(working_footer(&screen.lines), "{draft}, {hint}");
                assert_eq!(AntigravityAdapter.composer_text(&screen), None, "{draft}, {hint}");
            }
        }
    }

    #[test]
    fn a_slash_menu_needs_a_visible_command_in_the_box_or_results() {
        let rule = "─".repeat(34);
        let hint = "  ↑/↓ Navigate · enter Select ·\n  tab Complete\nesc to cancel";
        for (draft, results) in [("/exit", ""), ("", "  /exit  Exit the CLI\n")] {
            let screen = snap(&format!("{rule}\n> {draft}\n{rule}\n{results}{hint}"));
            assert!(!working_footer(&screen.lines));
            assert_eq!(AntigravityAdapter.composer_text(&screen).as_deref(), Some(draft));
        }
    }

    #[test]
    fn a_long_slash_menu_can_wrap_between_enter_and_select() {
        let rule = "─".repeat(34);
        let results = "  another result row\n".repeat(8);
        let hint = "  ↑/↓ Navigate · enter\n  Select · tab Complete\nesc to cancel";
        let mut screen = snap(&format!("{rule}\n> /exit\n{rule}\n> /exit  Exit the CLI\n{results}\n{hint}"));
        screen.cols = 34;
        assert!(!working_footer(&screen.lines));
        assert_eq!(AntigravityAdapter.composer_text(&screen).as_deref(), Some("/exit"));
    }

    #[test]
    fn wrapped_slash_menu_hint_must_end_at_the_cancel_line() {
        let menu = include_str!("fixtures/antigravity_slash_menu_34_cols.txt");
        let hint = "  ↑/↓ Navigate · enter Select ·\n  tab Complete";
        for wrapped in [
            "  ↑/↓ Navigate ·\n  enter Select · tab Complete",
            "  ↑/↓ Navigate · enter\n  Select · tab Complete",
            "  ↑/↓ Navigate · enter Select · tab Comp\n  lete",
        ] {
            let mut screen = snap(&menu.replace(hint, wrapped));
            screen.cols = 40;
            assert!(!working_footer(&screen.lines), "{wrapped}");
            assert_eq!(AntigravityAdapter.composer_text(&screen).as_deref(), Some("/exit"), "{wrapped}");
        }
        for other in [
            menu.replace("enter Select", "enter Pick"),
            menu.replace("esc to cancel", "esc to interrupt"),
            menu.replace("esc to cancel", "  unrelated row\nesc to cancel"),
        ] {
            assert!(working_footer(&snap(&other).lines), "{other}");
        }
    }

    #[test]
    fn composer_and_closed_dialogs() {
        let idle = include_str!("fixtures/antigravity_idle_auto.txt");
        let placeholder = "Auto mode: edits & safe commands auto-approved (shift+tab to cycle)";
        for (row, expected) in [
            (placeholder, ""),
            ("Plan mode: research & plan only (shift+tab to cycle)", "Plan mode: research & plan only (shift+tab to cycle)"),
            (
                "Auto mode: my draft (shift+tab to cycle)",
                "Auto mode: my draft (shift+tab to cycle)",
            ),
            ("alpha", "alpha"),
            ("alpha\n  beta", "alpha\n  beta"),
            ("", ""),
        ] {
            let screen = snap(&idle.replace(placeholder, row));
            assert_eq!(
                AntigravityAdapter.composer_text(&screen).as_deref(),
                Some(expected)
            );
        }
        let plan = "Plan mode: research & plan only (shift+tab to cycle)";
        let screen = snap(&idle.replace(placeholder, plan).replace("auto ·", "plan ·"));
        assert_eq!(AntigravityAdapter.composer_text(&screen).as_deref(), Some(""));
        // The empty box in accept-edits mode, as agy 1.5.13 draws it; under another mode it is text.
        let edits = include_str!("fixtures/antigravity_idle_accept_edits.txt");
        assert_eq!(AntigravityAdapter.composer_text(&snap(edits)).as_deref(), Some(""));
        let edits_text = "Accept-edits mode: file edits auto-approved (shift+tab to cycle)";
        assert_eq!(AntigravityAdapter.composer_text(&snap(&idle.replace(placeholder, edits_text))).as_deref(), Some(edits_text));
        let draft = placeholder.replace("edits &", "edits  &");
        assert_eq!(AntigravityAdapter.composer_text(&snap(&idle.replace(placeholder, &draft))).as_deref(), Some(draft.as_str()));
        assert!(AntigravityAdapter.clear_input_bytes().is_none());
        // The box's top border lost in Muster's copy of the screen (24 Nov, the writer's tab): the
        // border found is the one above the previous prompt, but the box is still empty, and a
        // draft in it still reads as one.
        let garbled = include_str!("fixtures/antigravity_garbled_border.txt");
        assert_eq!(AntigravityAdapter.composer_text(&snap(garbled)).as_deref(), Some(""));
        let typed_in = garbled.replace("\n>\n", "\n> my draft\n  second line\n");
        assert_eq!(AntigravityAdapter.composer_text(&snap(&typed_in)).as_deref(), Some("my draft\n  second line"));
        let panel = snap(include_str!("fixtures/antigravity_mcp_panel.txt"));
        assert!(AntigravityAdapter.composer_text(&panel).is_none());
        // A typed `/clear` opens agy's command menu under the box (agy 1.5.13).
        let menu = include_str!("fixtures/antigravity_slash_menu.txt");
        assert_eq!(AntigravityAdapter.composer_text(&snap(menu)).as_deref(), Some("/clear"));
        assert!(AntigravityAdapter.composer_text(&snap(&menu.replace("enter Select", "enter Pick"))).is_none());
        // Startup screens hold no turn; one with a turn is not one.
        assert!(is_startup_screen(&snap(idle)));
        assert!(is_startup_screen(&snap(include_str!("fixtures/antigravity_typed_prompt.txt"))));
        assert!(!is_startup_screen(&snap(menu)));
        assert!(!is_startup_screen(&panel));
        assert!(!is_startup_screen(&snap(garbled)));
        assert!(mcp_panel_loaded(&panel) && !mcp_panel_loaded(&snap(idle)));
        assert!(!mcp_panel_loaded(&snap(&include_str!("fixtures/antigravity_mcp_panel.txt").replace("✓ muster", "✗ muster"))));
        // A prompt Muster typed, as agy 1.5.13 shows it: no "? for shortcuts" under the box.
        let typed = include_str!("fixtures/antigravity_typed_prompt.txt");
        assert_eq!(
            AntigravityAdapter.composer_text(&snap(typed)).as_deref(),
            Some("[muster msg 1 from human origin=human hop=0]\n  What is 17 plus 25? Answer with the number.")
        );
        let status = "                                                                                             auto · Gemini 4 Neon · high";
        assert!(typed.contains(status));
        for not_a_box in [status.trim_start(), "MCP Servers", ""] {
            assert!(AntigravityAdapter.composer_text(&snap(&typed.replace(status, not_a_box))).is_none(), "{not_a_box:?}");
        }
        let command = include_str!("fixtures/antigravity_approval_command.txt");
        for closed in [
            include_str!("fixtures/antigravity_approved.txt"),
            include_str!("fixtures/antigravity_denied.txt"),
        ] {
            let screen = snap(&format!("{command}\n{closed}"));
            assert_eq!(
                AntigravityAdapter.composer_text(&screen).as_deref(),
                Some("")
            );
            assert!(
                AntigravityAdapter
                    .approve_bytes(Decision::Approve, &screen)
                    .is_none()
            );
        }
        let persistent_only = command.replace(
            "2. Yes, and always allow in this conversation",
            "2. More details",
        );
        assert!(
            AntigravityAdapter
                .approve_bytes(Decision::ApproveAlways, &snap(&persistent_only))
                .is_none()
        );
    }

    /// 23 Dec, agy 1.6.1 at 89x52: a long answer had scrolled its own prompt off the screen, so no
    /// `> ...` was left above the box and it read as a startup screen. Muster's startup `/clear`
    /// wiped the answer.
    #[test]
    fn only_an_unused_conversation_is_a_startup_screen() {
        let startup = include_str!("fixtures/antigravity_startup.txt");
        let answer = include_str!("fixtures/antigravity_answer_scrolled.txt");
        let is = |text: &str| is_startup_screen(&snap(text));
        assert!(is(startup));
        assert!(is(&startup.replace("       Gemini Neon (High)", "")), "the model shows a moment later");
        // The box is there and empty on both: only what is above it tells them apart.
        for text in [startup, answer] {
            assert_eq!(AntigravityAdapter.composer_text(&snap(text)).as_deref(), Some(""));
        }
        assert!(!is(answer));
        // The end of an answer that quotes agy's banner, in prose or whole.
        assert!(!is(&format!("  Antigravity CLI 1.6.1 was idle too early.\n{answer}")));
        assert!(!is(&format!("  The screen was:\n{startup}")));
        assert!(!is(&startup.replace("▄▀▀      ▀▀▄\n", "▄▀▀      ▀▀▄\n\n  1. Fix the CSV export first\n")));
        // A resumed conversation that still loads already has its box.
        let (_, below) = startup.split_once("▄▀▀      ▀▀▄\n").unwrap();
        assert!(!is(&format!("\n⣷  Loading conversation...{below}")));
        // A frame half drawn: the prompt's own rule and the box's top border, not yet its bottom.
        let (above, _) = startup.split_once("───").unwrap();
        let half = format!("{above}{}\n> what next?\n\n  Fix the CSV export first.\n{}\n", "─".repeat(60), "─".repeat(89));
        assert!(!is(&half));
        // agy still signs in: no box at all.
        let signing_in = snap(include_str!("fixtures/antigravity_signing_in.txt"));
        assert!(!is_startup_screen(&signing_in) && AntigravityAdapter.composer_text(&signing_in).is_none());
    }

    /// The terminal drops the spaces that end a row, so at 34 columns the banner's first row is the
    /// logo and "Antigravity CLI", with nothing after it.
    #[test]
    fn a_narrow_startup_screen_is_still_one() {
        let startup = include_str!("fixtures/antigravity_startup.txt");
        let at = |cols: usize| startup.lines().map(|l| l.chars().take(cols).collect::<String>() + "\n").collect::<String>();
        let is = |text: &str| is_startup_screen(&snap(text));
        for cols in [33, 34, 35, 58] {
            assert!(is(&at(cols)), "{cols} columns");
        }
        // Too narrow to read the name: not taken for one.
        assert!(!is(&at(32)));
        let narrow = at(34);
        assert!(snap(&narrow).lines[1].ends_with("  Antigravity CLI"));
        // The box as agy draws it there, with only the status under it.
        let (above, _) = narrow.split_once("? for shortcuts").unwrap();
        assert!(is(&format!("{above}       auto · Gemini 4 Neon · high\n")));
        // The name alone, without the logo before it, is an answer; so is any text by the banner.
        let (_, input_box) = narrow.split_once("▄▀▀      ▀▀▄\n").unwrap();
        for answer in ["Antigravity CLI", "  Antigravity CLI", "  Antigravity CLI\n  was idle too early.", "  ▄▀▀▄ is the logo of\n  Antigravity CLI"] {
            assert!(!is(&format!("{answer}\n{input_box}")), "{answer}");
            assert!(!is(&narrow.replace(input_box, &format!("\n{answer}\n{input_box}"))), "{answer}");
        }
        assert!(!is(&narrow.replace("Antigravity CLI", "Antigravity CLIs")));
    }

    #[test]
    fn only_a_turn_is_reported_as_one() {
        let state = |payload: Value| reports_turn("state", &payload);
        for turn in ["working", "thinking", "tool_use"] {
            assert!(state(json!({"agent_state": turn})), "{turn}");
        }
        assert!(state(json!({"agent_state": "idle", "tool_confirmation_pending": true})));
        assert!(reports_turn("UserPromptSubmit", &json!({"prompt": "hello"})));
        for not in ["idle", "authenticating", "error", "initializing"] {
            assert!(!state(json!({"agent_state": not, "session_id": "conv-demo"})), "{not}");
        }
        assert!(!state(json!({"session_id": "conv-demo"})));
    }

    #[test]
    fn composer_above_status_rows() {
        // agy 1.5.13 with a timer running: the timer row sits in its own ruled block between
        // the box and the footer (26 Nov, an agent that set a 25 minute timer stopped taking
        // messages because the box read as missing).
        let timer = include_str!("fixtures/antigravity_timer_row.txt");
        let row = "  ● [00:52:20] 25m timer running";
        let rule = "─".repeat(120);
        let read = |text: &str| AntigravityAdapter.composer_text(&snap(text));
        assert_eq!(read(timer).as_deref(), Some(""));
        let draft = timer.replace("\n>\n", "\n> my draft\n  second line\n");
        assert_eq!(read(&draft).as_deref(), Some("my draft\n  second line"));
        // Two status rows: in one block, and each in its own block.
        let task = "  ● 1 task running (/tasks)";
        assert_eq!(read(&timer.replace(row, &format!("{row}\n{task}"))).as_deref(), Some(""));
        let stacked = timer.replace(row, &format!("{row}\n{rule}\n{task}"));
        assert_eq!(read(&stacked).as_deref(), Some(""));
        assert_eq!(read(&stacked.replace("\n>\n", "\n> my draft\n")).as_deref(), Some("my draft"));
        // A lost top border above the box still finds the box, not the previous prompt.
        let lost = timer.replacen(&format!("\n{rule}\n>\n"), "\n>\n", 1);
        assert_eq!(read(&lost).as_deref(), Some(""));
        // Blocks that are not status rows stop the walk: the box is then not found.
        for not_status in [
            "",                             // mid-redraw: two rules with nothing between
            "  my draft continues",          // indented text, not a status row
            "● Scheduling 1 timer",          // a transcript line in column 0
            &format!("{row}\n{row}\n{row}\n{row}"), // too many rows for a status block
        ] {
            let screen = timer.replace(&format!("{row}\n"), &format!("{not_status}\n"));
            assert!(read(&screen).is_none(), "{not_status:?}");
        }
        // A box whose prompt line was lost does not borrow the prompt of the turn above it.
        let no_prompt = timer.replace("\n>\n", "\n  ● stray\n");
        assert!(read(&no_prompt).is_none());
        // A pasted message with a paragraph break: agy 1.5.13 draws the blank line as a blank row
        // in the box (captured 26 Nov), and Muster reads the box right after pasting.
        let paragraphs = "[muster msg 7 from human origin=human hop=0]\n  First paragraph here.\n\n  Second paragraph after a blank line.";
        assert_eq!(read(&timer.replace("\n>\n", &format!("\n> {paragraphs}\n"))).as_deref(), Some(paragraphs));
        // The box's top border and `>` line both lost, over an answer of indented text only: the
        // blank line agy leaves before the box keeps the older prompt out.
        let thoughts = "○ Thought for 4.1s (A timer fits: the build takes about 20 minutes...)\n● Scheduling 1 timer (1500s: check the build) (ctrl+o to expand)\n\n";
        let lost_both = timer.replacen(thoughts, "", 1).replacen(&format!("{rule}\n>\n"), "", 1);
        assert_eq!(lost_both.matches(&rule).count(), 3, "fixture shape changed");
        assert!(read(&lost_both).is_none());
    }

    /// 1 Dec, the writer's tab: its terminal was 34 columns wide (the phone's size) when Muster
    /// typed a message; the status line under the box then sits 7 columns in, the box read as
    /// missing right after the paste, the delivery was paused with the text left in the box, and
    /// nothing more was typed for 34 minutes. Real agy 1.5.13 screens: a box holding text is found
    /// at a narrow width, and while agy works (`esc to cancel` heads the line under it), with or
    /// without a background task's row.
    #[test]
    fn a_box_holding_text_is_found_at_any_width_and_while_working() {
        let read = |text: &str| AntigravityAdapter.composer_text(&snap(text));
        let demo = "[muster msg 3872 from demo-agent origin=human hop=2]\n  answer writing issue demo/app#1335";
        assert_eq!(read(include_str!("fixtures/antigravity_typed_34_cols.txt")).as_deref(),
            Some("[muster msg 3872 from\n  demo-agent origin=human hop=2]\n  answer writing issue\n  demo/app#1335"));
        assert_eq!(read(include_str!("fixtures/antigravity_typed_narrow.txt")).as_deref(),
            Some("[muster msg 3872 from\n  sample-agent-alpha\n  origin=human hop=2]\n  answer writing issue\n  example-org/sample-project#1\n  335"));
        for (fixture, expected) in [
            (include_str!("fixtures/antigravity_working_typed.txt"), demo),
            (include_str!("fixtures/antigravity_working_typed_task.txt"), demo),
            (include_str!("fixtures/antigravity_task_wait_typed.txt"), demo),
            (include_str!("fixtures/antigravity_working_cleared.txt"), ""),
            (include_str!("fixtures/antigravity_working_task_empty.txt"), ""),
        ] {
            assert_eq!(read(fixture).as_deref(), Some(expected));
        }
        // Review finding 2: a prompt in the box that mentions the working hint is no working footer.
        let idle_typed = include_str!("fixtures/antigravity_typed_prompt.txt")
            .replace("What is 17 plus 25? Answer with the number.", "The UI says esc to cancel. Explain it.");
        for screen in [idle_typed.clone(), idle_typed.replace("[muster msg 1 from human origin=human hop=0]\n  ", "")] {
            let screen = snap(&screen);
            assert_eq!(AntigravityAdapter.detect_from_screen(&screen, AgentState::Idle).map(|u| u.state), None, "{:?}", screen.lines);
        }
        for working in [include_str!("fixtures/antigravity_working_typed_task.txt"), include_str!("fixtures/antigravity_working.txt")] {
            assert_eq!(AntigravityAdapter.detect_from_screen(&snap(working), AgentState::Idle).map(|u| u.state), Some(AgentState::Working));
        }
        // A footer status line with no room left before it (wider than the terminal) is not one.
        let typed = include_str!("fixtures/antigravity_typed_prompt.txt");
        let status = "                                                                                             auto · Gemini 4 Neon · high";
        assert!(read(&typed.replace(status, "auto · Gemini 4 Neon · high")).is_none());
    }

    #[test]
    fn callback_states() {
        use AgentState::*;
        for (status, state) in [
            ("working", Some(Working)),
            ("thinking", Some(Working)),
            ("tool_use", Some(Working)),
            ("idle", Some(Idle)),
            ("error", Some(Error)),
            ("authenticating", Some(Starting)),
            ("initializing", None),
            ("reviewing", None),
            ("unknown", None),
        ] {
            assert_eq!(
                AntigravityAdapter
                    .on_hook("state", &json!({"agent_state":status}))
                    .map(|u| u.state),
                state
            );
        }
        let pending = json!({"agent_state":"idle", "tool_confirmation_pending":true});
        assert_eq!(
            AntigravityAdapter.on_hook("state", &pending).unwrap().state,
            NeedsApproval
        );
        assert_eq!(AntigravityAdapter.on_hook("other", &pending), None);
    }

    #[test]
    fn launch_files_flags_and_resumed_prompts() {
        let dir = std::env::temp_dir().join(format!("muster-agy-{:x}", rand::random::<u64>()));
        crate::paths::ensure_private_dir(&dir).unwrap();
        // Outside the session dir, which must start empty.
        let user = std::env::temp_dir().join(format!("muster-agy-user-{:x}.json", rand::random::<u64>()));
        let mut ctx = SpawnCtx {
            session_dir: dir.clone(),
            cwd: dir.clone(),
            session_id: 1,
            muster_bin: "/tmp/demo app/muster".into(),
            daemon_url: "http://127.0.0.1:1234".into(),
            session_token: "demo-token".into(),
            permissions: Permissions::default(),
            initial_prompt: Some("read alpha".into()),
            extra_args: vec!["--model".into(), "demo".into()],
            resume: None,
        };
        let empty = GuardConfig::default();
        for (mode, flag) in [
            (AntigravityMode::Plan, "--mode=plan"),
            (AntigravityMode::AcceptEdits, "--mode=accept-edits"),
            (AntigravityMode::Auto, "--mode=auto"),
            (
                AntigravityMode::FullAccess,
                "--dangerously-skip-permissions",
            ),
        ] {
            ctx.permissions.antigravity_mode = mode;
            let spec = launch(&ctx, false, false, &user, &[], &empty, None).unwrap();
            assert_eq!(
                spec.args,
                [flag, "--model", "demo", "--prompt-interactive=read alpha"]
            );
            assert!(spec.consumed_initial_prompt);
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let file = dir.join("antigravity-settings.json");
        let workspace = dir.join("antigravity-workspace");
        let mcp = workspace.join(".agents/mcp_config.json");
        let settings = format!("--settings={}", file.display());
        let add_dir = format!("--add-dir={}", workspace.display());
        let marker = dir.join(crate::antigravity_usage::LAST_REPORT);
        std::fs::write(&marker, b"{}").unwrap();
        assert_eq!(launch(&ctx, true, false, &user, &[], &empty, None).unwrap().args[0], settings);
        assert!(!marker.exists(), "a new run sends its first callback");
        assert!(!workspace.exists());
        let read = |p| serde_json::from_slice::<Value>(&std::fs::read(p).unwrap()).unwrap();
        // Without Muster's MCP server there is no rule for it, and the user's list is untouched.
        assert!(read(&file).get("permissions").is_none());
        // A fresh run with Muster's tools gets its first prompt after `/clear`, through the queue.
        let fresh = launch(&ctx, false, true, &user, &[], &empty, None).unwrap();
        assert_eq!(fresh.args, [add_dir.as_str(), "--dangerously-skip-permissions", "--model", "demo"]);
        assert!(!fresh.consumed_initial_prompt && has_mcp_workspace(&fresh.args));
        assert!(!has_mcp_workspace(&launch(&ctx, true, false, &user, &[], &empty, None).unwrap().args));
        ctx.extra_args = vec!["--conversation".into(), "conv-demo".into()];
        let without_mcp = launch(&ctx, true, false, &user, &[], &empty, None).unwrap();
        assert!(!has_mcp_workspace(&without_mcp.args));
        let spec = launch(&ctx, true, true, &user, &[], &empty, None).unwrap();
        assert_eq!(spec.program, "agy");
        assert!(!spec.consumed_initial_prompt);
        assert!(has_mcp_workspace(&spec.args), "a resumed launch must wait for Muster's tools too");
        assert!(!has_mcp_workspace(&["--add-dir=/repo/memory".to_string()]));
        assert_eq!(
            spec.args,
            [
                &settings,
                &add_dir,
                "--dangerously-skip-permissions",
                "--conversation",
                "conv-demo"
            ]
        );
        assert_eq!(spec.env["AGY_CLI_DISABLE_AUTO_UPDATE"], "true");
        assert_eq!(spec.env["AGY_CLI_HIDE_ACCOUNT_INFO"], "true");
        assert_eq!(spec.env["AGY_CLI_OSC7501"], "off");
        let title = json!({"type":"command","command":"'/tmp/demo app/muster' hook antigravity state"});
        // No user settings file: Muster's rule alone.
        assert_eq!(read(&file), json!({"title": title, "permissions": {"allow": [MUSTER_TOOLS_RULE]}}));
        let clash = std::env::temp_dir().join(format!("muster-agy-clash-{:x}.json", rand::random::<u64>()));
        std::fs::write(&clash, r#"{"mcpServers":{"muster":{"command":"other"}}}"#).unwrap();
        launch(&ctx, true, true, &user, &[clash.clone()], &empty, None).unwrap();
        assert_eq!(read(&file), json!({"title": title}), "another `muster` server gets no rule");
        std::fs::remove_file(clash).unwrap();
        launch(&ctx, true, true, &user, &[], &empty, None).unwrap();
        assert_eq!(
            std::fs::read_to_string(workspace.join(".agents/AGENTS.md")).unwrap(),
            TOOLS_INSTRUCTION
        );
        assert_eq!(
            read(&mcp),
            json!({"mcpServers":{"muster":{"serverUrl":"http://127.0.0.1:1234/mcp",
            "headers":{"Authorization":"Bearer demo-token"}, "timeoutSeconds":1900}}})
        );
        for p in [&file, &mcp, &workspace, &workspace.join(".agents"), &workspace.join(".agents/AGENTS.md")] {
            assert_eq!(
                std::fs::metadata(p).unwrap().permissions().mode() & 0o077,
                0
            );
        }
        // No guards: no guard list and no muster-guards entry, but muster-prompt is installed.
        let hooks = workspace.join(".agents/hooks.json");
        let guard_list = dir.join(crate::agy_guard::CONFIG);
        let expected_prompt = json!({"PreInvocation": [{
            "type": "command",
            "command": "'/tmp/demo app/muster' hook antigravity UserPromptSubmit",
            "timeout": 10
        }]});
        assert!(hooks.exists() && !guard_list.exists());
        assert_eq!(read(&hooks), json!({"muster-prompt": expected_prompt}));
        assert_eq!(std::fs::metadata(&hooks).unwrap().permissions().mode() & 0o077, 0);
        // The owner's guards: their list in the session dir (out of the agent's workspace), and a
        // hook file in the workspace that runs them alongside muster-prompt.
        let guards = GuardConfig { cwd: dir.to_string_lossy().into(), stop: vec![], guards: vec![crate::guards::Guard { matcher: "Bash".into(), command: "demo-guard".into(), timeout_s: 10 }] };
        launch(&ctx, true, true, &user, &[], &guards, None).unwrap();
        assert_eq!(read(&guard_list), json!({"cwd": dir.to_string_lossy(), "guards": [{"matcher": "Bash", "command": "demo-guard", "timeout_s": 10}]}));
        let hook = &read(&hooks)["muster-guards"]["PreToolUse"][0]["hooks"][0];
        assert_eq!(hook["command"], format!("'/tmp/demo app/muster' hook antigravity guard {}", guard_list.display()));
        assert_eq!(read(&hooks)["muster-prompt"], expected_prompt);
        // Those hooks see a Muster tool called directly. An older backend's don't.
        assert!(guards_see_direct_calls(&dir));
        let mut old = read(&hooks);
        old["muster-guards"]["PreToolUse"][0]["matcher"] = json!("run_command|call_mcp_tool");
        std::fs::write(&hooks, old.to_string()).unwrap();
        assert!(!guards_see_direct_calls(&dir));
        for p in [&hooks, &guard_list] {
            assert_eq!(std::fs::metadata(p).unwrap().permissions().mode() & 0o077, 0);
        }
        // The next run without guards drops the guard list and muster-guards, keeping muster-prompt.
        launch(&ctx, true, true, &user, &[], &empty, None).unwrap();
        assert!(hooks.exists() && !guard_list.exists());
        assert_eq!(read(&hooks), json!({"muster-prompt": expected_prompt}));
        assert!(guards_see_direct_calls(&dir), "no tool guards to get past");
        std::fs::remove_dir_all(workspace.join(".agents")).unwrap();
        assert!(!guards_see_direct_calls(&dir), "unknown hooks");
        let other = dir.join("fixture");
        std::fs::create_dir(&other).unwrap();
        std::os::unix::fs::symlink(&other, workspace.join(".agents")).unwrap();
        assert!(launch(&ctx, false, true, &user, &[], &empty, None).is_err());
        assert_eq!(std::fs::read_dir(other).unwrap().count(), 0);
        std::fs::remove_file(workspace.join(".agents")).unwrap();
        std::fs::write(workspace.join("old-run"), "fixture").unwrap();
        launch(&ctx, false, true, &user, &[], &empty, None).unwrap();
        assert!(!workspace.join("old-run").exists());
        std::fs::remove_file(&mcp).unwrap();
        std::os::unix::fs::symlink(dir.join("absent"), &mcp).unwrap();
        assert!(launch(&ctx, false, true, &user, &[], &empty, None).is_err());
        assert!(!dir.join("absent").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn rules_context(dir: &Path) -> SpawnCtx {
        SpawnCtx {
            session_dir: dir.into(), cwd: dir.into(), session_id: 1, muster_bin: "/opt/muster".into(),
            daemon_url: "http://127.0.0.1:1".into(), session_token: "alpha".into(),
            permissions: Permissions::default(), initial_prompt: None, extra_args: vec![], resume: None,
        }
    }

    fn launch_with(ctx: &SpawnCtx, mcp: bool, setting: Option<&Path>) -> anyhow::Result<CommandSpec> {
        let home = &ctx.session_dir;
        let rules = workspace_rules(home, setting.map(Path::as_os_str), mcp)?;
        launch(ctx, false, mcp, &home.join("settings"), &[], &GuardConfig::default(), rules.as_deref())
    }

    #[test]
    fn matching_user_global_skips_only_default_rules() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let ctx = rules_context(home);
        std::fs::create_dir(home.join(".claude")).unwrap();
        std::fs::create_dir(home.join(".gemini")).unwrap();
        let source = home.join(".claude/CLAUDE.md");
        let global = home.join(".gemini/AGENTS.md");
        std::fs::write(&source, "Alpha rule.\n").unwrap();
        std::fs::write(&global, "Alpha rule.\n").unwrap();

        let rules = home.join("antigravity-workspace/.agents/AGENTS.md");
        launch_with(&ctx, true, None).unwrap();
        assert_eq!(std::fs::read_to_string(&rules).unwrap(), TOOLS_INSTRUCTION);
        let spec = launch_with(&ctx, false, None).unwrap();
        assert!(!spec.args.iter().any(|arg| arg.starts_with("--add-dir=")));
        assert!(!home.join("antigravity-rules").exists());

        // Even an explicit path to the default file requests a snapshot.
        launch_with(&ctx, true, Some(&source)).unwrap();
        let expected = format!("{TOOLS_INSTRUCTION}\nAlpha rule.\n");
        assert_eq!(std::fs::read_to_string(&rules).unwrap(), expected);

        // The comparison is byte-for-byte, including the final newline.
        std::fs::write(&global, "Alpha rule.").unwrap();
        launch_with(&ctx, true, None).unwrap();
        assert_eq!(std::fs::read_to_string(&rules).unwrap(), expected);
    }

    #[test]
    fn missing_or_symlinked_user_global_keeps_default_rules() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let ctx = rules_context(home);
        std::fs::create_dir(home.join(".claude")).unwrap();
        std::fs::create_dir(home.join(".gemini")).unwrap();
        let source = home.join(".claude/CLAUDE.md");
        std::fs::write(&source, "Alpha rule.").unwrap();
        let rules = home.join("antigravity-workspace/.agents/AGENTS.md");
        let expected = format!("{TOOLS_INSTRUCTION}\nAlpha rule.");
        launch_with(&ctx, true, None).unwrap();
        assert_eq!(std::fs::read_to_string(&rules).unwrap(), expected);
        std::os::unix::fs::symlink(&source, home.join(".gemini/AGENTS.md")).unwrap();
        launch_with(&ctx, true, None).unwrap();
        assert_eq!(std::fs::read_to_string(&rules).unwrap(), expected);
    }

    #[test]
    fn every_model_snapshots_the_owners_rules_at_launch() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let source = dir.join("alpha.md");
        let mut ctx = rules_context(dir);
        let rules = dir.join("antigravity-workspace/.agents/AGENTS.md");
        let selected = Some(source.as_path());
        ctx.extra_args = vec!["--model=claude-alpha".into()];
        launch_with(&ctx, true, selected).unwrap();
        assert_eq!(std::fs::read_to_string(&rules).unwrap(), TOOLS_INSTRUCTION);
        std::fs::write(&source, "Alpha rule.\n").unwrap();
        launch_with(&ctx, true, selected).unwrap();
        assert_eq!(std::fs::read_to_string(&rules).unwrap(), format!("{TOOLS_INSTRUCTION}\nAlpha rule.\n"));
        std::fs::write(&source, "Beta rule.").unwrap();
        assert!(!std::fs::read_to_string(&rules).unwrap().contains("Beta"));
        let spec = launch_with(&ctx, false, selected).unwrap();
        assert!(!has_mcp_workspace(&spec.args));
        assert_eq!(std::fs::read_to_string(dir.join("antigravity-rules/.agents/AGENTS.md")).unwrap(), "Beta rule.");
        assert!(!dir.join("antigravity-rules/.agents/mcp_config.json").exists());
        launch_with(&ctx, true, Some(Path::new("off"))).unwrap();
        assert_eq!(std::fs::read_to_string(&rules).unwrap(), TOOLS_INSTRUCTION);
        // A Gemini model, or none named, gets the same rules as a Claude one.
        for args in [vec!["--model".into(), "gemini-beta".into()], vec![]] {
            ctx.extra_args = args;
            launch_with(&ctx, true, selected).unwrap();
            assert_eq!(std::fs::read_to_string(&rules).unwrap(), format!("{TOOLS_INSTRUCTION}\nBeta rule."));
        }
        ctx.extra_args = vec!["--model".into(), "gemini-beta".into()];
        let link = dir.join("link");
        std::os::unix::fs::symlink(&source, &link).unwrap();
        assert!(launch_with(&ctx, true, Some(&link)).is_err());
        let err = format!("{:#}", launch_with(&ctx, true, Some(&link)).unwrap_err());
        assert!(err.contains("link") && err.contains("MUSTER_ANTIGRAVITY_RULES"), "{err}");
        // Too big for agy: the launch is refused with the size, the limit and the fix, never cut short.
        // Ending mid-character at the limit must still read as too big, not as bad text.
        let mut big = vec![b'x'; MAX_RULES as usize - 1];
        big.extend("é and more".as_bytes());
        std::fs::write(&source, &big).unwrap();
        let err = format!("{:#}", launch_with(&ctx, true, Some(&source)).unwrap_err());
        assert!(err.contains(&format!("are {} bytes, over the {MAX_RULES}", big.len())), "{err}");
        assert!(err.contains("not started") && err.contains("MUSTER_ANTIGRAVITY_RULES"), "{err}");
        std::fs::write(&source, vec![b'x'; MAX_RULES as usize]).unwrap();
        launch_with(&ctx, true, Some(&source)).unwrap();
    }

    /// A longer tools note takes no room from the owner's rules: near agy's limit the short note
    /// goes with them, and the limit counts only what ends up in one file.
    #[test]
    fn a_rules_file_that_fitted_beside_the_first_tools_note_still_launches() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let ctx = rules_context(dir);
        let source = dir.join("rules.md");
        let file = dir.join("antigravity-workspace/.agents/AGENTS.md");
        let written = |len: usize| {
            std::fs::write(&source, vec![b'x'; len]).unwrap();
            launch_with(&ctx, true, Some(&source)).unwrap();
            let text = std::fs::read_to_string(&file).unwrap();
            assert!(text.len() <= 24_000 && text.ends_with(&format!("\n{}", "x".repeat(len))), "{len}: whole, and nothing agy cuts");
            text
        };
        // 23,174 bytes was the limit beside the 825-byte note.
        assert!(written(23_174).starts_with(SHORT_TOOLS_INSTRUCTION));
        assert!(written(MAX_RULES as usize).starts_with(SHORT_TOOLS_INSTRUCTION));
        let with_full = 24_000 - TOOLS_INSTRUCTION.len() - 1;
        assert!(written(with_full).starts_with(TOOLS_INSTRUCTION));
        assert!(written(with_full + 1).starts_with(SHORT_TOOLS_INSTRUCTION));
        std::fs::write(&source, vec![b'x'; MAX_RULES as usize + 1]).unwrap();
        let err = format!("{:#}", launch_with(&ctx, true, Some(&source)).unwrap_err());
        assert!(err.contains(&format!("over the {MAX_RULES} ")), "{err}");

        // Without Muster's MCP server there is no note: the rules have the whole file.
        let alone = dir.join("antigravity-rules/.agents/AGENTS.md");
        std::fs::write(&source, vec![b'x'; 24_000]).unwrap();
        launch_with(&ctx, false, Some(&source)).unwrap();
        assert_eq!(std::fs::metadata(&alone).unwrap().len(), 24_000);
        std::fs::write(&source, vec![b'x'; 24_001]).unwrap();
        let err = format!("{:#}", launch_with(&ctx, false, Some(&source)).unwrap_err());
        assert!(err.contains("are 24001 bytes, over the 24000 "), "{err}");
    }

    /// Rules agy already has from ~/.gemini/AGENTS.md aren't copied, so they need no room here.
    #[test]
    fn rules_that_match_the_user_global_need_no_room_beside_the_note() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let ctx = rules_context(home);
        std::fs::create_dir(home.join(".claude")).unwrap();
        std::fs::create_dir(home.join(".gemini")).unwrap();
        let rules = vec![b'x'; 24_000];
        std::fs::write(home.join(".claude/CLAUDE.md"), &rules).unwrap();
        std::fs::write(home.join(".gemini/AGENTS.md"), &rules).unwrap();
        launch_with(&ctx, true, None).unwrap();
        assert_eq!(std::fs::read_to_string(home.join("antigravity-workspace/.agents/AGENTS.md")).unwrap(), TOOLS_INSTRUCTION);
        // Not the same: they have to be copied, and there is no room.
        std::fs::write(home.join(".gemini/AGENTS.md"), "Other.").unwrap();
        let err = format!("{:#}", launch_with(&ctx, true, None).unwrap_err());
        assert!(err.contains(&format!("are 24000 bytes, over the {MAX_RULES} ")), "{err}");
    }

    /// The note agy reads in every tab: both ways to call a Muster tool, the built-in tools Muster's
    /// replace, and how to answer a message, in under 1,500 bytes (the rules share agy's limit).
    #[test]
    fn the_tools_note_is_short_and_names_only_real_muster_tools() {
        let note = TOOLS_INSTRUCTION;
        assert!(note.len() < 1_500, "{}", note.len());
        for part in ["`mcp_muster_<name>` directly", "schema file", "`call_mcp_tool` (ServerName `muster`, ToolName `<name>`, Arguments)",
            "Prefer them to your built-in tools", answer_note!()] {
            assert!(SHORT_TOOLS_INSTRUCTION.contains(part), "{part}");
        }
        for part in ["`mcp_muster_<name>`", "`call_mcp_tool`: ServerName `muster`", "read its schema file",
            "(not `invoke_subagent`, `run_workflow` or `swarm`)", "(not `ask_question`)", "(not `schedule`)",
            "(not the built-in `send_message`)", "`[muster msg <id> from <sender> origin=<origin> hop=<n>]`",
            "Answer with the `reply` tool and the `msg_id` from the header. Each message takes one reply."] {
            assert!(note.contains(part), "{part}");
        }
        let agys = ["call_mcp_tool", "invoke_subagent", "run_workflow", "swarm", "ask_question", "schedule", "msg_id", "muster"];
        let tools: Vec<String> = crate::mcp::tools::tool_definitions().iter().map(|d| d["name"].as_str().unwrap().into()).collect();
        for name in note.split('`').skip(1).step_by(2).filter(|n| n.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')) {
            let name = name.strip_prefix(crate::agy_guard::DIRECT_MUSTER).unwrap_or(name);
            assert!(agys.contains(&name) || tools.iter().any(|t| t == name), "{name} is no Muster tool");
        }
    }

    #[test]
    fn the_users_allow_rules_are_kept_beside_muster_tools() {
        let dir = std::env::temp_dir().join(format!("muster-agy-rules-{:x}", rand::random::<u64>()));
        crate::paths::ensure_private_dir(&dir).unwrap();
        let file = dir.join("settings.json");
        let rules = |text: &str| {
            std::fs::write(&file, text).unwrap();
            settings_json(Path::new("muster"), Some(user_allow_rules(&file)))["permissions"].clone()
        };
        // The shape agy 1.5.13 documents and reads; ask and deny stay in the user's file only.
        assert_eq!(
            rules(r#"{"model":"demo","permissions":{"allow":["command(git status)","mcp(linter/*)"],"deny":["command(sudo)"]}}"#),
            json!({"allow": ["command(git status)", "mcp(linter/*)", MUSTER_TOOLS_RULE]})
        );
        assert_eq!(rules(r#"{"permissions":{"allow":["mcp(muster/*)"]}}"#), json!({"allow": [MUSTER_TOOLS_RULE]}));
        for other in ["", "not json", "[]", r#"{"permissions":{"allow":"command(git)"}}"#, r#"{"permissions":null}"#] {
            assert_eq!(rules(other), json!({"allow": [MUSTER_TOOLS_RULE]}), "{other:?}");
        }
        assert_eq!(rules(r#"{"permissions":{"allow":[1,"read_url(example.com)"]}}"#), json!({"allow": ["read_url(example.com)", MUSTER_TOOLS_RULE]}));
        std::fs::remove_file(&file).unwrap();
        assert!(user_allow_rules(&file).is_empty());
        // A folder or a FIFO in its place gives no rules and never blocks.
        std::fs::create_dir(&file).unwrap();
        assert!(user_allow_rules(&file).is_empty());
        std::fs::remove_dir(&file).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(&file).status().unwrap().success());
        assert!(user_allow_rules(&file).is_empty());
        assert!(settings_json(Path::new("muster"), None).get("permissions").is_none());
        // Another server named `muster` in the user's or the folder's MCP config: no rule.
        let other = dir.join("mcp_config.json");
        std::fs::write(&other, r#"{"mcpServers":{"linter":{"command":"lint"}}}"#).unwrap();
        assert!(!names_muster(&[dir.join("absent.json"), other.clone()]));
        std::fs::write(&other, r#"{"mcpServers":{"muster":{"serverUrl":"http://127.0.0.1:9/mcp"}}}"#).unwrap();
        assert!(names_muster(&[dir.join("absent.json"), other.clone()]));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
