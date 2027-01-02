//! SQLite persistence (rusqlite, bundled). The Hub keeps everything in memory and writes
//! through to this store; the store is only read in bulk at daemon start (and for timelines).
//!
//! Lock order: callers may hold a Hub lock while calling into the store, never the reverse.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Context;
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::model::*;
use crate::usage_history::{Change, Point, Sample};

mod blocked;
mod unlisted;

/// A persisted window row.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredWindow {
    pub id: WindowId,
    pub name: String,
    pub last_focused_at: i64,
    pub created_at: i64,
    pub layout: Option<serde_json::Value>,
}

/// Session fields that are persisted but not part of `SessionInfo`.
#[derive(Debug, Clone)]
pub struct StoredSession {
    pub info: SessionInfo,
    pub extra_args: Vec<String>,
}

/// Application-owned identity and credentials for a host-owned terminal run.
/// Written before spawn so a lost response can be reconciled without another process.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StoredTerminal {
    pub host_instance: String,
    pub token: String,
    pub port_base: u16,
    pub spec: muster_terminal_protocol::SpawnSpec,
    /// Where `spec` had the OpenRouter key, stored empty (src/openrouter.rs `redact_spec`).
    #[serde(default, skip_serializing_if = "crate::openrouter::KeyRefs::is_empty")]
    pub key_refs: crate::openrouter::KeyRefs,
    /// The fingerprint of the OpenRouter key this run was launched with (never the key): the
    /// spend caps refuse unattended work for a run whose key isn't the one the backend reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_fp: Option<String>,
    /// What this launch runs with. None: an older backend prepared it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<Launch>,
    pub pending: bool,
    pub retired: bool,
}

/// What one launch ran with, for the closed tab's record (`EndedSession`). Fixed when the launch
/// is prepared: the tab's own kind, account and arguments are its next start's, and change
/// before that start is known to work (or while a launch is still unconfirmed).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Launch {
    pub kind: SessionKind,
    pub account_profile_id: Option<i64>,
    /// None: it passed no model, so the CLI's own default ran.
    pub model: Option<String>,
    /// None: likewise.
    pub effort: Option<String>,
}

impl Launch {
    pub fn new(kind: SessionKind, account_profile_id: Option<i64>, extra_args: &[String]) -> Self {
        let (model, effort) = crate::adapters::model_and_effort(kind, extra_args);
        Launch { kind, account_profile_id, model, effort }
    }

    /// Decoding a CLI override can reveal a key that wasn't literal in the arguments.
    pub fn redact(&mut self, key: Option<&crate::openrouter::ApiKey>) {
        let Some(key) = key else { return };
        for value in self.model.iter_mut().chain(&mut self.effort) {
            key.redact(value);
        }
    }
}

/// A tab's last launch that the host confirmed started (`runtime_state` key
/// `last-launch:<session>`). A start that fails leaves it, so a closed tab's record says what
/// ran and not what was tried. `generation`: that run, so a run an older backend started since
/// (it saves none) is told apart (`hub::last_launch_at_load`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LastLaunch {
    pub generation: u64,
    pub launch: Launch,
}

fn last_launch_key(session: SessionId) -> String {
    format!("last-launch:{session}")
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HookCursor {
    pub instance: String,
    pub sequence: i64,
}

/// Hook-derived runtime facts, committed with the inbox cursor and session state.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct HookSession {
    pub generation: u64,
    pub subagents: u32,
    pub last_hook_at: i64,
    /// Work the run started in the background that hasn't reported back (src/sleep.rs).
    #[serde(default, skip_serializing_if = "crate::sleep::Background::is_empty")]
    pub background: crate::sleep::Background,
    /// The run's conversation (Claude: the latest reported id; Codex: its top-level thread),
    /// `Hub::conversation_after_hook`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<String>,
    /// Codex: `conversation` is known to be the top-level thread (the run resumed it, or its
    /// SessionStart hook named it), not only the first thread that finished a turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub conversation_sure: bool,
    /// Not part of the record: the session's new stored arguments, saved in the same
    /// transaction as the hook that changed them.
    #[serde(skip)]
    pub extra_args: Option<Vec<String>>,
    /// Not part of the record: a Codex tab's new saved thread (Some(None): forget it), saved
    /// in the same transaction (`CodexThread`).
    #[serde(skip)]
    pub tab_thread: Option<Option<CodexThread>>,
    /// Not part of the record: a Codex agent's new conversation (Some(None): forget it).
    #[serde(skip)]
    pub thread: Option<Option<String>>,
    /// Not part of the record: the hook came from a run Start fresh is replacing, so it changes
    /// no conversation an agent resumes.
    #[serde(skip)]
    pub fenced: bool,
    /// Not part of the record: a Codex notify from a thread that isn't the run's top-level
    /// one (a sub-agent's turn): no reply, no state.
    #[serde(skip)]
    pub child: bool,
}

/// The Codex thread a tab's next start reopens (`runtime_state` key `codex-thread:<session>`),
/// kept out of `sessions.extra_args` so older backends, whose argument check has no such flag,
/// can still restart the tab. `generation`: the run that last carried it; a start resumes it
/// only from that run, so a run an older backend started in between (a new conversation) wins.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CodexThread {
    pub thread: String,
    pub generation: u64,
}

fn save_codex_thread(conn: &Connection, session: SessionId, thread: Option<&CodexThread>) -> anyhow::Result<()> {
    match thread {
        Some(t) => conn.execute("INSERT INTO runtime_state(key,record) VALUES (?1,?2)
            ON CONFLICT(key) DO UPDATE SET record=excluded.record", params![codex_thread_key(session), serde_json::to_string(t)?])?,
        None => conn.execute("DELETE FROM runtime_state WHERE key=?1", [codex_thread_key(session)])?,
    };
    Ok(())
}

fn confirm_codex_agent_thread(conn: &Connection, agent: i64, thread: Option<&str>) -> anyhow::Result<()> {
    match thread {
        Some(t) => conn.execute("INSERT INTO runtime_state(key,record) VALUES (?1,?2)
            ON CONFLICT(key) DO UPDATE SET record=excluded.record", params![codex_agent_thread_key(agent), serde_json::to_string(t)?])?,
        None => conn.execute("DELETE FROM runtime_state WHERE key=?1", [codex_agent_thread_key(agent)])?,
    };
    Ok(())
}

pub fn codex_thread_key(session: SessionId) -> String {
    format!("codex-thread:{session}")
}

/// A Codex agent's `resume_id` as this backend saved it (`runtime_state` key
/// `codex-agent-thread:<agent>`). Older backends saved every notify's thread (Codex's title
/// requests and sub-agents' included) without it: a record that doesn't match is not resumed.
pub fn codex_agent_thread_key(agent: i64) -> String {
    format!("codex-agent-thread:{agent}")
}

/// The counted rows and the timestamp at the beginning of their rolling window.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DailyUsage {
    pub count: usize,
    pub oldest: i64, // zero when the window is empty
}

/// Which daily cap refused a message (`insert_agent_message_capped`), with the count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapHit {
    /// New messages of any origin, excluding answers to the receiving agent's own messages.
    All(DailyUsage),
    /// Unattended messages (any origin but the human's).
    Unattended(usize),
    /// Quiet messages still waiting for the receiver's next turn (src/quiet.rs).
    Waiting(usize),
}

/// A text column as it is on disk. Damage can leave a BLOB or bytes that aren't UTF-8 there.
/// Reading a `String` then refuses the whole row, with the columns that are still good.
struct Record(Option<String>);

impl rusqlite::types::FromSql for Record {
    fn column_result(v: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
        Ok(Self(match v {
            rusqlite::types::ValueRef::Text(t) => String::from_utf8(t.to_vec()).ok(),
            _ => None,
        }))
    }
}

impl Record {
    fn text(&self) -> anyhow::Result<&str> {
        self.0.as_deref().context("the record isn't text")
    }
    fn card(&self) -> anyhow::Result<crate::cards::Card> {
        Ok(serde_json::from_str(self.text()?)?)
    }
}

#[derive(Clone)]
pub struct Store {
    conn: std::sync::Arc<Mutex<Connection>>,
    directory: std::path::PathBuf,
}

/// Reserve sequence ranges durably before publishing any values. Unused numbers are
/// skipped after a backend crash, so an old client's approval cannot name a new prompt.
pub struct StateSequences {
    store: Store,
    available: Mutex<std::ops::Range<u64>>,
}

impl StateSequences {
    pub fn new(store: &Store) -> Self {
        Self { store: store.clone(), available: Mutex::new(0..0) }
    }

    pub fn next(&self) -> anyhow::Result<u64> {
        let mut range = self.available.lock();
        if range.is_empty() {
            let mut conn = self.store.conn.lock();
            let transaction = conn.transaction()?;
            let previous: Option<String> = transaction.query_row(
                "SELECT record FROM runtime_state WHERE key='state-sequence-end'", [], |row| row.get(0),
            ).optional()?;
            // Start above all values used by the pre-host backend.
            let start = previous.map(|text| text.parse::<u64>()).transpose()?.unwrap_or(1 << 32);
            let end = start.checked_add(4096).context("state sequence exhausted")?;
            anyhow::ensure!(end <= (1 << 53) - 1, "state sequence exceeds exact JavaScript integers");
            transaction.execute(
                "INSERT INTO runtime_state(key, record) VALUES ('state-sequence-end', ?1)
                 ON CONFLICT(key) DO UPDATE SET record=excluded.record", [end.to_string()],
            )?;
            transaction.commit()?;
            *range = start..end;
        }
        Ok(range.next().expect("reserved nonempty sequence range"))
    }
}

const MIGRATIONS: &[&str] = &[
    // v1
    r#"
    CREATE TABLE workspaces (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL,
        path TEXT NOT NULL UNIQUE,
        is_git INTEGER NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE channels (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        workspace_id INTEGER NOT NULL,
        name TEXT NOT NULL,
        cwd TEXT NOT NULL,
        branch TEXT,
        base_branch TEXT,
        owns_worktree INTEGER NOT NULL,
        port_base INTEGER NOT NULL,
        archived INTEGER NOT NULL DEFAULT 0,
        layout TEXT,
        created_at INTEGER NOT NULL,
        last_read_at INTEGER NOT NULL,
        sort_order INTEGER NOT NULL
    );
    CREATE TABLE sessions (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        channel_id INTEGER NOT NULL,
        kind TEXT NOT NULL,
        name TEXT NOT NULL,
        cwd TEXT NOT NULL,
        state TEXT NOT NULL,
        state_detail TEXT,
        state_since INTEGER NOT NULL,
        title TEXT,
        parent_id INTEGER,
        pid INTEGER,
        exit_code INTEGER,
        cols INTEGER NOT NULL,
        rows INTEGER NOT NULL,
        queued INTEGER NOT NULL DEFAULT 0,
        extra_args TEXT NOT NULL DEFAULT '[]',
        created_at INTEGER NOT NULL
    );
    CREATE TABLE events (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        channel_id INTEGER,
        session_id INTEGER,
        kind TEXT NOT NULL,
        data TEXT NOT NULL,
        ts INTEGER NOT NULL
    );
    CREATE INDEX events_channel ON events(channel_id, id);
    "#,
    // v2: session id of the last process (to reap leftovers after a restart), event retention
    // (index on ts), hook events keep a summary only.
    r#"
    ALTER TABLE sessions ADD COLUMN sid INTEGER;
    ALTER TABLE sessions ADD COLUMN run_marker TEXT;
    UPDATE sessions SET sid = pid WHERE pid IS NOT NULL;
    CREATE INDEX events_ts ON events(ts);
    CREATE INDEX events_session ON events(session_id);
    UPDATE events SET data = json_object(
        'session_id', json_extract(data, '$.session_id'),
        'event', json_extract(data, '$.event'),
        'summary', json_object())
    WHERE kind = 'hook' AND json_valid(data);
    "#,
    // v3: per-channel agent permission profile (JSON `Permissions`; '{}' = the defaults).
    r#"
    ALTER TABLE channels ADD COLUMN permissions TEXT NOT NULL DEFAULT '{}';
    CREATE TABLE reap (
        session_id INTEGER NOT NULL,
        sid INTEGER NOT NULL,
        run_marker TEXT NOT NULL,
        PRIMARY KEY (session_id, sid)
    );
    "#,
    // v4: client windows (a channel is a tab in one window), auto-named channels. Existing
    // live channels go into window 1 in their sort order (renumbered 0..), keeping their names.
    r#"
    CREATE TABLE windows (
        id INTEGER PRIMARY KEY,
        name TEXT NOT NULL,
        last_focused_at INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL
    );
    ALTER TABLE channels ADD COLUMN window_id INTEGER;
    ALTER TABLE channels ADD COLUMN auto_named INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE channels ADD COLUMN first_prompt TEXT;
    INSERT INTO windows (id, name, last_focused_at, created_at)
        VALUES (1, '1', 0, CAST(strftime('%s', 'now') AS INTEGER) * 1000);
    UPDATE channels SET window_id = 1,
        sort_order = (SELECT r.rn FROM (
            SELECT id, ROW_NUMBER() OVER (ORDER BY sort_order, id) - 1 AS rn
            FROM channels WHERE archived = 0) r WHERE r.id = channels.id)
    WHERE archived = 0;
    "#,
    // v5: groups layout. A tab is a session, so each session belongs to a window (at first its
    // channel's), and a window keeps its split layout (opaque JSON from the frontend).
    r#"
    ALTER TABLE windows ADD COLUMN layout TEXT;
    ALTER TABLE sessions ADD COLUMN window_id INTEGER;
    UPDATE sessions SET window_id = (SELECT c.window_id FROM channels c WHERE c.id = sessions.channel_id);
    "#,
    // v6: paired remote devices (docs/ANDROID.md) and the origins their pages are served from.
    r#"
    CREATE TABLE devices (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL,
        token_hash TEXT NOT NULL UNIQUE,
        scopes TEXT NOT NULL,
        ts_login TEXT,
        created_at INTEGER NOT NULL,
        last_seen_at INTEGER NOT NULL,
        last_source TEXT,
        expires_at INTEGER NOT NULL,
        revoked_at INTEGER
    );
    CREATE TABLE remote_origins (
        origin TEXT PRIMARY KEY,
        added_at INTEGER NOT NULL
    );
    "#,
    // v7: bots (PLAN.md §10) and the messages muster delivered to them (origin rule, hop
    // limit, daily cap, replies). Messages live in their own table rather than the event log:
    // retention never prunes them, and the daily cap and reply lookups are indexed queries.
    r#"
    CREATE TABLE bots (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL UNIQUE COLLATE NOCASE,
        kind TEXT NOT NULL,
        model TEXT,
        effort TEXT,
        persona TEXT NOT NULL DEFAULT '',
        home_dir TEXT NOT NULL,
        permissions TEXT NOT NULL DEFAULT '{}',
        accepts_origins TEXT NOT NULL DEFAULT '["human"]',
        session_id INTEGER,
        resume_id TEXT,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE bot_messages (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        from_label TEXT NOT NULL,
        from_session INTEGER,
        to_bot INTEGER NOT NULL,
        to_session INTEGER,
        origin TEXT NOT NULL,
        hop INTEGER NOT NULL,
        reply_to INTEGER,
        created_at INTEGER NOT NULL,
        reply TEXT,
        replied_at INTEGER
    );
    CREATE INDEX bot_messages_to ON bot_messages(to_bot, created_at);
    "#,
    // v8: each bot's own tab (never one found by name, which could have a wider profile).
    r#"
    ALTER TABLE bots ADD COLUMN channel_id INTEGER;
    "#,
    // v9: bots are now "agents" (tables, columns and index renamed), with an autostart flag;
    // messages keep their text and, for a refused one, the reason (the sidebar's message log).
    // Home dirs and the agents workspace move from `<data>/bots` to `<data>/agents` at daemon
    // start, together with the folders (`agents::relocate_homes`), so a record never points at a
    // folder that didn't move.
    r#"
    ALTER TABLE bots RENAME TO agents;
    ALTER TABLE bot_messages RENAME TO agent_messages;
    ALTER TABLE agent_messages RENAME COLUMN to_bot TO to_agent;
    DROP INDEX IF EXISTS bot_messages_to;
    CREATE INDEX agent_messages_to ON agent_messages(to_agent, created_at);
    ALTER TABLE agents ADD COLUMN autostart INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE agent_messages ADD COLUMN text TEXT;
    ALTER TABLE agent_messages ADD COLUMN refused TEXT;
    "#,
    // v10: application metadata for terminal runs owned by the independent host.
    r#"
    CREATE TABLE terminal_runs (
        session_id INTEGER PRIMARY KEY,
        record TEXT NOT NULL
    );
    "#,
    // v11: application runtime state that must survive backend replacement.
    r#"
    CREATE TABLE runtime_state (
        key TEXT PRIMARY KEY,
        record TEXT NOT NULL
    );
    "#,
    // v12: record MCP-created channels atomically with their creation.
    "CREATE TABLE mcp_channels(channel_id INTEGER PRIMARY KEY);",
    // v13: local Claude configuration references, never provider credentials.
    r#"
    CREATE TABLE account_profiles (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL COLLATE NOCASE UNIQUE,
        config_dir TEXT NOT NULL UNIQUE,
        enabled INTEGER NOT NULL DEFAULT 1,
        created_at INTEGER NOT NULL
    );
    ALTER TABLE workspaces ADD COLUMN account_profile_id INTEGER;
    ALTER TABLE sessions ADD COLUMN account_profile_id INTEGER;
    ALTER TABLE agents ADD COLUMN account_profile_id INTEGER;
    "#,
    // v14: agent panels and their durable, bounded return channel.
    r#"
    CREATE TABLE panels (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        channel_id INTEGER NOT NULL,
        session_id INTEGER NOT NULL,
        title TEXT NOT NULL,
        app TEXT NOT NULL,
        csp TEXT NOT NULL,
        revision INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        closed INTEGER NOT NULL DEFAULT 0,
        record TEXT NOT NULL
    );
    CREATE INDEX panels_channel ON panels(channel_id);
    CREATE TABLE panel_events (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        panel_id INTEGER NOT NULL,
        record TEXT NOT NULL
    );
    CREATE INDEX panel_events_panel ON panel_events(panel_id, id);
    "#,
    // v15: events shown to an agent only as a placeholder stay fetchable by id (`panel_event`).
    r#"
    ALTER TABLE panel_events ADD COLUMN parked INTEGER NOT NULL DEFAULT 0;
    "#,
    // v16: a named agent's tab the human closed keeps running, hidden (`session.hide`).
    r#"
    ALTER TABLE sessions ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0;
    "#,
    // v17: plain-text notes shared by the human and agents (src/notes.rs).
    r#"
    CREATE TABLE notes (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        title TEXT NOT NULL,
        body TEXT NOT NULL,
        rev INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        updated_by TEXT NOT NULL,
        window_id INTEGER,
        beside INTEGER,
        version INTEGER NOT NULL DEFAULT 1
    );
    "#,
    // v18: where an agent's model runs (src/openrouter.rs), and what each session's run bills
    // to; existing ones keep the subscription. Never a key: that stays in the daemon's memory.
    r#"
    ALTER TABLE agents ADD COLUMN provider TEXT NOT NULL DEFAULT 'subscription';
    ALTER TABLE sessions ADD COLUMN provider TEXT NOT NULL DEFAULT 'subscription';
    "#,
    // v19: schedules (src/schedules/): each one's settings and timing as a JSON record, and one
    // row per run. A run's text and reply stay in agent_messages (`msg_id`); the row holds when,
    // how it went and why. A slot (the planned time) is claimed at most once per schedule:
    // the unique index is what keeps a schedule from firing twice for one time.
    r#"
    CREATE TABLE schedules (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        agent_id INTEGER NOT NULL,
        record TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE INDEX schedules_agent ON schedules(agent_id);
    CREATE TABLE schedule_runs (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        schedule_id INTEGER NOT NULL,
        slot INTEGER NOT NULL,
        kind TEXT NOT NULL,
        started_at INTEGER NOT NULL,
        msg_id INTEGER,
        outcome TEXT NOT NULL,
        reason TEXT,
        finished_at INTEGER,
        noted INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX schedule_runs_schedule ON schedule_runs(schedule_id, id);
    CREATE INDEX schedule_runs_msg ON schedule_runs(msg_id);
    CREATE UNIQUE INDEX schedule_runs_slot ON schedule_runs(schedule_id, slot) WHERE kind != 'manual';
    "#,
    // v20: cold prompt cache (src/cache.rs): when each agent session last talked to its model,
    // and, for a message Muster typed into an agent whose cache had likely expired, how long
    // that agent had been idle (NULL: it was warm, or from before this was kept).
    r#"
    ALTER TABLE sessions ADD COLUMN last_turn_at INTEGER;
    ALTER TABLE agent_messages ADD COLUMN cold_idle_ms INTEGER;
    "#,
    // v21: scheduling Phase 2 (src/schedules/). Runs started by an event (a note, a branch,
    // GitHub, a trigger URL) and the "Then…" steps of a chain are runs of their schedule too:
    // a step names the run it follows (`parent_run`), its place in the chain (`step`: `s`/`f`
    // per level, success or failure) and its own agent; a triggered run keeps what happened
    // (`event`, JSON). Only timed slots (scheduled, catch-up) are unique per schedule. A note
    // fires triggers only once the human switched `triggers` on for it (never an agent).
    r#"
    ALTER TABLE schedule_runs ADD COLUMN parent_run INTEGER;
    ALTER TABLE schedule_runs ADD COLUMN step TEXT;
    ALTER TABLE schedule_runs ADD COLUMN agent_id INTEGER;
    ALTER TABLE schedule_runs ADD COLUMN event TEXT;
    DROP INDEX schedule_runs_slot;
    CREATE UNIQUE INDEX schedule_runs_slot ON schedule_runs(schedule_id, slot) WHERE kind IN ('scheduled', 'catch_up');
    ALTER TABLE notes ADD COLUMN triggers INTEGER NOT NULL DEFAULT 0;
    "#,
    // v22: Claude usage windows reported to the status line (src/usage.rs). One row per window
    // per profile key the reporting session was pinned to ('default' or 'profile:<id>'); what
    // each session's latest run last reported (to tell fresh data from a redraw); and which
    // profiles the human declared to be one account. Numbers and times only, never credentials.
    r#"
    CREATE TABLE usage_observations (
        account TEXT NOT NULL,
        window TEXT NOT NULL,
        record TEXT NOT NULL,
        PRIMARY KEY (account, window)
    );
    CREATE TABLE usage_runs (
        session_id INTEGER PRIMARY KEY,
        record TEXT NOT NULL
    );
    ALTER TABLE account_profiles ADD COLUMN account_group TEXT;
    "#,
    // v23: phone alerts (src/push.rs): one Web Push subscription per paired device, with how its
    // last delivery went. Foreign keys are off, so revoking a device deletes its row explicitly.
    r#"
    CREATE TABLE push_subscriptions (
        device_id INTEGER PRIMARY KEY,
        endpoint TEXT NOT NULL,
        p256dh TEXT NOT NULL,
        auth TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        last_ok_at INTEGER,
        last_error TEXT,
        last_error_at INTEGER
    );
    "#,
    // v24: sleep and wake for named agents (src/sleep.rs): how long an agent may sit idle before
    // Muster stops its process (NULL: never), and since when it is asleep (NULL: awake). An
    // asleep agent keeps its tab and record; the next message resumes its conversation. While
    // asleep, `autostart` reads 0 and `asleep_autostart` holds the setting, so an older backend
    // (which knows nothing of sleep) never starts it at its own start; `asleep_generation` is
    // the run the sleep was stopping, so a restart that cut the stop off finishes it.
    r#"
    ALTER TABLE agents ADD COLUMN sleep_after_min INTEGER;
    ALTER TABLE agents ADD COLUMN asleep_at INTEGER;
    ALTER TABLE agents ADD COLUMN asleep_autostart INTEGER;
    ALTER TABLE agents ADD COLUMN asleep_generation INTEGER;
    "#,
    // v25: late replies (src/agent_reply.rs). `delivered_at`: when Muster typed the message into
    // the agent (an agent may reply only to a message it received). `answer`: the agent's later
    // reply as JSON (`agent_reply::Answer`: text, time, route, how it reached the asker), stored
    // before it is delivered so a backend restart can't lose it.
    r#"
    ALTER TABLE agent_messages ADD COLUMN delivered_at INTEGER;
    ALTER TABLE agent_messages ADD COLUMN answer TEXT;
    CREATE INDEX agent_messages_answered ON agent_messages(id) WHERE answer IS NOT NULL;
    "#,
    // v26: notes belong to channel workspaces. The UI migrates legacy notes from their tile
    // placement; notes made by agents can already inherit the opener's channel.
    r#"
    ALTER TABLE notes ADD COLUMN channel_id INTEGER;
    "#,
    // v27: an agent's persistent home and working repository are independent.
    r#"
    ALTER TABLE agents ADD COLUMN working_location TEXT NOT NULL DEFAULT '{"mode":"home"}';
    ALTER TABLE agents ADD COLUMN reset_on_next_start INTEGER NOT NULL DEFAULT 0;
    "#,
    // v28: a named agent moved to another Claude account (docs/ACCOUNT_PROFILES.md "Moving a
    // named agent to another account"): until its first start there, the move that start hands
    // off from, as JSON (`agents::Handoff`: the profile the old conversation lives on, when, and
    // the owner's reason). NULL: no move pending. An older backend ignores it; the move's
    // `account_profile_id` and `reset_on_next_start` still apply there, without the handoff.
    r#"
    ALTER TABLE agents ADD COLUMN handoff_from TEXT;
    "#,
    // v29: self handoff (src/self_handoff.rs): whether the human let the agent ask for its own
    // fresh start (0: no, the default; only the human turns it on), and when it last cleared its
    // conversation that way (Unix ms; the rate limit). An older backend ignores both.
    r#"
    ALTER TABLE agents ADD COLUMN self_handoff INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE agents ADD COLUMN self_handoff_at INTEGER;
    "#,
    // v30: questions for the human (src/questions.rs). The id is the question's number (Q<id>),
    // never reused (AUTOINCREMENT); `record` is the whole question as JSON, its answer and that
    // answer's delivery included; `status` and the asker's ids are copied out for queries. An
    // older backend never reads the table.
    r#"
    CREATE TABLE questions (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        status TEXT NOT NULL,
        asker_agent INTEGER,
        asker_session INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        record TEXT NOT NULL
    );
    CREATE INDEX questions_status ON questions(status, id);
    "#,
    // v31: pull requests for the human to merge (src/prs.rs). The id is the card's number (P<id>);
    // `record` is the whole card as JSON (its GitHub read, merge and messages to the poster
    // included); `status`, the poster's ids and the pull request are copied out for queries. A
    // pull request has one open card at a time (`prs_open`): posting it again replaces that card.
    // `repo` is lowercase (GitHub's names ignore case). An older backend never reads the table.
    r#"
    CREATE TABLE prs (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        status TEXT NOT NULL,
        poster_agent INTEGER,
        poster_session INTEGER NOT NULL,
        repo TEXT NOT NULL,
        number INTEGER NOT NULL,
        head_sha TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        record TEXT NOT NULL
    );
    CREATE INDEX prs_status ON prs(status, id);
    CREATE UNIQUE INDEX prs_open ON prs(repo, number) WHERE status IN ('waiting', 'merging', 'stale', 'changes_asked');
    "#,
    // v32: quiet messages (src/quiet.rs). A message sent with wake=false waits for the
    // receiver's next turn instead of being typed in: `quiet` = 1 on an agent's message; it was
    // handed to a turn's hook at `offered_at` and confirmed shown at `shown_at` (the turn's
    // inbox callback), or expired unseen at `expired_at`. `quiet_messages` holds the same for
    // ordinary sessions (send_message), dropped (`dropped` says why) when the session's process
    // ends. `offered_run`: the run (terminal generation) a turn's hook offered it to; only a later
    // hook of that run confirms it shown. `width`: the receiver's Claude permission mode the send
    // was checked against (`quiet::width`); a run wider than that doesn't take it. On
    // `quiet_messages`, `to_run`: the run the send was checked against (only that run takes it),
    // `reply_to`: the message the sender was handling, and `late_reply_to`: the message a quiet
    // late reply answers (one per answered message and session, so a restart can't keep it twice;
    // ordinary sends never set it).
    // `tools_up_front`: the agent's sessions load Muster's message tools without tool search.
    // An older backend ignores all of it (it would show a waiting quiet message as delivered).
    r#"
    ALTER TABLE agent_messages ADD COLUMN quiet INTEGER;
    ALTER TABLE agent_messages ADD COLUMN offered_at INTEGER;
    ALTER TABLE agent_messages ADD COLUMN offered_run INTEGER;
    ALTER TABLE agent_messages ADD COLUMN shown_at INTEGER;
    ALTER TABLE agent_messages ADD COLUMN expired_at INTEGER;
    ALTER TABLE agent_messages ADD COLUMN width INTEGER;
    CREATE INDEX agent_messages_waiting ON agent_messages(to_agent, id)
        WHERE quiet = 1 AND shown_at IS NULL AND expired_at IS NULL AND refused IS NULL;
    CREATE TABLE quiet_messages (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        to_session INTEGER NOT NULL,
        from_label TEXT NOT NULL,
        from_session INTEGER,
        origin TEXT NOT NULL,
        hop INTEGER NOT NULL,
        text TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        offered_at INTEGER,
        offered_run INTEGER,
        shown_at INTEGER,
        dropped TEXT,
        to_run INTEGER NOT NULL,
        width INTEGER NOT NULL,
        reply_to INTEGER,
        late_reply_to INTEGER
    );
    CREATE INDEX quiet_messages_waiting ON quiet_messages(to_session, id) WHERE shown_at IS NULL AND dropped IS NULL;
    CREATE UNIQUE INDEX quiet_messages_late_reply ON quiet_messages(to_session, late_reply_to) WHERE late_reply_to IS NOT NULL;
    ALTER TABLE agents ADD COLUMN tools_up_front INTEGER NOT NULL DEFAULT 0;
    "#,
    // v33: `lead`: the human made this Claude agent a lead agent (`Agent::lead`): what it sends
    // and spawns counts as the human's, whatever started its turn. An older backend ignores it
    // (the agent's sends are checked by their own origin again).
    r#"
    ALTER TABLE agents ADD COLUMN lead INTEGER NOT NULL DEFAULT 0;
    "#,
    // v34: closed tabs for the "Archived sessions" list (`EndedSession`): one row per removed
    // session, facts only (no output), written with the removal. An older backend ignores it.
    r#"
    CREATE TABLE ended_sessions (
        id INTEGER PRIMARY KEY,
        channel_id INTEGER NOT NULL,
        channel_name TEXT NOT NULL,
        kind TEXT NOT NULL,
        name TEXT NOT NULL,
        title TEXT,
        cwd TEXT NOT NULL,
        account_profile_id INTEGER,
        agent TEXT,
        conversation TEXT,
        exit_code INTEGER,
        created_at INTEGER NOT NULL,
        ended_at INTEGER NOT NULL
    );
    CREATE INDEX ended_sessions_newest ON ended_sessions(ended_at, id);
    "#,
    // v35: `spawn_workspaces`: the workspaces besides its own the human lets this agent start
    // sessions in (`Agent::spawn_workspaces`), a JSON list of workspace ids. An older backend
    // ignores it (its agents stay in their own workspace).
    // `sessions.delegated_by`: the named agent that started this session (or an ancestor of it) in
    // a workspace other than its own, under that grant (`SessionInfo::delegated_by`).
    r#"
    ALTER TABLE agents ADD COLUMN spawn_workspaces TEXT NOT NULL DEFAULT '[]';
    ALTER TABLE sessions ADD COLUMN delegated_by INTEGER;
    "#,
    // v36: only newly attributed final messages enter delivery. NULL keeps old log entries
    // historical. A waiting ask or the transaction inserting a carrier settles a pending row.
    r#"
    ALTER TABLE agent_messages ADD COLUMN final_delivery TEXT;
    CREATE INDEX agent_messages_pending_final ON agent_messages(id) WHERE final_delivery = '"pending"';
    "#,
    // v37: usage over time (src/usage_history.rs): one row per reading of one window of one
    // account (Claude: per configuration folder; Codex; each Antigravity pool), numbers and
    // times only. Seeded with the Claude readings already confirmed fresh, so the chart starts
    // with what Muster knows. An older backend ignores it.
    r#"
    CREATE TABLE usage_history (
        tool TEXT NOT NULL,
        account TEXT NOT NULL,
        window_minutes INTEGER NOT NULL,
        at INTEGER NOT NULL,
        used REAL NOT NULL,
        resets_at INTEGER,
        PRIMARY KEY (tool, account, window_minutes, at)
    ) WITHOUT ROWID;
    CREATE INDEX usage_history_at ON usage_history(at);
    INSERT OR IGNORE INTO usage_history(tool, account, window_minutes, at, used, resets_at)
        SELECT 'claude', account, CASE window WHEN 'five_hour' THEN 300 ELSE 10080 END,
            json_extract(record, '$.observed_at'), json_extract(record, '$.used_percentage'),
            json_extract(record, '$.resets_at')
        FROM usage_observations
        WHERE window IN ('five_hour', 'seven_day') AND json_valid(record)
            AND typeof(json_extract(record, '$.observed_at')) = 'integer'
            AND typeof(json_extract(record, '$.used_percentage')) IN ('integer', 'real');
    "#,
    // v38: card job attribution lives on the message, independent of its prompt and sender label.
    r#"
    ALTER TABLE agents ADD COLUMN card_jobs INTEGER NOT NULL DEFAULT 0;
    CREATE TRIGGER card_conversation_changed AFTER UPDATE OF resume_id ON agents
        WHEN OLD.resume_id IS NOT NULL AND NEW.resume_id IS NOT OLD.resume_id
        BEGIN UPDATE agents SET card_jobs=0 WHERE id=NEW.id; END;
    ALTER TABLE agent_messages ADD COLUMN card_source TEXT;
    CREATE UNIQUE INDEX card_source ON agent_messages(card_source) WHERE card_source IS NOT NULL;
    CREATE TRIGGER count_card_job AFTER UPDATE OF delivered_at ON agent_messages
        WHEN NEW.card_source IS NOT NULL AND OLD.delivered_at IS NULL AND NEW.delivered_at IS NOT NULL
        BEGIN UPDATE agents SET card_jobs=card_jobs+1 WHERE id=NEW.to_agent; END;
    DROP INDEX prs_open;
    CREATE UNIQUE INDEX prs_open ON prs(repo, number) WHERE status IN ('writing','waiting','merging','stale','changes_asked');
    "#,
    // v39: Antigravity's old title estimates and screen timestamps went stale once state
    // callbacks took over. Discard them before enabling cache warnings, including the
    // clocks kept for named agents after their sessions closed.
    r#"
    UPDATE sessions SET last_turn_at = NULL WHERE kind = 'antigravity';
    DELETE FROM runtime_state WHERE key IN (
        SELECT 'agent-turn:' || id FROM agents WHERE kind = 'antigravity'
    );
    "#,
    // v40: replay stored readings through the same window rules as new reports (repair_usage).
    "",
    // v41: agent and local app action cards.
    r#"
    CREATE TABLE cards (
      id INTEGER PRIMARY KEY AUTOINCREMENT, source TEXT NOT NULL, external_id TEXT,
      status TEXT NOT NULL, kind TEXT NOT NULL, project TEXT NOT NULL, title TEXT NOT NULL,
      due_at INTEGER, snoozed_until INTEGER, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
      record TEXT NOT NULL
    );
    CREATE INDEX cards_status ON cards(status, id);
    CREATE UNIQUE INDEX cards_external ON cards(source, external_id) WHERE external_id IS NOT NULL;
    "#,
    // v42: older backends ignored this flag for Codex. Require a fresh owner grant.
    "UPDATE agents SET lead = 0 WHERE kind = 'codex';",
    // v43: retain the caller and intended target even after the session or agent goes away.
    r#"
    ALTER TABLE agents ADD COLUMN merge_pr INTEGER NOT NULL DEFAULT 0;
    CREATE TABLE lead_pr_merges (
      id INTEGER PRIMARY KEY AUTOINCREMENT, at_ms INTEGER NOT NULL,
      agent_id INTEGER, agent_name TEXT, session_id INTEGER NOT NULL,
      repo TEXT NOT NULL, number INTEGER, head_sha TEXT NOT NULL, base TEXT NOT NULL,
      reason TEXT NOT NULL, status TEXT NOT NULL, merge_commit TEXT, detail TEXT,
      verified INTEGER NOT NULL DEFAULT 0, charged_at INTEGER
    );
    CREATE INDEX lead_pr_merges_rate ON lead_pr_merges(session_id, charged_at);
    CREATE INDEX lead_pr_refusals ON lead_pr_merges(id) WHERE status = 'refused';
    CREATE TABLE pr_change_requests (
      repo TEXT NOT NULL, number INTEGER NOT NULL, head_sha TEXT NOT NULL, card_id INTEGER NOT NULL,
      PRIMARY KEY(repo, number, head_sha)
    );
    INSERT OR IGNORE INTO pr_change_requests SELECT repo, number, head_sha, id FROM prs
      WHERE status = 'changes_asked' OR CASE WHEN json_valid(record) THEN json_extract(record, '$.changes') END IS NOT NULL;
    CREATE INDEX prs_merged ON prs(repo, number) WHERE status = 'merged';
    "#,
    // v44: distinguish Claude API confirmations from tap readings.
    "ALTER TABLE usage_history ADD COLUMN claude_confirmed INTEGER NOT NULL DEFAULT 0;",
    // v45: v43 can still replay and delete rows in usage_history after a
    // rollback. Keep the evidence outside its replay, including v44's rows.
    // A login change on either backend must still forget the folder's data.
    r#"
    CREATE TABLE claude_confirmations (
        account TEXT NOT NULL, window_minutes INTEGER NOT NULL, at INTEGER NOT NULL,
        used REAL NOT NULL, resets_at INTEGER NOT NULL,
        PRIMARY KEY (account, window_minutes, at)
    ) WITHOUT ROWID;
    CREATE INDEX claude_confirmations_at ON claude_confirmations(at);
    INSERT INTO claude_confirmations
        SELECT account, window_minutes, at, used, resets_at FROM usage_history
        WHERE tool='claude' AND claude_confirmed=1;
    DELETE FROM usage_history WHERE tool='claude' AND claude_confirmed=1;
    CREATE TRIGGER clear_claude_confirmations AFTER DELETE ON usage_observations
        BEGIN DELETE FROM claude_confirmations WHERE account=OLD.account; END;
    "#,
    // v46: the model and effort level a closed tab was started with (`EndedSession`). NULL for
    // tabs closed before this, and for those an older backend closes.
    r#"
    ALTER TABLE ended_sessions ADD COLUMN model TEXT;
    ALTER TABLE ended_sessions ADD COLUMN effort TEXT;
    "#,
    // v47: work a guard, card-writer or a messaging limit stopped (src/blocked.rs). A row is open
    // until its agent gets through (`resolved_at`) or the human puts it aside (`dismissed_at`).
    // `details` is JSON (`blocked::Details`). `blocked_successes` has each actor's last success with a
    // tool, and `guard_log_lines` how often a line of the guard log was read (`Store::take_guard_log`).
    // An older backend never reads any of them.
    r#"
    CREATE TABLE blocked_events (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        created_at INTEGER NOT NULL,
        kind TEXT NOT NULL,
        agent_id INTEGER,
        agent_name TEXT,
        session_id INTEGER,
        tool TEXT NOT NULL,
        target TEXT,
        reason TEXT NOT NULL,
        source TEXT NOT NULL,
        resolved_at INTEGER,
        dismissed_at INTEGER,
        details TEXT
    );
    CREATE INDEX blocked_events_kind ON blocked_events(created_at, kind, resolved_at);
    CREATE INDEX blocked_events_open ON blocked_events(tool, kind) WHERE resolved_at IS NULL;
    CREATE TABLE blocked_successes (
        actor TEXT NOT NULL,
        tool TEXT NOT NULL,
        at INTEGER NOT NULL,
        record TEXT NOT NULL,
        PRIMARY KEY (actor, tool)
    );
    CREATE TABLE guard_log_lines (
        digest TEXT PRIMARY KEY,
        at INTEGER NOT NULL,
        seen INTEGER NOT NULL,
        matched INTEGER NOT NULL
    );
    "#,
    // v48: open pull requests without a card (src/unlisted.rs). Repository names are in lower case, as
    // in `prs`. An older backend never reads these.
    // `workspace_repos`: the repository on GitHub that a workspace's `origin` was when git last told.
    // `unlisted_repos`: `asked`, the name such a repository is asked for by, is `github` by now. If a
    // sweep didn't get to its end, the next one goes on after pull request `number` (`cursor` is
    // GitHub's name for that place).
    // `unlisted_open`: the pull requests that count, by what GitHub last said, with a card or not.
    // `spelled` is `repo` as GitHub writes it.
    // `unlisted_dismissals`: those the human put aside, each at one commit.
    r#"
    CREATE TABLE workspace_repos (
        workspace_id INTEGER PRIMARY KEY,
        repo TEXT NOT NULL
    );
    CREATE TABLE unlisted_repos (
        asked TEXT PRIMARY KEY,
        github TEXT NOT NULL,
        cursor TEXT,
        created_at INTEGER,
        number INTEGER
    );
    CREATE TABLE unlisted_open (
        repo TEXT NOT NULL,
        number INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        head_sha TEXT NOT NULL,
        spelled TEXT NOT NULL,
        title TEXT NOT NULL,
        branch TEXT NOT NULL,
        author TEXT NOT NULL,
        base TEXT NOT NULL,
        PRIMARY KEY (repo, number)
    );
    CREATE TABLE unlisted_dismissals (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        repo TEXT NOT NULL,
        number INTEGER NOT NULL,
        head_sha TEXT NOT NULL,
        dismissed_at INTEGER NOT NULL,
        UNIQUE (repo, number, head_sha)
    );
    "#,
    // v49: `terminal`: an end-of-chain note (`quiet::Carrier::terminal`), which starts no turn and takes
    // no reply. Until now that was worked out from the hop. The human's work goes 24 hops from here on,
    // so an old note at hop 9 would have become an ordinary message. Every backend before this one ended
    // each chain after hop 8 and kept nothing past it but such notes, so those are the ones marked: the
    // notes, and the answers that say (or will say, when they are sent) that they ended a chain.
    r#"
    ALTER TABLE agent_messages ADD COLUMN terminal INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE quiet_messages ADD COLUMN terminal INTEGER NOT NULL DEFAULT 0;
    UPDATE agent_messages SET terminal = 1 WHERE quiet = 1 AND hop > 8;
    UPDATE quiet_messages SET terminal = 1 WHERE hop > 8;
    UPDATE agent_messages SET answer = json_set(answer, '$.terminal', json('true'))
        WHERE CASE WHEN json_valid(answer) THEN json_extract(answer, '$.quiet') = 1 AND json_extract(answer, '$.hop') > 8 END;
    "#,
];

/// The first non-blank line of `head`, trimmed, at most 120 characters (a note's preview).
pub fn preview(head: &str) -> String {
    head.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").chars().take(120).collect()
}

/// Panel events moving with a prompt-queue change (`Store::save_prompt_queues`).
#[derive(Debug, Default)]
pub struct PanelEventMoves {
    pub claim: Vec<PanelEvent>,
    pub release: Vec<PanelEvent>,
    pub park: Vec<PanelEvent>,
}

fn history_point(r: &Row<'_>) -> rusqlite::Result<Point> {
    Ok(Point { at: r.get(0)?, used: r.get(1)?, resets_at: r.get(2)? })
}

fn latest_point(conn: &Connection, tool: &str, account: &str, minutes: i64, before: i64) -> rusqlite::Result<Option<Point>> {
    conn.prepare_cached("SELECT at, used, resets_at FROM usage_history
        WHERE tool=?1 AND account=?2 AND window_minutes=?3 AND at < ?4 ORDER BY at DESC LIMIT 1")?
        .query_row(params![tool, account, minutes, before], history_point).optional()
}

fn write_point(conn: &Connection, tool: &str, account: &str, minutes: i64, p: Point) -> rusqlite::Result<usize> {
    conn.prepare_cached("INSERT OR REPLACE INTO usage_history(tool, account, window_minutes, at, used, resets_at)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?
        .execute(params![tool, account, minutes, p.at, p.used, p.resets_at])
}

fn insert_history(conn: &Connection, s: &Sample) -> anyhow::Result<bool> {
    if s.tool == "claude" {
        return insert_confirmed_claude(conn, s);
    }
    let newest = latest_point(conn, s.tool, &s.account, s.window_minutes, i64::MAX)?;
    if !s.point().worth_storing(newest) {
        return Ok(false);
    }
    write_point(conn, s.tool, &s.account, s.window_minutes, s.point())?;
    Ok(true)
}

fn insert_confirmed_claude(conn: &Connection, s: &Sample) -> anyhow::Result<bool> {
    let p = s.point();
    let previous = conn.prepare_cached("SELECT at, used, resets_at FROM claude_confirmations
        WHERE account=?1 AND window_minutes=?2
        ORDER BY at DESC LIMIT 1")?
        .query_row(params![s.account, s.window_minutes], history_point).optional()?;
    // A confirmed repeat renews freshness and can change the reset time.
    // Retain both for cross-folder replay, even inside the chart heartbeat.
    if previous == Some(p) || p.confirmed_claude_change(previous) == Change::Stale {
        return Ok(false);
    }
    // A tap may already have recorded a higher figure or even arrived ahead
    // of the callback. Recheck the unconfirmed suffix against the new evidence.
    let mut st = conn.prepare_cached("SELECT at, used, resets_at FROM usage_history
        WHERE tool='claude' AND account=?1 AND window_minutes=?2 AND at>=?3")?;
    let from = previous.map_or(i64::MIN, |q| q.at);
    let taps = st.query_map(params![s.account, s.window_minutes, from], history_point)?
        .collect::<Result<Vec<_>, _>>()?;
    let bounds = [previous.unwrap_or(p), p];
    let bounds = if previous.is_some_and(|q| q.at < p.at) { &bounds[..] } else { &bounds[1..] };
    for tap in taps {
        if !crate::usage_history::claude_backfill(tap, bounds) {
            conn.prepare_cached("DELETE FROM usage_history WHERE tool='claude' AND account=?1 AND window_minutes=?2 AND at=?3")?
                .execute(params![s.account, s.window_minutes, tap.at])?;
        }
    }
    conn.prepare_cached("INSERT OR REPLACE INTO claude_confirmations(account, window_minutes, at, used, resets_at)
        VALUES (?1, ?2, ?3, ?4, ?5)")?
        .execute(params![s.account, s.window_minutes, p.at, p.used, p.resets_at])?;
    Ok(true)
}

fn seed_claude_history(conn: &Connection) -> anyhow::Result<()> {
    let mut st = conn.prepare("SELECT account, window, record FROM usage_observations")?;
    let mut rows = st.query([])?;
    while let Some(row) = rows.next()? {
        let account: String = row.get(0)?;
        if let Some(w) = crate::usage::Window::from_key(&row.get::<_, String>(1)?)
            && let Ok(o) = serde_json::from_str(&row.get::<_, String>(2)?)
            && let Some(s) = crate::usage_history::claude_sample(&account, w, &o)
        {
            insert_confirmed_claude(conn, &s)?;
        }
    }
    Ok(())
}

/// Replay the affected suffix in time order. A backfill can itself lag a live reading
/// or reveal that later rows were stale. Only write the differences, so chart entry
/// points and the next live insert both use the repaired sequence.
fn reconcile_history(conn: &Connection, tool: &str, account: &str, minutes: i64,
    incoming: Vec<Point>) -> anyhow::Result<usize> {
    // Existing readings take precedence over imports at the same millisecond.
    let mut points: BTreeMap<_, _> = incoming.into_iter().map(|p| (p.at, (p, true))).collect();
    let from = points.keys().next().copied().unwrap_or(i64::MIN);
    let mut last = latest_point(conn, tool, account, minutes, from)?;
    {
        let mut st = conn.prepare("SELECT at, used, resets_at FROM usage_history
            WHERE tool=?1 AND account=?2 AND window_minutes=?3 AND at >= ?4")?;
        for row in st.query_map(params![tool, account, minutes, from], history_point)? {
            let p = row?;
            points.insert(p.at, (p, false));
        }
    }
    let mut stored = 0;
    for (at, (p, new)) in points {
        let keep = if tool == "antigravity" { p.change(last) == Change::Advance } else { p.worth_storing(last) };
        if keep {
            last = Some(p);
            if new {
                stored += write_point(conn, tool, account, minutes, p)?;
            }
        } else if !new {
            conn.prepare_cached("DELETE FROM usage_history WHERE tool=?1 AND account=?2 AND window_minutes=?3 AND at=?4")?
                .execute(params![tool, account, minutes, at])?;
        }
    }
    Ok(stored)
}

fn repair_usage(conn: &Connection) -> anyhow::Result<()> {
    use crate::antigravity_usage::{BUCKETS, Bucket, STATE_KEY, Stored};
    let mut st = conn.prepare("SELECT DISTINCT tool, account, window_minutes FROM usage_history")?;
    let series = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    for (tool, account, minutes) in series {
        reconcile_history(conn, &tool, &account, minutes, Vec::new())?;
    }

    // The old snapshot and history were separate writes. Preserve a valid advance
    // missing from history, but never give a repaired peak a stale callback's date.
    let record: Option<String> = conn.query_row("SELECT record FROM runtime_state WHERE key=?1", [STATE_KEY], |r| r.get(0)).optional()?;
    let mut stored: Stored = record.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
    for &(id, pool, minutes) in BUCKETS {
        let last = latest_point(conn, "antigravity", pool, minutes, i64::MAX)?;
        if stored.buckets.get(id).is_some_and(|b| b.point().change(last) == Change::Advance) {
            continue;
        }
        if let Some(p) = last {
            stored.buckets.insert(id.into(), Bucket { observed_at: p.at, used_percentage: p.used, resets_at: p.resets_at, tab: None });
        } else {
            stored.buckets.remove(id);
        }
    }
    if record.is_some() || !stored.buckets.is_empty() {
        conn.execute("INSERT OR REPLACE INTO runtime_state(key, record) VALUES (?1, ?2)", params![STATE_KEY, serde_json::to_string(&stored)?])?;
    }
    Ok(())
}

/// Remove exactly these queued events; each must still be there, so two consumers can never
/// both take one. The overflow notice (id 0) resets its panel's dropped count.
fn apply_panel_claims(tx: &rusqlite::Transaction, events: &[PanelEvent]) -> anyhow::Result<()> {
    for event in events {
        if event.id == 0 {
            tx.execute("UPDATE panels SET record=json_set(record,'$.dropped_events',0) WHERE id=?1", [event.panel_id])?;
            continue;
        }
        let n = tx.execute("DELETE FROM panel_events WHERE id=?1 AND panel_id=?2", params![event.id, event.panel_id])?;
        anyhow::ensure!(n == 1, "panel event {} is no longer queued", event.id);
    }
    Ok(())
}

/// Event kinds retention may delete: high-volume machine noise. Notes, prompts, agent posts,
/// approvals, session start/exit and system notices are the channel's history and are kept.
pub const NOISE_EVENT_KINDS: &[EventKind] = &[EventKind::Hook, EventKind::StateChange, EventKind::McpCall];

fn noise_kinds_sql() -> String {
    NOISE_EVENT_KINDS
        .iter()
        .map(|k| format!("'{}'", enum_to_str(k)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn enum_to_str<T: serde::Serialize>(v: &T) -> String {
    match serde_json::to_value(v) {
        Ok(serde_json::Value::String(s)) => s,
        _ => String::new(),
    }
}

/// `row_agent_message`'s columns (the recipient's name, while the agent exists).
const AGENT_MESSAGE_SELECT: &str = "SELECT m.id, m.from_label, m.from_session, m.to_agent, m.to_session, m.origin,
    m.hop, m.reply_to, m.created_at, m.reply, m.replied_at, m.text, m.refused, a.name, m.cold_idle_ms,
    m.answer, m.quiet, m.shown_at, m.expired_at, m.final_delivery, m.terminal
    FROM agent_messages m LEFT JOIN agents a ON a.id = m.to_agent";

/// `row_session_quiet`'s columns.
const SESSION_QUIET_SELECT: &str = "SELECT id, to_session, from_label, from_session, origin, hop, text, created_at,
    shown_at, dropped, reply_to, to_run, width, late_reply_to, terminal FROM quiet_messages";

/// A quiet message's stored origin and hop as its route (an unreadable origin as the strictest).
/// The route an offered quiet message carries into a turn (columns `origin, hop, terminal` from
/// column `at`). None: an end-of-chain note, which carries none.
fn quiet_route(r: &Row, at: usize) -> rusqlite::Result<Option<(crate::agents::Origin, u32)>> {
    let origin = crate::agents::Origin::parse(&r.get::<_, String>(at)?).unwrap_or(crate::agents::Origin::Webhook);
    let hop = r.get::<_, i64>(at + 1)?.clamp(0, u32::MAX as i64) as u32;
    Ok((!r.get::<_, bool>(at + 2)?).then_some((origin, hop)))
}

fn perms_json(p: &Permissions) -> String {
    serde_json::to_string(p).unwrap_or_else(|_| "{}".into())
}

fn enum_from_str<T: serde::de::DeserializeOwned>(s: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(s.to_string())).ok()
}

impl Store {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(dir) = path.parent() {
            crate::paths::ensure_private_dir(dir)?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "OFF")?;
        for suffix in ["", "-wal", "-shm"] {
            crate::paths::make_private_file(std::path::Path::new(&format!("{}{suffix}", path.display())));
        }
        let store = Store { conn: std::sync::Arc::new(Mutex::new(conn)), directory: path.parent().unwrap_or(Path::new(".")).to_path_buf() };
        store.migrate()?;
        Ok(store)
    }

    #[cfg(test)]
    pub fn open_memory() -> anyhow::Result<Self> {
        let store = Store {
            conn: std::sync::Arc::new(Mutex::new(Connection::open_in_memory()?)),
            directory: std::env::temp_dir().join(format!("muster-panel-unit-{}-{:x}", std::process::id(), rand::random::<u64>())),
        };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&self) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        for (i, sql) in MIGRATIONS.iter().enumerate() {
            let v = i as i64 + 1;
            if v <= version {
                continue;
            }
            let tx = conn.transaction()?;
            tx.execute_batch(sql).with_context(|| format!("migration v{v}"))?;
            if v == 40 {
                repair_usage(&tx).context("migration v40")?;
            }
            if v == 45 {
                seed_claude_history(&tx).context("migration v45")?;
            }
            tx.pragma_update(None, "user_version", v)?;
            tx.commit()?;
        }
        Ok(())
    }

    // ----- devices -----

    pub fn panel_dir(&self, id: PanelId) -> std::path::PathBuf { self.directory.join("panels").join(id.to_string()) }

    pub fn create_panel(&self, panel: &mut Panel, write_files: impl FnOnce(&Panel) -> anyhow::Result<()>) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("INSERT INTO panels(channel_id,session_id,title,app,csp,revision,created_at,updated_at,closed,record)
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8,0,'{}')",
            params![panel.channel_id, panel.session_id, panel.title, panel.app, serde_json::to_string(&panel.csp)?, panel.revision, panel.created_at, panel.updated_at])?;
        panel.id = tx.last_insert_rowid();
        write_files(panel)?;
        tx.execute("UPDATE panels SET record=?2 WHERE id=?1", params![panel.id, serde_json::to_string(panel)?])?;
        tx.commit()?;
        Ok(())
    }

    pub fn save_panel(&self, panel: &Panel) -> anyhow::Result<()> {
        self.conn.lock().execute("UPDATE panels SET title=?2,csp=?3,revision=?4,updated_at=?5,closed=?6,record=?7 WHERE id=?1",
            params![panel.id, panel.title, serde_json::to_string(&panel.csp)?, panel.revision, panel.updated_at, panel.closed, serde_json::to_string(panel)?])?;
        Ok(())
    }

    pub fn load_panels(&self) -> anyhow::Result<Vec<Panel>> {
        let conn = self.conn.lock();
        let mut q = conn.prepare("SELECT record FROM panels ORDER BY id")?;
        let rows = q.query_map([], |r| r.get::<_, String>(0))?;
        rows.map(|r| Ok(serde_json::from_str(&r?)?)).collect()
    }

    /// Keep at most 200 events. The overflow count is delivered with the next batch.
    /// [`Self::save_panel`] and [`Self::push_panel_event`] in one transaction: a web preview's
    /// new address and the `navigated` event telling its agent commit together or not at all.
    pub fn save_panel_with_event(&self, panel: &mut Panel, event: &PanelEvent) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("INSERT INTO panel_events(panel_id,record) VALUES (?1,?2)", params![panel.id, serde_json::to_string(event)?])?;
        let dropped = tx.execute("DELETE FROM panel_events WHERE panel_id=?1 AND id NOT IN
            (SELECT id FROM panel_events WHERE panel_id=?1 ORDER BY id DESC LIMIT 200)", [panel.id])?;
        panel.dropped_events += dropped as u64;
        tx.execute("UPDATE panels SET title=?2,csp=?3,revision=?4,updated_at=?5,closed=?6,record=?7 WHERE id=?1",
            params![panel.id, panel.title, serde_json::to_string(&panel.csp)?, panel.revision, panel.updated_at, panel.closed, serde_json::to_string(panel)?])?;
        tx.commit()?;
        Ok(())
    }

    pub fn push_panel_event(&self, panel: &mut Panel, event: &PanelEvent) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("INSERT INTO panel_events(panel_id,record) VALUES (?1,?2)", params![panel.id, serde_json::to_string(event)?])?;
        let dropped = tx.execute("DELETE FROM panel_events WHERE panel_id=?1 AND id NOT IN
            (SELECT id FROM panel_events WHERE panel_id=?1 ORDER BY id DESC LIMIT 200)", [panel.id])?;
        panel.dropped_events += dropped as u64;
        tx.execute("UPDATE panels SET closed=?2,updated_at=?3,record=?4 WHERE id=?1",
            params![panel.id, panel.closed, panel.updated_at, serde_json::to_string(panel)?])?;
        tx.commit()?;
        Ok(())
    }

    /// The panel's queued events in order, each with its stored id (parked events, already
    /// announced by a placeholder, are left out). An `overflow` notice (id 0) leads when events
    /// were dropped; the latest app context rides on the last event.
    pub fn panel_events(&self, panel: &Panel) -> anyhow::Result<Vec<PanelEvent>> {
        let conn = self.conn.lock();
        let mut q = conn.prepare("SELECT id, record FROM panel_events WHERE panel_id=?1 AND parked=0 ORDER BY id")?;
        let rows = q.query_map([panel.id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let mut events: Vec<PanelEvent> = rows.map(|r| {
            let (id, record) = r?;
            let mut event: PanelEvent = serde_json::from_str(&record)?;
            event.id = id;
            Ok(event)
        }).collect::<anyhow::Result<_>>()?;
        if panel.dropped_events > 0 {
            events.insert(0, PanelEvent { id: 0, panel_id: panel.id, kind: "overflow".into(), payload: serde_json::json!({"dropped": panel.dropped_events}), at: now_ms(), context: None });
        }
        if let Some(last) = events.last_mut() { last.context = panel.context.clone(); }
        Ok(events)
    }

    /// One stored event of `panel` by id, queued or parked: `(event, parked)`.
    pub fn panel_event(&self, panel: PanelId, id: i64) -> anyhow::Result<Option<(PanelEvent, bool)>> {
        let row: Option<(String, bool)> = self.conn.lock().query_row(
            "SELECT record, parked FROM panel_events WHERE panel_id=?1 AND id=?2", params![panel, id],
            |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        row.map(|(record, parked)| {
            let mut event: PanelEvent = serde_json::from_str(&record)?;
            event.id = id;
            Ok((event, parked))
        }).transpose()
    }

    /// Acknowledge exactly these events (a wait returned them, or `panel_event` fetched a
    /// parked one). By id, so events that arrived or returned meanwhile stay queued.
    pub fn ack_panel_events(&self, events: &[PanelEvent]) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        apply_panel_claims(&tx, events)?;
        tx.commit()?;
        Ok(())
    }

    /// Reattach queued prompts (including queues written by an older backend) to their
    /// stored owner. Called once at startup for each nonempty session queue.
    pub fn queued_receipts(&self, session: SessionId) -> anyhow::Result<Vec<(crate::relay::LetterId, Option<i64>)>> {
        use crate::relay::LetterId;
        let conn = self.conn.lock();
        let mut query = conn.prepare("SELECT 0, id, json_extract(record,'$.answer.at'), json_extract(record,'$.answer.delivery.msg_id')
            FROM questions WHERE json_extract(record,'$.answer.delivery.session_id')=?1
            AND json_extract(record,'$.answer.delivery.status') IN ('delivering','delivered')
            UNION ALL SELECT 1, prs.id, n.key, json_extract(n.value,'$.delivery.msg_id')
            FROM prs, json_each(prs.record,'$.outbox') n WHERE json_extract(n.value,'$.delivery.session_id')=?1
            AND json_extract(n.value,'$.delivery.status') IN ('delivering','delivered')")?;
        Ok(query.query_map([session], |r| {
            let id = r.get(1)?;
            let letter = if r.get::<_, i64>(0)? == 0 { LetterId::Answer(id, r.get(2)?) } else { LetterId::Pr(id, r.get(2)?) };
            Ok((letter, r.get(3)?))
        })?.collect::<Result<_, _>>()?)
    }

    /// Save the prompt queues together with the panel event moves their change implies, in one
    /// transaction: a batch admitted to a queue leaves its panels' queues (`claim`), one dropped
    /// before typing returns to them (`release`), and placeholder events of a typed batch stay
    /// fetchable (`park`).
    #[cfg(test)]
    pub fn save_prompt_queues(&self, queues: &impl serde::Serialize, moves: &PanelEventMoves, receipt: Option<&crate::relay::Admission>) -> anyhow::Result<()> {
        self.settle_prompt_queues(queues, moves, receipt, &[])
    }

    /// Save the queues, panel moves, admission receipt and outcomes of removed letters atomically.
    pub fn settle_prompt_queues(&self, queues: &impl serde::Serialize, moves: &PanelEventMoves, receipt: Option<&crate::relay::Admission>,
        outcomes: &[(crate::relay::LetterId, Option<&str>)]) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("INSERT INTO runtime_state(key,record) VALUES ('prompt-queues',?1)
            ON CONFLICT(key) DO UPDATE SET record=excluded.record", [serde_json::to_string(queues)?])?;
        if let Some(r) = receipt {
            use crate::relay::LetterId;
            let (table, id, path, answer_at) = match r.letter {
                LetterId::Answer(id, at) => ("questions", id, "$.answer.delivery".to_string(), Some(at)),
                LetterId::Pr(id, index) => ("prs", id, format!("$.outbox[{index}].delivery"), None),
            };
            let changed = tx.execute(&format!("UPDATE {table} SET record=json_set(record,
                '{path}.session_id', ?2, '{path}.msg_id', ?3, '{path}.to', ?4)
                WHERE id=?1 AND json_extract(record,'{path}.status')='delivering'
                AND json_extract(record,'{path}.session_id') IS NULL
                AND (?5 IS NULL OR json_extract(record,'$.answer.at')=?5)"),
                params![id, r.session, r.message, r.to, answer_at])?;
            anyhow::ensure!(changed == 1, "the delivery was already accepted or its claim has changed");
        }
        for &(letter, reason) in outcomes {
            use crate::relay::LetterId;
            match letter {
                LetterId::Answer(id, at) => {
                    let (.., rearmed) = Self::edit_question(&tx, id, |q| {
                        if let Some(a) = q.answer.as_mut().filter(|a| a.at == at) { a.delivery.left_queue(reason, at, true); }
                        Ok(())
                    })?;
                    debug_assert!(rearmed.is_empty(), "a delivery never closes a question");
                }
                LetterId::Pr(id, index) => Self::edit_pr(&tx, id, |p| {
                    if let Some(n) = p.outbox.get_mut(index) {
                        n.delivery.left_queue(reason, n.at, n.kind != crate::prs::NoteKind::Stale);
                        crate::prs::retire_old_results(p);
                    }
                    Ok(())
                }).map(|_| ())?,
            }
        }
        apply_panel_claims(&tx, &moves.claim)?;
        for (events, parked) in [(&moves.release, false), (&moves.park, true)] {
            for event in events.iter() {
                if event.id == 0 {
                    if !parked {
                        // The overflow count goes back on the panel. A concurrent save of an older
                        // copy of the record can lose this count (a notice only, never an event).
                        tx.execute("UPDATE panels SET record=json_set(record,'$.dropped_events',
                            json_extract(record,'$.dropped_events') + ?2) WHERE id=?1",
                            params![event.panel_id, event.payload["dropped"].as_u64().unwrap_or(0) as i64])?;
                    }
                    continue;
                }
                let mut stored = event.clone();
                stored.context = None;
                // A panel archived meanwhile takes its events with it.
                tx.execute("INSERT OR IGNORE INTO panel_events(id,panel_id,record,parked)
                    SELECT ?1,?2,?3,?4 WHERE EXISTS (SELECT 1 FROM panels WHERE id=?2)",
                    params![event.id, event.panel_id, serde_json::to_string(&stored)?, parked])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    // ----- notes -----

    fn note_row(r: &Row) -> rusqlite::Result<Note> {
        let by: String = r.get(6)?;
        Ok(Note { id: r.get(0)?, title: r.get(1)?, body: r.get(2)?, rev: r.get(3)?, created_at: r.get(4)?,
            updated_at: r.get(5)?, updated_by: serde_json::from_str(&by).unwrap_or_else(|_| NoteAuthor::human()),
            window_id: r.get(7)?, beside: r.get(8)?, version: r.get(9)?, triggers: r.get::<_, i64>(10)? != 0,
            channel_id: r.get(11)? })
    }

    /// Every note without its text: sizes and a preview are worked out by SQLite, so only the
    /// first 240 characters of each text leave the database.
    pub fn load_note_summaries(&self) -> anyhow::Result<Vec<NoteSummary>> {
        let conn = self.conn.lock();
        let mut q = conn.prepare("SELECT id,title,rev,version,created_at,updated_at,updated_by,window_id,beside,
            length(CAST(body AS BLOB)),
            CASE WHEN body = '' THEN 0 ELSE length(body) - length(replace(body, char(10), '')) + (substr(body, -1) != char(10)) END,
            substr(body, 1, 240), triggers, channel_id
            FROM notes ORDER BY id")?;
        let rows = q.query_map([], |r| {
            let by: String = r.get(6)?;
            let head: String = r.get(11)?;
            let window_id: Option<WindowId> = r.get(7)?;
            Ok(NoteSummary { id: r.get(0)?, title: r.get(1)?, rev: r.get(2)?, version: r.get(3)?, created_at: r.get(4)?,
                updated_at: r.get(5)?, updated_by: serde_json::from_str(&by).unwrap_or_else(|_| NoteAuthor::human()),
                window_id, beside: r.get(8)?, open: window_id.is_some(), bytes: r.get(9)?, lines: r.get(10)?,
                preview: preview(&head), triggers: r.get::<_, i64>(12)? != 0, channel_id: r.get(13)? })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Notes whose text holds `query` (ASCII case-insensitive), at most `limit`, each with up to
    /// 400 characters of text around the first match (never a whole text).
    pub fn search_notes(&self, query: &str, limit: usize) -> anyhow::Result<Vec<(NoteId, String)>> {
        let conn = self.conn.lock();
        let mut q = conn.prepare("SELECT id, substr(body, max(1, instr(lower(body), lower(?1)) - 200), 400 + length(?1))
            FROM notes WHERE instr(lower(body), lower(?1)) > 0 ORDER BY updated_at DESC LIMIT ?2")?;
        let rows = q.query_map(params![query, limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn load_note(&self, id: NoteId) -> anyhow::Result<Option<Note>> {
        Ok(self.conn.lock().query_row(
            "SELECT id,title,body,rev,created_at,updated_at,updated_by,window_id,beside,version,triggers,channel_id FROM notes WHERE id=?1",
            [id], Self::note_row).optional()?)
    }

    pub fn count_notes(&self) -> anyhow::Result<usize> {
        Ok(self.conn.lock().query_row("SELECT COUNT(*) FROM notes", [], |r| r.get::<_, i64>(0))? as usize)
    }

    /// Insert `note`; its id is assigned here.
    pub fn create_note(&self, note: &mut Note) -> anyhow::Result<()> {
        let conn = self.conn.lock();
        conn.execute("INSERT INTO notes(title,body,rev,created_at,updated_at,updated_by,window_id,beside,version,channel_id) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![note.title, note.body, note.rev, note.created_at, note.updated_at,
                serde_json::to_string(&note.updated_by)?, note.window_id, note.beside, note.version, note.channel_id])?;
        note.id = conn.last_insert_rowid();
        Ok(())
    }

    pub fn save_note(&self, note: &Note) -> anyhow::Result<()> {
        let n = self.conn.lock().execute(
            "UPDATE notes SET title=?2,body=?3,rev=?4,updated_at=?5,updated_by=?6,window_id=?7,beside=?8,version=?9,channel_id=?10 WHERE id=?1",
            params![note.id, note.title, note.body, note.rev, note.updated_at,
                serde_json::to_string(&note.updated_by)?, note.window_id, note.beside, note.version, note.channel_id])?;
        anyhow::ensure!(n == 1, "note {} not found", note.id);
        Ok(())
    }

    /// "Allow triggers" on a note: the only write of that column (`save_note` never touches it,
    /// so no other change, an agent's included, can switch it).
    pub fn set_note_triggers(&self, id: NoteId, on: bool) -> anyhow::Result<()> {
        let n = self.conn.lock().execute("UPDATE notes SET triggers=?2, version=version+1 WHERE id=?1", params![id, on as i64])?;
        anyhow::ensure!(n == 1, "note {id} not found");
        Ok(())
    }

    pub fn delete_note(&self, id: NoteId) -> anyhow::Result<bool> {
        Ok(self.conn.lock().execute("DELETE FROM notes WHERE id=?1", [id])? == 1)
    }

    pub fn delete_panel(&self, id: PanelId) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM panel_events WHERE panel_id=?1", [id])?;
        tx.execute("DELETE FROM panels WHERE id=?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    /// Does the panel keep events a placeholder announced, for `panel_event`?
    pub fn panel_has_parked_events(&self, panel: PanelId) -> anyhow::Result<bool> {
        Ok(self.conn.lock().query_row("SELECT EXISTS (SELECT 1 FROM panel_events WHERE panel_id=?1 AND parked=1)",
            [panel], |r| r.get(0))?)
    }

    /// Closed panels with nothing left to deliver or fetch.
    pub fn idle_closed_panels(&self) -> anyhow::Result<Vec<PanelId>> {
        let conn = self.conn.lock();
        let mut q = conn.prepare("SELECT id FROM panels WHERE closed=1
            AND NOT EXISTS (SELECT 1 FROM panel_events e WHERE e.panel_id=panels.id)
            AND COALESCE(json_extract(record,'$.dropped_events'),0)=0")?;
        q.query_map([], |r| r.get(0))?.map(|r| Ok(r?)).collect()
    }

    pub fn panels_root(&self) -> std::path::PathBuf { self.directory.join("panels") }

    pub fn delete_channel_panels(&self, channel: ChannelId) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM panel_events WHERE panel_id IN (SELECT id FROM panels WHERE channel_id=?1)", [channel])?;
        tx.execute("DELETE FROM panels WHERE channel_id=?1", [channel])?;
        tx.commit()?;
        Ok(())
    }

    pub fn load_devices(&self) -> anyhow::Result<Vec<crate::devices::Device>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare(
            "SELECT id, name, token_hash, scopes, ts_login, created_at, last_seen_at, last_source, expires_at,
                    revoked_at FROM devices ORDER BY id",
        )?;
        let rows = st.query_map([], |r| {
            let scopes: String = r.get(3)?;
            Ok(crate::devices::Device {
                id: r.get(0)?,
                name: r.get(1)?,
                token_hash: r.get(2)?,
                scopes: serde_json::from_str(&scopes).unwrap_or_default(),
                ts_login: r.get(4)?,
                created_at: r.get(5)?,
                last_seen_at: r.get(6)?,
                last_source: r.get(7)?,
                expires_at: r.get(8)?,
                revoked_at: r.get(9)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn insert_device(&self, d: &crate::devices::Device) -> anyhow::Result<i64> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO devices (name, token_hash, scopes, ts_login, created_at, last_seen_at, last_source,
                                  expires_at, revoked_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                d.name,
                d.token_hash,
                serde_json::to_string(&d.scopes)?,
                d.ts_login,
                d.created_at,
                d.last_seen_at,
                d.last_source,
                d.expires_at,
                d.revoked_at
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Persist the mutable fields (last seen, expiry, revocation).
    pub fn update_device(&self, d: &crate::devices::Device) -> anyhow::Result<()> {
        self.conn.lock().execute(
            "UPDATE devices SET last_seen_at = ?2, last_source = ?3, expires_at = ?4, revoked_at = ?5 WHERE id = ?1",
            params![d.id, d.last_seen_at, d.last_source, d.expires_at, d.revoked_at],
        )?;
        Ok(())
    }

    pub fn load_remote_origins(&self) -> anyhow::Result<Vec<String>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare("SELECT origin FROM remote_origins")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn insert_remote_origin(&self, origin: &str, now: i64) -> anyhow::Result<()> {
        self.conn.lock().execute(
            "INSERT OR IGNORE INTO remote_origins (origin, added_at) VALUES (?1, ?2)",
            params![origin, now],
        )?;
        Ok(())
    }

    pub fn load_push_subscriptions(&self) -> anyhow::Result<Vec<(i64, crate::push::Subscription)>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare(
            "SELECT device_id, endpoint, p256dh, auth, created_at, last_ok_at, last_error, last_error_at
             FROM push_subscriptions",
        )?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get(0)?,
                crate::push::Subscription {
                    endpoint: r.get(1)?,
                    p256dh: r.get(2)?,
                    auth: r.get(3)?,
                    created_at: r.get(4)?,
                    last_ok_at: r.get(5)?,
                    last_error: r.get(6)?,
                    last_error_at: r.get(7)?,
                },
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Insert or replace a device's subscription (with its delivery status).
    pub fn put_push_subscription(&self, device_id: i64, s: &crate::push::Subscription) -> anyhow::Result<()> {
        self.conn.lock().execute(
            "INSERT OR REPLACE INTO push_subscriptions
                 (device_id, endpoint, p256dh, auth, created_at, last_ok_at, last_error, last_error_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![device_id, s.endpoint, s.p256dh, s.auth, s.created_at, s.last_ok_at, s.last_error, s.last_error_at],
        )?;
        Ok(())
    }

    pub fn delete_push_subscription(&self, device_id: i64) -> anyhow::Result<()> {
        self.conn.lock().execute("DELETE FROM push_subscriptions WHERE device_id = ?1", [device_id])?;
        Ok(())
    }

    // ----- questions (src/questions.rs) -----

    pub fn question_dir(&self, id: i64) -> std::path::PathBuf { self.directory.join("questions").join(id.to_string()) }

    fn copy_question_media(&self, id: i64, q: &crate::questions::Question) -> anyhow::Result<()> {
        anyhow::ensure!(q.all_videos().count() <= 8, "at most 8 videos across the question and options");
        if q.all_pictures().next().is_none() && q.all_videos().next().is_none() { return Ok(()) }
        let dir = self.question_dir(id);
        std::fs::create_dir_all(dir.parent().unwrap())?;
        let staging = tempfile::tempdir_in(dir.parent().unwrap())?;
        let mut total = 0;
        for (i, pic) in q.all_pictures().enumerate() {
            anyhow::ensure!(!std::fs::symlink_metadata(&pic.path)?.is_symlink(), "use a regular picture file");
            let (mime, bytes) = crate::panel_apps::read_image(std::path::Path::new("/"), pic.path.trim_start_matches('/'))?;
            total += bytes.len();
            anyhow::ensure!(total <= 48 << 20, "use up to 48 MiB of pictures per question");
            anyhow::ensure!(crate::prs::too_tall(mime, &bytes).is_none(), "picture {} is more than three times as tall as wide", i + 1);
            std::fs::write(staging.path().join(crate::questions::picture_file(i,pic)), bytes)?;
        }
        crate::cards::copy_question_videos(staging.path(), q)?;
        // The transaction owns this newly allocated ID. Only an interrupted, uncommitted
        // insertion can have left files in its directory.
        if dir.exists() { std::fs::remove_dir_all(&dir)?; }
        std::fs::rename(staging.path(), dir)?;
        Ok(())
    }

    fn row_question(id: i64, record: &str) -> anyhow::Result<crate::questions::Question> {
        let mut q: crate::questions::Question = serde_json::from_str(record).with_context(|| format!("question {id}"))?;
        q.id = id;
        Ok(q)
    }

    /// Store a new question and return its number, unless the asker has the same question open
    /// already or too many open ones, or too many are open in all (checked in the same
    /// transaction as the insert).
    pub fn insert_question(&self, q: &crate::questions::Question, per_asker: usize, all: usize)
        -> anyhow::Result<Result<i64, crate::questions::InsertRefusal>> {
        use crate::questions::InsertRefusal;
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        // The same asker: the same named agent, else the same session.
        let mine = "status IN ('open','writing') AND ((?1 IS NOT NULL AND asker_agent = ?1) OR (?1 IS NULL AND asker_agent IS NULL AND asker_session = ?2))";
        let dup: Option<i64> = tx.query_row(
            &format!("SELECT id FROM questions WHERE {mine} AND CASE WHEN json_valid(record) THEN COALESCE(json_extract(record, '$.asked_as.question'), json_extract(record, '$.question')) END = ?3 ORDER BY id LIMIT 1"),
            params![q.asker.agent_id, q.asker.session_id, q.question], |r| r.get(0)).optional()?;
        if let Some(n) = dup {
            return Ok(Err(InsertRefusal::Duplicate(n)));
        }
        let n: i64 = tx.query_row(&format!("SELECT COUNT(*) FROM questions WHERE {mine}"),
            params![q.asker.agent_id, q.asker.session_id], |r| r.get(0))?;
        if n as usize >= per_asker {
            return Ok(Err(InsertRefusal::AskerFull(n as usize)));
        }
        let n: i64 = tx.query_row("SELECT COUNT(*) FROM questions WHERE status IN ('open','writing')", [], |r| r.get(0))?;
        if n as usize >= all {
            return Ok(Err(InsertRefusal::Full(n as usize)));
        }
        tx.execute("INSERT INTO questions(status, asker_agent, asker_session, created_at, updated_at, record)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![q.status.as_str(), q.asker.agent_id, q.asker.session_id, q.created_at, q.updated_at, serde_json::to_string(q)?])?;
        let id = tx.last_insert_rowid();
        self.copy_question_media(id, q)?;
        tx.commit()?;
        Ok(Ok(id))
    }

    pub fn question(&self, id: i64) -> anyhow::Result<Option<crate::questions::Question>> {
        let raw: Option<String> = self.conn.lock()
            .query_row("SELECT record FROM questions WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        raw.map(|r| Self::row_question(id, &r)).transpose()
    }

    /// The newest `limit` questions with `status` (None: all), asked by `asker` (its named agent
    /// id, else its session) when given, oldest first; and how many match in all.
    pub fn questions(&self, status: Option<crate::questions::Status>, asker: Option<(Option<i64>, SessionId)>, limit: usize)
        -> anyhow::Result<(Vec<crate::questions::Question>, usize)> {
        let conn = self.conn.lock();
        let filter = "(?1 IS NULL OR status = ?1 OR (?2 = 1 AND ?1 = 'open' AND status = 'writing'))
            AND (?2 = 1 OR (status != 'writing' AND CASE WHEN json_valid(record) THEN json_extract(record,'$.writing') IS NULL ELSE 0 END)) AND (?2 = 0 OR (?3 IS NOT NULL AND asker_agent = ?3)
            OR (?3 IS NULL AND asker_agent IS NULL AND asker_session = ?4))";
        let (on, agent, session) = match asker { Some((a, s)) => (1, a, s), None => (0, None, 0) };
        let status = status.map(|s| s.as_str());
        let total: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM questions WHERE {filter}"),
            params![status, on, agent, session], |r| r.get(0))?;
        let mut st = conn.prepare(&format!("SELECT id, record FROM questions WHERE {filter} ORDER BY id DESC LIMIT ?5"))?;
        let rows = st.query_map(params![status, on, agent, session, limit as i64],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (id, record) = row?;
            match Self::row_question(id, &record) {
                Ok(q) => out.push(q),
                Err(e) => tracing::warn!("skipping a question that doesn't read: {e:#}"),
            }
        }
        out.reverse();
        Ok((out, total.max(0) as usize))
    }

    /// The answered questions answered last (the Questions tab's history), oldest answer first,
    /// with how many are answered in all.
    pub fn recently_answered(&self, limit: usize) -> anyhow::Result<(Vec<crate::questions::Question>, usize)> {
        let conn = self.conn.lock();
        let total: i64 = conn.query_row("SELECT COUNT(*) FROM questions WHERE status = 'answered'", [], |r| r.get(0))?;
        let mut st = conn.prepare("SELECT id, record FROM questions WHERE status = 'answered'
            AND (id IN (SELECT id FROM questions WHERE status = 'answered'
                ORDER BY json_extract(record, '$.answer.at') DESC, id DESC LIMIT ?1)
                OR (json_extract(record, '$.answer.delivery.status') IN ('refused', 'undelivered')
                    AND json_extract(record, '$.answer.delivery.dismissed_at') IS NULL))
            ORDER BY json_extract(record, '$.answer.at') DESC, id DESC")?;
        let rows = st.query_map([limit as i64], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (id, record) = row?;
            match Self::row_question(id, &record) {
                Ok(q) => out.push(q),
                Err(e) => tracing::warn!("skipping a question that doesn't read: {e:#}"),
            }
        }
        out.reverse();
        Ok((out, total.max(0) as usize))
    }

    /// Change question `id` with `edit`, read and written in one transaction (so two callers
    /// can't both answer it). An error from `edit` changes nothing. Returns the question after.
    /// An edit that can close the question goes through `close_question`.
    pub fn update_question<T>(&self, id: i64, edit: impl FnOnce(&mut crate::questions::Question) -> anyhow::Result<T>)
        -> anyhow::Result<(crate::questions::Question, T)> {
        let (q, out, rearmed) = self.close_question(id, edit)?;
        debug_assert!(rearmed.is_empty(), "Q{id} closed: use close_question and publish the questions it unblocked");
        Ok((q, out))
    }

    /// `update_question`, for an edit that can close it. Returns the questions that waited for it
    /// as well, changed in the same transaction (`rearm`).
    pub fn close_question<T>(&self, id: i64, edit: impl FnOnce(&mut crate::questions::Question) -> anyhow::Result<T>)
        -> anyhow::Result<(crate::questions::Question, T, crate::questions::Rearmed)> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let out = Self::edit_question(&tx, id, edit)?;
        tx.commit()?;
        Ok(out)
    }

    /// `close_question`, for the human's answer: `edit` stores it. When they picked options with
    /// `action_steps`, their action card opens and the question waits for it, all in the same
    /// transaction. `edit` returns false when the answer isn't new (its delivery is tried again):
    /// that opens nothing. Returns the card as well.
    pub fn answer_question(&self, id: i64, edit: impl FnOnce(&mut crate::questions::Question) -> anyhow::Result<bool>)
        -> anyhow::Result<(crate::questions::Question, Option<crate::cards::Card>, crate::questions::Rearmed)> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let out = Self::edit_question(&tx, id, |q| if edit(q)? { Self::open_answer_card(&tx, q) } else { Ok(None) })?;
        tx.commit()?;
        Ok(out)
    }

    /// Every answer opens a card of its own. Nothing here reads or changes an earlier one: not one
    /// the human closed, whose outcome can still be on its way to the asker, nor one an agent posted
    /// under such a key before Muster kept them for itself.
    fn open_answer_card(tx: &rusqlite::Transaction, q: &mut crate::questions::Question) -> anyhow::Result<Option<crate::cards::Card>> {
        let Some(at) = q.answer.as_ref().map(|a| a.at).filter(|_| !q.picked_actions().is_empty()) else { return Ok(None) };
        let mut taken = tx.prepare("SELECT 1 FROM cards WHERE source=?1 AND external_id=?2")?;
        let mut key = at;
        while taken.exists(params![crate::cards::source_of(&q.asker), crate::cards::answer_key(q.id, key)])? { key += 1; }
        let mut card = match crate::cards::answer_card(q, crate::cards::answer_key(q.id, key), now_ms()) {
            Ok(Some(card)) => card,
            Ok(None) => return Ok(None),
            // The check at post time rules this out. A damaged question still takes its answer,
            // and the message to the asker then says to post the card itself.
            Err(e) => {
                tracing::warn!(question = q.id, "opening an answer's action card: {e:#}");
                return Ok(None);
            }
        };
        let rearmed = Self::write_card(tx, &mut card, None, |_| Ok(()))?;
        debug_assert!(rearmed.is_empty(), "opening a card closes nothing");
        q.wait_for_opened(card.id);
        Ok(Some(card))
    }

    /// Take back the answer to question `id`. `edit` checks and clears it, and closes its stall
    /// reminder as in `update_follow_through`. The action card the answer opened is withdrawn in
    /// the same transaction, unless the human closed it already.
    pub fn undo_answer(&self, id: i64, edit: impl FnOnce(&mut crate::questions::Question,
        Option<crate::cards::Card>, &crate::questions::ReadBlocker) -> anyhow::Result<Option<crate::cards::Card>>)
        -> anyhow::Result<crate::questions::Undone> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let mut card = None;
        let (question, reminder) = Self::edit_follow_through(&tx, id, |q, old, read| {
            card = q.answer.as_ref().and_then(|a| a.action_card_id);
            edit(q, old, read)
        })?;
        // After the question, which no longer waits for the card that closes here.
        let (opened, rearmed) = match card {
            Some(card) => Self::withdraw_answer_card(&tx, &question, card)?,
            None => Default::default(),
        };
        tx.commit()?;
        Ok(crate::questions::Undone { question, reminder, opened, rearmed })
    }

    /// Withdraw card `id`, which an answer to `q` opened, unless it is closed. The row says which
    /// card it is. One whose record doesn't read, or names another card, must not stop the human from
    /// taking the answer back: what the row still tells replaces it, so it reads again.
    #[allow(clippy::type_complexity)]
    fn withdraw_answer_card(tx: &rusqlite::Transaction, q: &crate::questions::Question, id: i64)
        -> anyhow::Result<(Option<(crate::cards::Card, crate::card_writer::Rewrite)>, crate::questions::Rearmed)> {
        let row = tx.query_row("SELECT updated_at, status, created_at, external_id, title, record FROM cards
                WHERE id=?1 AND source=?2 AND external_id GLOB ?3 || '*'",
            params![id, crate::cards::source_of(&q.asker), crate::cards::answer_keys(q.id)],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, Record>(3)?, r.get::<_, Record>(4)?, r.get::<_, Record>(5)?)))
            .optional()?.filter(|(_, status, ..)| crate::questions::is_active(status));
        let Some((at, _, created_at, key, title, record)) = row else { return Ok(Default::default()) };
        let card = match record.card().and_then(|c| { anyhow::ensure!(c.id == id, "it says it is A{}", c.id); Ok(c) }) {
            Ok(card) => card,
            Err(e) => {
                tracing::warn!(question = q.id, card = id, "withdrawing an answer's action card that doesn't read: {e:#}");
                crate::cards::lost_answer_card(q, id, key.0, title.0, created_at)?
            }
        };
        let rewrite = card.rewrite.clone();
        let mut card = crate::cards::withdraw_answer_card(card, q.id);
        let rearmed = Self::write_card(tx, &mut card, Some(at), |_| Ok(()))?;
        Ok((Some((card, rewrite)), rearmed))
    }

    fn edit_question<T>(tx: &rusqlite::Transaction, id: i64, edit: impl FnOnce(&mut crate::questions::Question) -> anyhow::Result<T>)
        -> anyhow::Result<(crate::questions::Question, T, crate::questions::Rearmed)> {
        use crate::questions::{Blocker, is_active};
        let raw: Option<String> = tx.query_row("SELECT record FROM questions WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        let raw = raw.with_context(|| format!("no question Q{id} (see list_questions)"))?;
        let before = Self::row_question(id, &raw)?;
        let mut after = before.clone();
        let out = edit(&mut after)?;
        if after != before {
            // Strictly increasing: the window keeps the newest copy of a question by it.
            after.updated_at = now_ms().max(before.updated_at + 1);
            tx.execute("UPDATE questions SET status = ?2, updated_at = ?3, record = ?4 WHERE id = ?1",
                params![id, after.status.as_str(), after.updated_at, serde_json::to_string(&after)?])?;
        }
        let closed = is_active(before.status.as_str()) && !is_active(after.status.as_str());
        let rearmed = if closed { Self::rearm(tx, Blocker::Question(id))? } else { Default::default() };
        Ok((after, out, rearmed))
    }

    fn read_blocker(conn: &Connection, blocker: crate::questions::Blocker) -> anyhow::Result<Option<crate::questions::BlockerRow>> {
        use crate::questions::{Blocker, BlockerRow};
        let sql = match blocker {
            Blocker::Question(_) => "SELECT status, NULL, NULL FROM questions WHERE id=?1",
            Blocker::Card(_) => "SELECT status, source, external_id FROM cards WHERE id=?1",
        };
        Ok(conn.query_row(sql, [blocker.id()], |r| Ok(BlockerRow { status: r.get(0)?, source: r.get(1)?, key: r.get::<_, Record>(2)?.0 })).optional()?)
    }

    /// `closed` closes in `tx`: update every answered question blocked by it
    /// (`questions::blocker_closed`). Both writes that can close one call this, so no caller can
    /// leave a question blocked by something the human no longer sees.
    fn rearm(tx: &rusqlite::Transaction, closed: crate::questions::Blocker) -> anyhow::Result<crate::questions::Rearmed> {
        let blocked: Vec<(i64, Record)> = tx.prepare(&format!("SELECT id, record FROM questions WHERE status='answered'
            AND CASE WHEN json_valid(record) THEN json_extract(record, '$.follow_through.stage')='blocked'
                AND json_extract(record, '$.follow_through.{}')=?1 ELSE 0 END ORDER BY id", closed.field()))?
            .query_map([closed.id()], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
        let mut out = Vec::new();
        for (id, record) in blocked {
            // The human's click must not fail over another question's damaged record.
            if let Err(e) = record.text().and_then(|raw| Self::row_question(id, raw)) {
                tracing::warn!(question = id, "skipping a blocked question that doesn't read: {e:#}");
                continue;
            }
            out.push(Self::edit_follow_through(tx, id, |q, reminder, read| {
                crate::questions::blocker_closed(q, closed, read)?;
                let pending = q.follow_through.as_ref().is_some_and(|f| f.stage != crate::questions::FollowThroughStage::Blocked);
                Ok(pending.then(|| crate::cards::withdraw_stall(reminder)).flatten())
            })?);
        }
        Ok(crate::questions::Rearmed(out))
    }

    /// Answered questions the stall check may post a reminder for.
    pub fn follow_through_candidates(&self) -> anyhow::Result<Vec<crate::questions::Question>> {
        Self::scan_follow_through(&self.conn.lock(), "json_extract(record, '$.follow_through.stage') IN ('pending','merged','blocked')
            AND json_extract(record, '$.follow_through.stalled_card_id') IS NULL
            AND coalesce(json_extract(record, '$.follow_through.dismissed'), 0) = 0")
    }

    /// Blocked questions with an open stall reminder.
    pub fn reminded_blocked_questions(&self) -> anyhow::Result<Vec<crate::questions::Question>> {
        Self::scan_follow_through(&self.conn.lock(), "json_extract(record, '$.follow_through.stage') = 'blocked'
            AND json_extract(record, '$.follow_through.stalled_card_id') IS NOT NULL")
    }

    /// Scan the whole history, independent of the Questions tab's display limit.
    fn scan_follow_through(conn: &Connection, filter: &str) -> anyhow::Result<Vec<crate::questions::Question>> {
        let mut stmt = conn.prepare(&format!("SELECT id, record FROM questions WHERE status = 'answered'
            AND json_valid(record) AND {filter} ORDER BY id"))?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (id, raw) = row?;
            match Self::row_question(id, &raw) {
                Ok(q) => out.push(q),
                Err(e) => tracing::warn!(question = id, "reading follow-through: {e:#}"),
            }
        }
        Ok(out)
    }

    /// Answered questions whose work was last reported on staging, and not silenced since.
    fn on_staging(conn: &Connection) -> anyhow::Result<Vec<crate::questions::Question>> {
        Self::scan_follow_through(conn, "json_extract(record, '$.follow_through.stage') = 'staging_verified'
            AND coalesce(json_extract(record, '$.follow_through.dismissed'), 0) = 0")
    }

    /// Bring the one staging reminder of each project in line with its questions: open it once
    /// work has waited there for `threshold` ms, change it with the questions it is about, and
    /// withdraw it after the last one. Works from what is stored, so it can run at any time.
    /// Returns the cards it changed.
    pub fn refresh_staging_cards(&self, now: i64, threshold: i64) -> anyhow::Result<Vec<crate::cards::Card>> {
        use crate::cards::{self, Card};
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        // By external id: the project's name and questions, and its card's row, open or closed.
        type Project = (String, Vec<crate::questions::Question>, Option<(i64, i64, String, String)>);
        let mut projects: std::collections::BTreeMap<String, Project> = Default::default();
        for q in Self::on_staging(&tx)? {
            let name = cards::project_of(&q);
            projects.entry(cards::staging_key(&name)).or_insert_with(|| (name, vec![], None)).1.push(q);
        }
        let rows: Vec<(String, (i64, i64, String, String))> = tx.prepare("SELECT external_id, id, updated_at, status, record FROM cards
            WHERE source=?1 AND external_id GLOB ?2 || '*'")?
            .query_map(params![cards::FOLLOW_THROUGH, cards::STAGING_KEY], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))))?
            .collect::<Result<_, _>>()?;
        for (key, row) in rows {
            projects.entry(key).or_default().2 = Some(row);
        }
        let mut changed = Vec::new();
        for (key, (name, mut waiting, row)) in projects {
            let previous = row.as_ref().map(|(id, at, _, _)| (*id, *at));
            let was_open_row = row.as_ref().is_some_and(|(_, _, status, _)| status == "open");
            // A damaged card counts as none, and the next reminder takes its row.
            let open: Option<Card> = row.and_then(|(id, _, _, raw)| serde_json::from_str::<Card>(&raw)
                .inspect_err(|e| tracing::warn!(card = id, "skipping a staging reminder that doesn't read: {e:#}")).ok())
                .filter(|c| c.status == "open");
            waiting.retain(|q| open.as_ref().is_some_and(|c| c.covers(q))
                || q.follow_through.as_ref().is_some_and(|f| now.saturating_sub(f.updated_at) >= threshold));
            let next = if waiting.is_empty() {
                if open.is_none() && was_open_row
                    && let Some((id, at)) = previous
                {
                    let updated_at = now_ms().max(at + 1);
                    tx.execute(
                        "UPDATE cards SET status='withdrawn', snoozed_until=NULL, updated_at=?1 WHERE id=?2",
                        params![updated_at, id],
                    )?;
                }
                cards::withdraw_stall(open)
            } else {
                cards::staging_card(open, &name, &waiting, now).unwrap_or_else(|e| {
                    tracing::warn!(key, "writing a staging reminder: {e:#}");
                    None
                })
            };
            let Some(mut card) = next else { continue };
            if let Some((id, _)) = previous { card.id = id; }
            let rearmed = Self::write_card(&tx, &mut card, previous.map(|(_, at)| at), |_| Ok(()))?;
            debug_assert!(rearmed.is_empty(), "nothing waits for a staging reminder");
            changed.push(card);
        }
        tx.commit()?;
        Ok(changed)
    }

    /// Save a staging reminder the human closed and silence it for the reports it is about.
    /// Returns their questions. One that has moved on or doesn't read is left alone: it must not
    /// stop the human from closing the card.
    pub fn dismiss_staging_card(&self, mut card: crate::cards::Card)
        -> anyhow::Result<(crate::cards::Card, Vec<crate::questions::Question>)> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let revision = card.updated_at;
        let rearmed = Self::write_card(&tx, &mut card, Some(revision), |_| Ok(()))?;
        debug_assert!(rearmed.is_empty(), "nothing waits for a staging reminder");
        let mut silenced = Vec::new();
        for q in Self::on_staging(&tx)?.into_iter().filter(|q| card.covers(q)) {
            let (q, (), _) = Self::edit_question(&tx, q.id, |q| {
                if let Some(f) = &mut q.follow_through { f.dismissed = true; }
                Ok(())
            })?;
            silenced.push(q);
        }
        tx.commit()?;
        Ok((card, silenced))
    }

    /// The reminder and its question change together, including on undo and human dismissal.
    /// Returning None leaves the card alone. Only an open reminder gets a link from the question.
    /// `edit` can also read any blocker in this transaction, so none can close or change hands
    /// between that check and the write.
    pub fn update_follow_through(&self, id: i64, edit: impl FnOnce(&mut crate::questions::Question,
        Option<crate::cards::Card>, &crate::questions::ReadBlocker) -> anyhow::Result<Option<crate::cards::Card>>)
        -> anyhow::Result<(crate::questions::Question, Option<crate::cards::Card>)> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let out = Self::edit_follow_through(&tx, id, edit)?;
        tx.commit()?;
        Ok(out)
    }

    fn edit_follow_through(tx: &rusqlite::Transaction, id: i64, edit: impl FnOnce(&mut crate::questions::Question,
        Option<crate::cards::Card>, &crate::questions::ReadBlocker) -> anyhow::Result<Option<crate::cards::Card>>)
        -> anyhow::Result<(crate::questions::Question, Option<crate::cards::Card>)> {
        let (q, card, rearmed) = Self::edit_question(tx, id, |q| {
            let row: Option<(i64, i64, Record)> = tx.query_row("SELECT id, updated_at, record FROM cards WHERE source=?1 AND external_id=?2",
                params![crate::cards::FOLLOW_THROUGH, crate::cards::stall_key(id)], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
            let previous = row.as_ref().map(|(card, at, _)| (*card, *at));
            // A damaged reminder counts as none, and the next one takes its row: it must not stop
            // the human from answering or closing what the question waited for.
            let old: Option<crate::cards::Card> = row.and_then(|(card, _, record)| record.card()
                .inspect_err(|e| tracing::warn!(question = id, card, "skipping a stall reminder that doesn't read: {e:#}")).ok());
            let Some(mut card) = edit(q, old, &|b| Self::read_blocker(tx, b))? else { return Ok(None) };
            if let Some((id, _)) = previous {
                card.id = id;
            }
            let rearmed = Self::write_card(tx, &mut card, previous.map(|(_, at)| at), |_| Ok(()))?;
            debug_assert!(rearmed.is_empty(), "nothing waits for a stall reminder");
            if let Some(f) = &mut q.follow_through {
                f.stalled_card_id = (card.status == "open").then_some(card.id);
            }
            Ok(Some(card))
        })?;
        debug_assert!(rearmed.is_empty(), "progress on an answer never closes an open question");
        Ok((q, card))
    }

    /// Questions whose answer a previous backend stored but didn't finish delivering.
    pub fn unfinished_question_deliveries(&self) -> anyhow::Result<Vec<i64>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare("SELECT id FROM questions WHERE status = 'answered'
            AND (json_extract(record, '$.answer.delivery.status') IN ('pending', 'delivering')
              OR json_extract(record, '$.answer.delivery.retry_at') IS NOT NULL
              OR (json_extract(record, '$.answer.at') > ?1
                  AND json_extract(record, '$.answer.delivery.status') IN ('refused','undelivered')
                  AND json_extract(record, '$.answer.delivery.dismissed_at') IS NULL))
            ORDER BY id")?;
        let rows = st.query_map([now_ms() - crate::relay::RETRY_WINDOW], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The message that carried an answer to `to_agent`: from `from`, with exactly `text` (which
    /// names the question, and a question takes one answer).
    pub fn find_question_delivery(&self, to_agent: i64, from: &str, text: &str) -> anyhow::Result<Option<i64>> {
        Ok(self.conn.lock().query_row(
            "SELECT id FROM agent_messages WHERE to_agent = ?1 AND from_label = ?2 AND text = ?3 ORDER BY id DESC LIMIT 1",
            params![to_agent, from, text], |r| r.get(0)).optional()?)
    }

    /// The first question gets number `first`: only while none was ever stored (questions are
    /// never deleted, so an empty table means none was). False otherwise.
    pub fn set_questions_start(&self, first: i64) -> anyhow::Result<bool> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let rows: i64 = tx.query_row("SELECT COUNT(*) FROM questions", [], |r| r.get(0))?;
        if rows > 0 {
            return Ok(false);
        }
        tx.execute("DELETE FROM sqlite_sequence WHERE name = 'questions'", [])?;
        tx.execute("INSERT INTO sqlite_sequence(name, seq) VALUES ('questions', ?1)", [first - 1])?;
        tx.commit()?;
        Ok(true)
    }

    // ----- pull requests to merge (src/prs.rs) -----

    /// Where card `id`'s pictures are kept (copied there when it is posted).
    pub fn pr_dir(&self, id: i64) -> std::path::PathBuf { self.directory.join("prs").join(id.to_string()) }

    /// The directory gh runs in for the PRs tab: Muster's own, never a repository.
    pub fn prs_root(&self) -> std::path::PathBuf { self.directory.join("prs") }

    fn row_pr(id: i64, record: &str) -> anyhow::Result<crate::prs::Pr> {
        let mut p: crate::prs::Pr = serde_json::from_str(record).with_context(|| format!("pull request card {id}"))?;
        p.id = id;
        Ok(p)
    }

    /// Post card `new`, in one transaction: when its pull request has an open card already,
    /// `replace` decides (it gets that card and returns the card that takes its place, keeping
    /// its id, or a refusal); else it is stored as a new card unless its poster has `per_poster`
    /// open or `all` are open. `write` gets the card as stored (its id known) before the
    /// transaction commits; its error stores nothing. Returns the stored card and whether it
    /// replaced one.
    pub fn post_pr(&self, new: &crate::prs::Pr, per_poster: usize, all: usize,
        replace: impl FnOnce(&crate::prs::Pr) -> Result<crate::prs::Pr, crate::prs::PostRefusal>,
        write: impl FnOnce(&crate::prs::Pr) -> anyhow::Result<()>)
        -> anyhow::Result<Result<(crate::prs::Pr, bool), crate::prs::PostRefusal>> {
        use crate::prs::{OPEN_STATUSES, PostRefusal};
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let open = OPEN_STATUSES.iter().map(|s| format!("'{}'", s.as_str())).collect::<Vec<_>>().join(", ");
        let repo = new.repo.to_ascii_lowercase();
        let have: Option<(i64, String)> = tx.query_row(
            &format!("SELECT id, record FROM prs WHERE repo = ?1 AND number = ?2 AND status IN ({open})"),
            params![repo, new.number as i64], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        if let Some((id, raw)) = have {
            let before = Self::row_pr(id, &raw)?;
            let mut after = match replace(&before) {
                Ok(p) => p,
                Err(why) => return Ok(Err(why)),
            };
            after.id = id;
            after.updated_at = now_ms().max(before.updated_at + 1);
            tx.execute("UPDATE prs SET status = ?2, poster_agent = ?3, poster_session = ?4, head_sha = ?5, updated_at = ?6,
                record = ?7 WHERE id = ?1",
                params![id, after.status.as_str(), after.poster.agent_id, after.poster.session_id, after.head_sha,
                    after.updated_at, serde_json::to_string(&after)?])?;
            write(&after)?;
            tx.commit()?;
            return Ok(Ok((after, true)));
        }
        let mine = format!("status IN ({open}) AND ((?1 IS NOT NULL AND poster_agent = ?1)
            OR (?1 IS NULL AND poster_agent IS NULL AND poster_session = ?2))");
        let n: i64 = tx.query_row(&format!("SELECT COUNT(*) FROM prs WHERE {mine}"),
            params![new.poster.agent_id, new.poster.session_id], |r| r.get(0))?;
        if n as usize >= per_poster {
            return Ok(Err(PostRefusal::PosterFull(n as usize)));
        }
        let n: i64 = tx.query_row(&format!("SELECT COUNT(*) FROM prs WHERE status IN ({open})"), [], |r| r.get(0))?;
        if n as usize >= all {
            return Ok(Err(PostRefusal::Full(n as usize)));
        }
        tx.execute("INSERT INTO prs(status, poster_agent, poster_session, repo, number, head_sha, created_at, updated_at, record)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![new.status.as_str(), new.poster.agent_id, new.poster.session_id, repo, new.number as i64, new.head_sha,
                new.created_at, new.updated_at, serde_json::to_string(new)?])?;
        let mut stored = new.clone();
        stored.id = tx.last_insert_rowid();
        write(&stored)?;
        tx.commit()?;
        Ok(Ok((stored, false)))
    }

    pub fn pr(&self, id: i64) -> anyhow::Result<Option<crate::prs::Pr>> {
        let raw: Option<String> = self.conn.lock()
            .query_row("SELECT record FROM prs WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        raw.map(|r| Self::row_pr(id, &r)).transpose()
    }

    pub fn merged_pr_id(&self, repo: &str, number: u64) -> anyhow::Result<Option<i64>> {
        Ok(self.conn.lock().query_row(
            "SELECT id FROM prs WHERE repo = ?1 AND number = ?2 AND status = 'merged' LIMIT 1",
            params![repo.to_ascii_lowercase(), number], |r| r.get(0)).optional()?)
    }

    pub fn challenged_pr(&self, repo: &str, number: u64, sha: &str) -> anyhow::Result<Option<i64>> {
        Ok(self.conn.lock().query_row(
            "SELECT card_id FROM pr_change_requests WHERE repo = ?1 AND number = ?2 AND head_sha = ?3",
            params![repo.to_ascii_lowercase(), number, sha], |r| r.get(0)).optional()?)
    }

    /// Record even unverified calls. A crash during a write leaves the outcome unknown.
    pub fn begin_lead_merge(&self, a: &crate::prs::LeadAttempt) -> anyhow::Result<i64> {
        let conn = self.conn.lock();
        let at = now_ms();
        conn.execute("INSERT INTO lead_pr_merges(at_ms, agent_id, agent_name, session_id, repo, number, head_sha, base, reason, status, detail)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'unknown', 'No final result recorded. Check GitHub before retrying.')",
            params![at, a.agent_id, a.agent_name, a.session_id, a.repo, a.number, a.head_sha, a.base, a.reason])?;
        Ok(conn.last_insert_rowid())
    }

    /// Only verified callers get here. A retry while limited never moves the window.
    pub fn charge_lead_merge(&self, id: i64, at: i64) -> anyhow::Result<bool> {
        let conn = self.conn.lock();
        let allowed: bool = conn.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM lead_pr_merges
             WHERE session_id = (SELECT session_id FROM lead_pr_merges WHERE id = ?1)
             AND charged_at > ?2 LIMIT 1 OFFSET 5)", params![id, at - 60_000], |r| r.get(0))?;
        let n = conn.execute("UPDATE lead_pr_merges SET verified = 1, charged_at = ?2 WHERE id = ?1 AND verified = 0",
            params![id, allowed.then_some(at)])?;
        anyhow::ensure!(n == 1, "lead merge audit {id} missing or already charged");
        Ok(allowed)
    }

    pub fn finish_lead_merge(&self, id: i64, status: &str, commit: Option<&str>, detail: Option<&str>) -> anyhow::Result<()> {
        let conn = self.conn.lock();
        let n = conn.execute(
            "UPDATE lead_pr_merges SET status = ?2, merge_commit = ?3, detail = ?4 WHERE id = ?1",
            params![id, status, commit, detail])?;
        anyhow::ensure!(n == 1, "missing lead merge audit row {id}");
        // Keep the newest 1,000 refusals plus any still needed by an active window.
        // Never prune unknown outcomes (including in-flight attempts) or confirmed merges.
        if status == "refused" {
            conn.execute("DELETE FROM lead_pr_merges WHERE status = 'refused'
                AND (charged_at IS NULL OR charged_at <= ?1)
                AND id <= (SELECT id FROM lead_pr_merges WHERE status = 'refused' ORDER BY id DESC LIMIT 1 OFFSET 1000)",
                [now_ms() - 60_000])?;
        }
        Ok(())
    }

    pub fn lead_pr_merges(&self, before: Option<i64>) -> anyhow::Result<Vec<serde_json::Value>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT id, at_ms, agent_id, agent_name, session_id, repo, number, head_sha, base,
            reason, status, merge_commit, detail, verified FROM lead_pr_merges WHERE id < ?1 ORDER BY id DESC LIMIT 100")?;
        let rows = stmt.query_map([before.unwrap_or(i64::MAX)], |r| Ok(serde_json::json!({
            "audit_id": r.get::<_, i64>(0)?, "at_ms": r.get::<_, i64>(1)?,
            "agent_id": r.get::<_, Option<i64>>(2)?, "agent_name": r.get::<_, Option<String>>(3)?,
            "session_id": r.get::<_, SessionId>(4)?, "repo": r.get::<_, String>(5)?, "number": r.get::<_, Option<i64>>(6)?,
            "head_sha": r.get::<_, String>(7)?, "base": r.get::<_, String>(8)?, "reason": r.get::<_, String>(9)?,
            "status": r.get::<_, String>(10)?, "merge_commit": r.get::<_, Option<String>>(11)?, "detail": r.get::<_, Option<String>>(12)?,
            "verified": r.get::<_, bool>(13)?
        })))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The open card of pull request `repo` #`number`, if any.
    pub fn open_pr(&self, repo: &str, number: u64) -> anyhow::Result<Option<crate::prs::Pr>> {
        let open = crate::prs::OPEN_STATUSES.iter().map(|s| format!("'{}'", s.as_str())).collect::<Vec<_>>().join(", ");
        let row: Option<(i64, String)> = self.conn.lock().query_row(
            &format!("SELECT id, record FROM prs WHERE repo = ?1 AND number = ?2 AND status IN ({open})"),
            params![repo.to_ascii_lowercase(), number as i64], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        row.map(|(id, r)| Self::row_pr(id, &r)).transpose()
    }

    /// Cards with one of `statuses`, the newest `limit` by when they last changed, oldest first.
    pub fn prs(&self, statuses: &[crate::prs::Status], limit: usize) -> anyhow::Result<Vec<crate::prs::Pr>> {
        let list = statuses.iter().map(|s| format!("'{}'", s.as_str())).collect::<Vec<_>>().join(", ");
        let conn = self.conn.lock();
        let mut st = conn.prepare(&format!(
            "SELECT id, record FROM prs WHERE status IN ({list}) ORDER BY updated_at DESC, id DESC LIMIT ?1"))?;
        let rows = st.query_map([limit as i64], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (id, record) = row?;
            match Self::row_pr(id, &record) {
                Ok(p) => out.push(p),
                Err(e) => tracing::warn!("skipping a pull request card that doesn't read: {e:#}"),
            }
        }
        out.reverse();
        Ok(out)
    }

    /// Change card `id` with `edit`, read and written in one transaction (so two clicks can't both
    /// start a merge). An error from `edit` changes nothing. Returns the card after.
    pub fn update_pr<T>(&self, id: i64, edit: impl FnOnce(&mut crate::prs::Pr) -> anyhow::Result<T>)
        -> anyhow::Result<(crate::prs::Pr, T)> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let out = Self::edit_pr(&tx, id, edit)?;
        tx.commit()?;
        Ok(out)
    }

    fn edit_pr<T>(tx: &rusqlite::Transaction, id: i64, edit: impl FnOnce(&mut crate::prs::Pr) -> anyhow::Result<T>)
        -> anyhow::Result<(crate::prs::Pr, T)> {
        let raw: Option<String> = tx.query_row("SELECT record FROM prs WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        let raw = raw.with_context(|| format!("no pull request card P{id}"))?;
        let before = Self::row_pr(id, &raw)?;
        let mut after = before.clone();
        let out = edit(&mut after)?;
        if after != before {
            // Strictly increasing: the window keeps the newest copy of a card by it.
            after.updated_at = now_ms().max(before.updated_at + 1);
            // Record the human's objection atomically with the card. Reposting can
            // overwrite the same card, and withdrawal can hide it from the open list.
            if after.status == crate::prs::Status::ChangesAsked && before.status != after.status {
                tx.execute("INSERT OR IGNORE INTO pr_change_requests(repo, number, head_sha, card_id) VALUES (?1, ?2, ?3, ?4)",
                    params![after.repo.to_ascii_lowercase(), after.number, after.head_sha, id])?;
            }
            tx.execute("UPDATE prs SET status = ?2, head_sha = ?3, updated_at = ?4, record = ?5 WHERE id = ?1",
                params![id, after.status.as_str(), after.head_sha, after.updated_at, serde_json::to_string(&after)?])?;
        }
        Ok((after, out))
    }

    /// Keep undelivered results visible even for changes requested or older merged cards.
    pub fn prs_with_failed_results(&self) -> anyhow::Result<Vec<i64>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare("SELECT id FROM prs WHERE EXISTS (
            SELECT 1 FROM json_each(prs.record, '$.outbox') o WHERE json_extract(o.value,'$.kind') != 'stale'
            AND json_extract(o.value,'$.delivery.status') IN ('refused','undelivered'))")?;
        Ok(st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
    }

    /// Cards a previous backend left unfinished: a merge under way, or a message to the poster
    /// not yet delivered.
    pub fn unfinished_prs(&self) -> anyhow::Result<Vec<i64>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare("SELECT id FROM prs WHERE status = 'merging' OR EXISTS (
            SELECT 1 FROM json_each(prs.record, '$.outbox') o
            WHERE json_extract(o.value, '$.delivery.status') IN ('pending', 'delivering')
               OR json_extract(o.value, '$.delivery.retry_at') IS NOT NULL
               OR (json_extract(o.value, '$.kind') != 'stale' AND json_extract(o.value, '$.at') > ?1
                   AND json_extract(o.value, '$.delivery.status') IN ('refused','undelivered'))) ORDER BY id")?;
        let rows = st.query_map([now_ms() - crate::relay::RETRY_WINDOW], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    // ----- agents -----

    pub fn load_agents(&self) -> anyhow::Result<Vec<crate::agents::Agent>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare(
            "SELECT id, name, kind, model, effort, persona, home_dir, permissions, accepts_origins, session_id,
                    resume_id, created_at, channel_id, autostart, account_profile_id, provider, sleep_after_min, asleep_at,
                    asleep_autostart, working_location, reset_on_next_start, handoff_from, self_handoff, self_handoff_at,
                    tools_up_front, lead, spawn_workspaces, merge_pr
             FROM agents ORDER BY id",
        )?;
        let rows = st.query_map([], |r| {
            let kind: String = r.get(2)?;
            let perms: String = r.get(7)?;
            let accepts: String = r.get(8)?;
            Ok(crate::agents::Agent {
                id: r.get(0)?,
                name: r.get(1)?,
                kind: SessionKind::parse(&kind).unwrap_or(SessionKind::Codex),
                model: r.get(3)?,
                effort: r.get(4)?,
                persona: r.get(5)?,
                home_dir: r.get(6)?,
                working_location: serde_json::from_str(&r.get::<_, String>(19)?).map_err(|e| rusqlite::Error::FromSqlConversionFailure(19, rusqlite::types::Type::Text, Box::new(e)))?,
                reset_on_next_start: r.get::<_, i64>(20)? != 0,
                // Unreadable (written by hand): no handoff note, the move itself still applies.
                handoff: r.get::<_, Option<String>>(21)?.and_then(|h| serde_json::from_str(&h).ok()),
                permissions: serde_json::from_str(&perms).unwrap_or_default(),
                // Unreadable: the strictest set (human only).
                accepts_origins: serde_json::from_str(&accepts).unwrap_or_else(|_| vec![crate::agents::Origin::Human]),
                session_id: r.get::<_, Option<i64>>(9)?.map(|v| v as SessionId),
                resume_id: r.get(10)?,
                created_at: r.get(11)?,
                channel_id: r.get(12)?,
                // While asleep the setting is kept aside (migration v24); an older backend may have
                // turned it on meanwhile.
                autostart: r.get::<_, i64>(13)? != 0
                    || r.get::<_, Option<i64>>(17)?.is_some() && r.get::<_, Option<i64>>(18)?.is_some_and(|v| v != 0),
                account_profile_id: r.get(14)?,
                provider: crate::openrouter::Provider::parse(&r.get::<_, String>(15)?),
                // Out of range (written by hand): the nearest allowed value.
                sleep_after_min: r.get::<_, Option<i64>>(16)?.map(crate::sleep::clamp_after),
                asleep_at: r.get(17)?,
                self_handoff: r.get::<_, i64>(22)? != 0,
                self_handoff_at: r.get(23)?,
                tools_up_front: r.get::<_, i64>(24)? != 0,
                lead: r.get::<_, i64>(25)? != 0,
                merge_pr: r.get::<_, i64>(27)? != 0,
                // Unreadable (written by hand): none, so it stays in its own workspace.
                spawn_workspaces: serde_json::from_str(&r.get::<_, String>(26)?).unwrap_or_default(),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Inserts the agent (its `id` is ignored) and returns the new id. A name taken
    /// (case-insensitively) is an error.
    pub fn insert_agent(&self, b: &crate::agents::Agent) -> anyhow::Result<i64> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO agents (name, kind, model, effort, persona, home_dir, permissions, accepts_origins,
                               session_id, resume_id, created_at, channel_id, autostart, account_profile_id, provider,
                               sleep_after_min, asleep_at, asleep_autostart, working_location, reset_on_next_start,
                               handoff_from, self_handoff, self_handoff_at, tools_up_front, lead, spawn_workspaces, merge_pr)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21,
                     ?22, ?23, ?24, ?25, ?26, ?27)",
            params![
                b.name,
                b.kind.as_str(),
                b.model,
                b.effort,
                b.persona,
                b.home_dir,
                perms_json(&b.permissions),
                serde_json::to_string(&b.accepts_origins)?,
                b.session_id,
                b.resume_id,
                b.created_at,
                b.channel_id,
                (b.autostart && b.asleep_at.is_none()) as i64,
                b.account_profile_id,
                b.provider.as_str(),
                b.sleep_after_min,
                b.asleep_at,
                b.asleep_at.map(|_| b.autostart as i64),
                serde_json::to_string(&b.working_location)?,
                b.reset_on_next_start as i64,
                b.handoff.as_ref().map(serde_json::to_string).transpose()?,
                b.self_handoff as i64,
                b.self_handoff_at,
                b.tools_up_front as i64,
                b.lead as i64,
                serde_json::to_string(&b.spawn_workspaces)?,
                b.merge_pr as i64
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// The fields that change after creation: the agent's tab, session and conversation id.
    pub fn update_agent_runtime(
        &self,
        id: i64,
        channel_id: Option<ChannelId>,
        session_id: Option<SessionId>,
        resume_id: Option<&str>,
    ) -> anyhow::Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE agents SET channel_id = ?2, session_id = ?3, resume_id = ?4 WHERE id = ?1",
            params![id, channel_id, session_id, resume_id],
        )?;
        // Only a hook (`commit_hook`) sets a Codex agent's thread; anything else forgets it.
        if resume_id.is_none() {
            confirm_codex_agent_thread(&conn, id, None)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn confirm_codex_agent_thread_for_test(&self, agent: i64, thread: &str) {
        confirm_codex_agent_thread(&self.conn.lock(), agent, Some(thread)).unwrap();
    }

    /// The Codex agent thread this backend confirmed (`codex_agent_thread_key`).
    pub fn confirmed_codex_agent_thread(&self, agent: i64) -> anyhow::Result<Option<String>> {
        self.load_runtime(&codex_agent_thread_key(agent))
    }

    /// The fields `agent.update` changes (`agents::update`).
    pub fn update_agent_config(&self, b: &crate::agents::Agent) -> anyhow::Result<()> {
        self.update_agent_config_with_tab(b, None)
    }

    pub(crate) fn update_agent_config_with_tab(&self, b: &crate::agents::Agent,
        tab: Option<(ChannelId, Permissions)>) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        if let Some((id, permissions)) = tab {
            anyhow::ensure!(tx.execute("UPDATE channels SET permissions = ?2 WHERE id = ?1 AND archived = 0",
                params![id, perms_json(&permissions)])? == 1, "agent tab {id} changed while saving");
        }
        let switched = tx.execute("UPDATE agents SET resume_id = NULL WHERE id = ?1 AND kind != ?2",
            params![b.id, b.kind.as_str()])?;
        if switched != 0 {
            confirm_codex_agent_thread(&tx, b.id, None)?;
        }
        let updated = tx.execute(
            "UPDATE agents SET model = ?2, effort = ?3, persona = ?4, permissions = ?5, accepts_origins = ?6,
                    autostart = CASE WHEN asleep_at IS NULL THEN ?7 ELSE 0 END,
                    asleep_autostart = CASE WHEN asleep_at IS NULL THEN NULL ELSE ?7 END,
                    provider = ?8, sleep_after_min = ?9, working_location = ?10, reset_on_next_start = ?11,
                    account_profile_id = ?12, handoff_from = ?13, self_handoff = ?14, tools_up_front = ?15,
                    lead = ?16, kind = ?17, spawn_workspaces = ?18, merge_pr = ?19 WHERE id = ?1",
            params![
                b.id,
                b.model,
                b.effort,
                b.persona,
                perms_json(&b.permissions),
                serde_json::to_string(&b.accepts_origins)?,
                b.autostart as i64,
                b.provider.as_str(),
                b.sleep_after_min,
                serde_json::to_string(&b.working_location)?,
                b.reset_on_next_start as i64,
                b.account_profile_id,
                b.handoff.as_ref().map(serde_json::to_string).transpose()?,
                b.self_handoff as i64,
                b.tools_up_front as i64,
                b.lead as i64,
                b.kind.as_str(),
                serde_json::to_string(&b.spawn_workspaces)?,
                b.merge_pr as i64
            ],
        )?;
        anyhow::ensure!(updated == 1, "agent {} disappeared while saving", b.name);
        tx.commit()?;
        Ok(())
    }

    /// Agent `id` last cleared its conversation itself at `at` (src/self_handoff.rs, the rate limit).
    pub fn set_agent_self_handoff_at(&self, id: i64, at: Option<i64>) -> anyhow::Result<()> {
        self.conn.lock().execute("UPDATE agents SET self_handoff_at = ?2 WHERE id = ?1", params![id, at])?;
        Ok(())
    }

    /// Agent `id`'s first run on its new account has started: its handoff is done.
    pub fn clear_agent_handoff(&self, id: i64) -> anyhow::Result<()> {
        self.conn.lock().execute("UPDATE agents SET handoff_from = NULL WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Clear the thread and pending reset together before the next run.
    pub fn reset_agent_conversation(&self, id: i64) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("UPDATE agents SET resume_id=NULL, reset_on_next_start=0 WHERE id=?1", [id])?;
        confirm_codex_agent_thread(&tx, id, None)?;
        tx.commit()?;
        Ok(())
    }

    /// Agent `id` fell asleep at `at` (src/sleep.rs), stopping run `generation`, or woke (None).
    /// While asleep its `autostart` column reads 0, the setting kept in `asleep_autostart`
    /// (migration v24); an older backend that turned autostart on meanwhile keeps it on.
    pub fn set_agent_asleep(&self, id: i64, at: Option<i64>, generation: Option<u64>) -> anyhow::Result<()> {
        let kept = "MAX(autostart, COALESCE(asleep_autostart, 0))";
        let conn = self.conn.lock();
        match at {
            Some(at) => conn.execute(
                &format!("UPDATE agents SET asleep_autostart = CASE WHEN asleep_at IS NULL THEN autostart ELSE {kept} END,
                    autostart = 0, asleep_at = ?2, asleep_generation = ?3 WHERE id = ?1"),
                params![id, at, generation.map(|g| g as i64)],
            )?,
            None => conn.execute(
                &format!("UPDATE agents SET autostart = CASE WHEN asleep_at IS NULL THEN autostart ELSE {kept} END,
                    asleep_autostart = NULL, asleep_at = NULL, asleep_generation = NULL WHERE id = ?1"),
                params![id],
            )?,
        };
        Ok(())
    }

    /// The run agent `id`'s sleep was stopping (`set_agent_asleep`), when it is asleep.
    pub fn agent_asleep_generation(&self, id: i64) -> anyhow::Result<Option<u64>> {
        Ok(self.conn.lock()
            .query_row("SELECT asleep_generation FROM agents WHERE id = ?1", [id], |r| r.get::<_, Option<i64>>(0))
            .optional()?
            .flatten()
            .map(|g| g as u64))
    }

    /// The bots -> agents move (`agents::relocate_homes`): agent `id`'s home moved from one of
    /// `olds` (spellings of the same folder) to `new`. Its record points at the new folder and
    /// forgets its conversation id; sessions that ran in the old folder, or below it, follow.
    pub fn relocate_agent_home(&self, id: i64, olds: &[String], new: &str) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("UPDATE agents SET home_dir = ?2, resume_id = NULL WHERE id = ?1", params![id, new])?;
        for old in olds {
            tx.execute(
                "UPDATE sessions SET cwd = ?2 || substr(cwd, length(?1) + 1)
                 WHERE cwd = ?1 OR substr(cwd, 1, length(?1) + 1) = ?1 || '/'",
                params![old, new],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn has_workspace_at(&self, paths: &[String]) -> anyhow::Result<bool> {
        let conn = self.conn.lock();
        for p in paths {
            if conn
                .query_row("SELECT 1 FROM workspaces WHERE path = ?1", [p], |_| Ok(()))
                .optional()?
                .is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The agents workspace moved from one of `olds` to `new` (renamed `name`), with its tabs'
    /// cwd. If a workspace is already at `new`, the old one's tabs join it and the old row goes.
    pub fn relocate_agents_workspace(&self, olds: &[String], new: &str, name: &str) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        for old in olds {
            let existing: Option<WorkspaceId> =
                tx.query_row("SELECT id FROM workspaces WHERE path = ?1", [new], |r| r.get(0)).optional()?;
            let Some(id) = tx
                .query_row("SELECT id FROM workspaces WHERE path = ?1", [old], |r| r.get::<_, WorkspaceId>(0))
                .optional()?
            else {
                continue;
            };
            tx.execute("UPDATE channels SET cwd = ?2 WHERE workspace_id = ?1 AND cwd = ?3", params![id, new, old])?;
            match existing {
                Some(to) if to != id => {
                    tx.execute("UPDATE channels SET workspace_id = ?2 WHERE workspace_id = ?1", params![id, to])?;
                    tx.execute("DELETE FROM workspaces WHERE id = ?1", [id])?;
                }
                _ => {
                    tx.execute("UPDATE workspaces SET path = ?2, name = ?3 WHERE id = ?1", params![id, new, name])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_agent(&self, id: i64) -> anyhow::Result<()> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM agents WHERE id = ?1", [id])?;
        confirm_codex_agent_thread(&conn, id, None)?;
        Ok(())
    }

    fn row_agent_message(r: &Row) -> rusqlite::Result<crate::agents::AgentMessage> {
        let origin: String = r.get(5)?;
        Ok(crate::agents::AgentMessage {
            id: r.get(0)?,
            from: r.get(1)?,
            from_session: r.get::<_, Option<i64>>(2)?.map(|v| v as SessionId),
            to_agent: r.get(3)?,
            to_session: r.get::<_, Option<i64>>(4)?.map(|v| v as SessionId),
            // Unreadable: treat as the strictest origin an agent may refuse.
            origin: crate::agents::Origin::parse(&origin).unwrap_or(crate::agents::Origin::Webhook),
            hop: r.get::<_, i64>(6)?.clamp(0, u32::MAX as i64) as u32,
            reply_to: r.get(7)?,
            created_at: r.get(8)?,
            reply: r.get(9)?,
            replied_at: r.get(10)?,
            text: r.get(11)?,
            refused: r.get(12)?,
            to_name: r.get(13)?,
            cold_idle_ms: r.get(14)?,
            // Unreadable JSON reads as no answer rather than failing the whole log.
            answer: r.get::<_, Option<String>>(15)?.and_then(|s| serde_json::from_str(&s).ok()),
            quiet: r.get::<_, Option<i64>>(16)?.is_some_and(|q| q != 0),
            shown_at: r.get(17)?,
            expired_at: r.get(18)?,
            final_delivery: r.get::<_, Option<String>>(19)?.and_then(|raw| serde_json::from_str(&raw).ok()),
            terminal: r.get(20)?,
        })
    }

    /// Records a message muster is about to deliver to an agent; returns its id.
    #[cfg(test)]
    pub fn insert_agent_message(&self, m: &crate::agents::AgentMessage) -> anyhow::Result<i64> {
        let conn = self.conn.lock();
        Self::insert_agent_message_on(&conn, m, None)?;
        Ok(conn.last_insert_rowid())
    }

    fn insert_agent_message_on(
        conn: &Connection,
        m: &crate::agents::AgentMessage,
        refused: Option<&str>,
    ) -> rusqlite::Result<usize> {
        conn.execute(
            "INSERT INTO agent_messages (from_label, from_session, to_agent, to_session, origin, hop, reply_to,
                                         created_at, text, refused, quiet, terminal)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                m.from,
                m.from_session,
                m.to_agent,
                m.to_session,
                m.origin.as_str(),
                m.hop,
                m.reply_to,
                m.created_at,
                m.text,
                refused,
                m.quiet.then_some(1i64),
                m.terminal
            ],
        )
    }

    /// A message an agent's policy refused (origin, hop limit, daily cap, permissions): kept for
    /// the sidebar's message log, never counted toward the cap.
    pub fn insert_refused_agent_message(&self, m: &crate::agents::AgentMessage, why: &str) -> anyhow::Result<i64> {
        let conn = self.conn.lock();
        Self::insert_agent_message_on(&conn, m, Some(why))?;
        Ok(conn.last_insert_rowid())
    }

    pub fn agent_message(&self, id: i64) -> anyhow::Result<Option<crate::agents::AgentMessage>> {
        let conn = self.conn.lock();
        Ok(conn
            .query_row(&format!("{AGENT_MESSAGE_SELECT} WHERE m.id = ?1"), [id], Self::row_agent_message)
            .optional()?)
    }

    /// Newest first: messages to `agent` (else all), with id below `before`, at most `limit`.
    pub fn agent_messages(
        &self,
        agent: Option<i64>,
        before: Option<i64>,
        limit: usize,
    ) -> anyhow::Result<Vec<crate::agents::AgentMessage>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare(&format!(
            "{AGENT_MESSAGE_SELECT} WHERE (?1 IS NULL OR m.to_agent = ?1) AND (?2 IS NULL OR m.id < ?2)
             ORDER BY m.id DESC LIMIT ?3"
        ))?;
        let rows = st.query_map(params![agent, before, limit as i64], Self::row_agent_message)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// `insert_agent_message`, unless the agent already got `cap` new messages at or after `since`:
    /// then `Err(count)`. Counted and inserted in one transaction under the store's lock, so
    /// concurrent asks (MCP or RPC) can't overshoot the cap. Refusals and answers to this agent's
    /// own messages use no daily allowance.
    pub fn insert_agent_message_capped(
        &self,
        m: &crate::agents::AgentMessage,
        since: i64,
        cap: usize,
        unattended_cap: Option<usize>,
    ) -> anyhow::Result<Result<i64, CapHit>> {
        self.insert_agent_message_capped_waiting(m, since, cap, unattended_cap, None)
    }

    /// `insert_agent_message_capped` for a quiet message (`m.quiet`): also refused while
    /// `keep.max` quiet messages created at or after `keep.after` still wait for the agent's next
    /// turn, counted in the same transaction. Kept with the receiver's width `keep.width`.
    pub fn insert_agent_message_capped_waiting(
        &self,
        m: &crate::agents::AgentMessage,
        since: i64,
        cap: usize,
        unattended_cap: Option<usize>,
        keep: Option<&crate::quiet::Keep>,
    ) -> anyhow::Result<Result<i64, CapHit>> {
        self.insert_sourced_message(m, since, cap, unattended_cap, keep, None)
    }

    pub fn card_jobs(&self, agent: i64) -> anyhow::Result<u32> {
        Ok(self.conn.lock().query_row("SELECT card_jobs FROM agents WHERE id=?1", [agent], |r| r.get(0))?)
    }

    pub fn card_message(&self, source: &crate::card_writer::Source) -> anyhow::Result<Option<i64>> {
        Ok(self.conn.lock().query_row("SELECT id FROM agent_messages WHERE card_source=?1",
            [serde_json::to_string(source)?], |r| r.get(0)).optional()?)
    }

    pub fn card_source(&self, msg: i64) -> anyhow::Result<Option<crate::card_writer::Source>> {
        let raw: Option<String> = self.conn.lock().query_row("SELECT card_source FROM agent_messages WHERE id=?1",
            [msg], |r| r.get(0)).optional()?.flatten();
        Ok(raw.as_deref().map(serde_json::from_str).transpose()?)
    }

    /// Every card card-writer still has, in post order.
    pub fn writing_cards(&self) -> anyhow::Result<Vec<(crate::card_writer::Kind, i64)>> {
        use crate::card_writer::Kind;
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT 0, id, created_at FROM questions WHERE status='writing' OR (status='withdrawn' AND CASE WHEN json_valid(record) THEN json_extract(record,'$.writing.return_text') IS NOT NULL END)
            UNION ALL SELECT 1, id, created_at FROM prs WHERE status='writing' OR (status='withdrawn' AND CASE WHEN json_valid(record) THEN json_extract(record,'$.writing.return_text') IS NOT NULL END)
            UNION ALL SELECT 2, id, updated_at FROM cards WHERE status='writing' ORDER BY 3, 2, 1")?;
        let kind = |n: i64| match n { 0 => Kind::Question, 1 => Kind::Pr, _ => Kind::Action };
        Ok(stmt.query_map([], |r| Ok((kind(r.get(0)?),r.get(1)?)))?.collect::<Result<_,_>>()?)
    }

    pub fn insert_sourced_message(&self, m: &crate::agents::AgentMessage, since: i64, cap: usize,
        unattended_cap: Option<usize>, keep: Option<&crate::quiet::Keep>, source: Option<&crate::card_writer::Source>)
        -> anyhow::Result<Result<i64, CapHit>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        if let Some(k) = keep {
            let w = Self::count_quiet_agent_on(&tx, m.to_agent, k.after)?;
            if w >= k.max {
                return Ok(Err(CapHit::Waiting(w)));
            }
        }
        if let Some(n) = Self::daily_cap_usage_on(&tx, m.to_agent, since, m.reply_to)?
            && n.count >= cap
        {
            return Ok(Err(CapHit::All(n)));
        }
        if let Some(ucap) = unattended_cap {
            let u = Self::count_unattended_on(&tx, m.to_agent, since)?;
            if u >= ucap {
                return Ok(Err(CapHit::Unattended(u)));
            }
        }
        Self::insert_agent_message_on(&tx, m, None)?;
        let id = tx.last_insert_rowid();
        if let Some(source) = source {
            tx.execute("UPDATE agent_messages SET card_source=?2 WHERE id=?1", params![id, serde_json::to_string(source)?])?;
        }
        if let Some(k) = keep {
            tx.execute("UPDATE agent_messages SET width = ?2 WHERE id = ?1", params![id, k.width])?;
            if let crate::quiet::Carrier::Final(question) = k.carrier {
                anyhow::ensure!(Self::settle_final_on(&tx, question, &crate::agent_reply::FinalDelivery::Agent { msg: id })?,
                    "the final message for {question} was already handled");
            }
        }
        tx.commit()?;
        Ok(Ok(id))
    }

    // ----- quiet messages (src/quiet.rs) -----

    fn count_quiet_agent_on(conn: &Connection, agent: i64, after: i64) -> rusqlite::Result<usize> {
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM agent_messages WHERE to_agent = ?1 AND quiet = 1 AND shown_at IS NULL
             AND expired_at IS NULL AND refused IS NULL AND created_at >= ?2",
            params![agent, after],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as usize)
    }

    /// Agent `agent`'s quiet messages still waiting (never shown, expired or refused) whose send
    /// was checked against a permission mode at least `width` wide (`quiet::width`), oldest
    /// first: what a switch to Antigravity or Codex may hand over as waking messages. A final-message
    /// carrier and an end-of-chain note must never start a turn.
    pub fn waiting_quiet_for_agent(&self, agent: i64, width: i64) -> anyhow::Result<Vec<crate::agents::AgentMessage>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare(&format!(
            "{AGENT_MESSAGE_SELECT} WHERE m.to_agent = ?1 AND m.quiet = 1 AND m.shown_at IS NULL
             AND m.expired_at IS NULL AND m.refused IS NULL AND m.width >= ?2
             AND m.terminal = 0 AND NOT EXISTS (SELECT 1 FROM agent_messages question
                WHERE question.id=m.reply_to AND json_extract(question.final_delivery, '$.agent.msg')=m.id)
             ORDER BY m.id"
        ))?;
        let rows = st.query_map(params![agent, width], Self::row_agent_message)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Quiet message `id` is given up at `at` (marked expired), if it still waits. Whether it did.
    pub fn expire_agent_quiet(&self, id: i64, at: i64, width: i64) -> anyhow::Result<bool> {
        Ok(self.conn.lock().execute(
            "UPDATE agent_messages SET expired_at = ?2 WHERE id = ?1 AND quiet = 1 AND shown_at IS NULL
             AND expired_at IS NULL AND refused IS NULL AND width >= ?3 AND created_at >= ?4",
            params![id, at, width, crate::quiet::after(at)],
        )? == 1)
    }

    /// Quiet message `id`, given up by `expire_agent_quiet`, waits again (its new send failed).
    pub fn unexpire_agent_quiet(&self, id: i64) -> anyhow::Result<()> {
        self.conn.lock().execute(
            "UPDATE agent_messages SET expired_at = NULL WHERE id = ?1 AND quiet = 1 AND shown_at IS NULL", params![id])?;
        Ok(())
    }

    /// A session's quiet messages for its run `run` (those for an earlier run never count).
    fn count_quiet_session_on(conn: &Connection, session: SessionId, after: i64, run: u64) -> rusqlite::Result<usize> {
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM quiet_messages WHERE to_session = ?1 AND shown_at IS NULL AND dropped IS NULL
             AND created_at >= ?2 AND to_run = ?3",
            params![session, after, run as i64],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as usize)
    }

    /// Quiet messages waiting for a turn of `session` (and of its agent `agent`) on run `run`:
    /// created at or after `after`, never shown, kept for a receiver at least as wide as `width`
    /// (a wider run doesn't take them), and not offered at or after `offered_before` unless to an
    /// older run (an offer to an older run is never confirmed, so a newer run takes it at once;
    /// a newer run's offer is never taken by an older one). A session's only for run `run`.
    fn quiet_waiting_on(
        conn: &Connection,
        agent: Option<i64>,
        session: SessionId,
        after: i64,
        offered_before: i64,
        run: u64,
        width: i64,
    ) -> rusqlite::Result<(Vec<crate::agents::AgentMessage>, Vec<crate::quiet::SessionQuiet>)> {
        let run = run as i64;
        let mut agent_rows = Vec::new();
        if let Some(agent) = agent {
            let mut st = conn.prepare(&format!(
                "{AGENT_MESSAGE_SELECT} WHERE m.to_agent = ?1 AND m.quiet = 1 AND m.shown_at IS NULL
                 AND m.expired_at IS NULL AND m.refused IS NULL AND m.created_at >= ?2 AND m.width >= ?5
                 AND (m.offered_at IS NULL OR m.offered_at < ?3 OR IFNULL(m.offered_run, -1) < ?4) ORDER BY m.id"
            ))?;
            let rows = st.query_map(params![agent, after, offered_before, run, width], Self::row_agent_message)?;
            agent_rows = rows.collect::<Result<_, _>>()?;
        }
        let mut st = conn.prepare(&format!(
            "{SESSION_QUIET_SELECT} WHERE to_session = ?1 AND shown_at IS NULL AND dropped IS NULL
             AND created_at >= ?2 AND to_run = ?4 AND width >= ?5
             AND (offered_at IS NULL OR offered_at < ?3 OR IFNULL(offered_run, -1) < ?4) ORDER BY id",
        ))?;
        let rows = st.query_map(params![session, after, offered_before, run, width], Self::row_session_quiet)?;
        Ok((agent_rows, rows.collect::<Result<_, _>>()?))
    }

    fn row_session_quiet(r: &Row) -> rusqlite::Result<crate::quiet::SessionQuiet> {
        let origin: String = r.get(4)?;
        Ok(crate::quiet::SessionQuiet {
            id: r.get(0)?,
            to_session: r.get::<_, i64>(1)? as SessionId,
            from: r.get(2)?,
            from_session: r.get::<_, Option<i64>>(3)?.map(|v| v as SessionId),
            origin: crate::agents::Origin::parse(&origin).unwrap_or(crate::agents::Origin::Webhook),
            hop: r.get::<_, i64>(5)?.clamp(0, u32::MAX as i64) as u32,
            text: r.get(6)?,
            created_at: r.get(7)?,
            shown_at: r.get(8)?,
            dropped: r.get(9)?,
            reply_to: r.get(10)?,
            to_run: r.get::<_, i64>(11)?.max(0) as u64,
            width: r.get(12)?,
            late_reply_to: r.get(13)?,
            terminal: r.get(14)?,
        })
    }

    /// How many quiet messages wait for `session`'s next turn on run `run` (its agent `agent`'s
    /// included, whatever run takes them; a session's only for that run).
    pub fn quiet_count(&self, agent: Option<i64>, session: SessionId, run: Option<u64>, after: i64) -> anyhow::Result<usize> {
        let conn = self.conn.lock();
        let a = match agent {
            Some(agent) => Self::count_quiet_agent_on(&conn, agent, after)?,
            None => 0,
        };
        let s = match run {
            Some(run) => Self::count_quiet_session_on(&conn, session, after, run)?,
            None => 0,
        };
        Ok(a + s)
    }

    /// How many quiet messages wait for agent `agent`'s next turn, whatever its session.
    pub fn quiet_count_agent(&self, agent: i64, after: i64) -> anyhow::Result<usize> {
        Ok(Self::count_quiet_agent_on(&self.conn.lock(), agent, after)?)
    }

    /// Does a quiet message of origin `origin` wait for `agent`?
    pub fn quiet_has_origin(&self, agent: i64, origin: crate::agents::Origin, after: i64) -> anyhow::Result<bool> {
        Ok(self.conn.lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_messages WHERE to_agent = ?1 AND quiet = 1 AND shown_at IS NULL
             AND expired_at IS NULL AND refused IS NULL AND created_at >= ?2 AND origin = ?3)",
            params![agent, after, origin.as_str()],
            |r| r.get(0),
        )?)
    }

    /// `POST /quiet/take` in one transaction: the messages waiting for a turn of `session` run
    /// `run` of width `width` (`quiet_waiting_on`), of which `choose` picks some (`Shown`) and
    /// says what else to save: the attribution record, JSON (`Some`: the turn's provenance
    /// changed). The picked are marked offered to `run` at `now` and the attribution saved with
    /// them, so two takes can't offer one message twice and a turn never has the messages
    /// without their provenance.
    #[allow(clippy::too_many_arguments)]
    pub fn take_quiet<R>(
        &self,
        agent: Option<i64>,
        session: SessionId,
        after: i64,
        offered_before: i64,
        run: u64,
        width: i64,
        now: i64,
        choose: impl FnOnce(&[crate::agents::AgentMessage], &[crate::quiet::SessionQuiet]) -> Option<(crate::quiet::Shown, R, Option<String>)>,
    ) -> anyhow::Result<Option<(crate::quiet::Shown, R)>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let (agent_rows, session_rows) = Self::quiet_waiting_on(&tx, agent, session, after, offered_before, run, width)?;
        if agent_rows.is_empty() && session_rows.is_empty() {
            return Ok(None);
        }
        let Some((shown, r, attribution)) = choose(&agent_rows, &session_rows) else { return Ok(None) };
        if shown.is_empty() {
            return Ok(None);
        }
        Self::offer_quiet_on(&tx, &shown.agent, &shown.session, now, run)?;
        if let Some(json) = attribution {
            tx.execute("INSERT INTO runtime_state(key,record) VALUES ('agent-attribution',?1)
                ON CONFLICT(key) DO UPDATE SET record=excluded.record", [json])?;
        }
        tx.commit()?;
        Ok(Some((shown, r)))
    }

    fn offer_quiet_on(tx: &Connection, agent_ids: &[i64], session_ids: &[i64], at: i64, run: u64) -> rusqlite::Result<()> {
        for id in agent_ids {
            tx.execute("UPDATE agent_messages SET offered_at = ?2, offered_run = ?3 WHERE id = ?1 AND quiet = 1 AND shown_at IS NULL",
                params![id, at, run as i64])?;
        }
        for id in session_ids {
            tx.execute("UPDATE quiet_messages SET offered_at = ?2, offered_run = ?3 WHERE id = ?1 AND shown_at IS NULL",
                params![id, at, run as i64])?;
        }
        Ok(())
    }

    /// Tests: mark these quiet messages offered to run `run` at `at`.
    #[cfg(test)]
    pub fn offer_quiet(&self, agent_ids: &[i64], session_ids: &[i64], at: i64, run: u64) -> anyhow::Result<()> {
        Ok(Self::offer_quiet_on(&self.conn.lock(), agent_ids, session_ids, at, run)?)
    }

    /// Of `ids`, the quiet messages that were offered to run `run` of `session` (agent messages:
    /// to its agent `agent`) and aren't shown, expired or dropped: what a later hook of that run
    /// may confirm.
    pub fn quiet_offered(&self, agent: Option<i64>, session: SessionId, ids: &crate::quiet::Shown, run: u64)
        -> anyhow::Result<crate::quiet::Shown> {
        let conn = self.conn.lock();
        let run = run as i64;
        let mut out = crate::quiet::Shown::default();
        if let Some(agent) = agent {
            for id in &ids.agent {
                let row = conn.query_row(
                    "SELECT origin, hop, terminal FROM agent_messages WHERE id = ?1 AND to_agent = ?2 AND quiet = 1
                     AND offered_run = ?3 AND shown_at IS NULL AND expired_at IS NULL AND refused IS NULL",
                    params![id, agent, run], |r| quiet_route(r, 0)).optional()?;
                if let Some(route) = row {
                    out.agent.push(*id);
                    out.routes.extend(route);
                }
            }
        }
        for id in &ids.session {
            let row = conn.query_row(
                "SELECT origin, hop, terminal FROM quiet_messages WHERE id = ?1 AND to_session = ?2
                 AND offered_run = ?3 AND shown_at IS NULL AND dropped IS NULL",
                params![id, session, run], |r| quiet_route(r, 0)).optional()?;
            if let Some(route) = row {
                out.session.push(*id);
                out.routes.extend(route);
            }
        }
        Ok(out)
    }

    /// Every quiet message offered to run `run` of `session` (agent messages: to its agent
    /// `agent`) that no hook has confirmed shown yet, and that hasn't expired or been dropped:
    /// what any prompt of that run may have in front of it.
    pub fn quiet_offered_run(&self, agent: Option<i64>, session: SessionId, run: u64) -> anyhow::Result<crate::quiet::Shown> {
        let conn = self.conn.lock();
        let run = run as i64;
        let mut out = crate::quiet::Shown::default();
        if let Some(agent) = agent {
            let mut st = conn.prepare("SELECT id, origin, hop, terminal FROM agent_messages WHERE to_agent = ?1 AND quiet = 1
                AND offered_run = ?2 AND shown_at IS NULL AND expired_at IS NULL AND refused IS NULL ORDER BY id")?;
            let rows = st.query_map(params![agent, run], |r| Ok((r.get(0)?, quiet_route(r, 1)?)))?;
            for row in rows {
                let (id, route) = row?;
                out.agent.push(id);
                out.routes.extend(route);
            }
        }
        let mut st = conn.prepare("SELECT id, origin, hop, terminal FROM quiet_messages WHERE to_session = ?1
            AND offered_run = ?2 AND shown_at IS NULL AND dropped IS NULL ORDER BY id")?;
        let rows = st.query_map(params![session, run], |r| Ok((r.get(0)?, quiet_route(r, 1)?)))?;
        for row in rows {
            let (id, route) = row?;
            out.session.push(id);
            out.routes.extend(route);
        }
        Ok(out)
    }

    /// Confirmation: never for a row that expired or was dropped meanwhile (`expire_quiet` skips
    /// rows a turn has in hand, so only an offer older than that loses).
    fn mark_quiet_shown_on(tx: &rusqlite::Transaction, shown: &crate::quiet::Shown, run: u64, at: i64) -> rusqlite::Result<()> {
        for id in &shown.agent {
            Self::confirm_agent_offer_on(tx, *id, run, at)?;
        }
        for id in &shown.session {
            tx.execute("UPDATE quiet_messages SET shown_at = ?2 WHERE id = ?1 AND shown_at IS NULL AND dropped IS NULL",
                params![id, at])?;
        }
        Ok(())
    }

    fn confirm_agent_offer_on(conn: &Connection, id: i64, run: u64, at: i64) -> rusqlite::Result<bool> {
        Ok(conn.execute("UPDATE agent_messages SET shown_at = ?2, delivered_at = COALESCE(delivered_at, ?2)
            WHERE id = ?1 AND offered_run = ?3 AND quiet = 1 AND shown_at IS NULL AND expired_at IS NULL
            AND refused IS NULL", params![id, at, run as i64])? == 1)
    }

    /// An explicit reply confirms receipt just as the receiving run's next hook would.
    pub fn confirm_agent_offer(&self, id: i64, run: u64) -> anyhow::Result<bool> {
        Ok(Self::confirm_agent_offer_on(&self.conn.lock(), id, run, now_ms())?)
    }

    /// Keep a quiet message for an ordinary session's run `q.to_run`, unless `cap` already wait
    /// for that run (counted from `after`): then `Err(count)`. A late reply (`q.late_reply_to`)
    /// is kept once per session: if it is there already, that row's id. Ordinary sends never
    /// match an earlier row.
    pub fn insert_quiet_session_capped(&self, q: &crate::quiet::SessionQuiet, after: i64, cap: usize,
        final_for: Option<i64>) -> anyhow::Result<Result<i64, usize>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        if let Some(late) = q.late_reply_to
            && let Some(c) = Self::quiet_session_carrier_on(&tx, q.to_session, late)?
        {
            return Ok(Ok(c.id));
        }
        let n = Self::count_quiet_session_on(&tx, q.to_session, after, q.to_run)?;
        if n >= cap {
            return Ok(Err(n));
        }
        tx.execute(
            "INSERT INTO quiet_messages (to_session, from_label, from_session, origin, hop, text, created_at, to_run,
                width, reply_to, late_reply_to, terminal)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![q.to_session, q.from, q.from_session, q.origin.as_str(), q.hop, q.text, q.created_at,
                q.to_run as i64, q.width, q.reply_to, q.late_reply_to, q.terminal],
        )?;
        let id = tx.last_insert_rowid();
        if let Some(question) = final_for {
            anyhow::ensure!(Self::settle_final_on(&tx, question, &crate::agent_reply::FinalDelivery::Session { quiet_id: id })?,
                "the final message for {question} was already handled");
        }
        tx.commit()?;
        Ok(Ok(id))
    }

    fn quiet_session_carrier_on(conn: &Connection, session: SessionId, late_reply_to: i64)
        -> rusqlite::Result<Option<crate::quiet::SessionQuiet>> {
        conn.query_row(&format!("{SESSION_QUIET_SELECT} WHERE to_session = ?1 AND late_reply_to = ?2"),
            params![session, late_reply_to], Self::row_session_quiet).optional()
    }

    /// The quiet message that carries message `late_reply_to`'s late reply to session `session`,
    /// if one was kept, whatever became of it (src/agent_reply.rs recovery, the log's status).
    pub fn quiet_session_carrier(&self, session: SessionId, late_reply_to: i64) -> anyhow::Result<Option<crate::quiet::SessionQuiet>> {
        Ok(Self::quiet_session_carrier_on(&self.conn.lock(), session, late_reply_to)?)
    }

    /// The message whose late reply quiet session message `id` carries, if it carries one.
    pub fn quiet_session_late_reply(&self, id: i64) -> anyhow::Result<Option<i64>> {
        Ok(self.conn.lock().query_row("SELECT late_reply_to FROM quiet_messages WHERE id = ?1", [id], |r| r.get(0))
            .optional()?.flatten())
    }

    /// Quiet messages created before `before` and never shown are expired at `at`, except those
    /// offered at or after `offered_before` (a turn has them in hand: its hook confirms them).
    /// Agent messages keep their row, marked; a session's are marked dropped. Returns the agent
    /// messages expired, and the messages whose late replies the session rows expired carried
    /// (`None` for an ordinary one), to publish.
    pub fn expire_quiet(&self, before: i64, offered_before: i64, at: i64) -> anyhow::Result<(Vec<i64>, Vec<Option<i64>>)> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let ids: Vec<i64> = {
            let mut st = tx.prepare("SELECT id FROM agent_messages WHERE quiet = 1 AND shown_at IS NULL
                AND expired_at IS NULL AND refused IS NULL AND created_at < ?1
                AND (offered_at IS NULL OR offered_at < ?2)")?;
            let rows = st.query_map(params![before, offered_before], |r| r.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        for id in &ids {
            tx.execute("UPDATE agent_messages SET expired_at = ?2 WHERE id = ?1", params![id, at])?;
        }
        let sessions: Vec<Option<i64>> = {
            let mut st = tx.prepare("UPDATE quiet_messages SET dropped = 'expired' WHERE shown_at IS NULL AND dropped IS NULL
                AND created_at < ?1 AND (offered_at IS NULL OR offered_at < ?2) RETURNING late_reply_to")?;
            let rows = st.query_map(params![before, offered_before], |r| r.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        tx.commit()?;
        Ok((ids, sessions))
    }

    /// Session `session`'s waiting quiet messages are dropped with reason `why`: all of them, or
    /// with `keep` those of every run but that one. Returns the messages whose late replies the
    /// dropped rows carried (`None` for an ordinary one).
    pub fn drop_quiet_session(&self, session: SessionId, keep: Option<u64>, why: &str) -> anyhow::Result<Vec<Option<i64>>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare(
            "UPDATE quiet_messages SET dropped = ?2 WHERE to_session = ?1 AND shown_at IS NULL AND dropped IS NULL
             AND to_run IS NOT ?3 RETURNING late_reply_to",
        )?;
        let rows = st.query_map(params![session, why, keep.map(|r| r as i64)], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Retention for refused messages: drop those created before `before`, and all but the
    /// newest `keep`. Delivered messages are never pruned. Returns the rows deleted.
    pub fn prune_refused_agent_messages(&self, before: i64, keep: usize) -> anyhow::Result<usize> {
        Ok(self.conn.lock().execute(
            "DELETE FROM agent_messages WHERE refused IS NOT NULL AND (created_at < ?1 OR id NOT IN (
                SELECT id FROM agent_messages WHERE refused IS NOT NULL ORDER BY id DESC LIMIT ?2))",
            params![before, keep as i64],
        )?)
    }

    /// A message that was never delivered (the send failed): it must not count toward the cap.
    pub fn delete_agent_message(&self, id: i64) -> anyhow::Result<()> {
        self.conn.lock().execute("DELETE FROM agent_messages WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Commit attribution, reply, resume ID, session state and inbox checkpoint together.
    /// A crash cannot leave a saved reply eligible for attribution to a later message.
    pub fn commit_hook(
        &self,
        attribution: &impl serde::Serialize,
        reply: Option<(i64, &str)>,
        agent: Option<&crate::agents::Agent>,
        cursor: Option<&HookCursor>,
        session: Option<(&SessionInfo, &HookSession)>,
        shown: Option<&crate::quiet::Shown>,
    ) -> anyhow::Result<()> {
        let mut connection = self.conn.lock();
        let tx = connection.transaction()?;
        if let Some(shown) = shown {
            Self::mark_quiet_shown_on(&tx, shown, session.map_or(0, |(_, s)| s.generation), now_ms())?;
        }
        if let Some((id, reply)) = reply {
            tx.execute("UPDATE agent_messages SET reply=?2, replied_at=?3,
                final_delivery=CASE WHEN from_session IS NOT NULL THEN '\"pending\"' END WHERE id=?1 AND reply IS NULL",
                params![id, reply, now_ms()])?;
        }
        if let Some(agent) = agent {
            tx.execute("UPDATE agents SET channel_id=?2, session_id=?3, resume_id=?4 WHERE id=?1",
                params![agent.id, agent.channel_id, agent.session_id, agent.resume_id])?;
            if agent.kind == SessionKind::Codex {
                confirm_codex_agent_thread(&tx, agent.id, agent.resume_id.as_deref())?;
            }
        }
        tx.execute("INSERT INTO runtime_state(key,record) VALUES ('agent-attribution',?1)
            ON CONFLICT(key) DO UPDATE SET record=excluded.record", [serde_json::to_string(attribution)?])?;
        if let Some(cursor) = cursor {
            tx.execute("INSERT INTO runtime_state(key,record) VALUES ('hook-inbox-cursor',?1)
                ON CONFLICT(key) DO UPDATE SET record=excluded.record", [serde_json::to_string(cursor)?])?;
        }
        if let Some((info, runtime)) = session {
            tx.execute("UPDATE sessions SET state=?2, state_detail=?3, state_since=?4, last_turn_at=?5 WHERE id=?1",
                params![info.id, info.state.as_str(), info.state_detail, info.state_since, info.last_turn_at])?;
            tx.execute("INSERT INTO runtime_state(key,record) VALUES (?1,?2)
                ON CONFLICT(key) DO UPDATE SET record=excluded.record",
                params![format!("hook-session:{}", info.id), serde_json::to_string(runtime)?])?;
            if let Some(args) = &runtime.extra_args {
                tx.execute("UPDATE sessions SET extra_args = ?2 WHERE id = ?1",
                    params![info.id, serde_json::to_string(args)?])?;
            }
            if let Some(thread) = &runtime.tab_thread {
                save_codex_thread(&tx, info.id, thread.as_ref())?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// A Codex tab's saved thread (`CodexThread`), if any.
    pub fn codex_thread(&self, session: SessionId) -> anyhow::Result<Option<CodexThread>> {
        self.load_runtime(&codex_thread_key(session))
    }

    /// Save (None: forget) a Codex tab's thread.
    pub fn set_codex_thread(&self, session: SessionId, thread: Option<&CodexThread>) -> anyhow::Result<()> {
        save_codex_thread(&self.conn.lock(), session, thread)
    }

    pub fn load_hook_session(&self, id: SessionId, generation: u64) -> anyhow::Result<Option<HookSession>> {
        Ok(self.load_runtime::<HookSession>(&format!("hook-session:{id}"))?
            .filter(|saved| saved.generation == generation))
    }

    /// Mark message `id` as typed into an agent whose prompt cache had likely expired. False
    /// when it was marked already (a prompt submitted again after a retry) or is gone.
    pub fn set_agent_message_cold(&self, id: i64, idle_ms: i64) -> anyhow::Result<bool> {
        Ok(self.conn.lock().execute("UPDATE agent_messages SET cold_idle_ms=?2 WHERE id=?1 AND cold_idle_ms IS NULL",
            params![id, idle_ms])? == 1)
    }

    /// A message taken back before it was submitted (the spend caps): kept in the log with the
    /// reason, counted toward no cap.
    /// A queued message was refused before it was typed in. When it carried another message's
    /// late reply (src/agent_reply.rs), that reply is marked refused too: returns that message's
    /// id, to publish.
    pub fn set_agent_message_refused(&self, id: i64, why: &str) -> anyhow::Result<Option<i64>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        if tx.execute("UPDATE agent_messages SET refused=?2 WHERE id=?1 AND reply IS NULL", params![id, why])? == 0 {
            return Ok(None);
        }
        let answered: Option<(i64, String)> = tx
            .query_row(
                "SELECT o.id, o.answer FROM agent_messages c JOIN agent_messages o ON o.id = c.reply_to
                 WHERE c.id = ?1 AND o.answer IS NOT NULL",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let mut changed = None;
        if let Some((orig, raw)) = answered
            && let Ok(mut a) = serde_json::from_str::<crate::agent_reply::Answer>(&raw)
            && a.msg == Some(id)
        {
            a.status = crate::agent_reply::AnswerStatus::Refused;
            a.note = Some(format!("not delivered: message {id}, which carried it, was refused before it was typed in: {why}"));
            tx.execute("UPDATE agent_messages SET answer = ?2 WHERE id = ?1", params![orig, serde_json::to_string(&a)?])?;
            changed = Some(orig);
        }
        tx.commit()?;
        Ok(changed)
    }

    pub fn set_agent_message_reply(&self, id: i64, reply: &str, at: i64) -> anyhow::Result<()> {
        self.conn.lock().execute(
            "UPDATE agent_messages SET reply = ?2, replied_at = ?3 WHERE id = ?1",
            params![id, reply, at],
        )?;
        Ok(())
    }

    /// Settle the final message once. For a quiet note this runs inside its insert transaction.
    fn settle_final_on(conn: &Connection, id: i64, delivery: &crate::agent_reply::FinalDelivery) -> anyhow::Result<bool> {
        Ok(conn.execute("UPDATE agent_messages SET final_delivery=?2 WHERE id=?1 AND final_delivery='\"pending\"'",
            params![id, serde_json::to_string(delivery)?])? == 1)
    }

    pub fn settle_final(&self, id: i64, delivery: &crate::agent_reply::FinalDelivery) -> anyhow::Result<bool> {
        Self::settle_final_on(&self.conn.lock(), id, delivery)
    }

    /// Message `id` was typed into its agent at `at` (the first time counts).
    pub fn set_agent_message_delivered(&self, id: i64, at: i64) -> anyhow::Result<()> {
        self.conn.lock().execute(
            "UPDATE agent_messages SET delivered_at = ?2 WHERE id = ?1 AND delivered_at IS NULL",
            params![id, at],
        )?;
        Ok(())
    }

    pub fn agent_message_delivered_at(&self, id: i64) -> anyhow::Result<Option<i64>> {
        Ok(self.conn.lock()
            .query_row("SELECT delivered_at FROM agent_messages WHERE id = ?1", [id], |r| r.get(0))
            .optional()?
            .flatten())
    }

    /// Keep the late reply to message `id` (src/agent_reply.rs), once: false when it has one
    /// already, was refused, or is gone.
    pub fn set_agent_answer(&self, id: i64, answer: &crate::agent_reply::Answer) -> anyhow::Result<bool> {
        Ok(self.conn.lock().execute(
            "UPDATE agent_messages SET answer = ?2 WHERE id = ?1 AND answer IS NULL AND refused IS NULL",
            params![id, serde_json::to_string(answer)?],
        )? == 1)
    }

    /// Change message `id`'s late reply with `edit`, only while its status is one of `from`
    /// (read and written in one transaction, so two callers can't both take it). Returns it
    /// before and after the change; None when it has no reply or its status is another.
    pub fn update_agent_answer(
        &self,
        id: i64,
        from: &[crate::agent_reply::AnswerStatus],
        edit: impl FnOnce(&mut crate::agent_reply::Answer),
    ) -> anyhow::Result<Option<(crate::agent_reply::Answer, crate::agent_reply::Answer)>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let changed = Self::update_agent_answer_on(&tx, id, from, edit)?;
        tx.commit()?;
        Ok(changed)
    }

    /// How the delivery of message `id`'s late reply ended (`done`), with what the hop limit did to
    /// it (`alert`): the row for the card and the timeline entries. In one transaction, and only for
    /// the delivery that is under way, so whoever finishes it, and however often a restart cuts it
    /// off, the human hears of it once. Returns the entries to show in open windows. None: someone
    /// else finished it, and nothing changed.
    pub fn settle_agent_answer(&self, id: i64, done: &crate::agent_reply::Answer, alert: Option<&crate::blocked::Alert>)
        -> anyhow::Result<Option<Vec<crate::model::Event>>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        if Self::update_agent_answer_on(&tx, id, &[crate::agent_reply::AnswerStatus::Delivering], |a| *a = done.clone())?.is_none() {
            return Ok(None);
        }
        let told = alert.map(|a| Self::record_alert_on(&tx, a)).transpose()?.unwrap_or_default();
        tx.commit()?;
        Ok(Some(told))
    }

    fn update_agent_answer_on(
        tx: &Connection,
        id: i64,
        from: &[crate::agent_reply::AnswerStatus],
        edit: impl FnOnce(&mut crate::agent_reply::Answer),
    ) -> anyhow::Result<Option<(crate::agent_reply::Answer, crate::agent_reply::Answer)>> {
        let raw: Option<String> = tx
            .query_row("SELECT answer FROM agent_messages WHERE id = ?1", [id], |r| r.get(0))
            .optional()?
            .flatten();
        let Some(before) = raw.and_then(|s| serde_json::from_str::<crate::agent_reply::Answer>(&s).ok()) else {
            return Ok(None);
        };
        if !from.contains(&before.status) {
            return Ok(None);
        }
        let mut after = before.clone();
        edit(&mut after);
        if after != before {
            tx.execute("UPDATE agent_messages SET answer = ?2 WHERE id = ?1", params![id, serde_json::to_string(&after)?])?;
        }
        Ok(Some((before, after)))
    }

    /// Messages whose late reply hasn't reached its asker yet (a restart came between storing it
    /// and delivering it), oldest first.
    pub fn unfinished_agent_answers(&self) -> anyhow::Result<Vec<i64>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare(
            "SELECT id FROM agent_messages WHERE answer IS NOT NULL
             AND json_extract(answer, '$.status') IN ('pending', 'delivering') ORDER BY id",
        )?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Snapshot final-message work independently: the same question may acquire a new
    /// explicit reply after startup, while its final delivery is being resumed.
    pub fn pending_final_messages(&self) -> anyhow::Result<Vec<i64>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare("SELECT id FROM agent_messages WHERE final_delivery='\"pending\"' ORDER BY id")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The message that carried a late reply to an agent: to `to_agent`, answering `reply_to`,
    /// from `from`, with exactly `text` (which names the message answered, and a message takes
    /// one late reply: no clock is needed to tell it apart).
    pub fn find_answer_delivery(&self, to_agent: i64, reply_to: i64, from: &str, text: &str) -> anyhow::Result<Option<i64>> {
        Ok(self.conn.lock().query_row(
            "SELECT id FROM agent_messages WHERE to_agent = ?1 AND reply_to = ?2 AND from_label = ?3
             AND text = ?4 ORDER BY id DESC LIMIT 1",
            params![to_agent, reply_to, from, text],
            |r| r.get(0),
        ).optional()?)
    }

    /// The sender of the parent message, looked up only for a hop-limit refusal.
    pub fn hop_sender(&self, route: crate::agents::Route) -> Option<String> {
        if route.hop <= crate::mcp::guard::max_agent_hops(route.origin) { return None; }
        let id = route.reply_to?;
        self.conn.lock().query_row("SELECT from_label FROM agent_messages WHERE id = ?1", [id], |row| row.get(0)).ok()
    }

    /// Daily-cap usage for a delivery, or None if its parent was sent by the receiver.
    /// Agent sessions carry their agent's name in the envelope across session restarts
    /// (see `agents::sender_label`). A reused name belongs to the newer agent only from
    /// its creation. A sessionless sender such as the human can also share an agent's name.
    fn daily_cap_usage_on(conn: &Connection, agent_id: i64, since: i64, reply_to: Option<i64>) -> rusqlite::Result<Option<DailyUsage>> {
        conn.query_row(
            "WITH own_messages AS NOT MATERIALIZED (
                 SELECT sent.id FROM agent_messages sent JOIN agents a ON a.name = sent.from_label
                 WHERE a.id = ?1 AND sent.from_session IS NOT NULL
                   AND sent.created_at >= a.created_at
             )
             SELECT COUNT(*), COALESCE(MIN(received.created_at), 0) FROM agent_messages received
             WHERE received.to_agent = ?1 AND received.created_at >= ?2 AND received.refused IS NULL
               AND NOT EXISTS (SELECT 1 FROM own_messages WHERE id = received.reply_to)
             HAVING NOT EXISTS (SELECT 1 FROM own_messages WHERE id = ?3)",
            params![agent_id, since, reply_to], |r| Ok(DailyUsage { count: r.get(0)?, oldest: r.get(1)? }),
        ).optional()
    }

    /// The count to check before delivery. An answer to the agent's own message uses no allowance.
    pub fn daily_cap_usage_for(&self, agent_id: i64, since: i64, reply_to: Option<i64>) -> anyhow::Result<DailyUsage> {
        Ok(Self::daily_cap_usage_on(&self.conn.lock(), agent_id, since, reply_to)?.unwrap_or_default())
    }

    /// New messages delivered since the cutoff, excluding answers to this agent's own messages.
    #[cfg(test)]
    pub fn count_agent_messages_since(&self, agent_id: i64, since: i64) -> anyhow::Result<usize> {
        Ok(self.daily_cap_usage_for(agent_id, since, None)?.count)
    }

    fn count_unattended_on(conn: &Connection, agent_id: i64, since: i64) -> rusqlite::Result<usize> {
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM agent_messages WHERE to_agent = ?1 AND created_at >= ?2 AND refused IS NULL
             AND origin != 'human'",
            params![agent_id, since],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as usize)
    }

    /// Unattended (scheduled or triggered: origin other than `human`) messages delivered to
    /// `agent_id` since `since`: the unattended daily cap.
    pub fn count_unattended_since(&self, agent_id: i64, since: i64) -> anyhow::Result<usize> {
        Ok(Self::count_unattended_on(&self.conn.lock(), agent_id, since)?)
    }

    /// The newest message to `agent_id` from sender `from` created at or after `since`: a
    /// schedule run whose delivery happened just before a restart finds its message again.
    pub fn find_agent_message_from(&self, agent_id: i64, from: &str, since: i64) -> anyhow::Result<Option<i64>> {
        Ok(self.conn.lock().query_row(
            "SELECT id FROM agent_messages WHERE to_agent = ?1 AND from_label = ?2 AND created_at >= ?3
             AND refused IS NULL ORDER BY id DESC LIMIT 1",
            params![agent_id, from, since],
            |r| r.get(0),
        ).optional()?)
    }

    // ----- schedules (src/schedules/) -----

    pub fn load_schedules(&self) -> anyhow::Result<Vec<crate::schedules::Schedule>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare("SELECT id, agent_id, record FROM schedules ORDER BY id")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (id, agent_id, record) = row?;
            match serde_json::from_str::<crate::schedules::Schedule>(&record) {
                Ok(mut s) => {
                    s.id = id;
                    s.agent_id = agent_id;
                    out.push(s);
                }
                Err(e) => tracing::warn!(schedule = id, "unreadable schedule record, ignored: {e}"),
            }
        }
        Ok(out)
    }

    pub fn insert_schedule(&self, s: &crate::schedules::Schedule) -> anyhow::Result<i64> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO schedules (agent_id, record, created_at) VALUES (?1, ?2, ?3)",
            params![s.agent_id, serde_json::to_string(s)?, s.created_at],
        )?;
        Ok(conn.last_insert_rowid())
    }

    fn save_schedule_on(conn: &Connection, s: &crate::schedules::Schedule) -> anyhow::Result<()> {
        let n = conn.execute("UPDATE schedules SET record = ?2 WHERE id = ?1", params![s.id, serde_json::to_string(s)?])?;
        anyhow::ensure!(n == 1, "schedule {} was removed", s.id);
        Ok(())
    }

    pub fn save_schedule(&self, s: &crate::schedules::Schedule) -> anyhow::Result<()> {
        Self::save_schedule_on(&self.conn.lock(), s)
    }

    /// Several schedules in one transaction: all saved, or none (approving a proposal and pausing
    /// the schedule it replaces).
    pub fn save_schedules(&self, list: &[crate::schedules::Schedule]) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        for s in list {
            Self::save_schedule_on(&tx, s)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The schedule and its runs.
    pub fn delete_schedule(&self, id: i64) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM schedule_runs WHERE schedule_id = ?1", [id])?;
        tx.execute("DELETE FROM schedules WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    /// Save `s` (its slot moved on) and record `run` for one of its slots, together. `Ok(None)`:
    /// that slot already has a run (claimed before a crash or a clock change): nothing is
    /// recorded, only the schedule is saved.
    pub fn claim_run(&self, s: &crate::schedules::Schedule, run: &crate::schedules::Run) -> anyhow::Result<Option<i64>> {
        Ok(self.claim_run_with_child(s, run, None)?.map(|(id, _)| id))
    }

    /// `claim_run`, and for a run that ends as it is claimed (a refusal), the "Then…" step it
    /// starts (`child`, its `parent` set to the new run), in the same transaction. Returns the
    /// run's id and the step's.
    pub fn claim_run_with_child(&self, s: &crate::schedules::Schedule, run: &crate::schedules::Run,
        child: Option<&crate::schedules::Run>) -> anyhow::Result<Option<(i64, Option<i64>)>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let n = Self::insert_run_on(&tx, run, "INSERT OR IGNORE")?;
        let id = (n == 1).then(|| tx.last_insert_rowid());
        Self::save_schedule_on(&tx, s)?;
        let mut child_id = None;
        if let Some(id) = id {
            if let Some(c) = child {
                Self::insert_run_on(&tx, &crate::schedules::Run { parent: Some(id), ..c.clone() }, "INSERT")?;
                child_id = Some(tx.last_insert_rowid());
            }
            Self::prune_runs_on(&tx, run.schedule_id, crate::schedules::RUNS_KEEP)?;
        }
        tx.commit()?;
        Ok(id.map(|id| (id, child_id)))
    }

    /// Record how run `run` ended and the "Then…" step it starts, together (a restart in between
    /// can't lose the step: a pending step is picked up like any pending run). A run's step is
    /// recorded once, together with its schedule's completed count. None if already finished.
    pub fn finish_run_with_child(&self, run: &crate::schedules::Run, child: Option<&crate::schedules::Run>,
        counted: Option<&crate::schedules::Schedule>) -> anyhow::Result<Option<Option<i64>>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let n = tx.execute(
            "UPDATE schedule_runs SET msg_id = ?2, outcome = ?3, reason = ?4, finished_at = ?5, agent_id = ?6 WHERE id = ?1 AND outcome = 'pending'",
            params![run.id, run.msg_id, run.outcome.as_str(), run.reason, run.finished_at, run.agent_id],
        )?;
        if n == 0 { return Ok(None); }
        if let Some(s) = counted {
            Self::save_schedule_on(&tx, s)?;
        }
        let mut child_id = None;
        if let Some(c) = child {
            let had: i64 = tx.query_row("SELECT COUNT(*) FROM schedule_runs WHERE parent_run = ?1", [run.id], |r| r.get(0))?;
            if had == 0 {
                Self::insert_run_on(&tx, &crate::schedules::Run { parent: Some(run.id), ..c.clone() }, "INSERT")?;
                child_id = Some(tx.last_insert_rowid());
                Self::prune_runs_on(&tx, run.schedule_id, crate::schedules::RUNS_KEEP)?;
            }
        }
        tx.commit()?;
        Ok(Some(child_id))
    }

    /// Runs of the triggers `schedules` taken up since `since` (scheduler clock) that are going
    /// or reached their agent: the per-note cap (Run now doesn't count).
    pub fn count_trigger_runs_taken(&self, schedules: &[i64], since: i64) -> anyhow::Result<u32> {
        let conn = self.conn.lock();
        let mut total = 0i64;
        for s in schedules {
            total += conn.query_row(
                "SELECT COUNT(*) FROM schedule_runs WHERE schedule_id = ?1 AND kind = 'triggered' AND started_at >= ?2
                 AND (outcome = 'pending' OR msg_id IS NOT NULL)",
                params![s, since],
                |r| r.get::<_, i64>(0),
            )?;
        }
        Ok(total.max(0) as u32)
    }

    fn insert_run_on(conn: &Connection, run: &crate::schedules::Run, verb: &str) -> rusqlite::Result<usize> {
        conn.execute(
            &format!("{verb} INTO schedule_runs (schedule_id, slot, kind, started_at, msg_id, outcome, reason, finished_at,
                parent_run, step, agent_id, event)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)"),
            params![run.schedule_id, run.slot, run.kind.as_str(), run.started_at, run.msg_id, run.outcome.as_str(),
                run.reason, run.finished_at, run.parent, run.step, run.agent_id, run.event],
        )
    }

    /// A run that is no slot of the schedule's timing (Run now, a chain step).
    pub fn insert_run(&self, run: &crate::schedules::Run) -> anyhow::Result<i64> {
        let conn = self.conn.lock();
        Self::insert_run_on(&conn, run, "INSERT")?;
        let id = conn.last_insert_rowid();
        Self::prune_runs_on(&conn, run.schedule_id, crate::schedules::RUNS_KEEP)?;
        Ok(id)
    }

    pub fn update_run(&self, run: &crate::schedules::Run) -> anyhow::Result<()> {
        self.conn.lock().execute(
            "UPDATE schedule_runs SET msg_id = ?2, outcome = ?3, reason = ?4, finished_at = ?5, agent_id = ?6 WHERE id = ?1",
            params![run.id, run.msg_id, run.outcome.as_str(), run.reason, run.finished_at, run.agent_id],
        )?;
        Ok(())
    }

    fn row_run(r: &Row) -> rusqlite::Result<crate::schedules::Run> {
        let kind: String = r.get(3)?;
        let outcome: String = r.get(6)?;
        Ok(crate::schedules::Run {
            id: r.get(0)?,
            schedule_id: r.get(1)?,
            slot: r.get(2)?,
            kind: crate::schedules::RunKind::parse(&kind),
            started_at: r.get(4)?,
            msg_id: r.get(5)?,
            outcome: crate::schedules::Outcome::parse(&outcome),
            reason: r.get(7)?,
            finished_at: r.get(8)?,
            parent: r.get(9)?,
            step: r.get(10)?,
            agent_id: r.get(11)?,
            event: r.get(12)?,
        })
    }

    const RUN_COLUMNS: &str =
        "id, schedule_id, slot, kind, started_at, msg_id, outcome, reason, finished_at, parent_run, step, agent_id, event";

    pub fn run(&self, id: i64) -> anyhow::Result<Option<crate::schedules::Run>> {
        let conn = self.conn.lock();
        Ok(conn.query_row(&format!("SELECT {} FROM schedule_runs WHERE id = ?1", Self::RUN_COLUMNS), [id], Self::row_run)
            .optional()?)
    }

    /// Newest first: runs of `schedule` with id below `before`, at most `limit`.
    pub fn runs(&self, schedule: i64, before: Option<i64>, limit: usize) -> anyhow::Result<Vec<crate::schedules::Run>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare(&format!(
            "SELECT {} FROM schedule_runs WHERE schedule_id = ?1 AND (?2 IS NULL OR id < ?2) ORDER BY id DESC LIMIT ?3",
            Self::RUN_COLUMNS
        ))?;
        let rows = st.query_map(params![schedule, before, limit as i64], Self::row_run)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn pending_runs(&self) -> anyhow::Result<Vec<crate::schedules::Run>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare(&format!(
            "SELECT {} FROM schedule_runs WHERE outcome = 'pending' ORDER BY id",
            Self::RUN_COLUMNS
        ))?;
        let rows = st.query_map([], Self::row_run)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Timed runs of `schedule` (not Run now: the schedule's own cap is about its timing; the
    /// agent's caps also cover Run now) that sent a message and whose slot is in `[from, to)`
    /// (unix ms on the scheduler's clock: the day the run was for, not when its message went out,
    /// so a run sent a little late, or a catch-up after midnight, counts toward its own day),
    /// leaving out message `except` (the one about to be submitted).
    pub fn count_delivered_runs_in(&self, schedule: i64, from: i64, to: i64, except: Option<i64>) -> anyhow::Result<u32> {
        let n: i64 = self.conn.lock().query_row(
            "SELECT COUNT(*) FROM schedule_runs r JOIN agent_messages m ON m.id = r.msg_id
             WHERE r.schedule_id = ?1 AND r.slot >= ?2 AND r.slot < ?3 AND r.kind NOT IN ('manual', 'chain')
               AND (?4 IS NULL OR m.id != ?4)",
            params![schedule, from, to, except],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as u32)
    }

    /// The run whose message is `msg`.
    pub fn run_by_msg(&self, msg: i64) -> anyhow::Result<Option<crate::schedules::Run>> {
        let conn = self.conn.lock();
        Ok(conn.query_row(&format!("SELECT {} FROM schedule_runs WHERE msg_id = ?1", Self::RUN_COLUMNS), [msg], Self::row_run)
            .optional()?)
    }

    /// The newest run of `schedule` below run `before` that sent a message.
    pub fn latest_sent_run(&self, schedule: i64, before: i64) -> anyhow::Result<Option<crate::schedules::Run>> {
        let conn = self.conn.lock();
        Ok(conn.query_row(
            &format!("SELECT {} FROM schedule_runs WHERE schedule_id = ?1 AND id < ?2 AND msg_id IS NOT NULL AND kind != 'chain' ORDER BY id DESC LIMIT 1",
                Self::RUN_COLUMNS),
            params![schedule, before],
            Self::row_run,
        ).optional()?)
    }

    /// Mark run `id`'s reply as put in its note; true only for the first caller.
    pub fn mark_run_noted(&self, id: i64) -> anyhow::Result<bool> {
        Ok(self.conn.lock().execute("UPDATE schedule_runs SET noted = 1 WHERE id = ?1 AND noted = 0", [id])? == 1)
    }

    /// Run `id` no longer has a message (it was never typed and was taken back).
    pub fn clear_run_msg(&self, id: i64) -> anyhow::Result<()> {
        self.conn.lock().execute("UPDATE schedule_runs SET msg_id = NULL WHERE id = ?1", [id])?;
        Ok(())
    }

    /// The newest delivered run of `schedule` (for `{last_run}` / `{last_reply}`), and the newest
    /// one that got a reply, with that reply (`AgentMessage::run_reply`: a `reply` the run took,
    /// else the turn's final message).
    pub fn last_runs_for_prompt(&self, schedule: i64, before_run: i64) -> anyhow::Result<(Option<i64>, Option<String>)> {
        let conn = self.conn.lock();
        let last: Option<i64> = conn.query_row(
            "SELECT slot FROM schedule_runs WHERE schedule_id = ?1 AND id < ?2 AND msg_id IS NOT NULL AND kind != 'chain' ORDER BY id DESC LIMIT 1",
            params![schedule, before_run],
            |r| r.get(0),
        ).optional()?;
        let reply: Option<String> = conn.query_row(
            "SELECT x.reply FROM (
               SELECT r.id, COALESCE(CASE WHEN json_extract(m.answer, '$.status') = 'returned'
                 THEN json_extract(m.answer, '$.text') END, m.reply) AS reply
               FROM schedule_runs r JOIN agent_messages m ON m.id = r.msg_id
               WHERE r.schedule_id = ?1 AND r.id < ?2 AND r.kind != 'chain'
                 AND (m.reply IS NOT NULL OR m.answer IS NOT NULL)
             ) x WHERE x.reply IS NOT NULL ORDER BY x.id DESC LIMIT 1",
            params![schedule, before_run],
            |r| r.get(0),
        ).optional()?;
        Ok((last, reply))
    }

    /// Keep the newest `keep` runs of `schedule`, any still pending, and every run that reached
    /// its agent in the last two days: the daily caps count those, so however many skips and
    /// refusals fill the history, pruning never reopens a cap. Every insert does it.
    fn prune_runs_on(conn: &Connection, schedule: i64, keep: usize) -> rusqlite::Result<usize> {
        let recent = now_ms() - 2 * 86_400_000;
        conn.execute(
            "DELETE FROM schedule_runs WHERE schedule_id = ?1 AND outcome != 'pending'
             AND NOT (msg_id IS NOT NULL AND (started_at >= ?3 OR msg_id IN (SELECT id FROM agent_messages WHERE created_at >= ?3)))
             AND id NOT IN (SELECT id FROM schedule_runs WHERE schedule_id = ?1 ORDER BY id DESC LIMIT ?2)",
            params![schedule, keep as i64, recent],
        )
    }

    // ----- Claude account profile references -----

    pub fn account_profiles(&self) -> anyhow::Result<Vec<crate::account_profiles::AccountProfile>> {
        let conn = self.conn.lock();
        let mut statement = conn.prepare("SELECT id, name, config_dir, enabled, created_at, account_group FROM account_profiles ORDER BY name COLLATE NOCASE, id")?;
        let rows = statement.query_map([], |r| Ok(crate::account_profiles::AccountProfile {
            id: r.get(0)?, name: r.get(1)?, config_dir: r.get(2)?,
            enabled: r.get::<_, i64>(3)? != 0, created_at: r.get(4)?, account_group: r.get(5)?, is_default: false,
        }))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn insert_account_profile(&self, name: &str, config_dir: &str) -> anyhow::Result<i64> {
        let conn = self.conn.lock();
        conn.execute("INSERT INTO account_profiles(name, config_dir, created_at) VALUES (?1, ?2, ?3)",
            params![name, config_dir, now_ms()])
            .context("profile name or directory is already registered")?;
        Ok(conn.last_insert_rowid())
    }

    pub fn update_account_profile(&self, id: i64, name: Option<&str>, enabled: Option<bool>) -> anyhow::Result<()> {
        let changed = self.conn.lock().execute(
            "UPDATE account_profiles SET name=COALESCE(?2, name), enabled=COALESCE(?3, enabled) WHERE id=?1",
            params![id, name, enabled.map(i64::from)],
        )?;
        anyhow::ensure!(changed == 1, "no such account profile: {id}");
        Ok(())
    }

    /// Declare `id` to be on the same account as `with` (None: its own account). Joins `with`'s
    /// group, creating one for both when it has none.
    pub fn set_same_account(&self, id: i64, with: Option<i64>) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let group_of = |tx: &rusqlite::Transaction, p: i64| -> anyhow::Result<Option<String>> {
            tx.query_row("SELECT account_group FROM account_profiles WHERE id=?1", [p], |r| r.get(0))
                .optional()?.with_context(|| format!("no such account profile: {p}"))
        };
        group_of(&tx, id)?;
        let group = match with {
            None => None,
            Some(other) => {
                anyhow::ensure!(other != id, "a profile is always on its own account");
                Some(match group_of(&tx, other)? {
                    Some(g) => g,
                    None => {
                        let g = crate::paths::random_token()[..16].to_string();
                        tx.execute("UPDATE account_profiles SET account_group=?2 WHERE id=?1", params![other, g])?;
                        g
                    }
                })
            }
        };
        tx.execute("UPDATE account_profiles SET account_group=?2 WHERE id=?1", params![id, group])?;
        tx.commit()?;
        Ok(())
    }

    // ----- Claude usage observations (src/usage.rs) -----

    pub fn usage_observations(&self) -> anyhow::Result<Vec<(String, crate::usage::Window, crate::usage::Observation)>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare("SELECT account, window, record FROM usage_observations")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (account, window, record) = row?;
            // An unreadable row is dropped (unknown), never guessed.
            if let (Some(w), Ok(o)) = (crate::usage::Window::from_key(&window), serde_json::from_str(&record)) {
                out.push((account, w, o));
            }
        }
        Ok(out)
    }

    /// Record a Claude run's launch: the configuration folder its reports are filed under.
    /// Replaces the session's previous run.
    pub fn start_usage_run(&self, session: SessionId, generation: u64, config_dir: Option<String>) -> anyhow::Result<()> {
        let run = crate::usage::RunMemory { generation, config_dir, ..Default::default() };
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        // Forget the runs of sessions that no longer exist.
        tx.execute("DELETE FROM usage_runs WHERE session_id NOT IN (SELECT id FROM sessions)", [])?;
        tx.execute("INSERT INTO usage_runs(session_id, record) VALUES (?1, ?2)
            ON CONFLICT(session_id) DO UPDATE SET record=excluded.record", params![session, serde_json::to_string(&run)?])?;
        tx.commit()?;
        Ok(())
    }

    /// Apply one report from run (`session`, `generation`) to the observations of the folder
    /// that run was launched with, in one transaction. A run with no launch record (or another
    /// generation's) is ignored. Returns whether a client-visible observation changed.
    pub fn apply_usage(&self, session: SessionId, generation: u64, report: &crate::usage::Report, now: i64)
        -> anyhow::Result<bool> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let run: Option<crate::usage::RunMemory> = tx.query_row("SELECT record FROM usage_runs WHERE session_id=?1", [session],
            |r| r.get::<_, String>(0)).optional()?.and_then(|j| serde_json::from_str(&j).ok());
        let Some(run) = run.filter(|r| r.generation == generation) else { return Ok(false) };
        let Some(account) = run.config_dir.as_deref().map(crate::usage::folder_key) else { return Ok(false) };
        let mut stored = BTreeMap::new();
        {
            let mut st = tx.prepare("SELECT window, record FROM usage_observations WHERE account=?1")?;
            let rows = st.query_map([&account], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (w, record) = row?;
                if let (Some(w), Ok(o)) = (crate::usage::Window::from_key(&w), serde_json::from_str(&record)) {
                    stored.insert(w, o);
                }
            }
        }
        let applied = crate::usage::apply(&run, &stored, (session, generation), report, now);
        for (w, o) in &applied.updates {
            tx.execute("INSERT INTO usage_observations(account, window, record) VALUES (?1, ?2, ?3)
                ON CONFLICT(account, window) DO UPDATE SET record=excluded.record",
                params![account, w.key(), serde_json::to_string(o)?])?;
            // A redraw may update reported_at alone. It supplies no evidence for history.
            if let Some(sample) = crate::usage_history::claude_sample(&account, *w, o)
                && !stored.get(w).is_some_and(|old| old.observed_at == o.observed_at && old.reading == o.reading)
            {
                insert_history(&tx, &sample)?;
            }
        }
        if let Some(m) = &applied.run {
            tx.execute("INSERT INTO usage_runs(session_id, record) VALUES (?1, ?2)
                ON CONFLICT(session_id) DO UPDATE SET record=excluded.record", params![session, serde_json::to_string(m)?])?;
        }
        tx.commit()?;
        Ok(applied.notify)
    }

    /// Forget `account`'s observations and history (the human reported a login change there:
    /// they belong to the login it had before).
    pub fn clear_usage(&self, account: &str) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM usage_observations WHERE account=?1", [account])?;
        tx.execute("DELETE FROM claude_confirmations WHERE account=?1", [account])?;
        tx.execute("DELETE FROM usage_history WHERE tool='claude' AND account=?1", [account])?;
        tx.commit()?;
        Ok(())
    }

    /// All tabs share one quota. Serialize their merges and commit the accepted
    /// buckets and history together, including when two callbacks arrive in one ms.
    /// `run`: the tab's session and generation. Every report is remembered for its tab.
    pub fn record_antigravity_usage(&self, run: (SessionId, u64), report: &[crate::antigravity_usage::Reported], now: i64)
        -> anyhow::Result<()> {
        use crate::antigravity_usage::{STATE_KEY, Stored, merge};
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let record: Option<String> = tx.query_row("SELECT record FROM runtime_state WHERE key=?1", [STATE_KEY], |r| r.get(0)).optional()?;
        let mut stored: Stored = record.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
        let merged = merge(&mut stored, run, report, now);
        tx.execute("INSERT OR REPLACE INTO runtime_state(key, record) VALUES (?1, ?2)", params![STATE_KEY, serde_json::to_string(&stored)?])?;
        for s in crate::usage_history::antigravity_samples(&merged.changed, now) {
            write_point(&tx, s.tool, &s.account, s.window_minutes, s.point())?;
        }
        for s in crate::usage_history::antigravity_samples(&merged.renewed, now) {
            insert_history(&tx, &s)?;
        }
        tx.commit()?;
        Ok(())
    }

    // ----- usage history (src/usage_history.rs) -----

    /// Store the readings worth storing, in one transaction. Returns how many were stored.
    pub fn record_usage_history(&self, samples: &[crate::usage_history::Sample]) -> anyhow::Result<usize> {
        if samples.is_empty() {
            return Ok(0);
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let mut stored = 0;
        for s in samples {
            stored += usize::from(insert_history(&tx, s)?);
        }
        tx.commit()?;
        Ok(stored)
    }

    /// Store readings imported from another tool's logs (`usage_history::read_tap_logs`, already
    /// thinned). Claude taps may backfill gaps before confirmed coverage. Protect
    /// those confirmed rows throughout replay, including when a backfill predates them.
    pub fn import_usage_history(&self, samples: &[crate::usage_history::Sample]) -> anyhow::Result<usize> {
        if samples.is_empty() {
            return Ok(0);
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let mut by_series = BTreeMap::new();
        for s in samples {
            by_series.entry((s.tool, s.account.as_str(), s.window_minutes)).or_insert_with(Vec::new).push(s.point());
        }
        let mut stored = 0;
        for ((tool, account, minutes), mut points) in by_series {
            if tool == "claude" {
                // Only the closest confirmation before the batch and those
                // after it can bound a tap. Most imports just append a line.
                let from = points.iter().map(|p| p.at).min().unwrap();
                let mut st = tx.prepare("SELECT at, used, resets_at FROM claude_confirmations
                    WHERE account=?1 AND window_minutes=?2 AND at >= COALESCE((
                        SELECT MAX(at) FROM claude_confirmations
                        WHERE account=?1 AND window_minutes=?2 AND at < ?3), ?3)
                    ORDER BY at")?;
                let live = st.query_map(params![account, minutes, from], history_point)?.collect::<Result<Vec<_>, _>>()?;
                points.retain(|p| crate::usage_history::claude_backfill(*p, &live));
            }
            if !points.is_empty() {
                stored += reconcile_history(&tx, tool, account, minutes, points)?;
            }
        }
        tx.commit()?;
        Ok(stored)
    }

    /// Readings from `since` plus one entry point per series. For Claude only
    /// the grouped account replay can identify that point: the newest reading
    /// of a folder may itself be rejected. Give it all retained evidence.
    pub fn usage_history(&self, since: i64) -> anyhow::Result<Vec<crate::usage_history::Row>> {
        let conn = self.conn.lock();
        // SQLite takes the other columns of a MAX() aggregate from the row holding the maximum.
        let mut st = conn.prepare(
            "SELECT tool, account, window_minutes, at, used, resets_at, claude_confirmed
                FROM usage_history WHERE tool='claude' OR at >= ?1
             UNION ALL
             SELECT 'claude', account, window_minutes, at, used, resets_at, 1 FROM claude_confirmations
             UNION ALL
             SELECT tool, account, window_minutes, MAX(at), used, resets_at, claude_confirmed
                FROM usage_history WHERE tool!='claude' AND at < ?1
                GROUP BY tool, account, window_minutes
             ORDER BY 4",
        )?;
        let rows = st.query_map([since], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?,
                crate::usage_history::Point { at: r.get(3)?, used: r.get(4)?, resets_at: r.get(5)? }, r.get(6)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Delete readings older than `before` (Unix ms). Returns how many went.
    pub fn prune_usage_history(&self, before: i64) -> anyhow::Result<usize> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let n = tx.execute("DELETE FROM usage_history WHERE at < ?1", [before])?
            + tx.execute("DELETE FROM claude_confirmations WHERE at < ?1", [before])?;
        tx.commit()?;
        Ok(n)
    }

    pub fn set_workspace_account_profile(&self, id: WorkspaceId, profile: Option<i64>) -> anyhow::Result<()> {
        let changed = self.conn.lock().execute("UPDATE workspaces SET account_profile_id=?2 WHERE id=?1", params![id, profile])?;
        anyhow::ensure!(changed == 1, "no such workspace: {id}");
        Ok(())
    }

    // ----- workspaces -----

    pub fn load_workspaces(&self) -> anyhow::Result<Vec<Workspace>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare("SELECT id, name, path, is_git, created_at, account_profile_id FROM workspaces ORDER BY id")?;
        let rows = st.query_map([], |r| {
            Ok(Workspace {
                id: r.get(0)?,
                name: r.get(1)?,
                path: r.get(2)?,
                is_git: r.get::<_, i64>(3)? != 0,
                created_at: r.get(4)?,
                account_profile_id: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn workspace_by_path(&self, path: &str) -> anyhow::Result<Option<WorkspaceId>> {
        let conn = self.conn.lock();
        Ok(conn
            .query_row("SELECT id FROM workspaces WHERE path = ?1", [path], |r| r.get(0))
            .optional()?)
    }

    pub fn insert_workspace(
        &self,
        name: &str,
        path: &str,
        is_git: bool,
        created_at: i64,
    ) -> anyhow::Result<WorkspaceId> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO workspaces (name, path, is_git, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![name, path, is_git as i64, created_at],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn delete_workspace(&self, id: WorkspaceId) -> anyhow::Result<()> {
        self.conn.lock().execute("DELETE FROM workspaces WHERE id = ?1", [id])?;
        Ok(())
    }

    // ----- channels -----

    fn row_channel(r: &Row) -> rusqlite::Result<Channel> {
        let layout: Option<String> = r.get(9)?;
        Ok(Channel {
            id: r.get(0)?,
            workspace_id: r.get(1)?,
            name: r.get(2)?,
            cwd: r.get(3)?,
            branch: r.get(4)?,
            base_branch: r.get(5)?,
            owns_worktree: r.get::<_, i64>(6)? != 0,
            port_base: r.get::<_, i64>(7)?.clamp(0, u16::MAX as i64) as u16,
            archived: r.get::<_, i64>(8)? != 0,
            layout: layout.and_then(|s| serde_json::from_str(&s).ok()),
            created_at: r.get(10)?,
            last_read_at: r.get(11)?,
            sort_order: r.get(12)?,
            permissions: r
                .get::<_, Option<String>>(13)?
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default(),
            window_id: r.get(14)?,
            auto_named: r.get::<_, i64>(15)? != 0,
            first_prompt: r.get(16)?,
        })
    }

    pub fn load_channels(&self) -> anyhow::Result<Vec<Channel>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare(
            "SELECT id, workspace_id, name, cwd, branch, base_branch, owns_worktree, port_base, archived,
                    layout, created_at, last_read_at, sort_order, permissions, window_id, auto_named, first_prompt
             FROM channels ORDER BY id",
        )?;
        let rows = st.query_map([], Self::row_channel)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Inserts the channel (its `id` is ignored) and returns the new id.
    pub fn insert_channel(&self, c: &Channel) -> anyhow::Result<ChannelId> {
        self.insert_channel_with_origin(c, false)
    }

    pub fn mcp_channels(&self) -> anyhow::Result<std::collections::HashSet<ChannelId>> {
        let conn = self.conn.lock();
        let mut query = conn.prepare("SELECT m.channel_id FROM mcp_channels m JOIN channels c ON c.id=m.channel_id")?;
        let rows = query.query_map([], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn insert_channel_with_origin(&self, c: &Channel, mcp: bool) -> anyhow::Result<ChannelId> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO channels (workspace_id, name, cwd, branch, base_branch, owns_worktree, port_base,
                                   archived, layout, created_at, last_read_at, sort_order, permissions,
                                   window_id, auto_named, first_prompt)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                c.workspace_id,
                c.name,
                c.cwd,
                c.branch,
                c.base_branch,
                c.owns_worktree as i64,
                c.port_base as i64,
                c.archived as i64,
                c.layout.as_ref().map(|v| v.to_string()),
                c.created_at,
                c.last_read_at,
                c.sort_order,
                perms_json(&c.permissions),
                c.window_id,
                c.auto_named as i64,
                c.first_prompt
            ],
        )?;
        let id = tx.last_insert_rowid();
        if mcp { tx.execute("INSERT INTO mcp_channels(channel_id) VALUES (?1)", [id])?; }
        tx.commit()?;
        Ok(id)
    }

    pub fn update_channel(&self, c: &Channel) -> anyhow::Result<()> {
        self.conn.lock().execute(
            "UPDATE channels SET workspace_id=?2, name=?3, cwd=?4, branch=?5, base_branch=?6, owns_worktree=?7,
                    port_base=?8, archived=?9, layout=?10, created_at=?11, last_read_at=?12, sort_order=?13,
                    permissions=?14, window_id=?15, auto_named=?16, first_prompt=?17
             WHERE id=?1",
            params![
                c.id,
                c.workspace_id,
                c.name,
                c.cwd,
                c.branch,
                c.base_branch,
                c.owns_worktree as i64,
                c.port_base as i64,
                c.archived as i64,
                c.layout.as_ref().map(|v| v.to_string()),
                c.created_at,
                c.last_read_at,
                c.sort_order,
                perms_json(&c.permissions),
                c.window_id,
                c.auto_named as i64,
                c.first_prompt
            ],
        )?;
        Ok(())
    }

    /// A failed first launch may only roll back a channel that is still unused.
    pub fn archive_unused_channel(&self, id: ChannelId) -> anyhow::Result<bool> {
        Ok(self.conn.lock().execute(
            "UPDATE channels SET archived=1 WHERE id=?1 AND archived=0 AND layout IS NULL
             AND NOT EXISTS (SELECT 1 FROM sessions WHERE channel_id=?1)
             AND NOT EXISTS (SELECT 1 FROM panels WHERE channel_id=?1)
             AND NOT EXISTS (SELECT 1 FROM notes WHERE channel_id=?1)",
            [id],
        )? == 1)
    }

    /// Forget a channel row (only for one that never went live: a failed create).
    pub fn delete_channel(&self, id: ChannelId) -> anyhow::Result<()> {
        self.conn.lock().execute("DELETE FROM channels WHERE id = ?1", [id])?;
        Ok(())
    }

    // ----- windows -----

    pub fn load_windows(&self) -> anyhow::Result<Vec<StoredWindow>> {
        let conn = self.conn.lock();
        let mut st =
            conn.prepare("SELECT id, name, last_focused_at, created_at, layout FROM windows ORDER BY id")?;
        let rows = st.query_map([], |r| {
            let layout: Option<String> = r.get(4)?;
            Ok(StoredWindow {
                id: r.get(0)?,
                name: r.get(1)?,
                last_focused_at: r.get(2)?,
                created_at: r.get(3)?,
                layout: layout.and_then(|s| serde_json::from_str(&s).ok()),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Store a window's layout (None clears it). The row must exist.
    pub fn set_window_layout(&self, id: WindowId, layout: Option<&serde_json::Value>) -> anyhow::Result<()> {
        self.conn.lock().execute(
            "UPDATE windows SET layout = ?2 WHERE id = ?1",
            params![id, layout.map(|v| v.to_string())],
        )?;
        Ok(())
    }

    /// Insert or update a window row (not its layout).
    pub fn upsert_window(&self, id: WindowId, name: &str, last_focused_at: i64, created_at: i64) -> anyhow::Result<()> {
        self.conn.lock().execute(
            "INSERT INTO windows (id, name, last_focused_at, created_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, last_focused_at = excluded.last_focused_at",
            params![id, name, last_focused_at, created_at],
        )?;
        Ok(())
    }

    /// Delete a window. Notes shown there close with it, in the same transaction: window ids are
    /// reused, so a later window with this id must not inherit them. Returns those notes' ids.
    pub fn delete_window(&self, id: WindowId) -> anyhow::Result<Vec<NoteId>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let notes = {
            let mut q = tx.prepare("SELECT id FROM notes WHERE window_id = ?1")?;
            q.query_map([id], |r| r.get(0))?.collect::<Result<Vec<NoteId>, _>>()?
        };
        tx.execute("UPDATE notes SET window_id = NULL, beside = NULL, version = version + 1 WHERE window_id = ?1", [id])?;
        tx.execute("DELETE FROM windows WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(notes)
    }

    /// Close notes whose window no longer exists (a crash between the two writes of an older
    /// build, or records from before windows were deleted with their notes).
    pub fn close_orphan_notes(&self) -> anyhow::Result<usize> {
        Ok(self.conn.lock().execute(
            "UPDATE notes SET window_id = NULL, beside = NULL, version = version + 1 WHERE window_id IS NOT NULL AND window_id NOT IN (SELECT id FROM windows)",
            [],
        )?)
    }

    // ----- sessions -----

    pub fn load_sessions(&self) -> anyhow::Result<Vec<StoredSession>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare(
            "SELECT id, channel_id, kind, name, cwd, state, state_detail, state_since, title, parent_id, pid,
                    exit_code, cols, rows, queued, extra_args, created_at, window_id, account_profile_id, hidden, provider,
                    last_turn_at, delegated_by FROM sessions ORDER BY id",
        )?;
        let rows = st.query_map([], |r| {
            let kind: String = r.get(2)?;
            let state: String = r.get(5)?;
            let extra: String = r.get(15)?;
            Ok(StoredSession {
                info: SessionInfo {
                    id: r.get::<_, i64>(0)? as SessionId,
                    channel_id: r.get(1)?,
                    kind: SessionKind::parse(&kind).unwrap_or(SessionKind::Shell),
                    name: r.get(3)?,
                    cwd: r.get(4)?,
                    state: enum_from_str(&state).unwrap_or(AgentState::Exited),
                    state_detail: r.get(6)?,
                    state_since: r.get(7)?,
                    title: r.get(8)?,
                    parent_id: r.get::<_, Option<i64>>(9)?.map(|v| v as SessionId),
                    pid: r.get::<_, Option<i64>>(10)?.map(|v| v as u32),
                    exit_code: r.get(11)?,
                    cols: r.get::<_, i64>(12)?.clamp(1, u16::MAX as i64) as u16,
                    rows: r.get::<_, i64>(13)?.clamp(1, u16::MAX as i64) as u16,
                    queued: r.get::<_, i64>(14)?.max(0) as u32, quiet_waiting: 0,
                    subagents: 0,
                    background: 0,
                    queue_held: None,
                    size_owner: None,
                    input_interrupted: false,
                    live_cwd: None,
                    last_turn_at: r.get(21)?,
                    // Derived from the shared preferences by the hub.
                    cache_cold_at: None,
                    cache_ttl_min: None,
                    cache_basis: Default::default(),
                    state_seq: 0,
                    created_at: r.get(16)?,
                    window_id: r.get(17)?,
                    hidden: r.get::<_, i64>(19)? != 0,
                    provider: crate::openrouter::Provider::parse(&r.get::<_, String>(20)?),
                    account_profile_id: r.get(18)?,
                    delegated_by: r.get(22)?,
                },
                extra_args: serde_json::from_str(&extra).unwrap_or_default(),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Inserts a session row (its `info.id` is ignored) and returns the new id.
    pub fn insert_session(&self, s: &StoredSession) -> anyhow::Result<SessionId> {
        let conn = self.conn.lock();
        let i = &s.info;
        conn.execute(
            "INSERT INTO sessions (channel_id, kind, name, cwd, state, state_detail, state_since, title,
                                   parent_id, pid, exit_code, cols, rows, queued, extra_args, created_at, window_id, account_profile_id, hidden, provider,
                                   last_turn_at, delegated_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)",
            params![
                i.channel_id,
                i.kind.as_str(),
                i.name,
                i.cwd,
                i.state.as_str(),
                i.state_detail,
                i.state_since,
                i.title,
                i.parent_id,
                i.pid,
                i.exit_code,
                i.cols,
                i.rows,
                i.queued,
                serde_json::to_string(&s.extra_args).unwrap_or_else(|_| "[]".into()),
                i.created_at,
                i.window_id,
                i.account_profile_id,
                i.hidden,
                i.provider.as_str(),
                i.last_turn_at,
                i.delegated_by
            ],
        )?;
        let id = conn.last_insert_rowid();
        u32::try_from(id).map_err(|_| anyhow::anyhow!("session id space exhausted"))
    }

    /// Other session writes (including exit) may already have saved the title.
    pub fn save_titles<'a>(&self, titles: impl Iterator<Item = &'a SessionInfo>) -> anyhow::Result<()> {
        let mut titles = titles.peekable();
        if titles.peek().is_none() { return Ok(()); }
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        for info in titles {
            tx.execute("UPDATE sessions SET title=?2 WHERE id=?1 AND title IS NOT ?2",
                params![info.id, info.title])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn update_session(&self, i: &SessionInfo) -> anyhow::Result<()> {
        self.conn.lock().execute(
            "UPDATE sessions SET name=?2, cwd=?3, state=?4, state_detail=?5, state_since=?6, title=?7, pid=?8,
                    exit_code=?9, cols=?10, rows=?11, queued=?12, channel_id=?13, window_id=?14, hidden=?15, provider=?16,
                    last_turn_at=?17 WHERE id=?1",
            params![
                i.id,
                i.name,
                i.cwd,
                i.state.as_str(),
                i.state_detail,
                i.state_since,
                i.title,
                i.pid,
                i.exit_code,
                i.cols,
                i.rows,
                i.queued,
                i.channel_id,
                i.window_id,
                i.hidden,
                i.provider.as_str(),
                i.last_turn_at
            ],
        )?;
        Ok(())
    }

    /// Channel membership and owned panel records commit together. Panel events keep their
    /// panel ids and delivery state; no content, process settings or permission flags change.
    pub fn move_session_channel(&self, id: SessionId, channel: ChannelId, panels: &[Panel]) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        anyhow::ensure!(tx.execute("UPDATE sessions SET channel_id=?2 WHERE id=?1", params![id, channel])? == 1,
            "no such session: {id}");
        for p in panels {
            anyhow::ensure!(tx.execute("UPDATE panels SET channel_id=?2,record=?3 WHERE id=?1",
                params![p.id, channel, serde_json::to_string(p)?])? == 1, "panel {} disappeared", p.id);
        }
        tx.commit()?;
        Ok(())
    }

    /// The Claude profile session `id`'s next start uses (a named agent's tab follows its
    /// agent's account: `agents::run_agent`).
    pub fn set_session_account_profile(&self, id: SessionId, profile: Option<i64>) -> anyhow::Result<()> {
        anyhow::ensure!(self.conn.lock().execute(
            "UPDATE sessions SET account_profile_id = ?2 WHERE id = ?1", params![id, profile])? == 1,
            "no such session: {id}");
        Ok(())
    }

    /// Session `id` runs `kind` from its next start, on Claude profile `profile` (a named agent's tab
    /// after its agent switched kind: `agents::follow_kind`).
    pub fn set_session_kind(&self, id: SessionId, kind: SessionKind, profile: Option<i64>) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        anyhow::ensure!(tx.execute(
            "UPDATE sessions SET kind = ?2, account_profile_id = ?3, extra_args = '[]' WHERE id = ?1",
            params![id, kind.as_str(), profile])? == 1, "no such session: {id}");
        save_codex_thread(&tx, id, None)?;
        tx.execute("DELETE FROM runtime_state WHERE key=?1", [format!("hook-session:{id}")])?;
        tx.commit()?;
        Ok(())
    }

    /// Replace a session's stored agent arguments (used on its next start and restarts).
    pub fn set_session_extra_args(&self, id: SessionId, args: &[String]) -> anyhow::Result<()> {
        self.conn.lock().execute(
            "UPDATE sessions SET extra_args = ?2 WHERE id = ?1",
            params![id, serde_json::to_string(args)?],
        )?;
        Ok(())
    }

    pub fn delete_session(&self, id: SessionId) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM sessions WHERE id = ?1", [id])?;
        tx.execute("DELETE FROM runtime_state WHERE key=?1", [format!("hook-session:{id}")])?;
        tx.execute("DELETE FROM runtime_state WHERE key=?1", [format!("cold-send:{id}")])?;
        tx.execute("DELETE FROM runtime_state WHERE key=?1", [codex_thread_key(id)])?;
        tx.execute("DELETE FROM runtime_state WHERE key=?1", [last_launch_key(id)])?;
        tx.commit()?;
        Ok(())
    }

    /// A removal either keeps the session and its live launch, or durably removes
    /// the row and leaves the host retirement intent. Never publish half of it.
    /// `ended`: the closed tab's record for the "Archived sessions" list and the generation of
    /// its last run, saved with it. Its `conversation` is the one that run's hooks named (a hook
    /// record from an earlier run never counts), else the record's own (a named agent's resume id).
    pub fn retire_session(&self, id: SessionId, terminal: Option<&StoredTerminal>,
        ended: Option<(&EndedSession, u64)>) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let transaction = conn.transaction()?;
        if let Some((e, generation)) = ended {
            anyhow::ensure!(e.id == id, "ended session record for another session");
            let hook: Option<String> = transaction.query_row(
                "SELECT record FROM runtime_state WHERE key=?1", [format!("hook-session:{id}")], |r| r.get(0),
            ).optional()?;
            let conversation = hook
                .and_then(|r| serde_json::from_str::<HookSession>(&r).ok())
                .filter(|h| h.generation == generation)
                .and_then(|h| h.conversation)
                .or_else(|| e.conversation.clone());
            transaction.execute(
                "INSERT OR REPLACE INTO ended_sessions(id, channel_id, channel_name, kind, name, title, cwd,
                    account_profile_id, agent, conversation, exit_code, created_at, ended_at, model, effort)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                params![e.id, e.channel_id, e.channel_name, e.kind.as_str(), e.name, e.title, e.cwd,
                    e.account_profile_id, e.agent, conversation, e.exit_code, e.created_at, e.ended_at,
                    e.model, e.effort],
            )?;
            transaction.execute(
                "DELETE FROM ended_sessions WHERE id IN (
                    SELECT id FROM ended_sessions ORDER BY ended_at DESC, id DESC LIMIT -1 OFFSET ?1)",
                [ENDED_SESSIONS_KEPT],
            )?;
        }
        if let Some(terminal) = terminal {
            anyhow::ensure!(terminal.retired && terminal.spec.run.id == id, "invalid terminal retirement");
            transaction.execute(
                "INSERT INTO terminal_runs(session_id, record) VALUES (?1, ?2)
                 ON CONFLICT(session_id) DO UPDATE SET record=excluded.record",
                params![id, serde_json::to_string(terminal)?],
            )?;
        }
        transaction.execute("DELETE FROM sessions WHERE id=?1", [id])?;
        transaction.execute("DELETE FROM runtime_state WHERE key=?1", [format!("hook-session:{id}")])?;
        transaction.execute("DELETE FROM runtime_state WHERE key=?1", [format!("cold-send:{id}")])?;
        transaction.execute("DELETE FROM runtime_state WHERE key=?1", [last_launch_key(id)])?;
        transaction.execute("DELETE FROM events WHERE session_id=?1", [id])?;
        transaction.commit()?;
        Ok(())
    }

    /// Tests that start and close a tab for real: its files are the process's, not the store's, so
    /// tests running side by side need different ids.
    #[cfg(test)]
    pub fn next_session_id_for_test(&self, id: SessionId) {
        self.conn.lock().execute("UPDATE sqlite_sequence SET seq=?1 WHERE name='sessions'", [id - 1]).unwrap();
    }

    #[cfg(test)]
    pub fn fail_session_removal_for_test(&self) {
        self.conn.lock().execute_batch("CREATE TRIGGER refuse_session_removal BEFORE DELETE ON sessions
            BEGIN SELECT RAISE(ABORT, 'fixture removal failure'); END;").unwrap();
    }

    /// Record the session id (= pid of the process muster started) of a session's current
    /// process. Kept after the process exits, so leftovers can be reaped at the next start.
    /// `markers` are `KEY=value`s from that process's environment unique to the run
    /// (`MUSTER_RUN=…`, `MUSTER_SESSION_ID=…`), used to recognize its leftovers.
    pub fn set_session_sid(&self, id: SessionId, sid: Option<u32>, markers: &[String]) -> anyhow::Result<()> {
        self.conn.lock().execute(
            "UPDATE sessions SET sid = ?2, run_marker = ?3 WHERE id = ?1",
            params![id, sid, markers.join("\n")],
        )?;
        Ok(())
    }

    /// Every process session to reap at startup: (muster session id, sid, markers), from
    /// sessions' last processes and from removed sessions whose kill hadn't finished.
    pub fn session_sids(&self) -> anyhow::Result<Vec<(SessionId, u32, Vec<String>)>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare(
            "SELECT id, sid, run_marker FROM sessions WHERE sid IS NOT NULL
             UNION ALL SELECT session_id, sid, run_marker FROM reap",
        )?;
        let rows = st.query_map([], |r| {
            let m: Option<String> = r.get(2)?;
            Ok((
                r.get::<_, i64>(0)? as SessionId,
                r.get::<_, i64>(1)? as u32,
                m.map(|m| m.lines().filter(|l| !l.is_empty()).map(str::to_string).collect())
                    .unwrap_or_default(),
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Forget recorded process sessions, except those of `keep` (their processes survived).
    pub fn clear_session_sids(&self, keep: &std::collections::HashSet<SessionId>) -> anyhow::Result<()> {
        let conn = self.conn.lock();
        let keep: Vec<String> = keep.iter().map(|i| i.to_string()).collect();
        let keep = keep.join(",");
        conn.execute(
            &format!("UPDATE sessions SET sid = NULL, run_marker = NULL WHERE sid IS NOT NULL AND id NOT IN ({keep})"),
            [],
        )?;
        conn.execute(&format!("DELETE FROM reap WHERE session_id NOT IN ({keep})"), [])?;
        Ok(())
    }

    /// A removed session whose processes are still being killed: remember them until the kill
    /// is confirmed, so a daemon stop in between doesn't leave them unreaped.
    pub fn add_reap(&self, id: SessionId, sid: u32, markers: &[String]) -> anyhow::Result<()> {
        self.conn.lock().execute(
            "INSERT OR REPLACE INTO reap (session_id, sid, run_marker) VALUES (?1, ?2, ?3)",
            params![id, sid, markers.join("\n")],
        )?;
        Ok(())
    }

    pub fn remove_reap(&self, id: SessionId, sid: u32) -> anyhow::Result<()> {
        self.conn
            .lock()
            .execute("DELETE FROM reap WHERE session_id = ?1 AND sid = ?2", params![id, sid])?;
        Ok(())
    }

    /// Before a session row is deleted: keep its recorded process session (processes that
    /// survived an earlier reaping) for the next start's reaper.
    pub fn keep_sid_for_reap(&self, id: SessionId) -> anyhow::Result<()> {
        self.conn.lock().execute(
            "INSERT OR REPLACE INTO reap (session_id, sid, run_marker)
             SELECT id, sid, COALESCE(run_marker, '') FROM sessions WHERE id = ?1 AND sid IS NOT NULL",
            [id],
        )?;
        Ok(())
    }

    /// At daemon start: any session not Exited becomes Exited ("daemon restarted").
    pub fn mark_all_exited(&self, detail: &str, now: i64) -> anyhow::Result<usize> {
        Ok(self.conn.lock().execute(
            "UPDATE sessions SET state='exited', state_detail=?1, state_since=?2, pid=NULL, queued=0
             WHERE state != 'exited'",
            params![detail, now],
        )?)
    }

    /// Hold the database connection, as a slow SQLite statement or commit would.
    #[cfg(test)]
    pub fn hold_connection_for_test(&self) -> parking_lot::MutexGuard<'_, Connection> {
        self.conn.lock()
    }

    #[cfg(test)]
    pub fn fail_runtime_writes_for_test(&self) {
        self.conn.lock().execute("DROP TABLE runtime_state", []).unwrap();
    }

    pub fn save_runtime(&self, key: &str, value: &impl serde::Serialize) -> anyhow::Result<()> {
        self.conn.lock().execute(
            "INSERT INTO runtime_state(key, record) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET record=excluded.record",
            params![key, serde_json::to_string(value)?],
        )?;
        Ok(())
    }

    pub fn load_runtime<T: serde::de::DeserializeOwned>(&self, key: &str) -> anyhow::Result<Option<T>> {
        let json: Option<String> = self.conn.lock().query_row(
            "SELECT record FROM runtime_state WHERE key=?1", [key], |row| row.get(0),
        ).optional()?;
        json.map(|json| serde_json::from_str(&json).map_err(Into::into)).transpose()
    }

    pub fn delete_runtime(&self, key: &str) -> anyhow::Result<()> {
        self.conn.lock().execute("DELETE FROM runtime_state WHERE key=?1", [key])?;
        Ok(())
    }

    pub fn save_terminal(&self, id: SessionId, run: &StoredTerminal) -> anyhow::Result<()> {
        self.conn.lock().execute(
            "INSERT INTO terminal_runs(session_id, record) VALUES (?1, ?2) ON CONFLICT(session_id) DO UPDATE SET record=excluded.record",
            params![id, serde_json::to_string(run)?],
        )?;
        Ok(())
    }

    /// The host confirmed launch `run` of session `id` started: save that and the tab's new last
    /// launch together, so a crash can't leave a confirmed run whose settings are unknown.
    pub fn confirm_terminal(&self, id: SessionId, run: &StoredTerminal, last: &LastLaunch) -> anyhow::Result<()> {
        anyhow::ensure!(!run.pending && last.generation == run.spec.run.generation, "invalid launch confirmation");
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO terminal_runs(session_id, record) VALUES (?1, ?2) ON CONFLICT(session_id) DO UPDATE SET record=excluded.record",
            params![id, serde_json::to_string(run)?],
        )?;
        tx.execute(
            "INSERT INTO runtime_state(key, record) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET record=excluded.record",
            params![last_launch_key(id), serde_json::to_string(last)?],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Session `id`'s last confirmed launch (`LastLaunch`), if one was saved.
    pub fn last_launch(&self, id: SessionId) -> anyhow::Result<Option<LastLaunch>> {
        self.load_runtime(&last_launch_key(id))
    }

    /// Reserve before sending a spawn request. Deleting retired launch records
    /// must not let a replacement backend reuse a host's generation tombstone.
    pub fn next_terminal_generation(&self, observed_floor: u64) -> anyhow::Result<u64> {
        let mut conn = self.conn.lock();
        let transaction = conn.transaction()?;
        let previous: Option<String> = transaction.query_row(
            "SELECT record FROM runtime_state WHERE key='terminal-generation'", [], |row| row.get(0),
        ).optional()?;
        let previous = previous.map(|s| s.parse::<u64>()).transpose()?.unwrap_or(0);
        let next = previous.max(observed_floor).checked_add(1).context("terminal generation exhausted")?;
        anyhow::ensure!(next <= (1 << 53) - 1, "terminal generation exceeds exact JavaScript integers");
        transaction.execute(
            "INSERT INTO runtime_state(key, record) VALUES ('terminal-generation', ?1)
             ON CONFLICT(key) DO UPDATE SET record=excluded.record", [next.to_string()],
        )?;
        transaction.commit()?;
        Ok(next)
    }

    pub fn load_terminals(&self) -> anyhow::Result<std::collections::BTreeMap<SessionId, StoredTerminal>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT session_id, record FROM terminal_runs")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, SessionId>(0)?, r.get::<_, String>(1)?)))?;
        let mut records = std::collections::BTreeMap::new();
        for row in rows {
            let (id, json) = row?;
            records.insert(id, serde_json::from_str(&json)?);
        }
        Ok(records)
    }

    pub fn delete_terminal(&self, id: SessionId) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let transaction = conn.transaction()?;
        transaction.execute("DELETE FROM terminal_runs WHERE session_id=?1", [id])?;
        transaction.execute("DELETE FROM reap WHERE session_id=?1", [id])?;
        transaction.commit()?;
        Ok(())
    }

    // ----- events -----

    pub fn insert_event(
        &self,
        channel_id: Option<ChannelId>,
        session_id: Option<SessionId>,
        kind: EventKind,
        data: &serde_json::Value,
        ts: i64,
    ) -> anyhow::Result<i64> {
        Ok(Self::insert_event_on(&self.conn.lock(), channel_id, session_id, kind, data, ts)?)
    }

    fn insert_event_on(conn: &Connection, channel_id: Option<ChannelId>, session_id: Option<SessionId>, kind: EventKind,
        data: &serde_json::Value, ts: i64) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO events (channel_id, session_id, kind, data, ts) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![channel_id, session_id, enum_to_str(&kind), data.to_string(), ts],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Older relay deliveries have no queue receipt. Their prompt event is written after
    /// admission and retained after typing, even when recovery would route to a new session.
    pub fn admitted_session_prompt(&self, poster: SessionId, parent: Option<SessionId>, prefix: &str, from: &str, since: i64)
        -> anyhow::Result<Option<SessionId>> {
        Ok(self.conn.lock().query_row("SELECT session_id FROM events
            WHERE session_id IN (?1, ?2) AND kind='prompt' AND ts >= ?3 AND json_extract(data,'$.from')=?4
              AND substr(json_extract(data,'$.text'),1,length(?5))=?5 ORDER BY id DESC LIMIT 1",
            params![poster, parent, since, from, prefix], |r| r.get(0)).optional()?)
    }

    /// Latest retained hook or state change for this session. Usage redraws are not activity.
    pub fn last_activity(&self, session: SessionId) -> anyhow::Result<Option<i64>> {
        Ok(self.conn.lock().query_row(
            "SELECT ts FROM events WHERE session_id = ?1 AND kind IN ('hook', 'state_change')
             ORDER BY id DESC LIMIT 1", [session], |r| r.get(0),
        ).optional()?)
    }

    /// Retention: delete noise events (`NOISE_EVENT_KINDS`) older than `cutoff_ts`, and all but
    /// the newest `per_channel` noise events of each channel. The channel's history (notes,
    /// prompts, agent posts, approvals, session start/exit, system notices) is never pruned.
    /// Blocked work (`blocked_events`) that was settled before `cutoff_ts` goes too.
    /// Returns how many events were deleted, and how many rows of blocked work.
    pub fn prune_events(&self, cutoff_ts: i64, per_channel: usize) -> anyhow::Result<(usize, usize)> {
        let conn = self.conn.lock();
        let kinds = noise_kinds_sql();
        let old = conn.execute(
            &format!("DELETE FROM events WHERE ts < ?1 AND kind IN ({kinds})"),
            [cutoff_ts],
        )?;
        let over = conn.execute(
            &format!(
                "DELETE FROM events WHERE id IN (
                    SELECT id FROM (
                        SELECT id, ROW_NUMBER() OVER (PARTITION BY channel_id ORDER BY id DESC) AS rn
                        FROM events WHERE kind IN ({kinds})
                    ) WHERE rn > ?1
                )"
            ),
            [per_channel as i64],
        )?;
        Ok((old + over, Self::prune_blocked(&conn, cutoff_ts)?))
    }

    /// On session removal: drop its hook and state-change rows (the rest of the timeline,
    /// prompts, posts and so on, stays).
    /// Closed sessions, newest first (at most `limit`), with each channel's current name and
    /// whether it is archived (a channel row that is gone counts as archived, under its old name).
    pub fn ended_sessions(&self, limit: usize) -> anyhow::Result<Vec<EndedSession>> {
        let conn = self.conn.lock();
        let mut q = conn.prepare(
            "SELECT e.id, e.channel_id, substr(COALESCE(c.name, e.channel_name), 1, ?2), COALESCE(c.archived, 1), e.kind, e.name,
                e.title, e.cwd, e.account_profile_id, e.agent, e.conversation, e.exit_code, e.created_at, e.ended_at,
                e.model, e.effort
             FROM ended_sessions e LEFT JOIN channels c ON c.id = e.channel_id
             ORDER BY e.ended_at DESC, e.id DESC LIMIT ?1",
        )?;
        let rows = q.query_map(params![limit as i64, ENDED_NAME_MAX as i64], |r| {
            let kind: String = r.get(4)?;
            Ok((kind, EndedSession {
                id: r.get(0)?,
                channel_id: r.get(1)?,
                channel_name: r.get(2)?,
                channel_archived: r.get::<_, i64>(3)? != 0,
                kind: SessionKind::Shell,
                name: r.get(5)?,
                title: r.get(6)?,
                cwd: r.get(7)?,
                account_profile_id: r.get(8)?,
                agent: r.get(9)?,
                conversation: r.get(10)?,
                exit_code: r.get(11)?,
                created_at: r.get(12)?,
                ended_at: r.get(13)?,
                model: r.get(14)?,
                effort: r.get(15)?,
            }))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (kind, mut e) = row?;
            // A kind this build doesn't know (a newer backend wrote it): skip the row, keep the rest.
            let Some(kind) = SessionKind::parse(&kind) else { continue };
            e.kind = kind;
            out.push(e);
        }
        Ok(out)
    }

    /// Forget every closed tab of the named agent `name` (names are unique case-insensitively):
    /// "Remove agent" forgets the agent, so the archive keeps nothing of it either.
    pub fn forget_ended_agent(&self, name: &str) -> anyhow::Result<usize> {
        Ok(self.conn.lock().execute("DELETE FROM ended_sessions WHERE agent = ?1 COLLATE NOCASE", [name])?)
    }

    /// How many closed sessions are kept.
    pub fn ended_session_count(&self) -> anyhow::Result<usize> {
        Ok(self.conn.lock().query_row("SELECT COUNT(*) FROM ended_sessions", [], |r| r.get::<_, i64>(0))? as usize)
    }

    pub fn delete_session_events(&self, session_id: SessionId) -> anyhow::Result<usize> {
        Ok(self.conn.lock().execute(
            "DELETE FROM events WHERE session_id = ?1 AND kind IN ('hook', 'state_change')",
            [session_id],
        )?)
    }

    pub fn timeline(&self, channel_id: ChannelId, before: Option<i64>, limit: usize) -> anyhow::Result<Vec<Event>> {
        let conn = self.conn.lock();
        let mut st = conn.prepare(
            "SELECT id, channel_id, session_id, kind, data, ts FROM events
             WHERE channel_id = ?1 AND (?2 IS NULL OR id < ?2) ORDER BY id DESC LIMIT ?3",
        )?;
        let rows = st.query_map(params![channel_id, before, limit as i64], |r| {
            let kind: String = r.get(3)?;
            let data: String = r.get(4)?;
            Ok(Event {
                id: r.get(0)?,
                channel_id: r.get(1)?,
                session_id: r.get::<_, Option<i64>>(2)?.map(|v| v as SessionId),
                kind: enum_from_str(&kind).unwrap_or(EventKind::System),
                data: serde_json::from_str(&data).unwrap_or(serde_json::Value::Null),
                ts: r.get(5)?,
            })
        })?;
        let mut out: Vec<Event> = rows.collect::<Result<_, _>>()?;
        out.reverse();
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_references_survive_session_updates_and_workspace_default_changes() {
        let store = Store::open_memory().unwrap();
        let a = store.insert_account_profile("Personal", "/fixture/personal").unwrap();
        let b = store.insert_account_profile("Work", "/fixture/work").unwrap();
        assert!(store.insert_account_profile("personal", "/fixture/another").is_err());
        assert!(store.insert_account_profile("Alias", "/fixture/personal").is_err());
        let ws = store.insert_workspace("repo", "/fixture/repo", false, 1).unwrap();
        assert_eq!(store.load_workspaces().unwrap()[0].account_profile_id, None);
        store.set_workspace_account_profile(ws, Some(a)).unwrap();
        let mut info = crate::mcp::guard::test_session(0, None);
        info.kind = SessionKind::Claude;
        info.account_profile_id = Some(a);
        info.id = store.insert_session(&StoredSession { info: info.clone(), extra_args: vec![] }).unwrap();
        store.set_workspace_account_profile(ws, Some(b)).unwrap();
        info.name = "renamed session".into();
        store.update_session(&info).unwrap();
        store.update_account_profile(a, Some("Renamed personal"), Some(false)).unwrap();
        assert_eq!(store.load_sessions().unwrap()[0].info.account_profile_id, Some(a));
        assert_eq!(store.load_workspaces().unwrap()[0].account_profile_id, Some(b));
        let profile = store.account_profiles().unwrap().into_iter().find(|p| p.id == a).unwrap();
        assert_eq!(profile.config_dir, "/fixture/personal");
        assert!(!profile.enabled);
    }

    #[test]
    fn migration_v43_preserves_all_leads_without_granting_github_access() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("muster.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..42] { conn.execute_batch(sql).unwrap(); }
        conn.pragma_update(None, "user_version", 42).unwrap();
        conn.execute_batch("
            INSERT INTO agents(name,kind,home_dir,created_at,lead) VALUES
                ('builder','codex','/home/demo/builder',0,1),
                ('writer','claude','/home/demo/writer',0,1),
                ('reviewer','antigravity','/home/demo/reviewer',0,1);
            INSERT INTO prs(status,poster_session,repo,number,head_sha,created_at,updated_at,record)
                VALUES ('changes_asked',2,'acme/demo-app',7,'1111111111111111111111111111111111111111',0,0,'{}');
        ").unwrap();
        drop(conn);
        let store = Store::open(&path).unwrap();
        let agents = store.load_agents().unwrap();
        assert_eq!(agents.len(), 3);
        for a in agents {
            assert!(a.lead && !a.merge_pr);
            let persona = crate::agents::persona_text_for(&a);
            assert!(persona.ends_with(crate::agents::LEAD_SECTION) && !persona.contains("merge_pr"));
        }
        assert_eq!(store.challenged_pr("Acme/Demo-App", 7, &"1".repeat(40)).unwrap(), Some(1));
    }

    #[test]
    fn lead_merge_retries_never_extend_the_window_and_only_old_refusals_are_pruned() {
        let store = Store::open_memory().unwrap();
        let a = crate::prs::LeadAttempt { agent_id: Some(1), agent_name: Some("builder".into()), session_id: 2,
            repo: "acme/demo-app".into(), number: Some(7), head_sha: "1".repeat(40), base: "main".into(), reason: "Update CI".into() };
        let attempt = |at| {
            let id = store.begin_lead_merge(&a).unwrap();
            let allowed = store.charge_lead_merge(id, at).unwrap();
            store.finish_lead_merge(id, "refused", None, None).unwrap();
            allowed
        };
        let start = now_ms() - 120_000;
        for _ in 0..6 { assert!(attempt(start)); }
        for delta in [1, 30_000, 59_999] { assert!(!attempt(start + delta)); }
        assert!(attempt(start + 60_000));
        for status in ["merged", "unknown"] {
            let id = store.begin_lead_merge(&a).unwrap();
            store.finish_lead_merge(id, status, None, None).unwrap();
        }
        for _ in 0..1001 {
            let id = store.begin_lead_merge(&a).unwrap();
            store.finish_lead_merge(id, "refused", None, None).unwrap();
        }
        assert_eq!(count(&store, "SELECT COUNT(*) FROM lead_pr_merges WHERE status='refused'"), 1000);
        assert_eq!(count(&store, "SELECT COUNT(*) FROM lead_pr_merges WHERE status IN ('merged','unknown')"), 2);
    }

    #[test]
    fn migration_v42_clears_only_old_codex_lead_flags_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("muster.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..41] { conn.execute_batch(sql).unwrap(); }
        conn.pragma_update(None, "user_version", 41).unwrap();
        conn.execute_batch("
            INSERT INTO agents(name, kind, home_dir, created_at, lead) VALUES
                ('worker', 'codex', '/worker', 0, 1),
                ('writer', 'claude', '/writer', 0, 1),
                ('reader', 'antigravity', '/reader', 0, 1);
        ").unwrap();
        drop(conn);

        let store = Store::open(&path).unwrap();
        assert_eq!(count(&store, "SELECT count(*) FROM agents WHERE lead = 1"), 2);
        assert_eq!(count(&store, "SELECT lead FROM agents WHERE name = 'worker'"), 0);
        store.conn.lock().execute("UPDATE agents SET lead = 1 WHERE name = 'worker'", []).unwrap();
        drop(store);
        let reopened = Store::open(&path).unwrap();
        assert_eq!(count(&reopened, "SELECT lead FROM agents WHERE name = 'worker'"), 1);
    }

    #[test]
    fn an_answer_and_its_card_are_saved_together_or_not_at_all() {
        use crate::questions::{Question, Status};
        use serde_json::json;
        let s = Store::open_memory().unwrap();
        let q: Question = serde_json::from_value(json!({"status":"open","created_at":1,"updated_at":1,
            "asker":{"label":"planner","session_id":3,"kind":"codex"},"origin":"human","hop":0,"question":"Add the record?",
            "context":"The mail check needs a record.","example":"e","if_no_answer":"w","note_to_self":"n",
            "options":[{"letter":"a","text":"Yes","action_steps":[{"text":"Add it"}]}]})).unwrap();
        let id = s.insert_question(&q, 20, 200).unwrap().unwrap();
        let answer = json!({"picked":["a"],"words":"","how":"tab","at":2,"delivery":{"status":"pending"}});
        let give = |new: bool| s.answer_question(id, |q| {
            q.status = Status::Answered;
            q.answer = Some(serde_json::from_value(answer.clone())?);
            Ok(new)
        });
        let undo = || s.undo_answer(id, |q, _, _| { q.status = Status::Open; q.answer = None; Ok(None) });
        let state = || (s.question(id).unwrap().unwrap().status, s.cards(None, None, None, None, 9).unwrap().into_iter().map(|c| c.status).collect::<Vec<_>>());
        let fail = |on: &str| s.conn.lock().execute_batch(&format!("CREATE TRIGGER full BEFORE {on} ON cards BEGIN SELECT RAISE(ABORT, 'disk full'); END")).unwrap();
        let heal = || s.conn.lock().execute_batch("DROP TRIGGER full").unwrap();

        fail("INSERT");
        assert!(give(true).is_err());
        assert_eq!(state(), (Status::Open, vec![]));
        heal();
        let (q, card, _) = give(true).unwrap();
        assert_eq!(q.answer.unwrap().action_card_id, Some(card.unwrap().id));
        fail("UPDATE");
        assert!(undo().is_err());
        assert_eq!(state(), (Status::Answered, vec!["open".to_string()]));
        heal();
        assert!(undo().unwrap().opened.is_some());
        assert_eq!(state(), (Status::Open, vec!["withdrawn".to_string()]));
        // An answer that isn't new opens nothing.
        assert!(give(false).unwrap().1.is_none());
        assert_eq!(state(), (Status::Answered, vec!["withdrawn".to_string()]));
    }

    #[test]
    fn closing_a_blocker_skips_a_blocked_question_that_doesnt_read() {
        use crate::questions::{FollowThroughStage, Question, Status};
        use serde_json::json;
        let s = Store::open_memory().unwrap();
        for (n, status) in [(1, "open"), (2, "answered"), (3, "answered"), (4, "answered")] {
            let mut q = json!({"status":status,"created_at":1,"updated_at":1,"asker":{"label":"planner","session_id":3,"kind":"codex"},
                "origin":"human","hop":0,"question":format!("Question {n}?"),"context":"c","example":"e","if_no_answer":"w","note_to_self":"n"});
            if n > 1 { q["follow_through"] = json!({"stage":"blocked","updated_at":1,"blocked_by":1}); }
            let q: Question = serde_json::from_value(q).unwrap();
            assert_eq!(s.insert_question(&q, 20, 200).unwrap().unwrap(), n);
        }
        let damage = |id: i64, record: &str| s.conn.lock().execute("UPDATE questions SET record=?2 WHERE id=?1", params![id, record]).unwrap();
        damage(2, r#"{"follow_through":{"stage":"blocked","blocked_by":1}}"#);
        damage(3, "not JSON");
        let (q, (), rearmed) = s.close_question(1, |q| { q.status = Status::Withdrawn; Ok(()) }).unwrap();
        assert_eq!(q.status, Status::Withdrawn);
        assert_eq!(rearmed.0.iter().map(|(q, _)| q.id).collect::<Vec<_>>(), [4]);
        assert_eq!(s.question(4).unwrap().unwrap().follow_through.unwrap().stage, FollowThroughStage::Pending);
    }

    #[test]
    fn damaged_rows_never_stop_the_staging_reminder_or_closing_it() {
        use crate::questions::Question;
        use serde_json::json;
        let s = Store::open_memory().unwrap();
        for n in 1..=6 {
            let q: Question = serde_json::from_value(json!({"status":"answered","created_at":1,"updated_at":1,
                "asker":{"label":"planner","session_id":3,"kind":"codex"},"origin":"human","hop":0,"question":format!("Question {n}?"),
                "context":"c","example":"e","if_no_answer":"w","note_to_self":"n","product":"Shop",
                "follow_through":{"stage":"staging_verified","updated_at":n}})).unwrap();
            assert_eq!(s.insert_question(&q, 20, 200).unwrap().unwrap(), n);
        }
        s.damage_question_for_test(1, "not JSON");
        s.damage_question_for_test(2, r#"{"follow_through":{"stage":"staging_verified","updated_at":2}}"#);
        s.damage_question_for_test(3, r#"{"follow_through":"staging_verified"}"#);
        let text = |c: &crate::cards::Card| json!(c)["summary"].as_str().unwrap().to_owned();
        let open = |now: i64| { let mut cards = s.refresh_staging_cards(now, 100).unwrap(); assert!(cards.len() < 2); cards.pop() };
        assert!(open(103).is_none(), "the damaged ones have waited long enough, but nobody can read them");
        let card = open(106).unwrap();
        assert!(["Q4", "Q5", "Q6"].iter().all(|q| text(&card).contains(q)) && !text(&card).contains("Q1"), "{}", text(&card));

        // Damaged while on the card: the human can still close it, for the ones that read.
        s.damage_question_for_test(4, "[1]");
        let mut done = card.clone();
        done.status = "done".into();
        let (done, silenced) = s.dismiss_staging_card(done).unwrap();
        assert_eq!(silenced.iter().map(|q| q.id).collect::<Vec<_>>(), [5, 6]);
        assert!(open(1000).is_none());

        // A damaged card counts as none, open or closed: the next reminder takes its row,
        // including rows with unexpected JSON field types for nag metadata.
        s.update_question(6, |q| { let f = q.follow_through.as_mut().unwrap(); (f.dismissed, f.updated_at) = (false, 2000); Ok(()) }).unwrap();
        for record in ["not JSON", "{}", r#"{"covers":7}"#, r#"{"pending_alert":"yes","last_nagged_at":{}}"#] {
            s.damage_card_for_test(done.id, record);
            let next = open(2100).unwrap();
            assert_eq!((next.id, next.status.as_str()), (done.id, "open"), "{record}");
            assert!(open(2100).is_none(), "{record}");
        }
        // When the last question leaves, a damaged open row is retired so open-card queries keep working.
        s.damage_card_for_test(done.id, "not JSON");
        s.update_question(6, |q| { q.follow_through = None; Ok(()) }).unwrap();
        assert!(open(2100).is_none());
        assert!(s.cards(None, None, Some(&["open"]), None, 50).unwrap().is_empty());
        assert!(s.due_card_nags(2100).unwrap().is_empty());
    }

    #[test]
    fn migration_v39_discards_only_legacy_antigravity_cache_clocks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("muster.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..38] { conn.execute_batch(sql).unwrap(); }
        conn.pragma_update(None, "user_version", 38).unwrap();
        conn.execute_batch(r#"
            INSERT INTO sessions(id, channel_id, kind, name, cwd, state, state_since, cols, rows, created_at, last_turn_at)
            VALUES (1, 1, 'antigravity', 'live', '/demo', 'idle', 50, 80, 24, 0, 10),
                   (2, 1, 'antigravity', 'asleep', '/demo', 'exited', 60, 80, 24, 0, 20),
                   (3, 1, 'claude', 'writer', '/demo', 'idle', 70, 80, 24, 0, 30),
                   (4, 1, 'codex', 'reader', '/demo', 'idle', 80, 80, 24, 0, 40);
            INSERT INTO agents(id, name, kind, home_dir, created_at, session_id, resume_id, asleep_at)
            VALUES (7, 'asleep', 'antigravity', '/demo', 0, 2, 'sleeping', 60),
                   (8, 'closed', 'antigravity', '/demo', 0, NULL, 'closed', NULL),
                   (70, 'writer', 'claude', '/demo', 0, 3, 'writing', NULL);
            INSERT INTO runtime_state(key, record) VALUES
                ('agent-turn:7', '["sleeping",20]'), ('agent-turn:8', '["closed",15]'),
                ('agent-turn:70', '["writing",30]'), ('other:7', '42');
        "#).unwrap();
        drop(conn);

        let store = Store::open(&path).unwrap();
        let sessions = store.load_sessions().unwrap();
        let turns: Vec<_> = sessions.iter().map(|s| s.info.last_turn_at).collect();
        assert_eq!(turns, [None, None, Some(30), Some(40)]);
        let agents = store.load_agents().unwrap();
        assert_eq!((agents[0].asleep_at, agents[0].resume_id.as_deref()), (Some(60), Some("sleeping")));
        assert_eq!(agents[1].resume_id.as_deref(), Some("closed"));
        let saved = |store: &Store, id| store.load_runtime::<(String, i64)>(&format!("agent-turn:{id}")).unwrap();
        assert_eq!(saved(&store, 7), None);
        assert_eq!(saved(&store, 8), None);
        assert_eq!(saved(&store, 70), Some(("writing".into(), 30)));
        assert_eq!(store.load_runtime::<i64>("other:7").unwrap(), Some(42));

        // Later starts keep the clocks recorded by the new backend.
        let mut live = sessions[0].info.clone();
        live.last_turn_at = Some(90);
        store.update_session(&live).unwrap();
        store.save_runtime("agent-turn:8", &("closed", 95)).unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(store.load_sessions().unwrap()[0].info.last_turn_at, Some(90));
        assert_eq!(saved(&store, 8), Some(("closed".into(), 95)));
    }

    #[test]
    fn migration_v36_recovers_new_finals_without_resending_historical_ones() {
        use crate::agent_reply::FinalDelivery;
        let dir = std::env::temp_dir().join(format!("muster-final-migration-{:x}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("muster.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..35] { conn.execute_batch(sql).unwrap(); }
        conn.pragma_update(None, "user_version", 35).unwrap();
        conn.execute_batch("INSERT INTO agent_messages(id,from_label,from_session,to_agent,origin,hop,created_at,reply)
            VALUES(1,'alpha',1,2,'human',1,0,'old answer'), (2,'alpha',1,2,'human',1,1,NULL)").unwrap();
        drop(conn);
        let store = Store::open(&path).unwrap();
        assert!(store.pending_final_messages().unwrap().is_empty());
        let old = store.agent_message(1).unwrap().unwrap();
        assert_eq!((old.reply.as_deref(), old.final_delivery), (Some("old answer"), None));
        store.commit_hook(&(), Some((2, "new answer")), None, None, None, None).unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(store.pending_final_messages().unwrap(), vec![2]);
        assert!(store.settle_final(2, &FinalDelivery::Returned).unwrap());
        assert!(!store.settle_final(2, &FinalDelivery::Pending).unwrap());
        assert!(store.pending_final_messages().unwrap().is_empty());
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn usage_callbacks_coalesce_same_millisecond_advances_and_ignore_idle_repeats() {
        use crate::antigravity_usage::{Reported, STATE_KEY, Stored};
        let store = Store::open_memory().unwrap();
        let report = |short, week| [
            Reported { bucket: "gemini-5h", used_percentage: short, resets_at: Some(5000) },
            Reported { bucket: "gemini-weekly", used_percentage: week, resets_at: Some(9000) },
        ];
        store.record_antigravity_usage((1, 1), &report(10.0, 24.0), 10).unwrap();
        store.record_antigravity_usage((1, 1), &report(11.0, 23.8), 20).unwrap();
        store.record_antigravity_usage((1, 1), &report(12.0, 24.0), 20).unwrap();
        store.record_antigravity_usage((1, 1), &report(12.0, 24.0), 700_000).unwrap();
        let saved: Stored = store.load_runtime(STATE_KEY).unwrap().unwrap();
        assert_eq!(saved.buckets["gemini-weekly"].observed_at, 20);
        assert_eq!(saved.buckets["gemini-5h"].observed_at, 20);
        // One row per bucket and millisecond, holding the later callback's figures.
        let rows = store.usage_history(0).unwrap();
        assert_eq!(rows.len(), 4);
        for (minutes, bucket) in [(300, "gemini-5h"), (10080, "gemini-weekly")] {
            assert_eq!(rows.iter().rfind(|r| r.2 == minutes).unwrap().3, saved.buckets[bucket].point());
        }
    }

    #[test]
    fn usage_fresh_antigravity_reports_renew_repeats_and_space_history_heartbeats() {
        use crate::antigravity_usage::{Reported, STATE_KEY, Stored};
        use crate::usage_history::HEARTBEAT_MS;
        let store = Store::open_memory().unwrap();
        let send = |tab, at, short, weekly_reset, opus| {
            store.record_antigravity_usage((tab, 1), &[
                Reported { bucket: "gemini-weekly", used_percentage: 24.0, resets_at: Some(weekly_reset) },
                Reported { bucket: "3p-weekly", used_percentage: 0.0, resets_at: None },
                Reported { bucket: "gemini-5h", used_percentage: short, resets_at: Some(5000) },
                Reported { bucket: "3p-5h", used_percentage: opus, resets_at: Some(5000) },
            ], at).unwrap();
        };
        let snapshot = || store.load_runtime::<Stored>(STATE_KEY).unwrap().unwrap();
        let weekly = || store.usage_history(0).unwrap().into_iter().filter(|r| r.2 == 10080)
            .map(|r| (r.3.at, r.3.resets_at)).collect::<Vec<_>>();
        send(1, 0, 10.0, 9000, 5.0);
        send(1, HEARTBEAT_MS - 1, 11.0, 9001, 5.0);
        assert_eq!(snapshot().buckets["gemini-weekly"].observed_at, HEARTBEAT_MS - 1);
        assert_eq!(weekly().len(), 2);
        send(1, HEARTBEAT_MS, 12.0, 8999, 5.0);
        let saved = snapshot();
        assert_eq!(saved.buckets["gemini-weekly"].resets_at, Some(9000));
        assert_eq!(saved.buckets["3p-weekly"].observed_at, HEARTBEAT_MS);
        let rows = weekly();
        assert_eq!(rows.len(), 4);
        assert!(rows.contains(&(HEARTBEAT_MS, Some(9000))));
        assert!(rows.contains(&(HEARTBEAT_MS, None)));

        // From a tab not heard before, one figure that moved back leaves the report undated: it
        // renews nothing, even alongside an advance.
        send(2, 2 * HEARTBEAT_MS, 13.0, 9002, 4.0);
        let mixed = snapshot();
        assert_eq!(mixed.buckets["gemini-5h"].used_percentage, 13.0);
        assert_eq!(mixed.buckets["3p-5h"], saved.buckets["3p-5h"]);
        assert_eq!(mixed.buckets["gemini-weekly"], saved.buckets["gemini-weekly"]);
        assert_eq!(mixed.buckets["3p-weekly"], saved.buckets["3p-weekly"]);
        // The same quota again, or a third tab's copy of what is stored, renews nothing either.
        send(2, 3 * HEARTBEAT_MS, 13.0, 9002, 4.0);
        send(3, 3 * HEARTBEAT_MS, 13.0, 9002, 5.0);
        assert_eq!(snapshot().buckets, mixed.buckets);
        assert_eq!(weekly(), rows);
        // Tab 2 fetching again after all of that does, lower figure included.
        send(2, 4 * HEARTBEAT_MS, 13.0, 9002, 4.5);
        let fresh = snapshot();
        assert_eq!(fresh.buckets["3p-5h"].used_percentage, 4.5);
        assert!(fresh.buckets.values().all(|b| b.observed_at == 4 * HEARTBEAT_MS));
        assert_eq!(fresh.buckets["gemini-weekly"].resets_at, Some(9000));
        assert_eq!(weekly().len(), rows.len() + 2);
    }

    #[test]
    fn usage_antigravity_recovers_from_invalid_runtime_json() {
        use crate::antigravity_usage::{Reported, STATE_KEY, Stored};
        let store = Store::open_memory().unwrap();
        store.conn.lock().execute("INSERT INTO runtime_state(key, record) VALUES (?1, '{')", [STATE_KEY]).unwrap();
        let report = [Reported { bucket: "gemini-5h", used_percentage: 10.0, resets_at: Some(5000) }];
        store.record_antigravity_usage((1, 1), &report, 10).unwrap();
        let saved: Stored = store.load_runtime(STATE_KEY).unwrap().unwrap();
        assert_eq!(saved.buckets["gemini-5h"].used_percentage, 10.0);
        assert_eq!(store.usage_history(0).unwrap()[0].3, saved.buckets["gemini-5h"].point());
    }

    #[test]
    fn usage_upgrade_repairs_history_entry_points_inserts_and_quota() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("muster.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..39] { conn.execute_batch(sql).unwrap(); }
        conn.execute_batch(r#"
            PRAGMA user_version=39;
            INSERT INTO usage_history VALUES
                ('antigravity','gemini',10080,10,24,5000),
                ('antigravity','gemini',10080,20,24,5001),
                ('antigravity','gemini',10080,700000,24,5000),
                ('antigravity','gemini',10080,30,18,5000),
                ('antigravity','3p',300,5000000,0,NULL),
                ('antigravity','3p',300,5100000,100,5000),
                ('codex','codex',300,10,18,5000),
                ('codex','codex',300,20,18,5001),
                ('codex','codex',300,30,17,5000);
            INSERT INTO runtime_state VALUES ('antigravity-usage',
                '{"buckets":{"gemini-weekly":{"used_percentage":18,"resets_at":5000,"observed_at":30},
                "3p-5h":{"used_percentage":100,"resets_at":5000,"observed_at":5100000}}}');
        "#).unwrap();
        drop(conn);
        let store = Store::open(&path).unwrap();
        assert_eq!(store.usage_history(0).unwrap().len(), 3);
        assert!(store.usage_history(40).unwrap().iter().all(|r| r.3.at == 10 || r.3.at == 5_000_000));
        let saved: crate::antigravity_usage::Stored = store.load_runtime(crate::antigravity_usage::STATE_KEY).unwrap().unwrap();
        assert_eq!(saved.buckets["gemini-weekly"].used_percentage, 24.0);
        assert_eq!(saved.buckets["gemini-weekly"].observed_at, 10);
        assert_eq!(saved.buckets["3p-5h"].resets_at, None);
        let lag = crate::usage_history::Sample { tool: "codex", account: "codex".into(), window_minutes: 300,
            at: 40, used: 17.5, resets_at: Some(5001) };
        assert_eq!(store.record_usage_history(&[lag]).unwrap(), 0);
    }

    #[test]
    fn usage_backfills_merge_with_live_history_before_selecting_the_entry_point() {
        let store = Store::open_memory().unwrap();
        let sample = |at, used| Sample { tool: "codex", account: "codex".into(),
            window_minutes: 300, at, used, resets_at: Some(5000) };
        store.record_usage_history(&[sample(20, 11.0), sample(40, 12.0)]).unwrap();
        store.import_usage_history(&[sample(10, 8.0), sample(30, 9.0), sample(50, 11.0)]).unwrap();
        assert_eq!(store.usage_history(35).unwrap().iter().map(|r| r.3.at).collect::<Vec<_>>(), [20, 40]);
        store.import_usage_history(&[sample(15, 13.0)]).unwrap();
        assert_eq!(store.usage_history(60).unwrap()[0].3.at, 15);
        assert_eq!(store.record_usage_history(&[sample(70, 12.5)]).unwrap(), 0);
    }

    #[test]
    fn usage_shared_chart_ignores_rejected_neighbors() {
        use crate::usage::HistoryAccount;
        let group = [HistoryAccount { name: "Shared".into(), account: "g".into(), folders: vec!["a".into(), "b".into()] }];
        let chart = |store: &Store, since| {
            let h = crate::usage_history::build(&store.usage_history(since).unwrap(), &group, 40 * 60_000, since);
            h.series[0].points.iter().map(|p| p.used).collect::<Vec<_>>()
        };
        let sample = |account: &str, min: i64, used, reset| Sample { tool: "claude", account: account.into(),
            window_minutes: 300, at: min * 60_000, used, resets_at: Some(reset) };
        let store = Store::open_memory().unwrap();
        store.record_usage_history(&[sample("a", 0, 2.0, 5000), sample("b", 1, 33.0, 600)]).unwrap();
        // B's older window expired, but A's accepted one is still running.
        assert_eq!(store.import_usage_history(&[sample("b", 11, 32.0, 5000)]).unwrap(), 1);
        for since in [0, 10, 12] {
            assert_eq!(chart(&store, since * 60_000), [2.0]);
        }
    }

    #[test]
    fn usage_shared_chart_uses_repeats_for_freshness_even_when_not_plotted() {
        use crate::usage::HistoryAccount;
        let group = [HistoryAccount { name: "Shared".into(), account: "g".into(), folders: vec!["a".into(), "b".into()] }];
        let sample = |account: &str, min: i64, used| Sample { tool: "claude", account: account.into(),
            window_minutes: 300, at: min * 60_000, used, resets_at: Some(5000) };
        let store = Store::open_memory().unwrap();
        store.record_usage_history(&[sample("a", 0, 33.0), sample("b", 5, 33.0), sample("a", 31, 1.0)]).unwrap();
        // B renewed the account five minutes in. Changing the chart range
        // must not turn the resulting 26-minute gap into a stale interval.
        for since in [0, 10 * 60_000, 32 * 60_000] {
            let h = crate::usage_history::build(&store.usage_history(since).unwrap(), &group, 40 * 60_000, since);
            assert_eq!(h.series[0].points.len(), 1);
            assert_eq!(h.series[0].points[0].used, 33.0);
        }
    }

    #[test]
    fn usage_claude_reset_drift_uses_the_last_confirmation_in_store_and_chart() {
        use crate::usage::{HistoryAccount, parse_report};
        let store = Store::open_memory().unwrap();
        store.start_usage_run(1, 1, Some("/a".into())).unwrap();
        let send = |at, api, used, reset| {
            let r = parse_report(&serde_json::json!({"api_duration_ms": api, "rate_limits": {
                "seven_day": {"used_percentage":used,"resets_at":reset}
            }}), at);
            store.apply_usage(1, 1, &r, at).unwrap();
        };
        send(0, 0, 33, 5000);
        send(60_000, 1, 33, 5000);
        send(32 * 60_000, 2, 33, 4400); // confirmed at minute 1
        send(33 * 60_000, 3, 1, 4399); // confirmed at minute 32
        let obs = &store.usage_observations().unwrap()[0].2;
        assert_eq!((obs.reading.used_percentage, obs.reading.resets_at), (1.0, 4399));
        let rows = store.usage_history(0).unwrap();
        let expected = Point { at: 32 * 60_000, used: 1.0, resets_at: Some(4399) };
        assert_eq!(rows.last().unwrap().3, expected);
        let group = [HistoryAccount { name: "A".into(), account: "a".into(), folders: vec!["dir:/a".into()] }];
        let chart = crate::usage_history::build(&rows, &group, 33 * 60_000, 0);
        assert_eq!(chart.series[0].points.last(), Some(&expected));
    }

    #[test]
    fn usage_claude_confirmations_survive_v43_replay_and_taps_resume_after_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("muster.db");
        let store = Store::open(&path).unwrap();
        let sample = |at, used, reset| Sample { tool: "claude", account: "a".into(),
            window_minutes: 10080, at, used, resets_at: Some(reset) };
        let live = [sample(10, 33.0, 5000), sample(2_000_000, 0.0, 5000),
            sample(2_100_000, 1.0, 5000), sample(2_200_000, 2.0, 5000)];
        assert_eq!(store.record_usage_history(&live).unwrap(), 4);
        drop(store);
        // A v43 process opens the newer schema without migrating and replays
        // an earlier tap, using only the original six history columns.
        let old = Connection::open(&path).unwrap();
        reconcile_history(&old, "claude", "a", 10080, vec![sample(1, 20.0, 5000).point()]).unwrap();
        drop(old);
        let store = Store::open(&path).unwrap();
        let rows = store.usage_history(0).unwrap();
        assert_eq!(rows.iter().filter(|r| r.4).map(|r| r.3).collect::<Vec<_>>(), live.map(|s| s.point()));
        assert_eq!(store.import_usage_history(&[sample(3_000_000, 32.0, 5000),
            sample(5_001_000, 1.0, 10000)]).unwrap(), 1);
        assert_eq!(store.usage_history(0).unwrap().last().unwrap().3, sample(5_001_000, 1.0, 10000).point());
        assert_eq!(store.prune_usage_history(5_000_000).unwrap(), 5);
        assert_eq!(store.usage_history(0).unwrap().len(), 1);
    }

    #[test]
    fn usage_v44_confirmations_move_out_of_legacy_replay_and_follow_login_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("muster.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..44] { conn.execute_batch(sql).unwrap(); }
        conn.execute_batch(r#"
            PRAGMA user_version=44;
            INSERT INTO usage_observations VALUES ('a','seven_day',
                '{"used_percentage":1,"resets_at":5000,"observed_at":2100000,
                  "reported_at":2101000,"session_id":1,"generation":1}');
            INSERT INTO usage_history VALUES
                ('claude','a',10080,1,30,5000,0),
                ('claude','a',10080,10,33,5000,1),
                ('claude','a',10080,2000000,0,5000,1),
                ('claude','a',10080,2100000,1,5000,1);
        "#).unwrap();
        drop(conn);
        let store = Store::open(&path).unwrap();
        let readings = store.usage_history(0).unwrap();
        assert_eq!(readings.iter().map(|r| (r.3.used, r.4)).collect::<Vec<_>>(),
            [(30.0, false), (33.0, true), (0.0, true), (1.0, true)]);
        drop(store);
        // Login changed while running an older backend. Its two deletes
        // must also clear the confirmations it doesn't know about.
        let old = Connection::open(&path).unwrap();
        old.execute_batch("DELETE FROM usage_observations WHERE account='a';
            DELETE FROM usage_history WHERE tool='claude' AND account='a';").unwrap();
        drop(old);
        assert!(Store::open(&path).unwrap().usage_history(0).unwrap().is_empty());
    }

    #[test]
    fn usage_claude_plan_change_survives_upgrade_tap_replay_and_restart() {
        use crate::usage::{HistoryAccount, Window, parse_report};
        use crate::usage_history::{self, ImportState, TapLogs};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("muster.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..43] { conn.execute_batch(sql).unwrap(); }
        // Pre-upgrade the history had no source. A cached heartbeat has made
        // the peak look current, but the observation has its real evidence time.
        conn.execute_batch(r#"
            PRAGMA user_version=43;
            INSERT INTO usage_observations VALUES ('dir:/a','seven_day',
                '{"used_percentage":33,"resets_at":1798200000,"observed_at":1797706355912,
                  "reported_at":1797928729325,"session_id":1,"generation":1}');
            INSERT INTO usage_history VALUES
                ('claude','dir:/a',10080,1797706355912,33,1798200000),
                ('claude','dir:/a',10080,1797928729000,33,1798200000);
        "#).unwrap();
        drop(conn);

        let now = 1_797_928_729_326;
        let store = Store::open(&path).unwrap();
        store.start_usage_run(2, 1, Some("/a".into())).unwrap();
        let send = |at, api, week| {
            let r = parse_report(&serde_json::json!({"api_duration_ms": api, "rate_limits": {
                "five_hour": {"used_percentage":12,"resets_at":1797939600},
                "seven_day": {"used_percentage":week,"resets_at":1798200000}
            }}), at);
            store.apply_usage(2, 1, &r, at).unwrap();
        };
        send(now, 0, 0);
        send(now + 1000, 10, 0);
        send(now + 2000, 20, 1);
        send(now + 3000, 30, 2);
        send(now + 60_000, 30, 32); // idle
        drop(store);
        let store = Store::open(&path).unwrap();
        let obs = store.usage_observations().unwrap();
        let weekly = &obs.iter().find(|o| o.1 == Window::SevenDay).unwrap().2;
        assert_eq!((weekly.reading.used_percentage, weekly.observed_at), (2.0, Some(now + 2000)));
        assert_eq!(obs.iter().find(|o| o.1 == Window::FiveHour).unwrap().2.observed_at, Some(now));

        let tap = |at, used| format!(r#"{{"at":{at},"rate_limits":{{"seven_day":{{"used_percentage":{used},"resets_at":1798200000}}}}}}"#);
        let file = dir.path().join("claude-bar.jsonl");
        let import = |state: &mut ImportState| {
            let (samples, mut next) = usage_history::read_tap_logs(&[TapLogs { dir: dir.path().into() }],
                &[("/a".into(), "dir:/a".into())], Path::new("/a"), state, 0, now + 3_600_000);
            let count = store.import_usage_history(&usage_history::thin(samples, &mut next.peaks)).unwrap();
            *state = next;
            count
        };
        // A legitimate earlier backfill forces reconciliation across the drop.
        let mut state = ImportState::default();
        std::fs::write(&file, [tap(1797706300, 30), tap(1797928735, 32), tap(1797928740, 0)].join("\n") + "\n").unwrap();
        assert_eq!(import(&mut state), 1);
        use std::io::Write;
        writeln!(std::fs::OpenOptions::new().append(true).open(&file).unwrap(), "{}", tap(1797930735, 33)).unwrap();
        assert_eq!(import(&mut state), 0);
        assert_eq!(import(&mut ImportState::default()), 0);
        assert_eq!(store.usage_observations().unwrap(), obs);
        let group = [HistoryAccount { name: "A".into(), account: "g".into(), folders: vec!["dir:/a".into()] }];
        let chart = |since| {
            let h = usage_history::build(&store.usage_history(since).unwrap(), &group, now + 3_600_000, since);
            h.series[1].points.iter().map(|p| p.used).collect::<Vec<_>>()
        };
        assert_eq!(chart(0), [30.0, 33.0, 0.0, 1.0, 2.0]);
        assert_eq!(chart(now + 1500), [1.0, 2.0]);
        assert_eq!(chart(now + 5000), [2.0]);
    }

    #[test]
    fn usage_claude_live_supersedes_taps_already_imported_and_protects_shared_chart() {
        use crate::usage::HistoryAccount;
        use crate::usage_history::build;
        let store = Store::open_memory().unwrap();
        let sample = |account: &str, at, used| Sample { tool: "claude", account: account.into(),
            window_minutes: 10080, at, used, resets_at: Some(50000) };
        let at = crate::usage::STALE_AFTER_MS + 100;
        store.record_usage_history(&[sample("a", 10, 33.0)]).unwrap();
        store.import_usage_history(&[sample("b", at - 1, 32.0), sample("b", at, 33.0),
            sample("b", at + 1, 34.0), sample("c", at + 2, 32.0)]).unwrap();
        assert_eq!(store.record_usage_history(&[sample("b", at, 1.0), sample("b", at, 2.0)]).unwrap(), 2);
        let rows = store.usage_history(0).unwrap();
        assert_eq!(rows.iter().filter(|r| r.1 == "b").count(), 1);
        let group = [HistoryAccount { name: "Shared".into(), account: "g".into(), folders: vec!["a".into(), "b".into(), "c".into()] }];
        let h = build(&rows, &group, at + 100, 0);
        assert_eq!(h.series[0].points.iter().map(|p| p.used).collect::<Vec<_>>(), [33.0, 2.0]);
        let h = build(&store.usage_history(at + 3).unwrap(), &group, at + 100, at + 3);
        assert_eq!(h.series[0].points, [sample("b", at, 2.0).point()]);
    }

    #[test]
    fn usage_history_starts_with_the_confirmed_readings_and_keeps_only_news() {
        use crate::usage_history::Sample;
        let dir = std::env::temp_dir().join(format!("muster-usage-history-{:x}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("muster.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..36] { conn.execute_batch(sql).unwrap(); }
        conn.pragma_update(None, "user_version", 36).unwrap();
        // Confirmed (observed_at set) readings seed the history; an unconfirmed one doesn't.
        conn.execute_batch(r#"INSERT INTO usage_observations(account, window, record) VALUES
            ('dir:/a', 'seven_day', '{"used_percentage":41.5,"resets_at":2000,"observed_at":1000,"reported_at":1001,"session_id":1,"generation":1}'),
            ('dir:/a', 'five_hour', '{"used_percentage":12,"resets_at":1500,"observed_at":null,"reported_at":1001,"session_id":1,"generation":1}'),
            ('dir:/b', 'seven_day', 'not json')"#).unwrap();
        drop(conn);
        let store = Store::open(&path).unwrap();
        let rows = store.usage_history(0).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].0.as_str(), rows[0].1.as_str(), rows[0].2), ("claude", "dir:/a", 10080));
        assert_eq!(rows[0].3, crate::usage_history::Point { at: 1000, used: 41.5, resets_at: Some(2000) });
        // Only a changed figure (or a heartbeat later) is stored; the window before `since` keeps
        // its newest reading as the line's entry point.
        let s = |at, used| Sample { tool: "codex", account: "codex".into(), window_minutes: 300, at, used, resets_at: None };
        assert_eq!(store.record_usage_history(&[s(10, 5.0), s(20, 5.0), s(30, 6.0), s(25, 9.0)]).unwrap(), 2);
        let codex: Vec<i64> = store.usage_history(15).unwrap().iter().filter(|r| r.0 == "codex").map(|r| r.3.at).collect();
        assert_eq!(codex, vec![10, 30]);
        let codex: Vec<i64> = store.usage_history(40).unwrap().iter().filter(|r| r.0 == "codex").map(|r| r.3.at).collect();
        assert_eq!(codex, vec![30]);
        // A login change forgets that folder's history; retention drops old readings.
        store.clear_usage("dir:/a").unwrap();
        assert!(store.usage_history(0).unwrap().iter().all(|r| r.0 != "claude"));
        assert_eq!(store.prune_usage_history(20).unwrap(), 1);
        assert_eq!(store.usage_history(0).unwrap().len(), 1);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn profile_migration_keeps_legacy_sessions_on_default() {
        let conn = Connection::open_in_memory().unwrap();
        for sql in &MIGRATIONS[..12] { conn.execute_batch(sql).unwrap(); }
        conn.pragma_update(None, "user_version", 12).unwrap();
        conn.execute_batch("INSERT INTO sessions(id, channel_id, kind, name, cwd, state, state_since, cols, rows, created_at)
            VALUES (1, 1, 'claude', 'old', '/fixture', 'exited', 0, 80, 24, 0);").unwrap();
        let store = Store { conn: std::sync::Arc::new(Mutex::new(conn)), directory: std::env::temp_dir().join(format!("muster-store-test-{:x}", rand::random::<u64>())) };
        store.migrate().unwrap();
        assert_eq!(store.load_sessions().unwrap()[0].info.account_profile_id, None);
        assert!(store.account_profiles().unwrap().is_empty());
        store.migrate().unwrap();
        assert_eq!(store.load_sessions().unwrap().len(), 1);
    }

    fn ended(id: SessionId, channel_id: ChannelId, at: i64) -> EndedSession {
        EndedSession {
            id, channel_id, channel_name: "old name".into(), channel_archived: false, kind: SessionKind::Claude,
            name: format!("s{id}"), title: Some("a title".into()), cwd: "/tmp/demo".into(), account_profile_id: Some(3),
            agent: None, conversation: None, model: None, effort: None, exit_code: None, created_at: at - 10, ended_at: at,
        }
    }

    #[test]
    fn a_retired_session_leaves_its_record_with_the_channel_as_it_is_now() {
        let store = Store::open_memory().unwrap();
        let mut ch = crate::mcp::guard::test_channel(0);
        ch.name = "alpha".into();
        ch.id = store.insert_channel(&ch).unwrap();
        let mut info = crate::mcp::guard::test_session(0, None);
        info.channel_id = ch.id;
        info.id = store.insert_session(&StoredSession { info: info.clone(), extra_args: vec![] }).unwrap();
        // The run's hooks named its conversation: the record takes it from there.
        let runtime = HookSession { generation: 1, conversation: Some("conv-1".into()), ..Default::default() };
        store.commit_hook(&serde_json::json!({}), None, None, None, Some((&info, &runtime)), None).unwrap();
        store.retire_session(info.id, None, Some((&ended(info.id, ch.id, 500), 1))).unwrap();
        assert!(store.load_sessions().unwrap().is_empty());
        let list = store.ended_sessions(10).unwrap();
        assert_eq!(list.len(), 1);
        let e = &list[0];
        assert_eq!((e.id, e.channel_name.as_str(), e.channel_archived), (info.id, "alpha", false));
        assert_eq!((e.conversation.as_deref(), e.account_profile_id, e.ended_at), (Some("conv-1"), Some(3), 500));
        assert_eq!(e.kind, SessionKind::Claude);
        // A renamed channel shows its new name; an archived one says so.
        ch.name = "alpha renamed".into();
        ch.archived = true;
        store.update_channel(&ch).unwrap();
        let e = &store.ended_sessions(10).unwrap()[0];
        assert_eq!((e.channel_name.as_str(), e.channel_archived), ("alpha renamed", true));
        // A channel row that is gone: the name it had when the session closed, as archived.
        store.delete_channel(ch.id).unwrap();
        let e = &store.ended_sessions(10).unwrap()[0];
        assert_eq!((e.channel_name.as_str(), e.channel_archived), ("old name", true));
        assert_eq!(store.ended_session_count().unwrap(), 1);
    }

    #[test]
    fn tabs_closed_before_v46_have_no_model_and_later_ones_keep_theirs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("muster.db");
        // What a backend before v46 writes, also after this one has upgraded the database.
        let older = |conn: &Connection, id: i64| conn.execute(
            "INSERT INTO ended_sessions(id, channel_id, channel_name, kind, name, title, cwd,
                account_profile_id, agent, conversation, exit_code, created_at, ended_at)
             VALUES (?1, 7, 'alpha', 'claude', 'old tab', 'a title', '/tmp/demo', 3, 'Ada', 'conv-1', 0, 5, ?1)", [id]).unwrap();
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..45] { conn.execute_batch(sql).unwrap(); }
        conn.pragma_update(None, "user_version", 45).unwrap();
        older(&conn, 1);
        drop(conn);

        let store = Store::open(&path).unwrap();
        let mut e = ended(2, 7, 2);
        (e.model, e.effort) = (Some("opus".into()), Some("high".into()));
        store.retire_session(2, None, Some((&e, 0))).unwrap();
        older(&store.conn.lock(), 3);
        drop(store);

        let list = Store::open(&path).unwrap().ended_sessions(10).unwrap();
        assert_eq!(list.iter().map(|e| (e.id, e.model.as_deref(), e.effort.as_deref())).collect::<Vec<_>>(),
            [(3, None, None), (2, Some("opus"), Some("high")), (1, None, None)]);
        // The rest of an old row reads as before.
        let old = EndedSession { channel_name: "alpha".into(), channel_archived: true, name: "old tab".into(),
            agent: Some("Ada".into()), conversation: Some("conv-1".into()), exit_code: Some(0), created_at: 5, ..ended(1, 7, 1) };
        assert_eq!(list[2], old);
    }

    #[test]
    fn only_the_closing_runs_hooks_name_its_conversation() {
        let store = Store::open_memory().unwrap();
        let mut info = crate::mcp::guard::test_session(0, None);
        info.id = store.insert_session(&StoredSession { info: info.clone(), extra_args: vec![] }).unwrap();
        // Run 1 named a conversation; run 2 (a fresh start) closed before its first hook.
        let runtime = HookSession { generation: 1, conversation: Some("old".into()), ..Default::default() };
        store.commit_hook(&serde_json::json!({}), None, None, None, Some((&info, &runtime)), None).unwrap();
        store.retire_session(info.id, None, Some((&ended(info.id, 1, 5), 2))).unwrap();
        assert_eq!(store.ended_sessions(1).unwrap()[0].conversation, None);
        // Without a matching hook record, the record's own id (a named agent's resume id) stays.
        let mut e = ended(77, 1, 6);
        e.conversation = Some("resume".into());
        e.agent = Some("Ada".into());
        store.retire_session(77, None, Some((&e, 0))).unwrap();
        assert_eq!(store.ended_sessions(1).unwrap()[0].conversation.as_deref(), Some("resume"));
        // Removing the agent forgets its closed tabs (any case), nobody else's.
        assert_eq!(store.forget_ended_agent("ada").unwrap(), 1);
        assert_eq!(store.ended_sessions(10).unwrap().iter().map(|e| e.id).collect::<Vec<_>>(), [info.id]);
    }

    #[test]
    fn ended_sessions_are_newest_first_and_capped() {
        let store = Store::open_memory().unwrap();
        let total = ENDED_SESSIONS_KEPT as SessionId + 2;
        for id in 1..=total {
            // Two share an end time: the higher id is the newer.
            let at = if id == 2 { 1 } else { id as i64 };
            store.retire_session(id, None, Some((&ended(id, 7, at), 0))).unwrap();
        }
        assert_eq!(store.ended_session_count().unwrap() as i64, ENDED_SESSIONS_KEPT);
        let list = store.ended_sessions(ENDED_SESSIONS_KEPT as usize + 5).unwrap();
        assert_eq!(list[0].id, total);
        // The two oldest (ids 1 and 2, both at time 1) went.
        assert_eq!(list.last().unwrap().id, 3);
        assert_eq!(store.ended_sessions(2).unwrap().iter().map(|e| e.id).collect::<Vec<_>>(), [total, total - 1]);
    }

    #[test]
    fn a_failed_removal_keeps_no_record() {
        let store = Store::open_memory().unwrap();
        let mut info = crate::mcp::guard::test_session(0, None);
        info.id = store.insert_session(&StoredSession { info: info.clone(), extra_args: vec![] }).unwrap();
        store.fail_session_removal_for_test();
        assert!(store.retire_session(info.id, None, Some((&ended(info.id, 1, 5), 0))).is_err());
        assert_eq!(store.ended_session_count().unwrap(), 0);
        // A record for another session is refused.
        assert!(store.retire_session(info.id, None, Some((&ended(info.id + 1, 1, 5), 0))).is_err());
    }

    #[test]
    fn an_unknown_kind_is_skipped_not_fatal() {
        let store = Store::open_memory().unwrap();
        store.retire_session(1, None, Some((&ended(1, 1, 5), 0))).unwrap();
        store.retire_session(2, None, Some((&ended(2, 1, 6), 0))).unwrap();
        store.conn.lock().execute("UPDATE ended_sessions SET kind='future' WHERE id=2", []).unwrap();
        assert_eq!(store.ended_sessions(10).unwrap().iter().map(|e| e.id).collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn hook_session_state_and_cursor_commit_or_roll_back_together() {
        let store = Store::open_memory().unwrap();
        let mut info = crate::mcp::guard::test_session(0, None);
        info.state = AgentState::Idle;
        info.id = store.insert_session(&StoredSession { info: info.clone(), extra_args: vec![] }).unwrap();
        let cursor = HookCursor { instance: "fixture".into(), sequence: 4 };
        let runtime = HookSession { generation: 42, subagents: 1, last_hook_at: 1234, ..Default::default() };
        info.state = AgentState::Working;
        info.state_detail = Some("Agent".into());
        info.state_since = 1234;
        store.conn.lock().execute_batch("CREATE TRIGGER refuse_hook_runtime BEFORE INSERT ON runtime_state
            WHEN NEW.key LIKE 'hook-session:%' BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;").unwrap();
        assert!(store.commit_hook(&serde_json::json!({}), None, None, Some(&cursor), Some((&info, &runtime)), None).is_err());
        assert_eq!(store.load_sessions().unwrap()[0].info.state, AgentState::Idle);
        assert!(store.load_runtime::<HookCursor>("hook-inbox-cursor").unwrap().is_none());
        assert!(store.load_runtime::<serde_json::Value>("agent-attribution").unwrap().is_none());
        assert!(store.load_hook_session(info.id, 42).unwrap().is_none());
        store.conn.lock().execute_batch("DROP TRIGGER refuse_hook_runtime").unwrap();
        store.commit_hook(&serde_json::json!({}), None, None, Some(&cursor), Some((&info, &runtime)), None).unwrap();
        let saved = &store.load_sessions().unwrap()[0].info;
        assert_eq!((saved.state, saved.state_since, saved.state_detail.as_deref()),
            (AgentState::Working, 1234, Some("Agent")));
        assert_eq!(store.load_runtime::<HookCursor>("hook-inbox-cursor").unwrap(), Some(cursor));
        let saved = store.load_hook_session(info.id, 42).unwrap().unwrap();
        assert_eq!((saved.subagents, saved.last_hook_at), (1, 1234));
        assert!(store.load_hook_session(info.id, 43).unwrap().is_none());
        store.retire_session(info.id, None, None).unwrap();
        assert!(store.load_hook_session(info.id, 42).unwrap().is_none());
    }

    #[test]
    fn terminal_generations_survive_record_cleanup_and_replacement() {
        let directory = std::env::temp_dir().join(format!("muster-generations-{}", crate::paths::random_token()));
        let path = directory.join("state.sqlite");
        {
            let store = Store::open(&path).unwrap();
            assert_eq!(store.next_terminal_generation(42).unwrap(), 43);
            store.conn.lock().execute("DELETE FROM terminal_runs", []).unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.next_terminal_generation(0).unwrap(), 44);
        assert_eq!(store.next_terminal_generation(100).unwrap(), 101);
        store.fail_runtime_writes_for_test();
        assert!(store.next_terminal_generation(0).is_err());
        drop(store);
        std::fs::remove_dir_all(directory).unwrap();
    }

    fn count(s: &Store, sql: &str) -> i64 {
        s.conn.lock().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn migration_v4_puts_live_channels_in_window_1() {
        let conn = Connection::open_in_memory().unwrap();
        let s = Store { conn: std::sync::Arc::new(Mutex::new(conn)), directory: std::env::temp_dir().join(format!("muster-store-test-{:x}", rand::random::<u64>())) };
        // Apply v1..v3 only, add channels the old way, then run the rest.
        {
            let c = s.conn.lock();
            for sql in &MIGRATIONS[..3] {
                c.execute_batch(sql).unwrap();
            }
            c.pragma_update(None, "user_version", 3).unwrap();
            for (id, ws, order, archived) in [(1, 1, 5, 0), (2, 2, 0, 0), (3, 1, 1, 1), (4, 1, 2, 0)] {
                c.execute(
                    "INSERT INTO channels (id, workspace_id, name, cwd, owns_worktree, port_base, archived,
                                           created_at, last_read_at, sort_order)
                     VALUES (?1, ?2, 'n', '/', 0, 20000, ?4, 0, 0, ?3)",
                    params![id, ws, order, archived],
                )
                .unwrap();
            }
        }
        s.migrate().unwrap();
        let wins = s.load_windows().unwrap();
        assert_eq!(wins.len(), 1);
        assert_eq!((wins[0].id, wins[0].name.as_str()), (1, "1"));
        let chans = s.load_channels().unwrap();
        let live: Vec<(ChannelId, Option<WindowId>, i64, bool)> = chans
            .iter()
            .filter(|c| !c.archived)
            .map(|c| (c.id, c.window_id, c.sort_order, c.auto_named))
            .collect();
        assert_eq!(
            live,
            vec![(1, Some(1), 2, false), (2, Some(1), 0, false), (4, Some(1), 1, false)]
        );
        assert_eq!(chans.iter().find(|c| c.id == 3).unwrap().window_id, None);
        // Round trip of the new columns.
        let mut c = chans[0].clone();
        c.auto_named = true;
        c.first_prompt = Some("fix it".into());
        c.window_id = Some(7);
        s.update_channel(&c).unwrap();
        let back = s.load_channels().unwrap().into_iter().find(|x| x.id == c.id).unwrap();
        assert!(back.auto_named);
        assert_eq!(back.first_prompt.as_deref(), Some("fix it"));
        assert_eq!(back.window_id, Some(7));
        s.upsert_window(2, "two", 5, 6).unwrap();
        s.upsert_window(2, "zwei", 9, 0).unwrap();
        let w = &s.load_windows().unwrap()[1];
        assert_eq!((w.id, w.name.as_str(), w.last_focused_at, w.created_at), (2, "zwei", 9, 6));
        s.delete_window(2).unwrap();
        assert_eq!(s.load_windows().unwrap().len(), 1);
    }

    #[test]
    fn migration_v5_puts_sessions_in_their_channels_window() {
        let conn = Connection::open_in_memory().unwrap();
        let s = Store { conn: std::sync::Arc::new(Mutex::new(conn)), directory: std::env::temp_dir().join(format!("muster-store-test-{:x}", rand::random::<u64>())) };
        {
            let c = s.conn.lock();
            for sql in &MIGRATIONS[..4] {
                c.execute_batch(sql).unwrap();
            }
            c.pragma_update(None, "user_version", 4).unwrap();
            c.execute("INSERT INTO windows (id, name, created_at) VALUES (2, '2', 0)", []).unwrap();
            // Channel 1 in window 1, channel 2 in window 2, channel 3 archived (no window).
            for (id, win, archived) in [(1, Some(1), 0), (2, Some(2), 0), (3, None, 1)] {
                c.execute(
                    "INSERT INTO channels (id, workspace_id, name, cwd, owns_worktree, port_base, archived,
                                           created_at, last_read_at, sort_order, window_id)
                     VALUES (?1, 1, 'n', '/', 0, 20000, ?3, 0, 0, 0, ?2)",
                    params![id, win, archived],
                )
                .unwrap();
            }
            for (id, ch) in [(10, 1), (11, 2), (12, 2), (13, 3), (14, 99)] {
                c.execute(
                    "INSERT INTO sessions (id, channel_id, kind, name, cwd, state, state_since, cols, rows, created_at)
                     VALUES (?1, ?2, 'shell', 's', '/', 'exited', 0, 80, 24, 0)",
                    params![id, ch],
                )
                .unwrap();
            }
        }
        s.migrate().unwrap();
        let got: Vec<(SessionId, Option<WindowId>)> =
            s.load_sessions().unwrap().iter().map(|x| (x.info.id, x.info.window_id)).collect();
        assert_eq!(got, vec![(10, Some(1)), (11, Some(2)), (12, Some(2)), (13, None), (14, None)]);
        assert!(s.load_windows().unwrap().iter().all(|w| w.layout.is_none()));
        // Round trips: a session's window, a window's layout (upserts keep it).
        let mut info = s.load_sessions().unwrap()[0].info.clone();
        info.window_id = Some(2);
        s.update_session(&info).unwrap();
        assert_eq!(s.load_sessions().unwrap()[0].info.window_id, Some(2));
        let layout = serde_json::json!({"type": "split", "children": []});
        s.set_window_layout(2, Some(&layout)).unwrap();
        s.upsert_window(2, "two", 3, 0).unwrap();
        let w = s.load_windows().unwrap().into_iter().find(|w| w.id == 2).unwrap();
        assert_eq!((w.name.as_str(), w.layout), ("two", Some(layout)));
        s.set_window_layout(2, None).unwrap();
        assert!(s.load_windows().unwrap().iter().all(|w| w.layout.is_none()));
        let mut new = s.load_sessions().unwrap()[1].clone();
        new.info.window_id = Some(7);
        let id = s.insert_session(&new).unwrap();
        assert_eq!(s.load_sessions().unwrap().iter().find(|x| x.info.id == id).unwrap().info.window_id, Some(7));
    }

    #[test]
    fn migration_v7_creates_agent_tables() {
        use crate::agents::{Agent, AgentMessage, Origin};
        let conn = Connection::open_in_memory().unwrap();
        let s = Store { conn: std::sync::Arc::new(Mutex::new(conn)), directory: std::env::temp_dir().join(format!("muster-store-test-{:x}", rand::random::<u64>())) };
        {
            let c = s.conn.lock();
            for sql in &MIGRATIONS[..6] {
                c.execute_batch(sql).unwrap();
            }
            c.pragma_update(None, "user_version", 6).unwrap();
        }
        s.migrate().unwrap();
        assert_eq!(count(&s, "PRAGMA user_version"), MIGRATIONS.len() as i64);
        assert!(s.load_agents().unwrap().is_empty());
        let mut b = Agent {
            account_profile_id: None,
            provider: crate::openrouter::Provider::OpenRouter,
            id: 0,
            name: "Scout".into(),
            kind: SessionKind::Codex,
            model: Some("gpt-6-sol".into()),
            effort: None,
            persona: "Finds things.".into(),
            home_dir: "/data/agents/scout".into(),
            working_location: Default::default(), reset_on_next_start: false, handoff: None,
            permissions: Permissions::default(),
            accepts_origins: vec![Origin::Human, Origin::Schedule],
            channel_id: None,
            session_id: None,
            resume_id: None,
            created_at: 5,
            autostart: false, sleep_after_min: None, asleep_at: None, self_handoff: false, self_handoff_at: None, tools_up_front: false, lead: false, merge_pr: false, spawn_workspaces: Vec::new(),
        };
        b.id = s.insert_agent(&b).unwrap();
        // Names are unique case-insensitively.
        let mut dup = b.clone();
        dup.name = "scout".into();
        assert!(s.insert_agent(&dup).is_err());
        s.update_agent_runtime(b.id, Some(8), Some(42), Some("abc-123")).unwrap();
        let back = &s.load_agents().unwrap()[0];
        assert_eq!((back.channel_id, back.session_id, back.resume_id.as_deref()), (Some(8), Some(42), Some("abc-123")));
        assert_eq!(back.accepts_origins, vec![Origin::Human, Origin::Schedule]);
        assert_eq!(back.model.as_deref(), Some("gpt-6-sol"));
        assert_eq!(back.provider, crate::openrouter::Provider::OpenRouter);
        let mut sub = back.clone();
        sub.provider = crate::openrouter::Provider::Subscription;
        s.update_agent_config(&sub).unwrap();
        assert_eq!(s.load_agents().unwrap()[0].provider, crate::openrouter::Provider::Subscription);
        // Rows from before v17 (and anything unreadable) are the subscription.
        s.conn.lock().execute("UPDATE agents SET provider = 'bogus'", []).unwrap();
        assert_eq!(s.load_agents().unwrap()[0].provider, crate::openrouter::Provider::Subscription);
        // Sleep (v24): off by default; the setting is config, asleep is its own write.
        assert_eq!((back.sleep_after_min, back.asleep_at), (None, None));
        s.update_agent_config(&crate::agents::Agent { sleep_after_min: Some(45), ..sub.clone() }).unwrap();
        s.set_agent_asleep(b.id, Some(7_000), Some(3)).unwrap();
        let slept = &s.load_agents().unwrap()[0];
        assert_eq!((slept.sleep_after_min, slept.asleep_at), (Some(45), Some(7_000)));
        assert_eq!(s.agent_asleep_generation(b.id).unwrap(), Some(3));
        s.set_agent_asleep(b.id, None, None).unwrap();
        assert_eq!(s.agent_asleep_generation(b.id).unwrap(), None);
        // An older backend reads only `autostart`: while asleep it reads 0, so a rollback never
        // starts an asleep agent at its own start; this backend still sees the setting.
        let col = |s: &Store| count(s, "SELECT autostart FROM agents");
        s.update_agent_config(&crate::agents::Agent { autostart: true, ..sub.clone() }).unwrap();
        assert_eq!(col(&s), 1);
        s.set_agent_asleep(b.id, Some(8_000), None).unwrap();
        assert_eq!(col(&s), 0);
        let asleep = s.load_agents().unwrap()[0].clone();
        assert!(asleep.autostart);
        // A config change while asleep keeps the column at 0 (and the setting).
        s.update_agent_config(&crate::agents::Agent { persona: "Asleep.".into(), ..asleep.clone() }).unwrap();
        assert_eq!(col(&s), 0);
        assert!(s.load_agents().unwrap()[0].autostart);
        s.update_agent_config(&crate::agents::Agent { autostart: false, ..asleep.clone() }).unwrap();
        assert!(!s.load_agents().unwrap()[0].autostart);
        s.update_agent_config(&crate::agents::Agent { autostart: true, ..asleep.clone() }).unwrap();
        // Awake: the column holds the setting again.
        s.set_agent_asleep(b.id, None, None).unwrap();
        assert_eq!(col(&s), 1);
        assert!(s.load_agents().unwrap()[0].autostart);
        // An older backend that turned autostart on while it was asleep keeps it on.
        s.update_agent_config(&crate::agents::Agent { autostart: false, ..asleep.clone() }).unwrap();
        s.set_agent_asleep(b.id, Some(9_000), None).unwrap();
        s.conn.lock().execute("UPDATE agents SET autostart = 1", []).unwrap();
        assert!(s.load_agents().unwrap()[0].autostart);
        s.set_agent_asleep(b.id, None, None).unwrap();
        assert_eq!(col(&s), 1);
        s.update_agent_config(&crate::agents::Agent { autostart: false, asleep_at: None, ..asleep.clone() }).unwrap();
        s.conn.lock().execute("UPDATE agents SET sleep_after_min = 1", []).unwrap();
        let back2 = &s.load_agents().unwrap()[0];
        assert_eq!((back2.sleep_after_min, back2.asleep_at), (Some(crate::sleep::AFTER_MIN), None));

        let m = AgentMessage {
            id: 0,
            from: "human".into(),
            from_session: None,
            to_agent: b.id,
            to_session: Some(42),
            origin: Origin::Schedule,
            hop: 2,
            reply_to: Some(9),
            created_at: 1_000,
            reply: None,
            replied_at: None,
            final_delivery: None,
            text: None,
            refused: None,
            to_name: None,
            cold_idle_ms: None,
            answer: None, quiet: false, shown_at: None, expired_at: None, terminal: false,
        };
        let id = s.insert_agent_message(&m).unwrap();
        s.insert_agent_message(&AgentMessage { created_at: 10, ..m.clone() }).unwrap();
        assert_eq!(s.count_agent_messages_since(b.id, 500).unwrap(), 1);
        assert_eq!(s.count_agent_messages_since(b.id, 0).unwrap(), 2);
        s.set_agent_message_reply(id, "done", 2_000).unwrap();
        let got = s.agent_message(id).unwrap().unwrap();
        assert_eq!((got.origin, got.hop, got.reply_to), (Origin::Schedule, 2, Some(9)));
        assert_eq!(got.reply.as_deref(), Some("done"));
        s.delete_agent_message(id).unwrap();
        assert!(s.agent_message(id).unwrap().is_none());
        // The cap is checked with the insert.
        let fresh = AgentMessage { created_at: 5_000, ..m.clone() };
        assert_eq!(s.insert_agent_message_capped(&fresh, 4_000, 1, None).unwrap().map(|_| ()), Ok(()));
        assert_eq!(s.insert_agent_message_capped(&fresh, 4_000, 1, None).unwrap(), Err(CapHit::All(DailyUsage { count: 1, oldest: 5_000 })));
        assert_eq!(s.count_agent_messages_since(b.id, 4_000).unwrap(), 1);
        s.delete_agent(b.id).unwrap();
        assert!(s.load_agents().unwrap().is_empty());
    }

    #[test]
    fn daily_cap_own_answers_count_only_new_messages() {
        use crate::agents::{AgentMessage, Origin, Route, message_record};

        let store = Store::open_memory().unwrap();
        store.conn.lock().execute_batch(
            "INSERT INTO agents (name, kind, home_dir, created_at, session_id) VALUES
             ('manager', 'claude', '/manager', 1, 20), ('worker', 'codex', '/worker', 1, 30)",
        ).unwrap();
        let agents = store.load_agents().unwrap();
        let manager = agents.iter().find(|a| a.name == "manager").unwrap();
        let worker = agents.iter().find(|a| a.name == "worker").unwrap();
        let new = Route { origin: Origin::Human, hop: 0, reply_to: None };
        let report = message_record(manager, "worker", Some(30), new, "report");
        // All three asks predate the window. The first also came from a previous session.
        for sid in [10, 20, 20] {
            let mut ask = message_record(worker, "manager", Some(sid), new, "check this");
            ask.created_at = 100;
            let id = store.insert_agent_message(&ask).unwrap();
            store.insert_agent_message(&AgentMessage { reply_to: Some(id), ..report.clone() }).unwrap();
        }
        for _ in 0..2 {
            store.insert_agent_message(&report).unwrap();
        }
        store.insert_refused_agent_message(&report, "refused").unwrap();
        assert_eq!(store.count_agent_messages_since(manager.id, 101).unwrap(), 2);

        let other = store.insert_agent_message(&message_record(worker, "human", None, new, "another ask")).unwrap();
        store.insert_agent_message(&AgentMessage { reply_to: Some(other), ..report.clone() }).unwrap();
        assert_eq!(store.count_agent_messages_since(manager.id, 101).unwrap(), 3);

        // The same label alone cannot claim a system message or a former agent's asks.
        for (session, at) in [(None, 100), (Some(9), 0)] {
            let mut ask = message_record(worker, "manager", session, new, "check this");
            ask.created_at = at;
            let id = store.insert_agent_message(&ask).unwrap();
            let answer = AgentMessage { reply_to: Some(id), ..report.clone() };
            assert_eq!(store.insert_agent_message_capped(&answer, 101, 3, None).unwrap(), Err(CapHit::All(DailyUsage { count: 3, oldest: report.created_at })));
        }

        // Scheduled answers still consume unattended slots even when the daily cap is full.
        let own = store.insert_agent_message(&message_record(worker, "manager", Some(20), new, "check again")).unwrap();
        let answer = AgentMessage { origin: Origin::Schedule, reply_to: Some(own), ..report };
        assert!(store.insert_agent_message_capped(&answer, 101, 3, Some(1)).unwrap().is_ok());
        assert_eq!(store.insert_agent_message_capped(&answer, 101, 3, Some(1)).unwrap(), Err(CapHit::Unattended(1)));
        assert_eq!(store.count_agent_messages_since(manager.id, 101).unwrap(), 3);
    }

    #[test]
    fn migration_v9_renames_bots_to_agents_on_a_populated_db() {
        use crate::agents::Origin;
        let conn = Connection::open_in_memory().unwrap();
        let s = Store { conn: std::sync::Arc::new(Mutex::new(conn)), directory: std::env::temp_dir().join(format!("muster-store-test-{:x}", rand::random::<u64>())) };
        {
            let c = s.conn.lock();
            for sql in &MIGRATIONS[..8] {
                c.execute_batch(sql).unwrap();
            }
            c.pragma_update(None, "user_version", 8).unwrap();
            c.execute(
                "INSERT INTO bots (id, name, kind, model, persona, home_dir, permissions, accepts_origins, session_id,
                                   resume_id, created_at, channel_id)
                 VALUES (3, 'Ada', 'claude', 'opus', 'Reviews.', '/d/bots/ada', '{\"claude_mode\":\"plan\"}',
                         '[\"human\"]', 7, 'conv-1', 5, 4)",
                [],
            )
            .unwrap();
            for (id, at, reply) in [(1, 100, Some("ok")), (2, 200, None)] {
                c.execute(
                    "INSERT INTO bot_messages (id, from_label, to_bot, to_session, origin, hop, created_at, reply)
                     VALUES (?1, 'human', 3, 7, 'human', 0, ?2, ?3)",
                    params![id, at, reply],
                )
                .unwrap();
            }
        }
        s.migrate().unwrap();
        assert_eq!(count(&s, "PRAGMA user_version"), MIGRATIONS.len() as i64);
        assert_eq!(count(&s, "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('bots', 'bot_messages', 'bot_messages_to')"), 0);
        assert_eq!(count(&s, "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'agent_messages_to'"), 1);
        // Every field survives; new ones get their defaults.
        let a = &s.load_agents().unwrap()[0];
        assert_eq!((a.id, a.name.as_str(), a.model.as_deref(), a.home_dir.as_str()), (3, "Ada", Some("opus"), "/d/bots/ada"));
        assert_eq!((a.session_id, a.channel_id, a.resume_id.as_deref()), (Some(7), Some(4), Some("conv-1")));
        assert_eq!(a.permissions.claude_mode, ClaudeMode::Plan);
        assert!(!a.autostart);
        // An agent from before migration v33 is never a lead.
        assert!(!a.lead);
        let m = s.agent_message(1).unwrap().unwrap();
        assert_eq!((m.to_agent, m.reply.as_deref(), m.text.as_deref(), m.refused.as_deref()), (3, Some("ok"), None, None));
        assert_eq!(m.to_name.as_deref(), Some("Ada"));
        assert_eq!(s.count_agent_messages_since(3, 0).unwrap(), 2);
        // Refused messages are kept for the log but never count toward the cap.
        let mut r = m.clone();
        r.text = Some("from a cron".into());
        r.origin = Origin::Schedule;
        r.created_at = 300;
        let rid = s.insert_refused_agent_message(&r, "Ada accepts only human").unwrap();
        assert_eq!(s.count_agent_messages_since(3, 0).unwrap(), 2);
        assert_eq!(s.insert_agent_message_capped(&r, 0, 2, None).unwrap(), Err(CapHit::All(DailyUsage { count: 2, oldest: 100 })));
        // Newest first, filtered, paged.
        let ids = |v: Vec<crate::agents::AgentMessage>| v.into_iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(ids(s.agent_messages(None, None, 10).unwrap()), vec![rid, 2, 1]);
        assert_eq!(ids(s.agent_messages(Some(3), Some(rid), 1).unwrap()), vec![2]);
        assert!(s.agent_messages(Some(99), None, 10).unwrap().is_empty());
        assert_eq!(s.agent_message(rid).unwrap().unwrap().refused.as_deref(), Some("Ada accepts only human"));
        // Config round trip.
        let mut a = a.clone();
        a.autostart = true;
        a.persona = "New.".into();
        s.update_agent_config(&a).unwrap();
        let back = &s.load_agents().unwrap()[0];
        assert!(back.autostart && back.persona == "New." && back.session_id == Some(7));
        // Nothing left to do on the next open.
        s.migrate().unwrap();
        assert_eq!(s.load_agents().unwrap().len(), 1);
    }

    #[test]
    fn refused_messages_are_pruned_by_age_and_count() {
        let s = Store::open_memory().unwrap();
        let m = crate::agents::AgentMessage {
            id: 0,
            from: "human".into(),
            from_session: None,
            to_agent: 1,
            to_session: None,
            origin: crate::agents::Origin::Human,
            hop: 0,
            reply_to: None,
            created_at: 100,
            reply: None,
            replied_at: None,
            final_delivery: None,
            text: Some("x".into()),
            refused: None,
            to_name: None,
            cold_idle_ms: None,
            answer: None, quiet: false, shown_at: None, expired_at: None, terminal: false,
        };
        let delivered = s.insert_agent_message(&m).unwrap();
        for at in [100, 200, 300, 400, 500] {
            s.insert_refused_agent_message(&crate::agents::AgentMessage { created_at: at, ..m.clone() }, "no").unwrap();
        }
        // Older than 250 goes; of the rest, only the newest 2 stay. Delivered rows never go.
        assert_eq!(s.prune_refused_agent_messages(250, 2).unwrap(), 3);
        let left: Vec<i64> = s.agent_messages(None, None, 10).unwrap().iter().map(|m| m.created_at).collect();
        assert_eq!(left, vec![500, 400, 100]);
        assert!(s.agent_message(delivered).unwrap().is_some());
    }

    #[test]
    fn concurrent_capped_inserts_never_overshoot() {
        let s = Store::open_memory().unwrap();
        let m = crate::agents::AgentMessage {
            id: 0,
            from: "human".into(),
            from_session: None,
            to_agent: 1,
            to_session: Some(1),
            origin: crate::agents::Origin::Human,
            hop: 0,
            reply_to: None,
            created_at: 100,
            reply: None,
            replied_at: None,
            final_delivery: None,
            text: None,
            refused: None,
            to_name: None,
            cold_idle_ms: None,
            answer: None, quiet: false, shown_at: None, expired_at: None, terminal: false,
        };
        let ok = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|sc| {
            for _ in 0..16 {
                sc.spawn(|| {
                    for _ in 0..5 {
                        if s.insert_agent_message_capped(&m, 0, 7, None).unwrap().is_ok() {
                            ok.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                    }
                });
            }
        });
        assert_eq!(ok.into_inner(), 7);
        assert_eq!(s.count_agent_messages_since(1, 0).unwrap(), 7);
    }

    #[test]
    fn event_retention() {
        let s = Store::open_memory().unwrap();
        let v = serde_json::json!({"x": 1});
        // Channel 1: 10 old + 20 new hook events; channel 2: 3 new; no channel: 2 old.
        for i in 0..10 {
            s.insert_event(Some(1), None, EventKind::Hook, &v, 100 + i).unwrap();
        }
        for i in 0..20 {
            s.insert_event(Some(1), None, EventKind::StateChange, &v, 10_000 + i)
                .unwrap();
        }
        for i in 0..3 {
            s.insert_event(Some(2), None, EventKind::McpCall, &v, 10_000 + i)
                .unwrap();
        }
        for i in 0..2 {
            s.insert_event(None, None, EventKind::Hook, &v, 50 + i).unwrap();
        }
        let n = s.prune_events(5_000, 15).unwrap();
        assert_eq!(n, (12 + 5, 0));
        assert_eq!(count(&s, "SELECT COUNT(*) FROM events WHERE channel_id = 1"), 15);
        assert_eq!(count(&s, "SELECT COUNT(*) FROM events WHERE channel_id = 2"), 3);
        // The newest ones of channel 1 are kept.
        assert_eq!(count(&s, "SELECT MIN(ts) FROM events WHERE channel_id = 1"), 10_005);
        assert_eq!(s.timeline(1, None, 100).unwrap().len(), 15);
    }

    #[test]
    fn retention_never_prunes_history() {
        let s = Store::open_memory().unwrap();
        let v = serde_json::json!({});
        let history = [
            EventKind::Note,
            EventKind::Prompt,
            EventKind::AgentPost,
            EventKind::Approval,
            EventKind::SessionStarted,
            EventKind::SessionExited,
            EventKind::System,
        ];
        // Old history, then far more (old and new) noise than the per-channel cap.
        for k in history {
            s.insert_event(Some(1), Some(3), k, &v, 1).unwrap();
        }
        for i in 0..50 {
            s.insert_event(
                Some(1),
                Some(3),
                NOISE_EVENT_KINDS[i % 3],
                &v,
                if i < 25 { 2 } else { 10_000 },
            )
            .unwrap();
        }
        s.prune_events(5_000, 5).unwrap();
        let left = s.timeline(1, None, 1000).unwrap();
        for k in history {
            assert!(left.iter().any(|e| e.kind == k), "{k:?} was pruned");
        }
        let noise = left.iter().filter(|e| NOISE_EVENT_KINDS.contains(&e.kind)).count();
        assert_eq!(noise, 5);
        assert_eq!(left.len(), history.len() + 5);
    }

    #[test]
    fn session_events_removed_with_session() {
        let s = Store::open_memory().unwrap();
        let v = serde_json::json!({});
        s.insert_event(Some(1), Some(7), EventKind::Hook, &v, 1).unwrap();
        s.insert_event(Some(1), Some(7), EventKind::StateChange, &v, 2).unwrap();
        s.insert_event(Some(1), Some(7), EventKind::Prompt, &v, 3).unwrap();
        s.insert_event(Some(1), Some(8), EventKind::Hook, &v, 4).unwrap();
        assert_eq!(s.delete_session_events(7).unwrap(), 2);
        let left: Vec<_> = s
            .timeline(1, None, 10)
            .unwrap()
            .into_iter()
            .map(|e| (e.session_id, e.kind))
            .collect();
        assert_eq!(left, vec![(Some(7), EventKind::Prompt), (Some(8), EventKind::Hook)]);
    }

    #[test]
    fn sids_roundtrip() {
        let s = Store::open_memory().unwrap();
        assert!(s.session_sids().unwrap().is_empty());
        for id in [3, 4] {
            s.conn
                .lock()
                .execute(
                    "INSERT INTO sessions (id, channel_id, kind, name, cwd, state, state_since, cols, rows, created_at)
                     VALUES (?1, 1, 'shell', 's', '/', 'exited', 0, 80, 24, 0)",
                    [id],
                )
                .unwrap();
        }
        let m = vec!["MUSTER_RUN=ab".to_string(), "MUSTER_SESSION_ID=3".to_string()];
        s.set_session_sid(3, Some(4242), &m).unwrap();
        s.set_session_sid(4, Some(4343), &m[..1]).unwrap();
        s.add_reap(7, 4444, &m).unwrap();
        let mut got = s.session_sids().unwrap();
        got.sort();
        assert_eq!(
            got,
            vec![(3, 4242, m.clone()), (4, 4343, m[..1].to_vec()), (7, 4444, m.clone())]
        );
        // Legacy single-marker rows still parse.
        s.conn
            .lock()
            .execute("UPDATE sessions SET run_marker = 'MUSTER_TOKEN=x' WHERE id = 4", [])
            .unwrap();
        assert!(
            s.session_sids()
                .unwrap()
                .contains(&(4, 4343, vec!["MUSTER_TOKEN=x".to_string()]))
        );
        // Survivors are kept for the next attempt.
        s.clear_session_sids(&[4, 7].into_iter().collect()).unwrap();
        let ids: Vec<SessionId> = s.session_sids().unwrap().into_iter().map(|r| r.0).collect();
        assert_eq!(ids, vec![4, 7]);
        s.remove_reap(7, 4444).unwrap();
        // A removed session's surviving record moves to the reap list.
        s.keep_sid_for_reap(4).unwrap();
        s.delete_session(4).unwrap();
        assert_eq!(
            s.session_sids().unwrap(),
            vec![(4, 4343, vec!["MUSTER_TOKEN=x".to_string()])]
        );
        s.keep_sid_for_reap(3).unwrap(); // no sid recorded: nothing to keep
        assert_eq!(s.session_sids().unwrap().len(), 1);
        s.clear_session_sids(&Default::default()).unwrap();
        assert!(s.session_sids().unwrap().is_empty());
    }
}

impl Store {
    pub fn card_dir(&self, id: i64) -> std::path::PathBuf {
        self.directory.join("cards").join(id.to_string())
    }

    /// Tests: replace a card's stored record, as damage on disk would.
    #[cfg(test)]
    pub(crate) fn damage_card_for_test(&self, id: i64, record: impl rusqlite::ToSql) {
        assert_eq!(self.conn.lock().execute("UPDATE cards SET record=?2 WHERE id=?1", params![id, record]).unwrap(), 1);
    }

    /// Tests: the same, with text that isn't UTF-8.
    #[cfg(test)]
    pub(crate) fn garble_card_for_test(&self, id: i64) {
        assert_eq!(self.conn.lock().execute("UPDATE cards SET record=CAST(x'7b22ff227d' AS TEXT) WHERE id=?1", [id]).unwrap(), 1);
    }

    /// Tests: give a card the external id an earlier version let its poster choose.
    #[cfg(test)]
    pub(crate) fn set_card_key_for_test(&self, id: i64, key: &str) {
        assert_eq!(self.conn.lock().execute("UPDATE cards SET external_id=?2, record=json_set(record, '$.external_id', ?2) WHERE id=?1", params![id, key]).unwrap(), 1);
    }

    /// Tests: make a row question `n`'s stall reminder, whatever its record says.
    #[cfg(test)]
    pub(crate) fn make_stall_for_test(&self, id: i64, n: i64) {
        assert_eq!(self.conn.lock().execute("UPDATE cards SET source=?2, external_id=?3 WHERE id=?1",
            params![id, crate::cards::FOLLOW_THROUGH, crate::cards::stall_key(n)]).unwrap(), 1);
    }

    /// Tests: give both cards the same revision, so a save that goes to the wrong row succeeds.
    #[cfg(test)]
    pub(crate) fn align_revisions_for_test(&self, a: i64, b: i64) {
        self.conn.lock().execute("UPDATE cards SET updated_at=(SELECT max(updated_at) FROM cards WHERE id IN (?1, ?2)),
            record=json_set(record, '$.updated_at', (SELECT max(updated_at) FROM cards WHERE id IN (?1, ?2))) WHERE id IN (?1, ?2)", [a, b]).unwrap();
    }

    /// Tests: the same for a question.
    #[cfg(test)]
    pub(crate) fn damage_question_for_test(&self, id: i64, record: impl rusqlite::ToSql) {
        assert_eq!(self.conn.lock().execute("UPDATE questions SET record=?2 WHERE id=?1", params![id, record]).unwrap(), 1);
    }

    pub fn card(&self, id: i64) -> anyhow::Result<crate::cards::Card> {
        let record: String = self.conn.lock().query_row("SELECT record FROM cards WHERE id=?1", [id], |r| r.get(0))
            .with_context(|| format!("unknown action card {id}"))?;
        Self::row_card(id, &record)
    }

    /// The row says which card it is, as for a question: a save must never reach another row.
    fn row_card(id: i64, record: &str) -> anyhow::Result<crate::cards::Card> {
        let mut c: crate::cards::Card = serde_json::from_str(record)?;
        c.id = id;
        Ok(c)
    }

    /// Newest first. No `statuses`: any, including cards card-writer still has.
    pub fn cards(&self, source: Option<&str>, external: Option<&str>, statuses: Option<&[&str]>,
        project: Option<&str>, limit: usize) -> anyhow::Result<Vec<crate::cards::Card>> {
        let statuses = statuses.map(serde_json::to_string).transpose()?;
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT id, record FROM cards WHERE (?1 IS NULL OR source=?1)
            AND (?2 IS NULL OR external_id=?2) AND (?3 IS NULL OR status IN (SELECT value FROM json_each(?3)))
            AND (?4 IS NULL OR project=?4)
            ORDER BY id DESC LIMIT ?5")?;
        let rows = stmt.query_map(params![source,external,statuses,project,limit], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))?;
        rows.map(|r| { let (id, record) = r?; Self::row_card(id, &record) }).collect()
    }

    /// Use the open-card index and only deserialize cards due on this tick.
    pub fn due_card_nags(&self, now: i64) -> anyhow::Result<Vec<crate::cards::Card>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT id, record FROM cards
            WHERE status='open' AND (snoozed_until IS NULL OR snoozed_until <= ?1)
            AND (json_extract(record, '$.pending_alert') = 1 OR
                coalesce(json_extract(record, '$.last_nagged_at'), json_extract(record, '$.opened_at'), created_at)
                    + json_extract(record, '$.nag_every_min') * 60000 <= ?1)
            ORDER BY id")?;
        let rows = stmt.query_map([now], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))?;
        rows.map(|r| { let (id, record) = r?; Self::row_card(id, &record) }).collect()
    }

    /// Delivery metadata is independent of the revision a human sees. Compare
    /// both clocks so a racing edit, closure or second tick wins at most once.
    pub fn claim_card_nags(&self, due: Vec<crate::cards::Card>, now: i64)
        -> anyhow::Result<Vec<crate::cards::Card>>
    {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let mut claimed = Vec::new();
        {
            let mut claim = tx.prepare("UPDATE cards SET record =
                json_remove(json_set(record, '$.last_nagged_at', ?1), '$.pending_alert')
                WHERE id=?2 AND updated_at=?3 AND status='open'
                  AND (snoozed_until IS NULL OR snoozed_until <= ?1)
                  AND json_extract(record, '$.last_nagged_at') IS ?4
                  AND coalesce(json_extract(record, '$.pending_alert'), 0) = ?5")?;
            for c in due {
                if claim.execute(params![now, c.id, c.updated_at, c.last_nagged_at, c.pending_alert])? == 1 {
                    claimed.push(c);
                }
            }
        }
        tx.commit()?;
        Ok(claimed)
    }

    /// Read, edit and save a card in one transaction. `edit` returns false to leave it as it is.
    /// Returns the questions that waited for the card as well, if this closed it.
    pub fn update_card(&self, id: i64, edit: impl FnOnce(&mut crate::cards::Card) -> anyhow::Result<bool>)
        -> anyhow::Result<(crate::cards::Card, bool, crate::questions::Rearmed)> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let record: String = tx.query_row("SELECT record FROM cards WHERE id=?1", [id], |r| r.get(0))
            .with_context(|| format!("unknown action card {id}"))?;
        let mut c = Self::row_card(id, &record)?;
        let revision = c.updated_at;
        let changed = edit(&mut c)?;
        let mut rearmed = Default::default();
        if changed {
            rearmed = Self::write_card(&tx, &mut c, Some(revision), |_| Ok(()))?;
            tx.commit()?;
        }
        Ok((c, changed, rearmed))
    }

    /// Compare the revision inside the transaction. A delayed app sync must never undo a click.
    /// Returns the questions that waited for the card, if this closed it.
    pub fn save_card(&self, c: &mut crate::cards::Card, expected: Option<i64>,
        media: impl FnOnce(&mut crate::cards::Card) -> anyhow::Result<()>) -> anyhow::Result<crate::questions::Rearmed> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let rearmed = Self::write_card(&tx, c, expected, media)?;
        tx.commit()?;
        Ok(rearmed)
    }

    fn write_card(tx: &rusqlite::Transaction, c: &mut crate::cards::Card, expected: Option<i64>,
        media: impl FnOnce(&mut crate::cards::Card) -> anyhow::Result<()>) -> anyhow::Result<crate::questions::Rearmed> {
        use crate::questions::{Blocker, is_active};
        let mut was_active = false;
        if let Some(at) = expected {
            c.updated_at = now_ms().max(at + 1);
            // A reminder can land between reading this revision and saving an edit.
            // Preserve its timestamp and never resurrect a delivered pending alert.
            let (before, last, pending): (Record, Option<i64>, bool) = tx.query_row(
                "UPDATE cards SET updated_at=?1 WHERE id=?2 AND updated_at=?3
                 RETURNING status,
                    CASE WHEN json_valid(record) AND typeof(json_extract(record, '$.last_nagged_at')) = 'integer'
                         THEN json_extract(record, '$.last_nagged_at') END,
                    CASE WHEN json_valid(record) AND typeof(json_extract(record, '$.pending_alert')) = 'integer'
                         THEN json_extract(record, '$.pending_alert') != 0 ELSE 0 END",
                params![c.updated_at, c.id, at], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            ).optional()?.context("This card changed. Check it again.")?;
            // A status that doesn't read must not keep the card from being replaced.
            let before = before.0.unwrap_or_default();
            was_active = is_active(&before);
            if before == "open" {
                c.last_nagged_at = c.last_nagged_at.max(last);
                c.pending_alert &= pending;
            }
        } else {
            tx.execute("INSERT INTO cards(source,external_id,status,kind,project,title,created_at,updated_at,record)
                VALUES (?1,?2,'open',?3,?4,?5,?6,?6,'{}')",
                params![c.source,c.fields.external_id,c.fields.kind,c.fields.extra.project,c.fields.title,c.created_at])?;
            c.id = tx.last_insert_rowid();
        }
        media(c)?;
        tx.execute("UPDATE cards SET status=?1,kind=?2,project=?3,title=?4,due_at=?5,snoozed_until=?6,record=?7 WHERE id=?8",
            params![c.status,c.fields.kind,c.fields.extra.project,c.fields.title,c.fields.extra.due_at,
                c.fields.extra.snoozed_until,serde_json::to_string(c)?,c.id])?;
        // Nothing can wait for one of Muster's own reminders.
        if was_active && !is_active(&c.status) && !crate::cards::own_reminder(&c.source) {
            return Self::rearm(tx, Blocker::Card(c.id));
        }
        Ok(Default::default())
    }
}
