// What the human has typed on a card and not sent yet, by the card's tab id (tree.ts `cardTab`). It
// lives here because a card's view doesn't last: dragging its tab to another group, or showing
// another tab or channel, builds the view anew. A question's answer is kept the same way in
// questions.ts (`drafts`).
import { signal } from "@preact/signals";

/** The open "Ask for changes" forms: the post of the card each is about, and its words so far. */
const asks = signal<ReadonlyMap<number, { post: number; words: string }>>(new Map());

/** The words in card `tab`'s "Ask for changes" form, or null when it isn't open. A form belongs to
 * one post: posted again, the card starts without it. */
export function askDraft(tab: number, post: number): string | null {
  const a = asks.value.get(tab);
  return a?.post === post ? a.words : null;
}

/** Open the form or change its words; `null` (sent, or Back) closes it and drops them. */
export function setAskDraft(tab: number, post: number, words: string | null) {
  const next = new Map(asks.peek());
  if (words === null) next.delete(tab);
  else next.set(tab, { post, words });
  asks.value = next;
}

/** Reasons typed for Reject. The popover reads its own when it opens, so nothing has to redraw. */
const reasons = new Map<number, string>();

export const rejectDraft = (tab: number): string => reasons.get(tab) ?? "";

export function setRejectDraft(tab: number, reason: string) {
  if (reason) reasons.set(tab, reason);
  else reasons.delete(tab);
}

/** The human closed card `tab`: its unsent words go with it. */
export function dropCardDrafts(tab: number) {
  reasons.delete(tab);
  if (!asks.peek().has(tab)) return;
  const next = new Map(asks.peek());
  next.delete(tab);
  asks.value = next;
}
