//! Usage over time: every reading of every usage window Muster sees, kept for [`KEEP_MS`], for
//! the Usage history window (`usage_history.get`, docs/ACCOUNT_PROFILES.md "Usage history").
//!
//! - Claude: each reading confirmed fresh (src/usage.rs: `observed_at` set), filed per
//!   configuration folder like the observations, in the same transaction. Unconfirmed figures
//!   are not history: nothing says when they were true.
//! - Codex: every `token_count` reading in the tails of its newest session logs
//!   (src/codex_usage.rs), read by [`spawn`]'s sampler every [`CODEX_EVERY`] and whenever a
//!   client reads `usage_history.get`, each dated by its own event.
//! - Antigravity: changes, up or down, and repeats that src/antigravity_usage.rs `merge` accepted
//!   as the newest quota. The chart draws them as stored.
//! - Earlier readings another tool logged on this machine ([`TapLogs`]): status-line logs of
//!   Claude's bars (which also cover sessions Muster didn't start) and a Codex readings cache,
//!   read on the same sampler from where the last read stopped.
//!
//! Elsewhere keep advances within a window and genuine resets. Claude confirmations are
//! evidence even on a flat line. Thin their repeats to [`HEARTBEAT_MS`] only
//! after reconciling the account. Only numbers and times are recorded.

use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;

use crate::hub::Hub;

/// Readings older than this are deleted (the retention loop in src/main.rs).
pub const KEEP_MS: i64 = 35 * 24 * 3600 * 1000;
/// An unchanged reading is stored again after this long.
pub const HEARTBEAT_MS: i64 = 10 * 60 * 1000;
/// How often the daemon reads Codex's logs for new readings.
const CODEX_EVERY: Duration = Duration::from_secs(5 * 60);

/// One reading of one window of one account.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// "claude", "codex" or "antigravity".
    pub tool: &'static str,
    /// Claude: the folder key (`dir:<path>`); Codex: "codex"; Antigravity: the pool id.
    pub account: String,
    pub window_minutes: i64,
    /// Unix ms the reading was true.
    pub at: i64,
    pub used: f64,
    /// Unix s; None when no window is running (an unused Antigravity pool) or unknown.
    pub resets_at: Option<i64>,
}

/// One reading as a client gets it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Point {
    pub at: i64,
    pub used: f64,
    pub resets_at: Option<i64>,
}

/// Reset times this close (seconds) identify one window even across different clients.
pub const SAME_WINDOW_S: u64 = 600;

#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    Stale,
    Repeat,
    Advance,
}

impl Point {
    /// A plan change can reduce Claude's percentage without moving the reset. Require
    /// a full stale interval between confirmed observation times. Callback arrival,
    /// cached redraws and tap timestamps cannot establish that gap.
    pub fn confirmed_claude_change(self, previous: Option<Self>) -> Change {
        if let Some(old) = previous
            && self.at.saturating_sub(old.at) > crate::usage::STALE_AFTER_MS
            && let (Some(a), Some(b)) = (old.resets_at, self.resets_at)
            && a.abs_diff(b) <= SAME_WINDOW_S && self.used < old.used
        {
            return self.change(None);
        }
        self.change(previous)
    }

    /// Both in one window, or both with none running.
    pub fn same_window(self, other: Self) -> bool {
        match (self.resets_at, other.resets_at) {
            (Some(a), Some(b)) => a.abs_diff(b) <= SAME_WINDOW_S,
            (None, None) => true,
            _ => false,
        }
    }

    /// The same figure in the same window.
    pub fn repeats(self, other: Self) -> bool {
        self.used == other.used && self.same_window(other)
    }

    /// Compare a report at its own timestamp (including historical imports). A running
    /// window can only gain usage. A missing reset can describe an unused pool after
    /// expiry, or an unknown period, so it cannot displace a running window.
    pub fn change(self, previous: Option<Self>) -> Change {
        use Change::*;
        if self.resets_at.is_some_and(|r| r <= self.at.div_euclid(1000)) {
            return Stale;
        }
        let Some(old) = previous else { return Advance };
        if self.at < old.at {
            return Stale;
        }
        match (old.resets_at, self.resets_at) {
            (Some(a), Some(b)) if a.abs_diff(b) <= SAME_WINDOW_S => {
                if self.used < old.used { Stale } else if self.used == old.used { Repeat } else { Advance }
            }
            (Some(a), Some(b)) if b < a => Stale,
            (Some(a), None) if a > self.at.div_euclid(1000) => Stale,
            (None, None) if self.used == old.used => Repeat,
            _ => Advance,
        }
    }

    pub fn worth_storing(self, previous: Option<Self>) -> bool {
        if previous.is_some_and(|p| self.at <= p.at) {
            return false;
        }
        match self.change(previous) {
            Change::Stale => false,
            Change::Repeat => previous.is_some_and(|p| self.at.abs_diff(p.at) >= HEARTBEAT_MS as u64),
            Change::Advance => true,
        }
    }
}

impl Sample {
    pub fn point(&self) -> Point {
        Point { at: self.at, used: self.used, resets_at: self.resets_at }
    }
}

pub fn claude_sample(folder_key: &str, window: crate::usage::Window, o: &crate::usage::Observation) -> Option<Sample> {
    let at = o.observed_at?;
    let window_minutes = match window {
        crate::usage::Window::FiveHour => 300,
        crate::usage::Window::SevenDay => 10080,
    };
    Some(Sample { tool: "claude", account: folder_key.to_string(), window_minutes, at,
        used: o.reading.used_percentage, resets_at: Some(o.reading.resets_at) })
}

pub fn codex_samples(u: &crate::codex_usage::CodexUsage) -> Vec<Sample> {
    u.windows.iter()
        .map(|w| Sample { tool: "codex", account: "codex".into(), window_minutes: w.window_minutes, at: w.observed_at,
            used: w.used_percentage, resets_at: w.resets_at })
        .collect()
}

/// A refusal at Codex's usage limit as a reading: the window that ran out at 100% when Codex
/// refused (`CodexLimit::window_minutes`), so the history agrees with the sidebar.
pub fn codex_limit_sample(u: &crate::codex_usage::CodexUsage) -> Option<Sample> {
    let l = u.limit.as_ref()?;
    let w = u.windows.iter().find(|w| Some(w.window_minutes) == l.window_minutes)?;
    Some(Sample { tool: "codex", account: "codex".into(), window_minutes: w.window_minutes, at: l.at, used: 100.0,
        resets_at: w.resets_at })
}

pub fn antigravity_samples(report: &[crate::antigravity_usage::Reported], now: i64) -> Vec<Sample> {
    report.iter().filter_map(|r| {
        let (_, pool, minutes) = crate::antigravity_usage::BUCKETS.iter().find(|(id, _, _)| *id == r.bucket)?;
        Some(Sample { tool: "antigravity", account: (*pool).into(), window_minutes: *minutes, at: now,
            used: r.used_percentage, resets_at: r.resets_at })
    }).collect()
}

/// One window of one account over time.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Series {
    /// The sidebar row's key: a Claude snapshot row's `account`, "codex", or
    /// "antigravity:<pool>".
    pub key: String,
    pub tool: &'static str,
    pub name: String,
    pub window_minutes: i64,
    /// Oldest first; the first may be from before `since` (where the line enters the chart).
    pub points: Vec<Point>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct History {
    pub now: i64,
    pub since: i64,
    pub series: Vec<Series>,
}

/// A stored row: (tool, account, window_minutes, point, confirmed by Claude API time).
pub type Row = (String, String, i64, Point, bool);

/// Tap logs can fill the gap before live coverage, but a redraw may carry a
/// pre-change peak even days later. Check both neighbours in observation order.
pub fn claude_backfill(p: Point, live: &[Point]) -> bool {
    let i = live.partition_point(|q| q.at < p.at);
    if i > 0 {
        let (Some(prev), Some(reset)) = (live[i - 1].resets_at, p.resets_at) else { return false };
        if prev > p.at.div_euclid(1000) || reset <= prev.saturating_add(SAME_WINDOW_S as i64) {
            return false;
        }
    }
    // Leave room for the confirmed point itself, including its heartbeat.
    live.get(i).is_none_or(|next| next.worth_storing(Some(p)))
}

/// Group stored rows into series: Claude accounts in the snapshot's order (rows of folders no
/// account uses now are left out, as the snapshot leaves them out), then Codex, then the
/// Antigravity pools. Shortest window first within an account.
pub fn build(rows: &[Row], claude: &[crate::usage::HistoryAccount], now: i64, since: i64) -> History {
    let mut series: Vec<Series> = Vec::new();
    let mut push = |key: String, tool: &'static str, name: String, pick: &dyn Fn(&Row) -> bool| {
        let mut windows: Vec<i64> = rows.iter().filter(|r| pick(r)).map(|r| r.2).collect();
        windows.sort_unstable();
        windows.dedup();
        for w in windows {
            // Different Claude folders can belong to one account. Reconcile again after
            // grouping, including their entry points, before taking the last one before since.
            let mut readings: Vec<_> = rows.iter().filter(|r| r.2 == w && pick(r)).collect();
            readings.sort_by_key(|r| r.3.at);
            // Only accepted confirmations delimit gaps available to taps. A
            // lagging folder's rejected window must never reopen such a gap.
            let mut live = Vec::new();
            if tool == "claude" {
                readings.retain(|r| {
                    if !r.4 { return true; }
                    if r.3.confirmed_claude_change(live.last().copied()) == Change::Stale {
                        return false;
                    }
                    live.push(r.3);
                    true
                });
                readings.retain(|r| r.4 || claude_backfill(r.3, &live));
            }
            // The last accepted evidence and the last plotted heartbeat can
            // have different observation and reset times.
            let mut previous = None;
            let mut points: Vec<Point> = Vec::new();
            for &(_, _, _, p, confirmed) in readings {
                let change = if confirmed {
                    p.confirmed_claude_change(previous)
                } else if tool == "antigravity" {
                    // Stored only once shown to be the newest quota, lower or not.
                    if previous.is_some_and(|q| p.repeats(q)) { Change::Repeat } else { Change::Advance }
                } else {
                    p.change(previous)
                };
                if change == Change::Stale {
                    continue;
                }
                previous = Some(p);
                if let Some(last) = points.last_mut() {
                    // The chart drops to zero at a reset. Don't draw a gap if the
                    // same window was still running just after its estimated end.
                    if let (Some(a), Some(b)) = (last.resets_at, p.resets_at)
                        && a.abs_diff(b) <= SAME_WINDOW_S && a <= p.at.div_euclid(1000) {
                        last.resets_at = Some(b);
                    }
                    if p.at < since || last.at == p.at {
                        points.pop();
                    } else if change == Change::Repeat && p.at.abs_diff(last.at) < HEARTBEAT_MS as u64
                        && (!confirmed || last.resets_at == p.resets_at) {
                        continue;
                    }
                }
                points.push(p);
            }
            series.push(Series { key: key.clone(), tool, name: name.clone(), window_minutes: w, points });
        }
    };
    for a in claude {
        push(a.account.clone(), "claude", a.name.clone(), &|r| r.0 == "claude" && a.folders.contains(&r.1));
    }
    push("codex".into(), "codex", "Codex".into(), &|r| r.0 == "codex");
    for (pool, name) in crate::antigravity_usage::POOLS {
        push(format!("antigravity:{pool}"), "antigravity", format!("Antigravity {name}"),
            &|r| r.0 == "antigravity" && r.1 == *pool);
    }
    History { now, since, series }
}

// ----- readings logged by another tool -----

/// Status-line reading logs another tool may keep on this machine: a folder directly under
/// `$XDG_STATE_HOME` (default `~/.local/state`) holding
/// - `claude-bar.jsonl` (the `~/.claude` folder's status line) and `claude-bar-<profile>.jsonl`
///   (another folder's: its last path segment, leading dots dropped, bytes outside
///   `[A-Za-z0-9._-]` as `_`), one line per change:
///   `{"at": <Unix s>, "rate_limits": {"five_hour"|"seven_day": {"used_percentage", "resets_at"}},
///   "account": "<login id>"}`;
/// - optionally `cache/codex-readings.jsonl`: `[<Unix s>, "5h"|"7d", <used %>, <resets_at s>, ...]`.
///
/// A folder's login can change, so a line is filed under the folder whose own log's newest line
/// carries the same login id (a line without one, under its own log's folder; a login no folder
/// has now, nowhere). The login id only matches lines up: it is never stored or shown.
#[derive(Debug, Clone, PartialEq)]
pub struct TapLogs {
    pub dir: std::path::PathBuf,
}

/// The tap log file name for configuration folder `folder` (see [`TapLogs`]).
pub fn tap_file_name(folder: &std::path::Path, default_claude: &std::path::Path) -> String {
    if folder == default_claude {
        return "claude-bar.jsonl".into();
    }
    let seg = folder.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let seg: String = seg.trim_start_matches('.').bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-' { b as char } else { '_' })
        .collect();
    format!("claude-bar-{}.jsonl", if seg.is_empty() { "_".into() } else { seg })
}

/// Every folder directly under `state_home` holding a `claude-bar*.jsonl`.
pub fn find_tap_logs(state_home: &std::path::Path) -> Vec<TapLogs> {
    let mut out: Vec<TapLogs> = std::fs::read_dir(state_home).into_iter().flatten().flatten()
        .map(|e| e.path())
        .filter(|d| d.is_dir() && !d.is_symlink())
        // A copy someone kept ("<name>.bak-<date>") repeats its source.
        .filter(|d| !d.file_name().is_some_and(|n| n.to_string_lossy().contains(".bak")))
        .filter(|d| std::fs::read_dir(d).into_iter().flatten().flatten().any(|f| is_tap_file(&f.file_name().to_string_lossy())))
        .map(|dir| TapLogs { dir })
        .collect();
    out.sort_by(|a, b| a.dir.cmp(&b.dir));
    out
}

fn is_tap_file(name: &str) -> bool {
    name.starts_with("claude-bar") && name.ends_with(".jsonl")
}

/// One Claude tap line: Unix ms, login id, and each window's (used, resets_at s).
#[derive(Debug, Clone, PartialEq)]
pub struct TapLine {
    pub at: i64,
    pub account: Option<String>,
    pub windows: Vec<(i64, f64, i64)>,
}

pub fn parse_tap_line(line: &str) -> Option<TapLine> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let at = v.get("at")?.as_f64().filter(|a| a.is_finite() && *a > 0.0)?;
    let rl = v.get("rate_limits")?;
    let windows: Vec<(i64, f64, i64)> = [("five_hour", 300), ("seven_day", 10080)].iter().filter_map(|(k, m)| {
        let w = rl.get(*k)?;
        let used = w.get("used_percentage").or_else(|| w.get("used_percent"))?.as_f64()
            .filter(|u| u.is_finite() && (0.0..=100.0).contains(u))?;
        let resets = w.get("resets_at")?.as_i64().filter(|r| *r > 0)?;
        Some((*m, used, resets))
    }).collect();
    if windows.is_empty() {
        return None;
    }
    let account = v.get("account").and_then(|a| a.as_str()).filter(|a| !a.is_empty()).map(str::to_string);
    Some(TapLine { at: (at * 1000.0) as i64, account, windows })
}

/// One Codex readings-cache row as a sample.
pub fn parse_codex_reading(line: &str) -> Option<Sample> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let a = v.as_array()?;
    let at = a.first()?.as_f64().filter(|t| t.is_finite() && *t > 0.0)?;
    let window_minutes = match a.get(1)?.as_str()? { "5h" => 300, "7d" => 10080, _ => return None };
    let used = a.get(2)?.as_f64().filter(|u| u.is_finite() && (0.0..=100.0).contains(u))?;
    let resets_at = a.get(3).and_then(|r| r.as_i64()).filter(|r| *r > 0);
    Some(Sample { tool: "codex", account: "codex".into(), window_minutes, at: (at * 1000.0) as i64, used, resets_at })
}

/// Where each log's last read stopped (`runtime_state` [`IMPORT_STATE_KEY`]), and the folders
/// the lines were filed for. With other folders, everything is read again from the start (the
/// store ignores readings it already has), so a folder added later gets its earlier readings.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ImportState {
    pub offsets: std::collections::BTreeMap<String, Cursor>,
    pub folders: Vec<String>,
    /// Per series ("tool|account|window_minutes"): its newest window's highest figure ([`thin`]).
    pub peaks: std::collections::BTreeMap<String, Peak>,
}

/// A read position in one file: the byte just past its last whole line read, in the file with
/// that identity (device and inode: a file replaced under the same name is read from the start).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Cursor {
    pub offset: u64,
    pub file: String,
}

pub const IMPORT_STATE_KEY: &str = "usage-import";

/// A regular file at `path` (never a link, a pipe or a device), open for reading.
fn open_regular(path: &std::path::Path) -> Option<(std::fs::File, std::fs::Metadata)> {
    use std::os::unix::fs::OpenOptionsExt;
    if !std::fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    // O_NONBLOCK: something swapped in between the check and the open never blocks the read.
    let f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW).open(path).ok()?;
    let m = f.metadata().ok()?;
    m.is_file().then_some((f, m))
}

/// The whole lines of `path` after `cursor`, and the cursor after the last of them. Another
/// file under that name, or one shorter than the cursor, is read from the start.
pub fn read_new_lines(path: &std::path::Path, cursor: Option<&Cursor>) -> Option<(String, Cursor)> {
    use std::io::{Read, Seek, SeekFrom};
    use std::os::unix::fs::MetadataExt;
    let (mut f, m) = open_regular(path)?;
    let len = m.len();
    let file = format!("{}:{}", m.dev(), m.ino());
    let from = match cursor {
        Some(c) if c.file == file && c.offset <= len => c.offset,
        _ => 0,
    };
    f.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = Vec::new();
    f.take(len - from).read_to_end(&mut buf).ok()?;
    let whole = buf.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    buf.truncate(whole);
    Some((String::from_utf8_lossy(&buf).into_owned(), Cursor { offset: from + whole as u64, file }))
}

/// The login id on the newest line of a tap log (its folder's login now).
pub fn newest_account(path: &std::path::Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let (mut f, m) = open_regular(path)?;
    f.seek(SeekFrom::Start(m.len().saturating_sub(16 * 1024))).ok()?;
    let mut buf = Vec::new();
    f.take(16 * 1024).read_to_end(&mut buf).ok()?;
    String::from_utf8_lossy(&buf).lines().rev().filter_map(parse_tap_line).find_map(|l| l.account)
}

/// Read what the tap logs gained since the last read: samples to store (dated from `kept_from`
/// to a few minutes past `now`: a later date is no reading) and the new read positions.
/// `folders`: every configuration folder Muster knows (canonical), with its folder key;
/// `default_claude`: `~/.claude`, canonical (its log has no profile suffix).
pub fn read_tap_logs(logs: &[TapLogs], folders: &[(std::path::PathBuf, String)], default_claude: &std::path::Path,
    state: &ImportState, kept_from: i64, now: i64) -> (Vec<Sample>, ImportState) {
    let keys: Vec<String> = folders.iter().map(|(_, k)| k.clone()).collect();
    let fresh = ImportState { folders: keys.clone(), ..Default::default() };
    let state = if state.folders == keys { state } else { &fresh };
    let mut next = state.clone();
    let mut samples = Vec::new();
    let dated = |at: i64| at >= kept_from && at <= now + 5 * 60_000;
    for log in logs {
        // Each folder's log, and the login it holds now.
        let own: Vec<(String, std::path::PathBuf, Option<String>)> = folders.iter().map(|(folder, key)| {
            let file = log.dir.join(tap_file_name(folder, default_claude));
            let account = newest_account(&file);
            (key.clone(), file, account)
        }).collect();
        let files = std::fs::read_dir(&log.dir).into_iter().flatten().flatten()
            .map(|e| e.path())
            .filter(|p| is_tap_file(&p.file_name().unwrap_or_default().to_string_lossy()));
        for file in files {
            let id = file.to_string_lossy().into_owned();
            let Some((text, cursor)) = read_new_lines(&file, state.offsets.get(&id)) else { continue };
            next.offsets.insert(id, cursor);
            let own_key = own.iter().find(|(_, f, _)| *f == file).map(|(k, _, _)| k.clone());
            for line in text.lines().filter_map(parse_tap_line).filter(|l| dated(l.at)) {
                let key = match &line.account {
                    Some(a) => own.iter().find(|(_, _, now)| now.as_deref() == Some(a.as_str())).map(|(k, _, _)| k.clone()),
                    None => own_key.clone(),
                };
                let Some(key) = key else { continue };
                for (minutes, used, resets) in &line.windows {
                    samples.push(Sample { tool: "claude", account: key.clone(), window_minutes: *minutes, at: line.at,
                        used: *used, resets_at: Some(*resets) });
                }
            }
        }
        let codex = log.dir.join("cache").join("codex-readings.jsonl");
        let id = codex.to_string_lossy().into_owned();
        if let Some((text, cursor)) = read_new_lines(&codex, state.offsets.get(&id)) {
            next.offsets.insert(id, cursor);
            samples.extend(text.lines().filter_map(parse_codex_reading).filter(|s| dated(s.at)));
        }
    }
    (samples, next)
}

/// The highest figure seen so far in a series' newest window (`ImportState::peaks`).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Peak {
    /// Unix s.
    pub resets_at: i64,
    pub used: f64,
}

/// Keep what a chart needs from imported samples: per series in time order, drop a stale redraw
/// and repeats. A status line redraws its session's last numbers, so an idle session logs older,
/// lower figures between fresh ones (or an earlier window's, after a reset). Usage only grows
/// within a window, so a figure below the highest already seen for its window, or one from an
/// earlier window, is a redraw. `peaks` carries that highest figure from one import to the next.
/// Then a sample is kept if it differs from the one kept before it, or a heartbeat after it.
pub fn thin(mut samples: Vec<Sample>, peaks: &mut std::collections::BTreeMap<String, Peak>) -> Vec<Sample> {
    samples.sort_by(|a, b| (a.tool, &a.account, a.window_minutes, a.at).cmp(&(b.tool, &b.account, b.window_minutes, b.at)));
    let mut out: Vec<Sample> = Vec::new();
    for s in samples {
        let key = format!("{}|{}|{}", s.tool, s.account, s.window_minutes);
        let previous = peaks.get(&key).map(|p| Point { at: s.at, used: p.used, resets_at: Some(p.resets_at) });
        if s.point().change(previous) == Change::Stale {
            continue;
        }
        if let Some(resets_at) = s.resets_at {
            peaks.insert(key, Peak { resets_at, used: s.used });
        }
        let previous = out.last().filter(|p| (p.tool, &p.account, p.window_minutes) == (s.tool, &s.account, s.window_minutes));
        let keep = s.point().worth_storing(previous.map(Sample::point));
        if keep {
            out.push(s);
        }
    }
    out
}

/// Reads Codex's logs for new readings every [`CODEX_EVERY`], from startup on.
pub fn spawn(hub: Arc<Hub>) {
    tokio::spawn(async move {
        let mut every = tokio::time::interval(CODEX_EVERY);
        loop {
            every.tick().await;
            if hub.is_shutting_down() {
                return;
            }
            let h = hub.clone();
            let _ = tokio::task::spawn_blocking(move || {
                h.sample_codex_history();
                h.import_tap_logs();
            }).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(at: i64, used: f64, resets_at: Option<i64>) -> Sample {
        Sample { tool: "codex", account: "codex".into(), window_minutes: 300, at, used, resets_at }
    }

    #[test]
    fn changes_are_kept_and_repeats_only_as_a_heartbeat() {
        let old = Some(s(10, 5.0, Some(1000)).point());
        let keep = |at, used, reset| s(at, used, Some(reset)).point().worth_storing(old);
        assert!(s(10, 5.0, Some(1000)).point().worth_storing(None));
        assert!(!keep(10, 6.0, 1000));
        assert!(!keep(9, 6.0, 1000));
        assert!(keep(11, 6.0, 1000));
        assert!(keep(11, 5.0, 2000));
        assert!(!keep(10 + HEARTBEAT_MS - 1, 5.0, 1000));
        assert!(keep(10 + HEARTBEAT_MS, 5.0, 1001));
    }

    #[test]
    fn usage_history_rejects_jitter_regressions_and_expired_windows() {
        let active = Some(s(10, 18.0, Some(5000)).point());
        for p in [s(20, 18.0, Some(5001)), s(30, 17.0, Some(5022)), s(40, 99.0, Some(3000)),
                  s(50, 0.0, None), s(HEARTBEAT_MS + 100, 17.0, Some(5000))] {
            assert!(!p.point().worth_storing(active), "{p:?}");
        }
        assert!(s(20, 19.0, Some(4999)).point().worth_storing(active));
        assert!(s(20, 0.0, Some(9000)).point().worth_storing(active));
        let idle = s(5_000_000, 0.0, None).point();
        assert!(idle.worth_storing(active));
        let expired = s(5_000_100, 100.0, Some(5000)).point();
        assert!(!expired.worth_storing(Some(idle)));
        assert!(!expired.worth_storing(None));
    }

    #[test]
    fn usage_taps_cannot_establish_a_drop_or_resume_until_a_new_window() {
        let point = |at, used, reset| s(at, used, Some(reset)).point();
        let live = [point(100_000, 2.0, 5000)];
        assert!(!claude_backfill(point(99_999, 32.0, 5000), &live));
        assert!(!claude_backfill(point(99_999, 2.0, 5000), &live));
        assert!(claude_backfill(point(99_999, 1.0, 5000), &live));
        assert!(!claude_backfill(point(4_999_999, 32.0, 5000), &live));
        assert!(!claude_backfill(point(5_000_001, 32.0, 5001), &live));
        assert!(claude_backfill(point(5_000_001, 1.0, 23000), &live));

        let late = point(4_999_999, 1.0, 5000);
        assert_eq!(late.change(Some(live[0])), Change::Stale);
        assert_eq!(late.confirmed_claude_change(Some(live[0])), Change::Advance);
        assert_eq!(point(5_000_000, 1.0, 5000).confirmed_claude_change(Some(live[0])), Change::Stale);
    }

    #[test]
    fn usage_grouping_filters_across_folders_at_the_chart_edge() {
        let row = |folder: &str, at, used| ("claude".into(), folder.into(), 300, Point { at, used, resets_at: Some(5000) }, true);
        let rows = [row("a", 10, 11.0), row("b", 20, 9.0), row("b", 30, 10.0), row("a", 40, 12.0)];
        let group = crate::usage::HistoryAccount { account: "group".into(), name: "A · B".into(),
            folders: vec!["a".into(), "b".into()] };
        let h = build(&rows, &[group], 50, 25);
        assert_eq!(h.series[0].points, [rows[0].3, rows[3].3]);
    }

    #[test]
    fn usage_reset_jitter_cannot_draw_a_brief_drop_to_zero() {
        // The chart drops to zero at the first reset if it precedes the next point.
        let rows = [(1000, 18.0, 5000), (5_000_500, 19.0, 5001), (5_002_000, 0.0, 23000)]
            .map(|(at, used, r)| ("codex".into(), "codex".into(), 300, Point { at, used, resets_at: Some(r) }, false));
        let h = build(&rows, &[], 5_003_000, 0);
        let points = &h.series[0].points;
        assert_eq!(points[0].resets_at, Some(5001));
        assert_eq!(points[1].resets_at, Some(5001));
        assert_eq!(points[2].used, 0.0);
    }

    #[test]
    fn a_drop_antigravity_accepted_is_drawn_but_codex_rows_still_only_rise() {
        let rows = |tool: &str, account: &str| [(10, 72.8), (HEARTBEAT_MS, 2.5), (HEARTBEAT_MS + 20, 2.5), (2 * HEARTBEAT_MS, 1.8)]
            .map(|(at, used)| (tool.into(), account.into(), 10080, Point { at, used, resets_at: Some(5000) }, false));
        let drawn = |rows: &[Row], since| build(rows, &[], 3 * HEARTBEAT_MS, since).series[0].points.iter()
            .map(|p| p.used).collect::<Vec<_>>();
        assert_eq!(drawn(&rows("antigravity", "gemini"), 0), [72.8, 2.5, 1.8]);
        assert_eq!(drawn(&rows("antigravity", "gemini"), HEARTBEAT_MS + 30), [2.5, 1.8]);
        assert_eq!(drawn(&rows("codex", "codex"), 0), [72.8]);
    }

    #[test]
    fn rows_group_by_account_in_the_sidebars_order() {
        let p = |at, used| Point { at, used, resets_at: Some(99) };
        let row = |tool: &str, account: &str, w, pt| (tool.to_string(), account.to_string(), w, pt, tool == "claude");
        let rows = vec![
            row("antigravity", "gemini", 10080, p(5, 80.0)),
            row("claude", "dir:/b", 10080, p(3, 30.0)),
            row("claude", "dir:/a", 10080, p(1, 10.0)),
            row("claude", "dir:/a", 300, p(2, 50.0)),
            row("claude", "dir:/gone", 300, p(2, 70.0)),
            row("codex", "codex", 300, p(4, 20.0)),
        ];
        let claude = vec![
            crate::usage::HistoryAccount { account: "account-0".into(), name: "Default · Work".into(),
                folders: vec!["dir:/a".into(), "dir:/b".into()] },
        ];
        let h = build(&rows, &claude, 100, 0);
        let got: Vec<(&str, &str, i64, Vec<i64>)> = h.series.iter()
            .map(|s| (s.key.as_str(), s.name.as_str(), s.window_minutes, s.points.iter().map(|p| p.at).collect()))
            .collect();
        assert_eq!(got, vec![
            ("account-0", "Default · Work", 300, vec![2]),
            // Both folders of the account, in time order.
            ("account-0", "Default · Work", 10080, vec![1, 3]),
            ("codex", "Codex", 300, vec![4]),
            ("antigravity:gemini", "Antigravity Gemini models", 10080, vec![5]),
        ]);
    }

    const NOW: i64 = 1_800_000_000_000;

    fn tap(at: i64, five: f64, week: f64, account: &str) -> String {
        format!(r#"{{"at":{at},"rate_limits":{{"five_hour":{{"used_percentage":{five},"resets_at":{}}},"seven_day":{{"used_percentage":{week},"resets_at":{}}}}},"model":"m","account":"{account}","profile":"p"}}"#,
            at + 3600, at + 86_400)
    }

    #[test]
    fn tap_logs_are_filed_by_the_login_each_folder_holds_now() {
        let root = std::env::temp_dir().join(format!("muster-tap-{:x}", rand::random::<u64>()));
        let home = root.join("home");
        let state = root.join("state");
        let logs_dir = state.join("some-tool");
        std::fs::create_dir_all(logs_dir.join("cache")).unwrap();
        std::fs::create_dir_all(state.join("unrelated")).unwrap();
        std::fs::create_dir_all(state.join("some-tool.bak-20261022")).unwrap();
        std::fs::write(state.join("some-tool.bak-20261022/claude-bar.jsonl"), tap(1, 1.0, 1.0, "A") + "\n").unwrap();
        // ~/.claude held login B for a while, then A (A now); ~/.claude-personal holds B.
        let main = logs_dir.join("claude-bar.jsonl");
        std::fs::write(&main, [tap(1000, 5.0, 10.0, "B"), tap(2000, 6.0, 20.0, "A"), tap(3000, 7.0, 21.0, "A")].join("\n") + "\n").unwrap();
        std::fs::write(logs_dir.join("claude-bar-claude-personal.jsonl"), tap(1500, 6.0, 50.0, "B") + "\n").unwrap();
        std::fs::write(logs_dir.join("claude-bar.jsonl.bak-untagged"), tap(1, 99.0, 99.0, "A") + "\n").unwrap();
        // A Codex readings cache: an unknown window and a cut-off last line are skipped.
        std::fs::write(logs_dir.join("cache/codex-readings.jsonl"),
            "[1000.5,\"7d\",38,5000,\"codex/plus\"]\n[1001,\"0m\",1,5000,\"x\"]\n[1002,\"7d\",39").unwrap();
        assert_eq!(find_tap_logs(&state), vec![TapLogs { dir: logs_dir.clone() }]);
        assert_eq!(tap_file_name(&home.join(".claude"), &home.join(".claude")), "claude-bar.jsonl");
        assert_eq!(tap_file_name(&root.join(".claude-personal"), &home.join(".claude")), "claude-bar-claude-personal.jsonl");
        assert_eq!(tap_file_name(&root.join("a b"), &home.join(".claude")), "claude-bar-a_b.jsonl");
        let folders = vec![(home.join(".claude"), "dir:/main".to_string()), (home.join(".claude-personal"), "dir:/personal".to_string())];
        let logs = find_tap_logs(&state);
        let (samples, st) = read_tap_logs(&logs, &folders, &home.join(".claude"), &ImportState::default(), 0, NOW);
        let thinned = thin(samples, &mut Default::default());
        let got: Vec<(&str, &str, i64, i64, f64)> = thinned.iter()
            .map(|s| (s.tool, s.account.as_str(), s.window_minutes, s.at / 1000, s.used)).collect();
        assert_eq!(got, vec![
            ("claude", "dir:/main", 300, 2000, 6.0), ("claude", "dir:/main", 300, 3000, 7.0),
            ("claude", "dir:/main", 10080, 2000, 20.0), ("claude", "dir:/main", 10080, 3000, 21.0),
            // B's line from ~/.claude goes where B is now.
            ("claude", "dir:/personal", 300, 1000, 5.0), ("claude", "dir:/personal", 300, 1500, 6.0),
            ("claude", "dir:/personal", 10080, 1000, 10.0), ("claude", "dir:/personal", 10080, 1500, 50.0),
            ("codex", "codex", 10080, 1000, 38.0),
        ]);
        // The next read takes only what was added, and finishes the cut-off line once it is whole.
        let (again, st2) = read_tap_logs(&logs, &folders, &home.join(".claude"), &st, 0, NOW);
        assert!(again.is_empty(), "{again:?}");
        use std::io::Write;
        std::fs::OpenOptions::new().append(true).open(&main).unwrap().write_all((tap(4000, 8.0, 22.0, "A") + "\n").as_bytes()).unwrap();
        std::fs::OpenOptions::new().append(true).open(logs_dir.join("cache/codex-readings.jsonl")).unwrap().write_all(b",5000]\n").unwrap();
        let (more, _) = read_tap_logs(&logs, &folders, &home.join(".claude"), &st2, 0, NOW);
        let got: Vec<(&str, i64, f64)> = more.iter().map(|s| (s.account.as_str(), s.at / 1000, s.used)).collect();
        assert_eq!(got, vec![("dir:/main", 4000, 8.0), ("dir:/main", 4000, 22.0), ("codex", 1002, 39.0)]);
        // A reading dated in the future is no reading.
        std::fs::OpenOptions::new().append(true).open(&main).unwrap().write_all((tap(NOW / 1000 + 3600, 9.0, 9.0, "A") + "\n").as_bytes()).unwrap();
        let (future, st3) = read_tap_logs(&logs, &folders, &home.join(".claude"), &st2, 0, NOW);
        assert!(future.iter().all(|s| s.at <= NOW), "{future:?}");
        // A file replaced under the same name, as long as before, is read again from the start.
        let codex = logs_dir.join("cache/codex-readings.jsonl");
        let before = std::fs::read(&codex).unwrap();
        let tmp = logs_dir.join("cache/new");
        std::fs::write(&tmp, &before).unwrap();
        std::fs::rename(&tmp, &codex).unwrap();
        let (again, st4) = read_tap_logs(&logs, &folders, &home.join(".claude"), &st3, 0, NOW);
        assert_eq!(again.iter().filter(|s| s.tool == "codex").count(), 2, "{again:?}");
        // Another set of folders starts over, so a folder added later gets its earlier readings.
        let more_folders = vec![folders[0].clone()];
        let (redo, _) = read_tap_logs(&logs, &more_folders, &home.join(".claude"), &st4, 0, NOW);
        assert!(redo.iter().any(|s| s.at == 2_000_000), "{redo:?}");
        // Retention: nothing older than `kept_from`.
        let (old, _) = read_tap_logs(&logs, &folders, &home.join(".claude"), &ImportState::default(), 2_500_000, NOW);
        assert!(old.iter().all(|s| s.at >= 2_500_000), "{old:?}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stale_redraws_are_dropped_across_imports() {
        let c = |at: i64, used: f64, resets_at: i64| Sample { tool: "claude", account: "dir:/a".into(), window_minutes: 10080,
            at, used, resets_at: Some(resets_at) };
        let mut peaks = Default::default();
        // 40, an idle session's 35 (same window), 42, a reset time 2 min off (same window), then
        // the old window's 42 redrawn after the new window began.
        let kept = thin(vec![c(1, 40.0, 1000), c(2, 35.0, 1000), c(3, 42.0, 1000), c(4, 43.0, 1120), c(5, 3.0, 9000),
            c(6, 42.0, 1000)], &mut peaks);
        assert_eq!(kept.iter().map(|s| s.used).collect::<Vec<_>>(), vec![40.0, 42.0, 43.0, 3.0]);
        // The next import remembers the window's peak.
        let kept = thin(vec![c(7, 2.0, 9000), c(8, 5.0, 9000)], &mut peaks);
        assert_eq!(kept.iter().map(|s| s.used).collect::<Vec<_>>(), vec![5.0]);
    }

    #[test]
    fn only_confirmed_claude_readings_are_history() {
        let mut o = crate::usage::Observation {
            reading: crate::usage::Reading { used_percentage: 42.0, resets_at: 7 },
            observed_at: None, reported_at: 5, session_id: 1, generation: 1,
        };
        assert_eq!(claude_sample("dir:/a", crate::usage::Window::SevenDay, &o), None);
        o.observed_at = Some(4);
        assert_eq!(claude_sample("dir:/a", crate::usage::Window::SevenDay, &o), Some(Sample {
            tool: "claude", account: "dir:/a".into(), window_minutes: 10080, at: 4, used: 42.0, resets_at: Some(7),
        }));
    }
}
