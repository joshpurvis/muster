//! Terminal links originate in untrusted output. Only hand the desktop a known URI
//! or a single absolute path to an existing file or directory.
use std::path::{Path, PathBuf};

use serde::Serialize;

pub const MAX_BATCH: usize = 64;

fn unsafe_char(c: char) -> bool {
    c.is_control() || matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn clean_uri(s: &str) -> bool {
    s.len() <= 8192 && !s.contains('\\') && !s.chars().any(|c| c.is_whitespace() || unsafe_char(c))
        && (!s.contains('%') || decode(s).is_some())
}

pub fn web_uri(s: &str) -> bool {
    if !clean_uri(s) { return false; }
    let Some((scheme, rest)) = s.split_once("://") else { return false };
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") { return false; }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !authority.contains('@') && authority.parse::<axum::http::uri::Authority>()
        .is_ok_and(|a| !a.host().is_empty())
}

// Keep these forms in sync with terminalUri in web/src/links.ts. No headers,
// multiple recipients, editor commands, extension handlers or remote workspaces.
fn mailto(s: &str) -> bool {
    let Some((scheme, address)) = s.split_once(':') else { return false };
    let Some((user, domain)) = address.split_once('@') else { return false };
    scheme.eq_ignore_ascii_case("mailto") && address.len() <= 254
        && user.starts_with(|c: char| c.is_ascii_alphanumeric())
        && user.bytes().all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c))
        && !user.ends_with('.') && !user.contains("..")
        && domain.contains('.') && domain.split('.').all(|label| {
            !label.is_empty() && !label.starts_with('-') && !label.ends_with('-')
                && label.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

fn editor_path(s: &str) -> Option<PathBuf> {
    let (scheme, rest) = s.split_once("://file/")?;
    if !matches!(scheme.to_ascii_lowercase().as_str(),
        "vscode" | "vscode-insiders" | "cursor" | "windsurf" | "zed") || !clean_uri(s) {
        return None;
    }
    let decoded = decode(rest)?;
    if decoded.starts_with('/') || decoded.contains(['\\', '?', '#']) || decoded.chars().any(char::is_whitespace) {
        return None;
    }
    let mut parts = decoded.split(':');
    let path = parts.next()?;
    if path.is_empty() { return None; }
    for (index, number) in parts.enumerate() {
        if index > 1 || number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) { return None; }
    }
    Some(Path::new("/").join(path))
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
    decode(path).map(PathBuf::from)
}

// Decode once, after splitting URI delimiters. '+' in a path is literal.
fn decode(path: &str) -> Option<String> {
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
    (!path.chars().any(unsafe_char)).then_some(path)
}

#[derive(Serialize, Debug)]
pub struct Found {
    pub resolved: String,
    pub is_dir: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
}

fn launcher(path: &Path) -> bool {
    // Include names like ".desktop" that Path::extension treats as a dotfile.
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return false };
    let Some((_, ext)) = name.rsplit_once('.') else { return false };
    matches!(ext.to_ascii_lowercase().as_str(),
        "desktop" | "appimage" | "command" | "terminal" | "workflow" | "action" | "app" | "bundle"
        | "jar" | "exe" | "msi" | "bat" | "cmd" | "vbs" | "scr" | "lnk" | "pkg" | "dmg")
}

fn refusal(path: &Path) -> String {
    format!("Refused to open executable or app bundle directly: {} (use Copy full path)", path.display())
}

// Keep blocked targets copyable. Inspect both the displayed name and a symlink's
// destination, and check again at the last boundary before invoking the opener.
fn existing(path: &Path) -> Option<Found> {
    use std::os::unix::fs::PermissionsExt;
    let resolved = path.to_str()?;
    if !path.is_absolute() || resolved.chars().any(unsafe_char) { return None; }
    let mut meta = path.symlink_metadata().ok()?;
    let mut blocked = launcher(path);
    // A trailing slash or a dot component can make lstat follow a directory symlink.
    if meta.is_symlink() || meta.is_dir() {
        let target = path.canonicalize().ok()?;
        if target.to_str()?.chars().any(unsafe_char) { return None; }
        blocked |= launcher(&target);
        meta = target.metadata().ok()?;
    }
    if !meta.is_dir() && !meta.is_file() { return None; }
    blocked |= meta.is_file() && meta.permissions().mode() & 0o111 != 0;
    Some(Found {
        resolved: resolved.into(),
        is_dir: meta.is_dir(),
        refusal: blocked.then(|| refusal(path)),
    })
}

/// Worktree folders an agent makes below its own folder. Its printed paths are often relative
/// to one of them while its process stays in the folder above.
const WORKTREE_DIRS: [&str; 2] = [".worktrees", ".claude/worktrees"];
const MAX_WORKTREES: usize = 64;

fn worktrees(dirs: &[&Path]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for dir in dirs {
        for name in WORKTREE_DIRS {
            let Ok(entries) = dir.join(name).read_dir() else { continue };
            for entry in entries.flatten() {
                if out.len() == MAX_WORKTREES { return out; }
                let path = entry.path();
                if path.is_dir() && !out.contains(&path) { out.push(path); }
            }
        }
    }
    out
}

/// Preserve input order, including misses. Look up the repository at most once
/// per batch, and only if the session and channel folders have no match. Last come the
/// worktrees below those folders (listed at most once per batch): a path is found there only
/// when exactly one worktree has it, never a guess between two copies of the same file.
pub fn resolve(paths: &[String], live: Option<&str>, start: &str, channel: &str) -> Vec<Option<Found>> {
    let mut dirs = Vec::new();
    for dir in live.into_iter().chain([start, channel]).map(Path::new) {
        if dir.is_absolute() && !dirs.contains(&dir) { dirs.push(dir); }
    }
    let mut repo = None;
    let mut trees: Option<Vec<PathBuf>> = None;
    paths.iter().map(|s| {
        if s.is_empty() || s.len() > 8192 || s.starts_with('-') || s.chars().any(unsafe_char) {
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
        }).or_else(|| {
            let trees = trees.get_or_insert_with(|| {
                let root = *repo.get_or_insert_with(|| Path::new(channel).ancestors()
                    .find(|dir| dir.is_absolute() && dir.join(".git").exists()));
                worktrees(&dirs.iter().copied().chain(root).collect::<Vec<_>>())
            });
            let mut hits = trees.iter().filter_map(|tree| existing(&tree.join(path)));
            let hit = hits.next()?;
            hits.next().is_none().then_some(hit)
        })
    }).collect()
}

/// Both the native IPC and the daemon fallback check again at launch time.
pub fn open_target(s: &str) -> anyhow::Result<String> {
    anyhow::ensure!(!s.chars().any(unsafe_char), "Unsupported or unsafe link");
    if web_uri(s) || mailto(s) { return Ok(s.to_owned()); }
    if let Some(path) = editor_path(s) {
        // Editors may create a new file. Only a genuine miss may skip the mode check.
        anyhow::ensure!(!launcher(&path), "{}", refusal(&path));
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => { checked_file(&path)?; }
        }
        return Ok(s.to_owned());
    }
    let path = if s.starts_with('/') {
        PathBuf::from(s)
    } else {
        file_uri(s).ok_or_else(|| anyhow::anyhow!("Unsupported or unsafe link"))?
    };
    checked_file(&path)
}

fn checked_file(path: &Path) -> anyhow::Result<String> {
    let file = existing(path)
        .ok_or_else(|| anyhow::anyhow!("File or folder not found: {}", path.display()))?;
    if let Some(reason) = file.refusal { anyhow::bail!("{reason}"); }
    Ok(file.resolved)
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
    fn a_worktree_path_resolves_only_when_one_worktree_has_it() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("agent");
        let a = home.join(".worktrees/reel");
        let b = home.join(".claude/worktrees/other");
        for dir in [&a.join(".muster-shots"), &b.join("src"), &a.join("src")] { fs::create_dir_all(dir).unwrap(); }
        fs::write(a.join(".muster-shots/5.0.png"), "").unwrap();
        for tree in [&a, &b] { fs::write(tree.join("src/main.rs"), "").unwrap(); }
        fs::write(b.join("only.md"), "").unwrap();
        fs::write(home.join("here.md"), "").unwrap();
        fs::write(a.join("here.md"), "").unwrap();
        let paths = [".muster-shots/5.0.png", "./only.md", "src/main.rs", "here.md", "src", "missing.png"].map(String::from);
        // The process sits above the agent's folder, as a spawned builder's does.
        let found = resolve(&paths, tmp.path().to_str(), home.to_str().unwrap(), home.to_str().unwrap());
        let resolved = |i: usize| found[i].as_ref().map(|f| f.resolved.clone());
        assert_eq!(resolved(0).unwrap(), a.join(".muster-shots/5.0.png").to_str().unwrap());
        assert_eq!(resolved(1).unwrap(), b.join("only.md").to_str().unwrap());
        assert!(resolved(2).is_none(), "two worktrees have src/main.rs");
        assert_eq!(resolved(3).unwrap(), home.join("here.md").to_str().unwrap(), "the tab's own folder wins");
        assert!(resolved(4).is_none() && resolved(5).is_none());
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
    fn executables_and_launchers_can_be_copied_but_never_opened() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let blocked = |path: &Path| {
            let name = path.to_str().unwrap();
            let hit = existing(path).unwrap();
            assert_eq!(hit.resolved, name);
            assert_eq!(hit.refusal.unwrap(), refusal(path));
            for target in [name.to_owned(), format!("file://{name}#L1"), format!("vscode://file{name}:1:2")] {
                let err = open_target(&target).unwrap_err().to_string();
                assert!(err.contains("Refused to open executable") && err.contains("Copy full path"), "{target}: {err}");
            }
        };
        let script = root.join("notes.txt");
        fs::write(&script, "").unwrap();
        assert!(open_target(script.to_str().unwrap()).is_ok());
        assert!(open_target(root.to_str().unwrap()).is_ok());
        for bit in [0o100, 0o010, 0o001] {
            fs::set_permissions(&script, fs::Permissions::from_mode(0o600 | bit)).unwrap();
            blocked(&script);
        }
        for ext in ["DesKToP", "AppImage", "command", "terminal", "jar", "exe", "msi", "bat",
            "cmd", "vbs", "scr", "lnk", "pkg", "dmg", "app", "workflow", "action", "bundle"] {
            let path = root.join(format!("run.{ext}"));
            fs::write(&path, "").unwrap();
            blocked(&path);
        }
        for ext in ["APP", "Workflow", "action", "bundle"] {
            let path = root.join(format!("folder.{ext}"));
            fs::create_dir(&path).unwrap();
            blocked(&path);
        }
        symlink(root.join("run.DesKToP"), root.join("alias.txt")).unwrap();
        blocked(&root.join("alias.txt"));
        symlink(root.join("folder.APP"), root.join("alias")).unwrap();
        blocked(&root.join("alias/"));
        assert!(open_target("vscode://file/tmp/run%2Edesktop:10").is_err());
    }

    #[test]
    fn bidi_controls_never_reach_the_desktop_or_a_resolved_tooltip() {
        for c in ['\u{200e}', '\u{200f}', '\u{061c}', '\u{202a}', '\u{202b}', '\u{202c}',
            '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}'] {
            for prefix in ["https://example.org/", "vscode://file/tmp/", "file:///tmp/", "/tmp/"] {
                let target = format!("{prefix}a{c}b");
                let err = open_target(&target).unwrap_err().to_string();
                assert!(!err.contains(c));
            }
        }
        for uri in ["https://example.org/%E2%80%AE", "vscode://file/tmp/%e2%81%a9", "file:///tmp/%d8%9c"] {
            assert!(!clean_uri(uri));
        }
    }

    #[test]
    fn only_known_external_schemes() {
        for s in ["vscode://file/a:1:2", "vscode-insiders://file/b", "cursor://file/c",
            "windsurf://file/d", "zed://file/tmp/e", "mailto:a+b@example.org", "https://xn--bcher-kva.de/x", "https://example.org/#a"] {
            assert_eq!(open_target(s).unwrap(), s);
        }
        for s in ["vscode://ext/action", "vscode://file@other/x", "vscode://file//host/x",
            "vscode://file/", "vscode://file/a?command=run", "cursor://file/a#foo", "windsurf://file/a:1:b",
            "vscode-insiders://ext/command", "zed://ssh/host", "idea://open", "subl://file/x", "obsidian://open",
            "vscode://file/a%20b", "cursor://file/a%0A", "zed://file/%2Fremote",
            "mailto:-a@b.org", "mailto:abc", "mailto:user@foo.com?body=bad", "mailto:a@b.org,c@d.org",
            "-a", "--help", "relative/path", "https://docs.example@other.example/", "http:///no",
            "https://a\\@b", "http://x/\u{1b}", "mailto:-o", "vscode://foo bar", "cursor://\n",
            "muster://note/1", "javascript://a", "data://a", "vbscript://a", "blob://a", "about://a",
            "chrome://a", "chrome-extension://a", "devtools://a", "view-source://a"] {
            assert!(open_target(s).is_err(), "{s}");
        }
    }
}
