//! Antigravity's plan quota, as agy itself reports it to the title callback Muster gives each
//! Antigravity tab (`muster hook antigravity state`, src/adapters/antigravity.rs). That callback
//! gets the same JSON as agy's status line, whose `quota` maps a bucket id to
//! `{remaining_fraction, reset_time, reset_in_seconds}` (checked against agy 1.5.13's real
//! callback input and its `/usage` output on 25 Nov 2026; `quota` is null while it signs in).
//!
//! A Google AI plan gives two pools, each with a 5-hour and a weekly limit: the Gemini models
//! (`gemini-5h`, `gemini-weekly`) and the Claude and GPT models, shown as "Gemini Opus" (`3p-5h`,
//! `3p-weekly`; the owner's name for it, 1 Dec 2026). A pool
//! nobody has used reads `remaining_fraction: 1` with `reset_time` 1970-01-01 (no window running).
//!
//! - The hook ([`hook_body`]) forwards the current context token count and capacity, plus the four allowlisted buckets as a used
//!   percentage and a reset time, to `POST /usage/antigravity` with the run's session token. The
//!   payload's email, account, plan, paths and everything else never leave the hook.
//! - The daemon checks the shape again ([`parse_report`]). All tabs share one login, but
//!   each redraws its own cached quota. A report with progress and no stale readings
//!   also confirms its unchanged buckets. Timestamps survive restarts in `runtime_state`.
//! - Muster sends no request for it: a pool is known once an Antigravity tab has reported it, and
//!   its age shows how long ago that was (`antigravity_usage.get`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// The quota buckets Muster shows: (bucket id, pool id, window length in minutes).
pub const BUCKETS: &[(&str, &str, i64)] = &[
    ("gemini-5h", "gemini", 300),
    ("gemini-weekly", "gemini", 10080),
    ("3p-5h", "3p", 300),
    ("3p-weekly", "3p", 10080),
];

/// The pools, in display order: (pool id, name).
pub const POOLS: &[(&str, &str)] = &[("gemini", "Gemini models"), ("3p", "Gemini Opus")];

/// Where the daemon keeps the readings (`runtime_state` key).
pub const STATE_KEY: &str = "antigravity-usage";

/// Last successful callback payload for this run, so an idle redraw sends nothing.
pub const LAST_REPORT: &str = "antigravity-usage-last";

/// Upper bound for a reset time (Unix seconds, year 2286): anything later is not a time.
const MAX_RESET_S: i64 = 9_999_999_999;

/// What the title callback forwards from agy's JSON: the allowlisted buckets, each with its used
/// percentage (one decimal) and its reset time (Unix seconds; null when no window is running:
/// agy sends 1970-01-01 then, or no time). A bucket whose reset time can't be read is left out,
/// so the daemon keeps its last good reading. Context and quota can arrive independently.
pub fn hook_body(payload: &Value) -> Option<Vec<u8>> {
    let quota = &payload["quota"];
    let mut out = Map::new();
    for (id, _, _) in BUCKETS {
        let Some(b) = quota.get(*id).and_then(Value::as_object) else { continue };
        if b.get("disabled").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(left) = b.get("remaining_fraction").and_then(Value::as_f64).filter(|f| f.is_finite() && (0.0..=1.0).contains(f))
        else { continue };
        let used = ((1.0 - left) * 1000.0).round() / 10.0;
        let resets_at = match b.get("reset_time") {
            None | Some(Value::Null) => None,
            Some(t) => match t.as_str().and_then(crate::codex_usage::parse_ts).map(|ms| ms / 1000) {
                Some(s) if s <= 0 => None,
                Some(s) if s <= MAX_RESET_S => Some(s),
                _ => continue,
            },
        };
        out.insert((*id).into(), json!({"used_percentage": used, "resets_at": resets_at}));
    }
    let mut body = Map::new();
    if !out.is_empty() {
        body.insert("quota".into(), Value::Object(out));
    }
    if let Some((tokens, capacity)) = hook_context(&payload["context_window"]) {
        body.insert("context".into(), json!({"tokens": tokens, "context_window_size": capacity}));
    }
    if body.is_empty() { return None }
    serde_json::to_vec(&body).ok()
}

/// agy's status-line builder reports a nullable last request and the percentage of the
/// current window in use. Its session totals need not describe the current request.
fn hook_context(window: &Value) -> Option<(u64, u64)> {
    let capacity = window["context_window_size"].as_u64().filter(|n| *n > 0)?;
    let tokens = if window["current_usage"].is_null() {
        let used = window["used_percentage"].as_f64().filter(|p| (0.0..=100.0).contains(p))?;
        (capacity as f64 * used / 100.0).round() as u64
    } else {
        crate::statusline::input_tokens(&window["current_usage"])?
    };
    Some((tokens, capacity))
}

/// One bucket's reading as the daemon accepts it.
#[derive(Debug, Clone, PartialEq)]
pub struct Reported {
    pub bucket: &'static str,
    pub used_percentage: f64,
    pub resets_at: Option<i64>,
}

/// A `POST /usage/antigravity` body, checked again: only allowlisted buckets with a percentage
/// from 0 to 100 and an optional whole reset time. Anything else in it is ignored.
pub fn parse_report(body: &Value) -> Vec<Reported> {
    let Some(quota) = body.get("quota").and_then(Value::as_object) else { return Vec::new() };
    BUCKETS
        .iter()
        .filter_map(|(id, _, _)| {
            let b = quota.get(*id)?;
            let used = b.get("used_percentage")?.as_f64().filter(|u| u.is_finite() && (0.0..=100.0).contains(u))?;
            let resets_at = match b.get("resets_at") {
                None | Some(Value::Null) => None,
                Some(v) => Some(v.as_i64().filter(|s| *s > 0 && *s <= MAX_RESET_S)?),
            };
            Some(Reported { bucket: id, used_percentage: used, resets_at })
        })
        .collect()
}

/// One bucket as kept: what agy last reported and when it arrived (Unix ms).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bucket {
    pub used_percentage: f64,
    pub resets_at: Option<i64>,
    pub observed_at: i64,
}

/// Every bucket's newest reading (`runtime_state` [`STATE_KEY`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stored {
    pub buckets: BTreeMap<String, Bucket>,
}

impl Bucket {
    pub fn point(&self) -> crate::usage_history::Point {
        crate::usage_history::Point { at: self.observed_at, used: self.used_percentage, resets_at: self.resets_at }
    }
}

#[derive(Default)]
pub struct Merged {
    pub advances: Vec<Reported>,
    pub renewals: Vec<Reported>,
}

/// Progress is useful even in a mixed report. Wait until every bucket has been
/// checked before treating the report as proof that agy fetched the whole quota.
pub fn merge(stored: &mut Stored, report: &[Reported], now: i64) -> Merged {
    use crate::usage_history::Change;
    let mut merged = Merged::default();
    let mut repeats = Vec::new();
    let mut stale = false;
    for r in report {
        let next = Bucket { used_percentage: r.used_percentage, resets_at: r.resets_at, observed_at: now };
        let old = stored.buckets.get(r.bucket).map(Bucket::point);
        match next.point().change(old) {
            Change::Advance => {
                stored.buckets.insert(r.bucket.to_string(), next);
                merged.advances.push(r.clone());
            }
            Change::Repeat => repeats.push(r.bucket),
            Change::Stale => stale = true,
        }
    }
    if !stale && !merged.advances.is_empty() {
        for bucket in repeats {
            let b = stored.buckets.get_mut(bucket).expect("a repeat has a stored bucket");
            b.observed_at = now;
            // Keep the stored reset in both the snapshot and any history heartbeat.
            merged.renewals.push(Reported { bucket, used_percentage: b.used_percentage, resets_at: b.resets_at });
        }
    }
    merged
}

/// One window of a pool, for `antigravity_usage.get`.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct WindowView {
    pub window_minutes: i64,
    pub used_percentage: f64,
    /// Unix seconds; null while no window is running (the pool is unused).
    pub resets_at: Option<i64>,
    /// Unix ms: when an Antigravity tab last reported it.
    pub observed_at: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PoolView {
    pub id: &'static str,
    pub name: &'static str,
    /// Shortest window first.
    pub windows: Vec<WindowView>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AntigravityUsage {
    pub pools: Vec<PoolView>,
}

/// The pools with any known window, or None when no Antigravity tab has reported any.
pub fn view(stored: &Stored) -> Option<AntigravityUsage> {
    let pools: Vec<PoolView> = POOLS
        .iter()
        .filter_map(|(pool, name)| {
            let windows: Vec<WindowView> = BUCKETS
                .iter()
                .filter(|(_, p, _)| p == pool)
                .filter_map(|(id, _, minutes)| {
                    let b = stored.buckets.get(*id)?;
                    Some(WindowView {
                        window_minutes: *minutes,
                        used_percentage: b.used_percentage,
                        resets_at: b.resets_at,
                        observed_at: b.observed_at,
                    })
                })
                .collect();
            (!windows.is_empty()).then_some(PoolView { id: pool, name, windows })
        })
        .collect();
    (!pools.is_empty()).then_some(AntigravityUsage { pools })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// agy 1.5.13's real title-callback input, shape as captured on 25 Nov 2026 (account fields,
    /// paths and numbers invented).
    const REAL: &str = include_str!("fixtures/antigravity_title_1.5.13.json");

    #[test]
    fn the_hook_forwards_only_quota_and_context_from_the_real_input() {
        let mut input: Value = serde_json::from_str(REAL).unwrap();
        input["context_window"]["total_input_tokens"] = json!(912_345);
        input["context_window"]["used_percentage"] = json!(12.5);
        let body: Value = serde_json::from_slice(&hook_body(&input).unwrap()).unwrap();
        assert_eq!(body, json!({"context":{"tokens":65_536,"context_window_size":524_288}, "quota": {
            "gemini-5h": {"used_percentage": 29.9, "resets_at": 1_783_324_232},
            "gemini-weekly": {"used_percentage": 83.6, "resets_at": 1_783_595_700},
            "3p-5h": {"used_percentage": 0.0, "resets_at": null},
            "3p-weekly": {"used_percentage": 0.0, "resets_at": null},
        }}));
        input["quota"] = Value::Null;
        input["context_window"]["current_usage"] = json!({"input_tokens":7, "cache_read_input_tokens":200,
            "cache_creation_input_tokens":30, "output_tokens":400});
        let only: Value = serde_json::from_slice(&hook_body(&input).unwrap()).unwrap();
        assert_eq!(only, json!({"context":{"tokens":237,"context_window_size":524_288}}));
        input["context_window"]["current_usage"]["input_tokens"] = json!("7");
        assert_eq!(hook_body(&input), None);
        let text = body.to_string();
        for private in ["example.invalid", "alpha", "/home", "Pro", "Gemini 4"] {
            assert!(!text.contains(private), "{private} in {text}");
        }
    }

    #[test]
    fn missing_partial_and_odd_quotas() {
        // Signing in: quota null. No quota at all, or not JSON-shaped.
        assert_eq!(hook_body(&json!({"agent_state": "authenticating", "quota": null})), None);
        assert_eq!(hook_body(&json!({"agent_state": "idle"})), None);
        assert_eq!(hook_body(&json!({"quota": []})), None);
        // Unknown buckets, disabled ones, amounts instead of fractions, out-of-range fractions.
        let odd = json!({"quota": {
            "credits": {"remaining_amount": 5, "reset_time": "2026-11-30T20:04:32Z"},
            "gemini-5h": {"remaining_fraction": 0.5, "disabled": true},
            "gemini-weekly": {"remaining_amount": 3},
            "3p-5h": {"remaining_fraction": 1.5},
            "3p-weekly": {"remaining_fraction": "0.5"},
        }});
        assert_eq!(hook_body(&odd), None);
        // A partial quota: its good bucket. One whose reset time can't be read is left out (the
        // daemon keeps its last reading); one with no reset time has no window running.
        let partial = json!({"quota": {
            "gemini-weekly": {"remaining_fraction": 0.25, "reset_time": "soon"},
            "gemini-5h": {"remaining_fraction": 0.5, "reset_time": "99999999999-01-01T00:00:00Z"},
            "3p-5h": {"remaining_fraction": 1},
        }});
        let body: Value = serde_json::from_slice(&hook_body(&partial).unwrap()).unwrap();
        assert_eq!(body, json!({"quota": {"3p-5h": {"used_percentage": 0.0, "resets_at": null}}}));
    }

    #[test]
    fn the_daemon_checks_the_report_again() {
        let body = json!({"quota": {
            "gemini-5h": {"used_percentage": 29.9, "resets_at": 1_783_324_232},
            "3p-weekly": {"used_percentage": 0, "resets_at": null},
            "3p-5h": {"used_percentage": 101, "resets_at": null},
            "gemini-weekly": {"used_percentage": 5, "resets_at": "tomorrow"},
            "email": {"used_percentage": 1, "resets_at": null},
        }, "email": "someone@example.invalid"});
        assert_eq!(parse_report(&body), vec![
            Reported { bucket: "gemini-5h", used_percentage: 29.9, resets_at: Some(1_783_324_232) },
            Reported { bucket: "3p-weekly", used_percentage: 0.0, resets_at: None },
        ]);
        assert!(parse_report(&json!({})).is_empty());
        assert!(parse_report(&json!({"quota": {"gemini-5h": {"used_percentage": 1, "resets_at": -5}}})).is_empty());
    }

    #[test]
    fn usage_idle_tabs_cannot_renew_lower_or_revive_expired_buckets() {
        let mut s = Stored::default();
        let reading = |used_percentage, resets_at| [Reported { bucket: "3p-weekly", used_percentage, resets_at }];
        merge(&mut s, &reading(24.0, Some(5000)), 1000);
        let active = s.clone();
        for r in [reading(23.8, Some(5022)), reading(24.0, Some(4999)), reading(0.0, None),
                  reading(100.0, Some(3000)), reading(24.0, Some(5000))] {
            merge(&mut s, &r, 2000);
            assert_eq!(s, active);
        }
        merge(&mut s, &reading(0.0, None), 5_000_000);
        let idle = s.clone();
        assert_eq!(idle.buckets["3p-weekly"].resets_at, None);
        merge(&mut s, &reading(100.0, Some(5000)), 5_100_000);
        assert_eq!(s, idle);
        merge(&mut s, &reading(1.0, Some(9000)), 5_200_000);
        assert_eq!(s.buckets["3p-weekly"].used_percentage, 1.0);
    }

    #[test]
    fn the_newest_reading_of_each_bucket_is_kept_and_shown_by_pool() {
        let mut s = Stored::default();
        assert_eq!(view(&s), None);
        let first = parse_report(&json!({"quota": {
            "gemini-weekly": {"used_percentage": 80, "resets_at": 2000},
            "gemini-5h": {"used_percentage": 30, "resets_at": 1000},
        }}));
        assert_eq!(merge(&mut s, &first, 10).advances, first);
        assert!(merge(&mut s, &first, 20).advances.is_empty());
        assert_eq!(s.buckets["gemini-5h"].observed_at, 10);
        // A partial report updates its own bucket and keeps the others.
        let partial = parse_report(&json!({"quota": {"3p-5h": {"used_percentage": 4, "resets_at": 3000}}}));
        assert_eq!(merge(&mut s, &partial, 30).advances, partial);
        let v = view(&s).unwrap();
        assert_eq!(v.pools.len(), 2);
        assert_eq!((v.pools[0].id, v.pools[0].name), ("gemini", "Gemini models"));
        assert_eq!(v.pools[0].windows, vec![
            WindowView { window_minutes: 300, used_percentage: 30.0, resets_at: Some(1000), observed_at: 10 },
            WindowView { window_minutes: 10080, used_percentage: 80.0, resets_at: Some(2000), observed_at: 10 },
        ]);
        assert_eq!(v.pools[1].windows, vec![
            WindowView { window_minutes: 300, used_percentage: 4.0, resets_at: Some(3000), observed_at: 30 },
        ]);
        // A stored record survives a restart as JSON.
        let back: Stored = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }
}
