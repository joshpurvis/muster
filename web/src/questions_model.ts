// The Questions tab's pure part (docs/UI.md "Questions"): ordering, drafts and the words on the
// page, with no signals, RPC or DOM, so tests import it alone. questions.ts re-exports it.

import { linkLabels } from "./links.ts";
import type { AgentState, FollowThrough, Question, QuestionAnswer, SessionInfo } from "./types.ts";

/** How long an answer waits before it is sent (`questions::TAB_HOLD`), for the words on screen. */
export const HOLD_SECONDS = 8;

/** Holding up work first, then the rest; oldest first in each. */
export function sortOpen(qs: Iterable<Question>): Question[] {
  return [...qs].filter((q) => q.status === "open")
    .sort((a, b) => Number(!a.holding_up) - Number(!b.holding_up) || a.created_at - b.created_at || a.id - b.id);
}

/** Newest answer first. */
export function sortAnswered(qs: Iterable<Question>): Question[] {
  return [...qs].filter((q) => q.status === "answered")
    .sort((a, b) => (b.answer?.at ?? b.updated_at) - (a.answer?.at ?? a.updated_at) || b.id - a.id);
}

export function progressLabel(q: Question) {
  const f = q.follow_through;
  if (q.status !== "answered" || !f || f.stage === "not_applicable") return null;
  if (f.stalled_card_id != null) return "Stalled";
  return {
    pending: "In progress",
    merged: "Merged",
    staging_verified: "Staging verified",
    done: "Done",
    blocked: "Blocked",
  }[f.stage];
}

/** What a blocked question waits for, each with the name its link shows. */
export function blockers(f: FollowThrough): { kind: "question" | "card"; id: number; label: string }[] {
  return [
    ...(f.blocked_by != null ? [{ kind: "question" as const, id: f.blocked_by, label: `Q${f.blocked_by}` }] : []),
    ...(f.blocked_by_card != null ? [{ kind: "card" as const, id: f.blocked_by_card, label: `A${f.blocked_by_card}` }] : []),
  ];
}

export function hasOptionMedia(q: Question) {
  return q.options.some((o) => o.video || o.pictures?.length);
}

export interface Draft {
  option_notes?: Record<string, string>;
  /** Most recently ticked first, followed by any remaining picks from the asker or Undo. */
  pick: string[];
  words: string;
}

/** The draft of `q`: what was picked or typed, else the asker's pick, ready to send. */
export function draftFor(q: Question, all: Map<number, Draft>): Draft {
  return all.get(q.id) ?? { pick: q.kind === "own_words" ? [] : [...q.pick], words: "" };
}

/** A click on option `letter`: tick or untick it (pick several), else choose it (again: unchoose
 * it, to answer in words alone). */
export function choose(q: Question, d: Draft, letter: string): Draft {
  if (q.kind !== "pick_several") return { ...d, pick: d.pick.includes(letter) ? [] : [letter] };
  const pick = d.pick.includes(letter) ? d.pick.filter((l) => l !== letter) : [letter, ...d.pick];
  return { ...d, pick };
}

/** New words typed into the box. The first words typed replace the chosen options ("or answer in
 * your own words"): typing "No, hold it" under a preselected "a) Yes, merge it" never sends a
 * as well. An option clicked after that is sent with the words. */
export function typeWords(d: Draft, words: string): Draft {
  return { ...d, pick: d.words.trim() === "" && words.trim() !== "" ? [] : d.pick, words };
}

export function cleanNotes(d: Draft) {
  return Object.fromEntries(Object.entries(d.option_notes ?? {})
    .map(([key, value]) => [key, value.trim()]).filter(([, value]) => value));
}

/** What Send would send, in words, under the box: options as the card shows them (a link as its
 * label, links.ts `linkLabels`). */
export function sendsText(q: Question, d: Draft): string {
  const picked = pickedText(q, [...d.pick].sort()).map(linkLabels);
  const words = d.words.trim();
  const notes = Object.keys(cleanNotes(d)).sort();
  if (notes.length) {
    const selection = picked.length ? picked.join(", ") : "no picks";
    return `Sends ${selection}${words ? ", your words" : ""} and notes on ${notes.join(", ")}.`;
  }
  if (!picked.length) return words ? "Sends your words only." : "";
  return words ? `Sends ${picked.join(", ")}, with your words.` : `Sends ${picked.join(", ")}.`;
}

/** Is there something to send? Own words need words; the rest a pick, words or notes. */
export function readyToSend(q: Question, d: Draft): boolean {
  return q.kind === "own_words" ? d.words.trim() !== "" : d.pick.length > 0 || d.words.trim() !== "" || Object.keys(cleanNotes(d)).length > 0;
}

/** "just now", "25 min", "2 h 33 min", "3 d". */
export function ageText(ms: number): string {
  const min = Math.floor(Math.max(0, ms) / 60_000);
  if (min < 1) return "just now";
  if (min < 60) return `${min} min`;
  const h = Math.floor(min / 60);
  if (h < 24) return min % 60 ? `${h} h ${min % 60} min` : `${h} h`;
  return `${Math.floor(h / 24)} d`;
}

/** "14:02" today, else "15 Nov 23:10". */
export function clockText(at: number, now: number = Date.now()): string {
  const d = new Date(at);
  const time = d.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });
  if (d.toDateString() === new Date(now).toDateString()) return time;
  return `${d.getDate()} ${d.toLocaleString("en-GB", { month: "short" })} ${time}`;
}

/** The asker, and the lead that passed it on. */
export function whoText(q: Question): string {
  return q.passed_on_by ? `${q.asker.label}, passed on by ${q.passed_on_by.label}` : q.asker.label;
}

/** "a) Yes, merge it" for each picked letter. */
export function pickedText(q: Question, letters: string[]): string[] {
  return letters.map((l) => {
    const o = q.options.find((x) => x.letter === l);
    return o ? `${l}) ${o.text}` : l;
  });
}

const BUSY: ReadonlySet<AgentState> = new Set(["working", "starting"]);
const PROMPT: ReadonlySet<AgentState> = new Set(["needs_approval", "asking_question"]);

/**
 * "After you answer": where the asker is now, and so how the answer reaches it. `s` is the
 * asker's session as this window has it (live), `asleep` whether that named agent sleeps, `cold`
 * whether its prompt cache has gone cold (the next message re-reads its whole conversation).
 * When the backend says an answer now starts it in a new conversation (`asker_now.new_conversation`,
 * the rule its delivery applies: cold and large), the line says so instead.
 */
export function afterAnswer(q: Question, s: SessionInfo | undefined, asleep: boolean, cold: boolean, agentGone = false):
  { tone: "warm" | "busy" | "cold" | "gone"; text: string } {
  const who = q.asker.label;
  const named = q.asker.agent_id != null;
  if (named && agentGone) {
    return { tone: "gone", text: `The agent ${who} was removed, so your answer would reach nobody. It is kept here.` };
  }
  const fresh = q.asker_now?.new_conversation;
  const startsFresh = (state: string) =>
    `${fresh?.to ?? who} is ${state} and its conversation has gone cold and is large${fresh?.size_k != null ? ` (about ${fresh.size_k}k)` : ""}: ` +
    "your answer starts it in a new conversation, which reads its notes first.";
  if (asleep) {
    if (fresh) return { tone: "cold", text: startsFresh("asleep") };
    return { tone: "cold", text: `${who} is asleep. Your answer wakes it${cold ? "; its memory of this has gone cold, so it re-reads its conversation first" : ""}.` };
  }
  if (!s || s.state === "exited") {
    // The answer goes to the lead of the asker that ended, and starts the lead afresh.
    if (fresh?.to) {
      return { tone: "cold", text: `The session that asked has ended, so your answer goes to the session that started it. ${startsFresh(fresh.asleep ? "asleep" : "idle")}` };
    }
    return named
      ? { tone: "cold", text: `${who} isn't running. Your answer starts it and reaches it by name.` }
      : q.asker.parent_id == null
      ? { tone: "gone", text: "The session that asked has ended, and nothing started it, so your answer would reach nobody. It is kept here." }
      : { tone: "cold", text: "The session that asked has ended. Your answer goes to the session that started it, if that still runs." };
  }
  if (BUSY.has(s.state)) return { tone: "busy", text: `${who} is working. Your answer reaches it when its current step ends.` };
  if (PROMPT.has(s.state)) {
    return { tone: "busy", text: `${who} is waiting on a prompt in its tab. Your answer reaches it once that is dealt with.` };
  }
  if (s.state === "stuck" || s.state === "error") {
    return { tone: "busy", text: `${who} looks stuck. Your answer waits until it is between steps.` };
  }
  if (fresh) return { tone: "cold", text: startsFresh("idle") };
  if (cold) {
    return { tone: "cold", text: `${who} is idle and its memory of this has gone cold: your answer makes it re-read its conversation first.` };
  }
  return { tone: "warm", text: `${who} is idle. Your answer reaches it as soon as it is sent.` };
}

/** "How": who answered, where and when. */
export function howText(q: Question, now: number = Date.now()): string {
  const a = q.answer;
  if (!a) return "";
  const when = clockText(a.at, now);
  if (a.how === "tab") return `You answered it here, ${when}.`;
  if (a.how === "default") return `Nobody answered by ${when}, so the asker's default was taken.`;
  const by = a.recorded_by?.label ?? "An agent";
  if (!a.words) return `${by} recorded your answer from chat, ${when}.`;
  return `You told ${by} in chat ("${a.words}"); ${by} recorded it here, ${when}.`;
}

/** A refusal stays amber while a retry is scheduled. Dismissed failures no longer warn. */
export function notDelivered(d?: Pick<QuestionAnswer["delivery"], "status" | "retry_at" | "dismissed_at">): boolean {
  return (d?.status === "refused" || d?.status === "undelivered") && d.retry_at == null && d.dismissed_at == null;
}

export function questionBadgeCount(qs: Iterable<Question>): number {
  let n = 0;
  for (const q of qs) {
    if (q.status === "open" || (q.status === "answered" && notDelivered(q.answer?.delivery))) n++;
  }
  return n;
}

/** The last wake at the 24-hour deadline expires the answer without sending again. */
export function retryText(next: number, created: number, now: number): string {
  const action = next >= created + 24 * 60 * 60_000 ? "The retry period ends" : "Muster tries again";
  return `${action} at ${clockText(next, now)}.`;
}

/** "What happened": where the answer is on its way to the asker. `warn`: it didn't arrive. */
export function whatHappened(q: Question, now: number = Date.now()): { text: string; warn?: boolean } {
  const a = q.answer;
  if (!a) return { text: "" };
  const to = a.delivery.to ?? q.asker.label;
  // A new conversation Muster started for it (src/relay.rs): said first, whatever came after.
  const fresh = a.delivery.fresh ? `Muster started ${to} in a new conversation for it, because ${a.delivery.fresh.why}. ` : "";
  switch (a.delivery.status) {
    case "pending":
      return { text: `Goes to ${to} in a few seconds. Until then, and until ${to} reads it, you can undo it.` };
    case "delivering":
      return { text: `On its way to ${to} now.` };
    case "delivered":
      if (q.read_at) return { text: `${fresh}${to} read it at ${clockText(q.read_at, now)}.` };
      if (q.can_undo) return { text: `${fresh}Waiting for ${to} to finish its current step. Until it reads the answer you can undo it.` };
      if (fresh) return { text: `${fresh}Delivered to ${to}.` };
      return { text: a.delivery.note ? `Delivered: ${a.delivery.note}.` : `Delivered to ${to}.` };
    case "not_needed":
      return { text: a.delivery.note ?? "Nothing to send: the one who recorded it is the asker." };
    case "refused":
    case "undelivered": {
      const reason = (a.delivery.note ?? "no reason given").replace(/^not delivered( to [^:]+)?: /, "");
      if (a.delivery.dismissed_at != null) {
        return {
          text: `${fresh}It didn't reach ${to}: ${reason}. Dismissed ${clockText(a.delivery.dismissed_at, now)}.`,
        };
      }
      return {
        warn: true,
        text: `${fresh}It didn't reach ${to}: ${reason}.` +
          (a.delivery.retry_at != null ? ` ${retryText(a.delivery.retry_at, a.at, now)}` : q.can_undo ? " Undo it to answer again." : ""),
      };
    }
  }
}

/** One comparison column for a small card or a long list of options. Own words has a single outcome. */
export function matrixLetters(q: Question, narrow: boolean, shown: string): string[] {
  const letters = q.options.map((o) => o.letter);
  if (!letters.length) return ["after"];
  if (narrow || letters.length > 4) return [letters.includes(shown) ? shown : letters[0]];
  return letters;
}
