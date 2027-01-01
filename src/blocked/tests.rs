//! Real hub, store and tool calls; only time and the guard log are made up.
use super::*;
use crate::agents::{Origin, Route};
use crate::model::EventKind;
use crate::store::{Store, StoredSession};
use crate::{agents, cards, questions};
use serde_json::json;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

const HOUR: i64 = 3_600_000;
const SHOP: &str = "/work/shop";
const BAKERY: &str = "/work/bakery";

/// Session 1 (Codex) and 3 (Claude) in the shop, 2 (Claude) in the bakery, which is another
/// workspace. None is a named agent.
fn hub() -> Arc<Hub> {
    hub_with(|_| ())
}

/// `hub` with what `more` adds to its store.
fn hub_with(more: impl FnOnce(&Store)) -> Arc<Hub> {
    use crate::mcp::guard::{test_channel, test_session};
    let store = Store::open_memory().unwrap();
    for (name, cwd) in [("Shop", SHOP), ("Bakery", BAKERY)] {
        let mut channel = test_channel(0);
        channel.workspace_id = store.insert_workspace(name, cwd, false, 0).unwrap();
        channel.cwd = cwd.into();
        store.insert_channel(&channel).unwrap();
    }
    for (kind, channel, cwd) in [(SessionKind::Codex, 1, SHOP), (SessionKind::Claude, 2, BAKERY), (SessionKind::Claude, 1, SHOP)] {
        let mut info = test_session(0, None);
        (info.kind, info.channel_id, info.cwd) = (kind, channel, cwd.into());
        store.insert_session(&StoredSession { info, extra_args: vec![] }).unwrap();
    }
    more(&store);
    Hub::new(crate::hub::HubConfig {
        port: 0, client_token: "test".into(), muster_bin: "/bin/true".into(), terminal_host: None, openrouter_key: None,
    }, store).unwrap()
}

/// Make session `sid` the named agent `name`.
fn named(hub: &Arc<Hub>, sid: SessionId, name: &str, kind: SessionKind) -> i64 {
    let agent = agents::create(hub, serde_json::from_value(json!({"name": name, "kind": kind})).unwrap()).unwrap();
    hub.agents().link_session(hub.store(), agent.id, Some(sid)).unwrap();
    agent.id
}

/// `sid` called `tool` for `to` (`super::called`, without its thread).
fn called(hub: &Hub, sid: SessionId, tool: &str, to: Option<Receiver>, end: End) {
    ended(hub, sid, &Call { tool: tool.into(), target: to.as_ref().map(Receiver::label), to }, end);
}
/// The named agent `name`, or one that isn't there any more.
fn to(hub: &Hub, name: &str) -> Option<Receiver> {
    Some(hub.agents().get(name).map_or_else(|| Receiver::Agent { id: 0, name: name.into() }, |a| Receiver::agent(&a)))
}
const CODEX: Option<Receiver> = Some(Receiver::Start(SessionKind::Codex));
fn deny(hub: &Hub, sid: SessionId, tool: &str, said: &str) {
    called(hub, sid, tool, None, End::Guarded { cwd: if sid == 2 { BAKERY } else { SHOP }.into(), said: vec![said.into()] });
}
fn done(hub: &Hub, sid: SessionId, tool: &str) {
    called(hub, sid, tool, None, End::Done);
}
/// (tool, source, is it open), oldest first.
fn rows(hub: &Hub) -> Vec<(String, String, bool)> {
    events(hub).into_iter().map(|e| (e.tool.clone(), e.source.clone(), e.open())).collect()
}
/// The ledger in the order it was stored.
fn events(hub: &Hub) -> Vec<Event> {
    let mut all = hub.store().blocked_events(None, false, 500).unwrap();
    all.sort_by_key(|e| e.id);
    all
}
fn check(hub: &Hub, now: i64) {
    check_blocked_watchdogs(hub, now).unwrap();
}
/// The one card about blocked work, if there ever was one.
fn card(hub: &Hub) -> Option<Value> {
    let mut all = hub.store().cards(Some(cards::WATCHDOG), None, None, None, 9).unwrap();
    assert!(all.len() <= 1);
    all.pop().map(|c| json!(c))
}
fn open_card(hub: &Hub) -> Option<Value> {
    card(hub).filter(|c| c["status"] == "open")
}
fn human(hub: &Arc<Hub>, action: &str, more: Value) -> Value {
    let mut args = json!({"id": card(hub).unwrap()["id"]});
    args.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    cards::human(hub, action, args).unwrap()
}

// ----- the guard log -----

struct Log(tempfile::TempDir);
impl Log {
    fn new() -> Self {
        Log(tempfile::tempdir().unwrap())
    }
    fn path(&self) -> std::path::PathBuf {
        self.0.path().join("refused.jsonl")
    }
    fn add(&self, bytes: impl AsRef<[u8]>) {
        std::fs::OpenOptions::new().create(true).append(true).open(self.path()).unwrap().write_all(bytes.as_ref()).unwrap();
    }
    /// Session `sid` got through with `tool` while the log is as it is now.
    fn done(&self, hub: &Hub, sid: SessionId, tool: &str) {
        succeeded(hub, sid, tool, None, &[Kind::GuardDenied], Some(&self.path())).unwrap();
    }
    fn read(&self, hub: &Hub) -> usize {
        log::ingest(hub, &self.path(), now_ms()).unwrap()
    }
}
fn line(at: i64, tool: &str, cwd: &str, why: &str) -> String {
    format!("{}\n", json!({"at": at, "tool": tool, "cwd": cwd, "card": "Which bread?", "why": why}))
}

#[test]
fn log_times_read_in_every_form() {
    let now = 1_900_000_000_000;
    let at = |v: Value| log::parse(json!({"tool": "post_pr", "at": v}).to_string().as_bytes(), now).unwrap().at;
    let local = |h, m, s| jiff::civil::date(2026, 3, 4).at(h, m, s, 0).to_zoned(jiff::tz::TimeZone::system()).unwrap().timestamp().as_millisecond();
    assert_eq!(at(json!("2026-03-04 09:30")), local(9, 30, 0));
    assert_eq!(at(json!("2026-03-04T09:30:15")), local(9, 30, 15));
    let utc = "2026-03-04T09:30:15Z".parse::<jiff::Timestamp>().unwrap().as_millisecond();
    assert_eq!(at(json!("2026-03-04T10:30:15+01:00")), utc);
    for v in [json!(utc), json!(utc / 1000), json!((utc / 1000).to_string())] { assert_eq!(at(v), utc); }
    // No time, one that doesn't read and one that lies ahead all count as now.
    for v in [Value::Null, json!("yesterday"), json!(now + 5), json!(-4), json!(i64::MIN), json!(i64::MIN.to_string()), json!(-1e300), json!({})] { assert_eq!(at(v), now); }
    for bad in ["", "7", "[]", "{\"tool\":7}", "{\"tool\":\"\"}", "{\"tool\":\"post_pr\""] {
        assert_eq!(log::parse(bad.as_bytes(), now), None, "{bad}");
    }
}

#[test]
fn the_log_is_read_once_and_survives_bad_lines() {
    let (hub, log) = (hub(), Log::new());
    let now = now_ms();
    assert_eq!(log.read(&hub), 0, "no file yet");
    log.add("not JSON\n\n{\"tool\":7}\n");
    log.add(line(now - 5000, "mcp__muster__post_pr", BAKERY, "Say what changed."));
    log.add([format!("{{\"at\":{now},").as_bytes(), b"\"tool\":\"post_pr\",\"cwd\":\"/work/bakery\",\"why\":\"caf\xff\"}\n"].concat());
    // Without a time, a line that was there before the first read can be months old.
    log.add("{\"tool\":\"post_pr\",\"cwd\":\"/work/bakery\",\"why\":\"Some day\"}\n");
    log.add(b"\xff\xfe\x00\n");
    let half = line(now - 4000, "post_question", BAKERY, "Give an example.");
    log.add(&half[..30]);
    assert_eq!(log.read(&hub), 2);
    assert_eq!(log.read(&hub), 0, "the same lines again");
    // The rest of a line that was still being written.
    log.add(&half[30..]);
    assert_eq!(log.read(&hub), 1);
    // And one that came since is from now.
    log.add("{\"tool\":\"post_card\",\"cwd\":\"/work/bakery\",\"why\":\"Today\"}\n");
    assert_eq!(log.read(&hub), 1);
    let got: Vec<_> = events(&hub).into_iter().map(|e| (e.tool, e.reason, e.session_id, e.source)).collect();
    assert_eq!(got, [
        ("post_pr".into(), "Say what changed.".into(), Some(2), GUARD_LOG.into()),
        ("post_pr".into(), "caf\u{fffd}".into(), Some(2), GUARD_LOG.into()),
        ("post_question".into(), "Give an example.".into(), Some(2), GUARD_LOG.into()),
        ("post_card".into(), "Today".into(), Some(2), GUARD_LOG.into()),
    ]);
}

#[test]
fn a_shortened_or_replaced_log_starts_over_without_counting_twice() {
    let (hub, log) = (hub(), Log::new());
    let now = now_ms();
    let old: Vec<String> = (0..5).map(|i| line(now - 60_000 + i, "post_pr", BAKERY, &format!("Reason {i}"))).collect();
    log.add(old.concat());
    assert_eq!(log.read(&hub), 5);
    // Cut to its newest lines, then one more.
    std::fs::write(log.path(), old[3..].concat() + &line(now - 1000, "post_pr", BAKERY, "Reason 5")).unwrap();
    assert_eq!(log.read(&hub), 1);
    assert_eq!(log.read(&hub), 0);
    // Another file, longer than the place read up to, that kept one.
    let newer: String = (0..9).map(|i| line(now - 500 + i, "post_pr", BAKERY, &format!("After rotation {i}"))).collect();
    std::fs::write(log.path(), line(now - 1000, "post_pr", BAKERY, "Reason 5") + &newer).unwrap();
    assert_eq!(log.read(&hub), 9);
    // Emptied, then written again. And gone for a while.
    std::fs::write(log.path(), "").unwrap();
    assert_eq!(log.read(&hub), 0);
    std::fs::remove_file(log.path()).unwrap();
    assert_eq!(log.read(&hub), 0);
    log.add(line(now, "post_pr", BAKERY, "Back again"));
    assert_eq!(log.read(&hub), 1);
    assert_eq!(events(&hub).len(), 16);
}

/// The log names only the minute, so two refusals can have the same line.
#[test]
fn equal_lines_count_as_often_as_they_were_written() {
    let minute = now_ms() / 60_000 * 60_000;
    let same = line(minute, "post_pr", BAKERY, "Say what changed.");
    for lose_the_mark in [false, true] {
        let (hub, log) = (hub(), Log::new());
        log.add(line(minute - 60_000, "post_pr", BAKERY, "Earlier") + &same + &same);
        assert_eq!(log.read(&hub), 3);
        // Both kept, and a third in that minute.
        let again = same.repeat(3);
        if lose_the_mark {
            log.add(&same);
            hub.store().save_runtime(LogMark::KEY, &"nowhere").unwrap();
        } else {
            std::fs::write(log.path(), &again).unwrap();
        }
        assert_eq!(log.read(&hub), 1);
        assert_eq!(events(&hub).len(), 4);
        // Once more, with nothing new, and then two at once.
        hub.store().save_runtime(LogMark::KEY, &7).unwrap();
        assert_eq!(log.read(&hub), 0);
        log.add(same.repeat(2));
        assert_eq!(log.read(&hub), 2);
        // A row that has a line of its own keeps it, too.
        deny(&hub, 2, "post_question", "Give an example. Post it again.");
        log.add(line(minute, "post_question", BAKERY, "Give an example."));
        assert_eq!(log.read(&hub), 1);
        hub.store().save_runtime(LogMark::KEY, &7).unwrap();
        assert_eq!(log.read(&hub), 0);
        assert_eq!(events(&hub).len(), 7);
    }
}

/// A first read, or a file that took the log's place, can take several checks.
#[test]
fn a_long_log_is_read_over_several_checks_by_the_same_rules() {
    let (hub, log) = (hub(), Log::new());
    let now = now_ms();
    crate::prs::tool(&hub, 2, "post_pr", pr(12)).unwrap();
    let filler = |i: i64| json!({"at": now - 30 * HOUR + i, "tool": "post_pr", "cwd": BAKERY, "card": "x".repeat(100_000), "why": "Long ago"}).to_string() + "\n";
    let recent = |i: i64| line(now - 2 * HOUR + i, "post_pr", BAKERY, &format!("Fixed since {i}")) + &line(now - 2 * HOUR + i, "post_question", BAKERY, &format!("Reason {i}"));
    let all: String = (0..100).map(|i| filler(i) + &recent(i)).collect();
    log.add(&all);
    let first = log.read(&hub);
    assert!((1..100).contains(&first), "one check reads only part of it: {first}");
    // What comes after the scan began is new, whatever was posted before.
    log.add(line(now - 3 * HOUR, "post_pr", BAKERY, "Late"));
    assert_eq!((log.read(&hub), log.read(&hub)), (101 - first, 0));
    let reasons = || events(&hub).iter().map(|e| 1 + e.details.repeats).sum::<u32>();
    assert_eq!((reasons(), events(&hub).iter().filter(|e| e.tool == "post_pr").count()), (101, 1));
    // All of it again behind another start: only the new line counts, though it takes two checks.
    std::fs::write(log.path(), line(now, "post_card", BAKERY, "New start") + &all).unwrap();
    assert_eq!((log.read(&hub), log.read(&hub), log.read(&hub)), (1, 0, 0));
}

#[test]
fn an_endless_line_or_a_strange_file_never_stops_the_check() {
    let (hub, log) = (hub(), Log::new());
    log.add(vec![b'x'; (1 << 20) + 9]);
    assert_eq!(log.read(&hub), 0);
    log.add("\n".to_string() + &line(now_ms(), "post_pr", BAKERY, "After it"));
    assert_eq!(log.read(&hub), 1);
    // A damaged place starts over, and finds nothing it hasn't read.
    hub.store().save_runtime(LogMark::KEY, &"nowhere").unwrap();
    assert_eq!(log.read(&hub), 0);
    assert!(log::ingest(&hub, log.0.path(), now_ms()).unwrap_err().to_string().contains("not a regular file"));
    let fifo = log.0.path().join("fifo");
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    assert!(log::ingest(&hub, &fifo, now_ms()).is_err());
}

#[test]
fn the_first_read_takes_a_day_and_leaves_out_what_was_posted_since() {
    let (hub, log) = (hub(), Log::new());
    let now = now_ms();
    questions::post(&hub, 2, question()).unwrap();
    crate::prs::tool(&hub, 1, "post_pr", pr(12)).unwrap();
    hub.edit_session_for_test(3, |s| s.kind = SessionKind::Shell);
    log.add(line(now - 30 * HOUR, "post_pr", BAKERY, "Long ago"));
    log.add(line(now - 2 * HOUR, "post_question", BAKERY, "Fixed since"));
    log.add(line(now - 2 * HOUR, "post_pr", SHOP, "Fixed since"));
    log.add(line(now - 2 * HOUR, "post_pr", BAKERY, "Still open"));
    assert_eq!(log.read(&hub), 1);
    assert_eq!(events(&hub)[0].reason, "Still open");
    // Later reads keep every line: a success settles those (`Success`).
    log.add(line(now - 1000, "post_question", BAKERY, "New"));
    assert_eq!(log.read(&hub), 1);
}

#[test]
fn two_readers_never_keep_a_line_twice() {
    let (hub, log) = (hub(), Log::new());
    for i in 0..200 { log.add(line(now_ms() - 1000, "post_pr", BAKERY, &format!("Reason {i}"))); }
    let read: usize = std::thread::scope(|s| {
        let all: Vec<_> = (0..4).map(|_| s.spawn(|| log.read(&hub))).collect();
        all.into_iter().map(|t| t.join().unwrap()).sum()
    });
    assert_eq!(read, 200);
    let total: u32 = events(&hub).iter().map(|e| 1 + e.details.repeats).sum();
    assert_eq!(total, 200);
}

#[test]
fn a_line_names_the_session_of_its_folder_or_only_the_folder() {
    let (hub, log) = (hub(), Log::new());
    let now = now_ms();
    let baker = named(&hub, 2, "baker", SessionKind::Claude);
    let home = hub.agents().by_id(baker).unwrap().home_dir;
    let outside = crate::paths::home_dir().join("elsewhere");
    for cwd in [BAKERY, "/work/bakery/oven/notes", &home, SHOP, "/work/bakery-two", outside.to_str().unwrap(), "/", ""] {
        log.add(line(now, "post_pr", cwd, "Say what changed."));
    }
    log.read(&hub);
    let got: Vec<_> = events(&hub).into_iter().map(|e| (e.agent_id, e.session_id, e.details.dir)).collect();
    let dir = |d: &str| Some(d.to_string());
    assert_eq!(got[..4], [
        (Some(baker), Some(2), dir(BAKERY)), (Some(baker), Some(2), dir(BAKERY)), (Some(baker), Some(2), dir(&home)),
        // Muster runs Codex's guards itself, so this is the Claude session's.
        (None, Some(3), dir(SHOP)),
    ]);
    assert_eq!(got[4..], [
        (None, None, dir("/work/bakery-two")), (None, None, dir(outside.to_str().unwrap())), (None, None, dir("/")), (None, None, None),
    ]);
    // Two Claude sessions in one folder: nobody is named, but their refusals still count together.
    hub.edit_session_for_test(1, |s| s.kind = SessionKind::Claude);
    let before = events(&hub).len();
    for cwd in [SHOP, "/work/shop/src"] { log.add(line(now, "post_question", cwd, "Give an example.")); }
    log.read(&hub);
    let new = &events(&hub)[before..];
    assert!(new.iter().all(|e| e.agent_id.is_none() && e.session_id.is_none() && e.actor_key() == "cwd:/work/shop"), "{new:?}");
    check(&hub, now_ms());
    let c = open_card(&hub).unwrap();
    assert!(c["summary"].as_str().unwrap().contains("An agent in shop: a guard refused post_question 2 times"));
    assert_eq!(c["copy_blocks"][1]["label"], "Message for an agent in shop");
    // Whoever of them gets through settles it. The baker's three refusals above stay.
    done(&hub, 3, "post_question");
    let left = open_card(&hub).unwrap();
    assert_eq!((&left["title"], &left["covered_events"]), (&json!("Blocked work · 1 item stopped"), &json!([1, 2, 3])));
}

#[test]
fn card_writers_own_checks_stop_nobody() {
    let (hub, log) = (hub(), Log::new());
    let writer = named(&hub, 2, "scribe", SessionKind::Claude);
    let home = hub.agents().by_id(writer).unwrap().home_dir;
    hub.store().save_runtime("card-writer", &"scribe").unwrap();
    log.add(line(now_ms(), "post_pr", &home, "Too long."));
    log.add(line(now_ms(), "post_pr", SHOP, "Say what changed."));
    assert_eq!(log.read(&hub), 1);
    // Without its agent the checks run in the root folder.
    hub.store().save_runtime("card-writer", &"nobody").unwrap();
    log.add(line(now_ms(), "post_pr", "/", "Too long."));
    assert_eq!(log.read(&hub), 0);
}

// ----- one refusal, two reports -----

#[test]
fn a_refusal_and_its_log_line_count_once_in_either_order() {
    // Guards join their findings, add how to fix them, and log the start of that.
    let said = "Say who it is for.  Give\nan example. Then post it again.";
    let why = "Say who it is for. Give an exam";
    for logged_first in [false, true] {
        let (hub, log) = (hub(), Log::new());
        let add = |n| for _ in 0..n { log.add(line(now_ms() - 40_000, "post_question", SHOP, why)) };
        if logged_first {
            add(1);
            log.read(&hub);
            // Without the row, this looked like the Claude session's.
            assert_eq!(events(&hub)[0].session_id, Some(3));
            deny(&hub, 1, "post_question", said);
        } else {
            deny(&hub, 1, "post_question", said);
            add(1);
            log.read(&hub);
        }
        assert_eq!(rows(&hub), [("post_question".into(), "mcp-card-guard".into(), true)]);
        assert_eq!(events(&hub)[0].session_id, Some(1));
        check(&hub, now_ms());
        assert_eq!(card(&hub), None, "one refusal");

        // The same words again are a second refusal, and its line joins that one.
        deny(&hub, 1, "post_question", said);
        add(1);
        log.read(&hub);
        assert_eq!(rows(&hub).len(), 2);
        check(&hub, now_ms());
        assert!(open_card(&hub).unwrap()["summary"].as_str().unwrap().contains("2 times"));
        // A third line has no refusal left to join, so it is one of its own.
        add(1);
        log.read(&hub);
        assert_eq!(rows(&hub).len(), 3);
    }
}

#[test]
fn a_line_joins_only_the_refusal_it_is_about() {
    let (hub, log) = (hub(), Log::new());
    deny(&hub, 1, "post_question", "Give an example.");
    let now = now_ms();
    for (at, tool, cwd, why) in [
        (now, "post_question", SHOP, "Say who it is for."),
        (now, "post_pr", SHOP, "Give an example."),
        (now, "post_question", BAKERY, "Give an example."),
        (now - PAIR_MS - 60_000, "post_question", SHOP, "Give an example."),
    ] {
        log.add(line(at, tool, cwd, why));
    }
    assert_eq!(log.read(&hub), 4);
    assert_eq!(rows(&hub).len(), 5);
}

#[test]
fn two_guards_on_one_call_are_one_refusal() {
    let (hub, log) = (hub(), Log::new());
    let pr = Call { tool: "post_pr".into(), target: numbered("post_pr", &json!({"repo": "bakery/notebook", "number": 12})), to: None };
    let refuse = || ended(&hub, 1, &pr,
        End::Guarded { cwd: SHOP.into(), said: vec!["Name the tests.".into(), "Name the tests.".into(), "Too long.".into()] });
    // Both lines read before the row, and both after it.
    let lines = || for why in ["Name the tests.", "Name the tests.", "Too long."] { log.add(line(now_ms(), "post_pr", SHOP, why)) };
    lines();
    log.read(&hub);
    assert_eq!(rows(&hub).len(), 3);
    refuse();
    assert_eq!(rows(&hub).len(), 1);
    refuse();
    lines();
    log.read(&hub);
    assert_eq!(rows(&hub).len(), 2);
    assert_eq!(events(&hub)[0].target.as_deref(), Some("bakery/notebook#12"));
}

#[test]
fn each_guard_takes_one_line_and_an_empty_reason_none() {
    let row = |said: &[&str]| Details { said: Said::all(&said.iter().map(|s| s.to_string()).collect::<Vec<_>>()), ..Default::default() };
    // A short reason that is part of another: each guard has its own line, in either order.
    for order in [["Too long.", "Too long. Cut it."], ["Too long. Cut it.", "Too long."]] {
        let mut d = row(&["Too long. Cut it.", "Too long."]);
        assert!(order.iter().all(|why| d.take(why)), "{order:?}");
        assert!(!d.take("Too long."), "both have theirs");
    }
    // Said twice by one guard is still one line.
    let mut d = row(&["Name the tests. Name the tests."]);
    assert!(d.take("Name the tests.") && !d.take("Name the tests."));
    for nothing in ["", " ", "…", " … ", "……"] {
        assert!(!row(&["Name the tests.", "", "…"]).take(nothing), "{nothing:?}");
    }
    // Cut on the way here, or in the log.
    let long = "word ".repeat(3000);
    assert!(row(&[&long, "Too long."]).take(&long));
    assert!(row(&["Name the tests. Then post it again."]).take("Name the tests. Then po…"));
}

#[test]
fn a_line_read_after_the_retry_went_through_stays_settled() {
    let (hub, log) = (hub(), Log::new());
    deny(&hub, 1, "post_question", "Give an example.");
    done(&hub, 1, "post_question");
    log.add(line(now_ms(), "post_question", SHOP, "Give an example."));
    log.read(&hub);
    assert_eq!(rows(&hub), [("post_question".into(), "mcp-card-guard".into(), false)]);
}

/// Refusals that only the log knows. The success itself reads nothing.
#[test]
fn a_line_from_before_a_success_is_settled_however_late_it_is_read() {
    let (hub, log) = (hub(), Log::new());
    let open = |hub: &Hub| events(hub).into_iter().filter(Event::open).map(|e| e.reason).collect::<Vec<_>>();
    // The log names only the minute, which can be the one of the success too.
    let line = |minutes_ago: i64, tool: &str, cwd: &str, why: &str| {
        let at = jiff::Timestamp::from_millisecond(now_ms() - minutes_ago * 60_000).unwrap().to_zoned(jiff::tz::TimeZone::system());
        json!({"at": at.strftime("%Y-%m-%d %H:%M").to_string(), "tool": tool, "cwd": cwd, "card": "Which bread?", "why": why}).to_string() + "\n"
    };
    // One whole line and one still being written when the retry goes through.
    let half = line(0, "post_question", BAKERY, "Half written");
    log.add(line(0, "post_question", BAKERY, "Whole") + &half[..40]);
    log.done(&hub, 2, "post_question");
    assert!(hub.store().guard_log_mark().unwrap().is_none(), "the call that succeeds doesn't wait for the log");
    log.add(&half[40..]);
    // The same minute, but after the success. And others the success says nothing about.
    log.add(line(0, "post_question", BAKERY, "Refused again"));
    log.add(line(0, "post_pr", BAKERY, "Another tool") + &line(0, "post_question", SHOP, "Another session"));
    // Begun after the success, about a refusal from before it.
    log.add(line(10, "post_question", BAKERY, "Written late"));
    assert_eq!(log.read(&hub), 6);
    assert_eq!(open(&hub), ["Refused again", "Another tool", "Another session"]);
    assert_eq!(events(&hub).len(), 6, "kept for the record");
    check(&hub, now_ms());
    assert_eq!(card(&hub), None);

    // In a new file the place says nothing, only the time does.
    log.done(&hub, 2, "post_question");
    let long: String = (0..9).map(|i| line(0, "post_question", BAKERY, &format!("After rotation {i}"))).collect();
    std::fs::write(log.path(), line(10, "post_question", BAKERY, "Before rotation") + &long).unwrap();
    assert_eq!(log.read(&hub), 10);
    let left = open(&hub);
    assert!(!left.contains(&"Before rotation".to_string()) && !left.contains(&"Refused again".to_string()), "{left:?}");
    assert_eq!(left.iter().filter(|r| r.starts_with("After rotation")).count(), 9);
}

/// Muster can't tell whose a line is when several work in its folder.
#[test]
fn a_late_line_that_names_nobody_is_settled_by_anyone_in_its_folder() {
    let (hub, log) = (hub(), Log::new());
    hub.edit_session_for_test(1, |s| s.kind = SessionKind::Claude);
    log.add(line(now_ms() - 1000, "post_question", SHOP, "Give an example.") + &line(now_ms() - 1000, "post_question", BAKERY, "Give an example."));
    log.done(&hub, 3, "post_question");
    log.read(&hub);
    assert_eq!(events(&hub).iter().map(|e| (e.session_id, e.open())).collect::<Vec<_>>(), [(None, false), (Some(2), true)]);
}

#[test]
fn an_agent_never_settles_what_stopped_another_in_the_same_folder() {
    let (hub, log) = (hub(), Log::new());
    let clerk = named(&hub, 1, "clerk", SessionKind::Codex);
    let baker = named(&hub, 3, "baker", SessionKind::Claude);
    log.add(line(now_ms() - 1000, "post_pr", SHOP, "Say what changed."));
    log.read(&hub);
    assert_eq!(events(&hub)[0].agent_id, Some(baker));
    log.done(&hub, 1, "post_pr");
    assert!(events(&hub)[0].open(), "the clerk's success, agent {clerk}");
    // Nor when the line comes after it.
    log.add(line(now_ms() - 1000, "post_pr", SHOP, "Name the tests."));
    log.done(&hub, 1, "post_pr");
    log.read(&hub);
    assert!(events(&hub).iter().all(Event::open));
    log.done(&hub, 3, "post_pr");
    assert!(events(&hub).iter().all(|e| !e.open()));
}

// ----- when the card opens -----

#[test]
fn one_refusal_is_silent_and_two_open_the_card() {
    let hub = hub();
    deny(&hub, 1, "post_question", "Give an example.");
    check(&hub, now_ms());
    assert_eq!(card(&hub), None);
    // Another tool and another session don't add up.
    deny(&hub, 1, "post_pr", "Name the tests.");
    deny(&hub, 3, "post_question", "Give an example.");
    check(&hub, now_ms());
    assert_eq!(card(&hub), None);

    deny(&hub, 1, "post_question", "Say who it is for.");
    check(&hub, now_ms());
    let c = open_card(&hub).unwrap();
    assert_eq!((&c["source"], &c["external_id"], &c["project"]), (&json!("muster:watchdog"), &json!("blocked-work-rollup"), &json!("Muster")));
    assert_eq!(c["title"], "Blocked work · 1 item stopped");
    assert_eq!(c["covered_events"], json!([1, 4]));
    assert_ne!(c["blocking_prod"], true);
    assert_ne!(c["alert"], true);
    assert_eq!(c.get("channel_id"), None);
    let summary = c["summary"].as_str().unwrap();
    assert!(summary.contains("a guard refused post_question 2 times") && summary.contains("Say who it is for."), "{summary}");

    // The refusal of the other tool is still a first try.
    done(&hub, 1, "post_question");
    let c = card(&hub).unwrap();
    assert_eq!(c["status"], "withdrawn", "settled at once, not at the next check");
    assert_eq!(events(&hub).iter().filter(|e| e.open()).map(|e| e.tool.as_str()).collect::<Vec<_>>(), ["post_pr", "post_question"]);
}

#[test]
fn a_success_elsewhere_never_opens_the_card() {
    let hub = hub();
    for _ in 0..2 { deny(&hub, 1, "post_pr", "Name the tests."); }
    deny(&hub, 2, "post_question", "Give an example.");
    done(&hub, 2, "post_question");
    assert_eq!(card(&hub), None, "session 1 may be on its next try");
    done(&hub, 1, "post_pr");
    check(&hub, now_ms());
    assert_eq!(card(&hub), None);
}

#[test]
fn refusals_count_for_a_day_and_stay_on_the_card_after_it() {
    let hub = hub();
    deny(&hub, 1, "post_pr", "Name the tests.");
    deny(&hub, 1, "post_pr", "Name the tests.");
    check(&hub, now_ms() + 25 * HOUR);
    assert_eq!(card(&hub), None, "a day apart from now");
    check(&hub, now_ms());
    assert!(open_card(&hub).is_some());
    check(&hub, now_ms() + 25 * HOUR);
    assert_eq!(open_card(&hub).unwrap()["covered_events"], json!([1, 2]), "nobody has dealt with them");
}

#[test]
fn a_named_agent_is_the_same_in_its_next_session() {
    let hub = hub();
    let agent = named(&hub, 1, "clerk", SessionKind::Codex);
    deny(&hub, 1, "post_card", "Too long.");
    hub.agents().link_session(hub.store(), agent, None).unwrap();
    hub.edit_session_for_test(3, |s| s.kind = SessionKind::Codex);
    hub.agents().link_session(hub.store(), agent, Some(3)).unwrap();
    deny(&hub, 3, "post_card", "Too long.");
    check(&hub, now_ms());
    assert!(open_card(&hub).unwrap()["summary"].as_str().unwrap().contains("clerk: a guard refused post_card 2 times"));
    done(&hub, 3, "post_card");
    assert_eq!(open_card(&hub), None);
}

#[test]
fn other_messaging_limits_are_kept_and_never_open_the_card() {
    let hub = hub();
    let refuse = |agent: &str| called(&hub, 1, "tell_agent", to(&hub, agent),
        End::refused(&guard::daily_cap_refusal("baker", crate::store::DailyUsage { count: 200, oldest: 0 })));
    for _ in 0..5 { refuse("baker"); }
    refuse("clerk");
    let follow = Call { tool: "update_question_follow_through".into(), target: Some("Q4".into()), to: None };
    ended(&hub, 1, &follow, End::Refused { why: "A9 is Muster’s own reminder".into(), limit: None });
    check(&hub, now_ms() + 3 * HOUR);
    assert_eq!(card(&hub), None);
    assert!(told(&hub, 1).is_empty() && told(&hub, 2).is_empty());
    let all = events(&hub);
    assert!(all.iter().all(|e| e.kind == Kind::McpRefused && e.source == "mcp"));
    assert_eq!(all[6].target.as_deref(), Some("Q4"));
    // Reaching one agent says nothing about another.
    called(&hub, 1, "tell_agent", to(&hub, "Baker"), End::Done);
    let open: Vec<_> = events(&hub).into_iter().filter(Event::open).filter_map(|e| e.target).collect();
    assert_eq!(open, ["clerk", "Q4"]);
}

// ----- the hop limit -----

/// What the timeline of `channel` says about the hop limit, oldest first.
fn told(hub: &Hub, channel: ChannelId) -> Vec<Value> {
    let mut all: Vec<_> = hub.timeline(channel, None, 200).into_iter()
        .filter(|e| e.kind == EventKind::System && e.data.get("hop_limit").is_some()).map(|e| (e.id, e.data)).collect();
    all.sort_by_key(|(id, _)| *id);
    all.into_iter().map(|(_, data)| data).collect()
}

fn too_deep(hub: &Hub, sid: SessionId, tool: &str, to: Option<Receiver>) {
    called(hub, sid, tool, to, End::refused(&guard::check_hop(Origin::Human, 25, Some("baker")).unwrap_err()));
}

#[test]
fn a_message_stopped_at_the_hop_limit_is_on_the_card_at_once() {
    let hub = hub();
    named(&hub, 1, "worker", SessionKind::Codex);
    named(&hub, 2, "baker", SessionKind::Claude);
    let tell = || too_deep(&hub, 1, "tell_agent", to(&hub, "baker"));
    tell();
    let first = open_card(&hub).expect("no check has run");
    assert_eq!((&first["title"], &first["covered_events"]), (&json!("Blocked work · 1 item stopped"), &json!([1])));
    let summary = first["summary"].as_str().unwrap();
    assert!(summary.contains("worker: the hop limit stopped its tell_agent to baker ") && summary.contains("hop 25 and the maximum is 24 for origin=human"), "{summary}");
    let message = first["copy_blocks"][0]["text"].as_str().unwrap();
    assert!(message.contains("starts at hop 0"), "{message}");

    // Another try is counted on the same card, which keeps its snooze. A check changes nothing.
    let until = now_ms() + 9 * HOUR;
    human(&hub, "card.snooze", json!({"snoozed_until": until}));
    tell();
    check(&hub, now_ms());
    let both = open_card(&hub).unwrap();
    assert_eq!((&both["id"], &both["snoozed_until"], &both["covered_events"]), (&first["id"], &json!(until), &json!([1, 2])));
    assert!(both["summary"].as_str().unwrap().contains("to baker 2 times, last "), "{both}");
    // Another receiver is an item of its own, and one refusal by a guard still waits for a second.
    too_deep(&hub, 1, "spawn_session", CODEX);
    deny(&hub, 3, "post_pr", "Name the tests.");
    let two = open_card(&hub).unwrap();
    assert_eq!((&two["title"], &two["covered_events"]), (&json!("Blocked work · 2 items stopped"), &json!([1, 2, 3])));
    assert!(two["summary"].as_str().unwrap().contains("the hop limit stopped its spawn_session (codex) "), "{two}");

    // Reaching the same receiver settles what was for it, and only that.
    called(&hub, 1, "tell_agent", to(&hub, "clerk"), End::Done);
    assert_eq!(open_card(&hub).unwrap()["covered_events"], json!([1, 2, 3]));
    called(&hub, 1, "tell_agent", to(&hub, "Baker"), End::Done);
    assert_eq!(open_card(&hub).unwrap()["covered_events"], json!([3]));
    called(&hub, 1, "spawn_session", CODEX, End::Done);
    assert_eq!(card(&hub).unwrap()["status"], "withdrawn");
    check(&hub, now_ms());
    assert_eq!(open_card(&hub), None);
}

#[test]
fn closing_the_card_puts_a_hop_limit_refusal_aside_until_the_next_one() {
    for (action, status) in [("card.complete", "done"), ("card.reject", "rejected")] {
        let hub = hub();
        named(&hub, 2, "baker", SessionKind::Claude);
        let tell = || too_deep(&hub, 1, "tell_agent", to(&hub, "baker"));
        tell();
        human(&hub, action, json!({}));
        assert_eq!(card(&hub).unwrap()["status"], status);
        assert!(events(&hub).iter().all(|e| e.dismissed_at.is_some() && e.resolved_at.is_none()));
        check(&hub, now_ms() + 3 * HOUR);
        done(&hub, 1, "post_pr");
        assert_eq!(open_card(&hub), None, "it stays closed");
        // A new one is news again, on the card and in the timeline.
        tell();
        assert_eq!(open_card(&hub).unwrap()["covered_events"], json!([2]));
        assert_eq!(told(&hub, 1).len(), 2);
    }
}

#[test]
fn a_hop_limit_refusal_joins_an_open_card_without_what_still_waits() {
    let hub = hub();
    for _ in 0..2 { deny(&hub, 1, "post_pr", "Name the tests."); }
    check(&hub, now_ms());
    for _ in 0..2 { deny(&hub, 2, "post_card", "Too long."); }
    too_deep(&hub, 3, "send_message", Some(Receiver::Session(2)));
    assert_eq!(open_card(&hub).unwrap()["covered_events"], json!([1, 2, 5]), "the guard refusals 3 and 4 join at the next check");
    check(&hub, now_ms());
    assert_eq!(open_card(&hub).unwrap()["covered_events"], json!([1, 2, 3, 4, 5]));
    // One from before the last day never opens a card by itself, but stays on one.
    let later = now_ms() + 30 * HOUR;
    check(&hub, later);
    assert_eq!(open_card(&hub).unwrap()["covered_events"], json!([1, 2, 3, 4, 5]));
    let old = self::hub();
    let mut row = New::at(now_ms() - 30 * HOUR, Kind::McpRefused, Actor::session(&old, 1), "tell_agent", Some("baker"), "too deep", "mcp");
    row.details.hop = Some(Hop { origin: Origin::Schedule, hop: 9 });
    old.store().record_blocked(&row).unwrap();
    check(&old, now_ms());
    assert_eq!(card(&old), None);
}

/// The notice reaches the caller's channel, its parent's and the receiver's, once each, and starts
/// nothing anywhere.
#[test]
fn the_timelines_say_what_the_hop_limit_stopped() {
    let hub = hub();
    named(&hub, 2, "baker", SessionKind::Claude);
    hub.edit_session_for_test(3, |s| s.parent_id = Some(1));
    let before = |id| { let s = hub.session(id).unwrap(); (s.state, s.queued, s.quiet_waiting, hub.agents().prov(id)) };
    let was: Vec<_> = (1..=3).map(before).collect();
    let tell = |sid| too_deep(&hub, sid, "tell_agent", to(&hub, "baker"));
    tell(3);
    // Session 3 and its parent share channel 1.
    for channel in [1, 2] {
        let all = told(&hub, channel);
        assert_eq!(all.len(), 1, "channel {channel}");
        assert_eq!(all[0]["level"], "warn");
        let limit = &all[0]["hop_limit"];
        assert_eq!((&limit["from_session"], &limit["to"], &limit["tool"]), (&json!(3), &json!("baker"), &json!("tell_agent")));
        assert_eq!((&limit["origin"], &limit["hop"], &limit["max"]), (&json!("human"), &json!(25), &json!(24)));
        let text = all[0]["text"].as_str().unwrap();
        for part in ["tell_agent to baker", "hop 25", "maximum is 24", "origin=human"] { assert!(text.contains(part), "{part}: {text}"); }
    }
    // A caller that keeps trying says it once. Another caller, or another receiver, is news.
    for _ in 0..20 { tell(3); }
    assert_eq!((told(&hub, 1).len(), told(&hub, 2).len()), (1, 1));
    tell(1);
    assert_eq!((told(&hub, 1).len(), told(&hub, 2).len()), (2, 2));
    too_deep(&hub, 3, "send_message", Some(Receiver::Session(1)));
    assert_eq!((told(&hub, 1).len(), told(&hub, 2).len()), (3, 2));
    // A parent in another channel hears of a session that was never started.
    hub.edit_session_for_test(3, |s| s.parent_id = Some(2));
    too_deep(&hub, 3, "spawn_session", CODEX);
    let last = told(&hub, 2).pop().unwrap();
    assert!(last["text"].as_str().unwrap().contains("spawn_session (codex)") && last["text"].as_str().unwrap().contains("No session was started"), "{last}");
    // Settled, so the next one is news again.
    called(&hub, 1, "tell_agent", to(&hub, "baker"), End::Done);
    tell(1);
    assert_eq!(told(&hub, 1).len(), 5);
    assert_eq!((1..=3).map(before).collect::<Vec<_>>(), was, "no session was typed into, queued for or given a route");
    assert!(hub.store().agent_messages(None, None, 50).unwrap().is_empty());
}

/// The real tools: whichever one the limit stops, the human sees it, for either limit.
#[tokio::test]
async fn every_tool_the_hop_limit_stops_reaches_the_human() {
    for (origin, max) in [(Origin::Human, 24), (Origin::Lead, 24), (Origin::Schedule, 8), (Origin::Webhook, 8)] {
        let hub = hub();
        let st = Arc::new(crate::mcp::McpState::new(crate::mcp::backend::HubBackend(hub.clone())));
        hub.set_mcp(Arc::downgrade(&st));
        named(&hub, 1, "worker", SessionKind::Codex);
        // Codex takes every origin, so only the hop is in the way.
        hub.edit_session_for_test(2, |s| s.kind = SessionKind::Codex);
        hub.edit_session_for_test(3, |s| s.kind = SessionKind::Codex);
        let baker = named(&hub, 2, "baker", SessionKind::Codex);
        hub.agents().set_prov(1, Some(agents::Prov { origin, hop: max, msg_id: None })).unwrap();
        let calls = [
            ("ask_agent", json!({"agent": "baker", "text": "Ready?"}), "baker"),
            ("tell_agent", json!({"agent": "baker", "text": "Ready", "wake": true}), "baker"),
            ("send_message", json!({"session_id": 3, "text": "Ready"}), "session 3"),
            ("spawn_session", json!({"kind": "codex", "prompt": "Check it"}), "codex"),
        ];
        for (i, (tool, args, to)) in calls.iter().enumerate() {
            let why = crate::mcp::call_as(&hub, 1, tool, args.clone()).await.unwrap_err();
            let last = events(&hub).pop().unwrap();
            assert_eq!(last.details.hop, Some(Hop { origin, hop: max + 1 }), "{tool}: {why}");
            assert_eq!((last.tool.as_str(), last.target.as_deref()), (*tool, Some(*to)));
            assert_eq!(open_card(&hub).unwrap()["covered_events"].as_array().unwrap().len(), i + 1, "{tool}");
            let said = told(&hub, 1);
            assert_eq!((said.len(), &said[i]["hop_limit"]["tool"], &said[i]["hop_limit"]["max"]), (i + 1, &json!(tool), &json!(max)));
            assert_eq!(said[i]["hop_limit"]["origin"], origin.as_str());
        }
        assert_eq!(told(&hub, 2).len(), 2, "baker's own channel");

        // A reply past the limit can only be a quiet note, and Codex takes none.
        let baker = hub.agents().by_id(baker).unwrap();
        let route = Route { origin, hop: max, reply_to: None };
        let asked = hub.store().insert_agent_message(&agents::message_record(&baker, "worker", Some(1), route, "Ready?")).unwrap();
        hub.store().set_agent_message_delivered(asked, now_ms() - 60_000).unwrap();
        let v: Value = serde_json::from_str(&crate::mcp::call_as(&hub, 2, "reply", json!({"msg_id": asked, "text": "Yes"})).await.unwrap()).unwrap();
        assert_eq!((&v["status"], &v["delivered"]), (&json!("refused"), &json!(false)));
        assert!(!v["note"].as_str().unwrap().contains("wake=true"), "{v}");
        let last = events(&hub).pop().unwrap();
        assert_eq!((last.details.hop, last.details.msg), (Some(Hop { origin, hop: max + 1 }), Some(asked)), "{v}");
        assert_eq!((last.tool.as_str(), last.target.as_deref(), last.agent_name.as_deref()), ("reply", Some("worker"), Some("baker")));
        assert_eq!(open_card(&hub).unwrap()["covered_events"].as_array().unwrap().len(), 5);
        assert!(told(&hub, 1).pop().unwrap()["text"].as_str().unwrap().contains("baker’s reply to worker"));

        // The human's next prompt starts at hop 0. The same call gets through the limit then.
        hub.agents().set_prov(1, None).unwrap();
        assert!(guard::check_hop(Origin::Human, agents::outgoing(hub.agents().send_prov(1)).hop, None).is_ok());
    }
}

/// A call's arguments can name two receivers. The one dispatch let it reach is the one that hears.
#[tokio::test]
async fn the_receiver_is_the_one_dispatch_found_whatever_the_arguments_are_labelled() {
    // Session 3 in a channel of its own, in the caller's workspace. The baker is in another workspace.
    let mut aside = 0;
    let hub = hub_with(|store| {
        let mut channel = crate::mcp::guard::test_channel(0);
        (channel.workspace_id, channel.cwd) = (1, SHOP.into());
        aside = store.insert_channel(&channel).unwrap();
    });
    let st = Arc::new(crate::mcp::McpState::new(crate::mcp::backend::HubBackend(hub.clone())));
    hub.set_mcp(Arc::downgrade(&st));
    named(&hub, 1, "worker", SessionKind::Codex);
    named(&hub, 2, "baker", SessionKind::Claude);
    hub.edit_session_for_test(3, |s| (s.channel_id, s.state) = (aside, crate::model::AgentState::Idle));
    hub.agents().set_prov(1, Some(agents::Prov { origin: Origin::Human, hop: 24, msg_id: None })).unwrap();
    let told = |hub: &Hub| [1, 2, aside].map(|channel| told(hub, channel).len());
    let call = |tool, args| crate::mcp::call_as(&hub, 1, tool, args);

    // The id as a string and as a number, each with the label of an agent in the other workspace.
    for (i, id) in [json!("3"), json!(3)].into_iter().enumerate() {
        let args = json!({"session_id": id, "agent": "baker", "bot": "baker", "text": "Ready"});
        assert!(call("send_message", args).await.unwrap_err().contains("hop 25"));
        assert_eq!(told(&hub), [1, 0, 1], "{id}");
        let last = events(&hub).pop().unwrap();
        assert_eq!((last.id as usize, last.target.as_deref()), (i + 1, Some("session 3")));
    }
    // The other way round, and a start, which is for nobody yet.
    assert!(call("tell_agent", json!({"agent": "baker", "session_id": 3, "text": "Ready", "wake": true})).await.is_err());
    assert_eq!(told(&hub), [2, 1, 1]);
    assert!(call("spawn_session", json!({"kind": "codex", "agent": "baker", "session_id": 3})).await.is_err());
    assert_eq!(told(&hub), [3, 1, 1]);
    let targets = |all: Vec<Event>| all.into_iter().filter(Event::open).filter_map(|e| e.target).collect::<Vec<_>>();
    assert_eq!(targets(events(&hub)), ["session 3", "session 3", "baker", "codex"]);

    // Reaching session 3 settles what was for session 3.
    hub.agents().set_prov(1, None).unwrap();
    call("send_message", json!({"session_id": "3", "agent": "baker", "text": "Ready", "wake": false})).await.unwrap();
    assert_eq!(targets(events(&hub)), ["baker", "codex"]);
    assert_eq!(open_card(&hub).unwrap()["covered_events"], json!([3, 4]));

    // One it may not reach is named to nobody.
    assert!(call("send_message", json!({"session_id": "2", "text": "Ready"})).await.is_err());
    assert_eq!((events(&hub).len(), told(&hub)), (4, [3, 1, 1]));
}

/// An error can quote what the caller sent. Only the check itself says that a limit stopped a call.
#[tokio::test]
async fn an_error_that_quotes_the_hop_limit_is_no_refusal() {
    let hub = hub();
    let st = Arc::new(crate::mcp::McpState::new(crate::mcp::backend::HubBackend(hub.clone())));
    hub.set_mcp(Arc::downgrade(&st));
    let name = guard::check_hop(Origin::Human, 25, None).unwrap_err().why;
    for (tool, args) in [
        ("tell_agent", json!({"agent": name, "text": "Ready", "wake": true})),
        ("ask_agent", json!({"agent": name, "text": "Ready"})),
        ("spawn_session", json!({"kind": name})),
    ] {
        let why = crate::mcp::call_as(&hub, 1, tool, args).await.unwrap_err();
        assert!(why.contains("this would be hop 25 and the maximum is 24 for origin=human"), "{tool}: {why}");
    }
    // Nor do a guard's words, or a reason some row holds.
    for _ in 0..2 { deny(&hub, 3, "post_card", &name); }
    called(&hub, 1, "tell_agent", to(&hub, "baker"), End::Refused { why: name.clone(), limit: Some(Limit::Cap) });
    assert!(events(&hub).iter().all(|e| !e.hop_limit()));
    assert_eq!((told(&hub, 1).len(), told(&hub, 2).len(), card(&hub)), (0, 0, None));
}

/// Session `id` runs as a `kind`, and is idle.
fn running(hub: &Hub, id: SessionId, kind: SessionKind) {
    let (service, path, _) = crate::terminal::testing::serving_host("hop-limit");
    hub.install_terminal_for_test(id, crate::terminal::testing::live(&service, id, 1, &path));
    hub.edit_session_for_test(id, |s| (s.kind, s.state) = (kind, crate::model::AgentState::Idle));
}

/// The message that `asker` (label and session) sent `baker` on `route`, which its turn has.
fn asked(hub: &Arc<Hub>, baker: i64, asker: (&str, SessionId), origin: Origin, hop: u32) -> agents::AgentMessage {
    let baker = hub.agents().by_id(baker).unwrap();
    let route = Route { origin, hop, reply_to: None };
    let id = hub.store().insert_agent_message(&agents::message_record(&baker, asker.0, Some(asker.1), route, "Ready?")).unwrap();
    hub.store().set_agent_message_delivered(id, now_ms() - 60_000).unwrap();
    hub.store().agent_message(id).unwrap().unwrap()
}

/// A reply past the last hop can only go as a quiet note. An asker that can't take that one is where
/// the hop limit stops it, whatever rule keeps the note away.
#[tokio::test]
async fn a_waking_reply_the_asker_cannot_take_at_all_is_stopped_by_the_hop_limit() {
    for (kind, origin) in [(SessionKind::Claude, Origin::Lead), (SessionKind::Codex, Origin::Lead), (SessionKind::Codex, Origin::Human)] {
        let hub = hub();
        running(&hub, 3, kind);
        let baker = named(&hub, 2, "baker", SessionKind::Claude);
        let m = asked(&hub, baker, ("session:3", 3), origin, 24);
        let v = crate::agent_reply::reply(&hub, 2, m.id, "Yes".into(), true).await.unwrap();
        assert_eq!((&v["status"], &v["delivered"]), (&json!("refused"), &json!(false)), "{kind:?}: {v}");
        let note = v["note"].as_str().unwrap();
        assert!(note.contains("this would be hop 25") && note.contains("message log") && !note.contains("wake=true"), "{note}");
        assert!(hub.store().quiet_session_carrier(3, m.id).unwrap().is_none(), "the rule that keeps it away still holds");
        let all = events(&hub);
        assert_eq!((all.len(), all[0].details.hop, all[0].details.msg), (1, Some(Hop { origin, hop: 25 }), Some(m.id)));
        assert_eq!((all[0].tool.as_str(), all[0].target.as_deref()), ("reply", Some("session 3")));
        let card = open_card(&hub).unwrap();
        assert!(card["summary"].as_str().unwrap().contains("baker: the hop limit stopped its reply to session 3 "), "{card}");
        for channel in [1, 2] {
            let told = told(&hub, channel);
            assert_eq!((told.len(), &told[0]["hop_limit"]["hop"], &told[0]["hop_limit"]["origin"]), (1, &json!(25), &json!(origin.as_str())));
        }
    }

    // A plain Claude session takes the human's as a note, which wakes nobody. The timelines say so.
    let hub = hub();
    running(&hub, 3, SessionKind::Claude);
    let baker = named(&hub, 2, "baker", SessionKind::Claude);
    let m = asked(&hub, baker, ("session:3", 3), Origin::Human, 24);
    let v = crate::agent_reply::reply(&hub, 2, m.id, "Yes".into(), true).await.unwrap();
    assert_eq!((&v["status"], hub.session(3).unwrap().quiet_waiting), (&json!("delivered"), 1), "{v}");
    assert_eq!((events(&hub).len(), card(&hub)), (0, None));
    assert!([1, 2].map(|c| told(&hub, c)).iter().all(|t| t.len() == 1 && t[0]["hop_limit"]["quiet"] == true));
    // Scheduled work it takes on no hop. That is another rule's refusal, and stays one.
    let m = asked(&hub, baker, ("session:3", 3), Origin::Schedule, 8);
    let v = crate::agent_reply::reply(&hub, 2, m.id, "Yes".into(), true).await.unwrap();
    assert!(v["status"] == "refused" && v["note"].as_str().unwrap().contains("only take work the human started"), "{v}");
    assert_eq!((events(&hub).len(), events(&hub)[0].details.hop, card(&hub)), (1, None, None));
}

/// An answer past the last hop, as `reply` stores it before anything else happens to it.
fn past_the_limit(status: AnswerStatus) -> Answer {
    Answer {
        text: "Yes".into(), at: now_ms(), from_session: 2, origin: Origin::Human, hop: 25, origins: vec![], status,
        note: None, msg: None, session: None, quiet: true, terminal: true, wake_lost: true,
    }
}

/// The human hears of a stopped reply once: after a restart in the middle of it, after another one,
/// and when the caller was gone before it ended.
#[tokio::test]
async fn a_reply_stopped_without_its_caller_is_told_once() {
    use crate::agent_reply::{finish, resume};
    let refused = |hub: &Arc<Hub>, m: i64| {
        assert_eq!(hub.store().agent_message(m).unwrap().unwrap().answer.unwrap().status, AnswerStatus::Refused);
        let all = events(hub);
        assert_eq!((all.len(), all[0].details.hop, all[0].details.msg), (1, Some(Hop { origin: Origin::Human, hop: 25 }), Some(m)));
        assert_eq!((told(hub, 1).len(), told(hub, 2).len()), (1, 1));
        assert_eq!(open_card(hub).unwrap()["covered_events"], json!([1]));
    };
    let shop = || {
        let hub = hub();
        let worker = named(&hub, 1, "worker", SessionKind::Codex);
        let baker = named(&hub, 2, "baker", SessionKind::Claude);
        let m = asked(&hub, baker, ("worker", 1), Origin::Human, 24);
        (hub, worker, m)
    };

    // The restart came before the delivery began.
    let (hub, _, m) = shop();
    assert!(hub.store().set_agent_answer(m.id, &past_the_limit(AnswerStatus::Pending)).unwrap());
    for _ in 0..2 { resume(&hub, vec![m.id]).await; }
    finish(&hub, m.id).await.unwrap();
    refused(&hub, m.id);

    // It came after the asker's refusal was logged and before the reply said so.
    let (hub, worker, m) = shop();
    let a = past_the_limit(AnswerStatus::Delivering);
    hub.store().set_agent_answer(m.id, &a).unwrap();
    let route = Route { origin: a.origin, hop: a.hop, reply_to: Some(m.id) };
    let text = crate::agent_reply::delivered_text(&m, &a);
    let worker = hub.agents().by_id(worker).unwrap();
    agents::record_refused(&hub, &agents::message_record(&worker, "baker", Some(2), route, &text), "too deep");
    for _ in 0..2 { resume(&hub, vec![m.id]).await; }
    refused(&hub, m.id);

    // The caller goes away as soon as its reply is stored.
    let (hub, _, m) = shop();
    let gone = crate::agent_reply::reply(&hub, 2, m.id, "Yes".into(), true);
    assert!(tokio::time::timeout(std::time::Duration::ZERO, gone).await.is_err(), "it was still being delivered");
    let unsettled = || hub.store().agent_message(m.id).unwrap().unwrap().answer.unwrap().status != AnswerStatus::Refused;
    for _ in 0..500 {
        if !unsettled() && card(&hub).is_some() { break }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    refused(&hub, m.id);
    resume(&hub, vec![m.id]).await;
    refused(&hub, m.id);

    // The restart came after the asker's note was kept. That it wakes nobody is told once too.
    let hub = self::hub();
    named(&hub, 1, "worker", SessionKind::Codex);
    hub.edit_session_for_test(3, |s| s.state = crate::model::AgentState::Idle);
    let baker = named(&hub, 2, "baker", SessionKind::Claude);
    let m = asked(&hub, baker, ("session:3", 3), Origin::Human, 24);
    let a = past_the_limit(AnswerStatus::Delivering);
    hub.store().set_agent_answer(m.id, &a).unwrap();
    let text = crate::agent_reply::delivered_text(&m, &a);
    let carrier = crate::quiet::Carrier::Reply { to: m.id, terminal: true };
    crate::quiet::send_session(&hub, &hub.session(3).unwrap(), "baker".into(), Some(2),
        Route { origin: a.origin, hop: a.hop, reply_to: Some(m.id) }, text, None, carrier).unwrap();
    for _ in 0..2 { resume(&hub, vec![m.id]).await; }
    let answer = hub.store().agent_message(m.id).unwrap().unwrap().answer.unwrap();
    assert_eq!((answer.status, answer.session, hub.session(3).unwrap().quiet_waiting), (AnswerStatus::Delivered, Some(3), 1));
    assert_eq!((events(&hub).len(), told(&hub, 1).len(), told(&hub, 2).len()), (0, 1, 1));
}

/// What `called` or `reply_ended` leaves behind is one step: tries at the same moment tell once, and
/// none of them holds up the runtime while the disk is busy.
#[tokio::test]
async fn tries_at_the_same_moment_tell_once_and_never_hold_up_the_runtime() {
    let hub = hub();
    let baker = named(&hub, 2, "baker", SessionKind::Claude);
    let m = asked(&hub, baker, ("session:1", 1), Origin::Human, 24);
    hub.store().set_agent_answer(m.id, &past_the_limit(AnswerStatus::Delivering)).unwrap();
    let hop = Limit::Hop(Hop { origin: Origin::Human, hop: 25 });
    let done = Answer { note: Some("too deep".into()), ..past_the_limit(AnswerStatus::Refused) };
    let release = busy(&hub);
    let start = std::time::Instant::now();
    let receiver = to(&hub, "baker");
    let tries: Vec<_> = (0..8).map(|_| {
        let (hub, to) = (hub.clone(), receiver.clone());
        tokio::spawn(async move {
            let end = End::refused(&guard::check_hop(Origin::Human, 25, None).unwrap_err());
            super::called(&hub, 3, "tell_agent", &json!({}), to, end).await;
        })
    }).collect();
    let replies: Vec<_> = (0..4).map(|_| {
        let (hub, m, done) = (hub.clone(), m.clone(), done.clone());
        tokio::spawn(async move { reply_ended(&hub, &m, &done, Some(hop)).await.unwrap() })
    }).collect();
    // This runtime has one thread, so it gets here only if they all left it.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(tries.iter().all(|t| !t.is_finished()) && replies.iter().all(|t| !t.is_finished()));
    assert!(start.elapsed() < std::time::Duration::from_secs(15));
    release();
    for t in tries { t.await.unwrap(); }
    let mut settled = 0;
    for r in replies { settled += r.await.unwrap() as usize; }
    assert_eq!(settled, 1, "one of them ended the delivery");
    let all = events(&hub);
    let count = |tool: &str| all.iter().filter(|e| e.tool == tool).count();
    assert_eq!((count("tell_agent"), count("reply")), (8, 1), "every try is in the ledger, and the reply is once");
    for channel in [1, 2] {
        let told = told(&hub, channel);
        let count = |tool: &str| told.iter().filter(|n| n["hop_limit"]["tool"] == tool).count();
        assert_eq!((count("tell_agent"), count("reply")), (1, 1), "channel {channel}");
    }
}

/// The ledger keeps so many open rows about one thing. The card stands on what the hop limit stopped,
/// so refusals that never open it can't push that out, whichever came first.
#[test]
fn other_refusals_never_push_a_hop_limit_refusal_out() {
    let cap = || End::refused(&guard::daily_cap_refusal("baker", crate::store::DailyUsage { count: 200, oldest: 0 }));
    for hop_first in [true, false] {
        let hub = hub();
        named(&hub, 2, "baker", SessionKind::Claude);
        let many = || for _ in 0..60 { called(&hub, 1, "tell_agent", to(&hub, "baker"), cap()) };
        let tell = || too_deep(&hub, 1, "tell_agent", to(&hub, "baker"));
        if hop_first { tell(); many(); } else { many(); tell(); }
        let stopped = || events(&hub).into_iter().filter(|e| e.hop_limit()).collect::<Vec<_>>();
        assert_eq!((stopped().len(), stopped()[0].details.repeats), (1, 0), "hop first: {hop_first}");
        check(&hub, now_ms());
        assert_eq!(open_card(&hub).unwrap()["covered_events"], json!([stopped()[0].id]));
        // Each kind still has its own limit, and forgets none.
        for _ in 0..60 { tell(); }
        let (hop, other): (Vec<_>, Vec<_>) = events(&hub).into_iter().partition(Event::hop_limit);
        let sum = |all: &[Event]| (all.len(), all.iter().map(|e| 1 + e.details.repeats as usize).sum::<usize>());
        assert_eq!((sum(&hop), sum(&other)), ((50, 61), (50, 60)));
        called(&hub, 1, "tell_agent", to(&hub, "baker"), End::Done);
        assert_eq!((open_card(&hub), events(&hub).iter().filter(|e| e.open()).count()), (None, 0));
    }
}

// ----- the card -----

#[test]
fn the_card_changes_in_place_and_keeps_its_snooze() {
    let hub = hub();
    for _ in 0..2 { deny(&hub, 1, "post_pr", "Name the tests."); }
    check(&hub, now_ms());
    let first = open_card(&hub).unwrap();
    let until = now_ms() + 9 * HOUR;
    human(&hub, "card.snooze", json!({"snoozed_until": until}));
    for _ in 0..2 { deny(&hub, 2, "post_question", "Give an example."); }
    check(&hub, now_ms());
    let both = open_card(&hub).unwrap();
    assert_eq!((&both["id"], &both["created_at"], &both["snoozed_until"]), (&first["id"], &first["created_at"], &json!(until)));
    assert_eq!(both["title"], "Blocked work · 2 items stopped");
    assert_eq!(both["covered_events"], json!([1, 2, 3, 4]));
    // Each message is only about its own agent's work: these two are in different workspaces.
    let blocks = both["copy_blocks"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    assert!(blocks[0]["text"].as_str().unwrap().contains("post_pr") && !blocks[0]["text"].as_str().unwrap().contains("post_question"));
    assert!(blocks[1]["text"].as_str().unwrap().contains("post_question") && !blocks[1]["text"].as_str().unwrap().contains("post_pr"));

    // Settling one lets go of it at once. What came since joins at the next check.
    for _ in 0..2 { deny(&hub, 3, "post_card", "Too long."); }
    done(&hub, 1, "post_pr");
    let one = open_card(&hub).unwrap();
    assert_eq!((&one["covered_events"], &one["snoozed_until"]), (&json!([3, 4]), &json!(until)));
    check(&hub, now_ms());
    assert_eq!(open_card(&hub).unwrap()["covered_events"], json!([3, 4, 5, 6]));
    done(&hub, 3, "post_card");
    // Nothing new: the card isn't written again.
    let now = now_ms();
    check(&hub, now);
    let before = open_card(&hub).unwrap()["updated_at"].clone();
    check(&hub, now);
    assert_eq!(open_card(&hub).unwrap()["updated_at"], before);

    done(&hub, 2, "post_question");
    let closed = card(&hub).unwrap();
    assert_eq!((&closed["status"], closed.get("snoozed_until")), (&json!("withdrawn"), None));
}

#[test]
fn closing_the_card_puts_aside_only_what_is_on_it() {
    for (action, status) in [("card.complete", "done"), ("card.reject", "rejected")] {
        let hub = hub();
        for _ in 0..2 { deny(&hub, 1, "post_pr", "Name the tests."); }
        check(&hub, now_ms());
        // Not on the card yet when the human closes it.
        for _ in 0..2 { deny(&hub, 2, "post_question", "Give an example."); }
        assert_eq!(human(&hub, action, json!({"reason": "Known"}))["status"], status);
        assert_eq!(events(&hub).iter().map(|e| e.dismissed_at.is_some()).collect::<Vec<_>>(), [true, true, false, false]);

        check(&hub, now_ms());
        let again = open_card(&hub).unwrap();
        assert_eq!((&again["id"], &again["covered_events"]), (&json!(1), &json!([3, 4])), "the same row, with the new ones");
        human(&hub, action, json!({"reason": "Known"}));
        check(&hub, now_ms());
        assert_eq!(open_card(&hub), None, "what was put aside stays silent");
        // One more refusal is a first try again.
        deny(&hub, 1, "post_pr", "Name the tests.");
        check(&hub, now_ms());
        assert_eq!(open_card(&hub), None);
        deny(&hub, 1, "post_pr", "Name the tests.");
        check(&hub, now_ms());
        assert_eq!(open_card(&hub).unwrap()["covered_events"], json!([5, 6]));
    }
}

/// The cap must neither hide a returned card nor put aside one the human hasn't seen.
#[test]
fn closing_a_full_card_leaves_the_next_returned_one_open() {
    let hub = hub();
    let who = relay::who(&hub, 2).unwrap();
    let bounce = |n: usize, at: i64| card_bounced(&hub, Posted { who: &who, tool: "post_question", target: format!("Q{n}"), label: None }, "MISSING: How many?", at);
    for n in 1..=50 { bounce(n, now_ms() - 3 * HOUR); }
    check(&hub, now_ms());
    let covered = open_card(&hub).unwrap()["covered_events"].clone();
    assert_eq!(covered.as_array().unwrap().len(), 50);
    bounce(51, now_ms() - HOUR);
    human(&hub, "card.complete", json!({}));
    let open: Vec<_> = events(&hub).into_iter().filter(Event::open).map(|e| (e.target.unwrap(), covered.as_array().unwrap().contains(&json!(e.id)))).collect();
    assert_eq!(open, [("Q51".to_string(), false)]);
    check(&hub, now_ms() + 2 * HOUR);
    assert!(open_card(&hub).unwrap()["summary"].as_str().unwrap().contains("card-writer sent Q51 back"));
}

#[test]
fn a_loop_counts_the_last_day_exactly_and_a_new_refusal_outlives_the_card() {
    let hub = hub();
    // Far past the cap, and all of it days ago.
    for i in 0..80 {
        let mut e = New::at(now_ms() - 72 * HOUR + i, Kind::GuardDenied, Actor::session(&hub, 1), "post_pr", None, "Name the tests.", "mcp-card-guard");
        e.details.cwd = Some(SHOP.into());
        hub.store().record_blocked(&e).unwrap();
    }
    check(&hub, now_ms());
    assert_eq!(card(&hub), None);
    deny(&hub, 1, "post_pr", "Name the tests.");
    check(&hub, now_ms());
    assert_eq!(card(&hub), None, "one today");
    deny(&hub, 1, "post_pr", "Name the tests.");
    check(&hub, now_ms());
    assert_eq!(open_card(&hub).unwrap()["covered_events"], json!([81, 82]));
    // The loop goes on while the card is open. Closing it puts aside those two and no later one.
    for _ in 0..60 { deny(&hub, 1, "post_pr", "Name the tests."); }
    human(&hub, "card.reject", json!({"reason": "Known"}));
    assert!(events(&hub).iter().all(|e| e.open() == (e.id != 81 && e.id != 82)));
    check(&hub, now_ms());
    let again = open_card(&hub).unwrap();
    assert!(again["covered_events"].as_array().unwrap().iter().all(|id| id.as_i64() > Some(82)), "{again}");
}

#[test]
fn the_card_is_the_humans_and_holds_up_no_work() {
    let hub = hub();
    named(&hub, 3, "clerk", SessionKind::Claude);
    questions::post(&hub, 3, question()).unwrap();
    for _ in 0..2 { deny(&hub, 1, "post_pr", "Name the tests."); }
    cards::tool(&hub, 3, "post_card", json!({"project": "Shop", "title": "Order flour", "summary": "The shop needs flour."})).unwrap();
    check(&hub, now_ms());
    let id = open_card(&hub).unwrap()["id"].as_i64().unwrap();
    // No agent lists it, and it takes no other card's place in the list.
    for args in [json!({"limit": 1}), json!({"status": "all"})] {
        let list = cards::tool(&hub, 3, "list_cards", args).unwrap();
        assert_eq!(list["cards"].as_array().unwrap().iter().map(|c| c["title"].as_str().unwrap()).collect::<Vec<_>>(), ["Order flour"]);
    }
    let shown = cards::read(&hub, "card.list", json!({})).unwrap();
    assert!(shown["cards"].as_array().unwrap().iter().any(|c| c["id"] == id), "the window shows it");
    for (tool, args) in [("update_card", json!({"id": id, "title": "Nothing here"})), ("withdraw_card", json!({"id": id, "reason": "Hide it"}))] {
        assert!(cards::tool(&hub, 3, tool, args).is_err());
    }
    let forged = json!({"project": "Shop", "title": "Order flour", "summary": "The shop needs flour.", "covered_events": [1]});
    assert!(cards::tool(&hub, 3, "post_card", forged).unwrap_err().to_string().contains("cannot set covered_events"));

    let run = tokio::runtime::Runtime::new().unwrap();
    run.block_on(questions::answer_in_tab(&hub, 1, vec!["a".into()], "", Default::default(), std::time::Duration::ZERO)).unwrap();
    let blocked = json!({"number": 1, "stage": "blocked", "blocked_by_card": id});
    let why = run.block_on(questions::tool(&hub, 3, "update_question_follow_through", blocked)).unwrap_err().to_string();
    assert!(why.contains("Muster’s own reminder about blocked work"), "{why}");
}

#[test]
fn a_damaged_card_is_replaced_in_its_row() {
    for damage in 0..5 {
        for settled in [false, true] {
            let hub = hub();
            for _ in 0..2 { deny(&hub, 1, "post_pr", "Name the tests."); }
            check(&hub, now_ms());
            let id = open_card(&hub).unwrap()["id"].as_i64().unwrap();
            match damage {
                0 => hub.store().damage_card_for_test(id, "not JSON"),
                1 => hub.store().damage_card_for_test(id, vec![0u8, 255]),
                2 => hub.store().damage_card_for_test(id, r#"{"covered_events":"all"}"#),
                3 => hub.store().garble_card_for_test(id),
                _ => hub.store().blocked_sql_for_test("UPDATE cards SET status=x'6f70656e'"),
            }
            if settled { done(&hub, 1, "post_pr") }
            check(&hub, now_ms());
            // A row whose status doesn't read is no open card, so there is none to withdraw.
            if settled && damage == 4 { continue }
            let c = card(&hub).unwrap();
            assert_eq!((c["id"].as_i64(), &c["status"]), (Some(id), &json!(if settled { "withdrawn" } else { "open" })), "{damage}");
        }
    }
}

#[test]
fn a_flood_stays_within_the_limits_of_a_card() {
    let hub = hub();
    let long = "Ünïcode [link](https://bakery.example) \u{7} ".repeat(400);
    for i in 0..60 {
        let tool = format!("mcp__shop{i}__{}", "order_".repeat(60));
        for _ in 0..2 { deny(&hub, 1 + i % 3, &tool, &long); }
    }
    check(&hub, now_ms());
    let c = open_card(&hub).unwrap();
    assert_eq!(c["covered_events"].as_array().unwrap().len(), 120, "every one is covered, also those it only counts");
    assert_eq!(c["title"], "Blocked work · 60 items stopped");
    for (field, max) in [("summary", 1200), ("details", 4000)] {
        let text = c[field].as_str().unwrap();
        assert!(text.chars().count() <= max && text.contains(" more."), "{field}: {}", text.chars().count());
    }
    assert!(c["copy_blocks"].as_array().unwrap().iter().all(|b| b["text"].as_str().unwrap().chars().count() < 4000));
    assert!(events(&hub).iter().all(|e| e.reason.chars().count() <= 1000 && e.tool.chars().count() <= 200 && !e.reason.contains('\u{7}')));
    human(&hub, "card.complete", json!({}));
    assert!(events(&hub).iter().all(|e| !e.open()));
}

// ----- returned cards -----

fn question() -> Value {
    json!({"product": "Bakery", "question": "Which bread mix goes into the Friday box?",
        "context": "The bakery packs many orders each Friday.", "example": "A household can choose a rye loaf for Friday.",
        "options": [{"text": "Choose rye", "why": "Households asked for more rye."}, {"text": "Keep white bread"}], "pick": "a",
        "if_no_answer": "Keep the current bread mix until next Friday.", "note_to_self": "Update the bread mix once it is approved."})
}
fn pr(number: u64) -> Value {
    json!({"repo": "Bakery/notebook", "number": number, "head_sha": "a".repeat(40), "summary": "The bakery adds rye to the order form.",
        "who_notices": "Households placing a bread order.", "tests": "Placed a rye order in the mock.",
        "undo": "Revert the commit.", "after_merge": "Reload the order form."})
}

#[test]
fn a_card_shown_without_card_writer_settles_returned_ones_of_its_kind() {
    let hub = hub();
    let who = relay::who(&hub, 2).unwrap();
    let bounce = |tool: &'static str, target: &str| card_bounced(&hub,
        Posted { who: &who, tool, target: target.into(), label: None }, "MISSING: How many?", now_ms());
    let open = || events(&hub).into_iter().filter(Event::open).filter_map(|e| e.target).collect::<Vec<_>>();
    bounce("post_question", "Q90");
    bounce("post_pr", "bakery/notebook#12");
    bounce("post_card", "A90");
    // Another session's card settles nothing here, except for the same pull request.
    questions::post(&hub, 1, question()).unwrap();
    crate::prs::tool(&hub, 1, "post_pr", pr(13)).unwrap();
    assert_eq!(open(), ["Q90", "bakery/notebook#12", "A90"]);
    crate::prs::tool(&hub, 1, "post_pr", pr(12)).unwrap();
    assert_eq!(open(), ["Q90", "A90"]);
    let mut other = question();
    other["question"] = json!("Which jam goes into the Friday box?");
    questions::post(&hub, 2, other).unwrap();
    assert_eq!(open(), ["A90"]);
    cards::tool(&hub, 2, "post_card", json!({"project": "Bakery", "title": "Order flour", "summary": "The bakery needs flour."})).unwrap();
    assert_eq!(open(), Vec::<String>::new());
    // Changing a card the human has already is no new one.
    bounce("post_card", "A91");
    cards::tool(&hub, 2, "update_card", json!({"id": 1, "due_label": "before Friday"})).unwrap();
    assert_eq!(open(), ["A91"]);
    cards::tool(&hub, 2, "post_card", json!({"project": "Bakery", "title": "Order salt", "summary": "The bakery needs salt."})).unwrap();
    assert_eq!(open(), Vec::<String>::new());

    // Taking back an open card is no success with another one.
    bounce("post_question", "Q91");
    questions::withdraw(&hub, 2, 2, "Not needed now").unwrap();
    assert_eq!(open(), ["Q91"]);
    // Merging does settle a returned pull request, also one with the longest name GitHub allows.
    let long = format!("{}/{}", "o".repeat(100), "r".repeat(100));
    bounce("post_pr", "bakery/notebook#14");
    bounce("post_pr", &pr_target(&long, 1i64 << 53));
    let run = tokio::runtime::Runtime::new().unwrap();
    run.block_on(merged(&hub, 1, "bakery/Notebook", 14));
    assert_eq!(open().len(), 2);
    run.block_on(merged(&hub, 1, &long, 1 << 53));
    assert_eq!(open(), ["Q91"]);
}

#[test]
fn targets_come_only_from_arguments_of_a_known_shape() {
    let t = |tool: &str, args: Value| target(tool, &args);
    assert_eq!(t("mcp__muster__post_pr", json!({"repo": "bakery/notebook", "number": 12})).as_deref(), Some("bakery/notebook#12"));
    for args in [json!({"repo": "bakery", "number": 1}), json!({"repo": "a/b c", "number": 1}), json!({"repo": "a/b/c", "number": 1}), json!({"repo": "a/b", "number": "1"}), json!(7)] {
        assert_eq!(t("post_pr", args), None);
    }
    let long = format!("{}/{}", "o".repeat(100), "r".repeat(100));
    assert_eq!(t("post_pr", json!({"repo": long, "number": 12})), Some(format!("{long}#12")));
    assert_eq!(t("post_pr", json!({"repo": format!("{long}r"), "number": 12})), None);
    assert_eq!(t("update_card", json!({"id": 7})).as_deref(), Some("A7"));
    assert_eq!(t("update_question_follow_through", json!({"number": 5})).as_deref(), Some("Q5"));
    assert_eq!(t("ask_agent", json!({"agent": " baker "})).as_deref(), Some("baker"));
    assert_eq!(t("send_message", json!({"session_id": 4})).as_deref(), Some("session 4"));
    assert_eq!(t("tell_agent", json!({"agent": "x".repeat(101)})), None);
    assert_eq!(t("post_question", json!({"question": "Which bread?"})), None);
}

// ----- reports from guard processes -----

#[test]
fn guard_processes_report_refusals_and_the_first_pass_after_one() {
    let (hub, log) = (hub(), Log::new());
    hub.edit_session_for_test(3, |s| s.kind = SessionKind::Antigravity);
    let send = |sid, passed: bool, body: Value| reported(&hub, sid, passed, &body);
    assert!(send(1, false, json!("nothing")).is_err());
    assert!(send(9, false, json!({"tool": "Bash"})).is_err(), "no such session");
    // Claude Code runs its own guards, and a shell has none.
    for kind in [SessionKind::Claude, SessionKind::Shell] {
        hub.edit_session_for_test(2, |s| s.kind = kind);
        for passed in [false, true] { assert!(send(2, passed, json!({"tool": "Bash", "said": ["Name the tests."]})).is_err()); }
    }
    assert!(events(&hub).is_empty());
    for (sid, tool) in [(1, "Bash"), (1, "Bash"), (3, "mcp__muster__post_pr")] {
        // The folder is the session's, whatever the report says.
        send(sid, false, json!({"tool": tool, "target": Value::Null, "cwd": "/elsewhere", "said": ["Name the tests. Post it again.", 7, "Too long."]})).unwrap();
    }
    log.add(line(now_ms(), "post_pr", SHOP, "Too long."));
    log.add(line(now_ms(), "post_pr", SHOP, "Name the tests."));
    log.read(&hub);
    assert_eq!(rows(&hub), [
        ("Bash".into(), "codex-guard".into(), true), ("Bash".into(), "codex-guard".into(), true), ("post_pr".into(), "agy-guard".into(), true),
    ]);
    check(&hub, now_ms());
    assert_eq!(open_card(&hub).unwrap()["covered_events"], json!([1, 2]));
    send(3, true, json!({"tool": "Bash"})).unwrap();
    assert!(open_card(&hub).is_some(), "another session's");
    send(1, true, json!({"tool": "Bash"})).unwrap();
    assert_eq!(card(&hub).unwrap()["status"], "withdrawn");
    // Muster's own tools are settled by the call itself.
    done(&hub, 3, "post_pr");
    assert!(events(&hub).iter().all(|e| !e.open()));
}

#[test]
fn a_report_keeps_only_bounded_texts() {
    let hub = hub();
    let long = "x".repeat(20_000);
    let said: Vec<&str> = vec![&long; 40];
    reported(&hub, 1, false, &json!({"tool": long, "target": long, "cwd": long, "said": said})).unwrap();
    let e = events(&hub).remove(0);
    let said: usize = e.details.said.iter().map(|s| s.text.chars().count()).sum();
    assert_eq!((e.tool.chars().count(), e.target.unwrap().chars().count(), e.reason.chars().count(), said <= SAID_MAX), (NAME_MAX, TARGET_MAX, REASON_MAX, true));
    assert_eq!(e.details.cwd.as_deref(), Some(SHOP));
}

/// Keeps the database busy until the returned call.
fn busy(hub: &Hub) -> impl FnOnce() + use<> {
    let (release, held) = std::sync::mpsc::channel::<()>();
    let (locked, is_locked) = std::sync::mpsc::channel();
    let store = hub.store().clone();
    let holder = std::thread::spawn(move || store.hold_for_test(|| {
        locked.send(()).unwrap();
        let _ = held.recv_timeout(std::time::Duration::from_secs(20));
    }));
    is_locked.recv().unwrap();
    move || {
        release.send(()).unwrap();
        holder.join().unwrap();
    }
}

/// The ledger can wait for the disk. The threads that serve every session must not.
#[tokio::test]
async fn keeping_a_call_never_holds_up_the_runtime() {
    let hub = hub();
    let release = busy(&hub);
    let start = std::time::Instant::now();
    let h = hub.clone();
    let call = tokio::spawn(async move { super::called(&h, 1, "post_pr", &json!({}), None, End::Done).await });
    // This runtime has one thread, so it gets here only if the call left it.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert!(!call.is_finished() && start.elapsed() < std::time::Duration::from_secs(15));
    release();
    call.await.unwrap();
}

#[test]
fn the_ledger_never_reads_the_owners_log_in_tests() {
    // Unless a test names one (src/mcp/tests.rs does, in a process of its own).
    assert!(std::env::var_os("MUSTER_CARD_GUARD_LOG").is_none_or(|v| v == "off") && log::path().is_none());
    assert!(!Path::new(LogMark::KEY).exists());
}

// ----- the window's Blocked log -----

/// The open counts told to the windows since the last look.
fn counts(rx: &mut tokio::sync::broadcast::Receiver<crate::hub::ServerEvent>) -> Vec<usize> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|e| if let crate::hub::ServerEvent::BlockedChanged { open_count } = e { Some(open_count) } else { None }).collect()
}

#[tokio::test]
async fn the_windows_hear_of_every_way_the_ledger_changes() {
    let (hub, log) = (hub(), Log::new());
    let mut rx = hub.subscribe();
    // A guard, a messaging limit that opens no card, the hop limit and card-writer.
    deny(&hub, 1, "post_pr", "Name the tests.");
    assert_eq!(counts(&mut rx), [1]);
    called(&hub, 2, "send_message", Some(Receiver::Session(1)), End::Refused { why: "The daily cap is reached.".into(), limit: None });
    assert_eq!(counts(&mut rx), [2]);
    called(&hub, 2, "spawn_session", CODEX, End::refused(&guard::check_hop(Origin::Human, 25, None).unwrap_err()));
    assert_eq!(counts(&mut rx), [3]);
    let who = relay::who(&hub, 2).unwrap();
    let returned = || Posted { who: &who, tool: "post_question", target: "Q7".into(), label: None };
    card_bounced(&hub, returned(), "MISSING: How many?", now_ms());
    assert_eq!(counts(&mut rx), [4]);
    // The guard log, once for what it adds. A check that finds nothing new says nothing.
    log.add(line(now_ms(), "post_card", BAKERY, "Say who it is for.") + &line(now_ms(), "post_card", BAKERY, "Give a deadline."));
    assert_eq!((log.read(&hub), counts(&mut rx)), (2, vec![6]));
    assert_eq!((log.read(&hub), counts(&mut rx)), (0, vec![]));
    // Getting through settles them. A success with nothing to settle says nothing.
    done(&hub, 1, "post_pr");
    assert_eq!(counts(&mut rx), [5]);
    done(&hub, 1, "post_pr");
    assert_eq!(counts(&mut rx), Vec::<usize>::new());
    card_landed(&hub, returned());
    assert_eq!(counts(&mut rx), [4]);
    called(&hub, 2, "spawn_session", CODEX, End::Done);
    assert_eq!(counts(&mut rx), [3]);
    // A reply the hop limit stopped is stored with its message.
    let baker = named(&hub, 2, "baker", SessionKind::Claude);
    let m = asked(&hub, baker, ("session:1", 1), Origin::Human, 24);
    hub.store().set_agent_answer(m.id, &past_the_limit(AnswerStatus::Delivering)).unwrap();
    let no = Answer { note: Some("too deep".into()), ..past_the_limit(AnswerStatus::Refused) };
    counts(&mut rx);
    assert!(reply_ended(&hub, &m, &no, Some(Limit::Hop(Hop { origin: Origin::Human, hop: 25 }))).await.unwrap());
    assert_eq!(counts(&mut rx), [4]);
    // Closing the card puts aside what it covers: the reply.
    assert_eq!(open_card(&hub).unwrap()["covered_events"].as_array().unwrap().len(), 1);
    human(&hub, "card.complete", json!({}));
    assert_eq!(counts(&mut rx), [3]);
}

#[tokio::test]
async fn dismissing_from_the_log_keeps_the_card_in_step() {
    let hub = hub();
    for _ in 0..2 { deny(&hub, 1, "post_pr", "Name the tests."); }
    deny(&hub, 2, "Bash", "Not in this folder.");
    check(&hub, now_ms());
    assert_eq!(open_card(&hub).unwrap()["covered_events"], json!([1, 2]));
    let mut rx = hub.subscribe();
    // One of the two: the card stays, about the other.
    assert_eq!(dismiss(&hub, vec![1]).await.unwrap(), json!({"dismissed": 1, "open_count": 2}));
    let left = open_card(&hub).unwrap();
    assert_eq!((&left["covered_events"], &left["title"]), (&json!([2]), &json!("Blocked work · 1 item stopped")));
    // Both changes reach the windows.
    let seen: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).map(|e| json!(e)).collect();
    assert_eq!(seen.iter().map(|e| e["event"].as_str().unwrap()).collect::<Vec<_>>(), ["card_upserted", "blocked_changed"]);
    assert_eq!((&seen[0]["data"]["covered_events"], &seen[1]["data"]), (&json!([2]), &json!({"open_count": 2})));
    // The last one on the card withdraws it. What isn't open, or was never there, doesn't count.
    assert_eq!(dismiss(&hub, vec![1, 2, 999]).await.unwrap(), json!({"dismissed": 1, "open_count": 1}));
    assert_eq!((card(&hub).unwrap()["status"].as_str(), counts(&mut rx)), (Some("withdrawn"), vec![1]));
    assert_eq!(dismiss(&hub, vec![1, 2, 999]).await.unwrap(), json!({"dismissed": 0, "open_count": 1}));
    assert_eq!(counts(&mut rx), Vec::<usize>::new());
    // The next check doesn't bring them back.
    check(&hub, now_ms());
    assert_eq!(open_card(&hub), None);
    // Nothing, and more than one listing shows, are refused whole.
    for ids in [vec![], vec![3; LIST_MAX + 1]] {
        assert!(dismiss(&hub, ids).await.unwrap_err().to_string().contains("1 to 500"));
    }
    assert!(events(&hub).iter().any(|e| e.id == 3 && e.open()));
}

/// Changes at the same moment: whoever's count is told last, it is the one that is true at the end.
#[test]
fn the_last_count_told_is_the_newest() {
    let hub = hub();
    let mut rx = hub.subscribe();
    std::thread::scope(|s| {
        for t in 0..4 {
            let hub = &hub;
            s.spawn(move || for i in 0..10 { deny(hub, 1, &format!("tool_{t}_{i}"), "Not now.") });
        }
    });
    let all = counts(&mut rx);
    assert_eq!((all.len(), all.last()), (40, Some(&40)));
    assert!(all.is_sorted(), "{all:?}");
}

/// A full disk or a damaged table while the card is saved.
#[tokio::test]
async fn a_dismissal_whose_card_cant_be_saved_changes_nothing_and_can_be_tried_again() {
    let hub = hub();
    for _ in 0..2 { deny(&hub, 1, "post_pr", "Name the tests."); }
    check(&hub, now_ms());
    let before = open_card(&hub).unwrap();
    let mut rx = hub.subscribe();
    hub.store().blocked_sql_for_test("CREATE TRIGGER full BEFORE UPDATE ON cards BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;");
    let why = format!("{:#}", dismiss(&hub, vec![1, 2]).await.unwrap_err());
    assert!(why.contains("the disk is full"), "{why}");
    assert!(events(&hub).iter().all(Event::open), "the rows and the card change together");
    assert_eq!((open_card(&hub).unwrap(), rx.try_recv().is_err()), (before, true), "nobody hears of it");
    hub.store().blocked_sql_for_test("DROP TRIGGER full;");
    assert_eq!(dismiss(&hub, vec![1, 2]).await.unwrap(), json!({"dismissed": 2, "open_count": 0}));
    assert_eq!((card(&hub).unwrap()["status"].as_str(), counts(&mut rx)), (Some("withdrawn"), vec![0]));
}

/// An open log that also shows what is over must drop these, though the count stays.
#[test]
fn the_windows_hear_when_old_rows_are_dropped() {
    let hub = hub();
    deny(&hub, 1, "post_pr", "Name the tests.");
    deny(&hub, 2, "Bash", "Not in this folder.");
    let long_ago = now_ms() - crate::hub::EVENT_MAX_AGE_MS - HOUR;
    hub.store().dismiss_blocked(&[1], long_ago).unwrap();
    let mut rx = hub.subscribe();
    hub.prune_events();
    assert_eq!((events(&hub).iter().map(|e| e.id).collect::<Vec<_>>(), counts(&mut rx)), (vec![2], vec![1]));
    // Nothing old is left: an hour later there is nothing to tell.
    hub.prune_events();
    assert_eq!(counts(&mut rx), Vec::<usize>::new());
}

/// Both are over, and the ledger doesn't say which of them the human got to see. So neither the
/// listing nor the window may claim that a returned card got through.
#[test]
fn a_returned_card_that_was_withdrawn_reads_like_one_that_was_posted_again() {
    let hub = hub();
    let (posted, withdrawn) = (relay::who(&hub, 1).unwrap(), relay::who(&hub, 2).unwrap());
    for (who, target) in [(&posted, "Q7"), (&withdrawn, "Q8")] {
        card_bounced(&hub, Posted { who, tool: "post_question", target: target.into(), label: None }, "MISSING: How many?", now_ms());
    }
    card_landed(&hub, Posted { who: &posted, tool: "post_question", target: "Q9".into(), label: None });
    assert!(gives_up(&hub, &withdrawn, "post_question", "Q8").unwrap());
    let all = list(&hub, None, false, None).unwrap();
    let outcome = |target: &str| {
        let mut e = all["events"].as_array().unwrap().iter().find(|e| e["target"] == target).unwrap().clone();
        assert!(e["resolved_at"].is_i64() && e["dismissed_at"].is_null(), "{e}");
        for own in ["id", "created_at", "resolved_at", "target", "agent_name", "session_id"] { e.as_object_mut().unwrap().remove(own); }
        e
    };
    assert_eq!(outcome("Q7"), outcome("Q8"));
}
