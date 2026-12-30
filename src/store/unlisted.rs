//! Open pull requests that nobody posted: what GitHub last said, the card about them, and those the
//! human put aside. src/unlisted.rs says what goes on the card.
use super::blocked::OwnCard;
use super::*;
use crate::cards::{self, Card};
use crate::prs::LISTED_STATUSES;
use crate::unlisted::{Found, News, OnCard, Place, SHOWN_MAX, Unlisted};
use std::collections::HashMap;

/// The most pull requests kept as put aside. Past it the oldest go, and one of those that is still
/// open at the same commit comes back on the card.
const DISMISSED_MAX: usize = 5000;

impl Store {
    /// Take in `news` and bring the one card about unlisted pull requests in line: open it, change it
    /// in place, or withdraw it once none is left. Only a look at GitHub (`News::Found`) opens it.
    /// Returns the card if it changed.
    pub fn refresh_unlisted_card(&self, now: i64, news: News) -> anyhow::Result<Option<Card>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        match news {
            News::Found(found) => Self::take_in(&tx, found)?,
            News::Ended(repo, number) => Self::forget_open(&tx, repo, number)?,
            News::Posted => {}
        }
        let OwnCard { open, was_open, row } = OwnCard::read(&tx, cards::UNLISTED_KEY)?;
        let next = if open.is_none() && !matches!(news, News::Found(_)) {
            None
        } else {
            let on = Self::unlisted(&tx)?;
            if !on.prs.is_empty() {
                cards::unlisted_card(open, on, now)?
            } else if was_open {
                Some(cards::withdraw_unlisted(open, now)?)
            } else {
                None
            }
        };
        let card = next.map(|card| OwnCard::write(row, &tx, card)).transpose()?;
        tx.commit()?;
        Ok(card)
    }

    /// Keep what a sweep found. A repository without an answer stays as it was, and so does the part
    /// of one that the sweep didn't get to.
    fn take_in(tx: &rusqlite::Transaction, found: &Found) -> anyhow::Result<()> {
        let known: Vec<String> = tx.prepare("SELECT asked FROM unlisted_repos")?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        for asked in known.iter().filter(|asked| !found.repos.contains_key(*asked)) {
            tx.execute("DELETE FROM unlisted_repos WHERE asked=?1", [asked])?;
        }
        for (asked, reading) in &found.repos {
            let Some(r) = reading else { continue };
            let to = r.to.as_ref();
            tx.execute("INSERT OR REPLACE INTO unlisted_repos(asked, github, cursor, created_at, number) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![asked, r.github, to.map(|p| &p.cursor), to.map(|p| p.created_at), to.map(|p| p.number)])?;
            let (from, to) = (r.from.as_ref().map_or((i64::MIN, 0), |p| (p.created_at, p.number)), to.map_or((i64::MAX, i64::MAX as u64), |p| (p.created_at, p.number)));
            tx.execute("DELETE FROM unlisted_open WHERE repo=?1 AND (created_at, number) > (?2, ?3) AND (created_at, number) <= (?4, ?5)",
                params![r.github, from.0, from.1, to.0, to.1])?;
            let mut keep = tx.prepare_cached("INSERT OR REPLACE INTO unlisted_open(repo, number, created_at, head_sha, spelled, title, branch, author, base)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)")?;
            for p in &r.prs {
                keep.execute(params![r.github, p.number, p.created_at, p.head_sha, p.repo, p.title, p.branch, p.author, p.base])?;
            }
        }
        tx.execute("DELETE FROM unlisted_open WHERE repo NOT IN (SELECT github FROM unlisted_repos)", [])?;
        for (repo, number) in &found.ended {
            Self::forget_open(tx, repo, *number)?;
        }
        Ok(())
    }

    /// Pull request `number` of `repo`, by any of its names, is no longer open.
    fn forget_open(conn: &Connection, repo: &str, number: u64) -> anyhow::Result<()> {
        conn.execute("DELETE FROM unlisted_open WHERE number=?2 AND (repo=?1 OR repo IN (SELECT github FROM unlisted_repos WHERE asked=?1))",
            params![repo.to_ascii_lowercase(), number])?;
        Ok(())
    }

    /// The open pull requests that have no card and that the human didn't put aside at this commit,
    /// under any name of their repository: those open the longest, and how many more.
    fn unlisted(conn: &Connection) -> anyhow::Result<OnCard> {
        let listed = LISTED_STATUSES.map(|s| format!("'{}'", s.as_str())).join(", ");
        let mut stmt = conn.prepare_cached(&format!(
            "WITH listed AS MATERIALIZED (SELECT repo, number FROM prs WHERE status IN ({listed})),
                names(repo, name) AS MATERIALIZED (SELECT github, github FROM unlisted_repos UNION SELECT github, asked FROM unlisted_repos)
            SELECT spelled, number, head_sha, title, branch, author, base, created_at, COUNT(*) OVER () FROM unlisted_open o
            WHERE NOT EXISTS (SELECT 1 FROM listed l JOIN names n ON n.name=l.repo WHERE l.number=o.number AND n.repo=o.repo)
                AND NOT EXISTS (SELECT 1 FROM names n JOIN unlisted_dismissals d ON d.repo=n.name
                    WHERE n.repo=o.repo AND d.number=o.number AND d.head_sha=o.head_sha)
            ORDER BY created_at, repo, number LIMIT {SHOWN_MAX}"))?;
        let mut all = 0;
        let mut prs = stmt.query_map([], |r| {
            all = r.get(8)?;
            Ok(Unlisted {
                repo: r.get(0)?, number: r.get(1)?, head_sha: r.get(2)?, title: r.get(3)?, branch: r.get(4)?, author: r.get(5)?, base: r.get(6)?,
                created_at: r.get(7)?,
            })
        })?.collect::<Result<Vec<_>, _>>()?;
        prs.sort_by_key(|p| (p.repo.to_ascii_lowercase(), p.number));
        Ok(OnCard { more: all - prs.len(), prs })
    }

    /// Where the next sweep goes on, for each repository whose list the last one didn't finish.
    pub fn unlisted_places(&self) -> anyhow::Result<HashMap<String, Place>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT asked, cursor, created_at, number FROM unlisted_repos WHERE cursor IS NOT NULL")?;
        Ok(stmt.query_map([], |r| Ok((r.get(0)?, Place { cursor: r.get(1)?, created_at: r.get(2)?, number: r.get(3)? })))?.collect::<Result<_, _>>()?)
    }

    /// The repository on GitHub that each workspace's `origin` was when git last told, in lower case.
    pub fn workspace_repos(&self) -> anyhow::Result<HashMap<WorkspaceId, String>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT workspace_id, repo FROM workspace_repos")?;
        Ok(stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?)
    }

    /// Those are all.
    pub fn set_workspace_repos(&self, repos: &HashMap<WorkspaceId, String>) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM workspace_repos", [])?;
        for (id, repo) in repos {
            tx.execute("INSERT INTO workspace_repos(workspace_id, repo) VALUES (?1, ?2)", params![id, repo])?;
        }
        Ok(tx.commit()?)
    }

    /// Save the card about unlisted pull requests that the human closed, and put aside those on it,
    /// each at the commit it has there, and nothing else.
    pub fn dismiss_unlisted_card(&self, card: Card) -> anyhow::Result<Card> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let card = OwnCard::write(Some((card.id, card.updated_at)), &tx, card)?;
        for pr in card.unlisted.iter().flat_map(|on| &on.prs) {
            tx.execute("INSERT OR REPLACE INTO unlisted_dismissals(repo, number, head_sha, dismissed_at) VALUES (?1, ?2, ?3, ?4)",
                params![pr.repo.to_ascii_lowercase(), pr.number, pr.head_sha, now_ms()])?;
        }
        tx.execute("DELETE FROM unlisted_dismissals WHERE id <= (SELECT id FROM unlisted_dismissals ORDER BY id DESC LIMIT 1 OFFSET ?1)", [DISMISSED_MAX])?;
        tx.commit()?;
        Ok(card)
    }

    /// Tests: what the human put aside, oldest first.
    #[cfg(test)]
    pub(crate) fn unlisted_dismissals(&self) -> Vec<(String, u64, String)> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT repo, number, head_sha FROM unlisted_dismissals ORDER BY id").unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().collect::<Result<_, _>>().unwrap()
    }
}
