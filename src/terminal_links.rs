//! Terminal links originate in untrusted output. Only hand the desktop a known URI
//! or a single absolute path to an existing file or directory.
use std::path::{Path, PathBuf};

use serde::Serialize;

pub const MAX_BATCH: usize = 64;

fn clean_uri(s: &str) -> bool {
    s.len() <= 8192 && !s.contains('\\') && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}

pub fn web_uri(s: &str) -> bool {
    if !clean_uri(s) { return false; }
    let Some((scheme, rest)) = s.split_once("://") else { return false };
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") { return false; }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !authority.contains('@') && authority.parse::<axum::http::uri::Authority>()
        .is_ok_and(|a| !a.host().is_empty())
}

// Keep the list in sync with terminalUri in web/src/links.ts. In particular,
// "muster" and "file" are never passed to a registered scheme handler.
fn app_uri(s: &str) -> bool {
    if !clean_uri(s) { return false; }
    let Some((scheme, rest)) = s.split_once(':') else { return false };
    match scheme.to_ascii_lowercase().as_str() {
        "mailto" => !rest.is_empty() && !rest.starts_with('-'),
        "vscode" | "vscode-insiders" | "cursor" | "windsurf" | "obsidian" | "zed" | "subl" | "idea" =>
            rest.strip_prefix("//").is_some_and(|r| !r.is_empty()),
        _ => false,
    }
}

fn hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname writes at most the supplied buffer length.
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
    if !ok { return None; }
    String::from_utf8(buf.split(|b| *b == 0).next()?.to_vec()).ok()
}

fn file_uri(s: &str) -> Option<PathBuf> {
    if !clean_uri(s) { return None; }
    let s = if let Some(wrapped) = s.strip_prefix("cci:") {
        let (n, uri) = wrapped.split_once("://")?;
        if n.is_empty() || !n.bytes().all(|c| c.is_ascii_digit()) { return None; }
        uri
    } else { s };
    let (scheme, rest) = s.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("file") { return None; }
    let rest = rest.split(['?', '#']).next()?;
    let (host, path) = rest.split_at(rest.find('/')?);
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") && !host.eq_ignore_ascii_case(&hostname()?) {
        return None;
    }
    // Decode once, after splitting URI delimiters. '+' in a path is literal.
    let mut bytes = path.bytes();
    let mut decoded = Vec::with_capacity(path.len());
    while let Some(c) = bytes.next() {
        decoded.push(if c == b'%' {
            let hi = (bytes.next()? as char).to_digit(16)?;
            let lo = (bytes.next()? as char).to_digit(16)?;
            (hi * 16 + lo) as u8
        } else { c });
    }
    let path = String::from_utf8(decoded).ok()?;
    (!path.chars().any(char::is_control)).then(|| PathBuf::from(path))
}

#[derive(Serialize, Debug)]
pub struct Found {
    pub resolved: String,
    pub is_dir: bool,
}

fn existing(path: &Path) -> Option<Found> {
    if !path.is_absolute() { return None; }
    let meta = path.metadata().ok()?;
    if !meta.is_dir() && !meta.is_file() { return None; }
    let resolved = path.to_str()?;
    if resolved.chars().any(char::is_control) { return None; }
    Some(Found { resolved: resolved.into(), is_dir: meta.is_dir() })
}

/// Preserve input order, including misses. Look up the repository at most once
/// per batch, and only if the session and channel folders have no match.
pub fn resolve(paths: &[String], live: Option<&str>, start: &str, channel: &str) -> Vec<Option<Found>> {
    let mut dirs = Vec::new();
    for dir in live.into_iter().chain([start, channel]).map(Path::new) {
        if dir.is_absolute() && !dirs.contains(&dir) { dirs.push(dir); }
    }
    let mut repo = None;
    paths.iter().map(|s| {
        if s.is_empty() || s.len() > 8192 || s.starts_with('-') || s.chars().any(char::is_control) {
            return None;
        }
        if s.contains("://") && !s.starts_with('/') { return existing(&file_uri(s)?); }
        let path = crate::paths::expand_tilde(s);
        if path.is_absolute() { return existing(&path); }
        let path = path.strip_prefix(".").unwrap_or(&path);
        dirs.iter().find_map(|dir| existing(&dir.join(path))).or_else(|| {
            let root = repo.get_or_insert_with(|| Path::new(channel).ancestors()
                .find(|dir| dir.is_absolute() && dir.join(".git").exists()));
            root.filter(|dir| !dirs.contains(dir)).and_then(|dir| existing(&dir.join(path)))
        })
    }).collect()
}

/// Both the native IPC and the daemon fallback check again at launch time.
pub fn open_target(s: &str) -> anyhow::Result<String> {
    if web_uri(s) || app_uri(s) { return Ok(s.to_owned()); }
    let path = if s.starts_with('/') {
        PathBuf::from(s)
    } else {
        file_uri(s).ok_or_else(|| anyhow::anyhow!("Unsupported or unsafe link"))?
    };
    existing(&path).map(|f| f.resolved)
        .ok_or_else(|| anyhow::anyhow!("File or folder not found: {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn search_order_and_batch_misses() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let live = root.join("live");
        let start = root.join("start");
        let channel = root.join("channel");
        for dir in [&live, &start, &channel, &root.join(".git")] { fs::create_dir(dir).unwrap(); }
        for dir in [&live, &start, &channel] { fs::write(dir.join("one"), "").unwrap(); }
        for dir in [&start, &channel] { fs::write(dir.join("two"), "").unwrap(); }
        fs::create_dir(channel.join("three")).unwrap();
        fs::write(root.join("four"), "").unwrap();
        let paths = ["one", "./two", "three", "four", "missing", "~/", "-arg"].map(String::from);
        let found = resolve(&paths, live.to_str(), start.to_str().unwrap(), channel.to_str().unwrap());
        let expected = [live.join("one"), start.join("two"), channel.join("three"), root.join("four")];
        for (hit, path) in found.iter().zip(expected) {
            assert_eq!(hit.as_ref().unwrap().resolved, path.to_str().unwrap());
        }
        assert!(found[2].as_ref().unwrap().is_dir);
        assert!(found[4].is_none() && found[6].is_none());
        assert_eq!(Path::new(&found[5].as_ref().unwrap().resolved), crate::paths::home_dir());
    }

    #[test]
    fn file_uris_are_local_and_decoded_once() {
        let tmp = tempfile::tempdir().unwrap();
        let name = tmp.path().join("a #%20+é");
        fs::write(&name, "").unwrap();
        let local = format!("file://{}", hostname().unwrap());
        for prefix in ["file://", "file://localhost", "cci:12://file://", &local] {
            let uri = format!("{prefix}{}/a%20%23%2520+%C3%A9?q#L10-L20", tmp.path().display());
            assert_eq!(open_target(&uri).unwrap(), name.to_str().unwrap());
        }
        assert_eq!(open_target(name.to_str().unwrap()).unwrap(), name.to_str().unwrap());
        fs::remove_file(&name).unwrap();
        assert!(open_target(name.to_str().unwrap()).unwrap_err().to_string().contains("not found"));
        for bad in ["file://other.invalid/etc/passwd", "file://user@localhost/tmp", "file:///a%0a",
            "file:///tmp/%", "file:///tmp/%FF", "cci:x://file:///tmp", "file:///a b"] {
            assert!(file_uri(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn only_known_external_schemes() {
        for s in ["vscode://file/a:1:2", "vscode-insiders://file/b", "cursor://file/c",
            "windsurf://file/d", "obsidian://open?vault=Work", "mailto:a@b.org", "https://example.org/#a"] {
            assert_eq!(open_target(s).unwrap(), s);
        }
        for s in ["-a", "--help", "relative/path", "https://docs.example@other.example/", "http:///no",
            "https://a\\@b", "http://x/\u{1b}", "mailto:-o", "vscode://foo bar", "cursor://\n",
            "muster://note/1", "javascript://a", "data://a", "vbscript://a", "blob://a", "about://a",
            "chrome://a", "chrome-extension://a", "devtools://a", "view-source://a"] {
            assert!(open_target(s).is_err(), "{s}");
        }
    }
}
