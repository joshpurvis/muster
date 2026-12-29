//! Exercise Codex's unchanged hook command, stdin, durable forwarding and stdout.
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn hook(root: &Path, event: &str, payload: &Value, forward: bool) -> Vec<u8> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_muster"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("MUSTER_RUNTIME_DIR", root.join("run"))
        .env("MUSTER_DATA_DIR", root.join("data"))
        .env("MUSTER_PORT", "0")
        .env("MUSTER_SESSION_ID", "42")
        .args(["hook", "codex", event])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    if forward {
        command
            .env("MUSTER_URL", "http://127.0.0.1:0")
            .env("MUSTER_TOKEN", "fixture")
            .env("MUSTER_HOOK_DB", root.join("inbox.sqlite"));
    }
    let mut child = command.spawn().unwrap();
    child.stdin.take().unwrap().write_all(payload.to_string().as_bytes()).unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success());
    result.stdout
}

#[test]
fn forward_even_when_denied_and_guard_even_without_transport() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let session = root.join("data/sessions/42");
    fs::create_dir_all(&session).unwrap();
    let mut calls = include_str!("../src/fixtures/codex_0.180.0/hooks.jsonl")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap());
    let mut bash = calls.next().unwrap();
    bash["tool_input"]["command"] = json!(format!("echo {}private-example", "x".repeat(6000)));
    let stop = calls.nth(2).unwrap();
    assert!(hook(root, "PreToolUse", &bash, false).is_empty());
    let config = json!({"cwd":root,
        "guards":[{"matcher":"Bash","command":"grep -q private-example && { echo private >&2; exit 2; }","timeout_s":10}],
        "stop":[{"matcher":"","command":"echo unfinished >&2; exit 2","timeout_s":30}]});
    fs::write(session.join("codex-guards.json"), config.to_string()).unwrap();
    let expected = json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"private"}});
    for forward in [false, true] {
        let answer: Value = serde_json::from_slice(&hook(root, "PreToolUse", &bash, forward)).unwrap();
        assert_eq!(answer, expected);
    }
    let answer: Value = serde_json::from_slice(&hook(root, "Stop", &stop, true)).unwrap();
    assert_eq!(answer, json!({"decision":"block","reason":"unfinished"}));
    assert!(hook(root, "PostToolUse", &bash, true).is_empty());
    let db = rusqlite::Connection::open(root.join("inbox.sqlite")).unwrap();
    let mut stmt = db.prepare("SELECT event, payload FROM hooks ORDER BY id").unwrap();
    let rows: Vec<(String, String)> =
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].0, "PreToolUse");
    assert!(rows[0].1.contains("truncated") && !rows[0].1.contains("private-example"));
    assert_eq!(rows[1].0, "Stop");
    assert_eq!(serde_json::from_str::<Value>(&rows[1].1).unwrap(), stop);
    assert_eq!(rows[2].0, "PostToolUse");
}
