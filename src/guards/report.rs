//! What the guards of an Antigravity or Codex session decided, for the backend's ledger of blocked
//! work (src/blocked.rs). Muster runs those guards in the agent's own hook process, so the backend
//! hears of a refusal only from here: `POST /hook/guard_denied`.
//!
//! The agent has its answer before any of this starts. A report gets [`WAIT`] and is dropped if the
//! backend is away or slow: it never delays a call for longer, or changes what was decided.
//!
//! A refused tool leaves a file in the session's directory. The first later call of that tool the
//! guards let through sends `POST /hook/guard_passed` and removes it, so other calls send nothing.
//! The backend puts the same files in a named agent's next session (`blocked::carry_over`).
//! Muster's own tools need no file: the backend sees them succeed.
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::Duration;

/// The longest a guard process stays for its report.
pub(crate) const WAIT: Duration = Duration::from_millis(250);
const DENIED: &str = "guard-denied";
const MUSTER_TOOL: &str = "mcp__muster__";

/// One decision about `tool`, with Claude Code's name for it (`Stop` for the end of a turn).
pub(crate) struct Decided<'a> {
    pub agent: &'static str,
    /// The session's directory.
    pub dir: &'a Path,
    pub tool: &'a str,
    pub input: &'a Value,
    /// The folder the guards ran in.
    pub cwd: &'a str,
    /// What each guard that refused it said. None: they let it through.
    pub refused: Option<&'a [String]>,
}

fn marker(dir: &Path, tool: &str) -> PathBuf {
    use sha2::Digest;
    let digest: String = sha2::Sha256::digest(tool).iter().take(8).map(|b| format!("{b:02x}")).collect();
    dir.join(DENIED).join(digest)
}

/// Leave the file that says guards refused `tool` in the session with its files in `dir`.
pub(crate) fn mark(dir: &Path, tool: &str) {
    let _ = crate::paths::write_private(&marker(dir, tool), tool.as_bytes());
}

/// Run `report` beside the caller, who waits for it no longer than [`WAIT`]. Reading the session's
/// files can stall too, so all of it belongs in there.
pub(crate) fn beside(report: impl FnOnce() + Send + 'static) -> Receiver<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new().spawn(move || {
        report();
        let _ = tx.send(());
    });
    rx
}

pub(crate) fn tell(d: &Decided) {
    // Before anything that can wait: the next call must know of a refusal the backend didn't hear of.
    let own = d.tool.starts_with(MUSTER_TOOL);
    if d.refused.is_some() && !own { mark(d.dir, d.tool); }
    let (Ok(url), Some(token)) = (std::env::var("MUSTER_URL"), crate::hookcmd::session_token()) else { return };
    if !url.is_empty() { tell_to(&url, &token, d); }
}

pub(crate) fn tell_to(url: &str, token: &str, d: &Decided) {
    let own = d.tool.starts_with(MUSTER_TOOL);
    let marker = (!own).then(|| marker(d.dir, d.tool));
    let (path, body) = match d.refused {
        Some(said) => {
            let target = own.then(|| crate::blocked::target(d.tool, d.input)).flatten();
            // The backend keeps no more than this of it, and takes no larger report.
            let said = &said[..said.len().min(super::MAX_GUARDS)];
            let said: Vec<String> = said.iter().map(|s| crate::blocked::clip(s, crate::blocked::SAID_MAX / said.len())).collect();
            ("/hook/guard_denied", json!({"tool": d.tool, "target": target, "cwd": d.cwd, "said": said}))
        }
        None if marker.as_ref().is_some_and(|file| file.exists()) => ("/hook/guard_passed", json!({"tool": d.tool})),
        None => return,
    };
    let sent = crate::hookcmd::post(url, path, token, d.agent, body.to_string().as_bytes());
    // Not heard: the next call that passes tries again.
    if d.refused.is_none() && matches!(sent, Ok(200..=299)) && let Some(file) = marker {
        let _ = std::fs::remove_file(file);
    }
}
