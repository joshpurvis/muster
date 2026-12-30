//! Guardrails for agent-driven orchestration. Pure logic, no hub access, so it is unit-testable.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::agents::Origin;
use crate::model::{AgentState, ChannelId, SessionId, SessionInfo, SessionKind};

/// Env var (on the daemon) that lets agents run shell commands through MCP.
pub const ENV_ALLOW_SHELL: &str = "MUSTER_MCP_ALLOW_SHELL";
/// Env var (on the daemon) that lets agents reach channels/sessions in other workspaces.
pub const ENV_CROSS_WORKSPACE: &str = "MUSTER_MCP_CROSS_WORKSPACE";

/// Tunable limits. `Default` holds the values documented in docs/MCP.md.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Max generations below a human-started session (human-started = depth 0).
    pub max_depth: u32,
    /// Max live sessions whose parent is the caller.
    pub max_children_per_caller: usize,
    /// Max live MCP-spawned sessions (parent_id set) daemon-wide.
    pub max_mcp_live_total: usize,
    /// send_message calls allowed per caller per `send_window_ms`.
    pub send_per_window: usize,
    pub send_window_ms: i64,
    /// post_to_channel calls allowed per caller per `send_window_ms`.
    pub post_per_window: usize,
    pub wait_default_s: u64,
    pub wait_max_s: u64,
    /// wait_for_state: how long after a send an unchanged Idle state still counts as stale.
    pub settle_grace_ms: i64,
    pub recent_default_lines: usize,
    pub recent_max_lines: usize,
    pub diff_default_bytes: usize,
    pub diff_max_bytes: usize,
    pub max_message_chars: usize,
    pub max_post_chars: usize,
    /// spawn_session calls allowed per caller per `spawn_window_ms`.
    pub spawn_per_window: usize,
    pub spawn_window_ms: i64,
    /// Max non-archived channels created through spawn_session's `new_channel`, daemon-wide.
    pub max_mcp_channels: usize,
    /// Allow shell spawns with a prompt and send_message to shell sessions
    /// (`MUSTER_MCP_ALLOW_SHELL=1`). Off by default: that is arbitrary command execution.
    pub allow_shell: bool,
    /// Allow targets outside the caller's workspace (`MUSTER_MCP_CROSS_WORKSPACE=1`).
    pub cross_workspace: bool,
}

impl Limits {
    /// Defaults plus the human's opt-ins from the daemon's environment.
    pub fn from_env() -> Self {
        let on = |k: &str| {
            std::env::var(k).is_ok_and(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
        };
        Self {
            allow_shell: on(ENV_ALLOW_SHELL),
            cross_workspace: on(ENV_CROSS_WORKSPACE),
            ..Self::default()
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_depth: 3,
            // Also stated in the spawn_session description (src/mcp/tools.rs) and docs/MCP.md.
            max_children_per_caller: 32,
            max_mcp_live_total: 32,
            send_per_window: 20,
            send_window_ms: 60_000,
            post_per_window: 30,
            wait_default_s: 300,
            wait_max_s: 1800,
            settle_grace_ms: 15_000,
            recent_default_lines: 100,
            recent_max_lines: 2000,
            diff_default_bytes: 60_000,
            diff_max_bytes: 400_000,
            max_message_chars: 100_000,
            max_post_chars: 20_000,
            spawn_per_window: 10,
            spawn_window_ms: 10 * 60_000,
            max_mcp_channels: 10,
            allow_shell: false,
            cross_workspace: false,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// FUTURE (human-enabled approvals): PLAN.md forbids agents from answering permission prompts
// "unless the human enables it". There is deliberately NO approve tool today. To add one:
//   1. Replace this constant with a per-channel/per-workspace human setting read from the hub.
//   2. Add an `approve_prompt(session_id, decision)` tool in tools.rs that is only listed and
//      only callable when the setting is on, calls `inject::approve`, and never lets a session
//      approve its own prompt.
//   3. Keep logging it as McpCall plus an Approval event with `from: "session:<id>"`.
// ---------------------------------------------------------------------------------------------
pub const AGENTS_MAY_APPROVE: bool = false;

// ----- agents (PLAN.md §10) -----

/// Max hop (`max_agent_hops`) on work the human started, and on scheduled work a lead agent passed
/// on: 12 round trips between a lead and a worker.
pub const MAX_AGENT_HOPS_HUMAN: u32 = 24;
/// Max hop on any other work nobody is watching: a schedule's, a trigger's or an add-on's.
pub const MAX_AGENT_HOPS_UNATTENDED: u32 = 8;

/// Max hop of an agent message on work of `origin`: a message from the human or a trigger is hop 0,
/// a message an agent sends while handling a hop-N message is hop N+1. Deeper chains are refused, a
/// lead agent's messages included (`agents::sending_prov` keeps the hop). A stricter origin never
/// allows more: where chains meet, the stricter origin's limit is the one that counts.
pub const fn max_agent_hops(origin: Origin) -> u32 {
    match origin {
        Origin::Human | Origin::Lead => MAX_AGENT_HOPS_HUMAN,
        Origin::Schedule | Origin::Webhook | Origin::Addon(_) => MAX_AGENT_HOPS_UNATTENDED,
    }
}

/// New messages per agent per rolling 24 hours, from any origin. Answers to its own messages are exempt.
pub const AGENT_DAILY_PROMPT_CAP: usize = 200;
pub const AGENT_CAP_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
/// Unattended messages (scheduled or triggered: any origin but the human's, at any hop) one
/// agent takes per rolling 24 hours, unless the human changes it in the scheduling settings
/// (`schedules::Settings::unattended_cap`, at most `AGENT_DAILY_PROMPT_CAP`).
pub const UNATTENDED_DAILY_CAP_DEFAULT: u32 = 24;

/// The route of a message past the last hop its origin allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Hop {
    pub origin: Origin,
    pub hop: u32,
}

/// What stopped a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    /// The hop limit.
    Hop(Hop),
    /// The daily or the unattended cap.
    Cap,
    /// The receiver takes no work that started there.
    Origin,
    /// The `antigravity-messaging` setting is off.
    Switch,
    /// A lead agent's passed-on work can't wait for a later turn.
    LeadWait,
    /// The receiver takes no message that waits for a later turn, or has enough waiting already.
    Waiting,
}

/// A message a limit stopped, with what its sender is told. What Muster does about it goes by
/// `limit`. The words can quote what a caller sent, so nothing is ever read back from them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub limit: Limit,
    pub why: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

impl std::error::Error for Refusal {}

/// The start of every refusal at the hop limit.
pub fn too_deep(Hop { origin, hop }: Hop) -> String {
    format!("agent message chain too deep: this would be hop {hop} and the maximum is {} for origin={}.", max_agent_hops(origin), origin.as_str())
}

/// What the sender is told when `who` (in session `session`) gets its message on the last hop:
/// the message goes, but nothing `who` sends from there can come back. None below the limit. `lead`:
/// `who` is a lead agent, whose answer to scheduled work goes on as `lead` (`Origin::lifted`).
pub fn dead_end_warning(who: &str, session: Option<SessionId>, route: crate::agents::Route, lead: bool) -> Option<String> {
    let back = if lead { route.origin.lifted() } else { route.origin };
    let (hop, next) = (route.hop, route.hop.saturating_add(1));
    if next <= max_agent_hops(back) {
        return None;
    }
    let (origin, max) = (route.origin.as_str(), max_agent_hops(route.origin));
    let id = session.map(|s| format!("(session_id={s})")).unwrap_or_default();
    Some(format!(
        "{who} gets this at the maximum hop limit (hop {hop} of {max} for origin={origin}) and cannot message back from it: \
         a message it sends or a session it starts there would be hop {next}, which is refused, and a reply from it \
         can only wait as a quiet note that wakes nobody. Don't end your turn to wait for it. \
         Use wait_for_state{id}, then get_recent_output{id} to read what it did, or ask the human to continue \
         (the human's next message starts at hop 0)."
    ))
}

/// Why an unattended message was refused at the unattended cap.
pub fn unattended_cap_refusal(agent: &str, recent: usize, cap: u32) -> Refusal {
    Refusal { limit: Limit::Cap, why: format!(
        "agent {agent} already got {recent} unattended (scheduled or triggered) messages in the last 24 hours \
         (cap {cap}, set in the scheduling settings). The next one goes through once the oldest is a day old."
    ) }
}

/// May a message with `origin` at `hop` be delivered to agent `agent` (which accepts `accepts`
/// and has daily-cap usage `recent` for this delivery)?
pub fn check_agent_delivery(agent: &str, accepts: &[Origin], origin: Origin, hop: u32, recent: crate::store::DailyUsage, sender: Option<&str>) -> Result<(), Refusal> {
    if !accepts.contains(&origin.accepted_as()) {
        let list: Vec<&str> = accepts.iter().map(|o| o.as_str()).collect();
        let lead = if origin == Origin::Schedule { ", or to make the sending agent a lead agent" } else { "" };
        return Err(Refusal { limit: Limit::Origin, why: format!(
            "agent {agent} accepts only {} messages, and this one is origin={} (the chain it belongs to was started by a {}, not the human). \
             Claude agents take human-started work only by default; route scheduled or triggered work to a Codex agent, or ask the human \
             to run it (or to recreate the agent with --accepts{lead}).",
            if list.is_empty() { "no".to_string() } else { list.join("/") },
            origin.as_str(),
            origin.as_str()
        ) });
    }
    check_hop(origin, hop, sender)?;
    if recent.count >= AGENT_DAILY_PROMPT_CAP {
        return Err(daily_cap_refusal(agent, recent));
    }
    Ok(())
}

pub fn daily_cap_refusal(agent: &str, usage: crate::store::DailyUsage) -> Refusal {
    // The cutoff is inclusive: the oldest row still counts at its 24-hour mark.
    let cutoff = usage.oldest.saturating_add(AGENT_CAP_WINDOW_MS);
    let time = jiff::Timestamp::from_millisecond(cutoff)
        .map(|t| t.to_zoned(jiff::tz::TimeZone::system()).strftime("%F %T%.3f %Z").to_string())
        .unwrap_or_else(|_| cutoff.to_string());
    let count = usage.count;
    Refusal { limit: Limit::Cap, why: format!("agent {agent} already got {count} new messages in the last 24 hours (cap {AGENT_DAILY_PROMPT_CAP}; answers to its own messages don't count). Retry after {time}, or use note_append to leave an update in a shared note that {agent} reads.") }
}

/// Claude agents that aren't agents (no accepts list of their own) take human-rooted work only,
/// like a Claude agent by default: no messages or spawns from a scheduled or triggered chain,
/// unless a lead agent passed the scheduled work on (`Origin::Lead`).
pub fn check_claude_origin(kind: SessionKind, origin: Origin) -> Result<(), Refusal> {
    if kind == SessionKind::Claude && origin.accepted_as() != Origin::Human {
        let lead = if origin == Origin::Schedule {
            " (who can also make the agent that sends it a lead agent: scheduled work a lead passes on is taken like the human's)"
        } else {
            ""
        };
        return Err(Refusal { limit: Limit::Origin, why: format!(
            "you are handling an origin={} message, and Claude agents only take work the human started. \
             Use a Codex agent or agent for it, or ask the human{lead}.",
            origin.as_str()
        ) });
    }
    Ok(())
}

/// The hop limit for what reaches a session without an agent's accept list (a spawned session's
/// start, `send_message`, keys, a reply typed into a session): a turn there may not start deeper
/// than an agent message could.
pub fn check_hop(origin: Origin, hop: u32, sender: Option<&str>) -> Result<(), Refusal> {
    if hop > max_agent_hops(origin) {
        let sender = sender.unwrap_or("whoever sent the message you're handling");
        let stopped = Hop { origin, hop };
        return Err(Refusal { limit: Limit::Hop(stopped), why: format!(
            "{} Put your answer in this turn's final message for {sender}: a waiting ask_agent gets it, and a Claude sender can get it as a quiet note after tell_agent(wake=true). For others, use note_append on a shared note or ask the human with post_to_channel (the human's next message starts at hop 0).",
            too_deep(stopped)
        ) });
    }
    Ok(())
}

/// `check_claude_origin` and `check_hop` for a route into a session.
pub fn check_session_route(kind: SessionKind, origin: Origin, hop: u32, sender: Option<&str>) -> Result<(), Refusal> {
    check_claude_origin(kind, origin)?;
    check_hop(origin, hop, sender)
}

/// Number of ancestors of `id` (0 for a human-started session). Cycle-safe.
///
/// `recorded` holds depths remembered at spawn time, so removing an ancestor from the session
/// list can't shorten a lineage: the result is the max of the walked chain and
/// `steps + recorded[node]` for every node on it.
pub fn spawn_depth(
    sessions: &[SessionInfo],
    recorded: &HashMap<SessionId, u32>,
    id: SessionId,
) -> u32 {
    let parents: HashMap<SessionId, Option<SessionId>> =
        sessions.iter().map(|s| (s.id, s.parent_id)).collect();
    let mut seen = HashSet::from([id]);
    let mut steps = 0;
    let mut best = recorded.get(&id).copied().unwrap_or(0);
    let mut cur = parents.get(&id).copied().flatten();
    while let Some(p) = cur {
        if !seen.insert(p) {
            break;
        }
        steps += 1;
        best = best.max(steps + recorded.get(&p).copied().unwrap_or(0));
        cur = parents.get(&p).copied().flatten();
    }
    best.max(steps)
}

/// Did `ancestor` start `id`, directly or through sessions it started (`parent_id` chain)?
/// Never true for `id` itself. Cycle-safe; a removed session in the chain ends it.
pub fn started_by(sessions: &[SessionInfo], ancestor: SessionId, id: SessionId) -> bool {
    if ancestor == id {
        return false;
    }
    let parents: HashMap<SessionId, Option<SessionId>> =
        sessions.iter().map(|s| (s.id, s.parent_id)).collect();
    let mut seen = HashSet::from([id]);
    let mut cur = parents.get(&id).copied().flatten();
    while let Some(p) = cur {
        if p == ancestor {
            return true;
        }
        if !seen.insert(p) {
            return false;
        }
        cur = parents.get(&p).copied().flatten();
    }
    false
}

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct SpawnBudget {
    pub caller_depth: u32,
    pub max_depth: u32,
    pub live_children: usize,
    pub max_children: usize,
    pub mcp_live_total: usize,
    pub max_mcp_live_total: usize,
}

pub fn spawn_budget(
    sessions: &[SessionInfo],
    live: &HashSet<SessionId>,
    recorded: &HashMap<SessionId, u32>,
    caller: SessionId,
    limits: &Limits,
) -> SpawnBudget {
    let is_live = |s: &&SessionInfo| live.contains(&s.id);
    SpawnBudget {
        caller_depth: spawn_depth(sessions, recorded, caller),
        max_depth: limits.max_depth,
        live_children: sessions
            .iter()
            .filter(is_live)
            .filter(|s| s.parent_id == Some(caller))
            .count(),
        max_children: limits.max_children_per_caller,
        mcp_live_total: sessions
            .iter()
            .filter(is_live)
            .filter(|s| s.parent_id.is_some())
            .count(),
        max_mcp_live_total: limits.max_mcp_live_total,
    }
}

/// Ok if `caller` may spawn one more session.
pub fn check_spawn(b: &SpawnBudget) -> Result<(), String> {
    if b.caller_depth + 1 > b.max_depth {
        return Err(format!(
            "spawn depth limit reached: you are {} level(s) below a human-started session and the \
             maximum is {}. Do the work yourself or ask the human.",
            b.caller_depth, b.max_depth
        ));
    }
    if b.live_children >= b.max_children {
        return Err(format!(
            "you already have {} live child sessions (max {}). Wait for one to finish or ask the \
             human to close some.",
            b.live_children, b.max_children
        ));
    }
    if b.mcp_live_total >= b.max_mcp_live_total {
        return Err(format!(
            "daemon-wide limit of {} live agent-spawned sessions reached.",
            b.max_mcp_live_total
        ));
    }
    Ok(())
}

/// Sliding-window rate limiter keyed by caller.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RateLimiter {
    hits: HashMap<SessionId, VecDeque<i64>>,
}

impl RateLimiter {
    /// Records a hit and returns Ok, or returns Err(seconds until a slot frees up).
    pub fn check_and_record(
        &mut self,
        caller: SessionId,
        now: i64,
        max: usize,
        window_ms: i64,
    ) -> Result<(), u64> {
        let q = self.hits.entry(caller).or_default();
        while q.front().is_some_and(|&t| now - t >= window_ms) {
            q.pop_front();
        }
        if q.len() >= max {
            let oldest = *q.front().unwrap_or(&now);
            let wait_ms = (oldest + window_ms - now).max(0);
            return Err((wait_ms as u64).div_ceil(1000).max(1));
        }
        q.push_back(now);
        Ok(())
    }

    /// Give back the most recent hit (the action it paid for failed).
    pub fn refund(&mut self, caller: SessionId) {
        if let Some(q) = self.hits.get_mut(&caller) {
            q.pop_back();
        }
    }

    pub fn forget(&mut self, caller: SessionId) {
        self.hits.remove(&caller);
    }
}

/// Mutable guard state shared by all MCP requests.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GuardState {
    pub sends: RateLimiter,
    pub posts: RateLimiter,
    pub spawns: RateLimiter,
    /// Channels created through spawn_session's `new_channel`, retained across backend replacement.
    pub mcp_channels: HashSet<ChannelId>,
    /// Target session -> unix ms of the last MCP send_message to it (for wait_for_state).
    pub last_send: HashMap<SessionId, i64>,
    /// Session -> unix ms when its injection queue last shrank (a queued message was delivered).
    pub last_delivery: HashMap<SessionId, i64>,
    /// Last seen queue length per session (to detect deliveries).
    pub prev_queued: HashMap<SessionId, u32>,
    /// Depth of each MCP-spawned session, recorded at spawn time.
    pub spawned_depth: HashMap<SessionId, u32>,
}

impl GuardState {
    /// An unobserved queue is already empty.
    pub fn previous_queue_len(&self, id: SessionId) -> u32 {
        self.prev_queued.get(&id).copied().unwrap_or(0)
    }

    /// Feed every session update through here; records deliveries out of the queue.
    pub fn observe_session(&mut self, info: &SessionInfo, now: i64) {
        let prev = self.previous_queue_len(info.id);
        if info.queued == prev { return; }
        self.prev_queued.insert(info.id, info.queued);
        if info.queued < prev {
            self.last_delivery.insert(info.id, now);
        }
    }

    /// Note that a send left `queued` messages waiting (so the later drain is detected even
    /// if the update announcing the increase was missed).
    pub fn note_queued(&mut self, id: SessionId, queued: u32) {
        let e = self.prev_queued.entry(id).or_insert(0);
        *e = (*e).max(queued);
    }

    pub fn forget(&mut self, id: SessionId) {
        self.sends.forget(id);
        self.posts.forget(id);
        self.spawns.forget(id);
        self.last_send.remove(&id);
        self.last_delivery.remove(&id);
        self.prev_queued.remove(&id);
    }
}

/// One word summarizing a channel's sessions, most urgent first.
pub fn aggregate_state<I: IntoIterator<Item = AgentState>>(states: I) -> &'static str {
    const ORDER: [AgentState; 8] = [
        AgentState::NeedsApproval,
        AgentState::AskingQuestion,
        AgentState::Error,
        AgentState::Stuck,
        AgentState::Working,
        AgentState::Starting,
        AgentState::Idle,
        AgentState::Exited,
    ];
    let set: HashSet<AgentState> = states.into_iter().collect();
    ORDER
        .iter()
        .find(|s| set.contains(s))
        .map(|s| s.as_str())
        .unwrap_or("empty")
}

#[cfg(test)]
pub(crate) fn test_session(id: SessionId, parent: Option<SessionId>) -> SessionInfo {
    SessionInfo {
        account_profile_id: None,
        id,
        channel_id: 1,
        kind: crate::model::SessionKind::Shell,
        name: format!("s{id}"),
        cwd: "/tmp".into(),
        state: AgentState::Idle,
        state_detail: None,
        state_since: 0,
        title: None,
        parent_id: parent,
        delegated_by: None,
        pid: None,
        exit_code: None,
        cols: 80,
        rows: 24,
        queued: 0, quiet_waiting: 0,
        subagents: 0,
        background: 0,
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

#[cfg(test)]
pub(crate) fn test_channel(id: ChannelId) -> crate::model::Channel {
    crate::model::Channel {
        id,
        workspace_id: 1,
        name: format!("c{id}"),
        cwd: "/tmp".into(),
        branch: None,
        base_branch: None,
        owns_worktree: false,
        port_base: 20000,
        archived: false,
        layout: None,
        created_at: 0,
        last_read_at: 0,
        sort_order: 0,
        permissions: Default::default(),
        window_id: None,
        auto_named: false,
        first_prompt: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depth_walks_parents_and_survives_cycles() {
        let s = vec![
            test_session(1, None),
            test_session(2, Some(1)),
            test_session(3, Some(2)),
            test_session(4, Some(3)),
        ];
        let none = HashMap::new();
        assert_eq!(spawn_depth(&s, &none, 1), 0);
        assert_eq!(spawn_depth(&s, &none, 3), 2);
        assert_eq!(spawn_depth(&s, &none, 4), 3);
        // Unknown parent (removed) stops the walk...
        assert_eq!(spawn_depth(&[test_session(9, Some(77))], &none, 9), 1);
        // ...but recorded depths keep the lineage: 77 was depth 2, so 9 is depth 3.
        let rec = HashMap::from([(77, 2)]);
        assert_eq!(spawn_depth(&[test_session(9, Some(77))], &rec, 9), 3);
        let rec = HashMap::from([(9, 3)]);
        assert_eq!(spawn_depth(&[test_session(9, None)], &rec, 9), 3);
        let cyc = vec![test_session(1, Some(2)), test_session(2, Some(1))];
        assert_eq!(spawn_depth(&cyc, &none, 1), 1);
    }

    #[test]
    fn started_by_walks_parents() {
        let s = vec![
            test_session(1, None),
            test_session(2, Some(1)),
            test_session(3, Some(2)),
            test_session(4, None),
            test_session(5, Some(99)),
        ];
        assert!(started_by(&s, 1, 2));
        assert!(started_by(&s, 1, 3), "a child's child counts");
        assert!(started_by(&s, 2, 3));
        assert!(!started_by(&s, 3, 2), "never upwards");
        assert!(!started_by(&s, 1, 1), "never itself");
        assert!(!started_by(&s, 1, 4));
        assert!(!started_by(&s, 1, 5), "a removed parent ends the chain");
        let cyc = vec![test_session(1, Some(2)), test_session(2, Some(1)), test_session(3, None)];
        assert!(started_by(&cyc, 2, 1));
        assert!(!started_by(&cyc, 3, 1));
        assert!(!started_by(&cyc, 1, 1), "never itself, even in a cycle");
    }

    #[test]
    fn spawn_limits() {
        let l = Limits::default();
        let s = vec![
            test_session(1, None),
            test_session(2, Some(1)),
            test_session(3, Some(2)),
        ];
        let live: HashSet<_> = [1, 2, 3].into();
        // depth 2 caller may create depth 3.
        assert!(check_spawn(&spawn_budget(&s, &live, &HashMap::new(), 3, &l)).is_ok());
        let mut s4 = s.clone();
        s4.push(test_session(4, Some(3)));
        let live4: HashSet<_> = [1, 2, 3, 4].into();
        let err = check_spawn(&spawn_budget(&s4, &live4, &HashMap::new(), 4, &l)).unwrap_err();
        assert!(err.contains("depth"), "{err}");

        // 32 live children blocks; exited children don't count.
        let mut kids = vec![test_session(1, None)];
        kids.extend((10..42).map(|i| test_session(i, Some(1))));
        let mut live: HashSet<_> = kids.iter().map(|k| k.id).collect();
        assert!(
            check_spawn(&spawn_budget(&kids, &live, &HashMap::new(), 1, &l))
                .unwrap_err()
                .contains("child")
        );
        live.remove(&10);
        assert!(check_spawn(&spawn_budget(&kids, &live, &HashMap::new(), 1, &l)).is_ok());

        // Global cap.
        let mut many = vec![test_session(1, None)];
        for p in 0..8u32 {
            many.push(test_session(100 + p, None));
            many.extend((0..4).map(|i| test_session(200 + p * 10 + i, Some(100 + p))));
        }
        let live: HashSet<_> = many.iter().map(|k| k.id).collect();
        let b = spawn_budget(&many, &live, &HashMap::new(), 1, &l);
        assert_eq!(b.mcp_live_total, 32);
        assert!(check_spawn(&b).unwrap_err().contains("daemon-wide"));
    }

    #[test]
    fn rate_limit_window() {
        let mut r = RateLimiter::default();
        for i in 0..20 {
            assert!(r.check_and_record(1, 1000 + i, 20, 60_000).is_ok());
        }
        let wait = r.check_and_record(1, 2000, 20, 60_000).unwrap_err();
        assert_eq!(wait, 59);
        // Other callers are independent.
        assert!(r.check_and_record(2, 2000, 20, 60_000).is_ok());
        // A refund returns the slot.
        r.refund(2);
        assert!(r.check_and_record(2, 2000, 1, 60_000).is_ok());
        // After the window slides past the first hit, one slot frees up.
        assert!(r.check_and_record(1, 61_000, 20, 60_000).is_ok());
        assert!(r.check_and_record(1, 61_000, 20, 60_000).is_err());
    }

    #[test]
    fn aggregate_prefers_urgent() {
        use AgentState::*;
        assert_eq!(
            aggregate_state([Idle, Working, NeedsApproval]),
            "needs_approval"
        );
        assert_eq!(aggregate_state([Idle, Exited]), "idle");
        assert_eq!(aggregate_state([]), "empty");
    }

    #[test]
    fn delivery_tracking() {
        let mut g = GuardState::default();
        let mut s = test_session(5, None);
        s.queued = 2;
        g.observe_session(&s, 100);
        assert!(g.last_delivery.get(&5).is_none());
        s.queued = 1;
        g.observe_session(&s, 200);
        assert_eq!(g.last_delivery.get(&5), Some(&200));
        // note_queued catches a drain whose increase we never observed.
        g.note_queued(6, 1);
        let mut t = test_session(6, None);
        t.queued = 0;
        g.observe_session(&t, 300);
        assert_eq!(g.last_delivery.get(&6), Some(&300));
    }

    #[test]
    fn agent_origin_rule() {
        use Origin::*;
        let claude = [Human];
        let codex = [Human, Schedule, Webhook];
        assert!(check_agent_delivery("a", &claude, Human, 0, Default::default(), None).is_ok());
        let e = check_agent_delivery("a", &claude, Schedule, 1, Default::default(), None).unwrap_err();
        assert!(e.limit == Limit::Origin && e.why.contains("accepts only human") && e.why.contains("origin=schedule"), "{e}");
        assert!(check_agent_delivery("a", &claude, Webhook, 0, Default::default(), None).is_err());
        assert!(check_agent_delivery("b", &codex, Schedule, 0, Default::default(), None).is_ok());
        assert!(check_agent_delivery("b", &[], Human, 0, Default::default(), None).unwrap_err().why.contains("accepts only no"));
        // Claude sessions that aren't named agents: human-rooted work only; Codex and shells aren't limited.
        assert!(check_claude_origin(SessionKind::Claude, Human).is_ok());
        assert!(check_claude_origin(SessionKind::Claude, Webhook).is_err());
        assert!(check_claude_origin(SessionKind::Codex, Schedule).is_ok());
    }

    #[test]
    fn each_origin_has_its_own_hop_limit() {
        let addon = Origin::parse("addon:counter").unwrap();
        for (origin, max) in [(Origin::Human, 24), (Origin::Lead, 24), (Origin::Schedule, 8), (Origin::Webhook, 8), (addon, 8)] {
            assert_eq!(max_agent_hops(origin), max);
            let accepts = [origin.accepted_as()];
            // A plain Codex session takes every origin, so only the hop decides.
            let checks = |hop| [
                check_hop(origin, hop, Some("baker")),
                check_agent_delivery("a", &accepts, origin, hop, Default::default(), Some("baker")),
                check_session_route(SessionKind::Codex, origin, hop, Some("baker")),
            ];
            for hop in [0, max - 1, max] {
                assert!(checks(hop).iter().all(Result::is_ok), "{origin:?} hop {hop}");
            }
            for hop in [max + 1, max + 7] {
                for e in checks(hop) {
                    let e = e.unwrap_err();
                    let limit = format!("this would be hop {hop} and the maximum is {max} for origin={}.", origin.as_str());
                    assert!(e.why.contains(&limit) && e.why.contains("final message for baker"), "{e}");
                    assert_eq!(e.limit, Limit::Hop(Hop { origin, hop }));
                }
            }
        }
        // A plain Claude session takes the human's work, and what a lead passes on, just as deep.
        for origin in [Origin::Human, Origin::Lead] {
            assert!(check_session_route(SessionKind::Claude, origin, 24, None).is_ok());
            assert_eq!(check_session_route(SessionKind::Claude, origin, 25, None).unwrap_err().limit, Limit::Hop(Hop { origin, hop: 25 }));
        }
        // The stricter origin of a mixed chain decides, so it must never allow more.
        let order = [Origin::Human, Origin::Lead, Origin::Schedule, Origin::Webhook, addon];
        assert!(order.windows(2).all(|w| w[0] < w[1] && max_agent_hops(w[0]) >= max_agent_hops(w[1])));
    }

    #[test]
    fn only_a_message_on_the_last_hop_is_a_dead_end() {
        let warn = |origin, hop, lead| dead_end_warning("baker", Some(5), crate::agents::Route { origin, hop, reply_to: None }, lead);
        for (origin, max) in [(Origin::Human, 24), (Origin::Lead, 24), (Origin::Schedule, 8), (Origin::Webhook, 8)] {
            for hop in 0..max { assert_eq!(warn(origin, hop, false), None, "{origin:?} hop {hop}"); }
            let w = warn(origin, max, false).unwrap();
            for part in ["baker gets this".into(), format!("hop {max} of {max} for origin={}", origin.as_str()), format!("would be hop {}", max + 1),
                "wait_for_state(session_id=5)".into(), "get_recent_output(session_id=5)".into(), "ask the human".into()] {
                assert!(w.contains(&part), "{part}: {w}");
            }
        }
        // A lead agent sends scheduled work on as `lead`, so it can answer from there. Nobody lifts
        // a trigger's work.
        assert_eq!(warn(Origin::Schedule, 8, true), None);
        assert!(warn(Origin::Webhook, 8, true).is_some() && warn(Origin::Human, 24, true).is_some());
        // No session yet: the tools are named without one.
        let route = crate::agents::Route { origin: Origin::Human, hop: 24, reply_to: None };
        assert!(dead_end_warning("baker", None, route, false).unwrap().contains("Use wait_for_state, then get_recent_output to"));
    }

    #[test]
    fn agent_daily_cap() {
        let all = [Origin::Human];
        assert!(check_agent_delivery("a", &all, Origin::Human, 0, crate::store::DailyUsage { count: AGENT_DAILY_PROMPT_CAP - 1, oldest: 1_800_000_012_345 }, None).is_ok());
        let e = check_agent_delivery("a", &all, Origin::Human, 0, crate::store::DailyUsage { count: AGENT_DAILY_PROMPT_CAP, oldest: 1_800_000_012_345 }, None).unwrap_err();
        let cutoff = jiff::Timestamp::from_millisecond(1_800_086_412_345).unwrap().to_zoned(jiff::tz::TimeZone::system());
        assert_eq!(e.limit, Limit::Cap);
        assert_eq!(e.why, format!("agent a already got 200 new messages in the last 24 hours (cap 200; answers to its own messages don't count). Retry after {}, or use note_append to leave an update in a shared note that a reads.", cutoff.strftime("%F %T%.3f %Z")));
    }

    #[test]
    fn approvals_disabled() {
        assert!(!AGENTS_MAY_APPROVE);
    }
}
