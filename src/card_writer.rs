//! A card stays owned by its poster throughout writing. The persisted message source identifies
//! one attempt at one post, including across a restart or a replacement of the same PR card.
use crate::{
    agents::{self, Origin, Route},
    cards, guards,
    hub::Hub,
    model::{EventKind, SessionKind, now_ms},
    prs, questions, relay,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc, time::Duration};

const ANSWER_MS: i64 = 10 * 60_000;
const QUEUE_MS: i64 = 30 * 60_000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rewrite {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writing: Option<Job>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_as: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewritten: Option<Mark>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Mark {
    Written {
        by: String,
        at: i64,
    },
    Fallback {
        fallback: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        problems: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    writer: String,
    pub(crate) facts: Value,
    retry: Vec<String>,
    resumed: bool,
    since: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    return_text: Option<String>,
    /// An action card's steps as the human saw them before this job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) seen: Option<cards::Seen>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Kind {
    Question,
    Pr,
    Action,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    Card {
        kind: Kind,
        id: i64,
        post: u32,
        retry: bool,
        resumed: bool,
    },
}

pub fn setting(hub: &Hub) -> Result<String> {
    Ok(hub.store().load_runtime("card-writer")?.unwrap_or_else(|| "off".into()))
}

pub fn prepare(hub: &Hub, mut fields: Value) -> Result<Rewrite> {
    let writer = setting(hub)?;
    let mut rewrite = Rewrite::default();
    if writer != "off" {
        fields
            .as_object_mut()
            .context("card fields must be an object")?
            .remove("note_to_self");
        // The steps an option opens a card with are the poster's own. The writer never sees them.
        questions::drop_actions(&mut fields);
        rewrite.writing = Some(Job {
            writer,
            facts: fields,
            retry: vec![],
            resumed: false,
            since: now_ms(),
            return_text: None,
            seen: None,
        });
    }
    Ok(rewrite)
}

pub fn take_back(hub: &Hub, kind: Kind, id: i64, post: u32, rewrite: &Rewrite) -> Result<()> {
    if let Some(job) = &rewrite.writing {
        let source = Source::Card {
            kind,
            id,
            post,
            resumed: job.resumed,
            retry: !job.retry.is_empty(),
        };
        if let Some(msg) = hub.store().card_message(&source)? {
            crate::inject::take_back_message(hub, msg)?;
        }
    }
    Ok(())
}

pub fn post_note(label: &str) -> String {
    format!(
        "Posted as {label}. Card-writer is rewording it. It reaches the owner when written (at most 10 minutes after delivery)."
    )
}

enum Card {
    Question(questions::Question),
    Pr(prs::Pr),
    Action(cards::Card),
}

impl Card {
    fn load(hub: &Hub, kind: Kind, id: i64) -> Result<Self> {
        Ok(match kind {
            Kind::Question => Self::Question(hub.store().question(id)?.context("question removed")?),
            Kind::Pr => Self::Pr(hub.store().pr(id)?.context("PR card removed")?),
            Kind::Action => {
                let c = hub.store().card(id)?;
                anyhow::ensure!(c.poster.is_some(), "A{id} has no poster to write for");
                Self::Action(c)
            }
        })
    }

    fn rewrite(&self) -> &Rewrite {
        match self {
            Self::Question(q) => &q.rewrite,
            Self::Pr(p) => &p.rewrite,
            Self::Action(c) => &c.rewrite,
        }
    }

    fn job(&self) -> &Job {
        self.rewrite().writing.as_ref().expect("loaded writing card")
    }

    fn source(&self) -> Source {
        let (kind, id, post) = match self {
            Self::Question(q) => (Kind::Question, q.id, 1),
            Self::Pr(p) => (Kind::Pr, p.id, p.post),
            Self::Action(c) => (Kind::Action, c.id, c.post),
        };
        Source::Card {
            kind,
            id,
            post,
            retry: !self.job().retry.is_empty(),
            resumed: self.job().resumed,
        }
    }

    fn active(&self) -> bool {
        match self {
            Self::Question(q) => q.status == questions::Status::Writing,
            Self::Pr(p) => p.status == prs::Status::Writing,
            Self::Action(c) => c.status == "writing",
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Question(q) => format!("Q{}", q.id),
            Self::Pr(p) => format!("P{}", p.id),
            Self::Action(c) => format!("A{}", c.id),
        }
    }

    fn asker(&self) -> &relay::Who {
        match self {
            Self::Question(q) => &q.asker,
            Self::Pr(p) => &p.poster,
            Self::Action(c) => c.poster.as_ref().expect("checked on load"),
        }
    }
    fn route(&self) -> Route {
        let (origin, hop) = match self {
            Self::Question(q) => (q.origin, q.hop),
            Self::Pr(p) => (p.origin, p.hop),
            Self::Action(c) => c.prov.map_or((Origin::Human, 0), |p| (p.origin, p.hop)),
        };
        Route {
            origin,
            hop,
            reply_to: None,
        }
    }
    fn pack(&self) -> Value {
        let mut pack = self.job().facts.clone();
        pack["asker"] = json!(self.asker().label);
        let at = match self {
            Self::Question(q) => q.created_at,
            Self::Pr(p) => p.created_at,
            // A recurring card keeps the time it was first created.
            Self::Action(c) => c.updated_at,
        };
        pack["posted_at"] = json!(jiff::Timestamp::from_millisecond(at).unwrap().to_string());
        pack
    }
    fn tool(&self) -> &'static str {
        match self {
            Self::Question(_) => "mcp__muster__post_question",
            Self::Pr(_) => "mcp__muster__post_pr",
            Self::Action(_) => "mcp__muster__post_card",
        }
    }

    fn posted(&self) -> crate::blocked::Posted<'_> {
        use crate::blocked::Posted;
        match self {
            Self::Question(q) => Posted::question(q),
            Self::Pr(p) => Posted::pr(p),
            Self::Action(c) => Posted::card(c).expect("checked on load"),
        }
    }

    fn save(&self, hub: &Hub, outcome: Outcome, now: i64) -> Result<bool> {
        let changed = self.publish(hub, &outcome, now)?;
        if changed {
            match &outcome {
                Outcome::Return(text) => crate::blocked::card_bounced(hub, self.posted(), text, now),
                Outcome::Written(_) | Outcome::Fallback(..) => crate::blocked::card_landed(hub, self.posted()),
                Outcome::Retry(_) | Outcome::Resume => {}
            }
        }
        Ok(changed)
    }

    // Publish only the transition out of writing. A concurrent withdrawal or repost wins.
    fn publish(&self, hub: &Hub, outcome: &Outcome, now: i64) -> Result<bool> {
        let next_rewrite = |r: &mut Rewrite| {
            let job = r.writing.as_mut().unwrap();
            match outcome {
                Outcome::Retry(errors) => {
                    job.retry = errors.clone();
                    job.since = now;
                }
                Outcome::Resume => {
                    job.resumed = true;
                    job.since = now;
                }
                Outcome::Return(_) => job.return_text = None,
                Outcome::Fallback(reason, problems) => {
                    r.rewritten = Some(Mark::Fallback {
                        fallback: reason.clone(),
                        problems: problems.clone(),
                    });
                    r.writing = None;
                }
                Outcome::Written(_) => {
                    r.asked_as = Some(job.facts.clone());
                    r.rewritten = Some(Mark::Written {
                        by: job.writer.clone(),
                        at: now,
                    });
                    r.writing = None;
                }
            }
        };
        let reason = || match outcome {
            Outcome::Return(s) => Some(format!(
                "sent back by card-writer: {}",
                s.split(':').next().unwrap_or(s)
            )),
            _ => None,
        };
        match self {
            Self::Question(before) => {
                let (q, changed, rearmed) = hub.store().close_question(before.id, |q| {
                    if q.status != before.status || q.rewrite != before.rewrite {
                        return Ok(false);
                    }
                    if let Outcome::Written(Words::Question(c)) = outcome {
                        apply_question(q, c);
                    }
                    if let Some(reason) = reason() {
                        q.status = questions::Status::Withdrawn;
                        q.withdrawn = Some(questions::Withdrawn { at: now, reason });
                    }
                    next_rewrite(&mut q.rewrite);
                    if q.rewrite.writing.is_none() {
                        q.withdrawn = None;
                        q.status = questions::Status::Open
                    }
                    Ok(true)
                })?;
                if changed {
                    questions::publish(hub, &q);
                }
                rearmed.publish(hub);
                Ok(changed)
            }
            Self::Pr(before) => {
                let (p, changed) = hub.store().update_pr(before.id, |p| {
                    if p.status != before.status || p.post != before.post || p.rewrite != before.rewrite {
                        return Ok(false);
                    }
                    if let Outcome::Written(Words::Pr(c, captions)) = outcome {
                        apply_pr(p, c, captions);
                    }
                    if let Some(reason) = reason() {
                        p.status = prs::Status::Withdrawn;
                        p.withdrawn = Some(prs::Ended { at: now, reason });
                    }
                    next_rewrite(&mut p.rewrite);
                    if p.rewrite.writing.is_none() {
                        p.withdrawn = None;
                        p.status = prs::Status::Waiting
                    }
                    Ok(true)
                })?;
                if changed {
                    prs::publish(hub, &p);
                }
                Ok(changed)
            }
            Self::Action(before) => {
                let hold = cards::hold_alert(hub, now);
                let mut alert = false;
                let (c, changed, rearmed) = hub.store().update_card(before.id, |c| {
                    if c.status != before.status || c.post != before.post || c.rewrite != before.rewrite {
                        return Ok(false);
                    }
                    if let Outcome::Written(Words::Action(written)) = outcome {
                        c.take_words(written);
                    }
                    next_rewrite(&mut c.rewrite);
                    if let Some(reason) = reason() {
                        c.return_to_poster(reason);
                    } else if c.rewrite.writing.is_none() {
                        alert = c.finish_writing(now, hold);
                    }
                    Ok(true)
                })?;
                if changed && c.status != "writing" {
                    c.publish(hub);
                }
                rearmed.publish(hub);
                if alert {
                    c.alert(hub, now, "open");
                }
                Ok(changed)
            }
        }
    }
}

enum Words {
    Question(questions::Checked),
    Pr(prs::Checked, Vec<String>),
    Action(Box<cards::Fields>),
}
enum Outcome {
    Written(Words),
    Retry(Vec<String>),
    Resume,
    Return(String),
    Fallback(String, Vec<String>),
}

fn apply_question(q: &mut questions::Question, c: &questions::Checked) {
    q.product.clone_from(&c.product);
    q.area = c.area;
    q.question.clone_from(&c.question);
    q.context.clone_from(&c.context);
    q.example.clone_from(&c.example);
    // The writer owns wording. Keep each posted attachment with its original letter.
    for (original, written) in q.options.iter_mut().zip(&c.options) {
        original.text.clone_from(&written.text);
        original.why.clone_from(&written.why);
        original.costs.clone_from(&written.costs);
        original.needs_you.clone_from(&written.needs_you);
    }
    q.if_no_answer.clone_from(&c.if_no_answer);
    q.holding_up.clone_from(&c.holding_up);
    q.details.clone_from(&c.details);
    q.changes.clone_from(&c.changes);
    q.subject.clone_from(&c.subject);
    q.worked_example.clone_from(&c.worked_example);
    q.background.clone_from(&c.background);
    q.technical.clone_from(&c.technical);
    for (original, written) in q.pictures.iter_mut().zip(&c.pictures) {
        original.caption.clone_from(&written.caption);
    }
    q.links.clone_from(&c.links);
}

fn apply_pr(p: &mut prs::Pr, c: &prs::Checked, captions: &[String]) {
    p.title.clone_from(&c.title);
    p.summary.clone_from(&c.summary);
    p.who_notices.clone_from(&c.who_notices);
    p.tests.clone_from(&c.tests);
    p.undo.clone_from(&c.undo);
    p.after_merge.clone_from(&c.after_merge);
    p.details.clone_from(&c.details);
    p.comparison_rows.clone_from(&c.changes);
    p.subject.clone_from(&c.subject);
    p.worked_example.clone_from(&c.worked_example);
    p.costs.clone_from(&c.costs);
    p.technical.clone_from(&c.technical);
    for (pic, caption) in p.pictures.iter_mut().zip(captions) {
        pic.caption = caption.trim().into();
    }
}

fn merge_fields(base: &mut Value, changes: &Value) {
    if let (Some(base), Some(changes)) = (base.as_object_mut(), changes.as_object()) {
        for (key, val) in changes {
            merge_fields(base.entry(key).or_insert(Value::Null), val);
        }
    } else {
        *base = changes.clone();
    }
}

/// Each number as it is written, so $1.50 is no source for $150, nor 12:30 for 1230. Only the
/// commas between thousands go: 1,200 is 1200.
fn numbers(text: &str, out: &mut BTreeSet<String>) {
    let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
    let mut rest = text;
    while let Some(start) = rest.find(|c: char| c.is_ascii_digit()) {
        rest = &rest[start..];
        let mut n = String::new();
        loop {
            let (run, after) = rest.split_at(digits(rest));
            n.push_str(run);
            rest = after;
            match rest.chars().next() {
                Some(',') if digits(&rest[1..]) == 3 && digits(&n) == n.len() => {}
                Some(c @ ('.' | ':' | '/')) if digits(&rest[1..]) > 0 => n.push(c),
                _ => break,
            }
            rest = &rest[1..];
        }
        out.insert(n);
    }
}

fn number_words(text: &str, out: &mut BTreeSet<String>) {
    let lower = text.to_ascii_lowercase();
    // Whitespace can join "a dozen". Punctuation starts a new phrase.
    for phrase in lower.split(|c: char| !(c.is_alphanumeric() || c == '_' || c.is_whitespace())) {
        let mut after_a = false;
        for word in phrase.split_whitespace() {
            let n = match word {
                "zero" => "0",
                "one" => "1",
                "two" => "2",
                "three" => "3",
                "four" => "4",
                "five" => "5",
                "six" => "6",
                "seven" => "7",
                "eight" => "8",
                "nine" => "9",
                "ten" => "10",
                "eleven" => "11",
                "twelve" => "12",
                "thirteen" => "13",
                "fourteen" => "14",
                "fifteen" => "15",
                "sixteen" => "16",
                "seventeen" => "17",
                "eighteen" => "18",
                "nineteen" => "19",
                "twenty" => "20",
                "thirty" => "30",
                "forty" => "40",
                "fifty" => "50",
                "sixty" => "60",
                "seventy" => "70",
                "eighty" => "80",
                "ninety" => "90",
                "hundred" => "100",
                "dozen" if after_a => "12",
                _ => {
                    after_a = word == "a";
                    continue;
                }
            };
            out.insert(n.into());
            after_a = false;
        }
    }
}

fn collect(v: &Value, out: &mut BTreeSet<String>, include_words: bool) {
    match v {
        Value::String(s) => {
            numbers(s, out);
            if include_words {
                number_words(s, out);
            }
        }
        Value::Number(n) => numbers(&n.to_string(), out),
        Value::Array(a) => a.iter().for_each(|v| collect(v, out, include_words)),
        Value::Object(o) => o.values().for_each(|v| collect(v, out, include_words)),
        _ => {}
    }
}

fn starts_address(text: &str) -> bool {
    ["https://", "http://", "muster://"].iter()
        .any(|scheme| text.get(..scheme.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme)))
}

// A Markdown destination keeps its final punctuation. A bare address ends at surrounding
// punctuation, but keeps brackets it opened (for example a Wikipedia page name).
fn collect_text_links<'a>(text: &'a str, links: &mut BTreeSet<&'a str>) {
    let mut rest = text;
    while !rest.is_empty() {
        let markdown = rest.starts_with("](");
        if !markdown && !starts_address(rest) {
            rest = &rest[rest.chars().next().unwrap().len_utf8()..];
            continue;
        }
        let target = if markdown { &rest[2..] } else { rest };
        let mut brackets = Vec::new();
        let end = target.char_indices().find_map(|(i, c)| {
            let stop = match c {
                '(' => { brackets.push(')'); false }
                '[' if !markdown => { brackets.push(']'); false }
                '{' if !markdown => { brackets.push('}'); false }
                ')' => brackets.pop() != Some(c),
                ']' | '}' if !markdown => brackets.pop() != Some(c),
                ',' | ';' if !markdown => starts_address(&target[i + 1..]),
                _ => c.is_whitespace() || (!markdown && matches!(c, '<' | '>' | '"' | '`')),
            };
            stop.then_some(i)
        }).unwrap_or(target.len());
        if markdown && !target[end..].starts_with(')') {
            rest = target;
            continue;
        }
        let mut url = &target[..end];
        if !markdown {
            url = url.trim_end_matches(['.', ',', ';', ':', '!', '?', '\'']);
            let before = &text[..text.len() - rest.len()];
            for c in before.chars().rev().take_while(|c| "*_~".contains(*c)) {
                let Some(unwrapped) = url.strip_suffix(c) else { break };
                url = unwrapped;
            }
        }
        if !url.is_empty() { links.insert(url); }
        rest = &target[end + usize::from(markdown)..];
    }
}

fn collect_links<'a>(value: &'a Value, links: &mut BTreeSet<&'a str>) {
    match value {
        Value::String(s) => collect_text_links(s, links),
        Value::Array(items) => items.iter().for_each(|v| collect_links(v, links)),
        Value::Object(fields) => {
            for (key, value) in fields {
                if key == "url" && let Some(url) = value.as_str() {
                    links.insert(url);
                } else if key != "note_to_self" {
                    collect_links(value, links);
                }
            }
        }
        _ => {}
    }
}

fn guard_config(card: &Card, hub: &Hub) -> guards::Config {
    let cwd = hub
        .agents()
        .get(&card.job().writer)
        .map(|a| std::path::PathBuf::from(a.home_dir))
        .unwrap_or_else(|| std::path::PathBuf::from("/"));
    guards::load(&cwd)
}

fn checked(card: &Card, mut patch: Value, config: &guards::Config) -> Result<Words, Vec<String>> {
    let mut fields = card.job().facts.clone();
    let mut errors = vec![];
    let action = match card {
        Card::Action(c) => {
            crate::mcp::tools::clean_card_input(&mut patch);
            Some((c.view(), card.pack()))
        }
        _ => None,
    };
    let Some(obj) = patch.as_object() else {
        return Err(vec!["CARD requires a JSON object".into()]);
    };
    for (key, value) in obj {
        match key.as_str() {
            k if let Some((stored, pack)) = &action && !cards::WRITABLE.contains(&k) => {
                if k == "note_to_self" || (value != &stored[k] && value != &pack[k]) {
                    errors.push(format!("{k} is fixed by the post"));
                }
            }
            // The reply's steps can come in another order, so each has just the copy and links it
            // brings. One of the posted steps' own could land on the wrong step.
            "steps" if action.is_some() => fields[key] = value.clone(),
            "links" if action.is_some() => {
                // Links can move into steps, or here from the details. A new label alone keeps
                // the address posted in its place.
                let mut links = value.clone();
                for (i, link) in links.as_array_mut().into_iter().flatten().enumerate() {
                    if let Some(link) = link.as_object_mut() {
                        link.entry("url").or_insert_with(|| fields[key][i]["url"].clone());
                    }
                }
                fields[key] = links;
            }
            "primary_action" if action.is_some() => {
                let Some(new) = value.as_object().filter(|_| fields[key].is_object()) else {
                    if value != &fields[key] {
                        errors.push("only the label of the posted primary_action can change".into());
                    }
                    continue;
                };
                for (k, v) in new {
                    if k == "label" {
                        fields[key][k] = v.clone();
                    } else if v != &fields[key][k] {
                        errors.push(format!("primary_action's {k} is fixed by the post"));
                    }
                }
            }
            "note_to_self" | "asker" | "origin" | "hop" | "kind" | "repo" | "number" | "head_sha" | "poster" => {
                let original = match (key.as_str(), card) {
                    ("asker" | "poster", _) => json!(card.asker().label),
                    ("hop", Card::Question(q)) => json!(q.hop),
                    ("hop", Card::Pr(p)) => json!(p.hop),
                    ("origin", _) => json!(card.route().origin),
                    ("kind", Card::Question(q)) => json!(q.kind),
                    _ => fields[key].clone(),
                };
                if value != &original || key == "note_to_self" {
                    errors.push(format!("{key} is fixed by the post"));
                }
            }
            "pick" => {
                let letters = |v: &Value| -> Option<BTreeSet<String>> {
                    let values = match v {
                        Value::String(l) => vec![l.as_str()],
                        Value::Array(a) => a.iter().map(Value::as_str).collect::<Option<_>>()?,
                        Value::Null => vec![],
                        _ => return None,
                    };
                    Some(values.into_iter().map(|l| l.trim().to_ascii_lowercase()).collect())
                };
                if letters(value) != letters(&fields[key]) {
                    errors.push("pick letters must stay the same".into());
                }
            }
            "pictures"
                if value
                    .as_array()
                    .is_some_and(|a| a.iter().any(|p| p.get("index").is_some())) =>
            {
                let mut seen = BTreeSet::new();
                for pic in value.as_array().unwrap() {
                    let Some(i) = pic["index"].as_u64().and_then(|i| usize::try_from(i).ok()) else {
                        errors.push("give each caption its zero-based picture index".into());
                        continue;
                    };
                    let Some(original) = fields["pictures"].get_mut(i) else {
                        errors.push(format!("no picture at index {i}"));
                        continue;
                    };
                    if !seen.insert(i) {
                        errors.push(format!("repeated picture index {i}"));
                        continue;
                    }
                    for (k, v) in pic.as_object().unwrap() {
                        if k == "caption" {
                            original[k] = v.clone();
                        } else if k != "index" && original[k] != *v {
                            errors.push(format!("picture {i}: only its caption can change"));
                        }
                    }
                }
            }
            "videos" if matches!(card, Card::Question(_)) => {
                // Top-level enrichment lives outside the writer's facts.
                errors.push("videos are fixed by the post".into());
            }
            "options" | "pictures" => {
                let len = fields[key].as_array().map_or(0, Vec::len);
                let Some(items) = value.as_array().filter(|a| a.len() == len) else {
                    errors.push(format!("keep the same number and order of {key}"));
                    continue;
                };
                for (i, item) in items.iter().enumerate() {
                    let Some(obj) = item.as_object() else {
                        errors.push(format!("{key}[{i}] must be an object"));
                        continue;
                    };
                    for (k, v) in obj {
                        if key == "options" && questions::ACTION_FIELDS.contains(&k.as_str()) {
                            errors.push(format!("option {i}: {k} is fixed by the post"));
                        } else if key == "options" && matches!(k.as_str(), "pictures" | "video") {
                            if v != &fields[key][i][k] {
                                errors.push(format!("option {i}: media is fixed by the post"));
                            }
                        } else if key == "pictures" && k != "caption" {
                            if v != &fields[key][i][k] {
                                errors.push(format!("picture {i}: only its caption can change"));
                            }
                        } else if key == "options" && k == "letter" {
                            if v.as_str() != questions::LETTERS.get(i).copied() {
                                errors.push("option order must stay the same".into());
                            }
                        } else {
                            if key == "options"
                                && k == "text"
                                && card.job().facts["options"]
                                    .as_array()
                                    .is_some_and(|a| a.iter().enumerate().any(|(j, o)| j != i && o["text"] == *v))
                            {
                                errors.push("option order must stay the same".into());
                            }
                            merge_fields(&mut fields[key][i][k], v);
                        }
                    }
                }
            }
            "links" => {
                let Some(new) = value.as_array() else {
                    errors.push("links must be a list".into());
                    continue;
                };
                let old = fields[key].as_array().map(Vec::as_slice).unwrap_or_default();
                if old.len() != new.len()
                    || new
                        .iter()
                        .zip(old)
                        .any(|(n, o)| n.get("url").is_some_and(|u| u != &o["url"]))
                {
                    errors.push("link destinations must stay the same".into());
                    continue;
                }
                for (i, link) in new.iter().enumerate() {
                    merge_fields(&mut fields[key][i], link);
                }
            }
            _ => merge_fields(&mut fields[key], value),
        }
    }
    if let Card::Question(q) = card {
        fields["note_to_self"] = json!(q.note_to_self);
    }
    let parse_err = |e: serde_json::Error| vec![e.to_string()];
    let result = match card {
        Card::Question(_) => serde_json::from_value(fields.clone())
            .map_err(parse_err)
            .and_then(|q| questions::check_fields(q, true))
            .map(Words::Question),
        Card::Pr(_) => serde_json::from_value(fields.clone())
            .map_err(parse_err)
            .and_then(|p| prs::check_fields(p, true))
            .map(|p| {
                Words::Pr(
                    p,
                    fields["pictures"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|v| prs::clean(v["caption"].as_str().unwrap_or("")))
                        .collect(),
                )
            }),
        Card::Action(c) => c.fields.written(&fields).map(|w| Words::Action(Box::new(w))),
    };
    let words = match result {
        Ok(words) => words,
        Err(mut problems) => {
            errors.append(&mut problems);
            return Err(errors);
        }
    };
    // The guards read a post as its poster would send it, with what the writer doesn't get.
    let mut guarded = None;
    // Use exactly the cleaned fields the card will display, mapped back to the MCP input shape.
    let canonical = match (card, &words) {
        (Card::Action(c), Words::Action(w)) => {
            let mut written = c.fields.clone();
            written.reword(w);
            guarded = Some(written.input());
            fields = written.facts();
            fields.clone()
        }
        (Card::Question(q), Words::Question(c)) => {
            let mut q = q.clone();
            apply_question(&mut q, c);
            let mut v = json!(q);
            for o in v["options"].as_array_mut().into_iter().flatten() {
                o.as_object_mut().unwrap().remove("letter");
            }
            v
        }
        (Card::Pr(p), Words::Pr(c, captions)) => {
            let mut p = p.clone();
            apply_pr(&mut p, c, captions);
            let mut v = json!(p);
            v["changes"] = json!(p.comparison_rows);
            for pic in v["pictures"].as_array_mut().into_iter().flatten() {
                let obj = pic.as_object_mut().unwrap();
                obj.remove("file");
                obj.remove("too_tall");
            }
            v
        }
        _ => unreachable!(),
    };
    for (key, value) in fields.as_object_mut().unwrap() {
        *value = canonical[key].clone();
    }
    if matches!(card, Card::Question(_)) {
        guarded = Some(fields.clone());
        questions::drop_actions(&mut fields);
    }
    let pack = card.pack();
    let mut supplied = BTreeSet::new();
    collect_links(&pack, &mut supplied);
    let mut written = BTreeSet::new();
    collect_links(&fields, &mut written);
    for url in written.difference(&supplied) {
        errors.push(format!("link {url} is missing from the fact pack"));
    }
    let worded: &[&str] = if action.is_some() { &cards::WRITABLE } else { &NUMBERED };
    for n in missing_numbers(&pack, &fields, worded) {
        errors.push(format!("number {n} is missing from the fact pack"));
    }
    errors.extend(guards::card_problems(config, card.tool(), guarded.as_ref().unwrap_or(&fields)));
    if errors.is_empty() { Ok(words) } else { Err(errors) }
}

/// The question and PR fields whose numbers must come from the facts.
const NUMBERED: [&str; 11] = [
    "title",
    "question",
    "context",
    "example",
    "options",
    "summary",
    "who_notices",
    "changes",
    "worked_example",
    "subject",
    "costs",
];

fn missing_numbers(pack: &Value, fields: &Value, keys: &[&str]) -> Vec<String> {
    let mut facts = BTreeSet::from([String::from("0")]);
    collect(pack, &mut facts, true);
    for key in ["options", "pictures", "steps", "copy_blocks"] {
        if let Some(items) = pack[key].as_array() {
            facts.insert(items.len().to_string());
        }
    }
    let mut written = BTreeSet::new();
    for k in keys {
        collect(&fields[*k], &mut written, false);
    }
    written.difference(&facts).cloned().collect()
}

pub fn receipt(hub: &Hub, source: &Source, msg: i64, at: i64) -> Result<String> {
    let Source::Card { kind, id, .. } = source;
    let card = Card::load(hub, *kind, *id)?;
    let label = card.label();
    let overdue = hub
        .store()
        .agent_message_delivered_at(msg)?
        .is_some_and(|t| at >= t + ANSWER_MS);
    if !card.active() || card.source() != *source || overdue {
        let note = format!("Late card-writer reply for {label} kept in the message log");
        hub.log_event(None, None, EventKind::System, json!({"text":note}));
        Ok(note)
    } else {
        Ok(format!("Muster received the reply for {label}"))
    }
}

fn reset_due(hub: &Hub, agent: &agents::Agent) -> Result<bool> {
    let Some(sid) = agent.session_id else { return Ok(false) };
    Ok(agent.resume_id.is_some() && (hub.store().card_jobs(agent.id)? >= 10
        || hub.agents().context_size(agent, hub.session_run(sid)).unwrap_or(0) > 60_000))
}

/// The threshold can change while a card waits behind another turn. Leave an untyped job
/// in the queue until the card worker can take it back and dispatch into the new conversation.
pub(crate) fn waits_for_reset(hub: &Hub, sid: crate::model::SessionId, source: agents::Source) -> Result<bool> {
    let agents::Source::Chain(agents::Prov { msg_id: Some(msg), .. }) = source else { return Ok(false) };
    let Some(agent) = hub.agents().by_session(sid) else { return Ok(false) };
    Ok(agent.resume_id.is_some() && hub.store().card_source(msg)?.is_some()
        && hub.store().agent_message_delivered_at(msg)?.is_none() && reset_due(hub, &agent)?)
}

/// False while another turn or pending input holds the old conversation.
pub(crate) async fn reset_if_due(hub: &Arc<Hub>, agent: &agents::Agent, held: &agents::StartHeld<'_>) -> Result<bool> {
    if !reset_due(hub, agent)? { return Ok(true) }
    let sid = agent.session_id.expect("reset requires a saved session");
    let conv = agent.resume_id.as_ref().expect("reset requires a conversation");
    if !crate::inject::queue_idle(hub, sid)
        || hub.store().quiet_count_agent(agent.id, crate::quiet::after(now_ms()))? != 0
    {
        return Ok(false);
    }
    if agent.asleep_at.is_none() && hub.live_session_ids().contains(&sid) {
        match crate::sleep::sleep_held(hub, &agent.name, crate::sleep::Why::Card, held).await {
            Ok(_) => (),
            Err(e) if e.is::<crate::sleep::NotNow>() => return Ok(false),
            Err(e) => return Err(e),
        }
    }
    let (_, rest) = crate::sleep::facts(hub, agent);
    if rest.deliveries > 0 || rest.waking || !rest.queue_idle {
        return Ok(false);
    }
    let fence = hub.fence_stopped_run(sid);
    match hub.agents().forget_conversation(hub.store(), agent.id, conv) {
        Ok(Some(a)) => {
            hub.forget_run_conversation(sid)?;
            agents::publish(hub, &a);
        }
        result => {
            hub.unfence_conversation(sid, fence);
            result?;
            return Ok(false);
        }
    }
    Ok(true)
}

fn available(hub: &Hub, writer: &str, now: i64) -> Result<agents::Agent> {
    let agent = hub
        .agents()
        .get(writer)
        .with_context(|| format!("{} could not be reached", writer))?;
    if crate::agy_switch::check_agent(hub, &agent).is_err() {
        anyhow::bail!("Antigravity messages are off")
    }
    if agent.kind == SessionKind::Antigravity {
        let reports: crate::antigravity_usage::Stored = hub
            .store()
            .load_runtime(crate::antigravity_usage::STATE_KEY)?
            .unwrap_or_default();
        if reports.buckets.iter().any(|(name, b)| {
            name.starts_with("gemini-")
                && b.used_percentage >= 100.0
                && b.resets_at
                    .map_or(now - b.observed_at < 120_000, |reset| reset > now / 1000)
        }) {
            anyhow::bail!("Gemini is out of quota");
        }
    }
    Ok(agent)
}

const ACTION_RULES: &str = "Write steps the owner can follow from top to bottom: one short action each, with \
what it pastes in the step's copy [{label, text, hint?, mono?}] and what it opens in the step's links [{label, url}]. \
Move addresses and text to copy out of details into the step that needs them. You can reorder, split or join steps. \
Your steps replace the posted ones, so repeat the copy and links each one keeps. \
Take every address and number from the facts. Keep pictures in order.";

async fn send(hub: &Arc<Hub>, card: &Card, now: i64) -> Result<()> {
    let job = card.job();
    let posted = card.route();
    let route = Route { hop: posted.hop.min(crate::mcp::guard::max_agent_hops(posted.origin)), ..posted };
    anyhow::ensure!(route.origin != Origin::Webhook, "posted from a webhook turn");
    let agent = available(hub, &job.writer, now)?;
    let count = hub
        .store()
        .daily_cap_usage_for(agent.id, now - crate::mcp::guard::AGENT_CAP_WINDOW_MS, None)?;
    crate::mcp::guard::check_agent_delivery(&agent.name, &agent.accepts_origins, route.origin, route.hop, count, None)
        .map_err(anyhow::Error::msg)?;
    let (kind, order) = match card {
        Card::Question(_) => ("question", "Keep options and pictures in order."),
        Card::Pr(_) => ("PR", "Keep options and pictures in order."),
        Card::Action(_) => ("action", ACTION_RULES),
    };
    let mut text = format!(
        "write {kind} card {}\n{}\nReply with CARD on its own line and one JSON object of written fields, optionally followed by CHECK:. {order} Or reply MISSING:, SPLIT: or NOT A CARD: with the reason.",
        card.label(),
        card.pack()
    );
    if let Card::Question(q) = card {
        if q.options.iter().any(|o| !o.pictures.is_empty() || o.video.is_some()) {
            text.push_str("\nLeave media out of the reply. Stored pictures are listed top-level first, then in option order.");
        }
    }
    if !job.retry.is_empty() {
        text.push_str(&format!("\nCorrect these problems:\n- {}", job.retry.join("\n- ")));
    }
    let images: Vec<_> = match card {
        Card::Question(q) => q.all_pictures()
            .enumerate()
            .map(|(i, p)| Some(hub.store().question_dir(q.id).join(questions::picture_file(i, p))))
            .collect(),
        Card::Pr(p) => p
            .pictures
            .iter()
            .map(|pic| (!pic.file.is_empty()).then(|| hub.store().pr_dir(p.id).join(&pic.file)))
            .collect(),
        Card::Action(c) => c.picture_files(hub).into_iter().map(Some).collect(),
    };
    if !images.is_empty() {
        text.push_str(&format!(
            "\nStored pictures in the same order (use these copies to view them): {}",
            json!(images)
        ));
    }
    let held = hub.agents().start_lock.lock().await;
    let current = hub.agents().by_id(agent.id).context("card-writer was removed")?;
    // A withdrawal or repost may have won while the agent was starting another job.
    let Source::Card { kind, id, .. } = card.source();
    let current_card = Card::load(hub, kind, id)?;
    if !current_card.active() || current_card.source() != card.source() {
        return Ok(());
    }
    crate::mcp::guard::check_agent_delivery(&current.name, &current.accepts_origins, route.origin, route.hop, count, None)
        .map_err(anyhow::Error::msg)?;
    if !reset_if_due(hub, &current, &held).await? {
        // The writing card is its durable queue entry until the writer comes to rest.
        return Ok(());
    }
    let out = agents::Outgoing {
        agent: agent.name,
        agent_id: Some(agent.id),
        text,
        from: "muster".into(),
        from_session: None,
        route,
    };
    let result = agents::deliver_inner(hub, out, Some(&held), None, Some(&card.source())).await;
    if result.as_ref().is_err_and(|e| e.is::<crate::inject::DeliveryPending>()) {
        return Ok(());
    }
    let delivery = result?;
    let current = Card::load(hub, kind, id)?;
    if !current.active() || current.source() != card.source() {
        crate::inject::take_back_message(hub, delivery.msg_id)?;
    }
    Ok(())
}

async fn send_return(hub: &Arc<Hub>, card: &Card, answer: &str) -> Result<()> {
    let label = card.label();
    let text = format!("Card-writer sent {label} back: {answer}");
    let prefix = format!("[muster card {label} returned ");
    let header = |from: &str, origin: Origin, hop: u32| format!("{prefix}from {from} origin={} hop={hop}]", origin.as_str());
    let posted = card.route();
    // Posting advanced the asker's chain once. This notice returns to the turn that posted it.
    let route = Route { hop: posted.hop.saturating_sub(1), ..posted };
    // A request for missing facts belongs to its author, even if its parent is still running.
    let recipient = relay::Who {
        parent_id: None,
        ..card.asker().clone()
    };
    let letter = relay::Letter {
        id: None,
        poster: &recipient,
        recorder: None,
        from: "muster".into(),
        from_session: None,
        prov: None,
        text: &|_| text.clone(),
        prefix: prefix.clone(),
        envelope: &|_, from, origin, hop| header(from, origin, hop),
        fresh: None,
    };
    // No receipt for this notice: look for its message or prompt from when this writing job began.
    let unsent = relay::Delivery { at: None, ..relay::outcome(relay::DeliveryStatus::Pending, String::new()) };
    if let Some(previous) = relay::found_after_restart(hub, &letter, &unsent, card.job().since)? {
        anyhow::ensure!(previous.status == relay::DeliveryStatus::Delivered, "{}", previous.note.unwrap_or_default());
        return Ok(());
    }
    let live = hub.live_session_ids().into_iter().collect();
    match relay::target(hub, &recipient, None, &live) {
        relay::Target::Agent(agent, _) => {
            if crate::spend::applies(hub, &agent, route.origin) {
                hub.spend.ensure_fresh(hub).await;
            }
            agents::precheck_route(hub, &agent, &text, "muster", None, route)?;
            agents::deliver(hub, agents::Outgoing {
                agent: agent.name, agent_id: Some(agent.id), text: text.clone(),
                from: "muster".into(), from_session: None, route,
            }).await?;
        }
        relay::Target::Session(s, _) => {
            anyhow::ensure!(s.kind != SessionKind::Shell, "asking session is a shell");
            crate::mcp::guard::check_session_route(s.kind, route.origin, route.hop, hub.store().hop_sender(route).as_deref()).map_err(anyhow::Error::msg)?;
            let header = header("muster", route.origin, route.hop);
            crate::inject::send(hub, s.id, format!("{header}\n{text}"), crate::inject::SendMode::Queue,
                "muster".into(), agents::Source::Chain(route.prov(None))).await?;
        }
        relay::Target::Gone(why) | relay::Target::NotNeeded(why) => anyhow::bail!(why),
    }
    Ok(())
}

/// The message row already holds the writer's return across a restart. Keep the card in
/// writing until the asker has the note, or publish the original if the note cannot be sent.
async fn return_to_asker(hub: &Arc<Hub>, card: Card, text: String, now: i64, config: Option<guards::Config>) -> Result<()> {
    match send_return(hub, &card, &text).await {
        Ok(()) => { card.save(hub, Outcome::Return(text), now)?; }
        Err(e) if e.is::<crate::inject::DeliveryPending>() || hub.is_shutting_down() => {}
        Err(e) => {
            hub.log_event(None, None, EventKind::System, json!({"text":format!("{} return to asker failed: {e:#}", card.label())}));
            publish_fallback(hub, card, "card-writer sent it back, and the note couldn't reach the asker".into(), now, config).await?;
        }
    }
    Ok(())
}

fn reply_outcome(card: &Card, text: &str, config: &guards::Config) -> Outcome {
    let text = text.trim();
    let parsed = (|| {
        let (first, body) = text.split_once('\n').context("expected CARD then a JSON object")?;
        anyhow::ensure!(first.trim() == "CARD", "expected CARD, MISSING:, SPLIT: or NOT A CARD:");
        let mut json = serde_json::Deserializer::from_str(body).into_iter::<Value>();
        let patch = json.next().context("missing written fields")??;
        let tail = body[json.byte_offset()..].trim();
        anyhow::ensure!(
            tail.is_empty() || tail.starts_with("CHECK:"),
            "unexpected text after the written fields"
        );
        Ok(patch)
    })();
    match parsed
        .map_err(|e: anyhow::Error| vec![e.to_string()])
        .and_then(|patch| checked(card, patch, config))
    {
        Ok(w) => Outcome::Written(w),
        Err(errors) if card.job().retry.is_empty() => Outcome::Retry(errors),
        Err(errors) => Outcome::Fallback(
            format!("card-writer failed the checks twice: {}", errors.join(", ")),
            vec![],
        ),
    }
}

fn fallback(card: &Card, reason: String, config: &guards::Config) -> Outcome {
    let mut original = card.job().facts.clone();
    match card {
        Card::Question(q) => {
            original["note_to_self"] = json!(q.note_to_self);
            questions::restore_actions(&mut original, &q.options);
        }
        Card::Pr(_) => {}
        Card::Action(c) => original = c.fields.input(),
    }
    Outcome::Fallback(reason, guards::card_problems(config, card.tool(), &original))
}

// 'now' is the test clock. Once published, a card can leave this loop only through a new post.
async fn advance(hub: &Arc<Hub>, card: Card, now: i64, config: Option<guards::Config>) -> Result<()> {
    if !card.active() {
        // Older backends marked these withdrawn before attempting delivery.
        if let Some(text) = card.rewrite().writing.as_ref().and_then(|j| j.return_text.clone()) {
            return return_to_asker(hub, card, text, now, config).await;
        }
        return Ok(());
    }
    let job = card.job();
    let msg = hub.store().card_message(&card.source())?;
    let m = msg.map(|id| hub.store().agent_message(id)).transpose()?.flatten();
    let at = msg
        .map(|id| hub.store().agent_message_delivered_at(id))
        .transpose()?
        .flatten();
    let answer = m.as_ref().and_then(|m| m.answer.as_ref());
    if answer.is_some_and(|a| a.status != crate::agent_reply::AnswerStatus::Returned) {
        return Ok(());
    }
    let reason = if at.is_some_and(|t| t >= job.since + QUEUE_MS) {
        "card waited 30 minutes in card-writer's queue".into()
    } else if let Some(a) = answer
        && at.is_some_and(|t| a.at < t + ANSWER_MS)
    {
        let text = a.text.trim().to_owned();
        if ["MISSING:", "SPLIT:", "NOT A CARD:"].iter().any(|prefix| text.starts_with(prefix)) {
            return return_to_asker(hub, card, text, now, config).await;
        }
        let config = config.unwrap_or_else(|| guard_config(&card, hub));
        let (card, outcome) = tokio::task::spawn_blocking(move || {
            let outcome = match reply_outcome(&card, &text, &config) {
                Outcome::Fallback(reason, _) => fallback(&card, reason, &config),
                other => other,
            };
            (card, outcome)
        })
        .await?;
        card.save(hub, outcome, now)?;
        hub.card_work.notify_one();
        return Ok(());
    } else if let Some(why) = m.as_ref().and_then(|m| m.refused.clone()) {
        why
    } else if at.is_some_and(|t| now >= t + ANSWER_MS) {
        "card-writer didn't answer in 10 minutes".into()
    } else if at.is_none() && now >= job.since + QUEUE_MS {
        if let Some(id) = msg {
            crate::inject::take_back_message(hub, id)?;
        }
        "card waited 30 minutes in card-writer's queue".into()
    } else if msg.is_some()
        && let Err(e) = available(hub, &job.writer, now)
    {
        if let Some(id) = msg {
            crate::inject::take_back_message(hub, id)?;
        }
        e.to_string()
    } else if let Some(msg) = msg
        && at.is_none()
        && let Some(agent) = hub.agents().get(&job.writer)
        && reset_due(hub, &agent)?
        && crate::inject::take_back_message(hub, msg)?
    {
        // The threshold was crossed after enqueue. The card keeps its original queue deadline.
        hub.store().delete_agent_message(msg)?;
        hub.card_work.notify_one();
        return Ok(());
    } else if msg.is_none() {
        match send(hub, &card, now).await {
            Ok(()) => return Ok(()),
            Err(_) if hub.is_shutting_down() => return Ok(()),
            Err(e) => format!("{e:#}"),
        }
    } else {
        return Ok(());
    };
    publish_fallback(hub, card, reason, now, config).await
}

async fn publish_fallback(hub: &Hub, card: Card, reason: String, now: i64, config: Option<guards::Config>) -> Result<()> {
    let config = config.unwrap_or_else(|| guard_config(&card, hub));
    let (card, outcome) = tokio::task::spawn_blocking(move || {
        let outcome = fallback(&card, reason, &config);
        (card, outcome)
    })
    .await?;
    card.save(hub, outcome, now)?;
    Ok(())
}

fn resume_one(hub: &Hub, card: &Card, now: i64) -> Result<()> {
    if !card.active() || card.job().resumed {
        return Ok(());
    }
    let Some(id) = hub.store().card_message(&card.source())? else {
        return Ok(());
    };
    if hub
        .store()
        .agent_message(id)?
        .is_some_and(|m| m.answer.is_some() || m.refused.is_some())
    {
        return Ok(());
    }
    let taken = crate::inject::take_back_message(hub, id)?;
    // A partly typed prompt may still be in the terminal. Its restored queue entry completes
    // that delivery once. An already delivered job gets one new attempt and a new deadline.
    if !taken && crate::inject::holds_message(hub, id) {
        return Ok(());
    }
    card.save(hub, Outcome::Resume, now)?;
    Ok(())
}

pub fn resume(hub: &Hub) -> Result<()> {
    for (kind, id) in hub.store().writing_cards()? {
        resume_one(hub, &Card::load(hub, kind, id)?, now_ms())?;
    }
    Ok(())
}

pub fn start(hub: &Arc<Hub>) {
    use futures::{StreamExt, stream::FuturesUnordered};
    let hub = hub.clone();
    tokio::spawn(async move {
        let mut running = FuturesUnordered::new();
        let mut busy = BTreeSet::new();
        loop {
            if hub.is_shutting_down() {
                return;
            }
            let cards = hub.store().writing_cards().unwrap_or_else(|e| {
                tracing::warn!("reading writing cards: {e:#}");
                vec![]
            });
            let waiting = !cards.is_empty();
            // Poll new jobs in post order. A slow guard on one card leaves the other cards'
            // send, reply and expiration checks free to run. Each card has one transition in flight.
            for key @ (kind, id) in cards {
                if !busy.insert(key) {
                    continue;
                }
                let hub = &hub;
                running.push(async move {
                    let result = match Card::load(hub, kind, id) {
                        Ok(card) => advance(hub, card, now_ms(), None).await,
                        Err(e) => Err(e),
                    };
                    if let Err(e) = result {
                        tracing::warn!(id, "card writer: {e:#}");
                    }
                    key
                });
            }
            loop {
                tokio::select! {
                    Some(key) = running.next(), if !running.is_empty() => { busy.remove(&key); }
                    _ = hub.card_work.notified() => break,
                    _ = tokio::time::sleep(Duration::from_secs(1)), if waiting || !running.is_empty() => break,
                }
            }
        }
    });
}

#[cfg(test)]
pub(crate) async fn step(hub: &Arc<Hub>, kind: Kind, id: i64, now: i64, resume: bool, guards: guards::Config) {
    if resume {
        resume_one(hub, &Card::load(hub, kind, id).unwrap(), now).unwrap();
    }
    advance(hub, Card::load(hub, kind, id).unwrap(), now, Some(guards))
        .await
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn missing(pack: Value, summary: &str) -> Vec<String> {
        missing_numbers(&pack, &json!({ "summary": summary }), &NUMBERED)
    }

    /// A PR card in writing, as `prs::post` stores it with these extra `post_pr` arguments.
    fn pr_in_writing(extra: Value) -> Card {
        let mut facts = json!({"repo": "bakery/notebook", "number": 12, "head_sha": "a".repeat(40),
            "summary": "The bakery adds rye to the order form.", "who_notices": "Households placing a bread order.",
            "tests": "Placed 3 rye orders in the mock.", "undo": "Revert the commit.", "after_merge": "Reload the order form."});
        merge_fields(&mut facts, &extra);
        let mut card = facts.clone();
        merge_fields(&mut card, &json!({"status": "writing", "created_at": 1, "updated_at": 1, "post": 1, "origin": "human", "hop": 0,
            "poster": {"label": "planner", "session_id": 2, "kind": "claude"},
            "writing": {"writer": "card-writer", "facts": facts, "retry": [], "resumed": false, "since": 1}}));
        Card::Pr(serde_json::from_value(card).unwrap())
    }

    /// The title the card would show after this reply, or why the reply is refused.
    fn titled(card: &Card, patch: Value) -> Result<Option<String>, Vec<String>> {
        let Card::Pr(before) = card else { unreachable!() };
        let Words::Pr(c, captions) = checked(card, patch, &guards::Config::default())? else { unreachable!() };
        let mut p = before.clone();
        apply_pr(&mut p, &c, &captions);
        Ok(p.title)
    }

    #[test]
    fn a_pr_title_can_be_kept_rewritten_or_added() {
        let posted = pr_in_writing(json!({"title": "Add rye to the order form"}));
        let none = pr_in_writing(json!({}));
        let summary = json!({"summary": "Families can now order rye bread online."});
        assert_eq!(titled(&posted, summary.clone()).unwrap().as_deref(), Some("Add rye to the order form"));
        assert_eq!(titled(&none, summary).unwrap(), None);
        for card in [&posted, &none] {
            let written = titled(card, json!({"title": " Order rye bread online "})).unwrap();
            assert_eq!(written.as_deref(), Some("Order rye bread online"));
        }
    }

    #[test]
    fn a_pr_title_is_checked_like_the_posters_and_against_the_facts() {
        let card = pr_in_writing(json!({"title": "Add rye to the order form"}));
        // The facts have the 3 from the tests and the pull request's own number.
        assert!(titled(&card, json!({"title": "Rye passed 3 orders (#12)"})).is_ok());
        for (title, why) in [("Rye in 45 seconds", "number 45 is missing from the fact pack"),
            ("Order rye at https://bakery.example/rye", "link https://bakery.example/rye is missing from the fact pack"),
            ("Order rye\nonline", "title must be one line"), ("", "title is missing"), (&"x".repeat(161), "title is too long")]
        {
            let e = titled(&card, json!({"title": title})).unwrap_err();
            assert!(e.len() == 1 && e[0].contains(why), "{title:?}: {e:?}");
        }
    }

    #[test]
    fn four_rules_can_be_written_as_digits() {
        assert!(missing(json!({"context": "Four rules"}), "4 rules").is_empty());
    }

    #[test]
    fn two_weeks_can_be_written_as_digits() {
        assert!(missing(json!({"options": [{"text": "two weeks"}]}), "2 weeks").is_empty());
    }

    #[test]
    fn day_range_supplies_both_endpoints() {
        let pack = json!({"context": "12-16 days"});
        assert!(missing(pack.clone(), "12 to 16 days").is_empty());
        assert_eq!(missing(pack, "1216 days"), ["1216"]);
    }

    #[test]
    fn time_range_supplies_both_times() {
        let pack = json!({"context": "03:00-04:30"});
        assert!(missing(pack.clone(), "03:00 to 04:30").is_empty());
        assert_eq!(missing(pack, "03:30"), ["03:30"]);
    }

    #[test]
    fn a_number_keeps_its_point_colon_and_slash() {
        let pack = json!({"costs": "$1.50 at 12:30 on 3/14, then $10,000.25 for rooms 1,2"});
        assert!(missing(pack.clone(), "$1.50, 12:30, 3/14, $10000.25, room 2").is_empty());
        for invented in ["150", "1230", "314", "1.5025", "1000025", "12"] {
            assert_eq!(missing(pack.clone(), &format!("${invented}")), [invented]);
        }
        assert_eq!(missing(json!({"costs": "$150"}), "$1.50"), ["1.50"]);
        // Thousands read the same with and without their commas.
        for (posted, written) in [("1,200", "1200"), ("1200", "1,200"), ("1,200,000", "1200000")] {
            assert!(missing(json!({"costs": posted}), written).is_empty(), "{written}");
        }
        assert_eq!(missing(json!({"costs": "1,50"}), "150"), ["150"]);
    }

    #[test]
    fn zero_cost_is_always_allowed() {
        assert!(missing(json!({"costs": "$0.31"}), "$0").is_empty());
    }

    #[test]
    fn picture_count_supports_screenshot_total() {
        let pictures = vec![json!({"caption": "Preview"}); 6];
        assert!(missing(json!({"pictures": pictures}), "6 screenshots").is_empty());
    }

    #[test]
    fn invented_number_is_rejected() {
        assert_eq!(missing(json!({"context": "Rows"}), "42 rows"), ["42"]);
    }

    #[test]
    fn seventy_rows_does_not_support_seventeen() {
        let pack = json!({"context": "seventy rows"});
        assert!(missing(pack.clone(), "70 rows").is_empty());
        assert_eq!(missing(pack, "17 rows"), ["17"]);
    }

    #[test]
    fn only_option_and_picture_counts_are_facts() {
        let pack = json!({"options": [{"text": "Yes"}, {"text": "No"}], "links": ["url"]});
        assert_eq!(missing(pack, "2 options and 1 link"), ["1"]);
    }

    #[test]
    fn number_words_must_be_whole_and_only_count_in_facts() {
        let pack = json!({"context": "A DOZEN boxes, someone ate eighteen_fourths."});
        assert_eq!(missing(pack, "12 boxes, 1 of 18, fifty left"), ["1", "18"]);
    }
}
