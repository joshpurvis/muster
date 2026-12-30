//! Card-writer's side of an action card: which fields it may write, and how its words, the
//! poster's words and the human's ticks stay apart (src/card_writer.rs runs the job).
use super::*;

/// The fields card-writer may write. The post fixes everything else.
pub(crate) const WRITABLE: [&str; 10] = [
    "title",
    "summary",
    "steps",
    "copy_blocks",
    "links",
    "changes",
    "worked_example",
    "details",
    "primary_action",
    "pictures",
];

/// Muster's own state, never part of a post.
const STATE: [&str; 3] = ["channel_id", "snoozed_until", "rejected"];

/// The poster's private notes and settings. They say nothing about the task, so card-writer
/// doesn't get them, and an address in them is no source for a link on the card.
const PRIVATE: [&str; 7] = [
    "note_to_self",
    "external_id",
    "callback_url",
    "resume_schedule_id",
    "alert",
    "nag_every_min",
    "blocking_prod",
];

/// Drop unset optional fields, at every depth.
fn prune(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.values_mut().for_each(prune);
            fields.retain(|_, v| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty()));
        }
        Value::Array(items) => items.iter_mut().for_each(prune),
        _ => {}
    }
}

/// Where step `i` of `steps` is in `from`, by its text. Of steps with one text, the second is
/// the second.
fn same_text(steps: &[Step], i: usize, from: &[Step]) -> Option<usize> {
    let text = &steps[i].text;
    let nth = steps[..i].iter().filter(|s| s.text == *text).count();
    from.iter().enumerate().filter(|(_, f)| f.text == *text).nth(nth).map(|(at, _)| at)
}

/// Whether step `i` is the same step in other words: as many steps, and the one in its place in
/// `from` hasn't moved.
fn same_place(steps: &[Step], i: usize, from: &[Step]) -> bool {
    steps.len() == from.len() && steps.iter().all(|s| s.text != from[i].text)
}

fn same_step(steps: &[Step], i: usize, from: &[Step]) -> Option<usize> {
    same_text(steps, i, from).or_else(|| same_place(steps, i, from).then_some(i))
}

/// Carry ticks to the same steps in other words. A step `from` doesn't have keeps its own.
fn carry_ticks(steps: &mut [Step], from: &[Step]) {
    for i in 0..steps.len() {
        if let Some(at) = same_step(steps, i, from) {
            steps[i].done = from[at].done;
        }
    }
}

/// The steps the human last saw, with their ticks. Card-writer's job keeps them until its words
/// replace them: it can split or join steps, so the poster's steps can't hold every tick.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Seen {
    steps: Vec<Step>,
    /// The poster has changed its steps since, so the same place can be another step.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    changed: bool,
}

impl Seen {
    fn same_step(&self, i: usize, posted: &[Step]) -> Option<usize> {
        if self.changed { same_text(&self.steps, i, posted) } else { same_step(&self.steps, i, posted) }
    }

    /// Give card-writer's `steps` their ticks. They hold the ones the poster's own steps, `posted`,
    /// gave them.
    fn tick(&self, steps: &mut [Step], posted: &[Step]) {
        // A posted step without a tick says nothing if the human saw it split or joined.
        let known = |at: usize| posted[at].done || (0..self.steps.len()).any(|i| self.same_step(i, posted) == Some(at));
        for i in 0..steps.len() {
            let source = same_text(steps, i, &self.steps).or_else(|| {
                let place = !self.changed && same_place(steps, i, &self.steps);
                (place && !same_text(steps, i, posted).is_some_and(known)).then_some(i)
            });
            if let Some(at) = source {
                steps[i].done = self.steps[at].done;
            }
        }
    }
}

impl Fields {
    /// The fields as `post_card` takes them.
    pub(crate) fn input(&self) -> Value {
        let mut v = json!(self);
        v.as_object_mut().unwrap().retain(|k, _| !STATE.contains(&k.as_str()));
        prune(&mut v);
        v
    }

    /// What card-writer works from. Also kept as the asker's own words.
    pub(crate) fn facts(&self) -> Value {
        let mut v = self.input();
        v.as_object_mut().unwrap().retain(|k, _| !PRIVATE.contains(&k.as_str()));
        v
    }

    /// Only what card-writer writes, without ticks: a change here needs new wording.
    pub(super) fn words(&self) -> Value {
        let mut v = self.facts();
        v.as_object_mut().unwrap().retain(|k, _| WRITABLE.contains(&k.as_str()));
        for step in v["steps"].as_array_mut().into_iter().flatten() {
            step.as_object_mut().unwrap().remove("done");
        }
        v
    }

    fn with_words(&self, words: &Value) -> serde_json::Result<Fields> {
        let mut raw = json!(self);
        let fields = raw.as_object_mut().unwrap();
        for key in WRITABLE {
            match words.get(key).filter(|v| !v.is_null()) {
                Some(v) => fields.insert(key.into(), v.clone()),
                None => fields.remove(key),
            };
        }
        serde_json::from_value(raw)
    }

    /// Check the fields card-writer sent back. Lists every problem, so one retry can fix them all.
    pub(crate) fn written(&self, words: &Value) -> Result<Fields, Vec<String>> {
        let mut fields = self.with_words(words).map_err(|e| vec![e.to_string()])?;
        // Only the human or the poster ticks a step.
        for step in &mut fields.steps {
            step.done = false;
        }
        // Links it left as they were posted passed the checks of their time.
        let problems = problems(&fields, fields.links != self.links);
        if problems.is_empty() { Ok(fields) } else { Err(problems) }
    }

    /// Take the wording of `from`. Ticks, media, the button's address and settings stay.
    pub(crate) fn reword(&mut self, from: &Fields) {
        let mut steps = from.steps.clone();
        carry_ticks(&mut steps, &self.steps);
        self.steps = steps;
        self.title.clone_from(&from.title);
        self.summary.clone_from(&from.summary);
        self.extra.copy_blocks.clone_from(&from.extra.copy_blocks);
        self.links.clone_from(&from.links);
        self.changes.clone_from(&from.changes);
        self.worked_example.clone_from(&from.worked_example);
        self.details.clone_from(&from.details);
        if let (Some(own), Some(new)) = (&mut self.primary_action, &from.primary_action) {
            own.label.clone_from(&new.label);
        }
        for (own, new) in self.pictures.iter_mut().zip(&from.pictures) {
            own.caption.clone_from(&new.caption);
        }
    }
}

impl Card {
    /// The fields in the poster's own words, with the human's ticks. A later patch changes these,
    /// never card-writer's version of them.
    pub(super) fn asked(&self) -> Result<Fields> {
        let Some(words) = &self.rewrite.asked_as else { return Ok(self.fields.clone()) };
        let mut asked = self.fields.with_words(words)?;
        carry_ticks(&mut asked.steps, &self.fields.steps);
        Ok(asked)
    }

    /// What the human last saw of the steps, once the poster changes them from `asked` to
    /// `fields`. `ticked` names the steps whose tick the poster set.
    pub(super) fn seen(&self, asked: &Fields, fields: &Fields, ticked: impl Fn(usize) -> bool) -> Option<Seen> {
        let mut seen = match &self.rewrite.writing {
            Some(job) => job.seen.clone()?,
            None => Seen { steps: self.fields.steps.clone(), changed: false },
        };
        let (old, new) = (&asked.steps, &fields.steps);
        for i in (0..new.len()).filter(|i| ticked(*i)) {
            let Some(at) = same_text(new, i, old).filter(|at| old[*at].done != new[i].done) else { continue };
            for s in 0..seen.steps.len() {
                if seen.same_step(s, old) == Some(at) {
                    seen.steps[s].done = new[i].done;
                }
            }
        }
        seen.changed |= !old.iter().map(|s| &s.text).eq(new.iter().map(|s| &s.text));
        Some(seen)
    }

    /// Take card-writer's words, with the ticks of the steps they replace.
    pub(crate) fn take_words(&mut self, written: &Fields) {
        let posted = self.fields.steps.clone();
        self.fields.reword(written);
        if let Some(seen) = self.rewrite.writing.as_ref().and_then(|job| job.seen.as_ref()) {
            seen.tick(&mut self.fields.steps, &posted);
        }
    }

    /// Show a card that card-writer is finished with. True: send the alert its opening put off.
    pub(crate) fn finish_writing(&mut self, now: i64, hold_alert: bool) -> bool {
        self.status = "open".into();
        self.opened_at.get_or_insert(now);
        let alert = self.pending_alert && !hold_alert;
        if alert {
            self.pending_alert = false;
            self.last_nagged_at = Some(now);
        }
        alert
    }

    /// Card-writer sent the card back to its poster.
    pub(crate) fn return_to_poster(&mut self, reason: String) {
        self.status = "withdrawn".into();
        self.withdraw_reason = Some(reason);
        self.pending_alert = false;
        self.rewrite.writing = None;
    }

    /// Muster's copies of the pictures, in order.
    pub(crate) fn picture_files(&self, hub: &Hub) -> Vec<PathBuf> {
        let dir = self.dir(hub);
        self.fields.pictures.iter().enumerate().map(|(i, p)| dir.join(questions::picture_file(i, p))).collect()
    }
}

/// An alert waits: quiet hours, reminders turned off, or nothing to show it on.
pub(crate) fn hold_alert(hub: &Hub, now: i64) -> bool {
    !reminders_enabled() || !notify::has_sink(hub)
        || crate::schedules::quiet_of(&hub.schedules.settings()).contains(now)
}
