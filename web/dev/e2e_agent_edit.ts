// Edit agent against the mock: what the switch panel says is cleared, a stale dialog that must not turn
// a setting back on, and a backend from before the setting worked for Antigravity.
// Run only against a fresh isolated mock:
//   deno run --config web/deno.json --allow-net=127.0.0.1 --allow-run=chromium --allow-read=/tmp \
//     --allow-write=/tmp web/dev/e2e_agent_edit.ts http://127.0.0.1:<port>/#token=dev
// /tmp (Deno's temp dir) holds the browser profile.
import { launch } from "./cdp.ts";
const url = Deno.args[0];
if (!url || new URL(url).hostname !== "127.0.0.1") throw new Error("Pass an isolated loopback mock URL");
const health = await (await fetch(new URL("/api/health", url))).json();
if (health.version !== "mock") throw new Error("Only the isolated mock daemon is allowed");
const b = await launch(9386, await Deno.makeTempDir({ prefix: "muster-agent-edit-" }));
let failed = 0;
function check(ok: boolean, what: string) {
  console.log(`${ok ? "ok  " : "FAIL"} ${what}`);
  if (!ok) failed++;
}
const M = "globalThis.__muster";
const TOGGLE = `document.querySelector('[data-field="tools-up-front"]')`;
const update = (p: Record<string, unknown>) => b.eval(`${M}.rpc.call("agent.update", ${JSON.stringify(p)})`);
const upFront = (name: string) => b.eval(`${M}.agents.value.find((a) => a.name === ${JSON.stringify(name)}).tools_up_front`);

async function edit(name: string) {
  const row = `[...document.querySelectorAll(".agent-row .channel-select")].find((e) => e.textContent.includes(${JSON.stringify(name)}))`;
  await b.wait(`!!${row}`, 5000);
  await b.eval(`(() => { const e = ${row}, r = e.getBoundingClientRect();
    e.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: r.left + 20, clientY: r.top + 5 })); })()`);
  const item = `[...document.querySelectorAll('[role="menuitem"]')].find((e) => e.querySelector(".menu-label")?.textContent.trim() === "Edit…")`;
  await b.wait(`!!${item}`);
  await b.eval(`${item}.click()`);
  await b.wait(`!!document.querySelector(".kind-row")`);
}
const more = () => b.eval(`document.querySelector(".dlg-more").click()`);
async function close() {
  for (let i = 0; i < 3 && await b.eval(`!!document.querySelector(".modal")`); i++) {
    await b.key("Escape");
    await b.sleep(150);
  }
}
async function clears(to: string): Promise<string> {
  await b.eval(`document.querySelector('.kind-row [data-kind="${to}"]').click()`);
  await b.wait(`!!document.querySelector(".kind-panel .move-explain")`);
  const text: string = await b.eval(`document.querySelector(".kind-panel .move-explain").textContent`);
  return text.match(/[^.]* (?:is|are) cleared\./)?.[0].trim() ?? "";
}

try {
  await b.size(1400, 900);
  await b.goto(url);
  await b.wait(`!!${M}?.rpc && !!document.querySelector(".app")`, 15000);

  const claude: string = await b.eval(`${M}.agents.value.find((a) => a.kind === "claude").name`);
  await edit(claude);
  check(await clears("antigravity") === "The Claude profile is cleared.", "Claude to Antigravity keeps self handoff and tools up front");
  check(await clears("codex") === "The Claude profile, self handoff and tools up front are cleared.", "Claude to Codex clears them");
  await close();
  await edit("demo-gemini");
  check(await clears("claude") === "", "Antigravity to Claude clears nothing");
  check(await clears("codex") === "Self handoff and tools up front are cleared.", "Antigravity to Codex clears self handoff and tools up front");
  await close();

  // Open with the setting on, turn it off elsewhere, then save another field.
  for (const name of [claude, "demo-gemini"]) {
    await update({ name, tools_up_front: true });
    await b.wait(`${M}.agents.value.find((a) => a.name === "${name}").tools_up_front === true`);
    await edit(name);
    await more();
    await b.wait(`${TOGGLE}?.checked === true`);
    await update({ name, tools_up_front: false });
    await b.wait(`${M}.agents.value.find((a) => a.name === "${name}").tools_up_front === false`);
    await b.eval(`[...document.querySelectorAll(".dlg-more-section .toggle")].find((e) => e.textContent.includes("Autostart")).querySelector("input").click()`);
    await b.eval(`document.querySelector(".modal button[type=submit]").click()`);
    await b.wait(`!document.querySelector(".modal")`);
    check(await upFront(name) === false, `${name}: saving autostart from a stale dialog leaves tools up front off`);
    // A change made in the dialog is still saved.
    await edit(name);
    await more();
    await b.eval(`${TOGGLE}.click()`);
    await b.eval(`document.querySelector(".modal button[type=submit]").click()`);
    await b.wait(`!document.querySelector(".modal")`);
    check(await upFront(name) === true, `${name}: turned on in the dialog`);
  }

  // A backend that only says tools_up_front: false for an Antigravity agent would refuse the switch.
  await b.eval(`${M}.agents.value = ${M}.agents.value.map(({ tools_up_front_kinds: _, ...a }) => ({ ...a, tools_up_front: false }))`);
  for (const [name, shown] of [["demo-gemini", false], [claude, true]] as const) {
    await edit(name);
    await more();
    await b.sleep(200);
    check(await b.eval(`!!${TOGGLE}`) === shown, `earlier backend: ${name} ${shown ? "has" : "doesn't have"} the setting`);
    await close();
  }
} finally {
  await b.close();
}
if (failed) Deno.exit(1);
console.log("agent edit: all checks passed");
