import {
  arrivalText, autoMergeEnd, canArmMerge, checksText, lostClickEnd, lostClickText, makesWay, stoppedText, prBadgeCount, resultNotDelivered, PostBook, stillNew,
  banner, canMerge, leftOutOf, leftOutText, cardState, dotClass, firstLine, pillMark, toldText, groupOf, nextReady, offReason, otherSide, pairs, pairText, rules, sortMerged,
  sortWaiting, stepPicture, tagText, viewOrder, worthShowing,
} from "./prs_model.ts";
import type { Pr, PrRead, PrVerdict } from "./types.ts";

function equal(a: unknown, b: unknown) {
  if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(`Expected ${JSON.stringify(b)}, got ${JSON.stringify(a)}`);
}

const HEAD = "9f3c2ab0c41d9e77b2a5f08c3d6e19a4b7f2c5d8";
const read = (over: Partial<PrRead> = {}): PrRead => ({
  at: 5, state: "OPEN", draft: false, head_sha: HEAD, base: "master", mergeable: "MERGEABLE", merge_state: "CLEAN",
  title: "Show a word count under each note", url: "https://github.com/acme/notes-app/pull/214", author: "builder-2",
  additions: 86, deletions: 12, files: 4, checks: { total: 3, passed: 3, failed: 0, running: 0 }, ...over,
});
const ok: PrVerdict = { ok: true, state: "pass", commit: "pass", base: "pass", checks: "pass" };

function pr(id: number, over: Partial<Pr> = {}): Pr {
  return {
    id, card: `P${id}`, status: "waiting", created_at: id * 1000, updated_at: id * 1000,
    poster: { label: "builder-2", session_id: 3, kind: "codex", agent_id: 7 }, repo: "acme/notes-app", number: 200 + id,
    head_sha: HEAD, summary: "s", who_notices: "w", tests: "t", undo: "u", after_merge: "a", post: 1,
    github: read(), verdict: ok, ...over,
  };
}

Deno.test("a card's state comes from its status, its refusal and its last read", () => {
  equal(cardState(pr(1)), "ready");
  equal(canMerge(pr(1)), true);
  equal(cardState(pr(1, { github: undefined, verdict: undefined })), "reading");
  equal(cardState(pr(1, { verdict: { ...ok, ok: false, checks: "wait", reason: "a check is still running" } })), "running");
  equal(cardState(pr(1, { verdict: { ...ok, ok: false, checks: "fail", reason: "1 of 3 checks failed" } })), "blocked");
  // A refusal stands until a later read passes (the backend clears it then).
  equal(cardState(pr(1, { refused: { at: 9, reason: "it conflicts with master" } })), "refused");
  equal(canMerge(pr(1, { refused: { at: 9, reason: "x" } })), false);
  for (const status of ["stale", "merging", "merged", "closed"] as const) equal(canMerge(pr(1, { status })), false);
  equal(cardState(pr(1, { status: "changes_asked" })), "gone");
});

Deno.test("waiting cards: ready first, then can't merge yet, then not now; oldest first in each", () => {
  const list = sortWaiting([
    pr(1, { later: 5 }), pr(2, { verdict: { ...ok, ok: false, checks: "wait" } }), pr(3), pr(4, { status: "stale" }), pr(5),
    pr(6, { status: "merged" }), pr(7, { status: "changes_asked" }), pr(8, { status: "closed" }),
  ]);
  equal(list.map((p) => p.id), [3, 5, 2, 4, 1]);
  equal(list.map(groupOf), ["ready", "ready", "cant", "cant", "later"]);
  const merged = sortMerged([pr(1, { status: "merged", merge: { at: 1, sha: HEAD, done_at: 50 } }),
    pr(2, { status: "merged", merge: { at: 1, sha: HEAD, done_at: 90 } }), pr(3)]);
  equal(merged.map((p) => p.id), [2, 1]);
  equal(nextReady(list, list[0])?.id, 5);
});

Deno.test("a card merged from this window keeps its place in the waiting strip, so nothing shifts", () => {
  const cards = [pr(1), pr(2, { status: "merged" }), pr(3), pr(4, { status: "merged" })];
  equal(sortWaiting(cards).map((p) => p.id), [1, 3]);
  equal(sortWaiting(cards, new Set([2])).map((p) => p.id), [1, 2, 3]);
});

Deno.test("the tab shows while something waits or merged lately", () => {
  const now = 100 * 3600_000;
  equal(worthShowing([], now), false);
  equal(worthShowing([pr(1)], now), true);
  equal(worthShowing([pr(1, { status: "merged", updated_at: now - 3600_000 })], now), true);
  equal(worthShowing([pr(1, { status: "merged", updated_at: now - 25 * 3600_000 })], now), false);
  equal(worthShowing([pr(1, { status: "withdrawn" }), pr(2, { status: "changes_asked" })], now), false);
});

Deno.test("the four rules, in order, with the words the design gives", () => {
  equal(rules(pr(1, { github: undefined })), null);
  equal(rules(pr(1))!.map((r) => [r.mark, r.text, r.sha ?? ""]), [
    ["pass", "Open, and not a draft", ""], ["pass", "The commit builder-2 posted,", "9f3c2ab"],
    ["pass", "Fits onto master without conflicts", ""], ["pass", "Checks: 3 of 3 passed", ""],
  ]);
  const stale = rules(pr(1, { status: "stale", github: read({ head_sha: "e51a9b2" + HEAD.slice(7) }),
    verdict: { ...ok, ok: false, commit: "warn" } }))!;
  equal([stale[1].mark, stale[1].sha], ["warn", "e51a9b2"]);
  const none = rules(pr(1, { github: read({ checks: { total: 0, passed: 0, failed: 0, running: 0 } }), verdict: { ...ok, checks: "none" } }))!;
  equal([none[3].mark, none[3].text], ["none", "GitHub runs no checks here"]);
  const failed = rules(pr(1, {
    github: read({ draft: true, mergeable: "CONFLICTING", checks: { total: 3, passed: 2, failed: 1, running: 0, failing: ["lint"] } }),
    verdict: { ok: false, state: "fail", commit: "pass", base: "fail", checks: "fail", reason: "it is still a draft" },
  }))!;
  equal(failed.map((r) => r.text), ["Still a draft", "The commit builder-2 posted,", "Conflicts with master", "Checks: 1 of 3 failed (lint)"]);
  const running = rules(pr(1, { github: read({ mergeable: "UNKNOWN", checks: { total: 2, passed: 1, failed: 0, running: 1 } }),
    verdict: { ...ok, ok: false, base: "wait", checks: "wait" } }))!;
  equal([running[2].mark, running[3].text], ["wait", "Checks: 1 of 2 passed, 1 still running"]);
});

Deno.test("dots, tags, banners and why Merge is off", () => {
  equal(dotClass(pr(1)), "");
  equal(dotClass(pr(1, { github: read({ checks: { total: 0, passed: 0, failed: 0, running: 0 } }) })), "none");
  equal(dotClass(pr(1, { later: 3 })), "none");
  equal(dotClass(pr(1, { status: "stale" })), "warn");
  equal(dotClass(pr(1, { refused: { at: 1, reason: "x" } })), "bad");
  equal(tagText(pr(1, { verdict: { ...ok, ok: false, base: "fail" }, refused: { at: 1, reason: "x" } })).text, "conflict");
  equal(tagText(pr(1, { status: "merged" })), { text: "merged ✓", tone: "ok" });
  equal(offReason(pr(1)), null);
  equal(offReason(pr(1, { status: "stale" })), "new commits since it was posted");
  const clock = (at: number) => `t${at}`;
  equal(banner(pr(1), clock), null);
  equal(banner(pr(1, { status: "stale", stale_told: true }), clock)!.head, "Changed since it was posted: new commits");
  const refused = banner(pr(1, { refused: { at: 7, reason: "it conflicts with master", github_said: "not mergeable" }, merge: { at: 6, sha: HEAD } }), clock)!;
  equal(refused.head, "Not merged: it conflicts with master");
  equal(refused.body.includes("You clicked Merge at t6"), true);
  equal(refused.body.includes("builder-2 was told"), true);
});

Deno.test("pictures pair in posting order; the large view steps before 1, after 1, before 2…", () => {
  const pic = (side: "before" | "after") => ({ path: "/x.png", caption: side, side, file: "1/0.png" });
  const p = pr(1, { pictures: [pic("before"), pic("before"), pic("after"), pic("after"), pic("after")] });
  equal(pairs(p), [{ before: 0, after: 2 }, { before: 1, after: 3 }, { before: null, after: 4 }]);
  equal(viewOrder(p), [0, 2, 1, 3, 4]);
  equal(stepPicture(p, 4, 1), 0);
  equal(stepPicture(p, 0, -1), 4);
  equal(stepPicture(p, 2, 1), 1);
  equal(otherSide(p, 1), 3);
  equal(otherSide(p, 4), null);
  equal(pairText(p, 3), "pair 2 of 3");
  equal(pairs(pr(1)), []);
});

Deno.test("a picture left out for being too tall keeps its place: its pair's other side shows alone, the large view skips it", () => {
  const pic = (side: "before" | "after", tall = false) =>
    ({ path: "/x.png", caption: side, side, file: tall ? "" : "1/0.png", ...(tall ? { too_tall: { width: 390, height: 8000 } } : {}) });
  // Before 1 (one phone screen), after 1 (the whole page: left out), before 2, after 2 (a laptop).
  const p = pr(1, { pictures: [pic("before"), pic("after", true), pic("before"), pic("after")] });
  equal(pairs(p), [{ before: 0, after: 1 }, { before: 2, after: 3 }]);
  equal(viewOrder(p), [0, 2, 3]);
  equal(stepPicture(p, 0, 1), 2);
  equal(stepPicture(p, 0, -1), 3);
  equal(otherSide(p, 0), null);
  equal(otherSide(p, 2), 3);
  equal(pairText(p, 2), "pair 2 of 2");
  // A card stored before the rule: Muster sends only the size of picture 3, so it is left out too.
  const old = pr(2, { pictures: [pic("before"), pic("after"), pic("before"), pic("after")] });
  const out = leftOutOf(old, (i) => i === 3);
  equal(viewOrder(old, out), [0, 1, 2]);
  equal(otherSide(old, 2, out), null);
  equal(stepPicture(old, 2, 1, out), 0);
  // The large view stood on picture 3 before it turned out too tall: it still steps on.
  equal(stepPicture(old, 3, 1, out), 0);
  equal(stepPicture(old, 3, -1, out), 2);
  // Both sides of a pair left out: stepping goes past the pair.
  const both = leftOutOf(old, (i) => i === 2 || i === 3);
  equal(stepPicture(old, 1, 1, both), 0);
  equal(stepPicture(old, 0, -1, both), 1);
  equal(stepPicture(old, 0, 1, () => true), 0);
  equal(leftOutText("The whole page", { width: 390, height: 8000 }, "builder-2", true),
    "Left out: “The whole page” is 390 × 8000 px, too tall to read here. builder-2 was told to post a crop of one screen instead.");
  equal(leftOutText("The whole page", { width: 390, height: 8000 }, "builder-2", false),
    "Not shown: “The whole page” is 390 × 8000 px, too tall to read here. Ask builder-2 for a crop of one screen.");
});

Deno.test("an unknown result, a restart and GitHub's words are told as they are", () => {
  const clock = (at: number) => `t${at}`;
  const unknown = banner(pr(1, { refused: { at: 7, reason: "gh didn't answer in time", unknown: true }, merge: { at: 6, sha: HEAD } }), clock)!;
  equal(unknown.head, "Not known yet: gh didn't answer in time");
  equal(unknown.body.includes("Nothing was merged"), false);
  equal(unknown.body.includes("may still merge"), true);
  const restart = banner(pr(1, { refused: { at: 7, reason: "the merge didn't start: Muster restarted first", not_told: true } }), clock)!;
  equal(restart.body.includes("builder-2 wasn't told"), true);
  equal(firstLine("X is not mergeable: policy.\nadd the `--auto` flag.\nadd the `--admin` flag."), "X is not mergeable: policy.");
  const said = banner(pr(1, { refused: { at: 7, reason: "GitHub refused the merge", github_said: "X is not mergeable.\nuse `--admin`" } }), clock)!;
  equal(said.body.includes("--admin"), false);
  equal(said.body.includes("GitHub said: “X is not mergeable.”"), true);
  // Whether the poster got the message, from the card's own record.
  const note = (status: string, n?: string) => [{ kind: "merged" as const, at: 1, from: "muster", delivery: { status, note: n } as never }];
  equal(toldText(pr(1, { outbox: note("delivered") }), "merged"), "builder-2 was told");
  equal(toldText(pr(1, { outbox: note("pending") }), "merged"), "builder-2 is being told");
  equal(toldText(pr(1, { outbox: note("undelivered", "not delivered: the agent was removed") }), "merged"),
    "Muster couldn't tell builder-2: the agent was removed");
});

Deno.test("auto-merge and an incomplete reply fail the first rule; pills carry a glyph and a word", () => {
  equal(rules(pr(1, { github: read({ auto_merge: true }), verdict: { ...ok, ok: false, state: "fail" } }))![0].text,
    "Auto-merge is on for it on GitHub");
  equal(rules(pr(1, { github: read({ incomplete: true }), verdict: { ...ok, ok: false, state: "fail" } }))![0].text,
    "GitHub's reply lacked something Muster checks");
  equal(pillMark(pr(1)), { glyph: "✓", cls: "", status: "checks passed" });
  equal(pillMark(pr(1, { status: "stale" })).glyph, "!");
  equal(pillMark(pr(1, { refused: { at: 1, reason: "x" }, verdict: { ...ok, ok: false, base: "fail" } })).glyph, "✕");
  equal(pillMark(pr(1, { later: 5 })).status, "not now, checks passed");
});

Deno.test("a post is new once: a refresh or a reload brings the same post again; posting again is new", () => {
  const book = new PostBook();
  equal(book.note(pr(1)), true);
  equal(book.note(pr(1, { updated_at: 9000, later: 5 })), false);
  equal(book.note(pr(1, { status: "merged" })), false);
  equal(book.note(pr(1, { post: 2 })), true);
  equal(book.note(pr(1, { post: 2 })), false);
  // A late copy of an older post is not new either.
  equal(book.note(pr(1, { post: 1 })), false);
  equal(book.note(pr(2)), true);
});

Deno.test("new posts drop out once their card stops waiting or is posted again", () => {
  const cards = new Map([
    [1, pr(1)], [2, pr(2, { status: "merged" })], [3, pr(3, { status: "withdrawn" })], [4, pr(4, { post: 2 })],
    [5, pr(5, { status: "stale" })], [6, pr(6, { status: "closed" })],
  ]);
  const list = [1, 2, 3, 4, 5, 6, 7].map((id) => ({ id, post: 1 }));
  equal(stillNew(list, cards).map((p) => p.id), [1, 5]);
});

Deno.test("a new card takes the stage only from nothing or a card that is done with", () => {
  equal(makesWay(undefined), true);
  equal(makesWay(pr(1, { status: "merged" })), true);
  equal(makesWay(pr(1, { status: "closed" })), true);
  equal(makesWay(pr(1, { status: "withdrawn" })), true);
  equal(makesWay(pr(1, { status: "changes_asked" })), true);
  equal(makesWay(pr(1)), false);
  equal(makesWay(pr(1, { status: "merging" })), false);
  equal(makesWay(pr(1, { status: "stale" })), false);
  equal(makesWay(pr(1, { refused: { at: 1, reason: "conflict" } })), false);
});

Deno.test("the toast names one new card, or counts several and names the first", () => {
  equal(arrivalText([pr(1)]), "New PR to merge: acme/notes-app #201");
  equal(arrivalText([pr(1), pr(2), pr(3)]), "3 new PRs to merge: acme/notes-app #201 and 2 more");
});


Deno.test("merged and changes-requested cards stay visible when their result needs attention", () => {
  const merged = pr(1, { status: "merged", outbox: [{ kind: "merged", at: 1, from: "muster",
    delivery: { status: "refused", note: "the agent was removed" } }] });
  const changes = pr(2, { status: "changes_asked", outbox: [{ kind: "changes_asked", at: 2, from: "human",
    delivery: { status: "refused", retry_at: 600_002 } }] });
  equal(prBadgeCount([merged, changes, pr(3)]), 2);
  equal(resultNotDelivered(merged), true);
  equal(resultNotDelivered(changes), false);
  equal(sortWaiting([changes, merged]).map(p => p.id), [2]);
  equal(worthShowing([merged], Number.MAX_SAFE_INTEGER), true);
});

// ---------- "Merge when checks complete" ----------

const waits: PrVerdict = { ...ok, ok: false, checks: "wait", reason: "a check is still running" };
const running = (over: Partial<Pr> = {}) =>
  pr(1, { github: read({ checks: { total: 3, passed: 1, failed: 0, running: 2 } }), verdict: waits, ...over });
const set = { at: 40, sha: HEAD, post: 1, base: "master" };

Deno.test("only a card whose checks still run can be set to merge; once set it waits by itself", () => {
  equal(canArmMerge(running()), true);
  for (const p of [pr(1), running({ refused: { at: 1, reason: "x" } }), running({ status: "stale" }), running({ merge_when_ready: set }),
    pr(1, { verdict: { ...ok, ok: false, checks: "fail" } }), running({ verdict: { ...waits, base: "fail" } })]) equal(canArmMerge(p), false);
  const armed = running({ merge_when_ready: set });
  equal(cardState(armed), "armed");
  equal(canMerge(armed), false);
  // Also in the moment between its checks passing and the merge.
  equal(cardState(pr(1, { merge_when_ready: set })), "armed");
  // It stays where it was in the list, and isn't counted.
  equal(groupOf(armed), groupOf(running()));
  equal(sortWaiting([pr(2), armed]).map((p) => p.id), [2, 1]);
  equal([prBadgeCount([pr(2), running()]), prBadgeCount([pr(2), armed])], [2, 1]);
  equal([dotClass(armed), tagText(armed).text, offReason(armed)], ["run", "merges after checks", "it merges when its checks complete"]);
  equal(banner(armed, (at) => `t${at}`)!.body.startsWith("You clicked at t40."), true);
});

Deno.test("how far the checks are", () => {
  equal(checksText(running()), "1 of 3 checks passed · 2 running");
  equal(checksText(pr(1, { github: read({ checks: { total: 1, passed: 1, failed: 0, running: 0 } }) })), "1 of 1 check passed");
  // All passed, and set to merge: Muster looks once more, in case GitHub lists another check.
  equal(checksText(pr(1, { merge_when_ready: { ...set, passed: { at: 50, total: 1 } }, github: read({ checks: { total: 1, passed: 1, failed: 0, running: 0 } }) })),
    "1 of 1 check passed · looking once more");
  equal(checksText(pr(1, { merge_when_ready: { ...set, passed: { at: 50, total: 1, missing: "CI / integration" } }, github: read({ checks: { total: 1, passed: 1, failed: 0, running: 0 } }) })),
    "A check is missing · looking once more");
  equal(checksText(running({ read_error: { at: 9, text: "offline" } })), "Couldn't read GitHub, trying again");
  equal(checksText(pr(1, { github: undefined })), "Reading GitHub…");
});

Deno.test("a card whose auto-merge stopped says when and why, and what is next", () => {
  const clock = (at: number) => `t${at}`;
  const a = { at: 90, armed_at: 40, reason: "1 of 3 checks failed" };
  const failed = running({ verdict: { ...ok, ok: false, checks: "fail", reason: a.reason }, auto_merge_stopped: a });
  const b = banner(failed, clock)!;
  equal([b.tone, b.head], ["stopped", "Auto-merge stopped: 1 of 3 checks failed"]);
  equal(b.body, "You clicked “Merge when checks complete” at t40; it stopped at t90, before merging. The rule that fails is marked below.");
  equal(banner(running({ auto_merge_stopped: a }), clock)!.body.endsWith("set it again below."), true);
  equal(banner(pr(1, { auto_merge_stopped: a }), clock)!.body.endsWith("you can merge it."), true);
  equal(banner(running({ status: "stale", auto_merge_stopped: a, stale_told: true }), clock)!.body.endsWith("Muster told builder-2."), true);
  // Not on a card set again, merging, merged or closed, nor beside a refusal, which says more.
  for (const over of [{ merge_when_ready: set }, { status: "merging" }, { status: "merged" }, { status: "closed" },
    { refused: { at: 99, reason: "x" } }] as Partial<Pr>[]) equal(stoppedText(running({ auto_merge_stopped: a, ...over }), clock), null);
});

Deno.test("a merge GitHub didn't confirm is not called stopped, and is followed until a read tells", () => {
  const end = (over: Partial<Pr>) => autoMergeEnd(pr(1, over), 40, 1);
  const merge = { at: 80, sha: HEAD, armed_at: 40, sent_at: 82 };
  const unknown = { at: 91, reason: "Muster couldn't read the result back from GitHub", unknown: true };
  const e = end({ refused: unknown, merge })!;
  equal([e.level, e.show, e.unsure], ["warn", true, 91]);
  equal(e.text, "Muster asked GitHub to merge acme/notes-app #201 but couldn't confirm it. Check again shows whether it merged");
  // Read again, and still open: GitHub may be slow, so it isn't over. Then it merged.
  equal(end({ merge }), undefined);
  equal(end({ status: "stale", merge }), undefined);
  equal(end({ status: "merged", merge: { ...merge, commit: HEAD } }), { level: "success", text: "Merged acme/notes-app #201 after checks passed", show: false });
  // Known not to have merged (`sent_at` is gone), closed, or taken over by another click.
  equal(end({ refused: { at: 92, reason: "GitHub refused the merge" }, merge: { at: 80, sha: HEAD, armed_at: 40 } })!.level, "error");
  equal(end({ status: "closed", closed: { at: 92, reason: "closed on GitHub" }, merge })!.text, "Auto-merge stopped on acme/notes-app #201: closed on GitHub");
  equal(end({ refused: unknown, merge: { at: 95, sha: HEAD, sent_at: 96 } }), null);
});

Deno.test("a click whose answer was lost: unknown until the card tells, and then which it was", () => {
  const was = { kind: "set" as const, post: 1, sha: HEAD };
  equal(lostClickText(was).startsWith("Muster's answer was lost, so it may be set to merge."), true);
  equal(lostClickText({ ...was, kind: "cancel" }).includes("its auto-merge may still be on"), true);
  const toast = (level: string, text: string, show: boolean) => ({ level, text, show });
  const a = { at: 90, armed_at: 40, reason: "1 of 3 checks failed" };
  const merge = { at: 80, sha: HEAD, armed_at: 40 };
  // Nothing new about the card yet, then a list that shows it as it was: Muster never got the click.
  equal(lostClickEnd(running(), was, false), undefined);
  equal(lostClickEnd(running(), was, true), toast("warn", "acme/notes-app #201 isn't set to merge: Muster didn't get your click", true));
  // It did, whatever came of it since.
  equal(lostClickEnd(running({ merge_when_ready: set }), was, false), toast("success", "acme/notes-app #201 is set: it merges when its checks complete", false));
  equal(lostClickEnd(running({ auto_merge_stopped: a }), was, true), toast("warn", "Auto-merge stopped on acme/notes-app #201: 1 of 3 checks failed", true));
  equal(lostClickEnd(running({ auto_merge_stopped: a }), { ...was, stopped: 40 }, true)!.text.includes("isn't set to merge"), true);
  equal(lostClickEnd(pr(1, { status: "merging", merge }), was, true), undefined);
  equal(lostClickEnd(pr(1, { status: "merged", merge }), was, true), toast("success", "Merged acme/notes-app #201 after checks passed", false));
  // Cancel.
  const c = { ...was, kind: "cancel" as const };
  equal(lostClickEnd(running({ merge_when_ready: set }), c, false), undefined);
  equal(lostClickEnd(running({ merge_when_ready: set }), c, true), toast("warn", "acme/notes-app #201 is still set to merge: Muster didn't get your Cancel", true));
  equal(lostClickEnd(running(), c, false), toast("success", "Auto-merge of acme/notes-app #201 is cancelled", false));
  // It ended by itself first (said already), or the card is another one now, or gone.
  for (const over of [{ status: "merging", merge }, { status: "merged", merge }, { auto_merge_stopped: a }] as Partial<Pr>[]) equal(lostClickEnd(running(over), c, true), null);
  for (const k of [was, c]) {
    for (const over of [{ post: 2 }, { head_sha: "1".repeat(40) }, { status: "withdrawn" }] as Partial<Pr>[]) equal(lostClickEnd(running(over), k, true), null);
    equal([lostClickEnd(undefined, k, false), lostClickEnd(undefined, k, true)], [undefined, null]);
  }
});

Deno.test("the toast for how an auto-merge ended", () => {
  const end = (over: Partial<Pr>) => autoMergeEnd(running(over), 40, 1);
  const merge = { at: 80, sha: HEAD, armed_at: 40 };
  // Still on its way.
  equal(end({ merge_when_ready: set }), undefined);
  equal(end({ status: "merging", merge }), undefined);
  equal(end({ status: "merged", merge }), { level: "success", text: "Merged acme/notes-app #201 after checks passed", show: false });
  const stop = (reason: string, level = "warn", show = true) => ({ level, text: `Auto-merge stopped on acme/notes-app #201: ${reason}`, show });
  const a = { at: 90, armed_at: 40, reason: "1 of 3 checks failed" };
  equal(end({ auto_merge_stopped: a }), stop("1 of 3 checks failed"));
  equal(end({ status: "stale", auto_merge_stopped: { ...a, reason: "it has new commits since it was posted" } }),
    stop("it has new commits since it was posted"));
  equal(end({ refused: { at: 91, reason: "GitHub refused the merge" }, merge }), stop("GitHub refused the merge", "error"));
  equal(end({ status: "closed", closed: { at: 91, reason: "closed on GitHub" } }), stop("closed on GitHub"));
  equal(end({ status: "withdrawn" }), stop("builder-2 withdrew it", "warn", false));
  // The human's own doing, a new post, or an older stop: no toast.
  for (const over of [{}, { status: "changes_asked" }, { status: "rejected" }, { post: 2, auto_merge_stopped: a },
    { auto_merge_stopped: { ...a, armed_at: 7 } }, { status: "merging", merge: { at: 80, sha: HEAD } }] as Partial<Pr>[]) equal(end(over), null);
});

Deno.test("a refused auto-merge names both moments", () => {
  const b = banner(pr(1, { refused: { at: 91, reason: "GitHub refused the merge" }, merge: { at: 80, sha: HEAD, armed_at: 40 } }), (at) => `t${at}`)!;
  equal(b.body.startsWith("You clicked “Merge when checks complete” at t40, and its checks passed at t80."), true);
});
