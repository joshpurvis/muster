// Wire types mirroring src/model.rs and src/hub.rs (snake_case JSON).

import type { UpdateStatus } from "./updates.ts";

export type WorkspaceId = number;
export type ChannelId = number;
export type SessionId = number;

export type SessionKind = "claude" | "codex" | "antigravity" | "shell";

/** A reference to a directory managed exclusively by Claude Code. */
export interface AccountProfile {
  id: number;
  name: string;
  config_dir: string;
  enabled: boolean;
  created_at: number;
  /** Profiles with the same value were declared to sign in to one account. */
  account_group?: string | null;
  /** Default means this profile: it is the enabled one at Claude Code's default folder
   * (~/.claude), so it is shown wherever Default would be. Older backends omit it. */
  is_default?: boolean;
}

/** Omitted: inherit. "default": Claude Code's default folder (~/.claude), or the profile there. */
export type ProfileChoice = number | "default";

/** src/usage.rs `Status`: only "current" counts as known room. */
export type UsageStatus = "unknown" | "current" | "stale" | "unconfirmed" | "reset";

/** One usage window of one account as last reported to Claude Code's status line. */
export interface UsageWindow {
  status: UsageStatus;
  used_percentage: number | null;
  /** Unix seconds. */
  resets_at: number | null;
  /** Unix ms of the newest report that carried newly fetched data; null: never confirmed. */
  observed_at: number | null;
  reported_at: number | null;
  /** Another profile on the same account whose session reported it. */
  reported_by: string | null;
}

export interface UsageRow {
  choice: ProfileChoice;
  name: string;
  enabled: boolean;
  eligible: boolean;
  ineligible_reason: string | null;
  /** Rows with the same value are one account. */
  account: string;
  same_account_as: string[];
  five_hour: UsageWindow;
  seven_day: UsageWindow;
}

export interface UsageSuggestion {
  choice: ProfileChoice;
  name: string;
  /** Every eligible choice on the suggested account. */
  choices: ProfileChoice[];
  reason: string;
}

/** `codex_usage.get`: Codex's plan limits across recent session logs on this machine. */
export interface CodexUsage {
  /** Unix ms of the latest accepted event. Older backends omit per-window times. */
  observed_at: number;
  windows: { window_minutes: number; used_percentage: number; resets_at: number | null; observed_at?: number }[];
  plan: string | null;
  /** Codex refused a run at its usage limit after these figures: when (Unix ms), the time it
   * said to try again (Unix seconds) when it gave one, and the window that ran out (the one that
   * resets then), if any. Missing from older backends. */
  limit?: { at: number; until: number | null; window_minutes: number | null } | null;
}

/** `antigravity_usage.get`: Antigravity's plan quota as its tabs in Muster last reported it
 * (src/antigravity_usage.rs). Two pools, each with a 5-hour and a weekly window. */
export interface AntigravityUsage {
  pools: {
    /** "gemini" or "3p" (the Claude and GPT models, shown as "Gemini Opus"). */
    id: string;
    /** "Gemini models", "Gemini Opus". */
    name: string;
    /** Shortest window first. */
    windows: {
      window_minutes: number;
      used_percentage: number;
      /** Unix seconds; null while no window is running (the pool is unused). */
      resets_at: number | null;
      /** Unix ms: when a tab last reported it. */
      observed_at: number;
    }[];
  }[];
}

/** One reading of one usage window (`usage_history.get`, src/usage_history.rs). */
export interface UsagePoint {
  /** Unix ms the reading was true. */
  at: number;
  used: number;
  /** Unix s; null when no window was running or it is unknown. */
  resets_at: number | null;
}

/** One window of one account over time. `key` is the sidebar row's: a Claude snapshot row's
 * `account`, "codex" or "antigravity:<pool>". */
export interface UsageSeries {
  key: string;
  tool: "claude" | "codex" | "antigravity";
  name: string;
  window_minutes: number;
  /** Oldest first; the first may be from before `since`. */
  points: UsagePoint[];
}

/** `usage_history.get {since}`. */
export interface UsageHistory {
  now: number;
  since: number;
  series: UsageSeries[];
}

/** `account_usage.get` / `hello.account_usage`. */
export interface AccountUsage {
  evaluated_at: number;
  stale_after_ms: number;
  rows: UsageRow[];
  suggestion: UsageSuggestion | null;
  no_suggestion: string | null;
}

export type AgentState =
  | "starting"
  | "working"
  | "needs_approval"
  | "asking_question"
  | "idle"
  | "error"
  | "stuck"
  | "exited";

export interface Workspace {
  account_profile_id?: number | null;
  id: WorkspaceId;
  name: string;
  path: string;
  is_git: boolean;
  created_at: number;
}

export interface Channel {
  id: ChannelId;
  workspace_id: WorkspaceId;
  name: string;
  cwd: string;
  branch: string | null;
  base_branch: string | null;
  owns_worktree: boolean;
  port_base: number;
  archived: boolean;
  /** v1 per-channel split layout (only read to migrate). */
  layout?: unknown;
  created_at: number;
  last_read_at: number;
  sort_order: number;
  /** Agent permission profile (set by the human only). Missing from old daemons. */
  permissions?: Permissions;
  /** Window showing this channel as a tab. Missing from daemons without windows. */
  window_id?: WindowId | null;
  /** Name is derived by the daemon until the human renames the tab. Missing = false. */
  auto_named?: boolean;
}

export type WindowId = number;

/** A client window (docs/PROTOCOL.md "Windows, tabs and naming", "Groups layout (v2)"). */
export interface Win {
  id: WindowId;
  name: string;
  /** Tasks whose default window this is (v1: the tab order). */
  channel_ids: ChannelId[];
  /** The split tree of groups (opaque to the daemon, owned by this UI). Missing before v2. */
  layout?: unknown;
  /** A connection holds it. */
  open: boolean;
  last_focused_at: number;
  created_at: number;
}

export type CodexSandbox = "read_only" | "workspace_write" | "workspace_write_network" | "full_access";
export type AntigravityMode = "plan" | "accept_edits" | "auto" | "full_access";
export const CLAUDE_MODES = ["plan", "default", "accept_edits", "auto", "bypass"] as const;
export type ClaudeMode = typeof CLAUDE_MODES[number];

export interface Permissions {
  codex_sandbox: CodexSandbox;
  claude_mode: ClaudeMode;
  antigravity_mode: AntigravityMode;
}

export const DEFAULT_PERMISSIONS: Permissions = {
  codex_sandbox: "workspace_write",
  claude_mode: "auto",
  antigravity_mode: "auto",
};

/** Read older two-kind profiles with the same defaults as the daemon. */
export function storedPermissions(saved?: Partial<Permissions>): Permissions {
  if (!saved) return { ...DEFAULT_PERMISSIONS };
  return {
    ...DEFAULT_PERMISSIONS,
    ...saved,
    antigravity_mode: saved.antigravity_mode ??
      (saved.claude_mode === "plan" || saved.codex_sandbox === "read_only" ? "plan" : "auto"),
  };
}

export function approvalParams(s: Pick<SessionInfo, "id" | "state_seq" | "state_since">, decision: Decision) {
  return { id: s.id, decision, state_seq: s.state_seq, state_since: s.state_since };
}

/** A session's queued prompts have waited too long to be typed (src/held.rs). */
export interface QueueHeld {
  /** Unix ms since when the oldest prompt has waited at the head of the queue. */
  since: number;
  /** Why they wait, in Muster's words (lower case, no full stop). */
  reason: string;
  /** Who sent them, each once ("you" for your own). Never their text. */
  senders: string[];
  prompts: number;
}

export interface SessionInfo {
  account_profile_id?: number | null;
  id: SessionId;
  channel_id: ChannelId;
  kind: SessionKind;
  name: string;
  cwd: string;
  state: AgentState;
  state_detail: string | null;
  state_since: number;
  title: string | null;
  parent_id: SessionId | null;
  /** The named agent whose "May start sessions in" grant started it (docs/MCP.md). Absent from an older backend. */
  delegated_by?: number | null;
  pid: number | null;
  exit_code: number | null;
  cols: number;
  rows: number;
  /** Last PTY resizer: "local" or "device:<id>". Missing on older daemons. */
  size_owner?: string | null;
  /** Typing is paused: earlier input may not have reached the terminal. Cleared by
   * `session.continue_input` (or a new run). */
  input_interrupted?: boolean;
  /** The folder the process is in now (follows `cd` and Claude's `/cd`); `cwd` is where it started. */
  live_cwd?: string;
  /** Changes with every state/detail change and answered prompt (stale-approval guard). */
  state_seq?: number;
  queued: number;
  /** Set while its queued prompts are held: 15 minutes behind anything but the agent's own
   * turn, or an hour behind a turn (the sidebar's Needs you box). Missing from older daemons. */
  queue_held?: QueueHeld | null;
  /** Quiet messages (`tell_agent` with wake=false, src/quiet.rs) waiting for its next turn. Missing
   * from older daemons. */
  quiet_waiting?: number;
  /** Built-in subagents the agent is running right now (runtime only). */
  subagents?: number;
  /** Sub-agents and commands it started in the background that haven't reported back; a named
   * agent never sleeps while one runs (src/sleep.rs). Missing from older daemons. */
  background?: number;
  created_at: number;
  /** The window showing this session as a tab. Missing before v2: then its channel's window. */
  window_id?: WindowId | null;
  /** A named agent's closed tab (`session.hide`): it runs on in no window until it is shown
   * again (`session.set_window`). Missing from older daemons. */
  hidden?: boolean;
  /** What its current (or last) run bills to, set when it starts: a named agent's provider
   * change shows here only once a restart applies it. Missing from older daemons. */
  provider?: Provider;
  /** Unix ms of the last model request the daemon saw (a turn's start or end); null before
   * the conversation's first turn, and for shells. Missing from older daemons. */
  last_turn_at?: number | null;
  /** When the prompt cache has likely expired (`last_turn_at` + the provider's lifetime);
   * null for shells, before the first turn, or with the warning off. */
  cache_cold_at?: number | null;
  /** The cache lifetime that applies to this run, in minutes (its kind, provider, launch
   * environment and the prefs). Zero means never cold. Null when warnings or caching are off, or for shells. */
  cache_ttl_min?: number | null;
}

export type EventKind =
  | "note"
  | "prompt"
  | "state_change"
  | "session_started"
  | "session_exited"
  | "hook"
  | "mcp_call"
  | "agent_post"
  | "approval"
  | "system";

export interface TimelineEvent {
  id: number;
  channel_id: ChannelId | null;
  session_id: SessionId | null;
  kind: EventKind;
  // deno-lint-ignore no-explicit-any
  data: any;
  ts: number;
}

/** Where a message chain started (docs/MCP.md "Agents"). */
export type Origin = "human" | "lead" | "schedule" | "webhook" | `addon:${string}`; // "lead": scheduled work a lead agent passed on, never in accepts_origins

/** A named agent (`agent.list`, `agent_upserted`; src/agents.rs `agent_json`). */
/** Where an agent's model runs (src/openrouter.rs): the CLI's own login, or OpenRouter (pay per
 * token). Missing from backends without OpenRouter support. */
export type Provider = "subscription" | "openrouter";

export type AgentWorkingLocation = { mode: "home" } | { mode: "main" | "worktree"; workspace_id: number };

/** A move to another Claude account waiting for the agent's next start (src/agents.rs `Handoff`). */
export interface AgentHandoff {
  /** The profile its previous conversation lives on (null: Default). */
  from: number | null;
  at: number;
  reason?: string;
}

/** What `agent.update` did with a move to another account (src/agents.rs `switch_account`). */
/** What `agent.update` did with a CLI switch (`kind_switch`). */
export interface AgentKindSwitch {
  from: Agent["kind"];
  to: Agent["kind"];
  now: boolean;
  running: boolean;
  outcome: "next_start" | "restarted" | "busy" | "replaced" | "failed";
  /** Persona files moved aside, e.g. CLAUDE.md.before-claude. */
  kept_aside: string[];
  error?: string;
  why?: string;
}

export interface AgentSwitch {
  /** The new profile's name. */
  to: string;
  now: boolean;
  /** It had a run to restart (older daemons: absent). */
  running?: boolean;
  outcome: "next_start" | "restarted" | "busy" | "replaced" | "after_notes" | "failed";
  notes: "asked" | "skipped";
  notes_skipped?: "off" | "not_running" | "busy" | "at_limit";
  error?: string;
  /** With `busy`: why it couldn't restart now (an unsent draft, keys just typed, ...). */
  why?: string;
}

export interface Agent {
  account_profile_id?: number | null;
  /** A move to another account its next start hands off from (older daemons: absent). */
  handoff?: AgentHandoff | null;
  provider?: Provider;
  id: number;
  name: string;
  kind: "claude" | "codex" | "antigravity";
  model: string | null;
  effort: string | null;
  persona: string;
  permissions: Permissions;
  accepts_origins: Origin[];
  autostart: boolean;
  home_dir: string;
  working_location?: AgentWorkingLocation;
  reset_on_next_start?: boolean;
  working_directory?: string | null;
  /** Its own tab (task). */
  channel_id: ChannelId | null;
  /** Its current session (live or exited). */
  session_id: SessionId | null;
  resumable: boolean;
  created_at: number;
  /** Sleeps after this many idle minutes (null: never; older daemons: absent). */
  sleep_after_min?: number | null;
  /** Its process was stopped while idle; the next message sent with wake on wakes it (src/sleep.rs). */
  asleep?: boolean;
  /** Asleep since (Unix ms). */
  asleep_at?: number | null;
  /** The human lets it start itself fresh from a handoff file (MCP `start_fresh`; docs/MCP.md
   * "Self handoff"). Older daemons: absent. */
  self_handoff?: boolean;
  /** When it last did (Unix ms). */
  self_handoff_at?: number | null;
  /** The kinds this backend lets start themselves fresh. Absent from older backends: Claude only. */
  self_handoff_kinds?: Agent["kind"][];
  /** Its sessions get Muster's message tools in the prompt from the start, instead of looking each
   * one up (src/mcp/tools.rs `UP_FRONT`). Claude and Antigravity. Older daemons: absent. */
  tools_up_front?: boolean;
  /** The kinds `tools_up_front` works with. Absent from a backend that has it for Claude alone. */
  tools_up_front_kinds?: Agent["kind"][];
  /** A lead agent (Claude, Codex or Antigravity): what it sends from scheduled work goes as origin "lead", taken like the human's (docs/MCP.md "Lead agents"). Absent from an older backend. */
  lead?: boolean;
  /** Owner grant for direct plumbing merges. Absent on older backends. */
  merge_pr?: boolean;
  /** Whether this backend supports the lead role for this kind. Older backends exclude Codex. */
  can_lead?: boolean;
  /** Workspaces besides its own it may start sessions in (Edit agent, "May start sessions in";
   * docs/MCP.md "Starting sessions in another workspace"). Only the window adds one. Absent from
   * an older backend. */
  spawn_workspaces?: WorkspaceId[];
  /** The kinds Edit agent can switch it between (older backends send an empty list for Codex).
   * Absent from an older backend, which can't switch. */
  switch_kinds?: Agent["kind"][];
  /** Why its last wake failed, while it is still asleep (it stays asleep; the next message or
   * typing tries again). */
  wake_error?: string;
}

/** A message muster delivered to an agent, or refused to (`agent.messages`, `agent_message`). */
export interface AgentMessage {
  id: number;
  /** Sender label: an agent name, `session:<id>`, `human`. */
  from: string;
  from_session: SessionId | null;
  /** The recipient's name (`#<id>` once removed). */
  to: string;
  to_agent: number;
  to_session: SessionId | null;
  origin: Origin;
  hop: number;
  reply_to: number | null;
  created_at: number;
  /** Null for messages from before muster kept the text. */
  text: string | null;
  reply: string | null;
  replied_at: number | null;
  /** Where the turn's final message went. Older daemons omit this. */
  final_delivery?: "pending" | "returned" | { agent: { msg: number } } |
    { session: { quiet_id: number } } | { log: { reason: string } } | null;
  /** Why the agent's policy refused it (never delivered). */
  refused: string | null;
  /** Typed in after the agent's prompt cache had likely expired: how long it had been idle
   * (ms). Null or missing: warm, not delivered yet, or an older daemon. */
  cold_idle_ms?: number | null;
  /** The agent's later answer (MCP `reply`), and how it reached the asker. Missing: an older
   * daemon. */
  answer?: LateAnswer | null;
  /** Sent without waking the agent (`tell_agent` or `reply` with wake=false, src/quiet.rs): it
   * waits for the agent's next turn and arrives as context then. Missing: an older daemon. */
  quiet?: boolean;
  /** When a turn's start showed it (quiet messages only). */
  shown_at?: number | null;
  /** When it expired unshown (after 7 days). */
  expired_at?: number | null;
}

/** How a late reply stands: `pending`/`delivering` until it reaches the asker. */
export type LateAnswerStatus =
  | "pending"
  | "delivering"
  | "returned"
  | "delivered"
  | "shown"
  | "refused"
  | "undelivered";

export interface LateAnswer {
  text: string;
  /** When the agent replied (unix ms). */
  at: number;
  from_session: SessionId;
  origin: Origin;
  hop: number;
  status: LateAnswerStatus;
  note?: string | null;
  /** The message that carried it to an asking agent. */
  msg?: number | null;
  /** The session it was typed into (or, sent quietly, the one it waits for). */
  session?: SessionId | null;
  /** A quiet reply, either requested with wake=false or forced at the end of the chain. */
  quiet?: boolean;
  /** Sent quietly and kept for the asker: where the carrying message stands now (src/agents.rs
   * `quiet_state`), whatever page of the log holds it. Missing from an older daemon. */
  quiet_state?: QuietState | null;
}

/** Where the message carrying a quiet late reply stands: an agent's (`msg`, `to`) or a plain
 * session's (`session`). `at`: when it was shown (or an agent's expired); `reason`: why it was
 * dropped. */
export interface QuietState {
  state: "waiting" | "shown" | "expired" | "dropped";
  at?: number | null;
  reason?: string | null;
  msg?: number | null;
  to?: string | null;
  session?: SessionId | null;
}

/** A New agent template (`agent.templates`). */
export interface AgentTemplate {
  id: string;
  label: string;
  about: string;
  name: string;
  kind: "claude" | "codex" | "antigravity";
  model: string | null;
  effort: string | null;
  persona: string;
  permissions: Permissions;
  accepts: Origin[];
  autostart: boolean;
}

/** `agent.models`: what the agent dialog offers per CLI (src/agents.rs `model_catalog`). */
export interface KindModels {
  /** `efforts`: this model's levels where they differ from the CLI's (null: the CLI's). */
  models: { id: string; note: string | null; efforts: string[] | null }[];
  efforts: string[];
}
export type ModelCatalog = Record<"claude" | "codex" | "antigravity", KindModels>;

/** One model from OpenRouter's public list (`openrouter.models`). */
export interface OpenRouterModel {
  /** What `--model` / `-m` gets, e.g. `anthropic/claude-sonnet-5.5`. */
  id: string;
  name: string;
  /** The id's prefix without `~`, for grouping. */
  vendor: string;
  context_length: number | null;
  /** US dollars per million tokens. */
  prompt_per_m: number | null;
  completion_per_m: number | null;
  created: number | null;
  /** An alias (`~anthropic/claude-opus-latest`): the model it points at now. */
  alias_of?: string | null;
}

/** `openrouter.models`: the daemon's cached copy of OpenRouter's list, filtered for coding agents. */
export interface OpenRouterModels {
  key_present: boolean;
  models: OpenRouterModel[];
  /** Unix ms of the fetch (null: never fetched). */
  fetched_at: number | null;
  stale: boolean;
  /** Why the last fetch failed (null: it didn't). */
  error: string | null;
}

// ---------------- schedules (docs/PROTOCOL.md "Schedules") ----------------

/** The GitHub events a trigger polls for. */
export type GhEvent = "pr_opened" | "ci_failed";
/** What a trigger waits for (Phase 2): runs have origin `webhook`, shown as "Triggered". */
export type TriggerWhen =
  | { kind: "note"; note_id: number; quiet_min: number }
  | { kind: "git"; repo: string; branch: string }
  | { kind: "github"; repo: string; event: GhEvent; branch: string | null; every_min: number }
  | { kind: "url"; name: string }
  | { kind: "files"; folder: string; pattern?: string | null; recursive: boolean; quiet_min: number };
/** When a schedule runs: a 5-field cron line (or `@daily` and friends), once at a time, or when
 * something happens (a trigger). */
export type When = { kind: "cron"; cron: string } | { kind: "once"; at: number } | TriggerWhen;
/** What `schedule.create` / `.update` / `.preview` take: a one-off may also be a wall-clock time
 * ("2026-10-21T15:30") the backend reads in the schedule's `tz`. */
export type WhenInput =
  | { kind: "cron"; cron: string }
  | { kind: "once"; at: number }
  | { kind: "once"; local: string }
  | { kind: "note"; note_id: number; quiet_min?: number }
  | { kind: "git"; repo: string; branch: string }
  | { kind: "github"; repo: string; event: GhEvent; branch?: string | null; every_min?: number }
  | { kind: "url"; name: string }
  | { kind: "files"; folder: string; pattern?: string | null; recursive?: boolean; quiet_min?: number };

/** A "Then…" step: ask an agent (the prompt may quote `{reply}`), or on failure just notify. */
export interface ThenStep {
  notify: boolean;
  agent: string | null;
  agent_id: number | null;
  prompt: string;
  then: Then | null;
}
export interface Then {
  on_success: ThenStep | null;
  on_failure: ThenStep | null;
}
/** What `schedule.create` / `.update` take as `then` (agents by name). */
export interface ThenInput {
  on_success?: { agent: string; prompt: string; then?: ThenInput } | null;
  on_failure?: { notify: true } | { agent: string; prompt: string; then?: ThenInput } | null;
}
/** An event a trigger holds for its next run (or recorded with a triggered run). */
export interface TriggerEvent {
  at: number;
  /** What happened, one line per event. */
  text: string;
  count: number;
  /** Data came with it (trigger URL, `muster trigger`). */
  payload: boolean;
}

export type MissedRule = "auto" | "run_once" | "skip";
export type RunOutcome =
  | "pending"
  | "replied"
  | "blocked"
  | "no_reply"
  | "ended"
  | "timed_out"
  | "refused"
  | "skipped"
  | "failed";

/** A schedule's runs failing in a row (`Schedule.failing`). */
export interface ScheduleFailing {
  /** How many in a row (of its newest 20 runs at most). */
  runs: number;
  /** The newest failure's outcome. */
  outcome: RunOutcome;
  /** "refused: agent alpha accepts only webhook messages, …": the outcome and the first sentence
   * of its reason. */
  reason: string;
  /** When the first of them started (Unix ms). */
  since: number;
}

/** One run of a schedule (`schedule.runs`, `schedule_run`, `Schedule.last_run`). */
export interface ScheduleRun {
  id: number;
  schedule_id: number;
  /** The planned time (unix ms); now for Run now. */
  slot: number;
  kind: "scheduled" | "catch_up" | "manual" | "triggered" | "chain";
  started_at: number;
  finished_at: number | null;
  outcome: RunOutcome;
  /** Replied after the wait ended (the outcome reads "replied"). */
  late_reply: boolean;
  /** Why it was skipped, refused, blocked or failed; a catch-up's note. */
  reason: string | null;
  msg_id: number | null;
  /** The message it sent, with its reply, as `agent.messages` has it. */
  message: AgentMessage | null;
  /** A "Then…" step: the run it follows, its place ("s"/"f" per level), its agent. */
  parent_run?: number | null;
  step?: string | null;
  agent?: string | null;
  /** A triggered run: what happened. */
  event?: TriggerEvent | null;
}

/** A git, GitHub or files trigger's watcher. */
export interface TriggerWatch {
  state: "ok" | "waiting" | "gh_not_signed_in" | "gh_missing" | "error";
  detail: string | null;
  checked_at: number | null;
  next_at: number | null;
}

/** A recurring or one-off message to a named agent (`schedule.list`, `schedule_upserted`). */
export interface Schedule {
  id: number;
  agent_id: number;
  agent: string | null;
  name: string;
  prompt: string;
  when: When;
  /** IANA name, e.g. "Europe/London". */
  tz: string;
  /** "At 09:00, Monday to Friday", "Once, Tue 21 Oct 2026 at 15:30". */
  reading: string;
  missed: MissedRule;
  missed_effective: "run_once" | "skip";
  conversation: "continue" | "fresh";
  notify: "on_failure" | "always" | "never";
  note_id: number | null;
  note_title: string | null;
  quiet_hours: boolean;
  daily_cap: number | null;
  starts_at?: number | null;
  ends_at?: number | null;
  max_runs?: number | null;
  runs_completed?: number;
  paused: boolean;
  /** The next slot will be skipped. */
  skip_next: boolean;
  /** Null: a one-off that ran. */
  next_run: number | null;
  last_slot: number | null;
  /** "proposed": an agent's proposal waiting for the human's approval (it never runs before).
   * "held": made or changed outside Muster's window (the command line, a script), waiting for
   * the owner's click the same way (`held`). */
  status: "active" | "paused" | "expired" | "done" | "proposed" | "held";
  /** Claude subscription agents' recurring schedules only. */
  expires_at: number | null;
  expires_soon: boolean;
  created_at: number;
  updated_at: number;
  last_run: ScheduleRun | null;
  /** Its last runs that counted failed, two or more in a row (absent otherwise, and from older
   * backends). Skipped and running runs neither count nor break the row; a reply does. */
  failing?: ScheduleFailing | null;
  /** Phase 2 (absent from older backends): fired by an event, not the clock. */
  trigger?: boolean;
  origin?: "schedule" | "webhook";
  then?: Then | null;
  /** A trigger's event waiting for its run (at `next_run`). */
  pending?: TriggerEvent | null;
  watch?: TriggerWatch | null;
  /** A note trigger's note, and whether the human allows triggers on it. */
  note?: { id: number; title: string; triggers: boolean } | null;
  /** A URL trigger's address (its secret: `trigger.secret`). */
  url?: string | null;
  /** Phase 3: made by an agent (a proposal, or a reminder it set for itself); null: by you. */
  made_by?: MadeBy | null;
  /** What it would use (only for schedules an agent made, and held ones). */
  estimate?: ScheduleEstimate | null;
  /** Made or changed outside Muster's window: it waits for your click on Approve. */
  held?: ScheduleHeld | null;
}

/** Why a schedule waits for your approval when no agent proposed it. */
export interface ScheduleHeld {
  /** What was done outside the window, in order. */
  what: ("made" | "changed" | "resumed" | "unskipped" | "renewed")[];
  at: number;
  /** Where it came from, in words. */
  why: string;
}

/** Who made a schedule when it wasn't you. */
export interface MadeBy {
  agent_id: number;
  agent: string;
  kind: "proposal" | "reminder";
  /** Why, in the agent's own words. */
  reason: string;
  at: number;
  /** When you approved it (a proposal); null: waiting. */
  approved_at: number | null;
  /** The schedule it replaces: approving it pauses that one in the same click. `name` is its
   * name now (or when proposed, once `gone`: removed since); `paused`: already paused. */
  replaces?: { id: number; name: string; gone: boolean; paused: boolean } | null;
}

/** A proposal's estimated use. */
export interface ScheduleEstimate {
  runs_per_week: number | null;
  max_per_day: number | null;
  billing: "claude_subscription" | "openrouter" | "codex" | "other";
  recent_unattended_7d: number;
  /** In words: runs, what pays for them, the caps that bound them. */
  text: string;
  /** The same, one sentence each (how often, what pays, the caps). */
  lines?: string[];
}

/** OpenRouter spend today (UTC day) and the daily caps (`ScheduleSettings.spend`). */
export interface SpendInfo {
  key_present: boolean;
  /** Dollars billed to the key today; null before a reading. */
  today: number | null;
  /** The overall daily cap (always on). */
  cap: number;
  /** Spent while no agent of Muster's was working (other use of the key). */
  other: number;
  agents: { id: number; name: string; spent: number; cap: number | null }[];
  checked_at: number | null;
  error: string | null;
  resets_at: number;
}

/** Scheduling settings (`schedule.settings.get` / `.set`, `schedule_settings`). */
export interface ScheduleSettings {
  /** "Pause all schedules". */
  paused: boolean;
  /** "HH:MM". */
  quiet_start: string;
  quiet_end: string;
  /** Unattended (scheduled or triggered) messages per agent per 24 hours. */
  unattended_cap: number;
  /** This machine's zone (read-only). */
  tz: string;
  /** OpenRouter spend and caps (Phase 2 backends). */
  spend?: SpendInfo;
  /** Folders file triggers may watch (Phase 3 backends; empty: none, the default). */
  watch_folders?: string[];
}

/** `schedule.preview`: what a timing means, before saving it. */
export interface SchedulePreview {
  reading: string;
  tz: string;
  /** Up to 3 next runs (unix ms). */
  next: number[];
  /** Each of those falls in quiet hours (and quiet hours apply). */
  quiet: boolean[];
  quiet_hours_default: boolean;
  missed_default: "run_once" | "skip";
  expires: boolean;
  expiry_warning?: string | null;
  /** A trigger (no times to list). */
  trigger?: boolean;
  /** A note trigger whose note doesn't allow triggers yet. */
  note_triggers_off?: boolean;
  daily_cap_default?: number;
}

// ---------------- pull requests to merge (docs/PROTOCOL.md "Pull requests to merge") ----------------

export type PrStatus = "rejected" | "writing" | "waiting" | "merging" | "merged" | "stale" | "changes_asked" | "withdrawn" | "closed";
/** One of the four rules: passed, failed, not failed but Merge is off, GitHub still working, nothing to check. */
export type PrMark = "pass" | "fail" | "warn" | "wait" | "none";

/** What Muster read from GitHub about a card's pull request (`gh pr view`). */
export interface PrRead {
  at: number;
  /** OPEN, CLOSED or MERGED. */
  state: string;
  draft: boolean;
  head_sha: string;
  base: string;
  mergeable: string;
  merge_state: string;
  title: string;
  url: string;
  author: string;
  additions: number;
  deletions: number;
  files: number;
  merge_commit?: string;
  /** Auto-merge is on for it on GitHub. */
  auto_merge?: boolean;
  /** GitHub's reply lacked a field the rules rest on. */
  incomplete?: boolean;
  checks: { total: number; passed: number; failed: number; running: number; failing?: string[]; waiting?: string[] };
}

export interface PrVerdict {
  ok: boolean;
  state: PrMark;
  commit: PrMark;
  base: PrMark;
  checks: PrMark;
  /** Why not, after "Not merged: " ("it conflicts with master"). */
  reason?: string;
}

/** A pull request card as `pr.list`, `pr.get` and `pr_upserted` give it. */
/** A picture's size in pixels. */
export interface PrSize {
  width: number;
  height: number;
}

export interface ComparisonCell {
  number?: string;
  text: string;
}
export type CardCosts = Record<"time" | "money" | "usage" | "risk", string>;
export interface PictureFocus { x: number; y: number }

export interface CardRewrite {
  asked_as?: Record<string, unknown>;
  rewritten?: { by: string; at: number } | { fallback: string; problems?: string[] };
}

/** Text a card offers with a Copy button. */
export interface CopyItem {
  label: string;
  text: string;
  hint?: string;
  mono?: boolean;
}
export interface ActionStep {
  text: string;
  done: boolean;
  /** What this step opens and pastes, shown right under it. */
  links?: Question["links"];
  copy?: CopyItem[];
}

export interface CardExtra {
  due_at?: number;
  due_label?: string;
  est_minutes?: number;
  project?: string;
  channel_id?: number;
  snoozed_until?: number;
  rejected?: { reason?: string; at: number };
  copy_blocks?: CopyItem[];
  videos?: { path?: string; caption: string; duration_s?: number }[];
}
export interface ActionCard extends CardRewrite, CardExtra {
  opened_at?: number;
  alert?: boolean;
  nag_every_min?: number;
  /** Production waits for this card: it is pinned above all others. */
  blocking_prod?: boolean;
  last_nagged_at?: number;
  id: number;
  title: string;
  summary: string;
  project: string;
  created_at: number;
  updated_at: number;
  kind: "action" | "approval" | "outreach" | "review";
  /** `writing`: card-writer has it. The window gets its id, status and updated_at alone. */
  status: "writing" | "open" | "rejected" | "done" | "withdrawn";
  /** Counts its posts, updates and reopenings. */
  post?: number;
  poster?: QuestionWho;
  source: string;
  external_id?: string;
  steps?: ActionStep[];
  resume_schedule_id?: number;
  primary_action?: { label: string; url?: string; style?: string };
  changes?: Pr["comparison_rows"];
  worked_example?: Pr["worked_example"];
  pictures?: Question["pictures"];
  links?: Question["links"];
  details?: string;
  media_version?: number;
}

export interface Pr extends CardRewrite, CardExtra {
  /** The card's headline in plain words. Without one the window shows GitHub's title. */
  title?: string;
  comparison_rows?: { what: string; before: ComparisonCell; after: ComparisonCell }[];
  subject?: string;
  worked_example?: { case: string; before: string; after: string };
  costs?: CardCosts;
  technical?: string;
  id: number;
  /** "P3". */
  card: string;
  status: PrStatus;
  created_at: number;
  updated_at: number;
  poster: QuestionWho;
  repo: string;
  number: number;
  /** The commit the agent posted the card for: the only one Merge merges. */
  head_sha: string;
  summary: string;
  who_notices: string;
  /** `too_tall`: left out by post_pr for being too tall to read (its size); `file` is empty then. */
  pictures?: { path: string; caption: string; side: "before" | "after"; focus?: PictureFocus; file: string; too_tall?: PrSize }[];
  tests: string;
  undo: string;
  after_merge: string;
  details?: string;
  post: number;
  /** "Not now": set aside at this time. */
  later?: number;
  github?: PrRead;
  verdict?: PrVerdict;
  read_error?: { at: number; text: string };
  /** The last Merge that didn't merge. `unknown`: Muster asked GitHub but couldn't confirm the
   * result (it may still merge); `not_told`: a restart cut it off, so the poster wasn't told. */
  refused?: { at: number; reason: string; github_said?: string; unknown?: boolean; not_told?: boolean };
  merge?: { at: number; sha: string; post?: number; base?: string; sent_at?: number; done_at?: number; commit?: string;
    /** Muster started it once the checks passed: when the human clicked "Merge when checks complete". */
    armed_at?: number };
  /** "Merge when checks complete": merge that commit once its checks pass (only a waiting card).
   * `passed`: all that GitHub lists had at the last read; Muster reads once more before it merges, or
   * stops if checks it listed before (`missing`: "CI / integration and 2 more") are still gone. */
  merge_when_ready?: { at: number; sha: string; post: number; base: string; passed?: { at: number; total: number; missing?: string } };
  /** Why that stopped before it merged; the card waits for the human again. */
  auto_merge_stopped?: { at: number; armed_at: number; reason: string };
  changes?: { at: number; words: string };
  stale_told?: boolean;
  withdrawn?: { at: number; reason: string };
  closed?: { at: number; reason: string };
  outbox?: { kind: "merged" | "refused" | "changes_asked" | "stale"; at: number; from: string; delivery: { status: QuestionDeliveryStatus; retry_at?: number; note?: string; to?: string } }[];
}

// ---------------- questions for the human (docs/PROTOCOL.md "Questions") ----------------

/** A session acting on a question (the asker, a lead that passed it on, a recorder). */
export interface QuestionWho {
  /** A named agent's name, else "Claude (task)" and the like. */
  label: string;
  session_id: SessionId;
  kind: SessionKind;
  agent_id?: number;
  parent_id?: SessionId;
}

export interface QuestionChoice {
  pictures?: Question["pictures"];
  video?: NonNullable<CardExtra["videos"]>[number];
  costs?: CardCosts;
  needs_you?: string;
  letter: string;
  text: string;
  why?: string;
}

export type QuestionDeliveryStatus = "pending" | "delivering" | "delivered" | "not_needed" | "refused" | "undelivered";

export interface QuestionAnswer {
  option_notes?: Record<string, string>;
  /** An answer may consist entirely of words or option notes. */
  picked: string[];
  /** The human's words, verbatim (empty: a click on an option in the tab). */
  words: string;
  how: "chat" | "tab" | "default";
  recorded_by?: QuestionWho;
  at: number;
  delivery: {
    status: QuestionDeliveryStatus;
    retry_at?: number;
    note?: string;
    /** An agent's name or `session <id>`. */
    to?: string;
    msg_id?: number;
    session_id?: SessionId;
    at?: number;
    /** When the human dismissed a permanently failed delivery warning in the Questions tab. */
    dismissed_at?: number;
    /** Muster started the asker in a new conversation for it: its old one was cold and large
     * (`why`, a few words), or the human asked for one. `replaces`: the old conversation's id. */
    fresh?: { why: string; replaces?: string };
  };
}

/** A question as `question.list {full: true}`, `question.get` and `question_upserted` give it. */
export interface FollowThrough {
  stage: "pending" | "merged" | "staging_verified" | "done" | "blocked" | "not_applicable";
  updated_at: number;
  note?: string;
  url?: string;
  /** With stage blocked: the question and the action card it waits for. */
  blocked_by?: number;
  blocked_by_card?: number;
  stalled_card_id?: number;
  dismissed?: boolean;
}

export interface Question extends CardRewrite, CardExtra {
  track_follow_through?: boolean;
  follow_through?: FollowThrough | null;
  changes?: { what: string; today: ComparisonCell; after: Record<string, ComparisonCell> }[];
  subject?: string;
  worked_example?: { case: string; today: string; after: Record<string, string> };
  background?: string;
  technical?: string;
  id: number;
  /** "Q<id>". */
  number: string;
  status: "open" | "answered" | "withdrawn" | "rejected";
  created_at: number;
  updated_at: number;
  asker: QuestionWho;
  passed_on_by?: QuestionWho;
  product?: string;
  question: string;
  context: string;
  example: string;
  kind: "pick_one" | "yes_no" | "pick_several" | "own_words";
  options: QuestionChoice[];
  /** The asker's pick (letters). */
  pick: string[];
  if_no_answer: string;
  holding_up?: string;
  area: "merge" | "money" | "public" | "customer_dns" | "other";
  pictures?: { path?: string; caption: string; side?: "before" | "after"; focus?: PictureFocus }[];
  links?: { label: string; url: string }[];
  details?: string;
  note_to_self: string;
  answer?: QuestionAnswer;
  withdrawn?: { at: number; reason: string };
  /** Open questions: the asker as it was when this was sent. */
  asker_now?: {
    session_id?: SessionId;
    state: AgentState | "gone";
    running: boolean;
    asleep: boolean;
    cold: boolean;
    idle_ms?: number | null;
    /** An answer now would start its recipient in a new conversation (its old one is cold and
     * large): why, the old one's size in thousands of tokens, whether it is asleep, and `to`, the
     * lead's name when the answer goes to the lead of an asker that ended. Null otherwise. */
    new_conversation?: { why: string; size_k?: number | null; asleep?: boolean; to?: string | null } | null;
  };
  /** Answered ones: the human may still take it back (an answer given in the tab, not yet read). */
  can_undo?: boolean;
  /** When the asking agent got the message that carried the answer. */
  read_at?: number | null;
}

export type ServerEvent =
  | { event: "addons_changed"; data: Record<string, never> }
  | { event: "panel_upserted"; data: Panel }
  | { event: "panel_removed"; data: { id: number } }
  | { event: "note_upserted"; data: Note }
  | { event: "note_removed"; data: { id: number } }
  | { event: "account_profiles_changed"; data: AccountProfile[] }
  | { event: "account_usage_changed"; data: AccountUsage }
  | { event: "workspace_upserted"; data: Workspace }
  | { event: "workspace_removed"; data: { id: WorkspaceId } }
  | { event: "channel_upserted"; data: Channel }
  | { event: "channel_removed"; data: { id: ChannelId } }
  | { event: "session_upserted"; data: SessionInfo }
  | { event: "session_removed"; data: { id: SessionId } }
  | { event: "event"; data: TimelineEvent }
  | { event: "notice"; data: { level: "info" | "warn" | "error"; text: string; schedule?: number } }
  | { event: "window_upserted"; data: Win }
  | { event: "window_removed"; data: { id: WindowId } }
  /** Another page took over the window this one showed; sent to this connection only. */
  | { event: "window_taken"; data: { id: WindowId } }
  | { event: "channel_folders_changed"; data: import("./shared_folders.ts").SharedFolders }
  | { event: "agent_upserted"; data: Agent }
  | { event: "agent_removed"; data: { id: number; name: string } }
  | { event: "agent_message"; data: AgentMessage }
  | { event: "schedule_upserted"; data: Schedule }
  | { event: "schedule_removed"; data: { id: number; agent_id: number } }
  | { event: "schedule_run"; data: ScheduleRun }
  | { event: "schedule_settings"; data: ScheduleSettings }
  | { event: "updates_changed"; data: UpdateStatus }
  | { event: "prefs_changed"; data: WindowPrefs }
  | { event: "daemon_stopping"; data: { reason: string } }
  | { event: "question_upserted"; data: Question }
  | { event: "card_upserted"; data: ActionCard }
  | { event: "pr_upserted"; data: Pr }
  /** Something was stopped, got through or was dismissed. */
  | { event: "blocked_changed"; data: { open_count: number } }
  // Connection-scoped, only to a client that asked `session.attach` for a `replay` kind.
  | {
    event: "attach_info";
    data: {
      id: SessionId;
      kind: "full" | "screen" | "delta";
      offset: number;
      generation: number | null;
      epoch: string;
      size_rev: number | null;
    };
  }
  /** Phone only: this device's alert subscription or its delivery status changed. */
  | { event: "push_changed"; data: { device_id: number } };

/** Preferences every window shares, kept by the backend (`prefs.get` / `prefs.set`). */
/** Prompt-cache lifetimes in minutes (`prefs.cache_ttl`, src/cache.rs). */
export interface CacheTtl {
  claude: number;
  claude_openrouter: number;
  /** Codex logged in with ChatGPT; 0 (the default) means it never goes cold. */
  codex_chatgpt: number;
  codex_openrouter: number;
  antigravity: number;
}

export interface WindowPrefs {
  /** Native windows show the system title bar. */
  decorations: boolean;
  /** Shell new shell tabs run; absent: the account's login shell (`hello.login_shell`). */
  shell?: string;
  /** Warn when an agent's prompt cache has likely expired. Missing from older backends. */
  cache_warn?: boolean;
  /** Each CLI/provider pair's prompt-cache lifetime, in minutes. */
  cache_ttl?: Partial<CacheTtl>;
  /** Muster starts resting agents with very large conversations in new ones (src/auto_reset.rs).
   * Changed only from the window. Missing from older backends. */
  auto_reset?: boolean;
  /** Muster types automated messages into Antigravity agents and sessions (src/agy_switch.rs).
   * Off by default; on only from the owner (this window, or the CLI outside Muster). Missing
   * from older backends. */
  antigravity_messaging?: boolean;
  /** The viewer's own preferences, `{}` until one is saved. Missing from backends that leave them
   * to each browser. */
  viewer?: ViewerPrefs;
  /** Raised by every `prefs.set` (missing from the first builds that had prefs). */
  revision?: number;
}

/** src/viewer_prefs.rs: a field nobody saved yet is absent. `Prefs` (viewer_prefs.ts) says what
 * each means. */
export interface ViewerPrefs {
  font_size?: number;
  theme?: "system" | "dark" | "light";
  last_agent?: "claude" | "codex" | "shell" | "antigravity" | "none";
  recent?: string[];
  recent_folders?: string[];
  status_line?: boolean;
  alt_to_terminal?: boolean;
  jump_raises?: boolean;
  agent_feed?: boolean;
  hidden_runs?: Record<string, number>;
  usage_card?: boolean;
  usage_hidden?: string[];
  codex_model?: string;
  cold_dismissed?: string[];
  dismissed_updates?: Record<string, string>;
}

/** A closed tab (src/model.rs `EndedSession`), for "Archived sessions" (docs/UI.md). */
export interface EndedSession {
  id: SessionId;
  channel_id: ChannelId;
  /** The channel's name now, else as it was when the tab closed. */
  channel_name: string;
  /** The channel is archived (or gone). */
  channel_archived: boolean;
  kind: SessionKind;
  name: string;
  title: string | null;
  cwd: string;
  account_profile_id: number | null;
  /** The named agent whose session it was. */
  agent: string | null;
  /** The CLI's own conversation id (Claude's session id, Codex's thread). */
  conversation: string | null;
  /** The model and effort level it was started with, as passed to the CLI. null: the CLI's default,
   * a shell, or a tab closed before Muster kept them. Absent from an older backend. */
  model?: string | null;
  effort?: string | null;
  /** null: still running when the tab closed (closing stopped it). */
  exit_code: number | null;
  created_at: number;
  ended_at: number;
}

export type BlockedKind = "guard_denied" | "card_bounced" | "mcp_refused";

/** One stopped call, card or message (src/blocked.rs `Event::view`), for the Blocked log (docs/UI.md). */
export interface BlockedEvent {
  id: number;
  created_at: number;
  kind: BlockedKind;
  agent_id: number | null;
  /** The named agent, else the session's label. null: only a folder is known. */
  agent_name: string | null;
  session_id: SessionId | null;
  tool: string;
  target: string | null;
  reason: string;
  source: string;
  /** Earlier equal refusals this row stands for as well. */
  repeats: number;
  resolved_at: number | null;
  dismissed_at: number | null;
  details: {
    /** The folder a guard's log named. */
    dir: string | null;
    /** How the refused card starts. */
    card: string | null;
    /** The returned card's number, where `target` names a pull request. */
    label: string | null;
    /** The message chain the hop limit ended. */
    hop: { origin: Origin; hop: number } | null;
  };
}

/** `blocked.list`. */
export interface BlockedList {
  events: BlockedEvent[];
  /** Open rows of every kind, also those the filter left out. */
  open_count: number;
}

export interface HelloResult {
  cards?: boolean;
  /** Open rows of the Blocked log. Missing from backends without one. */
  blocked_open_count?: number;
  /** How many closed tabs "Archived sessions" lists; absent from older backends. */
  ended_sessions?: number;
  addons?: import("./addons.ts").Addon[];
  addon_revision?: string;
  metrics_enabled?: boolean;
  panels?: Panel[];
  panel_origin?: string;
  /** Missing from backends without notes. */
  notes?: NoteSummary[];
  account_profiles?: AccountProfile[];
  /** Missing from backends without usage reporting; null if it could not be read. */
  account_usage?: AccountUsage | null;
  ui_protocol?: number;
  paused_deliveries?: SessionId[];
  version: string;
  workspaces: Workspace[];
  channels: Channel[];
  sessions: SessionInfo[];
  /** Missing from daemons without windows: then every channel is a tab of this window. */
  windows?: Win[];
  /** The channel folders every window shares. Missing from backends that leave them in each
   * window's layout. */
  channel_folders?: import("./shared_folders.ts").SharedFolders;
  capabilities?: {
    /** `window.claim` heeds `force`. Missing from older backends. */
    window_takeover?: boolean;
    /** Which agents idle agent resets cover. Missing from older backends: Claude only. */
    auto_reset_kinds?: Agent["kind"][];
  };
  home: string;
  default_shell: string;
  /** The shell used when none is set: the account's login shell, else `$SHELL`. */
  login_shell?: string;
  /** Missing from backends that don't watch for updates. */
  updates?: UpdateStatus;
  /** Missing from backends without shared window preferences. */
  prefs?: WindowPrefs;
  /** Whether the backend has an OpenRouter key (never the key). Missing: no OpenRouter support. */
  openrouter?: { key_present: boolean };
  /** The backend's own pid (missing from older backends): tells a restarted backend apart. */
  pid?: number;
  /** The backend's build: its content id, as `updates.backend` names a waiting one (missing from
   * older backends). */
  build?: string | null;
  /** The terminal host this backend runs on (null or missing: none, or an older backend). */
  terminal_host?: { instance: string; pid: number } | null;
}

export interface PanelCsp {
  resourceDomains?: string[];
  connectDomains?: string[];
  frameDomains?: string[];
  baseUriDomains?: string[];
}

export interface Panel {
  id: number;
  channel_id: ChannelId;
  session_id: SessionId;
  window_id: WindowId | null;
  title: string;
  app: "markdown" | "image" | "chart" | "table" | "pr_decision" | "pr_overview" | "board" | "web_preview" | "custom";
  csp: PanelCsp;
  revision: number;
  /** The revision whose `panel_update` last carried data (absent from older backends). */
  data_revision?: number;
  html_revision: number;
  /** A custom panel opened with `kit: true`: Muster puts the kit in front of its HTML. */
  kit?: boolean;
  /** Opened with `notify_on_close: true`: closing it prompts the idle agent (absent from older backends). */
  notify_on_close?: boolean;
  created_at: number;
  updated_at: number;
  closed: boolean;
}

/** Who last changed a note's text. */
export interface NoteAuthor {
  kind: "human" | "agent";
  name?: string | null;
  session_id?: SessionId | null;
}

/** A plain-text note shared by the human and agents (docs/PROTOCOL.md "Notes"). */
export interface Note {
  id: number;
  title: string;
  body: string;
  /** Counts changes to `body`. */
  rev: number;
  created_at: number;
  updated_at: number;
  updated_by: NoteAuthor;
  /** The window showing its tab; null while closed. */
  window_id: WindowId | null;
  /** Channel whose workspace holds this note. Missing on pre-channel backends. */
  channel_id?: ChannelId | null;
  /** Shown beside this session when it first appears (`note_open`). */
  beside: SessionId | null;
  /** Raised by every change (text, title, window): the newer record wins. */
  version: number;
  /** "Allow triggers": a schedule's note trigger may fire on its changes (the human's switch). */
  triggers?: boolean;
}

/** A note without its text (`hello.notes`, `note.list`). */
export interface NoteSummary extends Omit<Note, "body"> {
  open: boolean;
  bytes: number;
  lines: number;
  /** The first non-blank line, at most 120 characters. */
  preview: string;
}

/** What the UI knows of a note: its summary, and its text once fetched or sent by an event. */
export type NoteInfo = Omit<NoteSummary, "open"> & { body?: string };

export interface PanelResource {
  panel: Panel;
  html: string;
  data: Record<string, unknown>;
}

export type Decision = "approve" | "approve_always" | "deny";

export const NEEDS_HUMAN: ReadonlySet<AgentState> = new Set([
  "needs_approval",
  "asking_question",
  "error",
  "stuck",
]);

export function needsHuman(s: AgentState): boolean {
  return NEEDS_HUMAN.has(s);
}

/** Aggregate priority (lower index wins). */
export const STATE_PRIORITY: AgentState[] = [
  "needs_approval",
  "asking_question",
  "error",
  "stuck",
  "working",
  "starting",
  "idle",
  "exited",
];

export const STATE_LABEL: Record<AgentState, string> = {
  starting: "starting",
  working: "working",
  needs_approval: "needs approval",
  asking_question: "asking",
  idle: "idle",
  error: "error",
  stuck: "stuck",
  exited: "exited",
};

export const KIND_LABEL: Record<SessionKind, string> = {
  claude: "Claude",
  codex: "Codex",
  shell: "Shell",
  antigravity: "Antigravity",
};
