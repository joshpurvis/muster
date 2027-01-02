//! Schedules (docs/SCHEDULING_PLAN.md, Phase 1): recurring or one-off messages to a named agent.
//! Each run is an ordinary agent message with origin `schedule` at hop 0, sent through the same
//! path as `agent.ask` (`agents::send_checked`), so the agent's accepted origins, the hop limit and
//! the daily caps all apply.
//!
//! State lives in the store (`schedules`, `schedule_runs`; migration v19) and in memory here. The
//! scheduler is one daemon task (`spawn`): it sleeps on the monotonic clock until the next due
//! slot (at most a minute at a time), reads the wall clock when it wakes, and notices when the
//! two disagree (a suspend, or the clock being set). A slot is claimed in the store (the run row,
//! unique per schedule and slot, together with the schedule's next slot) before anything is
//! delivered, so no slot ever fires twice: not after a crash, a reload or a clock change.
//!
//! Rules (the owner's decisions, docs/SCHEDULING_PLAN.md "Decisions"):
//! - Missed runs (Muster off or asleep at the time): daily and weekly schedules run once when
//!   Muster is back; hourly-or-faster ones skip (`plan::effective_missed`). Catch-ups go one at a
//!   time per agent, spread out.
//! - A busy agent: a run is skipped when the same schedule's previous run is still going,
//!   otherwise it waits in line for up to an hour (`plan::LINE_WAIT_MS`), then is skipped.
//! - Claude subscription agents: scheduled only if they accept the schedule origin; their
//!   recurring schedules expire 7 days after they were made or renewed; quiet hours default on.
//!
//! Phase 2 adds triggers (a `when` that is an event, `triggers.rs`; runs with origin `webhook`),
//! "Then…" steps (`Schedule::then`: after a run, ask another agent one hop further down the same
//! chain, or just notify), and the OpenRouter spend caps (src/spend.rs, checked with every other
//! delivery rule in `agents::precheck`).
//!
//! Phase 3 lets agents propose schedules (`agent.rs`, the MCP tools): a proposal never runs
//! until the human approves it (`Schedule::made_by`), except a one-off reminder an agent sets for
//! itself up to 24 hours ahead. Once made, both are ordinary schedules, so every rule above
//! applies to them. It also adds the file-change trigger (`When::Files`), for folders the human
//! chose in the settings (`Settings::watch_folders`, empty by default).

pub mod agent;
pub mod cron;
pub mod plan;
mod run;
pub mod triggers;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::{AtomicI64, Ordering};

use anyhow::{Context, ensure};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agents::{Agent, Origin};
use crate::hub::{Hub, ServerEvent};
use crate::model::*;
use crate::store::Store;

pub use plan::{Facts, Quiet};

// ----- the clock -----

/// Wall-clock time for the scheduler, injectable so tests can move it.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
}

/// The system clock, plus a fixed offset that only debug builds read from
/// `MUSTER_TEST_CLOCK_OFFSET_MS` (the smoke test's way to be "two days later").
pub struct SystemClock {
    offset_ms: i64,
}

impl SystemClock {
    pub fn from_env() -> Self {
        let offset_ms = if cfg!(debug_assertions) {
            std::env::var("MUSTER_TEST_CLOCK_OFFSET_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(0)
        } else {
            0
        };
        if offset_ms != 0 {
            tracing::warn!("schedules: test clock offset {offset_ms} ms");
        }
        SystemClock { offset_ms }
    }
}

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        now_ms() + self.offset_ms
    }
}

/// A clock tests set by hand.
#[cfg(test)]
#[derive(Default)]
pub struct FakeClock(pub AtomicI64);

#[cfg(test)]
impl Clock for FakeClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

// ----- records -----

/// When a schedule fires: at a time (cron, once), or when something happens (a trigger,
/// Phase 2: its runs have origin `webhook`, shown as "Triggered").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum When {
    /// A cron line (presets are cron lines too), in the schedule's time zone.
    Cron { cron: String },
    /// Once, at this unix ms.
    Once { at: i64 },
    /// A note's text changed (only while the human allows triggers on it), then stayed quiet
    /// for `quiet_min` minutes.
    Note {
        note_id: NoteId,
        #[serde(default = "default_note_quiet")]
        quiet_min: u32,
    },
    /// A branch moved in a local git repository (polled from its ref files).
    Git { repo: String, branch: String },
    /// GitHub, polled through `gh` every `every_min` minutes: a PR opened, or a workflow run
    /// failed (on `branch` only, when given).
    Github {
        repo: String,
        event: GhEvent,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default = "default_gh_every")]
        every_min: u32,
    },
    /// A loopback URL (`POST /api/trigger/<name>` with its secret) or `muster trigger <name>`.
    Url { name: String },
    /// Files appeared or changed in a folder (polled), inside a folder the human allows to be
    /// watched (`Settings::watch_folders`); `pattern` matches file names (`*.pdf`), `recursive`
    /// looks a few levels down. Runs after `quiet_min` minutes without further changes.
    Files {
        folder: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pattern: Option<String>,
        #[serde(default)]
        recursive: bool,
        #[serde(default = "default_note_quiet")]
        quiet_min: u32,
    },
}

fn default_note_quiet() -> u32 {
    triggers::NOTE_QUIET_DEFAULT_MIN
}
fn default_gh_every() -> u32 {
    triggers::GH_EVERY_DEFAULT_MIN
}

impl When {
    /// Fired by events, not the clock.
    pub fn is_trigger(&self) -> bool {
        !matches!(self, When::Cron { .. } | When::Once { .. })
    }
    /// Recurs (expires for Claude subscription agents): cron lines and triggers.
    pub fn recurs(&self) -> bool {
        !matches!(self, When::Once { .. })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GhEvent {
    PrOpened,
    CiFailed,
}

/// The "Then…" steps of a schedule: what runs after a run (or a step) ends, on success (a
/// reply) or on failure. Each step is one hop further down the same chain, so the hop limit
/// (`guard::max_agent_hops`, 8 for a schedule or a trigger) bounds chains.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Then {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_success: Option<Step>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_failure: Option<Step>,
}

/// One step: ask an agent (its prompt may quote the previous reply as `{reply}`), or, on
/// failure only, just notify the human.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub notify: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<i64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub then: Option<Box<Then>>,
}

/// An event waiting for its trigger's run (debounced, or held by the 15-minute floor).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingEvent {
    /// When the first of these events happened.
    pub at: i64,
    /// What happened, one line per event (outside text included: quoted to the agent as data).
    pub text: String,
    /// Data sent with a trigger URL or `muster trigger` (untrusted, size-capped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<String>,
    /// Events merged into this one.
    pub count: u32,
}

/// What a watcher has already seen, kept with the schedule so a restart notices what changed
/// while Muster was off (and fires once for it).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchState {
    /// Git: the branch's commit when last looked at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
    /// GitHub: the newest PR number or workflow run id seen (None: not looked yet; the first
    /// look only records it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_id: Option<u64>,
    /// GitHub CI: the failed runs already seen, as `<run id>.<attempt>` (the latest
    /// `triggers::SEEN_KEEP`), so a run that fails after a newer one did, or fails again on a
    /// re-run, is still noticed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seen: Vec<String>,
    /// Raised each time the trigger is changed to watch something else: a look started before
    /// (a slow `gh` call) whose answer comes back after is thrown away, not saved.
    #[serde(default)]
    pub generation: u64,
    /// Files: the scan boundary (ctime, ns since the epoch): a file whose change time is after
    /// it is new or changed, unless `recent` lists it with that time (None: not looked yet; the
    /// first look only records). It is a little before the look that set it started, never the
    /// newest change seen, so a file changed while a look ran is not skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stamp: Option<u64>,
    /// Files: those already reported whose change time is after `stamp` (path below the
    /// folder, ctime), so the overlap between looks reports nothing twice.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent: Vec<(String, u64)>,
    /// Files with subfolders: the folders seen at the last look (device, inode), sorted. A
    /// folder not among them was made or moved in, and everything in it is new content (a
    /// folder moved in keeps its files' change times). None: not recorded yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dirs: Option<Vec<(u64, u64)>>,
}

/// Who made a schedule when it wasn't the human (Phase 3): an agent's proposal, which never runs
/// until the human approves it, or a one-off reminder an agent set for itself (no approval).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MadeBy {
    /// The agent that made it, and its name then.
    pub agent_id: i64,
    pub agent: String,
    pub session_id: Option<SessionId>,
    pub kind: MadeKind,
    /// Why, in the agent's own words (shown to the human as the agent's).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    pub at: i64,
    /// When the human approved it (a proposal); None: waiting for approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_at: Option<i64>,
    /// A proposal's `replaces` (owner, 27 Nov 2026): the schedule the human's click on Approve
    /// pauses, in the same step (`approve`). Kept in the schedule's JSON record: no migration, and
    /// a backend from before it reads the proposal without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<Replaces>,
}

/// The schedule a proposal replaces, as it was when proposed: its id, its name then (said once it
/// is gone), and when it was made, so an id that ever came back for another schedule is never paused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Replaces {
    pub id: i64,
    pub name: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MadeKind {
    /// Needs the human's approval before it runs.
    Proposal,
    /// A one-off for the agent itself, at most 24 hours ahead: runs without approval.
    Reminder,
}

impl MadeBy {
    pub fn waiting(&self) -> bool {
        self.kind == MadeKind::Proposal && self.approved_at.is_none()
    }
}

/// A schedule made or widened anywhere but a click in Muster's window (the command line,
/// `/api/rpc`, a script, a WebSocket Muster can't tell is the owner's window: `rpc::Via`): it
/// waits, as an agent's proposal does, until the owner approves it with a click, and doesn't run
/// before. The change itself is already in the schedule, so the card shows exactly what the
/// click approves. Changes that only narrow what runs (pause, a lower cap, a rename, removing)
/// apply directly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    /// What was done (in order, no repeats).
    pub what: Vec<HeldWhat>,
    /// When it was first held (scheduler clock).
    pub at: i64,
    /// Where it came from, in words ("not from a click in Muster's window").
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeldWhat {
    /// Made outside the window: a new schedule.
    Made,
    /// Its prompt, timing, steps, note or another widening field changed.
    Changed,
    /// Resumed (it was paused).
    Resumed,
    /// "Skip next" was undone.
    Unskipped,
    /// Renewed for 7 more days (applied by the approval).
    Renewed,
}

/// Held changes of new schedules waiting at once, at most (an agent with a shell can call the
/// API as the owner: this bounds the cards it can pile up).
pub const HELD_NEW_MAX: usize = 10;
/// A new schedule held this long without approval is removed (a held change of an existing
/// one stays: it is the owner's schedule).
pub const HELD_KEEP_MS: i64 = 7 * plan::DAY_MS;

/// Why a schedule is held, as the card and the command line say it.
pub const HELD_WHY: &str = "it came from the command line or a script, not from a click in Muster's window";

/// Hold `s` for the owner's click, adding `what` (where it came from: `why`).
pub(crate) fn hold_change(s: &mut Schedule, what: HeldWhat, why: &str, now: i64) {
    let h = s.held.get_or_insert_with(|| Held { what: Vec::new(), at: now, why: why.to_string() });
    if !h.what.contains(&what) {
        h.what.push(what);
    }
}

/// "If missed": what a slot missed while Muster was off or asleep does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Missed {
    /// Daily and weekly (and one-off) schedules run once; hourly-or-faster skip.
    #[default]
    Auto,
    RunOnce,
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Conversation {
    /// The agent's current conversation.
    #[default]
    Continue,
    /// A new conversation for each run (only once the agent is between turns).
    Fresh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Notify {
    #[default]
    OnFailure,
    Always,
    Never,
}

/// A schedule as stored (the `record` column, with `id` and `agent_id` also in columns).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Schedule {
    pub id: i64,
    pub agent_id: i64,
    pub name: String,
    pub prompt: String,
    pub when: When,
    /// IANA time zone name the cron line (and `{date}`) is read in.
    pub tz: String,
    pub missed: Missed,
    pub conversation: Conversation,
    pub notify: Notify,
    /// Replies are also appended to this note, under a date heading.
    pub note_id: Option<NoteId>,
    /// Runs in the quiet hours (settings) are skipped.
    pub quiet_hours: bool,
    /// At most this many timed runs reach the agent per calendar day in `tz`, each counted
    /// toward the day of its slot (`plan::cap_day`).
    pub daily_cap: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starts_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u32>,
    /// Delivered automatic runs, kept independently of the bounded run history.
    #[serde(default)]
    pub runs_completed: u32,
    pub paused: bool,
    /// "Skip next": this slot is skipped when it comes.
    pub skip_slot: Option<i64>,
    /// The next slot (None: a one-off that ran, or no time ever comes again).
    pub next_run: Option<i64>,
    /// The newest slot handled (run or skipped).
    pub last_slot: Option<i64>,
    /// The newest slot that ran (the 15-minute floor counts from it).
    pub last_fired: Option<i64>,
    /// When this schedule's newest message was submitted to the agent (unix ms, daemon clock):
    /// the floor also counts from it, so a late run doesn't let the next slot follow at once.
    pub last_sent: Option<i64>,
    /// Start of the 7-day window of a Claude subscription agent's recurring schedule.
    pub renewed_at: i64,
    /// The "expires tomorrow" notice was given for this window.
    pub expiry_warned: bool,
    /// The "expired: renew or remove" notice was given for this window (`run::tick`).
    pub expired_told: bool,
    pub created_at: i64,
    pub updated_at: i64,
    /// The "Then…" steps after a run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub then: Option<Then>,
    /// A trigger's event waiting to run at `next_run`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<PendingEvent>,
    /// A watcher's memory (git, GitHub).
    pub watch: WatchState,
    /// A URL trigger's secret (never in `schedule.list`: `trigger.secret` gives it to the human).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    /// Made by an agent (a proposal or its reminder); None: the human made it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub made_by: Option<MadeBy>,
    /// Made or widened outside Muster's window: waits for the owner's click (`Held`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held: Option<Held>,
}

impl Default for Schedule {
    fn default() -> Self {
        Schedule {
            id: 0,
            agent_id: 0,
            name: String::new(),
            prompt: String::new(),
            when: When::Once { at: 0 },
            tz: "UTC".into(),
            missed: Missed::Auto,
            conversation: Conversation::Continue,
            notify: Notify::OnFailure,
            note_id: None,
            quiet_hours: false,
            daily_cap: None,
            starts_at: None,
            ends_at: None,
            max_runs: None,
            runs_completed: 0,
            paused: false,
            skip_slot: None,
            next_run: None,
            last_slot: None,
            last_fired: None,
            last_sent: None,
            renewed_at: 0,
            expiry_warned: false,
            expired_told: false,
            created_at: 0,
            updated_at: 0,
            then: None,
            event: None,
            watch: WatchState::default(),
            secret: None,
            made_by: None,
            held: None,
        }
    }
}

impl Schedule {
    /// A schedule the agent runs or created.
    pub(crate) fn belongs_to(&self, agent_id: i64) -> bool {
        self.agent_id == agent_id || self.made_by.as_ref().is_some_and(|m| m.agent_id == agent_id)
    }

    fn remaining(&self) -> u32 {
        self.max_runs.map_or(u32::MAX, |max| max.saturating_sub(self.runs_completed))
    }

    fn finished(&self, now: i64) -> bool {
        self.remaining() == 0 || self.ends_at.is_some_and(|end| now >= end)
    }

    fn allows(&self, slot: i64) -> bool {
        self.starts_at.is_none_or(|start| slot >= start) && !self.finished(slot)
    }

    /// No event, time or skip can remain queued outside the approved window.
    fn enforce_window(&mut self, now: i64) {
        if self.waiting_approval() || self.finished(now) || self.next_run.is_some_and(|t| !self.allows(t)) {
            self.next_run = None;
            self.skip_slot = None;
            self.event = None;
        }
    }

    fn validate_window(&self) -> anyhow::Result<()> {
        ensure!(self.max_runs.is_none_or(|n| (1..=10_000).contains(&n)), "max_runs must be between 1 and 10000");
        ensure!(self.starts_at.zip(self.ends_at).is_none_or(|(a, b)| a < b), "starts_at must be before ends_at");
        Ok(())
    }

    fn first_run(&self, now: i64) -> anyhow::Result<Option<i64>> {
        // Cron searches strictly after its argument. Include a slot exactly at the start.
        let after = match (&self.when, self.starts_at) {
            (When::Cron { .. }, Some(start)) if start > now => start - 1,
            _ => now,
        };
        Ok(first_slot(&self.when, &self.tz, after)?.filter(|&t| self.allows(t)))
    }

    // A follow-up belongs to its parent even when that parent used the last run.
    fn permits_run(&self, run: &Run, now: i64) -> bool {
        matches!(run.kind, RunKind::Manual | RunKind::Chain) || (self.allows(run.slot) && self.allows(now))
    }

    /// The origin of its runs: `schedule` for timed ones, `webhook` ("Triggered") for triggers.
    pub fn origin(&self) -> Origin {
        if self.when.is_trigger() { Origin::Webhook } else { Origin::Schedule }
    }
    /// The envelope's sender for its own runs.
    pub fn sender(&self) -> String {
        run::sender_of(self.id, self.when.is_trigger())
    }
    /// Approving a new schedule or a renewal starts seven days. Other changes keep the original expiry.
    fn approval_renews(&self) -> bool {
        self.made_by.as_ref().is_some_and(MadeBy::waiting)
            || self.held.as_ref().is_some_and(|h| h.what.iter().any(|w| matches!(w, HeldWhat::Made | HeldWhat::Renewed)))
    }

    /// An agent's proposal the human hasn't approved, or a schedule made or widened outside
    /// Muster's window (`held`): it never runs (no next run is kept) until the owner's click.
    pub fn waiting_approval(&self) -> bool {
        self.held.is_some() || self.made_by.as_ref().is_some_and(MadeBy::waiting)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunKind {
    /// At its time.
    Scheduled,
    /// Late: its time passed while Muster was off or asleep.
    CatchUp,
    /// Run now.
    Manual,
    /// Started by its trigger's event.
    Triggered,
    /// A "Then…" step after another run.
    Chain,
}

impl RunKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RunKind::Scheduled => "scheduled",
            RunKind::CatchUp => "catch_up",
            RunKind::Manual => "manual",
            RunKind::Triggered => "triggered",
            RunKind::Chain => "chain",
        }
    }
    pub fn parse(s: &str) -> RunKind {
        match s {
            "catch_up" => RunKind::CatchUp,
            "manual" => RunKind::Manual,
            "triggered" => RunKind::Triggered,
            "chain" => RunKind::Chain,
            _ => RunKind::Scheduled,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Waiting in line, or sent and waiting for the reply.
    Pending,
    Replied,
    /// Stopped on an approval prompt, a question or an error.
    Blocked,
    /// The turn ended without a reply attributed to the message.
    NoReply,
    /// The agent's process ended.
    Ended,
    TimedOut,
    /// The agent's policy refused it (origin, a daily cap).
    Refused,
    /// Not sent: paused, busy, quiet hours, missed, skipped by the human.
    Skipped,
    /// Couldn't be sent (the agent didn't start, ...).
    Failed,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Pending => "pending",
            Outcome::Replied => "replied",
            Outcome::Blocked => "blocked",
            Outcome::NoReply => "no_reply",
            Outcome::Ended => "ended",
            Outcome::TimedOut => "timed_out",
            Outcome::Refused => "refused",
            Outcome::Skipped => "skipped",
            Outcome::Failed => "failed",
        }
    }
    pub fn parse(s: &str) -> Outcome {
        match s {
            "pending" => Outcome::Pending,
            "replied" => Outcome::Replied,
            "blocked" => Outcome::Blocked,
            "no_reply" => Outcome::NoReply,
            "ended" => Outcome::Ended,
            "timed_out" => Outcome::TimedOut,
            "refused" => Outcome::Refused,
            "skipped" => Outcome::Skipped,
            _ => Outcome::Failed,
        }
    }
    /// What "Notify me: on failure" alerts on.
    pub fn is_failure(self) -> bool {
        matches!(self, Outcome::Blocked | Outcome::NoReply | Outcome::Ended | Outcome::TimedOut | Outcome::Refused | Outcome::Failed)
    }
    pub fn label(self) -> &'static str {
        match self {
            Outcome::Pending => "running",
            Outcome::Replied => "replied",
            Outcome::Blocked => "blocked",
            Outcome::NoReply => "no reply",
            Outcome::Ended => "agent ended",
            Outcome::TimedOut => "timed out",
            Outcome::Refused => "refused",
            Outcome::Skipped => "skipped",
            Outcome::Failed => "failed",
        }
    }
}

/// One run of a schedule (`schedule_runs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub id: i64,
    pub schedule_id: i64,
    /// The planned time (now, for Run now).
    pub slot: i64,
    pub kind: RunKind,
    /// When the scheduler took it up.
    pub started_at: i64,
    /// The agent message, once sent.
    pub msg_id: Option<i64>,
    pub outcome: Outcome,
    pub reason: Option<String>,
    pub finished_at: Option<i64>,
    /// A chain step: the run it follows, its place (`s`/`f` per level) and its agent.
    pub parent: Option<i64>,
    pub step: Option<String>,
    pub agent_id: Option<i64>,
    /// A triggered run: what happened (`PendingEvent` as JSON).
    pub event: Option<String>,
}

impl Run {
    /// A new pending run of `schedule` at `slot`.
    pub fn new(schedule_id: i64, slot: i64, kind: RunKind, now: i64) -> Run {
        Run {
            id: 0,
            schedule_id,
            slot,
            kind,
            started_at: now,
            msg_id: None,
            outcome: Outcome::Pending,
            reason: None,
            finished_at: None,
            parent: None,
            step: None,
            agent_id: None,
            event: None,
        }
    }
    pub fn pending_event(&self) -> Option<PendingEvent> {
        self.event.as_deref().and_then(|e| serde_json::from_str(e).ok())
    }
}

/// The scheduling settings (the sidebar's Channels ⋯ → Scheduling settings).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// "Pause all schedules".
    pub paused: bool,
    /// Quiet hours, `HH:MM` in this machine's time zone; start == end: none.
    pub quiet_start: String,
    pub quiet_end: String,
    /// Unattended messages one agent takes per rolling 24 hours.
    pub unattended_cap: u32,
    /// OpenRouter: the daily dollar cap over every agent, in cents (always on).
    pub spend_cap_cents: u32,
    /// OpenRouter: optional per-agent daily caps, in cents, by agent id.
    pub agent_spend_caps: BTreeMap<i64, u32>,
    /// Folders a file trigger may watch (canonical paths): empty by default, so no file trigger
    /// can be made, and so none can waste usage, until the human adds one.
    pub watch_folders: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            paused: false,
            quiet_start: "23:00".into(),
            quiet_end: "07:00".into(),
            unattended_cap: crate::mcp::guard::UNATTENDED_DAILY_CAP_DEFAULT,
            spend_cap_cents: crate::spend::DEFAULT_CAP_CENTS,
            agent_spend_caps: BTreeMap::new(),
            watch_folders: Vec::new(),
        }
    }
}

/// `HH:MM` -> minutes since midnight.
pub fn parse_hhmm(s: &str) -> Option<u32> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

// ----- limits -----

pub const PROMPT_MAX: usize = 16 * 1024;
pub const NAME_MAX: usize = 80;
pub const MAX_SCHEDULES: usize = 200;
/// Runs kept per schedule.
pub const RUNS_KEEP: usize = 500;
pub const RUNS_DEFAULT: usize = 20;
pub const RUNS_MAX: usize = 200;
/// `{last_reply}` is cut to this many bytes.
pub const LAST_REPLY_MAX: usize = 4000;
/// A one-off schedule is at most this far ahead.
pub const ONCE_MAX_AHEAD_MS: i64 = 366 * 86_400_000;
const SETTINGS_KEY: &str = "schedule-settings";

// ----- the registry -----

#[derive(Default)]
struct Inner {
    list: BTreeMap<i64, Schedule>,
    settings: Settings,
}

pub struct Schedules {
    store: Store,
    clock: parking_lot::RwLock<Arc<dyn Clock>>,
    inner: Mutex<Inner>,
    /// Wakes the scheduler loop (a schedule changed).
    wake: tokio::sync::Notify,
    /// One schedule run at a time per agent (`run::execute`).
    agent_lines: Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>,
    /// Catch-ups are spread out: when the last one started (scheduler clock).
    catchup: tokio::sync::Mutex<Option<i64>>,
    /// When this backend's scheduler started (scheduler clock).
    started_at: std::sync::atomic::AtomicI64,
    /// Schedules already announced as expired (`run::tick`), so clients hear of it once.
    pub(crate) expired_seen: Mutex<std::collections::HashSet<i64>>,
    /// Runs waiting for their reply, woken when the run is ended elsewhere (its prompt was
    /// taken back before it was submitted).
    pub(crate) waiters: Mutex<HashMap<i64, Arc<tokio::sync::Notify>>>,
    /// What each agent proposed or set lately (the per-day limits of `agent.rs`).
    pub(crate) made: agent::MadeLog,
}

impl Schedules {
    pub fn load(store: &Store, clock: Arc<dyn Clock>) -> anyhow::Result<Self> {
        let settings = store.load_runtime::<Settings>(SETTINGS_KEY)?.unwrap_or_default();
        let list = store.load_schedules()?.into_iter().map(|s| (s.id, s)).collect();
        let started_at = clock.now_ms();
        Ok(Schedules {
            store: store.clone(),
            clock: parking_lot::RwLock::new(clock),
            inner: Mutex::new(Inner { list, settings }),
            wake: Default::default(),
            agent_lines: Default::default(),
            catchup: Default::default(),
            started_at: started_at.into(),
            expired_seen: Default::default(),
            waiters: Default::default(),
            made: Default::default(),
        })
    }

    pub fn now(&self) -> i64 {
        self.clock.read().now_ms()
    }

    pub(crate) fn started_at(&self) -> i64 {
        self.started_at.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Tests drive the scheduler with their own clock.
    #[cfg(test)]
    pub fn set_clock(&self, clock: Arc<dyn Clock>) {
        self.started_at.store(clock.now_ms(), std::sync::atomic::Ordering::Relaxed);
        *self.clock.write() = clock;
    }

    pub fn settings(&self) -> Settings {
        self.inner.lock().settings.clone()
    }

    pub fn get(&self, id: i64) -> Option<Schedule> {
        self.inner.lock().list.get(&id).cloned()
    }

    pub fn list(&self) -> Vec<Schedule> {
        self.inner.lock().list.values().cloned().collect()
    }

    /// The schedules and the runs still pending, read together under the lock every claim takes
    /// (`run::handle_due`), so a claim can't fall between the two reads: a one-off whose run was
    /// just claimed shows either its next run or its pending run, never neither.
    pub(crate) fn with_pending(&self) -> anyhow::Result<(Vec<Schedule>, Vec<Run>)> {
        let g = self.inner.lock();
        let pending = self.store.pending_runs()?;
        Ok((g.list.values().cloned().collect(), pending))
    }

    fn line(&self, agent: i64) -> Arc<tokio::sync::Mutex<()>> {
        self.agent_lines.lock().entry(agent).or_default().clone()
    }

    /// Edit schedule `id` under the lock; saved only when `f` succeeds.
    fn edit(&self, id: i64, f: impl FnOnce(&mut Schedule) -> anyhow::Result<()>) -> anyhow::Result<Schedule> {
        self.edit_if(id, |_| true, f)?
            .with_context(|| format!("no schedule {id} (see `muster schedule ls`)"))
    }

    /// Check and edit under one lock. A removed or ineligible schedule stays untouched.
    fn edit_if(&self, id: i64, eligible: impl FnOnce(&Schedule) -> bool,
        f: impl FnOnce(&mut Schedule) -> anyhow::Result<()>) -> anyhow::Result<Option<Schedule>> {
        let mut g = self.inner.lock();
        let Some(mut s) = g.list.get(&id).filter(|s| eligible(s)).cloned() else {
            return Ok(None);
        };
        f(&mut s)?;
        s.enforce_window(self.now());
        s.updated_at = self.now();
        self.store.save_schedule(&s)?;
        g.list.insert(id, s.clone());
        drop(g);
        self.wake.notify_one();
        Ok(Some(s))
    }

    /// `edit` of schedule `id` that also pauses the schedule `r` names, under the same lock and
    /// in the same store transaction: both are saved, or neither (approving a proposal that
    /// replaces it, `approve`). The other is left alone when it is gone, or when the id now
    /// belongs to another schedule (`Replaces::created_at`): `Replaced::Gone`.
    fn edit_and_pause(&self, id: i64, f: impl FnOnce(&mut Schedule) -> anyhow::Result<()>, r: &Replaces) -> anyhow::Result<(Schedule, Replaced)> {
        let mut g = self.inner.lock();
        let mut s = g.list.get(&id).cloned().with_context(|| format!("no schedule {id} (see `muster schedule ls`)"))?;
        f(&mut s)?;
        s.enforce_window(self.now());
        let now = self.now();
        s.updated_at = now;
        let other = g.list.get(&r.id).filter(|o| o.id != id && o.created_at == r.created_at).cloned();
        let (saved, replaced) = match other {
            None => (vec![s.clone()], Replaced::Gone),
            Some(o) if o.paused => (vec![s.clone()], Replaced::AlreadyPaused),
            Some(mut o) => {
                o.paused = true;
                o.updated_at = now;
                (vec![s.clone(), o.clone()], Replaced::Paused(o))
            }
        };
        self.store.save_schedules(&saved)?;
        for x in saved {
            g.list.insert(x.id, x);
        }
        drop(g);
        self.wake.notify_one();
        Ok((s, replaced))
    }
}

/// What approving a proposal did to the schedule it replaces (`Schedules::edit_and_pause`).
#[derive(Debug)]
enum Replaced {
    Paused(Schedule),
    AlreadyPaused,
    Gone,
}

/// Facts about a schedule's agent that the rules read. An agent counts as a Claude agent on its
/// subscription when either its record or its running process says so: a switch to OpenRouter,
/// or to Antigravity (`agents::AgentUpdate::kind`), only takes effect at the next start, and until
/// then the subscription's rules (expiry, quiet hours by default) still apply.
pub fn facts(hub: &Hub, agent: &Agent) -> Facts {
    use crate::openrouter::Provider;
    let running = agent
        .session_id
        .and_then(|s| hub.session(s))
        .filter(|s| s.state != AgentState::Exited)
        .map(|s| (s.kind, s.provider));
    let claude_sub = (SessionKind::Claude, Provider::Subscription);
    Facts {
        subscription_claude: (agent.kind, agent.provider) == claude_sub || running == Some(claude_sub),
    }
}

/// The facts for schedule `s` (of `agent`): a Claude subscription agent anywhere in it, its own
/// or a "Then…" step's, brings the subscription rules (7-day expiry, quiet hours by default).
pub fn facts_for(hub: &Hub, agent: &Agent, s: &Schedule) -> Facts {
    let mut f = facts(hub, agent);
    if !f.subscription_claude {
        f.subscription_claude = step_agents(s.then.as_ref())
            .into_iter()
            .filter_map(|id| hub.agents().by_id(id))
            .any(|a| facts(hub, &a).subscription_claude);
    }
    f
}

/// Is agent `agent_id` named in a schedule: its own, or one of a schedule's "Then…" steps?
pub fn names_agent(hub: &Hub, agent_id: i64) -> bool {
    hub.schedules.list().iter().any(|s| s.agent_id == agent_id || step_agents(s.then.as_ref()).contains(&agent_id))
}

/// Every agent a schedule's "Then…" steps ask.
pub fn step_agents(then: Option<&Then>) -> Vec<i64> {
    let mut out = Vec::new();
    if let Some(t) = then {
        for st in [&t.on_success, &t.on_failure].into_iter().flatten() {
            out.extend(st.agent_id);
            out.extend(step_agents(st.then.as_deref()));
        }
    }
    out
}

/// The step at `path` (`s`/`f` per level) of `then`.
pub fn step_at<'a>(then: Option<&'a Then>, path: &str) -> Option<&'a Step> {
    let mut cur = then?;
    let mut found = None;
    for (i, c) in path.chars().enumerate() {
        let st = match c {
            's' => cur.on_success.as_ref(),
            'f' => cur.on_failure.as_ref(),
            _ => None,
        }?;
        found = Some(st);
        if i + 1 < path.len() {
            cur = st.then.as_deref()?;
        }
    }
    found
}

fn then_json(hub: &Hub, t: &Then) -> Value {
    let step = |st: &Step| {
        json!({
            "notify": st.notify,
            "agent": st.agent_id.and_then(|a| hub.agents().by_id(a)).map(|a| a.name),
            "agent_id": st.agent_id,
            "prompt": st.prompt,
            "then": st.then.as_deref().map(|t| then_json(hub, t)),
        })
    };
    json!({
        "on_success": t.on_success.as_ref().map(step),
        "on_failure": t.on_failure.as_ref().map(step),
    })
}

pub(crate) fn quiet_of(settings: &Settings) -> Quiet {
    Quiet::new(settings, jiff::tz::TimeZone::system())
}

// ----- JSON -----

fn schedule_status(s: &Schedule, now: i64, expires_at: Option<i64>) -> &'static str {
    let no_slot = s.next_run.is_none() && !s.when.is_trigger();
    if s.made_by.as_ref().is_some_and(MadeBy::waiting) {
        "proposed"
    } else if s.held.is_some() {
        "held"
    } else if s.finished(now) || (s.ends_at.is_some() && no_slot) {
        "done"
    } else if expires_at.is_some_and(|at| now >= at) {
        "expired"
    } else if no_slot {
        "done"
    } else if s.paused {
        "paused"
    } else {
        "active"
    }
}

/// A schedule as `schedule.list` and `schedule_upserted` carry it.
pub fn schedule_json(hub: &Hub, s: &Schedule) -> Value {
    let agent = hub.agents().by_id(s.agent_id);
    let now = hub.schedules.now();
    let f = agent.as_ref().map(|a| facts_for(hub, a, s)).unwrap_or_default();
    let expires_at = plan::expires_at(s, &f);
    let trigger = s.when.is_trigger();
    let status = schedule_status(s, now, expires_at);
    let tz = cron::zone(&s.tz).ok();
    let reading = match (&s.when, &tz) {
        (When::Cron { cron }, _) => cron::Cron::parse(cron).map(|c| c.describe()).unwrap_or_else(|e| e),
        (When::Once { at }, Some(tz)) => format!("Once, {}", cron::format(tz, *at, "%a %-d %b %Y at %H:%M")),
        (When::Once { .. }, None) => "Once".into(),
        (w, _) => triggers::describe(hub, w),
    };
    // Its own newest run ("Then…" steps are other agents' runs, shown in the history), and
    // whether its runs keep failing.
    let recent = hub.store().runs(s.id, None, FAILING_LOOKBACK).unwrap_or_default();
    let last_run = recent.iter().find(|r| r.kind != RunKind::Chain).map(|r| run_json(hub, r));
    let failing = failing_of(hub, &recent)
        .filter(|_| !s.waiting_approval())
        .map(|f| json!({"runs": f.runs, "outcome": f.outcome.as_str(), "reason": f.reason, "since": f.since}));
    let note_title = s.note_id.and_then(|n| hub.store().load_note(n).ok().flatten()).map(|n| n.title);
    // A note trigger's note: its title, and whether the human allows triggers on it.
    let watched_note = match &s.when {
        When::Note { note_id, .. } => hub.store().load_note(*note_id).ok().flatten().map(|n| json!({"id": n.id, "title": n.title, "triggers": n.triggers})),
        _ => None,
    };
    let url = match &s.when {
        When::Url { name } => Some(format!("http://127.0.0.1:{}/api/trigger/{name}", hub.port())),
        _ => None,
    };
    json!({
        "made_by": s.made_by.as_ref().map(|m| json!({
            "agent_id": m.agent_id,
            "agent": hub.agents().by_id(m.agent_id).map(|a| a.name).unwrap_or_else(|| m.agent.clone()),
            "kind": m.kind,
            "reason": m.reason,
            "at": m.at,
            "approved_at": m.approved_at,
            // What approving it pauses too: its name now (or then, once gone), gone, paused.
            "replaces": m.replaces.as_ref().map(|r| {
                let cur = hub.schedules.get(r.id).filter(|o| o.created_at == r.created_at);
                json!({
                    "id": r.id,
                    "name": cur.as_ref().map_or_else(|| r.name.clone(), |o| o.name.clone()),
                    "gone": cur.is_none(),
                    "paused": cur.is_some_and(|o| o.paused),
                })
            }),
        })),
        // Made or changed outside Muster's window: what, when and why it waits for approval.
        "held": s.held.as_ref().map(|h| json!({"what": h.what, "at": h.at, "why": h.why})),
        // What it would cost in runs and money: shown with every proposal and held schedule.
        "estimate": agent.as_ref().filter(|_| s.made_by.is_some() || s.held.is_some()).map(|a| agent::estimate(hub, a, s, now)),
        "trigger": trigger,
        "origin": s.origin(),
        "then": s.then.as_ref().map(|t| then_json(hub, t)),
        "pending": s.event.as_ref().map(|e| json!({"at": e.at, "text": e.text, "count": e.count, "payload": e.payload.is_some()})),
        "watch": triggers::watch_json(hub, s),
        "note": watched_note,
        "url": url,
        "id": s.id,
        "agent_id": s.agent_id,
        "agent": agent.as_ref().map(|a| a.name.clone()),
        "name": s.name,
        "prompt": s.prompt,
        "when": s.when,
        "tz": s.tz,
        "reading": reading,
        "missed": s.missed,
        "missed_effective": plan::effective_missed(s, now),
        "conversation": s.conversation,
        "notify": s.notify,
        "note_id": s.note_id,
        "note_title": note_title,
        "quiet_hours": s.quiet_hours,
        "daily_cap": s.daily_cap,
        "starts_at": s.starts_at,
        "ends_at": s.ends_at,
        "max_runs": s.max_runs,
        "runs_completed": s.runs_completed,
        "paused": s.paused,
        "skip_next": !s.finished(now) && s.skip_slot.is_some() && s.skip_slot == s.next_run,
        "next_run": s.next_run.filter(|_| !s.finished(now)),
        "last_slot": s.last_slot,
        "status": status,
        "expires_at": expires_at,
        "expires_soon": expires_at.is_some_and(|e| e > now && e - now <= plan::DAY_MS),
        "created_at": s.created_at,
        "updated_at": s.updated_at,
        "last_run": last_run,
        // Its last runs that counted failed, at least two in a row (`failing_of`).
        "failing": failing,
    })
}

/// How many of a schedule's newest runs `failing_of` looks at.
const FAILING_LOOKBACK: usize = 20;

/// A schedule whose runs fail in a row: how many (the newest `FAILING_LOOKBACK` runs at most),
/// the newest failure's outcome and reason, when the first of them started, and the newest's id.
#[derive(Debug, Clone, PartialEq)]
pub struct Failing {
    pub runs: u32,
    pub outcome: Outcome,
    pub reason: String,
    pub since: i64,
    pub last_run: i64,
}

impl Failing {
    /// "refused: agent alpha accepts only webhook messages, …": the outcome and the first
    /// sentence of its reason.
    pub fn why(outcome: Outcome, reason: Option<&str>) -> String {
        let Some(r) = reason.map(str::trim).filter(|r| !r.is_empty()) else { return outcome.label().to_string() };
        let first = r.split_once(". ").map_or(r, |(a, _)| a).trim_end_matches('.');
        let first = match first.char_indices().nth(200) {
            Some((i, _)) => format!("{}…", &first[..i]),
            None => first.to_string(),
        };
        if first.starts_with(outcome.label()) { first } else { format!("{}: {first}", outcome.label()) }
    }
}

/// The outcome a run counts as: a reply that came after the run stopped waiting (a final message,
/// or a `reply` the run took) still makes it a replied run, also after a block the human then
/// approved. Also says whether it came late.
pub(crate) fn counted_outcome(r: &Run, msg: Option<&crate::agents::AgentMessage>) -> (Outcome, bool) {
    match (msg, r.outcome) {
        (Some(m), Outcome::TimedOut | Outcome::NoReply | Outcome::Blocked) if m.run_reply().is_some() => (Outcome::Replied, true),
        _ => (r.outcome, false),
    }
}

/// Two or more of the schedule's own newest runs (`runs`, newest first) failed in a row (blocked,
/// refused, no reply, timed out, agent ended, failed). Runs still going and skipped ones (quiet
/// hours, a pause, busy) neither count nor break the row; a reply does. "Then…" steps are other
/// agents' runs and are left out.
pub fn failing_of(hub: &Hub, runs: &[Run]) -> Option<Failing> {
    let mut row: Vec<(&Run, Outcome)> = Vec::new();
    for r in runs.iter().filter(|r| r.kind != RunKind::Chain) {
        let outcome = match r.outcome {
            Outcome::Pending | Outcome::Skipped => continue,
            Outcome::TimedOut | Outcome::NoReply | Outcome::Blocked => {
                let msg = r.msg_id.and_then(|m| hub.store().agent_message(m).ok().flatten());
                counted_outcome(r, msg.as_ref()).0
            }
            o => o,
        };
        if !outcome.is_failure() {
            break;
        }
        row.push((r, outcome));
    }
    let (newest, outcome) = *row.first()?;
    (row.len() >= 2).then(|| Failing {
        runs: row.len() as u32,
        outcome,
        reason: Failing::why(outcome, newest.reason.as_deref()),
        since: row.last().map_or(newest.started_at, |(r, _)| r.started_at),
        last_run: newest.id,
    })
}

/// A run as `schedule.runs` and `schedule_run` carry it, with its message (text and reply).
pub fn run_json(hub: &Hub, r: &Run) -> Value {
    let msg = r.msg_id.and_then(|m| hub.store().agent_message(m).ok().flatten());
    // A reply that came after the wait ended (a final message, or a `reply` the run took) still
    // counts as one.
    let (outcome, late) = counted_outcome(r, msg.as_ref());
    json!({
        "id": r.id,
        "schedule_id": r.schedule_id,
        "slot": r.slot,
        "kind": r.kind,
        "started_at": r.started_at,
        "finished_at": r.finished_at,
        "outcome": outcome,
        "late_reply": late,
        "reason": r.reason,
        "msg_id": r.msg_id,
        "message": msg.as_ref().map(|m| crate::agents::message_json(hub.store(), m)),
        "parent_run": r.parent,
        "step": r.step,
        "agent": r.agent_id.and_then(|a| hub.agents().by_id(a)).map(|a| a.name),
        "event": r.pending_event().map(|e| json!({"at": e.at, "text": e.text, "count": e.count, "payload": e.payload.is_some()})),
    })
}

pub fn settings_json(hub: &Hub, s: &Settings) -> Value {
    json!({
        "paused": s.paused,
        "quiet_start": s.quiet_start,
        "quiet_end": s.quiet_end,
        "unattended_cap": s.unattended_cap,
        "watch_folders": s.watch_folders,
        "tz": cron::local_zone_name(),
        "spend": hub.spend.json(hub, s),
    })
}

/// The OpenRouter spend was read again: clients get it with the settings.
pub fn spend_changed(hub: &Hub) {
    hub.emit(ServerEvent::ScheduleSettings(settings_json(hub, &hub.schedules.settings())));
}

fn publish(hub: &Hub, s: &Schedule) {
    hub.emit(ServerEvent::ScheduleUpserted(schedule_json(hub, s)));
}

fn publish_run(hub: &Hub, r: &Run) {
    hub.emit(ServerEvent::ScheduleRun(run_json(hub, r)));
    if let Some(s) = hub.schedules.get(r.schedule_id) {
        publish(hub, &s);
    }
}

// ----- operations (RPC and CLI) -----

/// `when` as clients send it: a cron line, or once at a unix ms or at a wall-clock time
/// (`YYYY-MM-DDTHH:MM`) read in the schedule's time zone.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WhenInput {
    Cron { cron: String },
    Once {
        #[serde(default)]
        at: Option<i64>,
        #[serde(default)]
        local: Option<String>,
    },
    /// A note by id, or by its title (`note`).
    Note {
        #[serde(default)]
        note_id: Option<NoteId>,
        #[serde(default)]
        note: Option<String>,
        #[serde(default)]
        quiet_min: Option<u32>,
    },
    Git { repo: String, branch: String },
    Github {
        repo: String,
        event: GhEvent,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        every_min: Option<u32>,
    },
    Url { name: String },
    Files {
        folder: String,
        #[serde(default)]
        pattern: Option<String>,
        #[serde(default)]
        recursive: bool,
        #[serde(default)]
        quiet_min: Option<u32>,
    },
}

impl WhenInput {
    pub fn is_trigger(&self) -> bool {
        !matches!(self, WhenInput::Cron { .. } | WhenInput::Once { .. })
    }

    /// The stored `When`, checked: a time read in `tz`, or an event (its note found, its repo
    /// made absolute, …; `own`: the schedule being edited, for the URL name's uniqueness).
    pub fn resolve_in(&self, hub: &Hub, tz: &str, own: Option<i64>) -> anyhow::Result<When> {
        let mut w = match self {
            WhenInput::Cron { .. } | WhenInput::Once { .. } => return self.resolve(tz),
            WhenInput::Note { note_id, note, quiet_min } => {
                let id = match (note_id, note.as_deref().map(str::trim).filter(|t| !t.is_empty())) {
                    (Some(id), _) => *id,
                    (None, Some(t)) => {
                        let found: Vec<NoteId> =
                            crate::notes::list(hub)?.into_iter().filter(|n| n.title.eq_ignore_ascii_case(t)).map(|n| n.id).collect();
                        match found.as_slice() {
                            [id] => *id,
                            [] => match t.parse::<NoteId>() {
                                Ok(id) => id,
                                Err(_) => anyhow::bail!("no note named “{t}” (a note trigger watches an existing note)"),
                            },
                            many => anyhow::bail!(
                                "{} notes are named “{t}” (ids {}): give the one to watch by its id (note_id)",
                                many.len(),
                                many.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", ")
                            ),
                        }
                    }
                    (None, None) => anyhow::bail!("a note trigger needs the note (note_id, or its title as note)"),
                };
                When::Note { note_id: id, quiet_min: quiet_min.unwrap_or(triggers::NOTE_QUIET_DEFAULT_MIN) }
            }
            WhenInput::Git { repo, branch } => When::Git { repo: repo.clone(), branch: branch.clone() },
            WhenInput::Github { repo, event, branch, every_min } => When::Github {
                repo: repo.clone(),
                event: *event,
                branch: branch.clone(),
                every_min: every_min.unwrap_or(triggers::GH_EVERY_DEFAULT_MIN),
            },
            WhenInput::Url { name } => When::Url { name: name.clone() },
            WhenInput::Files { folder, pattern, recursive, quiet_min } => When::Files {
                folder: folder.clone(),
                pattern: pattern.clone(),
                recursive: *recursive,
                quiet_min: quiet_min.unwrap_or(triggers::NOTE_QUIET_DEFAULT_MIN),
            },
        };
        triggers::check_when(hub, &mut w, own)?;
        Ok(w)
    }
    /// The stored `When`, with a local time converted in `tz` (a time skipped by a
    /// daylight-saving change moves after it, as cron times do).
    pub fn resolve(&self, tz: &str) -> anyhow::Result<When> {
        match self {
            WhenInput::Cron { cron } => Ok(When::Cron { cron: cron.clone() }),
            WhenInput::Once { at: Some(at), local: None } => Ok(When::Once { at: *at }),
            WhenInput::Once { at: None, local: Some(l) } => {
                Ok(When::Once { at: At::Local(l.clone()).resolve(tz)? })
            }
            WhenInput::Once { .. } => anyhow::bail!("a one-off needs exactly one of `at` (unix ms) or `local` (YYYY-MM-DDTHH:MM)"),
            _ => anyhow::bail!("a trigger isn't a time"),
        }
    }
}

/// Two timings that fire at the same times in `tz` (`@daily` is `0 0 * * *`).
fn same_timing(a: &When, b: &When) -> bool {
    match (a, b) {
        (When::Cron { cron: x }, When::Cron { cron: y }) => {
            x.trim() == y.trim() || matches!((cron::Cron::parse(x), cron::Cron::parse(y)), (Ok(p), Ok(q)) if p == q)
        }
        _ => a == b,
    }
}

/// Where replies also go: an existing note, or one found (or made) by its title.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum NoteChoice {
    Id { id: NoteId },
    Title { title: String },
}

/// Unix milliseconds or a wall time in the schedule's zone.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum At {
    Ms(i64),
    Local(String),
}

impl At {
    fn resolve(self, tz: &str) -> anyhow::Result<i64> {
        match self {
            Self::Ms(ms) => {
                jiff::Timestamp::from_millisecond(ms).context("time outside the supported range")?;
                Ok(ms)
            }
            Self::Local(l) => {
                let zone = cron::zone(tz).map_err(anyhow::Error::msg)?;
                let dt: jiff::civil::DateTime = l.trim().replacen(' ', "T", 1).parse()
                    .map_err(|_| anyhow::anyhow!("`{l}` isn't a date and time: use YYYY-MM-DDTHH:MM"))?;
                let at = zone.to_ambiguous_timestamp(dt).compatible()
                    .map_err(|e| anyhow::anyhow!("`{l}` in {tz}: {e}"))?;
                Ok(at.as_millisecond())
            }
        }
    }
}

/// `schedule.create`, and `schedule.update` (every field optional there).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleInput {
    #[serde(default)]
    pub id: Option<i64>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub when: Option<WhenInput>,
    #[serde(default)]
    pub tz: Option<String>,
    #[serde(default)]
    pub missed: Option<Missed>,
    #[serde(default)]
    pub conversation: Option<Conversation>,
    #[serde(default)]
    pub notify: Option<Notify>,
    /// A note, or `null` for none.
    #[serde(default, deserialize_with = "some")]
    pub note: Option<Option<NoteChoice>>,
    #[serde(default)]
    pub quiet_hours: Option<bool>,
    /// A number, or `null` (or 0) for no cap.
    #[serde(default, deserialize_with = "some")]
    pub daily_cap: Option<Option<u32>>,
    #[serde(default, deserialize_with = "some")]
    pub starts_at: Option<Option<At>>,
    #[serde(default, deserialize_with = "some")]
    pub ends_at: Option<Option<At>>,
    #[serde(default, deserialize_with = "some")]
    pub max_runs: Option<Option<u32>>,
    #[serde(default)]
    pub paused: Option<bool>,
    /// The "Then…" steps, or `null` for none.
    #[serde(default, deserialize_with = "some")]
    pub then: Option<Option<ThenInput>>,
    /// The CLI inside a session (`$MUSTER_SESSION_ID`); rpc.rs refuses an agent's.
    #[serde(default)]
    #[allow(dead_code)]
    pub from_session: Option<SessionId>,
}

/// "Then…" as clients send it: agents by name.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThenInput {
    #[serde(default)]
    pub on_success: Option<StepInput>,
    #[serde(default)]
    pub on_failure: Option<StepInput>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepInput {
    /// On failure only: just notify the human.
    #[serde(default)]
    pub notify: bool,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub then: Option<Box<ThenInput>>,
}

/// Check "Then…" steps: each asks an agent that takes work of `origin` with a prompt (or, on
/// failure, notifies), at most `max_agent_hops` levels deep (each level is one hop further).
fn resolve_then(hub: &Hub, t: &ThenInput, origin: Origin, depth: u32) -> anyhow::Result<Option<Then>> {
    let max = crate::mcp::guard::max_agent_hops(origin);
    ensure!(depth <= max, "a chain is at most {max} steps deep (each step is one hop, and messages stop after {max} hops)");
    let step = |s: &StepInput, failure: bool| -> anyhow::Result<Option<Step>> {
        if s.notify {
            ensure!(failure, "only the failure branch can just notify you (use Notify me: Always for successes)");
            ensure!(s.agent.is_none() && s.prompt.is_none() && s.then.is_none(), "a step either notifies you or asks an agent, not both");
            return Ok(Some(Step { notify: true, ..Default::default() }));
        }
        let Some(name) = s.agent.as_deref().map(str::trim).filter(|n| !n.is_empty()) else {
            ensure!(s.prompt.as_deref().is_none_or(|p| p.trim().is_empty()), "a step's prompt needs an agent to ask");
            return Ok(None);
        };
        let agent = hub.agents().get(name).ok_or_else(|| crate::agents::no_agent(hub, name))?;
        check_agent(hub, &agent, origin)?;
        let prompt = clean_prompt(s.prompt.as_deref().unwrap_or(""))?;
        let then = match &s.then {
            Some(t) => resolve_then(hub, t, origin, depth + 1)?.map(Box::new),
            None => None,
        };
        Ok(Some(Step { notify: false, agent_id: Some(agent.id), prompt, then }))
    };
    let out = Then {
        on_success: t.on_success.as_ref().map(|s| step(s, false)).transpose()?.flatten(),
        on_failure: t.on_failure.as_ref().map(|s| step(s, true)).transpose()?.flatten(),
    };
    Ok((out.on_success.is_some() || out.on_failure.is_some()).then_some(out))
}

/// A field that is present (even `null`) is `Some`.
fn some<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

fn clean_name(name: Option<&str>, prompt: &str) -> anyhow::Result<String> {
    let n = match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => n.to_string(),
        None => {
            let first = prompt.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("Schedule");
            crate::agents::truncate_bytes(first, 60)
        }
    };
    ensure!(n.len() <= NAME_MAX && !n.chars().any(char::is_control), "a schedule name is one line of at most {NAME_MAX} bytes");
    Ok(n)
}

fn clean_prompt(p: &str) -> anyhow::Result<String> {
    let p = crate::mcp::tools::clean_text(p);
    ensure!(!p.trim().is_empty(), "the prompt must not be empty");
    ensure!(p.len() <= PROMPT_MAX, "the prompt is {} bytes; the limit is {PROMPT_MAX}", p.len());
    Ok(p)
}

/// Check `when` in `tz` and give its first slot after `now`.
pub fn first_slot(when: &When, tz: &str, now: i64) -> anyhow::Result<Option<i64>> {
    let zone = cron::zone(tz).map_err(anyhow::Error::msg)?;
    match when {
        When::Once { at } => {
            ensure!(*at > now, "that time has passed: pick a time in the future");
            ensure!(*at - now <= ONCE_MAX_AHEAD_MS, "a one-off schedule can be at most a year ahead");
            Ok(Some(*at))
        }
        When::Cron { cron } => {
            let c = cron::Cron::parse(cron).map_err(anyhow::Error::msg)?;
            if let Some(gap) = c.min_gap_ms(&zone, now, 200)
                && gap < plan::MIN_GAP_MS
            {
                anyhow::bail!(
                    "`{cron}` runs {} minutes apart at times; schedules run at most every {} minutes",
                    gap / 60_000,
                    plan::MIN_GAP_MS / 60_000
                );
            }
            let next = c.next_after(&zone, now);
            ensure!(next.is_some(), "`{cron}` never runs");
            Ok(next)
        }
        // A trigger has no time of its own: an event sets one.
        _ => Ok(None),
    }
}

/// The agent may take work of `origin` (the same rule the delivery check applies): scheduled
/// work for a timed schedule, triggered (`webhook`) work for a trigger.
fn check_agent(hub: &Hub, agent: &Agent, origin: Origin) -> anyhow::Result<()> {
    if !agent.accepts_origins.contains(&origin) {
        let (what, tick) = if origin == Origin::Webhook { ("triggered", "Webhook (triggered)") } else { ("scheduled", "Schedule") };
        let extra = if facts(hub, agent).subscription_claude {
            format!(
                " Claude subscription agents take {what} work only if you opt in (read the warning there first); \
                  a Codex or OpenRouter agent is the better fit."
            )
        } else {
            String::new()
        };
        anyhow::bail!(
            "agent {} doesn't take {what} work: tick {tick} under \"Takes messages started by\" in Edit agent, \
             in Muster's window (Needs you, at the top of the sidebar).{extra}",
            agent.name,
        );
    }
    Ok(())
}

fn resolve_note(hub: &Hub, choice: &NoteChoice) -> anyhow::Result<NoteId> {
    match choice {
        NoteChoice::Id { id } => Ok(crate::notes::get(hub, *id)?.id),
        NoteChoice::Title { title } => {
            let t = title.trim();
            ensure!(!t.is_empty(), "give the note a title");
            let found: Vec<NoteId> = crate::notes::list(hub)?.into_iter().filter(|n| n.title.eq_ignore_ascii_case(t)).map(|n| n.id).collect();
            match found.as_slice() {
                [id] => return Ok(*id),
                [] => {}
                many => anyhow::bail!(
                    "{} notes are named “{t}” (ids {}): pick the one for the replies by its id",
                    many.len(),
                    many.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", ")
                ),
            }
            Ok(crate::notes::create(hub, Some(t), "", NoteAuthor::human(), None, None)?.id)
        }
    }
}

/// `schedule.create` from a click in Muster's window: the owner's, it runs as made.
pub fn create(hub: &Hub, req: ScheduleInput) -> anyhow::Result<Value> {
    let s = create_as(hub, req, None, None)?;
    Ok(schedule_json(hub, &s))
}

/// `schedule.create` from anywhere else (the command line, `/api/rpc`, a script): made as
/// asked but held, so it runs only once the owner approves it with a click (`Held`).
pub fn create_held(hub: &Hub, req: ScheduleInput, why: &str) -> anyhow::Result<Value> {
    // Up front, so a refused one makes no note; again as it is added (`create_as`).
    held_room(hub.schedules.inner.lock().list.values())?;
    let now = hub.schedules.now();
    let held = Held { what: vec![HeldWhat::Made], at: now, why: why.to_string() };
    let s = create_as(hub, req, None, Some(held))?;
    Ok(schedule_json(hub, &s))
}

/// Is there room for another new held schedule (`HELD_NEW_MAX`)?
fn held_room<'a>(list: impl Iterator<Item = &'a Schedule>) -> anyhow::Result<()> {
    let waiting = list.filter(|s| s.held.as_ref().is_some_and(|h| h.what.contains(&HeldWhat::Made))).count();
    ensure!(
        waiting < HELD_NEW_MAX,
        "{waiting} schedules made outside Muster's window already wait for your approval (at most {HELD_NEW_MAX}): \
         approve or dismiss them in Muster's sidebar (Needs you) first"
    );
    Ok(())
}

/// Make a schedule: the human's (`made_by` None), or an agent's proposal or reminder
/// (`agent.rs`, which checks the agent's limits first); `held`: made outside Muster's window.
/// A proposal or a held one is checked like any schedule but keeps no time to run until it is
/// approved.
pub(crate) fn create_as(hub: &Hub, req: ScheduleInput, made_by: Option<MadeBy>, held: Option<Held>) -> anyhow::Result<Schedule> {
    let name = req.agent.as_deref().context("agent is required")?;
    let agent = hub.agents().get(name).ok_or_else(|| crate::agents::no_agent(hub, name))?;
    let when = req.when.context("when is required: {\"kind\":\"cron\",\"cron\":\"0 9 * * 1-5\"} or {\"kind\":\"once\",\"at\":<unix ms>}")?;
    let origin = if when.is_trigger() { Origin::Webhook } else { Origin::Schedule };
    check_agent(hub, &agent, origin)?;
    let prompt = clean_prompt(req.prompt.as_deref().context("prompt is required")?)?;
    let tz = req.tz.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).unwrap_or_else(cron::local_zone_name);
    cron::zone(&tz).map_err(anyhow::Error::msg)?;
    let when = when.resolve_in(hub, &tz, None)?;
    let now = hub.schedules.now();
    ensure!(hub.schedules.inner.lock().list.len() < MAX_SCHEDULES, "Muster already has {MAX_SCHEDULES} schedules; remove some first");
    // A trigger has a daily cap unless one is given (a busy repo or note can't run it all day).
    let daily_cap = match req.daily_cap {
        Some(c) => c.filter(|c| *c > 0),
        None => when.is_trigger().then_some(triggers::DAILY_CAP_DEFAULT),
    };
    ensure!(daily_cap.is_none_or(|c| c <= 200), "the daily run cap is at most 200");
    let name = clean_name(req.name.as_deref(), &prompt)?;
    let then = match req.then.flatten() {
        Some(t) => resolve_then(hub, &t, origin, 1)?,
        None => None,
    };
    let secret = matches!(when, When::Url { .. }).then(crate::paths::random_token);
    let mut s = Schedule {
        agent_id: agent.id,
        name,
        prompt,
        when,
        starts_at: req.starts_at.flatten().map(|t| t.resolve(&tz)).transpose()?,
        ends_at: req.ends_at.flatten().map(|t| t.resolve(&tz)).transpose()?,
        max_runs: req.max_runs.flatten(),
        tz,
        missed: req.missed.unwrap_or_default(),
        conversation: req.conversation.unwrap_or_default(),
        notify: req.notify.unwrap_or_default(),
        daily_cap,
        paused: req.paused.unwrap_or(false),
        renewed_at: now,
        created_at: now,
        updated_at: now,
        then,
        secret,
        made_by,
        held,
        ..Default::default()
    };
    s.validate_window()?;
    s.next_run = s.first_run(now)?;
    if !s.when.is_trigger() && (s.starts_at.is_some() || s.ends_at.is_some() || s.max_runs.is_some()) {
        ensure!(s.next_run.is_some(), "no run falls inside these dates or run limit");
    }
    let f = facts_for(hub, &agent, &s);
    if let Some(warning) = plan::expiry_warning(&s, &f, s.next_run, now) {
        anyhow::bail!(warning);
    }
    s.enforce_window(now);
    s.quiet_hours = req.quiet_hours.unwrap_or(f.subscription_claude);
    // Last: it may make the note.
    if let Some(c) = req.note.flatten() {
        s.note_id = Some(resolve_note(hub, &c)?);
    }
    {
        // The limits again, counted with the insert under one lock: calls at once can't
        // overshoot them.
        let mut g = hub.schedules.inner.lock();
        ensure!(g.list.len() < MAX_SCHEDULES, "Muster already has {MAX_SCHEDULES} schedules; remove some first");
        if s.held.as_ref().is_some_and(|h| h.what.contains(&HeldWhat::Made)) {
            held_room(g.list.values())?;
        }
        s.id = hub.store().insert_schedule(&s)?;
        g.list.insert(s.id, s.clone());
    }
    hub.schedules.wake.notify_one();
    if s.when.is_trigger() {
        triggers::changed(hub, s.id);
    }
    publish(hub, &s);
    Ok(s)
}

/// `schedule.update` from a click in Muster's window.
pub fn update(hub: &Hub, req: ScheduleInput) -> anyhow::Result<Value> {
    update_as(hub, req, None)
}

/// `schedule.update` from anywhere else: a change that only narrows what runs (its name, its
/// alerts, quiet hours on, a lower daily cap, pausing) takes effect; any other change is made
/// but held for the owner's click (`Held`), so the schedule doesn't run until then.
pub fn update_held(hub: &Hub, req: ScheduleInput, why: &str) -> anyhow::Result<Value> {
    update_as(hub, req, Some(why))
}

/// Does the edit `before` → `after` widen what runs (anything but narrowing fields)?
fn widened(before: &Schedule, after: &Schedule) -> Option<HeldWhat> {
    let changed = before.prompt != after.prompt
        || !same_timing(&before.when, &after.when)
        || before.tz != after.tz
        || before.then != after.then
        || before.note_id != after.note_id
        || before.missed != after.missed
        || before.conversation != after.conversation
        || before.starts_at.is_some_and(|b| after.starts_at.is_none_or(|a| a < b))
        || before.ends_at.is_some_and(|b| after.ends_at.is_none_or(|a| a > b))
        || before.max_runs.is_some_and(|b| after.max_runs.is_none_or(|a| a > b))
        || (before.quiet_hours && !after.quiet_hours)
        || match (before.daily_cap, after.daily_cap) {
            (Some(b), Some(a)) => a > b,
            (Some(_), None) => true,
            (None, _) => false,
        };
    if changed {
        Some(HeldWhat::Changed)
    } else if before.paused && !after.paused {
        Some(HeldWhat::Resumed)
    } else {
        None
    }
}

fn update_as(hub: &Hub, req: ScheduleInput, outside: Option<&str>) -> anyhow::Result<Value> {
    let id = req.id.context("id is required")?;
    ensure!(req.agent.is_none(), "a schedule's agent can't change: make a new schedule for the other agent");
    let note_id = match &req.note {
        Some(Some(c)) => Some(Some(resolve_note(hub, c)?)),
        Some(None) => Some(None),
        None => None,
    };
    let now = hub.schedules.now();
    let before = hub.schedules.get(id).with_context(|| format!("no schedule {id} (see `muster schedule ls`)"))?;
    let agent = hub.agents().by_id(before.agent_id).context("this schedule's agent was removed")?;
    // Checked before the edit (they read the hub): the new timing or trigger, and the steps.
    let tz_in = req.tz.as_deref().map(str::trim).filter(|t| !t.is_empty()).unwrap_or(&before.tz).to_string();
    let new_when = match &req.when {
        Some(w) => Some(w.resolve_in(hub, &tz_in, Some(id))?),
        None => None,
    };
    let origin = if new_when.as_ref().unwrap_or(&before.when).is_trigger() { Origin::Webhook } else { Origin::Schedule };
    if origin != before.origin() {
        check_agent(hub, &agent, origin)?;
    }
    let new_then = match &req.then {
        Some(Some(t)) => Some(resolve_then(hub, t, origin, 1)?),
        Some(None) => Some(None),
        // The origin changed: the steps' agents must take the new one too.
        None if origin != before.origin() => {
            for a in step_agents(before.then.as_ref()).into_iter().filter_map(|a| hub.agents().by_id(a)) {
                check_agent(hub, &a, origin)?;
            }
            None
        }
        None => None,
    };
    let s = hub.schedules.edit(id, |s| {
        let was = s.clone();
        if let Some(p) = &req.prompt {
            s.prompt = clean_prompt(p)?;
        }
        if req.name.is_some() || req.prompt.is_some() {
            s.name = clean_name(req.name.as_deref().or(Some(&s.name)), &s.prompt)?;
        }
        let tz = req.tz.as_deref().map(str::trim).unwrap_or(&s.tz).to_string();
        cron::zone(&tz).map_err(anyhow::Error::msg)?;
        let when = new_when.clone().unwrap_or_else(|| s.when.clone());
        // Compared by what it does: re-sending the same timing (or `@daily` for `0 0 * * *`)
        // keeps the next run and Skip next as they are.
        let when_changed = !same_timing(&when, &s.when) || tz != s.tz;
        if let Some(start) = req.starts_at {
            s.starts_at = start.map(|t| t.resolve(&tz)).transpose()?;
        }
        if let Some(end) = req.ends_at {
            s.ends_at = end.map(|t| t.resolve(&tz)).transpose()?;
        }
        if let Some(max) = req.max_runs {
            s.max_runs = max;
        }
        s.validate_window()?;
        let window_changed = (s.starts_at, s.ends_at, s.max_runs) != (was.starts_at, was.ends_at, was.max_runs);
        if when_changed {
            let was_trigger = s.when.is_trigger();
            s.when = when;
            s.tz = tz;
            s.next_run = s.first_run(now)?;
            s.skip_slot = None;
            // A trigger that watches something else starts afresh: no held event, no memory.
            if s.when.is_trigger() || was_trigger {
                s.event = None;
                s.watch = WatchState { generation: s.watch.generation + 1, ..WatchState::default() };
            }
            if matches!(s.when, When::Url { .. }) {
                s.secret.get_or_insert_with(crate::paths::random_token);
            } else {
                s.secret = None;
            }
        } else if window_changed && !s.when.is_trigger() {
            // Keep a due catch-up and Skip next if that slot still qualifies. A wider start
            // can introduce a new earlier slot. Never revive a one-off already claimed.
            if s.next_run.is_none_or(|t| !s.allows(t) || (t > now && s.starts_at != was.starts_at)) {
                s.next_run = match s.when {
                    When::Once { at } if at <= now || s.last_slot == Some(at) => None,
                    _ => s.first_run(now)?,
                };
                s.skip_slot = s.skip_slot.filter(|&t| Some(t) == s.next_run);
            }
        }
        if let Some(t) = &new_then {
            s.then = t.clone();
        }
        if let Some(m) = req.missed {
            s.missed = m;
        }
        if let Some(c) = req.conversation {
            s.conversation = c;
        }
        if let Some(n) = req.notify {
            s.notify = n;
        }
        if let Some(n) = note_id {
            s.note_id = n;
        }
        if let Some(q) = req.quiet_hours {
            s.quiet_hours = q;
        }
        if let Some(c) = req.daily_cap {
            let c = c.filter(|c| *c > 0);
            ensure!(c.is_none_or(|c| c <= 200), "the daily run cap is at most 200");
            s.daily_cap = c;
        }
        if let Some(p) = req.paused {
            s.paused = p;
        }
        if let Some(why) = outside
            && let Some(what) = widened(&was, s)
        {
            hold_change(s, what, why, now);
        }
        Ok(())
    })?;
    if s.held.is_some() {
        run::cancel_unsent(hub, Some(id), HELD_CANCEL, true);
    }
    if s.when.is_trigger() {
        triggers::changed(hub, s.id);
    }
    publish(hub, &s);
    Ok(schedule_json(hub, &s))
}

/// Why runs of a held schedule still in an agent's queue were taken back.
pub const HELD_CANCEL: &str = "it was changed outside Muster's window and waits for your approval";

pub fn remove(hub: &Hub, id: i64) -> anyhow::Result<Value> {
    remove_if(hub, id, |_| Some(()))?.with_context(|| format!("no schedule {id}"))?;
    Ok(json!({ "removed": id }))
}

/// Dismiss a schedule that waits for approval (an agent's proposal, or one made outside the
/// window): removed only while it still waits, decided under the removal's lock, so Dismiss from a
/// window that hasn't seen an approval made elsewhere can't remove the approved schedule.
pub fn dismiss(hub: &Hub, id: i64) -> anyhow::Result<Value> {
    if remove_if(hub, id, |s| s.waiting_approval().then_some(()))?.is_some() {
        return Ok(json!({ "removed": id }));
    }
    ensure!(hub.schedules.get(id).is_none(), "{DISMISS_KEPT}");
    anyhow::bail!("no schedule {id}")
}

/// Why `schedule.remove` with `waiting` kept a schedule.
pub const DISMISS_KEPT: &str = "it isn't waiting for approval any more (it was approved or changed meanwhile), so it stays";

/// Remove schedule `id` only if `still` says so of it as it is now, decided and removed under one
/// lock (the tidying: an approval just before must keep it). `Some(what still said)`: removed;
/// None: kept, or already gone.
pub(crate) fn remove_if<T>(hub: &Hub, id: i64, still: impl FnOnce(&Schedule) -> Option<T>) -> anyhow::Result<Option<T>> {
    let (s, said) = {
        let mut g = hub.schedules.inner.lock();
        let Some(s) = g.list.get(&id).cloned() else { return Ok(None) };
        let Some(said) = still(&s) else { return Ok(None) };
        hub.store().delete_schedule(id)?;
        g.list.remove(&id);
        (s, said)
    };
    hub.emit(ServerEvent::ScheduleRemoved { id, agent_id: s.agent_id });
    hub.triggers.forget(id);
    run::cancel_unsent(hub, Some(id), "its schedule was removed", true);
    Ok(Some(said))
}

/// An agent was removed: so are its schedules.
pub fn remove_for_agent(hub: &Hub, agent_id: i64) {
    let ids: Vec<i64> = hub.schedules.list().into_iter().filter(|s| s.agent_id == agent_id).map(|s| s.id).collect();
    for id in ids {
        if let Err(e) = remove(hub, id) {
            tracing::warn!(schedule = id, "removing a removed agent's schedule: {e:#}");
        }
    }
}

/// An agent's record changed (its provider: whether its schedules expire): tell clients.
pub fn agent_changed(hub: &Hub, agent_id: i64) {
    for s in hub.schedules.list().into_iter().filter(|s|
        s.agent_id == agent_id || step_agents(s.then.as_ref()).contains(&agent_id))
    {
        publish(hub, &s);
    }
    hub.schedules.wake.notify_one();
}

/// Pause or resume a schedule. Pausing always applies; resuming from outside Muster's window
/// (`outside`: why) holds it for the owner's click instead (`Held`).
pub fn set_paused(hub: &Hub, id: i64, paused: bool, outside: Option<&str>) -> anyhow::Result<Value> {
    let s = set_paused_if(hub, id, paused, outside, |_| true)?
        .with_context(|| format!("no schedule {id} (see `muster schedule ls`)"))?;
    Ok(schedule_json(hub, &s))
}

/// A card offers only the same "paused" schedules the window shows. Read agent facts
/// outside the schedule lock, then check the snapshot and expiry inside the edit.
pub(crate) fn resume_from_card(hub: &Hub, id: i64) -> anyhow::Result<Option<String>> {
    let Some(before) = hub.schedules.get(id).filter(|s| s.paused) else { return Ok(None) };
    let Some(agent) = hub.agents().by_id(before.agent_id) else { return Ok(None) };
    let expiry = plan::expires_at(&before, &facts_for(hub, &agent, &before));
    let resumed = set_paused_if(hub, id, false, None, |s| {
        s == &before && schedule_status(s, hub.schedules.now(), expiry) == "paused"
    })?;
    Ok(resumed.map(|s| s.name))
}

fn set_paused_if(hub: &Hub, id: i64, paused: bool, outside: Option<&str>,
    eligible: impl FnOnce(&Schedule) -> bool) -> anyhow::Result<Option<Schedule>> {
    let now = hub.schedules.now();
    let Some(s) = hub.schedules.edit_if(id, eligible, |s| {
        let resumed = s.paused && !paused;
        s.paused = paused;
        if resumed && let Some(why) = outside {
            hold_change(s, HeldWhat::Resumed, why, now);
        }
        Ok(())
    })? else { return Ok(None) };
    if paused {
        run::cancel_unsent(hub, Some(id), plan::PAUSED, false);
    } else if outside.is_some() && s.held.is_some() {
        run::cancel_unsent(hub, Some(id), HELD_CANCEL, true);
    }
    publish(hub, &s);
    Ok(Some(s))
}

/// "Skip next" (skip the coming slot) or undo it. Undoing it from outside Muster's window
/// (`outside`) holds the schedule for the owner's click (`Held`).
pub fn set_skip(hub: &Hub, id: i64, skip: bool, outside: Option<&str>) -> anyhow::Result<Value> {
    let now = hub.schedules.now();
    let s = hub.schedules.edit(id, |s| {
        ensure!(!s.waiting_approval(), "this schedule waits for your approval: approve it first");
        ensure!(!s.when.is_trigger(), "a trigger has no next time to skip: pause it instead");
        if skip {
            s.skip_slot = Some(s.next_run.context("this schedule has no next run to skip")?);
        } else {
            if s.skip_slot.is_some()
                && let Some(why) = outside
            {
                hold_change(s, HeldWhat::Unskipped, why, now);
            }
            s.skip_slot = None;
        }
        Ok(())
    })?;
    publish(hub, &s);
    Ok(schedule_json(hub, &s))
}

/// `schedule.approve`: the owner approves an agent's proposal, or a schedule made or changed
/// outside Muster's window (`Held`). It is checked again as if made now (its agent still takes
/// the work, its time still comes), and then runs like any schedule from its next time: a
/// Claude subscription agent's 7 days start now for a new one (a proposal, one made outside)
/// and for a renewal, and stay as they were for a change. `seen`: the `updated_at` the owner
/// looked at; a schedule changed since is refused, to look at again.
pub fn approve(hub: &Hub, id: i64, seen: Option<i64>) -> anyhow::Result<Value> {
    let before = hub.schedules.get(id).with_context(|| format!("no schedule {id} (see `muster schedule ls`)"))?;
    ensure!(before.waiting_approval(), "schedule {id} isn't waiting for approval");
    ensure!(seen.is_none_or(|t| t == before.updated_at), "it was changed since you looked at it: look at it again");
    let agent = hub.agents().by_id(before.agent_id).context("this schedule's agent was removed")?;
    check_agent(hub, &agent, before.origin())?;
    for a in step_agents(before.then.as_ref()).into_iter().filter_map(|a| hub.agents().by_id(a)) {
        check_agent(hub, &a, before.origin())?;
    }
    let now = hub.schedules.now();
    let next = before.first_run(now)
        .map_err(|e| anyhow::anyhow!("can't approve it as it is: {e:#}. Edit its time, or dismiss it"))?;
    // In particular don't pause a replaced schedule for a proposal that cannot run.
    ensure!(!before.finished(now) && (before.when.is_trigger() || next.is_some()), "no runs left in this window: edit the dates or run limit before approving");
    if let Some(warning) = plan::expiry_warning(&before, &facts_for(hub, &agent, &before), next, now) {
        anyhow::bail!(warning);
    }
    let fresh = before.approval_renews();
    let apply = |s: &mut Schedule| {
        ensure!(s.waiting_approval(), "schedule {id} isn't waiting for approval");
        ensure!(s.updated_at == before.updated_at, "it was changed meanwhile: look at it again");
        if let Some(m) = s.made_by.as_mut().filter(|m| m.waiting()) {
            m.approved_at = Some(now);
        }
        s.held = None;
        s.next_run = next;
        if fresh {
            s.renewed_at = now;
            s.expiry_warned = false;
            s.expired_told = false;
        }
        Ok(())
    };
    // A proposal that replaces a schedule pauses it in the same step (owner, 27 Nov 2026): saved
    // together, so the two never both run. Only while it waits as a proposal: a held change of
    // one approved before pauses nothing again.
    let replaces = before.made_by.as_ref().filter(|m| m.waiting()).and_then(|m| m.replaces.clone());
    let (s, replaced) = match &replaces {
        Some(r) => {
            let (s, done) = hub.schedules.edit_and_pause(id, apply, r)?;
            (s, Some((r, done)))
        }
        None => (hub.schedules.edit(id, apply)?, None),
    };
    hub.schedules.expired_seen.lock().remove(&id);
    if s.when.is_trigger() {
        triggers::changed(hub, s.id);
    }
    publish(hub, &s);
    let mut j = schedule_json(hub, &s);
    if let Some((r, done)) = replaced {
        j["replaced"] = match done {
            Replaced::Paused(old) => {
                run::cancel_unsent(hub, Some(old.id), plan::PAUSED, false);
                publish(hub, &old);
                run::alert_schedule(
                    hub,
                    "info",
                    &format!("Approving \"{}\" paused schedule {} ({})", s.name, old.id, old.name),
                    "",
                    old.id,
                );
                json!({"id": old.id, "name": old.name, "paused": true})
            }
            Replaced::AlreadyPaused => {
                let name = hub.schedules.get(r.id).map_or_else(|| r.name.clone(), |o| o.name);
                json!({"id": r.id, "name": name, "paused": true})
            }
            Replaced::Gone => json!({"id": r.id, "name": r.name, "paused": false, "gone": true}),
        };
    }
    Ok(j)
}

/// Renew a Claude subscription agent's recurring schedule for 7 days from now. An expired one
/// starts again from its next time (the slots it missed stay skipped). From outside Muster's
/// window (`outside`) the renewal is held for the owner's click, which applies it (`Held`).
pub fn renew(hub: &Hub, id: i64, outside: Option<&str>) -> anyhow::Result<Value> {
    let now = hub.schedules.now();
    if let Some(why) = outside {
        let cur = hub.schedules.get(id).with_context(|| format!("no schedule {id}"))?;
        let agent = hub.agents().by_id(cur.agent_id).context("this schedule's agent was removed")?;
        // Nothing to renew (it doesn't expire): nothing to hold either.
        if plan::expires_at(&cur, &facts_for(hub, &agent, &cur)).is_none() && cur.held.is_none() {
            return Ok(schedule_json(hub, &cur));
        }
        let s = hub.schedules.edit(id, |s| {
            hold_change(s, HeldWhat::Renewed, why, now);
            Ok(())
        })?;
        run::cancel_unsent(hub, Some(id), HELD_CANCEL, true);
        publish(hub, &s);
        return Ok(schedule_json(hub, &s));
    }
    let s = hub.schedules.edit(id, |s| {
        s.renewed_at = now;
        s.expiry_warned = false;
        s.expired_told = false;
        if let When::Cron { .. } = s.when {
            s.next_run = s.first_run(now)?;
            s.skip_slot = None;
        }
        Ok(())
    })?;
    hub.schedules.expired_seen.lock().remove(&id);
    publish(hub, &s);
    Ok(schedule_json(hub, &s))
}

pub fn list(hub: &Hub, agent: Option<&str>) -> anyhow::Result<Value> {
    let only = match agent {
        Some(n) => Some(hub.agents().get(n).ok_or_else(|| crate::agents::no_agent(hub, n))?.id),
        None => None,
    };
    let list: Vec<Value> = hub
        .schedules
        .list()
        .iter()
        .filter(|s| only.is_none_or(|a| s.agent_id == a))
        .map(|s| schedule_json(hub, s))
        .collect();
    Ok(json!({ "schedules": list, "settings": settings_json(hub, &hub.schedules.settings()) }))
}

pub fn runs(hub: &Hub, id: i64, before: Option<i64>, limit: Option<usize>) -> anyhow::Result<Value> {
    ensure!(hub.schedules.get(id).is_some(), "no schedule {id}");
    let limit = limit.unwrap_or(RUNS_DEFAULT).clamp(1, RUNS_MAX);
    let mut rs = hub.store().runs(id, before, limit + 1)?;
    let more = rs.len() > limit;
    rs.truncate(limit);
    Ok(json!({ "runs": rs.iter().map(|r| run_json(hub, r)).collect::<Vec<_>>(), "more": more }))
}

/// The preview's facts: its agent and its "Then…" steps' agents (a Claude subscription agent
/// anywhere brings quiet hours by default and the 7-day expiry, as `facts_for` does once saved).
fn preview_facts(hub: &Hub, agent: Option<&Agent>, then_agents: &[String]) -> Facts {
    let mut f = agent.map(|a| facts(hub, a)).unwrap_or_default();
    if !f.subscription_claude {
        f.subscription_claude = then_agents.iter().filter_map(|n| hub.agents().get(n)).any(|a| facts(hub, &a).subscription_claude);
    }
    f
}

#[derive(Deserialize)]
pub struct PreviewInput {
    when: WhenInput,
    starts_at: Option<At>,
    ends_at: Option<At>,
    max_runs: Option<u32>,
    tz: Option<String>,
    quiet_hours: Option<bool>,
    agent: Option<String>,
    /// A trigger keeps its own name, and a limited schedule keeps its completed runs.
    id: Option<i64>,
    #[serde(default)]
    then_agents: Vec<String>,
}

/// `schedule.preview`: the reading and the next runs of `when`, without saving anything.
pub fn preview(hub: &Hub, p: PreviewInput) -> anyhow::Result<Value> {
    let tz = p.tz.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).unwrap_or_else(cron::local_zone_name);
    let now = hub.schedules.now();
    let existing = p.id.and_then(|id| hub.schedules.get(id));
    let agent = match p.agent.as_deref() {
        Some(n) => Some(hub.agents().get(n).ok_or_else(|| crate::agents::no_agent(hub, n))?),
        None => existing.as_ref().and_then(|s| hub.agents().by_id(s.agent_id)),
    };
    let f = preview_facts(hub, agent.as_ref(), &p.then_agents);
    let probe = Schedule {
        when: p.when.resolve_in(hub, &tz, p.id)?,
        tz: tz.clone(),
        starts_at: p.starts_at.map(|t| t.resolve(&tz)).transpose()?,
        ends_at: p.ends_at.map(|t| t.resolve(&tz)).transpose()?,
        max_runs: p.max_runs,
        runs_completed: existing.as_ref().map_or(0, |s| s.runs_completed),
        renewed_at: existing.as_ref().filter(|s| !s.approval_renews()).map_or(now, |s| s.renewed_at),
        ..Default::default()
    };
    probe.validate_window()?;
    let when = &probe.when;
    if when.is_trigger() {
        let note_off = match when {
            When::Note { note_id, .. } => hub.store().load_note(*note_id).ok().flatten().is_some_and(|n| !n.triggers),
            _ => false,
        };
        return Ok(json!({
            "reading": triggers::describe(hub, when),
            "tz": tz,
            "when": when,
            "next": [],
            "quiet": [],
            "quiet_hours_default": f.subscription_claude,
            "missed_default": "run_once",
            "expires": f.subscription_claude,
            "expiry_warning": plan::expiry_warning(&probe, &f, None, now),
            "trigger": true,
            "note_triggers_off": note_off,
            "daily_cap_default": triggers::DAILY_CAP_DEFAULT,
        }));
    }
    let first = probe.first_run(now)?;
    let zone = cron::zone(&tz).map_err(anyhow::Error::msg)?;
    let mut next = Vec::new();
    if let Some(t) = first {
        next.push(t);
        if let When::Cron { cron } = when {
            let c = cron::Cron::parse(cron).map_err(anyhow::Error::msg)?;
            while next.len() < probe.remaining().min(3) as usize {
                match c.next_after(&zone, *next.last().unwrap()) {
                    Some(n) if probe.allows(n) => next.push(n),
                    _ => break,
                }
            }
        }
    }
    let quiet_on = p.quiet_hours.unwrap_or(f.subscription_claude);
    let quiet = quiet_of(&hub.schedules.settings());
    let reading = match when {
        When::Cron { cron } => cron::Cron::parse(cron).map_err(anyhow::Error::msg)?.describe(),
        When::Once { at } => format!("Once, {}", cron::format(&zone, *at, "%a %-d %b %Y at %H:%M")),
        w => triggers::describe(hub, w),
    };
    Ok(json!({
        "reading": reading,
        "tz": tz,
        "when": when,
        "next": next,
        "quiet": next.iter().map(|t| quiet_on && quiet.contains(*t)).collect::<Vec<_>>(),
        "quiet_hours_default": f.subscription_claude,
        "missed_default": plan::effective_missed(&probe, now),
        "expires": f.subscription_claude && matches!(when, When::Cron { .. }),
        "expiry_warning": plan::expiry_warning(&probe, &f, first, now),
    }))
}

/// `schedule.settings.set`: only the fields given change.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsChange {
    pub paused: Option<bool>,
    pub quiet_start: Option<String>,
    pub quiet_end: Option<String>,
    pub unattended_cap: Option<u32>,
    /// OpenRouter: the overall daily cap in dollars (always on: it can't be cleared).
    pub spend_cap: Option<f64>,
    /// OpenRouter: per-agent daily caps in dollars by agent name, `null` to clear one.
    pub agent_spend_caps: Option<BTreeMap<String, Option<f64>>>,
    /// The folders file triggers may watch (the whole list; `[]` for none).
    pub watch_folders: Option<Vec<String>>,
    #[serde(default)]
    #[allow(dead_code)]
    pub from_session: Option<SessionId>,
}

fn cents(dollars: f64) -> anyhow::Result<u32> {
    let c = (dollars * 100.0).round();
    ensure!(
        dollars.is_finite() && c >= 1.0 && c <= crate::spend::MAX_CAP_CENTS as f64,
        "a daily spend cap is $0.01 to ${}",
        crate::spend::MAX_CAP_CENTS / 100
    );
    Ok(c as u32)
}

/// What a settings change loosens, in words (empty: it only tightens or changes nothing): more
/// may then run unattended, so from outside Muster's window it is refused. The unattended cap
/// and the quiet hours are not on the list: they change from the command line and agents too,
/// either way (the owner, 21 Nov 2026).
pub fn settings_widened(before: &Settings, after: &Settings) -> Vec<&'static str> {
    let mut out = Vec::new();
    if before.paused && !after.paused {
        out.push("resuming all schedules");
    }
    if after.spend_cap_cents > before.spend_cap_cents {
        out.push("a higher spend cap");
    }
    if before.agent_spend_caps.iter().any(|(id, c)| after.agent_spend_caps.get(id).is_none_or(|n| n > c)) {
        out.push("a higher or cleared agent spend cap");
    }
    if after.watch_folders.iter().any(|f| !before.watch_folders.contains(f)) {
        out.push("another watched folder");
    }
    out
}

/// `schedule.settings.set`. `window`: from a click in Muster's window; otherwise a change that
/// loosens one of the limits in `settings_widened` is refused whole (the unattended cap and the
/// quiet hours change either way).
pub fn set_settings(hub: &Hub, c: SettingsChange, window: bool) -> anyhow::Result<Value> {
    let next = {
        let mut g = hub.schedules.inner.lock();
        let mut next = g.settings.clone();
        if let Some(p) = c.paused {
            next.paused = p;
        }
        for (field, v) in [(&mut next.quiet_start, c.quiet_start), (&mut next.quiet_end, c.quiet_end)] {
            if let Some(v) = v {
                let m = parse_hhmm(&v).with_context(|| format!("`{v}` isn't a time: use HH:MM, e.g. 23:00"))?;
                *field = format!("{:02}:{:02}", m / 60, m % 60);
            }
        }
        if let Some(n) = c.unattended_cap {
            ensure!(
                (1..=crate::mcp::guard::AGENT_DAILY_PROMPT_CAP as u32).contains(&n),
                "the unattended cap is 1 to {} messages a day",
                crate::mcp::guard::AGENT_DAILY_PROMPT_CAP
            );
            next.unattended_cap = n;
        }
        if let Some(d) = c.spend_cap {
            next.spend_cap_cents = cents(d)?;
        }
        if let Some(caps) = &c.agent_spend_caps {
            for (name, cap) in caps {
                let a = hub.agents().get(name).ok_or_else(|| crate::agents::no_agent(hub, name))?;
                match cap {
                    Some(d) => {
                        next.agent_spend_caps.insert(a.id, cents(*d)?);
                    }
                    None => {
                        next.agent_spend_caps.remove(&a.id);
                    }
                }
            }
        }
        // Caps of agents that are gone go too.
        next.agent_spend_caps.retain(|id, _| hub.agents().by_id(*id).is_some());
        if let Some(folders) = &c.watch_folders {
            next.watch_folders = triggers::check_watch_folders(folders)?;
        }
        // Caps of agents that are gone don't count as cleared.
        let mut base = g.settings.clone();
        base.agent_spend_caps.retain(|id, _| hub.agents().by_id(*id).is_some());
        let wider = settings_widened(&base, &next);
        ensure!(
            window || wider.is_empty(),
            "{} would let more run unattended, so it takes a click in Muster's window (the sidebar's Channels ⋯ → \
             Scheduling settings). From the command line or a script these settings only tighten: pause all, lower spend \
             caps, fewer watched folders. The unattended cap and the quiet hours change from there either way",
            capitalize(&wider.join(", "))
        );
        hub.store().save_runtime(SETTINGS_KEY, &next)?;
        g.settings = next.clone();
        next
    };
    hub.schedules.wake.notify_one();
    // A file trigger whose folder is no longer allowed stops at once (its prompts waiting in a
    // queue are taken back; it is looked at again by the watcher).
    if c.watch_folders.is_some() {
        triggers::watch_folders_changed(hub);
    }
    if next.paused {
        run::cancel_unsent(hub, None, plan::PAUSED_ALL, false);
    }
    let v = settings_json(hub, &next);
    hub.emit(ServerEvent::ScheduleSettings(v.clone()));
    // Every schedule's status may read differently (paused for all).
    for s in hub.schedules.list() {
        publish(hub, &s);
    }
    Ok(v)
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// `schedule.run`: run it now (origin schedule, like any run), whatever its timing. Returns the
/// run: pending, or skipped when its previous run is still going.
pub fn run_now(hub: &Arc<Hub>, id: i64) -> anyhow::Result<Value> {
    let s = hub.schedules.get(id).with_context(|| format!("no schedule {id}"))?;
    ensure!(!s.waiting_approval(), "this schedule waits for your approval: approve it before it runs");
    let agent = hub.agents().by_id(s.agent_id).context("this schedule's agent was removed")?;
    check_agent(hub, &agent, s.origin())?;
    let now = hub.schedules.now();
    let mut r = Run::new(id, now, RunKind::Manual, now);
    // The busy rule, answered now: the same schedule's previous run is still going.
    if run::previous_running(hub, id, i64::MAX)?
        && let plan::Gate::Skip(why) = plan::gate(true, false, 0)
    {
        r.outcome = Outcome::Skipped;
        r.reason = Some(why);
        r.finished_at = Some(now);
    }
    r.id = hub.store().insert_run(&r)?;
    publish_run(hub, &r);
    if r.outcome == Outcome::Pending {
        run::spawn_execute(hub.clone(), r.clone());
    }
    Ok(run_json(hub, &r))
}

/// The injector is about to submit a prompt from `source` (and checks again right before
/// Enter). For a schedule's message: may it still go? `Some(action)`: no, and why. The run must
/// still be pending (not timed out, its schedule not removed) and, for a timed run, its rules
/// must still hold now (`plan::still_ok`), as when it was taken up. Allowed: the time is kept
/// for the 15-minute floor. Any other prompt: `None`.
pub fn submit_gate(hub: &Hub, source: &crate::agents::Source, commit: bool) -> Option<plan::Action> {
    gate(hub, source, commit, false)
}

/// `submit_gate` before another Enter on the same prompt: its own first Enter, already recorded for
/// the 15-minute floor, doesn't count against it.
pub fn resubmit_gate(hub: &Hub, source: &crate::agents::Source) -> Option<plan::Action> {
    gate(hub, source, false, true)
}

fn gate(hub: &Hub, source: &crate::agents::Source, commit: bool, again: bool) -> Option<plan::Action> {
    let crate::agents::Source::Chain(p) = source else { return None };
    let msg = p.msg_id?;
    if p.origin == Origin::Human {
        return None;
    }
    let m = hub.store().agent_message(msg).ok().flatten()?;
    run::parse_sender(&m.from)?;
    let deny = |why: &str| Some(plan::Action::Skip(why.to_string()));
    let Some(r) = run::run_for_msg(hub, msg, &m.from) else { return deny("its schedule was removed") };
    if r.outcome != Outcome::Pending {
        return deny("its run had already ended before the prompt could be submitted");
    }
    let Some(s) = hub.schedules.get(r.schedule_id) else { return deny("its schedule was removed") };
    let Some(agent) = hub.agents().by_id(s.agent_id) else { return deny("its agent was removed") };
    // Held: no prompt of it goes, Run now's and steps' included.
    if s.waiting_approval() {
        return deny(plan::WAITING);
    }
    if !s.permits_run(&r, hub.schedules.now()) {
        return deny(plan::OUTSIDE_WINDOW);
    }
    if r.kind != RunKind::Manual {
        let settings = hub.schedules.settings();
        // A step is part of its run: the schedule's daily cap and floor were its run's.
        let (today, since) = if r.kind == RunKind::Chain {
            (0, None)
        } else {
            (
                run::runs_on_day(hub, &s, r.slot, Some(msg)).unwrap_or(0),
                s.last_sent.filter(|_| !again).map(|t| now_ms() - t),
            )
        };
        if let Some(a) = plan::still_ok(&s, hub.schedules.now(), &settings, &quiet_of(&settings), &facts_for(hub, &agent, &s), r.slot, today, since) {
            return Some(a);
        }
        // A note trigger's prompt goes only while its note still allows triggers.
        if r.kind == RunKind::Triggered
            && let Some(a) = triggers::event_flag(hub, &s)
        {
            return Some(a);
        }
    }
    // Recorded at the last check, right before Enter, for timed runs (Run now is the human's).
    if commit
        && r.kind != RunKind::Manual
        && r.kind != RunKind::Chain
        && let Err(e) = hub.schedules.edit(s.id, |x| {
            x.last_sent = Some(now_ms());
            Ok(())
        })
    {
        tracing::warn!(schedule = s.id, "recording when its prompt went out: {e:#}");
    }
    None
}

/// Is `from` a schedule's, trigger's or "Then…" step's sender?
pub fn is_run_sender(from: &str) -> bool {
    run::parse_sender(from).is_some()
}

/// The injector took a schedule's prompt back without submitting it (`submit_gate` said no).
pub fn not_submitted(hub: &Arc<Hub>, source: &crate::agents::Source, action: plan::Action) {
    let crate::agents::Source::Chain(p) = source else { return };
    let Some(msg) = p.msg_id else { return };
    run::unsent(hub, msg, action);
}

/// A reply arrived for agent message `msg` (the hook handler's final message, or a `reply` the
/// run took after it stopped waiting: `agent_reply::finish`): a schedule run's reply goes to its
/// note even when the run had stopped waiting for it, once. A run still waiting files it itself
/// when it ends (`run::finish`), with the reply it took: a final message and a `reply` that both
/// arrive in its wait can't put one text in the note and the other in `{reply}`.
pub fn on_reply(hub: &Hub, msg: i64) {
    let Ok(Some(r)) = hub.store().run_by_msg(msg) else { return };
    let Some(s) = hub.schedules.get(r.schedule_id) else { return };
    if r.kind != RunKind::Chain && r.outcome != Outcome::Pending {
        run::reply_to_note_once(hub, &s, &r);
    }
    if r.outcome != Outcome::Pending {
        // Its history line now reads "replied" (late).
        publish_run(hub, &r);
    }
}

/// Start the scheduler (once, at daemon start, after agents autostart is under way).
pub fn spawn(hub: Arc<Hub>) {
    triggers::spawn(hub.clone());
    tokio::spawn(async move {
        run::recover(&hub);
        run::scheduler_loop(hub).await;
    });
}

/// `trigger.fire` (`muster trigger <name>`): the human's own client, no secret needed.
pub fn fire(hub: &Hub, name: &str, payload: Option<&str>) -> anyhow::Result<Value> {
    triggers::fire_url(hub, name, None, payload.map(str::as_bytes), &format!("`muster trigger {name}` was run"))
        .map_err(|(_, why)| anyhow::anyhow!(if why.starts_with("unknown") { format!("no trigger named {name} (see `muster schedule ls`)") } else { why }))
}

#[cfg(test)]
mod tests;
