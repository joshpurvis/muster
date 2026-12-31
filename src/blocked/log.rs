//! Reading the log a card guard keeps of what it refused: one JSON object a line,
//! `{"at":"2026-01-31 09:30","tool":"post_pr","cwd":"…","card":"…","why":"…"}`.
//!
//! `at` can also be an ISO time or a Unix time. The place read up to is stored with the rows
//! (`Store::take_guard_log`). A line still being written waits for its line break.
//!
//! Three things keep the count right:
//! - The first read, a file that took the log's place and a damaged mark all start a scan of what the
//!   file holds at that moment ([`Scan`]). It takes the last day, and leaves out each line as often
//!   as it was read before.
//! - A success keeps where the log ended then ([`Success`]). A line that began before that is about
//!   an earlier try, however late it is read, so the call that succeeds needn't wait for the log.
//! - Two equal lines in one file are two refusals. A new file that starts with a line equal to one
//!   from the same minute in the old file can't be told from a kept one, so that counts as kept.
use super::*;
use sha2::Digest;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// The most read at once. A longer line is no refusal.
const CHUNK: usize = 1 << 20;
/// The most chunks one check reads. The next one goes on from there.
const CHUNKS: usize = 8;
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

fn digest(bytes: &[u8]) -> String {
    sha2::Sha256::digest(bytes).iter().take(16).map(|b| format!("{b:02x}")).collect()
}

/// A place in one log file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    end: u64,
    /// A digest of the file's first `head_len` bytes. Another start is another file, even one that
    /// has grown past `end` already.
    head_len: usize,
    head: String,
}

impl Place {
    /// `start`: the file's first bytes, at most `HEAD`.
    fn new(end: u64, start: &[u8]) -> Self {
        let head_len = start.len().min(end.min(HEAD) as usize);
        Place { end, head_len, head: digest(&start[..head_len]) }
    }

    fn in_file(&self, start: &[u8]) -> bool {
        start.get(..self.head_len).is_some_and(|head| digest(head) == self.head)
    }
}

/// How far the log has been read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogMark {
    place: Place,
    /// The scan that isn't finished yet.
    scan: Option<Scan>,
}

impl LogMark {
    pub const KEY: &str = "card-guard-log";
}

/// Reading a file from its start, over as many checks as it takes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Scan {
    /// Where the file ended when the scan began. A line that starts after it is an ordinary one.
    until: u64,
    /// Older lines can't open the card.
    since: i64,
    /// Nothing was known of the log, so what was posted since a refusal has to tell.
    first: bool,
}

/// The last time an actor got through with a tool.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Success {
    pub at: i64,
    pub agent_id: Option<i64>,
    pub session_id: Option<SessionId>,
    pub dirs: Vec<String>,
    /// Where the log ended then.
    pub place: Place,
}

impl Success {
    /// Did this come after the refusal in `line` of the file that starts with `start`? The actors
    /// match as in the store's `mine`.
    pub(crate) fn settles(&self, e: &New, line: &PassLine, start: &[u8]) -> bool {
        let same = match (e.actor.agent_id, e.actor.session_id) {
            (Some(agent), _) if self.agent_id.is_some() => self.agent_id == Some(agent),
            (None, None) => e.details.dir.as_ref().is_some_and(|d| self.dirs.contains(d)),
            (_, session) => session.is_some() && self.session_id == session,
        };
        same && (line.until < self.at || (line.start < self.place.end && self.place.in_file(start)))
    }
}

/// What one read of the log adds to the ledger.
pub struct Pass {
    pub mark: LogMark,
    /// The file's first bytes.
    pub start: Vec<u8>,
    /// A scan begins here.
    pub restart: bool,
    pub lines: Vec<PassLine>,
    pub now: i64,
}

pub struct PassLine {
    pub digest: String,
    pub at: i64,
    /// The last moment `at` can mean.
    pub until: i64,
    /// Where it starts in the file.
    pub start: u64,
    /// It may have been read before.
    pub scan: bool,
    /// None: it stopped nobody, or no longer does.
    pub event: Option<New>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Line {
    pub at: i64,
    /// The last moment `at` can mean: many logs name only the minute.
    pub until: i64,
    /// Its time could be read.
    pub dated: bool,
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
    let time = time(&v["at"]).filter(|(at, _)| (1..=now).contains(at));
    // One that doesn't read, or lies ahead, counts as now.
    let (at, until) = time.unwrap_or((now, now));
    (!tool.is_empty()).then(|| Line { at, until, dated: time.is_some(), tool, cwd: text("cwd"), card: text("card"), why: text("why") })
}

/// The first and last moment `at` can mean, in Unix ms.
fn time(at: &Value) -> Option<(i64, i64)> {
    let unix = |n: i64| if n.unsigned_abs() < 100_000_000_000 { (n * 1000, n * 1000 + 999) } else { (n, n) };
    let local = |s: &str, format: &str, span: i64| {
        let t = jiff::civil::DateTime::strptime(format, s).ok()?.to_zoned(jiff::tz::TimeZone::system()).ok()?;
        Some((t.timestamp().as_millisecond(), t.timestamp().as_millisecond() + span - 1))
    };
    match at {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).map(unix),
        Value::String(s) => {
            let s = s.trim();
            s.parse::<i64>().ok().map(unix)
                .or_else(|| s.parse::<jiff::Timestamp>().ok().map(|t| (t.as_millisecond(), t.as_millisecond() + 999)))
                .or_else(|| [("%Y-%m-%d %H:%M", 60_000), ("%Y-%m-%d %H:%M:%S", 1000), ("%Y-%m-%dT%H:%M", 60_000), ("%Y-%m-%dT%H:%M:%S", 1000)]
                    .iter().find_map(|(format, span)| local(s, format, *span)))
        }
        _ => None,
    }
}

struct Chunk {
    mark: LogMark,
    start: Vec<u8>,
    /// The scan these lines belong to, up to its end.
    scan: Option<Scan>,
    restart: bool,
    /// Each with where it starts and its digest.
    lines: Vec<(u64, String, Line)>,
}

/// The log, how long it is and its first bytes. None: no file.
fn open(path: &Path) -> Result<Option<(std::fs::File, u64, Vec<u8>)>> {
    use std::os::unix::fs::OpenOptionsExt;
    // A FIFO must not hold up the check.
    let mut file = match std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("opening {}", path.display())),
    };
    let meta = file.metadata()?;
    anyhow::ensure!(meta.is_file(), "{} is not a regular file", path.display());
    let mut start = Vec::new();
    file.by_ref().take(HEAD).read_to_end(&mut start)?;
    Ok(Some((file, meta.len(), start)))
}

/// Where the log at `path` ends now, a line still being written included. None: no log.
pub(super) fn place(path: &Path) -> Option<Place> {
    let (_, len, start) = keep("looking at the guard log", open(path))??;
    Some(Place::new(len, &start))
}

/// The whole lines after `before`. None: nothing new.
fn read(path: &Path, before: Option<&LogMark>, now: i64) -> Result<Option<Chunk>> {
    let Some((mut file, len, start)) = open(path)? else { return Ok(None) };
    let same = before.filter(|m| m.place.end <= len && m.place.in_file(&start));
    let (offset, scan) = match same {
        Some(m) => (m.place.end, m.scan.clone()),
        None => (0, Some(Scan { until: len, since: now.saturating_sub(WINDOW_MS), first: before.is_none() })),
    };
    file.seek(SeekFrom::Start(offset))?;
    let mut data = Vec::new();
    file.by_ref().take(CHUNK as u64).read_to_end(&mut data)?;
    let whole = match data.iter().rposition(|b| *b == b'\n') {
        Some(end) => end + 1,
        // Pass over a line too long to be one. Its end won't read as one either.
        None if data.len() == CHUNK => CHUNK,
        // A new file with nothing whole in it yet stays a new file for the next check.
        None => return Ok(None),
    };
    let mut lines = Vec::new();
    let mut at = offset;
    for raw in data[..whole].split_inclusive(|b| *b == b'\n') {
        // In a scan, a line of unknown age can be months old.
        let old = |l: &Line| scan.as_ref().is_some_and(|s| at < s.until && (!l.dated || l.at < s.since));
        if let Some(line) = parse(raw, now).filter(|l| !old(l)) {
            lines.push((at, digest(raw.trim_ascii()), line));
        }
        at += raw.len() as u64;
    }
    let mark = LogMark { place: Place::new(at, &start), scan: scan.clone().filter(|s| at < s.until) };
    Ok(Some(Chunk { mark, start, scan, restart: same.is_none(), lines }))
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

/// Read what is new in the log at `path`, at most `CHUNKS` chunks of it. Returns how many refusals
/// that held.
pub(super) fn ingest(hub: &Hub, path: &Path, now: i64) -> Result<usize> {
    let mut count = 0;
    let mut known: HashMap<String, (String, Actor)> = HashMap::new();
    for _ in 0..CHUNKS {
        let before = hub.store().guard_log_mark()?;
        let Some(chunk) = read(path, before.as_ref(), now)? else { break };
        let writers = if chunk.lines.is_empty() { vec![] } else { writer_dirs(hub, now)? };
        let mut lines = Vec::new();
        for (start, digest, line) in chunk.lines {
            let scan = chunk.scan.as_ref().filter(|s| start < s.until);
            let (dir, who) = known.entry(line.cwd.clone()).or_insert_with(|| whose(hub, &line.cwd)).clone();
            let stopped = !writers.contains(&line.cwd)
                // Nothing was kept yet when this one's retry went through.
                && !(scan.is_some_and(|s| s.first) && hub.store().posted_since(&who, tool_name(&line.tool), line.at)?);
            let event = stopped.then(|| {
                let mut e = New::at(line.at, Kind::GuardDenied, who, &line.tool, None, &line.why, GUARD_LOG);
                e.details.cwd = Some(line.cwd);
                e.details.dir = Some(dir).filter(|d| !d.is_empty());
                e.details.card = Some(bounded(&line.card, NAME_MAX)).filter(|c| !c.is_empty());
                e
            });
            lines.push(PassLine { digest, at: line.at, until: line.until, start, scan: scan.is_some(), event });
        }
        let pass = Pass { mark: chunk.mark, start: chunk.start, restart: chunk.restart, lines, now };
        // None: another pass read the same lines first. Go on from where it stopped.
        let new = hub.store().take_guard_log(before.as_ref(), &pass)?.unwrap_or(0);
        if new > 0 { changed(hub) }
        count += new;
    }
    Ok(count)
}
