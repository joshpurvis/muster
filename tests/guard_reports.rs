//! What the hook commands of Antigravity and Codex report about their guards, from the real binary
//! to a listener standing in for the backend, and what happens without one.
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const CODEX_BASH: usize = 0;

/// Run `muster hook <args>` as session 42 of a throwaway installation.
fn hook(root: &Path, args: &[&str], url: Option<&str>, payload: &Value) -> Vec<u8> {
    let output = start(root, args, url, payload).wait_with_output().unwrap();
    assert!(output.status.success());
    output.stdout
}

fn start(root: &Path, args: &[&str], url: Option<&str>, payload: &Value) -> Child {
    send(command(root, args, url), payload)
}

fn command(root: &Path, args: &[&str], url: Option<&str>) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_muster"));
    command.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("MUSTER_RUNTIME_DIR", root.join("run"))
        .env("MUSTER_DATA_DIR", root.join("data"))
        .env("MUSTER_PORT", "0")
        .env("MUSTER_SESSION_ID", "42")
        // Callbacks go to a file here, so the listener hears only the guards.
        .env("MUSTER_HOOK_DB", root.join("inbox.sqlite"))
        .args(["hook"]).args(args)
        .stdin(Stdio::piped()).stdout(Stdio::piped());
    if let Some(url) = url { command.env("MUSTER_URL", url).env("MUSTER_TOKEN", "fixture"); }
    command
}

fn send(mut command: Command, payload: &Value) -> Child {
    let mut child = command.spawn().unwrap();
    child.stdin.take().unwrap().write_all(payload.to_string().as_bytes()).unwrap();
    child
}

/// The next request, answered with `status`: its path, session token and body.
fn next(listener: &TcpListener, status: u16) -> (String, String, Value) {
    let (mut stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut got = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        let n = stream.read(&mut chunk).unwrap();
        assert!(n > 0, "the request ended early");
        got.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&got).into_owned();
        let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
        let header = |name: &str| head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix(name).map(|v| v.trim().to_string())).unwrap();
        if body.len() < header("content-length:").parse().unwrap() { continue }
        let path = head.split(' ').nth(1).unwrap().to_string();
        let answer = (path, header("authorization:"), serde_json::from_str(body).unwrap());
        write!(stream, "HTTP/1.1 {status} OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}").unwrap();
        return answer;
    }
}

fn quiet(listener: &TcpListener) {
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err(), "nothing to report");
    listener.set_nonblocking(false).unwrap();
}

/// A guard list where `command` checks every tool call and the end of every turn.
fn install(root: &Path, command: &str) {
    install_all(root, &[command]);
}

fn install_all(root: &Path, commands: &[&str]) {
    let session = root.join("data/sessions/42");
    std::fs::create_dir_all(&session).unwrap();
    let guards: Vec<Value> = commands.iter().map(|command| json!({"matcher": "*", "command": command, "timeout_s": 5})).collect();
    let config = json!({"cwd": root, "guards": guards, "stop": guards}).to_string();
    for name in ["codex-guards.json", "antigravity-guards.json"] { std::fs::write(session.join(name), &config).unwrap(); }
}

fn codex_call(line: usize) -> Value {
    serde_json::from_str(include_str!("../src/fixtures/codex_0.180.0/hooks.jsonl").lines().nth(line).unwrap()).unwrap()
}
fn agy_call(name: &str, args: Value) -> Value {
    json!({"toolCall": {"id": "1", "name": name, "args": args}, "conversationId": "alpha", "cwd": "/elsewhere"})
}

const REFUSE: &str = "echo 'Name the tests.' >&2; exit 2";

#[test]
fn a_refusal_is_reported_and_so_is_the_first_pass_after_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let guards = root.join("data/sessions/42/antigravity-guards.json");
    let agy = ["antigravity", "guard", guards.to_str().unwrap()];
    let bash = agy_call("run_command", json!({"CommandLine": "ls"}));
    for (args, payload) in [(&["codex", "PreToolUse"][..], codex_call(CODEX_BASH)), (&agy[..], bash)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let run = |command: &str, status: Option<u16>| {
            install(root, command);
            std::thread::scope(|s| {
                let heard = status.map(|status| s.spawn({ let listener = &listener; move || next(listener, status) }));
                let answer = String::from_utf8(hook(root, args, Some(&url), &payload)).unwrap();
                (answer, heard.map(|h| h.join().unwrap()))
            })
        };
        // A pass with no refusal before it is nobody's business.
        run("exit 0", None);
        quiet(&listener);
        let (answer, heard) = run(REFUSE, Some(200));
        assert!(answer.contains("deny") && answer.contains("Name the tests."), "{answer}");
        assert_eq!(heard.unwrap(), ("/hook/guard_denied".into(), "bearer fixture".into(),
            json!({"tool": "Bash", "target": null, "cwd": root, "said": ["Name the tests."]})));
        // The backend didn't take the first one, so the next pass says it again, and then no more.
        for status in [503, 200] {
            let (answer, heard) = run("exit 0", Some(status));
            assert!(!answer.contains("deny"), "{answer}");
            let (path, _, body) = heard.unwrap();
            assert_eq!((path.as_str(), body), ("/hook/guard_passed", json!({"tool": "Bash"})));
        }
        run("exit 0", None);
        quiet(&listener);
    }
}

#[test]
fn a_refused_card_names_what_it_was_about_and_asking_the_human_is_no_refusal() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let guards = root.join("data/sessions/42/antigravity-guards.json");
    let args = ["antigravity", "guard", guards.to_str().unwrap()];
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let call = agy_call("call_mcp_tool", json!({"ServerName": "muster", "ToolName": "post_pr",
        "Arguments": {"repo": "bakery/notebook", "number": 12, "summary": "private words"}}));
    install(root, REFUSE);
    let (_, _, body) = std::thread::scope(|s| {
        let heard = s.spawn(|| next(&listener, 200));
        hook(root, &args, Some(&url), &call);
        heard.join().unwrap()
    });
    assert_eq!(body, json!({"tool": "mcp__muster__post_pr", "target": "bakery/notebook#12", "cwd": root, "said": ["Name the tests."]}));
    // The backend sees Muster's own tools succeed by itself.
    install(root, "exit 0");
    hook(root, &args, Some(&url), &call);
    install(root, r#"echo '{"hookSpecificOutput":{"permissionDecision":"ask"}}'"#);
    let answer = hook(root, &args, Some(&url), &agy_call("run_command", json!({"CommandLine": "ls"})));
    assert!(String::from_utf8(answer).unwrap().contains("force_ask"));
    quiet(&listener);
}

#[test]
fn a_held_turn_is_reported_as_the_stop_tool() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let transcript = root.join("transcript_full.jsonl");
    std::fs::write(&transcript, include_bytes!("../src/fixtures/antigravity_1.5.13/transcript_full.jsonl")).unwrap();
    let guards = root.join("data/sessions/42/antigravity-guards.json");
    let agy = json!({"conversationId": "alpha", "cwd": root, "transcriptPath": transcript, "continuationActive": false});
    for (args, payload) in [(&["codex", "Stop"][..], codex_call(3)), (&["antigravity", "stop", guards.to_str().unwrap()][..], agy)] {
        for (command, path) in [(REFUSE, "/hook/guard_denied"), ("exit 0", "/hook/guard_passed")] {
            install(root, command);
            let (got, _, body) = std::thread::scope(|s| {
                let heard = s.spawn(|| next(&listener, 200));
                hook(root, args, Some(&url), &payload);
                heard.join().unwrap()
            });
            assert_eq!((got.as_str(), &body["tool"]), (path, &json!("Stop")), "{args:?}");
        }
    }
}

/// Each guard logs its own refusal, so the backend must know them apart.
#[test]
fn each_guards_reason_is_reported_and_the_agent_reads_one() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let guards = root.join("data/sessions/42/antigravity-guards.json");
    let agy = ["antigravity", "guard", guards.to_str().unwrap()];
    let long = format!("echo '{}' >&2; exit 2", "x".repeat(30_000));
    install_all(root, &[REFUSE, "exit 0", "echo 'Too long.' >&2; exit 2", &long]);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    for (args, payload) in [(&["codex", "PreToolUse"][..], codex_call(CODEX_BASH)), (&agy[..], agy_call("run_command", json!({"CommandLine": "ls"})))] {
        let (answer, (_, _, body)) = std::thread::scope(|s| {
            let heard = s.spawn(|| next(&listener, 200));
            (String::from_utf8(hook(root, args, Some(&url), &payload)).unwrap(), heard.join().unwrap())
        });
        assert!(answer.contains("Name the tests. Too long. xxx"), "{answer}");
        let said = body["said"].as_array().unwrap();
        assert_eq!((said.len(), &said[0], &said[1]), (3, &json!("Name the tests."), &json!("Too long.")));
        // Cut, and marked as cut, so that a whole report stays small.
        assert!(said[2].as_str().unwrap().ends_with('…') && body.to_string().len() < 16 * 1024);
    }
}

/// The decision is the same with no backend and with one that is gone.
#[test]
fn a_missing_backend_changes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    install(root, REFUSE);
    let guards = root.join("data/sessions/42/antigravity-guards.json");
    let agy = ["antigravity", "guard", guards.to_str().unwrap()];
    let gone = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let bash = agy_call("run_command", json!({"CommandLine": "ls"}));
    for (args, payload) in [(&["codex", "PreToolUse"][..], codex_call(CODEX_BASH)), (&agy[..], bash)] {
        let expected = hook(root, args, None, &payload);
        assert!(String::from_utf8_lossy(&expected).contains("Name the tests."));
        for url in [format!("http://{gone}"), "nonsense".into()] {
            assert_eq!(hook(root, args, Some(&url), &payload), expected, "{url}");
        }
    }
}

/// A backend that takes the report and never answers. The agent has its decision before that, and the
/// guard process leaves without an answer, 250 ms later at most.
///
/// Only what comes after the decision is timed: starting the program and running the guard aren't.
/// Other work on the machine can only add to it, so one run in time shows the limit, and a limit of
/// the connection's own (1.5 s) would let none be.
#[test]
fn a_backend_that_never_answers_holds_nobody_up() {
    const LIMIT: Duration = Duration::from_millis(250);
    const SLACK: Duration = Duration::from_millis(150);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    install(root, REFUSE);
    let guards = root.join("data/sessions/42/antigravity-guards.json");
    let agy = ["antigravity", "guard", guards.to_str().unwrap()];
    let bash = agy_call("run_command", json!({"CommandLine": "ls"}));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    for (args, payload) in [(&["codex", "PreToolUse"][..], codex_call(CODEX_BASH)), (&agy[..], bash)] {
        let mut best = Duration::MAX;
        for _ in 0..10 {
            let mut child = start(root, args, Some(&url), &payload);
            let mut answer = String::new();
            BufReader::new(child.stdout.take().unwrap()).read_line(&mut answer).unwrap();
            let decided = Instant::now();
            assert!(answer.contains("Name the tests."), "{answer}");
            // Held open until the process is gone.
            let (mut held, _) = listener.accept().unwrap();
            assert!(child.wait().unwrap().success());
            best = best.min(decided.elapsed());
            let mut request = String::new();
            let _ = held.read_to_string(&mut request);
            assert!(request.starts_with("POST /hook/guard_denied "), "{request}");
            if best < LIMIT + SLACK { break }
        }
        assert!(best < LIMIT + SLACK, "{args:?} stayed {best:?}");
    }
}

/// Guards tell a session another one started by `MUSTER_PARENT_SESSION_ID`, on every road to them.
#[test]
fn guards_inherit_the_parent_session() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    install(root, "cat > /dev/null; echo \"${MUSTER_PARENT_SESSION_ID-none}\" >> parents");
    let transcript = root.join("transcript_full.jsonl");
    std::fs::write(&transcript, include_bytes!("../src/fixtures/antigravity_1.5.13/transcript_full.jsonl")).unwrap();
    let guards = root.join("data/sessions/42/antigravity-guards.json");
    let guards = guards.to_str().unwrap();
    let card = agy_call("call_mcp_tool", json!({"ServerName": "muster", "ToolName": "post_card", "Arguments": {"title": "Sample card"}}));
    let stop = json!({"conversationId": "alpha", "cwd": root, "transcriptPath": transcript, "continuationActive": false});
    for (args, payload) in [
        (&["codex", "PreToolUse"][..], codex_call(CODEX_BASH)),
        // A card's guards get a short list of variables.
        (&["codex", "PreToolUse"][..], codex_call(1)),
        (&["codex", "PreToolUse"][..], codex_call(2)),
        (&["codex", "Stop"][..], codex_call(3)),
        (&["antigravity", "guard", guards][..], agy_call("run_command", json!({"CommandLine": "ls"}))),
        (&["antigravity", "guard", guards][..], card),
        (&["antigravity", "stop", guards][..], stop),
    ] {
        for parent in [Some("7"), None] {
            let mut child = command(root, args, None);
            if let Some(parent) = parent { child.env("MUSTER_PARENT_SESSION_ID", parent); }
            let output = send(child, &payload).wait_with_output().unwrap();
            assert!(output.status.success());
            let seen = std::fs::read_to_string(root.join("parents")).unwrap();
            assert!(!seen.is_empty() && seen.lines().all(|line| line == parent.unwrap_or("none")), "{args:?} {payload}: {seen}");
            std::fs::remove_file(root.join("parents")).unwrap();
        }
    }
}
