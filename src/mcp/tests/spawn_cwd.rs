//! `spawn_session`'s `cwd` (src/mcp/spawn_cwd.rs), against real repositories and worktrees.

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use super::*;
use crate::worktree::testing::Repos;

/// `with_agents` on real folders. Workspace 1 "repo" is a git repository; the human's channel 10
/// (plain sessions 1 and 2) runs in a worktree of it. Workspace 2 "agents" is a plain folder,
/// where channel 20 holds the named agents ada (session 3) and cody (session 4).
struct Fx {
    t: Repos,
    m: Arc<Mock>,
    st: McpState<Arc<Mock>>,
    repo: PathBuf,
    /// A worktree the way agents make them, inside the repository; no channel's folder.
    build: PathBuf,
    human: PathBuf,
    agents: PathBuf,
}

impl Fx {
    fn new(name: &str) -> Self {
        let t = Repos::new(name);
        let (m, st) = state();
        with_agents(&m);
        let repo = t.repo("repo");
        let build = t.worktree(&repo, "repo/.claude/worktrees/build");
        let human = t.worktree(&repo, "data/worktrees/10");
        let agents = t.dir("agents");
        {
            let mut d = m.d.lock();
            d.workspaces.get_mut(&1).unwrap().path = text(&repo);
            d.workspaces.get_mut(&2).unwrap().path = text(&agents);
            d.channels.get_mut(&10).unwrap().cwd = text(&human);
            d.channels.get_mut(&20).unwrap().cwd = text(&agents);
            for s in d.sessions.values_mut() {
                s.cwd = text(if s.channel_id == 10 { &human } else { &agents });
            }
        }
        Self { t, m, st, repo, build, human, agents }
    }

    fn lead(&self, on: bool) {
        self.m.d.lock().agents.iter_mut().find(|a| a.name == "ada").unwrap().lead = on;
    }

    async fn spawn(&self, tok: &str, cwd: impl AsRef<Path>) -> (String, bool) {
        call_as(&self.st, tok, "spawn_session", json!({"kind": "codex", "cwd": cwd.as_ref()})).await
    }

    /// Spawn in `cwd`, which must work: the new session, able to call tools as `tok<id>`.
    async fn started(&self, tok: &str, cwd: impl AsRef<Path>) -> SessionInfo {
        let (t, err) = self.spawn(tok, cwd).await;
        assert!(!err, "{t}");
        let id = parse(&t)["session"]["id"].as_u64().unwrap() as SessionId;
        let mut d = self.m.d.lock();
        d.tokens.insert(format!("tok{id}"), id);
        d.sessions[&id].clone()
    }

    async fn refused(&self, tok: &str, cwd: impl AsRef<Path>, why: &str) {
        let before = self.m.d.lock().sessions.len();
        let (t, err) = self.spawn(tok, &cwd).await;
        assert!(err && t.contains(why), "{}: expected \"{why}\", got: {t}", cwd.as_ref().display());
        assert_eq!(self.m.d.lock().sessions.len(), before, "nothing started");
    }
}

fn text(p: &Path) -> String {
    p.to_str().unwrap().into()
}

/// The reason for `cwd`: a lead in its own folder starts a builder in a repository's worktree,
/// which stays one of its own children.
#[tokio::test]
async fn a_lead_starts_a_session_in_a_registered_repositorys_worktree() {
    let f = Fx::new("cwd-lead");
    f.lead(true);
    for kind in ["claude", "codex", "antigravity", "shell"] {
        let (t, err) = call_as(&f.st, "tok3", "spawn_session", json!({"kind": kind, "cwd": f.build})).await;
        assert!(!err, "{kind}: {t}");
        let v = parse(&t);
        assert_eq!(v["session"]["cwd"], text(&f.build), "{kind}");
        assert_eq!(v["channel_created"], false);
    }
    let child = f.started("tok3", &f.build).await;
    assert_eq!((child.cwd.as_str(), child.channel_id), (text(&f.build).as_str(), 20), "another folder, the same channel");
    assert_eq!((child.parent_id, child.delegated_by), (Some(3), None), "an ordinary child");
    let tok = format!("tok{}", child.id);
    let v = parse(&call_as(&f.st, &tok, "whoami", json!({})).await.0);
    assert_eq!((&v["cwd"], &v["session"]["cwd"]), (&json!(f.build), &json!(f.build)));
    assert_eq!(v["workspace"]["name"], "agents");
    let v = parse(&call_as(&f.st, "tok3", "list_sessions", json!({})).await.0);
    let row = v.as_array().unwrap().iter().find(|s| s["id"] == child.id).unwrap();
    assert_eq!(row["cwd"], text(&f.build));
    // Its reach is its channel's, not that of the repository it works in.
    let (t, err) = call_as(&f.st, &tok, "read_screen", json!({"session_id": 3})).await;
    assert!(!err, "{t}");
    let (t, err) = call_as(&f.st, &tok, "read_screen", json!({"session_id": 1})).await;
    assert!(err && t.contains("another workspace"), "{t}");
}

/// Another workspace's worktree takes the lead role or that workspace's grant. A session a lead
/// started has neither: it can start others where it runs itself, and nowhere else there.
#[tokio::test]
async fn another_workspaces_worktree_takes_a_lead_or_the_humans_leave() {
    let f = Fx::new("cwd-leave");
    f.refused("tok3", &f.build, "ada may not start sessions in the workspace \"repo\"").await;
    ada_may_start_in(&f.m, &[1]);
    f.started("tok3", &f.build).await;
    f.refused("tok4", &f.build, "cody may not start sessions in the workspace \"repo\"").await;
    ada_may_start_in(&f.m, &[]);
    f.refused("tok3", &f.build, "May start sessions in").await;

    f.lead(true);
    let other = f.t.worktree(&f.repo, "repo/.claude/worktrees/other");
    let builder = f.started("tok3", &f.build).await;
    let tok = format!("tok{}", builder.id);
    let reviewer = f.started(&tok, &f.build).await;
    assert_eq!(reviewer.cwd, text(&f.build), "a builder's reviewer works in the same worktree");
    f.refused(&tok, &other, "only a named agent").await;
    // Without `cwd`, a child of the builder starts in the channel's folder, as before.
    let (t, _) = call_as(&f.st, &tok, "spawn_session", json!({"kind": "codex"})).await;
    assert_eq!(parse(&t)["session"]["cwd"], text(&f.agents));
}

/// The human's channels in another workspace stay theirs, also for a lead.
#[tokio::test]
async fn a_worktree_of_the_humans_channel_is_refused() {
    let f = Fx::new("cwd-human");
    f.lead(true);
    f.refused("tok3", &f.human, "is the folder of channel 10").await;
    ada_may_start_in(&f.m, &[1]);
    f.refused("tok3", &f.human, "is the folder of channel 10").await;
    // A channel in a folder of the worktree counts too; an archived one doesn't.
    let sub = f.t.dir("repo/.claude/worktrees/build/web");
    f.m.d.lock().channels.get_mut(&10).unwrap().cwd = text(&sub);
    f.refused("tok3", &f.build, "is the folder of channel 10").await;
    f.m.d.lock().channels.get_mut(&10).unwrap().archived = true;
    f.started("tok3", &f.build).await;
    // The worktree of a channel ada started a session in is ada's to use.
    let (t, err) = call_as(&f.st, "tok3", "spawn_session", json!({"kind": "codex", "new_channel": {"workspace": "repo"}})).await;
    assert!(!err, "{t}");
    let ch = parse(&t)["channel"]["id"].as_i64().unwrap();
    let own = f.t.worktree(&f.repo, "data/worktrees/own");
    f.m.d.lock().channels.get_mut(&ch).unwrap().cwd = text(&own);
    f.started("tok3", &own).await;
}

/// What even a lead with the grant can't name. More refusals than the spawn rate allows starts,
/// so this also shows that a refused `cwd` uses no slot.
#[tokio::test]
async fn every_other_folder_is_refused() {
    let f = Fx::new("cwd-refused");
    f.lead(true);
    ada_may_start_in(&f.m, &[1]);
    // The main checkout, and what is in it; a folder inside a worktree.
    f.refused("tok3", &f.repo, "main folder of the workspace \"repo\"").await;
    for inside in ["repo/src", "repo/.git", "repo/.git/worktrees/build", "repo/.claude/worktrees", "repo/.claude/worktrees/build/src"] {
        f.refused("tok3", f.t.dir(inside), "is not allowed").await;
    }
    // A repository Muster doesn't know, and its worktree.
    let stray = f.t.repo("stray");
    f.refused("tok3", &stray, "is not allowed").await;
    f.refused("tok3", f.t.worktree(&stray, "stray-wt"), "is not allowed").await;
    // A folder that only claims to be a worktree.
    let forged = f.t.dir("forged");
    std::fs::copy(f.build.join(".git"), forged.join(".git")).unwrap();
    f.refused("tok3", &forged, "is not allowed").await;
    // Everywhere else.
    for dir in [PathBuf::from("/"), "/tmp".into(), "/etc".into(), f.t.0.clone(), f.t.dir("home/.ssh")] {
        f.refused("tok3", dir, "is not allowed").await;
    }
    // Symbolic links count as what they lead to, wherever they are.
    for (name, target, why) in [("out", f.t.dir("home/.ssh"), "is not allowed"), ("main", f.repo.clone(), "main folder"), ("root", "/".into(), "is not allowed")] {
        let link = f.agents.join(name);
        symlink(target, &link).unwrap();
        f.refused("tok3", &link, why).await;
    }
    f.refused("tok3", f.agents.join("out/."), "is not allowed").await;
    // Paths that aren't an existing folder's absolute one.
    std::fs::write(f.agents.join("file"), "").unwrap();
    f.refused("tok3", f.agents.join("file"), "is not a directory").await;
    f.refused("tok3", f.agents.join("missing"), "No such file").await;
    f.refused("tok3", f.build.join("../build"), "without `..`").await;
    for raw in ["build", "./build", "~", "~/.ssh"] {
        f.refused("tok3", raw, "must be an absolute path").await;
    }
    f.refused("tok3", " ", "is blank").await;
    let (t, err) = call_as(&f.st, "tok3", "spawn_session", json!({"kind": "codex", "cwd": 7})).await;
    assert!(err && t.contains("`cwd` must be a string"), "{t}");

    // A workspace registered on a linked worktree is a workspace's main folder too.
    f.m.d.lock().workspaces.insert(5, Workspace { account_profile_id: None, id: 5, name: "wt".into(), path: text(&f.build), is_git: true, created_at: 0 });
    f.refused("tok3", &f.build, "main folder of the workspace \"wt\"").await;
    f.m.d.lock().workspaces.remove(&5);
    // An unregistered repository's worktrees go with it.
    let path = std::mem::replace(&mut f.m.d.lock().workspaces.get_mut(&1).unwrap().path, "/gone".into());
    f.refused("tok3", &f.build, "is not allowed").await;
    f.m.d.lock().workspaces.get_mut(&1).unwrap().path = path;

    f.started("tok3", &f.build).await;
}

#[tokio::test]
async fn cwd_and_new_channel_are_exclusive() {
    let f = Fx::new("cwd-exclusive");
    f.lead(true);
    let channels = f.m.d.lock().channels.len();
    let (t, err) = call_as(&f.st, "tok3", "spawn_session", json!({"kind": "codex", "cwd": f.build, "new_channel": {}})).await;
    assert!(err && t.contains("either cwd or new_channel"), "{t}");
    assert_eq!(f.m.d.lock().channels.len(), channels);
    // With `channel_id` it goes together, and null is the same as leaving it out.
    let (t, err) = call_as(&f.st, "tok3", "spawn_session", json!({"kind": "codex", "cwd": f.build, "channel_id": 20})).await;
    assert!(!err && parse(&t)["session"]["cwd"] == text(&f.build), "{t}");
    let (t, err) = call_as(&f.st, "tok3", "spawn_session", json!({"kind": "codex", "cwd": null})).await;
    assert!(!err && parse(&t)["session"]["cwd"] == text(&f.agents), "{t}");
}

/// Any session may start one in its channel's folder or inside it, and in a worktree of its own
/// workspace; the resolved path is what's recorded.
#[tokio::test]
async fn the_channels_folder_and_its_workspaces_worktrees_need_no_leave() {
    let f = Fx::new("cwd-own");
    let sub = f.t.dir("data/worktrees/10/web");
    assert_eq!(f.started("tok1", &f.human).await.cwd, text(&f.human));
    assert_eq!(f.started("tok1", &sub).await.cwd, text(&sub));
    assert_eq!(f.started("tok1", &f.build).await.cwd, text(&f.build));
    symlink(&sub, f.human.join("link")).unwrap();
    assert_eq!(f.started("tok1", f.human.join("link")).await.cwd, text(&sub));
    f.refused("tok1", &f.repo, "main folder of the workspace \"repo\"").await;
    // Not in the folders Codex's sandbox keeps read-only: inside one, it would let a child write.
    for dir in [".codex", ".agents", ".aws", "web/.git/hooks"] {
        f.refused("tok1", f.t.dir(&format!("data/worktrees/10/{dir}")), "is not allowed").await;
    }
    // A channel on the main checkout: its own folder and what is inside, but not `.git`.
    f.m.d.lock().channels.get_mut(&10).unwrap().cwd = text(&f.repo);
    assert_eq!(f.started("tok1", &f.repo).await.cwd, text(&f.repo));
    assert_eq!(f.started("tok1", f.t.dir("repo/src")).await.cwd, text(&f.repo.join("src")));
    f.refused("tok1", f.t.dir("repo/.git/hooks"), "is not allowed").await;
    // Another workspace inside the channel's folder keeps its own rules.
    f.m.d.lock().channels.get_mut(&20).unwrap().cwd = text(&f.t.0);
    f.started("tok4", f.t.dir("home")).await;
    f.refused("tok4", &f.repo, "main folder of the workspace \"repo\"").await;
    f.refused("tok4", f.repo.join("src"), "is not allowed").await;
    f.refused("tok4", &f.build, "cody may not start sessions").await;
}
