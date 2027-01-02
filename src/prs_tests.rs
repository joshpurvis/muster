//! Tests for src/prs.rs: the four rules against real `gh pr view` output (gh 2.102.1, names and
//! links replaced: src/prs_fixtures/), the check, posting again, and merges through a fake `gh`.

use super::*;
use crate::agents::Agent;
use crate::pr::merge_args;
use crate::relay::DeliveryStatus;
use crate::agents::Origin;
use std::path::PathBuf;
use std::time::Duration;

const CHECKS_PASSED: &str = include_str!("prs_fixtures/open_checks_passed.json");
const STATUS_FAILED: &str = include_str!("prs_fixtures/open_status_failed.json");
const CHECK_RUNNING: &str = include_str!("prs_fixtures/open_check_running.json");
const DRAFT: &str = include_str!("prs_fixtures/draft.json");
const DRAFT_CONFLICTING: &str = include_str!("prs_fixtures/draft_conflicting.json");
const CLOSED: &str = include_str!("prs_fixtures/closed.json");
const MERGED: &str = include_str!("prs_fixtures/merged.json");
const NOT_FOUND: &str = include_str!("prs_fixtures/not_found.stderr");
/// The queue response for CHECKS_PASSED, with its target repeated in the same read.
const QUEUE_NONE: &str = include_str!("prs_fixtures/queue_none.json");
/// The same response with a merge queue.
const QUEUE_ON: &str = r#"{"data":{"repository":{"pullRequest":{"isMergeQueueEnabled":true,"isInMergeQueue":false,"state":"OPEN","isDraft":false,"headRefOid":"48dfa61af872fdf6d21c1e80ced33fdd50948ace","baseRefName":"trunk","url":"https://github.com/acme/notes-app/pull/15068"}}}}"#;

/// The head commit of `open_checks_passed.json`: the card's posted commit in the merge tests.
const HEAD: &str = "48dfa61af872fdf6d21c1e80ced33fdd50948ace";
const OTHER: &str = "1111111111111111111111111111111111111111";
const MERGE_COMMIT: &str = "abcdef0123456789abcdef0123456789abcdef01";

fn read(fixture: &str) -> Read {
    read_view(&serde_json::from_str(fixture).unwrap(), 1)
}

fn head_of(fixture: &str) -> String {
    serde_json::from_str::<Value>(fixture).unwrap()["headRefOid"].as_str().unwrap().to_string()
}

#[test]
fn the_four_rules_from_real_gh_output() {
    // Every check passed or was skipped: Merge on.
    let r = read(CHECKS_PASSED);
    assert_eq!((r.state.as_str(), r.base.as_str(), r.head_sha.as_str()), ("OPEN", "trunk", HEAD));
    assert_eq!((r.checks.total, r.checks.passed, r.checks.failed, r.checks.running), (3, 3, 0, 0));
    let v = verdict(&r, HEAD);
    assert!(v.ok, "{v:?}");
    assert_eq!((v.state, v.commit, v.base, v.checks), (Mark::Pass, Mark::Pass, Mark::Pass, Mark::Pass));
    assert!(r.url.starts_with("https://github.com/"), "{}", r.url);
    // The same read for a commit the agent didn't post: new commits.
    let v = verdict(&r, OTHER);
    assert_eq!((v.ok, v.commit, v.reason.as_deref()), (false, Mark::Warn, Some("it has new commits since it was posted")));

    // A StatusContext FAILURE among passing ones.
    let r = read(STATUS_FAILED);
    assert_eq!((r.checks.total, r.checks.passed, r.checks.failed), (3, 2, 1));
    assert_eq!(r.checks.failing, vec!["license/agreement".to_string()]);
    let v = verdict(&r, &head_of(STATUS_FAILED));
    assert_eq!((v.ok, v.checks, v.reason.as_deref()), (false, Mark::Fail, Some("1 of 3 checks failed")));

    // A CheckRun still queued: gh gives it an empty conclusion.
    let r = read(CHECK_RUNNING);
    assert_eq!((r.checks.total, r.checks.running), (1, 1));
    let v = verdict(&r, &head_of(CHECK_RUNNING));
    assert_eq!((v.ok, v.checks, v.reason.as_deref()), (false, Mark::Wait, Some("a check is still running")));

    // A draft, and a draft that also conflicts (ACTION_REQUIRED counts as failed): the state first.
    let v = verdict(&read(DRAFT), &head_of(DRAFT));
    assert_eq!((v.ok, v.state, v.reason.as_deref()), (false, Mark::Fail, Some("it is still a draft")));
    let r = read(DRAFT_CONFLICTING);
    let v = verdict(&r, &head_of(DRAFT_CONFLICTING));
    assert_eq!((v.state, v.base, v.checks), (Mark::Fail, Mark::Fail, Mark::Fail));
    assert_eq!(v.reason.as_deref(), Some("it is still a draft"));
    // The same, not a draft: the conflict is the reason, named with the base branch.
    let mut undrafted = r.clone();
    undrafted.draft = false;
    assert_eq!(verdict(&undrafted, &head_of(DRAFT_CONFLICTING)).reason.as_deref(), Some("it conflicts with main"));

    // Closed and merged.
    let v = verdict(&read(CLOSED), &head_of(CLOSED));
    assert_eq!((v.ok, v.reason.as_deref()), (false, Some("it is closed on GitHub")));
    let r = read(MERGED);
    assert_eq!(r.merge_commit.as_deref(), Some("15163c9f7575cf6d62224bc1f814aafb7cad8b48"));
    assert_eq!((r.mergeable.as_str(), r.checks.total), ("UNKNOWN", 0));
    let v = verdict(&r, &head_of(MERGED));
    assert_eq!(v.reason.as_deref(), Some("it is merged on GitHub already"));
    // No checks at all is fine ("GitHub runs no checks here"), and UNKNOWN doesn't refuse on its own.
    let mut open = r.clone();
    open.state = "OPEN".into();
    let v = verdict(&open, &head_of(MERGED));
    assert!(v.ok, "{v:?}");
    assert_eq!((v.base, v.checks), (Mark::Wait, Mark::None));
}

#[test]
fn a_check_muster_cant_read_as_passed_counts_as_failed() {
    let one = |c: Value| read_view(&json!({"state": "OPEN", "headRefOid": HEAD, "mergeable": "MERGEABLE", "statusCheckRollup": [c]}), 1);
    for c in [json!({"__typename": "CheckRun", "status": "COMPLETED", "conclusion": "CANCELLED", "name": "a"}),
        json!({"__typename": "CheckRun", "status": "COMPLETED", "conclusion": "", "name": "a"}),
        json!({"__typename": "StatusContext", "state": "ERROR", "context": "a"}),
        json!({"__typename": "SomethingNew", "name": "a"}), json!({})]
    {
        assert_eq!(verdict(&one(c.clone()), HEAD).checks, Mark::Fail, "{c}");
    }
    for c in [json!({"__typename": "CheckRun", "status": "IN_PROGRESS", "conclusion": ""}),
        json!({"__typename": "StatusContext", "state": "PENDING"}), json!({"__typename": "StatusContext", "state": "EXPECTED"})]
    {
        assert_eq!(verdict(&one(c.clone()), HEAD).checks, Mark::Wait, "{c}");
    }
    // GitHub's text is cleaned, and a head that isn't a commit id never matches.
    let r = read_view(&json!({"state": "OPEN", "headRefOid": "HEAD; rm -rf /", "title": "a\u{1b}[31mred\nline",
        "url": "javascript:alert(1)", "mergeable": "MERGEABLE"}), 1);
    assert_eq!(r.head_sha, "");
    assert_eq!(r.url, "");
    assert!(!r.title.contains('\u{1b}'), "{:?}", r.title);
    assert_eq!(verdict(&r, HEAD).commit, Mark::Warn);
}

#[test]
fn status_check_rollup_uses_latest_run_per_check() {
    let view = |rollup: Value| read_view(&json!({
        "state": "OPEN", "isDraft": false, "headRefOid": HEAD, "baseRefName": "master",
        "mergeable": "MERGEABLE", "autoMergeRequest": null, "statusCheckRollup": rollup,
    }), 1);

    // Reruns on the same SHA: older FAILURE and CANCELLED runs are superseded by the latest SUCCESS,
    // regardless of the order GitHub returns them in.
    let rerun_pass = json!([
        {"__typename": "CheckRun", "workflowName": "CI", "name": "verify", "status": "COMPLETED", "conclusion": "FAILURE", "startedAt": "2026-12-23T00:20:45Z", "completedAt": "2026-12-23T00:33:23Z"},
        {"__typename": "CheckRun", "workflowName": "CI", "name": "verify", "status": "COMPLETED", "conclusion": "CANCELLED", "startedAt": "2026-12-23T04:23:48Z", "completedAt": "2026-12-23T04:23:58Z"},
        {"__typename": "CheckRun", "workflowName": "CI", "name": "verify", "status": "COMPLETED", "conclusion": "SUCCESS", "startedAt": "2026-12-23T04:45:17Z", "completedAt": "2026-12-23T04:57:27Z"},
    ]);
    let r = view(rerun_pass);
    assert_eq!((r.checks.total, r.checks.passed, r.checks.failed, r.checks.running), (1, 1, 0, 0));
    assert!(verdict(&r, HEAD).ok, "{:?}", verdict(&r, HEAD));

    // Out-of-order rollup: newer FAILURE beats older SUCCESS.
    let newer_fail = json!([
        {"__typename": "CheckRun", "workflowName": "CI", "name": "verify", "status": "COMPLETED", "conclusion": "FAILURE", "startedAt": "2026-12-23T05:00:00Z", "completedAt": "2026-12-23T05:05:00Z"},
        {"__typename": "CheckRun", "workflowName": "CI", "name": "verify", "status": "COMPLETED", "conclusion": "SUCCESS", "startedAt": "2026-12-23T04:00:00Z", "completedAt": "2026-12-23T04:05:00Z"},
    ]);
    let r = view(newer_fail);
    assert_eq!((r.checks.total, r.checks.passed, r.checks.failed), (1, 0, 1));
    assert_eq!(verdict(&r, HEAD).reason.as_deref(), Some("1 of 1 check failed"));

    // A fresh QUEUED rerun without timestamps supersedes an older SUCCESS so Muster waits.
    let queued_rerun = json!([
        {"__typename": "CheckRun", "workflowName": "CI", "name": "verify", "status": "COMPLETED", "conclusion": "SUCCESS", "startedAt": "2026-12-23T04:00:00Z", "completedAt": "2026-12-23T04:05:00Z"},
        {"__typename": "CheckRun", "workflowName": "CI", "name": "verify", "status": "QUEUED", "conclusion": "", "startedAt": "", "completedAt": ""},
    ]);
    let r = view(queued_rerun);
    assert_eq!((r.checks.total, r.checks.passed, r.checks.running), (1, 0, 1));
    assert_eq!(verdict(&r, HEAD).checks, Mark::Wait);

    // Distinct workflowName with the same job name stays separate (fail-closed).
    let two_workflows = json!([
        {"__typename": "CheckRun", "workflowName": "CI", "name": "verify", "status": "COMPLETED", "conclusion": "SUCCESS", "startedAt": "2026-12-23T04:45:17Z"},
        {"__typename": "CheckRun", "workflowName": "Security", "name": "verify", "status": "COMPLETED", "conclusion": "FAILURE", "startedAt": "2026-12-23T04:40:00Z"},
    ]);
    let r = view(two_workflows);
    assert_eq!((r.checks.total, r.checks.passed, r.checks.failed), (2, 1, 1));
    assert_eq!(verdict(&r, HEAD).reason.as_deref(), Some("1 of 2 checks failed"));

    // StatusContext deduplicates by context using createdAt.
    let status_rerun = json!([
        {"__typename": "StatusContext", "context": "ci/deploy", "state": "FAILURE", "createdAt": "2026-12-23T01:00:00Z"},
        {"__typename": "StatusContext", "context": "ci/deploy", "state": "SUCCESS", "createdAt": "2026-12-23T02:00:00Z"},
    ]);
    let r = view(status_rerun);
    assert_eq!((r.checks.total, r.checks.passed, r.checks.failed), (1, 1, 0));
    assert!(verdict(&r, HEAD).ok);

    // Unnamed or unknown entries are never collapsed.
    let unnamed = json!([
        {"__typename": "CheckRun", "workflowName": "CI", "name": "", "status": "COMPLETED", "conclusion": "FAILURE"},
        {"__typename": "CheckRun", "workflowName": "CI", "name": "", "status": "COMPLETED", "conclusion": "SUCCESS"},
        {"__typename": "SomethingNew", "name": "x"},
    ]);
    let r = view(unnamed);
    assert_eq!((r.checks.total, r.checks.passed, r.checks.failed), (3, 1, 2));
}

// ----- the hub -----

/// Sessions 1 shell, 2 claude, 3 codex, 4 claude started by 2, all in channel 1.
fn fixture() -> Arc<Hub> {
    fixture_on(crate::store::Store::open_memory().unwrap())
}

fn fixture_on(store: crate::store::Store) -> Arc<Hub> {
    fixture_at(store, 0)
}

fn fixture_at(store: crate::store::Store, port: u16) -> Arc<Hub> {
    if store.load_sessions().map(|s| s.is_empty()).unwrap_or(true) {
        let ws = store.insert_workspace("repo", "/w/repo", false, 0).unwrap();
        let mut ch = crate::mcp::guard::test_channel(0);
        ch.workspace_id = ws;
        store.insert_channel(&ch).unwrap();
        for (kind, parent) in [(SessionKind::Shell, None), (SessionKind::Claude, None), (SessionKind::Codex, None),
            (SessionKind::Claude, Some(2))]
        {
            let mut info = crate::mcp::guard::test_session(0, parent);
            info.kind = kind;
            store.insert_session(&crate::store::StoredSession { info, extra_args: vec![] }).unwrap();
        }
    }
    let cfg = crate::hub::HubConfig {
        port,
        client_token: "t".into(),
        muster_bin: PathBuf::from("/bin/true"),
        terminal_host: None,
        openrouter_key: None,
    };
    Hub::new(cfg, store).unwrap()
}

fn agent(hub: &Hub, name: &str, kind: SessionKind, sid: SessionId) -> Agent {
    let a = agents::create(hub, agents::NewAgent {
        working_location: None, account_profile: None, provider: None, name: name.into(), kind: Some(kind),
        model: None, effort: None, persona: None, accepts: None, permissions: None, autostart: false, sleep_after_min: None,
    })
    .unwrap();
    hub.agents().link_session(hub.store(), a.id, Some(sid)).unwrap();
    hub.agents().by_id(a.id).unwrap()
}

#[tokio::test]
async fn a_refused_pr_result_retries_the_note_only_after_restart() {
    use crate::terminal::testing::{live, serving_host};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("pr.db");
    {
        let hub = fixture_on(crate::store::Store::open(&db).unwrap());
        let a = agent(&hub, "qa", SessionKind::Claude, 2);
        post(&hub, 2, good()).unwrap();
        let route = agents::Route { origin: Origin::Human, hop: 0, reply_to: None };
        let msg = agents::message_record(&a, "lead", None, route, "another message");
        let mut slot = 0;
        for _ in 0..crate::mcp::guard::AGENT_DAILY_PROMPT_CAP { slot = hub.store().insert_agent_message(&msg).unwrap(); }
        ask_changes(&hub, 1, 1, "Include the test report.").await.unwrap();
        send_notes(&hub, 1).await;
        let p = hub.store().pr(1).unwrap().unwrap();
        assert_eq!(p.outbox[0].delivery.status, DeliveryStatus::Refused);
        assert_eq!(p.outbox[0].delivery.retry_at, Some(p.outbox[0].delivery.at.unwrap() + crate::relay::RETRY_INTERVAL));
        assert_eq!(list(&hub).unwrap()["prs"][0]["status"], "changes_asked");
        hub.store().delete_agent_message(slot).unwrap();
        hub.store().update_pr(1, |p| { p.outbox[0].delivery.retry_at = Some(now_ms() - 1); Ok(()) }).unwrap();
    }
    let hub = fixture_on(crate::store::Store::open(&db).unwrap());
    let (service, path, _) = serving_host("pr-result-retry");
    hub.install_terminal_for_test(2, live(&service, 2, 1, &path));
    hub.edit_session_for_test(2, |s| s.state = AgentState::Working);
    resume(&hub, unfinished(&hub)).await;
    send_notes(&hub, 1).await;
    let p = hub.store().pr(1).unwrap().unwrap();
    assert_eq!(p.status, Status::ChangesAsked);
    assert_eq!(p.outbox.len(), 1);
    let d = &p.outbox[0].delivery;
    assert_eq!(d.status, DeliveryStatus::Delivered);
    assert!(crate::inject::holds_message(&hub, d.msg_id.unwrap()));
    assert!(d.retry_at.is_none() && list(&hub).unwrap()["prs"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_new_result_or_repost_cancels_the_previous_retry() {
    use crate::terminal::testing::{live, serving_host};
    for repost in [false, true] {
        let hub = fixture();
        let (service, path, host) = serving_host("superseded-result");
        *host.screen.lock() = crate::adapters::tui::testutil::snap(include_str!("adapters/fixtures/claude_idle_fresh.txt"));
        hub.install_terminal_for_test(2, live(&service, 2, 1, &path));
        hub.edit_session_for_test(2, |s| s.state = AgentState::Working);
        let a = agent(&hub, "qa", SessionKind::Claude, 2);
        post(&hub, 2, good()).unwrap();
        hub.store().update_pr(1, |p| {
            push(p, NoteKind::Refused, "muster", "Merge outcome unknown.".into());
            let mut d = crate::relay::outcome(DeliveryStatus::Refused, "not delivered: queue full".into());
            d.retry_at = Some(now_ms() - 1);
            p.outbox[0].delivery = d;
            if !repost { push(p, NoteKind::Merged, "muster", "Merge confirmed.".into()); }
            Ok(())
        }).unwrap();
        if repost { post(&hub, 2, with(|v| v["head_sha"] = json!(OTHER))).unwrap(); }
        send_notes(&hub, 1).await;
        let messages = hub.store().agent_messages(Some(a.id), None, 10).unwrap();
        assert_eq!(messages.len(), usize::from(!repost), "only the current result may reach the poster");
        assert!(messages.iter().all(|m| m.text.as_deref().unwrap().contains("Merge confirmed.")));
        if !repost {
            // The current result made it into the busy poster's queue. A repost before
            // typing supersedes this one too.
            post(&hub, 2, with(|v| v["head_sha"] = json!(OTHER))).unwrap();
            let msg = messages[0].id;
            crate::inject::spawn_tasks(hub.clone());
            hub.edit_session_for_test(2, |s| s.state = AgentState::Idle);
            tokio::time::timeout(Duration::from_secs(5), async {
                while hub.store().agent_message(msg).unwrap().unwrap().refused.is_none() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.expect("a repost must retire the admitted result before typing");
            assert!(host.inputs.lock().is_empty());
        }
    }
}

#[tokio::test]
async fn a_spend_refusal_at_submission_schedules_the_stored_result() {
    use crate::terminal::testing::{live, serving_host};
    let hub = fixture();
    let (service, path, host) = serving_host("queued-spend");
    *host.screen.lock() = crate::adapters::tui::testutil::snap(include_str!("adapters/fixtures/claude_idle_fresh.txt"));
    hub.install_terminal_for_test(2, live(&service, 2, 1, &path));
    hub.edit_session_for_test(2, |s| s.state = AgentState::Working);
    let a = agent(&hub, "qa", SessionKind::Claude, 2);
    hub.agents().update(hub.store(), a.id, |a| {
        a.accepts_origins.push(Origin::Schedule);
        a.provider = crate::openrouter::Provider::OpenRouter;
    }).unwrap();
    let dollars = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let spend = dollars.clone();
    hub.spend.set_fetcher(Some(Arc::new(move || {
        let n = f64::from(spend.load(std::sync::atomic::Ordering::Relaxed));
        Box::pin(async move { Ok(crate::spend::KeyUsage { usage: n, usage_daily: n }) })
    })), Arc::new(now_ms));
    hub.spend.refresh(&hub).await;
    post(&hub, 2, good()).unwrap();
    hub.store().update_pr(1, |p| {
        push(p, NoteKind::Merged, "muster", "Merge confirmed.".into());
        p.outbox[0].route = Some(agents::Prov { origin: Origin::Schedule, hop: 0, msg_id: None });
        Ok(())
    }).unwrap();
    send_notes(&hub, 1).await;
    let queued = hub.store().pr(1).unwrap().unwrap().outbox.remove(0).delivery;
    assert_eq!(queued.status, DeliveryStatus::Delivered, "{queued:?}");
    let msg = queued.msg_id.unwrap();
    assert!(crate::inject::holds_message(&hub, msg));

    dollars.store(100, std::sync::atomic::Ordering::Relaxed);
    hub.spend.refresh(&hub).await;
    let mut events = hub.subscribe();
    crate::inject::spawn_tasks(hub.clone());
    hub.edit_session_for_test(2, |s| s.state = AgentState::Idle);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let crate::hub::ServerEvent::PrUpserted(p) = events.recv().await.unwrap()
                && p["outbox"][0]["delivery"]["retry_at"].is_i64() { break }
        }
    }).await.expect("the submission-time spend refusal must publish the retry");
    let d = hub.store().pr(1).unwrap().unwrap().outbox.remove(0).delivery;
    assert_eq!(d.status, DeliveryStatus::Refused);
    assert_eq!(d.retry_at, Some(d.at.unwrap() + crate::relay::RETRY_INTERVAL));
    assert!(d.note.unwrap().contains("daily cap"));
    assert!(hub.store().agent_message(msg).unwrap().unwrap().refused.is_some());
    assert!(host.inputs.lock().is_empty());
}

fn temp_dir(what: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("muster-prs-{what}-{}-{:x}", std::process::id(), rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn good() -> Value {
    json!({
        "repo": "acme/notes-app",
        "number": 15068,
        "head_sha": HEAD,
        "summary": "The sign-up card now shows on every error page, not only the first one.",
        "who_notices": "Anyone who lands on an error page.",
        "tests": "Ran the unit tests (212 passed) and opened each error page in the mock.",
        "undo": "Revert the merge commit.",
        "after_merge": "I pull and rebuild; then reload the window.",
    })
}

fn with(f: impl FnOnce(&mut Value)) -> Value {
    let mut v = good();
    f(&mut v);
    v
}

fn checked(v: Value) -> Result<Checked, Vec<String>> {
    check(serde_json::from_value(v).unwrap())
}

#[test]
fn comparison_rows_survive_reposting_and_old_records_keep_their_shape() {
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    let saved = || serde_json::to_value(hub.store().pr(1).unwrap().unwrap()).unwrap();
    let old = saved();
    for key in ["comparison_rows", "worked_example", "subject", "costs", "technical"] {
        assert!(old.get(key).is_none());
    }
    assert_eq!(serde_json::to_value(serde_json::from_value::<Pr>(old.clone()).unwrap()).unwrap(), old);
    let mut v = good();
    v["changes"] = json!([{"what":"Shelves","before":{"number":"2","text":"full"},
        "after":{"number":"3","text":"room for boxes"}}]);
    v["subject"] = json!("Shelf space");
    v["worked_example"] = json!({"case":"Friday delivery","before":"stack the boxes","after":"room for all"});
    v["costs"] = json!({"time":"one hour","money":"none","usage":"none","risk":"none"});
    v["technical"] = json!("Review the shelf plan.");
    let picture = std::env::current_dir().unwrap().join("web/m/icon.svg");
    v["pictures"] = json!([{"path":picture,"caption":"Shelf today","side":"before","focus":{"x":25.5,"y":100}}]);
    post(&hub, 3, v.clone()).unwrap();
    let record = saved();
    assert_eq!(record["comparison_rows"], v["changes"]);
    assert_eq!(record["pictures"][0]["focus"], v["pictures"][0]["focus"]);
    for key in ["worked_example", "subject", "costs", "technical"] {
        assert_eq!(record[key], v[key]);
    }
    post(&hub, 3, good()).unwrap();
    assert!(saved().get("comparison_rows").is_none());
}

#[test]
fn a_title_is_kept_with_its_post_and_cards_without_one_stay_as_they_were() {
    let hub = fixture();
    let saved = || serde_json::to_value(hub.store().pr(1).unwrap().unwrap()).unwrap();
    let repost = |title: Value| { post(&hub, 3, with(|v| v["title"] = title)).unwrap(); saved() };
    // A record stored before titles has no such key, reads as no title and is written back the same.
    post(&hub, 3, good()).unwrap();
    let old = saved();
    assert!(old.get("title").is_none(), "{old}");
    let read = serde_json::from_value::<Pr>(old.clone()).unwrap();
    assert_eq!((&read.title, serde_json::to_value(&read).unwrap()), (&None, old));
    // Each post brings its own: kept clean, replaced, and gone again without one.
    assert_eq!(repost(json!("  Sign up from\u{202e} any error page\u{7} "))["title"], "Sign up from any error page");
    assert_eq!(get(&hub, 1).unwrap()["title"], "Sign up from any error page");
    assert_eq!(repost(json!("Every error page offers sign-up"))["title"], "Every error page offers sign-up");
    assert!(repost(Value::Null).get("title").is_none());
}

#[test]
fn a_title_is_one_line_of_1_to_160_characters() {
    let title = |t: &str| checked(with(|v| v["title"] = json!(t)));
    for good in ["x".to_string(), "é".repeat(160), format!(" {} \n", "é".repeat(160))] {
        assert_eq!(title(&good).unwrap().title.as_deref(), Some(good.trim()));
    }
    for (bad, needle) in [("", "title is missing"), (" \n ", "title is missing"), ("Sign-up\r\nhere", "title must be one line"),
        ("Sign-up\u{2028}here", "title must be one line"), ("Sign-up\u{2029}here", "title must be one line"),
        (&"é".repeat(161), "title is too long (161 characters, at most 160)")]
    {
        let e = title(bad).unwrap_err();
        assert!(e.len() == 1 && e[0].contains(needle), "{bad:?}: {e:?}");
    }
    assert!(serde_json::from_value::<NewPr>(with(|v| v["title"] = json!(7))).is_err());
}

#[test]
fn decision_fields_require_changes_but_folded_notes_do_not() {
    let mut base = good();
    base["technical"] = json!("Review the shelf plan.");
    base["subject"] = json!("Shelf space");
    assert!(checked(base.clone()).is_ok());
    for fields in [&["costs"][..], &["worked_example"], &["costs", "worked_example"]] {
        let mut v = base.clone();
        for &field in fields {
            v[field] = match field {
                "costs" => json!({"time":"one hour","money":"none","usage":"none","risk":"none"}),
                "worked_example" => json!({"case":"Friday delivery","before":"stack the boxes","after":"room for all"}),
                _ => unreachable!(),
            };
        }
        assert_eq!(checked(v).unwrap_err(),
            [format!("These fields show only in the before/after table, so send changes too: {}", fields.join(", "))]);
    }
}

#[test]
fn comparison_refusals_list_both_missing_numbers_limits_and_partial_costs() {
    let row = json!({"what":"Boxes","before":{"text":"one"},"after":{"text":"é".repeat(161)}});
    let e = checked(with(|v| {
        v["changes"] = json!(vec![row; 5]);
        v["costs"] = json!({"time":"none"});
        v["technical"] = json!("x".repeat(1601));
    })).unwrap_err().join("\n");
    for part in ["1 to 4", "row 1.before.number", "row 1.after.number", "row 1.after.text",
                 "costs.money", "costs.usage", "costs.risk", "technical"] {
        assert!(e.contains(part), "{part}: {e}");
    }
}

#[test]
fn the_check_lists_every_problem_at_once() {
    assert!(checked(good()).is_ok());
    // Trimmed and lowercased where GitHub doesn't care.
    let c = checked(with(|v| v["head_sha"] = json!(format!(" {} ", HEAD.to_uppercase())))).unwrap();
    assert_eq!(c.head_sha, HEAD);
    for (key, needle) in [("summary", "summary is missing"), ("who_notices", "who_notices is missing"),
        ("tests", "tests is missing"), ("undo", "undo is missing"), ("after_merge", "after_merge is missing")]
    {
        let e = checked(with(|v| { v.as_object_mut().unwrap().remove(key); })).unwrap_err();
        assert!(e.iter().any(|p| p.contains(needle)), "{key}: {e:?}");
    }
    for (bad, needle) in [(json!({"repo": "notes-app"}), "repo: OWNER/NAME"), (json!({"repo": "acme/notes app"}), "repo: OWNER/NAME"),
        (json!({"repo": "acme/notes-app/x"}), "repo: OWNER/NAME"), (json!({"number": 0}), "number:"),
        (json!({"head_sha": "48dfa61"}), "head_sha:"), (json!({"head_sha": "HEAD"}), "head_sha:"),
        (json!({"summary": "short"}), "summary is too short")]
    {
        let e = checked(with(|v| for (k, x) in bad.as_object().unwrap() { v[k] = x.clone(); })).unwrap_err();
        assert!(e.iter().any(|p| p.contains(needle)), "{bad}: {e:?}");
    }
    // Every problem at once.
    let e = checked(json!({"repo": "x", "number": 0, "head_sha": "y"})).unwrap_err();
    assert!(e.len() >= 8, "{e:?}");
    // Unknown fields are refused, not dropped.
    assert!(serde_json::from_value::<NewPr>(with(|v| v["merge_method"] = json!("squash"))).is_err());
}

#[test]
fn pictures_are_images_at_absolute_paths_and_at_most_six() {
    let dir = temp_dir("pics");
    let png = dir.join("before.png");
    std::fs::write(&png, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").unwrap();
    let pic = |path: &str, side: &str| json!({"path": path, "caption": "The error page", "side": side});
    let p = png.to_str().unwrap();
    assert_eq!(checked(with(|v| v["pictures"] = json!([pic(p, "before"), pic(p, "after")]))).unwrap().pictures.len(), 2);
    let text = dir.join("notes.png");
    std::fs::write(&text, b"secret=hunter2").unwrap();
    let link = dir.join("link.png");
    std::os::unix::fs::symlink(&png, &link).unwrap();
    for (path, needle) in [("before.png", "absolute path"), (text.to_str().unwrap(), "picture 1:"),
        (link.to_str().unwrap(), "not a symlink"), ("/etc/passwd", "png, jpg, gif, webp or svg only"),
        (dir.join("gone.png").to_str().unwrap(), "picture 1:")]
    {
        let e = checked(with(|v| v["pictures"] = json!([pic(path, "after")]))).unwrap_err();
        assert!(e.iter().any(|x| x.contains(needle)), "{path}: {e:?}");
    }
    let e = checked(with(|v| v["pictures"] = json!(vec![pic(p, "after"); 7]))).unwrap_err();
    assert!(e.iter().any(|x| x.contains("at most 6 pictures")), "{e:?}");
    let e = checked(with(|v| v["pictures"] = json!([{"path": p, "caption": "", "side": "after"}]))).unwrap_err();
    assert!(e.iter().any(|x| x.contains("caption is missing")), "{e:?}");
    assert!(serde_json::from_value::<NewPr>(with(|v| v["pictures"] = json!([{"path": p, "caption": "x", "side": "during"}]))).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn rail_respects_the_pull_request_revision() {
    let hub = fixture();
    let mut args = good();
    args["est_minutes"] = json!(4);
    post(&hub, 3, args).unwrap();
    let args = json!({"id":1,"post":1,"snoozed_until":now_ms()+3600000});
    let p = crate::cards::human(&hub,"pr.snooze",args.clone()).unwrap();
    assert_eq!(p["est_minutes"],4);
    assert_eq!(p["snoozed_until"],args["snoozed_until"]);
    post(&hub, 3, good()).unwrap();
    assert!(crate::cards::human(&hub,"pr.reject",args).is_err());
    let p = crate::cards::human(&hub,"pr.reject",json!({"id":1,"post":2})).unwrap();
    assert_eq!(p["status"],"rejected");
    assert!(list(&hub).unwrap()["prs"].as_array().unwrap().is_empty());
}

#[test]
fn posting_again_keeps_the_card_and_only_its_poster_can() {
    let hub = fixture();
    let builder = agent(&hub, "builder-2", SessionKind::Codex, 3);
    let dir = temp_dir("repost");
    let png = dir.join("after.png");
    std::fs::write(&png, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").unwrap();
    let out = post(&hub, 3, with(|v| v["pictures"] = json!([{"path": png.to_str().unwrap(), "caption": "After", "side": "after"}]))).unwrap();
    assert_eq!((out["card"].as_str(), out["replaced"].as_bool()), (Some("P1"), Some(false)));
    assert!(out["result_goes_to"].as_str().unwrap().contains("builder-2, by name"), "{out}");
    // Muster's own copy: the agent's file changing later doesn't change the card.
    std::fs::write(&png, b"secret=hunter2").unwrap();
    let pic = picture(&hub, 1, 1, 0).unwrap();
    assert!(pic["src"].as_str().unwrap().starts_with("data:image/png;base64,"), "{pic}");
    assert!(hub.store().pr_dir(1).join("1/0.png").is_file());
    // A shell can't post; another session can't post over it; GitHub's names ignore case.
    assert!(post(&hub, 1, good()).unwrap_err().to_string().contains("only agent sessions"));
    let e = post(&hub, 2, with(|v| v["repo"] = json!("ACME/Notes-App"))).unwrap_err().to_string();
    assert!(e.contains("builder-2 posted"), "{e}");
    // The same agent, from a fresh session, posts it again for a new commit: the same card, post
    // 2, without pictures; the first post's pictures go.
    hub.agents().link_session(hub.store(), builder.id, Some(4)).unwrap();
    hub.store().update_pr(1, |p| { p.later = Some(5); p.stale_told = true; Ok(()) }).unwrap();
    let out = post(&hub, 4, with(|v| v["head_sha"] = json!(OTHER))).unwrap();
    assert_eq!((out["card"].as_str(), out["replaced"].as_bool()), (Some("P1"), Some(true)));
    let pr = hub.store().pr(1).unwrap().unwrap();
    assert_eq!((pr.post, pr.head_sha.as_str(), pr.later, pr.stale_told, pr.pictures.len()), (2, OTHER, None, false, 0));
    assert!(!hub.store().pr_dir(1).join("1").exists());
    // While it is being merged, nobody posts over it.
    hub.store().update_pr(1, |p| { p.status = Status::Merging; Ok(()) }).unwrap();
    assert!(post(&hub, 4, good()).unwrap_err().to_string().contains("merging"));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(hub.store().prs_root());
}

#[test]
fn withdrawing_is_the_posters_and_list_shows_open_then_done() {
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    post(&hub, 3, with(|v| v["number"] = json!(2))).unwrap();
    assert!(withdraw(&hub, 2, "acme/notes-app", 15068, "not mine to take").unwrap_err().to_string().contains("not you"));
    assert!(withdraw(&hub, 3, "acme/notes-app", 15068, "x").unwrap_err().to_string().contains("reason"));
    let w = withdraw(&hub, 3, "Acme/Notes-App", 15068, "it will be posted again later").unwrap();
    assert_eq!(w["status"], "withdrawn");
    assert!(withdraw(&hub, 3, "acme/notes-app", 15068, "again, twice").is_err());
    // The list holds open cards and finished ones, not withdrawn ones.
    let list = list(&hub).unwrap();
    let cards: Vec<&str> = list["prs"].as_array().unwrap().iter().map(|p| p["card"].as_str().unwrap()).collect();
    assert_eq!(cards, vec!["P2"]);
    // The window never sees the words sent to the poster (their delivery, yes).
    hub.store().update_pr(2, |p| { push(p, NoteKind::Stale, "muster", "secret words".into()); Ok(()) }).unwrap();
    let v = get(&hub, 2).unwrap();
    assert!(!v.to_string().contains("secret words"), "{v}");
    assert_eq!(v["outbox"][0]["delivery"]["status"], "pending");
}

// ----- a fake gh -----

/// A `gh` that answers `api` (the merge queue question) with `queue.json` (default: none, the
/// captured reply) or fails with `queue.err`, answers `pr view` with `view.json` (or fails with `view.err`, exit 1) and logs
/// every call's arguments to `calls`. `pr merge` sleeps `merge.sleep` seconds, prints `merge.err`
/// and exits with `merge.exit` (default 0); on exit 0 it swaps `merged.json` in as the view, and
/// `later.err` in as `view.err` (the reads after it fail).
struct FakeGh {
    dir: PathBuf,
    gh: Arc<Gh>,
}

impl FakeGh {
    fn new(view: &str) -> FakeGh {
        let dir = temp_dir("gh");
        std::fs::write(dir.join("view.json"), view).unwrap();
        std::fs::write(dir.join("queue_none.json"), QUEUE_NONE).unwrap();
        let d = dir.display();
        let script = format!(r#"#!/bin/sh
echo "$@" >> '{d}/calls'
if [ "$1" = api ]; then
  while [ -f '{d}/queue.hold' ]; do sleep 0.01; done
  if [ -f '{d}/queue.err' ]; then cat '{d}/queue.err' >&2; exit 1; fi
  if [ -f '{d}/queue.json' ]; then cat '{d}/queue.json'; else cat '{d}/queue_none.json'; fi
  exit 0
fi
case "$2" in
view)
  if [ -f '{d}/view.err' ]; then cat '{d}/view.err' >&2; exit 1; fi
  cat '{d}/view.json'
  if [ -f '{d}/delayed.json' ]; then mv '{d}/delayed.json' '{d}/view.json'; fi;;
merge)
  [ -f '{d}/merge.sleep' ] && sleep "$(cat '{d}/merge.sleep')"
  code=0; [ -f '{d}/merge.exit' ] && code="$(cat '{d}/merge.exit')"
  [ -f '{d}/merge.err' ] && cat '{d}/merge.err' >&2
  if [ -f '{d}/second.json' ]; then cp '{d}/second.json' '{d}/delayed.json'; fi
  if [ "$code" = 0 ]; then
    [ -f '{d}/merged.json' ] && cp '{d}/merged.json' '{d}/view.json'
    [ -f '{d}/later.err' ] && cp '{d}/later.err' '{d}/view.err'
  fi
  exit "$code";;
esac
"#);
        let path = dir.join("gh");
        std::fs::write(&path, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let gh = Arc::new(Gh::new(path.into_os_string(), dir.clone()));
        FakeGh { dir, gh }
    }

    fn set(&self, file: &str, body: &str) {
        std::fs::write(self.dir.join(file), body).unwrap();
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("calls")).unwrap_or_default().lines().map(str::to_string).collect()
    }

    fn merges(&self) -> Vec<String> {
        self.calls().into_iter().filter(|c| c.starts_with("pr merge")).collect()
    }
}

impl Drop for FakeGh {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// `open_checks_passed.json` after a merge of its head as `MERGE_COMMIT`.
fn merged_view() -> String {
    view_with(|v| {
        v["state"] = json!("MERGED");
        v["mergeable"] = json!("UNKNOWN");
        v["mergeCommit"] = json!({"oid": MERGE_COMMIT});
    })
}

fn view_with(f: impl FnOnce(&mut Value)) -> String {
    let mut v: Value = serde_json::from_str(CHECKS_PASSED).unwrap();
    f(&mut v);
    v.to_string()
}

/// Card `id`'s last GitHub read as if it were a minute old (Check again reads at most every 3 s).
fn age(hub: &Hub, id: i64) {
    hub.store().update_pr(id, |p| {
        if let Some(r) = p.github.as_mut() { r.at -= 60_000; }
        if let Some(e) = p.read_error.as_mut() { e.at -= 60_000; }
        Ok(())
    }).unwrap();
}

/// Click Merge on card `id` as the window would (the commit, base and post it shows), and wait
/// for the merge to end. Err: refused at the click.
async fn click(hub: &Arc<Hub>, gh: &FakeGh, id: i64, sha: &str) -> anyhow::Result<Value> {
    let p = hub.store().pr(id)?.unwrap();
    let base = p.github.as_ref().map_or("trunk".to_string(), |r| r.base.clone());
    let v = merge(hub, gh.gh.clone(), id, sha, &base, p.post)?;
    assert_eq!(v["status"], "merging", "{v}");
    for _ in 0..1000 {
        let p = hub.store().pr(id)?.unwrap();
        if p.status != Status::Merging {
            // The poster's message is on its way once the card says so.
            tokio::time::sleep(Duration::from_millis(20)).await;
            return get(hub, id);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the merge never ended");
}

/// `pr.refresh` of every card, waiting for its reads (they go on after it answers).
async fn refresh_all(hub: &Arc<Hub>, gh: &FakeGh) {
    refresh(hub, gh.gh.clone(), None, Refresh::Routine).await.unwrap();
    let key = Arc::as_ptr(hub) as usize;
    for _ in 0..500 {
        if !reading().lock().unwrap().iter().any(|(k, _)| *k == key) { return }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the reads never ended");
}

/// What the window shows before a click: a first read of card `id`.
async fn first_read(hub: &Arc<Hub>, gh: &FakeGh, id: i64) {
    let v = refresh(hub, gh.gh.clone(), Some(id), Refresh::Forced).await.unwrap();
    assert!(v.get("read_error").is_none(), "{}", v["read_error"]);
}

fn notes(hub: &Hub, id: i64, kind: NoteKind) -> Vec<Note> {
    hub.store().pr(id).unwrap().unwrap().outbox.into_iter().filter(|n| n.kind == kind).collect()
}

#[tokio::test]
async fn a_click_merges_exactly_the_posted_commit_and_tells_the_poster() {
    let hub = fixture();
    agent(&hub, "builder-2", SessionKind::Codex, 3);
    post(&hub, 3, good()).unwrap();
    let gh = FakeGh::new(CHECKS_PASSED);
    gh.set("merged.json", &merged_view());
    // Not read from GitHub yet: no base to show, so nothing to click.
    assert!(merge(&hub, gh.gh.clone(), 1, HEAD, "trunk", 1).unwrap_err().to_string().contains("changed since you looked"));
    first_read(&hub, &gh, 1).await;
    // The window saw another commit, another post or another base: refused before anything runs.
    let before = gh.calls().len();
    for (sha, base, post) in [(OTHER, "trunk", 1), (HEAD, "main", 1), (HEAD, "trunk", 2)] {
        let e = merge(&hub, gh.gh.clone(), 1, sha, base, post).unwrap_err().to_string();
        assert!(e.contains("changed since you looked"), "{e}");
    }
    assert_eq!(gh.calls().len(), before);
    let v = click(&hub, &gh, 1, &HEAD.to_uppercase()).await.unwrap();
    assert_eq!(v["status"], "merged", "{v}");
    assert_eq!(v["merge"]["commit"], MERGE_COMMIT);
    assert!(v["merge"]["sent_at"].as_i64().is_some());
    // Exactly one write, with exactly these flags: a merge commit, this commit.
    assert_eq!(gh.merges(), vec![format!("pr merge 15068 --repo=acme/notes-app --merge --match-head-commit={HEAD}")]);
    // The merge queue question first (with variables, never in the query), then the write.
    let calls = gh.calls();
    let queue = calls.iter().position(|c| c.starts_with("api graphql -f query=") && c.ends_with("-f owner=acme -f name=notes-app -F number=15068"))
        .expect("queue question");
    let write = calls.iter().position(|c| c.starts_with("pr merge")).unwrap();
    assert!(queue < write);
    assert_eq!(calls.iter().filter(|c| c.starts_with("pr view 15068 --repo=acme/notes-app --json=")).count(), 3);
    let n = notes(&hub, 1, NoteKind::Merged);
    assert_eq!(n.len(), 1);
    assert!(n[0].text.starts_with("Merge result for acme/notes-app #15068: merged."), "{}", n[0].text);
    for needle in [HEAD, MERGE_COMMIT, "into trunk", "I pull and rebuild; then reload the window.", "Card P1",
        "(Muster's note 1 on card P1.)", "Muster didn't delete the branch"]
    {
        assert!(n[0].text.contains(needle), "{needle} missing from {}", n[0].text);
    }
    // Sent by name (this fixture has no terminal host, so it ends undelivered there).
    assert_eq!(n[0].delivery.to.as_deref(), Some("builder-2"));
    assert!(!n[0].delivery.unfinished(), "{:?}", n[0].delivery);
    // A second click: merged already, no second write.
    assert!(merge(&hub, gh.gh.clone(), 1, HEAD, "trunk", 1).unwrap_err().to_string().contains("merged already"));
    assert_eq!(gh.merges().len(), 1);
}

#[test]
fn the_merge_command_has_no_other_flags() {
    let args = merge_args("acme/notes-app", 15068, HEAD);
    assert_eq!(args.join(" "), format!("pr merge 15068 --repo=acme/notes-app --merge --match-head-commit={HEAD}"));
    for flag in ["--admin", "--auto", "--delete-branch", "-d", "--squash", "-s", "--rebase", "-r"] {
        assert!(!args.iter().any(|a| a == flag || a.starts_with(&format!("{flag}="))), "{flag}");
    }
    // Nothing but a checked repo, number and commit reaches the command line.
    let gh = Gh::new("/nonexistent/gh", std::env::temp_dir());
    assert!(gh.merge("acme/notes-app --admin", 1, HEAD).is_err());
    assert!(gh.merge("acme/notes-app", 1, "--admin").is_err());
    assert!(gh.merge("acme/notes-app", 0, HEAD).is_err());
    assert!(matches!(gh.merge("acme/notes-app", 1, HEAD), Err((GhError::Missing, false))));
    assert!(gh.queue("acme/notes-app --x", 1).is_err());
}

#[tokio::test]
async fn a_failing_check_new_commits_or_a_conflict_refuse_without_a_write() {
    for (view, reason) in [
        (view_with(|v| v["statusCheckRollup"][1]["conclusion"] = json!("FAILURE")), "1 of 3 checks failed"),
        (view_with(|v| v["headRefOid"] = json!(OTHER)), "it has new commits since it was posted"),
        (view_with(|v| v["mergeable"] = json!("CONFLICTING")), "it conflicts with trunk"),
        (view_with(|v| v["isDraft"] = json!(true)), "it is still a draft"),
        (view_with(|v| v["statusCheckRollup"][1]["status"] = json!("IN_PROGRESS")), "a check is still running"),
        (view_with(|v| v["autoMergeRequest"] = json!({"enabledAt": "2026-11-18T04:00:00Z", "mergeMethod": "SQUASH"})),
            "auto-merge is on for it on GitHub, so GitHub would merge it by itself"),
        (view_with(|v| v["baseRefName"] = json!("release")), "its base branch changed to release since you looked (you saw trunk)"),
        (view_with(|v| v["url"] = json!("https://github.com/acme/notes-app-2/pull/15068")),
            "GitHub knows it by another name now (https://github.com/acme/notes-app-2/pull/15068); post the card again with that name"),
        (view_with(|v| { v.as_object_mut().unwrap().remove("isDraft"); }), "GitHub's reply lacked something Muster checks; Check again"),
    ] {
        let hub = fixture();
        post(&hub, 3, good()).unwrap();
        let gh = FakeGh::new(CHECKS_PASSED);
        first_read(&hub, &gh, 1).await;
        gh.set("view.json", &view);
        let v = click(&hub, &gh, 1, HEAD).await.unwrap();
        assert!(gh.merges().is_empty(), "{reason}: {:?}", gh.calls());
        assert_eq!(v["refused"]["reason"], reason, "{v}");
        assert!(v["refused"].get("unknown").is_none(), "{v}");
        let pr = hub.store().pr(1).unwrap().unwrap();
        let n = notes(&hub, 1, NoteKind::Refused);
        assert!(n[0].text.contains(&format!("not merged: {reason}")), "{}", n[0].text);
        assert!(n[0].text.contains("Don't merge it yourself"), "{}", n[0].text);
        if reason.contains("new commits") {
            // Stale, and that message is the poster's only one about it.
            assert_eq!((pr.status, pr.stale_told), (Status::Stale, true));
        } else {
            assert_eq!(pr.status, Status::Waiting);
        }
        // Once fixed, a read that passes clears the refusal: Merge is a click away again.
        if reason.contains("checks failed") {
            gh.set("view.json", CHECKS_PASSED);
            // Check again within 3 s of the last read doesn't read again.
            refresh(&hub, gh.gh.clone(), Some(1), Refresh::Forced).await.unwrap();
            assert!(hub.store().pr(1).unwrap().unwrap().refused.is_some());
            age(&hub, 1);
            refresh(&hub, gh.gh.clone(), Some(1), Refresh::Forced).await.unwrap();
            let pr = hub.store().pr(1).unwrap().unwrap();
            assert!(pr.refused.is_none() && pr.verdict.unwrap().ok);
        }
    }
}

#[tokio::test]
async fn a_merge_queue_or_an_unanswered_queue_question_refuse_before_the_write() {
    for (queue, err, reason) in [
        (Some(QUEUE_ON), None, "it merges through a merge queue on GitHub, which Muster doesn't use: merge it there"),
        (Some(r#"{"data":{"repository":{"pullRequest":{"isMergeQueueEnabled":false}}}}"#), None,
            "Muster couldn't check on GitHub whether it merges through a merge queue"),
        (None, Some("HTTP 403: Resource not accessible by integration"), "Muster couldn't check on GitHub whether it merges through a merge queue"),
    ] {
        let hub = fixture();
        post(&hub, 3, good()).unwrap();
        let gh = FakeGh::new(CHECKS_PASSED);
        if let Some(r) = queue { gh.set("queue.json", r) }
        if let Some(e) = err { gh.set("queue.err", e) }
        first_read(&hub, &gh, 1).await;
        let v = click(&hub, &gh, 1, HEAD).await.unwrap();
        assert!(gh.merges().is_empty(), "{:?}", gh.calls());
        assert_eq!(v["refused"]["reason"], reason, "{v}");
    }
    // The captured reply (no queue): it merges.
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    let gh = FakeGh::new(CHECKS_PASSED);
    gh.set("merged.json", &merged_view());
    first_read(&hub, &gh, 1).await;
    assert_eq!(click(&hub, &gh, 1, HEAD).await.unwrap()["status"], "merged");
}

#[tokio::test]
async fn githubs_refusal_a_timeout_and_a_merge_left_open() {
    // gh exits 1 (branch protection): a refusal; GitHub's words whole for the human, and to the
    // poster without gh's suggestion of other flags.
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    let gh = FakeGh::new(CHECKS_PASSED);
    first_read(&hub, &gh, 1).await;
    gh.set("merge.exit", "1");
    gh.set("merge.err", "X Pull request acme/notes-app#15068 is not mergeable: the base branch policy prohibits the merge.\n\
        To have the pull request merged after all the requirements have been met, add the `--auto` flag.\n\
        To use administrator privileges to immediately merge the pull request, add the `--admin` flag.");
    let v = click(&hub, &gh, 1, HEAD).await.unwrap();
    assert_eq!(v["status"], "waiting");
    assert_eq!(v["refused"]["reason"], "GitHub refused the merge");
    assert!(v["refused"].get("unknown").is_none(), "{v}");
    assert!(v["refused"]["github_said"].as_str().unwrap().contains("--admin"), "the human sees it whole: {v}");
    let n = &notes(&hub, 1, NoteKind::Refused)[0].text;
    assert!(n.contains("the base branch policy prohibits the merge") && !n.contains("--admin") && !n.contains("--auto"), "{n}");
    assert_eq!(gh.merges().len(), 1);

    // gh never answers: killed after its timeout; the card isn't left merging, and the result is
    // unknown (it may have merged).
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    let mut slow = FakeGh::new(CHECKS_PASSED);
    first_read(&hub, &slow, 1).await;
    slow.set("merge.sleep", "5");
    let mut g = (*slow.gh).clone();
    g.merge_timeout = Duration::from_millis(300);
    slow.gh = Arc::new(g);
    let started = std::time::Instant::now();
    let v = click(&hub, &slow, 1, HEAD).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(9), "{:?}", started.elapsed());
    assert_eq!((v["status"].as_str(), v["refused"]["unknown"].as_bool()), (Some("waiting"), Some(true)), "{v}");
    assert!(v["refused"]["github_said"].as_str().unwrap().contains("took longer"), "{v}");
    let n = &notes(&hub, 1, NoteKind::Refused)[0].text;
    assert!(n.contains("not known yet") && n.contains("Don't push to its branch"), "{n}");

    // gh exits 0 and GitHub still shows it open (a queue, auto-merge): unknown, never "nothing
    // was merged".
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    let gh = FakeGh::new(CHECKS_PASSED);
    first_read(&hub, &gh, 1).await;
    let v = click(&hub, &gh, 1, HEAD).await.unwrap();
    assert_eq!(v["refused"]["unknown"], true, "{v}");
    assert!(v["refused"]["reason"].as_str().unwrap().contains("hasn't merged it"), "{v}");
    assert!(!notes(&hub, 1, NoteKind::Refused)[0].text.contains("Nothing was merged"));
}

#[tokio::test]
async fn a_merge_whose_result_couldnt_be_read_is_found_by_the_next_read() {
    let hub = fixture();
    agent(&hub, "builder-2", SessionKind::Codex, 3);
    post(&hub, 3, good()).unwrap();
    let gh = FakeGh::new(CHECKS_PASSED);
    first_read(&hub, &gh, 1).await;
    gh.set("merged.json", &merged_view());
    gh.set("later.err", "HTTP 502: Bad Gateway (https://api.github.com/graphql)");
    let v = click(&hub, &gh, 1, HEAD).await.unwrap();
    assert_eq!((v["status"].as_str(), v["refused"]["unknown"].as_bool()), (Some("waiting"), Some(true)), "{v}");
    assert!(v["refused"]["reason"].as_str().unwrap().contains("Check again shows whether it merged"), "{v}");
    // GitHub answers again: merged by this card's click.
    std::fs::remove_file(gh.dir.join("view.err")).unwrap();
    age(&hub, 1);
    let v = refresh(&hub, gh.gh.clone(), Some(1), Refresh::Forced).await.unwrap();
    assert_eq!(v["status"], "merged", "{v}");
    assert_eq!(v["merge"]["commit"], MERGE_COMMIT);
    assert!(v.get("refused").is_none(), "{v}");
    assert_eq!(notes(&hub, 1, NoteKind::Merged).len(), 1);
    assert_eq!(gh.merges().len(), 1);
}

#[tokio::test]
async fn a_refused_click_never_takes_credit_for_a_merge_done_elsewhere() {
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    let gh = FakeGh::new(CHECKS_PASSED);
    first_read(&hub, &gh, 1).await;
    // Refused before any write (a check still running).
    gh.set("view.json", &view_with(|v| v["statusCheckRollup"][1]["status"] = json!("IN_PROGRESS")));
    assert_eq!(click(&hub, &gh, 1, HEAD).await.unwrap()["refused"]["reason"], "a check is still running");
    // Then merged on GitHub's website: closed, not "merged by your click", and no Merged note.
    gh.set("view.json", &merged_view());
    age(&hub, 1);
    let v = refresh(&hub, gh.gh.clone(), Some(1), Refresh::Forced).await.unwrap();
    assert_eq!((v["status"].as_str(), v["closed"]["reason"].as_str()), (Some("closed"), Some("merged on GitHub, not from this card")));
    assert!(notes(&hub, 1, NoteKind::Merged).is_empty());
    assert!(gh.merges().is_empty());
}

#[tokio::test]
async fn a_restart_while_merging_asks_github_what_happened() {
    let merging = |hub: &Hub, sent: bool| hub.store().update_pr(1, |p| {
        p.status = Status::Merging;
        p.merge = Some(MergeTry { at: now_ms(), sha: HEAD.into(), post: 1, base: "trunk".into(), sent_at: sent.then(now_ms),
            done_at: None, commit: None, armed_at: None, checks: Default::default() });
        Ok(())
    }).unwrap();
    // The write was sent and GitHub shows it merged: merged, and the poster is told.
    let hub = fixture();
    agent(&hub, "builder-2", SessionKind::Codex, 3);
    post(&hub, 3, good()).unwrap();
    merging(&hub, true);
    let u = unfinished(&hub);
    assert_eq!((u.len(), u[0].id, u[0].merging.is_some()), (1, 1, true));
    let gh = FakeGh::new(&merged_view());
    resume_one(&hub, &gh.gh, &u[0]).await.unwrap();
    let pr = hub.store().pr(1).unwrap().unwrap();
    assert_eq!(pr.status, Status::Merged);
    assert_eq!(pr.merge.unwrap().commit.as_deref(), Some(MERGE_COMMIT));
    assert_eq!(notes(&hub, 1, NoteKind::Merged).len(), 1);
    assert!(gh.merges().is_empty(), "never merged again");
    assert!(unfinished(&hub).is_empty());

    // The restart came before the write: merged on GitHub means someone else did it.
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    merging(&hub, false);
    let gh = FakeGh::new(&merged_view());
    resume_one(&hub, &gh.gh, &unfinished(&hub)[0]).await.unwrap();
    let pr = hub.store().pr(1).unwrap().unwrap();
    assert_eq!(pr.status, Status::Closed);
    assert!(pr.outbox.is_empty());

    // Not merged: back to waiting, saying why. Cut off before the write, the poster isn't told
    // (it never heard of the click); after it, it is told the result isn't known yet.
    for sent in [false, true] {
        let hub = fixture();
        post(&hub, 3, good()).unwrap();
        merging(&hub, sent);
        let gh = FakeGh::new(CHECKS_PASSED);
        resume_one(&hub, &gh.gh, &unfinished(&hub)[0]).await.unwrap();
        let pr = hub.store().pr(1).unwrap().unwrap();
        assert_eq!(pr.status, Status::Waiting);
        let f = pr.refused.unwrap();
        assert!(f.not_told != sent && f.unknown == sent, "{f:?}");
        assert!(f.reason.contains("Muster restarted"), "{f:?}");
        assert_eq!(pr.outbox.len(), usize::from(sent));
        assert!(gh.merges().is_empty());
    }

    // A merge this backend started after the restart is never taken for the one cut off.
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    hub.store().update_pr(1, |p| { push(p, NoteKind::Stale, "muster", "s".into()); Ok(()) }).unwrap();
    let u = unfinished(&hub);
    assert_eq!(u[0].merging, None);
    merging(&hub, true);
    let gh = FakeGh::new(CHECKS_PASSED);
    resume_one(&hub, &gh.gh, &u[0]).await.unwrap();
    assert_eq!(hub.store().pr(1).unwrap().unwrap().status, Status::Merging);
}

#[tokio::test]
async fn a_restart_resends_only_what_the_previous_backend_was_delivering() {
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    hub.store().update_pr(1, |p| {
        push(p, NoteKind::Stale, "muster", "first".into());
        push(p, NoteKind::Refused, "muster", "second".into());
        p.outbox[0].delivery.status = DeliveryStatus::Delivering;
        Ok(())
    }).unwrap();
    let cards = unfinished(&hub);
    assert_eq!(cards, vec![Unfinished { id: 1, delivering: vec![0], merging: None, fresh: false }]);
    // This backend claims note 2 before the restart's work reaches the card: it isn't reset.
    hub.store().update_pr(1, |p| { p.outbox[1].delivery.status = DeliveryStatus::Delivering; Ok(()) }).unwrap();
    let gh = FakeGh::new(CHECKS_PASSED);
    resume_one(&hub, &gh.gh, &cards[0]).await.unwrap();
    let pr = hub.store().pr(1).unwrap().unwrap();
    assert_eq!(pr.outbox[1].delivery.status, DeliveryStatus::Delivering);
    assert_ne!(pr.outbox[0].delivery.status, DeliveryStatus::Delivering);
    // Two notes with the same words are still told apart.
    assert_ne!(pr.outbox[0].text.lines().last(), pr.outbox[1].text.lines().last());
}

#[tokio::test]
async fn a_stale_notice_travels_with_the_posters_own_provenance() {
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    hub.store().update_pr(1, |p| {
        p.origin = Origin::Schedule;
        p.hop = 2;
        push(p, NoteKind::Stale, "muster", "s".into());
        push(p, NoteKind::Merged, "muster", "m".into());
        Ok(())
    }).unwrap();
    let pr = hub.store().pr(1).unwrap().unwrap();
    let stale = note_prov(&pr, &pr.outbox[0]).unwrap();
    assert_eq!((stale.origin, stale.hop), (Origin::Schedule, 2));
    assert!(note_prov(&pr, &pr.outbox[1]).is_none(), "a result of the human's click is the human's own");
}

#[test]
fn a_failed_picture_copy_stores_nothing_and_keeps_the_card_it_would_replace() {
    let hub = fixture();
    let dir = temp_dir("copyfail");
    let png = dir.join("after.png");
    std::fs::write(&png, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").unwrap();
    let pics = json!([{"path": png.to_str().unwrap(), "caption": "After", "side": "after"}]);
    post(&hub, 3, with(|v| v["pictures"] = pics.clone())).unwrap();
    // Post 2's directory can't be made (a file is in its way).
    std::fs::write(hub.store().pr_dir(1).join("2"), b"x").unwrap();
    let e = post(&hub, 3, with(|v| { v["pictures"] = pics.clone(); v["head_sha"] = json!(OTHER); })).unwrap_err().to_string();
    assert!(e.contains("the card was not posted"), "{e}");
    let pr = hub.store().pr(1).unwrap().unwrap();
    assert_eq!((pr.status, pr.post, pr.head_sha.as_str()), (Status::Waiting, 1, HEAD));
    assert!(picture(&hub, 1, 1, 0).is_ok());
    // A window still showing another post is told to look again, never sent this post's picture.
    assert!(picture(&hub, 1, 2, 0).unwrap_err().to_string().contains("posted again"));
    // Withdrawn: its pictures go.
    withdraw(&hub, 3, "acme/notes-app", 15068, "not needed any more").unwrap();
    assert!(!hub.store().pr_dir(1).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn once_its_session_ended_the_posters_lead_posts_it_again() {
    let hub = fixture();
    // Session 4 (started by session 2) posts, then ends.
    post(&hub, 4, good()).unwrap();
    // (This fixture's sessions don't run, so session 4 counts as ended; a running poster is
    // covered by the named-agent case in posting_again_keeps_the_card_and_only_its_poster_can.)
    hub.store().update_pr(1, |p| { p.poster.session_id = 99; p.poster.parent_id = Some(2); Ok(()) }).unwrap();
    // Another session can't; the lead can.
    assert!(post(&hub, 3, with(|v| v["head_sha"] = json!(OTHER))).is_err());
    let out = post(&hub, 2, with(|v| v["head_sha"] = json!(OTHER))).unwrap();
    assert_eq!((out["card"].as_str(), out["replaced"].as_bool()), (Some("P1"), Some(true)));
}

#[tokio::test]
async fn a_card_waiting_for_changes_closes_when_github_closes_it() {
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    ask_changes(&hub, 1, 1, "Keep the old heading.").await.unwrap();
    let gh = FakeGh::new(CHECKS_PASSED);
    refresh_all(&hub, &gh).await;
    assert_eq!(hub.store().pr(1).unwrap().unwrap().status, Status::ChangesAsked, "still open on GitHub: it waits");
    gh.set("view.json", CLOSED.replace("15089", "15068").as_str());
    age(&hub, 1);
    refresh_all(&hub, &gh).await;
    assert_eq!(hub.store().pr(1).unwrap().unwrap().status, Status::Closed);
}

#[tokio::test]
async fn a_slow_read_never_overwrites_a_newer_one() {
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    let old = read(CHECKS_PASSED);
    let mut newer = read(&view_with(|v| v["headRefOid"] = json!(OTHER)));
    newer.at = 10;
    let gh = FakeGh::new(CHECKS_PASSED);
    apply_read(&hub, &gh.gh, 1, 1, Ok(newer), None).await.unwrap();
    assert_eq!(hub.store().pr(1).unwrap().unwrap().status, Status::Stale);
    // Started earlier (at 1), arrives later: dropped.
    apply_read(&hub, &gh.gh, 1, 1, Ok(old), None).await.unwrap();
    assert_eq!(hub.store().pr(1).unwrap().unwrap().status, Status::Stale);
}

#[test]
fn direction_controls_never_reach_the_card() {
    let c = checked(with(|v| v["summary"] = json!("The tests \u{202e}deliaf\u{202c} all passed on every page."))).unwrap();
    assert!(!c.summary.contains('\u{202e}') && !c.summary.contains('\u{202c}'), "{:?}", c.summary);
}

#[tokio::test]
async fn a_write_github_refused_never_takes_credit_for_a_later_merge() {
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    let gh = FakeGh::new(CHECKS_PASSED);
    first_read(&hub, &gh, 1).await;
    gh.set("merge.exit", "1");
    gh.set("merge.err", "X Pull request acme/notes-app#15068 is not mergeable: the base branch policy prohibits the merge.");
    assert_eq!(click(&hub, &gh, 1, HEAD).await.unwrap()["refused"]["reason"], "GitHub refused the merge");
    gh.set("view.json", &merged_view());
    age(&hub, 1);
    let v = refresh(&hub, gh.gh.clone(), Some(1), Refresh::Forced).await.unwrap();
    assert_eq!(v["status"], "closed", "{v}");
    assert!(notes(&hub, 1, NoteKind::Merged).is_empty());
}

#[tokio::test]
async fn asking_for_changes_or_not_now_is_for_the_post_the_human_saw() {
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    post(&hub, 3, with(|v| v["head_sha"] = json!(OTHER))).unwrap();
    assert!(ask_changes(&hub, 1, 1, "Keep the old heading.").await.unwrap_err().to_string().contains("posted again"));
    assert!(later(&hub, 1, 1, true).unwrap_err().to_string().contains("posted again"));
    assert_eq!(later(&hub, 1, 2, true).unwrap()["post"], 2);
}

#[tokio::test]
async fn a_stale_notice_never_goes_on_to_the_lead_of_an_ended_poster() {
    let hub = fixture();
    // Session 4 (started by 2) posts; this fixture's sessions don't run, so its words would go to 2.
    post(&hub, 4, good()).unwrap();
    let gh = FakeGh::new(&view_with(|v| v["headRefOid"] = json!(OTHER)));
    refresh(&hub, gh.gh.clone(), Some(1), Refresh::Forced).await.unwrap();
    let n = notes(&hub, 1, NoteKind::Stale);
    assert_eq!(n[0].delivery.status, DeliveryStatus::Undelivered, "{:?}", n[0].delivery);
    // Its recipient and provenance were fixed when it was written.
    assert_eq!(n[0].to.as_ref().unwrap().session_id, 4);
}

#[test]
fn a_reply_without_a_field_the_rules_need_or_with_a_disguised_base_fails() {
    let without = read_view(&serde_json::from_str::<Value>(&view_with(|v| { v.as_object_mut().unwrap().remove("autoMergeRequest"); })).unwrap(), 1);
    assert_eq!(verdict(&without, HEAD).state, Mark::Fail);
    let bidi = read_view(&serde_json::from_str::<Value>(&view_with(|v| v["baseRefName"] = json!("ma\u{202e}in"))).unwrap(), 1);
    assert!(bidi.incomplete);
    assert_eq!(verdict(&bidi, HEAD).state, Mark::Fail);
    // A plain name with other characters git allows is kept exactly.
    assert_eq!(read_view(&serde_json::from_str::<Value>(&view_with(|v| v["baseRefName"] = json!("release+2026"))).unwrap(), 1).base,
        "release+2026");
}

/// Make `a` (a Claude agent on session `sid`) rest asleep in conversation "conv-old", cold (its
/// last turn 3 h ago) and large (216k by its status line). A fresh start forgets the
/// conversation and reports done (`Registry::fake_fresh_start`: no terminal host here).
fn cold_and_large(hub: &Arc<Hub>, a: &Agent, sid: SessionId) {
    const HOUR: i64 = 3_600_000;
    hub.agents().fake_fresh_start.store(true, std::sync::atomic::Ordering::Relaxed);
    hub.agents().update(hub.store(), a.id, |b| b.resume_id = Some("conv-old".into())).unwrap();
    let now = now_ms();
    hub.agents().set_asleep(hub.store(), a.id, Some(now - 3 * HOUR), None).unwrap();
    hub.agents().note_context(a.id, "conv-old", 216_003, 1, 1.0).unwrap();
    hub.edit_session_for_test(sid, |i| {
        i.state = AgentState::Exited;
        i.last_turn_at = Some(now - 3 * HOUR);
        i.cache_cold_at = Some(now - 2 * HOUR);
    });
}

/// The first note of `kind` on card 1, once its delivery has ended.
async fn delivered(hub: &Hub, kind: NoteKind) -> Note {
    for _ in 0..500 {
        if let Some(n) = notes(hub, 1, kind).into_iter().next()
            && !matches!(n.delivery.status, DeliveryStatus::Pending | DeliveryStatus::Delivering)
        {
            return n;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the note was never delivered");
}

#[tokio::test]
async fn what_a_click_sends_back_starts_a_cold_large_poster_in_a_new_conversation() {
    let hub = fixture();
    let a = agent(&hub, "builder-2", SessionKind::Claude, 2);
    post(&hub, 2, good()).unwrap();
    cold_and_large(&hub, &a, 2);
    ask_changes(&hub, 1, 1, "Keep the old heading on the 404 page.").await.unwrap();
    let n = delivered(&hub, NoteKind::ChangesAsked).await;
    let f = n.delivery.fresh.clone().expect("a new conversation");
    assert!(f.why.starts_with("the old one was cold and large, about 216k tokens and idle 3 h"), "{}", f.why);
    assert_eq!(f.replaces.as_deref(), Some("conv-old"));
    // Started the way Start fresh starts it: the old conversation is forgotten.
    assert_eq!(hub.agents().by_id(a.id).unwrap().resume_id, None);
    assert_eq!(n.delivery.to.as_deref(), Some("builder-2"));
}

#[tokio::test]
async fn a_stale_notice_no_click_sent_keeps_a_cold_large_conversation() {
    let hub = fixture();
    let a = agent(&hub, "builder-2", SessionKind::Claude, 2);
    post(&hub, 2, good()).unwrap();
    cold_and_large(&hub, &a, 2);
    let gh = FakeGh::new(&view_with(|v| v["headRefOid"] = json!(OTHER)));
    for _ in 0..3 {
        refresh_all(&hub, &gh).await;
        age(&hub, 1);
    }
    let n = delivered(&hub, NoteKind::Stale).await;
    assert_eq!(n.delivery.fresh, None);
    assert_eq!(hub.agents().by_id(a.id).unwrap().resume_id.as_deref(), Some("conv-old"));
}

#[tokio::test]
async fn a_restart_resumes_the_result_that_started_a_new_conversation_first() {
    let hub = fixture();
    agent(&hub, "builder-2", SessionKind::Claude, 2);
    agent(&hub, "builder-3", SessionKind::Codex, 3);
    post(&hub, 2, good()).unwrap();
    post(&hub, 3, with(|v| v["number"] = json!(15069))).unwrap();
    for id in [1, 2] {
        hub.store().update_pr(id, |p| {
            push(p, NoteKind::ChangesAsked, "human", "Changes asked".into());
            p.outbox[0].delivery.claim(now_ms());
            if id == 2 {
                p.outbox[0].delivery.fresh = Some(crate::relay::Fresh { why: "the old one was cold and large".into(),
                    replaces: Some("conv-old".into()), run: None, kept: None });
            }
            Ok(())
        }).unwrap();
    }
    let (first, rest) = started_first(unfinished(&hub));
    assert_eq!(first.iter().map(|u| u.id).collect::<Vec<_>>(), [2]);
    assert_eq!(rest.iter().map(|u| u.id).collect::<Vec<_>>(), [1]);
}

#[tokio::test]
async fn new_commits_make_the_card_stale_and_the_poster_is_told_once() {
    let hub = fixture();
    agent(&hub, "builder-2", SessionKind::Codex, 3);
    post(&hub, 3, good()).unwrap();
    let gh = FakeGh::new(&view_with(|v| v["headRefOid"] = json!(OTHER)));
    for _ in 0..3 {
        refresh_all(&hub, &gh).await;
        age(&hub, 1);
    }
    let pr = hub.store().pr(1).unwrap().unwrap();
    assert_eq!(pr.status, Status::Stale);
    let n = notes(&hub, 1, NoteKind::Stale);
    assert_eq!(n.len(), 1, "told once");
    assert!(n[0].text.contains("Changed since you posted it") && n[0].text.contains("1111111"), "{}", n[0].text);
    // A stale card can't be merged.
    assert!(merge(&hub, gh.gh.clone(), 1, HEAD, "trunk", 1).unwrap_err().to_string().contains("new commits"));
    // The head goes back (a force-push undone): waiting again, no second message.
    gh.set("view.json", CHECKS_PASSED);
    refresh(&hub, gh.gh.clone(), Some(1), Refresh::Forced).await.unwrap();
    assert_eq!(hub.store().pr(1).unwrap().unwrap().status, Status::Waiting);
    assert_eq!(notes(&hub, 1, NoteKind::Stale).len(), 1);
    // Without force, a fresh read isn't repeated.
    let before = gh.calls().len();
    refresh_all(&hub, &gh).await;
    assert_eq!(gh.calls().len(), before);
}

#[tokio::test]
async fn a_read_of_an_earlier_post_or_a_closed_pr_is_handled() {
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    // A read that started before the card was posted again is dropped.
    post(&hub, 3, with(|v| v["head_sha"] = json!(OTHER))).unwrap();
    let gh = FakeGh::new(&merged_view().replace(HEAD, OTHER));
    apply_read(&hub, &gh.gh, 1, 1, Ok(read(CHECKS_PASSED)), None).await.unwrap();
    let pr = hub.store().pr(1).unwrap().unwrap();
    assert!(pr.github.is_none() && pr.status == Status::Waiting, "{pr:?}");
    // Merged on GitHub by something else (no click on this card): closed, not merged.
    let v = refresh(&hub, gh.gh.clone(), Some(1), Refresh::Forced).await.unwrap();
    assert_eq!(v["status"], "closed", "{v}");
    assert_eq!(v["closed"]["reason"], "merged on GitHub, not from this card");
    // A failed read is kept beside the last good one.
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    let gh = FakeGh::new(CHECKS_PASSED);
    gh.set("view.err", NOT_FOUND);
    let v = refresh(&hub, gh.gh.clone(), Some(1), Refresh::Forced).await.unwrap();
    assert!(v["read_error"]["text"].as_str().unwrap().contains("Could not resolve to a PullRequest"), "{v}");
    assert_eq!(v["status"], "waiting");
}

#[tokio::test]
async fn asking_for_changes_and_not_now() {
    let hub = fixture();
    agent(&hub, "builder-2", SessionKind::Codex, 3);
    post(&hub, 3, good()).unwrap();
    let v = later(&hub, 1, 1, true).unwrap();
    assert!(v["later"].as_i64().is_some());
    assert!(later(&hub, 1, 1, false).unwrap().get("later").is_none());
    assert!(ask_changes(&hub, 1, 1, "  ").await.is_err());
    let v = ask_changes(&hub, 1, 1, "Keep the old heading on the 404 page.").await.unwrap();
    assert_eq!(v["status"], "changes_asked");
    let n = notes(&hub, 1, NoteKind::ChangesAsked);
    assert_eq!(n[0].from, "human");
    assert!(n[0].text.starts_with("Changes asked on acme/notes-app #15068")
        && n[0].text.contains("\"Keep the old heading on the 404 page.\""), "{}", n[0].text);
    // Out of the list until it is posted again; then it comes back as the same card.
    assert!(list(&hub).unwrap()["prs"].as_array().unwrap().is_empty());
    let gh = FakeGh::new(CHECKS_PASSED);
    assert!(merge(&hub, gh.gh.clone(), 1, HEAD, "trunk", 1).unwrap_err().to_string().contains("asked for changes"));
    let out = post(&hub, 3, good()).unwrap();
    assert_eq!(out["card"], "P1");
    assert_eq!(hub.store().pr(1).unwrap().unwrap().status, Status::Waiting);
}

#[tokio::test]
async fn nothing_but_a_click_in_the_window_merges_a_card() {
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    let local = crate::devices::Principal::Local;
    for method in ["pr.merge", "pr.merge_when_ready", "pr.cancel_merge_when_ready", "pr.ask_changes", "pr.later"] {
        let Err(e) = crate::rpc::dispatch(&hub, &local, method, json!({"id": 1, "sha": HEAD})).await else { panic!("{method}") };
        assert_eq!(e.0, MERGE_BY_CLICK, "{method}");
        let Err(e) = crate::rpc::dispatch_via(&hub, &local, method, json!({"id": 1, "sha": HEAD}), crate::rpc::Via::Window).await
        else { panic!("{method}") };
        assert_eq!(e.0, MERGE_BY_CLICK, "{method} through dispatch, even marked as the window");
    }
    assert_eq!(hub.store().pr(1).unwrap().unwrap().status, Status::Waiting);
    // Reads work from the human's own client.
    let Ok(v) = crate::rpc::dispatch(&hub, &local, "pr.list", json!({})).await else { panic!("pr.list") };
    assert_eq!(v["prs"].as_array().unwrap().len(), 1);
}

#[test]
fn cards_and_their_messages_survive_a_restart() {
    let dir = temp_dir("restart");
    let db = dir.join("muster.db");
    let hub = fixture_on(crate::store::Store::open(&db).unwrap());
    post(&hub, 3, good()).unwrap();
    hub.store().update_pr(1, |p| { push(p, NoteKind::Stale, "muster", "words".into()); Ok(()) }).unwrap();
    drop(hub);
    let store = crate::store::Store::open(&db).unwrap();
    let pr = store.pr(1).unwrap().unwrap();
    assert_eq!((pr.repo.as_str(), pr.outbox.len()), ("acme/notes-app", 1));
    assert_eq!(pr.outbox[0].delivery.status, DeliveryStatus::Pending);
    assert_eq!(store.unfinished_prs().unwrap(), vec![1]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A PNG's first 33 bytes: the signature and the IHDR chunk (`width` x `height`), all that
/// `post_pr` reads of it.
fn png_of(width: u32, height: u32) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    b.extend(width.to_be_bytes());
    b.extend(height.to_be_bytes());
    b.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
    b
}

#[test]
fn a_full_page_phone_picture_is_left_out_and_its_poster_told() {
    let hub = fixture();
    agent(&hub, "builder-2", SessionKind::Codex, 3);
    let dir = temp_dir("tall");
    let file = |name: &str, w: u32, h: u32| {
        let f = dir.join(name);
        std::fs::write(&f, png_of(w, h)).unwrap();
        f.to_str().unwrap().to_string()
    };
    let (desktop, page, phone, wide) =
        (file("desktop.png", 1600, 1000), file("page.png", 390, 8000), file("phone.png", 390, 844), file("wide.png", 2400, 600));
    let pics = json!([
        {"path": desktop, "caption": "Sign-up page on a laptop", "side": "before"},
        {"path": page, "caption": "Sign-up page on a phone", "side": "after"},
        {"path": phone, "caption": "One phone screen", "side": "before"},
        {"path": wide, "caption": "The wide banner", "side": "after"},
    ]);
    let out = post(&hub, 3, with(|v| v["pictures"] = pics)).unwrap();
    // The card is posted with the rest, and the poster is told which picture stayed out and why.
    assert_eq!(out["card"].as_str(), Some("P1"), "{out}");
    let left = out["left_out"].as_array().unwrap_or_else(|| panic!("no left_out in {out}"));
    assert_eq!(left.len(), 1, "{out}");
    let said = left[0].as_str().unwrap();
    assert!(said.contains(&page) && said.contains("390 × 8000") && said.contains("too tall") && said.contains("crop"), "{said}");
    assert!(out["note"].as_str().unwrap().contains("left out"), "{out}");
    // Its place is kept, so the pairs stay as posted (before 1 with after 1, before 2 with after 2),
    // but Muster keeps no copy of it and never sends it to the window.
    let v = get(&hub, 1).unwrap();
    let stored = v["pictures"].as_array().unwrap();
    assert_eq!(stored.len(), 4, "{v}");
    assert_eq!(stored[1]["too_tall"], json!({"width": 390, "height": 8000}), "{v}");
    assert!(stored.iter().enumerate().all(|(i, x)| (i == 1) == x.get("too_tall").is_some()), "{v}");
    assert!(!hub.store().pr_dir(1).join("1/1.png").exists());
    let tall = picture(&hub, 1, 1, 1).unwrap();
    assert!(tall.get("src").is_none(), "{tall}");
    assert_eq!(tall["too_tall"], json!({"width": 390, "height": 8000}), "{tall}");
    // A laptop picture, one phone screen and a wide picture are shown as before.
    for i in [0, 2, 3] {
        assert!(picture(&hub, 1, 1, i).unwrap()["src"].as_str().unwrap().starts_with("data:image/png;base64,"), "picture {i}");
    }
    // A card stored before this rule, with a tall picture in Muster's copy, never sends it either.
    std::fs::write(hub.store().pr_dir(1).join("1/0.png"), png_of(390, 8000)).unwrap();
    let old = picture(&hub, 1, 1, 0).unwrap();
    assert!(old.get("src").is_none() && old["too_tall"] == json!({"width": 390, "height": 8000}), "{old}");
    // A full-page screenshot over 8 MiB is refused, and the problem says what to post instead.
    let mut big = png_of(1170, 24000);
    big.resize(9 << 20, 0);
    let huge = dir.join("huge.png");
    std::fs::write(&huge, big).unwrap();
    let e = checked(with(|v| v["pictures"] = json!([{"path": huge.to_str().unwrap(), "caption": "Whole page", "side": "after"}])))
        .unwrap_err();
    assert!(e.iter().any(|x| x.contains("larger than 8 MiB") && x.contains("crop of one screen")), "{e:?}");
    // Only for that error: a missing file whose name says "larger than" gets no hint.
    let gone = dir.join("image is larger than yesterday.png");
    let e = checked(with(|v| v["pictures"] = json!([{"path": gone.to_str().unwrap(), "caption": "Gone", "side": "after"}]))).unwrap_err();
    assert!(e.iter().any(|x| x.contains("not found")) && !e.iter().any(|x| x.contains("post a crop of one screen")), "{e:?}");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(hub.store().prs_root());
}

// ----- human-origin lead merges -----

fn lead_args() -> Value {
    json!({"repo":"acme/notes-app", "number":15068, "head_sha":HEAD, "base":"trunk", "reason":"Refresh the test runner."})
}

fn install_lead(hub: &Hub) -> Agent {
    use crate::terminal::testing::{live, serving_host};
    let (service, path, _) = serving_host("pr-lead");
    for id in [2, 3, 4] {
        hub.install_terminal_for_test(id, live(&service, id, 1, &path));
        hub.edit_session_for_test(id, |s| s.state = AgentState::Working);
    }
    let a = agent(hub, "maintainer", SessionKind::Claude, 2);
    hub.agents().update(hub.store(), a.id, |a| { a.lead = true; a.merge_pr = true; }).unwrap();
    hub.agents().by_id(a.id).unwrap()
}

async fn blocked(hub: &Arc<Hub>, gh: &FakeGh, caller: SessionId, args: Value, why: &str) {
    let v = lead_merge(hub, gh.gh.clone(), caller, args).await.unwrap();
    assert_eq!(v["status"], "refused", "{v}");
    assert!(v["detail"].as_str().unwrap().contains(why), "{why}: {v}");
    assert!(!v["detail"].as_str().unwrap().contains("post the card again"), "{v}");
    assert!(!v["detail"].as_str().unwrap().contains("Check again"), "{v}");
    let row = &hub.store().lead_pr_merges(None).unwrap()[0];
    assert_eq!(row["audit_id"], v["audit_id"]);
    assert_eq!(row["status"], "refused");
    assert_eq!(row["session_id"], caller);
}

#[tokio::test]
async fn lead_merge_requires_its_own_live_named_session_and_matching_kind() {
    let hub = fixture();
    let gh = FakeGh::new(CHECKS_PASSED);
    let a = install_lead(&hub);
    blocked(&hub, &gh, 3, lead_args(), "named Lead").await;
    agent(&hub, "builder", SessionKind::Codex, 3);
    blocked(&hub, &gh, 3, lead_args(), "human-designated").await;
    blocked(&hub, &gh, 4, lead_args(), "named Lead").await;
    hub.edit_session_for_test(2, |s| s.subagents = 1);
    blocked(&hub, &gh, 2, lead_args(), "subagents").await;
    hub.edit_session_for_test(2, |s| s.subagents = 0);
    hub.edit_background(2, 1, |bg| {
        bg.after_hook(Some(1), "PreToolUse", &json!({"tool_name":"Agent","tool_input":{"run_in_background":true}}));
    });
    blocked(&hub, &gh, 2, lead_args(), "subagents").await;
    hub.edit_background(2, 1, |bg| bg.tasks.clear());
    hub.agents().update(hub.store(), a.id, |a| a.kind = SessionKind::Codex).unwrap();
    blocked(&hub, &gh, 2, lead_args(), "kind switch").await;
    hub.edit_session_for_test(2, |s| s.state = AgentState::Exited);
    blocked(&hub, &gh, 2, lead_args(), "live session").await;
    hub.agents().link_session(hub.store(), a.id, Some(4)).unwrap();
    blocked(&hub, &gh, 4, lead_args(), "spawned").await;
    assert!(gh.calls().is_empty());
}

#[tokio::test]
async fn lead_merge_mcp_reports_refusals_as_errors_and_audits_the_rate_limit() {
    let hub = fixture();
    install_lead(&hub);
    let st = crate::mcp::McpState::new(crate::mcp::backend::HubBackend(hub.clone()));
    for origin in [Origin::Schedule, Origin::Lead, Origin::Webhook, Origin::Addon(crate::addon::Identity::parse("addon:demo").unwrap())] {
        hub.agents().set_prov(2, Some(agents::Prov { origin, hop: 1, msg_id: None })).unwrap();
        let out = crate::mcp::tools::call_tool(&st, 2, "merge_pr", &lead_args()).await.unwrap();
        assert!(out.is_error, "{}", out.text);
        let v: Value = serde_json::from_str(&out.text).unwrap();
        assert_eq!(v["status"], "refused");
        assert!(v["detail"].as_str().unwrap().contains(origin.as_str()), "{v}");
    }
    hub.agents().set_prov(2, None).unwrap();
    for args in [json!([]), Value::Null, json!({})] {
        let out = crate::mcp::tools::call_tool(&st, 2, "merge_pr", &args).await.unwrap();
        assert!(out.is_error);
    }
    let rows = hub.store().lead_pr_merges(None).unwrap();
    assert_eq!(rows.len(), 7);
    assert!(rows[0]["detail"].as_str().unwrap().contains("rate limit"));
    assert!(rows.iter().all(|r| r["status"] == "refused"));
}

#[tokio::test]
async fn lead_merge_validates_the_complete_target_and_reason() {
    for (key, value) in [
        ("repo", json!("missing-owner")), ("number", json!(0)), ("number", json!(9007199254740993u64)),
        ("number", json!(1.5)), ("head_sha", json!(HEAD.to_uppercase())), ("head_sha", json!("abc")),
        ("base", json!(" main")), ("base", json!("a\nb")), ("base", json!("")), ("reason", json!(" ")),
        ("reason", json!("x".repeat(241))), ("reason", json!(null)), ("admin", json!(true)),
    ] {
        let hub = fixture();
        install_lead(&hub);
        let gh = FakeGh::new(CHECKS_PASSED);
        let mut args = lead_args();
        args[key] = value;
        blocked(&hub, &gh, 2, args, if key == "admin" { "accepts only" } else { key }).await;
        assert!(gh.calls().is_empty());
    }
}

#[tokio::test]
async fn lead_merge_respects_every_open_card_and_prior_merges_across_repo_case() {
    for status in OPEN_STATUSES.into_iter().chain([Status::Merged, Status::Rejected, Status::Withdrawn]) {
        let hub = fixture();
        install_lead(&hub);
        let gh = FakeGh::new(CHECKS_PASSED);
        gh.set("merged.json", &merged_view());
        post(&hub, 3, good()).unwrap();
        hub.store().update_pr(1, |p| { p.status = status; Ok(()) }).unwrap();
        let mut args = lead_args();
        args["repo"] = json!(" Acme/Notes-App ");
        if matches!(status, Status::Rejected | Status::Withdrawn) {
            let v = lead_merge(&hub, gh.gh.clone(), 2, args).await.unwrap();
            assert_eq!(v["status"], "merged", "{v}");
            assert_eq!(gh.merges().len(), 1);
        } else {
            blocked(&hub, &gh, 2, args, "P1").await;
            assert!(hub.store().lead_pr_merges(None).unwrap()[0]["detail"].as_str().unwrap().contains(status.as_str()));
            assert!(gh.calls().is_empty());
        }
        assert_eq!(hub.store().pr(1).unwrap().unwrap().status, status);
    }
}

#[tokio::test]
async fn lead_merge_checks_live_github_before_the_write() {
    for (field, value, why) in [
        ("isDraft", json!(true), "draft"), ("state", json!("CLOSED"), "closed"),
        ("headRefOid", json!(OTHER), "new commits"), ("baseRefName", json!("main"), "base branch"),
        ("mergeable", json!("CONFLICTING"), "conflicts"), ("mergeable", Value::Null, "lacked"),
        ("autoMergeRequest", json!({}), "auto-merge"),
        ("statusCheckRollup", serde_json::from_str::<Value>(STATUS_FAILED).unwrap()["statusCheckRollup"].clone(), "failed"),
        ("statusCheckRollup", serde_json::from_str::<Value>(CHECK_RUNNING).unwrap()["statusCheckRollup"].clone(), "still running"),
        ("url", json!("https://github.com/acme/demo-app/pull/15068"), "another name"),
        ("queue", json!(true), "merge queue"), ("queued", json!(true), "merge queue"), ("unread", json!(true), "couldn't check"),
    ] {
        let hub = fixture();
        install_lead(&hub);
        let gh = FakeGh::new(&view_with(|v| v[field] = value));
        match field {
            "queue" => gh.set("queue.json", QUEUE_ON),
            "queued" => gh.set("queue.json", &QUEUE_NONE.replace("\"isInMergeQueue\":false", "\"isInMergeQueue\":true")),
            "unread" => gh.set("queue.err", "unavailable"),
            _ => {}
        }
        blocked(&hub, &gh, 2, lead_args(), why).await;
        assert!(gh.merges().is_empty());
    }
}

#[tokio::test]
async fn lead_merge_serializes_posts_and_duplicates_and_survives_client_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("pr.db");
    let hub = fixture_on(crate::store::Store::open(&db).unwrap());
    let a = install_lead(&hub);
    hub.agents().set_prov(2, Some(agents::Prov { origin: Origin::Human, hop: 1, msg_id: None })).unwrap();
    let gh = FakeGh::new(CHECKS_PASSED);
    gh.set("merge.sleep", "0.5");
    gh.set("merged.json", &merged_view());
    // Card-writer sent this pull request's card back to another session.
    post(&hub, 3, good()).unwrap();
    let returned = hub.store().pr(1).unwrap().unwrap();
    tool(&hub, 3, "withdraw_pr", json!({"repo": "acme/notes-app", "number": 15068, "reason": "Not ready"})).unwrap();
    crate::blocked::card_bounced(&hub, crate::blocked::Posted::pr(&returned), "MISSING: Who notices?", now_ms());
    let open = || hub.store().blocked_events(None, true, 9).unwrap().len();
    assert_eq!(open(), 1);
    let (h, g) = (hub.clone(), gh.gh.clone());
    let first = tokio::spawn(async move { lead_merge(&h, g, 2, lead_args()).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while gh.merges().is_empty() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.unwrap();
    first.abort();
    assert_eq!(open(), 1, "GitHub hasn't confirmed it");
    let mut args = lead_args();
    args["repo"] = json!("ACME/notes-app");
    blocked(&hub, &gh, 2, args, "already in progress").await;
    assert!(post(&hub, 3, good()).unwrap_err().to_string().contains("already in progress"));
    tokio::time::timeout(Duration::from_secs(5), async {
        while hub.store().lead_pr_merges(None).unwrap()[1]["status"] == "unknown" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(gh.merges(), vec![merge_args("acme/notes-app", 15068, HEAD).join(" ")]);
    assert_eq!(open(), 0, "settled though nobody waited for the answer");
    drop(hub);
    let hub = fixture_on(crate::store::Store::open(&db).unwrap());
    let local = crate::devices::Principal::Local;
    assert!(crate::rpc::dispatch(&hub, &crate::devices::Principal::Device { id: 1 }, "pr.merges", json!({})).await.is_err());
    let Ok(v) = crate::rpc::dispatch(&hub, &local, "pr.merges", json!({"before":2})).await else { panic!("pr.merges") };
    let row = &v["merges"][0];
    assert_eq!(row["status"], "merged", "{v}");
    assert_eq!(row["agent_id"], a.id);
    assert_eq!(row["agent_name"], "maintainer");
    assert_eq!(row["merge_commit"], MERGE_COMMIT);
    assert_eq!(row["reason"], lead_args()["reason"]);
    assert_eq!(row["audit_id"], 1);
}

#[tokio::test]
async fn lead_merge_verifies_the_head_after_writing_and_audits_unknown_results() {
    for timeout in [true, false] {
        let hub = fixture();
        install_lead(&hub);
        let mut gh = FakeGh::new(CHECKS_PASSED);
        if timeout {
            gh.set("merge.sleep", "5");
            Arc::make_mut(&mut gh.gh).merge_timeout = Duration::from_millis(300);
        } else {
            gh.set("merged.json", &merged_view().replace(HEAD, OTHER));
        }
        let v = lead_merge(&hub, gh.gh.clone(), 2, lead_args()).await.unwrap();
        assert_eq!(v["status"], "unknown", "{v}");
        assert_eq!(v["merge_commit"], Value::Null);
        assert_eq!(hub.store().lead_pr_merges(None).unwrap()[0]["status"], "unknown");
        assert_eq!(gh.merges().len(), 1);
        assert_eq!(gh.calls().iter().filter(|c| c.starts_with("pr view")).count(), 4);
    }
}

#[tokio::test]
async fn lead_merge_rechecks_provenance_after_the_queue_read() {
    for (change, why) in [("origin", "human-origin"), ("revoke", "grant"), ("stop", "active working"),
        ("prompt", "turn changed"), ("handoff", "turn changed"), ("restart", "restarted")] {
        let hub = fixture();
        let a = install_lead(&hub);
        hub.register_hook_for_test("lead-hook", 2);
        let gh = FakeGh::new(CHECKS_PASSED);
        gh.set("queue.hold", "");
        let (h, g) = (hub.clone(), gh.gh.clone());
        let call = tokio::spawn(async move { lead_merge(&h, g, 2, lead_args()).await });
        tokio::time::timeout(Duration::from_secs(5), async {
            while !gh.calls().iter().any(|c| c.starts_with("api ")) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        match change {
            "origin" => hub.agents().set_prov(2, Some(agents::Prov { origin: Origin::Lead, hop: 1, msg_id: None })).unwrap(),
            "revoke" => hub.agents().update(hub.store(), a.id, |a| a.merge_pr = false).unwrap(),
            "stop" => hub.handle_hook("lead-hook", "Stop", json!({})).unwrap(),
            "prompt" => hub.handle_hook("lead-hook", "UserPromptSubmit", json!({"prompt":"next task"})).unwrap(),
            "handoff" => hub.agents().set_self_handoff_at(hub.store(), a.id, now_ms()).unwrap(),
            "restart" => hub.set_generation_for_test(2, 2),
            _ => unreachable!(),
        }
        std::fs::remove_file(gh.dir.join("queue.hold")).unwrap();
        let result = call.await.unwrap().unwrap();
        assert_eq!(result["status"], "refused", "{result}");
        assert!(result["detail"].as_str().unwrap().contains(why), "{change}: {result}");
        assert!(gh.merges().is_empty());
    }
}

#[tokio::test]
async fn lead_merge_checks_the_mcp_peer_and_reports_the_exact_commit() {
    use crate::mcp::PEER;
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let client = std::net::TcpStream::connect(server.local_addr().unwrap()).unwrap();
    let (_socket, peer) = server.accept().unwrap();
    let hub = fixture_at(crate::store::Store::open_memory().unwrap(), server.local_addr().unwrap().port());
    install_lead(&hub);
    hub.set_pid_for_test(2, Some(std::process::id()));
    let gh = FakeGh::new(CHECKS_PASSED);
    gh.set("merged.json", &merged_view());
    PEER.scope(None, blocked(&hub, &gh, 2, lead_args(), "which program")).await;
    // A different session root shares this process's cgroup but does not own its socket.
    let mut sibling = std::process::Command::new("sleep").arg("30").spawn().unwrap();
    assert_eq!(crate::server::cgroup_of(sibling.id()), crate::server::cgroup_of(std::process::id()));
    hub.set_pid_for_test(2, Some(sibling.id()));
    for _ in 0..6 {
        PEER.scope(Some(peer), blocked(&hub, &gh, 2, lead_args(), "own session")).await;
    }
    sibling.kill().unwrap();
    sibling.wait().unwrap();
    assert!(hub.store().lead_pr_merges(None).unwrap().iter().all(|v| v["verified"] == false));
    hub.set_pid_for_test(2, Some(std::process::id()));
    assert!(gh.calls().is_empty());
    let v = PEER.scope(Some(peer), lead_merge(&hub, gh.gh.clone(), 2, lead_args())).await.unwrap();
    assert_eq!(v["status"], "merged", "{v}");
    assert_eq!(v["merge_commit"], MERGE_COMMIT);
    assert_eq!(v["head_sha"], HEAD);
    assert_eq!(v["audit_id"], 8);
    drop(client);
}

#[tokio::test]
async fn lead_merge_needs_explicit_permission_and_active_main_work() {
    let hub = fixture();
    let a = install_lead(&hub);
    let gh = FakeGh::new(CHECKS_PASSED);
    hub.agents().update(hub.store(), a.id, |a| a.merge_pr = false).unwrap();
    blocked(&hub, &gh, 2, lead_args(), "grant").await;
    hub.agents().update(hub.store(), a.id, |a| a.merge_pr = true).unwrap();
    hub.edit_session_for_test(2, |s| s.delegated_by = Some(a.id));
    blocked(&hub, &gh, 2, lead_args(), "spawned").await;
    hub.edit_session_for_test(2, |s| { s.delegated_by = None; s.state = AgentState::Idle; });
    blocked(&hub, &gh, 2, lead_args(), "active working").await;
    hub.edit_session_for_test(2, |s| { s.state = AgentState::Working; s.background = 1; });
    blocked(&hub, &gh, 2, lead_args(), "background").await;
    assert!(gh.calls().is_empty());
}

#[tokio::test]
async fn lead_merge_unattended_keys_cannot_start_an_unattributed_turn_on_any_cli() {
    for kind in [SessionKind::Claude, SessionKind::Codex, SessionKind::Antigravity] {
        let hub = fixture();
        let a = install_lead(&hub);
        crate::agy_switch::set(&hub, true, true).unwrap();
        hub.agents().update(hub.store(), a.id, |a| a.kind = kind).unwrap();
        hub.edit_session_for_test(2, |s| { s.kind = kind; s.state = AgentState::Idle; });
        let st = crate::mcp::McpState::new(crate::mcp::backend::HubBackend(hub.clone()));
        for (sender, why) in [(None, "require owner input"), (Some(4), "cannot verify the sender")] {
            let err = crate::rpc::dispatch(&hub, &crate::devices::Principal::Local, "session.input",
                json!({"id":2,"from_session":sender,"data":"merge\r"})).await.unwrap_err();
            assert!(err.0.contains(why), "{}", err.0);
        }
        for origin in [Origin::Schedule, Origin::Lead, Origin::Webhook, Origin::Addon(crate::addon::Identity::parse("addon:demo").unwrap())] {
            hub.agents().set_prov(3, Some(agents::Prov { origin, hop: 1, msg_id: None })).unwrap();
            let r = crate::rpc::dispatch(&hub, &crate::devices::Principal::Local, "session.input",
                json!({"id":2,"from_session":3,"data":"merge\r"})).await;
            let Err(e) = r else { panic!("raw input reached {kind:?}") };
            assert!(e.0.contains(&format!("origin={}", origin.as_str())), "{}", e.0);
            assert!(hub.agents().prov(2).is_none());
            let out = crate::mcp::tools::call_tool(&st, 2, "merge_pr", &lead_args()).await.unwrap();
            assert!(out.is_error && out.text.contains("active working"), "{}", out.text);
        }
    }
}

#[tokio::test]
async fn lead_merge_change_requests_survive_reposting_withdrawal_and_restart() {
    for repost in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cards.db");
        {
            let hub = fixture_on(crate::store::Store::open(&path).unwrap());
            post(&hub, 3, good()).unwrap();
            ask_changes(&hub, 1, 1, "Fix the test runner.").await.unwrap();
            if repost { post(&hub, 3, with(|v| v["head_sha"] = json!(OTHER))).unwrap(); }
            withdraw(&hub, 3, "Acme/Notes-App", 15068, "Reworking this change").unwrap();
        }
        let hub = fixture_on(crate::store::Store::open(&path).unwrap());
        install_lead(&hub);
        let gh = FakeGh::new(&CHECKS_PASSED.replace(HEAD, OTHER));
        gh.set("queue.json", &QUEUE_NONE.replace(HEAD, OTHER));
        gh.set("merged.json", &merged_view().replace(HEAD, OTHER));
        blocked(&hub, &gh, 2, lead_args(), "asked for changes").await;
        assert!(gh.calls().is_empty());
        let mut args = lead_args();
        args["head_sha"] = json!(OTHER);
        let v = lead_merge(&hub, gh.gh.clone(), 2, args).await.unwrap();
        assert_eq!(v["status"], "merged", "{v}");
    }
}

#[tokio::test]
async fn lead_merge_queue_rechecks_the_exact_target_and_open_state() {
    for (field, value, why) in [("state", json!("CLOSED"), "open"), ("isDraft", json!(true), "draft"),
        ("headRefOid", json!(OTHER), "head"), ("baseRefName", json!("release"), "base"),
        ("url", json!("https://github.com/acme/demo-app/pull/15068"), "URL"), ("state", Value::Null, "couldn't check")] {
        let hub = fixture();
        install_lead(&hub);
        let gh = FakeGh::new(CHECKS_PASSED);
        let mut q: Value = serde_json::from_str(QUEUE_NONE).unwrap();
        q["data"]["repository"]["pullRequest"][field] = value;
        gh.set("queue.json", &q.to_string());
        blocked(&hub, &gh, 2, lead_args(), why).await;
        assert!(gh.merges().is_empty());
        let calls = gh.calls();
        let query = &calls[1];
        for field in ["state", "isDraft", "headRefOid", "baseRefName", "url"] { assert!(query.contains(field)); }
    }
}

#[tokio::test]
async fn lead_merge_transport_errors_wait_for_confirmation_and_keep_the_cause() {
    for delayed in [true, false] {
        let hub = fixture();
        install_lead(&hub);
        let gh = FakeGh::new(CHECKS_PASSED);
        gh.set("merge.exit", "1");
        gh.set("merge.err", "Post to GitHub: unexpected EOF");
        if delayed { gh.set("second.json", &merged_view()); }
        let v = lead_merge(&hub, gh.gh.clone(), 2, lead_args()).await.unwrap();
        assert_eq!(gh.merges().len(), 1);
        if delayed {
            assert_eq!(v["status"], "merged", "{v}");
            assert_eq!(v["merge_commit"], MERGE_COMMIT);
        } else {
            assert_eq!(v["status"], "unknown", "{v}");
            assert!(v["detail"].as_str().unwrap().contains("unexpected EOF"));
            assert_eq!(gh.calls().iter().filter(|c| c.starts_with("pr view")).count(), 4);
        }
    }
}

#[tokio::test]
async fn lead_merge_readback_names_the_unconfirmed_field() {
    for (field, value, why) in [("baseRefName", json!("other"), "base"), ("url", json!("https://github.com/acme/other/pull/15068"), "URL"),
        ("mergeCommit", Value::Null, "merge_commit")] {
        let hub = fixture();
        install_lead(&hub);
        let gh = FakeGh::new(CHECKS_PASSED);
        let mut back: Value = serde_json::from_str(&merged_view()).unwrap();
        back[field] = value;
        gh.set("merged.json", &back.to_string());
        let v = lead_merge(&hub, gh.gh.clone(), 2, lead_args()).await.unwrap();
        assert_eq!(v["status"], "unknown", "{v}");
        assert!(v["detail"].as_str().unwrap().contains(why), "{v}");
    }
}

#[tokio::test]
async fn lead_merge_sanitizes_refusals_without_repairing_invalid_input() {
    let hub = fixture();
    install_lead(&hub);
    let gh = FakeGh::new(CHECKS_PASSED);
    let mut args = lead_args();
    for key in ["repo", "base", "reason", "head_sha"] { args[key] = json!("x\r\n\u{202e}bad\t\u{1b}"); }
    blocked(&hub, &gh, 2, args, "repo").await;
    let row = &hub.store().lead_pr_merges(None).unwrap()[0];
    for key in ["repo", "base", "reason", "head_sha"] {
        assert!(!row[key].as_str().unwrap().chars().any(|c| c.is_control() || c == '\u{202e}'));
    }
    assert!(gh.calls().is_empty());
    gh.set("merge.exit", "1");
    gh.set("merge.err", "the base branch policy prohibits the merge.\nTry --admin or --auto");
    let v = lead_merge(&hub, gh.gh.clone(), 2, lead_args()).await.unwrap();
    assert_eq!(v["status"], "refused");
    assert!(!v.to_string().contains("--admin") && !v.to_string().contains("--auto"));
    assert!(v["detail"].as_str().unwrap().contains("policy"));
}

// ----- pull requests without a card (src/unlisted.rs) -----

#[tokio::test]
async fn a_lead_merge_takes_the_pull_request_off_the_card_about_unlisted_ones() {
    use crate::unlisted::tests::{open_title, swept};
    let hub = fixture();
    install_lead(&hub);
    hub.agents().set_prov(2, Some(agents::Prov { origin: Origin::Human, hop: 1, msg_id: None })).unwrap();
    let gh = FakeGh::new(CHECKS_PASSED);
    gh.set("merged.json", &merged_view());
    assert!(swept(&hub, "acme/notes-app", 15068).await.is_some());
    // A refused merge leaves it there.
    let v = lead_merge(&hub, gh.gh.clone(), 2, json!({"repo":"acme/notes-app", "number":15068, "head_sha":OTHER, "base":"trunk", "reason":"Refresh the test runner."})).await.unwrap();
    assert_eq!(v["status"], "refused", "{v}");
    assert!(open_title(&hub).is_some());
    let v = lead_merge(&hub, gh.gh.clone(), 2, lead_args()).await.unwrap();
    assert_eq!(v["status"], "merged", "{v}");
    assert_eq!(open_title(&hub), None);
    assert_eq!(swept(&hub, "acme/notes-app", 15068).await, None, "GitHub's list can lag behind");
}

#[tokio::test]
async fn a_click_or_a_read_that_ends_a_pull_request_keeps_it_off_the_card_about_unlisted_ones() {
    use crate::unlisted::tests::{open_title, swept};
    // Merged by the human's click while a sweep still has it as open.
    let hub = fixture();
    let gh = FakeGh::new(CHECKS_PASSED);
    gh.set("merged.json", &merged_view());
    post(&hub, 3, good()).unwrap();
    first_read(&hub, &gh, 1).await;
    assert_eq!(click(&hub, &gh, 1, HEAD).await.unwrap()["status"], "merged");
    assert_eq!(swept(&hub, "acme/notes-app", 15068).await, None);

    // Sent back for changes, so no longer in the human's list, and then closed on GitHub.
    let hub = fixture();
    let gh = FakeGh::new(CHECKS_PASSED);
    post(&hub, 3, good()).unwrap();
    ask_changes(&hub, 1, 1, "Keep the old heading.").await.unwrap();
    assert!(swept(&hub, "acme/notes-app", 15068).await.is_some());
    gh.set("view.json", &view_with(|v| v["state"] = json!("CLOSED")));
    refresh(&hub, gh.gh.clone(), Some(1), Refresh::Forced).await.unwrap();
    assert_eq!(hub.store().pr(1).unwrap().unwrap().status, Status::Closed);
    assert_eq!(open_title(&hub), None);
}

#[tokio::test]
async fn a_merge_that_finds_the_pull_request_closed_keeps_it_off_the_card_about_unlisted_ones() {
    use crate::unlisted::tests::swept;
    let closed = view_with(|v| v["state"] = json!("CLOSED"));
    // The read before the human's merge.
    let hub = fixture();
    let gh = FakeGh::new(CHECKS_PASSED);
    post(&hub, 3, good()).unwrap();
    first_read(&hub, &gh, 1).await;
    gh.set("view.json", &closed);
    assert_eq!(click(&hub, &gh, 1, HEAD).await.unwrap()["status"], "closed");
    assert!(gh.merges().is_empty());
    assert_eq!(swept(&hub, "acme/notes-app", 15068).await, None, "GitHub's list can lag behind");

    // The read after a restart that cut a merge off, before or after GitHub was asked to merge.
    for (sent, view, status) in [(false, &closed, Status::Closed), (true, &merged_view(), Status::Merged)] {
        let hub = fixture();
        post(&hub, 3, good()).unwrap();
        hub.store().update_pr(1, |p| {
            p.status = Status::Merging;
            p.merge = Some(MergeTry { at: now_ms(), sha: HEAD.into(), post: 1, base: "trunk".into(), sent_at: sent.then(now_ms), done_at: None, commit: None,
                armed_at: None, checks: Default::default() });
            Ok(())
        }).unwrap();
        resume_one(&hub, &FakeGh::new(view).gh, &unfinished(&hub)[0]).await.unwrap();
        assert_eq!(hub.store().pr(1).unwrap().unwrap().status, status);
        assert_eq!(swept(&hub, "acme/notes-app", 15068).await, None, "{status:?}");
    }
}

// ----- "Merge when checks complete" (src/prs/auto_merge.rs) -----

/// `open_checks_passed.json` with one more check, still running.
fn running_view() -> String {
    view_with(|v| v["statusCheckRollup"].as_array_mut().unwrap()
        .push(json!({"__typename": "CheckRun", "name": "integration", "workflowName": "CI", "status": "IN_PROGRESS", "conclusion": ""})))
}

/// `running_view` once that check has passed too.
fn passed_view() -> String {
    checks_view(&["integration"])
}

/// `open_checks_passed.json` with these jobs of the workflow CI listed besides, passed.
fn checks_view(more: &[&str]) -> String {
    view_with(|v| for name in more {
        v["statusCheckRollup"].as_array_mut().unwrap()
            .push(json!({"__typename": "CheckRun", "name": name, "workflowName": "CI", "status": "COMPLETED", "conclusion": "SUCCESS"}));
    })
}

fn card(hub: &Hub) -> Pr {
    hub.store().pr(1).unwrap().unwrap()
}

/// What a window that shows `p` sends with a click on Check again.
fn seen_by(p: &Pr) -> Decision {
    let a = p.merge_when_ready.as_ref().unwrap();
    Decision { post: p.post, sha: p.head_sha.clone(), base: a.base.clone(), armed_at: a.at }
}

/// Card 1 as `settle` leaves it once the checks of `passed_view` have passed twice: Merging, for the
/// caller to run the merge, or to restart before it.
fn started(hub: &Hub, sent: bool) {
    hub.store().update_pr(1, |p| {
        let a = p.merge_when_ready.take().unwrap();
        p.status = Status::Merging;
        p.merge = Some(MergeTry { at: now_ms(), sha: a.sha, post: a.post, base: a.base, sent_at: sent.then(now_ms), done_at: None,
            commit: None, armed_at: Some(a.at), checks: read(&passed_view()).checks.all });
        Ok(())
    }).unwrap();
}

/// Card 1, posted by the named agent builder-2, read with a check running, and set to merge when
/// its checks complete.
async fn armed() -> (Arc<Hub>, FakeGh) {
    let hub = fixture();
    agent(&hub, "builder-2", SessionKind::Codex, 3);
    post(&hub, 3, good()).unwrap();
    let gh = FakeGh::new(&running_view());
    gh.set("merged.json", &merged_view());
    first_read(&hub, &gh, 1).await;
    let v = arm(&hub, 1, HEAD, "trunk", 1).unwrap();
    assert_eq!((v["status"].as_str(), v["merge_when_ready"]["sha"].as_str()), (Some("waiting"), Some(HEAD)), "{v}");
    (hub, gh)
}

/// As if the click, and the last read of GitHub, were `ms` longer ago.
fn earlier(hub: &Hub, ms: i64) {
    hub.store().update_pr(1, |p| {
        if let Some(a) = p.merge_when_ready.as_mut() {
            a.at -= ms;
            if let Some(first) = a.passed.as_mut() { first.at -= ms; }
        }
        if let Some(r) = p.github.as_mut() { r.at -= ms; }
        if let Some(e) = p.read_error.as_mut() { e.at -= ms; }
        Ok(())
    }).unwrap();
}

/// Run the watcher until card 1 is `done`.
async fn watched(hub: &Arc<Hub>, gh: &FakeGh, done: impl Fn(&Pr) -> bool) -> Pr {
    let watcher = tokio::spawn(auto_merge::watch(hub.clone(), gh.gh.clone()));
    for _ in 0..1000 {
        let p = card(hub);
        if done(&p) {
            watcher.abort();
            tokio::time::sleep(Duration::from_millis(20)).await;
            return card(hub);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the watcher never got there: {:?}", card(hub));
}

/// Run the watcher until it has read card 1 with every check passed, and again `CONFIRM_MS` later,
/// until the card is `done`.
async fn watched_twice(hub: &Arc<Hub>, gh: &FakeGh, done: impl Fn(&Pr) -> bool) -> Pr {
    let p = watched(hub, gh, |p| p.merge_when_ready.as_ref().is_none_or(|a| a.passed.is_some())).await;
    assert!(p.status == Status::Waiting && p.merge_when_ready.is_some() && gh.merges().is_empty(), "one read is not enough: {p:?}");
    earlier(hub, auto_merge::CONFIRM_MS);
    watched(hub, gh, done).await
}

#[tokio::test]
async fn only_a_card_with_checks_running_is_set_to_merge_when_they_complete() {
    let hub = fixture();
    post(&hub, 3, good()).unwrap();
    let refused = |hub: &Hub, sha: &str, base: &str, post: u32, why: &str| {
        let e = arm(hub, 1, sha, base, post).unwrap_err().to_string();
        assert!(e.contains(why), "{e} (wanted {why:?})");
        assert!(card(hub).merge_when_ready.is_none());
    };
    refused(&hub, HEAD, "trunk", 1, "changed since you looked"); // Not read from GitHub yet.
    let gh = FakeGh::new(&running_view());
    first_read(&hub, &gh, 1).await;
    for (sha, base, post) in [(OTHER, "trunk", 1), (HEAD, "main", 1), (HEAD, "", 1), (HEAD, "trunk", 2)] {
        refused(&hub, sha, base, post, "changed since you looked");
    }
    // Every other state of its rules: passed already, or failing one.
    let fails = |what: Value| view_with(|v| { v["statusCheckRollup"][0] = what.clone(); });
    for (view, why) in [
        (passed_view(), "you can merge it now"),
        (fails(json!({"__typename": "StatusContext", "context": "lint", "state": "FAILURE"})), "1 of 3 checks failed"),
        (running_view().replace("\"MERGEABLE\"", "\"CONFLICTING\""), "it conflicts with trunk"),
        (running_view().replace("\"isDraft\":false", "\"isDraft\":true"), "still a draft"),
        (running_view().replace(HEAD, OTHER), "new commits"),
    ] {
        gh.set("view.json", &view);
        age(&hub, 1);
        first_read(&hub, &gh, 1).await;
        refused(&hub, HEAD, "trunk", 1, why);
    }
    gh.set("view.json", &running_view());
    age(&hub, 1);
    first_read(&hub, &gh, 1).await;
    hub.store().update_pr(1, |p| {
        p.refused = Some(Refusal { at: 1, reason: "r".into(), github_said: None, unknown: false, not_told: false });
        Ok(())
    }).unwrap();
    refused(&hub, HEAD, "trunk", 1, "Check again first");
    // Read before Muster kept the checks' names: it couldn't tell one that vanishes.
    let all = card(&hub).github.unwrap().checks.all;
    assert_eq!(all.iter().map(String::as_str).filter(|n| n.contains("integration")).collect::<Vec<_>>(), ["CI / integration"]);
    hub.store().update_pr(1, |p| { p.refused = None; p.github.as_mut().unwrap().checks.all.clear(); Ok(()) }).unwrap();
    refused(&hub, HEAD, "trunk", 1, "has to read the checks");
    hub.store().update_pr(1, |p| { p.github.as_mut().unwrap().checks.all = all.clone(); Ok(()) }).unwrap();

    // The click brings back a card that was set aside, and clears why the last one stopped.
    hub.store().update_pr(1, |p| {
        p.refused = None;
        p.later = Some(1);
        p.extra.snoozed_until = Some(now_ms() + 3_600_000);
        p.auto_merge_stopped = Some(AutoMergeStopped { at: 1, armed_at: 1, reason: "r".into() });
        Ok(())
    }).unwrap();
    let v = arm(&hub, 1, &HEAD.to_uppercase(), "trunk", 1).unwrap();
    assert_eq!((&v["merge_when_ready"]["base"], &v["merge_when_ready"]["post"]), (&json!("trunk"), &json!(1)));
    for gone in ["later", "snoozed_until", "auto_merge_stopped"] { assert!(v.get(gone).is_none(), "{gone}: {v}"); }
    // The checks' names stay on the card, and out of what the windows get.
    assert_eq!(card(&hub).merge_when_ready.unwrap().seen, all);
    assert!(v["merge_when_ready"].get("seen").is_none() && v["github"]["checks"].get("all").is_none(), "{v}");
    assert!(arm(&hub, 1, HEAD, "trunk", 1).unwrap_err().to_string().contains("cancel that first"));

    // Cancel, for the post the human saw, until the merge has started.
    assert!(disarm(&hub, 1, 2).unwrap_err().to_string().contains("posted again"));
    let v = disarm(&hub, 1, 1).unwrap();
    assert!(v.get("merge_when_ready").is_none() && v.get("auto_merge_stopped").is_none() && v["status"] == "waiting", "{v}");
    assert!(disarm(&hub, 1, 1).unwrap_err().to_string().contains("isn't set to merge"));
    hub.store().update_pr(1, |p| { p.status = Status::Merging; Ok(()) }).unwrap();
    assert!(disarm(&hub, 1, 1).unwrap_err().to_string().contains("too late to cancel"));
    assert!(gh.merges().is_empty());
}

#[tokio::test]
async fn the_watcher_merges_the_reviewed_commit_once_its_checks_pass() {
    let (hub, gh) = armed().await;
    earlier(&hub, 60_000);
    let reads = gh.calls().len();
    // Still running: read again, kept.
    watched(&hub, &gh, |p| p.github.as_ref().unwrap().at > now_ms() - 30_000).await;
    assert_eq!((gh.calls().len(), card(&hub).merge_when_ready.is_some()), (reads + 1, true));
    // Passed.
    gh.set("view.json", &passed_view());
    earlier(&hub, 60_000);
    let clicked = card(&hub).merge_when_ready.unwrap().at;
    let p = watched_twice(&hub, &gh, |p| p.status == Status::Merged).await;
    let clicked = clicked - auto_merge::CONFIRM_MS;
    assert_eq!(gh.calls().iter().filter(|c| c.starts_with("pr view")).count(), reads + 3 + 2,
        "one while it ran, two that passed, and the two of every merge: {:?}", gh.calls());
    assert!(p.merge_when_ready.is_none() && p.auto_merge_stopped.is_none() && p.refused.is_none());
    let m = p.merge.unwrap();
    assert_eq!((m.armed_at, m.sha.as_str(), m.base.as_str(), m.post, m.commit.as_deref()),
        (Some(clicked), HEAD, "trunk", 1, Some(MERGE_COMMIT)));
    assert!(m.at > clicked + 60_000, "`at` is when the merge started: {m:?}");
    // The one write a click makes, after the merge queue question; never `--auto`.
    assert_eq!(gh.merges(), vec![format!("pr merge 15068 --repo=acme/notes-app --merge --match-head-commit={HEAD}")]);
    assert!(gh.calls().iter().any(|c| c.starts_with("api graphql")));
    // The poster is told once, with how it came about, and what comes after the merge.
    let n = notes(&hub, 1, NoteKind::Merged);
    assert_eq!((n.len(), hub.store().pr(1).unwrap().unwrap().outbox.len()), (1, 1));
    for needle in ["Merge result for acme/notes-app #15068: merged.", "clicked \"Merge when checks complete\"",
        "once every check had passed", HEAD, MERGE_COMMIT, "I pull and rebuild; then reload the window."]
    {
        assert!(n[0].text.contains(needle), "{needle} missing from {}", n[0].text);
    }
}

#[tokio::test]
async fn github_is_asked_only_while_a_card_waits_for_its_checks() {
    let (hub, gh) = armed().await;
    disarm(&hub, 1, 1).unwrap();
    gh.set("view.json", &passed_view());
    earlier(&hub, 24 * 3_600_000);
    let reads = gh.calls().len();
    assert_eq!(auto_merge::poll(&hub, &gh.gh), None);
    // The watcher sleeps until a card is set to merge, and then waits out the grace period.
    let watcher = tokio::spawn(auto_merge::watch(hub.clone(), gh.gh.clone()));
    tokio::time::sleep(Duration::from_millis(100)).await;
    hub.store().update_pr(1, |p| { p.verdict = Some(verdict(&read(&running_view()), HEAD)); Ok(()) }).unwrap();
    arm(&hub, 1, HEAD, "trunk", 1).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!((gh.calls().len(), card(&hub).status), (reads, Status::Waiting));
    watcher.abort();
}

#[tokio::test]
async fn a_click_can_be_taken_back_for_five_seconds_even_when_the_checks_just_passed() {
    let (hub, gh) = armed().await;
    gh.set("view.json", &passed_view());
    // A read no click asked for, two minutes after the last one.
    hub.store().update_pr(1, |p| { p.github.as_mut().unwrap().at -= 120_000; Ok(()) }).unwrap();
    refresh_all(&hub, &gh).await;
    let p = card(&hub);
    assert!(p.status == Status::Waiting && p.merge_when_ready.is_some() && p.verdict.as_ref().unwrap().ok, "{p:?}");
    let wait = auto_merge::next_read(&p, p.merge_when_ready.as_ref().unwrap(), now_ms());
    assert!((1..=auto_merge::GRACE_MS).contains(&wait), "read again as it ends: {wait}");
    assert!(gh.merges().is_empty());
    // After it, the second read that finds them passed merges.
    earlier(&hub, auto_merge::GRACE_MS);
    watched_twice(&hub, &gh, |p| p.status == Status::Merged).await;

    // Check again is the human's own click: it needn't wait.
    let (hub, gh) = armed().await;
    gh.set("view.json", &passed_view());
    hub.store().update_pr(1, |p| { p.github.as_mut().unwrap().at -= 120_000; Ok(()) }).unwrap();
    let v = refresh(&hub, gh.gh.clone(), Some(1), Refresh::CheckAgain(seen_by(&card(&hub)))).await.unwrap();
    assert!(v["merge"]["armed_at"].is_i64() && v.get("merge_when_ready").is_none(), "{v}");
    for _ in 0..500 {
        if card(&hub).status == Status::Merged { return }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never merged: {:?}", card(&hub));
}

/// A workflow whose `deploy` job needs the others: GitHub lists it only once they have passed.
#[tokio::test]
async fn a_job_github_lists_late_never_lets_it_merge_early() {
    let (hub, gh) = armed().await;
    let passed = |hub: &Hub| card(hub).merge_when_ready.unwrap().passed.map(|first| first.total);
    gh.set("view.json", &passed_view());
    earlier(&hub, 60_000);
    watched(&hub, &gh, |p| p.merge_when_ready.as_ref().unwrap().passed.is_some()).await;
    assert_eq!(passed(&hub), Some(4));
    // Read again too soon, by a window's timer, or as it opens the card: neither is the second read.
    for why in [&Refresh::Routine, &Refresh::Forced] {
        hub.store().update_pr(1, |p| { p.github.as_mut().unwrap().at -= 61_000; Ok(()) }).unwrap();
        refresh(&hub, gh.gh.clone(), Some(1), why.clone()).await.unwrap();
        assert_eq!((card(&hub).status, passed(&hub)), (Status::Waiting, Some(4)), "{why:?}");
    }
    // The second read finds the late job running: it waits for that one, and starts over.
    gh.set("view.json", &running_view());
    earlier(&hub, auto_merge::CONFIRM_MS);
    watched(&hub, &gh, |p| p.merge_when_ready.as_ref().unwrap().passed.is_none()).await;
    gh.set("view.json", &passed_view());
    earlier(&hub, 60_000);
    watched(&hub, &gh, |p| p.merge_when_ready.as_ref().unwrap().passed.is_some()).await;
    // Or finds it passed already: one more check than before, so others may still come.
    gh.set("view.json", &checks_view(&["integration", "deploy"]));
    earlier(&hub, auto_merge::CONFIRM_MS);
    watched(&hub, &gh, |p| p.merge_when_ready.as_ref().unwrap().passed.as_ref().is_some_and(|first| first.total == 5)).await;
    assert!(gh.merges().is_empty());
    // The same five again: merged.
    earlier(&hub, auto_merge::CONFIRM_MS);
    watched(&hub, &gh, |p| p.status == Status::Merged).await;
    assert_eq!(gh.merges().len(), 1);

    // A check that fails in between stops it.
    let (hub, gh) = armed().await;
    gh.set("view.json", &passed_view());
    earlier(&hub, 60_000);
    watched(&hub, &gh, |p| p.merge_when_ready.as_ref().unwrap().passed.is_some()).await;
    gh.set("view.json", &running_view().replacen("\"SUCCESS\"", "\"FAILURE\"", 1));
    earlier(&hub, auto_merge::CONFIRM_MS);
    let p = watched(&hub, &gh, |p| p.merge_when_ready.is_none()).await;
    assert!(p.auto_merge_stopped.unwrap().reason.contains("checks failed") && gh.merges().is_empty());

    // The human's own Check again between the two reads merges right away, however fresh the first.
    let (hub, gh) = armed().await;
    gh.set("view.json", &passed_view());
    earlier(&hub, 60_000);
    watched(&hub, &gh, |p| p.merge_when_ready.as_ref().unwrap().passed.is_some()).await;
    let v = refresh(&hub, gh.gh.clone(), Some(1), Refresh::CheckAgain(seen_by(&card(&hub)))).await.unwrap();
    assert!(v["status"] != "waiting" && v["merge"]["armed_at"].is_i64(), "{v}");
}

#[tokio::test]
async fn anything_but_passing_checks_stops_it_and_says_why() {
    let set = |k: &'static str, v: Value| view_with(move |view| view[k] = v);
    let failing = running_view().replacen("\"SUCCESS\"", "\"FAILURE\"", 1);
    for (view, status, why) in [
        (failing, Status::Waiting, Some("1 of 4 checks failed")),
        (set("mergeable", json!("CONFLICTING")), Status::Waiting, Some("it conflicts with trunk")),
        (set("headRefOid", json!(OTHER)), Status::Stale, Some("it has new commits since it was posted")),
        (set("isDraft", json!(true)), Status::Waiting, Some("it is still a draft")),
        (set("autoMergeRequest", json!({"enabledAt": "2027-01-01T00:00:00Z"})), Status::Waiting, Some("auto-merge is on for it on GitHub")),
        (set("baseRefName", json!("release")), Status::Waiting, Some("its base branch changed to release since you clicked (you saw trunk)")),
        (set("url", json!("https://github.com/acme/renamed/pull/15068")), Status::Waiting, Some("GitHub knows it by another name now")),
        (set("mergeable", json!("SOMETHING_NEW")), Status::Waiting, Some("GitHub's reply lacked something")),
        (set("statusCheckRollup", json!([])), Status::Waiting, Some("no longer lists any checks")),
        (set("state", json!("CLOSED")), Status::Closed, None),
        (merged_view(), Status::Closed, None),
    ] {
        let (hub, gh) = armed().await;
        gh.set("view.json", &view);
        earlier(&hub, 60_000);
        let clicked = card(&hub).merge_when_ready.unwrap().at;
        let p = watched(&hub, &gh, |p| p.merge_when_ready.is_none()).await;
        assert_eq!(p.status, status, "{why:?}");
        // A closed card says so itself.
        assert_eq!(p.auto_merge_stopped.is_some(), why.is_some(), "{p:?}");
        if let (Some(s), Some(why)) = (&p.auto_merge_stopped, why) {
            assert!(s.reason.contains(why) && s.armed_at == clicked && s.at > clicked, "{s:?} (wanted {why:?})");
        }
        // Nobody is woken for it, except by the usual notice about new commits.
        assert_eq!(p.outbox.len(), usize::from(status == Status::Stale), "{why:?}");
        assert!(gh.merges().is_empty() && p.merge.is_none() && p.refused.is_none(), "{why:?}");
        assert_eq!(auto_merge::poll(&hub, &gh.gh), None, "{why:?}");
    }
}

#[tokio::test]
async fn checks_that_never_finish_stop_it_after_24_hours() {
    const DAY: i64 = auto_merge::TIMEOUT_MS;
    let stopped = |p: Pr| p.auto_merge_stopped.unwrap().reason;
    let (hub, gh) = armed().await;
    earlier(&hub, DAY);
    assert_eq!(stopped(watched(&hub, &gh, |p| p.merge_when_ready.is_none()).await), "checks didn't finish within 24 hours");
    // GitHub can't be read then: not a claim about its checks.
    let (hub, gh) = armed().await;
    gh.set("view.err", NOT_FOUND);
    earlier(&hub, DAY);
    let p = watched(&hub, &gh, |p| p.merge_when_ready.is_none()).await;
    assert!(p.read_error.is_some() && stopped(p).contains("can't read its checks on GitHub"));
    // They passed, while the computer was off say: the human decided that too long ago.
    let too_old = "24 hours passed since you clicked";
    let (hub, gh) = armed().await;
    gh.set("view.json", &passed_view());
    earlier(&hub, 3 * DAY);
    assert_eq!(stopped(watched(&hub, &gh, |p| p.merge_when_ready.is_none()).await), too_old);
    // The card itself is ready: a fresh click merges it.
    assert!(gh.merges().is_empty() && card(&hub).verdict.unwrap().ok);
    assert_eq!(click(&hub, &gh, 1, HEAD).await.unwrap()["status"], "merged");

    // Between the two reads, by the clock set back a day, or by Check again: as well.
    for again in [false, true] {
        let (hub, gh) = armed().await;
        gh.set("view.json", &passed_view());
        earlier(&hub, 60_000);
        watched(&hub, &gh, |p| p.merge_when_ready.as_ref().unwrap().passed.is_some()).await;
        hub.store().update_pr(1, |p| { p.merge_when_ready.as_mut().unwrap().at += if again { -DAY } else { DAY + 61_000 }; Ok(()) }).unwrap();
        let why = if again { Refresh::CheckAgain(seen_by(&card(&hub))) } else { Refresh::Forced };
        hub.store().update_pr(1, |p| { p.github.as_mut().unwrap().at -= 60_000; Ok(()) }).unwrap();
        refresh(&hub, gh.gh.clone(), Some(1), why).await.unwrap();
        assert_eq!(stopped(card(&hub)), too_old);
        assert!(gh.merges().is_empty());
    }

    // A restart before the write, or the day ending between the last read and the write.
    let (hub, gh) = armed().await;
    gh.set("view.json", &passed_view());
    earlier(&hub, DAY);
    started(&hub, false);
    resume_one(&hub, &gh.gh, &unfinished(&hub)[0]).await.unwrap();
    assert_eq!(stopped(card(&hub)), too_old);
    let (hub, gh) = armed().await;
    gh.set("view.json", &passed_view());
    gh.set("queue.hold", "");
    earlier(&hub, DAY - 5_000);
    let ends = card(&hub).merge_when_ready.unwrap().at + DAY;
    started(&hub, false);
    start_merge(&hub, gh.gh.clone(), 1);
    while !gh.calls().iter().any(|c| c.starts_with("api graphql")) { tokio::time::sleep(Duration::from_millis(10)).await; }
    assert!(now_ms() < ends, "the last read came too late to test this");
    tokio::time::sleep(Duration::from_millis((ends - now_ms()).max(0) as u64 + 20)).await;
    std::fs::remove_file(gh.dir.join("queue.hold")).unwrap();
    for _ in 0..500 {
        if card(&hub).status != Status::Merging { break }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(stopped(card(&hub)), too_old);
    assert!(gh.merges().is_empty() && card(&hub).outbox.is_empty());
}

/// The check that ran at the click is never seen to pass: GitHub just stops listing it.
#[tokio::test]
async fn a_check_github_stops_listing_has_not_passed() {
    let (hub, gh) = armed().await;
    gh.set("view.json", CHECKS_PASSED);
    earlier(&hub, 60_000);
    let p = watched(&hub, &gh, |p| p.merge_when_ready.as_ref().unwrap().passed.is_some()).await;
    assert!(p.verdict.unwrap().ok, "every check it still lists has passed");
    assert_eq!(p.merge_when_ready.unwrap().passed.unwrap().missing.as_deref(), Some("CI / integration"));
    // Not even the human's Check again takes that for a pass.
    refresh(&hub, gh.gh.clone(), Some(1), Refresh::CheckAgain(seen_by(&card(&hub)))).await.unwrap();
    assert_eq!(card(&hub).status, Status::Waiting);
    // Back, and passed: it starts over, and merges.
    gh.set("view.json", &passed_view());
    earlier(&hub, auto_merge::CONFIRM_MS);
    let p = watched(&hub, &gh, |p| p.merge_when_ready.as_ref().unwrap().passed.as_ref().is_some_and(|first| first.total == 4)).await;
    assert!(p.merge_when_ready.unwrap().passed.unwrap().missing.is_none() && gh.merges().is_empty());
    earlier(&hub, auto_merge::CONFIRM_MS);
    watched(&hub, &gh, |p| p.status == Status::Merged).await;

    // Still gone 30 seconds later: it stops, and says which one.
    let (hub, gh) = armed().await;
    gh.set("view.json", CHECKS_PASSED);
    earlier(&hub, 60_000);
    let p = watched_twice(&hub, &gh, |p| p.merge_when_ready.is_none()).await;
    assert_eq!(p.auto_merge_stopped.unwrap().reason, "GitHub no longer lists the check CI / integration");
    assert!(p.status == Status::Waiting && gh.merges().is_empty() && p.outbox.is_empty());

    // Another one in its place, and as many as before: not the same checks, and one is gone.
    let (hub, gh) = armed().await;
    gh.set("view.json", &passed_view());
    earlier(&hub, 60_000);
    watched(&hub, &gh, |p| p.merge_when_ready.as_ref().unwrap().passed.is_some()).await;
    gh.set("view.json", &checks_view(&["deploy"]));
    earlier(&hub, auto_merge::CONFIRM_MS);
    let p = watched(&hub, &gh, |p| p.merge_when_ready.as_ref().unwrap().passed.as_ref().unwrap().missing.is_some()).await;
    assert!(p.status == Status::Waiting && gh.merges().is_empty());
}

#[test]
fn two_checks_of_one_name_stay_two() {
    let run = |flow: &str, name: &str| json!({"__typename": "CheckRun", "name": name, "workflowName": flow, "status": "COMPLETED", "conclusion": "SUCCESS"});
    let r = read(&view_with(|v| v["statusCheckRollup"] = json!([run("CI", "test"), run("Nightly", "test"), run("", "test"),
        {"__typename": "StatusContext", "context": "test", "state": "SUCCESS"}, run("", ""), run("", "")])));
    assert_eq!(r.checks.all.iter().map(String::as_str).collect::<Vec<_>>(),
        ["CI / test", "Nightly / test", "test", "test (2)", "without a name", "without a name (2)"]);
    assert_eq!(r.checks.all.len(), r.checks.total as usize);
}

/// The merge reads GitHub once more before it writes: what that read shows counts as well.
#[tokio::test]
async fn the_last_read_before_the_merge_must_list_the_checks_that_passed() {
    // By the watcher: the read after the two that passed lists one more.
    let (hub, gh) = armed().await;
    gh.set("view.json", &passed_view());
    earlier(&hub, 60_000);
    watched(&hub, &gh, |p| p.merge_when_ready.as_ref().unwrap().passed.is_some()).await;
    let clicked = card(&hub).merge_when_ready.unwrap().at - auto_merge::CONFIRM_MS;
    gh.set("delayed.json", &checks_view(&["integration", "deploy"]));
    earlier(&hub, auto_merge::CONFIRM_MS);
    let p = watched(&hub, &gh, |p| p.merge_when_ready.as_ref().is_some_and(|a| a.passed.as_ref().is_some_and(|first| first.total == 5))).await;
    // It waits again, by the same decision, and tells nobody of a refused merge.
    assert!(p.status == Status::Waiting && p.refused.is_none() && p.merge.is_none() && p.outbox.is_empty(), "{p:?}");
    assert_eq!(p.merge_when_ready.unwrap().at, clicked);
    assert!(gh.merges().is_empty());
    // That one may have let yet another start: 30 seconds more, and then it merges.
    earlier(&hub, auto_merge::CONFIRM_MS);
    watched(&hub, &gh, |p| p.status == Status::Merged).await;
    assert_eq!(gh.merges().len(), 1);

    // Every other way that read can differ.
    let fails = passed_view().replacen("\"SUCCESS\"", "\"FAILURE\"", 1);
    let late = view_with(|v| { let all = v["statusCheckRollup"].as_array_mut().unwrap();
        for (name, status, end) in [("integration", "COMPLETED", "SUCCESS"), ("deploy", "QUEUED", "")] {
            all.push(json!({"__typename": "CheckRun", "name": name, "workflowName": "CI", "status": status, "conclusion": end}));
        } });
    for (view, why) in [
        (late, None), (CHECKS_PASSED.to_string(), None), (String::new(), None),
        (view_with(|v| v["statusCheckRollup"] = json!([])), Some("GitHub no longer lists any checks for it")),
        (fails, Some("1 of 4 checks failed")),
        (passed_view().replace("\"trunk\"", "\"release\""), Some("its base branch changed to release since you clicked (you saw trunk)")),
        (passed_view().replace(HEAD, OTHER), Some("it has new commits since it was posted")),
    ] {
        let (hub, gh) = armed().await;
        started(&hub, false);
        if view.is_empty() { gh.set("view.err", "error connecting to api.github.com") } else { gh.set("view.json", &view) }
        let p = run_merge(&hub, &gh.gh, 1).await.unwrap();
        assert!(gh.merges().is_empty() && p.refused.is_none() && p.merge.is_none(), "{why:?}: {p:?}");
        assert_eq!(p.auto_merge_stopped.as_ref().map(|s| s.reason.as_str()), why, "{p:?}");
        assert_eq!(p.merge_when_ready.is_some(), why.is_none());
        assert_eq!(p.read_error.is_some(), view.is_empty());
        // Only new commits reach the poster, as from any read.
        assert_eq!(notes(&hub, 1, NoteKind::Stale).len(), usize::from(p.status == Status::Stale));
        assert_eq!(p.outbox.len(), usize::from(p.status == Status::Stale));
    }
}

/// Check again merges on one read only for the decision the human was looking at.
#[tokio::test]
async fn check_again_is_about_the_decision_it_was_clicked_on() {
    let (hub, gh) = armed().await;
    gh.set("view.json", &passed_view());
    let seen = seen_by(&card(&hub));
    for other in [Decision { post: 2, ..seen.clone() }, Decision { sha: OTHER.into(), ..seen.clone() },
        Decision { base: "main".into(), ..seen.clone() }, Decision { armed_at: seen.armed_at - 1, ..seen.clone() }]
    {
        age(&hub, 1);
        refresh(&hub, gh.gh.clone(), Some(1), Refresh::CheckAgain(other.clone())).await.unwrap();
        assert_eq!(card(&hub).status, Status::Waiting, "{other:?}");
        assert!(card(&hub).merge_when_ready.unwrap().passed.is_some(), "read, as `force` does");
    }
    // Never for more than one card at once.
    age(&hub, 1);
    let reads = gh.calls().len();
    refresh(&hub, gh.gh.clone(), None, Refresh::CheckAgain(seen.clone())).await.unwrap();
    for _ in 0..500 {
        if gh.calls().len() > reads && Reading::claim(&hub, 1).is_some() { break }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!((gh.calls().len(), card(&hub).status), (reads + 1, Status::Waiting));

    // Four other reads are under way, so the click's own waits. Meanwhile the human cancels and sets
    // it again: that decision gets its five seconds and its two reads.
    age(&hub, 1);
    let others = read_gate().acquire_many_owned(PARALLEL_READS as u32).await.unwrap();
    let click = tokio::spawn({
        let (hub, gh, seen) = (hub.clone(), gh.gh.clone(), seen.clone());
        async move { refresh(&hub, gh, Some(1), Refresh::CheckAgain(seen)).await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    disarm(&hub, 1, 1).unwrap();
    hub.store().update_pr(1, |p| { p.verdict = Some(verdict(&read(&running_view()), HEAD)); Ok(()) }).unwrap();
    arm(&hub, 1, HEAD, "trunk", 1).unwrap();
    drop(others);
    let v = click.await.unwrap().unwrap();
    assert!(v["status"] == "waiting" && v["merge_when_ready"]["passed"].is_object(), "{v}");
    assert!(gh.merges().is_empty());
    // And its own Check again merges it.
    let v = refresh(&hub, gh.gh.clone(), Some(1), Refresh::CheckAgain(seen_by(&card(&hub)))).await.unwrap();
    assert!(v["merge"]["armed_at"].is_i64() && v["merge"].get("checks").is_none(), "{v}");
}

#[tokio::test]
async fn a_failed_read_keeps_waiting() {
    let (hub, gh) = armed().await;
    gh.set("view.err", "error connecting to api.github.com");
    earlier(&hub, 60_000);
    let p = watched(&hub, &gh, |p| p.read_error.is_some()).await;
    assert!(p.merge_when_ready.is_some() && p.auto_merge_stopped.is_none(), "{p:?}");
    std::fs::remove_file(gh.dir.join("view.err")).unwrap();
    gh.set("view.json", &passed_view());
    earlier(&hub, 120_000);
    // One that fails between the two that pass doesn't start them over.
    let p = watched(&hub, &gh, |p| p.merge_when_ready.as_ref().unwrap().passed.is_some()).await;
    assert!(p.read_error.is_none());
    gh.set("view.err", "error connecting to api.github.com");
    earlier(&hub, auto_merge::CONFIRM_MS);
    let p = watched(&hub, &gh, |p| p.read_error.is_some()).await;
    assert!(p.merge_when_ready.unwrap().passed.is_some() && gh.merges().is_empty());
    std::fs::remove_file(gh.dir.join("view.err")).unwrap();
    earlier(&hub, 120_000);
    let p = watched(&hub, &gh, |p| p.status == Status::Merged).await;
    assert!(p.read_error.is_none());
}

#[tokio::test]
async fn reads_slow_down_as_checks_take_longer_or_github_fails() {
    const MIN: i64 = 60_000;
    let (hub, _gh) = armed().await;
    let p = card(&hub);
    // Clicked `clicked` ago, GitHub last answered `ok` ago and last failed `no` ago; it first found
    // every check passed `passed` ago.
    let waits = |clicked: i64, ok: i64, no: Option<i64>, passed: Option<i64>| {
        let now = 1_000 * MIN * 60;
        let mut p = p.clone();
        let arm = p.merge_when_ready.as_mut().unwrap();
        arm.at = now - clicked;
        arm.passed = passed.map(|first| ChecksPassed { at: now - first, total: 3, missing: None });
        p.github.as_mut().unwrap().at = now - ok;
        p.read_error = no.map(|no| ReadError { at: now - no, text: "e".into() });
        auto_merge::next_read(&p, p.merge_when_ready.as_ref().unwrap(), now)
    };
    let wait = |clicked: i64, ok: i64, no: Option<i64>| waits(clicked, ok, no, None);
    for (clicked, ok, no, passed, want) in [
        // Every check had passed: the second read 30 seconds after the first, also hours later,
        // whoever has read it in between; further apart while reads fail.
        (10 * MIN, 1_000, None, 1_000, 29_000), (20 * 60 * MIN, 1_000, None, 1_000, 29_000), (10 * MIN, 5_000, None, 20_000, 10_000),
        (10 * MIN, 40_000, None, 40_000, 0), (1_000, 500, None, 500, 4_000), (6_000, 5_500, None, 5_500, 24_500),
        (20 * 60 * MIN, 31_000, Some(1_000), 31_000, 29_000), (20 * 60 * MIN, 3 * MIN, Some(0), 3 * MIN, 3 * MIN),
        // Dated ahead of the clock, which was set back: read now, and it starts over.
        (-60 * MIN, -MIN, None, -MIN, 0),
        // The 24 hours end on time.
        (24 * 60 * MIN - 10_000, 1_000, None, 1_000, 10_000),
    ] {
        assert_eq!(waits(clicked, ok, no, Some(passed)), want, "clicked {clicked}, read {ok}, failed {no:?}, passed {passed}");
    }

    for (clicked, ok, no, want) in [
        // The grace period, whenever it was last read; then at once.
        (0, 100_000, None, 5_000), (4_000, 0, None, 1_000), (5_000, 3_000, None, 0), (6_000, 7_000, None, 0),
        // 30 seconds, 1 minute, 5 minutes.
        (10 * MIN, 10_000, None, 20_000), (10 * MIN, 30_000, None, 0),
        (15 * MIN, 10_000, None, 50_000), (59 * MIN, 61_000, None, 0),
        (60 * MIN, 10_000, None, 290_000), (20 * 60 * MIN, 10_000, None, 290_000),
        // As long again as it has failed for, at most 5 minutes.
        (10 * MIN, 31_000, Some(1_000), 29_000), (10 * MIN, 2 * MIN, Some(0), 2 * MIN),
        (14 * MIN, 12 * MIN, Some(0), 5 * MIN), (10 * MIN, 5_000, Some(40_000), 25_000),
        // The 24 hours end on time.
        (24 * 60 * MIN - 2_000, 10_000, None, 2_000), (24 * 60 * MIN, 10_000, None, 0), (30 * 60 * MIN, 9 * 60 * MIN, None, 0),
        // The clock was set back: neither stuck nor without a pause.
        (-60 * MIN, 1_000, None, 29_000), (-60 * MIN, -MIN, None, 0), (-60 * MIN, -MIN, Some(1_000), 29_000),
    ] {
        assert_eq!(wait(clicked, ok, no), want, "clicked {clicked}, read {ok}, failed {no:?}");
    }
}

#[tokio::test]
async fn what_else_happens_to_a_card_set_to_merge() {
    let off = |hub: &Hub| card(hub).merge_when_ready.is_none() && card(hub).auto_merge_stopped.is_none();
    // It stays in sight: no snooze, no Not now.
    let (hub, gh) = armed().await;
    let wake = json!({"id": 1, "post": 1, "snoozed_until": now_ms() + 3_600_000});
    assert!(crate::cards::human(&hub, "pr.snooze", wake.clone()).unwrap_err().to_string().contains("cancel that first"));
    assert!(later(&hub, 1, 1, true).unwrap_err().to_string().contains("cancel that first"));
    let p = card(&hub);
    assert!(p.merge_when_ready.is_some() && p.later.is_none() && p.extra.snoozed_until.is_none());
    // Posted again: the human hasn't seen that one. A read still on its way from before is dropped.
    post(&hub, 3, good()).unwrap();
    assert!(off(&hub) && card(&hub).post == 2);
    assert!(!apply_read(&hub, &gh.gh, 1, 1, Ok(read(&passed_view())), None).await.unwrap());
    assert_eq!(card(&hub).status, Status::Waiting);

    let (hub, _gh) = armed().await;
    withdraw(&hub, 3, "acme/notes-app", 15068, "not ready after all").unwrap();
    assert!(off(&hub) && card(&hub).status == Status::Withdrawn);
    let (hub, _gh) = armed().await;
    ask_changes(&hub, 1, 1, "Keep the old heading.").await.unwrap();
    assert!(off(&hub) && card(&hub).status == Status::ChangesAsked);
    let (hub, _gh) = armed().await;
    crate::cards::human(&hub, "pr.reject", json!({"id": 1, "post": 1})).unwrap();
    assert!(off(&hub) && card(&hub).status == Status::Rejected);
    // Why it stopped goes the same way, and once it is off the card can be snoozed.
    let (hub, _gh) = armed().await;
    let stop = |hub: &Hub| hub.store().update_pr(1, |p| {
        p.merge_when_ready = None;
        p.auto_merge_stopped = Some(AutoMergeStopped { at: 2, armed_at: 1, reason: "r".into() });
        Ok(())
    }).unwrap();
    stop(&hub);
    crate::cards::human(&hub, "pr.snooze", wake).unwrap();
    assert!(card(&hub).auto_merge_stopped.is_some());
    post(&hub, 3, good()).unwrap();
    assert!(off(&hub));
    // A click on Merge takes over.
    let (hub, gh) = armed().await;
    gh.set("view.json", &passed_view());
    stop(&hub);
    let v = click(&hub, &gh, 1, HEAD).await.unwrap();
    assert!(v["status"] == "merged" && v["merge"].get("armed_at").is_none() && off(&hub), "{v}");
}

#[tokio::test]
async fn a_merge_github_refuses_comes_back_like_one_from_a_click() {
    let (hub, gh) = armed().await;
    gh.set("view.json", &passed_view());
    gh.set("merge.exit", "1");
    gh.set("merge.err", "X Pull request acme/notes-app#15068 is not mergeable: the base branch policy prohibits the merge.");
    earlier(&hub, 60_000);
    let p = watched_twice(&hub, &gh, |p| p.refused.is_some()).await;
    assert_eq!((p.status, p.refused.unwrap().reason.as_str()), (Status::Waiting, "GitHub refused the merge"));
    assert!(p.merge_when_ready.is_none() && p.auto_merge_stopped.is_none());
    let n = notes(&hub, 1, NoteKind::Refused);
    assert_eq!(n.len(), 1);
    assert!(n[0].text.contains("clicked \"Merge when checks complete\"") && n[0].text.contains("not merged: GitHub refused the merge"), "{}", n[0].text);
    assert_eq!(gh.merges().len(), 1, "tried once");
    assert_eq!(auto_merge::poll(&hub, &gh.gh), None);
}

#[tokio::test]
async fn a_restart_keeps_waiting_for_the_checks() {
    let dir = temp_dir("armed");
    let db = dir.join("muster.db");
    let gh = FakeGh::new(&running_view());
    gh.set("merged.json", &merged_view());
    let hub = fixture_on(crate::store::Store::open(&db).unwrap());
    post(&hub, 3, good()).unwrap();
    first_read(&hub, &gh, 1).await;
    arm(&hub, 1, HEAD, "trunk", 1).unwrap();
    let clicked = card(&hub).merge_when_ready.unwrap();
    drop(hub);
    gh.set("view.json", &passed_view());
    let hub = fixture_on(crate::store::Store::open(&db).unwrap());
    assert_eq!(card(&hub).merge_when_ready, Some(clicked));
    assert!(unfinished(&hub).is_empty(), "the watcher has it, not `resume`");
    earlier(&hub, 60_000);
    let p = watched_twice(&hub, &gh, |p| p.status == Status::Merged).await;
    assert!(p.merge.unwrap().armed_at.is_some());
    let _ = std::fs::remove_dir_all(&dir);

    // The restart came after Muster started the merge. Before the write, it goes by what GitHub
    // says now; after it, GitHub knows, as for a click.
    let fails = view_with(|v| v["statusCheckRollup"][0] = json!({"__typename": "StatusContext", "context": "lint", "state": "FAILURE"}));
    let passes = passed_view();
    for (sent, view) in [(false, passes.as_str()), (false, &fails), (false, &running_view()), (false, ""), (true, &passes)] {
        let (hub, gh) = armed().await;
        earlier(&hub, 60_000);
        if view.is_empty() { gh.set("view.err", NOT_FOUND) } else { gh.set("view.json", view) }
        started(&hub, sent);
        resume_one(&hub, &gh.gh, &unfinished(&hub)[0]).await.unwrap();
        let p = card(&hub);
        if sent {
            assert!(p.refused.as_ref().is_some_and(|f| f.unknown) && p.merge_when_ready.is_none(), "{p:?}");
            assert!(notes(&hub, 1, NoteKind::Refused)[0].text.contains("Merge when checks complete"));
        } else if view == passes {
            // What it read at the start is the first of the two.
            assert!(p.merge_when_ready.as_ref().is_some_and(|a| a.passed.is_some()) && p.merge.is_none(), "{p:?}");
            watched_twice(&hub, &gh, |p| p.status == Status::Merged).await;
            assert_eq!(gh.merges().len(), 1);
        } else if view == fails {
            assert!(p.auto_merge_stopped.is_some_and(|s| s.reason == "1 of 3 checks failed") && p.refused.is_none());
        } else {
            assert!(p.merge_when_ready.is_some() && p.merge.is_none() && p.refused.is_none(), "{p:?}");
            assert_eq!(p.read_error.is_some(), view.is_empty());
        }
    }
}

/// A restart before the write finds new commits: the poster hears of them, as from any read, once.
#[tokio::test]
async fn new_commits_found_after_a_restart_reach_the_poster() {
    for auto in [true, false] {
        let (hub, gh) = armed().await;
        started(&hub, false);
        if !auto {
            hub.store().update_pr(1, |p| {
                let m = p.merge.as_mut().unwrap();
                m.armed_at = None;
                m.checks.clear();
                Ok(())
            }).unwrap();
        }
        gh.set("view.json", &passed_view().replace(HEAD, OTHER));
        resume_one(&hub, &gh.gh, &unfinished(&hub)[0]).await.unwrap();
        let p = card(&hub);
        assert!(p.status == Status::Stale && p.stale_told, "{p:?}");
        assert!(p.merge_when_ready.is_none() && p.auto_merge_stopped.is_some() == auto && p.refused.is_some() != auto, "{p:?}");
        let n = notes(&hub, 1, NoteKind::Stale);
        assert_eq!((n.len(), p.outbox.len()), (1, 1));
        assert!(n[0].text.contains("has commits you didn't post") && n[0].delivery.status != DeliveryStatus::Pending, "{n:?}");
        // The next read finds them too, and doesn't say it again.
        age(&hub, 1);
        first_read(&hub, &gh, 1).await;
        assert_eq!(card(&hub).outbox.len(), 1);
    }
}
