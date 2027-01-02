//! "Merge when checks complete": the human reviewed a card while its checks still run and decided
//! to merge that commit once they pass.
//!
//! - `arm` and `disarm` are the two clicks (only from Muster's window: `rpc::pr_from_window`). The
//!   decision is kept on the card (`MergeWhenReady`), so it outlives the window and the backend.
//! - `spawn` runs the watcher: it reads each such card on a timer (`next_read`) and asks GitHub
//!   nothing while there is none.
//! - Every read of such a card, whoever asked for it, goes through `settle`: start the merge the
//!   human asked for, keep waiting, or stop and say why on the card, which then waits for the human
//!   again. The merge is the one a click on Merge runs (`start_merge`), with its own checks.
//! - "Every check passed" takes two reads, `CONFIRM_MS` apart, that list as many checks: GitHub may
//!   list a job that needs another one only once that one has passed, and a read in between would
//!   take the first ones for all of them. Only the human's own Check again merges on one read.
//!
//! The poster hears of none of this until the merge has a result. New commits still send it the
//! usual stale notice.
use super::*;

/// Nothing merges by itself this soon after the click, so a click by mistake can be taken back.
pub(super) const GRACE_MS: i64 = 5_000;
/// Between the first read that finds every check passed and the one that merges.
pub(super) const CONFIRM_MS: i64 = 30_000;
/// The checks get this long to complete.
pub(super) const TIMEOUT_MS: i64 = 24 * 3_600_000;
const MINUTE: i64 = 60_000;
/// The longest wait between two reads, also while they fail.
const SLOWEST_MS: i64 = 5 * MINUTE;
/// While a card is being read, or the store doesn't answer. (A read's end wakes the watcher itself.)
const BUSY_MS: i64 = 30_000;

/// `pr.merge_when_ready`: merge card `id` once its checks pass, as the human saw it: at post `post`
/// for commit `sha` into branch `base`, with a check still running and every other rule passing.
pub fn arm(hub: &Hub, id: i64, sha: &str, base: &str, post: u32) -> anyhow::Result<Value> {
    let sha = sha.trim().to_ascii_lowercase();
    let (pr, ()) = hub.store().update_pr(id, |p| {
        as_seen(p, &sha, base, post)?;
        ensure_off(p)?;
        anyhow::ensure!(p.refused.is_none(), "the last merge of {} #{} didn't go through: Check again first", p.repo, p.number);
        let v = p.verdict.as_ref().context("Muster hasn't read it from GitHub yet")?;
        anyhow::ensure!(!v.ok, "the checks of {} #{} have completed: you can merge it now", p.repo, p.number);
        let running = v.state == Mark::Pass && v.commit == Mark::Pass && v.base != Mark::Fail && v.checks == Mark::Wait;
        anyhow::ensure!(running, "{} #{} can't merge when its checks complete: {}", p.repo, p.number,
            v.reason.as_deref().unwrap_or("a rule fails"));
        p.later = None;
        p.extra.snoozed_until = None;
        p.auto_merge_stopped = None;
        p.merge_when_ready = Some(MergeWhenReady { at: now_ms(), sha: sha.clone(), post, base: base.to_string(), passed: None });
        Ok(())
    })?;
    tracing::info!(card = id, "set to merge when its checks complete");
    publish(hub, &pr);
    hub.armed_prs.notify_one();
    Ok(view(&pr))
}

/// `pr.cancel_merge_when_ready`: take `arm` back, until the merge has started.
pub fn disarm(hub: &Hub, id: i64, post: u32) -> anyhow::Result<Value> {
    let (pr, ()) = hub.store().update_pr(id, |p| {
        anyhow::ensure!(p.status != Status::Merging, "too late to cancel: {} #{} is being merged now", p.repo, p.number);
        anyhow::ensure!(p.status == Status::Waiting, "{} #{} is {} already", p.repo, p.number, p.status.as_str());
        anyhow::ensure!(p.post == post, "{} #{} was posted again since you looked: look at it again", p.repo, p.number);
        anyhow::ensure!(p.merge_when_ready.take().is_some(), "{} #{} isn't set to merge when its checks complete", p.repo, p.number);
        Ok(())
    })?;
    tracing::info!(card = id, "no longer set to merge when its checks complete");
    publish(hub, &pr);
    Ok(view(&pr))
}

/// A card that will merge by itself stays in sight: it can't be snoozed or set aside.
pub fn ensure_off(p: &Pr) -> anyhow::Result<()> {
    anyhow::ensure!(p.merge_when_ready.is_none(),
        "{} #{} is set to merge when its checks complete: cancel that first", p.repo, p.number);
    Ok(())
}

/// A restart cut off the merge that `settle` had started, before anything went to GitHub: wait
/// for the checks again, both reads. False: a click on Merge had started it.
pub(super) fn rearm(p: &mut Pr) -> bool {
    let Some(m) = p.merge.take_if(|m| m.armed_at.is_some()) else { return false };
    p.merge_when_ready = Some(MergeWhenReady { at: m.armed_at.unwrap_or(m.at), sha: m.sha, post: m.post, base: m.base,
        passed: None });
    true
}

enum Step {
    Merge,
    /// With the first read that found every check passed, when that still holds.
    Wait(Option<ChecksPassed>),
    Stop(String),
}

/// Less than `GRACE_MS` since the click (either way: the clock may have been set back).
fn in_grace(arm: &MergeWhenReady, now: i64) -> bool {
    (now - arm.at).abs() < GRACE_MS
}

/// What read `read` (its rules: `v`) means for the card `p` set to merge as `arm` says.
fn step(p: &Pr, arm: &MergeWhenReady, read: &Read, v: &Verdict, asked: bool, now: i64) -> Step {
    let failed = || Step::Stop(v.reason.clone().unwrap_or_else(|| "a rule fails".into()));
    if v.state != Mark::Pass || v.commit != Mark::Pass {
        return failed();
    }
    if p.post != arm.post || read.head_sha != arm.sha {
        return Step::Stop("the card changed since you clicked".into());
    }
    if !same_pr(&read.url, &p.repo, p.number) {
        return Step::Stop(format!("GitHub knows it by another name now ({})", read.url));
    }
    if read.base != arm.base {
        return Step::Stop(format!("its base branch changed to {} since you clicked (you saw {})", read.base, arm.base));
    }
    if v.base == Mark::Fail {
        return failed();
    }
    match v.checks {
        // The human's own Check again, made since the click: they are looking, so it merges now.
        Mark::Pass if asked && read.at >= arm.at => Step::Merge,
        Mark::Pass => match &arm.passed {
            // (A first read dated after this one, from before the clock was set back, doesn't count.)
            Some(first) if first.total == read.checks.total && first.at <= read.at => {
                if read.at - first.at >= CONFIRM_MS && !in_grace(arm, now) { Step::Merge } else { Step::Wait(Some(first.clone())) }
            }
            _ => Step::Wait(Some(ChecksPassed { at: read.at, total: read.checks.total })),
        },
        Mark::Wait if now - arm.at >= TIMEOUT_MS => Step::Stop("checks didn't finish within 24 hours".into()),
        Mark::Wait => Step::Wait(None),
        // They were running at the click, so none at all isn't "every check passed".
        Mark::None => Step::Stop("GitHub no longer lists any checks for it".into()),
        Mark::Fail | Mark::Warn => failed(),
    }
}

fn stop(p: &mut Pr, arm: &MergeWhenReady, reason: String) {
    tracing::info!(card = p.id, reason, "no longer merging it when its checks complete");
    p.auto_merge_stopped = Some(AutoMergeStopped { at: now_ms(), armed_at: arm.at, reason });
}

/// Act on the read just recorded on `p`, when it is set to merge (`asked`: the human's Check
/// again). True: it is now Merging and the caller starts that merge.
pub(super) fn settle(p: &mut Pr, asked: bool) -> bool {
    let Some(mut arm) = p.merge_when_ready.take() else { return false };
    // Merged or closed on GitHub: the card says so itself.
    if !matches!(p.status, Status::Waiting | Status::Stale) { return false }
    let now = now_ms();
    let next = match (&p.github, &p.verdict) {
        (Some(read), Some(v)) => step(p, &arm, read, v, asked, now),
        _ => Step::Wait(None),
    };
    match next {
        Step::Merge => {
            p.status = Status::Merging;
            p.merge = Some(MergeTry { at: now, sha: arm.sha, post: arm.post, base: arm.base, sent_at: None, done_at: None,
                commit: None, armed_at: Some(arm.at) });
            return true;
        }
        Step::Wait(passed) => {
            if passed.is_some() && passed != arm.passed {
                tracing::info!(card = p.id, "its checks passed: reading it once more before merging");
            }
            arm.passed = passed;
            p.merge_when_ready = Some(arm);
        }
        Step::Stop(reason) => stop(p, &arm, reason),
    }
    false
}

/// The read failed. That alone never stops it (the network comes back), only the 24 hours do.
pub(super) fn unread(p: &mut Pr) {
    if let Some(arm) = p.merge_when_ready.take_if(|arm| now_ms() - arm.at >= TIMEOUT_MS) {
        stop(p, &arm, "24 hours passed, and Muster can't read its checks on GitHub".into());
    }
}

// ----- the watcher -----

/// Milliseconds from `now` until card `p`, set to merge as `arm` says, is read again (0: now).
/// First when the grace period ends, then every 30 seconds for 15 minutes, every minute up to an
/// hour, and every 5 minutes after that; once every check has passed, `CONFIRM_MS` after the read
/// that found so. Failing reads come further and further apart.
pub(super) fn next_read(p: &Pr, arm: &MergeWhenReady, now: i64) -> i64 {
    if in_grace(arm, now) { return arm.at + GRACE_MS - now }
    // (A time ahead of the clock, after the clock was set back, counts for nothing.)
    let read = p.github.as_ref().map(|r| r.at).filter(|t| *t <= now);
    let failed = p.read_error.as_ref().map(|e| e.at).filter(|t| *t <= now);
    let Some(last) = read.max(failed) else { return 0 };
    if let Some(first) = arm.passed.as_ref().filter(|first| first.at <= now && failed <= read) {
        return (first.at + CONFIRM_MS - now).max(0);
    }
    // Not read since the click, or only while the grace period held the merge back.
    if arm.at <= now && last < arm.at + GRACE_MS { return 0 }
    let every = match now - arm.at {
        _ if arm.passed.is_some() => CONFIRM_MS,
        ..900_000 => 30_000,
        900_000..3_600_000 => MINUTE,
        _ => SLOWEST_MS,
    };
    // Wait as long again as they have failed so far.
    let wait = match (read, failed) {
        (Some(ok), Some(no)) if no > ok => (no - ok).clamp(every, SLOWEST_MS),
        _ => every,
    };
    let due = last + wait;
    // The 24 hours end on time.
    let end = arm.at + TIMEOUT_MS;
    (if last < end { due.min(end) } else { due } - now).max(0)
}

/// Start the reads that are due. Returns how long until the next one (None: no card waits for its
/// checks).
pub(super) fn poll(hub: &Arc<Hub>, gh: &Arc<Gh>) -> Option<std::time::Duration> {
    let cards = match hub.store().prs(&[Status::Waiting], MAX_OPEN) {
        Ok(cards) => cards,
        Err(e) => {
            tracing::warn!("reading the cards set to merge when their checks complete: {e:#}");
            return Some(std::time::Duration::from_millis(BUSY_MS as u64));
        }
    };
    let now = now_ms();
    cards.iter().filter_map(|p| {
        let wait = next_read(p, p.merge_when_ready.as_ref()?, now);
        if wait > 0 { return Some(wait) }
        if let Some(busy) = Reading::claim(hub, p.id) { read_card(hub, gh, p, busy, false); }
        Some(BUSY_MS)
    }).min().map(|ms| std::time::Duration::from_millis(ms as u64))
}

pub(super) async fn watch(hub: Arc<Hub>, gh: Arc<Gh>) {
    while !hub.is_shutting_down() {
        let woken = hub.armed_prs.notified();
        match poll(&hub, &gh) {
            None => woken.await,
            Some(wait) => { let _ = tokio::time::timeout(wait, woken).await; }
        }
    }
}

/// Watch the cards set to merge when their checks complete, also those set before a restart.
pub fn spawn(hub: Arc<Hub>) -> tokio::task::JoinHandle<()> {
    let gh = gh(&hub);
    tokio::spawn(watch(hub, gh))
}
