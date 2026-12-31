use super::*;

fn guard(matcher: &str, command: &str) -> Guard {
    Guard { matcher: matcher.into(), command: command.into(), timeout_s: 5 }
}

#[test]
fn guards_come_from_a_claude_settings_file() {
    let v = json!({"hooks": {
        "PreToolUse": [
            {"matcher": "Bash|WebFetch", "hooks": [{"type": "command", "command": "guard-a", "timeout": 10}]},
            {"matcher": "AskUserQuestion", "hooks": [{"command": "guard-b"}, {"type": "prompt", "command": "x"}, {"command": "  "}]},
        ],
        "Stop": [{"hooks": [{"command": "stop-guard"}]}],
    }});
    assert_eq!(from_claude_settings(&v, "PreToolUse"), vec![
        Guard { matcher: "Bash|WebFetch".into(), command: "guard-a".into(), timeout_s: 10 },
        Guard { matcher: "AskUserQuestion".into(), command: "guard-b".into(), timeout_s: DEFAULT_TIMEOUT_S },
    ]);
    assert_eq!(from_claude_settings(&v, "Stop")[0].command, "stop-guard");
    assert!(from_claude_settings(&json!({}), "PreToolUse").is_empty());
    assert!(from_claude_settings(&json!({"hooks": {"PreToolUse": "nonsense"}}), "PreToolUse").is_empty());
    let huge = json!({"hooks": {"PreToolUse": [{"matcher": "", "hooks": [{"command": "g", "timeout": 99999}]}]}});
    assert_eq!(from_claude_settings(&huge, "PreToolUse")[0].timeout_s, MAX_TIMEOUT_S);
}

#[test]
fn matchers_read_as_claude_code_reads_them() {
    for (m, tool, yes) in [
        ("Bash|WebFetch|WebSearch|Artifact|mcp__.*", "Bash", true),
        ("Bash|WebFetch|WebSearch|Artifact|mcp__.*", "mcp__other__send", true),
        ("Bash|WebFetch|WebSearch|Artifact|mcp__.*", "Write", false),
        ("mcp__muster__post_question|mcp__muster__post_pr", "mcp__muster__post_pr", true),
        ("mcp__muster__post_question|mcp__muster__post_pr", "mcp__muster__post_prs", false),
        ("Agent|Bash", "Bash", true),
        ("Agent|Bash", "Bashful", false),
        ("^(Edit|Write)$", "Write", true),
        ("", "anything", true),
        ("*", "anything", true),
        ("mcp__.*__post_.*", "mcp__muster__post_pr", true),
        ("mcp__.*__post_.*", "mcp__muster__reply", false),
        // Other regular-expression syntax runs the guard: it checks the tool itself.
        ("Notebook[A-Z]+", "Bash", true),
        ("^mcp__(alpha|beta)__send$", "mcp__alpha__send", true),
        // A comma list, as some settings files write it.
        ("Bash, WebFetch", "WebFetch", true),
        ("Bash, WebFetch", "Write", false),
    ] {
        assert_eq!(matches(m, tool), yes, "{m} {tool}");
    }
}

#[test]
fn card_writer_marks_rewrites_and_collects_every_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let tool = "mcp__muster__post_pr";
    let config = Config {
        cwd: dir.path().to_string_lossy().into(),
        guards: vec![
            guard(tool, "cat > rewrite.json; echo 'Check wording' >&2; exit 2"),
            guard(tool, "echo '{\"hookSpecificOutput\":{\"permissionDecision\":\"ask\",\"permissionDecisionReason\":\"Confirm example\"}}'"),
        ],
        ..Default::default()
    };
    let fields = json!({"summary":"Updated the receipt."});
    assert_eq!(card_problems(&config, tool, &fields), ["Check wording", "Confirm example"]);
    let input: Value = serde_json::from_slice(&std::fs::read(dir.path().join("rewrite.json")).unwrap()).unwrap();
    assert_eq!(input["muster_card_writer"], true);
    assert_eq!(input["tool_input"], fields);
}

#[test]
fn mcp_card_guard_settings_only_allow_missing_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("settings.json");
    assert_eq!(mcp_guards(&file, false), Some(vec![]));
    assert!(mcp_guards(&file, true).is_none());
    assert!(mcp_guards(dir.path(), false).is_none());
    std::os::unix::fs::symlink(dir.path().join("missing"), &file).unwrap();
    assert!(mcp_guards(&file, false).is_none());
}

#[test]
fn card_guards_fail_closed_on_spawn_exit_and_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let tool = "mcp__muster__post_card";
    // A card an agent posts, and card-writer's words for one.
    for writer in [false, true] {
        let mut config = Config {
            cwd: dir.path().join("removed").to_string_lossy().into_owned(),
            guards: vec![guard(tool, "exit 0")],
            ..Default::default()
        };
        let errors = check_card(&config, tool, &json!({}), writer);
        assert!(errors[0].contains("could not start"), "{errors:?}");
        config.cwd = dir.path().to_string_lossy().into_owned();
        config.guards = vec![
            guard(tool, "exit 1"),
            guard(tool, "kill -9 $$"),
            guard(tool, "/nonexistent/guard"),
            Guard { timeout_s: 1, ..guard(tool, "sleep 30") },
            guard(tool, "exit 0"),
        ];
        let errors = check_card(&config, tool, &json!({}), writer);
        assert_eq!(errors.len(), 4, "{errors:?}");
        assert!(errors[..3].iter().all(|e| e.contains("failed")) && errors[3].contains("timed out"), "{errors:?}");
    }
}

#[test]
fn mcp_card_guard_pipe_read_errors_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let pipe = read_pipe(Some(std::fs::File::open(dir.path()).unwrap())).unwrap();
    assert!(pipe.recv().unwrap().is_err());
}

#[test]
fn strict_guard_reads_reject_overflow_and_errors_after_complete_json() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("settings");
    let mut data = serde_json::to_vec(&Config::default()).unwrap();
    data.resize(MAX_CONFIG, b' ');
    std::fs::write(&file, &data).unwrap();
    assert_eq!(read_config(&file), Some(Config::default()));
    data.push(b' ');
    std::fs::write(&file, &data).unwrap();
    assert!(read_config(&file).is_none());
    data.resize(4 << 20, b' ');
    std::fs::write(&file, &data).unwrap();
    assert!(checked_settings(&file, true).is_some());
    data.push(b' ');
    std::fs::write(&file, &data).unwrap();
    assert!(checked_settings(&file, true).is_none());
    let failing = (&b"{}"[..]).chain(std::fs::File::open(dir.path()).unwrap());
    assert!(crate::paths::read_capped(failing, 10).is_none());
}

#[test]
fn every_transcript_row_has_a_utc_time() {
    let row = |at: &RowTime| {
        let mut out = Vec::new();
        message(&mut out, "user", at, vec![json!({"type": "text", "text": "hello"})]).unwrap();
        let row: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!((&row["type"], &row["message"]["role"]), (&json!("user"), &json!("user")));
        row["timestamp"].as_str().unwrap().to_owned()
    };
    // Its own time, as written. A row without one, or with something else there, has the last one's.
    let mut at = RowTime::new([]);
    for (says, has) in [
        (json!("2026-12-30T17:56:50Z"), "2026-12-30T17:56:50Z"),
        (Value::Null, "2026-12-30T17:56:50Z"),
        (json!("2026-12-30T17:56:51.120Z"), "2026-12-30T17:56:51.120Z"),
        (json!(""), "2026-12-30T17:56:51.120Z"),
        (json!("yesterday"), "2026-12-30T17:56:51.120Z"),
        (json!("2026-12-30T17:56:52"), "2026-12-30T17:56:51.120Z"),
        (json!(1_798_653_410), "2026-12-30T17:56:51.120Z"),
        (json!("2026-12-30T19:56:53+02:00"), "2026-12-30T17:56:53Z"),
    ] {
        at.see(utc(&says));
        assert_eq!(row(&at), has, "{says}");
    }
    // Before the first time a turn gives, that one: never later than the rows after it.
    let times = [Value::Null, json!("2026-12-30T17:56:50Z"), json!("2026-12-30T17:56:59Z")];
    assert_eq!(row(&RowTime::new(times.iter().map(utc))), "2026-12-30T17:56:50Z");
    let before = jiff::Timestamp::now().as_millisecond();
    let now = row(&RowTime::new([None]));
    assert!(now.len() == "2026-12-30T17:56:50.123Z".len() && now.ends_with('Z'), "{now}");
    let now = now.parse::<jiff::Timestamp>().unwrap().as_millisecond();
    assert!((before..=jiff::Timestamp::now().as_millisecond()).contains(&now));
}

#[test]
fn row_times_are_ones_every_guard_can_read() {
    let read = |text: &str| utc(&json!(text));
    for same in ["2026-12-30T17:56:50Z", "2026-12-30T17:56:59.000Z", "2026-12-30T17:56:50.120Z", "2026-12-30T17:56:50.123456789Z"] {
        assert_eq!(read(same).as_deref(), Some(same));
    }
    // Python's datetime takes no second 60, in UTC or with an offset.
    for (leap, as_read) in [
        ("2026-12-31T23:59:60Z", "2026-12-31T23:59:59Z"),
        ("2026-12-31T23:59:60+00:00", "2026-12-31T23:59:59Z"),
        ("2026-12-31T23:59:60.250Z", "2026-12-31T23:59:59.250Z"),
        ("2026-12-31T23:59:60.250+00:00", "2026-12-31T23:59:59.250Z"),
        ("20261231T235960Z", "2026-12-31T23:59:59Z"),
    ] {
        assert_eq!(read(leap).as_deref(), Some(as_read), "{leap}");
    }
    assert_eq!(read("2026-12-30t17:56:50z").as_deref(), Some("2026-12-30T17:56:50Z"));
    assert_eq!(read("2026-12-30T19:56:50.5+02:00").as_deref(), Some("2026-12-30T17:56:50.5Z"));
    for none in ["2026-12-30T17:56:61Z", "2026-12-30T17:60:00Z", "2026-02-30T17:56:50Z", "2026-12-30", "0001-01-01T00:00:00Z", "1970-01-01T00:00:00Z"] {
        assert_eq!(read(none), None, "{none}");
    }
}

/// The backend's own card checks, in a backend that inherited nothing but a parent's id. The hooks
/// of a spawned session do pass theirs on: tests/guard_reports.rs `guards_inherit_the_parent_session`.
#[test]
fn a_backends_card_guards_never_see_a_stale_parent() {
    let Some(dir) = std::env::var_os("MUSTER_TEST_STALE_PARENT") else {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        let command = "echo \"parent ${MUSTER_PARENT_SESSION_ID-none}\" >&2; exit 2";
        std::fs::write(&settings, json!({"hooks": {"PreToolUse": [{"hooks": [{"command": command}]}]}}).to_string()).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env_clear().env("PATH", "/usr/bin:/bin").env("HOME", dir.path())
            .env("MUSTER_RUNTIME_DIR", dir.path().join("run")).env("MUSTER_DATA_DIR", dir.path().join("data"))
            .env("MUSTER_TEST_STALE_PARENT", dir.path()).env("MUSTER_ANTIGRAVITY_GUARDS", settings)
            .env("MUSTER_PARENT_SESSION_ID", "99")
            .output().unwrap();
        assert!(output.status.success(), "{output:?}");
        return;
    };
    let said = || mcp_card_problems(crate::model::SessionKind::Codex, Path::new(&dir), "post_card", &json!({"title": "Sample card"}));
    assert_eq!(said(), ["parent 99"], "the guard reads what this process has");
    // What the backend does first at its start.
    crate::account_profiles::take_inherited_env();
    assert_eq!(said(), ["parent none"]);
}
