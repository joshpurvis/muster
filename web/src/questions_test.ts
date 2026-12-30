import {
  afterAnswer, ageText, blockers, choose, draftFor, howText, matrixLetters, pickedText, readyToSend, sendsText, sortAnswered, sortOpen, typeWords,
  notDelivered, progressLabel, questionBadgeCount, whatHappened, whoText,
} from "./questions_model.ts";
import { QuestionPictureCache } from "./question_pictures.ts";
import type { Question, SessionInfo } from "./types.ts";

function equal(a: unknown, b: unknown) {
  if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(`Expected ${JSON.stringify(b)}, got ${JSON.stringify(a)}`);
}
function assert(value: unknown, message: string) {
  if (!value) throw new Error(message);
}

function q(id: number, over: Partial<Question> = {}): Question {
  return {
    id, number: `Q${id}`, status: "open", created_at: id * 1000, updated_at: id * 1000,
    asker: { label: "writer", session_id: 3, kind: "codex", agent_id: 7 },
    question: "Which heading goes on the sign-up card?", context: "c", example: "e", kind: "pick_one",
    options: [{ letter: "a", text: "Heading one", why: "Approved already." }, { letter: "b", text: "Heading two" }],
    pick: ["a"], if_no_answer: "The build waits.", area: "other", note_to_self: "on a edit cards.md",
    ...over,
  };
}

Deno.test("picture cache evicts least recently viewed slides by payload and coalesces requests", async () => {
  const calls: string[] = [];
  const cache = new QuestionPictureCache((id, index) => {
    calls.push(`${id}:${index}`);
    return Promise.resolve(String(id).repeat(1024));
  }, 2048);
  await Promise.all([cache.load(1, 0), cache.load(1, 0)]);
  await cache.load(2, 1);
  await cache.load(1, 0);
  await cache.load(3, 0);
  await cache.load(1, 0);
  await cache.load(2, 1);
  equal(calls, ["1:0", "2:1", "3:0", "2:1"]);
  for (let id = 4; id <= 30; id++) await cache.load(id, 0);
  await cache.load(1, 0);
  equal(calls.at(-1), "1:0");
});

Deno.test("transient RPC and image decode failures can be retried", async () => {
  let calls = 0;
  const cache = new QuestionPictureCache(() => {
    if (++calls === 1) return Promise.reject(Error("Disconnected"));
    return Promise.resolve("data:" + calls);
  });
  equal(await cache.load(8, 1).catch(e => e.message), "Disconnected");
  equal(await cache.load(8, 1), "data:2");
  cache.invalidate(8, 1, "data:2");
  equal(await cache.load(8, 1), "data:3");
  cache.invalidate(8, 1, "data:2");
  equal(await cache.load(8, 1), "data:3");
});

Deno.test("notes alone enable Send and survive changing picks and words", () => {
  const question = q(1);
  const empty = { pick: [], words: "", option_notes: { a: " " } };
  equal(readyToSend(question, empty), false);
  const draft = { ...empty, option_notes: { b: "Keep", a: "Too long" } };
  equal(readyToSend(question, draft), true);
  equal(sendsText(question, draft), "Sends no picks and notes on a, b.");
  const withWords = typeWords(choose(question, draft, "a"), "Revise");
  equal(withWords.option_notes, draft.option_notes);
  equal(sendsText(question, choose(question, withWords, "b")), "Sends b) Heading two, your words and notes on a, b.");
});

const session = (state: SessionInfo["state"]) => ({ id: 3, state } as SessionInfo);

Deno.test("answered questions show progress and mark only open reminders as stalled", () => {
  const answered = q(1, { status: "answered" });
  equal(progressLabel(answered), null);
  equal(progressLabel({ ...answered, follow_through: null }), null);
  for (const [stage, label] of [
    ["pending", "In progress"], ["merged", "Merged"], ["staging_verified", "Staging verified"],
    ["blocked", "Blocked"], ["done", "Done"], ["not_applicable", null],
  ] as const) {
    equal(progressLabel({ ...answered, follow_through: { stage, updated_at: 1 } }), label);
  }
  const merged = { stage: "merged" as const, updated_at: 1 };
  equal(progressLabel({ ...answered, follow_through: { ...merged, stalled_card_id: 4 } }), "Stalled");
  equal(progressLabel({ ...answered, follow_through: { ...merged, dismissed: true } }), "Merged");
});

Deno.test("a blocked question links the question and the card it waits for, in that order", () => {
  const names = (f: Parameters<typeof blockers>[0]) => blockers(f).map((b) => [b.kind, b.id, b.label]);
  const blocked = { stage: "blocked" as const, updated_at: 1 };
  equal(names(blocked), []);
  equal(names({ ...blocked, blocked_by: 12 }), [["question", 12, "Q12"]]);
  equal(names({ ...blocked, blocked_by_card: 5 }), [["card", 5, "A5"]]);
  // The two are numbered apart, so both can have the same number.
  equal(names({ ...blocked, blocked_by_card: 5, blocked_by: 5 }), [["question", 5, "Q5"], ["card", 5, "A5"]]);
});

Deno.test("open questions: holding up work first, oldest first in each; answered newest first", () => {
  const list = sortOpen([q(1), q(2, { holding_up: "the build" }), q(3), q(4, { holding_up: "a merge" }),
    q(5, { status: "answered" })]);
  equal(list.map((x) => x.id), [2, 4, 1, 3]);
  const at = (n: number) => ({ picked: [], words: "x", how: "tab" as const, at: n, delivery: { status: "pending" as const } });
  equal(sortAnswered([q(1, { status: "answered", answer: at(5) }), q(2, { status: "answered", answer: at(9) }), q(3)])
    .map((x) => x.id), [2, 1]);
});

Deno.test("the draft starts at the asker's pick; picking several ticks and unticks; something must be there to send", () => {
  const one = q(1);
  const d = draftFor(one, new Map());
  equal(d, { pick: ["a"], words: "" });
  assert(readyToSend(one, d), "the asker's pick is ready to send");
  equal(choose(one, d, "b").pick, ["b"]);
  assert(!readyToSend(one, { pick: [], words: "  " }), "nothing picked, no words");
  assert(readyToSend(one, { pick: [], words: "ask the lead" }), "own words alone");
  const many = q(2, { kind: "pick_several", pick: ["a", "b"] });
  equal(choose(many, { pick: ["a", "b"], words: "" }, "a").pick, ["b"]);
  equal(choose(many, { pick: ["b"], words: "" }, "a").pick, ["a", "b"]);
  const own = q(3, { kind: "own_words", options: [], pick: [] });
  equal(draftFor(own, new Map()), { pick: [], words: "" });
  assert(!readyToSend(own, { pick: ["a"], words: "" }), "own words need words");
  equal(pickedText(one, ["b"]), ["b) Heading two"]);
  // Typing answers instead of the preselected pick ("or in your own words"); a click after that adds an option.
  const typed = typeWords(d, "No, hold it");
  equal(typed, { pick: [], words: "No, hold it" });
  equal(sendsText(one, typed), "Sends your words only.");
  const both = choose(one, typed, "b");
  equal(sendsText(one, both), "Sends b) Heading two, with your words.");
  equal(typeWords(both, "No, hold it for now").pick, ["b"]);
  equal(sendsText(one, d), "Sends a) Heading one.");
  // An option's link reads as its label in the preview, as on the card.
  const linked = q(4, { options: [{ letter: "a", text: "Keep [the old card](muster://panel/9)" }, { letter: "b", text: "New" }] });
  equal(sendsText(linked, { pick: ["a"], words: "" }), "Sends a) Keep the old card.");
  // Clicking the chosen option again unchooses it.
  equal(choose(one, d, "a").pick, []);
  equal(whoText(q(4, { passed_on_by: { label: "lead", session_id: 1, kind: "claude" } })), "writer, passed on by lead");
});

Deno.test("after you answer: how the answer will reach the asker as it is now", () => {
  const one = q(1);
  equal(afterAnswer(one, session("working"), false, false).tone, "busy");
  assert(afterAnswer(one, session("working"), false, false).text.includes("when its current step ends"), "working");
  equal(afterAnswer(one, session("idle"), false, false).tone, "warm");
  assert(afterAnswer(one, session("idle"), false, true).text.includes("gone cold"), "cold");
  assert(afterAnswer(one, session("exited"), true, true).text.includes("asleep"), "asleep");
  assert(afterAnswer(one, undefined, false, false).text.includes("starts it and reaches it by name"), "a named agent not running");
  const plain = q(2, { asker: { label: "Claude (fix)", session_id: 9, kind: "claude" } });
  assert(afterAnswer(plain, undefined, false, false).text.includes("reach nobody"), "an ended top-level session");
  const child = q(3, { asker: { label: "Claude (fix)", session_id: 9, kind: "claude", parent_id: 2 } });
  assert(afterAnswer(child, undefined, false, false).text.includes("session that started it"), "an ended plain session");
  equal(afterAnswer(one, session("idle"), false, false, true).tone, "gone");
  // The backend says an answer now starts a new conversation (cold and large): said instead.
  const big = { ...one, asker_now: { state: "idle" as const, running: true, asleep: false, cold: true,
    new_conversation: { why: "the old one was cold and large, about 216k tokens and idle 3 h", size_k: 216 } } };
  equal(afterAnswer(big, session("idle"), false, true).text, "writer is idle and its conversation has gone cold and is large (about 216k): " +
    "your answer starts it in a new conversation, which reads its notes first.");
  equal(afterAnswer(big, session("exited"), true, true).text, "writer is asleep and its conversation has gone cold and is large (about 216k): " +
    "your answer starts it in a new conversation, which reads its notes first.");
  // Busy right now: the busy line, whatever an older reading said.
  equal(afterAnswer(big, session("working"), false, true).tone, "busy");
  // An ended session's answer goes to its lead, which it starts afresh: the lead is named.
  const ended = q(6, { asker: { label: "Claude (fix)", session_id: 9, kind: "claude", parent_id: 2 },
    asker_now: { state: "exited", running: false, asleep: false, cold: false,
      new_conversation: { why: "the old one was cold and large, about 150k tokens and idle 2 h", size_k: 150, asleep: false, to: "lead" } } });
  equal(afterAnswer(ended, undefined, false, false).text, "The session that asked has ended, so your answer goes to the session that " +
    "started it. lead is idle and its conversation has gone cold and is large (about 150k): your answer starts it in a new conversation, " +
    "which reads its notes first.");
});

Deno.test("only permanent, undismissed failures keep an answered question in Needs you", () => {
  for (const status of ["undelivered", "refused"] as const) {
    const answer = { picked: ["a"], words: "", how: "tab" as const, at: 100, delivery: { status } };
    const failed = q(1, { status: "answered", answer });
    equal(questionBadgeCount([failed]), 1);
    for (const delivery of [{ status, retry_at: 200 }, { status, dismissed_at: 300 }]) {
      equal(notDelivered(delivery), false);
      equal(questionBadgeCount([{ ...failed, answer: { ...answer, delivery } }]), 0);
    }
  }
});

Deno.test("an answer's how and what happened, in plain words", () => {
  const now = new Date(2026, 10, 16, 14, 30).getTime();
  const at = new Date(2026, 10, 16, 14, 2).getTime();
  const base = { picked: ["a"], words: "", at, delivery: { status: "pending" as const } };
  const tab = q(1, { status: "answered", answer: { ...base, how: "tab" } });
  equal(howText(tab, now), "You answered it here, 14:02.");
  assert(whatHappened(tab, now).text.includes("you can undo it"), "pending");
  const chat = q(2, {
    status: "answered",
    answer: { ...base, words: "no price", how: "chat", recorded_by: { label: "lead", session_id: 1, kind: "claude" } },
  });
  equal(howText(chat, now), `You told lead in chat ("no price"); lead recorded it here, 14:02.`);
  const queued = q(3, { status: "answered", can_undo: true, answer: { ...base, how: "tab", delivery: { status: "delivered", to: "writer", msg_id: 4 } } });
  assert(whatHappened(queued, now).text.startsWith("Waiting for writer"), "queued");
  const read = { ...queued, can_undo: false, read_at: at };
  equal(whatHappened(read, now).text, "writer read it at 14:02.");
  const failed = q(4, {
    status: "answered", can_undo: true,
    answer: { ...base, how: "tab", delivery: { status: "refused", to: "writer", note: "not delivered to writer: the daily cap" } },
  });
  equal(whatHappened(failed, now), { warn: true, text: "It didn't reach writer: the daily cap. Undo it to answer again." });
  const retry = q(6, { status: "answered", answer: { ...base, how: "tab",
    delivery: { status: "refused", to: "writer", note: "daily cap", retry_at: now } } });
  equal(whatHappened(retry, now), { warn: true, text: "It didn't reach writer: daily cap. Muster tries again at 14:30." });
  equal(notDelivered(failed.answer?.delivery), true);
  equal(notDelivered(retry.answer?.delivery), false);
  const dismissed = q(8, {
    status: "answered", can_undo: false,
    answer: { ...base, how: "tab", delivery: { status: "undelivered", to: "writer", note: "not delivered: the agent writer that asked no longer exists", dismissed_at: now } },
  });
  equal(notDelivered(dismissed.answer?.delivery), false);
  equal(whatHappened(dismissed, now), { text: "It didn't reach writer: the agent writer that asked no longer exists. Dismissed 14:30." });
  equal(questionBadgeCount([q(7), failed, retry, dismissed, read]), 2);
  equal(questionBadgeCount([q(7), dismissed, read]), 1);
  equal(questionBadgeCount([q(7), { ...failed, status: "open", answer: undefined }, read]), 2);
  // Started in a new conversation for it: said first, read or not.
  const fresh = { why: "the old one was cold and large, about 216k tokens and idle 3 h", replaces: "c-1" };
  const started = q(5, {
    status: "answered",
    answer: { ...base, how: "tab", delivery: { status: "delivered", to: "builder-2", msg_id: 9, fresh,
      note: "started builder-2 in a new conversation, because the old one was cold and large, about 216k tokens and idle 3 h; typed into builder-2 as message 9" } },
  });
  equal(whatHappened(started, now).text, "Muster started builder-2 in a new conversation for it, because the old one was cold and large, " +
    "about 216k tokens and idle 3 h. Delivered to builder-2.");
  equal(whatHappened({ ...started, read_at: at }, now).text, "Muster started builder-2 in a new conversation for it, because the old one " +
    "was cold and large, about 216k tokens and idle 3 h. builder-2 read it at 14:02.");
});

Deno.test("ages read like the mock", () => {
  equal([ageText(20_000), ageText(25 * 60_000), ageText(153 * 60_000), ageText(120 * 60_000), ageText(50 * 3600_000)],
    ["just now", "25 min", "2 h 33 min", "2 h", "2 d"]);
});

Deno.test("matrix columns follow the dock on narrow cards and cards with more than four choices", () => {
  const card = q(1);
  equal(matrixLetters(card, false, "b"), ["a", "b"]);
  equal(matrixLetters(card, true, "b"), ["b"]);
  card.options = [..."abcdef"].map((letter) => ({ letter, text: letter }));
  equal(matrixLetters(card, false, "e"), ["e"]);
  equal(matrixLetters(card, true, ""), ["a"]);
  equal(matrixLetters(q(2, { options: [], kind: "own_words" }), false, ""), ["after"]);
});
