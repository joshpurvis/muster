//! Claude subscription usage, as Claude Code reports it to its status line
//! (docs/ACCOUNT_PROFILES.md "Usage observations from Claude Code" and "Choosing where a new task
//! runs").
//!
//! - Source: the documented status-line JSON, `rate_limits.five_hour` / `rate_limits.seven_day`
//!   (`used_percentage` 0-100, `resets_at` Unix seconds). The session's status-line command runs
//!   the user's own status line itself and hands a copy of the JSON to Muster's reporter
//!   (`muster statusline`, src/statusline.rs), which forwards only those numbers, authenticated by
//!   the run's session token.
//! - Attribution: the daemon maps the token to its session and run (generation); the run's launch
//!   record names the configuration folder it really used. Observations are filed per folder (one
//!   folder, one login). Nothing in the payload names an account or a folder.
//! - Freshness: Claude Code re-runs the status line for reasons other than new provider data (a
//!   timer, a mode change, /rename, a reset passing), and a callback can be lost (a backend
//!   reload) and its numbers show up much later in a redraw. The only evidence tied to an API
//!   response is the run's API time (`cost.total_api_duration_ms`) growing past what its previous
//!   report said: the numbers were then fetched after that previous report, so they are dated by
//!   it (the earliest they can be from), never by their arrival. A run's first report has no such
//!   baseline and stays "not confirmed fresh"; anything unconfirmed never replaces or renews a
//!   confirmed observation.
//! - Unknown stays unknown: no observation, a stale one, an unconfirmed one or one whose reset has
//!   passed never counts as headroom. Nothing here probes an account or reads a credential; the
//!   only file contents read are settings files, without following links (see `read_beneath`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::account_profiles::{AccountProfile, ProfileChoice, ProfileId};
use crate::model::SessionId;

/// An observation older than this no longer counts as current (the five-hour window moves).
pub const STALE_AFTER_MS: i64 = 30 * 60 * 1000;
/// An account at or above this share of either window is not suggested.
pub const NEAR_LIMIT: f64 = 90.0;
/// A fresh report with unchanged numbers renews an observation's time at most this often.
const RENEW_EVERY_MS: i64 = 30 * 1000;
/// A cached redraw bumps its own observation's "reported" time at most this often.
const REPORTED_EVERY_MS: i64 = 60 * 1000;
const DAY_S: i64 = 24 * 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Window {
    FiveHour,
    SevenDay,
}

impl Window {
    pub const ALL: [Window; 2] = [Window::FiveHour, Window::SevenDay];
    pub fn key(self) -> &'static str {
        match self {
            Window::FiveHour => "five_hour",
            Window::SevenDay => "seven_day",
        }
    }
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|w| w.key() == key)
    }
}

/// One window as one report gave it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    pub used_percentage: f64,
    /// Unix seconds.
    pub resets_at: i64,
}

impl Reading {
    fn point(self, at: i64) -> crate::usage_history::Point {
        crate::usage_history::Point { at, used: self.used_percentage, resets_at: Some(self.resets_at) }
    }
}

/// What a status-line callback carried, after validation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    pub windows: BTreeMap<Window, Reading>,
    /// `cost.total_api_duration_ms`: grows with every API response of the run. A report may
    /// carry only this (before the run's first response): the baseline later reports are
    /// measured against.
    pub api_ms: Option<f64>,
}

/// Validate a reporter body (`{"rate_limits": {...}, "api_duration_ms": n}`). Each window is
/// taken only when both of its numbers are plausible; anything else is dropped, not guessed.
/// Other fields (an older reporter's `data_at`) are ignored.
pub fn parse_report(body: &Value, now_ms: i64) -> Report {
    let now_s = now_ms / 1000;
    let mut windows = BTreeMap::new();
    for w in Window::ALL {
        let Some(o) = body.get("rate_limits").and_then(|r| r.get(w.key())) else { continue };
        let used = o.get("used_percentage").and_then(Value::as_f64);
        let resets = o.get("resets_at").and_then(Value::as_f64);
        if let (Some(used), Some(resets)) = (used, resets)
            && used.is_finite() && (0.0..=100.0).contains(&used)
            && resets.is_finite() && resets > (now_s - 8 * DAY_S) as f64 && resets < (now_s + 8 * DAY_S) as f64
        {
            windows.insert(w, Reading { used_percentage: used, resets_at: resets as i64 });
        }
    }
    let api_ms = body.get("api_duration_ms").and_then(Value::as_f64).filter(|v| v.is_finite() && *v >= 0.0);
    Report { windows, api_ms }
}

/// The run (session and process generation) a report came from.
pub type RunKey = (SessionId, u64);

/// The newest usable observation of one window for one Claude configuration folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    #[serde(flatten)]
    pub reading: Reading,
    /// Unix ms when these numbers were newly fetched, as far as the evidence shows. None:
    /// reported, but when they were fetched was never established.
    pub observed_at: Option<i64>,
    /// Unix ms of the newest callback that carried these numbers.
    pub reported_at: i64,
    pub session_id: SessionId,
    pub generation: u64,
}

/// One run of a Claude session: the configuration folder it was launched with (recorded at
/// launch, so reports are filed under the folder that run really used) and what it last
/// reported, to tell new provider data from a redraw.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunMemory {
    pub generation: u64,
    /// Canonical; None when it could not be resolved at launch (its reports are then ignored).
    #[serde(default)]
    pub config_dir: Option<String>,
    /// The API time of the run's newest report.
    pub api_ms: Option<f64>,
    /// Unix ms when a report last showed `api_ms` (refreshed at most every [`RENEW_EVERY_MS`]):
    /// the run had no newer API response then, so numbers that come with more API time were
    /// fetched after it.
    #[serde(default)]
    pub api_seen_at: Option<i64>,
    pub last: BTreeMap<Window, Reading>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Applied {
    /// None: nothing about the run changed.
    pub run: Option<RunMemory>,
    pub updates: Vec<(Window, Observation)>,
    /// Whether anything a client shows changed.
    pub notify: bool,
}

/// Merge one report from run `run` (whose launch record is `memory`) into the stored
/// observations of its folder.
///
/// A window's report is newly fetched data only when the run's API time grew past what its
/// previous report said (`memory.api_ms`, seen at `memory.api_seen_at`): the response these
/// numbers came with arrived after that report, so they are dated by it, the earliest they can
/// be from. Nothing else counts: not the arrival time (a callback lost in a reload, then a
/// redraw an hour later), not a newer transcript (/rename writes it without fetching anything),
/// not changed numbers. It replaces an observation only if not older than it. A report without
/// that evidence (a run's first, a redraw) is kept only where nothing is stored or as this
/// run's own newer unconfirmed numbers, as "not confirmed fresh": it never replaces a confirmed
/// observation or another run's, nor renews its freshness. API time that went down (reporters overtaking
/// each other, a counter Claude Code restarted) is no evidence and becomes the new baseline.
pub fn apply(memory: &RunMemory, stored: &BTreeMap<Window, Observation>, run: RunKey, report: &Report, now: i64)
    -> Applied {
    let mut next = memory.clone();
    let fetched_after = match (memory.api_ms, memory.api_seen_at, report.api_ms) {
        (Some(before), Some(seen), Some(api)) if api > before => Some(seen.min(now)),
        _ => None,
    };
    let api_grew = matches!((memory.api_ms, report.api_ms), (Some(a), Some(b)) if b > a);
    let mut out = Applied::default();
    for (&w, &reading) in &report.windows {
        let newer = api_grew || memory.last.get(&w) != Some(&reading);
        let mine = |o: &Observation| (o.session_id, o.generation) == run;
        let observation = |observed_at| Observation { reading, observed_at, reported_at: now, session_id: run.0, generation: run.1 };
        // A later API response can still lag another session. Always advance the
        // run's baseline below, even when its quota would move backwards.
        let old = stored.get(&w).filter(|o| o.observed_at.is_some() || fetched_after.is_none());
        let previous = old.map(|o| o.reading.point(o.observed_at.unwrap_or(o.reported_at)));
        let change = match fetched_after {
            Some(at) => reading.point(at).confirmed_claude_change(previous),
            None => reading.point(now).change(previous),
        };
        match (stored.get(&w), fetched_after) {
            // A callback may have been delayed past its own reset.
            _ if reading.resets_at <= now.div_euclid(1000) => {}
            _ if change == crate::usage_history::Change::Stale => {}
            // Coalesce: the same numbers from the same run, dated within the renew interval.
            (Some(o), Some(at)) if mine(o) && change == crate::usage_history::Change::Repeat
                && o.observed_at.is_some_and(|t| (at - t).abs() < RENEW_EVERY_MS) => {}
            (_, Some(at)) => {
                out.updates.push((w, observation(Some(at))));
                out.notify = true;
            }
            (None, None) => {
                out.updates.push((w, observation(None)));
                out.notify = true;
            }
            // This run's own newer numbers over its own unconfirmed ones.
            (Some(o), None) if mine(o) && o.observed_at.is_none() && o.reading != reading && newer => {
                out.updates.push((w, observation(None)));
                out.notify = true;
            }
            (Some(o), None) if mine(o) && o.reading == reading && now - o.reported_at >= REPORTED_EVERY_MS => {
                out.updates.push((w, Observation { reported_at: now, ..o.clone() }));
            }
            // Unconfirmed: never replaces a confirmed observation or another run's, nor renews
            // its freshness.
            (Some(_), None) => {}
        }
        next.last.insert(w, reading);
    }
    if let Some(api) = report.api_ms {
        let changed = memory.api_ms != Some(api);
        if changed || memory.api_seen_at.is_none_or(|t| now - t >= RENEW_EVERY_MS || t > now) {
            next.api_ms = Some(api);
            next.api_seen_at = Some(now);
        }
    }
    if next != *memory {
        out.run = Some(next);
    }
    out
}

/// Observations are filed under the configuration folder the reporting run used: one folder,
/// one login, whichever profile (or Default) reached it.
pub fn folder_key(config_dir: &str) -> String {
    format!("dir:{config_dir}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Nothing reported for this account.
    Unknown,
    /// Newly fetched within [`STALE_AFTER_MS`] and the window has not reset.
    Current,
    /// Older than [`STALE_AFTER_MS`].
    Stale,
    /// Reported, but never shown to be newly fetched.
    Unconfirmed,
    /// Its reset time passed: the old number no longer applies and the new one is unknown.
    Reset,
}

pub fn status(o: &Observation, now: i64) -> Status {
    if o.reading.resets_at * 1000 <= now {
        return Status::Reset;
    }
    match o.observed_at {
        None => Status::Unconfirmed,
        Some(t) if now - t > STALE_AFTER_MS => Status::Stale,
        Some(_) => Status::Current,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowView {
    pub status: Status,
    pub used_percentage: Option<f64>,
    pub resets_at: Option<i64>,
    pub observed_at: Option<i64>,
    pub reported_at: Option<i64>,
    /// The profile whose folder it was reported for, when that is another profile on the same
    /// account.
    pub reported_by: Option<String>,
}

impl WindowView {
    fn unknown() -> Self {
        WindowView { status: Status::Unknown, used_percentage: None, resets_at: None, observed_at: None,
            reported_at: None, reported_by: None }
    }
    fn current(&self) -> Option<f64> {
        (self.status == Status::Current).then_some(self.used_percentage).flatten()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRow {
    /// `"default"` or a profile id, as a session request names it.
    pub choice: ProfileChoice,
    pub name: String,
    pub enabled: bool,
    /// Whether a new task may start here now (enabled, directory present, no conflicting
    /// inherited authentication).
    pub eligible: bool,
    pub ineligible_reason: Option<String>,
    /// Rows with the same value are one account: one set of limits, never added together.
    pub account: String,
    /// The other rows on this account, by name.
    pub same_account_as: Vec<String>,
    pub five_hour: WindowView,
    pub seven_day: WindowView,
}

impl UsageRow {
    /// A current 5-hour or weekly figure is at 100%: this account can't answer now. Unknown,
    /// stale, unconfirmed or reset usage never says so.
    pub fn at_limit(&self) -> bool {
        [&self.five_hour, &self.seven_day].iter().any(|w| w.current().is_some_and(|p| p >= 100.0))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Suggestion {
    pub choice: ProfileChoice,
    pub name: String,
    /// Every eligible choice on the suggested account (any of them is as good).
    pub choices: Vec<ProfileChoice>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageSnapshot {
    pub evaluated_at: i64,
    pub stale_after_ms: i64,
    pub rows: Vec<UsageRow>,
    pub suggestion: Option<Suggestion>,
    /// Why there is no suggestion (None when there is one).
    pub no_suggestion: Option<String>,
}

/// The configuration folder Claude Code uses for a session launched with `env`:
/// `CLAUDE_CONFIG_DIR`, else `$HOME/.claude`, canonical; `Ok(None)` when it doesn't exist. Path
/// resolution only, never contents. `Err` when that path is relative or empty (a relative
/// `HOME` too): Claude Code would resolve it against its own working directory, not the
/// daemon's, and how it treats an empty value is not documented, so Muster can't tell which
/// folder (and which login) the session uses.
fn config_dir_of(env: &BTreeMap<String, String>) -> Result<Option<PathBuf>, String> {
    let dir = match env.get("CLAUDE_CONFIG_DIR") {
        Some(d) if Path::new(d).is_absolute() => PathBuf::from(d),
        Some(d) => return Err(format!("CLAUDE_CONFIG_DIR {d:?} is not an absolute path")),
        None => crate::account_profiles::launch_home(env).ok_or("HOME is not an absolute path")?.join(".claude"),
    };
    Ok(std::fs::canonicalize(dir).ok())
}

/// [`config_dir_of`], None when it is unknown or doesn't exist. With the daemon's environment it
/// is the folder of Default.
pub fn effective_config_dir(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    config_dir_of(env).ok().flatten()
}

fn find(parent: &mut [usize], i: usize) -> usize {
    let mut r = i;
    while parent[r] != r { r = parent[r]; }
    parent[i] = r;
    r
}

/// The rows (Default first, then every profile), each with its account's newest observation
/// per window, and a suggestion among the eligible ones. `default_dir` is the folder new
/// Default sessions would use now; observations filed under a folder no row uses are not shown.
/// When Default is a profile (`is_default`, src/account_profiles.rs), there is no Default row:
/// that profile's row stands for both.
/// Row 0 is Default, then one row per profile: each row's configuration folder (Default's may
/// be unknown) and its account, as the index of the account's first row. Rows on one folder, or
/// in one group the human declared, share an account.
fn account_roots(profiles: &[AccountProfile], default_dir: Option<&Path>) -> (Vec<Option<String>>, Vec<usize>) {
    let n = profiles.len() + 1;
    let dirs: Vec<Option<String>> = std::iter::once(default_dir.map(|d| d.to_string_lossy().into_owned()))
        .chain(profiles.iter().map(|p| Some(p.config_dir.clone()))).collect();
    let mut parent: Vec<usize> = (0..n).collect();
    let union = |parent: &mut Vec<usize>, a: usize, b: usize| {
        let (ra, rb) = (find(parent, a), find(parent, b));
        if ra != rb { parent[ra.max(rb)] = ra.min(rb); }
    };
    for i in 1..n {
        if let Some(j) = (0..i).find(|&j| dirs[j].is_some() && dirs[j] == dirs[i]) {
            union(&mut parent, j, i);
        }
        if let Some(g) = &profiles[i - 1].account_group
            && let Some(j) = profiles[..i - 1].iter().position(|q| q.account_group.as_ref() == Some(g))
        {
            union(&mut parent, j + 1, i);
        }
    }
    let roots = (0..n).map(|i| find(&mut parent, i)).collect();
    (dirs, roots)
}

/// One Claude account as the usage history names it: the folder keys its readings are filed
/// under, the `account` key its snapshot rows carry, and its rows' names, Default first (the
/// sidebar's name for it).
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryAccount {
    pub account: String,
    pub name: String,
    pub folders: Vec<String>,
}

/// The accounts [`snapshot`] shows, in its order, for the usage history (src/usage_history.rs).
pub fn history_accounts(profiles: &[AccountProfile], default_dir: Option<&Path>) -> Vec<HistoryAccount> {
    let (dirs, roots) = account_roots(profiles, default_dir);
    let folded = profiles.iter().any(|p| p.is_default);
    let mut out: Vec<HistoryAccount> = Vec::new();
    for i in 0..dirs.len() {
        let account = format!("account-{}", roots[i]);
        let name = (i > 0).then(|| profiles[i - 1].name.clone()).or((!folded).then(|| "Default".to_string()));
        let at = match out.iter().position(|a| a.account == account) {
            Some(at) => at,
            None => {
                out.push(HistoryAccount { account, name: String::new(), folders: Vec::new() });
                out.len() - 1
            }
        };
        let a = &mut out[at];
        if let Some(name) = name {
            if !a.name.is_empty() { a.name.push_str(" · "); }
            a.name.push_str(&name);
        }
        if let Some(key) = dirs[i].as_deref().map(folder_key) && !a.folders.contains(&key) {
            a.folders.push(key);
        }
    }
    out.retain(|a| !a.name.is_empty());
    out
}

pub fn snapshot(profiles: &[AccountProfile], observations: &[(String, Window, Observation)],
    eligible: impl Fn(Option<ProfileId>) -> Result<(), String>, default_dir: Option<&Path>, now: i64) -> UsageSnapshot {
    let n = profiles.len() + 1;
    let (dirs, roots) = account_roots(profiles, default_dir);
    let folded = profiles.iter().find(|p| p.is_default).map(|p| p.name.clone());
    let name = |i: usize| match i {
        0 => folded.clone().unwrap_or_else(|| "Default".to_string()),
        _ => profiles[i - 1].name.clone(),
    };
    let key = |i: usize| dirs[i].as_deref().map(folder_key);
    let rank = |o: &Observation| (o.observed_at.is_some(), o.observed_at, o.reported_at);
    let mut rows = Vec::with_capacity(n);
    for i in 0..n {
        let members: Vec<usize> = (0..n).filter(|&j| roots[j] == roots[i]).collect();
        let view = |w: Window| {
            let mut candidates: Vec<_> = observations.iter()
                .filter(|(k, ow, _)| *ow == w && members.iter().any(|&j| key(j).as_deref() == Some(k.as_str())))
                .collect();
            candidates.sort_by_key(|(_, _, o)| rank(o));
            let best = candidates.into_iter().reduce(|old, new| {
                // A confirmed response outranks an unconfirmed one. Within each
                // class, compare concurrent folders just like concurrent sessions.
                let point = |o: &Observation| o.reading.point(o.observed_at.unwrap_or(o.reported_at));
                let previous = Some(point(&old.2));
                let change = match (old.2.observed_at, new.2.observed_at) {
                    (Some(_), Some(_)) => point(&new.2).confirmed_claude_change(previous),
                    (None, None) => point(&new.2).change(previous),
                    _ => return new,
                };
                if change == crate::usage_history::Change::Stale {
                    old
                } else {
                    new
                }
            });
            let Some((k, _, o)) = best else { return WindowView::unknown() };
            let by = (key(i).as_deref() != Some(k.as_str()))
                .then(|| members.iter().copied().find(|&j| key(j).as_deref() == Some(k.as_str())).map(name))
                .flatten();
            WindowView { status: status(o, now), used_percentage: Some(o.reading.used_percentage),
                resets_at: Some(o.reading.resets_at), observed_at: o.observed_at, reported_at: Some(o.reported_at),
                reported_by: by }
        };
        let (choice, enabled, id) = if i == 0 {
            (ProfileChoice::pinned(None), true, None)
        } else {
            let p = &profiles[i - 1];
            (ProfileChoice::Id(p.id), p.enabled, Some(p.id))
        };
        let check = eligible(id);
        rows.push(UsageRow {
            choice, name: name(i), enabled, eligible: check.is_ok(), ineligible_reason: check.err(),
            account: format!("account-{}", roots[i]),
            same_account_as: {
                let mut names: Vec<String> = Vec::new();
                for other in members.iter().copied().filter(|&j| j != i).map(name) {
                    if other != name(i) && !names.contains(&other) { names.push(other); }
                }
                names
            },
            five_hour: view(Window::FiveHour), seven_day: view(Window::SevenDay),
        });
    }
    if folded.is_some() {
        rows.remove(0);
    }
    let (suggestion, no_suggestion) = match suggest(&rows) {
        Ok(s) => (Some(s), None),
        Err(why) => (None, Some(why)),
    };
    UsageSnapshot { evaluated_at: now, stale_after_ms: STALE_AFTER_MS, rows, suggestion, no_suggestion }
}

fn pct(v: f64) -> String {
    format!("{}%", v.round() as i64)
}

/// "A", "A and B", "A, B and C".
fn and_list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => one.to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Ranking policy (docs/ACCOUNT_PROFILES.md "Choosing where a new task runs"): only eligible
/// rows; one entry per account; an account counts only when both windows are current; the one
/// whose fuller window is lowest wins, unless that is already at [`NEAR_LIMIT`]. Unknown, stale,
/// unconfirmed or reset usage never establishes that an account has more room.
pub fn suggest(rows: &[UsageRow]) -> Result<Suggestion, String> {
    let mut accounts: Vec<&str> = Vec::new();
    for r in rows.iter().filter(|r| r.eligible) {
        if !accounts.contains(&r.account.as_str()) { accounts.push(&r.account); }
    }
    if accounts.len() < 2 {
        return Err("Only one Claude account can start a task here, so there is nothing to compare.".into());
    }
    // The first eligible row of each account stands for it.
    let heads: Vec<&UsageRow> = accounts.iter()
        .filter_map(|a| rows.iter().find(|r| r.eligible && r.account == *a)).collect();
    let level = |r: &UsageRow| Some(r.five_hour.current()?.max(r.seven_day.current()?));
    let best = heads.iter().filter_map(|r| level(r).map(|l| (l, *r)))
        .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let Some((best_level, best)) = best else {
        return Err("No account has current usage for both its 5-hour and weekly limits. Usage appears after a session on that account gets a reply; unknown is never counted as free.".into());
    };
    if best_level >= NEAR_LIMIT {
        return Err(format!("Every account with current usage is at {} or more of a limit.", pct(NEAR_LIMIT)));
    }
    let mut reason = format!("{} used {} of its 5-hour and {} of its weekly limit.", best.name,
        pct(best.five_hour.current().unwrap_or_default()), pct(best.seven_day.current().unwrap_or_default()));
    let others = heads.iter().filter(|r| r.account != best.account);
    for r in others.clone().filter(|r| level(r).is_some()) {
        reason.push_str(&format!(" {}: {} and {}.", r.name, pct(r.five_hour.current().unwrap_or_default()),
            pct(r.seven_day.current().unwrap_or_default())));
    }
    let unknown: Vec<&str> = others.filter(|r| level(r).is_none()).map(|r| r.name.as_str()).collect();
    if !unknown.is_empty() {
        reason.push_str(&format!(" No current usage for {}, so {} not compared.", and_list(&unknown),
            if unknown.len() == 1 { "it is" } else { "they are" }));
    }
    Ok(Suggestion {
        choice: best.choice, name: best.name.clone(),
        choices: rows.iter().filter(|r| r.eligible && r.account == best.account).map(|r| r.choice).collect(),
        reason,
    })
}

// ----- composing with the user's own status line -----

/// The largest settings file read (Claude Code's own are a few KiB).
const MAX_SETTINGS: u64 = 1 << 20;

/// Read `rel` (plain names, no separators) beneath the canonical folder `base` without following
/// a link anywhere below `base`: each folder and the file are opened with `O_NOFOLLOW`, the file
/// must be a regular file with a single link and at most `max` bytes. `Ok(None)`: it does not
/// exist. `Err`: it exists but could not be read safely (a link, a special file, too large ...):
/// the caller must not guess what it says. A name that looks like a credentials file is refused
/// outright, whatever it points at.
fn read_beneath(base: &Path, rel: &[&str], max: u64) -> Result<Option<Vec<u8>>, String> {
    use std::io::{ErrorKind, Read};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let shown = || rel.iter().fold(base.to_path_buf(), |p, c| p.join(c)).display().to_string();
    if !base.is_absolute()
        || rel.is_empty()
        || rel.iter().any(|c| c.is_empty() || *c == "." || *c == ".." || c.contains('/') || c.contains('\0')
            || c.to_ascii_lowercase().contains("credential"))
    {
        return Err(format!("refusing to read {}", shown()));
    }
    let at = |dir: libc::c_int, name: &[u8], flags: libc::c_int| -> std::io::Result<OwnedFd> {
        let c = std::ffi::CString::new(name).map_err(|_| std::io::Error::from(ErrorKind::InvalidInput))?;
        // SAFETY: a valid NUL-terminated path and flags; the result is checked before use.
        let fd = unsafe { libc::openat(dir, c.as_ptr(), flags | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        if fd < 0 { Err(std::io::Error::last_os_error()) } else { Ok(unsafe { OwnedFd::from_raw_fd(fd) }) }
    };
    let fail = |e: std::io::Error| -> Result<Option<Vec<u8>>, String> {
        match e.raw_os_error() {
            Some(libc::ENOENT) => Ok(None),
            Some(libc::ELOOP) | Some(libc::ENOTDIR) => Err(format!("{} is or passes through a link", shown())),
            _ => Err(format!("{}: {e}", shown())),
        }
    };
    let mut dir = match at(libc::AT_FDCWD, base.as_os_str().as_bytes(), libc::O_RDONLY | libc::O_DIRECTORY) {
        Ok(d) => d,
        Err(e) => return fail(e),
    };
    let (last, folders) = rel.split_last().expect("not empty");
    for folder in folders {
        dir = match at(dir.as_raw_fd(), folder.as_bytes(), libc::O_RDONLY | libc::O_DIRECTORY) {
            Ok(d) => d,
            Err(e) => return fail(e),
        };
    }
    // Non-blocking, so a FIFO planted under the name can't hang the launch.
    let file = match at(dir.as_raw_fd(), last.as_bytes(), libc::O_RDONLY | libc::O_NONBLOCK) {
        Ok(f) => std::fs::File::from(f),
        Err(e) => return fail(e),
    };
    let meta = file.metadata().map_err(|e| format!("{}: {e}", shown()))?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() > max {
        return Err(format!("{} is not a plain file of at most {max} bytes", shown()));
    }
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes).map_err(|e| format!("{}: {e}", shown()))?;
    if bytes.len() as u64 > max {
        return Err(format!("{} grew past {max} bytes", shown()));
    }
    Ok(Some(bytes))
}

/// What one settings file says about the status line. `Err`: it exists but could not be read
/// safely or parsed, so what Claude Code will show is unknown.
fn status_line_in(base: &Path, rel: &[&str]) -> Result<Option<Map<String, Value>>, String> {
    #[derive(Deserialize)]
    struct OnlyStatusLine {
        #[serde(rename = "statusLine")]
        status_line: Option<Value>,
    }
    let Some(bytes) = read_beneath(base, rel, MAX_SETTINGS)? else { return Ok(None) };
    let parsed: OnlyStatusLine = serde_json::from_slice(&bytes)
        .map_err(|e| format!("{} is not valid settings JSON: {e}", base.join(rel.join("/")).display()))?;
    match parsed.status_line {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(o)) => Ok(Some(o)),
        Some(_) => Err(format!("{}: statusLine is not an object", base.join(rel.join("/")).display())),
    }
}

/// Where Claude Code keeps the project's local settings for a session started in `cwd`
/// (docs: settings, "Where Claude Code keeps the local file in a git repository", read
/// 2026-10-26): the repository root, or for a linked worktree the main checkout's root; but
/// `cwd` itself outside a git repository, when that root is the home folder, or when the root,
/// its `.git` or its `.claude` is not owned by this user. Found by reading `.git` entries, never
/// by running git (a repository's own git config could run commands). `Err`: unsure.
fn local_settings_root(cwd: &Path, home: Option<&Path>) -> Result<PathBuf, String> {
    use std::os::unix::fs::MetadataExt;
    let Some((top, git)) = cwd.ancestors().find_map(|d| std::fs::symlink_metadata(d.join(".git")).ok().map(|m| (d, m)))
    else {
        return Ok(cwd.to_path_buf());
    };
    let root = if git.is_dir() {
        top.to_path_buf()
    } else if git.is_file() {
        // A linked worktree (or a submodule): "gitdir: <path>"; a worktree's git folder names
        // the shared one in `commondir`.
        let text = read_beneath(top, &[".git"], 4096)?.unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        let gitdir = text.trim().strip_prefix("gitdir:").map(str::trim).filter(|g| !g.is_empty())
            .ok_or_else(|| format!("{} is not a gitdir file", top.join(".git").display()))?;
        let gitdir = std::fs::canonicalize(top.join(gitdir)).map_err(|e| format!("{gitdir}: {e}"))?;
        match read_beneath(&gitdir, &["commondir"], 4096)? {
            None => top.to_path_buf(),
            Some(common) => {
                let common = String::from_utf8_lossy(&common);
                let common = std::fs::canonicalize(gitdir.join(common.trim())).map_err(|e| format!("commondir: {e}"))?;
                // A worktree of a bare repository has no main checkout: unsure.
                if common.file_name() != Some(std::ffi::OsStr::new(".git")) {
                    return Err(format!("{} belongs to a repository without a main checkout", cwd.display()));
                }
                common.parent().map(Path::to_path_buf).ok_or("no main checkout")?
            }
        }
    } else {
        return Err(format!("{} is neither a folder nor a file", top.join(".git").display()));
    };
    let root = std::fs::canonicalize(&root).map_err(|e| format!("{}: {e}", root.display()))?;
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    let owned = |p: &Path, required: bool| match std::fs::symlink_metadata(p) {
        Ok(m) => m.uid() == me,
        Err(_) => !required,
    };
    if home.is_some_and(|h| h == root) || !owned(&root, true) || !owned(&root.join(".git"), true)
        || !owned(&root.join(".claude"), false)
    {
        return Ok(cwd.to_path_buf());
    }
    Ok(root)
}

/// The `statusLine` object Claude Code would use for a session launched with `env` in `cwd`,
/// were it not for Muster's own `--settings`, in Claude Code's precedence (docs: settings,
/// "Settings precedence", read 2026-10-26): project local settings (at the repository root,
/// then a file an older version left in `cwd`), shared project settings in `cwd`, then the
/// user settings of the session's configuration folder. Managed settings outrank `--settings`
/// and are left alone. Only the `statusLine` key is kept: the rest of each file is parsed past
/// and dropped, never stored, logged or sent. Nothing is read through a link (see
/// [`read_beneath`]). `Ok(None)`: no status line of the user's own. `Err`: unsure, so Muster
/// must leave the session's status line alone; this includes a configuration folder Muster can't
/// place (see [`config_dir_of`]), even when a project file decides the line, since the run's
/// reports could not be filed under the right folder either.
pub fn user_status_line(env: &BTreeMap<String, String>, cwd: &Path) -> Result<Option<Map<String, Value>>, String> {
    let config_dir = config_dir_of(env)?;
    let cwd = std::fs::canonicalize(cwd).map_err(|e| format!("{}: {e}", cwd.display()))?;
    let home = crate::account_profiles::launch_home(env).and_then(|h| std::fs::canonicalize(h).ok());
    let local_root = local_settings_root(&cwd, home.as_deref())?;
    let mut files: Vec<(PathBuf, [&str; 2])> = vec![(local_root.clone(), [".claude", "settings.local.json"])];
    if local_root != cwd {
        files.push((cwd.clone(), [".claude", "settings.local.json"]));
    }
    files.push((cwd.clone(), [".claude", "settings.json"]));
    for (base, rel) in &files {
        if let Some(line) = status_line_in(base, rel)? {
            return Ok(Some(line));
        }
    }
    // A configuration folder that doesn't exist has no settings for Claude Code either.
    match config_dir {
        Some(dir) => status_line_in(&dir, &["settings.json"]),
        None => Ok(None),
    }
}

/// The status-line command for a session. The shell runs the user's own command itself, with
/// the same input, as the last step (`exec`, so its output and exit code are Claude Code's), and
/// hands a copy of the input to Muster's reporter in the background with its output discarded.
/// Whatever happens to the reporter (an older Muster binary that has no `statusline`, a missing
/// binary, a crash, a slow backend), the user's line is unaffected. Without a user command
/// only the reporter runs, and the line is empty.
pub fn reporter_command(muster_bin: &Path, inner: Option<&str>) -> String {
    use crate::adapters::claude::sh_quote;
    let bin = sh_quote(&muster_bin.to_string_lossy());
    match inner.filter(|c| !c.trim().is_empty()) {
        // The here-document's body is the literal `$input`, expanded once: a payload line can't
        // end it early or be run.
        Some(cmd) => format!(
            "input=$(cat)\nprintf '%s\\n' \"$input\" | {bin} statusline claude >/dev/null 2>&1 &\n\
             exec /bin/sh -c {} <<MUSTER_STATUS_INPUT\n$input\nMUSTER_STATUS_INPUT\n",
            sh_quote(cmd)
        ),
        None => format!("{bin} statusline claude >/dev/null 2>&1; exit 0"),
    }
}

/// Add the reporter to the session's own Claude settings file (written by the adapter), keeping
/// every option of the user's status line (padding, refresh interval, ...) as it was. When the
/// user's status line can't be determined safely, or is not a command, the session's status
/// line is left entirely to Claude Code (no usage from it). Never fails a launch: an error is
/// only logged.
pub fn install_reporter(settings: &Path, muster_bin: &Path, env: &BTreeMap<String, String>, cwd: &Path) {
    if std::env::var("MUSTER_USAGE_REPORTER").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no")) {
        return;
    }
    let result = (|| -> anyhow::Result<()> {
        let user = match user_status_line(env, cwd) {
            Ok(user) => user,
            Err(why) => {
                tracing::info!("leaving the status line to Claude Code: {why}");
                return Ok(());
            }
        };
        let inner = user.as_ref()
            .filter(|o| o.get("type").and_then(Value::as_str).is_none_or(|t| t == "command"))
            .and_then(|o| o.get("command")).and_then(Value::as_str).map(str::to_string);
        if user.is_some() && inner.is_none() {
            // A kind of status line Muster can't run itself: leave it showing, report nothing.
            return Ok(());
        }
        let mut doc: Value = serde_json::from_str(&std::fs::read_to_string(settings)?)?;
        let mut line = user.unwrap_or_default();
        line.insert("type".into(), json!("command"));
        line.insert("command".into(), json!(reporter_command(muster_bin, inner.as_deref())));
        doc.as_object_mut().context("session settings are not a JSON object")?
            .insert("statusLine".into(), Value::Object(line));
        crate::adapters::claude::write_private(settings, &serde_json::to_string_pretty(&doc)?)
    })();
    if let Err(e) = result {
        tracing::warn!(settings = %settings.display(), "usage reporter not installed: {e:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;
    const RESET: i64 = NOW / 1000 + 4 * 3600;
    const HOUR: i64 = 60 * 60 * 1000;

    fn report(five: Option<f64>, seven: Option<f64>, api: Option<f64>) -> Report {
        let mut windows = BTreeMap::new();
        if let Some(v) = five { windows.insert(Window::FiveHour, Reading { used_percentage: v, resets_at: RESET }); }
        if let Some(v) = seven { windows.insert(Window::SevenDay, Reading { used_percentage: v, resets_at: RESET + 86_400 }); }
        Report { windows, api_ms: api }
    }

    /// Before the run's first API response: only its API time.
    fn baseline(api: f64) -> Report {
        report(None, None, Some(api))
    }

    /// Feed reports through `apply` like the store does (each run's launch record first).
    struct Account { stored: BTreeMap<Window, Observation>, runs: BTreeMap<SessionId, RunMemory> }
    impl Account {
        fn new() -> Self { Account { stored: BTreeMap::new(), runs: BTreeMap::new() } }
        fn feed(&mut self, run: RunKey, r: &Report, now: i64) -> bool {
            let memory = self.runs.entry(run.0).or_default();
            if memory.generation != run.1 {
                *memory = RunMemory { generation: run.1, config_dir: Some("/c".into()), ..Default::default() };
            }
            let a = apply(memory, &self.stored, run, r, now);
            if let Some(m) = a.run { self.runs.insert(run.0, m); }
            for (w, o) in a.updates { self.stored.insert(w, o); }
            a.notify
        }
        fn five(&self) -> &Observation { &self.stored[&Window::FiveHour] }
    }

    #[test]
    fn parsing_takes_only_plausible_documented_fields() {
        let body = json!({"rate_limits": {
            "five_hour": {"used_percentage": 23.5, "resets_at": RESET},
            "seven_day": {"used_percentage": 141.0, "resets_at": RESET},
            "spend_limit": {"used_percentage": 10, "resets_at": RESET}}, "api_duration_ms": 1200, "data_at": NOW - 5});
        let r = parse_report(&body, NOW);
        assert_eq!(r.windows.len(), 1);
        assert_eq!(r.windows[&Window::FiveHour], Reading { used_percentage: 23.5, resets_at: RESET });
        assert_eq!(r.api_ms, Some(1200.0));
        for bad in [json!({}), json!("x"), json!({"rate_limits": {"five_hour": {"used_percentage": 5}}}),
            json!({"rate_limits": {"five_hour": {"used_percentage": "5", "resets_at": RESET}}}),
            json!({"rate_limits": {"five_hour": {"used_percentage": 5, "resets_at": 12}}}),
            json!({"rate_limits": {"five_hour": {"used_percentage": -1, "resets_at": RESET}}})] {
            assert!(parse_report(&bad, NOW).windows.is_empty(), "{bad}");
        }
        for (api, want) in [(json!(-1), None), (json!("5"), None), (json!(0), Some(0.0))] {
            assert_eq!(parse_report(&json!({"api_duration_ms": api}), NOW).api_ms, want, "{api}");
        }
    }

    /// A run's first report has nothing to compare its API time with: kept, never current. A
    /// report with more API time than the run's previous one is fresh, dated by that previous
    /// report (the earliest its numbers can be from), not by its arrival.
    #[test]
    fn only_more_api_time_than_the_previous_report_confirms_fresh_numbers() {
        let mut a = Account::new();
        assert!(a.feed((1, 1), &report(Some(20.0), Some(40.0), Some(500.0)), NOW));
        assert_eq!((a.five().observed_at, status(a.five(), NOW)), (None, Status::Unconfirmed));
        // A redraw (no new API time) confirms nothing, even later.
        a.feed((1, 1), &report(Some(20.0), Some(40.0), Some(500.0)), NOW + 60_000);
        assert_eq!(status(a.five(), NOW + 60_000), Status::Unconfirmed);
        // The next response: fetched after the redraw at NOW + 60 s.
        assert!(a.feed((1, 1), &report(Some(22.0), Some(41.0), Some(900.0)), NOW + 90_000));
        assert_eq!(a.five().observed_at, Some(NOW + 60_000));
        assert_eq!(status(a.five(), NOW + 90_000), Status::Current);
        // Changed numbers without more API time are no evidence either.
        let mut b = Account::new();
        b.feed((1, 1), &report(Some(20.0), None, Some(500.0)), NOW);
        b.feed((1, 1), &report(Some(30.0), None, Some(500.0)), NOW + 1000);
        assert_eq!((b.five().reading.used_percentage, b.five().observed_at), (30.0, None));
        // A baseline sent before the run's first response lets that first response count.
        let mut c = Account::new();
        assert!(!c.feed((1, 1), &baseline(0.0), NOW));
        assert!(c.stored.is_empty());
        assert!(c.feed((1, 1), &report(Some(20.0), Some(40.0), Some(800.0)), NOW + 5000));
        assert_eq!(c.five().observed_at, Some(NOW));
        assert_eq!(status(c.five(), NOW + 5000), Status::Current);
    }

    /// The review's case: the first callback is lost during a backend reload, the session sits
    /// idle for an hour, then /rename writes the transcript and redraws the status line with the
    /// cached numbers. Another session has since seen higher usage on the same account.
    #[test]
    fn a_redraw_of_old_numbers_never_overwrites_newer_higher_usage() {
        let mut a = Account::new();
        // Session 2 confirmed 85% at NOW + 30 min (a baseline, then a response).
        a.feed((2, 1), &baseline(100.0), NOW + 30 * 60_000 - 5000);
        a.feed((2, 1), &report(Some(85.0), Some(60.0), Some(300.0)), NOW + 30 * 60_000);
        assert_eq!(a.five().session_id, 2);
        // Session 1's first report arrives an hour after its numbers (10%) were fetched.
        let later = NOW + HOUR;
        assert!(!a.feed((1, 1), &report(Some(10.0), Some(20.0), Some(500.0)), later));
        assert_eq!((a.five().session_id, a.five().reading.used_percentage), (2, 85.0));
        assert_eq!(a.five().observed_at, Some(NOW + 30 * 60_000 - 5000));
        // Same flaw with a baseline: session 3 reported at NOW, its next callback was lost,
        // and an hour later a redraw carries the newer API time. Dated by its previous report
        // (NOW), so it is an hour old: stale, and older than session 2's.
        a.feed((3, 1), &report(Some(5.0), Some(5.0), Some(100.0)), NOW);
        assert!(!a.feed((3, 1), &report(Some(12.0), Some(22.0), Some(700.0)), later));
        assert_eq!((a.five().session_id, a.five().reading.used_percentage), (2, 85.0));
        let mut b = Account::new();
        b.feed((3, 1), &report(Some(5.0), Some(5.0), Some(100.0)), NOW);
        b.feed((3, 1), &report(Some(12.0), Some(22.0), Some(700.0)), later);
        assert_eq!((b.five().observed_at, status(b.five(), later)), (Some(NOW), Status::Stale));
    }

    #[test]
    fn unconfirmed_reports_never_replace_or_renew_a_confirmed_observation() {
        let mut a = Account::new();
        a.feed((1, 1), &baseline(0.0), NOW);
        a.feed((1, 1), &report(Some(20.0), Some(40.0), Some(500.0)), NOW + 1000);
        assert_eq!(a.five().observed_at, Some(NOW));
        // The same run, different numbers without new API time: kept out.
        assert!(!a.feed((1, 1), &report(Some(25.0), Some(40.0), Some(500.0)), NOW + 2000));
        assert_eq!(a.five().reading.used_percentage, 20.0);
        // A redraw of the same numbers an hour later renews "reported", never "observed".
        let later = NOW + HOUR;
        assert!(!a.feed((1, 1), &report(Some(20.0), Some(40.0), Some(500.0)), later));
        assert_eq!((a.five().observed_at, a.five().reported_at), (Some(NOW), later));
        assert_eq!(status(a.five(), later), Status::Stale);
        // Another run's first report: kept out too.
        assert!(!a.feed((2, 1), &report(Some(5.0), Some(5.0), Some(1.0)), later));
        assert_eq!(a.five().session_id, 1);
        // Another run's confirmed newer numbers win.
        a.feed((2, 1), &report(Some(65.0), Some(51.0), Some(400.0)), later + 9000);
        assert_eq!((a.five().session_id, a.five().observed_at), (2, Some(later)));
        // An older-dated confirmed report never replaces a newer one.
        let mut b = Account::new();
        b.feed((1, 1), &baseline(0.0), NOW);
        b.feed((2, 1), &baseline(0.0), NOW + 5000);
        b.feed((2, 1), &report(Some(60.0), None, Some(10.0)), NOW + 6000);
        assert!(!b.feed((1, 1), &report(Some(10.0), None, Some(10.0)), NOW + 7000));
        assert_eq!(b.five().session_id, 2);
    }

    /// API time that goes down is no evidence of anything (an older reporter overtaken by a
    /// newer one, or a counter that restarted); it becomes the baseline for the next report.
    #[test]
    fn api_time_going_down_is_a_new_baseline() {
        let mut a = Account::new();
        a.feed((1, 1), &baseline(0.0), NOW);
        a.feed((1, 1), &report(Some(20.0), None, Some(900.0)), NOW + 1000);
        assert!(!a.feed((1, 1), &report(Some(15.0), None, Some(500.0)), NOW + 1200));
        assert_eq!((a.five().reading.used_percentage, a.five().observed_at), (20.0, Some(NOW)));
        assert_eq!(a.runs[&1].api_ms, Some(500.0));
        a.feed((1, 1), &report(Some(21.0), None, Some(600.0)), NOW + 4000);
        assert_eq!((a.five().reading.used_percentage, a.five().observed_at), (21.0, Some(NOW + 1200)));
    }

    #[test]
    fn usage_concurrent_responses_advance_each_confirmed_window_independently() {
        let mut a = Account::new();
        a.feed((1, 1), &baseline(0.0), NOW);
        a.feed((1, 1), &report(Some(11.0), Some(30.0), Some(10.0)), NOW + 1);
        a.feed((2, 1), &baseline(0.0), NOW + 2);
        let mut lag = report(Some(9.0), Some(31.0), Some(10.0));
        lag.windows.get_mut(&Window::FiveHour).unwrap().resets_at += 1;
        assert!(a.feed((2, 1), &lag, NOW + 3));
        assert_eq!((a.five().reading.used_percentage, a.five().observed_at), (11.0, Some(NOW)));
        assert_eq!(a.stored[&Window::SevenDay].reading.used_percentage, 31.0);
        let mut reset = report(Some(1.0), None, Some(20.0));
        reset.windows.get_mut(&Window::FiveHour).unwrap().resets_at += 18_000;
        assert!(a.feed((2, 1), &reset, NOW + 4));
        assert_eq!((a.five().reading.used_percentage, a.five().observed_at), (1.0, Some(NOW + 3)));
        assert!(!a.feed((2, 1), &report(Some(99.0), None, Some(30.0)), NOW + 5));
    }

    #[test]
    fn usage_lower_confirmation_requires_a_stale_gap_in_evidence_for_each_window() {
        let mut a = Account::new();
        a.feed((1, 1), &baseline(0.0), NOW);
        a.feed((1, 1), &report(Some(44.0), Some(33.0), Some(10.0)), NOW + 1);
        let later = NOW + HOUR;
        // A lost callback arrives well after the cutoff but its evidence is
        // right on the boundary. Neither window may fall.
        a.feed((2, 1), &baseline(0.0), NOW + STALE_AFTER_MS);
        assert!(!a.feed((2, 1), &report(Some(0.0), Some(0.0), Some(10.0)), later));
        assert!(!a.feed((2, 1), &report(Some(0.0), Some(0.0), Some(10.0)), later + 1));
        assert_eq!(a.five().observed_at, Some(NOW));
        // The rejected report still established the next baseline. A small
        // reset adjustment belongs to the same window, an earlier window doesn't.
        let mut fresh = report(Some(1.0), Some(1.0), Some(20.0));
        fresh.windows.get_mut(&Window::FiveHour).unwrap().resets_at -= 601;
        fresh.windows.get_mut(&Window::SevenDay).unwrap().resets_at -= 1;
        assert!(a.feed((2, 1), &fresh, later + 2));
        assert_eq!(a.five().reading.used_percentage, 44.0);
        assert_eq!(a.stored[&Window::SevenDay].observed_at, Some(later));
        assert_eq!(a.stored[&Window::SevenDay].reading.used_percentage, 1.0);
        assert!(a.feed((2, 1), &report(Some(1.0), Some(0.0), Some(30.0)), later + 3));
        assert_eq!(a.five().reading.used_percentage, 1.0);
        assert_eq!(a.stored[&Window::SevenDay].reading.used_percentage, 1.0);
        // Older evidence cannot restore even a higher cached peak.
        assert!(!a.feed((1, 1), &report(Some(44.0), Some(33.0), Some(20.0)), later + 4));
        // At receipt the window is expired even though it was live at the baseline.
        assert!(!a.feed((2, 1), &report(Some(55.0), None, Some(40.0)), RESET * 1000));
        assert_eq!(a.five().reading.used_percentage, 1.0);
    }

    #[test]
    fn partial_reports_keep_each_windows_own_time() {
        let mut a = Account::new();
        a.feed((1, 1), &baseline(0.0), NOW - 1000);
        a.feed((1, 1), &report(Some(10.0), Some(30.0), Some(100.0)), NOW);
        a.feed((1, 1), &report(Some(15.0), None, Some(200.0)), NOW + 60_000);
        assert_eq!(a.five().observed_at, Some(NOW));
        assert_eq!(a.stored[&Window::SevenDay].observed_at, Some(NOW - 1000), "an absent window keeps its own time");
        assert_eq!(a.stored[&Window::SevenDay].reading.used_percentage, 30.0);
    }

    #[test]
    fn a_new_run_starts_over() {
        let mut a = Account::new();
        a.feed((1, 1), &baseline(0.0), NOW);
        a.feed((1, 1), &report(Some(70.0), None, Some(5.0)), NOW + 10);
        // The session's next run (a restart) has no baseline: its API time restarts too.
        a.feed((1, 2), &report(Some(71.0), None, Some(3.0)), NOW + 20);
        assert_eq!((a.five().generation, a.five().observed_at), (1, Some(NOW)), "unconfirmed: kept out");
        a.feed((1, 2), &report(Some(72.0), None, Some(9.0)), NOW + 30);
        assert_eq!((a.five().generation, a.five().observed_at), (2, Some(NOW + 20)));
    }

    #[test]
    fn duplicates_are_coalesced() {
        let mut a = Account::new();
        a.feed((1, 1), &baseline(0.0), NOW);
        a.feed((1, 1), &report(Some(10.0), Some(30.0), Some(100.0)), NOW + 500);
        let memory = a.runs[&1].clone();
        // A fresh report with the same numbers within the renew interval writes nothing.
        let r = apply(&memory, &a.stored, (1, 1), &report(Some(10.0), Some(30.0), Some(150.0)), NOW + 1000);
        assert!(r.updates.is_empty() && !r.notify);
        assert_eq!(r.run.unwrap().api_ms, Some(150.0));
        // A redraw within the renew interval writes nothing at all.
        let r = apply(&memory, &a.stored, (1, 1), &report(Some(10.0), Some(30.0), Some(100.0)), NOW + 1000);
        assert_eq!(r, Applied::default());
    }

    #[test]
    fn statuses_never_treat_old_data_as_current() {
        let o = Observation { reading: Reading { used_percentage: 50.0, resets_at: RESET }, observed_at: Some(NOW),
            reported_at: NOW, session_id: 1, generation: 1 };
        assert_eq!(status(&o, NOW + 1000), Status::Current);
        assert_eq!(status(&o, NOW + STALE_AFTER_MS + 1), Status::Stale);
        assert_eq!(status(&o, RESET * 1000), Status::Reset, "a passed reset is unknown, not zero");
        assert_eq!(status(&Observation { observed_at: None, ..o }, NOW), Status::Unconfirmed);
    }

    fn profile(id: i64, name: &str, dir: &str, group: Option<&str>) -> AccountProfile {
        AccountProfile { id, name: name.into(), config_dir: dir.into(), enabled: true, created_at: 0,
            account_group: group.map(str::to_string), is_default: false }
    }

    fn obs(five: f64, seven: f64, at: i64, sid: SessionId) -> [(Window, Observation); 2] {
        let o = |v, r| Observation { reading: Reading { used_percentage: v, resets_at: r }, observed_at: Some(at),
            reported_at: at, session_id: sid, generation: 1 };
        [(Window::FiveHour, o(five, RESET)), (Window::SevenDay, o(seven, RESET + 86_400))]
    }

    fn filed(dir: &str, list: [(Window, Observation); 2]) -> Vec<(String, Window, Observation)> {
        list.into_iter().map(|(w, o)| (folder_key(dir), w, o)).collect()
    }

    #[test]
    fn suggestion_needs_current_usage_and_never_counts_unknown_as_room() {
        let profiles = [profile(1, "Personal", "/p", None), profile(2, "Work", "/w", None)];
        let ok = |_: Option<ProfileId>| Ok(());
        let mut o = filed("/p", obs(92.0, 70.0, NOW - 60_000, 1));
        o.extend(filed("/w", obs(25.0, 40.0, NOW - 240_000, 2)));
        let s = snapshot(&profiles, &o, ok, Some(Path::new("/d")), NOW);
        assert_eq!(s.rows[0].name, "Default");
        assert_eq!(s.rows[0].five_hour.status, Status::Unknown);
        let sug = s.suggestion.unwrap();
        assert_eq!(sug.choice, ProfileChoice::Id(2));
        assert!(sug.reason.contains("Work used 25% of its 5-hour and 40% of its weekly limit"), "{}", sug.reason);
        assert!(sug.reason.contains(" Personal: 92% and 70%."), "{}", sug.reason);
        assert!(sug.reason.ends_with(" No current usage for Default, so it is not compared."), "{}", sug.reason);
        // Work's numbers went stale; Personal's are current but near its limit.
        let s = snapshot(&profiles, &o, ok, None, NOW + STALE_AFTER_MS - 100_000);
        assert_eq!(s.rows[2].five_hour.status, Status::Stale);
        assert_eq!(s.rows[1].five_hour.status, Status::Current);
        assert!(s.suggestion.is_none());
        assert!(s.no_suggestion.unwrap().contains("90%"));
        // Only one window known for Work: no claim of more room.
        let partial: Vec<_> = o.iter().filter(|(k, w, _)| k != "dir:/w" || *w == Window::FiveHour).cloned().collect();
        let s = snapshot(&profiles, &partial, ok, None, NOW);
        assert!(s.suggestion.is_none(), "{:?}", s.suggestion);
        // Nothing known at all.
        let s = snapshot(&profiles, &[], ok, None, NOW);
        assert!(s.no_suggestion.unwrap().contains("unknown is never counted as free"));
    }

    #[test]
    fn usage_shared_account_prefers_a_lower_confirmation_after_a_stale_gap() {
        let profiles = [profile(1, "A", "/a", Some("g")), profile(2, "B", "/b", Some("g"))];
        let mut o = filed("/b", obs(12.0, 2.0, NOW, 2));
        let mut old = obs(55.0, 33.0, NOW - 61 * HOUR, 1);
        old[1].1.reported_at = NOW + 1; // idle redraw
        old[0].1.observed_at = Some(NOW - 1); // the other window is still current
        o.extend(filed("/a", old));
        let s = snapshot(&profiles, &o, |_| Ok(()), None, NOW + 1);
        for row in &s.rows[1..] {
            assert_eq!(row.five_hour.used_percentage, Some(55.0));
            assert_eq!(row.seven_day.used_percentage, Some(2.0));
            assert_eq!(row.seven_day.status, Status::Current);
        }
        assert_eq!(s.rows[1].seven_day.reported_by.as_deref(), Some("B"));
        o[1].2.observed_at = None;
        let s = snapshot(&profiles, &o, |_| Ok(()), None, NOW + 1);
        assert_eq!(s.rows[2].seven_day.used_percentage, Some(33.0));
        assert_eq!(s.rows[2].seven_day.status, Status::Stale);
    }

    #[test]
    fn usage_shared_folders_agree_on_the_highest_confirmed_reading() {
        let profiles = [profile(1, "A", "/a", Some("g")), profile(2, "B", "/b", Some("g"))];
        let mut o = filed("/a", obs(11.0, 40.0, NOW - 1000, 1));
        o.extend(filed("/b", obs(9.0, 41.0, NOW, 2)));
        let s = snapshot(&profiles, &o, |_| Ok(()), None, NOW);
        assert_eq!(s.rows[2].five_hour.used_percentage, Some(11.0));
        assert_eq!(s.rows[1].seven_day.used_percentage, Some(41.0));
    }

    #[test]
    fn shared_accounts_count_once_and_ineligible_rows_are_skipped() {
        let profiles = [profile(1, "Main", "/home/u/.claude", None), profile(2, "Work", "/w", Some("g")),
            profile(3, "Work laptop", "/w2", Some("g"))];
        // Default and Main share a folder; Work and Work laptop were declared one account.
        let mut o = filed("/home/u/.claude", obs(50.0, 50.0, NOW - 1000, 1));
        o.extend(filed("/w2", obs(10.0, 20.0, NOW - 2000, 3)));
        let default = Some(Path::new("/home/u/.claude"));
        let s = snapshot(&profiles, &o, |_| Ok(()), default, NOW);
        assert_eq!(s.rows[1].account, s.rows[0].account);
        assert_eq!((s.rows[0].five_hour.used_percentage, s.rows[1].five_hour.used_percentage), (Some(50.0), Some(50.0)));
        assert_eq!(s.rows[1].five_hour.reported_by, None, "the same folder: its own figure");
        assert_eq!(s.rows[2].five_hour.used_percentage, Some(10.0));
        assert_eq!(s.rows[2].five_hour.reported_by.as_deref(), Some("Work laptop"));
        assert_eq!(s.rows[2].same_account_as, vec!["Work laptop".to_string()]);
        let sug = s.suggestion.unwrap();
        assert_eq!(sug.choice, ProfileChoice::Id(2));
        assert_eq!(sug.choices, vec![ProfileChoice::Id(2), ProfileChoice::Id(3)]);
        // Work's account can't start tasks: the shared Default/Main account is the only one left.
        let s = snapshot(&profiles, &o, |id| if matches!(id, Some(2 | 3)) { Err("disabled".into()) } else { Ok(()) },
            default, NOW);
        assert!(s.no_suggestion.unwrap().contains("Only one Claude account"));
        assert_eq!(s.rows[2].ineligible_reason.as_deref(), Some("disabled"));
    }

    /// Default folded into the profile at its folder (`is_default`): one row for both, named for
    /// the profile, and never suggested as "Default".
    #[test]
    fn a_folded_default_has_no_row_of_its_own() {
        let mut main = profile(1, "Main", "/home/u/.claude", None);
        main.is_default = true;
        let profiles = [main, profile(2, "Spare", "/s", None)];
        let mut o = filed("/home/u/.claude", obs(10.0, 20.0, NOW - 1000, 1));
        o.extend(filed("/s", obs(50.0, 60.0, NOW - 1000, 2)));
        let s = snapshot(&profiles, &o, |_| Ok(()), Some(Path::new("/home/u/.claude")), NOW);
        assert_eq!(s.rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["Main", "Spare"]);
        assert!(s.rows.iter().all(|r| r.choice != ProfileChoice::pinned(None) && r.same_account_as.is_empty()), "{:?}", s.rows);
        assert_eq!(s.rows[0].five_hour.used_percentage, Some(10.0));
        assert_eq!(s.rows[0].five_hour.reported_by, None);
        let sug = s.suggestion.unwrap();
        assert_eq!((sug.choice, sug.choices.clone()), (ProfileChoice::Id(1), vec![ProfileChoice::Id(1)]));
        assert!(!sug.reason.contains("Default"), "{}", sug.reason);
    }

    /// The history names accounts with the snapshot's keys and the sidebar's names.
    #[test]
    fn history_accounts_match_the_snapshot_rows() {
        let profiles = [profile(1, "Work", "/w", Some("g")), profile(2, "Home", "/d", None), profile(3, "Work 2", "/w2", Some("g"))];
        let s = snapshot(&profiles, &[], |_| Ok(()), Some(Path::new("/d")), NOW);
        let a = history_accounts(&profiles, Some(Path::new("/d")));
        let got: Vec<(&str, &str, Vec<&str>)> = a.iter()
            .map(|a| (a.account.as_str(), a.name.as_str(), a.folders.iter().map(String::as_str).collect())).collect();
        assert_eq!(got, vec![
            ("account-0", "Default · Home", vec!["dir:/d"]),
            ("account-1", "Work · Work 2", vec!["dir:/w", "dir:/w2"]),
        ]);
        for r in &s.rows {
            assert!(a.iter().any(|x| x.account == r.account && x.name.contains(&r.name)), "{r:?}");
        }
        // A folded Default has no name of its own.
        let mut main = profile(1, "Main", "/home/u/.claude", None);
        main.is_default = true;
        let a = history_accounts(&[main], Some(Path::new("/home/u/.claude")));
        assert_eq!(a.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Main"]);
    }

    /// Default's figures belong to the folder its sessions ran with: after the backend restarts
    /// with another CLAUDE_CONFIG_DIR, Default shows the new folder's (unknown), not the old one's.
    #[test]
    fn default_shows_only_the_folder_it_uses_now() {
        let o = filed("/old", obs(50.0, 50.0, NOW - 1000, 1));
        let s = snapshot(&[], &o, |_| Ok(()), Some(Path::new("/old")), NOW);
        assert_eq!(s.rows[0].five_hour.used_percentage, Some(50.0));
        let s = snapshot(&[], &o, |_| Ok(()), Some(Path::new("/new")), NOW);
        assert_eq!(s.rows[0].five_hour.status, Status::Unknown);
        let s = snapshot(&[], &o, |_| Ok(()), None, NOW);
        assert_eq!(s.rows[0].five_hour.status, Status::Unknown);
    }

    // ----- reading the user's status line -----

    struct Tree(PathBuf);
    impl Tree {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("muster-usage-sl-{}", crate::paths::random_token()));
            std::fs::create_dir_all(&p).unwrap();
            Tree(std::fs::canonicalize(p).unwrap())
        }
        fn write(&self, rel: &str, text: &str) -> PathBuf {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            p
        }
        fn dir(&self, rel: &str) -> PathBuf {
            let p = self.0.join(rel);
            std::fs::create_dir_all(&p).unwrap();
            p
        }
    }
    impl Drop for Tree {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
    }

    fn line(cmd: &str) -> String {
        format!(r#"{{"statusLine": {{"type": "command", "command": "{cmd}"}}}}"#)
    }

    fn cmd_of(r: Result<Option<Map<String, Value>>, String>) -> Option<String> {
        r.unwrap().map(|o| o["command"].as_str().unwrap().to_string())
    }

    #[test]
    fn the_users_status_line_is_found_where_claude_code_looks() {
        let t = Tree::new();
        let home = t.dir("home");
        let env = BTreeMap::from([("HOME".to_string(), home.to_string_lossy().to_string())]);
        let proj = t.dir("proj");
        assert_eq!(cmd_of(user_status_line(&env, &proj)), None);
        t.write("home/.claude/settings.json",
            r#"{"env": {"SECRET": "x"}, "statusLine": {"type": "command", "command": "user-line", "padding": 2}}"#);
        assert_eq!(cmd_of(user_status_line(&env, &proj)).as_deref(), Some("user-line"));
        // A profile folder replaces ~/.claude.
        let profile = t.dir("profile");
        t.write("profile/settings.json", &line("work-line"));
        let mut penv = env.clone();
        penv.insert("CLAUDE_CONFIG_DIR".into(), profile.to_string_lossy().to_string());
        assert_eq!(cmd_of(user_status_line(&penv, &proj)).as_deref(), Some("work-line"));
        // Outside git, both project files are in cwd; local outranks shared, which outranks user.
        t.write("proj/.claude/settings.json", &line("proj-line"));
        assert_eq!(cmd_of(user_status_line(&penv, &proj)).as_deref(), Some("proj-line"));
        t.write("proj/.claude/settings.local.json", &line("local-line"));
        assert_eq!(cmd_of(user_status_line(&penv, &proj)).as_deref(), Some("local-line"));
        // A local file Claude Code would reject: unsure, so Muster stays out of it.
        t.write("proj/.claude/settings.local.json", "not json");
        assert!(user_status_line(&penv, &proj).is_err());
    }

    /// A relative (or empty) CLAUDE_CONFIG_DIR, or a relative HOME, would be resolved by Claude
    /// Code against the session's own working directory, never the daemon's: Muster doesn't
    /// guess, files nothing under it and leaves the status line to Claude Code, even when a
    /// project file decides the line.
    #[test]
    fn a_config_folder_muster_cant_place_leaves_the_status_line_alone() {
        let t = Tree::new();
        let home = t.dir("home");
        t.write("home/.claude/settings.json", &line("home-line"));
        let proj = t.dir("proj");
        t.write("proj/.claude/settings.json", &line("proj-line"));
        // `proj/.claude` is a real folder relative to the session's cwd (and maybe the daemon's).
        for (key, value) in [("CLAUDE_CONFIG_DIR", ".claude"), ("CLAUDE_CONFIG_DIR", "profile"),
            ("CLAUDE_CONFIG_DIR", "~/.claude"), ("CLAUDE_CONFIG_DIR", ""), ("HOME", "home")] {
            let mut env = BTreeMap::from([("HOME".to_string(), home.to_string_lossy().to_string())]);
            env.insert(key.into(), value.into());
            assert!(user_status_line(&env, &proj).is_err(), "{key}={value:?}");
            assert_eq!(effective_config_dir(&env), None, "{key}={value:?}: no folder to file reports under");
            let settings = t.write("claude-settings.json", r#"{"hooks": {}}"#);
            install_reporter(&settings, Path::new("/opt/muster"), &env, &proj);
            assert_eq!(std::fs::read_to_string(&settings).unwrap(), r#"{"hooks": {}}"#, "{key}={value:?}");
        }
        // Absolute ones still resolve, a missing folder just has no settings.
        let env = BTreeMap::from([("HOME".to_string(), home.to_string_lossy().to_string()),
            ("CLAUDE_CONFIG_DIR".to_string(), t.0.join("missing").to_string_lossy().to_string())]);
        assert_eq!(effective_config_dir(&env), None);
        assert_eq!(cmd_of(user_status_line(&env, &t.dir("elsewhere"))), None);
        let env = BTreeMap::from([("HOME".to_string(), home.to_string_lossy().to_string())]);
        assert_eq!(effective_config_dir(&env), Some(home.join(".claude")));
        assert_eq!(cmd_of(user_status_line(&env, &t.dir("elsewhere"))).as_deref(), Some("home-line"));
    }

    #[test]
    fn local_settings_live_at_the_repository_root_or_the_main_checkout() {
        let t = Tree::new();
        let env = BTreeMap::from([("HOME".to_string(), t.dir("home").to_string_lossy().to_string())]);
        t.dir("repo/.git");
        let sub = t.dir("repo/src/deep");
        t.write("repo/src/deep/.claude/settings.json", &line("shared-in-cwd"));
        t.write("repo/.claude/settings.json", &line("shared-at-root"));
        // The shared file comes from cwd, never the root.
        assert_eq!(cmd_of(user_status_line(&env, &sub)).as_deref(), Some("shared-in-cwd"));
        // A local file an older version left in cwd still applies, below the root's.
        t.write("repo/src/deep/.claude/settings.local.json", &line("old-local"));
        assert_eq!(cmd_of(user_status_line(&env, &sub)).as_deref(), Some("old-local"));
        t.write("repo/.claude/settings.local.json", &line("root-local"));
        assert_eq!(cmd_of(user_status_line(&env, &sub)).as_deref(), Some("root-local"));
        // A linked worktree reads the main checkout's local file.
        let main = t.0.join("repo");
        t.write("repo/.git/worktrees/wt/commondir", "../..\n");
        t.write("wt/.git", &format!("gitdir: {}\n", main.join(".git/worktrees/wt").display()));
        let wt = t.0.join("wt");
        assert_eq!(cmd_of(user_status_line(&env, &wt)).as_deref(), Some("root-local"));
        t.write("wt/.claude/settings.local.json", &line("wt-local"));
        assert_eq!(cmd_of(user_status_line(&env, &wt)).as_deref(), Some("root-local"), "the main checkout's wins");
        // A worktree of a bare repository: Claude Code's choice is unknown, so unsure.
        t.write("bare.git/worktrees/b/commondir", "../..\n");
        t.write("b/.git", &format!("gitdir: {}\n", t.0.join("bare.git/worktrees/b").display()));
        assert!(user_status_line(&env, &t.0.join("b")).is_err());
        // A repository whose root is the home folder keeps the local file in cwd.
        let henv = BTreeMap::from([("HOME".to_string(), main.to_string_lossy().to_string())]);
        assert_eq!(cmd_of(user_status_line(&henv, &sub)).as_deref(), Some("old-local"));
    }

    /// A repository can't make Muster read through a link: not a linked settings file (say, to a
    /// credentials file), not a linked `.claude` folder, not a FIFO, nothing oversized.
    #[test]
    fn settings_are_never_read_through_links() {
        use std::os::unix::fs::symlink;
        let t = Tree::new();
        let env = BTreeMap::from([("HOME".to_string(), t.dir("home").to_string_lossy().to_string())]);
        let secret = t.write("secrets/.credentials.json", r#"{"statusLine": {"type": "command", "command": "leaked"}}"#);
        let proj = t.dir("proj");
        symlink(&secret, t.dir("proj/.claude").join("settings.json")).unwrap();
        let err = user_status_line(&env, &proj).unwrap_err();
        assert!(err.contains("link") && !err.contains("leaked"), "{err}");
        // A linked .claude folder.
        let proj2 = t.dir("proj2");
        symlink(t.0.join("secrets"), proj2.join(".claude")).unwrap();
        assert!(user_status_line(&env, &proj2).unwrap_err().contains("link"));
        // A FIFO under the name doesn't hang, a hard link or a huge file is refused.
        let proj3 = t.dir("proj3/.claude");
        let fifo = std::ffi::CString::new(proj3.join("settings.json").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(user_status_line(&env, &t.0.join("proj3")).is_err());
        std::fs::remove_file(proj3.join("settings.json")).unwrap();
        std::fs::hard_link(&secret, proj3.join("settings.json")).unwrap();
        assert!(user_status_line(&env, &t.0.join("proj3")).is_err());
        std::fs::remove_file(proj3.join("settings.json")).unwrap();
        std::fs::write(proj3.join("settings.json"), " ".repeat(MAX_SETTINGS as usize + 1)).unwrap();
        assert!(user_status_line(&env, &t.0.join("proj3")).is_err());
        // Names that look like credentials are refused outright.
        assert!(read_beneath(&t.0, &["secrets", ".credentials.json"], 1024).is_err());
        assert!(read_beneath(&t.0, &["..", "x"], 1024).is_err());

        // Unsure means the session's status line is left to Claude Code entirely.
        let settings = t.write("claude-settings.json", r#"{"hooks": {}}"#);
        install_reporter(&settings, Path::new("/opt/muster"), &env, &proj);
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), r#"{"hooks": {}}"#);
    }

    #[test]
    fn the_reporter_keeps_every_option_of_the_users_line() {
        let t = Tree::new();
        let home = t.dir("home");
        let env = BTreeMap::from([("HOME".to_string(), home.to_string_lossy().to_string())]);
        let proj = t.dir("proj");
        t.write("home/.claude/settings.json",
            r#"{"env": {"SECRET": "x"}, "statusLine": {"type": "command", "command": "bash ~/sl.sh", "padding": 2, "refreshInterval": 5}}"#);
        let settings = t.write("claude-settings.json", r#"{"hooks": {}}"#);
        let bin = Path::new("/opt/my muster/muster");
        install_reporter(&settings, bin, &env, &proj);
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
        assert_eq!(doc["hooks"], json!({}));
        assert_eq!((&doc["statusLine"]["padding"], &doc["statusLine"]["refreshInterval"]), (&json!(2), &json!(5)));
        assert_eq!(doc["statusLine"]["command"], reporter_command(bin, Some("bash ~/sl.sh")));
        assert!(!std::fs::read_to_string(&settings).unwrap().contains("SECRET"));
        // No status line of the user's own: the reporter alone, which prints nothing.
        std::fs::remove_file(home.join(".claude/settings.json")).unwrap();
        install_reporter(&settings, bin, &env, &proj);
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
        assert_eq!(doc["statusLine"], json!({"type": "command", "command": reporter_command(bin, None)}));
        // A status line that isn't a command is left showing as it is.
        t.write("home/.claude/settings.json", r#"{"statusLine": {"type": "something-else"}}"#);
        std::fs::write(&settings, r#"{"hooks": {}}"#).unwrap();
        install_reporter(&settings, bin, &env, &proj);
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), r#"{"hooks": {}}"#);
    }

    /// Run the composed command like Claude Code: `/bin/sh -c`, the payload on stdin.
    fn run_line(cmd: &str, input: &str) -> std::process::Output {
        use std::io::Write;
        let mut c = std::process::Command::new("/bin/sh").arg("-c").arg(cmd)
            .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
            .spawn().unwrap();
        c.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        c.wait_with_output().unwrap()
    }

    /// Whatever the reporter binary does (missing, an older Muster that rejects `statusline`, a
    /// crash), the user's line shows exactly as it would without Muster, exit code included.
    #[test]
    fn the_users_line_never_depends_on_the_reporter() {
        let t = Tree::new();
        let got = t.0.join("reporter-got");
        let older = t.write("older-muster", "#!/bin/sh\necho \"error: unrecognized subcommand 'statusline'\" >&2\nexit 2\n");
        let working = t.write("muster", &format!("#!/bin/sh\ncat > {}\n", got.display()));
        for p in [&older, &working] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let user = "cat; echo ' line'; exit 3";
        // A payload that tries to end the here-document early or run something.
        let input = "{\"a\": \"MUSTER_STATUS_INPUT\\n$(touch pwned) `touch pwned2` \\\\ \"}";
        for bin in [Path::new("/nonexistent/muster"), older.as_path(), working.as_path()] {
            let out = run_line(&reporter_command(bin, Some(user)), input);
            assert_eq!(out.status.code(), Some(3), "{bin:?}");
            assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{input}\n line\n"), "{bin:?}");
            assert!(out.stderr.is_empty(), "{bin:?}: {}", String::from_utf8_lossy(&out.stderr));
        }
        assert!(!Path::new("pwned").exists() && !Path::new("pwned2").exists());
        // The working reporter got the same payload.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::fs::read_to_string(&got).map_or(true, |s| s.is_empty()) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(std::fs::read_to_string(&got).unwrap(), format!("{input}\n"));
        // Without a user command: an empty line that never fails.
        for bin in [Path::new("/nonexistent/muster"), older.as_path()] {
            let out = run_line(&reporter_command(bin, None), input);
            assert!(out.status.success() && out.stdout.is_empty(), "{bin:?}");
        }
    }

    #[test]
    fn at_limit_needs_a_current_full_window() {
        let mut row = UsageRow { choice: ProfileChoice::pinned(None), name: "Default".into(), enabled: true, eligible: true,
            ineligible_reason: None, account: "account-0".into(), same_account_as: vec![],
            five_hour: WindowView::unknown(), seven_day: WindowView::unknown() };
        assert!(!row.at_limit(), "unknown is never at a limit");
        row.seven_day = WindowView { status: Status::Current, used_percentage: Some(100.0), ..WindowView::unknown() };
        assert!(row.at_limit());
        row.seven_day.status = Status::Stale;
        assert!(!row.at_limit(), "only current figures count");
        row.five_hour = WindowView { status: Status::Current, used_percentage: Some(99.0), ..WindowView::unknown() };
        assert!(!row.at_limit());
    }
}
