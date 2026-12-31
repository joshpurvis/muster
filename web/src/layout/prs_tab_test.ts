// Migration from duplicate inbox pins to independent detail tabs.
import { loadChannelLayout, railSettings, reconcileChannels } from "./channels.ts";
import {
  addonTab,
  allSessions,
  cardTab,
  emptyLayout,
  noteId,
  noteTab,
  panelId,
  panelTab,
  parseCardTab,
  PRS_TAB,
  QUESTIONS_TAB,
  removeSession,
  sig,
  splitPane,
} from "./tree.ts";
import type { ActionCard, Channel } from "../types.ts";
import {
  channelFor,
  completionLabel,
  discussion,
  duration,
  hour,
  item,
  type Item,
  morning,
  readyItems,
  reminderLabel,
  sections,
  waitingSince,
} from "../cards_model.ts";
function equal(a: unknown, b: unknown) {
  if (JSON.stringify(a) !== JSON.stringify(b)) {
    throw Error("Expected " + JSON.stringify(b) + ", got " + JSON.stringify(a));
  }
}

Deno.test("legacy pins and empty splits disappear while card and add-on tabs survive a window reload", () => {
  const addon = addonTab("counter"), tab = cardTab("question", 5);
  const saved = {
    v: 2,
    active: 10,
    questions: false,
    questionsAt: { group: 1, index: 0 },
    pinned: { prs: { tab: PRS_TAB }, "addon:counter": { tab: addon } },
    rail: { side: "left", width: 371, hidden: true },
    layouts: {
      10: splitPane(emptyLayout([QUESTIONS_TAB, 1, addon, tab]), "right", PRS_TAB),
      20: emptyLayout([QUESTIONS_TAB, 2]),
    },
  };
  const tabs = [{ id: 1, channel: 10 }, { id: 2, channel: 20 }, {
    id: addon,
    channel: 10,
    pinned: "addon:counter",
  }];
  const s = loadChannelLayout(saved, [10, 20], tabs);
  equal(s.rail, { side: "left", hidden: true, width: 371 });
  equal(sig(s.layouts[10].root), "[1," + addon + "," + tab + "]");
  equal(allSessions(s.layouts[20].root), [2]);
  equal(Object.keys(s.pinned ?? {}), ["addon:counter"]);
  equal(s.questionsAt, undefined);
  equal(s.questions, undefined);
  s.layouts[10] = removeSession(s.layouts[10], tab);
  equal(allSessions(reconcileChannels(s, [10, 20], tabs).layouts[10].root), [1, addon]);
  equal(railSettings(), { side: "right", hidden: false, width: 310 });
  equal(railSettings({ width: 0 }).width, 260);
  equal(railSettings({ width: 900 }).width, 440);
});

Deno.test("Discuss uses the question channel and includes the reminder without an agent poster", () => {
  const reminder = item({
    id: 12, status: "open", source: "muster:follow_through", kind: "action", project: "Shop",
    title: "Stalled after approval · Q538 (Shop)", summary: "The agent has exited.", channel_id: 7,
    copy_blocks: [{ label: "Message for the agent", text: "Please check Q538." }], created_at: 1, updated_at: 1,
  });
  equal(reminder.who, "Muster");
  const by = (source: string) => item({ ...reminder.action!, source }).who;
  equal(["muster:watchdog", "app:beacon"].map(by), ["Muster", "app:beacon"]);
  equal(channelFor(reminder, [{ id: 7 } as Channel], new Map(), 2), 7);
  equal(channelFor(reminder, [], new Map(), 2), 2);
  equal(discussion(reminder).includes("Please check Q538."), true);
});

Deno.test("Discuss gives an agent each step with what it opens and pastes, before the details", () => {
  const card = item({
    id: 8, status: "open", source: "agent:1", kind: "action", project: "Shop", title: "Rotate the key",
    summary: "The key expires on Friday.", created_at: 1, updated_at: 1,
    steps: [{ text: "Create a key", done: false, links: [{ label: "Keys", url: "https://shop.example/keys" }] },
      { text: "Save it", done: false, copy: [{ label: "Command", text: "shop secrets set KEY" }] }],
    links: [{ label: "Staff", url: "https://shop.example/staff" }], details: "Background. ".repeat(600),
  });
  const text = discussion(card);
  equal(text.includes("1. Create a key\n   Keys: https://shop.example/keys\n2. Save it\n   Command: shop secrets set KEY"), true);
  equal(text.includes("Staff: https://shop.example/staff"), true);
  equal(text.includes("Background."), true);
});

Deno.test("a card in writing stays out of the rail, also when the window has only its id", () => {
  const open = { id: 8, status: "open", source: "agent:1", title: "Rotate the key" } as ActionCard;
  const stub = { id: 9, status: "writing", updated_at: 2 } as ActionCard;
  equal([...readyItems([open, stub]).keys()], [cardTab("card", 8)]);
});

Deno.test("completion labels keep the card action and only offer resume for paused schedules", () => {
  equal(completionLabel("Mark as sent", true), "Mark as sent & resume schedule");
  equal(completionLabel(undefined, true), "Mark done & resume schedule");
  equal(completionLabel("Mark as sent", false), "Mark as sent");
  equal(completionLabel(undefined, false), "Mark as done");
});

Deno.test("card ids round-trip in disjoint numeric bands", () => {
  for (const kind of ["card", "pr", "question"] as const) {
    for (const id of [1, 2 ** 32, 2 ** 50 - 1]) {
      const tab = cardTab(kind, id);
      equal(parseCardTab(tab), { kind, id });
      equal(noteId(tab), null);
      equal(panelId(tab), null);
      equal(tab > QUESTIONS_TAB && tab < -(2 ** 40), true);
    }
  }
  for (const tab of [1, 0, -1, panelTab(2), noteTab(999), QUESTIONS_TAB, PRS_TAB, addonTab("demo")]) {
    equal(parseCardTab(tab), null);
  }
});

Deno.test("deadlines take priority and undated cards keep their place in line", () => {
  const rows = [[1, 0], [3, 20], [4, 10], [2, 0]].map((
    [created_at, due],
  ) => ({ data: { created_at, due_at: due || undefined } } as Item));
  equal(sections(rows, "deadline").map(([, list]) => list.map((c) => c.data.created_at)), [[4, 3], [1, 2]]);
  equal(["30m", "2 hours", "4h", "2 days", "1w", "-1m", "5", "2h later"].map((s) => duration(s) / hour), [
    .5,
    2,
    4,
    48,
    168,
    0,
    0,
    0,
  ]);
  const monday = new Date(2026, 5, 1, 17).getTime();
  equal(morning(monday), new Date(2026, 5, 2, 9).getTime());
  equal(morning(monday, true), new Date(2026, 5, 8, 9).getTime());
});

Deno.test("action alerts show the exact interval only while open and awake", () => {
  const card = {
    id: 1, status: "open", source: "agent:1", kind: "action", project: "Shop",
    title: "Review the order", summary: "Check the total.", created_at: 1, updated_at: 1,
  } as const;
  equal(reminderLabel(card, 1), null);
  equal(reminderLabel({ ...card, alert: true }, 1), null);
  const nag = { ...card, alert: true, nag_every_min: 60, snoozed_until: 2 };
  equal(reminderLabel(nag, 1), null);
  equal(reminderLabel(nag, 2), "Reminds every 1h");
  equal(reminderLabel({ ...nag, alert: false, nag_every_min: 90 }, 2), "Reminds every 90m");
  for (const status of ["done", "withdrawn", "rejected"] as const) {
    equal(reminderLabel({ ...nag, status }, 3), null);
  }
});

Deno.test("cards that block production are pinned first in every order, longest wait first", () => {
  const card = (id: number, over: Partial<ActionCard> = {}) => item({
    id, status: "open", source: "agent:1", kind: "action", project: "Shop", title: "Review the order",
    summary: "Check the total.", created_at: id, updated_at: id, ...over,
  });
  const newer = card(8, { blocking_prod: true, project: "Zebra" });
  // Reopened at 9: it has waited less than its number says. A deadline doesn't move a pinned card.
  const reopened = card(1, { blocking_prod: true, opened_at: 9, due_at: 1, project: "Aloe" });
  const rows = [card(4), newer, card(3, { due_at: 50 }), reopened, card(5, { blocking_prod: false, project: "Aloe" })];
  for (const [sort, rest] of [
    ["deadline", [["With a deadline, soonest first", [3]], ["Without a deadline, longest wait first", [4, 5]]]],
    ["oldest", [["Oldest first", [3, 4, 5]]]],
    ["newest", [["Newest first", [5, 4, 3]]]],
    ["project", [["Aloe", [5]], ["Shop", [3, 4]]]],
  ] as const) {
    const shown = (list: Item[]) => sections(list, sort).map(([name, group]) => [name, group.map((c) => c.data.id)]);
    equal(shown(rows), [["Blocking production", [8, 1]], ...rest]);
    equal(shown(rows.filter((c) => !c.action?.blocking_prod)), rest);
  }
  equal(rows.map((c) => c.data.id), [4, 8, 3, 1, 5]);
});

Deno.test("waiting time and rail order use the current occurrence with a legacy fallback", () => {
  const card = {
    id: 1, status: "open", source: "agent:1", kind: "action", project: "Shop",
    title: "Review the order", summary: "Check the total.", created_at: 1, updated_at: 5,
  } as const;
  const reopened = item({ ...card, opened_at: 4 });
  const older = item({ ...card, id: 2, created_at: 2 });
  equal(waitingSince(reopened), 4);
  equal(waitingSince(older), 2);
  for (const sort of ["oldest", "deadline", "project", "newest"] as const) {
    const rows = sections([reopened, older], sort).flatMap(([, group]) => group.map((c) => c.data.id));
    equal(rows, sort === "newest" ? [1, 2] : [2, 1]);
  }
});
