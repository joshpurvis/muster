//! The sidebar's channel folders, shared by every window (docs/PROTOCOL.md "Channel folders").
//! They were part of each window's opaque layout (`layout.sidebar.folders`), so a second window
//! had none; the first start of a backend with this module copies them here (`seed`). One record
//! in `runtime_state`, replaced whole by `channel.set_folders` and sent in `hello` and
//! `channel_folders_changed`.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::hub::{Hub, ServerEvent};
use crate::model::{Channel, ChannelId, WindowId};
use crate::store::{Store, StoredWindow};

/// Where the folders are kept (`runtime_state`).
const KEY: &str = "channel-folders";
/// No change may add folders past this. Older versions had no limit, so a list they left (`seed`)
/// can be longer: all of it is kept, and it can only shrink.
pub const MAX_FOLDERS: usize = 200;
/// Longer names are cut to this many characters.
pub const NAME_MAX: usize = 100;
/// The largest id every client reads exactly (JavaScript's `Number.MAX_SAFE_INTEGER`).
const MAX_ID: i64 = (1 << 53) - 1;
pub const CHANGED: &str = "the channel folders changed in another window; try again";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelFolder {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub collapsed: bool,
    /// The channels in it. Their order is the channels' own (`channel.reorder`).
    #[serde(default)]
    pub members: Vec<ChannelId>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ChannelFolders {
    pub folders: Vec<ChannelFolder>,
    /// Raised by every change: `channel.set_folders` names the one it was made from.
    pub revision: u64,
}

fn clean_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    name.trim().chars().take(NAME_MAX).collect::<String>().trim_end().to_string()
}

/// The folders as they are stored: names cleaned, and each member a live channel in one folder
/// (the first that lists it). `had`: how many there are now. Err for a list no client of ours sends.
fn checked(folders: Vec<ChannelFolder>, live: &HashSet<ChannelId>, had: usize) -> anyhow::Result<Vec<ChannelFolder>> {
    anyhow::ensure!(folders.len() <= MAX_FOLDERS.max(had), "at most {MAX_FOLDERS} channel folders");
    let mut ids = HashSet::new();
    let mut filed = HashSet::new();
    folders
        .into_iter()
        .map(|f| {
            anyhow::ensure!((1..=MAX_ID).contains(&f.id), "invalid channel folder id: {}", f.id);
            anyhow::ensure!(ids.insert(f.id), "two channel folders have the id {}", f.id);
            let name = clean_name(&f.name);
            anyhow::ensure!(!name.is_empty(), "a channel folder needs a name");
            let members = f.members.into_iter().filter(|c| live.contains(c) && filed.insert(*c)).collect();
            Ok(ChannelFolder { name, members, ..f })
        })
        .collect()
}

fn live_channels(hub: &Hub) -> HashSet<ChannelId> {
    hub.channels().into_iter().filter(|c| !c.archived).map(|c| c.id).collect()
}

/// The folders now, without channels that were archived or removed since they were filed.
pub fn get(hub: &Hub) -> ChannelFolders {
    let mut now = match hub.store().load_runtime::<ChannelFolders>(KEY) {
        Ok(f) => f.unwrap_or_default(),
        Err(e) => {
            tracing::warn!("reading channel folders: {e:#}");
            ChannelFolders::default()
        }
    };
    let live = live_channels(hub);
    for f in &mut now.folders {
        f.members.retain(|c| live.contains(c));
    }
    now
}

/// `channel.set_folders`: replace the folders and tell every client. `from`: the revision the
/// caller changed; when another window changed them since, this is refused (`CHANGED`) and the
/// caller makes its change again on the newer list, so neither window's change is lost.
pub fn set(hub: &Hub, folders: Vec<ChannelFolder>, from: Option<u64>) -> anyhow::Result<ChannelFolders> {
    let _one_at_a_time = hub.folders_lock.lock();
    let now = get(hub);
    anyhow::ensure!(from.is_none_or(|r| r == now.revision), CHANGED);
    let folders = checked(folders, &live_channels(hub), now.folders.len())?;
    if folders == now.folders {
        return Ok(now);
    }
    let next = ChannelFolders { folders, revision: now.revision + 1 };
    hub.store().save_runtime(KEY, &next)?;
    hub.emit(ServerEvent::ChannelFoldersChanged(next.clone()));
    Ok(next)
}

/// At startup: with no shared folders saved yet, save the ones older versions kept in each
/// window's layout.
pub fn seed(store: &Store, windows: &[StoredWindow], channels: &BTreeMap<ChannelId, Channel>) -> anyhow::Result<()> {
    if store.load_runtime::<serde_json::Value>(KEY)?.is_some() {
        return Ok(());
    }
    let folders = merge(windows, channels);
    if folders.is_empty() {
        return Ok(());
    }
    tracing::info!("sharing {} channel folders kept in the windows' layouts with every window", folders.len());
    if folders.len() > MAX_FOLDERS {
        tracing::warn!("these {} channel folders are all kept, but none can be added until fewer than {MAX_FOLDERS} are left",
            folders.len());
    }
    store.save_runtime(KEY, &ChannelFolders { folders, revision: 0 })
}

/// A window's own folders (`layout.sidebar.folders`), read as its page read them: an entry that
/// isn't a folder is skipped.
fn of_layout(layout: &serde_json::Value) -> Vec<ChannelFolder> {
    let Some(list) = layout["sidebar"]["folders"].as_array() else { return Vec::new() };
    let mut ids = HashSet::new();
    list.iter()
        .filter_map(|f| {
            let id = f["id"].as_i64().filter(|id| (1..=MAX_ID).contains(id) && ids.insert(*id))?;
            let name = Some(clean_name(f["name"].as_str()?)).filter(|n| !n.is_empty())?;
            let members = f["members"].as_array()?.iter().filter_map(|m| m.as_i64()).collect();
            Some(ChannelFolder { id, name, collapsed: f["collapsed"] == true, members })
        })
        .collect()
}

/// Every window's folders as one list: the lowest window's first and unchanged, then the other
/// windows' that have another name (a new id where theirs is taken). A channel two windows filed
/// goes where the window it is in filed it.
fn merge(windows: &[StoredWindow], channels: &BTreeMap<ChannelId, Channel>) -> Vec<ChannelFolder> {
    let mut out: Vec<ChannelFolder> = Vec::new();
    // Each folder a window had: the window, its members, and its place in `out`.
    let mut sources: Vec<(WindowId, Vec<ChannelId>, usize)> = Vec::new();
    for w in windows {
        // Two folders with one name in the same window stay two.
        let earlier = out.len();
        for f in w.layout.as_ref().map(of_layout).unwrap_or_default() {
            let at = match out[..earlier].iter().position(|o| o.name.to_lowercase() == f.name.to_lowercase()) {
                Some(at) => at,
                None => {
                    let taken = out.iter().any(|o| o.id == f.id);
                    let id = if taken { out.iter().map(|o| o.id).max().unwrap_or(0) + 1 } else { f.id };
                    out.push(ChannelFolder { id, name: f.name, collapsed: f.collapsed, members: Vec::new() });
                    out.len() - 1
                }
            };
            sources.push((w.id, f.members, at));
        }
    }
    let live = |c: ChannelId| channels.get(&c).filter(|c| !c.archived);
    let mut filed = HashSet::new();
    for in_its_window in [true, false] {
        for (window, members, at) in &sources {
            for c in members {
                let Some(ch) = live(*c) else { continue };
                if (!in_its_window || ch.window_id == Some(*window)) && filed.insert(*c) {
                    out[*at].members.push(*c);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn channels(windows: &[(ChannelId, WindowId)]) -> BTreeMap<ChannelId, Channel> {
        windows
            .iter()
            .map(|(id, w)| (*id, Channel { window_id: Some(*w), ..crate::mcp::guard::test_channel(*id) }))
            .collect()
    }

    fn window(id: WindowId, folders: Value) -> StoredWindow {
        StoredWindow { id, name: id.to_string(), last_focused_at: 0, created_at: 0,
            layout: Some(json!({"v": 2, "sidebar": {"folders": folders}})) }
    }

    fn folder(id: i64, name: &str, collapsed: bool, members: &[ChannelId]) -> ChannelFolder {
        ChannelFolder { id, name: name.into(), collapsed, members: members.to_vec() }
    }

    #[test]
    fn one_windows_folders_are_kept_as_they_are() {
        let ch = channels(&[(1, 1), (2, 1), (3, 1)]);
        let w = [window(1, json!([
            {"id": 7, "name": " Work ", "collapsed": true, "members": [2, 1, 2, 99]},
            {"id": 2, "name": "Empty", "collapsed": false, "members": []},
            // Entries the page would have skipped.
            null, {"id": 7, "name": "Again", "members": []}, {"id": 0, "name": "Zero", "members": []},
            {"id": 8, "name": "  ", "members": []}, {"id": 9, "name": "No members"},
        ]))];
        assert_eq!(merge(&w, &ch), [folder(7, "Work", true, &[2, 1]), folder(2, "Empty", false, &[])]);
        assert!(merge(&[StoredWindow { layout: None, ..window(1, json!([])) }, window(2, json!("no"))], &ch).is_empty());
    }

    #[test]
    fn several_windows_folders_become_one_list_without_double_ids_or_filings() {
        let ch = channels(&[(1, 2), (2, 2), (3, 3), (4, 3), (5, 3)]);
        let w = [
            // The lowest window has none of its own.
            window(1, json!([])),
            // Channel 4 moved to window 3 since this window filed it.
            window(2, json!([{"id": 1, "name": "Work", "members": [1, 4]}, {"id": 2, "name": "Home", "members": [2]}])),
            window(3, json!([
                {"id": 1, "name": "Side", "collapsed": true, "members": [3, 4]},
                {"id": 5, "name": "work", "members": [5, 1]},
            ])),
        ];
        assert_eq!(merge(&w, &ch), [
            folder(1, "Work", false, &[1, 5]),
            folder(2, "Home", false, &[2]),
            folder(3, "Side", true, &[3, 4]),
        ]);
    }

    #[test]
    fn a_written_list_is_checked_and_bounded() {
        let live = HashSet::from([1, 2, 3]);
        let ok = checked(vec![folder(4, " Work\n ", true, &[1, 1, 9, 2]), folder(5, "Home", false, &[2, 3])], &live, 0).unwrap();
        assert_eq!(ok, [folder(4, "Work", true, &[1, 2]), folder(5, "Home", false, &[3])]);
        let long = checked(vec![folder(1, &"é".repeat(500), false, &[])], &live, 0).unwrap();
        assert_eq!(long[0].name.chars().count(), NAME_MAX);
        for bad in [
            vec![folder(0, "Zero", false, &[])],
            vec![folder(-1, "Below", false, &[])],
            vec![folder(MAX_ID + 1, "Large", false, &[])],
            vec![folder(1, "One", false, &[]), folder(1, "Also one", false, &[])],
            vec![folder(1, " \t ", false, &[])],
            (1..=MAX_FOLDERS as i64 + 1).map(|id| folder(id, "Many", false, &[])).collect(),
        ] {
            assert!(checked(bad.clone(), &live, 0).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn folders_past_the_limit_are_all_kept_and_can_only_become_fewer() {
        let ch = channels(&[(1, 1), (2, 2)]);
        let many = |window: WindowId, member: ChannelId| {
            json!((1..=110).map(|id| json!({"id": id, "name": format!("{window}-{id}"), "collapsed": id == 110,
                "members": if id == 110 { vec![member] } else { vec![] }})).collect::<Vec<_>>())
        };
        let all = merge(&[window(1, many(1, 1)), window(2, many(2, 2))], &ch);
        assert_eq!(all.len(), 220);
        let last = all.last().unwrap();
        assert_eq!((last.name.as_str(), last.collapsed, &last.members[..]), ("2-110", true, &[2][..]));
        let live = HashSet::from([1, 2]);
        assert_eq!(checked(all.clone(), &live, 220).unwrap(), all, "a rename, a move or a filing still saves");
        assert!(checked(all[1..].to_vec(), &live, 220).is_ok());
        let more = [all.clone(), vec![folder(999, "One more", false, &[])]].concat();
        assert_eq!(checked(more, &live, 220).unwrap_err().to_string(), "at most 200 channel folders");
        assert!(checked(all[..201].to_vec(), &live, 200).is_err(), "back under the limit, it holds");
    }
}
