import { item, shownQuestionOption } from "./cards_model.ts";
import { githubTitle, titleOf } from "./prs_model.ts";
import type { Pr, Question } from "./types.ts";

function equal(a: unknown, b: unknown) {
  if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(`Expected ${JSON.stringify(b)}, got ${JSON.stringify(a)}`);
}

const pr = (over: Partial<Pr>) => ({
  id: 3, card: "P3", status: "waiting", repo: "bakery/order-form", number: 53, summary: "s", created_at: 1, updated_at: 1,
  poster: { label: "builder", session_id: 2, kind: "codex" }, ...over,
} as Pr);
const github = { title: "perf(menu): lazy-decode thumbs" } as Pr["github"];

Deno.test("a PR card's headline is its own title, then GitHub's, then what names the pull request", () => {
  const title = "The cake menu opens faster", subject = "Opening the menu";
  const headlines = (over: Partial<Pr>) => [item(pr(over)).title, titleOf(pr(over))];
  equal(headlines({ title, github, subject }), [title, title]);
  // Before the first read of GitHub too.
  equal(headlines({ title }), [title, title]);
  // Cards posted without a title, or stored before there were any.
  equal(headlines({ github, subject }), [github!.title, github!.title]);
  equal(headlines({ subject }), [subject, "bakery/order-form #53"]);
  equal(headlines({}), ["bakery/order-form #53", "bakery/order-form #53"]);
});

Deno.test("GitHub's title goes to Details only when the card's own title replaces it", () => {
  equal(githubTitle(pr({ title: "The cake menu opens faster", github })), github!.title);
  equal(githubTitle(pr({ title: github!.title, github })), undefined);
  equal(githubTitle(pr({ title: "The cake menu opens faster" })), undefined);
  equal(githubTitle(pr({ github })), undefined);
});

Deno.test("narrow question comparison follows the picked option, preview, or recommended pick", () => {
  const q = {
    options: [{ letter: "a", text: "One" }, { letter: "b", text: "Two" }, { letter: "c", text: "Three" }],
    pick: ["a"],
  } as Question;
  equal(shownQuestionOption(q, []), "a");
  equal(shownQuestionOption(q, ["b"]), "b");
  equal(shownQuestionOption(q, ["c", "a"]), "c");
  equal(shownQuestionOption(q, ["b"], "c"), "c");
  // Unknown preview or pick falls back cleanly.
  equal(shownQuestionOption(q, ["b"], "z"), "b");
  equal(shownQuestionOption({ ...q, pick: ["c"] } as Question, []), "c");
});
