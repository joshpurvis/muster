//! The `antigravity-messaging` setting (docs/MCP.md "Messages to Antigravity"): one switch, off by
//! default, that stops Muster typing automated prompts into Antigravity (agy) agents and sessions.
//!
//! While it is off, every automated way into an Antigravity terminal is refused with one reason
//! (`refusal`): an agent's or session's message (ask_agent, tell_agent, send_message, reply,
//! request_session, the CLI's `send`, `ask`, `keys` and `new` run inside a Muster session), a
//! spawn of an Antigravity session (prompt or not), a schedule's, reminder's or trigger's run, the answer to a question or the
//! result of a pull request card, a waiting message handed over at a start, panel events, an
//! agent's own fresh start (`start_fresh`, src/self_handoff.rs: Muster types its `/clear` and
//! prompt), and a wake of an asleep agent for any of these (refused before it wakes). The checks sit at each entry
//! (`check`, `check_agent`), so the sender hears why before anything is stored, queued or woken;
//! src/inject.rs refuses at its one delivery point too (`automated`), so a path missed there still
//! can't type. Turning it off takes back what already waits in a queue (`inject::refuse_antigravity`).
//!
//! Still allowed: the owner's own typing in the tab, `session.send`, `session.input` and a first
//! prompt from the owner (the window's or phone's prompt box, `muster send` in a terminal outside
//! Muster), approvals, interrupts, and Muster's own startup commands for agy (`/mcp`, `/clear`:
//! client commands, never a message to the model, src/inject.rs `prepare_antigravity_mcp`). "From
//! the owner" is shown by the connection (`rpc::human_into_antigravity`), never by a call leaving
//! out `from_session`, which any program inside a session can do.
//!
//! The value is kept with the shared window preferences (`UiPrefs::antigravity_messaging`, so a
//! change reaches every window as `prefs_changed`). Only the owner turns it on: a click in Muster's
//! window, or `muster config antigravity-messaging on` in a terminal outside every Muster session,
//! both shown by the connection (`rpc::owner_proof`); never a paired device, the CLI inside a
//! session (with or without `$MUSTER_SESSION_ID`), or an agent (there is no MCP tool). Off works
//! from anywhere that can reach it.

use std::sync::Arc;

use crate::agents::Source;
use crate::hub::Hub;
use crate::mcp::guard::{Limit, Refusal};
use crate::model::{SessionKind, UiPrefs, UiPrefsChange};

/// The setting's name, as the CLI and the docs spell it.
pub const SETTING: &str = "antigravity-messaging";

/// Why an automated message to an Antigravity agent or session was refused.
pub const REFUSAL: &str = "Muster is not sending automated messages to Antigravity agents or sessions: the \
     antigravity-messaging setting is off. The owner turns it on with `muster config antigravity-messaging on` in a \
     terminal outside Muster, or in Muster's window (the ⋯ menu, Automated messages to Antigravity). The owner can \
     still type into an Antigravity tab directly";

/// The refusal of a message this setting stopped.
pub fn refusal() -> Refusal {
    Refusal { limit: Limit::Switch, why: REFUSAL.into() }
}

/// Why turning it on was refused.
pub const ON_BY_OWNER: &str = "only the owner turns antigravity-messaging on: run `muster config antigravity-messaging on` \
     in a terminal outside Muster, or use Muster's window (the ⋯ menu). Turning it off works from anywhere";

/// Is the setting on? A preference that can't be read counts as off.
pub fn on(hub: &Hub) -> bool {
    hub.ui_prefs().antigravity_messaging
}

/// Would a message to a session of `kind` be refused while the setting is `on`?
pub fn blocks(on: bool, kind: SessionKind) -> bool {
    kind == SessionKind::Antigravity && !on
}

/// `REFUSAL` when an automated message to a session of `kind` may not go now.
pub fn check(hub: &Hub, kind: SessionKind) -> Result<(), Refusal> {
    // Only an Antigravity target reads the setting.
    if kind == SessionKind::Antigravity && blocks(on(hub), kind) { Err(refusal()) } else { Ok(()) }
}

/// `check` for named agent `a`: the kind it is saved as and, after a switch not yet applied, the
/// kind its tab still runs (`agents::reach_kinds`): the message may reach either.
pub fn check_agent(hub: &Hub, a: &crate::agents::Agent) -> Result<(), Refusal> {
    let session = a.session_id.and_then(|s| hub.session(s));
    crate::agents::reach_kinds(a, session.as_ref()).into_iter().try_for_each(|k| check(hub, k))
}

/// Turn it on or off. `by_owner`: a click in Muster's window, or the CLI in a terminal outside
/// every Muster session, on this computer, shown by the call's connection (the caller decides, as
/// for `--lead on`: `rpc::owner_proof`). Returns the value now.
pub fn set(hub: &Arc<Hub>, on_now: bool, by_owner: bool) -> anyhow::Result<bool> {
    let change = UiPrefsChange { antigravity_messaging: Some(on_now), ..Default::default() };
    Ok(set_prefs(hub, change, by_owner)?.antigravity_messaging)
}

/// `prefs.set`: change preferences, this setting among them if `change` has it. All are checked
/// and saved together, and only then does the switch act: a refused change does nothing at all.
pub fn set_prefs(hub: &Arc<Hub>, change: UiPrefsChange, by_owner: bool) -> anyhow::Result<UiPrefs> {
    let Some(on_now) = change.antigravity_messaging else { return hub.set_ui_prefs(change) };
    anyhow::ensure!(!on_now || by_owner, ON_BY_OWNER);
    let before = on(hub);
    let prefs = hub.set_ui_prefs(change)?;
    if before != on_now {
        hub.notice("info", if on_now {
            "Automated messages to Antigravity agents and sessions are on again (antigravity-messaging)."
        } else {
            "Automated messages to Antigravity agents and sessions are off (antigravity-messaging): Muster refuses them \
             until the owner turns the setting on again."
        });
    }
    if !on_now {
        crate::inject::refuse_antigravity(hub);
    }
    Ok(prefs)
}

/// A prompt `source` sent was refused here after it was queued: its sender sees why (a message
/// record marked refused, a schedule run refused), else the owner gets one notice.
pub fn not_typed(hub: &Arc<Hub>, source: &Source) {
    let msg = match source {
        Source::Chain(p) => p.msg_id,
        Source::Human => None,
    };
    let Some(msg) = msg else {
        hub.notice("warn", format!("A queued prompt for an Antigravity session was not typed. {REFUSAL}."));
        return;
    };
    let from = hub.store().agent_message(msg).ok().flatten().map(|m| m.from).unwrap_or_default();
    if crate::schedules::is_run_sender(&from) {
        crate::schedules::not_submitted(hub, source, crate::schedules::plan::Action::Refuse(REFUSAL.into()));
        return;
    }
    match hub.store().set_agent_message_refused(msg, REFUSAL) {
        Ok(answered) => {
            crate::agents::publish_message(hub, msg);
            // It carried a late reply: that one wasn't delivered either.
            if let Some(orig) = answered {
                crate::agents::publish_message(hub, orig);
            }
        }
        Err(e) => tracing::warn!(msg, "recording an antigravity-messaging refusal: {e:#}"),
    }
}

#[cfg(test)]
mod tests;
