// Links on question and PR cards open in place (docs/UI.md "Links on a card"), against the
// isolated mock only. The real sequence: the human sits in the manager agent's channel with the
// Questions tab open; a card links to a panel, a note and a tab a builder opened in ITS OWN
// channel, and to an agent. Each click must leave the window where it was (same channel, no
// terminal takes the keyboard, nothing typed anywhere, the card still there) and show the thing
// in a peek over the card. Back and Esc return to the card as it was: scrolled where it was, the
// typed answer kept, the keyboard on the link that opened the peek. "Open as a tab" does what a
// link did before (switches channel). A panel whose own tab is also on screen goes back to its
// slot when the peek closes. Then the same from a PR card, and the peek in a narrow group.
//
//   deno task build:dev && MOCK_PORT=17863 deno task mock &
//   deno run --allow-net=127.0.0.1 --allow-run=chromium --allow-read=<shots> --allow-write=<shots>,/tmp \
//     dev/e2e_card_links.ts http://127.0.0.1:17863/#token=dev <shots-dir>
import { type Browser, launch } from "./cdp.ts";
import { allPanes, emptyLayout, type Layout, panelTab, QUESTIONS_TAB, splitPane } from "../src/layout/tree.ts";

const [url, shots = "/tmp/muster-card-links"] = Deno.args;
if (!url || new URL(url).hostname !== "127.0.0.1") throw new Error("Pass an isolated loopback mock URL");
await Deno.mkdir(shots, { recursive: true });
const M = "globalThis.__muster";
const check = (v: unknown, message: string) => { if (!v) throw new Error("FAILED: " + message); };
const ok = (message: string) => console.log(`✓ ${message}`);

const b: Browser = await launch(9387, await Deno.makeTempDir({ prefix: "muster-card-links-" }));
// The test's own calls go around the recorder installed below.
const R = (m: string, p: unknown = {}): Promise<any> =>
  b.eval(`(globalThis.__rawCall ?? ${M}.rpc.call.bind(${M}.rpc))(${JSON.stringify(m)}, ${JSON.stringify(p)})`);
const shot = async (name: string) => {
  await b.sleep(350);
  await b.shot(`${shots}/${name}.png`);
};
/** A channel in /tmp with one shell (the New channel dialog, as e2e_channels.ts does). */
async function create(name: string): Promise<number> {
  await b.click('button[aria-label="New channel"]');
  await b.wait(`document.querySelector('.dialog h2')?.textContent === 'New channel'`);
  await b.eval(`(() => {
    const folder = document.querySelectorAll('.dialog input')[0];
    folder.value = '/tmp'; folder.dispatchEvent(new Event('input', {bubbles:true}));
    const name = document.querySelector('.dialog input[aria-label="Name (optional)"]');
    name.value = ${JSON.stringify(name)}; name.dispatchEvent(new Event('input', {bubbles:true}));
    [...document.querySelectorAll('.dialog [role="radio"]')].find(b => b.textContent.trim() === 'Shell').click();
  })()`);
  await b.click('.dialog button[type="submit"]');
  await b.wait(`!document.querySelector('.dialog')`, 10000);
  await b.wait(`!!document.querySelector('.pane .xterm')`, 8000);
  return await b.eval(`${M}.activeChannelId.value`);
}
/** Mark the first element under `scope` matching `sel` whose text includes `text` as
 * `[data-e2e="<tag>"]`, so a click can find it. */
async function mark(scope: string, sel: string, text: string, tag: string) {
  const found = await b.eval(`(() => {
    document.querySelectorAll('[data-e2e="${tag}"]').forEach((e) => e.removeAttribute('data-e2e'));
    const el = [...document.querySelectorAll(${JSON.stringify(`${scope} ${sel}`)})]
      .find((e) => e.textContent.includes(${JSON.stringify(text)}) && e.getClientRects().length);
    if (el) el.setAttribute('data-e2e', '${tag}');
    return !!el;
  })()`);
  check(found, `a "${text}" link (${sel}) on the card`);
  return `[data-e2e="${tag}"]`;
}
const failures: string[] = [];
const root = async (): Promise<Layout> => JSON.parse(await b.eval(`JSON.stringify(${M}.layout.value.root)`));

try {
  // Wide enough that the Questions group beside A's panel shows the card beside the list (760 px).
  await b.size(1920, 1000);
  await b.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "dark" }] });
  await b.goto(url);
  await b.wait(`!!document.querySelector('.app')`, 10000);
  check(String((await R("hello")).version).includes("mock"), "Only the mock daemon is allowed");
  await b.eval(`document.fonts.ready`);

  // ---- Setup. Channel B: a builder's shell, with a panel and a note it opened there. Channel A
  // (the manager agent's, shown): a shell and a panel of its own, beside the Questions tab.
  const chanB = await create("Builder");
  const shellB: number = await b.eval(`${M}.focusedSession.value.id`);
  const chanA = await create("Manager");
  const shellA: number = await b.eval(`${M}.focusedSession.value.id`);
  const win: number = await b.eval(`${M}.windowId.value`);
  check(chanA !== chanB && (await b.eval(`${M}.activeChannelId.value`)) === chanA, "two channels, A shown");
  await R("session.input", { id: shellB, data: "clear; echo builder-was-here-4711\r" });
  await b.wait(`(${M}.termText(${shellB}) ?? '').includes('builder-was-here-4711\\n')`, 6000).catch(() => {});
  const panelB = (await R("panel.open", { from_session: shellB, arguments: { title: "Build log", app: "markdown",
    data: { markdown: "# Build log\n\nAll 64 tests passed in the builder's channel." } } })).panel_id as number;
  const noteB = await R("note.create", { title: "Review notes", body: "1. The peek keeps the card.\n2. Esc goes back.\n" });
  await R("note.open", { id: noteB.id, window_id: win, beside: shellB });
  const panelA = (await R("panel.open", { from_session: shellA, arguments: { title: "Sizes", app: "markdown",
    data: { markdown: "# Sizes\n\nThe manager's own panel." } } })).panel_id as number;
  // An agent in a channel of its own, never shown in this window: its tab is read from the backend.
  await R("agent.create", { name: "reviewer-2", kind: "claude" });
  const started = await R("agent.start", { name: "reviewer-2", window_id: win });
  const agentSid: number = started.session.id;
  await b.sleep(600);
  await R("session.input", { id: agentSid, data: "echo reviewer-said-hello-0815\r" });
  await b.wait(`${M}.activeChannelId.value === ${chanA}`, 3000);
  check((await b.eval(`${M}.panels.value.get(${panelB})?.channel_id`)) === chanB, "the build log panel is B's");
  check((await b.eval(`${M}.notes.value.get(${noteB.id})?.channel_id`)) === chanB, "the review note is B's");

  // The question: its context links to B's panel, its example to B's note, option a to B's tab,
  // option b to the agent; the links list to A's own panel. Asked by B's shell ("Open Builder's tab").
  const q = await R("mock.question_post", {
    asker_session: shellB, asker: "Builder", product: "Muster", holding_up: "the build log page",
    question: "Ship the build log page as it is?",
    context: `The [build log](muster://panel/${panelB}) shows every run; the details are long.`,
    example: `See the [review notes](muster://note/${noteB.id}) for what changed.`,
    options: [{ text: `Yes, as in [Builder's shell](muster://tab/${shellB})` },
      { text: `Ask [reviewer-2](muster://agent/reviewer-2) first` }],
    pick: ["a"], if_no_answer: "I keep it as it is.",
    links: [{ label: "Sizes panel", url: `muster://panel/${panelA}` }],
    details: "Long details so the card scrolls.\n".repeat(30),
  });
  await b.wait(`!!document.querySelector('.questions-tab')`, 10000);
  await b.click(".questions-tab");
  await b.wait(`!!document.querySelector('.questions-view:not(.prs-view) .qv-card .qv-q')`, 6000);
  // A's own panel shown in a group beside the Questions tab (the panel's tab visible in this layout).
  const panes = allPanes(await root());
  const qPane = panes.find((p) => p.tabs.includes(QUESTIONS_TAB));
  const pPane = panes.find((p) => p.tabs.includes(panelTab(panelA)));
  check(qPane && pPane, "the Questions tab and A's panel are both in A's layout");
  if (qPane!.id === pPane!.id) {
    // Same group: split it so both show (the panel's tab into a split of its own on the right).
    const tab = await b.rect(`.tab[data-tab-sid="${panelTab(panelA)}"]`);
    const body = await b.rect(`[data-pane-body="${qPane!.id}"]`);
    await b.drag([tab!.x + 20, tab!.y + tab!.h / 2], [body!.x + body!.w - 12, body!.y + body!.h / 2]);
    await b.sleep(300);
  }
  await b.click(`.tab[data-tab-sid="${panelTab(panelA)}"]`);
  await b.click(".questions-tab");
  await b.wait(`document.querySelector('.questions-tab')?.classList.contains('active')`, 3000);
  await b.wait(`document.querySelector('[data-panel-view="${panelA}"]')?.dataset.placed !== undefined`, 6000);
  check(allPanes(await root()).length >= 2, "A's panel shows in a group beside the Questions tab");
  // A typed answer and the card scrolled down: both must be there after each peek.
  const words = "Ship it, but trim the details.";
  await b.eval(`(() => { const t = document.querySelector('.questions-view:not(.prs-view) .qv-say textarea');
    t.value = ${JSON.stringify(words)}; t.dispatchEvent(new Event('input', {bubbles: true})); })()`);
  // Picking after typing keeps both the option and the words in the draft.
  await b.eval(`document.querySelector('.qv-opt').click(); document.querySelector('.qv-details').open = true`);
  await b.eval(`document.querySelector('.questions-view:not(.prs-view) .qv-page').scrollTop = 120`);
  await shot("cl-01-question-card-before-click");
  let scrollBefore = 0;
  let layoutBefore = "";
  const clickOnCard = async (view: string, sel: string) => {
    await b.eval(`document.querySelector('${sel}').scrollIntoView({block:'center'})`);
    scrollBefore = await b.eval(`document.querySelector('${view} .${view === ".prs-view" ? "pb-scroll" : "qv-page"}').scrollTop`);
    layoutBefore = await b.eval(`JSON.stringify(${M}.channelLayout.value.layouts)`);
    await b.click(sel);
  };
  ok(`setup: channel A (${chanA}) shown with the Questions tab and A's panel; B (${chanB}) holds a panel, a note and a shell`);

  // Every call the page makes from here on is recorded, and every keystroke sent to a terminal.
  await b.eval(`(() => { const r = ${M}.rpc; globalThis.__calls = []; globalThis.__input = 0;
    const call = r.call.bind(r); globalThis.__rawCall = call; r.call = (m, p) => { globalThis.__calls.push(m); return call(m, p); };
    const send = r.sendInput.bind(r); r.sendInput = (sid, d) => { globalThis.__input++; return send(sid, d); }; })()`);

  type Kind = "panel" | "note" | "term";
  const soft = (v: unknown, message: string) => { if (!v) failures.push(message); return !!v; };
  /** The window as it should be after a click on a card link: still A, no keys anywhere, the
   * card or its back control on screen, the thing shown in a peek. */
  const afterClick = async (what: string, view: string, card: string, kind: Kind, expect: { id: number; text: string }) => {
    await b.sleep(500);
    const st = await b.eval(`(() => {
      const a = document.activeElement;
      const peek = document.querySelector('${view} .card-peek');
      const cardNo = [...document.querySelectorAll('${view} .qv-meta .qv-qn')].some((e) => e.textContent.includes(${JSON.stringify(card)}) && e.getClientRects().length);
      return {
        channel: ${M}.activeChannelId.value,
        input: globalThis.__input,
        typed: globalThis.__calls.filter((m) => m === 'session.input' || m === 'session.send'),
        inTerm: !!a?.closest('.xterm, .term-el'),
        layouts: JSON.stringify(${M}.channelLayout.value.layouts),
        questionsActive: !!document.querySelector('${view === ".prs-view" ? ".prs-tab" : ".questions-tab"}.active'),
        cardNo,
        back: peek?.querySelector('.peek-back')?.textContent ?? null,
        peekText: peek?.textContent ?? '',
        note: peek?.querySelector('.peek-note')?.textContent ?? '',
        term: peek?.querySelector('.peek-term')?.textContent ?? '',
        slot: (() => {
          const s = peek?.querySelector('[data-peek-slot="${expect.id}"]')?.getBoundingClientRect();
          const h = document.querySelector('[data-panel-view="${expect.id}"]');
          const r = h?.getBoundingClientRect();
          return !!s && !!r && h.dataset.placed !== undefined && r.width > 0 && r.height > 0 &&
            h.contains(document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2)) &&
            Math.abs(s.x - r.x) < 2 && Math.abs(s.y - r.y) < 2 && Math.abs(s.width - r.width) < 2;
        })(),
      };
    })()`);
    const pre = `${what}:`;
    soft(st.channel === chanA, `${pre} the active channel stayed A (${chanA}); it is ${st.channel}`);
    soft(st.input === 0 && st.typed.length === 0, `${pre} nothing typed into a terminal (${st.input} keys, ${st.typed.join(",")})`);
    soft(!st.inTerm, `${pre} the keyboard is not in a terminal`);
    soft(st.layouts === layoutBefore, `${pre} all channel layouts kept their tabs, splits and focus`);
    soft(st.questionsActive, `${pre} the card's tab is still the active tab`);
    soft(st.cardNo || st.back === `‹ Back to ${card}`, `${pre} the card ${card} is on screen or one click away ("${st.back}")`);
    if (kind === "panel") soft(st.slot, `${pre} panel ${expect.id} drawn in the peek`);
    if (kind === "note") soft(st.note.includes(expect.text), `${pre} the note's text in the peek`);
    if (kind === "term") soft(st.term.includes(expect.text), `${pre} the terminal's recent output in the peek ("${st.term.slice(-80)}")`);
    soft(st.peekText.includes(expect.text) || kind !== "panel", `${pre} the peek names ${expect.text}`);
    return st;
  };
  /** Back to the card the way the human would; on the old behaviour, back to A and its Questions tab. */
  const backToCard = async (view: string, how: "button" | "esc", opener: string) => {
    if (await b.eval(`!!document.querySelector('${view} .card-peek')`)) {
      if (how === "esc") await b.key("Escape");
      else await b.click(`${view} .card-peek .peek-back`);
      await b.wait(`!document.querySelector('${view} .card-peek')`, 3000);
      await b.sleep(250);
      const st = await b.eval(`(() => ({
        focus: document.activeElement === document.querySelector('${opener}') ||
          document.activeElement === document.querySelector('${opener}')?.closest('button'),
        scroll: document.querySelector('${view} ${view === ".prs-view" ? ".pb-scroll" : ".qv-page"}')?.scrollTop ?? -1,
        chosen: document.querySelector('${view} .qv-opt')?.getAttribute('aria-pressed'),
        title: document.querySelector('${view} .qv-q')?.textContent,
        words: document.querySelector('${view} .qv-say textarea')?.value ?? null,
      }))()`);
      soft(st.focus, `back (${how}): the keyboard is on the link that opened the peek`);
      soft(Math.abs(st.scroll - scrollBefore) < 2, `back (${how}): the card is scrolled where it was (${st.scroll} vs ${scrollBefore})`);
      soft(st.title === (view === ".prs-view" ? "Show the build log on the card" : q.question), "back returns to the same card text");
      if (view !== ".prs-view") {
        soft(st.chosen === "true", `back (${how}): the chosen option is kept`);
        soft(st.words === words, `back (${how}): the typed answer is kept ("${st.words}")`);
      }
    } else {
      // The old behaviour took the window elsewhere: put it back for the next click.
      if ((await b.eval(`${M}.activeChannelId.value`)) !== chanA) {
        await b.click(`[data-channel-id="${chanA}"] .channel-select`);
        await b.wait(`${M}.activeChannelId.value === ${chanA}`, 3000);
      }
      await b.click(view === ".prs-view" ? ".prs-tab" : ".questions-tab");
      await b.sleep(300);
    }
    await b.eval(`globalThis.__calls.length = 0; globalThis.__input = 0`);
  };

  const QV = ".questions-view:not(.prs-view)";
  const card = q.number as string;
  const clicks: { what: string; scope: string; sel: string; text: string; kind: Kind; expect: { id: number; text: string };
    back: "button" | "esc"; shot?: string }[] = [
    { what: "context link to B's panel", scope: `${QV} .qv-ctx`, sel: ".qv-inline-link", text: "build log", kind: "panel",
      expect: { id: panelB, text: "Build log" }, back: "button", shot: "cl-02-peek-panel" },
    { what: "example link to B's note", scope: `${QV} .qv-ex`, sel: ".qv-inline-link", text: "review notes", kind: "note",
      expect: { id: noteB.id, text: "The peek keeps the card." }, back: "esc", shot: "cl-03-peek-note" },
    { what: "option a's link to B's tab", scope: `${QV} .qv-opts`, sel: ".qv-inline-link", text: "Builder's shell", kind: "term",
      expect: { id: shellB, text: "builder-was-here-4711" }, back: "esc", shot: "cl-04-peek-terminal" },
    { what: "option b's agent link (the line under the options)", scope: `${QV} .qv-opt-links`, sel: ".qv-inline-link",
      text: "reviewer-2", kind: "term", expect: { id: agentSid, text: "reviewer-said-hello-0815" }, back: "button" },
    { what: "links list: A's own panel, also shown in its group", scope: `${QV} .qv-links`, sel: ".qv-link", text: "Sizes panel",
      kind: "panel", expect: { id: panelA, text: "Sizes" }, back: "esc", shot: "cl-05-peek-panel-also-on-screen" },
    { what: "Open Builder's tab", scope: `${QV} .qv-links`, sel: ".qv-link", text: "Open Builder's tab", kind: "term",
      expect: { id: shellB, text: "builder-was-here-4711" }, back: "button" },
  ];
  for (const c of clicks) {
    const sel = await mark(c.scope, c.sel, c.text, "opener");
    await clickOnCard(QV, sel);
    await afterClick(c.what, QV, card, c.kind, c.expect);
    if (c.shot) await shot(c.shot);
    if (c.expect.id === panelA && (await b.eval(`!!document.querySelector('${QV} .card-peek')`))) {
      // Esc from inside the live frame crosses the panel bridge and returns to the card.
      await b.click(`iframe[data-panel-id="${panelA}"]`);
      check(await b.eval(`document.activeElement?.matches('iframe[data-panel-id="${panelA}"]')`), "A's panel has the keyboard");
      await backToCard(QV, c.back, sel);
      await b.sleep(300);
      soft(await b.eval(`(() => {
        const s = document.querySelector('[data-panel-slot="${panelA}"]')?.getBoundingClientRect();
        const h = document.querySelector('[data-panel-view="${panelA}"]');
        const r = h?.getBoundingClientRect();
        return !!s && !!r && h.dataset.placed !== undefined && Math.abs(s.x - r.x) < 2 && Math.abs(s.width - r.width) < 2;
      })()`), "after the peek, A's panel is back over its own slot");
      continue;
    }
    await backToCard(QV, c.back, sel);
  }
  ok(`${clicks.length} clicks on the question card`);

  // Follow a terminal link while the same panel's live frame is over Questions in the other group.
  const sizesTab = panelTab(panelA);
  const sizesGroup = allPanes(await root()).find((p) => p.tabs.includes(sizesTab))!.id;
  const shell = await b.rect(`.tab[data-tab-sid="${shellA}"]`);
  const strip = await b.rect(`[data-tabstrip="${sizesGroup}"] .tab-new`);
  await b.drag([shell!.x + 20, shell!.y + shell!.h / 2], [strip!.x - 6, strip!.y + strip!.h / 2]);
  await b.click(`.tab[data-tab-sid="${shellA}"]`);
  const uri = `muster://panel/${panelA}`;
  await R("session.input", { id: shellA, data: `clear; echo '${uri}'\r` });
  const sizesLink = await mark(`${QV} .qv-links`, ".qv-link", "Sizes panel", "opener");
  await b.click(sizesLink);
  await b.wait(`!!document.querySelector('[data-panel-view="${panelA}"][data-peeking][data-placed]')`);
  const point = `(() => {
    const t = ${M}.term(${shellA}), buf = t.buffer.active;
    const r = t.element.querySelector('.xterm-screen').getBoundingClientRect();
    for (let row = 0; row < t.rows; row++) {
      if (buf.getLine(buf.viewportY + row)?.translateToString(true) === '${uri}') {
        return { x: r.x + 4.5 * r.width / t.cols, y: r.y + (row + 0.5) * r.height / t.rows };
      }
    }
  })()`;
  await b.wait(point);
  const { x, y } = await b.eval(point);
  await b.send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
  await b.sleep(300);
  await b.clickAt(x, y);
  await b.wait(`!document.querySelector('.card-peek') && !!document.querySelector('[data-tabstrip="${sizesGroup}"] .tab.active[data-tab-sid="${sizesTab}"]')`);
  await b.wait(`(() => {
    const slot = document.querySelector('[data-panel-slot="${panelA}"]').getBoundingClientRect();
    const view = document.querySelector('[data-panel-view="${panelA}"][data-placed]').getBoundingClientRect();
    return Math.abs(slot.x - view.x) < 2 && Math.abs(slot.y - view.y) < 2 && Math.abs(slot.width - view.width) < 2;
  })()`);
  ok("the terminal link closes the peek and shows the live panel in the selected tab");

  // ---- The PR card: its summary links to B's panel; "Open Builder's tab" shows B's shell.
  const pr = await R("mock.pr_post", { n: 245, title: "Show the build log on the card", agent: "Builder", session: shellB,
    summary: `The [build log](muster://panel/${panelB}) has the details.` });
  await b.wait(`!!document.querySelector('.prs-tab')`, 10000);
  await b.click(".prs-tab");
  await b.wait(`!!document.querySelector('.prs-view .pb-stage .qv-q')`, 6000);
  if (!(await b.eval(`document.querySelector('.prs-view .pb-stage .qv-q').textContent.includes('build log')`))) {
    await b.click(`#prs-pill-${pr.id}`);
    await b.sleep(300);
  }
  await b.eval(`globalThis.__calls.length = 0; globalThis.__input = 0`);
  const prClicks = [
    { what: "PR summary link to B's panel", scope: ".prs-view .pb-stage .qv-ctx", sel: ".qv-inline-link", text: "build log",
      kind: "panel" as Kind, expect: { id: panelB, text: "Build log" }, back: "esc" as const, shot: "cl-06-pr-peek-panel" },
    { what: "PR: Open Builder's tab", scope: ".prs-view .pb-dock", sel: ".qv-link", text: "Open Builder's tab",
      kind: "term" as Kind, expect: { id: shellB, text: "builder-was-here-4711" }, back: "button" as const, shot: "cl-07-pr-peek-terminal" },
  ];
  for (const c of prClicks) {
    const sel = await mark(c.scope, c.sel, c.text, "opener");
    await clickOnCard(".prs-view", sel);
    await afterClick(c.what, ".prs-view", `#${pr.number}`, c.kind, c.expect);
    if (c.shot) await shot(c.shot);
    await backToCard(".prs-view", c.back, sel);
  }
  ok("2 clicks on the PR card");

  if (failures.length) {
    console.log(`\n${failures.length} failed assertions:`);
    for (const f of failures) console.log(`  ✗ ${f}`);
    throw new Error(`FAILED: ${failures[0]}`);
  }
  ok("every card link opened in place: channel A kept, no terminal focused, nothing typed, the card one click away");

  // A real click starts the mock countdown. Esc goes back from the summary link while
  // the countdown keeps running. A fresh post after the merge waits for the reader.
  await b.click(".prs-view .pm-merge");
  await b.wait("!!document.querySelector('.prs-view .pm-cancel:not(:disabled)')");
  const summary = await mark(".prs-view .qv-ctx", ".qv-inline-link", "build log", "opener");
  await clickOnCard(".prs-view", summary);
  await b.wait("document.activeElement?.matches('.prs-view .peek-back')");
  await b.key("Escape");
  await b.wait("!document.querySelector('.prs-view .card-peek')");
  check(await b.eval("!!document.querySelector('.prs-view .pm-cancel:not(:disabled)')"), "Esc from a peek kept the countdown");
  await b.click(summary);
  await b.wait("document.querySelector('.prs-view .qv-ah')?.textContent === 'Merged'", 12000);
  await R("mock.pr_post", { n: 246, title: "Add build durations" });
  await b.wait("!!document.querySelector('.prs-view .pb-new')");
  check(await b.eval("document.querySelector('.prs-view .peek-back')?.textContent === '‹ Back to #245'"), "the arrival kept the peek and card");
  await b.click(".prs-view .peek-back");
  ok("Esc leaves the mock merge counting down; a new PR waits while the finished card's peek is open");

  // ---- Header: "Open in Builder" does what a link did before (B shown, its panel active).
  await b.click(".questions-tab");
  await b.wait(`!!document.querySelector('${QV} .qv-card')`, 3000);
  // Move B's panel away first. Bringing the frame here for the peek must not add its tab
  // or split even in B's background layout. Only the explicit Open action may do that.
  const otherWindow = await R("window.create", { name: "Build reports" });
  const sourceShell = await R("session.spawn", { channel_id: chanB, kind: "shell", window_id: otherWindow.id });
  await R("panel.move", { id: panelB, window_id: otherWindow.id });
  await b.wait(`${M}.panels.value.get(${panelB})?.window_id === ${otherWindow.id}`);
  const sourceSplit = splitPane(emptyLayout([sourceShell.id]), "bottom", panelTab(panelB));
  await R("window.set_layout", { id: otherWindow.id, layout: { v: 2, active: chanB, layouts: { [chanB]: sourceSplit } } });
  await b.send("Runtime.evaluate", { expression: `globalThis.sourceWindow = window.open(${JSON.stringify(url + "&window=" + otherWindow.id)})`, userGesture: true });
  const source = "globalThis.sourceWindow";
  const sourceFrame = `${source}.document.querySelector('[data-panel-view="${panelB}"][data-placed]')`;
  const sourceLayout = `JSON.stringify(${source}.__muster.layout.value)`;
  await b.wait(`${source}?.__muster?.windowId.value === ${otherWindow.id} && ${sourceFrame}`);
  await b.send("Page.bringToFront");
  const originalSplit = await b.eval(sourceLayout);
  check(allPanes(JSON.parse(originalSplit).root).some((p) => p.tabs.length === 1 && p.active === panelTab(panelB)),
    "the source window shows the panel in its own split");
  const checkSource = async (after: string) => {
    const restored = `${source}.__muster.panels.value.get(${panelB})?.window_id === ${otherWindow.id} &&
      ${sourceLayout} === ${JSON.stringify(originalSplit)} && !!${sourceFrame}`;
    check(await b.wait(restored, 4000).then(() => true, () => false),
      `${after} returns the panel to its original tab and split in the source window`);
  };
  const beforeMove = await b.eval(`JSON.stringify(${M}.channelLayout.value.layouts)`);
  let sel = await mark(`${QV} .qv-ctx`, ".qv-inline-link", "build log", "opener");
  await b.click(sel);
  await b.wait(`!!document.querySelector('${QV} .card-peek')`, 3000);
  await b.wait(`${M}.panels.value.get(${panelB})?.window_id === ${win} && !!document.querySelector('[data-panel-view="${panelB}"][data-placed]')`);
  check(beforeMove === await b.eval(`JSON.stringify(${M}.channelLayout.value.layouts)`), "bringing a remote panel for the peek preserved every layout");
  await b.click(`${QV} .peek-back`);
  await checkSource("Back");
  check(beforeMove === await b.eval(`JSON.stringify(${M}.channelLayout.value.layouts)`), "Back from a remote panel kept every layout");
  const peekRemote = async () => {
    const link = await mark(`${QV} .qv-ctx`, ".qv-inline-link", "build log", "opener");
    await b.click(link);
    await b.wait(`!!document.querySelector('[data-panel-view="${panelB}"][data-peeking][data-placed]')`);
  };
  await peekRemote();
  await b.key("Escape");
  await checkSource("Esc");
  await peekRemote();
  await b.click(`[data-channel-id="${chanB}"] .channel-select`);
  await b.wait(`${M}.activeChannelId.value === ${chanB} && !document.querySelector('.card-peek')`);
  await checkSource("Switching channels");
  await b.click(`[data-channel-id="${chanA}"] .channel-select`);
  await b.click(".questions-tab");
  await peekRemote();
  await b.key("Alt+W");
  await b.wait("!document.querySelector('.questions-tab')");
  await checkSource("Closing the card tab");
  ok("Back, Esc, switching channels and closing Questions return the panel to its source split");
  await b.key("Ctrl+Shift+P");
  await b.type("Questions (what");
  await b.key("Enter");
  await b.wait(`!!document.querySelector('${QV} .qv-card')`);
  sel = await mark(`${QV} .qv-ctx`, ".qv-inline-link", "build log", "opener");
  await b.click(sel);
  await b.wait(`document.activeElement?.matches('.peek-back')`);
  await b.wait(`${M}.panels.value.get(${panelB})?.window_id === ${win}`);
  const head = await b.eval(`(() => { const p = document.querySelector('${QV} .card-peek');
    return { back: p.querySelector('.peek-back').textContent, title: p.querySelector('.peek-title').textContent,
      kind: p.querySelector('.peek-kind').textContent, open: p.querySelector('.peek-open').textContent,
      focus: document.activeElement === p.querySelector('.peek-back') }; })()`);
  check(head.back === `‹ Back to ${card}`, `the back control names the card (${head.back})`);
  check(head.title === "Build log" && /panel/i.test(head.kind), `the header names the panel (${head.title}, ${head.kind})`);
  check(head.open === "Open in Builder", `the open button names the other channel (${head.open})`);
  check(head.focus, "the keyboard is on the back control while the peek is open");
  await b.click(`${QV} .card-peek .peek-open`);
  await b.wait(`${M}.activeChannelId.value === ${chanB}`, 4000);
  await b.wait(`!!document.querySelector('.tab.active[data-tab-sid="${panelTab(panelB)}"]')`, 4000);
  await b.eval(`${source}.close()`);
  await b.send("Page.bringToFront");
  ok(`the peek's header: "${head.back}", "${head.title}" (${head.kind}), and "${head.open}" switches to B with the panel shown`);
  await b.click(`[data-channel-id="${chanA}"] .channel-select`);
  await b.wait(`${M}.activeChannelId.value === ${chanA}`, 3000);
  await b.click(".questions-tab");
  await b.wait(`!!document.querySelector('${QV} .qv-card')`, 3000);

  // ---- Links in a terminal and a note keep their behaviour: a note's Ctrl+click still selects
  // the tab (here: the Questions tab's own note link test lives in e2e_links.ts). Gone things: a
  // short message and no peek.
  const gone = await R("note.create", { title: "Gone soon", body: "x" });
  await R("mock.question_post", { asker_session: shellB, asker: "Builder", question: "A gone link?",
    context: `See [the old note](muster://note/${gone.id}).`, example: "Nothing.", options: [{ text: "Yes" }],
    if_no_answer: "Nothing." });
  await R("note.delete", { id: gone.id }).catch(() => {});
  await b.wait(`!${M}.notes.value.has(${gone.id})`, 3000);
  await R("panel.move", { id: panelB, window_id: otherWindow.id });
  await b.wait(`${M}.panels.value.get(${panelB})?.window_id === ${otherWindow.id}`);
  await peekRemote();
  await b.eval(`[...document.querySelectorAll('${QV} .qv-row')].find((r) => r.textContent.includes('A gone link?')).click()`);
  await b.wait(`document.querySelector('${QV} .qv-q')?.textContent.includes('A gone link')`, 3000);
  await b.wait(`${M}.panels.value.get(${panelB})?.window_id === ${otherWindow.id} && !document.querySelector('.card-peek')`);
  ok("changing cards returns the borrowed panel to its window");
  sel = await mark(`${QV} .qv-ctx`, ".qv-inline-link", "the old note", "opener");
  await b.click(sel);
  await b.wait(`[...document.querySelectorAll('.toast')].some((t) => t.textContent.includes('no longer exists'))`, 3000);
  check(!(await b.eval(`!!document.querySelector('${QV} .card-peek')`)), "a link to a gone note opens no peek");
  ok("a link to a deleted note shows the short message and no peek");

  // ---- Narrow: the peek fills the card area, same header.
  await b.eval(`[...document.querySelectorAll('${QV} .qv-row')].find((r) => r.textContent.includes('Ship the build log')).click()`);
  await b.size(700, 820);
  await b.sleep(500);
  if (!(await b.eval(`!!document.querySelector('${QV}.paging')`))) {
    await b.eval(`[...document.querySelectorAll('${QV} .qv-row')].find((r) => r.textContent.includes('Ship the build log')).click()`);
  }
  await b.wait(`!!document.querySelector('${QV}.narrow.paging')`, 3000);
  sel = await mark(`${QV} .qv-ex`, ".qv-inline-link", "review notes", "opener");
  await b.click(sel);
  await b.wait(`!!document.querySelector('${QV} .card-peek .peek-note')`, 3000);
  const fill = await b.eval(`(() => { const p = document.querySelector('${QV} .card-peek').getBoundingClientRect();
    const v = document.querySelector('${QV} .qv-body').getBoundingClientRect();
    return { w: p.width, vw: v.width, h: p.height, vh: v.height }; })()`);
  check(Math.abs(fill.w - fill.vw) < 2 && Math.abs(fill.h - fill.vh) < 2, `narrow: the peek fills the card area (${JSON.stringify(fill)})`);
  await shot("cl-08-narrow-peek-note");
  await b.key("Escape");
  await b.wait(`!document.querySelector('${QV} .card-peek') && !!document.querySelector('${QV}.paging .qv-card')`, 3000);
  ok("narrow: the peek fills the card area; Esc returns to the card");

  // The mock removes an unclaimed window when its last panel leaves.
  const empty = await R("window.create", {});
  await R("panel.move", { id: panelB, window_id: empty.id });
  await b.wait(`${M}.panels.value.get(${panelB})?.window_id === ${empty.id}`);
  await peekRemote();
  await b.click(`${QV} .peek-back`);
  const builderLayout = `${M}.channelLayout.value.layouts[${chanB}].root`;
  const builderTabs = async () => allPanes(await b.eval(builderLayout)).flatMap((p) => p.tabs);
  await b.click(`[data-channel-id="${chanB}"] .channel-select`);
  await b.wait(`!!document.querySelector('.panel-tab[data-tab-sid="${panelTab(panelB)}"]')`);
  await b.click(`[data-channel-id="${chanA}"] .channel-select`);
  await b.click(".questions-tab");
  if (!await b.eval(`!!document.querySelector('${QV}.paging')`)) {
    await b.eval(`[...document.querySelectorAll('${QV} .qv-row')].find(r => r.textContent.includes('Ship the build log')).click()`);
  }
  await R("panel.move", { id: panelB, window_id: otherWindow.id });
  await b.wait(`${M}.panels.value.get(${panelB})?.window_id === ${otherWindow.id}`);
  await peekRemote();
  await R("panel.dismiss", { id: panelB });
  await b.wait(`!!document.querySelector('${QV} .peek-gone')`);
  await b.click(`${QV} .peek-back`);
  check(!(await builderTabs()).includes(panelTab(panelB)) && !await b.eval(`${M}.panels.value.has(${panelB})`),
    "closing a borrowed panel leaves no stale tab");
  ok("a missing source leaves a normal tab here, and a panel closed during a peek stays closed");

  const errors = b.console.filter((l) => /^(error|exception)/i.test(l));
  check(!errors.length, `no console errors:\n  ${errors.join("\n  ")}`);
  console.log("card link checks passed");
} catch (e) {
  if (failures.length && !String(e).includes(failures[0])) {
    console.log(`\n${failures.length} failed assertions before this:`);
    for (const f of failures) console.log(`  ✗ ${f}`);
  }
  await b.shot(`${shots}/cl-zz-failed.png`).catch(() => {});
  throw e;
} finally {
  await b.close();
}
