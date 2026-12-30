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

    assert_eq!(s.dismiss_blocked(&[ids[1], ids[3], 999], 50).unwrap(), 2);
    assert_eq!(s.dismiss_blocked(&[ids[1]], 60).unwrap(), 0, "already put aside");
    let who = Actor { agent_id: Some(0), ..Default::default() };
    assert_eq!(s.resolve_blocked(&who, "post_pr", None, &[Kind::GuardDenied], 70).unwrap(), 1);
    assert_eq!(list(None, true, 10), [bounced, ids[2]]);
    let all = s.blocked_events(None, false, usize::MAX).unwrap();
    let at = |id| all.iter().find(|e| e.id == id).map(|e| (e.resolved_at, e.dismissed_at)).unwrap();
    assert_eq!((at(ids[0]), at(ids[1]), at(ids[2])), ((Some(70), None), (None, Some(50)), (None, None)));

    for i in 0..LIST_MAX as i64 + 20 { s.record_blocked(&denied(100 + i, "Bash", i)).unwrap(); }
    assert_eq!(list(None, false, usize::MAX).len(), LIST_MAX);
}

#[test]
fn retention_drops_only_what_was_settled_long_ago() {
    let s = Store::open_memory().unwrap();
    let ids: Vec<i64> = (0..5).map(|i| s.record_blocked(&denied(i, "post_pr", 1)).unwrap()).collect();
    let settle = |i: i64, at| s.resolve_blocked(&Actor { agent_id: Some(i), ..Default::default() }, "post_pr", None, &[Kind::GuardDenied], at).unwrap();
    settle(0, 100);
    settle(1, 900);
    s.dismiss_blocked(&[ids[2]], 100).unwrap();
    s.dismiss_blocked(&[ids[3]], 900).unwrap();
    assert_eq!(s.prune_events(500, 10).unwrap(), 2);
    // The last one is as old as the others and still open.
    assert_eq!(s.blocked_events(None, false, 10).unwrap().iter().map(|e| e.id).collect::<Vec<_>>(), [ids[4], ids[3], ids[1]]);
}

#[test]
fn a_loop_counts_up_one_row_and_never_mixes_agents_or_tools() {
    let s = Store::open_memory().unwrap();
    for i in 0..GROUP_MAX + 30 { s.record_blocked(&denied(1, "Bash", i)).unwrap(); }
    s.record_blocked(&denied(2, "Bash", 1)).unwrap();
    s.record_blocked(&denied(1, "Edit", 1)).unwrap();
    let all = s.blocked_events(None, true, 500).unwrap();
    assert_eq!(all.len() as i64, GROUP_MAX + 2);
    let newest = &all[2];
    assert_eq!((newest.details.repeats, newest.created_at), (30, GROUP_MAX + 29));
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
        next.details = Details { cwd: Some("/work/shop".into()), said: Some("Say who it is for.".into()), ..Default::default() };
        s.record_blocked(&next).unwrap();
        s.blocked_sql_for_test(&format!("DELETE FROM blocked_events WHERE id > {good} AND kind='guard_denied' AND created_at=1"));
    }
    assert_eq!(s.resolve_blocked(&Actor { agent_id: Some(1), dirs: vec!["/work".into()], ..Default::default() }, "post_pr", None, &[Kind::GuardDenied], 9).unwrap(), 1);
}
