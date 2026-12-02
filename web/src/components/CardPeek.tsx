// The peek over a question or PR card (card_peek.ts, docs/UI.md "Links on a card"): the same
// header for everything ("‹ Back to Q339", what it shows, "Open as a tab" on the right), then
// the live panel, the note's text or the terminal's recent output, read-only. Esc and Back return
// to the card as it was (the card stays mounted underneath, so its scroll, chosen options and typed
// answer are kept).
import { createContext } from "preact";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { cardPeeks, closePeek, openPeekAsTab, type Peek, peekHead, peekOutput } from "../card_peek.ts";
import { notes } from "../notes.ts";
import { panels, sessions } from "../state.ts";
import { peekSlots, slotsChanged } from "../panels/placement.ts";
import { QUESTIONS_TAB } from "../layout/tree.ts";

/** The card a link sits on: its tab, and its number as the card shows it. */
export const CardCtx = createContext<{ tab: number; card: string }>({ tab: QUESTIONS_TAB, card: "" });

/** How often a terminal's peek reads its output again. */
const OUTPUT_EVERY_MS = 2000;

/** The peek over tab `tab`'s card, if one is open. */
export function CardPeek({ tab }: { tab: number }) {
  const peek = cardPeeks.value.get(tab);
  if (!peek) return null;
  return <PeekView key={`${peek.what.kind}:${peek.what.id}`} peek={peek} />;
}

function PeekView({ peek }: { peek: Peek }) {
  const back = useRef<HTMLButtonElement>(null);
  const head = peekHead(peek);
  // The keyboard goes to Back, so Esc and Enter work at once.
  useLayoutEffect(() => back.current?.focus({ preventScroll: true }), []);
  const w = peek.what;
  return (
    <section class="card-peek" role="region" aria-label={`${head.kind}: ${head.title}`}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        closePeek(peek.tab);
      }}>
      <header class="peek-head">
        <button type="button" class="peek-back" ref={back} onClick={() => closePeek(peek.tab)}
          data-tip="Back to the card" data-keys="Esc">
          ‹ Back to {peek.card}
        </button>
        <span class="peek-what">
          <span class="peek-title">{head.title}</span>
          <span class="peek-kind">{head.kind}</span>
        </span>
        <button type="button" class="qv-btn peek-open" onClick={() => openPeekAsTab(peek.tab)}>{head.open}</button>
      </header>
      <div class="peek-body">
        {w.kind === "panel" && (panels.value.has(w.id) ? <PeekPanel id={w.id} /> : <div class="peek-gone">This panel was closed.</div>)}
        {w.kind === "note" && <PeekNote id={w.id} />}
        {w.kind === "session" && <PeekTerminal sid={w.id} />}
      </div>
    </section>
  );
}

/** The live panel: it draws over this slot while the peek is open, then goes back to its own. */
function PeekPanel({ id }: { id: number }) {
  const ref = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const el = ref.current!;
    peekSlots.set(id, el);
    slotsChanged.value++;
    return () => {
      if (peekSlots.get(id) === el) peekSlots.delete(id);
      slotsChanged.value++;
    };
  }, [id]);
  return <div class="peek-slot" ref={ref} data-peek-slot={id} />;
}

function PeekNote({ id }: { id: number }) {
  const n = notes.value.get(id);
  if (!n) return <div class="peek-gone">This note was deleted.</div>;
  if (n.body === undefined) return <div class="peek-gone">Reading the note…</div>;
  return (
    <div class="peek-note" tabIndex={0} aria-label={`${n.title || "Untitled note"}, read-only`}>
      {n.body || <span class="peek-empty">This note is empty.</span>}
    </div>
  );
}

function PeekTerminal({ sid }: { sid: number }) {
  const ref = useRef<HTMLPreElement>(null);
  const [text, setText] = useState<string | null>(null);
  const [error, setError] = useState("");
  const alive = sessions.value.has(sid);
  useEffect(() => {
    if (!alive) return;
    let stop = false;
    let timer: number;
    const read = async () => {
      try {
        const next = await peekOutput(sid);
        if (!stop) {
          setText(next);
          setError("");
        }
      } catch (e) {
        if (!stop) setError(e instanceof Error ? e.message : String(e));
      }
      if (!stop) timer = setTimeout(read, OUTPUT_EVERY_MS);
    };
    void read();
    return () => {
      stop = true;
      clearTimeout(timer);
    };
  }, [sid, alive]);
  // Pinned to the newest line, unless the human scrolled up to read.
  const pinned = useRef(true);
  useLayoutEffect(() => {
    const el = ref.current;
    if (el && pinned.current) el.scrollTop = el.scrollHeight;
  }, [text]);
  if (!alive) return <div class="peek-gone">This tab was closed.</div>;
  if (error && text === null) return <div class="peek-gone">Couldn't read this tab: {error}</div>;
  if (text === null) return <div class="peek-gone">Reading the tab…</div>;
  return (
    <pre class="peek-term" ref={ref} tabIndex={0} aria-label="The tab's recent output, read-only"
      onScroll={(e) => {
        const el = e.currentTarget;
        pinned.current = el.scrollHeight - el.scrollTop - el.clientHeight < 8;
      }}>
      {text || <span class="peek-empty">Nothing printed yet.</span>}
    </pre>
  );
}
