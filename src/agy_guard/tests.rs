use super::*;
use crate::guards::MAX_REASON;
use std::time::Instant;

fn tmp() -> PathBuf {
    let d = std::env::temp_dir().join(format!("muster-agy-guard-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn guard(matcher: &str, command: &str) -> Guard {
    Guard { matcher: matcher.into(), command: command.into(), timeout_s: 5 }
}

fn payload(name: &str, args: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "toolCall": {"id": "call_1", "name": name, "args": args},
        "conversationId": "c-1", "transcriptPath": "/nowhere/transcript.jsonl", "cwd": "/",
        "hookEventName": "PreToolUse", "workspacePaths": ["/"], "stepIdx": 2,
    }))
    .unwrap()
}

#[test]
fn agy_calls_map_to_claude_codes_tools() {
    let call = |name: &str, args: Value| claude_call(name, &args).unwrap().unwrap();
    assert_eq!(call("run_command", json!({"CommandLine": "curl x", "Cwd": "/w", "toolSummary": "fetch"})),
        ("Bash".into(), json!({"command": "curl x", "description": "fetch"})));
    assert_eq!(call("read_url_content", json!({"Url": "https://example.com"})).1["url"], "https://example.com");
    assert_eq!(call("search_web", json!({"query": "q", "domain": "example.com"})).1, json!({"query": "q", "allowed_domains": ["example.com"]}));
    assert_eq!(call("write_to_file", json!({"TargetFile": "/a.md", "CodeContent": "hi"})).1, json!({"file_path": "/a.md", "content": "hi"}));
    assert_eq!(call("replace_file_content", json!({"TargetFile": "/a", "TargetContent": "x", "ReplacementContent": "y"})).1["new_string"], "y");
    let multi = call("multi_replace_file_content", json!({"TargetFile": "/a", "ReplacementChunks": [{"TargetContent": "x", "ReplacementContent": "y"}]}));
    assert_eq!(multi, ("MultiEdit".into(), json!({"file_path": "/a", "edits": [{"old_string": "x", "new_string": "y"}]})));
    assert_eq!(call("ask_question", json!({"questions": [{"question": "q?"}]})).0, "AskUserQuestion");
    // An MCP call: its arguments as an object or as JSON text.
    let card = json!({"summary": "s"});
    assert_eq!(call("call_mcp_tool", json!({"ServerName": "muster", "ToolName": "post_pr", "Arguments": card})),
        ("mcp__muster__post_pr".into(), card.clone()));
    assert_eq!(call("call_mcp_tool", json!({"ServerName": "muster", "ToolName": "post_pr", "Arguments": card.to_string()})).1, card);
    assert!(claude_call("call_mcp_tool", &json!({"Arguments": {}})).is_err());
    // A Muster tool loaded up front (payload as agy 1.6.4 sends it): named as Claude Code names it,
    // its own arguments without agy's caption.
    assert_eq!(call("mcp_muster_note_read", json!({"id": 7, "toolSummary": "Read note 7"})), ("mcp__muster__note_read".into(), json!({"id": 7})));
    assert_eq!(call("mcp_muster_whoami", json!({})), ("mcp__muster__whoami".into(), json!({})));
    assert_eq!(claude_call("view_file", &json!({"AbsolutePath": "/a"})).unwrap(), None);
    assert!(AGY_MATCHER.split('|').any(|m| m.strip_suffix(".*") == Some(DIRECT_MUSTER)), "agy runs the hook for them");
}

#[test]
fn answers_are_read_as_claude_code_reads_them() {
    let deny = br#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"no"}}"#;
    let ask = br#"{"hookSpecificOutput":{"permissionDecision":"ask","permissionDecisionReason":"look"}}"#;
    assert_eq!(answer(Some(0), deny, b""), (Decision::Deny, Some("no".into())));
    assert_eq!(answer(Some(0), ask, b""), (Decision::Ask, Some("look".into())));
    assert_eq!(answer(Some(0), br#"{"decision":"block","reason":"old style"}"#, b""), (Decision::Deny, Some("old style".into())));
    assert_eq!(answer(Some(2), b"", b"  refused: why  \n"), (Decision::Deny, Some("refused: why".into())));
    assert_eq!(answer(Some(2), b"", b"").0, Decision::Deny);
    // A guard that rewrites the call: agy can't take the rewrite, so a human looks.
    let rewrite = br#"{"hookSpecificOutput":{"permissionDecision":"allow","updatedInput":{"command":"redacted"}}}"#;
    assert_eq!(answer(Some(0), rewrite, b"").0, Decision::Ask);
    // Nothing said, words that aren't JSON, an error exit or no exit at all: the call goes on.
    for (code, out) in [(Some(0), &b""[..]), (Some(0), b"just text"), (Some(1), deny), (None, deny)] {
        assert_eq!(answer(code, out, b"").0, Decision::Allow);
    }
    assert_eq!(combine(&[(Decision::Allow, None)]), json!({"decision": "allow"}));
    assert_eq!(combine(&[(Decision::Ask, Some("a".into())), (Decision::Deny, Some("d1".into())), (Decision::Deny, Some("d2".into()))]),
        json!({"decision": "deny", "reason": "d1 d2"}));
    assert_eq!(combine(&[(Decision::Ask, Some("a".into())), (Decision::Allow, None)]), json!({"decision": "force_ask", "reason": "a"}));
    let long = combine(&[(Decision::Deny, Some("x".repeat(10_000)))]);
    assert!(long["reason"].as_str().unwrap().chars().count() <= MAX_REASON + 1);
}

#[test]
fn guards_run_unchanged_on_claude_codes_input() {
    let dir = tmp();
    let d = dir.display();
    let config = Config {
        stop: vec![],
        cwd: dir.to_string_lossy().into(),
        guards: vec![
            // Refuses a command holding a made-up private string, as a private-info guard would.
            guard("Bash|mcp__.*", "grep -q zq-test-ident && { echo 'private string: zq-test-ident' >&2; exit 2; }; exit 0"),
            // Keeps what it was given, and where and how it ran.
            guard("Bash", &format!("cat > {d}/input.json; pwd > {d}/pwd; printf %s \"$CLAUDE_PROJECT_DIR\" > {d}/project")),
            // Never runs for a Bash call.
            guard("AskUserQuestion", &format!("touch {d}/wrong")),
        ],
    };
    let ok = decide(&payload("run_command", json!({"CommandLine": "echo hi"})), Some(config.clone())).0;
    assert_eq!(ok, json!({"decision": "allow"}));
    let input: Value = serde_json::from_slice(&std::fs::read(dir.join("input.json")).unwrap()).unwrap();
    assert_eq!(input["tool_name"], "Bash");
    assert_eq!(input["tool_input"]["command"], "echo hi");
    assert_eq!((input["hook_event_name"].as_str(), input["session_id"].as_str()), (Some("PreToolUse"), Some("c-1")));
    let canon = std::fs::canonicalize(&dir).unwrap();
    assert_eq!(std::fs::canonicalize(std::fs::read_to_string(dir.join("pwd")).unwrap().trim()).unwrap(), canon);
    assert_eq!(std::fs::read_to_string(dir.join("project")).unwrap(), dir.to_string_lossy());
    assert!(!dir.join("wrong").exists());
    let refused = decide(&payload("run_command", json!({"CommandLine": "curl -d zq-test-ident x"})), Some(config.clone())).0;
    assert_eq!(refused, json!({"decision": "deny", "reason": "private string: zq-test-ident"}));
    // The same guard on an MCP call's arguments.
    let mcp = payload("call_mcp_tool", json!({"ServerName": "other", "ToolName": "send", "Arguments": {"text": "zq-test-ident"}}));
    assert_eq!(decide(&mcp, Some(config.clone())).0["decision"], "deny");
    let direct = payload("mcp_muster_send_message", json!({"session_id": 2, "text": "zq-test-ident", "toolSummary": "Send"}));
    assert_eq!(decide(&direct, Some(config.clone())).0["decision"], "deny");
    // A tool no guard covers is allowed without running any.
    std::fs::remove_file(dir.join("input.json")).unwrap();
    assert_eq!(decide(&payload("view_file", json!({"AbsolutePath": "/a"})), Some(config)).0, json!({"decision": "allow"}));
    assert!(!dir.join("input.json").exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_guard_past_its_timeout_lets_the_call_go_in_time() {
    let dir = tmp();
    let config = Config {
        stop: vec![],
        cwd: dir.to_string_lossy().into(),
        guards: vec![
            Guard { matcher: "Bash".into(), command: "sleep 30; exit 2".into(), timeout_s: 1 },
            Guard { matcher: "Bash".into(), command: "sleep 30 & exit 0".into(), timeout_s: 1 },
            guard("Bash", r#"echo '{"hookSpecificOutput":{"permissionDecision":"ask","permissionDecisionReason":"check it"}}'"#),
        ],
    };
    let started = Instant::now();
    let v = decide(&payload("run_command", json!({"CommandLine": "ls"})), Some(config)).0;
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    assert_eq!(v, json!({"decision": "force_ask", "reason": "check it"}));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn output_past_the_cap_keeps_the_guards_answer() {
    // `set -e` with a pipe closed after the cap would die of SIGPIPE before `exit 2`.
    let flood = |fd: &str, then: &str| format!("set -e; head -c 3000000 /dev/zero {fd}; {then}");
    let run = |command: String| {
        let config = Config { stop: vec![], cwd: "/".into(), guards: vec![guard("Bash", &command)] };
        decide(&payload("run_command", json!({"CommandLine": "ls"})), Some(config)).0
    };
    let refused = run(flood(">&2", "echo 'private string' >&2; exit 2"));
    assert_eq!(refused["decision"], "deny");
    assert!(refused["reason"].as_str().unwrap().len() <= MAX_REASON * 4 + 3);
    // An answer on stdout past the cap can't be read: asked about, never taken as allow.
    assert_eq!(run(flood("", "exit 0"))["decision"], "force_ask");
}

#[test]
fn what_cant_be_read_is_asked_about() {
    let config = Config { stop: vec![], cwd: "/".into(), guards: vec![guard("", "exit 0")] };
    for (payload, config) in [
        (payload("run_command", json!({"CommandLine": "ls"})), None),
        (b"not json".to_vec(), Some(config.clone())),
        (br#"{"toolCall": {}}"#.to_vec(), Some(config.clone())),
        (payload("call_mcp_tool", json!({"Arguments": {}})), Some(config.clone())),
    ] {
        let v = decide(&payload, config).0;
        assert_eq!(v["decision"], "force_ask", "{v}");
        assert!(v["reason"].as_str().unwrap().starts_with("Muster couldn't check this call"), "{v}");
    }
    assert!(read_config("/nonexistent/antigravity-guards.json").is_none());
}

#[test]
fn agys_hook_file_runs_the_shim_longer_than_the_slowest_guard() {
    let config = Config { stop: vec![], cwd: "/w".into(), guards: vec![guard("Bash", "g"), Guard { timeout_s: 30, ..guard("Bash", "h") }] };
    let mut config = config;
    config.stop = vec![guard("", "end")];
    let v = hooks_json(Path::new("/opt/muster bin/muster"), Path::new("/data/s 1/antigravity-guards.json"), &config);
    let h = &v["muster-guards"]["PreToolUse"][0];
    assert_eq!(h["matcher"], AGY_MATCHER);
    assert_eq!(h["hooks"][0]["command"], "'/opt/muster bin/muster' hook antigravity guard '/data/s 1/antigravity-guards.json'");
    assert_eq!(h["hooks"][0]["timeout"], 40);
    assert_eq!(v["muster-guards"]["Stop"], json!([{
        "type": "command", "command": "'/opt/muster bin/muster' hook antigravity stop '/data/s 1/antigravity-guards.json'",
        "timeout": 15
    }]));
}

#[test]
fn stop_transcript_contains_the_current_turn_and_paired_results() {
    let path = Path::new("src/fixtures/antigravity_1.5.13/transcript_full.jsonl");
    let mut out = Vec::new();
    stop::transcript(path, &mut out).unwrap();
    let rows: Vec<Value> = serde_json::Deserializer::from_slice(&out)
        .into_iter().collect::<Result<_, _>>().unwrap();
    assert_eq!(rows.len(), 5);
    let blocks = |i: usize| &rows[i]["message"]["content"];
    assert_eq!(blocks(0), &json!([{"type":"text", "text":"Check beta"}]));
    assert_eq!(blocks(1)[0]["name"], "mcp__muster__whoami");
    assert_eq!(blocks(1)[0]["input"], json!({}));
    assert_eq!(blocks(1)[1]["name"], "Bash");
    assert_eq!(blocks(1)[1]["input"]["command"], "echo beta");
    for (i, end) in [(2, "alpha"), (3, "beta")] {
        assert_eq!(rows[i]["message"]["role"], "user");
        assert_eq!(blocks(i)[0]["type"], "tool_result");
        assert_eq!(blocks(i)[0]["tool_use_id"], blocks(1)[i-2]["id"]);
        assert!(blocks(i)[0]["content"].as_str().unwrap().ends_with(end));
    }
    assert_eq!(blocks(4), &json!([{"type":"text", "text":"Checked beta"}]));
}

#[test]
fn compact_transcript_decodes_arguments_and_recovers_truncated_fields() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("transcript.jsonl");
    let full = tmp.path().join("transcript_full.jsonl");
    let original = include_str!("../fixtures/antigravity_1.5.13/transcript_full.jsonl");
    std::fs::write(&full, original).unwrap();
    let mut rows: Vec<Value> = serde_json::Deserializer::from_str(original)
        .into_iter().collect::<Result<_, _>>().unwrap();
    for call in rows[3]["tool_calls"].as_array_mut().unwrap() {
        for arg in call["args"].as_object_mut().unwrap().values_mut() {
            *arg = json!(arg.to_string());
        }
    }
    let write = |rows: &[Value]| std::fs::write(&path, rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")).unwrap();
    let mut expected = Vec::new();
    stop::transcript(&full, &mut expected).unwrap();
    write(&rows);
    let mut output = Vec::new();
    stop::transcript(&path, &mut output).unwrap();
    assert_eq!(output, expected);
    rows[3]["truncated_fields"] = json!(["tool_calls"]);
    rows[3]["tool_calls"][0]["args"]["Arguments"] = json!("{...");
    write(&rows);
    output.clear();
    stop::transcript(&path, &mut output).unwrap();
    assert_eq!(output, expected);
    // A step the full log doesn't date has the compact one's time. The full log's own time wins.
    let mut undated: Vec<Value> = serde_json::Deserializer::from_str(original)
        .into_iter().collect::<Result<_, _>>().unwrap();
    undated[2]["created_at"] = json!("");
    undated[4].as_object_mut().unwrap().remove("created_at");
    undated[7]["created_at"] = json!("bogus");
    std::fs::write(&full, undated.iter().map(|s| format!("{s}\n")).collect::<String>()).unwrap();
    rows[4]["timestamp"] = rows[4]["created_at"].take();
    rows[5]["created_at"] = json!("2026-11-01T09:00:00Z");
    write(&rows);
    output.clear();
    stop::transcript(&path, &mut output).unwrap();
    assert_eq!(output, expected);
    rows.last_mut().unwrap()["step_index"] = json!(20);
    write(&rows);
    assert!(stop::transcript(&path, &mut Vec::new()).is_err());
}

#[test]
fn stop_rows_keep_the_times_of_the_steps() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("transcript_full.jsonl");
    let original: Vec<Value> = include_str!("../fixtures/antigravity_1.5.13/transcript_full.jsonl")
        .lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    // (Kind, time) of every row, after `change` edits the steps.
    let times = |change: &dyn Fn(&mut Vec<Value>)| {
        let mut steps = original.clone();
        change(&mut steps);
        std::fs::write(&path, steps.iter().map(|s| format!("{s}\n")).collect::<String>()).unwrap();
        let mut out = Vec::new();
        stop::transcript(&path, &mut out).unwrap();
        let rows: Vec<Value> = serde_json::Deserializer::from_slice(&out).into_iter().collect::<Result<_, _>>().unwrap();
        let kinds: Vec<_> = rows.iter().map(|r| (r["type"].as_str().unwrap(), r["message"]["content"][0]["type"].as_str().unwrap())).collect();
        assert_eq!(kinds, [("user", "text"), ("assistant", "tool_use"), ("user", "tool_result"), ("user", "tool_result"), ("assistant", "text")]);
        rows.iter().map(|r| r["timestamp"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
    };
    let at = |seconds: [u8; 5]| seconds.map(|s| format!("2026-11-01T00:01:{s:02}Z"));
    assert_eq!(times(&|_| {}), at([0, 1, 2, 3, 5]));
    // `timestamp` counts where there is no `created_at`.
    assert_eq!(times(&|steps| for s in steps.iter_mut() {
        let created = s.as_object_mut().unwrap().remove("created_at").unwrap();
        s["timestamp"] = created;
    }), at([0, 1, 2, 3, 5]));
    assert_eq!(times(&|steps| steps[3]["timestamp"] = json!("2026-11-01T09:00:00Z")), at([0, 1, 2, 3, 5]));
    // A step without a time has the last one seen, a skipped system step's too. Whatever else is
    // there never hides the turn from the guards.
    for none in [Value::Null, json!(""), json!("bogus"), json!("0001-01-01T00:00:00Z"), json!(7), json!({"seconds": 7})] {
        assert_eq!(times(&|steps| for i in [4, 7] { steps[i]["created_at"] = none.clone(); }), at([0, 1, 1, 3, 4]), "{none}");
        // Its own `timestamp` comes before any other step's time, on the first step and later ones.
        assert_eq!(times(&|steps| for i in [2, 4, 7] {
            steps[i]["timestamp"] = steps[i]["created_at"].take();
            steps[i]["created_at"] = none.clone();
        }), at([0, 1, 2, 3, 5]), "{none}");
        // The turn's own first time, never the turn before's.
        assert_eq!(times(&|steps| steps[2]["created_at"] = none.clone()), at([1, 1, 2, 3, 5]), "{none}");
    }
    let before = jiff::Timestamp::now().as_millisecond();
    let now = times(&|steps| for s in steps.iter_mut() { s.as_object_mut().unwrap().remove("created_at"); });
    let after = jiff::Timestamp::now().as_millisecond();
    for time in now {
        assert!((before..=after).contains(&time.parse::<jiff::Timestamp>().unwrap().as_millisecond()), "{time}");
    }
}
