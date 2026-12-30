//! Reading the log a card guard keeps of what it refused: one JSON object a line,
//! `{"at":"2026-01-31 09:30","tool":"post_pr","cwd":"…","card":"…","why":"…"}`.
//!
//! `at` can also be an ISO time or a Unix time. The place read up to is stored with the rows
//! (`Store::take_guard_log`). A line still being written waits for its line break.
use super::*;
use sha2::Digest;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// The most one pass reads at once. A longer line is no refusal.
const CHUNK: usize = 1 << 20;
/// How much of the file's start tells it apart from the one that takes its place.
const HEAD: u64 = 256;

/// Where the log is. `MUSTER_CARD_GUARD_LOG` names another file, or `off` for none.
pub(super) fn path() -> Option<PathBuf> {
    match std::env::var_os("MUSTER_CARD_GUARD_LOG") {
        Some(v) if v.to_str().is_some_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "" | "0" | "off" | "false" | "no")) => None,
        Some(v) => Some(v.into()),
        // Unit tests never read the owner's log.
        None if cfg!(test) => None,
        None => Some(crate::paths::home_dir().join(".local/state/card-guard/refused.jsonl")),
    }
}

/// How far the log has been read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogMark {
    offset: u64,
    /// A digest of the first `head_len` bytes. Another start is another file, even one that has
    /// grown past `offset` already.
    head_len: u64,
    head: String,
    /// The newest time read. When the file is replaced, earlier lines in the new one were read
    /// before.
    last_at: i64,
}

impl LogMark {
    pub const KEY: &str = "card-guard-log";
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Line {
    pub at: i64,
    pub tool: String,
    pub cwd: String,
    pub card: String,
    pub why: String,
}

/// None: not a refusal. Bytes that aren't UTF-8 are replaced, so they cost no more than themselves.
pub(super) fn parse(line: &[u8], now: i64) -> Option<Line> {
    let v: Value = serde_json::from_str(String::from_utf8_lossy(line).trim()).ok()?;
    let text = |key: &str| v[key].as_str().unwrap_or_default().trim().to_string();
    let tool = text("tool");
    (!tool.is_empty()).then(|| Line { at: time(&v["at"], now), tool, cwd: text("cwd"), card: text("card"), why: text("why") })
}

/// `at` in Unix ms. One that doesn't read, or lies ahead, counts as now.
fn time(at: &Value, now: i64) -> i64 {
    let unix = |n: i64| if n.abs() < 100_000_000_000 { n.saturating_mul(1000) } else { n };
    let read = match at {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).map(unix),
        Value::String(s) => {
            let s = s.trim();
            s.parse::<i64>().ok().map(unix)
                .or_else(|| s.parse::<jiff::Timestamp>().ok().map(|t| t.as_millisecond()))
                .or_else(|| ["%Y-%m-%d %H:%M", "%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M", "%Y-%m-%dT%H:%M:%S"].iter()
                    .find_map(|f| jiff::civil::DateTime::strptime(f, s).ok())
                    .and_then(|t| t.to_zoned(jiff::tz::TimeZone::system()).ok())
                    .map(|t| t.timestamp().as_millisecond()))
        }
        _ => None,
    };
    read.filter(|t| (1..=now).contains(t)).unwrap_or(now)
}

struct Chunk {
    mark: LogMark,
    lines: Vec<Line>,
    /// The first ever read.
    first: bool,
}

/// The whole lines after `before`. None: nothing new.
fn read(path: &Path, before: Option<&LogMark>, now: i64) -> Result<Option<Chunk>> {
    use std::os::unix::fs::OpenOptionsExt;
    // A FIFO must not hold up the check.
    let mut file = match std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("opening {}", path.display())),
    };
    let meta = file.metadata()?;
    anyhow::ensure!(meta.is_file(), "{} is not a regular file", path.display());
    let mut head = |len: u64| -> Result<String> {
        file.seek(SeekFrom::Start(0))?;
        let mut start = Vec::new();
        file.by_ref().take(len).read_to_end(&mut start)?;
        Ok(sha2::Sha256::digest(&start).iter().map(|b| format!("{b:02x}")).collect())
    };
    let same = before.filter(|m| m.offset <= meta.len()).map(|m| Ok::<_, anyhow::Error>((m, head(m.head_len)?)))
        .transpose()?.filter(|(m, head)| m.head == *head).map(|(m, _)| m);
    let offset = same.map_or(0, |m| m.offset);
    // What the first read finds can be months old. Older than a day, it can't open the card.
    let last_at = before.map_or(now.saturating_sub(WINDOW_MS), |m| m.last_at);

    file.seek(SeekFrom::Start(offset))?;
    let mut data = Vec::new();
    file.by_ref().take(CHUNK as u64).read_to_end(&mut data)?;
    let whole = match data.iter().rposition(|b| *b == b'\n') {
        Some(end) => end + 1,
        // Pass over a line too long to be one. Its end won't read as one either.
        None if data.len() == CHUNK => CHUNK,
        None => 0,
    };
    if whole == 0 && (same.is_some() || before.is_none()) {
        return Ok(None);
    }
    let mut lines: Vec<Line> = data[..whole].split(|b| *b == b'\n').filter_map(|l| parse(l, now)).collect();
    if same.is_none() {
        lines.retain(|l| l.at >= last_at);
    }
    let offset = offset + whole as u64;
    let head_len = offset.min(HEAD);
    file.seek(SeekFrom::Start(0))?;
    let mut start = Vec::new();
    file.by_ref().take(head_len).read_to_end(&mut start)?;
    let mark = LogMark {
        offset, head_len,
        head: sha2::Sha256::digest(&start).iter().map(|b| format!("{b:02x}")).collect(),
        last_at: lines.iter().map(|l| l.at).fold(last_at, i64::max),
    };
    Ok(Some(Chunk { mark, lines, first: before.is_none() }))
}

/// The session folder that `cwd` is in, and who works there. More than one could: then nobody.
fn whose(hub: &Hub, cwd: &str) -> (String, Actor) {
    let inside = |dir: &str| {
        let dir = Path::new(dir);
        // Half the disk is in the home folder, so being in it says nothing.
        Path::new(cwd) == dir || (Path::new(cwd).starts_with(dir) && dir != Path::new("/") && dir != crate::paths::home_dir())
    };
    let agents = hub.agents().list();
    let live: std::collections::HashSet<_> = hub.live_session_ids().into_iter().collect();
    // (the folder, how likely, who)
    let mut found: Vec<(String, (bool, bool), Actor)> = Vec::new();
    for a in agents.iter().filter(|a| inside(&a.home_dir)) {
        let actor = Actor { agent_id: Some(a.id), name: Some(a.name.clone()), session_id: a.session_id, dirs: vec![] };
        found.push((a.home_dir.clone(), (true, true), actor));
    }
    for s in hub.sessions().into_iter().filter(|s| s.kind != SessionKind::Shell) {
        let channel = hub.channel(s.channel_id).map(|c| c.cwd);
        for dir in [Some(s.cwd.clone()), channel].into_iter().flatten().filter(|d| inside(d)) {
            // Muster runs the guards of the other CLIs and records those refusals itself, so a
            // line without a row is most likely Claude Code's.
            found.push((dir, (s.kind == SessionKind::Claude, live.contains(&s.id)), Actor { dirs: vec![], ..Actor::session(hub, s.id) }));
        }
    }
    let Some(dir) = found.iter().map(|(dir, ..)| dir).max_by_key(|d| Path::new(d).components().count()).cloned() else {
        return (cwd.into(), Actor::default());
    };
    found.retain(|(d, ..)| Path::new(d) == Path::new(&dir));
    let best = found.iter().map(|(_, rank, _)| *rank).max();
    let key = |a: &Actor| (a.agent_id, a.agent_id.map_or(a.session_id, |_| None));
    let mut who: Vec<Actor> = Vec::new();
    for (_, rank, actor) in found {
        if Some(rank) == best && !who.iter().any(|w| key(w) == key(&actor)) { who.push(actor) }
    }
    let one = if who.len() == 1 { who.remove(0) } else { Actor::default() };
    (dir, one)
}

/// Where Muster runs the guards on card-writer's words (`card_writer::guard_config`). Refusals
/// there go back to card-writer or are published as they were posted: nobody is stopped.
fn writer_dirs(hub: &Hub, now: i64) -> Result<Vec<String>> {
    let writer = crate::card_writer::setting(hub)?;
    let mut dirs = Vec::new();
    if writer != "off" {
        dirs.push(hub.agents().get(&writer).map_or_else(|| "/".into(), |a| a.home_dir));
    }
    // Its last jobs outlive the setting.
    dirs.extend(hub.store().card_writers(now.saturating_sub(WINDOW_MS))?.into_iter().filter_map(|id| hub.agents().by_id(id)).map(|a| a.home_dir));
    Ok(dirs)
}

/// Read what is new in the log at `path`. Returns how many refusals it held.
pub(super) fn ingest(hub: &Hub, path: &Path, now: i64) -> Result<usize> {
    let mut count = 0;
    loop {
        let before = hub.store().guard_log_mark()?;
        let Some(Chunk { mark, lines, first }) = read(path, before.as_ref(), now)? else { return Ok(count) };
        let writers = if lines.is_empty() { vec![] } else { writer_dirs(hub, now)? };
        let mut events = Vec::new();
        for line in lines.into_iter().filter(|l| !writers.contains(&l.cwd)) {
            let (dir, who) = whose(hub, &line.cwd);
            // No row was kept yet when this one's retry went through.
            if first && hub.store().posted_since(&who, tool_name(&line.tool), line.at)? { continue }
            let mut e = New::at(line.at, Kind::GuardDenied, who, &line.tool, None, &line.why, GUARD_LOG);
            e.details.cwd = Some(line.cwd);
            e.details.dir = Some(dir).filter(|d| !d.is_empty());
            e.details.card = Some(bounded(&line.card, NAME_MAX)).filter(|c| !c.is_empty());
            events.push(e);
        }
        // False: another pass read the same lines first. Go on from where it stopped.
        if hub.store().take_guard_log(before.as_ref(), &mark, &events)? {
            count += events.len();
        }
    }
}
