// Compare and answer a Matrix question, then inspect a picture pair on a ready PR.
// The on-demand samples also include an original-format card of each kind.
import { launch } from "./cdp.ts";

const [url, shots] = Deno.args;
if (!url || new URL(url).hostname !== "127.0.0.1") throw new Error("Pass an isolated loopback mock URL");
const b = await launch(new URL(url).port === "17864" ? 17863 : 17864, await Deno.makeTempDir({ prefix: "card-matrix-" }));
const M = "globalThis.__muster";
const table = ".qv-card .mx-table";
const active = (letter: string) => `document.querySelector('${table} th.mx-chosen[data-column="${letter}"]')`;
const columns = `document.querySelectorAll('${table} th[scope="col"]').length`;
const assert = (v: unknown, msg: string) => { if (!v) throw new Error(msg); };
const rect = (sel: string) => `document.querySelector('${sel}').getBoundingClientRect()`;
try {
  await b.size(1680, 1000);
  await b.goto(url);
  await b.wait(`${M}?.windowId.value != null`);
  assert((await b.eval<any>(`${M}.rpc.call("hello", {})`)).version.includes("mock"), "Expected the mock daemon");
  await b.eval(`(() => { const el = document.querySelector('.empty-window input');
    el.value = '/tmp'; el.dispatchEvent(new Event('input', {bubbles:true})); })()`);
  await b.click(".empty-window .launch-btn:nth-child(3)");
  await b.wait(`${M}.windowSessions.value.length > 0`);
  const seeded = await b.eval<any>(`${M}.rpc.call("mock.matrix_seed", {})`);
  await b.eval(`${M}.rpc.call("mock.question_hold", {ms:60000})`);
  // Reopen on the seeded cards so new-card toasts cannot cover the narrow dock.
  await b.goto("about:blank");
  await b.goto(url);
  await b.wait("document.querySelector('.questions-tab')");
  await b.key("Alt+g");
  await b.click(".questions-tab");
  await b.wait(`${columns} === 4`);
  await b.eval("document.querySelector('.qv-card .qv-details > summary').click()");
  await b.eval("document.querySelector('.qv-card .cw-original > summary').click()");
  await b.wait("document.querySelector('.cw-original[open]')?.textContent.includes('Which Friday mix')");
  assert(await b.eval("document.querySelector('.cw-original > summary').textContent === \"Asker's own words\""), "Original words fold");
  await b.eval("document.querySelector('.qv-card .qv-details > summary').click()");
  console.log("✓ the rewritten question keeps the asker's words in Details");
  assert(await b.eval(`document.querySelector('${table} .mx-hole')?.textContent === 'not on the card'`), "Show the missing fact");
  await b.click(".mx-dock .qv-opt:nth-child(2)");
  await b.wait(active("b"));
  await b.click(".mx-dock .primary");
  await b.wait("document.querySelector('.qv-card .qv-q')?.textContent.includes('reminder')");
  const saved = () => b.eval(`${M}.rpc.call("question.get", {id:${seeded.questions[0].id}})`);
  assert((await saved()).answer?.picked[0] === "b", "Send b from the desktop dock");
  await b.eval("Array.from(document.querySelectorAll('.toast button')).find(el => el.textContent.trim() === 'Undo').click()");
  await b.wait(active("b"));
  console.log("✓ desktop shows four columns and the hole, tints b, sends b and restores the choice on Undo");

  await b.size(390, 844);
  // The narrow Questions tab opens its list first.
  await b.wait("document.querySelector('.questions-view.narrow')");
  await b.click(".qv-list .qv-row.sel");
  await b.wait(`${columns} === 2 && ${active("b")}`);
  await b.click(".mx-dock .qv-opt:nth-child(3)");
  await b.wait(active("c"));
  await b.click(".mx-dock .qv-opt:nth-child(2)");
  await b.wait(active("b"));
  await b.click(".mx-dock .primary");
  await b.wait("document.querySelector('.qv-card .qv-q')?.textContent.includes('reminder')");
  const answered = await saved();
  assert(answered.answer?.picked[0] === "b", "Send delivers the chosen letter");
  console.log("✓ at 390 px the dock switches one option beside Today and Send delivers b");
  assert(await b.eval("!document.querySelector('.qv-card .mx-table') && !!document.querySelector('.qv-card .qv-opts')"), "Original question layout");
  console.log("✓ the older question keeps its option list");

  // The sent toast can cover the card's Undo and the next card's dock at this width.
  const dismissToasts = () => b.eval("document.querySelectorAll('.toast .toast-x').forEach(button => button.click())");
  await dismissToasts();
  await b.click(".qv-back");
  await b.click(".qv-bar .qv-chip:nth-of-type(2)");
  await b.click(".qv-list .qv-row.sel");
  await b.wait(active("b"));
  const clickInCard = async (selector: string) => {
    await b.eval(`document.querySelector('${selector}').scrollIntoView({block:'center'})`);
    await b.click(selector);
  };
  await clickInCard(".mx-switch button:nth-child(3)");
  await b.wait(`document.querySelector('${table} th[data-column="c"]') && !${active("c")}`);
  assert((await saved()).answer?.picked.join() === "b", "Show c keeps the submitted answer b");
  await clickInCard(".qv-card .qv-acts > button");
  await b.wait(`${active("b")} && document.querySelector('.mx-dock .qv-opt:nth-child(2)[aria-pressed="true"]')`);
  console.log("✓ Show c on an answered card leaves b submitted and Undo restores the b column and draft");

  await dismissToasts();
  await b.click(".qv-back");
  const many = seeded.questions[2];
  await b.eval(`Array.from(document.querySelectorAll('.qv-row')).find(row =>
    row.querySelector('.qv-qn').textContent === ${JSON.stringify(many.number)}).click()`);
  await b.wait(`document.querySelectorAll('.mx-dock [role="checkbox"]').length === 6 && ${columns} === 2 && ${active("a")}`);
  await b.click(".mx-dock .qv-opt:nth-child(2)");
  await b.wait(active("b"));
  await b.click(".mx-dock .qv-opt:nth-child(3)");
  await b.wait(active("c"));
  await b.click(".mx-dock .qv-opt:nth-child(3)");
  await b.wait(active("b"));
  await b.click(".mx-dock .qv-opt:nth-child(2)");
  await b.wait(active("a"));
  await b.click(".mx-dock .primary");
  await b.wait("!document.querySelector('.mx-dock [role=checkbox]')");
  const multiAnswer = await b.eval(`${M}.rpc.call("question.get", {id:${many.id}})`);
  assert(multiAnswer.answer?.picked.join() === "a", "Unticking b sends only a");
  console.log("✓ at 390 px the six-option card shows b when ticked, returns to a when b is unticked and sends only a");

  await b.size(1400, 1000);
  await b.click(".prs-tab");
  await b.click(`#prs-pill-${seeded.prs[0].id}`);
  await b.wait("document.querySelectorAll('.pb-stage .mx-crop img').length === 2");
  await b.wait("document.querySelector('.pb-stage .cw-line')?.textContent.includes('Not rewritten: card-writer')");
  console.log("✓ the fallback PR shows why its words were kept");
  const channel = await b.eval(`${M}.activeChannelId.value`);
  const widths = () => b.eval<number[]>("Array.from(document.querySelectorAll('.pb-stage .mx-crop img'), img => img.width)");
  const before = await widths();
  await b.eval("document.querySelector('.mx-enlarge').scrollIntoView({block:'center'})");
  await b.click(".pb-stage .mx-enlarge");
  await b.wait("document.querySelector('.mx-enlarge').getAttribute('aria-expanded') === 'true'");
  assert((await widths()).every((w, i) => w > before[i]), "Both images enlarge");
  await b.eval("document.querySelector('.mx-crop.large').scrollBy(64, 0)");
  await b.wait(`(() => { const [a, b] = document.querySelectorAll('.mx-crop.large');
    return a.scrollLeft > 0 && a.scrollLeft === b.scrollLeft; })()`);
  assert(await b.eval(`${M}.activeChannelId.value`) === channel, "Stay in this channel");
  await b.wait(`document.querySelector('.pm-merge:not(:disabled)') && ${rect(".pm-merge")}.bottom <= innerHeight`);
  console.log("✓ both pictures enlarge inside the PR card and Merge stays reachable");
  await b.click(`#prs-pill-${seeded.prs[1].id}`);
  await b.wait("document.querySelector('.pm-pairs .pm-shot') && !document.querySelector('.pb-stage .mx-table')");
  console.log("✓ the older PR keeps its picture pairs");
  assert(!b.console.some((line) => /^(error|exception)/i.test(line)), b.console.join("\n"));
} catch (err) {
  if (shots) await b.shot(`${shots}/matrix-failed.png`).catch(() => {});
  throw err;
} finally {
  await b.close();
}
