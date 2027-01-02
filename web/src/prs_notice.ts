// A toast for a new pull request card when the PRs to merge tab isn't on screen (docs/UI.md "PRs
// to merge", "A new card"): in the background, hidden by the human, or in a group another one
// covers. "New PR to merge: <repo> #<n>" with Show, which opens the tab on that card (a hidden tab
// comes back only then). One toast per post: several new cards share it ("3 new PRs to merge: …"),
// a card that stops waiting leaves it, a toast that has gone isn't named again, and a refresh or a
// reload of the list brings none. While the window itself is out of sight the
// toast waits until it is back. On screen, the tab says it itself (PrsView.tsx).
//
// Also a toast for how "Merge when checks complete" ended, for each card this window saw set: the
// human has moved on by then, so it shows wherever they are ("Merged <repo> #<n> after checks
// passed", or why it stopped, with Show). When GitHub was asked but didn't confirm the merge, a toast
// says that, and the card is followed on until a later read tells.
import { effect, signal, untracked } from "@preact/signals";
import { arrivalText, arrivedPrs, autoMergeEnd, type CardToast, prs, prsInView } from "./prs.ts";
import { dismissToastKey, toast, toasts } from "./state.ts";
import { openPrsTab } from "./actions.ts";

const KEY = "prs-arrived";
/** How long the toast stays. */
const SHOW_MS = 15_000;

const windowVisible = signal(document.visibilityState !== "hidden");
document.addEventListener("visibilitychange", () => {
  windowVisible.value = document.visibilityState !== "hidden";
});

/** Posts a toast (or the tab) has told about: `<id>:<post>`. */
const told = new Set<string>();
/** The posts the toast on screen names, oldest first: a toast that has gone (timed out, or
 * dismissed) is not named again; the next one names only what came after it. */
let batch: string[] = [];
const tag = (p: { id: number; post: number }) => `${p.id}:${p.post}`;
const showing = () => toasts.peek().some((t) => t.key === KEY);
const drop = () => {
  batch = [];
  if (showing()) dismissToastKey(KEY);
};

effect(() => {
  const list = arrivedPrs.value, inView = prsInView.value, visible = windowVisible.value;
  // The toasts are read and written untracked: this effect follows only the three above.
  untracked(() => {
    if (inView) {
      // The tab is on screen and says it itself.
      for (const p of list) told.add(tag(p));
      return drop();
    }
    const live = new Map(list.map((p) => [tag(p), p]));
    const was = showing() ? batch.filter((t) => live.has(t)) : [];
    // While the window is out of sight, new posts wait to be told.
    const fresh = visible ? list.filter((p) => !told.has(tag(p))).map(tag) : [];
    for (const t of fresh) told.add(t);
    const next = [...was, ...fresh];
    if (!next.length) return drop();
    if (next.join() === batch.join() && showing()) return;
    // A fresh toast (its own time again): its words and its Show name the same cards.
    const ps = next.map((t) => live.get(t)!);
    drop();
    batch = next;
    toast("info", arrivalText(ps), SHOW_MS, KEY, { label: "Show", run: () => openPrsTab(ps[0].id) });
  });
});

/** Cards seen set to merge when their checks complete, by id, until that has ended. */
const armed = new Map<number, { at: number; post: number; unsure?: number }>();
/** How those ended, until the window is in sight to say it. */
const ended = signal<(CardToast & { id: number })[]>([]);
/** Show toast `t` about card `t.id` once the window is in sight. */
export const toastWhenSeen = (t: CardToast & { id: number }) => { ended.value = [...ended.peek(), t]; };

effect(() => {
  const fresh = [];
  for (const p of prs.value.values()) {
    const was = armed.get(p.id);
    const end = was && autoMergeEnd(p, was.at, was.post);
    if (was && end?.unsure !== undefined) {
      // Said once. It may still merge: then that is said too.
      if (was.unsure === end.unsure) continue;
      was.unsure = end.unsure;
    } else if (end !== undefined) armed.delete(p.id);
    if (end) fresh.push({ id: p.id, level: end.level, text: end.text, show: end.show });
    if (p.merge_when_ready) armed.set(p.id, { at: p.merge_when_ready.at, post: p.post });
  }
  if (fresh.length) ended.value = [...ended.peek(), ...fresh];
});

effect(() => {
  const list = ended.value;
  if (!list.length || !windowVisible.value) return;
  untracked(() => {
    ended.value = [];
    for (const e of list) {
      toast(e.level, e.text, e.level === "success" ? 8000 : SHOW_MS, undefined,
        e.show ? { label: "Show", run: () => openPrsTab(e.id) } : undefined);
    }
  });
});
