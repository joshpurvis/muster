//! Agent adapters: everything CLI-specific (how to launch, read hooks, read the screen,
//! submit prompts, approve, interrupt) lives behind this trait. The rest of the daemon is
//! agent-agnostic.

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::model::{AgentState, Decision, Permissions, SessionId, SessionKind, StateUpdate};

pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod shell;
pub mod tui;

/// Everything an adapter needs to build a launch command.
#[derive(Debug, Clone)]
pub struct SpawnCtx {
    pub session_id: SessionId,
    pub cwd: PathBuf,
    /// Absolute path of the running muster binary (for `muster hook ...` callbacks).
    pub muster_bin: PathBuf,
    /// e.g. "http://127.0.0.1:7433"
    pub daemon_url: String,
    /// Per-session secret. Authenticates hook callbacks and MCP calls as this session.
    pub session_token: String,
    /// Private per-session directory the adapter may write config files into.
    pub session_dir: PathBuf,
    /// Extra args the user supplied for this session (appended after adapter args).
    pub extra_args: Vec<String>,
    /// Optional initial prompt (adapters may pass it on the command line instead of injecting).
    pub initial_prompt: Option<String>,
    /// The channel's permission profile (chosen by the human), mapped to CLI flags.
    pub permissions: Permissions,
    /// Codex: the thread this run reopens (`codex resume … -- <id>`), chosen by the hub from
    /// what it saved (never from `extra_args`, which older backends must keep accepting).
    /// Claude resumes through its own `--resume` in `extra_args`; ignored there.
    pub resume: Option<String>,
}

/// Whether a launch's argv reopens a saved conversation, and which one if it names it:
/// `codex resume … -- <id>`, or Claude's `--resume <id>` / `-r <id>` / `--resume=<id>` (Some(None)
/// for a bare `--resume` picker or `--continue`). Read from the argv actually launched, so a
/// backend that recovers a run another backend started reads it the same way.
pub fn resumed_in_launch(kind: SessionKind, args: &[String]) -> Option<Option<String>> {
    match kind {
        SessionKind::Codex => (args.first().map(String::as_str) == Some(codex::RESUME)).then(|| {
            args.iter().position(|a| a == "--").and_then(|i| args.get(i + 1)).cloned()
        }),
        SessionKind::Claude => {
            let mut found = None;
            for (i, a) in args.iter().enumerate() {
                // After "--" comes the prompt, never an option (src/adapters/claude.rs).
                if a == "--" { break }
                let value = match a.as_str() {
                    "--resume" | "-r" => Some(args.get(i + 1).filter(|v| !v.starts_with('-')).cloned()),
                    "--continue" | "-c" => Some(None),
                    _ => a.strip_prefix("--resume=").or_else(|| a.strip_prefix("-r").filter(|v| !v.is_empty()))
                        .map(|v| Some(v.to_string())),
                };
                if value.is_some() { found = value; }
            }
            found
        }
        SessionKind::Antigravity => {
            let mut found = None;
            let mut args = args.iter();
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--conversation" => found = Some(args.next().cloned()),
                    "--continue" | "-c" => found = Some(None),
                    "--model" | "--effort" => { args.next(); }
                    _ => if let Some(id) = arg.strip_prefix("--conversation=") {
                        found = Some(Some(id.to_string()));
                    },
                }
            }
            found
        }
        SessionKind::Shell => None,
    }
}

/// The CLI said it has no conversation `id` (the evidence a failed resume needs before Muster
/// forgets it; any other failure keeps it). Claude Code (verified against 2.1.306): "No
/// conversation found with session ID: <id>". Codex (the message in codex-cli 0.164.0's binary,
/// printed when `codex resume <id>` finds no saved thread): "No saved session found with ID
/// <id>. Run `codex resume` without an ID to choose from existing sessions." With `id`, the
/// message must name that id.
///
/// `output` is terminal rows (`Hub::recent_output_text`): a narrow pane wraps the message, also
/// through the id, so it is matched with all whitespace removed.
pub fn says_conversation_missing(kind: SessionKind, output: &str, id: Option<&str>) -> bool {
    let phrase = match kind {
        SessionKind::Claude => "No conversation found",
        SessionKind::Codex => "No saved session found with ID",
        // No stale-id text known for agy 1.5.13; it warns and continues.
        SessionKind::Antigravity | SessionKind::Shell => return false,
    };
    let squeeze = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let (text, phrase) = (squeeze(output), squeeze(phrase));
    let Some(id) = id.map(squeeze) else { return text.contains(&phrase) };
    let id_char = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    text.match_indices(&phrase).any(|(at, _)| {
        let rest = text[at + phrase.len()..].trim_start_matches(['"', '\'', '`', ':']);
        rest.strip_prefix(id.as_str()).is_some_and(|after| !after.starts_with(id_char))
    })
}

/// How an allowed extra-arg flag takes its value.
#[derive(Clone, Copy, PartialEq)]
enum Val {
    /// No value.
    None,
    /// Exactly one (`--flag v`, `--flag=v`, `-fv`).
    One,
    /// An optional one (`--flag`, `--flag=v`, or `--flag v` when `v` doesn't start with `-`).
    Opt,
    /// One or more (`-i a.png b.png`).
    Many,
}

/// Extra args users may pass to agent CLIs. An allowlist: the channel's permission profile (set
/// by the human, applied as flags before the extra args) must stay what decides what an agent
/// may do, and the CLIs let a later flag win, so anything that could widen it (sandbox,
/// approval policy, allowed tools, extra dirs, settings, config profiles) is refused. Shells
/// take anything.
const CLAUDE_ARGS: &[(&str, Option<char>, Val)] = &[
    ("--model", None, Val::One),
    ("--effort", None, Val::One),
    ("--fallback-model", None, Val::One),
    ("--append-system-prompt", None, Val::One),
    ("--continue", Some('c'), Val::None),
    ("--resume", Some('r'), Val::Opt),
    ("--verbose", None, Val::None),
    ("--debug", Some('d'), Val::Opt),
];
const ANTIGRAVITY_ARGS: &[(&str, Option<char>, Val)] = &[
    ("--model", None, Val::One),
    ("--effort", None, Val::One),
    ("--continue", Some('c'), Val::None),
    ("--conversation", None, Val::One),
];
const CODEX_ARGS: &[(&str, Option<char>, Val)] = &[
    ("--model", Some('m'), Val::One),
    ("--config", Some('c'), Val::One),
    ("--image", Some('i'), Val::Many),
    ("--no-alt-screen", None, Val::None),
];
/// `codex -c key=value` keys that don't touch permissions.
const CODEX_CONFIG_KEYS: &[&str] = &[
    "model",
    "model_reasoning_effort",
    "model_reasoning_summary",
    "model_verbosity",
    "hide_agent_reasoning",
    "show_raw_agent_reasoning",
];

pub fn check_extra_args(kind: SessionKind, args: &[String]) -> anyhow::Result<()> {
    parse_extra_args(kind, args).map(|_| ())
}

/// The allowlisted flags in `args`, each as its long name with its values, exactly as
/// `check_extra_args` reads them (`--flag v`, `--flag=v`, `-fv`, `-f v`, and Codex's `-m=v`).
/// Shells: none.
pub fn parse_extra_args<'a>(kind: SessionKind, args: &'a [String]) -> anyhow::Result<Vec<(&'static str, Vec<&'a str>)>> {
    let table = match kind {
        SessionKind::Claude => CLAUDE_ARGS,
        SessionKind::Antigravity => ANTIGRAVITY_ARGS,
        SessionKind::Codex => CODEX_ARGS,
        SessionKind::Shell => return Ok(Vec::new()),
    };
    let mut out = Vec::new();
    let allowed = || {
        table
            .iter()
            .map(|(l, s, _)| s.map_or(l.to_string(), |c| format!("-{c}/{l}")))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let refuse = |a: &str| {
        anyhow::anyhow!(
            "{a} is not allowed as an agent argument (allowed: {}). Permissions come from the tab's permission profile",
            allowed()
        )
    };
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        i += 1;
        // Which flag, and a value attached to it (`--flag=v`, `-fv`).
        let (entry, attached) = if let Some(long) = a.strip_prefix("--") {
            let (name, v) = long.split_once('=').map_or((long, None), |(n, v)| (n, Some(v)));
            (table.iter().find(|(l, _, _)| l[2..] == *name), v)
        } else if let Some(short) = a.strip_prefix('-').filter(|s| !s.is_empty()) {
            let c = short.chars().next().unwrap();
            let rest = &short[c.len_utf8()..];
            let entry = table.iter().find(|(_, s, _)| *s == Some(c));
            // Codex takes one `=` right after a short flag as a separator: `-m=x` is `-m x`. Only
            // its model is read so here; `-c=key=value` stays refused (its key reads as empty).
            let value = match entry {
                Some((long, _, _)) if kind == SessionKind::Codex && *long == "--model" => rest.strip_prefix('=').unwrap_or(rest),
                _ => rest,
            };
            (entry, (!rest.is_empty()).then_some(value))
        } else {
            (None, None)
        };
        let Some(&(long, _, val)) = entry else {
            return Err(refuse(a));
        };
        let mut values: Vec<&str> = attached.into_iter().collect();
        match val {
            Val::None if !values.is_empty() => return Err(refuse(a)),
            Val::None => {}
            Val::One if values.is_empty() => {
                let v = args.get(i).ok_or_else(|| anyhow::anyhow!("{a} needs a value"))?;
                values.push(v);
                i += 1;
            }
            Val::One => {}
            Val::Opt | Val::Many => {
                while (values.is_empty() || val == Val::Many)
                    && let Some(v) = args.get(i).filter(|v| !v.starts_with('-'))
                {
                    values.push(v);
                    i += 1;
                    if val == Val::Opt {
                        break;
                    }
                }
            }
        }
        if kind == SessionKind::Codex && long == "--config" {
            for kv in &values {
                let key = kv.split_once('=').map_or(*kv, |(k, _)| k).trim();
                if !CODEX_CONFIG_KEYS.contains(&key) {
                    anyhow::bail!(
                        "-c {key} is not allowed as an agent argument (allowed keys: {}). Permissions come from the tab's permission profile",
                        CODEX_CONFIG_KEYS.join(", ")
                    );
                }
            }
        }
        if kind == SessionKind::Antigravity && values.iter().any(|v| v.is_empty() || v.starts_with('-')) {
            return Err(refuse(a));
        }
        out.push((long, values));
    }
    Ok(out)
}

/// The text Codex reads from the value of `-c key=value` for a setting that is a string: TOML
/// (quotes, escapes, a trailing `# comment`), else, as for a bare word, the value itself without
/// the quotes around it. None for any other TOML value (`5`, `true`): Codex refuses to start.
fn codex_config_text(value: &str) -> Option<String> {
    match toml::from_str::<toml::Table>(&format!("_x_ = {value}")) {
        Ok(table) => table.get("_x_").and_then(|v| v.as_str()).map(str::to_string),
        Err(_) => Some(value.trim().trim_matches(['"', '\'']).to_string()),
    }
}

/// The model and effort level `args` ask the CLI for (None: its own default), as the CLI reads
/// them: the last value of a repeated flag or `-c` key wins, and Codex's `--model` beats its
/// `-c model=` wherever each stands. Codex refuses to start with two `--model`/`-m` flags, also
/// two alike, so there no model ran and none is named (all seen with codex-cli 0.179.0). As
/// written, so an Antigravity slug that names a level (`gemini-4-neon-high`) stays the model and
/// gives no effort. Shells, and arguments the allowlist refuses (nothing starts with them), have
/// neither.
pub fn model_and_effort(kind: SessionKind, args: &[String]) -> (Option<String>, Option<String>) {
    let (mut model, mut config_model, mut effort) = (None, None, None);
    let mut model_flags = 0;
    for (long, values) in parse_extra_args(kind, args).unwrap_or_default() {
        let Some(&value) = values.first() else { continue };
        match long {
            "--model" => {
                model_flags += 1;
                model = Some(value.to_string());
            }
            "--effort" => effort = Some(value.to_string()),
            "--config" => {
                let Some((key, value)) = value.split_once('=') else { continue };
                match key.trim() {
                    "model" => config_model = codex_config_text(value),
                    "model_reasoning_effort" => effort = codex_config_text(value),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    if kind == SessionKind::Codex && model_flags > 1 {
        (model, config_model) = (None, None);
    }
    let set = |v: Option<String>| v.map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    (set(model).or_else(|| set(config_model)), set(effort))
}

#[derive(Debug, Clone)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    /// Added on top of the daemon's base session env.
    pub env: BTreeMap<String, String>,
    /// True if `initial_prompt` was consumed via args; otherwise the daemon injects it once ready.
    pub consumed_initial_prompt: bool,
}

pub use muster_terminal_core::ScreenSnapshot;

pub trait Adapter: Send + Sync {
    fn kind(&self) -> SessionKind;

    /// Launch command for a new session.
    fn command(&self, ctx: &SpawnCtx) -> anyhow::Result<CommandSpec>;

    /// Translate a hook callback (`muster hook <kind> <event>` with its JSON payload) into
    /// a state change. `None` means "no state change".
    fn on_hook(&self, event: &str, payload: &serde_json::Value) -> Option<StateUpdate>;

    /// Fallback detection from the rendered screen. Called after output settles and on a
    /// periodic tick. `None` means "keep current state".
    fn detect_from_screen(&self, screen: &ScreenSnapshot, current: AgentState) -> Option<StateUpdate>;

    /// Can a prompt be typed and submitted right now?
    fn is_ready(&self, state: AgentState) -> bool {
        matches!(state, AgentState::Idle)
    }

    /// Bytes that place `text` into the input box without submitting it.
    /// Default: bracketed paste, which keeps multi-line text intact.
    fn prompt_bytes(&self, text: &str) -> Vec<u8> {
        let mut out = b"\x1b[200~".to_vec();
        out.extend_from_slice(text.replace("\r\n", "\n").as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    }

    /// Bytes that submit the input box. Written separately after a short delay.
    fn submit_bytes(&self) -> Vec<u8> {
        b"\r".to_vec()
    }

    /// Bytes that answer a permission prompt currently on screen, or `None` if the screen
    /// doesn't show one this adapter understands.
    fn approve_bytes(&self, decision: Decision, screen: &ScreenSnapshot) -> Option<Vec<u8>>;

    /// Bytes that interrupt the current turn.
    fn interrupt_bytes(&self) -> Vec<u8>;

    /// Text currently typed into the agent's input box, if this adapter can read it from
    /// the screen. `Some("")` = input box visible and empty; `None` = unknown.
    /// Used by the injector to verify submission and to avoid leaving half-typed input.
    fn composer_text(&self, _screen: &ScreenSnapshot) -> Option<String> {
        None
    }

    /// Bytes that clear a non-empty input box without doing anything else, if known.
    /// Only sent when `composer_text` reported non-empty text.
    fn clear_input_bytes(&self) -> Option<Vec<u8>> {
        None
    }

    /// Bytes that delete `typed` from the input box and nothing else, when the box holds only
    /// `typed` with the cursor at its end (Muster just typed it into an empty box, and no key
    /// has reached the terminal since). Default: `clear_input_bytes`.
    fn take_back_bytes(&self, _typed: &str) -> Option<Vec<u8>> {
        self.clear_input_bytes()
    }

    /// The name of another conversation the terminal shows instead of the agent's own (Claude
    /// Code's subagent view), if any. Keys typed then reach that conversation, not the agent.
    fn other_view(&self, _screen: &ScreenSnapshot) -> Option<String> {
        None
    }

    /// The text `composer_text` read could be the agent's own dim suggestion rather than
    /// typed input (the screen carries no colours). Only a hint: the injector treats it as
    /// empty only if the human hasn't typed into the session since it went idle.
    fn composer_may_be_suggestion(&self, _screen: &ScreenSnapshot) -> bool {
        false
    }
}

pub fn adapter_for(kind: SessionKind) -> &'static dyn Adapter {
    match kind {
        SessionKind::Antigravity => &antigravity::AntigravityAdapter,
        SessionKind::Claude => &claude::ClaudeAdapter,
        SessionKind::Codex => &codex::CodexAdapter,
        SessionKind::Shell => &shell::ShellAdapter,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(kind: SessionKind, args: &[&str]) -> bool {
        check_extra_args(kind, &args.iter().map(|s| s.to_string()).collect::<Vec<_>>()).is_ok()
    }

    #[test]
    fn extra_args_cannot_change_permissions() {
        use SessionKind::*;
        for ok in [
            &["-m", "gpt-6-sol", "-c", "model_reasoning_effort=xhigh"][..],
            &["--model=gpt-6-sol", "-cmodel_reasoning_effort=high", "--config", "model_verbosity=low"],
            &["-mgpt-6-luna"],
            &["-i", "a.png", "b.png", "--no-alt-screen"],
        ] {
            assert!(check(Codex, ok), "{ok:?}");
        }
        for ok in [
            &["--model", "haiku"][..],
            &["--model=sonnet", "--effort", "high", "--fallback-model", "haiku"],
            &["-c"],
            &["-r", "abc123", "--verbose"],
            &["--resume"],
            &["-d", "--append-system-prompt", "be brief"],
        ] {
            assert!(check(Claude, ok), "{ok:?}");
        }
        for bad in [
            &["--sandbox", "danger-full-access"][..],
            &["-s", "read-only"],
            &["-sdanger-full-access"],
            &["--sandbox=danger-full-access"],
            &["--full-auto"],
            &["--approve-for-me"],
            &["--yolo"],
            &["--dangerously-bypass-approvals-and-sandbox"],
            &["--profile", "wide"],
            &["-pwide"],
            &["-a", "never"],
            &["--ask-for-approval", "never"],
            &["--add-dir", "/"],
            &["-c", "sandbox_workspace_write.network_access=true"],
            &["-csandbox_mode=danger-full-access"],
            &["--config=sandbox_mode=danger-full-access"],
            &["-c", "approval_policy=never"],
            &["-c", "approvals_reviewer=user"],
            &["-c", "profiles.loose.sandbox_mode=danger-full-access"],
            &["--model"],
            &["stray-positional"],
        ] {
            assert!(!check(Codex, bad), "{bad:?}");
        }
        for bad in [
            &["--permission-mode", "bypassPermissions"][..],
            &["--permission-mode=acceptEdits"],
            &["--permission-mode=auto"],
            &["--dangerously-skip-permissions"],
            &["--allowedTools", "Bash"],
            &["--allowed-tools", "Bash"],
            &["--add-dir", "/"],
            &["--settings", "/tmp/x.json"],
            &["--mcp-config", "x.json"],
            &["-cx"],
        ] {
            assert!(!check(Claude, bad), "{bad:?}");
        }
        assert!(check(Shell, &["--sandbox", "-c", "sandbox"]), "shells take anything");
        // Muster resumes a Codex thread outside the stored arguments: never a Codex flag there.
        for bad in [&["--resume", "t-1"][..], &["--resume=t-1"]] {
            assert!(!check(Codex, bad), "{bad:?}");
        }
    }

    #[test]
    fn model_and_effort_as_each_cli_reads_them() {
        use SessionKind::*;
        let cases: &[(SessionKind, &[&str], Option<&str>, Option<&str>)] = &[
            (Claude, &["--model", "opus", "--effort", "high", "--resume", "conv-1"], Some("opus"), Some("high")),
            (Claude, &["--model=sonnet", "--effort=max"], Some("sonnet"), Some("max")),
            (Claude, &["--fallback-model", "haiku", "--verbose"], None, None),
            (Claude, &["--append-system-prompt", "--model", "--effort", "low"], None, Some("low")),
            (Claude, &["--model", "opus", "--model", "haiku"], Some("haiku"), None),
            (Claude, &["--model", " "], None, None),
            (Codex, &["-m", "gpt-6-sol", "-c", "model_reasoning_effort=xhigh"], Some("gpt-6-sol"), Some("xhigh")),
            (Codex, &["-mgpt-6-luna", "-cmodel_reasoning_effort=low"], Some("gpt-6-luna"), Some("low")),
            (Codex, &["--model", "gpt-6-sol"], Some("gpt-6-sol"), None),
            (Codex, &["--model=gpt-6-sol", "--config=model_reasoning_effort=\"high\""], Some("gpt-6-sol"), Some("high")),
            (Codex, &["-c", "model=gpt-6-sol", "--config", "model_verbosity=low"], Some("gpt-6-sol"), None),
            (Codex, &["-c", "model = 'gpt-6-sol'", "-c", " model_reasoning_effort = \"high\" "], Some("gpt-6-sol"), Some("high")),
            (Codex, &["-c", "model_reasoning_effort=low", "-c", "model_reasoning_effort=high"], None, Some("high")),
            (Codex, &["-m", "flag", "-c", "model=config"], Some("flag"), None),
            (Codex, &["-c", "model=config", "-m", "flag"], Some("flag"), None),
            (Codex, &["-c", "model", "-c", "model_reasoning_summary=auto"], None, None),
            // Every spelling of the flag, each also over a config override on either side.
            (Codex, &["-m=gpt-6-sol"], Some("gpt-6-sol"), None),
            (Codex, &["-mgpt-6-sol"], Some("gpt-6-sol"), None),
            (Codex, &["-m", "gpt-6-sol"], Some("gpt-6-sol"), None),
            (Codex, &["-m=gpt-6-sol", "-c", "model=config"], Some("gpt-6-sol"), None),
            (Codex, &["-c", "model=config", "-m=gpt-6-sol"], Some("gpt-6-sol"), None),
            (Codex, &["-c", "model=config", "-mgpt-6-sol"], Some("gpt-6-sol"), None),
            (Codex, &["-c", "model=config", "-m", "gpt-6-sol"], Some("gpt-6-sol"), None),
            (Codex, &["-c", "model=config", "--model=gpt-6-sol"], Some("gpt-6-sol"), None),
            // One attached `=` is a separator; a separate argument is the value as it stands.
            (Codex, &["-m==foo"], Some("=foo"), None),
            (Codex, &["-m", "=foo"], Some("=foo"), None),
            // An empty attached value doesn't take the next argument.
            (Codex, &["-m=", "-c", "model=config"], Some("config"), None),
            // `-c=` stays refused, so nothing ran with these.
            (Codex, &["-c=model=gpt-6-sol"], None, None),
            (Codex, &["-m", "gpt-6-sol", "-c=model_reasoning_effort=high"], None, None),
            // `-c` values are TOML: comments, escapes, a literal `#`, literal strings.
            (Codex, &["-c", "model_reasoning_effort=\"high\" # for review"], None, Some("high")),
            (Codex, &["-c", "model='gpt-6-sol' # for review"], Some("gpt-6-sol"), None),
            (Codex, &["-c", "model_reasoning_effort=\"h\\u0069gh\""], None, Some("high")),
            (Codex, &["-c", "model=\"a\\\"b\\\\c\""], Some("a\"b\\c"), None),
            (Codex, &["-c", "model='h\\u0069gh'"], Some("h\\u0069gh"), None),
            (Codex, &["-c", "model=\"gpt#6\" # not this"], Some("gpt#6"), None),
            (Codex, &["-c", "model=a=b"], Some("a=b"), None),
            // Not TOML: plain text, as Codex falls back to.
            (Codex, &["-c", "model=gpt-6-sol # bare"], Some("gpt-6-sol # bare"), None),
            (Codex, &["-c", "model=\"gpt-6-sol"], Some("gpt-6-sol"), None),
            // TOML, but no string: Codex refuses to start.
            (Codex, &["-c", "model=5", "-c", "model_reasoning_effort=true"], None, None),
            // Codex also refuses two model flags, however each is spelled, and also two alike.
            (Codex, &["-m", "foo", "--model", "bar"], None, None),
            (Codex, &["--model=foo", "-m=bar"], None, None),
            (Codex, &["-mfoo", "-mfoo"], None, None),
            (Codex, &["-m", "foo", "-c", "model=config", "-m", "bar", "-c", "model_reasoning_effort=low"], None, Some("low")),
            // A repeated config key is no error: the last one wins.
            (Codex, &["-c", "model=foo", "-c", "model=\"bar\""], Some("bar"), None),
            (Codex, &["-m", "flag", "-c", "model=foo", "-c", "model=bar"], Some("flag"), None),
            (Antigravity, &["--model", "gemini-4-neon", "--effort", "high"], Some("gemini-4-neon"), Some("high")),
            (Antigravity, &["--model=gemini-4-neon-high", "--conversation", "c"], Some("gemini-4-neon-high"), None),
            (Shell, &["--model", "opus", "--effort", "high"], None, None),
            (Claude, &[], None, None),
            // Refused at start, so nothing ran with it.
            (Claude, &["--model", "opus", "--settings", "x.json"], None, None),
        ];
        for (kind, args, model, effort) in cases {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            let got = model_and_effort(*kind, &args);
            assert_eq!((got.0.as_deref(), got.1.as_deref()), (*model, *effort), "{kind:?} {args:?}");
        }
    }

    #[test]
    fn antigravity_extra_args_and_resume() {
        use SessionKind::Antigravity;
        for valid in [&["--model", "demo"][..], &["--effort", "high"], &["-c"], &["--continue"],
            &["--conversation", "abc"], &["--conversation=abc"]] {
            assert!(check(Antigravity, valid), "{valid:?}");
        }
        for invalid in [&["--mode", "auto"][..], &["--mode=plan"], &["--sandbox"], &["--dangerously-skip-permissions"],
            &["--settings", "x"], &["--add-dir", "/"], &["-p", "x"], &["-i", "x"], &["--agent", "x"],
            &["--model", "--dangerously-skip-permissions"]] {
            assert!(!check(Antigravity, invalid), "{invalid:?}");
        }
        let resume = |args: &[&str]| resumed_in_launch(Antigravity, &args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(resume(&["--continue", "--conversation=abc"]), Some(Some("abc".into())));
        assert_eq!(resume(&["--conversation", "abc", "-c"]), Some(None));
        assert_eq!(resume(&["--conversation", "abc"]), Some(Some("abc".into())));
        assert_eq!(resume(&["--prompt-interactive=--continue"]), None);
    }

    #[test]
    fn launches_say_which_conversation_they_reopen() {
        use SessionKind::*;
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(resumed_in_launch(Codex, &a(&["resume", "-c", "x=1", "--sandbox", "read-only", "--", "t-1", "go"])), Some(Some("t-1".into())));
        assert_eq!(resumed_in_launch(Codex, &a(&["-c", "x=1", "--", "resume"])), None, "a prompt, not the subcommand");
        assert_eq!(resumed_in_launch(Claude, &a(&["--settings", "s.json", "--resume", "c-1"])), Some(Some("c-1".into())));
        assert_eq!(resumed_in_launch(Claude, &a(&["--resume=c-2"])), Some(Some("c-2".into())));
        assert_eq!(resumed_in_launch(Claude, &a(&["-rc-3"])), Some(Some("c-3".into())));
        assert_eq!(resumed_in_launch(Claude, &a(&["--continue"])), Some(None));
        assert_eq!(resumed_in_launch(Claude, &a(&["--model", "opus"])), None);
        assert_eq!(resumed_in_launch(Shell, &a(&["--resume", "x"])), None);
        // The prompt after "--" is never read as an option.
        assert_eq!(resumed_in_launch(Claude, &a(&["--resume", "c-1", "--", "--continue"])), Some(Some("c-1".into())));
        assert_eq!(resumed_in_launch(Claude, &a(&["--model", "opus", "--", "-rc-2"])), None);
        let codex = "Error: No saved session found with ID t-1. Run `codex resume` without an ID to choose from existing sessions.";
        assert!(says_conversation_missing(Codex, codex, Some("t-1")));
        assert!(!says_conversation_missing(Codex, codex, Some("t-2")), "another thread's message");
        assert!(!says_conversation_missing(Codex, "Error: failed to open state db: database is locked", Some("t-1")));
        assert!(says_conversation_missing(Claude, "No conversation found with session ID: c-1", None));
        assert!(!says_conversation_missing(Claude, "Error: something else", None));
        assert!(!says_conversation_missing(Shell, codex, None));
    }

    #[test]
    fn a_missing_conversation_message_is_found_when_a_narrow_pane_wraps_it() {
        use SessionKind::*;
        let id = "019a2b3c-4d5e-7f60-8a9b-0c1d2e3f4a5b";
        let message = format!("Error: No saved session found with ID {id}. Run `codex resume` without an ID to choose from existing sessions.");
        // Terminal rows of a 17-column pane: the message wraps mid-word and through the id,
        // and rows keep their trailing padding.
        let chars: Vec<char> = message.chars().collect();
        let rows: Vec<String> = chars.chunks(17).map(|row| format!("{:<17}", row.iter().collect::<String>())).collect();
        let wrapped = format!("$ codex resume -- {id}\n{}\n$ ", rows.join("\n"));
        assert!(!rows.iter().any(|l| l.contains(id)), "the fixture wraps the id");
        assert!(says_conversation_missing(Codex, &wrapped, Some(id)));
        assert!(!says_conversation_missing(Codex, &wrapped, Some("019a2b3c")), "a prefix of the id isn't it");
        assert!(!says_conversation_missing(Codex, &wrapped, Some("019a2b3c-4d5e-7f60-8a9b-0c1d2e3f4a5c")));
        assert!(!says_conversation_missing(Codex, &format!("$ codex resume -- {id}\nError: database is locked"), Some(id)),
            "the id alone isn't the message");
        assert!(says_conversation_missing(Claude, "No conver\nsation found with session ID: c-1", None));
    }
}
