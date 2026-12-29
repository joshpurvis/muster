//! Filesystem locations and the daemon discovery file. Every location can be overridden by
//! environment variables so parallel (test) daemons never collide:
//! - `MUSTER_DATA_DIR` (default `$XDG_DATA_HOME/muster`): database, session logs, worktrees.
//! - `MUSTER_RUNTIME_DIR` (default `$XDG_RUNTIME_DIR/muster`, fallback `~/.local/state/muster`):
//!   `daemon.json`, lock file, daemon log.
//! - `MUSTER_PORT` (default 7433; when unset and busy, a free port is picked).
//! - `MUSTER_PANEL_PORT` (default the application port + 1; when unset and busy, a free port).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 7433;

/// Env override, made absolute (a relative dir would resolve differently for `git -C`).
fn env_path(var: &str) -> Option<PathBuf> {
    let p = PathBuf::from(std::env::var_os(var).filter(|v| !v.is_empty())?);
    Some(std::path::absolute(&p).unwrap_or(p))
}

pub fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

pub fn data_dir() -> PathBuf {
    // Unit tests never touch the user's data (session logs, worktrees).
    #[cfg(test)]
    return std::env::temp_dir().join(format!("muster-unit-{}", std::process::id()));
    #[cfg(not(test))]
    env_path("MUSTER_DATA_DIR")
        .or_else(|| dirs::data_dir().map(|d| d.join("muster")))
        .unwrap_or_else(|| home_dir().join(".local/share/muster"))
}

pub fn runtime_dir() -> PathBuf {
    env_path("MUSTER_RUNTIME_DIR")
        .or_else(|| dirs::runtime_dir().map(|d| d.join("muster")))
        .unwrap_or_else(|| home_dir().join(".local/state/muster"))
}

/// Port requested via `MUSTER_PORT`, if any. `Err` if set but unparsable.
pub fn port_override() -> anyhow::Result<Option<u16>> {
    env_port("MUSTER_PORT", std::env::var("MUSTER_PORT").ok())
}

/// Port requested for the panel server via `MUSTER_PANEL_PORT`, if any. `Err` if set but
/// unparsable, or the application's own `port`.
pub fn panel_port_override(port: u16) -> anyhow::Result<Option<u16>> {
    panel_port(port, std::env::var("MUSTER_PANEL_PORT").ok())
}

/// Before a reload stops the backend on `port`, whose panels are on `panel_port`: would the next
/// one, started with this environment, find its ports usable? A panel port of its own choosing
/// always is; one named in `MUSTER_PANEL_PORT` must be free, or the one the backend gives up.
pub fn check_ports(port: u16, panel_port: Option<u16>) -> anyhow::Result<()> {
    if let Some(p) = port_override()?.filter(|p| *p != 0) {
        anyhow::ensure!(p == port, "MUSTER_PORT is {p}, but the application port is pinned to {port}");
    }
    let requested = panel_port_override(port)?;
    if let Some(p) = requested.filter(|p| *p != 0 && Some(*p) != panel_port) {
        std::net::TcpListener::bind(("127.0.0.1", p))
            .map_err(|e| anyhow::anyhow!("panel port {p} (MUSTER_PANEL_PORT) can't be used: {e}"))?;
    }
    Ok(())
}

fn env_port(var: &str, value: Option<String>) -> anyhow::Result<Option<u16>> {
    match value {
        Some(v) if !v.trim().is_empty() => {
            Ok(Some(v.trim().parse().map_err(|_| anyhow::anyhow!("{var} is not a valid port: {v}"))?))
        }
        _ => Ok(None),
    }
}

fn panel_port(port: u16, value: Option<String>) -> anyhow::Result<Option<u16>> {
    let requested = env_port("MUSTER_PANEL_PORT", value)?;
    anyhow::ensure!(requested != Some(port),
        "MUSTER_PANEL_PORT is {port}, the application's own port; panels need another one");
    Ok(requested)
}

pub fn discovery_path() -> PathBuf {
    runtime_dir().join("daemon.json")
}
/// Held by the terminal host for its whole life (see `terminal::ensure_host`). Older,
/// monolithic builds take this lock to start, so they refuse to run beside surviving
/// host-owned terminals and can't autostart duplicates of them.
pub fn lock_path() -> PathBuf {
    runtime_dir().join("daemon.lock")
}
/// One application backend per runtime directory.
pub fn backend_lock_path() -> PathBuf {
    runtime_dir().join("backend.lock")
}
pub fn log_path() -> PathBuf {
    runtime_dir().join("daemon.log")
}
pub fn db_path() -> PathBuf {
    data_dir().join("muster.db")
}
pub fn client_token_path() -> PathBuf {
    data_dir().join("client_token")
}
pub fn sessions_dir() -> PathBuf {
    data_dir().join("sessions")
}
pub fn session_dir(id: crate::model::SessionId) -> PathBuf {
    sessions_dir().join(id.to_string())
}
pub fn worktrees_dir() -> PathBuf {
    data_dir().join("worktrees")
}
/// Agent home directories (`agents/<name>/`), also the "agents" workspace (PLAN.md §10).
pub fn agents_dir() -> PathBuf {
    data_dir().join("agents")
}
pub fn browser_profile_dir() -> PathBuf {
    data_dir().join("browser-profile")
}

/// Create a directory (and parents) with mode 0700.
/// An existing directory is tightened to 0700 too (it holds tokens and terminal logs).
pub fn ensure_private_dir(p: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(p)?;
    let meta = std::fs::metadata(p)?;
    if meta.permissions().mode() & 0o077 != 0 {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// A JSON file of the user's: a regular file of at most 4 MiB (never blocks on a FIFO).
pub(crate) fn read_json(file: &Path) -> Option<serde_json::Value> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(file).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    serde_json::from_slice(&read_capped(file, 4 << 20)?).ok()
}

/// Never accept a complete-looking JSON prefix of a longer or failed read.
pub(crate) fn read_capped(reader: impl std::io::Read, limit: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= limit).then_some(bytes)
}

/// chmod 0600, ignoring a missing file.
pub fn make_private_file(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600));
}

/// Write a file atomically (tmp + rename) with mode 0600.
pub fn write_private(p: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = p.parent() {
        ensure_private_dir(dir)?;
    }
    // A fresh, unpredictable temporary name, created exclusively and never through a symlink:
    // a planted entry can't redirect or truncate another file.
    let tmp = p.with_extension(format!("tmp{:016x}", rand::random::<u64>()));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&tmp)?;
    let written = f.write_all(data).and_then(|()| f.sync_all()).and_then(|()| std::fs::rename(&tmp, p));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Contents of `daemon.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Discovery {
    pub pid: u32,
    pub port: u16,
    #[serde(default)]
    pub panel_port: Option<u16>,
    pub token: String,
    pub version: String,
}

impl Discovery {
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
    /// UI URL carrying the client token itself (`muster url`: the user asked for it).
    pub fn ui_url(&self) -> String {
        format!("{}/#token={}", self.base_url(), self.token)
    }
    /// UI URL carrying a single-use launch code (safe to put on a browser command line), and
    /// the window to claim, if any (`#code=...&window=3`).
    pub fn launch_url(&self, code: &str, window: Option<i64>) -> String {
        match window {
            Some(w) => format!("{}/#code={code}&window={w}", self.base_url()),
            None => format!("{}/#code={code}", self.base_url()),
        }
    }
}

pub fn read_discovery() -> Option<Discovery> {
    let raw = std::fs::read(discovery_path()).ok()?;
    serde_json::from_slice(&raw).ok()
}

pub fn write_discovery(d: &Discovery) -> std::io::Result<()> {
    let json = serde_json::to_vec_pretty(d).map_err(std::io::Error::other)?;
    write_private(&discovery_path(), &json)
}

/// Remove daemon.json, but only if it still describes this process.
pub fn remove_discovery_if_ours() {
    if let Some(d) = read_discovery()
        && d.pid != std::process::id()
    {
        return;
    }
    let _ = std::fs::remove_file(discovery_path());
}

/// Expand a leading `~` / `~/`.
pub fn expand_tilde(p: &str) -> PathBuf {
    if p == "~" {
        home_dir()
    } else if let Some(rest) = p.strip_prefix("~/") {
        home_dir().join(rest)
    } else {
        PathBuf::from(p)
    }
}

pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: kill with signal 0 only checks for existence/permission.
    let r = unsafe { libc::kill(pid as libc::pid_t, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// 32 random bytes as lowercase hex.
pub fn random_token() -> String {
    let bytes: [u8; 32] = rand::random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Length-independent-ish comparison for secrets.
pub fn token_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    #[test]
    fn port_overrides_are_ports_and_the_panels_is_never_the_applications() {
        let v = |s: &str| Some(s.to_string());
        assert_eq!(super::env_port("X", None).unwrap(), None);
        assert_eq!(super::env_port("X", v(" ")).unwrap(), None);
        assert_eq!(super::env_port("X", v(" 7433 ")).unwrap(), Some(7433));
        assert_eq!(super::panel_port(7433, None).unwrap(), None);
        assert_eq!(super::panel_port(7433, v("9001")).unwrap(), Some(9001));
        for (value, why) in [("7433", "the application's own port"), ("70000", "not a valid port"), ("abc", "not a valid port")] {
            let e = super::panel_port(7433, v(value)).unwrap_err().to_string();
            assert!(e.starts_with("MUSTER_PANEL_PORT is") && e.contains(why), "{e}");
        }
    }

    #[test]
    fn launch_url_carries_window() {
        let d = super::Discovery {
            pid: 1,
            port: 7433,
            panel_port: None,
            token: "t".into(),
            version: "0".into(),
        };
        assert_eq!(d.launch_url("abc", None), "http://127.0.0.1:7433/#code=abc");
        assert_eq!(d.launch_url("abc", Some(3)), "http://127.0.0.1:7433/#code=abc&window=3");
    }
}
