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
//! - The hook ([`hook_body`]) forwards the current context token count and capacity with the id of the
//!   conversation they are for, plus the four allowlisted buckets as a used percentage and a reset time, to `POST /usage/antigravity` with the run's session token. The
//!   payload's email, account, plan, paths and everything else never leave the hook.
//! - The daemon checks the shape again ([`parse_report`]). All tabs share one login, but
//!   each redraws its own cached quota, so [`merge`] works out which one agy fetched last. The
//!   readings and what each tab last sent survive restarts in `runtime_state`.
//! - Muster sends no request for it: a pool is known once an Antigravity tab has reported it, and
//!   its age shows how long ago that was (`antigravity_usage.get`).

use crate::model::SessionId;
use crate::usage_history::{Point, SAME_WINDOW_S};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::cmp::Ordering;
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
        let mut context = json!({"tokens": tokens, "context_window_size": capacity});
        // Which conversation it is the size of: one Muster keeps past the run that reported it
        // must never pass for another conversation's (src/agents.rs `context_reading`).
        if let Some(id) = ["conversation_id", "session_id"].iter().find_map(|k| payload[*k].as_str())
            .filter(|id| crate::agents::valid_resume_id(id))
        {
            context["conversation"] = id.into();
        }
        body.insert("context".into(), context);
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
    /// The tab that reported it. Unknown in a record an older version wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab: Option<SessionId>,
}

/// Buckets by id.
type Quota = BTreeMap<String, Bucket>;

/// The quota one tab has been drawing, to tell a new fetch from a redraw.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tab {
    /// The run it was: a restarted agy starts over as an unknown tab.
    pub generation: u64,
    /// The quota it holds, each figure with when it last showed it. There are several, in order of
    /// arrival, only while they came too close together to tell which one is current.
    pub held: Vec<Quota>,
}

/// Every bucket's newest reading, and what each tab last sent (`runtime_state` [`STATE_KEY`]).
/// Older versions ignore `tabs` and drop it when they write; it then fills again.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stored {
    pub buckets: Quota,
    pub tabs: BTreeMap<SessionId, Tab>,
}

/// Tabs remembered; the one silent longest goes first and then counts as unknown.
const MAX_TABS: usize = 64;

/// A callback arrives at most this long after agy drew it (src/hookcmd.rs gives up sooner). Two
/// from one tab closer together than this can land in either order.
const CALLBACK_DELAY_MS: i64 = 3000;

/// What a tab's earlier callbacks say about its newest one.
struct Heard {
    /// Buckets whose figures the tab showed before.
    seen: Vec<&'static str>,
    /// Quotas the tab held first, each with the last time it showed a figure that has changed.
    before: Vec<(Quota, i64)>,
}

impl Heard {
    /// Whether the tab still held another quota once the stored reading had been fetched, so that
    /// it fetched this one later still.
    fn fetched_after(&self, session: SessionId, bucket: &str, old: &Bucket) -> bool {
        self.before.iter().any(|(quota, shown)| {
            // Its own reading came with the quota that is now gone. Another tab's may have been
            // fetched while the callback that showed the old quota was on its way.
            let own = old.tab == Some(session) && *shown >= old.observed_at
                && quota.get(bucket).is_some_and(|b| b.point().repeats(old.point()));
            own || shown - CALLBACK_DELAY_MS >= old.observed_at
        })
    }
}

impl Tab {
    fn last_heard(&self) -> i64 {
        self.held.iter().flat_map(Quota::values).map(|b| b.observed_at).max().unwrap_or(i64::MIN)
    }

    fn hear(&mut self, report: &[Reported], now: i64) -> Heard {
        let quota: Quota = report.iter().map(|r| (r.bucket.to_string(), r.at(now, None))).collect();
        let seen = report.iter().map(|r| r.bucket)
            .filter(|id| self.held.iter().any(|h| h.get(*id).is_some_and(|b| b.point().repeats(quota[*id].point()))))
            .collect();
        // When a held quota last showed a figure this report contradicts. A bucket only one of
        // them has contradicts nothing.
        let contradicted = |held: &Quota| {
            let changed = |(id, b): &(&String, &Bucket)| quota.get(*id).is_some_and(|q| !q.point().repeats(b.point()));
            held.iter().filter(changed).map(|(_, b)| b.observed_at).max()
        };
        let current = self.held.iter().rposition(|h| contradicted(h).is_none()).unwrap_or_else(|| {
            self.held.push(Quota::new());
            self.held.len() - 1
        });
        let mut before = Vec::new();
        let mut gone = Vec::new();
        for (i, held) in self.held.iter().enumerate().filter(|(i, _)| *i != current) {
            if let Some(shown) = contradicted(held).filter(|shown| *shown <= now - CALLBACK_DELAY_MS) {
                gone.push(i);
                // One that arrived after this quota first did may just have been late.
                if i < current {
                    before.push((held.clone(), shown));
                }
            }
        }
        self.held[current].extend(quota);
        // Buckets this report leaves out keep the last figure seen.
        for (id, b) in before.iter().flat_map(|(held, _)| held) {
            let kept = self.held[current].entry(id.clone()).or_insert_with(|| b.clone());
            if b.observed_at > kept.observed_at {
                *kept = b.clone();
            }
        }
        let mut i = 0;
        self.held.retain(|_| { i += 1; !gone.contains(&(i - 1)) });
        Heard { seen, before }
    }
}

impl Stored {
    fn hear(&mut self, (session, generation): (SessionId, u64), report: &[Reported], now: i64) -> Heard {
        let tab = self.tabs.entry(session).or_default();
        if tab.generation != generation {
            *tab = Tab { generation, held: Vec::new() };
        }
        let heard = tab.hear(report, now);
        if self.tabs.len() > MAX_TABS {
            let oldest = self.tabs.iter().min_by_key(|(_, t)| t.last_heard()).map(|(id, _)| *id).expect("more than none");
            self.tabs.remove(&oldest);
        }
        heard
    }
}

impl Bucket {
    pub fn point(&self) -> Point {
        Point { at: self.observed_at, used: self.used_percentage, resets_at: self.resets_at }
    }
}

impl Reported {
    fn at(&self, now: i64, tab: Option<SessionId>) -> Bucket {
        Bucket { used_percentage: self.used_percentage, resets_at: self.resets_at, observed_at: now, tab }
    }

    fn window_minutes(&self) -> i64 {
        BUCKETS.iter().find(|(id, _, _)| *id == self.bucket).expect("an allowlisted bucket").2
    }

    /// Its window is over: the tab has not fetched since.
    fn ended(&self, now: i64) -> bool {
        self.resets_at.is_some_and(|reset| reset <= now.div_euclid(1000))
    }

    /// Unix ms by which this reading's running window had begun, so the report was fetched later.
    /// Leaves room for reset times that wobble. A window that would begin after `now` says nothing.
    fn window_began(&self, now: i64) -> Option<i64> {
        let began = (self.resets_at? - self.window_minutes() * 60 - SAME_WINDOW_S as i64) * 1000;
        (began <= now && !self.ended(now)).then_some(began)
    }

    /// Whether this reading was fetched after (`Greater`) or before (`Less`) the stored one, when
    /// the two show it by themselves. Within a window only the 5-hour figure does: agy can lower
    /// the weekly one at any time.
    fn fetch_order(&self, old: &Bucket, now: i64) -> Option<Ordering> {
        let point = self.at(now, None).point();
        let same_window = point.same_window(old.point());
        if same_window && (point.used == old.used_percentage || self.window_minutes() > 300) {
            return None;
        }
        match (old.resets_at, self.resets_at) {
            _ if self.ended(now) => Some(Ordering::Less),
            (Some(_), Some(_)) if same_window => point.used.partial_cmp(&old.used_percentage),
            (Some(a), Some(b)) => Some(b.cmp(&a)),
            (None, Some(_)) => Some(Ordering::Greater),
            (Some(a), None) => (a > now.div_euclid(1000)).then_some(Ordering::Less),
            (None, None) => None,
        }
    }
}

#[derive(Default)]
pub struct Merged {
    /// Buckets with a new reading, higher or lower.
    pub changed: Vec<Reported>,
    /// Buckets confirmed at the reading they had.
    pub renewed: Vec<Reported>,
}

/// Keep the quota agy fetched last. Every tab draws its own cached copy, reports carry no fetch
/// time, and a lower figure can be genuine (agy corrects the weekly one, a plan change lowers
/// them all) or an idle tab's. So a report replaces or renews a bucket, up or down, only when
/// something shows it was fetched after the stored reading:
/// - the tab still held another quota after that reading arrived ([`Heard::fetched_after`]), or a
///   running window in the report began after that;
/// - the bucket itself moved on: a higher 5-hour figure or a later window. agy fetches all
///   buckets at once, so that also dates the stored readings that came with the one it replaces,
///   unless another bucket moved back. It counts the first time a tab shows the figure: after a
///   plan change, a tab with the old, higher figures can redraw them for hours.
///
/// A report with a bucket that moved back, and nothing to show that is new, is an old one. It
/// changes nothing: kept, even its good readings would pass for fetched now.
pub fn merge(stored: &mut Stored, (session, generation): (SessionId, u64), report: &[Reported], now: i64) -> Merged {
    let mut merged = Merged::default();
    let known = stored.tabs.get(&session).filter(|t| t.generation == generation).map(Tab::last_heard);
    let newest = stored.buckets.values().map(|b| b.observed_at).chain(known).max().unwrap_or(now);
    if newest > now + CALLBACK_DELAY_MS {
        // The clock was set back. Leave the report unheard, so it counts when the tab sends it again.
        return merged;
    }
    // Two callbacks can take their times in one order and get here in the other.
    let now = now.max(newest);
    let heard = stored.hear((session, generation), report, now);
    let began = report.iter().filter_map(|r| r.window_began(now)).max();
    let mut fetched_after = Vec::new();
    let mut outdated = Vec::new();
    let mut moved_back = false;
    for r in report {
        let Some(old) = stored.buckets.get(r.bucket) else { continue };
        let later = began.is_some_and(|at| at >= old.observed_at) || heard.fetched_after(session, r.bucket, old);
        match r.fetch_order(old, now) {
            Some(Ordering::Less) if !later => moved_back = true,
            Some(Ordering::Greater) if !heard.seen.contains(&r.bucket) => outdated.push((r.bucket, old.observed_at, old.tab)),
            _ => {}
        }
        if later {
            fetched_after.push(r.bucket);
        }
    }
    if moved_back && outdated.is_empty() {
        return merged;
    }
    for r in report.iter().filter(|r| !r.ended(now)) {
        let next = r.at(now, Some(session));
        if let Some(old) = stored.buckets.get_mut(r.bucket) {
            let newer = fetched_after.contains(&r.bucket)
                || outdated.iter().any(|&(bucket, at, tab)| bucket == r.bucket || (!moved_back && (at, tab) == (old.observed_at, old.tab)));
            if !newer {
                continue;
            }
            if next.point().repeats(old.point()) {
                // Keep the stored reset in both the snapshot and any history heartbeat.
                *old = Bucket { resets_at: old.resets_at, ..next };
                merged.renewed.push(Reported { resets_at: old.resets_at, ..r.clone() });
                continue;
            }
        }
        stored.buckets.insert(r.bucket.to_string(), next);
        merged.changed.push(r.clone());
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
    /// The conversation it names.
    const CONV: &str = "11111111-2222-4333-8444-555555555555";

    #[test]
    fn the_hook_forwards_only_quota_and_context_from_the_real_input() {
        let mut input: Value = serde_json::from_str(REAL).unwrap();
        input["context_window"]["total_input_tokens"] = json!(912_345);
        input["context_window"]["used_percentage"] = json!(12.5);
        let body: Value = serde_json::from_slice(&hook_body(&input).unwrap()).unwrap();
        assert_eq!(body, json!({"context":{"conversation":CONV,"tokens":65_536,"context_window_size":524_288}, "quota": {
            "gemini-5h": {"used_percentage": 29.9, "resets_at": 1_783_324_232},
            "gemini-weekly": {"used_percentage": 83.6, "resets_at": 1_783_595_700},
            "3p-5h": {"used_percentage": 0.0, "resets_at": null},
            "3p-weekly": {"used_percentage": 0.0, "resets_at": null},
        }}));
        input["quota"] = Value::Null;
        input["context_window"]["current_usage"] = json!({"input_tokens":7, "cache_read_input_tokens":200,
            "cache_creation_input_tokens":30, "output_tokens":400});
        let only: Value = serde_json::from_slice(&hook_body(&input).unwrap()).unwrap();
        assert_eq!(only, json!({"context":{"conversation":CONV,"tokens":237,"context_window_size":524_288}}));
        // No id before the first turn, and never one Muster couldn't resume: the size goes alone.
        for id in [json!(""), json!("--x"), Value::Null] {
            input["conversation_id"] = id.clone();
            input["session_id"] = id;
            let none: Value = serde_json::from_slice(&hook_body(&input).unwrap()).unwrap();
            assert_eq!(none, json!({"context":{"tokens":237,"context_window_size":524_288}}));
        }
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
        merge(&mut s, (1, 1), &reading(24.0, Some(5000)), 1000);
        let active = s.buckets.clone();
        // Tabs heard for the first time: nothing says when they fetched these.
        for (tab, r) in [reading(23.8, Some(5022)), reading(24.0, Some(4999)), reading(0.0, None),
                         reading(100.0, Some(3000)), reading(24.0, Some(5000))].iter().enumerate() {
            for generation in [1, 2] {
                merge(&mut s, (tab as SessionId + 2, generation), r, 2000);
                assert_eq!(s.buckets, active);
            }
        }
        merge(&mut s, (1, 1), &reading(0.0, None), 5_000_000);
        let idle = s.buckets.clone();
        assert_eq!(idle["3p-weekly"].resets_at, None);
        merge(&mut s, (2, 2), &reading(100.0, Some(5000)), 5_100_000);
        assert_eq!(s.buckets, idle);
        merge(&mut s, (1, 1), &reading(1.0, Some(9000)), 5_200_000);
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
        assert_eq!(merge(&mut s, (1, 1), &first, 10).changed, first);
        assert!(merge(&mut s, (1, 1), &first, 20).changed.is_empty());
        assert_eq!(s.buckets["gemini-5h"].observed_at, 10);
        // A partial report updates its own bucket and keeps the others.
        let partial = parse_report(&json!({"quota": {"3p-5h": {"used_percentage": 4, "resets_at": 3000}}}));
        assert_eq!(merge(&mut s, (1, 1), &partial, 30).changed, partial);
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

    #[test]
    fn only_the_tabs_heard_last_are_remembered() {
        let mut s = Stored::default();
        for tab in 0..=MAX_TABS as SessionId {
            merge(&mut s, (tab, 1), &gemini((5.0, BUSY_RESET), 4.9), BUSY_AT + tab as i64);
        }
        assert_eq!((s.tabs.len(), s.tabs.contains_key(&0), s.tabs.contains_key(&1)), (MAX_TABS, false, true));
    }

    /// Title callbacks replayed through the store, as the hub does it.
    struct Replay(crate::store::Store);

    impl Replay {
        fn new() -> Self {
            Replay(crate::store::Store::open_memory().unwrap())
        }

        fn send(&self, tab: SessionId, at: i64, report: &[Reported]) {
            self.0.record_antigravity_usage((tab, 1), report, at).unwrap();
        }

        fn stored(&self) -> Stored {
            self.0.load_runtime(STATE_KEY).unwrap().unwrap()
        }

        fn used(&self, bucket: &str) -> f64 {
            self.stored().buckets[bucket].used_percentage
        }

        fn observed(&self, bucket: &str) -> i64 {
            self.stored().buckets[bucket].observed_at
        }

        /// The Gemini pool's (5-hour, weekly) figures.
        fn gemini(&self) -> (f64, f64) {
            (self.used("gemini-5h"), self.used("gemini-weekly"))
        }

        /// The percentages the Usage history window draws.
        fn chart(&self, pool: &str, minutes: i64) -> Vec<f64> {
            let rows = self.0.usage_history(0).unwrap();
            let history = crate::usage_history::build(&rows, &[], i64::MAX, 0);
            let series = history.series.iter().find(|s| s.key == format!("antigravity:{pool}") && s.window_minutes == minutes);
            series.unwrap().points.iter().map(|p| p.used).collect()
        }
    }

    fn reported(bucket: &'static str, used_percentage: f64, resets_at: Option<i64>) -> Reported {
        Reported { bucket, used_percentage, resets_at }
    }

    /// One weekly window, its peak and a busy hour two days later: the pattern agy tabs
    /// showed in Dec 2026, moved to invented times.
    const WEEK: i64 = 1_794_866_070;
    const PEAK_AT: i64 = 1_794_666_946_273;
    const BUSY_AT: i64 = 1_794_815_520_000;
    const BUSY_RESET: i64 = 1_794_826_360;

    fn gemini((short, short_reset): (f64, i64), week: f64) -> Vec<Reported> {
        vec![reported("gemini-5h", short, Some(short_reset)), reported("gemini-weekly", week, Some(WEEK))]
    }

    #[test]
    fn a_large_weekly_drop_before_the_reset_is_recorded_and_charted() {
        let r = Replay::new();
        r.send(1, PEAK_AT, &gemini((40.0, 1_794_674_000), 72.8));
        // Each later tab is new to Muster, and reports from a 5-hour window that began since.
        r.send(2, 1_794_717_720_000, &gemini((3.0, 1_794_733_575), 2.5));
        assert_eq!(r.gemini(), (3.0, 2.5));
        r.send(3, 1_794_751_230_000, &gemini((0.4, 1_794_769_201), 1.8));
        assert_eq!(r.gemini(), (0.4, 1.8));
        assert_eq!(r.observed("gemini-weekly"), 1_794_751_230_000);
        assert_eq!(r.chart("gemini", 10080), [72.8, 2.5, 1.8]);
        // The first tab redraws its cached peak when its context changes.
        r.send(1, 1_794_751_260_000, &gemini((40.0, 1_794_674_000), 72.8));
        assert_eq!(r.gemini(), (0.4, 1.8));
        assert_eq!(r.chart("gemini", 10080), [72.8, 2.5, 1.8]);
    }

    #[test]
    fn a_small_weekly_drop_is_kept_while_the_five_hour_window_advances() {
        let r = Replay::new();
        let at = |minute: i64, second: i64| BUSY_AT + ((minute - 52) * 60 + second) * 1000;
        for (tab, at, short, week, shown) in [
            (1, at(55, 2), 5.1, 5.3, (5.1, 5.3)),
            (2, at(56, 10), 6.1, 4.9, (6.1, 4.9)),
            // Tab 3 redraws old numbers, then ones fetched before 2's latest.
            (3, at(56, 26), 2.0, 3.2, (6.1, 4.9)),
            (1, at(56, 32), 6.2, 4.8, (6.2, 4.8)),
            (2, at(57, 10), 6.4, 4.9, (6.4, 4.9)),
            (3, at(57, 28), 6.2, 4.8, (6.4, 4.9)),
        ] {
            r.send(tab, at, &gemini((short, BUSY_RESET), week));
            assert_eq!(r.gemini(), shown, "tab {tab} sent {short} / {week}");
        }
        assert_eq!(r.chart("gemini", 300), [5.1, 6.1, 6.2, 6.4]);
        assert_eq!(r.chart("gemini", 10080), [5.3, 4.9, 4.8, 4.9]);
    }

    #[test]
    fn a_snapshot_stuck_for_days_recovers_on_the_next_report() {
        let r = Replay::new();
        // As the previous version left it: no memory of any tab, three buckets frozen.
        let opus_week = 1_795_144_000;
        r.0.save_runtime(STATE_KEY, &json!({"buckets": {
            "gemini-5h": {"used_percentage": 6.4, "resets_at": BUSY_RESET, "observed_at": 1_794_815_830_000_i64},
            "gemini-weekly": {"used_percentage": 72.8, "resets_at": WEEK, "observed_at": PEAK_AT},
            "3p-5h": {"used_percentage": 0.0, "resets_at": null, "observed_at": PEAK_AT},
            "3p-weekly": {"used_percentage": 31.0, "resets_at": opus_week, "observed_at": PEAK_AT},
        }})).unwrap();
        r.0.record_usage_history(&[crate::usage_history::Sample { tool: "antigravity", account: "gemini".into(),
            window_minutes: 10080, at: PEAK_AT, used: 72.8, resets_at: Some(WEEK) }]).unwrap();
        let quota = |short, week| {
            let mut q = gemini((short, BUSY_RESET), week);
            q.extend([reported("3p-5h", 0.0, None), reported("3p-weekly", 31.0, Some(opus_week))]);
            q
        };
        let upgraded = 1_794_816_000_000;
        // Idle tabs redraw first. What they hold was fetched after the weekly reading froze, but
        // before the 5-hour one: in a window that is over, between two, or earlier in this one.
        let frozen = r.stored().buckets;
        for (tab, short, week) in [(5, Some((3.0, 1_794_800_000)), 12.0), (6, None, 11.0), (8, Some((2.0, BUSY_RESET)), 3.2)] {
            let mut q = quota(0.0, week);
            q[0] = reported("gemini-5h", short.map_or(0.0, |s| s.0), short.map(|s| s.1));
            r.send(tab, upgraded - 5_000, &q);
            assert_eq!(r.stored().buckets, frozen, "tab {tab}");
        }
        // The current tab needs no new fetch: its 5-hour window began after the readings froze.
        r.send(2, upgraded, &quota(6.4, 4.9));
        assert_eq!(r.gemini(), (6.4, 4.9));
        for bucket in ["gemini-weekly", "3p-5h", "3p-weekly"] {
            assert_eq!(r.observed(bucket), upgraded, "{bucket}");
        }
        assert_eq!(r.chart("gemini", 10080), [72.8, 4.9]);
        // A tab open since the peak has not been heard from since the upgrade.
        r.send(7, upgraded + 5_000, &gemini((40.0, 1_794_674_000), 72.8));
        assert_eq!(r.gemini(), (6.4, 4.9));
        r.send(2, upgraded + 90_000, &quota(6.9, 4.8));
        assert_eq!(r.gemini(), (6.9, 4.8));
        assert_eq!(r.observed("3p-weekly"), upgraded + 90_000);
    }

    #[test]
    fn a_window_that_is_over_does_not_date_the_report_it_came_in() {
        let r = Replay::new();
        // Nothing was reported for a day and a half. The idle tab's window began in that time.
        r.send(1, PEAK_AT, &gemini((40.0, 1_794_674_000), 72.8));
        r.send(2, BUSY_AT, &gemini((3.0, 1_794_800_000), 12.0));
        assert_eq!(r.gemini(), (40.0, 72.8));
        // So the current tab, new to Muster and lower still, is not held against its figures.
        r.send(3, BUSY_AT + 5_000, &gemini((6.4, BUSY_RESET), 4.9));
        assert_eq!(r.gemini(), (6.4, 4.9));
    }

    #[test]
    fn a_drop_in_one_pool_does_not_stop_the_others_from_renewing() {
        let r = Replay::new();
        let quota = |short, opus| {
            let mut q = gemini((short, BUSY_RESET), 24.0);
            q.extend([reported("3p-5h", opus, Some(BUSY_RESET)), reported("3p-weekly", 8.0, Some(WEEK + 9000))]);
            q
        };
        let minute = |m: i64| BUSY_AT + m * 60_000;
        r.send(1, minute(0), &quota(10.0, 5.0));
        // From a tab not heard before, one pool looks newer and the other older.
        r.send(2, minute(1), &quota(11.0, 4.0));
        assert_eq!((r.used("gemini-5h"), r.used("3p-5h")), (11.0, 5.0));
        assert_eq!(r.observed("3p-weekly"), minute(0));
        // Its next fetch came after every stored reading, so all of it holds.
        r.send(2, minute(2), &quota(12.0, 4.0));
        assert_eq!((r.used("gemini-5h"), r.used("3p-5h")), (12.0, 4.0));
        for (bucket, _, _) in BUCKETS {
            assert_eq!(r.observed(bucket), minute(2), "{bucket}");
        }
        assert_eq!(r.chart("3p", 300), [5.0, 4.0]);
    }

    #[test]
    fn a_plan_change_that_lowers_every_bucket_holds_once_a_tab_has_fetched_again() {
        let r = Replay::new();
        let quota = |short, week, opus_short, opus_week| {
            let mut q = gemini((short, BUSY_RESET), week);
            q.extend([reported("3p-5h", opus_short, Some(BUSY_RESET)), reported("3p-weekly", opus_week, Some(WEEK))]);
            q
        };
        let minute = |m: i64| BUSY_AT + m * 60_000;
        let shown = || ["gemini-5h", "gemini-weekly", "3p-5h", "3p-weekly"].map(|b| r.used(b));
        r.send(1, minute(0), &quota(60.0, 40.0, 20.0, 30.0));
        r.send(3, minute(0), &quota(60.0, 40.0, 20.0, 30.0));
        r.send(2, minute(1), &quota(61.0, 40.1, 20.0, 30.0));
        // Tab 1 was last heard before tab 2's reading: these could be older numbers.
        r.send(1, minute(2), &quota(20.0, 12.0, 5.0, 9.0));
        assert_eq!(shown(), [61.0, 40.1, 20.0, 30.0]);
        // Tab 2 still held that reading a minute ago. What replaced it is newer.
        r.send(2, minute(3), &quota(20.1, 12.0, 5.0, 9.0));
        assert_eq!(shown(), [20.1, 12.0, 5.0, 9.0]);
        let settled = r.stored().buckets;
        // Idle tabs redraw the old plan's numbers for as long as they like.
        for m in 4..40 {
            r.send(3, minute(m), &quota(60.0, 40.0, 20.0, 30.0));
            r.send(1, minute(m), &quota(20.0, 12.0, 5.0, 9.0));
            assert_eq!(r.stored().buckets, settled, "minute {m}");
        }
        assert_eq!(r.chart("gemini", 300), [60.0, 61.0, 20.1]);
        assert_eq!(r.chart("gemini", 10080), [40.0, 40.1, 12.0]);
    }

    #[test]
    fn a_callback_landing_after_a_newer_one_does_not_bring_back_the_old_quota() {
        let r = Replay::new();
        let old = gemini((40.0, 1_794_674_000), 72.8);
        r.send(1, PEAK_AT, &old);
        let at = BUSY_AT;
        r.send(1, at, &gemini((5.0, BUSY_RESET), 4.9));
        r.send(1, at + 200, &old);
        assert_eq!(r.gemini(), (5.0, 4.9));
        // The seconds of a reset time can wobble between redraws. That is not another fetch.
        r.send(1, at + 60_000, &gemini((5.0, BUSY_RESET + 1), 4.9));
        let settled = r.stored().buckets;
        r.send(1, at + 120_000, &gemini((5.0, BUSY_RESET), 4.9));
        assert_eq!(r.stored().buckets, settled);
        r.send(1, at + 180_000, &gemini((4.0, BUSY_RESET), 3.0));
        assert_eq!(r.gemini(), (4.0, 3.0));
    }

    #[test]
    fn a_late_callback_leaves_its_tab_unable_to_undo_another_tabs_reading() {
        let r = Replay::new();
        let at = |ms: i64| BUSY_AT + ms;
        r.send(2, at(0), &gemini((6.2, BUSY_RESET), 4.8));
        r.send(1, at(100), &gemini((6.4, BUSY_RESET), 4.9));
        // Tab 2 drew this before its first report above, and draws that one again later.
        r.send(2, at(200), &gemini((5.1, BUSY_RESET), 5.3));
        assert_eq!(r.gemini(), (6.4, 4.9));
        let settled = r.stored().buckets;
        for ms in [7_000, 60_000] {
            r.send(2, at(ms), &gemini((6.2, BUSY_RESET), 4.8));
            assert_eq!(r.stored().buckets, settled, "{ms} ms");
        }
        assert_eq!(r.chart("gemini", 300), [6.2, 6.4]);
        // It is heard again as soon as it has fetched.
        r.send(2, at(90_000), &gemini((6.4, BUSY_RESET), 4.7));
        assert_eq!(r.gemini(), (6.4, 4.7));

        // The late callback can also follow a reading that was itself behind.
        let r = Replay::new();
        r.send(1, at(-60_000), &gemini((6.4, BUSY_RESET), 4.9));
        r.send(2, at(-50_000), &gemini((6.2, BUSY_RESET), 4.8));
        r.send(2, at(-49_800), &gemini((5.1, BUSY_RESET), 5.3));
        assert_eq!(r.gemini(), (6.4, 4.9));

        // Or be the one that says what the tab held: drawn before tab 1's fetch, landing after.
        let r = Replay::new();
        r.send(1, at(600), &gemini((6.4, BUSY_RESET), 4.9));
        r.send(2, at(700), &gemini((5.1, BUSY_RESET), 5.3));
        r.send(2, at(4_000), &gemini((6.2, BUSY_RESET), 4.8));
        assert_eq!(r.gemini(), (6.4, 4.9));
    }

    #[test]
    fn a_reading_another_tab_sent_is_not_taken_for_the_tabs_own() {
        let r = Replay::new();
        let at = |s: i64| BUSY_AT + s * 1000;
        r.send(2, at(0), &gemini((6.2, BUSY_RESET), 4.8));
        r.send(1, at(20), &gemini((6.4, BUSY_RESET), 4.8));
        // This may have been drawn before 20 s, and tab 2's next fetch made before then too. Tab 1's
        // weekly figure is only by chance the one tab 2 held.
        r.send(2, at(21), &gemini((6.2, BUSY_RESET), 4.8));
        r.send(2, at(30), &[reported("gemini-weekly", 5.0, Some(WEEK))]);
        assert_eq!((r.gemini(), r.observed("gemini-weekly")), ((6.4, 4.8), at(20)));
    }

    #[test]
    fn a_late_callback_does_not_make_an_old_reading_look_fresh() {
        let r = Replay::new();
        r.send(1, BUSY_AT, &gemini((6.2, BUSY_RESET), 4.8));
        r.send(1, BUSY_AT + 200, &gemini((5.1, BUSY_RESET), 4.8));
        r.send(1, BUSY_AT + 3 * 3_600_000, &gemini((6.2, BUSY_RESET), 4.8));
        assert_eq!((r.observed("gemini-5h"), r.observed("gemini-weekly")), (BUSY_AT, BUSY_AT));
    }

    #[test]
    fn a_fetch_right_after_a_redraw_counts_once_its_order_is_clear() {
        let r = Replay::new();
        r.send(1, BUSY_AT, &gemini((6.2, BUSY_RESET), 4.8));
        // Too close to the last one to tell which was drawn first.
        r.send(1, BUSY_AT + 1_000, &gemini((2.0, BUSY_RESET), 1.5));
        assert_eq!(r.gemini(), (6.2, 4.8));
        r.send(1, BUSY_AT + 9_000, &gemini((2.0, BUSY_RESET), 1.5));
        assert_eq!(r.gemini(), (2.0, 1.5));
    }

    #[test]
    fn a_higher_weekly_figure_needs_a_later_fetch_too() {
        let r = Replay::new();
        r.send(1, BUSY_AT, &gemini((6.1, BUSY_RESET), 5.3));
        r.send(1, BUSY_AT + 60_000, &gemini((6.2, BUSY_RESET), 4.8));
        let corrected = r.stored().buckets;
        // The 5-hour figure stood still through the correction: a late callback of tab 1's from
        // before it, then tabs not heard before.
        r.send(1, BUSY_AT + 62_000, &gemini((6.2, BUSY_RESET), 5.3));
        r.send(2, BUSY_AT + 64_000, &gemini((6.2, BUSY_RESET), 5.3));
        r.send(3, BUSY_AT + 65_000, &[reported("gemini-weekly", 5.3, Some(WEEK))]);
        assert_eq!(r.stored().buckets, corrected);
        // Tab 2 fetching again shows a rise is real.
        r.send(2, BUSY_AT + 120_000, &gemini((6.2, BUSY_RESET), 4.9));
        assert_eq!(r.gemini(), (6.2, 4.9));
    }

    #[test]
    fn a_bucket_left_out_and_back_again_is_not_a_fetch() {
        let r = Replay::new();
        let at = |s: i64| BUSY_AT + s * 1000;
        let idle = gemini((6.2, BUSY_RESET), 4.8);
        r.send(2, at(0), &idle);
        r.send(1, at(10), &gemini((6.4, BUSY_RESET), 4.9));
        let settled = r.stored().buckets;
        for (s, part) in [(20, &idle[..1]), (30, &idle[..]), (40, &idle[1..]), (50, &idle[..1]), (60, &idle[..])] {
            r.send(2, at(s), part);
            assert_eq!(r.stored().buckets, settled, "{s} s");
        }
        // Tab 3 leaves its weekly figure out at 75 s: that may have changed any time after 65 s.
        r.send(3, at(65), &gemini((6.0, BUSY_RESET), 4.6));
        r.send(1, at(68), &gemini((6.5, BUSY_RESET), 5.0));
        r.send(3, at(75), &[reported("gemini-5h", 6.0, Some(BUSY_RESET))]);
        r.send(3, at(80), &gemini((6.0, BUSY_RESET), 4.7));
        assert_eq!(r.gemini(), (6.5, 5.0));
        // A partial report with a new figure is a fetch, for what it holds.
        r.send(2, at(82), &idle);
        r.send(2, at(90), &[reported("gemini-weekly", 4.5, Some(WEEK))]);
        assert_eq!(r.gemini(), (6.5, 4.5));
    }

    #[test]
    fn a_report_refused_while_the_clock_was_behind_counts_once_it_catches_up() {
        let r = Replay::new();
        r.send(1, BUSY_AT, &gemini((6.2, BUSY_RESET), 4.8));
        let settled = r.stored().buckets;
        let next = gemini((6.9, BUSY_RESET), 4.5);
        r.send(1, BUSY_AT - 60_000, &next);
        assert_eq!(r.stored().buckets, settled);
        r.send(1, BUSY_AT + 10_000, &next);
        assert_eq!(r.gemini(), (6.9, 4.5));
        // A callback that lost a race of milliseconds is not one from before a clock change.
        r.send(2, BUSY_AT + 9_995, &gemini((7.1, BUSY_RESET), 4.4));
        assert_eq!(r.gemini(), (7.1, 4.4));
        assert_eq!(r.observed("gemini-weekly"), BUSY_AT + 10_000);
    }

    /// Tabs fetch, redraw, leave a bucket out and have callbacks land late, at random, while the
    /// 5-hour figure stands still or rises, its window ends and starts, and the weekly figure
    /// wanders. No bucket ever goes back to an earlier fetch or is renewed by one.
    #[test]
    fn no_order_of_callbacks_brings_back_an_earlier_fetch() {
        let mut accepted = 0;
        for seed in 1..=150_u64 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut random = move |n: u64| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state % n
            };
            let mut stored = Stored::default();
            // When agy fetched what is stored, by bucket.
            let mut fetched_at: BTreeMap<&str, i64> = BTreeMap::new();
            let mut receive = |stored: &mut Stored, (at, tab, fetched, report): (i64, SessionId, i64, Vec<Reported>)| {
                let before = stored.buckets.clone();
                merge(stored, (tab, 1), &report, at);
                for r in &report {
                    if stored.buckets.get(r.bucket) != before.get(r.bucket) {
                        let last = fetched_at.insert(r.bucket, fetched).unwrap_or(0);
                        assert!(fetched >= last, "seed {seed}: tab {tab}'s {r:?}, fetched at {fetched}, replaced one from {last}");
                        accepted += 1;
                    }
                }
            };
            let mut now = PEAK_AT;
            let (mut short, mut week) = (Some((10_u64, now / 1000 + 9_000)), 400_u64);
            let mut tabs = vec![None::<(i64, Vec<Reported>)>; 6];
            let mut on_their_way: Vec<(i64, SessionId, i64, Vec<Reported>)> = Vec::new();
            let fetch = |short: Option<(u64, i64)>, week: u64, wobble: i64| vec![
                reported("gemini-5h", short.map_or(0.0, |s| s.0 as f64 / 10.0), short.map(|s| s.1 + wobble)),
                reported("gemini-weekly", week as f64 / 10.0, Some(WEEK)),
                reported("3p-weekly", 31.0, Some(WEEK)),
            ];
            for _ in 0..400 {
                let pause = if random(3) == 0 { 90_000 } else { 2_000 };
                now += 1 + random(pause) as i64;
                short = match short {
                    Some((_, reset)) if reset <= now / 1000 => None,
                    Some((used, reset)) => Some((used + random(3), reset)),
                    None => (random(4) == 0).then_some((1, now / 1000 + 18_000)),
                };
                week = (week + random(3)).saturating_sub(random(3));
                on_their_way.sort_by_key(|c| c.0);
                while on_their_way.first().is_some_and(|c| c.0 <= now) {
                    receive(&mut stored, on_their_way.remove(0));
                }
                let tab = random(6) as usize;
                if tabs[tab].is_none() || random(2) == 0 {
                    tabs[tab] = Some((now, fetch(short, week, random(2) as i64)));
                    if random(3) == 0 {
                        continue; // drawn later
                    }
                }
                let (fetched, mut report) = tabs[tab].clone().unwrap();
                if random(6) == 0 {
                    report.remove(random(3) as usize);
                }
                let delay = if random(5) == 0 { random(CALLBACK_DELAY_MS as u64) } else { random(60) };
                on_their_way.push((now + delay as i64, tab as SessionId, fetched, report));
            }
            on_their_way.sort_by_key(|c| c.0);
            for callback in on_their_way {
                receive(&mut stored, callback);
            }
            // Whatever came before, a tab heard twice gets its second fetch through.
            for (after, week) in [(10_000, 505), (20_000, 77)] {
                let at = now + after;
                receive(&mut stored, (at, 0, at, fetch(Some((900, at / 1000 + 600)), week, 0)));
            }
            assert_eq!(stored.buckets["gemini-weekly"].used_percentage, 7.7, "seed {seed}");
        }
        assert!(accepted > 10_000, "{accepted}");
    }

    /// Many tabs fetch and redraw at random while the weekly figure wanders and sometimes
    /// collapses. Whatever they redraw, the newest quota any of them has sent is shown.
    #[test]
    fn redraws_from_many_tabs_never_replace_a_newer_quota() {
        for seed in 1..=40_u64 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut random = move |n: u64| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state % n
            };
            let mut stored = Stored::default();
            let mut now = PEAK_AT;
            // The server's figures in tenths of a percent: 5-hour, its reset, weekly.
            let (mut short, mut reset, mut week) = (10_u64, now / 1000 + 18_000, 400_u64);
            let mut tabs = vec![None::<(i64, Vec<Reported>)>; 8];
            let mut newest: Option<(i64, Vec<Reported>)> = None;
            for step in 0..400 {
                now += 1000 + random(120_000) as i64;
                (short, reset) = if now / 1000 >= reset { (1, now / 1000 + 18_000) } else { (short + 1 + random(4), reset) };
                week = if random(60) == 0 { random(30) } else { (week + random(8)).saturating_sub(random(8)).min(1000) };
                let tab = random(8) as usize;
                if tabs[tab].is_none() || random(2) == 0 {
                    tabs[tab] = Some((now, gemini((short as f64 / 10.0, reset), week as f64 / 10.0)));
                    if random(4) == 0 {
                        continue; // fetched, but drawn later
                    }
                }
                let (fetched, quota) = tabs[tab].clone().unwrap();
                merge(&mut stored, (tab as SessionId, 1), &quota, now);
                if newest.as_ref().is_none_or(|(at, _)| fetched > *at) {
                    newest = Some((fetched, quota));
                }
                let (_, want) = newest.as_ref().unwrap();
                assert_eq!(stored.buckets["gemini-weekly"].used_percentage, want[1].used_percentage, "seed {seed}, step {step}");
                if want[0].resets_at.unwrap() > now / 1000 {
                    assert_eq!(stored.buckets["gemini-5h"].used_percentage, want[0].used_percentage, "seed {seed}, step {step}");
                }
            }
        }
    }

    #[test]
    fn the_previous_version_reads_this_record_and_this_one_reads_its() {
        // As the previous version declares them.
        #[derive(Serialize, Deserialize)]
        struct OldBucket { used_percentage: f64, resets_at: Option<i64>, observed_at: i64 }
        #[derive(Default, Serialize, Deserialize)]
        #[serde(default)]
        struct OldStored { buckets: BTreeMap<String, OldBucket> }
        let r = Replay::new();
        r.send(1, BUSY_AT, &gemini((5.0, BUSY_RESET), 4.9));
        let old: OldStored = r.0.load_runtime(STATE_KEY).unwrap().unwrap();
        let week = &old.buckets["gemini-weekly"];
        assert_eq!((week.used_percentage, week.resets_at, week.observed_at), (4.9, Some(WEEK), BUSY_AT));
        // It writes the record back without the tabs. Those are learned again.
        r.0.save_runtime(STATE_KEY, &old).unwrap();
        assert!(r.stored().tabs.is_empty());
        r.send(1, BUSY_AT + 60_000, &gemini((5.0, BUSY_RESET), 4.9));
        r.send(1, BUSY_AT + 120_000, &gemini((5.0, BUSY_RESET), 4.7));
        assert_eq!(r.gemini(), (5.0, 4.7));
    }
}
