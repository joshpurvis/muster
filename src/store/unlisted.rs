//! The card about open pull requests that nobody posted, and those the human put aside.
//! src/unlisted.rs says what goes on the card.
use super::blocked::OwnCard;
use super::*;
use crate::cards::{self, Card};
use crate::prs::LISTED_STATUSES;
use crate::unlisted::{News, OnCard, Unlisted};

/// The most pull requests kept as put aside. Past it the oldest go, and one of those that is still
/// open at the same commit comes back on the card.
const DISMISSED_MAX: usize = 5000;

impl Store {
    /// Bring the one card about unlisted pull requests in line with `news`: open it, change it in
    /// place, or withdraw it once nothing on it is left. Only a look at GitHub (`News::Found`) puts
    /// a pull request on it. Returns the card if it changed.
    pub fn refresh_unlisted_card(&self, now: i64, news: News) -> anyhow::Result<Option<Card>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let OwnCard { open, was_open, row } = OwnCard::read(&tx, cards::UNLISTED_KEY)?;
        let on_card = open.as_ref().and_then(|c| c.unlisted.clone());
        if on_card.is_none() && !matches!(news, News::Found(_)) {
            return Ok(None);
        }
        let mut on = news.apply(on_card.unwrap_or_default());
        let mut left = Vec::new();
        for pr in on.prs {
            if !Self::settled(&tx, &pr)? { left.push(pr) }
        }
        on.prs = left;
        let next = if !on.prs.is_empty() {
            cards::unlisted_card(open, on.bounded(), now)?
        } else if was_open {
            Some(cards::withdraw_unlisted(open, now)?)
        } else {
            None
        };
        let Some(card) = next else { return Ok(None) };
        let card = OwnCard::write(row, &tx, card)?;
        tx.commit()?;
        Ok(Some(card))
    }

    /// Does `pr` have a card, or did the human put it aside at this commit?
    fn settled(conn: &Connection, pr: &Unlisted) -> anyhow::Result<bool> {
        let listed = LISTED_STATUSES.map(|s| format!("'{}'", s.as_str())).join(", ");
        let mut stmt = conn.prepare_cached(&format!("SELECT 1 FROM prs WHERE repo=?1 AND number=?2 AND status IN ({listed})
            UNION ALL SELECT 1 FROM unlisted_dismissals WHERE repo=?1 AND number=?2 AND head_sha=?3"))?;
        for repo in pr.repos() {
            if stmt.exists(params![repo, pr.number, pr.head_sha])? { return Ok(true) }
        }
        Ok(false)
    }

    /// The pull requests on the open card. None: no card is open.
    pub fn unlisted_on_card(&self) -> anyhow::Result<Option<OnCard>> {
        Ok(OwnCard::read(&self.conn.lock(), cards::UNLISTED_KEY)?.open.and_then(|c| c.unlisted))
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
