//! Exercise Codex's unchanged hook command, stdin, durable forwarding and stdout.
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn command(root: &Path, event: &str) -> Command {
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
    command
}

fn hook(root: &Path, event: &str, payload: &Value, forward: bool) -> Vec<u8> {
    let mut command = command(root, event);
    if forward {
        command
            .env("MUSTER_URL", "http://127.0.0.1:0")
            .env("MUSTER_TOKEN", "fixture")
            .env("MUSTER_HOOK_DB", root.join("inbox.sqlite"));
    }
    run(command, payload.to_string().as_bytes())
}

fn run(mut command: Command, input: &[u8]) -> Vec<u8> {
    let mut child = command.spawn().unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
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
    let mut observation = stop;
    observation.as_object_mut().unwrap().remove("last_assistant_message");
    observation["guard_blocked"] = json!(true);
    assert_eq!(serde_json::from_str::<Value>(&rows[1].1).unwrap(), observation);
    assert_eq!(rows[2].0, "PostToolUse");
}

/// A guard that looks for the start of the turn, as one checking for new files does.
#[test]
fn a_stop_guard_reads_when_the_turn_ran() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let session = root.join("data/sessions/42");
    fs::create_dir_all(&session).unwrap();
    fs::write(
        root.join("check.py"),
        r#"import json, sys
from datetime import datetime, timezone
rows = [json.loads(line) for line in open(json.load(sys.stdin)["transcript_path"])]
times = [datetime.fromisoformat(r["timestamp"].replace("Z", "+00:00")) for r in rows]
age = (datetime.now(timezone.utc) - times[0]).total_seconds()
print(json.dumps({"decision": "block", "reason": f"{len(rows)} {rows[0]['timestamp'] if age > 60 else 'now'}"}))
"#,
    )
    .unwrap();
    let config = json!({"cwd":root,"guards":[],"stop":[{"matcher":"","command":"python3 -I check.py","timeout_s":30}]});
    fs::write(session.join("codex-guards.json"), config.to_string()).unwrap();
    let mut stop: Value =
        serde_json::from_str(include_str!("../src/fixtures/codex_0.180.0/hooks.jsonl").lines().nth(3).unwrap()).unwrap();
    let rollout = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/fixtures/codex_0.180.0/turn.jsonl");
    let leap = root.join("leap.jsonl");
    fs::write(&leap, fs::read_to_string(&rollout).unwrap().replace(":50.", ":60.")).unwrap();
    for (path, reason) in [
        (json!(rollout), "6 2026-12-29T18:10:50.738Z"),
        (json!(leap), "6 2026-12-29T18:10:59.738Z"),
        (Value::Null, "1 now"),
    ] {
        stop["transcript_path"] = path;
        let answer: Value = serde_json::from_slice(&hook(root, "Stop", &stop, false)).unwrap();
        assert_eq!(answer, json!({"decision":"block","reason":reason}));
    }
}

fn install(root: &Path, commands: &[&str]) {
    let session = root.join("data/sessions/42");
    fs::create_dir_all(&session).unwrap();
    let guards: Vec<_> = commands.iter().map(|c| json!({"matcher":"*","command":c,"timeout_s":30})).collect();
    fs::write(session.join("codex-guards.json"), json!({"cwd":root,"guards":guards}).to_string()).unwrap();
}

#[test]
fn full_stdin_limit_is_checked_before_parsing() {
    let temp = tempfile::tempdir().unwrap();
    install(temp.path(), &["exit 0"]);
    let mut input =
        include_str!("../src/fixtures/codex_0.180.0/hooks.jsonl").lines().next().unwrap().as_bytes().to_vec();
    input.resize(8 << 20, b' ');
    assert!(run(command(temp.path(), "PreToolUse"), &input).is_empty());
    input.push(b' ');
    let answer: Value = serde_json::from_slice(&run(command(temp.path(), "PreToolUse"), &input)).unwrap();
    assert_eq!(answer["hookSpecificOutput"]["permissionDecision"], "deny");
}

fn delayed_forwarding(call: usize, guards: &[&str], reason: &str) {
    use std::time::{Duration, Instant};
    let temp = tempfile::tempdir().unwrap();
    install(temp.path(), guards);
    let input = include_str!("../src/fixtures/codex_0.180.0/hooks.jsonl").lines().nth(call).unwrap();
    // Leave the request unanswered. A telemetry-first hook would spend 1.5s
    // waiting for the status line before starting the seven-second check.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cmd = command(temp.path(), "PreToolUse");
    cmd.env("MUSTER_URL", format!("http://{}", listener.local_addr().unwrap())).env("MUSTER_TOKEN", "fixture");
    let start = Instant::now();
    let answer: Value = serde_json::from_slice(&run(cmd, input.as_bytes())).unwrap();
    assert!(start.elapsed() < Duration::from_secs(10), "hook took {:?}", start.elapsed());
    listener.set_nonblocking(true).unwrap();
    listener.accept().expect("telemetry was attempted");
    assert_eq!(answer["hookSpecificOutput"]["permissionDecision"], "deny");
    assert_eq!(answer["hookSpecificOutput"]["permissionDecisionReason"], reason);
}

#[test]
fn slow_telemetry_cannot_starve_a_guard() {
    delayed_forwarding(0, &["sleep 7; echo refused >&2; exit 2", "sleep 7"], "refused");
}

#[test]
fn card_timeout_with_delayed_forwarding_still_refuses_within_ten_seconds() {
    delayed_forwarding(1, &["sleep 30", "exit 0"], "a card guard timed out");
}
