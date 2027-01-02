// "Merge when checks complete" (docs/UI.md "PRs to merge"), in the card's tab and the Needs you rail.
// Run against a fresh isolated dev mock with a separate Chromium profile:
//   deno run --allow-net=127.0.0.1 --allow-run=chromium --allow-write=<shots> \
//     dev/e2e_pr_auto_merge.ts <url> <profile dir> <cdp port> [shots dir]
import { launch } from "./cdp.ts";
const [url, profile, port, shots] = Deno.args;
const origin = new URL(url);
if (
  origin.hostname !== "127.0.0.1" || !profile || !Number(port) ||
  (await (await fetch(new URL("/api/health", url))).json()).version !== "mock"
) throw Error("Expected a local mock, profile directory and CDP port");
const b = await launch(Number(port), profile);
const M = "globalThis.__muster";
const has = (sel: string) => `document.querySelector(${JSON.stringify(sel)}) != null`;
const wait = (sel: string) => b.wait(has(sel));
const gone = (sel: string) => b.wait(`!(${has(sel)})`);
const rpc = <T = any>(method: string, params: unknown = {}) =>
  b.eval<T>(`${M}.rpc.call(${JSON.stringify(method)}, ${JSON.stringify(params)})`);
const expect = (ok: unknown, what: string) => {
  if (!ok) throw new Error(what);
};
const text = (sel: string) => b.eval<string>(`document.querySelector(${JSON.stringify(sel)})?.textContent ?? ""`);
const count = (n: number) =>
  b.wait(`document.querySelector('.a-head h3 em')?.textContent === '${n}'`).catch(async () => {
    throw new Error(`Needs you should count ${n}, not ${await text(".a-head h3 em")}`);
  });
const toast = (words: string) =>
  b.wait(`[...document.querySelectorAll('.toast')].some(t => t.textContent.includes(${JSON.stringify(words)}))`).catch(async () => {
    throw new Error(`No toast says ${JSON.stringify(words)}: ${await b.eval("[...document.querySelectorAll('.toast')].map(t => t.textContent).join(' | ')")}`);
  });
const dismiss = () => b.eval("document.querySelectorAll('.toast-x').forEach(e => e.click())");
/** Clicks are ignored for 0.6 s after the card changes. */
const settle = () => b.sleep(750);
const MERGE = ".a-dock .pm-merge", CANCEL = ".a-dock .pm-disarm", ROW = ".a-merging .a-card";
const same = (a: Awaited<ReturnType<typeof b.rect>>, c: typeof a, what: string) => {
  expect(a && c && (["x", "y", "w", "h"] as const).every((k) => Math.abs(a[k] - c[k]) < 0.6), `${what}: ${JSON.stringify(a)} became ${JSON.stringify(c)}`);
};
const clipped = (root: string) =>
  b.eval<string>(`(() => { const r = document.querySelector('${root}');
    return [r, ...r.querySelectorAll('button')].filter(e => e.checkVisibility({ visibilityProperty: true }) &&
      (e.scrollWidth > e.clientWidth + 1 || e.getBoundingClientRect().right > r.getBoundingClientRect().right + 1))
      .map(e => e.className + ': ' + e.textContent).join(' | '); })()`);
const shot = async (name: string) => { if (shots) await b.shot(`${shots}/${name}.png`); };
/** Click the button that sets it, and check that Cancel takes exactly its place. */
const arm = async (what: string) => {
  await settle();
  const before = await b.rect(MERGE);
  await b.click(MERGE);
  await wait(CANCEL);
  same(before, await b.rect(CANCEL), `${what}: Cancel auto-merge is not where the button was`);
};
try {
  await b.size(1440, 900);
  await b.goto(url);
  await b.wait(`${M}?.windowId.value != null`);
  const w = await rpc("workspace.add", { path: "/tmp", name: "docs" });
  await rpc("channel.create", { workspace_id: w.id, window_id: await b.eval(`${M}.windowId.value`), name: "Install steps", agent: "codex", prompt: "Fix the install steps." });
  const { prs } = await rpc("mock.pr_seed");
  const card = prs.find((p: any) => p.number === 77);
  await wait(".a-card[data-kind=pr]");
  const total = Number(await text(".a-head h3 em"));
  const counted = () => b.eval<string>("document.title");
  expect((await counted()).startsWith(`(${total})`), "The window's title counts the same cards");
  await dismiss();
  await b.eval("[...document.querySelectorAll('.a-card')].find(c => c.textContent.includes('Fix the install steps for Linux')).querySelector('.a-start').click()");
  await wait(MERGE);

  // The button, and what it says.
  expect((await text(MERGE)) === "Merge when checks complete" && !await b.eval(`document.querySelector('${MERGE}').disabled`),
    "A card with a check running offers Merge when checks complete");
  expect((await text(".a-dock .pm-when")).includes("merges commit c02e9a4 into main once every check passes"), "The dock says what will be merged");
  await settle();
  await b.eval(`document.querySelector('${MERGE}').focus()`);
  await b.key("Enter");
  await b.key("Space");
  expect((await text(".a-dock .pb-fine")).includes("Ctrl+Enter") && await b.eval(has(MERGE)), "Enter and Space are ignored, with a hint");
  await b.wait(has(".a-dock .pm-when"), 5000);
  const quick = await b.eval<number[]>("[...document.querySelectorAll('.a-dock .pm-quick button')].map(e => e.getBoundingClientRect()).flatMap((r, i, all) => i ? [r.left - all[i - 1].right] : [])");
  expect(quick.length === 2 && quick.every((gap) => gap < 12), "Discuss, Snooze and Reject stay together: " + quick);
  await shot("1-running");

  // Set: Cancel in the same place, one card less to do, and a row of its own at the end of the rail.
  await arm("Wide");
  await count(total - 1);
  await b.wait(`document.title.startsWith('(${total - 1})')`);
  expect((await text(".a-dock .pm-armed")) === "Will merge when checks complete c02e9a4 into main", "The dock says what is set: " + await text(".a-dock .pm-armed"));
  expect(await b.eval("[...document.querySelectorAll('.a-dock .pm-ask-btn, .a-dock .pm-quick button')].every(e => getComputedStyle(e).visibility === 'hidden')"),
    "Ask for changes, Snooze, Discuss and Reject are out of reach while it is set");
  const row = await text(ROW);
  expect(["Fix the install steps for Linux", "1 of 2 checks passed · 1 running", "Cancel", "Open"].every((t) => row.includes(t)), "The rail's row: " + row);
  expect(!await clipped(ROW) && await b.eval(`[...document.querySelectorAll('${ROW} p, ${ROW} h4')].every(e => e.scrollWidth <= e.clientWidth && e.scrollHeight <= e.clientHeight + 1)`),
    "The rail's row clips its words: " + await clipped(ROW));
  expect(await b.eval("document.querySelector('.rail-scroll').lastElementChild.matches('.a-merging')"), "Its section is the last of the rail");
  await shot("2-armed");
  // The rail's filters hold for it too.
  const type = (k: number) => b.click(`.a-types button:nth-child(${k})`);
  await type(3);
  await gone(ROW);
  await type(2);
  await wait(ROW);
  await type(1);
  await b.click(".snz");
  await gone(ROW);
  await b.click(".snz");
  await wait(ROW);
  const project = (name: string) => b.eval(`(() => { const s = document.querySelector('.a-view select'); s.value = ${JSON.stringify(name)}; s.dispatchEvent(new Event('change', { bubbles: true })); })()`);
  await project("site-kit");
  await gone(ROW);
  await project("");
  await wait(ROW);
  // Check again stays in reach, and a failed read keeps it set.
  await rpc("mock.pr_checks", { id: card.id, error: "error connecting to api.github.com" });
  await b.wait(`document.querySelector('${ROW}').textContent.includes("Couldn't read GitHub, trying again")`);
  await rpc("mock.pr_checks", { id: card.id, checks: [3, 2, 0, 1] });
  await b.wait(`document.querySelector('${ROW}').textContent.includes('2 of 3 checks passed · 1 running')`);
  await b.eval("[...document.querySelectorAll('.a-dock .pb-dock-h button')].find(x => x.textContent === 'Check again').click()");
  await settle();
  await wait(CANCEL);
  console.log("Passed: set, counted out, listed in the rail with its checks and filters.");

  // Cancel: everything as before. A double click sets it once, and Esc cancels it too.
  const cancel = await b.rect(CANCEL);
  await b.click(CANCEL);
  await wait(MERGE);
  same(cancel, await b.rect(MERGE), "The button is not back where Cancel was");
  await count(total);
  await gone(ROW);
  await settle();
  await b.click(MERGE, { count: 2 });
  await wait(CANCEL);
  await settle();
  expect(await b.eval(has(CANCEL)), "The second click of a double click must not cancel it");
  await b.click(".a-dock .pb-ticks");
  await b.eval(`document.querySelector('${CANCEL}').focus()`);
  await b.key("Escape");
  await wait(MERGE);
  await settle();
  await b.eval(`document.querySelector('${MERGE}').focus()`);
  await b.key("Ctrl+Enter");
  await wait(CANCEL);
  await b.eval(`document.querySelector('${ROW}').scrollIntoView()`);
  await b.click(`${ROW} .a-cancel`);
  await wait(MERGE);
  await count(total);
  console.log("Passed: Cancel, the rail's Cancel, Esc, Ctrl+Enter and a double click.");

  // A narrow dock: the same place, every word in full.
  await b.size(940, 800);
  await b.wait("document.querySelector('.a-dock').clientWidth < 410");
  expect(!await clipped(".a-dock"), "Narrow dock clips: " + await clipped(".a-dock"));
  await shot("3-narrow-running");
  await arm("Narrow");
  expect(!await clipped(".a-dock"), "Narrow dock clips while set: " + await clipped(".a-dock"));
  await shot("4-narrow-armed");
  await b.size(1440, 900);

  // A window opened again shows it still set: Muster has it, not the window.
  await b.goto(url);
  await wait(CANCEL);
  await wait(ROW);
  await count(total - 1);

  // A check fails: it stops, the card is back in the list with the reason, and a toast says so.
  await dismiss();
  await rpc("mock.pr_checks", { id: card.id, checks: [3, 2, 1, 0] });
  await toast("Auto-merge stopped on northwind/docs #77: 1 of 3 checks failed");
  await count(total);
  await gone(ROW);
  await b.wait("document.querySelector('.a-dock .pm-stopped')?.textContent.startsWith('Auto-merge stopped: 1 of 3 checks failed.')");
  await shot("5-stopped");
  await b.eval("[...document.querySelectorAll('.pane .tab')].forEach(t => t.querySelector('.tab-close') && t.matches('.active') && t.querySelector('.tab-close').click())");
  await gone(".a-dock");
  await b.click(".toast-action");
  await wait(".pm-stopped");
  console.log("Passed: a narrow dock, a reload, and a failed check with its notice, toast and Show.");

  // Running again: set again, then new commits stop it; posted anew and set, its checks pass.
  await rpc("mock.pr_checks", { id: card.id, checks: [3, 2, 0, 1] });
  await wait(MERGE);
  await arm("Again");
  await gone(".pm-stopped");
  await dismiss();
  await rpc("mock.pr_checks", { id: card.id, head: "e51a9b2" });
  await toast("Auto-merge stopped on northwind/docs #77: it has new commits since it was posted");
  await rpc("mock.pr_post", { again: card.id });
  await rpc("pr.refresh", { id: card.id, force: true });
  await rpc("mock.pr_checks", { id: card.id, checks: [2, 1, 0, 1] });
  await b.wait(`document.querySelector('${MERGE}')?.textContent === 'Merge when checks complete' && !document.querySelector('.pm-stopped')`);
  await arm("Posted again");
  await count(total - 1);
  await dismiss();
  // Its checks pass: Muster looks once more before it merges, and a job GitHub lists only now
  // starts that over. Cancel stays where it is, also in a narrow dock.
  const rowSays = (words: string) => b.wait(`document.querySelector('${ROW}')?.textContent.includes(${JSON.stringify(words)})`);
  for (const width of [940, 1440]) {
    await b.size(width, width === 940 ? 800 : 900);
    await settle();
    const still = await b.rect(CANCEL);
    await rpc("mock.pr_checks", { id: card.id, checks: [2, 2, 0, 0] });
    await rowSays("2 of 2 checks passed · looking once more");
    await b.wait("document.querySelector('.a-dock .pm-when').textContent.includes('Every check has passed. Muster looks again in 30 seconds, then merges')");
    same(still, await b.rect(CANCEL), `${width} wide: Cancel moved when the checks passed`);
    expect(!await clipped(".a-dock") && !await clipped(ROW), `${width} wide, checks passed, clips: ${await clipped(".a-dock")} ${await clipped(ROW)}`);
    await shot(`6-looking-again-${width}`);
    // A check GitHub stops listing has not passed, whatever the count says.
    await rpc("mock.pr_checks", { id: card.id, checks: [2, 2, 0, 0], missing: "CI / integration" });
    await rowSays("A check is missing · looking once more");
    await b.wait("document.querySelector('.a-dock .pm-when').textContent.includes('GitHub no longer lists the check CI / integration. Muster looks again in 30 seconds, and stops if it is still missing.')");
    same(still, await b.rect(CANCEL), `${width} wide: Cancel moved when a check went missing`);
    expect(!await clipped(".a-dock") && !await clipped(ROW), `${width} wide, a check missing, clips: ${await clipped(".a-dock")} ${await clipped(ROW)}`);
    await rpc("mock.pr_checks", { id: card.id, checks: [3, 2, 0, 1] });
    await rowSays("2 of 3 checks passed · 1 running");
  }
  // Check again from a window that isn't connected is refused, not kept for the next connection.
  await rpc("mock.pr_checks", { id: card.id, checks: [3, 3, 0, 0] });
  await rowSays("3 of 3 checks passed · looking once more");
  await dismiss();
  const again = "[...document.querySelectorAll('.a-dock .pb-dock-h button')].find(x => x.textContent === 'Check again').click()";
  expect(await b.eval(`(async () => { const r = ${M}.rpc; r.ws.close(); while (r.isOpen) await new Promise((ok) => setTimeout(ok, 5)); ${again};
    await new Promise((ok) => setTimeout(ok, 20)); return !r.queue.some((q) => q.frame.includes('pr.refresh') && q.frame.includes('again')); })()`),
    "A click on Check again waits for the next connection");
  await toast("Couldn't read northwind/docs #77: Muster's window isn't connected right now");
  await b.wait(`${M}.rpc.isOpen`);
  await settle();
  expect(await b.eval(has(CANCEL)), "It merged on a click from before the connection came back");
  // Opening the card reads GitHub at once too, but is no Check again: it still waits.
  await b.eval(`document.querySelector('${ROW}').scrollIntoView()`);
  await b.click(`${ROW} .a-start:not(.a-cancel)`);
  await settle();
  expect(await b.eval(has(CANCEL)), "Opening the card must not merge it before the second look");
  await b.eval(again);
  await toast("Merged northwind/docs #77 after checks passed");
  await b.wait("document.querySelector('.a-dock')?.textContent.trim() === 'Merged after its checks passed'");
  await gone(ROW);
  await count(total - 1);
  await shot("7-merged");

  // Only a click in the window: another connection is refused, as for Merge.
  const other = prs.find((p: any) => p.number === 58);
  await rpc("mock.pr_checks", { id: other.id, checks: [2, 1, 0, 1] });
  const peer = new WebSocket(`ws://${origin.host}/ws?token=dev`);
  const refusals: string[] = [];
  try {
    await new Promise<void>((ok, fail) => { peer.onopen = () => ok(); peer.onerror = fail; });
    for (const [id, method] of ["pr.merge", "pr.merge_when_ready", "pr.cancel_merge_when_ready"].entries()) {
      refusals.push(await new Promise<string>((ok) => {
        peer.onmessage = (e) => {
          const r = JSON.parse(e.data);
          if (r.id === id + 1) ok(r.error?.message ?? "accepted");
        };
        peer.send(JSON.stringify({ id: id + 1, method, params: { id: other.id, sha: other.head_sha, base: other.github.base, post: 1 } }));
      }));
    }
  } finally {
    peer.close();
  }
  expect(refusals.every((r) => r.startsWith("only a click in Muster's window")), "Another connection: " + refusals.join(" | "));

  // Left alone, the second look that finds the same checks passed merges it.
  await dismiss();
  await b.eval(`[...document.querySelectorAll('.a-card')].find(c => c.textContent.includes(${JSON.stringify(other.github.title)})).querySelector('.a-start:last-of-type').click()`);
  await b.wait(`document.querySelector('${MERGE}')?.textContent === 'Merge when checks complete'`);
  // An answer lost on the way: unknown, until the next connection shows what Muster did. Each click
  // twice: carried out, and never got there.
  await b.eval("globalThis.sawLost = []; new MutationObserver(() => { const t = document.querySelector('.a-dock .pm-lost')?.textContent; if (t && !sawLost.includes(t)) sawLost.push(t); }).observe(document.body, { childList: true, subtree: true })");
  const name = `${other.repo} #58`;
  for (const [button, method, unheard, before, after, left] of [
    [MERGE, "pr.merge_when_ready", true, "it may be set to merge", `${name} isn't set to merge: Muster didn't get your click`, MERGE],
    [MERGE, "pr.merge_when_ready", false, "it may be set to merge", `${name} is set: it merges when its checks complete`, CANCEL],
    [CANCEL, "pr.cancel_merge_when_ready", true, "its auto-merge may still be on", `${name} is still set to merge: Muster didn't get your Cancel`, CANCEL],
    [CANCEL, "pr.cancel_merge_when_ready", false, "its auto-merge may still be on", `Auto-merge of ${name} is cancelled`, MERGE],
  ] as [string, string, boolean, string, string, string][]) {
    await dismiss();
    await settle();
    await rpc("mock.drop_answer", { method, unheard });
    await b.eval("sawLost.length = 0");
    await b.click(button);
    await toast(`${name}: Muster's answer was lost, so ${before}`);
    await toast(after);
    await wait(left);
    const said = await b.eval<string[]>("sawLost");
    expect(said.length === 1 && said[0].startsWith("Outcome unknown: ") && said[0].includes(before) && !await b.eval(has(".a-dock .pm-lost")),
      `${method}: the card said ${JSON.stringify(said)}`);
    expect(!await b.eval("[...document.querySelectorAll('.toast')].some(t => t.textContent.includes(\"Couldn't set\"))"), `${method}: called refused`);
  }
  await dismiss();
  await arm("Another card");
  // GitHub was asked, and didn't confirm it: not stopped. Once a read finds it merged, that is said too.
  await rpc("mock.pr_unconfirmed", { id: other.id });
  await rpc("mock.pr_checks", { id: other.id, checks: [2, 2, 0, 0] });
  await rowSays("2 of 2 checks passed · looking once more");
  await rpc("mock.pr_checks", { id: other.id, checks: [2, 2, 0, 0] });
  await toast(`Muster asked GitHub to merge ${name} but couldn't confirm it. Check again shows whether it merged`);
  expect(!await b.eval("[...document.querySelectorAll('.toast')].some(t => t.textContent.includes('Auto-merge stopped'))"), "An unconfirmed merge is called stopped");
  await rpc("mock.pr_checks", { id: other.id, merged: true });
  await toast(`Merged ${name} after checks passed`);
  console.log("Passed: new commits, a new post, the second look, a late and a missing job, Check again, and no other way in.");
  console.log("Passed: answers lost on the way, and a merge GitHub didn't confirm.");
  const bad = b.console.filter((l) => /^(error|exception)/.test(l));
  expect(!bad.length, "The page logged: " + bad.join("\n"));
} catch (e) {
  await shot("failed");
  throw e;
} finally {
  await b.close();
}
