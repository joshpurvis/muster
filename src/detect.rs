//! Screen-based state detection and stuck detection. OWNER: agents implementer.
//!
//! Every 250ms, each live session whose output changed (and every 2s regardless) gets its
//! screen parsed by the adapter's `detect_from_screen`; a differing state is applied with
//! `StateSource::Screen` (the hub keeps fresh hook states from being overridden). Details from
//! hooks are kept for Claude and Codex. Antigravity's screen supplies the visible request's identity.
//!
//! Stuck (agents only, `StateSource::Timer`): Working with no meaningful screen change for 10
//! minutes. "Meaningful" ignores digits and spinner glyphs, so animated timers and token
//! counters don't count as progress. Any meaningful change moves Stuck back to Working (or to
//! what the screen shows). A Stuck session whose screen shows another state (idle, a prompt)
//! moves there even without a further change, so an idle verdict that had to wait for the
//! output to settle is applied on a later tick.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::adapters::{ScreenSnapshot, adapter_for, tui};
use crate::hub::Hub;
use crate::store::Store;
use crate::model::{
    AgentState, SessionId, SessionInfo, SessionKind, StateSource, StateUpdate, now_ms,
};

const TICK: Duration = Duration::from_millis(250);
const FORCE_EVERY_MS: i64 = 2000;
/// An agent screen that looks idle only counts once output has been quiet this long: Claude
/// draws no spinner while it streams response text, so mid-stream frames look idle.
const IDLE_SETTLE_MS: i64 = 1200;
pub const STUCK_AFTER_MS: i64 = 10 * 60 * 1000;

const CHECKPOINT: &str = "detector-progress-v1";
const CHECKPOINT_EVERY: Duration = Duration::from_secs(30);
/// How often each session's process folder (`/proc/<pid>/cwd`) is read.
const CWD_EVERY_MS: i64 = 1000;

#[derive(Clone, Default, Serialize, Deserialize)]
struct Track {
    generation: u64,
    #[serde(skip)]
    seq: u64,
    #[serde(skip)]
    last_eval: i64,
    #[serde(skip)]
    cwd_checked: i64,
    screen_hash: [u8; 32],
    /// Last meaningful screen change (or entry into Working).
    changed_at: i64,
    prev_state: Option<AgentState>,
}

impl Track {
    fn for_generation(&mut self, generation: u64, now: i64) {
        if self.generation != generation {
            *self = Self { generation, changed_at: now, ..Self::default() };
        }
    }

    fn progress(&self) -> (u64, [u8; 32], i64, Option<AgentState>) {
        (self.generation, self.screen_hash, self.changed_at, self.prev_state)
    }
}

/// The hub can flush completed observations at shutdown even if a screen
/// request is blocked. Never hold this lock across a call to the host.
pub(crate) struct Progress {
    tracks: HashMap<SessionId, Track>,
    dirty: bool,
    next_save: Instant,
}

impl Progress {
    pub(crate) fn load(store: &Store) -> Self {
        let tracks = match store.load_runtime(CHECKPOINT) {
            Ok(saved) => saved.unwrap_or_default(),
            Err(error) => {
                tracing::warn!("restoring detector progress: {error:#}");
                HashMap::new()
            }
        };
        Self { tracks, dirty: false, next_save: Instant::now() + CHECKPOINT_EVERY }
    }

    fn retain(&mut self, ids: &[SessionId]) {
        let previous_len = self.tracks.len();
        self.tracks.retain(|id, _| ids.contains(id));
        self.dirty |= previous_len != self.tracks.len();
    }

    fn record(&mut self, id: SessionId, track: Track) {
        // Poll counters alone never make the checkpoint dirty.
        self.dirty |= self.tracks.get(&id).is_none_or(|old| old.progress() != track.progress());
        self.tracks.insert(id, track);
    }

    pub(crate) fn flush(&mut self, store: &Store) {
        if self.dirty {
            match store.save_runtime(CHECKPOINT, &self.tracks) {
                Ok(()) => self.dirty = false,
                Err(error) => tracing::warn!("saving detector progress: {error:#}"),
            }
        }
    }

    /// A fixed cadence bounds crash exposure even under uninterrupted output.
    /// Returns true when the shared checkpoint interval for titles also elapsed.
    fn checkpoint(&mut self, store: &Store, now: Instant) -> bool {
        if now < self.next_save { return false; }
        self.next_save = now + CHECKPOINT_EVERY;
        self.flush(store);
        true
    }
}

/// Called once at daemon start.
pub fn spawn(hub: Arc<Hub>) {
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(TICK);
        iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            iv.tick().await;
            let cycle_started = Instant::now();
            let ids = hub.live_session_ids();
            {
                let mut progress = hub.detector.lock();
                if hub.is_shutting_down() { return; }
                progress.retain(&ids);
            }
            for id in ids {
                let now = now_ms();
                let Some((info, terminal, callback)) = hub.detection_terminal(id) else { continue };
                let seq = terminal.seq();
                let mut t = hub.detector.lock().tracks.get(&id).cloned().unwrap_or_default();
                t.for_generation(terminal.generation, now);
                if now - t.cwd_checked >= CWD_EVERY_MS {
                    t.cwd_checked = now;
                    let marker = hub.run_marker(id, terminal.generation);
                    let cwd = info.pid.zip(marker).and_then(|(pid, run)| process_cwd(pid, &run))
                        .map(|live| aliased(&live, &info.cwd));
                    if info.live_cwd != cwd {
                        hub.note_live_cwd(id, terminal.generation, cwd);
                    }
                }
                let mut verdict = Verdict::Keep;
                if seq != t.seq || now - t.last_eval >= FORCE_EVERY_MS {
                    t.seq = seq;
                    t.last_eval = now;
                    if let Some(screen) = terminal.screen() {
                        verdict = evaluate(&info, &screen, callback.as_ref(), &mut t, now);
                        // Re-check on the next tick instead of waiting for the forced interval.
                        if matches!(verdict, Verdict::Recheck) { t.last_eval = 0; }
                    }
                }
                {
                    let mut progress = hub.detector.lock();
                    if hub.is_shutting_down() { return; }
                    progress.record(id, t);
                }
                if let Verdict::Set(update, source) = verdict {
                    hub.set_state_checked(id, update, source, Some(terminal.generation));
                }
            }
            if hub.detector.lock().checkpoint(hub.store(), Instant::now()) {
                hub.flush_titles();
            }
            hub.metrics.record("detector.cycle_ms", "", cycle_started.elapsed().as_secs_f64()*1000.0);
        }
    });
}

/// The folder process `pid` is in, if it is still the process of the run marked `run` (a
/// pid can be reused once the session's process is gone) and the folder still exists.
fn process_cwd(pid: u32, run: &str) -> Option<String> {
    let env = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    let marker = format!("MUSTER_RUN={run}");
    if !env.split(|b| *b == 0).any(|kv| kv == marker.as_bytes()) {
        return None;
    }
    let p = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
    // A deleted folder reads as "<path> (deleted)"; is_dir() is false for it.
    p.is_dir().then(|| p.to_string_lossy().into_owned())
}

/// `live` (a physical path, as /proc gives it) spelled from `launch` when it is that folder or
/// inside it, so a symlinked launch folder still compares equal to where the process is.
fn aliased(live: &str, launch: &str) -> String {
    let Ok(root) = std::fs::canonicalize(launch) else { return live.to_string() };
    match std::path::Path::new(live).strip_prefix(&root) {
        Ok(rest) if rest.as_os_str().is_empty() => launch.to_string(),
        Ok(rest) => std::path::Path::new(launch).join(rest).to_string_lossy().into_owned(),
        Err(_) => live.to_string(),
    }
}

fn hash_screen(screen: &ScreenSnapshot) -> [u8; 32] {
    // Unlike DefaultHasher, this digest is stable across backend builds.
    Sha256::digest(tui::normalized_for_change(&screen.lines).as_bytes()).into()
}

#[derive(Debug)]
enum Verdict {
    Set(StateUpdate, StateSource),
    /// Looks idle but output is too fresh; look again soon.
    Recheck,
    Keep,
}

/// Decide the state change (if any) for one session. Pure apart from `t`, for tests.
fn evaluate(info: &SessionInfo, screen: &ScreenSnapshot, callback: Option<&StateUpdate>, t: &mut Track, now: i64) -> Verdict {
    match evaluate_inner(info, screen, callback, t, now) {
        Some((u, StateSource::Screen | StateSource::Timer))
            if u.state == AgentState::Idle
                && info.kind != SessionKind::Shell
                && callback.is_none()
                && now - screen.last_output_at < IDLE_SETTLE_MS =>
        {
            Verdict::Recheck
        }
        Some((u, src)) => Verdict::Set(u, src),
        None => Verdict::Keep,
    }
}

fn evaluate_inner(
    info: &SessionInfo,
    screen: &ScreenSnapshot,
    callback: Option<&StateUpdate>,
    t: &mut Track,
    now: i64,
) -> Option<(StateUpdate, StateSource)> {
    use AgentState::*;
    let current = info.state;
    if current == Exited {
        return None;
    }
    let h = hash_screen(screen);
    let changed = h != t.screen_hash;
    if changed {
        t.screen_hash = h;
        t.changed_at = now;
    }
    if current == Working && t.prev_state != Some(Working) {
        // Entering Working restarts the stuck clock.
        t.changed_at = t.changed_at.max(info.state_since);
    }
    t.prev_state = Some(current);

    let adapter = adapter_for(info.kind);
    let detected = adapter.detect_from_screen(screen, current);
    // A lost end-of-turn callback must not strand the queue. A Working-looking panel
    // has no corresponding override for an idle callback.
    if callback.is_some_and(|u| u.state == Working)
        && detected.as_ref().is_some_and(|u| u.state == Idle)
        && adapter.composer_text(screen).is_some()
        && now - t.changed_at >= 5000
    {
        return Some((StateUpdate::new(Idle), StateSource::Timer));
    }
    let detected = match callback {
        Some(base) => Some(detected.filter(|u| crate::adapters::antigravity::is_screen_dialog(u.state, u.detail.as_deref()))
            .unwrap_or_else(|| base.clone())),
        None => detected,
    };

    if current == Stuck {
        // The screen shows something other than an agent at work (idle, a dialog): go there.
        // This must not depend on `changed`: an idle screen first waits for its output to
        // settle (`Verdict::Recheck`), and by the next tick the hash no longer changes.
        if let Some(u) = detected
            .clone()
            .filter(|u| !matches!(u.state, Stuck | Working))
        {
            return Some((u, StateSource::Timer));
        }
        if !changed {
            return None;
        }
        // New output: leave Stuck. Prefer what the screen says, else Working.
        let next = detected
            .filter(|u| u.state != Stuck)
            .unwrap_or(StateUpdate::new(Working));
        return Some((next, StateSource::Timer));
    }

    if let Some(u) = detected
        && (u.state != current || (info.kind == SessionKind::Antigravity && u.detail != info.state_detail))
    {
        return Some((u, StateSource::Screen));
    }

    if current == Working && info.kind != SessionKind::Shell && now - t.changed_at >= STUCK_AFTER_MS
    {
        let mins = (now - t.changed_at) / 60_000;
        return Some((
            StateUpdate::with(Stuck, format!("No new output for {mins} min")),
            StateSource::Timer,
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::tui::testutil::snap;

    #[test]
    fn antigravity_stable_composer_recovers_a_dropped_idle_callback() {
        let info = info(SessionKind::Antigravity, AgentState::Working, 0);
        let working = StateUpdate::new(AgentState::Working);
        let mut screen = snap(include_str!("adapters/fixtures/antigravity_idle_auto.txt"));
        let mut t = Track::default();
        for now in [1000, 5999] {
            screen.last_output_at = now; // Repainting the same composer does not restart the timer.
            assert!(evaluate_inner(&info, &screen, Some(&working), &mut t, now).is_none());
        }
        assert_eq!(evaluate_inner(&info, &screen, Some(&working), &mut t, 6000).unwrap().0.state, AgentState::Idle);
    }

    #[test]
    fn antigravity_new_request_replaces_same_state_detail() {
        let mut session = info(SessionKind::Antigravity, AgentState::NeedsApproval, 1);
        session.state_detail = Some("Run this command? touch alpha.txt && ls".into());
        let screen = snap(include_str!("adapters/fixtures/antigravity_approval_command.txt"));
        let Verdict::Set(update, StateSource::Screen) = evaluate(&session, &screen, None, &mut Track::default(), 5000)
            else { panic!("new request must invalidate the old approval") };
        assert!(update.detail.unwrap().contains("touch beta.txt && ls"));
    }

    #[test]
    fn antigravity_dialog_closes_to_callback_on_mcp_panel() {
        let session = info(SessionKind::Antigravity, AgentState::AskingQuestion, 1);
        let screen = snap(include_str!("adapters/fixtures/antigravity_mcp_panel.txt"));
        let idle = StateUpdate::new(AgentState::Idle);
        assert!(matches!(evaluate(&session, &screen, Some(&idle), &mut Track::default(), 10),
            Verdict::Set(update, StateSource::Screen) if update == idle));
    }

    #[test]
    fn process_cwd_checks_the_run_marker() {
        let dir = std::env::temp_dir().join(format!("muster-cwd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut child = std::process::Command::new("sleep").arg("30").current_dir(&dir)
            .env("MUSTER_RUN", "run-a").spawn().unwrap();
        let canon = std::fs::canonicalize(&dir).unwrap().to_string_lossy().into_owned();
        // spawn() can return before the child's exec has replaced its environment.
        let mut seen = None;
        for _ in 0..100 {
            seen = process_cwd(child.id(), "run-a");
            if seen.is_some() { break }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(seen, Some(canon));
        // Same pid, another run's marker (a reused pid): not this session's folder.
        assert_eq!(process_cwd(child.id(), "run-b"), None);
        assert_eq!(process_cwd(u32::MAX, "run-a"), None);
        child.kill().unwrap();
        child.wait().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn live_folders_keep_the_launch_spelling() {
        let base = std::env::temp_dir().join(format!("muster-alias-{}", std::process::id()));
        let real = base.join("real");
        std::fs::create_dir_all(real.join("sub")).unwrap();
        let link = base.join("link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let canon = std::fs::canonicalize(&real).unwrap();
        let (l, c) = (link.to_string_lossy(), canon.to_string_lossy());
        assert_eq!(aliased(&c, &l), l);
        assert_eq!(aliased(&format!("{c}/sub"), &l), format!("{l}/sub"));
        assert_eq!(aliased("/", &l), "/");
        std::fs::remove_dir_all(&base).unwrap();
    }

    fn info(kind: SessionKind, state: AgentState, since: i64) -> SessionInfo {
        SessionInfo {
            account_profile_id: None,
            id: 1,
            channel_id: 1,
            kind,
            name: "x".into(),
            cwd: "/".into(),
            state,
            state_detail: None,
            state_since: since,
            title: None,
            parent_id: None,
            delegated_by: None,
            pid: None,
            exit_code: None,
            cols: 120,
            rows: 32,
            queued: 0, quiet_waiting: 0,
            subagents: 0,
            background: 0,
            background_ended_at: None,
            queue_held: None,
            size_owner: None,
            input_interrupted: false,
            live_cwd: None,
            last_turn_at: None,
            cache_cold_at: None,
            cache_ttl_min: None,
            cache_basis: Default::default(),
            state_seq: 0,
            created_at: 0,
            window_id: None,
            hidden: false,
            provider: Default::default(),
        }
    }

    #[test]
    fn screen_changes_state_and_same_state_keeps_detail() {
        let idle = snap(include_str!("adapters/fixtures/claude_idle_done.txt"));
        let mut t = Track::default();
        let r = evaluate_inner(
            &info(SessionKind::Claude, AgentState::Starting, 0),
            &idle,
            None,
            &mut t,
            1000,
        );
        assert_eq!(r.unwrap().0.state, AgentState::Idle);
        // Already Idle (maybe with a hook detail): nothing to do.
        assert!(
            evaluate_inner(
                &info(SessionKind::Claude, AgentState::Idle, 0),
                &idle,
                None,
                &mut t,
                2000
            )
            .is_none()
        );
    }

    #[test]
    fn idle_needs_quiet_output() {
        let mut idle = snap(include_str!("adapters/fixtures/claude_idle_done.txt"));
        let w = info(SessionKind::Claude, AgentState::Working, 0);
        let mut t = Track::default();
        idle.last_output_at = 10_000;
        assert!(matches!(
            evaluate(&w, &idle, None, &mut t, 10_500),
            Verdict::Recheck
        ));
        assert!(matches!(
            evaluate(&w, &idle, None, &mut t, 11_300),
            Verdict::Set(
                StateUpdate {
                    state: AgentState::Idle,
                    ..
                },
                StateSource::Screen
            )
        ));
    }

    #[test]
    fn stuck_after_quiet_working_and_back_on_change() {
        let working = snap(include_str!("adapters/fixtures/claude_running_tool.txt"));
        let mut t = Track::default();
        let w = info(SessionKind::Claude, AgentState::Working, 0);
        assert!(evaluate_inner(&w, &working, None, &mut t, 1_000).is_none());
        // Spinner/timer animation only (digits + glyph) is not progress.
        let mut anim = working.clone();
        for l in anim.lines.iter_mut() {
            *l = l.replace("4s", "9s").replace('✶', "✻");
        }
        assert!(evaluate_inner(&w, &anim, None, &mut t, 60_000).is_none());
        let r = evaluate_inner(&w, &anim, None, &mut t, 1_000 + STUCK_AFTER_MS).unwrap();
        assert_eq!((r.0.state, r.1), (AgentState::Stuck, StateSource::Timer));
        let s = info(
            SessionKind::Claude,
            AgentState::Stuck,
            1_000 + STUCK_AFTER_MS,
        );
        assert!(evaluate_inner(&s, &anim, None, &mut t, 2_000 + STUCK_AFTER_MS).is_none());
        let mut more = anim.clone();
        more.lines[3] = "● new output".into();
        let r = evaluate_inner(&s, &more, None, &mut t, 3_000 + STUCK_AFTER_MS).unwrap();
        assert_eq!((r.0.state, r.1), (AgentState::Working, StateSource::Timer));
    }

    #[test]
    fn stuck_returns_to_idle_once_output_settles() {
        let working = snap(include_str!("adapters/fixtures/claude_running_tool.txt"));
        let mut t = Track::default();
        let w = info(SessionKind::Claude, AgentState::Working, 0);
        assert!(matches!(
            evaluate(&w, &working, None, &mut t, 1_000),
            Verdict::Keep
        ));
        let at = 1_000 + STUCK_AFTER_MS;
        let r = evaluate(&w, &working, None, &mut t, at);
        assert!(
            matches!(
                r,
                Verdict::Set(
                    StateUpdate {
                        state: AgentState::Stuck,
                        ..
                    },
                    StateSource::Timer
                )
            ),
            "{r:?}"
        );
        let s = info(SessionKind::Claude, AgentState::Stuck, at);
        // The agent finishes: the screen turns idle with fresh output, which isn't trusted yet.
        let mut idle = snap(include_str!("adapters/fixtures/claude_idle_done.txt"));
        idle.last_output_at = at + 1_000;
        assert!(matches!(
            evaluate(&s, &idle, None, &mut t, at + 1_100),
            Verdict::Recheck
        ));
        // Next tick: same screen (hash unchanged), output has settled -> Idle.
        let r = evaluate(&s, &idle, None, &mut t, at + 1_000 + IDLE_SETTLE_MS + 50);
        assert!(
            matches!(
                r,
                Verdict::Set(
                    StateUpdate {
                        state: AgentState::Idle,
                        ..
                    },
                    StateSource::Timer
                )
            ),
            "{r:?}"
        );
    }

    #[test]
    fn streaming_checkpoints_are_bounded_and_keep_the_latest_stuck_clock() {
        let store = crate::store::Store::open_memory().unwrap();
        let changes = || store.hold_connection_for_test().total_changes();
        let before = changes();
        let mut progress = Progress::load(&store);
        let start = progress.next_save - CHECKPOINT_EVERY;
        let mut working = snap(include_str!("adapters/fixtures/claude_running_tool.txt"));
        let info = info(SessionKind::Claude, AgentState::Working, 0);
        let mut track = Track::default();
        track.for_generation(7, 0);
        // Two minutes of meaningful output, not just a spinner.
        for tick in 1..=480 {
            let elapsed = TICK * tick;
            working.lines[3] = if tick % 2 == 0 { "● alpha" } else { "● beta" }.into();
            let now = elapsed.as_millis() as i64;
            assert!(evaluate_inner(&info, &working, None, &mut track, now).is_none());
            assert_eq!(track.changed_at, now);
            progress.record(info.id, track.clone());
            progress.checkpoint(&store, start + elapsed);
        }
        assert_eq!(changes() - before, 4);
        track.seq += 1;
        progress.record(info.id, track);
        progress.checkpoint(&store, start + Duration::from_secs(150));
        assert_eq!(changes() - before, 4, "poll counters alone do not write");
        let mut saved = Progress::load(&store);
        let track = saved.tracks.get_mut(&info.id).unwrap();
        let at = 120_000 + STUCK_AFTER_MS;
        assert!(evaluate_inner(&info, &working, None, track, at - 1).is_none());
        assert_eq!(evaluate_inner(&info, &working, None, track, at).unwrap().0.state, AgentState::Stuck);
        saved.retain(&[]);
        saved.flush(&store);
        assert!(Progress::load(&store).tracks.is_empty());
    }

    #[test]
    fn failed_checkpoint_stays_dirty_for_shutdown() {
        let store = Store::open_memory().unwrap();
        let mut progress = Progress::load(&store);
        progress.record(1, Track { generation: 7, ..Default::default() });
        store.hold_connection_for_test().execute_batch("
            CREATE TEMP TRIGGER refuse_checkpoint BEFORE INSERT ON runtime_state
            BEGIN SELECT RAISE(ABORT, 'checkpoint failed'); END;").unwrap();
        progress.checkpoint(&store, progress.next_save);
        assert!(Progress::load(&store).tracks.is_empty());
        store.hold_connection_for_test().execute_batch("DROP TRIGGER refuse_checkpoint").unwrap();
        progress.flush(&store);
        assert_eq!(Progress::load(&store).tracks[&1].generation, 7);
    }

    #[test]
    fn progress_survives_store_reopen_but_not_a_terminal_generation_change() {
        let directory = std::env::temp_dir().join(format!("muster-detector-{}", crate::paths::random_token()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("application.db");
        let working = snap(include_str!("adapters/fixtures/claude_running_tool.txt"));
        let info = info(SessionKind::Claude, AgentState::Working, 0);
        {
            let store = crate::store::Store::open(&path).unwrap();
            let mut track = Track::default();
            track.for_generation(7, 1_000);
            assert!(evaluate_inner(&info, &working, None, &mut track, 1_000).is_none());
            track.seq = 42;
            track.last_eval = 1_000;
            store.save_runtime(CHECKPOINT, &HashMap::from([(info.id, track)])).unwrap();
        }
        let store = crate::store::Store::open(&path).unwrap();
        let mut tracks = store.load_runtime::<HashMap<SessionId, Track>>(CHECKPOINT).unwrap().unwrap();
        let track = tracks.get_mut(&info.id).unwrap();
        assert_eq!((track.seq, track.last_eval), (0, 0), "poll counters must restart");
        track.for_generation(7, STUCK_AFTER_MS);
        let update = evaluate_inner(&info, &working, None, track, 1_000 + STUCK_AFTER_MS).unwrap();
        assert_eq!(update.0.state, AgentState::Stuck, "replacement keeps the progress clock");
        // The same screen in a new terminal must not inherit an old stuck timer.
        track.for_generation(8, 2_000 + STUCK_AFTER_MS);
        assert!(evaluate_inner(&info, &working, None, track, 2_000 + STUCK_AFTER_MS).is_none());
        assert_eq!(track.changed_at, 2_000 + STUCK_AFTER_MS);
        drop(store);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn shells_never_stuck() {
        let mut s = snap("$ sleep 100000\n");
        s.foreground_busy = true;
        let mut t = Track::default();
        let w = info(SessionKind::Shell, AgentState::Working, 0);
        assert!(evaluate_inner(&w, &s, None, &mut t, 1).is_none());
        assert!(evaluate_inner(&w, &s, None, &mut t, STUCK_AFTER_MS * 3).is_none());
    }
}
