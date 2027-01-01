// The Blocked log (docs/UI.md "Blocked log"): what guards, card-writer and Muster's messaging limits
// stopped (docs/PROTOCOL.md "Blocked work"). The log's logic and its words. blocked.ts connects it to
// the backend, components/BlockedLog.tsx draws it.
import { batch, computed, signal } from "@preact/signals";
import { ago } from "./agents.ts";
import { clock, dayLabel } from "./ended.ts";
import type { BlockedEvent, BlockedKind, BlockedList } from "./types.ts";
import { basename } from "./model.ts";

export type KindFilter = BlockedKind | "all";

export const KIND_FILTERS: { kind: KindFilter; label: string }[] = [
  { kind: "all", label: "All" },
  { kind: "guard_denied", label: "Guard" },
  { kind: "card_bounced", label: "Card bounced" },
  { kind: "mcp_refused", label: "MCP" },
];
/** The most rows one listing returns, and one dismissal names (src/blocked.rs `LIST_MAX`). */
export const BLOCKED_MAX = 500;

export const kindLabel = (kind: BlockedKind) => KIND_FILTERS.find((f) => f.kind === kind)?.label ?? kind;
export const isOpen = (e: BlockedEvent) => e.resolved_at === null && e.dismissed_at === null;

/** Who was stopped: the agent or session, else the folder a guard's log named. */
export function whoLabel(e: BlockedEvent): string {
  if (e.agent_name) return e.agent_name;
  if (e.session_id !== null) return `Session ${e.session_id}`;
  const folder = e.details.dir && basename(e.details.dir);
  return folder ? `An agent in ${folder}` : "Unknown agent";
}

/** What it was about, if known: "Q7", "P4 · acme/demo#12", "relay". */
export function targetLabel(e: BlockedEvent): string | null {
  const parts = [e.details.label, e.target].filter((s): s is string => !!s);
  return parts.length ? [...new Set(parts)].join(" · ") : null;
}

/** "5m ago" within a day, else "Yesterday, 14:02" or "21 Nov, 14:02". */
export function whenLabel(at: number, now: number): string {
  if (now - at >= 86_400_000) return `${dayLabel(at, now)}, ${clock(at)}`;
  const past = ago(at, now);
  return past === "now" ? "just now" : `${past} ago`;
}

/** How a row that is no longer open ended. A returned card is over once its poster withdrew it or got
 * another one of its kind through, and the ledger doesn't say which. */
export function endLabel(e: BlockedEvent): string | null {
  if (e.resolved_at !== null) return e.kind === "card_bounced" ? "Resolved" : "Got through";
  return e.dismissed_at !== null ? "Dismissed" : null;
}

const CHAIN: Record<string, string> = {
  human: "a chain you started", lead: "scheduled work a lead agent passed on", schedule: "a chain a schedule started",
  webhook: "a chain a trigger started",
};

/** The facts under a reason: what the refused card said, its folder, the message chain it ended. */
export function factsOf(e: BlockedEvent, tildify: (path: string) => string = (p) => p): string[] {
  const { card, dir, hop } = e.details;
  return [
    card ? `Card: ${card}` : null,
    dir ? tildify(dir) : null,
    hop ? `Message ${hop.hop} of ${CHAIN[hop.origin] ?? "a chain an add-on started"}` : null,
  ].filter((s): s is string => s !== null);
}

/** What the empty list says. */
export function emptyText(kind: KindFilter, all: boolean): { title: string; note: string } {
  if (all) return { title: `No ${ROWS[kind]} yet`, note: EXPLAIN[kind] };
  return {
    title: kind === "all" ? "All clear" : `No open ${ROWS[kind]}`,
    note: "Switch from Open to All to see what was resolved or dismissed.",
  };
}
const ROWS: Record<KindFilter, string> = {
  all: "entries", guard_denied: "guard refusals", card_bounced: "returned cards", mcp_refused: "MCP refusals",
};
const EXPLAIN: Record<KindFilter, string> = {
  all: "Refused tool calls, returned cards and stopped messages are listed here.",
  guard_denied: "Tool calls a guard refused are listed here.",
  card_bounced: "Cards that card-writer sent back to their agent are listed here.",
  mcp_refused: "Messages and calls that Muster's own limits stopped are listed here.",
};

type Call = (method: string, params: unknown) => Promise<unknown>;
const words = (e: unknown) => e instanceof Error ? e.message : String(e);

export class BlockedLog {
  /** The backend keeps the ledger (its hello has the count). */
  readonly supported = signal(false);
  /** Open rows of every kind: the badge. */
  readonly openCount = signal(0);
  /** Goes up whenever the ledger may have changed: an open log loads again. */
  readonly revision = signal(0);
  readonly kind = signal<KindFilter>("all");
  /** Also what was resolved or dismissed. */
  readonly all = signal(false);
  readonly loadError = signal<string | null>(null);
  readonly dismissError = signal<string | null>(null);
  /** The newest listing, and the revision it was asked for at. */
  private readonly loaded = signal<{ kind: KindFilter; all: boolean; revision: number; events: BlockedEvent[] } | null>(null);
  /** Being dismissed now, and since when: shown as done until the backend says otherwise. */
  private readonly leaving = signal<ReadonlyMap<number, number>>(new Map());
  /** The newest listing asked for. An older one that answers later is dropped. */
  private asked = 0;
  /** The connection that told the count last. */
  private toldOn = 0;

  /** The rows on screen. After a filter change, those already here that match, until the reply. */
  readonly rows = computed<BlockedEvent[]>(() => {
    const kind = this.kind.value, all = this.all.value, leaving = this.leaving.value;
    return (this.loaded.value?.events ?? [])
      .map((e) => isOpen(e) && leaving.has(e.id) ? { ...e, dismissed_at: leaving.get(e.id)! } : e)
      .filter((e) => (kind === "all" || e.kind === kind) && (all || isOpen(e)));
  });
  /** The rows on screen may not be the whole truth: they are of another filter or from before the last
   * change, or the backend hasn't confirmed a dismissal. Nobody may be told that the log is empty. */
  readonly loading = computed(() => {
    const loaded = this.loaded.value;
    return !loaded || loaded.kind !== this.kind.value || loaded.all !== this.all.value ||
      loaded.revision !== this.revision.value || this.leaving.value.size > 0;
  });
  /** Older rows were left out. */
  readonly cut = computed(() => (this.loaded.value?.events.length ?? 0) >= BLOCKED_MAX);

  constructor(private call: Call, private now: () => number = Date.now) {}

  /** `count` is missing from an older backend's hello. A change told on the same `connection` is newer:
   * the backend read `count` first, or it tells what came after as well. */
  hello(count: number | undefined, connection: number) {
    batch(() => {
      this.supported.value = typeof count === "number";
      if (this.toldOn !== connection || count === undefined) this.openCount.value = count ?? 0;
      // The connection may have been lost after the backend dismissed them: the reload shows it.
      this.dismissError.value = null;
      this.revision.value++;
    });
  }

  /** `blocked_changed`: something was stopped, got through or was dismissed. */
  changed(count: number, connection: number) {
    this.toldOn = connection;
    batch(() => {
      this.openCount.value = count;
      this.revision.value++;
    });
  }

  /** The log opens on every kind of open row. What it had when it was last open is old by now. */
  open() {
    batch(() => {
      this.revision.value++;
      this.kind.value = "all";
      this.all.value = false;
      this.dismissError.value = null;
    });
  }

  async load() {
    const turn = ++this.asked, revision = this.revision.peek();
    const kind = this.kind.peek(), all = this.all.peek();
    try {
      const r = await this.call("blocked.list", {
        ...(kind === "all" ? {} : { kind }), open_only: !all, limit: BLOCKED_MAX,
      }) as BlockedList;
      if (turn !== this.asked) return;
      batch(() => {
        this.loaded.value = { kind, all, revision, events: r.events };
        this.loadError.value = null;
        this.count(r.open_count, revision);
      });
    } catch (e) {
      if (turn === this.asked) this.loadError.value = words(e);
    }
  }

  /** Dismiss the row `id`, if it is still open. */
  dismiss(id: number) {
    return this.put(this.rows.peek().filter((e) => e.id === id && isOpen(e)));
  }

  /** Dismiss every open row on screen: the chosen kind only. */
  dismissShown() {
    return this.put(this.rows.peek().filter(isOpen));
  }

  private async put(rows: BlockedEvent[]) {
    const ids = rows.slice(0, BLOCKED_MAX).map((e) => e.id);
    if (!ids.length) return;
    const at = this.now(), revision = this.revision.peek();
    batch(() => {
      this.dismissError.value = null;
      this.leaving.value = new Map([...this.leaving.peek(), ...ids.map((id) => [id, at] as const)]);
    });
    try {
      const r = await this.call("blocked.dismiss", { ids }) as { dismissed: number; open_count: number };
      batch(() => {
        const gone = new Set(ids), loaded = this.loaded.peek();
        // Listings asked for before this still have them open.
        this.asked++;
        if (loaded) {
          this.loaded.value = {
            ...loaded, events: loaded.events.map((e) => gone.has(e.id) && isOpen(e) ? { ...e, dismissed_at: at } : e),
          };
        }
        this.release(ids);
        this.count(r.open_count, revision);
        this.revision.value++;
      });
    } catch (e) {
      batch(() => {
        this.release(ids);
        this.dismissError.value = words(e);
      });
    }
  }

  private release(ids: number[]) {
    const left = new Map(this.leaving.peek());
    for (const id of ids) left.delete(id);
    this.leaving.value = left;
  }

  /** A reply's count is older than any count told since its request (`revision`). */
  private count(open: number, revision: number) {
    if (this.revision.peek() === revision) this.openCount.value = open;
  }
}
