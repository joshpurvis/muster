//! `muster reload` against a real backend and terminal host. Every call gets the test's own
//! runtime and data dirs and a free port (AGENTS.md), so it never reaches the user's.
//! The host beside `muster` comes from the workspace: `cargo test --workspace` builds it.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

struct Muster {
    root: tempfile::TempDir,
    backend: Child,
}

fn command(root: &std::path::Path, args: &[&str], env: &[(&str, &str)]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_muster"));
    c.args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("SHELL", "/bin/sh")
        .env("HOME", root)
        .env("MUSTER_RUNTIME_DIR", root.join("run"))
        .env("MUSTER_DATA_DIR", root.join("data"))
        .env("MUSTER_PORT", "0")
        .env("MUSTER_ISOLATION", "off")
        .env("MUSTER_NO_NOTIFY", "1")
        .envs(env.iter().copied())
        .stdin(Stdio::null());
    c
}

impl Muster {
    fn start() -> Self {
        let host = std::path::Path::new(env!("CARGO_BIN_EXE_muster")).with_file_name("muster-terminal-host");
        assert!(host.exists(), "no {}: run `cargo test --workspace` (or `cargo build --workspace`)", host.display());
        let root = tempfile::tempdir().unwrap();
        let log = std::fs::File::create(root.path().join("backend.log")).unwrap();
        let backend = command(root.path(), &["daemon", "--foreground"], &[])
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        let m = Self { root, backend };
        let end = Instant::now() + Duration::from_secs(20);
        while m.discovery().is_none_or(|d| !answers(&d)) {
            assert!(Instant::now() < end, "{}", std::fs::read_to_string(m.root.path().join("backend.log")).unwrap());
            std::thread::sleep(Duration::from_millis(50));
        }
        m
    }

    fn discovery(&self) -> Option<Value> {
        serde_json::from_slice(&std::fs::read(self.root.path().join("run/daemon.json")).ok()?).ok()
    }

    fn reload(&self, env: &[(&str, &str)]) -> Output {
        command(self.root.path(), &["reload"], env).output().unwrap()
    }
}

impl Drop for Muster {
    fn drop(&mut self) {
        // The backend a reload started and the terminal host aren't children of this test.
        let _ = command(self.root.path(), &["stop"], &[]).output();
        let _ = self.backend.kill();
        let _ = self.backend.wait();
    }
}

/// Does the backend `d` names answer `GET /api/health`?
fn answers(d: &Value) -> bool {
    let port = d["port"].as_u64().unwrap() as u16;
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) else { return false };
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    write!(s, "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").unwrap();
    let mut reply = String::new();
    let _ = s.read_to_string(&mut reply);
    reply.starts_with("HTTP/1.1 200")
}

#[test]
fn a_reload_with_ports_the_next_backend_cant_use_leaves_this_one_running() {
    let mut m = Muster::start();
    let before = m.discovery().unwrap();
    let port = before["port"].to_string();
    let panels = before["panel_port"].to_string();
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = other.local_addr().unwrap().port().to_string();
    for (var, value, why) in [
        ("MUSTER_PANEL_PORT", "abc", "not a valid port"),
        ("MUSTER_PANEL_PORT", "70000", "not a valid port"),
        ("MUSTER_PANEL_PORT", port.as_str(), "the application's own port"),
        ("MUSTER_PANEL_PORT", busy.as_str(), "can't be used"),
        ("MUSTER_PORT", "abc", "not a valid port"),
        ("MUSTER_PORT", busy.as_str(), "pinned to"),
    ] {
        let out = m.reload(&[(var, value)]);
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && said.contains("nothing was stopped") && said.contains(why), "{var}={value}: {said}");
        assert!(m.backend.try_wait().unwrap().is_none(), "{var}={value} stopped the backend");
        assert_eq!(m.discovery().unwrap(), before, "{var}={value}");
        assert!(answers(&before), "{var}={value}");
    }
    // The port the panels are on now is free by the time the next backend needs it.
    let out = m.reload(&[("MUSTER_PANEL_PORT", &panels)]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let after = m.discovery().unwrap();
    assert_ne!(after["pid"], before["pid"]);
    assert_eq!((&after["port"], &after["panel_port"]), (&before["port"], &before["panel_port"]));
    assert!(answers(&after));
}
