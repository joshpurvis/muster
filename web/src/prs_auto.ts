// "Merge when checks complete" and its Cancel, clicked in this window (docs/UI.md "PRs to merge").
// Muster answers each with the card. When that answer is lost on the way (the connection dropped, or
// it timed out), Muster may have done it all the same: the card then says the outcome is unknown,
// and the next list of cards settles it, with a toast that says which it was.
import { effect, signal, untracked } from "@preact/signals";
import { armMergeWhenReady, cancelMergeWhenReady, loadPrs, type LostClick, lostClickEnd, lostClickText, prs, prsLoads, target } from "./prs.ts";
import { toastWhenSeen } from "./prs_notice.ts";
import { rpc, RpcError } from "./rpc.ts";
import { toast } from "./state.ts";
import type { Pr } from "./types.ts";

/** Clicks whose answer was lost, by card id, until the card shows what came of them. `loads`: the
 * lists of cards this window had then. */
export const lostClicks = signal<ReadonlyMap<number, LostClick & { loads: number }>>(new Map());

const without = (id: number) => {
  const m = new Map(lostClicks.peek());
  m.delete(id);
  return m;
};

async function click(p: Pr, kind: LostClick["kind"], send: () => Promise<Pr>) {
  if (lostClicks.peek().has(p.id)) lostClicks.value = without(p.id);
  try {
    await send();
  } catch (e) {
    // Muster's own refusal, or never sent (`armMergeWhenReady` from a window that isn't connected).
    if (!(e instanceof RpcError) || e.answered) {
      const why = e instanceof Error ? e.message : String(e);
      toast("error", kind === "set" ? `Couldn't set ${target(p)} to merge: ${why}` : why);
      return;
    }
    const was = { kind, post: p.post, sha: p.head_sha, stopped: p.auto_merge_stopped?.armed_at, loads: prsLoads.peek() };
    // The card's own change got here before the connection went: it shows what came of the click.
    if (lostClickEnd(prs.peek().get(p.id), was, false) !== undefined) return;
    lostClicks.value = new Map(lostClicks.peek()).set(p.id, was);
    toast("warn", `${target(p)}: ${lostClickText(was)}`, 8000);
    // Timed out on a connection that is still there: no new list would come by itself.
    if (rpc.isOpen) void loadPrs();
  }
}

/** The click on "Merge when checks complete", for what card `p` shows. Says itself how it went wrong. */
export const setAutoMerge = (p: Pr, base: string) =>
  click(p, "set", () => armMergeWhenReady({ id: p.id, sha: p.head_sha, base, post: p.post }));
/** The click on its Cancel. */
export const cancelAutoMerge = (p: Pr) => click(p, "cancel", () => cancelMergeWhenReady(p));

effect(() => {
  const cards = prs.value, loads = prsLoads.value;
  untracked(() => {
    for (const [id, was] of lostClicks.peek()) {
      const end = lostClickEnd(cards.get(id), was, loads > was.loads);
      if (end === undefined) continue;
      lostClicks.value = without(id);
      if (end) toastWhenSeen({ id, ...end });
    }
  });
});
