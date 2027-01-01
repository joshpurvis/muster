import { BlockedLog, emptyText, endLabel, factsOf, isOpen, kindLabel, targetLabel, whenLabel, whoLabel } from "./blocked_model.ts";
import type { BlockedEvent, BlockedList } from "./types.ts";

function equal(a: unknown, b: unknown) {
  if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(`Expected ${JSON.stringify(b)}, got ${JSON.stringify(a)}`);
}

type Over = Partial<Omit<BlockedEvent, "details">> & { details?: Partial<BlockedEvent["details"]> };
function row(id: number, { details, ...over }: Over = {}): BlockedEvent {
  return {
    id, created_at: id * 1000, kind: "guard_denied", agent_id: null, agent_name: "scout", session_id: 3, tool: "Bash", target: null,
    reason: "Not here.", source: "mock", repeats: 0, resolved_at: null, dismissed_at: null, ...over,
    details: { dir: null, card: null, label: null, hop: null, ...details },
  };
}

/** A log on a backend whose every reply waits for the test. */
function log() {
  const asked: { method: string; params: any; reply: (v: unknown) => Promise<void>; fail: (why: string) => Promise<void> }[] = [];
  const settle = () => new Promise<void>((r) => setTimeout(r));
  const blocked = new BlockedLog((method, params) =>
    new Promise((resolve, reject) => asked.push({
      method, params,
      reply: (v) => (resolve(v), settle()),
      fail: (why) => (reject(new Error(why)), settle()),
    })), () => 99);
  const ids = () => blocked.rows.value.map((e) => e.id);
  const show = async (events: BlockedEvent[], open_count = events.filter(isOpen).length) => {
    blocked.load();
    await asked.at(-1)!.reply({ events, open_count } satisfies BlockedList);
  };
  return { blocked, asked, ids, show };
}

Deno.test("who was stopped: an agent, a session, else the folder", () => {
  equal(whoLabel(row(1)), "scout");
  equal(whoLabel(row(1, { agent_name: null })), "Session 3");
  equal(whoLabel(row(1, { agent_name: null, session_id: null, details: { dir: "/srv/demo-shop/" } })), "An agent in demo-shop");
  equal(whoLabel(row(1, { agent_name: null, session_id: null })), "Unknown agent");
});

Deno.test("what it was about, and what is known besides", () => {
  equal(targetLabel(row(1)), null);
  equal(targetLabel(row(1, { target: "Q7" })), "Q7");
  equal(targetLabel(row(1, { target: "acme/demo#12", details: { label: "P4" } })), "P4 · acme/demo#12");
  equal(targetLabel(row(1, { target: "Q7", details: { label: "Q7" } })), "Q7");
  equal(factsOf(row(1)), []);
  equal(factsOf(row(1, { details: { card: "Which mail?", dir: "/home/u/demo" } }), (p) => p.replace("/home/u", "~")), ["Card: Which mail?", "~/demo"]);
  const chain = (origin: string) => factsOf(row(1, { details: { hop: { origin: origin as "human", hop: 9 } } }))[0];
  equal(["human", "lead", "schedule", "webhook", "addon:board"].map(chain), [
    "Message 9 of a chain you started", "Message 9 of scheduled work a lead agent passed on", "Message 9 of a chain a schedule started",
    "Message 9 of a chain a trigger started", "Message 9 of a chain an add-on started",
  ]);
});

Deno.test("when, and how it ended", () => {
  const now = new Date(2026, 1, 11, 15, 0).getTime(), before = (h: number) => whenLabel(now - h * 3_600_000, now);
  equal([0, 0.5, 23].map(before), ["just now", "30m ago", "23h ago"]);
  equal([25, 24 * 40].map(before), ["Yesterday, 14:00", "2 Jan, 15:00"]);
  equal([row(1), row(1, { resolved_at: 5 }), row(1, { dismissed_at: 5 })].map(endLabel), [null, "Got through", "Dismissed"]);
  // A returned card its poster withdrew reads like one that was posted again: neither says it got through.
  const card = (over: Over) => endLabel(row(1, { kind: "card_bounced", ...over }));
  equal([card({}), card({ resolved_at: 5 }), card({ dismissed_at: 5 })], [null, "Resolved", "Dismissed"]);
  equal(endLabel(row(1, { kind: "mcp_refused", resolved_at: 5 })), "Got through");
  equal([kindLabel("guard_denied"), kindLabel("card_bounced"), kindLabel("mcp_refused")], ["Guard", "Card bounced", "MCP"]);
  equal([emptyText("all", false).title, emptyText("mcp_refused", false).title, emptyText("all", true).title, emptyText("card_bounced", true).title],
    ["All clear", "No open MCP refusals", "No entries yet", "No returned cards yet"]);
});

Deno.test("the badge follows the hello and each change; an older backend has no log", () => {
  const { blocked } = log();
  equal([blocked.supported.value, blocked.openCount.value], [false, 0]);
  blocked.hello(3, 1);
  equal([blocked.supported.value, blocked.openCount.value], [true, 3]);
  const seen = blocked.revision.value;
  blocked.changed(4, 1);
  equal([blocked.openCount.value, blocked.revision.value > seen], [4, true]);
  blocked.hello(undefined, 2);
  equal([blocked.supported.value, blocked.openCount.value], [false, 0]);
});

Deno.test("a change told before the hello of its connection wins over the hello's older count", () => {
  const { blocked } = log();
  blocked.changed(1, 1);
  blocked.hello(0, 1);
  equal([blocked.supported.value, blocked.openCount.value], [true, 1]);
  // A reconnect: what the old connection told is older than this hello.
  blocked.changed(2, 1);
  blocked.hello(7, 2);
  equal(blocked.openCount.value, 7);
  // And again with a change in between, here one that got through.
  blocked.changed(6, 3);
  blocked.hello(7, 3);
  equal(blocked.openCount.value, 6);
  blocked.hello(0, 4);
  equal(blocked.openCount.value, 0);
});

Deno.test("filters ask the backend, and show the rows already here meanwhile", async () => {
  const { blocked, asked, ids, show } = log();
  blocked.open();
  equal([blocked.loading.value, ids()], [true, []]);
  await show([row(3), row(2, { kind: "mcp_refused" })], 7);
  equal(asked[0].method, "blocked.list");
  equal(asked[0].params, { open_only: true, limit: 500 });
  equal([blocked.loading.value, ids(), blocked.openCount.value], [false, [3, 2], 7]);
  blocked.kind.value = "mcp_refused";
  blocked.all.value = true;
  equal([blocked.loading.value, ids()], [true, [2]]);
  blocked.load();
  equal(asked[1].params, { kind: "mcp_refused", open_only: false, limit: 500 });
  await asked[1].reply({ events: [row(2, { kind: "mcp_refused" }), row(1, { kind: "mcp_refused", resolved_at: 5 })], open_count: 7 });
  equal([blocked.loading.value, ids()], [false, [2, 1]]);
  // The next time it opens on everything open again.
  blocked.open();
  equal([blocked.kind.value, blocked.all.value, ids()], ["all", false, [2]]);
});

Deno.test("a late listing never replaces a newer one, and never the count told since", async () => {
  const { blocked, asked, ids } = log();
  blocked.load();
  blocked.changed(5, 1);
  blocked.load();
  await asked[1].reply({ events: [row(2), row(1)], open_count: 5 });
  await asked[0].reply({ events: [row(1)], open_count: 1 });
  equal([ids(), blocked.openCount.value], [[2, 1], 5]);
  blocked.load();
  blocked.changed(6, 1);
  await asked[2].reply({ events: [row(1)], open_count: 1 });
  equal(blocked.openCount.value, 6);
  blocked.load();
  await asked[3].fail("offline");
  equal([ids(), blocked.loadError.value], [[1], "offline"]);
});

Deno.test("a dismissed row leaves at once and stays away", async () => {
  const { blocked, asked, ids, show } = log();
  await show([row(3), row(2), row(1, { kind: "card_bounced" })]);
  const sent = blocked.dismiss(2);
  equal([asked[1].method, asked[1].params, ids()], ["blocked.dismiss", { ids: [2] }, [3, 1]]);
  // A second click, and one on a row that isn't there, send nothing.
  await blocked.dismiss(2);
  await blocked.dismiss(77);
  equal(asked.length, 2);
  // A listing from before the click answers after it.
  blocked.load();
  const seen = blocked.revision.value;
  await asked[1].reply({ dismissed: 1, open_count: 2 });
  await sent;
  await asked[2].reply({ events: [row(3), row(2), row(1)], open_count: 3 });
  equal([ids(), blocked.openCount.value, blocked.revision.value > seen], [[3, 1], 2, true]);
  blocked.all.value = true;
  equal(blocked.rows.value.map(endLabel), [null, "Dismissed", null]);
});

Deno.test("a refused dismissal brings the row back and says why", async () => {
  const { blocked, asked, ids, show } = log();
  await show([row(2), row(1)]);
  blocked.dismiss(1);
  equal(ids(), [2]);
  await asked[1].fail("only a click");
  equal([ids(), blocked.dismissError.value, blocked.openCount.value], [[2, 1], "only a click", 2]);
  blocked.dismiss(1);
  equal(blocked.dismissError.value, null);
  await asked[2].fail("Connection lost");
  blocked.hello(1, 2);
  equal(blocked.dismissError.value, null);
});

Deno.test("Dismiss all takes the open rows on screen at the click", async () => {
  const { blocked, asked, ids, show } = log();
  blocked.all.value = true;
  await show([row(4), row(3, { kind: "mcp_refused" }), row(2, { resolved_at: 9 }), row(1)]);
  blocked.kind.value = "guard_denied";
  // One more arrived since the page was drawn.
  await show([row(5), row(4), row(2, { resolved_at: 9 }), row(1)], 4);
  blocked.dismissShown();
  equal(asked.at(-1)!.params, { ids: [5, 4, 1] });
  equal([ids(), blocked.rows.value.some(isOpen)], [[5, 4, 2, 1], false]);
  // The event about it can come first. Its count is the newer one.
  blocked.changed(1, 1);
  await asked.at(-1)!.reply({ dismissed: 3, open_count: 0 });
  equal(blocked.openCount.value, 1);
  const before = asked.length;
  await blocked.dismissShown();
  equal(asked.length, before);
});

Deno.test("the log is called empty only once the backend has said so", async () => {
  const { blocked, asked, ids, show } = log();
  blocked.open();
  await show([]);
  equal([ids(), blocked.loading.value], [[], false]);
  // Something is stopped while the log is closed: it opens on what it had, and waits.
  blocked.changed(1, 1);
  blocked.open();
  blocked.load();
  equal([ids(), blocked.loading.value], [[], true]);
  // A listing asked for before one more change doesn't settle it either.
  blocked.changed(2, 1);
  await asked.at(-1)!.reply({ events: [], open_count: 0 });
  equal([blocked.loading.value, blocked.openCount.value], [true, 2]);
  await show([row(2), row(1)]);
  equal([ids(), blocked.loading.value], [[2, 1], false]);
  // Opening it again asks again, also when no change was told (the connection can be down).
  blocked.open();
  equal(blocked.loading.value, true);
  await show([row(1)]);
  // The last row leaves at once, but the log isn't empty until that is certain.
  const sent = blocked.dismiss(1);
  equal([ids(), blocked.loading.value], [[], true]);
  await asked.at(-1)!.reply({ dismissed: 1, open_count: 0 });
  await sent;
  equal(blocked.loading.value, true);
  await show([]);
  equal(blocked.loading.value, false);
});
