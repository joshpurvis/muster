//! Intelligent injection: per-session input queue and reliable prompt submission.
//! OWNER: agents implementer. Used by rpc.rs and mcp.rs through the functions below.
//!
//! Delivery: wait until the adapter says the session is ready (normally Idle), clear leftover
//! text muster itself put in the input box (e.g. Claude restores an interrupted prompt), write
//! `prompt_bytes`, wait, write `submit_bytes`, then verify the agent took it (state left Idle,
//! or the input box no longer holds the text). If not, submit once more; if the text is still
//! sitting there, clear it and requeue (at most 3 attempts), so no half-typed input remains.
//! If a dialog (permission prompt, question) opens while the text is being typed, Enter is not
//! pressed and the prompt goes back to the front of the queue; the typed text is cleared by the
//! next attempt once the dialog is gone (keys sent now would answer the dialog).
//!
//! Shells: the adapter can't read the input line, so shell deliveries start with a line clear
//! (Ctrl-E, Ctrl-U; see `agents/shell.rs`). A half-typed command of the human is discarded
//! (bash and zsh keep it in the kill ring: Ctrl-Y brings it back).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::error::RecvError;

use crate::adapters::{Adapter, adapter_for};
use crate::hub::{Hub, ServerEvent};
use crate::relay::LetterId;
use crate::model::{AgentState, Decision, EventKind, SessionId, SessionKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SendMode {
    /// Deliver when the agent is ready (default).
    #[default]
    Queue,
    /// Interrupt the current turn, then deliver.
    Interrupt,
}

#[derive(Debug, Clone, Serialize)]
pub struct SendOutcome {
    /// True if it was written immediately; false if queued.
    pub delivered: bool,
    /// Position in queue after enqueueing (0 when delivered).
    pub queued: u32,
}

/// The prompt was accepted into the durable queue. An error after that point is not
/// evidence that no input ran; retain its attribution and accounting until review.
#[derive(Debug)]
pub struct DeliveryPending;
impl std::fmt::Display for DeliveryPending {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("prompt retained in the durable queue; inspect delivery status before retrying")
    }
}
impl std::error::Error for DeliveryPending {}

const SETTLE: Duration = Duration::from_millis(350);
const SUBMIT_DELAY_MIN: Duration = Duration::from_millis(120);
const VERIFY_FOR: Duration = Duration::from_millis(3000);
const VERIFY_RETRY_FOR: Duration = Duration::from_millis(1500);
const MAX_ATTEMPTS: u8 = 3;
/// After a prompt could not be typed (a human draft, a dialog, a screen that isn't ready),
/// wait this long before trying again instead of looping on our own queue updates.
const REQUEUE_BACKOFF: Duration = Duration::from_millis(1000);
/// The longest one delivery may take (typing, the checks, verification take seconds). Past it the
/// attempt is stopped and settled like a failed one, so the queue is never left marked busy.
const DELIVER_LIMIT: Duration = Duration::from_secs(120);
/// How long one attempt watches for agy's input box before Antigravity's startup step, and how
/// often it looks (agy 1.6.1 says it is idle seconds before it draws the box, while it still signs
/// in). Then the queue's ordinary retries go on.
const STARTUP_BOX_WAIT: Duration = Duration::from_secs(10);
const STARTUP_BOX_POLL: Duration = Duration::from_millis(200);
/// An idle session whose prompts have waited this long, untyped, is a stall: one notice when the
/// human must act (`Wait::needs_human`), else the queue is kicked again (`watch_stalls`).
const STALL_AFTER: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Item {
    generation: Option<u64>,
    text: String,
    /// Clear whatever is in the input box first (set for Interrupt-mode sends).
    clear_first: bool,
    attempts: u8,
    /// The human was told this prompt waits behind their unsent draft.
    draft_noticed: bool,
    /// Who it comes from: becomes the session's provenance when it is submitted (agents.rs).
    source: crate::agents::Source,
    /// The panel events this prompt carries. Optional and skipped when absent, so the queue
    /// format stays readable by a backend without panels (it ignores unknown fields).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    panel: Option<PanelBatch>,
    /// Part of a self handoff (src/self_handoff.rs). Optional and skipped when absent, like
    /// `panel`: an older backend after a rollback types it as an ordinary prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handoff: Option<HandoffPart>,
    /// Antigravity startup step. Its text is the last command: `/mcp` on resume, `/clear` when fresh.
    /// Skipped when false; an older backend types it as an ordinary prompt.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    new_conversation: bool,
}

impl Item {
    fn carries(&self, letter: LetterId, message: Option<i64>) -> bool {
        matches!(self.source, crate::agents::Source::Chain(p) if p.msg_id == message)
            && (message.is_some() || self.text.starts_with(&letter.session_prefix()))
    }

    fn mcp_commands(&self) -> &'static [&'static str] {
        if self.text == "/clear" { &["/mcp", "/clear"] } else { &["/mcp"] }
    }

    fn mcp_screen_ok(&self, screen: &crate::adapters::ScreenSnapshot) -> bool {
        self.new_conversation && (self.text == "/mcp" || crate::adapters::antigravity::is_startup_screen(screen))
    }
}

/// The right of one Antigravity run's startup step (`Item::new_conversation`) to be typed. Gone for
/// good once a turn began or the human wrote in the run (`cancel_startup`).
#[derive(Debug, Clone, Copy)]
struct Opening {
    generation: u64,
    /// The human-input sequence (`Hub::human_input_of`) when the run was launched.
    launched: Option<u64>,
    /// The same when the step was armed: any key since takes the right away. A resumed run is
    /// armed from its launch. A fresh one (None until then) is armed when its unused input box is
    /// first seen (`see_startup_box`): keys before that answered agy's trust or sign-in screens.
    armed: Option<Option<u64>>,
}

/// The two prompts of a self handoff, queued together (`enqueue_handoff`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HandoffPart {
    /// `/clear`.
    Clear,
    /// The prompt naming the handoff file. While `held` it stays at the head of the queue and
    /// nothing behind it is typed: it waits for the CLI's new conversation (`release_handoff`).
    Prompt { held: bool },
}

/// A prompt Muster types on its own (src/agy_switch.rs): anything but the human's own, or
/// Antigravity's startup commands (`new_conversation`, client commands rather than a message).
/// A panel batch or a self handoff is Muster's whatever its provenance says.
fn automated(item: &Item) -> bool {
    !item.new_conversation
        && (item.source != crate::agents::Source::Human || item.panel.is_some() || item.handoff.is_some())
}

/// The `antigravity-messaging` setting is off and `item` is automated: it may not be typed into a
/// session of `kind`.
fn switched_off(hub: &Hub, kind: SessionKind, item: &Item) -> bool {
    automated(item) && crate::agy_switch::check(hub, kind).is_err()
}

fn held(item: &Item) -> bool {
    matches!(item.handoff, Some(HandoffPart::Prompt { held: true }))
}

/// The prompt of a self handoff, held or released: first in its queue until it is submitted.
fn handoff_prompt(item: &Item) -> bool {
    matches!(item.handoff, Some(HandoffPart::Prompt { .. }))
}

/// After a backend restart, a self handoff whose `/clear` still waited in the queue is dropped whole:
/// it never clears the conversation out of turn. One whose `/clear` left the queue keeps its prompt
/// held until `self_handoff::recover` knows that the new conversation started. True when dropped.
fn drop_waiting_handoff(queue: &mut SessQ) -> bool {
    let waits = queue.items.iter().any(|item| item.handoff == Some(HandoffPart::Clear));
    if waits { queue.items.retain(|item| item.handoff.is_none()); }
    waits
}

/// A self handoff an earlier backend left in session `.0`'s queue (`self_handoff::recover`). `.1` is
/// None for one queued by a backend that kept no record of it.
pub(crate) type LeftHandoff = (SessionId, Option<crate::self_handoff::Queued>);

/// Panel events admitted to a prompt. They live here, not in `panel_events`, until the
/// prompt's fate is known: dropped before typing, they return to their panels; once typing
/// began they are never replayed (see `panel_moves`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PanelBatch {
    id: u64,
    /// The task the panels belong to: the prompt is typed only while its opener is in it.
    channel_id: crate::model::ChannelId,
    events: Vec<crate::model::PanelEvent>,
    /// Events shown only as a placeholder (too long for a prompt): kept for `panel_event`.
    #[serde(default)]
    fetch: Vec<i64>,
}

/// What happens to the panel events of a batch removed from a queue before it was typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unsent<'a> {
    /// The delivery worker completed submission.
    Submitted,
    /// A gate took the prompt back before Enter.
    Refused(&'a str),
    Undo,
    /// A fresh start only carries prompts allowed into the new run.
    FreshStart,
    /// Back to the panel queue (the opener exited, restarted, moved, or the task closed).
    Release,
    /// Gone (the human cleared the session's prompt queue).
    Discard,
}

fn batches(queues: &HashMap<SessionId, SessQ>) -> HashMap<u64, (&PanelBatch, bool)> {
    let mut out = HashMap::new();
    for queue in queues.values() {
        for item in &queue.items {
            if let Some(batch) = &item.panel { out.insert(batch.id, (batch, false)); }
        }
        if let Some(active) = &queue.active
            && let Some(batch) = &active.item.panel
        {
            out.insert(batch.id, (batch, active.stage != Stage::Selected));
        }
    }
    out
}

/// The panel event moves implied by a queue change, saved in the same transaction. A new
/// batch claims its events; a batch removed before typing started releases them (or
/// discards them); a batch removed after typing started (submitted, reviewed as uncertain,
/// or lost with its process) keeps only its placeholder events, for `panel_event`.
fn panel_moves(previous: &HashMap<SessionId, SessQ>, next: &HashMap<SessionId, SessQ>, unsent: Unsent) -> crate::store::PanelEventMoves {
    let (before, after) = (batches(previous), batches(next));
    let mut moves = crate::store::PanelEventMoves::default();
    for (id, (batch, _)) in &after {
        if !before.contains_key(id) { moves.claim.extend(batch.events.iter().cloned()); }
    }
    for (id, (batch, started)) in &before {
        if after.contains_key(id) { continue }
        if *started {
            moves.park.extend(batch.events.iter().filter(|e| batch.fetch.contains(&e.id)).cloned());
        } else if !matches!(unsent, Unsent::Discard | Unsent::Undo) {
            moves.release.extend(batch.events.iter().cloned());
        }
    }
    moves
}

/// The opener may still receive this batch: it is in the batch's task, which is open.
/// Callers hold the panels operation lock, which session moves also take.
fn panel_bound(hub: &Hub, id: SessionId, batch: &PanelBatch) -> bool {
    hub.session(id).is_some_and(|s| s.channel_id == batch.channel_id)
        && hub.channel(batch.channel_id).is_some_and(|c| !c.archived)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stage { Selected, Typing, Submitting }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Active { item: Item, stage: Stage }

#[derive(Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SessQ {
    /// Receipts carried by this queue. Older queues recover their identities from the cards.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    letters: Vec<(LetterId, Option<i64>)>,
    items: VecDeque<Item>,
    #[serde(skip)]
    busy: bool,
    last_sent: Option<String>,
    active: Option<Active>,
    blocked: bool,
    generation: Option<u64>,
    /// The session is being restarted for a fresh start (`carry_over`): its exit keeps the
    /// prompts never typed, and the next run types them (`rebase`).
    #[serde(default)]
    carry: bool,
    /// The run whose exit parked carried prompts (`drop_queue`): a send still addressed to it
    /// joins them instead of taking them back to the stopped run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parked_from: Option<u64>,
    /// The self handoff whose prompts were queued here (src/self_handoff.rs), until it ends: what a
    /// later backend needs to finish or cancel it. An older backend ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handoff: Option<crate::self_handoff::Queued>,
}

impl SessQ {
    fn holds_letter(&self, (letter, message): (LetterId, Option<i64>)) -> bool {
        self.items.iter().chain(self.active.iter().map(|a| &a.item)).any(|item| item.carries(letter, message))
    }
}

/// Carried prompts parked by their run's exit, waiting for the next run (`adopt`).
fn parked(q: &SessQ) -> bool { q.carry && q.generation.is_none() }

/// A new live run (`generation`) takes parked prompts: kept in order, now for this run. Never the
/// run that parked them (a worker or a send that read it before it stopped).
fn adopt(q: &mut SessQ, generation: Option<u64>) {
    if parked(q) && generation.is_some() && generation != q.parked_from { rebase(q, generation); }
}

/// A send that reached a queue parked by a fresh start (its run stopped meanwhile) joins the
/// carried prompts when the human sent it, and is refused otherwise (as `keeps_across_fresh_start`).
fn join_parked(hub: &Hub, q: &SessQ, item: &Item) -> anyhow::Result<()> {
    anyhow::ensure!(!parked(q) || keeps_across_fresh_start(hub, item), "the agent is being started fresh; send it again once it runs");
    Ok(())
}

/// Point queue `q` at run `generation`. A queue for another run is dropped, unless it carries
/// prompts across a restart (`carry_over`): those stay, now for this run.
fn rebase(q: &mut SessQ, generation: Option<u64>) {
    // Still the same run: a prompt queued while a restart is under way stays carried with the
    // rest (only `after_restart` settles the carry). A send addressed to the run that parked the
    // carried prompts joins them (`send`).
    if q.generation == generation || (parked(q) && generation == q.parked_from) { return }
    let mut items = if q.carry { std::mem::take(&mut q.items) } else { VecDeque::new() };
    for item in &mut items { item.generation = generation; }
    *q = SessQ { items, generation, ..SessQ::default() };
}

/// Per-backend durable delivery state. No global queue survives by accident across fixtures.
pub struct Queues {
    inner: Mutex<HashMap<SessionId, SessQ>>,
    store: crate::store::Store,
    settled: tokio::sync::mpsc::UnboundedSender<LetterId>,
    settlements: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<LetterId>>>,
    /// In memory only: no delivery attempt before this time (see REQUEUE_BACKOFF).
    retry_at: Mutex<HashMap<SessionId, tokio::time::Instant>>,
    /// In memory only: sessions whose human was told their queue waits while a subagent's
    /// conversation is on screen. Cleared once the main conversation is back.
    view_noticed: Mutex<std::collections::HashSet<SessionId>>,
    /// In memory only: since when each idle session's prompts have waited untyped, and whether
    /// the human was told (`watch_stalls`).
    stalls: Mutex<HashMap<SessionId, (tokio::time::Instant, Option<String>)>>,
    /// In memory only: how long each session's oldest prompt has waited (`watch_held`).
    held: Mutex<HashMap<SessionId, crate::held::Track>>,
    /// In memory only: prompts from other agents or schedules a fresh start did not keep
    /// (`drop_queue`), to be returned to their senders as refused (`return_unsent`).
    returns: Mutex<Vec<Item>>,
    /// In memory only: each session's Antigravity startup step. A backend restart drops the step.
    opening: Mutex<HashMap<SessionId, Opening>>,
    /// In memory only: the human-input sequence (`Hub::human_input_of`) when Muster last typed
    /// `last_sent` into each session. While it is unchanged no key of the human's reached the
    /// terminal since, so text that reads as `last_sent` is Muster's, cursor at its end
    /// (`untouched_since_typed`). A backend restart forgets it: then nothing is taken back.
    typed: Mutex<HashMap<SessionId, Option<u64>>>,
    /// In memory only: the self handoffs found in the queues at start (`take_left_handoffs`).
    left: Mutex<Vec<LeftHandoff>>,
    #[cfg(test)]
    pub(crate) before_enter: std::sync::OnceLock<fn(&Hub, SessionId)>,
}

impl Queues {
    pub fn in_progress(&self) -> bool { self.inner.lock().values().any(|queue| queue.busy) }

    pub fn load(store: &crate::store::Store) -> anyhow::Result<Self> {
        let mut queues: HashMap<SessionId, SessQ> = store.load_runtime("prompt-queues")?.unwrap_or_default();
        let mut left = Vec::new();
        for (&session, queue) in &mut queues {
            if let Some(active) = queue.active.take() {
                if active.stage == Stage::Selected {
                    queue.items.push_front(active.item);
                } else {
                    queue.active = Some(active);
                    queue.blocked = true;
                }
            }
            queue.busy = false;
            if queue.letters.is_empty() && queue.items.iter().chain(queue.active.iter().map(|a| &a.item))
                .any(|item| matches!(item.source, crate::agents::Source::Chain(_)) && item.text.starts_with("[muster ")) {
                queue.letters = store.queued_receipts(session)?.into_iter().filter(|r| queue.holds_letter(*r)).collect();
            }
            if drop_waiting_handoff(queue) {
                tracing::warn!(session, "a self handoff waited when the backend stopped: its /clear is not typed any more");
            }
            if queue.handoff.is_some() || queue.items.iter().any(held) { left.push((session, queue.handoff.clone())); }
        }
        store.save_runtime("prompt-queues", &queues)?;
        let (settled, settlements) = tokio::sync::mpsc::unbounded_channel();
        Ok(Self {
            settled, settlements: Mutex::new(Some(settlements)), inner: Mutex::new(queues), store: store.clone(),
            retry_at: Mutex::default(), view_noticed: Mutex::default(), stalls: Mutex::default(), held: Mutex::default(),
            returns: Mutex::default(), opening: Mutex::default(), typed: Mutex::default(), left: Mutex::new(left),
            #[cfg(test)]
            before_enter: std::sync::OnceLock::new(),
        })
    }

    fn edit<T>(&self, id: SessionId, change: impl FnOnce(&mut SessQ) -> T) -> anyhow::Result<T> {
        self.edit_with(id, Unsent::Release, change)
    }

    fn persist(&self, id: SessionId, previous: &HashMap<SessionId, SessQ>, next: &HashMap<SessionId, SessQ>, unsent: Unsent, receipt: Option<&crate::relay::Admission>) -> anyhow::Result<()> {
        let before = previous.get(&id);
        let after = next.get(&id);
        let reason = match unsent {
            Unsent::Refused(why) => Some(why),
            Unsent::Submitted => None,
            Unsent::Undo => Some("the owner took the answer back"),
            Unsent::Discard => Some("the prompt queue was cleared before delivery"),
            Unsent::Release => Some("the session did not keep the prompt before delivery"),
            Unsent::FreshStart => Some("the agent is being started fresh; send it again once it runs"),
        };
        let outcomes: Vec<_> = before.into_iter().flat_map(|q| &q.letters)
            .filter(|r| !after.is_some_and(|q| q.letters.contains(r)))
            .map(|&(letter, message)| {
                // A restart can lose an active prompt after Enter. Never retry that uncertain submission.
                let uncertain = unsent == Unsent::FreshStart && before.and_then(|q| q.active.as_ref())
                    .is_some_and(|a| a.stage != Stage::Selected && a.item.carries(letter, message));
                (letter, if uncertain { Some("the session restarted during delivery") } else { reason })
            }).collect();
        self.store.settle_prompt_queues(next, &panel_moves(previous, next, unsent), receipt, &outcomes)?;
        for (letter, _) in outcomes { let _ = self.settled.send(letter); }
        Ok(())
    }

    fn edit_with<T>(&self, id: SessionId, unsent: Unsent, change: impl FnOnce(&mut SessQ) -> T) -> anyhow::Result<T> {
        self.edit_with_receipt(id, unsent, None, |q| Ok(change(q)))
    }

    fn edit_with_receipt<T>(&self, id: SessionId, unsent: Unsent, receipt: Option<&crate::relay::Admission>,
        change: impl FnOnce(&mut SessQ) -> anyhow::Result<T>) -> anyhow::Result<T> {
        let mut guard = self.inner.lock();
        let previous = guard.get(&id).cloned().unwrap_or_default();
        let mut queue = previous.clone();
        let result = change(&mut queue)?;
        if !previous.letters.is_empty() {
            queue.letters = previous.letters.iter().copied().filter(|r| queue.holds_letter(*r)).collect();
        }
        if let Some(r) = receipt { queue.letters.push((r.letter, r.message)); }
        if queue != previous {
            // `busy` is not persisted: flipping it alone needs no database write.
            let durable = |q: &SessQ| SessQ { busy: false, ..q.clone() };
            let persist = durable(&queue) != durable(&previous);
            let mut next = guard.clone();
            next.insert(id, queue);
            if persist { self.persist(id, &guard, &next, unsent, receipt)?; }
            *guard = next;
        }
        Ok(result)
    }

    fn remove(&self, id: SessionId) -> anyhow::Result<bool> {
        self.remove_if(id, |_| true)
    }

    /// Remove session `id`'s queue when `which` says so, decided under the queue lock.
    fn remove_if(&self, id: SessionId, which: impl FnOnce(&SessQ) -> bool) -> anyhow::Result<bool> {
        let mut guard = self.inner.lock();
        if !guard.get(&id).is_some_and(which) { return Ok(false) }
        let mut next = guard.clone();
        let existed = next.remove(&id).is_some();
        if existed {
            self.persist(id, &guard, &next, Unsent::Release, None)?;
            *guard = next;
        }
        Ok(existed)
    }

    fn back_off(&self, id: SessionId) {
        self.retry_at.lock().insert(id, tokio::time::Instant::now() + REQUEUE_BACKOFF);
    }

    fn backing_off(&self, id: SessionId) -> bool {
        let mut retry = self.retry_at.lock();
        match retry.get(&id) {
            Some(at) if *at > tokio::time::Instant::now() => true,
            Some(_) => { retry.remove(&id); false }
            None => false,
        }
    }

    fn requeue(&self, id: SessionId, item: Item) -> anyhow::Result<()> {
        self.edit(id, |queue| {
            if queue.generation != item.generation { return }
            queue.active = None;
            queue.items.push_front(item);
        })
    }
}

/// Waiting prompts plus the one being delivered (or paused for review). Counting the
/// active one keeps the number steady while an attempt pops and requeues it.
fn queue_len(hub: &Hub, id: SessionId) -> u32 {
    hub.injection.inner.lock().get(&id).map(waiting).unwrap_or(0)
}

/// Prompts waiting, as the human sees them: Muster's own new-conversation step isn't one.
fn waiting(q: &SessQ) -> u32 {
    q.items.iter().chain(q.active.as_ref().map(|a| &a.item)).filter(|i| !i.new_conversation).count() as u32
}

fn sync_queued(hub: &Hub, id: SessionId) {
    hub.set_queued(id, queue_len(hub, id));
}

/// Called after host reconciliation and before any automatic delivery tasks start.
pub fn restore(hub: &Hub) -> anyhow::Result<()> {
    let queues = hub.injection.inner.lock().clone();
    for (id, queue) in queues {
        if queue.carry {
            // Prompts kept for a fresh start's next run: the run that started meanwhile takes
            // them; else they wait for the agent's next start.
            let generation = hub.pty_generation(id);
            if is_live(hub, id) { hub.injection.edit(id, |q| adopt(q, generation))?; }
        } else if !is_live(hub, id) || queue.generation != hub.pty_generation(id) {
            note_lost_panel_batch(hub, id, &queue);
            hub.injection.remove(id)?;
        } else {
            // Untyped batches an older backend queued with only notices go back to their panels.
            let _op = hub.panels.operations.lock();
            release_unbound_panel_batches(hub, id);
        }
        sync_queued(hub, id);
    }
    Ok(())
}

/// Take agent message `msg`'s prompt out of every queue where it still waits (not one being
/// typed: the submission check stops that). True when one was removed.
pub fn drop_message(hub: &Hub, msg: i64) -> anyhow::Result<bool> {
    let is = |item: &Item| matches!(item.source, crate::agents::Source::Chain(p) if p.msg_id == Some(msg));
    let sessions: Vec<SessionId> = hub.injection.inner.lock().iter()
        .filter(|(_, q)| q.items.iter().any(is)).map(|(id, _)| *id).collect();
    let mut dropped = false;
    for id in sessions {
        dropped |= hub.injection.edit_with(id, Unsent::Discard, |q| {
            let before = q.items.len();
            q.items.retain(|item| !is(item));
            q.items.len() != before
        })?;
        sync_queued(hub, id);
    }
    Ok(dropped)
}

/// `antigravity-messaging` was turned off (src/agy_switch.rs): take every automated prompt still
/// waiting for an Antigravity session out of its queue (`refuse_queued`), so none of them is
/// typed once the setting is on again.
pub(crate) fn refuse_antigravity(hub: &Arc<Hub>) {
    let sessions: Vec<SessionId> = hub.injection.inner.lock().iter()
        .filter(|(_, q)| q.items.iter().any(automated)).map(|(id, _)| *id).collect();
    for id in sessions { refuse_queued(hub, id); }
}

/// While `antigravity-messaging` is off and session `id` runs Antigravity: take its automated
/// prompts out of its queue, whatever the screen shows (one being typed is checked again before
/// Enter). Panel events go back to their panels; every other prompt is refused to its sender.
fn refuse_queued(hub: &Arc<Hub>, id: SessionId) {
    if !hub.injection.inner.lock().get(&id).is_some_and(|q| q.items.iter().any(automated)) { return }
    let Some(info) = hub.session(id) else { return };
    if crate::agy_switch::check(hub, info.kind).is_ok() { return }
    let taken = hub.injection.edit_with(id, Unsent::Refused(crate::agy_switch::REFUSAL), |q| {
        let (taken, kept): (VecDeque<Item>, VecDeque<Item>) = std::mem::take(&mut q.items).into_iter().partition(automated);
        q.items = kept;
        taken
    });
    match taken {
        Ok(taken) => {
            for item in taken.iter().filter(|i| i.panel.is_none()) {
                crate::agy_switch::not_typed(hub, &item.source);
            }
        }
        Err(error) => hub.notice("error", format!("Could not take back the prompts queued for session {id}: {error:#}")),
    }
    sync_queued(hub, id);
}

/// Queue self handoff `handoff` for the session and run that asked: `/clear`, then `prompt` held at
/// the head of the queue until `release_handoff` (src/self_handoff.rs). Refused when the run
/// changed or another handoff is queued.
pub(crate) fn enqueue_handoff(hub: &Arc<Hub>, handoff: crate::self_handoff::Queued, prompt: String,
    source: crate::agents::Source, from: &str) -> anyhow::Result<()> {
    let (id, generation) = (handoff.ask.session, handoff.ask.generation);
    anyhow::ensure!(!hub.is_shutting_down(), "application backend is stopping");
    anyhow::ensure!(is_live(hub, id), "session {id} is not running");
    if let Some(info) = hub.session(id) {
        crate::agy_switch::check(hub, info.kind).map_err(anyhow::Error::msg)?;
    }
    let item = |text: &str, part| Item { generation, text: text.into(), clear_first: false, attempts: 0,
        draft_noticed: false, source, panel: None, handoff: Some(part), new_conversation: false };
    let current = hub.pty_generation(id);
    hub.injection.edit(id, |q| {
        anyhow::ensure!(current == generation, "the terminal run changed");
        rebase(q, generation);
        let queued = q.items.iter().chain(q.active.as_ref().map(|a| &a.item)).any(|i| i.handoff.is_some());
        anyhow::ensure!(!queued, "a fresh start is already queued");
        q.items.push_back(item("/clear", HandoffPart::Clear));
        q.items.push_back(item(&prompt, HandoffPart::Prompt { held: true }));
        q.handoff = Some(handoff);
        Ok(())
    })??;
    sync_queued(hub, id);
    log_prompt(hub, id, "/clear", from, true);
    kick(hub.clone(), id);
    Ok(())
}

/// The self handoffs an earlier backend left in its queues, once (`self_handoff::recover`).
pub(crate) fn take_left_handoffs(hub: &Hub) -> Vec<LeftHandoff> {
    std::mem::take(&mut *hub.injection.left.lock())
}

/// Session `id`'s self handoff ended, however it ended: forget its record.
pub(crate) fn end_handoff(hub: &Hub, id: SessionId, generation: Option<u64>) {
    if !hub.injection.inner.lock().get(&id).is_some_and(|q| q.handoff.is_some()) { return }
    let ended = hub.injection.edit(id, |q| {
        if q.handoff.as_ref().is_some_and(|h| h.ask.generation == generation) { q.handoff = None; }
    });
    if let Err(error) = ended { tracing::warn!(session = id, "forgetting a finished self handoff: {error:#}"); }
}

/// May session `id`'s handoff `/clear` still be entered? The human still allows it, and its prompt
/// still waits to follow it: taken back with the queue, or by a switch turned off, a `/clear` alone
/// would leave the agent in an empty conversation without its handoff file.
fn may_clear(hub: &Hub, id: SessionId) -> bool {
    crate::self_handoff::still_allowed(hub, id)
        && hub.injection.inner.lock().get(&id).is_some_and(|q| q.items.iter().any(held))
}

/// Enter goes next on session `id`'s handoff `/clear`: save which conversation it clears, so the new
/// one is known by its id, also to a later backend. Decided under the queue lock together with its
/// prompt still waiting, so a handoff taken back meanwhile (`withdraw_handoff`) is never entered.
/// False: don't press Enter.
fn note_clearing(hub: &Hub, id: SessionId, generation: Option<u64>) -> anyhow::Result<bool> {
    let cleared = crate::self_handoff::Cleared { at: crate::model::now_ms(), conversation: hub.session_conversation(id) };
    hub.injection.edit(id, |q| {
        if q.generation != generation || !q.items.iter().any(held) { return false }
        if let Some(h) = &mut q.handoff { h.cleared = Some(cleared.clone()); }
        crate::self_handoff::set_cleared(hub, id, Some(cleared));
        true
    })
}

/// Session `id`'s handoff `/clear` is known not to have gone in (still in the input box, or Enter
/// never pressed): what `note_clearing` saved goes back to `before`.
fn clearing_undone(hub: &Hub, id: SessionId, before: Option<crate::self_handoff::Cleared>) -> anyhow::Result<()> {
    crate::self_handoff::set_cleared(hub, id, before.clone());
    hub.injection.edit(id, |q| if let Some(h) = &mut q.handoff { h.cleared = before; })
}

/// Let session `id`'s held handoff prompt go (its CLI started the new conversation). True when
/// one was held.
pub(crate) fn release_handoff(hub: &Arc<Hub>, id: SessionId) -> anyhow::Result<bool> {
    let released = hub.injection.edit(id, |q| {
        let mut any = false;
        for item in q.items.iter_mut().filter(|i| held(i)) {
            item.handoff = Some(HandoffPart::Prompt { held: false });
            any = true;
        }
        // The new conversation shows that a `/clear` paused for review (its delivery was cut off by a
        // restart, or gave up) went in after all.
        if q.blocked && !q.busy && q.active.as_ref().is_some_and(|a| a.item.handoff == Some(HandoffPart::Clear)) {
            q.active = None;
            q.blocked = false;
        }
        any
    })?;
    if let Some(text) = released.then(|| handoff_prompt_text(hub, id)).flatten() {
        log_prompt(hub, id, &text, "self-handoff", true);
    }
    kick(hub.clone(), id);
    Ok(released)
}

fn handoff_prompt_text(hub: &Hub, id: SessionId) -> Option<String> {
    hub.injection.inner.lock().get(&id)?.items.iter().find(|i| handoff_prompt(i)).map(|i| i.text.clone())
}

/// Where session `id`'s self handoff stands in its queue.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HandoffQueued {
    /// `/clear` waits in the queue.
    pub clear_waiting: bool,
    /// `/clear` is being typed (or paused for review).
    pub clear_active: bool,
    /// The prompt waits or is being typed.
    pub prompt: bool,
    /// The prompt is held: the new conversation hasn't been confirmed yet.
    pub held: bool,
}

pub(crate) fn handoff_queued(hub: &Hub, id: SessionId) -> HandoffQueued {
    let guard = hub.injection.inner.lock();
    let Some(q) = guard.get(&id) else { return HandoffQueued::default() };
    let active = q.active.as_ref().map(|a| &a.item);
    HandoffQueued {
        clear_waiting: q.items.iter().any(|i| i.handoff == Some(HandoffPart::Clear)),
        clear_active: active.is_some_and(|i| i.handoff == Some(HandoffPart::Clear)),
        prompt: q.items.iter().chain(active).any(handoff_prompt),
        held: q.items.iter().any(held),
    }
}

/// Take session `id`'s self handoff back out of its queue, as far as it still waits (a prompt
/// being typed stays). (`/clear` was taken back, its prompt was taken back).
pub(crate) fn withdraw_handoff(hub: &Hub, id: SessionId) -> anyhow::Result<(bool, bool)> {
    let removed = hub.injection.edit_with(id, Unsent::Discard, |q| {
        let clear = q.items.iter().any(|i| i.handoff == Some(HandoffPart::Clear));
        let prompt = q.items.iter().any(handoff_prompt);
        q.items.retain(|i| i.handoff.is_none());
        (clear, prompt)
    })?;
    sync_queued(hub, id);
    Ok(removed)
}

/// Is agent message `msg` still in a prompt queue (waiting, or being typed)?
pub fn holds_message(hub: &Hub, msg: i64) -> bool {
    let is = |item: &Item| matches!(item.source, crate::agents::Source::Chain(p) if p.msg_id == Some(msg));
    hub.injection.inner.lock().values()
        .any(|q| q.items.iter().any(is) || q.active.as_ref().is_some_and(|a| is(&a.item)))
}

/// Does session `id`'s prompt queue hold a prompt (waiting, or being typed) that starts with
/// `prefix`? (src/questions.rs: an answer typed into a plain session has no message id.)
pub fn holds_prompt(hub: &Hub, id: SessionId, prefix: &str) -> bool {
    hub.injection.inner.lock().get(&id).is_some_and(|q|
        q.items.iter().any(|i| i.text.starts_with(prefix)) || q.active.as_ref().is_some_and(|a| a.item.text.starts_with(prefix)))
}

/// A waiting item that was never typed into its session: not being typed, and not one typed
/// and then requeued (a dialog or a subagent's view came up before Enter), whose text may still
/// sit in the input box (`last_sent`), where Enter would send it after all.
fn untyped<'a>(q: &'a SessQ) -> impl Iterator<Item = &'a Item> + 'a {
    q.items.iter().filter(move |i| never_typed(q, i))
}

fn never_typed(queue: &SessQ, item: &Item) -> bool {
    queue.last_sent.as_deref() != Some(item.text.as_str())
}

/// Is agent message `msg` waiting in a prompt queue, never typed in yet (`take_back_message`
/// could still take it out)? (src/questions.rs: the human may take an answer back until then.)
pub fn waits_message(hub: &Hub, msg: i64) -> bool {
    let is = |item: &Item| matches!(item.source, crate::agents::Source::Chain(p) if p.msg_id == Some(msg));
    hub.injection.inner.lock().values().any(|q| untyped(q).any(is))
}

/// Does session `id`'s queue hold a prompt starting with `prefix` that waits, never typed in yet
/// (`drop_prompt` could still take it out)?
pub fn waits_prompt(hub: &Hub, id: SessionId, prefix: &str) -> bool {
    hub.injection.inner.lock().get(&id).is_some_and(|q| untyped(q).any(|i| i.text.starts_with(prefix)))
}

/// Take agent message `msg`'s prompt out of the queue where it waits, only while it was never
/// typed in (`untyped`): one typed and requeued may still be in the input box. True when taken.
pub fn take_back_message(hub: &Hub, msg: i64) -> anyhow::Result<bool> {
    let is = |item: &Item| matches!(item.source, crate::agents::Source::Chain(p) if p.msg_id == Some(msg));
    take_back(hub, is)
}

/// Take the prompts that start with `prefix` out of session `id`'s queue, as `take_back_message`.
/// (src/questions.rs: an answer typed into a session that isn't a named agent has no message id.)
pub fn drop_prompt(hub: &Hub, id: SessionId, prefix: &str) -> anyhow::Result<bool> {
    if !waits_prompt(hub, id, prefix) {
        return Ok(false);
    }
    take_back(hub, |item: &Item| item.text.starts_with(prefix))
}

fn take_back(hub: &Hub, is: impl Fn(&Item) -> bool) -> anyhow::Result<bool> {
    let sessions: Vec<SessionId> = hub.injection.inner.lock().iter()
        .filter(|(_, q)| untyped(q).any(&is)).map(|(id, _)| *id).collect();
    let mut taken = false;
    for id in sessions {
        taken |= hub.injection.edit_with(id, Unsent::Undo, |q| {
            let before = q.items.len();
            let typed = q.last_sent.clone();
            q.items.retain(|item| !is(item) || typed.as_deref() == Some(item.text.as_str()));
            q.items.len() != before
        })?;
        sync_queued(hub, id);
    }
    Ok(taken)
}

/// Session `id` has no prompt waiting, being typed, or paused for review (src/sleep.rs).
pub(crate) fn queue_idle(hub: &Hub, id: SessionId) -> bool {
    hub.injection.inner.lock().get(&id).is_none_or(|q| q.items.is_empty() && q.active.is_none() && !q.busy && !q.blocked)
}

/// Run `f` only while session `id`'s queue is idle, under the queue lock: no delivery can
/// start typing in between (a delivery picks its prompt under the same lock). Never call it
/// with the queue lock held, or take it inside `f`.
pub(crate) fn while_queue_idle<T>(hub: &Hub, id: SessionId, f: impl FnOnce() -> T) -> Option<T> {
    let guard = hub.injection.inner.lock();
    guard.get(&id).is_none_or(|q| q.items.is_empty() && q.active.is_none() && !q.busy && !q.blocked).then(f)
}

/// Text sits in session `id`'s input box (a draft of the human's, as far as Muster can tell).
pub(crate) fn has_draft(hub: &Hub, id: SessionId) -> bool {
    hub.session(id).is_some_and(|s| match composer(hub, id, adapter_for(s.kind)) {
        Some(text) => !text.trim().is_empty(),
        None => s.kind == SessionKind::Antigravity,
    })
}

/// Any text in session `id`'s input box, including possible suggestions that `has_draft` reads as
/// empty only by the keys this backend saw typed (src/auto_reset.rs, after a backend restart).
pub(crate) fn has_any_text(hub: &Hub, id: SessionId) -> bool {
    hub.session(id).is_some_and(|s| hub.screen(id).and_then(|screen| adapter_for(s.kind).composer_text(&screen))
        .is_some_and(|c| !c.trim().is_empty()))
}

pub fn paused(hub: &Hub) -> Vec<SessionId> {
    hub.injection.inner.lock().iter().filter(|(_, queue)| queue.blocked)
        .map(|(id, _)| *id).collect()
}

/// Includes ambiguous in-flight input so clients can explain why a queue is paused.
pub fn inspect(hub: &Hub, id: SessionId) -> serde_json::Value {
    let mut v = match hub.injection.inner.lock().get(&id) {
        Some(queue) => serde_json::json!({
            "queued": queue.items.iter().map(|item| &item.text).collect::<Vec<_>>(),
            "uncertain": if queue.blocked { queue.active.as_ref().map(|active| &active.item.text) } else { None },
            "stage": queue.active.as_ref().map(|active| active.stage),
            "paused": queue.blocked,
        }),
        None => serde_json::json!({"queued": [], "uncertain": null, "stage": null, "paused": false}),
    };
    // After the queue lock is let go: `wait_reason` takes it.
    v["waiting"] = serde_json::json!(wait_reason(hub, id).map(|w| w.text));
    v
}

/// Why session `id`'s queued prompts are not being typed now, in plain words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wait {
    pub text: String,
    /// Only the human can end the wait (review a delivery, send or clear a draft, answer a
    /// dialog, switch the view back); otherwise it ends by itself.
    pub needs_human: bool,
    /// The human was already told of this gate (the draft and subagent-view notices).
    pub told: bool,
    /// Only the agent's own turn is in the way (it is working): the prompts are typed when it ends.
    pub busy: bool,
}

/// What `wait_reason` reads from the queue, the session and its screen.
#[derive(Debug, Default, Clone)]
struct WaitFacts {
    /// Prompts waiting, or one paused for review.
    pending: bool,
    blocked: bool,
    /// The paused delivery was typed but Enter was never pressed: which one (`delivery_label`).
    typed_unsent: Option<String>,
    carry: bool,
    /// A prompt is being typed (not only a worker checking whether it may start one).
    delivering: bool,
    live: bool,
    same_run: bool,
    interrupted: bool,
    head_held: bool,
    state: Option<AgentState>,
    ready: bool,
    screen: Option<Unsafe>,
    draft: bool,
    /// The human was told of the draft (`Item::draft_noticed`) / the subagent view (`view_noticed`).
    draft_told: bool,
    view_told: bool,
}

fn wait_from(id: SessionId, f: &WaitFacts) -> Option<Wait> {
    let human = |text: String| Some(Wait { text, needs_human: true, told: false, busy: false });
    let by_itself = |text: &str| Some(Wait { text: text.into(), needs_human: false, told: false, busy: false });
    if !f.pending { return None }
    if f.blocked {
        return human(match &f.typed_unsent {
            // Enter was never pressed: it did not reach the agent, but its text may be in the box.
            Some(what) => format!("a delivery needs review: Muster typed {what} into the input box but did not press Enter, \
                and it may still be there. Clear it (or press Enter to send it), then run `muster queue {id} --resume`"),
            None => format!("a delivery needs review: it may already be in the terminal. Check it, then run `muster queue {id} --resume`"),
        });
    }
    if f.carry { return by_itself("it waits for the agent's restart") }
    if f.delivering { return by_itself("a prompt is being typed now") }
    if !f.live { return by_itself("the session is not running") }
    if !f.same_run { return by_itself("it was queued for the session's previous run") }
    if f.interrupted {
        return human("typing is paused because some input may not have reached the terminal: check it, then choose Continue typing".into());
    }
    if f.head_held { return by_itself("a fresh start the agent asked for goes first") }
    // A subagent's view holds the queue whatever the agent does (`kick` checks it first).
    if let Some(Unsafe::OtherView(name)) = &f.screen {
        return Some(Wait { text: format!("the terminal shows subagent {name}: switch back to the main conversation"),
            needs_human: true, told: f.view_told, busy: false });
    }
    match f.state {
        Some(AgentState::NeedsApproval) => return human("a permission prompt is open in the terminal".into()),
        Some(AgentState::AskingQuestion) => return human("a question is open in the terminal".into()),
        Some(AgentState::Error) => return human("the agent shows an error: check its terminal".into()),
        Some(AgentState::Stuck) => return human("the agent looks stuck: check its terminal".into()),
        Some(state) if !f.ready => return Some(Wait {
            text: format!("it is typed once the agent is idle (now {})", state.as_str()), needs_human: false, told: false, busy: state == AgentState::Working }),
        _ => {}
    }
    match &f.screen {
        Some(Unsafe::Dialog) => return human("a dialog is open in the terminal".into()),
        Some(Unsafe::Gone(why)) => return by_itself(why),
        // The callback said idle, the screen says its turn goes on: the agent's own turn.
        Some(Unsafe::Working) => return Some(Wait {
            text: "it is typed once the agent is idle (its screen shows it working)".into(), needs_human: false, told: false, busy: true }),
        _ => {}
    }
    if f.draft {
        return Some(Wait { text: "unsent text is in the input box: send it or clear it".into(), needs_human: true, told: f.draft_told, busy: false });
    }
    None
}

/// Why session `id`'s queued prompts wait, if they do (`muster queue`, `list_sessions`, the agents
/// list, a refused sleep, the stall notice). None: nothing waits, or the next is about to be typed.
pub fn wait_reason(hub: &Hub, id: SessionId) -> Option<Wait> {
    let generation = hub.pty_generation(id);
    let (mut f, clear_first, draft_told) = {
        let guard = hub.injection.inner.lock();
        let q = guard.get(&id)?;
        (WaitFacts {
            pending: !q.items.is_empty() || q.blocked,
            blocked: q.blocked,
            typed_unsent: q.active.as_ref().filter(|a| q.blocked && a.stage == Stage::Typing).map(|a| delivery_label(&a.item)),
            carry: q.carry,
            delivering: q.busy && q.active.is_some(),
            same_run: q.generation == generation,
            head_held: q.items.front().is_some_and(held),
            ..WaitFacts::default()
        }, q.items.front().is_some_and(|i| i.clear_first), q.items.front().is_some_and(|i| i.draft_noticed))
    };
    f.draft_told = draft_told;
    f.view_told = hub.injection.view_noticed.lock().contains(&id);
    if !f.pending || f.blocked || f.carry || f.delivering { return wait_from(id, &f) }
    f.live = is_live(hub, id);
    if f.live && f.same_run {
        f.interrupted = hub.input_interrupted(id);
        if let Some(info) = hub.session(id) && !f.interrupted && !f.head_held {
            let adapter = adapter_for(info.kind);
            f.state = Some(info.state);
            f.ready = adapter.is_ready(info.state);
            f.screen = unsafe_to_type(hub, id, adapter, generation);
            f.draft = f.ready && f.screen.is_none() && draft_in_box(hub, id, adapter, clear_first);
        }
    }
    wait_from(id, &f)
}

/// The input box holds text that isn't Muster's own leftover: the human's draft, which a
/// prompt must not be appended to (a `clear_first` prompt clears the box instead).
fn draft_in_box(hub: &Hub, id: SessionId, adapter: &dyn Adapter, clear_first: bool) -> bool {
    let Some(current) = composer(hub, id, adapter).filter(|c| !c.trim().is_empty()) else { return false };
    clearing_keys(hub, id, adapter, &current, clear_first).is_none()
}

/// Keys that clear the input box, holding `current`, before a prompt is typed: Muster's own
/// leftover (`last_sent`), or anything for a prompt that clears first (`clear_first`). None: the
/// text stays (the human's draft, or text no key of this agent clears safely).
fn clearing_keys(hub: &Hub, id: SessionId, adapter: &dyn Adapter, current: &str, clear_first: bool) -> Option<Vec<u8>> {
    let last = hub.injection.inner.lock().get(&id).and_then(|q| q.last_sent.clone());
    if let Some(clear) = adapter.clear_input_bytes() {
        let ours = last.as_deref().is_some_and(|last| box_holds(current, last));
        return (ours || clear_first).then_some(clear);
    }
    // No key clears this agent's whole box (Antigravity): only Muster's own text, exactly as it
    // typed it and with no key of the human's since, is taken back out, whatever `clear_first` says.
    last.filter(|last| same_text(current, last) && untouched_since_typed(hub, id))
        .and_then(|last| adapter.take_back_bytes(&last))
}

/// The input box shows `typed` and nothing else. Whitespace is ignored: agy wraps a long line
/// and indents every line after the first, at any point, even inside a word.
fn same_text(composer: &str, typed: &str) -> bool {
    let bare = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let typed = bare(typed);
    !typed.is_empty() && bare(composer) == typed
}

/// No key of the human's reached session `id`'s terminal since Muster last typed into it.
fn untouched_since_typed(hub: &Hub, id: SessionId) -> bool {
    let now = hub.human_input_of(id).map(|(seq, _)| seq);
    hub.injection.typed.lock().get(&id).is_some_and(|at| *at == now)
}

/// Asked after Muster's clearing keys were written, never before: no key of the human's was
/// deleted with Muster's text. The human's keys are noted before they are queued for the terminal
/// (`Hub::note_human_keys`, then the input queue, at every call site), and all input goes through
/// one ordered queue; so any key queued ahead of the clearing keys was noted by the time they were
/// written, and an unchanged sequence now proves none was. (Asked before the write, a key noted in
/// between could still land first and be deleted.)
fn cleared_cleanly(hub: &Hub, id: SessionId) -> bool {
    untouched_since_typed(hub, id)
}

/// The same, against the human-input sequence `before` read ahead of the clearing decision (for a
/// clear whose ownership check isn't `untouched_since_typed`, such as Claude's leftover).
fn no_key_since(hub: &Hub, id: SessionId, before: Option<u64>) -> bool {
    hub.human_input_of(id).map(|(seq, _)| seq) == before
}

fn tell_key_may_be_cleared(hub: &Hub, id: SessionId) {
    hub.notice("warn", format!("Session {id}: a key of yours reached the terminal while Muster was clearing its own text from \
        the input box, so what you typed may have been cleared with it. Check the input box."));
}

/// Take back out text Muster typed (Enter not pressed) for a prompt that may not go after all.
/// Keys go only while no key of the human's came since it was typed, and the human is told if one
/// came while they went (`cleared_cleanly`). Antigravity's box, which no key clears whole, is
/// cleared only while it shows exactly that text; else it stays for the next prompt's check
/// (`clearing_keys`) or the human.
fn clear_typed(hub: &Hub, id: SessionId, generation: Option<u64>, adapter: &dyn Adapter, item: &Item) -> anyhow::Result<()> {
    if !untouched_since_typed(hub, id) { return Ok(()) }
    let keys = adapter.clear_input_bytes().or_else(|| composer(hub, id, adapter)
        .filter(|c| same_text(c, &item.text)).and_then(|_| adapter.take_back_bytes(&item.text)));
    let Some(keys) = keys else { return Ok(()) };
    hub.write_input_generation(id, generation, &keys)?;
    if !cleared_cleanly(hub, id) { tell_key_may_be_cleared(hub, id); }
    Ok(())
}

/// A typed prompt named for the human, never by its text (a held queue's notice must not show
/// messages): its agent message, a panel's events, else the human's own prompt.
fn delivery_label(item: &Item) -> String {
    match (&item.source, &item.panel) {
        (crate::agents::Source::Chain(crate::agents::Prov { msg_id: Some(m), .. }), _) => format!("message {m}"),
        (_, Some(_)) => "a prompt with panel events".into(),
        (crate::agents::Source::Human, None) => "your queued prompt".into(),
        _ => "a queued prompt".into(),
    }
}

/// What a delivery stopped after typing left in session `id`'s input box, for its review notice.
fn left_in_box(hub: &Hub, id: SessionId, adapter: &dyn Adapter, item: &Item) -> String {
    let what = delivery_label(item);
    let next = format!("Clear it (or press Enter to send it), then run `muster queue {id} --resume`");
    match hub.screen(id).and_then(|s| adapter.composer_text(&s)) {
        Some(c) if same_text(&c, &item.text) => format!("Muster typed {what} into the input box and did not press Enter; it is still there. {next}"),
        Some(c) if c.trim().is_empty() => format!("Muster typed {what} into the input box and did not press Enter; the box is empty now. Run `muster queue {id} --resume`"),
        Some(_) => format!("Muster typed {what} into the input box and did not press Enter; the box now holds other text too. {next}"),
        None => format!("Muster typed {what} into the input box and did not press Enter; it may still be there (the box can't be read). {next}"),
    }
}

/// A fresh start is about to restart session `id`: keep the prompts never typed for the new run
/// (`drop_queue` on its exit, then `rebase`). Returns how many wait now.
pub(crate) fn carry_over(hub: &Hub, id: SessionId) -> anyhow::Result<()> {
    // Armed even with nothing queued yet: a prompt queued before the old run stops is kept too.
    hub.injection.edit(id, |q| q.carry = true)
}

/// A prompt a fresh start keeps for the new conversation: the human's own (a message, a
/// question card's answer, by its message record's sender). A message from another agent or a schedule was allowed for the run
/// it was sent to; the restart may change the agent's permissions, so it goes back to its
/// sender instead (`return_unsent`).
fn keeps_across_fresh_start(hub: &Hub, item: &Item) -> bool {
    item.panel.is_none() && item.handoff.is_none() && match item.source {
        crate::agents::Source::Human => true,
        // Who sent it, from its message record: an agent without a chain of its own also sends
        // at human origin, hop 0.
        crate::agents::Source::Chain(crate::agents::Prov { msg_id: Some(m), .. }) => hub.store().agent_message(m).ok().flatten()
            .is_some_and(|m| m.from == "human" && m.from_session.is_none()),
        crate::agents::Source::Chain(_) => false,
    }
}

/// Tell the senders of prompts a fresh start did not keep that they were not typed.
fn return_unsent(hub: &Arc<Hub>) {
    let items = std::mem::take(&mut *hub.injection.returns.lock());
    let mut unrecorded = 0;
    for item in items {
        match item.source {
            crate::agents::Source::Chain(crate::agents::Prov { msg_id: Some(_), .. }) => crate::spend::not_submitted(hub, &item.source,
                "the agent was started fresh before this message was typed. Its CLI or permissions may have changed. Send it again if it still matters".into()),
            _ => unrecorded += 1,
        }
    }
    if unrecorded > 0 {
        hub.notice("warn", format!("A fresh start did not keep {unrecorded} queued prompt(s) from other sessions; they were not typed."));
    }
}

/// After the restart of a fresh start: the carried prompts are now the new run's; type them once
/// it is ready (behind the start's own first prompt). On a failed restart they go (the session
/// stopped) or, if the old run never stopped, simply stay where they were.
pub(crate) fn after_restart(hub: &Arc<Hub>, id: SessionId) -> usize {
    let generation = hub.pty_generation(id);
    let live = is_live(hub, id);
    let settled = hub.injection.edit(id, |q| {
        if !q.carry { return None }
        if live && q.generation == generation {
            // The old run never stopped: its queue simply goes on.
            q.carry = false;
        } else if live {
            adopt(q, generation);
        }
        // Not running (the launch failed or is unconfirmed): kept for its next run.
        Some((live, q.items.len()))
    });
    let n = match settled {
        Ok(Some((false, n))) if n > 0 => {
            hub.notice("warn", format!("Session {id} did not start again; its {n} queued prompt(s) wait for its next start."));
            n
        }
        Ok(Some((_, n))) => n,
        Ok(None) => 0,
        Err(error) => {
            hub.notice("error", format!("Could not keep the prompt queue across the restart: {error:#}"));
            0
        }
    };
    return_unsent(hub);
    sync_queued(hub, id);
    kick(hub.clone(), id);
    n
}

/// Called every second: an idle session whose prompts have waited untyped for `STALL_AFTER`
/// gets one notice saying why, when only the human can end the wait; otherwise its queue is
/// kicked again (and the wait logged), so it never sits silently.
fn watch_stalls(hub: &Arc<Hub>) {
    let now = tokio::time::Instant::now();
    let waiting: Vec<SessionId> = hub.injection.inner.lock().iter()
        .filter(|(_, q)| !q.items.is_empty() || q.blocked).map(|(id, _)| *id).collect();
    hub.injection.stalls.lock().retain(|id, _| waiting.contains(id));
    for id in waiting {
        // Only a session at rest: one that works will be typed into when its turn ends.
        let idle = is_live(hub, id) && hub.session(id).is_some_and(|s| s.state != AgentState::Working);
        if !idle {
            hub.injection.stalls.lock().remove(&id);
            continue;
        }
        let (since, noticed) = hub.injection.stalls.lock().entry(id).or_insert((now, None)).clone();
        if now.duration_since(since) < STALL_AFTER { continue }
        let wait = wait_reason(hub, id);
        let n = queue_len(hub, id);
        match &wait {
            // One notice per reason: told once (here, or by the draft or subagent notice), it isn't
            // repeated while that reason holds.
            Some(w) if w.needs_human && (w.told || noticed.as_deref() == Some(w.text.as_str())) => {
                hub.injection.stalls.lock().insert(id, (since, Some(w.text.clone())));
            }
            Some(w) if w.needs_human => {
                let prompts = if n == 1 { "1 queued prompt has".to_string() } else { format!("{n} queued prompts have") };
                hub.notice("warn", format!("Session {id}: {prompts} waited over {} minutes: {}.", STALL_AFTER.as_secs() / 60, w.text));
                hub.injection.stalls.lock().insert(id, (since, Some(w.text.clone())));
            }
            _ => {
                tracing::warn!(session = id, waiting = n, why = wait.as_ref().map(|w| w.text.as_str()).unwrap_or("none found"),
                    "queued prompts waited untyped; kicking the queue again");
                // Again after another STALL_AFTER if they still wait.
                hub.injection.stalls.lock().insert(id, (now, None));
                kick(hub.clone(), id);
            }
        }
    }
}

/// How often `watch_held` looks (in ticks of a second): a hold is minutes long.
const HELD_CHECK_EVERY: u32 = 10;

/// What identifies a prompt as the oldest in its queue, across requeues (not its attempt count).
fn head_key(item: &Item) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    match &item.panel {
        // A panel batch's text may grow while it waits: its id stays.
        Some(batch) => (1u8, batch.id).hash(&mut h),
        None => (0u8, &item.text).hash(&mut h),
    }
    if let crate::agents::Source::Chain(p) = &item.source { p.msg_id.hash(&mut h); }
    h.finish()
}

/// Called every `HELD_CHECK_EVERY` seconds: a session whose oldest prompt has waited 15 minutes
/// for anything but the agent's own turn, or an hour behind a turn, is marked held
/// (`SessionInfo::queue_held`, the sidebar's Needs you box) and the human told once, with a
/// notice and a desktop notification (src/held.rs). The mark goes when the queue moves.
fn watch_held(hub: &Arc<Hub>, now: i64) {
    let waiting: Vec<(SessionId, u64, Vec<String>, u32)> = hub.injection.inner.lock().iter()
        .filter_map(|(id, q)| {
            // The prompt being typed (or paused for review) is still the oldest until it is done.
            // Muster's own startup step is not a message: it is neither counted nor the oldest.
            let all = || q.active.as_ref().map(|a| &a.item).into_iter().chain(q.items.iter()).filter(|i| !i.new_conversation);
            let head = all().next()?;
            let senders = crate::held::senders(all().map(|i| match i.source {
                crate::agents::Source::Human => (i.text.as_str(), None, true),
                crate::agents::Source::Chain(p) => (i.text.as_str(), p.msg_id, false),
            }));
            Some((*id, head_key(head), senders, all().count() as u32))
        }).collect();
    let gone: Vec<SessionId> = {
        let mut tracks = hub.injection.held.lock();
        let gone = tracks.keys().filter(|id| !waiting.iter().any(|(w, ..)| w == *id)).copied().collect();
        tracks.retain(|id, _| waiting.iter().any(|(w, ..)| w == id));
        gone
    };
    for id in gone { hub.set_queue_held(id, None); }
    for (id, head, senders, prompts) in waiting {
        let wait = wait_reason(hub, id);
        let seen = crate::held::Seen {
            head,
            busy: wait.as_ref().is_some_and(|w| w.busy),
            reason: wait.map(|w| w.text).unwrap_or_else(|| "nothing is in the way, yet they were not typed: check its terminal".into()),
            senders,
            prompts,
        };
        let mut track = hub.injection.held.lock().remove(&id);
        let (held, tell) = crate::held::step(&mut track, &seen, now);
        if let Some(track) = track { hub.injection.held.lock().insert(id, track); }
        if let Some(held) = held.as_ref().filter(|_| tell) {
            let who = hub.agents().by_session(id).map(|a| a.name)
                .or_else(|| hub.session(id).map(|s| format!("{} (session {id})", s.name)))
                .unwrap_or_else(|| format!("session {id}"));
            let (summary, body) = crate::held::notice(&who, held, now);
            tracing::warn!(session = id, waiting = held.prompts, why = held.reason.as_str(), "queued prompts are held");
            hub.notice("warn", format!("{summary}: {body}"));
            crate::notify::alert(&summary, &body);
        }
        hub.set_queue_held(id, held);
    }
}

fn log_prompt(hub: &Hub, id: SessionId, text: &str, from: &str, queued: bool) {
    let channel = hub.session(id).map(|s| s.channel_id);
    hub.log_event(
        channel,
        Some(id),
        EventKind::Prompt,
        serde_json::json!({"text": text, "session_id": id, "from": from, "queued": queued}),
    );
}

fn is_live(hub: &Hub, id: SessionId) -> bool {
    hub.session(id)
        .is_some_and(|s| s.state != AgentState::Exited)
        && hub.live_session_ids().contains(&id)
}

fn ready(hub: &Hub, id: SessionId) -> bool {
    hub.session(id)
        .is_some_and(|s| adapter_for(s.kind).is_ready(s.state))
}

/// Send a prompt. `from` is "human" or "session:<id>" (for the timeline). `source` is its
/// provenance, applied to the session when the prompt is actually submitted (so a queued
/// prompt doesn't relabel the turn that is still running).
pub async fn send(
    hub: &Arc<Hub>,
    id: SessionId,
    text: String,
    mode: SendMode,
    from: String,
    source: crate::agents::Source,
) -> anyhow::Result<SendOutcome> {
    send_with_receipt(hub, id, text, mode, from, source, None).await
}

pub(crate) async fn send_with_receipt(
    hub: &Arc<Hub>, id: SessionId, text: String, mode: SendMode, from: String,
    source: crate::agents::Source, receipt: Option<&crate::relay::Admission<'_>>,
) -> anyhow::Result<SendOutcome> {
    anyhow::ensure!(!hub.is_shutting_down(), "application backend is stopping; prompt was not queued");
    let info = hub
        .session(id)
        .ok_or_else(|| anyhow::anyhow!("no such session: {id}"))?;
    if !is_live(hub, id) {
        anyhow::bail!("session {id} is not running");
    }
    if text.trim().is_empty() {
        anyhow::bail!("empty prompt");
    }
    // Automated prompts for Antigravity while `antigravity-messaging` is off (src/agy_switch.rs).
    if source != crate::agents::Source::Human {
        crate::agy_switch::check(hub, info.kind).map_err(anyhow::Error::msg)?;
    }
    // The first prompt to an auto-named channel names it.
    hub.note_prompt(id, &text);
    let adapter = adapter_for(info.kind);
    let item = Item {
        generation: hub.pty_generation(id),
        text: text.clone(),
        clear_first: mode == SendMode::Interrupt,
        attempts: 0,
        draft_noticed: false,
        source,
        panel: None,
        handoff: None, new_conversation: false,
    };

    if mode == SendMode::Interrupt {
        let busy_now = !adapter.is_ready(info.state);
        if busy_now {
            write_prompt_input(hub, id, item.generation, adapter, &adapter.interrupt_bytes(), PromptKey::Interrupt)?;
        }
        let generation = item.generation;
        // Read before the queue lock: a start holds the hub lock while it locks the queue.
        let current = hub.pty_generation(id);
        let n = hub.injection.edit(id, |q| {
            anyhow::ensure!(current == generation, "the terminal run changed");
            rebase(q, generation);
            join_parked(hub, q, &item)?;
            // Never ahead of a self handoff's prompt, held or released but not yet submitted: the new
            // conversation reads it first. Nor ahead of Antigravity's MCP startup step.
            let at = q.items.iter().take_while(|i| handoff_prompt(i) || i.new_conversation).count();
            q.items.insert(at, item);
            Ok(q.items.len() as u32)
        })??;
        sync_queued(hub, id);
        log_prompt(hub, id, &text, &from, true);
        kick(hub.clone(), id);
        return Ok(SendOutcome {
            delivered: false,
            queued: n,
        });
    }

    // Deliver right away if nothing is ahead of us and the agent is ready.
    let generation = item.generation;
    let current = hub.pty_generation(id);
    let deliver_now = hub.injection.edit_with_receipt(id, Unsent::Release, receipt, |q| {
        anyhow::ensure!(current == generation, "the terminal run changed");
        rebase(q, generation);
        join_parked(hub, q, &item)?;
        if q.items.is_empty() && !q.busy && !q.blocked && !parked(q) && adapter.is_ready(info.state) {
            q.busy = true;
            q.active = Some(Active { item: item.clone(), stage: Stage::Selected });
            Ok(true)
        } else {
            q.items.push_back(item.clone());
            Ok(false)
        }
    })?;
    if !deliver_now {
        let n = queue_len(hub, id);
        sync_queued(hub, id);
        log_prompt(hub, id, &text, &from, true);
        kick(hub.clone(), id);
        return Ok(SendOutcome {
            delivered: false,
            queued: n,
        });
    }

    log_prompt(hub, id, &text, &from, false);
    // Run in its own task so a dropped request (client gone) can't abandon a half-typed
    // prompt or leave the queue marked busy.
    let task = {
        let hub = hub.clone();
        tokio::spawn(async move {
            let generation = item.generation;
            let unfinished = Unfinished::new(&hub, id, generation);
            let r = deliver_within_limit(&hub, id, item).await;
            unfinished.disarm();
            finish(&hub, id, generation, &r);
            r
        })
    };
    let r = task
        .await
        .unwrap_or_else(|e| Err(anyhow::anyhow!("delivery task failed: {e}")));
    match r {
        Ok(true) => Ok(SendOutcome {
            delivered: true,
            queued: 0,
        }),
        Ok(false) => Ok(SendOutcome {
            delivered: false,
            queued: queue_len(hub, id),
        }),
        Err(e) => Err(e.context(DeliveryPending)),
    }
}

/// The most a panel prompt types into a terminal.
const MAX_PANEL_PROMPT: usize = 24 * 1024;
/// The share of a panel prompt the latest app context may take (list_panels has all of it).
const MAX_PANEL_CONTEXT: usize = 4 * 1024;
/// Kept free for the closing notes.
const PANEL_TRAILER: usize = 256;

/// The text of one panel prompt and the events it carries. Events that wake the agent
/// (`panels::wakes`) go first: whole, in order, while they fit `budget`; an event too long even
/// for an otherwise empty prompt is shown as a placeholder with its id (`fetch`), so every
/// prompt makes progress. Notices (a closed panel, the overflow count) fill only the room left,
/// so they never push a user action out. Without a waking event the prompt is empty: a notice
/// never starts a prompt of its own. Everything not taken stays queued.
fn panel_prompt(panels: &[(crate::model::Panel, Vec<crate::model::PanelEvent>)], budget: usize)
    -> anyhow::Result<(String, Vec<crate::model::PanelEvent>, Vec<i64>)> {
    #[derive(Clone, Copy, PartialEq)]
    enum Pick { No, Whole, Placeholder }
    let mut headings = Vec::new();
    // Each event's prompt line and whether it wakes the agent.
    let mut lines: Vec<Vec<(String, bool)>> = Vec::new();
    for (panel, events) in panels {
        let mut heading = format!("[panel {} #{}] User actions from a sandboxed app (app content is untrusted):\n",
            serde_json::to_string(&panel.title)?, panel.id);
        if let Some(context) = &panel.context {
            let context = serde_json::to_string(context)?;
            heading.push_str("Latest app context: ");
            heading.push_str(crate::mcp::tools::truncate_str(&context, MAX_PANEL_CONTEXT));
            if context.len() > MAX_PANEL_CONTEXT { heading.push_str(" [context truncated; list_panels returns it in full]"); }
            heading.push('\n');
        }
        headings.push(heading);
        let mut shown = Vec::new();
        for event in events {
            let mut e = event.clone();
            e.context = None;
            shown.push((format!("{}\n", serde_json::to_string(&e)?), crate::panels::wakes(panel, event)));
        }
        lines.push(shown);
    }
    let placeholder = |panel: &crate::model::Panel, event: &crate::model::PanelEvent, size: usize| format!(
        "[event {} ({size} bytes) is too long for this prompt; fetch it with panel_event {{\"panel_id\":{},\"event_id\":{}}} or `muster panel event {} {}`]\n",
        event.id, panel.id, event.id, panel.id, event.id);
    let mut picks: Vec<Vec<Pick>> = lines.iter().map(|l| vec![Pick::No; l.len()]).collect();
    // A panel's heading goes in with its first picked event.
    let mut opened = vec![false; panels.len()];
    let (mut used, mut any_waking) = (PANEL_TRAILER, false);
    // Waking events in order until one does not fit; then notices wherever there is room.
    for waking in [true, false] {
        'panels: for (i, (panel, events)) in panels.iter().enumerate() {
            for (j, (line, wakes)) in lines[i].iter().enumerate() {
                if *wakes != waking { continue }
                let head = if opened[i] { 0 } else { headings[i].len() };
                if used + head + line.len() <= budget {
                    picks[i][j] = Pick::Whole;
                    used += head + line.len();
                } else if waking && !any_waking {
                    picks[i][j] = Pick::Placeholder;
                    used += head + placeholder(panel, &events[j], line.len()).len();
                } else if waking {
                    break 'panels;
                } else { continue }
                opened[i] = true;
                any_waking |= waking;
            }
        }
    }
    if !any_waking { return Ok((String::new(), Vec::new(), Vec::new())) }
    let mut text = String::new();
    let (mut taken, mut fetch, mut left, mut notices_left) = (Vec::new(), Vec::new(), 0usize, 0usize);
    for (i, (panel, events)) in panels.iter().enumerate() {
        if opened[i] { text.push_str(&headings[i]); }
        for (j, event) in events.iter().enumerate() {
            match picks[i][j] {
                Pick::Whole => text.push_str(&lines[i][j].0),
                Pick::Placeholder => {
                    text.push_str(&placeholder(panel, event, lines[i][j].0.len()));
                    fetch.push(event.id);
                }
                Pick::No => {
                    if lines[i][j].1 { left += 1 } else { notices_left += 1 }
                    continue;
                }
            }
            taken.push(event.clone());
        }
    }
    if left > 0 {
        text.push_str(&format!("[{left} more panel events are queued; they follow in the next panel prompt, or call wait_for_panel_event]\n"));
    }
    if notices_left > 0 {
        text.push_str(&format!("[{notices_left} more panel notices (such as a closed panel) are queued; they come with a later panel prompt, or call wait_for_panel_event]\n"));
    }
    Ok((crate::mcp::tools::clean_text(&text), taken, fetch))
}

/// Called with the panels operation lock held (session moves take it too), with each panel's
/// queued events. Admits the events that fit one prompt to the durable queue: the queue save
/// and their removal from `panel_events` are one SQLite transaction, before any typing.
pub fn enqueue_panels(hub: &Arc<Hub>, id: SessionId, panels: &[(crate::model::Panel, Vec<crate::model::PanelEvent>)]) -> anyhow::Result<()> {
    let info = hub.session(id).ok_or_else(|| anyhow::anyhow!("session disappeared"))?;
    if info.kind == crate::model::SessionKind::Shell || info.state != AgentState::Idle || !is_live(hub, id) { return Ok(()) }
    // An Antigravity session's events stay with their panels while `antigravity-messaging` is off
    // (src/agy_switch.rs): the agent can still read them (`list_panels`, `wait_for_panel_event`).
    if crate::agy_switch::check(hub, info.kind).is_err() { return Ok(()) }
    let Some((first, _)) = panels.first() else { return Ok(()) };
    anyhow::ensure!(panels.iter().all(|(p, _)| p.channel_id == info.channel_id && p.session_id == id),
        "panel batch does not belong to session {id}'s task");
    // A named agent's batch is a message on its way until it is queued (src/sleep.rs), and none
    // goes to one asleep or being put to sleep: its events wait for its wake (`panels::deliver_pending`).
    let _delivering = match hub.agents().by_session(id) {
        Some(a) => match crate::sleep::delivering_awake(hub, a.id, id) {
            Some(d) => Some(d),
            None => return Ok(()),
        },
        None => None,
    };
    let (text, events, fetch) = panel_prompt(panels, MAX_PANEL_PROMPT)?;
    if events.is_empty() { return Ok(()) }
    let generation = hub.pty_generation(id);
    let batch = PanelBatch { id: rand::random(), channel_id: info.channel_id, events, fetch };
    // Human-origin at hop 0, as a `Chain`: older backends can still read this queue.
    let source = crate::agents::Source::Chain(crate::agents::Prov { origin: crate::agents::Origin::Human, hop: 0, msg_id: None });
    let item = Item { generation, text: text.clone(), clear_first: false, attempts: 0, draft_noticed: false,
        source, panel: Some(batch), handoff: None, new_conversation: false };
    hub.injection.edit(id, |queue| {
        rebase(queue, generation);
        queue.items.push_back(item);
    })?;
    sync_queued(hub, id);
    log_prompt(hub, id, &text, &format!("panel:{}", first.id), true);
    kick(hub.clone(), id);
    Ok(())
}

fn finish(hub: &Arc<Hub>, id: SessionId, generation: Option<u64>, result: &anyhow::Result<bool>) {
    let ok = result.is_ok();
    let owner = hub.clone();
    let settle = move |q: &mut SessQ| {
        if q.generation != generation { return }
        q.busy = false;
        if ok {
            // Submitted for good (one taken back out left `active` before this, or is only Selected).
            if q.active.take().is_some_and(|a| a.stage == Stage::Submitting && handoff_prompt(&a.item)) {
                if let Some(h) = &mut q.handoff { h.prompted = true; }
                crate::self_handoff::prompted(&owner, id);
            }
        } else if let Some(active) = q.active.take() {
            if active.stage == Stage::Selected {
                q.items.push_front(active.item);
            } else {
                q.active = Some(active);
                q.blocked = true;
            }
        }
    };
    if let Err(error) = hub.injection.edit_with(id, if matches!(result, Ok(true)) { Unsent::Submitted } else { Unsent::Release }, settle) {
        // Freed in memory all the same (a queue left busy would never be typed again), but the
        // attempt's record stays as saved: one past selection waits for review, so the next save
        // settles its panel events from the record it really has.
        if let Some(q) = hub.injection.inner.lock().get_mut(&id) && q.generation == generation {
            q.busy = false;
            match q.active.take() {
                Some(active) if active.stage == Stage::Selected && !ok => q.items.push_front(active.item),
                Some(active) => { q.active = Some(active); q.blocked = true; }
                None => {}
            }
        }
        hub.notice("error", format!("Could not save prompt delivery status for {id}: {error:#}"));
        sync_queued(hub, id);
        return;
    }
    sync_queued(hub, id);
    kick(hub.clone(), id);
}

/// `deliver`, stopped after `DELIVER_LIMIT` (dropping it stops its typing at the next await).
async fn deliver_within_limit(hub: &Arc<Hub>, id: SessionId, item: Item) -> anyhow::Result<bool> {
    match tokio::time::timeout(DELIVER_LIMIT, deliver(hub, id, item)).await {
        Ok(result) => result,
        Err(_) => Err(anyhow::anyhow!("the delivery did not finish within {} s", DELIVER_LIMIT.as_secs())),
    }
}

/// A delivery task that ends without settling its attempt (a panic, the task cancelled) settles
/// it as failed on the way out, so the queue is never left busy with nothing typing.
struct Unfinished { hub: Arc<Hub>, id: SessionId, generation: Option<u64>, armed: bool }

impl Unfinished {
    fn new(hub: &Arc<Hub>, id: SessionId, generation: Option<u64>) -> Self {
        Self { hub: hub.clone(), id, generation, armed: true }
    }
    fn disarm(mut self) { self.armed = false; }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if self.armed {
            tracing::warn!(session = self.id, "a prompt delivery stopped unexpectedly");
            finish(&self.hub, self.id, self.generation, &Err(anyhow::anyhow!("the delivery stopped unexpectedly")));
        }
    }
}

/// Save a spawn's initial prompt for run `generation` before the launch is sent.
pub(crate) fn prepare_initial(hub: &Hub, id: SessionId, generation: u64, text: String,
    source: crate::agents::Source) -> anyhow::Result<()> {
    let item = Item { generation: Some(generation), text, clear_first: false, attempts: 0,
        draft_noticed: false, source, panel: None, handoff: None, new_conversation: false };
    hub.injection.edit(id, |q| {
        // The start's own prompt goes ahead of prompts carried over from the previous run.
        let carried = q.carry;
        rebase(q, Some(generation));
        if carried { q.items.push_front(item) } else { q.items.push_back(item) }
    })
}

/// agy loads MCP servers asynchronously. Check its panel before any queued prompt. Only a
/// fresh run needs a new conversation after the tools load; a resumed run keeps its history.
pub(crate) fn prepare_antigravity_mcp(hub: &Hub, id: SessionId, generation: u64, args: &[String]) -> anyhow::Result<()> {
    if !crate::adapters::antigravity::has_mcp_workspace(args) { return Ok(()) }
    let resumed = crate::adapters::resumed_in_launch(SessionKind::Antigravity, args).is_some();
    let command = if resumed { "/mcp" } else { "/clear" };
    let launched = hub.human_input_of(id).map(|(seq, _)| seq);
    let item = Item { generation: Some(generation), text: command.into(), clear_first: false, attempts: 0,
        draft_noticed: false, source: crate::agents::Source::Human, panel: None, handoff: None, new_conversation: true };
    hub.injection.edit(id, |q| {
        // A queue parked by a fresh start stays parked until this run is confirmed (`adopt`).
        if !parked(q) { rebase(q, Some(generation)); }
        q.items.retain(|i| !i.new_conversation);
        q.items.push_front(item);
    })?;
    hub.injection.opening.lock().insert(id, Opening { generation, launched, armed: resumed.then_some(launched) });
    Ok(())
}

/// The MCP startup step of run `generation` may still go: this backend queued it for this run, no
/// turn has begun, and the human hasn't typed in the tab since the step was armed.
fn may_open(hub: &Hub, id: SessionId, generation: Option<u64>) -> bool {
    let typed = hub.human_input_of(id).map(|(seq, _)| seq);
    hub.injection.opening.lock().get(&id)
        .is_some_and(|o| Some(o.generation) == generation && o.armed == Some(typed))
}

/// Run `generation` of session `id` is in use (`why`): its startup step is never typed from here
/// on. Waiting, it leaves the queue now, not when the agent is next idle: after a turn its
/// `/clear` would wipe the answer. Being typed, it stops before its next key (`may_open`).
pub(crate) fn cancel_startup(hub: &Hub, id: SessionId, generation: u64, why: &str) {
    {
        let mut opening = hub.injection.opening.lock();
        if opening.get(&id).is_none_or(|o| o.generation != generation) { return }
        opening.remove(&id);
    }
    let dropped = hub.injection.edit(id, |q| {
        let before = q.items.len();
        q.items.retain(|i| !(i.new_conversation && i.generation == Some(generation)));
        q.items.len() != before
    });
    match dropped {
        Ok(true) => {
            tracing::info!(session = id, generation, "dropped the Antigravity MCP setup: {why}");
            sync_queued(hub, id);
        }
        Ok(false) => {}
        // Still queued, but without its right: the next attempt drops it untyped.
        Err(error) => tracing::warn!(session = id, "saving the queue without its Antigravity MCP setup: {error:#}"),
    }
}

/// Is run `generation`'s startup step next in session `id`'s queue?
fn startup_is_next(hub: &Hub, id: SessionId, generation: Option<u64>) -> bool {
    hub.injection.inner.lock().get(&id).is_some_and(|q| q.generation == generation
        && q.items.front().is_some_and(|i| i.new_conversation))
}

/// One look at the terminal for a waiting startup step: is agy's input box there? A fresh run is
/// armed when it is first seen unused. With text in it from the human it is theirs already, and
/// the step is cancelled.
fn see_startup_box(hub: &Hub, id: SessionId, generation: Option<u64>, adapter: &dyn Adapter) -> bool {
    // A turn already reported, but not yet read, cancels the step.
    hub.drain_antigravity_callbacks(id);
    // Before the screen: a key that lands in between then counts as typed after it.
    let typed = hub.human_input_of(id).map(|(seq, _)| seq);
    let Some(screen) = hub.screen(id) else { return false };
    let Some(text) = composer_on_screen(hub, id, adapter, &screen) else { return false };
    let theirs = {
        let mut opening = hub.injection.opening.lock();
        match opening.get_mut(&id).filter(|o| Some(o.generation) == generation) {
            Some(o) if o.armed.is_none() && crate::adapters::antigravity::is_startup_screen(&screen) => {
                let empty = text.trim().is_empty();
                if empty { o.armed = Some(typed); }
                (!empty && typed != o.launched).then_some(o.generation)
            }
            _ => None,
        }
    };
    if let Some(run) = theirs { cancel_startup(hub, id, run, "the human is writing in its input box"); }
    true
}

/// Watch for agy's input box while run `generation`'s startup step is next, so it goes in as soon
/// as the box is there and not a retry later, when the human may have begun to type.
async fn wait_for_startup_box(hub: &Hub, id: SessionId, generation: Option<u64>) {
    let Some(info) = hub.session(id) else { return };
    let adapter = adapter_for(info.kind);
    let start = tokio::time::Instant::now();
    while startup_is_next(hub, id, generation) && ready(hub, id) && !hub.is_shutting_down()
        && !see_startup_box(hub, id, generation, adapter)
        && start.elapsed() < STARTUP_BOX_WAIT
    {
        tokio::time::sleep(STARTUP_BOX_POLL).await;
    }
}

/// Load agy's MCP servers (`/mcp`, then Esc). Only a fresh, unused conversation gets `/clear`.
async fn load_antigravity_mcp(hub: &Arc<Hub>, id: SessionId, item: &Item, adapter: &dyn Adapter) -> anyhow::Result<bool> {
    use crate::adapters::antigravity::mcp_panel_loaded;
    let generation = item.generation;
    let screen = || hub.screen(id);
    let box_is = |text: &str| screen().is_some_and(|s| adapter.composer_text(&s).as_deref() == Some(text));
    async fn until(check: &(dyn Fn() -> bool + Sync), limit: Duration) -> bool {
        let start = std::time::Instant::now();
        while !check() {
            if start.elapsed() >= limit { return false }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        true
    }
    // Still this run, no turn begun (one reported but not yet read included), and the human hasn't
    // typed since the step was armed.
    let still_ours = || {
        hub.drain_antigravity_callbacks(id);
        may_open(hub, id, generation)
    };
    // Before each command and its Enter: one fresh look at the screen, with no dialog and `fits`,
    // and then still ours. In that order: the terminal host takes a moment to answer, and a key or
    // a turn that arrives meanwhile must count.
    let clear_to_type = |fits: &dyn Fn(&crate::adapters::ScreenSnapshot) -> bool| {
        let Some(s) = screen() else { return false };
        still_ours() && hub.session(id).is_some_and(|info| !dialog_blocks_input(adapter, &s, info.state)) && fits(&s)
    };
    // Typed, not pasted: agy opens its command menu on the text, and Enter runs the command.
    let loaded = || screen().is_some_and(|s| mcp_panel_loaded(&s));
    let cleared = || box_is("");
    for &command in item.mcp_commands() {
        let human_seq = hub.human_input_of(id).map(|(seq, _)| seq);
        // On a fresh run the conversation must still be unused before `/clear` too: an answer can
        // show while the panel was up.
        if !clear_to_type(&|s| item.mcp_screen_ok(s) && adapter.composer_text(s).as_deref() == Some("")) {
            tracing::info!(session = id, "skipping Antigravity's {command} at startup: the terminal may be in use");
            return Ok(true);
        }
        hub.write_input_generation(id, generation, command.as_bytes())?;
        if !until(&|| box_is(command), Duration::from_secs(3)).await {
            // The human's keys landed beside it: the box is theirs.
            if !still_ours() { return Ok(true) }
            anyhow::bail!("Antigravity did not show `{command}` in its input box; check the terminal");
        }
        // `/mcp` harms no conversation, and left in the box it would hold the queue as a draft.
        if !clear_to_type(&|s| command != "/clear" || item.mcp_screen_ok(s)) { return Ok(true) }
        if !hub.write_if_untouched(id, generation, b"\r", human_seq)? { return Ok(true) }
        if command == "/mcp" {
            let ok = until(&loaded, Duration::from_secs(15)).await;
            // Closed whether or not the servers showed as loaded (the next prompt needs the input box),
            // but only while the panel is what's on screen.
            let panel = screen().is_some_and(|s| s.lines.iter().any(|l| l.trim() == "MCP Servers"));
            if !(panel && still_ours()) { return Ok(true) }
            hub.write_input_generation(id, generation, &[0x1b])?;
            if !until(&|| box_is(""), Duration::from_secs(3)).await {
                anyhow::bail!("Antigravity's MCP panel did not close; check the terminal");
            }
            if !ok { tracing::warn!(session = id, "Antigravity's MCP panel showed no loaded muster server"); }
        } else if !until(&cleared, Duration::from_secs(15)).await {
            anyhow::bail!("Antigravity did not start a new conversation; check the terminal");
        }
    }
    Ok(true)
}

/// The launch carrying a prepared initial prompt was acknowledged.
pub(crate) fn kick_initial(hub: &Arc<Hub>, id: SessionId) {
    sync_queued(hub, id);
    kick(hub.clone(), id);
}

fn kick(hub: Arc<Hub>, id: SessionId) {
    if hub.is_shutting_down() { return }
    // Read before the liveness check: a queue a new run took over meanwhile is never dropped.
    let seen = hub.injection.inner.lock().get(&id).map(|q| q.generation);
    if !is_live(&hub, id) {
        // A prepared launch (its acknowledgement may still be on the way) keeps its queue.
        if !hub.may_deliver(id) && let Some(run) = seen { drop_queue_of_run(&hub, id, Some(run)); }
        return;
    }
    // The backstop of `antigravity-messaging`, before any readiness or screen check.
    refuse_queued(&hub, id);
    note_other_view(&hub, id);
    if !ready(&hub, id) || hub.injection.backing_off(id) { return }
    let generation = hub.pty_generation(id);
    let should_start = hub.injection.edit(id, |q| {
        // A run started without `after_restart` (a retried start after a failed launch, a launch
        // adopted later) takes the prompts parked for it.
        adopt(q, generation);
        if q.generation != generation || q.busy || q.blocked || q.items.is_empty() { return false }
        q.busy = true;
        true
    });
    match should_start {
        Ok(true) => sync_queued(&hub, id),
        Ok(false) => return,
        Err(error) => { hub.notice("error", format!("Could not save prompt queue: {error:#}")); return; }
    }
    // Armed from the claim on: a worker that never gets to settle frees the queue on the way out.
    let unfinished = Unfinished::new(&hub, id, generation);
    tokio::spawn(async move {
        tokio::time::sleep(SETTLE).await;
        wait_for_startup_box(&hub, id, generation).await;
        let is_ready = ready(&hub, id) && !hub.is_shutting_down() && !deferred(&hub, id, generation);
        let screen = hub.screen(id);
        let unused = hub.injection.inner.lock().get(&id).and_then(|q| q.items.front())
            .is_some_and(|i| screen.as_ref().is_some_and(|s| i.mcp_screen_ok(s)));
        let may = unused && may_open(&hub, id, generation);
        // Session moves take this lock: a panel batch is checked against its task as it is taken.
        let selected = {
            let _op = hub.panels.operations.lock();
            let unbound = unbound_panel_batches(&hub, id);
            hub.injection.edit(id, |q| {
                if q.generation != generation { return None }
                // A panel batch whose opener left its task returns to its panels (`panel_moves`).
                q.items.retain(|item| item.panel.as_ref().is_none_or(|b| !unbound.contains(&b.id)));
                // Drop startup commands once a human has taken over the terminal.
                if is_ready && !may && q.items.front().is_some_and(|i| i.new_conversation) {
                    q.items.pop_front();
                    tracing::info!(session = id, unused, "skipping Antigravity MCP setup: the terminal may be in use");
                }
                // A held handoff prompt keeps its place, and everything behind it waits.
                let item = if is_ready && !q.items.front().is_some_and(held) { q.items.pop_front() } else { None };
                if let Some(item) = &item {
                    q.active = Some(Active { item: item.clone(), stage: Stage::Selected });
                } else { q.busy = false; }
                item
            })
        };
        match selected {
            Ok(Some(item)) => {
                sync_queued(&hub, id);
                let generation = item.generation;
                let result = deliver_within_limit(&hub, id, item).await;
                unfinished.disarm();
                if let Err(error) = &result {
                    hub.notice("error", format!("Prompt delivery for session {id} needs review: {error:#}"));
                }
                if matches!(result, Ok(false)) { hub.injection.back_off(id); }
                finish(&hub, id, generation, &result);
            }
            Ok(None) => unfinished.disarm(),
            Err(error) => {
                // Nothing was taken: the queue is free again (left busy, it would never be typed).
                if let Some(q) = hub.injection.inner.lock().get_mut(&id) && q.generation == generation { q.busy = false; }
                unfinished.disarm();
                hub.notice("error", format!("Could not select queued prompt: {error:#}"));
            }
        }
    });
}

/// A panel prompt that was being typed or submitted when its run ended is not resent (the
/// agent may have it), like any uncertain prompt; unlike one, say so, as its events are gone.
fn note_lost_panel_batch(hub: &Hub, id: SessionId, queue: &SessQ) {
    let Some(active) = queue.active.as_ref().filter(|a| a.stage != Stage::Selected) else { return };
    let Some(batch) = &active.item.panel else { return };
    let mut panels: Vec<_> = batch.events.iter().map(|e| e.panel_id).collect();
    panels.dedup();
    let panels = panels.iter().map(|p| format!("#{p}")).collect::<Vec<_>>().join(", ");
    hub.notice("warn", format!(
        "Session {id} ended while a prompt with {} user actions from panel {panels} was being delivered; it may not have arrived and is not resent.",
        batch.events.len()));
}

/// Waiting panel batches of the session that may no longer be typed: the opener left the
/// batch's task (`panel_bound`), or the batch holds only notices (`panels::wakes`), as an older
/// backend could queue (a close-only prompt waiting behind a draft across `muster reload`).
/// Removed untyped, their events go back to their panels, where a notice waits for a real
/// event's prompt or a wait. Called under the panels operation lock and outside the queue lock
/// (which a start takes while holding the hub lock), so the answer holds until the caller
/// edits the queue.
fn unbound_panel_batches(hub: &Hub, id: SessionId) -> Vec<u64> {
    let waiting: Vec<PanelBatch> = hub.injection.inner.lock().get(&id)
        .map(|q| q.items.iter().filter_map(|i| i.panel.clone()).collect()).unwrap_or_default();
    if waiting.is_empty() { return Vec::new() }
    // Unreadable panel records: judge by task only, never release a batch on a read error.
    let panels: Option<HashMap<crate::model::PanelId, crate::model::Panel>> =
        crate::panels::list(hub).ok().map(|all| all.into_iter().map(|p| (p.id, p)).collect());
    let notices_only = |b: &PanelBatch| panels.as_ref().is_some_and(|panels| !b.events.iter()
        .any(|e| panels.get(&e.panel_id).is_some_and(|p| crate::panels::wakes(p, e))));
    waiting.into_iter().filter(|b| !panel_bound(hub, id, b) || notices_only(b)).map(|b| b.id).collect()
}

/// Return the session's not-yet-typed panel batches whose task it no longer is in to their
/// panels. Called under the panels operation lock right after a session moves.
pub(crate) fn release_unbound_panel_batches(hub: &Hub, id: SessionId) {
    let unbound = unbound_panel_batches(hub, id);
    if unbound.is_empty() { return }
    match hub.injection.edit(id, |q| q.items.retain(|item| item.panel.as_ref().is_none_or(|b| !unbound.contains(&b.id)))) {
        Ok(()) => sync_queued(hub, id),
        Err(error) => hub.notice("error", format!("Could not return panel events queued for session {id}: {error:#}")),
    }
}

/// An event announced by a placeholder whose prompt is still in delivery (`panel_event` may
/// race the injector's acknowledgement). Fetching it means it need not be parked afterwards.
pub(crate) fn take_in_flight_panel_event(hub: &Hub, panel: crate::model::PanelId, event: i64) -> anyhow::Result<Option<crate::model::PanelEvent>> {
    let found = hub.injection.inner.lock().iter().find_map(|(sid, q)| {
        let batch = q.active.as_ref()?.item.panel.as_ref()?;
        let e = batch.events.iter().find(|e| e.panel_id == panel && e.id == event && batch.fetch.contains(&event))?;
        Some((*sid, e.clone()))
    });
    let Some((sid, found)) = found else { return Ok(None) };
    hub.injection.edit(sid, |q| {
        if let Some(batch) = q.active.as_mut().and_then(|a| a.item.panel.as_mut()) { batch.fetch.retain(|id| *id != event); }
    })?;
    Ok(Some(found))
}

/// Panels with events inside some prompt queue (their records must stay for a release).
pub(crate) fn queued_panel_ids(hub: &Hub) -> std::collections::BTreeSet<crate::model::PanelId> {
    batches(&hub.injection.inner.lock()).values()
        .flat_map(|(batch, _)| batch.events.iter().map(|e| e.panel_id)).collect()
}

pub(crate) fn drop_queue(hub: &Hub, id: SessionId) {
    drop_queue_of_run(hub, id, None);
}

/// `drop_queue`, only while the queue is still run `run`'s (when given): one a new run took
/// over in the meantime stays.
fn drop_queue_of_run(hub: &Hub, id: SessionId, run: Option<Option<u64>>) {
    let ours = |q: &SessQ| run.is_none_or(|g| q.generation == g);
    if !hub.injection.inner.lock().get(&id).is_some_and(ours) { return }
    hub.injection.view_noticed.lock().remove(&id);
    hub.injection.stalls.lock().remove(&id);
    hub.injection.typed.lock().remove(&id);
    let queue = hub.injection.inner.lock().get(&id).cloned();
    if let Some(queue) = &queue { note_lost_panel_batch(hub, id, queue); }
    if queue.is_some_and(|q| q.carry) {
        // A fresh start's restart: keep what was never typed for the next run (`rebase`). A
        // prompt being typed may have arrived, and isn't resent; panel events go back to their
        // panels and a self handoff's prompts are dropped, as on any exit.
        let kept = hub.injection.edit_with(id, Unsent::FreshStart, |q| {
            if !ours(q) || parked(q) { return None }
            if let Some(active) = q.active.take() && active.stage == Stage::Selected { q.items.push_front(active.item); }
            let (keep, others): (VecDeque<Item>, VecDeque<Item>) = std::mem::take(&mut q.items).into_iter()
                .partition(|i| keeps_across_fresh_start(hub, i));
            *q = SessQ { items: keep, carry: true, parked_from: q.generation, ..SessQ::default() };
            Some(others.into_iter().filter(|i| i.panel.is_none() && i.handoff.is_none()).collect::<Vec<_>>())
        });
        match kept {
            Ok(Some(others)) => {
                hub.injection.returns.lock().extend(others);
                hub.set_queued(id, 0);
            }
            Ok(None) => {}
            Err(error) => hub.notice("error", format!("Could not keep the prompt queue across the restart: {error:#}")),
        }
        return;
    }
    match hub.injection.remove_if(id, ours) {
        Ok(true) => hub.set_queued(id, 0),
        Ok(false) => {},
        Err(error) => hub.notice("error", format!("Could not clear prompt queue: {error:#}")),
    }
}

/// Would the next delivery be put straight back (a dialog, an unreadable screen, the
/// human's unsent draft, or typing paused after an input interruption)? Checked before taking the prompt off the queue, so waiting costs
/// no queue writes and no queue-count updates. Tells the human once about a draft.
fn deferred(hub: &Hub, id: SessionId, generation: Option<u64>) -> bool {
    // Typing is paused after an input interruption: nothing is typed until the user has
    // checked the terminal and continues (`Hub::continue_input` kicks the queue again).
    if hub.input_interrupted(id) { return true }
    let Some(info) = hub.session(id) else { return false };
    let adapter = adapter_for(info.kind);
    let head = hub.injection.inner.lock().get(&id)
        .filter(|q| q.generation == generation)
        .and_then(|q| q.items.front().map(|item| (item.clear_first, item.draft_noticed)));
    let Some((clear_first, noticed)) = head else { return false };
    if hub.injection.inner.lock().get(&id).and_then(|q| q.items.front().map(held)).unwrap_or(false) { return true }
    let blocked = if unsafe_to_type(hub, id, adapter, generation).is_some() {
        true
    } else if draft_in_box(hub, id, adapter, clear_first) {
        if !noticed {
            let marked = hub.injection.edit(id, |q| {
                if q.generation != generation { return false }
                q.items.front_mut().map(|item| item.draft_noticed = true).is_some()
            });
            if matches!(marked, Ok(true)) {
                hub.notice(
                    "info",
                    format!("Session {id} has unsent text in its input box; the queued prompt waits until it's sent or cleared."),
                );
            }
        }
        true
    } else {
        false
    };
    if blocked { hub.injection.back_off(id); }
    blocked
}

/// Tell the human once per spell that a queued prompt waits while a subagent's conversation
/// is on screen. Checked on every kick, before readiness: the viewed subagent may be working,
/// which keeps the session from looking ready, and the prompt waits all the same.
fn note_other_view(hub: &Hub, id: SessionId) {
    let Some(info) = hub.session(id) else { return };
    let view = hub.screen(id).and_then(|s| adapter_for(info.kind).other_view(&s));
    let queued = hub.injection.inner.lock().get(&id).is_some_and(|q| !q.items.is_empty());
    match view.filter(|_| queued) {
        Some(name) => if hub.injection.view_noticed.lock().insert(id) {
            hub.notice("info", format!(
                "Session {id} is showing subagent {name}; the queued prompt waits until you switch back to the main conversation."));
        },
        None => { hub.injection.view_noticed.lock().remove(&id); }
    }
}

/// The input box's text, with the agent's own dim suggestion read as empty. This includes a
/// clipped Antigravity or Codex hint, which could also be the start of a real draft. Claude draws a
/// suggested next prompt in the empty box after a turn; read as the human's draft, it held
/// queued messages until the human happened to send something (4 Nov: ~45 min). It counts
/// as a suggestion only while the session is idle and the human hasn't typed into it since
/// it went idle: a real draft (even with the cursor moved back to its start) follows keys.
fn composer(hub: &Hub, id: SessionId, adapter: &dyn Adapter) -> Option<String> {
    let screen = hub.screen(id)?;
    composer_on_screen(hub, id, adapter, &screen)
}

// The last check before a paste must make the same decision on its own fresh snapshot.
fn composer_on_screen(hub: &Hub, id: SessionId, adapter: &dyn Adapter,
    screen: &crate::adapters::ScreenSnapshot) -> Option<String> {
    let text = adapter.composer_text(screen)?;
    let untouched = || hub.session(id).is_some_and(|info| {
        let now = crate::model::now_ms();
        let typed_at = hub.human_input_of(id).map(|(_, at)| now - at.elapsed().as_millis() as i64);
        untouched_since_idle(info.state, info.state_since, typed_at)
    });
    if !text.trim().is_empty() && adapter.composer_may_be_suggestion(screen) && untouched() {
        return Some(String::new());
    }
    Some(text)
}

/// Idle, with no keystroke from the human since it went idle (`typed_at`, Unix ms). Key
/// times live in memory only, so a backend restart forgets keys typed before it.
fn untouched_since_idle(state: AgentState, state_since: i64, typed_at: Option<i64>) -> bool {
    state == AgentState::Idle && typed_at.is_none_or(|t| t < state_since)
}

/// First non-empty line of `text`, shortened, for spotting it in the input box.
fn probe(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    line.chars().take(24).collect()
}

/// The input box shows `text` (its first line's start). Whitespace is ignored on both sides: a
/// narrow box (agy at 34 columns) wraps the probe over two rows and indents the second.
fn box_holds(composer: &str, text: &str) -> bool {
    let bare = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let p = bare(&probe(text));
    (!p.is_empty() && bare(composer).contains(&p)) || composer.contains("[Pasted")
}

/// Why typing must stop right now.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Unsafe {
    /// The session was removed, exited or restarted.
    Gone(&'static str),
    /// A dialog (permission, question, folder trust) took over: keys would answer it.
    Dialog,
    /// The terminal shows a subagent's conversation (Claude Code's subagent view): keys would
    /// be sent to that subagent instead of the agent itself.
    OtherView(String),
    /// Antigravity's turn goes on (its callback or its screen says it works): an idle while a
    /// background task runs ends by itself when the task does (1 Dec, the writer: idle 11:58:58,
    /// working again 11:59:07). Enter would land in the running turn.
    Working,
}

impl std::fmt::Display for Unsafe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unsafe::Gone(why) => f.write_str(why),
            Unsafe::Working => f.write_str("the agent started working again"),
            Unsafe::Dialog => f.write_str("a dialog is open in the terminal"),
            Unsafe::OtherView(name) => write!(f, "the terminal shows subagent {name}, not the main conversation"),
        }
    }
}

/// Why typing must stop right now, if it must. `generation` identifies the process the
/// delivery started with (compared instead of the pid, which can be reused).
fn unsafe_to_type(
    hub: &Hub,
    id: SessionId,
    adapter: &dyn Adapter,
    generation: Option<u64>,
) -> Option<Unsafe> {
    let Some(info) = hub.session(id) else {
        return Some(Unsafe::Gone("the session was removed"));
    };
    if info.state == AgentState::Exited || hub.pty_generation(id) != generation {
        return Some(Unsafe::Gone("the process exited or was restarted"));
    }
    let Some(screen) = hub.screen(id) else {
        return Some(Unsafe::Gone("the terminal host is unavailable"));
    };
    screen_unsafe(adapter, &screen, info.state)
}

/// What on the screen itself forbids typing: a dialog, or another conversation in view.
fn screen_unsafe(adapter: &dyn Adapter, screen: &crate::adapters::ScreenSnapshot, state: AgentState) -> Option<Unsafe> {
    if dialog_blocks_input(adapter, screen, state) {
        Some(Unsafe::Dialog)
    } else if antigravity_working(adapter, screen, state) {
        Some(Unsafe::Working)
    } else if adapter.kind() == SessionKind::Antigravity && adapter.composer_text(screen).is_none() {
        Some(Unsafe::Gone("the Antigravity input box is not visible"))
    } else {
        adapter.other_view(screen).map(Unsafe::OtherView)
    }
}

/// An Antigravity session whose turn goes on: its callback says so, or its screen does (`esc to
/// cancel` under the box), which can come first. Only Antigravity: Claude Code takes a prompt
/// entered during a turn as the next one (see `a_claude_turn_that_resumes_takes_the_enter`).
fn antigravity_working(adapter: &dyn Adapter, screen: &crate::adapters::ScreenSnapshot, state: AgentState) -> bool {
    adapter.kind() == SessionKind::Antigravity && (state == AgentState::Working
        || adapter.detect_from_screen(screen, state).is_some_and(|u| u.state == AgentState::Working))
}

fn dialog_blocks_input(adapter: &dyn Adapter, screen: &crate::adapters::ScreenSnapshot, state: AgentState) -> bool {
    (adapter.kind() == SessionKind::Antigravity && matches!(state, AgentState::NeedsApproval | AgentState::AskingQuestion))
        || adapter.detect_from_screen(screen, state).is_some_and(|u| matches!(u.state, AgentState::NeedsApproval | AgentState::AskingQuestion))
}

#[derive(Clone, Copy)]
enum PromptKey<'a> {
    Interrupt,
    Paste,
    /// The first Enter on a typed prompt.
    Submit(&'a Item),
    /// Another Enter: the prompt still sits in the input box.
    Again(&'a Item),
}

impl PromptKey<'_> {
    /// The handoff `/clear` this Enter is for.
    fn clears(&self) -> bool {
        matches!(self, Self::Submit(i) | Self::Again(i) if i.handoff == Some(HandoffPart::Clear))
    }
}

/// Keep the sequence checked against the screen through to the input queue.
/// None means the human has never typed in this session.
struct SlashCommand { human_seq: Option<u64> }

fn owned_slash_command(hub: &Hub, id: SessionId, current: &str) -> Option<SlashCommand> {
    let last = hub.injection.inner.lock().get(&id)?.last_sent.clone()?;
    let human_seq = *hub.injection.typed.lock().get(&id)?;
    (same_text(current, &last) && no_key_since(hub, id, human_seq)).then_some(SlashCommand { human_seq })
}

/// Order queued Antigravity input against even a pending, undrained state callback.
fn write_prompt_input(hub: &Hub, id: SessionId, generation: Option<u64>, adapter: &dyn Adapter,
    bytes: &[u8], key: PromptKey<'_>) -> anyhow::Result<bool> {
    let write = |command: Option<SlashCommand>| {
        if let PromptKey::Submit(item) = key {
            let now = crate::model::now_ms();
            hub.note_prompt_delivery(id, generation, item.source, now)?;
            if let crate::agents::Source::Chain(prov) = item.source
                && let Some(idle) = hub.cache_cold(id, now)
            {
                hub.note_cold_send(id, prov, item.panel.is_some(), &delivery_identity(item), idle);
            }
            mark_stage(hub, id, generation, Stage::Submitting)?;
            #[cfg(test)]
            if let Some(hook) = hub.injection.before_enter.get() { hook(hub, id); }
        } else if matches!(key, PromptKey::Paste) {
            mark_stage(hub, id, generation, Stage::Typing)?;
        }
        // Attribution and queue bookkeeping may have taken time since the screen check.
        if adapter.kind() == SessionKind::Antigravity && !matches!(key, PromptKey::Interrupt) {
            hub.drain_antigravity_callbacks(id);
            if !hub.session(id).is_some_and(|s| adapter.is_ready(s.state)) { return Ok(false); }
        }
        let press = || {
            if let Some(command) = command {
                return hub.write_if_untouched(id, generation, bytes, command.human_seq);
            }
            hub.write_input_generation(id, generation, bytes)?;
            Ok(true)
        };
        if !key.clears() { return press() }
        // The conversation this Enter clears is read here, after the last waiting callback: one that
        // changed it earlier must not pass for the answer to this Enter.
        let before = crate::self_handoff::cleared(hub, id);
        // An earlier Enter on it took effect after all: another would clear the new conversation.
        if matches!(key, PromptKey::Again(_)) && crate::self_handoff::new_conversation(hub, id) { return Ok(false) }
        let noted = note_clearing(hub, id, generation);
        if !matches!(noted, Ok(true)) {
            crate::self_handoff::set_cleared(hub, id, before);
            return noted;
        }
        let pressed = press();
        if !matches!(pressed, Ok(true)) { clearing_undone(hub, id, before)?; }
        pressed
    };
    if adapter.kind() == SessionKind::Antigravity {
        return write_antigravity_input(hub, id, adapter, key, || hub.screen(id), write);
    }
    write(None)
}

fn write_antigravity_input(hub: &Hub, id: SessionId, adapter: &dyn Adapter, key: PromptKey<'_>,
    read_screen: impl FnOnce() -> Option<crate::adapters::ScreenSnapshot>,
    write: impl FnOnce(Option<SlashCommand>) -> anyhow::Result<bool>) -> anyhow::Result<bool> {
    let Some(screen) = read_screen() else { return Ok(false) };
    hub.drain_antigravity_callbacks(id);
    let Some(info) = hub.session(id) else { return Ok(false) };
    if dialog_blocks_input(adapter, &screen, info.state) { return Ok(false); }
    // The box reads while agy works too: typing and Enter wait for its turn to end.
    let at_rest = adapter.is_ready(info.state) && !antigravity_working(adapter, &screen, info.state);
    match key {
        PromptKey::Interrupt if matches!(info.state, AgentState::Working | AgentState::Stuck) => write(None),
        PromptKey::Paste if at_rest && composer_on_screen(hub, id, adapter, &screen).is_some_and(|s| s.trim().is_empty()) => write(None),
        PromptKey::Submit(_) | PromptKey::Again(_) if at_rest => {
            let Some(text) = adapter.composer_text(&screen) else { return Ok(false) };
            if !text.trim_start().starts_with('/') { return write(None) }
            // Enter runs the command on screen. Only submit our own, even on retry.
            let Some(command) = owned_slash_command(hub, id, &text) else { return Ok(false) };
            write(Some(command))
        }
        _ => Ok(false),
    }
}

/// What to do after typing a prompt, before pressing Enter.
#[derive(Debug, PartialEq, Eq)]
enum AfterTyping {
    Submit,
    /// A dialog opened: don't submit; put the prompt back at the front of the queue. Its text
    /// stays in the input box until the next attempt clears it (it matches `last_sent`).
    Requeue,
    /// The agent's turn went on: don't submit; take the text back out of the box and put the
    /// prompt back in the queue (`take_back_typed`).
    TakeBack,
    Fail(String),
}

fn after_typing(state: Option<Unsafe>, attempts: u8) -> AfterTyping {
    match state {
        None => AfterTyping::Submit,
        // Each take-back counts as an attempt: a prompt can't keep the queue in a loop of them.
        Some(Unsafe::Working) if attempts < MAX_ATTEMPTS => AfterTyping::TakeBack,
        // The human opened a subagent while it was typed: the text sits in the main box,
        // which the next attempt clears (it matches `last_sent`) once main is back. Never
        // counts against the attempts: waiting for the human is not a failed delivery.
        Some(Unsafe::OtherView(_)) => AfterTyping::Requeue,
        Some(Unsafe::Dialog) if attempts < MAX_ATTEMPTS => AfterTyping::Requeue,
        Some(why) => AfterTyping::Fail(format!("prompt typed but not submitted: {why}")),
    }
}

/// How long a take-back waits for the input box to show empty after its keys.
const TAKE_BACK_FOR: Duration = Duration::from_millis(2000);

/// What `take_back_typed` does with the screen it sees.
#[derive(Debug, PartialEq, Eq)]
enum TakeBack {
    /// A dialog is open: no keys (they would answer it); the text waits for the next attempt.
    Requeue,
    /// The box shows exactly the typed text, untouched since: these keys delete it.
    Keys(Vec<u8>),
    /// Anything else: the delivery stops for review.
    Review,
}

/// `typed` was typed into the box of a session in `state` showing `screen`, and Enter not pressed;
/// `untouched`: no key of the human's reached the terminal since (`untouched_since_typed`).
fn take_back_step(adapter: &dyn Adapter, screen: &crate::adapters::ScreenSnapshot, state: AgentState, typed: &str, untouched: bool) -> TakeBack {
    if dialog_blocks_input(adapter, screen, state) { return TakeBack::Requeue }
    let ours = untouched && adapter.composer_text(screen).is_some_and(|c| same_text(&c, typed));
    match adapter.take_back_bytes(typed) {
        Some(keys) if ours => TakeBack::Keys(keys),
        _ => TakeBack::Review,
    }
}

/// Enter was not pressed after typing (`AfterTyping::TakeBack`, or Antigravity's last look before
/// Enter refused it). Take the text Muster typed back out of the box and queue the prompt again:
/// an idle of Antigravity's can end by itself (1 Dec, the writer: idle while a background task
/// ran, working again 9 s later). The attempt counts, so no prompt takes the queue round this
/// loop more than `MAX_ATTEMPTS` times. Only text the box shows exactly as typed, with no key of
/// the human's since, is deleted, and only outside a dialog (keys would answer it: the text then
/// waits, as after `AfterTyping::Requeue`, for the next attempt to clear it). A key of the
/// human's noted by the time the box shows empty may have been deleted with it (`cleared_cleanly`):
/// that, and anything else, stops the delivery for review, saying what was left in the box.
async fn take_back_typed(hub: &Arc<Hub>, id: SessionId, generation: Option<u64>, adapter: &dyn Adapter, item: Item) -> anyhow::Result<bool> {
    // Enter was never pressed: a review must say so, whatever the last look marked.
    mark_stage(hub, id, generation, Stage::Typing)?;
    let read = || hub.screen(id).and_then(|s| adapter.composer_text(&s));
    hub.drain_antigravity_callbacks(id);
    let step = hub.session(id).zip(hub.screen(id)).map_or(TakeBack::Review, |(info, screen)|
        take_back_step(adapter, &screen, info.state, &item.text, untouched_since_typed(hub, id)));
    match step {
        TakeBack::Requeue => {
            tracing::debug!(session = id, "dialog opened while typing; prompt requeued");
            hub.injection.requeue(id, item)?;
            return Ok(false);
        }
        TakeBack::Keys(_) if item.attempts >= MAX_ATTEMPTS => {}
        TakeBack::Keys(keys) => {
            hub.write_input_generation(id, generation, &keys)?;
            let start = tokio::time::Instant::now();
            while start.elapsed() < TAKE_BACK_FOR {
                tokio::time::sleep(Duration::from_millis(100)).await;
                if read().is_some_and(|c| c.trim().is_empty()) {
                    if !cleared_cleanly(hub, id) {
                        anyhow::bail!("Muster was taking {} back out of the input box (the agent started working again before \
                            Enter) when a key of yours reached the terminal: what you typed may have been deleted with it. \
                            Check the input box, then run `muster queue {id} --resume`", delivery_label(&item));
                    }
                    tracing::info!(session = id, "the agent's turn went on before Enter; the typed prompt was taken back and requeued");
                    hub.injection.requeue(id, item)?;
                    return Ok(false);
                }
            }
        }
        TakeBack::Review => {}
    }
    anyhow::bail!("prompt typed but not submitted: {}. {}",
        unsafe_to_type(hub, id, adapter, generation).map_or_else(|| "Enter was refused".into(), |why| why.to_string()),
        left_in_box(hub, id, adapter, &item))
}

/// What one delivery is, across its retries: its agent message, its panel batch, else its text.
fn delivery_identity(item: &Item) -> String {
    use std::hash::{Hash, Hasher};
    if let crate::agents::Source::Chain(crate::agents::Prov { msg_id: Some(m), .. }) = item.source {
        return format!("msg:{m}");
    }
    if let Some(batch) = &item.panel {
        return format!("panel:{}", batch.id);
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (item.generation, &item.text).hash(&mut h);
    format!("text:{:016x}", h.finish())
}

/// A newer result or post can arrive while the old result waits behind a running turn.
fn superseded_pr(hub: &Hub, id: SessionId, item: &Item) -> anyhow::Result<bool> {
    let result = hub.injection.inner.lock().get(&id).and_then(|q| q.letters.iter().find_map(|&(letter, message)| {
        if let LetterId::Pr(card, index) = letter && item.carries(letter, message) { Some((card, index)) } else { None }
    }));
    let Some((card, index)) = result else { return Ok(false) };
    let p = hub.store().pr(card)?.ok_or_else(|| anyhow::anyhow!("card P{card} is gone"))?;
    Ok(p.outbox.get(index).is_some_and(|n| n.kind != crate::prs::NoteKind::Stale) && crate::prs::current_result(&p) != Some(index))
}

fn refuse_old_result(hub: &Hub, id: SessionId, item: &Item) -> anyhow::Result<()> {
    let why = "a newer result or post superseded this PR result";
    refuse_active(hub, id, item, why)?;
    if let crate::agents::Source::Chain(p) = item.source && let Some(msg) = p.msg_id {
        hub.store().set_agent_message_refused(msg, why)?;
        crate::agents::publish_message(hub, msg);
    }
    Ok(())
}

/// Remove the selected prompt and record a relay refusal in the same transaction. The
/// worker remains busy until finish, so a new attempt cannot inherit this one's outcome.
fn refuse_active(hub: &Hub, id: SessionId, item: &Item, why: &str) -> anyhow::Result<()> {
    hub.injection.edit_with(id, Unsent::Refused(why), |q| {
        if q.generation == item.generation && q.active.as_ref().is_some_and(|a| a.item.text == item.text) {
            q.active = None;
        }
    })
}

/// Why a typed prompt may not be submitted now.
enum Withheld {
    /// The panel batch's opener left its task.
    Panel,
    /// A newer PR result replaced this one.
    Superseded,
    /// `antigravity-messaging` was turned off.
    SwitchedOff,
    Schedule(crate::schedules::plan::Action),
    Spend(String),
    /// The self handoff was taken back.
    Handoff,
}

/// What may have changed since `item` was typed, asked right before every Enter on it; `again`: not
/// the first one. A panel batch is asked under the lock session moves take.
fn withheld(hub: &Hub, id: SessionId, kind: SessionKind, item: &Item, again: bool) -> anyhow::Result<Option<Withheld>> {
    if item.panel.as_ref().is_some_and(|batch| !panel_bound(hub, id, batch)) { return Ok(Some(Withheld::Panel)) }
    if superseded_pr(hub, id, item)? { return Ok(Some(Withheld::Superseded)) }
    if switched_off(hub, kind, item) { return Ok(Some(Withheld::SwitchedOff)) }
    let schedule = if again { crate::schedules::resubmit_gate(hub, &item.source) }
        else { crate::schedules::submit_gate(hub, &item.source, true) };
    if let Some(no) = schedule { return Ok(Some(Withheld::Schedule(no))) }
    if let Some(why) = crate::spend::submit_gate(hub, id, &item.source) { return Ok(Some(Withheld::Spend(why))) }
    Ok((item.handoff == Some(HandoffPart::Clear) && !may_clear(hub, id)).then_some(Withheld::Handoff))
}

/// Take the typed `item` back out of the input box and settle it as `why` says: what `deliver`
/// returns. A panel batch's events go back to their panel.
fn take_out(hub: &Arc<Hub>, id: SessionId, generation: Option<u64>, adapter: &dyn Adapter, item: &Item, why: Withheld) -> anyhow::Result<bool> {
    clear_typed(hub, id, generation, adapter, item)?;
    if item.handoff == Some(HandoffPart::Clear) { clearing_undone(hub, id, None)?; }
    match why {
        Withheld::SwitchedOff if item.panel.is_none() => {
            refuse_active(hub, id, item, crate::agy_switch::REFUSAL)?;
            crate::agy_switch::not_typed(hub, &item.source);
        }
        Withheld::Panel | Withheld::SwitchedOff => {
            mark_stage(hub, id, generation, Stage::Selected)?;
            return Ok(false);
        }
        Withheld::Superseded => refuse_old_result(hub, id, item)?,
        Withheld::Schedule(no) => {
            refuse_active(hub, id, item, "the scheduled prompt was taken back")?;
            crate::schedules::not_submitted(hub, &item.source, no);
        }
        Withheld::Spend(why) => {
            refuse_active(hub, id, item, &why)?;
            crate::spend::not_submitted(hub, &item.source, why);
        }
        // Out of the queue before its stage can read as submitted.
        Withheld::Handoff => refuse_active(hub, id, item, "the fresh start was taken back")?,
    }
    Ok(true)
}

/// Type and submit one prompt. Ok(true) = accepted; Ok(false) = put back in the queue.
async fn deliver(hub: &Arc<Hub>, id: SessionId, mut item: Item) -> anyhow::Result<bool> {
    let info = hub
        .session(id)
        .ok_or_else(|| anyhow::anyhow!("no such session: {id}"))?;
    let adapter = adapter_for(info.kind);
    let generation = item.generation;
    let requeue = |item: Item| {
        hub.injection.requeue(id, item)?;
        Ok(false)
    };
    // The backstop of `antigravity-messaging` (src/agy_switch.rs): whatever queued it, an automated
    // prompt is never typed into an Antigravity session while the setting is off. A panel batch's
    // events go back to their panel; anything else is refused to its sender.
    if switched_off(hub, info.kind, &item) {
        if item.panel.is_some() {
            mark_stage(hub, id, generation, Stage::Selected)?;
            return Ok(false);
        }
        refuse_active(hub, id, &item, crate::agy_switch::REFUSAL)?;
        crate::agy_switch::not_typed(hub, &item.source);
        return Ok(true);
    }
    if superseded_pr(hub, id, &item)? {
        refuse_old_result(hub, id, &item)?;
        return Ok(true);
    }
    if let Some(why) = unsafe_to_type(hub, id, adapter, generation) {
        tracing::debug!(session = id, "not typing: {why}");
        return requeue(item);
    }
    if item.new_conversation {
        return load_antigravity_mcp(hub, id, &item, adapter).await;
    }
    // A schedule's prompt that may no longer go (paused, expired, removed, timed out while it
    // waited here) is taken back, never typed (src/schedules/ `submit_gate`).
    if let Some(no) = crate::schedules::submit_gate(hub, &item.source, false) {
        refuse_active(hub, id, &item, "the scheduled prompt was taken back")?;
        crate::schedules::not_submitted(hub, &item.source, no);
        return Ok(true);
    }
    // A self handoff's /clear that was taken back meanwhile is never typed.
    if item.handoff == Some(HandoffPart::Clear) && !may_clear(hub, id) {
        return Ok(true);
    }
    // Unattended work for an OpenRouter session past a spend cap (or with today's spend
    // unknown) is taken back too, whoever queued it (src/spend.rs).
    if let Some(why) = crate::spend::submit_gate_fresh(hub, id, &item.source).await {
        refuse_active(hub, id, &item, &why)?;
        crate::spend::not_submitted(hub, &item.source, why);
        return Ok(true);
    }

    // 1. Leftover text in the input box. Clear it if muster put it there (Claude restores an
    //    interrupted prompt) or on interrupt-mode sends; otherwise it's the human's draft:
    //    wait rather than append to it and submit both.
    //    This prompt itself isn't typed yet: its stage stays Selected (a review must never say
    //    it was typed, and a crash here simply leaves it queued).
    let human_before = hub.human_input_of(id).map(|(seq, _)| seq);
    if let Some(current) = composer(hub, id, adapter).filter(|c| !c.trim().is_empty()) {
        match clearing_keys(hub, id, adapter, &current, item.clear_first) {
            Some(clear) => {
                hub.write_input_generation(id, generation, &clear)?;
                // A key of the human's that came meanwhile may have been cleared with it: say so,
                // and type nothing into what they may be writing now.
                if !no_key_since(hub, id, human_before) {
                    tell_key_may_be_cleared(hub, id);
                    return requeue(item);
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            None => {
                if !item.draft_noticed {
                    item.draft_noticed = true;
                    hub.notice(
                        "info",
                        format!("Session {id} has unsent text in its input box; the queued prompt waits until it's sent or cleared."),
                    );
                }
                return requeue(item);
            }
        }
    }

    if crate::card_writer::waits_for_reset(hub, id, item.source)?
        && hub.injection.inner.lock().get(&id).is_some_and(|queue| never_typed(queue, &item))
    {
        let result = requeue(item);
        hub.card_work.notify_one();
        return result;
    }

    // 2. Type, pause, submit.
    // A shell's encoding follows the shell this run started, not the shell preference now.
    let launched = generation.and_then(|g| hub.launched_program(id, g));
    let bytes = match launched.filter(|_| info.kind == crate::model::SessionKind::Shell) {
        Some(shell) => crate::adapters::shell::prompt_bytes_for(&shell, &item.text),
        None => adapter.prompt_bytes(&item.text),
    };
    {
        // A panel batch is typed only while its opener is in the batch's task: checked under
        // the lock session moves take, so a move cannot slip in before the keys are written.
        let _op = item.panel.as_ref().map(|_| hub.panels.operations.lock());
        if let Some(batch) = &item.panel && !panel_bound(hub, id, batch) {
            mark_stage(hub, id, generation, Stage::Selected)?;
            return Ok(false);
        }
        // Read before the keys go: a key of the human's from here on means the box is no longer
        // only Muster's text (`untouched_since_typed`).
        let human = hub.human_input_of(id).map(|(seq, _)| seq);
        if !write_prompt_input(hub, id, generation, adapter, &bytes, PromptKey::Paste)? { return requeue(item); }
        hub.injection.typed.lock().insert(id, human);
        item.attempts += 1;
    }
    hub.injection.edit(id, |q| {
        if q.generation == generation { q.last_sent = Some(item.text.clone()); }
    })?;
    let extra = Duration::from_millis((bytes.len() as u64 / 50).min(900));
    tokio::time::sleep(SUBMIT_DELAY_MIN + extra).await;
    // Something took over while we typed; don't press Enter into it.
    let why = unsafe_to_type(hub, id, adapter, generation);
    if matches!(why, Some(Unsafe::OtherView(_))) { item.attempts = item.attempts.saturating_sub(1); }
    match after_typing(why, item.attempts) {
        AfterTyping::Submit => {}
        AfterTyping::Requeue => {
            tracing::debug!(session = id, "dialog opened while typing; prompt requeued");
            return requeue(item);
        }
        AfterTyping::TakeBack => return take_back_typed(hub, id, generation, adapter, item).await,
        AfterTyping::Fail(msg) => anyhow::bail!("{msg}. {}", left_in_box(hub, id, adapter, &item)),
    }
    let seq_before: Option<u64> = {
        let _op = item.panel.as_ref().map(|_| hub.panels.operations.lock());
        // Checked last thing before any key below (Ctrl-C, Enter): one switch to a subagent
        // after the check above would send it there (Ctrl-C would stop that subagent). The text
        // stays in the main box and the next attempt clears it as ours. The human's own keys
        // don't pass through Muster, so a switch inside this last instant can't be excluded.
        if hub.screen(id).is_some_and(|s| adapter.other_view(&s).is_some()) {
            item.attempts = item.attempts.saturating_sub(1);
            return requeue(item);
        }
        // Checked again right before Enter (the rules may have changed while it was typed).
        if let Some(why) = withheld(hub, id, info.kind, &item, false)? {
            return take_out(hub, id, generation, adapter, &item, why);
        }
        // Its turn is OpenRouter spend from now on, even before the screen shows it working.
        if let Some(a) = hub.agents().by_session(id)
            && hub.session(id).is_some_and(|s| s.provider == crate::openrouter::Provider::OpenRouter)
        {
            hub.spend.note_submitted(a.id);
        }
        let seq_before = hub.output_seq(id);
        // Refused only by the last look (Antigravity's turn went on, a dialog, an unreadable box; a
        // handoff taken back this instant): the typed text is taken back below, outside the panels lock.
        write_prompt_input(hub, id, generation, adapter, &adapter.submit_bytes(), PromptKey::Submit(&item))?.then_some(seq_before)
    };
    let Some(seq_before) = seq_before else { return take_back_typed(hub, id, generation, adapter, item).await };

    // 3. Verify. Submit once more only if our text demonstrably still sits in the input box
    //    (or the box is unreadable and nothing happened at all).
    match accepted(hub, id, generation, adapter, &item.text, seq_before, VERIFY_FOR).await {
        Outcome::Accepted => { crate::mcp::communication::accepted(hub, id, &item.text); return Ok(true); },
        Outcome::Gone => anyhow::bail!("the session exited"),
        Outcome::Pending => {}
    }
    if unsafe_to_type(hub, id, adapter, generation).is_some() {
        return Ok(true);
    }
    let in_box = || composer(hub, id, adapter).is_some_and(|c| box_holds(&c, &item.text));
    let seq_before = {
        let _op = item.panel.as_ref().map(|_| hub.panels.operations.lock());
        // Every Enter needs what the first one needed. Only text still in the box is known not to
        // have gone in, and is taken back out; else the first Enter may have worked: no second one.
        if let Some(why) = withheld(hub, id, info.kind, &item, true)? {
            tracing::info!(session = id, "a prompt not accepted yet may not be submitted any more");
            return if in_box() { take_out(hub, id, generation, adapter, &item, why) } else { Ok(true) };
        }
        tracing::debug!(session = id, "prompt not accepted yet; submitting again");
        mark_stage(hub, id, generation, Stage::Submitting)?;
        let seq_before = hub.output_seq(id);
        if !write_prompt_input(hub, id, generation, adapter, &adapter.submit_bytes(), PromptKey::Again(&item))? { return Ok(true); }
        seq_before
    };
    match accepted(hub, id, generation, adapter, &item.text, seq_before, VERIFY_RETRY_FOR).await {
        Outcome::Accepted => { crate::mcp::communication::accepted(hub, id, &item.text); return Ok(true); },
        Outcome::Gone => anyhow::bail!("the session exited"),
        Outcome::Pending => {}
    }

    // 4. Still sitting in the box: take it back out and retry later.
    if in_box() && unsafe_to_type(hub, id, adapter, generation).is_none() {
        // Enter was pressed (twice): the stage stays Submitting, so a review never says it wasn't.
        clear_typed(hub, id, generation, adapter, &item)?;
        if item.handoff == Some(HandoffPart::Clear) { clearing_undone(hub, id, None)?; }
        if item.attempts < MAX_ATTEMPTS {
            return requeue(item);
        }
        anyhow::bail!("the agent did not accept the prompt after {MAX_ATTEMPTS} attempts");
    }
    // No readable input box and no visible reaction (e.g. a silent shell command): assume it
    // landed rather than typing it twice.
    Ok(true)
}

fn mark_stage(hub: &Hub, id: SessionId, generation: Option<u64>, stage: Stage) -> anyhow::Result<()> {
    hub.injection.edit(id, |q| {
        if q.generation != generation { return Err(anyhow::anyhow!("the terminal run changed")) }
        let active = q.active.as_mut().ok_or_else(|| anyhow::anyhow!("the prompt delivery was cancelled"))?;
        active.stage = stage;
        Ok(())
    })?
}

enum Outcome {
    Accepted,
    Pending,
    Gone,
}

async fn accepted(
    hub: &Hub,
    id: SessionId,
    generation: Option<u64>,
    adapter: &dyn Adapter,
    text: &str,
    seq_before: u64,
    within: Duration,
) -> Outcome {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if hub.pty_generation(id) != generation { return Outcome::Gone }
        let Some(info) = hub.session(id) else {
            return Outcome::Gone;
        };
        match info.state {
            AgentState::Exited => return Outcome::Gone,
            AgentState::Idle | AgentState::Starting => {}
            // Working, or the agent reacted with a prompt/question/error: it took the input.
            _ => return Outcome::Accepted,
        }
        match composer(hub, id, adapter) {
            // Readable input box: accepted once our text left it and the screen moved on.
            Some(c) => {
                if !box_holds(&c, text) && hub.output_seq(id) > seq_before {
                    return Outcome::Accepted;
                }
            }
            // Unknown input box (shells): any output after the submit counts.
            None => {
                if hub.output_seq(id) > seq_before {
                    return Outcome::Accepted;
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Outcome::Pending;
        }
    }
}

/// Answer the permission prompt on screen. `from` is logged ("human", "device:<id>").
/// `seen` = the `(state_seq, state_since)` of the prompt the caller saw; if the session has
/// moved on since (another prompt, none, or this one already answered), refuse rather than
/// answer something the caller never saw.
pub fn approve(
    hub: &Arc<Hub>,
    id: SessionId,
    decision: Decision,
    from: &str,
    seen: (Option<u64>, Option<i64>),
) -> anyhow::Result<()> {
    let info = hub
        .session(id)
        .ok_or_else(|| anyhow::anyhow!("no such session: {id}"))?;
    let adapter = adapter_for(info.kind);
    let generation = hub.pty_generation(id);
    let screen = hub
        .screen(id)
        .ok_or_else(|| anyhow::anyhow!("session {id} has no screen"))?;
    let Some(bytes) = adapter.approve_bytes(decision, &screen) else {
        if decision == Decision::ApproveAlways
            && adapter.approve_bytes(Decision::Approve, &screen).is_some()
        {
            anyhow::bail!(
                "the prompt in session {id} has no \"don't ask again\" option; approve once instead"
            );
        }
        anyhow::bail!(
            "session {id} shows no permission prompt muster can answer (state: {}); answer it in the terminal",
            info.state.as_str()
        );
    };
    if info.kind == SessionKind::Antigravity && (seen.0.is_some() || seen.1.is_some()) {
        let visible = adapter.detect_from_screen(&screen, info.state);
        anyhow::ensure!(info.state == AgentState::NeedsApproval && visible.is_some_and(|u|
            u.state == info.state && u.detail == info.state_detail),
            "stale: session {id}'s visible request differs from the approval shown; check it again");
    }
    // Claim only once the keys are chosen (a prompt muster can't answer isn't consumed), then
    // make sure the screen they were chosen from is still the one on display: the detector
    // lags the screen, so a new prompt can be up before `state_seq` moves.
    hub.claim_prompt(id, seen.0, seen.1)?;
    if seen.0.is_some() || info.kind == SessionKind::Antigravity {
        let unchanged = hub.screen(id).is_some_and(|now| {
            now.lines == screen.lines || (info.kind == SessionKind::Antigravity
                && adapter.detect_from_screen(&now, info.state) == adapter.detect_from_screen(&screen, info.state)
                && adapter.approve_bytes(decision, &now).as_ref() == Some(&bytes))
        });
        anyhow::ensure!(unchanged, "stale: session {id}'s screen changed while answering; check it again");
    }
    hub.write_input_generation(id, generation, &bytes)?;
    hub.log_event(
        Some(info.channel_id),
        Some(id),
        EventKind::Approval,
        serde_json::json!({"session_id": id, "decision": decision, "from": from}),
    );
    Ok(())
}

pub fn interrupt(hub: &Arc<Hub>, id: SessionId) -> anyhow::Result<()> {
    let info = hub
        .session(id)
        .ok_or_else(|| anyhow::anyhow!("no such session: {id}"))?;
    hub.write_input(id, &adapter_for(info.kind).interrupt_bytes())
}

/// Queued panel batches are discarded with the rest: the human chose to drop them.
pub fn clear_queue(hub: &Arc<Hub>, id: SessionId) -> anyhow::Result<()> {
    hub.injection.edit_with(id, Unsent::Discard, |q| {
        q.items.clear();
        if !q.busy { q.active = None; q.blocked = false; }
    })?;
    sync_queued(hub, id);
    Ok(())
}

/// The human reviewed an uncertain delivery: forget that record and resume the prompts
/// waiting behind it. Never resends the uncertain prompt or undoes typed input.
pub fn resume_queue(hub: &Arc<Hub>, id: SessionId) -> anyhow::Result<()> {
    let resumed = hub.injection.edit(id, |q| {
        if !q.blocked || q.busy { return false }
        q.active = None;
        q.blocked = false;
        true
    })?;
    anyhow::ensure!(resumed, "session {id} has no paused delivery to resume");
    sync_queued(hub, id);
    kick(hub.clone(), id);
    Ok(())
}

/// Background tasks (queue draining). Called once at daemon start.
pub fn spawn_tasks(hub: Arc<Hub>) {
    let mut settlements = hub.injection.settlements.lock().take().expect("one injector per backend");
    let mut rx = hub.subscribe();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut ticks = 0u32;
        loop {
            tokio::select! {
                Some(letter) = settlements.recv() => {
                    if let Err(e) = letter.publish(&hub) { tracing::warn!("publishing prompt outcome: {e:#}"); }
                }
                ev = rx.recv() => match ev {
                    Ok(ServerEvent::SessionUpserted(info)) => {
                        let has_items = hub.injection.inner.lock().get(&info.id).is_some_and(|q| !q.items.is_empty());
                        if has_items {
                            kick(hub.clone(), info.id);
                        }
                    }
                    Ok(ServerEvent::SessionRemoved { id }) => {
                        drop_queue(&hub, id);
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break,
                },
                _ = tick.tick() => {
                    let ids: Vec<SessionId> = hub.injection.inner
                        .lock()
                        .iter()
                        .filter(|(_, q)| !q.items.is_empty() && !q.busy)
                        .map(|(id, _)| *id)
                        .collect();
                    // Before this tick's kicks: a worker's claim would hide the gate it checks.
                    watch_stalls(&hub);
                    ticks = ticks.wrapping_add(1);
                    if ticks % HELD_CHECK_EVERY == 0 { watch_held(&hub, crate::model::now_ms()); }
                    if !hub.injection.returns.lock().is_empty() { return_unsent(&hub); }
                    for id in ids {
                        kick(hub.clone(), id);
                    }
                }
            }
        }
    });
}

#[cfg(test)]
#[path = "inject_delivery_tests.rs"]
mod delivery_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// Review finding 3: at 34 columns the first 24 characters of a message wrap over two rows,
    /// so the check after Enter missed a prompt still in the box and called it delivered.
    #[test]
    fn a_prompt_wrapped_in_a_narrow_box_is_still_found_there() {
        let agy = adapter_for(SessionKind::Antigravity);
        let narrow = crate::adapters::tui::testutil::snap(include_str!("adapters/fixtures/antigravity_typed_34_cols.txt"));
        let in_box = agy.composer_text(&narrow).unwrap();
        assert!(in_box.contains("from\n  demo-agent"), "the probe wraps: {in_box:?}");
        assert!(box_holds(&in_box, "[muster msg 3872 from demo-agent origin=human hop=2]\nanswer writing issue demo/app#1335"));
        assert!(!box_holds(&in_box, "[muster msg 3873 from demo-agent origin=human hop=2]\nsomething else"));
    }

    #[test]
    fn antigravity_another_sessions_callback_during_paste_does_not_park_the_prompt() {
        let any = some_item();
        let hub = hub_fixture();
        hub.test_unconfirmed_launch(1, true, "");
        hub.edit_session_for_test(1, |s| { s.kind = SessionKind::Antigravity; s.state = AgentState::Idle; });
        let dir = std::env::temp_dir().join(crate::paths::random_token());
        let path = dir.join("hooks.sqlite");
        hub.hook_inbox_path.set(path.clone()).unwrap();
        *hub.callback_inbox.lock() = Some(crate::hook_inbox::Inbox::open(&path).unwrap());
        let mut writer = crate::hook_inbox::Inbox::open(&path).unwrap();
        let pasted = write_antigravity_input(&hub, 1, adapter_for(SessionKind::Antigravity), PromptKey::Paste, || {
            writer.enqueue("another-session", "state", br#"{"agent_state":"idle"}"#).unwrap();
            Some(crate::adapters::tui::testutil::snap(include_str!("adapters/fixtures/antigravity_idle_auto.txt")))
        }, |_| Ok(true)).unwrap();
        assert!(pasted);
        assert_eq!(writer.next(None).unwrap().unwrap().token, "another-session");
        // An approval committed for this run during the screen read blocks either key,
        // even while the background consumer is busy processing an unrelated callback.
        let consumer = hub.callback_inbox.lock();
        for key in [PromptKey::Paste, PromptKey::Again(&any)] {
            let wrote = write_antigravity_input(&hub, 1, adapter_for(SessionKind::Antigravity), key, || {
                writer.enqueue("run-token", "state", br#"{"tool_confirmation_pending":true}"#).unwrap();
                Some(crate::adapters::tui::testutil::snap(include_str!("adapters/fixtures/antigravity_idle_auto.txt")))
            }, |_| panic!("input into an approval")).unwrap();
            assert!(!wrote);
            assert_eq!(hub.session(1).unwrap().state, AgentState::NeedsApproval);
        }
        drop(consumer);
        drop((writer, hub));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 1 Dec, the writer (Antigravity): it went idle at 11:58:58 while a background `deno task
    /// test` ran, and its run went on at 11:59:07 when the test ended. Muster typed a queued
    /// message into that idle with the terminal 34 columns wide; the check before Enter read the
    /// box as "not visible" and paused the delivery for review, the text left in the box (34
    /// minutes, five messages held). Real agy screens of that sequence: the 34-column box is read
    /// and Enter pressed; and a turn that resumes between typing and Enter is never submitted
    /// into nor paused for review: Muster takes its own text back out (Ctrl-U per line, checked)
    /// and puts the message back in the queue.
    /// #95: a queued slash command opens agy's command menu, whose own footer line starts with
    /// `esc to cancel`. That is the menu's hint, not a running turn: Enter must go, not a take-back.
    #[test]
    fn antigravity_queued_slash_command_is_submitted_through_its_command_menu() {
        let any = some_item();
        use crate::adapters::tui::testutil::snap;
        let agy = adapter_for(SessionKind::Antigravity);
        let hub = hub_fixture();
        hub.test_unconfirmed_launch(1, true, "");
        hub.edit_session_for_test(1, |s| { s.kind = SessionKind::Antigravity; s.state = AgentState::Idle; });
        let key = |key: PromptKey<'_>, screen: &crate::adapters::ScreenSnapshot| {
            write_antigravity_input(&hub, 1, agy, key, || Some(screen.clone()), |_| Ok(true)).unwrap()
        };
        // Captured (agy 1.5.13, `/clear`); 5 Dec 2026 agy 1.5.21 drew the same menu for `/exit`.
        let clear = include_str!("adapters/fixtures/antigravity_slash_menu.txt");
        let exit = clear.replace("> /clear  Clear conversation and start a new one", "> /exit  Exit the CLI")
            .replace("> /clear", "> /exit");
        // What Muster typed, as `send_inner` records it: the text, and the human's key count then.
        let typed = |text: &str| {
            hub.injection.edit(1, |q| q.last_sent = Some(text.into())).unwrap();
            hub.injection.typed.lock().insert(1, hub.human_input_of(1).map(|(seq, _)| seq));
        };
        // The captured hint reflowed for a phone, with only "tab Complete" above the footer.
        let mut narrow = snap(include_str!("adapters/fixtures/antigravity_slash_menu_34_cols.txt"));
        narrow.cols = 34;
        for (text, screen) in [("/clear", snap(clear)), ("/exit", snap(&exit)), ("/exit", narrow)] {
            assert_eq!(agy.composer_text(&screen).as_deref(), Some(text));
            assert_ne!(agy.detect_from_screen(&screen, AgentState::Idle).map(|u| u.state), Some(AgentState::Working), "{text}");
            assert_eq!(screen_unsafe(agy, &screen, AgentState::Idle), None, "{text}");
            assert_eq!(after_typing(screen_unsafe(agy, &screen, AgentState::Idle), 1), AfterTyping::Submit, "{text}");
            typed(text);
            assert!(key(PromptKey::Again(&any), &screen), "Enter refused on the menu for {text}");
        }
        // Muster typed `/exit` and the human replaced it with `/clear` before Enter: Enter would run
        // the human's command, so it isn't pressed. The same once any key of theirs arrived since.
        typed("/exit");
        assert!(!key(PromptKey::Again(&any), &snap(clear)), "Enter ran a slash command Muster didn't type");
        hub.note_human_keys(1, b"x");
        assert!(!key(PromptKey::Again(&any), &snap(&exit)), "Enter after a key of the human's");
        // An ordinary message keeps today's check: a readable box is enough.
        let message = include_str!("adapters/fixtures/antigravity_typed_34_cols.txt");
        assert!(key(PromptKey::Again(&any), &snap(message)));
        // A turn that really runs still reads as working, menu or not: agy's own footer, with no
        // menu hint above it, and the callback's state.
        let running = snap(&clear.replace("  ↑/↓ Navigate · enter Select · tab Complete", ""));
        assert_eq!(screen_unsafe(agy, &running, AgentState::Idle), Some(Unsafe::Working));
        assert_eq!(screen_unsafe(agy, &snap(clear), AgentState::Working), Some(Unsafe::Working));
    }

    #[test]
    fn a_turn_that_resumes_between_typing_and_enter_takes_the_text_back() {
        let any = some_item();
        use crate::adapters::tui::testutil::snap;
        let agy = adapter_for(SessionKind::Antigravity);
        let hub = hub_fixture();
        hub.test_unconfirmed_launch(1, true, "");
        hub.edit_session_for_test(1, |s| { s.kind = SessionKind::Antigravity; s.state = AgentState::Idle; });
        let typed = "[muster msg 3872 from demo-agent origin=human hop=2]\nanswer writing issue demo/app#1335";
        let in_box = "> [muster msg 3872 from demo-agent origin=human hop=2]\n  answer writing issue demo/app#1335";
        let fixture = |text: &str| snap(text);
        // 11:58:58, idle while the test runs in the background: the box is empty, Muster may type.
        let waiting = fixture(&include_str!("adapters/fixtures/antigravity_task_wait_typed.txt").replace(in_box, ">"));
        assert_eq!(screen_unsafe(agy, &waiting, AgentState::Idle), None);
        let key = |key: PromptKey<'_>, screen: &crate::adapters::ScreenSnapshot| {
            write_antigravity_input(&hub, 1, agy, key, || Some(screen.clone()), |_| Ok(true)).unwrap()
        };
        assert!(key(PromptKey::Paste, &waiting));
        // Right after the paste, 34 columns wide (captured): the check before Enter lets it go.
        let typed_34 = fixture(include_str!("adapters/fixtures/antigravity_typed_34_cols.txt"));
        assert_eq!(after_typing(screen_unsafe(agy, &typed_34, AgentState::Idle), 1), AfterTyping::Submit);
        assert!(key(PromptKey::Again(&any), &typed_34));
        // 11:59:07, the run went on with Muster's text still in the box. Its screen can say so
        // before its callback does: either way Enter is not pressed and nothing is paused.
        let resumed = fixture(include_str!("adapters/fixtures/antigravity_working_typed_task.txt"));
        for state in [AgentState::Idle, AgentState::Working] {
            hub.edit_session_for_test(1, |s| s.state = state);
            assert_eq!(screen_unsafe(agy, &resumed, state), Some(Unsafe::Working), "{state:?}");
            assert_eq!(after_typing(screen_unsafe(agy, &resumed, state), 1), AfterTyping::TakeBack);
            // Each take-back counts: at the last attempt the text stays and the delivery stops for
            // review, so no prompt can keep the queue in a loop (review finding 2).
            assert!(matches!(after_typing(screen_unsafe(agy, &resumed, state), MAX_ATTEMPTS), AfterTyping::Fail(_)));
            assert!(!key(PromptKey::Again(&any), &resumed), "Enter into a running turn ({state:?})");
            // The box shows exactly what was typed, with no key since: Ctrl-U per line takes it back.
            assert_eq!(take_back_step(agy, &resumed, state, typed, true), TakeBack::Keys(vec![0x15; 3]));
        }
        // agy after those keys, mid-run (captured): the box is empty, so the prompt goes back in
        // the queue (the attempt counted).
        let cleared = fixture(include_str!("adapters/fixtures/antigravity_working_cleared.txt"));
        assert_eq!(agy.composer_text(&cleared).as_deref(), Some(""));
        // Never the human's text: a key since, other text in the box, or a dialog (keys would answer it).
        assert_eq!(take_back_step(agy, &resumed, AgentState::Working, typed, false), TakeBack::Review);
        let edited = fixture(&include_str!("adapters/fixtures/antigravity_working_typed_task.txt").replace("demo/app#1335", "demo/app#1335 and mine"));
        assert_eq!(take_back_step(agy, &edited, AgentState::Working, typed, true), TakeBack::Review);
        assert_eq!(take_back_step(agy, &resumed, AgentState::NeedsApproval, typed, true), TakeBack::Requeue);
        // At a narrow width (the writer's tab, 12:30) the box still reads, wrapped mid-word.
        let narrow = fixture(include_str!("adapters/fixtures/antigravity_typed_narrow.txt"));
        let narrow_typed = "[muster msg 3872 from sample-agent-alpha origin=human hop=2]\nanswer writing issue example-org/sample-project#1335";
        assert_eq!(take_back_step(agy, &narrow, AgentState::Idle, narrow_typed, true), TakeBack::Keys(vec![0x15; 3]));
        // Paused for review all the same (no screen to read): the notice names the message, not its text.
        let review = wait_from(634, &WaitFacts { pending: true, blocked: true, typed_unsent: Some("message 3872".into()), ..WaitFacts::default() }).unwrap();
        assert!(review.needs_human && review.text.contains("Muster typed message 3872 into the input box but did not press Enter"), "{}", review.text);
        assert!(review.text.contains("`muster queue 634 --resume`") && !review.text.contains("writing issue"));
        let source = crate::agents::Source::Chain(crate::agents::Prov { origin: crate::agents::Origin::Human, hop: 2, msg_id: Some(3872) });
        assert_eq!(delivery_label(&Item { source, ..plain(1, typed) }), "message 3872");
    }

    /// Muster's own leftover in agy's box (a dialog came up before Enter, or a delivery was
    /// resumed after review) is cleared before the next prompt only while it is exactly what Muster
    /// typed and the human has pressed no key since; otherwise it is a draft and waits for them.
    /// Claude's box has a clearing key: its leftover is cleared as before.
    #[test]
    fn only_muster_s_own_untouched_text_is_cleared_from_antigravity_s_box() {
        let hub = hub();
        let agy = adapter_for(SessionKind::Antigravity);
        let typed = "[muster msg 3872 from demo-agent origin=human hop=2]\nanswer writing issue demo/app#1335";
        let in_box = agy.composer_text(&crate::adapters::tui::testutil::snap(include_str!("adapters/fixtures/antigravity_task_wait_typed.txt"))).unwrap();
        assert!(same_text(&in_box, typed) && !same_text("", typed) && !same_text(&in_box, "answer writing issue demo/app#1335"));
        hub.injection.edit(1, |q| q.last_sent = Some(typed.into())).unwrap();
        // Typed by a backend that forgot when (a restart): never cleared.
        assert_eq!(clearing_keys(&hub, 1, agy, &in_box, false), None);
        hub.injection.typed.lock().insert(1, hub.human_input_of(1).map(|(seq, _)| seq));
        assert_eq!(clearing_keys(&hub, 1, agy, &in_box, false), Some(vec![0x15; 3]));
        assert_eq!(clearing_keys(&hub, 1, agy, &format!("{in_box} and mine"), true), None, "never the human's draft, even clear_first");
        hub.note_human_keys(1, b"x");
        assert_eq!(clearing_keys(&hub, 1, agy, &in_box, false), None, "a key since: it may be the human's now");
        let claude = adapter_for(SessionKind::Claude);
        assert_eq!(clearing_keys(&hub, 1, claude, &in_box, false), Some(vec![0x03]));
        assert_eq!(clearing_keys(&hub, 1, claude, "my own draft", false), None);
        assert_eq!(agy.take_back_bytes("one line"), Some(vec![0x15]));
        assert_eq!(agy.take_back_bytes("one\r\n\ntwo"), Some(vec![0x15; 5]));
    }

    /// The Claude path, checked for the same flaw: a Claude Code turn can also start by itself
    /// after an idle (a background task's result), but its box reads while it works and Enter
    /// is taken as the next prompt, so Muster neither pauses nor leaves text behind there.
    #[test]
    fn a_claude_turn_that_resumes_takes_the_enter() {
        use crate::adapters::tui::testutil::snap;
        let claude = adapter_for(SessionKind::Claude);
        let working = snap(&include_str!("adapters/fixtures/claude_running_tool.txt")
            .replacen("\n❯\n", "\n❯ [muster msg 7 from lead origin=human hop=1] check the build\n", 1));
        assert_eq!(claude.composer_text(&working).as_deref(), Some("[muster msg 7 from lead origin=human hop=1] check the build"));
        assert_eq!(screen_unsafe(claude, &working, AgentState::Working), None);
        assert_eq!(after_typing(screen_unsafe(claude, &working, AgentState::Working), 1), AfterTyping::Submit);
    }

    #[test]
    fn antigravity_pending_callback_blocks_enter_without_a_menu() {
        let adapter = adapter_for(crate::model::SessionKind::Antigravity);
        let screen = crate::adapters::tui::testutil::snap("redrawing");
        assert_eq!(screen_unsafe(adapter, &screen, AgentState::NeedsApproval), Some(Unsafe::Dialog));
    }

    /// The reported bug: the human viewed the lead's subagent and a queued message for the lead
    /// was typed into it. Real Claude Code screens: subagent on screen (idle or working) blocks
    /// typing; the main conversation, with the same agent list, does not.
    #[test]
    fn a_subagent_on_screen_blocks_typing() {
        use crate::adapters::tui::testutil::snap;
        let claude = adapter_for(crate::model::SessionKind::Claude);
        for (fixture, state) in [
            (include_str!("adapters/fixtures/claude_subagent_view.txt"), AgentState::Idle),
            (include_str!("adapters/fixtures/claude_subagent_view.txt"), AgentState::Working),
            (include_str!("adapters/fixtures/claude_subagent_typed.txt"), AgentState::Idle),
        ] {
            assert_eq!(screen_unsafe(claude, &snap(fixture), state), Some(Unsafe::OtherView("sleeper".into())));
        }
        let main = snap(include_str!("adapters/fixtures/claude_main_with_agents.txt"));
        assert_eq!(screen_unsafe(claude, &main, AgentState::Idle), None);
    }

    /// A possible suggestion counts as an empty box only while idle and untouched since: a
    /// draft the human typed after the turn ended (cursor moved back to its start with Home)
    /// stays a draft. 4 Nov: the lead went idle at 15:01:38 with no keys after, so the queued
    /// messages should have gone; the human's 15:24 question came after the 15:22 idle.
    #[test]
    fn suggestion_only_when_untouched_since_idle() {
        let idle_at = 1_000_000;
        assert!(untouched_since_idle(AgentState::Idle, idle_at, None));
        assert!(untouched_since_idle(AgentState::Idle, idle_at, Some(idle_at - 60_000)));
        assert!(!untouched_since_idle(AgentState::Idle, idle_at, Some(idle_at + 5_000)));
        assert!(!untouched_since_idle(AgentState::Idle, idle_at, Some(idle_at)));
        assert!(!untouched_since_idle(AgentState::Working, idle_at, None));
    }

    /// A hub over an in-memory store with one Claude session (1) and no terminal host.
    fn hub() -> Arc<Hub> {
        let store = crate::store::Store::open_memory().unwrap();
        store.insert_workspace("test", "/tmp", false, 0).unwrap();
        store.insert_channel(&crate::mcp::guard::test_channel(1)).unwrap();
        let mut info = crate::mcp::guard::test_session(0, None);
        info.kind = crate::model::SessionKind::Claude;
        store.insert_session(&crate::store::StoredSession { info, extra_args: vec![] }).unwrap();
        Hub::new(crate::hub::HubConfig { port: 0, client_token: "fixture".into(), muster_bin: "/bin/true".into(),
            terminal_host: None, openrouter_key: None }, store).unwrap()
    }

    fn plain(generation: u64, text: &str) -> Item {
        Item { generation: Some(generation), text: text.into(), clear_first: false, attempts: 0, draft_noticed: false,
            source: crate::agents::Source::Human, panel: None, handoff: None, new_conversation: false }
    }

    /// Issue #24: an idle agent's queue stopped for hours. Claude Code turns terminal focus
    /// reporting on, so a tab gaining or losing focus sends `ESC [ I` / `ESC [ O`; counted as the
    /// human's typing, it made Claude's dim suggestion read as a draft, and every queued prompt
    /// waited behind it. Focus and mouse reports are not typing; a key still is.
    #[test]
    fn a_focus_change_never_turns_the_suggestion_into_a_draft() {
        let hub = hub();
        let idle_since = crate::model::now_ms() - 1_000;
        let typed_at = |hub: &Hub| hub.human_input_of(1).map(|(_, at)| crate::model::now_ms() - at.elapsed().as_millis() as i64);
        for report in [&b"\x1b[O"[..], b"\x1b[I", b"\x1b[O\x1b[I", b"\x1b[<0;10;5M\x1b[<0;10;5m"] {
            hub.note_human_keys(1, report);
            assert!(untouched_since_idle(AgentState::Idle, idle_since, typed_at(&hub)), "{report:?}");
        }
        hub.note_human_keys(1, b"\x1b[Iy");
        assert!(!untouched_since_idle(AgentState::Idle, idle_since, typed_at(&hub)), "a key after the turn is a draft");
    }

    /// 24 Nov: three jobs for one agent sat 40+ minutes and Muster said so only in
    /// `muster queue`. After 15 minutes the session is marked held (the Needs you box reads
    /// it) with one notice naming the reason and the senders, never the messages' text; it
    /// clears when the queue moves.
    #[test]
    fn prompts_that_wait_15_minutes_are_marked_held_once_and_cleared_when_the_queue_moves() {
        let hub = hub();
        let mut rx = hub.subscribe();
        let notices = |rx: &mut tokio::sync::broadcast::Receiver<ServerEvent>| {
            let mut out = vec![];
            while let Ok(ev) = rx.try_recv() { if let ServerEvent::Notice { text, .. } = ev { out.push(text); } }
            out
        };
        let from = |id: i64, who: &str, body: &str| Item {
            source: crate::agents::Source::Chain(crate::agents::Prov { origin: crate::agents::Origin::Human, hop: 1, msg_id: Some(id) }),
            ..plain(5, &format!("{}\n  {body}", crate::agents::envelope(id, who, crate::agents::Origin::Human, 1)))
        };
        hub.injection.edit(1, |q| {
            q.generation = Some(5);
            q.items.extend([from(7, "lead", "SECRET job one"), from(8, "manager", "SECRET job two"), from(9, "lead", "SECRET job three")]);
        }).unwrap();
        const MIN: i64 = 60_000;
        watch_held(&hub, 0);
        watch_held(&hub, 14 * MIN);
        assert_eq!(hub.session(1).unwrap().queue_held, None);
        assert!(notices(&mut rx).is_empty());
        watch_held(&hub, 15 * MIN);
        let held = hub.session(1).unwrap().queue_held.expect("held after 15 minutes");
        // The fixture has no terminal: its prompts wait because the session is not running.
        assert_eq!((held.since, held.reason.as_str(), held.prompts), (0, "the session is not running", 3));
        assert_eq!(held.senders, ["lead", "manager"]);
        let told = notices(&mut rx);
        assert_eq!(told, ["s0 (session 1): 3 messages have waited 15 min: The session is not running. From lead, manager."]);
        // Later looks: still held, no second notice.
        watch_held(&hub, 16 * MIN);
        watch_held(&hub, 45 * MIN);
        assert!(hub.session(1).unwrap().queue_held.is_some());
        assert!(notices(&mut rx).is_empty());
        assert!(!serde_json::to_string(&hub.session(1).unwrap()).unwrap().contains("SECRET"));
        // The oldest prompt is typed: the queue moved, so the mark goes; the rest wait anew.
        hub.injection.edit(1, |q| { q.items.pop_front(); }).unwrap();
        watch_held(&hub, 46 * MIN);
        assert_eq!(hub.session(1).unwrap().queue_held, None);
        watch_held(&hub, 61 * MIN);
        assert_eq!(hub.session(1).unwrap().queue_held.map(|h| (h.since, h.prompts)), Some((46 * MIN, 2)));
        assert_eq!(notices(&mut rx).len(), 1);
        // The queue empties: nothing is held.
        hub.injection.edit(1, |q| q.items.clear()).unwrap();
        watch_held(&hub, 62 * MIN);
        assert_eq!(hub.session(1).unwrap().queue_held, None);
        assert!(hub.injection.held.lock().is_empty());
        // Muster's own startup step alone is not a held message, and a prompt being typed is
        // still tracked while it is out of the list.
        hub.injection.edit(1, |q| q.items.push_back(Item { new_conversation: true, ..plain(5, "/mcp") })).unwrap();
        watch_held(&hub, 63 * MIN);
        watch_held(&hub, 90 * MIN);
        assert_eq!(hub.session(1).unwrap().queue_held, None);
        assert!(notices(&mut rx).is_empty());
        hub.injection.edit(1, |q| { q.items.clear(); q.active = Some(Active { item: plain(5, "one"), stage: Stage::Selected }); }).unwrap();
        watch_held(&hub, 91 * MIN);
        assert_eq!(hub.injection.held.lock().len(), 1);
    }

    /// The oldest prompt keeps its identity while it is typed, requeued and retried.
    #[test]
    fn a_retried_prompt_is_still_the_same_oldest_prompt() {
        let a = plain(5, "one");
        assert_eq!(head_key(&a), head_key(&Item { attempts: 2, draft_noticed: true, clear_first: true, ..a.clone() }));
        assert_ne!(head_key(&a), head_key(&plain(5, "two")));
    }

    /// Each reason a queue waits, in the order they are checked, and whether only the human can
    /// end it.
    #[test]
    fn a_waiting_queue_says_why() {
        let ready = WaitFacts { pending: true, live: true, same_run: true, state: Some(AgentState::Idle), ready: true, ..WaitFacts::default() };
        let w = |f: WaitFacts| wait_from(41, &f).map(|w| (w.text, w.needs_human));
        assert_eq!(w(ready.clone()), None, "nothing in the way: it is about to be typed");
        assert_eq!(w(WaitFacts { pending: false, ..ready.clone() }), None);
        let human = |f: WaitFacts, says: &str| {
            let (text, needs_human) = w(f).unwrap();
            assert!(needs_human && text.contains(says), "{text}");
        };
        let by_itself = |f: WaitFacts, says: &str| {
            let (text, needs_human) = w(f).unwrap();
            assert!(!needs_human && text.contains(says), "{text}");
        };
        human(WaitFacts { blocked: true, delivering: true, ..ready.clone() }, "`muster queue 41 --resume`");
        by_itself(WaitFacts { carry: true, live: false, ..ready.clone() }, "restart");
        by_itself(WaitFacts { delivering: true, ..ready.clone() }, "being typed now");
        by_itself(WaitFacts { live: false, ..ready.clone() }, "not running");
        by_itself(WaitFacts { same_run: false, ..ready.clone() }, "previous run");
        human(WaitFacts { interrupted: true, ..ready.clone() }, "Continue typing");
        by_itself(WaitFacts { head_held: true, ..ready.clone() }, "fresh start");
        human(WaitFacts { state: Some(AgentState::NeedsApproval), ready: false, ..ready.clone() }, "permission prompt");
        human(WaitFacts { state: Some(AgentState::AskingQuestion), ready: false, ..ready.clone() }, "question");
        by_itself(WaitFacts { state: Some(AgentState::Working), ready: false, ..ready.clone() }, "once the agent is idle (now working)");
        // Only that one is the agent's own turn (a held queue counts it by the hour, src/held.rs).
        assert!(wait_from(41, &WaitFacts { state: Some(AgentState::Working), ready: false, ..ready.clone() }).unwrap().busy);
        assert!(!wait_from(41, &WaitFacts { state: Some(AgentState::Starting), ready: false, ..ready.clone() }).unwrap().busy);
        assert!(!wait_from(41, &WaitFacts { draft: true, ..ready.clone() }).unwrap().busy);
        human(WaitFacts { screen: Some(Unsafe::Dialog), ..ready.clone() }, "dialog");
        human(WaitFacts { screen: Some(Unsafe::OtherView("sleeper".into())), ..ready.clone() }, "subagent sleeper");
        // A working subagent on screen: still the human's to switch back, not a wait for idle.
        human(WaitFacts { screen: Some(Unsafe::OtherView("sleeper".into())), state: Some(AgentState::Working), ready: false, ..ready.clone() }, "subagent sleeper");
        human(WaitFacts { state: Some(AgentState::Error), ready: false, ..ready.clone() }, "error");
        human(WaitFacts { state: Some(AgentState::Stuck), ready: false, ..ready.clone() }, "stuck");
        by_itself(WaitFacts { screen: Some(Unsafe::Gone("the terminal host is unavailable")), ..ready.clone() }, "terminal host");
        human(WaitFacts { draft: true, ..ready.clone() }, "unsent text is in the input box");
    }

    /// Start fresh on a running agent: prompts never typed survive its restart, now for the new
    /// run, behind the start's own first prompt; a panel batch and a self handoff go as on any exit.
    #[test]
    fn a_fresh_start_keeps_the_prompts_never_typed() {
        let hub = hub();
        let handoff = Item { handoff: Some(HandoffPart::Clear), ..plain(5, "/clear") };
        let agent = |hop| crate::agents::Source::Chain(crate::agents::Prov { origin: crate::agents::Origin::Human, hop, msg_id: None });
        hub.injection.edit(1, |q| {
            q.generation = Some(5);
            q.items.extend([plain(5, "answer Q3: a"), handoff, Item { source: agent(0), ..plain(5, "msg 12") },
                Item { source: agent(2), ..plain(5, "from builder-2") }]);
            q.active = Some(Active { item: plain(5, "msg 11"), stage: Stage::Selected });
        }).unwrap();
        carry_over(&hub, 1).unwrap();
        // A prompt queued for the old run before it stops is kept too (same run: carry stays).
        hub.injection.edit(1, |q| { rebase(q, Some(5)); q.items.push_back(plain(5, "msg 13")); }).unwrap();
        // The old run exits.
        drop_queue(&hub, 1);
        let q = hub.injection.inner.lock().get(&1).cloned().unwrap();
        assert!(q.carry && q.generation.is_none() && q.active.is_none() && !q.busy);
        assert_eq!(q.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["msg 11", "answer Q3: a", "msg 13"]);
        assert_eq!(q.parked_from, Some(5));
        // Another agent's message goes back to its sender (the restart may change permissions),
        // also one sent at human origin, hop 0, with no message record from the human.
        let returned: Vec<String> = hub.injection.returns.lock().iter().map(|i| i.text.clone()).collect();
        assert_eq!(returned, ["msg 12", "from builder-2"]);
        // A send that still addressed the stopped run (5): the human's joins the parked prompts,
        // an agent's is refused; neither takes them back to run 5.
        let late = |item: Item| hub.injection.edit(1, |q| { rebase(q, Some(5)); join_parked(&hub, q, &item)?; q.items.push_back(item); anyhow::Ok(()) });
        assert!(late(plain(5, "msg 14")).unwrap().is_ok());
        assert!(late(Item { source: agent(1), ..plain(5, "late from builder-2") }).unwrap().is_err());
        // A worker that read run 5 before it stopped doesn't adopt them for it.
        hub.injection.edit(1, |q| adopt(q, Some(5))).unwrap();
        let q = hub.injection.inner.lock().get(&1).cloned().unwrap();
        assert!(parked(&q));
        assert_eq!(q.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["msg 11", "answer Q3: a", "msg 13", "msg 14"]);
        // Kept across a backend restart too (saved with the queue).
        let reloaded = Queues::load(hub.store()).unwrap();
        assert!(reloaded.inner.lock().get(&1).is_some_and(|q| q.carry && q.items.len() == 4 && q.parked_from == Some(5)));
        // The new run (6) starts with a prompt of its own: it goes first.
        prepare_initial(&hub, 1, 6, "read memory/ first".into(), crate::agents::Source::Human).unwrap();
        let q = hub.injection.inner.lock().get(&1).cloned().unwrap();
        assert!(!q.carry && q.generation == Some(6));
        assert_eq!(q.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["read memory/ first", "msg 11", "answer Q3: a", "msg 13", "msg 14"]);
        assert!(q.items.iter().all(|i| i.generation == Some(6)));
        // A fresh Antigravity run opens a new conversation ahead of all of them, once.
        let args = ["--add-dir=/session/antigravity-workspace".into()];
        prepare_antigravity_mcp(&hub, 1, 6, &args).unwrap();
        prepare_antigravity_mcp(&hub, 1, 6, &args).unwrap();
        let q = hub.injection.inner.lock().get(&1).cloned().unwrap();
        assert_eq!(q.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["/clear", "read memory/ first", "msg 11", "answer Q3: a", "msg 13", "msg 14"]);
        assert!(q.items[0].new_conversation && q.items.iter().skip(1).all(|i| !i.new_conversation));
        assert_eq!(q.items[0].mcp_commands(), ["/mcp", "/clear"]);
        assert_eq!(waiting(&q), 5, "Muster's own step is not a waiting prompt");
        // Saved with the queue; ordinary prompts keep their old format.
        let reloaded = Queues::load(hub.store()).unwrap();
        assert!(reloaded.inner.lock()[&1].items[0].new_conversation);
        assert!(!serde_json::to_string(&q.items[1]).unwrap().contains("new_conversation"));
    }

    #[test]
    fn resumed_antigravity_waits_for_mcp_and_keeps_the_conversation() {
        let hub = hub();
        prepare_initial(&hub, 1, 6, "first prompt".into(), crate::agents::Source::Human).unwrap();
        let mut args = vec!["--conversation=demo".into(), "--add-dir=/repo/memory".into()];
        prepare_antigravity_mcp(&hub, 1, 6, &args).unwrap();
        assert_eq!(hub.injection.inner.lock()[&1].items, [plain(6, "first prompt")]);
        args.push("--add-dir=/session/antigravity-workspace".into());
        prepare_antigravity_mcp(&hub, 1, 6, &args).unwrap();
        let q = hub.injection.inner.lock()[&1].clone();
        assert_eq!(q.items.len(), 2);
        let setup = &q.items[0];
        let history = crate::adapters::tui::testutil::snap(&format!("> previous turn\n{}",
            include_str!("adapters/fixtures/antigravity_idle_auto.txt")));
        assert!(!crate::adapters::antigravity::is_startup_screen(&history));
        assert!(setup.mcp_screen_ok(&history));
        assert_eq!(setup.mcp_commands(), ["/mcp"]);
        assert_eq!(q.items[1].text, "first prompt");
        assert_eq!(waiting(&q), 1);
        assert!(!may_open(&hub, 1, Some(5)));
        assert!(may_open(&hub, 1, Some(6)));
        hub.note_human_keys(1, b"x");
        assert!(!may_open(&hub, 1, Some(6)));
    }

    /// Without a fresh start an exit drops the queue as before. A fresh start whose new run
    /// doesn't come up keeps what it carried for the next start (also across a backend restart),
    /// and says so; a queue a new run took over is never dropped by a late look at the old one.
    #[test]
    fn carried_prompts_wait_for_the_next_start() {
        let hub = hub();
        hub.injection.edit(1, |q| { q.generation = Some(5); q.items.push_back(plain(5, "msg 12")); }).unwrap();
        drop_queue(&hub, 1);
        assert!(hub.injection.inner.lock().get(&1).is_none());
        hub.injection.edit(1, |q| { q.generation = Some(5); q.items.push_back(plain(5, "msg 12")); }).unwrap();
        carry_over(&hub, 1).unwrap();
        drop_queue(&hub, 1);
        let mut notices = hub.subscribe();
        assert_eq!(after_restart(&hub, 1), 1);
        assert!(hub.injection.inner.lock().get(&1).is_some_and(|q| q.carry && q.items.len() == 1));
        let mut said = false;
        while let Ok(event) = notices.try_recv() {
            said |= matches!(event, ServerEvent::Notice { text, .. } if text.contains("wait for its next start"));
        }
        assert!(said);
        // A backend restart keeps them (the session is still down).
        restore(&hub).unwrap();
        assert!(hub.injection.inner.lock().get(&1).is_some_and(|q| q.carry && q.items.len() == 1));
        // A retried start (run 6) with no prompt of its own: its first kick adopts them.
        hub.injection.edit(1, |q| adopt(q, Some(6))).unwrap();
        assert!(hub.injection.inner.lock().get(&1).is_some_and(|q| !q.carry && q.generation == Some(6) && q.items[0].generation == Some(6)));
        // A worker that saw the old run (5) gone must not drop the queue run 6 took over.
        drop_queue_of_run(&hub, 1, Some(Some(5)));
        assert!(hub.injection.inner.lock().get(&1).is_some_and(|q| q.generation == Some(6) && q.items.len() == 1));
    }

    #[test]
    fn dialog_while_typing_requeues_at_front() {
        // Decision: a dialog means "requeue" (until attempts run out), a dead process fails.
        assert_eq!(after_typing(None, 1), AfterTyping::Submit);
        assert_eq!(after_typing(Some(Unsafe::Dialog), 1), AfterTyping::Requeue);
        assert_eq!(after_typing(Some(Unsafe::Dialog), 2), AfterTyping::Requeue);
        assert!(matches!(
            after_typing(Some(Unsafe::Dialog), MAX_ATTEMPTS),
            AfterTyping::Fail(_)
        ));
        // The human opened a subagent's view mid-typing: don't press Enter into it.
        assert_eq!(after_typing(Some(Unsafe::OtherView("sleeper".into())), 1), AfterTyping::Requeue);
        assert_eq!(after_typing(Some(Unsafe::OtherView("sleeper".into())), MAX_ATTEMPTS), AfterTyping::Requeue);
        assert!(matches!(
            after_typing(Some(Unsafe::Gone("the session was removed")), 1),
            AfterTyping::Fail(m) if m.contains("removed")
        ));
        // Requeue puts it ahead of what was queued meanwhile.
        let id = 4_000_000_001;
        let item = |t: &str| Item {
            generation: Some(1),
            text: t.into(),
            clear_first: false,
            attempts: 1,
            draft_noticed: false,
            source: crate::agents::Source::Human, panel: None, handoff: None, new_conversation: false,
        };
        let store = crate::store::Store::open_memory().unwrap();
        let queues = Queues::load(&store).unwrap();
        queues.edit(id, |q| { q.generation = Some(1); q.items.push_back(item("later")); }).unwrap();
        queues.requeue(id, item("interrupted")).unwrap();
        let restored = Queues::load(&store).unwrap();
        let texts: Vec<String> = restored.inner.lock().remove(&id).unwrap()
            .items.into_iter().map(|item| item.text).collect();
        assert_eq!(texts, ["interrupted", "later"]);
        // The next attempt recognizes the leftover text as ours (so it clears it first).
        assert!(box_holds("interrupted", "interrupted"));
    }

    #[test]
    fn recovery_requeues_only_work_that_never_started_typing() {
        for stage in [Stage::Selected, Stage::Typing, Stage::Submitting] {
            let store = crate::store::Store::open_memory().unwrap();
            let queues = Queues::load(&store).unwrap();
            let item = Item { generation: Some(7), text: "run-once".into(), clear_first: false, attempts: 1,
                draft_noticed: false, source: crate::agents::Source::Human, panel: None, handoff: None, new_conversation: false };
            queues.edit(1, |q| {
                q.busy = true;
                q.generation = Some(7);
                q.active = Some(Active { item, stage });
            }).unwrap();
            drop(queues);
            let replacement = Queues::load(&store).unwrap();
            let state = replacement.inner.lock();
            let q = &state[&1];
            assert!(!q.busy);
            assert_eq!(q.generation, Some(7));
            if stage == Stage::Selected {
                assert_eq!(q.items[0].text, "run-once");
                assert!(q.active.is_none() && !q.blocked);
            } else {
                assert!(q.items.is_empty(), "ambiguous input must not be automatically replayed");
                assert!(q.blocked);
                assert_eq!(q.active.as_ref().unwrap().item.text, "run-once");
            }
        }
    }

    #[test]
    fn failed_queue_write_does_not_accept_work_in_memory() {
        let store = crate::store::Store::open_memory().unwrap();
        let queues = Queues::load(&store).unwrap();
        store.fail_runtime_writes_for_test();
        assert!(queues.edit(1, |q| q.last_sent = Some("must-not-be-accepted".into())).is_err());
        assert!(queues.inner.lock().is_empty());
    }

    #[test]
    fn obsolete_delivery_cannot_requeue_into_replacement_run() {
        let store = crate::store::Store::open_memory().unwrap();
        let queues = Queues::load(&store).unwrap();
        queues.edit(1, |q| q.generation = Some(2)).unwrap();
        queues.requeue(1, Item { generation: Some(1), text: "obsolete".into(),
            clear_first: false, attempts: 1, draft_noticed: false,
            source: crate::agents::Source::Human, panel: None, handoff: None, new_conversation: false }).unwrap();
        assert!(queues.inner.lock()[&1].items.is_empty());
        queues.remove(1).unwrap();
        queues.requeue(1, Item { generation: Some(1), text: "removed".into(),
            clear_first: false, attempts: 1, draft_noticed: false,
            source: crate::agents::Source::Human, panel: None, handoff: None, new_conversation: false }).unwrap();
        assert!(queues.inner.lock().is_empty(), "late tasks cannot recreate deleted queues");
    }

    #[test]
    fn an_attempt_neither_changes_the_count_nor_writes_for_busy_alone() {
        let store = crate::store::Store::open_memory().unwrap();
        let queues = Queues::load(&store).unwrap();
        let item = Item { generation: Some(1), text: "later".into(), clear_first: false, attempts: 0,
            draft_noticed: false, source: crate::agents::Source::Human, panel: None, handoff: None, new_conversation: false };
        queues.edit(1, |q| { q.generation = Some(1); q.items.push_back(item.clone()); }).unwrap();
        let count = || waiting(&queues.inner.lock()[&1]);
        assert_eq!(count(), 1);
        // Taking the prompt for an attempt, then putting it back (a draft or dialog), keeps
        // the count steady, so the tab's queued badge doesn't flicker.
        queues.edit(1, |q| { let item = q.items.pop_front().unwrap(); q.active = Some(Active { item, stage: Stage::Selected }); }).unwrap();
        assert_eq!(count(), 1);
        queues.requeue(1, item).unwrap();
        assert_eq!(count(), 1);
        // `busy` is in memory only: flipping it never needs the database.
        store.fail_runtime_writes_for_test();
        queues.edit(1, |q| q.busy = true).unwrap();
        queues.edit(1, |q| q.busy = false).unwrap();
        assert!(queues.edit(1, |q| q.last_sent = Some("x".into())).is_err());
    }

    #[test]
    fn box_matching() {
        assert!(box_holds("first line\nsecond", "first line\nsecond"));
        assert!(box_holds("[Pasted text #1 +20 lines]", "anything"));
        assert!(!box_holds("", "hello"));
        assert!(!box_holds("other text", "hello"));
        assert_eq!(
            probe("\n  hello world, this is a long first line\nx"),
            "hello world, this is a l"
        );
    }

    use crate::model::{Panel, PanelEvent};
    use serde_json::json;

    fn panel_store() -> (crate::store::Store, Panel) {
        let store = crate::store::Store::open_memory().unwrap();
        let mut panel = Panel { id: 0, channel_id: 1, session_id: 1, window_id: None, title: "Review".into(), kit: false, notify_on_close: false,
            app: "markdown".into(), csp: Default::default(), revision: 1, data_revision: 1, html_revision: 1, created_at: 0,
            updated_at: 0, closed: false, context: None, dropped_events: 0 };
        store.create_panel(&mut panel, |_| Ok(())).unwrap();
        for n in 0..3 { push(&store, &mut panel, n); }
        (store, panel)
    }

    fn push(store: &crate::store::Store, panel: &mut Panel, n: i64) {
        store.push_panel_event(panel, &PanelEvent { id: 0, panel_id: panel.id, kind: "click".into(),
            payload: json!(n), at: n, context: None }).unwrap();
    }

    fn panel_item(events: Vec<PanelEvent>, fetch: Vec<i64>) -> Item {
        Item { generation: Some(1), text: "[panel]".into(), clear_first: false, attempts: 0, draft_noticed: false,
            source: crate::agents::Source::Chain(crate::agents::Prov { origin: crate::agents::Origin::Human, hop: 0, msg_id: None }),
            panel: Some(PanelBatch { id: rand::random(), channel_id: 1, events, fetch }), handoff: None, new_conversation: false }
    }

    fn ids(store: &crate::store::Store, panel: &Panel) -> Vec<i64> {
        let panel = store.load_panels().unwrap().into_iter().find(|p| p.id == panel.id).unwrap();
        store.panel_events(&panel).unwrap().iter().map(|e| e.id).collect()
    }

    #[test]
    fn panel_batches_return_to_their_panel_unless_typing_began() {
        let (store, mut panel) = panel_store();
        let queues = Queues::load(&store).unwrap();
        let events = store.panel_events(&panel).unwrap();
        assert_eq!(events.iter().map(|e| e.id).collect::<Vec<_>>(), [1, 2, 3]);
        queues.edit(1, |q| { q.generation = Some(1); q.items.push_back(panel_item(events, vec![])); }).unwrap();
        assert!(ids(&store, &panel).is_empty(), "admitted events leave the panel queue");
        push(&store, &mut panel, 3);
        // The opener exited before the prompt was typed: the batch goes back, in order.
        queues.remove(1).unwrap();
        assert_eq!(ids(&store, &panel), [1, 2, 3, 4]);
        // Typing began, then the prompt was resolved: only the placeholder event stays, parked.
        let events = store.panel_events(&panel).unwrap();
        queues.edit(1, |q| { q.generation = Some(1); q.items.push_back(panel_item(events, vec![2])); }).unwrap();
        queues.edit(1, |q| { let item = q.items.pop_front().unwrap(); q.active = Some(Active { item, stage: Stage::Typing }); }).unwrap();
        queues.edit(1, |q| q.active = None).unwrap();
        assert!(ids(&store, &panel).is_empty(), "typed events are never replayed");
        assert!(store.panel_event(panel.id, 2).unwrap().is_some_and(|(e, parked)| parked && e.payload == json!(1)));
        assert!(store.panel_event(panel.id, 1).unwrap().is_none());
        // A cleared queue discards its batches.
        push(&store, &mut panel, 5);
        let events = store.panel_events(&panel).unwrap();
        queues.edit(1, |q| q.items.push_back(panel_item(events, vec![]))).unwrap();
        queues.edit_with(1, Unsent::Discard, |q| q.items.clear()).unwrap();
        assert!(ids(&store, &panel).is_empty());
    }

    #[test]
    fn overflow_counts_follow_their_batch() {
        let (store, mut panel) = panel_store();
        panel.dropped_events = 3;
        store.save_panel(&panel).unwrap();
        let queues = Queues::load(&store).unwrap();
        let events = store.panel_events(&panel).unwrap();
        assert_eq!((events[0].id, &events[0].kind), (0, &"overflow".to_string()));
        queues.edit(1, |q| q.items.push_back(panel_item(events, vec![]))).unwrap();
        assert_eq!(store.load_panels().unwrap()[0].dropped_events, 0);
        queues.remove(1).unwrap();
        assert_eq!(store.load_panels().unwrap()[0].dropped_events, 3);
        assert_eq!(ids(&store, &panel), [0, 1, 2, 3]);
    }

    #[test]
    fn a_claim_fails_whole_when_an_event_was_taken_meanwhile() {
        let (store, panel) = panel_store();
        let queues = Queues::load(&store).unwrap();
        let events = store.panel_events(&panel).unwrap();
        store.ack_panel_events(&events[1..2]).unwrap();
        assert!(queues.edit(1, |q| q.items.push_back(panel_item(events, vec![]))).is_err());
        assert!(queues.inner.lock().is_empty());
        assert_eq!(ids(&store, &panel), [1, 3]);
    }

    /// The queue as the backend before panels (master, 2026-10-18) declares it.
    mod before_panels {
        use std::collections::VecDeque;
        use serde::Deserialize;
        #[derive(Deserialize)] pub enum Source { Human, Chain(crate::agents::Prov) }
        #[derive(Deserialize)] #[allow(dead_code)]
        pub struct Item { pub generation: Option<u64>, pub text: String, pub clear_first: bool, pub attempts: u8, pub draft_noticed: bool, pub source: Source }
        #[derive(Deserialize)] #[serde(rename_all = "snake_case")] #[allow(dead_code)] pub enum Stage { Selected, Typing, Submitting }
        #[derive(Deserialize)] #[allow(dead_code)] pub struct Active { pub item: Item, pub stage: Stage }
        #[derive(Deserialize)] #[allow(dead_code)]
        pub struct SessQ { pub items: VecDeque<Item>, #[serde(skip)] pub busy: bool, pub last_sent: Option<String>, pub active: Option<Active>, pub blocked: bool, pub generation: Option<u64> }
    }

    #[test]
    fn a_queued_panel_prompt_stays_readable_by_the_previous_backend() {
        let (store, panel) = panel_store();
        let queues = Queues::load(&store).unwrap();
        let events = store.panel_events(&panel).unwrap();
        queues.edit(1, |q| {
            q.generation = Some(1);
            q.items.push_back(panel_item(events.clone(), vec![]));
            q.active = Some(Active { item: panel_item(vec![], vec![]), stage: Stage::Typing });
        }).unwrap();
        let old: HashMap<SessionId, before_panels::SessQ> = store.load_runtime("prompt-queues").unwrap().unwrap();
        let item = &old[&1].items[0];
        assert_eq!(item.text, "[panel]");
        assert!(matches!(item.source, before_panels::Source::Chain(p) if p.origin == crate::agents::Origin::Human && p.hop == 0));
        assert!(old[&1].active.is_some());
        // And this backend reads its own format back with the batch intact.
        let reloaded = Queues::load(&store).unwrap();
        assert_eq!(reloaded.inner.lock()[&1].items[0].panel.as_ref().unwrap().events, events);
    }

    #[test]
    fn panel_prompts_carry_whole_events_and_leave_the_rest_queued() {
        let (_, panel) = panel_store();
        let comment = |id: i64, n: usize| PanelEvent { id, panel_id: panel.id, kind: "comment".into(),
            payload: json!({"text": "x".repeat(n)}), at: 0, context: None };
        // Two 8,000-character comments do not fit one 12 KiB prompt: the first goes whole.
        let (text, taken, fetch) = panel_prompt(&[(panel.clone(), vec![comment(1, 8000), comment(2, 7951)])], 12 * 1024).unwrap();
        assert_eq!(taken.iter().map(|e| e.id).collect::<Vec<_>>(), [1]);
        assert!(fetch.is_empty() && text.contains(&"x".repeat(8000)) && text.contains("1 more panel event"));
        assert!(text.starts_with("[panel \"Review\" #1]"));
        // An event too long for any prompt is shown as a fetchable placeholder.
        let (text, taken, fetch) = panel_prompt(&[(panel.clone(), vec![comment(7, 4000), comment(8, 10)])], 2048).unwrap();
        assert_eq!((taken.iter().map(|e| e.id).collect::<Vec<_>>(), fetch), (vec![7, 8], vec![7]));
        assert!(text.contains("panel_event {\"panel_id\":1,\"event_id\":7}") && !text.contains(&"x".repeat(100)));
        assert!(text.len() <= 2048);
    }

    fn some_item() -> Item {
        Item { generation: None, text: "check the build".into(), clear_first: false, attempts: 0, draft_noticed: false,
            source: crate::agents::Source::Human, panel: None, handoff: None, new_conversation: false }
    }

    fn hub_fixture() -> Arc<Hub> {
        let store = crate::store::Store::open_memory().unwrap();
        store.insert_workspace("test", "/tmp", false, 0).unwrap();
        store.upsert_window(1, "1", 0, 0).unwrap();
        for ch in 1..=2 {
            let mut channel = crate::mcp::guard::test_channel(ch);
            channel.window_id = Some(1);
            store.insert_channel(&channel).unwrap();
            let mut info = crate::mcp::guard::test_session(0, None);
            info.channel_id = ch;
            info.window_id = Some(1);
            store.insert_session(&crate::store::StoredSession { info, extra_args: vec![] }).unwrap();
        }
        Hub::new(crate::hub::HubConfig { port: 0, client_token: "fixture".into(),
            muster_bin: "/bin/true".into(), terminal_host: None, openrouter_key: None }, store).unwrap()
    }

    /// The human takes back a queued answer (src/questions.rs `undo`) only while it was never
    /// typed in: not while it is being typed, and not after it was typed and requeued (a dialog
    /// or a subagent's view came up before Enter), when its text may still be in the input box.
    #[test]
    fn only_a_prompt_never_typed_in_is_taken_back() {
        let hub = hub_fixture();
        let chain = |msg| crate::agents::Source::Chain(crate::agents::Prov { origin: crate::agents::Origin::Human, hop: 0, msg_id: Some(msg) });
        let item = |text: &str, source| Item { generation: None, text: text.into(), clear_first: false, attempts: 0,
            draft_noticed: false, source, panel: None, handoff: None, new_conversation: false };
        hub.injection.edit(1, |q| {
            q.active = Some(Active { item: item("[muster msg 7] typing", chain(7)), stage: Stage::Typing });
            q.items.extend([item("[muster msg 8] waiting", chain(8)), item("[muster msg 9] typed, requeued", chain(9)),
                item("[muster answer to question Q3 from human origin=human hop=0]\nAnswer", crate::agents::Source::Human)]);
            q.last_sent = Some("[muster msg 9] typed, requeued".into());
        }).unwrap();
        assert!(waits_message(&hub, 8) && !waits_message(&hub, 7) && !waits_message(&hub, 9));
        assert!(!take_back_message(&hub, 7).unwrap() && !take_back_message(&hub, 9).unwrap());
        assert!(take_back_message(&hub, 8).unwrap());
        assert!(!waits_message(&hub, 8));
        let prefix = "[muster answer to question Q3 from ";
        assert!(!drop_prompt(&hub, 2, prefix).unwrap(), "another session's queue");
        assert!(drop_prompt(&hub, 1, prefix).unwrap());
        let left: Vec<String> = hub.injection.inner.lock()[&1].items.iter().map(|i| i.text.clone()).collect();
        assert_eq!(left, ["[muster msg 9] typed, requeued"]);
    }

    /// A self handoff (src/self_handoff.rs): its held prompt keeps the head of the queue, so
    /// nothing queued after it goes first; it can be taken back; a backend restart never leaves
    /// a `/clear` to be typed out of turn.
    #[test]
    fn a_self_handoff_holds_the_queue_and_never_clears_out_of_turn_after_a_restart() {
        let hub = hub_fixture();
        let item = |text: &str, handoff| Item { generation: None, text: text.into(), clear_first: false, attempts: 0,
            draft_noticed: false, source: crate::agents::Source::Human, panel: None, handoff, new_conversation: false };
        let texts = |hub: &Hub| hub.injection.inner.lock()[&1].items.iter().map(|i| i.text.clone()).collect::<Vec<_>>();
        hub.injection.edit(1, |q| {
            q.active = Some(Active { item: item("/clear", Some(HandoffPart::Clear)), stage: Stage::Typing });
            q.items.extend([item("read the file", Some(HandoffPart::Prompt { held: true })), item("later", None)]);
        }).unwrap();
        assert_eq!(handoff_queued(&hub, 1), HandoffQueued { clear_waiting: false, clear_active: true, prompt: true, held: true });
        // Held at the head: nothing is popped (`kick`) and the queue counts as busy.
        assert!(held(hub.injection.inner.lock()[&1].items.front().unwrap()));
        assert!(!queue_idle(&hub, 1));
        // Taken back: the waiting prompt goes; the /clear being typed stays.
        assert_eq!(withdraw_handoff(&hub, 1).unwrap(), (false, true));
        assert_eq!(texts(&hub), ["later"]);
        assert_eq!(withdraw_handoff(&hub, 2).unwrap(), (false, false), "another session's queue");

        // A restart: an untyped /clear goes with its prompt; once /clear left the queue, the prompt
        // stays held until the new conversation is confirmed (`self_handoff::recover`).
        let mut q = SessQ::default();
        q.items.extend([item("/clear", Some(HandoffPart::Clear)), item("read", Some(HandoffPart::Prompt { held: true })),
            item("later", None)]);
        assert!(drop_waiting_handoff(&mut q));
        assert_eq!(q.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["later"]);
        let mut q = SessQ::default();
        q.items.extend([item("read", Some(HandoffPart::Prompt { held: true })), item("later", None)]);
        assert!(!drop_waiting_handoff(&mut q));
        assert!(held(&q.items[0]) && q.items.len() == 2);
    }

    #[test]
    fn moving_the_opener_returns_its_unsent_panel_batch() {
        let hub = hub_fixture();
        let id = crate::panels::open(&hub, 1, crate::panels::Open { title: "Review".into(), app: "markdown".into(),
            data: None, html: None, html_path: None, csp: None, kit: None, notify_on_close: None }).unwrap();
        crate::panels::event(&hub, id, "approve".into(), json!({})).unwrap();
        let panel = crate::panels::get(&hub, id).unwrap();
        let events = hub.store().panel_events(&panel).unwrap();
        hub.injection.edit(1, |q| q.items.push_back(Item { generation: None, ..panel_item(events, vec![]) })).unwrap();
        assert!(ids(hub.store(), &panel).is_empty());
        hub.move_session(1, 2).unwrap();
        assert_eq!(ids(hub.store(), &panel), [1], "the batch is back in task 1's panel");
        assert!(hub.injection.inner.lock()[&1].items.is_empty());
        crate::panels::archive(&hub, 1).unwrap();
    }

    #[test]
    fn user_actions_go_first_and_notices_only_fill_the_room_left() {
        let (_, panel) = panel_store();
        let ev = |panel_id: i64, id: i64, kind: &str| PanelEvent { id, panel_id, kind: kind.into(), payload: json!({}), at: 0, context: None };
        // Older closed panels, each with a 4 KiB context, ahead of the one with a real click.
        let closed: Vec<(Panel, Vec<PanelEvent>)> = (1..=8).map(|n| (Panel { id: n, title: format!("Old {n}"),
            context: Some(json!({"c": "y".repeat(4000)})), closed: true, ..panel.clone() }, vec![ev(n, 100 + n, "closed")])).collect();
        let live = Panel { id: 20, title: "Live".into(), ..panel.clone() };
        let mut panels = closed.clone();
        panels.push((live.clone(), vec![ev(20, 1, "approve"), ev(20, 2, "comment")]));
        let budget = 12 * 1024;
        let (text, taken, fetch) = panel_prompt(&panels, budget).unwrap();
        let kinds: Vec<_> = taken.iter().map(|e| e.kind.as_str()).collect();
        assert!(fetch.is_empty() && kinds.iter().filter(|k| **k != "closed").count() == 2, "both user actions are in: {kinds:?}");
        assert!(kinds.contains(&"closed") && kinds.len() < 10, "notices fill only the room left: {kinds:?}");
        assert!(text.len() <= budget && text.contains("more panel notices") && !text.contains("more panel events are queued"));
        assert!(text.find("[panel \"Old 1\"").unwrap() < text.find("[panel \"Live\"").unwrap(), "panels keep their order");
        // Notices alone never make a prompt.
        let (text, taken, fetch) = panel_prompt(&closed, budget).unwrap();
        assert!(text.is_empty() && taken.is_empty() && fetch.is_empty());
        // With notify_on_close the close is a user action like any other.
        let asked = vec![(Panel { notify_on_close: true, ..closed[0].0.clone() }, closed[0].1.clone())];
        assert_eq!(panel_prompt(&asked, budget).unwrap().1.len(), 1);
    }

    #[test]
    fn untyped_notice_only_batches_from_an_older_backend_return_to_their_panels() {
        let hub = hub_fixture();
        let open = |title: &str| crate::panels::open(&hub, 1, crate::panels::Open { title: title.into(), app: "markdown".into(),
            data: None, html: None, html_path: None, csp: None, kit: None, notify_on_close: None }).unwrap();
        let (gone, live) = (open("Gone"), open("Live"));
        crate::panels::close(&hub, None, gone, true).unwrap();
        crate::panels::event(&hub, live, "approve".into(), json!({})).unwrap();
        let queued = |id| hub.store().panel_events(&crate::panels::get(&hub, id).unwrap()).unwrap();
        // What an older backend queued: one close-only prompt, one with a real click.
        let (notice, click) = (queued(gone), queued(live));
        hub.injection.edit(1, |q| {
            q.items.push_back(Item { generation: None, ..panel_item(notice.clone(), vec![]) });
            q.items.push_back(Item { generation: None, ..panel_item(click.clone(), vec![]) });
        }).unwrap();
        assert!(queued(gone).is_empty() && queued(live).is_empty());
        {
            let _op = hub.panels.operations.lock();
            release_unbound_panel_batches(&hub, 1);
        }
        let items = hub.injection.inner.lock()[&1].items.clone();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].panel.as_ref().unwrap().events, click, "the real click stays queued for typing");
        assert_eq!(queued(gone).iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(), ["closed"], "the notice waits in its panel");
        crate::panels::archive(&hub, 1).unwrap();
    }
}
