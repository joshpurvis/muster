// The Blocked log in the real UI: badge, open, filters, live changes, dismissing, focus, keys, fit, and a
// change that comes before the page's hello.
// Run against a fresh isolated dev mock with a separate Chromium profile:
//   deno run --allow-net=127.0.0.1 --allow-run=chromium dev/e2e_blocked.ts http://127.0.0.1:17744/#token=dev <profile dir> <cdp port>
import { launch } from "./cdp.ts";
const [url, profile, port] = Deno.args;
const origin = new URL(url);
if (
  origin.hostname !== "127.0.0.1" || !profile || !Number(port) ||
  (await (await fetch(new URL("/api/health", url))).json()).version !== "mock"
) throw Error("Expected a local mock, profile directory and CDP port");
const b = await launch(Number(port), profile);
let checks = 0;
const is = async (expr: string, want: unknown, what: string) => {
  const got = await b.eval(expr);
  if (JSON.stringify(got) !== JSON.stringify(want)) {
    throw new Error(`${what}: expected ${JSON.stringify(want)}, got ${JSON.stringify(got)}`);
  }
  checks++;
};
const OPEN = ".action-rail .bl-btn", LOG = ".bl-dialog";
const badge = `document.querySelector('${OPEN} .bl-count')?.textContent ?? null`;
const badgeIs = (n: string | null) => b.wait(`(${badge}) === ${JSON.stringify(n)}`);
const rows = (n: number) => b.wait(`document.querySelector('.bl-list')?.ariaBusy === 'false' && document.querySelectorAll('.bl-row').length === ${n}`);
const kinds = "[...new Set([...document.querySelectorAll('.bl-row .bl-kind')].map(e => e.textContent))]";
const call = (method: string, params: unknown) => b.eval(`globalThis.__muster.rpc.call(${JSON.stringify(method)}, ${JSON.stringify(params)})`);
const show = (sel: string) => b.click(`${LOG} [${sel}]`);
/** Nothing sticks out of the dialog, and the dialog stays inside the window. */
const fits = async (what: string) => {
  await is(`(() => {
    const d = document.querySelector('${LOG}'), r = d.getBoundingClientRect(), list = d.querySelector('.bl-list');
    const out = [...d.querySelectorAll('.bl-row *')].filter(e => e.getBoundingClientRect().right > list.getBoundingClientRect().right + 1);
    return [r.left >= 0 && r.top >= 0 && r.right <= innerWidth && r.bottom <= innerHeight, list.scrollWidth <= list.clientWidth, out.length];
  })()`, [true, true, 0], what);
};
/** The lowest contrast of the log's texts on what is behind them. */
const contrast = `(() => {
  const ctx = Object.assign(document.createElement('canvas'), { width: 1, height: 1 }).getContext('2d', { willReadFrequently: true });
  const over = (colours) => { ctx.clearRect(0, 0, 1, 1); for (const c of colours) { ctx.fillStyle = c; ctx.fillRect(0, 0, 1, 1); } return ctx.getImageData(0, 0, 1, 1).data; };
  const lum = ([r, g, b]) => [r, g, b].map(v => (v /= 255) <= .03928 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4).reduce((s, v, i) => s + v * [.2126, .7152, .0722][i], 0);
  const behind = (e) => { const all = []; for (; e; e = e.parentElement) all.unshift(getComputedStyle(e).backgroundColor); return all; };
  const texts = document.querySelectorAll('.bl-dialog :is(.bl-kind, .bl-who, code, .bl-target, .bl-time, .bl-times, .bl-end, .bl-reason, .bl-facts span, .bl-dismiss, .seg-btn, .muted), .bl-count');
  const all = [...texts].map(e => {
    const bg = behind(e), a = lum(over(bg)), t = lum(over([...bg, getComputedStyle(e).color]));
    return { ratio: (Math.max(a, t) + .05) / (Math.min(a, t) + .05), what: e.className + ' "' + e.textContent + '"' };
  });
  return all.sort((a, b) => a.ratio - b.ratio)[0];
})()`;
try {
  await b.size(1280, 820);
  await b.goto(url);
  await b.wait("globalThis.__muster?.windowId.value != null");
  await badgeIs("6");
  await is(`document.querySelector('${OPEN}').ariaLabel`, "Blocked log, 6 open", "the button's name");

  // Open rows first, newest on top.
  await b.click(OPEN);
  await rows(6);
  await is(kinds, ["Guard", "MCP", "Card bounced"], "every kind");
  await is("document.querySelector('.bl-row .bl-target').textContent", "acme/demo#131", "the newest row");
  await is("[...document.querySelectorAll('.bl-who')].map(e => e.textContent)",
    ["scout", "relay", "scout", "session 14", "relay", "An agent in demo-shop"], "who was stopped");
  await fits("1280x820");
  await b.size(1100, 520);
  await fits("1100x520");
  await is("(l => l.scrollHeight > l.clientHeight)(document.querySelector('.bl-list'))", true, "a short window scrolls the list");
  await b.size(1280, 820);
  for (const theme of ["dark", "light"]) {
    await b.eval(`document.documentElement.dataset.theme = '${theme}'`);
    await b.wait(`!document.querySelector('${LOG}').getAnimations({ subtree: true }).length`);
    const least = await b.eval<{ ratio: number; what: string }>(contrast);
    if (!(least.ratio >= 4.5)) throw new Error(`${theme}: a contrast of only ${least.ratio.toFixed(2)} for ${least.what}`);
    checks++;
  }

  // Kind and status filters.
  for (const [kind, label, n] of [["guard_denied", "Guard", 3], ["card_bounced", "Card bounced", 2], ["mcp_refused", "MCP", 1]] as const) {
    await show(`data-kind=${kind}`);
    await rows(n);
    await is(kinds, [label], `only ${label}`);
  }
  await show("data-show=all");
  await rows(2);
  await is("document.querySelector('.bl-row.done .bl-end').textContent", "Got through", "a settled row");
  await is("document.querySelectorAll('.bl-row.done .bl-dismiss').length", 0, "a settled row can't be dismissed");
  await show("data-kind=card_bounced");
  await rows(3);
  await is("document.querySelector('.bl-row.done .bl-end').textContent", "Resolved", "a returned card that is over");
  await show("data-kind=all");
  await rows(9);
  await show("data-show=open");
  await rows(6);

  // Dismiss one: row, badge and focus.
  const next = await b.eval("document.querySelectorAll('.bl-row')[1].dataset.id");
  await b.click(".bl-row .bl-dismiss");
  await rows(5);
  await badgeIs("5");
  await is("document.activeElement.closest('.bl-row')?.dataset.id", next, "focus moves to the next row");
  // Someone else's changes show without a reload.
  await call("mock.blocked_add", { kind: "mcp_refused", tool: "spawn_session", reason: "The daily cap is reached." });
  await rows(6);
  await badgeIs("6");
  await is("document.querySelector('.bl-row code').textContent", "spawn_session", "a new refusal is on top");
  await call("mock.blocked_settle", { id: Number(next) });
  await rows(5);
  await badgeIs("5");

  // A refused dismissal brings the row back.
  await b.eval(`(() => { const r = globalThis.__muster.rpc; globalThis.realCall = r.call;
    r.call = (m, p) => m === 'blocked.dismiss' ? Promise.reject(new Error('Connection lost')) : realCall.call(r, m, p); })()`);
  await b.click(".bl-row .bl-dismiss");
  await b.wait("document.querySelector('.bl-error')?.textContent.includes('Connection lost')");
  await rows(5);
  await b.eval("globalThis.__muster.rpc.call = realCall");

  // Dismiss all of one kind, then the rest: the badge goes with the last one.
  await show("data-kind=card_bounced");
  await rows(2);
  await is("document.querySelector('.bl-dismiss-all').textContent", "Dismiss all 2", "only what is shown");
  await b.click(".bl-dismiss-all");
  await rows(0);
  await badgeIs("3");
  await is("document.querySelector('.bl-empty b').textContent", "No open returned cards", "an empty filter");
  await show("data-kind=all");
  await rows(3);
  await b.click(".bl-dismiss-all");
  await rows(0);
  await badgeIs(null);
  await is("document.querySelector('.bl-empty b').textContent", "All clear", "an empty log");
  await is(`document.querySelector('${OPEN}').ariaLabel`, "Blocked log", "the button stays, without a count");

  // Escape closes it and gives focus back to its button.
  await b.key("Escape");
  await b.wait(`!document.querySelector('${LOG}')`);
  await b.wait(`document.activeElement === document.querySelector('${OPEN}')`);
  // With nothing left to dismiss, the keys alone still reach and scroll all of the history.
  await b.size(1100, 520);
  await b.key("Enter");
  await b.wait(`document.querySelector('${LOG}')`);
  await show("data-show=all");
  await rows(10);
  await is("document.querySelectorAll('.bl-list button').length", 0, "no button in the list");
  for (let i = 0; i < 9 && !(await b.eval("document.activeElement.matches('.bl-list')")); i++) await b.key("Tab");
  await is("[document.activeElement.ariaLabel, document.activeElement.matches('.bl-list:focus-visible'), getComputedStyle(document.activeElement).boxShadow !== 'none']",
    ["Blocked entries", true, true], "Tab reaches the list and shows it");
  await b.key("End");
  await b.wait("(l => l.scrollTop > 0 && l.scrollTop + l.clientHeight >= l.scrollHeight - 1)(document.querySelector('.bl-list'))");
  checks++;
  await b.key("Escape");
  await b.wait(`!document.querySelector('${LOG}') && document.activeElement === document.querySelector('${OPEN}')`);
  checks++;
  await b.size(1280, 820);

  // Something new while the log was closed: until the backend answers, the log doesn't say "All clear".
  await call("mock.blocked_add", { tool: "post_card", reason: "Say who it is for." });
  await badgeIs("1");
  await b.eval(`(() => { const r = globalThis.__muster.rpc; globalThis.realCall = r.call;
    r.call = async (m, p) => { if (m === 'blocked.list') await new Promise(go => globalThis.answer = go); return realCall.call(r, m, p); }; })()`);
  await b.click(OPEN);
  await b.wait("globalThis.answer && document.querySelector('.bl-empty')");
  await is("[document.querySelector('.bl-list').ariaBusy, document.querySelector('.bl-empty').textContent, !!document.querySelector('.bl-empty .spinner')]",
    ["true", "", true], "an old empty list isn't called empty");
  await b.eval("globalThis.__muster.rpc.call = realCall; answer()");
  await rows(1);
  await b.key("Escape");
  await b.wait(`!document.querySelector('${LOG}')`);

  // A refusal between the backend's count for hello and its reply: on a reconnect, then on a new page.
  await call("mock.blocked_before_hello", { reason: "While reconnecting." });
  await call("mock.drop_clients", {});
  await badgeIs("2");
  const epoch = "globalThis.__muster?.windowId.value != null && globalThis.__muster.rpc.isOpen";
  await b.wait(epoch);
  await is(badge, "2", "the older hello doesn't win on a reconnect");
  await call("mock.blocked_before_hello", { reason: "While loading." });
  await b.eval("globalThis.__muster = undefined; location.reload()");
  await b.wait(epoch);
  await badgeIs("3");
  checks++;

  // An agent's session can't dismiss.
  await is(`globalThis.__muster.rpc.call('blocked.dismiss', { id: 1, from_session: 1 }).then(() => 'ok', e => e.message.includes('only a click'))`, true, "a session's call");
  // Only WebKit needs (and gets) hidden scrollbars behind a dialog: here they can take room.
  await is("CSS.supports('hanging-punctuation', 'first')", false, "the WebKit scrollbar rule is off here");
  const errors = b.console.filter((l) => l.startsWith("exception") || l.startsWith("error"));
  if (errors.length) throw new Error("console errors:\n" + errors.join("\n"));
  console.log(`PASS e2e_blocked: ${checks} checks`);
} finally {
  await b.close();
}
