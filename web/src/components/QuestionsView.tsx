import { QuestionClip, SlideStack, useQuestionPictures } from "./QuestionMedia.tsx";
import { PictureViewer } from "./PictureViewer.tsx";
import { RewriteLine, RewriteDetails } from "./CardRewrite.tsx";
// The Questions tab (docs/UI.md "Questions"): the open questions agents asked the human,
// holding-up-work first, beside the question shown whole (a comparison matrix when supplied, context, example, pictures, lettered
// options with the asker's pick, the human's own words, what happens if nobody answers). Send
// gives the answer; it goes after a few seconds and can be taken back until the asker has read it.
// "Answered" lists the recent answers with how each reached its asker. Below 760 px wide the list
// and the question take turns.
//
// Left for later steps (docs/UI.md): the key sheet and one-key answers, Later and Skip, the
// product and age filters, find, one question at a time, pasting a picture into an answer.
import { signal } from "@preact/signals";
import { createContext, Fragment, type ComponentChildren } from "preact";
import { useContext, useId, useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import {
  afterAnswer, ageText, answeredQuestions, blockers, choose, clockText, dismissQuestions, type Draft, draftFor, drafts, hasOptionMedia, HOLD_SECONDS, howText,
  matrixLetters, notDelivered, openQuestions, pickedText, questions, questionsFilter, readyToSend, refreshQuestion, selectedQuestion,
  progressLabel, sendAnswer, sendsText, setDraft, typeWords, undoAnswer, whatHappened, whoText,
} from "../questions.ts";
import type { ComparisonCell, PictureFocus, Question, QuestionChoice } from "../types.ts";
import { agents, agentsLoaded, dismissToastKey, focusedGroup, focusedTabId, sessions, shownAlone, toast } from "../state.ts";
import { isAsleep } from "../agents.ts";
import { wakeCold } from "../cache.ts";
import { cardTab, QUESTIONS_TAB } from "../layout/tree.ts";
import { cardPeeks, closePeek, peekLink } from "../card_peek.ts";
import { CardCtx, CardPeek } from "./CardPeek.tsx";
import { cx } from "../util.ts";
import { allItems, fetchItem, withCardWriter } from "../cards.ts";
import { openActionsTab, openQuestionsTab } from "../actions.ts";
import { markdownLinks, parseMusterLink, type TextPart, webAddress } from "../links.ts";

/** Below this width the list and the question take turns (the phone layout of the mock). */
const NARROW_PX = 760;

function useNow(ms = 30_000): number {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), ms);
    return () => clearInterval(t);
  }, [ms]);
  return now;
}

const errText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** The "sent, Undo" toast of each question, one per answer given (a new answer gets its own). */
const sentToasts = new Map<number, string>();
function dismissSentToast(id: number) {
  const key = sentToasts.get(id);
  if (key) dismissToastKey(key);
  sentToasts.delete(id);
}

/** After the page changed under the keyboard (Send, Undo): back to its top, focus on its question. */
function showPageTop() {
  requestAnimationFrame(() => {
    const page = document.querySelector<HTMLElement>(".questions-view .qv-page");
    page?.scrollTo(0, 0);
    page?.querySelector<HTMLElement>(".qv-q")?.focus({ preventScroll: true });
  });
}

/** The asker's session as this window has it now: a named agent's current one, else the one that asked. */
function askerSession(q: Question) {
  const agent = q.asker.agent_id != null ? agents.value.find((a) => a.id === q.asker.agent_id) : undefined;
  const sid = agent?.session_id ?? q.asker_now?.session_id ?? q.asker.session_id;
  // A named asker this window no longer lists (once the list is loaded) was removed.
  const gone = q.asker.agent_id != null && agentsLoaded.value && !agent;
  return { agent, gone, session: sid != null ? sessions.value.get(sid) : undefined };
}

export function QuestionsView() {
  const ref = useRef<HTMLDivElement>(null);
  const [narrow, setNarrow] = useState(false);
  /** Narrow: the question is shown instead of the list. */
  const [paging, setPaging] = useState(false);
  const [dismissingAll, setDismissingAll] = useState(false);
  const [zoom, setZoom] = useState<{
    questionId: number; answeredAt?: number; index: number; opener: HTMLButtonElement;
  } | null>(null);
  const now = useNow();

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const ro = new ResizeObserver(() => setNarrow(el.clientWidth < NARROW_PX));
    ro.observe(el);
    setNarrow(el.clientWidth < NARROW_PX);
    return () => ro.disconnect();
  }, []);

  const filter = questionsFilter.value;
  const open = openQuestions.value;
  const answered = answeredQuestions.value;
  const failedIds = answered.filter((q) => notDelivered(q.answer?.delivery)).map((q) => q.id);
  const list = filter === "open" ? open : answered;
  // An automatically displayed card can move down the list while its picture is open.
  const chosenId = zoom?.questionId ?? selectedQuestion.value;
  const chosen = chosenId === null ? undefined : questions.value.get(chosenId);
  const available = chosen && chosen.status !== "withdrawn" && (!zoom || chosen.answer?.at === zoom.answeredAt);
  const current = available ? chosen : list[0];
  // A peek belongs to the card it was opened from: another card shown closes it.
  const peeking = cardPeeks.value.has(QUESTIONS_TAB);
  useLayoutEffect(() => () => closePeek(QUESTIONS_TAB, false), [current?.id]);

  const pageKey = `${current?.id}/${current?.answer?.at ?? "open"}`;
  const images = useQuestionPictures(current?.id, 0, current?.pictures?.length ?? 0);
  const items = current?.pictures?.map((p, i) => ({ ...p, ...images[i] })) ?? [];
  const viewing = zoom && available && items[zoom.index] && focusedTabId.value === QUESTIONS_TAB &&
    (!shownAlone.value || shownAlone.value === focusedGroup.value?.id) ? zoom : null;
  const closePicture = () => {
    setZoom(null);
    // Wait for the new card to render and lose inert. A group shortcut owns its new pane's focus.
    requestAnimationFrame(() => {
      const root = ref.current;
      if (!root?.getClientRects().length || focusedTabId.peek() !== QUESTIONS_TAB) return;
      if (zoom?.opener.isConnected) zoom.opener.focus();
      else {
        const heading = root.querySelector<HTMLElement>(".qv-q");
        const target = heading?.getClientRects().length ? heading : root.querySelector<HTMLElement>(".qv-row.sel");
        (target ?? root).focus({ preventScroll: true });
      }
    });
  };
  useLayoutEffect(() => {
    if (zoom && !viewing) {
      if (!available && selectedQuestion.peek() === zoom.questionId) selectedQuestion.value = null;
      closePicture();
    }
  }, [zoom, viewing]);

  const pick = (q: Question) => {
    selectedQuestion.value = q.id;
    if (narrow) setPaging(true);
    requestAnimationFrame(() => ref.current?.querySelector(".qv-page")?.scrollTo(0, 0));
  };
  const showFilter = (f: "open" | "answered") => {
    questionsFilter.value = f;
    const first = (f === "open" ? open : answered)[0];
    selectedQuestion.value = first?.id ?? null;
    setPaging(false);
  };

  return (
    <div class={cx("questions-view", narrow && "narrow", narrow && paging && "paging")} ref={ref} tabIndex={-1}
      aria-label="Questions">
      <div class="qv-bar" role="toolbar" aria-label="Which questions" inert={!!viewing}>
        <h1>Questions</h1>
        <button type="button" class={cx("qv-chip", filter === "open" && "on")} aria-pressed={filter === "open"}
          onClick={() => showFilter("open")}>
          Open <span class="qv-n">{open.length}</span>
        </button>
        <button type="button" class={cx("qv-chip", filter === "answered" && "on")} aria-pressed={filter === "answered"}
          onClick={() => showFilter("answered")}>
          Answered <span class="qv-n">{answered.length}</span>
        </button>
        {failedIds.length > 0 && (
          <button type="button" class="qv-chip qv-bar-dismiss" disabled={dismissingAll}
            onClick={async () => { setDismissingAll(true); await dismissAll(failedIds); setDismissingAll(false); }}>
            Dismiss {failedIds.length} not delivered
          </button>
        )}
      </div>
      <div class="qv-body" inert={!!viewing}>
        <QuestionList list={list} filter={filter} current={current} now={now} onPick={pick} />
        <div class="qv-stage">
          {/* Under a peek the card stays as it was (scroll, choices, typed answer), out of reach. */}
          <div class="qv-page" inert={peeking}>
            {current
              ? (
                <CardCtx.Provider value={{ tab: QUESTIONS_TAB, card: current.number }}>
                  <QuestionPage key={pageKey} q={current} now={now} narrow={narrow} onBack={() => setPaging(false)}>
                    <Pictures items={items} matrix={!!current.changes?.length} onOpen={(index, opener) =>
                      setZoom({ questionId: current.id, answeredAt: current.answer?.at, index, opener })} />
                  </QuestionPage>
                </CardCtx.Provider>
              )
              : (
                <div class="qv-empty qv-empty-page">
                  {filter === "open"
                    ? "No open questions. When an agent needs you, its question shows here, and the agent carries on meanwhile."
                    : "Nothing answered yet."}
                </div>
              )}
          </div>
          <CardPeek tab={QUESTIONS_TAB} />
        </div>
      </div>
      {viewing && <PictureViewer pictures={items} index={viewing.index} widthControl
        onStep={(dir) => setZoom({ ...viewing, index: (viewing.index + dir + items.length) % items.length })}
        onClose={closePicture} />}
    </div>
  );
}

function QuestionList({ list, filter, current, now, onPick }: {
  list: Question[]; filter: "open" | "answered"; current: Question | undefined; now: number; onPick: (q: Question) => void;
}) {
  const groups: [string, Question[]][] = filter === "open"
    ? [["Holding up work", list.filter((q) => q.holding_up)], ["Can wait", list.filter((q) => !q.holding_up)]]
    : [["", list]];
  const shown = groups.filter(([, qs]) => qs.length);
  return (
    <div class="qv-list" role="list" aria-label={filter === "open" ? "Open questions" : "Answered questions"}>
      {shown.length === 0 && <div class="qv-empty">{filter === "open" ? "Nothing open." : "Nothing answered yet."}</div>}
      {shown.map(([title, qs]) => (
        <div key={title} role="group" aria-label={title || undefined}>
          {title && <div class="qv-grp">{title}</div>}
          {qs.map((q) => (
            <div key={q.id} role="listitem">
            <button type="button" class={cx("qv-row", q.id === current?.id && "sel", q.status === "answered" && "done")}
              aria-current={q.id === current?.id ? "true" : undefined} onClick={() => onPick(q)}>
              <span class="qv-top"><span class="qv-qn">{q.number}</span><span class="qv-ttl">{q.question}</span></span>
              <span class="qv-sub">
                {q.product && <><span>{q.product}</span><span aria-hidden="true">·</span></>}
                <span>{q.asker.label}</span>
                {q.status === "open" && <><span aria-hidden="true">·</span><span>{ageText(now - q.created_at)}</span></>}
                <ProgressBadge q={q} />
                {notDelivered(q.answer?.delivery)
                  ? <span class="qv-tag delivery-failed">Not delivered</span>
                  : q.answer?.delivery.dismissed_at != null
                  ? <span class="qv-tag dismissed">Dismissed</span>
                  : q.answer && (
                    <span class="qv-tag ans">
                      {q.answer.picked.length ? `${q.answer.picked.join(", ")} ✓` : "answered ✓"}
                    </span>
                  )}
              </span>
            </button>
            </div>
          ))}
        </div>
      ))}
    </div>
  );
}

function Pictures({ items, matrix, onOpen }: {
  items: MatrixPicture[]; matrix: boolean; onOpen: (index: number, opener: HTMLButtonElement) => void;
}) {
  if (matrix) {
    const before: MatrixPicture[] = [], after: MatrixPicture[] = [];
    items.forEach((p, i) => {
      const side = p.side ?? (i % 2 === 0 ? "before" : "after");
      (side === "before" ? before : after).push({ ...p, side, open: (opener) => onOpen(i, opener) });
    });
    return <>{Array.from({ length: Math.max(before.length, after.length) }, (_, i) =>
      <MatrixPictures key={i} pair={[before[i], after[i]]} openAllCrops />)}</>;
  }
  return <>{items.map((p, i) => <figure key={i} class="qv-fig">
    {p.src
      ? <button type="button" class="qv-shot" aria-label={`Show full size: ${p.caption}`} data-tip="Full size"
        onClick={(e) => onOpen(i, e.currentTarget)}><img src={p.src} alt={p.caption} onError={p.onError} /></button>
      : <div class="qv-shot-missing">{p.message ? <>{p.message} <button type="button" class="qv-btn" onClick={p.retry}>Retry</button></> : "Loading the picture…"}</div>}
    <figcaption>{p.caption}</figcaption>
  </figure>)}</>;
}

type LinkPart = Exclude<TextPart, string>;

/** Follow a link from a card: a Muster link shows what it names in a peek over the card, in the
 * card's own tab (card_peek.ts: never another channel, tab or terminal); a web link opens in the
 * browser. `opener` gets the keyboard back when the peek closes. */
export function openLink(url: string, card: { tab: number; card: string }, opener: HTMLElement | null) {
  const link = parseMusterLink(url);
  if (link) peekLink(link, card.tab, card.card, opener);
  else globalThis.open(url, "_blank", "noopener,noreferrer");
}

/** The opener of a peek: the control the human used (a link inside an option's button is part
 * of that button). */
const opener = (e: Event) => {
  const el = e.currentTarget as HTMLElement | null;
  return el?.tagName === "BUTTON" ? el : el?.closest<HTMLElement>("button") ?? el;
};

/** The asker's text with its `[label](url)` links clickable (links.ts `markdownLinks`: Muster and
 * http(s) links only; nothing else from Markdown is read, so everything else shows as written).
 * A link is a button, never an `<a href>`: the desktop window's "Open Link" menu would otherwise
 * load the address itself. `inButton`: inside an option's button, where a link can't be a control
 * of its own: it looks like one, a click on it follows it instead of choosing the option, and the
 * keyboard reaches it among the card's links (`optionLinks`). The card it is on (its tab, Questions
 * or PRs to merge, and its number) comes from `CardCtx`: a Muster link peeks over that card. */
export function LinkedText({ text = "", inButton = false }: { text: string; inButton?: boolean }) {
  const parts = markdownLinks(text);
  if (!parts.some((p) => typeof p !== "string")) return <>{text}</>;
  return <>{parts.map((p, i) => (typeof p === "string" ? p : <InlineLink key={i} part={p} inButton={inButton} />))}</>;
}

function InlineLink({ part, inButton }: { part: LinkPart; inButton: boolean }) {
  const card = useContext(CardCtx);
  const follow = (e: Event) => {
    e.preventDefault();
    e.stopPropagation();
    openLink(part.url, card, opener(e));
  };
  return inButton
    ? <span class="qv-inline-link" data-tip={part.url} onClick={follow}>{part.label}</span>
    : (
      <button type="button" class="qv-inline-link" data-tip={part.url} data-tip-focus aria-description={part.url}
        onClick={follow}>
        {part.label}
      </button>
    );
}

/** The links inside the options, once each: a button inside an option's button can't take the
 * keyboard, so they are offered again on a line under the options (not in the sticky footer, which
 * many of them could grow over the answer box). */
function optionLinks(q: Question): { label: string; url: string }[] {
  const seen = new Set<string>();
  const out: { label: string; url: string }[] = [];
  for (const o of q.options) {
    for (const p of markdownLinks([o.text, o.why].filter(Boolean).join("\n"))) {
      if (typeof p === "string" || seen.has(p.url) || (q.links ?? []).some((l) => l.url === p.url)) continue;
      seen.add(p.url);
      out.push({ label: p.label, url: p.url });
    }
  }
  return out;
}

function Head({ q, now, narrow, onBack }: { q: Question; now: number; narrow: boolean; onBack: () => void }) {
  return (
    <>
      {narrow && <button type="button" class="qv-back" onClick={onBack}>‹ Questions</button>}
      <div class="qv-meta">
        <span class="qv-qn">{q.number}</span>
        {q.product && <span class="qv-prod">{q.product}</span>}
        <span class="qv-who">{whoText(q)}</span>
        <span>asked {clockText(q.created_at, now)}{q.status === "open" ? `, ${ageText(now - q.created_at)} ago` : ""}</span>
        {q.holding_up && q.status === "open" && <span class="qv-tag block">Holding up work</span>}
      </div>
      {/* Non-breaking hyphens: a balanced title never breaks "sign-up" across lines. */}
      <h2 class="qv-q" tabIndex={-1}>{q.question.replaceAll("-", "\u2011")}</h2>
      <p class="qv-ctx"><LinkedText text={q.context} /></p>
      <p class="qv-ex"><b>Example</b><LinkedText text={q.example} /></p>
    </>
  );
}

function Details({ q }: { q: Question }) {
  return (
    <details class="qv-details">
      <summary>Details</summary>
        <RewriteDetails card={q} />
      {q.background && <p><b>Background</b><br /><LinkedText text={q.background} /></p>}
      {q.technical && <p><b>Technical</b><br /><LinkedText text={q.technical} /></p>}
      {q.details && <p><LinkedText text={q.details} /></p>}
      {q.changes?.length && <div class="mx-reasons">{q.options.filter((o) => o.why).map((o) =>
        <p key={o.letter}><b>{o.letter}) </b><LinkedText text={o.text} /><br /><LinkedText text={o.why!} /></p>)}</div>}
      <p class="qv-note-head">{q.asker.label}'s note to itself (it comes back with your answer):</p>
      <p><LinkedText text={q.note_to_self} /></p>
      {q.area !== "other" && <p>About: {q.area.replace("_", " ")}</p>}
    </details>
  );
}

function Links({ q }: { q: Question }) {
  const { session } = askerSession(q);
  return (
    <span class="qv-links">
      {(q.links ?? [])
        .filter((l) => parseMusterLink(l.url) || webAddress(l.url))
        .map((l, i) => (
          <button key={i} type="button" class="qv-link" data-tip={l.url} data-tip-focus aria-description={l.url}
            onClick={(e) => openLink(l.url, { tab: QUESTIONS_TAB, card: q.number }, e.currentTarget)}>
            {l.label}
          </button>
        ))}
      {session && (
        <button type="button" class="qv-link"
          onClick={(e) => peekTab(session.id, { tab: QUESTIONS_TAB, card: q.number }, e.currentTarget)}>
          Open {q.asker.label}'s tab
        </button>
      )}
    </span>
  );
}

/** "Open <asker>'s tab": its recent output in a peek over the card ("Open as a tab" goes there). */
export function peekTab(sid: number, card: { tab: number; card: string }, from: HTMLElement) {
  peekLink({ kind: "tab", id: sid }, card.tab, card.card, from);
}

function OptionLinks({ q }: { q: Question }) {
  const list = optionLinks(q);
  if (!list.length) return null;
  return (
    <p class="qv-opt-links">
      In the options:{" "}
      {list.map((l, i) => (
        <span key={l.url}>
          {i > 0 && " · "}
          <InlineLink part={{ label: l.label, url: l.url, muster: parseMusterLink(l.url) }} inButton={false} />
        </span>
      ))}
    </p>
  );
}

export const costSlots = ["time", "money", "usage", "risk"] as const;

function MatrixValue({ value }: { value?: string | ComparisonCell }) {
  if (value == null) return <span class="mx-hole">not on the card</span>;
  if (typeof value === "string") return <LinkedText text={value} />;
  return <>{value.number && <strong class="mx-number"><LinkedText text={value.number} /></strong>}<LinkedText text={value.text} /></>;
}

interface MatrixColumn { key: string; title: ComponentChildren; chosen?: boolean }
const MatrixContext = createContext({ small: false, id: "" });

export function MatrixTable({ columns, subject, small = false, children }: {
  columns: MatrixColumn[]; subject: string; small?: boolean; children: ComponentChildren;
}) {
  const id = useId();
  return (
    <MatrixContext.Provider value={{ small, id }}><table class="mx-table" aria-label={subject}>
      <colgroup>{!small && <col class="mx-gutter" />}{columns.map((c) => <col key={c.key} />)}</colgroup>
      <thead><tr>{!small && <td class="mx-gutter" />}{columns.map((c) => (
        <th scope="col" id={`${id}-${c.key}`} key={c.key} data-column={c.key} class={cx(c.chosen && "mx-chosen")}>{c.title}</th>
      ))}</tr></thead>
      <tbody>
        <MatrixBand count={columns.length} label={subject} />
        {children}
      </tbody>
    </table></MatrixContext.Provider>
  );
}

export function MatrixBand({ count, label, id }: { count: number; label: string; id?: string }) {
  return <tr><th id={id} class="mx-band" colSpan={count + (useContext(MatrixContext).small ? 0 : 1)}><LinkedText text={label} /></th></tr>;
}

export function MatrixRow({ label, columns, values, bandId }: {
  label: string; columns: MatrixColumn[]; values: (ComparisonCell | string | undefined)[]; bandId?: string;
}) {
  const { small, id } = useContext(MatrixContext);
  const labelId = useId();
  return <>
    {small && <tr class="mx-mobile-label"><th id={labelId} colSpan={columns.length}><LinkedText text={label} /></th></tr>}
    <tr>
      {!small && <th id={labelId} scope="row" class="mx-gutter"><LinkedText text={label} /></th>}
      {columns.map((c, i) => <td key={c.key} headers={[`${id}-${c.key}`, bandId, labelId].filter(Boolean).join(" ")} data-column={c.key} class={cx(c.chosen && "mx-chosen")}>
        <MatrixValue value={values[i]} />
      </td>)}
    </tr>
  </>;
}

export interface MatrixPicture {
  retry?: () => void;
  onError?: () => void;
  src?: string; caption: string; side?: "before" | "after"; focus?: PictureFocus; message?: string; stale?: boolean;
  open?: (opener: HTMLButtonElement) => void;
}

/** Keep the focal point in view on load, on resize and when changing scale. */
function Crop({ picture, large, openAllCrops, onPan }: {
  picture: MatrixPicture; large: boolean; openAllCrops: boolean; onPan: (el: HTMLDivElement, positioned?: boolean) => void;
}) {
  const frame = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState<number>();
  useLayoutEffect(() => {
    const el = frame.current;
    if (!el || !width) return;
    const center = () => {
      const { x, y } = picture.focus ?? { x: 50, y: 50 };
      el.scrollLeft = el.scrollWidth * x / 100 - el.clientWidth / 2;
      el.scrollTop = el.scrollHeight * y / 100 - el.clientHeight / 2;
      onPan(el, true);
    };
    center();
    const ro = new ResizeObserver(center);
    ro.observe(el);
    return () => ro.disconnect();
  }, [width, large, picture.focus?.x, picture.focus?.y]);
  const image = <img src={picture.src} onError={picture.onError} alt={picture.caption} style={width ? { width: width * (large ? 2 : 1) } : undefined}
    onLoad={(e) => setWidth(e.currentTarget.naturalWidth)} />;
  return <figure class="mx-figure">
    {picture.src ? <div ref={frame} class={cx("mx-crop", large && "large")} tabIndex={large ? 0 : undefined}
      aria-label={large ? `Scroll picture: ${picture.caption}` : undefined}
      onScroll={(e) => large && onPan(e.currentTarget)}>
      {picture.open && (openAllCrops || (!picture.focus && !large))
        ? <button type="button" aria-label={`Show full size: ${picture.caption}`} onClick={(e) => picture.open?.(e.currentTarget)}>{image}</button>
        : image}
    </div> : <div class="qv-shot-missing">{picture.message ?? "Loading the picture…"}
      {picture.message && picture.retry && <button type="button" class="qv-btn" onClick={picture.retry}>Retry</button>}</div>}
    <figcaption>{picture.side && <b>{picture.side} </b>}{picture.stale && <span class="pm-tag warn">older version </span>}
      {picture.caption}
    </figcaption>
  </figure>;
}

/** One Enlarge button and one scroll position for both sides of a comparison. */
export function MatrixPictures({ pair, columns, openAllCrops = false }: {
  pair: (MatrixPicture | undefined)[]; columns?: MatrixColumn[]; openAllCrops?: boolean;
}) {
  const { small } = useContext(MatrixContext);
  const [large, setLarge] = useState(false);
  const syncing = useRef(new WeakMap<HTMLElement, [number, number]>());
  const onPan = (source: HTMLDivElement, positioned = false) => {
    const last = syncing.current.get(source);
    syncing.current.set(source, [source.scrollLeft, source.scrollTop]);
    if (positioned || !last) return;
    const dx = source.scrollLeft - last[0], dy = source.scrollTop - last[1];
    if (!dx && !dy) return;
    for (const other of source.closest(".mx-pair, tr")?.querySelectorAll<HTMLElement>(".mx-crop") ?? []) {
      if (other === source) continue;
      other.scrollBy(dx, dy);
      syncing.current.set(other, [other.scrollLeft, other.scrollTop]);
    }
  };
  const button = <button type="button" class="qv-btn mx-enlarge" aria-expanded={large} onClick={() => setLarge(!large)}>
    {large ? "Make small" : "Enlarge"}</button>;
  const cells = pair.map((pic, i) => pic ? <Crop key={i} picture={pic} large={large} openAllCrops={openAllCrops} onPan={onPan} /> : null);
  const heading = <span class="mx-pic-head">Pictures{button}</span>;
  if (columns) return <>
    {small && <tr><th colSpan={columns.length} class="mx-band">{heading}</th></tr>}
    <tr>{!small && <th scope="row" class="mx-gutter">{heading}</th>}{cells.map((cell, i) =>
      <td key={i} class={cx(columns[i].chosen && "mx-chosen")}>{cell}</td>)}</tr>
  </>;
  return <section class="mx-picture-block">{heading}<div class="mx-pair">
    {cells.map((cell, i) => <div key={i}>{cell}</div>)}
  </div></section>;
}

export function QuestionMatrix({ q, narrow, shown, picked }: { q: Question; narrow: boolean; shown: string; picked: string[] }) {
  const choices = matrixLetters(q, narrow, shown).map((l) => q.options.find((o) => o.letter === l));
  const columns: MatrixColumn[] = [{ key: "today", title: "Today" }, ...choices.map((o) => ({
    key: o?.letter ?? "after", chosen: o ? picked.includes(o.letter) : true,
    title: o ? <div class="mx-heading">
      <span class="mx-option-head"><span class="qv-letter">{o.letter}</span>{q.pick.includes(o.letter) && <small>{q.asker.label}’s pick</small>}</span>
      <LinkedText text={o.text} />{o.why && <span class="mx-why"><LinkedText text={o.why} /></span>}
    </div> : "After",
  }))];
  const example = q.worked_example;
  const exampleId = useId();
  const row = (label: string, today: string | ComparisonCell | undefined,
    after: (letter: string, o?: QuestionChoice) => string | ComparisonCell | undefined, bandId?: string) => (
    <MatrixRow label={label} columns={columns} bandId={bandId} values={[
      today, ...choices.map((o) => after(o?.letter ?? "after", o)),
    ]} />
  );
  return <MatrixTable small={narrow} columns={columns} subject={q.subject ?? "What changes"}>
    {q.changes?.map((r) => row(r.what, r.today, (l) => r.after[l]))}
    {example && <><MatrixBand id={exampleId} count={columns.length} label={`Example · ${example.case}`} />
      {row("In that case", example.today, (l) => example.after[l], exampleId)}</>}
    {q.options.some(o => o.costs) && <><MatrixBand count={columns.length} label="What it costs" />
      {costSlots.map((k) => row(k[0].toUpperCase() + k.slice(1), "—", (_, o) => o?.costs?.[k]))}</>}
    {q.options.some((o) => o.needs_you) && row("Needs from you", "—", (_, o) => o?.needs_you)}
  </MatrixTable>;
}

function QuestionPage({ q, now, narrow, onBack, children }: {
  q: Question; now: number; narrow: boolean; onBack: () => void; children: ComponentChildren;
}) {
  const matrix = !!q.changes?.length;
  const picked = q.answer?.picked ?? (q.status === "open" ? draftFor(q, drafts.value).pick : []);
  const [preview, setPreview] = useState<string>();
  const shown = preview ?? picked[0] ?? q.pick[0] ?? "a";
  const ref = useRef<HTMLDivElement>(null);
  const [small, setSmall] = useState(narrow);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el || !matrix) return;
    const size = () => setSmall(el.clientWidth < NARROW_PX);
    const ro = new ResizeObserver(size);
    ro.observe(el);
    size();
    return () => ro.disconnect();
  }, [matrix]);
  return (
    <div ref={ref} class={cx("qv-card", matrix && "mx-card", small && matrix && "mx-small")}>
      <RewriteLine card={q} />
      <Head q={q} now={now} narrow={narrow} onBack={onBack} />
      {matrix && <QuestionMatrix q={q} narrow={small} shown={shown} picked={picked} />}
      {children}
      {q.videos?.map((clip, index) => <QuestionClip key={q.id + ":" + index} id={q.id} index={index} clip={clip} />)}
      <Candidates q={q} />
      {q.status === "answered" ? <>
        {matrix && (small || q.options.length > 4) && <div class="mx-switch">{q.options.map((o) =>
          <button key={o.letter} type="button" aria-pressed={shown === o.letter} class="qv-btn" onClick={() => setPreview(o.letter)}>Show {o.letter}</button>)}</div>}
        <Answered q={q} now={now} />
      </> : q.status === "open" && <Answering q={q} now={now} />}
      {(!matrix || q.status === "answered") && <Details q={q} />}
    </div>
  );
}

/** Keep previews in the scrolling page, outside either view's sticky answer controls. */
export function Candidates({ q }: { q: Question }) {
  if (!hasOptionMedia(q)) return null;
  const open = q.status === "open";
  const d = draftFor(q);
  const many = q.kind === "pick_several";
  let picture = q.pictures?.length ?? 0;
  let video = q.videos?.length ?? 0;
  return <>
    {open && <p class="qv-hint">{many ? "Select any number. You can leave notes on any option." : "Choose one or leave notes only."}</p>}
    <div class="qv-candidates" role="group" aria-label="Options">
      {q.options.map((o) => {
        const letter = o.letter;
        const on = (q.answer?.picked ?? (open ? d.pick : [])).includes(letter);
        const start = picture;
        picture += o.pictures?.length ?? 0;
        return <article key={q.id + letter} class={cx("qv-candidate", on && "selected")}>
          <button type="button" class={cx("qv-opt", on && "on")} role={many ? "checkbox" : undefined}
            aria-checked={many ? on : undefined} aria-pressed={many ? undefined : on} disabled={!open}
            onClick={() => setDraft(q.id, choose(q, d, letter))}>
            <span class={cx("qv-box", !many && "round")} aria-hidden="true">{on ? "✓" : ""}</span>
            <span class="qv-letter">{letter}</span>
            <span class="qv-lbl"><LinkedText text={o.text} inButton /></span>
            {q.pick.includes(letter) && <span class="qv-pick">{q.asker.label}’s pick</span>}
          </button>
          {o.why && <div class="qv-why"><LinkedText text={o.why} /></div>}
          {o.video && <QuestionClip id={q.id} index={video++} clip={o.video} />}
          {!!o.pictures?.length && <SlideStack id={q.id} start={start} slides={o.pictures} />}
          {open && <input type="text" maxLength={500} aria-label={`Note on ${letter}`}
            placeholder={`Optional note on ${letter}…`} value={d.option_notes?.[letter] ?? ""}
            onInput={(e) => {
              const current = draftFor(q);
              setDraft(q.id, { ...current, option_notes: { ...current.option_notes, [letter]: e.currentTarget.value } });
            }} />}
        </article>;
      })}
    </div>
    {!q.changes?.length && <OptionLinks q={q} />}
  </>;
}

export function Answering({ q, now, compact=false, onPick }: {
  q: Question; now: number; compact?: boolean; onPick?: (letter: string, selected: boolean) => boolean;
}) {
  const d = draftFor(q, drafts.value);
  const [busy, setBusy] = useState(false);
  const { agent, gone, session } = askerSession(q);
  const asleep = isAsleep(agent, session);
  const cold = session ? wakeCold(session, now) : false;
  // Whether an answer now starts a new conversation is the backend's call (`asker_now`): read it
  // again when the asker rests, wakes, works or goes cold, and every half minute (typing into it,
  // a queued message or a new size report change it too), so the line below stays true.
  useEffect(() => refreshQuestion(q.id), [q.id, session?.state, asleep, cold, now]);
  const after = afterAnswer(q, session, asleep, cold, gone);
  const ready = readyToSend(q, d);
  const many = q.kind === "pick_several";
  const update = (next: Draft) => setDraft(q.id, next);

  const send = async () => {
    if (!ready || busy) return;
    setBusy(true);
    const before = openQuestions.value;
    try {
      const sent = await sendAnswer(q, d);
      // On to the next open one; the last one stays, showing how its answer goes.
      const i = before.findIndex((x) => x.id === q.id);
      const next = before.filter((x) => x.id !== q.id)[Math.min(Math.max(i, 0), before.length - 2)];
      selectedQuestion.value = next?.id ?? q.id;
      showPageTop();
      // Its own toast: its Undo takes back this answer, never one given after it.
      dismissSentToast(q.id);
      const key = `q-sent-${q.id}-${sent.answer?.at ?? Date.now()}`;
      sentToasts.set(q.id, key);
      toast("success", `${q.number} goes to ${sent.asker.label} in ${HOLD_SECONDS} seconds`, 9000, key,
        { label: "Undo", run: () => void undo(sent) });
    } catch (e) {
      toast("error", `Couldn't send the answer to ${q.number}: ${errText(e)}`);
    } finally {
      setBusy(false);
    }
  };

  const matrix = !compact && !!q.changes?.length;
  const fate = (
    <div class="qv-fate">
      <div><span>If you don't answer</span><span><LinkedText text={q.if_no_answer} /></span></div>
      {typeof q.holding_up === "string" && q.holding_up && <div><span>Holding up</span><span><LinkedText text={q.holding_up} /></span></div>}
      <div><span>After you answer</span><span class={cx("qv-dot", after.tone)} aria-live="polite">{after.text}</span></div>
    </div>
  );
  const controls = (
    <>
      {q.options.length > 0 && !hasOptionMedia(q) && (
        <>
          {many && <p class="qv-hint">Tick any number.</p>}
          <div class={cx("qv-opts", many && "many")} role="group" aria-label="Options">
            {q.options.map((o) => {
              const on = d.pick.includes(o.letter);
              const theirs = q.pick.includes(o.letter);
              return (
                <button key={o.letter} type="button" class={cx("qv-opt", on && "on")} role={many ? "checkbox" : undefined}
                  aria-checked={many ? on : undefined} aria-pressed={many ? undefined : on}
                  onClick={() => { if (onPick?.(o.letter, on)) return; update(choose(q, d, o.letter)); }}>
                  <span class="qv-letter" aria-hidden="true">{o.letter}</span>
                  {many && <span class="qv-box" aria-hidden="true">{on ? "✓" : ""}</span>}
                  <span class="qv-txt">
                    <span class="qv-lbl"><LinkedText text={o.text} inButton /></span>
                    {!matrix && o.why && <span class="qv-why"><LinkedText text={o.why} inButton /></span>}
                  </span>
                  {!matrix && theirs && !many && <span class="qv-pick">{compact?"Suggested":q.asker.label+"’s pick"}</span>}
                  {!matrix && theirs && many && <span class="qv-pick">picked by {q.asker.label}</span>}
                </button>
              );
            })}
          </div>
          {!matrix && <OptionLinks q={q} />}
        </>
      )}
      <div class="qv-say">
        <textarea class={cx(q.kind === "own_words" && "big")} rows={q.kind === "own_words" ? 7 : 1}
          aria-label={q.kind === "own_words" ? "Your answer" : "Or answer in your own words"}
          placeholder={q.kind === "own_words" ? "Type or paste your answer" : "Or answer in your own words…"}
          value={d.words}
          onInput={(e) => update(typeWords(d, (e.target as HTMLTextAreaElement).value))}
          onKeyDown={(e) => {
            if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
              e.preventDefault();
              void send();
            }
          }} />
      </div>
      {q.kind !== "own_words" && sendsText(q, d) && <p class="qv-sends" aria-live="polite">{sendsText(q, d)}</p>}
      {!matrix && !compact && fate}
      <div class="qv-acts">
        <button type="button" class="qv-btn primary" disabled={!ready || busy} onClick={() => void send()}
          data-tip={ready ? `Goes to ${q.asker.label} after ${HOLD_SECONDS} seconds; you can undo it until it reads it` : undefined}
          data-keys={ready ? "Ctrl+Enter" : undefined}>
          {busy ? "Sending…" : "Send answer"}
        </button>
        {!compact && <Links q={q} />}
      </div>
    </>
  );
  if (!matrix) return controls;
  return <>
    {fate}
    <OptionLinks q={q} />
    <Details q={q} />
    <div class="mx-dock">{controls}</div>
  </>;
}

async function dismissOne(q: Question) {
  try {
    await dismissQuestions([q.id], true);
    dismissSentToast(q.id);
    toast("info", `Dismissed ${q.number}’s delivery warning`, 4000);
  } catch (e) {
    toast("error", `Couldn't dismiss ${q.number}: ${errText(e)}`);
  }
}

async function dismissAll(ids: number[]) {
  try {
    const res = await dismissQuestions(ids);
    const n = res.dismissed.length;
    toast("info", n === 0 ? "Delivery warnings already dismissed" : n === 1 ? "Dismissed 1 delivery warning" : `Dismissed ${n} delivery warnings`, 4000);
  } catch (e) {
    toast("error", `Couldn't dismiss delivery warnings: ${errText(e)}`);
  }
}

async function undo(q: Question) {
  try {
    await undoAnswer(q);
    dismissSentToast(q.id);
    selectedQuestion.value = q.id;
    questionsFilter.value = "open";
    showPageTop();
    toast("info", `${q.number} is open again, with your answer kept to change`, 4000);
  } catch (e) {
    toast("error", `Couldn't take back the answer to ${q.number}: ${errText(e)}`);
  }
}

// A question can be visible in the rail and the card at the same time.
const busyAnswers = signal<number[]>([]);

export function AnswerActions({ q, rail = false }: { q: Question; rail?: boolean }) {
  const busy = busyAnswers.value.includes(q.id);
  const run = async (action: (q: Question) => Promise<void>) => {
    if (busyAnswers.peek().includes(q.id)) return;
    busyAnswers.value = [...busyAnswers.peek(), q.id];
    try {
      await action(q);
    } finally {
      busyAnswers.value = busyAnswers.peek().filter((id) => id !== q.id);
    }
  };
  return <>
    {notDelivered(q.answer?.delivery) && (
      <button type="button" class="qv-btn qv-dismiss" disabled={busy} onClick={() => run(dismissOne)}>
        Dismiss
      </button>
    )}
    {!rail && q.can_undo && (
      <button type="button" class="qv-btn" disabled={busy} onClick={() => run(undo)}>
        Undo
      </button>
    )}
  </>;
}

function ProgressBadge({ q }: { q: Question }) {
  const label = progressLabel(q);
  if (!label) return null;
  const warn = label === "Stalled" || label === "Blocked";
  return <span class={cx("qv-tag", warn ? "block" : label === "In progress" ? "dismissed" : "ans")}>{label}</span>;
}

async function openBlocker({ kind, id, label }: ReturnType<typeof blockers>[number]) {
  const tab = cardTab(kind, id);
  try {
    if (!allItems.peek().has(tab)) await fetchItem(kind, id);
  } catch {
    return toast("error", `Couldn’t open ${label}.`);
  }
  if (withCardWriter(tab)) {
    return toast("info", `Card-writer is rewording ${label}. It shows in Needs you when it’s ready.`);
  }
  if (kind === "card") openActionsTab(id);
  else openQuestionsTab(id);
}

function ProgressDetails({ q }: { q: Question }) {
  const f = q.follow_through;
  if (!f) return null;
  const link = f.url && (parseMusterLink(f.url) || webAddress(f.url));
  const waitsFor = blockers(f);
  return <>
    {progressLabel(q) && <div><span>Progress</span><span><ProgressBadge q={q} /></span></div>}
    {f.note && <div><span>Agent’s update</span><span class="qv-words">{f.note}</span></div>}
    {waitsFor.length > 0 && <div><span>Waiting for</span><span>
      {waitsFor.map((b, i) => <Fragment key={b.label}>
        {i > 0 && " · "}
        <button type="button" class="qv-inline-link" onClick={() => void openBlocker(b)}>{b.label}</button>
      </Fragment>)}
    </span></div>}
    {f.url && link && <div><span>Related work</span><span>
      <InlineLink part={{ label: "View work", url: f.url, muster: parseMusterLink(f.url) }} inButton={false} />
    </span></div>}
  </>;
}

export function Answered({ q, now, docked = false }: { q: Question; now: number; docked?: boolean }) {
  const a = q.answer!;
  const happened = whatHappened(q, now);
  const chosen = pickedText(q, a.picked);
  const rest = a.picked.length ? q.options.filter((o) => !a.picked.includes(o.letter)).map((o) => o.text) : [];
  // Until the asker has read it: look again now and then (its delivery has no event of its own
  // when it is typed in, and a session's queue none at all).
  useEffect(() => {
    if (!q.can_undo) return;
    const t = setInterval(() => refreshQuestion(q.id), 5000);
    return () => clearInterval(t);
  }, [q.id, q.can_undo]);
  return (
    <>
      <div class="qv-answered">
        <div class="qv-ah">{a.how === "tab" ? "Your answer" : "The answer"}</div>
        {chosen.map((c) => <div key={c} class="qv-a"><LinkedText text={c} /></div>)}
        {!chosen.length && Object.keys(a.option_notes ?? {}).length > 0 && <div class="qv-a">No options selected</div>}
        {Object.entries(a.option_notes ?? {}).map(([letter, note]) =>
          <div class="qv-saved-note" key={letter}><b>{letter}) {q.options.find(o => o.letter === letter)?.text}</b> — {note}</div>)}
        {a.words && <div class={cx("qv-words", !chosen.length && "qv-a")}>{chosen.length ? `“${a.words}”` : a.words}</div>}
      </div>
      {rest.length > 0 && (
        <p class="qv-other">
          Not chosen: {rest.map((t, i) => <span key={i}>{i > 0 && " · "}<LinkedText text={t} /></span>)}
        </p>
      )}
      <div class="qv-fate">
        <ProgressDetails q={q} />
        <div><span>How</span><span>{howText(q, now)}</span></div>
        <div><span>What happened</span><span class={cx(happened.warn && "qv-warn")} aria-live="polite">{happened.text}</span></div>
      </div>
      {docked ? <Links q={q} /> : (
        <div class="qv-acts">
          <AnswerActions q={q} />
          <Links q={q} />
        </div>
      )}
    </>
  );
}
