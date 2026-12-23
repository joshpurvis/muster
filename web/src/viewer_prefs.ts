// How this viewer likes Muster: theme, font size, hidden alerts, recent folders and the like. The
// daemon keeps them (`prefs.viewer`, src/viewer_prefs.rs), so a browser on another computer starts
// with them; localStorage mirrors them for the first paint and for older backends.
import type { ViewerPrefs } from "./types.ts";
import type { Dismissed } from "./updates.ts";

export interface Prefs {
  fontSize: number;
  theme: "system" | "dark" | "light";
  lastAgent: "claude" | "codex" | "shell" | "antigravity" | "none";
  /** Jump recency keys ("s:<id>", "f:<path>"), most recent first. */
  recent: string[];
  /** Folders new tabs were opened in, most recent first. */
  recentFolders: string[];
  statusLine: boolean;
  /** Pass Alt shortcuts (except Alt+Shift+…) through to a focused terminal. */
  altToTerminal: boolean;
  /** Jump / Alt+J focus the other window (window.raise) instead of pulling its tab here. */
  jumpRaises: boolean;
  /** The sidebar's message log is expanded. */
  agentFeed: boolean;
  /** Failed schedule runs hidden from the sidebar's Needs you box: schedule id → the run hidden. */
  hiddenRuns: Record<string, number>;
  /** The sidebar's Usage card shows each account's bars. */
  usageCard: boolean;
  /** Accounts left out of the sidebar's Usage card (`AccountBars.hide` keys, ticked off in Usage
   * details). An account is left out while every one of its keys is here. */
  usageHidden: string[];
  /** The Codex model new Codex tabs start with (`--model <slug>`), e.g. `gpt-6.3-astra`; empty:
   * Codex's own default. Named agents keep their own model. */
  codexModel: string;
}

export const defaultPrefs: Prefs = {
  fontSize: 13,
  theme: "system",
  lastAgent: "claude",
  recent: [],
  recentFolders: [],
  statusLine: true,
  altToTerminal: false,
  jumpRaises: false,
  agentFeed: true,
  hiddenRuns: {},
  usageCard: true,
  usageHidden: [],
  codexModel: "",
};

/** The preferences this browser keeps, with the default for each it doesn't. */
export function readPrefs(raw: Partial<Prefs> | null): Prefs {
  const out: Prefs = { ...defaultPrefs };
  for (const k of Object.keys(defaultPrefs) as (keyof Prefs)[]) {
    const v = raw?.[k];
    // Only keep values of the expected type (old builds stored other shapes).
    if (
      v !== undefined && typeof v === typeof defaultPrefs[k] &&
      Array.isArray(v) === Array.isArray(defaultPrefs[k])
    ) {
      (out as unknown as Record<string, unknown>)[k] = v;
    }
  }
  return out;
}

/** Everything the daemon keeps for the viewer: the preferences and the bars they dismissed. */
export interface Viewer extends Prefs {
  coldDismissed: string[];
  dismissedUpdates: Dismissed;
}

const defaultViewer: Viewer = { ...defaultPrefs, coldDismissed: [], dismissedUpdates: {} };

export const FONT_MIN = 9;
export const FONT_MAX = 24;
const bytes = new TextEncoder();
const strings = (v: unknown, count: number, len: number) =>
  Array.isArray(v) ? v.filter((s) => typeof s === "string" && bytes.encode(s).length <= len).slice(0, count) : undefined;
const bool = (v: unknown) => typeof v === "boolean" ? v : undefined;
const oneOf = (...all: string[]) => (v: unknown) => all.includes(v as string) ? v : undefined;
/** A map in one key order, so the daemon's copy compares equal to ours. */
function map(v: unknown, ok: (k: string, x: unknown) => boolean, count: number) {
  if (!v || typeof v !== "object" || Array.isArray(v)) return undefined;
  return Object.fromEntries(Object.entries(v).filter(([k, x]) => ok(k, x)).slice(-count).sort(([a], [b]) => a < b ? -1 : 1));
}

/** Each preference's name on the wire, and its value as the daemon accepts it (the bounds of
 * src/viewer_prefs.rs), the same in both directions; undefined: not a value of this kind. */
const FIELDS: { [K in keyof Viewer]: [keyof ViewerPrefs, (v: unknown) => unknown] } = {
  fontSize: ["font_size", (v) => typeof v === "number" && Number.isFinite(v)
    ? Math.max(FONT_MIN, Math.min(FONT_MAX, Math.round(v))) : undefined],
  theme: ["theme", oneOf("system", "dark", "light")],
  lastAgent: ["last_agent", oneOf("claude", "codex", "shell", "antigravity", "none")],
  recent: ["recent", (v) => strings(v, 50, 4098)],
  recentFolders: ["recent_folders", (v) => strings(v, 50, 4098)],
  statusLine: ["status_line", bool],
  altToTerminal: ["alt_to_terminal", bool],
  jumpRaises: ["jump_raises", bool],
  agentFeed: ["agent_feed", bool],
  hiddenRuns: ["hidden_runs", (v) => map(v, (k, x) => /^\d{1,15}$/.test(k) && Number.isSafeInteger(x), 500)],
  usageCard: ["usage_card", bool],
  usageHidden: ["usage_hidden", (v) => strings(v, 500, 300)],
  codexModel: ["codex_model", (v) =>
    // deno-lint-ignore no-control-regex
    typeof v === "string" && bytes.encode(v).length <= 300 && !/[\x00-\x1f\x7f-\x9f]/.test(v) ? v : undefined],
  coldDismissed: ["cold_dismissed", (v) => strings(v, 500, 300)],
  dismissedUpdates: ["dismissed_updates", (v) =>
    map(v, (k, x) => ["backend", "ui", "host"].includes(k) && typeof x === "string" && x.length <= 300, 3)],
};
const KEYS = Object.keys(FIELDS) as (keyof Viewer)[];
const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

export function toWire(v: Viewer): ViewerPrefs {
  const out: Record<string, unknown> = {};
  for (const k of KEYS) {
    const [name, read] = FIELDS[k];
    const x = read(v[k]);
    if (x !== undefined) out[name] = x;
  }
  return out;
}

/**
 * Keeps this page's viewer preferences and the daemon's the same. The daemon's win over what the
 * browser had kept, except a change made on this page that it hasn't heard yet. A browser's own
 * earlier preferences go up once, for what the daemon never saved; a new browser's defaults never do.
 */
export class ViewerSync {
  /** What the daemon has, as this page holds it. For what it never saved: this page's own value,
   * so only a change to it is sent. */
  private known: ViewerPrefs;
  /** The daemon keeps viewer preferences (an older one doesn't say). */
  private kept = false;

  constructor(local: Viewer) {
    this.known = toWire(local);
  }

  /** The daemon's preferences (a hello, or `prefs_changed`): what this page shows from now on. */
  heard(server: ViewerPrefs | undefined, local: Viewer): Viewer {
    this.kept = server !== undefined;
    if (!server) return local;
    const mine = toWire(local);
    const show = { ...local } as Record<string, unknown>;
    const known = { ...this.known } as Record<string, unknown>;
    for (const k of KEYS) {
      const [name, read] = FIELDS[k];
      const theirs = read(server[name]);
      if (theirs === undefined) continue;
      const edited = !same(mine[name], known[name]);
      known[name] = theirs;
      if (!edited && !same(mine[name], theirs)) show[k] = theirs;
    }
    this.known = known;
    return show as unknown as Viewer;
  }

  /** On a hello: this browser's earlier preferences, for all the daemon never saved. Null unless
   * one of those isn't just the default. */
  seed(server: ViewerPrefs | undefined, local: Viewer): ViewerPrefs | null {
    if (!server) return null;
    const mine = toWire(local);
    const missing = Object.entries(mine).filter(([name]) => server[name as keyof ViewerPrefs] === undefined);
    const defaults = toWire(defaultViewer) as Record<string, unknown>;
    return missing.some(([name, v]) => !same(v, defaults[name])) ? Object.fromEntries(missing) : null;
  }

  /** Changes made on this page that the daemon hasn't heard (null: none). */
  changes(local: Viewer): ViewerPrefs | null {
    if (!this.kept) return null;
    const known = this.known as Record<string, unknown>;
    const out = Object.entries(toWire(local)).filter(([name, v]) => !same(v, known[name]));
    return out.length ? Object.fromEntries(out) : null;
  }

  /** The daemon refused `change`: it stays in this browser and isn't sent again. */
  refused(change: ViewerPrefs) {
    this.known = { ...this.known, ...change };
  }
}
