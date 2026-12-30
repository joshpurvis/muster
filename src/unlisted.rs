//! Open pull requests that nobody posted.
//!
//! GitHub knows every open pull request, and Muster knows the ones that have a card (src/prs.rs).
//! [`sweep`] compares the two, without a model: it asks GitHub for the open pull requests of every
//! repository that is a workspace in Muster, and puts those that are no draft, were opened over
//! `MUSTER_PR_UNLISTED_SECS` ago (1 hour) and have no card on one Needs You card. It runs a minute
//! after the start and then every `MUSTER_PR_SWEEP_SECS` (30 minutes, or `off`).
//!
//! - Only a sweep puts a pull request on the card. Posting, merging or closing one in Muster takes
//!   it off at once, from what the card itself says ([`posted`], [`ended`]).
//! - A repository GitHub didn't answer for keeps what it has on the card, so nothing leaves it
//!   because `gh` is missing, signed out, rate limited or offline.
//! - Closing the card puts aside the pull requests on it, each at the commit it has there
//!   (`unlisted_dismissals`, src/store/unlisted.rs). A new commit brings one back.
use crate::{
    blocked::{clip, squash},
    hub::Hub,
    model::now_ms,
    pr::{Gh, GhError},
    prs,
};
use anyhow::{Context, Result, ensure};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[cfg(test)]
pub(crate) mod tests;

/// The first sweep comes this long after the start, when the sessions are back.
const FIRST: Duration = Duration::from_secs(60);
const EVERY_SECS: u64 = 1800;
/// Agents share GitHub's hourly allowance with the sweep.
const EVERY_MIN_SECS: u64 = 60;
/// The most open pull requests read of one repository, the newest.
const READ_MAX: usize = 200;
/// Folders or repositories asked about at once.
const PARALLEL: usize = 4;
/// The most pull requests on the card. The others join when there is room.
const SHOWN_MAX: usize = 100;
/// The most links a card takes in one step.
const STEP_LINKS: usize = 20;
/// GitHub can list a pull request as open for a moment after it was merged.
const LAG_MS: i64 = 60_000;
/// Longer than any sweep takes.
const ENDED_MS: i64 = 3_600_000;

/// An open pull request that has no card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unlisted {
    /// OWNER/NAME as GitHub spells it.
    pub repo: String,
    pub number: u64,
    pub head_sha: String,
    /// Whoever opens a pull request picks its title and branch. So the human sees them on the card,
    /// and the message for the agent leaves them out.
    pub title: String,
    pub branch: String,
    pub author: String,
    pub base: String,
    pub created_at: i64,
    /// What the workspace calls the repository, in lower case, if GitHub has another name for it by
    /// now. Its cards can be under either.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
}

impl Unlisted {
    /// Every name of its repository, in lower case, as `prs` keeps them.
    pub fn repos(&self) -> Vec<String> {
        std::iter::once(self.repo.to_ascii_lowercase()).chain(self.remote.clone()).collect()
    }

    fn is(&self, repo: &str, number: u64) -> bool {
        self.number == number && self.repos().iter().any(|r| r.eq_ignore_ascii_case(repo))
    }

    fn url(&self) -> String {
        format!("https://github.com/{}/pull/{}", self.repo, self.number)
    }

    fn name(&self) -> String {
        format!("{} #{} “{}”", self.repo, self.number, self.title)
    }
}

/// What the card is about.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnCard {
    /// Those it lists. Closing it puts these aside and no others.
    pub prs: Vec<Unlisted>,
    /// How many more there were at the last sweep.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl OnCard {
    /// As many as fit on a card, those open the longest, by repository.
    pub fn bounded(mut self) -> Self {
        self.prs.sort_by_key(|p| p.created_at);
        self.more += self.prs.len().saturating_sub(SHOWN_MAX);
        self.prs.truncate(SHOWN_MAX);
        self.prs.sort_by_key(|p| (p.repo.to_ascii_lowercase(), p.number));
        self
    }
}

/// What GitHub said about one repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    /// All its open pull requests.
    All,
    /// The newest `READ_MAX`, down to this number.
    DownTo(u64),
    Failed,
}

/// What one sweep found.
#[derive(Debug, Default)]
pub struct Found {
    /// Open, no draft and old enough.
    prs: Vec<Unlisted>,
    /// By the name asked for, in lower case.
    answers: HashMap<String, Answer>,
}

impl Found {
    /// Was `pr`'s repository asked about without an answer that says whether `pr` is open?
    fn leaves_open(&self, pr: &Unlisted) -> bool {
        let answers: Vec<_> = pr.repos().iter().filter_map(|r| self.answers.get(r)).copied().collect();
        !answers.is_empty() && answers.into_iter().all(|a| match a {
            Answer::All => false,
            Answer::DownTo(oldest) => pr.number < oldest,
            Answer::Failed => true,
        })
    }
}

/// Why the card may have to change.
pub enum News<'a> {
    /// A sweep. Only this can put something on the card.
    Found(&'a Found),
    /// This pull request was merged or closed.
    Ended(&'a str, u64),
    /// One of those on the card may have a card of its own now.
    Posted,
}

impl News<'_> {
    /// What the card is about after this, if it was about `on`.
    pub fn apply(&self, mut on: OnCard) -> OnCard {
        match self {
            News::Found(found) => {
                let mut prs = found.prs.clone();
                prs.extend(on.prs.into_iter().filter(|old| found.leaves_open(old) && !found.prs.iter().any(|p| p.is(&old.repo, old.number))));
                return OnCard { prs, more: 0 };
            }
            News::Ended(repo, number) => on.prs.retain(|p| !p.is(repo, *number)),
            News::Posted => {}
        }
        on
    }
}

/// Pull requests that Muster saw merged or closed lately. A sweep under way can still have them as
/// open.
#[derive(Default)]
pub struct Ended(parking_lot::Mutex<HashMap<(String, u64), i64>>);

// ----- what a sweep reads -----

/// Where a sweep reads. Tests have their own.
pub(crate) trait Source: Send + Sync + 'static {
    /// As `worktree::origin_url`.
    fn origin(&self, dir: &Path) -> impl Future<Output = Result<Option<String>>> + Send;
    /// As `pr::Gh::open_prs`, at most `READ_MAX`.
    fn open_prs(&self, repo: &str) -> impl Future<Output = Result<Value, GhError>> + Send;
}

/// The real one: `git` and `gh`, each with its own time limit.
struct Programs(Arc<Gh>);

impl Source for Programs {
    async fn origin(&self, dir: &Path) -> Result<Option<String>> {
        crate::worktree::origin_url(dir).await
    }
    async fn open_prs(&self, repo: &str) -> Result<Value, GhError> {
        let (gh, repo) = (self.0.clone(), repo.to_string());
        tokio::task::spawn_blocking(move || gh.open_prs(&repo, READ_MAX)).await
            .unwrap_or_else(|e| Err(GhError::Other(format!("the GitHub read stopped: {e}"))))
    }
}

/// OWNER/NAME in lower case, if git's address `url` is a repository on GitHub.
fn github_repo(url: &str) -> Option<String> {
    let (host, path) = match url.trim().split_once("://") {
        Some((scheme, rest)) => {
            ["https", "http", "ssh", "git"].iter().find(|s| s.eq_ignore_ascii_case(scheme))?;
            let (host, path) = rest.split_once('/')?;
            // Without the user and password.
            let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
            (host.split_once(':').map_or(host, |(host, _)| host), path)
        }
        // git's short form for ssh: `user@host:path`.
        None => {
            let (host, path) = url.trim().split_once(':')?;
            (host.rsplit_once('@').map_or(host, |(_, host)| host), path)
        }
    };
    // The last is GitHub's ssh on the https port.
    ["github.com", "www.github.com", "ssh.github.com"].iter().find(|h| h.eq_ignore_ascii_case(host))?;
    let path = path.trim_matches('/');
    let repo = path.strip_suffix(".git").unwrap_or(path).to_ascii_lowercase();
    let (owner, name) = crate::pr::split_repo(&repo)?;
    (![owner, name].iter().any(|part| matches!(*part, "." | ".."))).then_some(repo)
}

/// What `gh pr list` says about one pull request (`pr::OPEN_FIELDS`).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Listed {
    number: u64,
    title: String,
    url: String,
    is_draft: bool,
    created_at: String,
    head_ref_oid: String,
    head_ref_name: String,
    base_ref_name: String,
    author: Option<Author>,
}

#[derive(Deserialize)]
struct Author {
    #[serde(default)]
    login: String,
}

impl Listed {
    /// It, for the repository `asked` for, and whether it is a draft.
    fn read(self, asked: &str) -> Result<(Unlisted, bool)> {
        let number = self.number;
        // The address has the repository's name of today.
        let repo = self.url.strip_prefix("https://github.com/").and_then(|p| p.strip_suffix(&format!("/pull/{number}")))
            .filter(|repo| crate::pr::split_repo(repo).is_some()).with_context(|| format!("#{number} has an address that isn’t GitHub’s"))?;
        ensure!(crate::pr::sha_ok(&self.head_ref_oid), "#{number} has no commit");
        let created_at = self.created_at.parse::<jiff::Timestamp>().with_context(|| format!("#{number} has no opening time"))?.as_millisecond();
        // One line of plain text that can't pass for a link of ours.
        let line = |text: &str, max| clip(&squash(&prs::plain(text)).replace("](", "] ("), max);
        let author = self.author.map(|a| a.login).unwrap_or_default();
        Ok((Unlisted {
            remote: Some(asked.to_string()).filter(|asked| !asked.eq_ignore_ascii_case(repo)),
            repo: repo.into(),
            number,
            head_sha: self.head_ref_oid,
            title: line(&self.title, 100),
            branch: line(&self.head_ref_name, 100),
            // gh's name for a bot starts so.
            author: line(author.strip_prefix("app/").unwrap_or(&author), 60),
            base: line(&self.base_ref_name, 255),
            created_at,
        }, self.is_draft))
    }
}

/// Every pull request in `reply`. One that doesn't read fails them all: the reply then doesn't say
/// which are open.
fn read_reply(asked: &str, reply: Value) -> Result<Vec<(Unlisted, bool)>> {
    let listed: Vec<Listed> = serde_json::from_value(reply).context("gh’s reply doesn’t read")?;
    listed.into_iter().map(|l| l.read(asked)).collect()
}

/// `ask` about each of `items`, a few at once. The answers are in the order of `items`.
async fn each<T, F: Future>(items: Vec<T>, ask: impl FnMut(T) -> F) -> Vec<F::Output> {
    futures::stream::iter(items).map(ask).buffered(PARALLEL).collect().await
}

/// The GitHub repositories of the workspaces, each once, in lower case.
async fn repos<S: Source>(hub: &Hub, source: &Arc<S>) -> Result<BTreeSet<String>> {
    let dirs: Vec<PathBuf> = hub.workspaces().into_iter().map(|w| w.path.into()).collect();
    let origins = each(dirs, |dir| {
        let source = source.clone();
        async move { source.origin(&dir).await }
    }).await;
    let unread = origins.iter().any(Result::is_err);
    let mut repos: BTreeSet<String> = origins.into_iter().filter_map(|o| github_repo(&o.ok()??)).collect();
    // One of those on the card may be the repository git couldn't name, so ask about them too.
    if unread && let Some(on) = hub.store().unlisted_on_card()? {
        repos.extend(on.prs.iter().flat_map(Unlisted::repos));
    }
    Ok(repos)
}

/// Ask GitHub about every repository.
async fn look<S: Source>(hub: &Hub, source: &Arc<S>, now: i64) -> Result<Found> {
    let wait = crate::questions::threshold_ms("MUSTER_PR_UNLISTED_SECS", 1);
    let repos: Vec<String> = repos(hub, source).await?.into_iter().collect();
    let replies = each(repos.clone(), |repo| {
        let source = source.clone();
        async move { source.open_prs(&repo).await }
    }).await;
    let (mut found, mut failed) = (Found::default(), Vec::new());
    for (repo, reply) in repos.into_iter().zip(replies) {
        let open = reply.map_err(|e| prs::gh_words(&e)).and_then(|reply| read_reply(&repo, reply).map_err(|e| format!("{e:#}")));
        let answer = match open {
            Ok(open) => {
                let oldest = open.iter().map(|(p, _)| p.number).min().filter(|_| open.len() >= READ_MAX);
                for (pr, draft) in open {
                    // A workspace can still use a repository's old name beside another with the new one.
                    if !draft && now.saturating_sub(pr.created_at) >= wait && !found.prs.iter().any(|p| p.is(&pr.repo, pr.number)) {
                        found.prs.push(pr);
                    }
                }
                oldest.map_or(Answer::All, Answer::DownTo)
            }
            Err(why) => {
                failed.push(format!("{repo} ({})", clip(&squash(&why), 200)));
                Answer::Failed
            }
        };
        found.answers.insert(repo, answer);
    }
    if let Some(first) = failed.first() {
        tracing::warn!("couldn't list the open pull requests of {} of {} repositories, first {first}", failed.len(), found.answers.len());
    }
    Ok(found)
}

// ----- the sweep -----

/// Compare GitHub with Muster's cards once and bring the card in line. `now`: the time that ages
/// count from.
pub(crate) async fn sweep<S: Source>(hub: &Arc<Hub>, source: &Arc<S>, now: i64) -> Result<()> {
    let started = now_ms();
    let mut found = look(hub, source, now).await?;
    let hub = hub.clone();
    tokio::task::spawn_blocking(move || {
        // Held until the card is saved: whatever ends from here on finds the card as it is then.
        let mut ended = hub.ended_prs.0.lock();
        ended.retain(|_, at| *at >= started - LAG_MS);
        found.prs.retain(|p| !ended.keys().any(|(repo, number)| p.is(repo, *number)));
        refresh(&hub, now, News::Found(&found))
    }).await?
}

fn refresh(hub: &Hub, now: i64, news: News) -> Result<()> {
    if let Some(card) = hub.store().refresh_unlisted_card(now, news)? {
        tracing::info!(card = card.id, status = card.status, "changed the card about unlisted pull requests");
        card.publish(hub);
    }
    Ok(())
}

/// The card is a side record: failing to change it never fails the work that called for it.
fn update(hub: &Hub, news: News) {
    if let Err(e) = refresh(hub, now_ms(), news) {
        tracing::warn!("updating the card about unlisted pull requests: {e:#}");
    }
}

/// A pull request got a card.
pub fn posted(hub: &Hub) {
    update(hub, News::Posted);
}

/// Pull request `number` of `repo` was merged or closed.
pub fn ended(hub: &Hub, repo: &str, number: u64) {
    let now = now_ms();
    {
        let mut ended = hub.ended_prs.0.lock();
        ended.retain(|_, at| now.saturating_sub(*at) < ENDED_MS);
        ended.insert((repo.to_string(), number), now);
    }
    update(hub, News::Ended(repo, number));
}

/// The time between sweeps that `MUSTER_PR_SWEEP_SECS` asks for. None: no sweeps.
fn every(set: Option<&str>) -> Option<Duration> {
    let set = set.unwrap_or_default().trim().to_ascii_lowercase();
    if matches!(set.as_str(), "0" | "off" | "false" | "no") { return None }
    Some(Duration::from_secs(set.parse().unwrap_or(EVERY_SECS).max(EVERY_MIN_SECS)))
}

/// Sweep for as long as the backend runs. Never in unit tests: those would ask the real GitHub.
pub fn spawn(hub: Arc<Hub>) {
    let every = every(std::env::var("MUSTER_PR_SWEEP_SECS").ok().as_deref()).filter(|_| !cfg!(test));
    let Some(every) = every else { return };
    tokio::spawn(async move {
        tokio::time::sleep(FIRST).await;
        loop {
            let h = hub.clone();
            // In a task of its own, so that one that panics isn't the last.
            let swept = tokio::spawn(async move {
                let source = Arc::new(Programs(prs::gh(&h)));
                sweep(&h, &source, now_ms()).await
            }).await;
            match swept {
                Ok(Ok(())) => {}
                Ok(Err(e)) => tracing::warn!("looking for unlisted pull requests: {e:#}"),
                Err(e) => tracing::warn!("looking for unlisted pull requests: {e}"),
            }
            tokio::time::sleep(every).await;
        }
    });
}

// ----- the card's words -----

fn day(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms).map(|t| t.to_zoned(jiff::tz::TimeZone::system()).strftime("%b %-d, %Y").to_string())
        .unwrap_or_else(|_| "at an unknown time".into())
}

/// The title, summary, details and steps of the card about `on`, which is `bounded`. No ages, which
/// would change the card every hour.
pub(crate) fn words(on: &OnCard) -> Value {
    let all = on.prs.len() + on.more;
    let mut summary = String::from(if all == 1 {
        "This pull request is open on GitHub, but it has no card in PRs to merge: "
    } else {
        "These pull requests are open on GitHub, but they have no card in PRs to merge: "
    });
    let mut shown = 0;
    for p in &on.prs {
        let next = format!("{}{}", if shown == 0 { "" } else { ", " }, p.name());
        if summary.chars().count() + next.chars().count() > 1100 { break }
        summary.push_str(&next);
        shown += 1;
    }
    if shown < all { summary.push_str(&format!(" and {} more", all - shown)); }
    summary.push('.');

    let mut details: String = on.prs.iter().map(|p| {
        let author = if p.author.is_empty() { String::new() } else { format!(" by {}", p.author) };
        format!("{}. Opened {}{author}, from the branch {}.\n", p.name(), day(p.created_at), p.branch)
    }).collect();
    if on.more > 0 { details.push_str(&format!("{} more will join when there is room on this card.\n", on.more)); }
    details.push_str("\nA pull request leaves this card when it gets a card in PRs to merge, becomes a draft, or is merged or closed. \
        Marking this card done or rejecting it hides the pull requests on it until they get a new commit.");

    let steps: Vec<Value> = on.prs.chunk_by(|a, b| a.repo.eq_ignore_ascii_case(&b.repo)).flat_map(|same| same.chunks(STEP_LINKS)).map(step).collect();
    json!({
        "title": if all == 1 { "Unlisted open PRs".into() } else { format!("Unlisted open PRs ({all})") },
        "summary": summary, "details": details, "steps": steps,
    })
}

/// One message to send, about `prs` of one repository.
fn step(prs: &[Unlisted]) -> Value {
    let (repo, n) = (&prs[0].repo, prs.len());
    let one = n == 1;
    let list: String = prs.iter().map(|p| format!("- {} (head_sha {}, base {})\n", p.url(), p.head_sha, p.base)).collect();
    let text = if one {
        format!("This pull request in {repo} is open on GitHub, but it has no card in Muster:\n{list}\n\
            If it is ready, post it with post_pr. If you may merge it yourself, use merge_pr instead. \
            If it isn’t ready, make it a draft or tell me what it is waiting for.")
    } else {
        format!("These pull requests in {repo} are open on GitHub, but they have no card in Muster:\n{list}\n\
            Post each one that is ready with post_pr. If you may merge it yourself, use merge_pr instead. \
            If one isn’t ready, make it a draft or tell me what it is waiting for.")
    };
    json!({
        "text": if one { format!("Ask an agent in {repo} to post or merge this pull request.") }
            else { format!("Ask an agent in {repo} to post or merge these {n} pull requests.") },
        "links": prs.iter().map(|p| json!({"label": clip(&format!("#{} {}", p.number, p.title), 120), "url": p.url()})).collect::<Vec<_>>(),
        "copy": [{"label": "Message for the agent", "text": text}],
    })
}
