//! Open pull requests that nobody posted.
//!
//! GitHub knows every open pull request, and Muster knows the ones that have a card (src/prs.rs).
//! [`sweep`] compares the two, without a model: it asks GitHub for the open pull requests of every
//! repository that is a workspace in Muster, and puts those that are no draft, were opened over
//! `MUSTER_PR_UNLISTED_SECS` ago (1 hour) and have no card on one Needs You card. It runs a minute
//! after the start and then every `MUSTER_PR_SWEEP_SECS` (30 minutes, or `off`).
//!
//! - What GitHub last said about each repository is kept (`unlisted_open`, src/store/unlisted.rs), and
//!   the card follows from that and from Muster's cards. So a repository GitHub doesn't answer for
//!   stays as it was, and nothing leaves the card because `gh` is missing, signed out, rate limited
//!   or offline.
//! - Only a sweep opens the card. Posting, merging or closing a pull request in Muster takes it off
//!   at once, without asking GitHub ([`posted`], [`ended`]).
//! - Closing the card puts aside the pull requests on it, each at the commit it has there
//!   (`unlisted_dismissals`). A new commit brings one back.
use crate::{
    blocked::{clip, squash},
    hub::Hub,
    model::{WorkspaceId, now_ms},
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
    path::Path,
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
/// The most pages of open pull requests, 100 each, that a sweep reads of one repository. The next
/// sweep goes on from there.
const PAGES_MAX: usize = 10;
/// No page is asked for after this long. With `gh`'s own limit of 20 seconds, a repository takes 30
/// at most.
const PAGES_TIME: Duration = Duration::from_secs(10);
/// Folders or repositories asked about at once.
const PARALLEL: usize = 4;
/// The most pull requests on the card. The others join when there is room.
pub const SHOWN_MAX: usize = 100;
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
}

impl Unlisted {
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
    /// Those it lists, by repository. Closing it puts these aside and no others.
    pub prs: Vec<Unlisted>,
    /// How many more there are.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// A pull request in a repository's list, which has the oldest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// GitHub's name for the place after it.
    pub cursor: String,
    pub created_at: i64,
    pub number: u64,
}

/// What GitHub said about one repository: all its open pull requests after `from` up to and with `to`.
#[derive(Debug)]
pub struct Reading {
    /// Its name of today, in lower case.
    pub github: String,
    /// Those that are no draft and old enough.
    pub prs: Vec<Unlisted>,
    /// None: from the first.
    pub from: Option<Place>,
    /// None: to the last that is old enough.
    pub to: Option<Place>,
}

/// What one sweep found.
#[derive(Debug, Default)]
pub struct Found {
    /// By the name asked for, in lower case. None: GitHub didn't answer.
    pub repos: HashMap<String, Option<Reading>>,
    /// Those that Muster saw merged or closed meanwhile, whatever GitHub said.
    pub ended: Vec<(String, u64)>,
}

/// Why the card may have to change.
#[derive(Clone, Copy)]
pub enum News<'a> {
    /// A sweep. Only this opens the card.
    Found(&'a Found),
    /// This pull request was merged or closed.
    Ended(&'a str, u64),
    /// A pull request got a card of its own.
    Posted,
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
    /// As `pr::Gh::open_prs`.
    fn open_prs(&self, repo: &str, after: Option<&str>) -> impl Future<Output = Result<Value, GhError>> + Send;
}

/// The real one: `git` and `gh`, each with its own time limit.
struct Programs(Arc<Gh>);

impl Source for Programs {
    async fn origin(&self, dir: &Path) -> Result<Option<String>> {
        crate::worktree::origin_url(dir).await
    }
    async fn open_prs(&self, repo: &str, after: Option<&str>) -> Result<Value, GhError> {
        let (gh, repo, after) = (self.0.clone(), repo.to_string(), after.map(str::to_string));
        tokio::task::spawn_blocking(move || gh.open_prs(&repo, after.as_deref())).await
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

/// A page of a repository's open pull requests (`pr::OPEN_Q`).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    /// Today's name, also if it was asked for by an older one.
    name_with_owner: String,
    url: String,
    pull_requests: Listing,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Listing {
    page_info: PageInfo,
    nodes: Vec<Listed>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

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
    login: String,
}

impl Listed {
    /// It, in `repo`, and whether it is a draft.
    fn read(self, repo: &str) -> Result<(Unlisted, bool)> {
        let number = self.number;
        // One line of plain text that can't pass for a link of ours.
        let line = |text: &str, max| clip(&squash(&prs::plain(text)).replace("](", "] ("), max);
        let pr = Unlisted {
            repo: repo.into(),
            number,
            title: line(&self.title, 100),
            branch: line(&self.head_ref_name, 100),
            author: line(&self.author.map(|a| a.login).unwrap_or_default(), 60),
            base: line(&self.base_ref_name, 255),
            created_at: self.created_at.parse::<jiff::Timestamp>().with_context(|| format!("#{number} has no opening time"))?.as_millisecond(),
            head_sha: self.head_ref_oid,
        };
        ensure!(self.url == pr.url(), "#{number} has another repository’s address");
        ensure!(crate::pr::sha_ok(&pr.head_sha), "#{number} has no commit");
        Ok((pr, self.is_draft))
    }
}

/// What a page says.
struct Part {
    /// As `Reading::github`.
    github: String,
    /// Each with whether it is a draft.
    prs: Vec<(Unlisted, bool)>,
    next: Option<Place>,
}

/// One pull request that doesn't read fails the page: it then doesn't say which are open.
fn read_page(reply: Value) -> Result<Part> {
    let page: Page = serde_json::from_value(reply).context("GitHub’s reply doesn’t read")?;
    let repo = page.name_with_owner;
    ensure!(crate::pr::split_repo(&repo).is_some() && page.url == format!("https://github.com/{repo}"), "the reply isn’t about a repository on github.com");
    let prs = page.pull_requests.nodes.into_iter().map(|l| l.read(&repo)).collect::<Result<Vec<_>>>()?;
    let next = match page.pull_requests.page_info {
        PageInfo { has_next_page: false, .. } => None,
        PageInfo { end_cursor, .. } => {
            let (last, _) = prs.last().context("the page is empty, but isn’t the last")?;
            Some(Place { cursor: end_cursor.context("the page doesn’t say where the next starts")?, created_at: last.created_at, number: last.number })
        }
    };
    Ok(Part { github: repo.to_ascii_lowercase(), prs, next })
}

/// Read `repo`'s open pull requests on from `after`, those opened up to `opened_by`. Also why it
/// didn't get further, if GitHub failed.
async fn read_repo<S: Source>(source: &S, repo: &str, mut after: Option<Place>, opened_by: i64) -> (Option<Reading>, Option<String>) {
    let started = std::time::Instant::now();
    let (mut reading, mut why): (Option<Reading>, _) = (None, None);
    for page in 0..PAGES_MAX {
        if page > 0 && started.elapsed() >= PAGES_TIME { break }
        let reply = source.open_prs(repo, after.as_ref().map(|p| p.cursor.as_str())).await;
        let Part { github, prs, next } = match reply.map_err(|e| prs::gh_words(&e)).and_then(|reply| read_page(reply).map_err(|e| format!("{e:#}"))) {
            Ok(read) => read,
            Err(e) => {
                why = Some(e);
                // GitHub may not know the place of an earlier sweep any more, so start over.
                if reading.is_none() && after.take().is_some() { continue }
                break;
            }
        };
        why = None;
        let reading = reading.get_or_insert_with(|| Reading { github, prs: vec![], from: after.clone(), to: None });
        // Whatever comes after a young one is younger.
        let young = prs.iter().any(|(pr, _)| pr.created_at > opened_by);
        reading.prs.extend(prs.into_iter().filter(|(pr, draft)| !draft && pr.created_at <= opened_by).map(|(pr, _)| pr));
        reading.to = next.filter(|_| !young);
        after = reading.to.clone();
        if after.is_none() { break }
    }
    (reading, why)
}

/// `ask` about each of `items`, a few at once. The answers are in the order of `items`.
async fn each<T, F: Future>(items: Vec<T>, ask: impl FnMut(T) -> F) -> Vec<F::Output> {
    futures::stream::iter(items).map(ask).buffered(PARALLEL).collect().await
}

/// The GitHub repositories of the workspaces, each once, in lower case. A workspace git can't read
/// counts with the repository it had before.
async fn repos<S: Source>(hub: &Hub, source: &Arc<S>) -> Result<BTreeSet<String>> {
    let origins = each(hub.workspaces(), |w| {
        let source = source.clone();
        async move { (w.id, source.origin(Path::new(&w.path)).await) }
    }).await;
    let before = hub.store().workspace_repos()?;
    let repos: HashMap<WorkspaceId, String> = origins.into_iter().filter_map(|(id, origin)| Some((id, match origin {
        Ok(url) => github_repo(&url?)?,
        Err(_) => before.get(&id)?.clone(),
    }))).collect();
    if repos != before { hub.store().set_workspace_repos(&repos)? }
    Ok(repos.into_values().collect())
}

/// Ask GitHub about every repository.
async fn look<S: Source>(hub: &Hub, source: &Arc<S>, now: i64) -> Result<Found> {
    let opened_by = now.saturating_sub(crate::questions::threshold_ms("MUSTER_PR_UNLISTED_SECS", 1));
    let places = hub.store().unlisted_places()?;
    let readings = each(repos(hub, source).await?.into_iter().collect(), |repo: String| {
        let (source, after) = (source.clone(), places.get(&repo).cloned());
        async move {
            let (reading, why) = read_repo(&*source, &repo, after, opened_by).await;
            (repo, reading, why)
        }
    }).await;
    let (mut found, mut failed) = (Found::default(), Vec::new());
    for (repo, reading, why) in readings {
        if let Some(why) = why { failed.push(format!("{repo} ({})", clip(&squash(&why), 200))) }
        found.repos.insert(repo, reading);
    }
    if let Some(first) = failed.first() {
        tracing::warn!("couldn't list the open pull requests of {} of {} repositories, first {first}", failed.len(), found.repos.len());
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
        found.ended = ended.keys().cloned().collect();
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
        ended.insert((repo.to_ascii_lowercase(), number), now);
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

/// The title, summary, details and steps of the card about `on`. No ages, which would change the card
/// every hour.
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
