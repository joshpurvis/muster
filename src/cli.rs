//! Agent-facing CLI commands (`muster ls/read/send/wait/keys/...`, see docs/CLI.md). Everything
//! goes through `POST /api/rpc`. Daemon replies are read into small local structs (unknown
//! fields ignored, new ones defaulted) so the CLI doesn't depend on the daemon's model types.

use std::io::{IsTerminal, Read};
use std::time::{Duration, Instant};

use anyhow::Context;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::client;
use crate::paths::Discovery;

/// An error with a specific exit code (2: bad or ambiguous target, 124: timeout).
#[derive(Debug)]
pub struct Exit {
    pub code: u8,
    pub msg: String,
}

impl std::fmt::Display for Exit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for Exit {}

fn exit(code: u8, msg: impl Into<String>) -> anyhow::Error {
    Exit { code, msg: msg.into() }.into()
}

/// States `wait`/`send --wait` accept (`needs_human` is a group).
pub const STATES: [&str; 9] = [
    "starting",
    "working",
    "needs_approval",
    "asking_question",
    "idle",
    "error",
    "stuck",
    "exited",
    "needs_human",
];

/// What `wait` waits for by default: anything that isn't the agent busy or starting.
const SETTLED: [&str; 6] = ["idle", "needs_approval", "asking_question", "error", "stuck", "exited"];

/// The daemon caps one `session.wait` at an hour; longer waits are done in chunks.
const MAX_WAIT_CHUNK: Duration = Duration::from_secs(3600);

// ----- daemon snapshot -----

#[derive(Debug, Clone, Deserialize)]
pub struct Sess {
    pub id: u32,
    pub channel_id: i64,
    pub kind: String,
    #[serde(default)]
    pub name: String,
    pub state: String,
    #[serde(default)]
    pub state_detail: Option<String>,
    /// Unix ms.
    #[serde(default)]
    pub state_since: i64,
    #[serde(default)]
    pub queued: u32,
    /// The window the session is a tab in.
    #[serde(default)]
    pub window_id: Option<i64>,
    /// A named agent's closed tab, still running (`session.hide`).
    #[serde(default)]
    pub hidden: bool,
    /// The daemon's JSON as received (for `--json`).
    #[serde(skip)]
    pub raw: Value,
}

impl Sess {
    fn live(&self) -> bool {
        self.state != "exited"
    }
    fn is_agent(&self) -> bool {
        matches!(self.kind.as_str(), "claude" | "codex" | "antigravity")
    }
    fn from_value(v: Value) -> Option<Sess> {
        let mut s: Sess = serde_json::from_value(v.clone()).ok()?;
        s.raw = v;
        Some(s)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Chan {
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub window_id: Option<i64>,
    #[serde(default)]
    pub archived: bool,
}

/// Sessions and (non-archived) tabs, from `hello`.
#[derive(Debug, Default)]
pub struct Snapshot {
    pub sessions: Vec<Sess>,
    pub channels: Vec<Chan>,
}

impl Snapshot {
    pub fn from_hello(h: &Value) -> Snapshot {
        let arr = |k: &str| h[k].as_array().cloned().unwrap_or_default();
        let channels: Vec<Chan> = arr("channels")
            .into_iter()
            .filter_map(|v| serde_json::from_value::<Chan>(v).ok())
            .filter(|c| !c.archived)
            .collect();
        let sessions = arr("sessions").into_iter().filter_map(Sess::from_value).collect();
        Snapshot { sessions, channels }
    }

    fn fetch(d: &Discovery) -> anyhow::Result<Snapshot> {
        Ok(Snapshot::from_hello(&client::rpc(d, "hello", json!({}))?))
    }

    fn channel(&self, id: i64) -> Option<&Chan> {
        self.channels.iter().find(|c| c.id == id)
    }

    fn tab_name(&self, s: &Sess) -> &str {
        self.channel(s.channel_id).map_or("?", |c| c.name.as_str())
    }

    /// `tab/name` label.
    fn label(&self, s: &Sess) -> String {
        format!("{}/{}", self.tab_name(s), s.name)
    }

    /// Sessions in visible (non-archived) tabs.
    fn visible(&self) -> impl Iterator<Item = &Sess> {
        self.sessions.iter().filter(|s| self.channel(s.channel_id).is_some())
    }

    /// A session's window: its own (a tab is a session), else its tab's (older daemons).
    /// The session's window; a daemon without per-session windows: its channel's. A hidden
    /// agent tab is in none (its null is real, never filled in from the channel).
    fn window_of(&self, s: &Sess) -> Option<i64> {
        if s.hidden {
            return None;
        }
        s.window_id.or_else(|| self.channel(s.channel_id).and_then(|c| c.window_id))
    }

    /// A session's JSON with `channel_name` added, and `window_id` if the daemon had none.
    fn session_json(&self, s: &Sess) -> Value {
        let mut v = s.raw.clone();
        if let Some(o) = v.as_object_mut() {
            let ch = self.channel(s.channel_id);
            o.insert("channel_name".into(), json!(ch.map(|c| c.name.clone())));
            o.insert("window_id".into(), json!(self.window_of(s)));
        }
        crate::links::add(&mut v, crate::links::tab(s.id), &crate::links::tab_title(&s.name, &s.kind));
        v
    }
}

// ----- target resolution -----

fn eq_ci(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn prefix_ci(s: &str, p: &str) -> bool {
    s.to_lowercase().starts_with(&p.to_lowercase())
}

/// Resolve a target (docs/CLI.md "Targets") to a session. `env_session` is
/// `$MUSTER_SESSION_ID`, for `.`. Errors carry exit code 2.
pub fn resolve(snap: &Snapshot, target: &str, env_session: Option<&str>) -> anyhow::Result<Sess> {
    let target = target.trim();
    if target.is_empty() {
        return Err(exit(2, "empty target"));
    }
    if target == "." {
        let id = env_session
            .filter(|v| !v.is_empty())
            .ok_or_else(|| exit(2, "`.` means this session, but $MUSTER_SESSION_ID is not set (not inside a muster session)"))?;
        let id: u32 = id
            .trim()
            .parse()
            .map_err(|_| exit(2, format!("$MUSTER_SESSION_ID is not a session id: {id}")))?;
        return snap
            .visible()
            .find(|s| s.id == id)
            .cloned()
            .ok_or_else(|| exit(2, format!("no such session: {id} ($MUSTER_SESSION_ID)")));
    }
    // All digits is always an id, never a name or prefix.
    if let Ok(id) = target.parse::<u32>() {
        return snap
            .visible()
            .find(|s| s.id == id)
            .cloned()
            .ok_or_else(|| exit(2, format!("no such session: {id}")));
    }
    // `tab/name`, unless the whole string is exactly a session or tab name ("fix src/main.rs").
    let exact_whole = !exact_names(snap.visible(), target).is_empty()
        || snap.channels.iter().any(|c| eq_ci(&c.name, target));
    let found = match target.split_once('/') {
        Some((tab, name)) if !exact_whole => resolve_tab_name(snap, tab, name),
        _ => resolve_word(snap, target),
    };
    match found {
        Found::One(s) => Ok(s.clone()),
        Found::None(why) => Err(exit(2, why.unwrap_or_else(|| format!("no session matches \"{target}\"")))),
        Found::Many(c) => Err(exit(2, ambiguous(snap, target, &c))),
    }
}

enum Found<'a> {
    One(&'a Sess),
    /// Nothing matched; optionally why.
    None(Option<String>),
    Many(Vec<&'a Sess>),
}

fn one_or_many(mut v: Vec<&Sess>) -> Found<'_> {
    v.sort_by_key(|s| s.id);
    v.dedup_by_key(|s| s.id);
    match v.len() {
        0 => Found::None(None),
        1 => Found::One(v[0]),
        _ => Found::Many(v),
    }
}

/// Exact name matches: live ones win; exited ones count only when no live one matches.
fn exact_names<'a>(it: impl Iterator<Item = &'a Sess>, name: &str) -> Vec<&'a Sess> {
    let all: Vec<&Sess> = it.filter(|s| eq_ci(&s.name, name)).collect();
    let live: Vec<&Sess> = all.iter().copied().filter(|s| s.live()).collect();
    if live.is_empty() { all } else { live }
}

/// Tabs whose name matches exactly, else by prefix.
fn match_tabs<'a>(snap: &'a Snapshot, tab: &str) -> Vec<&'a Chan> {
    let exact: Vec<&Chan> = snap.channels.iter().filter(|c| eq_ci(&c.name, tab)).collect();
    if !exact.is_empty() {
        return exact;
    }
    snap.channels.iter().filter(|c| prefix_ci(&c.name, tab)).collect()
}

/// A tab's session: its only live agent, else its only live session.
fn tab_session<'a>(snap: &'a Snapshot, ch: &Chan) -> Found<'a> {
    let live: Vec<&Sess> = snap.sessions.iter().filter(|s| s.channel_id == ch.id && s.live()).collect();
    let agents: Vec<&Sess> = live.iter().copied().filter(|s| s.is_agent()).collect();
    if agents.len() == 1 {
        return Found::One(agents[0]);
    }
    if agents.len() > 1 {
        return Found::Many(agents);
    }
    match live.len() {
        0 => Found::None(Some(format!("tab \"{}\" has no live session", ch.name))),
        1 => Found::One(live[0]),
        _ => Found::Many(live),
    }
}

fn resolve_word<'a>(snap: &'a Snapshot, word: &str) -> Found<'a> {
    // 1. Exact session name.
    let exact = exact_names(snap.visible(), word);
    if !exact.is_empty() {
        return one_or_many(exact);
    }
    // 2. Exact tab name.
    let tabs: Vec<&Chan> = snap.channels.iter().filter(|c| eq_ci(&c.name, word)).collect();
    if tabs.len() == 1 {
        return tab_session(snap, tabs[0]);
    }
    if tabs.len() > 1 {
        return one_or_many(tabs.iter().flat_map(|c| tab_candidates(snap, c)).collect());
    }
    // 3. Unique prefix of a live session name or a tab name.
    let mut cands: Vec<&Sess> = snap.visible().filter(|s| s.live() && prefix_ci(&s.name, word)).collect();
    let mut tab_error = None;
    for c in snap.channels.iter().filter(|c| prefix_ci(&c.name, word)) {
        match tab_session(snap, c) {
            Found::One(s) => cands.push(s),
            Found::Many(v) => cands.extend(v),
            Found::None(why) => tab_error = why,
        }
    }
    match one_or_many(cands) {
        Found::None(_) => Found::None(tab_error),
        f => f,
    }
}

/// Candidates to list for an ambiguous tab: what `tab_session` would pick from.
fn tab_candidates<'a>(snap: &'a Snapshot, ch: &Chan) -> Vec<&'a Sess> {
    match tab_session(snap, ch) {
        Found::One(s) => vec![s],
        Found::Many(v) => v,
        Found::None(_) => Vec::new(),
    }
}

fn resolve_tab_name<'a>(snap: &'a Snapshot, tab: &str, name: &str) -> Found<'a> {
    let tabs = match_tabs(snap, tab);
    if tabs.is_empty() {
        return Found::None(Some(format!("no tab matches \"{tab}\"")));
    }
    let in_tabs = || snap.sessions.iter().filter(|s| tabs.iter().any(|c| c.id == s.channel_id));
    let exact = exact_names(in_tabs(), name);
    if !exact.is_empty() {
        return one_or_many(exact);
    }
    one_or_many(in_tabs().filter(|s| s.live() && prefix_ci(&s.name, name)).collect())
}

fn ambiguous(snap: &Snapshot, target: &str, cands: &[&Sess]) -> String {
    let rows: Vec<Vec<Cell>> = cands
        .iter()
        .map(|s| {
            vec![
                Cell::plain(s.id.to_string()),
                Cell::plain(snap.label(s)),
                Cell::plain(s.kind.clone()),
                Cell::plain(s.state.clone()),
            ]
        })
        .collect();
    let table = render_table(None, &rows, None, false);
    format!(
        "\"{target}\" is ambiguous ({} sessions); use an id or tab/name:\n{}",
        cands.len(),
        table.trim_end()
    )
}

/// Fetch the snapshot and resolve `target` in it.
fn target(d: &Discovery, target: &str) -> anyhow::Result<(Snapshot, Sess)> {
    let snap = Snapshot::fetch(d)?;
    let env = std::env::var("MUSTER_SESSION_ID").ok();
    let s = resolve(&snap, target, env.as_deref())?;
    Ok((snap, s))
}

// ----- output -----

pub struct Cell {
    text: String,
    /// SGR parameters, applied only when colour is on.
    color: Option<&'static str>,
}

impl Cell {
    fn plain(text: impl Into<String>) -> Cell {
        Cell {
            text: text.into(),
            color: None,
        }
    }
}

/// Aligned columns separated by two spaces; the last column isn't padded. With `width`, every
/// line is cut to that many characters (ending in `…`). Colour codes wrap only the text.
pub fn render_table(header: Option<&[&str]>, rows: &[Vec<Cell>], width: Option<usize>, color: bool) -> String {
    let head: Option<Vec<Cell>> = header.map(|h| h.iter().map(|t| Cell::plain(*t)).collect());
    let all: Vec<&Vec<Cell>> = head.iter().chain(rows.iter()).collect();
    let ncol = all.iter().map(|r| r.len()).max().unwrap_or(0);
    let mut widths = vec![0; ncol];
    for r in &all {
        for (i, c) in r.iter().enumerate() {
            widths[i] = widths[i].max(c.text.chars().count());
        }
    }
    let mut out = String::new();
    for r in &all {
        let mut line = String::new();
        let mut used = 0usize;
        for (i, c) in r.iter().enumerate() {
            let last = i + 1 == r.len();
            let mut text = c.text.clone();
            let mut pad = if last { 0 } else { widths[i] - text.chars().count() + 2 };
            if let Some(w) = width {
                let room = w.saturating_sub(used);
                let len = text.chars().count();
                if len > room || (len == room && !last) {
                    // Cut here and end the line.
                    text = if room == 0 {
                        String::new()
                    } else {
                        text.chars().take(room - 1).chain(std::iter::once('…')).collect()
                    };
                    pad = 0;
                } else {
                    pad = pad.min(room - len);
                }
            }
            used += text.chars().count() + pad;
            match c.color.filter(|_| color && !text.is_empty()) {
                Some(sgr) => line.push_str(&format!("\x1b[{sgr}m{text}\x1b[0m")),
                None => line.push_str(&text),
            }
            if width.is_some_and(|w| used >= w) {
                break;
            }
            line.extend(std::iter::repeat_n(' ', pad));
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// `45s`, `3m`, `1h20m`, `2d3h`.
pub fn format_duration(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => match (s / 60) % 60 {
            0 => format!("{}h", s / 3600),
            m => format!("{}h{m}m", s / 3600),
        },
        _ => match (s / 3600) % 24 {
            0 => format!("{}d", s / 86400),
            h => format!("{}d{h}h", s / 86400),
        },
    }
}

fn state_color(state: &str) -> Option<&'static str> {
    match state {
        "working" => Some("36"),
        "idle" => Some("32"),
        "needs_approval" | "asking_question" => Some("1;33"),
        "error" | "stuck" => Some("1;31"),
        "exited" => Some("2"),
        _ => None,
    }
}

fn use_color() -> bool {
    std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
}

/// Terminal width when stdout is a terminal.
fn term_width() -> Option<usize> {
    if !std::io::stdout().is_terminal() {
        return None;
    }
    // SAFETY: TIOCGWINSZ fills a winsize we own.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0 {
        return Some(ws.ws_col as usize);
    }
    std::env::var("COLUMNS").ok()?.trim().parse().ok()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `12  fix-auth/claude  idle  Bash: cargo test`
fn state_line(snap: &Snapshot, s: &Sess) -> String {
    let mut line = format!("{}  {}  {}", s.id, snap.label(s), s.state);
    if let Some(d) = s.state_detail.as_deref().filter(|d| !d.is_empty()) {
        line.push_str("  ");
        line.push_str(d);
    }
    line
}

/// `$MUSTER_SESSION_ID`: the session this command runs in. Sent as `from_session` by `send`,
/// `keys`, `ask` and `new`, so what an agent does through the CLI carries its provenance (and
/// for `send`/`ask` its MCP guards); see docs/CLI.md.
fn env_session() -> Option<u32> {
    std::env::var("MUSTER_SESSION_ID").ok().and_then(|v| v.trim().parse().ok())
}

/// `muster config <setting> [on|off]`: print the setting, or change it (src/agy_switch.rs).
pub fn config(d: &Discovery, setting: &str, value: Option<&str>) -> anyhow::Result<()> {
    if setting == "card-writer" {
        let r = match value {
            None => client::rpc(d, "card_writer.get", json!({}))?,
            Some(v) => client::rpc(d, "card_writer.set", json!({"writer": v, "from_session": env_session()}))?,
        };
        println!("card-writer {}", r["writer"].as_str().unwrap_or("off"));
        return Ok(());
    }
    anyhow::ensure!(value.is_none_or(|v| matches!(v, "on" | "off")), "expected on or off");
    anyhow::ensure!(setting == crate::agy_switch::SETTING, "unknown setting `{setting}` (expected antigravity-messaging)");
    let r = match value {
        None => client::rpc(d, "antigravity_messaging.get", json!({}))?,
        Some(v) => client::rpc(d, "antigravity_messaging.set", json!({"on": v == "on", "from_session": env_session()}))?,
    };
    println!("{setting} {}", if r["on"].as_bool().unwrap_or(false) { "on" } else { "off" });
    Ok(())
}

fn print_json(v: &Value) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

// ----- commands -----

#[derive(clap::Subcommand)]
pub enum PanelCmd {
    /// Show an app beside this session: markdown, image, chart, table, pr_decision, pr_overview, board, web_preview or custom. JSON data is passed with --data.
    Open {
        #[arg(long)] title: String,
        #[arg(long, default_value = "markdown")] app: String,
        #[arg(long)] data: Option<String>,
        #[arg(long, conflicts_with = "html_path")] html: Option<String>,
        #[arg(long)] html_path: Option<String>,
        #[arg(long)] csp: Option<String>,
        /// Custom apps: put the Muster Kit (styles, components, fonts, handshake) in front of the HTML.
        #[arg(long)] kit: bool,
        /// Prompt this session when the user closes the panel, even if it is idle (by default a
        /// close only rides along with the next panel prompt or wait).
        #[arg(long)] notify_on_close: bool,
    },
    /// Update input, HTML or title of a panel in this task.
    Update {
        panel_id: i64,
        #[arg(long)] title: Option<String>,
        #[arg(long)] data: Option<String>,
        /// Change part of the data instead of sending all of it: a JSON list of {path, value},
        /// e.g. '[{"path":"prs[number=226].status","value":"merged"}]'.
        #[arg(long, conflicts_with = "data")] set: Option<String>,
        #[arg(long, conflicts_with = "html_path")] html: Option<String>,
        #[arg(long)] html_path: Option<String>,
        /// Custom apps: switch the Muster Kit on (true) or off (false); the app reloads.
        #[arg(long)] kit: Option<bool>,
    },
    /// Close a panel in this task.
    Close { panel_id: i64 },
    /// List the task's open panels.
    List,
    /// Consume queued user events, or wait for them (0–1800 seconds).
    Wait {
        panel_id: Option<i64>,
        #[arg(long, default_value_t = 300)] timeout_seconds: u64,
    },
    /// Fetch an event a panel prompt showed only as a placeholder (too long for the prompt).
    Event { panel_id: i64, event_id: i64 },
}

pub fn panel(d: &Discovery, cmd: PanelCmd) -> anyhow::Result<()> {
    let session = env_session().context("panel commands must run inside a Muster session (MUSTER_SESSION_ID)")?;
    let parse = |s: Option<String>| -> anyhow::Result<Value> {
        s.map(|s| serde_json::from_str(&s).context("invalid JSON argument")).transpose().map(|v| v.unwrap_or(Value::Null))
    };
    let (method, mut args, timeout) = match cmd {
        PanelCmd::Open { title, app, data, html, html_path, csp, kit, notify_on_close } => ("panel.open",
            json!({"title":title,"app":app,"data":parse(data)?,"html":html,"html_path":html_path,"csp":parse(csp)?,"kit":kit.then_some(true),
                "notify_on_close":notify_on_close.then_some(true)}), 30),
        PanelCmd::Update { panel_id, title, data, set, html, html_path, kit } => ("panel.update",
            json!({"panel_id":panel_id,"title":title,"data":parse(data)?,"set":parse(set)?,"html":html,"html_path":html_path,"kit":kit}), 30),
        PanelCmd::Close { panel_id } => ("panel.close", json!({"panel_id":panel_id}), 30),
        PanelCmd::List => ("panel.list", json!({}), 30),
        PanelCmd::Wait { panel_id, timeout_seconds } => {
            anyhow::ensure!(timeout_seconds <= 1800, "timeout_seconds must be at most 1800");
            ("panel.wait", json!({"panel_id":panel_id,"timeout_seconds":timeout_seconds}), timeout_seconds + 10)
        },
        PanelCmd::Event { panel_id, event_id } => ("panel.fetch_event", json!({"panel_id":panel_id,"event_id":event_id}), 30),
    };
    args.as_object_mut().unwrap().retain(|_, v| !v.is_null());
    print_json(&client::rpc_with_timeout(d, method, json!({"from_session":session,"arguments":args}), Duration::from_secs(timeout))?)
}

#[derive(clap::Subcommand)]
pub enum NoteCmd {
    /// List notes: ID  REV  BYTES  OPEN  UPDATED  BY  TITLE  LINK.
    #[command(alias = "list")]
    Ls {
        #[arg(long)] json: bool,
    },
    /// Create a note; prints its id. TEXT words are joined by spaces; `-` reads stdin.
    New {
        #[arg(long)] title: Option<String>,
        text: Vec<String>,
    },
    /// Print a note's text (`--json`: the whole note, with its rev).
    Read {
        /// Note id, exact title, or a unique title prefix.
        note: String,
        #[arg(long)] json: bool,
    },
    /// Replace a note's text. `--rev` is the revision you read (`read --json`): refused when the
    /// note changed since. TEXT words are joined by spaces; none or `-` reads stdin.
    Write {
        note: String,
        #[arg(long)] rev: i64,
        text: Vec<String>,
    },
    /// Add text at the end of a note, on a new line (never conflicts). None or `-` reads stdin.
    Append {
        note: String,
        text: Vec<String>,
    },
    /// Rename a note.
    Rename { note: String, title: String },
    /// Show a note as a tab: in window N, else beside this session (inside a Muster session).
    Open {
        note: String,
        #[arg(long)] window: Option<i64>,
    },
    /// Close a note's tab (the note stays).
    Close { note: String },
    /// Delete a note for good. Refused from an agent's session: only the human deletes notes.
    Rm { note: String },
    /// "Allow triggers" on a note (off by default): only then can a schedule's note trigger
    /// fire on its changes. Without on/off, says whether it is on. Only you can switch it.
    Triggers {
        note: String,
        #[arg(value_parser = ["on", "off"])] state: Option<String>,
    },
}

#[derive(Deserialize)]
struct NoteRow {
    id: i64,
    title: String,
    rev: i64,
    bytes: u64,
    open: bool,
    updated_at: i64,
    updated_by: Value,
}

/// A note by id (all digits), exact title (case-insensitive), else unique title prefix.
fn note_target(d: &Discovery, t: &str) -> anyhow::Result<i64> {
    let rows: Vec<NoteRow> = serde_json::from_value(client::rpc(d, "note.list", json!({}))?)?;
    resolve_note(&rows, t)
}

fn resolve_note(rows: &[NoteRow], t: &str) -> anyhow::Result<i64> {
    if !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) {
        let id: i64 = t.parse().map_err(|_| exit(2, format!("no note {t}")))?;
        return rows.iter().find(|r| r.id == id).map(|r| r.id).ok_or_else(|| exit(2, format!("no note with id {id}")));
    }
    let lower = t.to_lowercase();
    let exact: Vec<&NoteRow> = rows.iter().filter(|r| r.title.to_lowercase() == lower).collect();
    let found = if exact.is_empty() { rows.iter().filter(|r| r.title.to_lowercase().starts_with(&lower)).collect() } else { exact };
    match found.as_slice() {
        [one] => Ok(one.id),
        [] => Err(exit(2, format!("no note matches {t:?} (see muster note ls)"))),
        many => Err(exit(2, format!("{t:?} matches several notes: {}",
            many.iter().map(|r| format!("{} {:?}", r.id, r.title)).collect::<Vec<_>>().join(", ")))),
    }
}

/// TEXT words joined by spaces; none or `-` reads stdin as it is.
fn note_text(words: &[String]) -> anyhow::Result<String> {
    if words.is_empty() || (words.len() == 1 && words[0] == "-") {
        let stdin = std::io::stdin();
        if stdin.is_terminal() {
            eprintln!("muster: reading the text from stdin (end with Ctrl-D)");
        }
        let mut s = String::new();
        stdin.lock().read_to_string(&mut s).context("reading stdin")?;
        return Ok(s);
    }
    Ok(words.join(" "))
}

fn note_by(v: &Value) -> String {
    match (v["kind"].as_str(), v["name"].as_str()) {
        (_, Some(name)) => name.to_string(),
        (Some("human"), _) => "human".into(),
        (kind, _) => kind.unwrap_or("?").to_string(),
    }
}

/// `[title](muster://note/ID)` for a note as the daemon returned it (src/links.rs).
fn note_mention(n: &Value, id: i64) -> String {
    crate::links::mention(n["title"].as_str().unwrap_or(""), &crate::links::note(id))
}

pub fn note(d: &Discovery, cmd: NoteCmd) -> anyhow::Result<()> {
    let from = env_session();
    match cmd {
        NoteCmd::Ls { json } => {
            let mut v = client::rpc(d, "note.list", json!({}))?;
            if json {
                for n in v.as_array_mut().into_iter().flatten() {
                    if let Some(id) = n["id"].as_i64() {
                        let title = n["title"].as_str().unwrap_or("").to_string();
                        crate::links::add(n, crate::links::note(id), &title);
                    }
                }
                return print_json(&v);
            }
            let rows: Vec<NoteRow> = serde_json::from_value(v)?;
            if rows.is_empty() {
                println!("no notes");
                return Ok(());
            }
            println!("{:<4} {:<5} {:<8} {:<5} {:<8} {:<20} TITLE  LINK", "ID", "REV", "BYTES", "OPEN", "UPDATED", "BY");
            for r in rows {
                println!("{:<4} {:<5} {:<8} {:<5} {:<8} {:<20} {}  {}", r.id, r.rev, r.bytes, if r.open { "yes" } else { "-" },
                    format_duration(now_ms() - r.updated_at), note_by(&r.updated_by), r.title, crate::links::note(r.id));
            }
            Ok(())
        }
        NoteCmd::New { title, text } => {
            let body = if text.is_empty() { String::new() } else { note_text(&text)? };
            let n = client::rpc(d, "note.create", json!({"title": title, "body": body, "from_session": from}))?;
            println!("{}", n["id"]);
            // The id alone on stdout, for scripts; the mention for whoever reads it.
            if let Some(id) = n["id"].as_i64() {
                eprintln!("link: {}", note_mention(&n, id));
            }
            Ok(())
        }
        NoteCmd::Read { note, json } => {
            let mut n = client::rpc(d, "note.get", json!({"id": note_target(d, &note)?}))?;
            if json {
                if let Some(id) = n["id"].as_i64() {
                    let title = n["title"].as_str().unwrap_or("").to_string();
                    crate::links::add(&mut n, crate::links::note(id), &title);
                }
                return print_json(&n);
            }
            print!("{}", n["body"].as_str().unwrap_or(""));
            Ok(())
        }
        NoteCmd::Write { note, rev, text } => {
            let id = note_target(d, &note)?;
            let n = client::rpc(d, "note.write", json!({"id": id, "body": note_text(&text)?, "base_rev": rev, "from_session": from}))?;
            println!("note {id}: rev {}: {}", n["rev"], note_mention(&n, id));
            Ok(())
        }
        NoteCmd::Append { note, text } => {
            let id = note_target(d, &note)?;
            let t = send_text(&text, || note_text(&[]).map_err(std::io::Error::other))?;
            let n = client::rpc(d, "note.append", json!({"id": id, "text": t, "from_session": from}))?;
            println!("note {id}: rev {}: {}", n["rev"], note_mention(&n, id));
            Ok(())
        }
        NoteCmd::Rename { note, title } => {
            let id = note_target(d, &note)?;
            client::rpc(d, "note.rename", json!({"id": id, "name": title}))?;
            Ok(())
        }
        NoteCmd::Open { note, window } => {
            let id = note_target(d, &note)?;
            anyhow::ensure!(window.is_some() || from.is_some(), "give --window N, or run inside a Muster session to show it beside that session");
            let n = client::rpc(d, "note.open", json!({"id": id, "window_id": window, "from_session": if window.is_none() { from } else { None }}))?;
            println!("note {id}: window {}: {}", n["window_id"], note_mention(&n, id));
            Ok(())
        }
        NoteCmd::Close { note } => {
            client::rpc(d, "note.close", json!({"id": note_target(d, &note)?}))?;
            Ok(())
        }
        NoteCmd::Rm { note } => {
            let id = note_target(d, &note)?;
            client::rpc(d, "note.delete", json!({"id": id, "from_session": from}))?;
            println!("deleted note {id}");
            Ok(())
        }
        NoteCmd::Triggers { note, state } => {
            let id = note_target(d, &note)?;
            let n = match state {
                Some(s) => client::rpc(d, "note.set_triggers", json!({"id": id, "on": s == "on", "from_session": from}))?,
                None => client::rpc(d, "note.get", json!({"id": id}))?,
            };
            println!("note {id}: triggers {}", if n["triggers"].as_bool() == Some(true) { "allowed" } else { "off" });
            Ok(())
        }
    }
}

/// `muster link KIND TARGET`: the Markdown link that mentions a note, panel, tab or agent to the
/// human (`[title](muster://note/91)`, src/links.rs); `--url`: the address alone. Read-only.
pub fn link(d: &Discovery, kind: &str, t: &str, url_only: bool) -> anyhow::Result<()> {
    let (link, title) = match kind {
        "note" => {
            let n = client::rpc(d, "note.get", json!({"id": note_target(d, t)?}))?;
            let id = n["id"].as_i64().context("note.get returned no id")?;
            (crate::links::note(id), n["title"].as_str().unwrap_or("").to_string())
        }
        "panel" => {
            let id: i64 = t.trim().parse().map_err(|_| exit(2, format!("a panel is named by its id, not {t:?}")))?;
            let h = client::rpc(d, "hello", json!({}))?;
            let p = h["panels"].as_array().and_then(|a| a.iter().find(|p| p["id"].as_i64() == Some(id)))
                .ok_or_else(|| exit(2, format!("no open panel with id {id}")))?;
            (crate::links::panel(id), p["title"].as_str().unwrap_or("").to_string())
        }
        "tab" => {
            let (_, s) = target(d, t)?;
            (crate::links::tab(s.id), crate::links::tab_title(&s.name, &s.kind))
        }
        _ => {
            let list = client::rpc(d, "agent.list", json!({}))?;
            let a = list.as_array().and_then(|l| l.iter().find(|a| a["name"].as_str().is_some_and(|n| eq_ci(n, t))))
                .ok_or_else(|| exit(2, format!("no agent named {t:?} (see muster agent ls)")))?;
            let name = a["name"].as_str().unwrap_or(t);
            (crate::links::agent(name), name.to_string())
        }
    };
    println!("{}", if url_only { link } else { crate::links::mention(&title, &link) });
    Ok(())
}

// ----- schedules (docs/CLI.md "Schedules") -----

#[derive(clap::Subcommand)]
pub enum ScheduleCmd {
    /// Schedule a message to an agent. Give one timing: --every, --hourly, --daily, --weekdays,
    /// --weekly, --cron or --at. PROMPT words are joined by spaces; `-` reads stdin. The prompt may
    /// use {date}, {last_run} and {last_reply}.
    #[command(after_help = "Examples:\n  muster schedule add worker --weekdays 09:00 Summarise the PRs opened since {last_run}\n  \
        muster schedule add worker --every 30m --note \"CI checks\" Check CI on master\n  \
        muster schedule add worker --at 15:30 Has the deploy finished?\n  \
        muster schedule add worker --cron \"0 18 * * 5\" --fresh Weekly cleanup")]
    Add {
        agent: String,
        prompt: Vec<String>,
        /// Every 15m, 30m, 1h, 2h, 3h, 4h, 6h, 8h or 12h.
        #[arg(long)] every: Option<String>,
        /// Every hour, on the hour; `--hourly=:05` at that minute.
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "0")] hourly: Option<String>,
        /// Every day at HH:MM.
        #[arg(long)] daily: Option<String>,
        /// Monday to Friday at HH:MM.
        #[arg(long)] weekdays: Option<String>,
        /// On these days at a time: `mon@09:00`, `mon,thu@17:30`.
        #[arg(long)] weekly: Option<String>,
        /// A cron line: minute hour day-of-month month day-of-week (e.g. "0 9 * * 1-5").
        #[arg(long)] cron: Option<String>,
        /// Once: `HH:MM` (the next one), `YYYY-MM-DD HH:MM`, or `+20m` / `+2h` from now.
        #[arg(long)] at: Option<String>,
        #[arg(long)] name: Option<String>,
        /// IANA time zone (default: this machine's).
        #[arg(long)] tz: Option<String>,
        /// What a run missed while Muster was off does (auto: daily and slower run once, hourly
        /// and faster skip).
        #[arg(long, value_parser = ["auto", "run", "skip"])] if_missed: Option<String>,
        /// A new conversation for each run.
        #[arg(long)] fresh: bool,
        #[arg(long, value_parser = ["failure", "always", "never"])] notify: Option<String>,
        /// Also append each reply to this note (id or title; a new title makes a note).
        #[arg(long)] note: Option<String>,
        /// Skip runs in the quiet hours (default: on for Claude subscription agents).
        #[arg(long, value_parser = ["on", "off"])] quiet_hours: Option<String>,
        /// At most N runs a day, each counted toward the day it was scheduled for (in the
        /// schedule's time zone).
        #[arg(long)] max_per_day: Option<u32>,
        /// Inclusive start (YYYY-MM-DDTHH:MM in --tz or unix milliseconds).
        #[arg(long)] starts_at: Option<String>,
        /// Exclusive end (YYYY-MM-DDTHH:MM in --tz or unix milliseconds).
        #[arg(long)] ends_at: Option<String>,
        /// Stop after this many delivered automatic runs.
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=10000))] max_runs: Option<u32>,
        /// Create it paused.
        #[arg(long)] paused: bool,
        /// A trigger instead of a time (runs are origin webhook, "Triggered"): `note:<note>`,
        /// `git:<repo>@<branch>`, `gh:<owner/repo>:pr-opened`, `gh:<owner/repo>:ci-failed[@branch]`,
        /// `url:<name>`, or `files:<folder>[/<pattern>]` (e.g. `files:~/inbox/*.pdf`; only inside a
        /// folder you allow under Scheduling settings → Watched folders).
        #[arg(long, value_name = "EVENT")] on: Option<String>,
        /// A note trigger waits this many minutes of quiet after the last edit (default 2).
        #[arg(long, value_name = "N")] quiet_min: Option<u32>,
        /// A GitHub trigger checks every N minutes (2 to 60, default 5).
        #[arg(long, value_name = "N")] poll_min: Option<u32>,
        /// A files trigger also looks in subfolders (up to 3 levels).
        #[arg(long)] subfolders: bool,
        /// Then, when a run replies: `AGENT: prompt` (the prompt may quote the reply as {reply}).
        #[arg(long, value_name = "AGENT: PROMPT")] then: Option<String>,
        /// When a run fails: `notify`, or `AGENT: prompt` ({reply}, {outcome}).
        #[arg(long, value_name = "notify|AGENT: PROMPT")] on_failure: Option<String>,
    },
    /// List schedules: ID  AGENT  STATUS  NEXT  LAST  NAME.
    #[command(alias = "list")]
    Ls {
        agent: Option<String>,
        #[arg(long)] json: bool,
    },
    /// Remove a schedule (and its history).
    Rm { id: i64 },
    /// Pause a schedule. `--all` pauses every schedule. A session working for the human or
    /// on a lead's chain can pause any schedule, as can a lead doing scheduled work.
    /// Webhook and add-on turns can pause only the agent's own schedules.
    Pause {
        #[arg(required_unless_present = "all")] id: Option<i64>,
        #[arg(long)] all: bool,
    },
    /// Resume a paused schedule; `--all` lifts "Pause all schedules".
    Resume {
        #[arg(required_unless_present = "all")] id: Option<i64>,
        #[arg(long)] all: bool,
    },
    /// Run a schedule now (origin schedule, like a timed run); prints the run.
    Run { id: i64 },
    /// Skip a schedule's next run (`--undo`: don't).
    Skip {
        id: i64,
        #[arg(long)] undo: bool,
    },
    /// Renew a Claude subscription agent's schedule for 7 more days.
    Renew { id: i64 },
    /// Not here: an agent's proposal is approved only with a click on Approve in Muster's window
    /// (so an agent can't approve its own from a shell). `muster schedule rm` dismisses one.
    #[command(hide = true)]
    Approve { id: i64 },
    /// Inside an agent's session: propose a schedule; it runs only once the human approves it in
    /// Muster's sidebar (Needs you). Give one timing as for `add`, and --reason.
    #[command(after_help = "Example (run by an agent):\n  muster schedule propose --weekly fri@16:00 --reason \"You asked for a weekly summary\" Summarise the Ideas note")]
    Propose {
        prompt: Vec<String>,
        /// Why (the human reads it before approving).
        #[arg(long)] reason: String,
        /// The agent it runs on (default: the one proposing).
        #[arg(long)] agent: Option<String>,
        #[arg(long)] every: Option<String>,
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "0")] hourly: Option<String>,
        #[arg(long)] daily: Option<String>,
        #[arg(long)] weekdays: Option<String>,
        #[arg(long)] weekly: Option<String>,
        #[arg(long)] cron: Option<String>,
        #[arg(long)] at: Option<String>,
        #[arg(long)] name: Option<String>,
        #[arg(long)] tz: Option<String>,
        #[arg(long)] fresh: bool,
        #[arg(long, value_parser = ["on", "off"])] quiet_hours: Option<String>,
        #[arg(long)] max_per_day: Option<u32>,
        /// Inclusive start (YYYY-MM-DDTHH:MM in --tz or unix milliseconds).
        #[arg(long)] starts_at: Option<String>,
        /// Exclusive end (YYYY-MM-DDTHH:MM in --tz or unix milliseconds).
        #[arg(long)] ends_at: Option<String>,
        /// Stop after this many delivered automatic runs.
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=10000))] max_runs: Option<u32>,
        /// Also add each reply to this note (its id).
        #[arg(long)] note: Option<i64>,
        /// A schedule this one replaces (its id): the human's click on Approve pauses it too.
        #[arg(long, value_name = "ID")] replaces: Option<i64>,
    },
    /// Inside an agent's session: have Muster send you PROMPT once, 5 minutes to 24 hours from
    /// now, without approval. `--at +20m`, `--at 15:30` or `--at "YYYY-MM-DD HH:MM"`.
    #[command(after_help = "Example (run by an agent):\n  muster schedule remind --at +20m Check whether CI on master passed")]
    Remind {
        prompt: Vec<String>,
        #[arg(long)] at: String,
        #[arg(long)] name: Option<String>,
        #[arg(long)] tz: Option<String>,
    },
    /// Show the scheduling settings, or change the unattended cap and the quiet hours (from here
    /// or an agent's session, either way). The other settings are under the sidebar's Channels ⋯ →
    /// Scheduling settings.
    #[command(after_help = "Examples:\n  muster schedule settings\n  muster schedule settings --cap 60\n  \
        muster schedule settings --quiet 23:00-07:00")]
    Settings {
        /// Unattended messages (scheduled or triggered) each agent may get a day, 1 to 200.
        #[arg(long, value_name = "N")] cap: Option<u32>,
        /// Quiet hours, START-END in 24-hour time: runs that keep quiet hours skip them.
        #[arg(long, value_name = "HH:MM-HH:MM")] quiet: Option<String>,
    },
    /// A schedule's runs, newest first: RUN  TIME  KIND  OUTCOME  REASON.
    History {
        id: i64,
        #[arg(long, default_value_t = 20)] limit: usize,
        #[arg(long)] json: bool,
    },
}

/// `muster schedule settings --quiet START-END`: the two times (checked by the backend).
pub fn parse_quiet(s: &str) -> anyhow::Result<(String, String)> {
    let (a, b) = s.split_once('-').ok_or_else(|| exit(2, format!("--quiet takes START-END, e.g. 23:00-07:00, not `{s}`")))?;
    Ok((a.trim().to_string(), b.trim().to_string()))
}

/// `--on EVENT` as a trigger `when`.
fn trigger_when(d: &Discovery, on: &str, quiet_min: Option<u32>, poll_min: Option<u32>, subfolders: bool) -> anyhow::Result<Value> {
    let bad = |why: &str| exit(2, format!("--on {on}: {why}"));
    let (kind, rest) = on.split_once(':').ok_or_else(|| bad("use note:<note>, git:<repo>@<branch>, gh:<owner/repo>:pr-opened, gh:<owner/repo>:ci-failed, url:<name> or files:<folder>"))?;
    let v = match kind {
        "note" => json!({"kind": "note", "note_id": note_target(d, rest)?, "quiet_min": quiet_min}),
        "git" => {
            let (repo, branch) = rest.rsplit_once('@').ok_or_else(|| bad("give the branch: git:<repo>@<branch>, e.g. git:~/projects/x@master"))?;
            let repo = match repo.strip_prefix("~/") {
                Some(r) => crate::paths::home_dir().join(r),
                None => std::path::absolute(repo).map_err(|e| bad(&e.to_string()))?,
            };
            json!({"kind": "git", "repo": repo, "branch": branch})
        }
        "gh" | "github" => {
            let (repo, ev) = rest.rsplit_once(':').ok_or_else(|| bad("say what: gh:<owner/repo>:pr-opened or gh:<owner/repo>:ci-failed"))?;
            let (ev, branch) = match ev.split_once('@') {
                Some((e, b)) => (e, Some(b)),
                None => (ev, None),
            };
            let event = match ev {
                "pr-opened" | "pr_opened" => "pr_opened",
                "ci-failed" | "ci_failed" => "ci_failed",
                _ => return Err(bad("the GitHub event is pr-opened or ci-failed")),
            };
            json!({"kind": "github", "repo": repo, "event": event, "branch": branch, "every_min": poll_min})
        }
        "url" => json!({"kind": "url", "name": rest}),
        "files" => {
            // A last part with * or ? is the file pattern: files:~/inbox/*.pdf.
            let (folder, pattern) = match rest.rsplit_once('/') {
                Some((f, p)) if p.contains(['*', '?']) => (f, Some(p)),
                _ => (rest, None),
            };
            let folder = match folder.strip_prefix("~/") {
                Some(r) => crate::paths::home_dir().join(r),
                None => std::path::absolute(folder).map_err(|e| bad(&e.to_string()))?,
            };
            json!({"kind": "files", "folder": folder, "pattern": pattern, "recursive": subfolders, "quiet_min": quiet_min})
        }
        _ => return Err(bad("the kind is note, git, gh, url or files")),
    };
    let mut v = v;
    v.as_object_mut().unwrap().retain(|_, x| !x.is_null());
    Ok(v)
}

/// `--then` / `--on-failure` as a step: `notify`, or `AGENT: prompt`.
fn step_arg(flag: &str, s: &str, failure: bool) -> anyhow::Result<Value> {
    if failure && s.trim() == "notify" {
        return Ok(json!({"notify": true}));
    }
    let (agent, prompt) = s.split_once(':').ok_or_else(|| exit(2, format!("--{flag}: use \"AGENT: prompt\"{}", if failure { " or notify" } else { "" })))?;
    Ok(json!({"agent": agent.trim(), "prompt": prompt.trim()}))
}

/// `--every 30m` etc. as a cron line.
fn every_cron(spec: &str) -> anyhow::Result<String> {
    let s = spec.trim().to_ascii_lowercase();
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: u32 = n.parse().map_err(|_| exit(2, format!("--every {spec}: use 15m, 30m, 1h, 2h, 3h, 4h, 6h, 8h or 12h")))?;
    match (unit, n) {
        ("m" | "min", 15 | 30) => Ok(format!("*/{n} * * * *")),
        ("m" | "min", 60) | ("h", 1) => Ok("0 * * * *".into()),
        ("h", 2 | 3 | 4 | 6 | 8 | 12) => Ok(format!("0 */{n} * * *")),
        _ => Err(exit(2, format!("--every {spec}: use 15m, 30m, 1h, 2h, 3h, 4h, 6h, 8h or 12h (or --cron)"))),
    }
}

fn hhmm(s: &str, flag: &str) -> anyhow::Result<(u32, u32)> {
    let m = crate::schedules::parse_hhmm(s).ok_or_else(|| exit(2, format!("--{flag} {s}: use HH:MM, e.g. 09:00")))?;
    Ok((m / 60, m % 60))
}

/// The `when` of `muster schedule add`: exactly one timing flag.
#[allow(clippy::too_many_arguments)]
fn schedule_when(every: Option<String>, hourly: Option<String>, daily: Option<String>, weekdays: Option<String>,
    weekly: Option<String>, cron: Option<String>, at: Option<String>, tz: Option<&str>) -> anyhow::Result<Value> {
    let given = [&every, &hourly, &daily, &weekdays, &weekly, &cron, &at].iter().filter(|o| o.is_some()).count();
    if given != 1 {
        return Err(exit(2, "give exactly one timing: --every, --hourly, --daily, --weekdays, --weekly, --cron or --at"));
    }
    let line = if let Some(e) = every {
        every_cron(&e)?
    } else if let Some(m) = hourly {
        let m: u32 = m.trim_start_matches(':').parse().ok().filter(|m| *m < 60)
            .ok_or_else(|| exit(2, format!("--hourly {m}: a minute 0-59")))?;
        format!("{m} * * * *")
    } else if let Some(t) = daily {
        let (h, m) = hhmm(&t, "daily")?;
        format!("{m} {h} * * *")
    } else if let Some(t) = weekdays {
        let (h, m) = hhmm(&t, "weekdays")?;
        format!("{m} {h} * * 1-5")
    } else if let Some(w) = weekly {
        let (days, t) = w.split_once('@').ok_or_else(|| exit(2, format!("--weekly {w}: use DAY@HH:MM, e.g. mon@09:00")))?;
        let (h, m) = hhmm(t, "weekly")?;
        format!("{m} {h} * * {}", days.trim().to_ascii_lowercase())
    } else if let Some(c) = cron {
        c
    } else {
        let at = at.unwrap_or_default();
        return Ok(json!({"kind": "once", "at": once_at(&at, tz)?}));
    };
    Ok(json!({"kind": "cron", "cron": line}))
}

/// `--at`: `+20m`/`+2h`, `HH:MM` (the next one), or `YYYY-MM-DD HH:MM`, in `tz` (else local).
/// `--at +20m` / `+2h` / `+1d` (or `in 20m`): whole minutes from now. None: not a relative time.
fn relative_minutes(s: &str) -> anyhow::Result<Option<i64>> {
    let s = s.trim();
    let bad = || exit(2, format!("--at {s}: use HH:MM, \"YYYY-MM-DD HH:MM\", or +20m / +2h"));
    let Some(rel) = s.strip_prefix('+').or_else(|| s.strip_prefix("in ")) else { return Ok(None) };
    let rel = rel.trim();
    let (n, unit) = rel.split_at(rel.find(|c: char| !c.is_ascii_digit()).unwrap_or(rel.len()));
    let n: i64 = n.parse().map_err(|_| bad())?;
    let per = match unit.trim() {
        "m" | "min" | "mins" | "minutes" => 1,
        "h" | "hour" | "hours" => 60,
        "d" | "day" | "days" => 24 * 60,
        _ => return Err(bad()),
    };
    Ok(Some(n.checked_mul(per).ok_or_else(bad)?))
}

fn once_at(s: &str, tz: Option<&str>) -> anyhow::Result<i64> {
    let s = s.trim();
    let bad = || exit(2, format!("--at {s}: use HH:MM, \"YYYY-MM-DD HH:MM\", or +20m / +2h"));
    if let Some(m) = relative_minutes(s)? {
        return Ok(now_ms() + m * 60_000);
    }
    let zone = match tz {
        Some(t) => crate::schedules::cron::zone(t).map_err(|e| exit(2, e))?,
        None => jiff::tz::TimeZone::system(),
    };
    let now = jiff::Timestamp::now().to_zoned(zone.clone());
    let dt: jiff::civil::DateTime = if let Some(m) = crate::schedules::parse_hhmm(s) {
        let today = now.date().at((m / 60) as i8, (m % 60) as i8, 0, 0);
        if zone.to_ambiguous_timestamp(today).compatible().map_err(|_| bad())? > now.timestamp() {
            today
        } else {
            now.date().tomorrow().map_err(|_| bad())?.at((m / 60) as i8, (m % 60) as i8, 0, 0)
        }
    } else {
        s.replacen(' ', "T", 1).parse().map_err(|_| bad())?
    };
    Ok(zone.to_ambiguous_timestamp(dt).compatible().map_err(|_| bad())?.as_millisecond())
}

/// `Mon 20 Oct 09:00` in this machine's zone.
fn local_time(ms: i64) -> String {
    crate::schedules::cron::format(&jiff::tz::TimeZone::system(), ms, "%a %-d %b %H:%M")
}

fn schedule_bound(time: String) -> Value {
    time.parse::<i64>().map(Value::from).unwrap_or_else(|_| Value::String(time))
}

fn schedule_line(s: &Value) -> String {
    let next = match (s["status"].as_str(), s["next_run"].as_i64()) {
        (Some("expired"), _) => "expired (renew)".to_string(),
        (_, Some(t)) => local_time(t),
        (_, None) => "-".into(),
    };
    let last = match s["last_run"].as_object() {
        Some(r) => format!("{} {}", r.get("outcome").and_then(|v| v.as_str()).unwrap_or("?"),
            r.get("slot").and_then(|v| v.as_i64()).map(local_time).unwrap_or_default()),
        None => "-".into(),
    };
    let mut limits = String::new();
    if let Some(t) = s["starts_at"].as_i64() { limits.push_str(&format!(", starts {}", local_time(t))); }
    if let Some(t) = s["ends_at"].as_i64() { limits.push_str(&format!(", ends {}", local_time(t))); }
    if let Some(n) = s["max_runs"].as_u64() { limits.push_str(&format!(", {} / {n} runs", s["runs_completed"])); }
    format!("{:<4} {:<14} {:<8} {:<18} {:<26} {}  ({}{limits})", s["id"], s["agent"].as_str().unwrap_or("?"),
        s["status"].as_str().unwrap_or("?"), next, last, s["name"].as_str().unwrap_or(""), s["reading"].as_str().unwrap_or(""))
}

/// A schedule made or changed here waits for the owner's click in Muster's window: say so in
/// plain words (nothing else on the line says it won't run).
fn held_note(s: &Value) {
    if s["status"].as_str() == Some("held") {
        println!(
            "  Waiting for your approval: made or changed from the command line, it doesn't run until you click \
             Approve in Needs you at the top of Muster's sidebar (`muster schedule rm {}` drops it).",
            s["id"]
        );
    }
}

fn schedule_pause(one: &dyn Fn(&str, Value) -> anyhow::Result<Value>, id: Option<i64>, all: bool, pause: bool) -> anyhow::Result<()> {
    if all {
        one("schedule.settings.set", json!({"paused": pause}))?;
        println!("{}", if pause { "all schedules paused" } else { "schedules resumed (each one's own pause stays)" });
        return Ok(());
    }
    let id = id.ok_or_else(|| exit(2, "give a schedule id, or --all"))?;
    let s = one("schedule.pause", json!({"id": id, "on": pause}))?;
    println!("schedule {id}: {}", s["status"].as_str().unwrap_or("?"));
    held_note(&s);
    Ok(())
}

pub fn schedule(d: &Discovery, cmd: ScheduleCmd) -> anyhow::Result<()> {
    let from = env_session();
    let one = |method: &str, p: Value| -> anyhow::Result<Value> {
        let mut p = p;
        p["from_session"] = json!(from);
        client::rpc(d, method, p)
    };
    match cmd {
        ScheduleCmd::Add { agent, prompt, every, hourly, daily, weekdays, weekly, cron, at, name, tz, if_missed, fresh,
            notify, note, quiet_hours, max_per_day, starts_at, ends_at, max_runs, paused, on, quiet_min, poll_min, subfolders, then, on_failure } => {
            let when = match &on {
                Some(on) => {
                    if [&every, &hourly, &daily, &weekdays, &weekly, &cron, &at].iter().any(|o| o.is_some()) {
                        return Err(exit(2, "give a timing or --on EVENT, not both"));
                    }
                    trigger_when(d, on, quiet_min, poll_min, subfolders)?
                }
                None => schedule_when(every, hourly, daily, weekdays, weekly, cron, at, tz.as_deref())?,
            };
            let mut steps = serde_json::Map::new();
            if let Some(t) = &then {
                steps.insert("on_success".into(), step_arg("then", t, false)?);
            }
            if let Some(f) = &on_failure {
                steps.insert("on_failure".into(), step_arg("on-failure", f, true)?);
            }
            let text = send_text(&prompt, || note_text(&[]).map_err(std::io::Error::other))?;
            let note = note.map(|n| match n.parse::<i64>() {
                Ok(id) => json!({"id": id}),
                Err(_) => json!({"title": n}),
            });
            let mut p = json!({
                "agent": agent, "prompt": text, "when": when, "name": name, "tz": tz,
                "missed": if_missed.map(|m| if m == "run" { "run_once".to_string() } else { m }),
                "conversation": if fresh { Some("fresh") } else { None },
                "notify": notify.map(|n| if n == "failure" { "on_failure".to_string() } else { n }),
                "note": note, "quiet_hours": quiet_hours.map(|q| q == "on"), "daily_cap": max_per_day,
                "starts_at": starts_at.map(schedule_bound), "ends_at": ends_at.map(schedule_bound), "max_runs": max_runs,
                "paused": paused.then_some(true),
                "then": (!steps.is_empty()).then(|| Value::Object(steps)),
            });
            p.as_object_mut().unwrap().retain(|_, v| !v.is_null());
            let s = one("schedule.create", p)?;
            if s["trigger"].as_bool() == Some(true) {
                println!("schedule {}: {} (triggered: origin webhook, at most {} runs a day)", s["id"], s["reading"].as_str().unwrap_or(""),
                    s["daily_cap"].as_u64().map(|c| c.to_string()).unwrap_or_else(|| "any".into()));
                if let Some(n) = s["note"].as_object()
                    && n.get("triggers").and_then(Value::as_bool) != Some(true)
                {
                    println!("  Triggers are off for the note {:?}: it fires only once you allow them \
                        (`muster note triggers {} on`, or the note's status line).", n.get("title").and_then(Value::as_str).unwrap_or(""), n.get("id").unwrap_or(&Value::Null));
                }
                if let Some(u) = s["url"].as_str() {
                    println!("  URL: {u} (POST, with its secret: `muster trigger --url {}`)", s["when"]["name"].as_str().unwrap_or(""));
                }
            } else if s["status"].as_str() == Some("held") {
                println!("schedule {}: {} ({})", s["id"], s["reading"].as_str().unwrap_or(""), s["tz"].as_str().unwrap_or(""));
            } else {
                let next = s["next_run"].as_i64().map(local_time).unwrap_or_else(|| "-".into());
                println!("schedule {}: {} ({}); next {next}", s["id"], s["reading"].as_str().unwrap_or(""), s["tz"].as_str().unwrap_or(""));
            }
            held_note(&s);
            if s["expires_at"].is_i64() {
                println!("  {} is a Claude subscription agent: this schedule stops after 7 days unless you renew it \
                    (`muster schedule renew {}`). Quiet hours: {}.", s["agent"].as_str().unwrap_or("it"), s["id"],
                    if s["quiet_hours"].as_bool() == Some(true) { "on" } else { "off" });
            }
            Ok(())
        }
        ScheduleCmd::Ls { agent, json } => {
            let v = client::rpc(d, "schedule.list", json!({"agent": agent}))?;
            if json { return print_json(&v) }
            if v["settings"]["paused"].as_bool() == Some(true) {
                println!("All schedules are paused (`muster schedule resume --all`).");
            }
            let list = v["schedules"].as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("no schedules");
                return Ok(());
            }
            println!("{:<4} {:<14} {:<8} {:<18} {:<26} NAME  (WHEN)", "ID", "AGENT", "STATUS", "NEXT", "LAST");
            for s in &list {
                println!("{}", schedule_line(s));
            }
            Ok(())
        }
        ScheduleCmd::Rm { id } => {
            one("schedule.remove", json!({"id": id}))?;
            println!("removed schedule {id}");
            Ok(())
        }
        ScheduleCmd::Pause { id, all } => schedule_pause(&one, id, all, true),
        ScheduleCmd::Resume { id, all } => schedule_pause(&one, id, all, false),
        ScheduleCmd::Run { id } => {
            let r = one("schedule.run", json!({"id": id}))?;
            match r["outcome"].as_str() {
                Some("pending") => println!("run {}: started (see `muster schedule history {id}`)", r["id"]),
                o => println!("run {}: {} {}", r["id"], o.unwrap_or("?"), r["reason"].as_str().unwrap_or("")),
            }
            Ok(())
        }
        ScheduleCmd::Skip { id, undo } => {
            let s = one("schedule.skip", json!({"id": id, "on": !undo}))?;
            match (undo, s["next_run"].as_i64()) {
                (false, Some(t)) => println!("schedule {id}: skipping the run at {}", local_time(t)),
                _ => println!("schedule {id}: not skipping"),
            }
            held_note(&s);
            Ok(())
        }
        ScheduleCmd::Renew { id } => {
            let s = one("schedule.renew", json!({"id": id}))?;
            match (s["status"].as_str(), s["expires_at"].as_i64()) {
                (Some("held"), _) => println!("schedule {id}: renewal asked for (7 more days once you approve it)"),
                (_, Some(e)) => println!("schedule {id}: runs until {}", local_time(e)),
                (_, None) => println!("schedule {id}: doesn't expire"),
            }
            held_note(&s);
            Ok(())
        }
        ScheduleCmd::Approve { id } => Err(exit(
            2,
            format!(
                "schedule {id}: {}. Click Approve in Needs you at the top of Muster's sidebar (`muster schedule rm {id}` dismisses it).",
                crate::rpc::APPROVE_BY_CLICK
            ),
        )),
        ScheduleCmd::Propose { prompt, reason, agent, every, hourly, daily, weekdays, weekly, cron, at, name, tz, fresh,
            quiet_hours, max_per_day, starts_at, ends_at, max_runs, note, replaces } => {
            let when = schedule_when(every, hourly, daily, weekdays, weekly, cron, at, tz.as_deref())?;
            let text = send_text(&prompt, || note_text(&[]).map_err(std::io::Error::other))?;
            let mut p = json!({
                "prompt": text, "reason": reason, "agent": agent, "name": name, "tz": tz,
                "cron": when.get("cron"), "at": when.get("at"),
                "conversation": fresh.then_some("fresh"), "quiet_hours": quiet_hours.map(|q| q == "on"),
                "daily_cap": max_per_day,
                "starts_at": starts_at.map(schedule_bound), "ends_at": ends_at.map(schedule_bound), "max_runs": max_runs, "note_id": note, "replaces": replaces,
            });
            p.as_object_mut().unwrap().retain(|_, v| !v.is_null());
            let r = one("schedule.propose", p)?;
            println!("schedule {}: proposed ({}{}). It runs once the human approves it in Muster's sidebar (Needs you).",
                r["schedule_id"], r["when"].as_str().unwrap_or(""), r["agent"].as_str().map(|a| format!(", on {a}")).unwrap_or_default());
            if let Some(e) = r["estimate"].as_str() {
                println!("  {e}");
            }
            Ok(())
        }
        ScheduleCmd::Remind { prompt, at, name, tz } => {
            // `+20m` goes as minutes from now, counted by the daemon when it sets the reminder
            // (a time worked out here would already be a moment short of `+5m`).
            let when = match relative_minutes(&at)? {
                Some(m) => json!({"in_minutes": m}),
                None => json!({"at": once_at(&at, tz.as_deref())?}),
            };
            let text = send_text(&prompt, || note_text(&[]).map_err(std::io::Error::other))?;
            let mut p = json!({"prompt": text, "name": name, "tz": tz});
            p.as_object_mut().unwrap().extend(when.as_object().unwrap().clone());
            p.as_object_mut().unwrap().retain(|_, v| !v.is_null());
            let r = one("schedule.remind", p)?;
            println!("schedule {}: reminder at {}", r["schedule_id"], r["runs_at"].as_str().unwrap_or("?"));
            Ok(())
        }
        ScheduleCmd::Settings { cap, quiet } => {
            let mut change = json!({});
            if let Some(n) = cap {
                change["unattended_cap"] = json!(n);
            }
            if let Some(q) = quiet {
                let (from, to) = parse_quiet(&q)?;
                change["quiet_start"] = json!(from);
                change["quiet_end"] = json!(to);
            }
            let changed = change.as_object().is_some_and(|o| !o.is_empty());
            let s = if changed { one("schedule.settings.set", change)? } else { one("schedule.settings.get", json!({}))? };
            println!(
                "{}unattended cap {} messages a day per agent; quiet hours {}-{} ({}){}",
                if changed { "saved: " } else { "" },
                s["unattended_cap"],
                s["quiet_start"].as_str().unwrap_or("?"),
                s["quiet_end"].as_str().unwrap_or("?"),
                s["tz"].as_str().unwrap_or("local time"),
                if s["paused"] == true { "; all schedules are paused" } else { "" },
            );
            Ok(())
        }
        ScheduleCmd::History { id, limit, json } => {
            let v = client::rpc(d, "schedule.runs", json!({"id": id, "limit": limit}))?;
            if json { return print_json(&v) }
            let runs = v["runs"].as_array().cloned().unwrap_or_default();
            if runs.is_empty() {
                println!("no runs yet");
                return Ok(());
            }
            println!("{:<6} {:<18} {:<9} {:<10} REASON", "RUN", "TIME", "KIND", "OUTCOME");
            for r in runs {
                let took = match (r["started_at"].as_i64(), r["finished_at"].as_i64()) {
                    (Some(a), Some(b)) if r["msg_id"].is_i64() => format!(" · {}", format_duration(b - a)),
                    _ => String::new(),
                };
                println!("{:<6} {:<18} {:<9} {:<10} {}{took}", r["id"], r["slot"].as_i64().map(local_time).unwrap_or_default(),
                    r["kind"].as_str().unwrap_or("?").replace('_', "-"), r["outcome"].as_str().unwrap_or("?"),
                    r["reason"].as_str().unwrap_or(""));
            }
            Ok(())
        }
    }
}

/// `muster trigger <name> [DATA...]` (`trigger.fire`), or `--url` (`trigger.secret`). Only you:
/// refused from an agent's session or a shell an agent drives.
pub fn trigger(d: &Discovery, name: &str, data: &[String], url: bool, rotate: bool) -> anyhow::Result<()> {
    let from = env_session();
    if url {
        let v = client::rpc(d, "trigger.secret", json!({"name": name, "rotate": rotate, "from_session": from}))?;
        if rotate {
            println!("trigger {name}: a new secret (the old one no longer works)");
        }
        println!("URL:    {}", v["url"].as_str().unwrap_or(""));
        println!("Secret: {}", v["secret"].as_str().unwrap_or(""));
        println!("Call it (this machine only; data on stdin, at most 16 KiB):");
        println!("  {}", v["curl"].as_str().unwrap_or(""));
        return Ok(());
    }
    let payload = if data.is_empty() { None } else { Some(note_text(data)?) };
    let v = client::rpc(d, "trigger.fire", json!({"name": name, "payload": payload, "from_session": from}))?;
    match v["runs_at"].as_i64() {
        Some(t) if t > now_ms() + 30_000 => println!("trigger {name}: queued; it runs at {} (at most every 15 minutes)", local_time(t)),
        _ => println!("trigger {name}: queued; it runs now (see `muster schedule history`)"),
    }
    Ok(())
}

/// `muster pair`: start a pairing, print how to reach the daemon from the phone (the
/// `tailscale serve` lines when it isn't set up), a QR code and the short code, then wait for
/// the phone.
pub fn pair(d: &Discovery, name: Option<&str>, scope: &str, ttl: u64, url: Option<&str>) -> anyhow::Result<()> {
    let scopes: &[&str] = match scope {
        "view" => &["view"],
        "manage" => &["view", "interact", "manage"],
        _ => &["view", "interact"],
    };
    let mut params = json!({ "ttl_s": ttl, "scopes": scopes });
    if let Some(n) = name {
        params["name"] = json!(n);
    }
    if let Some(u) = url {
        params["url"] = json!(u);
    }
    let p = client::rpc(d, "device.pair_code", params)?;
    let (link, short, id) = (
        p["url"].as_str().unwrap_or_default().to_string(),
        p["short_code"].as_str().unwrap_or_default().to_string(),
        p["pairing_id"].as_u64().unwrap_or_default(),
    );
    let port = p["port"].as_u64().unwrap_or(d.port as u64);
    if url.is_none() && !tailscale_serve_configured(port) {
        println!("Publish muster on your tailnet first (only these paths; never Funnel):\n");
        for path in ["/m", "/ws", "/api/device", "/api/rpc"] {
            println!("  tailscale serve --bg --https=443 --set-path={path} http://127.0.0.1:{port}{path}");
        }
        println!(
            "\n(`sudo tailscale set --operator=$USER` lets you run these without sudo; HTTPS certificates\n\
             must be enabled for the tailnet. The port changes if 7433 is busy: set MUSTER_PORT=7433.)\n"
        );
    }
    let qr = std::process::Command::new("qrencode")
        .args(["-t", "UTF8", "-m", "2", &link])
        .status();
    if !qr.is_ok_and(|s| s.success()) {
        println!("(install `qrencode` to get a QR code here)");
    }
    let pretty: String = short
        .chars()
        .collect::<Vec<_>>()
        .chunks(3)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("-");
    println!("\nScan it with the phone's camera, or open {} and type:  {pretty}", p["origin"].as_str().unwrap_or("").to_string() + "/m/");
    println!("Scope: {scope}. The code works once and expires in {ttl} s.\n");
    let deadline = Instant::now() + Duration::from_secs(ttl + 5);
    loop {
        std::thread::sleep(Duration::from_millis(700));
        let st = client::rpc(d, "device.pair_status", json!({ "pairing_id": id }))?;
        match st["state"].as_str().unwrap_or("") {
            "pending" if Instant::now() < deadline => continue,
            "paired" => {
                let dev = &st["device"];
                println!(
                    "paired: {} (device {}); `muster devices revoke {}` to undo",
                    dev["name"].as_str().unwrap_or("?"),
                    dev["id"],
                    dev["id"]
                );
                return Ok(());
            }
            "burnt" => anyhow::bail!("three wrong codes: this pairing is burnt; run `muster pair` again"),
            "replaced" => anyhow::bail!("another `muster pair` replaced this one"),
            _ => anyhow::bail!("the code expired; run `muster pair` again"),
        }
    }
}

/// Whether `tailscale serve` already proxies to this daemon's port (best effort).
fn tailscale_serve_configured(port: u64) -> bool {
    std::process::Command::new("tailscale")
        .args(["serve", "status", "--json"])
        .stderr(std::process::Stdio::null())
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(&format!("127.0.0.1:{port}")))
}

#[derive(Deserialize)]
struct DeviceRow {
    id: i64,
    name: String,
    scopes: Vec<String>,
    last_seen_at: i64,
    last_source: Option<String>,
    expires_at: i64,
    revoked_at: Option<i64>,
    /// Phone alerts: None when they are off.
    #[serde(default)]
    push: Option<PushRow>,
}

#[derive(Deserialize)]
struct PushRow {
    last_ok_at: Option<i64>,
    last_error_at: Option<i64>,
}

/// `muster devices`.
pub fn devices(d: &Discovery, as_json: bool) -> anyhow::Result<()> {
    let v = client::rpc(d, "device.list", json!({}))?;
    if as_json {
        return print_json(&v);
    }
    let list: Vec<DeviceRow> = serde_json::from_value(v)?;
    if list.is_empty() {
        println!("no paired devices (`muster pair` pairs a phone)");
        return Ok(());
    }
    let now = now_ms();
    let ago = |t: i64| {
        let s = ((now - t) / 1000).max(0);
        match s {
            0..60 => format!("{s}s ago"),
            60..3600 => format!("{}m ago", s / 60),
            3600..86400 => format!("{}h ago", s / 3600),
            _ => format!("{}d ago", s / 86400),
        }
    };
    let rows: Vec<Vec<Cell>> = list
        .iter()
        .map(|x| {
            let status = match x.revoked_at {
                Some(_) => "revoked".to_string(),
                None if x.expires_at <= now => "expired".to_string(),
                None => x.scopes.last().cloned().unwrap_or_default(),
            };
            let alerts = match &x.push {
                None => "off".to_string(),
                Some(p) if p.last_error_at.is_some_and(|e| p.last_ok_at.is_none_or(|ok| e > ok)) => "failing".to_string(),
                Some(p) => match p.last_ok_at {
                    Some(t) => format!("on (sent {})", ago(t)),
                    None => "on".to_string(),
                },
            };
            vec![
                Cell::plain(x.id.to_string()),
                Cell::plain(x.name.clone()),
                Cell::plain(status),
                Cell::plain(alerts),
                Cell::plain(format!(
                    "seen {}{}",
                    ago(x.last_seen_at),
                    x.last_source.as_deref().map(|s| format!(" from {s}")).unwrap_or_default()
                )),
            ]
        })
        .collect();
    print!("{}", render_table(Some(&["ID", "NAME", "ACCESS", "ALERTS", "LAST"]), &rows, None, false));
    Ok(())
}

/// `muster devices revoke <id|name|--all>`.
pub fn revoke_device(d: &Discovery, target: Option<&str>, all: bool) -> anyhow::Result<()> {
    let params = if all {
        json!({ "all": true })
    } else {
        let t = target.ok_or_else(|| anyhow::anyhow!("name a device (id or name), or pass --all"))?;
        let list: Vec<DeviceRow> = serde_json::from_value(client::rpc(d, "device.list", json!({}))?)?;
        let live = |x: &&DeviceRow| x.revoked_at.is_none();
        let hits: Vec<&DeviceRow> = match t.parse::<i64>() {
            Ok(id) => list.iter().filter(|x| x.id == id).collect(),
            Err(_) => list.iter().filter(live).filter(|x| x.name == t).collect(),
        };
        match hits.as_slice() {
            [one] => json!({ "id": one.id }),
            [] => {
                return Err(Exit {
                    code: 2,
                    msg: format!("no device {t:?} (see `muster devices`)"),
                }
                .into());
            }
            _ => {
                return Err(Exit {
                    code: 2,
                    msg: format!("several devices are named {t:?}; use the id"),
                }
                .into());
            }
        }
    };
    let r = client::rpc(d, "device.revoke", params)?;
    let n = r["revoked"].as_array().map_or(0, |a| a.len());
    println!("revoked {n} device{}", if n == 1 { "" } else { "s" });
    Ok(())
}

/// `muster ls`. Never starts the daemon.
pub fn ls(d: Option<&Discovery>, all: bool, as_json: bool) -> anyhow::Result<()> {
    let Some(d) = d else {
        if as_json {
            println!("[]");
        } else {
            println!("muster daemon: not running");
        }
        return Ok(());
    };
    let snap = Snapshot::fetch(d)?;
    let order = |s: &Sess| {
        let pos = snap.channels.iter().position(|c| c.id == s.channel_id).unwrap_or(usize::MAX);
        let win = snap.window_of(s).unwrap_or(i64::MAX);
        (win, pos, s.id)
    };
    let mut list: Vec<&Sess> = snap.visible().filter(|s| all || s.live()).collect();
    list.sort_by_key(|s| order(s));
    if as_json {
        return print_json(&Value::Array(list.iter().map(|s| snap.session_json(s)).collect()));
    }
    if list.is_empty() {
        println!("no sessions{}", if all { "" } else { " (--all includes exited ones)" });
        return Ok(());
    }
    let now = now_ms();
    let rows: Vec<Vec<Cell>> = list
        .iter()
        .map(|s| {
            let ch = snap.channel(s.channel_id);
            let mut detail = s.state_detail.clone().unwrap_or_default();
            if s.queued > 0 {
                if !detail.is_empty() {
                    detail.push_str("; ");
                }
                detail.push_str(&format!("{} queued", s.queued));
            }
            vec![
                Cell::plain(s.id.to_string()),
                Cell::plain(if s.hidden { "hidden".into() } else { snap.window_of(s).map_or("-".into(), |w| w.to_string()) }),
                Cell::plain(clip(ch.map_or("?", |c| c.name.as_str()), 28)),
                Cell::plain(clip(&s.name, 20)),
                Cell::plain(s.kind.clone()),
                Cell {
                    text: s.state.clone(),
                    color: state_color(&s.state),
                },
                Cell::plain(format_duration(now - s.state_since)),
                Cell::plain(detail.replace(['\n', '\r'], " ")),
            ]
        })
        .collect();
    let header = ["ID", "WIN", "TAB", "NAME", "KIND", "STATE", "FOR", "DETAIL"];
    print!("{}", render_table(Some(&header), &rows, term_width(), use_color()));
    Ok(())
}

/// Cap a column value at `max` characters.
fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max - 1).chain(std::iter::once('…')).collect()
    }
}

/// `muster read`: `session.output` (or `session.screen`).
pub fn read(d: &Discovery, t: &str, lines: u32, screen: bool, as_json: bool) -> anyhow::Result<()> {
    let (_, s) = target(d, t)?;
    let r = if screen {
        client::rpc(d, "session.screen", json!({ "id": s.id }))?
    } else {
        client::rpc(d, "session.output", json!({ "id": s.id, "lines": lines.clamp(1, 10000) }))?
    };
    let mut out: Vec<String> = r["lines"]
        .as_array()
        .map(|a| a.iter().map(|l| l.as_str().unwrap_or("").to_string()).collect())
        .unwrap_or_default();
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    if as_json {
        return print_json(&json!({ "id": s.id, "lines": out }));
    }
    for l in out {
        println!("{}", l.trim_end());
    }
    Ok(())
}

/// The text to send: TEXT words joined by spaces; none or `-` reads `input` (stdin).
pub fn send_text(words: &[String], input: impl FnOnce() -> std::io::Result<String>) -> anyhow::Result<String> {
    let text = if words.is_empty() || (words.len() == 1 && words[0] == "-") {
        let mut t = input().context("reading stdin")?;
        // `echo hi | muster send x` should send `hi`, not `hi` plus an empty line.
        while t.ends_with('\n') || t.ends_with('\r') {
            t.pop();
        }
        t
    } else {
        words.join(" ")
    };
    if text.trim().is_empty() {
        anyhow::bail!("nothing to send");
    }
    Ok(text)
}

pub struct SendOpts {
    pub interrupt: bool,
    pub wait: bool,
    pub until: Vec<String>,
    pub timeout: u64,
}

/// `muster send`: `session.send`, then with `--wait` `session.wait` until the agent has
/// picked the prompt up and settled again.
pub fn send(d: &Discovery, t: &str, words: &[String], o: SendOpts) -> anyhow::Result<()> {
    let text = send_text(words, || {
        let stdin = std::io::stdin();
        if stdin.is_terminal() {
            eprintln!("muster: reading the prompt from stdin (end with Ctrl-D)");
        }
        let mut s = String::new();
        stdin.lock().read_to_string(&mut s)?;
        Ok(s)
    })?;
    let (snap, s) = target(d, t)?;
    let deadline = deadline_in(o.timeout);
    let sent_at = now_ms();
    let mode = if o.interrupt { "interrupt" } else { "queue" };
    let r = client::rpc(
        d,
        "session.send",
        json!({ "id": s.id, "text": text, "mode": mode, "from_session": env_session() }),
    )?;
    let queued = r["queued"].as_u64().unwrap_or(0);
    let wait = o.wait || !o.until.is_empty();
    if !wait {
        if r["delivered"] == true {
            println!("{}: sent", snap.label(&s));
        } else {
            println!("{}: queued ({queued} waiting)", snap.label(&s));
        }
        return Ok(());
    }
    // Shells go busy only while a foreground job runs, sampled every 250 ms: a quick command
    // (`echo`) never shows as working, so don't wait long for it to.
    let grace = if s.is_agent() { Duration::from_secs(10) } else { Duration::from_millis(1500) };
    if !wait_started(d, s.id, sent_at, queued > 0 || r["delivered"] != true, grace, deadline)? {
        // Timed out before the prompt even started: report the state as it is now.
        let r = session_wait(d, s.id, &[], Duration::ZERO)?;
        return finish_wait(&snap, &json!({ "session": r["session"], "matched": false }), o.timeout);
    }
    let until = if o.until.is_empty() { SETTLED.iter().map(|s| s.to_string()).collect() } else { o.until };
    let r = wait_until(d, s.id, &until, deadline)?;
    finish_wait(&snap, &r, o.timeout)
}

/// After a send: wait until the prompt left the queue and the session reacted. Delivered
/// at once: any state change after `sent_at` counts (working, or already back to idle for a
/// quick answer). Queued behind earlier work: the earlier work ending (idle) also changes the
/// state, and the queue empties before our prompt is typed, so only a non-idle state that
/// began after the queue was last seen non-empty counts. A session that never visibly reacts
/// is let through after `grace`, so the settled wait that follows can't hang on it.
/// `false`: the deadline passed first.
fn wait_started(
    d: &Discovery,
    id: u32,
    sent_at: i64,
    queued: bool,
    grace: Duration,
    deadline: Instant,
) -> anyhow::Result<bool> {
    let mut delivered_at: Option<Instant> = None;
    // Unix ms when the queue was last seen non-empty.
    let mut last_queued = sent_at;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(false);
        }
        // Short polls, so the grace period is measured closely.
        let chunk = left.min(Duration::from_secs(1)).min(grace / 3);
        let asked_at = now_ms();
        let asked = Instant::now();
        let r = session_wait(d, id, &["working", "exited"], chunk)?;
        let Some(s) = Sess::from_value(r["session"].clone()) else {
            anyhow::bail!("unexpected session.wait reply: {r}");
        };
        if s.state == "exited" {
            return Ok(true);
        }
        if s.queued > 0 {
            last_queued = asked_at;
            delivered_at = None;
        } else {
            let reacted = if queued {
                s.state != "idle" && s.state_since > last_queued
            } else {
                s.state_since >= sent_at
            };
            if reacted {
                return Ok(true);
            }
            let at = *delivered_at.get_or_insert(asked);
            if at.elapsed() >= grace {
                return Ok(true);
            }
        }
        if r["matched"] == true {
            // Still busy with earlier work (or our prompt is queued behind it): poll gently.
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

/// One `session.wait` call; the HTTP timeout covers the whole wait.
fn session_wait(d: &Discovery, id: u32, until: &[&str], timeout: Duration) -> anyhow::Result<Value> {
    client::rpc_with_timeout(
        d,
        "session.wait",
        json!({ "id": id, "until": until, "timeout_ms": timeout.as_millis() as u64 }),
        timeout + Duration::from_secs(15),
    )
}

/// `session.wait` until `until` or `deadline`, in chunks the daemon accepts. Returns the last
/// reply (`{session, matched, timed_out}`). Stops early when the daemon says the wait can
/// never match (`timed_out: false` without a match: the session exited).
fn wait_until(d: &Discovery, id: u32, until: &[String], deadline: Instant) -> anyhow::Result<Value> {
    let until: Vec<&str> = until.iter().map(String::as_str).collect();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let r = session_wait(d, id, &until, left.min(MAX_WAIT_CHUNK))?;
        if r["matched"] == true || never_matches(&r) || left <= MAX_WAIT_CHUNK {
            return Ok(r);
        }
    }
}

/// The daemon ended the wait without a match and without timing out: the session exited.
fn never_matches(r: &Value) -> bool {
    r["matched"] != true && r["timed_out"] == false
}

/// The error for an unmatched wait: exit 1 when the session exited first, 124 on timeout.
fn unmatched(r: &Value, s: &Sess, timeout: u64) -> anyhow::Error {
    if never_matches(r) {
        exit(1, format!("session {} exited before reaching the state", s.id))
    } else {
        exit(124, format!("timed out after {timeout}s (session {} is {})", s.id, s.state))
    }
}

/// Print the final state line; exit 124 when the wait timed out, 1 when the session exited.
fn finish_wait(snap: &Snapshot, r: &Value, timeout: u64) -> anyhow::Result<()> {
    let s = Sess::from_value(r["session"].clone()).with_context(|| format!("unexpected session.wait reply: {r}"))?;
    println!("{}", state_line(snap, &s));
    if r["matched"] != true {
        return Err(unmatched(r, &s, timeout));
    }
    Ok(())
}

/// `muster wait`.
pub fn wait(d: &Discovery, t: &str, until: Vec<String>, timeout: u64, as_json: bool) -> anyhow::Result<()> {
    let (snap, s) = target(d, t)?;
    let until = if until.is_empty() { SETTLED.iter().map(|s| s.to_string()).collect() } else { until };
    let r = wait_until(d, s.id, &until, deadline_in(timeout))?;
    if as_json {
        print_json(&r)?;
        if r["matched"] != true {
            let s = Sess::from_value(r["session"].clone()).with_context(|| format!("unexpected session.wait reply: {r}"))?;
            return Err(unmatched(&r, &s, timeout));
        }
        return Ok(());
    }
    finish_wait(&snap, &r, timeout)
}

/// `--timeout` from now, capped at 30 days (a huge value would overflow `Instant`).
fn deadline_in(secs: u64) -> Instant {
    Instant::now() + Duration::from_secs(secs.min(30 * 86400))
}

/// Bytes for one `keys` argument (see docs/CLI.md).
pub fn parse_key(k: &str) -> anyhow::Result<String> {
    if let Some(text) = k.strip_prefix("text:") {
        return Ok(text.to_string());
    }
    let lower = k.to_ascii_lowercase();
    if let Some(seq) = modified_cursor_key(&lower) {
        return Ok(seq);
    }
    if let Some(named) = named_key(&lower) {
        return Ok(named.to_string());
    }
    if let Some(rest) = lower.strip_prefix("ctrl+").or_else(|| lower.strip_prefix("c-")) {
        let mut chars = rest.chars();
        let (Some(c), None) = (chars.next(), chars.next()) else {
            if rest == "space" {
                return Ok("\0".into());
            }
            anyhow::bail!("unknown key: {k} (ctrl+ takes one character, e.g. ctrl+c)");
        };
        let b = match c {
            'a'..='z' => c as u8 - b'a' + 1,
            '@' | ' ' | '2' => 0,
            '[' | '3' => 0x1b,
            '\\' | '4' => 0x1c,
            ']' | '5' => 0x1d,
            '^' | '6' => 0x1e,
            '_' | '7' | '/' => 0x1f,
            '?' | '8' => 0x7f,
            _ => anyhow::bail!("unknown key: {k}"),
        };
        return Ok((b as char).to_string());
    }
    if let Some(rest) = k.strip_prefix("alt+").or_else(|| k.strip_prefix("Alt+")).or_else(|| k.strip_prefix("ALT+")) {
        let inner = match named_key(&rest.to_ascii_lowercase()) {
            Some(n) => n.to_string(),
            None if rest.chars().count() == 1 => rest.to_string(),
            None => anyhow::bail!("unknown key: {k} (alt+ takes one character or a key name)"),
        };
        return Ok(format!("\x1b{inner}"));
    }
    // A single character stands for itself (`muster keys 12 y enter`).
    if k.chars().count() == 1 {
        return Ok(k.to_string());
    }
    anyhow::bail!("unknown key: {k} (use text:{k} to type it literally)")
}

/// `ctrl+left`, `alt+up`, `ctrl+shift+end`...: xterm's `CSI 1 ; <mod> <final>`.
fn modified_cursor_key(k: &str) -> Option<String> {
    let (mods, base) = k.rsplit_once('+')?;
    let fin = match base {
        "up" => 'A',
        "down" => 'B',
        "right" => 'C',
        "left" => 'D',
        "home" => 'H',
        "end" => 'F',
        _ => return None,
    };
    let mut m = 1;
    for part in mods.split('+') {
        m += match part {
            "shift" => 1,
            "alt" => 2,
            "ctrl" => 4,
            _ => return None,
        };
    }
    Some(format!("\x1b[1;{m}{fin}"))
}

fn named_key(k: &str) -> Option<&'static str> {
    Some(match k {
        "enter" | "return" => "\r",
        "esc" | "escape" => "\x1b",
        "tab" => "\t",
        "shift+tab" | "backtab" => "\x1b[Z",
        "space" => " ",
        "backspace" | "bs" => "\x7f",
        "up" => "\x1b[A",
        "down" => "\x1b[B",
        "right" => "\x1b[C",
        "left" => "\x1b[D",
        "home" => "\x1b[H",
        "end" => "\x1b[F",
        "delete" | "del" => "\x1b[3~",
        "pageup" | "pgup" => "\x1b[5~",
        "pagedown" | "pgdn" => "\x1b[6~",
        _ => return None,
    })
}

/// `muster keys`: `session.input` with the concatenated bytes.
pub fn keys(d: &Discovery, t: &str, keys: &[String]) -> anyhow::Result<()> {
    let data = keys.iter().map(|k| parse_key(k)).collect::<anyhow::Result<String>>()?;
    let (_, s) = target(d, t)?;
    // `keys`: cursor keys follow the terminal's cursor mode, as a keyboard's would.
    client::rpc(
        d,
        "session.input",
        json!({ "id": s.id, "data": data, "keys": true, "from_session": env_session() }),
    )?;
    Ok(())
}

/// `muster approve`.
pub fn approve(d: &Discovery, t: &str, always: bool, deny: bool) -> anyhow::Result<()> {
    let (_, s) = target(d, t)?;
    let decision = if deny {
        "deny"
    } else if always {
        "approve_always"
    } else {
        "approve"
    };
    client::rpc(d, "session.approve", json!({ "id": s.id, "decision": decision }))?;
    Ok(())
}

/// Inspect delivery recovery without implicitly replaying uncertain input.
pub fn queue(d: &Discovery, t: &str, clear: bool, resume: bool) -> anyhow::Result<()> {
    let (_, session) = target(d, t)?;
    if clear { client::rpc(d, "session.clear_queue", json!({"id": session.id}))?; }
    if resume { client::rpc(d, "session.resume_queue", json!({"id": session.id}))?; }
    print_json(&client::rpc(d, "session.queue", json!({"id": session.id}))?)
}

/// `muster interrupt` / `kill` / `restart`: a method that takes just the session id.
pub fn by_id(d: &Discovery, t: &str, method: &str) -> anyhow::Result<()> {
    let (_, s) = target(d, t)?;
    client::rpc(d, method, json!({ "id": s.id }))?;
    Ok(())
}

/// `muster close <target>`: close a session's tab (docs/CLI.md). Inside a Muster session it goes
/// as that session (`session.close`: an agent closes only what it started); outside, it is the
/// human's own close (`session.remove`). Prints `id  tab/name: closed`, or `hidden` for a named
/// agent's tab, which keeps running.
pub fn close(d: &Discovery, t: &str) -> anyhow::Result<()> {
    let (snap, s) = target(d, t)?;
    let r = match env_session() {
        Some(from) => client::rpc(d, "session.close", json!({ "id": s.id, "from_session": from }))?,
        None => client::rpc(d, "session.remove", json!({ "id": s.id }))?,
    };
    let what = if r["hidden"].as_bool() == Some(true) { "hidden (a named agent's tab keeps running)" } else { "closed" };
    println!("{}  {}: {what}", s.id, snap.label(&s));
    Ok(())
}

/// `muster move <target> --window N`: show the session (tab) in window N (`session.set_window`,
/// guarded against a concurrent move). Prints `id  tab/name: window A -> N`.
pub fn move_to_window(d: &Discovery, t: &str, window: i64) -> anyhow::Result<()> {
    let (snap, s) = target(d, t)?;
    let from = snap.window_of(&s);
    let mut p = json!({ "id": s.id, "window_id": window });
    if let Some(f) = from {
        p["from_window_id"] = json!(f);
    }
    client::rpc(d, "session.set_window", p)?;
    let from = from.map_or("-".into(), |w| w.to_string());
    println!("{}  {}: window {from} -> {window}", s.id, snap.label(&s));
    Ok(())
}

/// `muster rename`: the session, or with `tab` its tab.
pub fn rename(d: &Discovery, t: &str, name: &str, tab: bool) -> anyhow::Result<()> {
    if name.trim().is_empty() {
        anyhow::bail!("the new name is empty");
    }
    let (_, s) = target(d, t)?;
    if tab {
        client::rpc(d, "channel.rename", json!({ "id": s.channel_id, "name": name }))?;
    } else {
        client::rpc(d, "session.rename", json!({ "id": s.id, "name": name }))?;
    }
    Ok(())
}

pub struct NewOpts {
    pub profile: Option<String>,
    pub path: std::path::PathBuf,
    pub kind: String,
    pub worktree: bool,
    pub base: Option<String>,
    pub name: Option<String>,
    pub window: Option<i64>,
    pub prompt: Option<String>,
    pub json: bool,
    /// Arguments after `--`, for the agent CLI.
    pub agent_args: Vec<String>,
}

/// `muster new`: `workspace.add`, `channel.create`, then `hello` for the new session.
pub fn new(d: &Discovery, o: NewOpts) -> anyhow::Result<()> {
    anyhow::ensure!(o.profile.is_none() || o.kind == "claude", "--profile needs --kind claude");
    let profile = o.profile.as_deref().map(|p| profile_choice(d, p)).transpose()?;
    let abs = std::fs::canonicalize(&o.path).with_context(|| format!("{}", o.path.display()))?;
    if o.kind == "none" && o.prompt.is_some() {
        anyhow::bail!("--prompt needs an agent (not --kind none)");
    }
    if o.kind == "none" && !o.agent_args.is_empty() {
        anyhow::bail!("arguments after `--` need an agent (not --kind none)");
    }
    let ws = client::rpc(d, "workspace.add", json!({ "path": abs }))?;
    let ws_id = ws["id"].as_i64().context("workspace.add returned no id")?;
    // Inside a muster session, the new tab goes to that session's window (the daemon puts the
    // task's first session in the task's window). Without the session, MUSTER_CHANNEL_ID's task
    // window (stale once the session moved to another task, so only a fallback).
    let env_id = |k: &str| std::env::var(k).ok().and_then(|v| v.trim().parse::<i64>().ok());
    let window = match o.window {
        Some(w) => Some(w),
        None => match (env_id("MUSTER_SESSION_ID"), env_id("MUSTER_CHANNEL_ID")) {
            (None, None) => None,
            (sid, ch) => {
                let snap = Snapshot::fetch(d)?;
                match sid.and_then(|sid| snap.sessions.iter().find(|s| i64::from(s.id) == sid)) {
                    Some(s) => snap.window_of(s),
                    None => ch.and_then(|ch| snap.channel(ch)).and_then(|c| c.window_id),
                }
            }
        },
    };
    let mut p = json!({ "workspace_id": ws_id, "worktree": o.worktree });
    if let Some(profile) = profile { p["account_profile"] = profile; }
    let set = |p: &mut Value, k: &str, v: Value| {
        p.as_object_mut().expect("object").insert(k.into(), v);
    };
    if let Some(n) = o.name.filter(|n| !n.trim().is_empty()) {
        set(&mut p, "name", json!(n));
    }
    if let Some(b) = o.base {
        set(&mut p, "base", json!(b));
    }
    if o.kind != "none" {
        set(&mut p, "agent", json!(o.kind));
    }
    if let Some(pr) = o.prompt {
        set(&mut p, "prompt", json!(pr));
    }
    if let Some(w) = window {
        set(&mut p, "window_id", json!(w));
    }
    if !o.agent_args.is_empty() {
        set(&mut p, "extra_args", json!(o.agent_args));
    }
    if let Some(s) = env_session() {
        set(&mut p, "from_session", json!(s));
    }
    let ch = client::rpc(d, "channel.create", p)?;
    let ch_id = ch["id"].as_i64().context("channel.create returned no id")?;
    let snap = Snapshot::fetch(d)?;
    let sess = snap.sessions.iter().filter(|s| s.channel_id == ch_id).min_by_key(|s| s.id);
    if o.json {
        print_json(&json!({ "channel": ch, "session": sess.map(|s| snap.session_json(s)) }))?;
    } else if let Some(s) = sess {
        println!("{}", s.id);
    } else if o.kind == "none" {
        eprintln!(
            "muster: created tab {ch_id} ({}) with no session; no window shows it until one starts in it",
            ch["name"].as_str().unwrap_or("?")
        );
    }
    if o.kind != "none" && sess.is_none() {
        anyhow::bail!("tab {ch_id} was created but {} did not start (see the tab's timeline)", o.kind);
    }
    Ok(())
}

// ----- events -----

/// Which events `muster events` passes on: one session and/or one tab (with both, a session
/// event must match both).
#[derive(Debug, Default, Clone, Copy)]
pub struct EventFilter {
    pub session: Option<u32>,
    pub channel: Option<i64>,
}

/// What `muster events` knows about sessions and tabs, kept current from the events, so a
/// `session_upserted` can be printed as a state change (`from -> to`) with its tab name.
#[derive(Debug, Default)]
pub struct EventTracker {
    filter: EventFilter,
    sessions: std::collections::HashMap<u32, Sess>,
    tabs: std::collections::HashMap<i64, String>,
    /// Last known tab of the `--session` session: its tab and window can close after the
    /// session itself was removed (archiving removes sessions first).
    session_tab: Option<i64>,
    /// Last known window of the `--session` session (kept after it is removed, like its tab).
    session_win: Option<i64>,
    /// Tabs of each window, from `window_upserted`, so a `window_removed` can be matched.
    windows: std::collections::HashMap<i64, Vec<i64>>,
}

/// One event, as far as `muster events` is concerned.
#[derive(Debug, PartialEq)]
pub struct Seen {
    /// Passes the filter (`--json` prints it).
    pub pass: bool,
    /// A session state change that passes: (unix ms, `id  tab/name  from -> to  detail`).
    pub change: Option<(i64, String)>,
}

impl EventTracker {
    pub fn new(snap: &Snapshot, filter: EventFilter) -> EventTracker {
        let mut t = EventTracker {
            filter,
            ..Default::default()
        };
        t.resync(snap);
        t
    }

    /// Replace what is known with a fresh snapshot (after missed events).
    pub fn resync(&mut self, snap: &Snapshot) {
        self.sessions = snap.sessions.iter().map(|s| (s.id, s.clone())).collect();
        self.note_session_tab();
        // Rebuilt from the snapshot: a tab may have changed windows while events were missed.
        self.windows.clear();
        for c in &snap.channels {
            if let Some(w) = c.window_id {
                let tabs = self.windows.entry(w).or_default();
                if !tabs.contains(&c.id) {
                    tabs.push(c.id);
                }
            }
        }
        // Names of tabs closed earlier stay, for labels of their sessions.
        self.tabs.extend(snap.channels.iter().map(|c| (c.id, c.name.clone())));
    }

    fn tab_ok(&self, ch: i64) -> bool {
        self.filter.channel.is_none_or(|c| c == ch)
    }

    /// The tab a tab or window event must concern to pass: the `--tab` one, else the
    /// `--session` session's.
    fn focus_tab(&self) -> Option<i64> {
        self.filter.channel.or(self.session_tab)
    }

    fn note_session_tab(&mut self) {
        if let Some(s) = self.filter.session.and_then(|id| self.sessions.get(&id)) {
            self.session_tab = Some(s.channel_id);
            if s.window_id.is_some() {
                self.session_win = s.window_id;
            }
        }
    }

    /// The `--session` session's own window (a tab can be in another window than its task).
    fn session_window(&self) -> Option<i64> {
        self.session_win
    }

    fn unfiltered(&self) -> bool {
        self.filter.session.is_none() && self.filter.channel.is_none()
    }

    fn label(&self, s: &Sess) -> String {
        format!("{}/{}", self.tabs.get(&s.channel_id).map_or("?", String::as_str), s.name)
    }

    /// Take one event (`{"event", "data"}`) into account.
    pub fn apply(&mut self, ev: &Value) -> Seen {
        let data = &ev["data"];
        let id = data["id"].as_i64();
        let mut change = None;
        let pass = match ev["event"].as_str().unwrap_or("") {
            "session_upserted" => {
                let Some(s) = Sess::from_value(data.clone()) else {
                    return Seen { pass: false, change };
                };
                let prev = self.sessions.get(&s.id);
                // Queued before the snapshot we already have (or a resync): nothing new, and
                // no transition that never happened.
                if prev.is_some_and(|p| s.state_since < p.state_since) {
                    return Seen { pass: false, change };
                }
                // A session moved out of (or into) the tab counts for that tab.
                let pass = self.filter.session.is_none_or(|id| id == s.id)
                    && (self.tab_ok(s.channel_id) || prev.is_some_and(|p| self.tab_ok(p.channel_id)));
                let from = prev.map(|p| p.state.clone());
                if from.as_deref() != Some(s.state.as_str()) {
                    let mut line = format!(
                        "{}  {}  {} -> {}",
                        s.id,
                        self.label(&s),
                        from.as_deref().unwrap_or("new"),
                        s.state
                    );
                    if let Some(d) = s.state_detail.as_deref().filter(|d| !d.is_empty()) {
                        line.push_str("  ");
                        line.push_str(d);
                    }
                    let at = if s.state_since > 0 { s.state_since } else { now_ms() };
                    change = Some((at, line));
                }
                self.sessions.insert(s.id, s);
                self.note_session_tab();
                pass
            }
            "session_removed" => {
                let sid = id.and_then(|i| u32::try_from(i).ok()).unwrap_or(0);
                let pass = self.filter.session.is_none_or(|id| id == sid)
                    && self.sessions.get(&sid).is_none_or(|s| self.tab_ok(s.channel_id));
                if let Some(s) = self.sessions.remove(&sid) {
                    change = Some((now_ms(), format!("{}  {}  {} -> removed", s.id, self.label(&s), s.state)));
                }
                pass
            }
            "channel_upserted" => {
                if let (Some(id), Some(name)) = (id, data["name"].as_str()) {
                    self.tabs.insert(id, name.to_string());
                }
                self.unfiltered() || self.focus_tab().is_some_and(|c| Some(c) == id)
            }
            "channel_removed" => self.unfiltered() || self.focus_tab().is_some_and(|c| Some(c) == id),
            "window_upserted" => {
                let tabs: Vec<i64> = data["channel_ids"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|v| v.as_i64()).collect())
                    .unwrap_or_default();
                let pass = self.unfiltered()
                    || self.focus_tab().is_some_and(|c| tabs.contains(&c))
                    || self.session_window().is_some_and(|w| Some(w) == id);
                // A window whose last tab just closed keeps its remembered tabs, so its coming
                // `window_removed` still matches the filter.
                if let Some(id) = id
                    && !tabs.is_empty()
                {
                    self.windows.insert(id, tabs);
                }
                pass
            }
            "window_removed" => {
                let tabs = id.and_then(|id| self.windows.remove(&id)).unwrap_or_default();
                self.unfiltered()
                    || self.focus_tab().is_some_and(|c| tabs.contains(&c))
                    || self.session_window().is_some_and(|w| Some(w) == id)
            }
            // Named agents: their record (by its session or tab) and messages to them (by the
            // receiving session). A message line shows in the human stream too.
            "agent_upserted" | "agent_removed" => {
                self.unfiltered()
                    || data["session_id"].as_u64().is_some_and(|s| self.filter.session == Some(s as u32))
                    || data["channel_id"].as_i64().is_some_and(|c| self.focus_tab() == Some(c))
            }
            "agent_message" => {
                let to = data["to_session"].as_u64().map(|s| s as u32);
                let pass = self.unfiltered()
                    || (to.is_some() && to == self.filter.session)
                    || to
                        .and_then(|s| self.sessions.get(&s))
                        .is_some_and(|s| self.filter.channel == Some(s.channel_id));
                change = Some((now_ms(), agent_message_line(data)));
                pass
            }
            "lagged" => true,
            _ => self.unfiltered(),
        };
        let change = change.filter(|_| pass);
        Seen { pass, change }
    }
}

/// `msg 12  human -> ada  origin=human hop=0  first line` (with `refused: why` or `replied`,
/// then `late reply: STATUS` once the agent answered it later).
pub fn agent_message_line(m: &Value) -> String {
    let first = m["text"].as_str().and_then(|t| t.lines().find(|l| !l.trim().is_empty())).unwrap_or("");
    let first: String = first.chars().take(80).collect();
    let mut status = match (m["refused"].as_str(), m["reply"].is_string()) {
        (Some(why), _) => format!("  refused: {why}"),
        (None, true) => "  replied".to_string(),
        _ => String::new(),
    };
    if let Some(s) = m["answer"]["status"].as_str() {
        status.push_str(&format!("  late reply: {s}"));
    }
    format!(
        "msg {}  {} -> {}  origin={} hop={}  {first}{status}",
        m["id"],
        m["from"].as_str().unwrap_or("?"),
        m["to"].as_str().unwrap_or("?"),
        m["origin"].as_str().unwrap_or("?"),
        m["hop"],
    )
}

/// `HH:MM:SS` in local time.
fn clock(ms: i64) -> String {
    let t = (ms / 1000) as libc::time_t;
    // SAFETY: localtime_r fills a tm we own.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return "--:--:--".into();
    }
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// Resolve `--tab NAME` (exact name, else unique prefix). Errors carry exit code 2.
pub fn resolve_tab(snap: &Snapshot, tab: &str) -> anyhow::Result<i64> {
    match match_tabs(snap, tab.trim()).as_slice() {
        [c] => Ok(c.id),
        [] => Err(exit(2, format!("no tab matches \"{tab}\""))),
        many => Err(exit(
            2,
            format!(
                "\"{tab}\" is ambiguous ({} tabs): {}",
                many.len(),
                many.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(", ")
            ),
        )),
    }
}

/// `muster events`: stream `GET /api/events`. Human lines per session state change, or with
/// `--json` every event line as the daemon sent it. Ends (Ok) when the daemon goes away or
/// stdout is closed.
pub fn events(d: &Discovery, as_json: bool, session: Option<&str>, tab: Option<&str>) -> anyhow::Result<()> {
    use std::io::{BufRead, Write};
    // Subscribed first, so nothing between the snapshot and the stream is lost.
    let body = client::get_stream(d.port, "/api/events", &d.token)?;
    let snap = Snapshot::fetch(d)?;
    let mut filter = EventFilter::default();
    if let Some(t) = session {
        let env = std::env::var("MUSTER_SESSION_ID").ok();
        filter.session = Some(resolve(&snap, t, env.as_deref())?.id);
    }
    if let Some(t) = tab {
        filter.channel = Some(resolve_tab(&snap, t)?);
    }
    let mut tracker = EventTracker::new(&snap, filter);
    let mut out = std::io::stdout().lock();
    for line in std::io::BufReader::new(body).lines() {
        let Ok(line) = line else { break };
        let Ok(ev) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let seen = tracker.apply(&ev);
        if ev["event"] == "lagged" {
            eprintln!("muster: missed {} events; re-synced", ev["data"]["missed"]);
            if let Ok(snap) = Snapshot::fetch(d) {
                tracker.resync(&snap);
            }
        }
        let text = if as_json {
            seen.pass.then_some(line)
        } else {
            seen.change.map(|(at, l)| format!("{}  {l}", clock(at)))
        };
        if let Some(text) = text
            && writeln!(out, "{text}").and_then(|_| out.flush()).is_err()
        {
            // The reader went away (`| head`).
            return Ok(());
        }
    }
    eprintln!("muster: the daemon stopped");
    Ok(())
}

// ----- agents (PLAN.md §10) -----

/// `muster agent new` / `edit` options.
fn profile_records(d: &Discovery) -> anyhow::Result<Vec<crate::account_profiles::AccountProfile>> {
    Ok(serde_json::from_value(client::rpc(d, "account_profile.list", json!({}))?)?)
}

fn profile_choice(d: &Discovery, input: &str) -> anyhow::Result<Value> {
    if input.eq_ignore_ascii_case("default") { return Ok(json!("default")); }
    let profile = profile_records(d)?.into_iter()
        .find(|p| p.name.eq_ignore_ascii_case(input) || p.id.to_string() == input)
        .with_context(|| format!("no Claude profile named {input}; see `muster profile ls`"))?;
    Ok(json!(profile.id))
}

pub fn profile_list(d: &Discovery, json_output: bool) -> anyhow::Result<()> {
    let profiles = profile_records(d)?;
    if json_output { println!("{}", serde_json::to_string_pretty(&profiles)?); }
    else if profiles.is_empty() { println!("No Claude profiles registered. Set up a directory in Claude Code, then use `muster profile add NAME DIRECTORY`."); }
    else {
        for p in profiles {
            println!("{}\t{}\t{}\t{}{}", p.id, p.name, if p.enabled { "enabled" } else { "disabled" }, p.config_dir,
                if p.is_default { "\tdefault" } else { "" });
        }
    }
    Ok(())
}

pub fn profile_add(d: &Discovery, name: &str, directory: &std::path::Path) -> anyhow::Result<()> {
    // Only resolve the directory itself; its contents are Claude Code's responsibility.
    let directory = crate::paths::expand_tilde(&directory.to_string_lossy());
    let directory = crate::account_profiles::config_directory(&if directory.is_absolute() {
        directory.to_string_lossy().into_owned()
    } else { std::env::current_dir()?.join(directory).to_string_lossy().into_owned() })?;
    let p = client::rpc(d, "account_profile.create", json!({"name": name, "config_dir": directory}))?;
    println!("Registered {} ({}). Sign in and verify the account inside Claude Code; Muster has not checked or changed authentication.\nRun `muster skills install` to give this profile's sessions Muster's agent skills.", p["name"].as_str().unwrap_or(name), p["id"]);
    // Muster's daemon decides with its own HOME; this shell's HOME is usually the same.
    let shell_env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    if crate::account_profiles::launch_home(&shell_env)
        .is_some_and(|home| crate::account_profiles::is_default_folder(std::path::Path::new(&directory), &home))
    {
        println!("This is Claude Code's default folder (~/.claude for this shell's HOME). When Muster runs with the same HOME, its sessions start without CLAUDE_CONFIG_DIR, so Claude Code uses ~/.claude and ~/.claude.json. Sign in to it with plain `claude` (or `env -u CLAUDE_CONFIG_DIR claude`), never `CLAUDE_CONFIG_DIR=~/.claude claude`. While it is enabled it is Default: sessions without a profile, and choices of `default`, use it.");
    }
    Ok(())
}

pub fn profile_update(d: &Discovery, profile: &str, name: Option<String>, enabled: Option<bool>) -> anyhow::Result<()> {
    let id = profile_choice(d, profile)?.as_i64().context("Default is Claude Code's default folder (~/.claude), not an editable profile; register ~/.claude as a profile to name it")?;
    let p = client::rpc(d, "account_profile.update", json!({"id": id, "name": name, "enabled": enabled}))?;
    println!("{}: {}. Running sessions are unchanged.", p["name"].as_str().unwrap_or(profile), if p["enabled"] == true { "enabled" } else { "disabled" });
    Ok(())
}

pub fn profile_default(d: &Discovery, path: &std::path::Path, profile: &str) -> anyhow::Result<()> {
    let choice = profile_choice(d, profile)?;
    let path = std::fs::canonicalize(path)?;
    let ws = client::rpc(d, "workspace.add", json!({"path": path}))?;
    client::rpc(d, "workspace.set_account_profile", json!({"id": ws["id"], "account_profile": choice}))?;
    println!("New Claude sessions in {} will default to {profile}. Existing sessions retain their selection.", path.display());
    Ok(())
}

fn usage_age(ms: i64, now: i64) -> String {
    let m = (now - ms).max(0) / 60_000;
    match m {
        0 => "just now".into(),
        m if m < 60 => format!("{m} min ago"),
        m if m < 48 * 60 => format!("{} h ago", m / 60),
        m => format!("{} days ago", m / (24 * 60)),
    }
}

fn usage_cell(w: &Value) -> String {
    let at = |s: i64| jiff::Timestamp::from_second(s).map(|t| t.to_zoned(jiff::tz::TimeZone::system())
        .strftime("%a %H:%M").to_string()).unwrap_or_default();
    let pct = w["used_percentage"].as_f64().map(|v| format!("{}%", v.round() as i64)).unwrap_or_default();
    let resets = w["resets_at"].as_i64().map(at).unwrap_or_default();
    match w["status"].as_str().unwrap_or("unknown") {
        "current" => format!("{pct}, resets {resets}"),
        "stale" => format!("{pct} (stale), resets {resets}"),
        "unconfirmed" => format!("{pct} (not confirmed fresh)"),
        "reset" => format!("unknown (reset {resets})"),
        _ => "unknown".into(),
    }
}

/// One Antigravity window (`antigravity_usage.get`) for `muster profile usage`.
fn antigravity_cell(w: &Value, now: i64) -> String {
    let at = |s: i64| jiff::Timestamp::from_second(s).map(|t| t.to_zoned(jiff::tz::TimeZone::system())
        .strftime("%a %H:%M").to_string()).unwrap_or_default();
    let Some(used) = w["used_percentage"].as_f64() else { return "unknown".into() };
    let pct = format!("{}%", used.round() as i64);
    let stale = w["observed_at"].as_i64().is_none_or(|t| now - t > crate::usage::STALE_AFTER_MS);
    match w["resets_at"].as_i64() {
        Some(r) if r * 1000 <= now => format!("unknown (reset {})", at(r)),
        Some(r) if stale => format!("{pct} (stale), resets {}", at(r)),
        Some(r) => format!("{pct}, resets {}", at(r)),
        None if stale => format!("{pct} (stale)"),
        None => pct,
    }
}

/// The Antigravity pools as a table after Claude's (nothing when no tab has reported any).
fn print_antigravity_usage(agy: &Value, now: i64) {
    let Some(pools) = agy["pools"].as_array().filter(|p| !p.is_empty()) else { return };
    let mut table = vec![["Antigravity".to_string(), "5-hour".into(), "Weekly".into(), "Last observed".into()]];
    for p in pools {
        let empty = Vec::new();
        let windows = p["windows"].as_array().unwrap_or(&empty);
        let cell = |minutes: i64| windows.iter().find(|w| w["window_minutes"].as_i64() == Some(minutes))
            .map_or_else(|| "unknown".into(), |w| antigravity_cell(w, now));
        let seen = windows.iter().filter_map(|w| w["observed_at"].as_i64()).max()
            .map_or_else(|| "never".into(), |t| usage_age(t, now));
        table.push([p["name"].as_str().unwrap_or("?").to_string(), cell(300), cell(10080), seen]);
    }
    let width = |i: usize| table.iter().map(|r| r[i].chars().count()).max().unwrap_or(0);
    let (w0, w1, w2) = (width(0), width(1), width(2));
    println!();
    for r in &table {
        println!("{:w0$}  {:w1$}  {:w2$}  {}", r[0], r[1], r[2], r[3]);
    }
    println!("Antigravity's figures are what agy last told its tabs in Muster; a pool shows once a tab has reported it.");
}

pub fn profile_usage(d: &Discovery, json_output: bool) -> anyhow::Result<()> {
    let mut u = client::rpc(d, "account_usage.get", json!({}))?;
    // An older backend has no Antigravity figures: then there are none to show.
    let agy = client::rpc(d, "antigravity_usage.get", json!({})).unwrap_or(Value::Null);
    if json_output {
        if let Some(o) = u.as_object_mut() {
            o.insert("antigravity".into(), agy);
        }
        println!("{}", serde_json::to_string_pretty(&u)?);
        return Ok(());
    }
    let now = crate::model::now_ms();
    let empty = Vec::new();
    let rows = u["rows"].as_array().unwrap_or(&empty);
    let mut table = vec![["Profile".to_string(), "5-hour".into(), "Weekly".into(), "Last observed".into()]];
    for r in rows {
        let mut name = r["name"].as_str().unwrap_or("?").to_string();
        if let Some(why) = r["ineligible_reason"].as_str() { name.push_str(&format!(" (can't start: {why})")); }
        let shared: Vec<&str> = r["same_account_as"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        if !shared.is_empty() { name.push_str(&format!(" [same account as {}]", shared.join(", "))); }
        let seen = ["five_hour", "seven_day"].iter().filter_map(|w| r[*w]["observed_at"].as_i64()).max()
            .map(|t| usage_age(t, now))
            .or_else(|| ["five_hour", "seven_day"].iter().filter_map(|w| r[*w]["reported_at"].as_i64()).max()
                .map(|t| format!("reported {}, freshness unknown", usage_age(t, now))))
            .unwrap_or_else(|| "never".into());
        table.push([name, usage_cell(&r["five_hour"]), usage_cell(&r["seven_day"]), seen]);
    }
    let width = |i: usize| table.iter().map(|r| r[i].chars().count()).max().unwrap_or(0);
    let (w0, w1, w2) = (width(0), width(1), width(2));
    for r in &table {
        println!("{:w0$}  {:w1$}  {:w2$}  {}", r[0], r[1], r[2], r[3]);
    }
    match (u["suggestion"].as_object(), u["no_suggestion"].as_str()) {
        (Some(s), _) => println!("\nSuggested for a new task: {}. {}", s["name"].as_str().unwrap_or("?"), s["reason"].as_str().unwrap_or("")),
        (None, Some(why)) => println!("\nNo suggestion: {why}"),
        _ => {}
    }
    println!("Usage comes from Claude Code's status line in sessions Muster started; an account nobody used here stays unknown.");
    print_antigravity_usage(&agy, now);
    Ok(())
}

pub fn profile_same_account(d: &Discovery, profile: &str, other: Option<&str>) -> anyhow::Result<()> {
    let id = profile_choice(d, profile)?.as_i64().context("Default joins an account by registering its folder (~/.claude) as a profile")?;
    let with = other.map(|o| profile_choice(d, o)?.as_i64()
        .context("Default joins an account by registering its folder (~/.claude) as a profile")).transpose()?;
    let p = client::rpc(d, "account_profile.same_account", json!({"id": id, "with": with}))?;
    match other {
        Some(o) => println!("{} and {o} now count as one Claude account: one set of limits.", p["name"].as_str().unwrap_or(profile)),
        None => println!("{} is its own Claude account again.", p["name"].as_str().unwrap_or(profile)),
    }
    Ok(())
}

pub fn profile_login_changed(d: &Discovery, profile: &str) -> anyhow::Result<()> {
    let choice = profile_choice(d, profile)?;
    client::rpc(d, "account_profile.login_changed", json!({"account_profile": choice}))?;
    println!("Forgot {profile}'s usage and same-account setting. New usage appears after its next session gets a reply.");
    Ok(())
}

/// `muster agent edit --profile`'s companions (docs/CLI.md).
#[derive(Debug)]
pub struct SwitchOpts {
    pub now: bool,
    pub save_notes: bool,
    pub reason: Option<String>,
}

impl Default for SwitchOpts {
    fn default() -> Self {
        SwitchOpts { now: false, save_notes: false, reason: None }
    }
}

/// The `agent.update` fields for a move (`account_profile`: the profile it moves to, resolved):
/// with one, when it applies and whether to ask for notes first; with `--now` alone, apply the
/// move already waiting.
pub fn move_params(o: &SwitchOpts, account_profile: Option<Value>) -> Value {
    let mut p = json!({});
    match account_profile {
        Some(to) => {
            p["account_profile"] = to;
            p["now"] = json!(o.now);
            p["save_notes"] = json!(o.save_notes);
            if let Some(r) = &o.reason {
                p["handoff_reason"] = json!(r);
            }
        }
        None if o.now => p["now"] = json!(true),
        None => {}
    }
    p
}

pub struct AgentOpts {
    /// `agent new`: the profile it is pinned to; `agent edit`: the profile it moves to.
    pub profile: Option<String>,
    pub switch: SwitchOpts,
    pub provider: Option<String>,
    pub name: String,
    pub kind: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub persona: Option<String>,
    pub accepts: Option<String>,
    pub autostart: Option<bool>,
    /// `--sleep-after`: minutes, a duration (`90m`, `2h`), or `off`.
    pub sleep_after: Option<String>,
    /// `agent edit --self-handoff on|off`.
    pub self_handoff: Option<bool>,
    /// `agent edit --tools-up-front on|off`.
    pub tools_up_front: Option<bool>,
    /// `agent edit --lead on|off` for Claude, Codex and Antigravity agents.
    pub lead: Option<bool>,
    pub merge_pr: Option<bool>,
    pub claude_mode: Option<String>,
    pub codex_sandbox: Option<String>,
    pub antigravity_mode: Option<String>,
}

/// `--sleep-after`: `off`, minutes (`45`), or a duration in minutes or hours (`90m`, `2h`).
pub fn parse_sleep_after(s: &str) -> anyhow::Result<u32> {
    let t = s.trim().to_ascii_lowercase();
    if matches!(t.as_str(), "off" | "never" | "0") {
        return Ok(0);
    }
    let (num, mult) = match t.strip_suffix('h') {
        Some(n) => (n, 60),
        None => (t.strip_suffix("min").or_else(|| t.strip_suffix('m')).unwrap_or(&t), 1),
    };
    let n: u32 = num.trim().parse().map_err(|_| anyhow::anyhow!("--sleep-after: minutes (45), 90m, 2h or off, not `{s}`"))?;
    let m = n.checked_mul(mult).ok_or_else(|| anyhow::anyhow!("--sleep-after: too long"))?;
    crate::sleep::check_after(Some(m))?;
    Ok(m)
}

impl AgentOpts {
    /// The request fields both RPCs share. Creation and edits without `--kind` fill in the
    /// Claude and Codex modes from `base`, with Muster defaults for a new agent. With `--kind`,
    /// the daemon maps the destination mode before applying the flags supplied here.
    fn params(&self, base: Option<&Value>) -> anyhow::Result<Value> {
        let mut p = json!({ "name": self.name });
        let mut set = |k: &str, v: Value| {
            p[k] = v;
        };
        if let Some(k) = &self.kind {
            set("kind", json!(k));
        }
        if let Some(pr) = &self.provider {
            set("provider", json!(pr));
        }
        if let Some(m) = &self.model {
            set("model", json!(m));
        }
        if let Some(e) = &self.effort {
            set("effort", json!(e));
        }
        if let Some(t) = &self.persona {
            set("persona", json!(t));
        }
        if let Some(a) = &self.accepts {
            set("accepts", json!(crate::agents::parse_accepts(a)?));
        }
        if let Some(a) = self.autostart {
            set("autostart", json!(a));
        }
        if let Some(a) = &self.sleep_after {
            set("sleep_after_min", json!(parse_sleep_after(a)?));
        }
        if let Some(on) = self.tools_up_front {
            set("tools_up_front", json!(on));
        }
        if let Some(on) = self.self_handoff {
            set("self_handoff", json!(on));
        }
        if let Some(on) = self.merge_pr { set("merge_pr", json!(on)); }
        if let Some(on) = self.lead {
            set("lead", json!(on));
        }
        // Granting self handoff, turning on tools up front or making a lead agent inside a Muster
        // session is refused: say whose call it is (`agent.update`).
        if (self.self_handoff.is_some() || self.tools_up_front.is_some() || self.lead.is_some() || self.merge_pr.is_some())
            && let Some(id) = env_session()
        {
            set("from_session", json!(id));
        }
        if self.claude_mode.is_some() || self.codex_sandbox.is_some() || self.antigravity_mode.is_some() {
            let mut permissions = json!({});
            if let Some(base) = base {
                permissions["claude_mode"] = json!(base["claude_mode"].as_str().unwrap_or("auto"));
                permissions["codex_sandbox"] = json!(base["codex_sandbox"].as_str().unwrap_or("workspace_write"));
            }
            if let Some(mode) = &self.claude_mode {
                permissions["claude_mode"] = json!(mode);
            }
            if let Some(sandbox) = &self.codex_sandbox {
                permissions["codex_sandbox"] = json!(sandbox);
            }
            if let Some(mode) = &self.antigravity_mode {
                permissions["antigravity_mode"] = json!(mode.replace('-', "_"));
            }
            set("permissions", permissions);
        }
        Ok(p)
    }
}

fn print_agent(verb: &str, b: &Value, name: &str) {
    println!(
        "{verb} {} ({}{}, accepts {}{}): home {}",
        b["name"].as_str().unwrap_or(name),
        b["kind"].as_str().unwrap_or("?"),
        if b["provider"] == "openrouter" { " on OpenRouter, pay per use" } else { "" },
        b["accepts_origins"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join(","))
            .unwrap_or_default(),
        if b["autostart"] == true { ", autostart" } else { "" },
        b["home_dir"].as_str().unwrap_or("?")
    );
    if b["self_handoff"] == true {
        println!(
            "  may start itself fresh from a handoff file (`muster start-fresh`, at most one every {} minutes)",
            crate::self_handoff::MIN_GAP_MS / 60_000
        );
    }
    if let Some(m) = b["sleep_after_min"].as_u64() {
        println!("  sleeps after {} idle; a message sent with wake on wakes it", crate::cache::idle_text(m as i64 * 60_000));
    }
}

/// `muster agent new`.
pub fn agent_new(d: &Discovery, o: AgentOpts) -> anyhow::Result<()> {
    anyhow::ensure!(o.profile.is_none() || o.kind.as_deref().unwrap_or("claude") == "claude", "--profile needs --kind claude");
    let mut params = o.params(Some(&Value::Null))?;
    if let Some(profile) = &o.profile { params["account_profile"] = profile_choice(d, profile)?; }
    let b = client::rpc(d, "agent.create", params)?;
    print_agent("agent", &b, &o.name);
    Ok(())
}

/// `muster agent edit`.
pub fn agent_edit(d: &Discovery, overwrite_hand_edits: bool, o: AgentOpts) -> anyhow::Result<()> {
    let base = if o.kind.is_none()
        && (o.claude_mode.is_some() || o.codex_sandbox.is_some() || o.antigravity_mode.is_some())
        && (o.claude_mode.is_none() || o.codex_sandbox.is_none())
    {
        let list = client::rpc(d, "agent.list", json!({}))?;
        list.as_array()
            .and_then(|l| l.iter().find(|a| a["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(&o.name))))
            .map(|a| a["permissions"].clone())
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let mut params = o.params(o.kind.is_none().then_some(&base))?;
    if overwrite_hand_edits { params["overwrite_hand_edits"] = json!(true); }
    let to = o.profile.as_deref().map(|p| profile_choice(d, p)).transpose()?;
    if let Value::Object(m) = move_params(&o.switch, to) {
        params.as_object_mut().expect("an object").extend(m);
    }
    // Asking an agent to save notes, or switching its kind, is the human's: say whose call it is.
    if (o.switch.save_notes || o.kind.is_some()) && let Some(id) = env_session() {
        params["from_session"] = json!(id);
    }
    let b = client::rpc(d, "agent.update", params)?;
    print_agent("updated", &b, &o.name);
    if let Some(note) = b["persona_note"].as_str() { println!("  {note}"); }
    if let Some(line) = switch_line(b["name"].as_str().unwrap_or(&o.name), &b["switch"]) {
        println!("  {line}");
    }
    if let Some(line) = kind_switch_line(b["name"].as_str().unwrap_or(&o.name), &b["kind_switch"]) {
        println!("  {line}");
    }
    Ok(())
}

/// What `agent.update`'s `kind_switch` says happened to a CLI switch, in one line.
pub fn kind_switch_line(name: &str, ks: &Value) -> Option<String> {
    let to = match ks["to"].as_str()? {
        "antigravity" => "Antigravity",
        "claude" => "Claude",
        "codex" => "Codex",
        other => other,
    };
    let what = match ks["outcome"].as_str() {
        Some("restarted") => format!("{name} switched to {to} now: a new conversation started there."),
        Some("busy") => match ks["why"].as_str() {
            Some(why) => format!("{name} can't restart now ({why}), so it switches to {to} at its next start."),
            None => format!("{name} isn't idle, so it switches to {to} at its next start."),
        },
        Some("replaced") => format!("Another change to {name} came first. Check its current CLI before restarting."),
        Some("failed") => format!("{name} didn't restart: {}. It switches to {to} at its next start.",
            ks["error"].as_str().unwrap_or("unknown error")),
        _ if ks["now"] == true || ks["running"] == false => format!("{name} isn't running, so it starts as {to} next \
            time (a new conversation; memory/ and its schedules stay)."),
        _ => format!("{name} switches to {to} at its next start (a new conversation; memory/ and its schedules stay). \
            Until then it keeps running as it is: `muster agent edit {name} --kind {} --now` restarts it now if it is idle.",
            ks["to"].as_str().unwrap_or("")),
    };
    let kept: Vec<&str> = ks["kept_aside"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    Some(if kept.is_empty() { what } else { format!("{what} Old persona file kept as {}.", kept.join(", ")) })
}

/// What `agent.update`'s `switch` says happened to a move to another account, in a line.
pub fn switch_line(name: &str, sw: &Value) -> Option<String> {
    let to = sw["to"].as_str()?;
    let notes = match (sw["notes"].as_str(), sw["notes_skipped"].as_str()) {
        (Some("asked"), _) => format!(" Asked it to save notes first (it has up to {} minutes).",
            crate::agents::SAVE_NOTES_WAIT.as_secs() / 60),
        (_, Some("at_limit")) => " Save notes skipped: its current account is at its limit.".into(),
        (_, Some("busy")) if sw["now"] != true => " Save notes skipped: it isn't idle.".into(),
        _ => String::new(),
    };
    let what = match sw["outcome"].as_str() {
        Some("restarted") => format!("{name} moved to {to} now: a new conversation started there."),
        Some("busy") => match sw["why"].as_str() {
            Some(why) => format!("{name} can't restart now ({why}), so it moves to {to} at its next start."),
            None => format!("{name} isn't idle, so it moves to {to} at its next start."),
        },
        Some("replaced") => format!("A newer move of {name} replaced this one."),
        Some("after_notes") => format!("Muster waits for {name}'s reply, then restarts it on {to} if it is idle; otherwise it \
            moves at its next start."),
        Some("failed") => format!("{name} didn't restart: {}. The move to {to} still waits.",
            sw["error"].as_str().unwrap_or("unknown error")),
        // No run to restart (`--now` asked, or not).
        _ if sw["now"] == true || sw["running"] == false => format!("{name} isn't running, so it moves to {to} at its next \
            start (a new conversation; memory/ comes along)."),
        _ => format!("{name} moves to {to} at its next start (a new conversation; memory/ comes along). Until then it keeps \
            running on its current account: `muster agent edit {name} --now` moves it now if it is idle."),
    };
    Some(format!("{what}{notes}"))
}

pub fn agent_context(d: &Discovery, names: &[String], as_json: bool, mut out: impl std::io::Write) -> anyhow::Result<()> {
    let rows = client::rpc(d, "agent.context", json!({"names": names}))?;
    if as_json {
        serde_json::to_writer_pretty(&mut out, &rows)?;
        writeln!(out)?;
        return Ok(());
    }
    for row in rows.as_array().context("expected agent context rows")? {
        let number = |key: &str| row[key].as_u64().map_or_else(|| "-".into(), |n| n.to_string());
        writeln!(out, "{}  {}  {}  tokens={}  window={}  context_at={}  last_active_at={}  session={}",
            row["name"].as_str().unwrap_or("?"), row["kind"].as_str().unwrap_or("?"), row["state"].as_str().unwrap_or("?"),
            number("context_tokens"), number("context_window_size"), number("context_at"), number("last_active_at"), number("session_id"))?;
    }
    Ok(())
}

/// `muster agent ls`: `NAME  KIND  MODEL  ACCEPTS  SELF-HANDOFF  SESSION  STATE`.
pub fn agent_ls(d: &Discovery, as_json: bool) -> anyhow::Result<()> {
    let mut v = client::rpc(d, "agent.list", json!({}))?;
    if as_json {
        for a in v.as_array_mut().into_iter().flatten() {
            if let Some(name) = a["name"].as_str().map(str::to_string) {
                crate::links::add(a, crate::links::agent(&name), &name);
            }
        }
        return print_json(&v);
    }
    let list = v.as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        println!("no agents (`muster agent new <name>` creates one)");
        return Ok(());
    }
    let s = |b: &Value, k: &str| b[k].as_str().unwrap_or("-").to_string();
    let rows: Vec<Vec<Cell>> = list
        .iter()
        .map(|b| {
            let accepts = b["accepts_origins"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join(","))
                .unwrap_or_default();
            // An asleep agent's session has exited: say asleep, not stopped.
            let state = if b["asleep"] == true { "asleep".to_string() } else { s(b, "state") };
            vec![
                Cell::plain(s(b, "name")),
                Cell::plain(match b["provider"].as_str() {
                    Some("openrouter") => format!("{}·openrouter", s(b, "kind")),
                    _ => s(b, "kind"),
                }),
                Cell::plain(s(b, "model")),
                Cell::plain(accepts),
                Cell::plain(if b["self_handoff"] == true { "on" } else { "-" }.to_string()),
                Cell::plain(b["session_id"].as_u64().map_or("-".into(), |i| i.to_string())),
                Cell {
                    color: state_color(&state),
                    text: state,
                },
            ]
        })
        .collect();
    print!(
        "{}",
        render_table(
            Some(&["NAME", "KIND", "MODEL", "ACCEPTS", "SELF-HANDOFF", "SESSION", "STATE"]),
            &rows,
            term_width(),
            use_color()
        )
    );
    for line in list.iter().filter_map(queue_wait_line) {
        println!("{line}");
    }
    Ok(())
}

/// Under `muster agent ls`: an agent with prompts waiting, and why they wait.
fn queue_wait_line(a: &Value) -> Option<String> {
    let n = a["queued"].as_u64().filter(|n| *n > 0)?;
    let name = a["name"].as_str().unwrap_or("?");
    let prompts = if n == 1 { "1 prompt waits".to_string() } else { format!("{n} prompts wait") };
    Some(match a["queue_waits"].as_str() {
        Some(why) => format!("{name}: {prompts}: {why}"),
        None => format!("{name}: {prompts} to be typed"),
    })
}

/// `muster agent sleep`: stop an idle agent's process now; a message sent with wake on wakes it.
pub fn agent_sleep(d: &Discovery, name: &str) -> anyhow::Result<()> {
    let a = client::rpc_with_timeout(d, "agent.sleep", json!({ "name": name }), Duration::from_secs(30))?;
    println!("{} is asleep; a message sent with wake on wakes it", a["name"].as_str().unwrap_or(name));
    Ok(())
}

pub fn agent_rm(d: &Discovery, name: &str) -> anyhow::Result<()> {
    let r = client::rpc(d, "agent.remove", json!({ "name": name }))?;
    println!(
        "removed agent {} (its home folder {} is kept)",
        r["removed"]["name"].as_str().unwrap_or(name),
        r["removed"]["home_dir"].as_str().unwrap_or("?")
    );
    Ok(())
}

/// `muster agent start`'s line for the `agent.start` result `r`: the session id, and whether it
/// woke the agent into its conversation (a re-read) or into a new one (`--fresh`: none).
fn agent_start_line(r: &Value, fresh: bool) -> String {
    let id = r["session"]["id"].as_u64().unwrap_or(0);
    // An older daemon doesn't send `new_conversation`: `--fresh` always starts a new one, and an
    // agent left without a saved conversation (a pending account move cleared it) does too.
    let new_conversation = r["new_conversation"].as_bool().unwrap_or(fresh || r["agent"]["resumable"] == false);
    if r["woke"] == true && new_conversation {
        format!("{id} (woke it into a new conversation: its old one is not re-read)")
    } else if r["woke"] == true {
        format!("{id} (woke it: it re-reads its conversation)")
    } else if r["started"] == true {
        id.to_string()
    } else {
        format!("{id} (already running)")
    }
}

/// `muster agent start`: prints the session id (like `muster new`).
pub fn agent_start(d: &Discovery, name: &str, fresh: bool) -> anyhow::Result<()> {
    let r = client::rpc_with_timeout(d, "agent.start", json!({ "name": name, "fresh": fresh }), Duration::from_secs(30))?;
    println!("{}", agent_start_line(&r, fresh));
    if let Some(line) = kept_prompts_line(&r, fresh) {
        println!("{line}");
    }
    if r["provider_pending"] == true {
        eprintln!(
            "note: it still runs on {}; its new provider applies when it restarts (`muster agent start {name} --fresh`, or stop and start it)",
            r["session"]["provider"].as_str().unwrap_or("its old provider")
        );
    }
    Ok(())
}

/// After `muster agent start --fresh`: the prompts waiting for it (those kept from before the
/// start among them) go into the new conversation.
fn kept_prompts_line(r: &Value, fresh: bool) -> Option<String> {
    let n = r["queued_prompts"].as_u64().filter(|n| fresh && *n > 0)?;
    let what = if n == 1 { "1 prompt waits".to_string() } else { format!("{n} prompts wait") };
    Some(format!("{what}: typed into the new conversation once it is ready (`muster queue {}` lists them)",
        r["session"]["id"].as_u64().unwrap_or(0)))
}

/// `muster ask`: `agent.ask` (waits for the reply), prints the reply. Exit 124 on timeout; 1
/// when the agent stopped without answering (a prompt for the human, an error) or exited.
pub fn ask(d: &Discovery, agent: &str, words: &[String], timeout: u64, as_json: bool) -> anyhow::Result<()> {
    let text = send_text(words, || {
        let stdin = std::io::stdin();
        if stdin.is_terminal() {
            eprintln!("muster: reading the question from stdin (end with Ctrl-D)");
        }
        let mut s = String::new();
        stdin.lock().read_to_string(&mut s)?;
        Ok(s)
    })?;
    let timeout = timeout.min(1800);
    // Inside a muster session the ask is that session's (an agent's goes through ask_agent).
    let r = client::rpc_with_timeout(
        d,
        "agent.ask",
        json!({
            "agent": agent,
            "text": text,
            "timeout_ms": timeout * 1000,
            "from_session": env_session(),
        }),
        Duration::from_secs(timeout + 30),
    )?;
    if as_json {
        print_json(&r)?;
    } else if let Some(reply) = r["reply"].as_str() {
        println!("{reply}");
    } else if let Some(tail) = r["unattributed_output"].as_str() {
        eprintln!("muster: {agent} reported no reply for this message; the end of its terminal (may belong to another prompt):");
        println!("{tail}");
        return Ok(());
    }
    if r["timed_out"] == true {
        return Err(exit(124, format!("no reply from {agent} within {timeout}s (msg {})", r["msg_id"])));
    }
    if r["reply"].is_null() {
        return Err(exit(
            1,
            format!(
                "{agent} stopped without a reply: {}{}",
                r["state"].as_str().unwrap_or("?"),
                r["detail"].as_str().map(|d| format!(" ({d})")).unwrap_or_default()
            ),
        ));
    }
    Ok(())
}

/// `muster reply`: inside an agent's session, its MCP `reply` (answer message `msg_id` later),
/// called with the session's own token: never on another session's behalf. Prints how it
/// reached the asker; exit 1 when the delivery was refused.
pub fn reply(d: &Discovery, msg_id: i64, words: &[String], wake: bool, as_json: bool) -> anyhow::Result<()> {
    if env_session().is_none() {
        anyhow::bail!("muster reply runs inside an agent's session (it answers a message Muster delivered to that agent)");
    }
    let Some(token) = crate::hookcmd::session_token() else {
        // Codex hides *TOKEN* variables from the commands it runs.
        anyhow::bail!(
            "this shell can't see its session's token (Codex hides *TOKEN* variables from its commands): use the muster MCP tool `reply` instead"
        );
    };
    let text = send_text(words, || {
        let mut s = String::new();
        std::io::stdin().lock().read_to_string(&mut s)?;
        Ok(s)
    })?;
    let r = session_tool(d, &token, "reply", json!({"msg_id": msg_id, "text": text, "wake": wake}))?;
    if as_json {
        print_json(&r)?;
    } else {
        println!("{}", r["note"].as_str().unwrap_or("replied"));
    }
    if !r["delivered"].as_bool().unwrap_or(false) && r["status"] != "pending" {
        return Err(exit(1, format!("message {msg_id}: reply kept, not delivered ({})", r["status"].as_str().unwrap_or("?"))));
    }
    Ok(())
}

/// Call this session's MCP tool `name` with its own token (`muster reply`, `muster start-fresh`).
/// The tool's JSON result; its error text as the error.
fn session_tool(d: &Discovery, token: &str, name: &str, arguments: Value) -> anyhow::Result<Value> {
    let body = serde_json::to_vec(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": name, "arguments": arguments},
    }))?;
    let (status, resp) = client::request(d.port, "POST", "/mcp", Some(token), Some(&body), std::time::Duration::from_secs(120))?;
    if status != 200 {
        anyhow::bail!("Muster refused the session's token (HTTP {status}): run this in the agent's own terminal");
    }
    let v: Value = serde_json::from_slice(&resp).map_err(|e| anyhow::anyhow!("invalid reply from Muster: {e}"))?;
    if let Some(e) = v.get("error") {
        anyhow::bail!("{}", e["message"].as_str().unwrap_or("the call failed"));
    }
    let out = v["result"]["content"][0]["text"].as_str().unwrap_or("");
    if v["result"]["isError"].as_bool().unwrap_or(false) {
        anyhow::bail!("{out}");
    }
    Ok(serde_json::from_str(out).unwrap_or(Value::Null))
}

/// `muster start-fresh FILE`: inside a named agent's session, its MCP `start_fresh` (src/self_handoff.rs),
/// with the session's own token: only ever for that agent itself. Prints what happens next.
pub fn start_fresh(d: &Discovery, file: &std::path::Path, as_json: bool) -> anyhow::Result<()> {
    if env_session().is_none() {
        anyhow::bail!("muster start-fresh runs inside a named agent's session (it starts that agent fresh)");
    }
    let Some(token) = crate::hookcmd::session_token() else {
        anyhow::bail!("this shell can't see its session's token: use the muster MCP tool `start_fresh` instead");
    };
    // Relative to where it is run, which the daemon can't see.
    let file = std::path::absolute(file).map_err(|e| anyhow::anyhow!("{}: {e}", file.display()))?;
    let r = session_tool(d, &token, crate::self_handoff::TOOL, json!({"file": file}))?;
    if as_json {
        print_json(&r)?;
    } else {
        println!("{}", r["note"].as_str().unwrap_or("asked for a fresh start"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent_opts(lead: Option<bool>) -> AgentOpts {
        AgentOpts {
            profile: None, switch: SwitchOpts::default(), provider: None, name: "alpha".into(), kind: None, model: None,
            effort: None, persona: None, accepts: None, autostart: None, sleep_after: None, self_handoff: None,
            tools_up_front: None, lead, merge_pr: None, claude_mode: None, codex_sandbox: None, antigravity_mode: None,
        }
    }

    #[test]
    fn partial_cli_permissions_use_auto_for_new_agents_and_preserve_existing_modes() {
        let mut opts = agent_opts(None);
        opts.codex_sandbox = Some("read_only".into());
        assert_eq!(opts.params(Some(&Value::Null)).unwrap()["permissions"]["claude_mode"], "auto");
        let saved = json!({"claude_mode": "default"});
        assert_eq!(opts.params(Some(&saved)).unwrap()["permissions"]["claude_mode"], "default");
    }

    #[tokio::test]
    async fn agent_edit_kind_switch_applies_only_explicit_permission_flags() {
        use crate::agents;
        use crate::hub::{Hub, HubConfig};
        use crate::model::{AntigravityMode, ClaudeMode, CodexSandbox};
        use crate::store::Store;

        for (name, claude_flag, expected) in [
            ("alpha", None, ClaudeMode::Plan),
            ("beta", Some("auto"), ClaudeMode::Auto),
        ] {
            let store = Store::open_memory().unwrap();
            let mut tab = crate::mcp::guard::test_channel(0);
            tab.workspace_id = store.insert_workspace("repo", "/w/repo", false, 0).unwrap();
            tab.permissions.antigravity_mode = AntigravityMode::Plan;
            tab.permissions.codex_sandbox = CodexSandbox::ReadOnly;
            let tab_id = store.insert_channel(&tab).unwrap();
            let hub = Hub::new(HubConfig {
                port: 0, client_token: "test".into(), muster_bin: "/bin/true".into(),
                terminal_host: None, openrouter_key: None,
            }, store).unwrap();
            let a = agents::create(&hub, serde_json::from_value(json!({
                "name": name, "kind": "antigravity", "permissions": tab.permissions,
            })).unwrap()).unwrap();
            hub.agents().update(hub.store(), a.id, |a| a.channel_id = Some(tab_id)).unwrap();

            let mut opts = agent_opts(None);
            opts.name = name.into();
            opts.kind = Some("claude".into());
            opts.codex_sandbox = Some("workspace_write".into());
            opts.claude_mode = claude_flag.map(str::to_owned);
            let mut req: agents::AgentUpdate = serde_json::from_value(opts.params(None).unwrap()).unwrap();
            req.by_owner = true;
            let updated = agents::update_full(&hub, req, false).unwrap().agent;
            for permissions in [updated.permissions, hub.channel(tab_id).unwrap().permissions] {
                assert_eq!(permissions.claude_mode, expected);
                assert_eq!(permissions.codex_sandbox, CodexSandbox::WorkspaceWrite);
                assert_eq!(permissions.antigravity_mode, AntigravityMode::Plan);
            }
        }
    }

    /// `muster agent edit NAME --lead on|off` sends `lead` (and, inside a Muster tab, the session
    /// that asked, so the backend refuses turning it on there).
    #[test]
    fn agent_edit_sends_lead() {
        let mut opts = agent_opts(None);
        opts.merge_pr = Some(true);
        assert_eq!(opts.params(None).unwrap()["merge_pr"], true);
        assert!(agent_opts(Some(true)).params(None).unwrap().get("merge_pr").is_none());
        assert_eq!(agent_opts(Some(true)).params(None).unwrap()["lead"], true);
        assert_eq!(agent_opts(Some(false)).params(None).unwrap()["lead"], false);
        assert!(agent_opts(None).params(None).unwrap().get("lead").is_none());
        if env_session().is_some() {
            assert!(agent_opts(Some(true)).params(None).unwrap().get("from_session").is_some());
        }
    }

    /// What `muster agent edit --profile` asks for: notes only with --save-notes; --now alone
    /// applies the move already waiting.
    #[test]
    fn move_params_and_what_the_move_says() {
        let p = |now, save_notes, profile: Option<Value>| move_params(&SwitchOpts { now, save_notes, reason: None }, profile);
        assert_eq!(p(false, false, Some(json!(2))), json!({"account_profile": 2, "now": false, "save_notes": false}));
        assert_eq!(p(true, true, Some(json!("default"))), json!({"account_profile": "default", "now": true, "save_notes": true}));
        assert_eq!(p(true, false, None), json!({"now": true}));
        assert_eq!(p(false, false, None), json!({}));
        assert!(!SwitchOpts::default().save_notes);
        let line = |sw: Value| switch_line("alpha", &sw).unwrap();
        let l = line(json!({"to": "Work", "now": true, "notes": "skipped", "notes_skipped": "off", "outcome": "restarted"}));
        assert!(l.starts_with("alpha moved to Work now"), "{l}");
        let l = line(json!({"to": "Work", "now": false, "running": true, "notes": "skipped", "notes_skipped": "off", "outcome": "next_start"}));
        assert!(l.contains("moves to Work at its next start") && l.contains("alpha --now"), "{l}");
        let l = line(json!({"to": "Work", "now": false, "running": false, "notes": "skipped", "notes_skipped": "off", "outcome": "next_start"}));
        assert!(l.contains("isn't running") && !l.contains("--now"), "{l}");
        let l = line(json!({"to": "Work", "now": true, "notes": "skipped", "notes_skipped": "off", "outcome": "next_start"}));
        assert!(l.contains("isn't running") && l.contains("moves to Work at its next start") && !l.contains("--now"), "{l}");
        let l = line(json!({"to": "Work", "now": true, "notes": "skipped", "notes_skipped": "off", "outcome": "busy"}));
        assert!(l.contains("isn't idle") && l.contains("moves to Work at its next start"), "{l}");
        let l = line(json!({"to": "Work", "now": true, "notes": "skipped", "notes_skipped": "off", "outcome": "busy",
            "why": "unsent text is in the input box"}));
        assert_eq!(l, "alpha can't restart now (unsent text is in the input box), so it moves to Work at its next start.");
        let l = line(json!({"to": "Work", "now": true, "notes": "skipped", "outcome": "failed", "error": "profile is disabled"}));
        assert_eq!(l, "alpha didn't restart: profile is disabled. The move to Work still waits.");
        let l = line(json!({"to": "Work", "now": false, "notes": "asked", "outcome": "next_start"}));
        assert!(l.contains("Asked it to save notes first"), "{l}");
    }

    #[test]
    fn quiet_hours_flag() {
        assert_eq!(parse_quiet("22:00-07:30").unwrap(), ("22:00".to_string(), "07:30".to_string()));
        assert_eq!(parse_quiet(" 9:00 - 17:00 ").unwrap(), ("9:00".to_string(), "17:00".to_string()));
        assert!(parse_quiet("22:00").is_err());
    }

    /// `muster agent start --fresh` says the prompts that were waiting are kept; `muster agent ls`
    /// names why an agent's prompts wait.
    #[test]
    fn queued_prompts_are_named_with_why_they_wait() {
        let r = |n: u64| json!({"session": {"id": 41}, "queued_prompts": n});
        assert_eq!(kept_prompts_line(&r(2), true).as_deref(),
            Some("2 prompts wait: typed into the new conversation once it is ready (`muster queue 41` lists them)"));
        assert_eq!(kept_prompts_line(&r(1), true).as_deref(),
            Some("1 prompt waits: typed into the new conversation once it is ready (`muster queue 41` lists them)"));
        assert_eq!(kept_prompts_line(&r(0), true), None);
        assert_eq!(kept_prompts_line(&r(2), false), None, "a plain start keeps its queue anyway");
        assert_eq!(kept_prompts_line(&json!({"session": {"id": 41}}), true), None, "an older daemon");
        let a = json!({"name": "builder-2", "queued": 3, "queue_waits": "unsent text is in the input box: send it or clear it"});
        assert_eq!(queue_wait_line(&a).as_deref(), Some("builder-2: 3 prompts wait: unsent text is in the input box: send it or clear it"));
        assert_eq!(queue_wait_line(&json!({"name": "builder-2", "queued": 1, "queue_waits": null})).as_deref(),
            Some("builder-2: 1 prompt waits to be typed"));
        assert_eq!(queue_wait_line(&json!({"name": "builder-2"})), None);
    }

    /// `muster agent start`: an asleep agent woken with `--fresh` starts a new conversation, so the
    /// line never says it re-reads the old one; a plain wake does.
    #[test]
    fn agent_start_line_says_which_conversation_a_wake_starts() {
        let r = |v: Value| agent_start_line(&v, false);
        let woke = json!({"session": {"id": 7}, "started": true, "woke": true, "new_conversation": false});
        assert_eq!(r(woke.clone()), "7 (woke it: it re-reads its conversation)");
        let fresh = json!({"session": {"id": 7}, "started": true, "woke": true, "new_conversation": true});
        assert_eq!(agent_start_line(&fresh, true), "7 (woke it into a new conversation: its old one is not re-read)");
        // A pending account move starts a new conversation without --fresh: the daemon says so.
        assert_eq!(r(fresh), "7 (woke it into a new conversation: its old one is not re-read)");
        // An older daemon without `new_conversation`: --fresh decides.
        let old = json!({"session": {"id": 7}, "started": true, "woke": true});
        assert_eq!(agent_start_line(&old, true), "7 (woke it into a new conversation: its old one is not re-read)");
        assert_eq!(r(old), "7 (woke it: it re-reads its conversation)");
        let moved = json!({"session": {"id": 7}, "started": true, "woke": true, "agent": {"resumable": false}});
        assert_eq!(r(moved), "7 (woke it into a new conversation: its old one is not re-read)");
        assert_eq!(agent_start_line(&json!({"session": {"id": 7}, "started": true, "woke": false}), true), "7");
        assert_eq!(r(json!({"session": {"id": 7}, "started": false, "woke": false})), "7 (already running)");
    }

    fn snap() -> Snapshot {
        let h = json!({
            "channels": [
                {"id": 1, "name": "fix-auth", "window_id": 1},
                {"id": 2, "name": "docs", "window_id": 2},
                {"id": 3, "name": "fixtures"},
                {"id": 4, "name": "old", "archived": true},
                {"id": 5, "name": "pair"},
                {"id": 6, "name": "shells"},
                {"id": 7, "name": "Fix src/main.rs"},
            ],
            "sessions": [
                {"id": 10, "channel_id": 1, "kind": "claude", "name": "claude", "state": "working", "state_since": 0},
                {"id": 11, "channel_id": 1, "kind": "shell", "name": "server", "state": "idle", "window_id": 3},
                {"id": 20, "channel_id": 2, "kind": "codex", "name": "writer", "state": "idle"},
                {"id": 21, "channel_id": 2, "kind": "claude", "name": "gone", "state": "exited"},
                {"id": 30, "channel_id": 3, "kind": "shell", "name": "sh", "state": "idle"},
                {"id": 40, "channel_id": 4, "kind": "claude", "name": "ancient", "state": "idle"},
                {"id": 50, "channel_id": 5, "kind": "claude", "name": "left", "state": "idle"},
                {"id": 51, "channel_id": 5, "kind": "codex", "name": "right", "state": "idle"},
                {"id": 60, "channel_id": 6, "kind": "shell", "name": "a", "state": "idle"},
                {"id": 61, "channel_id": 6, "kind": "shell", "name": "b", "state": "idle"},
                {"id": 62, "channel_id": 6, "kind": "shell", "name": "gone2", "state": "exited"},
                {"id": 70, "channel_id": 7, "kind": "claude", "name": "claude", "state": "idle"},
            ]
        });
        Snapshot::from_hello(&h)
    }

    fn ok(t: &str) -> u32 {
        match resolve(&snap(), t, Some("11")) {
            Ok(s) => s.id,
            Err(e) => panic!("{t}: {e:#}"),
        }
    }

    fn code(t: &str, env: Option<&str>) -> u8 {
        let e = resolve(&snap(), t, env).expect_err(t);
        e.downcast_ref::<Exit>().map_or(1, |x| x.code)
    }

    fn ev(kind: &str, data: Value) -> Value {
        json!({ "event": kind, "data": data })
    }

    fn upsert(id: u32, ch: i64, state: &str, detail: Option<&str>) -> Value {
        ev(
            "session_upserted",
            json!({"id": id, "channel_id": ch, "kind": "shell", "name": "sh", "state": state,
                   "state_detail": detail, "state_since": 1_700_000_000_000i64}),
        )
    }

    #[test]
    fn events_print_state_changes_only() {
        let mut t = EventTracker::new(&snap(), EventFilter::default());
        // Same state (e.g. a title change): passes for --json, no human line.
        let s = t.apply(&upsert(30, 3, "idle", None));
        assert!(s.pass && s.change.is_none());
        let s = t.apply(&upsert(30, 3, "working", Some("cargo test")));
        assert_eq!(
            s.change,
            Some((1_700_000_000_000, "30  fixtures/sh  idle -> working  cargo test".into()))
        );
        // A new session, in a tab renamed since the snapshot.
        t.apply(&ev("channel_upserted", json!({"id": 3, "name": "renamed"})));
        let s = t.apply(&upsert(99, 3, "starting", None));
        assert_eq!(s.change.unwrap().1, "99  renamed/sh  new -> starting");
        let s = t.apply(&ev("session_removed", json!({"id": 99})));
        assert!(s.pass);
        assert_eq!(s.change.unwrap().1, "99  renamed/sh  starting -> removed");
        for kind in ["channel_removed", "window_upserted", "window_removed"] {
            let s = t.apply(&ev(kind, json!({"id": 1, "channel_ids": []})));
            assert!(s.pass && s.change.is_none(), "{kind}");
        }
        assert!(t.apply(&ev("lagged", json!({"missed": 3}))).pass);
    }

    #[test]
    fn events_filter_by_session_and_tab() {
        let by_session = EventFilter { session: Some(10), channel: None };
        let mut t = EventTracker::new(&snap(), by_session);
        assert!(t.apply(&upsert(10, 1, "idle", None)).change.is_some());
        let other = t.apply(&upsert(11, 1, "working", None));
        assert!(!other.pass && other.change.is_none());
        assert!(!t.apply(&ev("session_removed", json!({"id": 11}))).pass);
        // Tab and window events pass when they concern the session's tab.
        assert!(t.apply(&ev("channel_upserted", json!({"id": 1, "name": "fix-auth"}))).pass);
        assert!(!t.apply(&ev("channel_upserted", json!({"id": 2, "name": "docs"}))).pass);
        assert!(t.apply(&ev("window_upserted", json!({"id": 1, "channel_ids": [5, 1]}))).pass);
        assert!(!t.apply(&ev("window_upserted", json!({"id": 2, "channel_ids": [2]}))).pass);
        assert!(!t.apply(&ev("window_removed", json!({"id": 2}))).pass);
        assert!(t.apply(&ev("lagged", json!({"missed": 1}))).pass);
        // Closing the session's tab: the session goes first, its tab and window after.
        assert!(t.apply(&ev("session_removed", json!({"id": 10}))).pass);
        assert!(t.apply(&ev("channel_removed", json!({"id": 1}))).pass);
        assert!(t.apply(&ev("window_removed", json!({"id": 1}))).pass);
        // A session shown in another window than its tab's: that window's events pass too.
        let mut t = EventTracker::new(&snap(), EventFilter { session: Some(11), channel: None });
        assert!(t.apply(&ev("window_upserted", json!({"id": 3, "channel_ids": []}))).pass);
        assert!(t.apply(&ev("window_upserted", json!({"id": 1, "channel_ids": [1]}))).pass);
        assert!(!t.apply(&ev("window_upserted", json!({"id": 2, "channel_ids": [2]}))).pass);

        let by_tab = EventFilter { session: None, channel: Some(6) };
        let mut t = EventTracker::new(&snap(), by_tab);
        assert!(t.apply(&upsert(60, 6, "working", None)).pass);
        assert!(!t.apply(&upsert(30, 3, "working", None)).pass);
        // Moving out of the tab still shows (the old channel matches); after that it doesn't.
        assert!(t.apply(&upsert(61, 2, "idle", None)).pass);
        assert!(!t.apply(&upsert(61, 2, "working", None)).pass);
        assert!(t.apply(&ev("channel_removed", json!({"id": 6}))).pass);
        assert!(!t.apply(&ev("channel_removed", json!({"id": 2}))).pass);
        assert!(t.apply(&ev("session_removed", json!({"id": 62}))).pass);
    }

    #[test]
    fn events_window_removed_after_its_last_tab_closed() {
        let by_tab = EventFilter { session: None, channel: Some(6) };
        let mut t = EventTracker::new(&snap(), by_tab);
        assert!(t.apply(&ev("window_upserted", json!({"id": 3, "channel_ids": [6]}))).pass);
        // The tab closes: the window is upserted without it, then removed.
        t.apply(&ev("channel_removed", json!({"id": 6})));
        t.apply(&ev("window_upserted", json!({"id": 3, "channel_ids": []})));
        assert!(t.apply(&ev("window_removed", json!({"id": 3}))).pass);
    }

    #[test]
    fn events_skip_updates_older_than_what_is_known() {
        let mut t = EventTracker::new(&snap(), EventFilter::default());
        let at = |state: &str, since: i64| {
            ev(
                "session_upserted",
                json!({"id": 30, "channel_id": 3, "kind": "shell", "name": "sh", "state": state, "state_since": since}),
            )
        };
        assert!(t.apply(&at("working", 2_000)).change.is_some());
        // Queued before that (e.g. replayed after a snapshot): no made-up `working -> idle`.
        let old = t.apply(&at("idle", 1_000));
        assert!(old.change.is_none() && !old.pass);
        assert!(t.apply(&at("idle", 3_000)).change.is_some());
    }

    #[test]
    fn events_tab_resolution() {
        let snap = snap();
        assert_eq!(resolve_tab(&snap, "docs").unwrap(), 2);
        assert_eq!(resolve_tab(&snap, "SHE").unwrap(), 6);
        // "fix-auth", "fixtures" and "Fix src/main.rs" share the prefix.
        let e = resolve_tab(&snap, "fix").unwrap_err();
        assert_eq!(e.downcast_ref::<Exit>().map(|x| x.code), Some(2));
        assert!(resolve_tab(&snap, "old").is_err(), "archived tabs never match");
    }

    #[test]
    fn clock_is_hh_mm_ss() {
        let c = clock(1_700_000_000_000);
        assert_eq!(c.len(), 8);
        assert_eq!(c.as_bytes()[2], b':');
        assert!(c.ends_with(":20"), "{c}");
    }

    #[test]
    fn targets_resolve() {
        assert_eq!(ok("20"), 20);
        assert_eq!(ok("21"), 21, "exited by id");
        assert_eq!(ok("."), 11);
        assert_eq!(ok("server"), 11, "exact session name");
        assert_eq!(ok("SERVER"), 11, "case-insensitive");
        assert_eq!(ok("gone"), 21, "exited by exact name");
        assert_eq!(ok("fix-auth"), 10, "tab -> its single live agent");
        assert_eq!(ok("docs"), 20, "tab: exited agent doesn't count");
        assert_eq!(ok("fixtures"), 30, "tab without agent -> its only live session");
        assert_eq!(ok("fix-"), 10, "unique tab prefix");
        assert_eq!(ok("serv"), 11, "unique session prefix");
        assert_eq!(ok("wri"), 20);
        assert_eq!(ok("fix-auth/server"), 11, "tab/name");
        assert_eq!(ok("fix/serv"), 11, "both parts prefixes");
        assert_eq!(ok("docs/gone"), 21, "exited by exact tab/name");
        assert_eq!(ok("pair/left"), 50);
        assert_eq!(ok("fix src/main.rs"), 70, "a whole tab name with a slash wins over tab/name");
    }

    #[test]
    fn targets_fail_with_2() {
        assert_eq!(code(".", None), 2, "`.` outside a session");
        assert_eq!(code("fix", None), 2, "fix-auth and fixtures");
        assert_eq!(code("pair", None), 2, "two live agents");
        assert_eq!(code("shells", None), 2, "two live shells");
        assert_eq!(code("gon", None), 2, "exited sessions never match by prefix");
        assert_eq!(code("docs/go", None), 2);
        assert_eq!(code("ancient", None), 2, "archived tab");
        assert_eq!(code("40", None), 2, "archived tab, by id");
        assert_eq!(code("old", None), 2, "archived tab name");
        assert_eq!(code("nope", None), 2);
        assert_eq!(code("999", None), 2, "unknown id");
        assert_eq!(code("", None), 2);
    }

    #[test]
    fn ambiguity_lists_candidates() {
        let e = resolve(&snap(), "pair", None).unwrap_err().to_string();
        assert!(e.contains("ambiguous"), "{e}");
        assert!(e.contains("50  pair/left   claude  idle"), "{e}");
        assert!(e.contains("51  pair/right  codex   idle"), "{e}");
    }

    #[test]
    fn keys_parse() {
        let k = |s: &str| parse_key(s).unwrap();
        assert_eq!(k("enter"), "\r");
        assert_eq!(k("Enter"), "\r");
        assert_eq!(k("esc"), "\x1b");
        assert_eq!(k("tab"), "\t");
        assert_eq!(k("space"), " ");
        assert_eq!(k("backspace"), "\x7f");
        assert_eq!(k("up"), "\x1b[A");
        assert_eq!(k("down"), "\x1b[B");
        assert_eq!(k("right"), "\x1b[C");
        assert_eq!(k("left"), "\x1b[D");
        assert_eq!(k("shift+tab"), "\x1b[Z");
        assert_eq!(k("ctrl+c"), "\x03");
        assert_eq!(k("ctrl+C"), "\x03");
        assert_eq!(k("ctrl+a"), "\x01");
        assert_eq!(k("ctrl+["), "\x1b");
        assert_eq!(k("ctrl+space"), "\0");
        assert_eq!(k("alt+x"), "\x1bx");
        assert_eq!(k("alt+X"), "\x1bX");
        assert_eq!(k("alt+enter"), "\x1b\r");
        assert_eq!(k("ctrl+left"), "\x1b[1;5D");
        assert_eq!(k("alt+up"), "\x1b[1;3A");
        assert_eq!(k("ctrl+shift+end"), "\x1b[1;6F");
        assert_eq!(k("text:hello world"), "hello world");
        assert_eq!(k("text:"), "");
        assert_eq!(k("y"), "y");
        assert!(parse_key("ctrl+cc").is_err());
        assert!(parse_key("hyper+x").is_err());
        assert!(parse_key("alt+foo").is_err());
    }

    #[test]
    fn durations() {
        assert_eq!(format_duration(-5), "0s");
        assert_eq!(format_duration(59_999), "59s");
        assert_eq!(format_duration(60_000), "1m");
        assert_eq!(format_duration(3_599_000), "59m");
        assert_eq!(format_duration(3_600_000), "1h");
        assert_eq!(format_duration(4_800_000), "1h20m");
        assert_eq!(format_duration(86_400_000), "1d");
        assert_eq!(format_duration(97_200_000), "1d3h");
    }

    fn row(cells: &[&str]) -> Vec<Cell> {
        cells.iter().map(|c| Cell::plain(*c)).collect()
    }

    #[test]
    fn table_aligns_and_truncates() {
        let rows = vec![row(&["1", "alpha", "a long detail here"]), row(&["123", "b", ""])];
        let t = render_table(Some(&["ID", "NAME", "DETAIL"]), &rows, None, false);
        assert_eq!(t, "ID   NAME   DETAIL\n1    alpha  a long detail here\n123  b\n");
        let t = render_table(Some(&["ID", "NAME", "DETAIL"]), &rows, Some(16), false);
        for l in t.lines() {
            assert!(l.chars().count() <= 16, "{l:?}");
        }
        assert_eq!(t.lines().nth(1), Some("1    alpha  a l…"));
        // A cut in a padded column ends the line there.
        let t = render_table(None, &rows, Some(6), false);
        assert_eq!(t.lines().next(), Some("1    …"));
    }

    #[test]
    fn table_colours_only_text() {
        let rows = vec![vec![
            Cell::plain("1"),
            Cell {
                text: "idle".into(),
                color: Some("32"),
            },
            Cell::plain("x"),
        ]];
        let t = render_table(None, &rows, None, true);
        assert_eq!(t, "1  \x1b[32midle\x1b[0m  x\n");
        let t = render_table(None, &rows, None, false);
        assert_eq!(t, "1  idle  x\n");
    }

    #[test]
    fn schedule_timings_become_cron_lines() {
        let w = |every: Option<&str>, hourly: Option<&str>, daily: Option<&str>, weekdays: Option<&str>, weekly: Option<&str>| {
            schedule_when(every.map(Into::into), hourly.map(Into::into), daily.map(Into::into), weekdays.map(Into::into),
                weekly.map(Into::into), None, None, None)
                .map(|v| v["cron"].as_str().unwrap().to_string())
        };
        assert_eq!(w(Some("15m"), None, None, None, None).unwrap(), "*/15 * * * *");
        assert_eq!(w(Some("1h"), None, None, None, None).unwrap(), "0 * * * *");
        assert_eq!(w(Some("6h"), None, None, None, None).unwrap(), "0 */6 * * *");
        assert!(w(Some("5m"), None, None, None, None).is_err());
        assert_eq!(w(None, Some("0"), None, None, None).unwrap(), "0 * * * *");
        assert_eq!(w(None, Some(":05"), None, None, None).unwrap(), "5 * * * *");
        assert_eq!(w(None, None, Some("09:30"), None, None).unwrap(), "30 9 * * *");
        assert_eq!(w(None, None, None, Some("9:00"), None).unwrap(), "0 9 * * 1-5");
        assert_eq!(w(None, None, None, None, Some("Mon,Thu@17:30")).unwrap(), "30 17 * * mon,thu");
        assert!(w(None, None, Some("25:00"), None, None).is_err());
        assert!(w(Some("15m"), None, Some("09:00"), None, None).is_err(), "one timing only");
        assert!(w(None, None, None, None, None).is_err());
        let soon = once_at("+20m", None).unwrap();
        assert!((soon - now_ms() - 20 * 60_000).abs() < 5_000);
        let next = once_at("2030-01-02 03:04", Some("UTC")).unwrap();
        assert_eq!(next, 1893553440000);
        assert!(once_at("tomorrow-ish", None).is_err());
    }

    #[test]
    fn remind_sends_a_relative_time_as_minutes_and_approve_is_a_click() {
        use std::sync::{Arc, Mutex};
        assert_eq!(relative_minutes("+5m").unwrap(), Some(5));
        assert_eq!(relative_minutes("in 2h").unwrap(), Some(120));
        assert_eq!(relative_minutes("+1d").unwrap(), Some(1440));
        assert_eq!(relative_minutes("15:30").unwrap(), None);
        assert!(relative_minutes("+5x").is_err());
        let calls = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let log = calls.clone();
        let d = mock_daemon(move |method, params| {
            log.lock().unwrap().push((method.to_string(), params.clone()));
            json!({"schedule_id": 9, "runs_at": "Mon 10:05"})
        });
        let remind = |at: &str| ScheduleCmd::Remind { prompt: vec!["check CI".into()], at: at.into(), name: None, tz: None };
        schedule(&d, remind("+5m")).unwrap();
        schedule(&d, remind("2030-01-02 03:04")).unwrap();
        let got = calls.lock().unwrap().clone();
        assert_eq!(got[0].0, "schedule.remind");
        // Minutes from now, counted by the daemon: `+5m` is exactly 5 minutes ahead there.
        assert_eq!((got[0].1["in_minutes"].as_i64(), got[0].1.get("at")), (Some(5), None), "{:?}", got[0].1);
        assert!(got[1].1["at"].is_i64() && got[1].1.get("in_minutes").is_none());
        // Approving isn't the command line's: nothing is sent.
        let e = schedule(&d, ScheduleCmd::Approve { id: 3 }).unwrap_err().to_string();
        assert!(e.contains("click on Approve"), "{e}");
        assert_eq!(calls.lock().unwrap().len(), 2);
    }

    #[test]
    fn send_text_sources() {
        let never = || -> std::io::Result<String> { panic!("stdin read") };
        assert_eq!(send_text(&["fix".into(), "it".into()], never).unwrap(), "fix it");
        assert_eq!(send_text(&[], || Ok("line1\nline2\n\n".into())).unwrap(), "line1\nline2");
        assert_eq!(send_text(&["-".into()], || Ok("hi\r\n".into())).unwrap(), "hi");
        assert!(send_text(&[], || Ok("  \n".into())).is_err());
        assert!(send_text(&["-".into(), "x".into()], never).is_ok(), "`-` among words is text");
    }

    /// A fake daemon on a free port answering `/api/rpc` with `handler(method, params)`.
    fn mock_daemon(handler: impl Fn(&str, &Value) -> Value + Send + 'static) -> Discovery {
        use std::io::Write;
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let mut c = c.unwrap();
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head_end, len) = loop {
                    let n = c.read(&mut chunk).unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .map_or(0, |v| v.trim().parse().unwrap());
                        break (p + 4, len);
                    }
                };
                while buf.len() < head_end + len {
                    let n = c.read(&mut chunk).unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                }
                let req: Value = serde_json::from_slice(&buf[head_end..]).unwrap();
                let result = handler(req["method"].as_str().unwrap(), &req["params"]);
                let body = serde_json::to_vec(&json!({ "id": 1, "result": result })).unwrap();
                let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                let _ = c.write_all(&body);
            }
        });
        Discovery {
            pid: 0,
            port,
            panel_port: None,
            token: "t".into(),
            version: "test".into(),
        }
    }

    /// `send --wait` against a scripted session: `states(n)` is the session after the n-th
    /// `session.wait` call. Returns the `until` lists the CLI waited with.
    fn send_wait(
        queued: bool,
        timeout: u64,
        states: impl Fn(usize) -> Value + Send + 'static,
    ) -> (anyhow::Result<()>, Vec<Value>) {
        use std::sync::{Arc, Mutex};
        let calls = Arc::new(Mutex::new(Vec::<Value>::new()));
        let log = calls.clone();
        let d = mock_daemon(move |method, params| match method {
            "hello" => json!({
                "channels": [{"id": 1, "name": "tab"}],
                "sessions": [{"id": 7, "channel_id": 1, "kind": "claude", "name": "claude", "state": "idle", "state_since": 1}],
            }),
            "session.send" => json!({"delivered": !queued, "queued": u32::from(queued)}),
            "session.wait" => {
                let mut l = log.lock().unwrap();
                l.push(params["until"].clone());
                let s = states(l.len());
                let until: Vec<String> = serde_json::from_value(params["until"].clone()).unwrap();
                let matched = until.iter().any(|u| *u == s["state"]);
                json!({"session": s, "matched": matched, "timed_out": !matched})
            }
            m => panic!("unexpected {m}"),
        });
        let o = SendOpts {
            interrupt: false,
            wait: true,
            until: Vec::new(),
            timeout,
        };
        let r = send(&d, "7", &["hi".into()], o);
        let calls = calls.lock().unwrap().clone();
        (r, calls)
    }

    fn sess(state: &str, since: i64, queued: u32) -> Value {
        json!({"id": 7, "channel_id": 1, "kind": "claude", "name": "claude", "state": state, "state_since": since, "queued": queued})
    }

    #[test]
    fn send_wait_sees_work_then_settles() {
        let t = now_ms() + 10_000;
        let (r, calls) = send_wait(false, 5, move |n| match n {
            1 => sess("working", t, 0),
            _ => sess("idle", t + 1, 0),
        });
        r.unwrap();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[0], json!(["working", "exited"]));
        assert_eq!(calls[1], json!(SETTLED));
    }

    #[test]
    fn send_wait_tolerates_instant_answers() {
        // Already back to idle when first polled, but the state changed after the send.
        let t = now_ms() + 10_000;
        let (r, calls) = send_wait(false, 5, move |_| sess("idle", t, 0));
        r.unwrap();
        assert_eq!(calls.len(), 2, "{calls:?}");
    }

    #[test]
    fn send_wait_waits_out_the_queue() {
        // Busy with earlier work (our prompt queued), then ours runs, then idle.
        let t = now_ms() + 10_000;
        let (r, calls) = send_wait(true, 5, move |n| match n {
            1..=2 => sess("working", 1, 1),
            3 => sess("idle", 2, 1),
            // The earlier work ended and the queue emptied, but ours isn't typed yet.
            4 => sess("idle", t, 0),
            5 => sess("working", t + 1, 0),
            _ => sess("idle", t + 1, 0),
        });
        r.unwrap();
        assert_eq!(calls.len(), 6, "{calls:?}");
        assert_eq!(calls[5], json!(SETTLED));
    }

    #[test]
    fn send_wait_timeout_exits_124() {
        let t = now_ms() + 10_000;
        let (r, _) = send_wait(false, 5, move |n| match n {
            1 => sess("working", t, 0),
            _ => sess("working", t, 0),
        });
        let e = r.unwrap_err();
        assert_eq!(e.downcast_ref::<Exit>().map(|x| x.code), Some(124), "{e:#}");
    }

    #[test]
    fn send_wait_times_out_before_the_prompt_starts() {
        // Still busy with earlier work when the timeout hits: 124, not the idle that follows.
        let (r, calls) = send_wait(true, 1, |_| sess("working", 1, 1));
        let e = r.unwrap_err();
        assert_eq!(e.downcast_ref::<Exit>().map(|x| x.code), Some(124), "{e:#}");
        assert!(calls.iter().all(|c| *c != json!(SETTLED)), "no settled wait");
    }

    #[test]
    fn ls_json_adds_tab_fields() {
        let s = snap();
        let sess = s.sessions.iter().find(|x| x.id == 10).unwrap();
        let v = s.session_json(sess);
        assert_eq!(v["channel_name"], "fix-auth");
        assert_eq!(v["window_id"], 1);
        assert_eq!(v["kind"], "claude");
        // A session's own window wins over its tab's.
        let sess = s.sessions.iter().find(|x| x.id == 11).unwrap();
        assert_eq!(s.window_of(sess), Some(3));
        assert_eq!(s.session_json(sess)["window_id"], 3);
    }

    #[test]
    fn a_hidden_agent_tab_is_in_no_window() {
        // Its task may still name a window (older views): the session's null stays, so
        // `muster move` sends no stale `from_window_id` and `ls --json` reports null.
        let s = Snapshot::from_hello(&json!({
            "channels": [{"id": 1, "name": "ada", "window_id": 2}],
            "sessions": [{"id": 9, "channel_id": 1, "kind": "claude", "name": "ada", "state": "idle",
                "window_id": null, "hidden": true}],
        }));
        let sess = &s.sessions[0];
        assert_eq!(s.window_of(sess), None);
        assert!(s.session_json(sess)["window_id"].is_null());
    }
}

// ----- questions (src/questions.rs) -----

#[derive(clap::Subcommand)]
pub enum QuestionsCmd {
    /// One question in full: context, example, details, the asker's note, the answer.
    Show {
        /// Its number: 3 or Q3.
        number: String,
        #[arg(long)]
        json: bool,
    },
    /// Before the first question is posted: make its number N, so Muster's numbers carry on from
    /// a list you kept elsewhere. Refused once any question exists.
    StartAt { first: i64 },
}

fn question_number(t: &str) -> anyhow::Result<i64> {
    let digits = t.trim().trim_start_matches(['Q', 'q']);
    digits.parse::<i64>().ok().filter(|n| *n > 0).ok_or_else(|| exit(2, format!("not a question number: {t:?} (3 or Q3)")))
}

fn option_lines(q: &Value, indent: &str) -> Vec<String> {
    let picks: Vec<&str> = q["pick"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    q["options"].as_array().map(|opts| opts.iter().map(|o| {
        let letter = o["letter"].as_str().unwrap_or("?");
        let pick = if picks.contains(&letter) { "  (asker's pick)" } else { "" };
        format!("{indent}{letter}) {}{pick}", o["text"].as_str().unwrap_or(""))
    }).collect()).unwrap_or_default()
}

/// "idle 2h, cold" for an open question's asker.
fn asker_line(q: &Value) -> Option<String> {
    let now = &q["asker_now"];
    if now.is_null() {
        return None;
    }
    let mut parts = vec![match (now["running"].as_bool(), now["asleep"].as_bool(), now["state"].as_str()) {
        (_, Some(true), _) => "asleep".to_string(),
        (_, _, Some("gone")) => "gone".to_string(),
        (Some(false), _, _) => "not running".to_string(),
        (_, _, Some("idle")) => format!("idle {}", format_duration(now["idle_ms"].as_i64().unwrap_or(0))),
        (_, _, Some(s)) => s.replace('_', " "),
        _ => "?".to_string(),
    }];
    if now["cold"].as_bool() == Some(true) {
        parts.push("cold (its next message re-reads its whole conversation)".into());
    }
    Some(format!("{} now: {}", q["asker"].as_str().unwrap_or("asker"), parts.join(", ")))
}

fn answer_line(a: &Value) -> String {
    let picked: Vec<&str> = a["picked"].as_array().map(|p| p.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let picked = if picked.is_empty() { String::new() } else { format!(" (picked {})", picked.join(", ")) };
    let by = match (a["how"].as_str(), a["recorded_by"].as_str()) {
        (Some("tab"), _) => ", in the Questions tab".to_string(),
        (_, Some(b)) => format!(", recorded by {b}"),
        _ => String::new(),
    };
    let d = &a["delivery"];
    format!("answered \"{}\"{picked}{by}; {}: {}", a["words"].as_str().unwrap_or(""),
        d["status"].as_str().unwrap_or("?").replace('_', " "), d["note"].as_str().unwrap_or(""))
}

/// `muster questions`: the questions agents posted for the human (docs/CLI.md "Questions").
pub fn questions(d: &Discovery, action: Option<QuestionsCmd>, all: bool, as_json: bool) -> anyhow::Result<()> {
    match action {
        Some(QuestionsCmd::StartAt { first }) => {
            client::rpc(d, "question.start_at", json!({"first": first, "from_session": env_session()}))?;
            println!("the first question will be Q{first}");
            Ok(())
        }
        Some(QuestionsCmd::Show { number, json }) => {
            let q = client::rpc(d, "question.get", json!({"id": question_number(&number)?}))?;
            if json || as_json {
                return print_json(&q);
            }
            let s = |k: &str| q[k].as_str().unwrap_or("").to_string();
            println!("{}  {}  asked {} ago by {}{}", s("number"), s("status"), format_duration(now_ms() - q["created_at"].as_i64().unwrap_or(0)),
                q["asker"]["label"].as_str().unwrap_or("?"), q["product"].as_str().map(|p| format!(" ({p})")).unwrap_or_default());
            println!("\n{}\n", s("question"));
            println!("Context: {}\nExample: {}", s("context"), s("example"));
            for l in option_lines(&q, "  ") {
                println!("{l}");
            }
            for o in q["options"].as_array().into_iter().flatten().filter(|o| o["why"].is_string()) {
                println!("  why {}: {}", o["letter"].as_str().unwrap_or("?"), o["why"].as_str().unwrap_or(""));
            }
            println!("If no answer: {}", s("if_no_answer"));
            if let Some(h) = q["holding_up"].as_str() { println!("Holding up: {h}"); }
            if let Some(h) = q["details"].as_str() { println!("Details: {h}"); }
            for l in q["links"].as_array().into_iter().flatten() {
                println!("Link: {} {}", l["label"].as_str().unwrap_or(""), l["url"].as_str().unwrap_or(""));
            }
            for p in q["pictures"].as_array().into_iter().flatten() {
                println!("Picture: {} ({})", p["path"].as_str().unwrap_or(""), p["caption"].as_str().unwrap_or(""));
            }
            println!("\nThe asker's note to itself:\n{}", s("note_to_self"));
            if let Some(line) = asker_line(&json!({"asker": q["asker"]["label"], "asker_now": q["asker_now"]})) {
                println!("\n{line}");
            }
            if q["answer"].is_object() {
                let a = &q["answer"];
                let flat = json!({"picked": a["picked"], "words": a["words"], "how": a["how"], "recorded_by": a["recorded_by"]["label"], "delivery": a["delivery"]});
                println!("\n{}", answer_line(&flat));
            }
            if let Some(r) = q["withdrawn"]["reason"].as_str() { println!("\nwithdrawn: {r}"); }
            Ok(())
        }
        None => {
            let v = client::rpc(d, "question.list", json!({"status": if all { "all" } else { "open" }}))?;
            if as_json {
                return print_json(&v);
            }
            let qs = v["questions"].as_array().cloned().unwrap_or_default();
            if qs.is_empty() {
                println!("{}", if all { "no questions" } else { "no open questions" });
                return Ok(());
            }
            for (i, q) in qs.iter().enumerate() {
                if i > 0 { println!(); }
                let product = q["product"].as_str().map(|p| format!(" ({p})")).unwrap_or_default();
                let passed = q["passed_on_by"].as_str().map(|p| format!(", passed on by {p}")).unwrap_or_default();
                let holding = q["holding_up"].as_str().map(|h| format!("  holding up: {h}")).unwrap_or_default();
                println!("{:<5} {:<9} {:>6}  {}{passed}{product}{holding}", q["number"].as_str().unwrap_or("?"),
                    q["status"].as_str().unwrap_or("?"), format_duration(now_ms() - q["created_at"].as_i64().unwrap_or(0)),
                    q["asker"].as_str().unwrap_or("?"));
                println!("      {}", q["question"].as_str().unwrap_or(""));
                for l in option_lines(q, "      ") {
                    println!("{l}");
                }
                match q["status"].as_str() {
                    Some("open") => {
                        println!("      If no answer: {}", q["if_no_answer"].as_str().unwrap_or(""));
                        if let Some(l) = asker_line(q) { println!("      {l}"); }
                    }
                    Some("answered") => println!("      {}", answer_line(&q["answer"])),
                    Some("withdrawn") => println!("      withdrawn: {}", q["withdrawn"]["reason"].as_str().unwrap_or("")),
                    _ => {}
                }
            }
            if v["total"].as_u64().unwrap_or(0) as usize > qs.len() {
                println!("\n(showing the newest {} of {})", qs.len(), v["total"]);
            }
            Ok(())
        }
    }
}
