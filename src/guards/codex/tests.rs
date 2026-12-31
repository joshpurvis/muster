use super::*;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

// Captured with codex exec 0.180.0 against a local Responses API stub and
// stdio MCP server. Temporary paths replaced. The rollout excerpt uses aligned
// turn ids and a sample command result in place of the local sandbox error.
fn capture(i: usize) -> Value {
    serde_json::from_str(include_str!("../../fixtures/codex_0.180.0/hooks.jsonl").lines().nth(i).unwrap()).unwrap()
}

fn setup(root: &Path, matcher: &str, command: &str, stop: &str) {
    let path = root.join("settings.json");
    let settings = json!({"hooks":{
        "PreToolUse":[{"matcher":matcher,"hooks":[{"type":"command","command":command}]}],
        "Stop":[{"hooks":[{"command":stop}]}]
    }});
    fs::write(&path, settings.to_string()).unwrap();
    assert!(install(&root.join("session"), root, Some(path.into())).unwrap());
}

fn call(root: &Path, p: Value) -> Option<Value> {
    decide(
        Some(&root.join("session")),
        true,
        p["hook_event_name"].as_str().unwrap(),
        p.to_string().as_bytes(),
        Instant::now() + BUDGET,
    ).map(|r| r.answer)
}

fn denied(reason: &str) -> Value {
    json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":reason}})
}

#[test]
fn private_launch_snapshot_is_stable_until_restart_and_off_removes_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let session = root.join("session");
    let path = session.join(CONFIG);
    setup(root, "Bash|mcp__.*", "echo blocked >&2; exit 2", "exit 2");
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    fs::write(root.join("settings.json"), "{}").unwrap();
    assert_eq!(call(root, capture(0)), Some(denied("blocked")));
    assert!(!install(&session, root, Some("off".into())).unwrap());
    assert!(!path.exists());
    assert!(decide(Some(&session), false, "PreToolUse", b"{}", Instant::now()).is_none());
    assert!(!install(&session, root, None).unwrap(), "unit tests never inherit the owner's hooks");
}

#[test]
fn invalid_settings_and_unreadable_snapshots_cannot_disable_checks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let session = root.join("session");
    let source = root.join("settings.json");
    let launch = || install(&session, root, Some(source.clone().into()));
    assert!(launch().is_err());
    for bad in ["{", "[]", r#"{"hooks":{"Stop":[{}]}}"#, r#"{"hooks":{"PreToolUse":[{"hooks":[{"command":""}]}]}}"#] {
        fs::write(&source, bad).unwrap();
        assert!(launch().is_err());
    }
    fs::create_dir(&session).unwrap();
    let file = session.join(CONFIG);
    for state in ["missing", "bad", "symlink"] {
        match state {
            "bad" => fs::write(&file, "{").unwrap(),
            "symlink" => {
                fs::remove_file(&file).unwrap();
                symlink("absent", &file).unwrap();
            }
            _ => {}
        }
        let answer = call(root, capture(0)).unwrap();
        assert_eq!(answer["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(call(root, capture(3)).unwrap()["decision"], "block");
        assert_eq!(call(root, capture(4)), None);
    }
}

#[test]
fn captured_calls_reach_matching_commands_with_claude_fields() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (i, name) in ["Bash", "mcp__muster__post_card", "apply_patch"].iter().enumerate() {
        setup(
            root,
            name,
            r#"test "$CLAUDE_PROJECT_DIR" = "$PWD" && cat > seen; echo '{"hookSpecificOutput":{"permissionDecision":"deny","permissionDecisionReason":"private"}}'"#,
            "exit 0",
        );
        assert_eq!(call(root, capture(i)), Some(denied("private")));
        let mut expected = capture(i);
        expected["cwd"] = json!(root);
        let seen: Value = serde_json::from_slice(&fs::read(root.join("seen")).unwrap()).unwrap();
        assert_eq!(seen, expected);
        assert_eq!(call(root, capture((i + 1) % 3)), None);
    }
    assert!(decide(Some(&root.join("session")), true, "PreToolUse", b"not json", Instant::now()).is_some());
}

#[test]
fn ask_denies_on_codex_and_still_asks_on_antigravity() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    setup(
        root,
        "Bash",
        r#"echo '{"hookSpecificOutput":{"permissionDecision":"ask","permissionDecisionReason":"review"}}'"#,
        "exit 0",
    );
    assert_eq!(call(root, capture(0)), Some(denied("review")));
    let config = read_config(root.join("session").join(CONFIG));
    assert_eq!(
        crate::agy_guard::decide(br#"{"toolCall":{"name":"run_command","args":{"CommandLine":"echo hello"}}}"#, config).0,
        json!({"decision":"force_ask","reason":"review"})
    );
    setup(root, "Bash", r#"echo '{"decision":"block","reason":"old"}'"#, "exit 0");
    assert_eq!(call(root, capture(0)), Some(denied("old")));
    setup(root, "Bash", r#"echo '{"hookSpecificOutput":{"permissionDecision":"allow","updatedInput":{}}}'"#, "exit 0");
    assert_eq!(call(root, capture(0)).unwrap()["hookSpecificOutput"]["permissionDecision"], "deny");
}

#[test]
fn cards_fail_closed_on_guard_errors_and_share_an_absolute_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    setup(root, "*", "exit 1", "exit 1");
    assert_eq!(call(root, capture(0)), None);
    assert_eq!(call(root, capture(3)), None);
    for name in ["post_question", "post_pr", "post_card", "update_card"] {
        let mut p = capture(1);
        p["tool_name"] = json!(format!("mcp__muster__{name}"));
        assert_eq!(call(root, p), Some(denied("a card guard failed")));
    }
    setup(root, "mcp__.*", "sleep 30", "exit 0");
    let start = Instant::now();
    let answer = decide(
        Some(&root.join("session")),
        true,
        "PreToolUse",
        capture(1).to_string().as_bytes(),
        start + Duration::from_millis(120),
    );
    assert_eq!(answer.map(|r| r.answer), Some(denied("a card guard timed out")));
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn stop_translates_only_this_turn_and_continues_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    setup(
        root,
        "",
        "exit 0",
        r#"cat > stop; cat "$CLAUDE_PROJECT_DIR"/session/.codex-stop-*.jsonl > turn; echo '{"decision":"block","reason":"check"}'"#,
    );
    let path = root.join("rollout.jsonl");
    let turn = include_str!("../../fixtures/codex_0.180.0/turn.jsonl");
    let old = turn.replace(capture(3)["turn_id"].as_str().unwrap(), "previous");
    fs::write(&path, format!("{old}{turn}")).unwrap();
    let mut p = capture(3);
    p["transcript_path"] = json!(path);
    assert_eq!(call(root, p), Some(json!({"decision":"block","reason":"check"})));
    let seen = || serde_json::from_slice::<Value>(&fs::read(root.join("stop")).unwrap()).unwrap();
    assert_eq!(seen()["last_assistant_message"], "Finished 4");
    assert!(!Path::new(seen()["transcript_path"].as_str().unwrap()).exists());
    let blocks: Vec<_> = fs::read_to_string(root.join("turn"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["message"]["content"][0].clone())
        .collect();
    assert_eq!(blocks.len(), 6);
    assert_eq!(blocks[1]["name"], "Bash");
    assert_eq!(blocks[1]["input"]["command"], "echo hello");
    assert_eq!(blocks[2]["tool_use_id"], blocks[1]["id"]);
    assert_eq!(blocks[2]["content"], "hello\n");
    assert_eq!(blocks[3]["name"], "mcp__muster__post_card");
    assert_eq!(blocks[3]["input"]["title"], "Sample card");
    assert_eq!(blocks[5]["text"], "Finished 4");
    let mut next = capture(4);
    next["transcript_path"] = Value::Null;
    assert_eq!(call(root, next), None);
    assert_eq!(seen()["stop_hook_active"], true);
    assert!(fs::read_to_string(root.join("turn")).unwrap().contains("Finished 5"));
    setup(root, "", "exit 0", "echo retry >&2; exit 2");
    assert_eq!(call(root, capture(3)), Some(json!({"decision":"block","reason":"retry"})));
}

#[test]
fn patch_additions_and_updates_also_reach_claude_file_guards() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    setup(root, "Write|Edit", "cat >> edits; echo >> edits", "exit 0");
    let mut patch = capture(2);
    patch["tool_input"]["command"] = json!(patch["tool_input"]["command"].as_str().unwrap().replace(
        "*** End Patch",
        "*** Update File: original.md\n*** Move to: moved.md\n@@\n-old\n+new\n*** End Patch"
    ));
    assert_eq!(call(root, patch), None);
    let seen: Vec<Value> = fs::read_to_string(root.join("edits"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(seen.len(), 5);
    assert_eq!(seen[0]["tool_name"], "Write");
    assert_eq!(seen[0]["tool_input"], json!({"file_path":root.join("demo.txt"),"content":"sample\n"}));
    for (pair, path) in seen[1..].as_chunks::<2>().0.iter().zip(["original.md", "moved.md"]) {
        assert_eq!(pair[0]["tool_name"], "Edit");
        assert_eq!(pair[1]["tool_name"], "Write");
        for call in pair {
            assert_eq!(call["tool_input"]["file_path"], json!(root.join(path)));
        }
    }
    assert_eq!(
        seen[3]["tool_input"],
        json!({"file_path":root.join("moved.md"),"old_string":"old\n","new_string":"new\n","replace_all":false})
    );
    setup(root, "Write", "echo refused >&2; exit 2", "exit 0");
    assert_eq!(call(root, capture(2)), Some(denied("refused")));
}

#[test]
fn a_file_policy_can_refuse_each_path_and_each_hunk() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut patch = capture(2);
    patch["tool_input"]["command"] = json!(concat!(
        "*** Begin Patch\n*** Add File: added.md\n+new\n*** Delete File: gone.md\n",
        "*** Update File: source.md\n*** Move to: target.md\n@@\n-before\n+after\n",
        "*** Update File: final.md\n@@ first\n-one\n+first\n@@\n-two\n+second\n*** End of File\n*** End Patch"
    ));
    for (matcher, needle) in [
        ("Write", "added.md"),
        ("Edit", "gone.md"),
        ("Write", "gone.md"),
        ("Edit", "source.md"),
        ("Write", "source.md"),
        ("Edit", "target.md"),
        ("Write", "target.md"),
        ("Edit", r#""new_string":"second\n""#),
    ] {
        let script = format!("if grep -Fq '{needle}'; then echo refused >&2; exit 2; fi");
        setup(root, matcher, &script, "exit 0");
        assert_eq!(call(root, patch.clone()), Some(denied("refused")), "{matcher} {needle}");
    }
    patch["tool_input"]["command"] = json!("*** Begin Patch\n*** Unknown: example\n*** End Patch");
    assert_eq!(call(root, patch.clone()).unwrap()["hookSpecificOutput"]["permissionDecision"], "deny");
    setup(root, "Bash", "exit 2", "exit 0");
    assert_eq!(call(root, patch), None);
}

// Paired raw 0.180.0 captures. Only redirect the rollout path to the checked-in
// item_completed lines. The failure messages, ids and paths are verbatim.
fn action(i: usize) -> Value {
    serde_json::from_str(include_str!("../../fixtures/codex_0.180.0/action-hooks.jsonl").lines().nth(i).unwrap())
        .unwrap()
}

#[test]
fn agent_alias_covers_plain_and_namespaced_spawns() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path(), "Agent", r#"if grep -Fq '"tool_name":"Agent"'; then echo refused >&2; exit 2; fi"#, "exit 0");
    let mut p = action(0);
    assert_eq!(call(dir.path(), p.clone()), Some(denied("refused")));
    p["tool_name"] = json!("spawn_agent");
    assert_eq!(call(dir.path(), p), Some(denied("refused")));
}

#[test]
fn captured_file_attempts_and_mcp_results_have_paired_text_outcomes() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = action(1);
    p["transcript_path"] =
        json!(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/fixtures/codex_0.180.0/actions.jsonl"));
    let file = stop::prepare(dir.path(), &mut p).unwrap();
    let blocks: Vec<_> = fs::read_to_string(file.path())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["message"]["content"][0].clone())
        .collect();
    assert_eq!(blocks.len(), 14);
    assert_eq!(blocks[0]["text"], "probe");
    assert_eq!(blocks[13]["text"], "Finished 5");
    let mut ids = std::collections::HashSet::new();
    let mut paths = Vec::new();
    for [call, result] in blocks[1..13].as_chunks::<2>().0 {
        assert_eq!(call["type"], "tool_use");
        assert!(ids.insert(call["id"].as_str().unwrap()));
        assert_eq!(result["type"], "tool_result");
        assert_eq!(result["tool_use_id"], call["id"]);
        let text = result["content"].as_str().unwrap();
        if call["name"] == "mcp__muster__post_card" {
            if call["input"]["title"] == "Sample card" {
                assert_eq!(text, "posted");
                assert_eq!(result["is_error"], false);
            } else {
                assert!(text.ends_with("Example error"));
                assert_eq!(result["is_error"], true);
            }
        } else {
            let path = Path::new(call["input"]["file_path"].as_str().unwrap());
            paths.push(path.file_name().unwrap().to_str().unwrap());
            assert_eq!(call["name"], if path.ends_with("demo.txt") { "Write" } else { "Edit" });
            assert!(text.starts_with("failed\nFailed to write file"));
            assert_eq!(result["is_error"], true);
        }
    }
    paths.sort();
    assert_eq!(paths, ["deleted.txt", "demo.txt", "moved.txt", "old.txt"]);
}

/// Each row of the Stop transcript for `payload`: what it is and its time.
fn times(payload: &mut Value) -> Vec<(String, String)> {
    let dir = tempfile::tempdir().unwrap();
    let file = stop::prepare(dir.path(), payload).unwrap();
    fs::read_to_string(file.path())
        .unwrap()
        .lines()
        .map(|line| {
            let row: Value = serde_json::from_str(line).unwrap();
            let block = &row["message"]["content"][0];
            let what = if block["type"] == "text" { &row["type"] } else { &block["type"] };
            (what.as_str().unwrap().into(), row["timestamp"].as_str().unwrap().into())
        })
        .collect()
}

#[test]
fn stop_rows_keep_the_times_of_the_rollout() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout.jsonl");
    let mut rows: Vec<Value> = include_str!("../../fixtures/codex_0.180.0/turn.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let mut p = capture(3);
    p["last_assistant_message"] = json!("Another ending");
    let mut check = |rows: &[Value], expected: [&str; 7]| {
        fs::write(&path, rows.iter().map(|r| format!("{r}\n")).collect::<String>()).unwrap();
        p["transcript_path"] = json!(path);
        let kinds = ["user", "tool_use", "tool_result", "tool_use", "tool_result", "assistant", "assistant"];
        let expected: Vec<_> = kinds.into_iter().zip(expected)
            .map(|(kind, at)| (kind.to_owned(), format!("2026-12-29T18:10:50.{at}Z"))).collect();
        assert_eq!(times(&mut p), expected);
    };
    // The last row is the final message, which the rollout doesn't have.
    check(&rows, ["738", "828", "828", "859", "859", "911", "911"]);
    // An earlier turn's times are not this one's.
    let mut old = rows[0].clone();
    old["timestamp"] = json!("2026-12-29T09:00:00.000Z");
    old["payload"]["turn_id"] = json!("previous");
    rows.insert(0, old);
    // A tool call without a time has the last one seen, and so does a time that can't be read.
    rows[2].as_object_mut().unwrap().remove("timestamp");
    rows[4]["timestamp"] = json!("soon");
    check(&rows, ["738", "738", "738", "859", "859", "859", "859"]);
    // The turn's first row has the first time there is.
    rows[1]["timestamp"] = json!("");
    check(&rows, ["859"; 7]);
}

#[test]
fn a_file_change_gives_its_time_to_every_path() {
    let mut p = action(1);
    let rollout = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/fixtures/codex_0.180.0/actions.jsonl");
    p["transcript_path"] = json!(rollout);
    let source: Vec<Value> =
        fs::read_to_string(rollout).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let mut expected = Vec::new();
    for row in &source {
        let item = &row["payload"]["item"];
        let changes = item["changes"].as_object().into_iter().flat_map(|c| c.values());
        let rows = match item["type"].as_str().unwrap() {
            "FileChange" => 2 * changes.map(|c| if c["move_path"].is_string() { 2 } else { 1 }).sum::<usize>(),
            "McpToolCall" => 2,
            _ => 1,
        };
        expected.extend(std::iter::repeat_n(row["timestamp"].as_str().unwrap().to_owned(), rows));
    }
    assert_eq!(expected.len(), 14);
    assert_eq!(times(&mut p).into_iter().map(|(_, at)| at).collect::<Vec<_>>(), expected);
}

#[test]
fn an_ephemeral_turn_is_dated_now() {
    for path in [Value::Null, json!("/nonexistent/rollout.jsonl")] {
        let mut p = capture(3);
        p["transcript_path"] = path;
        let before = jiff::Timestamp::now().as_millisecond();
        let rows = times(&mut p);
        assert_eq!((rows.len(), rows[0].0.as_str()), (1, "assistant"));
        let at = rows[0].1.parse::<jiff::Timestamp>().unwrap().as_millisecond();
        assert!((before..=jiff::Timestamp::now().as_millisecond()).contains(&at), "{rows:?}");
    }
}

/// The rollout dates a turn before its first completed item, and after its last.
#[test]
fn rows_without_a_time_go_by_any_event_of_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout.jsonl");
    let mut p = capture(3);
    let turn = p["turn_id"].as_str().unwrap().to_owned();
    p["transcript_path"] = json!(path);
    p["last_assistant_message"] = json!("Another ending");
    let row = |minute: u8, kind: &str, payload: Value| json!({"timestamp": format!("2026-12-29T18:{minute:02}:00.000Z"), "type": kind, "payload": payload});
    let started = |minute, turn: &str| row(minute, "event_msg", json!({"type": "task_started", "turn_id": turn}));
    let mut check = |rows: &[Value], expected: &[(&str, u8)]| {
        fs::write(&path, rows.iter().map(|r| format!("{r}\n")).collect::<String>()).unwrap();
        let expected: Vec<_> = expected.iter().map(|(kind, minute)| (kind.to_string(), format!("2026-12-29T18:{minute:02}:00.000Z"))).collect();
        assert_eq!(times(&mut p), expected);
        p["transcript_path"] = json!(path);
    };
    // No completed item: the final message has the turn's last time, not another turn's or one
    // that names no turn.
    let untied = row(50, "event_msg", json!({"type": "token_count"}));
    let quoted = row(51, "event_msg", json!({"type": "agent_message", "message": format!("See {turn}")}));
    let mut rows = vec![started(1, "previous"), started(10, &turn), started(40, "other"), untied, quoted];
    check(&rows, &[("assistant", 10)]);
    // A completed item without a time.
    let mut item: Value = serde_json::from_str(include_str!("../../fixtures/codex_0.180.0/turn.jsonl").lines().nth(1).unwrap()).unwrap();
    item.as_object_mut().unwrap().remove("timestamp");
    rows.push(item.clone());
    check(&rows, &[("tool_use", 10), ("tool_result", 10), ("assistant", 10)]);
    // Usage records and response items name their turn too, each in its own place. None of them adds a row.
    rows.push(row(20, "token_usage_record", json!({"turn_id": turn})));
    rows.push(row(41, "token_usage_record", json!({"turn_id": "other"})));
    rows.push(item.clone());
    rows.push(row(30, "response_item", json!({"type": "message", "internal_chat_message_metadata_passthrough": {"turn_id": turn}})));
    rows.push(row(42, "response_item", json!({"type": "message", "internal_chat_message_metadata_passthrough": {"turn_id": "other"}})));
    check(&rows, &[("tool_use", 10), ("tool_result", 10), ("tool_use", 20), ("tool_result", 20), ("assistant", 30)]);
    // Before the turn's first time, that one.
    rows.insert(0, item);
    check(&rows[..3], &[("tool_use", 10), ("tool_result", 10), ("assistant", 10)]);
    // A turn without a name matches nothing.
    p["turn_id"] = json!("");
    assert_eq!(times(&mut p).len(), 1);
}
