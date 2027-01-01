//! The ledger of stopped work (`blocked_events`) and the one card about it. src/blocked.rs says
//! what goes in and when the card opens.
use super::*;
use crate::blocked::{Actor, Alert, Details, Event, GUARD_LOG, Kind, LIST_MAX, LogMark, NOTICE_MS, New, PAIR_MS, Pass, Place, Success, WINDOW_MS};
use crate::cards::{self, Card};
use std::collections::{HashMap, hash_map::Entry};

/// The most open rows of one kind for one agent, tool and target (`make_room`). What the hop limit
/// stopped counts as a kind of its own.
const GROUP_MAX: usize = 50;
const COLUMNS: &str = "id, created_at, kind, agent_id, agent_name, session_id, tool, target, reason, source,
    resolved_at, dismissed_at, details";
/// A row that a listing can show. A damaged one and one of a newer backend's kind take no place in it,
/// and don't count as open either: nobody could dismiss them.
const LISTED: &str = "kind IN ('guard_denied', 'card_bounced', 'mcp_refused') AND typeof(created_at)='integer'";
/// `details.<field>`, or NULL when the details don't read.
macro_rules! detail {
    ($field:literal) => {
        concat!("CASE WHEN json_valid(details) THEN json_extract(details, '$.", $field, "') END")
    };
}

/// What a dismissal did (`Store::dismiss_blocked`).
pub struct Dismissed {
    /// How many of the named rows were still open.
    pub rows: usize,
    /// How many are open now.
    pub open: usize,
    /// The card about blocked work, if this changed it.
    pub card: Option<Card>,
}

fn row_event(r: &Row<'_>) -> rusqlite::Result<Option<Event>> {
    let text = |i: usize| -> rusqlite::Result<Option<String>> { Ok(r.get::<_, Record>(i)?.0) };
    // A kind a newer backend added.
    let Some(kind) = text(2)?.as_deref().and_then(Kind::parse) else { return Ok(None) };
    Ok(Some(Event {
        id: r.get(0)?,
        created_at: r.get(1)?,
        kind,
        agent_id: r.get(3)?,
        agent_name: text(4)?,
        session_id: r.get(5)?,
        tool: text(6)?.unwrap_or_default(),
        target: text(7)?,
        reason: text(8)?.unwrap_or_default(),
        source: text(9)?.unwrap_or_default(),
        resolved_at: r.get(10)?,
        dismissed_at: r.get(11)?,
        details: text(12)?.and_then(|d| serde_json::from_str(&d).ok()).unwrap_or_default(),
    }))
}

/// The events `filter` picks. A damaged row is left out: it must not hide the others.
fn read(conn: &Connection, filter: &str, params: impl rusqlite::Params) -> anyhow::Result<Vec<Event>> {
    let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM blocked_events WHERE {filter}"))?;
    let rows = stmt.query_map(params, row_event)?;
    Ok(rows.filter_map(|r| r.unwrap_or_else(|e| {
        tracing::warn!("skipping a blocked work row that doesn't read: {e}");
        None
    })).collect())
}

fn save_details(conn: &Connection, id: i64, details: &Details) -> anyhow::Result<()> {
    conn.execute("UPDATE blocked_events SET details=?2 WHERE id=?1", params![id, serde_json::to_string(details)?])?;
    Ok(())
}

/// Is a row about the actor with this `agent` and `session` (SQL parameters)? Its agent says so, or
/// its session if either names no agent. Only a line of the guard log that names neither goes by
/// its folder, one of `dirs`: another agent can work in the same one.
fn mine(agent: &str, session: &str, dirs: &str) -> String {
    format!("CASE WHEN agent_id IS NOT NULL AND {agent} IS NOT NULL THEN agent_id={agent}
        WHEN agent_id IS NOT NULL OR session_id IS NOT NULL THEN session_id={session}
        ELSE {} IN (SELECT value FROM json_each({dirs})) END", detail!("dir"))
}

/// Add a row, settled already if `resolved_at` says so. Returns its id.
fn insert(conn: &Connection, e: &New, resolved_at: Option<i64>) -> anyhow::Result<i64> {
    let who = &e.actor;
    conn.execute("INSERT INTO blocked_events(created_at, kind, agent_id, agent_name, session_id, tool, target, reason, source, resolved_at, details)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![e.created_at, e.kind.as_str(), who.agent_id, who.name, who.session_id, e.tool, e.target, e.reason, e.source, resolved_at,
            serde_json::to_string(&e.details)?])?;
    let id = conn.last_insert_rowid();
    if resolved_at.is_none() { make_room(conn, e)?; }
    Ok(id)
}

/// Keep a loop from filling the database. Past `GROUP_MAX` open rows about the same thing the second
/// oldest goes, and the next one counts it. So a new refusal always has a row of its own, never the
/// one of a refusal the human has on the card. The oldest row still says since when, and the newest
/// ones have the exact times that the card's 24 hours go by. What the hop limit stopped is on the
/// card and the other messaging limits aren't, so neither makes room for the other.
fn make_room(conn: &Connection, e: &New) -> anyhow::Result<()> {
    let who = &e.actor;
    let mut group = read(conn, &format!("kind=?1 AND tool=?2 AND target IS ?3 AND resolved_at IS NULL AND dismissed_at IS NULL
        AND CASE WHEN ?4 IS NOT NULL THEN agent_id=?4 WHEN ?5 IS NOT NULL THEN agent_id IS NULL AND session_id=?5
            ELSE agent_id IS NULL AND session_id IS NULL AND {} IS ?6 END
        AND ({} IS NOT NULL)=?7 ORDER BY created_at, id", detail!("dir"), detail!("hop")),
        params![e.kind.as_str(), e.tool, e.target, who.agent_id, who.session_id, e.details.dir, e.details.hop.is_some()])?;
    while group.len() > GROUP_MAX {
        let gone = group.remove(1);
        group[1].details.repeats += 1 + gone.details.repeats;
        save_details(conn, group[1].id, &group[1].details)?;
        conn.execute("DELETE FROM blocked_events WHERE id=?1", [gone.id])?;
    }
    Ok(())
}

/// Refusals of `e`'s tool in `e`'s folder around the same time, logged (`logged`) or recorded by
/// Muster itself.
fn around(conn: &Connection, e: &New, logged: bool) -> anyhow::Result<Vec<Event>> {
    read(conn, &format!("kind='guard_denied' AND tool=?1 AND (source=?2)=?3 AND created_at BETWEEN ?4 AND ?5 AND {}=?6 ORDER BY id", detail!("cwd")),
        params![e.tool, GUARD_LOG, logged, e.created_at.saturating_sub(PAIR_MS), e.created_at.saturating_add(PAIR_MS), e.details.cwd])
}

/// The refusal Muster recorded that `line`, from the guard log, is about. It takes the line, once
/// for each guard that said it.
fn claim(conn: &Connection, line: &New) -> anyhow::Result<bool> {
    for mut e in around(conn, line, false)? {
        if e.details.take(&line.reason) {
            save_details(conn, e.id, &e.details)?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// One of the cards Muster keeps itself (`cards::WATCHDOG`), as its row has it.
pub(super) struct OwnCard {
    /// The card, while it is open. A damaged one counts as none, and the next one takes its row.
    pub open: Option<Card>,
    /// The row says it is open, whether or not the card reads.
    pub was_open: bool,
    /// The row's id and revision.
    pub row: Option<(i64, i64)>,
}

impl OwnCard {
    pub(super) fn read(conn: &Connection, key: &str) -> anyhow::Result<Self> {
        let row: Option<(i64, i64, Record, Record)> = conn.query_row("SELECT id, updated_at, status, record FROM cards WHERE source=?1 AND external_id=?2",
            [cards::WATCHDOG, key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional()?;
        let was_open = row.as_ref().is_some_and(|(_, _, status, _)| status.0.as_deref() == Some("open"));
        Ok(OwnCard {
            was_open,
            row: row.as_ref().map(|(id, at, ..)| (*id, *at)),
            open: row.filter(|_| was_open).and_then(|(id, _, _, record)| record.card()
                .inspect_err(|e| tracing::warn!(card = id, key, "replacing a card of Muster's own that doesn't read: {e:#}")).ok())
                .filter(|c| c.status == "open"),
        })
    }

    /// Save `card` in this row, or in a new one if there is none.
    pub(super) fn write(row: Option<(i64, i64)>, tx: &rusqlite::Transaction, mut card: Card) -> anyhow::Result<Card> {
        if let Some((id, _)) = row {
            card.id = id;
        }
        let rearmed = Store::write_card(tx, &mut card, row.map(|(_, at)| at), |_| Ok(()))?;
        debug_assert!(rearmed.is_empty(), "nothing waits for a card of Muster's own");
        Ok(card)
    }
}

impl Store {
    /// Keep one stopped call. Returns its id.
    ///
    /// The guard log can name the same refusal. Whichever comes second joins the first: a line
    /// finds its refusal in `take_guard_log`, and a refusal finds its lines here.
    pub fn record_blocked(&self, e: &New) -> anyhow::Result<i64> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let mut e = e.clone();
        let mut lines = Vec::new();
        if e.kind == Kind::GuardDenied {
            for line in around(&tx, &e, true)?.into_iter().filter(Event::open) {
                if e.details.take(&line.reason) {
                    e.details.repeats += line.details.repeats;
                    lines.push(line.id);
                }
            }
        }
        let id = if let Some((first, rest)) = lines.split_first() {
            // The line's row stays, so a card about it still names it.
            let who = &e.actor;
            tx.execute("UPDATE blocked_events SET agent_id=?2, agent_name=?3, session_id=?4, target=?5, reason=?6, source=?7, details=?8 WHERE id=?1",
                params![first, who.agent_id, who.name, who.session_id, e.target, e.reason, e.source, serde_json::to_string(&e.details)?])?;
            for id in rest {
                tx.execute("DELETE FROM blocked_events WHERE id=?1", [id])?;
            }
            *first
        } else {
            insert(&tx, &e, None)?
        };
        tx.commit()?;
        Ok(id)
    }

    /// Keep what a stopped message leaves for the human. Returns the timeline entries it added, to
    /// show in open windows.
    pub fn record_alert(&self, alert: &Alert) -> anyhow::Result<Vec<crate::model::Event>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let told = Self::record_alert_on(&tx, alert)?;
        tx.commit()?;
        Ok(told)
    }

    /// The timelines hear of the same call, for the same receiver, once in `NOTICE_MS` while the last
    /// refusal is open. That is decided in the transaction that adds the row, so of two callers at once
    /// one tells. A refused reply is kept once, whoever finishes its delivery.
    pub(super) fn record_alert_on(tx: &Connection, alert: &Alert) -> anyhow::Result<Vec<crate::model::Event>> {
        if let Some(row) = &alert.row {
            if row.details.msg.is_some() && tx.prepare(&format!("SELECT 1 FROM blocked_events WHERE kind='mcp_refused' AND tool=?1 AND {}=?2", detail!("msg")))?
                .exists(params![row.tool, row.details.msg])? {
                return Ok(Vec::new());
            }
            let told = tx.prepare(&format!("SELECT 1 FROM blocked_events WHERE resolved_at IS NULL AND dismissed_at IS NULL
                AND kind='mcp_refused' AND {} IS NOT NULL AND created_at >= ?1 AND tool=?2
                AND lower(coalesce(target, ''))=lower(coalesce(?3, '')) AND {}", detail!("hop"), mine("?4", "?5", "'[]'")))?
                .exists(params![row.created_at - NOTICE_MS, row.tool, row.target, row.actor.agent_id, row.actor.session_id])?;
            insert(tx, row, None)?;
            if told { return Ok(Vec::new()) }
        }
        let (kind, ts) = (EventKind::System, now_ms());
        alert.notices.iter().map(|n| {
            let id = Self::insert_event_on(tx, Some(n.channel), n.session, kind, &n.data, ts)?;
            Ok(crate::model::Event { id, channel_id: Some(n.channel), session_id: n.session, kind, data: n.data.clone(), ts })
        }).collect()
    }

    /// `who` got through with `tool`: settle what stopped it there before. A messaging limit is
    /// about one receiver, so only the same `target` settles its refusals. `kinds`: which to settle.
    /// `log`: where the guard log ended then. It is kept, so that a line from before the success
    /// that is read after it counts as settled (`take_guard_log`). Returns how many it settled.
    pub fn resolve_blocked(&self, who: &Actor, tool: &str, target: Option<&str>, kinds: &[Kind], now: i64, log: Option<Place>) -> anyhow::Result<usize> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let settled = tx.execute(&format!("UPDATE blocked_events SET resolved_at=?1 WHERE resolved_at IS NULL AND tool=?2
            AND kind IN (SELECT value FROM json_each(?3))
            AND (kind<>'mcp_refused' OR lower(coalesce(target, ''))=lower(coalesce(?4, ''))) AND {}", mine("?5", "?6", "?7")),
            params![now, tool, serde_json::to_string(kinds)?, target, who.agent_id, who.session_id, serde_json::to_string(&who.dirs)?])?;
        if let (Some(actor), Some(place)) = (who.key(), log) {
            let success = Success { at: now, agent_id: who.agent_id, session_id: who.session_id, dirs: who.dirs.clone(), place };
            tx.execute("INSERT INTO blocked_successes(actor, tool, at, record) VALUES (?1, ?2, ?3, ?4)
                ON CONFLICT(actor, tool) DO UPDATE SET at=excluded.at, record=excluded.record",
                params![actor, tool, now, serde_json::to_string(&success)?])?;
        }
        tx.commit()?;
        Ok(settled)
    }

    /// Settle cards card-writer sent back: all that `who` posted with `tool`, and any about
    /// `target`. Returns how many.
    pub fn resolve_bounced(&self, who: Option<&Actor>, tool: &str, target: &str, now: i64) -> anyhow::Result<usize> {
        Ok(self.conn.lock().execute(&format!("UPDATE blocked_events SET resolved_at=?1 WHERE resolved_at IS NULL
            AND kind='card_bounced' AND tool=?2 AND (lower(target)=lower(?3) OR {})", mine("?4", "?5", "'[]'")),
            params![now, tool, target, who.and_then(|w| w.agent_id), who.and_then(|w| w.session_id)])?)
    }

    /// `who` no longer wants `target`, a card of theirs that card-writer sent back. Returns how many
    /// rows that settled.
    pub fn give_up_bounced(&self, who: &Actor, tool: &str, target: &str, now: i64) -> anyhow::Result<usize> {
        Ok(self.conn.lock().execute(&format!("UPDATE blocked_events SET resolved_at=?1 WHERE resolved_at IS NULL
            AND kind='card_bounced' AND tool=?2 AND lower(target)=lower(?3) AND {}", mine("?4", "?5", "'[]'")),
            params![now, tool, target, who.agent_id, who.session_id])?)
    }

    /// The tools guards refused agent `id` with no success since.
    pub fn denied_tools(&self, id: i64) -> anyhow::Result<Vec<String>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT DISTINCT CAST(tool AS TEXT) FROM blocked_events
            WHERE resolved_at IS NULL AND kind='guard_denied' AND agent_id=?1 LIMIT 100")?;
        Ok(stmt.query_map([id], |r| r.get(0))?.collect::<Result<_, _>>()?)
    }

    /// The ledger, newest first, at most `limit` (never more than `LIST_MAX`). `open`: only what is
    /// neither settled nor put aside.
    #[cfg(test)]
    pub fn blocked_events(&self, kind: Option<Kind>, open: bool, limit: usize) -> anyhow::Result<Vec<Event>> {
        Ok(self.list_blocked(kind, open, limit)?.0)
    }

    /// The ledger as `blocked_events` has it, and how many rows were open at that same moment. Newest is
    /// what was stopped last, not what was stored last: a line of the guard log can be read hours after.
    pub fn list_blocked(&self, kind: Option<Kind>, open: bool, limit: usize) -> anyhow::Result<(Vec<Event>, usize)> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let events = read(&tx, &format!("(?1 IS NULL OR kind=?1) AND (?2=0 OR (resolved_at IS NULL AND dismissed_at IS NULL))
            AND {LISTED} ORDER BY created_at DESC, id DESC LIMIT ?3"), params![kind.map(Kind::as_str), open, limit.min(LIST_MAX)])?;
        Ok((events, Self::open_blocked_on(&tx)?))
    }

    /// How many rows are open.
    pub fn open_blocked(&self) -> anyhow::Result<usize> {
        Self::open_blocked_on(&self.conn.lock())
    }

    /// `open_blocked`, given to `tell` before anyone can change the ledger again. So of two changes at
    /// once, the count told last is the newest one. `tell` must not use the store.
    pub fn tell_open_blocked(&self, tell: impl FnOnce(usize)) -> anyhow::Result<()> {
        let conn = self.conn.lock();
        tell(Self::open_blocked_on(&conn)?);
        Ok(())
    }

    fn open_blocked_on(conn: &Connection) -> anyhow::Result<usize> {
        Ok(conn.query_row(&format!("SELECT count(*) FROM blocked_events WHERE resolved_at IS NULL AND dismissed_at IS NULL
            AND {LISTED}"), [], |r| r.get(0))?)
    }

    /// The human puts exactly these aside, and the card lets go of them in the same transaction: if the
    /// card can't be saved, they stay open and can be dismissed again.
    pub fn dismiss_blocked(&self, ids: &[i64], now: i64) -> anyhow::Result<Dismissed> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let rows = Self::dismiss_blocked_on(&tx, ids, now)?;
        let card = if rows > 0 { Self::refresh_watchdog_card_on(&tx, now, None)? } else { None };
        let open = Self::open_blocked_on(&tx)?;
        tx.commit()?;
        Ok(Dismissed { rows, open, card })
    }

    fn dismiss_blocked_on(conn: &Connection, ids: &[i64], now: i64) -> anyhow::Result<usize> {
        Ok(conn.execute("UPDATE blocked_events SET dismissed_at=?1 WHERE resolved_at IS NULL AND dismissed_at IS NULL
            AND id IN (SELECT value FROM json_each(?2))", params![now, serde_json::to_string(ids)?])?)
    }

    /// Retention: what was settled or put aside before `cutoff`. Open rows stay, whatever their age.
    pub(super) fn prune_blocked(conn: &Connection, cutoff: i64) -> anyhow::Result<usize> {
        conn.execute("DELETE FROM blocked_successes WHERE at < ?1", [cutoff])?;
        Ok(conn.execute("DELETE FROM blocked_events WHERE coalesce(resolved_at, dismissed_at) < ?1", [cutoff])?)
    }

    /// How far the guard log has been read. None: never, or the note about it is damaged.
    pub fn guard_log_mark(&self) -> anyhow::Result<Option<LogMark>> {
        Self::guard_log_mark_on(&self.conn.lock())
    }

    fn guard_log_mark_on(conn: &Connection) -> anyhow::Result<Option<LogMark>> {
        let raw: Option<Record> = conn.query_row("SELECT record FROM runtime_state WHERE key=?1", [LogMark::KEY], |r| r.get(0)).optional()?;
        Ok(raw.and_then(|r| r.0).and_then(|raw| serde_json::from_str(&raw).ok()))
    }

    /// Keep one pass over the guard log and how far it is read now, together: a crash neither loses
    /// a line nor counts it twice. Returns how many lines were new. None, with nothing kept: another
    /// pass moved on from `before`.
    ///
    /// `guard_log_lines` counts how often each line was read (`seen`). A file that takes the log's
    /// place can start with lines of the old one, and after a damaged mark all of them come again.
    /// Such a scan finds each as often as it was read before (`matched`), and only more of it is new.
    pub fn take_guard_log(&self, before: Option<&LogMark>, pass: &Pass) -> anyhow::Result<Option<usize>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        if Self::guard_log_mark_on(&tx)?.as_ref() != before {
            return Ok(None);
        }
        if pass.restart {
            tx.execute("UPDATE guard_log_lines SET matched=0 WHERE matched<>0", [])?;
        }
        let mut successes: HashMap<&str, Vec<Success>> = HashMap::new();
        let mut new = 0;
        for line in &pass.lines {
            if line.scan && tx.execute("UPDATE guard_log_lines SET matched=matched+1 WHERE digest=?1 AND matched<seen", [&line.digest])? > 0 {
                continue;
            }
            tx.execute("INSERT INTO guard_log_lines(digest, at, seen, matched) VALUES (?1, ?2, 1, ?3)
                ON CONFLICT(digest) DO UPDATE SET seen=seen+1, matched=matched+excluded.matched, at=max(at, excluded.at)",
                params![line.digest, line.at, line.scan])?;
            let Some(event) = &line.event else { continue };
            new += 1;
            if claim(&tx, event)? { continue }
            let known = match successes.entry(&event.tool) {
                Entry::Occupied(known) => known.into_mut(),
                Entry::Vacant(slot) => slot.insert(Self::successes(&tx, &event.tool)?),
            };
            let settled = known.iter().filter(|s| s.settles(event, line, &pass.start)).map(|s| s.at.max(event.created_at)).max();
            insert(&tx, event, settled)?;
        }
        // Older lines are no part of a scan.
        tx.execute("DELETE FROM guard_log_lines WHERE at < ?1", [pass.now.saturating_sub(2 * WINDOW_MS)])?;
        tx.execute("INSERT INTO runtime_state(key, record) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET record=excluded.record",
            params![LogMark::KEY, serde_json::to_string(&pass.mark)?])?;
        tx.commit()?;
        Ok(Some(new))
    }

    fn successes(conn: &Connection, tool: &str) -> anyhow::Result<Vec<Success>> {
        let mut stmt = conn.prepare_cached("SELECT record FROM blocked_successes WHERE tool=?1")?;
        let rows = stmt.query_map([tool], |r| r.get::<_, Record>(0))?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows.into_iter().filter_map(|r| serde_json::from_str(&r.0?).ok()).collect())
    }

    /// Agents card-writer's jobs went to since `since`.
    pub fn card_writers(&self, since: i64) -> anyhow::Result<Vec<i64>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT DISTINCT to_agent FROM agent_messages WHERE card_source IS NOT NULL AND created_at >= ?1")?;
        Ok(stmt.query_map([since], |r| r.get(0))?.collect::<Result<_, _>>()?)
    }

    /// Has `who` posted with `tool` since `at`?
    pub fn posted_since(&self, who: &Actor, tool: &str, at: i64) -> anyhow::Result<bool> {
        let sql = match tool {
            "post_question" => "SELECT 1 FROM questions WHERE (asker_agent=?1 OR (?1 IS NULL AND asker_session=?2)) AND created_at >= ?3",
            // Posting again keeps the row, so only the record has the time of the newest post.
            "post_pr" => "SELECT 1 FROM prs WHERE (poster_agent=?1 OR (?1 IS NULL AND poster_session=?2))
                AND coalesce(CASE WHEN json_valid(record) THEN json_extract(record, '$.created_at') END, created_at) >= ?3",
            "post_card" | "update_card" => "SELECT 1 FROM cards WHERE source=coalesce('agent:' || ?1, 'session:' || ?2) AND updated_at >= ?3",
            _ => return Ok(false),
        };
        Ok(self.conn.lock().prepare(sql)?.exists(params![who.agent_id, who.session_id, at])?)
    }

    /// Bring the one card about blocked work in line with the ledger: open it, change it in place,
    /// or withdraw it once everything on it is settled. Works from what is stored, so it can run at
    /// any time. `bounce_ms`: how long a returned card can wait before it joins. None: only what the
    /// hop limit stopped joins, and the card lets go of what is settled. Returns the card if it changed.
    pub fn refresh_watchdog_card(&self, now: i64, bounce_ms: Option<i64>) -> anyhow::Result<Option<Card>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let card = Self::refresh_watchdog_card_on(&tx, now, bounce_ms)?;
        tx.commit()?;
        Ok(card)
    }

    fn refresh_watchdog_card_on(tx: &rusqlite::Transaction, now: i64, bounce_ms: Option<i64>) -> anyhow::Result<Option<Card>> {
        let OwnCard { open, was_open, row } = OwnCard::read(tx, cards::WATCHDOG_KEY)?;
        let covered = open.as_ref().map(|c| c.covered_events.clone()).unwrap_or_default();
        let mut events = read(tx, &format!("resolved_at IS NULL AND dismissed_at IS NULL AND (kind='card_bounced'
            OR ((kind='guard_denied' OR (kind='mcp_refused' AND {} IS NOT NULL))
                AND (created_at >= ?1 OR id IN (SELECT value FROM json_each(?2))))) ORDER BY id", detail!("hop")),
            params![now.saturating_sub(WINDOW_MS), serde_json::to_string(&covered)?])?;
        if bounce_ms.is_none() {
            events.retain(|e| covered.contains(&e.id) || e.hop_limit());
        }
        let rollup = crate::blocked::rollup(events, &covered, now, bounce_ms.unwrap_or(i64::MAX));
        let next = match rollup {
            Some(rollup) => cards::watchdog_card(open, rollup, now)?,
            // A card that doesn't read waits for the full check, which knows all that is open.
            None if open.is_some() || (was_open && bounce_ms.is_some()) => Some(cards::withdraw_watchdog(open, now)?),
            None => None,
        };
        next.map(|card| OwnCard::write(row, tx, card)).transpose()
    }

    /// Save the blocked work card the human closed, and put aside what it was about and nothing else.
    pub fn dismiss_watchdog_card(&self, card: Card) -> anyhow::Result<Card> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let card = OwnCard::write(Some((card.id, card.updated_at)), &tx, card)?;
        Self::dismiss_blocked_on(&tx, &card.covered_events, now_ms())?;
        tx.commit()?;
        Ok(card)
    }

    /// Tests: keep every other user of the store waiting while `work` runs.
    #[cfg(test)]
    pub(crate) fn hold_for_test(&self, work: impl FnOnce()) {
        let _conn = self.conn.lock();
        work();
    }

    /// Tests: run SQL on the ledger, as damage on disk would.
    #[cfg(test)]
    pub(crate) fn blocked_sql_for_test(&self, sql: &str) {
        self.conn.lock().execute_batch(sql).unwrap();
    }
}

#[cfg(test)]
mod tests;
