//! How Muster looks and behaves for its viewer (`UiPrefs.viewer`): theme, font size, hidden
//! alerts, recent folders and the like. Browsers kept these in localStorage, so a second one
//! started from the defaults; now the backend keeps them and each page mirrors them. A field
//! nobody saved yet is absent, so a page can tell "never saved" from a value equal to the default.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme { System, Dark, Light }

/// What the New channel dialog preselects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LastAgent { Claude, Codex, Shell, Antigravity, None }

/// The font sizes the UI offers.
const FONT_SIZE: std::ops::RangeInclusive<u8> = 9..=24;
/// A folder's path, with the two characters a Jump key puts before it.
const PATH_MAX: usize = 4098;
const KEY_MAX: usize = 300;
const RECENT_MAX: usize = 50;
const LIST_MAX: usize = 500;

macro_rules! viewer_prefs {
    ($($(#[$doc:meta])* $field:ident: $ty:ty,)*) => {
        #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct ViewerPrefs {
            $($(#[$doc])* #[serde(skip_serializing_if = "Option::is_none")] pub $field: Option<$ty>,)*
        }

        /// `prefs.set {viewer}`: only the fields given change.
        #[derive(Debug, Clone, Default, PartialEq, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        pub struct ViewerPrefsChange { $(pub $field: Option<$ty>,)* }

        impl ViewerPrefs {
            pub fn set(&mut self, change: ViewerPrefsChange) {
                $(if change.$field.is_some() { self.$field = change.$field; })*
            }
            /// Take only what was never saved: a browser's own earlier preferences.
            pub fn seed(&mut self, change: ViewerPrefsChange) {
                $(if self.$field.is_none() { self.$field = change.$field; })*
            }
        }
    };
}

viewer_prefs! {
    font_size: u8,
    theme: Theme,
    last_agent: LastAgent,
    /// Jump recency keys ("s:<id>", "f:<path>"), most recent first.
    recent: Vec<String>,
    /// Folders new tabs were opened in, most recent first.
    recent_folders: Vec<String>,
    status_line: bool,
    alt_to_terminal: bool,
    jump_raises: bool,
    agent_feed: bool,
    /// Alerts hidden from the sidebar's Needs you box: schedule id -> the run (or expiry) hidden.
    hidden_runs: BTreeMap<i64, i64>,
    usage_card: bool,
    /// Accounts left out of the sidebar's Usage card.
    usage_hidden: Vec<String>,
    /// The model new Codex tabs start with; empty: Codex's own default.
    codex_model: String,
    /// Idle periods ("<session>:<turn end>") whose cold-cache bar was dismissed.
    cold_dismissed: Vec<String>,
    /// Update kind -> the build whose bar was dismissed.
    dismissed_updates: BTreeMap<String, String>,
}

impl ViewerPrefsChange {
    /// Refuse what no page of ours sends, so a bad write can't bloat the database or every
    /// client's `hello`.
    pub fn check(&self) -> anyhow::Result<()> {
        if let Some(px) = self.font_size {
            anyhow::ensure!(FONT_SIZE.contains(&px), "viewer.font_size: {} to {} px", FONT_SIZE.start(), FONT_SIZE.end());
        }
        let list = |name: &str, v: &Option<Vec<String>>, count: usize, len: usize| {
            let v = v.as_deref().unwrap_or_default();
            anyhow::ensure!(v.len() <= count, "viewer.{name}: at most {count} entries");
            anyhow::ensure!(v.iter().all(|s| s.len() <= len), "viewer.{name}: at most {len} bytes an entry");
            Ok(())
        };
        list("recent", &self.recent, RECENT_MAX, PATH_MAX)?;
        list("recent_folders", &self.recent_folders, RECENT_MAX, PATH_MAX)?;
        list("usage_hidden", &self.usage_hidden, LIST_MAX, KEY_MAX)?;
        list("cold_dismissed", &self.cold_dismissed, LIST_MAX, KEY_MAX)?;
        anyhow::ensure!(self.hidden_runs.as_ref().is_none_or(|m| m.len() <= LIST_MAX),
            "viewer.hidden_runs: at most {LIST_MAX} entries");
        anyhow::ensure!(self.dismissed_updates.as_ref().is_none_or(|m| {
            m.len() <= 10 && m.iter().all(|(k, v)| k.len() <= KEY_MAX && v.len() <= KEY_MAX)
        }), "viewer.dismissed_updates: at most 10 entries of {KEY_MAX} bytes");
        anyhow::ensure!(self.codex_model.as_ref().is_none_or(|m| m.len() <= KEY_MAX && !m.chars().any(char::is_control)),
            "viewer.codex_model: at most {KEY_MAX} bytes, no control characters");
        Ok(())
    }
}

/// Stored viewer preferences this build can't read (saved by a newer one) never cost the shared
/// preferences beside them.
pub fn lenient<'de, D: Deserializer<'de>>(d: D) -> Result<ViewerPrefs, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).unwrap_or_else(|e| {
        tracing::warn!("reading viewer preferences: {e}");
        ViewerPrefs::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn change(v: Value) -> anyhow::Result<ViewerPrefsChange> {
        let c: ViewerPrefsChange = serde_json::from_value(v)?;
        c.check()?;
        Ok(c)
    }

    #[test]
    fn a_change_sets_only_its_fields_and_a_seed_only_missing_ones() {
        let mut p = ViewerPrefs::default();
        assert_eq!(serde_json::to_value(&p).unwrap(), json!({}), "nothing saved, nothing sent");
        p.seed(change(json!({"theme": "light", "font_size": 15})).unwrap());
        p.seed(change(json!({"theme": "dark", "hidden_runs": {"3": -9}})).unwrap());
        assert_eq!(serde_json::to_value(&p).unwrap(), json!({"theme": "light", "font_size": 15, "hidden_runs": {"3": -9}}));
        p.set(change(json!({"theme": "system", "hidden_runs": {}})).unwrap());
        assert_eq!(serde_json::to_value(&p).unwrap(), json!({"theme": "system", "font_size": 15, "hidden_runs": {}}));
    }

    #[test]
    fn sizes_and_values_are_bounded() {
        let many = |n: usize| vec!["x"; n];
        for ok in [
            json!({"recent": many(RECENT_MAX), "recent_folders": ["/".repeat(PATH_MAX)], "last_agent": "none"}),
            json!({"cold_dismissed": many(200), "dismissed_updates": {"backend": "abc"}, "codex_model": ""}),
        ] {
            assert!(change(ok.clone()).is_ok(), "{ok}");
        }
        let runs: serde_json::Map<String, Value> = (0..=LIST_MAX).map(|i| (i.to_string(), json!(1))).collect();
        let updates: serde_json::Map<String, Value> = (0..11).map(|i| (i.to_string(), json!("x"))).collect();
        for bad in [
            json!({"font_size": 8}), json!({"font_size": 25}), json!({"font_size": 1000}), json!({"theme": "blue"}),
            json!({"last_agent": "emacs"}), json!({"recent": many(RECENT_MAX + 1)}), json!({"recent": ["x".repeat(PATH_MAX + 1)]}),
            json!({"recent_folders": many(RECENT_MAX + 1)}), json!({"usage_hidden": many(LIST_MAX + 1)}),
            json!({"cold_dismissed": ["x".repeat(KEY_MAX + 1)]}), json!({"hidden_runs": runs}), json!({"hidden_runs": {"x": 1}}),
            json!({"dismissed_updates": updates}), json!({"codex_model": "x".repeat(KEY_MAX + 1)}),
            json!({"codex_model": "a\nb"}), json!({"unknown": 1}),
        ] {
            assert!(change(bad.clone()).is_err(), "{}", bad.to_string().chars().take(80).collect::<String>());
        }
    }

    #[test]
    fn an_unreadable_record_costs_only_the_viewers_own() {
        let p: crate::model::UiPrefs = serde_json::from_value(json!({"decorations": false, "viewer": {"theme": "sepia"}})).unwrap();
        assert!(!p.decorations);
        assert_eq!(p.viewer, ViewerPrefs::default());
        let p: crate::model::UiPrefs = serde_json::from_value(json!({"viewer": {"theme": "dark", "from_later": 1}})).unwrap();
        assert_eq!(p.viewer.theme, Some(Theme::Dark));
    }
}
