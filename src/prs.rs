//! Pull requests for the human to merge (docs/MCP.md "Pull requests to merge", docs/UI.md "PRs to
//! merge"): an agent posts a card for a pull request it wants merged; the human merges it with a
//! click in Muster's window, and Muster's own code (never a model) does the merge.
//!
//! - `lead_merge` shares the GitHub engine with card clicks for human-origin lead work.
//!   It cannot merge through a card and records every attempt in a separate audit.
//! - `post_pr` checks the card (every problem listed at once), copies its pictures into Muster's
//!   data directory (a rebuild in the agent's folder can't swap them later), and stores it. It
//!   doesn't call GitHub: posting stays fast and works offline. Posting the same pull request again
//!   replaces its open card, keeping the number.
//! - Muster reads each open card's pull request from GitHub when the tab asks (`refresh`: when it
//!   is shown, every 2 minutes while it is, and with Check again). `verdict` turns a read into the
//!   four rules on the card (open and not a draft, the commit the agent posted, fits onto the base,
//!   checks). A new head marks the card stale and tells the poster once.
//! - `merge` (only from a click in Muster's window: `rpc::pr_from_window`) claims the card in one
//!   transaction for the commit, base and post the human saw and returns; in its own task it reads
//!   the pull request again and refuses unless every rule passes, the base is unchanged and the base
//!   branch has no merge queue, then runs the one write, `gh pr merge --merge --match-head-commit=<the
//!   posted commit>` (src/pr.rs `Gh`), and reads it back: merged as commit X, refused with GitHub's
//!   words, or not known yet (it may still merge; the next read settles it). A restart in the middle
//!   reads GitHub again at the next start (`resume`).
//! - `arm` ("Merge when checks complete", from the same clicks) keeps the human's decision for the
//!   commit, base and post they reviewed while its checks still run. Muster reads it on a timer
//!   (src/prs/auto_merge.rs) and then starts that same merge, or stops and says why on the card.
//!   Never GitHub's own auto-merge: Muster's rules hold, also where GitHub has no such setting.
//! - Every outcome the poster should know (merged, refused, changes asked, stale) is a message in
//!   the card's `outbox`, stored first, then delivered as an answer to a question is
//!   (src/relay.rs): to the posting agent by name, else its session, else its lead; a restart
//!   finishes it.

mod auto_merge;
mod lead;
pub use auto_merge::{arm, disarm, ensure_off as ensure_auto_merge_off, spawn as spawn_auto_merge};
pub use lead::{LeadAttempt, lead_merge};

use std::collections::BTreeSet;
use crate::questions::{Cell, Costs, Focus, matrix_optional, matrix_text, require_changes};
use std::sync::Arc;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agents::{self, Origin};
use crate::hub::Hub;
use crate::model::*;
use crate::pr::{Gh, GhError};
use crate::relay::{Delivery, DeliveryStatus, Who};

/// Open cards one poster may have, and in all.
pub const MAX_OPEN_PER_POSTER: usize = 20;
pub const MAX_OPEN: usize = 100;
pub const MAX_PICTURES: usize = 6;
/// All of one card's pictures together.
pub const MAX_CARD_BYTES: usize = 24 << 20;
/// Merged and closed cards a listing returns (the newest).
pub const DONE_LIMIT: usize = 50;
/// A card's pull request is read again at most this often (Check again: `FORCED_REFRESH_MS`).
pub const REFRESH_MS: i64 = 60_000;
const FORCED_REFRESH_MS: i64 = 3_000;
/// GitHub reads at once, in one refresh.
const PARALLEL_READS: usize = 4;
/// Reads of a merge's result before Muster takes GitHub's word that it didn't merge.
const RESULT_READS: u32 = 3;
const PICTURE_EXT: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "svg"];
/// A picture more than this many times as tall as it is wide is left out of a card: fitted to the
/// window it is a sliver too narrow to read (a full-page phone screenshot, 390 x 8000). One phone
/// screen (390 x 844, about 2.2) and anything wider are shown.
pub const MAX_TALL: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Writing,
    /// In the tab, waiting for the human.
    Waiting,
    /// The human's click claimed it; Muster is reading and merging it.
    Merging,
    Merged,
    /// GitHub's newest commit isn't the one posted: Merge is off until it is posted again.
    Stale,
    /// The human asked for changes: out of the list until it is posted again.
    ChangesAsked,
    /// The human declined the card. GitHub is unchanged.
    Rejected,
    /// Its poster took it back.
    Withdrawn,
    /// Closed on GitHub, or merged there by something other than this card.
    Closed,
}

/// The statuses of an open card: one per pull request (`prs_open`), posting again replaces it.
pub const OPEN_STATUSES: [Status; 5] = [Status::Writing, Status::Waiting, Status::Merging, Status::Stale, Status::ChangesAsked];

/// The statuses in which the human or Muster has the card. A pull request in one of these is taken
/// care of, so it isn't unlisted (src/unlisted.rs).
pub const LISTED_STATUSES: [Status; 4] = [Status::Waiting, Status::Writing, Status::Stale, Status::Merging];

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Writing => "writing",
            Status::Waiting => "waiting",
            Status::Merging => "merging",
            Status::Merged => "merged",
            Status::Stale => "stale",
            Status::ChangesAsked => "changes_asked",
            Status::Rejected => "rejected",
            Status::Withdrawn => "withdrawn",
            Status::Closed => "closed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Before,
    After,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PrRow {
    pub what: String,
    pub before: Cell,
    pub after: Cell,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PrExample {
    pub case: String,
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Picture {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<Focus>,
    /// Where the agent had it (shown in Details).
    pub path: String,
    pub caption: String,
    pub side: Side,
    /// Muster's copy, inside the card's directory (`<post>/<index>.<ext>`); empty when it was
    /// left out.
    pub file: String,
    /// Left out for being too tall to read (`MAX_TALL`): its size. Muster keeps no copy, and the
    /// window shows a line in its place, so the other pictures keep their pairs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub too_tall: Option<Size>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

/// The picture's size when it is too tall to read in the window (`MAX_TALL`); `None` for one that
/// is shown, or whose header doesn't give a size.
pub fn too_tall(mime: &str, bytes: &[u8]) -> Option<Size> {
    let (width, height) = crate::image_size::size(mime, bytes)?;
    (height as u64 > MAX_TALL as u64 * width as u64).then_some(Size { width, height })
}

/// One check's verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mark {
    Pass,
    Fail,
    /// Not a failure, but Merge is off (new commits).
    Warn,
    /// GitHub is still working it out (checks running, mergeability not computed yet).
    Wait,
    /// Nothing to check (no checks at all).
    None,
}

/// A pull request's checks, counted from GitHub's status check rollup.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checks {
    pub total: u32,
    pub passed: u32,
    pub failed: u32,
    pub running: u32,
    /// The first few failing and running ones, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failing: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting: Vec<String>,
    /// Every one of them by name (`check_id`), `total` in all (empty: read before Muster kept them).
    /// Only Muster's own: `view` leaves it out.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub all: BTreeSet<String>,
}

/// What Muster read from GitHub about a card's pull request (`gh pr view`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Read {
    pub at: i64,
    /// OPEN, CLOSED or MERGED.
    pub state: String,
    pub draft: bool,
    pub head_sha: String,
    pub base: String,
    /// MERGEABLE, CONFLICTING or UNKNOWN (GitHub still computing).
    pub mergeable: String,
    pub merge_state: String,
    pub title: String,
    pub url: String,
    pub author: String,
    pub additions: u64,
    pub deletions: u64,
    pub files: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_commit: Option<String>,
    /// Auto-merge is on for it on GitHub (GitHub would merge it by itself, its own way).
    #[serde(default)]
    pub auto_merge: bool,
    /// GitHub's reply lacked a field the rules rest on, or had a value Muster doesn't know.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
    pub checks: Checks,
}

/// The four rules on the card, from a read, against the commit that was posted. `ok`: Merge may
/// go; `reason`: why not, in plain words ("it conflicts with master").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub ok: bool,
    pub state: Mark,
    pub commit: Mark,
    pub base: Mark,
    pub checks: Mark,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadError {
    pub at: i64,
    pub text: String,
}

/// A merge the human started that didn't happen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub at: i64,
    /// In plain words, after "Not merged: " ("it conflicts with master").
    pub reason: String,
    /// GitHub's (gh's) own words, when it said something.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_said: Option<String>,
    /// Muster asked GitHub to merge but couldn't confirm the result (gh timed out, the read back
    /// failed, or GitHub left it open after accepting): it may still merge. The next read settles it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unknown: bool,
    /// The poster wasn't told (a restart cut the merge off before any result).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub not_told: bool,
}

/// The human's click and what came of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeTry {
    /// When the human's click claimed it.
    pub at: i64,
    /// The commit it was for (the posted one), the post the human saw, and the base branch the
    /// window showed: the merge goes ahead only if GitHub's read before it shows that base.
    pub sha: String,
    #[serde(default)]
    pub post: u32,
    #[serde(default)]
    pub base: String,
    /// When the write (`gh pr merge`) was started: only then can a merge found later be this click's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_at: Option<i64>,
    /// The merge commit GitHub made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Muster started it once the checks had passed (`at` is then that moment): when the human
    /// clicked "Merge when checks complete".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub armed_at: Option<i64>,
    /// With `armed_at`: the checks that had all passed then. The merge goes ahead only if GitHub's
    /// read before it lists exactly these, all passed. Only Muster's own: `view` leaves it out.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub checks: BTreeSet<String>,
}

/// "Merge when checks complete": the human's decision, waiting for the checks. Only a waiting card
/// has one. It is for exactly the commit, post and base branch the human saw.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeWhenReady {
    pub at: i64,
    pub sha: String,
    pub post: u32,
    pub base: String,
    /// Every check GitHub has listed for the commit, from what the human saw on: each must pass.
    /// Only Muster's own: `view` leaves it out.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub seen: BTreeSet<String>,
    /// Every check listed had passed at the last read: Muster reads once more before it merges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passed: Option<ChecksPassed>,
}

/// The first read that found every check it lists passed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChecksPassed {
    pub at: i64,
    /// How many checks GitHub listed then. More of them later: it wasn't every check yet.
    pub total: u32,
    /// The checks it listed before and doesn't any more ("CI / integration and 2 more"). Still so at
    /// the next read: Muster stops instead of merging.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing: Option<String>,
}

/// The decision ("Merge when checks complete") a window showed when the human clicked Check again
/// there. Cancelled, set again or changed since: that click was about another one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub post: u32,
    pub sha: String,
    pub base: String,
    /// `MergeWhenReady::at`.
    pub armed_at: i64,
}

impl Decision {
    fn is(&self, arm: &MergeWhenReady) -> bool {
        (self.post, self.sha.as_str(), self.base.as_str(), self.armed_at) == (arm.post, arm.sha.as_str(), arm.base.as_str(), arm.at)
    }
}

/// Why Muster didn't go through with a `MergeWhenReady`: the card waits for the human again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoMergeStopped {
    pub at: i64,
    /// When the human had clicked "Merge when checks complete".
    pub armed_at: i64,
    /// In plain words, after "Auto-merge stopped: " ("1 of 3 checks failed").
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changes {
    pub at: i64,
    pub words: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ended {
    pub at: i64,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteKind {
    Merged,
    Refused,
    ChangesAsked,
    Stale,
}

/// A message for the poster, stored before it is delivered (src/relay.rs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub kind: NoteKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<u32>,
    pub at: i64,
    /// The sender label: `muster` for Muster's results, `human` for the human's own words.
    pub from: String,
    /// The words, as they go to the poster itself (`for_lead` adds why they reach its lead).
    pub text: String,
    pub delivery: Delivery,
    /// Who it is for and the provenance it travels with, fixed when it was written (a later post
    /// of the card, by its poster or its lead, never redirects or relabels it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Who>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<crate::agents::Prov>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pr {
    #[serde(flatten, default)]
    pub extra: crate::cards::Extra,
    #[serde(flatten)]
    pub rewrite: crate::card_writer::Rewrite,
    /// The card's headline in plain words. Without one, the window shows GitHub's title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison_rows: Option<Vec<PrRow>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worked_example: Option<PrExample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub costs: Option<Costs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub technical: Option<String>,
    /// The card's number (P<id>), from the row.
    #[serde(default)]
    pub id: i64,
    pub status: Status,
    pub created_at: i64,
    pub updated_at: i64,
    pub poster: Who,
    pub origin: Origin,
    pub hop: u32,
    /// OWNER/NAME as the agent gave it; GitHub's own address is in `github.url`.
    pub repo: String,
    pub number: u64,
    /// The commit the agent posted the card for: the only one Merge merges.
    pub head_sha: String,
    pub summary: String,
    pub who_notices: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pictures: Vec<Picture>,
    pub tests: String,
    pub undo: String,
    pub after_merge: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
    /// How many times it was posted (1: once). Pictures of post N are in directory N.
    pub post: u32,
    /// "Not now": set aside at this time (it moves down the list).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub later: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<Read>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    /// The last read failed (the read before it, if any, is kept in `github`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_error: Option<ReadError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<Refusal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge: Option<MergeTry>,
    /// Set by `arm`; gone once the merge starts, stops or is cancelled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_when_ready: Option<MergeWhenReady>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_merge_stopped: Option<AutoMergeStopped>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<Changes>,
    /// The poster was told its card went stale (once per post).
    #[serde(default)]
    pub stale_told: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawn: Option<Ended>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<Ended>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outbox: Vec<Note>,
}

impl Pr {
    /// Forget "Merge when checks complete" and why it last stopped: the card left the human's list,
    /// or a click on Merge took over.
    pub(crate) fn drop_auto_merge(&mut self) {
        self.merge_when_ready = None;
        self.auto_merge_stopped = None;
    }
}

/// Why `Store::post_pr` refused a card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PostRefusal {
    /// Another poster has this pull request's open card (its label, its number).
    Theirs(String, i64),
    /// Being merged right now (its number).
    Merging(i64),
    PosterFull(usize),
    Full(usize),
    /// The open card changed while this post was being checked.
    Changed,
}

// ----- GitHub's answer -----

fn s<'a>(v: &'a Value, k: &str) -> &'a str { v.get(k).and_then(Value::as_str).unwrap_or("") }
fn n(v: &Value, k: &str) -> u64 { v.get(k).and_then(Value::as_u64).unwrap_or(0) }

/// One entry of a status check rollup: passed, failed, or still running. A CheckRun passes when
/// it is COMPLETED with SUCCESS, NEUTRAL or SKIPPED (gh gives a running one an empty
/// conclusion); a StatusContext passes with SUCCESS and runs while PENDING or EXPECTED. Anything
/// else (FAILURE, CANCELLED, TIMED_OUT, ACTION_REQUIRED, STALE, ERROR, a kind Muster doesn't
/// know) counts as failed: Merge is never on for a check Muster can't read as passed.
fn check_mark(c: &Value) -> Mark {
    match s(c, "__typename") {
        "CheckRun" => match (s(c, "status"), s(c, "conclusion")) {
            ("COMPLETED", "SUCCESS" | "NEUTRAL" | "SKIPPED") => Mark::Pass,
            ("COMPLETED", _) => Mark::Fail,
            _ => Mark::Wait,
        },
        "StatusContext" => match s(c, "state") {
            "SUCCESS" => Mark::Pass,
            "PENDING" | "EXPECTED" => Mark::Wait,
            _ => Mark::Fail,
        },
        _ => Mark::Fail,
    }
}

fn check_name(c: &Value) -> String {
    let name = if s(c, "__typename") == "StatusContext" { s(c, "context") } else { s(c, "name") };
    clip(&plain(name), 80)
}

/// Check `c`'s name in `Checks::all`, as GitHub shows it ("CI / integration"). `listed` has the ones
/// before it: two of the same name (a check run and a status, or no name at all) stay two.
fn check_id(c: &Value, listed: &BTreeSet<String>) -> String {
    let (flow, name) = match s(c, "__typename") {
        "StatusContext" => ("", s(c, "context")),
        _ => (s(c, "workflowName"), s(c, "name")),
    };
    let name = match (plain(flow), plain(name)) {
        (_, name) if name.is_empty() => "without a name".to_string(),
        (flow, name) if flow.is_empty() => name,
        (flow, name) => format!("{flow} / {name}"),
    };
    if !listed.contains(&name) { return name }
    (2..).map(|n| format!("{name} ({n})")).find(|id| !listed.contains(id)).unwrap_or(name)
}

/// Identity key for deduplicating repeated runs of the same check on one commit SHA.
/// Unnamed or unknown entries return `None` so they are never collapsed into another check.
fn check_key(c: &Value) -> Option<(&str, &str, &str)> {
    match s(c, "__typename") {
        "CheckRun" => {
            let name = s(c, "name");
            (!name.is_empty()).then_some(("CheckRun", s(c, "workflowName"), name))
        }
        "StatusContext" => {
            let ctx = s(c, "context");
            (!ctx.is_empty()).then_some(("StatusContext", "", ctx))
        }
        _ => None,
    }
}

/// Ordering key to select the newest entry among runs sharing `check_key`.
/// An active (`Mark::Wait`) entry with no timestamps yet (`QUEUED`) sorts after completed runs so a
/// newly queued rerun is never hidden behind an older pass; otherwise newer ISO-8601 UTC timestamps
/// win, breaking ties by later position in GitHub's array.
fn check_order(c: &Value, idx: usize) -> (bool, &str, &str, usize) {
    let primary = match s(c, "__typename") {
        "StatusContext" => s(c, "createdAt"),
        _ => {
            let started = s(c, "startedAt");
            if started.is_empty() { s(c, "completedAt") } else { started }
        }
    };
    let secondary = s(c, "completedAt");
    let unstarted_wait = primary.is_empty() && secondary.is_empty() && check_mark(c) == Mark::Wait;
    (unstarted_wait, primary, secondary, idx)
}

fn latest_checks(entries: &[Value]) -> Vec<&Value> {
    let mut out: Vec<&Value> = Vec::with_capacity(entries.len());
    let mut seen: std::collections::HashMap<(&str, &str, &str), (usize, (bool, &str, &str, usize))> =
        std::collections::HashMap::new();
    for (idx, c) in entries.iter().enumerate() {
        let Some(key) = check_key(c) else {
            out.push(c);
            continue;
        };
        let ord = check_order(c, idx);
        match seen.entry(key) {
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert((out.len(), ord));
                out.push(c);
            }
            std::collections::hash_map::Entry::Occupied(mut e) => {
                let (pos, best) = *e.get();
                if ord > best {
                    out[pos] = c;
                    e.insert((pos, ord));
                }
            }
        }
    }
    out
}

fn clip(t: &str, max: usize) -> String {
    match t.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &t[..i]),
        None => t.to_string(),
    }
}

/// `gh pr view --json VIEW_FIELDS` output as a `Read` at time `at`. GitHub's text (title, names)
/// is cleaned to plain text; it is only ever shown.
pub fn read_view(v: &Value, at: i64) -> Read {
    let mut checks = Checks::default();
    let empty = Vec::new();
    let rollup = v.get("statusCheckRollup").and_then(Value::as_array).unwrap_or(&empty);
    for c in latest_checks(rollup) {
        checks.total += 1;
        checks.all.insert(check_id(c, &checks.all));
        match check_mark(c) {
            Mark::Pass => checks.passed += 1,
            Mark::Wait => {
                checks.running += 1;
                if checks.waiting.len() < 5 { checks.waiting.push(check_name(c)); }
            }
            _ => {
                checks.failed += 1;
                if checks.failing.len() < 5 { checks.failing.push(check_name(c)); }
            }
        }
    }
    let clean = |t: &str, max: usize| clip(&plain(t), max);
    // Every field the four rules rest on, in a form gh gives it: else the read counts as failed.
    // The base branch exactly as GitHub names it (compared with what the human saw, and shown):
    // a name that cleaning would change can't be shown faithfully, so the read counts as failed.
    let base_raw = s(v, "baseRefName");
    let base_ok = (1..=255).contains(&base_raw.len()) && plain(base_raw) == base_raw && !base_raw.chars().any(char::is_whitespace);
    let complete = matches!(s(v, "state"), "OPEN" | "CLOSED" | "MERGED")
        && v.get("isDraft").is_some_and(Value::is_boolean)
        && matches!(s(v, "mergeable"), "MERGEABLE" | "CONFLICTING" | "UNKNOWN")
        && v.get("statusCheckRollup").is_some_and(|c| c.is_array() || c.is_null())
        && v.get("autoMergeRequest").is_some_and(|a| a.is_null() || a.is_object())
        && base_ok;
    let sha = s(v, "headRefOid").to_ascii_lowercase();
    Read {
        at,
        state: clean(s(v, "state"), 20),
        draft: v.get("isDraft").and_then(Value::as_bool).unwrap_or(false),
        head_sha: if crate::pr::sha_ok(&sha) { sha } else { String::new() },
        base: if base_ok { base_raw.to_string() } else { clean(base_raw, 200) },
        mergeable: clean(s(v, "mergeable"), 20),
        merge_state: clean(s(v, "mergeStateStatus"), 20),
        title: clean(s(v, "title"), 300),
        url: crate::pr::https_url(s(v, "url")).unwrap_or("").to_string(),
        author: clean(v.get("author").and_then(|a| a.get("login")).and_then(Value::as_str).unwrap_or(""), 100),
        additions: n(v, "additions"),
        deletions: n(v, "deletions"),
        files: n(v, "changedFiles"),
        merge_commit: v.get("mergeCommit").and_then(|m| m.get("oid")).and_then(Value::as_str)
            .map(str::to_ascii_lowercase).filter(|o| crate::pr::sha_ok(o)),
        auto_merge: v.get("autoMergeRequest").is_some_and(|a| !a.is_null()),
        incomplete: !complete,
        checks,
    }
}

/// The four rules for read `r` of a card posted for `posted` (pure; tested against real gh output).
/// GitHub still computing whether it fits (UNKNOWN) doesn't refuse on its own: the merge call
/// decides, and its refusal is shown. No checks at all passes ("GitHub runs no checks here").
pub fn verdict(r: &Read, posted: &str) -> Verdict {
    let state = if r.state == "OPEN" && !r.draft && !r.auto_merge && !r.incomplete { Mark::Pass } else { Mark::Fail };
    let commit = if !r.head_sha.is_empty() && r.head_sha == posted { Mark::Pass } else { Mark::Warn };
    let base = match r.mergeable.as_str() {
        "MERGEABLE" => Mark::Pass,
        "CONFLICTING" => Mark::Fail,
        _ => Mark::Wait,
    };
    let c = &r.checks;
    let checks = if c.failed > 0 { Mark::Fail } else if c.running > 0 { Mark::Wait } else if c.total == 0 { Mark::None } else { Mark::Pass };
    let base_name = if r.base.is_empty() { "the base branch".to_string() } else { r.base.clone() };
    let reason = if state == Mark::Fail {
        Some(match r.state.as_str() {
            "MERGED" => "it is merged on GitHub already".to_string(),
            "CLOSED" => "it is closed on GitHub".to_string(),
            _ if r.incomplete => "GitHub's reply lacked something Muster checks; Check again".to_string(),
            "OPEN" if r.draft => "it is still a draft".to_string(),
            "OPEN" => "auto-merge is on for it on GitHub, so GitHub would merge it by itself".to_string(),
            other => format!("GitHub says it is {}", if other.is_empty() { "in no state Muster knows" } else { other }),
        })
    } else if commit != Mark::Pass {
        Some("it has new commits since it was posted".to_string())
    } else if base == Mark::Fail {
        Some(format!("it conflicts with {base_name}"))
    } else if checks == Mark::Fail {
        Some(format!("{} of {} {} failed", c.failed, c.total, if c.total == 1 { "check" } else { "checks" }))
    } else if checks == Mark::Wait {
        Some("a check is still running".to_string())
    } else {
        None
    };
    Verdict { ok: reason.is_none(), state, commit, base, checks, reason }
}

pub(crate) fn gh_words(e: &GhError) -> String {
    match e {
        GhError::Missing => "gh (the GitHub CLI) isn't installed or not on Muster's PATH".to_string(),
        GhError::NotSignedIn(d) => format!("gh isn't signed in to GitHub: run `gh auth login` ({})", clip(d, 300)),
        GhError::Other(d) => clip(d, 600),
    }
}

// ----- posting -----

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PictureIn {
    pub focus: Option<Focus>,
    pub path: String,
    pub caption: String,
    pub side: Side,
}

/// `post_pr`'s arguments.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewPr {
    pub title: Option<String>,
    pub changes: Option<Vec<PrRow>>,
    pub subject: Option<String>,
    pub worked_example: Option<PrExample>,
    pub costs: Option<Costs>,
    pub technical: Option<String>,
    pub repo: String,
    pub number: u64,
    pub head_sha: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub who_notices: String,
    #[serde(default)]
    pub pictures: Vec<PictureIn>,
    #[serde(default)]
    pub tests: String,
    #[serde(default)]
    pub undo: String,
    #[serde(default)]
    pub after_merge: String,
    #[serde(default)]
    pub details: Option<String>,
}

/// A card that passed the check, its pictures read, not yet stored.
#[derive(Debug, Clone)]
pub struct Checked {
    pub title: Option<String>,
    pub changes: Option<Vec<PrRow>>,
    pub subject: Option<String>,
    pub worked_example: Option<PrExample>,
    pub costs: Option<Costs>,
    pub technical: Option<String>,
    pub repo: String,
    pub number: u64,
    pub head_sha: String,
    pub summary: String,
    pub who_notices: String,
    pub pictures: Vec<CheckedPicture>,
    pub tests: String,
    pub undo: String,
    pub after_merge: String,
    pub details: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CheckedPicture {
    pub pic: PictureIn,
    pub mime: &'static str,
    /// Empty when it is left out (`too_tall`).
    pub data: Vec<u8>,
    pub too_tall: Option<Size>,
}

/// Plain text from an agent or GitHub: control characters cleaned (`clean_text`), and Unicode's
/// direction controls dropped, so text can't be shown reordered.
pub(crate) fn plain(t: &str) -> String {
    crate::mcp::tools::clean_text(t).chars()
        .filter(|c| !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{061c}'))
        .collect()
}

pub(crate) fn clean(t: &str) -> String {
    plain(t).trim().to_string()
}

fn field(p: &mut Vec<String>, name: &str, value: &str, min: usize, max: usize, one_line: bool, need: &str) {
    let n = value.chars().count();
    if n == 0 {
        p.push(format!("{name} is missing: {need}"));
    } else if n < min {
        p.push(format!("{name} is too short ({n} characters, at least {min}): {need}"));
    } else if n > max {
        p.push(format!("{name} is too long ({n} characters, at most {max})"));
    }
    if one_line && value.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
        p.push(format!("{name} must be one line"));
    }
}

fn ext_of(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "svg",
    }
}

/// The check every card passes before it is stored: which pull request and commit, what changes
/// and who notices, the tests the agent ran, how to undo it, what comes after the merge, and
/// pictures that are images. Every problem is listed, so one retry can fix them all.
pub fn check(c: NewPr) -> Result<Checked, Vec<String>> {
    check_fields(c, false)
}

pub(crate) fn check_fields(mut c: NewPr, copied: bool) -> Result<Checked, Vec<String>> {
    let mut p = Vec::new();
    let repo = c.repo.trim().to_string();
    if crate::pr::split_repo(&repo).is_none() {
        p.push(format!("repo: OWNER/NAME on GitHub, such as acme/notes-app (got {:?})", clip(&repo, 120)));
    }
    if !(1..=1u64 << 53).contains(&c.number) {
        p.push("number: the pull request's number on GitHub".into());
    }
    let head_sha = c.head_sha.trim().to_ascii_lowercase();
    if !crate::pr::sha_ok(&head_sha) {
        p.push("head_sha: the full 40-character id of the commit you mean (git rev-parse HEAD after you pushed); Merge merges only that commit".into());
    }
    if let Some(title) = &mut c.title {
        *title = clean(title);
        field(&mut p, "title", title, 1, 160, true, "a plain-English headline for the card, or leave title out to show GitHub's");
    }
    let summary = clean(&c.summary);
    let who_notices = clean(&c.who_notices);
    let tests = clean(&c.tests);
    let undo = clean(&c.undo);
    let after_merge = clean(&c.after_merge);
    let details = Some(clean(c.details.as_deref().unwrap_or(""))).filter(|d| !d.is_empty());
    field(&mut p, "summary", &summary, 20, 600, false,
        "one to three plain sentences on what changes, for someone who knows the product but not the code");
    field(&mut p, "who_notices", &who_notices, 10, 300, false, "who notices the change, and where (\"anyone who opens the settings page\")");
    field(&mut p, "tests", &tests, 10, 1000, false, "the tests you ran and their result, in your own words");
    field(&mut p, "undo", &undo, 10, 500, false, "how to undo it if it goes wrong (\"revert the merge commit\")");
    field(&mut p, "after_merge", &after_merge, 5, 500, false,
        "what has to happen after the merge, and who does it (\"I pull and rebuild; then reload the window\"), or \"nothing\"");
    if let Some(d) = &details {
        field(&mut p, "details", d, 1, 2000, false, "");
    }
    if let Some(rows) = &mut c.changes {
        if !(1..=4).contains(&rows.len()) { p.push("changes needs 1 to 4 rows".into()); }
        for (i, row) in rows.iter_mut().enumerate() {
            let name = format!("changes row {}", i + 1);
            matrix_text(&mut p, &format!("{name}.what"), &mut row.what, 60);
            row.before.check(&mut p, &format!("{name}.before"), 160, i == 0);
            row.after.check(&mut p, &format!("{name}.after"), 160, i == 0);
        }
    } else {
        require_changes(&mut p, &[("costs", c.costs.is_some()), ("worked_example", c.worked_example.is_some())]);
    }
    if let Some(ex) = &mut c.worked_example {
        matrix_text(&mut p, "worked_example.case", &mut ex.case, 160);
        matrix_text(&mut p, "worked_example.before", &mut ex.before, 300);
        matrix_text(&mut p, "worked_example.after", &mut ex.after, 300);
    }
    if let Some(costs) = &mut c.costs { costs.check(&mut p, "costs"); }
    matrix_optional(&mut p, "subject", &mut c.subject, 40);
    matrix_optional(&mut p, "technical", &mut c.technical, 1600);
    if c.pictures.len() > MAX_PICTURES {
        p.push(format!("at most {MAX_PICTURES} pictures (it has {})", c.pictures.len()));
    }
    let mut pictures = Vec::new();
    let mut bytes = 0usize;
    for (i, pic) in c.pictures.into_iter().take(MAX_PICTURES).enumerate() {
        if let Some(focus) = &pic.focus { focus.check(&mut p, &format!("picture {}", i + 1)); }
        let caption = clean(&pic.caption);
        field(&mut p, &format!("picture {}'s caption", i + 1), &caption, 3, 200, true, "say what it shows");
        let path = pic.path.trim().to_string();
        let ext = std::path::Path::new(&path).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
        if path.chars().any(char::is_control) {
            p.push(format!("picture {}: a path without control characters", i + 1));
            continue;
        }
        if !path.starts_with('/') {
            p.push(format!("picture {}: give an absolute path", i + 1));
            continue;
        }
        if !ext.as_deref().is_some_and(|e| PICTURE_EXT.contains(&e)) {
            p.push(format!("picture {}: png, jpg, gif, webp or svg only", i + 1));
            continue;
        }
        if copied { continue } // The same immutable pictures passed the file checks at post time.
        // Read as the image panel reads a file: a regular file, at most 8 MiB, and an image by
        // its content. Not a symlink: the picture is the file the agent names, nothing it points to.
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
            p.push(format!("picture {}: a file, not a symlink", i + 1));
            continue;
        }
        match crate::panel_apps::read_image(std::path::Path::new("/"), path.trim_start_matches('/')) {
            Ok((mime, data)) => {
                let pic = PictureIn { path, caption, focus: pic.focus, side: pic.side };
                // Too tall to read: left out, its place kept (the poster is told; `post`).
                match too_tall(mime, &data) {
                    Some(size) => pictures.push(CheckedPicture { pic, mime, data: Vec::new(), too_tall: Some(size) }),
                    None => {
                        bytes += data.len();
                        pictures.push(CheckedPicture { pic, mime, data, too_tall: None });
                    }
                }
            }
            Err(e) => {
                // A full-page screenshot is often also over the size limit: say what to post instead.
                let hint = if format!("{e:#}").starts_with("image is larger than") { "; a full-page screenshot? post a crop of one screen" } else { "" };
                p.push(format!("picture {}: {e:#}{hint}", i + 1))
            }
        }
    }
    if bytes > MAX_CARD_BYTES {
        p.push(format!("the pictures come to {} MiB; at most {} MiB in all", bytes >> 20, MAX_CARD_BYTES >> 20));
    }
    if !p.is_empty() {
        return Err(p);
    }
    Ok(Checked { title: c.title, repo, number: c.number, head_sha, summary, who_notices, pictures, tests, undo, after_merge, details,
        changes: c.changes, subject: c.subject, worked_example: c.worked_example, costs: c.costs, technical: c.technical })
}

/// MCP `post_pr` for session `caller`. Returns at once, without calling GitHub.
pub fn post(hub: &Hub, caller: SessionId, args: Value) -> anyhow::Result<Value> {
    let poster = crate::relay::who(hub, caller).context("calling session no longer exists")?;
    anyhow::ensure!(poster.kind != SessionKind::Shell, "only agent sessions post pull requests");
    let (extra, args) = crate::cards::enrichment(hub, caller, args)?;
    let new: NewPr = serde_json::from_value(args.clone()).map_err(|e| anyhow::anyhow!("{e}"))?;
    let c = check(new).map_err(|problems| anyhow::anyhow!(
        "Muster refused the card. Fix all of these and post it again:\n- {}", problems.join("\n- ")))?;
    let _claim = PrClaim::take(hub, &c.repo, c.number)?;
    let rewrite = crate::card_writer::prepare(hub, args)?;
    let route = agents::outgoing(hub.agents().prov(caller));
    let now = now_ms();
    let pictures_of = |post: u32| c.pictures.iter().enumerate().map(|(i, x)| Picture {
        focus: x.pic.focus.clone(), path: x.pic.path.clone(), caption: x.pic.caption.clone(), side: x.pic.side, too_tall: x.too_tall,
        file: if x.too_tall.is_some() { String::new() } else { format!("{post}/{i}.{}", ext_of(x.mime)) },
    }).collect::<Vec<_>>();
    let card = Pr {
        extra, id: 0, status: if rewrite.writing.is_some() { Status::Writing } else { Status::Waiting }, rewrite, created_at: now, updated_at: now, poster: poster.clone(), origin: route.origin.clone(),
        hop: route.hop, title: c.title.clone(), repo: c.repo.clone(), number: c.number, head_sha: c.head_sha.clone(), summary: c.summary.clone(),
        who_notices: c.who_notices.clone(), pictures: pictures_of(1), tests: c.tests.clone(), undo: c.undo.clone(),
        comparison_rows: c.changes.clone(), subject: c.subject.clone(), worked_example: c.worked_example.clone(),
        costs: c.costs.clone(), technical: c.technical.clone(),
        after_merge: c.after_merge.clone(), details: c.details.clone(), post: 1, later: None, github: None, verdict: None,
        read_error: None, refused: None, merge: None, merge_when_ready: None, auto_merge_stopped: None, changes: None,
        stale_told: false, withdrawn: None, closed: None, outbox: Vec::new(),
    };
    // The pictures go into the post's own directory before the card is stored (the store calls
    // `write` inside its transaction): a card never shows without them, and a failed copy leaves
    // the card it would have replaced as it was.
    let write = |stored: &Pr| store_pictures(hub, stored, &c);
    // Whether the caller may post over the open card is worked out before the store's lock is
    // taken (it looks up sessions and agents, whose locks are taken in the other order elsewhere),
    // then checked to be for the same card, post and poster inside the transaction.
    let allowed = hub.store().open_pr(&c.repo, c.number)?.map(|o| (o.id, o.post, o.poster.clone(), may_act(hub, &o.poster, &poster),o.rewrite));
    let stored = hub.store().post_pr(&card, MAX_OPEN_PER_POSTER, MAX_OPEN, |old| {
        if old.status == Status::Merging {
            return Err(PostRefusal::Merging(old.id));
        }
        let Some((id, post, who, may, _)) = &allowed else { return Err(PostRefusal::Changed) };
        if *id != old.id || *post != old.post || !crate::relay::same(who, &old.poster) {
            return Err(PostRefusal::Changed);
        }
        if !may {
            return Err(PostRefusal::Theirs(old.poster.label.clone(), old.id));
        }
        // Posted again: the new commit, words and pictures; what Muster read for the old one,
        // and what the human did with it, start over. Retire any outstanding result from the old post.
        let post = old.post + 1;
        let mut next = Pr { id: old.id, created_at: now, pictures: pictures_of(post), post, outbox: old.outbox.clone(), ..card.clone() };
        for n in &mut next.outbox { n.post.get_or_insert(old.post); }
        retire_old_results(&mut next);
        Ok(next)
    }, write).map_err(|e| anyhow::anyhow!("the card was not posted: {e:#}"))?;
    let (pr, replaced) = match stored {
        Ok(x) => x,
        Err(PostRefusal::Merging(n)) => anyhow::bail!(
            "the human is merging {} #{} right now (card P{n}); wait for the result message before posting it again", c.repo, c.number),
        Err(PostRefusal::Theirs(who, n)) => anyhow::bail!(
            "{who} posted {} #{} already (card P{n}); only the agent that posted a card posts it again (or, once that \
            session has ended, the session or agent that started it)", c.repo, c.number),
        Err(PostRefusal::PosterFull(n)) => anyhow::bail!(
            "you have {n} cards waiting (at most {MAX_OPEN_PER_POSTER}); withdraw some with withdraw_pr first"),
        Err(PostRefusal::Full(n)) => anyhow::bail!("{n} cards are waiting in Muster (at most {MAX_OPEN}); try again once some are merged"),
        Err(PostRefusal::Changed) => anyhow::bail!("{} #{}'s card changed while you posted; post it again", c.repo, c.number),
    };
    crate::unlisted::posted(hub);
    if let Some((id,post,_,_,r)) = allowed { crate::card_writer::take_back(hub,crate::card_writer::Kind::Pr,id,post,&r)?; }
    forget_old_pictures(hub, &pr);
    if pr.status == Status::Writing {
        hub.card_work.notify_one();
        // A repost removes the old version from any window already showing it.
        if replaced { hub.emit(crate::hub::ServerEvent::PrUpserted(json!({"id":pr.id,"updated_at":pr.updated_at,"status":"writing"}))); }
    } else {
        publish(hub, &pr);
        crate::blocked::card_landed(hub, crate::blocked::Posted::pr(&pr));
    }
    let to = match (pr.poster.agent_id, hub.agents().by_session(caller)) {
        (Some(_), Some(a)) => format!("you, the agent {}, by name: also after a restart or a fresh start", a.name),
        _ => match pr.poster.parent_id {
            Some(p) => format!("this session ({caller}); if it has ended by then, the session that started it ({p})"),
            None => format!("this session ({caller})"),
        },
    };
    let left_out = c.pictures.iter().enumerate().filter_map(|(i, x)| x.too_tall.map(|s| format!(
        "picture {} ({}): {} × {} px, too tall to read in the human's window (more than {MAX_TALL} times as tall as wide), \
        so it is left out of the card. Post again with a crop of one screen (a phone: about 390 × 844) or a few such crops.",
        i + 1, x.pic.path, s.width, s.height))).collect::<Vec<_>>();
    let mut out = json!({
        "card": format!("P{}", pr.id),
        "repo": pr.repo,
        "number": pr.number,
        "head_sha": pr.head_sha,
        "status": pr.status,
        "replaced": replaced,
        "result_goes_to": to,
        "note": format!("{} as card P{} in the human's PRs to merge tab. Nothing waits for it: carry on. Muster reads the \
            pull request from GitHub when the human opens the tab, and merges only commit {} with the human's click. You get a \
            message that starts \"Merge result for {} #{}\" (merged, or not and why), or \"Changes asked on\" with the human's \
            words. If you push new commits, the card goes stale and Merge is off: post it again with post_pr (new commit, new \
            pictures); withdraw_pr takes it back. If your conversation is cold and large by then, that message starts you             in a new conversation: it repeats after_merge and the card, so put there what you will need.",
            if replaced { "Posted again" } else { "Posted" }, pr.id, &pr.head_sha[..7], pr.repo, pr.number),
    });
    if pr.status == Status::Writing { out["note"] = json!(crate::card_writer::post_note(&format!("P{}", pr.id))); }
    if !left_out.is_empty() {
        out["note"] = json!(format!("{} {} of your pictures left out (see left_out): the human sees a line saying so in \
            its place.", out["note"].as_str().unwrap_or_default(), left_out.len()));
        out["left_out"] = json!(left_out);
    }
    Ok(out)
}

/// Write post `pr.post`'s pictures into its own directory (a later post never overwrites them).
/// On failure the directory goes again.
fn store_pictures(hub: &Hub, pr: &Pr, c: &Checked) -> anyhow::Result<()> {
    if c.pictures.is_empty() && pr.extra.videos.is_empty() {
        return Ok(());
    }
    let dir = hub.store().pr_dir(pr.id).join(pr.post.to_string());
    let written = (|| {
        crate::paths::ensure_private_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
        crate::cards::copy_videos(&dir, &pr.extra.videos)?;
        for (pic, x) in pr.pictures.iter().zip(&c.pictures).filter(|(p, _)| p.too_tall.is_none()) {
            let data = &x.data;
            let file = hub.store().pr_dir(pr.id).join(&pic.file);
            crate::paths::write_private(&file, data).with_context(|| format!("writing {}", file.display()))?;
        }
        anyhow::Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    written.context("Muster couldn't keep the pictures")
}

/// `me` may post `poster`'s card again or withdraw it: it is the poster, or the poster is gone (a
/// session that has ended, or a named agent that was removed) and `me` is what started it (the
/// session, or its named agent), which is where the poster's messages went.
fn may_act(hub: &Hub, poster: &Who, me: &Who) -> bool {
    if crate::relay::same(poster, me) {
        return true;
    }
    let gone = match poster.agent_id {
        Some(id) => crate::relay::agent_then(hub, id, poster.agent_created_at).is_none(),
        None => hub.session(poster.session_id).is_none_or(|s| s.state == AgentState::Exited),
    };
    gone && (poster.parent_id == Some(me.session_id)
        || (poster.parent_agent_id.is_some() && poster.parent_agent_id == me.agent_id
            && poster.parent_agent_created_at == me.agent_created_at))
}

/// The pictures of earlier posts of `pr` (best effort: they are only shown for the current post).
fn forget_old_pictures(hub: &Hub, pr: &Pr) {
    let Ok(entries) = std::fs::read_dir(hub.store().pr_dir(pr.id)) else { return };
    for e in entries.flatten() {
        let name = e.file_name();
        if name.to_str().and_then(|n| n.parse::<u32>().ok()).is_some_and(|n| n < pr.post)
            && e.file_type().is_ok_and(|t| t.is_dir())
        {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// MCP `withdraw_pr`: only the poster, only while its card is open (not while it is merged).
pub fn withdraw(hub: &Hub, caller: SessionId, repo: &str, number: u64, reason: &str) -> anyhow::Result<Value> {
    let me = crate::relay::who(hub, caller).context("calling session no longer exists")?;
    let reason = clean(reason);
    anyhow::ensure!((5..=500).contains(&reason.chars().count()), "reason: say in a few words why (5 to 500 characters)");
    let Some(open) = hub.store().open_pr(repo.trim(), number)? else {
        anyhow::ensure!(crate::blocked::gives_up(hub, &me, "post_pr", &format!("{}#{number}", repo.trim()))?,
            "no card for {} #{number} is open", repo.trim());
        return Ok(json!({"repo": repo.trim(), "number": number, "status": Status::Withdrawn}));
    };
    // Outside the store's lock, as in `post`; then checked to be the same card and poster.
    let may = may_act(hub, &open.poster, &me);
    let (pr, ()) = hub.store().update_pr(open.id, |p| {
        anyhow::ensure!(p.post == open.post && crate::relay::same(&p.poster, &open.poster),
            "the card for {} #{} changed meanwhile; try again", p.repo, p.number);
        anyhow::ensure!(may,
            "{} posted that card, not you: only its poster withdraws it (or, once that session has ended, what started it)", p.poster.label);
        anyhow::ensure!(p.status != Status::Merging, "the human is merging it right now; wait for the result message");
        anyhow::ensure!(OPEN_STATUSES.contains(&p.status), "card P{} is {} already", p.id, p.status.as_str());
        p.status = Status::Withdrawn;
        p.drop_auto_merge();
        p.withdrawn = Some(Ended { at: now_ms(), reason });
        Ok(())
    })?;
    crate::card_writer::take_back(hub,crate::card_writer::Kind::Pr,pr.id,pr.post,&pr.rewrite)?;
    crate::blocked::card_withdrawn(hub, crate::blocked::Posted::pr(&pr));
    // A withdrawn card is never shown again: its pictures go (posting and withdrawing again and
    // again can't fill the disk).
    let _ = std::fs::remove_dir_all(hub.store().pr_dir(pr.id));
    publish(hub, &pr);
    Ok(json!({"card": format!("P{}", pr.id), "repo": pr.repo, "number": pr.number, "status": pr.status}))
}

/// The MCP pull request tools, run as session `caller` (src/mcp/tools.rs checks the rate limit).
pub fn tool(hub: &Arc<Hub>, caller: SessionId, name: &str, args: Value) -> anyhow::Result<Value> {
    match name {
        "post_pr" => post(hub, caller, args),
        "withdraw_pr" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct P {
                repo: String,
                number: u64,
                reason: String,
            }
            let p: P = serde_json::from_value(args)?;
            withdraw(hub, caller, &p.repo, p.number, &p.reason)
        }
        _ => anyhow::bail!("unknown pull request tool {name}"),
    }
}

// ----- the window -----

/// Tell the human's windows that `pr` changed (`pr_upserted`, the card as `pr.get` returns it).
/// Devices don't get it (`rpc::forwarded`), as with questions.
pub fn publish(hub: &Hub, pr: &Pr) {
    if pr.rewrite.writing.is_some() { return }
    hub.emit(crate::hub::ServerEvent::PrUpserted(view(pr)));
}

/// A card as the window shows it: the record, with its number, without the words sent to the
/// poster (their delivery stays) and the names of all its checks.
pub fn view(pr: &Pr) -> Value {
    let mut v = serde_json::to_value(pr).unwrap_or(Value::Null);
    for (of, names) in [("/github/checks", "all"), ("/merge_when_ready", "seen"), ("/merge", "checks")] {
        if let Some(m) = v.pointer_mut(of).and_then(Value::as_object_mut) { m.remove(names); }
    }
    v["card"] = json!(format!("P{}", pr.id));
    if let Some(out) = v.get_mut("outbox").and_then(Value::as_array_mut) {
        for o in out {
            if let Some(m) = o.as_object_mut() { m.remove("text"); }
        }
    }
    v
}

/// `pr.list`: the open cards the tab shows (waiting, merging, stale; oldest first) and the newest
/// `DONE_LIMIT` merged or closed ones.
pub fn list(hub: &Hub) -> anyhow::Result<Value> {
    let open = hub.store().prs(&[Status::Waiting, Status::Merging, Status::Stale], MAX_OPEN)?;
    let done = hub.store().prs(&[Status::Merged, Status::Closed], DONE_LIMIT)?;
    let mut cards: Vec<_> = open.into_iter().chain(done).collect();
    let listed: std::collections::HashSet<_> = cards.iter().map(|p| p.id).collect();
    for id in hub.store().prs_with_failed_results()? {
        if !listed.contains(&id) && let Some(p) = hub.store().pr(id)? {
            cards.push(p);
        }
    }
    Ok(json!({"prs": cards.iter().map(view).collect::<Vec<_>>()}))
}

pub fn get(hub: &Hub, id: i64) -> anyhow::Result<Value> {
    let pr = hub.store().pr(id)?.with_context(|| format!("no pull request card P{id}"))?;
    anyhow::ensure!(pr.rewrite.writing.is_none(), "no pull request card P{id}");
    Ok(view(&pr))
}

/// `pr.picture`: picture `index` (from 0) of post `post` of card `id` (the one the window shows),
/// as a data URI, from Muster's own copy.
pub fn picture(hub: &Hub, id: i64, post: u32, index: usize) -> anyhow::Result<Value> {
    use base64::Engine;
    let pr = hub.store().pr(id)?.with_context(|| format!("no pull request card P{id}"))?;
    anyhow::ensure!(pr.rewrite.writing.is_none(), "no pull request card P{id}");
    anyhow::ensure!(pr.post == post, "card P{id} was posted again since: look at it again");
    let p = pr.pictures.get(index).with_context(|| format!("card P{id} has no picture {}", index + 1))?;
    // Too tall to read: never sent, whether post_pr left it out or the card was stored before that
    // rule (its copy is measured here).
    let tall = |size: Size| json!({"too_tall": size, "caption": p.caption});
    if let Some(size) = p.too_tall {
        return Ok(tall(size));
    }
    let (mime, bytes) = crate::panel_apps::read_image(&hub.store().pr_dir(id), &p.file)?;
    if let Some(size) = too_tall(mime, &bytes) {
        return Ok(tall(size));
    }
    Ok(json!({
        "src": format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(&bytes)),
        "caption": p.caption,
    }))
}

/// The `gh` the daemon runs: `gh` on its PATH (`MUSTER_TEST_GH` in a debug build's tests).
pub fn gh(hub: &Hub) -> Arc<Gh> {
    let mut program: std::ffi::OsString = "gh".into();
    if cfg!(debug_assertions)
        && let Ok(g) = std::env::var("MUSTER_TEST_GH")
        && !g.is_empty()
    {
        program = g.into();
    }
    let cwd = hub.store().prs_root();
    let _ = crate::paths::ensure_private_dir(&cwd);
    Arc::new(Gh::new(program, cwd))
}

/// Read card `repo` #`number` from GitHub. The read's time (`at`, kept with what it found or
/// with its error) is when it started, so a slow read never overwrites one that started later.
async fn read_gh(gh: &Arc<Gh>, repo: &str, number: u64) -> Result<Read, ReadError> {
    let (gh, repo, at) = (gh.clone(), repo.to_string(), now_ms());
    match tokio::task::spawn_blocking(move || gh.view(&repo, number)).await {
        Ok(Ok(v)) => Ok(read_view(&v, at)),
        Ok(Err(e)) => Err(ReadError { at, text: gh_words(&e) }),
        Err(e) => Err(ReadError { at, text: format!("the GitHub read stopped: {e}") }),
    }
}

/// GitHub reads under way, by hub and card: a card is read by one refresh at a time, whichever
/// window asked, and at most `PARALLEL_READS` cards at once in all.
fn reading() -> &'static std::sync::Mutex<std::collections::HashSet<(usize, i64)>> {
    static READING: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<(usize, i64)>>> = std::sync::OnceLock::new();
    READING.get_or_init(Default::default)
}

/// Card `id` is being read: no other read of it starts until this is dropped.
struct Reading((usize, i64));

impl Reading {
    /// `None`: a read of it is under way.
    fn claim(hub: &Arc<Hub>, id: i64) -> Option<Self> {
        let key = (Arc::as_ptr(hub) as usize, id);
        let free = reading().lock().unwrap_or_else(|e| e.into_inner()).insert(key);
        // Made only when it is free: dropping one takes the lock, and ends the other read's claim.
        free.then(|| Self(key))
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        reading().lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
    }
}

fn read_gate() -> Arc<tokio::sync::Semaphore> {
    static GATE: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    GATE.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(PARALLEL_READS))).clone()
}

/// Who wants GitHub read again (`refresh`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refresh {
    /// A window, on its timer.
    Routine,
    /// `force`: a window that opened the card, or any other client.
    Forced,
    /// `again`: the human clicked Check again in Muster's window, on a card it showed set to merge
    /// by this decision. If that still stands when the read is recorded, and every check has passed,
    /// the card merges on this read. Otherwise, and for more than one card, as `Forced`.
    CheckAgain(Decision),
}

/// `pr.refresh`: read card `id`'s pull request again (None: every waiting, stale or changes-asked
/// card), when its last read is older than `REFRESH_MS` (`FORCED_REFRESH_MS` unless it is `Routine`)
/// and no read of it is under way. Returns what `get` or `list` returns.
pub async fn refresh(hub: &Arc<Hub>, gh: Arc<Gh>, id: Option<i64>, why: Refresh) -> anyhow::Result<Value> {
    let cards = match id {
        Some(id) => vec![hub.store().pr(id)?.with_context(|| format!("no pull request card P{id}"))?],
        None => hub.store().prs(&[Status::Waiting, Status::Stale, Status::ChangesAsked], MAX_OPEN)?,
    };
    let now = now_ms();
    let gap = if why == Refresh::Routine { REFRESH_MS } else { FORCED_REFRESH_MS };
    let asked = match why {
        Refresh::CheckAgain(d) if id.is_some() => Some(d),
        _ => None,
    };
    let mut tasks = Vec::new();
    for p in cards {
        // Check again between the two reads that have to pass: it merges now, however fresh the first is.
        let passed = asked.as_ref().is_some_and(|d| p.merge_when_ready.as_ref().is_some_and(|a| a.passed.is_some() && d.is(a)));
        let gap = if passed { 0 } else { gap };
        let last = p.github.as_ref().map_or(0, |r| r.at).max(p.read_error.as_ref().map_or(0, |e| e.at));
        if matches!(p.status, Status::Waiting | Status::Stale | Status::ChangesAsked)
            && (last > now || now - last >= gap)
            && let Some(busy) = Reading::claim(hub, p.id)
        {
            tasks.push(read_card(hub, &gh, &p, busy, asked.clone()));
        }
    }
    match id {
        // Check again: this card's read, waited for.
        Some(id) => {
            for t in tasks {
                let _ = t.await;
            }
            get(hub, id)
        }
        // Every card: the reads go on, their results come as `pr_upserted`.
        None => {
            prune_done_pictures(hub);
            list(hub)
        }
    }
}

/// Read card `p` from GitHub and record it, in a task of its own, so a window that goes away
/// doesn't leave a read half recorded. `asked`: the decision the human clicked Check again on.
fn read_card(hub: &Arc<Hub>, gh: &Arc<Gh>, p: &Pr, busy: Reading, asked: Option<Decision>) -> tokio::task::JoinHandle<()> {
    let (hub, gh, id, post, repo, number) = (hub.clone(), gh.clone(), p.id, p.post, p.repo.clone(), p.number);
    tokio::spawn(async move {
        let gate = read_gate();
        let r = {
            let _slot = gate.acquire().await;
            read_gh(&gh, &repo, number).await
        };
        let armed = apply_read(&hub, &gh, id, post, r, asked).await.unwrap_or_else(|e| {
            tracing::warn!(card = id, "recording a GitHub read: {e:#}");
            false
        });
        drop(busy);
        // The watcher works out when to read it next (src/prs/auto_merge.rs).
        if armed { hub.armed_prs.notify_one(); }
    })
}

/// The pictures of merged and closed cards past the newest `DONE_LIMIT` (no window shows them).
fn prune_done_pictures(hub: &Hub) {
    let Ok(done) = hub.store().prs(&[Status::Merged, Status::Closed], 100_000) else { return };
    for p in done.iter().take(done.len().saturating_sub(DONE_LIMIT)) {
        let _ = std::fs::remove_dir_all(hub.store().pr_dir(p.id));
    }
}

/// What read `r` changes on card `p`, which waits, is stale or had changes asked: the rules, and what
/// it says about the card (merged by this card's click, merged or closed elsewhere, new commits,
/// which the poster is told of once). The same after a restart. Returns whether the card is Merging
/// now, for the caller to start that merge (`auto_merge::settle`).
fn record(p: &mut Pr, r: Result<Read, ReadError>, asked: Option<&Decision>) -> bool {
    match r {
        Err(e) => {
            p.read_error = Some(e);
            auto_merge::unread(p);
        }
        Ok(read) => {
            let v = verdict(&read, &p.head_sha);
            // A merge of exactly the commit this card's click sent to GitHub, whose result
            // Muster never read back (gh timed out, the read failed, a restart): that click's.
            let ours = p.merge.as_ref().is_some_and(|m| m.sent_at.is_some() && m.sha == read.head_sha && m.commit.is_none())
                && p.refused.as_ref().is_none_or(|f| f.unknown);
            if read.state == "MERGED" && ours && p.status != Status::ChangesAsked {
                let commit = read.merge_commit.clone();
                p.read_error = None;
                p.github = Some(read);
                p.verdict = Some(v);
                merged(p, commit);
            } else if read.state == "MERGED" || read.state == "CLOSED" {
                p.status = Status::Closed;
                p.closed = Some(Ended { at: read.at, reason: if read.state == "MERGED" {
                    "merged on GitHub, not from this card".into()
                } else {
                    "closed on GitHub".into()
                } });
                p.read_error = None;
                p.github = Some(read);
                p.verdict = Some(v);
            } else if p.status == Status::ChangesAsked {
                // Still open: it waits for its poster to post it again (kept, so the next
                // read waits its turn).
                p.read_error = None;
                p.github = Some(read);
            } else {
                p.read_error = None;
                let moved = !read.head_sha.is_empty() && read.head_sha != p.head_sha;
                if moved {
                    p.status = Status::Stale;
                    if !p.stale_told {
                        p.stale_told = true;
                        push(p, NoteKind::Stale, "muster", stale_text(p, &read.head_sha));
                    }
                } else if p.status == Status::Stale {
                    p.status = Status::Waiting;
                }
                // A refused merge stays shown until a later read passes.
                if v.ok && p.refused.as_ref().is_some_and(|f| f.at < read.at) {
                    p.refused = None;
                }
                p.github = Some(read);
                p.verdict = Some(v);
            }
            return auto_merge::settle(p, asked);
        }
    }
    false
}

/// Record read `r` of card `id` as it was posted at `post` (`record`). Dropped when it is of an
/// earlier post, or older than what the card holds (a merge does its own reads). Only while the
/// card waits or is stale; a card the human asked changes on is only closed by it.
/// A card set to merge when its checks complete starts its merge here, or stops waiting for them
/// (`auto_merge::settle`; `asked`: the decision the human clicked Check again on, if that is what
/// the read is for). Returns whether it still waits for them.
async fn apply_read(hub: &Arc<Hub>, gh: &Arc<Gh>, id: i64, post: u32, r: Result<Read, ReadError>, asked: Option<Decision>)
    -> anyhow::Result<bool> {
    let (pr, (notes, go)) = hub.store().update_pr(id, |p| {
        if p.post != post || !matches!(p.status, Status::Waiting | Status::Stale | Status::ChangesAsked) {
            return Ok((false, false));
        }
        let at = match &r { Ok(read) => read.at, Err(e) => e.at };
        let newest = p.github.as_ref().map_or(0, |g| g.at).max(p.read_error.as_ref().map_or(0, |e| e.at))
            .max(p.refused.as_ref().map_or(0, |f| f.at));
        // (A newest time ahead of the clock, after the clock was set back, never blocks a read.)
        if at <= newest && newest <= now_ms() {
            return Ok((false, false));
        }
        let before = p.outbox.len();
        let go = record(p, r, asked.as_ref());
        Ok((p.outbox.len() > before, go))
    })?;
    publish(hub, &pr);
    if_ended(hub, &pr);
    if go {
        tracing::info!(card = id, "its checks passed: merging it as the human asked");
        start_merge(hub, gh.clone(), id);
    }
    if notes {
        send_notes(hub, id).await;
    }
    Ok(pr.merge_when_ready.is_some())
}

/// Call after anything GitHub said settled `p`: a pull request that was merged or closed is no
/// longer an unlisted one (src/unlisted.rs).
fn if_ended(hub: &Hub, p: &Pr) {
    if matches!(p.status, Status::Merged | Status::Closed) {
        crate::unlisted::ended(hub, &p.repo, p.number);
    }
}

fn push(p: &mut Pr, kind: NoteKind, from: &str, text: String) {
    // Numbered, so two notes with the same words are never taken for one after a restart.
    let text = format!("{text}\n(Muster's note {} on card P{}.)", p.outbox.len() + 1, p.id);
    // A result of the human's click (merged, refused, changes asked) is the human's own (no route:
    // origin human, hop 0); a stale notice, which no click caused, carries the poster's own
    // provenance from when it posted.
    let route = (kind == NoteKind::Stale).then_some(crate::agents::Prov { origin: p.origin, hop: p.hop, msg_id: None });
    p.outbox.push(Note { kind, post: Some(p.post), at: now_ms(), from: from.into(), text, delivery: Delivery::pending(None), to: Some(p.poster.clone()), route });
    retire_old_results(p);
}

/// Keep immutable outbox indices for admission receipts and restart recovery. Only the
/// last result for this post can still need sending. Older records predate the post field.
pub(crate) fn current_result(p: &Pr) -> Option<usize> {
    p.outbox.iter().rposition(|n| n.kind != NoteKind::Stale
        && n.post.map_or(p.post == 1 || n.at >= p.created_at, |post| post == p.post))
}

pub(crate) fn retire_old_results(p: &mut Pr) {
    let current = current_result(p);
    for (i, n) in p.outbox.iter_mut().enumerate() {
        if n.kind != NoteKind::Stale && Some(i) != current
            && !matches!(n.delivery.status, DeliveryStatus::Delivered | DeliveryStatus::NotNeeded)
        {
            n.delivery = crate::relay::outcome(DeliveryStatus::NotNeeded, "superseded by a newer result or post".into());
        }
    }
}

fn short(sha: &str) -> &str { &sha[..sha.len().min(7)] }

fn local_time(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .map(|t| t.to_zoned(jiff::tz::TimeZone::system()).strftime("%-d %b %H:%M").to_string())
        .unwrap_or_else(|_| ms.to_string())
}

/// The card, as the end of every message to the poster: enough for a poster with a new
/// conversation to know which one it was.
fn card_lines(p: &Pr) -> String {
    format!("Card P{}, posted {} by {} for commit {}. What it changes: {}\nAfter the merge, it said: {}\n",
        p.id, local_time(p.created_at), p.poster.label, p.head_sha, p.summary, p.after_merge)
}

fn stale_text(p: &Pr, newest: &str) -> String {
    format!("Changed since you posted it: {} #{} has commits you didn't post (GitHub's newest is {}; the card is for {}). \
        Merge is off for it, so nothing is merged. Post it again with post_pr (the new head_sha, new pictures), or withdraw_pr \
        if it isn't meant to be merged.\n\n{}", p.repo, p.number, short(newest), short(&p.head_sha), card_lines(p))
}

/// How the human started `p`'s merge, for its poster.
fn clicked(p: &Pr, now: i64) -> String {
    let at = local_time(p.merge.as_ref().map_or(now, |m| m.at));
    match p.merge.as_ref().and_then(|m| m.armed_at) {
        Some(armed) => format!("The human clicked \"Merge when checks complete\" in Muster's PRs to merge tab ({}), and Muster \
            started the merge once every check had passed ({at})", local_time(armed)),
        None => format!("The human clicked Merge in Muster's PRs to merge tab ({at})"),
    }
}

/// Mark `p` merged by its click, as commit `commit`, and tell its poster.
fn merged(p: &mut Pr, commit: Option<String>) {
    let at = now_ms();
    p.status = Status::Merged;
    p.refused = None;
    let m = p.merge.get_or_insert(MergeTry { at, sha: p.head_sha.clone(), post: p.post, base: String::new(), sent_at: Some(at),
        done_at: None, commit: None, armed_at: None, checks: BTreeSet::new() });
    m.done_at = Some(at);
    m.commit = commit.clone();
    let base = p.github.as_ref().map(|r| r.base.clone()).filter(|b| !b.is_empty()).unwrap_or_else(|| "the base branch".into());
    let clicked = clicked(p, at);
    let text = format!("Merge result for {} #{}: merged.\n{clicked}. \
        Muster merged commit {} into {base} as a merge commit{}; Muster didn't delete the branch (GitHub does if the repo is set \
        to delete merged branches). Do what comes after the merge now: \"{}\"\n\n{}",
        p.repo, p.number, p.head_sha, commit.map(|c| format!(" {c}")).unwrap_or_default(), p.after_merge, card_lines(p));
    push(p, NoteKind::Merged, "muster", text);
}

/// GitHub's address for the read is `repo` #`number` (names ignore case): a renamed or moved repo
/// gets a card of its own, posted again under its new name.
fn same_pr(url: &str, repo: &str, number: u64) -> bool {
    url.eq_ignore_ascii_case(&format!("https://github.com/{repo}/pull/{number}"))
}

/// gh's words as the poster gets them: the first line, without gh's suggestions of other flags
/// (`--admin`, `--auto`: never used for a card). The card keeps them whole for the human.
fn said_to_poster(said: &str) -> String {
    let first = said.lines().map(str::trim).find(|l| !l.is_empty() && !l.contains("--admin") && !l.contains("--auto")).unwrap_or("");
    clip(first, 300)
}

/// How a merge the human started ended without merging.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    /// It didn't merge: Muster refused before the write, or GitHub refused it.
    Refused,
    /// Muster asked GitHub to merge but couldn't confirm the result: it may still merge.
    Unknown,
}

/// Mark `p`'s merge as not merged (`ending`) for `reason`, settle its status from `read` (when
/// there is one), and tell its poster.
fn refused(p: &mut Pr, ending: Ending, reason: String, github_said: Option<String>, read: Option<Read>) {
    let at = now_ms();
    if let Some(m) = p.merge.as_mut() {
        m.done_at = Some(at);
        // Settled: it didn't merge, so a merge found later is someone else's.
        if ending == Ending::Refused { m.sent_at = None; }
    }
    p.status = Status::Waiting;
    if let Some(r) = read {
        let v = verdict(&r, &p.head_sha);
        if (r.state == "MERGED" || r.state == "CLOSED") && ending == Ending::Refused {
            p.status = Status::Closed;
            p.closed = Some(Ended { at, reason: if r.state == "MERGED" { "merged on GitHub, not from this card".into() } else { "closed on GitHub".into() } });
        } else if !r.head_sha.is_empty() && r.head_sha != p.head_sha {
            p.status = Status::Stale;
            // This message says so: no second one.
            p.stale_told = true;
        }
        p.github = Some(r);
        p.verdict = Some(v);
    }
    let said = github_said.as_deref().map(said_to_poster).filter(|s| !s.is_empty())
        .map(|s| format!(" GitHub said: \"{s}\"")).unwrap_or_default();
    let clicked = clicked(p, at);
    let text = match ending {
        Ending::Refused => format!("Merge result for {} #{}: not merged: {reason}.\n{clicked}.{said} Nothing was \
            merged. Don't merge it yourself: only the human's click in Muster merges. Once it is \
            fixed, post the card again with post_pr (the same repo and number replace it).\n\n{}",
            p.repo, p.number, card_lines(p)),
        Ending::Unknown => format!("Merge result for {} #{}: not known yet: {reason}.\n{clicked}. \
            Muster asked GitHub to merge commit {}, but couldn't confirm the result.{said} It may still be \
            merged. Don't push to its branch or merge it yourself. Muster reads it again when the human opens the tab or clicks \
            Check again; if it merged you get \"Merge result for {} #{}: merged\".\n\n{}",
            p.repo, p.number, p.head_sha, p.repo, p.number, card_lines(p)),
    };
    p.refused = Some(Refusal { at, reason, github_said, unknown: ending == Ending::Unknown, not_told: false });
    push(p, NoteKind::Refused, "muster", text);
}

/// Refusal for `pr.merge` and the other card actions from anywhere but a click in the window.
pub const MERGE_BY_CLICK: &str = "only a click in Muster's window merges a pull request, asks for changes or sets one aside: \
    open the PRs to merge tab there";

/// A click is about the card as the human saw it: still waiting, at post `post` for commit `sha`
/// into branch `base`.
fn as_seen(p: &Pr, sha: &str, base: &str, post: u32) -> anyhow::Result<()> {
    match p.status {
        Status::Waiting => {}
        Status::Merging => anyhow::bail!("{} #{} is being merged already", p.repo, p.number),
        Status::Merged => anyhow::bail!("{} #{} was merged already", p.repo, p.number),
        Status::Stale => anyhow::bail!("{} #{} has new commits since it was posted: Merge is off until it is posted again",
            p.repo, p.number),
        Status::ChangesAsked => anyhow::bail!("you asked for changes on {} #{}: it comes back when it is posted again",
            p.repo, p.number),
        Status::Writing | Status::Rejected | Status::Withdrawn | Status::Closed =>
            anyhow::bail!("{} #{} is no longer waiting ({})", p.repo, p.number, p.status.as_str()),
    }
    anyhow::ensure!(p.post == post && p.head_sha == sha,
        "the card for {} #{} changed since you looked (it was posted again): look at it again", p.repo, p.number);
    let seen = p.github.as_ref().map(|r| r.base.as_str()).unwrap_or("");
    anyhow::ensure!(!seen.is_empty() && seen == base,
        "the card for {} #{} changed since you looked (GitHub's base branch is {:?} now): look at it again", p.repo, p.number, seen);
    Ok(())
}

/// `pr.merge` (only a click in Muster's window gets here: `rpc::pr_from_window`): merge card `id`,
/// which the human saw at post `post` for commit `sha` into branch `base`. Claimed in one
/// transaction (a second click, or another window, is refused); returns the card, merging, at
/// once. The merge itself runs in its own task (a window that goes away can't stop it halfway),
/// and its result comes as `pr_upserted`.
pub fn merge(hub: &Arc<Hub>, gh: Arc<Gh>, id: i64, sha: &str, base: &str, post: u32) -> anyhow::Result<Value> {
    let sha = sha.trim().to_ascii_lowercase();
    let (pr, ()) = hub.store().update_pr(id, |p| {
        as_seen(p, &sha, base, post)?;
        p.drop_auto_merge();
        p.status = Status::Merging;
        p.merge = Some(MergeTry { at: now_ms(), sha: sha.clone(), post, base: base.to_string(), sent_at: None, done_at: None,
            commit: None, armed_at: None, checks: BTreeSet::new() });
        Ok(())
    })?;
    publish(hub, &pr);
    start_merge(hub, gh, id);
    Ok(view(&pr))
}

/// Run the merge card `id` was claimed for (status Merging), in its own task.
fn start_merge(hub: &Arc<Hub>, gh: Arc<Gh>, id: i64) {
    let h = hub.clone();
    tokio::spawn(async move {
        let h2 = h.clone();
        let done = tokio::spawn(async move { run_merge(&h2, &gh, id).await }).await;
        let why = match done {
            Ok(Ok(_)) => return,
            Ok(Err(e)) => format!("{e:#}"),
            Err(e) => format!("the merge stopped: {e}"),
        };
        // Never left in Merging (an error, or the task itself failed): back to waiting, with why.
        // Had gh been started, the result is unknown, and the next read finds out.
        let ended = h.store().update_pr(id, |p| {
            if p.status != Status::Merging { return Ok(false) }
            let ending = if p.merge.as_ref().is_some_and(|m| m.sent_at.is_some()) { Ending::Unknown } else { Ending::Refused };
            refused(p, ending, format!("Muster couldn't finish it ({why})"), None, None);
            Ok(true)
        });
        match ended {
            Ok((pr, notes)) => {
                publish(&h, &pr);
                if notes { send_notes(&h, id).await; }
            }
            Err(e) => tracing::warn!(card = id, "recording a merge that stopped: {e:#}"),
        }
    });
}

/// Hold the key, not a lock, for the lifetime of a post or lead merge. A human merge
/// already has an open card, which excludes a lead merge until its result is recorded.
struct PrClaim<'a>(&'a Hub, (String, u64));

impl<'a> PrClaim<'a> {
    fn take(hub: &'a Hub, repo: &str, number: u64) -> anyhow::Result<Self> {
        let key = (repo.to_ascii_lowercase(), number);
        anyhow::ensure!(hub.pr_claims.lock().insert(key.clone()), "a merge or card post for {repo} #{number} is already in progress");
        Ok(Self(hub, key))
    }
}

impl Drop for PrClaim<'_> {
    fn drop(&mut self) { self.0.pr_claims.lock().remove(&self.1); }
}

enum MergeOutcome {
    Merged(Read),
    Failed(Ending, String, Option<String>, Option<Read>),
    /// Only for an `AutoMerge`: GitHub was not asked to merge, because this read, the last one before
    /// that, no longer shows what the decision to merge rested on (or that decision is too old).
    Changed(Result<Read, ReadError>),
}

/// A merge Muster starts by itself once the checks have passed: what that rested on.
struct AutoMerge {
    armed_at: i64,
    checks: BTreeSet<String>,
}

/// Both paths share every GitHub check, the sole write and result verification. The
/// caller must claim the PR before entry and confirm its authority at the write boundary.
/// `auto`: no click started it just now, so it also ends (`Changed`) unless GitHub still lists
/// exactly the checks that had passed, all passed, and the human's decision still holds.
async fn checked_merge(gh: &Arc<Gh>, repo: &str, number: u64, sha: &str, base: &str, auto: Option<AutoMerge>,
    before_write: impl FnOnce(Read, Verdict) -> anyhow::Result<()> + Send + 'static) -> anyhow::Result<MergeOutcome> {
    use MergeOutcome::{Changed, Merged, Failed};
    let armed_at = auto.as_ref().map(|a| a.armed_at);
    let expired = move || armed_at.is_some_and(|at| auto_merge::expired(at, now_ms()));
    let read = match read_gh(gh, repo, number).await {
        Err(e) if auto.is_some() => return Ok(Changed(Err(e))),
        Err(e) => return Ok(Failed(Ending::Refused, "Muster couldn't read the pull request on GitHub".into(), Some(e.text), None)),
        Ok(read) => read,
    };
    let v = verdict(&read, sha);
    if let Some(a) = &auto
        && (expired() || !v.ok || read.checks.all != a.checks || read.base != base || !same_pr(&read.url, repo, number))
    {
        return Ok(Changed(Ok(read)));
    }
    let blocked = if let Some(reason) = v.reason.clone() {
        Some((reason, None))
    } else if !same_pr(&read.url, repo, number) {
        Some((format!("GitHub knows it by another name now ({}); post the card again with that name", read.url), None))
    } else if read.base != base {
        Some((format!("its base branch changed to {} since you looked (you saw {})", read.base, base), None))
    } else {
        // 2. A pull request that merges through a merge queue: gh would queue it or turn on
        // auto-merge (GitHub then merges it later, its own way), not merge it now.
        let (g, target) = (gh.clone(), repo.to_string());
        let unread = "Muster couldn't check on GitHub whether it merges through a merge queue".to_string();
        match tokio::task::spawn_blocking(move || g.queue(&target, number)).await {
            Ok(Ok(q)) => {
                let reason = if q.is_merge_queue_enabled || q.is_in_merge_queue {
                    Some("it merges through a merge queue on GitHub, which Muster doesn't use: merge it there")
                } else if q.state != "OPEN" { Some("the pull request is no longer open") }
                else if q.is_draft { Some("the pull request is now a draft") }
                else if q.head_ref_oid != sha { Some("the head commit changed during the queue check") }
                else if q.base_ref_name != base { Some("the base branch changed during the queue check") }
                else if !same_pr(&q.url, repo, number) { Some("the PR URL changed during the queue check") }
                else { None };
                reason.map(|r| (r.to_string(), None))
            }
            Ok(Err(e)) => Some((unread, Some(gh_words(&e)))),
            Err(e) => Some((unread, Some(e.to_string()))),
        }
    };
    if let Some((reason, said)) = blocked {
        return Ok(Failed(Ending::Refused, reason, said, Some(read)));
    }
    // 3. Recheck authority inside the blocking worker, after any wait for a thread.
    let (g, target, s) = (gh.clone(), repo.to_string(), sha.to_string());
    let out = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        if expired() { return Ok(Err(read)) }
        before_write(read, v)?;
        Ok(Ok(g.merge(&target, number, &s)))
    }).await.unwrap_or_else(|e| Ok(Ok(Err((GhError::Other(format!("the merge call stopped: {e}")), true)))))?;
    let out = match out {
        Ok(out) => out,
        Err(read) => return Ok(Changed(Ok(read))),
    };
    // 4. Read it back (GitHub may take a moment to show it merged).
    let mut back = read_gh(gh, repo, number).await;
    for _ in 1..RESULT_READS {
        if matches!(out, Err((_, false))) || matches!(&back, Ok(r) if r.state == "MERGED" && r.head_sha == sha) { break }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        back = read_gh(gh, repo, number).await;
    }
    Ok(match back {
        Ok(r) if r.state == "MERGED" && r.head_sha == sha => Merged(r),
        Ok(r) => match out {
            Err((e, false)) => {
                let reason = match verdict(&r, sha).reason {
                    Some(why) if r.state != "MERGED" => why,
                    _ => "GitHub refused the merge".to_string(),
                };
                Failed(Ending::Refused, reason, Some(gh_words(&e)), Some(r))
            }
            other => {
                let said = other.err().map(|(e, _)| gh_words(&e));
                let reason = if r.state == "MERGED" { "GitHub reports a different merged head" }
                    else if said.is_some() { "gh did not confirm the outcome. Inspect GitHub before retrying" }
                    else { "GitHub accepted the merge but hasn't merged it (it may have queued it or turned on auto-merge)" };
                Failed(Ending::Unknown, reason.into(), said, Some(r))
            }
        },
        Err(e) => {
            let said = Some(out.err().map(|(o, _)| gh_words(&o)).unwrap_or(e.text));
            Failed(Ending::Unknown, "Muster couldn't read the result back from GitHub; Check again shows whether it merged".into(), said, None)
        }
    })
}

/// The merge itself: read, check (the four rules, the base the human saw, no merge queue), `gh
/// pr merge`, read back. The card is Merging throughout.
async fn run_merge(hub: &Arc<Hub>, gh: &Arc<Gh>, id: i64) -> anyhow::Result<Pr> {
    let pr = hub.store().pr(id)?.context("the card is gone")?;
    let tried = pr.merge.clone().context("the card has no merge under way")?;
    let sha = tried.sha.clone();
    let owner = hub.clone();
    let auto = tried.armed_at.map(|armed_at| AutoMerge { armed_at, checks: tried.checks });
    let outcome = checked_merge(gh, &pr.repo, pr.number, &sha, &tried.base, auto, move |read, v| {
        let (stored, ()) = owner.store().update_pr(id, |p| {
            anyhow::ensure!(p.status == Status::Merging, "the card is no longer being merged");
            p.github = Some(read);
            p.verdict = Some(v);
            if let Some(m) = p.merge.as_mut() { m.sent_at = Some(now_ms()); }
            Ok(())
        })?;
        publish(&owner, &stored);
        Ok(())
    }).await?;
    let (pr, ()) = hub.store().update_pr(id, |p| {
        if p.status == Status::Merging {
            match outcome {
                MergeOutcome::Merged(r) => {
                    let commit = r.merge_commit.clone();
                    p.github = Some(r);
                    merged(p, commit);
                }
                MergeOutcome::Failed(ending, reason, said, read) => refused(p, ending, reason, said, read),
                MergeOutcome::Changed(r) => { auto_merge::resume(p, &r); }
            }
        }
        Ok(())
    })?;
    publish(hub, &pr);
    if_ended(hub, &pr);
    if pr.merge_when_ready.is_some() { hub.armed_prs.notify_one(); }
    send_notes(hub, id).await;
    Ok(hub.store().pr(id)?.unwrap_or(pr))
}

/// `pr.ask_changes`: the human's words go to the poster; the card leaves the list until it is
/// posted again.
pub async fn ask_changes(hub: &Arc<Hub>, id: i64, post: u32, words: &str) -> anyhow::Result<Value> {
    let words = clean(words);
    anyhow::ensure!(!words.is_empty() && words.chars().count() <= 4000, "say what to change (1 to 4000 characters)");
    let (pr, ()) = hub.store().update_pr(id, |p| {
        anyhow::ensure!(p.post == post, "{} #{} was posted again since you looked: look at it again", p.repo, p.number);
        anyhow::ensure!(matches!(p.status, Status::Waiting | Status::Stale),
            "{} #{} is {}: changes are asked of a waiting card", p.repo, p.number, p.status.as_str());
        let at = now_ms();
        p.status = Status::ChangesAsked;
        p.drop_auto_merge();
        p.changes = Some(Changes { at, words: words.clone() });
        let text = format!("Changes asked on {} #{}: the human's words, from Muster's PRs to merge tab ({}): \"{words}\"\n\
            The card left the list and nothing was merged. Once it is changed and pushed, post it again with post_pr (the new \
            head_sha, new pictures).\n\n{}", p.repo, p.number, local_time(at), card_lines(p));
        push(p, NoteKind::ChangesAsked, "human", text);
        Ok(())
    })?;
    publish(hub, &pr);
    let h = hub.clone();
    tokio::spawn(async move { send_notes(&h, id).await });
    Ok(view(&pr))
}

/// `pr.later`: set a waiting card aside ("Not now": it moves down the list), or back.
pub fn later(hub: &Hub, id: i64, post: u32, on: bool) -> anyhow::Result<Value> {
    let (pr, ()) = hub.store().update_pr(id, |p| {
        anyhow::ensure!(p.post == post, "{} #{} was posted again since you looked: look at it again", p.repo, p.number);
        anyhow::ensure!(matches!(p.status, Status::Waiting | Status::Stale), "{} #{} is {}", p.repo, p.number, p.status.as_str());
        auto_merge::ensure_off(p)?;
        p.later = on.then(now_ms);
        Ok(())
    })?;
    publish(hub, &pr);
    Ok(view(&pr))
}

// ----- messages to the poster -----

/// The prefix of note `index`'s first line in a session that isn't a named agent.
pub(crate) fn note_prefix(id: i64, index: usize) -> String {
    format!("[muster pull request P{id} note {index} from ")
}

fn note_envelope(id: i64, index: usize, from: &str, origin: Origin, hop: u32) -> String {
    let from: String = from.chars()
        .map(|c| if c.is_whitespace() || c == ']' || c == '[' || c.is_control() { '_' } else { c })
        .collect();
    format!("{}{from} origin={} hop={hop}]", note_prefix(id, index), origin.as_str())
}

/// The provenance note `n` travels with (`push`; a note from before `route` was kept: the card's).
fn note_prov(pr: &Pr, n: &Note) -> Option<crate::agents::Prov> {
    n.route.or_else(|| (n.kind == NoteKind::Stale && n.to.is_none())
        .then_some(crate::agents::Prov { origin: pr.origin, hop: pr.hop, msg_id: None }))
}

/// Who note `n` is for.
fn note_to<'a>(pr: &'a Pr, n: &'a Note) -> &'a Who {
    n.to.as_ref().unwrap_or(&pr.poster)
}

/// Note `n`'s words for whoever gets them (`note`: why that is the poster's lead).
fn note_text(pr: &Pr, n: &Note, note: Option<&str>) -> String {
    let t = match note {
        Some(why) => format!("{why}. The pull request below was posted by {}, not you.\n{}", note_to(pr, n).label, n.text),
        None => n.text.clone(),
    };
    plain(&t)
}

/// Save the cold-answer rule's decision (src/relay.rs `FreshRule`) with note `index` of card `id`
/// while it is being delivered (as src/questions.rs `save_fresh` does for an answer).
fn save_fresh(hub: &Hub, id: i64, index: usize, f: Option<&crate::relay::Fresh>) -> anyhow::Result<()> {
    let (_, saved) = hub.store().update_pr(id, |p| Ok(match p.outbox.get_mut(index) {
        Some(n) if n.delivery.status == DeliveryStatus::Delivering => {
            n.delivery.fresh = f.cloned();
            true
        }
        _ => false,
    }))?;
    anyhow::ensure!(saved, "the message for P{id} changed meanwhile");
    Ok(())
}

/// Note `index` of `pr` as the letter src/relay.rs delivers, with the cold-answer rule for what
/// the human's click sends back (a merge's result, changes asked): a cold, large conversation
/// gets it in a new one. A stale notice no click sent keeps the conversation.
fn letter<T>(hub: &Hub, pr: &Pr, index: usize, run: impl FnOnce(&crate::relay::Letter<'_>) -> T) -> T {
    let n = &pr.outbox[index];
    let text = |to: &crate::relay::Reader<'_>| note_text(pr, n, to.note);
    let id = pr.id;
    let envelope = move |_: &crate::relay::Reader<'_>, from: &str, origin: Origin, hop: u32| note_envelope(id, index, from, origin, hop);
    let save = |f: Option<&crate::relay::Fresh>| save_fresh(hub, id, index, f);
    run(&crate::relay::Letter {
        id: Some(crate::relay::LetterId::Pr(id, index)), poster: note_to(pr, n), recorder: None, from: n.from.clone(), from_session: None, prov: note_prov(pr, n),
        text: &text, envelope: &envelope, prefix: note_prefix(pr.id, index),
        fresh: (n.kind != NoteKind::Stale).then_some(crate::relay::FreshRule {
            asked: false, decided: n.delivery.fresh.as_ref(), save: &save,
        }),
    })
}

/// Deliver card `id`'s pending notes, each claimed in one transaction first.
pub async fn send_notes(hub: &Arc<Hub>, id: i64) {
    loop {
        let claimed = hub.store().update_pr(id, |p| {
            retire_old_results(p);
            let now = now_ms();
            let mut expired = false;
            for n in &mut p.outbox {
                expired |= n.delivery.expire_retry(n.at, now);
            }
            let index = p.outbox.iter_mut().position(|n| n.delivery.claim(now));
            Ok((index, expired))
        });
        let (pr, (index, expired)) = match claimed {
            Ok(result) => result,
            Err(e) => {
                tracing::warn!(card = id, "claiming a message for a card's poster: {e:#}");
                return;
            }
        };
        if expired { publish(hub, &pr); }
        let Some(index) = index else { return };
        let mut done = {
            let n = &pr.outbox[index];
            // A stale notice goes to the poster itself or nowhere: it carries the poster's own words,
            // and no click of the human's sent it, so it is never passed on to a lead.
            let live: std::collections::HashSet<SessionId> = hub.live_session_ids().into_iter().collect();
            let elsewhere = n.kind == NoteKind::Stale && match crate::relay::target(hub, note_to(&pr, n), None, &live) {
                crate::relay::Target::Agent(_, note) | crate::relay::Target::Session(_, note) => note.is_some(),
                _ => false,
            };
            if elsewhere {
                crate::relay::outcome(DeliveryStatus::Undelivered,
                    "not delivered: the poster has ended, and Muster doesn't pass a stale notice on to its lead".into())
            } else {
                let text = |to: &crate::relay::Reader<'_>| note_text(&pr, n, to.note);
                let envelope = |_: &crate::relay::Reader<'_>, from: &str, origin: Origin, hop: u32| note_envelope(id, index, from, origin, hop);
                let save = |f: Option<&crate::relay::Fresh>| save_fresh(hub, id, index, f);
                let l = crate::relay::Letter {
                    id: Some(crate::relay::LetterId::Pr(id, index)), poster: note_to(&pr, n), recorder: None, from: n.from.clone(), from_session: None, prov: note_prov(&pr, n),
                    text: &text, envelope: &envelope, prefix: note_prefix(id, index),
                    fresh: (n.kind != NoteKind::Stale).then_some(crate::relay::FreshRule {
                        asked: false, decided: n.delivery.fresh.as_ref(), save: &save,
                    }),
                };
                crate::relay::deliver(hub, &l).await
            }
        };
        if done.status == DeliveryStatus::Pending {
            // Shutdown: recovery must see the claim and any durable admission receipt.
            return;
        }
        let n = &pr.outbox[index];
        if n.kind != NoteKind::Stale { done.plan_retry(n.at, now_ms()); }
        match hub.store().update_pr(id, |p| {
            if let Some(n) = p.outbox.get_mut(index)
                && n.delivery.status == DeliveryStatus::Delivering
            {
                n.delivery = done.clone();
            }
            Ok(())
        }) {
            Ok((pr, ())) => {
                publish(hub, &pr);
                if let Some(next) = done.retry_at {
                    crate::relay::Retry::Pr(id).wake_at(hub, next);
                }
            }
            Err(e) => {
                tracing::warn!(card = id, "recording a message's delivery: {e:#}");
                return;
            }
        }
    }
}

// ----- restarts -----

/// What a previous backend left unfinished on a card: the messages it was delivering, and the
/// merge it was running (its click's time).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unfinished {
    pub id: i64,
    pub delivering: Vec<usize>,
    pub merging: Option<i64>,
    /// One of `delivering` had started its poster in a new conversation (`Delivery::fresh`).
    pub fresh: bool,
}

/// Cards whose message had started its poster in a new conversation, then the rest: that message
/// is the new conversation's first, as an answer's is (src/questions.rs `started_first`).
pub fn started_first(cards: Vec<Unfinished>) -> (Vec<Unfinished>, Vec<Unfinished>) {
    cards.into_iter().partition(|u| u.fresh)
}

/// Cards a previous backend left unfinished (a merge under way, a message on its way). Read at
/// daemon start before the server takes requests, so none of this backend's own is among them.
pub fn unfinished(hub: &Hub) -> Vec<Unfinished> {
    let ids = hub.store().unfinished_prs().unwrap_or_else(|e| {
        tracing::warn!("reading unfinished pull request cards: {e:#}");
        Vec::new()
    });
    ids.into_iter().filter_map(|id| {
        let mut p = hub.store().pr(id).ok().flatten()?;
        let unfinished = p.outbox.iter_mut().any(|n| {
            if n.kind != NoteKind::Stale { n.delivery.plan_retry(n.at, now_ms()); }
            n.delivery.unfinished()
        });
        if !unfinished && p.status != Status::Merging { return None }
        Some(Unfinished {
            id,
            delivering: p.outbox.iter().enumerate()
                .filter(|(_, n)| n.delivery.status == DeliveryStatus::Delivering).map(|(i, _)| i).collect(),
            merging: (p.status == Status::Merging).then(|| p.merge.as_ref().map_or(0, |m| m.at)),
            fresh: p.outbox.iter().any(|n| n.delivery.unfinished() && n.delivery.fresh.is_some()),
        })
    }).collect()
}

/// At daemon start: finish the cards in `cards` (`unfinished`).
pub async fn resume(hub: &Arc<Hub>, cards: Vec<Unfinished>) {
    let gh = gh(hub);
    for u in cards {
        if let Err(e) = resume_one(hub, &gh, &u).await {
            tracing::warn!(card = u.id, "finishing a pull request card: {e:#}");
        }
    }
}

async fn resume_one(hub: &Arc<Hub>, gh: &Arc<Gh>, u: &Unfinished) -> anyhow::Result<()> {
    let id = u.id;
    let Some(pr) = hub.store().pr(id)? else { return Ok(()) };
    // Only the merge the previous backend was running (a click on this backend since is its own).
    let ours = |p: &Pr| p.status == Status::Merging && u.merging.is_some_and(|at| p.merge.as_ref().map_or(0, |m| m.at) == at);
    if ours(&pr) {
        // A restart came during the merge: did it merge? GitHub knows.
        let sha = pr.merge.as_ref().map_or(pr.head_sha.clone(), |m| m.sha.clone());
        let sent = pr.merge.as_ref().is_some_and(|m| m.sent_at.is_some());
        let read = read_gh(gh, &pr.repo, pr.number).await;
        let (stored, ()) = hub.store().update_pr(id, |p| {
            if !ours(p) { return Ok(()) }
            match read {
                Ok(r) if r.state == "MERGED" && r.head_sha == sha && sent => {
                    let commit = r.merge_commit.clone();
                    p.github = Some(r);
                    merged(p, commit);
                }
                other if sent => {
                    // The write had gone to GitHub: the poster is told the result isn't known yet
                    // (the next read settles it, and a merge then found is this click's).
                    let (said, read) = match other { Ok(r) => (None, Some(r)), Err(e) => (Some(e.text), None) };
                    refused(p, Ending::Unknown, "Muster restarted while GitHub was merging it, and couldn't confirm the result".into(),
                        said, read);
                }
                // Cut off before the write: nothing was sent to GitHub, and the poster never heard of
                // the click, so it isn't told of that. The read itself counts as any other (`record`).
                other => {
                    // One Muster had started goes on by itself, by what GitHub says now.
                    if !auto_merge::resume(p, &other) {
                        p.status = Status::Waiting;
                        if let Some(m) = p.merge.as_mut() { m.done_at = Some(now_ms()); }
                        let said = match other {
                            Ok(r) => { record(p, Ok(r), None); None }
                            Err(e) => Some(e.text),
                        };
                        p.refused = Some(Refusal { at: now_ms(), reason: "the merge didn't start: Muster restarted first".into(),
                            github_said: said, unknown: false, not_told: true });
                    }
                }
            }
            Ok(())
        })?;
        publish(hub, &stored);
        if_ended(hub, &stored);
        if stored.merge_when_ready.is_some() { hub.armed_prs.notify_one(); }
    }
    // Messages the previous backend was delivering when it stopped: what got through? (Only
    // those: one this backend has claimed since is its own.)
    let pr = hub.store().pr(id)?.context("the card is gone")?;
    for &i in &u.delivering {
        if pr.outbox.get(i).is_none_or(|n| n.delivery.status != DeliveryStatus::Delivering) { continue }
        let found = letter(hub, &pr, i, |l| crate::relay::found_after_restart(hub, l, &pr.outbox[i].delivery, pr.outbox[i].at))?;
        hub.store().update_pr(id, |p| {
            if let Some(n) = p.outbox.get_mut(i)
                && n.delivery.status == DeliveryStatus::Delivering
            {
                match found.clone() {
                    Some(d) => n.delivery = d,
                    None => n.delivery.status = DeliveryStatus::Pending,
                }
            }
            Ok(())
        })?;
    }
    let (pr, ()) = hub.store().update_pr(id, |p| {
        retire_old_results(p);
        for n in &mut p.outbox {
            if n.kind != NoteKind::Stale { n.delivery.plan_retry(n.at, now_ms()); }
        }
        Ok(())
    })?;
    for next in pr.outbox.iter().filter_map(|n| n.delivery.retry_at).filter(|t| *t > now_ms()) {
        crate::relay::Retry::Pr(id).wake_at(hub, next);
    }
    publish(hub, &pr);
    send_notes(hub, id).await;
    Ok(())
}

#[cfg(test)]
#[path = "prs_tests.rs"]
mod tests;
