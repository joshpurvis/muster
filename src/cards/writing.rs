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
const PRIVATE: [&str; 6] = [
    "note_to_self",
    "external_id",
    "callback_url",
    "resume_schedule_id",
    "alert",
    "nag_every_min",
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

/// Carry ticks to the same steps in other words: by text, else by place when there are as many
/// steps. A step that matches neither keeps its own.
fn carry_ticks(steps: &mut [Step], from: &[Step]) {
    let as_many = steps.len() == from.len();
    let texts: Vec<_> = steps.iter().map(|s| s.text.clone()).collect();
    for (i, step) in steps.iter_mut().enumerate() {
        let source = from
            .get(i)
            .filter(|f| f.text == step.text)
            .or_else(|| from.iter().find(|f| f.text == step.text))
            .or_else(|| from.get(i).filter(|f| as_many && !texts.contains(&f.text)));
        if let Some(f) = source {
            step.done = f.done;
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
        let problems = problems(&fields);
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

/// An opening alert waits: quiet hours, or reminders turned off.
pub(crate) fn hold_alert(hub: &Hub, now: i64) -> bool {
    !reminders_enabled() || crate::schedules::quiet_of(&hub.schedules.settings()).contains(now)
}
