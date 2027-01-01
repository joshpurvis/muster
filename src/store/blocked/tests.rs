//! The ledger itself: its table, what it keeps and drops, and how it reads damaged rows.
use super::*;
use rusqlite::Connection;

fn denied(agent: i64, tool: &str, at: i64) -> New {
    New {
        created_at: at,
        kind: Kind::GuardDenied,
        actor: Actor { agent_id: Some(agent), name: Some("baker".into()), session_id: Some(1), dirs: vec![] },
        tool: tool.into(),
        target: None,
        reason: "Say who it is for.".into(),
        source: "mcp-card-guard",
        details: Details::default(),
    }
}

fn columns(conn: &Connection) -> Vec<(String, String, bool)> {
    conn.prepare("SELECT name, type, \"notnull\" FROM pragma_table_info('blocked_events')").unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().collect::<Result<_, _>>().unwrap()
}

#[test]
fn a_new_database_and_an_upgraded_one_get_the_same_ledger() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.db");
    let conn = Connection::open(&old).unwrap();
    for sql in &MIGRATIONS[..46] { conn.execute_batch(sql).unwrap(); }
    conn.pragma_update(None, "user_version", 46).unwrap();
    conn.execute("INSERT INTO runtime_state(key, record) VALUES ('kept', '7')", []).unwrap();
    assert!(columns(&conn).is_empty());
    drop(conn);

    let upgraded = Store::open(&old).unwrap();
    assert_eq!(upgraded.load_runtime::<i64>("kept").unwrap(), Some(7));
    let fresh = Store::open(&dir.path().join("new.db")).unwrap();
    for store in [&upgraded, &fresh] {
        let conn = store.conn.lock();
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, MIGRATIONS.len() as i64);
        let columns = columns(&conn);
        let required: Vec<&str> = columns.iter().filter(|c| c.2).map(|c| c.0.as_str()).collect();
        assert_eq!(required, ["created_at", "kind", "tool", "reason", "source"]);
        assert_eq!(columns.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["id", "created_at", "kind", "agent_id", "agent_name",
            "session_id", "tool", "target", "reason", "source", "resolved_at", "dismissed_at", "details"]);
        let index: Vec<String> = conn.prepare("SELECT name FROM pragma_index_info('blocked_events_kind') ORDER BY seqno").unwrap()
            .query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(index, ["created_at", "kind", "resolved_at"]);
        drop(conn);
        assert_eq!(store.record_blocked(&denied(1, "post_pr", 5)).unwrap(), 1);
    }
    // Opening it again changes nothing.
    drop(upgraded);
    assert_eq!(Store::open(&old).unwrap().blocked_events(None, false, 10).unwrap().len(), 1);
}

#[test]
fn listing_filters_and_dismissing_touches_only_the_named_rows() {
    let s = Store::open_memory().unwrap();
    let ids: Vec<i64> = (0..4).map(|i| s.record_blocked(&denied(i, "post_pr", i)).unwrap()).collect();
    let bounced = s.record_blocked(&New { kind: Kind::CardBounced, target: Some("Q5".into()), ..denied(9, "post_question", 9) }).unwrap();
    let list = |kind, open, limit| s.blocked_events(kind, open, limit).unwrap().iter().map(|e| e.id).collect::<Vec<_>>();
    assert_eq!(list(None, false, 10), [bounced, ids[3], ids[2], ids[1], ids[0]]);
    assert_eq!(list(Some(Kind::GuardDenied), false, 2), [ids[3], ids[2]]);
    assert_eq!(list(Some(Kind::McpRefused), false, 10), Vec::<i64>::new());

    assert_eq!(s.open_blocked().unwrap(), 5);
    let put_aside = |ids: &[i64], now| { let d = s.dismiss_blocked(ids, now).unwrap(); (d.rows, d.open) };
    assert_eq!(put_aside(&[ids[1], ids[3], 999], 50), (2, 3));
    assert_eq!(put_aside(&[ids[1]], 60), (0, 3), "already put aside");
    let who = Actor { agent_id: Some(0), ..Default::default() };
    assert_eq!(s.resolve_blocked(&who, "post_pr", None, &[Kind::GuardDenied], 70, None).unwrap(), 1);
    assert_eq!(list(None, true, 10), [bounced, ids[2]]);
    assert_eq!(s.open_blocked().unwrap(), 2);
    let all = s.blocked_events(None, false, usize::MAX).unwrap();
    let at = |id| all.iter().find(|e| e.id == id).map(|e| (e.resolved_at, e.dismissed_at)).unwrap();
    assert_eq!((at(ids[0]), at(ids[1]), at(ids[2])), ((Some(70), None), (None, Some(50)), (None, None)));

    for i in 0..LIST_MAX as i64 + 20 { s.record_blocked(&denied(100 + i, "Bash", i)).unwrap(); }
    assert_eq!(list(None, false, usize::MAX).len(), LIST_MAX);
    assert_eq!(s.open_blocked().unwrap(), LIST_MAX + 22, "the count has no such limit");
}

#[test]
fn retention_drops_only_what_was_settled_long_ago() {
    let s = Store::open_memory().unwrap();
    let ids: Vec<i64> = (0..5).map(|i| s.record_blocked(&denied(i, "post_pr", 1)).unwrap()).collect();
    let settle = |i: i64, at| s.resolve_blocked(&Actor { agent_id: Some(i), ..Default::default() }, "post_pr", None, &[Kind::GuardDenied], at, None).unwrap();
    settle(0, 100);
    settle(1, 900);
    s.dismiss_blocked(&[ids[2]], 100).unwrap();
    s.dismiss_blocked(&[ids[3]], 900).unwrap();
    assert_eq!(s.prune_events(500, 10).unwrap(), (0, 2));
    // The last one is as old as the others and still open.
    assert_eq!(s.blocked_events(None, false, 10).unwrap().iter().map(|e| e.id).collect::<Vec<_>>(), [ids[4], ids[3], ids[1]]);
}

/// The guard log is read every five minutes, and a first read takes a day of it.
#[test]
fn what_was_stopped_last_comes_first_however_late_the_rest_arrived() {
    let s = Store::open_memory().unwrap();
    let keep = |at| s.record_blocked(&denied(at, "post_pr", at)).unwrap();
    let (newest, late, same, older) = (keep(900), keep(100), keep(900), keep(500));
    let list = |limit| s.blocked_events(None, true, limit).unwrap().iter().map(|e| e.id).collect::<Vec<_>>();
    assert_eq!(list(9), [same, newest, older, late]);
    // At the cutoff the old ones go, and of two from the same moment the one stored first.
    assert_eq!((list(2), list(1)), (vec![same, newest], vec![same]));
    // Rows that no listing shows take no place in it, wherever they would sort.
    s.blocked_sql_for_test("INSERT INTO blocked_events(created_at, kind, tool, reason, source) VALUES ('soon', 'guard_denied', 'x', 'y', 'z');
        INSERT INTO blocked_events(created_at, kind, tool, reason, source) VALUES (999, 'later_kind', 'x', 'y', 'z');");
    assert_eq!(list(1), [same]);
}

/// The SQL can't name the kinds by itself: a new one must be added there too.
#[test]
fn every_kind_is_listed_and_counted() {
    let s = Store::open_memory().unwrap();
    for kind in [Kind::GuardDenied, Kind::CardBounced, Kind::McpRefused] {
        s.record_blocked(&New { kind, ..denied(1, "post_pr", 1) }).unwrap();
        assert!(LISTED.contains(&format!("'{}'", kind.as_str())));
    }
    let (events, open) = s.list_blocked(None, false, 9).unwrap();
    assert_eq!((events.len(), open), (3, 3));
}

#[test]
fn a_listing_and_its_count_are_from_the_same_moment() {
    let s = Store::open_memory().unwrap();
    let ids: Vec<i64> = (0..300).map(|i| s.record_blocked(&denied(i, "post_pr", i)).unwrap()).collect();
    std::thread::scope(|t| {
        for part in ids.chunks(100) {
            let s = &s;
            t.spawn(move || for id in part { s.dismiss_blocked(&[*id], 7).unwrap(); });
        }
        loop {
            let (events, open) = s.list_blocked(None, true, LIST_MAX).unwrap();
            assert_eq!(events.len(), open);
            if open == 0 { break }
        }
    });
}

/// Past the cap an old row makes room, so no row ever stands for a later refusal.
#[test]
fn a_loop_makes_room_without_mixing_agents_tools_or_targets() {
    let s = Store::open_memory().unwrap();
    let extra = 30;
    let ids: Vec<i64> = (0..GROUP_MAX + extra).map(|i| s.record_blocked(&denied(1, "Bash", i as i64)).unwrap()).collect();
    // Stopped after all of those, so they come first in the listing.
    let others = [denied(2, "Bash", 900), denied(1, "Edit", 900), New { target: Some("bakery/notebook#12".into()), ..denied(1, "Bash", 900) }];
    for other in &others { s.record_blocked(other).unwrap(); }
    let mut all = s.blocked_events(None, true, 500).unwrap();
    assert_eq!(all.len(), GROUP_MAX + others.len());
    all.drain(..others.len());
    // Newest first: every one of the last refusals under its own id and time, and the very first.
    let kept: Vec<i64> = ids[extra + 1..].iter().rev().chain(&ids[..1]).copied().collect();
    assert_eq!(all.iter().map(|e| e.id).collect::<Vec<_>>(), kept);
    assert_eq!((all[0].created_at, all.last().unwrap().created_at), ((GROUP_MAX + extra - 1) as i64, 0));
    assert_eq!(all.iter().map(|e| 1 + e.details.repeats as usize).sum::<usize>(), GROUP_MAX + extra, "none is forgotten");
}

#[test]
fn an_agent_settles_only_its_own_rows() {
    let s = Store::open_memory().unwrap();
    let dir = || Details { dir: Some("/work/shop".into()), ..Default::default() };
    let row = |agent_id, session_id| s.record_blocked(&New {
        actor: Actor { agent_id, session_id, ..Default::default() }, source: GUARD_LOG, details: dir(), ..denied(0, "post_pr", 1)
    }).unwrap();
    let (first, second, unnamed, unknown) = (row(Some(1), Some(1)), row(Some(2), Some(2)), row(None, Some(3)), row(None, None));
    let settle = |agent_id, session_id| {
        let who = Actor { agent_id, session_id, dirs: vec!["/work/shop".into()], ..Default::default() };
        let before: Vec<i64> = s.blocked_events(None, true, 9).unwrap().iter().map(|e| e.id).collect();
        s.resolve_blocked(&who, "post_pr", None, &[Kind::GuardDenied], 9, None).unwrap();
        let after: Vec<i64> = s.blocked_events(None, true, 9).unwrap().iter().map(|e| e.id).collect();
        before.into_iter().filter(|id| !after.contains(id)).collect::<Vec<_>>()
    };
    // Another agent in the same folder, first in a session of its own and then in the first one's.
    // The row that names nobody is anyone's there.
    assert_eq!(settle(Some(7), Some(7)), [unknown]);
    assert_eq!(settle(Some(7), Some(1)), Vec::<i64>::new());
    // The agent counts and not its session, and a session that was unnamed then is the same one now.
    assert_eq!(settle(Some(1), Some(8)), [first]);
    assert_eq!(settle(Some(9), Some(3)), [unnamed]);
    // Its session, once it has no name.
    assert_eq!(settle(None, Some(2)), [second]);
}

/// Every success runs this, so it must not read the settled rows.
#[test]
fn settling_reads_only_open_rows_of_the_tool() {
    let s = Store::open_memory().unwrap();
    let conn = s.conn.lock();
    for i in 0..200 { conn.execute("INSERT INTO blocked_events(created_at, kind, tool, reason, source, resolved_at) VALUES (?1, 'guard_denied', 'Bash', 'x', 'y', 5)", [i]).unwrap(); }
    let who = mine("1", "2", "'[]'");
    for sql in [
        format!("UPDATE blocked_events SET resolved_at=1 WHERE resolved_at IS NULL AND tool='Bash' AND kind IN (SELECT value FROM json_each('[]')) AND {who}"),
        format!("UPDATE blocked_events SET resolved_at=1 WHERE resolved_at IS NULL AND kind='card_bounced' AND tool='post_pr' AND (lower(target)='x' OR {who})"),
        "SELECT DISTINCT tool FROM blocked_events WHERE resolved_at IS NULL AND kind='guard_denied' AND agent_id=1".into(),
    ] {
        let plan: Vec<String> = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap().query_map([], |r| r.get(3)).unwrap().collect::<Result<_, _>>().unwrap();
        assert!(plan.iter().any(|p| p.contains("blocked_events_open")) && !plan.iter().any(|p| p == "SCAN blocked_events"), "{plan:?}");
    }
}

#[test]
fn damaged_rows_are_passed_over() {
    let s = Store::open_memory().unwrap();
    let good = s.record_blocked(&denied(1, "post_pr", 1)).unwrap();
    s.blocked_sql_for_test("
        INSERT INTO blocked_events(created_at, kind, tool, reason, source) VALUES (2, 'later_kind', 'x', 'y', 'z');
        INSERT INTO blocked_events(created_at, kind, tool, reason, source) VALUES ('soon', 'guard_denied', 'x', 'y', 'z');
        INSERT INTO blocked_events(created_at, kind, tool, reason, source) VALUES (3, x'ff00', 'x', 'y', 'z');");
    let details = |sql: &str| s.blocked_sql_for_test(&format!("UPDATE blocked_events SET details={sql} WHERE id={good}"));
    for sql in ["'not JSON'", "x'00ff'", "'[1]'", "'{\"repeats\":\"many\"}'", "NULL", "CAST(x'7b22ff227d' AS TEXT)"] {
        details(sql);
        let all = s.blocked_events(None, false, 10).unwrap();
        assert_eq!(all.iter().map(|e| (e.id, &e.details)).collect::<Vec<_>>(), [(good, &Details::default())], "{sql}");
        // Nor does one stop what comes next.
        s.refresh_watchdog_card(now_ms(), Some(1)).unwrap();
        let mut next = denied(1, "post_pr", 1);
        next.details = Details { cwd: Some("/work/shop".into()), said: vec![crate::blocked::Said { text: "Say who it is for.".into(), logged: false }], ..Default::default() };
        s.record_blocked(&next).unwrap();
        s.blocked_sql_for_test(&format!("DELETE FROM blocked_events WHERE id > {good} AND kind='guard_denied' AND created_at=1"));
    }
    assert_eq!(s.resolve_blocked(&Actor { agent_id: Some(1), dirs: vec!["/work".into()], ..Default::default() }, "post_pr", None, &[Kind::GuardDenied], 9, None).unwrap(), 1);
}
