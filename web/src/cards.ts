import { computed, effect, signal } from "@preact/signals";
import { rpc } from "./rpc.ts";
import { applyQuestion, notDelivered, questions } from "./questions.ts";
import { applyPr, cardState, prs, resultNotDelivered, stillWaits } from "./prs.ts";
import { type Item, readyItems, type Sort } from "./cards_model.ts";
import type { ActionCard, Pr, Question } from "./types.ts";
import { type CardKind, parseCardTab } from "./layout/tree.ts";

const cards = signal(new Map<number, ActionCard>());
export const railType = signal<CardKind | "all">("all");
export const railProject = signal("");
export const railSort = signal<Sort>("deadline");
export const sleeping = signal(false);
export const clock = signal(Date.now());
export const allItems = computed(() =>
  readyItems([...questions.value.values(), ...prs.value.values(), ...cards.value.values()])
);
/** Card-writer has this tab's card, so `allItems` leaves it out until the new words are in. */
export function withCardWriter(tab: number) {
  const { kind, id } = parseCardTab(tab)!;
  const rows: Map<number, { status: string }> = kind === "pr"
    ? prs.value
    : kind === "question"
    ? questions.value
    : cards.value;
  return rows.get(id)?.status === "writing";
}
export const openItems = computed(() =>
  Array.from(allItems.value.values()).filter((c) =>
    c.pr
      ? stillWaits(c.pr) || resultNotDelivered(c.pr)
      : c.data.status === "open" || notDelivered(c.question?.answer?.delivery)
  )
);
export const snoozed = (c: Item, now = clock.value) => (c.data.snoozed_until ?? 0) > now;
/** Muster merges it when its checks complete: the human has decided, so it isn't counted. */
export const merging = (c: Item) => !!c.pr && cardState(c.pr) === "armed";
export const actionItems = computed(() => openItems.value.filter((c) => !snoozed(c) && !merging(c)));
effect(() => {
  const now = clock.value;
  const wake = openItems.value.reduce(
    (next, c) => snoozed(c, now) ? Math.min(next, c.data.snoozed_until!) : next,
    now + 30000,
  );
  const timer = setTimeout(() => clock.value = Date.now(), Math.max(1, wake - Date.now()));
  return () => clearTimeout(timer);
});
export function applyCard(c: ActionCard) {
  if ((cards.peek().get(c.id)?.updated_at ?? -1) > c.updated_at) return;
  cards.value = new Map(cards.peek()).set(c.id, c);
}
export async function loadCards() {
  try {
    const result = await rpc.call<{ cards: ActionCard[] }>("card.list", { status: "open" });
    const listed = new Set(result.cards.map((r) => r.id));
    const next = new Map(cards.peek());
    for (const row of result.cards) {
      if ((next.get(row.id)?.updated_at ?? -1) <= row.updated_at) next.set(row.id, row);
    }
    cards.value = next;
    for (const c of next.values()) {
      if ((c.status === "open" || c.status === "writing") && !listed.has(c.id)) await fetchItem("card", c.id);
    }
  } catch (e) {
    console.warn("Could not load action cards", e);
  }
}
function apply(kind: CardKind, data: Item["data"]) {
  if (kind === "pr") applyPr(data as Pr);
  else if (kind === "question") applyQuestion(data as Question);
  else applyCard(data as ActionCard);
}
export async function fetchItem(kind: CardKind, id: number) {
  apply(kind, await rpc.call<Item["data"]>(kind + ".get", { id }));
}
export async function changeItem(c: Item, action: string, args: Record<string, unknown> = {}) {
  if (!rpc.isOpen) throw new Error("Reconnect to update this card.");
  const { resumed_schedule, ...row } = await rpc.call<Item["data"] & { resumed_schedule?: string }>(
    c.kind + "." + action,
    {
      id: c.data.id,
      post: c.pr?.post,
      updated_at: c.data.updated_at,
      ...args,
    },
  );
  apply(c.kind, row);
  return resumed_schedule;
}
