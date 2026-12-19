// Dev-only: the mock daemon's questions for the human (docs/PROTOCOL.md "Questions"), in memory.
// Plausible, not exact: an answer from the tab waits `hold_ms` (8 s, as `questions::TAB_HOLD`;
// `mock.question_hold` changes it), then is "delivered": read at once by an idle asker, queued
// (and so still undoable) for a working one. `mock.question_post` and `mock.question_record`
// stand in for the agents' `post_question` and a lead's `record_answer`. dev/mock.ts routes
// `question.*` here. A question posted with `cold_k` has an asker whose conversation is cold and
// that large (thousands of tokens): the tab says the answer starts it in a new conversation, and
// its delivery does (src/relay.rs, the cold-answer rule).

import type { Question } from "../src/types.ts";

export interface QuestionDeps {
  now: () => number;
  broadcast: (event: string, data: unknown) => void;
  /** A mock session's label and state (undefined: none with that id). */
  session: (id: number) => { name: string; state: string; kind: string } | undefined;
}

/** A small picture for questions that carry one: an order card for a made-up bakery, drawn as SVG.
 *  All sample data here is invented; nothing is taken from a real job. */
const CARD_SVG = `<svg xmlns="http://www.w3.org/2000/svg" width="920" height="340" viewBox="0 0 920 340">
<rect width="920" height="340" fill="#fffaf2"/><rect x="18" y="18" width="884" height="304" rx="14" fill="none" stroke="#b5651d" stroke-width="4"/>
<text x="58" y="96" font-family="Inter, sans-serif" font-size="34" font-weight="700" fill="#2b1d12">Fresh bread on your doorstep</text>
<text x="58" y="142" font-family="Inter, sans-serif" font-size="17" fill="#4a3a2c">We bake on Thursday night and bring a box of three loaves to your door</text>
<text x="58" y="168" font-family="Inter, sans-serif" font-size="17" fill="#4a3a2c">before 8 on Friday. Skip any week you like.</text>
<rect x="58" y="200" width="132" height="44" rx="6" fill="#f2c46d"/><text x="76" y="228" font-family="Inter, sans-serif" font-size="16" font-weight="600" fill="#2b1d12">Order a box</text>
<text x="58" y="290" font-family="Inter, sans-serif" font-size="14" fill="#6b5a4a">Delivered in town · Pause any week · Loaves change with the season</text></svg>`;

/** Desktop order overview and the full single-column order sheet for the sample cards. */
function orderSheet(tall: boolean) {
  const w = tall ? 450 : 800, h = tall ? 1250 : 450;
  const loaves = ["Country sourdough", "Seeded rye", "Spelt tin", "Olive loaf", "Walnut levain", "Oat cob"];
  const rows = loaves.map((loaf, i) => {
    const x = tall ? 24 : 24 + (i % 3) * 254;
    const y = tall ? 184 + i * 173 : 178 + Math.floor(i / 3) * 110;
    return `<rect x="${x}" y="${y}" width="${tall ? 402 : 240}" height="${tall ? 151 : 96}" rx="6" fill="#fffdf8" stroke="#dbd3be"/>
      <text x="${x + 16}" y="${y + 36}" font-size="19">${loaf}</text>
      <text x="${x + 16}" y="${y + 68}" font-size="14" fill="#635c4c">${tall ? "Add to Friday’s box" : "Friday bake"}</text>`;
  }).join("");
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${w * 2}" height="${h * 2}" viewBox="0 0 ${w} ${h}" font-family="sans-serif" fill="#313424">
    <rect width="${w}" height="${h}" fill="#f2efdf"/><rect width="${w}" height="50" fill="#354533"/>
    <text x="24" y="32" font-size="18" fill="#fff">Loaf Box</text>
    <text x="24" y="106" font-family="serif" font-size="34">Friday’s bread box</text>
    <text x="24" y="143" font-size="16">Orders close Thursday at noon.</text>${rows}</svg>`;
}
const orderPictures = [
  { path: "/sample/friday-overview.svg", side: "before", caption: "Friday order overview" },
  { path: "/sample/friday-sheet.svg", side: "after", caption: "The full order sheet" },
];

function coastSlide(i: number, title: string) {
  const sky = ["#f8d398", "#92d6d5", "#ec9a7b", "#ada9d9"][i];
  return `<svg xmlns="http://www.w3.org/2000/svg" width="600" height="640" viewBox="0 0 600 640">
    <rect width="600" height="640" fill="${sky}"/>
    <circle cx="${430-i*75}" cy="262" r="78" fill="#fff3ca"/>
    <path fill="#348891" d="M0 292H600V640H0Z"/>
    <path fill="#70bdb0" d="M0 328Q270 285 600 318Q260 310 0 360ZM0 410Q380 340 600 390Q290 373 0 456Z"/>
    <path fill="#186079" d="M0 225L128 266L216 336H0ZM600 221L489 281L416 305H600Z"/>
    <path fill="#103d47" d="M600 333L445 373L342 449L167 505L0 540V640H600Z"/>
    <path fill="none" stroke="#edbd76" stroke-width="18" d="M608 384Q305 466 457 496T227 655"/>
    <g fill="#103d47" text-anchor="middle"><text x="300" y="68" font-family="sans-serif" font-size="19" font-weight="bold" letter-spacing="6">DRIFT / 0${i+1}</text>
    <text x="300" y="156" font-family="serif" font-size="76" font-style="italic">${title}</text></g></svg>`;
}

const batch = {
  asker_session: 1, asker: "studio", product: "Drift", project: "Drift",
  question: "Which stories should we publish this weekend?",
  context: "Choose the cuts that fit our coastal travel series. Leave a note on anything that needs another pass.",
  example: "Each pick goes into the weekend edition in its original format.",
  kind: "pick_several", pick: ["a"],
  options: [
    { text: "Daybreak", why: "A short loop opens on the sunrise.",
      video: { path: "/sample/daybreak.webm", caption: "Sunrise over the headland", duration_s: 4 } },
    { text: "The coast road", why: "Four stops along the shoreline.",
      pictures: ["The lookout", "Tidal pools", "The old light", "Last ferry"].map((caption, i) =>
        ({ path: `/sample/coast-${i}.svg`, caption })) },
  ],
  if_no_answer: "Hold both stories for next weekend.",
  note_to_self: "Schedule only the selected stories and revise the rest using the notes.",
};

export function questionMock(d: QuestionDeps) {
  const all = new Map<number, Question>();
  let next = 1;
  let holdMs = 8000;
  /** Questions whose asker's conversation is cold and large: its size in thousands of tokens. */
  const coldK = new Map<number, number>();
  const freshWhy = (k: number) => `the old one was cold and large, about ${k}k tokens and idle 3 h`;

  const view = (q: Question): Question => {
    const s = d.session(q.asker.session_id);
    const out: Question = { ...q, number: `Q${q.id}` };
    if (q.status === "open") {
      out.asker_now = s
        ? { session_id: q.asker.session_id, state: s.state as never, running: s.state !== "exited", asleep: false, cold: coldK.has(q.id),
          new_conversation: coldK.has(q.id) && s.state === "idle" ? { why: freshWhy(coldK.get(q.id)!), size_k: coldK.get(q.id)! } : null }
        : { state: "gone", running: false, asleep: false, cold: false };
    }
    return out;
  };
  const publish = (q: Question) => d.broadcast("question_upserted", view(q));
  const get = (id: number) => {
    const q = all.get(Number(id));
    if (!q) throw new Error(`no question Q${id} (see list_questions)`);
    return q;
  };

  function post(p: any): Question {
    const id = p.number ?? next;
    next = Math.max(next, id) + 1;
    const s = d.session(p.asker_session);
    const at = d.now() - (p.age_min ?? 0) * 60_000;
    const q: Question = {
      id, number: `Q${id}`, status: "open", created_at: at, updated_at: at,
      asker: { label: p.asker ?? s?.name ?? `session ${p.asker_session}`, session_id: p.asker_session, kind: (s?.kind ?? "codex") as never,
        ...(p.named ? { agent_id: 1000 + p.asker_session } : {}) },
      project:p.project, due_at:p.due_at, due_label:p.due_label, est_minutes:p.est_minutes, copy_blocks:p.copy_blocks, videos:p.videos, snoozed_until:p.snoozed_until,
      product: p.product, question: p.question, context: p.context, example: p.example, kind: p.kind ?? "pick_one",
      options: (p.options ?? []).map((o: any, i: number) => ({ letter: "abcdef"[i], text: o.text, pictures: o.pictures, video: o.video, costs: o.costs, needs_you: o.needs_you, ...(o.why ? { why: o.why } : {}) })),
      asked_as: p.asked_as, rewritten: p.rewritten, changes: p.changes, worked_example: p.worked_example, subject: p.subject, background: p.background, technical: p.technical,
      pick: p.pick ?? [], if_no_answer: p.if_no_answer, holding_up: p.holding_up, area: p.area ?? "other",
      pictures: p.pictures ?? (p.picture ? [{ path: "/home/user/shots/card.svg", caption: p.picture }] : undefined),
      links: p.links, details: p.details, note_to_self: p.note_to_self ?? "On a: update the card and rebuild the recipe pages.",
    };
    all.set(id, q);
    if (p.cold_k) coldK.set(id, Number(p.cold_k));
    publish(q);
    return view(q);
  }

  function deliver(q: Question) {
    const a = q.answer;
    if (!a || a.delivery.status !== "pending") return;
    const s = d.session(q.asker.session_id);
    const busy = !!s && ["working", "starting", "needs_approval", "asking_question"].includes(s.state);
    const k = busy ? undefined : coldK.get(q.id);
    const started = k ? `started ${q.asker.label} in a new conversation, because ${freshWhy(k)}; ` : "";
    a.delivery = { status: "delivered", to: q.asker.label, msg_id: 9000 + q.id, at: d.now(),
      note: busy ? `queued for ${q.asker.label}: typed in when it is between steps` : `${started}typed into ${q.asker.label}`,
      ...(k ? { fresh: { why: freshWhy(k), replaces: "conv-old" } } : {}) };
    q.can_undo = busy;
    q.read_at = busy ? null : d.now();
    q.updated_at = d.now();
    publish(q);
  }

  return {
    get,
    post,
    handle(method: string, p: any): unknown {
      switch (method) {
        case "mock.question_batch": return post(batch);
        case "question.list": {
          const want = p.status ?? "open";
          const qs = [...all.values()].filter((q) => want === "all" || q.status === want).sort((a, b) => a.id - b.id);
          return { questions: qs.map(view), shown: qs.length, total: qs.length };
        }
        case "question.snooze":
        case "question.unsnooze":
        case "question.reject": {
          const q = get(p.id);
          q.updated_at = Math.max(q.updated_at+1,d.now());
          q.snoozed_until = p.snoozed_until;
          if (method==="question.reject") {
            q.rejected={at:d.now(),reason:p.reason};
            q.status="rejected";
          }
          publish(q);
          return view(q);
        }
        case "question.get":
          return view(get(p.id));
        case "question.picture": {
          const q = get(p.id);
          const pic = [...(q.pictures ?? []), ...q.options.flatMap(o => o.pictures ?? [])][p.index];
          if (!pic) throw new Error(`Q${q.id} has no picture ${Number(p.index) + 1}`);
          const sample = orderPictures.find((item) => item.path === pic.path);
          const coast = pic.path?.match(/coast-(\d)/);
          const body = coast ? coastSlide(Number(coast[1]), pic.caption) : sample ? orderSheet(sample.side === "after")
            : pic.side === "after" ? CARD_SVG.replace("Order a box", "Choose loaves") : CARD_SVG;
          return { src: `data:image/svg+xml;charset=utf-8,${encodeURIComponent(body)}`, caption: pic.caption };
        }
        case "question.answer": {
          const q = get(p.id);
          if (q.status !== "open") throw new Error(`Q${q.id} was answered already`);
          const pick: string[] = p.pick ?? [];
          const words = String(p.words ?? "").trim();
          if (q.kind === "own_words" && !words) throw new Error(`Q${q.id} asks for your own words: type your answer first`);
          const option_notes = p.option_notes;
          if (!pick.length && !words && !Object.keys(option_notes ?? {}).length) throw new Error("pick an option or type your answer first");
          q.status = "answered";
          q.answer = { picked: [...pick].sort(), words, option_notes, how: "tab", at: d.now(),
            delivery: { status: "pending", note: `sent in ${holdMs / 1000} s unless you undo it` } };
          q.can_undo = true;
          q.updated_at = d.now();
          publish(q);
          const at = q.answer.at;
          setTimeout(() => { if (q.answer?.at === at) deliver(q); }, holdMs);
          return view(q);
        }
        case "question.undo": {
          const q = get(p.id);
          if (q.status !== "answered" || !q.answer) throw new Error(`Q${q.id} has no answer to take back`);
          if (!q.can_undo) throw new Error(`${q.asker.label} has read your answer to Q${q.id} already, so it can't be taken back`);
          q.status = "open";
          delete q.answer;
          delete q.can_undo;
          delete q.read_at;
          q.updated_at = d.now();
          publish(q);
          return view(q);
        }
        case "question.dismiss": {
          const strict = p.id != null && p.ids == null;
          const rawIds: number[] = strict ? [Number(p.id)] : p.id == null && Array.isArray(p.ids) ? p.ids.map(Number) : [];
          if (!rawIds.length) throw new Error("question.dismiss takes either id or ids");
          const unique = [...new Set(rawIds)];
          const dismissed: Question[] = [];
          let skipped = 0;
          for (const id of unique) {
            const q = all.get(id);
            if (!q) {
              if (strict) throw new Error(`no question Q${id}`);
              skipped++;
              continue;
            }
            const del = q.answer?.delivery;
            const eligible = q.status === "answered" && !!del &&
              (del.status === "refused" || del.status === "undelivered") &&
              del.retry_at == null && del.dismissed_at == null;
            if (!eligible) {
              if (strict) throw new Error(`Q${id} has no failed delivery waiting to be dismissed`);
              skipped++;
              continue;
            }
            del.dismissed_at = d.now();
            q.can_undo = false;
            q.updated_at = Math.max(q.updated_at + 1, d.now());
            publish(q);
            dismissed.push(view(q));
          }
          return { dismissed, skipped };
        }
        case "mock.question_post":
          return post(p);
        case "mock.question_hold":
          holdMs = Number(p.ms) || 0;
          return { hold_ms: holdMs };
        case "mock.question_delivery": {
          const q = get(p.id);
          if (!q.answer) throw new Error("answer the question first");
          q.answer.delivery = p.delivery;
          q.can_undo = q.answer.how === "tab" && p.delivery.status !== "delivered";
          q.read_at = p.delivery.status === "delivered" ? d.now() : null;
          q.updated_at = Math.max(q.updated_at + 1, d.now());
          publish(q);
          return view(q);
        }
        case "mock.question_follow_through": {
          const q = get(p.id);
          q.follow_through = p.follow_through;
          q.updated_at = Math.max(q.updated_at + 1, d.now());
          publish(q);
          return view(q);
        }
        case "mock.question_record": {
          // A lead records what the human said in chat.
          const q = get(p.id);
          q.status = "answered";
          q.answer = { picked: p.pick ?? [], words: p.words ?? "", option_notes: p.option_notes, how: "chat", at: d.now() - (p.ago_min ?? 0) * 60_000,
            recorded_by: { label: p.by ?? "lead", session_id: 0, kind: "claude" },
            delivery: { status: "delivered", to: q.asker.label, msg_id: 9000 + q.id, note: `typed into ${q.asker.label}` } };
          q.read_at = q.answer.at + 60_000;
          q.can_undo = false;
          publish(q);
          return view(q);
        }
      }
      throw new Error(`unknown method: ${method}`);
    },
  };
}

const pickupDays = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

/** Invented decision cards for mock.matrix_seed. The older shape exercises the original page. */
export const sampleQuestions = [
  {
    number: 41, asked_as: { question: "Which Friday mix goes in the weekly box?" }, rewritten: { by: "card-writer", at: 1 }, asker_session: 1, asker: "bakery planner", product: "Loaf Box", question: "How should people choose their Friday bread?",
    context: "The weekly box comes with three loaves chosen by the bakery.",
    example: "A household that likes rye can request a different mix before Thursday.",
    subject: "Inside the bread box", changes: [
      { what: "Loaf choices", today: { number: "1", text: "fixed mix of three loaves" },
        after: { a: { number: "3", text: "mixes to choose from" }, b: { number: "6", text: "loaves to mix and match" },
          c: { number: "1", text: "fixed mix, as today" } } },
      { what: "Cutoff", today: { text: "Thursday at noon" },
        after: { a: { text: "Thursday at noon" }, c: { text: "Thursday at noon" } } },
    ],
    worked_example: { case: "A household orders rye for Friday.", today: "Leave a note at checkout.",
      after: { a: "Choose the rye mix.", b: "Pick each loaf.", c: "Leave a note at checkout." } },
    options: [
      { text: "Offer three mixes", why: "The baker can pack each mix ahead of time.", needs_you: "Approve the three mixes",
        costs: { time: "One morning", money: "none", usage: "Three shelf labels", risk: "One mix may sell out" } },
      { text: "Choose each loaf", needs_you: "Approve the order form", costs: { time: "Two mornings", money: "none", usage: "Six shelf labels", risk: "Slower packing" } },
      { text: "Keep one mix", needs_you: "none", costs: { time: "none", money: "none", usage: "none", risk: "Requests can be missed" } },
    ],
    pictures: orderPictures.map((p) => ({ ...p, focus: { x: 18, y: 25 } })),
    pick: ["a"], if_no_answer: "The bakery keeps packing the same mix.", holding_up: "Friday’s order form",
    background: "Several households have asked for more rye.", technical: "The order form stores the chosen mix.",
  },
  { number: 42, asker_session: 1, asker: "bakery planner", product: "Loaf Box", question: "Which day should the bakery send its reminder?",
    pictures: orderPictures.map(({ path, caption }) => ({ path, caption })), context: "Orders close at noon on Thursday.", example: "A Wednesday reminder gives people a day to change their box.",
    options: [{ text: "Wednesday", why: "There is time to change an order." }, { text: "Thursday morning" }],
    pick: ["a"], if_no_answer: "Reminders keep going out on Wednesday." },
  { number: 43, asker_session: 1, asker: "bakery planner", product: "Loaf Box", kind: "pick_several",
    question: "Which days should the bakery offer pickup?",
    context: "The counter currently offers pickup on Monday mornings.",
    example: "A Tuesday pickup lets a household collect its box on the way to work.",
    options: [{ text: "Monday", why: "Households already collect their boxes on Mondays." },
      ...pickupDays.slice(1).map((text) => ({ text }))],
    changes: [{ what: "Pickup window", today: { number: "9–11", text: "on Monday" },
      after: Object.fromEntries(pickupDays.map((day, i) =>
        ["abcdef"[i], { text: `9–11 on ${day}` }])) }],
    pick: ["a"], if_no_answer: "Pickup stays on Monday mornings." },
];
