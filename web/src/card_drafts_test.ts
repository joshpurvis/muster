import { effect } from "@preact/signals";
import { askDraft, dropCardDrafts, rejectDraft, setAskDraft, setRejectDraft } from "./card_drafts.ts";
import { cardTab } from "./layout/tree.ts";

function equal(a: unknown, b: unknown) {
  if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(`Expected ${JSON.stringify(b)}, got ${JSON.stringify(a)}`);
}

Deno.test("an Ask for changes form keeps its words per card until it is sent, left with Back or closed", () => {
  const one = cardTab("pr", 1), two = cardTab("pr", 2);
  // What a card's view draws, and draws again when a second view of it is built (a moved tab).
  const drawn: (string | null)[] = [];
  const stop = effect(() => { drawn.push(askDraft(one, 1)); });
  setAskDraft(one, 1, "");
  setAskDraft(one, 1, "Keep the old label");
  setAskDraft(two, 1, "Smaller diff");
  stop();
  equal(drawn.slice(0, 3), [null, "", "Keep the old label"]);
  equal([askDraft(one, 1), askDraft(two, 1)], ["Keep the old label", "Smaller diff"]);
  // Posted again: the form was about the earlier post.
  equal(askDraft(one, 2), null);
  setAskDraft(one, 1, null);
  equal([askDraft(one, 1), askDraft(two, 1)], [null, "Smaller diff"]);
  dropCardDrafts(two);
  equal(askDraft(two, 1), null);
});

Deno.test("a reason typed for Reject is kept per card, also between kinds with the same id", () => {
  const pr = cardTab("pr", 1), question = cardTab("question", 1);
  setRejectDraft(pr, "Wrong branch");
  equal([rejectDraft(pr), rejectDraft(question)], ["Wrong branch", ""]);
  setRejectDraft(question, "Not needed");
  setRejectDraft(pr, "");
  equal([rejectDraft(pr), rejectDraft(question)], ["", "Not needed"]);
  dropCardDrafts(question);
  equal(rejectDraft(question), "");
});
