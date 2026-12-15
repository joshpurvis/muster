//! Codex's plan usage, read from Codex's own session logs. Each turn's `token_count` event
//! carries `rate_limits` (a `primary` and `secondary` window, each with `used_percent`,
//! `window_minutes` and `resets_at`). Muster combines the readings per window across recent
//! sessions (`codex_usage.get`). It sends no request for them.
//!
//! A run Codex refuses at its usage limit writes a short log with no plan figures, only the
//! refusal. Those logs are skipped when looking for figures (so a run of refusals never hides the
//! last ones) and the newest refusal after the figures is reported as `limit`.

use serde::Serialize;
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CodexWindow {
    /// Unix ms of the last accepted event for this window.
    pub observed_at: i64,
    pub window_minutes: i64,
    pub used_percentage: f64,
    /// Unix seconds.
    pub resets_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CodexUsage {
    /// Unix ms of the latest event with an accepted reading.
    pub observed_at: i64,
    pub windows: Vec<CodexWindow>,
    pub plan: Option<String>,
    /// Codex refused a run at its usage limit after these figures were seen.
    pub limit: Option<CodexLimit>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CodexLimit {
    /// Unix ms of the refusal.
    pub at: i64,
    /// Unix seconds Codex said to try again at, when its message gave one.
    pub until: Option<i64>,
    /// The window that ran out: the one that resets when Codex said to try again (the two
    /// times agree to the minute), if any.
    pub window_minutes: Option<i64>,
}

/// Only the tail of a log is read: the newest event is near its end.
const TAIL_BYTES: u64 = 512 * 1024;
/// Logs with figures read, newest first by modification time. Every log is ranked, not only
/// recent day folders: a resumed session keeps writing to the log in the folder of the day it
/// started.
const FILES: usize = 6;
/// Logs looked at in all, for [`FILES`] with figures: refused runs' logs have none.
const SCAN: usize = 60;

/// `$CODEX_HOME`, else `~/.codex` (as the Codex CLI resolves it).
pub fn codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::paths::home_dir().join(".codex"))
}

/// Fold every event in time order. A resumed log can end with a cached reading,
/// and either window can lag even when the other one is current.
pub fn read(home: &Path) -> Option<CodexUsage> {
    read_logs(home).1
}

pub fn read_logs(home: &Path) -> (Vec<CodexUsage>, Option<CodexUsage>) {
    let logs = recent_logs(home);
    let mut all: Vec<_> = logs.iter().flat_map(|t| t.lines().filter(|l| l.contains("\"rate_limits\"")).filter_map(parse_line)).collect();
    all.sort_by_key(|u| u.observed_at);
    let latest = combine(&all, &logs);
    (all, latest)
}

fn combine(all: &[CodexUsage], logs: &[String]) -> Option<CodexUsage> {
    use crate::usage_history::{Change, Point};
    let mut u = CodexUsage { observed_at: 0, windows: Vec::new(), plan: None, limit: None };
    let point = |v: &CodexWindow| Point { at: v.observed_at, used: v.used_percentage, resets_at: v.resets_at };
    for event in all {
        // A different plan has different allowances. Only switch when both plans
        // are known and the new event carries at least one unexpired reading.
        if let (Some(old), Some(new)) = (&u.plan, &event.plan)
            && old != new && event.windows.iter().any(|w| point(w).change(None) != Change::Stale) {
            u.windows.clear();
        }
        for w in &event.windows {
            let old = u.windows.iter_mut().find(|v| v.window_minutes == w.window_minutes);
            if point(w).change(old.as_deref().map(point)) == Change::Stale {
                continue;
            }
            match old {
                Some(v) => *v = w.clone(),
                None => u.windows.push(w.clone()),
            }
            u.observed_at = event.observed_at;
            if event.plan.is_some() {
                u.plan.clone_from(&event.plan);
            }
        }
    }
    if u.windows.is_empty() {
        return None;
    }
    u.limit = logs.iter().flat_map(|t| t.lines().filter_map(parse_limit)).filter(|l| l.at > u.observed_at)
        .max_by_key(|l| l.at)
        .map(|l| CodexLimit {
            window_minutes: u.windows.iter()
                .find(|w| matches!((w.resets_at, l.until), (Some(r), Some(t)) if r.abs_diff(t) <= 120))
                .map(|w| w.window_minutes),
            ..l
        });
    Some(u)
}

/// The tails of the newest session logs, by modification time, up to the [`FILES`]th that has
/// figures: the logs of refused runs in between come along (they carry the refusals).
fn recent_logs(home: &Path) -> Vec<String> {
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = day_dirs(&home.join("sessions"))
        .into_iter()
        .flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    let mut out = Vec::new();
    let mut with_figures = 0;
    for (_, p) in files.into_iter().take(SCAN) {
        let Some(t) = tail(&p) else { continue };
        if last_in(&t).is_some() {
            with_figures += 1;
        }
        out.push(t);
        if with_figures == FILES {
            break;
        }
    }
    out
}

/// Every sessions/YYYY/MM/DD folder (only their files' metadata is read).
fn day_dirs(root: &Path) -> Vec<PathBuf> {
    let dirs = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()
    };
    dirs(root).iter().flat_map(|y| dirs(y)).flat_map(|m| dirs(&m)).collect()
}

/// The last [`TAIL_BYTES`] of a log. A cut-off first line simply fails to parse.
fn tail(path: &Path) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES))).ok()?;
    let mut buf = Vec::new();
    f.take(TAIL_BYTES).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn last_in(tail: &str) -> Option<CodexUsage> {
    tail.lines().rev().filter(|l| l.contains("\"rate_limits\"")).find_map(parse_line)
}

/// One log line, if it ends a run Codex refused at its usage limit.
fn parse_limit(line: &str) -> Option<CodexLimit> {
    if !line.contains("usage_limit_exceeded") {
        return None;
    }
    let v: Value = serde_json::from_str(line).ok()?;
    let error = v.get("payload")?.get("error")?;
    if error.get("codex_error_info").and_then(Value::as_str) != Some("usage_limit_exceeded") {
        return None;
    }
    let at = parse_ts(v.get("timestamp")?.as_str()?)?;
    let until = error.get("message").and_then(Value::as_str).and_then(retry_at);
    Some(CodexLimit { at, until, window_minutes: None })
}

/// "… or try again at Dec 13th, 2026 4:06 AM." as Unix seconds, in this machine's time zone
/// (Codex writes it in local time).
fn retry_at(message: &str) -> Option<i64> {
    let s = message.rsplit_once("try again at ")?.1.trim_end().trim_end_matches('.');
    // "13th" -> "13": strtime has no ordinal suffixes.
    let (month, rest) = s.split_once(' ')?;
    let digits = rest.find(|c: char| !c.is_ascii_digit())?;
    let rest = format!("{}{}", &rest[..digits], rest[digits..].trim_start_matches(|c: char| c.is_ascii_alphabetic()));
    let dt = jiff::fmt::strtime::parse("%b %d, %Y %I:%M %p", format!("{month} {rest}")).ok()?.to_datetime().ok()?;
    Some(dt.to_zoned(jiff::tz::TimeZone::system()).ok()?.timestamp().as_second())
}

/// One log line, if it is an event with Codex's own plan limits.
fn parse_line(line: &str) -> Option<CodexUsage> {
    let v: Value = serde_json::from_str(line).ok()?;
    let limits = v.get("payload")?.get("rate_limits")?;
    // Other limit ids (e.g. "premium") are separate allowances, not the plan's.
    if limits.get("limit_id").and_then(Value::as_str).is_some_and(|id| id != "codex") {
        return None;
    }
    let observed_at = parse_ts(v.get("timestamp")?.as_str()?)?;
    let windows: Vec<CodexWindow> = ["primary", "secondary"]
        .iter()
        .filter_map(|k| {
            let w = limits.get(*k)?;
            let minutes = w.get("window_minutes")?.as_i64().filter(|m| *m > 0)?;
            let resets_at = w.get("resets_at").and_then(Value::as_i64).or_else(|| {
                w.get("resets_in_seconds").and_then(Value::as_i64).and_then(|s| (observed_at / 1000).checked_add(s))
            });
            let used_percentage = w.get("used_percent")?.as_f64().filter(|u| (0.0..=100.0).contains(u))?;
            Some(CodexWindow { observed_at, window_minutes: minutes, used_percentage, resets_at })
        })
        .collect();
    if windows.is_empty() {
        return None;
    }
    let plan = limits.get("plan_type").and_then(Value::as_str).map(str::to_string);
    Some(CodexUsage { observed_at, windows, plan, limit: None })
}

/// "2026-11-11T07:48:58.963Z" as Unix ms (UTC only, as Codex writes it).
pub(crate) fn parse_ts(s: &str) -> Option<i64> {
    let s = s.strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut d = date.splitn(3, '-').map(|x| x.parse::<i64>().ok());
    let (y, mo, da) = (d.next()??, d.next()??, d.next()??);
    let (hms, frac) = time.split_once('.').unwrap_or((time, ""));
    let mut t = hms.splitn(3, ':').map(|x| x.parse::<i64>().ok());
    let (h, mi, se) = (t.next()??, t.next()??, t.next()??);
    // Years 0-9999 only: the arithmetic below can't overflow, whatever the input says.
    if !(0..=9999).contains(&y) || !(1..=12).contains(&mo) || !(1..=31).contains(&da) || !(0..=23).contains(&h)
        || !(0..=59).contains(&mi) || !(0..=60).contains(&se) {
        return None;
    }
    let ms = format!("{:0<3}", frac.get(..frac.len().min(3))?).parse::<i64>().ok()?;
    // Days from civil (Howard Hinnant).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + da - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + h) * 60 + mi) * 60_000 + se * 1000 + ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &str = r#"{"timestamp":"2026-11-11T07:48:58.963Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"limit_id":"codex","primary":{"used_percent":12.5,"window_minutes":10080,"resets_at":1794984412},"secondary":null,"plan_type":"prolite"}}}"#;

    #[test]
    fn timestamps_parse_as_utc_ms() {
        assert_eq!(parse_ts("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_ts("2000-02-29T00:00:00.5Z"), Some(951_782_400_500));
        assert_eq!(parse_ts("2026-11-11T07:48:58.963Z"), Some(1_794_383_338_963));
        assert_eq!(parse_ts("2026-11-11T07:48:58+01:00"), None);
        assert_eq!(parse_ts("2026-13-11T07:48:58Z"), None);
        // Out-of-range parts are refused, never overflowed.
        assert_eq!(parse_ts("9223372036854775807-01-01T00:00:00Z"), None);
        assert_eq!(parse_ts("10000-01-01T00:00:00Z"), None);
        assert_eq!(parse_ts("2026-11-11T-1:00:00Z"), None);
    }

    #[test]
    fn a_token_count_line_gives_the_plan_windows() {
        let u = parse_line(LINE).unwrap();
        assert_eq!(u.observed_at, 1_794_383_338_963);
        assert_eq!(u.plan.as_deref(), Some("prolite"));
        assert_eq!(u.windows, vec![CodexWindow { observed_at: u.observed_at, window_minutes: 10080, used_percentage: 12.5, resets_at: Some(1794984412) }]);
    }

    #[test]
    fn other_limits_and_empty_windows_are_skipped() {
        assert_eq!(parse_line(&LINE.replace("\"codex\"", "\"premium\"")), None);
        assert_eq!(parse_line(&LINE.replace("10080", "0")), None);
        let older = LINE.replace(",\"resets_at\":1794984412", ",\"resets_in_seconds\":60");
        assert_eq!(parse_line(&older).unwrap().windows[0].resets_at, Some(1_794_383_338 + 60));
    }

    #[test]
    fn usage_codex_only_an_explicit_plan_change_replaces_the_previous_windows() {
        let event = |hour, plan: Option<&str>, used| {
            let mut line: Value = serde_json::from_str(LINE).unwrap();
            line["timestamp"] = serde_json::json!(format!("2026-11-11T{hour:02}:00:00Z"));
            line["payload"]["rate_limits"]["plan_type"] = serde_json::json!(plan);
            line["payload"]["rate_limits"]["primary"]["used_percent"] = serde_json::json!(used);
            parse_line(&line.to_string()).unwrap()
        };
        let mut initial = event(8, Some("basic"), 75);
        initial.windows.push(CodexWindow { window_minutes: 300, ..initial.windows[0].clone() });
        let mut events = vec![initial, event(9, None, 77), event(10, None, 5), event(11, Some("basic"), 6)];
        assert_eq!(combine(&events, &[]).unwrap().windows[0].used_percentage, 77.0);
        events.push(event(12, Some("plus"), 12));
        let upgraded = combine(&events, &[]).unwrap();
        assert_eq!(upgraded.plan.as_deref(), Some("plus"));
        assert_eq!(upgraded.windows, events[4].windows);
        events.push(event(13, Some("plus"), 9));
        assert_eq!(combine(&events, &[]).unwrap(), upgraded);
    }

    #[test]
    fn usage_resumed_and_concurrent_logs_cannot_roll_back_either_window() {
        let home = std::env::temp_dir().join(format!("muster-codex-lag-{:x}", rand::random::<u64>()));
        let day = home.join("sessions/2026/11/11");
        std::fs::create_dir_all(&day).unwrap();
        let event = |hour, short, reset, week, jitter: i64| serde_json::json!({
            "timestamp": format!("2026-11-11T{hour:02}:00:00Z"),
            "payload": {"type":"token_count","rate_limits":{
                "primary":{"window_minutes":300,"used_percent":short,"resets_at":reset},
                "secondary":{"window_minutes":10080,"used_percent":week,"resets_at":1794984412 + jitter}
            }}
        }).to_string();
        let old = parse_ts("2026-11-11T10:00:00Z").unwrap() / 1000;
        let new = old + 18_000;
        std::fs::write(day.join("a.jsonl"), event(8, 9, old, 18, 0)).unwrap();
        std::fs::write(day.join("b.jsonl"), event(9, 10, old + 1, 17, 1)).unwrap();
        let figures = || read(&home).unwrap().windows.iter().map(|w| w.used_percentage).collect::<Vec<_>>();
        assert_eq!(figures(), [10.0, 18.0]);
        assert_eq!(read(&home).unwrap().windows[1].observed_at, (old - 7200) * 1000);
        // Even the last line in the same tail can lag an earlier event.
        std::fs::write(day.join("b.jsonl"), [event(10, 0, new, 19, 0), event(11, 9, old, 17, 1)].join("\n")).unwrap();
        assert_eq!(figures(), [0.0, 19.0]);
        assert_eq!(read(&home).unwrap().observed_at, old * 1000);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn the_newest_observation_in_recent_logs_wins() {
        let home = std::env::temp_dir().join(format!("muster-codex-usage-{}", std::process::id()));
        let day = home.join("sessions/2026/11/11");
        std::fs::create_dir_all(&day).unwrap();
        let newer = LINE.replace("07:48:58", "08:00:00").replace("12.5", "40");
        std::fs::write(day.join("a.jsonl"), format!("{{\"cut line\n{LINE}\n{{\"timestamp\":\"x\"}}\n")).unwrap();
        std::fs::write(day.join("b.jsonl"), format!("{newer}\n")).unwrap();
        std::fs::write(day.join("c.txt"), &newer).unwrap();
        assert_eq!(read(&home).unwrap().windows[0].used_percentage, 40.0);
        // A session started long ago and resumed today writes to its old day folder.
        let old_day = home.join("sessions/2026/01/02");
        std::fs::create_dir_all(&old_day).unwrap();
        let resumed = LINE.replace("07:48:58", "09:00:00").replace("12.5", "55");
        std::fs::write(old_day.join("r.jsonl"), format!("{resumed}\n")).unwrap();
        assert_eq!(read(&home).unwrap().windows[0].used_percentage, 55.0);
        // The history takes every reading, oldest first.
        let all: Vec<f64> = read_logs(&home).0.iter().map(|u| u.windows[0].used_percentage).collect();
        assert_eq!(all, vec![12.5, 40.0, 55.0]);
        assert_eq!(read(&home.join("missing")), None);
        assert!(read_logs(&home.join("missing")).0.is_empty());
        std::fs::remove_dir_all(&home).unwrap();
    }

    /// The end of a run Codex refused at its usage limit, as Codex 0.9x writes it.
    const REFUSED: &str = r#"{"timestamp":"2026-11-11T09:30:00.000Z","type":"event_msg","payload":{"type":"task_complete","error":{"message":"You\u2019ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at Dec 13th, 2026 4:06 AM.","codex_error_info":"usage_limit_exceeded"}}}"#;
    const PREMIUM: &str = r#"{"timestamp":"2026-11-11T09:30:00.000Z","type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":{"limit_id":"premium","primary":null,"secondary":null}}}"#;

    #[test]
    fn refused_runs_never_hide_the_last_figures_and_report_the_limit() {
        let home = std::env::temp_dir().join(format!("muster-codex-refused-{}", std::process::id()));
        let day = home.join("sessions/2026/11/11");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(day.join("real.jsonl"), format!("{LINE}\n")).unwrap();
        // More refused runs than FILES, each newer than the figures.
        for i in 0..FILES + 4 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            std::fs::write(day.join(format!("refused-{i}.jsonl")), format!("{PREMIUM}\n{REFUSED}\n")).unwrap();
        }
        let u = read(&home).expect("the figures before the refusals");
        assert_eq!(u.windows[0].used_percentage, 12.5);
        let limit = u.limit.expect("the refusal after them");
        assert_eq!(limit.at, parse_ts("2026-11-11T09:30:00.000Z").unwrap());
        let want = jiff::civil::date(2026, 12, 13).at(4, 6, 0, 0).to_zoned(jiff::tz::TimeZone::system()).unwrap();
        assert_eq!(limit.until, Some(want.timestamp().as_second()));
        // LINE's weekly window resets at 1794984412 (18 Nov), not then: no window ran out.
        assert_eq!(limit.window_minutes, None);
        assert_eq!(read_logs(&home).0.len(), 1);
        // A window that resets when Codex said to try again is the one that ran out.
        let until = want.timestamp().as_second();
        std::fs::write(day.join("real.jsonl"), format!("{}\n", LINE.replace("1794984412", &(until + 33).to_string()))).unwrap();
        let u = read(&home).unwrap();
        assert_eq!(u.limit.as_ref().unwrap().window_minutes, Some(10080));
        assert_eq!(crate::usage_history::codex_limit_sample(&u).map(|s| (s.used, s.at, s.window_minutes)),
            Some((100.0, limit.at, 10080)));
        // An earlier window redrawn after a refusal cannot clear it. A current reading can.
        let later = LINE.replace("07:48:58", "10:00:00");
        std::fs::write(day.join("later.jsonl"), &later).unwrap();
        assert_eq!(read(&home).unwrap().limit, u.limit);
        std::fs::write(day.join("later.jsonl"), later.replace("1794984412", &(until + 33).to_string())).unwrap();
        assert_eq!(read(&home).unwrap().limit, None);
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn retry_times_parse_and_odd_ones_give_none() {
        let want = jiff::civil::date(2026, 12, 1).at(13, 5, 0, 0).to_zoned(jiff::tz::TimeZone::system()).unwrap();
        assert_eq!(retry_at("… or try again at Dec 1st, 2026 1:05 PM."), Some(want.timestamp().as_second()));
        assert_eq!(retry_at("You've hit your usage limit."), None);
        assert_eq!(retry_at("try again at sometime later."), None);
        assert_eq!(parse_limit(PREMIUM), None);
        assert_eq!(parse_limit(&REFUSED.replace("\"codex_error_info\":\"usage_limit_exceeded\"", "\"codex_error_info\":\"other\"")), None);
    }
}
