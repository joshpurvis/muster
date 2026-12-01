//! Usage over time: every reading of every usage window Muster sees, kept for [`KEEP_MS`], for
//! the Usage history window (`usage_history.get`, docs/ACCOUNT_PROFILES.md "Usage history").
//!
//! - Claude: each reading confirmed fresh (src/usage.rs: `observed_at` set), filed per
//!   configuration folder like the observations, in the same transaction. Unconfirmed figures
//!   are not history: nothing says when they were true.
//! - Codex: every `token_count` reading in the tails of its newest session logs
//!   (src/codex_usage.rs), read by [`spawn`]'s sampler every [`CODEX_EVERY`] and whenever a
//!   client reads `codex_usage.get`, each dated by its own event.
//! - Antigravity: each report a tab sends (src/antigravity_usage.rs), dated on arrival.
//!
//! A reading is stored when it differs from its series' newest, or when that is older than
//! [`HEARTBEAT_MS`] (so a flat line still shows where Muster was watching); never one older
//! than the newest. Numbers and times only, like the observations they come from.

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

/// Whether `s` goes into its series, given the series' newest stored reading
/// `(at, used, resets_at)`.
pub fn worth_storing(newest: Option<(i64, f64, Option<i64>)>, s: &Sample) -> bool {
    match newest {
        None => true,
        Some((at, _, _)) if s.at <= at => false,
        Some((at, used, resets_at)) => used != s.used || resets_at != s.resets_at || s.at - at >= HEARTBEAT_MS,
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
    u.windows.iter().filter(|w| w.used_percentage.is_finite() && (0.0..=100.0).contains(&w.used_percentage))
        .map(|w| Sample { tool: "codex", account: "codex".into(), window_minutes: w.window_minutes, at: u.observed_at,
            used: w.used_percentage, resets_at: w.resets_at })
        .collect()
}

pub fn antigravity_samples(report: &[crate::antigravity_usage::Reported], now: i64) -> Vec<Sample> {
    report.iter().filter_map(|r| {
        let (_, pool, minutes) = crate::antigravity_usage::BUCKETS.iter().find(|(id, _, _)| *id == r.bucket)?;
        Some(Sample { tool: "antigravity", account: (*pool).into(), window_minutes: *minutes, at: now,
            used: r.used_percentage, resets_at: r.resets_at })
    }).collect()
}

/// One reading as a client gets it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Point {
    pub at: i64,
    pub used: f64,
    pub resets_at: Option<i64>,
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

/// A stored row: (tool, account, window_minutes, point).
pub type Row = (String, String, i64, Point);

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
            let mut points: Vec<Point> = rows.iter().filter(|r| r.2 == w && pick(r)).map(|r| r.3).collect();
            points.sort_by_key(|p| p.at);
            // Two folders of one account can report the same moment: keep one.
            points.dedup_by_key(|p| p.at);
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
            let _ = tokio::task::spawn_blocking(move || h.sample_codex_history()).await;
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
        assert!(worth_storing(None, &s(10, 5.0, Some(1))));
        // Older than or as old as the newest: never.
        assert!(!worth_storing(Some((10, 5.0, Some(1))), &s(10, 6.0, Some(1))));
        assert!(!worth_storing(Some((10, 5.0, Some(1))), &s(9, 6.0, Some(1))));
        // A new figure or a new reset time: always.
        assert!(worth_storing(Some((10, 5.0, Some(1))), &s(11, 6.0, Some(1))));
        assert!(worth_storing(Some((10, 5.0, Some(1))), &s(11, 5.0, Some(2))));
        // The same figure: only once the newest is a heartbeat old.
        assert!(!worth_storing(Some((10, 5.0, Some(1))), &s(10 + HEARTBEAT_MS - 1, 5.0, Some(1))));
        assert!(worth_storing(Some((10, 5.0, Some(1))), &s(10 + HEARTBEAT_MS, 5.0, Some(1))));
    }

    #[test]
    fn rows_group_by_account_in_the_sidebars_order() {
        let p = |at, used| Point { at, used, resets_at: Some(99) };
        let row = |tool: &str, account: &str, w, pt| (tool.to_string(), account.to_string(), w, pt);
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
