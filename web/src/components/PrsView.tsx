import { PictureViewer } from "./PictureViewer.tsx";
import { RewriteLine, RewriteDetails } from "./CardRewrite.tsx";
// The PRs to merge tab (docs/UI.md "PRs to merge"): one pull request an agent wants merged fills
// the tab, with a comparison table or pictures first; a strip of pills switches between them. The dock at the bottom shows
// what Muster itself read from GitHub (the four rules) and Merge. A click on Merge starts that
// card's 5 second countdown with Cancel in Merge's exact place; only then does the window send
// `pr.merge`, and Muster's own code (never a model) reads the pull request again and merges that
// exact commit. The countdown runs in the background (prs_merges.ts): moving to another card,
// clicking its Merge, opening a picture or the list, or leaving the tab never stops it; only that
// card's Cancel (or Esc while it is shown) does, or the card changing. Several cards can count
// down and merge at once. A merge's result never moves focus, the card shown or the list: the
// card just says how it went, and a card merged from here keeps its place in the Waiting strip.
//
// While a check still runs, the button reads "Merge when checks complete": Muster itself then waits
// for the checks and merges that exact commit, also with the window closed (src/prs/auto_merge.rs).
// "Cancel auto-merge" takes the button's exact place until then.
//
// Why a stray key or click can't merge: no shortcut for Merge anywhere; plain Enter and Space on
// it do nothing (Ctrl+Enter does); clicks are ignored for 600 ms after the card changes, a Cancel,
// a reorder or the large view or list closing (the dock says so when it ignores one); the
// countdown keeps the dock's layout, so a double click lands its second click on Cancel; Merge
// and "Next waiting" are at opposite ends of the dock.
//
// A new card (posted, or posted again, while the tab is open: `arrivedPrs`) takes the stage when
// the tab shows nothing or a card that is done with (merged, closed, withdrawn), unless the pointer
// or the keyboard is on the dock, or the list, a large picture or a card link is open. Otherwise the bar says it
// came ("1 new: <title>", a button that shows it), and the strip scrolls to its pill, marked until
// it is looked at; the card shown, posted again, gets "Posted again: <title>". A new card that comes
// with the tab on screen is read from GitHub at once (prs.ts). Off screen, prs_notice.ts posts a
// toast instead.
import { signal } from "@preact/signals";
import { useEffect, useId, useLayoutEffect, useRef, useState } from "preact/hooks";
import {
  arrivedPrs, askChanges, banner, baseName, canArmMerge, canMerge, cardState, checksText, CLICK_GUARD_MS, COUNTDOWN_S, GROUPS, groupOf, leftOut, leftOutText, loadPrPicture, lostClickText,
  makesWay, mergeCommand, mergedPrs, nb, nextReady, offReason, otherSide, pairs, pairText, pictureKey, pillMark, prPictures,
  prs, prsFilter, prsInView, seenPr, stoppedText, checkPrAgain, refreshPrs, REFRESH_EVERY_MS, repoName, type Rule, rules, selectedPr, setLater, shortSha, sizeOf,
  resultIssues, resultNotDelivered, sortWaiting, stepPicture, tagText, target, titleOf, githubTitle, toldText, waitingPrs,
} from "../prs.ts";
import { cancelAutoMerge, lostClicks, setAutoMerge } from "../prs_auto.ts";
import { cancelMerge, clearSettled, failedMerges, mergedHere, queuedMerges, startMerge } from "../prs_merges.ts";
import { ageText, clockText, retryText } from "../questions_model.ts";
import type { Pr } from "../types.ts";
import { agents, sessions, toast } from "../state.ts";
import { cardPeeks, closePeek } from "../card_peek.ts";
import { CardCtx, CardPeek } from "./CardPeek.tsx";
import { cx } from "../util.ts";
import { costSlots, LinkedText, MatrixBand, MatrixPictures, MatrixRow, MatrixTable, peekTab } from "./QuestionsView.tsx";
import { cardTab, PRS_TAB } from "../layout/tree.ts";
import { askDraft, setAskDraft } from "../card_drafts.ts";

const NARROW_PX = 760;
/** Below this height the dock stops sticking to the bottom (it would leave no room for the card). */
const SHORT_PX = 620;

const errText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** Bumped when the large view or the list closes: Merge ignores clicks for a moment after. */
const guardBump = signal(0);

function useNow(ms = 30_000): number {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), ms);
    return () => clearInterval(t);
  }, [ms]);
  return now;
}

const IconMerge = () => (
  <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"
    aria-hidden="true">
    <circle cx="6" cy="5" r="2.5" /><circle cx="6" cy="19" r="2.5" /><circle cx="18" cy="12" r="2.5" />
    <path d="M6 7.5v9M6 8c0 4 4 4 9.5 4" />
  </svg>
);

/** The poster's session as this window has it now: a named agent's current one, else the one that posted. */
function posterSession(p: Pr) {
  const agent = p.poster.agent_id != null ? agents.value.find((a) => a.id === p.poster.agent_id) : undefined;
  const sid = agent?.session_id ?? p.poster.session_id;
  return sid != null ? sessions.value.get(sid) : undefined;
}

/** Focus the shown card's title (after picking a card or a Cancel; never on a merge's result). */
function focusTitle() {
  requestAnimationFrame(() => document.querySelector<HTMLElement>(".prs-view .pb-stage .qv-q")?.focus({ preventScroll: true }));
}

export function PrsView() {
  const ref = useRef<HTMLDivElement>(null);
  const [narrow, setNarrow] = useState(false);
  const [short, setShort] = useState(false);
  const [menu, setMenu] = useState(false);
  const [zoom, setZoom] = useState<{ id: number; post: number; index: number } | null>(null);
  const now = useNow();

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const size = () => {
      setNarrow(el.clientWidth < NARROW_PX);
      setShort(el.clientHeight < SHORT_PX);
    };
    const ro = new ResizeObserver(size);
    ro.observe(el);
    size();
    return () => ro.disconnect();
  }, []);

  // A new visit to the tab starts the Waiting strip afresh (cards merged meanwhile leave it).
  useEffect(() => clearSettled(), []);

  // On screen or not (a group zoomed or full screen over this one hides it): off screen, a new
  // card gets a toast instead (prs_notice.ts).
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    // Known at once (a hidden group is display: none, so it has no boxes); then as it changes.
    prsInView.value = el.getClientRects().length > 0;
    const io = new IntersectionObserver((es) => { prsInView.value = es.some((e) => e.isIntersecting); });
    io.observe(el);
    return () => {
      io.disconnect();
      prsInView.value = false;
    };
  }, []);

  // GitHub is read when the tab is shown and every 2 minutes while it is and the window is in
  // view (never in the background).
  useEffect(() => {
    const read = () => {
      if (document.visibilityState === "hidden") return;
      refreshPrs().catch((e) => toast("error", `Couldn't read GitHub: ${errText(e)}`, 5000, "prs-refresh"));
    };
    read();
    const t = setInterval(read, REFRESH_EVERY_MS);
    const shown = () => { if (document.visibilityState === "visible") read(); };
    document.addEventListener("visibilitychange", shown);
    return () => {
      clearInterval(t);
      document.removeEventListener("visibilitychange", shown);
    };
  }, []);

  const filter = prsFilter.value;
  const kept = mergedHere.value;
  // Cards merged from here keep their places in the strip, so it never shifts under the pointer.
  const waiting = kept.size ? sortWaiting(prs.value.values(), kept) : waitingPrs.value;
  const merged = mergedPrs.value;
  const list = filter === "waiting" ? waiting : merged;
  const chosen = selectedPr.value === null ? undefined : prs.value.get(selectedPr.value);
  // The one picked, even just merged or closed (its page says how it went), else the first of the list.
  const current = chosen && (cardState(chosen) !== "gone" || resultIssues(chosen).length > 0) ? chosen : list[0];
  const peeking = cardPeeks.value.has(PRS_TAB);
  useLayoutEffect(() => () => closePeek(PRS_TAB, false), [current?.id]);
  // A reorder of the list moves what is under the pointer: Merge ignores clicks for a moment.
  const order = waiting.map((p) => p.id).join(",");
  const inView = prsInView.value;
  // New posts not looked at yet: other cards, or the card shown posted again while it was shown
  // (its new words and pictures replace the old in place, so the bar says so).
  const fresh = arrivedPrs.value;
  const freshKey = fresh.map((p) => `${p.id}:${p.post}`).join(",");
  const [said, setSaid] = useState("");
  const cueHead = fresh.length === 1 && fresh[0].id === current?.id ? "Posted again" : `${fresh.length} new`;

  // The card shown stays shown: one the list put first (nothing picked yet, or the one picked was
  // withdrawn) is held, so a new card sorting ahead of it doesn't take its place.
  useLayoutEffect(() => {
    if (current && selectedPr.peek() !== current.id) selectedPr.value = current.id;
  }, [current?.id]);
  // A card that comes on screen is new no longer (as soon as it is drawn); one posted again while
  // shown stays new until its cue is clicked.
  useLayoutEffect(() => {
    if (current && (inView || !!ref.current?.getClientRects().length)) seenPr(current.id);
  }, [current?.id, inView]);
  // A new card takes the stage from one that is done with, unless something is in hand there;
  // otherwise it waits in the bar's cue. Before paint, so the old card isn't drawn again.
  useLayoutEffect(() => {
    const others = fresh.filter((p) => p.id !== current?.id);
    if (!others.length || !makesWay(current)) return;
    const root = ref.current;
    // The pointer resting on the dock after a Merge is fine (no button under it; Merge on the new
    // card ignores clicks for a moment); on a button there ("Next waiting"), or the keyboard in
    // the dock or the strip, it waits.
    if (zoom || menu || peeking || root?.querySelector(".pb-dock button:hover, .pb-dock :focus, .pb-strip :focus")) return;
    const to = others[0];
    const hadFocus = !!root?.querySelector(".pb-scroll")?.contains(document.activeElement);
    selectedPr.value = to.id;
    prsFilter.value = "waiting";
    root?.querySelector(".pb-scroll")?.scrollTo(0, 0);
    setSaid(`New pull request shown: ${target(to)}, ${titleOf(to)}`);
    if (hadFocus) focusTitle();
  }, [freshKey]);

  const pick = (p: Pr) => {
    selectedPr.value = p.id;
    seenPr(p.id);
    prsFilter.value = p.status === "merged" ? "merged" : "waiting";
    setMenu(false);
    ref.current?.querySelector(".pb-scroll")?.scrollTo(0, 0);
    focusTitle();
  };
  const showFilter = (f: "waiting" | "merged") => {
    prsFilter.value = f;
    clearSettled();
    // From the lists as they are after the clear (a card merged from here leaves Waiting now).
    selectedPr.value = (f === "waiting" ? waitingPrs.peek() : merged)[0]?.id ?? null;
    setMenu(false);
  };
  const openZoom = (p: Pr, index: number) => {
    setZoom({ id: p.id, post: p.post, index });
  };
  // The picture open large, while its card still shows that post and that picture.
  const zoomCard = zoom ? prs.value.get(zoom.id) : undefined;
  const zoomed = zoom && zoomCard && zoomCard.post === zoom.post && zoomCard.pictures?.[zoom.index] ? zoomCard : undefined;
  useEffect(() => {
    if (zoom && !zoomed) {
      setZoom(null);
      guardBump.value++;
    }
  }, [zoom, zoomed]);
  const toggleMenu = () => {
    if (menu) guardBump.value++;
    setMenu(!menu);
  };
  const closeMenu = (refocus: boolean) => {
    setMenu(false);
    guardBump.value++;
    if (refocus) requestAnimationFrame(() => ref.current?.querySelector<HTMLElement>(".pb-pager button")?.focus());
  };
  // While the large view is open the rest of the tab is out of reach (a modal dialog).
  const inert = { inert: !!zoomed };

  return (
    <div class={cx("questions-view", "prs-view", narrow && "narrow", short && "short")} ref={ref} tabIndex={-1}
      aria-label="PRs to merge">
      <div class="qv-bar" role="toolbar" aria-label="Which pull requests" {...inert}>
        <h1>PRs to merge</h1>
        <button type="button" class={cx("qv-chip", filter === "waiting" && "on")} aria-pressed={filter === "waiting"}
          onClick={() => showFilter("waiting")}>
          Waiting <span class="qv-n">{waitingPrs.value.length}</span>
        </button>
        <button type="button" class={cx("qv-chip", filter === "merged" && "on")} aria-pressed={filter === "merged"}
          onClick={() => showFilter("merged")}>
          Merged <span class="qv-n">{merged.length}</span>
        </button>
        {fresh.length > 0 && (
          <button type="button" class="pb-new" data-tip={`${target(fresh[0])} · ${titleOf(fresh[0])}`}
            aria-label={`${cueHead}: ${target(fresh[0])}, ${titleOf(fresh[0])}. Show it`} onClick={() => pick(fresh[0])}>
            <span class="pb-new-n">{cueHead}:</span> <span class="pb-new-t">{titleOf(fresh[0])}</span>
          </button>
        )}
        {list.length > 0 && (
          <span class="pb-pager">
            <button type="button" aria-expanded={menu} aria-controls="prs-all" onClick={toggleMenu}>
              All {list.length} with titles ▾
            </button>
          </span>
        )}
      </div>
      <span class="sr-only" role="status" aria-live="polite">
        {fresh.length ? `${cueHead === "Posted again" ? "Posted again" : `${fresh.length} new pull request${fresh.length === 1 ? "" : "s"}`}: ${target(fresh[0])}, ${titleOf(fresh[0])}` : said}
      </span>
      <div class="pb-wrap" {...inert}>
        {list.length > 0 && <Strip list={list} current={current} fresh={fresh} onPick={pick} />}
        {current
          ? (
            <div class="pb-stagewrap">
              <div class="pb-scroll" inert={peeking}>
                <CardCtx.Provider value={{ tab: PRS_TAB, card: `#${current.number}` }}>
                  <Stage key={current.id} narrow={narrow} p={current} now={now} onZoom={(index) => openZoom(current, index)} />
                  <Dock key={`dock-${current.id}-${current.post}`} p={current} now={now} order={order} onPick={pick} />
                </CardCtx.Provider>
              </div>
              <CardPeek tab={PRS_TAB} />
            </div>
          )
          : (
            <div class="qv-empty qv-empty-page">
              {filter === "waiting"
                ? "No pull requests are waiting for you. When an agent has one ready for your merge, its card appears here."
                : "Nothing merged from here yet."}
            </div>
          )}
        {menu && <AllMenu list={list} filter={filter} current={current} now={now} onPick={pick} onClose={closeMenu} />}
      </div>
      {zoom && zoomed && (
        <PrPictureViewer p={zoomed} index={zoom.index} onStep={(index) => setZoom({ ...zoom, index })}
          onClose={() => { setZoom(null); guardBump.value++; }} />
      )}
    </div>
  );
}

/** One pill per pull request; one Tab stop (← → move and pick, Home and End jump). Each pill
 * carries a mark (✓ ○ … ! ✕), not colour alone, and says its title and state to a screen reader. */
function Strip({ list, current, fresh, onPick }: { list: Pr[]; current: Pr | undefined; fresh: Pr[]; onPick: (p: Pr) => void }) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    ref.current?.querySelector<HTMLElement>(".pb-pill.on")?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [current?.id]);
  // A new card's pill comes into view (marked .new until it is looked at). Only the strip scrolls.
  // Again when it moves (its first read can move it to another group), never under the keyboard.
  const newest = fresh.filter((p) => p.id !== current?.id).at(-1);
  const newestKey = newest ? `${newest.id}:${newest.post}:${list.findIndex((p) => p.id === newest.id)}` : "";
  useEffect(() => {
    const strip = ref.current, pill = newest && strip?.querySelector<HTMLElement>(`#prs-pill-${newest.id}`);
    if (!strip || !pill || strip.contains(document.activeElement)) return;
    const s = strip.getBoundingClientRect(), r = pill.getBoundingClientRect();
    const by = r.left < s.left ? r.left - s.left - 14 : r.right > s.right ? r.right - s.right + 14 : 0;
    if (by) strip.scrollBy({ left: by, behavior: matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth" });
  }, [newestKey]);
  const onKey = (e: KeyboardEvent) => {
    const i = list.findIndex((p) => p.id === current?.id);
    const to = e.key === "ArrowRight" ? Math.min(list.length - 1, i + 1) : e.key === "ArrowLeft" ? Math.max(0, i - 1)
      : e.key === "Home" ? 0 : e.key === "End" ? list.length - 1 : null;
    if (to === null) return;
    e.preventDefault();
    onPick(list[to]);
    requestAnimationFrame(() => ref.current?.querySelector<HTMLElement>(".pb-pill.on")?.focus());
  };
  return (
    <div class="pb-strip" role="tablist" aria-label="Pull requests" ref={ref} onKeyDown={onKey}>
      {list.map((p) => {
        const on = p.id === current?.id;
        const mark = resultNotDelivered(p) ? { glyph: "!", cls: "bad", status: "Not delivered" } : queuedMark(p) ?? pillMark(p);
        return (
          <button key={p.id} id={`prs-pill-${p.id}`} type="button" role="tab" aria-selected={on} aria-controls="prs-stage"
            tabIndex={on || (!list.some((x) => x.id === current?.id) && p === list[0]) ? 0 : -1}
            aria-label={`#${p.number} ${p.repo}: ${titleOf(p)}. ${!on && fresh.some((x) => x.id === p.id) ? "New. " : ""}${mark.status}`}
            class={cx("pb-pill", on && "on", p.status === "merged" && "done", p.later != null && p.status !== "merged" && "later",
              !on && fresh.some((x) => x.id === p.id) && "new")}
            data-tip={`${p.repo} · ${titleOf(p)}`}
            onClick={() => { if (!on) onPick(p); }}>
            <span class={cx("pm-mark", mark.cls)} aria-hidden="true">{mark.glyph}</span>
            <span class="qv-qn">#{p.number}</span>{repoName(p)}
          </button>
        );
      })}
    </div>
  );
}

/** A card counting down or being sent from this window: its pill and list row say so. */
function queuedMark(p: Pr): { glyph: string; cls: "run"; status: string } | null {
  const q = queuedMerges.value.get(p.id);
  if (!q || p.status !== "waiting") return null;
  return { glyph: "…", cls: "run", status: q.phase === "count" ? "merging in a moment (Cancel is on its card)" : "merging" };
}

function AllMenu({ list, filter, current, now, onPick, onClose }: {
  list: Pr[]; filter: "waiting" | "merged"; current: Pr | undefined; now: number; onPick: (p: Pr) => void;
  onClose: (refocus: boolean) => void;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    (ref.current?.querySelector<HTMLElement>(".qv-row.sel") ?? ref.current?.querySelector<HTMLElement>(".qv-row"))?.focus();
    const away = (e: PointerEvent) => {
      if (!ref.current?.contains(e.target as Node) && !(e.target as HTMLElement).closest?.(".pb-pager")) onClose(false);
    };
    addEventListener("pointerdown", away, true);
    return () => removeEventListener("pointerdown", away, true);
  }, []);
  const groups: [string, Pr[]][] = filter === "waiting"
    ? GROUPS.map(([g, title]) => [title, list.filter((p) => groupOf(p) === g)])
    : [["", list]];
  const onKey = (e: KeyboardEvent) => {
    const rows = [...(ref.current?.querySelectorAll<HTMLElement>(".qv-row") ?? [])];
    const i = rows.indexOf(document.activeElement as HTMLElement);
    if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); onClose(true); }
    else if (e.key === "ArrowDown") { e.preventDefault(); rows[Math.min(rows.length - 1, i + 1)]?.focus(); }
    else if (e.key === "ArrowUp") { e.preventDefault(); rows[Math.max(0, i - 1)]?.focus(); }
  };
  // The keyboard leaving the list closes it.
  const onFocusOut = (e: FocusEvent) => {
    const to = e.relatedTarget as HTMLElement | null;
    if (to && !ref.current?.contains(to) && !to.closest(".pb-pager")) onClose(false);
  };
  return (
    <div class="pb-menu" id="prs-all" ref={ref} onKeyDown={onKey} onFocusOut={onFocusOut}>
      <div class="qv-list" role="list" aria-label="All pull requests">
        {groups.filter(([, ps]) => ps.length).map(([title, ps]) => (
          <div key={title} role="group" aria-label={title || undefined}>
            {title && <div class="qv-grp">{title}</div>}
            {ps.map((p) => {
              const q = queuedMark(p);
              const tag = q ? { text: q.status.startsWith("merging in") ? "merging soon" : "merging", tone: "" } : tagText(p);
              return (
                <div key={p.id} role="listitem">
                  <button type="button" class={cx("qv-row", "pm-row", p.id === current?.id && "sel", p.status === "merged" && "done")}
                    aria-current={p.id === current?.id ? "true" : undefined} onClick={() => onPick(p)}>
                    <span class="qv-top">
                      <span class="qv-qn">#{p.number}</span><span class="qv-ttl">{titleOf(p)}</span>
                      <span class={cx("pm-tag", tag.tone)}>{tag.text}</span>
                    </span>
                    <span class="qv-sub">
                      <span>{p.repo}</span><span aria-hidden="true">·</span><span>{p.poster.label}</span>
                      {resultNotDelivered(p) && <span class="qv-tag delivery-failed">Not delivered</span>}
                      {p.status !== "merged" && <><span aria-hidden="true">·</span><span>{ageText(now - p.created_at)}</span></>}
                    </span>
                  </button>
                </div>
              );
            })}
          </div>
        ))}
      </div>
    </div>
  );
}

function Stage({ p, now, narrow, onZoom }: { p: Pr; now: number; narrow: boolean; onZoom: (index: number) => void }) {
  const b = banner(p, (at) => clockText(at, now));
  const s = cardState(p);
  const noChecks = p.verdict?.checks === "none";
  return (
    <div class="pb-stage" id="prs-stage" role="tabpanel" aria-labelledby={`prs-pill-${p.id}`}>
      <RewriteLine card={p} />
      <div class="qv-meta">
        {!!p.comparison_rows?.length && <span class="qv-qn">{p.card}</span>}
        <span class="qv-prod">{p.repo}</span>
        <span class="qv-qn">#{p.number}</span>
        <span class="qv-who">{p.poster.label}</span>
        <span>posted {clockText(p.created_at, now)}{s !== "merged" ? `, ${ageText(now - p.created_at)} ago` : ""}</span>
        {p.later != null && s !== "merged" && <span class="pm-tag">Not now</span>}
      </div>
      {/* Non-breaking hyphens: a balanced title never breaks "sign-up" across lines. */}
      <h2 class="qv-q" tabIndex={-1}>{nb(titleOf(p))}</h2>
      {resultIssues(p).map((n, i) => <p key={i} class="qv-warn">
        <strong class={cx(n.delivery.retry_at == null && "qv-tag delivery-failed")}>
          {n.delivery.retry_at == null ? "Not delivered" : "Delivery delayed"}
        </strong> {n.kind === "changes_asked" ? "Change request" : "Merge result"} for {n.delivery.to ?? p.poster.label}.
        {n.delivery.note && ` ${n.delivery.note.replace(/^not delivered( to [^:]+)?: /, "")}.`}
        {n.delivery.retry_at != null && ` ${retryText(n.delivery.retry_at, n.at, now)}`}
      </p>)}
      {s === "merged" && <MergedBlock p={p} now={now} />}
      {b && (
        <div class={cx("pm-banner", b.tone)} role="status">
          <b>{b.head}</b>
          <span>{nb(b.body)}</span>
        </div>
      )}
      <p class="qv-ctx"><LinkedText text={p.summary} /></p>
      {p.comparison_rows?.length ? <PrMatrix key={p.post} p={p} narrow={narrow} onZoom={onZoom} /> : null}
      <p class="qv-ex"><b>Who notices</b><LinkedText text={p.who_notices} /></p>
      {!p.comparison_rows?.length && <Pictures p={p} stale={s === "stale"} onZoom={onZoom} />}
      <section class="pm-words" aria-label={`${p.poster.label}'s words`}>
        <div class="pm-h">{p.poster.label}'s words</div>
        <div class="qv-fate">
          <div>
            <span>Tests it ran</span>
            <span><LinkedText text={p.tests} />
              {noChecks && <span class="pm-only">The only test evidence: GitHub runs no checks here.</span>}</span>
          </div>
          <div><span>How to undo</span><span><LinkedText text={p.undo} /></span></div>
          <div><span>After the merge</span><span><LinkedText text={p.after_merge} /></span></div>
        </div>
      </section>
      <details class="qv-details">
        <summary>Details</summary>
        <RewriteDetails card={p} />
        <p>Posted for commit {p.head_sha}{p.github?.head_sha && p.github.head_sha !== p.head_sha ? `\nGitHub's newest: ${p.github.head_sha}` : ""}</p>
        {githubTitle(p) && <p class="pm-details-text"><b>GitHub title</b><br />{githubTitle(p)}</p>}
        {p.technical && <p class="pm-details-text"><b>Technical</b><br /><LinkedText text={p.technical} /></p>}
        {p.details && <p class="pm-details-text"><LinkedText text={p.details} /></p>}
        {p.refused?.github_said && <p>GitHub said: {p.refused.github_said}</p>}
        {p.read_error && <p>The last read failed ({clockText(p.read_error.at, now)}): {p.read_error.text}</p>}
        {(p.pictures ?? []).map((x, i) => <p key={i}>Picture {i + 1} ({x.side}): {x.path}</p>)}
        <p>{mergeCommand(p)}</p>
      </details>
    </div>
  );
}

function MergedBlock({ p, now }: { p: Pr; now: number }) {
  const commit = p.merge?.commit;
  return (
    <div class="qv-answered">
      <div class="qv-ah">Merged</div>
      <div class="qv-a">
        {target(p)} is in {baseName(p)}{commit ? <> as commit <span class="mono">{shortSha(commit)}</span></> : ""}
      </div>
      <div class="qv-words">
        Merged at {clockText(p.merge?.done_at ?? p.updated_at, now)} {p.merge?.armed_at != null
          ? `after its checks passed; you clicked “Merge when checks complete” at ${clockText(p.merge.armed_at, now)}`
          : "by your click"}. {resultIssues(p).some(n => n.kind === "merged") ? "" : `${nb(toldText(p, "merged"))}. `}After the merge: “{p.after_merge}”
      </div>
    </div>
  );
}

function PrMatrix({ p, narrow, onZoom }: { p: Pr; narrow: boolean; onZoom: (i: number) => void }) {
  const columns = [{ key: "before", title: "Before" }, { key: "after", title: "After the merge", chosen: true }];
  const list = p.pictures ?? [];
  useEffect(() => list.forEach((x, i) => !x.too_tall && loadPrPicture(p, i)), [p.id, p.post, list.length]);
  const omitted = leftOut(p);
  const picture = (i: number | null) => {
    if (i === null) return;
    const pic = list[i];
    const got = prPictures.value.get(pictureKey(p, i));
    if (omitted(i)) return { ...pic, message: leftOutText(pic.caption, pic.too_tall ?? got?.tooTall, p.poster.label, !!pic.too_tall) };
    return { ...pic, src: got?.src, message: got?.error, stale: cardState(p) === "stale", open: () => onZoom(i) };
  };
  const ex = p.worked_example;
  const exampleId = useId();
  return <MatrixTable columns={columns} small={narrow} subject={p.subject ?? "What changes"}>
    {p.comparison_rows?.map((r, i) => <MatrixRow key={i} label={r.what} columns={columns}
      values={[r.before, r.after]} />)}
    {ex && <><MatrixBand id={exampleId} count={2} label={`Example · ${ex.case}`} />
      <MatrixRow columns={columns} label="In that case" bandId={exampleId} values={[ex.before, ex.after]} />
    </>}
    {pairs(p).map((pair, i) => <MatrixPictures columns={columns} key={i} pair={[picture(pair.before), picture(pair.after)]} openAllCrops />)}
    <MatrixBand count={2} label="What merging costs" />
    {costSlots.map((slot) => <MatrixRow key={slot} columns={columns} label={slot[0].toUpperCase() + slot.slice(1)}
      values={["—", p.costs?.[slot]]} />)}
  </MatrixTable>;
}

function Pictures({ p, stale, onZoom }: { p: Pr; stale: boolean; onZoom: (index: number) => void }) {
  const list = p.pictures ?? [];
  // A picture left out by post_pr is never asked for; one Muster sends only the size of (a card
  // stored before that rule) is left out once it arrives.
  useEffect(() => list.forEach((x, i) => !x.too_tall && loadPrPicture(p, i)), [p.id, p.post, list.length]);
  const all = pairs(p);
  if (!all.length) return null;
  const out = leftOut(p);
  // A left-out picture keeps its place in the pair: its label, then a line saying why, so the
  // picture on the other side shows alone and the other pairs stay as posted.
  const fig = (i: number | null) => {
    if (i === null) return null;
    const x = list[i];
    const got = prPictures.value.get(pictureKey(p, i));
    // "older version" marks a picture shown; a left-out one has only its line.
    const label = (
      <div class={cx("pm-side", x.side)}>
        {x.side === "before" ? "Before" : "After"}
        {stale && !out(i) && <span class="pm-tag warn pm-old">older version</span>}
      </div>
    );
    if (out(i)) {
      return (
        <figure class="pm-fig">
          {label}
          <p class="pm-left-out">{leftOutText(x.caption, x.too_tall ?? got?.tooTall, p.poster.label, !!x.too_tall)}</p>
        </figure>
      );
    }
    return (
      <figure class="pm-fig">
        {label}
        {got?.src
          ? (
            <button type="button" class="pm-shot" aria-label={`Show full size: ${x.side}, ${x.caption}`} onClick={() => onZoom(i)}>
              <img src={got.src} alt={x.caption} />
            </button>
          )
          : <div class="qv-shot-missing">{got?.error ? `Can't show this picture: ${got.error}` : "Loading the picture…"}</div>}
        <figcaption>{x.caption}</figcaption>
      </figure>
    );
  };
  return (
    <div class="pm-pairs">
      {all.map((pair, k) => (
        <div key={k} class={cx("pm-pair", (pair.before === null || pair.after === null) && "solo")}>
          {fig(pair.before)}{fig(pair.after)}
        </div>
      ))}
    </div>
  );
}

function Ticks({ list }: { list: Rule[] }) {
  const cls = { pass: "", fail: "no", warn: "warn", wait: "run", none: "none" } as const;
  const sr = { pass: "Passes:", fail: "Fails:", warn: "Not yet:", wait: "Still running:", none: "Nothing to check:" } as const;
  return (
    <ul class="pb-ticks" aria-label="Merge rules">
      {list.map((r, i) => (
        <li key={i} class={cls[r.mark]}>
          <span class="sr-only">{sr[r.mark]} </span>
          <span>{r.text}{r.sha && <> <span class="mono">{r.sha}</span></>}</span>
        </li>
      ))}
    </ul>
  );
}

export function Dock({ p, now, order, onPick, compact }: { compact?:import('preact').ComponentChildren; p: Pr; now: number; order: string; onPick: (p: Pr) => void }) {
  const [busy, setBusy] = useState(false);
  const [reading, setReading] = useState(false);
  const [hint, setHint] = useState("");
  // The "Ask for changes" form, when open: its words outlive this view (card_drafts.ts).
  const words = askDraft(cardTab("pr", p.id), p.post);
  const setWords = (next: string | null) => setAskDraft(cardTab("pr", p.id), p.post, next);
  const [mergeWidth, setMergeWidth] = useState(0);
  const guard = useRef(performance.now());
  const disarmNow = useRef<() => Promise<void>>(async () => {});
  const hintTimer = useRef<ReturnType<typeof setTimeout>>();
  const say = (text: string) => {
    clearTimeout(hintTimer.current);
    setHint(text);
    hintTimer.current = setTimeout(() => setHint(""), 3000);
  };
  useEffect(() => () => clearTimeout(hintTimer.current), []);
  const ref = useRef<HTMLDivElement>(null);
  const s = cardState(p);
  const can = canMerge(p);
  const canArm = canArmMerge(p);
  const armed = s === "armed";
  const who = p.poster.label;
  const bump = guardBump.value;
  // This card's countdown or send, if it has one (prs_merges.ts: it runs whether or not this
  // dock is shown).
  const queued = queuedMerges.value.get(p.id);
  const counting = queued?.phase === "count" && p.status === "waiting";
  // Why this card's last send from here failed (for this post and commit), until Merge is clicked again.
  const tried = failedMerges.value.get(p.id);
  const failed = tried && tried.post === p.post && tried.sha === p.head_sha ? tried : undefined;
  // Its last click to merge when checks complete, or to cancel that, whose answer was lost.
  const lost = lostClicks.value.get(p.id);
  // Re-renders the seconds left while it counts down.
  useNow(counting ? 200 : 60_000);

  // Merge ignores clicks for a moment after its card appears or changes, the list reorders, the
  // large view or list closes, or Merge comes back in Cancel's place (a send that failed). Before
  // paint, so no click lands in between.
  useLayoutEffect(() => { guard.current = performance.now(); }, [p.updated_at, p.head_sha, p.post, order, bump, !!queued]);

  // Esc anywhere in the tab cancels the countdown, or the auto-merge, of the card shown, unless a picture, the list
  // or a card link is open (Esc closes that).
  useEffect(() => {
    if (!counting && !armed) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.repeat || !(e.target as HTMLElement)?.closest?.(".prs-view")) return;
      const tab = compact ? cardTab("pr", p.id) : PRS_TAB;
      if (compact && !(e.target as HTMLElement)?.closest?.('[data-card-tab="' + tab + '"]')) return;
      if (cardPeeks.peek().has(tab) || document.querySelector(".prs-view .pm-lightbox, .prs-view .pb-menu, .card-pop")) return;
      e.preventDefault();
      e.stopPropagation();
      if (armed) void disarmNow.current();
      else cancel();
    };
    addEventListener("keydown", onKey, true);
    return () => removeEventListener("keydown", onKey, true);
  }, [counting, armed, p.id, p.post]);

  const start = () => {
    if (!(can || canArm) || queued || !p.github) return;
    if (performance.now() - guard.current < CLICK_GUARD_MS) {
      say("That click came right after the card changed, so Merge ignored it: click again.");
      return;
    }
    if (canArm) return void arm();
    setMergeWidth(ref.current?.querySelector<HTMLElement>(".pm-merge")?.offsetWidth ?? 0);
    // The card stays shown through its result, even when it leaves the Waiting list.
    selectedPr.value = p.id;
    startMerge({ id: p.id, sha: p.head_sha, base: p.github.base, post: p.post });
    requestAnimationFrame(() => ref.current?.querySelector<HTMLElement>(".pm-cancel")?.focus());
  };
  function cancel() {
    if (!cancelMerge(p.id)) return;
    guard.current = performance.now();
    focusTitle();
  }

  const arm = async () => {
    if (busy || !p.github) return;
    setBusy(true);
    setHint("");
    await setAutoMerge(p, p.github.base);
    setBusy(false);
  };
  // For the Esc listener, which is set while the click that set it is still being answered (busy).
  disarmNow.current = disarm;
  async function disarm() {
    if (busy) return;
    setBusy(true);
    await cancelAutoMerge(p);
    setBusy(false);
  }

  const checkAgain = async () => {
    if (reading) return;
    setReading(true);
    try {
      await checkPrAgain(p);
    } catch (e) {
      toast("error", `Couldn't read ${target(p)}: ${errText(e)}`);
    } finally {
      setReading(false);
    }
  };

  const later = async () => {
    if (busy) return;
    setBusy(true);
    const before = waitingPrs.peek();
    try {
      const setAside = p.later == null;
      await setLater(p, setAside);
      // Set aside: on to the next waiting card (this one moves down the list).
      if (setAside) {
        const next = before.find((x) => x.id !== p.id && x.later == null);
        if (next) {
          selectedPr.value = next.id;
          focusTitle();
        }
      }
    } catch (e) {
      toast("error", errText(e));
    } finally {
      setBusy(false);
    }
  };

  const back = () => {
    setWords(null);
    requestAnimationFrame(() => ref.current?.querySelector<HTMLElement>(".pm-ask-btn")?.focus());
  };

  const sendAsk = async () => {
    const w = words?.trim();
    if (!w || busy) return;
    setBusy(true);
    const before = waitingPrs.peek();
    try {
      await askChanges(p, w);
      setWords(null);
      toast("success", `Your words are on their way to ${who}; ${target(p)} left the list until it is posted again`, 6000);
      const next = before.find((x) => x.id !== p.id);
      selectedPr.value = next?.id ?? null;
      focusTitle();
    } catch (e) {
      toast("error", `Couldn't send it: ${errText(e)}`);
    } finally {
      setBusy(false);
    }
  };

  const session = posterSession(p);
  const links = (
    <span class="qv-links">
      {p.github?.url && (
        <button type="button" class="qv-link" data-tip={p.github.url} data-tip-focus
          onClick={() => globalThis.open(p.github!.url, "_blank", "noopener,noreferrer")}>
          Open on GitHub
        </button>
      )}
      {session && <button type="button" class="qv-link" onClick={(e) => peekTab(session.id, { tab: PRS_TAB, card: `#${p.number}` }, e.currentTarget)}>Open {who}'s tab</button>}
    </span>
  );

  if (s === "merged" || s === "closed" || s === "gone") {
    // Not one already counting down or being sent from here.
    const next = nextReady(waitingPrs.value.filter((x) => x.id === p.id || !queuedMerges.value.has(x.id)), p);
    return (
      <div class="pb-dock" ref={ref}>
        <div class="pb-dock-in">
          <div class="pb-btns pb-start">
            {s === "merged" && (next
              ? <button type="button" class="qv-btn" onClick={() => onPick(next)}>Next waiting: {target(next)} ›</button>
              : <span class="pb-fine">Nothing else is ready to merge.</span>)}
          </div>
          <div class="pb-fine pb-end">{links}</div>
        </div>
      </div>
    );
  }

  if (words !== null) {
    return (
      <div class="pb-dock" ref={ref}>
        <div class="pb-dock-in pb-one">
          <div class="pm-ask">
            <label for={`pm-ask-${p.id}`}>
              What should {nb(who)} change? Your words go to {nb(who)}, and this card leaves the list until it is posted again.
            </label>
            <textarea id={`pm-ask-${p.id}`} rows={3} placeholder="Say what to change" value={words}
              onInput={(e) => setWords((e.target as HTMLTextAreaElement).value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) { e.preventDefault(); void sendAsk(); }
                else if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); back(); }
              }} />
          </div>
          <div class="pb-btns pb-start">
            <button type="button" class="qv-btn primary pm-send" disabled={!words.trim() || busy} onClick={() => void sendAsk()}
              data-keys="Ctrl+Enter">
              Send to {who}
            </button>
            <button type="button" class="qv-btn" onClick={back}>Back</button>
            <span class="pm-target pm-ask-hint">Ctrl+Enter sends. Nothing is merged.</span>
          </div>
        </div>
      </div>
    );
  }

  // Idle, counting down, or asking GitHub: one layout, so Cancel sits exactly where Merge was
  // (Ask for changes and Not now keep their places, hidden).
  const sending = (queued != null && !counting) || s === "merging";
  const going = counting || sending;
  const seenSha = queued?.seen.sha ?? p.merge?.sha ?? p.head_sha;
  const leftMs = counting && queued ? Math.max(0, Math.min(COUNTDOWN_S * 1000, queued.endsAt - Date.now())) : 0;
  const left = Math.ceil(leftMs / 1000);
  const list = rules(p);
  const size = sizeOf(p);
  const off = offReason(p);
  const status = counting ? `Merging in ${left} s` : sending ? "Asking GitHub to merge" : "";
  const spoken = going ? `${status}: ${target(p)}, commit ${shortSha(seenSha)}, into ${baseName(p)}`
    : armed ? `Will merge when checks complete: ${target(p)}. ${checksText(p)}` : "";
  const stopped = stoppedText(p, (at) => clockText(at, now));
  // Out of sight and reach, in place: Merge or Cancel never moves when the other buttons go.
  const held = going || armed;
  const whenReady = <><IconMerge />Merge when checks complete</>;
  const first = p.merge_when_ready?.passed;
  const instead = lost ? <span class="off pm-lost" role="status">Outcome unknown: {lostClickText(lost)}</span>
    : first?.missing
    ? <span>GitHub no longer lists the check {first.missing}. Muster looks again in 30 seconds, and stops if it is still missing.</span>
    : first
    ? <span>Every check has passed. Muster looks again in 30 seconds, then merges <span class="mono">{shortSha(p.head_sha)}</span> into {baseName(p)}. Check again merges now.</span>
    : null;
  return (
    <div class={cx("pb-dock", going && "counting", armed && "armed")} ref={ref}>
      {going && <div class="pm-drain" aria-hidden="true"><i style={{ width: `${(leftMs / (COUNTDOWN_S * 1000)) * 100}%` }} /></div>}
      <span class="sr-only" role="status" aria-live="polite">{spoken}</span>
      <div class="pb-dock-in">
        {/* While it counts down, the idle words keep their places (hidden), so every row, and Cancel
            in Merge's place, stays exactly where it was; the countdown's words lie over them. */}
        <div class="pb-dock-h">
          {going && (
            <span class="pb-big pm-over" aria-hidden="true">
              {status} <span class="pm-over-small">{target(p)}, commit <span class="mono">{shortSha(seenSha)}</span></span>
            </span>
          )}
          <span class={cx("pm-idle", going && "pm-held")}>
                {armed
                  ? <span class="pm-armed"><b>Will merge when checks complete</b> <span><span class="mono">{shortSha(p.merge_when_ready!.sha)}</span> into {p.merge_when_ready!.base}</span></span>
                  : <span class="pm-h">Read from GitHub by Muster</span>}
                {p.github && <span>{clockText(p.github.at, now)}, {ageText(now - p.github.at)}{now - p.github.at >= 60_000 ? " ago" : ""}</span>}
                {p.read_error && <span class="pm-warn-text">The last read failed: {p.read_error.text}</span>}
                <button type="button" class="qv-link" aria-disabled={reading} onClick={() => void checkAgain()}>
                  {reading ? "Reading…" : "Check again"}
                </button>
                {size && (
                  <span class="what">
                    {size.files} · <span class="pm-add">{size.add}</span> <span class="pm-del">{size.del}</span>
                  </span>
                )}
          </span>
        </div>
        {stopped && <p class="pm-stopped pm-warn-text" role="status"><b>{stopped.head}.</b> Stopped at {stopped.when}, before merging.</p>}
        {list ? <Ticks list={list} /> : <p class="pb-reading">{p.read_error ? "Muster couldn't read it from GitHub." : "Reading GitHub…"}</p>}
        <div class="pb-btns">
          <button type="button" class={cx("qv-btn", "pm-ask-btn", held && "pm-held")} aria-disabled={busy} tabIndex={held ? -1 : 0}
            onClick={() => {
              if (busy || held) return;
              setWords("");
              requestAnimationFrame(() => ref.current?.querySelector<HTMLElement>(".pm-ask textarea")?.focus());
            }}>
            Ask for changes
          </button>
          {!compact && <button type="button" class={cx("qv-btn", held && "pm-held")} aria-disabled={busy} tabIndex={held ? -1 : 0}
            onClick={() => { if (!held) void later(); }}>
            {p.later == null ? "Not now" : "Undo Not now"}
          </button>}
          {counting
            ? (
              <button type="button" class="qv-btn pm-cancel" style={mergeWidth ? { width: `${mergeWidth}px`, minWidth: 0 } : undefined}
                onClick={() => cancel()}>
                Cancel
              </button>
            )
            : sending
            ? (
              <button type="button" class="qv-btn pm-cancel" disabled style={mergeWidth ? { width: `${mergeWidth}px`, minWidth: 0 } : undefined}>
                Merging…
              </button>
            )
            : armed
            ? (
              // As wide as the button it replaces, whose words it keeps (hidden) for that. The second
              // click of a double click, or a held key, doesn't undo the first.
              <button type="button" class="qv-btn pm-cancel pm-disarm" aria-disabled={busy} data-keys="Esc"
                onClick={(e) => { if (e.detail <= 1) void disarm(); }}
                onKeyDown={(e) => { if (e.repeat) e.preventDefault(); }}>
                <span class="pm-held" aria-hidden="true">{whenReady}</span>
                <span>Cancel auto-merge</span>
              </button>
            )
            : (
              <button type="button" class="qv-btn primary pm-merge" disabled={!can && !canArm} aria-disabled={busy}
                data-tip={can ? `Starts a ${COUNTDOWN_S} second countdown that keeps going when you move on; Cancel takes this button's place` : undefined}
                data-keys={can || canArm ? "Ctrl+Enter" : undefined}
                onClick={(e) => { if (e.detail >= 1 && e.button === 0) start(); }}
                onKeyDown={(e) => {
                  if (e.repeat) { e.preventDefault(); return; }
                  if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) { e.preventDefault(); start(); }
                  else if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    say("Press Ctrl+Enter to merge. Enter and Space are ignored here.");
                  }
                }}>
                {canArm ? whenReady : <><IconMerge />{compact?"Merge pull request":"Merge "+target(p)}</>}
              </button>
            )}
          {!going && compact && <span class={cx("pm-quick", armed && "pm-held")}>{compact}</span>}
        </div>
        <div class="pb-fine">
          {going && (
            <span class="pm-over" aria-hidden="true">
              Into {baseName(p)} as a merge commit. {counting ? "Cancel or Esc stops it. You can move on: Muster asks GitHub to merge when the countdown ends." : "You can move on meanwhile."}
            </span>
          )}
          <span class={cx("pm-idle", going && "pm-held")}>
            {hint
              ? <span class="off" role="status">{hint}</span>
              : lost && !(canArm || armed)
              ? <span class="off pm-lost" role="status">Outcome unknown: {lostClickText(lost)}</span>
              : failed && can
              ? <span class="off" role="status">{failed.lost ? "Outcome unknown" : "Not merged"}: {failed.text}</span>
              : can
              ? !compact && <span class="pm-fine-text">A merge commit into {baseName(p)}; Muster leaves the branch alone. You get {COUNTDOWN_S} seconds to cancel, and can move on meanwhile.</span>
              : canArm || armed
              ? (
                // What it says instead lies over the usual words, which keep their room (hidden): Cancel
                // stays where it is, however many lines either takes.
                <span class="pm-when">
                  <span class={cx(!!instead && "pm-held")} aria-hidden={instead ? "true" : undefined}>
                    Muster watches GitHub and merges commit <span class="mono">{shortSha(p.head_sha)}</span> into {baseName(p)} once every check passes. It stops if anything fails or changes.
                  </span>
                  {instead}
                </span>
              )
              // Why its auto-merge stopped is said above: not twice.
              : off && !(stopped && p.auto_merge_stopped?.reason === off) && <span class="off">Merge is off: {off}.</span>}
            {!compact && links}
          </span>
        </div>
      </div>
    </div>
  );
}

function PrPictureViewer({ p, index, onStep, onClose }: {
  p: Pr; index: number; onStep: (i: number) => void; onClose: () => void;
}) {
  const out = leftOut(p);
  const other = otherSide(p, index, out);
  const list = (p.pictures ?? []).map((x, i) => {
    const got = prPictures.value.get(pictureKey(p, i));
    return { caption: x.caption, side: x.side, src: got?.src, message: out(i)
      ? leftOutText(x.caption, x.too_tall ?? got?.tooTall, p.poster.label, !!x.too_tall) : got?.error };
  });
  const segment = <span class="pm-seg" role="group" aria-label="Which picture">
    {(["before", "after"] as const).map((side) => {
      const on = list[index].side === side;
      return <button key={side} type="button" class={cx(on && "on")} aria-pressed={on} disabled={!on && other === null}
        onClick={() => { if (!on && other !== null) onStep(other); }}>{side === "before" ? "Before" : "After"}</button>;
    })}
  </span>;
  return <PictureViewer pictures={list} index={index} segment={segment}
    description={<>{target(p)} · {pairText(p, index)} · ← → switch</>}
    ariaLabel={`${list[index].side === "before" ? "Before" : "After"}: ${list[index].caption}`}
    onStep={(dir) => onStep(stepPicture(p, index, dir, out))} onClose={onClose} />;
}
