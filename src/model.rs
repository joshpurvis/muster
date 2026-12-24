//! Shared data model. Everything that crosses a module boundary or the wire lives here.
//! Wire format is JSON with snake_case fields; enums are snake_case strings.

use serde::{Deserialize, Serialize};

pub type WorkspaceId = i64;
pub type ChannelId = i64;
pub type SessionId = u32;
pub type WindowId = i64;
pub type PanelId = i64;
pub type NoteId = i64;

/// Who last changed a note's text (docs/PROTOCOL.md "Notes").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteAuthor {
    /// "human" (the UI, or the CLI outside a session or in a shell tab) or "agent".
    pub kind: String,
    /// An agent's name: a named agent's own, else "Claude (task name)".
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub session_id: Option<SessionId>,
}

impl NoteAuthor {
    pub fn human() -> Self { NoteAuthor { kind: "human".into(), name: None, session_id: None } }
}

/// A plain-text note shared by the human and agents (src/notes.rs). The daemon holds the text;
/// `rev` counts changes to `body` (a rename or a move doesn't change it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub id: NoteId,
    pub title: String,
    pub body: String,
    pub rev: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub updated_by: NoteAuthor,
    /// The window showing the note's tab; None while it is closed (shown nowhere).
    pub window_id: Option<WindowId>,
    /// The channel workspace holding the note; None for old or unassigned notes.
    #[serde(default)]
    pub channel_id: Option<ChannelId>,
    /// `note_open`: the session to show it beside when it first appears in its window.
    pub beside: Option<SessionId>,
    /// Raised by every change (text, title, window), so clients can tell a newer record from an
    /// older one whatever changed.
    pub version: i64,
    /// "Allow triggers": a schedule's note trigger may fire on this note's changes. Off until the
    /// human switches it on (`note.set_triggers`); no write of the text changes it.
    #[serde(default)]
    pub triggers: bool,
}

/// A note without its text (`hello.notes`, `note.list`, `note_list`): bounded however many
/// notes there are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteSummary {
    pub id: NoteId,
    pub title: String,
    pub rev: i64,
    pub version: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub updated_by: NoteAuthor,
    pub window_id: Option<WindowId>,
    #[serde(default)]
    pub channel_id: Option<ChannelId>,
    pub beside: Option<SessionId>,
    pub open: bool,
    /// Size of the text in bytes of UTF-8, and its lines.
    pub bytes: i64,
    pub lines: i64,
    /// The first non-blank line, trimmed, at most 120 characters.
    pub preview: String,
    /// "Allow triggers" (see `Note::triggers`).
    #[serde(default)]
    pub triggers: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PanelCsp {
    #[serde(default)]
    pub resource_domains: Vec<String>,
    #[serde(default)]
    pub connect_domains: Vec<String>,
    #[serde(default)]
    pub frame_domains: Vec<String>,
    #[serde(default)]
    pub base_uri_domains: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Panel {
    pub id: PanelId,
    pub channel_id: ChannelId,
    pub session_id: SessionId,
    pub window_id: Option<WindowId>,
    pub title: String,
    pub app: String,
    pub csp: PanelCsp,
    pub revision: i64,
    /// The revision whose update last carried `data` (0 in records from before it existed).
    /// A web preview reloads its page on a data change, not on a title-only update.
    #[serde(default)]
    pub data_revision: i64,
    pub html_revision: i64,
    /// A custom panel opened with `kit: true`: Muster serves its HTML with the kit in front
    /// (src/panel_kit.rs). False in records from before it existed.
    #[serde(default)]
    pub kit: bool,
    /// Opened with `notify_on_close: true`: the user closing it is news worth a prompt to the
    /// idle opener. Without it the `closed` notice waits for the next panel prompt or a wait
    /// (src/panels.rs `wakes`). False in records from before it existed.
    #[serde(default)]
    pub notify_on_close: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub closed: bool,
    pub context: Option<serde_json::Value>,
    pub dropped_events: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelEvent {
    /// The stored event's id (0 for the synthetic `overflow` notice). It stays the same when an
    /// undelivered batch returns to its panel, and `panel_event` fetches an event by it.
    #[serde(default)]
    pub id: i64,
    pub panel_id: PanelId,
    pub kind: String,
    pub payload: serde_json::Value,
    pub at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    Claude,
    Codex,
    Antigravity,
    Shell,
}

impl SessionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SessionKind::Claude => "claude",
            SessionKind::Codex => "codex",
            SessionKind::Antigravity => "antigravity",
            SessionKind::Shell => "shell",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
            Self::Shell => "Shell",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "antigravity" => Some(Self::Antigravity),
            "claude" => Some(SessionKind::Claude),
            "codex" => Some(SessionKind::Codex),
            "shell" => Some(SessionKind::Shell),
            _ => None,
        }
    }
}

/// Normalized agent state. Shells use `Idle` (prompt) / `Working` (foreground job running).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Starting,
    Working,
    NeedsApproval,
    AskingQuestion,
    Idle,
    Error,
    Stuck,
    /// Process has exited (or the daemon restarted and the PTY is gone).
    Exited,
}

impl AgentState {
    /// States that put an item in the decision inbox.
    pub fn needs_human(self) -> bool {
        matches!(
            self,
            AgentState::NeedsApproval | AgentState::AskingQuestion | AgentState::Error | AgentState::Stuck
        )
    }
    pub fn as_str(self) -> &'static str {
        match self {
            AgentState::Starting => "starting",
            AgentState::Working => "working",
            AgentState::NeedsApproval => "needs_approval",
            AgentState::AskingQuestion => "asking_question",
            AgentState::Idle => "idle",
            AgentState::Error => "error",
            AgentState::Stuck => "stuck",
            AgentState::Exited => "exited",
        }
    }
}

/// Where a state change came from. Hooks beat screen parsing: a screen-derived update
/// never overrides a hook-derived state younger than a short grace window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateSource {
    Hook,
    Screen,
    Process,
    Timer,
    Daemon,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateUpdate {
    pub state: AgentState,
    /// Short human text, e.g. "Bash: cargo test" or the question being asked.
    pub detail: Option<String>,
}

impl StateUpdate {
    pub fn new(state: AgentState) -> Self {
        Self { state, detail: None }
    }
    pub fn with(state: AgentState, detail: impl Into<String>) -> Self {
        Self {
            state,
            detail: Some(detail.into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workspace {
    pub id: WorkspaceId,
    pub name: String,
    /// Absolute path to the repo or folder.
    pub path: String,
    pub is_git: bool,
    pub created_at: i64,
    /// Default for new Claude sessions only. Existing sessions retain their selection.
    #[serde(default)]
    pub account_profile_id: Option<crate::account_profiles::ProfileId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Channel {
    pub id: ChannelId,
    pub workspace_id: WorkspaceId,
    pub name: String,
    /// Working directory for sessions: the worktree path, or the workspace path when no worktree.
    pub cwd: String,
    pub branch: Option<String>,
    pub base_branch: Option<String>,
    /// True when `cwd` is a worktree muster created (and may remove on archive).
    pub owns_worktree: bool,
    /// First port of this channel's reserved block (exported as PORT / MUSTER_PORT_BASE).
    pub port_base: u16,
    pub archived: bool,
    /// Opaque JSON owned by the frontend (pane/split tree). Daemon stores it verbatim.
    pub layout: Option<serde_json::Value>,
    pub created_at: i64,
    /// Unix ms of the last event the human has seen (for unread badges / catch me up).
    pub last_read_at: i64,
    pub sort_order: i64,
    /// What agents started in this channel may do. Set by the human only (UI / RPC), applied
    /// when a session's process starts.
    #[serde(default)]
    pub permissions: Permissions,
    /// Client window this channel is a tab in (None: adopted by the next `window.claim`).
    #[serde(default)]
    pub window_id: Option<WindowId>,
    /// Created without a name: the daemon derives `name` until the human renames it.
    #[serde(default)]
    pub auto_named: bool,
    /// Name derived from the first prompt sent to the channel (auto naming input). Internal.
    #[serde(skip)]
    pub first_prompt: Option<String>,
}

/// A client window. Its tabs are the sessions with this `window_id` (arranged by `layout`);
/// `channel_ids` are the tasks (non-archived channels) whose default window it is, in
/// `sort_order`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Window {
    pub id: WindowId,
    /// Default: the id as a string.
    pub name: String,
    /// Tasks whose window this is, in order.
    pub channel_ids: Vec<ChannelId>,
    /// A client connection holds (shows) this window.
    pub open: bool,
    /// Unix ms of the last `window.focused`.
    pub last_focused_at: i64,
    pub created_at: i64,
    /// Opaque JSON owned by the frontend (the split tree of groups). Stored verbatim.
    #[serde(default)]
    pub layout: Option<serde_json::Value>,
}

/// Codex `--sandbox` policy for a channel's Codex sessions. Ordered least to most permissive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodexSandbox {
    /// `--sandbox read-only`
    ReadOnly,
    /// `--sandbox workspace-write`, no network (Codex's own default).
    #[default]
    WorkspaceWrite,
    /// `--sandbox workspace-write` plus `sandbox_workspace_write.network_access=true`.
    WorkspaceWriteNetwork,
    /// `--sandbox danger-full-access`: no sandbox at all.
    FullAccess,
}

/// Claude Code `--permission-mode` for a channel's Claude sessions. Ordered least to most
/// permissive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeMode {
    /// `plan`
    Plan,
    /// Uses Claude Code's configured `permissions.defaultMode` by omitting the mode flag.
    Default,
    /// `acceptEdits`
    AcceptEdits,
    /// `auto`: Claude checks actions before running them without prompting.
    #[default]
    Auto,
    /// `bypassPermissions`: no permission prompts.
    Bypass,
}

/// Antigravity execution modes, ordered least to most permissive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AntigravityMode {
    Plan,
    AcceptEdits,
    #[default]
    Auto,
    FullAccess,
}

/// Per-channel agent permission profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(from = "StoredPermissions")]
pub struct Permissions {
    pub codex_sandbox: CodexSandbox,
    pub claude_mode: ClaudeMode,
    pub antigravity_mode: AntigravityMode,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StoredPermissions {
    codex_sandbox: CodexSandbox,
    claude_mode: ClaudeMode,
    antigravity_mode: Option<AntigravityMode>,
}

impl From<StoredPermissions> for Permissions {
    fn from(saved: StoredPermissions) -> Self {
        let restricted = saved.claude_mode == ClaudeMode::Plan || saved.codex_sandbox == CodexSandbox::ReadOnly;
        Self {
            codex_sandbox: saved.codex_sandbox,
            claude_mode: saved.claude_mode,
            antigravity_mode: saved.antigravity_mode.unwrap_or(if restricted {
                AntigravityMode::Plan
            } else {
                AntigravityMode::Auto
            }),
        }
    }
}

/// The original two fields are required. Older clients omit the Antigravity mode.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionsInput {
    pub codex_sandbox: CodexSandbox,
    pub claude_mode: ClaudeMode,
    #[serde(default)]
    pub antigravity_mode: Option<AntigravityMode>,
}

impl PermissionsInput {
    pub fn onto(self, current: Permissions) -> Permissions {
        Permissions {
            codex_sandbox: self.codex_sandbox,
            claude_mode: self.claude_mode,
            antigravity_mode: self.antigravity_mode.unwrap_or(current.antigravity_mode),
        }
    }
}

impl Permissions {
    /// Would an agent of `kind` get more in a channel with `self` than in one with `other`?
    /// (Shells are not governed by the profile.)
    pub fn exceeds_for(&self, other: &Permissions, kind: SessionKind) -> bool {
        match kind {
            SessionKind::Codex => self.codex_sandbox > other.codex_sandbox,
            SessionKind::Antigravity => self.antigravity_mode > other.antigravity_mode,
            SessionKind::Claude => self.claude_mode > other.claude_mode,
            SessionKind::Shell => false,
        }
    }

    /// Where an agent of `kind` stands with this profile on one scale every kind shares (owner,
    /// 27 Nov 2026), for comparing agents of different kinds: 0 changes nothing (plan,
    /// read-only), 1 uses Claude's configured default, 2 covers Claude and Antigravity accept-edits
    /// and auto, plus Codex workspace write without network, 3 runs commands with network
    /// without asking (Codex's workspace write with network), 4 no limits (bypass, full access).
    /// Shells: 0 (the profile doesn't govern them).
    pub fn level(&self, kind: SessionKind) -> u8 {
        match kind {
            SessionKind::Claude => match self.claude_mode {
                ClaudeMode::Plan => 0,
                ClaudeMode::Default => 1,
                ClaudeMode::AcceptEdits | ClaudeMode::Auto => 2,
                ClaudeMode::Bypass => 4,
            },
            SessionKind::Codex => match self.codex_sandbox {
                CodexSandbox::ReadOnly => 0,
                CodexSandbox::WorkspaceWrite => 2,
                CodexSandbox::WorkspaceWriteNetwork => 3,
                CodexSandbox::FullAccess => 4,
            },
            SessionKind::Antigravity => match self.antigravity_mode {
                AntigravityMode::Plan => 0,
                AntigravityMode::AcceptEdits | AntigravityMode::Auto => 2,
                AntigravityMode::FullAccess => 4,
            },
            SessionKind::Shell => 0,
        }
    }

    /// Would an agent of `kind` with `self` do more than a sender of kind `from` in a channel
    /// with `mine` may drive? Only when `self` exceeds `mine` for `kind` (`exceeds_for`: the
    /// sender could start such an agent in its own channel otherwise) and, for a sender of
    /// another kind, its own mode (`mine` for `from`) also sits lower on the shared scale
    /// (`level`): a Codex sender's Claude field, which its form doesn't show, decides nothing
    /// on its own. The same kind (or a shell sender) is compared field by field, as before.
    pub fn exceeds_from(&self, mine: &Permissions, kind: SessionKind, from: SessionKind) -> bool {
        self.exceeds_for(mine, kind)
            && (from == kind || from == SessionKind::Shell || self.level(kind) > mine.level(from))
    }

    /// Whether the profile warrants an elevated-permissions badge.
    #[allow(dead_code)] // used by tests and documented for clients
    pub fn is_elevated(&self) -> bool {
        matches!(
            self.codex_sandbox,
            CodexSandbox::WorkspaceWriteNetwork | CodexSandbox::FullAccess
        ) || matches!(self.claude_mode, ClaudeMode::AcceptEdits | ClaudeMode::Auto | ClaudeMode::Bypass)
            || self.antigravity_mode == AntigravityMode::FullAccess
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: SessionId,
    pub channel_id: ChannelId,
    pub kind: SessionKind,
    /// The Claude account this session runs on. None is Default: Claude Code's default folder
    /// (src/account_profiles.rs), never left once a profile is Default.
    #[serde(default)]
    pub account_profile_id: Option<crate::account_profiles::ProfileId>,
    pub name: String,
    pub cwd: String,
    pub state: AgentState,
    pub state_detail: Option<String>,
    /// Unix ms when `state` last changed.
    pub state_since: i64,
    /// Window title set by the program via OSC 0/2, if any.
    pub title: Option<String>,
    /// Session that spawned this one through MCP, if any.
    pub parent_id: Option<SessionId>,
    /// The named agent (its id) that started this session, or an ancestor of it, in a workspace
    /// other than its own, under its "May start sessions in" grant (`Agent::spawn_workspaces`).
    /// Such a session reaches what that agent reaches, not the workspace it runs in
    /// (`mcp::tools::caller_workspace`). Set at spawn, never changed.
    #[serde(default)]
    pub delegated_by: Option<i64>,
    pub pid: Option<u32>,
    pub exit_code: Option<i32>,
    pub cols: u16,
    pub rows: u16,
    /// Messages waiting in the injection queue.
    pub queued: u32,
    /// Quiet messages waiting for its next turn (src/quiet.rs). Runtime only: recounted at start.
    #[serde(default)]
    pub quiet_waiting: u32,
    /// Built-in subagents (Claude Code's Agent/Task tool) the agent is running right now, from
    /// its hooks. Runtime only: not persisted, 0 after a restart.
    #[serde(default)]
    pub subagents: u32,
    /// Background sub-agents and commands the run started (`run_in_background`) that haven't
    /// reported back, from its hooks (src/sleep.rs `Background`). An agent never sleeps while one
    /// runs: stopping the CLI would end it.
    #[serde(default)]
    pub background: u32,
    /// Its queued prompts have waited too long to be typed (src/held.rs): since when, why and
    /// from whom. Runtime only: None after a restart, until they have waited that long again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_held: Option<crate::held::QueueHeld>,
    pub created_at: i64,
    /// Client window this session is a tab in (None: adopted by the next `window.claim`).
    #[serde(default)]
    pub window_id: Option<WindowId>,
    /// A named agent's tab the human closed (`session.hide`): the session runs on with no
    /// window (`window_id` None) and no `window.claim` adopts it, until `session.set_window`
    /// shows it again (its row in the sidebar does).
    #[serde(default)]
    pub hidden: bool,
    /// What its current (or last) run bills to: set at each start from its named agent's
    /// provider (src/openrouter.rs), so a provider change shows only once a restart applies it.
    #[serde(default)]
    pub provider: crate::openrouter::Provider,
    /// Changes whenever the state or its detail changes, and when a prompt is answered: an
    /// approval carrying the `state_seq` the caller saw never answers a different prompt.
    /// Runtime only (unique within one daemon run).
    #[serde(default)]
    pub state_seq: u64,
    /// Who set the terminal size last: "local" (a client-token client) or "device:<id>".
    /// Runtime only: None after a daemon restart.
    #[serde(default)]
    pub size_owner: Option<String>,
    /// Typing into the current run is paused: earlier input may not have reached it
    /// (`terminal::InputInterrupted`). Cleared by `session.continue_input` or a new run.
    /// Not a session column; the interrupted runs are saved separately.
    #[serde(default)]
    pub input_interrupted: bool,
    /// The folder the process is in now (`/proc/<pid>/cwd`): follows a shell's `cd` and
    /// Claude's `/cd`, while `cwd` stays the folder it was launched in (restarts use that).
    /// Runtime only: sampled every second or so, None until then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_cwd: Option<String>,
    /// Unix ms of the last model request the daemon saw (entering or leaving `Working`, or a
    /// turn-end hook); None before the conversation's first turn, and for shells. Kept across
    /// restarts that resume the conversation (src/cache.rs).
    #[serde(default)]
    pub last_turn_at: Option<i64>,
    /// When the prompt cache has likely expired: `last_turn_at` plus the provider's cache
    /// lifetime (`UiPrefs.cache_ttl`). None for shells, before the first turn, or with the
    /// warning off. Cold while waiting (not working, starting or exited) and now >= this.
    #[serde(default)]
    pub cache_cold_at: Option<i64>,
    /// The prompt-cache lifetime that applies to this run, in minutes (from its kind, provider,
    /// launch environment and the shared preferences); 0 never goes cold. None for shells, with
    /// the warning off, or for a Claude launched with prompt caching off.
    #[serde(default)]
    pub cache_ttl_min: Option<u32>,
    /// What this run's launch environment says about its cache (src/cache.rs). Runtime only.
    #[serde(skip)]
    pub cache_basis: crate::cache::CacheBasis,
}

impl SessionInfo {
    /// Delegated sessions reach from their agent's home workspace.
    pub fn reach_channel(&self, agent_channel: impl FnOnce(i64) -> Option<ChannelId>) -> Option<ChannelId> {
        match self.delegated_by {
            Some(id) => agent_channel(id),
            None => Some(self.channel_id),
        }
    }
}

/// A closed tab, kept for the "Archived sessions" list (docs/UI.md): what it was, where and when,
/// never its output. Written when `Hub::remove_session` removes the session, in the same
/// transaction (`Store::retire_session`); the newest `ENDED_SESSIONS_KEPT` are kept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EndedSession {
    /// The session's own id (never reused).
    pub id: SessionId,
    pub channel_id: ChannelId,
    /// The channel's name now, else as it was when the session closed (a channel row that is gone).
    pub channel_name: String,
    /// The channel is archived (or gone).
    pub channel_archived: bool,
    pub kind: SessionKind,
    pub name: String,
    /// The last window title the program set, if any.
    pub title: Option<String>,
    pub cwd: String,
    /// The Claude profile it ran on (None: the default one).
    pub account_profile_id: Option<crate::account_profiles::ProfileId>,
    /// The named agent whose session it was, if any.
    pub agent: Option<String>,
    /// The CLI's own conversation id (Claude's session id, Codex's thread), when its hooks named one.
    pub conversation: Option<String>,
    /// The model of its last start that worked, as passed to the CLI (None: the CLI's own default,
    /// a shell, two Codex model flags, or a tab closed before Muster kept it). `kind` is that
    /// start's too. A switch inside the CLI (`/model`) isn't seen.
    pub model: Option<String>,
    /// The effort level it was started with, likewise.
    pub effort: Option<String>,
    /// None: the process was still running when the tab closed (closing stopped it).
    pub exit_code: Option<i32>,
    pub created_at: i64,
    pub ended_at: i64,
}

/// How many closed sessions `Store` keeps for the "Archived sessions" list.
pub const ENDED_SESSIONS_KEPT: i64 = 1000;
/// Longest name, title, channel name, model or effort an `EndedSession` keeps (characters); folders keep
/// `ENDED_PATH_MAX`. Bounds what one list answer can hold, whatever a tab was named.
pub const ENDED_NAME_MAX: usize = 300;
pub const ENDED_PATH_MAX: usize = 4096;

/// `s` cut to at most `max` characters.
pub fn clip(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Timeline / event-log entry kinds. Terminal output is NOT stored here (see session logs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// Human wrote a note in the channel. data: {text}
    Note,
    /// Human (or MCP) sent a prompt to an agent. data: {text, session_id, from, queued}
    Prompt,
    /// data: {session_id, from, to, detail}
    StateChange,
    /// data: {session_id, kind, name, parent_id?}
    SessionStarted,
    /// data: {session_id, exit_code}
    SessionExited,
    /// Hook callback. data: {session_id, event, summary: {tool_name?, notification_type?, …}}
    /// (identifying fields only, never the full payload)
    Hook,
    /// An agent called an MCP tool. data: {session_id, tool, args, ok}
    McpCall,
    /// Agent posted to the channel via MCP. data: {session_id, text}
    AgentPost,
    /// data: {session_id, decision}
    Approval,
    /// Generic daemon notice. data: {text, level}
    System,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub id: i64,
    pub channel_id: Option<ChannelId>,
    pub session_id: Option<SessionId>,
    pub kind: EventKind,
    pub data: serde_json::Value,
    /// Unix ms.
    pub ts: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Approve,
    /// Approve and don't ask again for this kind of action (if the CLI offers it).
    ApproveAlways,
    Deny,
}

/// One entry in the decision inbox. Derived from session state; not persisted separately.
#[allow(dead_code)] // wire type documented for clients; not built by the daemon yet
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboxItem {
    pub session_id: SessionId,
    pub channel_id: ChannelId,
    pub state: AgentState,
    pub detail: Option<String>,
    pub since: i64,
}

/// Where `UiPrefs` are kept (`runtime_state`).
pub const UI_PREFS_KEY: &str = "ui-prefs";

/// Preferences every window shares, kept by the backend so a new native window knows them
/// before it is built and a browser elsewhere starts with them (`prefs.get` / `prefs.set`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiPrefs {
    /// Native windows show the system title bar.
    pub decorations: bool,
    /// Absolute path of the shell new shell sessions run. None: the account's login shell
    /// (`adapters::shell::user_shell`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    /// Warn when an agent's prompt cache has likely expired (src/cache.rs).
    pub cache_warn: bool,
    /// Each CLI/provider pair's prompt-cache lifetime, in minutes.
    pub cache_ttl: crate::cache::CacheTtl,
    /// Muster starts a resting named agent with a very large conversation in a new one by itself
    /// (src/auto_reset.rs). Off by default; changed only by a click in Muster's window.
    pub auto_reset: bool,
    /// Muster types automated messages into Antigravity agents and sessions (src/agy_switch.rs).
    /// Off by default, also for preferences saved before it existed; turned on only by the owner.
    pub antigravity_messaging: bool,
    /// What each browser once kept to itself (theme, font size, hidden alerts, recent folders).
    /// Always sent, `{}` until a page saves any.
    #[serde(deserialize_with = "crate::viewer_prefs::lenient")]
    pub viewer: crate::viewer_prefs::ViewerPrefs,
    /// Raised by every `prefs.set`, so a client can tell a stale reply from a newer change.
    pub revision: u64,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self { decorations: true, shell: None, cache_warn: true, cache_ttl: Default::default(), auto_reset: false,
            antigravity_messaging: false, viewer: Default::default(), revision: 0 }
    }
}

/// `prefs.set`: only the fields given change.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiPrefsChange {
    pub decorations: Option<bool>,
    /// A path or a name on `PATH`; "" goes back to the login shell.
    pub shell: Option<String>,
    pub cache_warn: Option<bool>,
    pub cache_ttl: Option<crate::cache::CacheTtlChange>,
    /// Only from a click in Muster's window (`rpc::dispatch_via`, `Via::Window`).
    pub auto_reset: Option<bool>,
    /// Only through `agy_switch`: on takes the owner (`rpc::dispatch_via`).
    pub antigravity_messaging: Option<bool>,
    pub viewer: Option<crate::viewer_prefs::ViewerPrefsChange>,
    /// A browser's own earlier preferences: each is taken only if none was ever saved.
    pub seed_viewer: Option<crate::viewer_prefs::ViewerPrefsChange>,
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
