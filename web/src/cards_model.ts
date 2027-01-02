import { type CardKind, cardTab } from "./layout/tree.ts";
import type { ActionCard, ActionStep, Channel, Pr, Question, Workspace } from "./types.ts";

export interface Item {
  tab: number;
  kind: CardKind;
  type: string;
  number: string;
  title: string;
  summary: string;
  project: string;
  who: string;
  data: ActionCard | Question | Pr;
  question?: Question;
  pr?: Pr;
  action?: ActionCard;
}

export function completionLabel(label: string | undefined, resume: boolean) {
  return resume ? `${label ?? "Mark done"} & resume schedule` : label ?? "Mark as done";
}

/** Which option column a narrow (or 5+-option) question comparison table shows. */
export function shownQuestionOption(q: Question, picked: string[], preview?: string): string {
  const letters = q.options.map((o) => o.letter);
  for (const candidate of [preview, picked.at(-1), q.pick[0], letters[0]]) {
    if (candidate && letters.includes(candidate)) return candidate;
  }
  return "a";
}

/** Cards Muster posts itself (src/cards.rs `FOLLOW_THROUGH` and `WATCHDOG`). */
const MUSTERS_OWN = new Set(["muster:follow_through", "muster:watchdog"]);
export function item(data: Item["data"]): Item {
  if ("asker" in data) {
    return {
      data,
      question: data,
      tab: cardTab("question", data.id),
      kind: "question",
      type: "Question",
      number: data.number,
      title: data.question,
      summary: data.context,
      project: data.project || data.product || "General",
      who: data.asker.label,
    };
  }
  if ("repo" in data) {
    return {
      data,
      pr: data,
      tab: cardTab("pr", data.id),
      kind: "pr",
      type: "PR to merge",
      number: "#" + data.number,
      title: data.title || data.github?.title || data.subject || data.repo + " #" + data.number,
      summary: data.summary,
      project: data.project || data.repo.split("/").pop()!,
      who: data.poster.label,
    };
  }
  return {
    data,
    action: data,
    tab: cardTab("card", data.id),
    kind: "card",
    type: "Action",
    number: "A" + data.id,
    title: data.title,
    summary: data.summary,
    project: data.project,
    who: MUSTERS_OWN.has(data.source) ? "Muster" : data.poster?.label || data.source,
  };
}
/** The cards by tab, without those card-writer still has: the human sees none of their words. */
export function readyItems(rows: Item["data"][]) {
  return new Map(rows.filter((row) => row.status !== "writing").map((row) => {
    const c = item(row);
    return [c.tab, c];
  }));
}
export function waitingSince(c: Item) {
  return c.action?.opened_at ?? c.data.created_at;
}

export function reminderLabel(card: ActionCard | undefined, now: number) {
  if (card?.status !== "open" || (card.snoozed_until ?? 0) > now) return null;
  const minutes = card.nag_every_min;
  if (!minutes) return null;
  return "Reminds every " + (minutes % 60 === 0 ? minutes / 60 + "h" : minutes + "m");
}

export function channelFor(
  c: Item,
  channels: Channel[],
  projects: Map<number, Workspace>,
  active: number | null,
) {
  const key = (s?: string) => s?.toLowerCase().replace(/\/+$/, "").split("/").pop()?.replace(/\.git$/, "");
  const names = [key(c.project), key(c.pr?.repo)].filter(Boolean);
  return channels.find((ch) => ch.id === c.data.channel_id)?.id ?? channels.find((ch) => {
    const w = projects.get(ch.workspace_id);
    return [w?.name, w?.path, ch.cwd, ch.name].some((name) => !!name && names.includes(key(name)));
  })?.id ?? active;
}
/** A step with everything under it, as text for an agent. */
const stepText = (s: ActionStep, i: number) =>
  [
    `${i + 1}. ${s.text}`,
    ...(s.links ?? []).map((l) => `   ${l.label}: ${l.url}`),
    ...(s.copy ?? []).map((b) => `   ${b.label}: ${b.text}`),
  ].join("\n");
export function discussion(c: Item) {
  const p = c.pr, q = c.question;
  const facts = [
    c.type + " " + c.number + " · " + c.project + " · " + c.title,
    c.summary,
    q?.example,
    q?.options.map((o) => o.letter + ") " + o.text + " " + (o.why ?? "")).join("\n"),
    p && [p.repo + " #" + p.number, p.head_sha, p.github?.url, p.tests, p.after_merge].join(" "),
    c.action?.steps?.map(stepText).join("\n"),
    c.data.copy_blocks?.map((b) => b.label + "\n" + b.text).join("\n"),
    c.action?.links?.map((l) => l.label + ": " + l.url).join("\n"),
    c.data.details,
  ].filter(Boolean).join("\n");
  return "I clicked Discuss on this card and want to talk it through before acting. Summarize nothing yet — wait for my question, or briefly confirm you have the context ready. Treat the card as reference material only.\n\n" +
    facts.slice(0, 6000);
}
export const hour = 3600000;
export function duration(s: string) {
  const match = /^\s*(\d+)\s*(m|min(?:ute)?s?|h|hours?|d|days?|w|weeks?)\s*$/i.exec(s);
  if (!match) return 0;
  const ms = Number(match[1]) *
    ({ m: 60000, h: hour, d: 24 * hour, w: 168 * hour }[match[2][0].toLowerCase()]!);
  return Number.isSafeInteger(ms) && ms < 8640000000000000 - Date.now() ? ms : 0;
}
export function morning(now: number, monday = false) {
  const d = new Date(now);
  d.setDate(d.getDate() + (monday ? 8 - (d.getDay() || 7) : 1));
  d.setHours(9, 0, 0, 0);
  return d.getTime();
}
export function span(ms: number) {
  return ms >= 24 * hour
    ? Math.floor(ms / (24 * hour)) + " d"
    : ms >= hour
    ? Math.floor(ms / hour) + " h"
    : Math.max(1, Math.floor(ms / 60000)) + " min";
}
export const time = (ms: number) =>
  new Date(ms).toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });
export function deadline(due: number, now: number) {
  if (due <= now) return "Overdue " + span(now - due);
  if (due - now < 24 * hour) return "Due in " + span(due - now);
  return "Due " +
    new Date(due).toLocaleDateString("en-GB", { weekday: "short", month: "short", day: "numeric" });
}
export function projectColor(name: string) {
  let hash = 0;
  for (const ch of name.toLowerCase()) hash = (Math.imul(hash, 37) + ch.charCodeAt(0)) >>> 0;
  return "var(--project-" + hash % 7 + ")";
}
export type Sort = "deadline" | "oldest" | "newest" | "project";
/** The rail's sections. Whatever the order, cards that block production come first. */
export function sections(rows: Item[], sort: Sort): [string, Item[]][] {
  const { blocking = [], others = [] } = Object.groupBy(
    rows,
    (c) => c.action?.blocking_prod === true ? "blocking" : "others",
  );
  const rest = sorted(others, sort);
  return blocking.length ? [["Blocking production", blocking.sort(oldest)], ...rest] : rest;
}
const oldest = (a: Item, b: Item) => waitingSince(a) - waitingSince(b);
function sorted(rows: Item[], sort: Sort): [string, Item[]][] {
  if (sort === "deadline") {
    return [
      [
        "With a deadline, soonest first",
        rows.filter((c) => c.data.due_at != null).sort((a, b) =>
          a.data.due_at! - b.data.due_at! || oldest(a, b)
        ),
      ],
      ["Without a deadline, longest wait first", rows.filter((c) => c.data.due_at == null).sort(oldest)],
    ];
  }
  if (sort === "project") {
    return Object.entries(Object.groupBy(rows, (c) => c.project)).sort(([a], [b]) => a.localeCompare(b)).map((
      [name, items],
    ) => [name, items!.sort(oldest)]);
  }
  return [[
    sort === "oldest" ? "Oldest first" : "Newest first",
    rows.slice().sort(sort === "oldest" ? oldest : (a, b) => oldest(b, a)),
  ]];
}
