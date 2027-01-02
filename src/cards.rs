//! Local action cards and the fields shared by all three kinds of inbox item.
use crate::{
    agents,
    card_writer::Kind,
    hub::{Hub, ServerEvent},
    model::{SessionId, now_ms},
    notify::{self, CardTarget, Note},
    prs,
    questions::{self, Link, Picture},
    relay::{self, Who},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

mod media;
#[cfg(test)]
mod tests;
mod writing;
pub(crate) use media::name as video_file;
pub use media::{Tickets, copy_question_videos, copy_videos, video};
pub(crate) use writing::{Seen, WRITABLE, hold_alert};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Extra {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub est_minutes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected: Option<Rejection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copy_blocks: Vec<CopyBlock>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub videos: Vec<Video>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Rejection {
    reason: Option<String>,
    at: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CopyBlock {
    label: String,
    hint: Option<String>,
    text: String,
    mono: Option<bool>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Video {
    pub(crate) path: String,
    pub(crate) caption: String,
    duration_s: Option<u32>,
}

impl Video {
    pub fn valid_caption(&self) -> bool {
        length(&self.caption, 1, 200)
    }
}

fn length(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.trim().chars().count())
}

/// The same limits for a card's own copy blocks and for one step's.
fn valid_copy(blocks: &[CopyBlock]) -> bool {
    blocks.len() <= 20
        && blocks
            .iter()
            .all(|b| length(&b.label, 1, 120) && length(&b.text, 1, 65536))
}

/// The same limits for a card's own links and for one step's.
fn valid_links(links: &[Link]) -> bool {
    links.len() <= 20
        && links.iter().all(|l| {
            length(&l.label, 1, 120)
                && (questions::web_address(&l.url) || crate::links::is_link(&l.url))
        })
}
impl Extra {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.project.as_ref().is_none_or(|s| length(s, 1, 80)),
            "project needs 1 to 80 characters"
        );
        ensure!(
            self.due_label.as_ref().is_none_or(|s| length(s, 1, 120)),
            "use a short deadline label"
        );
        ensure!(
            self.due_at
                .is_none_or(|at| (0..=8640000000000000).contains(&at)),
            "use a Unix timestamp in milliseconds"
        );
        ensure!(
            valid_copy(&self.copy_blocks),
            "check the copy block labels and text"
        );
        ensure!(
            self.videos.len() <= 8 && self.videos.iter().all(Video::valid_caption),
            "use up to eight captioned videos"
        );
        Ok(())
    }
}

// Separate presentation metadata before passing the original facts to the card writer.
pub fn enrichment(hub: &Hub, caller: SessionId, mut args: Value) -> Result<(Extra, Value)> {
    let mut fields = json!({"channel_id":hub.session(caller).map(|s|s.channel_id)});
    for k in [
        "project",
        "due_at",
        "due_label",
        "est_minutes",
        "copy_blocks",
        "videos",
    ] {
        if let Some(v) = args.as_object_mut().and_then(|o| o.remove(k)) {
            fields[k] = v
        }
    }
    let extra: Extra = serde_json::from_value(fields)?;
    extra.validate()?;
    Ok((extra, args))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Step {
    text: String,
    #[serde(default)]
    done: bool,
    /// What this step opens.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    links: Vec<Link>,
    /// What this step pastes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    copy: Vec<CopyBlock>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Primary {
    label: String,
    url: Option<String>,
    style: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Fields {
    pub title: String,
    summary: String,
    #[serde(default = "action")]
    pub kind: String,
    pub external_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    alert: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    nag_every_min: Option<u32>,
    /// Production waits for this. The window pins the card above all others.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub blocking_prod: bool,
    callback_url: Option<String>,
    #[serde(default)]
    steps: Vec<Step>,
    #[serde(default)]
    pictures: Vec<Picture>,
    #[serde(default)]
    links: Vec<Link>,
    #[serde(default)]
    changes: Vec<prs::PrRow>,
    worked_example: Option<prs::PrExample>,
    primary_action: Option<Primary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_schedule_id: Option<i64>,
    details: Option<String>,
    note_to_self: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}
fn action() -> String {
    "action".into()
}
fn first_post() -> u32 {
    1
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Card {
    pub id: i64,
    pub source: String,
    /// `writing` (card-writer has it, and only its poster can see it), `open`, `done`,
    /// `withdrawn` or `rejected`.
    pub status: String,
    /// Counts the posts, updates and reopenings of this card. Names card-writer's job.
    #[serde(default = "first_post")]
    pub post: u32,
    #[serde(flatten)]
    pub rewrite: crate::card_writer::Rewrite,
    /// Where the post came from, kept for card-writer's messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) prov: Option<agents::Prov>,
    pub created_at: i64,
    /// Absent on records created before recurring cards (use created_at then), and while
    /// card-writer has a card the human hasn't seen yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_at: Option<i64>,
    pub updated_at: i64,
    pub(crate) poster: Option<Who>,
    withdraw_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_nagged_at: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) pending_alert: bool,
    media_version: i64,
    /// Only on Muster's reminder about work left on staging (`staging_card`): the reports it is
    /// about. Closing it silences these and no others.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) covers: Vec<Covered>,
    /// Only on Muster's card about blocked work (`watchdog_card`): the rows of the ledger
    /// (src/blocked.rs) it is about. Closing it puts these aside and no others.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) covered_events: Vec<i64>,
    /// Only on Muster's card about open pull requests that have no card (`unlisted_card`): those it
    /// is about. Closing it puts these aside and no others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) unlisted: Option<crate::unlisted::OnCard>,
    #[serde(flatten)]
    pub fields: Fields,
}
/// One progress report on an answered question. A later report on the same question is another.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Covered {
    question: i64,
    reported_at: i64,
}
impl Covered {
    /// The question's current report.
    fn of(q: &questions::Question) -> Option<Self> {
        q.follow_through.as_ref().map(|f| Covered { question: q.id, reported_at: f.updated_at })
    }
}
impl Card {
    /// Is `q`'s current report one this card is about?
    pub(crate) fn covers(&self, q: &questions::Question) -> bool {
        Covered::of(q).is_some_and(|c| self.covers.contains(&c))
    }


    pub(crate) fn alert(&self, hub: &Hub, at: i64, kind: &str) {
        send_alert(hub, CardTarget::One(self.id), kind, at, self.fields.extra.channel_id,
            format!("A{} · {}", self.id, self.fields.title), self.fields.summary.clone());
    }

    fn dir(&self, hub: &Hub) -> PathBuf {
        hub.store()
            .card_dir(self.id)
            .join(self.media_version.to_string())
    }
    /// The card for its poster and the window, without card-writer's job.
    pub(crate) fn view(&self) -> Value {
        let mut v = json!(self);
        let fields = v.as_object_mut().unwrap();
        fields.remove("writing");
        fields.remove("prov");
        v
    }
    /// The window's copy. It shows nothing of a card until card-writer is finished with it, and
    /// drops the version it had.
    fn window_view(&self) -> Value {
        if self.status == "writing" {
            json!({"id":self.id,"updated_at":self.updated_at,"status":self.status})
        } else {
            self.view()
        }
    }
    pub(crate) fn publish(&self, hub: &Hub) -> Value {
        hub.emit(ServerEvent::CardUpserted(self.window_view()));
        self.view()
    }
    /// What the poster gets back from a post or an update.
    fn posted(&self) -> Value {
        let mut v = self.view();
        if self.status == "writing" {
            let label = format!("A{}", self.id);
            v["note"] = json!(crate::card_writer::post_note(&label));
            v["card"] = json!(label);
        }
        v
    }
    /// Save and show the card. If that closed it, returns the questions that waited for it too.
    fn save(&mut self, hub: &Hub) -> Result<(Value, Vec<questions::Question>)> {
        if self.status != "open" || self.fields.extra.snoozed_until.is_some_and(|t| t > now_ms()) {
            self.pending_alert = false;
        }
        let rearmed = hub.store()
            .save_card(self, Some(self.updated_at), |_| Ok(()))?;
        Ok((self.publish(hub), rearmed.publish(hub)))
    }
}
fn local(hub: &Hub, url: &str) -> Result<crate::web_preview::Target> {
    let target = crate::web_preview::parse(url, &crate::panels::own_ports(hub))?;
    ensure!(!target.https, "use a local http URL");
    Ok(target)
}
/// The most steps on a card, and the most its fields take up as JSON.
const MAX_STEPS: usize = 100;
const MAX_JSON: usize = 256 * 1024;
/// How much of `MAX_JSON` the `action_steps` that can end up on one card may take. The rest is for
/// the words `answer_card` puts around them, so an answer can always open the card.
const MAX_ACTION_JSON: usize = 200 * 1024;

/// Every problem with the steps of a card, or of the card an option opens.
fn step_problems(steps: &[Step]) -> Vec<String> {
    let mut found = Vec::new();
    if steps.len() > MAX_STEPS || !steps.iter().all(|s| length(&s.text, 1, 500)) {
        found.push(format!("check the steps: at most {MAX_STEPS}, each with 1 to 500 characters of text"));
    }
    for (i, step) in steps.iter().enumerate() {
        let n = i + 1;
        if !valid_copy(&step.copy) {
            found.push(format!("check the labels and text of step {n}'s copy"));
        }
        if !valid_links(&step.links) {
            found.push(format!("invalid link in step {n}"));
        }
    }
    found
}

/// Every problem with the `action_steps` of a question's options. `together`: the human can pick
/// several options, and one card then has the steps of them all.
pub(crate) fn action_problems(options: &[questions::Choice], together: bool) -> Vec<String> {
    let mut found = Vec::new();
    let too_big = |steps: &[&Step]| serde_json::to_vec(steps).map_or(true, |v| v.len() > MAX_ACTION_JSON);
    let limit = MAX_ACTION_JSON / 1024;
    for o in options {
        let name = format!("option {}", o.letter);
        if o.action_blocking_prod && o.action_steps.is_empty() {
            found.push(format!("{name}: action_blocking_prod needs action_steps, because it pins the card they open"));
        }
        found.extend(step_problems(&o.action_steps).into_iter().map(|p| format!("{name}'s action_steps: {p}")));
        if o.action_steps.iter().any(|s| s.done) {
            found.push(format!("{name}'s action_steps: leave out done, because every step starts unticked"));
        }
        if !together && too_big(&o.action_steps.iter().collect::<Vec<_>>()) {
            found.push(format!("{name}'s action_steps take more than {limit} KiB"));
        }
    }
    let all: Vec<&Step> = options.iter().flat_map(|o| &o.action_steps).collect();
    if together && all.len() > MAX_STEPS {
        found.push(format!("the options have {} action_steps in all: at most {MAX_STEPS}, because the human can pick every option", all.len()));
    }
    if together && too_big(&all) {
        found.push(format!("the action_steps of all options take more than {limit} KiB, and the human can pick every option"));
    }
    found
}

/// Every problem with the words on a card, whoever wrote them. `new_links`: false for links an
/// older card already had, from before their number and labels were checked.
fn problems(f: &Fields, new_links: bool) -> Vec<String> {
    let mut found: Vec<String> = f.extra.validate().err().map(|e| e.to_string()).into_iter().collect();
    let mut need = |ok: bool, why: &str| {
        if !ok {
            found.push(why.into());
        }
    };
    need(f.extra.project.is_some(), "project is required");
    need(
        length(&f.title, 4, 200) && !f.title.contains(['\r', '\n']),
        "title needs 4 to 200 characters on one line",
    );
    need(length(&f.summary, 10, 1200), "summary needs 10 to 1200 characters");
    for problem in step_problems(&f.steps) {
        need(false, &problem);
    }
    need(
        f.pictures.len() <= 6
            && f.pictures
                .iter()
                .all(|p| length(&p.caption, 1, 200) && Path::new(&p.path).is_absolute()),
        "use up to six captioned pictures with absolute paths",
    );
    need(!new_links || valid_links(&f.links), "invalid link");
    need(
        f.primary_action.as_ref().is_none_or(|a| length(&a.label, 1, 60)),
        "invalid button label",
    );
    need(
        serde_json::to_vec(f).is_ok_and(|v| v.len() <= MAX_JSON),
        "card text exceeds 256 KiB",
    );
    found
}
fn validate(hub: &Hub, f: &Fields, new_links: bool) -> Result<()> {
    let found = problems(f, new_links);
    ensure!(found.is_empty(), "{}", found.join("\n"));
    ensure!(
        f.nag_every_min.is_none_or(|m| (15..=1440).contains(&m)),
        "nag_every_min must be between 15 and 1440 minutes"
    );
    ensure!(
        matches!(
            f.kind.as_str(),
            "action" | "outreach" | "review" | "approval"
        ),
        "unknown card kind"
    );
    ensure!(
        f.external_id.as_ref().is_none_or(|s| length(s, 1, 200)),
        "invalid external_id"
    );
    if let Some(url) = f.primary_action.as_ref().and_then(|a| a.url.as_ref()) {
        ensure!(
            (url.starts_with("https://") && url.parse::<axum::http::Uri>().is_ok_and(|u| u.host().is_some()) && questions::web_address(url))
                || local(hub, url).is_ok(),
            "use https or local http"
        );
    }
    if let Some(url) = &f.callback_url {
        local(hub, url)?;
    }
    Ok(())
}
fn app_source(args: &Value) -> Result<&str> {
    let source = args["source"].as_str().context("source required")?;
    let slug = source.strip_prefix("app:").context("use app:<slug>")?;
    ensure!(
        (1..=64).contains(&slug.len())
            && slug
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            && !slug.starts_with('-')
            && !slug.ends_with('-'),
        "invalid app slug"
    );
    Ok(source)
}
fn external(hub: &Hub, source: &str, args: &Value) -> Result<Option<Card>> {
    let key = args["external_id"]
        .as_str()
        .context("external_id required")?;
    Ok(hub
        .store()
        .cards(Some(source), Some(key), None, None, 1)?
        .pop())
}

fn post(hub: &Hub, source: &str, poster: Option<Who>, args: Value, patch: bool) -> Result<Value> {
    let reopen = match args.get("reopen") {
        None => false,
        Some(value) => value.as_bool().context("reopen must be a boolean")?,
    };
    if reopen {
        ensure!(
            !patch && poster.is_some() && args["external_id"].is_string(),
            "reopen requires post_card with external_id"
        );
    }
    // Whatever an earlier version let an agent post under such a key stays its own card.
    ensure!(
        patch || poster.is_none() || !args["external_id"].as_str().is_some_and(|key| key.starts_with(ANSWER_KEY)),
        "external_id can't start with {ANSWER_KEY}: Muster gives those to the cards an answer opens. \
         Use another one, or update_card with the id of a card you have already"
    );
    let old = if patch {
        Some(hub.store().card(id(&args)?)?)
    } else if args.get("external_id").is_some() || poster.is_none() {
        external(hub, source, &args)?
    } else {
        None
    };
    if let Some(c) = &old {
        ensure!(c.source == source, "only the poster can update this card");
        if !patch && poster.is_none() && c.status != "open" {
            return Ok(c.view());
        }
        ensure!(
            !reopen || c.status != "rejected",
            "the human rejected this card; post a new external_id or ask first"
        );
        ensure!(
            matches!(c.status.as_str(), "open" | "writing")
                || (reopen && matches!(c.status.as_str(), "done" | "withdrawn")),
            "card is already closed"
        );
    }
    let reopening = old.as_ref().is_some_and(|c| !matches!(c.status.as_str(), "open" | "writing"));
    // The human hasn't seen this occurrence yet: card-writer may still have it.
    let opening = old.as_ref().is_none_or(|c| reopening || (c.status == "writing" && c.opened_at.is_none()));
    // The poster changes its own words, not card-writer's.
    let asked = old.as_ref().map(Card::asked).transpose()?;
    let mut raw = match &asked {
        Some(asked) if patch => json!(asked),
        _ => json!({}),
    };
    for (k, v) in args.as_object().context("expected a card")? {
        ensure!(
            !matches!(
                k.as_str(),
                "rejected" | "snoozed_until" | "channel_id" | "status" | "poster" | "media_version"
                    | "last_nagged_at" | "pending_alert" | "opened_at" | "covers" | "covered_events" | "unlisted"
                    | "post" | "prov" | "writing" | "asked_as" | "rewritten"
            ) && !(patch && k == "external_id")
                && !(poster.is_none() && matches!(k.as_str(), "alert" | "nag_every_min")),
            "cannot set {k}"
        );
        raw[k] = v.clone();
    }
    let mut fields: Fields = serde_json::from_value(raw)?;
    // A feed may resend its snapshot after the human has checked some steps.
    if reopening {
        for step in &mut fields.steps {
            step.done = false;
        }
    } else if !patch && let Some(previous) = &asked {
        for (index, step) in fields.steps.iter_mut().enumerate() {
            if args["steps"][index].get("done").is_none()
                && let Some(prior) = previous.steps.get(index)
                && prior.text == step.text
            {
                step.done = prior.done;
            }
        }
    }
    if !reopening {
        fields.extra.snoozed_until = old.as_ref().and_then(|c| c.fields.extra.snoozed_until);
    }
    fields.extra.channel_id = poster
        .as_ref()
        .and_then(|p| hub.session(p.session_id))
        .map(|s| s.channel_id);
    validate(hub, &fields, !patch || args.get("links").is_some())?;
    // Patches inherit omitted fields, even if a previously linked schedule is gone.
    if let Some(id) = fields.resume_schedule_id
        && (!patch || args.get("resume_schedule_id").is_some()
            || old.as_ref().and_then(|c| c.fields.resume_schedule_id) != Some(id))
    {
        let who = poster.as_ref().context("only a named agent can set resume_schedule_id")?;
        let (agent, prov) = hub.agents().session_agent_prov(who.session_id);
        let agent = agent.filter(|a| Some(a.id) == who.agent_id && Some(a.created_at) == who.agent_created_at)
            .context("only a named agent can set resume_schedule_id")?;
        let schedule = hub.schedules.get(id)
            .with_context(|| format!("no schedule {id} (see list_schedules)"))?;
        use crate::agents::Origin;
        let lead = agents::is_lead(&agent)
            && !matches!(prov.map(|p| p.origin), Some(Origin::Webhook | Origin::Addon(_)));
        ensure!(
            schedule.belongs_to(agent.id) || lead,
            "only a lead agent outside webhook or add-on work can link schedule {id} because it neither runs on you nor was made by you"
        );
    }
    if let Some(old) = &old
        && !reopening
        && asked.as_ref() == Some(&fields)
        && (poster.is_none() || old.poster == poster)
    {
        return Ok(old.posted());
    }

    // A changed patch refreshes explicitly supplied files. A feed resends
    // the entire snapshot, so reuse the stored files for unchanged lists.
    let (pictures_changed, videos_changed) = match &old {
        None => (true, true),
        Some(_) if patch => (args.get("pictures").is_some(), args.get("videos").is_some()),
        Some(old) => (
            asked.as_ref().is_none_or(|a| a.pictures != fields.pictures),
            old.fields.extra.videos != fields.extra.videos,
        ),
    };
    let next_post = old.as_ref().map_or(1, |c| c.post.saturating_add(1));
    let seen = match (&old, &asked) {
        (Some(old), Some(asked)) if !reopening => {
            old.seen(asked, &fields, |i| patch || args["steps"][i].get("done").is_some())
        }
        _ => None,
    };
    let (rewrite, revision) = match (&old, &asked) {
        // Card-writer already has these words: its job goes on, whatever the deadline or ticks.
        (Some(old), Some(asked)) if old.status == "writing" && asked.words() == fields.words() => {
            let mut rewrite = old.rewrite.clone();
            if let Some(job) = &mut rewrite.writing {
                job.facts = fields.facts();
                job.seen = seen;
            }
            (rewrite, old.post)
        }
        // A new setting, deadline or tick needs no new words.
        (Some(old), Some(asked)) if old.status == "open" && asked.words() == fields.words() => {
            if old.rewrite.asked_as.is_some() {
                fields.reword(&old.fields);
            }
            (old.rewrite.clone(), next_post)
        }
        // Card-writer works for agents. An app's feed shows its own words.
        _ if poster.is_some() => {
            let mut rewrite = crate::card_writer::prepare(hub, fields.facts())?;
            if let Some(job) = &mut rewrite.writing {
                job.seen = seen;
            }
            (rewrite, next_post)
        }
        _ => (Default::default(), next_post),
    };
    let writing = rewrite.writing.is_some();
    let prov = match (&old, &poster) {
        (Some(old), _) if writing && old.post == revision => old.prov,
        (_, Some(p)) if writing => Some(agents::outgoing(hub.agents().prov(p.session_id)).prov(None)),
        _ => None,
    };
    let now = now_ms();
    let wants_alert = fields.alert || fields.nag_every_min.is_some();
    let alert = opening && wants_alert && reminders_enabled();
    let (pending_alert, last_nagged_at) = match old.as_ref().filter(|_| !opening) {
        None => {
            // The human can't open the card before card-writer is finished with it.
            let defer = alert && (writing || hold_alert(hub, now));
            (defer, (alert && !defer).then_some(now))
        }
        Some(previous) => {
            let restart = fields.nag_every_min.is_some_and(|next| {
                previous.fields.nag_every_min.is_none_or(|prior| next < prior)
            });
            let last = if restart { Some(now) } else { previous.last_nagged_at };
            (previous.pending_alert && wants_alert, last)
        }
    };
    let mut c = Card {
        id: old.as_ref().map_or(0, |c| c.id),
        created_at: old.as_ref().map_or(now, |c| c.created_at),
        opened_at: match &old {
            Some(c) if !opening => Some(c.opened_at.unwrap_or(c.created_at)),
            _ => (!writing).then_some(now),
        },
        updated_at: now,
        source: source.into(),
        poster,
        status: if writing { "writing" } else { "open" }.into(),
        post: revision,
        rewrite,
        prov,
        withdraw_reason: None,
        pending_alert,
        last_nagged_at,
        fields,
        media_version: old.as_ref().map_or(0, |c| c.media_version),
        covers: vec![],
        covered_events: vec![],
        unlisted: None,
    };
    let rearmed = hub.store()
        .save_card(&mut c, old.as_ref().map(|c| c.updated_at), |c| {
            if !pictures_changed && !videos_changed {
                return Ok(());
            }
            c.media_version = c.updated_at;
            media::store(hub, c, old.as_ref(), pictures_changed, videos_changed)
        })?;
    debug_assert!(rearmed.is_empty(), "a post never closes a card");
    if reopening {
        questions::retire_reminders(hub);
    }
    let shown = old.as_ref().is_some_and(|c| c.status == "open");
    if let Some(old) = old {
        if old.media_version != c.media_version {
            let _ = std::fs::remove_dir_all(old.dir(hub));
        }
        if old.status == "writing" && old.post != c.post {
            crate::card_writer::take_back(hub, Kind::Action, old.id, old.post, &old.rewrite)?;
        }
    }
    if writing {
        hub.card_work.notify_one();
    } else if let Some(card) = crate::blocked::Posted::card(&c).filter(|_| opening) {
        // A tick or a new deadline on a card the human has already is no new card.
        crate::blocked::card_landed(hub, card);
    }
    if shown || !writing {
        c.publish(hub);
    }
    if alert && !pending_alert {
        c.alert(hub, now, "open");
    }
    Ok(c.posted())
}

fn reminders_enabled() -> bool {
    std::env::var_os("MUSTER_CARD_REMINDERS").as_deref() != Some(std::ffi::OsStr::new("0"))
}

fn send_alert(
    hub: &Hub, target: CardTarget, kind: &str, at: i64, channel_id: Option<i64>,
    summary: String, body: String,
) {
    notify::dispatch(hub, &Note {
        summary, body, card: Some(target), session_id: None, channel_id,
        state: None, state_since: at, state_seq: 0,
    });
    let card_id = match target {
        CardTarget::One(id) => Some(id),
        CardTarget::Summary => None,
    };
    tracing::info!(card_id, kind, "card alert sent");
}

pub(crate) fn spawn_nags(hub: Arc<Hub>) {
    if !reminders_enabled() {
        return;
    }
    tokio::spawn(async move {
        loop {
            if let Err(e) = nag_tick(&hub, now_ms()) {
                tracing::warn!("checking card reminders: {e:#}");
            }
            tokio::time::sleep(std::time::Duration::from_secs(45)).await;
        }
    });
}

pub(crate) fn nag_tick(hub: &Hub, now: i64) -> Result<()> {
    if hold_alert(hub, now) {
        return Ok(());
    }
    let due = hub.store().due_card_nags(now)?;
    if due.is_empty() {
        return Ok(());
    }
    let claimed = hub.store().claim_card_nags(due, now)?;
    if claimed.len() > 2 {
        let mut ids = claimed.iter().take(8).map(|c| format!("A{}", c.id)).collect::<Vec<_>>().join(", ");
        if claimed.len() > 8 {
            ids.push_str(", …");
        }
        send_alert(hub, CardTarget::Summary, "summary", now, None,
            format!("{} action cards need you", claimed.len()), ids);
    } else {
        for card in claimed {
            card.alert(hub, now, if card.pending_alert { "open" } else { "reminder" });
        }
    }
    Ok(())
}

pub(crate) const FOLLOW_THROUGH: &str = "muster:follow_through";
pub(crate) const WATCHDOG: &str = "muster:watchdog";
/// The external id of the one card about blocked work.
pub(crate) const WATCHDOG_KEY: &str = "blocked-work-rollup";
/// The external id of the one card about open pull requests that have no card.
pub(crate) const UNLISTED_KEY: &str = "unlisted-open-prs";
/// How many cards from `WATCHDOG` there can be.
const WATCHDOG_CARDS: usize = 2;

/// Is a card from `source` one of Muster's own reminders? Those report on other work, so no work
/// can wait for one.
pub(crate) fn own_reminder(source: &str) -> bool {
    matches!(source, FOLLOW_THROUGH | WATCHDOG)
}

pub(crate) fn stall_key(number: i64) -> String {
    format!("stalled-q-{number}")
}

/// What the external id of every project's staging reminder starts with.
pub(crate) const STAGING_KEY: &str = "staging-rollup-";

/// The external id of `project`'s staging reminder. A digest of the exact name, so two projects
/// never share a card, whatever characters or capitals set them apart.
pub(crate) fn staging_key(project: &str) -> String {
    use sha2::Digest;
    let digest: String = sha2::Sha256::digest(project).iter().map(|b| format!("{b:02x}")).collect();
    format!("{STAGING_KEY}{digest}")
}

/// The project Muster files `q`'s reminders under.
pub(crate) fn project_of(q: &questions::Question) -> String {
    q.extra.project.as_ref().or(q.product.as_ref())
        .map(|p| p.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|p| !p.is_empty()).unwrap_or_else(|| "General".into())
}

/// "4 hours". Whole units, days from two days on.
pub(crate) fn age(ms: i64) -> String {
    let (amount, unit) = match ms / 1000 {
        s if s >= 2 * 86400 => (s / 86400, "day"),
        s if s >= 3600 => (s / 3600, "hour"),
        s if s >= 60 => (s / 60, "minute"),
        s => (s, "second"),
    };
    format!("{amount} {unit}{}", if amount == 1 { "" } else { "s" })
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max { return text.into() }
    text.chars().take(max - 1).chain(['…']).collect()
}

/// A new open card, from Muster itself unless the caller names a poster.
fn reminder(fields: Fields, now: i64) -> Card {
    Card {
        id: 0, source: FOLLOW_THROUGH.into(), status: "open".into(), created_at: now,
        opened_at: Some(now), updated_at: now, poster: None, withdraw_reason: None,
        last_nagged_at: None, pending_alert: false, media_version: 0, covers: vec![], covered_events: vec![], unlisted: None, fields,
        post: first_post(), rewrite: Default::default(), prov: None,
    }
}

pub(crate) fn withdraw_stall(old: Option<Card>) -> Option<Card> {
    let mut c = old.filter(|c| c.status == "open")?;
    c.status = "withdrawn".into();
    c.fields.extra.snoozed_until = None;
    c.withdraw_reason = Some("The answer or the work has changed.".into());
    Some(c)
}

pub(crate) fn stall_card(hub: &Hub, q: &questions::Question, f: &questions::FollowThrough,
    elapsed_ms: i64, now: i64) -> Result<Card> {
    let id = q.id;
    let project = project_of(q);
    let age = age(elapsed_ms);
    let progress = match f.stage {
        // A question that was blocked since starts again on a new clock.
        questions::FollowThroughStage::Pending if q.answer.as_ref().is_some_and(|a| f.updated_at > a.at) =>
            format!("This work resumed {age} ago. We’re still waiting for an update."),
        questions::FollowThroughStage::Pending =>
            format!("You answered {age} ago. We’re still waiting for the first update."),
        questions::FollowThroughStage::Merged =>
            format!("The agent reported a merge {age} ago. We’re still waiting for a check on staging."),
        questions::FollowThroughStage::Blocked =>
            format!("The agent said it was blocked {age} ago, but there is no open question or action card saying what it needs."),
        _ => bail!("Only pending, merged or blocked work can stall."),
    };
    let asker = &q.asker;
    let agent = asker.agent_id.and_then(|id| relay::agent_then(hub, id, asker.agent_created_at));
    let sid = agent.as_ref().and_then(|a| a.session_id).unwrap_or(asker.session_id);
    use crate::model::AgentState;
    let state = if agent.is_some_and(|a| a.asleep_at.is_some()) {
        "is asleep"
    } else {
        match hub.session(sid).map(|s| s.state) {
            None | Some(AgentState::Exited) => "has exited",
            Some(AgentState::Idle) => "is idle",
            Some(AgentState::NeedsApproval | AgentState::AskingQuestion) => "is waiting for an answer",
            Some(AgentState::Error | AgentState::Stuck) => "needs help",
            Some(AgentState::Starting | AgentState::Working) => "is working",
        }
    };
    let nudge = format!("Please check my answer to Q{id}, finish the work and report progress with update_question_follow_through. If you’re blocked, post an action card or a question with what you need.");
    let fields: Fields = serde_json::from_value(json!({
        "external_id": stall_key(id), "project": project, "channel_id": q.extra.channel_id,
        "title": format!("Stalled after approval · Q{id} ({project})"),
        "summary": format!("Q{id} — {} {progress} {} {state}.", q.question, asker.label),
        "details": format!("Ask {} to check Q{id}. Marking this reminder done or rejecting it clears it until the next update.\n\n{nudge}", asker.label),
        "copy_blocks": [{"label": "Message for the agent", "text": nudge}]
    }))?;
    validate(hub, &fields, true)?;
    Ok(reminder(fields, now))
}

/// The reminder that `waiting`, answered questions of `project`, stopped at staging. `open`: the
/// one the human has now. It changes in place and keeps its snooze. None: it says all this already.
pub(crate) fn staging_card(open: Option<Card>, project: &str, waiting: &[questions::Question], now: i64) -> Result<Option<Card>> {
    /// The most questions Details lists, so the card stays within its size limit.
    const LISTED: usize = 100;
    let covers: Vec<_> = waiting.iter().filter_map(Covered::of).collect();
    ensure!(!covers.is_empty() && covers.len() == waiting.len(), "Only reported work can wait on staging.");
    let since = |i: usize| age(now.saturating_sub(covers[i].reported_at).max(0));
    let one = waiting.len() == 1;
    let more = |shown: usize| match waiting.len() - shown {
        0 => String::new(),
        n => format!(" And {n} more."),
    };

    let mut summary = String::from("Checked on staging but not reported as done:");
    let mut shown = 0;
    for (i, q) in waiting.iter().enumerate() {
        let line = format!(" Q{} — {} ({} ago).", q.id, clip(&q.question, 160), since(i));
        if summary.chars().count() + line.chars().count() > 1100 { break }
        summary.push_str(&line);
        shown += 1;
    }
    summary.push_str(&more(shown));

    let mut details = String::new();
    for (i, q) in waiting.iter().take(LISTED).enumerate() {
        details.push_str(&format!("Q{} — {} Checked on staging {} ago. Asked by {}.\n", q.id, q.question, since(i), q.asker.label));
    }
    details.push_str(more(waiting.len().min(LISTED)).trim_start());
    details = format!("{}\n\nMarking this card done or rejecting it silences the reminder for {} until its agent reports again. \
        Another question that waits too long opens the card again.",
        details.trim_end(), if one { "this question" } else { "each of these questions" });

    let names: Vec<_> = waiting.iter().take(LISTED).map(|q| format!("Q{}", q.id)).collect();
    let listed = if waiting.len() > LISTED {
        format!("{}, and {} more", names.join(", "), waiting.len() - LISTED)
    } else {
        names.join(", ")
    };
    let nudge = format!("Please check {listed}: the work was verified on staging, but it isn’t reported as done. \
        If it’s live in production, call update_question_follow_through with the question’s number and stage done. \
        If it isn’t, finish the work. If you’re blocked, post an action card or a question with what you need, then report blocked.");
    let mut askers: Vec<&str> = Vec::new();
    for q in waiting {
        if !askers.contains(&q.asker.label.as_str()) { askers.push(&q.asker.label) }
    }
    let channel = waiting[0].extra.channel_id.filter(|id| waiting.iter().all(|q| q.extra.channel_id == Some(*id)));
    let project_name = clip(project, 80);
    let mut fields: Fields = serde_json::from_value(json!({
        "external_id": staging_key(project), "project": project_name, "channel_id": channel,
        "title": format!("Verified on staging · {project_name} ({}waiting)", if one { "1 item ".into() } else { format!("{} ", waiting.len()) }),
        "summary": summary, "details": details,
        "copy_blocks": [{
            "label": if askers.len() == 1 { "Message for the agent" } else { "Message for the agents" },
            "hint": clip(&format!("For {}", askers.join(", ")), 200), "text": nudge,
        }]
    }))?;
    let found = problems(&fields, true);
    ensure!(found.is_empty(), "{}", found.join("\n"));
    let Some(open) = open else { return Ok(Some(Card { covers, ..reminder(fields, now) })) };
    fields.extra.snoozed_until = open.fields.extra.snoozed_until;
    let same = open.fields == fields && open.covers == covers;
    Ok((!same).then_some(Card { fields, covers, ..open }))
}

/// The card about blocked work (src/blocked.rs). `open`: the one the human has now. It changes in
/// place and keeps its snooze. None: it says all this already.
pub(crate) fn watchdog_card(open: Option<Card>, rollup: crate::blocked::Rollup, now: i64) -> Result<Option<Card>> {
    let crate::blocked::Rollup { title, summary, details, messages, covers: covered_events } = rollup;
    let one = messages.len() == 1;
    let blocks: Vec<_> = messages.into_iter().map(|(who, text)| {
        let label = if one { "Message for the agent".into() } else { format!("Message for {who}") };
        json!({"label": label, "hint": format!("For {who}"), "text": text})
    }).collect();
    let fields: Fields = serde_json::from_value(json!({
        "external_id": WATCHDOG_KEY, "project": "Muster", "title": title, "summary": summary, "details": details,
        "copy_blocks": blocks,
    }))?;
    own_card(open, fields, now, |c| c.covered_events = covered_events)
}

/// The card about open pull requests that have no card (src/unlisted.rs). As `watchdog_card`. A
/// step stays ticked until it has a pull request that no ticked step had.
pub(crate) fn unlisted_card(open: Option<Card>, on: crate::unlisted::OnCard, now: i64) -> Result<Option<Card>> {
    let mut fields = crate::unlisted::words(&on);
    fields["external_id"] = json!(UNLISTED_KEY);
    fields["project"] = json!("Muster");
    let mut fields: Fields = serde_json::from_value(fields)?;
    let ticked: Vec<&str> = open.iter().flat_map(|c| &c.fields.steps).filter(|s| s.done)
        .flat_map(|s| s.links.iter().map(|l| l.url.as_str())).collect();
    for step in &mut fields.steps {
        step.done = step.links.iter().all(|l| ticked.contains(&l.url.as_str()));
    }
    own_card(open, fields, now, |c| c.unlisted = Some(on))
}

/// `fields` on `open`, a card from `WATCHDOG`, or on a new one. `about` sets what it is about.
/// None: it says all this already.
fn own_card(open: Option<Card>, mut fields: Fields, now: i64, about: impl FnOnce(&mut Card)) -> Result<Option<Card>> {
    let found = problems(&fields, true);
    ensure!(found.is_empty(), "{}", found.join("\n"));
    let Some(open) = open else {
        let mut card = Card { source: WATCHDOG.into(), ..reminder(fields, now) };
        about(&mut card);
        return Ok(Some(card));
    };
    fields.extra.snoozed_until = open.fields.extra.snoozed_until;
    let mut card = Card { fields, ..open.clone() };
    about(&mut card);
    let same = open.fields == card.fields && open.covered_events == card.covered_events && open.unlisted == card.unlisted;
    Ok((!same).then_some(card))
}

/// The card about blocked work once nothing on it is open. `open`: None when its record doesn't
/// read, and then a readable one takes its place.
pub(crate) fn withdraw_watchdog(open: Option<Card>, now: i64) -> Result<Card> {
    withdraw_own(open, now, "Nothing on this card is blocked any more.", json!({
        "external_id": WATCHDOG_KEY, "project": "Muster", "title": "Blocked work",
        "summary": "Muster couldn’t read what was saved for this card. Nothing is blocked now.",
    }))
}

/// The card about open pull requests that have no card, once none is left. As `withdraw_watchdog`.
pub(crate) fn withdraw_unlisted(open: Option<Card>, now: i64) -> Result<Card> {
    withdraw_own(open, now, "No pull request on this card still needs one of its own.", json!({
        "external_id": UNLISTED_KEY, "project": "Muster", "title": "Unlisted open PRs",
        "summary": "Muster couldn’t read what was saved for this card. No open pull request is left without a card.",
    }))
}

fn withdraw_own(open: Option<Card>, now: i64, why: &str, unread: Value) -> Result<Card> {
    let card = match open {
        Some(card) => card,
        None => Card { source: WATCHDOG.into(), ..reminder(serde_json::from_value(unread)?, now) },
    };
    let mut card = withdraw_stall(Some(card)).context("the card is closed already")?;
    card.withdraw_reason = Some(why.into());
    Ok(card)
}

/// How the external ids of the action cards that answers open start. Only Muster gives these out.
const ANSWER_KEY: &str = "question-action-";
/// How they start for question `number`.
pub(crate) fn answer_keys(number: i64) -> String {
    format!("{ANSWER_KEY}{number}-")
}
/// The external id of the card opened by the answer given at `at`. Each answer has its own card, so
/// what an agent hears about one card is never about the next.
pub(crate) fn answer_key(number: i64, at: i64) -> String {
    format!("{}{at}", answer_keys(number))
}

/// `text` on a line that shows no links: each `[label](url)` becomes its label.
fn link_labels(text: &str) -> String {
    let (mut out, mut rest) = (String::new(), text);
    while let Some(open) = rest.find('[') {
        let link = rest[open..].split_once("](")
            .filter(|(label, _)| !label[1..].trim().is_empty() && !label[1..].contains(['[', ']']))
            .and_then(|(label, after)| Some((&label[1..], after.split_once(')')?)))
            .filter(|(_, (url, _))| questions::web_address(url) || crate::links::is_link(url));
        match link {
            Some((label, (_, after))) => {
                out.push_str(&rest[..open]);
                out.push_str(label);
                rest = after;
            }
            None => {
                out.push_str(&rest[..=open]);
                rest = &rest[open + 1..];
            }
        }
    }
    out + rest
}

/// The asker's action card with the `action_steps` of the options the human picked on `q`. None:
/// they have none. `key`: its external id.
///
/// `questions::check` bounds everything it is made of, so what a question passed fits on it.
pub(crate) fn answer_card(q: &questions::Question, key: String, now: i64) -> Result<Option<Card>> {
    let picked = q.picked_actions();
    let (title, needs) = match picked[..] {
        [] => return Ok(None),
        [o] => (format!("Q{}: {}", q.id, link_labels(&o.text)), o.needs_you.as_deref()),
        _ => (format!("Follow up on Q{}: {}", q.id, link_labels(&q.question)), None),
    };
    let summary = [needs, Some(q.context.as_str())].into_iter().flatten().find(|s| length(s, 10, usize::MAX))
        .map_or_else(|| format!("Follow-up steps from your answer to Q{}.", q.id), |s| clip(s, 1200));
    let mut details = format!("Muster opened this card when you answered Q{}: {}\n\nYou picked:\n", q.id, q.question);
    for o in &picked {
        details.push_str(&format!("{}) {}\n", o.letter, o.text));
    }
    if let Some(more) = &q.details {
        details.push_str(&format!("\n{more}"));
    }
    let steps: Vec<Step> = picked.iter().flat_map(|o| &o.action_steps).take(MAX_STEPS)
        .map(|s| Step { done: false, ..s.clone() }).collect();
    let fields: Fields = serde_json::from_value(json!({
        "external_id": key, "project": project_of(q), "channel_id": q.extra.channel_id,
        "title": clip(&title, 200), "summary": summary, "details": clip(details.trim_end(), 4000),
        "note_to_self": clip(&q.note_to_self, 4000), "steps": steps,
        "blocking_prod": picked.iter().any(|o| o.action_blocking_prod),
    }))?;
    let found = problems(&fields, true);
    ensure!(found.is_empty(), "{}", found.join("\n"));
    Ok(Some(Card { source: source_of(&q.asker), poster: Some(q.asker.clone()), ..reminder(fields, now) }))
}

/// Stands in for card `id`, which an answer to `q` opened and whose record doesn't read any more:
/// what its row still says about it, so lists and windows can show it closed.
pub(crate) fn lost_answer_card(q: &questions::Question, id: i64, key: Option<String>, title: Option<String>, created_at: i64) -> Result<Card> {
    let title = title.filter(|t| length(t, 4, 200) && !t.contains(['\r', '\n'])).unwrap_or_else(|| format!("Follow-up steps for Q{}", q.id));
    let fields = serde_json::from_value(json!({
        "external_id": key, "project": project_of(q), "channel_id": q.extra.channel_id, "title": title,
        "summary": "Muster couldn't read what was saved for this card, so its steps are gone.",
    }))?;
    Ok(Card { id, source: source_of(&q.asker), poster: Some(q.asker.clone()), ..reminder(fields, created_at) })
}

/// `card`, opened by the answer to question `number`, once the human takes that answer back.
pub(crate) fn withdraw_answer_card(mut card: Card, number: i64) -> Card {
    card.status = "withdrawn".into();
    card.withdraw_reason = Some(format!("The answer to Q{number} was undone."));
    card.fields.extra.snoozed_until = None;
    card.pending_alert = false;
    card.rewrite.writing = None;
    card
}

/// The source of the cards `who` posts.
pub(crate) fn source_of(who: &Who) -> String {
    who.agent_id.map_or_else(|| format!("session:{}", who.session_id), |n| format!("agent:{n}"))
}

/// Does `list_cards` show `me` a card with this source and status? A named agent reads every card
/// but one card-writer still has for somebody else, an unnamed session its own.
pub(crate) fn readable(me: &Who, source: &str, status: &str) -> bool {
    source == source_of(me) || (me.agent_id.is_some() && status != "writing")
}

/// May `me` say that card `id` holds up its work? `row`: the card in the transaction that stores
/// the report. The refusal is the same for a card it can't read and for one that doesn't exist.
pub(crate) fn check_blocker(me: &Who, id: i64, row: Option<&questions::BlockerRow>) -> Result<()> {
    let source = row.and_then(|r| r.source.as_deref().filter(|s| readable(me, s, &r.status)))
        .with_context(|| format!("no action card A{id} that you can read (see list_cards)"))?;
    ensure!(!own_reminder(source),
        "A{id} is Muster’s own reminder about {}, so it can’t hold up work. Post what you need with post_card and pass that card’s id.",
        match row.and_then(|r| r.key.as_deref()) {
            _ if source != WATCHDOG => "answered questions",
            Some(UNLISTED_KEY) => "pull requests without a card",
            _ => "blocked work",
        });
    Ok(())
}

fn id(args: &Value) -> Result<i64> {
    args["id"].as_i64().context("card id required")
}
fn index(args: &Value) -> Result<usize> {
    args["index"]
        .as_u64()
        .map(|n| n as usize)
        .context("index required")
}
pub fn app(hub: &Hub, method: &str, args: Value) -> Result<Value> {
    match method {
        "upsert" => post(hub, app_source(&args)?, None, args.clone(), false),
        "resolve" => {
            let mut c = if args.get("id").is_some() {
                hub.store().card(id(&args)?)?
            } else {
                external(hub, app_source(&args)?, &args)?.context("unknown card")?
            };
            ensure!(
                c.source.starts_with("app:") && args.get("source").is_none_or(|s| s == &c.source),
                "wrong source"
            );
            let status = args["status"].as_str().context("status required")?;
            ensure!(
                matches!(status, "done" | "withdrawn"),
                "use done or withdrawn"
            );
            if c.status == status {
                return Ok(c.view());
            }
            ensure!(c.status == "open", "already closed");
            c.status = status.into();
            Ok(c.save(hub)?.0)
        }
        "list" => list(hub, &args, args["source"].as_str(), &shown(&args)),
        _ => bail!("unknown operation"),
    }
}
/// The states anyone may list. A card card-writer has is its poster's business.
const SHOWN: [&str; 4] = ["open", "done", "withdrawn", "rejected"];
fn shown(args: &Value) -> Vec<&str> {
    let status = args["status"].as_str().filter(|s| *s != "all");
    SHOWN.into_iter().filter(|s| status.is_none_or(|want| want == *s)).collect()
}
fn list(hub: &Hub, args: &Value, source: Option<&str>, statuses: &[&str]) -> Result<Value> {
    let limit = args["limit"]
        .as_u64()
        .unwrap_or(i64::MAX as u64)
        .min(i64::MAX as u64) as usize;
    let cards = hub.store().cards(source, None, Some(statuses), args["project"].as_str(), limit)?;
    Ok(json!({"cards":cards.iter().map(Card::view).collect::<Vec<_>>()}))
}
pub fn tool(hub: &Hub, caller: SessionId, name: &str, args: Value) -> Result<Value> {
    let me = relay::who(hub, caller).context("missing caller")?;
    ensure!(
        me.kind != crate::model::SessionKind::Shell,
        "only agent sessions post cards"
    );
    let source = source_of(&me);
    match name {
        "post_card" | "update_card" => post(hub, &source, Some(me), args, name == "update_card"),
        "withdraw_card" => {
            let mut c = hub.store().card(id(&args)?)?;
            let why = args["reason"]
                .as_str()
                .filter(|s| length(s, 1, 500))
                .context("give a short reason")?;
            if c.source == source && c.status == "withdrawn" && crate::blocked::gives_up(hub, &me, "post_card", &format!("A{}", c.id))? {
                return Ok(c.view());
            }
            ensure!(
                c.source == source && matches!(c.status.as_str(), "open" | "writing"),
                "only your open cards can be withdrawn"
            );
            c.withdraw_reason = Some(why.into());
            c.status = "withdrawn".into();
            let rewrite = c.rewrite.clone();
            c.rewrite.writing = None;
            let (v, _) = c.save(hub)?;
            crate::card_writer::take_back(hub, Kind::Action, c.id, c.post, &rewrite)?;
            if let Some(card) = crate::blocked::Posted::card(&c) { crate::blocked::card_withdrawn(hub, card); }
            Ok(v)
        }
        "list_cards" => {
            let mine = args["mine"] == true || me.agent_id.is_none();
            let mut opts = args;
            let limit = opts["limit"].as_u64().unwrap_or(50).min(200) as usize;
            // The cards about blocked work and unlisted pull requests are the human's: they put every
            // workspace side by side. As many rows more make up for them.
            opts["limit"] = json!(limit + WATCHDOG_CARDS);
            let statuses = match opts["status"].as_str() {
                None if mine => vec!["open", "writing"],
                None => vec!["open"],
                Some("writing") if mine => vec!["writing"],
                Some("all") if mine => [&SHOWN[..], &["writing"]].concat(),
                Some(_) => shown(&opts),
            };
            let mut found = list(hub, &opts, mine.then_some(source.as_str()), &statuses)?;
            if let Some(cards) = found["cards"].as_array_mut() {
                cards.retain(|c| c["source"] != WATCHDOG);
                cards.truncate(limit);
            }
            Ok(found)
        }
        _ => bail!("unknown card tool"),
    }
}

pub fn read(hub: &Hub, method: &str, args: Value) -> Result<Value> {
    match method {
        "card.list" => list(hub, &args, None, &shown(&args)),
        "card.get" => Ok(hub.store().card(id(&args)?)?.window_view()),
        "card.picture" => {
            let c = hub.store().card(id(&args)?)?;
            ensure!(c.status != "writing", "card not ready");
            media::picture(hub, &c, index(&args)?)
        }
        "card.video" => media::ticket(hub, &args),
        _ => bail!("unknown method"),
    }
}
/// Send `poster` what `words` say to whoever gets it: the card's name for the first line, and the
/// text. Only the delivery knows who that is, because a poster's lead stands in once it has ended.
fn notify(hub: &Arc<Hub>, poster: Who, words: impl Fn(&Hub, &Who) -> (String, String) + Send + Sync + 'static) {
    let h = hub.clone();
    tokio::spawn(async move {
        let prefix = "[muster card ";
        let letter = relay::Letter {
            id: None,
            poster: &poster,
            recorder: None,
            from: "human".into(),
            from_session: None,
            prov: None,
            text: &|to| format!("{}\n{}", words(&h, to.who).1, to.note.unwrap_or_default()),
            envelope: &|to, from, origin, hop| {
                format!("{prefix}{} from={from} origin={} hop={hop}]", words(&h, to.who).0, origin.as_str())
            },
            prefix: prefix.into(),
            // The cold-answer rule (src/relay.rs): a cold, large conversation gets the outcome
            // in a new one. Nothing is saved for it: an outcome a backend restart cuts off is
            // not sent again either way.
            fresh: Some(relay::FreshRule { asked: false, decided: None, save: &|_| Ok(()) }),
        };
        let delivery = relay::deliver(&h, &letter).await;
        tracing::info!(poster = poster.label, status = ?delivery.status, "card outcome");
    });
}

/// How closed card `c` is called in words for `to`, and whether they can read it. The number of one
/// they can't read stays out, and so does what the human did with it.
fn closed_name(c: &Card, to: &Who) -> (String, bool) {
    if readable(to, &c.source, &c.status) {
        (format!("A{}", c.id), true)
    } else {
        ("an action card the human has now closed".into(), false)
    }
}

/// What closing `card` (its name for the reader) means for the questions that waited for it, in
/// words for `to`. Only the questions `to` can report on, which it can read too. None: none of them.
fn waited(hub: &Hub, card: &str, qs: &[questions::Question], to: &Who) -> Option<String> {
    let (pending, blocked): (Vec<_>, Vec<_>) = qs.iter().filter(|q| questions::may_record(q, to))
        .partition(|q| q.follow_through.as_ref().is_none_or(|f| f.stage != questions::FollowThroughStage::Blocked));
    let mut lines = Vec::new();
    if !pending.is_empty() {
        let names: Vec<_> = pending.iter().map(|q| format!("Q{}", q.id)).collect();
        let (was, is, answers) = if names.len() == 1 { ("was", "is", "its answer") } else { ("were", "are", "their answers") };
        lines.push(format!("{} {was} waiting for {card} and {is} pending again. Carry on from {answers} (list_questions with number shows it whole), \
            or post what you still need. Report progress with update_question_follow_through.", names.join(", ")));
    }
    for q in blocked {
        let other = q.follow_through.as_ref().and_then(|f| f.blockers().find(|b| questions::reads_blocker(hub, to, *b)))
            .map_or_else(|| "something else".into(), |b| b.to_string());
        lines.push(format!("Q{} no longer waits for {card}, but it’s still blocked by {other}.", q.id));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Tell the askers of the questions that waited for `c` that the human closed it. Not one whose
/// message would go to `poster`, which gets the card's own (an ended session's goes to its lead).
fn notify_askers(hub: &Arc<Hub>, c: &Card, waiting: &[questions::Question], poster: Option<Who>) {
    let mut told: Vec<Who> = poster.into_iter().collect();
    for q in waiting {
        let Some(to) = relay::recipient(hub, &q.asker).filter(|to| !told.iter().any(|t| relay::same(t, to))) else { continue };
        let theirs: Vec<_> = waiting.iter().filter(|q| relay::recipient(hub, &q.asker).is_some_and(|r| relay::same(&r, &to))).cloned().collect();
        if waited(hub, "", &theirs, &to).is_some() {
            let (c, number) = (c.clone(), q.id);
            // Whoever reported it blocked can have named a card this one can't read: say no more
            // than that it closed. The card's own words go to its poster alone.
            notify(hub, q.asker.clone(), move |hub, to| {
                let (card, shown) = closed_name(&c, to);
                let waited = waited(hub, &card, &theirs, to).unwrap_or_default();
                if shown { (card, format!("The human marked A{} {}.\n{waited}", c.id, c.status)) } else { (format!("Q{number}"), waited) }
            });
        }
        told.push(to);
    }
}

fn callback(hub: &Hub, c: &Card, action: &str, reason: Option<&str>, resumed_schedule: Option<&str>) {
    let Some(url) = &c.fields.callback_url else {
        return;
    };
    let Ok(t) = local(hub, url) else { return };
    let body =
        json!({"card_id":c.id,"external_id":c.fields.external_id,"action":action,"reason":reason,
        "snoozed_until":c.fields.extra.snoozed_until,"resumed_schedule":resumed_schedule,"at":now_ms()})
        .to_string();
    // Connect directly to loopback. No proxy, credentials, DNS lookup or redirects.
    let id = c.id;
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let request = async {
            let mut socket =
                match tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, t.port)).await
                {
                    Ok(s) => s,
                    Err(_) if t.host == crate::web_preview::Host::Localhost => {
                        tokio::net::TcpStream::connect((std::net::Ipv6Addr::LOCALHOST, t.port))
                            .await?
                    }
                    Err(e) => return Err(e.into()),
                };
            let path = t.rest.split('#').next().unwrap();
            let host = t.origin();
            socket.write_all(format!("POST {path} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",&host[7..],body.len()).as_bytes()).await?;
            let mut status = [0; 12];
            socket.read_exact(&mut status).await?;
            ensure!(status[9] == b'2', "callback declined");
            anyhow::Ok(())
        };
        if !matches!(
            tokio::time::timeout(std::time::Duration::from_secs(4), request).await,
            Ok(Ok(()))
        ) {
            tracing::warn!(id, "card callback failed")
        }
    });
}
pub fn human(hub: &Arc<Hub>, method: &str, args: Value) -> Result<Value> {
    let id = id(&args)?;
    let (kind, action) = method.split_once('.').context("unknown method")?;
    let reason = args["reason"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    ensure!(
        reason.is_none_or(|s| length(s, 1, 500)),
        "keep the reason under 501 characters"
    );
    let at = now_ms();
    let change = |e: &mut Extra| -> Result<()> {
        e.snoozed_until = match action {
            "snooze" => Some(
                args["snoozed_until"]
                    .as_i64()
                    .filter(|t| *t > at && *t <= 8640000000000000)
                    .context("choose a future time")?,
            ),
            "unsnooze" => None,
            "reject" => {
                e.rejected = Some(Rejection {
                    at,
                    reason: reason.map(str::to_owned),
                });
                None
            }
            _ => bail!("unknown action"),
        };
        Ok(())
    };
    let why = reason.unwrap_or("Reason left blank.");
    match kind {
        "question" => {
            let (q, (), rearmed) = hub.store().close_question(id, |q| {
                ensure!(
                    q.status == questions::Status::Open,
                    "question already closed"
                );
                change(&mut q.extra)?;
                if action == "reject" {
                    q.status = questions::Status::Rejected;
                }
                Ok(())
            })?;
            questions::publish(hub, &q);
            rearmed.publish(hub);
            if action == "reject" {
                // Whoever gets it reads the question too: its asker, or the lead that started them.
                let text = format!("The human rejected Q{id}: {}\n{why}\n{}", q.question, q.note_to_self);
                notify(hub, q.asker.clone(), move |_, _| (format!("Q{id}"), text.clone()));
            }
            Ok(questions::view(hub, &q, true))
        }
        "pr" => {
            let (p, ()) = hub.store().update_pr(id, |p| {
                ensure!(
                    matches!(p.status, prs::Status::Waiting | prs::Status::Stale)
                        && args["post"] == p.post,
                    "check the current pull request"
                );
                if action == "snooze" {
                    prs::ensure_auto_merge_off(p)?;
                }
                change(&mut p.extra)?;
                if action == "reject" {
                    p.status = prs::Status::Rejected;
                    p.drop_auto_merge();
                }
                Ok(())
            })?;
            prs::publish(hub, &p);
            if action == "reject" {
                let text = format!(
                    "The human rejected the card for {} #{}. The pull request is unchanged.\n{why}\n{}",
                    p.repo, p.number, p.summary
                );
                notify(hub, p.poster.clone(), move |_, _| (format!("P{id}"), text.clone()));
            }
            Ok(prs::view(&p))
        }
        "card" => {
            let mut c = hub.store().card(id)?;
            let resume = action == "complete" && args["resume_schedule"] == true;
            ensure!(
                c.status == "open" && args.get("updated_at").map_or(!resume, |v| v == c.updated_at),
                "check the latest card"
            );
            match action {
                "complete" => {
                    c.status = "done".into();
                    c.fields.extra.snoozed_until = None;
                }
                "toggle_step" => {
                    let s = c
                        .fields
                        .steps
                        .get_mut(index(&args)?)
                        .context("unknown step")?;
                    s.done = !s.done;
                }
                _ => {
                    change(&mut c.fields.extra)?;
                    if action == "reject" {
                        c.status = "rejected".into();
                    }
                }
            }
            if c.source == FOLLOW_THROUGH && c.status != "open"
                && c.fields.external_id.as_ref().is_some_and(|key| key.starts_with(STAGING_KEY))
            {
                let (c, silenced) = hub.store().dismiss_staging_card(c)?;
                for q in &silenced { questions::publish(hub, q); }
                return Ok(c.publish(hub));
            }
            if c.source == WATCHDOG && c.status != "open" {
                match c.fields.external_id.as_deref() {
                    Some(WATCHDOG_KEY) => {
                        let shown = hub.store().dismiss_watchdog_card(c)?.publish(hub);
                        crate::blocked::changed(hub);
                        return Ok(shown);
                    }
                    Some(UNLISTED_KEY) => return Ok(hub.store().dismiss_unlisted_card(c)?.publish(hub)),
                    // One that only a newer backend knows just closes.
                    _ => {}
                }
            }
            if c.source == FOLLOW_THROUGH && c.status != "open" {
                let number = c.fields.external_id.as_deref().and_then(|s| s.strip_prefix("stalled-q-"))
                    .context("Missing question number")?.parse()?;
                let (q, saved) = hub.store().update_follow_through(number, |q, old, _| {
                    ensure!(old.is_some_and(|old| old.id == id && old.updated_at == c.updated_at
                        && old.status == "open"), "Check the latest reminder.");
                    let f = q.follow_through.as_mut().filter(|f| f.stalled_card_id == Some(id))
                        .context("This reminder has changed.")?;
                    f.dismissed = true;
                    Ok(Some(c))
                })?;
                questions::publish(hub, &q);
                return Ok(saved.context("Missing reminder")?.publish(hub));
            }
            let (mut v, waiting) = c.save(hub)?;
            // The card is saved. Report its outcome even if saving the schedule fails.
            let result = c.fields.resume_schedule_id.filter(|_| resume)
                .map_or(Ok(None), |sid| crate::schedules::resume_from_card(hub, sid));
            let resumed = result.as_ref().ok().and_then(|name| name.as_deref());
            if matches!(action, "complete" | "snooze" | "reject") {
                callback(hub, &c, action, reason, resumed);
            }
            // The poster knows the card by its own words.
            let asked = c.asked()?;
            let to = c.poster.as_ref().filter(|_| !waiting.is_empty()).and_then(|p| relay::recipient(hub, p));
            notify_askers(hub, &c, &waiting, to);
            if c.status != "open"
                && let Some(p) = c.poster.clone()
            {
                let outcome = format!(
                    "The human marked A{id} ({}) {}{}.\n{}\n{}\n{}",
                    asked.title,
                    c.status,
                    resumed.map(|name| format!(" and resumed schedule {name}")).unwrap_or_default(),
                    asked.summary,
                    reason.unwrap_or_default(),
                    asked.note_to_self.unwrap_or_default()
                );
                let poster = p.label.clone();
                notify(hub, p, move |hub, to| {
                    let (card, shown) = closed_name(&c, to);
                    let waited = waited(hub, &card, &waiting, to).map(|text| format!("\n{text}")).unwrap_or_default();
                    if shown {
                        (card, format!("{outcome}{waited}"))
                    } else {
                        // An unnamed session that started the poster can't read its cards.
                        ("closed".into(), format!("The human closed an action card that {poster} posted. You can't read that card, so its details stay out of this message.{waited}"))
                    }
                });
            }
            if let Some(name) = result.context("Card marked done, but the schedule could not resume")? {
                v["resumed_schedule"] = json!(name);
            }
            Ok(v)
        }
        _ => bail!("unknown card type"),
    }
}
