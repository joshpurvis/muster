//! What the guards of an Antigravity or Codex session decided, for the backend's ledger of blocked
//! work (src/blocked.rs). Muster runs those guards in the agent's own hook process, so the backend
//! hears of a refusal only from here: `POST /hook/guard_denied`.
//!
//! The agent has its answer before any of this starts. A report gets [`WAIT`] and is dropped if the
//! backend is away or slow: it never delays a call for longer, or changes what was decided.
//!
//! A refused tool leaves a file in the session's directory. The first later call of that tool the
//! guards let through sends `POST /hook/guard_passed` and removes it, so other calls send nothing.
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
    /// Why the guards refused it. None: they let it through.
    pub refused: Option<&'a str>,
}

fn marker(dir: &Path, tool: &str) -> PathBuf {
    use sha2::Digest;
    let digest: String = sha2::Sha256::digest(tool).iter().take(8).map(|b| format!("{b:02x}")).collect();
    dir.join(DENIED).join(digest)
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
    let marker = (!d.tool.starts_with(MUSTER_TOOL)).then(|| marker(d.dir, d.tool));
    let (path, body) = match d.refused {
        Some(reason) => {
            if let Some(file) = &marker {
                let _ = crate::paths::write_private(file, d.tool.as_bytes());
            }
            let target = d.tool.starts_with(MUSTER_TOOL).then(|| crate::blocked::target(d.tool, d.input)).flatten();
            ("/hook/guard_denied", json!({"tool": d.tool, "target": target, "cwd": d.cwd, "reason": reason}))
        }
        None if marker.as_ref().is_some_and(|file| file.exists()) => ("/hook/guard_passed", json!({"tool": d.tool})),
        None => return,
    };
    let (Ok(url), Some(token)) = (std::env::var("MUSTER_URL"), crate::hookcmd::session_token()) else { return };
    if url.is_empty() { return }
    let sent = crate::hookcmd::post(&url, path, &token, d.agent, body.to_string().as_bytes());
    // Not heard: the next call that passes tries again.
    if d.refused.is_none() && matches!(sent, Ok(200..=299)) && let Some(file) = marker {
        let _ = std::fs::remove_file(file);
    }
}
