// Pure logic for named agents in the sidebar (docs/UI.md "Agents in the sidebar"): an agent's status from its
// session, the message log, and the New / Edit dialog's rules. No signals, no DOM: unit tested
// (agents_test.ts).

import type {
  AccountProfile,
  Agent,
  AgentKindSwitch,
  AgentSwitch,
  AgentMessage,
  AgentState,
  HelloResult,
  LateAnswer,
  QuietState,
  ModelCatalog,
  OpenRouterModel,
  Origin,
  Permissions,
  Provider,
  Schedule,
  SessionInfo,
  Then,
} from "./types.ts";
import { KIND_LABEL, STATE_LABEL } from "./types.ts";
import { idleText } from "./cache.ts";
import { profileName } from "./account_profiles.ts";

/** What a row shows: the dot's state, whether a process runs, and the state's label and start. */
export interface AgentStatus {
  /** The dot (null: never started, no session). */
  state: AgentState | null;
  /** Its session is running (clicking it only pulls the tab). */
  live: boolean;
  /** Asleep: stopped while idle, the next message sent with wake on wakes it (src/sleep.rs). */
  asleep: boolean;
  label: string;
  /** Unix ms the state began (null: never started). */
  since: number | null;
}

export function agentStatus(a: Agent, s: SessionInfo | undefined): AgentStatus {
  // Asleep is the agent's own state: its session is exited (or gone), and it is not "stopped".
  if (isAsleep(a, s)) return { state: "exited", live: false, asleep: true, label: "asleep", since: a.asleep_at ?? null };
  if (!s || a.session_id === null) return { state: null, live: false, asleep: false, label: "stopped", since: null };
  if (s.state === "exited") return { state: "exited", live: false, asleep: false, label: "stopped", since: s.state_since };
  return { state: s.state, live: true, asleep: false, label: STATE_LABEL[s.state], since: s.state_since };
}

/** The agent is asleep (its record says so and no run of its session is going). */
export function isAsleep(a: Agent | undefined, s: SessionInfo | undefined): boolean {
  return !!a?.asleep && (!s || s.state === "exited");
}

/** The shortest and longest idle time an agent sleeps after (src/sleep.rs `AFTER_MIN`/`AFTER_MAX`). */
export const SLEEP_AFTER_MIN = 5;
export const SLEEP_AFTER_MAX = 7 * 24 * 60;
/** What the dialog suggests when sleep is switched on: about when a Claude subscription's cache
 * expires anyway, so sleeping then costs nothing extra on the next message. */
export const SLEEP_AFTER_DEFAULT = 60;

/** Parse the dialog's minutes field: a whole number in range, else null. */
export function parseSleepAfter(v: string): number | null {
  const t = v.trim();
  if (!/^\d+$/.test(t)) return null;
  const n = Number(t);
  return n >= SLEEP_AFTER_MIN && n <= SLEEP_AFTER_MAX ? n : null;
}

/** The asleep bar's sentence: how long it has slept, that the next message sent with wake on (a
 * quiet one waits instead) or typing wakes it, and when its prompt cache has likely expired, what
 * that wake costs (`cold`). */
export function asleepText(
  name: string,
  asleepAt: number | null | undefined,
  cold: boolean,
  now: number,
  fresh = false,
): string {
  const lead = asleepAt != null && now - asleepAt >= 60_000
    ? `${name} has been asleep for ${idleText(now - asleepAt)}`
    : `${name} is asleep`;
  // Its conversation was forgotten (an idle agent reset, or no saved one): nothing to re-read.
  if (fresh) {
    return `${lead}. The next message sent with wake on, or typing here, wakes it into a new conversation, ` +
      "which reads its memory/ notes first.";
  }
  return `${lead}. The next message sent with wake on, or typing here, wakes it` +
    (cold
      ? `: it re-reads the whole conversation at full cost, since its prompt cache has likely expired.`
      : " into the same conversation.");
}

/** The asleep bar's line after a wake that failed (`wake_error`): still asleep, how to try again,
 * and what a wake costs once its prompt cache has likely expired (`cold`). */
export function wakeFailedText(name: string, error: string, cold: boolean): string {
  return `Waking ${name} failed: ${error.replace(/\.$/, "")}. It is still asleep: the next message sent with wake on, or typing here, tries again` +
    (cold ? ", and re-reads the whole conversation at full cost." : ".");
}

/** "now", "45s", "12m", "3h", "2d". */
export function ago(ms: number, now: number): string {
  const s = Math.max(0, Math.round((now - ms) / 1000));
  if (s < 10) return "now";
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  if (h < 48) return `${h}h`;
  return `${Math.floor(h / 24)}d`;
}

/** The first non-blank line, trimmed (persona hover, message preview). */
export function firstLine(text: string | null | undefined): string {
  return (text ?? "").split("\n").map((l) => l.trim()).find((l) => l) ?? "";
}

/** Merge a message (new, refused or just replied) into the log, newest first, at most `cap`. */
export function upsertMessage(list: AgentMessage[], m: AgentMessage, cap = 300): AgentMessage[] {
  const out = list.filter((x) => x.id !== m.id);
  const i = out.findIndex((x) => x.id < m.id);
  out.splice(i < 0 ? out.length : i, 0, m);
  return out.slice(0, cap);
}

/** The log as the panel shows it: messages to agent `id` (or all), newest first. */
export function feedFor(list: AgentMessage[], id: number | null): AgentMessage[] {
  return id === null ? list : list.filter((m) => m.to_agent === id);
}

/** Origins a Claude agent shouldn't take unattended (the dialog's one-line warning). */
export function unattendedWarning(kind: Agent["kind"], accepts: Origin[]): boolean {
  return kind === "claude" && accepts.some((o) => o === "schedule" || o === "webhook");
}

export const UNATTENDED_WARNING =
  "Anthropic's consumer terms are unclear about unattended use; scheduled work is safer on a Codex agent.";

/** Agent names: a letter or digit, then letters, digits, `-` or `_` (src/agents.rs `check_name`). */
export function nameError(name: string, taken: string[]): string | null {
  const n = name.trim();
  if (!n) return "Give it a name";
  if (n.length > 40 || !/^[A-Za-z0-9][A-Za-z0-9_-]*$/.test(n)) {
    return "Letters, digits, - and _ only, starting with a letter or digit";
  }
  if (taken.some((t) => t.toLowerCase() === n.toLowerCase())) return `An agent named ${n} already exists`;
  return null;
}

/** The Model / Effort selects' entry for a typed value (a custom model id, an unknown level). Never
 * a real value: those are trimmed and have no spaces (src/agents.rs `agent_args`). */
export const CUSTOM = " custom";

/** Which entry a Model or Effort select shows. `custom` is latched: set when the person picks
 * "Custom…" or edits its text field, cleared only when they pick another entry, so clearing the
 * field or typing `opus[1m]` through `opus` stays in Custom. Unlatched: "" (Default) for no
 * value, the value itself when listed, else CUSTOM (a stored value the list doesn't know is kept
 * and shown as custom, never dropped). */
export function choiceOf(value: string, listed: string[], custom: boolean): string {
  const v = value.trim();
  if (custom) return CUSTOM;
  if (!v) return "";
  return listed.includes(v) ? v : CUSTOM;
}

/** Switching an agent's kind keeps a model or effort only when the new kind lists it. */
export function keepForKind(value: string, listed: string[]): string {
  return listed.includes(value.trim()) ? value : "";
}

/** The effort levels on offer for `model` of `kind`: the model's own list where it differs from
 * the CLI's (src/agents.rs `model_catalog`), else the CLI's. Empty without a catalog. */
export function effortsFor(c: ModelCatalog | null, kind: Agent["kind"], model: string): string[] {
  const k = c?.[kind];
  if (!k) return [];
  return k.models.find((m) => m.id === model.trim())?.efforts ?? k.efforts;
}

/** The effort after the model changes: a level picked from the old model's list that the new
 * model doesn't offer goes back to Default; a custom effort (`custom`, or one the old list
 * didn't have) stays as typed. */
export function effortAfterModel(effort: string, before: string[], after: string[], custom: boolean): string {
  if (choiceOf(effort, before, custom) !== effort.trim()) return effort;
  return after.includes(effort.trim()) ? effort : "";
}

/** A memory file path the daemon accepts for a new note (typed in the name field; surrounding
 * spaces are trimmed off what was typed): relative, plain parts (no `..`, `.` or empty parts),
 * each one reading as what it is (`hiddenCharsOrSpaces`). */
export function memoryPathError(path: string): string | null {
  const p = path.trim();
  if (!p) return "Name the file";
  if (p.startsWith("/") || p.endsWith("/")) return "A file name inside memory/, like notes.md";
  const parts = p.split("/");
  if (parts.some((part) => !part || part === "." || part === "..")) return "No .. or empty parts";
  if (parts.some(hiddenCharsOrSpaces)) return "No invisible characters, or spaces around a folder name";
  return null;
}

/** Largest memory file the daemon reads, writes or adds (`MEMORY_FILE_MAX`). */
export const MEMORY_FILE_MAX = 256 * 1024;
/** Longest name `agent.memory.add` takes (`MEMORY_NAME_MAX`, in UTF-8 bytes). */
const MEMORY_NAME_MAX = 200;
/** Unicode's Default_Ignorable_Code_Point ranges, as the daemon's `default_ignorable` (kept as
 * numbers so no invisible character is ever written into this file). */
const IGNORABLE: [number, number][] = [
  [0x00ad, 0x00ad],
  [0x034f, 0x034f],
  [0x061c, 0x061c],
  [0x115f, 0x1160],
  [0x17b4, 0x17b5],
  [0x180b, 0x180f],
  [0x200b, 0x200f],
  [0x202a, 0x202e],
  [0x2060, 0x206f],
  [0x3164, 0x3164],
  [0xfe00, 0xfe0f],
  [0xfeff, 0xfeff],
  [0xffa0, 0xffa0],
  [0xfff0, 0xfff8],
  [0x1bca0, 0x1bca3],
  [0x1d173, 0x1d17a],
  [0xe0000, 0xe0fff],
];

/** A name part the daemon refuses to create (`agents::memory_new_part`): a control character
 * (Cc), a default-ignorable one, or spaces before or after it. */
export function hiddenCharsOrSpaces(part: string): boolean {
  if (part !== part.trim()) return true;
  for (const ch of part) {
    const c = ch.codePointAt(0)!;
    if (c < 0x20 || (c >= 0x7f && c <= 0x9f)) return true;
    if (IGNORABLE.some(([lo, hi]) => c >= lo && c <= hi)) return true;
  }
  return false;
}

/** Why the daemon would refuse a picked or dropped file's name for `agent.memory.add`, or null.
 * The same rules as `agents::memory_file_name`: one visible name exactly as it is (never
 * trimmed), no folders, not hidden. */
export function memoryFileNameError(name: string): string | null {
  if (!name.trim()) return "it has no name";
  if (name !== name.trim()) return "its name starts or ends with a space";
  if (new TextEncoder().encode(name).length > MEMORY_NAME_MAX) return "its name is too long";
  if (name.includes("/") || name.includes("\\")) return "its name is a path";
  if (name.startsWith(".")) return "hidden files (names starting with a dot) aren't added";
  if (hiddenCharsOrSpaces(name)) return "its name has control or invisible characters";
  return null;
}

/** A picked or dropped file as text for memory/: UTF-8 (a BOM is dropped), at most
 * `MEMORY_FILE_MAX` bytes, no NUL characters. Otherwise why it is skipped. */
export async function readMemoryFile(
  f: Blob & { name: string },
): Promise<{ text: string } | { skip: string }> {
  const bad = memoryFileNameError(f.name);
  if (bad) return { skip: bad };
  if (f.size > MEMORY_FILE_MAX) return { skip: `larger than ${MEMORY_FILE_MAX / 1024} KB` };
  let bytes: ArrayBuffer;
  try {
    bytes = await f.arrayBuffer();
  } catch {
    return { skip: "couldn't be read (a folder?)" };
  }
  let text: string;
  try {
    text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    return { skip: "not a text file" };
  }
  if (text.includes("\0")) return { skip: "not a text file" };
  return { text };
}

// ---------------- OpenRouter (src/openrouter.rs) ----------------

/** The badge on agents and tabs that run on OpenRouter: billed per token, not a subscription. */
export const OPENROUTER_BADGE = "OpenRouter · pay per use";

/** A tab bills OpenRouter while its run was started on it (the session's own provider, so a
 * changed agent keeps the badge until a restart applies the change). */
export function sessionOnOpenRouter(s: SessionInfo | undefined): boolean {
  return s?.provider === "openrouter" && s.state !== "exited";
}

/** An agent row's badge: shown while its live run is on OpenRouter or its saved provider is;
 * `note` says when the two differ (the change waits for a restart). */
export function agentBilling(
  a: Agent,
  s: SessionInfo | undefined,
): { badge: boolean; label: string; note: string | null } {
  const live = !!s && a.session_id === s.id && s.state !== "exited";
  const running = live && s!.provider === "openrouter";
  const saved = a.provider === "openrouter";
  const pending = live && s!.provider !== undefined && running !== saved;
  if (!pending) return { badge: running || saved, label: OPENROUTER_BADGE, note: null };
  return running
    ? {
      badge: true,
      label: "OpenRouter · until restart",
      note: "Still runs on OpenRouter, pay per use: its new provider applies when it restarts",
    }
    : { badge: true, label: "OpenRouter · from restart", note: "Switches to OpenRouter (pay per use) when it restarts" };
}

/** The message after showing a running agent whose saved provider its run doesn't have yet. */
export function providerPendingNote(a: Agent, s: SessionInfo | undefined): string | null {
  if (!s || s.provider === undefined || s.state === "exited") return null;
  const saved = a.provider ?? "subscription";
  if (s.provider === saved) return null;
  const name = (p: string) => (p === "openrouter" ? "OpenRouter" : "its subscription");
  return `${a.name} still runs on ${name(s.provider)}. ${name(saved)[0].toUpperCase()}${
    name(saved).slice(1)
  } applies when it restarts: Start fresh, or Stop and start it.`;
}

/** Each CLI's own vendor comes first: Claude Code is built for Anthropic's models, Codex for
 * OpenAI's (others work through OpenRouter on a best-effort basis). */
export const PREFERRED_VENDOR: Record<Agent["kind"], string> = { claude: "anthropic", codex: "openai", antigravity: "google" };

export interface VendorGroup {
  vendor: string;
  models: OpenRouterModel[];
}

/** The models matching `query` (every word, in the id or the name, any case), grouped by
 * vendor: `prefer` first, then A to Z; within a vendor, the daemon's order (newest first). */
export function vendorGroups(models: OpenRouterModel[], query: string, prefer: string): VendorGroup[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  const groups = new Map<string, OpenRouterModel[]>();
  for (const m of models) {
    const hay = `${m.id} ${m.name}`.toLowerCase();
    if (!words.every((w) => hay.includes(w))) continue;
    const g = groups.get(m.vendor);
    if (g) g.push(m);
    else groups.set(m.vendor, [m]);
  }
  return [...groups.entries()]
    .sort(([a], [b]) => (a === prefer ? -1 : b === prefer ? 1 : a.localeCompare(b)))
    .map(([vendor, models]) => ({ vendor, models }));
}

/** `$0.25`, `$1.50`, `$3`, `<$0.01`. */
function dollars(n: number): string {
  if (n > 0 && n < 0.01) return "<$0.01";
  const cents = Math.round(n * 100);
  return cents % 100 === 0 ? `$${cents / 100}` : `$${(cents / 100).toFixed(2)}`;
}

/** What a model costs per million tokens, in and out: `$3 / $15`, `free`, or "" when unknown. */
export function priceLabel(m: OpenRouterModel): string {
  const { prompt_per_m: p, completion_per_m: c } = m;
  if (p === null || c === null) return "";
  if (p === 0 && c === 0) return "free";
  return `${dollars(p)} / ${dollars(c)}`;
}

/** `1M`, `200k`, "" when unknown. */
export function contextLabel(n: number | null): string {
  if (!n) return "";
  if (n >= 1_000_000) return `${Number((n / 1_000_000).toFixed(1))}M`;
  if (n >= 1000) return `${Math.round(n / 1000)}k`;
  return String(n);
}

/** The values the Model field lists for `provider`: the CLI's curated ids, or OpenRouter's. */
export function listedModels(
  provider: Provider,
  kind: Agent["kind"],
  catalog: ModelCatalog | null,
  openrouter: OpenRouterModel[],
): string[] {
  return provider === "openrouter"
    ? openrouter.map((m) => m.id)
    : (catalog?.[kind]?.models ?? []).map((m) => m.id);
}

/** Codex on OpenRouter has no usable default (its own model names lack the vendor prefix). */
export function needsModel(provider: Provider, kind: Agent["kind"], model: string): boolean {
  return provider === "openrouter" && kind === "codex" && !model.trim();
}

/** Did message `m` carry another message's late reply to its asker? Its text says so
 * (src/agent_reply.rs `delivered_text`), whatever part of the log is loaded. */
export function carriesLateReply(m: AgentMessage): boolean {
  return m.reply_to !== null && (m.text ?? "").startsWith(`Late reply to your message ${m.reply_to}`);
}

/** How an agent's late reply (`reply`) reached whoever asked, in a sentence. */
export function lateText(a: LateAnswer): string {
  switch (a.status) {
    case "pending":
    case "delivering":
      return "Sending it to whoever asked…";
    case "returned":
      return "The ask that was still waiting got it as its reply.";
    case "delivered":
      return a.note ? `${a.note[0].toUpperCase()}${a.note.slice(1)}.` : "Delivered to whoever asked.";
    case "shown":
      return "Shown here: the human (or a schedule) asked.";
    case "refused":
    case "undelivered":
      return `Kept here, not delivered${a.note ? `: ${a.note.replace(/^not delivered:? ?/, "")}` : ""}.`;
  }
}

/** "14:05": the local time of `ms`. */
export function hhmm(ms: number): string {
  const d = new Date(ms);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

/** Where a quiet message stands (sent with wake=false, src/quiet.rs): a short chip and a sentence.
 * Null for an ordinary or refused message. */
export function quietStatus(
  m: AgentMessage,
  time: (ms: number) => string = hhmm,
): { state: "waiting" | "shown" | "expired"; chip: string; text: string } | null {
  if (!m.quiet || m.refused) return null;
  if (m.shown_at != null) {
    return { state: "shown", chip: "shown", text: `Shown to ${m.to} at the start of a turn, ${time(m.shown_at)}.` };
  }
  if (m.expired_at != null) {
    return { state: "expired", chip: "expired", text: `Expired after 7 days without being shown to ${m.to}.` };
  }
  return {
    state: "waiting",
    chip: "waits for a turn",
    text: `Waits for ${m.to}'s next turn that can take it and arrives as context when that turn starts. ` +
      `Sending it didn't wake ${m.to}.`,
  };
}

/** How a late reply sent quietly (`answer.quiet`) stands: where the message carrying it is now
 * (waiting, shown at HH:MM, expired, dropped), not only the note stored when it was kept. From
 * the daemon's `answer.quiet_state`, else (an older daemon) from the carrying agent message when
 * it is loaded. Null when it didn't go quietly, or neither says. */
export function quietAnswerText(
  a: LateAnswer,
  carrier: AgentMessage | undefined,
  time: (ms: number) => string = hhmm,
): string | null {
  return quietAnswer(a, carrier, time)?.text ?? null;
}

/** A late reply's status as the log's chip, its tip and the message's overlay all show it: where
 * its carrier stands for one sent quietly (`quietAnswerText`), else the note stored with it
 * (`lateText`). `failed`: it never reached the asker (refused, undelivered, or a quiet carrier
 * that expired or was dropped). */
export function lateStatus(
  a: LateAnswer,
  carrier: AgentMessage | undefined,
  time: (ms: number) => string = hhmm,
): { failed: boolean; text: string } {
  const q = quietAnswer(a, carrier, time);
  if (q) return { failed: q.state === "expired" || q.state === "dropped", text: q.text };
  return { failed: a.status === "refused" || a.status === "undelivered", text: lateText(a) };
}

function quietAnswer(
  a: LateAnswer,
  carrier: AgentMessage | undefined,
  time: (ms: number) => string,
): { state: QuietState["state"]; text: string } | null {
  if (!a.quiet || a.status !== "delivered") return null;
  let q: QuietState | null = a.quiet_state ?? null;
  if (!q && a.msg != null && carrier?.id === a.msg) {
    const s = quietStatus(carrier, time);
    if (!s) return null;
    q = { state: s.state, at: carrier.shown_at ?? carrier.expired_at, msg: carrier.id, to: carrier.to };
  }
  if (!q) return null;
  const who = q.session != null ? `session ${q.session}` : q.to ?? "the asker";
  const msg = q.msg != null ? ` (message ${q.msg})` : "";
  const text = (() => {
    switch (q.state) {
      case "waiting":
        return `Waits for ${who}'s next turn that can take it${msg}; it arrives as context when that turn starts.`;
      case "shown":
        return `Shown to ${who} at the start of a turn${q.at != null ? `, ${time(q.at)}` : ""}${msg}.`;
      case "expired":
        return `Expired after 7 days without being shown to ${who}${msg}.`;
      case "dropped":
        return `Not delivered: ${q.reason ?? `${who} ended before a turn took it`}${msg}.`;
    }
  })();
  return { state: q.state, text };
}

/** The tab badge's tip: quiet messages waiting for a later turn of the session. */
export function quietWaitingText(n: number): string {
  return `${n} message${n === 1 ? "" : "s"} waiting for a later turn (sent without waking it)`;
}

// ---------------- moving to another account (docs/ACCOUNT_PROFILES.md) ----------------

/** Busy as the backend counts it for Save notes and Now (src/agents.rs `session_busy`). */
export function sessionBusy(s: SessionInfo | undefined): boolean {
  return !!s && s.state !== "exited" &&
    (s.queued > 0 || ["starting", "working", "needs_approval", "asking_question", "stuck"].includes(s.state));
}

/** Why Save notes first can't be asked (null: it can), as the backend decides it (src/agents.rs
 * `notes_skipped`: only an idle run). `oldName`: the account its run is on. */
export function saveNotesBlocked(s: SessionInfo | undefined, oldAtLimit: boolean, oldName: string): string | null {
  if (!s || s.state === "exited") return "It isn't running, so there is nothing to save from.";
  if (s.state !== "idle" || s.queued > 0) return "It isn't idle. Muster asks only an idle agent.";
  if (oldAtLimit) return `${oldName} is at its limit, so it couldn't answer.`;
  return null;
}

/** A move to another account waiting for the agent's next start (`handoff`): a running agent
 * keeps its old account until it restarts. `restart`: Restart now can apply it, on the same check
 * as the move's Now (src/agents.rs `idle_for_move`); the daemon checks the draft and live work.
 * `why`: why not, when it can't. null: no move waiting. */
export function pendingMove(
  a: Agent,
  s: SessionInfo | undefined,
  profiles: AccountProfile[],
): { to: string; from: string; text: string; running: boolean; restart: boolean; off: boolean; why: string | null; wait?: string } | null {
  if (a.kind !== "claude" || !a.handoff) return null;
  const to = profileName(profiles, a.account_profile_id);
  const running = !!s && s.state !== "exited";
  // The Claude adapter uses this prefix only for its main StopFailure hook.
  const atPrompt = running && (s.state === "idle" ||
    (s.kind === "claude" && s.state === "error" && s.state_detail?.startsWith("Turn failed: ")));
  const idle = !!atPrompt && s.queued === 0;
  const queued = atPrompt && s.queued > 0;
  // A destination turned off since the move was saved: it can't start there (the backend checks
  // before stopping anything, src/agents.rs `restart_moved`).
  const off = a.account_profile_id != null && profiles.find((p) => p.id === a.account_profile_id)?.enabled === false;
  return {
    to,
    from: profileName(profiles, a.handoff.from),
    text: off ? `Can't move to ${to} yet: it is disabled` : `Moves to ${to} at its next start`,
    running,
    restart: idle && !off,
    off,
    why: off
      ? `${to} is disabled in Accounts, so it can't start there. Turn ${to} back on, or pick another account.`
      : idle
      ? null
      : queued
      ? "It has messages waiting to be typed. Restart now works once they are in and it is idle."
      : running
      ? "It is busy. Restart now works once it is idle."
      : `It isn't running: it starts on ${to}.`,
    // The menus' short hint beside a disabled Restart now.
    wait: off ? "account disabled" : idle || !running ? undefined : queued ? "messages waiting" : "when idle",
  };
}

/** A schedule follows its agents' subscription policy, including nested Then steps. */
export function scheduleNamesAgent(s: Pick<Schedule, "agent_id" | "then">, id: number): boolean {
  const names = (t?: Then | null): boolean =>
    !!t && [t.on_success, t.on_failure].some((step) => !!step && (step.agent_id === id || names(step.then)));
  return s.agent_id === id || names(s.then);
}

/** The run, pending account move and destination shown in a Restart confirmation. */
export interface RestartShown {
  pid: number | null;
  move: number | null;
  to: number | null;
  kind: SessionInfo["kind"];
  reset_on_next_start: boolean;
}

export function restartShown(a: Agent | undefined, s: SessionInfo): RestartShown {
  const move = a && a.kind === "claude" && a.handoff ? a.handoff : null;
  return {
    pid: s.pid, move: move ? move.at : null, to: move ? a!.account_profile_id ?? null : null,
    kind: a?.kind ?? s.kind, reset_on_next_start: !!a?.reset_on_next_start,
  };
}

export function freshRestart(shown: RestartShown, s: SessionInfo): string | null {
  return shown.reset_on_next_start || shown.kind !== s.kind
    ? `It starts a fresh conversation in ${KIND_LABEL[shown.kind]}. Its memory/ notes come along.`
    : null;
}

export function restartShownChanged(shown: RestartShown, now: RestartShown | null): boolean {
  return !now || now.pid !== shown.pid || now.move !== shown.move || now.to !== shown.to ||
    now.kind !== shown.kind || now.reset_on_next_start !== shown.reset_on_next_start;
}

/** Only send grants changed here. Saving other edits must never restore a revoked right. */
export function leadPatch(opened: Pick<Agent, "lead" | "merge_pr">, lead: boolean, merge: boolean) {
  const patch: { lead?: boolean; merge_pr?: boolean } = {};
  if (opened.lead !== undefined && lead !== opened.lead) patch.lead = lead;
  if (lead && opened.merge_pr !== undefined && merge !== opened.merge_pr) patch.merge_pr = merge;
  return patch;
}

export function leadDisclosure(accepts: Origin[]): string {
  const scheduled = accepts.includes("schedule")
    ? "This includes scheduled messages it accepts from other agents. "
    : "";
  return "On scheduled turns it can start sessions and send messages that other agents treat as yours. " +
    scheduled + "A chain that you started stops after 24 messages, and so does scheduled work that it passes on. " +
    "Other scheduled work stops after 8. So does work from a trigger or an add-on, even when a lead agent passes it on. " +
    "Scheduled work can’t set schedules or reminders. " +
    "Triggers keep their usual rules. Only you can grant this role.";
}

/** Older backends also sent lead and switch_kinds for Codex, but refused promotion. */
export function agentEditOptions(agent: Agent | undefined) {
  return {
    canLead: agent?.lead !== undefined && (agent.can_lead ?? agent.kind !== "codex"),
    canSwitchKind: !!agent && (agent.switch_kinds?.length ?? 0) > 1 && !!agent.switch_kinds?.includes(agent.kind),
  };
}

/** The CLIs "Load message tools up front" works with on this backend. One that doesn't say has it for
 * Claude alone: it sends `tools_up_front: false` for every agent, and refuses to turn it on. */
const upFrontKinds = (agent: Agent): Agent["kind"][] => agent.tools_up_front_kinds ?? ["claude"];

/** Edit agent offers "Load message tools up front": the agent's CLI has it, and so does `to`, the one
 * picked in the form. */
export function canToolsUpFront(agent: Agent | undefined, to: Agent["kind"]): boolean {
  return agent?.tools_up_front !== undefined && [agent.kind, to].every((k) => upFrontKinds(agent).includes(k));
}

/** As `leadPatch`: `opened` is the setting when the dialog opened, so a dialog that still shows it on
 * never turns it back on after it was turned off elsewhere. */
export function toolsUpFrontPatch(opened: boolean | undefined, on: boolean): { tools_up_front?: boolean } {
  return opened !== undefined && on !== opened ? { tools_up_front: on } : {};
}

/** The kinds this agent's backend lets start themselves fresh. Older backends send no list, and
 * `self_handoff: false` for every agent, but took it for Claude only. */
function freshKinds(agent: Agent): Agent["kind"][] {
  return agent.self_handoff_kinds ?? ["claude"];
}

/** Edit agent offers "Can start itself fresh": a backend that knows it, for the agent's kind both
 * now and after the switch chosen in the dialog (`to`). */
export function canSelfHandoff(agent: Agent | undefined, to: Agent["kind"]): boolean {
  return !!agent && agent.self_handoff !== undefined && [agent.kind, to].every((k) => freshKinds(agent).includes(k));
}

/** "Can start itself fresh" as Save sends it: only when it was changed in the dialog, against the
 * value it opened with (`opened`). The agent's record may have moved on: the human may have taken
 * the right back elsewhere, and saving another field must never restore it. */
export function selfHandoffPatch(opened: boolean | undefined, on: boolean): { self_handoff?: boolean } {
  return opened !== undefined && on !== opened ? { self_handoff: on } : {};
}

/** What switching the agent to `to` clears (src/agents.rs `switch_kind`), for the switch panel. Empty:
 * nothing to say. */
export function switchClears(agent: Agent, to: Agent["kind"]): string {
  const gone = [
    ...(agent.kind === "claude" && to !== "claude" ? ["the Claude profile"] : []),
    ...(canSelfHandoff(agent, agent.kind) && !canSelfHandoff(agent, to) ? ["self handoff"] : []),
    ...(canToolsUpFront(agent, agent.kind) && !canToolsUpFront(agent, to) ? ["tools up front"] : []),
  ];
  if (!gone.length) return "";
  const list = gone.length > 1 ? `${gone.slice(0, -1).join(", ")} and ${gone.at(-1)}` : gone[0];
  const verb = gone.length === 1 && gone[0] !== "tools up front" ? "is" : "are";
  return `${list[0].toUpperCase()}${list.slice(1)} ${verb} cleared.`;
}

/** The agents this backend's idle agent resets cover, from its `hello`. Older backends don't say:
 * Claude only. */
export function resetKinds(capabilities: HelloResult["capabilities"]): Agent["kind"][] {
  return capabilities?.auto_reset_kinds ?? ["claude"];
}

/** When an idle agent reset happens, for the dialog's list. `kinds`: the agents this backend resets
 * (older backends: Claude only). */
export function autoResetRules(kinds: Agent["kind"][]): string[] {
  const agy = kinds.includes("antigravity");
  const size = "100k tokens once their cache has expired, or 200k after 15 minutes idle.";
  return [
    `Named Claude agents at rest${agy ? " and Antigravity agents asleep" : ""}: ${size}`,
    ...(agy
      ? [
        "Awake, an Antigravity agent may be running a task Muster can't see. Turn on Sleep when idle in Edit agent to " +
        "include it. One that works in a repository is always left alone.",
      ]
      : []),
    "Left alone while they work, have messages waiting, or you are typing, and for a day after you prompt them.",
    agy
      ? "A running agent is put to sleep, and its next start is the new conversation. A notice says why each time. " +
        "Claude agents also get a message in the Agents panel."
      : "The agent is put to sleep, and its next start is the new conversation. Each reset shows in the Agents panel's " +
        "messages, with why.",
  ];
}

/** Preview the destination mode from `agents::switch_permissions` when changing an agent's kind. */
export function switchPermissions(p: Permissions, from: Agent["kind"], to: Agent["kind"]): Permissions {
  if (from === "codex" && to === "claude") {
    const m = { read_only: "plan", workspace_write: "accept_edits", workspace_write_network: "accept_edits", full_access: "bypass" } as const;
    return { ...p, claude_mode: m[p.codex_sandbox] };
  }
  if (from === "codex" && to === "antigravity") {
    const m = { read_only: "plan", workspace_write: "accept_edits", workspace_write_network: "accept_edits", full_access: "full_access" } as const;
    return { ...p, antigravity_mode: m[p.codex_sandbox] };
  }
  if (from === "claude" && to === "codex") {
    const m = { plan: "read_only", default: "read_only", accept_edits: "workspace_write", auto: "workspace_write", bypass: "full_access" } as const;
    return { ...p, codex_sandbox: m[p.claude_mode] };
  }
  if (from === "antigravity" && to === "codex") {
    const m = { plan: "read_only", accept_edits: "workspace_write", auto: "workspace_write", full_access: "full_access" } as const;
    return { ...p, codex_sandbox: m[p.antigravity_mode] };
  }
  if (from === "claude" && to === "antigravity") {
    const m = { plan: "plan", default: "auto", accept_edits: "accept_edits", auto: "auto", bypass: "full_access" } as const;
    return { ...p, antigravity_mode: m[p.claude_mode] };
  }
  if (from === "antigravity" && to === "claude") {
    const m = { plan: "plan", accept_edits: "accept_edits", auto: "auto", full_access: "bypass" } as const;
    return { ...p, claude_mode: m[p.antigravity_mode] };
  }
  return p;
}

/** The toast for `agent.update`'s `kind_switch`. */
export function kindSwitchMessage(name: string, ks: AgentKindSwitch): { level: "success" | "warn"; text: string } {
  const to = KIND_LABEL[ks.to];
  const kept = ks.kept_aside.length ? ` Its old persona file is kept as ${ks.kept_aside.join(", ")}.` : "";
  switch (ks.outcome) {
    case "restarted":
      return { level: "success", text: `${name} switched to ${to}: a new conversation started there.${kept}` };
    case "busy":
      return {
        level: "warn",
        text: ks.why
          ? `${name} can't restart now (${ks.why}), so it switches to ${to} at its next start.${kept}`
          : `${name} isn't idle, so it switches to ${to} at its next start.${kept}`,
      };
    case "replaced":
      return { level: "warn", text: `Another change to ${name} came first. Check its current settings.` };
    case "failed":
      return { level: "warn", text: `${name} didn't restart: ${ks.error ?? "unknown error"}. It switches to ${to} at its next start.` };
    default:
      return {
        level: "success",
        text: ks.running
          ? `Saved. ${name} keeps running as it is and switches to ${to} at its next start.${kept}`
          : `Saved. ${name} starts as ${to} next time.${kept}`,
      };
  }
}

/** The message after saving a move (`agent.update`'s `switch`). */
export function switchMessage(name: string, sw: AgentSwitch): { level: "success" | "warn"; text: string } {
  const notes = sw.notes === "asked"
    ? ""
    : sw.notes_skipped === "at_limit"
    ? " Save notes was skipped: its current account is at its limit."
    : "";
  switch (sw.outcome) {
    case "restarted":
      return { level: "success", text: `${name} moved to ${sw.to}: a new conversation started there.${notes}` };
    case "busy":
      return {
        level: "warn",
        text: sw.why
          ? `${name} can't restart now (${sw.why}), so it moves to ${sw.to} at its next start.${notes}`
          : `${name} isn't idle, so it moves to ${sw.to} at its next start.${notes}`,
      };
    case "replaced":
      return { level: "warn", text: `A newer move of ${name} replaced this one.` };
    case "after_notes":
      return {
        level: "success",
        text: `Asked ${name} to save its notes. Muster waits up to 10 minutes for its reply, then restarts it on ${sw.to} if it is idle; otherwise it moves at its next start.`,
      };
    case "failed":
      return {
        level: "warn",
        text: `${name} didn't restart: ${sw.error ?? "unknown error"}. The move to ${sw.to} still waits.`,
      };
    default:
      return {
        level: "success",
        text: sw.notes === "asked"
          ? `Asked ${name} to save its notes. It moves to ${sw.to} at its next start.`
          : `Saved. ${name} moves to ${sw.to} at its next start.${notes}`,
      };
  }
}
