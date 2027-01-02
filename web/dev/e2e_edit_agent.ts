// Edit agent's "Can start itself fresh" in the real dialog (docs/PROTOCOL.md "Self handoff"): a grant
// the human takes back elsewhere while the dialog is open stays taken back after Save, and a
// backend that doesn't list `self_handoff_kinds` gets the switch for Claude agents only.
// Run only against a fresh isolated mock (after `deno task build`):
//   deno run --config web/deno.json --allow-net=127.0.0.1 --allow-run=chromium \
//     --allow-write=/tmp --allow-read=/tmp web/dev/e2e_edit_agent.ts http://127.0.0.1:<port>/#token=dev
// /tmp (Deno's temp dir) holds the browser profile.
import { launch } from "./cdp.ts";
const url = Deno.args[0];
if (!url || new URL(url).hostname !== "127.0.0.1") throw new Error("Pass an isolated loopback mock URL");
const health = await (await fetch(new URL("/api/health", url))).json();
if (health.version !== "mock") throw new Error("Only the isolated mock daemon is allowed");
const profile = await Deno.makeTempDir({ prefix: "muster-edit-agent-" });
const b = await launch(9378, profile);
await b.size(1400, 900);
await b.goto(url);
await b.wait(`!!globalThis.__muster?.rpc && !!document.querySelector('.app')`, 15000);
const M = "globalThis.__muster";
const DIALOG = `document.querySelector('.modal[role="dialog"]:not(.switcher)')`;
const SWITCH = `[...${DIALOG}.querySelectorAll('input[type=checkbox]')].find((e) => e.closest('label, .field')?.textContent.includes('Can start itself fresh'))`;
const rpc = (method: string, params: unknown) => b.eval(`${M}.rpc.call(${JSON.stringify(method)}, ${JSON.stringify(params)})`);
const record = (name: string) => b.eval(`${M}.rpc.call('agent.list', {}).then((l) => l.find((x) => x.name === ${JSON.stringify(name)}))`);

let failed = 0;
function check(ok: boolean, what: string) {
  console.log(`${ok ? "ok  " : "FAIL"} ${what}`);
  if (!ok) failed++;
}

async function open(name: string) {
  const row = `.channel-row[data-agent="${name}"] .channel-select`;
  await b.wait(`!!document.querySelector('${row}')`, 5000);
  await b.click(row, { button: "right" });
  const item = `[...document.querySelectorAll('[role="menuitem"]')].find((e) => e.querySelector('.menu-label')?.textContent.trim() === 'Edit…')`;
  await b.wait(`!!${item}`);
  await b.eval(`${item}.click()`);
  await b.wait(`!!${DIALOG}`);
  await b.eval(`${DIALOG}.querySelectorAll('.dlg-more[aria-expanded="false"]').forEach((m) => m.click())`);
  await b.sleep(250);
}
async function save(persona: string) {
  await b.eval(`(() => { const e = ${DIALOG}.querySelector('textarea');
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set.call(e, ${JSON.stringify(persona)});
    e.dispatchEvent(new Event('input', { bubbles: true })); })()`);
  await b.sleep(100);
  await b.eval(`${DIALOG}.querySelector('.btn-primary').click()`);
  await b.wait(`!${DIALOG}`, 5000);
}

await rpc("agent.create", { name: "demo-agy", kind: "antigravity" });
await rpc("agent.create", { name: "demo-claude", kind: "claude" });
await rpc("agent.update", { name: "demo-agy", self_handoff: true });
await b.wait(`${M}.agents.value.find((a) => a.name === 'demo-agy')?.self_handoff === true`, 5000);

await open("demo-agy");
check(await b.eval(`${SWITCH}?.checked === true`), "opened with the grant on");
await rpc("agent.update", { name: "demo-agy", self_handoff: false });
await b.wait(`${M}.agents.value.find((a) => a.name === 'demo-agy')?.self_handoff === false`, 5000);
await save("Reviews diffs.");
const after = await record("demo-agy");
check(after.persona === "Reviews diffs." && after.self_handoff === false, `saving the persona leaves the grant taken back: ${after.self_handoff}`);

// A change made in the dialog is still sent.
await open("demo-agy");
await b.eval(`${SWITCH}.click()`);
await save("Reviews diffs twice.");
check((await record("demo-agy")).self_handoff === true, "turned on in the dialog, it is granted");

// An older backend: `self_handoff` on every record, no list of kinds.
await b.eval(`${M}.agents.value = ${M}.agents.value.map(({ self_handoff_kinds: _, ...a }) => a)`);
await open("demo-agy");
check(await b.eval(`!${SWITCH}`), "an older backend's Antigravity agent has no switch");
await b.key("Escape");
await b.wait(`!${DIALOG}`, 5000);
await open("demo-claude");
check(await b.eval(`!!${SWITCH}`), "its Claude agent has one");

await b.close();
await Deno.remove(profile, { recursive: true }).catch(() => {});
console.log(failed ? `edit agent: ${failed} failed` : "edit agent: all pass");
if (failed) Deno.exit(1);
