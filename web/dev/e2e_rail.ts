// Run against a fresh isolated dev mock with a separate Chromium profile.
import { launch } from "./cdp.ts";
const [url, profile, port] = Deno.args;
const origin = new URL(url);
if (
  origin.hostname !== "127.0.0.1" || !profile || !Number(port) ||
  (await (await fetch(new URL("/api/health", url))).json()).version !== "mock"
) throw Error("Expected a local mock, profile directory and CDP port");
const b = await launch(Number(port), profile);
const wait = (sel: string) => b.wait("document.querySelector(" + JSON.stringify(sel) + ") != null");
const count = (n: number) => b.wait("document.querySelectorAll('.a-card').length===" + n);
/** The window's groups: each one's tabs (terminals as t, a Discuss agent included; cards as c), the open one in capitals. */
const groups = () =>
  b.eval<string>(`(() => { const walk = n => n.type === 'pane' ? [n] : n.children.flatMap(walk);
    return walk(globalThis.__muster.layout.value.root).map(p => p.tabs.map(t => {
      const k = t > 0 ? 't' : 'c'; return t === p.active ? k.toUpperCase() : k; }).join('')).join(' | '); })()`);
const expectGroups = async (want: string, what: string) => {
  const got = await groups();
  if (got !== want) throw new Error(what + ": expected " + want + ", got " + got);
};
const dismiss = () => b.eval("document.querySelectorAll('.toast-x').forEach(e=>e.click())");
/** The open card's tab: its selector and box. */
const openCard = async () => {
  const sel = `[data-tab-sid="${await b.eval("document.querySelector('.pane.focused .tab.active').dataset.tabSid")}"]`;
  await b.eval(`document.querySelector('${sel}').scrollIntoView({ inline: 'center' })`);
  const r = await b.rect(sel);
  if (!r) throw new Error("No tab for the open card");
  return { sel, x: r.x + 20, y: r.y + r.h / 2 };
};
/** Drag the open card out of the only group to its right edge, or back into the first group. */
const dragCard = async (to: "split" | "back") => {
  const from = await openCard(), body = await b.rect("[data-pane-body]");
  if (!body) throw new Error("No group to drop on");
  await b.drag([from.x, from.y], [body.x + (to === "split" ? body.w - 20 : body.w / 2), body.y + body.h / 2]);
  await b.wait("document.querySelectorAll('.pane').length === " + (to === "split" ? 2 : 1));
};
/** Do `move`, which must build the card's view anew (else it proves nothing about its drafts). */
const rebuilt = async (move: () => Promise<unknown>, what: string) => {
  const card = `[data-card-tab="${await b.eval("document.querySelector('.pane.focused .tab.active').dataset.tabSid")}"]`;
  await b.eval(`globalThis.oldCard = document.querySelector('${card}')`);
  await move();
  await wait(card);
  if (await b.eval(`oldCard === document.querySelector('${card}')`)) {
    throw new Error(what + " kept the same view: this check no longer covers a rebuilt one");
  }
};
const expectValue = async (sel: string, want: string, what: string) => {
  const got = await b.eval(`document.querySelector('${sel}')?.value ?? null`);
  if (got !== want) throw new Error(what + ": expected " + JSON.stringify(want) + ", got " + JSON.stringify(got));
};
try {
  await b.size(1440, 900);
  await b.goto(url);
  await b.wait("globalThis.__muster?.windowId.value != null");
  const scheduleId = await b.eval<number>(`(async()=>{
    const m=globalThis.__muster;
    const w=await m.rpc.call("workspace.add",{path:"/tmp",name:"Northstar"});
    await m.rpc.call("channel.create",{workspace_id:w.id,window_id:m.windowId.value,name:"Checkout total",agent:"codex",prompt:"Review the order total."});
    const schedule=await m.rpc.call("schedule.create",{
      agent:"worker",name:"Daily launch digest",prompt:"Prepare the launch digest.",
      when:{kind:"cron",cron:"0 9 * * *"},paused:true
    });
    await m.rpc.call("mock.rail_seed",{resume_schedule_id:schedule.id});
    return schedule.id;
  })()`);
  await count(8);
  await dismiss();
  await b.key("Alt+i");
  await b.wait("!document.querySelector('.action-rail,.questions-tab,.prs-tab')");
  await b.key("Alt+i");
  await wait(".action-rail.right");
  await b.eval("document.querySelector('.rail-edge').focus()");
  await b.key("Left");
  await wait('.rail-edge[aria-valuenow="320"]');
  await b.click(".a-types button:last-child");
  await count(3);
  await b.eval(
    "const project=document.querySelector('.a-view select');project.value='Beacon';project.dispatchEvent(new Event('change',{bubbles:true}))",
  );
  await count(1);
  await b.eval("project.value='';project.dispatchEvent(new Event('change',{bubbles:true}))");
  await b.click(".a-types button:first-child");
  await count(8);
  await b.click(".a-card [aria-label=Snooze]");
  await b.type("2 hours");
  await b.key("Enter");
  await count(7);
  await b.click(".snz");
  await count(3);
  await b.click(".a-card button");
  await count(2);
  await b.click(".snz");
  await count(8);
  await b.eval("globalThis.__muster.rpc.call('card.snooze',{id:1,snoozed_until:Date.now()+1200})");
  await count(7);
  await count(8);
  console.log("Rail filters, keyboard, snooze, wake and automatic return passed");
  await b.click("[data-kind=pr] .a-start");
  await wait(".card-panel-view video");
  await expectGroups("tC", "Start in a channel with one group opens the card as its tab");
  await b.wait("document.querySelector('video')?.duration>2");
  await b.eval("const clip=document.querySelector('video');clip.muted=true;clip.play()");
  await b.wait("clip.currentTime>0.1");
  await b.eval("clip.pause();clip.currentTime=2.2");
  await b.wait("!clip.seeking && clip.currentTime>=2");
  await b.click(".photo");
  await wait(".qv-lightbox");
  await b.key("Escape");
  await b.wait("!document.querySelector('.qv-lightbox')");
  await b.sleep(800);
  const merge = await b.rect(".pm-merge");
  await b.click(".pm-merge");
  await wait(".pm-cancel");
  const cancel = await b.rect(".pm-cancel");
  if (!merge || !cancel || Math.abs(merge.x - cancel.x) > 2 || Math.abs(merge.y - cancel.y) > 2) {
    throw new Error("Cancel moved away from Merge");
  }
  await b.click(".pm-cancel");
  await wait(".pm-merge");
  console.log("Video playback and seeking, zoom and merge cancellation passed");
  // Unsent words stay with the card when its tab is dragged into a split and back.
  const ask = ".a-dock .pm-ask textarea", askButton = ".a-dock .pm-ask-btn";
  await b.click(askButton);
  await wait(ask);
  await b.type("Keep the old label");
  await rebuilt(() => dragCard("split"), "Dragging the card into a split");
  await expectGroups("T | C", "the card with an open Ask for changes form is dragged into a split");
  await expectValue(ask, "Keep the old label", "Ask for changes after dragging the card into a split");
  await b.eval(`(() => { const e = document.querySelector('${ask}'); e.focus(); e.setSelectionRange(e.value.length, e.value.length); })()`);
  await b.type(" on phones");
  await rebuilt(() => dragCard("back"), "Dragging the card back");
  await expectGroups("tC", "the card is dragged back");
  await expectValue(ask, "Keep the old label on phones", "Ask for changes after dragging the card back");
  await rebuilt(async () => {
    const card = await openCard();
    await b.click('.pane [role="tab"]:first-child');
    await expectGroups("Tc", "the terminal is shown");
    await b.click(card.sel);
  }, "Showing the terminal and the card again");
  await expectValue(ask, "Keep the old label on phones", "Ask for changes after showing another tab");
  // Back drops them; so does closing the tab.
  await b.click(".a-dock .pm-ask + .pb-btns .qv-btn:not(.primary)");
  await wait(askButton);
  await b.click(askButton);
  await wait(ask);
  await expectValue(ask, "", "Ask for changes after Back");
  await b.type("Never mind");
  await b.click((await openCard()).sel + " .tab-close");
  await expectGroups("T", "the card's tab is closed");
  await b.click("[data-kind=pr] .a-start");
  await wait(askButton);
  await expectGroups("tC", "the card is opened again");
  if (await b.eval(`!!document.querySelector('${ask}')`)) throw new Error("Closing the card's tab must drop its unsent words");
  // A reason for Reject, although the press that starts the drag closes its popover.
  const reject = ".a-dock [aria-label=Reject]", reason = ".card-pop textarea";
  await b.click(reject);
  await wait(reason);
  await b.type("Wrong branch");
  await rebuilt(() => dragCard("split"), "Dragging the card into a split");
  await b.wait("!document.querySelector('.card-pop')");
  await b.click(reject);
  await wait(reason);
  await expectValue(reason, "Wrong branch", "Reject reason after dragging the card into a split");
  await b.click(".card-pop .row .pb1:not(.danger)");
  await b.click(reject);
  await wait(reason);
  await expectValue(reason, "", "Reject reason after Cancel");
  await b.key("Escape");
  await b.wait("!document.querySelector('.card-pop')");
  await dragCard("back");
  await expectGroups("tC", "the card is dragged back");
  console.log("Unsent Ask for changes words and Reject reasons survive dragging the card into a split and back");
  await b.click("[data-kind=question] .a-start");
  await wait(".answer .qv-opt");
  // Words first: typing them unpicks an option, picking one keeps them.
  await b.click(".answer textarea");
  await b.type("After the weekend");
  await b.click(".answer .qv-opt:nth-child(2)");
  await rebuilt(() => dragCard("split"), "Dragging the question into a split");
  await expectGroups("tC | C", "the question is dragged into a split");
  await expectValue(".answer textarea", "After the weekend", "The answer after dragging the question into a split");
  await wait('.answer .qv-opt:nth-child(2)[aria-pressed="true"]');
  await dragCard("back");
  await expectGroups("tcC", "the question is dragged back");
  await expectValue(".answer textarea", "After the weekend", "The answer after dragging the question back");
  // A drag of the card that isn't open, dropped where it was or cancelled with Esc, selects nothing.
  const idle = await b.rect('.pane [role="tab"]:nth-child(2)');
  if (!idle) throw new Error("No second tab to drag");
  const ix = idle.x + 20, iy = idle.y + idle.h / 2;
  const mouse = (type: string, x: number) => b.send("Input.dispatchMouseEvent", { type, x, y: iy, button: "left", buttons: type === "mouseReleased" ? 0 : 1, clickCount: 1 });
  for (const escape of [false, true]) {
    await b.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: ix, y: iy });
    await mouse("mousePressed", ix);
    await mouse("mouseMoved", ix + 6);
    await mouse("mouseMoved", ix + 12);
    await wait(".drag-ghost");
    if (escape) {
      await b.key("Escape");
      await b.wait("!document.querySelector('.drag-ghost')");
    }
    await mouse("mouseReleased", ix + 12);
    await b.sleep(150);
    await expectGroups("tcC", escape ? "a card drag cancelled with Esc" : "a card dropped where it was");
  }
  await b.click('.pane [role="tab"]:nth-child(2)');
  await expectGroups("tCc", "a click selects the card");
  await b.click('.pane [role="tab"]:nth-child(3)');
  await expectGroups("tcC", "a click selects the question");
  await wait(".answer .qv-opt");
  console.log("An answer in progress survives the drag; a cancelled drag of another card selects nothing");
  await b.click(".answer .qv-btn.primary");
  await wait(".toast-action");
  await b.click(".toast-action");
  await wait(".answer .qv-opt");
  await count(8);
  await b.click(".rh-btn");
  await wait(".action-rail.left");
  await b.click("[data-kind=card] .a-start");
  await wait(".a-dock");
  await expectGroups("tccC", "later cards share the only group");
  const rpc = (method: string, params: unknown) =>
    b.eval(`globalThis.__muster.rpc.call('${method}', ${JSON.stringify(params)})`);
  const combined =
    "document.querySelector('.a-dock .btn.primary')?.textContent.includes('Mark as sent & resume schedule')";
  await b.wait(combined);
  const only = '.a-dock [aria-label="Mark done only"]';
  await wait(only);
  await b.wait("document.querySelector('.a-resume')?.textContent.includes('Daily launch digest')");
  await b.wait("document.querySelector('.a-dock .btn.primary')?.dataset.tip.includes('Daily launch digest')");
  await b.size(940, 800);
  await b.wait(`document.querySelector('.a-dock').clientWidth < 410`);
  const fits = await b.eval(`(() => {
    const dock = document.querySelector('.a-dock');
    return dock.scrollWidth <= dock.clientWidth && [...dock.querySelectorAll('button')].every(
      button => button.scrollWidth <= button.clientWidth && button.scrollHeight <= button.clientHeight
    );
  })()`);
  if (!fits) throw new Error("Narrow action dock clipped a button");
  await b.size(1440, 900);
  await rpc("schedule.pause", { id: scheduleId, on: false });
  await b.wait(
    "!document.querySelector('.a-resume') && document.querySelector('.a-dock .btn.primary')?.textContent.includes('Mark as sent')",
  );
  await b.wait(`!document.querySelector('${only}')`);
  await rpc("schedule.pause", { id: scheduleId, on: true });
  await b.wait(combined);
  // Leave the card open past a paused trigger's end without a fresh status event.
  const end = Date.now() + 1500;
  await rpc("schedule.update", { id: scheduleId, when: { kind: "url", name: "launch" }, ends_at: end });
  await b.wait(`globalThis.__muster.schedules.value.some(s => s.id === ${scheduleId} && s.ends_at === ${end})`);
  await b.wait(combined);
  await b.wait(`!document.querySelector('.a-resume') && !document.querySelector('${only}')`);
  if (Date.now() < end) throw new Error("Resume disappeared before the schedule ended");
  await rpc("schedule.update", { id: scheduleId, when: { kind: "cron", cron: "0 9 * * *" }, ends_at: null });
  await b.wait(combined);
  await wait(".step input");
  // Top to bottom: the steps, the text they point to below, the links, and only then the fold.
  const parts = await b.eval<string>(`[...document.querySelectorAll('.a-page > .a-sect')].map(s =>
    s.matches('details') ? 'details' : s.getAttribute('aria-label') ?? s.querySelector('.h2').firstChild.textContent.trim()).join(' > ')`);
  if (parts !== "Your steps > Ready to copy > Links > details") throw new Error("Wrong card order: " + parts);
  if (!await b.eval(`(() => {
    const fold = document.querySelector('.a-page > details'), links = [...document.querySelectorAll('[aria-label=Links] .btn')];
    return !fold.open && !fold.querySelector('.card-links') && links.length === 2 &&
      links.every(e => e.checkVisibility() && e.getBoundingClientRect().bottom <= fold.getBoundingClientRect().top);
  })()`)) throw new Error("The card's links must show above the closed Details");
  // Every step's link opens and every copy button copies its own text, in one click each.
  await b.eval(`globalThis.opened = []; globalThis.copied = [];
    globalThis.open = url => { opened.push(url); return null; };
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: async t => { copied.push(t); } } });`);
  const press = async (sel: string) => {
    await b.eval(`document.querySelector('${sel}').scrollIntoView({block:'center'})`);
    await b.click(sel);
  };
  await press(".steps li:nth-child(1) .card-links .btn");
  await press("[aria-label=Links] .btn:nth-child(2)");
  const opened = await b.eval("opened.join(' ')");
  if (opened !== "https://mail.example/campaigns/new?list=beta https://beacon.example/plan") {
    throw new Error("Wrong pages opened: " + opened);
  }
  for (const [step, row] of [[2, 1], [2, 2], [4, 1]]) {
    const button = `.steps li:nth-child(${step}) .step-copy-row:nth-child(${row}) .cbtn`;
    await press(button);
    await wait(button + ".done");
  }
  const copied = await b.eval("copied.join(' | ')");
  if (copied !== "Beacon is open. Your invite is inside. | hello@beacon.example | test@beacon.example") {
    throw new Error("Wrong text copied: " + copied);
  }
  if (await b.eval("document.querySelector('.step input:checked')")) throw new Error("Copying must not tick a step");
  await press(".copy .cbtn");
  await wait(".copy .cbtn.done");
  console.log("Steps come first with their own links and copy buttons; card links stay above Details");
  // Card-writer takes the open card back for new words: gone from the rail, then here again.
  await rpc("card.mock_writing", { id: 1, on: true });
  await count(7);
  await b.wait("document.querySelector('.card-panel-view').textContent.includes('Card-writer is rewording this card')");
  await rpc("card.mock_writing", { id: 1, on: false });
  await count(8);
  await wait(".step input");
  console.log("A card in writing leaves the rail and comes back to its open tab");
  await b.eval("document.querySelector('.step').scrollIntoView({block:'center'})");
  await b.click(".step input");
  await wait(".step input:checked");
  await b.wait("document.querySelector('.step:has(:checked)') && !document.querySelector('.toast-action')");
  await dismiss();
  const n = await b.eval("globalThis.__muster.windowSessions.value.length");
  // The terminal's program is in another folder than its channel (/tmp): the agent must follow it there.
  const terminal = await b.eval<number>("globalThis.__muster.windowSessions.value[0].id");
  await rpc("mock.session_state", { id: terminal, live_cwd: "/usr" });
  await b.wait(`globalThis.__muster.sessions.value.get(${terminal})?.live_cwd === "/usr"`);
  // One group: the agent opens as its tab, in the terminal's folder although the card covers it.
  await b.eval(`(() => { const r = globalThis.__muster.rpc, call = r.call.bind(r);
    globalThis.spawns = []; r.call = (m, p) => { if (m === 'session.spawn') spawns.push(p); return call(m, p); }; })()`);
  await b.click(".a-dock [aria-label=Discuss]");
  await b.wait("globalThis.__muster.windowSessions.value.length===" + (n + 1));
  await b.wait("globalThis.__muster.focusedSession.value?.id > 0");
  await expectGroups("tcccT", "Discuss in the only group opens the agent as its tab");
  if (!await b.eval('spawns.length === 1 && spawns[0].cwd === "/usr"')) {
    throw new Error("Discuss did not follow the terminal under the card: " + await b.eval("JSON.stringify(spawns)"));
  }
  await dismiss();
  // Dragged to the edge, the card has a group of its own, and Discuss uses the other one.
  const cardTab = `[data-tab-sid="${await b.eval("globalThis.__muster.layout.value.root.tabs.at(-2)")}"]`;
  await b.eval(`document.querySelector('${cardTab}').scrollIntoView({ inline: 'center' })`);
  await b.click(cardTab);
  await b.wait(combined);
  const from = await b.rect(cardTab), body = await b.rect("[data-pane-body]");
  if (!from || !body) throw new Error("No card tab to drag");
  await b.drag([from.x + 20, from.y + from.h / 2], [body.x + body.w - 20, body.y + body.h / 2]);
  await b.wait("document.querySelectorAll('.pane').length === 2");
  await expectGroups("tccT | C", "dragging the card out splits the group");
  await b.click(".a-dock [aria-label=Discuss]");
  await b.wait("globalThis.__muster.windowSessions.value.length===" + (n + 2));
  await b.wait("globalThis.__muster.focusedSession.value?.id > 0");
  await expectGroups("tcctT | C", "with two groups, Discuss opens beside the card");
  // Two thirds for the card: the pictures and clips checked below fit without scrolling.
  const gutter = await b.rect(".gutter");
  if (!gutter) throw new Error("No divider between the groups");
  await b.drag([gutter.x + gutter.w / 2, body.y + 300], [body.x + body.w / 3, body.y + 300]);
  await dismiss();
  await b.wait(combined);
  console.log("One group stays one for Start and Discuss; a dragged-out card keeps its own group");
  await b.click(".a-dock .btn.primary");
  await count(7);
  await b.wait(
    "document.querySelector('.toast-list')?.textContent.includes('resumed “Daily launch digest”')",
  );
  const { schedules } = await rpc("schedule.list", {});
  const saved = await rpc("card.get", { id: 1 });
  if (
    saved.status !== "done" || schedules.find((s: { id: number }) => s.id === scheduleId)?.paused !== false
  ) {
    throw new Error("Expected a completed card and resumed schedule");
  }
  await dismiss();
  console.log("Live schedule state, one-click completion and resume feedback passed");
  await b.click(".a-card [aria-label=Reject]");
  await b.click(".card-pop .quick button");
  await b.click(".card-pop .danger");
  await count(6);
  await b.sleep(700);
  await b.goto("about:blank");
  await b.goto(url);
  await wait('.action-rail.left .rail-edge[aria-valuenow="320"]');
  await wait(".card-panel-view .step input:checked");
  await count(6);
  console.log("Window layout and step progress survived reload");
  console.log("Answer undo, docking, copying, checklist, fresh discussion, completion and rejection passed");

  await b.click(".a-types button:nth-child(3)");
  for (const fromDock of [true, false]) {
    const { id } = await rpc("mock.question_post", {
      asker_session: 9999,
      asker: "editor",
      product: "Northstar",
      question: fromDock ? "Which date should the notice show?" : "When should the reminder go out?",
      kind: "own_words",
    });
    await rpc("question.answer", { id, words: "Friday" });
    await rpc("mock.question_delivery", {
      id,
      delivery: { status: fromDock ? "undelivered" : "refused", note: "the asking session ended" },
    });
    const row = ".a-card:has(.qv-dismiss)";
    await b.wait(`document.querySelector('${row} .a-due')?.textContent === 'Not delivered'`);
    await b.wait("document.querySelector('.a-head em').textContent === '7'");
    await dismiss();
    if (fromDock) {
      await b.click(row + " .a-start");
      await wait(".a-dock .qv-dismiss");
      await b.wait("document.querySelector('.a-dock').textContent.includes('Answered · not delivered')");
      await b.wait("!document.querySelector('.pscroll .qv-dismiss')");
      // Hold one failed request so we can check both surfaces before retrying.
      await b.eval(`(() => {
        const rpc = globalThis.__muster.rpc, call = rpc.call.bind(rpc);
        rpc.call = (method, params) => {
          if (method !== "question.dismiss") return call(method, params);
          rpc.call = call;
          return new Promise((_, reject) => {
            globalThis.failDismiss = () => reject(new Error("mock dismissal failed"));
          });
        };
      })()`);
      await b.click(row + " .qv-dismiss");
      await wait(".a-card .qv-dismiss:disabled");
      await wait(".a-dock .qv-dismiss:disabled");
      await b.eval("globalThis.failDismiss()");
      await b.wait("document.querySelector('.toast-error')?.textContent.includes('mock dismissal failed')");
      await wait(".a-card .qv-dismiss:enabled");
      await wait(".a-dock .qv-dismiss:enabled");
      await dismiss();
      await b.click(".a-dock .qv-dismiss");
      await b.wait("document.querySelector('.a-dock').textContent.includes('Answered · dismissed')");
      await b.wait("!document.querySelector('.a-dock .qv-dismiss')");
    } else {
      await b.click(row + " .qv-dismiss");
    }
    await b.wait("!document.querySelector('.a-card .qv-dismiss')");
    await b.wait("document.querySelector('.a-head em').textContent === '6'");
    await b.wait(`document.querySelector('.toast-list').textContent.includes('Dismissed Q${id}')`);
    const saved = await rpc("question.get", { id });
    if (!saved.answer.delivery.dismissed_at || saved.answer.words !== "Friday") {
      throw new Error("Dismiss must clear the warning and preserve the answer");
    }
    console.log("Failed delivery dismissed from " + (fromDock ? "the sticky dock" : "the rail"));
  }

  // The recap shares the schedule but has no custom completion label.
  await rpc("schedule.pause", { id: scheduleId, on: true });
  await rpc("card.unsnooze", { id: 5 });
  await b.click(".a-types button:last-child");
  await b.eval(`(() => {
    const select = document.querySelector('.a-view select');
    select.value = 'Beacon';
    select.dispatchEvent(new Event('change', { bubbles: true }));
  })()`);
  await count(1);
  await dismiss();
  await b.click("[data-kind=card] .a-start");
  await wait(only);
  await b.wait(
    "document.querySelector('.a-dock .btn.primary')?.textContent.includes('Mark done & resume schedule')",
  );
  await b.click(only);
  await count(0);
  await b.wait("document.querySelector('.toast-list')?.textContent.includes('Schedule unchanged')");
  const recap = await rpc("card.get", { id: 5 });
  const after = await rpc("schedule.list", {});
  if (
    recap.status !== "done" ||
    after.schedules.find((s: { id: number }) => s.id === scheduleId)?.paused !== true
  ) {
    throw new Error("Mark done only must leave the schedule paused");
  }
  console.log("Narrow dock, custom and default labels, and Mark done only passed");

  await b.size(1600, 1000);
  // A card that blocks production is pinned above the rest in every order, until it doesn't.
  const choose = (label: string, value: string) =>
    b.eval(`(() => {
      const select = document.querySelector('.a-view select[aria-label="${label}"]');
      select.value = ${JSON.stringify(value)};
      select.dispatchEvent(new Event('change', { bubbles: true }));
    })()`);
  const blocker = await rpc("mock.action_card", {
    project: "Northstar", title: "Add the DNS record", summary: "Customers can’t reach the new checkout without it.",
    blocking_prod: true,
  });
  await b.click(".a-types button:first-child");
  await choose("Project", "");
  const firstSection = "document.querySelector('.rail-scroll section')";
  for (const sort of ["deadline", "oldest", "newest", "project"]) {
    await choose("Sort cards", sort);
    await b.wait(`${firstSection}?.querySelector('.a-sec').textContent === 'Blocking production1'`);
    await b.wait(`${firstSection}.querySelector('.a-card.blocking .card-prod')?.textContent === 'Blocking prod'`);
    await b.wait("document.querySelectorAll('.card-prod').length === 1");
  }
  await choose("Sort cards", "deadline");

  // An answered question links the question and the card it waits for. Each opens its own tab.
  const post = (question: string) =>
    rpc("mock.question_post", {
      asker: "builder", asker_session: 44, product: "Northstar", question, context: "The new checkout is ready.",
      options: [{ text: "Yes" }, { text: "No" }], pick: ["a"], if_no_answer: "Nothing changes.",
    });
  const waiting = await post("Move everyone to the new checkout?"), day = await post("Which day should it happen?");
  await dismiss();
  const start = (text: string) =>
    b.eval(`[...document.querySelectorAll('.a-card')].find(c => c.textContent.includes(${JSON.stringify(text)})).querySelector('.a-start').click()`);
  const shownTitle = (title: string) =>
    b.wait(`document.querySelector('.pane.focused .card-panel-view .mk-title')?.textContent === ${JSON.stringify(title)}`);
  const link = (label: string) =>
    b.eval(`[...document.querySelectorAll('.pane.focused .qv-fate .qv-inline-link')].find(l => l.textContent === '${label}').click()`);
  await b.wait("[...document.querySelectorAll('.a-card')].some(c => c.textContent.includes('Move everyone to'))");
  await start("Move everyone to");
  await shownTitle(waiting.question);
  const waitingTab = await b.eval("document.querySelector('.pane.focused .tab.active').dataset.tabSid");
  await rpc("mock.question_record", { id: waiting.id, pick: ["a"] });
  const blockedBy = (by: Record<string, number>) =>
    rpc("mock.question_follow_through", { id: waiting.id, follow_through: { stage: "blocked", updated_at: Date.now(), ...by } });
  const waitsFor = (text: string) =>
    b.wait(`[...document.querySelectorAll('.pane.focused .qv-fate > div')].some(d => d.textContent === 'Waiting for${text}')`);
  await blockedBy({ blocked_by_card: blocker.id });
  await waitsFor(`A${blocker.id}`);
  await blockedBy({ blocked_by: day.id, blocked_by_card: blocker.id });
  await waitsFor(`Q${day.id} · A${blocker.id}`);
  await link(`A${blocker.id}`);
  await shownTitle(blocker.title);
  await b.wait("[...document.querySelectorAll('.pane.focused .a-chips .chip')].some(c => c.textContent === 'Blocking production')");
  const back = async () => {
    const tab = `.tab[data-tab-sid="${waitingTab}"]`;
    await b.eval(`document.querySelector('${tab}').scrollIntoView({ inline: 'center' })`);
    await b.click(tab);
  };
  await back();
  await shownTitle(waiting.question);
  await link(`Q${day.id}`);
  await shownTitle(day.question);
  await back();
  await shownTitle(waiting.question);
  // One that isn't there says so, and one card-writer has says when it comes back.
  await dismiss();
  await blockedBy({ blocked_by_card: 999 });
  await waitsFor("A999");
  await link("A999");
  await b.wait("document.querySelector('.toast-list')?.textContent.includes('Couldn’t open A999.')");
  await dismiss();
  await rpc("card.mock_writing", { id: blocker.id, on: true });
  await blockedBy({ blocked_by_card: blocker.id });
  await waitsFor(`A${blocker.id}`);
  await link(`A${blocker.id}`);
  await b.wait(`document.querySelector('.toast-list')?.textContent.includes('Card-writer is rewording A${blocker.id}')`);
  await rpc("card.mock_writing", { id: blocker.id, on: false });
  await rpc("mock.action_card", { id: blocker.id, blocking_prod: false });
  await b.wait("!document.querySelector('.card-prod')");
  await rpc("card.complete", { id: blocker.id });
  await rpc("mock.question_record", { id: day.id, pick: ["a"] });
  await dismiss();
  console.log("Pinned production blockers and the links to what a question waits for passed");

  const batch = await rpc("mock.question_batch", {});
  await b.click(".a-types button:first-child");
  await b.wait("Array.from(document.querySelectorAll('.a-view option')).some(o=>o.value==='Drift')");
  await b.eval(`(() => {
    const select = document.querySelector('.a-view select');
    select.value = 'Drift';
    select.dispatchEvent(new Event('change', { bubbles: true }));
  })()`);
  await count(1);
  await dismiss();
  await b.click("[data-kind=question] .a-start");
  await wait(".qv-slide img");
  await b.wait("document.querySelector('.qv-preview > video')?.videoHeight === 640");
  await b.eval("const inline = document.querySelector('.qv-preview > video'); inline.currentTime=1.2");
  await b.wait("!inline.seeking && Math.abs(inline.currentTime-1.2)<0.05");
  await b.click(".qv-preview .qv-slide-nav > button");
  await wait("dialog.qv-clip-dialog[open]");
  const expire = async (selector: string) => {
    const url = await b.eval(`document.querySelector('${selector}').getAttribute('src')`);
    if (!await rpc("mock.expire_video", { url })) throw Error("No matching video ticket");
    // Force a new HTTP request even if Chromium has the entire clip buffered.
    await b.eval(`document.querySelector('${selector}').src += '?expired'`);
    await b.wait(`!document.querySelector('${selector}')?.src.includes('${url}')`);
  };
  const expanded = "dialog[open] video";
  await b.wait("Math.abs(document.querySelector('dialog[open] video')?.currentTime-1.2)<0.05");
  await expire(expanded);
  await b.wait("Math.abs(document.querySelector('dialog[open] video')?.currentTime-1.2)<0.05");
  await b.eval("const story=document.querySelector('dialog[open] video');story.muted=true;story.play()");
  await b.wait("story.currentTime>1.35");
  await b.eval("story.pause();story.currentTime=2.1");
  await b.wait("!story.seeking && Math.abs(story.currentTime-2.1)<0.05");
  await b.key("Escape");
  await b.wait("!document.querySelector('dialog.qv-clip-dialog[open]')");
  const atSeek = "Math.abs(document.querySelector('.qv-preview > video')?.currentTime-2.1)<0.05";
  await b.wait(atSeek);
  // A second failure stops automatic requests. Manual retry re-arms recovery.
  await expire(".qv-preview > video");
  await wait(".qv-missing button");
  await b.click(".qv-missing button");
  await b.wait(atSeek);
  await expire(".qv-preview > video");
  await b.wait(atSeek);
  await b.eval("const fresh = document.querySelector('.qv-preview > video');fresh.muted=true;fresh.play()");
  await b.wait("fresh.currentTime>2.2");
  await b.click(".qv-preview .qv-slide-nav > button");
  await b.wait("document.querySelector('dialog[open] video')?.currentTime>2.3");
  await b.wait("document.querySelector('dialog[open] video')?.muted && !document.querySelector('dialog[open] video').paused");
  await b.key("Escape");
  await b.wait("document.querySelector('.qv-preview > video')?.currentTime>2.3");
  await b.eval("document.querySelector('.qv-preview > video').pause()");
  await b.eval("document.querySelector('.qv-slide img').src='data:image/png;base64,AAAA'");
  await wait(".qv-missing button");
  await b.click(".qv-missing button");
  await b.wait("document.querySelector('.qv-slide img')?.naturalWidth>0");
  await b.click('[aria-label="Next slide"]');
  await wait('.qv-slide img[alt="Tidal pools"]');
  await b.key("Right");
  await wait('.qv-slide img[alt="The old light"]');
  await b.click('[aria-label="Previous slide"]');
  await wait('.qv-slide img[alt="Tidal pools"]');
  await b.click(".qv-slide");
  await wait("dialog:modal .qv-lightbox");
  await b.wait("document.querySelector('.qv-lightbox img')?.clientWidth>100");
  await b.key("Escape");
  await b.wait("!document.querySelector('.qv-lightbox')");
  await b.click(".qv-candidate:first-child .qv-opt");
  await wait(".answer .qv-btn.primary:disabled");
  await b.click('[aria-label="Note on a"]');
  await b.type("  Cut the opening  ");
  await wait(".answer .qv-btn.primary:enabled");
  await b.click(".qv-candidate:last-child .qv-opt");
  await b.click('[aria-label="Note on b"]');
  await b.type("Keep the ferry");
  await b.wait("document.querySelector('.qv-sends')?.textContent.includes('notes on a, b')");
  // Open a single-choice review alongside the batch. Notes must stay with their own question.
  const single = await rpc("mock.question_post", {
    asker_session: 1, asker: "studio", project: "Drift", kind: "pick_one", pick: ["a"],
    question: "Choose a cover for Sunday", context: "Pick a still for the print edition.",
    options: [{ text: "Lookout", pictures: batch.options[1].pictures }, { text: "No cover" }],
  });
  await count(2);
  await b.click(".a-card:not(.open) .a-start");
  await wait('.qv-candidate .qv-opt[aria-pressed="true"]');
  await b.wait("document.querySelector('.qv-candidate input').value === ''");
  await b.click(".qv-candidate:first-child .qv-opt");
  await b.click('[aria-label="Note on a"]');
  await b.type("Try a different crop");
  await b.click(".answer .qv-btn.primary");
  await wait(".qv-saved-note");
  await b.wait("document.querySelector('.qv-answered').textContent.includes('No options selected')");
  const declined = (await rpc("question.get", { id: single.id })).answer;
  if (declined.picked.length || declined.words || declined.option_notes.a !== "Try a different crop") {
    throw Error("Expected a notes-only answer");
  }
  await count(1);
  await dismiss();
  await b.click("[data-kind=question] .a-start");
  await b.wait("document.querySelector('.qv-candidate input')?.value.trim() === 'Cut the opening'");
  await b.wait("document.querySelector('.qv-candidate:last-child .qv-opt')?.ariaChecked === 'true'");
  await b.size(1100, 800);
  await b.wait("document.querySelector('.qv-candidates').clientWidth < 410");
  if (!await b.eval(`Array.from(document.querySelectorAll('.qv-candidate,.qv-slide-nav'))
    .every(e => e.scrollWidth <= e.clientWidth)`)) throw Error("Narrow candidate overflow");
  await b.click(".answer .qv-btn.primary");
  await wait(".qv-answered .qv-saved-note");
  const { answer } = await rpc("question.get", { id: batch.id });
  const displayed = await b.eval("document.querySelector('.qv-answered').textContent");
  if (answer.picked.join() !== "b" || answer.option_notes.a !== "Cut the opening" ||
    answer.option_notes.b !== "Keep the ferry" || !displayed.includes("Cut the opening") ||
    !displayed.includes("Keep the ferry")) throw Error("Wrong batch answer: " + displayed);
  console.log("Portrait video, ticket refresh, slide retry, keyboard, zoom, narrow view, subset and notes passed");

  await b.size(1600, 1000);
  await dismiss();
  const mixed = await rpc("mock.question_post", {
    asker_session: 1, asker: "studio", project: "Drift", kind: "yes_no", pick: ["a"],
    question: "Replace the trailer?", context: "Compare the original with the vertical edit.",
    videos: [{ path: "/sample/checkout.webm", caption: "Original" }],
    options: [{ text: "Replace", video: batch.options[0].video },
      { text: "Keep", pictures: batch.options[1].pictures }],
  });
  await count(1);
  await b.click("[data-kind=question] .a-start");
  await b.wait("document.querySelector('.a-pair video')?.videoWidth > document.querySelector('.a-pair video')?.videoHeight");
  await b.wait("document.querySelector('.qv-candidate video')?.videoHeight===640");
  await wait(".qv-candidate input");
  await rpc("question.reject", { id: mixed.id, reason: "No trailer this week" });
  await wait(".qv-candidate .qv-opt:disabled");
  await b.wait("!document.querySelector('.qv-candidate input,.qv-hint,.answer,.qv-candidate .qv-opt:enabled')");
  await wait(".qv-candidate video");
  await wait(".qv-slide img");
  console.log("Shared and candidate clip indices and read-only rejected previews passed");
} catch (e) {
  console.error(b.console.slice(-5), await b.eval("document.body.innerText.slice(-1600)"));
  throw e;
} finally {
  await b.close();
}
