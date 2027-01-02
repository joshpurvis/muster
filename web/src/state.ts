// App state as signals. Server state is replaced/merged from hello + ServerEvents; this window's
// channel layouts and sidebar are owned here and saved with window.set_layout; the viewer's prefs
// and the channel folders are the daemon's, shared by every window.

import { addons, addonRevision, type AddonRegistry } from "./addons.ts";
import { loadedFramePolicy, needsFramePolicyReload } from "./frame_policy.ts";
import { actionItems, applyCard, loadCards } from "./cards.ts";
import { addonTab, isPinnedTab, parseCardTab } from "./layout/tree.ts";
import { batch, computed, effect, signal } from "@preact/signals";
import type {
  AccountProfile,
  AccountUsage,
  AntigravityUsage,
  CodexUsage,
  Agent,
  AgentMessage,
  AgentState,
  Channel,
  ChannelId,
  HelloResult,
  Panel,
  Schedule,
  ScheduleRun,
  ScheduleSettings,
  ServerEvent,
  SessionId,
  SessionInfo,
  TimelineEvent,
  ViewerPrefs,
  Win,
  WindowId,
  WindowPrefs,
  Workspace,
} from "./types.ts";
import { needsHuman } from "./types.ts";
import { rpc, RpcError } from "./rpc.ts";
import { sessionSizeChanged } from "./terms.ts";
import { applyNoteRemoved, applyNotesHello, applyNoteUpsert, notes, notesSupported, restoreDrafts } from "./notes.ts";
import { blocked } from "./blocked.ts";
import { endedRevision, endedSupported } from "./ended.ts";
import { applyQuestion, loadQuestions, refreshForMessage } from "./questions.ts";
import { applyPr, loadPrs } from "./prs.ts";
import { debounce, load, save } from "./util.ts";
import { resetKinds, upsertMessage } from "./agents.ts";
import { newerRun, upsertRun } from "./schedules.ts";
import { ownerOf } from "./sidebar.ts";
import { type Dismissed, releaseOfScript, type RestartWait, restartWait, type UpdateStatus } from "./updates.ts";
import {
  allSessions,
  emptyLayout,
  findPane,
  type LayoutState,
  type PaneNode,
  noteId,
  noteTab,
  panelTab,
  panelId,
  placeOf,
  putAt,
  reconcile,
  removeSession,
} from "./layout/tree.ts";
import {
  changeChannelLayout, followingChannel, layoutKey, loadChannelLayout, reconcileChannels, savedChannel,
  type SidebarState, type TabHome, type WindowLayoutState,
} from "./layout/channels.ts";
import {
  type ChannelFolder, changeFolder, type FolderChange, foldersShown, madeIn, type MadeFolders,
} from "./layout/channelFolders.ts";
import { FolderSync, type SharedFolders } from "./shared_folders.ts";
import { type Prefs, readPrefs, type Viewer, ViewerSync } from "./viewer_prefs.ts";
import {
  confirmAfterFocus,
  confirmAfterUpsert,
  displacedTitle,
  documentTitle,
  lostWindow,
  needsYouOrder,
  newerPrefs,
  pushFront,
  type RenameFields,
  renameOutlived,
  sessionsOfWindow,
  SessionVersions,
  sessionWindowId,
  upsertWindow,
} from "./model.ts";

// ---------------- server state ----------------

export const helloDone = signal(false);
export const meta = signal({ version: "", home: "", default_shell: "", login_shell: "" });
export const workspaces = signal<Workspace[]>([]);
export const accountProfiles = signal<AccountProfile[]>([]);
export const accountProfilesSupported = signal(false);
/** `hello.account_usage`, then `account_usage_changed` (and refreshes while it is on screen). */
export const accountUsage = signal<AccountUsage | null>(null);
/** Codex's plan usage (`codex_usage.get`); null when unknown or the backend can't say. */
export const codexUsage = signal<CodexUsage | null>(null);
/** Antigravity's plan quota (`antigravity_usage.get`); null when unknown or the backend can't say. */
export const antigravityUsage = signal<AntigravityUsage | null>(null);
/** `hello.openrouter`: null when the backend has no OpenRouter support. */
export const openRouter = signal<{ key_present: boolean } | null>(null);
export const channels = signal<Channel[]>([]);
export const sessions = signal<Map<SessionId, SessionInfo>>(new Map());
export const panels = signal<Map<number, Panel>>(new Map());
export const panelOrigin = signal("");
/** The reload banner clears if a later hello returns to the origin this page permits. */
export const panelReloadNeeded = computed(() => needsFramePolicyReload(loadedFramePolicy.panel, panelOrigin.value));
/** Bumped by every hello (connect and reconnect): panels retry a resource that failed to load. */
export const helloEpoch = signal(0);

/** Every window the daemon knows (all clients). */
export const windows = signal<Win[]>([]);
/** The daemon has windows (hello carried `windows`). Without them every session is a tab here. */
export const windowsSupported = signal(false);
/** The window this client claimed (null until claimed, or without window support). */
export const windowId = signal<WindowId | null>(null);
/** Another page took over the window this one showed (`window_taken`). The standby screen shows
 * (components/Displaced.tsx) until the human picks a window: this page never takes one by itself. */
export const displaced = signal<Pick<Win, "id" | "name"> | null>(null);
/** The backend hands over a window another page shows (`window.claim` with `force`). */
export const canTakeOver = signal(false);

export const channelById = computed(() => new Map(channels.value.map((c) => [c.id, c])));
export const workspaceById = computed(() => new Map(workspaces.value.map((w) => [w.id, w])));
export const windowById = computed(() => new Map(windows.value.map((w) => [w.id, w])));

/** Sessions per task (channel), oldest first. */
export const sessionsByChannel = computed(() => {
  const m = new Map<ChannelId, SessionInfo[]>();
  for (const s of sessions.value.values()) {
    let arr = m.get(s.channel_id);
    if (!arr) m.set(s.channel_id, arr = []);
    arr.push(s);
  }
  for (const arr of m.values()) arr.sort((a, b) => a.created_at - b.created_at || a.id - b.id);
  return m;
});

export const myWindow = computed(() =>
  windowId.value !== null ? windowById.value.get(windowId.value) ?? null : null
);

/** The sessions shown as tabs in this window (see `sessionsOfWindow`). */
export const windowSessions = computed((): SessionInfo[] => {
  if (!windowsSupported.value) return sessionsOfWindow(null, sessions.value.values(), channels.value);
  const w = myWindow.value;
  return w ? sessionsOfWindow(w, sessions.value.values(), channels.value) : [];
});

export const windowPanels = computed(() => [...panels.value.values()].filter((p) =>
  !p.closed && channelById.value.has(p.channel_id) && (!windowsSupported.value || p.window_id === windowId.value)
));
// Moving a remote panel here for a card loads its live frame. Its tab only enters a
// layout when explicitly opened. Panels already in a layout keep their existing slot.
const peekOnlyPanels = signal<ReadonlySet<number>>(new Set());
export function setPanelPeekOnly(id: number, only: boolean) {
  if (peekOnlyPanels.peek().has(id) === only) return;
  const next = new Set(peekOnlyPanels.peek());
  if (only) next.add(id);
  else next.delete(id);
  peekOnlyPanels.value = next;
}
const panelTabsHere = computed(() => windowPanels.value.filter((p) => !peekOnlyPanels.value.has(p.id)));
/** Notes whose tab is in this window. A note whose window is gone is closed. */
export const windowNotes = computed(() => [...notes.value.values()].filter((n) =>
  n.window_id !== null && (windowsSupported.value ? n.window_id === windowId.value : true)
));
export const hereIds = computed(() => new Set([
  ...windowSessions.value.map((s) => s.id), ...panelTabsHere.value.map((p) => panelTab(p.id)),
  ...windowNotes.value.map((n) => noteTab(n.id)), ...shownAddons.value.map((a) => addonTab(a.id)),
  ...Object.values(channelLayout.value?.layouts ?? {}).flatMap(l => allSessions(l.root).filter(parseCardTab)),
]));

// ---------------- updates, shared window prefs, shutdown ----------------

/** Waiting updates (`hello.updates`, `updates_changed`); null from backends without them. */
export const updateStatus = signal<UpdateStatus | null>(null);
/** The UI release this page was loaded from (null: embedded or directly served assets). */
export const loadedRelease = releaseOfScript(
  document.querySelector<HTMLScriptElement>('script[type="module"][src]')?.src ?? "",
);
/** Updates this viewer dismissed (per kind, the last one), until a different one arrives. */
export const dismissedUpdates = signal<Dismissed>(load<Dismissed>("dismissedUpdates", {}));
effect(() => save("dismissedUpdates", dismissedUpdates.value));
/** Preferences every window shares (`prefs.get`); null from backends without them. */
export const windowPrefs = signal<WindowPrefs | null>(null);
/** Which agents this backend's idle agent resets cover (older backends: Claude only). */
export const autoResetKinds = signal<Agent["kind"][]>(["claude"]);

// ---------------- cold prompt cache (src/cache.ts) ----------------

/** The clock the cold-cache bar and markers read: ticks every 20 s (they show minutes). */
export const cacheClock = signal(Date.now());
setInterval(() => (cacheClock.value = Date.now()), 20_000);
/** Now, for cold-cache rendering: subscribes to the tick, but never reads a stale time when
 * something else (a session update) re-renders between ticks. */
export function cacheNow(): number {
  return Math.max(cacheClock.value, Date.now());
}
/** Idle periods (`coldKey`) whose bar this viewer dismissed; the next turn's period is new. */
export const coldDismissed = signal<string[]>(
  ((d: unknown) => Array.isArray(d) ? d.filter((k) => typeof k === "string") : [])(load("coldDismissed", [])),
);
effect(() => save("coldDismissed", coldDismissed.value));
/** The backend announced a full shutdown (`daemon_stopping`): this page stops reconnecting. */
export const daemonStopped = signal(false);
/** Why the stopped screen shows: a shutdown, or a restart whose new backend never answered. */
export const stoppedReason = signal<"shutdown" | "restart_failed">("shutdown");
/** The backend announced a restart (`daemon_stopping {reason: "restart"}`): every session ends
 * and a new backend starts by itself; this page keeps reconnecting until a backend that isn't
 * `pid`, on a terminal host that isn't `host`, answers (`restartAnswered`). */
export const daemonRestarting = signal<RestartWait | null>(null);
/** The backend this page last said hello to: its pid and its terminal host's instance (null
 * when the hello didn't say). */
export const lastBackend = signal<RestartWait>({ pid: null, host: null, build: null });
/** A confirmed Restart or Shut down whose request is still out (the restart's checks may take a
 * while): its dialog stays up whatever else asks for the screen, and no shortcut acts, until it is
 * refused or Muster is restarting or stopped. */
export const lifecycleChecking = signal<"restart" | "shutdown" | null>(null);

// ---------------- named agents (docs/UI.md "Agents in the sidebar") ----------------

/** Every named agent, by name. Loaded after each hello (`agent.list`), then kept by events. */
export const agents = signal<Agent[]>([]);
/** The daemon knows agents (false: an older daemon answered "unknown method"). */
export const agentsSupported = signal(true);
/** The agent list arrived at least once (so an agent missing from it was removed). */
export const agentsLoaded = signal(false);
/** The message log, newest first (`agent.messages`, then `agent_message` events). */
export const agentMessages = signal<AgentMessage[]>([]);
/** The agent whose messages the log shows: the open channel's agent (`to <name> ×` clears it
 * until another channel opens). */
export const agentFilter = signal<number | null>(null);

export const agentBySession = computed(() => {
  const m = new Map<SessionId, Agent>();
  for (const a of agents.value) if (a.session_id !== null) m.set(a.session_id, a);
  return m;
});

function sortAgents(list: Agent[]): Agent[] {
  return [...list].sort((a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: "base" }));
}

async function loadAgents() {
  loadSchedules();
  try {
    const [list, log] = await Promise.all([
      rpc.call<Agent[]>("agent.list"),
      rpc.call<{ messages: AgentMessage[] }>("agent.messages", { limit: 100 }),
    ]);
    agentsSupported.value = true;
    agentsLoaded.value = true;
    agents.value = sortAgents(list);
    agentMessages.value = log.messages;
  } catch (e) {
    if (/^unknown method/i.test(e instanceof Error ? e.message : String(e))) agentsSupported.value = false;
  }
}

// ---------------- schedules (docs/UI.md "Agents in the sidebar", docs/PROTOCOL.md "Schedules") ----------------

/** Every schedule (`schedule.list` after each hello, then `schedule_*` events). */
export const schedules = signal<Schedule[]>([]);
/** The backend has schedules (false: an older one answered "unknown method"; all schedule UI hides). */
export const schedulesSupported = signal(false);
/** Pause all, quiet hours, the unattended cap. */
export const scheduleSettings = signal<ScheduleSettings | null>(null);
/** A schedule's history as loaded so far (`schedule.runs`, then `schedule_run` events), newest
 * first. `loading`: a page is on its way; `error`: the last load failed. */
export interface RunHistory {
  runs: ScheduleRun[];
  more: boolean;
  loading: boolean;
  error: string | null;
}
/** History lists, by schedule id. */
export const scheduleRuns = signal<Map<number, RunHistory>>(new Map());
/** Schedules whose history is shown under their row. */
export const scheduleHistoryOpen = signal<ReadonlySet<number>>(new Set());
/** A notice's Open button asked to show this schedule (its agent's card, its runs); `n` makes
 * the same one asked again a change. Handled in components/AgentCard.tsx. */
export const scheduleToOpen = signal<{ id: number; n: number } | null>(null);
/** Bumped when histories are thrown away (each hello): loads started before are ignored. */
let runsEpoch = 0;

function setHistory(id: number, h: RunHistory) {
  scheduleRuns.value = new Map(scheduleRuns.value).set(id, h);
}

/** Load a schedule's newest 20 runs, or (`older`) the 20 below the oldest loaded. Runs already
 * there (from events meanwhile) are kept: pages are merged in, never replace. */
export async function loadScheduleRuns(id: number, older = false) {
  const epoch = runsEpoch;
  const cur = scheduleRuns.value.get(id);
  const before = older ? cur?.runs.at(-1)?.id : undefined;
  setHistory(id, { runs: cur?.runs ?? [], more: cur?.more ?? false, loading: true, error: null });
  try {
    const r = await rpc.call<{ runs: ScheduleRun[]; more: boolean }>("schedule.runs", { id, before, limit: 20 });
    if (epoch !== runsEpoch) return;
    let runs = scheduleRuns.value.get(id)?.runs ?? [];
    for (const x of r.runs) runs = upsertRun(runs, x);
    setHistory(id, { runs, more: r.more, loading: false, error: null });
  } catch (e) {
    if (epoch !== runsEpoch) return;
    const h = scheduleRuns.value.get(id);
    setHistory(id, {
      runs: h?.runs ?? [],
      more: h?.more ?? false,
      loading: false,
      error: e instanceof Error ? e.message : String(e),
    });
  }
}

async function loadSchedules() {
  try {
    const r = await rpc.call<{ schedules: Schedule[]; settings: ScheduleSettings }>("schedule.list");
    batch(() => {
      schedulesSupported.value = true;
      schedules.value = r.schedules;
      scheduleSettings.value = r.settings;
      // Histories loaded before a reconnect may have missed runs: thrown away, and the ones on
      // screen load again now (the rest when they are next shown).
      runsEpoch++;
      scheduleRuns.value = new Map();
    });
    const known = new Set(r.schedules.map((s) => s.id));
    for (const id of scheduleHistoryOpen.value) if (known.has(id)) loadScheduleRuns(id);
  } catch (e) {
    if (/^unknown method/i.test(e instanceof Error ? e.message : String(e))) {
      batch(() => {
        schedulesSupported.value = false;
        schedules.value = [];
        scheduleSettings.value = null;
      });
    }
  }
}

/** Record a schedule from an RPC reply (its schedule_upserted event may lag). */
export function knowSchedule(s: Schedule) {
  schedules.value = upsertBy(schedules.value, s);
}

/** Record a run (an event, or a Run now reply): the schedule's last run and any loaded history. */
export function knowRun(r: ScheduleRun) {
  batch(() => {
    const s = schedules.value.find((x) => x.id === r.schedule_id);
    if (s) {
      const last = newerRun(s.last_run, r);
      if (last !== s.last_run) knowSchedule({ ...s, last_run: last });
    }
    // A history being loaded takes it too (the page merges in when it arrives).
    const h = scheduleRuns.value.get(r.schedule_id);
    if (h) setHistory(r.schedule_id, { ...h, runs: upsertRun(h.runs, r) });
  });
}

function forgetSchedule(id: number) {
  batch(() => {
    schedules.value = schedules.value.filter((s) => s.id !== id);
    if (scheduleRuns.value.has(id)) {
      const m = new Map(scheduleRuns.value);
      m.delete(id);
      scheduleRuns.value = m;
    }
    if (scheduleHistoryOpen.value.has(id)) {
      const open = new Set(scheduleHistoryOpen.value);
      open.delete(id);
      scheduleHistoryOpen.value = open;
    }
  });
}

/** The window a session is a tab in (null: none). Without window support: this one. */
export function windowOfSession(s: SessionInfo): WindowId | null {
  if (!windowsSupported.value) return windowId.value;
  return sessionWindowId(s, channelById.value.get(s.channel_id), windows.value);
}

const liveTaskIds = computed(() => new Set(channels.value.filter((c) => !c.archived).map((c) => c.id)));

/** Sessions needing the human in any window, in Alt+J order. */
export const needsYou = computed(() => needsYouOrder(sessions.value.values(), liveTaskIds.value));

/** How many of those are tabs of this window. */
export const needsYouHere = computed(() => needsYou.value.filter((s) => hereIds.value.has(s.id)).length);

// ---------------- unread ----------------

/** Latest "notable" event per task (what makes its tabs bold/unread). */
export const latestNotable = signal<Map<ChannelId, number>>(new Map());
/** What this window already saw; the debounced server acknowledgement must not flash unread. */
const locallyRead = signal<Map<ChannelId, number>>(new Map());

export function isNotable(e: TimelineEvent): boolean {
  switch (e.kind) {
    case "agent_post":
    case "session_exited":
      return true;
    case "state_change": {
      const to = e.data?.to as AgentState | undefined;
      const from = e.data?.from as AgentState | undefined;
      return !!to && (needsHuman(to) || (to === "idle" && from === "working"));
    }
    case "system":
      return e.data?.level === "warn" || e.data?.level === "error";
    case "prompt":
      // Prompts from agents (MCP) are notable; the human's own are not.
      return !!e.data?.from && !["human", "user", "ui"].includes(String(e.data.from));
    default:
      return false;
  }
}

function noteNotable(e: TimelineEvent) {
  if (e.channel_id === null || !isNotable(e)) return;
  const cur = latestNotable.value.get(e.channel_id) ?? 0;
  if (e.ts > cur) {
    const m = new Map(latestNotable.value);
    m.set(e.channel_id, e.ts);
    latestNotable.value = m;
  }
}

export const unread = computed(() => {
  const out = new Set<ChannelId>();
  for (const c of channels.value) {
    const t = latestNotable.value.get(c.id) ?? 0;
    if (t > Math.max(c.last_read_at, locallyRead.value.get(c.id) ?? 0)) out.add(c.id);
  }
  return out;
});

// ---------------- prefs ----------------

export type { Prefs };
export const prefs = signal<Prefs>(readPrefs(load<Partial<Prefs>>("prefs", {})));
const savePrefs = debounce((p: Prefs) => save("prefs", p), 200);
effect(() => savePrefs(prefs.value));

export function setPref<K extends keyof Prefs>(k: K, v: Prefs[K]) {
  prefs.value = { ...prefs.value, [k]: v };
}

export function pushRecent(key: string) {
  setPref("recent", pushFront(prefs.value.recent, key, 30));
}

export function pushRecentFolder(path: string) {
  setPref("recentFolders", pushFront(prefs.value.recentFolders, path.replace(/\/+$/, "") || "/", 12));
}

// The daemon keeps these for every browser this viewer uses (viewer_prefs.ts); localStorage, above,
// has them for the first paint and for backends that don't.
const viewer = computed((): Viewer => ({
  ...prefs.value, coldDismissed: coldDismissed.value, dismissedUpdates: dismissedUpdates.value,
}));
const viewerSync = new ViewerSync(viewer.peek(), load<unknown>("viewerMirror", false) === true);

function setViewer({ coldDismissed: cold, dismissedUpdates: updates, ...rest }: Viewer) {
  batch(() => {
    if (JSON.stringify(rest) !== JSON.stringify(prefs.peek())) prefs.value = rest;
    if (cold !== coldDismissed.peek()) coldDismissed.value = cold;
    if (updates !== dismissedUpdates.peek()) dismissedUpdates.value = updates;
  });
}

/** Show the daemon's viewer preferences here. */
const showViewer = (server: ViewerPrefs | undefined) => setViewer(viewerSync.heard(server, viewer.peek()));

// Changes the daemon hasn't confirmed, kept in this tab: a reload that cuts them off sends them again.
const UNSENT_KEY = "muster.viewerUnsent";
try {
  const unsent = sessionStorage.getItem(UNSENT_KEY);
  if (unsent) setViewer(viewerSync.restore(JSON.parse(unsent), viewer.peek()));
} catch { /* storage unavailable, or not ours */ }

function keepUnsent() {
  const unsent = viewerSync.changes(viewer.peek());
  try {
    if (unsent) sessionStorage.setItem(UNSENT_KEY, JSON.stringify(unsent.viewer));
    else sessionStorage.removeItem(UNSENT_KEY);
  } catch { /* storage unavailable */ }
}

/** Send the changes the daemon hasn't confirmed, one call at a time: it may handle two at once, in
 * either order. While disconnected they wait for the next hello. */
async function sendChanges() {
  for (;;) {
    const change = rpc.isOpen ? viewerSync.changes(viewer.peek()) : null;
    if (!change) return;
    try {
      const p = await rpc.call<WindowPrefs>("prefs.set", { viewer: change.viewer });
      if (newerPrefs(windowPrefs.peek(), p)) {
        windowPrefs.value = p;
        showViewer(p.viewer);
      }
      setViewer(viewerSync.confirmed(change, viewer.peek()));
    } catch (e) {
      // Lost or timed out: the daemon may not have it, so it goes on waiting.
      if (!(e instanceof RpcError && e.answered)) return;
      viewerSync.refused(change);
      console.warn("Muster didn't save these preferences:", e);
    }
    keepUnsent();
  }
}
let sendingChanges: Promise<void> | null = null;
const saveChanges = () => sendingChanges ??= sendChanges().finally(() => (sendingChanges = null));
const saveChangesSoon = debounce(saveChanges, 400);
effect(() => {
  viewer.value;
  keepUnsent();
  saveChangesSoon();
});

/** Save preference changes still waiting for their debounce (before the page goes away). */
export function savePrefsNow(): Promise<unknown> {
  savePrefs.now();
  return saveChanges();
}

function viewerHello(server: ViewerPrefs | undefined) {
  showViewer(server);
  const seed = viewerSync.seed();
  const settled = () => viewerSync.mirrors && save("viewerMirror", true);
  settled();
  if (seed) {
    rpc.call("prefs.set", { seed_viewer: seed }).then(() => {
      viewerSync.seeded();
      settled();
    }).catch(() => {}); // the next hello tries again
  }
  keepUnsent();
  saveChangesSoon();
}

// ---------------- overlays, toasts, inline UI ----------------

// Overlays (only one modal at a time).
/** The New / Edit schedule dialog. */
export type ScheduleOverlay = { kind: "schedule"; id?: number; agent?: string; draft?: unknown };

export type Overlay =
  /** `account`: the usage account to highlight (a sidebar Usage row was clicked). */
  | { kind: "account_profiles"; account?: string }
  /** Usage over time, every account (the sidebar Usage card's History link). */
  | { kind: "usage_history" }
  | { kind: "jump"; initial: string }
  | { kind: "new_tab"; worktree?: boolean; cwd?: string }
  | { kind: "shortcuts" }
  | { kind: "permissions"; channelId: number }
  | { kind: "rename_window" }
  /** "Notes…": every note, open or closed (docs/UI.md "Notes"). */
  | { kind: "notes" }
  /** "Archived sessions": every closed tab, newest first (docs/UI.md "Archived sessions"). */
  | { kind: "ended_sessions" }
  /** "Blocked log": what guards, card-writer and Muster's limits stopped (docs/UI.md "Blocked log"). */
  | { kind: "blocked" }
  /** "Shell for new terminals…": the shell new shell tabs run. */
  | { kind: "shell" }
  /** "Codex model for new tabs…": the `--model` new Codex tabs start with. */
  | { kind: "codex_model" }
  /** "Cache warning…": the cold prompt cache bar and each provider's cache lifetime. */
  | { kind: "cache_settings" }
  /** "Idle agent resets…": Muster starting large idle agents in a new conversation. */
  | { kind: "auto_reset" }
  | { kind: "addons" }
  /** "Shut down Muster…": stop the backend and terminal host, ending every session. */
  | { kind: "shutdown" }
  /** "Restart Muster…": the same, then start them again (a terminal host update). */
  | { kind: "restart" }
  /** New agent (no `name`) or Edit agent, on its Settings or Memory tab. */
  | { kind: "agent"; name?: string; tab?: "settings" | "memory"; template?: string; focus?: "profile" }
  | { kind: "agent_message"; id: number }
  /** Session communication: sharing rules between workspaces (the Channels header's ⋯). */
  | { kind: "communication" }
  /** New schedule (no `id`; `agent` preselects one) or Edit schedule. `draft`: the fields as
   * typed before Scheduling settings opened over it (the dialog's own shape). */
  | ScheduleOverlay
  /** Scheduling settings: pause all, quiet hours, the unattended cap, watched folders. `back`:
   * opened from the schedule dialog, which it returns to (with its draft) when it closes. */
  | { kind: "schedule_settings"; back?: ScheduleOverlay }
  | {
    kind: "confirm";
    /** A new value draws a new dialog (its focus starts again: Cancel for a danger one). */
    key?: string;
    title: string;
    /** One paragraph, or several. */
    body: string | string[];
    confirmLabel: string;
    danger?: boolean;
    run: () => void;
    /** A second, non-destructive action shown before the confirm button. */
    secondary?: { label: string; run: () => void };
  }
  | null;
export const overlay = signal<Overlay>(null);

export interface Toast {
  id: number;
  level: "info" | "warn" | "error" | "success";
  text: string;
  /** A toast that is updated or dismissed as its subject changes (one per key). */
  key?: string;
  /** A button after the text (clicking it also dismisses the toast). */
  action?: { label: string; run: () => void };
}
export const toasts = signal<Toast[]>([]);
let toastSeq = 0;
export function toast(level: Toast["level"], text: string, ms?: number, key?: string, action?: Toast["action"]) {
  if (key && toasts.value.some((t) => t.key === key)) {
    toasts.value = toasts.value.map((t) => t.key === key ? { ...t, level, text } : t);
    return;
  }
  const id = ++toastSeq;
  // Collapse exact duplicates that arrive in a burst.
  if (toasts.value.some((t) => t.text === text && t.level === level)) return;
  toasts.value = [...toasts.value, { id, level, text, key, action }].slice(-5);
  setTimeout(() => dismissToast(id), ms ?? (level === "error" ? 8000 : 4000));
}
export function dismissToast(id: number) {
  toasts.value = toasts.value.filter((t) => t.id !== id);
}
export function dismissToastKey(key: string) {
  toasts.value = toasts.value.filter((t) => t.key !== key);
}

/** A tab (session) whose close awaits the inline "Close? ⏎ / Esc". */
export const confirmClose = signal<SessionId | null>(null);

/** States in which closing asks first. */
export const BUSY_STATES = new Set<AgentState>(["working", "starting", "needs_approval", "asking_question"]);

/** Alt has been held on its own for a moment (the focused strip shows its Alt+1..9 numbers). */
export const altHeld = signal(false);

/** The inline rename in tab `sid`: its session name when editing started. `channel` is retained
 * only to cancel if the channel disappears. `from`: where it was opened
 * (its tab, or its terminal), where the keyboard goes back to when it closes. */
export const renaming = signal<
  { sid: SessionId; channel: ChannelId | null; fields: RenameFields; from: "tab" | "terminal" } | null
>(null);

// ---------------- the window's layout (groups) ----------------

/** Every channel's layout in this window. Only the active one is rendered. */
export const channelLayout = signal<WindowLayoutState | null>(null);
export const activeChannelId = computed(() => channelLayout.value?.active ?? null);

/** The open channel's agent (none for a task channel): the message log follows it. */
const openChannelAgent = computed(() => {
  const id = activeChannelId.value;
  return id === null ? null : ownerOf(agents.value).get(id)?.id ?? null;
});
effect(() => {
  agentFilter.value = openChannelAgent.value;
});
export const drawerFocused = signal(false);
export const activeDrawer = computed(() => channelLayout.value?.drawers?.[activeChannelId.value ?? -1] ?? null);
export const activeChannel = computed(() => channelById.value.get(activeChannelId.value ?? -1) ?? null);
export const shownAddons = computed(() => channelLayout.value && activeChannelId.value !== null
  ? addons.value.filter((a) => !channelLayout.value?.pinned?.[`addon:${a.id}`]?.hidden) : []);
const vacantLayout = emptyLayout();
/** Existing tile controls operate on the selected channel. */
export const layout = computed<LayoutState | null>(() => {
  const s = channelLayout.value;
  return s ? (s.active === null ? vacantLayout : s.layouts[s.active] ?? vacantLayout) : null;
});
/** The window `layout` belongs to (undefined: none built yet; null: no window support). */
let layoutOwner: WindowId | null | undefined = undefined;

/** The group shown fullscreen: its visible tab fills the whole window, with no tab strips, agents
 * panel or status line. Per window and in memory only (a reload ends it), apart from the saved
 * layout, which it never changes. Ends when focus leaves that group or the group goes. */
export const fullscreen = signal<string | null>(null);

/** The group the window shows alone: the fullscreen one, else the zoomed one. */
export const shownAlone = computed((): string | null => {
  const l = layout.value;
  if (!l) return null;
  const f = fullscreen.value;
  return f && findPane(l.root, f) ? f : l.zoom;
});

effect(() => {
  const f = fullscreen.value;
  const l = layout.value;
  if (f !== null && (!l || l.focus !== f || !findPane(l.root, f))) fullscreen.value = null;
});

export const sidebarHidden = computed(() => !!channelLayout.value?.sidebar.hidden);
export const channelsPanelOpen = computed(() => !!channelLayout.value?.sidebar.channels);

export function updateSidebar(change: Partial<SidebarState>) {
  const s = channelLayout.peek();
  if (s) channelLayout.value = { ...s, sidebar: { ...s.sidebar, ...change } };
}

/** The folders every window shares; null from backends that leave them in each window's layout. */
const sharedFolders = signal<ChannelFolder[] | null>(null);
const folderSync = new FolderSync(
  {
    save: ({ folders, revision }) => rpc.call<SharedFolders>("channel.set_folders", { folders, revision }),
    load: () => rpc.isOpen ? rpc.call<SharedFolders>("channel.folders") : Promise.reject(new Error("Disconnected")),
  },
  (folders) => (sharedFolders.value = folders),
  (e) => toast("error", `Couldn't save the channel folders: ${e instanceof Error ? e.message : e}`),
  folderGone,
);
/** Say why a channel didn't move: another window removed the folder it was to go into. */
export function folderGone() {
  toast("warn", "That folder was removed in another window, so the channel stays where it was.");
}
/** The connection closed (rpc.ts `onClosed`). */
export const connectionClosed = () => folderSync.disconnected();
export const channelFolders = computed(() => sharedFolders.value ?? channelLayout.value?.sidebar.folders ?? []);
/** Folders made on this page: they show in the window they were made in while empty, even with no
 * channel in it. */
export const foldersMade = signal<MadeFolders>({ window: null, ids: new Set() });

export function changeFolders(change: FolderChange) {
  if (sharedFolders.peek()) return folderSync.change(change);
  const folders = change(channelFolders.peek());
  if (folders) updateSidebar({ folders });
  else folderGone();
}

/** Channels whose default window is here, or with a tab here (including panels and notes). */
export const windowChannels = computed(() => {
  const ids = new Set([
    ...windowSessions.value.map((s) => s.channel_id),
    ...panelTabsHere.value.map((p) => p.channel_id),
    ...windowNotes.value.flatMap((n) => n.channel_id == null ? [] : [n.channel_id]),
  ]);
  return channels.value.filter((c) => !c.archived &&
    (!windowsSupported.value || c.window_id === windowId.value || ids.has(c.id)))
    .sort((a, b) => a.sort_order - b.sort_order || a.id - b.id);
});

/** The folders the sidebar shows in this window. */
export const windowFolders = computed(() => sharedFolders.value
  ? foldersShown(sharedFolders.value, new Set(windowChannels.value.map((c) => c.id)), new Set(channelById.value.keys()),
    madeIn(foldersMade.value, windowId.value))
  : channelFolders.value);

export function tabChannel(tab: number): number | null {
  if (isPinnedTab(tab)) return activeChannelId.value;
  const sid = sessions.peek().get(tab)?.channel_id;
  const pid = panelId(tab);
  const nid = noteId(tab);
  const n = nid === null ? null : notes.peek().get(nid);
  const direct = sid ?? (pid === null ? null : panels.peek().get(pid)?.channel_id) ?? n?.channel_id;
  if (direct != null && channelById.peek().has(direct)) return direct;
  const s = channelLayout.peek();
  return s ? savedChannel(s, tab) : null;
}

/** Jump, Needs you and schedule links must also reach rows in closed folders. */
export function revealChannelRow(id: number) {
  const folder = channelFolders.peek().find((f) => f.collapsed && f.members.includes(id));
  if (folder) changeFolders(changeFolder(folder.id, { collapsed: false }));
}

export function selectChannel(id: number) {
  revealChannelRow(id);
  const s = channelLayout.peek();
  if (!s || (id !== 0 && !windowChannels.peek().some((c) => c.id === id))) return;
  batch(() => {
    fullscreen.value = null;
    drawerFocused.value = false;
    renaming.value = null;
    confirmClose.value = null;
    channelLayout.value = {
      ...s, active: id, layouts: { ...s.layouts, [id]: s.layouts[id] ?? emptyLayout() },
    };
  });
}

/** All tabs still belong to the window; only these participate in its visible split tree. */
export const visibleIds = computed(() => new Set(layout.value ? allSessions(layout.value.root) : []));

export const focusedGroup = computed((): PaneNode | null => {
  const l = layout.value;
  return l ? findPane(l.root, l.focus) : null;
});

/** The focused group's visible tab. */
export const focusedSession = computed((): SessionInfo | null => {
  const d = activeDrawer.value;
  if (drawerFocused.value && d?.open && d.session !== null) return sessions.value.get(d.session) ?? null;
  const p = focusedGroup.value;
  if (!p || p.active === null || !hereIds.value.has(p.active)) return null;
  return sessions.value.get(p.active) ?? null;
});

/** The focused tab's task. */
export const focusedTask = computed((): Channel | null => {
  const s = focusedSession.value;
  const tab = focusedGroup.value?.active;
  const id = tab == null ? null : panelId(tab);
  const p = id === null ? null : panels.value.get(id);
  return channelById.value.get(s?.channel_id ?? p?.channel_id ?? activeChannelId.value ?? -1) ?? null;
});

export const focusedTabId = computed(() => focusedGroup.value?.active ?? null);

/** The focused tab's session id: changes only when focus moves, not when its metadata does. */
export const focusedSessionId = computed(() => focusedSession.value?.id ?? null);

// A pending "Close?" never survives a focus change.
let confirmFocus: SessionId | null = null;
effect(() => {
  const id = focusedSessionId.value;
  confirmClose.value = confirmAfterFocus(confirmClose.peek(), confirmFocus, id);
  confirmFocus = id;
});

// Sessions we create are placed by the call that creates them (a tab of a given group, or a new
// split). While such a call is in flight, sessions that newly show up in this window are held out
// of the layout, so they don't first land in the focused group, attach there and size the PTY
// for the wrong group. Once no call is pending, anything still held joins the focused group.
let holds = 0;
const held = signal<ReadonlySet<SessionId>>(new Set());

export function holdNewSessions() {
  holds++;
}

/** Release one hold. */
export function releaseNewSessions() {
  holds = Math.max(0, holds - 1);
  if (holds === 0 && held.peek().size) held.value = new Set();
}

// Tabs a Muster link click is bringing into this window, by the tab the click was in: each arrives
// in that tab's group (layout/channels.ts `into`), not in a new split beside it. Set before the
// call that brings it and cleared once the call is done.
const linkOrigins = signal<ReadonlyMap<number, number>>(new Map());

/** While `bring` runs, tab `tab` arriving in this window joins tab `origin`'s group. */
export async function arriveFromLink(tab: number, origin: number, bring: () => Promise<void>) {
  linkOrigins.value = new Map(linkOrigins.peek()).set(tab, origin);
  try {
    await bring();
  } finally {
    const m = new Map(linkOrigins.peek());
    m.delete(tab);
    linkOrigins.value = m;
  }
}

/** The tab a link click in which is bringing tab `tab` here, if any. */
export function linkOrigin(tab: number): number | undefined {
  return linkOrigins.peek().get(tab);
}

const liveTabs = computed((): TabHome[] => {
  const valid = (id: number | null | undefined) => id != null && channelById.value.has(id) ? id : null;
  const notes = windowNotes.value.map((n) => ({ id: noteTab(n.id),
    channel: n.channel_id != null ? valid(n.channel_id) ?? 0 : null, beside: n.beside }));
  // Notes without a channel may also land in the unfiled tabs (reconcileChannels).
  const unfiled = notes.some((t) => t.channel === 0 || t.channel === null);
  const shown = followingChannel(activeChannelId.value, (id) => channelById.value.has(id), unfiled);
  return [
    ...windowSessions.value.map((s) => ({ id: s.id, channel: s.channel_id })),
    ...panelTabsHere.value.map((p) => ({ id: panelTab(p.id), channel: p.channel_id, beside: p.session_id })),
    ...notes,
    // In whichever channel is shown, the unfiled note tabs included (never one archived meanwhile:
    // then the channel that takes its place), arriving at that channel's own place, else where the
    // human last put it.
    ...shownAddons.value.map((a) => ({ id: addonTab(a.id), channel: shown, pinned: `addon:${a.id}` })),
  ].filter((t) => !held.value.has(t.id))
    .map((t) => linkOrigins.value.has(t.id) ? { ...t, into: linkOrigins.value.get(t.id) } : t);
});

/** The session ids of the layout in on-screen order (groups, then their strips). */
export const layoutOrder = computed(() => (layout.value ? allSessions(layout.value.root) : []));

// A rename ends when its tab leaves this window or its session or task is gone: reopening it when
// the tab comes back would show (and could commit) the names from before.
effect(() => {
  const r = renaming.value;
  if (r && renameOutlived(r, layoutOrder.value, sessions.value, channelById.value)) renaming.value = null;
});

/**
 * Change the layout. `fn` gets the current one; the result is reconciled with this window's
 * sessions. `place` names sessions the change puts on screen: they stop being held first.
 */
export function updateLayout(
  fn: (l: LayoutState) => LayoutState,
  place: SessionId[] = [],
  channel: number | null = activeChannelId.peek(),
) {
  const cur = channelLayout.peek();
  if (!cur || channel === null) return;
  batch(() => {
    if (place.some((id) => held.peek().has(id))) {
      const h = new Set(held.peek());
      for (const id of place) h.delete(id);
      held.value = h;
    }
    const next = reconcileChannels(changeChannelLayout(cur, channel, fn),
      windowChannels.peek().map((c) => c.id), liveTabs.peek());
    if (JSON.stringify(next) !== JSON.stringify(cur)) channelLayout.value = next;
  });
}

/**
 * Load the window envelope, or migrate its legacy split tree into separate channel layouts.
 */
effect(() => {
  if (!helloDone.value) return;
  const supported = windowsSupported.value;
  const id = windowId.value;
  if (supported && id === null) return;
  const owner = supported ? id : null;
  if (layoutOwner !== owner) loadLayout(owner);
});

function loadLayout(owner: WindowId | null) {
  const w = owner === null ? null : myWindow.peek();
  const tabs = liveTabs.peek();
  const addonKeep = addons.peek().map((a) => ({ id: addonTab(a.id), channel: null, pinned: `addon:${a.id}`, kept: true }));
  const stored = loadChannelLayout(w?.layout, windowChannels.peek().map((c) => c.id), [...tabs, ...addonKeep]);
  layoutOwner = owner;
  lastSaved = w?.layout ? JSON.stringify(w.layout) : "";
  daemonLayouts = new Set([layoutKey(w?.layout)]);
  clearTimeout(saveTimer);
  channelLayout.value = stored;
}

// Reconcile every channel, including background channels: arrivals join their own workspace.
effect(() => {
  const tabs = liveTabs.value;
  const ids = windowChannels.value.map((c) => c.id);
  const cur = channelLayout.peek();
  if (!cur) return;
  const next = reconcileChannels(cur, ids, tabs);
  if (JSON.stringify(next) !== JSON.stringify(cur)) channelLayout.value = next;
});

// Save the layout (debounced). The daemon doesn't echo it back; daemons without
// `window.set_layout` just don't keep it (a reload builds one group).
let saveTimer = 0;
let lastSaved = "";
let setLayoutMissing = false;
/** The `window.set_layout` call still on its way, if any (`lastSaved` is set when it starts). */
let saving: Promise<unknown> | null = null;
/** The layouts the daemon can have for this window if only this page saved any: the one it loaded
 * or last saved, and those sent since without an answer (`layoutKey`). */
let daemonLayouts = new Set<string>();

function saveLayout(id: WindowId): Promise<unknown> {
  const cur = channelLayout.peek();
  if (!cur || windowId.peek() !== id || layoutOwner !== id) return saving ?? Promise.resolve();
  // Never queued for a later connection: another page may have this window by then. This page
  // saves it once it has claimed the window again (`windowReclaimed`).
  if (!rpc.isOpen) return Promise.resolve();
  const json = JSON.stringify(cur);
  // Already sent: done once that call is.
  if (json === lastSaved) return saving ?? Promise.resolve();
  lastSaved = json;
  const key = layoutKey(cur);
  daemonLayouts.add(key);
  const p: Promise<unknown> = rpc.call("window.set_layout", { id, layout: cur }).then(() => {
    if (lastSaved === json) daemonLayouts = new Set([key]);
  }).catch((e) => {
    lastSaved = "";
    if (/^unknown method/i.test(e instanceof Error ? e.message : String(e))) setLayoutMissing = true;
  }).finally(() => {
    if (saving === p) saving = null;
  });
  saving = p;
  return p;
}

effect(() => {
  const l = channelLayout.value;
  const id = windowId.value;
  if (!l || id === null || !windowsSupported.value || setLayoutMissing || layoutOwner !== id) return;
  clearTimeout(saveTimer);
  saveTimer = setTimeout(() => saveLayout(id), 400);
});

/** Save a layout change still waiting for its debounce (before the page goes away). */
export function saveLayoutNow(): Promise<unknown> {
  const id = windowId.peek();
  clearTimeout(saveTimer);
  if (id === null || !windowsSupported.peek() || setLayoutMissing) return saving ?? Promise.resolve();
  return saveLayout(id);
}

/** This page claimed the window it was showing again, after a reconnect. */
export function windowReclaimed(w: Win) {
  if (layoutOwner !== w.id) return;
  // Another page had it in between and changed the layout: that one counts, not this page's.
  if (daemonLayouts.has(layoutKey(w.layout))) void saveLayoutNow();
  else loadLayout(w.id);
}

/** This page is without a window from now on, and stops saving its layout: another page has it. Claiming one
 * again loads that window's layout as the daemon has it then. */
export function leaveWindow() {
  clearTimeout(saveTimer);
  layoutOwner = undefined;
  batch(() => {
    windowId.value = null;
    channelLayout.value = null;
    closeWindowUi();
  });
}

/** Close what belongs to the window shown so far, before this page shows another. */
export function closeWindowUi() {
  batch(() => {
    overlay.value = null;
    fullscreen.value = null;
    renaming.value = null;
    confirmClose.value = null;
    drawerFocused.value = false;
  });
}

// Persist migrated notes' inferred homes. The saved layout already protects their placement if
// a reload interrupts this backfill. Version checks prevent it from undoing a concurrent move.
const noteHomeAttempts = new Map<number, string>();
effect(() => {
  const s = channelLayout.value;
  const epoch = helloEpoch.value;
  if (!s) return;
  for (const n of windowNotes.value) {
    if (n.channel_id != null) continue;
    const home = savedChannel(s, noteTab(n.id));
    if (home === null || home === 0 || !channelById.value.has(home)) continue;
    const attempt = `${epoch}:${n.version}:${home}`;
    if (noteHomeAttempts.get(n.id) === attempt) continue;
    noteHomeAttempts.set(n.id, attempt);
    rpc.call<import("./types.ts").Note>("note.set_channel", { id: n.id, channel_id: home, version: n.version })
      .then(applyNoteUpsert).catch((e) => {
        if (!/changed/.test(String(e))) toast("error", `Couldn't save the channel for ${n.title}: ${String(e)}`);
      });
  }
});

// ---------------- server event handling ----------------

function upsertBy<T extends { id: number }>(arr: T[], item: T): T[] {
  const i = arr.findIndex((x) => x.id === item.id);
  if (i < 0) return [...arr, item];
  const out = [...arr];
  out[i] = item;
  return out;
}

/** Record a channel from an RPC reply (its channel_upserted event may lag). */
export function knowChannel(c: Channel) {
  channels.value = upsertBy(channels.value, c);
}

/** Record a window from an RPC reply. */
export function knowWindow(w: Win) {
  windows.value = upsertWindow(windows.value, w);
}

export const removedSessionListeners: ((id: SessionId) => void)[] = [];
/** Called when the window this client holds disappeared (it must claim again). */
export const windowLostListeners: (() => void)[] = [];
/** Called when another page took over window `id` from this one. */
export const windowTakenListeners: ((id: WindowId) => void)[] = [];

/** While a placement is pending, hold the sessions that appeared in this window since `before`. */
function holdArrivals(before: ReadonlySet<SessionId>) {
  if (holds === 0) return;
  const now = hereIds.peek();
  const h = new Set(held.peek());
  let changed = false;
  for (const id of now) {
    if (!before.has(id) && !h.has(id)) {
      h.add(id);
      changed = true;
    }
  }
  if (changed) held.value = h;
}

/** Apply a change; sessions it brings into this window are held if a placement is pending. */
function withHolds(fn: () => void) {
  batch(() => {
    const before = hereIds.peek();
    fn();
    holdArrivals(before);
  });
}

export function applyHello(h: HelloResult) {
  addonLoad++;
  batch(() => {
    const before = hereIds.peek();
    meta.value = {
      version: h.version,
      home: h.home,
      default_shell: h.default_shell,
      login_shell: h.login_shell ?? h.default_shell,
    };
    updateStatus.value = h.updates ?? null;
    lastBackend.value = { pid: h.pid ?? null, host: h.terminal_host?.instance ?? null, build: h.build ?? null };
    windowPrefs.value = h.prefs ?? null;
    viewerHello(h.prefs?.viewer);
    workspaces.value = [...h.workspaces].sort((a, b) => a.created_at - b.created_at || a.id - b.id);
    accountProfiles.value = h.account_profiles ?? [];
    accountProfilesSupported.value = Array.isArray(h.account_profiles);
    accountUsage.value = h.account_usage ?? null;
    openRouter.value = h.openrouter ?? null;
    channels.value = h.channels.filter((c) => !c.archived);
    windowsSupported.value = Array.isArray(h.windows);
    windows.value = [...(h.windows ?? [])].sort((a, b) => a.id - b.id);
    canTakeOver.value = !!h.capabilities?.window_takeover;
    autoResetKinds.value = resetKinds(h.capabilities);
    if (h.channel_folders) folderSync.heard(h.channel_folders);
    else sharedFolders.value = null;
    const prev = sessions.value;
    versions.bumpAll();
    sessions.value = new Map(h.sessions.map((s) => [s.id, s]));
    panels.value = new Map((h.panels ?? []).filter((p) => !p.closed).map((p) => [p.id, p]));
    panelOrigin.value = h.panel_origin ?? "";
    addons.value = h.addons ?? [];
    addonRevision.value = h.addon_revision ?? "";
    applyNotesHello(h.notes);
    blocked.hello(h.blocked_open_count, rpc.connection);
    endedSupported.value = typeof h.ended_sessions === "number";
    // Tabs may have closed while disconnected: an open list reloads.
    endedRevision.value++;
    helloEpoch.value++;
    for (const id of prev.keys()) {
      if (!sessions.value.has(id)) { for (const f of removedSessionListeners) f(id); }
    }
    if (helloDone.peek()) holdArrivals(before);
    helloDone.value = true;
  });
  loadAgents();
  loadQuestions();
  loadPrs();
  if (h.cards) loadCards();
  // Seed unread state with a little history per task.
  for (const c of h.channels) {
    if (c.archived) continue;
    rpc.call<TimelineEvent[]>("channel.timeline", { id: c.id, limit: 30 }).then((evs) => {
      for (const e of evs) noteNotable(e);
    }).catch(() => {});
  }
}

// A move can be a card borrowing the panel. Only its source knows the current (possibly
// unsaved) split. Keep it until the panel comes back, closes, or moves on to a third window.
const departedPanels = new Map<number, { window: number; layout: LayoutState }>();

/** A deliberate tab move uses normal arrival placement. A temporary move preserves its slot. */
export async function movePanel(id: number, to: number, forPeek = false) {
  const from = panels.peek().get(id)?.window_id;
  if (!forPeek) departedPanels.delete(id);
  await rpc.call("panel.move", { id, window_id: to });
  const latest = panels.peek().get(id);
  if (latest && latest.window_id === from) knowPanel({ ...latest, window_id: to });
  if (!forPeek) departedPanels.delete(id);
}

/** Record a panel change from an event or an RPC reply. */
export function knowPanel(p: Panel) {
  const next = new Map(panels.value);
  const previous = next.get(p.id);
  const here = windowId.peek();
  const tab = panelTab(p.id);
  const home = departedPanels.get(p.id);
  const layout = channelLayout.peek()?.layouts[p.channel_id];
  const moved = previous && previous.window_id !== p.window_id;
  if (p.closed || moved) departedPanels.delete(p.id);
  if (!p.closed && moved && here !== null && previous.window_id === here && layout && placeOf(layout, tab)) {
    departedPanels.set(p.id, { window: here, layout });
  }
  if (p.closed) next.delete(p.id);
  else next.set(p.id, p);
  batch(() => {
    panels.value = next;
    if (p.closed || p.window_id !== here) setPanelPeekOnly(p.id, false);
    if (!p.closed && moved && home?.window === here && p.window_id === here &&
        !peekOnlyPanels.peek().has(p.id) && linkOrigin(tab) === undefined) {
      updateLayout((current) => {
        if (!layout || JSON.stringify(current) === JSON.stringify(removeSession(home.layout, tab))) return home.layout;
        // The source changed while the panel was away. Reinsert just its tab.
        return putAt(reconcile(current, [...allSessions(current.root), tab]), tab, placeOf(home.layout, tab)!);
      }, [], p.channel_id);
    }
  });
}

let addonLoad = 0;
export function applyEvent(ev: ServerEvent) {
  switch (ev.event) {
    case "addons_changed": {
      const load = ++addonLoad;
      rpc.call<AddonRegistry>("addon.list").then((registry) => {
        if (load !== addonLoad) return;
        batch(() => { addons.value = registry.addons; addonRevision.value = registry.revision; });
      }).catch(() => {});
      break;
    }
    case "panel_upserted":
      knowPanel(ev.data);
      break;
    case "panel_removed": {
      departedPanels.delete(ev.data.id);
      const next = new Map(panels.value);
      next.delete(ev.data.id);
      panels.value = next;
      setPanelPeekOnly(ev.data.id, false);
      break;
    }
    case "note_upserted":
      withHolds(() => applyNoteUpsert(ev.data));
      break;
    case "note_removed":
      applyNoteRemoved(ev.data.id);
      break;
    case "account_profiles_changed":
      accountProfiles.value = ev.data;
      break;
    case "account_usage_changed":
      accountUsage.value = ev.data;
      break;
    case "workspace_upserted":
      workspaces.value = upsertBy(workspaces.value, ev.data);
      break;
    case "workspace_removed":
      workspaces.value = workspaces.value.filter((w) => w.id !== ev.data.id);
      break;
    case "channel_upserted": {
      // A renamed or archived channel: the closed tabs' tags in an open "Archived sessions" follow.
      const was = channels.peek().find((c) => c.id === ev.data.id);
      if (ev.data.archived || (was && was.name !== ev.data.name)) endedRevision.value++;
      if (ev.data.archived) {
        removeChannel(ev.data.id);
        break;
      }
      withHolds(() => (channels.value = upsertBy(channels.value, ev.data)));
      break;
    }
    case "channel_removed":
      endedRevision.value++;
      removeChannel(ev.data.id);
      break;
    case "window_upserted": {
      // Our own layout is ours: the daemon stores what we send and never echoes it.
      withHolds(() => (windows.value = upsertWindow(windows.value, ev.data)));
      if (lostWindow(ev, windowId.value)) { for (const f of windowLostListeners) f(); }
      break;
    }
    case "window_removed":
      windows.value = windows.value.filter((w) => w.id !== ev.data.id);
      if (lostWindow(ev, windowId.value)) { for (const f of windowLostListeners) f(); }
      break;
    case "window_taken":
      for (const f of windowTakenListeners) f(ev.data.id);
      break;
    case "channel_folders_changed":
      folderSync.heard(ev.data);
      break;
    case "session_upserted": {
      versions.bump(ev.data.id);
      upsertSession(ev.data);
      sessionSizeChanged(ev.data);
      confirmClose.value = confirmAfterUpsert(confirmClose.peek(), ev.data, BUSY_STATES);
      break;
    }
    case "session_removed": {
      versions.bump(ev.data.id);
      // A closed tab joins "Archived sessions": an open list reloads.
      endedRevision.value++;
      if (!sessions.value.has(ev.data.id)) break;
      const m = new Map(sessions.value);
      m.delete(ev.data.id);
      batch(() => {
        sessions.value = m;
        if (held.peek().has(ev.data.id)) {
          const h = new Set(held.peek());
          h.delete(ev.data.id);
          held.value = h;
        }
        if (confirmClose.value === ev.data.id) confirmClose.value = null;
      });
      for (const f of removedSessionListeners) f(ev.data.id);
      break;
    }
    case "event": {
      const e = ev.data;
      batch(() => {
        noteNotable(e);
        if (e.channel_id !== null) maybeMarkRead(e.channel_id);
      });
      break;
    }
    case "notice": {
      const level = ev.data.level === "error" ? "error" : ev.data.level === "warn" ? "warn" : "info";
      const id = ev.data.schedule;
      // About a schedule (failed twice, expired): an Open button, and long enough to reach it.
      if (typeof id === "number") {
        toast(level, ev.data.text, 15000, undefined, {
          label: "Open",
          run: () => (scheduleToOpen.value = { id, n: (scheduleToOpen.peek()?.n ?? 0) + 1 }),
        });
      } else toast(level, ev.data.text);
      break;
    }
    case "agent_upserted":
      agents.value = sortAgents([...agents.value.filter((a) => a.id !== ev.data.id), ev.data]);
      break;
    case "agent_removed":
      agents.value = agents.value.filter((a) => a.id !== ev.data.id);
      if (agentFilter.value === ev.data.id) agentFilter.value = null;
      // Removing an agent removes its schedules (their events may come later, or not at all).
      for (const s of schedules.value) if (s.agent_id === ev.data.id) forgetSchedule(s.id);
      break;
    case "agent_message":
      agentMessages.value = upsertMessage(agentMessages.value, ev.data);
      // It may carry an answer from the Questions tab that its agent has now read.
      refreshForMessage(ev.data.id);
      break;
    case "question_upserted":
      applyQuestion(ev.data);
      break;
    case "card_upserted":
      applyCard(ev.data);
      break;
    case "pr_upserted":
      applyPr(ev.data);
      break;
    case "blocked_changed":
      blocked.changed(ev.data.open_count, rpc.connection);
      break;
    case "schedule_upserted": {
      // An upsert carries the schedule's own last run; one recorded since (by `schedule_run`) stays.
      const cur = schedules.value.find((s) => s.id === ev.data.id);
      const last = cur?.last_run && ev.data.last_run ? newerRun(cur.last_run, ev.data.last_run) : ev.data.last_run ?? cur?.last_run ?? null;
      knowSchedule({ ...ev.data, last_run: last });
      break;
    }
    case "schedule_removed":
      forgetSchedule(ev.data.id);
      break;
    case "schedule_run":
      knowRun(ev.data);
      break;
    case "schedule_settings":
      scheduleSettings.value = ev.data;
      break;
    case "updates_changed":
      updateStatus.value = ev.data;
      break;
    case "prefs_changed":
      if (newerPrefs(windowPrefs.value, ev.data)) {
        windowPrefs.value = ev.data;
        showViewer(ev.data.viewer);
      }
      break;
    case "daemon_stopping":
      // A restart keeps the connection retrying; anything else (a shutdown) stops it.
      if (ev.data.reason === "restart") daemonRestarting.value = restartWait(lastBackend.peek(), updateStatus.peek());
      else daemonStopped.value = true;
      break;
  }
}

/** Record an agent from an RPC reply (its agent_upserted event may lag). */
export function knowAgent(a: Agent) {
  agents.value = sortAgents([...agents.value.filter((x) => x.id !== a.id), a]);
}

const versions = new SessionVersions();

/** Note before an RPC whose reply carries a session; pass the mark to `knowSession`. */
export function sessionMark(): number {
  return versions.mark();
}

/**
 * Record a session (from an event). One that newly shows up in this window (spawned, or
 * moved here from another window) is held while a placement is pending, else it joins the
 * focused group; one that left (moved to another window) leaves the layout.
 */
export function upsertSession(s: SessionInfo) {
  const m = new Map(sessions.value);
  m.set(s.id, s);
  withHolds(() => (sessions.value = m));
}

/**
 * Record a session from an RPC reply of a call that started at `mark` (`sessionMark()`). Ignored
 * when an event about it arrived since: that event is newer (a later move, or its removal).
 */
export function knowSession(s: SessionInfo, mark: number) {
  if (versions.fresh(s.id, mark)) upsertSession(s);
}

/**
 * The first session of task `ch` (a new task's comes as an event, maybe after the reply).
 * Null when none arrives within `ms`.
 */
export function firstSessionOf(ch: ChannelId, ms: number): Promise<SessionInfo | null> {
  const known = sessionsByChannel.peek().get(ch)?.[0];
  if (known) return Promise.resolve(known);
  return new Promise((resolve) => {
    const finish = (s: SessionInfo | null) => {
      clearTimeout(timer);
      // Not from inside the effect's own run.
      queueMicrotask(stop);
      resolve(s);
    };
    const timer = setTimeout(() => finish(null), ms);
    const stop = effect(() => {
      const s = sessionsByChannel.value.get(ch)?.[0];
      if (s) finish(s);
    });
  });
}

function removeChannel(id: ChannelId) {
  batch(() => {
    if (locallyRead.peek().has(id)) {
      const read = new Map(locallyRead.peek());
      read.delete(id);
      locallyRead.value = read;
    }
    channels.value = channels.value.filter((c) => c.id !== id);
    panels.value = new Map([...panels.value].filter(([, p]) => p.channel_id !== id));
  });
}

// ---------------- read tracking ----------------

// One pending mark per task: switching tabs quickly must not drop the first one. Each mark while
// one is pending moves its `seenAt` forward (what was on screen at the latest look).
const readTimers = new Map<ChannelId, { timer: number; seenAt: number }>();
function markReadSoon(ch: ChannelId) {
  const seenAt = Date.now();
  if (seenAt > (locallyRead.peek().get(ch) ?? 0)) {
    locallyRead.value = new Map(locallyRead.peek()).set(ch, seenAt);
  }
  const pending = readTimers.get(ch);
  if (pending) {
    pending.seenAt = seenAt;
    return;
  }
  const entry = { timer: 0, seenAt };
  entry.timer = setTimeout(() => {
    readTimers.delete(ch);
    const seenAt = entry.seenAt;
    const c = channelById.value.get(ch);
    if (!c || c.last_read_at >= seenAt) return;
    channels.value = upsertBy(channels.value, { ...c, last_read_at: seenAt });
    rpc.call("channel.mark_read", { id: ch, at: seenAt }).catch(() => {});
  }, 600);
  readTimers.set(ch, entry);
}

export function markRead(ch: ChannelId) {
  if (unread.value.has(ch)) markReadSoon(ch);
}

function maybeMarkRead(ch: ChannelId) {
  if (ch === focusedTask.value?.id && document.visibilityState === "visible" && document.hasFocus()) {
    markReadSoon(ch);
  }
}

effect(() => {
  const c = focusedTask.value;
  if (c) markRead(c.id);
});

addEventListener("focus", () => {
  const c = focusedTask.value;
  if (c) markRead(c.id);
});

// Note typing this window's last page couldn't save comes back once the window is known.
effect(() => {
  if (!helloDone.value || !notesSupported.value) return;
  if (!windowsSupported.value) restoreDrafts(null);
  else if (windowId.value !== null) restoreDrafts(windowId.value);
});

effect(() => {
  // Not `muster · <name>`: that is how the daemon finds the window to raise.
  if (displaced.value) document.title = displacedTitle(displaced.value, windowById.value.get(displaced.value.id));
  else document.title = documentTitle(windowsSupported.value ? myWindow.value : null, needsYouHere.value + actionItems.value.length);
});
