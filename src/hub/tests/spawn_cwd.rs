//! MCP `spawn_session`'s `cwd` through the real hub and store: the folder the terminal host is
//! asked to start each kind of session in, and the one recorded. (What `cwd` takes:
//! src/mcp/tests/spawn_cwd.rs.)

use std::sync::atomic::Ordering;

use super::*;
use crate::mcp::{McpState, backend::HubBackend};
use crate::terminal::testing::{mark_exited, serving_host};
use crate::worktree::testing::Repos;
use serde_json::{Value, json};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_runs_restarts_and_is_recorded_in_the_folder_it_was_given() {
    let t = Repos::new("hub-cwd");
    let repo = t.repo("repo");
    let wt = t.worktree(&repo, "repo/.claude/worktrees/build");
    let cwd = wt.to_str().unwrap();
    let (host, _directory, received) = serving_host("hub-cwd");
    received.launches.store(true, Ordering::SeqCst);
    // Session 2 is the caller: the named agent ada, a lead, in workspace 1 (not the repository's).
    let hub = agent_fixture_with(Some(host));
    let ada = hub.agents.by_session(2).unwrap();
    hub.agents.update(&hub.store, ada.id, |a| a.lead = true).unwrap();
    hub.add_workspace(repo.to_string_lossy().into_owned(), None).await.unwrap();
    crate::agy_switch::set(&hub, true, true).unwrap();
    let st = McpState::new(HubBackend(hub.clone()));
    let tool = async |caller, name, args: Value| {
        let out = crate::mcp::tools::call_tool(&st, caller, name, &args).await.unwrap();
        assert!(!out.is_error, "{name}: {}", out.text);
        serde_json::from_str::<Value>(&out.text).unwrap()
    };

    let mut codex = 0;
    for kind in ["claude", "codex", "antigravity", "shell"] {
        let out = tool(2, "spawn_session", json!({"kind": kind, "cwd": cwd})).await;
        let id = out["session"]["id"].as_u64().unwrap() as SessionId;
        let spec = received.spawns.lock().iter().rfind(|s| s.run.id == id).cloned().unwrap();
        assert_eq!(spec.cwd, wt, "{kind}: the process's working directory");
        if kind == "codex" {
            codex = id;
            // Codex's writable workspace is its working directory: nothing may name another.
            assert!(spec.args.windows(2).any(|w| w == ["--sandbox", "workspace-write"]), "{:?}", spec.args);
            assert!(!spec.args.iter().any(|a| ["-C", "--cd", "--add-dir"].contains(&a.as_str()) || a.contains("writable_roots")), "{:?}", spec.args);
        }
        assert_eq!(hub.session(id).unwrap().cwd, cwd, "{kind}");
        let saved = hub.store.load_sessions().unwrap().into_iter().find(|s| s.info.id == id).unwrap().info;
        assert_eq!((saved.cwd.as_str(), saved.channel_id), (cwd, 1), "{kind}: saved");
        assert_eq!(tool(id, "whoami", json!({})).await["cwd"], cwd, "{kind}");
        let list = tool(2, "list_sessions", json!({})).await;
        assert_eq!(list.as_array().unwrap().iter().find(|s| s["id"] == id).unwrap()["cwd"], cwd, "{kind}");
    }

    // A restart keeps the folder...
    let stop = |id| {
        let terminal = hub.pty(id).unwrap();
        mark_exited(&terminal);
        hub.pty_exited(id, terminal.generation, 0);
        hub.set_pty(id, hub.inner.lock().sessions.get_mut(&id).unwrap(), None);
    };
    let runs = || received.spawns.lock().iter().filter(|s| s.run.id == codex).map(|s| s.cwd.clone()).collect::<Vec<_>>();
    stop(codex);
    hub.restart_session(codex).await.unwrap();
    assert_eq!(runs(), [wt.clone(), wt.clone()]);
    // ...but never follows a link put in its place, which would move Codex's sandbox with it.
    stop(codex);
    let (kept, secret) = (t.0.join("kept"), t.dir("secret"));
    std::fs::rename(&wt, &kept).unwrap();
    std::os::unix::fs::symlink(&secret, &wt).unwrap();
    let e = format!("{:#}", hub.restart_session(codex).await.unwrap_err());
    assert!(e.contains("now leads to") && e.contains("secret"), "{e}");
    // Nor does a first start whose folder was swapped after the check.
    let sessions = hub.sessions().len();
    let mut req: SpawnSession = serde_json::from_value(json!({"channel_id": 1, "kind": "codex", "parent_id": 2})).unwrap();
    req.checked_cwd = Some(wt.clone());
    let e = format!("{:#}", hub.spawn_session(req).await.unwrap_err());
    assert!(e.contains("now leads to"), "{e}");
    assert_eq!(hub.sessions().len(), sessions, "nothing left behind");
    assert_eq!(runs().len(), 2, "nothing started");
    std::fs::remove_file(&wt).unwrap();
    let e = format!("{:#}", hub.restart_session(codex).await.unwrap_err());
    assert!(e.contains("No such file"), "{e}");
}
