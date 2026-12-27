import {
  changeChannelLayout,
  defaultSidebar,
  loadChannelLayout,
  reconcileChannels,
  rememberPlace,
  type TabHome,
  type WindowLayoutState,
} from "./channels.ts";
import {
  addonTab,
  allPanes,
  allSessions,
  emptyLayout,
  findPane,
  moveTab,
  QUESTIONS_TAB,
  sig,
  splitPane,
} from "./tree.ts";
function equal(a: unknown, b: unknown) {
  if (JSON.stringify(a) !== JSON.stringify(b)) {
    throw new Error(`Expected ${JSON.stringify(b)}, got ${JSON.stringify(a)}`);
  }
}
const tab = addonTab("counter"), key = "addon:counter";
const tabs = (channel: number): TabHome[] => [
  { id: 1, channel: 10 },
  { id: 2, channel: 10 },
  { id: 3, channel: 20 },
  { id: 4, channel: 20 },
  { id: QUESTIONS_TAB, channel, questions: true },
  { id: tab, channel, pinned: key },
];
function fixture(): WindowLayoutState {
  return reconcileChannels(
    {
      v: 2,
      active: 10,
      sidebar: defaultSidebar(),
      layouts: {
        10: splitPane(emptyLayout([1]), "right", 2),
        20: splitPane(emptyLayout([3]), "right", 4),
      },
    },
    [10, 20],
    tabs(10),
  );
}
Deno.test("add-on keeps an independent place in each channel and through hide/show", () => {
  let s = fixture();
  const move = (group: number, side: "center" | "bottom") => {
    s = rememberPlace(
      changeChannelLayout(s, s.active!, (l) => moveTab(l, tab, allPanes(l.root)[group].id, side)),
      tab,
    );
  };
  const show = (active: number) => {
    s = reconcileChannels({ ...s, active }, [10, 20], tabs(active));
  };
  move(1, "bottom");
  const first = sig(s.layouts[10].root);
  show(20);
  move(0, "center");
  const second = sig(s.layouts[20].root);
  for (let i = 0; i < 3; i++) {
    show(10);
    equal(sig(s.layouts[10].root), first);
    equal(allSessions(s.layouts[20].root).includes(tab), false);
    show(20);
    equal(sig(s.layouts[20].root), second);
  }
  show(10);
  s = reconcileChannels({ ...s, pinned: { ...s.pinned, [key]: { ...s.pinned![key], hidden: true } } }, [
    10,
    20,
  ], tabs(10));
  equal(allSessions(s.layouts[10].root).includes(tab), false);
  s = loadChannelLayout(JSON.parse(JSON.stringify(s)), [10, 20], tabs(10));
  equal(s.pinned![key].hidden, true);
  delete s.pinned![key].hidden;
  show(10);
  equal(sig(s.layouts[10].root), first);
  show(20);
  equal(sig(s.layouts[20].root), second);
});
Deno.test("old Questions state loads unchanged, before add-ons existed", () => {
  const old: WindowLayoutState = {
    v: 2,
    active: 10,
    sidebar: defaultSidebar(),
    layouts: { 10: emptyLayout([1, QUESTIONS_TAB]) },
    questionsAt: { group: 0, index: 1 },
    questionsIn: { 10: { group: 0, index: 1 } },
  };
  const loaded = loadChannelLayout(old, [10], [{ id: 1, channel: 10 }, {
    id: QUESTIONS_TAB,
    channel: 10,
    questions: true,
  }]);
  equal(loaded.layouts, old.layouts);
  equal(loaded.questionsAt, old.questionsAt);
  equal(loaded.questionsIn, old.questionsIn);
  equal(loaded.pinned, undefined);
  const withAddon = reconcileChannels(loaded, [10], [{ id: 1, channel: 10 }, {
    id: QUESTIONS_TAB,
    channel: 10,
    questions: true,
  }, { id: tab, channel: 10, pinned: key }]);
  equal(allSessions(withAddon.layouts[10].root), [1, QUESTIONS_TAB, tab]);
  equal(withAddon.questionsIn, old.questionsIn);
  equal(withAddon.questionsAt, old.questionsAt);
  equal(allSessions(withAddon.layouts[10].root).includes(tab), true);
});
Deno.test("malformed pinned metadata cannot choose a session id", () => {
  const s = loadChannelLayout(
    {
      ...fixture(),
      pinned: { [key]: { tab: 1, at: { group: "bad" }, in: { x: {}, 10: { group: 0, index: 0 } } } },
    },
    [10, 20],
    tabs(10),
  );
  equal(s.pinned![key].tab, tab);
  equal(s.pinned![key].at, undefined);
  equal(s.pinned![key].in, { 10: { group: 0, index: 0 } });
});
Deno.test("several pinned tabs restore in remembered order within the same pane", () => {
  const homes = (active: number): TabHome[] => [
    { id: 11, channel: 10 },
    { id: 33, channel: 20 },
    { id: QUESTIONS_TAB, channel: active, questions: true },
    { id: tab, channel: active, pinned: key },
  ];
  let s: WindowLayoutState = {
    v: 2,
    active: 20,
    sidebar: defaultSidebar(),
    layouts: { 10: emptyLayout([11]), 20: emptyLayout([tab, QUESTIONS_TAB, 33]) },
  };
  s = rememberPlace(rememberPlace(reconcileChannels(s, [10, 20], homes(20)), tab), QUESTIONS_TAB);
  for (let i = 0; i < 3; i++) {
    s = reconcileChannels({ ...s, active: 10 }, [10, 20], homes(10));
    s = reconcileChannels({ ...s, active: 20 }, [10, 20], homes(20));
    equal(allSessions(s.layouts[20].root), [tab, QUESTIONS_TAB, 33]);
  }
});
/** Channel 10 has two groups, 20 one ([3,4]) and 30 none; the add-on was put along 10's right edge. */
function splitInTen() {
  const homes = (active: number, extra: TabHome[] = []): TabHome[] => [
    ...[1, 2].map((id) => ({ id, channel: 10 })),
    ...[3, 4].map((id) => ({ id, channel: 20 })),
    ...extra,
    { id: tab, channel: active, pinned: key },
  ];
  const show = (s: WindowLayoutState, active: number, extra?: TabHome[]) =>
    reconcileChannels({ ...s, active }, [10, 20, 30], homes(active, extra));
  const move = (s: WindowLayoutState, group: number, side: "center" | "right" | "left", id = tab) =>
    rememberPlace(changeChannelLayout(s, s.active!, (l) => moveTab(l, id, allPanes(l.root)[group].id, side)), id);
  let s = show({
    v: 2,
    active: 10,
    sidebar: defaultSidebar(),
    layouts: { 10: splitPane(emptyLayout([1]), "right", 2), 20: emptyLayout([3, 4]) },
  }, 10);
  s = move(s, 1, "right");
  equal(sig(s.layouts[10].root), `row([1] [2] [${tab}])`);
  equal(s.pinned![key].at?.alone, "right");
  return { s, homes, show, move };
}
Deno.test("an add-on's own split in one channel never splits a channel with one group", () => {
  const { s: start, homes, show, move } = splitInTen();
  let s = start;
  const ten = sig(s.layouts[10].root), before = s.layouts[20];
  // Every visit: a tab after the others, with the same tab open and focused; no place is saved for 20.
  for (let i = 0; i < 3; i++) {
    s = show(s, 20);
    equal(sig(s.layouts[20].root), `[3,4,${tab}]`);
    equal(s.layouts[20].focus, before.focus);
    equal(findPane(s.layouts[20].root, before.focus)?.active, findPane(before.root, before.focus)?.active);
    s = show(s, 10);
    equal(sig(s.layouts[10].root), ten);
    equal(sig(s.layouts[20].root), "[3,4]");
    equal(Object.keys(s.pinned![key].in!), ["10"]);
  }
  // A channel without any tab shows it in its only group too.
  s = show(s, 30);
  equal(sig(s.layouts[30].root), `[${tab}]`);
  // Split by hand in 20: that is 20's own place, kept through switching and a reload.
  s = move(show(s, 20), 0, "left");
  const twenty = `row([${tab}] [3,4])`;
  equal(sig(s.layouts[20].root), twenty);
  s = show(s, 10);
  equal(sig(s.layouts[10].root), ten);
  s = loadChannelLayout(JSON.parse(JSON.stringify(s)), [10, 20, 30], homes(10));
  s = show(s, 20);
  equal(sig(s.layouts[20].root), twenty);
  // Put back among 20's tabs by hand: 20 stays at one group, and 10 keeps its split.
  s = show(move(s, 1, "center"), 10);
  equal(sig(s.layouts[10].root), ten);
  equal(allPanes(show(s, 20).layouts[20].root).length, 1);
});
Deno.test("an add-on's own split in one channel is still used in a channel with two groups", () => {
  const { s, show } = splitInTen();
  const two = changeChannelLayout(s, 20, (l) => splitPane(l, "bottom", 4));
  equal(sig(show(two, 20).layouts[20].root), `row(col([3] [4]) [${tab}])`);
  // The second group closes in the same update: one group is left, so it stays one.
  const closed = reconcileChannels({ ...two, active: 20 }, [10, 20], [
    { id: 1, channel: 10 },
    { id: 3, channel: 20 },
    { id: tab, channel: 20, pinned: key },
  ]);
  equal(sig(closed.layouts[20].root), `[3,${tab}]`);
});
Deno.test("a one-group channel an older version split for an add-on goes back to one group", () => {
  const { s, homes, show } = splitInTen();
  // As saved then: 20 shown with the split the add-on brought along, and no place of its own.
  const old = { ...s, active: 20, layouts: { ...s.layouts, 20: splitPane(emptyLayout([3, 4]), "right", tab) },
    pinned: { [key]: { ...s.pinned![key], at: { ...s.pinned![key].at!, size: 0.5 } } } };
  let next = loadChannelLayout(JSON.parse(JSON.stringify(old)), [10, 20, 30], homes(20));
  equal(sig(next.layouts[20].root), `row([3,4] [${tab}])`);
  next = show(show(next, 10), 20);
  equal(sig(next.layouts[20].root), `[3,4,${tab}]`);
});
Deno.test("beside another add-on's own split, an add-on joins the terminals' group, whichever comes first", () => {
  const { s: start, show, move } = splitInTen();
  const other = addonTab("board");
  for (const first of [true, false]) {
    const both = (active: number): TabHome[] => [{ id: other, channel: active, pinned: "addon:board" }];
    const at = (s: WindowLayoutState, active: number) => {
      const next = show(s, active, both(active));
      if (first) return next;
      // The same tabs, the other one last.
      return reconcileChannels({ ...s, active }, [10, 20, 30], [
        ...[1, 2].map((id) => ({ id, channel: 10 })), ...[3, 4].map((id) => ({ id, channel: 20 })),
        { id: tab, channel: active, pinned: key }, ...both(active),
      ]);
    };
    // The other add-on gets its own group in 20, on the left; then 10 is shown, and 20 again.
    let s = move(at(start, 20), 0, "left", other);
    s = at(at(s, 10), 20);
    equal(sig(s.layouts[20].root), `row([${other}] [3,4,${tab}])`);
  }
});
