// One person, two browsers (docs/UI.md "Windows"): the desktop's and a laptop's, each with
// its own storage, as over an SSH tunnel. Taking a window over and back, the channel folders and the
// viewer's preferences, with real clicks and keys in headless Chromium. Run only against a fresh
// isolated mock:
//   deno run --config web/deno.json --allow-net=127.0.0.1 --allow-run=chromium \
//     --allow-read=<shots> --allow-write=<shots>,/tmp web/dev/e2e_remote_parity.ts http://127.0.0.1:<port>/#token=dev <shots>
// /tmp (Deno's temp dir) holds the browser profiles. Its pictures show that a step happened; the
// desktop window's look is checked in WebKitGTK (web/dev/webkit_shots/remote_parity.json).
import { type Browser, launch } from "./cdp.ts";

const [url, shots] = Deno.args;
if (!url || new URL(url).hostname !== "127.0.0.1") throw new Error("Pass an isolated loopback mock URL");
const health = await (await fetch(new URL("/api/health", url))).json();
if (health.version !== "mock") throw new Error("Only the isolated mock daemon is allowed");
const M = "globalThis.__muster";
const js = JSON.stringify;
const desk = await launch(9391, await Deno.makeTempDir({ prefix: "muster-parity-desk-" }));
const laptop = await launch(9392, await Deno.makeTempDir({ prefix: "muster-parity-laptop-" }));
let step = 0;
const ok = (m: string) => console.log(`✓ ${++step}. ${m}`);
const check = (c: unknown, m: string) => {
  if (!c) throw new Error("check failed: " + m);
};
const call = (b: Browser, m: string, p: unknown = {}): Promise<any> => b.eval(`${M}.rpc.call(${js(m)}, ${js(p)})`);
const hello = () => call(desk, "hello");
const shot = async (b: Browser, name: string) => {
  if (shots) await b.shot(`${shots}/${name}.png`);
};
const ready = (b: Browser) => b.wait(`!!${M}?.rpc && ${M}.windowId.value != null`, 15000);
const shows = (b: Browser): Promise<number | null> => b.eval(`${M}.windowId.value`);
const title = (b: Browser) => b.eval(`document.querySelector('#displaced-title')?.textContent ?? ''`);
const standby = (b: Browser, text: string) =>
  b.wait(`document.querySelector('#displaced-title')?.textContent === ${js(text)} && document.title === ${js(text)}`, 5000);
const button = (b: Browser, label: string) =>
  b.eval(`(() => { const e = [...document.querySelectorAll('button')].find((x) => x.textContent.trim() === ${js(label)});
    if (!e || e.disabled) throw Error('no button: ' + ${js(label)}); e.click(); })()`);
const menu = (b: Browser): Promise<string[]> =>
  b.eval(`[...document.querySelectorAll('.menu .menu-item')].map((e) => [e.querySelector('.menu-icon')?.textContent,
    e.querySelector('.menu-label')?.textContent, e.querySelector('.menu-hint')?.textContent].filter(Boolean).join(' | '))`);
const pick = (b: Browser, label: string) =>
  b.eval(`(() => { const e = [...document.querySelectorAll('.menu .menu-item')]
    .find((x) => x.querySelector('.menu-label')?.textContent === ${js(label)});
    if (!e) throw Error('no menu item: ' + ${js(label)}); e.click(); })()`);
const folders = (b: Browser): Promise<string[]> =>
  b.eval(`[...document.querySelectorAll('.folder-head[data-folder] .channel-name')].map((e) => e.textContent)`);
const foldersAre = (b: Browser, want: string[]) =>
  b.wait(`JSON.stringify([...document.querySelectorAll('.folder-head[data-folder] .channel-name')].map((e) => e.textContent)) === ${js(js(want))}`, 4000);
const prefs = (b: Browser) => b.eval(`${M}.prefs.value`);
/** What the page asks the daemon from now on, and the windows whose layout it saves. */
const record = (b: Browser) =>
  b.eval(`(() => { const rpc = ${M}.rpc, call = rpc.call.bind(rpc); globalThis.asked = []; globalThis.layoutsOf = [];
    rpc.call = (m, p) => { asked.push(m); if (m === 'window.set_layout') layoutsOf.push(p.id); return call(m, p); }; })()`);
const asked = (b: Browser): Promise<string[]> => b.eval(`globalThis.asked`);
/** The page's connection drops, and stays down until `online`. */
const offline = async (b: Browser) => {
  await b.eval(`(() => { const real = WebSocket; globalThis.back = () => { globalThis.WebSocket = real; dispatchEvent(new Event('online')); };
    globalThis.WebSocket = class { constructor() { throw Error('offline'); } }; ${M}.rpc.ws.close(); })()`);
  await b.wait(`!${M}.rpc.isOpen`);
};
const online = async (b: Browser) => {
  await b.eval(`back()`);
  await b.wait(`${M}.rpc.isOpen && ${M}.windowId.value !== null`, 8000);
};
const select = async (b: Browser, channel: number) => {
  await b.click(`.channel-row[data-channel-id="${channel}"] .channel-select`);
  await b.wait(`${M}.activeChannelId.value === ${channel}`, 4000);
};
const switchTo = async (b: Browser, id: number) => {
  await b.click(".win-chip");
  await pick(b, `Window ${id}`);
  await b.wait(`${M}.windowId.value === ${id}`, 5000);
};
const theme = async (b: Browser, name: string) => {
  await b.eval(`document.querySelector('.win-more').click()`);
  await pick(b, "Theme");
  await b.sleep(150);
  await pick(b, name);
};
/** The daemon's value of `read(hello)` becomes `want`. */
const daemonHas = async (what: string, read: (h: any) => unknown, want: unknown) => {
  let got: unknown;
  for (let i = 0; i < 40; i++) {
    if (js(got = read(await call(laptop, "hello"))) === js(want)) return;
    await laptop.sleep(100);
  }
  throw new Error(`${what}: ${js(got)}, not ${js(want)}`);
};

try {
  // ---- the desktop: a browser with preferences from before the daemon kept them
  await desk.size(1300, 820);
  await desk.goto(url);
  await ready(desk);
  const one = (await shows(desk))!;
  const ws = await call(desk, "workspace.add", { path: "/tmp", name: "Northstar" });
  const make = async (b: Browser, name: string) =>
    (await call(b, "channel.create", { workspace_id: ws.id, window_id: await shows(b), name, agent: "shell" })).id as number;
  const checkout = await make(desk, "Checkout total");
  const receipts = await make(desk, "Receipt emails");
  await desk.wait(`${M}.windowSessions.value.length >= 2`, 8000);
  const old = { theme: "dark", fontSize: 16, statusLine: false, usageHidden: ["codex"], hiddenRuns: { 7: 3 }, recentFolders: ["/tmp/northstar"] };
  await desk.eval(`(() => { localStorage.setItem('muster.prefs', ${js(js(old))});
    localStorage.setItem('muster.coldDismissed', '["9:1"]'); localStorage.removeItem('muster.viewerMirror'); location.reload(); })()`);
  await desk.sleep(600);
  await ready(desk);
  let viewer: any;
  for (let i = 0; i < 40 && viewer?.font_size !== 16; i++) {
    await desk.sleep(100);
    viewer = (await hello()).prefs.viewer;
  }
  check(viewer.theme === "dark" && viewer.font_size === 16 && viewer.status_line === false && viewer.usage_hidden[0] === "codex" &&
    viewer.hidden_runs["7"] === 3 && viewer.cold_dismissed[0] === "9:1" && viewer.agent_feed === true, `migrated: ${js(viewer)}`);
  ok("the desktop's own preferences go up to the daemon once");

  // ---- a folder, made and filled by hand
  await desk.click('button[aria-label="New folder"]');
  await desk.wait(`document.querySelector('input[aria-label="Folder name"]')`);
  await desk.type("Storefront");
  await desk.key("Enter");
  await foldersAre(desk, ["Storefront"]);
  await desk.click(`.channel-row[data-channel-id="${checkout}"] .channel-select`, { button: "right" });
  await pick(desk, "Move to folder");
  await desk.sleep(150);
  await pick(desk, "Storefront");
  await desk.wait(`document.querySelector('.channel-row[data-channel-id="${checkout}"]').dataset.group !== undefined &&
    document.querySelector('.channel-folder .channel-row[data-channel-id="${checkout}"]')`, 4000);
  const saved = (await hello()).channel_folders;
  check(saved.folders.length === 1 && saved.folders[0].members.includes(checkout), `saved: ${js(saved)}`);
  await desk.eval(`${M}.rpc.call('session.input', { id: ${M}.windowSessions.value.find((s) => s.channel_id === ${checkout}).id, data: '' }).catch(() => {})`);
  await desk.click(`.channel-row[data-channel-id="${checkout}"] .channel-select`);
  await desk.wait(`${M}.activeChannelId.value === ${checkout} && ${M}.attached().length > 0`, 5000);
  ok("a folder made on the desktop is saved in the daemon");

  // ---- a laptop opens the same window: it gets another one, with the desktop's preferences
  await laptop.size(1200, 760);
  await laptop.goto(`${url}&window=${one}`);
  await ready(laptop);
  const two = (await shows(laptop))!;
  check(two !== one && await shows(desk) === one, "a new page never takes a window another page shows");
  await laptop.wait(`${M}.prefs.value.theme === 'dark' && document.documentElement.dataset.theme === 'dark'`, 4000);
  const got = await prefs(laptop);
  check(got.fontSize === 16 && got.statusLine === false && got.usageHidden[0] === "codex" && got.hiddenRuns["7"] === 3, js(got));
  await laptop.sleep(900); // past every debounce
  check(await laptop.eval(`JSON.parse(localStorage.getItem('muster.prefs')).fontSize`) === 16, "mirrored for the next first paint");
  check((await hello()).prefs.viewer.font_size === 16 && (await prefs(desk)).fontSize === 16, "the laptop's defaults never go up");
  check((await folders(laptop)).length === 0, "a window without channels isn't filled with other windows' folders");
  ok(`the laptop gets ${two === 2 ? "Window 2" : `window ${two}`} and the desktop's preferences, and overwrites none of them`);

  // ---- the window menus
  await laptop.click(".win-chip");
  await laptop.wait(`document.querySelector('.menu')`);
  const chip = await menu(laptop);
  check(js(chip) === js([`Window ${one} | open elsewhere · take over`, `✓ | Window ${two}`, "Rename window…", "New window"]), js(chip));
  await shot(laptop, "parity-chip-menu");
  await laptop.key("Escape");
  await laptop.click(".win-more");
  await pick(laptop, "Switch window");
  await laptop.sleep(200);
  check((await menu(laptop)).includes(`Window ${one} | open elsewhere · take over`), "the ⋯ menu's Switch window, in an empty window too");
  await laptop.key("Escape");
  await laptop.key("Escape");
  await laptop.eval(`document.querySelector('.menu') && dispatchEvent(new Event('blur'))`);
  ok("the window chip and the ⋯ menu list every window and say which are open elsewhere");

  // ---- take it over from the toast
  await record(desk);
  await button(laptop, `Take over Window ${one}`);
  await laptop.wait(`${M}.windowId.value === ${one}`, 5000);
  await standby(desk, `Window ${one} is open elsewhere`);
  check(await laptop.eval(`sessionStorage.getItem('muster.window')`) === String(one), "a reload of the laptop stays in that window");
  check(!(await hello()).windows.some((w: any) => w.id === two), "the laptop's empty window is gone");
  await foldersAre(laptop, ["Storefront"]);
  await laptop.wait(`document.querySelector('.channel-folder .channel-row[data-channel-id="${checkout}"]')`);
  await laptop.wait(`${M}.activeChannelId.value === ${checkout} && ${M}.attached().length > 0`, 5000);
  ok("one click on the toast takes the window over, with its layout and folders");

  // ---- the desktop stands by
  check(js(await desk.eval(`${M}.attached()`)) === "[]", "no terminal streams to the desktop");
  check(await desk.eval(`document.activeElement?.classList.contains('displaced')`), "the screen has focus, not one of its buttons");
  check(!(await desk.eval(`document.title`)).startsWith("muster ·"), "nor does it still answer to the window's title");
  await shot(desk, "parity-standby");
  await desk.key("Enter");
  await desk.key("Ctrl+Space");
  await desk.sleep(200);
  check(!(await desk.eval(`!!document.querySelector('.switcher')`)) && await shows(desk) === null, "typed keys open and take nothing");
  // The laptop changes the window's layout, its size and the theme meanwhile.
  await laptop.click(`.channel-row[data-channel-id="${receipts}"] .channel-select`);
  await laptop.eval(`document.querySelector('.win-more').click()`);
  await pick(laptop, "Theme");
  await laptop.sleep(150);
  await pick(laptop, "Light");
  await desk.wait(`document.documentElement.dataset.theme === 'light'`, 4000);
  // Every connection drops: the laptop's page keeps its window, the desktop goes on standing by.
  await call(laptop, "mock.updates", { backend: "b2" });
  await call(laptop, "daemon.reload", { expect: "b2" });
  await laptop.sleep(400);
  await laptop.wait(`${M}.rpc.isOpen && ${M}.windowId.value === ${one}`, 10000);
  await desk.wait(`${M}.rpc.isOpen`, 10000);
  await desk.sleep(1000);
  check(await title(desk) === `Window ${one} is open elsewhere` && await shows(desk) === null && await shows(laptop) === one, "after a reconnect");
  const calls = await asked(desk);
  check(!calls.some((m) => ["window.claim", "window.set_layout", "session.attach", "session.resize"].includes(m)), `the desktop asked: ${calls}`);
  ok("the desktop stands by: no claim, no layout saved, no terminal, also after a reconnect");

  // ---- and takes it back
  await button(desk, `Take back Window ${one}`);
  await desk.wait(`${M}.windowId.value === ${one}`, 5000);
  await standby(laptop, `Window ${one} is open elsewhere`);
  await desk.wait(`${M}.activeChannelId.value === ${receipts} && ${M}.attached().length > 0`, 5000);
  const sid = await desk.eval(`${M}.focusedSession.value.id`);
  await desk.wait(`document.activeElement?.closest('.term-el')?.dataset.sid === '${sid}'`, 4000);
  await desk.type("echo BACK$((20+3))");
  await desk.key("Enter");
  await desk.wait(`(${M}.termText(${sid}) ?? '').includes('BACK23')`, 8000);
  await foldersAre(desk, ["Storefront"]);
  ok("Take back restores the window as the laptop left it, with a live terminal");

  // ---- the laptop goes on in a window of its own; folders follow in both
  await button(laptop, "Open another window");
  await laptop.wait(`${M}.windowId.value !== null`, 5000);
  const other = (await shows(laptop))!;
  check(other !== one && await shows(desk) === one, "another window, not the desktop's");
  const returns = await make(laptop, "Returns page");
  await laptop.wait(`document.querySelector('.channel-row[data-channel-id="${returns}"]')`, 5000);
  await laptop.click(`.channel-row[data-channel-id="${returns}"] .channel-select`, { button: "right" });
  await pick(laptop, "Move to folder");
  await laptop.sleep(150);
  await pick(laptop, "Storefront");
  await foldersAre(laptop, ["Storefront"]);
  await laptop.click(`.folder-head .channel-more`);
  await pick(laptop, "Rename folder");
  await laptop.wait(`document.querySelector('input[aria-label="Folder name"]')`);
  await laptop.key("Ctrl+A");
  await laptop.type("Shop");
  await laptop.key("Enter");
  await foldersAre(laptop, ["Shop"]);
  await foldersAre(desk, ["Shop"]);
  // Both add one at the same moment: neither is lost.
  await Promise.all([[desk, "Ideas"], [laptop, "Later"]].map(async ([b, name]) => {
    const page = b as Browser;
    await page.click('button[aria-label="New folder"]');
    await page.wait(`document.querySelector('input[aria-label="Folder name"]')`);
    await page.type(name as string);
    await page.key("Enter");
  }));
  await desk.wait(`document.querySelectorAll('.folder-head[data-folder]').length === 3`, 4000);
  await laptop.wait(`document.querySelectorAll('.folder-head[data-folder]').length === 3`, 4000);
  check(js(await folders(desk)) === js(await folders(laptop)), "the same order in both");
  const members = (await hello()).channel_folders.folders.find((f: any) => f.name === "Shop").members;
  check(members.includes(checkout) && members.includes(returns), "one folder holds channels of both windows");
  // Moved past one another, and dropped onto an empty one.
  const top = (await folders(desk))[0];
  await desk.click(`.folder-head[data-folder] .channel-more`);
  await pick(desk, "Move down");
  await laptop.wait(`document.querySelectorAll('.folder-head[data-folder] .channel-name')[1].textContent === ${js(top)}`, 4000);
  const from = (await desk.rect(`.channel-row[data-channel-id="${receipts}"] .channel-select`))!;
  const to = (await desk.rect(".folder-empty"))!;
  await desk.drag([from.x + 40, from.y + from.h / 2], [to.x + 40, to.y + to.h / 2]);
  await desk.wait(`document.querySelector('.channel-folder .channel-row[data-channel-id="${receipts}"]')`, 4000);
  // Removed there, gone here; its channels stay.
  await desk.eval(`[...document.querySelectorAll('.folder-head[data-folder]')].find((e) => e.querySelector('.channel-name').textContent === 'Shop')
    .querySelector('.channel-more').click()`);
  await pick(desk, "Remove folder");
  await laptop.wait(`![...document.querySelectorAll('.folder-head .channel-name')].some((e) => e.textContent === 'Shop')`, 4000);
  check(await laptop.eval(`!!document.querySelector('.channel-row[data-channel-id="${returns}"]')`), "the channel stays");
  await shot(laptop, "parity-folders");
  ok("folders are shared live: rename, two made at once, move, drop and remove");

  // ---- the command palette switches too, and the page left behind stands by again
  await laptop.key("Ctrl+Shift+P");
  await laptop.wait(`document.querySelector('.sw-input')`);
  await laptop.type("switch to window");
  await laptop.wait(`document.querySelector('.sw-item.sel')?.textContent.includes('Switch to Window ${one}')`, 3000);
  await laptop.key("Enter");
  await laptop.wait(`${M}.windowId.value === ${one}`, 5000);
  await standby(desk, `Window ${one} is open elsewhere`);
  // The laptop leaves for its own window again: the desktop hears the window is free.
  await laptop.click(".win-chip");
  await pick(laptop, `Window ${other}`);
  await laptop.wait(`${M}.windowId.value === ${other}`, 5000);
  await standby(desk, `Window ${one} was closed elsewhere`);
  await button(desk, `Take back Window ${one}`);
  await desk.wait(`${M}.windowId.value === ${one}`, 5000);
  check(await shows(laptop) === other, "a free window is taken back without putting anyone out");
  ok("the palette and the chip switch windows; a window left free can be taken back");

  // ---- a folder goes while a menu still offers it
  const filed = (h: any) => h.channel_folders.folders.find((f: any) => f.members.includes(receipts))?.name;
  const from2 = filed(await hello());
  const [lost] = (await folders(desk)).filter((name) => name !== from2);
  await desk.click(`.channel-row[data-channel-id="${receipts}"] .channel-select`, { button: "right" });
  await pick(desk, "Move to folder");
  await desk.sleep(150);
  const left = (await hello()).channel_folders;
  await call(laptop, "channel.set_folders", { folders: left.folders.filter((f: any) => f.name !== lost), revision: left.revision });
  await foldersAre(desk, [from2]);
  await pick(desk, lost);
  await desk.wait(`document.body.innerText.includes('That folder was removed in another window')`, 4000);
  check(filed(await hello()) === from2, "the channel stays in the folder it was in");
  ok("moving a channel to a folder another window removed says so and moves nothing");

  // ---- a terminal still waiting for its first frame when the window is taken over
  await laptop.click('button[aria-label="New folder"]');
  await laptop.wait(`document.querySelector('input[aria-label="Folder name"]')`);
  await laptop.type("Side");
  await laptop.key("Enter");
  await foldersAre(laptop, ["Side"]);
  await laptop.click(`.channel-row[data-channel-id="${returns}"] .channel-select`, { button: "right" });
  await pick(laptop, "Move to folder");
  await laptop.sleep(150);
  await pick(laptop, "Side");
  await laptop.wait(`document.querySelector('.channel-folder .channel-row[data-channel-id="${returns}"]')`, 4000);
  await desk.eval(`(() => { const real = requestAnimationFrame, held = []; globalThis.requestAnimationFrame = (f) => held.push(f);
    globalThis.frame = () => { globalThis.requestAnimationFrame = real; held.splice(0).forEach((f) => f(performance.now())); }; })()`);
  const gifts = await make(desk, "Gift cards");
  await desk.wait(`document.querySelector('.channel-row[data-channel-id="${gifts}"]')`, 4000);
  await select(desk, gifts);
  const gift = (await hello()).sessions.find((s: any) => s.channel_id === gifts).id;
  await desk.wait(`document.querySelector('[data-host-sid="${gift}"]')`, 4000);
  check(!(await desk.eval(`${M}.attached()`)).includes(gift), "its frame hasn't come");
  await record(desk);
  await switchTo(laptop, one);
  await standby(desk, `Window ${one} is open elsewhere`);
  await desk.eval(`frame()`);
  await desk.sleep(400);
  const late = (await asked(desk)).filter((m) => m === "session.attach" || m === "session.resize");
  check(!late.length && js(await desk.eval(`${M}.attached()`)) === "[]", `the standby page asked: ${late}`);
  ok("a frame that comes after the takeover neither sizes nor streams the terminal");

  // ---- what this page made elsewhere stays there; the standby title follows the window
  check(js(await folders(laptop)) === js([from2]), "a folder made in the other window, with its channels, isn't shown in this one");
  await call(laptop, "window.rename", { id: one, name: "Checkout" });
  await standby(desk, "Checkout is open elsewhere");
  await switchTo(laptop, other);
  await standby(desk, "Checkout was closed elsewhere");
  await call(laptop, "window.rename", { id: one, name: String(one) });
  await standby(desk, `Window ${one} was closed elsewhere`);
  await button(desk, `Take back Window ${one}`);
  await desk.wait(`${M}.windowId.value === ${one}`, 5000);
  ok("the standby heading and the page's title both follow a rename and a close");

  // ---- layouts changed while a page is disconnected
  const active = (h: any) => h.windows.find((w: any) => w.id === one).layout.active;
  await record(desk);
  await offline(desk);
  await select(desk, receipts);
  await desk.sleep(700); // past the debounce
  await online(desk);
  check(await shows(desk) === one, "nobody took it");
  await daemonHas("the layout changed offline", active, receipts);
  // Taken over meanwhile: the old page's change is never sent.
  await desk.eval(`layoutsOf.length = 0`);
  await offline(desk);
  await select(desk, checkout);
  await desk.sleep(700);
  await switchTo(laptop, one);
  await select(laptop, gifts);
  await daemonHas("the laptop's layout", active, gifts);
  await online(desk);
  await desk.sleep(900);
  check(await shows(desk) === other && active(await hello()) === gifts, "the laptop's layout stays");
  check(!(await desk.eval(`layoutsOf`)).includes(one), "the desktop never asks to replace it");
  // Taken over and let go again meanwhile: the desktop gets its window back as the laptop left it.
  await switchTo(desk, one);
  await standby(laptop, `Window ${one} is open elsewhere`);
  await button(laptop, "Open another window");
  await laptop.wait(`${M}.windowId.value === ${other}`, 5000);
  await offline(desk);
  await select(desk, checkout);
  await desk.sleep(700);
  await switchTo(laptop, one);
  await select(laptop, receipts);
  await daemonHas("the laptop's layout", active, receipts);
  await switchTo(laptop, other);
  await online(desk);
  await desk.wait(`${M}.windowId.value === ${one} && ${M}.activeChannelId.value === ${receipts}`, 5000);
  await desk.sleep(700);
  check(active(await hello()) === receipts, "still as the laptop left it");
  ok("a layout changed offline is saved on return, unless another page had the window meanwhile");

  // ---- a preference changed right before the page goes
  const saved2 = (h: any) => h.prefs.viewer.theme;
  check(saved2(await hello()) === "light", "light so far");
  const reloaded = async (go: () => Promise<unknown>) => {
    await desk.eval(`globalThis.old = true`);
    await go();
    await desk.wait(`globalThis.old === undefined && !!${M}?.rpc && ${M}.windowId.value === ${one}`, 15000);
  };
  await reloaded(async () => {
    await theme(desk, "Dark");
    await desk.key("Ctrl+Shift+R");
  });
  check(saved2(await hello()) === "dark", "saved before the page went");
  await desk.wait(`document.documentElement.dataset.theme === 'dark'`, 4000);
  await laptop.wait(`document.documentElement.dataset.theme === 'dark'`, 4000);
  // Muster can't be reached, and the browser reloads the page: the next one still has the change.
  await offline(desk);
  await theme(desk, "Light");
  await reloaded(() => desk.eval(`location.reload()`));
  await daemonHas("the change a reload cut off", saved2, "light");
  check(await desk.eval(`document.documentElement.dataset.theme`) === "light", "and shows it");
  await laptop.wait(`document.documentElement.dataset.theme === 'light'`, 4000);
  check(await desk.eval(`sessionStorage.getItem('muster.viewerUnsent')`) === null, "nothing left to send");
  ok("a preference changed just before a reload is kept, connected or not");

  for (const b of [desk, laptop]) {
    const errors = b.console.filter((line) => line.startsWith("exception:"));
    check(!errors.length, `browser exceptions: ${errors.join("\n")}`);
  }
  ok("no browser exceptions");
} catch (e) {
  for (const [name, b] of [["desk", desk], ["laptop", laptop]] as const) {
    await shot(b, `parity-failure-${name}`).catch(() => {});
    console.error(`--- ${name}\n${await b.eval(`document.body.innerText`).catch(() => "unavailable")}\n${b.console.slice(-15).join("\n")}`);
  }
  throw e;
} finally {
  await Promise.all([desk.close(), laptop.close()]);
}
