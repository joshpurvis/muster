//! `spawn_session`'s `cwd`: which folder an agent may start a child in, when it isn't the
//! channel's own. Lets an agent that lives in its own folder start a builder in a repository's
//! worktree, so that repository's CLAUDE.md, AGENTS.md and hooks load, in the agent's own channel.
//!
//! # The boundary
//!
//! The child's folder is what Codex's `workspace_write` sandbox lets it write to, so this decides
//! which files a child gets. The path is resolved first, following every symbolic link; only the
//! resolved path is judged, used and recorded. It must be one of:
//!
//! 1. The target channel's folder, or a folder inside it: nothing a child doesn't get without
//!    `cwd`. Not in a folder Codex keeps read-only at the top of its workspace (`PROTECTED`): a
//!    sandbox rooted inside one may write there, e.g. a git hook. A registered workspace nested
//!    in the channel's folder is judged by rule 2 instead.
//! 2. The top folder of a linked git worktree of a registered workspace
//!    (`worktree::is_linked_worktree`: the repository's own records must name the folder, so a
//!    forged `.git` file doesn't pass), when one of these holds:
//!    - the workspace is the caller's own (it can already start sessions in its channels);
//!    - the caller itself runs in that worktree (a builder starting its reviewer);
//!    - the human lets the caller's agent start sessions in that workspace
//!      (`Agent::spawn_workspaces`, as for `new_channel.workspace`);
//!    - the caller is a lead agent's own session (`agents::is_lead`, a role only the human gives).
//!      The sessions a lead starts are not leads and don't get this.
//!
//!    Under the last two, a worktree that is an open channel's folder is refused unless the agent
//!    started a session there: the human's channels stay theirs, as with `channel_id`.
//!
//! So never a repository's main checkout (except as the channel's own folder, rule 1), an
//! unregistered repository, or any other folder: not `/`, not `/tmp`, not the home folder.
//!
//! `cwd` moves the folder and nothing else. The child keeps the target channel's permission
//! profile, workspace and reach, and every other spawn rule applies. The hub uses the path as
//! judged here (`SpawnSession::checked_cwd`) and refuses to start or restart the session once the
//! path leads elsewhere (`Hub::check_spawned_folder`). What remains is the moment between that
//! check and the process entering the folder.

use std::path::{Component, Path, PathBuf};

use super::McpState;
use super::backend::Backend;
use super::tools::{caller_agent, caller_workspace, channel_started_there, check_start_in};
use crate::model::*;
use crate::worktree;

/// Folders `workspace_write` keeps read-only at the top of a session's folder, but not when the
/// session's folder is the protected one or lies in it (`codex sandbox`, codex-cli 0.179.0).
const PROTECTED: [&str; 4] = [".git", ".codex", ".agents", ".aws"];

/// Where a resolved folder lies.
enum Place {
    /// The target channel's own folder.
    Channel,
    /// A folder inside it.
    InChannel(PathBuf),
    /// The top folder of a linked worktree of `workspace`.
    Worktree {
        dir: PathBuf,
        workspace: WorkspaceId,
        /// The caller runs in this worktree.
        callers: bool,
        /// Open channels whose folder is this worktree, or lies in it.
        channels: Vec<Channel>,
    },
}

/// The folder to start the child in for `cwd: raw` in channel `ch`, checked against the boundary
/// above. None: the channel's own folder, as without `cwd`.
pub(super) async fn check<B: Backend>(
    st: &McpState<B>,
    caller: SessionId,
    me: &SessionInfo,
    ch: &Channel,
    raw: &str,
) -> Result<Option<PathBuf>, String> {
    let (raw, channel_cwd, my_cwd) = (raw.to_string(), ch.cwd.clone(), me.cwd.clone());
    let (workspaces, channels) = (st.backend.workspaces(), st.backend.channels());
    // Reads the file system, which can block.
    let place = tokio::task::spawn_blocking(move || locate(&raw, &channel_cwd, &my_cwd, &workspaces, channels))
        .await
        .map_err(|e| format!("checking `cwd` failed: {e}"))??;
    let (dir, workspace, callers, channels) = match place {
        Place::Channel => return Ok(None),
        Place::InChannel(dir) => return Ok(Some(dir)),
        Place::Worktree { dir, workspace, callers, channels } => (dir, workspace, callers, channels),
    };
    if callers || caller_workspace(st, caller) == Some(workspace) {
        return Ok(Some(dir));
    }
    if !caller_agent(st, caller).is_some_and(|a| crate::agents::is_lead(&a)) {
        check_start_in(st, caller, workspace)
            .map_err(|e| format!("`cwd` {} is a worktree of another workspace: {e}. A lead agent needs no such leave for `cwd`", dir.display()))?;
    }
    if let Some(c) = channels.iter().find(|c| !channel_started_there(st, caller, c)) {
        return Err(format!(
            "`cwd` {} is the folder of channel {}, which is in another workspace and holds no session you started there; \
             make a worktree of your own (git worktree add)",
            dir.display(),
            c.id
        ));
    }
    Ok(Some(dir))
}

/// Resolve `raw` and find where it lies. Blocking.
fn locate(raw: &str, channel_cwd: &str, my_cwd: &str, workspaces: &[Workspace], channels: Vec<Channel>) -> Result<Place, String> {
    let path = Path::new(raw);
    if raw.trim().is_empty() {
        return Err("`cwd` is blank: give a folder's absolute path, or leave it out for the channel's own folder".into());
    }
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err(format!("`cwd` must be an absolute path without `..` (`~` isn't expanded): {raw}"));
    }
    let dir = std::fs::canonicalize(path).map_err(|e| format!("`cwd` {raw}: {e}"))?;
    if !dir.is_dir() {
        return Err(format!("`cwd` {raw} is not a directory"));
    }
    if dir.to_str().is_none() {
        return Err(format!("`cwd` {raw} leads to a folder whose path isn't valid UTF-8"));
    }
    // A stored folder that is gone matches nothing.
    let real = |p: &str| std::fs::canonicalize(p).ok();
    let channel_dir = real(channel_cwd);
    if channel_dir.as_ref() == Some(&dir) {
        return Ok(Place::Channel);
    }
    let roots: Vec<(&Workspace, PathBuf)> = workspaces.iter().filter_map(|w| Some((w, real(&w.path)?))).collect();
    if let Some((channel_dir, inside)) = channel_dir.as_ref().and_then(|c| Some((c, dir.strip_prefix(c).ok()?))) {
        let protected = inside.components().any(|c| PROTECTED.iter().any(|p| c.as_os_str() == *p));
        let nested = |root: &Path| root != channel_dir && root.starts_with(channel_dir) && dir.starts_with(root);
        if !protected && !roots.iter().any(|(_, root)| nested(root)) {
            return Ok(Place::InChannel(dir));
        }
    }
    if let Some((w, _)) = roots.iter().find(|(_, root)| *root == dir) {
        return Err(format!(
            "`cwd` {} is the main folder of the workspace \"{}\", which `cwd` never takes: use a linked worktree of it \
             (git worktree add), or new_channel",
            dir.display(),
            w.name
        ));
    }
    let Some((w, _)) = roots.iter().find(|(_, root)| worktree::is_linked_worktree(root, &dir)) else {
        return Err(format!(
            "`cwd` {} is not allowed: it takes the channel's folder ({channel_cwd}), a folder inside it (not in {}), or the \
             top folder of a linked git worktree (git worktree add) of a repository registered as a workspace in Muster",
            dir.display(),
            PROTECTED.join(", ")
        ));
    };
    Ok(Place::Worktree {
        workspace: w.id,
        callers: real(my_cwd).as_ref() == Some(&dir),
        channels: channels.into_iter().filter(|c| !c.archived && real(&c.cwd).is_some_and(|c| c.starts_with(&dir))).collect(),
        dir,
    })
}
