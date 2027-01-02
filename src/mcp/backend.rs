//! The slice of the daemon the MCP server needs. `HubBackend` is the real implementation;
//! tests use an in-memory mock so protocol, guardrails and tools run without a live hub.

use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use tokio::sync::broadcast;

use crate::agents::{Agent, AgentMessage, Delivery, MsgStatus, Outgoing, Prov, Source};
use crate::hub::{CreateChannel, Hub, ServerEvent, SpawnSession};
use crate::inject::{self, SendMode, SendOutcome};
use crate::model::*;

pub trait Backend: Send + Sync + 'static {
    fn panel_tool(&self, _caller: SessionId, _name: &str, _args: serde_json::Value) -> impl Future<Output = anyhow::Result<serde_json::Value>> + Send {
        async { anyhow::bail!("panels unavailable in this backend") }
    }
    fn note_tool(&self, _caller: SessionId, _name: &str, _args: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        anyhow::bail!("notes unavailable in this backend")
    }
    fn schedule_tool(&self, _caller: SessionId, _name: &str, _args: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        anyhow::bail!("schedules unavailable in this backend")
    }
    /// Questions for the human, including update_question_follow_through (src/questions.rs).
    fn question_tool(&self, _caller: SessionId, _name: &str, _args: serde_json::Value) -> impl Future<Output = anyhow::Result<serde_json::Value>> + Send {
        async { anyhow::bail!("questions unavailable in this backend") }
    }
    /// Pull requests for the human to merge (src/prs.rs).
    fn card_tool(&self, _caller: SessionId, _name: &str, _args: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        anyhow::bail!("cards unavailable")
    }
    fn pr_tool(&self, _caller: SessionId, _name: &str, _args: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        anyhow::bail!("pull request cards unavailable in this backend")
    }
    fn merge_pr(&self, _caller: SessionId, _args: serde_json::Value) -> impl Future<Output = anyhow::Result<serde_json::Value>> + Send {
        async { anyhow::bail!("lead merges unavailable in this backend") }
    }
    /// Keep how a call ended in the ledger of blocked work (src/blocked.rs). `to`: who it was for.
    fn called(&self, _caller: SessionId, _tool: &str, _args: &serde_json::Value, _to: Option<crate::blocked::Receiver>, _end: crate::blocked::End)
        -> impl Future<Output = ()> + Send {
        async {}
    }
    /// Persistent application guard state; absent in pure protocol fixtures.
    fn guard_store(&self) -> Option<crate::store::Store> { None }
    fn session_by_token(&self, token: &str) -> Option<SessionId>;
    /// The `antigravity-messaging` setting (src/agy_switch.rs): automated messages to Antigravity
    /// agents and sessions may go.
    fn antigravity_messaging(&self) -> bool;
    fn session(&self, id: SessionId) -> Option<SessionInfo>;
    /// The guard hooks Antigravity session `id` started with also see a Muster tool that agy calls
    /// directly (`adapters::antigravity::guards_see_direct_calls`).
    fn guards_see_direct_calls(&self, _id: SessionId) -> bool { true }
    fn sessions(&self) -> Vec<SessionInfo>;
    /// Why session `id`'s queued prompts wait, when they do (src/inject.rs `wait_reason`).
    fn queue_waits(&self, _id: SessionId) -> Option<String> { None }
    fn live_session_ids(&self) -> Vec<SessionId>;
    fn session_is_live(&self, id: SessionId) -> bool;
    fn channel(&self, id: ChannelId) -> Option<Channel>;
    fn channels(&self) -> Vec<Channel>;
    fn workspace(&self, id: WorkspaceId) -> Option<Workspace>;
    /// Every registered workspace (for `spawn_session`'s `new_channel.workspace`, by name).
    fn workspaces(&self) -> Vec<Workspace>;
    /// Visible screen as text.
    fn screen_text(&self, id: SessionId) -> Option<String>;
    fn recent_output(&self, id: SessionId, lines: usize) -> Option<String>;
    fn subscribe(&self) -> broadcast::Receiver<ServerEvent>;
    fn log_event(
        &self,
        channel_id: Option<ChannelId>,
        session_id: Option<SessionId>,
        kind: EventKind,
        data: serde_json::Value,
    );
    fn create_channel(
        &self,
        req: CreateChannel,
    ) -> impl Future<Output = anyhow::Result<Channel>> + Send;
    fn spawn_session(
        &self,
        req: SpawnSession,
    ) -> impl Future<Output = anyhow::Result<SessionInfo>> + Send;
    /// `source`: the provenance the target takes on when the prompt is submitted.
    fn send(
        &self,
        id: SessionId,
        text: String,
        mode: SendMode,
        from: String,
        source: Source,
    ) -> impl Future<Output = anyhow::Result<SendOutcome>> + Send;
    fn diff(
        &self,
        cwd: String,
        base: Option<String>,
    ) -> impl Future<Output = anyhow::Result<String>> + Send;
    /// `close_session`: stop (if alive) and remove a session, keeping its "Archived sessions"
    /// record (`Hub::remove_session`). Callers have already checked who may close it.
    fn close_session(&self, id: SessionId) -> anyhow::Result<()>;
    /// Used to roll back a channel spawn_session created when the spawn itself fails.
    fn archive_channel(
        &self,
        id: ChannelId,
        remove_worktree: bool,
    ) -> impl Future<Output = anyhow::Result<()>> + Send;

    // ----- agents (src/agents.rs) -----
    fn agents(&self) -> Vec<Agent>;
    /// The caller's provenance (None: human-rooted).
    fn prov(&self, caller: SessionId) -> Option<Prov>;
    /// The provenance what the caller sends or spawns starts from (`agents::sending_prov`): its
    /// own, lifted when it is a lead agent's session. The daemon reads both under one lock.
    fn send_prov(&self, caller: SessionId) -> Option<Prov> {
        let lead = self.agents().iter().any(|a| a.session_id == Some(caller) && crate::agents::is_lead(a));
        crate::agents::sending_prov(self.prov(caller), lead)
    }
    fn hop_sender(&self, route: crate::agents::Route) -> Option<String>;
    /// Daily-cap usage for the proposed delivery, excluding answers to the receiver's own messages.
    fn daily_cap_usage_for(&self, agent_id: i64, since: i64, reply_to: Option<i64>) -> anyhow::Result<crate::store::DailyUsage>;
    /// Start the agent if needed, record and send the message (`agents::deliver`).
    fn agent_deliver(&self, out: Outgoing) -> impl Future<Output = anyhow::Result<Delivery>> + Send;
    /// Where an agent message stands: delivered, running, its reply (a late `reply` left for a
    /// waiting ask included).
    fn agent_message_status(&self, msg_id: i64) -> MsgStatus;
    /// Keep a message the agent's policy refused, for the log (`agents::record_refused`).
    fn agent_refused(&self, m: AgentMessage, why: &str);
    /// An ask waits for message `msg_id` until the guard drops: a late `reply` to it goes to
    /// that ask (src/agent_reply.rs).
    fn agent_wait(&self, _msg_id: i64) -> Option<crate::agent_reply::WaitGuard> { None }
    /// The caller is delivering an ask to `agent_id` (its message id comes after): until the
    /// guard drops, a reply waits for that ask too.
    fn agent_asking(&self, _agent_id: i64, _caller: SessionId) -> Option<crate::agent_reply::WaitGuard> { None }
    /// The caller (an agent) answers a message it received, after its turn (`agent_reply::reply`).
    fn agent_reply(&self, _caller: SessionId, _msg_id: i64, _text: String, _wake: bool) -> impl Future<Output = anyhow::Result<serde_json::Value>> + Send {
        async { anyhow::bail!("replies unavailable in this backend") }
    }
    /// Keep a message for the agent's next turn (`agents::quiet_checked`, src/quiet.rs), with
    /// the permission mode the caller checked it against (`width`).
    fn agent_quiet(&self, _out: Outgoing, _width: i64) -> impl Future<Output = anyhow::Result<crate::agents::QuietSent>> + Send {
        async { anyhow::bail!("quiet messages unavailable in this backend") }
    }
    /// Keep a message for a later turn of an ordinary session (`quiet::send_session`), for the
    /// run and permission mode the caller checked (`bind`).
    fn session_quiet(&self, _to: &SessionInfo, _from: String, _from_session: Option<SessionId>, _route: crate::agents::Route,
        _text: String, _bind: Option<crate::quiet::Bind>) -> anyhow::Result<serde_json::Value> {
        anyhow::bail!("quiet messages unavailable in this backend")
    }
    /// The run (terminal generation) session `id` is on now.
    fn session_run(&self, _id: SessionId) -> Option<u64> { None }
    /// The caller (a promoted named agent) asks for its own fresh start (src/self_handoff.rs).
    fn agent_start_fresh(&self, _caller: SessionId, _file: &str) -> anyhow::Result<serde_json::Value> {
        anyhow::bail!("fresh starts unavailable in this backend")
    }
}

#[derive(Clone)]
pub struct HubBackend(pub Arc<Hub>);

impl Backend for HubBackend {
    async fn panel_tool(&self, caller: SessionId, name: &str, args: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        crate::panels::tool(&self.0, caller, name, args).await
    }
    fn note_tool(&self, caller: SessionId, name: &str, args: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        crate::notes::tool(&self.0, caller, name, args)
    }
    fn schedule_tool(&self, caller: SessionId, name: &str, args: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        crate::schedules::agent::tool(&self.0, caller, name, args)
    }
    async fn question_tool(&self, caller: SessionId, name: &str, args: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        crate::questions::tool(&self.0, caller, name, args).await
    }
    fn card_tool(&self, caller: SessionId, name: &str, args: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        crate::cards::tool(&self.0, caller, name, args)
    }
    fn pr_tool(&self, caller: SessionId, name: &str, args: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        crate::prs::tool(&self.0, caller, name, args)
    }
    async fn merge_pr(&self, caller: SessionId, args: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        crate::prs::lead_merge(&self.0, crate::prs::gh(&self.0), caller, args).await
    }
    async fn called(&self, caller: SessionId, tool: &str, args: &serde_json::Value, to: Option<crate::blocked::Receiver>, end: crate::blocked::End) {
        crate::blocked::called(&self.0, caller, tool, args, to, end).await;
    }
    fn guard_store(&self) -> Option<crate::store::Store> { Some(self.0.store().clone()) }
    fn antigravity_messaging(&self) -> bool {
        crate::agy_switch::on(&self.0)
    }
    fn session_by_token(&self, token: &str) -> Option<SessionId> {
        self.0.session_by_token(token)
    }
    fn session(&self, id: SessionId) -> Option<SessionInfo> {
        self.0.session(id)
    }
    fn guards_see_direct_calls(&self, id: SessionId) -> bool {
        crate::adapters::antigravity::guards_see_direct_calls(&crate::paths::session_dir(id))
    }
    fn sessions(&self) -> Vec<SessionInfo> {
        self.0.sessions()
    }
    fn queue_waits(&self, id: SessionId) -> Option<String> {
        crate::inject::wait_reason(&self.0, id).map(|w| w.text)
    }
    fn session_is_live(&self, id: SessionId) -> bool {
        self.0.may_deliver(id)
    }
    fn live_session_ids(&self) -> Vec<SessionId> {
        self.0.live_session_ids()
    }
    fn channel(&self, id: ChannelId) -> Option<Channel> {
        self.0.channel(id)
    }
    fn channels(&self) -> Vec<Channel> {
        self.0.channels()
    }
    fn workspace(&self, id: WorkspaceId) -> Option<Workspace> {
        self.0.workspace(id)
    }
    fn workspaces(&self) -> Vec<Workspace> {
        self.0.workspaces()
    }
    fn screen_text(&self, id: SessionId) -> Option<String> {
        self.0.screen(id).map(|s| s.text())
    }
    fn recent_output(&self, id: SessionId, lines: usize) -> Option<String> {
        // The hub's tail includes the blank rows below the cursor, so a small N can come back
        // all whitespace. Over-fetch by a screen height, drop trailing blank lines, keep N.
        let rows = self.0.session(id).map(|s| s.rows as usize).unwrap_or(0);
        let text = self.0.recent_output_text(id, lines + rows)?;
        Some(last_lines(&text, lines))
    }
    fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.0.subscribe()
    }
    fn log_event(
        &self,
        channel_id: Option<ChannelId>,
        session_id: Option<SessionId>,
        kind: EventKind,
        data: serde_json::Value,
    ) {
        self.0.log_event(channel_id, session_id, kind, data);
    }
    async fn create_channel(&self, req: CreateChannel) -> anyhow::Result<Channel> {
        self.0.create_mcp_channel(req).await
    }
    async fn spawn_session(&self, req: SpawnSession) -> anyhow::Result<SessionInfo> {
        self.0.spawn_session(req).await
    }
    async fn send(
        &self,
        id: SessionId,
        text: String,
        mode: SendMode,
        from: String,
        source: Source,
    ) -> anyhow::Result<SendOutcome> {
        inject::send(&self.0, id, text, mode, from, source).await
    }
    async fn diff(&self, cwd: String, base: Option<String>) -> anyhow::Result<String> {
        crate::worktree::diff(Path::new(&cwd), base.as_deref()).await
    }
    fn close_session(&self, id: SessionId) -> anyhow::Result<()> {
        self.0.remove_session(id)
    }
    async fn archive_channel(&self, id: ChannelId, remove_worktree: bool) -> anyhow::Result<()> {
        anyhow::ensure!(self.0.rollback_new_channel(id, remove_worktree).await?, "channel {id} is no longer unused");
        Ok(())
    }
    fn agents(&self) -> Vec<Agent> {
        self.0.agents().list()
    }
    fn prov(&self, caller: SessionId) -> Option<Prov> {
        self.0.agents().prov(caller)
    }
    fn send_prov(&self, caller: SessionId) -> Option<Prov> {
        self.0.agents().send_prov(caller)
    }
    fn hop_sender(&self, route: crate::agents::Route) -> Option<String> { self.0.store().hop_sender(route) }
    fn daily_cap_usage_for(&self, agent_id: i64, since: i64, reply_to: Option<i64>) -> anyhow::Result<crate::store::DailyUsage> {
        // Propagate a failed read so the caller cannot send without checking its cap.
        self.0.store().daily_cap_usage_for(agent_id, since, reply_to)
    }
    async fn agent_deliver(&self, out: Outgoing) -> anyhow::Result<Delivery> {
        crate::agents::deliver(&self.0, out).await
    }
    fn agent_message_status(&self, msg_id: i64) -> MsgStatus {
        crate::agent_reply::status(&self.0, msg_id)
    }
    fn agent_refused(&self, m: AgentMessage, why: &str) {
        crate::agents::record_refused(&self.0, &m, why)
    }
    fn agent_wait(&self, msg_id: i64) -> Option<crate::agent_reply::WaitGuard> {
        Some(self.0.replies.wait(msg_id))
    }
    fn agent_asking(&self, agent_id: i64, caller: SessionId) -> Option<crate::agent_reply::WaitGuard> {
        Some(self.0.replies.asking(agent_id, Some(caller)))
    }
    async fn agent_reply(&self, caller: SessionId, msg_id: i64, text: String, wake: bool) -> anyhow::Result<serde_json::Value> {
        crate::agent_reply::reply(&self.0, caller, msg_id, text, wake).await
    }
    async fn agent_quiet(&self, out: Outgoing, width: i64) -> anyhow::Result<crate::agents::QuietSent> {
        crate::agents::quiet_checked(&self.0, out, Some(width)).await
    }
    fn session_quiet(&self, to: &SessionInfo, from: String, from_session: Option<SessionId>, route: crate::agents::Route,
        text: String, bind: Option<crate::quiet::Bind>) -> anyhow::Result<serde_json::Value> {
        crate::quiet::send_session(&self.0, to, from, from_session, route, text, bind, crate::quiet::Carrier::Message)
    }
    fn session_run(&self, id: SessionId) -> Option<u64> {
        self.0.session_run(id)
    }
    fn agent_start_fresh(&self, caller: SessionId, file: &str) -> anyhow::Result<serde_json::Value> {
        crate::self_handoff::request(&self.0, caller, file)
    }
}

/// Last `n` lines of `text` after dropping trailing blank lines.
pub fn last_lines(text: &str, n: usize) -> String {
    let all: Vec<&str> = text.lines().collect();
    let end = all
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .map_or(0, |i| i + 1);
    all[end.saturating_sub(n)..end].join("\n")
}

#[cfg(test)]
mod tests {
    #[test]
    fn last_lines_skips_trailing_blanks() {
        assert_eq!(super::last_lines("a\nb\nc\n\n   \n\n", 2), "b\nc");
        assert_eq!(super::last_lines("a\n", 5), "a");
        assert_eq!(super::last_lines("\n\n", 3), "");
    }
}
