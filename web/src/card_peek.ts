// A peek over a question or PR card (docs/UI.md "Links on a card"): a Muster link clicked on a
// card shows what it names inside the card's own tab, over the card, instead of taking the
// window to it. Nothing here selects a channel, a tab or a group, focuses a terminal or types
// anything; "Open as a tab" (`openPeekAsTab`) is the one way on to the thing itself, and it does
// what a link does elsewhere (`showLink`). Links in a terminal or a note keep `showLink`.
//
// One peek per card tab (Questions, PRs to merge), keyed by that tab. What it shows:
// - a panel: the live panel, drawn over the peek's slot (panels/placement.ts `peekSlots`); one in
//   another window is moved to this one first, as `gotoPanel` does (its channel stays its own);
// - a note: its text, read-only;
// - a session's tab or an agent's: the terminal's recent output, read-only (`peekOutput`).
// A link to something gone says so in the same short message as anywhere, and opens no peek.
import { signal } from "@preact/signals";
import { followLink, type MusterLink } from "./links.ts";
import { rpc } from "./rpc.ts";
import { activeChannelId, agents, channelById, movePanel, panels, sessions, setPanelPeekOnly, tabChannel, toast, windowId, windowsSupported } from "./state.ts";
import { noteTab } from "./layout/tree.ts";
import { knowNote, notes } from "./notes.ts";
import * as terms from "./terms.ts";
import { showLink } from "./actions.ts";
import type { Note } from "./types.ts";

export type PeekWhat =
  | { kind: "panel"; id: number; borrowedFrom?: number | null }
  | { kind: "note"; id: number }
  | { kind: "session"; id: number; agent?: string };

export interface Peek {
  /** The card's tab (QUESTIONS_TAB or PRS_TAB). */
  tab: number;
  /** The card's number as it shows on the card ("Q339", "#245"). */
  card: string;
  what: PeekWhat;
  /** What "Open as a tab" follows. */
  link: MusterLink;
  /** Gets the keyboard back when the peek closes. */
  opener: HTMLElement | null;
}

export const cardPeeks = signal<ReadonlyMap<number, Peek>>(new Map());

const errText = (e: unknown) => (e instanceof Error ? e.message : String(e));

function set(tab: number, peek: Peek | null) {
  const next = new Map(cardPeeks.peek());
  if (peek) next.set(tab, peek);
  else next.delete(tab);
  cardPeeks.value = next;
}

/** Show `link` in a peek over the card in tab `tab`. False when it names something gone (the
 * short message is shown instead). */
export function peekLink(link: MusterLink, tab: number, card: string, opener: HTMLElement | null): boolean {
  let what: PeekWhat | null = null;
  const shown = followLink(link, {
    hasNote: (id) => notes.value.has(id),
    hasPanel: (id) => panels.value.get(id)?.closed === false,
    hasSession: (id) => sessions.value.has(id),
    agent: (name) => {
      const a = agents.value.find((x) => x.name.toLowerCase() === name.toLowerCase());
      return a ? { name: a.name, session: a.session_id } : null;
    },
    gotoNote: (id) => { what = { kind: "note", id }; },
    gotoPanel: (id) => { what = { kind: "panel", id }; },
    gotoSession: (id) => { what = { kind: "session", id, ...(link.kind === "agent" ? { agent: link.name } : {}) }; },
    notify: (text) => toast("info", text, 5000),
  });
  if (!shown || !what) return false;
  openPeek({ tab, card, what, link, opener });
  return true;
}

/** The live panel has one frame, even when both card tabs are visible. */
export function panelPeek(id: number) {
  return [...cardPeeks.peek().values()].find((p) => p.what.kind === "panel" && p.what.id === id);
}

function openPeek(peek: Peek) {
  closePeek(peek.tab, false);
  if (peek.what.kind === "panel") {
    const previous = panelPeek(peek.what.id);
    if (previous && previous.tab !== peek.tab) closePeek(previous.tab, false);
  }
  set(peek.tab, peek);
  const what = peek.what;
  if (what.kind === "panel") queuePanelMove(what.id, async () => {
    if (panelPeek(what.id) === peek) await bringPanel(what);
  });
  if (peek.what.kind === "note") void readNote(peek.what.id, peek);
}

/** Back to the card: the keyboard returns to the link that opened the peek. */
export function closePeek(tab: number, refocus = true) {
  const peek = cardPeeks.peek().get(tab);
  if (!peek) return;
  set(tab, null);
  const what = peek.what;
  if (what.kind === "panel") queuePanelMove(what.id, async () => {
    if (what.borrowedFrom === undefined) return;
    try {
      const p = panels.peek().get(what.id);
      if (what.borrowedFrom !== null && p && p.window_id === windowId.peek()) {
        await movePanel(what.id, what.borrowedFrom, true);
      }
    } catch (e) {
      if (panels.peek().has(what.id)) toast("info", `Couldn't return the panel to its window: ${errText(e)}`);
    } finally {
      // A missing source window leaves the panel as a regular tab here.
      setPanelPeekOnly(what.id, false);
    }
  });
  if (refocus) {
    requestAnimationFrame(() => {
      if (peek.opener?.isConnected) peek.opener.focus({ preventScroll: true });
    });
  }
}

/** "Open as a tab": what a link does anywhere else (it may switch the channel). */
export function openPeekAsTab(tab: number) {
  const peek = cardPeeks.peek().get(tab);
  if (!peek) return;
  // The explicit open takes ownership here. gotoPanel waits for a borrow already in flight
  // and exposes the tab in the group chosen by showLink.
  set(tab, null);
  showLink(peek.link, tab);
}

// Back, a new peek or ordinary navigation can arrive before the previous move replies.
const panelMoves = new Map<number, Promise<void>>();
function queuePanelMove(id: number, run: () => Promise<void>) {
  const next = (panelMoves.get(id) ?? Promise.resolve()).then(run).finally(() => {
    if (panelMoves.get(id) === next) panelMoves.delete(id);
  });
  panelMoves.set(id, next);
}

export function endPanelPeek(id: number) {
  const peek = panelPeek(id);
  if (peek) closePeek(peek.tab, false);
  return panelMoves.get(id);
}

/** A panel shows only in its own window: one elsewhere comes here first (its channel is kept). */
async function bringPanel(what: Extract<PeekWhat, { kind: "panel" }>) {
  const id = what.id;
  const p = panels.value.get(id);
  const here = windowId.value;
  if (!p || here === null || !windowsSupported.peek() || p.window_id === here) return;
  setPanelPeekOnly(id, true);
  try {
    await movePanel(id, here, true);
    what.borrowedFrom = p.window_id;
  } catch (e) {
    setPanelPeekOnly(id, false);
    const peek = panelPeek(id);
    if (peek?.what === what) {
      closePeek(peek.tab);
      toast("error", `Couldn't show the panel here: ${errText(e)}`);
    }
  }
}

/** A note this window knows only by its title is read once. */
async function readNote(id: number, peek: Peek) {
  if (notes.value.get(id)?.body !== undefined) return;
  try {
    const note = await rpc.call<Note>("note.get", { id });
    if (notes.peek().has(id)) knowNote(note);
  } catch (e) {
    if (cardPeeks.peek().get(peek.tab) !== peek) return;
    closePeek(peek.tab);
    toast("error", `Couldn't read the note: ${errText(e)}`);
  }
}

/** Rows a peek shows of a terminal. */
export const PEEK_LINES = 200;

/** The session's recent output as text: from its terminal when this window has one, else from
 * the backend (`session.output`, what the MCP tool `get_recent_output` reads). */
export async function peekOutput(sid: number): Promise<string> {
  // A detached xterm can stay cached for five minutes after its stream stops.
  const t = terms.attachedSids().includes(sid) ? terms.terminal(sid) : null;
  if (t) {
    const b = t.buffer.active;
    const out: string[] = [];
    for (let i = Math.max(0, b.length - PEEK_LINES); i < b.length; i++) out.push(b.getLine(i)?.translateToString(true) ?? "");
    while (out.length && !out[out.length - 1].trim()) out.pop();
    return out.join("\n");
  }
  const r = await rpc.call<{ lines: string[] }>("session.output", { id: sid, lines: PEEK_LINES });
  return r.lines.join("\n");
}

/** The peek's header: what it shows, and where "Open as a tab" goes. */
export function peekHead(peek: Peek): { title: string; kind: string; open: string } {
  const w = peek.what;
  let title = "", kind = "", channel: number | null | undefined = null;
  if (w.kind === "panel") {
    const p = panels.value.get(w.id);
    title = p?.title ?? `Panel ${w.id}`;
    kind = "Panel";
    channel = p?.channel_id;
  } else if (w.kind === "note") {
    const n = notes.value.get(w.id);
    title = n?.title || "Untitled note";
    kind = "Note";
    channel = n?.channel_id ?? tabChannel(noteTab(w.id));
  } else {
    const s = sessions.value.get(w.id);
    title = w.agent ?? s?.name ?? `Tab ${w.id}`;
    kind = w.agent ? "Agent's tab, read-only" : "Tab, read-only";
    channel = s?.channel_id;
  }
  const destination = channel === 0 ? "unfiled note tabs" : channelById.value.get(channel ?? -1)?.name;
  const open = destination && channel !== activeChannelId.value ? `Open in ${destination}` : "Open as a tab";
  return { title, kind, open };
}
